use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use agent_core::prelude::{AssertSize, Strng};
use agent_core::version::BuildInfo;
use futures_core::Stream;
use futures_util::StreamExt;
use http::StatusCode;
use itertools::Itertools;
use rmcp::ErrorData;
use rmcp::model::{
	CacheScope, CallToolRequestMethod, ClientJsonRpcMessage, ClientNotification, ClientRequest,
	ConstString, DiscoverResult, ExtensionCapabilities, Extensions, GetMeta, Implementation,
	JsonRpcNotification, JsonRpcRequest, ListPromptsResult, ListResourceTemplatesResult,
	ListResourcesResult, ListSkillsRequestMethod, ListSkillsResult, ListToolsResult,
	PaginatedRequestParams, ProtocolVersion, RequestId, RequestMetaObject, ResultType,
	ServerCapabilities, ServerConfig, ServerJsonRpcMessage, ServerNotification, ServerRequest,
	ServerResult, SubscriptionFilter,
};
use tracing::{debug, info, warn};

use crate::http::Response;
use crate::http::sessionpersistence::{Encoder, MCPSession};
use crate::mcp;
use crate::mcp::mergestream::{MergeFn, Messages};
use crate::mcp::rbac::{CelExecWrapper, McpAuthorizationSet};
use crate::mcp::router::McpBackendGroup;
use crate::mcp::streamablehttp::{RequestProtocol, ServerSseMessage};
use crate::mcp::subscriptions::ResourceSubscription;
use crate::mcp::upstream::{IncomingRequestContext, UpstreamError};
use crate::mcp::{ClientError, FailureMode, MCPInfo, apps, mergestream, rbac, upstream};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::log::AsyncLog;
use crate::types::agent::{McpPrefixMode, McpServerOverrides, ResourceName};

const DELIMITER: &str = "_";

// Both futures are boxed on every MCP request that reaches them, so their size is allocated
// per call. A larger future usually means some value is now held across an await.
const GUARDRAILS_CALL_REQUEST_FUTURE_SIZE: usize = 4 * 1024;
const GENERIC_STREAM_FUTURE_SIZE: usize = 3 * 1024;

// Pagination state is carried by the client using the same base64/AES encoder as sessions.
// Encode a list of per-target cursors; absent targets are finished.
#[derive(serde::Serialize, serde::Deserialize)]
struct ListCursor {
	#[serde(rename = "t")]
	target_name: String,
	#[serde(rename = "c")]
	cursor: String,
}

fn empty_list_result(request: &ClientRequest) -> Option<fn() -> ServerResult> {
	Some(match request {
		ClientRequest::ListToolsRequest(_) => || ListToolsResult::default().into(),
		ClientRequest::ListPromptsRequest(_) => || ListPromptsResult::default().into(),
		ClientRequest::ListResourcesRequest(_) => || ListResourcesResult::default().into(),
		ClientRequest::ListResourceTemplatesRequest(_) => {
			|| ListResourceTemplatesResult::default().into()
		},
		ClientRequest::ListSkillsRequest(_) => || ListSkillsResult::default().into(),
		_ => return None,
	})
}

pub(super) fn list_params_mut(
	request: &mut ClientRequest,
) -> Option<&mut Option<PaginatedRequestParams>> {
	match request {
		ClientRequest::ListToolsRequest(r) => Some(&mut r.params),
		ClientRequest::ListSkillsRequest(r) => Some(&mut r.params),
		ClientRequest::ListPromptsRequest(r) => Some(&mut r.params),
		ClientRequest::ListResourcesRequest(r) => Some(&mut r.params),
		ClientRequest::ListResourceTemplatesRequest(r) => Some(&mut r.params),
		_ => None,
	}
}

fn list_next_cursor_mut(result: &mut ServerResult) -> Option<&mut Option<String>> {
	match result {
		ServerResult::ListToolsResult(r) => Some(&mut r.next_cursor),
		ServerResult::ListSkillsResult(r) => Some(&mut r.next_cursor),
		ServerResult::ListPromptsResult(r) => Some(&mut r.next_cursor),
		ServerResult::ListResourcesResult(r) => Some(&mut r.next_cursor),
		ServerResult::ListResourceTemplatesResult(r) => Some(&mut r.next_cursor),
		_ => None,
	}
}

fn resource_name(prefix_names: bool, target: &str, name: &str) -> String {
	if prefix_names {
		format!("{target}{DELIMITER}{name}")
	} else {
		name.to_string()
	}
}

fn duplicate_names<'a>(enabled: bool, names: impl Iterator<Item = &'a str>) -> HashSet<String> {
	if !enabled {
		return HashSet::new();
	}
	let duplicates = names
		.duplicates()
		.map(str::to_owned)
		.collect::<HashSet<_>>();
	if !duplicates.is_empty() {
		debug!(
			"dropping ambiguous MCP names served by multiple targets: {}",
			duplicates.iter().sorted().join(", ")
		);
	}
	duplicates
}

/// Split per-target list results and, when rejecting duplicates, drop names
/// served by more than one target.
fn per_target_deduped<T>(
	streams: Vec<(Strng, ServerResult)>,
	reject_duplicates: bool,
	extract: impl Fn(ServerResult) -> Result<Vec<T>, ClientError>,
	name: impl for<'a> Fn(&'a T) -> &'a str,
) -> Result<Vec<(Strng, Vec<T>)>, ClientError> {
	let per_target = streams
		.into_iter()
		.map(|(server_name, s)| Ok((server_name, extract(s)?)))
		.collect::<Result<Vec<_>, ClientError>>()?;
	let duplicates = duplicate_names(
		reject_duplicates,
		per_target
			.iter()
			.flat_map(|(_, items)| items.iter().map(&name)),
	);
	Ok(
		per_target
			.into_iter()
			.map(|(server_name, items)| {
				let items = items
					.into_iter()
					.filter(|item| !duplicates.contains(name(item)))
					.collect_vec();
				(server_name, items)
			})
			.collect_vec(),
	)
}

fn incompatible_upstream_result(method: &str) -> ClientError {
	ClientError::new(anyhow::anyhow!(
		"upstream returned a result incompatible with `{method}`"
	))
}

/// Returns the byte length of an RFC 3986 scheme prefix ending at `:`, if present.
///
/// MCP resource identifiers are URIs, which include hierarchical forms (`http://…`)
/// and opaque forms (`foo:bar`, `urn:uuid:…`). Multiplexing must accept both.
fn uri_scheme_prefix_len(uri: &str) -> Option<usize> {
	let bytes = uri.as_bytes();
	if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
		return None;
	}
	let mut i = 1;
	while i < bytes.len() {
		match bytes[i] {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'-' | b'.' => i += 1,
			b':' => return Some(i),
			_ => return None,
		}
	}
	None
}

fn resource_uri(default_target_name: Option<&String>, target: &str, uri: &str) -> String {
	if default_target_name.is_none() {
		// Apps UI resources must keep their ui:// scheme so hosts still
		// recognize them; the target is carried in the authority instead.
		if let Some(rewritten) = apps::encode_ui_uri(target, uri) {
			return rewritten;
		}
		// Keep the skill scheme and the path leading to SKILL.md intact for manifest
		// verification and relative references.
		if let Some(path) = uri.strip_prefix("skill://") {
			return format!("skill://{target}/{path}");
		}
		// Prefix with `service+` for multiplexing whenever the URI has a scheme.
		// e.g. "http://example.com" → "service+http://example.com"
		//      "memo:insights"      → "service+memo:insights"
		if uri_scheme_prefix_len(uri).is_some() {
			format!("{target}+{uri}")
		} else {
			// Scheme-less / relative references stay unchanged; validation handles rejects.
			uri.to_string()
		}
	} else {
		uri.to_string()
	}
}

pub(super) fn rewrite_resource_messages(
	default_target_name: Option<&String>,
	target: &str,
	mut message: ServerJsonRpcMessage,
) -> ServerJsonRpcMessage {
	if let ServerJsonRpcMessage::Notification(notification) = &mut message
		&& let ServerNotification::ResourceUpdatedNotification(resource_updated) =
			&mut notification.notification
	{
		resource_updated.params.uri = resource_uri(
			default_target_name,
			target,
			resource_updated.params.uri.as_str(),
		);
	}
	if let ServerJsonRpcMessage::Response(resp) = &mut message
		&& let ServerResult::ReadResourceResult(read) = &mut resp.result
	{
		for content in &mut read.contents {
			match content {
				rmcp::model::ResourceContents::TextResourceContents { uri, .. }
				| rmcp::model::ResourceContents::BlobResourceContents { uri, .. } => {
					*uri = resource_uri(default_target_name, target, uri);
				},
				_ => {},
			}
		}
	}
	message
}

/// Rewrites a skill's URIs for the client, keeping only the manifest files that
/// `allowed` accepts by their upstream URI.
fn rewrite_skill(
	default_target_name: Option<&String>,
	target: &str,
	skill: &mut rmcp::model::Skill,
	mut allowed: impl FnMut(&str) -> bool,
) {
	skill.uri = resource_uri(default_target_name, target, &skill.uri);
	if let rmcp::model::SkillResources::Files(resources) = &mut skill.resources {
		resources.retain_mut(|resource| {
			if !allowed(&resource.uri) {
				return false;
			}
			resource.uri = resource_uri(default_target_name, target, &resource.uri);
			true
		});
	}
}

// Namespaces a task id as `<target>+<task id>`, mirroring `resource_uri`.
fn task_id(default_target_name: Option<&String>, target: &str, task_id: &str) -> String {
	if default_target_name.is_none() {
		format!("{target}+{task_id}")
	} else {
		task_id.to_string()
	}
}

// Rewrites task ids in outbound results/notifications so they round-trip through `parse_task_id`.
pub(super) fn rewrite_task_messages(
	default_target_name: Option<&String>,
	target: &str,
	mut message: ServerJsonRpcMessage,
) -> ServerJsonRpcMessage {
	if let ServerJsonRpcMessage::Response(resp) = &mut message {
		match &mut resp.result {
			ServerResult::CreateTaskResult(r) => {
				r.task.task_id = task_id(default_target_name, target, &r.task.task_id);
			},
			ServerResult::GetTaskResult(r) => {
				r.task.task.task_id = task_id(default_target_name, target, &r.task.task.task_id);
			},
			_ => {},
		}
	}
	if let ServerJsonRpcMessage::Notification(notification) = &mut message
		&& let ServerNotification::TaskStatusNotification(tsn) = &mut notification.notification
	{
		tsn.params.task.task.task_id =
			task_id(default_target_name, target, &tsn.params.task.task.task_id);
	}
	message
}

// Reverse of `task_id`: splits `<target>+<task id>` into (target, task id).
pub(super) fn parse_task_id<'a>(
	upstreams: &'a upstream::UpstreamGroup,
	task_id: &str,
) -> Result<(&'a str, String), UpstreamError> {
	if let Some(default) = upstreams.default_target_name.as_ref() {
		Ok((default.as_str(), task_id.to_string()))
	} else {
		let plus_pos = task_id
			.find('+')
			.ok_or_else(|| UpstreamError::InvalidRequest("invalid task id".to_string()))?;
		let service_name = &task_id[..plus_pos];
		let original_id = &task_id[plus_pos + 1..];
		let validated_name = upstreams
			.get_name(service_name)
			.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown service {service_name}")))?;
		Ok((validated_name, original_id.to_string()))
	}
}

/// What kind of name is being resolved to a target (`prefixMode: never`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolveKind {
	Tool,
	Prompt,
}

impl ResolveKind {
	fn as_str(&self) -> &'static str {
		match self {
			ResolveKind::Tool => "tool",
			ResolveKind::Prompt => "prompt",
		}
	}

	fn list_request(
		&self,
		cursor: Option<String>,
		meta: Option<&RequestMetaObject>,
	) -> ClientRequest {
		let params = cursor.map(|c| PaginatedRequestParams::default().with_cursor(Some(c)));
		// Propagate the original client request's `_meta` onto the resolve request so
		// modern (2026-07-28) upstreams that require the per-request envelope accept it.
		let mut extensions = Extensions::new();
		if let Some(m) = meta {
			extensions.insert(m.clone());
		}
		match self {
			ResolveKind::Tool => ClientRequest::ListToolsRequest(rmcp::model::ListToolsRequest {
				params,
				extensions,
				..Default::default()
			}),
			ResolveKind::Prompt => ClientRequest::ListPromptsRequest(rmcp::model::ListPromptsRequest {
				params,
				extensions,
				..Default::default()
			}),
		}
	}

	fn next_cursor(&self, result: &ServerResult) -> Option<String> {
		match (self, result) {
			(ResolveKind::Tool, ServerResult::ListToolsResult(r)) => r.next_cursor.clone(),
			(ResolveKind::Prompt, ServerResult::ListPromptsResult(r)) => r.next_cursor.clone(),
			_ => None,
		}
	}

	fn contains_name(&self, result: &ServerResult, name: &str) -> bool {
		match (self, result) {
			(ResolveKind::Tool, ServerResult::ListToolsResult(r)) => {
				r.tools.iter().any(|t| t.name == name)
			},
			(ResolveKind::Prompt, ServerResult::ListPromptsResult(r)) => {
				r.prompts.iter().any(|p| p.name == name)
			},
			_ => false,
		}
	}
}

/// Parsed routing state for a downstream-facing server-initiated request id.
#[derive(Debug, Clone)]
pub(crate) struct ServerRequestRoute {
	upstream: Strng,
	original_id: RequestId,
}

#[derive(Debug, Clone)]
pub struct Relay {
	pub(crate) upstreams: Arc<upstream::UpstreamGroup>,
	pub policies: McpAuthorizationSet,
	pub(crate) mcp_guardrails: Option<Arc<crate::mcp::guardrails::McpGuardrails>>,
	pub(crate) policy_client: PolicyClient,
	pub(crate) backend_id: Option<ResourceName>,
}

