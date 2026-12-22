use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use agent_core::strng::Strng;
use bytes::{BufMut, BytesMut};

use super::write::{
	incomplete_details, is_interrupted_call, response_usage, schema_enforcement_error,
	write_service_tier,
};
use super::{ReasoningCarrier, item_id};
use crate::conversion::ir::stream::{Ending, Event, Start, WriteEvents};
use crate::conversion::ir::{
	Drops, ProviderError, ProviderErrorKind, StopReason, ToolCallSignatureCarrier, Usage,
};
use crate::conversion::namespace_tools::NamespaceToolMap;
use crate::types::responses::ResponseBuilder;
use crate::types::responses::typed::{
	AssistantRole, FunctionToolCall, IncompleteDetails, OutputContent, OutputItem, OutputMessage,
	OutputMessageContent, OutputStatus, OutputTextContent, ReasoningItem, ReasoningItemContent,
	ReasoningTextContent, ResponseContentPartAddedEvent, ResponseContentPartDoneEvent, ResponseError,
	ResponseErrorCode, ResponseFunctionCallArgumentsDeltaEvent,
	ResponseFunctionCallArgumentsDoneEvent, ResponseInProgressEvent, ResponseOutputItemAddedEvent,
	ResponseOutputItemDoneEvent, ResponseReasoningTextDeltaEvent, ResponseReasoningTextDoneEvent,
	ResponseStreamEvent, ResponseTextDeltaEvent, ResponseTextDoneEvent, ResponseUsage, Status,
};

/// Clients read complete items at the end, so retain content even when logging is off.
/// Queue closing events by index to avoid buffering several copies of the same content.
pub struct StreamWriter {
	response: Option<ResponseBuilder>,
	namespaces: Option<Arc<NamespaceToolMap>>,
	sequence_number: u64,
	next_output_index: u32,
	message: Option<Message>,
	reasoning: Option<Reasoning>,
	calls: HashMap<u32, Call>,
	call_ids: HashSet<String>,
	/// The item the provider is still writing, which a cut reply leaves unfinished.
	open_item: Option<u32>,
	last_call: Option<u32>,
	finished_items: BTreeMap<u32, OutputItem>,
	queued_events: VecDeque<Closing>,
	held_bytes: usize,
	ended_as: Option<Status>,
	output: BytesMut,
}

struct Message {
	id: String,
	index: u32,
	text: String,
}

struct Reasoning {
	id: String,
	index: u32,
	text: String,
}

struct Call {
	id: String,
	call_id: String,
	index: u32,
	name: String,
	arguments: String,
}

enum Closing {
	RedactedAdded(u32),
	ContentDone(u32),
	PartDone(u32),
	ItemDone(u32),
	Ended(Box<Ended>),
}

struct Ended {
	terminal: Terminal,
	usage: Option<ResponseUsage>,
}

enum Terminal {
	Completed,
	Incomplete(IncompleteDetails),
	Failed(ResponseError),
}

impl StreamWriter {
	pub fn new(namespaces: Option<Arc<NamespaceToolMap>>) -> Self {
		Self {
			response: None,
			namespaces,
			sequence_number: 0,
			next_output_index: 0,
			message: None,
			reasoning: None,
			calls: HashMap::new(),
			call_ids: HashSet::new(),
			open_item: None,
			last_call: None,
			finished_items: BTreeMap::new(),
			queued_events: VecDeque::new(),
			held_bytes: 0,
			ended_as: None,
			output: BytesMut::new(),
		}
	}
}

