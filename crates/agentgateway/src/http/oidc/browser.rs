//! Configurable browser login and logout endpoints.
use ::http::{Method, StatusCode, Uri, header};

use super::{OidcPolicy, OidcResponse, build_redirect_response, session};
use crate::http::Request;
use crate::proxy::ProxyError;

impl OidcPolicy {
	pub(super) fn return_target(&self, uri: &Uri) -> String {
		let target = crate::http::query_parameter(uri, "returnTo")
			.and_then(|value| value.parse::<http::uri::PathAndQuery>().ok());
		let path = target.as_ref().map_or("/", http::uri::PathAndQuery::path);
		let target = session::normalize_original_uri(target.as_ref());
		if path == self.redirect_uri.callback_path
			|| self.login.as_ref().is_some_and(|v| path == v.path)
			|| self.logout.as_ref().is_some_and(|v| path == v.path)
		{
			"/".into()
		} else {
			target
		}
	}

	pub(super) fn handle_logout(&self, req: &Request) -> Result<Option<OidcResponse>, ProxyError> {
		if !self
			.logout
			.as_ref()
			.is_some_and(|logout| req.uri().path() == logout.path)
		{
			return Ok(None);
		}
		if req.method() != Method::POST {
			return Err(ProxyError::MethodNotAllowed);
		}
		// Require a same-origin form POST. An absent Origin is rejected too.
		if req
			.headers()
			.get(header::ORIGIN)
			.and_then(|v| v.to_str().ok())
			!= Some(self.redirect_uri.origin.as_str())
		{
			return Err(ProxyError::CsrfValidationFailed);
		}
		let mut cookies = vec![
			self
				.session
				.clear_cookie(&self.session.cookie_name, self.redirect_uri.https),
			self
				.session
				.clear_cookie(&self.session.refresh_cookie_name, self.redirect_uri.https),
		];
		// Cancel pending login attempts as well as the current session. Each attempt
		// has its own transaction cookie under this policy's prefix; clear_cookie
		// expires one exact name, so we must enumerate them from the request.
		let prefix = format!("{}.", self.session.transaction_cookie_prefix);
		cookies.extend(
			crate::http::iter_request_cookies(req)
				.filter(|cookie| cookie.value.is_some() && cookie.name.starts_with(prefix.as_bytes()))
				.filter_map(|cookie| std::str::from_utf8(cookie.name).ok())
				.map(|name| self.session.clear_cookie(name, self.redirect_uri.https)),
		);
		let mut response = build_redirect_response(
			self
				.logout
				.as_ref()
				.and_then(|v| v.redirect.as_deref())
				.or_else(|| self.login.as_ref().and_then(|v| v.redirect.as_deref()))
				.unwrap_or("/"),
			&cookies,
		)
		.map_err(ProxyError::OidcFailure)?;
		*response.status_mut() = StatusCode::SEE_OTHER;
		response.headers_mut().insert(
			header::CACHE_CONTROL,
			http::HeaderValue::from_static("no-store"),
		);
		Ok(Some(OidcResponse::default().with_response(response)))
	}
}