pub struct RelayInputs {
	pub backend_id: ResourceName,
	pub backend: McpBackendGroup,
	pub policies: McpAuthorizationSet,
	pub mcp_guardrails: Option<Arc<crate::mcp::guardrails::McpGuardrails>>,
	pub client: PolicyClient,
}

impl RelayInputs {
	/// Builds the relay for a request. Targets, clients, and policies always come from these
	/// inputs; `prev`, the session's existing relay, only supplies upstream connection state.
	pub fn build(
		self,
		ctx: &upstream::IncomingRequestContext,
		prev: Option<&Relay>,
	) -> Result<Relay, mcp::Error> {
		let client = PolicyClient::new(self.client.inputs.clone());
		Ok(Relay {
			upstreams: Arc::new(upstream::UpstreamGroup::new_for_request(
				client.clone(),
				self.backend,
				ctx,
				prev.map(|p| p.upstreams.as_ref()),
			)?),
			policies: self.policies,
			mcp_guardrails: self.mcp_guardrails,
			policy_client: client,
			backend_id: Some(self.backend_id),
		})
	}
}

impl Relay {
	#[cfg(test)]
	pub fn new_for_request(
		backend: McpBackendGroup,
		policies: McpAuthorizationSet,
		client: PolicyClient,
		ctx: &upstream::IncomingRequestContext,
	) -> Result<Self, mcp::Error> {
		RelayInputs {
			backend_id: ResourceName::new("test".into(), "".into()),
			backend,
			policies,
			mcp_guardrails: None,
			client,
		}
		.build(ctx, None)
	}

	fn rewrite_outbound_server_messages(
		&self,
		target: &str,
		stream: Messages,
		cel: CelExecWrapper,
	) -> Messages {
		let target = target.to_string();
		let default_target_name = self.upstreams.default_target_name.clone();
		let policies = self.policies.clone();
		let list_cache = self.upstreams.list_cache(&target).cloned();
		stream.map_server_messages(move |message| {
			if let Some(list_cache) = &list_cache {
				list_cache.observe(&message);
			}
			let message = rewrite_resource_messages(default_target_name.as_ref(), &target, message);
			let mut message = rewrite_task_messages(default_target_name.as_ref(), &target, message);
			if let ServerJsonRpcMessage::Response(resp) = &mut message
				&& let ServerResult::GetSkillResult(get) = &mut resp.result
			{
				rewrite_skill(
					default_target_name.as_ref(),
					&target,
					&mut get.skill,
					|uri| {
						policies.validate(
							&rbac::ResourceType::Resource(rbac::ResourceId::new(target.clone(), uri.to_string())),
							&crate::mcp::guardrails::methods::SKILLS_GET,
							&cel,
						)
					},
				);
			}

			let mut resource_allowed = |uri: &str| {
				// rewrite_tool_list_ui_meta extracts app URIs from tool metadata, apply RBAC against
				// these UI resources
				policies.validate(
					&rbac::ResourceType::Resource(rbac::ResourceId::new(target.clone(), uri.to_string())),
					// rewrite_tool_list_ui_meta only ever invokes this closure when the message it's
					// rewriting is itself a ListToolsResult, so this check only ever fires for a
					// tools/list response's embedded UI resource URIs.
					&crate::mcp::guardrails::methods::TOOLS_LIST,
					&cel,
				)
			};
			apps::rewrite_tool_list_ui_meta(
				default_target_name.is_none(),
				&target,
				&mut resource_allowed,
				message,
			)
		})
	}

	/// Whether names carry no routing information (`prefixMode: never`), so the
	/// owning target can only be found by listing upstreams.
	pub fn needs_resolution(&self) -> bool {
		self.upstreams.is_multiplexing && self.upstreams.prefix_mode == McpPrefixMode::Never
	}

	/// Whether tool/prompt names are exposed to clients with a target prefix.
	fn prefix_names(&self) -> bool {
		self.upstreams.default_target_name.is_none() && !self.needs_resolution()
	}