impl WriteEvents for StreamWriter {
	fn write(&mut self, event: Event<'_>, drops: &mut Drops) -> bool {
		match event {
			Event::Start(_) if self.response.is_some() => {
				drops.unsupported("repeated start");
				false
			},
			Event::Start(Start {
				id,
				model,
				speed,
				service_tier,
			}) => {
				let id = if id.is_empty() { item_id("resp") } else { id };
				let mut response = ResponseBuilder::new(id, model);
				response.service_tier = write_service_tier(speed, service_tier, drops);
				self.open_response(response);
				false
			},
			Event::ServiceTier { .. } => {
				drops.unsupported("service_tier");
				false
			},
			Event::Reasoning(delta) => {
				self.ensure_response_open();
				let (id, index) = self.open_reasoning();
				self.open_item = Some(index);
				self.event(|sequence_number| {
					ResponseStreamEvent::ResponseReasoningTextDelta(ResponseReasoningTextDeltaEvent {
						sequence_number,
						item_id: id,
						output_index: index,
						content_index: 0,
						delta: delta.to_string(),
					})
				});
				if let Some(reasoning) = &mut self.reasoning {
					self.held_bytes += delta.len();
					reasoning.text.push_str(&delta);
				}
				true
			},
			// Each message holds one text part, so refusal text joins it.
			Event::Text(delta) | Event::Refusal(delta) => {
				self.ensure_response_open();
				let (id, index) = self.open_message();
				self.open_item = Some(index);
				if let Some(message) = &mut self.message {
					self.held_bytes += delta.len();
					message.text.push_str(&delta);
				}
				self.event(|sequence_number| {
					ResponseStreamEvent::ResponseOutputTextDelta(ResponseTextDeltaEvent {
						sequence_number,
						item_id: id,
						output_index: index,
						content_index: 0,
						delta: delta.into_owned(),
						logprobs: None,
					})
				});
				true
			},
			Event::ToolDelta {
				index: call_index,
				id,
				name,
				arguments,
				signature,
			} => {
				self.ensure_response_open();
				let opened_call = match self.calls.get_mut(&call_index) {
					Some(call) => {
						// The client already has the ID the call opened with.
						if id.is_some_and(|id| id != call.call_id) {
							drops.unsupported("late tool call id");
						}
						if let Some(name) = name {
							self.held_bytes = self.held_bytes - call.name.len() + name.len();
							call.name = name;
						}
						// Only a signature on the call's first delta can go out ahead of it.
						if signature.is_some() {
							drops.unsupported("tool call signature");
						}
						false
					},
					None => {
						self.open_call(call_index, id, name.unwrap_or_default(), signature);
						true
					},
				};
				// Buffered replies use call order even when the last delta belongs to an earlier call.
				self.open_item = self.last_call;
				let Some(arguments) = arguments.filter(|arguments| !arguments.is_empty()) else {
					return opened_call;
				};
				let call = self.calls.get_mut(&call_index).expect("the call opened");
				self.held_bytes += arguments.len();
				call.arguments.push_str(&arguments);
				let (item_id, output_index) = (call.id.clone(), call.index);
				self.event(|sequence_number| {
					ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
						ResponseFunctionCallArgumentsDeltaEvent {
							sequence_number,
							item_id,
							output_index,
							delta: arguments.into_owned(),
						},
					)
				});
				opened_call
			},
			Event::RedactedReasoning(data) => {
				self.ensure_response_open();
				self.finish_previous_item();
				self.add_redacted_reasoning(&data);
				self.open_item = None;
				false
			},
			// A signature delta ends the reasoning block even when the provider sends an empty signature.
			Event::Signature(signature) if signature.is_empty() => {
				self.end_reasoning(None);
				false
			},
			Event::Signature(signature) => {
				self.ensure_response_open();
				self.open_reasoning();
				self.end_reasoning(Some(&signature));
				false
			},
			// Text and calls finish as the next item starts or the reply ends.
			Event::TextDone | Event::ToolDone { .. } => false,
		}
	}

	/// Leave truncated replies open so clients can detect the interruption.
	fn finish(&mut self, ending: Option<Ending>, usage: Option<Usage>, drops: &mut Drops) {
		let Some(Ending { reason }) = ending else {
			return;
		};
		if let Some(StopReason::StopSequence(Some(_))) = reason {
			drops.unsupported("stop_sequence");
		}
		if usage.is_some_and(|usage| {
			usage.input_audio_tokens.is_some() || usage.output_audio_tokens.is_some()
		}) {
			drops.unsupported("usage audio tokens");
		}
		self.ensure_response_open();
		self.close_output(OutputStatus::Completed);
		let terminal = self.terminal(reason);
		self.queued_events.push_back(Closing::Ended(Box::new(Ended {
			terminal,
			usage: usage.map(|usage| response_usage(&usage)),
		})));
	}

	fn fail(&mut self, error: ProviderError, usage: Option<Usage>) {
		self.ensure_response_open();
		self.close_output(OutputStatus::Incomplete);
		self.mark_interrupted_items();
		let code = match error.kind {
			ProviderErrorKind::RateLimited => ResponseErrorCode::RateLimitExceeded,
			ProviderErrorKind::Overloaded | ProviderErrorKind::Server => ResponseErrorCode::ServerError,
			ProviderErrorKind::Billing => ResponseErrorCode::Other("insufficient_quota".to_string()),
			ProviderErrorKind::Other(kind) => ResponseErrorCode::Other(kind),
		};
		self.queued_events.push_back(Closing::Ended(Box::new(Ended {
			terminal: Terminal::Failed(ResponseError {
				code,
				message: error.message,
				misalignment: None,
				param: None,
				r#type: None,
			}),
			usage: usage.map(|usage| response_usage(&usage)),
		})));
	}

	fn write_queued(&mut self) -> bool {
		let Some(closing) = self.queued_events.pop_front() else {
			return false;
		};
		let sequence_number = self.sequence_number + 1;
		let event = match closing {
			Closing::RedactedAdded(output_index) => {
				let mut item = self.finished_items[&output_index].clone();
				let OutputItem::Reasoning(reasoning) = &mut item else {
					unreachable!("redacted reasoning is a reasoning item");
				};
				reasoning.status = Some(OutputStatus::InProgress);
				ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
					sequence_number,
					output_index,
					item,
				})
			},
			Closing::ContentDone(output_index) => content_done(
				&self.finished_items[&output_index],
				output_index,
				sequence_number,
			),
			Closing::PartDone(output_index) => {
				let OutputItem::Message(message) = &self.finished_items[&output_index] else {
					unreachable!("only the message has a content part");
				};
				ResponseStreamEvent::ResponseContentPartDone(ResponseContentPartDoneEvent {
					sequence_number,
					item_id: message.id.clone(),
					output_index,
					content_index: 0,
					part: OutputContent::OutputText(text_content(message_text(message).to_string())),
				})
			},
			Closing::ItemDone(output_index) => {
				ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
					sequence_number,
					output_index,
					item: self.finished_items[&output_index].clone(),
				})
			},
			Closing::Ended(ended) => {
				let Ended { terminal, usage } = *ended;
				let output = std::mem::take(&mut self.finished_items)
					.into_values()
					.collect();
				let response = self.response();
				let mut event = match terminal {
					Terminal::Completed => response.completed_event(sequence_number, usage),
					Terminal::Incomplete(details) => {
						response.incomplete_event(sequence_number, usage, details)
					},
					Terminal::Failed(error) => response.failed_event(sequence_number, usage, error),
				};
				let response = match &mut event {
					ResponseStreamEvent::ResponseCompleted(event) => &mut event.response,
					ResponseStreamEvent::ResponseIncomplete(event) => &mut event.response,
					ResponseStreamEvent::ResponseFailed(event) => &mut event.response,
					_ => unreachable!("a reply ends with its terminal response event"),
				};
				response.output = output;
				self.ended_as = Some(response.status.clone());
				event
			},
		};
		self.event(|_| event);
		true
	}

	fn started(&self) -> bool {
		self.response.is_some()
	}

	fn ending_name(&self) -> Option<Strng> {
		crate::types::serialize_str(self.ended_as.as_ref()?)
	}

	fn held_bytes(&self) -> usize {
		self.held_bytes
	}

	/// Including the buffered output in the failure would exceed the same limit.
	fn fail_too_large(&mut self) {
		self.message = None;
		self.reasoning = None;
		self.calls = HashMap::new();
		self.call_ids = HashSet::new();
		self.finished_items = BTreeMap::new();
		self.queued_events = VecDeque::new();
		self.held_bytes = 0;
		self.fail(
			ProviderError {
				kind: ProviderErrorKind::Server,
				message: crate::AIError::ResponseTooLarge.to_string(),
			},
			None,
		);
	}

	fn output(&mut self) -> &mut BytesMut {
		&mut self.output
	}
}

