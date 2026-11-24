#[cfg(test)]
#[path = "openai_compat_tests.rs"]
mod tests;

pub mod from_responses {
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::{AIError, json, types};

	pub struct TranslatedRequest {
		pub request: completions::Request,
		pub namespaces: NamespaceToolMap,
	}

	/// Translate an OpenAI Responses request into an OpenAI-compatible chat completions request.
	pub fn translate(req: &types::responses::Request) -> Result<Vec<u8>, AIError> {
		let translated = translate_request(req)?;
		serde_json::to_vec(&translated.request).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(req: &types::responses::Request) -> Result<TranslatedRequest, AIError> {
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Responses, err))?;
		let namespaces = NamespaceToolMap::rewrite_request(&mut typed)?;
		let mut dropped = ir::Drops::logged("responses request fields not sent to completions");
		let mut request = typed.into_ir(&mut dropped)?;
		require_media_in_user_messages(&request)?;
		require_image_urls(&request)?;
		// TODO(mk): Decide whether Chat Completions providers get an explicit `reasoning_effort: "none"`.
		if request
			.reasoning
			.effort
			.is_some_and(|effort| effort.value == ir::Effort::None)
		{
			request.reasoning.mode = None;
			request.reasoning.effort = None;
			dropped.unread("reasoning.effort");
		}
		// TODO(mk): Decide whether Chat Completions providers get unsigned reasoning as
		// `reasoning_content`.
		request.history.retain(|item| match &item.kind {
			ir::ItemKind::Reasoning { signature, .. } if signature.is_empty() => {
				dropped.unread(|| item.location.to_string());
				false
			},
			_ => true,
		});
		// Preserve the developer role for Responses instructions. The shared writer uses system.
		// TODO(mk): Move this role mapping into the shared conversion.
		if let Some(instructions) = request.instructions.take() {
			let ir::Instructions::Text(text) = instructions else {
				unreachable!("the Responses reader reads instructions as text");
			};
			let location = ir::Location {
				field: "instructions",
				index: 0,
				part: None,
				member: None,
			};
			request.history.insert(
				0,
				ir::Item {
					location,
					kind: ir::ItemKind::Message {
						role: ir::Role::Developer,
						parts: vec![(location, ir::Part::Text(text.into()))],
						plain: true,
					},
				},
			);
		}
		// Keep provider service-class selection under gateway control.
		let speed = request.speed.take();
		let service_tier = request.service_tier.take();
		if speed.is_some() || service_tier.is_some() {
			dropped.unread("service_tier");
		}
		let options = ir::completions::RequestOptions {
			keep_cache_breakpoints: true,
			separate_assistant_messages: true,
			keep_reasoning_effort: true,
		};
		Ok(TranslatedRequest {
			request: completions::Request::from_ir(request, (options, &mut dropped))?,
			namespaces,
		})
	}

	/// The Responses API itself rejects images and files outside user messages.
	fn require_media_in_user_messages(request: &ir::Request) -> Result<(), AIError> {
		let media_outside_user_message = request.history.iter().any(|item| match &item.kind {
			ir::ItemKind::Message { role, parts, .. } => {
				*role != ir::Role::User
					&& parts.iter().any(|(_, part)| {
						matches!(
							part,
							ir::Part::Image { .. } | ir::Part::Document(_) | ir::Part::File(_)
						)
					})
			},
			_ => false,
		});
		if media_outside_user_message {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"responses image and file inputs are allowed only in user messages"
			)));
		}
		Ok(())
	}

	/// Reject unresolved images so the provider cannot answer from an incomplete prompt.
	fn require_image_urls(request: &ir::Request) -> Result<(), AIError> {
		let has_image_without_url = request
			.history
			.iter()
			.filter_map(|item| match &item.kind {
				ir::ItemKind::Message { parts, .. } => Some(parts),
				_ => None,
			})
			.flatten()
			.any(|(_, part)| match part {
				ir::Part::Image { source, .. } => !matches!(source, ir::Source::Url(_)),
				_ => false,
			});
		if has_image_without_url {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses input_image requires image_url for Chat Completions"
			)));
		}
		Ok(())
	}
}

