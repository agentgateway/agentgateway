use axum::http::StatusCode;
use axum_core::response::IntoResponse;
use bytes::Bytes;
use http::Method;
use http::uri::PathAndQuery;
use secrecy::ExposeSecret;
use tracing::{debug, warn};

use crate::http::jwt::Claims;
use crate::http::oauth::{
	authorization_server_metadata_url, entra_endpoints, openid_configuration_metadata_url,
};
use crate::http::*;
use crate::json;
use crate::json::from_body_with_limit;
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, dtrace};
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{McpAuthentication, McpIDP};

/// Marks a request whose path was reserved for OAuth before route policies ran.
#[derive(Clone, Copy)]
pub(crate) struct ReservedOAuthPath;

pub(crate) fn is_well_known_endpoint(path: &str) -> bool {
	path == "/.well-known/oauth-protected-resource"
		|| path.starts_with("/.well-known/oauth-protected-resource/")
		|| path == "/.well-known/oauth-authorization-server"
		|| path.starts_with("/.well-known/oauth-authorization-server/")
}

pub(super) async fn apply_token_validation(
	req: &mut Request,
	auth: &McpAuthentication,
) -> Result<(), ProxyError> {
	// skip well-known OAuth endpoints for authn
	if is_well_known_endpoint(req.uri().path()) {
		return Ok(());
	}
	// If a previous JWT policy stripped the token, we cannot validate MCP-specific auth requirements.
	if req.extensions().get::<Claims>().is_some() && !auth.jwt_validator.has_token(req) {
		if auth.mode == crate::types::agent::McpAuthenticationMode::Permissive {
			dtrace::pol_result!(
				"jwt",
				dtrace::Warn,
				Skip,
				"MCP JWT validation skipped in permissive mode: token removed by a Gateway or Route level JWT policy; set preserveToken on that policy"
			);
			return Ok(());
		}
		let err = ProxyError::ProcessingString(
			"MCP backend authentication configured but the token was removed by a Gateway or Route level JWT policy; set preserveToken on that policy".to_string(),
		);
		return Err(create_auth_required_response(err, req, auth));
	}

	debug!(
		"MCP auth configured; validating Authorization header (mode={:?})",
		auth.mode
	);
	auth.jwt_validator.apply(None, req).await.map_err(|e| {
		create_auth_required_response(ProxyError::JwtAuthenticationFailure(e), req, auth)
	})?;
	Ok(())
}

pub(crate) async fn enforce_authentication(
	req: &mut Request,
	auth: &McpAuthentication,
	client: &PolicyClient,
) -> Result<Option<Response>, ProxyError> {
	// skip well-known OAuth endpoints and OAuth flow endpoints for authn
	// These are pre-authentication endpoints that must be publicly accessible:
	// - /.well-known/oauth-* metadata endpoints
	// - /authorize and /token (Entra proxied endpoints)
	// - /client-registration (DCR endpoint)
	if !is_well_known_endpoint(req.uri().path()) && !is_oauth_flow_endpoint(req.uri().path(), auth) {
		apply_token_validation(req, auth).await?;
	}

	handle_mcp_request(req, auth, client).await
}

/// Check if the path is an OAuth flow endpoint that should bypass JWT validation.
/// These are pre-authentication endpoints advertised in AS metadata:
/// - Entra: /authorize and /token (proxied to strip RFC 8707 resource param)
/// - All providers with adapter: /client-registration (DCR endpoint)
fn is_oauth_flow_endpoint(path: &str, auth: &McpAuthentication) -> bool {
	// Client registration is a pre-auth DCR endpoint for all providers
	if path.ends_with("/client-registration") && !path.starts_with("/.well-known/") {
		return true;
	}

	// Entra-specific: /authorize and /token endpoints under issuer path
	if matches!(auth.provider, Some(McpIDP::Entra {})) {
		// Entra endpoints are served under the issuer path, not under /.well-known/
		// Match paths ending with /authorize or /token that are not under /.well-known/
		if (path.ends_with("/authorize") || path.ends_with("/token"))
			&& !path.starts_with("/.well-known/")
		{
			return true;
		}
	}

	false
}

pub(crate) async fn handle_mcp_request(
	req: &mut Request,
	auth: &McpAuthentication,
	client: &PolicyClient,
) -> Result<Option<Response>, ProxyError> {
	match req.uri().path() {
		// TODO: indicate this is a DirectResponse
		path
			if path.starts_with("/.well-known/oauth-authorization-server/")
				&& path.ends_with("/client-registration") =>
		{
			Ok(Some(
				client_registration(req, auth, client.clone())
					.await
					.map_err(|e| {
						warn!("client_registration error: {}", e);
						StatusCode::INTERNAL_SERVER_ERROR
					})
					.into_response()
					.map(Body::new),
			))
		},
		path
			if path == "/.well-known/oauth-protected-resource"
				|| path.starts_with("/.well-known/oauth-protected-resource/") =>
		{
			Ok(Some(
				protected_resource_metadata(req, auth)
					.await
					.into_response()
					.map(Body::new),
			))
		},
		// Entra rejects the RFC 8707 `resource` parameter (AADSTS9010010), so the gateway
		// advertises proxied authorization/token endpoints that strip it before forwarding to Entra.
		// These endpoints can be under either the well-known AS metadata path or the issuer path.
		path
			if matches!(auth.provider, Some(McpIDP::Entra {}))
				&& path.ends_with("/authorize")
				&& (path.starts_with("/.well-known/oauth-authorization-server/")
					|| !path.starts_with("/.well-known/")) =>
		{
			Ok(Some(
				entra_authorize(req, auth)
					.map_err(|e| {
						warn!("entra authorize error: {}", e);
						StatusCode::INTERNAL_SERVER_ERROR
					})
					.into_response()
					.map(Body::new),
			))
		},
		path
			if matches!(auth.provider, Some(McpIDP::Entra {}))
				&& path.ends_with("/token")
				&& (path.starts_with("/.well-known/oauth-authorization-server/")
					|| !path.starts_with("/.well-known/")) =>
		{
			Ok(Some(
				entra_token(req, auth, client.clone())
					.await
					.map_err(|e| {
						warn!("entra token error: {}", e);
						StatusCode::INTERNAL_SERVER_ERROR
					})
					.into_response()
					.map(Body::new),
			))
		},
		path
			if path == "/.well-known/oauth-authorization-server"
				|| path.starts_with("/.well-known/oauth-authorization-server/") =>
		{
			Ok(Some(
				authorization_server_metadata(req, auth, client.clone())
					.await
					.map_err(|e| {
						warn!("authorization_server_metadata error: {}", e);
						StatusCode::INTERNAL_SERVER_ERROR
					})
					.into_response()
					.map(Body::new),
			))
		},
		_ => {
			// Backend requests may use a different URI; retain the client's discovery URL.
			let challenge = McpResourceChallenge::new(req, auth);
			req.extensions_mut().insert(challenge);
			Ok(None)
		},
	}
}

pub(crate) fn create_auth_required_response(
	inner: ProxyError,
	req: &Request,
	auth: &McpAuthentication,
) -> ProxyError {
	ProxyError::McpAuthenticationFailure(Box::new(inner), McpResourceChallenge::new(req, auth))
}

/// Saved by MCP auth so later token failures point clients to the original resource metadata URL.
#[derive(Clone, Debug)]
pub struct McpResourceChallenge {
	metadata_url: String,
}

impl McpResourceChallenge {
	pub fn new(req: &Request, auth: &McpAuthentication) -> Self {
		let request_uri = request_uri_for_oauth_metadata(req);
		let request_path = request_uri.path();
		// If the `resource` is explicitly configured, use that as the base.
		// Otherwise, derive it from the the request URL
		let proxy_url = auth
			.resource_metadata
			.extra
			.get("resource")
			.and_then(|v| v.as_str())
			.and_then(|u| http::uri::Uri::try_from(u).ok())
			.and_then(|uri| {
				let mut parts = uri.into_parts();
				parts.path_and_query = Some(PathAndQuery::from_static("/"));
				Uri::from_parts(parts).ok()
			})
			.and_then(|uri| uri.to_string().strip_suffix("/").map(ToString::to_string))
			.unwrap_or_else(|| get_redirect_url(req, request_path));
		Self {
			metadata_url: format!("{proxy_url}/.well-known/oauth-protected-resource{request_path}"),
		}
	}

	pub fn metadata_url(&self) -> &str {
		&self.metadata_url
	}

	pub fn wrap(req: &Request, error: ProxyError) -> ProxyError {
		match req.extensions().get::<Self>() {
			Some(challenge) => ProxyError::McpAuthenticationFailure(Box::new(error), challenge.clone()),
			None => error,
		}
	}
}

