//! MCP Events (SEP-3415). rmcp carries the extension in its custom message variants.
use std::num::NonZeroU64;

use agent_core::strng::Strng;
use rmcp::model::{
	ClientRequest, CustomRequest, CustomResult, GetMeta, JsonObject, JsonRpcRequest, MetaObject,
	RequestId, RequestMetaObject, RequestParamsMeta, ResultType, ServerCapabilities,
	ServerJsonRpcMessage, ServerNotification, ServerResult,
};
use serde::{Deserialize, Serialize};

use super::handler::{
	ListCursor, Relay, incompatible_upstream_result, per_target_deduped, resource_name,
};
use super::mergestream::{MergeFn, Messages};
use super::upstream::{IncomingRequestContext, Upstream, UpstreamError};
use super::{ClientError, ResourceId, ResourceType};
use crate::http::sessionpersistence::Encoder;

pub(super) const EXTENSION: &str = "io.modelcontextprotocol/events";
pub(super) const LIST: &str = "events/list";
pub(super) const POLL: &str = "events/poll";
pub(super) const STREAM: &str = "events/stream";
pub(super) const SUBSCRIBE: &str = "events/subscribe";
pub(super) const UNSUBSCRIBE: &str = "events/unsubscribe";

pub(super) fn request_name(r: &CustomRequest) -> Option<&str> {
	#[derive(Deserialize)]
	struct EventName<'a> {
		name: &'a str,
	}
	match r.method.as_str() {
		POLL | STREAM | SUBSCRIBE | UNSUBSCRIBE => {
			Some(EventName::deserialize(r.params.as_ref()?).ok()?.name)
		},
		_ => None,
	}
}

pub(super) fn filter_capabilities(caps: &mut ServerCapabilities, modern: bool) {
	let Some(extensions) = &mut caps.extensions else {
		return;
	};
	if modern {
		// The gateway's subscriptions/listen filter supports core notifications only.
		if let Some(settings) = extensions.get_mut(EXTENSION) {
			settings.remove("listChanged");
		}
	} else {
		extensions.remove(EXTENSION);
		if extensions.is_empty() {
			caps.extensions = None;
		}
	}
}

#[serde_with::skip_serializing_none]
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EventParams {
	pub name: String,
	arguments: Option<JsonObject>,
	cursor: Option<String>,
	max_age_ms: Option<u64>,
	max_events: Option<NonZeroU64>,
	heartbeat_ms: Option<NonZeroU64>,
	#[serde(rename = "_meta")]
	meta: Option<RequestMetaObject>,
}

impl RequestParamsMeta for EventParams {
	fn meta(&self) -> Option<&RequestMetaObject> {
		self.meta.as_ref()
	}

	fn meta_mut(&mut self) -> &mut Option<RequestMetaObject> {
		&mut self.meta
	}
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum DeliveryMode {
	Poll,
	Push,
	#[serde(other)]
	Unsupported,
}

#[serde_with::skip_serializing_none]
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EventType {
	pub name: String,
	title: Option<String>,
	description: String,
	delivery: Vec<DeliveryMode>,
	input_schema: JsonObject,
	payload_schema: JsonObject,
	#[serde(rename = "_meta")]
	meta: Option<MetaObject>,
}

#[serde_with::skip_serializing_none]
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListEventsResult {
	#[serde(default)]
	result_type: ResultType,
	pub events: Vec<EventType>,
	pub next_cursor: Option<String>,
}

impl TryFrom<ServerResult> for ListEventsResult {
	type Error = ClientError;