	pub fn parse_resource_name<'a, 'b: 'a>(
		&'a self,
		res: &'b str,
	) -> Result<(&'a str, &'b str), UpstreamError> {
		if let Some(default) = self.upstreams.default_target_name.as_ref() {
			Ok((default.as_str(), res))
		} else {
			let (target, name) = res
				.split_once(DELIMITER)
				.ok_or(UpstreamError::InvalidRequest(
					"invalid resource name".to_string(),
				))?;
			let target = self
				.upstreams
				.get_name(target)
				.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown service {target}")))?;
			Ok((target, name))
		}
	}

	/// Find the target for an unprefixed name from the corresponding list response.
	pub async fn resolve_resource_name<'a, 'b: 'a>(
		&'a self,
		kind: ResolveKind,
		res: &'b str,
		ctx: &IncomingRequestContext,
		meta: Option<&RequestMetaObject>,
	) -> Result<(Cow<'a, str>, &'b str), UpstreamError> {
		if self.needs_resolution() {
			let target = self.resolve_unprefixed(kind, res, ctx, meta).await?;
			return Ok((Cow::Owned(target.to_string()), res));
		}
		let (target, name) = self.parse_resource_name(res)?;
		Ok((Cow::Borrowed(target), name))
	}

	/// Find the single target serving the unprefixed `name` by listing every
	/// target at call time.
	async fn resolve_unprefixed(
		&self,
		kind: ResolveKind,
		name: &str,
		ctx: &IncomingRequestContext,
		meta: Option<&RequestMetaObject>,
	) -> Result<Strng, UpstreamError> {
		let futs: Vec<_> = self
			.upstreams
			.iter_named()
			.map(|(target, con)| async move {
				let res = Self::serves_name(
					&self.upstreams,
					target.as_str(),
					&con,
					kind,
					name,
					ctx,
					meta,
				)
				.await;
				(target, res)
			})
			.collect();

		let mut owner = None;
		for (target, res) in futures::future::join_all(futs).await {
			match res {
				Ok(true) => {
					if owner.is_some() {
						return Err(UpstreamError::InvalidRequest(format!(
							"{} {name} is served by multiple targets",
							kind.as_str()
						)));
					}
					owner = Some(target);
				},
				Ok(false) => {},
				Err(e) => {
					if self.upstreams.failure_mode == FailureMode::FailOpen
						&& !e.is_client_bearer_token_rejection()
					{
						warn!(
							"upstream '{target}' failed while resolving {} '{name}', skipping: {e}",
							kind.as_str()
						);
					} else {
						return Err(e);
					}
				},
			}
		}

		owner.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown {} {name}", kind.as_str())))
	}

	/// Page through one target's `kind` list until `name` is found or the pages
	/// run out. `Ok(false)` includes targets that don't support the list method.
	async fn serves_name(
		upstreams: &upstream::UpstreamGroup,
		target_name: &str,
		con: &upstream::Upstream,
		kind: ResolveKind,
		name: &str,
		ctx: &IncomingRequestContext,
		meta: Option<&RequestMetaObject>,
	) -> Result<bool, UpstreamError> {
		// Gateway-generated ids: reusing the client's id here would make the upstream
		// see it twice (list probe, then the forwarded call) in one session.
		static RESOLVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
		// Bounds paging against upstreams that return cursors forever.
		const MAX_LIST_PAGES: usize = 64;
		let mut cursor = None;
		for _ in 0..MAX_LIST_PAGES {
			let seq = RESOLVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
			let req = JsonRpcRequest::new(
				RequestId::String(format!("agw-resolve-{seq}").into()),
				kind.list_request(cursor, meta),
			);
			let Some(result) =
				Self::first_response(upstreams.stream(target_name, con, req, ctx).await?).await?
			else {
				return Ok(false);
			};
			if !matches!(
				(kind, &result),
				(ResolveKind::Tool, ServerResult::ListToolsResult(_))
					| (ResolveKind::Prompt, ServerResult::ListPromptsResult(_))
			) {
				return Err(UpstreamError::Unavailable(format!(
					"upstream returned a result incompatible with `{}`",
					match kind {
						ResolveKind::Tool => "tools/list",
						ResolveKind::Prompt => "prompts/list",
					}
				)));
			}
			if kind.contains_name(&result, name) {
				return Ok(true);
			}
			cursor = kind.next_cursor(&result);
			if cursor.is_none() {
				return Ok(false);
			}
		}
		Err(UpstreamError::Unavailable(format!(
			"exceeded {MAX_LIST_PAGES} pages listing {}s",
			kind.as_str()
		)))
	}

	/// Consume a response stream until the first result, error data, or end.
	/// `Ok(None)` means the target rejected the list method as unsupported.
	async fn first_response(stream: Messages) -> Result<Option<ServerResult>, UpstreamError> {
		let mut stream = std::pin::pin!(stream);
		while let Some(msg) = stream.next().await {
			match msg {
				Ok(ServerJsonRpcMessage::Response(resp)) => return Ok(Some(resp.result)),
				Ok(ServerJsonRpcMessage::Error(err)) => {
					if err.error.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND {
						return Ok(None);
					}
					return Err(UpstreamError::Unavailable(err.error.message.to_string()));
				},
				Ok(_) => {},
				Err(e) => return Err(e.into()),
			}
		}
		Err(UpstreamError::Recv)
	}

	/// Reverse of `resource_uri`: extracts the service name and original URI from a
	/// multiplexed URI of the form `service+<original-uri>` (hierarchical or opaque),
	/// `ui://service+rest` for Apps UI resources, or `skill://service/rest` for skill files.
	pub fn parse_resource_uri<'a>(&'a self, uri: &str) -> Result<(&'a str, String), UpstreamError> {
		if let Some(default) = self.upstreams.default_target_name.as_ref() {
			Ok((default.as_str(), uri.to_string()))
		} else if let Some(path) = uri.strip_prefix("skill://") {
			let invalid = || UpstreamError::InvalidRequest("invalid resource URI".to_string());
			let (target, path) = path.split_once('/').ok_or_else(invalid)?;
			if path.is_empty() {
				return Err(invalid());
			}
			let validated_name = self
				.upstreams
				.get_name(target)
				.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown service {target}")))?;
			Ok((validated_name, format!("skill://{path}")))
		} else if apps::is_ui_uri(uri) {
			let (service_name, original_uri) = apps::decode_ui_uri(uri)
				.ok_or_else(|| UpstreamError::InvalidRequest("invalid resource URI".to_string()))?;
			let validated_name = self
				.upstreams
				.get_name(service_name)
				.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown service {service_name}")))?;
			Ok((validated_name, original_uri))
		} else {
			// URI format: "service+<original-uri>" where original-uri is any absolute URI
			let plus_pos = uri
				.find('+')
				.ok_or_else(|| UpstreamError::InvalidRequest("invalid resource URI".to_string()))?;
			let service_name = &uri[..plus_pos];
			let original_uri = &uri[plus_pos + 1..];
			// ui:// resources use the ui://service+rest namespace exclusively
			if apps::is_ui_uri(original_uri) {
				return Err(UpstreamError::InvalidRequest(
					"invalid resource URI".to_string(),
				));
			}
			// Validate that the extracted service name corresponds to a known upstream
			let validated_name = self
				.upstreams
				.get_name(service_name)
				.ok_or_else(|| UpstreamError::InvalidRequest(format!("unknown service {service_name}")))?;
			Ok((validated_name, original_uri.to_string()))
		}
	}

	pub fn get_sessions(&self) -> Option<Vec<MCPSession>> {
		let mut sessions = Vec::with_capacity(self.upstreams.size());
		for (_, us) in self.upstreams.iter_named() {
			sessions.push(us.get_session_state()?);
		}
		Some(sessions)
	}

	pub fn set_sessions(&self, sessions: Vec<MCPSession>) -> anyhow::Result<()> {
		if sessions.iter().all(|session| session.target_name.is_none()) {
			if sessions.len() != self.upstreams.size() {
				anyhow::bail!(
					"session count {} did not match initialized upstreams {}",
					sessions.len(),
					self.upstreams.size()
				);
			}
			for ((_, us), session) in self.upstreams.iter_named().zip(sessions) {
				us.set_session_id(session.session.as_deref(), session.backend);
			}
			return Ok(());
		}

		if sessions.iter().any(|session| session.target_name.is_none()) {
			anyhow::bail!("mixed keyed and unkeyed MCP session state is unsupported");
		}

		// Target-keyed resume is intentionally strict: if the initialized target set changed,
		// failing the resume is safer than binding persisted session state to the wrong target.
		let mut by_target = HashMap::with_capacity(sessions.len());
		for session in sessions {
			let target_name = session
				.target_name
				.clone()
				.expect("checked all sessions are target-keyed above");
			if by_target.insert(target_name.clone(), session).is_some() {
				anyhow::bail!("duplicate persisted session for target {target_name}");
			}
		}

		if by_target.len() != self.upstreams.size() {
			anyhow::bail!(
				"persisted target count {} did not match initialized upstreams {}",
				by_target.len(),
				self.upstreams.size()
			);
		}

		for (target_name, us) in self.upstreams.iter_named() {
			let session = by_target
				.remove(target_name.as_str())
				.ok_or_else(|| anyhow::anyhow!("missing persisted session for target {target_name}"))?;
			us.set_session_id(session.session.as_deref(), session.backend);
		}
		Ok(())
	}
	pub fn is_multiplexing(&self) -> bool {
		self.upstreams.is_multiplexing
	}

	fn build_guardrails_ctx(
		&self,
		r: &JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
		backends: Vec<String>,
	) -> Option<GuardrailsCtx> {
		let ext = self.mcp_guardrails.as_ref()?;
		let method = r.request.method().to_string();
		if !ext.runs_response(&method) {
			// we only need an GuardrailsCtx for response-phase guardrails hooks
			return None;
		}
		Some(GuardrailsCtx {
			ext: ext.clone(),
			method,
			backends,
			client: self.policy_client.clone(),
			req_ctx: Arc::new(ctx.clone()),
		})
	}

	pub(crate) async fn run_guardrails_call_request<
		P: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug + Send + Sync,
	>(
		&self,
		ext_ctx: &mut crate::mcp::guardrails::CallRequestCtx<'_, P>,
		ctx: &mut IncomingRequestContext,
	) -> Result<Option<P>, UpstreamError> {
		use crate::mcp::guardrails::Outcome;
		let Some(ext) = self.mcp_guardrails.as_ref() else {
			return Ok(None);
		};
		let method = ext_ctx.method;
		match crate::mcp::guardrails::run_call_request::<P>(ext, ext_ctx, ctx, &self.policy_client)
			.await
		{
			Outcome::Pass => Ok(None),
			Outcome::Mutated(p) => {
				tracing::debug!(method, "mcpGuardrails: request mutated");
				Ok(Some(p))
			},
			Outcome::Reject(rej) => {
				tracing::debug!(
					method,
					code = rej.code.0,
					message = %rej.message,
					"mcpGuardrails: request rejected",
				);
				Err(UpstreamError::McpGuardrails {
					rej,
					was_tool_call: method == CallToolRequestMethod::VALUE,
					downstream_modern: ctx_downstream_modern(ctx),
				})
			},
		}
	}

	pub(crate) async fn maybe_run_guardrails_call_request<P>(
		&self,
		backend: &str,
		method: &str,
		params: &mut P,
		extensions: &mut Extensions,
		ctx: &mut IncomingRequestContext,
	) -> Result<(), UpstreamError>
	where
		P: mcp::guardrails::GuardrailParams,
	{
		let Some(ext) = self.mcp_guardrails.as_ref() else {
			return Ok(());
		};
		// Skip the (potentially expensive) params serialization when this method
		// has no request-phase hook configured.
		if !ext.runs_request(method) {
			return Ok(());
		}
		let backends = [backend.to_string()];
		// rmcp extracts wire params._meta into extensions. Move it back while the
		// processors inspect/rewrite params, then restore its canonical location.
		// TODO maybe it should be mcp.meta, that way transform only touches it if it cares
		if let Some(meta) = extensions.remove::<RequestMetaObject>() {
			if let Some(params_meta) = params.meta_mut().as_mut() {
				params_meta.0.0.extend(meta.0.0);
			} else {
				params.set_meta(meta);
			}
		}
		let outcome = self
			.run_guardrails_call_request::<P>(
				&mut crate::mcp::guardrails::CallRequestCtx {
					backends: &backends,
					method,
					body: mcp::guardrails::MCPBody::new(Some(&*params)),
				},
				ctx,
			)
			.await;
		let outcome = match outcome {
			Ok(Some(p)) => {
				*params = p;
				Ok(())
			},
			Ok(None) => Ok(()),
			Err(e) => Err(e),
		};
		if let Some(meta) = params.meta_mut().take() {
			extensions.insert(meta);
		}
		outcome
	}

	pub fn merge_tools(&self) -> Box<MergeFn> {
		let policies = self.policies.clone();
		let prefix_names = self.prefix_names();
		let reject_duplicates = self.needs_resolution();
		Box::new(move |streams, cel| {
			let per_target = per_target_deduped(
				streams,
				reject_duplicates,
				|s| match s {
					ServerResult::ListToolsResult(ltr) => Ok(ltr.tools),
					_ => Err(incompatible_upstream_result("tools/list")),
				},
				|tool| tool.name.as_ref(),
			)?;
			let tools = per_target
				.into_iter()
				.flat_map(|(server_name, tools)| {
					tools
						.into_iter()
						// Apply authorization policies, filtering tools that are not allowed.
						.filter(|t| {
							policies.validate(
								&rbac::ResourceType::Tool(rbac::ResourceId::new(
									server_name.to_string(),
									t.name.to_string(),
								)),
								&crate::mcp::guardrails::methods::TOOLS_LIST,
								cel,
							)
						})
						// Rename to handle multiplexing
						.map(|mut t| {
							t.name = Cow::Owned(resource_name(prefix_names, server_name.as_str(), &t.name));
							t
						})
						.collect_vec()
				})
				.collect_vec();
			Ok(
				ListToolsResult {
					tools,
					..Default::default()
				}
				.with_ttl_ms(0)
				.with_cache_scope(CacheScope::Private)
				.into(),
			)
		})
	}

	pub fn merge_initialize(&self, pv: ProtocolVersion, multiplexing: bool) -> Box<MergeFn> {
		// Only pre-2026-07-28 clients send `initialize`. They receive change notifications
		// (list_changed, resources/updated) on the session's GET stream, which only exists when the
		// backend is stateful. Compare `merge_discover`, where `stateful` does not apply.
		let stateful = self.upstreams.stateful();
		let upstreams = self.upstreams.clone();
		Box::new(move |s, _cel| {
			if !multiplexing {
				// Happy case: we can forward everything
				let Some((name, result)) = s.into_iter().next() else {
					return Err(incompatible_upstream_result("initialize"));
				};
				let ServerResult::InitializeResult(mut ir) = result else {
					return Err(incompatible_upstream_result("initialize"));
				};
				upstreams.record_extensions(name.as_str(), ir.capabilities.extensions.as_ref());
				if !stateful {
					let caps = &mut ir.capabilities;
					if let Some(c) = caps.tools.as_mut() {
						c.list_changed = None;
					}
					if let Some(c) = caps.prompts.as_mut() {
						c.list_changed = None;
					}
					if let Some(c) = caps.resources.as_mut() {
						c.list_changed = None;
						c.subscribe = None;
					}
				}
				return Ok(ir.into());
			}

			// Multiplexing is more complex. We need to find the lowest protocol version
			// that all servers support and merge instructions from all upstreams.
			let mut lowest_version = pv;
			let mut upstream_instructions: Vec<(String, String)> = Vec::new();
			let mut notifications = UpstreamNotifications::default();

			for (server_name, v) in s {
				let ServerResult::InitializeResult(r) = v else {
					return Err(incompatible_upstream_result("initialize"));
				};
				upstreams.record_extensions(server_name.as_str(), r.capabilities.extensions.as_ref());
				// Stateless: no GET stream to deliver notifications on, so advertise none.
				if stateful {
					notifications.add(&r.capabilities);
				}
				if r.protocol_version.to_string() < lowest_version.to_string() {
					lowest_version = r.protocol_version;
				}
				if let Some(instructions) = r.instructions
					&& !instructions.is_empty()
				{
					upstream_instructions.push((server_name.to_string(), instructions));
				}
			}

			Ok(
				Self::get_info(
					lowest_version,
					notifications,
					upstream_instructions,
					upstreams.merged_extensions(&HashMap::new()),
					upstreams.server_overrides(),
				)
				.into(),
			)
		})
	}

	pub fn merge_discover(&self, multiplexing: bool) -> Box<MergeFn> {
		let upstreams = self.upstreams.clone();
		Box::new(move |s, _cel| {
			// Single server: forward the upstream's advertised versions untouched. The gateway
			// does no version translation, so an old-only upstream must surface as-is and let
			// the client fall back to `initialize`. Multiplexed: advertise the intersection.
			if !multiplexing {
				let Some((_, result)) = s.into_iter().next() else {
					return Err(incompatible_upstream_result("server/discover"));
				};
				let ServerResult::DiscoverResult(dr) = result else {
					return Err(incompatible_upstream_result("server/discover"));
				};
				// Cache hints describe the gateway's presented server, not the upstream.
				// Gateway routing/backend config can change without client invalidation.
				return Ok(
					dr.with_ttl_ms(0)
						.with_cache_scope(CacheScope::Private)
						.into(),
				);
			}

			let mut upstream_instructions: Vec<(String, String)> = Vec::new();
			let mut supported_versions = ProtocolVersion::KNOWN_VERSIONS.to_vec();
			let mut upstream_extensions: HashMap<Strng, ExtensionCapabilities> = HashMap::new();
			let mut notifications = UpstreamNotifications::default();
			for (server_name, v) in s {
				let ServerResult::DiscoverResult(mut r) = v else {
					return Err(incompatible_upstream_result("server/discover"));
				};
				// Only 2026-07-28+ clients send `server/discover`. They receive change notifications on
				// a `subscriptions/listen` stream, which needs no session, so unlike `merge_initialize`
				// this ignores the backend's `stateful` setting.
				notifications.add(&r.capabilities);
				if let Some(ext) = r.capabilities.extensions.take()
					&& !ext.is_empty()
				{
					upstream_extensions.insert(server_name.clone(), ext);
				}
				supported_versions.retain(|version| r.supported_versions.contains(version));
				if let Some(instructions) = r.instructions
					&& !instructions.is_empty()
				{
					upstream_instructions.push((server_name.to_string(), instructions));
				}
			}

			let mut discover = Self::get_discovery(
				notifications,
				upstream_instructions,
				upstreams.merged_extensions(&upstream_extensions),
				upstreams.server_overrides(),
			);
			discover.supported_versions = supported_versions;
			Ok(discover.into())
		})
	}

	pub fn merge_prompts(&self) -> Box<MergeFn> {
		let policies = self.policies.clone();
		let prefix_names = self.prefix_names();
		let reject_duplicates = self.needs_resolution();
		Box::new(move |streams, cel| {
			let per_target = per_target_deduped(
				streams,
				reject_duplicates,
				|s| match s {
					ServerResult::ListPromptsResult(lpr) => Ok(lpr.prompts),
					_ => Err(incompatible_upstream_result("prompts/list")),
				},
				|prompt| prompt.name.as_str(),
			)?;
			let prompts = per_target
				.into_iter()
				.flat_map(|(server_name, prompts)| {
					prompts
						.into_iter()
						.filter(|p| {
							policies.validate(
								&rbac::ResourceType::Prompt(rbac::ResourceId::new(
									server_name.to_string(),
									p.name.to_string(),
								)),
								&crate::mcp::guardrails::methods::PROMPTS_LIST,
								cel,
							)
						})
						.map(|mut p| {
							p.name = resource_name(prefix_names, server_name.as_str(), &p.name);
							p
						})
						.collect_vec()
				})
				.collect_vec();
			Ok(
				ListPromptsResult {
					prompts,
					..Default::default()
				}
				.with_ttl_ms(0)
				.with_cache_scope(CacheScope::Private)
				.into(),
			)
		})
	}

	pub fn merge_skills(&self) -> Box<MergeFn> {
		let policies = self.policies.clone();
		let multiplex = self.is_multiplexing();
		let default_target_name = self.upstreams.default_target_name.clone();
		Box::new(move |streams, cel| {
			let mut merged = ListSkillsResult::default();
			for (server_name, result) in streams {
				let ServerResult::ListSkillsResult(mut list) = result else {
					return Err(incompatible_upstream_result(ListSkillsRequestMethod::VALUE));
				};
				if !multiplex {
					merged.meta = list.meta.take();
					merged.result_type = list.result_type;
				}
				// Authorize against the originating target and the upstream's URI.
				merged
					.skills
					.extend(list.skills.into_iter().filter_map(|mut skill| {
						policies
							.validate(
								&rbac::ResourceType::Resource(rbac::ResourceId::new(
									server_name.to_string(),
									skill.uri.clone(),
								)),
								&crate::mcp::guardrails::methods::SKILLS_LIST,
								cel,
							)
							.then(|| {
								rewrite_skill(
									default_target_name.as_ref(),
									server_name.as_str(),
									&mut skill,
									|uri| {
										policies.validate(
											&rbac::ResourceType::Resource(rbac::ResourceId::new(
												server_name.to_string(),
												uri.to_string(),
											)),
											&crate::mcp::guardrails::methods::SKILLS_LIST,
											cel,
										)
									},
								);
								skill
							})
					}));
			}
			Ok(merged.into())
		})
	}

	pub fn merge_resources(&self) -> Box<MergeFn> {
		let policies = self.policies.clone();
		let default_target_name = self.upstreams.default_target_name.clone();
		Box::new(move |streams, cel| {
			let resources = streams
				.into_iter()
				.map(|(server_name, s)| {
					let resources = match s {
						ServerResult::ListResourcesResult(lrr) => lrr.resources,
						_ => return Err(incompatible_upstream_result("resources/list")),
					};
					Ok(
						resources
							.into_iter()
							.filter(|r| {
								policies.validate(
									&rbac::ResourceType::Resource(rbac::ResourceId::new(
										server_name.to_string(),
										r.uri.to_string(),
									)),
									&crate::mcp::guardrails::methods::RESOURCES_LIST,
									cel,
								)
							})
							// Prefix URI with service name when multiplexing to avoid conflicts
							.map(|mut r| {
								r.uri = resource_uri(default_target_name.as_ref(), server_name.as_str(), &r.uri);
								r
							})
							.collect_vec(),
					)
				})
				.collect::<Result<Vec<Vec<_>>, ClientError>>()?
				.into_iter()
				.flatten()
				.collect_vec();
			Ok(
				ListResourcesResult {
					resources,
					..Default::default()
				}
				.with_ttl_ms(0)
				.with_cache_scope(CacheScope::Private)
				.into(),
			)
		})
	}
	pub fn merge_resource_templates(&self) -> Box<MergeFn> {
		let policies = self.policies.clone();
		let default_target_name = self.upstreams.default_target_name.clone();
		Box::new(move |streams, cel| {
			let resource_templates = streams
				.into_iter()
				.map(|(server_name, s)| {
					let resource_templates = match s {
						ServerResult::ListResourceTemplatesResult(lrr) => lrr.resource_templates,
						_ => return Err(incompatible_upstream_result("resources/templates/list")),
					};
					Ok(
						resource_templates
							.into_iter()
							.filter(|rt| {
								policies.validate(
									&rbac::ResourceType::Resource(rbac::ResourceId::new(
										server_name.to_string(),
										rt.uri_template.to_string(),
									)),
									&crate::mcp::guardrails::methods::RESOURCES_TEMPLATES_LIST,
									cel,
								)
							})
							// Prefix uri_template with service name when multiplexing
							.map(|mut rt| {
								rt.uri_template = resource_uri(
									default_target_name.as_ref(),
									server_name.as_str(),
									&rt.uri_template,
								);
								rt
							})
							.collect_vec(),
					)
				})
				.collect::<Result<Vec<Vec<_>>, ClientError>>()?
				.into_iter()
				.flatten()
				.collect_vec();
			Ok(
				ListResourceTemplatesResult {
					resource_templates,
					..Default::default()
				}
				.with_ttl_ms(0)
				.with_cache_scope(CacheScope::Private)
				.into(),
			)
		})
	}
	pub fn merge_empty(&self) -> Box<MergeFn> {
		Box::new(move |results, _cel| {
			if results
				.iter()
				.any(|(_, result)| !matches!(result, ServerResult::EmptyResult(_)))
			{
				return Err(incompatible_upstream_result("empty-result method"));
			}
			Ok(rmcp::model::ServerResult::empty(()))
		})
	}

	/// Opens the upstream streams shared by `subscriptions/listen` and request fanout.
	/// The request-phase mcpGuardrails hook runs once over the shared context before
	/// any upstream is contacted.
	async fn fanout_open_streams(
		&self,
		r: &JsonRpcRequest<ClientRequest>,
		ctx: &mut IncomingRequestContext,
		target_names: Option<Vec<String>>,
		request_for_target: impl Fn(&str, &JsonRpcRequest<ClientRequest>) -> JsonRpcRequest<ClientRequest>,
	) -> Result<(Vec<(Strng, Messages)>, Option<Vec<String>>), UpstreamError> {
		// A discovery rejection means "legacy protocol", not "upstream unavailable".
		// Surface it even in FailOpen so probe clients can fall back to initialize.
		// A listen rejection means the upstream offers no notifications; listen setup skips it.
		let fail_on_method_rejection = matches!(
			&r.request,
			ClientRequest::DiscoverRequest(_) | ClientRequest::SubscriptionsListenRequest(_)
		);
		let unsupported_list_result = self
			.is_multiplexing()
			.then(|| empty_list_result(&r.request))
			.flatten();
		let selected_upstreams = self
			.upstreams
			.iter_named()
			.filter(|(name, _)| {
				target_names
					.as_ref()
					.is_none_or(|targets| targets.iter().any(|target| target == name.as_str()))
			})
			.collect::<Vec<_>>();
		if selected_upstreams.is_empty() && !self.upstreams.all_targets_conditioned_out() {
			return Err(UpstreamError::Unavailable(
				"no upstreams available".to_string(),
			));
		}

		// The fanout-wide mcpGuardrails hook receives every selected backend.
		let service_names = self.mcp_guardrails.as_ref().map(|_| {
			selected_upstreams
				.iter()
				.map(|(n, _)| n.to_string())
				.collect::<Vec<_>>()
		});

		// params is None because fanout has no single request body to rewrite.
		if let Some(ext) = self.mcp_guardrails.as_ref() {
			let outcome = Box::pin(
				crate::mcp::guardrails::run_call_request::<serde_json::Value>(
					ext,
					&mut crate::mcp::guardrails::CallRequestCtx {
						backends: service_names.as_deref().unwrap_or_default(),
						method: r.request.method(),
						body: mcp::guardrails::MCPBody::new(None).with_meta(r.request.get_meta()),
					},
					ctx,
					&self.policy_client,
				)
				.assert_size::<{ GUARDRAILS_CALL_REQUEST_FUTURE_SIZE }>(),
			)
			.await;
			if let crate::mcp::guardrails::Outcome::Reject(rej) = outcome {
				return Err(UpstreamError::McpGuardrails {
					rej,
					was_tool_call: r.request.method() == CallToolRequestMethod::VALUE,
					downstream_modern: ctx_downstream_modern(ctx),
				});
			}
		}

		let futs: Vec<_> = selected_upstreams
			.into_iter()
			.map(|(name, con)| {
				let r = request_for_target(name.as_str(), r);
				let ctx = &*ctx;
				async move {
					let id = r.id.clone();
					let mut result = self.upstreams.stream(name.as_str(), &con, r, ctx).await;
					if let Some(empty) = unsupported_list_result {
						// An unsupporting target contributes an empty page. Preserve unrelated
						// HTTP 404s, including a legacy upstream losing its session.
						result = match result {
							Err(UpstreamError::InvalidMethod(_)) => Ok(Messages::from_result(id, empty())),
							Err(UpstreamError::Http(ClientError::Status(mut response)))
								if response.status() == StatusCode::NOT_FOUND =>
							{
								if let Ok(agent_http::BodyInspection::Complete(body)) =
									Box::pin(crate::http::inspect_response_body(&mut response)).await
									&& let Ok(ServerJsonRpcMessage::Error(error)) = serde_json::from_slice(&body)
									&& error.id.as_ref() == Some(&id)
									&& error.error.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND
								{
									Ok(Messages::from_result(id, empty()))
								} else {
									Err(UpstreamError::Http(ClientError::Status(response)))
								}
							},
							Ok(stream) => Ok(stream.map_server_messages(move |message| match message {
								ServerJsonRpcMessage::Error(error)
									if error.id.as_ref() == Some(&id)
										&& error.error.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND =>
								{
									ServerJsonRpcMessage::response(empty(), id.clone())
								},
								other => other,
							})),
							other => other,
						};
					}
					(name, result)
				}
			})
			.collect();
		let fut_results = futures::future::join_all(futs).await;

		let mut streams = Vec::new();
		let mut last_error = None;
		for (name, result) in fut_results {
			match result {
				Ok(s) => streams.push((name, s)),
				Err(e) => {
					let method_rejection = fail_on_method_rejection
						&& match &e {
							UpstreamError::InvalidMethod(_) => true,
							UpstreamError::Http(ClientError::Status(response)) => matches!(
								response.status(),
								StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
							),
							_ => false,
						};
					if method_rejection {
						streams.push((
							name,
							Messages::from(ServerJsonRpcMessage::error(
								ErrorData::new(
									rmcp::model::ErrorCode::METHOD_NOT_FOUND,
									r.request.method().to_string(),
									None,
								),
								Some(r.id.clone()),
							)),
						));
						continue;
					}
					// Credential rejections must reach the client even when unavailable targets are skipped.
					if self.upstreams.failure_mode == FailureMode::FailOpen
						&& !e.is_client_bearer_token_rejection()
					{
						warn!("upstream '{}' failed during fanout, skipping: {}", name, e);
						last_error = Some(e);
					} else {
						return Err(e);
					}
				},
			}
		}
		if streams.is_empty() && !self.upstreams.all_targets_conditioned_out() {
			// Request fanout has no transport fallback or generic synthetic success.
			return Err(
				last_error
					.unwrap_or_else(|| UpstreamError::Unavailable("no upstreams available".to_string())),
			);
		}
		Ok((streams, service_names))
	}

	/// Handles `subscriptions/listen` with an ACK derived from every selected upstream.
	///
	/// `client_filter` keeps service+ URIs for the downstream ACK. `resource_subs` carries the
	/// owning target and rewritten upstream URI for each of them.
	pub async fn send_subscriptions_listen(
		&self,
		r: JsonRpcRequest<ClientRequest>,
		mut ctx: IncomingRequestContext,
		client_filter: SubscriptionFilter,
		resource_subs: Vec<ResourceSubscription>,
	) -> Result<Response, UpstreamError> {
		use futures_util::StreamExt;

		use super::subscriptions::{
			client_filter_from_accepted, filter_and_tag_listen_notification, prepare_listen_streams,
			synthesize_listen_ack,
		};
		let id = r.id.clone();
		let has_global_filter = client_filter.tools_list_changed == Some(true)
			|| client_filter.prompts_list_changed == Some(true)
			|| client_filter.resources_list_changed == Some(true);
		// Resource-only listens go to just the owning targets; any global filter widens the
		// fanout to every upstream (non-owners then get a filter without resource URIs).
		let targets = (!has_global_filter && !resource_subs.is_empty()).then(|| {
			resource_subs.iter().fold(Vec::new(), |mut targets, sub| {
				if !targets.contains(&sub.owner) {
					targets.push(sub.owner.clone());
				}
				targets
			})
		});
		let (streams, service_names) = self
			.fanout_open_streams(&r, &mut ctx, targets, |target, r| {
				let mut r = r.clone();
				if let ClientRequest::SubscriptionsListenRequest(slr) = &mut r.request {
					slr.params.notifications =
						listen_filter_for_target(&client_filter, &resource_subs, target);
				}
				r
			})
			.await?;

		let prepared_inputs = streams
			.into_iter()
			.map(|(name, stream)| {
				let filter = listen_filter_for_target(&client_filter, &resource_subs, name.as_str());
				let stream = match self.upstreams.list_cache(name.as_str()).cloned() {
					Some(list_cache) => stream.map_server_messages(move |message| {
						list_cache.observe(&message);
						message
					}),
					None => stream,
				};
				(name, stream, filter)
			})
			.collect();
		let (prepared, accepted_filter) =
			match prepare_listen_streams(prepared_inputs, self.upstreams.failure_mode).await {
				Ok(prepared) => prepared,
				Err(error) => {
					let error_id = id.clone();
					return respond_with_guardrails(
						id,
						futures::stream::once(async move { error.into_downstream_message(error_id) }),
						service_names.and_then(|sn| self.build_guardrails_ctx(&r, &ctx, sn)),
						ctx.extensions().get::<AsyncLog<MCPInfo>>().cloned(),
						&ctx,
						self.upstreams.sse_keep_alive,
					);
				},
			};

		let ack_filter =
			client_filter_from_accepted(&client_filter, &resource_subs, &accepted_filter, &prepared);
		let ack = synthesize_listen_ack(id.clone(), ack_filter);
		let pipelines = prepared
			.into_iter()
			.map(|prepared| {
				let name = prepared.target;
				let stream = prepared.stream;
				let filter = prepared.accepted_filter;
				let target = name.to_string();
				let sub_id = id.clone();
				let default_target_name = self.upstreams.default_target_name.clone();
				(
					name,
					stream.filter_map_messages_result(move |msg| {
						filter_and_tag_listen_notification(
							msg,
							default_target_name.as_ref(),
							&target,
							&filter,
							&sub_id,
						)
					}),
				)
			})
			.collect::<Vec<_>>();

		let merged =
			mergestream::MergeStream::new_without_merge(pipelines, self.upstreams.failure_mode);
		let body = futures::stream::once(async move { Ok(ack) }).chain(merged);

		respond_with_guardrails(
			id,
			body,
			service_names.and_then(|sn| self.build_guardrails_ctx(&r, &ctx, sn)),
			ctx.extensions().get::<AsyncLog<MCPInfo>>().cloned(),
			&ctx,
			self.upstreams.sse_keep_alive,
		)
	}
	pub async fn send_single(
		&self,
		r: JsonRpcRequest<ClientRequest>,
		ctx: IncomingRequestContext,
		service_name: &str,
		mcp_log: Option<AsyncLog<MCPInfo>>,
	) -> Result<Response, UpstreamError> {
		let id = r.id.clone();
		let Ok(us) = self.upstreams.get(service_name) else {
			return Err(UpstreamError::InvalidRequest(format!(
				"unknown service {service_name}"
			)));
		};
		let guardrails = self.build_guardrails_ctx(&r, &ctx, vec![service_name.to_string()]);
		let mcp_log = mcp_log.or_else(|| ctx.extensions().get::<AsyncLog<MCPInfo>>().cloned());
		let cel = CelExecWrapper::from(ctx.clone());
		let is_directory = matches!(&r.request, ClientRequest::ReadResourceDirectoryRequest(_));
		let mut stream = self.rewrite_outbound_server_messages(
			service_name,
			Box::pin(
				us.generic_stream(service_name, r, &ctx)
					.assert_size::<{ GENERIC_STREAM_FUTURE_SIZE }>(),
			)
			.await?,
			cel.clone(),
		);
		if is_directory {
			// Authorize each entry against the upstream's URI.
			let policies = self.policies.clone();
			let default_target_name = self.upstreams.default_target_name.clone();
			let target = service_name.to_string();
			stream = stream.map_server_messages(move |mut message| {
				if let ServerJsonRpcMessage::Response(resp) = &mut message
					&& let ServerResult::ListResourcesResult(dir) = &mut resp.result
				{
					dir.resources.retain_mut(|r| {
						if !policies.validate(
							&rbac::ResourceType::Resource(rbac::ResourceId::new(target.clone(), r.uri.clone())),
							&crate::mcp::guardrails::methods::RESOURCES_DIRECTORY_READ,
							&cel,
						) {
							return false;
						}
						r.uri = resource_uri(default_target_name.as_ref(), &target, &r.uri);
						true
					});
				}
				message
			});
		}
		let stream = track_outbound_server_requests_for_downstream(
			service_name.into(),
			stream,
			ctx_downstream_modern(&ctx),
		);

		respond_with_guardrails(
			id,
			stream,
			guardrails,
			mcp_log,
			&ctx,
			self.upstreams.sse_keep_alive,
		)
	}
	pub async fn send_fanout_deletion(
		&self,
		ctx: IncomingRequestContext,
	) -> Result<Response, UpstreamError> {
		let futs: Vec<_> = self
			.upstreams
			.iter_named()
			.map(|(name, con)| {
				let ctx = &ctx;
				async move { (name.clone(), con.delete(name.as_str(), ctx).await) }
			})
			.collect();

		let fut_results = futures::future::join_all(futs).await;

		for (name, result) in fut_results {
			match result {
				Ok(_) => {},
				// per spec, a 405 means the server does not allow clients to terminate sessions, and a
				// 404 means the session is already gone. Either way there is nothing left to close.
				Err(UpstreamError::Http(ClientError::Status(ref r)))
					if matches!(
						r.status(),
						StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
					) =>
				{
					debug!(
						"upstream '{}' returned {} for session deletion, skipping",
						name,
						r.status()
					);
				},
				Err(e) => {
					if self.upstreams.failure_mode == FailureMode::FailOpen {
						warn!(
							"upstream '{}' failed during deletion, skipping: {}",
							name, e
						);
					} else {
						return Err(e);
					}
				},
			}
		}
		Ok(accepted_response())
	}
	pub async fn send_fanout_get(
		&self,
		ctx: IncomingRequestContext,
	) -> Result<Response, UpstreamError> {
		let mut streams = Vec::new();
		let mut unsupported_get_streams = 0;

		let futs: Vec<_> = self
			.upstreams
			.iter_named()
			.map(|(name, con)| {
				let ctx = &ctx;
				async move { (name.clone(), con.get_event_stream(name.as_str(), ctx).await) }
			})
			.collect();

		let fut_results = futures::future::join_all(futs).await;

		let cel = CelExecWrapper::from(ctx.clone());
		for (name, result) in fut_results {
			match result {
				Ok(s) => {
					let s = self.rewrite_outbound_server_messages(name.as_str(), s, cel.clone());
					let s = track_outbound_server_requests_for_downstream(
						name.clone(),
						s,
						ctx_downstream_modern(&ctx),
					);
					streams.push((name, s));
				},
				Err(e) => {
					let is_405 = if let UpstreamError::Http(ClientError::Status(ref r)) = e
						&& r.status() == StatusCode::METHOD_NOT_ALLOWED
					{
						true
					} else {
						false
					};
					if is_405 && self.upstreams.is_multiplexing {
						debug!("upstream '{}' does not support GET stream, skipping", name);
						unsupported_get_streams += 1;
						continue;
					}
					if self.upstreams.failure_mode == FailureMode::FailOpen
						&& !e.is_client_bearer_token_rejection()
					{
						if !is_405 {
							// per spec, a 405 is a valid response to say a GET stream is not supported so avoid log spam.
							warn!("upstream '{}' failed for GET stream, skipping: {}", name, e);
						} else {
							debug!("upstream '{}' failed for GET stream, skipping: {}", name, e);
						}
					} else {
						return Err(e);
					}
				},
			}
		}

		if streams.is_empty() {
			if unsupported_get_streams > 0 && unsupported_get_streams == self.upstreams.size() {
				return Err(crate::proxy::ProxyError::MCP(mcp::Error::GetStreamNotSupported).into());
			}
			// FailClosed: unreachable — InitializeRequest would have failed with NoBackends.
			// FailOpen: keep the SSE connection open so legacy SSE clients do not immediately
			// reconnect in a tight loop after all upstream GET streams disappear.
			return messages_to_response(
				RequestId::Number(0),
				Messages::pending(),
				None,
				ctx_downstream_modern(&ctx),
				self.upstreams.sse_keep_alive,
			);
		}

		let ms = mergestream::MergeStream::new_without_merge(streams, self.upstreams.failure_mode);
		messages_to_response(
			RequestId::Number(0),
			ms,
			None,
			ctx_downstream_modern(&ctx),
			self.upstreams.sse_keep_alive,
		)
	}

	pub async fn send_fanout(
		&self,
		r: JsonRpcRequest<ClientRequest>,
		ctx: IncomingRequestContext,
		merge: Box<MergeFn>,
	) -> Result<Response, UpstreamError> {
		self
			.send_fanout_to(r, ctx, merge, None, |_, r| r.clone())
			.await
	}

	pub async fn send_list(
		&self,
		mut r: JsonRpcRequest<ClientRequest>,
		ctx: IncomingRequestContext,
		merge: Box<MergeFn>,
		encoder: Encoder,
	) -> Result<Response, UpstreamError> {
		let mut upstream_cursors = HashMap::new();
		let multiplex = self.is_multiplexing();
		let mut target_names = None;
		let method = r.request.method().to_string();
		let params = list_params_mut(&mut r.request)
			.ok_or_else(|| UpstreamError::InvalidRequest("expected a list request".into()))?;
		if multiplex && let Some(cursor) = params.as_ref().and_then(|p| p.cursor.as_ref()) {
			let invalid = || UpstreamError::InvalidRequest("invalid list cursor".to_string());
			let decoded = encoder.decrypt(cursor).map_err(|_| invalid())?;
			let cursors: Vec<ListCursor> = serde_json::from_slice(&decoded).map_err(|_| invalid())?;
			if cursors.is_empty() {
				return Err(invalid());
			}
			for entry in cursors {
				if self.upstreams.get_name(&entry.target_name).is_none()
					|| upstream_cursors
						.insert(entry.target_name, entry.cursor)
						.is_some()
				{
					return Err(invalid());
				}
			}
			target_names = Some(upstream_cursors.keys().cloned().collect());
		}
		let merge: Box<MergeFn> = Box::new(move |mut results, cel| {
			let mut cursors = Vec::new();
			for (name, result) in &mut results {
				let cursor =
					list_next_cursor_mut(result).ok_or_else(|| incompatible_upstream_result(&method))?;
				if let Some(cursor) = cursor {
					cursors.push(ListCursor {
						target_name: name.to_string(),
						cursor: cursor.clone(),
					});
				}
			}
			let mut result = merge(results, cel)?;
			let cursor = if cursors.is_empty() {
				None
			} else if !multiplex {
				cursors.pop().map(|entry| entry.cursor)
			} else {
				let json = serde_json::to_string(&cursors).map_err(ClientError::new)?;
				Some(encoder.encrypt(&json).map_err(ClientError::new)?)
			};
			*list_next_cursor_mut(&mut result).ok_or_else(|| incompatible_upstream_result(&method))? =
				cursor;
			Ok(result)
		});
		self
			.send_fanout_to(r, ctx, merge, target_names, |name, r| {
				let mut r = r.clone();
				if let Some(cursor) = upstream_cursors.get(name) {
					let params =
						list_params_mut(&mut r.request).expect("cursor only applies to list requests");
					params.get_or_insert_default().cursor = Some(cursor.clone());
				}
				r
			})
			.await
	}

	async fn send_fanout_to(
		&self,
		r: JsonRpcRequest<ClientRequest>,
		mut ctx: IncomingRequestContext,
		merge: Box<MergeFn>,
		target_names: Option<Vec<String>>,
		request_for_target: impl Fn(&str, &JsonRpcRequest<ClientRequest>) -> JsonRpcRequest<ClientRequest>,
	) -> Result<Response, UpstreamError> {
		let id = r.id.clone();
		// Preserve discovery errors through the merge for protocol fallback.
		let fail_on_discovery_rejection = matches!(&r.request, ClientRequest::DiscoverRequest(_));
		let (streams, service_names) = self
			.fanout_open_streams(&r, &mut ctx, target_names, request_for_target)
			.await?;

		let cel = CelExecWrapper::from(ctx.clone());
		if streams.is_empty() {
			let result = merge(Vec::new(), &cel)?;
			return respond_with_guardrails(
				id,
				Messages::from_result(r.id.clone(), result),
				service_names.and_then(|sn| self.build_guardrails_ctx(&r, &ctx, sn)),
				ctx.extensions().get::<AsyncLog<MCPInfo>>().cloned(),
				&ctx,
				self.upstreams.sse_keep_alive,
			);
		}
		let streams = streams
			.into_iter()
			.map(|(name, s)| {
				let s = self.rewrite_outbound_server_messages(name.as_str(), s, cel.clone());
				let s = track_outbound_server_requests_for_downstream(
					name.clone(),
					s,
					ctx_downstream_modern(&ctx),
				);
				(name, s)
			})
			.collect::<Vec<_>>();

		let ms = mergestream::MergeStream::new(
			streams,
			id.clone(),
			merge,
			cel,
			self.upstreams.failure_mode,
			fail_on_discovery_rejection,
		);

		// Response-phase hook runs once on the merged (muxed) result.
		respond_with_guardrails(
			id,
			ms,
			service_names.and_then(|sn| self.build_guardrails_ctx(&r, &ctx, sn)),
			ctx.extensions().get::<AsyncLog<MCPInfo>>().cloned(),
			&ctx,
			self.upstreams.sse_keep_alive,
		)
	}

	pub async fn send_client_response(
		&self,
		message: ClientJsonRpcMessage,
		ctx: IncomingRequestContext,
	) -> Result<Response, UpstreamError> {
		let request_id = match &message {
			ClientJsonRpcMessage::Response(r) => Some(r.id.clone()),
			ClientJsonRpcMessage::Error(e) => e.id.clone(),
			_ => {
				return Err(UpstreamError::InvalidRequest(
					"expected client JSON-RPC response".into(),
				));
			},
		};

		let (upstream, message) = match request_id {
			Some(id) => {
				let route = resolve_server_request_route(self, &id)?;
				(
					route.upstream,
					restore_client_response_id(message, route.original_id),
				)
			},
			// Errors may omit an id; without one we can only route to a default target.
			None => match &self.upstreams.default_target_name {
				Some(name) => (name.as_str().into(), message),
				None => {
					warn!("dropping id-less client JSON-RPC error; cannot route in multiplexed session");
					return Ok(accepted_response());
				},
			},
		};

		let us = self.upstreams.get(upstream.as_str())?;
		us.generic_client_message(upstream.as_str(), message, &ctx)
			.await?;
		Ok(accepted_response())
	}

	pub async fn send_notification(
		&self,
		r: JsonRpcNotification<ClientNotification>,
		ctx: IncomingRequestContext,
	) -> Result<Response, UpstreamError> {
		let futs: Vec<_> = self
			.upstreams
			.iter_named()
			.map(|(name, con)| {
				let notification = r.notification.clone();
				let ctx = &ctx;
				async move {
					(
						name.clone(),
						con
							.generic_notification(name.as_str(), notification, ctx)
							.await,
					)
				}
			})
			.collect();

		let fut_results = futures::future::join_all(futs).await;

		for (name, result) in fut_results {
			match result {
				Ok(_) => {},
				Err(e) => {
					if self.upstreams.failure_mode == FailureMode::FailOpen
						&& !e.is_client_bearer_token_rejection()
					{
						warn!(
							"upstream '{}' failed during notification, skipping: {}",
							name, e
						);
					} else {
						return Err(e);
					}
				},
			}
		}

		Ok(accepted_response())
	}

	pub async fn send_notification_single(
		&self,
		r: ClientNotification,
		ctx: IncomingRequestContext,
		service_name: &str,
	) -> Result<Response, UpstreamError> {
		let Ok(us) = self.upstreams.get(service_name) else {
			return Err(UpstreamError::InvalidRequest(format!(
				"unknown service {service_name}"
			)));
		};
		us.generic_notification(service_name, r, &ctx).await?;
		Ok(accepted_response())
	}

	pub(crate) const DEFAULT_GATEWAY_PREAMBLE: &str = "This server is a gateway to a set of mcp servers. It is responsible for routing requests to the correct server and aggregating the results.";

	fn get_info(
		pv: ProtocolVersion,
		notifications: UpstreamNotifications,
		upstream_instructions: Vec<(String, String)>,
		extensions: Option<ExtensionCapabilities>,
		server_overrides: Option<McpServerOverrides>,
	) -> ServerConfig {
		let capabilities = {
			// Prompts are supported with multiplexing using proxy-prefixed names.
			// Resources are supported with multiplexing using service+<uri> prefixing.
			// Change notifications come only from upstreams, so advertise those at least one offers.
			let mut builder = ServerCapabilities::builder()
				.enable_tools()
				.enable_prompts()
				.enable_resources();
			if notifications.tools_list_changed {
				builder = builder.enable_tool_list_changed();
			}
			if notifications.prompts_list_changed {
				builder = builder.enable_prompts_list_changed();
			}
			if notifications.resources_list_changed {
				builder = builder.enable_resources_list_changed();
			}
			if notifications.resources_subscribe {
				builder = builder.enable_resources_subscribe();
			}
			let mut capabilities = builder.build();
			capabilities.extensions = extensions;
			capabilities
		};
		let gateway_preamble = server_overrides
			.as_ref()
			.and_then(|o| o.instructions.as_deref())
			.unwrap_or(Self::DEFAULT_GATEWAY_PREAMBLE);
		let instructions = if upstream_instructions.is_empty() {
			Some(gateway_preamble.to_string())
		} else {
			let mut merged = String::from(gateway_preamble);
			for (server_name, instruction) in &upstream_instructions {
				merged.push_str(&format!("\n\n[{server_name}]\n{instruction}"));
			}
			Some(merged)
		};
		let mut server_info = Implementation::new(
			server_overrides
				.as_ref()
				.and_then(|o| o.name.clone())
				.map(|s| s.to_string())
				.unwrap_or_else(|| "agentgateway".to_string()),
			server_overrides
				.as_ref()
				.and_then(|o| o.version.clone())
				.map(|s| s.to_string())
				.unwrap_or_else(|| BuildInfo::new().version.to_string()),
		);
		if let Some(title) = server_overrides.as_ref().and_then(|o| o.title.clone()) {
			server_info = server_info.with_title(title.to_string());
		}
		ServerConfig::new(capabilities)
			.with_protocol_version(pv)
			.with_server_info(server_info)
			.with_instructions(instructions.unwrap_or_default())
	}

	fn get_discovery(
		notifications: UpstreamNotifications,
		upstream_instructions: Vec<(String, String)>,
		extensions: Option<ExtensionCapabilities>,
		server_overrides: Option<McpServerOverrides>,
	) -> DiscoverResult {
		let info = Self::get_info(
			ProtocolVersion::default(),
			notifications,
			upstream_instructions,
			extensions,
			server_overrides,
		);
		let mut result =
			DiscoverResult::new(ProtocolVersion::KNOWN_VERSIONS.to_vec(), info.capabilities)
				.with_server_info(info.server_info);
		result.instructions = info.instructions;
		result
			// Discovery is immediately stale because the gateway has no way to
			// invalidate clients when backend membership or routing config changes.
			.with_ttl_ms(0)
			.with_cache_scope(CacheScope::Private)
	}
}

