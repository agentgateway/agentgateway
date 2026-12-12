use std::future::Future;
use std::time::{Duration, Instant};

use ::http::StatusCode;
use ::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use anyhow::anyhow;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tracing::{debug, warn};
use url::form_urlencoded;

use super::{
	ChainedExchange, OAuthClientAuth, OAuthClientCredentialsAuth, OAuthTokenExchangeAuth,
	OAuthTokenType, TokenGrantInput, TokenRequestInput,
};
use crate::client::DynamicBackendAddressValidation;
use crate::http::auth::BackendAuthError;
use crate::http::auth::token_cache::{CachedRejection, TokenCacheKeyDigest};
use crate::http::filters::BackendRequestTimeout;
use crate::http::oauth::{
	GRANT_TYPE_CLIENT_CREDENTIALS, GRANT_TYPE_JWT_BEARER, GRANT_TYPE_TOKEN_EXCHANGE,
	format_token_endpoint_error_body,
};
use crate::http::{self, Body};
use crate::json;
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{
	OAuthGrantLabels, OAuthTokenFetchLabels, OAuthTokenFetchResult, OutboundCallKind,
	OutboundCallSubtype,
};
use crate::types::agent::{BackendTrafficPolicy, SimpleBackendReference};

/// Default token-endpoint timeout, overridable by backend request-timeout policy
const DEFAULT_TOKEN_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct TokenEndpointResponse {
	pub(super) access_token: SecretString,
	pub(super) expires_in: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FetchError {
	#[error("token endpoint returned status {status}")]
	Response {
		status: ::http::StatusCode,
		oauth_error: Option<String>,
		#[source]
		source: anyhow::Error,
	},
	#[error(transparent)]
	Backend(#[from] BackendAuthError),
}

impl FetchError {
	pub(in crate::http::auth) fn into_proxy_error(self) -> ProxyError {
		match self {
			FetchError::Response { status, source, .. }
				if status.is_client_error()
					&& !matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
			{
				debug!(%status, error = %source, "oauth token exchange rejected by authorization server");
				ProxyError::InvalidRequest
			},
			FetchError::Response { status, source, .. } => {
				ProxyError::BackendAuthenticationFailed(token_endpoint_backend_error(status, source))
			},
			FetchError::Backend(error) => ProxyError::BackendAuthenticationFailed(error),
		}
	}

	pub(in crate::http::auth) fn into_client_credentials_proxy_error(self) -> ProxyError {
		match self {
			FetchError::Response { status, source, .. } => {
				ProxyError::BackendAuthenticationFailed(token_endpoint_backend_error(status, source))
			},
			FetchError::Backend(error) => ProxyError::BackendAuthenticationFailed(error),
		}
	}

	pub(super) fn chained_exchange(self) -> Self {
		match self {
			FetchError::Response { status, source, .. }
				if status.is_client_error()
					&& !matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
			{
				debug!(%status, error = %source, "chained oauth token exchange rejected by authorization server");
				BackendAuthError::credential_provider(anyhow!(
					"chained token exchange returned status {status}"
				))
				.into()
			},
			FetchError::Response { status, source, .. } => {
				token_endpoint_backend_error(status, source).into()
			},
			err => err,
		}
	}
}

/// A token endpoint rejection of the gateway's client credentials. Retrying does not help
/// until the credentials or the authorization server's client registration change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokenRejection {
	/// HTTP 400 or 401 with OAuth error `invalid_client`.
	InvalidClient { status: StatusCode },
}

impl CachedRejection<FetchError> for TokenRejection {
	fn classify(error: &FetchError) -> Option<Self> {
		match error {
			FetchError::Response {
				status: status @ (StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED),
				oauth_error: Some(code),
				..
			} if code == "invalid_client" => Some(Self::InvalidClient { status: *status }),
			_ => None,
		}
	}

	fn into_error(self) -> FetchError {
		let Self::InvalidClient { status } = self;
		FetchError::Response {
			status,
			oauth_error: Some("invalid_client".into()),
			source: anyhow!("token endpoint returned status {status}: invalid_client (cached)"),
		}
	}
}

fn token_endpoint_backend_error(status: StatusCode, source: anyhow::Error) -> BackendAuthError {
	if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
		debug!(%status, error = %source, "oauth token endpoint rejected gateway credentials");
		BackendAuthError::local(anyhow!("token endpoint returned status {status}"))
	} else {
		warn!(%status, error = %source, "oauth token endpoint returned non-success status");
		BackendAuthError::credential_provider(anyhow!("token endpoint returned status {status}"))
	}
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
	access_token: SecretString,
	// Optional for RFC 7523 jwt-bearer responses
	#[serde(default)]
	issued_token_type: Option<String>,
	#[serde(default)]
	token_type: Option<String>,
	#[serde(default)]
	expires_in: Option<u64>,
}

