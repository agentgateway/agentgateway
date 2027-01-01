use std::collections::{BTreeMap, HashMap, HashSet};

use agent_core::strng::{self, Strng};
use rand::RngExt;
use serde_json::{Map, Value};

use super::decode::{read_incomplete_reason, read_service_tier};
use crate::conversion::ir::stream::{
	Ending, Event, Progress, ReadEvents, SseDecoder, Start, StreamState,
};
use crate::conversion::ir::{self, ProviderError, ProviderErrorKind, StopReason};
use crate::conversion::responses::{record_provider_response, take_output_messages};
use crate::types::responses::typed::{
	OutputContent, OutputItem, OutputMessageContent, Response, ResponseStreamEvent as Wire,
	ServiceTierResponses,
};
use crate::{LogBudget, OutputMessagePart, StreamingUsageGuard};

/// OpenAI finishes one output item at a time, so this many calls and refusal parts that have
/// streamed without finishing means a broken stream.
const MAX_UNFINISHED: usize = 256;

/// Reads Responses text, refusals, and function calls.
/// `[DONE]` can end a reply without a final response.
pub struct StreamReader {
	started: bool,
	failed: bool,
	/// The ID and model of the latest response the provider sent, for a reply that starts before
	/// `response.created`.
	id: Option<String>,
	model: Option<String>,
	emitted_tool_call: bool,
	emitted_refusal: bool,
	open_calls: HashMap<u32, Call>,
	/// Responses indexes all output items, but Chat Completions indexes only tool calls.
	next_call_index: u32,
	/// The text or refusal part whose text is going out, by output and content index.
	active_text_part: Option<(u32, u32)>,
	service_tier: Option<ServiceTierResponses>,
	sent_tier: Option<ServiceTierResponses>,
	/// Tracked until the output item finishes to avoid replaying the same refusal text.
	emitted_refusal_parts: HashSet<(u32, u32)>,
	/// The latest response the provider sent, until it is logged, and whether it was the last.
	unlogged: Option<(Response, bool)>,
	logged_tool_calls: Option<BTreeMap<u32, OutputMessagePart>>,
}

impl StreamReader {
	pub fn new(log_tool_calls: bool) -> Self {
		Self {
			started: false,
			failed: false,
			id: None,
			model: None,
			emitted_tool_call: false,
			emitted_refusal: false,
			open_calls: HashMap::new(),
			next_call_index: 0,
			active_text_part: None,
			service_tier: None,
			sent_tier: None,
			emitted_refusal_parts: HashSet::new(),
			unlogged: None,
			logged_tool_calls: log_tool_calls.then(BTreeMap::new),
		}
	}
}