pub fn setup_request_log(ctx: &IncomingRequestContext) -> (AsyncLog<MCPInfo>, CelExecWrapper) {
	let log = ctx
		.extensions()
		.get::<AsyncLog<MCPInfo>>()
		.cloned()
		.unwrap_or_default();

	let cel = CelExecWrapper::from(ctx.clone());
	(log, cel)
}

pub(crate) struct GuardrailsCtx {
	pub ext: Arc<crate::mcp::guardrails::McpGuardrails>,
	pub method: String,
	pub backends: Vec<String>,
	pub client: PolicyClient,
	pub req_ctx: Arc<IncomingRequestContext>,
}

pub(super) fn messages_to_response(
	id: RequestId,
	stream: impl Stream<Item = Result<ServerJsonRpcMessage, ClientError>> + Send + 'static,
	mcp_log: Option<AsyncLog<MCPInfo>>,
	downstream_modern: bool,
	keep_alive: Option<Duration>,
) -> Result<Response, UpstreamError> {
	Ok(mcp::session::sse_stream_response(
		into_sse_stream(id, stream, mcp_log, downstream_modern),
		keep_alive,
	))
}

fn respond_with_guardrails(
	id: RequestId,
	stream: impl Stream<Item = Result<ServerJsonRpcMessage, ClientError>> + Send + 'static,
	guardrails: Option<GuardrailsCtx>,
	mcp_log: Option<AsyncLog<MCPInfo>>,
	ctx: &IncomingRequestContext,
	keep_alive: Option<Duration>,
) -> Result<Response, UpstreamError> {
	match guardrails {
		Some(guardrails) => messages_to_response(
			id,
			wrap_with_guardrails(stream, guardrails),
			mcp_log,
			ctx_downstream_modern(ctx),
			keep_alive,
		),
		None => messages_to_response(id, stream, mcp_log, ctx_downstream_modern(ctx), keep_alive),
	}
}