impl TokenResponse {
	fn into_token(
		self,
		expected_issued_token_type: Option<OAuthTokenType>,
		require_token_type: bool,
	) -> Result<TokenEndpointResponse, FetchError> {
		if expected_issued_token_type == Some(OAuthTokenType::IdJag) {
			let issued = self.issued_token_type.as_deref().ok_or_else(|| {
				BackendAuthError::credential_provider(anyhow!(
					"token exchange response missing issued_token_type"
				))
			})?;
			let issued = OAuthTokenType::from_urn(issued).ok_or_else(|| {
				BackendAuthError::credential_provider(anyhow!(
					"token exchange returned unusable issued_token_type: {issued}"
				))
			})?;
			if issued != OAuthTokenType::IdJag {
				return Err(
					BackendAuthError::credential_provider(anyhow!(
						"token exchange returned issued_token_type {}, expected {}",
						issued.as_str(),
						OAuthTokenType::IdJag.as_str()
					))
					.into(),
				);
			}
			if let Some(token_type) = self.token_type.as_deref()
				&& !token_type.eq_ignore_ascii_case("N_A")
			{
				return Err(
					BackendAuthError::credential_provider(anyhow!(
						"token exchange returned unsupported token_type for id-jag: {token_type}",
					))
					.into(),
				);
			}
		} else {
			if require_token_type || self.token_type.is_some() {
				let Some(token_type) = self.token_type.as_deref() else {
					return Err(
						BackendAuthError::credential_provider(anyhow!(
							"token endpoint response missing token_type"
						))
						.into(),
					);
				};
				if !token_type.eq_ignore_ascii_case("Bearer") {
					return Err(
						BackendAuthError::credential_provider(anyhow!(
							"token endpoint returned unsupported token_type: {token_type}",
						))
						.into(),
					);
				}
			}
			if let (Some(expected), Some(issued)) = (expected_issued_token_type, &self.issued_token_type)
			{
				let issued = OAuthTokenType::from_urn(issued).ok_or_else(|| {
					BackendAuthError::credential_provider(anyhow!(
						"token exchange returned unusable issued_token_type: {issued}"
					))
				})?;
				// Requested token types must match the response
				if issued != expected {
					return Err(
						BackendAuthError::credential_provider(anyhow!(
							"token exchange returned issued_token_type {}, expected {}",
							issued.as_str(),
							expected.as_str()
						))
						.into(),
					);
				}
			}
		}

		if self.access_token.expose_secret().is_empty() {
			return Err(
				BackendAuthError::credential_provider(anyhow!(
					"token endpoint response contained an empty access_token"
				))
				.into(),
			);
		}

		Ok(TokenEndpointResponse {
			access_token: self.access_token,
			expires_in: self.expires_in,
		})
	}
}

/// The static shape of a token request. The grant comes from the per-request input.
pub(super) struct TokenRequestSpec<'a> {
	uri: &'a str,
	client_auth: Option<&'a OAuthClientAuth>,
	audiences: &'a [String],
	scopes: &'a [String],
	resources: &'a [String],
	/// Token exchange only.
	requested_token_type: Option<OAuthTokenType>,
	/// Token exchange only.
	expected_issued_token_type: Option<OAuthTokenType>,
	require_token_type: bool,
}

