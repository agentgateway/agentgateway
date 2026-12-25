use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tracing::{debug, trace, warn};

use super::{AuthorizationLocation, BackendAuthError};
use crate::http::jwt::Claims;
use crate::http::oauth::{
	TOKEN_TYPE_ACCESS, TOKEN_TYPE_ID, TOKEN_TYPE_ID_JAG, TOKEN_TYPE_JWT, TOKEN_TYPE_WAG,
};
use crate::http::{Request, jwt};
use crate::mcp::auth::McpResourceChallenge;
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::serdes::schema;
use crate::types::agent::{
	SimpleBackendReferenceWithPolicies, SimpleBackendReferenceWithPoliciesAndPath,
};
use crate::types::agent_xds::{
	Diagnostics, authorization_location, optional_authorization_location,
	permissive_cel_expression_arc, resolve_simple_reference,
};
use crate::types::proto::{ProtoError, agent as proto};
use crate::{apply, cel, schema_enum};

mod actor_token_file;
mod cache;
pub(crate) mod client_auth;
mod client_credentials;
mod cross_app_access;
mod grant;
mod transport;
mod workload_authorization_grant;

use actor_token_file::ActorTokenFile;
use cache::InMemoryTokenCache;
pub use client_auth::{OAuthClientAuth, OAuthClientAuthMethod, PrivateKeyJwt};
pub use client_credentials::OAuthClientCredentialsAuth;
pub(super) use client_credentials::apply_client_credentials;
pub use cross_app_access::{CrossAppAccessAuth, CrossAppAccessProfile};
use grant::GrantProfile;
pub(crate) use transport::FetchError;
pub use workload_authorization_grant::WorkloadAuthorizationGrantAuth;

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
	#[serde(skip)]
	grant_redemption: Option<GrantRedemption>,
}

#[serde_with::serde_as]
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct GrantRedemption {
	/// Determines which grant the first exchange may return.
	#[serde(skip)]
	profile: GrantProfile,
	/// Backend serving the grant redemption token endpoint and policies used when connecting to it.
	#[serde(flatten)]
	target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	path: String,
	/// Client authentication used when calling the grant redemption token endpoint.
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
	/// Extra form parameters appended to the grant redemption token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	additional_params: BTreeMap<String, Arc<cel::Expression>>,
}

