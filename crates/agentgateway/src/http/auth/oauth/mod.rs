use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tracing::{debug, trace, warn};

use super::{AuthorizationLocation, BackendAuthError};
use crate::http::jwt::Claims;
use crate::http::oauth::{TOKEN_TYPE_ACCESS, TOKEN_TYPE_ID, TOKEN_TYPE_ID_JAG, TOKEN_TYPE_JWT};
use crate::http::{Request, jwt};
use crate::mcp::auth::McpResourceChallenge;
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::serdes::schema;
use crate::telemetry::metrics::{OAuthGrant, OAuthTokenCacheLookup};
use crate::types::agent::{
	SimpleBackendReferenceWithPolicies, SimpleBackendReferenceWithPoliciesAndPath,
};
use crate::types::agent_xds::{
	Diagnostics, authorization_location, optional_authorization_location,
	permissive_cel_expression_arc, resolve_simple_reference,
};
use crate::types::proto::{ProtoError, agent as proto};
use crate::{apply, cel, schema_enum};

mod cache;
pub(crate) mod client_auth;
mod client_credentials;
mod cross_app_access;
mod transport;

use cache::InMemoryTokenCache;
pub use client_auth::{OAuthClientAuth, OAuthClientAuthMethod, PrivateKeyJwt};
pub use client_credentials::OAuthClientCredentialsAuth;
pub(super) use client_credentials::apply_client_credentials;
pub use cross_app_access::CrossAppAccessAuth;
pub(crate) use transport::FetchError;

/// Exchanges the incoming request's token for a backend access token at an OAuth 2.0 token
/// endpoint, using RFC 8693 token exchange or an RFC 7523 JWT bearer grant. Responses are cached.
#[apply(schema!)]
pub struct OAuthTokenExchangeAuth {
	// ----- Token endpoint -----
	/// Backend serving the RFC 8693 token endpoint and policies used when connecting to it.
	/// A `host` URL may include the token endpoint path, such as `https://auth.example.com/oauth/token`.
	#[serde(flatten)]
	target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	path: String,

	// ----- Grant and incoming tokens -----
	/// Selects which RFC the request follows; defaults to token exchange (RFC 8693).
	#[serde(default)]
	grant_type: OAuthGrantType,
	/// Where the subject token is read from, and its token type. Defaults to the
	/// Authorization Bearer header with token type access_token.
	#[serde(default)]
	subject_token: TokenSpec,
	/// RFC 8693 delegation actor token. Token-exchange grant only.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	actor_token: Option<ActorTokenSpec>,

	// ----- Token request parameters -----
	/// `audience` parameters naming the target services at the authorization server.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	audiences: Vec<String>,
	/// `scope` values for the requested token, sent space-delimited.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	scopes: Vec<String>,
	/// `resource` parameters with the target service URIs.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	resources: Vec<String>,
	/// `requested_token_type` parameter. When unset it is omitted from the request
	/// (RFC 8693 makes it optional). Some providers (e.g. Auth0 custom token exchange)
	/// reject an explicit access_token value paired with a custom `subject_token_type`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	requested_token_type: Option<OAuthTokenType>,
	/// Client authentication used when calling the token endpoint.
	/// When unset, no client authentication fields are sent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	client_auth: Option<OAuthClientAuth>,
	/// Extra form parameters appended to the token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	additional_params: BTreeMap<String, Arc<cel::Expression>>,

	// ----- Output and runtime behavior -----
	/// Where to place the exchanged token in the backend request. Defaults to the
	/// Authorization header with a "Bearer " prefix. The CEL `expression` source is
	/// not valid here (it cannot insert).
	#[serde(default)]
	authorization_location: AuthorizationLocation,

	/// Response cache configuration. Defaults to an in-memory cache with 8192 entries and a 300s
	/// TTL when the token endpoint omits `expires_in`. Set `maxEntries` to 0 to disable.
	#[serde(
		default = "default_token_cache",
		deserialize_with = "deserialize_token_cache",
		skip_serializing
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<TokenCacheConfig>"))]
	cache: Option<InMemoryTokenCache>,

	// --- internal ---
	// Optional RFC 7523 jwt-bearer hop used internally by ID-JAG.
	#[serde(skip)]
	chained_exchange: Option<ChainedExchange>,
}

