//! Anthropic Workload Identity Federation.
//!
//! The gateway exchanges an OIDC identity token (a JWT issued to the gateway's own
//! workload, for example a Kubernetes projected service-account token) for a
//! short-lived Anthropic access token, following the RFC 7523 `jwt-bearer` grant
//! that the Anthropic SDKs use:
//! <https://platform.claude.com/docs/en/manage-claude/workload-identity-federation>.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use ::http::{HeaderValue, StatusCode};
use anyhow::anyhow;
use once_cell::sync::Lazy;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::{AppliedBackendAuthLocation, BackendAuthError};
use crate::http::expiring_cache::ExpiringCache;
use crate::http::filters::BackendRequestTimeout;
use crate::http::oauth::{GRANT_TYPE_JWT_BEARER, format_token_endpoint_error_body};
use crate::http::{Body, Request};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::resource_manager::FileAccess;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::*;

/// Token endpoint used when `tokenEndpoint` is not set.
pub const DEFAULT_TOKEN_ENDPOINT: &str = "https://api.anthropic.com/v1/oauth/token";

const TOKEN_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);
const TOKEN_RESPONSE_LIMIT: usize = 64 * 1024;
const ERROR_BODY_LOG_LIMIT: usize = 256;
const TOKEN_CACHE_CAPACITY: usize = 1024;

/// A token is never used within this long of its expiry. Matches the Anthropic
/// SDKs' mandatory refresh point.
const MANDATORY_REFRESH_BEFORE_EXPIRY: Duration = Duration::from_secs(30);
/// A refresh is first attempted this long before the mandatory refresh point,
/// that is 120s before expiry. Until the mandatory point, a failed refresh keeps
/// serving the cached token. Matches the Anthropic SDKs' advisory refresh point.
const ADVISORY_REFRESH_WINDOW: Duration = Duration::from_secs(90);

/// Exchanged tokens, shared by every configuration in the process.
///
/// The cache lives outside the configuration on purpose: Anthropic rejects an
/// identity token that carries a `jti` claim once it has been exchanged
/// (`jti_reused`). If the cache were rebuilt on every configuration reload, the
/// next request would exchange the identity token file again, and fail until the
/// file is rotated.
static TOKEN_CACHE: Lazy<ExpiringCache<TokenCacheKey, SecretString>> =
	Lazy::new(|| ExpiringCache::with_refresh_window(TOKEN_CACHE_CAPACITY, refresh_window));

fn refresh_window(ttl: Duration) -> Duration {
	// Short-lived tokens refresh halfway through, rather than on every request.
	ADVISORY_REFRESH_WINDOW.min(ttl / 2)
}

/// Authenticate to the Claude API with Anthropic Workload Identity Federation.
///
/// The gateway reads an OIDC identity token (JWT) issued to its own workload,
/// exchanges it for a short-lived Anthropic access token bound to an Anthropic
/// service account, and sends that token as `Authorization: Bearer`. The access
/// token is shared by all requests that use the same settings and is refreshed
/// before it expires.
#[apply(schema!)]
pub struct AnthropicWorkloadIdentityAuth {
	/// Path to a file holding the workload's OIDC identity token, for example a
	/// Kubernetes projected service-account token. The file is read again on every
	/// exchange, so a rotated token is picked up. Anthropic rejects an identity
	/// token with a `jti` claim that has already been exchanged, so the file must
	/// be rotated more often than the access token lifetime.
	pub identity_token_file: PathBuf,
	/// ID of the federation rule (`fdrl_...`) that the identity token is matched against.
	pub federation_rule_id: String,
	/// ID of the Anthropic organization (a UUID).
	pub organization_id: String,
	/// ID of the service account (`svac_...`) the access token acts as.
	pub service_account_id: String,
	/// ID of the workspace (`wrkspc_...`) the access token is scoped to. Required
	/// when the federation rule applies to more than one workspace.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub workspace_id: Option<String>,
	/// URL of the token endpoint. Defaults to `https://api.anthropic.com/v1/oauth/token`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[serde_as(as = "Option<serde_with::DisplayFromStr>")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub token_endpoint: Option<::http::Uri>,
	/// Whether `identity_token_file` must be allowed by `config.fileAccess`. Set for
	/// configuration received over xDS.
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub(crate) restrict_file_access: bool,
}

