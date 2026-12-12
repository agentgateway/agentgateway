use std::collections::BTreeMap;
use std::time::Instant;

use agent_core::strng::{self, Strng};
use agent_http::Body;
use serde::Deserialize;

use crate::types::detect;
use crate::{OutputMessage, OutputMessagePart, StreamingUsageGuard, parse, types};

#[allow(clippy::large_enum_variant)] // The large variant is used 99% of the time so just always use it.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum StreamResponse {
	// Attempt to parse it properly
	Typed(types::responses::typed::ResponseStreamEvent),
	// Fallback to detect mode. This is useful if the provider breaks the spec (which happens with custom
	// providers but also OpenAI themselves, often)
	Raw(detect::StreamResponse),
}

pub fn passthrough_stream(
	b: Body,
	buffer_limit: usize,
	mut log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
) -> Body {
	let mut last_token_at: Option<Instant> = None;
	let mut completion = log_content.completion.then(String::new);
	let mut logged = crate::LogBudget::default();
	let mut tool_calls = log_content.tool_calls.then(BTreeMap::new);
	parse::sse::json_passthrough::<StreamResponse>(b, buffer_limit, move |event| {
		let Some(Ok(event)) = event else {
			// Stream ended ([DONE]): flush completion if not already set via ResponseCompleted
			if event.is_none() {
				log.update(|r| {
					if let Some(c) = completion.take() {
						r.response.completion = Some(vec![c]);
					}
					if r.response.output_messages.is_none() {
						r.response.output_messages = take_output_messages(&logged, &mut tool_calls, None);
					}
				});
			}
			return;
		};
		let event = match event {
			StreamResponse::Typed(e) => e,
			StreamResponse::Raw(raw) => {
				detect::amend_from_stream_response(&mut log, &raw);
				return;
			},
		};
		match event {
			types::responses::typed::ResponseStreamEvent::ResponseCreated(created) => {
				log.update(|r| {
					r.response.provider_model = Some(strng::new(&created.response.model));
					r.response.response_id = Some(strng::new(&created.response.id));
					r.response.service_tier = created
						.response
						.service_tier
						.as_ref()
						.and_then(types::serialize_str);
					if let Some(usage) = &created.response.usage {
						r.response.input_tokens = Some(u64::from(usage.input_tokens));
						r.response.output_tokens = Some(u64::from(usage.output_tokens));
						r.response.total_tokens = Some(u64::from(usage.total_tokens));
						r.response.cached_input_tokens =
							Some(u64::from(usage.input_tokens_details.cached_tokens));
						r.response.cache_creation_input_tokens = usage
							.input_tokens_details
							.cache_write_tokens
							.and_then(|tokens| u64::try_from(tokens).ok());
						r.response.cache_creation_12h_input_tokens = usage
							.input_tokens_details
							.cache_write_tokens_details
							.as_ref()
							.and_then(|d| d.ttl_12h_tokens)
							.and_then(|t| u64::try_from(t).ok());
						r.response.reasoning_tokens =
							Some(u64::from(usage.output_tokens_details.reasoning_tokens));
					}
				});
			},
			types::responses::typed::ResponseStreamEvent::ResponseOutputTextDelta(ref delta) => {
				log.update(|r| crate::conversion::record_token(&mut last_token_at, &mut r.response));
				if let Some(c) = completion.as_mut() {
					logged.append(c, &delta.delta);
				}
			},
			types::responses::typed::ResponseStreamEvent::ResponseOutputItemDone(done) => {
				if let Some(tool_calls) = tool_calls.as_mut()
					&& logged.admit(logged_tool_call_len(&done.item))
					&& let Some(part) = types::responses::output_item_tool_call_part(&done.item)
				{
					tool_calls.insert(done.output_index, part);
				}
			},
			types::responses::typed::ResponseStreamEvent::ResponseIncomplete(e) => {
				record_provider_response(&log, &e.response);
			},
			types::responses::typed::ResponseStreamEvent::ResponseFailed(e) => {
				record_provider_response(&log, &e.response);
			},
			types::responses::typed::ResponseStreamEvent::ResponseCompleted(completed) => {
				record_provider_response(&log, &completed.response);
				let finish_reason = types::serialize_str(&completed.response.status);
				log.update(|r| {
					r.response.provider_model = Some(strng::new(&completed.response.model));
					r.response.service_tier = completed
						.response
						.service_tier
						.as_ref()
						.and_then(types::serialize_str);
					if let Some(usage) = &completed.response.usage {
						r.response.input_tokens = Some(u64::from(usage.input_tokens));
						r.response.output_tokens = Some(u64::from(usage.output_tokens));
						r.response.total_tokens = Some(u64::from(usage.total_tokens));
						r.response.cached_input_tokens =
							Some(u64::from(usage.input_tokens_details.cached_tokens));
						r.response.cache_creation_input_tokens = usage
							.input_tokens_details
							.cache_write_tokens
							.and_then(|tokens| u64::try_from(tokens).ok());
						r.response.cache_creation_12h_input_tokens = usage
							.input_tokens_details
							.cache_write_tokens_details
							.as_ref()
							.and_then(|d| d.ttl_12h_tokens)
							.and_then(|t| u64::try_from(t).ok());
						r.response.reasoning_tokens =
							Some(u64::from(usage.output_tokens_details.reasoning_tokens));
					}
					if let Some(c) = completion.take() {
						r.response.completion = Some(vec![c]);
					}
					r.response.output_messages =
						take_output_messages(&logged, &mut tool_calls, finish_reason.clone());
				});
			},
			_ => {},
		}
	})
}

const LOGGED_CALL_BYTES: usize = std::mem::size_of::<(u32, OutputMessagePart)>();

