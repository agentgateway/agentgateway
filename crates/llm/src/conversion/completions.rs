use std::time::Instant;

use agent_core::strng;
use agent_http::Body;
use bytes::Bytes;
use http::Response;
use itertools::Itertools;
use tracing::debug;

use crate::{StreamingUsageGuard, logged_response_parsing, parse, types};

#[cfg(test)]
#[path = "completions_tests.rs"]
mod tests;

pub(crate) fn parse_chat_completion_error(
	bytes: &Bytes,
) -> Result<types::completions::typed::ChatCompletionErrorResponse, crate::AIError> {
	serde_json::from_slice::<types::completions::typed::ChatCompletionErrorResponse>(bytes)
		.map_err(logged_response_parsing(bytes))
}

/// Translate a Google error response into an OpenAI Chat Completions error response.
pub fn translate_google_error(bytes: &Bytes) -> Result<Bytes, crate::AIError> {
	let res = super::gemini::parse_google_error(bytes)?;
	let m = types::completions::typed::ChatCompletionErrorResponse {
		event_id: None,
		error: types::completions::typed::ChatCompletionError {
			r#type: Some(super::gemini::google_error_type(res.error.status.as_deref()).to_string()),
			message: res.error.message.clone(),
			param: None,
			code: res.error.status.clone().map(serde_json::Value::String),
			event_id: None,
		},
	};
	Ok(Bytes::from(
		serde_json::to_vec(&m).map_err(crate::AIError::ResponseMarshal)?,
	))
}

pub(crate) fn parse_data_url(url: &str) -> Option<(&str, &str)> {
	let raw = url.strip_prefix("data:")?;
	let (meta, data) = raw.split_once(',')?;
	// RFC 2397 allows media-type parameters before the encoding marker:
	// data:<mediatype>[;param=value]*;base64,<data>
	let idx = meta.len().checked_sub(";base64".len())?;
	if !meta.get(idx..)?.eq_ignore_ascii_case(";base64") {
		return None;
	}
	// Parameters such as charset are not part of the media type.
	let media_type = meta.get(..idx)?.split(';').next().unwrap_or_default();
	Some((media_type, data))
}

