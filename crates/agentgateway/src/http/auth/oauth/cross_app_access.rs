use std::collections::BTreeMap;
use std::sync::Arc;

use tracing::warn;

#[cfg(feature = "schema")]
use super::TokenCacheConfig;
use super::cache::InMemoryTokenCache;
use super::grant::{
	self, GrantChain, GrantEndpoint, GrantEndpointProto, GrantPolicy, GrantProfile,
};
use super::{
	OAuthClientAuth, OAuthTokenExchangeAuth, OAuthTokenType, TokenSpec, default_token_cache,
	deserialize_token_cache, proto_token_type, token_cache_from_proto,
};
use crate::http::auth::AuthorizationLocation;
use crate::http::oauth::TOKEN_TYPE_ACCESS;
use crate::types::agent::SimpleBackendReferenceWithPoliciesAndPath;
use crate::types::agent_xds::{Diagnostics, authorization_location};
use crate::types::proto::{ProtoError, agent};
use crate::{apply, cel, schema, schema_enum};

const POLICY: GrantPolicy = GrantPolicy {
	name: "crossAppAccess",
	issuer_field: "identityProvider",
	redeemer_field: "resourceAuthorizationServer",
	grant_token_type: OAuthTokenType::IdJag,
};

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
}

impl CrossAppAccessProfile {
	fn from_proto(profile: i32) -> Result<Self, ProtoError> {
		use agent::cross_app_access_auth::Profile;
		match Profile::try_from(profile) {
			Ok(Profile::Unspecified | Profile::IdJag) => Ok(Self::IdJag),
			Ok(Profile::IdentityChaining) => Ok(Self::IdentityChaining),
			Err(_) => Err(ProtoError::EnumParse(
				"unknown crossAppAccess profile".into(),
			)),
		}
	}
}

impl From<CrossAppAccessProfile> for GrantProfile {
	fn from(profile: CrossAppAccessProfile) -> Self {
		match profile {
			CrossAppAccessProfile::IdJag => Self::IdJag,
			CrossAppAccessProfile::IdentityChaining => Self::IdentityChaining,
		}
	}
}

impl TryFrom<GrantProfile> for CrossAppAccessProfile {
	type Error = String;

	fn try_from(profile: GrantProfile) -> Result<Self, Self::Error> {
		match profile {
			GrantProfile::IdJag => Ok(Self::IdJag),
			GrantProfile::IdentityChaining => Ok(Self::IdentityChaining),
			GrantProfile::Wag => Err("crossAppAccess does not support the wag grant profile".into()),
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
		let CrossAppAccessSubjectToken { source, token_type } = subject_token.unwrap_or_default();
		let oauth = GrantChain {
			profile: profile.into(),
			issuer: identity_provider.into(),
			redeemer: resource_authorization_server.into(),
			audience,
			resources,
			scopes,
			access_token_scopes,
			subject_token: TokenSpec { source, token_type },
			cache,
		}
		.into_token_exchange();
		Self { oauth }
	}
}

impl CrossAppAccessAuth {
	pub(crate) fn validate_load(&self) -> Result<(), String> {
		if self.profile() == CrossAppAccessProfile::IdentityChaining
			&& self.oauth.subject_token.token_type == OAuthTokenType::IdToken
		{
			warn!(
				"crossAppAccess identityChaining usually needs subjectToken.tokenType {TOKEN_TYPE_ACCESS}"
			);
		}
		grant::validate_load(&self.oauth, &POLICY)
	}

	pub(super) fn profile(&self) -> CrossAppAccessProfile {
		CrossAppAccessProfile::try_from(grant::grant_redemption(&self.oauth).profile)
			.expect("cross app access only builds its own profiles")
	}

	pub(in crate::http::auth) fn oauth_token_exchange(&self) -> &OAuthTokenExchangeAuth {
		&self.oauth
	}

	fn config_for_serialize(&self) -> Result<CrossAppAccessAuthConfig, String> {
		let GrantChain {
			profile,
			issuer,
			redeemer,
			audience,
			resources,
			scopes,
			access_token_scopes,
			subject_token,
			cache,
		} = GrantChain::from_token_exchange(&self.oauth, &POLICY)?;
		Ok(CrossAppAccessAuthConfig {
			identity_provider: CrossAppAccessEndpoint::try_from_grant_endpoint(
				issuer,
				"identity provider",
			)?,
			resource_authorization_server: CrossAppAccessEndpoint::try_from_grant_endpoint(
				redeemer,
				"resource authorization server",
			)?,
			audience,
			profile: profile.try_into()?,
			subject_token: Some(CrossAppAccessSubjectToken {
				source: subject_token.source,
				token_type: subject_token.token_type,
			}),
			resources,
			scopes,
			access_token_scopes,
			cache,
		})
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
			identity_provider: CrossAppAccessEndpoint::from_proto(
				t.identity_provider,
				"crossAppAccess.identityProvider",
				diagnostics,
			)?,
			resource_authorization_server: CrossAppAccessEndpoint::from_proto(
				t.resource_authorization_server,
				"crossAppAccess.resourceAuthorizationServer",
				diagnostics,
			)?,
			audience: t.audience,
			profile: CrossAppAccessProfile::from_proto(t.profile)?,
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
	/// Extra form parameters appended to this endpoint's token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub(super) additional_params: BTreeMap<String, Arc<cel::Expression>>,
}

impl CrossAppAccessEndpoint {
	fn from_proto(
		t: Option<agent::cross_app_access_auth::Endpoint>,
		field: &str,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let t = t.ok_or(ProtoError::MissingRequiredField)?;
		if t.client_auth.is_none() {
			return Err(ProtoError::MissingRequiredField);
		}
		let endpoint = GrantEndpoint::from_proto(
			GrantEndpointProto {
				token_endpoint: t.token_endpoint.as_ref(),
				token_endpoint_path: t.token_endpoint_path,
				client_auth: t.client_auth,
				inline_policies: &t.inline_policies,
				additional_params: t.additional_params,
			},
			field,
			diagnostics,
		)?;
		Self::try_from_grant_endpoint(endpoint, "endpoint").map_err(ProtoError::Generic)
	}

	fn try_from_grant_endpoint(endpoint: GrantEndpoint, name: &str) -> Result<Self, String> {
		let GrantEndpoint {
			target,
			path,
			client_auth,
			additional_params,
		} = endpoint;
		let client_auth =
			client_auth.ok_or_else(|| format!("cross app access {name} must have client auth"))?;
		Ok(Self {
			target,
			path,
			client_auth,
			additional_params,
		})
	}
}

impl From<CrossAppAccessEndpoint> for GrantEndpoint {
	fn from(endpoint: CrossAppAccessEndpoint) -> Self {
		Self {
			target: endpoint.target,
			path: endpoint.path,
			client_auth: Some(endpoint.client_auth),
			additional_params: endpoint.additional_params,
		}
	}
}
