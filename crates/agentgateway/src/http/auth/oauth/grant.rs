//! Shared core for JWT authorization grant chains: an RFC 8693 token exchange obtains a grant
//! from one authorization server, and an RFC 7523 jwt-bearer request redeems it for an access
//! token at another. Each backend auth policy that uses this flow (such as `crossAppAccess`)
//! keeps its own configuration API and builds a [`GrantChain`] with its [`GrantProfile`].

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use tracing::warn;

use super::cache::InMemoryTokenCache;
use super::{
	GrantRedemption, OAuthClientAuth, OAuthGrantType, OAuthTokenExchangeAuth, OAuthTokenType,
	TokenSpec,
};
use crate::cel;
use crate::http::auth::AuthorizationLocation;
use crate::types::agent::{
	SimpleBackendReferenceWithPolicies, SimpleBackendReferenceWithPoliciesAndPath,
};
use crate::types::agent_xds::{
	Diagnostics, backend_policies_from_proto, permissive_cel_expression_arc, resolve_simple_reference,
};
use crate::types::proto::{ProtoError, agent};

/// The grant a chain requests and redeems. The profile decides what the first exchange asks for,
/// which grant it must return, and which exchange carries `resource`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum GrantProfile {
	/// Identity Assertion JWT Authorization Grant (ID-JAG).
	#[default]
	IdJag,
	/// OAuth Identity and Authorization Chaining Across Domains, with a JWT authorization grant.
	IdentityChaining,
	/// Workload Authorization Grant (WAG).
	Wag,
}

impl GrantProfile {
	/// `requested_token_type` sent when requesting the grant.
	pub(super) fn requested_token_type(self) -> Option<OAuthTokenType> {
		match self {
			Self::IdJag => Some(OAuthTokenType::IdJag),
			Self::IdentityChaining => None,
			Self::Wag => Some(OAuthTokenType::Wag),
		}
	}

	/// `issued_token_type` the grant response must carry.
	pub(super) fn issued_token_type(self) -> OAuthTokenType {
		match self {
			Self::IdJag => OAuthTokenType::IdJag,
			Self::IdentityChaining => OAuthTokenType::Jwt,
			Self::Wag => OAuthTokenType::Wag,
		}
	}

	/// Name of the grant, as used in messages.
	pub(super) fn grant_name(self) -> &'static str {
		match self {
			Self::IdJag => "id-jag",
			Self::IdentityChaining => "identity chaining jwt grant",
			Self::Wag => "wag",
		}
	}

	/// Whether `resource` is sent when redeeming the grant instead of when requesting it. An
	/// ID-JAG carries the protected resource, so it is named when requesting the grant. Identity
	/// Chaining (draft §2.4.1) and WAG (section 5) name it when the grant is redeemed.
	fn resources_on_redemption(self) -> bool {
		match self {
			Self::IdJag => false,
			Self::IdentityChaining | Self::Wag => true,
		}
	}

	/// Whether redeeming the grant requests the grant's `scopes` when `accessTokenScopes` is unset.
	/// A WAG carries the scopes in its `scope` claim and the authorization server grants from them
	/// (WAG section 5.1), so a WAG is redeemed without `scope` unless `accessTokenScopes` asks for
	/// one; `scope` is optional at redemption (RFC 7521 section 4.1).
	fn inherits_scopes_on_redemption(self) -> bool {
		match self {
			Self::IdJag | Self::IdentityChaining => true,
			Self::Wag => false,
		}
	}

	/// Whether a grant response may omit `token_type`. Existing ID-JAG issuers omit it.
	pub(super) fn allows_missing_token_type(self) -> bool {
		self == Self::IdJag
	}

	/// The profile whose grant has this token type, when the token type is used only for
	/// authorization grants. A grant is for an authorization server, never a backend credential.
	pub(super) fn for_grant_token_type(token_type: &OAuthTokenType) -> Option<Self> {
		match token_type {
			OAuthTokenType::IdJag => Some(Self::IdJag),
			OAuthTokenType::Wag => Some(Self::Wag),
			_ => None,
		}
	}

	/// The backend auth policy that requests this grant.
	pub(super) fn policy(self) -> &'static str {
		match self {
			Self::IdJag | Self::IdentityChaining => "backendAuth.crossAppAccess",
			Self::Wag => "backendAuth.workloadAuthorizationGrant",
		}
	}
}