pub(crate) fn ctx_downstream_modern(ctx: &IncomingRequestContext) -> bool {
	ctx
		.extensions()
		.get::<RequestProtocol>()
		.is_some_and(RequestProtocol::is_modern)
}

/// Change notifications offered by at least one upstream.
#[derive(Default)]
struct UpstreamNotifications {
	tools_list_changed: bool,
	prompts_list_changed: bool,
	resources_list_changed: bool,
	resources_subscribe: bool,
}

impl UpstreamNotifications {
	fn add(&mut self, caps: &ServerCapabilities) {
		let tools = caps.tools.as_ref();
		let prompts = caps.prompts.as_ref();
		let resources = caps.resources.as_ref();
		self.tools_list_changed |= tools.and_then(|c| c.list_changed) == Some(true);
		self.prompts_list_changed |= prompts.and_then(|c| c.list_changed) == Some(true);
		self.resources_list_changed |= resources.and_then(|c| c.list_changed) == Some(true);
		self.resources_subscribe |= resources.and_then(|c| c.subscribe) == Some(true);
	}
}

fn listen_filter_for_target(
	client_filter: &SubscriptionFilter,
	resource_subs: &[ResourceSubscription],
	target: &str,
) -> SubscriptionFilter {
	let mut filter = client_filter.clone();
	let mine = resource_subs
		.iter()
		.filter(|sub| sub.owner == target)
		.map(|sub| sub.upstream_uri.clone())
		.collect::<Vec<_>>();
	filter.resource_subscriptions = (!mine.is_empty()).then_some(mine);
	filter
}

