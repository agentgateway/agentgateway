use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::prelude::{AssertSize, Strng};

use crate::http::authorization::RuleSets;
use crate::http::sessionpersistence::Encoder;
use crate::http::*;
use crate::mcp::handler::RelayInputs;
use crate::mcp::session::SessionManager;
use crate::mcp::sse::LegacySSEService;
use crate::mcp::streamablehttp::{StreamableHttpServerConfig, StreamableHttpService};
use crate::mcp::{FailureMode, MCPInfo, McpAuthorizationSet, auth};
use crate::proxy::httpproxy::{MustSnapshot, PolicyClient};
use crate::proxy::{ProxyError, ProxyResponseReason};
use crate::store::{BackendPolicies, Stores};
use crate::telemetry::log::RequestLog;
use crate::types::agent::{
	BackendTargetRef, McpBackend, McpPrefixMode, McpServerOverrides, McpTargetSpec, ResourceName,
	SimpleBackend, SimpleBackendReference,
};
use crate::{ProxyInputs, cel, mcp};

// Each MCP request boxes one of these and holds it until the response is ready.
// A larger future usually means some value is now held across an await.
const SSE_HANDLE_FUTURE_SIZE: usize = 20 * 1024;
const STREAMABLE_HANDLE_FUTURE_SIZE: usize = 4 * 1024;

#[derive(Debug, Clone)]
pub struct App {
	state: Stores,
	session: Arc<SessionManager>,
}

impl App {
	pub fn new(state: Stores, encoder: Encoder) -> Self {
		let session = crate::mcp::session::SessionManager::new(encoder);
		Self { state, session }
	}

	pub fn should_passthrough(
		&self,
		backend_policies: &BackendPolicies,
		backend: &McpBackend,
		req: &Request,
	) -> Option<SimpleBackendReference> {
		// Invalid well-known requests must not bypass the validation in `serve`
		// through the direct upstream passthrough path.
		if backend.dns_rebinding_protection && !mcp::dns_rebinding::is_localhost_request(req) {
			return None;
		}
		if backend.targets.len() != 1 {
			return None;
		}

		if backend_policies.mcp_authentication.is_some() {
			return None;
		}
		if !matches!(
			req.method(),
			&::http::Method::GET | &::http::Method::OPTIONS
		) || !auth::is_well_known_endpoint(req.uri().path())
		{
			return None;
		}
		match backend.targets.first().map(|t| &t.spec) {
			Some(McpTargetSpec::Mcp(s)) => Some(s.backend.clone()),
			Some(McpTargetSpec::Sse(s)) => Some(s.backend.clone()),
			_ => None,
		}
	}