impl AnthropicWorkloadIdentityAuth {
	/// Checks the settings that can be checked without reading the identity token file.
	pub fn validate(&self) -> anyhow::Result<()> {
		if self.identity_token_file.as_os_str().is_empty() {
			anyhow::bail!("identityTokenFile must be set");
		}
		for (name, value) in [
			("federationRuleId", &self.federation_rule_id),
			("organizationId", &self.organization_id),
			("serviceAccountId", &self.service_account_id),
		] {
			if value.trim().is_empty() {
				anyhow::bail!("{name} must be set");
			}
		}
		if self
			.workspace_id
			.as_ref()
			.is_some_and(|w| w.trim().is_empty())
		{
			anyhow::bail!("workspaceId must not be empty when set");
		}
		if let Some(endpoint) = &self.token_endpoint {
			match endpoint.scheme_str() {
				Some("https" | "http") => {},
				_ => anyhow::bail!("tokenEndpoint must be an http or https URL"),
			}
			if endpoint.host().is_none() {
				anyhow::bail!("tokenEndpoint must include a host");
			}
		}
		Ok(())
	}

	fn token_endpoint(&self) -> ::http::Uri {
		self
			.token_endpoint
			.clone()
			.unwrap_or_else(|| ::http::Uri::from_static(DEFAULT_TOKEN_ENDPOINT))
	}

	fn cache_key(&self) -> TokenCacheKey {
		TokenCacheKey {
			token_endpoint: self.token_endpoint().to_string(),
			identity_token_file: self.identity_token_file.clone(),
			federation_rule_id: self.federation_rule_id.clone(),
			organization_id: self.organization_id.clone(),
			service_account_id: self.service_account_id.clone(),
			workspace_id: self.workspace_id.clone(),
		}
	}
}

/// Everything that decides which access token is issued. Contains no secrets.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct TokenCacheKey {
	token_endpoint: String,
	identity_token_file: PathBuf,
	federation_rule_id: String,
	organization_id: String,
	service_account_id: String,
	workspace_id: Option<String>,
}

#[derive(Serialize)]
struct TokenRequest<'a> {
	grant_type: &'static str,
	assertion: &'a str,
	federation_rule_id: &'a str,
	organization_id: &'a str,
	service_account_id: &'a str,
	#[serde(skip_serializing_if = "Option::is_none")]
	workspace_id: Option<&'a str>,
}

#[derive(Deserialize)]
struct TokenResponse {
	access_token: SecretString,
	#[serde(default)]
	token_type: Option<String>,
	#[serde(default)]
	expires_in: Option<u64>,
}

/// Inserts an Anthropic access token as `Authorization: Bearer`, exchanging the
/// identity token file for a new one when there is no usable cached token.
pub(super) async fn apply(
	inputs: &Arc<crate::ProxyInputs>,
	auth: &AnthropicWorkloadIdentityAuth,
	req: &mut Request,
) -> Result<(), ProxyError> {
	let client = PolicyClient::new(inputs.clone())
		.with_parent(req)
		.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Oidc);
	let file_access = auth.restrict_file_access.then_some(&inputs.cfg.file_access);
	let token = get_token(&TOKEN_CACHE, &client, auth, file_access).await?;
	insert_token(req, &token)?;
	Ok(())
}

fn insert_token(req: &mut Request, token: &SecretString) -> Result<(), BackendAuthError> {
	let mut value =
		HeaderValue::from_str(&format!("Bearer {}", token.expose_secret())).map_err(|_| {
			BackendAuthError::credential_provider(anyhow!("access token is not a valid header value"))
		})?;
	value.set_sensitive(true);
	req.headers_mut().insert(AUTHORIZATION, value);
	// The token is already in its final location; providers (e.g. Anthropic) must not
	// move it to `x-api-key`.
	req
		.extensions_mut()
		.insert(AppliedBackendAuthLocation { explicit: true });
	Ok(())
}

async fn get_token(
	cache: &ExpiringCache<TokenCacheKey, SecretString>,
	client: &PolicyClient,
	auth: &AnthropicWorkloadIdentityAuth,
	file_access: Option<&FileAccess>,
) -> Result<SecretString, BackendAuthError> {
	cache
		.get_or_fetch(auth.cache_key(), || async {
			let (token, expires_in) = exchange(client, auth, file_access).await?;
			// A token that expires within the mandatory refresh margin is used for this
			// request only.
			let ttl = expires_in.checked_sub(MANDATORY_REFRESH_BEFORE_EXPIRY);
			Ok::<_, BackendAuthError>((token, ttl.filter(|ttl| !ttl.is_zero())))
		})
		.await
}

