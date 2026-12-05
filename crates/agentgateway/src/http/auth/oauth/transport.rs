use std::time::Duration;

use ::http::StatusCode;
use ::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use anyhow::anyhow;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tracing::{debug, warn};
use url::form_urlencoded;

use super::{
	ChainedExchange, ExchangeRequest, OAuthClientAuth, OAuthClientAuthMethod, OAuthGrantType,
	OAuthTokenExchangeAuth, OAuthTokenType, sign_client_assertion,
};
use crate::client::DynamicBackendAddressValidation;
use crate::http::auth::BackendAuthError;
use crate::http::filters::BackendRequestTimeout;
use crate::http::oauth::{
	CLIENT_ASSERTION_TYPE_JWT_BEARER, GRANT_TYPE_JWT_BEARER, GRANT_TYPE_TOKEN_EXCHANGE,
	encode_client_secret_basic, format_token_endpoint_error_body,
};
use crate::http::{self, Body};
use crate::json;
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, dtrace};
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{BackendTrafficPolicy, SimpleBackendReference};

/// Default token-endpoint timeout, overridable by backend request-timeout policy
const DEFAULT_TOKEN_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct TokenEndpointResponse {
	pub(super) access_token: SecretString,
	pub(super) expires_in: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FetchError {
	#[error("token exchange returned status {status}")]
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

fn token_endpoint_backend_error(status: StatusCode, source: anyhow::Error) -> BackendAuthError {
	if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
		debug!(%status, error = %source, "oauth token exchange rejected gateway credentials");
		BackendAuthError::local(anyhow!("token exchange returned status {status}"))
	} else {
		warn!(%status, error = %source, "oauth token exchange returned non-success status");
		BackendAuthError::credential_provider(anyhow!("token exchange returned status {status}"))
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
							"token exchange response missing token_type"
						))
						.into(),
					);
				};
				if !token_type.eq_ignore_ascii_case("Bearer") {
					return Err(
						BackendAuthError::credential_provider(anyhow!(
							"token exchange returned unsupported token_type: {token_type}",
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
					"token exchange response contained an empty access_token"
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

pub(super) struct TokenRequestSpec<'a> {
	uri: &'a str,
	grant_type: OAuthGrantType,
	client_auth: Option<&'a OAuthClientAuth>,
	audiences: &'a [String],
	scopes: &'a [String],
	resources: &'a [String],
	requested_token_type: Option<OAuthTokenType>,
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
				grant_type: auth.grant_type,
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
				grant_type: OAuthGrantType::JwtBearer,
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
			grant_type: OAuthGrantType::TokenExchange,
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

pub(super) async fn request_token_via_backend(
	client: &PolicyClient,
	spec: &ConfiguredTokenEndpoint<'_>,
	req: &ExchangeRequest,
) -> Result<TokenEndpointResponse, FetchError> {
	let (mut req, sent_credentials) = build_token_request(&spec.request, req)?;
	// Default timeout, overridable by backend request-timeout policy
	req
		.extensions_mut()
		.insert(BackendRequestTimeout(DEFAULT_TOKEN_ENDPOINT_TIMEOUT));
	req.extensions_mut().insert(dtrace::UntracedRequest);

	let resp = client
		.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc)
		.call_reference_with_policies(req, spec.target, spec.policies)
		.await
		.map_err(classify_token_endpoint_call_error)?;
	decode_token_response(resp, &spec.request, &sent_credentials).await
}

pub(super) async fn request_token_at_uri(
	client: &PolicyClient,
	spec: &TokenRequestSpec<'_>,
	req: &ExchangeRequest,
	timeout: Duration,
	response_limit: usize,
) -> Result<TokenEndpointResponse, FetchError> {
	let (mut req, sent_credentials) = build_token_request(spec, req)?;
	req.extensions_mut().insert(BackendRequestTimeout(timeout));
	req.extensions_mut().insert(dtrace::UntracedRequest);
	req.extensions_mut().insert(DynamicBackendAddressValidation);
	let resp = client
		.simple_call(req)
		.await
		.map_err(classify_token_endpoint_call_error)?;
	decode_token_response_with_limit(resp, spec, response_limit, &sent_credentials).await
}

async fn decode_token_response(
	resp: ::http::Response<Body>,
	spec: &TokenRequestSpec<'_>,
	sent_credentials: &[SecretString],
) -> Result<TokenEndpointResponse, FetchError> {
	let limit = http::response_buffer_limit(&resp);
	decode_token_response_with_limit(resp, spec, limit, sent_credentials).await
}

async fn decode_token_response_with_limit(
	resp: ::http::Response<Body>,
	spec: &TokenRequestSpec<'_>,
	limit: usize,
	sent_credentials: &[SecretString],
) -> Result<TokenEndpointResponse, FetchError> {
	let status = resp.status();
	if !status.is_success() {
		let body = http::read_body_with_limit(resp.into_body(), limit)
			.await
			.unwrap_or_default();
		// Redact before classifying: the error detail keeps up to 256 bytes of this body.
		let body = redact_sent_credentials(&body, sent_credentials);
		return Err(classify_token_endpoint_error(status, body.as_bytes()));
	}

	json::from_body_with_limit::<TokenResponse>(resp.into_body(), limit)
		.await
		.map_err(|e| {
			BackendAuthError::credential_provider(anyhow!("token exchange response decode failed: {e}"))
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
	let detail = format!("token exchange request failed: {error}");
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
	let detailed = anyhow!("token exchange returned status {status}: {body}");
	FetchError::Response {
		status,
		oauth_error,
		source: detailed,
	}
}

/// Replaces every credential the token request carried, raw or form encoded,
/// so a token endpoint (or a proxy in between) that echoes them in an error body
/// cannot put them in the gateway's logs. Runs before the body is truncated.
///
/// A JSON body is decoded first and its strings are redacted before it is
/// serialized again, so a credential that JSON escaping changed (one with a quote
/// or a backslash, for example) is still found. Other bodies are matched as text.
fn redact_sent_credentials(body: &[u8], credentials: &[SecretString]) -> String {
	// Longest first, so a short credential inside a longer one cannot break its match.
	let mut credentials: Vec<&str> = credentials
		.iter()
		.map(|c| c.expose_secret())
		.filter(|c| !c.is_empty())
		.collect();
	credentials.sort_by_key(|c| std::cmp::Reverse(c.len()));
	let forms: Vec<(&str, String)> = credentials
		.into_iter()
		.map(|raw| {
			let encoded: String = form_urlencoded::byte_serialize(raw.as_bytes()).collect();
			(raw, encoded)
		})
		.collect();
	if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body) {
		redact_json_strings(&mut value, &forms);
		if let Ok(text) = serde_json::to_string(&value) {
			// The text pass also covers anything the decoded pass could not see.
			return redact_text(text, &forms);
		}
	}
	redact_text(String::from_utf8_lossy(body).into_owned(), &forms)
}

fn redact_text(mut text: String, forms: &[(&str, String)]) -> String {
	for (raw, encoded) in forms {
		for form in [*raw, encoded.as_str()] {
			if text.contains(form) {
				text = text.replace(form, "<redacted>");
			}
		}
	}
	text
}

fn redact_json_strings(value: &mut serde_json::Value, forms: &[(&str, String)]) {
	match value {
		serde_json::Value::String(s) => {
			*s = redact_text(std::mem::take(s), forms);
		},
		serde_json::Value::Array(items) => {
			for item in items {
				redact_json_strings(item, forms);
			}
		},
		serde_json::Value::Object(map) => {
			let entries = std::mem::take(map);
			for (key, mut item) in entries {
				redact_json_strings(&mut item, forms);
				map.insert(redact_text(key, forms), item);
			}
		},
		_ => {},
	}
}

#[cfg(test)]
pub(super) fn redact_sent_credentials_for_test(body: &[u8], credentials: &[&str]) -> String {
	let credentials: Vec<SecretString> = credentials.iter().map(|c| SecretString::from(*c)).collect();
	redact_sent_credentials(body, &credentials)
}

type SentCredentials = Vec<SecretString>;

fn build_token_request(
	spec: &TokenRequestSpec<'_>,
	req: &ExchangeRequest,
) -> Result<(::http::Request<Body>, SentCredentials), FetchError> {
	let form = build_token_request_form(spec, req)?;
	let credentials = form.credentials;

	let builder = ::http::Request::builder()
		.method(::http::Method::POST)
		.uri(spec.uri)
		.header(CONTENT_TYPE, "application/x-www-form-urlencoded")
		.header(ACCEPT, "application/json");

	let request = form
		.basic_auth
		.iter()
		.fold(builder, |builder, basic| {
			builder.header(AUTHORIZATION, format!("Basic {basic}"))
		})
		.body(Body::from(form.body.into_bytes()))
		.map_err(BackendAuthError::local)?;
	Ok((request, credentials))
}

struct TokenRequestForm {
	body: String,
	basic_auth: Option<String>,
	/// Every credential in the request, for redaction of echoed error bodies.
	credentials: SentCredentials,
}

fn build_token_request_form(
	spec: &TokenRequestSpec<'_>,
	req: &ExchangeRequest,
) -> Result<TokenRequestForm, FetchError> {
	let mut basic_auth = None;
	let mut credentials = vec![req.subject_token.clone()];
	let mut ser = form_urlencoded::Serializer::new(String::new());
	let subject_token = req.subject_token.expose_secret();
	match spec.grant_type {
		OAuthGrantType::TokenExchange => {
			// RFC 8693 sends the incoming credential as subject_token
			ser
				.append_pair("grant_type", GRANT_TYPE_TOKEN_EXCHANGE)
				.append_pair("subject_token", subject_token)
				.append_pair("subject_token_type", req.subject_token_type.as_str());
			if let Some((actor_token, actor_token_type)) = &req.actor {
				credentials.push(actor_token.clone());
				ser
					.append_pair("actor_token", actor_token.expose_secret())
					.append_pair("actor_token_type", actor_token_type.as_str());
			}
			if let Some(rtt) = &spec.requested_token_type {
				ser.append_pair("requested_token_type", rtt.as_str());
			}
		},
		OAuthGrantType::JwtBearer => {
			// RFC 7523 sends the incoming credential as assertion
			ser
				.append_pair("grant_type", GRANT_TYPE_JWT_BEARER)
				.append_pair("assertion", subject_token);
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
	for (key, value) in &req.extra_params {
		ser.append_pair(key, value);
	}
	if let Some(client_auth) = spec.client_auth {
		match &client_auth.method {
			OAuthClientAuthMethod::ClientSecretBasic { client_secret } => {
				// Basic auth stays in the header, not the form body
				let basic = encode_client_secret_basic(&client_auth.client_id, client_secret);
				credentials.push(client_secret.clone());
				credentials.push(SecretString::from(basic.clone()));
				basic_auth = Some(basic);
			},
			OAuthClientAuthMethod::ClientSecretPost { client_secret } => {
				ser.append_pair("client_id", &client_auth.client_id);
				if let Some(secret) = client_secret {
					credentials.push(secret.clone());
					ser.append_pair("client_secret", secret.expose_secret());
				}
			},
			OAuthClientAuthMethod::PrivateKeyJwt(private_key) => {
				let assertion = sign_client_assertion(&client_auth.client_id, private_key)
					.map_err(BackendAuthError::local)?;
				// client_id is OPTIONAL per RFC 7521, but many providers require it
				// alongside the assertion; include it for interop.
				ser.append_pair("client_id", &client_auth.client_id);
				ser.append_pair("client_assertion_type", CLIENT_ASSERTION_TYPE_JWT_BEARER);
				ser.append_pair("client_assertion", &assertion);
				credentials.push(SecretString::from(assertion));
			},
		}
	}

	Ok(TokenRequestForm {
		body: ser.finish(),
		basic_auth,
		credentials,
	})
}