impl ReadEvents for StreamReader {
	type Frames = SseDecoder;

	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError> {
		if self.failed {
			return Ok(Progress::More);
		}
		let emit = &mut emit;
		if data == b"[DONE]" {
			self.start(state, emit);
			// Without response.completed, writers still need a reason to finish a call or refusal.
			let reason =
				(self.emitted_tool_call || self.emitted_refusal).then_some(StopReason::Completed);
			return Ok(end(state, reason));
		}
		let Ok(wire) = serde_json::from_slice::<Wire>(data) else {
			state.drops.unread("event");
			return Ok(Progress::More);
		};
		// Keep reading response metadata so usage can still be logged after the client reply ends.
		if state.finished()
			&& !matches!(
				wire,
				Wire::ResponseCreated(_)
					| Wire::ResponseCompleted(_)
					| Wire::ResponseIncomplete(_)
					| Wire::ResponseFailed(_)
					| Wire::ResponseError(_)
			) {
			return Ok(Progress::More);
		}
		match wire {
			Wire::ResponseCreated(created) => {
				self.read_response(created.response, false, state);
				self.start(state, emit);
			},
			Wire::ResponseOutputItemAdded(added) => {
				self.start(state, emit);
				if let OutputItem::FunctionCall(call) = added.item {
					self.emitted_tool_call = true;
					let tracked = self.open_call(added.output_index);
					tracked.sent_id_and_name = true;
					let index = tracked.index;
					emit(
						Event::ToolDelta {
							index,
							id: Some(call.call_id),
							name: Some(call.name),
							arguments: None,
							signature: None,
						},
						state,
					);
				}
			},
			Wire::ResponseContentPartAdded(added) => {
				self.start(state, emit);
				let part = (added.output_index, added.content_index);
				match added.part {
					OutputContent::OutputText(_) => self.text(part, Event::Text("".into()), state, emit),
					OutputContent::Refusal(_) => self.text(part, Event::Refusal("".into()), state, emit),
					OutputContent::ReasoningText(_) => {
						state
							.drops
							.unread(|| format!("output[{}].content", added.output_index));
					},
				}
			},
			Wire::ResponseOutputTextDelta(delta) => {
				self.text(
					(delta.output_index, delta.content_index),
					Event::Text(delta.delta.into()),
					state,
					emit,
				);
			},
			Wire::ResponseOutputTextDone(done) => {
				let part = (done.output_index, done.content_index);
				self.finish_text(|text| text == part, state, emit);
			},
			Wire::ResponseRefusalDelta(delta) => {
				let part = (delta.output_index, delta.content_index);
				if !delta.delta.is_empty() {
					self.emitted_refusal_parts.insert(part);
				}
				self.text(part, Event::Refusal(delta.delta.into()), state, emit);
			},
			Wire::ResponseRefusalDone(done) => {
				self.finish_refusal(
					(done.output_index, done.content_index),
					&done.refusal,
					state,
					emit,
				);
			},
			Wire::ResponseContentPartDone(done) => {
				let part = (done.output_index, done.content_index);
				match done.part {
					OutputContent::Refusal(refusal) => {
						self.finish_refusal(part, &refusal.refusal, state, emit);
					},
					_ => self.finish_text(|text| text == part, state, emit),
				}
			},
			Wire::ResponseFunctionCallArgumentsDelta(delta) => {
				self.start(state, emit);
				let call = self.open_call(delta.output_index);
				call.sent_arguments |= !delta.delta.is_empty();
				let index = call.index;
				emit(
					Event::ToolDelta {
						index,
						id: None,
						name: None,
						arguments: Some(delta.delta.into()),
						signature: None,
					},
					state,
				);
			},
			// The call's ID comes only with its item, so the name waits for that too.
			Wire::ResponseFunctionCallArgumentsDone(done) => {
				self.start(state, emit);
				let call = self.open_call(done.output_index);
				if let Some(arguments) = call.unsent_arguments(done.arguments) {
					let index = call.index;
					emit(
						Event::ToolDelta {
							index,
							id: None,
							name: None,
							arguments: Some(arguments.into()),
							signature: None,
						},
						state,
					);
				}
			},
			Wire::ResponseOutputItemDone(done) => match done.item {
				OutputItem::FunctionCall(call) => {
					if let Some(calls) = &mut self.logged_tool_calls
						&& state.logged.admit(
							std::mem::size_of::<(u32, OutputMessagePart)>()
								+ call.call_id.len()
								+ call.name.len()
								+ call.arguments.len(),
						) {
						let arguments =
							serde_json::from_str(&call.arguments).unwrap_or_else(|_| Value::Object(Map::new()));
						calls.insert(
							done.output_index,
							OutputMessagePart::ToolCall {
								id: strng::new(&call.call_id),
								name: strng::new(&call.name),
								arguments,
							},
						);
					}
					self.start(state, emit);
					self.emitted_tool_call = true;
					let tracked = self.open_call(done.output_index);
					let arguments = tracked.unsent_arguments(call.arguments);
					let Call {
						index,
						sent_id_and_name,
						..
					} = *tracked;
					self.open_calls.remove(&done.output_index);
					let (id, name) = if sent_id_and_name {
						(None, None)
					} else {
						(Some(call.call_id), Some(call.name))
					};
					if id.is_some() || arguments.is_some() {
						emit(
							Event::ToolDelta {
								index,
								id,
								name,
								arguments: arguments.map(Into::into),
								signature: None,
							},
							state,
						);
					}
					emit(Event::ToolDone { index }, state);
				},
				OutputItem::Message(message) => {
					for (content, part) in message.content.iter().enumerate() {
						if let OutputMessageContent::OutputText(text) = part
							&& !text.annotations.is_empty()
						{
							state.drops.unread(|| {
								format!(
									"output[{}].content[{content}].annotations",
									done.output_index
								)
							});
						}
					}
					self.finish_text(|(output, _)| output == done.output_index, state, emit);
					self
						.emitted_refusal_parts
						.retain(|&(output, _)| output != done.output_index);
				},
				_ => state
					.drops
					.unread(|| format!("output[{}]", done.output_index)),
			},
			Wire::ResponseCompleted(completed) => {
				self.read_response(completed.response, true, state);
				self.start(state, emit);
				self.send_final_tier(state, emit);
				return Ok(end(state, Some(StopReason::Completed)));
			},
			Wire::ResponseIncomplete(incomplete) => {
				let reason = match &incomplete.response.incomplete_details {
					// Match the buffered fallback when the provider omits the reason.
					None => Some(StopReason::Length),
					Some(details) => read_incomplete_reason(&details.reason).ok(),
				};
				self.read_response(incomplete.response, true, state);
				self.start(state, emit);
				self.send_final_tier(state, emit);
				return Ok(end(state, reason));
			},
			Wire::ResponseFailed(failed) => {
				let error = failed.response.error.as_ref().map(|error| {
					let code = serde_json::to_value(&error.code).ok();
					provider_error(code.as_ref().and_then(Value::as_str), error.message.clone())
				});
				self.read_response(failed.response, true, state);
				self.failed = true;
				return Err(
					error.unwrap_or_else(|| provider_error(None, "responses stream failed".into())),
				);
			},
			Wire::ResponseError(error) => {
				self.failed = true;
				return Err(provider_error(error.code.as_deref(), error.message));
			},
			Wire::ResponseInProgress(_)
			| Wire::ResponseReasoningTextDelta(_)
			| Wire::ResponseReasoningTextDone(_) => {},
		}
		if self.open_calls.len() + self.emitted_refusal_parts.len() > MAX_UNFINISHED {
			return Err(ProviderError {
				kind: ProviderErrorKind::Server,
				message: format!(
					"More than {MAX_UNFINISHED} streamed calls and refusal parts are unfinished"
				),
			});
		}
		Ok(Progress::More)
	}