impl StreamWriter {
	fn open_response(&mut self, response: ResponseBuilder) {
		self.event(|sequence_number| response.created_event(sequence_number));
		self.event(|sequence_number| {
			ResponseStreamEvent::ResponseInProgress(ResponseInProgressEvent {
				sequence_number,
				response: response.response(Status::InProgress, None, None, None),
			})
		});
		self.response = Some(response);
	}

	// A missing or out-of-order message_start must still produce a response.created event.
	fn ensure_response_open(&mut self) {
		if self.response.is_none() {
			self.open_response(ResponseBuilder::new(item_id("resp"), String::new()));
		}
	}

	fn open_reasoning(&mut self) -> (String, u32) {
		if let Some(reasoning) = &self.reasoning {
			return (reasoning.id.clone(), reasoning.index);
		}
		self.finish_previous_item();
		let id = item_id("rs");
		let index = self.next_output_index();
		self.held_bytes += crate::conversion::HELD_ITEM_BYTES;
		self.item_added(
			index,
			OutputItem::Reasoning(ReasoningItem {
				id: Some(id.clone()),
				summary: Vec::new(),
				content: None,
				encrypted_content: None,
				status: Some(OutputStatus::InProgress),
			}),
		);
		self.reasoning = Some(Reasoning {
			id: id.clone(),
			index,
			text: String::new(),
		});
		(id, index)
	}

