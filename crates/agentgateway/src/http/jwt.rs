// Inspired by https://github.com/cdriehuys/axum-jwks/blob/main/axum-jwks/src/jwks.rs (MIT license)
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::time::Duration;

use ::cel::types::dynamic::DynamicType;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, JwkSet, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use secrecy::SecretString;
use serde_json::{Map, Value};

use crate::http::Request;
use crate::http::auth::AuthorizationLocation;
use crate::proxy::dtrace::{self};
use crate::resource_manager::ResourceFreshness;
use crate::telemetry::log::RequestLog;
use crate::*;

#[cfg(test)]
#[path = "jwt_tests.rs"]
pub(crate) mod tests;

const TRACE_POLICY_KIND: &str = "jwt";

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TokenError {
	#[error("the token is invalid or malformed: {0:?}")]
	Invalid(jsonwebtoken::errors::Error),

	#[error("the token header is malformed: {0:?}")]
	InvalidHeader(jsonwebtoken::errors::Error),

	#[error("no bearer token found")]
	Missing,

	#[error("the token header does not specify a `kid`")]
	MissingKeyId,

	#[error("the trusted signing keys have exceeded their maximum age")]
	ExpiredSigningKeys,

	#[error("token uses the unknown key {0:?}")]
	UnknownKeyId(String),

	#[error("failed to strip validated credentials from the request: {0}")]
	CredentialRemoval(String),
}

#[derive(thiserror::Error, Debug)]
pub enum JwkError {
	#[error("failed to load JWKS: {0:#}")]
	JwkLoadError(anyhow::Error),
	#[error("failed to parse JWKS: {0}")]
	JwksParseError(#[from] serde_json::Error),
	#[error("the key is missing the `kid` attribute")]
	MissingKeyId,
	#[error("could not construct a decoding key for {key_id:?}: {error:?}")]
	DecodingError {
		key_id: String,
		error: jsonwebtoken::errors::Error,
	},
	#[error(
		"the key {key_id:?} uses an unsupported algorithm {algorithm:?} (supported: RSA, EC, OKP[Ed25519])"
	)]
	UnexpectedAlgorithm {
		algorithm: AlgorithmParameters,
		key_id: String,
	},
	#[error("the key {key_id:?} uses unsupported OKP curve {curve:?} (supported: Ed25519)")]
	UnsupportedCurve {
		key_id: String,
		curve: EllipticCurve,
	},
	#[error("the JWKS contains no usable keys")]
	NoUsableKeys,
}

#[derive(Clone)]
pub struct Jwt {
	mode: Mode,
	providers: Vec<Provider>,
	location: AuthorizationLocation,
	preserve_token: bool,
}

#[derive(Clone)]
pub struct Provider {
	issuer: String,
	keys: HashMap<String, Jwk>,
	maximum_key_age: Option<Duration>,
	key_freshness: Option<ResourceFreshness>,
}

// TODO: can we give anything useful here?
impl serde::Serialize for Jwt {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		#[derive(serde::Serialize)]
		#[serde(rename_all = "camelCase")]
		pub struct Serde<'a> {
			mode: Mode,
			providers: &'a Vec<Provider>,
			location: &'a AuthorizationLocation,
			#[serde(default, skip_serializing_if = "std::ops::Not::not")]
			preserve_token: bool,
		}
		Serde {
			mode: self.mode,
			providers: &self.providers,
			location: &self.location,
			preserve_token: self.preserve_token,
		}
		.serialize(serializer)
	}
}

impl serde::Serialize for Provider {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		#[derive(serde::Serialize)]
		pub struct Serde<'a> {
			issuer: &'a str,
			keys: Vec<&'a str>,
			#[serde(
				rename = "maxJwksAge",
				skip_serializing_if = "Option::is_none",
				with = "crate::serde_dur_option"
			)]
			maximum_key_age: Option<Duration>,
		}
		Serde {
			issuer: &self.issuer,
			keys: self.keys.keys().map(|x| x.as_str()).collect::<Vec<_>>(),
			maximum_key_age: self.maximum_key_age,
		}
		.serialize(serializer)
	}
}

