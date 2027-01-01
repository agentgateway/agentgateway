mod client;
mod openapi;
mod sse;
mod stdio;
mod streamablehttp;

use std::collections::HashMap;
use std::io;

use agent_core::prelude::AssertSize;
pub(crate) use client::McpHttpClient;
use itertools::Itertools;
pub use openapi::ParseError as OpenAPIParseError;
pub(crate) use openapi::{
	OpenAPITools, get_server_prefix as openapi_server_prefix, parse_openapi_schema,
};
use opentelemetry::KeyValue;
use rmcp::model::{
	ClientJsonRpcMessage, ClientNotification, ClientRequest, ConstString, ExtensionCapabilities,
	GetMeta, JsonObject, JsonRpcRequest,
};
use rmcp::transport::TokioChildProcess;
use rmcp::transport::common::http_header::HEADER_SESSION_ID;
use thiserror::Error;
use tokio::process::Command;

use crate::mcp::mergestream::Messages;
use crate::mcp::router::{McpBackendGroup, McpTarget};
use crate::mcp::streamablehttp::StreamableHttpPostResponse;
use crate::mcp::{FailureMode, mergestream, upstream};
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, ProxyResponseReason};
use crate::telemetry::log::{SpanWriteOnDrop, SpanWriter};
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallLabels, OutboundCallSubtype};
use crate::types::agent::{McpPrefixMode, McpServerOverrides, McpTargetSpec};
use crate::*;

// Fanout boxes one of these per target; separate limits keep one transport from masking
// another. A larger future usually means some value is now held across an await.
const STDIO_SEND_MESSAGE_FUTURE_SIZE: usize = 6 * 1024;
const SSE_SEND_MESSAGE_FUTURE_SIZE: usize = 6 * 1024;
const STREAMABLE_SEND_REQUEST_FUTURE_SIZE: usize = 6 * 1024;
const OPENAPI_SEND_MESSAGE_FUTURE_SIZE: usize = 6 * 1024;

#[derive(Debug, Clone)]
pub struct IncomingRequestContext {
	/// Incoming HTTP body exposed as CEL request.body and request.bodyPrefix after
	/// parsing. Kept separate from the MCP message, which may be rewritten for upstreams.
	/// None means this context was created from headers alone (e.g. session cleanup).
	pub(super) request: ::http::Request<Option<bytes::Bytes>>,
	authority: Option<::http::uri::Authority>,
}

impl IncomingRequestContext {
	#[cfg(test)]
	pub fn empty() -> Self {
		Self::new(&::http::Request::new(()).into_parts().0)
	}
	pub fn new(parts: &::http::request::Parts) -> Self {
		Self {
			request: ::http::Request::from_parts(parts.clone(), None),
			authority: parts.uri.authority().cloned(),
		}
	}
	pub fn headers_mut(&mut self) -> &mut http::HeaderMap {
		self.request.headers_mut()
	}
	pub fn with_mcp_target(mut self, target_name: &str) -> Self {
		let mut mcp = self
			.extensions()
			.get::<crate::mcp::MCPInfo>()
			.cloned()
			.unwrap_or_default();
		mcp.target = Some(crate::mcp::MCPTarget {
			name: target_name.to_string(),
		});
		self.extensions_mut().insert(mcp);
		self
	}
	pub fn extensions(&self) -> &::http::Extensions {
		self.request.extensions()
	}
	pub fn extensions_mut(&mut self) -> &mut ::http::Extensions {
		self.request.extensions_mut()
	}
	pub fn apply(&self, req: &mut http::Request) -> anyhow::Result<()> {
		req
			.extensions_mut()
			.extend(self.request.extensions().clone());
		let explicit_auto_hostname = req
			.extensions()
			.get::<crate::http::filters::AutoHostname>()
			.is_some_and(|auto| auto.explicit);
		if explicit_auto_hostname {
			let authority = req.uri().authority().map(|a| strng::new(a.as_str()));
			if let Some(authority) = authority
				&& let Some(auto) = req
					.extensions_mut()
					.get_mut::<crate::http::filters::AutoHostname>()
				&& auto.target.is_none()
			{
				auto.target = Some(authority);
			}
		}
		for k in self.request.headers().keys() {
			// Remove headers we do not want to propagate to the backend
			if k == http::header::CONTENT_ENCODING
				|| k == http::header::CONTENT_LENGTH
				|| k.as_str().eq_ignore_ascii_case(HEADER_SESSION_ID)
			{
				continue;
			}
			// Keep headers already set on the upstream request authoritative;
			// otherwise copy every inbound value in order.
			if req.headers().contains_key(k) {
				continue;
			}
			for v in self.request.headers().get_all(k) {
				req.headers_mut().append(k.clone(), v.clone());
			}
		}
		let Some(authority) = self.authority.clone() else {
			return Ok(());
		};
		http::modify_req_uri(req, |uri| {
			uri.authority = Some(authority);
			Ok(())
		})
	}
	// SEP-414: copy W3C trace context into the message's `_meta` (un-prefixed keys, per spec).
	// The only trace carrier for stdio upstreams, which have no request headers.
	fn stamp_trace_context(&self, meta: &mut rmcp::model::MetaObject) {
		for key in ["traceparent", "tracestate", "baggage"] {
			let Some(value) = self
				.request
				.headers()
				.get(key)
				.and_then(|v| v.to_str().ok())
			else {
				continue;
			};
			meta.0.insert(
				key.to_string(),
				serde_json::Value::String(value.to_string()),
			);
		}
	}
	fn start_mcp_outbound_span(
		&mut self,
		name: String,
		target_name: &str,
		method: Option<&str>,
		tool_name: Option<&str>,
	) -> Option<SpanWriteOnDrop> {
		let mut span = self.extensions().get::<SpanWriter>().and_then(|writer| {
			writer.is_enabled().then(|| {
				writer.start_outbound(OutboundCallLabels {
					kind: OutboundCallKind::Primary,
					subtype: OutboundCallSubtype::Mcp,
				})
			})
		})?;
		span.rename_span(name);
		span.add_attribute(KeyValue::new("mcp.target", target_name.to_string()));
		if let Some(method) = method {
			span.add_attribute(KeyValue::new("mcp.method.name", method.to_owned()));
		}
		if let Some(tool_name) = tool_name {
			span.add_attribute(KeyValue::new("gen_ai.tool.name", tool_name.to_owned()));
		}
		span.inject_headers(self.headers_mut());
		self.extensions_mut().insert(span.span_writer());
		Some(span)
	}
	/// Borrow the detached HTTP policy inputs, including the original body snapshot.
	pub fn executor(&self) -> crate::cel::Executor<'_> {
		crate::cel::Executor::new_buffered_request(&self.request)
	}
}