	/// The reply's ID and model are logged from each response the provider sends.
	fn log_start(_start: &Start, _log: &StreamingUsageGuard) {}

	fn log_read(&mut self, log: &StreamingUsageGuard) {
		let Some((response, terminal)) = self.unlogged.take() else {
			return;
		};
		log_response(log, &response);
		if terminal {
			record_provider_response(log, &response);
		}
	}

	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget, ending: Option<Strng>) {
		let mut calls = take_output_messages(logged, &mut self.logged_tool_calls, ending);
		if calls.is_some() {
			log.update(|r| r.response.output_messages = calls.take());
		}
	}
}

impl StreamReader {
	/// Output or a terminal event can arrive without `response.created`.
	fn start(&mut self, state: &mut StreamState, emit: &mut impl FnMut(Event<'_>, &mut StreamState)) {
		if std::mem::replace(&mut self.started, true) {
			return;
		}
		self.sent_tier.clone_from(&self.service_tier);
		let (speed, service_tier) = read_service_tier(self.service_tier.as_ref());
		emit(
			Event::Start(Start {
				id: self
					.id
					.clone()
					.unwrap_or_else(|| format!("msg_{:016x}", rand::rng().random::<u64>())),
				model: self.model.clone().unwrap_or_default(),
				speed,
				service_tier,
			}),
			state,
		);
	}

	fn send_final_tier(
		&mut self,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		if self.service_tier == self.sent_tier {
			return;
		}
		self.sent_tier.clone_from(&self.service_tier);
		let (speed, service_tier) = read_service_tier(self.service_tier.as_ref());
		emit(
			Event::ServiceTier {
				speed,
				service_tier,
			},
			state,
		);
	}

	fn read_response(&mut self, response: Response, terminal: bool, state: &mut StreamState) {
		// Until the reply ends, `auto` only means OpenAI has not said which tier it used.
		if let Some(tier) = &response.service_tier
			&& (terminal || *tier != ServiceTierResponses::Auto)
		{
			self.service_tier = Some(tier.clone());
		}
		self.id = Some(response.id.clone());
		self.model = Some(response.model.clone());
		if let Some(usage) = &response.usage {
			state.usage = Some(ir::Usage::from(usage));
		}
		self.unlogged = Some((response, terminal));
	}

	fn text(
		&mut self,
		part: (u32, u32),
		event: Event<'_>,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		self.start(state, emit);
		self.emitted_refusal |= matches!(event, Event::Refusal(_));
		if let Some(previous) = self.active_text_part.replace(part)
			&& previous != part
		{
			emit(Event::TextDone, state);
		}
		emit(event, state);
	}

	fn finish_text(
		&mut self,
		finished: impl FnOnce((u32, u32)) -> bool,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		if self.active_text_part.is_some_and(finished) {
			self.active_text_part = None;
			emit(Event::TextDone, state);
		}
	}

	/// The final refusal repeats the deltas, so its text goes out only when none did.
	fn finish_refusal(
		&mut self,
		part: (u32, u32),
		refusal: &str,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		if !refusal.is_empty() && self.emitted_refusal_parts.insert(part) {
			self.text(part, Event::Refusal(refusal.into()), state, emit);
		}
		self.finish_text(|text| text == part, state, emit);
	}

	fn open_call(&mut self, output_index: u32) -> &mut Call {
		self.open_calls.entry(output_index).or_insert_with(|| {
			let index = self.next_call_index;
			self.next_call_index += 1;
			Call {
				index,
				sent_id_and_name: false,
				sent_arguments: false,
			}
		})
	}
}

#[derive(Clone, Copy)]
struct Call {
	index: u32,
	sent_id_and_name: bool,
	sent_arguments: bool,
}

impl Call {
	/// The final arguments repeat any streamed deltas.
	fn unsent_arguments(&mut self, arguments: String) -> Option<String> {
		(!arguments.is_empty() && !std::mem::replace(&mut self.sent_arguments, true))
			.then_some(arguments)
	}
}

fn end(state: &mut StreamState, reason: Option<StopReason>) -> Progress {
	state.ending = Some(Ok(Ending {
		reason,
		stop_details: None,
	}));
	Progress::Done
}

fn log_response(log: &StreamingUsageGuard, response: &Response) {
	let service_tier = response
		.service_tier
		.as_ref()
		.and_then(crate::types::serialize_str);
	log.update(|r| {
		r.response.provider_model = Some(strng::new(&response.model));
		r.response.response_id = Some(strng::new(&response.id));
		r.response.service_tier.clone_from(&service_tier);
		let Some(usage) = &response.usage else {
			return;
		};
		let details = &usage.input_tokens_details;
		r.response.input_tokens = Some(u64::from(usage.input_tokens));
		r.response.output_tokens = Some(u64::from(usage.output_tokens));
		r.response.total_tokens = Some(u64::from(usage.total_tokens));
		r.response.cached_input_tokens = Some(u64::from(details.cached_tokens));
		r.response.cache_creation_input_tokens = details
			.cache_write_tokens
			.and_then(|tokens| u64::try_from(tokens).ok());
		r.response.cache_creation_12h_input_tokens = details
			.cache_write_tokens_details
			.as_ref()
			.and_then(|details| details.ttl_12h_tokens)
			.and_then(|tokens| u64::try_from(tokens).ok());
		r.response.reasoning_tokens = Some(u64::from(usage.output_tokens_details.reasoning_tokens));
	});
}

fn provider_error(code: Option<&str>, message: String) -> ProviderError {
	let kind = match code {
		Some("rate_limit_exceeded") => ProviderErrorKind::RateLimited,
		Some("server_is_overloaded") => ProviderErrorKind::Overloaded,
		Some("insufficient_quota") => ProviderErrorKind::Billing,
		Some(code)
			if code == "context_length_exceeded"
				|| code.starts_with("invalid_")
				|| code.starts_with("image_") =>
		{
			ProviderErrorKind::Other("invalid_request_error".to_string())
		},
		_ => ProviderErrorKind::Server,
	};
	ProviderError { kind, message }
}

#[cfg(test)]
mod tests {
	use rstest::rstest;
	use serde_json::json;