#[serde_with::serde_as]
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ChainedExchange {
	/// Backend serving the chained RFC 7523 token endpoint and policies used when connecting to it.
	#[serde(flatten)]
	target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	path: String,
	/// Client authentication used when calling the chained token endpoint.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	client_auth: Option<OAuthClientAuth>,
	/// `audience` parameters naming the target services at the authorization server.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	audiences: Vec<String>,
	/// `scope` values for the requested token, sent space-delimited.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	scopes: Vec<String>,
	/// `resource` parameters with the target service URIs.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	resources: Vec<String>,
	/// Extra form parameters appended to the chained token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	additional_params: BTreeMap<String, Arc<cel::Expression>>,
}

impl ChainedExchange {
	fn validate_load(&self) -> Result<(), String> {
		if !self.path.is_empty() && !self.path.starts_with('/') {
			return Err(format!(
				"chained_exchange.path {:?} must start with /",
				self.path
			));
		}
		validate_token_endpoint_path(&self.target, &self.path)?;
		if let Some(client_auth) = &self.client_auth {
			client_auth.validate_load()?;
		}
		warn_on_invalid_resources("chained oauth token exchange", &self.resources);
		warn_on_invalid_scopes("chained oauth token exchange scopes", &self.scopes);
		validate_additional_params(&self.additional_params)?;
		Ok(())
	}

	fn evaluate_additional_params(&self, req: &Request) -> anyhow::Result<Vec<(String, String)>> {
		evaluate_additional_params(&self.additional_params, req)
	}
}

fn validate_token_endpoint_path(
	target: &SimpleBackendReferenceWithPoliciesAndPath,
	path: &str,
) -> Result<(), String> {
	if target.path.is_some() && !path.is_empty() {
		return Err("path must not be set when the host URL includes a path".into());
	}
	Ok(())
}

/// Spec-defined form parameters that `additional_params` must not override.
const RESERVED_FORM_PARAMS: &[&str] = &[
	"grant_type",
	"subject_token",
	"subject_token_type",
	"actor_token",
	"actor_token_type",
	"assertion",
	"audience",
	"resource",
	"scope",
	"requested_token_type",
	"client_id",
	"client_secret",
	"client_assertion",
	"client_assertion_type",
];

impl OAuthTokenExchangeAuth {
	pub(crate) fn validate_load(&self) -> Result<(), String> {
		if !self.path.is_empty() && !self.path.starts_with('/') {
			return Err(format!("path {:?} must start with /", self.path));
		}
		validate_token_endpoint_path(&self.target, &self.path)?;
		if self.grant_type == OAuthGrantType::JwtBearer {
			if self.requested_token_type.is_some() {
				return Err("requested_token_type is only valid with the token-exchange grant".into());
			}
			if self.actor_token.is_some() {
				return Err("actor_token is only valid with the token-exchange grant".into());
			}
		}
		if let Some(actor_token) = &self.actor_token {
			actor_token.validate_load()?;
		}
		if let Some(client_auth) = &self.client_auth {
			client_auth.validate_load()?;
		}
		if let Some(OAuthTokenType::Custom(token_type)) = &self.requested_token_type {
			return Err(format!(
				"unsupported requested_token_type {token_type:?}; custom token types are only supported for subject_token and actor_token"
			));
		}

		warn_on_invalid_resources("oauth token exchange", &self.resources);
		warn_on_invalid_scopes("oauth token exchange scopes", &self.scopes);
		validate_additional_params(&self.additional_params)?;

		if let Some(chained_exchange) = &self.chained_exchange {
			chained_exchange.validate_load()?;
			if self.grant_type != OAuthGrantType::TokenExchange {
				return Err("chained_exchange is only valid with the token-exchange grant".into());
			}
			if self.requested_token_type != Some(OAuthTokenType::IdJag) {
				return Err("chained_exchange currently requires requested_token_type id-jag".into());
			}
		}
		if self.requested_token_type == Some(OAuthTokenType::IdJag) {
			if self.chained_exchange.is_none() {
				return Err(
					"requested_token_type id-jag is only supported by backendAuth.crossAppAccess".into(),
				);
			}
			if self.audiences.is_empty() {
				return Err("requested_token_type id-jag requires at least one audience".into());
			}
		}

		if matches!(
			self.authorization_location,
			AuthorizationLocation::Expression { .. }
		) {
			return Err("expression auth location is only supported for credential extraction".into());
		}
		if matches!(
			self.authorization_location,
			AuthorizationLocation::QueryParameter { .. }
		) {
			warn!(
				"oauth token exchange is configured to forward the exchanged bearer token in a URI query parameter; OAuth 2.1 omits this bearer-token usage and future versions may reject it"
			);
		}
		Ok(())
	}