pub mod from_messages {
	use std::collections::{HashMap, HashSet};
	use std::time::Instant;

	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use serde_json::Value;
	use types::completions::typed as completions;
	use types::messages::typed as messages;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::parse::sse::SseJsonEvent;
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, logged_response_parsing, types};

	pub fn translate(req: &types::messages::Request) -> Result<Vec<u8>, AIError> {
		let xlated = translate_request(req)?;
		serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(
		req: &types::messages::Request,
	) -> Result<types::completions::typed::Request, AIError> {
		let mut dropped = ir::Drops::logged("messages request fields not sent to completions");
		let request = req.into_ir(&mut dropped)?;
		completions::Request::from_ir(request, (Default::default(), &mut dropped))
	}

	pub fn translate_response(bytes: &Bytes, model: &str) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		if resp.model.is_empty() {
			resp.model = model.to_string();
		}
		let provider_usage = resp.usage.as_ref().map(|u| super::super::ProviderUsage {
			input_tokens: u.prompt_tokens as u64,
			total_tokens: u.total_tokens as u64,
			reasoning_tokens: u
				.completion_tokens_details
				.as_ref()
				.and_then(|d| d.reasoning_tokens),
			// Messages has fewer tiers, so price at the one OpenAI reported.
			service_tier: resp.service_tier.as_ref().map(|tier| tier.as_str().into()),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let tool_calls = types::completions::typed_tool_calls(&resp);
		let anthropic = translate_response_internal(resp)?;
		let finish_reason = anthropic
			.stop_reason
			.as_ref()
			.and_then(crate::types::serialize_str);
		Ok(Box::new(super::super::ProviderResponse {
			response: anthropic,
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::Provider {
				tool_calls,
				finish_reason,
			},
		}))
	}

	/// First string among the candidate extension values, in precedence order.
	/// Integers (stop token ids) and empty strings are not stop sequences.
	pub(crate) fn stop_sequence_from_fields<'a>(
		candidates: impl IntoIterator<Item = Option<&'a Value>>,
	) -> Option<String> {
		candidates
			.into_iter()
			.flatten()
			.filter_map(|v| v.as_str())
			.find(|s| !s.is_empty())
			.map(str::to_owned)
	}

	/// The stop sequence an engine reports on a buffered or streamed choice, if
	/// any: vLLM uses `stop_reason`; SGLang uses `matched_stop`.
	pub(crate) fn choice_stop_sequence(rest: &Value) -> Option<String> {
		stop_sequence_from_fields([rest.get("stop_reason"), rest.get("matched_stop")])
	}

	pub(crate) fn translate_response_internal(
		resp: completions::Response,
	) -> Result<messages::MessagesResponse, AIError> {
		let mut dropped = ir::Drops::logged("completions reply fields not sent to messages");
		let reply = resp.into_ir(&mut dropped)?;
		let Ok(response) =
			messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
		Ok(response)
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		#[derive(Debug)]
		struct PendingToolCall {
			id: Option<String>,
			name: Option<String>,
			pending_json: String,
			arguments: String,
		}

		#[derive(Debug, Default)]
		struct StreamState {
			sent_message_start: bool,
			sent_message_stop: bool,
			sent_first_token: bool,
			last_token_at: Option<Instant>,
			next_block_index: usize,
			text_block_index: Option<usize>,
			thinking_block_index: Option<usize>,
			thinking_signature: Option<String>,
			tool_block_indices: HashMap<u32, usize>,
			open_tool_blocks: HashSet<u32>,
			pending_tool_calls: HashMap<u32, PendingToolCall>,
			pending_stop_reason: Option<messages::StopReason>,
			pending_stop_sequence: Option<String>,
			pending_usage: Option<completions::Usage>,
		}

		fn push_event(
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
			event: messages::MessagesStreamEvent,
		) {
			let name = event.event_name();
			events.push((name, event));
		}

		fn close_text_block(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
		) {
			if let Some(index) = state.text_block_index.take() {
				push_event(
					events,
					messages::MessagesStreamEvent::ContentBlockStop { index },
				);
			}
		}

		fn close_thinking_block(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
		) {
			if let Some(index) = state.thinking_block_index.take() {
				if let Some(signature) = state.thinking_signature.take() {
					push_event(
						events,
						messages::MessagesStreamEvent::ContentBlockDelta {
							index,
							delta: messages::ContentBlockDelta::SignatureDelta { signature },
						},
					);
				}
				push_event(
					events,
					messages::MessagesStreamEvent::ContentBlockStop { index },
				);
			}
		}

		fn open_thinking_block(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
		) -> usize {
			if let Some(index) = state.thinking_block_index {
				return index;
			}
			close_text_block(state, events);
			close_all_tool_blocks(state, events);
			let index = state.next_block_index;
			state.next_block_index += 1;
			state.thinking_block_index = Some(index);
			push_event(
				events,
				messages::MessagesStreamEvent::ContentBlockStart {
					index,
					content_block: messages::ContentBlock::Thinking {
						thinking: String::new(),
						signature: String::new(),
					},
				},
			);
			index
		}

		fn close_all_tool_blocks(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
		) {
			let mut blocks: Vec<(u32, usize)> = state
				.open_tool_blocks
				.iter()
				.filter_map(|tool_index| {
					state
						.tool_block_indices
						.get(tool_index)
						.map(|index| (*tool_index, *index))
				})
				.collect();
			blocks.sort_by_key(|(_, index)| *index);
			for (tool_index, index) in blocks {
				push_event(
					events,
					messages::MessagesStreamEvent::ContentBlockStop { index },
				);
				state.open_tool_blocks.remove(&tool_index);
			}
		}

		fn open_text_block(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
		) -> usize {
			if let Some(index) = state.text_block_index {
				return index;
			}
			close_all_tool_blocks(state, events);
			close_thinking_block(state, events);
			let index = state.next_block_index;
			state.next_block_index += 1;
			state.text_block_index = Some(index);
			push_event(
				events,
				messages::MessagesStreamEvent::ContentBlockStart {
					index,
					content_block: messages::ContentBlock::text("".to_string()),
				},
			);
			index
		}

		fn open_tool_block(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
			tool_index: u32,
			id: String,
			name: String,
		) -> usize {
			close_text_block(state, events);
			close_thinking_block(state, events);
			let index = *state
				.tool_block_indices
				.entry(tool_index)
				.or_insert_with(|| {
					let idx = state.next_block_index;
					state.next_block_index += 1;
					idx
				});

			// Keep each tool-use block open across interleaved deltas to avoid
			// emitting duplicate start events for the same block index.
			if state.open_tool_blocks.insert(tool_index) {
				push_event(
					events,
					messages::MessagesStreamEvent::ContentBlockStart {
						index,
						content_block: messages::ContentBlock::ToolUse {
							id,
							name,
							input: Value::Object(serde_json::Map::new()),
							cache_control: None,
						},
					},
				);
			}
			index
		}

		fn maybe_set_first_token(state: &mut StreamState, log: &StreamingUsageGuard) {
			let now = Instant::now();
			if !state.sent_first_token {
				state.sent_first_token = true;
				state.last_token_at = Some(now);
				log.update(|r| {
					r.response.first_token = Some(now);
				});
				return;
			}
			if let Some(prev) = state.last_token_at.replace(now) {
				let gap = now.duration_since(prev);
				log.update(|r| r.response.inter_chunk_latencies.record(gap));
			}
		}

		fn flush_message_end(
			state: &mut StreamState,
			events: &mut Vec<(&'static str, messages::MessagesStreamEvent)>,
			log: &StreamingUsageGuard,
			force: bool,
			log_tool_calls: bool,
		) {
			if state.sent_message_stop {
				return;
			}
			if !force && (state.pending_stop_reason.is_none() || state.pending_usage.is_none()) {
				return;
			}
			let usage = state.pending_usage.take();
			let cache_creation_input_tokens = usage.as_ref().and_then(|u| {
				u.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens)
					.map(|tokens| tokens as usize)
			});
			let cache_read_input_tokens = usage.as_ref().and_then(|u| {
				u.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cached_tokens)
					.or(u.cache_read_input_tokens)
					.map(|tokens| tokens as usize)
			});
			if let Some(usage) = &usage {
				log.update(|r| {
					r.response.input_tokens = Some(usage.prompt_tokens as u64);
					r.response.output_tokens = Some(usage.output_tokens() as u64);
					r.response.total_tokens = Some(usage.total_tokens as u64);
					r.response.reasoning_tokens = usage
						.completion_tokens_details
						.as_ref()
						.and_then(|d| d.reasoning_tokens);
					r.response.cache_creation_input_tokens =
						cache_creation_input_tokens.map(|tokens| tokens as u64);
					r.response.cached_input_tokens = cache_read_input_tokens.map(|tokens| tokens as u64);
				});
			}

			let stop_reason = match state.pending_stop_reason.take() {
				Some(stop_reason) => stop_reason,
				None if state.next_block_index > 0 => messages::StopReason::EndTurn,
				None => {
					tracing::warn!(
						"Completions stream ended without content or a finish reason during messages translation; emitting error event"
					);
					push_event(
						events,
						messages::MessagesStreamEvent::Error {
							error: messages::MessagesError {
								r#type: "api_error".to_string(),
								message: crate::conversion::EMPTY_STREAM_ERROR.to_string(),
							},
						},
					);
					state.sent_message_stop = true;
					return;
				},
			};
			let finish_reason = crate::types::serialize_str(&stop_reason);

			close_thinking_block(state, events);
			close_text_block(state, events);
			close_all_tool_blocks(state, events);

			let (input_tokens, output_tokens) = usage
				.as_ref()
				.map(|u| {
					(
						(u.prompt_tokens as usize)
							.saturating_sub(cache_creation_input_tokens.unwrap_or(0))
							.saturating_sub(cache_read_input_tokens.unwrap_or(0)),
						u.output_tokens() as usize,
					)
				})
				.unwrap_or((0, 0));

			push_event(
				events,
				messages::MessagesStreamEvent::MessageDelta {
					delta: messages::MessageDelta {
						stop_reason: Some(stop_reason),
						stop_sequence: state.pending_stop_sequence.take(),
					},
					usage: messages::MessageDeltaUsage {
						input_tokens: Some(input_tokens),
						output_tokens: Some(output_tokens),
						cache_creation_input_tokens,
						cache_read_input_tokens,
						..Default::default()
					},
				},
			);
			push_event(events, messages::MessagesStreamEvent::MessageStop);
			state.sent_message_stop = true;

			if log_tool_calls
				&& let Some(tool_parts) = super::finalize_streaming_tool_calls(
					state
						.pending_tool_calls
						.drain()
						.map(|(idx, call)| (idx, call.id, call.name, call.arguments)),
				) {
				let mut tool_parts = Some(tool_parts);
				let mut finish_reason = finish_reason;
				log.update(|r| {
					super::build_output_messages(&mut r.response, tool_parts.take(), finish_reason.take());
				});
			}
		}

		let mut state = StreamState::default();

		crate::parse::sse::json_transform_multi::<
			completions::StreamResponse,
			messages::MessagesStreamEvent,
			_,
		>(b, buffer_limit, move |evt| {
			let mut events: Vec<(&'static str, messages::MessagesStreamEvent)> = Vec::new();
			match evt {
				SseJsonEvent::Eof | SseJsonEvent::Error => return events,
				SseJsonEvent::Done => {
					flush_message_end(&mut state, &mut events, &log, true, log_content.tool_calls);
					return events;
				},
				SseJsonEvent::Data(Err(e)) => {
					tracing::debug!(
						"Failed to parse OpenAI stream response during translation: {}",
						e
					);
					return events;
				},
				SseJsonEvent::Data(Ok(f)) => {
					if !state.sent_message_start {
						state.sent_message_start = true;
						let mut message = messages::MessagesResponse::start(f.id.clone(), f.model.clone());
						message.usage.speed = f
							.service_tier
							.as_ref()
							.and_then(ir::completions::read_speed)
							.map(messages::Speed::from);
						push_event(
							&mut events,
							messages::MessagesStreamEvent::MessageStart { message },
						);

						log.update(|r| {
							r.response.provider_model = Some(strng::new(&f.model));
							r.response.response_id = Some(strng::new(&f.id));
						});
					}

					if let Some(usage) = f.usage {
						state.pending_usage = Some(usage);
					}

					if let Some(choice) = f.choices.first() {
						if let Some(thinking) = choice.delta.reasoning() {
							let index = open_thinking_block(&mut state, &mut events);
							maybe_set_first_token(&mut state, &log);
							push_event(
								&mut events,
								messages::MessagesStreamEvent::ContentBlockDelta {
									index,
									delta: messages::ContentBlockDelta::ThinkingDelta {
										thinking: thinking.to_string(),
									},
								},
							);
						}
						// The signature goes out when the block closes, as a Messages stream sends it.
						// Reasoning that is withheld arrives as a signature with no text, before any block
						// has been opened, and opens one of its own to carry it.
						if let Some(signature) = choice
							.delta
							.reasoning_signature
							.as_deref()
							.filter(|s| !s.is_empty())
							&& (state.thinking_block_index.is_some() || state.next_block_index == 0)
						{
							open_thinking_block(&mut state, &mut events);
							state.thinking_signature = Some(signature.to_string());
						}
						if let Some(content) = choice.delta.content.as_deref().filter(|s| !s.is_empty()) {
							let index = open_text_block(&mut state, &mut events);
							maybe_set_first_token(&mut state, &log);
							push_event(
								&mut events,
								messages::MessagesStreamEvent::ContentBlockDelta {
									index,
									delta: messages::ContentBlockDelta::TextDelta {
										text: content.to_string(),
									},
								},
							);
						}

						if let Some(tool_calls) = &choice.delta.tool_calls {
							for tool_call in tool_calls {
								let tool_index = tool_call.index;
								let (should_open, id, name, pending_json) = {
									let entry =
										state
											.pending_tool_calls
											.entry(tool_index)
											.or_insert(PendingToolCall {
												id: None,
												name: None,
												pending_json: String::new(),
												arguments: String::new(),
											});
									if let Some(id) = &tool_call.id {
										entry.id = Some(id.clone());
									}
									if let Some(function) = &tool_call.function {
										if let Some(name) = &function.name {
											entry.name = Some(name.clone());
										}
										if let Some(args) = &function.arguments {
											entry.pending_json.push_str(args);
											if log_content.tool_calls {
												entry.arguments.push_str(args);
											}
										}
									}

									let should_open = entry.name.is_some();
									let id = entry.id.clone();
									let name = entry.name.clone();
									let pending_json = if should_open && !entry.pending_json.is_empty() {
										Some(std::mem::take(&mut entry.pending_json))
									} else {
										None
									};
									(should_open, id, name, pending_json)
								};

								if should_open {
									let id = id.unwrap_or_else(|| format!("tool_call_{tool_index}"));
									let name = name.unwrap_or_default();
									let index = open_tool_block(&mut state, &mut events, tool_index, id, name);

									if let Some(pending_json) = pending_json {
										maybe_set_first_token(&mut state, &log);
										let delta = messages::ContentBlockDelta::InputJsonDelta {
											partial_json: pending_json,
										};
										push_event(
											&mut events,
											messages::MessagesStreamEvent::ContentBlockDelta { index, delta },
										);
									}
								}
							}
						}

						if let Some(finish_reason) = &choice.finish_reason {
							if let Some(reason) = crate::types::serialize_str(finish_reason) {
								log.update(|r| {
									r.response
										.set_finish_reason(choice.index as usize, reason.clone())
								});
							}
							let mut stop_reason = match finish_reason {
								completions::FinishReason::Stop => messages::StopReason::EndTurn,
								completions::FinishReason::Length => messages::StopReason::MaxTokens,
								completions::FinishReason::ToolCalls => messages::StopReason::ToolUse,
								completions::FinishReason::ContentFilter => messages::StopReason::Refusal,
								completions::FinishReason::FunctionCall => messages::StopReason::ToolUse,
							};
							// Same contract as the buffered path: a named stop sequence is
							// `stop_sequence`, not `end_turn`.
							if stop_reason == messages::StopReason::EndTurn
								&& let Some(seq) = choice_stop_sequence(&choice.rest)
							{
								stop_reason = messages::StopReason::StopSequence;
								state.pending_stop_sequence = Some(seq);
							}
							state.pending_stop_reason = Some(stop_reason);
						}
					}

					if state.pending_stop_reason.is_some() && state.pending_usage.is_some() {
						flush_message_end(&mut state, &mut events, &log, false, log_content.tool_calls);
					}
				},
			}
			events
		})
	}

	fn normalized_error_type(status: ::http::StatusCode, error_type: Option<&str>) -> &str {
		error_type.unwrap_or(match status {
			::http::StatusCode::BAD_REQUEST => "invalid_request_error",
			::http::StatusCode::UNAUTHORIZED | ::http::StatusCode::FORBIDDEN => "authentication_error",
			::http::StatusCode::NOT_FOUND => "not_found_error",
			::http::StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
			_ => "api_error",
		})
	}

	pub fn translate_error(bytes: &Bytes, status: ::http::StatusCode) -> Result<Bytes, AIError> {
		let mut res = super::parse_chat_completion_error(bytes)?;
		// Claude Code uses this marker to compact and retry a rejected prompt.
		// Do not override an existing capability marker or a different structured code.
		let context_overflow = status == ::http::StatusCode::BAD_REQUEST
			&& match res.error.code.as_ref().and_then(Value::as_str) {
				Some(code) => code == "context_length_exceeded",
				None => {
					let message = res.error.message.to_ascii_lowercase();
					[
						"prompt is too long",
						"input is too long for requested model",
						"exceeds the context window",
						"exceed context limit",
						"maximum context length is",
						"model's maximum context limit",
						"is longer than the model's context length",
						"input tokens exceed the configured limit",
						"exceeds the available context size",
					]
					.iter()
					.any(|pattern| message.contains(pattern))
				},
			};
		if context_overflow {
			res.error.r#type = Some("invalid_request_error".to_string());
			if !res.error.message.contains("capability_rejected:") {
				// Keep a whitespace boundary after the capability token.
				res.error.message = format!("capability_rejected: prompt_too_long {}", res.error.message);
			}
		}
		let m = messages::MessagesErrorResponse {
			r#type: "error".to_string(),
			error: messages::MessagesError {
				r#type: normalized_error_type(status, res.error.r#type.as_deref()).to_string(),
				message: res.error.message,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}
}

/// Build the observability tool-call content parts from accumulated streaming deltas,
/// keyed by tool-call index. Synthesizes an id when the provider omitted one,
/// and returns `None` when there are no tool calls.
pub(crate) fn finalize_streaming_tool_calls(
	entries: impl IntoIterator<Item = (u32, Option<String>, Option<String>, String)>,
) -> Option<Vec<crate::OutputMessagePart>> {
	let parts: Vec<crate::OutputMessagePart> = entries
		.into_iter()
		.sorted_by_key(|(idx, ..)| *idx)
		.map(|(idx, id, name, arguments)| {
			let arguments = match serde_json::from_str(&arguments) {
				Ok(arguments) => arguments,
				Err(_) if arguments.trim().is_empty() => serde_json::Value::Object(Default::default()),
				Err(_) => serde_json::Value::String(arguments),
			};
			crate::OutputMessagePart::ToolCall {
				id: id.unwrap_or_else(|| format!("tool_call_{idx}")).into(),
				name: name.unwrap_or_default().into(),
				arguments,
			}
		})
		.collect();
	(!parts.is_empty()).then_some(parts)
}

/// Builds `output_messages` on `LLMResponse` from accumulated tool call parts.
pub(crate) fn build_output_messages(
	response: &mut crate::LLMResponse,
	tool_parts: Option<Vec<crate::OutputMessagePart>>,
	finish_reason: Option<agent_core::strng::Strng>,
) {
	if let Some(content) = tool_parts.filter(|parts| !parts.is_empty()) {
		response.output_messages = Some(vec![crate::OutputMessage {
			role: agent_core::strng::literal!("assistant"),
			content,
			finish_reason,
		}]);
	}
}

pub fn passthrough_stream(
	mut log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
	resp: Response<Body>,
) -> Response<Body> {
	#[derive(Default)]
	struct PendingPassthroughToolCall {
		id: Option<String>,
		name: Option<String>,
		arguments: String,
	}

	fn finalize_tool_calls(
		pending: &mut std::collections::HashMap<u32, PendingPassthroughToolCall>,
	) -> Option<Vec<crate::OutputMessagePart>> {
		finalize_streaming_tool_calls(
			pending
				.drain()
				.map(|(idx, call)| (idx, call.id, call.name, call.arguments)),
		)
	}

	let mut completion = log_content.completion.then(String::new);
	let mut finish_reason = None;
	let mut pending_tool_calls: Option<std::collections::HashMap<u32, PendingPassthroughToolCall>> =
		log_content.tool_calls.then(std::collections::HashMap::new);
	let buffer_limit = agent_http::response_buffer_limit(&resp);
	resp.map(|b| {
		let mut last_token_at: Option<Instant> = None;
		parse::sse::json_passthrough::<types::completions::typed::StreamResponse>(
			b,
			buffer_limit,
			move |f| {
				match f {
					Some(Ok(f)) => {
						if let Some(reason) = f
							.choices
							.first()
							.and_then(|choice| choice.finish_reason.as_ref())
						{
							finish_reason = crate::types::serialize_str(reason);
						}
						for choice in &f.choices {
							if let Some(reason) = choice
								.finish_reason
								.as_ref()
								.and_then(crate::types::serialize_str)
							{
								log.update(|r| {
									r.response
										.set_finish_reason(choice.index as usize, reason.clone())
								});
							}
						}
						if let Some(c) = completion.as_mut()
							&& let Some(delta) = f.choices.first().and_then(|c| c.delta.content.as_deref())
						{
							c.push_str(delta);
						}
						if let Some(pending) = pending_tool_calls.as_mut()
							&& let Some(deltas) = f.choices.first().and_then(|c| c.delta.tool_calls.as_ref())
						{
							for chunk in deltas {
								let entry = pending.entry(chunk.index).or_default();
								if let Some(id) = &chunk.id {
									entry.id = Some(id.clone());
								}
								if let Some(function) = &chunk.function {
									if let Some(name) = &function.name {
										entry.name = Some(name.clone());
									}
									if let Some(args) = &function.arguments {
										entry.arguments.push_str(args);
									}
								}
							}
						}
						let now = Instant::now();
						let gap = last_token_at
							.replace(now)
							.map(|prev| now.duration_since(prev));
						log.update(|r| {
							match gap {
								None => r.response.first_token = Some(now),
								Some(gap) => r.response.inter_chunk_latencies.record(gap),
							}
							if r.response.provider_model.is_none() && !f.model.is_empty() {
								r.response.provider_model = Some(strng::new(&f.model));
							}
							if r.response.response_id.is_none() && !f.id.is_empty() {
								r.response.response_id = Some(strng::new(&f.id));
							}
							if r.response.service_tier.is_none()
								&& let Some(tier) = &f.service_tier
							{
								r.response.service_tier = Some(tier.as_str().into());
							}
						});
						if let Some(u) = f.usage {
							log.update(|r| {
								r.response.input_tokens = Some(u.prompt_tokens as u64);
								r.response.input_audio_tokens = u
									.prompt_tokens_details
									.as_ref()
									.and_then(|d| d.audio_tokens);
								r.response.output_tokens = Some(u.output_tokens() as u64);
								r.response.output_audio_tokens = u
									.completion_tokens_details
									.as_ref()
									.and_then(|d| d.audio_tokens);
								r.response.total_tokens = Some(u.total_tokens as u64);
								r.response.cached_input_tokens = u
									.prompt_tokens_details
									.as_ref()
									.and_then(|d| d.cached_tokens);
								r.response.cache_creation_input_tokens = u
									.prompt_tokens_details
									.as_ref()
									.and_then(|d| d.cache_write_tokens)
									.or(u.cache_creation_input_tokens);
								r.response.reasoning_tokens = u
									.completion_tokens_details
									.as_ref()
									.and_then(|d| d.reasoning_tokens);
								if let Some(c) = completion.take() {
									r.response.completion = Some(vec![c]);
								}
								let tool_parts = pending_tool_calls.as_mut().and_then(finalize_tool_calls);
								build_output_messages(&mut r.response, tool_parts, finish_reason.take());
							});

							log.report_usage();
						}
					},
					Some(Err(e)) => {
						debug!("failed to parse streaming response: {e}");
					},
					None => {
						// We are done, try to set completion if we haven't already
						// This is useful in case we never see "usage"
						log.update(|r| {
							if let Some(c) = completion.take() {
								r.response.completion = Some(vec![c]);
							}
							let tool_parts = pending_tool_calls.as_mut().and_then(finalize_tool_calls);
							build_output_messages(&mut r.response, tool_parts, finish_reason.take());
						});
					},
				}
			},
		)
	})
}