pub mod to_responses {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

	/// Translate an OpenAI-compatible chat completions response into an OpenAI Responses response.
	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		namespaces: Option<&crate::conversion::namespace_tools::NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		resp.model = model.to_string();
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let tool_calls = types::completions::typed_tool_calls(&resp);
		let mut dropped = ir::Drops::logged("completions reply fields not sent to responses");
		// Preserve empty replies on this route. The shared reader requires a choice.
		let reply = if resp.choices.is_empty() {
			ir::Reply {
				id: resp.id,
				model: resp.model,
				parts: Vec::new(),
				stop_reason: ir::StopReason::Completed,
				usage: resp.usage.as_ref().map(ir::Usage::from),
				speed: None,
				service_tier: None,
			}
		} else {
			resp.into_ir(&mut dropped)?
		};
		let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
		if let Some(namespaces) = namespaces {
			namespaces.restore_response(&mut typed);
		}
		let passthrough =
			json::convert::<_, types::responses::Response>(&typed).map_err(AIError::ResponseParsing)?;
		let finish_reason = Some(strng::new(&passthrough.status));
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: None,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::Provider {
				tool_calls,
				finish_reason,
			},
		}))
	}

	/// Namespaced calls go out under their namespace and own name.
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::completions::StreamReader::new(log_content.tool_calls),
			ir::responses::StreamWriter::new(namespaces),
			log,
			log_content.completion,
			"completions stream fields not sent to responses",
		)
	}

	/// Records the first token time, or the gap since the previous token.
	fn record_token(last_token_at: &mut Option<Instant>, log: &StreamingUsageGuard) {
		let now = Instant::now();
		match last_token_at.replace(now) {
			None => log.update(|r| r.response.first_token = Some(now)),
			Some(prev) => {
				let gap = now.duration_since(prev);
				log.update(|r| r.response.inter_chunk_latencies.record(gap));
			},
		}
	}

	/// Emits the message's `output_item.added` the first time it is needed and returns its index.
	fn open_message(
		events: &mut Vec<(&'static str, responses::ResponseStreamEvent)>,
		sequence_number: &mut u64,
		message_output_index: &mut Option<u32>,
		next_output_index: &mut u32,
		message_item_id: &str,
	) -> u32 {
		*message_output_index.get_or_insert_with(|| {
			let output_index = *next_output_index;
			*next_output_index += 1;
			*sequence_number += 1;
			events.push((
				"event",
				responses::ResponseStreamEvent::ResponseOutputItemAdded(
					responses::ResponseOutputItemAddedEvent {
						sequence_number: *sequence_number,
						output_index,
						item: responses::OutputItem::Message(responses::OutputMessage {
							content: Vec::new(),
							id: message_item_id.to_string(),
							role: responses::AssistantRole::Assistant,
							phase: None,
							status: responses::OutputStatus::InProgress,
						}),
					},
				),
			));
			output_index
		})
	}

	#[allow(clippy::too_many_arguments)]
	fn flush_end(
		events: &mut Vec<(&'static str, responses::ResponseStreamEvent)>,
		sequence_number: &mut u64,
		tool_calls: &mut HashMap<u32, (String, String, String, u32)>,
		reasoning: &mut Option<(String, u32, String)>,
		pending_stop_reason: &mut Option<completions::FinishReason>,
		pending_usage: &mut Option<completions::Usage>,
		message_item_id: &str,
		message_output_index: &mut Option<u32>,
		next_output_index: &mut u32,
		sent_content_part: &bool,
		text: &str,
		log: &StreamingUsageGuard,
		response_builder: &types::responses::ResponseBuilder,
		completion: &mut Option<String>,
		logged_tool_calls: &mut Option<LoggedToolCalls>,
	) {
		use responses::{
			AssistantRole, FunctionToolCall, IncompleteDetails, InputTokenDetails, OutputContent,
			OutputItem, OutputMessage, OutputMessageContent, OutputStatus, OutputTextContent,
			OutputTokenDetails, ReasoningItem, ReasoningItemContent, ReasoningTextContent,
			ResponseContentPartDoneEvent, ResponseError, ResponseFunctionCallArgumentsDoneEvent,
			ResponseOutputItemDoneEvent, ResponseReasoningTextDoneEvent, ResponseStreamEvent,
			ResponseTextDoneEvent, ResponseUsage,
		};

		let stop_reason = pending_stop_reason.take();
		let usage = pending_usage.take();
		let response_status = match stop_reason.as_ref() {
			Some(completions::FinishReason::Stop)
			| Some(completions::FinishReason::ToolCalls)
			| Some(completions::FinishReason::FunctionCall)
			| None => responses::Status::Completed,
			Some(completions::FinishReason::Length) => responses::Status::Incomplete,
			Some(completions::FinishReason::ContentFilter) => responses::Status::Failed,
		};
		let finish_reason = crate::types::serialize_str(&response_status);
		let tool_parts = logged_tool_calls.as_mut().and_then(|logged_tool_calls| {
			crate::conversion::completions::finalize_streaming_tool_calls(
				logged_tool_calls
					.drain()
					.map(|(idx, (id, name, arguments))| (idx, id, name, arguments)),
			)
		});
		let mut tool_parts = tool_parts;
		let mut finish_reason = finish_reason;
		log.update(|r| {
			if let Some(completion) = completion.take() {
				r.response.completion = Some(vec![completion]);
			}
			crate::conversion::completions::build_output_messages(
				&mut r.response,
				tool_parts.take(),
				finish_reason.take(),
			);
		});

		// Finished items, sorted into output order below — what `response.completed` carries.
		let mut output: Vec<(u32, OutputItem)> = Vec::new();

		if let Some((item_id, output_index, text)) = reasoning.take() {
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseReasoningTextDone(ResponseReasoningTextDoneEvent {
					sequence_number: *sequence_number,
					item_id: item_id.clone(),
					output_index,
					content_index: 0,
					text: text.clone(),
				}),
			));
			let item = OutputItem::Reasoning(ReasoningItem {
				id: Some(item_id),
				summary: vec![],
				content: Some(vec![ReasoningItemContent::ReasoningText(
					ReasoningTextContent { text },
				)]),
				encrypted_content: None,
				status: Some(OutputStatus::Completed),
			});
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
					sequence_number: *sequence_number,
					output_index,
					item: item.clone(),
				}),
			));
			output.push((output_index, item));
		}

		let message_output_index = open_message(
			events,
			sequence_number,
			message_output_index,
			next_output_index,
			message_item_id,
		);

		// Clients record items as their `output_item.done` arrives, so finish them in output
		// order: a tool call the model made after writing text must not finish before that text.
		let mut sorted_tools: Vec<_> = tool_calls.drain().collect();
		sorted_tools.sort_by_key(|(_, (_, _, _, output_index))| *output_index);
		let tools_after_message = sorted_tools.split_off(
			sorted_tools
				.partition_point(|(_, (_, _, _, output_index))| *output_index < message_output_index),
		);

		let finish_tool_call =
			|events: &mut Vec<(&'static str, ResponseStreamEvent)>,
			 sequence_number: &mut u64,
			 output: &mut Vec<(u32, OutputItem)>,
			 (item_id, name, buffer, output_index): (String, String, String, u32)| {
				*sequence_number += 1;
				events.push((
					"event",
					ResponseStreamEvent::ResponseFunctionCallArgumentsDone(
						ResponseFunctionCallArgumentsDoneEvent {
							sequence_number: *sequence_number,
							output_index,
							name: Some(name.clone()),
							item_id: item_id.clone(),
							arguments: buffer.clone(),
						},
					),
				));

				let item = OutputItem::FunctionCall(FunctionToolCall {
					arguments: buffer,
					call_id: item_id.clone(),
					namespace: None,
					name,
					caller: None,
					id: Some(item_id),
					status: Some(OutputStatus::Completed),
					r#async: None,
				});
				*sequence_number += 1;
				events.push((
					"event",
					ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
						sequence_number: *sequence_number,
						output_index,
						item: item.clone(),
					}),
				));
				output.push((output_index, item));
			};

		for (_, tool) in sorted_tools {
			finish_tool_call(events, sequence_number, &mut output, tool);
		}

		let mut content = Vec::new();
		if *sent_content_part {
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseOutputTextDone(ResponseTextDoneEvent {
					sequence_number: *sequence_number,
					item_id: message_item_id.to_string(),
					output_index: message_output_index,
					content_index: 0,
					text: text.to_string(),
					logprobs: None,
				}),
			));
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseContentPartDone(ResponseContentPartDoneEvent {
					sequence_number: *sequence_number,
					item_id: message_item_id.to_string(),
					output_index: message_output_index,
					content_index: 0,
					part: OutputContent::OutputText(OutputTextContent {
						annotations: Vec::new(),
						logprobs: None,
						text: text.to_string(),
					}),
				}),
			));
			content.push(OutputMessageContent::OutputText(OutputTextContent {
				annotations: Vec::new(),
				logprobs: None,
				text: text.to_string(),
			}));
		}

		let message = OutputItem::Message(OutputMessage {
			content,
			id: message_item_id.to_string(),
			role: AssistantRole::Assistant,
			phase: None,
			status: OutputStatus::Completed,
		});
		*sequence_number += 1;
		events.push((
			"event",
			ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
				sequence_number: *sequence_number,
				output_index: message_output_index,
				item: message.clone(),
			}),
		));
		output.push((message_output_index, message));

		for (_, tool) in tools_after_message {
			finish_tool_call(events, sequence_number, &mut output, tool);
		}
		output.sort_by_key(|(output_index, _)| *output_index);
		let output: Vec<OutputItem> = output.into_iter().map(|(_, item)| item).collect();

		if let Some(ref u) = usage {
			log.update(|r| {
				r.response.input_tokens = Some(u.prompt_tokens as u64);
				r.response.output_tokens = Some(u.output_tokens() as u64);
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
			});
		}

		let usage_obj = usage.map(|u| ResponseUsage {
			input_tokens: u.prompt_tokens,
			output_tokens: u.output_tokens(),
			total_tokens: u.total_tokens,
			input_tokens_details: InputTokenDetails {
				cached_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cached_tokens)
					.unwrap_or(0) as u32,
				cache_write_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens)
					.map(|tokens| tokens as i64),
				cache_write_tokens_details: None,
			},
			output_tokens_details: OutputTokenDetails {
				reasoning_tokens: u
					.completion_tokens_details
					.as_ref()
					.and_then(|d| d.reasoning_tokens)
					.unwrap_or(0) as u32,
			},
		});

		*sequence_number += 1;
		let mut done_event = match stop_reason {
			Some(completions::FinishReason::Stop)
			| Some(completions::FinishReason::ToolCalls)
			| Some(completions::FinishReason::FunctionCall)
			| None => response_builder.completed_event(*sequence_number, usage_obj),
			Some(completions::FinishReason::Length) => response_builder.incomplete_event(
				*sequence_number,
				usage_obj,
				IncompleteDetails {
					reason: "max_tokens".to_string(),
				},
			),
			Some(completions::FinishReason::ContentFilter) => response_builder.failed_event(
				*sequence_number,
				usage_obj,
				ResponseError {
					code: responses::ResponseErrorCode::Other("content_filter".to_string()),
					message: "Content filtered".to_string(),
					misalignment: None,
				},
			),
		};

		match &mut done_event {
			ResponseStreamEvent::ResponseCompleted(e) => e.response.output = output,
			ResponseStreamEvent::ResponseIncomplete(e) => e.response.output = output,
			ResponseStreamEvent::ResponseFailed(e) => e.response.output = output,
			_ => {},
		}

		events.push(("event", done_event));
	}
}