impl Debug for Jwt {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Jwt").finish()
	}
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(untagged, deny_unknown_fields, rename_all_fields = "camelCase")
)]
pub enum LocalJwtConfig {
	/// Validate JWTs against one or more trusted token issuers.
	Multi {
		/// Controls whether requests must include a JWT and how validation failures are handled.
		#[cfg_attr(feature = "schema", schemars(default))]
		mode: Mode,
		/// Where to read the JWT from in incoming requests.
		#[cfg_attr(feature = "schema", schemars(default))]
		location: AuthorizationLocation,
		/// Keep a successfully validated JWT in its original location.
		#[cfg_attr(feature = "schema", schemars(default))]
		preserve_token: bool,
		/// Trusted issuers and their signing keys.
		providers: Vec<ProviderConfig>,
	},
	/// Validate JWTs against a single trusted token issuer.
	Single {
		/// Controls whether requests must include a JWT and how validation failures are handled.
		#[cfg_attr(feature = "schema", schemars(default))]
		mode: Mode,
		/// Where to read the JWT from in incoming requests.
		#[cfg_attr(feature = "schema", schemars(default))]
		location: AuthorizationLocation,
		/// Keep a successfully validated JWT in its original location.
		#[cfg_attr(feature = "schema", schemars(default))]
		preserve_token: bool,
		/// Expected token issuer. The JWT `iss` claim is required and must match.
		issuer: String,
		/// Accepted token audiences. A non-empty list requires a matching JWT `aud` claim.
		audiences: Option<Vec<String>>,
		/// JSON Web Key Set used to verify token signatures. Can be inline, from a file, or fetched remotely.
		jwks: JwksSource,
		/// Claim requirements to enforce after the token signature is verified.
		#[cfg_attr(feature = "schema", schemars(default))]
		jwt_validation_options: JWTValidationOptions,
	},
}

#[apply(schema_de!)]
struct LocalJwtMultiConfig {
	#[serde(default)]
	mode: Mode,
	#[serde(default)]
	location: AuthorizationLocation,
	#[serde(default)]
	preserve_token: bool,
	providers: Vec<ProviderConfig>,
}

#[apply(schema_de!)]
struct LocalJwtSingleConfig {
	#[serde(default)]
	mode: Mode,
	#[serde(default)]
	location: AuthorizationLocation,
	#[serde(default)]
	preserve_token: bool,
	issuer: String,
	audiences: Option<Vec<String>>,
	jwks: JwksSource,
	#[serde(default)]
	jwt_validation_options: JWTValidationOptions,
}

// Select the configuration shape before deserializing it so serde does not discard the
// actionable error from each arm of an untagged enum.
impl<'de> Deserialize<'de> for LocalJwtConfig {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let value = Value::deserialize(deserializer)?;
		if value.get("providers").is_some() {
			let config: LocalJwtMultiConfig =
				serde_json::from_value(value).map_err(serde::de::Error::custom)?;
			Ok(Self::Multi {
				mode: config.mode,
				location: config.location,
				preserve_token: config.preserve_token,
				providers: config.providers,
			})
		} else {
			let config: LocalJwtSingleConfig =
				serde_json::from_value(value).map_err(serde::de::Error::custom)?;
			Ok(Self::Single {
				mode: config.mode,
				location: config.location,
				preserve_token: config.preserve_token,
				issuer: config.issuer,
				audiences: config.audiences,
				jwks: config.jwks,
				jwt_validation_options: config.jwt_validation_options,
			})
		}
	}
}

#[apply(schema_de!)]
pub struct ProviderConfig {
	/// Expected token issuer. The JWT `iss` claim is required and must match.
	pub issuer: String,
	/// Accepted token audiences. A non-empty list requires a matching JWT `aud` claim.
	pub audiences: Option<Vec<String>>,
	/// JSON Web Key Set used to verify token signatures. Can be inline, from a file, or fetched remotely.
	pub jwks: JwksSource,
	/// Claim requirements to enforce after the token signature is verified.
	#[serde(default)]
	pub jwt_validation_options: JWTValidationOptions,
}

