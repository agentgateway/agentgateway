use std::collections::BTreeMap;

use tracing::warn;

#[cfg(feature = "schema")]
use super::TokenCacheConfig;
use super::cache::InMemoryTokenCache;
use super::{
	GrantRedemption, OAuthClientAuth, OAuthGrantType, OAuthTokenExchangeAuth, OAuthTokenType,
	TokenSpec, default_token_cache, deserialize_token_cache, proto_token_type,
	token_cache_from_proto,
};
use crate::http::auth::AuthorizationLocation;
use crate::http::oauth::TOKEN_TYPE_ACCESS;
use crate::types::agent::{
	SimpleBackendReferenceWithPolicies, SimpleBackendReferenceWithPoliciesAndPath,
};
use crate::types::agent_xds::{Diagnostics, authorization_location, resolve_simple_reference};
use crate::types::proto::{ProtoError, agent};
use crate::{apply, schema, schema_enum};

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(from = "CrossAppAccessAuthConfig")]
pub struct CrossAppAccessAuth {
	oauth: OAuthTokenExchangeAuth,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for CrossAppAccessAuth {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"CrossAppAccessAuth".into()
	}

	fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
		CrossAppAccessAuthConfig::json_schema(generator)
	}
}

impl serde::Serialize for CrossAppAccessAuth {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		serde::Serialize::serialize(
			&self
				.config_for_serialize()
				.map_err(serde::ser::Error::custom)?,
			serializer,
		)
	}
}

/// Cross App Access (Identity Assertion JWT Authorization Grant, ID-JAG). The user's identity
/// provider exchanges their ID token for an identity assertion, which the resource authorization
/// server then exchanges for the backend access token.
#[apply(schema!)]
pub(super) struct CrossAppAccessAuthConfig {
	/// The user's IdP authorization server, used for the RFC 8693 token exchange.
	pub(super) identity_provider: CrossAppAccessEndpoint,
	/// Authorization server that redeems the grant for an access token.
	pub(super) resource_authorization_server: CrossAppAccessEndpoint,
	/// Grant audience, set to the resource authorization server's identifier.
	pub(super) audience: String,
	/// Grant profile for the first exchange. Defaults to `idJag`.
	#[serde(default, skip_serializing_if = "CrossAppAccessProfile::is_default")]
	pub(super) profile: CrossAppAccessProfile,
	/// `resource` parameters naming the protected resource APIs. Sent to the identity provider for
	/// `idJag`, and when redeeming the grant for `identityChaining`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) resources: Vec<String>,
	/// Scopes requested from the identity provider for the grant.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) scopes: Vec<String>,
	/// Scopes for grant redemption. Defaults to `scopes`. An empty list omits `scope`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) access_token_scopes: Option<Vec<String>>,
	/// Subject token sent to the identity provider. Defaults to an OpenID Connect ID token read
	/// from the Authorization Bearer header.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) subject_token: Option<CrossAppAccessSubjectToken>,
	/// Response cache configuration. Defaults to an in-memory cache with 8192 entries and a 300s
	/// TTL when the token endpoint omits `expires_in`. Set `maxEntries` to 0 to disable.
	#[serde(
		default = "default_token_cache",
		deserialize_with = "deserialize_token_cache",
		skip_serializing
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<TokenCacheConfig>"))]
	pub(super) cache: Option<InMemoryTokenCache>,
}

// TODO(mk): Settle the naming before this leaves POC. `idJag` matches ID-JAG's registered grant
// profile, but ID-JAG profiles Identity Chaining, so `identityChaining` names the base framework
// rather than a sibling profile (perhaps `jwtGrant`). Keep a `requested_token_type` the AS requires
// as a separate setting, not a new value.
#[apply(schema_enum!)]
#[derive(Default)]
pub enum CrossAppAccessProfile {
	/// Request `id-jag` and require it as `issued_token_type`. Accept `token_type=N_A` or no `token_type`.
	#[default]
	IdJag,
	/// Omit `requested_token_type` and require `issued_token_type=jwt` and `token_type=N_A`.
	IdentityChaining,
}

impl CrossAppAccessProfile {
	fn is_default(&self) -> bool {
		*self == Self::default()
	}

	pub(super) fn requested_token_type(self) -> Option<OAuthTokenType> {
		match self {
			Self::IdJag => Some(OAuthTokenType::IdJag),
			Self::IdentityChaining => None,
		}
	}

	pub(super) fn issued_token_type(self) -> OAuthTokenType {
		match self {
			Self::IdJag => OAuthTokenType::IdJag,
			Self::IdentityChaining => OAuthTokenType::Jwt,
		}
	}

	pub(super) fn grant_name(self) -> &'static str {
		match self {
			Self::IdJag => "id-jag",
			Self::IdentityChaining => "identity chaining jwt grant",
		}
	}
}

#[apply(schema!)]
pub(super) struct CrossAppAccessSubjectToken {
	/// Where to read the subject token. Defaults to the Authorization Bearer header.
	#[serde(default)]
	pub(super) source: AuthorizationLocation,
	/// RFC 8693 subject token type URI. Defaults to an OpenID Connect ID token.
	#[serde(
		default = "default_subject_token_type",
		skip_serializing_if = "is_default_subject_token_type"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub(super) token_type: OAuthTokenType,
}

