use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::http::{HeaderValue, StatusCode, header};
use secrecy::ExposeSecret;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use tracing::debug;

use crate::http::{Body, PolicyResponse, Request, Response, jwt};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::log::RequestLog;

mod browser;
mod callback;
mod local;
mod provider;
mod redirect;
mod refresh;
mod session;

#[cfg(test)]
mod tests;

pub use local::{LocalOidcConfig, OidcBearer, OidcCredentials, OidcLogin, OidcLogout};
pub(crate) use local::{
	PreparedOidcPolicy, PreparedOidcProvider, client_secret_method, validate_endpoints,
};
pub use redirect::RedirectUri;
pub(crate) use refresh::RefreshCache;
pub use session::{
	BrowserSession, CookieSecureMode, RESERVED_COOKIE_PREFIX, RefreshSession, SameSiteMode,
	SessionConfig, TransactionState,
};

pub use crate::http::oauth::TokenEndpointAuth;

#[derive(
	Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct PolicyId(String);

impl PolicyId {
	pub fn as_str(&self) -> &str {
		&self.0
	}

	pub fn route(route_key: impl std::fmt::Display) -> Self {
		Self(format!("route/{route_key}"))
	}

	pub fn policy(policy_key: impl std::fmt::Display) -> Self {
		Self(format!("policy/{policy_key}"))
	}
}

/// Validated absolute HTTP(S) endpoint used by an OIDC provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEndpoint(url::Url);

impl ProviderEndpoint {
	pub fn as_str(&self) -> &str {
		self.0.as_ref()
	}

	pub fn with_query(&self, params: &[(&str, String)]) -> String {
		let mut url = self.0.clone();
		{
			let mut query = url.query_pairs_mut();
			for (key, value) in params {
				query.append_pair(key, value);
			}
		}
		url.to_string()
	}
}

impl TryFrom<&str> for ProviderEndpoint {
	type Error = String;

	fn try_from(value: &str) -> Result<Self, Self::Error> {
		let url =
			url::Url::parse(value).map_err(|e| format!("must be an absolute http(s) URL: {e}"))?;
		if !matches!(url.scheme(), "http" | "https") {
			return Err(format!(
				"must use an http or https scheme, got '{}'",
				url.scheme()
			));
		}

		Ok(Self(url))
	}
}

impl std::str::FromStr for ProviderEndpoint {
	type Err = String;

	fn from_str(value: &str) -> Result<Self, Self::Err> {
		Self::try_from(value)
	}
}

impl fmt::Display for ProviderEndpoint {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

impl Serialize for ProviderEndpoint {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.to_string().serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for ProviderEndpoint {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let value = String::deserialize(deserializer)?;
		Self::try_from(value.as_str()).map_err(serde::de::Error::custom)
	}
}

/// Marks a request whose `jwt::Claims` came from this policy, via a browser session or bearer JWT.
#[derive(Debug, Clone, Copy)]
pub struct Authenticated;

/// Capabilities of the validated browser session attached to this request.
#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
	pub can_logout: bool,
}