/// JSON Web Key Set used to verify token signatures. Can be inline, from a file, or fetched remotely.
#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(untagged, deny_unknown_fields)]
pub enum JwksSource {
	File {
		/// Path to a file on disk to load the value from.
		file: std::path::PathBuf,
	},
	Inline(String),
	Remote {
		#[serde(deserialize_with = "serdes::de_parse")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		url: ::http::Uri,
		/// Maximum time to trust keys since they were last fetched successfully. Fetch
		/// failures and HTTP error responses do not renew trust; once it lapses, tokens are
		/// rejected with 503 until a fetch succeeds. Refetches are scheduled before expiry,
		/// but no more often than once a minute, so this must be longer than one minute.
		/// Unset keeps the last fetched keys indefinitely. Keys delivered inline over xDS
		/// do not use this setting.
		#[serde(default, rename = "maxAge", with = "crate::serde_dur_option")]
		#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
		max_age: Option<Duration>,
	},
}

impl JwksSource {
	async fn load(
		&self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> Result<(JwkSet, Option<(Duration, ResourceFreshness)>), JwkError> {
		use crate::resource_manager::{ResourceKind, ResourceRef};
		let source = match self {
			JwksSource::File { file } => serdes::FileInlineOrRemote::File { file: file.clone() },
			JwksSource::Inline(jwks) => serdes::FileInlineOrRemote::Inline(jwks.clone()),
			JwksSource::Remote { url, max_age: None } => {
				serdes::FileInlineOrRemote::Remote { url: url.clone() }
			},
			JwksSource::Remote {
				url,
				max_age: Some(max_age),
			} => {
				if max_age.is_zero() {
					return Err(JwkError::JwkLoadError(anyhow::anyhow!(
						"JWKS maxAge must be positive"
					)));
				}
				let (content, freshness) = resources
					.fetch_with_freshness(ResourceRef::Http {
						url: url.clone(),
						kind: ResourceKind::Jwks,
						max_age: Some(*max_age),
					})
					.await
					.map_err(JwkError::JwkLoadError)?;
				let jwks =
					serde_json::from_slice(&content).map_err(|e| JwkError::JwkLoadError(e.into()))?;
				return Ok((jwks, Some((*max_age, freshness))));
			},
		};
		let jwks = source
			.load::<JwkSet>(resources, ResourceKind::Jwks)
			.await
			.map_err(JwkError::JwkLoadError)?;
		Ok((jwks, None))
	}
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum Mode {
	/// Require a valid JWT from a configured issuer.
	Strict,
	/// Validate the JWT when present.
	/// This is the default option.
	/// Warning: this allows requests without a JWT.
	#[default]
	Optional,
	/// Decode valid JWTs for later policy use.
	/// Warning: this allows requests with missing or invalid JWTs.
	Permissive,
}

/// JWT validation options controlling which claims must be present in a token.
///
/// The `required_claims` set specifies which RFC 7519 registered claims must
/// exist in the token payload before validation proceeds. Only the following
/// values are recognized: `exp`, `nbf`, `aud`, `iss`, `sub`. Other registered
/// claims such as `iat` and `jti` are **not** enforced by the underlying
/// `jsonwebtoken` library and will be silently ignored.
///
/// This only enforces **presence**. A configured issuer and non-empty audience
/// list independently require `iss` and `aud`, respectively. Standard claims
/// like `exp` and `nbf` have their values validated independently (e.g., expiry
/// is always checked when the `exp` claim is present, regardless of this setting).
///
/// Defaults to `["exp"]`.
#[derive(Eq, PartialEq)]
#[apply(schema_de!)]
pub struct JWTValidationOptions {
	/// Claims that must be present in the token before validation.
	/// Only "exp", "nbf", "aud", "iss", "sub" are enforced; others
	/// (including "iat" and "jti") are ignored.
	/// Defaults to ["exp"]. Use an empty list to add no claim requirements beyond
	/// those implied by the configured issuer and audiences.
	#[serde(default = "default_required_claims")]
	pub required_claims: HashSet<String>,
}

fn default_required_claims() -> HashSet<String> {
	HashSet::from(["exp".to_owned()])
}

/// The only claim names the jsonwebtoken library actually enforces.
const SUPPORTED_REQUIRED_CLAIMS: &[&str] = &["exp", "nbf", "aud", "iss", "sub"];

/// Log a warning for each claim in `required_claims` that the library silently ignores.
fn warn_unsupported_claims(required_claims: &HashSet<String>) {
	for claim in required_claims {
		if !SUPPORTED_REQUIRED_CLAIMS.contains(&claim.as_str()) {
			tracing::warn!(
				claim = %claim,
				supported = ?SUPPORTED_REQUIRED_CLAIMS,
				"ignoring unrecognized required claim"
			);
		}
	}
}

impl Default for JWTValidationOptions {
	fn default() -> Self {
		Self {
			required_claims: default_required_claims(),
		}
	}
}

impl LocalJwtConfig {
	pub async fn try_into(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> Result<Jwt, JwkError> {
		let (mode, authorization_location, preserve_token, providers_cfg) = match self {
			LocalJwtConfig::Multi {
				mode,
				location: authorization_location,
				preserve_token,
				providers,
			} => (mode, authorization_location, preserve_token, providers),
			LocalJwtConfig::Single {
				mode,
				location: authorization_location,
				preserve_token,
				issuer,
				audiences,
				jwks,
				jwt_validation_options,
			} => (
				mode,
				authorization_location,
				preserve_token,
				vec![ProviderConfig {
					issuer,
					audiences,
					jwks,
					jwt_validation_options,
				}],
			),
		};

		let mut providers = Vec::with_capacity(providers_cfg.len());
		for pc in providers_cfg {
			let (jwks, key_age) = pc.jwks.load(resources).await?;
			let mut provider =
				Provider::from_jwks(jwks, pc.issuer, pc.audiences, pc.jwt_validation_options)?;
			if let Some((maximum_age, freshness)) = key_age {
				provider.maximum_key_age = Some(maximum_age);
				provider.key_freshness = Some(freshness);
			}
			providers.push(provider);
		}
		Ok(Jwt {
			mode,
			providers,
			location: authorization_location,
			preserve_token,
		})
	}
}

impl Provider {
	fn signing_keys_expired(&self) -> bool {
		self.maximum_key_age.is_some_and(|maximum_age| {
			self
				.key_freshness
				.as_ref()
				.is_none_or(|freshness| freshness.is_expired(maximum_age))
		})
	}

	pub fn from_jwks(
		jwks: JwkSet,
		issuer: String,
		audiences: Option<Vec<String>>,
		jwt_validation_options: JWTValidationOptions,
	) -> Result<Provider, JwkError> {
		warn_unsupported_claims(&jwt_validation_options.required_claims);

		let mut keys = HashMap::new();
		let to_supported_alg = |key_algorithm: Option<KeyAlgorithm>| match key_algorithm {
			Some(key_alg) => jsonwebtoken::Algorithm::from_str(key_alg.to_string().as_str()).ok(),
			_ => None,
		};

		let jwk_count = jwks.keys.len();
		for jwk in jwks.keys {
			// Keys published for another use do not verify signatures (RFC 7517 §4.2).
			if jwk
				.common
				.public_key_use
				.as_ref()
				.is_some_and(|key_use| *key_use != PublicKeyUse::Signature)
			{
				debug!(
					issuer,
					kid = jwk.common.key_id.as_deref(),
					"skipping JWK: its use is not sig"
				);
				continue;
			}

			// Keys that cannot be used are skipped so the rest of the set still verifies (RFC 7517 §5).
			let decoding_key = || -> Result<(String, DecodingKey), JwkError> {
				let kid = jwk.common.key_id.clone().ok_or(JwkError::MissingKeyId)?;
				let decoding_error = |error| JwkError::DecodingError {
					key_id: kid.clone(),
					error,
				};
				let key = match &jwk.algorithm {
					AlgorithmParameters::RSA(rsa) => {
						DecodingKey::from_rsa_components(&rsa.n, &rsa.e).map_err(decoding_error)?
					},
					AlgorithmParameters::EllipticCurve(ec) => {
						DecodingKey::from_ec_components(&ec.x, &ec.y).map_err(decoding_error)?
					},
					AlgorithmParameters::OctetKeyPair(okp) => match &okp.curve {
						EllipticCurve::Ed25519 => {
							DecodingKey::from_ed_components(&okp.x).map_err(decoding_error)?
						},
						other => {
							return Err(JwkError::UnsupportedCurve {
								key_id: kid,
								curve: other.clone(),
							});
						},
					},
					other => {
						return Err(JwkError::UnexpectedAlgorithm {
							key_id: kid,
							algorithm: other.to_owned(),
						});
					},
				};
				Ok((kid, key))
			};
			let (kid, decoding_key) = match decoding_key() {
				Ok(k) => k,
				Err(err) => {
					tracing::warn!(issuer, "skipping JWK: {err}");
					continue;
				},
			};
			let supported_algorithms = match to_supported_alg(jwk.common.key_algorithm) {
				None => {
					// If they did not explicitly set the key algorithm, which is optional, then we can infer it
					// based on the algorithm properties.
					// Add each key algorithm in the correct family.
					match &jwk.algorithm {
						AlgorithmParameters::EllipticCurve(_) => {
							vec![Algorithm::ES256, Algorithm::ES384]
						},
						AlgorithmParameters::RSA(_) => {
							vec![
								Algorithm::RS256,
								Algorithm::RS384,
								Algorithm::RS512,
								Algorithm::PS256,
								Algorithm::PS384,
								Algorithm::PS512,
							]
						},
						AlgorithmParameters::OctetKeyPair(_) => {
							vec![Algorithm::EdDSA]
						},
						_ => unreachable!(),
					}
				},
				Some(explicit_alg) => {
					vec![explicit_alg]
				},
			};
			// The new() requires 1 algorithm, so just pass the first before we override it
			let mut validation = Validation::new(*supported_algorithms.first().unwrap());
			validation.validate_nbf = true;
			validation.algorithms = supported_algorithms;
			// Override required_spec_claims with the user-configured set. A configured
			// issuer or audience also implies that the corresponding claim must exist;
			// otherwise there is nothing to match against the configured value.
			// validate_exp remains true, so exp is still validated if present.
			validation.required_spec_claims = jwt_validation_options.required_claims.clone();
			validation.set_issuer(std::slice::from_ref(&issuer));
			validation.required_spec_claims.insert("iss".to_owned());
			if let Some(audiences) = audiences.as_ref().filter(|audiences| !audiences.is_empty()) {
				validation.set_audience(audiences);
				validation.required_spec_claims.insert("aud".to_owned());
			} else {
				validation.validate_aud = false;
			}

			keys.insert(
				kid,
				Jwk {
					decoding: decoding_key,
					validation,
				},
			);
		}

		if keys.is_empty() && jwk_count > 0 {
			return Err(JwkError::NoUsableKeys);
		}
		Ok(Provider {
			issuer,
			keys,
			maximum_key_age: None,
			key_freshness: None,
		})
	}
}

impl Jwt {
	pub fn from_providers(
		providers: Vec<Provider>,
		mode: Mode,
		authorization_location: AuthorizationLocation,
		preserve_token: bool,
	) -> Jwt {
		Jwt {
			mode,
			providers,
			location: authorization_location,
			preserve_token,
		}
	}
}

#[derive(Clone)]
struct Jwk {
	decoding: DecodingKey,
	validation: Validation,
}

#[derive(serde::Deserialize)]
struct UnverifiedIssuer {
	iss: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Claims {
	pub inner: Map<String, Value>,
	pub jwt: SecretString,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Claims {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"JwtClaims".into()
	}

	fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		schemars::json_schema!({
			"type": "object",
			"properties": {
				"rawToken": {
					"type": "string",
					"description": "The raw bearer token. Redacted by default; use `jwt.rawToken.unredacted()` to access the actual value."
				}
			},
			"additionalProperties": true
		})
	}
}

impl DynamicType for Claims {
	fn materialize(&self) -> cel::Value<'_> {
		self.inner.materialize()
	}

	fn field(&self, field: &str) -> Option<cel::Value<'_>> {
		match field {
			"rawToken" => Some(crate::cel::secret_string_to_value(&self.jwt)),
			_ => self.inner.field(field),
		}
	}
}

impl Serialize for Claims {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.inner.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for Claims {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let inner = Map::deserialize(deserializer)?;
		Ok(Claims {
			inner,
			jwt: SecretString::new("".into()),
		})
	}
}

impl Jwt {
	pub fn expressions(&self) -> impl Iterator<Item = &crate::cel::Expression> {
		self.location.expression().into_iter()
	}

