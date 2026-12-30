use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use rmcp::transport::common::http_header::HEADER_SESSION_ID;

use crate::client::{PinnedServiceEndpoint, ResolvedDestination};
use crate::proxy::ProxyError;
use crate::proxy::activation::{ContinuedSession, ResumedSession};
use crate::proxy::httpproxy::PolicyClient;
use crate::store::BackendPolicies;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::SimpleBackend;

/// HTTP client for MCP upstream backends with optional stateful session affinity.
/// Used by all HTTP-based MCP upstream transports (SSE, StreamableHTTP, OpenAPI).
///
/// When the backend is stateful or has an activation policy, this client records the Service
/// endpoint that served the first response or issued the upstream session. Stateful backends pin
/// all subsequent requests to it. Other backends pin only requests that belong to an upstream
/// session, even if the activation policy is later removed. Addresses resolved from DNS are never
/// pinned.
#[derive(Debug, Clone)]
pub(crate) struct McpHttpClient {
	client: PolicyClient,
	backend: Arc<SimpleBackend>,
	base_policies: BackendPolicies,
	pinned_dest: Arc<Mutex<Option<ResolvedDestination>>>,
	stateful: bool,
	target_name: String,
}

impl McpHttpClient {
	pub fn new(
		client: PolicyClient,
		backend: SimpleBackend,
		policies: BackendPolicies,
		stateful: bool,
		target_name: String,
	) -> Self {
		Self {
			client,
			backend: Arc::new(backend),
			base_policies: policies,
			pinned_dest: Arc::new(Mutex::new(None)),
			stateful,
			target_name,
		}
	}

	pub fn captures_pin(&self) -> bool {
		self.stateful || self.base_policies.activation.is_some()
	}

	pub async fn call(
		&self,
		req: crate::http::Request,
	) -> Result<http::Response<crate::http::Body>, ProxyError> {
		let resp = self.call_deferred_pin(req).await?;
		if self.captures_pin()
			&& (resp.headers().contains_key(HEADER_SESSION_ID)
				|| self.pinned_dest.lock().unwrap().is_none())
			&& let Some(endpoint) = resp.extensions().get::<PinnedServiceEndpoint>()
		{
			self.pin_backend(ResolvedDestination(endpoint.0));
		}
		Ok(resp)
	}

	pub async fn call_deferred_pin(
		&self,
		mut req: crate::http::Request,
	) -> Result<http::Response<crate::http::Body>, ProxyError> {
		req
			.extensions_mut()
			.insert(crate::telemetry::upstream::UpstreamTarget(
				self.target_name.clone(),
			));
		let client = self.client.with_parent(&req);
		let mut policies = self.base_policies.clone();
		let activated = policies.activation.is_some();
		let continued = req.extensions().get::<ContinuedSession>().is_some();
		let resumed = req.extensions().get::<ResumedSession>().is_some();
		let pinned = policies
			.override_dest
			.is_none()
			.then(|| self.pinned_backend())
			.flatten();
		let had_session = resumed || pinned.is_some();
		if let Some(pinned) = pinned.filter(|_| self.stateful || resumed) {
			tracing::trace!(
				target = %self.target_name,
				backend = %self.backend,
				endpoint = %pinned,
				"using pinned backend endpoint"
			);
			policies.override_dest = Some(pinned);
			req.extensions_mut().insert(ResumedSession);
		}
		if activated && continued {
			req.extensions_mut().insert(ResumedSession);
		}

		Box::pin(
			client
				.with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp)
				.with_dtrace_scope(format!("mcp {}", self.target_name))
				// The Upstream layer owns the semantic MCP span so it can include the MCP method,
				// target, and tool name. Tracing this HTTP transport would create a duplicate span.
				.call_with_explicit_policies_untraced(req, &self.backend, policies),
		)
		.await
		.map_err(|e| match e {
			// The pinned endpoint is no longer a member of the service, so the upstream session is gone
			// too. Return UnknownSession so the client starts a new session.
			ProxyError::NoHealthyEndpoints if had_session && (self.stateful || continued) => {
				tracing::debug!(
					target = %self.target_name,
					backend = %self.backend,
					endpoint = ?pinned,
					"no endpoint of the service can continue the upstream session"
				);
				ProxyError::MCP(crate::mcp::Error::UnknownSession)
			},
			ProxyError::NoHealthyEndpoints if activated => {
				ProxyError::MCP(crate::mcp::Error::Unavailable(None, e.to_string()))
			},
			e => e,
		})
	}

	/// Shares `prev`'s pinned endpoint.
	pub fn adopt(&mut self, prev: &McpHttpClient) {
		self.pinned_dest = prev.pinned_dest.clone();
	}

	pub fn pin_backend(&self, resolved: ResolvedDestination) {
		tracing::debug!(
			target = %self.target_name,
			backend = %self.backend,
			endpoint = %resolved.0,
			"pinned MCP upstream client to backend endpoint"
		);
		*self.pinned_dest.lock().unwrap() = Some(resolved);
	}

	pub fn pinned_backend(&self) -> Option<SocketAddr> {
		Some((*self.pinned_dest.lock().unwrap())?.0)
	}

	pub fn target_name(&self) -> &str {
		&self.target_name
	}

	pub fn backend(&self) -> &SimpleBackend {
		&self.backend
	}
}