	fn open_message(&mut self) -> (String, u32) {
		if let Some(message) = &self.message {
			return (message.id.clone(), message.index);
		}
		self.finish_previous_item();
		let id = item_id("msg");
		let index = self.next_output_index();
		self.held_bytes += crate::conversion::HELD_ITEM_BYTES;
		self.item_added(
			index,
			OutputItem::Message(OutputMessage {
				content: Vec::new(),
				id: id.clone(),
				role: AssistantRole::Assistant,
				phase: None,
				status: OutputStatus::InProgress,
			}),
		);
		self.event(|sequence_number| {
			ResponseStreamEvent::ResponseContentPartAdded(ResponseContentPartAddedEvent {
				sequence_number,
				item_id: id.clone(),
				output_index: index,
				content_index: 0,
				part: OutputContent::OutputText(text_content(String::new())),
			})
		});
		self.message = Some(Message {
			id: id.clone(),
			index,
			text: String::new(),
		});
		(id, index)
	}

	/// The signature's reasoning item carries the call's ID so the client can send both back.
	///
	/// Clients match tool results by call ID, so a call whose ID is missing or repeated gets a new one.
	fn open_call(
		&mut self,
		call_index: u32,
		provider_id: Option<String>,
		name: String,
		signature: Option<String>,
	) {
		self.finish_previous_item();
		let call_id = provider_id
			.filter(|id| !id.is_empty() && !self.call_ids.contains(id))
			.unwrap_or_else(|| item_id("call"));
		self.call_ids.insert(call_id.clone());
		self.held_bytes += crate::conversion::HELD_ITEM_BYTES + 2 * call_id.len() + name.len();
		if let Some(signature) = signature {
			let index = self.next_output_index();
			let encrypted = ToolCallSignatureCarrier::encode(&call_id, &signature);
			self.held_bytes += crate::conversion::HELD_ITEM_BYTES + encrypted.len();
			let item = |status| {
				OutputItem::Reasoning(ReasoningItem {
					id: Some(item_id("rs")),
					summary: Vec::new(),
					content: None,
					encrypted_content: Some(encrypted.clone()),
					status: Some(status),
				})
			};
			let mut item = item(OutputStatus::InProgress);
			self.item_added(index, item.clone());
			if let OutputItem::Reasoning(reasoning) = &mut item {
				reasoning.status = Some(OutputStatus::Completed);
			}
			self.item_done(index, item.clone());
			self.finished_items.insert(index, item);
		}
		let id = item_id("fc");
		let index = self.next_output_index();
		self.last_call = Some(index);
		self.item_added(
			index,
			function_call(
				&id,
				&call_id,
				&name,
				String::new(),
				OutputStatus::InProgress,
			),
		);
		self.calls.insert(
			call_index,
			Call {
				id,
				call_id,
				index,
				name,
				arguments: String::new(),
			},
		);
	}