	pub(crate) fn from_proto(
		t: proto::OAuthTokenExchange,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		use proto::o_auth_token_exchange::GrantType;

		let target = resolve_simple_reference(t.token_endpoint.as_ref());
		let policies =
			crate::types::agent_xds::backend_policies_from_proto(&t.inline_policies, diagnostics)?;
		let path = t.token_endpoint_path.unwrap_or_default();

		let grant_type = match GrantType::try_from(t.grant_type) {
			Ok(GrantType::Unspecified | GrantType::TokenExchange) => OAuthGrantType::TokenExchange,
			Ok(GrantType::JwtBearer) => OAuthGrantType::JwtBearer,
			Err(_) => return Err(ProtoError::EnumParse("unknown oauth grant type".into())),
		};

		let subject_token = t
			.subject_token
			.map(|s| token_spec_from_proto(s, diagnostics))
			.transpose()?
			.unwrap_or_default();

		let actor_token = t
			.actor_token
			.map(|s| actor_token_from_proto(s, diagnostics))
			.transpose()?;

		let requested_token_type = match t.requested_token_type {
			Some(token_type) if !token_type.is_empty() => Some(proto_requested_token_type(
				"requested_token_type",
				&token_type,
			)?),
			_ => None,
		};
		if requested_token_type == Some(OAuthTokenType::IdJag) {
			return Err(ProtoError::Generic(
				"requested_token_type id-jag is only supported by local backendAuth.crossAppAccess".into(),
			));
		}

		let client_auth = t.client_auth.map(OAuthClientAuth::try_from).transpose()?;

		let authorization_location =
			optional_authorization_location(t.authorization_location.as_ref())?.unwrap_or_default();

		let additional_params = t
			.additional_params
			.into_iter()
			.map(|(k, v)| {
				let expr = permissive_cel_expression_arc(
					diagnostics,
					format!("backendAuth.oauth.additionalParams.{k}"),
					v,
				);
				(k, expr)
			})
			.collect::<BTreeMap<_, _>>();

		let cache = token_cache_from_proto(t.cache)?;

		let auth = Self {
			target: SimpleBackendReferenceWithPoliciesAndPath {
				target: SimpleBackendReferenceWithPolicies {
					target: Arc::new(target),
					policies,
				},
				path: None,
			},
			path,
			grant_type,
			subject_token,
			actor_token,
			audiences: t.audiences,
			scopes: t.scopes,
			resources: t.resources,
			requested_token_type,
			client_auth,
			additional_params,
			chained_exchange: None,
			authorization_location,
			cache,
		};
		auth.validate_load().map_err(ProtoError::Generic)?;
		Ok(auth)
	}

	fn requested_token_type_param(&self) -> Option<OAuthTokenType> {
		match self.grant_type {
			OAuthGrantType::TokenExchange => self.requested_token_type.clone(),
			OAuthGrantType::JwtBearer => None,
		}
	}

	// We expect the authorization server to issue exactly the token type we
	// requested, so the expected issued type mirrors the requested param.
	fn expected_issued_token_type(&self) -> Option<OAuthTokenType> {
		self.requested_token_type_param()
	}