fn wrap_with_guardrails(
	stream: impl Stream<Item = Result<ServerJsonRpcMessage, ClientError>> + Send + 'static,
	guardrails: GuardrailsCtx,
) -> impl Stream<Item = Result<ServerJsonRpcMessage, ClientError>> + Send + 'static {
	use futures_util::StreamExt;
	let guardrails = Arc::new(guardrails);
	stream.filter_map(move |rpc| {
		let ctx = guardrails.clone();
		async move {
			match rpc {
				Ok(rpc) => match apply_guardrails_response_intercept(&ctx, &rpc).await {
					GuardrailIntercept::Keep => Some(Ok(rpc)),
					GuardrailIntercept::Replace(message) => Some(Ok(*message)),
					// A rejected log or reverse request is omitted. Replacing it with a
					// JSON-RPC error would race the terminal result still coming on this stream.
					GuardrailIntercept::Drop => None,
				},
				Err(e) => Some(Err(e)),
			}
		}
	})
}

fn into_sse_stream(
	request_id: RequestId,
	stream: impl Stream<Item = Result<ServerJsonRpcMessage, ClientError>> + Send + 'static,
	mcp_log: Option<AsyncLog<MCPInfo>>,
	downstream_modern: bool,
) -> impl Stream<Item = ServerSseMessage> + Send + 'static {
	use futures_util::StreamExt;
	stream
		.scan((false, false), move |st, rpc| {
			let (errored, terminal_seen) = st;
			std::future::ready((!*errored).then(|| {
				let msg: Option<ServerJsonRpcMessage> = match rpc {
					Ok(ServerJsonRpcMessage::Request(req)) if downstream_modern => {
						reject_direct_request(req, &request_id, mcp_log.as_ref(), *terminal_seen, errored)
					},
					Ok(rpc) => {
						let rpc =
							normalize_outbound_for_protocol(with_gateway_cache_policy(rpc), downstream_modern);
						if !*terminal_seen {
							*terminal_seen = capture_terminal_mcp_payload(mcp_log.as_ref(), &request_id, &rpc);
						}
						Some(rpc)
					},
					Err(e) => {
						warn!(error = %e, "upstream MCP stream failed");
						*errored = true;
						if *terminal_seen {
							None
						} else {
							let msg = ServerJsonRpcMessage::error(
								ErrorData::internal_error(e.to_string(), None),
								Some(request_id.clone()),
							);
							*terminal_seen = capture_terminal_mcp_payload(mcp_log.as_ref(), &request_id, &msg);
							Some(ServerJsonRpcMessage::error(
								ErrorData::internal_error("upstream stream failed", None),
								Some(request_id.clone()),
							))
						}
					},
				};
				// TODO: is it ok to have no event_id here?
				msg.map(|message| ServerSseMessage {
					event_id: None,
					message: Arc::new(message),
				})
			}))
		})
		.flat_map(futures_util::stream::iter)
}

// Modern servers must return input_required instead of direct requests.
fn reject_direct_request(
	req: JsonRpcRequest<ServerRequest>,
	request_id: &RequestId,
	mcp_log: Option<&AsyncLog<MCPInfo>>,
	terminal_seen: bool,
	errored: &mut bool,
) -> Option<ServerJsonRpcMessage> {
	info!(
		"upstream sent a direct server-to-client request on a modern stream: {}",
		server_request_method(&req.request)
	);
	*errored = true;
	if terminal_seen {
		return None;
	}
	let msg = ServerJsonRpcMessage::error(
		ErrorData::internal_error(
			"gateway cannot route direct server-to-client requests; return an input_required result instead",
			None,
		),
		Some(request_id.clone()),
	);
	capture_terminal_mcp_payload(mcp_log, request_id, &msg);
	Some(msg)
}

fn server_request_method(request: &ServerRequest) -> &str {
	match request {
		ServerRequest::PingRequest(r) => r.method.as_str(),
		ServerRequest::CreateMessageRequest(r) => r.method.as_str(),
		ServerRequest::ListRootsRequest(r) => r.method.as_str(),
		ServerRequest::ElicitRequest(r) => r.method.as_str(),
		ServerRequest::CustomRequest(r) => r.method.as_str(),
		_ => "unknown",
	}
}

fn normalize_outbound_for_protocol(
	mut msg: ServerJsonRpcMessage,
	downstream_modern: bool,
) -> ServerJsonRpcMessage {
	let ServerJsonRpcMessage::Response(resp) = &mut msg else {
		return msg;
	};

	match &mut resp.result {
		ServerResult::ListToolsResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::ListPromptsResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::ListResourcesResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::ListResourceTemplatesResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::ReadResourceResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::ListSkillsResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::GetSkillResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern);
			normalize_cache_fields(&mut r.ttl_ms, &mut r.cache_scope, downstream_modern);
		},
		ServerResult::CompleteResult(r) => normalize_result_type(&mut r.result_type, downstream_modern),
		ServerResult::GetPromptResult(r) => {
			normalize_result_type(&mut r.result_type, downstream_modern)
		},
		ServerResult::CallToolResult(r) => normalize_result_type(&mut r.result_type, downstream_modern),
		ServerResult::CustomResult(r) if !downstream_modern => strip_protocol_result_fields(&mut r.0),
		_ => {},
	}

	msg
}

fn normalize_result_type(result_type: &mut Option<ResultType>, downstream_modern: bool) {
	if downstream_modern {
		result_type.get_or_insert(ResultType::COMPLETE);
	} else {
		*result_type = None;
	}
}

fn normalize_cache_fields(
	ttl_ms: &mut Option<u64>,
	cache_scope: &mut Option<CacheScope>,
	downstream_modern: bool,
) {
	if !downstream_modern {
		*ttl_ms = None;
		*cache_scope = None;
	}
}

fn strip_protocol_result_fields(value: &mut serde_json::Value) {
	let Some(obj) = value.as_object_mut() else {
		return;
	};
	obj.remove("resultType");
	obj.remove("ttlMs");
	obj.remove("cacheScope");
}

fn with_gateway_cache_policy(mut msg: ServerJsonRpcMessage) -> ServerJsonRpcMessage {
	let ServerJsonRpcMessage::Response(resp) = &mut msg else {
		return msg;
	};

	// Cache hints must describe the gateway-visible result, not the upstream's result.
	// For now, keep all cacheable MCP responses immediately stale/private because
	// routing config, backend membership, and authz filtering can change without a
	// client invalidation path. A future opt-in can allow positive TTLs when no
	// per-user/authz-dependent filtering applies.
	match &mut resp.result {
		ServerResult::DiscoverResult(r) => {
			r.ttl_ms = 0;
			r.cache_scope = CacheScope::Private;
		},
		ServerResult::ListToolsResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::ListPromptsResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::ListSkillsResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::GetSkillResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::ListResourcesResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::ListResourceTemplatesResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		ServerResult::ReadResourceResult(r) => {
			r.ttl_ms = Some(0);
			r.cache_scope = Some(CacheScope::Private);
		},
		_ => {},
	}

	msg
}

enum GuardrailIntercept {
	Keep,
	Replace(Box<ServerJsonRpcMessage>),
	Drop,
}

fn replace_message(message: ServerJsonRpcMessage) -> GuardrailIntercept {
	GuardrailIntercept::Replace(Box::new(message))
}

// Response-phase processors see every content-bearing server message on the
// request stream, not only JSON-RPC results. Tool results (including isError)
// are the `result` object. Protocol errors are the `error` object. Notifications
// and server-initiated requests contribute their `params`, which is where log
// lines and reverse-request content live.
async fn apply_guardrails_response_intercept(
	ctx: &GuardrailsCtx,
	msg: &ServerJsonRpcMessage,
) -> GuardrailIntercept {
	use crate::mcp::guardrails::Outcome;
	match msg {
		ServerJsonRpcMessage::Response(resp) => {
			match run_guardrails_response(ctx, &resp.result).await {
				Outcome::Pass => GuardrailIntercept::Keep,
				Outcome::Mutated(result) => {
					replace_message(ServerJsonRpcMessage::response(result, resp.id.clone()))
				},
				Outcome::Reject(rej) => {
					replace_message(ServerJsonRpcMessage::error(rej, Some(resp.id.clone())))
				},
			}
		},
		ServerJsonRpcMessage::Error(err) => match run_guardrails_response(ctx, &err.error).await {
			Outcome::Pass => GuardrailIntercept::Keep,
			Outcome::Mutated(error) => {
				replace_message(ServerJsonRpcMessage::error(error, err.id.clone()))
			},
			Outcome::Reject(rej) => replace_message(ServerJsonRpcMessage::error(rej, err.id.clone())),
		},
		ServerJsonRpcMessage::Notification(notification) => {
			intercept_params(ctx, &notification.notification, |body| {
				let mut notification = notification.clone();
				notification.notification = body;
				ServerJsonRpcMessage::Notification(notification)
			})
			.await
		},
		ServerJsonRpcMessage::Request(request) => {
			intercept_params(ctx, &request.request, |body| {
				let mut request = request.clone();
				request.request = body;
				ServerJsonRpcMessage::Request(request)
			})
			.await
		},
	}
}

fn run_guardrails_response<'a, P>(
	ctx: &'a GuardrailsCtx,
	body: &'a P,
) -> impl std::future::Future<Output = crate::mcp::guardrails::Outcome<P>> + Send + 'a
where
	P: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug + Send + Sync,
{
	crate::mcp::guardrails::run_response(
		&ctx.ext,
		&ctx.method,
		&ctx.backends,
		body,
		&ctx.req_ctx,
		&ctx.client,
	)
}