	pub(crate) fn has_token(&self, req: &Request) -> bool {
		self.location.extract(req).is_some()
	}

	pub async fn apply(
		&self,
		log: Option<&mut RequestLog>,
		req: &mut Request,
	) -> Result<(), TokenError> {
		let Some(token) = self.location.extract(req) else {
			// In strict mode, we require a token
			if self.mode == Mode::Strict {
				dtrace::pol_result!(
					dtrace::Error,
					Apply,
					"rejected request because JWT is required but missing"
				);
				return Err(TokenError::Missing);
			}
			// Otherwise with no, don't attempt to authenticate.
			dtrace::pol_result!(
				dtrace::Info,
				Skip,
				"request has no bearer token and JWT mode is not strict"
			);
			return Ok(());
		};
		let claims = match self.validate_claims(&token) {
			Ok(claims) => claims,
			Err(e) if self.mode == Mode::Permissive => {
				dtrace::pol_result!(
					dtrace::Warn,
					Skip,
					"token verification failed ({e}), continue due to permissive mode"
				);
				return Ok(());
			},
			Err(e) => {
				dtrace::pol_result!(
					dtrace::Severity::Error,
					Apply,
					"rejected request because JWT validation failed: {e}"
				);
				return Err(e);
			},
		};

		if let Some(serde_json::Value::String(sub)) = claims.inner.get("sub")
			&& let Some(log) = log
		{
			log.jwt_sub = Some(sub.to_string());
		};
		if !self.preserve_token {
			self
				.location
				.remove(req)
				.map_err(|e| TokenError::CredentialRemoval(e.to_string()))?;
		}
		dtrace::pol_result!(
			dtrace::Severity::Info,
			Apply,
			"authenticated request with JWT claims {}",
			serde_json::to_string(&claims).unwrap_or_else(|_| "invalid claims".to_string())
		);
		// The OIDC marker describes the source of the current claims.
		req
			.extensions_mut()
			.remove::<crate::http::oidc::Authenticated>();
		req.extensions_mut().insert(claims);
		Ok(())
	}