impl Default for CrossAppAccessSubjectToken {
	fn default() -> Self {
		Self {
			source: AuthorizationLocation::default(),
			token_type: default_subject_token_type(),
		}
	}
}

fn default_subject_token_type() -> OAuthTokenType {
	OAuthTokenType::IdToken
}

fn is_default_subject_token_type(token_type: &OAuthTokenType) -> bool {
	*token_type == OAuthTokenType::IdToken
}

impl From<CrossAppAccessAuthConfig> for CrossAppAccessAuth {
	fn from(config: CrossAppAccessAuthConfig) -> Self {
		let CrossAppAccessAuthConfig {
			identity_provider,
			resource_authorization_server,
			audience,
			profile,
			resources,
			scopes,
			access_token_scopes,
			subject_token,
			cache,
		} = config;
		let CrossAppAccessEndpoint {
			target,
			path,
			client_auth,
		} = identity_provider;
		let CrossAppAccessSubjectToken { source, token_type } = subject_token.unwrap_or_default();
		let redemption_scopes = access_token_scopes.unwrap_or_else(|| scopes.clone());
		// An ID-JAG carries the protected resource, so it is requested from the IdP. Identity
		// Chaining names the protected resource when the grant is redeemed (draft §2.4.1).
		let (grant_resources, redemption_resources) = match profile {
			CrossAppAccessProfile::IdJag => (resources, Vec::new()),
			CrossAppAccessProfile::IdentityChaining => (Vec::new(), resources),
		};
		let grant_redemption = resource_authorization_server.into_grant_redemption(
			profile,
			redemption_scopes,
			redemption_resources,
		);
		let oauth = OAuthTokenExchangeAuth {
			target,
			path,
			grant_type: OAuthGrantType::TokenExchange,
			subject_token: TokenSpec { source, token_type },
			actor_token: None,
			audiences: vec![audience],
			scopes,
			resources: grant_resources,
			requested_token_type: profile.requested_token_type(),
			client_auth: Some(client_auth),
			additional_params: BTreeMap::new(),
			grant_redemption: Some(grant_redemption),
			authorization_location: AuthorizationLocation::default(),
			cache,
		};
		Self { oauth }
	}
}

impl CrossAppAccessAuth {
	pub(crate) fn validate_load(&self) -> Result<(), String> {
		if self.audience().is_empty() {
			return Err("crossAppAccess audience must not be empty".into());
		}
		match (self.profile(), &self.oauth.subject_token.token_type) {
			(_, OAuthTokenType::IdJag) => {
				return Err("crossAppAccess subjectToken tokenType id-jag is not supported".into());
			},
			(CrossAppAccessProfile::IdentityChaining, OAuthTokenType::IdToken) => {
				warn!(
					"crossAppAccess identityChaining usually needs subjectToken.tokenType {TOKEN_TYPE_ACCESS}"
				);
			},
			_ => {},
		}
		self.validate_endpoint_paths()?;
		self.warn_on_unreachable_access_token_scopes();
		self.oauth.validate_load()
	}

	// Warn because the IdP may grant scopes beyond those requested.
	// TODO(mk): Use Diagnostics to attach the warning to its source resource.
	fn warn_on_unreachable_access_token_scopes(&self) {
		if self.oauth.scopes.is_empty() {
			return;
		}
		let unreachable = self
			.grant_redemption()
			.scopes
			.iter()
			.filter(|scope| !self.oauth.scopes.contains(scope))
			.map(String::as_str)
			.collect::<Vec<_>>();
		if !unreachable.is_empty() {
			warn!(
				scopes = unreachable.join(" "),
				"crossAppAccess accessTokenScopes not in scopes; expect invalid_scope"
			);
		}
	}

	pub(super) fn audience(&self) -> &str {
		self
			.oauth
			.audiences
			.first()
			.map(String::as_str)
			.unwrap_or_default()
	}

	pub(super) fn profile(&self) -> CrossAppAccessProfile {
		self.grant_redemption().profile
	}

	pub(in crate::http::auth) fn oauth_token_exchange(&self) -> &OAuthTokenExchangeAuth {
		&self.oauth
	}

