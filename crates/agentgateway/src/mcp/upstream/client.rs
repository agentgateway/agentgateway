use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use crate::client::{PinnedServiceEndpoint, ResolvedDestination};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::store::BackendPolicies;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::SimpleBackend;

/// HTTP client for MCP upstream backends with endpoint pinning across requests on the same
/// client instance.
/// Used by all HTTP-based MCP upstream transports (SSE, StreamableHTTP, OpenAPI).
///
/// Captures the resolved Service endpoint from the first response and pins subsequent calls on
/// this client instance to that same endpoint. In stateful mode the client is carried across
/// requests in the session; in stateless mode a fresh client is built per downstream request, so
/// pinning keeps the synthetic `initialize -> notifications/initialized -> request -> DELETE`
/// sequence on the same replica without persisting client-facing session state.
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

	pub async fn call(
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
		let pinned = policies
			.override_dest
			.is_none()
			.then(|| self.pinned_backend())
			.flatten();
		if let Some(pinned) = pinned {
			tracing::trace!(
				target = %self.target_name,
				backend = %self.backend,
				endpoint = %pinned,
				"using pinned backend endpoint"
			);
			policies.override_dest = Some(pinned);
		}

		let resp = Box::pin(
			client
				.with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp)
				.with_dtrace_scope(format!("mcp {}", self.target_name))
				// The Upstream layer owns the semantic MCP span so it can include the MCP method,
				// target, and tool name. Tracing this HTTP transport would create a duplicate span.
				.call_with_explicit_policies_untraced(req, &self.backend, policies),
		)
		.await
		.map_err(|e| match (e, pinned) {
			// The pinned endpoint is no longer a member of the service, so the upstream session is gone
			// too. In stateful mode return UnknownSession so the client starts a new session; in
			// stateless mode the client has no session to invalidate, so preserve 503.
			(ProxyError::NoHealthyEndpoints, Some(endpoint)) if self.stateful => {
				tracing::debug!(
					target = %self.target_name,
					backend = %self.backend,
					%endpoint,
					"pinned backend endpoint is no longer part of the service"
				);
				ProxyError::MCP(crate::mcp::Error::UnknownSession)
			},
			(e, _) => e,
		})?;

		// Capture a directly-addressed Service endpoint on first request so follow-up calls on
		// this client instance (stateful session or stateless synthetic handshake + request +
		// cleanup) reach the same Service replica. Hostname-backed workloads and deferred
		// waypoint/double-HBONE targets do not emit `PinnedServiceEndpoint`, because
		// `EndpointSet::select_override` validates against `workload_ips` and would reject DNS
		// resolutions or deferred placeholders.
		if self.pinned_dest.lock().unwrap().is_none()
			&& let SimpleBackend::Service(_, _) = &*self.backend
			&& let Some(pinned) = resp.extensions().get::<PinnedServiceEndpoint>()
		{
			self.pin_backend(ResolvedDestination(pinned.0));
		}

		Ok(resp)
	}

	/// Shares `prev`'s pinned endpoint.
	pub fn adopt(&mut self, prev: &McpHttpClient) {
		self.pinned_dest = prev.pinned_dest.clone();
	}

	pub fn pin_backend(&self, resolved: ResolvedDestination) {
		tracing::debug!(
			target = %self.target_name,
			backend = %self.backend,
			stateful = self.stateful,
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