	fn try_from(result: ServerResult) -> Result<Self, Self::Error> {
		let ServerResult::CustomResult(result) = result else {
			return Err(incompatible_upstream_result(LIST));
		};
		let mut page: Self = serde_json::from_value(result.0).map_err(ClientError::new)?;
		page.events.retain_mut(|event| {
			event
				.delivery
				.retain(|mode| !matches!(mode, DeliveryMode::Unsupported));
			!event.delivery.is_empty()
		});
		Ok(page)
	}
}

impl From<ListEventsResult> for ServerResult {
	fn from(page: ListEventsResult) -> Self {
		CustomResult(serde_json::to_value(page).expect("event list is JSON serializable")).into()
	}
}

#[serde_with::skip_serializing_none]
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct EventOccurrence {
	event_id: String,
	name: String,
	timestamp: String,
	data: JsonObject,
	#[serde(rename = "_meta")]
	meta: Option<MetaObject>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PollEventsResult {
	#[serde(default)]
	result_type: ResultType,
	events: Vec<EventOccurrence>,
	cursor: Option<String>,
	truncated: bool,
	has_more: bool,
	next_poll_ms: u64,
	#[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
	meta: Option<MetaObject>,
}

#[derive(Deserialize, Serialize)]
struct PushEvent {
	#[serde(flatten)]
	event: EventOccurrence,
	cursor: Option<String>,
}

pub(super) async fn list_target(
	target: &str,
	upstream: &Upstream,
	r: JsonRpcRequest<ClientRequest>,
	ctx: &IncomingRequestContext,
) -> Result<Messages, UpstreamError> {
	let empty = || Messages::from_result(r.id.clone(), ListEventsResult::default());
	if !matches!(upstream, Upstream::McpStreamable(_)) {
		return Ok(empty());
	}
	let mut discover = rmcp::model::DiscoverRequest::new(Default::default());
	discover.extensions.insert(r.request.get_meta().clone());
	let probe = JsonRpcRequest::new(
		RequestId::String("agw-discover-events".into()),
		discover.into(),
	);
	let response = upstream.generic_stream(target, probe, ctx).await?;
	match Relay::first_response(response).await? {
		Some(ServerResult::DiscoverResult(d))
			if d
				.capabilities
				.extensions
				.as_ref()
				.is_some_and(|ext| ext.contains_key(EXTENSION)) =>
		{
			upstream.generic_stream(target, r, ctx).await
		},
		Some(ServerResult::DiscoverResult(_)) | None => Ok(empty()),
		_ => Err(incompatible_upstream_result("server/discover").into()),
	}
}

impl Relay {
	pub(super) fn merge_events(&self, encoder: Encoder) -> Box<MergeFn> {
		let multiplex = self.is_multiplexing();
		let prefix = self.prefix_names();
		let dedup = self.needs_resolution();
		let policies = self.policies.clone();
		Box::new(move |results, cel| {
			let mut cursors = Vec::new();
			let per_target = per_target_deduped(
				results,
				dedup,
				|target, result| {
					let page = ListEventsResult::try_from(result)?;
					if let Some(cursor) = page.next_cursor {
						cursors.push(ListCursor {
							target_name: target.to_string(),
							cursor,
						});
					}
					Ok(page.events)
				},
				|event| &event.name,
			)?;
			let method = Strng::from(LIST);
			let mut out = Vec::new();
			for (target, events) in per_target {
				for mut event in events {
					if !policies.validate(
						&ResourceType::Event(ResourceId::new(target.to_string(), event.name.clone())),
						&method,
						cel,
					) {
						continue;
					}
					event.name = resource_name(prefix, &target, &event.name);
					out.push(event);
				}
			}
			Ok(
				ListEventsResult {
					events: out,
					next_cursor: ListCursor::encode(cursors, multiplex, &encoder)?,
					..Default::default()
				}
				.into(),
			)
		})
	}
}

/// Each poll or stream is scoped to one authorized upstream event.
pub(super) struct Delivery {
	upstream: String,
	downstream: String,
	stream_id: Option<RequestId>,
}

impl Delivery {
	pub fn from_request(
		r: &JsonRpcRequest<ClientRequest>,
		prefix: bool,
		target: &str,
	) -> Option<Self> {
		let ClientRequest::CustomRequest(req) = &r.request else {
			return None;
		};
		let name = request_name(req)?;
		Some(Self {
			upstream: name.to_owned(),
			downstream: resource_name(prefix, target, name),
			stream_id: (req.method == STREAM).then(|| r.id.clone()),
		})
	}

	fn rewrite_occurrence(&self, event: &mut EventOccurrence) -> Result<(), ClientError> {
		if event.name != self.upstream {
			return Err(incompatible_upstream_result("event name"));
		}
		event.name.clone_from(&self.downstream);
		Ok(())
	}

	pub fn rewrite(
		&self,
		mut message: ServerJsonRpcMessage,
	) -> Result<ServerJsonRpcMessage, ClientError> {
		match &mut message {
			ServerJsonRpcMessage::Response(resp) if self.stream_id.is_none() => {
				let ServerResult::CustomResult(result) = &mut resp.result else {
					return Err(incompatible_upstream_result(POLL));
				};
				let mut poll: PollEventsResult =
					serde_json::from_value(result.0.take()).map_err(ClientError::new)?;
				for event in &mut poll.events {
					self.rewrite_occurrence(event)?;
				}
				result.0 = serde_json::to_value(poll).map_err(ClientError::new)?;
			},
			ServerJsonRpcMessage::Response(resp) => {
				// rmcp represents both stream methods' final frame with this type.
				let ServerResult::SubscriptionsListenResult(result) = &resp.result else {
					return Err(incompatible_upstream_result(STREAM));
				};
				if self.stream_id.as_ref() != Some(&resp.id)
					|| result.meta.subscription_id() != self.stream_id
				{
					return Err(incompatible_upstream_result(STREAM));
				}
			},
			ServerJsonRpcMessage::Notification(n) => {
				let ServerNotification::CustomNotification(note) = &mut n.notification else {
					return Ok(message);
				};
				if !note.method.starts_with("notifications/events/") {
					return Ok(message);
				}
				let Some(id) = &self.stream_id else {
					return Err(incompatible_upstream_result(POLL));
				};
				if note.get_meta().subscription_id().as_ref() != Some(id) {
					return Err(incompatible_upstream_result(STREAM));
				}
				if note.method == "notifications/events/event" {
					let params = note
						.params
						.take()
						.ok_or_else(|| incompatible_upstream_result(STREAM))?;
					let mut push: PushEvent = serde_json::from_value(params).map_err(ClientError::new)?;
					self.rewrite_occurrence(&mut push.event)?;
					note.params = Some(serde_json::to_value(push).map_err(ClientError::new)?);
				}
			},
			_ => {},
		}
		Ok(message)
	}
}