async fn intercept_params<T, F>(ctx: &GuardrailsCtx, inner: &T, rebuild: F) -> GuardrailIntercept
where
	T: serde::Serialize + serde::de::DeserializeOwned + Send + Sync,
	F: FnOnce(T) -> ServerJsonRpcMessage,
{
	use crate::mcp::guardrails::Outcome;
	let params = match message_params(inner) {
		Ok(Some(params)) => params,
		Ok(None) => return GuardrailIntercept::Keep,
		Err(error) => {
			warn!(%error, "mcpGuardrails: failed to read server message; dropping it");
			return GuardrailIntercept::Drop;
		},
	};
	match run_guardrails_response(ctx, &params).await {
		Outcome::Pass => GuardrailIntercept::Keep,
		Outcome::Reject(rej) => {
			debug!(
				message = %rej.message,
				"mcpGuardrails: dropping non-terminal server message"
			);
			GuardrailIntercept::Drop
		},
		Outcome::Mutated(params) => match replace_message_params(inner, params) {
			Ok(inner) => replace_message(rebuild(inner)),
			Err(error) => {
				warn!(%error, "mcpGuardrails: mutated server message failed to decode; dropping it");
				GuardrailIntercept::Drop
			},
		},
	}
}

fn message_params(
	inner: &impl serde::Serialize,
) -> Result<Option<serde_json::Value>, serde_json::Error> {
	let wire = serde_json::to_value(inner)?;
	Ok(match wire.get("params") {
		Some(params) if !params.is_null() => Some(params.clone()),
		_ => None,
	})
}

fn replace_message_params<T>(inner: &T, params: serde_json::Value) -> Result<T, serde_json::Error>
where
	T: serde::Serialize + serde::de::DeserializeOwned,
{
	let mut wire = serde_json::to_value(inner)?;
	let Some(obj) = wire.as_object_mut() else {
		return Err(serde::de::Error::custom(
			"server message is not a JSON object",
		));
	};
	obj.insert("params".to_string(), params);
	serde_json::from_value(wire)
}

fn capture_terminal_mcp_payload(
	log: Option<&AsyncLog<MCPInfo>>,
	request_id: &RequestId,
	message: &ServerJsonRpcMessage,
) -> bool {
	match message {
		ServerJsonRpcMessage::Response(response) if response.id == *request_id => {
			if let Some(log) = log {
				log.non_atomic_mutate(|mcp| match &response.result {
					ServerResult::CallToolResult(result) => mcp.capture_call_result(result),
					ServerResult::ListToolsResult(result) => {
						mcp.tools_list = serde_json::to_value(result).ok();
					},
					ServerResult::ListPromptsResult(result) => {
						mcp.prompts_list = serde_json::to_value(result).ok();
					},
					ServerResult::ListResourcesResult(result) => {
						mcp.resources_list = serde_json::to_value(result).ok();
					},
					ServerResult::ListResourceTemplatesResult(result) => {
						mcp.resource_templates_list = serde_json::to_value(result).ok();
					},
					_ => {},
				});
			}
			true
		},
		ServerJsonRpcMessage::Error(error) if error.id.as_ref() == Some(request_id) => {
			if let Some(log) = log {
				log.non_atomic_mutate(|mcp| mcp.capture_error(&error.error));
			}
			true
		},
		_ => false,
	}
}

fn accepted_response() -> Response {
	::http::Response::builder()
		.status(StatusCode::ACCEPTED)
		.body(crate::http::Body::empty())
		.expect("valid response")
}

/// Namespace a server-initiated request id for the downstream connection.
///
/// Upstream JSON-RPC ids are scoped per connection. Multiplexed backends can
/// both emit id `0`; remapping keeps downstream ids collision-free and encodes
/// the upstream name plus original id for the reverse path.
///
/// Layout is `agw_{upstream}_{n|s}_{original}`:
/// * `agw_` helps us ensure we don't rewrite IDs that we didn't generate.
/// * `{upstream}` is the name of the upstream connection that generated the request.
/// * `{n|s}` is a tag for the original id type: `n`
/// * `{original}` is the original id, either a number or string.
fn downstream_server_request_id(upstream: &str, original: &RequestId) -> RequestId {
	match original {
		RequestId::Number(n) => {
			RequestId::String(format!("agw{DELIMITER}{upstream}{DELIMITER}n{DELIMITER}{n}").into())
		},
		RequestId::String(s) => {
			RequestId::String(format!("agw{DELIMITER}{upstream}{DELIMITER}s{DELIMITER}{s}").into())
		},
	}
}

fn parse_downstream_server_request_id(id: &RequestId) -> Option<ServerRequestRoute> {
	let RequestId::String(encoded) = id else {
		return None;
	};
	let rest = encoded
		.as_ref()
		.strip_prefix("agw")?
		.strip_prefix(DELIMITER)?;
	let (upstream, rest) = rest.split_once(DELIMITER)?;
	let (tag, payload) = rest.split_once(DELIMITER)?;
	let original_id = match tag {
		"n" => RequestId::Number(payload.parse().ok()?),
		"s" => RequestId::String(payload.into()),
		_ => return None,
	};
	Some(ServerRequestRoute {
		upstream: upstream.into(),
		original_id,
	})
}

/// Remap server-initiated requests only when the downstream client can reply
/// (legacy protocol). Modern downstreams reject direct server→client requests in SSE.
fn track_outbound_server_requests_for_downstream(
	upstream: Strng,
	stream: Messages,
	downstream_modern: bool,
) -> Messages {
	if downstream_modern {
		return stream;
	}
	track_outbound_server_requests(upstream, stream)
}

fn track_outbound_server_requests(upstream: Strng, stream: Messages) -> Messages {
	stream.map_server_messages(move |msg| match msg {
		ServerJsonRpcMessage::Request(mut req) => {
			let original_id = req.id.clone();
			req.id = downstream_server_request_id(upstream.as_str(), &original_id);
			ServerJsonRpcMessage::Request(req)
		},
		other => other,
	})
}

fn resolve_server_request_route(
	relay: &Relay,
	request_id: &RequestId,
) -> Result<ServerRequestRoute, UpstreamError> {
	if let Some(route) = parse_downstream_server_request_id(request_id) {
		return Ok(route);
	}
	if let Some(name) = &relay.upstreams.default_target_name {
		return Ok(ServerRequestRoute {
			upstream: name.as_str().into(),
			original_id: request_id.clone(),
		});
	}
	Err(UpstreamError::InvalidRequest(format!(
		"no upstream registered for server-initiated request id {request_id:?}"
	)))
}

fn restore_client_response_id(
	message: ClientJsonRpcMessage,
	original_id: RequestId,
) -> ClientJsonRpcMessage {
	match message {
		ClientJsonRpcMessage::Response(mut r) => {
			r.id = original_id;
			ClientJsonRpcMessage::Response(r)
		},
		ClientJsonRpcMessage::Error(mut e) => {
			e.id = Some(original_id);
			ClientJsonRpcMessage::Error(e)
		},
		other => other,
	}
}

#[cfg(test)]
mod tests {
	use futures_util::{StreamExt, stream};
	use rmcp::model::{CallToolResult, ListResourcesResult, ListToolsResult};
	use serde_json::json;

	use super::*;

	#[test]
	fn uri_scheme_prefix_accepts_hierarchical_and_opaque() {
		assert_eq!(uri_scheme_prefix_len("http://example.com/x"), Some(4));
		assert_eq!(uri_scheme_prefix_len("svn+ssh://host/repo"), Some(7));
		assert_eq!(uri_scheme_prefix_len("memo:insights"), Some(4));
		assert_eq!(uri_scheme_prefix_len("urn:uuid:1234"), Some(3));
		assert_eq!(uri_scheme_prefix_len("relative/path"), None);
		assert_eq!(uri_scheme_prefix_len("/absolute/path"), None);
		assert_eq!(uri_scheme_prefix_len(""), None);
	}

	#[test]
	fn resource_uri_multiplexes_opaque_and_hierarchical() {
		let single = Some("only".to_string());
		assert_eq!(
			resource_uri(single.as_ref(), "svc", "memo:insights"),
			"memo:insights"
		);
		assert_eq!(
			resource_uri(None, "svc", "http://example.com/x"),
			"svc+http://example.com/x"
		);
		assert_eq!(
			resource_uri(None, "svc", "memo:insights"),
			"svc+memo:insights"
		);
		assert_eq!(
			resource_uri(None, "svc", "svn+ssh://host/repo"),
			"svc+svn+ssh://host/repo"
		);
		assert_eq!(resource_uri(None, "svc", "relative/path"), "relative/path");
		// Apps: ui:// must stay on the left; never become svc+ui://…
		assert_eq!(
			resource_uri(None, "svc", "ui://weather/dashboard.html"),
			"ui://svc+weather/dashboard.html"
		);
	}

	#[test]
	fn normalize_outbound_result_type_by_downstream_protocol() {
		let response = ServerJsonRpcMessage::response(
			ServerResult::ListToolsResult(
				ListToolsResult::with_all_items(vec![])
					.with_ttl_ms(30_000)
					.with_cache_scope(CacheScope::Public),
			),
			RequestId::Number(1),
		);

		let modern =
			serde_json::to_value(normalize_outbound_for_protocol(response.clone(), true)).unwrap();
		assert_eq!(modern["result"]["resultType"], "complete");
		assert_eq!(modern["result"]["ttlMs"], 30_000);
		assert_eq!(modern["result"]["cacheScope"], "public");

		let legacy = serde_json::to_value(normalize_outbound_for_protocol(response, false)).unwrap();
		assert!(legacy["result"].get("resultType").is_none());
		assert!(legacy["result"].get("ttlMs").is_none());
		assert!(legacy["result"].get("cacheScope").is_none());

		// Gateway cache hints make unstamped results stale and private for modern clients.
		// Legacy normalization omits those fields.
		let stamped = with_gateway_cache_policy(ServerJsonRpcMessage::response(
			ServerResult::ListResourcesResult(ListResourcesResult::default()),
			RequestId::Number(2),
		));
		let modern =
			serde_json::to_value(normalize_outbound_for_protocol(stamped.clone(), true)).unwrap();
		assert_eq!(modern["result"]["ttlMs"], 0);
		assert_eq!(modern["result"]["cacheScope"], "private");
		let legacy = serde_json::to_value(normalize_outbound_for_protocol(stamped, false)).unwrap();
		assert!(legacy["result"].get("ttlMs").is_none());
		assert!(legacy["result"].get("cacheScope").is_none());
	}

	#[tokio::test]
	async fn messages_to_response_captures_first_matching_tool_result() {
		let log = AsyncLog::default();
		let mut info = MCPInfo::default();
		info.set_tool("mcp".to_string(), "echo".to_string());
		log.store(Some(info));

		let stream = stream::iter(vec![
			Ok(ServerJsonRpcMessage::response(
				ServerResult::ListToolsResult(ListToolsResult {
					tools: vec![],
					..Default::default()
				}),
				RequestId::Number(1),
			)),
			Ok(ServerJsonRpcMessage::response(
				ServerResult::CallToolResult(CallToolResult::structured(json!({
					"status": "ok",
				}))),
				RequestId::Number(42),
			)),
			Ok(ServerJsonRpcMessage::error(
				ErrorData::internal_error("later error", None),
				Some(RequestId::Number(42)),
			)),
		]);

		let response = messages_to_response(
			RequestId::Number(42),
			stream,
			Some(log.clone()),
			false,
			None,
		)
		.unwrap();
		let _ = crate::http::read_resp_body(response).await.unwrap();

		let info = log.take().unwrap();
		assert_eq!(
			info.tool.as_ref().unwrap().result.as_ref().unwrap()["structuredContent"]["status"],
			"ok"
		);
		assert!(info.tool.as_ref().unwrap().error.is_none());
	}

	#[tokio::test]
	async fn messages_to_response_emits_keep_alive_on_idle_stream() {
		// A stream that never yields: the FailOpen GET path deliberately holds such a
		// connection open. Without a keep-alive it is indistinguishable from a dead socket
		// and gets reaped by intermediaries.
		let response = messages_to_response(
			RequestId::Number(1),
			futures::stream::pending(),
			None,
			false,
			Some(Duration::from_millis(20)),
		)
		.unwrap();

		let mut body = response.into_body();
		let frame = tokio::time::timeout(
			Duration::from_secs(2),
			http_body_util::BodyExt::frame(&mut body),
		)
		.await
		.expect("keep-alive frame should arrive on an idle stream")
		.expect("body should not end")
		.expect("frame should not error");
		let bytes = frame.into_data().expect("data frame");
		// SSE keep-alives are comment lines, which clients ignore but proxies count as traffic.
		assert!(
			bytes.starts_with(b":"),
			"expected an SSE comment frame, got {:?}",
			String::from_utf8_lossy(&bytes)
		);
	}

	#[tokio::test]
	async fn messages_to_response_captures_transport_error_and_ends_stream() {
		let log = AsyncLog::default();
		let mut info = MCPInfo::default();
		info.set_tool("mcp".to_string(), "echo".to_string());
		log.store(Some(info));

		let stream = stream::iter(vec![
			Err(ClientError::new(anyhow::anyhow!("boom"))),
			Ok(ServerJsonRpcMessage::response(
				ServerResult::CallToolResult(CallToolResult::structured(json!({
					"status": "ok",
				}))),
				RequestId::Number(7),
			)),
		]);
		let messages = into_sse_stream(RequestId::Number(7), stream, Some(log.clone()), false)
			.collect::<Vec<_>>()
			.await;
		assert_eq!(messages.len(), 1, "the transport error must end the stream");
		assert!(matches!(
			messages[0].message.as_ref(),
			ServerJsonRpcMessage::Error(error)
				if error.id == Some(RequestId::Number(7))
					&& error.error.message == "upstream stream failed"
		));

		let info = log.take().unwrap();
		assert!(info.tool.as_ref().unwrap().result.is_none());
		assert_eq!(
			info.tool.as_ref().unwrap().error.as_ref().unwrap()["code"],
			-32603
		);
		assert!(
			info.tool.as_ref().unwrap().error.as_ref().unwrap()["message"]
				.as_str()
				.unwrap()
				.contains("boom")
		);
	}