async fn exchange(
	client: &PolicyClient,
	auth: &AnthropicWorkloadIdentityAuth,
	file_access: Option<&FileAccess>,
) -> Result<(SecretString, Duration), BackendAuthError> {
	let identity_token = read_identity_token(&auth.identity_token_file, file_access).await?;
	let body = serde_json::to_vec(&TokenRequest {
		grant_type: GRANT_TYPE_JWT_BEARER,
		assertion: identity_token.expose_secret(),
		federation_rule_id: &auth.federation_rule_id,
		organization_id: &auth.organization_id,
		service_account_id: &auth.service_account_id,
		workspace_id: auth.workspace_id.as_deref(),
	})
	.map_err(BackendAuthError::local)?;
	let mut req = ::http::Request::builder()
		.method(::http::Method::POST)
		.uri(auth.token_endpoint())
		.header(CONTENT_TYPE, "application/json")
		.header(ACCEPT, "application/json")
		.body(Body::from(body))
		.map_err(BackendAuthError::local)?;
	req
		.extensions_mut()
		.insert(BackendRequestTimeout(TOKEN_ENDPOINT_TIMEOUT));

	let resp = client.simple_call(req).await.map_err(|error| {
		BackendAuthError::credential_provider(
			anyhow::Error::new(error).context("anthropic workload identity token request failed"),
		)
	})?;
	let status = resp.status();
	if !status.is_success() {
		let body = crate::http::read_body_with_limit(resp.into_body(), TOKEN_RESPONSE_LIMIT)
			.await
			.unwrap_or_default();
		return Err(token_endpoint_error(status, &body));
	}
	let resp: TokenResponse =
		crate::json::from_body_with_limit(resp.into_body(), TOKEN_RESPONSE_LIMIT)
			.await
			.map_err(|e| {
				BackendAuthError::credential_provider(anyhow!(
					"anthropic workload identity token response decode failed: {e}"
				))
			})?;
	if let Some(token_type) = resp.token_type.as_deref()
		&& !token_type.eq_ignore_ascii_case("Bearer")
	{
		return Err(BackendAuthError::credential_provider(anyhow!(
			"anthropic workload identity token endpoint returned unsupported token_type: {token_type}"
		)));
	}
	if resp.access_token.expose_secret().is_empty() {
		return Err(BackendAuthError::credential_provider(anyhow!(
			"anthropic workload identity token endpoint returned an empty access_token"
		)));
	}
	let Some(expires_in) = resp.expires_in else {
		return Err(BackendAuthError::credential_provider(anyhow!(
			"anthropic workload identity token response is missing expires_in"
		)));
	};
	trace!(
		expires_in,
		"exchanged identity token for anthropic access token"
	);
	Ok((resp.access_token, Duration::from_secs(expires_in)))
}

async fn read_identity_token(
	path: &Path,
	file_access: Option<&FileAccess>,
) -> Result<SecretString, BackendAuthError> {
	if let Some(file_access) = file_access {
		file_access.check(path).map_err(|e| {
			BackendAuthError::local(e.context("anthropic workload identity token file is not readable"))
		})?;
	}
	let contents = fs_err::tokio::read_to_string(path).await.map_err(|e| {
		BackendAuthError::local(
			anyhow::Error::new(e).context("failed to read anthropic workload identity token file"),
		)
	})?;
	let token = contents.trim();
	if token.is_empty() {
		return Err(BackendAuthError::local(anyhow!(
			"anthropic workload identity token file {} is empty",
			path.display()
		)));
	}
	Ok(SecretString::from(token.to_string()))
}

fn token_endpoint_error(status: StatusCode, body: &[u8]) -> BackendAuthError {
	let body = format_token_endpoint_error_body(body, ERROR_BODY_LOG_LIMIT);
	let error =
		anyhow!("anthropic workload identity token endpoint returned status {status}: {body}");
	// The identity token and federation settings belong to the gateway, so a rejected
	// exchange is a gateway problem, not something the client can fix.
	if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
		warn!(%status, %body, "anthropic workload identity token exchange rejected");
		BackendAuthError::local(error)
	} else {
		warn!(%status, %body, "anthropic workload identity token exchange failed");
		BackendAuthError::credential_provider(error)
	}
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