pub(super) struct ConfiguredTokenEndpoint<'a> {
	target: &'a SimpleBackendReference,
	policies: &'a [BackendTrafficPolicy],
	request: TokenRequestSpec<'a>,
}

impl<'a> From<&'a OAuthTokenExchangeAuth> for ConfiguredTokenEndpoint<'a> {
	fn from(auth: &'a OAuthTokenExchangeAuth) -> Self {
		Self {
			target: auth.target.target.target.as_ref(),
			policies: &auth.target.target.policies,
			request: TokenRequestSpec {
				uri: auth.target.path.as_ref().map_or_else(
					|| {
						if auth.path.is_empty() {
							"/"
						} else {
							&auth.path
						}
					},
					|path| path.as_str(),
				),
				client_auth: auth.client_auth.as_ref(),
				audiences: &auth.audiences,
				scopes: &auth.scopes,
				resources: &auth.resources,
				requested_token_type: auth.requested_token_type_param(),
				expected_issued_token_type: auth.expected_issued_token_type(),
				require_token_type: true,
			},
		}
	}
}

impl<'a> From<&'a ChainedExchange> for ConfiguredTokenEndpoint<'a> {
	fn from(auth: &'a ChainedExchange) -> Self {
		Self {
			target: auth.target.target.target.as_ref(),
			policies: &auth.target.target.policies,
			request: TokenRequestSpec {
				uri: auth.target.path.as_ref().map_or_else(
					|| {
						if auth.path.is_empty() {
							"/"
						} else {
							&auth.path
						}
					},
					|path| path.as_str(),
				),
				client_auth: auth.client_auth.as_ref(),
				audiences: &auth.audiences,
				scopes: &auth.scopes,
				resources: &auth.resources,
				requested_token_type: None,
				expected_issued_token_type: None,
				require_token_type: true,
			},
		}
	}
}

impl<'a> From<&'a OAuthClientCredentialsAuth> for ConfiguredTokenEndpoint<'a> {
	fn from(auth: &'a OAuthClientCredentialsAuth) -> Self {
		Self {
			target: auth.target.target.target.as_ref(),
			policies: &auth.target.target.policies,
			request: TokenRequestSpec {
				uri: auth.target.path.as_ref().map_or_else(
					|| {
						if auth.path.is_empty() {
							"/"
						} else {
							&auth.path
						}
					},
					|path| path.as_str(),
				),
				client_auth: Some(&auth.client_auth),
				audiences: &auth.audiences,
				scopes: &auth.scopes,
				resources: &auth.resources,
				requested_token_type: None,
				expected_issued_token_type: None,
				require_token_type: true,
			},
		}
	}
}

impl<'a> TokenRequestSpec<'a> {
	pub(super) fn at_uri(
		uri: &'a str,
		audiences: &'a [String],
		scopes: &'a [String],
		resources: &'a [String],
		requested_token_type: Option<OAuthTokenType>,
	) -> Self {
		Self {
			uri,
			client_auth: None,
			audiences,
			scopes,
			resources,
			expected_issued_token_type: requested_token_type.clone(),
			requested_token_type,
			require_token_type: false,
		}
	}
}

impl TokenRequestSpec<'_> {
	/// Writes every field that shapes the request or decides whether its response is
	/// accepted, for caches shared across specs.
	#[deny(unused_variables)]
	pub(super) fn write_cache_key(&self, digest: &mut TokenCacheKeyDigest) {
		let Self {
			uri,
			client_auth,
			audiences,
			scopes,
			resources,
			requested_token_type,
			expected_issued_token_type,
			require_token_type,
		} = self;
		// A client ID alone doesn't establish that two client configurations may share a token.
		assert!(
			client_auth.is_none(),
			"shared token caches do not isolate client credentials"
		);
		digest.field(uri);
		digest.fields(audiences);
		digest.fields(scopes);
		digest.fields(resources);
		digest.optional(requested_token_type.as_ref(), |digest, token_type| {
			digest.field(token_type.as_str())
		});
		digest.optional(expected_issued_token_type.as_ref(), |digest, token_type| {
			digest.field(token_type.as_str())
		});
		digest.field([u8::from(*require_token_type)]);
	}
}

