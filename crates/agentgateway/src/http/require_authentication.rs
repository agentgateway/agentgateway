use crate::http::{PolicyResponse, Request, apikey, basicauth, jwt, oidc};
use crate::proxy::ProxyError;
use crate::*;

/// A credential type that a feature or route accepts, established by an authentication policy on the
/// gateway or route.
#[apply(schema_enum!)]
pub enum AuthCredential {
	/// A browser session or ID token from an `oidc` policy.
	Oidc,
	/// A JWT from a `jwtAuth` or `mcpAuthentication` policy.
	JwtAuth,
	/// An API key from an `apiKey` policy.
	ApiKey,
	/// Basic Auth credentials from a `basicAuth` policy.
	BasicAuth,
}

impl AuthCredential {
	fn present(self, req: &Request) -> bool {
		let ext = req.extensions();
		match self {
			AuthCredential::Oidc => ext.get::<oidc::Authenticated>().is_some(),
			AuthCredential::JwtAuth => {
				ext.get::<jwt::Claims>().is_some() && ext.get::<oidc::Authenticated>().is_none()
			},
			AuthCredential::ApiKey => ext.get::<apikey::Claims>().is_some(),
			AuthCredential::BasicAuth => ext.get::<basicauth::Claims>().is_some(),
		}
	}
}

/// Requires at least one of the accepted credentials, as established by authentication policies that
/// ran earlier on the gateway or route. Requests without one are answered with 401, or sent to the
/// login page when one is set.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequireAuthentication {
	/// Accepted credentials. Empty allows unauthenticated requests.
	pub accepts: Vec<AuthCredential>,
	/// Login page for unauthenticated browsers. Navigations are redirected to it, and other requests
	/// receive it in the 401 `Location` header.
	#[serde(with = "http_serde::option::uri")]
	pub login_page: Option<::http::Uri>,
}

impl crate::store::RequestPolicyTrait for RequireAuthentication {
	async fn apply(
		&self,
		_client: &crate::proxy::httpproxy::PolicyClient,
		_log: &mut crate::telemetry::log::RequestLog,
		req: &mut Request,
	) -> Result<PolicyResponse, ProxyError> {
		if self.accepts.is_empty() || self.accepts.iter().any(|c| c.present(req)) {
			return Ok(PolicyResponse::default());
		}
		let Some(login) = &self.login_page else {
			match self.accepts.as_slice() {
				[AuthCredential::BasicAuth] => {
					if let Some(challenge) = req.extensions_mut().remove::<basicauth::Error>() {
						return Err(ProxyError::BasicAuthenticationFailure(challenge));
					}
				},
				[AuthCredential::ApiKey] => {
					return Err(ProxyError::APIKeyAuthenticationFailure(
						apikey::Error::Missing,
					));
				},
				_ => {},
			}
			return Err(crate::mcp::auth::McpResourceChallenge::wrap(
				req,
				ProxyError::JwtAuthenticationFailure(jwt::TokenError::Missing),
			));
		};
		let response = if oidc::is_browser_navigation(req) {
			oidc::login_page_redirect(req, login.clone())
		} else {
			oidc::login_required_response(req, Some(&login.to_string()))
		};
		Err(response.map_or_else(ProxyError::OidcFailure, ProxyError::direct_response))
	}
}