/// What logging a finished tool call item keeps, in bytes.
fn logged_tool_call_len(item: &types::responses::typed::OutputItem) -> usize {
	use types::responses::typed::OutputItem;
	match item {
		OutputItem::FunctionCall(call) => {
			LOGGED_CALL_BYTES
				+ call.call_id.len()
				+ call.name.len()
				+ call
					.namespace
					.as_ref()
					.filter(|ns| !ns.is_empty())
					.map_or(0, |ns| {
						ns.len() + super::namespace_tools::NAMESPACE_SEPARATOR.len()
					})
				+ call.arguments.len()
		},
		OutputItem::CustomToolCall(call) => {
			LOGGED_CALL_BYTES + call.call_id.len() + call.name.len() + call.input.len()
		},
		_ => 0,
	}
}

#[test]
fn logged_calls_include_the_entry_and_namespace_separator() {
	let item = serde_json::from_value(serde_json::json!({
			"type":"function_call","name":"f","namespace":"ns","call_id":"c","arguments":"{}"
	}))
	.unwrap();
	assert_eq!(
		logged_tool_call_len(&item),
		std::mem::size_of::<(u32, OutputMessagePart)>() + "cns__f{}".len()
	);
}

pub(crate) fn record_provider_response(
	log: &StreamingUsageGuard,
	resp: &types::responses::typed::Response,
) {
	let reason = types::responses::typed_finish_reason(resp);
	log.update(|r| {
		r.response.response_id = Some(strng::new(&resp.id));
		if let Some(reason) = &reason {
			r.response.set_finish_reason(0, reason.clone());
		}
	});
}

pub(crate) fn take_output_messages(
	logged: &crate::LogBudget,
	tool_calls: &mut Option<BTreeMap<u32, OutputMessagePart>>,
	finish_reason: Option<Strng>,
) -> Option<Vec<OutputMessage>> {
	let calls = tool_calls.take()?;
	if logged.cut() {
		return None;
	}
	let content: Vec<_> = calls.into_values().collect();
	(!content.is_empty()).then(|| {
		vec![OutputMessage {
			role: strng::literal!("assistant"),
			content,
			finish_reason,
		}]
	})
}

pub mod from_messages {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use types::messages::typed as messages;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, logged_response_parsing, types};

	pub fn translate(req: &types::messages::Request) -> Result<Vec<u8>, AIError> {
		let xlated = translate_request(req)?;
		serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(
		req: &types::messages::Request,
	) -> Result<types::responses::Request, AIError> {
		let mut dropped = ir::Drops::logged("messages request fields not sent to responses");
		let request = req.into_ir(&mut dropped)?;
		let request = types::responses::Request::from_ir(request, &mut dropped)?;
		Ok(request)
	}

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<responses::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let provider_usage = resp.usage.as_ref().map(|u| super::super::ProviderUsage {
			input_tokens: u64::from(u.input_tokens),
			total_tokens: u64::from(u.total_tokens),
			reasoning_tokens: Some(u64::from(u.output_tokens_details.reasoning_tokens)),
			cache_creation_12h_input_tokens: u
				.input_tokens_details
				.cache_write_tokens_details
				.as_ref()
				.and_then(|d| d.ttl_12h_tokens)
				.and_then(|t| u64::try_from(t).ok()),
			// Messages has fewer tiers, so price at the one OpenAI reported.
			service_tier: resp.service_tier.as_ref().and_then(types::serialize_str),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons = types::responses::typed_finish_reason(&resp).map(|r| vec![r]);
		let mut dropped = ir::Drops::logged("responses reply fields not sent to messages");
		let reply = resp.into_ir(&mut dropped)?;
		let options = ir::messages::ReplyOptions {
			keep_unparsed_tool_input: true,
		};
		let Ok(response) = messages::MessagesResponse::from_ir(reply, (options, &mut dropped));
		Ok(Box::new(super::super::ProviderResponse {
			response,
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::responses::StreamReader::new(log_content.tool_calls),
			ir::messages::StreamWriter::new(),
			log,
			log_content.completion,
			"responses stream fields not sent to messages",
		)
	}

	pub fn translate_error(bytes: &Bytes, status: ::http::StatusCode) -> Result<Bytes, AIError> {
		crate::conversion::completions::from_messages::translate_error(bytes, status)
	}
}

pub mod from_generate_content {
	use agent_core::strng;
	use bytes::Bytes;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, logged_response_parsing, types};

	pub fn translate_request(
		req: &types::generate_content::RequestWithContext,
	) -> Result<types::responses::Request, AIError> {
		let mut dropped = ir::Drops::logged("gemini request fields not sent to responses");
		let request = req.into_ir(&mut dropped)?;
		types::responses::Request::from_ir(request, &mut dropped)
	}

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<responses::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let provider_usage = resp.usage.as_ref().map(|u| super::super::ProviderUsage {
			input_tokens: u.input_tokens as u64,
			total_tokens: u.total_tokens as u64,
			reasoning_tokens: Some(u.output_tokens_details.reasoning_tokens as u64),
			cache_creation_12h_input_tokens: u
				.input_tokens_details
				.cache_write_tokens_details
				.as_ref()
				.and_then(|d| d.ttl_12h_tokens)
				.map(|t| t as u64),
			service_tier: resp.service_tier.as_ref().and_then(types::serialize_str),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons = types::responses::typed_finish_reason(&resp).map(|r| vec![r]);
		let mut dropped = ir::Drops::logged("responses reply fields not sent to gemini");
		let reply = resp.into_ir(&mut dropped)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: super::super::generate_content::write_client_reply(reply, &mut dropped),
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}
}