pub(super) async fn protected_resource_metadata(
	req: &mut Request,
	auth: &McpAuthentication,
) -> Response {
	let new_uri = strip_oauth_protected_resource_prefix(req);

	// Determine the issuer to use - either use the same request URL and path that it was initially with,
	// or else keep the auth.issuer
	let issuer = if auth.provider.is_some() || auth.client_id.is_some() {
		// When a provider or clientId is configured, use the same request URL with the well-known prefix stripped.
		// RFC 8414 discovery drops a trailing slash, so the advertised issuer must not carry one.
		new_uri.trim_end_matches('/').to_string()
	} else {
		// Neither configured, use the original issuer
		auth.issuer.clone()
	};

	let json_body = auth.resource_metadata.to_rfc_json(new_uri, issuer);

	::http::Response::builder()
		.status(StatusCode::OK)
		.header("content-type", "application/json")
		.header("access-control-allow-origin", "*")
		.header("access-control-allow-methods", "GET, OPTIONS")
		.header("access-control-allow-headers", "content-type")
		.body(Body::from(Bytes::from(
			serde_json::to_string(&json_body).unwrap_or_default(),
		)))
		.unwrap_or_else(|_| {
			::http::Response::builder()
				.status(StatusCode::INTERNAL_SERVER_ERROR)
				.body(Body::empty())
				.unwrap()
		})
}

fn get_redirect_url(req: &Request, strip_base: &str) -> String {
	let uri = request_uri_for_oauth_metadata(req);

	uri
		.path()
		.strip_suffix(strip_base)
		.map(|p| uri_with_path(uri.clone(), p))
		.unwrap_or(uri.to_string())
}

fn strip_oauth_protected_resource_prefix(req: &Request) -> String {
	let uri = request_uri_for_oauth_metadata(req);

	let path = uri.path().to_string();
	const OAUTH_PREFIX: &str = "/.well-known/oauth-protected-resource";

	// Remove the oauth-protected-resource prefix and keep the remaining path
	if let Some(remaining_path) = path.strip_prefix(OAUTH_PREFIX) {
		uri_with_path(uri, remaining_path)
	} else {
		// If the prefix is not found, return the original URI
		uri.to_string()
	}
}

fn issuer_from_authorization_server_metadata_request(req: &Request) -> Option<String> {
	const OAUTH_PREFIX: &str = "/.well-known/oauth-authorization-server";
	let external_uri = request_uri_for_oauth_metadata(req);
	let issuer_path = issuer_path_from_metadata_path(external_uri.path(), OAUTH_PREFIX)
		.or_else(|| issuer_path_from_metadata_path(req.uri().path(), OAUTH_PREFIX))?
		.to_string();
	Some(uri_with_path(external_uri, &issuer_path))
}

fn rewrite_authorization_server_issuer(
	req: &Request,
	auth: &McpAuthentication,
	metadata: &mut serde_json::Value,
) -> Result<(), ProxyError> {
	if auth.provider.is_none() && auth.client_id.is_none() {
		// Without a provider adapter or clientId, authorization server metadata should keep advertising the
		// upstream IdP issuer (auth.issuer) rather than presenting the gateway as the
		// authorization server issuer.
		return Ok(());
	}
	let Some(issuer) = configured_authorization_server(auth)
		.or_else(|| issuer_from_authorization_server_metadata_request(req))
	else {
		return Ok(());
	};
	let Some(metadata) = metadata.as_object_mut() else {
		return Err(ProxyError::ProcessingString(
			"authorization server metadata must be a JSON object".to_string(),
		));
	};
	metadata.insert("issuer".to_string(), serde_json::Value::String(issuer));
	// RFC 8414 section 2.1: a client that reads signed_metadata must prefer its values over the
	// plain ones. The IdP signed its own issuer and endpoints, so keeping the JWT would override
	// the issuer set above and send the client back to the IdP. The gateway cannot re-sign it.
	metadata.remove("signed_metadata");
	Ok(())
}

fn issuer_path_from_metadata_path<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
	if let Some(remaining_path) = path.strip_prefix(prefix)
		&& (remaining_path.is_empty() || remaining_path.starts_with('/'))
	{
		return Some(remaining_path);
	}

	// Older MCP clients append the well-known suffix to the resource path instead of using
	// RFC 8414's insertion-before-path form.
	path
		.strip_suffix(prefix)
		.or_else(|| path.strip_suffix(&format!("{prefix}/")))
}

fn uri_with_path(uri: Uri, path: &str) -> String {
	let mut parts = uri.into_parts();
	let path_and_query = if path.is_empty() {
		PathAndQuery::from_static("/")
	} else {
		PathAndQuery::try_from(path.to_string()).unwrap_or_else(|_| PathAndQuery::from_static("/"))
	};
	parts.path_and_query = Some(path_and_query);

	let uri = Uri::from_parts(parts)
		.map(|uri| uri.to_string())
		.unwrap_or_default();
	if path.is_empty() {
		uri.strip_suffix('/').unwrap_or(&uri).to_string()
	} else {
		uri
	}
}

fn request_uri_for_oauth_metadata(req: &Request) -> Uri {
	let uri = req
		.extensions()
		.get::<filters::OriginalUrl>()
		.map(|u| u.0.clone())
		.unwrap_or_else(|| req.uri().clone());

	crate::http::x_headers::apply_forwarded_scheme(uri, req.headers())
}

pub(super) async fn authorization_server_metadata(
	req: &mut Request,
	auth: &McpAuthentication,
	client: PolicyClient,
) -> Result<Response, ProxyError> {
	// RFC 8414 URL for standard AS metadata. Keycloak does not implement RFC 8414; it only
	// exposes OpenID Provider Metadata at {issuer}/.well-known/openid-configuration (OIDC Discovery).
	let metadata_uri = match &auth.provider {
		// Keycloak, Okta, Descope, and authentik do not support the RFC 8414 path-based issuer
		// format; they serve metadata at {issuer}/.well-known/openid-configuration (OIDC Discovery).
		Some(McpIDP::Keycloak { .. })
		| Some(McpIDP::Okta {})
		| Some(McpIDP::Descope {})
		| Some(McpIDP::Authentik {}) => openid_configuration_metadata_url(&auth.issuer),
		// Entra does not implement RFC 8414 either; it only serves OIDC Discovery documents.
		// Always fetch the v2.0 document (derived from the tenant in the issuer) so the
		// advertised endpoints support the scope/PKCE flows MCP clients use, even when the
		// configured issuer is the v1 form (sts.windows.net) used for token validation.
		Some(McpIDP::Entra {}) => {
			entra_endpoints(&auth.issuer)
				.map_err(ProxyError::ProcessingString)?
				.openid_configuration
		},
		_ => authorization_server_metadata_url(&auth.issuer),
	};
	let ureq = ::http::Request::builder()
		.uri(metadata_uri)
		.body(crate::http::Body::empty())?;
	let client = client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc);
	let mut upstream = client.simple_call(ureq).await?;
	// Without an adapter the gateway cannot know whether the IdP only serves OIDC Discovery.
	if !upstream.status().is_success() && matches!(auth.provider, None | Some(McpIDP::Auth0 {})) {
		let ureq = ::http::Request::builder()
			.uri(openid_configuration_metadata_url(&auth.issuer))
			.body(crate::http::Body::empty())?;
		upstream = client.simple_call(ureq).await?;
	}
	let limit = crate::http::response_buffer_limit(&upstream);
	let mut resp: serde_json::Value = from_body_with_limit(upstream.into_body(), limit)
		.await
		.map_err(ProxyError::Body)?;
	rewrite_authorization_server_metadata(req, auth, &mut resp)?;

	let response = ::http::Response::builder()
		.status(StatusCode::OK)
		.header("content-type", "application/json")
		.header("access-control-allow-origin", "*")
		.header("access-control-allow-methods", "GET, OPTIONS")
		.header("access-control-allow-headers", "content-type")
		.body(Body::from(Bytes::from(
			serde_json::to_string(&resp).map_err(|e| ProxyError::Body(crate::http::Error::new(e)))?,
		)))?;

	Ok(response)
}

// The sole configured `authorizationServers` entry, which the protected resource metadata
// advertises in place of the request URL.
fn configured_authorization_server(auth: &McpAuthentication) -> Option<String> {
	let metadata = auth
		.resource_metadata
		.to_rfc_json(String::new(), String::new());
	let [issuer] = metadata
		.get("authorization_servers")?
		.as_array()?
		.as_slice()
	else {
		return None;
	};
	issuer
		.as_str()
		.filter(|issuer| !issuer.is_empty())
		.map(str::to_owned)
}