/// A token endpoint in a grant chain.
#[derive(Debug, Clone)]
pub(super) struct GrantEndpoint {
	pub(super) target: SimpleBackendReferenceWithPoliciesAndPath,
	pub(super) path: String,
	pub(super) client_auth: Option<OAuthClientAuth>,
	/// Extra form parameters for this endpoint's token request, as CEL expressions evaluated
	/// against the incoming request.
	pub(super) additional_params: BTreeMap<String, Arc<cel::Expression>>,
}

/// Fields of a grant chain token endpoint, as an xDS policy sends them.
pub(super) struct GrantEndpointProto<'a> {
	pub(super) token_endpoint: Option<&'a agent::BackendReference>,
	pub(super) token_endpoint_path: Option<String>,
	pub(super) client_auth: Option<agent::OAuthClientAuth>,
	pub(super) inline_policies: &'a [agent::BackendPolicySpec],
	pub(super) additional_params: HashMap<String, String>,
}

impl GrantEndpoint {
	/// Converts an xDS token endpoint. `field` names the endpoint in diagnostics, such as
	/// `crossAppAccess.identityProvider`.
	pub(super) fn from_proto(
		endpoint: GrantEndpointProto<'_>,
		field: &str,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let GrantEndpointProto {
			token_endpoint,
			token_endpoint_path,
			client_auth,
			inline_policies,
			additional_params,
		} = endpoint;
		let token_endpoint = token_endpoint.ok_or(ProtoError::MissingRequiredField)?;
		let client_auth = client_auth.map(TryInto::try_into).transpose()?;
		let policies = backend_policies_from_proto(inline_policies, diagnostics)?;
		let additional_params = additional_params
			.into_iter()
			.map(|(key, expression)| {
				let expression = permissive_cel_expression_arc(
					diagnostics,
					format!("{field}.additionalParams.{key}"),
					expression,
				);
				(key, expression)
			})
			.collect();
		Ok(Self {
			target: SimpleBackendReferenceWithPoliciesAndPath {
				target: SimpleBackendReferenceWithPolicies {
					target: Arc::new(resolve_simple_reference(Some(token_endpoint))),
					policies,
				},
				path: None,
			},
			path: token_endpoint_path.unwrap_or_default(),
			client_auth,
			additional_params,
		})
	}
}

/// A policy's names for the parts of a grant chain, used in messages.
pub(super) struct GrantPolicy {
	/// Policy name, such as `crossAppAccess`.
	pub(super) name: &'static str,
	/// Field naming the authorization server that issues the grant.
	pub(super) issuer_field: &'static str,
	/// Field naming the authorization server that redeems the grant.
	pub(super) redeemer_field: &'static str,
	/// Grant token type the policy does not accept as its subject token.
	pub(super) grant_token_type: OAuthTokenType,
}

/// Configuration of a grant chain, as a policy states it.
#[derive(Debug, Clone)]
pub(super) struct GrantChain {
	pub(super) profile: GrantProfile,
	/// Authorization server that issues the grant (RFC 8693).
	pub(super) issuer: GrantEndpoint,
	/// Authorization server that redeems the grant for an access token (RFC 7523).
	pub(super) redeemer: GrantEndpoint,
	/// Grant audience: the redeeming authorization server's identifier.
	pub(super) audience: String,
	pub(super) resources: Vec<String>,
	/// Scopes requested for the grant.
	pub(super) scopes: Vec<String>,
	/// Scopes requested when redeeming the grant. `None` inherits `scopes`, or omits `scope` for a
	/// profile that does not inherit them.
	pub(super) access_token_scopes: Option<Vec<String>>,
	pub(super) subject_token: TokenSpec,
	pub(super) cache: Option<InMemoryTokenCache>,
}

