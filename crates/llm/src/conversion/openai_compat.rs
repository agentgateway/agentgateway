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
		move_tool_output_media(&mut typed);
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

	/// Chat Completions tool messages carry only text, so images and files from tool outputs move
	/// to a user message after the consecutive tool outputs.
	fn move_tool_output_media(req: &mut responses::CreateResponse) {
		use responses::{CustomToolCallOutputOutput, FunctionCallOutput, InputItem, InputParam, Item};

		let InputParam::Items(items) = &mut req.input else {
			return;
		};
		let mut out = Vec::with_capacity(items.len());
		let mut media = Vec::new();
		for mut item in std::mem::take(items) {
			match &mut item {
				InputItem::Item(Item::FunctionCallOutput(output)) => {
					if let FunctionCallOutput::Content(parts) = &mut output.output
						&& take_media(parts, &mut media)
					{
						output.output = FunctionCallOutput::Text(String::new());
					}
				},
				InputItem::Item(Item::CustomToolCallOutput(output)) => {
					if let CustomToolCallOutputOutput::List(parts) = &mut output.output
						&& take_media(parts, &mut media)
					{
						output.output = CustomToolCallOutputOutput::Text(String::new());
					}
				},
				_ => flush_media(&mut out, &mut media),
			}
			out.push(item);
		}
		flush_media(&mut out, &mut media);
		*items = out;
	}

	/// Moves all but the text parts to `media` and reports whether that left no parts.
	fn take_media(
		parts: &mut Vec<responses::InputContent>,
		media: &mut Vec<responses::InputContent>,
	) -> bool {
		let (text, other): (Vec<_>, Vec<_>) = std::mem::take(parts)
			.into_iter()
			.partition(|part| matches!(part, responses::InputContent::InputText(_)));
		let moved = !other.is_empty();
		*parts = text;
		media.extend(other);
		moved && parts.is_empty()
	}

	fn flush_media(out: &mut Vec<responses::InputItem>, media: &mut Vec<responses::InputContent>) {
		if !media.is_empty() {
			out.push(responses::InputItem::from(responses::InputMessage {
				content: std::mem::take(media),
				role: responses::InputRole::User,
				status: None,
			}));
		}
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
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use rand::RngExt;
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::parse::sse::SseJsonEvent;
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	type LoggedToolCall = (Option<String>, Option<String>, String);
	type LoggedToolCalls = HashMap<u32, LoggedToolCall>;

	#[derive(serde::Deserialize)]
	struct StreamChunk {
		id: String,
		#[serde(default)]
		model: String,
		service_tier: Option<completions::ServiceTier>,
		usage: Option<completions::Usage>,
		choices: Vec<StreamChoice>,
	}

	#[derive(serde::Deserialize)]
	struct StreamChoice {
		#[serde(default)]
		index: u32,
		#[serde(default)]
		delta: completions::StreamResponseDelta,
		finish_reason: Option<StreamFinishReason>,
	}

	/// Copilot can send `"error"` in a stream chunk. Parse it here to emit
	/// `response.failed` and retain usage from the chunk.
	#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
	#[serde(rename_all = "snake_case")]
	enum StreamFinishReason {
		Error,
		#[serde(untagged)]
		Standard(completions::FinishReason),
	}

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
		// Preserve the reported total even when it differs from input plus output.
		let total_tokens = resp.usage.as_ref().map(|usage| usage.total_tokens);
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
		if let (Some(usage), Some(total_tokens)) = (typed.usage.as_mut(), total_tokens) {
			usage.total_tokens = total_tokens;
		}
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

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		use responses::{
			FunctionToolCall, OutputContent, OutputItem, OutputStatus, OutputTextContent, ReasoningItem,
			ResponseContentPartAddedEvent, ResponseFunctionCallArgumentsDeltaEvent,
			ResponseOutputItemAddedEvent, ResponseReasoningTextDeltaEvent, ResponseStreamEvent,
			ResponseTextDeltaEvent,
		};

		let mut last_token_at: Option<Instant> = None;
		let mut sent_created = false;
		let mut sent_content_part = false;
		let mut flushed = false;

		let mut sequence_number: u64 = 0;
		let response_id = format!("resp_{:016x}", rand::rng().random::<u64>());
		let message_item_id = format!("msg_{:016x}", rand::rng().random::<u64>());
		let mut response_builder: Option<types::responses::ResponseBuilder> = None;

		// Output indexes follow arrival order. The message opens lazily so reasoning, which streams
		// first, takes index 0 as it does in the Responses API.
		let mut next_output_index: u32 = 0;
		let mut message_output_index: Option<u32> = None;
		// (item_id, output_index, text)
		let mut reasoning: Option<(String, u32, String)> = None;
		let mut tool_calls: HashMap<u32, (String, String, String, u32)> = HashMap::new();
		// Gemini thought signatures, each as a finished reasoning item: (output_index, item).
		let mut signature_items: Vec<(u32, OutputItem)> = Vec::new();
		let mut logged_tool_calls: Option<LoggedToolCalls> = log_content.tool_calls.then(HashMap::new);
		let mut completion = log_content.completion.then(String::new);
		// The full text, for `output_text.done` and the finished items: clients
		// (the SDKs' `get_final_response()`) read those, not the deltas.
		let mut text = String::new();
		let mut pending_stop_reason = None;
		let mut pending_usage: Option<completions::Usage> = None;

		parse::sse::json_transform_multi::<StreamChunk, ResponseStreamEvent, _>(
			b,
			buffer_limit,
			move |evt| {
				let mut events: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();

				match evt {
					SseJsonEvent::Error => return events,
					SseJsonEvent::Eof if pending_stop_reason != Some(StreamFinishReason::Error) => {
						return events;
					},
					SseJsonEvent::Done | SseJsonEvent::Eof => {
						// Fall through to namespace restoration for the terminal events too.
						if !flushed {
							flushed = true;
							let response_builder = response_builder.get_or_insert_with(|| {
								types::responses::ResponseBuilder::new(response_id.clone(), String::new())
							});
							flush_end(
								&mut events,
								&mut sequence_number,
								&mut tool_calls,
								&mut signature_items,
								&mut reasoning,
								&mut pending_stop_reason,
								&mut pending_usage,
								&message_item_id,
								&mut message_output_index,
								&mut next_output_index,
								&sent_content_part,
								&text,
								&log,
								response_builder,
								&mut completion,
								&mut logged_tool_calls,
							);
						}
					},
					SseJsonEvent::Data(Err(e)) => {
						tracing::warn!(
							"Failed to parse OpenAI-compatible stream response during translation: {}",
							e
						);
						return events;
					},
					SseJsonEvent::Data(Ok(chunk)) => {
						if !sent_created {
							sent_created = true;
							let response_builder = response_builder.insert(
								types::responses::ResponseBuilder::new(response_id.clone(), chunk.model.clone()),
							);

							sequence_number += 1;
							events.push(("event", response_builder.created_event(sequence_number)));

							// `response.in_progress` follows `response.created` in the API's event order.
							sequence_number += 1;
							events.push((
								"event",
								ResponseStreamEvent::ResponseInProgress(responses::ResponseInProgressEvent {
									sequence_number,
									response: response_builder.response(
										responses::Status::InProgress,
										None,
										None,
										None,
									),
								}),
							));

							log.update(|r| {
								r.response.provider_model = Some(strng::new(&chunk.model));
								r.response.response_id = Some(strng::new(&chunk.id));
								if let Some(st) = &chunk.service_tier {
									r.response.service_tier = Some(strng::new(st.as_str()));
								}
							});
						}

						if let Some(usage) = chunk.usage {
							pending_usage = Some(usage);
						}

						if let Some(choice) = chunk.choices.first() {
							if let Some(delta) = choice.delta.reasoning() {
								let (item_id, output_index, reasoning_text) = reasoning.get_or_insert_with(|| {
									let item_id = format!("rs_{:016x}", rand::rng().random::<u64>());
									let output_index = next_output_index;
									next_output_index += 1;
									sequence_number += 1;
									events.push((
										"event",
										ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
											sequence_number,
											output_index,
											item: OutputItem::Reasoning(ReasoningItem {
												id: Some(item_id.clone()),
												summary: vec![],
												content: None,
												encrypted_content: None,
												status: Some(OutputStatus::InProgress),
											}),
										}),
									));
									(item_id, output_index, String::new())
								});
								reasoning_text.push_str(delta);

								record_token(&mut last_token_at, &log);

								sequence_number += 1;
								events.push((
									"event",
									ResponseStreamEvent::ResponseReasoningTextDelta(
										ResponseReasoningTextDeltaEvent {
											sequence_number,
											item_id: item_id.clone(),
											output_index: *output_index,
											content_index: 0,
											delta: delta.to_string(),
										},
									),
								));
							}

							if let Some(content) = choice.delta.content.as_ref().filter(|c| !c.is_empty()) {
								if let Some(completion) = completion.as_mut() {
									completion.push_str(content);
								}
								text.push_str(content);
								let message_output_index = open_message(
									&mut events,
									&mut sequence_number,
									&mut message_output_index,
									&mut next_output_index,
									&message_item_id,
								);
								if !sent_content_part {
									sent_content_part = true;
									sequence_number += 1;
									events.push((
										"event",
										ResponseStreamEvent::ResponseContentPartAdded(ResponseContentPartAddedEvent {
											sequence_number,
											item_id: message_item_id.clone(),
											output_index: message_output_index,
											content_index: 0,
											part: OutputContent::OutputText(OutputTextContent {
												text: String::new(),
												annotations: Vec::new(),
												logprobs: None,
											}),
										}),
									));
								}

								record_token(&mut last_token_at, &log);

								sequence_number += 1;
								events.push((
									"event",
									ResponseStreamEvent::ResponseOutputTextDelta(ResponseTextDeltaEvent {
										sequence_number,
										item_id: message_item_id.clone(),
										output_index: message_output_index,
										content_index: 0,
										delta: content.clone(),
										logprobs: None,
									}),
								));
							}

							if let Some(tcs) = &choice.delta.tool_calls {
								// The message keeps its place ahead of the tool calls.
								open_message(
									&mut events,
									&mut sequence_number,
									&mut message_output_index,
									&mut next_output_index,
									&message_item_id,
								);
								for tc in tcs {
									let tool_index = tc.index;
									if let Some(logged_tool_calls) = logged_tool_calls.as_mut() {
										let logged_entry = logged_tool_calls.entry(tool_index).or_default();
										if let Some(id) = &tc.id {
											logged_entry.0 = Some(id.clone());
										}
										if let Some(function) = &tc.function {
											if let Some(name) = &function.name {
												logged_entry.1 = Some(name.clone());
											}
											if let Some(args) = &function.arguments {
												logged_entry.2.push_str(args);
											}
										}
									}

									let is_new = !tool_calls.contains_key(&tool_index);

									let entry = tool_calls.entry(tool_index).or_insert_with(|| {
										let item_id = format!("call_{:016x}", rand::rng().random::<u64>());
										if let Some(signature) = tc.thought_signature() {
											let output_index = next_output_index;
											next_output_index += 1;
											let reasoning_id = format!("rs_{:016x}", rand::rng().random::<u64>());
											let item = |status| {
												OutputItem::Reasoning(ReasoningItem {
													id: Some(reasoning_id.clone()),
													summary: vec![],
													content: None,
													encrypted_content: Some(
														crate::conversion::ir::ToolCallSignatureCarrier::encode(
															&item_id, signature,
														),
													),
													status: Some(status),
												})
											};
											sequence_number += 1;
											events.push((
												"event",
												ResponseStreamEvent::ResponseOutputItemAdded(
													ResponseOutputItemAddedEvent {
														sequence_number,
														output_index,
														item: item(OutputStatus::InProgress),
													},
												),
											));
											let done = item(OutputStatus::Completed);
											sequence_number += 1;
											events.push((
												"event",
												ResponseStreamEvent::ResponseOutputItemDone(
													responses::ResponseOutputItemDoneEvent {
														sequence_number,
														output_index,
														item: done.clone(),
													},
												),
											));
											signature_items.push((output_index, done));
										}
										let output_index = next_output_index;
										next_output_index += 1;
										(item_id, String::new(), String::new(), output_index)
									});

									if let Some(function) = &tc.function {
										if let Some(name) = &function.name {
											entry.1 = name.clone();
										}
										if let Some(args) = &function.arguments {
											entry.2.push_str(args);
										}
									}

									if is_new {
										record_token(&mut last_token_at, &log);

										sequence_number += 1;
										events.push((
											"event",
											ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
												sequence_number,
												output_index: entry.3,
												item: OutputItem::FunctionCall(FunctionToolCall {
													arguments: String::new(),
													call_id: entry.0.clone(),
													namespace: None,
													name: entry.1.clone(),
													caller: None,
													id: Some(entry.0.clone()),
													status: Some(OutputStatus::InProgress),
													r#async: None,
												}),
											}),
										));
									}

									if let Some(function) = &tc.function
										&& let Some(args) = &function.arguments
										&& !args.is_empty()
									{
										sequence_number += 1;
										events.push((
											"event",
											ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
												ResponseFunctionCallArgumentsDeltaEvent {
													sequence_number,
													item_id: entry.0.clone(),
													output_index: entry.3,
													delta: args.clone(),
												},
											),
										));
									}
								}
							}

							if let Some(reason) = &choice.finish_reason {
								pending_stop_reason = Some(*reason);
								if let Some(reason) = crate::types::serialize_str(reason) {
									log.update(|r| {
										r.response
											.set_finish_reason(choice.index as usize, reason.clone())
									});
								}
							}
						}

						if !flushed && pending_stop_reason.is_some() && pending_usage.is_some() {
							flushed = true;
							let response_builder = response_builder
								.as_ref()
								.expect("response builder is set after the first chunk");
							flush_end(
								&mut events,
								&mut sequence_number,
								&mut tool_calls,
								&mut signature_items,
								&mut reasoning,
								&mut pending_stop_reason,
								&mut pending_usage,
								&message_item_id,
								&mut message_output_index,
								&mut next_output_index,
								&sent_content_part,
								&text,
								&log,
								response_builder,
								&mut completion,
								&mut logged_tool_calls,
							);
						}
					},
				}

				if let Some(namespaces) = &namespaces {
					for (_, event) in &mut events {
						namespaces.restore_event(event);
					}
				}
				events
			},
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
		signature_items: &mut Vec<(u32, responses::OutputItem)>,
		reasoning: &mut Option<(String, u32, String)>,
		pending_stop_reason: &mut Option<StreamFinishReason>,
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
			Some(StreamFinishReason::Standard(
				completions::FinishReason::Stop
				| completions::FinishReason::ToolCalls
				| completions::FinishReason::FunctionCall,
			))
			| None => responses::Status::Completed,
			Some(StreamFinishReason::Standard(completions::FinishReason::Length)) => {
				responses::Status::Incomplete
			},
			Some(
				StreamFinishReason::Standard(completions::FinishReason::ContentFilter)
				| StreamFinishReason::Error,
			) => responses::Status::Failed,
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
		let mut output: Vec<(u32, OutputItem)> = std::mem::take(signature_items);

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

		if stop_reason != Some(StreamFinishReason::Error) {
			open_message(
				events,
				sequence_number,
				message_output_index,
				next_output_index,
				message_item_id,
			);
		}

		let mut sorted_tools: Vec<_> = tool_calls.drain().collect();
		sorted_tools.sort_by_key(|(_, (_, _, _, output_index))| *output_index);

		for (_, (item_id, name, buffer, output_index)) in sorted_tools {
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
		}

		if let Some(message_output_index) = *message_output_index {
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
			Some(StreamFinishReason::Standard(
				completions::FinishReason::Stop
				| completions::FinishReason::ToolCalls
				| completions::FinishReason::FunctionCall,
			))
			| None => response_builder.completed_event(*sequence_number, usage_obj),
			Some(StreamFinishReason::Standard(completions::FinishReason::Length)) => response_builder
				.incomplete_event(
					*sequence_number,
					usage_obj,
					IncompleteDetails {
						reason: "max_tokens".to_string(),
					},
				),
			Some(StreamFinishReason::Standard(completions::FinishReason::ContentFilter)) => {
				response_builder.failed_event(
					*sequence_number,
					usage_obj,
					ResponseError {
						code: responses::ResponseErrorCode::Other("content_filter".to_string()),
						message: "Content filtered".to_string(),
						misalignment: None,
						param: None,
						r#type: None,
					},
				)
			},
			Some(StreamFinishReason::Error) => response_builder.failed_event(
				*sequence_number,
				usage_obj,
				ResponseError {
					code: responses::ResponseErrorCode::ServerError,
					message: "Upstream chat completion ended with finish_reason: error".to_string(),
					misalignment: None,
					param: None,
					r#type: None,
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
