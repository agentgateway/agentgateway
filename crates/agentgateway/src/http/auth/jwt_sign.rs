use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use secrecy::ExposeSecret;

use super::jws::{JwtSigningAlg, SigningKey};
use super::token_cache::{
	CachedToken, TokenCache, TokenCacheKey, TokenCacheKeyDigest, reuse_margin,
};
use super::{AuthorizationLocation, jwt_claim_times, unix_timestamp_now};
use crate::resource_manager::ResourceFetcher;
use crate::serdes::{FileOrInline, load_file_or_inline};
use crate::*;

/// Default token lifetime. Keep signed tokens short-lived to limit replay
/// exposure; upstreams like Snowflake cap `exp` at one hour anyway.
const DEFAULT_TTL: Duration = Duration::from_secs(300);

/// Backdate `iat` to tolerate validators whose clocks trail the gateway.
/// Expiration still uses the configured lifetime measured from signing time.
const ISSUED_AT_BACKDATE: Duration = Duration::from_secs(10);

/// Time-based claims the signer owns; user-configured claims must not collide
/// with these. `iat` and `exp` are always set by the signer. `nbf` is not
/// emitted (validators treat `iat` as the issue time and a static `nbf` makes
/// no sense for per-request tokens) but stays reserved.
const RESERVED_CLAIMS: &[&str] = &["iat", "exp", "nbf"];

/// Signed tokens kept per configuration when reuse is enabled.
const REUSE_CACHE_CAPACITY: usize = 1024;

#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
enum JwtSignState {
	Valid(JwtSignConfig),
	Invalid {
		#[serde(rename = "translationError")]
		reason: String,
	},
}

/// Signs a short-lived JWT with a private key on each request and sends it to
/// the backend. For upstreams that require per-request keypair JWTs (e.g. the
/// Snowflake SQL API) rather than a static credential.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(transparent)]
pub struct JwtSignAuth(JwtSignState);

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct JwtSignConfig {
	#[serde(skip)]
	signing_key: SigningKey,
	#[serde(default)]
	alg: JwtSigningAlg,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	kid: Option<String>,
	claims: BTreeMap<String, serde_json::Value>,
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	claim_expressions: BTreeMap<String, Arc<crate::cel::Expression>>,
	#[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
	required_claims: BTreeSet<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[serde(with = "crate::serdes::serde_dur_option")]
	ttl: Option<Duration>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) location: Option<AuthorizationLocation>,
	/// Signed tokens keyed by their per-request claims. Owned by this configuration, so a new
	/// signing key starts with no tokens.
	#[serde(skip)]
	reuse: Option<TokenCache>,
}

/// Signs a short-lived JWT with a private key on each request and sends it to
/// the backend. For upstreams that require per-request keypair JWTs (e.g. the
/// Snowflake SQL API) rather than a static credential.
#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(rename = "JwtSignAuth"))]
pub(crate) struct LocalJwtSignAuth {
	/// PEM-encoded private signing key (RSA or EC, matching `alg`).
	#[cfg_attr(feature = "schema", schemars(with = "crate::serdes::FileOrInline"))]
	signing_key: FileOrInline,
	/// JWS signing algorithm. Defaults to RS256.
	#[serde(default)]
	alg: JwtSigningAlg,
	/// Optional JWS key ID header.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	kid: Option<String>,
	/// Static claims added to every token (e.g. iss, sub, aud). Values may be
	/// any JSON value (e.g. a string, number, bool, or array). `iat`, `exp`,
	/// and `nbf` are reserved for the signer and cannot be configured here.
	#[serde(default)]
	claims: BTreeMap<String, serde_json::Value>,
	/// Per-request claims from CEL over the request, keyed by claim name
	/// (e.g. `jwt.sub` from frontend JWT validation). Results may be any JSON
	/// value; names must not appear in `claims`, and `iat`/`exp`/`nbf` are reserved.
	#[serde(default)]
	claim_expressions: BTreeMap<String, Arc<crate::cel::Expression>>,
	/// Claims that must be present; a required expression claim that fails or
	/// yields null rejects the request. Static claims are always present, even if null.
	#[serde(default)]
	required_claims: BTreeSet<String>,
	/// Token lifetime used for `exp`. Defaults to 300s.
	#[serde(
		default,
		with = "crate::serdes::serde_dur_option",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	ttl: Option<Duration>,
	/// Where the signed token is written. Defaults to the Authorization
	/// header with a `Bearer ` prefix.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	location: Option<AuthorizationLocation>,
}