pub(super) async fn request_token_via_backend(
	client: &PolicyClient,
	spec: &ConfiguredTokenEndpoint<'_>,
	input: &TokenRequestInput,
) -> Result<TokenEndpointResponse, FetchError> {
	let mut req = build_token_request(&spec.request, input)?;
	// Default timeout, overridable by backend request-timeout policy
	req
		.extensions_mut()
		.insert(BackendRequestTimeout(DEFAULT_TOKEN_ENDPOINT_TIMEOUT));

	record_fetch(client, input, async {
		let resp = client
			.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc)
			.call_reference_with_policies(req, spec.target, spec.policies)
			.await
			.map_err(classify_token_endpoint_call_error)?;
		decode_token_response(resp, &spec.request).await
	})
	.await
}

pub(super) async fn request_token_at_uri(
	client: &PolicyClient,
	spec: &TokenRequestSpec<'_>,
	input: &TokenRequestInput,
	timeout: Duration,
	response_limit: usize,
) -> Result<TokenEndpointResponse, FetchError> {
	let mut req = build_token_request(spec, input)?;
	req.extensions_mut().insert(BackendRequestTimeout(timeout));
	req.extensions_mut().insert(DynamicBackendAddressValidation);
	record_fetch(client, input, async {
		let resp = client
			.simple_call(req)
			.await
			.map_err(classify_token_endpoint_call_error)?;
		decode_token_response_with_limit(resp, spec, response_limit).await
	})
	.await
}

async fn record_fetch(
	client: &PolicyClient,
	input: &TokenRequestInput,
	call: impl Future<Output = Result<TokenEndpointResponse, FetchError>>,
) -> Result<TokenEndpointResponse, FetchError> {
	let start = Instant::now();
	let response = call.await;
	let metrics = &client.inputs.metrics;
	let grant = input.grant.metric_label();
	metrics
		.oauth_token_fetch_duration
		.get_or_create(&OAuthGrantLabels { grant })
		.observe(start.elapsed().as_secs_f64());
	let result = match response {
		Ok(_) => OAuthTokenFetchResult::success,
		Err(_) => OAuthTokenFetchResult::error,
	};
	metrics
		.oauth_token_fetches
		.get_or_create(&OAuthTokenFetchLabels { grant, result })
		.inc();
	response
}

async fn decode_token_response(
	resp: ::http::Response<Body>,
	spec: &TokenRequestSpec<'_>,
) -> Result<TokenEndpointResponse, FetchError> {
	let limit = http::response_buffer_limit(&resp);
	decode_token_response_with_limit(resp, spec, limit).await
}

async fn decode_token_response_with_limit(
	resp: ::http::Response<Body>,
	spec: &TokenRequestSpec<'_>,
	limit: usize,
) -> Result<TokenEndpointResponse, FetchError> {
	let status = resp.status();
	if !status.is_success() {
		let body = http::read_body_with_limit(resp.into_body(), limit)
			.await
			.unwrap_or_default();
		return Err(classify_token_endpoint_error(status, &body));
	}

	json::from_body_with_limit::<TokenResponse>(resp.into_body(), limit)
		.await
		.map_err(|e| {
			BackendAuthError::credential_provider(anyhow!("token endpoint response decode failed: {e}"))
		})?
		.into_token(
			spec.expected_issued_token_type.clone(),
			spec.require_token_type,
		)
}

fn classify_token_endpoint_call_error(error: ProxyError) -> FetchError {
	// The policy client resolves and prepares the configured token-endpoint backend
	// before making the outbound call. Those failures belong to gateway configuration.
	let is_local_configuration_error = matches!(
		&error,
		ProxyError::BackendDoesNotExist
			| ProxyError::ServiceNotFound
			| ProxyError::InvalidBackendType
			| ProxyError::DynamicBackendAddressDenied
			| ProxyError::Processing(_)
			| ProxyError::ProcessingString(_)
			| ProxyError::BackendAuthenticationFailed(BackendAuthError::Local(_))
	);
	let detail = format!("token endpoint request failed: {error}");
	let source = anyhow::Error::new(error).context(detail);
	if is_local_configuration_error {
		BackendAuthError::local(source).into()
	} else {
		BackendAuthError::credential_provider(source).into()
	}
}