	/// Finishes the open message or reasoning and sends its closing events ahead of the item that
	/// starts next. Calls stay open because a provider can send parallel calls in turns.
	fn finish_previous_item(&mut self) {
		for index in [
			self.store_reasoning(None, OutputStatus::Completed),
			self.store_message(OutputStatus::Completed),
		]
		.into_iter()
		.flatten()
		{
			self.queue_done(index);
		}
		while self.write_queued() {}
	}

	/// The reasoning is sent as completed, so a cut that follows leaves no item open.
	fn end_reasoning(&mut self, signature: Option<&str>) {
		self.open_item = None;
		if let Some(index) = self.store_reasoning(signature, OutputStatus::Completed) {
			self.queue_done(index);
		}
	}

	fn store_reasoning(&mut self, signature: Option<&str>, status: OutputStatus) -> Option<u32> {
		let Reasoning { id, index, text } = self.reasoning.take()?;
		// Clients may omit visible reasoning text on replay.
		let encrypted_content = signature.map(|signature| {
			let carrier = ReasoningCarrier::Thinking {
				thinking: text.as_str(),
				signature,
			}
			.encode();
			self.held_bytes += carrier.len();
			carrier
		});
		let item = OutputItem::Reasoning(ReasoningItem {
			id: Some(id),
			summary: Vec::new(),
			content: (!text.is_empty()).then(|| {
				vec![ReasoningItemContent::ReasoningText(ReasoningTextContent {
					text,
				})]
			}),
			encrypted_content,
			status: Some(status),
		});
		self.finished_items.insert(index, item);
		Some(index)
	}

	fn store_message(&mut self, status: OutputStatus) -> Option<u32> {
		let Message { id, index, text } = self.message.take()?;
		let item = OutputItem::Message(OutputMessage {
			content: vec![OutputMessageContent::OutputText(text_content(text))],
			id,
			role: AssistantRole::Assistant,
			phase: None,
			status,
		});
		self.finished_items.insert(index, item);
		Some(index)
	}

	fn queue_done(&mut self, index: u32) {
		match &self.finished_items[&index] {
			OutputItem::Message(_) => self
				.queued_events
				.extend([Closing::ContentDone(index), Closing::PartDone(index)]),
			OutputItem::Reasoning(ReasoningItem { content: None, .. }) => {},
			_ => self.queued_events.push_back(Closing::ContentDone(index)),
		}
		self.queued_events.push_back(Closing::ItemDone(index));
	}

	fn add_redacted_reasoning(&mut self, data: &str) {
		let encrypted = ReasoningCarrier::RedactedThinking { data }.encode();
		self.held_bytes += crate::conversion::HELD_ITEM_BYTES + encrypted.len();
		let index = self.next_output_index();
		let item = OutputItem::Reasoning(ReasoningItem {
			id: Some(item_id("rs")),
			summary: Vec::new(),
			content: None,
			encrypted_content: Some(encrypted),
			status: Some(OutputStatus::Completed),
		});
		self.finished_items.insert(index, item);
		// Queue both events so the buffer limit is checked before exposing opaque data.
		self
			.queued_events
			.extend([Closing::RedactedAdded(index), Closing::ItemDone(index)]);
	}

	fn close_output(&mut self, status: OutputStatus) {
		let mut open: Vec<u32> = [
			self.store_reasoning(None, status),
			self.store_message(status),
		]
		.into_iter()
		.flatten()
		.collect();
		for Call {
			id,
			call_id,
			index,
			name,
			arguments,
		} in std::mem::take(&mut self.calls).into_values()
		{
			let item = function_call(&id, &call_id, &name, arguments, OutputStatus::Completed);
			self.finished_items.insert(index, item);
			open.push(index);
		}
		open.sort_unstable();
		for index in open {
			self.queue_done(index);
		}
	}