impl LocalJwtSignAuth {
	pub(crate) async fn try_into(self, resources: &ResourceFetcher) -> anyhow::Result<JwtSignAuth> {
		let pem = load_file_or_inline(&self.signing_key, resources)
			.await
			.context("failed to load jwtSign signingKey")?;
		JwtSignAuth::try_new(
			pem.trim(),
			self.alg,
			self.kid,
			self.claims,
			self.claim_expressions,
			self.required_claims,
			self.ttl,
			self.location,
		)
		.map_err(anyhow::Error::msg)
	}
}

fn validate_config(
	claims: &BTreeMap<String, serde_json::Value>,
	claim_expressions: &BTreeMap<String, Arc<crate::cel::Expression>>,
	required_claims: &BTreeSet<String>,
	ttl: Option<Duration>,
) -> Result<(), String> {
	for reserved in RESERVED_CLAIMS {
		if claims.contains_key(*reserved) || claim_expressions.contains_key(*reserved) {
			return Err(format!(
				"jwtSign claim {reserved:?} is reserved for the signer and cannot be configured"
			));
		}
		if required_claims.contains(*reserved) {
			return Err(format!(
				"jwtSign required claim {reserved:?} is reserved for the signer and cannot be required"
			));
		}
	}
	for name in claim_expressions.keys() {
		if name.is_empty() {
			return Err("jwtSign claimExpressions name must not be empty".into());
		}
		if claims.contains_key(name) {
			return Err(format!(
				"jwtSign claim {name:?} is set in both claims and claimExpressions"
			));
		}
	}
	for required in required_claims {
		if !claims.contains_key(required) && !claim_expressions.contains_key(required) {
			return Err(format!(
				"jwtSign required claim {required:?} is not configured in claims or claimExpressions"
			));
		}
	}
	if let Some(ttl) = ttl
		&& ttl.as_secs() == 0
	{
		return Err("jwtSign ttl must be at least one second".into());
	}
	Ok(())
}

fn parse_signing_key(alg: JwtSigningAlg, pem: &str) -> Result<SigningKey, String> {
	SigningKey::from_pem(alg, pem.as_bytes())
		.map_err(|e| format!("failed to parse jwtSign signingKey: {e}"))
}

impl JwtSignAuth {
	/// Returns a jwtSign configuration that always rejects requests
	pub(crate) fn new_invalid(error: String) -> Self {
		Self(JwtSignState::Invalid { reason: error })
	}

	#[allow(clippy::too_many_arguments)]
	pub fn try_new(
		signing_key_pem: &str,
		alg: JwtSigningAlg,
		kid: Option<String>,
		claims: BTreeMap<String, serde_json::Value>,
		claim_expressions: BTreeMap<String, Arc<crate::cel::Expression>>,
		required_claims: BTreeSet<String>,
		ttl: Option<Duration>,
		location: Option<AuthorizationLocation>,
	) -> Result<Self, String> {
		validate_config(&claims, &claim_expressions, &required_claims, ttl)?;
		let signing_key = parse_signing_key(alg, signing_key_pem)?;
		Ok(Self(JwtSignState::Valid(JwtSignConfig {
			signing_key,
			alg,
			kid,
			claims,
			claim_expressions,
			required_claims,
			ttl,
			location,
			reuse: None,
		})))
	}

	/// Reuses a signed token for requests with the same claims until shortly before it
	/// expires, instead of signing per request. Only for backends that accept the same JWT
	/// more than once.
	pub fn with_token_reuse(mut self) -> Self {
		if let JwtSignState::Valid(config) = &mut self.0 {
			config.reuse = Some(TokenCache::new(REUSE_CACHE_CAPACITY, None));
		}
		self
	}

