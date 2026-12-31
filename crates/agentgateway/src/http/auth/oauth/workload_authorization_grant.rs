use std::collections::BTreeMap;
use std::sync::Arc;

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
use crate::types::agent::SimpleBackendReferenceWithPoliciesAndPath;
use crate::types::agent_xds::{Diagnostics, authorization_location};
use crate::types::proto::{ProtoError, agent};
use crate::{apply, cel, schema};

const POLICY: GrantPolicy = GrantPolicy {
	name: "workloadAuthorizationGrant",
	issuer_field: "workloadIdentityProvider",
	redeemer_field: "authorizationServer",
	grant_token_type: OAuthTokenType::Wag,
};

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(from = "WorkloadAuthorizationGrantAuthConfig")]
pub struct WorkloadAuthorizationGrantAuth {
	oauth: OAuthTokenExchangeAuth,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for WorkloadAuthorizationGrantAuth {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"WorkloadAuthorizationGrantAuth".into()
	}

	fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
		WorkloadAuthorizationGrantAuthConfig::json_schema(generator)
	}
}

impl serde::Serialize for WorkloadAuthorizationGrantAuth {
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

/// Workload Authorization Grant (WAG). The platform's Workload Identity Provider exchanges the
/// workload's own credential for a WAG, which the resource authorization server then exchanges
/// for the backend access token.
#[apply(schema!)]
pub(super) struct WorkloadAuthorizationGrantAuthConfig {
	/// The platform's Workload Identity Provider, used for the RFC 8693 token exchange that turns
	/// the workload's credential into a Workload Authorization Grant (WAG).
	pub(super) workload_identity_provider: WorkloadAuthorizationGrantEndpoint,
	/// The authorization server, which exchanges the WAG for an access token.
	pub(super) authorization_server: WorkloadAuthorizationGrantEndpoint,
	/// Issuer identifier of the authorization server. The issued WAG is bound to this audience.
	pub(super) audience: String,
	/// `resource` parameters naming the protected resource APIs, sent when exchanging the WAG for
	/// an access token.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) resources: Vec<String>,
	/// `scope` values requested when obtaining the WAG from the Workload Identity Provider, sent
	/// space-delimited.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) scopes: Vec<String>,
	/// `scope` values requested when exchanging the WAG for an access token. When unset or empty,
	/// omits `scope`, and the authorization server grants from the WAG's `scope` claim (WAG
	/// section 5.1).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) access_token_scopes: Option<Vec<String>>,
	/// Subject token sent to the Workload Identity Provider: the workload's own credential, such
	/// as a Kubernetes service account token or a SPIFFE JWT-SVID. Defaults to a JWT read from the
	/// Authorization Bearer header.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) subject_token: Option<WorkloadAuthorizationGrantSubjectToken>,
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

#[apply(schema!)]
pub(super) struct WorkloadAuthorizationGrantSubjectToken {
	/// Where to read the subject token. Defaults to the Authorization Bearer header.
	#[serde(default)]
	pub(super) source: AuthorizationLocation,
	/// RFC 8693 subject token type URI. Defaults to a JWT.
	#[serde(
		default = "default_subject_token_type",
		skip_serializing_if = "is_default_subject_token_type"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub(super) token_type: OAuthTokenType,
}

impl Default for WorkloadAuthorizationGrantSubjectToken {
	fn default() -> Self {
		Self {
			source: AuthorizationLocation::default(),
			token_type: default_subject_token_type(),
		}
	}
}

fn default_subject_token_type() -> OAuthTokenType {
	OAuthTokenType::Jwt
}

fn is_default_subject_token_type(token_type: &OAuthTokenType) -> bool {
	*token_type == OAuthTokenType::Jwt
}

impl From<WorkloadAuthorizationGrantAuthConfig> for WorkloadAuthorizationGrantAuth {
	fn from(config: WorkloadAuthorizationGrantAuthConfig) -> Self {
		let WorkloadAuthorizationGrantAuthConfig {
			workload_identity_provider,
			authorization_server,
			audience,
			resources,
			scopes,
			access_token_scopes,
			subject_token,
			cache,
		} = config;
		let WorkloadAuthorizationGrantSubjectToken { source, token_type } =
			subject_token.unwrap_or_default();
		let oauth = GrantChain {
			profile: GrantProfile::Wag,
			issuer: workload_identity_provider.into(),
			redeemer: authorization_server.into(),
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

impl WorkloadAuthorizationGrantAuth {
	pub(crate) fn validate_load(&self) -> Result<(), String> {
		grant::validate_load(&self.oauth, &POLICY)
	}

	pub(in crate::http::auth) fn oauth_token_exchange(&self) -> &OAuthTokenExchangeAuth {
		&self.oauth
	}

	fn config_for_serialize(&self) -> Result<WorkloadAuthorizationGrantAuthConfig, String> {
		let GrantChain {
			issuer,
			redeemer,
			audience,
			resources,
			scopes,
			access_token_scopes,
			subject_token,
			cache,
			..
		} = GrantChain::from_token_exchange(&self.oauth, &POLICY)?;
		Ok(WorkloadAuthorizationGrantAuthConfig {
			workload_identity_provider: issuer.into(),
			authorization_server: redeemer.into(),
			audience,
			resources,
			scopes,
			access_token_scopes,
			subject_token: Some(WorkloadAuthorizationGrantSubjectToken {
				source: subject_token.source,
				token_type: subject_token.token_type,
			}),
			cache,
		})
	}

	pub(crate) fn from_proto(
		t: agent::WorkloadAuthorizationGrantAuth,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let subject_token = match t.subject_token.as_ref() {
			Some(subject_token) => Some(WorkloadAuthorizationGrantSubjectToken {
				source: authorization_location(
					diagnostics,
					"workloadAuthorizationGrant.subjectToken.source",
					subject_token.source.as_ref(),
					AuthorizationLocation::default(),
				)?,
				token_type: if subject_token.token_type.is_empty() {
					default_subject_token_type()
				} else {
					proto_token_type(
						"workloadAuthorizationGrant.subjectToken.tokenType",
						&subject_token.token_type,
					)?
				},
			}),
			None => None,
		};
		let config = WorkloadAuthorizationGrantAuthConfig {
			workload_identity_provider: WorkloadAuthorizationGrantEndpoint::from_proto(
				t.workload_identity_provider,
				"workloadAuthorizationGrant.workloadIdentityProvider",
				diagnostics,
			)?,
			authorization_server: WorkloadAuthorizationGrantEndpoint::from_proto(
				t.authorization_server,
				"workloadAuthorizationGrant.authorizationServer",
				diagnostics,
			)?,
			audience: t.audience,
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
pub(super) struct WorkloadAuthorizationGrantEndpoint {
	/// Token endpoint backend and policies used when connecting to it.
	/// A `host` URL may include the token endpoint path, such as `https://auth.example.com/oauth/token`.
	#[serde(flatten)]
	pub(super) target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub(super) path: String,
	/// Client authentication used when calling the token endpoint. Optional: an authorization
	/// server identifies the workload from the WAG and must not require a client registration
	/// per workload (WAG section 5). When unset, no client authentication is sent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(super) client_auth: Option<OAuthClientAuth>,
	/// Extra form parameters appended to this endpoint's token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub(super) additional_params: BTreeMap<String, Arc<cel::Expression>>,
}

impl WorkloadAuthorizationGrantEndpoint {
	fn from_proto(
		t: Option<agent::workload_authorization_grant_auth::Endpoint>,
		field: &str,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let t = t.ok_or(ProtoError::MissingRequiredField)?;
		Ok(
			GrantEndpoint::from_proto(
				GrantEndpointProto {
					token_endpoint: t.token_endpoint.as_ref(),
					token_endpoint_path: t.token_endpoint_path,
					client_auth: t.client_auth,
					inline_policies: &t.inline_policies,
					additional_params: t.additional_params,
				},
				field,
				diagnostics,
			)?
			.into(),
		)
	}
}

impl From<WorkloadAuthorizationGrantEndpoint> for GrantEndpoint {
	fn from(endpoint: WorkloadAuthorizationGrantEndpoint) -> Self {
		Self {
			target: endpoint.target,
			path: endpoint.path,
			client_auth: endpoint.client_auth,
			additional_params: endpoint.additional_params,
		}
	}
}

impl From<GrantEndpoint> for WorkloadAuthorizationGrantEndpoint {
	fn from(endpoint: GrantEndpoint) -> Self {
		Self {
			target: endpoint.target,
			path: endpoint.path,
			client_auth: endpoint.client_auth,
			additional_params: endpoint.additional_params,
		}
	}
}