/// An OIDC policy, or the reason it could not be built. An invalid policy rejects every request
/// rather than leaving its targets unauthenticated.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(untagged)]
pub enum OidcAuthentication {
	Valid(Box<OidcPolicy>),
	Invalid {
		#[serde(rename = "invalid")]
		reason: String,
	},
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcPolicy {
	pub login: Option<OidcLogin>,
	pub logout: Option<OidcLogout>,
	pub policy_id: PolicyId,
	pub provider: Arc<Provider>,
	pub client: ClientConfig,
	pub redirect_uri: RedirectUri,
	pub session: SessionConfig,
	pub scopes: Vec<String>,
	#[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
	pub authorization_params: std::collections::BTreeMap<String, String>,
	pub credentials: OidcCredentials,
	#[serde(skip)]
	refresh_cache: refresh::RefreshCache,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
	pub issuer: String,
	pub authorization_endpoint: ProviderEndpoint,
	pub token_endpoint: ProviderEndpoint,
	pub id_token_validator: jwt::Jwt,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub bearer_validator: Option<jwt::Jwt>,
}

/// The OAuth client and how it authenticates at the token endpoint.
pub type ClientConfig = crate::http::auth::oauth::OAuthClientAuth;

/// The outcome of OIDC for one request: continue, optionally adding response headers (such as
/// refreshed session cookies), or answer the request directly (such as a login redirect).
#[derive(Debug, Default)]
pub struct OidcResponse {
	pub direct_response: Option<Response>,
	pub response_headers: Option<::http::HeaderMap>,
}

impl OidcResponse {
	fn with_response(self, response: Response) -> Self {
		OidcResponse {
			direct_response: Some(response),
			..self
		}
	}
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("missing session")]
	MissingSession,
	#[error("invalid session")]
	InvalidSession,
	#[error("authentication required")]
	AuthenticationRequired,
	#[error("encoded oidc session exceeds cookie size budget")]
	SessionCookieTooLarge,
	#[error("missing transaction")]
	MissingTransaction,
	#[error("invalid transaction")]
	InvalidTransaction,
	#[error("policy mismatch")]
	PolicyMismatch,
	#[error("csrf mismatch")]
	CsrfMismatch,
	#[error("token exchange failed")]
	TokenExchangeFailed(#[source] anyhow::Error),
	#[error("token endpoint rejected credentials")]
	TokenEndpointRejected(#[source] anyhow::Error),
	#[error("missing id token")]
	MissingIdToken,
	#[error("invalid id token: {0}")]
	InvalidIdToken(jwt::TokenError),
	#[error("nonce mismatch")]
	NonceMismatch,
	#[error("invalid callback")]
	InvalidCallback,
	#[error("oidc provider returned callback error '{0}'")]
	ProviderCallback(String),
	#[error("{0}")]
	Config(String),
	#[error("{0}")]
	Http(#[from] anyhow::Error),
}

impl Error {
	fn is_terminal_refresh_failure(&self) -> bool {
		matches!(
			self,
			Self::TokenEndpointRejected(_)
				| Self::MissingIdToken
				| Self::InvalidIdToken(_)
				| Self::InvalidSession
				| Self::SessionCookieTooLarge
		)
	}
}

struct CallbackQuery {
	state: String,
	code: Option<String>,
	error: Option<String>,
}

impl OidcPolicy {
	pub async fn apply(
		&self,
		log: &mut RequestLog,
		req: &mut Request,
		client: PolicyClient,
	) -> Result<OidcResponse, Error> {
		if let Some(response) = self.maybe_handle_callback(req, client.clone()).await? {
			return Ok(response);
		}

		if is_cors_preflight(req) {
			return Ok(OidcResponse::default());
		}

		let is_login_path = self
			.login
			.as_ref()
			.is_some_and(|login| req.uri().path() == login.path);
		let bearer = crate::http::auth::AuthorizationLocation::bearer_header();
		let passive = self.credentials == OidcCredentials::Passive;
		let permissive = self.credentials == OidcCredentials::Permissive || passive;
		if !is_login_path
			&& (self.credentials == OidcCredentials::SessionOrBearer || permissive)
			&& let Some(token) = bearer.extract(req)
		{
			let validator = self
				.provider
				.bearer_validator
				.as_ref()
				.unwrap_or(&self.provider.id_token_validator);
			match validator.validate_claims(&token) {
				Ok(claims) => {
					if let Some(Value::String(sub)) = claims.inner.get("sub") {
						log.jwt_sub = Some(sub.clone());
					}
					req.extensions_mut().insert(claims);
					req.extensions_mut().insert(Authenticated);
					bearer.remove(req).map_err(|e| Error::Http(e.into()))?;
					return Ok(OidcResponse::default());
				},
				Err(e) if permissive => {
					// The token may be valid for a later authentication policy; leave it in place.
					debug!(error=%e, "ignoring invalid bearer token in permissive mode");
				},
				Err(e) => {
					debug!(error=%e, "rejected invalid bearer token");
					return Err(Error::AuthenticationRequired);
				},
			}
		}

		let mut clear_refresh_cookie = false;
		if let Some(cookie) = crate::http::read_request_cookie(req, &self.session.cookie_name) {
			match self.session.decode_browser_session_for_refresh(&cookie) {
				Ok(browser_session) => {
					if browser_session.policy_id != self.policy_id {
						debug!("oidc browser session rejected due to policy mismatch");
					} else if !browser_session.is_expired()
						&& let Ok(claims) = self
							.provider
							.id_token_validator
							.validate_claims(browser_session.raw_id_token.expose_secret())
					{
						if let Some(Value::String(sub)) = claims.inner.get("sub") {
							log.jwt_sub = Some(sub.clone());
						}
						if self
							.login
							.as_ref()
							.is_some_and(|login| req.uri().path() == login.path)
						{
							return Ok(
								OidcResponse::default().with_response(build_redirect_response(
									&self.return_target(req.uri()),
									&[],
								)?),
							);
						}
						req.extensions_mut().insert(AuthenticatedSession {
							can_logout: self.logout.is_some(),
						});
						req.extensions_mut().insert(claims);
						req.extensions_mut().insert(Authenticated);
						return Ok(OidcResponse::default());
					} else {
						match self
							.refresh_browser_session(req, browser_session, client)
							.await
						{
							Ok(Some((claims, response))) => {
								if let Some(Value::String(sub)) = claims.inner.get("sub") {
									log.jwt_sub = Some(sub.clone());
								}
								if self
									.login
									.as_ref()
									.is_some_and(|login| req.uri().path() == login.path)
								{
									return Ok(response.with_response(build_redirect_response(
										&self.return_target(req.uri()),
										&[],
									)?));
								}
								req.extensions_mut().insert(AuthenticatedSession {
									can_logout: self.logout.is_some(),
								});
								req.extensions_mut().insert(claims);
								req.extensions_mut().insert(Authenticated);
								return Ok(response);
							},
							Ok(None) => {},
							Err(err) => {
								clear_refresh_cookie = err.is_terminal_refresh_failure();
								debug!(error=%err, "failed to refresh oidc browser session");
							},
						}
					}
				},
				Err(err) => {
					debug!(error=%err, "failed to decode oidc browser session cookie");
				},
			}
		}

		// Fetches cannot complete cross-origin login.
		let non_navigation = req.headers().get("sec-fetch-mode").is_some_and(|mode| {
			matches!(
				mode.to_str(),
				Ok("cors" | "no-cors" | "same-origin" | "websocket")
			)
		});
		let login_redirect = self
			.login
			.as_ref()
			.and_then(|login| login.redirect.as_deref());
		let mut response = if passive && !is_login_path {
			OidcResponse::default()
		} else if permissive && !is_login_path && !is_browser_navigation(req) {
			// Only browser navigations enter login; other requests continue to later policies.
			OidcResponse::default()
		} else if non_navigation {
			if !clear_refresh_cookie && login_redirect.is_none() {
				return Err(Error::AuthenticationRequired);
			}
			OidcResponse::default().with_response(login_required_response(req, login_redirect)?)
		} else if let Some(login) = &self.login
			&& let Some(destination) = &login.redirect
			&& req.uri().path() != login.path
			&& let Ok(destination) = destination.parse::<http::Uri>()
			// A login page accidentally protected by this policy should start OAuth,
			// not repeatedly redirect to itself (including when it has a query).
			&& req.uri().path() != destination.path()
		{
			OidcResponse::default().with_response(login_page_redirect(req, destination)?)
		} else {
			// OIDC is an interactive browser policy: unauthenticated non-callback requests enter login.
			callback::start_login(self, req)?
		};
		if clear_refresh_cookie {
			let cookie = self
				.session
				.clear_cookie(&self.session.refresh_cookie_name, self.redirect_uri.https);
			response.response_headers.get_or_insert_default().append(
				header::SET_COOKIE,
				HeaderValue::from_str(&cookie)
					.map_err(|e| Error::Config(format!("invalid set-cookie header: {e}")))?,
			);
		}
		Ok(response)
	}

	async fn maybe_handle_callback(
		&self,
		req: &mut Request,
		client: PolicyClient,
	) -> Result<Option<OidcResponse>, Error> {
		if req.method() != ::http::Method::GET
			|| req.uri().path() != self.redirect_uri.callback_path.path()
		{
			return Ok(None);
		}

		let Some(query) = CallbackQuery::parse(req) else {
			return Ok(None);
		};

		let callback_state = callback::CallbackTransactionState::decode(&query.state)?;
		let transaction_cookie_name = self
			.session
			.transaction_cookie_name(&callback_state.transaction_id);
		let transaction_cookie = crate::http::read_request_cookie(req, &transaction_cookie_name)
			.ok_or(Error::MissingTransaction)?
			.to_string();
		if let Some(error) = query.error {
			return Err(Error::ProviderCallback(error));
		}
		let code = query.code.ok_or(Error::InvalidCallback)?;
		let response = callback::handle_callback(
			self,
			callback::CallbackRequestContext {
				code,
				callback_state,
				transaction_cookie_name,
				transaction_cookie,
			},
			client,
		)
		.await?;
		Ok(Some(response))
	}
}

impl crate::store::RequestPolicyTrait for OidcAuthentication {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut Request,
	) -> Result<PolicyResponse, ProxyError> {
		match self {
			OidcAuthentication::Valid(policy) => {
				crate::store::RequestPolicyTrait::apply(policy.as_ref(), client, log, req).await
			},
			OidcAuthentication::Invalid { reason } => {
				tracing::warn!(%reason, "rejecting request: oidc configuration is invalid");
				Err(ProxyError::OidcFailure(Error::Config(
					"oidc configuration is invalid".into(),
				)))
			},
		}
	}
}

impl crate::store::RequestPolicyTrait for OidcPolicy {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut Request,
	) -> Result<PolicyResponse, ProxyError> {
		let response = match self.handle_logout(req)? {
			Some(response) => response,
			None => Box::pin(self.apply(log, req, client.clone()))
				.await
				.map_err(ProxyError::OidcFailure)?,
		};
		match response.direct_response {
			Some(mut direct) => {
				crate::http::merge_in_headers(response.response_headers, direct.headers_mut());
				Err(ProxyError::direct_response(direct))
			},
			None => Ok(PolicyResponse {
				response_headers: response.response_headers,
			}),
		}
	}
}

/// Answers an unauthenticated request that cannot follow a login redirect: 401, with the login page
/// in `Location` when there is one.
pub(crate) fn login_required_response(
	req: &Request,
	login_page: Option<&str>,
) -> Result<Response, Error> {
	let mut response = crate::proxy::ProxyError::OidcFailure(Error::AuthenticationRequired)
		.into_response_with_grpc(crate::http::is_grpc_request(req));
	if let Some(destination) = login_page {
		response.headers_mut().insert(
			header::LOCATION,
			HeaderValue::from_str(destination).map_err(|e| Error::Config(e.to_string()))?,
		);
		response
			.headers_mut()
			.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	}
	Ok(response)
}

/// Redirects to the login page, with `returnTo` set to the current request.
pub(crate) fn login_page_redirect(
	req: &Request,
	mut login_page: http::Uri,
) -> Result<Response, Error> {
	crate::http::modify_query_parameters(
		&mut login_page,
		[(
			"returnTo",
			session::normalize_original_uri(req.uri().path_and_query()),
		)],
		std::iter::empty::<&str>(),
	)?;
	build_redirect_response(&login_page.to_string(), &[])
}

/// Detects browser navigation. Fetch metadata is authoritative; `Accept` is the fallback when absent.
pub(crate) fn is_browser_navigation(req: &Request) -> bool {
	match req.headers().get("sec-fetch-mode") {
		Some(mode) => mode == "navigate",
		None => accepts_html(req),
	}
}

/// Whether any `Accept` media range is `text/html`, ignoring parameters and case, across every
/// `Accept` header line.
fn accepts_html(req: &Request) -> bool {
	req
		.headers()
		.get_all(header::ACCEPT)
		.iter()
		.filter_map(|accept| accept.to_str().ok())
		.flat_map(|accept| accept.split(','))
		.filter_map(|range| range.split(';').next())
		.any(|media_type| media_type.trim().eq_ignore_ascii_case("text/html"))
}

fn is_cors_preflight(req: &Request) -> bool {
	req.method() == ::http::Method::OPTIONS
		&& req.headers().contains_key(header::ORIGIN)
		&& req
			.headers()
			.get(header::ACCESS_CONTROL_REQUEST_METHOD)
			.map(|value| !value.as_bytes().is_empty())
			.unwrap_or(false)
}

impl CallbackQuery {
	/// Parse callback query parameters from the request in a single pass.
	/// Returns `None` if the query does not contain `state` + (`code` | `error`),
	/// meaning this request is not an OAuth2 callback.
	fn parse(req: &Request) -> Option<Self> {
		let mut state = None;
		let mut code = None;
		let mut error = None;
		for (key, value) in
			url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
		{
			match key.as_ref() {
				"state" => state = Some(value.into_owned()),
				"code" => code = Some(value.into_owned()),
				"error" => error = Some(value.into_owned()),
				_ => {},
			}
		}
		let state = state?;
		if code.is_none() && error.is_none() {
			return None;
		}
		Some(CallbackQuery { state, code, error })
	}
}

pub(crate) fn build_redirect_response(
	location: &str,
	set_cookies: &[String],
) -> Result<Response, Error> {
	let mut response = ::http::Response::builder()
		.status(StatusCode::FOUND)
		.header(header::LOCATION, location);
	let headers = response
		.headers_mut()
		.ok_or_else(|| Error::Config("failed to build redirect response".into()))?;
	for cookie in set_cookies {
		headers.append(
			header::SET_COOKIE,
			HeaderValue::from_str(cookie)
				.map_err(|e| Error::Config(format!("invalid set-cookie header: {e}")))?,
		);
	}
	response
		.body(Body::empty())
		.map_err(|e| Error::Config(format!("failed to finalize redirect response: {e}")))
}

pub fn now_unix() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or(Duration::ZERO)
		.as_secs()
}

pub(crate) fn dedupe_scopes(mut scopes: Vec<String>) -> Vec<String> {
	scopes.insert(0, "openid".into());
	let mut seen = HashSet::new();
	scopes.retain(|scope| seen.insert(scope.clone()));
	scopes
}

pub(crate) fn cap_session_expiry(now: u64, ttl: Duration, claims: &Map<String, Value>) -> u64 {
	let ttl_exp = now.saturating_add(ttl.as_secs());
	match claims.get("exp").and_then(Value::as_u64) {
		Some(exp) => exp.min(ttl_exp),
		None => ttl_exp,
	}
}