impl GrantRedemption {
	fn validate_load(&self) -> Result<(), String> {
		if !self.path.is_empty() && !self.path.starts_with('/') {
			return Err(format!(
				"grant_redemption.path {:?} must start with /",
				self.path
			));
		}
		validate_token_endpoint_path(&self.target, &self.path)?;
		if let Some(client_auth) = &self.client_auth {
			client_auth.validate_load()?;
		}
		warn_on_invalid_resources("oauth grant redemption", &self.resources);
		warn_on_invalid_scopes("oauth grant redemption scopes", &self.scopes);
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

		if let Some(grant_redemption) = &self.grant_redemption {
			grant_redemption.validate_load()?;
			if self.grant_type != OAuthGrantType::TokenExchange {
				return Err("grant_redemption is only valid with the token-exchange grant".into());
			}
			let profile = grant_redemption.profile;
			if self.requested_token_type != profile.requested_token_type() {
				return Err(format!(
					"grant_redemption for {} requires requested_token_type {}",
					profile.grant_name(),
					profile
						.requested_token_type()
						.as_ref()
						.map_or("to be unset", OAuthTokenType::as_str)
				));
			}
		}
		if let Some(grant) = self
			.requested_token_type
			.as_ref()
			.and_then(GrantProfile::for_grant_token_type)
		{
			if self.grant_redemption.is_none() {
				return Err(format!(
					"requested_token_type {} is only supported by {}",
					grant.grant_name(),
					grant.policy()
				));
			}
			if self.audiences.is_empty() {
				return Err(format!(
					"requested_token_type {} requires at least one audience",
					grant.grant_name()
				));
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
		if let Some(grant) = requested_token_type
			.as_ref()
			.and_then(GrantProfile::for_grant_token_type)
		{
			return Err(ProtoError::Generic(format!(
				"requested_token_type {} is only supported by {}",
				grant.grant_name(),
				grant.policy()
			)));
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
			grant_redemption: None,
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

	pub(super) fn cel_expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self
			.subject_token
			.source
			.expression()
			.into_iter()
			.chain(self.actor_token.as_ref().and_then(|actor| {
				let ActorTokenSource::Request(source) = &actor.source else {
					return None;
				};
				source.expression()
			}))
			.chain(self.additional_params.values().map(Arc::as_ref))
			.chain(
				self
					.grant_redemption
					.iter()
					.flat_map(|redemption| redemption.additional_params.values().map(Arc::as_ref)),
			)
	}

	/// Evaluate the configured `additional_params` CEL expressions against the
	/// incoming request. Fails closed if any expression errors or is not a string.
	fn evaluate_additional_params(&self, req: &Request) -> anyhow::Result<Vec<(String, String)>> {
		evaluate_additional_params(&self.additional_params, req)
	}

	async fn exchange_request(&self, req: &mut Request) -> Result<ExchangeRequest, ProxyError> {
		let mut exchange = self.build_exchange_request(req)?;
		let Some(spec) = &self.actor_token else {
			return Ok(exchange);
		};
		let token = match &spec.source {
			// Request-sourced actor tokens are extracted in build_exchange_request.
			ActorTokenSource::Request(_) => return Ok(exchange),
			ActorTokenSource::Inline { token } => token.clone(),
			ActorTokenSource::File(file) => {
				if spec.enforce_may_act
					&& subject_may_act(req, exchange.subject_token.expose_secret()).is_none()
				{
					// The file is not read on this path, so the event has no actor identity.
					log_actor_token_exchange(spec, None, MayActOutcome::Denied);
					return Err(ProxyError::AuthorizationFailed);
				}
				file.token().await.map_err(BackendAuthError::local)?
			},
		};
		exchange.actor = Some(authorize_actor_token(
			spec,
			req,
			exchange.subject_token.expose_secret(),
			token,
		)?);
		Ok(exchange)
	}

	fn build_exchange_request(&self, req: &Request) -> Result<ExchangeRequest, ProxyError> {
		// Extract everything up front so a bad request fails before we touch it.
		let subject_token =
			extract_subject_token(&self.subject_token.source, req).ok_or_else(|| {
				debug!(source=?self.subject_token.source, "oauth token exchange subject token missing");
				ProxyError::InvalidRequest
			})?;
		// The subject token need not pass through a JWT policy. Decode JWT-shaped tokens directly so
		// an expired credential still produces the 401 clients use to refresh. This is only a local
		// expiry check, not a trust decision; the authorization server still validates the token.
		#[derive(serde::Deserialize)]
		struct ExpClaim {
			exp: Option<f64>,
		}
		let expired = decode_unverified_jwt_claims::<ExpClaim>(&subject_token)
			.and_then(|claims| claims.exp)
			.is_some_and(|exp| exp <= jsonwebtoken::get_current_timestamp() as f64);
		if expired {
			let err = ProxyError::JwtAuthenticationFailure(jwt::TokenError::Invalid(
				jsonwebtoken::errors::ErrorKind::ExpiredSignature.into(),
			));
			return Err(McpResourceChallenge::wrap(req, err));
		}
		let actor = self
			.actor_token
			.as_ref()
			.map(|spec| actor_token_from_request(spec, req, &subject_token))
			.transpose()?
			.flatten();
		let extra_params = self.evaluate_additional_params(req).map_err(|e| {
			debug!("oauth token exchange additional parameter evaluation failed: {e}");
			ProxyError::InvalidRequest
		})?;
		let grant_redemption_params = self
			.grant_redemption
			.as_ref()
			.map(|grant_redemption| grant_redemption.evaluate_additional_params(req))
			.transpose()
			.map_err(|e| {
				debug!("oauth grant redemption additional parameter evaluation failed: {e}");
				ProxyError::InvalidRequest
			})?
			.unwrap_or_default();

		Ok(ExchangeRequest {
			subject_token: subject_token.into(),
			subject_token_type: self.subject_token.token_type.clone(),
			actor,
			extra_params,
			grant_redemption_params,
			cache_context: vec![],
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

		if let Some(ActorTokenSpec {
			source: ActorTokenSource::Request(location),
			..
		}) = &self.actor_token
		{
			location.remove(req).map_err(BackendAuthError::local)?;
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
	Wag,
	Custom(String),
}

impl OAuthTokenType {
	fn from_urn(token_type: &str) -> Option<Self> {
		match token_type {
			TOKEN_TYPE_ACCESS => Some(Self::AccessToken),
			TOKEN_TYPE_JWT => Some(Self::Jwt),
			TOKEN_TYPE_ID => Some(Self::IdToken),
			TOKEN_TYPE_ID_JAG => Some(Self::IdJag),
			TOKEN_TYPE_WAG => Some(Self::Wag),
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
			TOKEN_TYPE_WAG => Some(Self::Wag),
			_ => None,
		}
	}

	fn as_str(&self) -> &str {
		match self {
			Self::AccessToken => TOKEN_TYPE_ACCESS,
			Self::Jwt => TOKEN_TYPE_JWT,
			Self::IdToken => TOKEN_TYPE_ID,
			Self::IdJag => TOKEN_TYPE_ID_JAG,
			Self::Wag => TOKEN_TYPE_WAG,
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
	#[cfg_attr(feature = "schema", schemars(with = "ActorTokenSourceSchema"))]
	source: ActorTokenSource,
	/// RFC 8693 actor token type URN; when omitted defaults to access_token and is still sent
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	token_type: OAuthTokenType,
	/// Enforce that the subject's `may_act` claim authorizes the actor before exchanging.
	#[serde(default)]
	enforce_may_act: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(untagged)]
pub enum ActorTokenSource {
	File(ActorTokenFile),
	/// Token supplied by the control plane over xDS, for example read from a
	/// Kubernetes Secret. Not available in local configuration.
	Inline {
		#[serde(serialize_with = "crate::ser_redact")]
		token: SecretString,
	},
	Request(AuthorizationLocation),
}

impl<'de> serde::Deserialize<'de> for ActorTokenSource {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		serde_untagged::UntaggedEnumVisitor::new()
			.map(|map| {
				let StrictValue(value) = map.deserialize()?;
				if value.get("file").is_some() {
					let RawActorTokenFile { file } =
						serde_json::from_value(value).map_err(serde::de::Error::custom)?;
					crate::resource_manager::parse_fetcher()
						.check_file_access(&file)
						.map_err(|e| serde::de::Error::custom(format!("{e:#}")))?;
					Ok(Self::File(ActorTokenFile::new(file)))
				} else {
					serde_json::from_value(value)
						.map(Self::Request)
						.map_err(serde::de::Error::custom)
				}
			})
			.deserialize(deserializer)
	}
}

struct StrictValue(Value);

impl<'de> serde::Deserialize<'de> for StrictValue {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		struct StrictVisitor;

		impl<'de> serde::de::Visitor<'de> for StrictVisitor {
			type Value = StrictValue;

			fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
				f.write_str("any value")
			}

			fn visit_map<A>(self, mut map: A) -> Result<StrictValue, A::Error>
			where
				A: serde::de::MapAccess<'de>,
			{
				let mut out = Map::new();
				while let Some(key) = map.next_key::<String>()? {
					if out.contains_key(&key) {
						return Err(serde::de::Error::custom(format_args!(
							"duplicate field `{key}`"
						)));
					}
					let StrictValue(value) = map.next_value()?;
					out.insert(key, value);
				}
				Ok(StrictValue(Value::Object(out)))
			}

			fn visit_seq<A>(self, mut seq: A) -> Result<StrictValue, A::Error>
			where
				A: serde::de::SeqAccess<'de>,
			{
				let mut out = Vec::new();
				while let Some(StrictValue(value)) = seq.next_element()? {
					out.push(value);
				}
				Ok(StrictValue(Value::Array(out)))
			}

			fn visit_bool<E>(self, v: bool) -> Result<StrictValue, E> {
				Ok(StrictValue(Value::Bool(v)))
			}

			fn visit_i64<E>(self, v: i64) -> Result<StrictValue, E> {
				Ok(StrictValue(v.into()))
			}

			fn visit_u64<E>(self, v: u64) -> Result<StrictValue, E> {
				Ok(StrictValue(v.into()))
			}

			fn visit_f64<E>(self, v: f64) -> Result<StrictValue, E> {
				Ok(StrictValue(
					serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number),
				))
			}

			fn visit_str<E>(self, v: &str) -> Result<StrictValue, E> {
				Ok(StrictValue(Value::String(v.to_string())))
			}

			fn visit_string<E>(self, v: String) -> Result<StrictValue, E> {
				Ok(StrictValue(Value::String(v)))
			}

			fn visit_none<E>(self) -> Result<StrictValue, E> {
				Ok(StrictValue(Value::Null))
			}

			fn visit_unit<E>(self) -> Result<StrictValue, E> {
				Ok(StrictValue(Value::Null))
			}

			fn visit_some<D>(self, deserializer: D) -> Result<StrictValue, D::Error>
			where
				D: serde::Deserializer<'de>,
			{
				serde::Deserialize::deserialize(deserializer)
			}
		}

		deserializer.deserialize_any(StrictVisitor)
	}
}

/// Schema for `ActorTokenSource`, by contract: configuration input accepts a file
/// or request source only, while serialized output (the admin configuration dump)
/// can also hold a control-plane token, shown redacted.
#[cfg(feature = "schema")]
struct ActorTokenSourceSchema;

#[cfg(feature = "schema")]
impl schemars::JsonSchema for ActorTokenSourceSchema {
	fn inline_schema() -> bool {
		true
	}

	fn schema_name() -> std::borrow::Cow<'static, str> {
		"ActorTokenSource".into()
	}

	fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
		if generator.contract().is_serialize() {
			generator.subschema_for::<SerializedActorTokenSource>()
		} else {
			generator.subschema_for::<RawActorTokenSource>()
		}
	}
}

#[cfg(feature = "schema")]
#[derive(schemars::JsonSchema)]
#[schemars(untagged)]
#[allow(dead_code)]
enum RawActorTokenSource {
	File(RawActorTokenFile),
	Request(AuthorizationLocation),
}

#[cfg(feature = "schema")]
#[derive(schemars::JsonSchema)]
#[schemars(untagged)]
#[allow(dead_code)]
enum SerializedActorTokenSource {
	File(RawActorTokenFile),
	Inline(RedactedActorToken),
	Request(AuthorizationLocation),
}

/// Token supplied by the control plane over xDS; its value is always redacted.
#[cfg(feature = "schema")]
#[derive(schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
#[allow(dead_code)]
struct RedactedActorToken {
	token: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct RawActorTokenFile {
	file: PathBuf,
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
	fn into_cache(self) -> Option<InMemoryTokenCache> {
		let max_entries = match self.max_entries {
			Some(0) => return None,
			Some(max_entries) => max_entries,
			None => cache::DEFAULT_CACHE_CAPACITY,
		};
		let default_ttl = self
			.default_ttl
			.filter(|d| !d.is_zero())
			.unwrap_or(cache::DEFAULT_CACHE_TTL);
		Some(InMemoryTokenCache::new(max_entries, default_ttl))
	}
}

fn default_token_cache() -> Option<InMemoryTokenCache> {
	Some(InMemoryTokenCache::default())
}

fn deserialize_token_cache<'de, D>(deserializer: D) -> Result<Option<InMemoryTokenCache>, D::Error>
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

fn token_cache_from_proto(
	cache: Option<proto::o_auth_token_exchange::TokenCache>,
) -> Result<Option<InMemoryTokenCache>, ProtoError> {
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
	let source = match (spec.source.as_ref(), spec.token.as_deref()) {
		(Some(_), Some(_)) => {
			return Err(ProtoError::Generic(
				"oauth token exchange actor_token.source and actor_token.token are mutually exclusive"
					.into(),
			));
		},
		(None, None) => {
			return Err(ProtoError::Generic(
				"oauth token exchange actor_token.source or actor_token.token must be set".into(),
			));
		},
		(None, Some(token)) => {
			let token = token.trim();
			if token.is_empty() {
				return Err(ProtoError::Generic(
					"oauth token exchange actor_token.token must not be empty".into(),
				));
			}
			ActorTokenSource::Inline {
				token: SecretString::from(token.to_owned()),
			}
		},
		(Some(location), None) => ActorTokenSource::Request(authorization_location(
			diagnostics,
			"backendAuth.oauth.actorToken.source",
			Some(location),
			AuthorizationLocation::default(),
		)?),
	};
	Ok(ActorTokenSpec {
		source,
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

/// Per-request inputs to a token exchange, assembled by the dispatch layer so the
/// exchange itself stays request-free.
#[derive(Clone, Default)]
struct ExchangeRequest {
	subject_token: SecretString,
	subject_token_type: OAuthTokenType,
	/// RFC 8693 delegation actor token and its token type, when configured.
	actor: Option<(SecretString, OAuthTokenType)>,
	extra_params: Vec<(String, String)>,
	grant_redemption_params: Vec<(String, String)>,
	cache_context: Vec<String>,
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
		// A grant is for an authorization server, never a backend credential.
		if let Some(grant) = requested_token_type
			.as_ref()
			.and_then(GrantProfile::for_grant_token_type)
		{
			return Err(
				BackendAuthError::local(anyhow::anyhow!(
					"requested token type {} is only supported by {}",
					grant.grant_name(),
					grant.policy()
				))
				.into(),
			);
		}
		let cache_context = std::iter::once(request.endpoint.to_owned())
			.chain(audiences.iter().map(|value| format!("audience:{value}")))
			.chain(scopes.iter().map(|value| format!("scope:{value}")))
			.chain(resources.iter().map(|value| format!("resource:{value}")))
			.chain(
				requested_token_type
					.iter()
					.map(|value| format!("requested_token_type:{}", value.as_str())),
			)
			.collect();
		let exchange = ExchangeRequest {
			subject_token: request.subject_token,
			subject_token_type: OAuthTokenType::Jwt,
			extra_params: request.additional_parameters.to_vec(),
			cache_context,
			..Default::default()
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
			.get_or_insert_with(&exchange, || {
				transport::request_token_at_uri(client, &spec, &exchange, self.timeout, self.response_limit)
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

	let exchange = auth.exchange_request(req).await?;
	let access_token = fetch_token(&client, auth, exchange)
		.await
		.map_err(FetchError::into_proxy_error)?;

	let explicit = auth.insert_exchanged_token(req, access_token.expose_secret())?;
	trace!("attached oauth exchanged access token");
	Ok(explicit)
}

/// Requests a grant and redeems it for the backend access token, for a token exchange built
/// from a [`grant::GrantChain`].
pub(super) async fn apply_authorization_grant(
	inputs: &Arc<crate::ProxyInputs>,
	oauth: &OAuthTokenExchangeAuth,
	req: &mut Request,
) -> Result<bool, ProxyError> {
	let client = PolicyClient::new(inputs.clone()).with_parent(req);

	let profile = grant::grant_redemption(oauth).profile;
	trace!(audiences = ?oauth.audiences, ?profile, "performing authorization grant exchange");
	let exchange = oauth.exchange_request(req).await?;
	let access_token = fetch_token(&client, oauth, exchange)
		.await
		.map_err(FetchError::into_proxy_error)?;

	let explicit = oauth.insert_exchanged_token(req, access_token.expose_secret())?;
	trace!(
		?profile,
		"attached authorization grant exchanged access token"
	);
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
) -> Result<Option<(SecretString, OAuthTokenType)>, ProxyError> {
	let ActorTokenSource::Request(location) = &spec.source else {
		return Ok(None);
	};
	let token = location
		.extract(req)
		.map(|token| SecretString::from(token.into_owned()))
		.ok_or_else(|| {
			debug!("oauth token exchange actor token missing");
			ProxyError::InvalidRequest
		})?;
	authorize_actor_token(spec, req, subject_token, token).map(Some)
}

fn authorize_actor_token(
	spec: &ActorTokenSpec,
	req: &Request,
	subject_token: &str,
	token: SecretString,
) -> Result<(SecretString, OAuthTokenType), ProxyError> {
	let may_act = if !spec.enforce_may_act {
		MayActOutcome::NotEnforced
	} else if may_act_authorizes(req, subject_token, token.expose_secret()) {
		MayActOutcome::Allowed
	} else {
		MayActOutcome::Denied
	};
	log_actor_token_exchange(spec, Some(token.expose_secret()), may_act);
	if may_act == MayActOutcome::Denied {
		return Err(ProxyError::AuthorizationFailed);
	}
	Ok((token, spec.token_type.clone()))
}

/// Result of the subject's `may_act` check for an actor token. It is recorded
/// separately from the actor's identity: an actor named in an exchange is not,
/// by that fact, an actor the subject permitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MayActOutcome {
	Allowed,
	Denied,
	NotEnforced,
}

impl MayActOutcome {
	fn as_str(self) -> &'static str {
		match self {
			MayActOutcome::Allowed => "allowed",
			MayActOutcome::Denied => "denied",
			MayActOutcome::NotEnforced => "not_enforced",
		}
	}
}

impl ActorTokenSource {
	fn kind(&self) -> &'static str {
		match self {
			ActorTokenSource::File(_) => "file",
			ActorTokenSource::Inline { .. } => "inline",
			ActorTokenSource::Request(_) => "request",
		}
	}
}

/// Longest `iss` or `sub` value written to the actor event; request-sourced
/// actor tokens are client controlled.
const ACTOR_LOG_CLAIM_MAX_CHARS: usize = 256;

/// Emits one event per actor token exchange attempt that reaches the `may_act`
/// decision. The actor identity is the `iss` and `sub` of the actor token,
/// decoded without signature validation (the authorization server validates the
/// token) and truncated; no other claim and no token material is recorded.
/// `may_act` is the outcome of the local check only.
fn log_actor_token_exchange(
	spec: &ActorTokenSpec,
	actor_token: Option<&str>,
	may_act: MayActOutcome,
) {
	let claims = actor_token.and_then(decode_unverified_jwt_claims::<Map<String, Value>>);
	let claim = |name: &str| {
		claims.as_ref()?.get(name)?.as_str().map(|v| {
			v.chars()
				.take(ACTOR_LOG_CLAIM_MAX_CHARS)
				.collect::<String>()
		})
	};
	debug!(
		actor_iss = claim("iss"),
		actor_sub = claim("sub"),
		actor_token_source = spec.source.kind(),
		may_act = may_act.as_str(),
		"oauth token exchange actor"
	);
}

fn may_act_authorizes(req: &Request, subject_token: &str, actor_token: &str) -> bool {
	let Some(may_act) = subject_may_act(req, subject_token) else {
		return false;
	};
	let Some(actor_claims) = decode_unverified_jwt_claims::<Map<String, Value>>(actor_token) else {
		return false;
	};
	may_act
		.iter()
		.all(|(k, expected)| claim_satisfies(actor_claims.get(k), expected))
}

fn subject_may_act<'a>(
	req: &'a Request,
	subject_token: &str,
) -> Option<Cow<'a, Map<String, Value>>> {
	let may_act = subject_may_act_claim(req, subject_token)?;
	if may_act.is_empty() {
		// vacuously true otherwise: `all()` over an empty map would authorize any actor.
		return None;
	}
	Some(may_act)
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
	req: ExchangeRequest,
) -> Result<SecretString, FetchError> {
	// TODO: export metrics
	match auth.cache.as_ref() {
		Some(cache) => {
			cache
				.get_or_insert_with(&req, || {
					trace!("token exchange cache miss");
					fetch_token_uncached(client, auth, &req)
				})
				.await
		},
		None => Ok(fetch_token_uncached(client, auth, &req).await?.access_token),
	}
}

async fn fetch_token_uncached(
	client: &PolicyClient,
	auth: &OAuthTokenExchangeAuth,
	req: &ExchangeRequest,
) -> Result<transport::BackendAccessToken, FetchError> {
	let endpoint = transport::ConfiguredTokenEndpoint::from(auth);
	let Some(grant_redemption) = &auth.grant_redemption else {
		return transport::request_backend_token(
			client,
			&endpoint,
			req,
			auth.requested_token_type_param().as_ref(),
		)
		.await;
	};
	let grant = transport::request_grant(client, &endpoint, req, grant_redemption.profile).await?;
	transport::request_backend_token(
		client,
		&transport::ConfiguredTokenEndpoint::from(grant_redemption),
		&ExchangeRequest::redeem(grant, req.grant_redemption_params.clone()),
		None,
	)
	.await
	.map_err(FetchError::grant_redemption)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