	use super::*;

	#[test]
	fn releases_finished_calls_and_refusals() {
		let mut reader = StreamReader::new(false);
		let mut state = StreamState::default();
		for output in 0..=MAX_UNFINISHED {
			let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
				"name": "f", "arguments": "{}", "status": "completed"});
			let message = json!({"type": "message", "id": "msg_1", "role": "assistant",
				"status": "completed", "content": [{"type": "refusal", "refusal": "no"}]});
			for frame in [
				arguments(2 * output),
				item_done(2 * output, &call),
				refusal(2 * output + 1),
				item_done(2 * output + 1, &message),
			] {
				read(&mut reader, &mut state, &frame).unwrap();
			}
		}
		assert!(reader.open_calls.is_empty());
		assert!(reader.emitted_refusal_parts.is_empty());
	}

	#[rstest]
	#[case::calls(arguments)]
	#[case::refusals(refusal)]
	#[case::calls_and_refusals(|index| if index % 2 == 0 { arguments(index) } else { refusal(index) })]
	fn rejects_too_many_unfinished_items(#[case] frame: fn(usize) -> Value) {
		let mut reader = StreamReader::new(false);
		let mut state = StreamState::default();
		let mut unfinished = |index| read(&mut reader, &mut state, &frame(index));
		for output in 0..MAX_UNFINISHED {
			assert!(unfinished(output).is_ok());
		}
		let error = unfinished(MAX_UNFINISHED).err().unwrap();
		assert_eq!(
			error.message,
			"More than 256 streamed calls and refusal parts are unfinished"
		);
	}

	#[test]
	fn numbers_calls_consecutively_without_repeating_ids_or_names() {
		let mut reader = StreamReader::new(false);
		let mut state = StreamState::default();
		let call = |id: &str| {
			json!({"type": "function_call", "id": "fc_1", "call_id": id, "name": "f",
				"arguments": "{}", "status": "completed"})
		};
		let message = json!({"type": "message", "id": "msg_1", "role": "assistant",
			"status": "completed", "content": []});
		let mut frames = Vec::new();
		for (output, id) in [(1, "call_a"), (3, "call_b")] {
			frames.extend([
				item_done(output - 1, &message),
				json!({"type": "response.output_item.added", "sequence_number": 0,
					"output_index": output, "item": call(id)}),
				arguments(output),
				json!({"type": "response.function_call_arguments.done", "sequence_number": 0,
					"item_id": "fc_1", "output_index": output, "arguments": "{}"}),
				item_done(output, &call(id)),
			]);
		}
		frames.push(item_done(4, &call("call_c")));
		let mut events = Vec::new();
		for frame in frames {
			reader
				.read(frame.to_string().as_bytes(), &mut state, |event, _| {
					events.push(match event {
						Event::ToolDelta {
							index,
							id,
							name,
							arguments,
							..
						} => format!("{index} {id:?} {name:?} {arguments:?}"),
						Event::ToolDone { index } => format!("{index} done"),
						_ => return,
					});
				})
				.unwrap();
		}
		assert_eq!(
			events,
			[
				r#"0 Some("call_a") Some("f") None"#,
				r#"0 None None Some("{}")"#,
				"0 done",
				r#"1 Some("call_b") Some("f") None"#,
				r#"1 None None Some("{}")"#,
				"1 done",
				r#"2 Some("call_c") Some("f") Some("{}")"#,
				"2 done",
			]
		);
		assert!(reader.open_calls.is_empty());
	}

	fn arguments(output: usize) -> Value {
		json!({"type": "response.function_call_arguments.delta", "sequence_number": 0,
			"item_id": "fc_1", "output_index": output, "delta": "{}"})
	}

	fn refusal(output: usize) -> Value {
		json!({"type": "response.refusal.delta", "sequence_number": 0, "item_id": "msg_1",
			"output_index": output, "content_index": 0, "delta": "no"})
	}

	fn item_done(output: usize, item: &Value) -> Value {
		json!({"type": "response.output_item.done", "sequence_number": 0, "output_index": output,
			"item": item})
	}

	fn read(
		reader: &mut StreamReader,
		state: &mut StreamState,
		frame: &Value,
	) -> Result<Progress, ProviderError> {
		reader.read(frame.to_string().as_bytes(), state, |_, _| {})
	}
}
