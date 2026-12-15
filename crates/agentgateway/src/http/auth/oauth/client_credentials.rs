use std::collections::BTreeMap;
use std::sync::Arc;

use secrecy::ExposeSecret;
use tracing::{debug, trace, warn};

#[cfg(feature = "schema")]
use super::TokenCacheConfig;
use super::cache::{self, InMemoryTokenCache};
use super::{
	FetchError, OAuthClientAuth, OAuthClientAuthMethod, TokenGrantInput, TokenRequestInput,
	default_token_cache, deserialize_token_cache, evaluate_additional_params, token_cache_from_proto,
	transport, validate_additional_params, validate_token_endpoint_path, warn_on_invalid_resources,
	warn_on_invalid_scopes,
};
use crate::http::Request;
use crate::http::auth::{AuthorizationLocation, BackendAuthError, insert_local_auth};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::OAuthTokenCacheLookup;
use crate::types::agent::{
	SimpleBackendReferenceWithPolicies, SimpleBackendReferenceWithPoliciesAndPath,
};
use crate::types::agent_xds::{
	Diagnostics, optional_authorization_location, permissive_cel_expression_arc,
	resolve_simple_reference,
};
use crate::types::proto::{ProtoError, agent as proto};
use crate::{apply, cel, schema};

/// Obtains a backend access token from an OAuth 2.0 token endpoint using the
/// RFC 6749 §4.4 `client_credentials` grant. Responses are cached.
#[apply(schema!)]
pub struct OAuthClientCredentialsAuth {
	// ----- Token endpoint -----
	/// Backend serving the OAuth 2.0 token endpoint and policies used when connecting to it.
	/// A `host` URL may include the token endpoint path, such as `https://auth.example.com/oauth/token`.
	#[serde(flatten)]
	pub(super) target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Token endpoint path on the backend; defaults to "/".
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub(super) path: String,

	// ----- Authorization server client authentication -----
	/// Client authentication used when calling the token endpoint.
	pub(super) client_auth: OAuthClientAuth,

	// ----- Token request parameters -----
	/// `audience` parameters naming the target services at the authorization server.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) audiences: Vec<String>,
	/// `scope` values for the requested token, sent space-delimited.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) scopes: Vec<String>,
	/// `resource` parameters with the target service URIs.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(super) resources: Vec<String>,
	/// Extra form parameters appended to the token request.
	/// Values are CEL expressions evaluated against the incoming request.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	additional_params: BTreeMap<String, Arc<cel::Expression>>,

	// ----- Output and runtime behavior -----
	/// Where to place the issued token in the backend request. Defaults to the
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
	cache: Option<InMemoryTokenCache<transport::TokenRejection>>,
}

impl OAuthClientCredentialsAuth {
	pub(crate) fn validate_load(&self) -> Result<(), String> {
		if !self.path.is_empty() && !self.path.starts_with('/') {
			return Err(format!("path {:?} must start with /", self.path));
		}
		validate_token_endpoint_path(&self.target, &self.path)?;
		self.client_auth.validate_load()?;
		if matches!(
			self.client_auth.method,
			OAuthClientAuthMethod::ClientSecretPost {
				client_secret: None
			}
		) {
			return Err(
				"oauth client credentials requires a client_secret or private_key_jwt credential".into(),
			);
		}
		warn_on_invalid_resources("oauth client credentials", &self.resources);
		warn_on_invalid_scopes("oauth client credentials scopes", &self.scopes);
		validate_additional_params(&self.additional_params)?;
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
				"oauth client credentials is configured to forward the bearer token in a URI query parameter; OAuth 2.1 omits this bearer-token usage and future versions may reject it"
			);
		}
		Ok(())
	}

	pub(crate) fn from_proto(
		t: proto::OAuthClientCredentials,
		diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let target = resolve_simple_reference(t.token_endpoint.as_ref());
		let policies =
			crate::types::agent_xds::backend_policies_from_proto(&t.inline_policies, diagnostics)?;
		let path = t.token_endpoint_path.unwrap_or_default();
		let client_auth = t
			.client_auth
			.ok_or_else(|| ProtoError::Generic("oauth client credentials requires client_auth".into()))
			.and_then(OAuthClientAuth::try_from)?;
		let authorization_location =
			optional_authorization_location(t.authorization_location.as_ref())?.unwrap_or_default();
		let additional_params = t
			.additional_params
			.into_iter()
			.map(|(k, v)| {
				let expr = permissive_cel_expression_arc(
					diagnostics,
					format!("backendAuth.oauthClientCredentials.additionalParams.{k}"),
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
			client_auth,
			audiences: t.audiences,
			scopes: t.scopes,
			resources: t.resources,
			additional_params,
			authorization_location,
			cache,
		};
		auth.validate_load().map_err(ProtoError::Generic)?;
		Ok(auth)
	}

	pub(crate) fn cel_expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self.additional_params.values().map(Arc::as_ref)
	}

	fn build_token_request_input(&self, req: &Request) -> Result<TokenRequestInput, ProxyError> {
		let extra_params = evaluate_additional_params(&self.additional_params, req).map_err(|e| {
			debug!("oauth client credentials additional parameter evaluation failed: {e}");
			ProxyError::InvalidRequest
		})?;
		Ok(TokenRequestInput {
			grant: TokenGrantInput::ClientCredentials,
			extra_params,
			not_after: None,
		})
	}

	fn insert_token(&self, req: &mut Request, access_token: &str) -> Result<bool, ProxyError> {
		::http::HeaderValue::try_from(access_token).map_err(BackendAuthError::credential_provider)?;
		insert_local_auth(&self.authorization_location, req, access_token)?;
		Ok(true)
	}
}

pub(in crate::http::auth) async fn apply_client_credentials(
	inputs: &Arc<crate::ProxyInputs>,
	auth: &OAuthClientCredentialsAuth,
	req: &mut Request,
) -> Result<bool, ProxyError> {
	let client = PolicyClient::new(inputs.clone()).with_parent(req);
	let input = auth.build_token_request_input(req)?;

	let access_token = match auth.cache.as_ref() {
		Some(cache) => {
			cache
				.get_or_insert_with(&input, &client.inputs.metrics, || async {
					trace!("oauth client credentials cache miss");
					transport::request_token_via_backend(
						&client,
						&transport::ConfiguredTokenEndpoint::from(auth),
						&input,
					)
					.await
				})
				.await
		},
		None => {
			cache::record_lookup(
				&client.inputs.metrics,
				input.grant.metric_label(),
				OAuthTokenCacheLookup::disabled,
			);
			transport::request_token_via_backend(
				&client,
				&transport::ConfiguredTokenEndpoint::from(auth),
				&input,
			)
			.await
			.map(|resp| resp.access_token)
		},
	}
	.map_err(FetchError::into_client_credentials_proxy_error)?;

	let explicit = auth.insert_token(req, access_token.expose_secret())?;
	trace!("attached oauth client credentials access token");
	Ok(explicit)
}