	pub(super) fn cel_expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self
			.subject_token
			.source
			.expression()
			.into_iter()
			.chain(
				self
					.actor_token
					.as_ref()
					.and_then(|actor| actor.source.expression()),
			)
			.chain(self.additional_params.values().map(Arc::as_ref))
	}

	/// Evaluate the configured `additional_params` CEL expressions against the
	/// incoming request. Fails closed if any expression errors or is not a string.
	fn evaluate_additional_params(&self, req: &Request) -> anyhow::Result<Vec<(String, String)>> {
		evaluate_additional_params(&self.additional_params, req)
	}

	fn build_token_request_input(&self, req: &Request) -> Result<TokenRequestInput, ProxyError> {
		// Extract everything up front so a bad request fails before we touch it.
		let subject_token =
			extract_subject_token(&self.subject_token.source, req).ok_or_else(|| {
				debug!(source=?self.subject_token.source, "oauth token exchange subject token missing");
				ProxyError::InvalidRequest
			})?;
		// The subject token need not pass through a JWT policy. Decode JWT-shaped tokens directly so
		// an expired credential still produces the 401 clients use to refresh. This is only a local
		// expiry check, not a trust decision; the authorization server still validates the token.
		let not_after = unverified_jwt_expiry(&subject_token);
		if not_after.is_some_and(|exp| exp <= SystemTime::now()) {
			let err = ProxyError::JwtAuthenticationFailure(jwt::TokenError::Invalid(
				jsonwebtoken::errors::ErrorKind::ExpiredSignature.into(),
			));
			return Err(McpResourceChallenge::wrap(req, err));
		}
		let actor = self
			.actor_token
			.as_ref()
			.map(|spec| actor_token_from_request(spec, req, &subject_token))
			.transpose()?;
		let extra_params = self.evaluate_additional_params(req).map_err(|e| {
			debug!("oauth token exchange additional parameter evaluation failed: {e}");
			ProxyError::InvalidRequest
		})?;
		let chained_extra_params = self
			.chained_exchange
			.as_ref()
			.map(|chained_exchange| chained_exchange.evaluate_additional_params(req))
			.transpose()
			.map_err(|e| {
				debug!("oauth chained token exchange additional parameter evaluation failed: {e}");
				ProxyError::InvalidRequest
			})?
			.unwrap_or_default();

		let grant = match self.grant_type {
			OAuthGrantType::TokenExchange => TokenGrantInput::TokenExchange {
				subject: TypedToken {
					token: subject_token.into(),
					token_type: self.subject_token.token_type.clone(),
				},
				actor,
				chained_extra_params,
			},
			OAuthGrantType::JwtBearer => {
				debug_assert!(
					actor.is_none() && self.chained_exchange.is_none(),
					"validate_load rejects actor tokens and chained exchanges for jwt-bearer"
				);
				TokenGrantInput::JwtBearer {
					assertion: subject_token.into(),
				}
			},
		};
		Ok(TokenRequestInput {
			grant,
			extra_params,
			not_after,
		})
	}

	fn insert_exchanged_token(
		&self,
		req: &mut Request,
		access_token: &str,
	) -> Result<bool, ProxyError> {
		::http::HeaderValue::try_from(access_token).map_err(BackendAuthError::credential_provider)?;

		// Replace the original credentials with the backend's.
		self
			.subject_token
			.source
			.remove(req)
			.map_err(BackendAuthError::local)?;

		if let Some(actor) = &self.actor_token {
			actor.source.remove(req).map_err(BackendAuthError::local)?;
		}

		super::insert_local_auth(&self.authorization_location, req, access_token)?;

		Ok(true)
	}
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum OAuthGrantType {
	/// RFC 8693 token exchange; the subject token is sent as `subject_token`.
	#[default]
	TokenExchange,
	/// RFC 7523; the subject token is sent as the `assertion`.
	JwtBearer,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
enum OAuthTokenType {
	#[default]
	AccessToken,
	Jwt,
	IdToken,
	IdJag,
	Custom(String),
}

impl OAuthTokenType {
	fn from_urn(token_type: &str) -> Option<Self> {
		match token_type {
			TOKEN_TYPE_ACCESS => Some(Self::AccessToken),
			TOKEN_TYPE_JWT => Some(Self::Jwt),
			TOKEN_TYPE_ID => Some(Self::IdToken),
			TOKEN_TYPE_ID_JAG => Some(Self::IdJag),
			_ if is_oauth_absolute_uri(token_type) => Some(Self::Custom(token_type.into())),
			_ => None,
		}
	}

	fn supported_requested_from_urn(token_type: &str) -> Option<Self> {
		match token_type {
			TOKEN_TYPE_ACCESS => Some(Self::AccessToken),
			TOKEN_TYPE_JWT => Some(Self::Jwt),
			TOKEN_TYPE_ID => Some(Self::IdToken),
			TOKEN_TYPE_ID_JAG => Some(Self::IdJag),
			_ => None,
		}
	}

	fn as_str(&self) -> &str {
		match self {
			Self::AccessToken => TOKEN_TYPE_ACCESS,
			Self::Jwt => TOKEN_TYPE_JWT,
			Self::IdToken => TOKEN_TYPE_ID,
			Self::IdJag => TOKEN_TYPE_ID_JAG,
			Self::Custom(token_type) => token_type,
		}
	}
}

impl serde::Serialize for OAuthTokenType {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		serializer.serialize_str(self.as_str())
	}
}

impl<'de> serde::Deserialize<'de> for OAuthTokenType {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let token_type = <String as serde::Deserialize>::deserialize(deserializer)?;
		Self::from_urn(&token_type).ok_or_else(|| {
			serde::de::Error::custom(format!(
				"OAuth token type must be an absolute URI without a fragment, got {token_type:?}"
			))
		})
	}
}

#[derive(Default)]
#[apply(schema!)]
pub struct TokenSpec {
	/// Where the token is read from in the incoming request. The CEL `expression`
	/// source is permitted (extraction only).
	#[serde(default)]
	source: AuthorizationLocation,
	/// RFC 8693 token type URN; when omitted defaults to access_token
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	token_type: OAuthTokenType,
}