	pub fn validate_claims(&self, token: &str) -> Result<Claims, TokenError> {
		let header = decode_header(token).map_err(|error| {
			debug!(?error, "Received token with invalid header.");

			TokenError::InvalidHeader(error)
		})?;
		let kid = header.kid.as_ref().ok_or_else(|| {
			debug!(?header, "Header is missing the `kid` attribute.");

			TokenError::MissingKeyId
		})?;

		let decode_with = |key: &Jwk| {
			decode::<Map<String, Value>>(token, &key.decoding, &key.validation)
				.map(|decoded_token| Claims {
					inner: decoded_token.claims,
					jwt: SecretString::new(token.into()),
				})
				.map_err(TokenError::Invalid)
		};

		// A kid is only unique within one issuer's JWKS, so different issuers can share a kid (Entra tenants share keys; unrelated IdPs can collide)
		// Only the provider(s) whose configured issuer has the same iss claim as the token and whose JWKS has the same kid are tried.
		// iss is read before verification to choose which providers to try. Once chosen, the iss, aud, exp, and signature are checked.
		let iss = jsonwebtoken::dangerous::insecure_decode_claims::<UnverifiedIssuer>(token)
			.ok()
			.and_then(|claims| claims.iss);

		let mut first_error = None;
		for provider in &self.providers {
			if iss.as_deref() != Some(provider.issuer.as_str()) {
				continue;
			}
			let Some(key) = provider.keys.get(kid) else {
				continue;
			};
			if provider.signing_keys_expired() {
				debug!(issuer = %provider.issuer, "Signing keys exceeded their maximum age.");
				first_error.get_or_insert(TokenError::ExpiredSigningKeys);
				continue;
			}
			match decode_with(key) {
				Ok(claims) => return Ok(claims),
				Err(error) => {
					debug!(?error, issuer = %provider.issuer, "Token is malformed or does not pass validation.");
					first_error.get_or_insert(error);
				},
			}
		}
		if let Some(error) = first_error {
			return Err(error);
		}

		// No provider has both the token's iss and kid.
		// Covers: unknown issuer, iss missing or not a string, and iss matches but kid doesn't.
		// Falls back to the original, first provider that has the kid so that the same errors are produced.
		// Its issuer does not match, so its key age is irrelevant: the token fails issuer validation.
		let key = self
			.providers
			.iter()
			.find_map(|provider| provider.keys.get(kid))
			.ok_or_else(|| {
				debug!(%kid, "Token refers to an unknown key.");

				TokenError::UnknownKeyId(kid.to_owned())
			})?;

		decode_with(key).inspect_err(|error| {
			debug!(?error, "Token is malformed or does not pass validation.");
		})
	}
}