	fn terminal(&mut self, reason: Option<StopReason>) -> Terminal {
		if reason == Some(StopReason::SchemaEnforcementFailed) {
			self.mark_interrupted_items();
			return Terminal::Failed(schema_enforcement_error());
		}
		match reason.as_ref().and_then(incomplete_details) {
			None => Terminal::Completed,
			Some(details) => {
				self.mark_interrupted_items();
				Terminal::Incomplete(details)
			},
		}
	}

	/// Call this before the closing events go out, so they agree with the final response.
	fn mark_interrupted_items(&mut self) {
		for (index, item) in &mut self.finished_items {
			if self.open_item == Some(*index) || is_interrupted_call(item) {
				super::mark_incomplete(item);
			}
		}
	}

	const fn response(&self) -> &ResponseBuilder {
		self
			.response
			.as_ref()
			.expect("a reply opens before it ends")
	}

	fn item_added(&mut self, output_index: u32, item: OutputItem) {
		self.event(|sequence_number| {
			ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
				sequence_number,
				output_index,
				item,
			})
		});
	}

	fn item_done(&mut self, output_index: u32, item: OutputItem) {
		self.event(|sequence_number| {
			ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
				sequence_number,
				output_index,
				item,
			})
		});
	}

	const fn next_output_index(&mut self) -> u32 {
		let index = self.next_output_index;
		self.next_output_index += 1;
		index
	}

	fn event(&mut self, make: impl FnOnce(u64) -> ResponseStreamEvent) {
		self.sequence_number += 1;
		let mut event = make(self.sequence_number);
		if let Some(namespaces) = &self.namespaces {
			namespaces.restore_event(&mut event);
		}
		// Compact JSON escapes newlines in strings, so each event needs only one data line.
		self.output.extend_from_slice(b"event: event\ndata: ");
		serde_json::to_writer((&mut self.output).writer(), &event)
			.expect("Responses events contain only JSON values");
		self.output.extend_from_slice(b"\n\n");
	}
}

fn function_call(
	id: &str,
	call_id: &str,
	name: &str,
	arguments: String,
	status: OutputStatus,
) -> OutputItem {
	OutputItem::FunctionCall(FunctionToolCall {
		arguments,
		call_id: call_id.to_string(),
		namespace: None,
		name: name.to_string(),
		caller: None,
		id: Some(id.to_string()),
		status: Some(status),
		r#async: None,
	})
}

const fn text_content(text: String) -> OutputTextContent {
	OutputTextContent {
		text,
		annotations: Vec::new(),
		logprobs: None,
	}
}

fn content_done(item: &OutputItem, output_index: u32, sequence_number: u64) -> ResponseStreamEvent {
	match item {
		OutputItem::Reasoning(ReasoningItem {
			id: Some(id),
			content: Some(content),
			..
		}) => {
			let [ReasoningItemContent::ReasoningText(ReasoningTextContent { text })] = &content[..]
			else {
				unreachable!("finished reasoning has one text part");
			};
			ResponseStreamEvent::ResponseReasoningTextDone(ResponseReasoningTextDoneEvent {
				sequence_number,
				item_id: id.clone(),
				output_index,
				content_index: 0,
				text: text.clone(),
			})
		},
		OutputItem::FunctionCall(FunctionToolCall {
			id: Some(id),
			name,
			arguments,
			..
		}) => ResponseStreamEvent::ResponseFunctionCallArgumentsDone(
			ResponseFunctionCallArgumentsDoneEvent {
				sequence_number,
				output_index,
				name: Some(name.clone()),
				item_id: id.clone(),
				arguments: arguments.clone(),
			},
		),
		OutputItem::Message(message) => {
			ResponseStreamEvent::ResponseOutputTextDone(ResponseTextDoneEvent {
				sequence_number,
				item_id: message.id.clone(),
				output_index,
				content_index: 0,
				text: message_text(message).to_string(),
				logprobs: None,
			})
		},
		_ => unreachable!("only reasoning, calls and the message finish content"),
	}
}

fn message_text(message: &OutputMessage) -> &str {
	let [OutputMessageContent::OutputText(OutputTextContent { text, .. })] = &message.content[..]
	else {
		unreachable!("a message with text has one text part");
	};
	text
}