#[apply(schema!)]
pub struct ActorTokenSpec {
	/// Where the actor token is read from in the incoming request. The CEL
	/// `expression` source is permitted (extraction only). Unlike subject tokens,
	/// actor tokens have no default source.
	source: AuthorizationLocation,
	/// RFC 8693 actor token type URN; when omitted defaults to access_token and is still sent
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	token_type: OAuthTokenType,
	/// Enforce that the subject's `may_act` claim authorizes the actor before exchanging.
	#[serde(default)]
	enforce_may_act: bool,
}

impl ActorTokenSpec {
	fn validate_load(&self) -> Result<(), String> {
		if self.enforce_may_act && self.token_type != OAuthTokenType::Jwt {
			return Err(format!(
				"actor_token.enforce_may_act requires actor_token.token_type {TOKEN_TYPE_JWT}"
			));
		}
		Ok(())
	}
}

#[derive(Default)]
#[apply(schema!)]
struct TokenCacheConfig {
	/// Maximum number of token exchange responses to keep in the cache. Set to 0 to disable.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	max_entries: Option<usize>,
	/// TTL used when the token endpoint omits `expires_in`. Defaults to 300s.
	#[serde(
		default,
		with = "crate::serdes::serde_dur_option",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	default_ttl: Option<Duration>,
}

impl TokenCacheConfig {
	fn into_cache<N: Clone>(self) -> Option<InMemoryTokenCache<N>> {
		let max_entries = match self.max_entries {
			Some(0) => return None,
			Some(max_entries) => max_entries,
			None => cache::DEFAULT_CACHE_CAPACITY,
		};
		let default_ttl = self
			.default_ttl
			.filter(|d| !d.is_zero())
			.unwrap_or(cache::DEFAULT_CACHE_TTL);
		Some(InMemoryTokenCache::with_rejections(
			max_entries,
			default_ttl,
			None,
		))
	}
}

fn default_token_cache<N: Clone>() -> Option<InMemoryTokenCache<N>> {
	Some(InMemoryTokenCache::default())
}

fn deserialize_token_cache<'de, D, N: Clone>(
	deserializer: D,
) -> Result<Option<InMemoryTokenCache<N>>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	use serde::Deserialize;

	let cache = Option::<TokenCacheConfig>::deserialize(deserializer)?;
	Ok(cache.unwrap_or_default().into_cache())
}

fn token_cache_config_from_proto(
	cache: Option<proto::o_auth_token_exchange::TokenCache>,
) -> Result<TokenCacheConfig, ProtoError> {
	let Some(in_memory) = cache.and_then(|c| c.in_memory) else {
		return Ok(TokenCacheConfig::default());
	};

	Ok(TokenCacheConfig {
		max_entries: in_memory
			.max_entries
			.map(|max_entries| max_entries as usize),
		default_ttl: in_memory
			.default_ttl
			.and_then(|d| Duration::try_from(d).ok()),
	})
}

fn token_cache_from_proto<N: Clone>(
	cache: Option<proto::o_auth_token_exchange::TokenCache>,
) -> Result<Option<InMemoryTokenCache<N>>, ProtoError> {
	Ok(token_cache_config_from_proto(cache)?.into_cache())
}

fn token_spec_from_proto(
	spec: proto::o_auth_token_exchange::TokenSpec,
	diagnostics: &mut Diagnostics,
) -> Result<TokenSpec, ProtoError> {
	Ok(TokenSpec {
		source: authorization_location(
			diagnostics,
			"backendAuth.oauth.subjectToken.source",
			spec.source.as_ref(),
			AuthorizationLocation::default(),
		)?,
		token_type: if spec.token_type.is_empty() {
			OAuthTokenType::default()
		} else {
			proto_token_type("subject_token.token_type", &spec.token_type)?
		},
	})
}

fn actor_token_from_proto(
	spec: proto::o_auth_token_exchange::ActorToken,
	diagnostics: &mut Diagnostics,
) -> Result<ActorTokenSpec, ProtoError> {
	// Unlike the subject token, the actor token has no default source: it must be
	// explicit so actor and subject can't accidentally be the same credential.
	if spec.source.is_none() {
		return Err(ProtoError::Generic(
			"oauth token exchange actor_token.source must be set".into(),
		));
	}
	Ok(ActorTokenSpec {
		source: authorization_location(
			diagnostics,
			"backendAuth.oauth.actorToken.source",
			spec.source.as_ref(),
			AuthorizationLocation::default(),
		)?,
		token_type: if spec.token_type.is_empty() {
			OAuthTokenType::default()
		} else {
			proto_token_type("actor_token.token_type", &spec.token_type)?
		},
		enforce_may_act: spec.enforce_may_act,
	})
}