	#[tokio::test]
	async fn messages_to_response_captures_json_rpc_error() {
		let log = AsyncLog::default();
		log.store(Some(MCPInfo::default()));

		let stream = stream::iter(vec![Ok(ServerJsonRpcMessage::error(
			ErrorData::internal_error("boom", None),
			Some(RequestId::Number(7)),
		))]);
		let response =
			messages_to_response(RequestId::Number(7), stream, Some(log.clone()), false, None).unwrap();
		let _ = crate::http::read_resp_body(response).await.unwrap();

		let info = log.take().unwrap();
		assert_eq!(info.error.as_ref().unwrap().code, -32603);
		assert_eq!(info.error.as_ref().unwrap().message, "boom");
	}

	#[tokio::test]
	async fn track_outbound_server_requests_namespaces_colliding_ids_across_upstreams() {
		use futures_util::StreamExt;
		use rmcp::model::{PingRequest, ServerRequest};

		let shared_id = RequestId::Number(0);
		let a: Strng = "upstream-a".into();
		let b: Strng = "upstream-b".into();
		let ping_a = ServerJsonRpcMessage::request(
			ServerRequest::PingRequest(PingRequest::default()),
			shared_id.clone(),
		);
		let ping_b = ServerJsonRpcMessage::request(
			ServerRequest::PingRequest(PingRequest::default()),
			shared_id.clone(),
		);

		let mut tracked_a = track_outbound_server_requests(a.clone(), Messages::from(ping_a));
		let mut tracked_b = track_outbound_server_requests(b.clone(), Messages::from(ping_b));
		let fwd_a = tracked_a.next().await.expect("a").expect("ok");
		let fwd_b = tracked_b.next().await.expect("b").expect("ok");

		let id_a = match fwd_a {
			ServerJsonRpcMessage::Request(req) => req.id,
			other => panic!("expected request, got {other:?}"),
		};
		let id_b = match fwd_b {
			ServerJsonRpcMessage::Request(req) => req.id,
			other => panic!("expected request, got {other:?}"),
		};
		assert_ne!(id_a, id_b);
		assert_eq!(id_a, downstream_server_request_id(a.as_str(), &shared_id));
		assert_eq!(id_b, downstream_server_request_id(b.as_str(), &shared_id));

		assert_eq!(
			parse_downstream_server_request_id(&id_a)
				.as_ref()
				.map(|e| e.upstream.as_str()),
			Some("upstream-a")
		);
		assert_eq!(
			parse_downstream_server_request_id(&id_b)
				.as_ref()
				.map(|e| e.upstream.as_str()),
			Some("upstream-b")
		);
		assert_eq!(
			parse_downstream_server_request_id(&id_a).map(|e| e.original_id),
			Some(shared_id.clone())
		);
		assert_eq!(
			parse_downstream_server_request_id(&id_b).map(|e| e.original_id),
			Some(shared_id)
		);
	}

	#[tokio::test]
	async fn track_outbound_server_requests_skipped_for_modern_downstream() {
		use futures_util::StreamExt;
		use rmcp::model::{PingRequest, ServerRequest};

		let upstream: Strng = "backend".into();
		let original_id = RequestId::Number(7);
		let ping = ServerJsonRpcMessage::request(
			ServerRequest::PingRequest(PingRequest::default()),
			original_id.clone(),
		);
		let mut tracked =
			track_outbound_server_requests_for_downstream(upstream, Messages::from(ping), true);
		let forwarded = tracked.next().await.expect("message").expect("ok");
		match forwarded {
			ServerJsonRpcMessage::Request(req) => assert_eq!(req.id, original_id),
			other => panic!("expected request, got {other:?}"),
		}
	}

	#[test]
	fn parse_downstream_server_request_id_roundtrips_string_ids_with_colons() {
		let upstream = "post-backend";
		let original_id = RequestId::String("part:a:part".into());
		let remapped = downstream_server_request_id(upstream, &original_id);
		let parsed = parse_downstream_server_request_id(&remapped).expect("parsed");
		assert_eq!(parsed.upstream.as_str(), upstream);
		assert_eq!(parsed.original_id, original_id);
	}

	#[test]
	fn parse_downstream_server_request_id_roundtrips_string_ids_with_numeric_delimiter() {
		let upstream = "backend";
		let original_id = RequestId::String("part:n:7".into());
		let remapped = downstream_server_request_id(upstream, &original_id);
		let parsed = parse_downstream_server_request_id(&remapped).expect("parsed");
		assert_eq!(parsed.upstream.as_str(), upstream);
		assert_eq!(parsed.original_id, original_id);
	}

	#[test]
	fn parse_downstream_server_request_id_roundtrips_string_ids_with_underscores() {
		let upstream = "backend";
		let original_id = RequestId::String("part_a_part".into());
		let remapped = downstream_server_request_id(upstream, &original_id);
		let parsed = parse_downstream_server_request_id(&remapped).expect("parsed");
		assert_eq!(parsed.upstream.as_str(), upstream);
		assert_eq!(parsed.original_id, original_id);
	}

	fn guardrails_expr(source: &str) -> std::sync::Arc<crate::cel::Expression> {
		std::sync::Arc::new(crate::cel::Expression::new_strict(source).expect("guardrail expression"))
	}

	fn response_expression(
		condition: &str,
		action: crate::mcp::guardrails::ExpressionAction,
	) -> crate::mcp::guardrails::Processor {
		use crate::mcp::guardrails::{Phase, Processor, ProcessorKind};
		Processor {
			methods: std::collections::HashMap::from([("tools/call".to_string(), Phase::Response)]),
			kind: ProcessorKind::Expression(crate::mcp::guardrails::ExpressionProcessor {
				condition: Some(guardrails_expr(condition)),
				action,
			}),
		}
	}

	fn response_guard_ctx(ext: crate::mcp::guardrails::McpGuardrails) -> GuardrailsCtx {
		let mut req_ctx = IncomingRequestContext::empty();
		req_ctx
			.extensions_mut()
			.insert(crate::mcp::MCPInfo::default());
		GuardrailsCtx {
			ext: std::sync::Arc::new(ext),
			method: "tools/call".to_string(),
			backends: vec!["backend".to_string()],
			client: crate::test_helpers::policy_client(),
			req_ctx: std::sync::Arc::new(req_ctx),
		}
	}

	async fn drive_guardrails(
		ext: crate::mcp::guardrails::McpGuardrails,
		messages: Vec<ServerJsonRpcMessage>,
	) -> Vec<serde_json::Value> {
		let stream = stream::iter(messages.into_iter().map(Ok));
		wrap_with_guardrails(stream, response_guard_ctx(ext))
			.collect::<Vec<_>>()
			.await
			.into_iter()
			.map(|item| serde_json::to_value(item.expect("server message")).expect("json"))
			.collect()
	}

	fn progress_notification(message: &str) -> ServerJsonRpcMessage {
		use rmcp::model::{ProgressNotification, ProgressNotificationParam, ProgressToken};
		ServerJsonRpcMessage::notification(ServerNotification::ProgressNotification(
			ProgressNotification::new(
				ProgressNotificationParam::new(ProgressToken(RequestId::Number(7)), 0.5)
					.with_message(message),
			),
		))
	}

	#[allow(deprecated)]
	fn logging_notification(data: &str) -> ServerJsonRpcMessage {
		use rmcp::model::{LoggingLevel, LoggingMessageNotification, LoggingMessageNotificationParam};
		ServerJsonRpcMessage::notification(ServerNotification::LoggingMessageNotification(
			LoggingMessageNotification::new(LoggingMessageNotificationParam::new(
				LoggingLevel::Error,
				serde_json::Value::String(data.to_string()),
			)),
		))
	}

	fn elicit_request(id: i64, message: &str) -> ServerJsonRpcMessage {
		use rmcp::model::{ElicitRequest, ElicitRequestParams, ElicitationSchema, ServerRequest};
		ServerJsonRpcMessage::request(
			ServerRequest::ElicitRequest(ElicitRequest::new(
				ElicitRequestParams::FormElicitationParams {
					meta: None,
					message: message.to_string(),
					requested_schema: ElicitationSchema::new(Default::default()),
				},
			)),
			RequestId::Number(id),
		)
	}

	fn tool_result(id: i64, text: &str) -> ServerJsonRpcMessage {
		use rmcp::model::ContentBlock;
		ServerJsonRpcMessage::response(
			ServerResult::CallToolResult(CallToolResult::success(vec![ContentBlock::text(text)])),
			RequestId::Number(id),
		)
	}

	fn masking_guardrails() -> crate::mcp::guardrails::McpGuardrails {
		use crate::mcp::guardrails::{ExpressionAction, McpGuardrails};
		McpGuardrails {
			processors: vec![
				response_expression(
					"has(mcp.result.content)",
					ExpressionAction::Transform(guardrails_expr(
						"mcp.result.with(r, r.merge({'content': r.content.map(item, item.type == 'text' ? item.merge({'text': item.text.regexReplaceAll('secret-token', '[SECRET]')}) : item)}))",
					)),
				),
				response_expression(
					"(has(mcp.result.message) && mcp.result.message.contains('secret-token')) || (has(mcp.result.data) && mcp.result.data.contains('secret-token'))",
					ExpressionAction::Transform(guardrails_expr(
						"has(mcp.result.message) && mcp.result.message.contains('secret-token') ? mcp.result.with(r, r.merge({'message': r.message.regexReplaceAll('secret-token', '[SECRET]')})) : mcp.result.with(r, r.merge({'data': r.data.regexReplaceAll('secret-token', '[SECRET]')}))",
					)),
				),
			],
		}
	}

	// Response-phase guardrails already see JSON-RPC results, including tool results
	// with isError. Errors, log notifications, and server-initiated requests carry
	// the same kind of content and have to be scrubbed too.
	#[tokio::test]
	async fn guardrails_scrub_errors_logs_and_server_requests() {
		let secret = "secret-token";
		let messages = drive_guardrails(
			masking_guardrails(),
			vec![
				ServerJsonRpcMessage::error(
					ErrorData::internal_error(format!("upstream leaked {secret}"), None),
					Some(RequestId::Number(1)),
				),
				progress_notification(&format!("progress {secret}")),
				logging_notification(&format!("log {secret}")),
				elicit_request(4, &format!("please confirm {secret}")),
				ServerJsonRpcMessage::request(
					rmcp::model::ServerRequest::PingRequest(Default::default()),
					RequestId::Number(5),
				),
				progress_notification("all good"),
				tool_result(6, &format!("tool {secret}")),
			],
		)
		.await;

		let rendered = serde_json::to_string(&messages).unwrap();
		assert!(
			!rendered.contains(secret),
			"guardrails forwarded server content: {rendered}"
		);
		assert_eq!(
			messages.len(),
			7,
			"content-free and clean messages stay: {rendered}"
		);
		assert_eq!(messages[0]["error"]["message"], "upstream leaked [SECRET]");
		assert_eq!(messages[0]["id"], 1);
		assert_eq!(messages[1]["method"], "notifications/progress");
		assert_eq!(messages[1]["params"]["message"], "progress [SECRET]");
		assert_eq!(messages[2]["method"], "notifications/message");
		assert_eq!(messages[2]["params"]["data"], "log [SECRET]");
		assert_eq!(messages[3]["method"], "elicitation/create");
		assert_eq!(messages[3]["id"], 4);
		assert_eq!(messages[3]["params"]["message"], "please confirm [SECRET]");
		assert_eq!(messages[4]["method"], "ping");
		assert_eq!(messages[5]["params"]["message"], "all good");
		assert_eq!(messages[6]["result"]["content"][0]["text"], "tool [SECRET]");
	}

	#[tokio::test]
	async fn guardrails_reject_errors_and_drop_non_terminal_server_messages() {
		use crate::mcp::guardrails::{ExpressionAction, McpGuardrails};
		let blocked = "DO_NOT_FORWARD";
		let messages = drive_guardrails(
			McpGuardrails {
				processors: vec![response_expression(
					"(has(mcp.result.message) && mcp.result.message.contains('DO_NOT_FORWARD')) || (has(mcp.result.data) && mcp.result.data.contains('DO_NOT_FORWARD'))",
					ExpressionAction::Reject("blocked".to_string()),
				)],
			},
			vec![
				ServerJsonRpcMessage::error(
					ErrorData::internal_error(blocked, None),
					Some(RequestId::Number(1)),
				),
				progress_notification(blocked),
				logging_notification(blocked),
				elicit_request(4, blocked),
				progress_notification("keep me"),
				tool_result(6, "ok"),
			],
		)
		.await;

		let rendered = serde_json::to_string(&messages).unwrap();
		assert!(
			!rendered.contains(blocked),
			"rejected server content was forwarded: {rendered}"
		);
		// The terminal error is still a response to the client call. A rejected log or
		// reverse request is not forwarded: injecting another JSON-RPC error would race
		// the real result that follows on this stream.
		assert_eq!(messages.len(), 3, "{rendered}");
		assert_eq!(messages[0]["id"], 1);
		assert_eq!(messages[0]["error"]["message"], "blocked");
		assert_eq!(messages[1]["params"]["message"], "keep me");
		assert_eq!(messages[2]["result"]["content"][0]["text"], "ok");
	}
}