	fn config_for_serialize(&self) -> Result<CrossAppAccessAuthConfig, String> {
		let grant_redemption = self.grant_redemption();
		let client_auth = self
			.oauth
			.client_auth
			.as_ref()
			.ok_or_else(|| "cross app access identity provider must have client auth".to_string())?;
		let redemption_client_auth = grant_redemption
			.client_auth
			.as_ref()
			.expect("cross app access grant redemption always has client auth");
		let audience = match self.oauth.audiences.as_slice() {
			[audience] => audience.clone(),
			audiences => {
				return Err(format!(
					"cross app access auth must have exactly one audience, got {}",
					audiences.len()
				));
			},
		};

		Ok(CrossAppAccessAuthConfig {
			identity_provider: CrossAppAccessEndpoint {
				target: self.oauth.target.clone(),
				path: self.oauth.path.clone(),
				client_auth: client_auth.clone(),
			},
			resource_authorization_server: CrossAppAccessEndpoint {
				target: grant_redemption.target.clone(),
				path: grant_redemption.path.clone(),
				client_auth: redemption_client_auth.clone(),
			},
			audience,
			profile: grant_redemption.profile,
			subject_token: Some(CrossAppAccessSubjectToken {
				source: self.oauth.subject_token.source.clone(),
				token_type: self.oauth.subject_token.token_type.clone(),
			}),
			resources: match grant_redemption.profile {
				CrossAppAccessProfile::IdJag => self.oauth.resources.clone(),
				CrossAppAccessProfile::IdentityChaining => grant_redemption.resources.clone(),
			},
			scopes: self.oauth.scopes.clone(),
			access_token_scopes: (grant_redemption.scopes != self.oauth.scopes)
				.then(|| grant_redemption.scopes.clone()),
			cache: self.oauth.cache.clone(),
		})
	}

	fn validate_endpoint_paths(&self) -> Result<(), String> {
		if !self.oauth.path.is_empty() && !self.oauth.path.starts_with('/') {
			return Err(format!(
				"crossAppAccess.identityProvider.path {:?} must start with /",
				self.oauth.path
			));
		}
		let redemption_path = &self.grant_redemption().path;
		if !redemption_path.is_empty() && !redemption_path.starts_with('/') {
			return Err(format!(
				"crossAppAccess.resourceAuthorizationServer.path {redemption_path:?} must start with /"
			));
		}
		Ok(())
	}

	fn grant_redemption(&self) -> &GrantRedemption {
		self
			.oauth
			.grant_redemption
			.as_ref()
			.expect("cross app access always has a grant redemption")
	}

	pub(crate) fn from_proto(
		t: agent::CrossAppAccessAuth,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let subject_token = match t.subject_token.as_ref() {
			Some(subject_token) => Some(CrossAppAccessSubjectToken {
				source: authorization_location(
					diagnostics,
					"crossAppAccess.subjectToken.source",
					subject_token.source.as_ref(),
					AuthorizationLocation::default(),
				)?,
				token_type: if subject_token.token_type.is_empty() {
					default_subject_token_type()
				} else {
					proto_token_type(
						"crossAppAccess.subjectToken.tokenType",
						&subject_token.token_type,
					)?
				},
			}),
			None => None,
		};
		let config = CrossAppAccessAuthConfig {
			identity_provider: CrossAppAccessEndpoint::from_proto(t.identity_provider, diagnostics)?,
			resource_authorization_server: CrossAppAccessEndpoint::from_proto(
				t.resource_authorization_server,
				diagnostics,
			)?,
			audience: t.audience,
			// TODO(mk): Carry the grant profile through xDS.
			profile: CrossAppAccessProfile::IdJag,
			resources: t.resources,
			scopes: t.scopes,
			access_token_scopes: t.access_token_scopes.map(|scopes| scopes.values),
			subject_token,
			cache: token_cache_from_proto(t.cache)?,
		};
		let auth = Self::from(config);
		auth.validate_load().map_err(ProtoError::Generic)?;
		Ok(auth)
	}
}

#[serde_with::serde_as]
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub(super) struct CrossAppAccessEndpoint {
	/// Token endpoint backend and policies used when connecting to it.
	/// A `host` URL may include the token endpoint path, such as `https://auth.example.com/oauth/token`.
	#[serde(flatten)]
	pub(super) target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub(super) path: String,
	/// Client authentication used when calling the token endpoint.
	pub(super) client_auth: OAuthClientAuth,
}

impl CrossAppAccessEndpoint {
	fn from_proto(
		t: Option<agent::cross_app_access_auth::Endpoint>,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let t = t.ok_or(ProtoError::MissingRequiredField)?;
		let token_endpoint = t
			.token_endpoint
			.as_ref()
			.ok_or(ProtoError::MissingRequiredField)?;
		let client_auth = t
			.client_auth
			.ok_or(ProtoError::MissingRequiredField)?
			.try_into()?;
		let policies =
			crate::types::agent_xds::backend_policies_from_proto(&t.inline_policies, diagnostics)?;
		Ok(Self {
			target: SimpleBackendReferenceWithPoliciesAndPath {
				target: SimpleBackendReferenceWithPolicies {
					target: std::sync::Arc::new(resolve_simple_reference(Some(token_endpoint))),
					policies,
				},
				path: None,
			},
			path: t.token_endpoint_path.unwrap_or_default(),
			client_auth,
		})
	}

	fn into_grant_redemption(
		self,
		profile: CrossAppAccessProfile,
		scopes: Vec<String>,
		resources: Vec<String>,
	) -> GrantRedemption {
		GrantRedemption {
			profile,
			target: self.target,
			path: self.path,
			client_auth: Some(self.client_auth),
			audiences: Vec::new(),
			scopes,
			resources,
			additional_params: BTreeMap::new(),
		}
	}
}