	/// Evaluates the request's claims before returning, so the future does not hold the
	/// request.
	pub(super) fn sign(
		&self,
		req: &crate::http::Request,
	) -> impl Future<Output = anyhow::Result<String>> + use<'_> {
		let claims = self.config().and_then(|config| {
			let request_claims = config.evaluate_claim_expressions(req)?;
			Ok((config, request_claims))
		});
		async move {
			let (config, request_claims) = claims?;
			let Some(reuse) = &config.reuse else {
				return Ok(config.sign_claims(request_claims)?.token);
			};
			let token = reuse
				.get_or_insert_with(reuse_key(&request_claims), |_| async {
					let SignedToken { token, expires_at } = config.sign_claims(request_claims)?;
					let ttl = config.ttl.unwrap_or(DEFAULT_TTL);
					Ok::<_, anyhow::Error>(CachedToken {
						token: token.into(),
						reuse_until: expires_at.checked_sub(reuse_margin(ttl)),
					})
				})
				.await?;
			Ok(token.expose_secret().to_owned())
		}
	}

	fn config(&self) -> anyhow::Result<&JwtSignConfig> {
		match &self.0 {
			JwtSignState::Valid(config) => Ok(config),
			JwtSignState::Invalid { reason } => {
				tracing::debug!(
						error = %reason,
						"rejecting request: jwtSign configuration is invalid"
				);
				anyhow::bail!("jwtSign configuration is invalid");
			},
		}
	}

	pub(crate) fn cel_expressions(&self) -> impl Iterator<Item = &crate::cel::Expression> {
		let exprs = match &self.0 {
			JwtSignState::Valid(config) => Some(config.claim_expressions.values()),
			JwtSignState::Invalid { .. } => None,
		};
		exprs.into_iter().flatten().map(|e| e.as_ref())
	}

	pub(super) fn location(&self) -> Option<&AuthorizationLocation> {
		match &self.0 {
			JwtSignState::Valid(config) => config.location.as_ref(),
			JwtSignState::Invalid { .. } => None,
		}
	}
}

struct SignedToken {
	token: String,
	expires_at: SystemTime,
}

impl JwtSignConfig {
	/// Claims from `claim_expressions`, in name order. Fails when a required claim has no value.
	fn evaluate_claim_expressions(
		&self,
		req: &crate::http::Request,
	) -> anyhow::Result<Vec<(&str, serde_json::Value)>> {
		if self.claim_expressions.is_empty() {
			return Ok(vec![]);
		}
		let exec = crate::cel::Executor::new_request(req);
		let mut claims = Vec::with_capacity(self.claim_expressions.len());
		for (name, expression) in &self.claim_expressions {
			let value = exec.eval(expression).ok().and_then(|v| v.json().ok());
			match value {
				Some(value) if !value.is_null() => claims.push((name.as_str(), value)),
				_ => {
					if self.required_claims.contains(name) {
						anyhow::bail!("jwtSign required claim {:?} could not be evaluated", name);
					}
					tracing::debug!(
						claim = name,
						expression = expression.original_expression,
						"jwtSign claim expression produced no value; skipping claim"
					);
				},
			}
		}
		Ok(claims)
	}

	fn sign_claims(
		&self,
		request_claims: Vec<(&str, serde_json::Value)>,
	) -> anyhow::Result<SignedToken> {
		let now = unix_timestamp_now()?;
		let ttl = self.ttl.unwrap_or(DEFAULT_TTL);
		let times = jwt_claim_times(now, ttl, ISSUED_AT_BACKDATE)?;

		let mut claims = serde_json::Map::with_capacity(
			self.claims.len() + request_claims.len() + RESERVED_CLAIMS.len(),
		);
		for (key, value) in &self.claims {
			claims.insert(key.clone(), value.clone());
		}
		for (name, value) in request_claims {
			claims.insert(name.to_owned(), value);
		}
		claims.insert("iat".to_string(), times.issued_at.into());
		claims.insert("exp".to_string(), times.expires_at.into());

		let header = self.alg.header(self.kid.clone());
		let token = self
			.signing_key
			.encode(&header, &serde_json::Value::Object(claims))
			.context("failed to sign backend JWT")?;
		Ok(SignedToken {
			token,
			expires_at: UNIX_EPOCH + Duration::from_secs(times.expires_at),
		})
	}
}

/// Static claims are fixed by the configuration that owns the cache, so only the
/// per-request claims select a token.
fn reuse_key(request_claims: &[(&str, serde_json::Value)]) -> TokenCacheKey {
	let mut digest = TokenCacheKeyDigest::new();
	digest.field((request_claims.len() as u64).to_le_bytes());
	for (name, value) in request_claims {
		digest.field(name);
		digest.field(serde_json::to_vec(value).expect("JSON values always serialize"));
	}
	digest.finish()
}