fn classify_token_endpoint_error(status: StatusCode, body: &[u8]) -> FetchError {
	#[derive(Deserialize)]
	struct OAuthError {
		error: Option<String>,
	}
	let oauth_error = serde_json::from_slice::<OAuthError>(body)
		.ok()
		.and_then(|error| error.error);
	let body = format_token_endpoint_error_body(body, 256);
	let detailed = anyhow!("token endpoint returned status {status}: {body}");
	FetchError::Response {
		status,
		oauth_error,
		source: detailed,
	}
}

fn build_token_request(
	spec: &TokenRequestSpec<'_>,
	input: &TokenRequestInput,
) -> Result<::http::Request<Body>, FetchError> {
	let form = build_token_request_form(spec, input)?;

	let builder = ::http::Request::builder()
		.method(::http::Method::POST)
		.uri(spec.uri)
		.header(CONTENT_TYPE, "application/x-www-form-urlencoded")
		.header(ACCEPT, "application/json");

	Ok(
		form
			.basic_auth
			.iter()
			.fold(builder, |builder, basic| {
				builder.header(AUTHORIZATION, format!("Basic {basic}"))
			})
			.body(Body::from(form.body.into_bytes()))
			.map_err(BackendAuthError::local)?,
	)
}

struct TokenRequestForm {
	body: String,
	basic_auth: Option<String>,
}

fn build_token_request_form(
	spec: &TokenRequestSpec<'_>,
	input: &TokenRequestInput,
) -> Result<TokenRequestForm, FetchError> {
	debug_assert!(
		matches!(input.grant, TokenGrantInput::TokenExchange { .. })
			|| (spec.requested_token_type.is_none() && spec.expected_issued_token_type.is_none()),
		"requested and issued token types apply only to token exchange"
	);
	let mut basic_auth = None;
	let mut ser = form_urlencoded::Serializer::new(String::new());
	match &input.grant {
		TokenGrantInput::TokenExchange { subject, actor, .. } => {
			// RFC 8693 sends the incoming credential as subject_token
			ser
				.append_pair("grant_type", GRANT_TYPE_TOKEN_EXCHANGE)
				.append_pair("subject_token", subject.token.expose_secret())
				.append_pair("subject_token_type", subject.token_type.as_str());
			if let Some(actor) = actor {
				ser
					.append_pair("actor_token", actor.token.expose_secret())
					.append_pair("actor_token_type", actor.token_type.as_str());
			}
			if let Some(rtt) = &spec.requested_token_type {
				ser.append_pair("requested_token_type", rtt.as_str());
			}
		},
		TokenGrantInput::JwtBearer { assertion } => {
			// RFC 7523 sends the incoming credential as assertion
			ser
				.append_pair("grant_type", GRANT_TYPE_JWT_BEARER)
				.append_pair("assertion", assertion.expose_secret());
		},
		TokenGrantInput::ClientCredentials => {
			ser.append_pair("grant_type", GRANT_TYPE_CLIENT_CREDENTIALS);
		},
	}
	for audience in spec.audiences {
		ser.append_pair("audience", audience);
	}
	if !spec.scopes.is_empty() {
		ser.append_pair("scope", &spec.scopes.join(" "));
	}
	for resource in spec.resources {
		ser.append_pair("resource", resource);
	}
	for (key, value) in &input.extra_params {
		ser.append_pair(key, value);
	}
	if let Some(client_auth) = spec.client_auth {
		let credentials = client_auth
			.token_endpoint_credentials()
			.map_err(BackendAuthError::local)?;
		// Basic auth stays in the header, not the form body
		basic_auth = credentials.basic_auth;
		for (key, value) in &credentials.form {
			ser.append_pair(key, value);
		}
	}

	Ok(TokenRequestForm {
		body: ser.finish(),
		basic_auth,
	})
}