	#[allow(clippy::too_many_arguments)]
	pub async fn serve(
		&self,
		pi: Arc<ProxyInputs>,
		backend_group_name: ResourceName,
		backend: McpBackend,
		backend_policies: BackendPolicies,
		mut req: MustSnapshot<'_>,
		mut log: &mut RequestLog,
	) -> Result<Response, ProxyError> {
		let backends = {
			let binds = self.state.read_binds();
			let nt = backend
				.targets
				.iter()
				.map(|t| {
					let be = t
						.spec
						.backend()
						.map(|b| crate::proxy::resolve_simple_backend_with_binds(b, &pi, Some(&binds)))
						.transpose()?;
					let inline_pols = be.as_ref().map(|pol| pol.inline_policies.as_slice());
					let sub_backend_target = BackendTargetRef::Backend {
						name: backend_group_name.name.as_ref(),
						namespace: backend_group_name.namespace.as_ref(),
						section: Some(t.name.as_ref()),
						kind: backend_group_name.kind.as_deref(),
					};
					let target_policies = binds.sub_backend_policies(sub_backend_target, inline_pols);
					let mut backend_policies = backend_policies.clone().merge(target_policies);
					backend_policies.activation = binds
						.mcp_target_activation(backend_policies.activation, be.as_ref().map(|b| &b.backend));
					tracing::trace!("merged policies {:?}", backend_policies);
					let list_cache = mcp::ListCache::allowed_by(&backend_policies).then(|| mcp::ListCache {
						fallback: t.list_cache.clone(),
						responses: t.list_responses.clone(),
					});
					Ok::<_, ProxyError>(Arc::new(McpTarget {
						name: t.name.clone(),
						condition: t.condition.clone(),
						spec: t.spec.clone(),
						backend: be.map(|b| b.backend),
						backend_policies,
						list_cache,
					}))
				})
				.collect::<Result<Vec<_>, _>>()?;

			McpBackendGroup {
				targets: nt,
				stateful: backend.stateful,
				prefix_mode: backend.prefix_mode,
				failure_mode: backend.failure_mode,
				session_idle_ttl: backend.session_idle_ttl,
				sse_keep_alive: backend.sse_keep_alive,
				server: backend.server.clone(),
			}
		};
		let sessions = self.session.clone();
		sessions.ensure_idle_running();
		let client = PolicyClient::new(pi.clone());
		let request_client = client.with_parent(req.deref());
		let authorization_policies = backend_policies
			.mcp_authorization
			.unwrap_or_else(|| McpAuthorizationSet::new(RuleSets::from(Vec::new())));
		let authn = backend_policies.mcp_authentication;
		let mcp_guardrails = backend_policies.mcp_guardrails.clone();
		for target in &backends.targets {
			if let Some(condition) = target.condition.as_deref() {
				log.cel.ctx().register_expression(condition);
			}
			if let Some(key) = target
				.list_cache
				.as_ref()
				.and_then(|c| c.fallback.as_ref())
				.map(|f| f.key.as_ref())
			{
				log.cel.ctx().register_expression(key);
			}
		}

		// Store an empty value, we will populate each field async
		let logy = log.mcp_status.clone();
		logy.store(Some(MCPInfo::default()));
		req.extensions_mut().insert(logy);
		req.extensions_mut().insert(log.mcp_guardrails.clone());

		if backend.dns_rebinding_protection
			&& let Some(resp) = mcp::dns_rebinding::reject_non_localhost(&req)
		{
			return Err(ProxyError::direct_response_from(
				ProxyResponseReason::Authorization,
				resp,
			));
		}

		authorization_policies.register(log.cel.ctx());
		log.cel.ctx().maybe_buffer_request_body(&mut req).await?;

		// `response` is not valid here, since we run authz first
		// MCP context is added later. The context is inserted after
		// authentication so it can include verified claims

		// Take a request snapshot before authentication can mutate or partially consume the
		// request. If authentication lets the request continue, the snapshot below
		// replaces this with the post-authentication request state.
		// MCP requires CEL execution after the snapshot so we do not clear extensions
		let mut req = req.take_and_snapshot_without_clearing_extensions(Some(&mut log))?;
		if let Some(auth) = authn.as_ref()
			&& let Some(resp) = auth::enforce_authentication(&mut req, auth, &request_client).await?
		{
			return Ok(resp);
		}
		if auth::is_well_known_endpoint(req.uri().path())
			|| req.extensions().get::<auth::ReservedOAuthPath>().is_some()
		{
			return Err(ProxyError::RouteNotFound);
		}
		log.request_snapshot = log
			.cel
			.cel_context
			.maybe_snapshot_request(&mut req, false)
			.map(Arc::new);
		if log.request_processing_duration.is_none() {
			// This is a bit inaccurate but the best we can do for the MCP path without very invasive changes.
			log.request_processing_duration = Some(log.request_processing_start.elapsed());
		}
		let upstream_start = Instant::now();
		let mut response = if req.uri().path() == "/sse" {
			// Legacy handling
			// Assume this is streamable HTTP otherwise
			let sse = LegacySSEService::new(sessions);
			Box::pin(
				sse
					.handle(
						req,
						RelayInputs {
							backend_id: backend_group_name.clone(),
							backend: backends.clone(),
							policies: authorization_policies.clone(),
							mcp_guardrails: mcp_guardrails.clone(),
							client: client.clone(),
						},
					)
					.assert_size::<{ SSE_HANDLE_FUTURE_SIZE }>(),
			)
			.await
		} else {
			let streamable = StreamableHttpService::new(
				sessions,
				StreamableHttpServerConfig {
					stateful_mode: backend.stateful,
				},
			);
			Box::pin(
				streamable
					.handle(
						req,
						RelayInputs {
							backend_id: backend_group_name,
							backend: backends.clone(),
							policies: authorization_policies.clone(),
							mcp_guardrails: mcp_guardrails.clone(),
							client: client.clone(),
						},
					)
					.assert_size::<{ STREAMABLE_HANDLE_FUTURE_SIZE }>(),
			)
			.await
		};
		let upstream_end = Instant::now();
		if let Some(md) = log.mcp_guardrails.load_clone()
			&& let Some(snapshot) = log.request_snapshot.as_mut()
		{
			Arc::make_mut(snapshot).mcp_guardrails = Some(md);
		}
		// This aggregates the total time; no per-backend timings for fanout.
		log.upstream_duration = Some(upstream_end - upstream_start);
		if response.is_ok() {
			log.response_processing_start = Some(upstream_end);
		}
		if let Ok(response) = response.as_mut() {
			response
				.extensions_mut()
				.insert(cel::ProxyContext::from_std_durations(
					log.request_processing_duration,
					log.upstream_duration,
					log.response_processing_duration,
				));
		}
		response
	}
}

#[derive(Debug, Clone)]
pub struct McpBackendGroup {
	pub targets: Vec<Arc<McpTarget>>,
	pub stateful: bool,
	pub prefix_mode: McpPrefixMode,
	pub failure_mode: FailureMode,
	pub session_idle_ttl: Duration,
	pub sse_keep_alive: Option<Duration>,
	pub server: Option<McpServerOverrides>,
}

impl Default for McpBackendGroup {
	fn default() -> Self {
		Self {
			targets: vec![],
			stateful: true,
			prefix_mode: McpPrefixMode::default(),
			failure_mode: crate::mcp::FailureMode::default(),
			session_idle_ttl: mcp::DEFAULT_SESSION_IDLE_TTL,
			sse_keep_alive: None,
			server: None,
		}
	}
}

#[derive(Debug)]
pub struct McpTarget {
	pub name: Strng,
	pub condition: Option<Arc<cel::Expression>>,
	pub spec: crate::types::agent::McpTargetSpec,
	pub backend_policies: BackendPolicies,
	pub backend: Option<SimpleBackend>,
	/// `None` when the target's backend policies require every list request to reach the upstream.
	pub list_cache: Option<mcp::ListCache>,
}