fn authorization_server_metadata_base_uri(req: &Request, auth: &McpAuthentication) -> String {
	configured_authorization_server(auth)
		.map(|issuer| authorization_server_metadata_url(issuer.trim_end_matches('/')))
		.unwrap_or_else(|| {
			// Drop any query so endpoints appended to this base stay in the path.
			let uri = request_uri_for_oauth_metadata(req);
			let path = uri.path().to_string();
			uri_with_path(uri, &path)
		})
}

fn rewrite_authorization_server_metadata(
	req: &Request,
	auth: &McpAuthentication,
	resp: &mut serde_json::Value,
) -> Result<(), ProxyError> {
	let current_uri = authorization_server_metadata_base_uri(req, auth);
	match &auth.provider {
		Some(McpIDP::Auth0 {}) => {
			// Auth0 does not support RFC 8707. We can workaround this by prepending an audience
			let Some(serde_json::Value::String(ae)) =
				json::traverse_mut(resp, &["authorization_endpoint"])
			else {
				return Err(ProxyError::ProcessingString(
					"authorization_endpoint missing".to_string(),
				));
			};
			// If the user provided multiple audiences with auth0, just prepend the first one
			if let Some(aud) = auth.audiences.first() {
				ae.push_str(&format!("?audience={}", aud));
			}
		},
		Some(McpIDP::Okta {}) => {
			// Okta does not support RFC 8707. Workaround by appending audience as a query param.
			let Some(serde_json::Value::String(ae)) =
				json::traverse_mut(resp, &["authorization_endpoint"])
			else {
				return Err(ProxyError::ProcessingString(
					"authorization_endpoint missing".to_string(),
				));
			};
			if let Some(aud) = auth.audiences.first() {
				ae.push_str(&format!("?audience={}", aud));
			}

			// Okta doesn't do CORS for client registrations — proxy it (same pattern as Keycloak)
			if let Some(serde_json::Value::String(re)) =
				json::traverse_mut(resp, &["registration_endpoint"])
			{
				*re = format!("{current_uri}/client-registration");
			}
		},
		Some(McpIDP::Descope {}) => {
			// Descope supports RFC 8707, so no audience workaround needed.
			// Management DCR endpoint likely lacks CORS — proxy it.
			// Note: DCR requires a management key; recommend using clientId short-circuit instead.
			if let Some(serde_json::Value::String(re)) =
				json::traverse_mut(resp, &["registration_endpoint"])
			{
				*re = format!("{current_uri}/client-registration");
			}
		},
		Some(McpIDP::Keycloak { .. }) => {
			// Keycloak does not support RFC 8707.
			// We do not currently have a workload :-(
			// users will have to hardcode the audience.
			// https://github.com/keycloak/keycloak/issues/10169 and https://github.com/keycloak/keycloak/issues/14355

			// Keycloak doesn't do CORS for client registrations
			// https://github.com/keycloak/keycloak/issues/39629
			// We can workaround this by proxying it
			if let Some(serde_json::Value::String(re)) =
				json::traverse_mut(resp, &["registration_endpoint"])
			{
				*re = format!("{current_uri}/client-registration");
			} else if auth.client_id.is_none() {
				return Err(ProxyError::ProcessingString(
					"registration_endpoint missing".to_string(),
				));
			}
		},
		Some(McpIDP::Authentik {}) => {
			// authentik does not support RFC 8707, and has no audience query parameter workaround.
			// Tokens carry the OAuth client ID in `aud`, so users must configure `audiences`
			// with the pre-registered client ID.

			// authentik does not implement Dynamic Client Registration (RFC 7591), so its
			// discovery metadata has no registration_endpoint at all:
			// https://github.com/goauthentik/authentik/issues/8751
			// Inject one pointing at the gateway so MCP clients can complete DCR against
			// the pre-registered client configured via `clientId`.
			if let Some(obj) = resp.as_object_mut() {
				obj.insert(
					"registration_endpoint".to_string(),
					serde_json::Value::String(format!("{current_uri}/client-registration")),
				);
			}
		},
		Some(McpIDP::Entra {}) => {
			// Use the same issuer that rewrite_authorization_server_issuer advertises so
			// endpoint URLs stay consistent with the issuer field. This fixes RFC 8414 §3.3
			// issuer validation in strict MCP clients (e.g. GitHub Copilot CLI with
			// typescript-sdk >= 2026-07-28).
			let issuer = configured_authorization_server(auth)
				.map(|issuer| issuer.trim_end_matches('/').to_string())
				.or_else(|| issuer_from_authorization_server_metadata_request(req))
				.unwrap_or_else(|| current_uri.clone());

			// Entra rejects the RFC 8707 `resource` parameter (AADSTS9010010). Advertise
			// gateway-proxied authorization/token endpoints that strip it before forwarding.
			let Some(serde_json::Value::String(ae)) =
				json::traverse_mut(resp, &["authorization_endpoint"])
			else {
				return Err(ProxyError::ProcessingString(
					"authorization_endpoint missing".to_string(),
				));
			};
			*ae = format!("{issuer}/authorize");
			let Some(serde_json::Value::String(te)) = json::traverse_mut(resp, &["token_endpoint"])
			else {
				return Err(ProxyError::ProcessingString(
					"token_endpoint missing".to_string(),
				));
			};
			*te = format!("{issuer}/token");

			if let Some(obj) = resp.as_object_mut() {
				// Entra does not implement RFC 7591 (no registration_endpoint in its metadata);
				// advertise the gateway's registration endpoint, which short-circuits with the
				// configured clientId.
				obj.insert(
					"registration_endpoint".to_string(),
					serde_json::Value::String(format!("{issuer}/client-registration")),
				);
				// Entra supports PKCE (S256) but omits it from its discovery document; MCP
				// clients require it to be advertised.
				obj
					.entry("code_challenge_methods_supported")
					.or_insert_with(|| serde_json::json!(["S256"]));
			}
		},
		_ => {},
	}

	// With clientId set the gateway answers registration itself, whatever the provider.
	if auth.client_id.is_some()
		&& let Some(obj) = resp.as_object_mut()
	{
		obj.insert(
			"registration_endpoint".to_string(),
			serde_json::Value::String(format!("{current_uri}/client-registration")),
		);
	}

	rewrite_authorization_server_issuer(req, auth, resp)
}

pub(super) async fn client_registration(
	req: &mut Request,
	auth: &McpAuthentication,
	client: PolicyClient,
) -> Result<Response, ProxyError> {
	if let Some(client_id) = &auth.client_id {
		return build_mock_dcr_response(req, client_id).await;
	}

	// Normalize issuer URL by removing trailing slashes to avoid double-slash in path
	let issuer = auth.issuer.trim_end_matches('/');
	let registration_uri = match &auth.provider {
		Some(McpIDP::Entra {}) => {
			// Entra has no Dynamic Client Registration endpoint to proxy to; registration only
			// works via the clientId short-circuit above.
			return Err(ProxyError::ProcessingString(
				"Entra ID does not support Dynamic Client Registration (RFC 7591); set `clientId` on mcpAuthentication to a pre-registered app registration".to_string(),
			));
		},
		Some(McpIDP::Okta {}) => {
			// Okta's DCR endpoint is relative to the org URL, not the issuer.
			// Issuer: https://trial-xxx.okta.com/oauth2/default
			// DCR:    https://trial-xxx.okta.com/oauth2/v1/clients
			let parsed: url::Url = issuer
				.parse()
				.map_err(|e| ProxyError::ProcessingString(format!("invalid issuer URL: {e}")))?;
			let origin = parsed.origin().ascii_serialization();
			format!("{origin}/oauth2/v1/clients")
		},
		Some(McpIDP::Descope {}) => {
			// DCR endpoint: https://api.descope.com/v1/mgmt/mcp/client/{project-id}/{server-id}/register
			// Derived from agentic issuer: https://api.descope.com/v1/apps/agentic/{project-id}/{server-id}
			let parsed: url::Url = issuer
				.parse()
				.map_err(|e| ProxyError::ProcessingString(format!("invalid issuer URL: {e}")))?;
			let segments: Vec<&str> = parsed.path().trim_start_matches('/').split('/').collect();
			if segments.len() >= 5
				&& segments[0] == "v1"
				&& segments[1] == "apps"
				&& segments[2] == "agentic"
			{
				let (project_id, server_id) = (segments[3], segments[4]);
				let origin = parsed.origin().ascii_serialization();
				format!("{origin}/v1/mgmt/mcp/client/{project_id}/{server_id}/register")
			} else {
				return Err(ProxyError::ProcessingString(
					"Descope DCR requires an agentic issuer URL".to_string(),
				));
			}
		},
		Some(McpIDP::Authentik {}) => {
			// authentik has no DCR endpoint to proxy to (RFC 7591 is unimplemented:
			// https://github.com/goauthentik/authentik/issues/8751). The only supported flow
			// is a pre-registered client via `clientId`, which is handled above.
			return Err(ProxyError::ProcessingString(
				"authentik does not support Dynamic Client Registration; set clientId to a pre-registered public client".to_string(),
			));
		},
		// Keycloak and default
		_ => format!("{issuer}/clients-registrations/openid-connect"),
	};
	let ureq = ::http::Request::builder()
		.uri(registration_uri)
		.method(Method::POST)
		.body(std::mem::take(req.body_mut()))?;

	let mut upstream = client
		.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc)
		.simple_call(ureq)
		.await?;

	// Add CORS headers to the response
	let headers = upstream.headers_mut();
	headers.insert("access-control-allow-origin", "*".parse().unwrap());
	headers.insert(
		"access-control-allow-methods",
		"POST, OPTIONS".parse().unwrap(),
	);
	headers.insert(
		"access-control-allow-headers",
		"content-type".parse().unwrap(),
	);

	Ok(upstream)
}