fn validate_additional_params(
	params: &BTreeMap<String, Arc<cel::Expression>>,
) -> Result<(), String> {
	for key in params.keys() {
		if RESERVED_FORM_PARAMS
			.iter()
			.any(|reserved| reserved.eq_ignore_ascii_case(key))
		{
			return Err(format!(
				"additional parameter {key:?} overrides a reserved OAuth parameter"
			));
		}
	}
	Ok(())
}

fn warn_on_invalid_resources(context: &str, resources: &[String]) {
	for resource in resources {
		if !is_oauth_absolute_uri(resource) {
			warn!(
				resource,
				"{context} resource is not an absolute URI without a fragment; future OAuth 2.1 compliance enforcement may reject it"
			);
		}
	}
}

// RFC 8707 resource identifiers and RFC 8693 token type identifiers must both be
// absolute URIs without a fragment.
fn is_oauth_absolute_uri(value: &str) -> bool {
	url::Url::parse(value)
		.map(|url| url.fragment().is_none())
		.unwrap_or(false)
}

fn warn_on_invalid_scopes(context: &str, scopes: &[String]) {
	for scope in scopes {
		if !is_valid_scope_token(scope) {
			warn!(
				scope,
				"{context} contains an invalid OAuth scope-token; scopes must be non-empty and free of spaces, quotes, backslashes, control characters, and non-ASCII characters; future OAuth 2.1 compliance enforcement may reject it"
			);
		}
	}
}

fn is_valid_scope_token(scope: &str) -> bool {
	!scope.is_empty()
		&& scope
			.bytes()
			.all(|b| b == 0x21 || (0x23..=0x5b).contains(&b) || (0x5d..=0x7e).contains(&b))
}

fn evaluate_additional_params(
	params: &BTreeMap<String, Arc<cel::Expression>>,
	req: &Request,
) -> anyhow::Result<Vec<(String, String)>> {
	let exec = cel::Executor::new_request(req);
	params
		.iter()
		.map(|(k, expr)| {
			let value = exec
				.eval(expr)
				.ok()
				.ok_or_else(|| anyhow::anyhow!("additional parameter {k} CEL evaluation failed"))?;
			let value = value
				.as_str()
				.ok()
				.ok_or_else(|| anyhow::anyhow!("additional parameter {k} did not evaluate to a string"))?
				.into_owned();
			Ok((k.clone(), value))
		})
		.collect()
}

/// Per-request inputs to a token request, assembled by the dispatch layer so the
/// request itself stays request-free.
#[derive(Clone)]
struct TokenRequestInput {
	grant: TokenGrantInput,
	extra_params: Vec<(String, String)>,
	/// Unverified `exp` of the incoming credential, which bounds reuse of the issued token.
	not_after: Option<SystemTime>,
}

#[derive(Clone)]
enum TokenGrantInput {
	ClientCredentials,
	TokenExchange {
		subject: TypedToken,
		/// RFC 8693 delegation actor token, when configured.
		actor: Option<TypedToken>,
		/// Parameters for the chained jwt-bearer request, when configured.
		chained_extra_params: Vec<(String, String)>,
	},
	JwtBearer {
		assertion: SecretString,
	},
}

impl TokenGrantInput {
	fn metric_label(&self) -> OAuthGrant {
		match self {
			Self::ClientCredentials => OAuthGrant::client_credentials,
			Self::TokenExchange { .. } => OAuthGrant::token_exchange,
			Self::JwtBearer { .. } => OAuthGrant::jwt_bearer,
		}
	}
}

#[derive(Clone, Debug)]
struct TypedToken {
	token: SecretString,
	token_type: OAuthTokenType,
}

#[derive(Clone, Debug)]
pub(crate) struct TokenExchangeClient {
	cache: InMemoryTokenCache,
	timeout: Duration,
	response_limit: usize,
}

pub(crate) struct TokenExchangeRequest<'a> {
	pub endpoint: &'a str,
	pub subject_token: SecretString,
	pub audiences: &'a [String],
	pub scopes: &'a [String],
	pub resources: &'a [String],
	pub requested_token_type: Option<&'a str>,
	pub additional_parameters: &'a [(String, String)],
}

impl TokenExchangeClient {
	pub(crate) fn new(default_ttl: Duration, timeout: Duration, response_limit: usize) -> Self {
		Self {
			cache: InMemoryTokenCache::new(cache::DEFAULT_CACHE_CAPACITY, default_ttl),
			timeout,
			response_limit,
		}
	}