#[derive(Debug, Error)]
pub enum UpstreamError {
	#[error("unknown {resource_type}: {resource_name}")]
	Authorization {
		resource_type: String,
		resource_name: String,
	},
	#[error("mcpGuardrails rejected: {}", .rej.message)]
	McpGuardrails {
		rej: rmcp::ErrorData,
		was_tool_call: bool,
		downstream_modern: bool,
	},
	#[error("invalid request: {0}")]
	InvalidRequest(String),
	/// A server-side availability/capability gap. Distinct from `InvalidRequest`,
	/// so client-visible errors do not blame the request for a backend condition.
	#[error("{0}")]
	Unavailable(String),
	#[error("unsupported method: {0}")]
	InvalidMethod(String),
	#[error("stdio upstream error: {0}")]
	ServiceError(#[from] rmcp::ServiceError),
	#[error("http upstream error: {0}")]
	Http(#[from] mcp::ClientError),
	#[error("openapi upstream error: {0}")]
	OpenAPIError(#[from] anyhow::Error),
	#[error("{0}")]
	Proxy(#[from] ProxyError),
	#[error("stdio upstream error: {0}")]
	Stdio(#[from] io::Error),
	#[error("stdio server exited")]
	StdioShutdown,
	#[error("upstream closed on send")]
	Send,
	#[error("upstream closed on receive")]
	Recv,
}

impl UpstreamError {
	pub(super) fn is_client_bearer_token_rejection(&self) -> bool {
		match self {
			Self::Proxy(err) | Self::Http(mcp::ClientError::Proxy(err)) => {
				err.is_client_bearer_token_rejection()
			},
			_ => false,
		}
	}
}

// UpstreamTarget defines a source for MCP information.
#[derive(Debug)]
pub(crate) enum Upstream {
	McpStreamable(streamablehttp::Client),
	McpSSE(sse::Client),
	McpStdio(stdio::Process),
	OpenAPI(Box<openapi::Handler>),
}

impl Upstream {
	/// Takes over `prev`'s connection state: upstream session, pinned endpoint, and open stream.
	fn adopt(&mut self, prev: &Upstream) {
		match (self, prev) {
			(Upstream::McpStreamable(c), Upstream::McpStreamable(p)) => c.adopt(p),
			(Upstream::McpSSE(c), Upstream::McpSSE(p)) => c.adopt(p),
			(Upstream::OpenAPI(c), Upstream::OpenAPI(p)) => c.adopt(p),
			_ => {},
		}
	}

	pub fn get_session_state(&self) -> Option<http::sessionpersistence::MCPSession> {
		match self {
			Upstream::McpStreamable(c) => Some(c.get_session_state()),
			Upstream::McpSSE(c) => Some(c.get_session_state()),
			Upstream::OpenAPI(c) => Some(c.get_session_state()),
			_ => None,
		}
	}

	pub fn set_session_id(&self, id: Option<&str>, pinned: Option<SocketAddr>) {
		match self {
			Upstream::McpStreamable(c) => c.set_session_id(id, pinned),
			Upstream::McpSSE(c) => c.set_session_id(id, pinned),
			Upstream::McpStdio(_) => {},
			Upstream::OpenAPI(c) => c.set_session_id(id, pinned),
		}
	}

	pub(crate) async fn delete(
		&self,
		target_name: &str,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		if matches!(self, Upstream::OpenAPI(_))
			|| matches!(self, Upstream::McpStreamable(c) if !c.has_session_id())
		{
			return Ok(());
		}
		let mut ctx = ctx.clone().with_mcp_target(target_name);
		let mut span =
			ctx.start_mcp_outbound_span(format!("DELETE {target_name}"), target_name, None, None);
		let result: Result<(), UpstreamError> = async {
			match &self {
				Upstream::McpStdio(c) => {
					c.stop().await?;
				},
				Upstream::McpStreamable(c) => {
					if c.has_session_id() {
						c.send_delete(&ctx).await?;
					}
				},
				Upstream::McpSSE(c) => {
					c.stop().await?;
				},
				Upstream::OpenAPI(_) => {
					// No need to do anything here
				},
			}
			Ok(())
		}
		.await;
		if let (Some(span), Err(error)) = (span.as_mut(), &result) {
			span.set_error(ProxyResponseReason::MCP.to_string(), error.to_string());
		}
		result
	}
	pub(crate) async fn get_event_stream(
		&self,
		target_name: &str,
		ctx: &IncomingRequestContext,
	) -> Result<mergestream::Messages, UpstreamError> {
		if matches!(self, Upstream::McpStdio(_) | Upstream::OpenAPI(_)) {
			return match self {
				Upstream::McpStdio(c) => Ok(c.get_event_stream().await?),
				Upstream::OpenAPI(_) => Ok(Messages::pending()),
				_ => unreachable!(),
			};
		}
		let mut ctx = ctx.clone().with_mcp_target(target_name);
		let mut span =
			ctx.start_mcp_outbound_span(format!("GET {target_name}"), target_name, None, None);
		let result: Result<Messages, UpstreamError> = async {
			match &self {
				Upstream::McpStdio(c) => Ok(c.get_event_stream().await?),
				Upstream::McpSSE(c) => c.connect_to_event_stream(&ctx).await,
				Upstream::McpStreamable(c) => c
					.get_event_stream(&ctx)
					.await?
					.try_into()
					.map_err(Into::into),
				Upstream::OpenAPI(_m) => Ok(Messages::pending()),
			}
		}
		.await;
		if let (Some(span), Err(error)) = (span.as_mut(), &result) {
			span.set_error(ProxyResponseReason::MCP.to_string(), error.to_string());
		}
		result
	}
	pub(crate) async fn generic_stream(
		&self,
		target_name: &str,
		mut request: JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
	) -> Result<mergestream::Messages, UpstreamError> {
		let method = request.request.method().to_string();
		let (operation_target, tool_name) = match &request.request {
			ClientRequest::CallToolRequest(request) => {
				let name = request.params.name.as_ref();
				(Some(name), Some(name))
			},
			ClientRequest::GetPromptRequest(request) => (Some(request.params.name.as_str()), None),
			ClientRequest::CompleteRequest(request) => match &request.params.r#ref {
				rmcp::model::Reference::Prompt(prompt) => (Some(prompt.name.as_str()), None),
				_ => (None, None),
			},
			_ => (None, None),
		};
		let mut ctx = ctx.clone().with_mcp_target(target_name);
		let mut span = ctx.start_mcp_outbound_span(
			match operation_target {
				Some(operation_target) => format!("{method} {target_name}_{operation_target}"),
				None => format!("{method} {target_name}"),
			},
			target_name,
			Some(&method),
			tool_name,
		);

		let result = async {
			// stdio/SSE route server-initiated notifications through `get_event_stream`,
			// which `subscriptions/listen` never merges. Reject them before sending
			// an ack over a silent stream. OpenAPI has no notifications to lose.
			if matches!(&self, Upstream::McpStdio(_) | Upstream::McpSSE(_))
				&& matches!(
					&request.request,
					ClientRequest::SubscriptionsListenRequest(_)
				) {
				return Err(UpstreamError::Unavailable(
					"subscriptions/listen is not supported for stdio/SSE upstreams".to_string(),
				));
			}
			ctx.stamp_trace_context(&mut request.request.get_meta_mut().0);
			match &self {
				Upstream::McpStdio(c) => {
					// Match the HTTP upstreams: honor the backend request timeout, defaulting to 10s.
					let timeout = ctx
						.extensions()
						.get::<http::filters::BackendRequestTimeout>()
						.map_or(Duration::from_secs(10), |t| t.0);
					let call = Box::pin(
						c.send_message(request, &ctx)
							.assert_size::<{ STDIO_SEND_MESSAGE_FUTURE_SIZE }>(),
					);
					let response = tokio::time::timeout(timeout, call)
						.await
						.map_err(|_| ProxyError::UpstreamCallTimeout)??;
					Ok(mergestream::Messages::from(response))
				},
				Upstream::McpSSE(c) => Ok(mergestream::Messages::from(
					Box::pin(
						c.send_message(request, &ctx)
							.assert_size::<{ SSE_SEND_MESSAGE_FUTURE_SIZE }>(),
					)
					.await?,
				)),
				Upstream::McpStreamable(c) => {
					let is_init = matches!(&request.request, &ClientRequest::InitializeRequest(_));
					let res = Box::pin(
						c.send_request(request, &ctx)
							.assert_size::<{ STREAMABLE_SEND_REQUEST_FUTURE_SIZE }>(),
					)
					.await?;
					if is_init {
						let sid = match &res {
							StreamableHttpPostResponse::Accepted => None,
							StreamableHttpPostResponse::Json(_, sid) => sid.as_ref(),
							StreamableHttpPostResponse::Sse(_, sid) => sid.as_ref(),
						};
						c.set_session_id(sid.map(|s| s.as_str()), None);
					}
					res.try_into().map_err(Into::into)
				},
				Upstream::OpenAPI(c) => Ok(
					Box::pin(
						c.send_message(request, &ctx)
							.assert_size::<{ OPENAPI_SEND_MESSAGE_FUTURE_SIZE }>(),
					)
					.await?,
				),
			}
		}
		.await;
		if let (Some(span), Err(error)) = (span.as_mut(), &result) {
			span.set_error(ProxyResponseReason::MCP.to_string(), error.to_string());
		}
		result
	}

	pub(crate) async fn generic_notification(
		&self,
		target_name: &str,
		mut request: ClientNotification,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		if matches!(self, Upstream::OpenAPI(_)) {
			return Ok(());
		}
		let method = match &request {
			ClientNotification::CancelledNotification(r) => r.method.as_str(),
			ClientNotification::ProgressNotification(r) => r.method.as_str(),
			ClientNotification::InitializedNotification(r) => r.method.as_str(),
			ClientNotification::RootsListChangedNotification(r) => r.method.as_str(),
			ClientNotification::CustomNotification(r) => r.method.as_str(),
			_ => "unknown",
		};
		let mut ctx = ctx.clone().with_mcp_target(target_name);
		let mut span = ctx.start_mcp_outbound_span(
			format!("{method} {target_name}"),
			target_name,
			Some(method),
			None,
		);
		ctx.stamp_trace_context(&mut request.get_meta_mut().0);
		let result: Result<(), UpstreamError> = async {
			match &self {
				Upstream::McpStdio(c) => c.send_notification(request, &ctx).await?,
				Upstream::McpSSE(c) => c.send_notification(request, &ctx).await?,
				Upstream::McpStreamable(c) => {
					c.send_notification(request, &ctx).await?;
				},
				Upstream::OpenAPI(_) => {},
			}
			Ok(())
		}
		.await;
		if let (Some(span), Err(error)) = (span.as_mut(), &result) {
			span.set_error(ProxyResponseReason::MCP.to_string(), error.to_string());
		}
		result
	}

	pub(crate) async fn generic_client_message(
		&self,
		target_name: &str,
		message: ClientJsonRpcMessage,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		if matches!(self, Upstream::OpenAPI(_)) {
			return Err(UpstreamError::InvalidRequest(
				"openapi upstream does not support server-to-client routing".into(),
			));
		}
		let mut ctx = ctx.clone().with_mcp_target(target_name);
		let mut span =
			ctx.start_mcp_outbound_span(format!("response {target_name}"), target_name, None, None);
		let result: Result<(), UpstreamError> = async {
			match &self {
				Upstream::McpStdio(c) => c.send_client_message(message, &ctx).await,
				Upstream::McpSSE(c) => c.send_client_message(message, &ctx).await,
				Upstream::McpStreamable(c) => {
					c.send_client_message(message, &ctx).await?;
					Ok(())
				},
				Upstream::OpenAPI(_) => Err(UpstreamError::InvalidRequest(
					"openapi upstream does not support server-to-client routing".into(),
				)),
			}
		}
		.await;
		if let (Some(span), Err(error)) = (span.as_mut(), &result) {
			span.set_error(ProxyResponseReason::MCP.to_string(), error.to_string());
		}
		result
	}
}

fn target_condition_passes(target: &McpTarget, ctx: &IncomingRequestContext) -> bool {
	target.condition.as_ref().is_none_or(|condition| {
		ctx
			.clone()
			.with_mcp_target(&target.name)
			.executor()
			.eval_bool(condition)
	})
}

#[derive(Debug)]
pub(crate) struct UpstreamGroup {
	backend: McpBackendGroup,
	client: PolicyClient,
	by_name: IndexMap<Strng, Arc<upstream::Upstream>>,

	// per-target set of capabilities; we record the capabilities from a legacy
	// target's initialize response so a modern client can see them in discover.
	extensions: Arc<RwLock<HashMap<Strng, ExtensionCapabilities>>>,
	// per-target instructions from initialize, served as `instructions://<target>` resources.
	instructions: Arc<RwLock<HashMap<Strng, Strng>>>,

	// If we have one target and prefixMode is not Always, names and URIs pass
	// through unchanged and all calls route to this target.
	pub default_target_name: Option<String>,
	pub prefix_mode: McpPrefixMode,
	pub is_multiplexing: bool,
	all_targets_conditioned_out: bool,
	pub failure_mode: FailureMode,
	pub sse_keep_alive: Option<Duration>,
}

impl UpstreamGroup {
	pub fn size(&self) -> usize {
		self.by_name.len()
	}

	pub fn all_targets_conditioned_out(&self) -> bool {
		self.all_targets_conditioned_out
	}

	/// Builds the group from the request's backend and policies. With `prev`, the session's
	/// existing group, each target continues that group's upstream connection.
	pub(crate) fn new_for_request(
		client: PolicyClient,
		mut backend: McpBackendGroup,
		ctx: &IncomingRequestContext,
		prev: Option<&UpstreamGroup>,
	) -> Result<Self, mcp::Error> {
		let client = PolicyClient::new(client.inputs.clone());
		let is_multiplexing = backend.targets.len() != 1;
		let default_target_name = (!is_multiplexing && backend.prefix_mode != McpPrefixMode::Always)
			.then(|| backend.targets[0].name.to_string());
		let configured_targets = backend.targets.len();
		let all_targets_conditioned_out = configured_targets > 0 && {
			backend
				.targets
				.retain(|target| target_condition_passes(target, ctx));
			backend.targets.is_empty()
		};
		let mut s = Self {
			failure_mode: backend.failure_mode,
			prefix_mode: backend.prefix_mode,
			sse_keep_alive: backend.sse_keep_alive,
			backend,
			client,
			by_name: IndexMap::new(),
			extensions: prev.map(|p| p.extensions.clone()).unwrap_or_default(),
			instructions: prev.map(|p| p.instructions.clone()).unwrap_or_default(),
			default_target_name,
			is_multiplexing,
			all_targets_conditioned_out,
		};
		s.setup_connections(prev)?;
		if s.by_name.is_empty() {
			if all_targets_conditioned_out {
				return Ok(s);
			}
			if s.backend.targets.is_empty() && s.failure_mode == FailureMode::FailOpen {
				warn!(
					"MCP backend configured with zero targets and failure_mode=failOpen; allowing startup to avoid downstream retry loops"
				);
				return Ok(s);
			}
			return Err(mcp::Error::NoBackends);
		}
		Ok(s)
	}

	/// Whether the session's target set still matches the target conditions evaluated against
	/// this request. Only conditioned targets are compared, so unrelated config changes do not
	/// invalidate existing sessions.
	pub(crate) fn conditions_match(
		&self,
		backend: &McpBackendGroup,
		ctx: &IncomingRequestContext,
	) -> bool {
		backend
			.targets
			.iter()
			.filter(|target| target.condition.is_some())
			.all(|target| {
				let in_session = self.backend.targets.iter().any(|t| t.name == target.name);
				in_session == target_condition_passes(target, ctx)
			})
	}

	fn setup_connections(&mut self, prev: Option<&UpstreamGroup>) -> Result<(), mcp::Error> {
		for tgt in &self.backend.targets {
			debug!("initializing target: {}", tgt.name);
			let prev = prev.and_then(|p| p.by_name.get(&tgt.name));
			let transport = match prev {
				// A stdio process is the connection itself.
				Some(p)
					if matches!(p.as_ref(), Upstream::McpStdio(_))
						&& matches!(tgt.spec, McpTargetSpec::Stdio { .. }) =>
				{
					Ok(p.clone())
				},
				_ => self.setup_upstream(tgt.as_ref()).map(|mut transport| {
					if let Some(p) = prev {
						transport.adopt(p);
					}
					Arc::new(transport)
				}),
			};
			match transport {
				Ok(transport) => {
					self.by_name.insert(tgt.name.clone(), transport);
				},
				Err(e) => {
					if self.failure_mode == FailureMode::FailOpen {
						warn!(
							"failed to initialize target '{}', skipping (failure_mode=FailOpen): {}",
							tgt.name, e
						);
					} else {
						return Err(e);
					}
				},
			}
		}
		Ok(())
	}

	pub(crate) fn list_cache(&self, target_name: &str) -> Option<&crate::mcp::ListCache> {
		self
			.backend
			.targets
			.iter()
			.find(|t| t.name.as_str() == target_name)
			.map(|t| &t.list_cache)
	}

	/// Sends `request` to `target_name`, serving list requests from the target's list cache.
	pub(crate) async fn stream(
		&self,
		target_name: &str,
		con: &upstream::Upstream,
		request: JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
	) -> Result<mergestream::Messages, UpstreamError> {
		match self.list_cache(target_name).filter(|cache| cache.enabled) {
			Some(cache) => cache.stream(target_name, con, request, ctx).await,
			None => con.generic_stream(target_name, request, ctx).await,
		}
	}

	pub(crate) fn iter_named(&self) -> impl Iterator<Item = (Strng, Arc<upstream::Upstream>)> {
		self.by_name.iter().map(|(k, v)| (k.clone(), v.clone()))
	}
	pub(crate) fn get(&self, name: &str) -> anyhow::Result<&upstream::Upstream> {
		self
			.by_name
			.get(name)
			.map(|v| v.as_ref())
			.ok_or_else(|| anyhow::anyhow!("requested target {name} is not initialized",))
	}
	/// Returns the stored name key if it exists in the upstream map.
	/// Used by `parse_resource_uri` to get a stable `&str` reference.
	pub(crate) fn get_name(&self, name: &str) -> Option<&str> {
		self.by_name.get_key_value(name).map(|(k, _)| k.as_str())
	}

	pub(crate) fn stateful(&self) -> bool {
		self.backend.stateful
	}

	pub(crate) fn server_overrides(&self) -> Option<McpServerOverrides> {
		self.backend.server.clone()
	}

	/// True when some target's `delete` does teardown work even without an upstream
	/// session id: stdio processes and SSE streams hold per-connection state.
	pub(crate) fn has_connection_teardown(&self) -> bool {
		self
			.by_name
			.values()
			.any(|u| matches!(u.as_ref(), Upstream::McpStdio(_) | Upstream::McpSSE(_)))
	}

	pub(crate) fn record_extensions(&self, target: &str, extensions: Option<&ExtensionCapabilities>) {
		let Some(ext) = extensions else {
			return;
		};
		if ext.is_empty() {
			return;
		}
		let mut store = self.extensions.write().expect("write lock");
		store.insert(strng::new(target), ext.clone());
	}

	/// merged view of all target's per-extension capabilities, combining the
	/// results in hand from the current fanout with those recorded at initialize
	pub(crate) fn merged_extensions(
		&self,
		fresh: &HashMap<Strng, ExtensionCapabilities>,
	) -> Option<ExtensionCapabilities> {
		let store = self.extensions.read().expect("read lock");
		merge_extension_capabilities(self.by_name.keys().filter_map(|name| {
			fresh
				.get(name)
				.or_else(|| store.get(name))
				.map(|ext| (name.as_str(), ext))
		}))
	}

	/// Keeps a target's instructions from initialize. `None` or empty forgets earlier ones, so a
	/// target that stops sending instructions on re-initialize is no longer listed.
	pub(crate) fn record_instructions(&self, target: &str, instructions: Option<&str>) {
		let mut store = self.instructions.write().expect("write lock");
		match instructions.filter(|i| !i.is_empty()) {
			Some(i) => {
				store.insert(strng::new(target), strng::new(i));
			},
			None => {
				store.remove(target);
			},
		}
	}

	pub(crate) fn instructions(&self, target: &str) -> Option<Strng> {
		self
			.instructions
			.read()
			.expect("read lock")
			.get(target)
			.cloned()
	}

	/// Whether `Relay::instructions_text` can ask this target: MCP targets over HTTP (streamable or SSE).
	/// A stdio process is the session's own connection, and OpenAPI targets have no instructions.
	pub(crate) fn can_fetch_instructions(&self, target: &str) -> bool {
		self.backend.targets.iter().any(|t| {
			t.name.as_str() == target && matches!(t.spec, McpTargetSpec::Mcp(_) | McpTargetSpec::Sse(_))
		})
	}

	/// A new connection to an MCP target over HTTP (streamable or SSE), separate from the session's
	/// own, for a one-off request such as asking for instructions. `None` for other targets (see
	/// `can_fetch_instructions`). The caller ends it with `Upstream::delete`.
	pub(crate) fn new_connection(
		&self,
		target: &str,
	) -> Result<Option<upstream::Upstream>, UpstreamError> {
		let Some(tgt) = self.backend.targets.iter().find(|t| {
			t.name.as_str() == target && matches!(t.spec, McpTargetSpec::Mcp(_) | McpTargetSpec::Sse(_))
		}) else {
			return Ok(None);
		};
		self
			.setup_upstream(tgt)
			.map(Some)
			.map_err(|e| UpstreamError::Unavailable(e.to_string()))
	}

	fn setup_upstream(&self, target: &McpTarget) -> Result<upstream::Upstream, mcp::Error> {
		trace!("connecting to target: {}", target.name);
		let target = match &target.spec {
			McpTargetSpec::Sse(sse) => {
				debug!("starting sse transport for target: {}", target.name);
				let path = match sse.path.as_str() {
					"" => "/sse",
					_ => sse.path.as_str(),
				};

				let upstream_client = McpHttpClient::new(
					self.client.clone(),
					target
						.backend
						.clone()
						.expect("there must be a backend for SSE"),
					target.backend_policies.clone(),
					self.backend.stateful,
					target.name.to_string(),
				);
				let client = sse::Client::new(upstream_client, path.into()).map_err(|e| {
					mcp::Error::Unavailable(None, format!("invalid URI for target {}: {e}", target.name))
				})?;

				upstream::Upstream::McpSSE(client)
			},
			McpTargetSpec::Mcp(mcp) => {
				debug!(
					"starting streamable http transport for target: {}",
					target.name
				);
				let path = match mcp.path.as_str() {
					"" => "/mcp",
					_ => mcp.path.as_str(),
				};

				let http_client = McpHttpClient::new(
					self.client.clone(),
					target
						.backend
						.clone()
						.expect("there must be a backend for MCP"),
					target.backend_policies.clone(),
					self.backend.stateful,
					target.name.to_string(),
				);
				let client = streamablehttp::Client::new(http_client, path.into())
					.map_err(|_| mcp::Error::InvalidSessionIdHeader)?;

				upstream::Upstream::McpStreamable(client)
			},
			McpTargetSpec::Stdio {
				cmd,
				args,
				env,
				clear_env,
			} => {
				debug!("starting stdio transport for target: {}", target.name);
				#[cfg(target_os = "windows")]
				// Command has some weird behavior on Windows where it expects the executable extension to be
				// .exe. The which create will resolve the actual command for us.
				// See https://github.com/rust-lang/rust/issues/37519#issuecomment-1694507663
				// for more context.
				let cmd = which::which(cmd).map_err(|e| mcp::Error::Stdio(io::Error::other(e)))?;
				#[cfg(target_family = "unix")]
				let mut c = Command::new(cmd);
				#[cfg(target_os = "windows")]
				let mut c = Command::new(&cmd);
				c.args(args);
				if *clear_env {
					c.env_clear();
				}
				for (k, v) in env {
					c.env(k, v);
				}
				let proc = TokioChildProcess::new(c).map_err(mcp::Error::Stdio)?;
				upstream::Upstream::McpStdio(upstream::stdio::Process::new(proc))
			},
			McpTargetSpec::OpenAPI(open) => {
				// Renamed for clarity
				debug!("starting OpenAPI transport for target: {}", target.name);

				let http_client = McpHttpClient::new(
					self.client.clone(),
					target
						.backend
						.clone()
						.expect("there must be a backend for OpenAPI"),
					target.backend_policies.clone(),
					self.backend.stateful,
					target.name.to_string(),
				);
				upstream::Upstream::OpenAPI(Box::new(openapi::Handler::new(
					http_client,
					open.tools.clone(),
					open.prefix.clone(),
				)))
			},
		};

		Ok(target)
	}
}

/// Extension names are unioned across all targets, but we only keep settings when all targets agree
/// on the same settings object. If any target has a different settings object for the same
/// extension, we log a warning and advertise the extension with empty settings.
fn merge_extension_capabilities<'a>(
	per_target: impl Iterator<Item = (&'a str, &'a ExtensionCapabilities)>,
) -> Option<ExtensionCapabilities> {
	let merged: ExtensionCapabilities = per_target
		.flat_map(|(target, ext)| ext.iter().map(move |(k, v)| (k.as_str(), (target, v))))
		.into_group_map()
		.into_iter()
		.map(|(k, advertisers)| {
			let settings = if advertisers.iter().map(|(_, v)| v).all_equal() {
				advertisers[0].1.clone()
			} else if k == rmcp::model::SKILLS_EXTENSION_ID {
				// Directory requests route by URI, so one target can provide this feature.
				let mut settings = JsonObject::default();
				if advertisers
					.iter()
					.any(|(_, v)| v.get("directoryRead").and_then(serde_json::Value::as_bool) == Some(true))
				{
					settings.insert("directoryRead".to_string(), true.into());
				}
				settings
			} else {
				warn!(
					extension = %k,
					targets = ?advertisers.iter().map(|(t, _)| t).collect::<Vec<_>>(),
					"targets advertise divergent extension settings, advertising support without settings"
				);
				JsonObject::default()
			};
			(k.to_string(), settings)
		})
		.collect();
	(!merged.is_empty()).then_some(merged)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ext(id: &str, settings: serde_json::Value) -> ExtensionCapabilities {
		let mut e = ExtensionCapabilities::new();
		e.insert(id.to_string(), settings.as_object().cloned().unwrap());
		e
	}

	#[test]
	fn merge_extensions_agreeing_settings_pass_through() {
		let a = ext("io.modelcontextprotocol/ui", serde_json::json!({"x": 1}));
		let b = ext("io.modelcontextprotocol/ui", serde_json::json!({"x": 1}));
		let merged = merge_extension_capabilities([("a", &a), ("b", &b)].into_iter()).unwrap();
		assert_eq!(
			merged.get("io.modelcontextprotocol/ui"),
			serde_json::json!({"x": 1}).as_object()
		);
	}

	#[test]
	fn merge_extensions_divergent_settings_advertise_empty() {
		let a = ext("io.modelcontextprotocol/ui", serde_json::json!({"x": 1}));
		let b = ext("io.modelcontextprotocol/ui", serde_json::json!({"x": 2}));
		let merged = merge_extension_capabilities([("a", &a), ("b", &b)].into_iter()).unwrap();
		assert_eq!(
			merged.get("io.modelcontextprotocol/ui"),
			serde_json::json!({}).as_object()
		);
	}

	#[test]
	fn merge_extensions_unions_distinct_extensions() {
		let a = ext("io.modelcontextprotocol/ui", serde_json::json!({}));
		let b = ext("example/other", serde_json::json!({"y": true}));
		let merged = merge_extension_capabilities([("a", &a), ("b", &b)].into_iter()).unwrap();
		assert_eq!(merged.len(), 2);
		assert_eq!(
			merged.get("example/other"),
			serde_json::json!({"y": true}).as_object()
		);
		assert!(merge_extension_capabilities(std::iter::empty()).is_none());
	}

	#[test]
	fn incoming_request_context_applies_original_authority() {
		let parts = ::http::Request::builder()
			.uri("http://original.example/mcp")
			.body(())
			.unwrap()
			.into_parts()
			.0;
		let ctx = IncomingRequestContext::new(&parts);
		let mut req = ::http::Request::builder()
			.uri("http://svc.default.svc.cluster.local:80/mcp")
			.body(crate::http::Body::empty())
			.unwrap();

		ctx.apply(&mut req).unwrap();

		assert_eq!(
			req.uri().authority().map(|a| a.as_str()),
			Some("original.example")
		);
		assert_eq!(req.headers().get(http::header::HOST), None);
		assert_eq!(req.uri().path(), "/mcp");
	}

	fn ctx_with_headers(headers: &[(&str, &str)]) -> IncomingRequestContext {
		let mut builder = ::http::Request::builder()
			.uri("http://example/")
			.method("GET");
		for (k, v) in headers {
			builder = builder.header(*k, *v);
		}
		let parts = builder.body(()).unwrap().into_parts().0;
		IncomingRequestContext::new(&parts)
	}

	fn empty_upstream_req() -> http::Request {
		::http::Request::builder()
			.uri("http://upstream/")
			.body(http::Body::empty())
			.unwrap()
	}

	#[test]
	fn apply_strips_inbound_mcp_session_id() {
		let ctx = ctx_with_headers(&[(HEADER_SESSION_ID, "client-sid"), ("x-trace", "abc")]);
		let mut req = empty_upstream_req();
		ctx.apply(&mut req).unwrap();
		assert!(req.headers().get(HEADER_SESSION_ID).is_none());
		assert_eq!(req.headers().get("x-trace").unwrap(), "abc");
	}

	#[test]
	fn apply_preserves_upstream_session_id_when_already_set() {
		let ctx = ctx_with_headers(&[(HEADER_SESSION_ID, "client-sid")]);
		let mut req = empty_upstream_req();
		req.headers_mut().insert(
			::http::HeaderName::from_static("mcp-session-id"),
			::http::HeaderValue::from_static("upstream-sid"),
		);
		ctx.apply(&mut req).unwrap();
		assert_eq!(
			req.headers().get(HEADER_SESSION_ID).unwrap(),
			"upstream-sid"
		);
	}

	#[test]
	fn apply_strips_content_encoding_and_length() {
		let ctx = ctx_with_headers(&[
			(http::header::CONTENT_ENCODING.as_str(), "gzip"),
			(http::header::CONTENT_LENGTH.as_str(), "42"),
		]);
		let mut req = empty_upstream_req();
		ctx.apply(&mut req).unwrap();
		assert!(req.headers().get(http::header::CONTENT_ENCODING).is_none());
		assert!(req.headers().get(http::header::CONTENT_LENGTH).is_none());
	}

	#[test]
	fn apply_propagates_other_headers() {
		let ctx = ctx_with_headers(&[("authorization", "Bearer token"), ("x-request-id", "req-1")]);
		let mut req = empty_upstream_req();
		ctx.apply(&mut req).unwrap();
		assert_eq!(req.headers().get("authorization").unwrap(), "Bearer token");
		assert_eq!(req.headers().get("x-request-id").unwrap(), "req-1");
	}

	fn header_values<'a>(req: &'a http::Request, name: &str) -> Vec<&'a str> {
		req
			.headers()
			.get_all(name)
			.iter()
			.map(|v| v.to_str().unwrap())
			.collect()
	}

	#[test]
	fn apply_propagates_repeated_headers_in_order() {
		let ctx = ctx_with_headers(&[
			("cookie", "session=abc"),
			("x-forwarded-for", "203.0.113.10"),
			("cookie", "theme=dark"),
			("x-forwarded-for", "198.51.100.7"),
			("cookie", "locale=en"),
		]);
		let mut req = empty_upstream_req();
		ctx.apply(&mut req).unwrap();
		assert_eq!(
			header_values(&req, "cookie"),
			vec!["session=abc", "theme=dark", "locale=en"]
		);
		assert_eq!(
			header_values(&req, "x-forwarded-for"),
			vec!["203.0.113.10", "198.51.100.7"]
		);
	}

	#[test]
	fn apply_keeps_existing_upstream_headers_and_skips_inbound() {
		let ctx = ctx_with_headers(&[
			("cookie", "inbound=1"),
			("cookie", "inbound=2"),
			("x-forwarded-for", "203.0.113.10"),
		]);
		let mut req = empty_upstream_req();
		req.headers_mut().insert(
			"x-forwarded-for",
			::http::HeaderValue::from_static("198.51.100.7"),
		);
		req
			.headers_mut()
			.insert("cookie", ::http::HeaderValue::from_static("upstream=1"));
		ctx.apply(&mut req).unwrap();
		assert_eq!(header_values(&req, "x-forwarded-for"), vec!["198.51.100.7"]);
		assert_eq!(header_values(&req, "cookie"), vec!["upstream=1"]);
	}

	#[test]
	fn apply_keeps_gateway_content_type_and_accept() {
		let ctx = ctx_with_headers(&[
			(
				http::header::CONTENT_TYPE.as_str(),
				"application/json; charset=utf-8",
			),
			(http::header::ACCEPT.as_str(), "application/json"),
			("x-forwarded-for", "203.0.113.10"),
		]);
		let mut req = empty_upstream_req();
		req.headers_mut().insert(
			http::header::CONTENT_TYPE,
			::http::HeaderValue::from_static("application/json"),
		);
		req.headers_mut().insert(
			http::header::ACCEPT,
			::http::HeaderValue::from_static("text/event-stream, application/json"),
		);
		ctx.apply(&mut req).unwrap();
		assert_eq!(
			header_values(&req, "content-type"),
			vec!["application/json"]
		);
		assert_eq!(
			header_values(&req, "accept"),
			vec!["text/event-stream, application/json"]
		);
		assert_eq!(header_values(&req, "x-forwarded-for"), vec!["203.0.113.10"]);
	}

	fn ping_request() -> ClientRequest {
		serde_json::from_value(serde_json::json!({"method": "ping"})).unwrap()
	}

	#[test]
	fn stamp_trace_context_copies_w3c_keys_into_meta_unprefixed() {
		let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
		let ctx = ctx_with_headers(&[
			("traceparent", traceparent),
			("tracestate", "vendor=abc"),
			("baggage", "userId=42"),
			("authorization", "Bearer token"),
		]);
		let mut req = ping_request();
		ctx.stamp_trace_context(&mut req.get_meta_mut().0);

		let meta = &req.get_meta().0;
		// SEP-414: un-prefixed keys, verbatim W3C values, matching the forwarded headers.
		assert_eq!(meta.get("traceparent").unwrap(), traceparent);
		assert_eq!(meta.get("tracestate").unwrap(), "vendor=abc");
		assert_eq!(meta.get("baggage").unwrap(), "userId=42");
		// Non-trace headers are not smuggled into `_meta`.
		assert!(meta.get("authorization").is_none());
	}

	#[test]
	fn stamp_trace_context_noop_without_trace_headers() {
		let ctx = ctx_with_headers(&[("authorization", "Bearer token")]);
		let mut req = ping_request();
		ctx.stamp_trace_context(&mut req.get_meta_mut().0);
		assert!(req.get_meta().0.get("traceparent").is_none());
	}
}