/// Proxy an OAuth authorization request to Entra, stripping the RFC 8707 `resource` parameter.
///
/// Entra's v2.0 endpoint rejects requests carrying `resource` alongside v2-style `scope`
/// values with `AADSTS9010010: invalid_target`, but MCP clients are required by the MCP
/// authorization spec to send it. The gateway advertises this endpoint in the served AS
/// metadata and redirects the user agent to the real Entra authorize endpoint without it.
pub(super) fn entra_authorize(
	req: &Request,
	auth: &McpAuthentication,
) -> Result<Response, ProxyError> {
	let endpoints = entra_endpoints(&auth.issuer).map_err(ProxyError::ProcessingString)?;
	let mut location: Uri = match req.uri().query() {
		Some(query) => format!("{}?{}", endpoints.authorization_endpoint, query),
		None => endpoints.authorization_endpoint,
	}
	.parse()
	.map_err(|e| ProxyError::ProcessingString(format!("invalid authorize URL: {e}")))?;
	crate::http::modify_query_parameters(
		&mut location,
		std::iter::empty::<(&str, &str)>(),
		["resource"],
	)
	.map_err(|e| ProxyError::ProcessingString(e.to_string()))?;
	Ok(
		::http::Response::builder()
			.status(StatusCode::FOUND)
			.header(::http::header::LOCATION, location.to_string())
			.body(Body::empty())?,
	)
}

/// Proxy an OAuth token request to Entra, stripping the RFC 8707 `resource` parameter
/// (see [`entra_authorize`]) and injecting the configured client secret when the client did
/// not supply one. Entra app registrations under the Web platform are confidential clients
/// and require the secret at the token endpoint, while public clients (PKCE-only) do not.
///
/// The secret is only attached when the request is for the configured `clientId` (the app
/// registration the secret belongs to) and uses a user-delegated grant (`authorization_code`,
/// `refresh_token`). This endpoint is reachable pre-authentication, so injecting the secret
/// into other grant types — notably `client_credentials` — would let any caller mint
/// app-level tokens with the gateway's credential.
pub(super) async fn entra_token(
	req: &mut Request,
	auth: &McpAuthentication,
	client: PolicyClient,
) -> Result<Response, ProxyError> {
	// CORS (including preflight) is the responsibility of the route's cors policy.
	if req.method() != Method::POST {
		return Ok(
			::http::Response::builder()
				.status(StatusCode::METHOD_NOT_ALLOWED)
				.header(::http::header::ALLOW, "POST")
				.body(Body::empty())?,
		);
	}

	let endpoints = entra_endpoints(&auth.issuer).map_err(ProxyError::ProcessingString)?;
	// Clients using client_secret_basic carry their credentials in the Authorization header;
	// forward it and don't inject a second credential.
	let authorization = req.headers().get(::http::header::AUTHORIZATION).cloned();
	let limit = crate::http::buffer_limit(req);
	let body = std::mem::take(req.body_mut());
	let bytes = crate::http::read_body_with_limit(body, limit)
		.await
		.map_err(ProxyError::Body)?;

	let parsed = parse_entra_token_form(&bytes);
	// The configured secret belongs to the app registration identified by the configured
	// clientId (the one the DCR short-circuit hands out); never attach it to a request for
	// any other client_id.
	let client_id_matches = auth.client_id.is_some() && parsed.client_id == auth.client_id;
	let mut form = parsed.form;
	if authorization.is_none()
		&& !parsed.has_client_secret
		&& client_id_matches
		&& entra_grant_may_use_client_secret(parsed.grant_type.as_deref())
		&& let Some(secret) = &auth.client_secret
	{
		form = url::form_urlencoded::Serializer::new(form)
			.append_pair("client_secret", secret.expose_secret())
			.finish();
	}

	let mut builder = ::http::Request::builder()
		.uri(endpoints.token_endpoint)
		.method(Method::POST)
		.header(
			::http::header::CONTENT_TYPE,
			"application/x-www-form-urlencoded",
		);
	if let Some(authorization) = authorization {
		builder = builder.header(::http::header::AUTHORIZATION, authorization);
	}
	let ureq = builder.body(Body::from(form))?;
	let upstream = client
		.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc)
		.simple_call(ureq)
		.await?;

	Ok(upstream)
}

/// An OAuth token request form re-encoded without any `resource` parameters, plus the fields
/// needed to decide whether the configured client secret may be attached.
struct EntraTokenForm {
	form: String,
	has_client_secret: bool,
	grant_type: Option<String>,
	client_id: Option<String>,
}

/// Only user-delegated grants may have the gateway's client secret attached; see
/// [`entra_token`].
fn entra_grant_may_use_client_secret(grant_type: Option<&str>) -> bool {
	matches!(grant_type, Some("authorization_code" | "refresh_token"))
}

fn parse_entra_token_form(input: &[u8]) -> EntraTokenForm {
	let mut has_client_secret = false;
	let mut grant_type = None;
	let mut client_id = None;
	let mut serializer = url::form_urlencoded::Serializer::new(String::new());
	for (k, v) in url::form_urlencoded::parse(input) {
		match k.as_ref() {
			"client_secret" => has_client_secret = true,
			"grant_type" => grant_type = Some(v.to_string()),
			"client_id" => client_id = Some(v.to_string()),
			_ => {},
		}
		if k != "resource" {
			serializer.append_pair(&k, &v);
		}
	}
	EntraTokenForm {
		form: serializer.finish(),
		has_client_secret,
		grant_type,
		client_id,
	}
}

const MOCK_DCR_CLIENT_ID_ISSUED_AT: u64 = 0;