	pub(crate) async fn exchange(
		&self,
		client: &PolicyClient,
		request: TokenExchangeRequest<'_>,
	) -> Result<SecretString, FetchError> {
		let mut audiences = request.audiences.to_vec();
		audiences.sort_unstable();
		let mut scopes = request.scopes.to_vec();
		scopes.sort_unstable();
		let mut resources = request.resources.to_vec();
		resources.sort_unstable();
		let requested_token_type = request
			.requested_token_type
			.map(|token_type| {
				OAuthTokenType::from_urn(token_type).ok_or_else(|| {
					BackendAuthError::local(anyhow::anyhow!(
						"invalid requested token type {token_type:?}"
					))
				})
			})
			.transpose()?;
		let input = TokenRequestInput {
			not_after: unverified_jwt_expiry(request.subject_token.expose_secret()),
			grant: TokenGrantInput::TokenExchange {
				subject: TypedToken {
					token: request.subject_token,
					token_type: OAuthTokenType::Jwt,
				},
				actor: None,
				chained_extra_params: vec![],
			},
			extra_params: request.additional_parameters.to_vec(),
		};
		let spec = transport::TokenRequestSpec::at_uri(
			request.endpoint,
			&audiences,
			&scopes,
			&resources,
			requested_token_type,
		);
		self
			.cache
			.get_or_insert_with_spec(&input, &spec, &client.inputs.metrics, || {
				transport::request_token_at_uri(client, &spec, &input, self.timeout, self.response_limit)
			})
			.await
	}
}

pub(super) async fn apply_token_exchange(
	inputs: &Arc<crate::ProxyInputs>,
	auth: &OAuthTokenExchangeAuth,
	req: &mut Request,
) -> Result<bool, ProxyError> {
	let client = PolicyClient::new(inputs.clone()).with_parent(req);

	let access_token = fetch_token(&client, auth, auth.build_token_request_input(req)?)
		.await
		.map_err(FetchError::into_proxy_error)?;

	let explicit = auth.insert_exchanged_token(req, access_token.expose_secret())?;
	trace!("attached oauth exchanged access token");
	Ok(explicit)
}

pub(super) async fn apply_identity_assertion(
	inputs: &Arc<crate::ProxyInputs>,
	auth: &CrossAppAccessAuth,
	req: &mut Request,
) -> Result<bool, ProxyError> {
	let oauth = auth.oauth_token_exchange();
	let client = PolicyClient::new(inputs.clone()).with_parent(req);

	trace!(audience = %auth.audience(), "performing ID-JAG identity assertion exchange");
	let access_token = fetch_token(&client, oauth, oauth.build_token_request_input(req)?)
		.await
		.map_err(FetchError::into_proxy_error)?;

	let explicit = oauth.insert_exchanged_token(req, access_token.expose_secret())?;
	trace!("attached ID-JAG exchanged access token");
	Ok(explicit)
}

pub(super) fn extract_subject_token(
	source: &AuthorizationLocation,
	req: &Request,
) -> Option<String> {
	source
		.extract(req)
		.filter(|t| !t.trim().is_empty())
		.map(Cow::into_owned)
}

fn actor_token_from_request(
	spec: &ActorTokenSpec,
	req: &Request,
	subject_token: &str,
) -> Result<TypedToken, ProxyError> {
	let token = spec
		.source
		.extract(req)
		.map(|token| token.into_owned())
		.ok_or_else(|| {
			debug!("oauth token exchange actor token missing");
			ProxyError::InvalidRequest
		})?;
	if spec.enforce_may_act && !may_act_authorizes(req, subject_token, &token) {
		debug!("oauth token exchange actor is not authorized by the subject's may_act claim");
		return Err(ProxyError::AuthorizationFailed);
	}
	Ok(TypedToken {
		token: token.into(),
		token_type: spec.token_type.clone(),
	})
}

fn may_act_authorizes(req: &Request, subject_token: &str, actor_token: &str) -> bool {
	let Some(may_act) = subject_may_act_claim(req, subject_token) else {
		return false;
	};
	if may_act.is_empty() {
		// vacuously true otherwise: `all()` over an empty map would authorize any actor.
		return false;
	}
	let Some(actor_claims) = decode_unverified_jwt_claims::<Map<String, Value>>(actor_token) else {
		return false;
	};
	may_act
		.iter()
		.all(|(k, expected)| claim_satisfies(actor_claims.get(k), expected))
}