impl GrantChain {
	pub(super) fn into_token_exchange(self) -> OAuthTokenExchangeAuth {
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
		} = self;
		let redemption_scopes = access_token_scopes.unwrap_or_else(|| {
			if profile.inherits_scopes_on_redemption() {
				scopes.clone()
			} else {
				Vec::new()
			}
		});
		let (grant_resources, redemption_resources) = if profile.resources_on_redemption() {
			(Vec::new(), resources)
		} else {
			(resources, Vec::new())
		};
		OAuthTokenExchangeAuth {
			target: issuer.target,
			path: issuer.path,
			grant_type: OAuthGrantType::TokenExchange,
			subject_token,
			actor_token: None,
			audiences: vec![audience],
			scopes,
			resources: grant_resources,
			requested_token_type: profile.requested_token_type(),
			client_auth: issuer.client_auth,
			additional_params: issuer.additional_params,
			grant_redemption: Some(GrantRedemption {
				profile,
				target: redeemer.target,
				path: redeemer.path,
				client_auth: redeemer.client_auth,
				audiences: Vec::new(),
				scopes: redemption_scopes,
				resources: redemption_resources,
				additional_params: redeemer.additional_params,
			}),
			authorization_location: AuthorizationLocation::default(),
			cache,
		}
	}

	/// Recovers the chain configuration from the token exchange it built.
	pub(super) fn from_token_exchange(
		oauth: &OAuthTokenExchangeAuth,
		policy: &GrantPolicy,
	) -> Result<Self, String> {
		let redemption = grant_redemption(oauth);
		let audience = match oauth.audiences.as_slice() {
			[audience] => audience.clone(),
			audiences => {
				return Err(format!(
					"{} must have exactly one audience, got {}",
					policy.name,
					audiences.len()
				));
			},
		};
		let profile = redemption.profile;
		Ok(GrantChain {
			profile,
			issuer: GrantEndpoint {
				target: oauth.target.clone(),
				path: oauth.path.clone(),
				client_auth: oauth.client_auth.clone(),
				additional_params: oauth.additional_params.clone(),
			},
			redeemer: GrantEndpoint {
				target: redemption.target.clone(),
				path: redemption.path.clone(),
				client_auth: redemption.client_auth.clone(),
				additional_params: redemption.additional_params.clone(),
			},
			audience,
			resources: if profile.resources_on_redemption() {
				redemption.resources.clone()
			} else {
				oauth.resources.clone()
			},
			scopes: oauth.scopes.clone(),
			access_token_scopes: if profile.inherits_scopes_on_redemption() {
				(redemption.scopes != oauth.scopes).then(|| redemption.scopes.clone())
			} else {
				(!redemption.scopes.is_empty()).then(|| redemption.scopes.clone())
			},
			subject_token: oauth.subject_token.clone(),
			cache: oauth.cache.clone(),
		})
	}
}

/// The redemption step of a token exchange built from a [`GrantChain`].
pub(super) fn grant_redemption(oauth: &OAuthTokenExchangeAuth) -> &GrantRedemption {
	oauth
		.grant_redemption
		.as_ref()
		.expect("a grant chain always has a grant redemption")
}

/// Load-time checks shared by every policy built on a [`GrantChain`].
pub(super) fn validate_load(
	oauth: &OAuthTokenExchangeAuth,
	policy: &GrantPolicy,
) -> Result<(), String> {
	if oauth.audiences.first().is_none_or(String::is_empty) {
		return Err(format!("{} audience must not be empty", policy.name));
	}
	if oauth.subject_token.token_type == policy.grant_token_type {
		let grant: &str = match GrantProfile::for_grant_token_type(&policy.grant_token_type) {
			Some(profile) => profile.grant_name(),
			None => policy.grant_token_type.as_str(),
		};
		return Err(format!(
			"{} subjectToken tokenType {grant} is not supported",
			policy.name
		));
	}
	validate_endpoint_path(policy, policy.issuer_field, &oauth.path)?;
	validate_endpoint_path(policy, policy.redeemer_field, &grant_redemption(oauth).path)?;
	warn_on_unreachable_access_token_scopes(oauth, policy);
	oauth.validate_load()
}

fn validate_endpoint_path(policy: &GrantPolicy, field: &str, path: &str) -> Result<(), String> {
	if !path.is_empty() && !path.starts_with('/') {
		return Err(format!(
			"{}.{field}.path {path:?} must start with /",
			policy.name
		));
	}
	Ok(())
}

// The grant's `scope` claim is the ceiling for redemption; asking for more invites
// `invalid_scope`. Warn only, because the issuer may grant scopes beyond those requested.
// TODO(mk): Use Diagnostics to attach the warning to its source resource.
fn warn_on_unreachable_access_token_scopes(oauth: &OAuthTokenExchangeAuth, policy: &GrantPolicy) {
	if oauth.scopes.is_empty() {
		return;
	}
	let unreachable = grant_redemption(oauth)
		.scopes
		.iter()
		.filter(|scope| !oauth.scopes.contains(scope))
		.map(String::as_str)
		.collect::<Vec<_>>();
	if !unreachable.is_empty() {
		warn!(
			scopes = unreachable.join(" "),
			"{} accessTokenScopes not in scopes; expect invalid_scope", policy.name
		);
	}
}