/// Build the mock Dynamic Client Registration response used when
/// `MCPAuthentication.clientId` is configured.
///
/// This path is for pre-registered IdP clients. The gateway is not creating
/// a client upstream, so return deterministic registration metadata and carry
/// forward only the requested redirect URIs that strict MCP clients validate.
async fn build_mock_dcr_response(
	req: &mut Request,
	client_id: &str,
) -> Result<Response, ProxyError> {
	let limit = crate::http::buffer_limit(req);
	let body = std::mem::take(req.body_mut());
	let bytes = crate::http::read_body_with_limit(body, limit)
		.await
		.map_err(ProxyError::Body)?;

	let redirect_uris = serde_json::from_slice::<serde_json::Value>(&bytes)
		.ok()
		.and_then(|json| json.get("redirect_uris").filter(|v| v.is_array()).cloned())
		.unwrap_or_else(|| serde_json::json!([]));

	let response_json = serde_json::json!({
		"client_id": client_id,
		"client_id_issued_at": MOCK_DCR_CLIENT_ID_ISSUED_AT,
		"token_endpoint_auth_method": "none",
		"grant_types": ["authorization_code"],
		"response_types": ["code"],
		"redirect_uris": redirect_uris,
	});

	let body_bytes = bytes::Bytes::from(
		serde_json::to_vec(&response_json).map_err(|e| ProxyError::ProcessingString(e.to_string()))?,
	);
	Ok(
		::http::Response::builder()
			.status(::http::StatusCode::CREATED)
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(Body::from(body_bytes))?,
	)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use http::header::WWW_AUTHENTICATE;

	use super::*;

	#[test]
	fn request_uri_for_oauth_metadata_uses_x_forwarded_proto() {
		let req = ::http::Request::builder()
			.uri("http://example.com/.well-known/oauth-protected-resource/mcp")
			.header("x-forwarded-proto", "https")
			.body(Body::empty())
			.expect("request should build");

		assert_eq!(
			request_uri_for_oauth_metadata(&req).to_string(),
			"https://example.com/.well-known/oauth-protected-resource/mcp"
		);
	}

	#[rstest::rstest]
	#[case::root(
		"https://gateway.example.com/.well-known/oauth-authorization-server",
		"https://gateway.example.com"
	)]
	#[case::path(
		"https://gateway.example.com/.well-known/oauth-authorization-server/example/mcp",
		"https://gateway.example.com/example/mcp"
	)]
	#[case::explicit_port_and_encoded_path(
		"https://gateway.example.com:8443/.well-known/oauth-authorization-server/tenant%2Fname",
		"https://gateway.example.com:8443/tenant%2Fname"
	)]
	#[case::trailing_slash(
		"https://gateway.example.com/.well-known/oauth-authorization-server/",
		"https://gateway.example.com/"
	)]
	fn authorization_server_issuer_matches_metadata_request(
		#[case] metadata_uri: &'static str,
		#[case] expected: &str,
	) {
		let req = ::http::Request::builder()
			.uri(metadata_uri)
			.body(Body::empty())
			.expect("request should build");

		assert_eq!(
			issuer_from_authorization_server_metadata_request(&req)
				.expect("metadata request should have an issuer"),
			expected
		);
	}

	#[test]
	fn authorization_server_issuer_uses_forwarded_scheme() {
		let req = ::http::Request::builder()
			.uri("http://gateway.example.com/.well-known/oauth-authorization-server/example/mcp")
			.header("x-forwarded-proto", "https")
			.body(Body::empty())
			.expect("request should build");

		assert_eq!(
			issuer_from_authorization_server_metadata_request(&req)
				.expect("metadata request should have an issuer"),
			"https://gateway.example.com/example/mcp"
		);
	}

	#[test]
	fn authorization_server_issuer_ignores_unexpected_path() {
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/example/mcp")
			.body(Body::empty())
			.expect("request should build");

		assert!(issuer_from_authorization_server_metadata_request(&req).is_none());
	}

	#[rstest::rstest]
	#[case::without_trailing_slash(
		"https://gateway.example.com/mcp/.well-known/oauth-authorization-server"
	)]
	#[case::with_trailing_slash(
		"https://gateway.example.com/mcp/.well-known/oauth-authorization-server/"
	)]
	fn authorization_server_issuer_supports_legacy_suffix_form(#[case] original_url: &str) {
		let mut req = ::http::Request::builder()
			.uri("http://backend.internal/.well-known/oauth-authorization-server")
			.body(Body::empty())
			.expect("request should build");
		req.extensions_mut().insert(filters::OriginalUrl(
			original_url.parse().expect("original URL should parse"),
		));

		assert_eq!(
			issuer_from_authorization_server_metadata_request(&req)
				.expect("metadata request should have an issuer"),
			"https://gateway.example.com/mcp"
		);
	}

	#[test]
	fn authorization_server_metadata_replaces_or_inserts_issuer() {
		let mut auth = default_auth();
		auth.provider = Some(McpIDP::Entra {});
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/example/mcp")
			.body(Body::empty())
			.expect("request should build");

		for mut metadata in [
			serde_json::json!({"issuer": "https://idp.example.com"}),
			serde_json::json!({"issuer": 42}),
			serde_json::json!({}),
		] {
			rewrite_authorization_server_issuer(&req, &auth, &mut metadata)
				.expect("issuer should be authoritative");
			assert_eq!(
				metadata["issuer"],
				"https://gateway.example.com/example/mcp"
			);
		}
	}

	#[test]
	fn entra_metadata_endpoints_match_issuer_path() {
		// RFC 8414 §3.3 requires the issuer in AS metadata to match the issuer identifier
		// from authorization_servers. Strict MCP clients (e.g. GitHub Copilot CLI with
		// typescript-sdk >= 2026-07-28) validate this. The endpoint URLs advertised in
		// AS metadata must be consistent with the issuer to avoid client-side validation
		// failures and ensure the endpoints are reachable under the issuer's authority.
		let auth = entra_auth();
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/entra/mcp")
			.body(Body::empty())
			.expect("request should build");

		// Simulate Entra's OIDC discovery response
		let mut metadata = serde_json::json!({
			"issuer": "https://login.microsoftonline.com/tenant-id/v2.0",
			"authorization_endpoint": "https://login.microsoftonline.com/tenant-id/oauth2/v2.0/authorize",
			"token_endpoint": "https://login.microsoftonline.com/tenant-id/oauth2/v2.0/token",
		});

		// Apply the same transformations as authorization_server_metadata
		let issuer =
			issuer_from_authorization_server_metadata_request(&req).expect("issuer should be extracted");

		// Rewrite endpoints
		if let Some(ae) = metadata["authorization_endpoint"].as_str() {
			let _ = ae;
			metadata["authorization_endpoint"] = serde_json::Value::String(format!("{issuer}/authorize"));
		}
		if let Some(te) = metadata["token_endpoint"].as_str() {
			let _ = te;
			metadata["token_endpoint"] = serde_json::Value::String(format!("{issuer}/token"));
		}
		if let Some(obj) = metadata.as_object_mut() {
			obj.insert(
				"registration_endpoint".to_string(),
				serde_json::Value::String(format!("{issuer}/client-registration")),
			);
		}

		// Rewrite issuer
		rewrite_authorization_server_issuer(&req, &auth, &mut metadata)
			.expect("issuer should be rewritten");

		// Verify: issuer and endpoints should all be under the same base path
		let expected_base = "https://gateway.example.com/entra/mcp";
		assert_eq!(metadata["issuer"], expected_base);
		assert_eq!(
			metadata["authorization_endpoint"],
			"https://gateway.example.com/entra/mcp/authorize"
		);
		assert_eq!(
			metadata["token_endpoint"],
			"https://gateway.example.com/entra/mcp/token"
		);
		assert_eq!(
			metadata["registration_endpoint"],
			"https://gateway.example.com/entra/mcp/client-registration"
		);

		// Verify: endpoints should be under the issuer path (consistent with RFC 8414)
		assert!(
			metadata["authorization_endpoint"]
				.as_str()
				.unwrap()
				.starts_with(metadata["issuer"].as_str().unwrap())
		);
		assert!(
			metadata["token_endpoint"]
				.as_str()
				.unwrap()
				.starts_with(metadata["issuer"].as_str().unwrap())
		);
		assert!(
			metadata["registration_endpoint"]
				.as_str()
				.unwrap()
				.starts_with(metadata["issuer"].as_str().unwrap())
		);
	}

	#[test]
	fn authorization_server_metadata_preserves_issuer_without_provider() {
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/example/mcp")
			.body(Body::empty())
			.expect("request should build");
		let mut metadata = serde_json::json!({"issuer": "https://idp.example.com"});

		rewrite_authorization_server_issuer(&req, &default_auth(), &mut metadata)
			.expect("metadata should remain valid");
		assert_eq!(metadata["issuer"], "https://idp.example.com");
	}

	#[test]
	fn authorization_server_metadata_rejects_non_object() {
		let mut auth = default_auth();
		auth.provider = Some(McpIDP::Entra {});
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/example/mcp")
			.body(Body::empty())
			.expect("request should build");
		let mut metadata = serde_json::json!([]);

		assert!(rewrite_authorization_server_issuer(&req, &auth, &mut metadata).is_err());
	}

	// Endpoints each provider adapter points back at the gateway.
	fn gateway_endpoints(provider: &McpIDP) -> &'static [&'static str] {
		match provider {
			McpIDP::Entra {} => &[
				"authorization_endpoint",
				"token_endpoint",
				"registration_endpoint",
			],
			_ => &["registration_endpoint"],
		}
	}

	fn upstream_authorization_server_metadata() -> serde_json::Value {
		serde_json::json!({
			"issuer": "https://idp.example.com",
			"authorization_endpoint": "https://idp.example.com/authorize",
			"token_endpoint": "https://idp.example.com/token",
			"registration_endpoint": "https://idp.example.com/register",
		})
	}

	fn internal_metadata_request() -> ::http::request::Builder {
		::http::Request::builder()
			.uri("http://internal.example.com/.well-known/oauth-authorization-server/mcp")
			.header("host", "internal.example.com")
			.header("x-forwarded-proto", "https")
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn provider_metadata_uses_configured_authorization_server(
		#[values(
			McpIDP::Okta {},
			McpIDP::Descope {},
			McpIDP::Keycloak {},
			McpIDP::Authentik {},
			McpIDP::Entra {}
		)]
		provider: McpIDP,
	) {
		let mut auth = default_auth();
		auth.provider = Some(provider.clone());
		auth.resource_metadata.extra.insert(
			"authorizationServers".to_string(),
			serde_json::json!(["https://public.example.com/mcp"]),
		);
		let req = internal_metadata_request()
			.header("x-forwarded-host", "forwarded.example.com")
			.body(Body::empty())
			.unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(metadata["issuer"], "https://public.example.com/mcp");
		// Entra advertises endpoints under the issuer path so they stay consistent with
		// the issuer field (RFC 8414 §3.3); other providers use the well-known path.
		let expected_prefix = match &provider {
			McpIDP::Entra {} => "https://public.example.com/mcp/",
			_ => "https://public.example.com/.well-known/oauth-authorization-server/mcp/",
		};
		for endpoint in gateway_endpoints(&provider) {
			let value = metadata[endpoint].as_str().unwrap();
			assert!(value.starts_with(expected_prefix), "{endpoint} = {value}");
		}

		let mut resource_req = ::http::Request::builder()
			.uri("http://internal.example.com/.well-known/oauth-protected-resource/mcp")
			.body(Body::empty())
			.unwrap();
		let protected =
			response_body_to_json(protected_resource_metadata(&mut resource_req, &auth).await).await;
		assert_eq!(metadata["issuer"], protected["authorization_servers"][0]);
	}

	#[rstest::rstest]
	fn provider_metadata_falls_back_to_request_url(
		#[values(
			McpIDP::Okta {},
			McpIDP::Descope {},
			McpIDP::Keycloak {},
			McpIDP::Authentik {},
			McpIDP::Entra {}
		)]
		provider: McpIDP,
	) {
		let mut auth = default_auth();
		auth.provider = Some(provider.clone());
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(metadata["issuer"], "https://internal.example.com/mcp");
		// Entra advertises endpoints under the issuer path so they stay consistent with
		// the issuer field (RFC 8414 §3.3); other providers use the well-known path.
		let expected_prefix = match &provider {
			McpIDP::Entra {} => "https://internal.example.com/mcp/",
			_ => "https://internal.example.com/.well-known/oauth-authorization-server/mcp/",
		};
		for endpoint in gateway_endpoints(&provider) {
			let value = metadata[endpoint].as_str().unwrap();
			assert!(value.starts_with(expected_prefix), "{endpoint} = {value}");
		}
	}

	#[rstest::rstest]
	#[case::camel_case("authorizationServers", "https://public.example.com/mcp")]
	#[case::snake_case("authorization_servers", "https://public.example.com/mcp")]
	#[case::trailing_slash("authorizationServers", "https://public.example.com/mcp/")]
	fn configured_authorization_server_key_and_trailing_slash(
		#[case] key: &str,
		#[case] issuer: &str,
	) {
		let mut auth = default_auth();
		auth.provider = Some(McpIDP::Entra {});
		auth
			.resource_metadata
			.extra
			.insert(key.to_string(), serde_json::json!([issuer]));
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(metadata["issuer"], issuer);
		// Entra endpoints are constructed from the configured authorization server
		// (trailing slash trimmed) to match the advertised issuer.
		assert_eq!(
			metadata["registration_endpoint"],
			"https://public.example.com/mcp/client-registration"
		);
	}

	#[rstest::rstest]
	fn client_id_advertises_gateway_registration_endpoint(
		#[values(None, Some(McpIDP::Auth0 {}))] provider: Option<McpIDP>,
		#[values(true, false)] upstream_has_registration_endpoint: bool,
	) {
		let mut auth = default_auth();
		auth.provider = provider.clone();
		auth.client_id = Some("pre-registered".to_string());
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();
		if !upstream_has_registration_endpoint {
			metadata
				.as_object_mut()
				.unwrap()
				.remove("registration_endpoint");
		}

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(
			metadata["registration_endpoint"],
			"https://internal.example.com/.well-known/oauth-authorization-server/mcp/client-registration"
		);
		assert_eq!(
			metadata["authorization_endpoint"],
			match provider {
				Some(McpIDP::Auth0 {}) => "https://idp.example.com/authorize?audience=mcp",
				_ => "https://idp.example.com/authorize",
			}
		);
	}

	#[rstest::rstest]
	fn registration_endpoint_passes_through_without_client_id(
		#[values(None, Some(McpIDP::Auth0 {}))] provider: Option<McpIDP>,
	) {
		let mut auth = default_auth();
		auth.provider = provider;
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(
			metadata["registration_endpoint"],
			"https://idp.example.com/register"
		);
	}

	#[rstest::rstest]
	#[case::without_client_id(None, None, "https://issuer.example.com")]
	#[case::with_client_id(Some("pre-registered"), None, "http://internal.example.com/mcp")]
	#[case::configured_authorization_server_wins(
		Some("pre-registered"),
		Some("https://public.example.com/mcp"),
		"https://public.example.com/mcp"
	)]
	#[tokio::test]
	async fn protected_resource_authorization_server_without_provider(
		#[case] client_id: Option<&str>,
		#[case] configured: Option<&str>,
		#[case] expected: &str,
	) {
		let mut auth = default_auth();
		auth.client_id = client_id.map(str::to_owned);
		if let Some(configured) = configured {
			auth.resource_metadata.extra.insert(
				"authorizationServers".to_string(),
				serde_json::json!([configured]),
			);
		}
		let mut req = ::http::Request::builder()
			.uri("http://internal.example.com/.well-known/oauth-protected-resource/mcp")
			.body(Body::empty())
			.unwrap();

		let protected = response_body_to_json(protected_resource_metadata(&mut req, &auth).await).await;

		assert_eq!(protected["authorization_servers"][0], expected);
	}

	#[test]
	fn client_id_rewrites_issuer_without_provider() {
		let mut auth = default_auth();
		auth.client_id = Some("pre-registered".to_string());
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(metadata["issuer"], "https://internal.example.com/mcp");
		assert_eq!(metadata["token_endpoint"], "https://idp.example.com/token");
	}

	#[rstest::rstest]
	fn keycloak_requires_upstream_registration_endpoint_only_without_client_id(
		#[values(None, Some("pre-registered"))] client_id: Option<&str>,
	) {
		let mut auth = default_auth();
		auth.provider = Some(McpIDP::Keycloak {});
		auth.client_id = client_id.map(str::to_owned);
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();
		metadata
			.as_object_mut()
			.unwrap()
			.remove("registration_endpoint");

		let result = rewrite_authorization_server_metadata(&req, &auth, &mut metadata);

		if client_id.is_none() {
			assert!(result.is_err());
			return;
		}
		result.unwrap();
		assert_eq!(
			metadata["registration_endpoint"],
			"https://internal.example.com/.well-known/oauth-authorization-server/mcp/client-registration"
		);
	}

	#[tokio::test]
	async fn protected_resource_authorization_server_drops_trailing_slash() {
		let mut auth = default_auth();
		auth.provider = Some(McpIDP::Keycloak {});
		let mut req = ::http::Request::builder()
			.uri("http://internal.example.com/.well-known/oauth-protected-resource/mcp/")
			.body(Body::empty())
			.unwrap();

		let protected = response_body_to_json(protected_resource_metadata(&mut req, &auth).await).await;

		assert_eq!(protected["resource"], "http://internal.example.com/mcp/");
		assert_eq!(
			protected["authorization_servers"][0],
			"http://internal.example.com/mcp"
		);
	}

	#[test]
	fn registration_endpoint_ignores_metadata_request_query() {
		let mut auth = default_auth();
		auth.client_id = Some("pre-registered".to_string());
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/mcp?v=1")
			.body(Body::empty())
			.unwrap();
		let mut metadata = upstream_authorization_server_metadata();

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(
			metadata["registration_endpoint"],
			"https://gateway.example.com/.well-known/oauth-authorization-server/mcp/client-registration"
		);
	}

	#[rstest::rstest]
	fn signed_metadata_is_dropped_only_when_metadata_is_rewritten(
		#[values(None, Some("pre-registered"))] client_id: Option<&str>,
	) {
		let mut auth = default_auth();
		auth.client_id = client_id.map(str::to_owned);
		let req = internal_metadata_request().body(Body::empty()).unwrap();
		let mut metadata = upstream_authorization_server_metadata();
		metadata["signed_metadata"] = serde_json::json!("signed.by.idp");

		rewrite_authorization_server_metadata(&req, &auth, &mut metadata).unwrap();

		assert_eq!(
			metadata.get("signed_metadata").is_some(),
			client_id.is_none()
		);
	}

	#[test]
	fn well_known_endpoint_requires_root_and_slash_delimited_suffix() {
		assert!(is_well_known_endpoint(
			"/.well-known/oauth-protected-resource"
		));
		assert!(is_well_known_endpoint(
			"/.well-known/oauth-protected-resource/mcp"
		));
		assert!(is_well_known_endpoint(
			"/.well-known/oauth-authorization-server/tenant"
		));
		assert!(!is_well_known_endpoint(
			"/mcp/.well-known/oauth-protected-resource"
		));
		assert!(!is_well_known_endpoint(
			"/.well-known/oauth-protected-resource-evil"
		));
	}

	#[test]
	fn oauth_flow_endpoint_detection() {
		let entra = entra_auth();
		let non_entra = default_auth();

		// Client registration should be exempted for all providers
		assert!(is_oauth_flow_endpoint("/mcp/client-registration", &entra));
		assert!(is_oauth_flow_endpoint(
			"/mcp/client-registration",
			&non_entra
		));
		assert!(is_oauth_flow_endpoint("/client-registration", &entra));

		// Entra endpoints under issuer path should be detected
		assert!(is_oauth_flow_endpoint("/entra/mcp/authorize", &entra));
		assert!(is_oauth_flow_endpoint("/entra/mcp/token", &entra));
		assert!(is_oauth_flow_endpoint("/authorize", &entra));
		assert!(is_oauth_flow_endpoint("/token", &entra));

		// Non-Entra providers should not match /authorize or /token
		assert!(!is_oauth_flow_endpoint("/mcp/authorize", &non_entra));
		assert!(!is_oauth_flow_endpoint("/mcp/token", &non_entra));

		// Well-known paths should not match (handled separately by is_well_known_endpoint)
		assert!(!is_oauth_flow_endpoint(
			"/.well-known/oauth-authorization-server/mcp/authorize",
			&entra
		));
		assert!(!is_oauth_flow_endpoint(
			"/.well-known/oauth-authorization-server/mcp/client-registration",
			&entra
		));

		// Other paths should not match
		assert!(!is_oauth_flow_endpoint("/mcp/sse", &entra));
		assert!(!is_oauth_flow_endpoint("/mcp/messages", &entra));
	}

	#[test]
	fn www_authenticate_resource_metadata_preserves_authority_for_root_path() {
		let req = auth_request("https://example.com/", default_auth());

		assert_eq!(
			www_authenticate_resource_metadata(&req),
			"Bearer resource_metadata=\"https://example.com/.well-known/oauth-protected-resource/\""
		);
	}

	#[test]
	fn www_authenticate_resource_metadata_preserves_authority_when_path_matches_host_prefix() {
		let req = auth_request("https://example.com/example.com", default_auth());

		assert_eq!(
			www_authenticate_resource_metadata(&req),
			"Bearer resource_metadata=\"https://example.com/.well-known/oauth-protected-resource/example.com\""
		);
	}

	#[test]
	fn www_authenticate_resource_metadata_preserves_authority_for_non_matching_path() {
		let req = auth_request("https://example.com/sse", default_auth());

		assert_eq!(
			www_authenticate_resource_metadata(&req),
			"Bearer resource_metadata=\"https://example.com/.well-known/oauth-protected-resource/sse\""
		);
	}

	#[test]
	fn auth_required_response_accepts_configured_resource_with_path() {
		let req = auth_request(
			"http://backend.internal/mcp",
			McpAuthentication {
				issuer: "https://idp.example.com".to_string(),
				audiences: Vec::new(),
				provider: None,
				resource_metadata: crate::types::agent::ResourceMetadata {
					extra: std::collections::BTreeMap::from([(
						"resource".to_string(),
						serde_json::Value::String(
							"https://gateway.example.com/base/path?debug=true".to_string(),
						),
					)]),
				},
				jwt_validator: Arc::new(crate::http::jwt::Jwt::from_providers(
					Vec::new(),
					crate::http::jwt::Mode::Strict,
					crate::http::auth::AuthorizationLocation::default(),
					false,
				)),
				mode: crate::types::agent::McpAuthenticationMode::Strict,
				client_id: None,
				client_secret: None,
			},
		);

		assert_eq!(
			www_authenticate_resource_metadata(&req),
			"Bearer resource_metadata=\"https://gateway.example.com/.well-known/oauth-protected-resource/mcp\""
		);
	}

	#[test]
	fn credential_removal_failure_is_not_an_mcp_challenge() {
		let auth = default_auth();
		let req = auth_request("https://example.com/mcp", auth.clone());
		let response = create_auth_required_response(
			ProxyError::JwtAuthenticationFailure(crate::http::jwt::TokenError::CredentialRemoval(
				"failed to update URI".into(),
			)),
			&req,
			&auth,
		)
		.into_response_with_grpc(false);
		assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
		assert!(
			!response
				.headers()
				.contains_key(::http::header::WWW_AUTHENTICATE)
		);
	}

	#[tokio::test]
	async fn invalid_token_response_preserves_metadata_and_challenge() {
		let auth = default_auth();
		let req = auth_request("https://example.com/mcp", auth.clone());
		for error in [
			crate::http::jwt::TokenError::Invalid(
				jsonwebtoken::errors::ErrorKind::ExpiredSignature.into(),
			),
			crate::http::jwt::TokenError::MissingKeyId,
		] {
			let response =
				create_auth_required_response(ProxyError::JwtAuthenticationFailure(error), &req, &auth)
					.into_response_with_grpc(false);
			assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
			let challenge = response.headers()[::http::header::WWW_AUTHENTICATE]
				.to_str()
				.unwrap();
			assert!(challenge.contains(
				"resource_metadata=\"https://example.com/.well-known/oauth-protected-resource/mcp\""
			));
			assert!(challenge.contains("error=\"invalid_token\""));
			assert!(challenge.contains("error_description="));
			let body = response_body_to_json(response).await;
			assert_eq!(body["error"], "invalid_token");
		}
		let response = create_auth_required_response(
			ProxyError::JwtAuthenticationFailure(crate::http::jwt::TokenError::Missing),
			&req,
			&auth,
		)
		.into_response_with_grpc(false);
		assert!(
			!response.headers()[::http::header::WWW_AUTHENTICATE]
				.to_str()
				.unwrap()
				.contains("error=")
		);
		assert_eq!(
			response_body_to_json(response).await["error_description"],
			"JWT token required"
		);
	}

	#[test]
	fn http_jwt_failure_has_bearer_challenge() {
		let response = ProxyError::JwtAuthenticationFailure(crate::http::jwt::TokenError::Invalid(
			jsonwebtoken::errors::ErrorKind::ExpiredSignature.into(),
		))
		.into_response_with_grpc(false);
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
		let challenge = response.headers()[::http::header::WWW_AUTHENTICATE]
			.to_str()
			.unwrap();
		assert!(challenge.contains("error=\"invalid_token\""));
		assert!(!challenge.contains("resource_metadata="));
	}

	fn auth_request(uri: &'static str, auth: McpAuthentication) -> Request {
		let mut req = ::http::Request::builder()
			.uri(uri)
			.body(Body::empty())
			.expect("request should build");
		req.extensions_mut().insert(auth);
		req
	}

	fn default_auth() -> McpAuthentication {
		McpAuthentication {
			issuer: "https://issuer.example.com".to_string(),
			audiences: vec!["mcp".to_string()],
			provider: None,
			resource_metadata: crate::types::agent::ResourceMetadata {
				extra: Default::default(),
			},
			jwt_validator: Arc::new(crate::http::jwt::Jwt::from_providers(
				vec![],
				crate::http::jwt::Mode::Strict,
				crate::http::auth::AuthorizationLocation::bearer_header(),
				false,
			)),
			mode: crate::types::agent::McpAuthenticationMode::Strict,
			client_id: None,
			client_secret: None,
		}
	}

	fn www_authenticate_resource_metadata(req: &Request) -> String {
		let resp = create_auth_required_response(
			ProxyError::ProcessingString("test auth failure".to_string()),
			req,
			req
				.extensions()
				.get::<McpAuthentication>()
				.expect("auth should be set"),
		)
		.into_response_with_grpc(false);
		resp.headers()[WWW_AUTHENTICATE]
			.to_str()
			.unwrap()
			.to_string()
	}

	async fn response_body_to_json(resp: Response) -> serde_json::Value {
		let bytes = crate::http::read_resp_body(resp)
			.await
			.expect("response body should read");
		serde_json::from_slice(&bytes).expect("response body should be JSON")
	}

	fn dcr_request(body: &'static str) -> Request {
		::http::Request::builder()
			.method(Method::POST)
			.uri("https://gateway.example.com/client-registration")
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(Body::from(body))
			.expect("request should build")
	}

	#[tokio::test]
	async fn mock_dcr_echoes_redirect_uris_and_overrides_client_id() {
		let body = r#"{"redirect_uris":["http://localhost:33418/callback"],"grant_types":["authorization_code"],"client_name":"Claude Code"}"#;
		let mut req = dcr_request(body);

		let resp = build_mock_dcr_response(&mut req, "0oa1wcsu7sbWwq3Ht358")
			.await
			.expect("mock should build");

		assert_eq!(resp.status(), ::http::StatusCode::CREATED);
		let json = response_body_to_json(resp).await;
		assert_eq!(json["client_id"], "0oa1wcsu7sbWwq3Ht358");
		assert_eq!(
			json["redirect_uris"],
			serde_json::json!(["http://localhost:33418/callback"])
		);
		assert_eq!(
			json["grant_types"],
			serde_json::json!(["authorization_code"])
		);
		assert_eq!(json["response_types"], serde_json::json!(["code"]));
		assert_eq!(json["token_endpoint_auth_method"], "none");
		assert_eq!(json["client_id_issued_at"], MOCK_DCR_CLIENT_ID_ISSUED_AT);
		assert!(json.get("client_name").is_none());
	}

	#[tokio::test]
	async fn mock_dcr_overrides_client_id_if_client_submitted_one() {
		// If a client submitted its own client_id (unusual but possible),
		// we override it with the operator-configured value rather than
		// honoring what the client sent.
		let body = r#"{"redirect_uris":["http://localhost:1234/cb"],"client_id":"client-supplied-id"}"#;
		let mut req = dcr_request(body);

		let resp = build_mock_dcr_response(&mut req, "operator-id")
			.await
			.expect("mock should build");

		let json = response_body_to_json(resp).await;
		assert_eq!(json["client_id"], "operator-id");
		assert_eq!(
			json["redirect_uris"],
			serde_json::json!(["http://localhost:1234/cb"])
		);
	}

	#[tokio::test]
	async fn mock_dcr_handles_empty_body() {
		let mut req = ::http::Request::builder()
			.method(Method::POST)
			.uri("https://gateway.example.com/client-registration")
			.body(Body::empty())
			.expect("request should build");

		let resp = build_mock_dcr_response(&mut req, "operator-id")
			.await
			.expect("mock should build for empty body");

		let json = response_body_to_json(resp).await;
		assert_eq!(json["client_id"], "operator-id");
		assert_eq!(json["client_id_issued_at"], MOCK_DCR_CLIENT_ID_ISSUED_AT);
		assert_eq!(json["redirect_uris"], serde_json::json!([]));
	}

	#[tokio::test]
	async fn mock_dcr_handles_malformed_json() {
		let mut req = dcr_request("this is not json {{{");

		let resp = build_mock_dcr_response(&mut req, "operator-id")
			.await
			.expect("mock should build for invalid JSON");

		let json = response_body_to_json(resp).await;
		assert_eq!(json["client_id"], "operator-id");
		assert_eq!(json["redirect_uris"], serde_json::json!([]));
	}

	#[tokio::test]
	async fn mock_dcr_handles_non_object_body() {
		let mut req = dcr_request(r#"["not", "an", "object"]"#);

		let resp = build_mock_dcr_response(&mut req, "operator-id")
			.await
			.expect("mock should build for non-object body");

		let json = response_body_to_json(resp).await;
		assert_eq!(json["client_id"], "operator-id");
		assert!(json.is_object());
		assert_eq!(json["redirect_uris"], serde_json::json!([]));
	}

	fn entra_auth() -> McpAuthentication {
		McpAuthentication {
			issuer: "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/v2.0"
				.to_string(),
			audiences: vec!["api://client-id-guid".to_string()],
			provider: Some(McpIDP::Entra {}),
			resource_metadata: crate::types::agent::ResourceMetadata {
				extra: Default::default(),
			},
			jwt_validator: Arc::new(crate::http::jwt::Jwt::from_providers(
				vec![],
				crate::http::jwt::Mode::Strict,
				crate::http::auth::AuthorizationLocation::bearer_header(),
				false,
			)),
			mode: crate::types::agent::McpAuthenticationMode::Strict,
			client_id: Some("client-id-guid".to_string()),
			client_secret: None,
		}
	}

	#[test]
	fn entra_authorize_strips_resource_param() {
		// Entra rejects RFC 8707 `resource` with AADSTS9010010; everything else must be preserved.
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/mcp/authorize?client_id=abc&resource=https%3A%2F%2Fgateway.example.com%2Fmcp&state=xyz&code_challenge=ccc&code_challenge_method=S256")
			.body(Body::empty())
			.expect("request should build");

		let resp = entra_authorize(&req, &entra_auth()).expect("authorize should redirect");

		assert_eq!(resp.status(), StatusCode::FOUND);
		let location = resp
			.headers()
			.get(::http::header::LOCATION)
			.expect("location header")
			.to_str()
			.expect("location should be a string");
		assert!(
			location.starts_with(
				"https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/oauth2/v2.0/authorize?"
			),
			"unexpected location: {location}"
		);
		assert!(
			!location.contains("resource="),
			"unexpected location: {location}"
		);
		assert!(
			location.contains("client_id=abc"),
			"unexpected location: {location}"
		);
		assert!(
			location.contains("state=xyz"),
			"unexpected location: {location}"
		);
		assert!(
			location.contains("code_challenge_method=S256"),
			"unexpected location: {location}"
		);
	}

	#[test]
	fn entra_authorize_without_query_redirects_to_bare_endpoint() {
		let req = ::http::Request::builder()
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/mcp/authorize")
			.body(Body::empty())
			.expect("request should build");

		let resp = entra_authorize(&req, &entra_auth()).expect("authorize should redirect");

		assert_eq!(resp.status(), StatusCode::FOUND);
		assert_eq!(
			resp
				.headers()
				.get(::http::header::LOCATION)
				.expect("location header"),
			"https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/oauth2/v2.0/authorize"
		);
	}

	#[tokio::test]
	async fn entra_token_rejects_non_post_methods() {
		let client = crate::test_helpers::policy_client();
		let mut req = ::http::Request::builder()
			.method(Method::GET)
			.uri("https://gateway.example.com/.well-known/oauth-authorization-server/mcp/token")
			.body(Body::empty())
			.expect("request should build");

		let resp = entra_token(&mut req, &entra_auth(), client)
			.await
			.expect("non-POST should get a response");

		assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
		assert_eq!(
			resp.headers().get(::http::header::ALLOW).expect("allow"),
			"POST"
		);
	}

	#[test]
	fn parse_entra_token_form_removes_resource_and_detects_client_secret() {
		let parsed = parse_entra_token_form(
			b"grant_type=authorization_code&client_id=abc-123&code=abc&resource=https%3A%2F%2Fgw%2Fmcp&code_verifier=v",
		);
		assert!(!parsed.has_client_secret);
		assert_eq!(parsed.grant_type.as_deref(), Some("authorization_code"));
		assert_eq!(parsed.client_id.as_deref(), Some("abc-123"));
		assert!(!parsed.form.contains("resource"));
		assert!(parsed.form.contains("grant_type=authorization_code"));
		assert!(parsed.form.contains("code=abc"));
		assert!(parsed.form.contains("code_verifier=v"));

		let parsed = parse_entra_token_form(b"grant_type=refresh_token&client_secret=s3cret");
		assert!(parsed.has_client_secret);
		assert_eq!(parsed.grant_type.as_deref(), Some("refresh_token"));
		assert!(parsed.form.contains("client_secret=s3cret"));
	}

	#[test]
	fn entra_client_secret_only_attaches_to_user_delegated_grants() {
		assert!(entra_grant_may_use_client_secret(Some(
			"authorization_code"
		)));
		assert!(entra_grant_may_use_client_secret(Some("refresh_token")));
		// A hostile page could POST these pre-auth; the gateway must never attach its secret.
		assert!(!entra_grant_may_use_client_secret(Some(
			"client_credentials"
		)));
		assert!(!entra_grant_may_use_client_secret(Some(
			"urn:ietf:params:oauth:grant-type:jwt-bearer"
		)));
		assert!(!entra_grant_may_use_client_secret(None));
	}
}