fn subject_may_act_claim<'a>(
	req: &'a Request,
	subject_token: &str,
) -> Option<Cow<'a, Map<String, Value>>> {
	let validated_claims = req
		.extensions()
		.get::<Claims>()
		.filter(|claims| claims.jwt.expose_secret() == subject_token);
	if let Some(claims) = validated_claims {
		return may_act_claim_from_value(claims.inner.get("may_act")).map(Cow::Borrowed);
	}

	#[derive(serde::Deserialize)]
	struct SubjectMayActClaim {
		may_act: Option<Value>,
	}
	let claims = decode_unverified_jwt_claims::<SubjectMayActClaim>(subject_token)?;
	may_act_claim_from_value(claims.may_act.as_ref()).map(|may_act| Cow::Owned(may_act.clone()))
}

fn may_act_claim_from_value(value: Option<&Value>) -> Option<&Map<String, Value>> {
	match value? {
		Value::Object(may_act) => Some(may_act),
		_ => {
			debug!("oauth token exchange subject may_act claim must be an object");
			None
		},
	}
}

// Decodes JWT-shaped tokens without signature or expiry validation. This is not
// a trust boundary; callers use it only for best-effort local checks.
fn decode_unverified_jwt_claims<T: DeserializeOwned>(token: &str) -> Option<T> {
	jsonwebtoken::dangerous::insecure_decode::<T>(token)
		.ok()
		.map(|decoded| decoded.claims)
}

/// `exp` of a JWT-shaped token, decoded without signature or expiry validation. Opaque tokens,
/// a missing or non-numeric `exp`, and times too far ahead to represent give `None`. Callers
/// use it only to reject a credential or shorten reuse, never to extend trust.
fn unverified_jwt_expiry(token: &str) -> Option<SystemTime> {
	#[derive(serde::Deserialize)]
	struct ExpClaim {
		exp: Option<f64>,
	}
	let exp = decode_unverified_jwt_claims::<ExpClaim>(token)?.exp?;
	// NumericDate allows fractional seconds; times before the epoch are long expired.
	let since_epoch = Duration::try_from_secs_f64(exp.max(0.0)).ok()?;
	UNIX_EPOCH.checked_add(since_epoch)
}

fn claim_satisfies(actor_value: Option<&Value>, expected: &Value) -> bool {
	match expected {
		Value::Array(allowed) => actor_value.is_some_and(|v| allowed.contains(v)),
		_ => actor_value == Some(expected),
	}
}

fn proto_token_type(field: &str, token_type: &str) -> Result<OAuthTokenType, ProtoError> {
	OAuthTokenType::from_urn(token_type)
		.ok_or_else(|| ProtoError::Generic(format!("unsupported {field} {token_type:?}")))
}

fn proto_requested_token_type(field: &str, token_type: &str) -> Result<OAuthTokenType, ProtoError> {
	OAuthTokenType::supported_requested_from_urn(token_type)
		.ok_or_else(|| ProtoError::Generic(format!("unsupported {field} {token_type:?}")))
}

async fn fetch_token(
	client: &PolicyClient,
	auth: &OAuthTokenExchangeAuth,
	input: TokenRequestInput,
) -> Result<SecretString, FetchError> {
	match auth.cache.as_ref() {
		Some(cache) => {
			cache
				.get_or_insert_with(&input, &client.inputs.metrics, || {
					trace!("token exchange cache miss");
					fetch_token_uncached(client, auth, &input)
				})
				.await
		},
		None => {
			cache::record_lookup(
				&client.inputs.metrics,
				input.grant.metric_label(),
				OAuthTokenCacheLookup::disabled,
			);
			Ok(
				fetch_token_uncached(client, auth, &input)
					.await?
					.access_token,
			)
		},
	}
}

async fn fetch_token_uncached(
	client: &PolicyClient,
	auth: &OAuthTokenExchangeAuth,
	input: &TokenRequestInput,
) -> Result<transport::TokenEndpointResponse, FetchError> {
	let first = transport::request_token_via_backend(
		client,
		&transport::ConfiguredTokenEndpoint::from(auth),
		input,
	)
	.await?;
	let Some(chained_exchange) = &auth.chained_exchange else {
		return Ok(first);
	};
	let TokenGrantInput::TokenExchange {
		chained_extra_params,
		..
	} = &input.grant
	else {
		unreachable!("validate_load requires the token-exchange grant for a chained exchange");
	};
	// The chained request is never cached on its own, so its reuse bound is unused.
	let chained_req = TokenRequestInput {
		grant: TokenGrantInput::JwtBearer {
			assertion: first.access_token,
		},
		extra_params: chained_extra_params.clone(),
		not_after: None,
	};
	transport::request_token_via_backend(
		client,
		&transport::ConfiguredTokenEndpoint::from(chained_exchange),
		&chained_req,
	)
	.await
	.map_err(FetchError::chained_exchange)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
