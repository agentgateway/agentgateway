use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use agent_core::strng::Strng;
use aws_smithy_types::event_stream::Message;
use aws_smithy_types::str_bytes::StrBytes;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde_with::{BorrowCow, DefaultOnError, serde_as};

use super::decode::read_stop_reason;
use crate::conversion::ir::stream::{
	Ending, Event, EventStream, Progress, ReadEvents, Start, StreamState,
};
use crate::conversion::ir::{ProviderError, ProviderErrorKind, ReplyPlan};
use crate::conversion::messages::StreamingToolCalls;
use crate::types::bedrock::{self, TokenUsage};
use crate::{LogBudget, StreamingUsageGuard};

/// Bedrock sends one block at a time, so this many open blocks means a broken stream.
const MAX_OPEN_BLOCKS: usize = 256;

/// Converse sends usage in `metadata`, after `messageStop`, as its last event.
pub struct StreamReader {
	/// The reply's ID and model, which Converse does not name.
	start: Option<(String, String)>,
	plan: Option<ReplyPlan>,
	/// Open tool blocks, by Bedrock's block index.
	tools: HashMap<u32, Tool>,
	/// Open text blocks, by Bedrock's block index.
	texts: HashSet<u32>,
	/// Open reasoning blocks that have sent text or a signature, by Bedrock's block index.
	reasoning: HashSet<u32>,
	/// Redacted reasoning by Bedrock's block index, or `None` once a fragment could not be read. Its
	/// fragments only join once decoded.
	redacted: HashMap<u32, Option<Vec<u8>>>,
	redacted_bytes: usize,
	next_tool: u32,
	logged_tool_calls: StreamingToolCalls,
	unlogged_stop_reason: Option<Strng>,
	unlogged_usage: Option<TokenUsage>,
}

struct Tool {
	/// The call's index in the client's reply.
	index: u32,
	has_arguments: bool,
}

impl StreamReader {
	/// `plan` restores the client's tool names.
	pub fn new(id: String, model: String, plan: Option<ReplyPlan>, log_tool_calls: bool) -> Self {
		Self {
			start: Some((id, model)),
			plan,
			tools: HashMap::new(),
			texts: HashSet::new(),
			reasoning: HashSet::new(),
			redacted: HashMap::new(),
			redacted_bytes: 0,
			next_tool: 0,
			logged_tool_calls: StreamingToolCalls::new(log_tool_calls),
			unlogged_stop_reason: None,
			unlogged_usage: None,
		}
	}
}

impl ReadEvents for StreamReader {
	type Frames = EventStream;

	fn read(
		&mut self,
		message: &Message,
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError> {
		let payload = message.payload().as_ref();
		// A message that does not say otherwise is an event.
		match header(message, ":message-type") {
			Some("exception") => {
				let kind = header(message, ":exception-type").unwrap_or("unknown");
				return Err(read_error(kind, payload));
			},
			Some("error") => {
				let code = header(message, ":error-code").unwrap_or_default();
				return Err(read_error(
					code,
					header(message, ":error-message")
						.unwrap_or_default()
						.as_bytes(),
				));
			},
			_ => {},
		}
		let event_type = header(message, ":event-type").unwrap_or_default();
		match event_type {
			"contentBlockDelta" => {
				if let Ok(delta) = serde_json::from_slice::<DeltaEvent>(payload) {
					self.read_delta(delta, state, &mut emit)?;
					return Ok(Progress::More);
				}
				if self.is_open_tool_input(payload) {
					for &index in self.tools.keys() {
						self.logged_tool_calls.discard(index as usize);
					}
					return Err(ProviderError {
						kind: ProviderErrorKind::Server,
						message: "Bedrock sent tool input that cannot be read".into(),
					});
				}
			},
			"messageStart" => {
				if let Some((id, model)) = self.start.take() {
					emit(
						Event::Start(Start {
							id,
							model,
							speed: None,
							service_tier: None,
						}),
						state,
					);
				}
				return Ok(Progress::More);
			},
			"contentBlockStart" => {
				if let Ok(start) = serde_json::from_slice::<StartEvent>(payload) {
					self.read_start(start, state, &mut emit)?;
					return Ok(Progress::More);
				}
			},
			"contentBlockStop" => {
				if let Ok(StopEvent {
					content_block_index: index,
				}) = serde_json::from_slice(payload)
				{
					self.read_stop(index, state, &mut emit);
					return Ok(Progress::More);
				}
			},
			"messageStop" => {
				if let Ok(stop) = serde_json::from_slice::<MessageStopEvent>(payload) {
					let mut additional = stop.additional_model_response_fields.unwrap_or_default();
					let stop_details = bedrock::take_stop_details(&mut additional);
					if !additional.is_null()
						&& additional
							.as_object()
							.is_none_or(|fields| !fields.is_empty())
					{
						state.drops.unread("additionalModelResponseFields");
					}
					let ending = match stop.stop_reason.as_str() {
						"malformed_model_output" | "malformed_tool_use" => Err(ProviderError {
							kind: ProviderErrorKind::Server,
							message: format!("Bedrock ended the reply with {}", stop.stop_reason),
						}),
						// An unknown reason still ends the reply.
						reason => Ok(Ending {
							reason: bedrock::StopReason::deserialize(
								IntoDeserializer::<serde::de::value::Error>::into_deserializer(reason),
							)
							.ok()
							.map(read_stop_reason),
							stop_details,
						}),
					};
					self.unlogged_stop_reason =
						Some(crate::conversion::stream_label(stop.stop_reason).into());
					state.ending = Some(ending);
					return Ok(Progress::More);
				}
			},
			"metadata" => {
				if let Ok(metadata) = serde_json::from_slice::<MetadataEvent>(payload) {
					if let Some(usage) = metadata.usage {
						state.usage = Some((&usage).into());
						self.unlogged_usage = Some(usage);
					}
					// Without `messageStop` the reply is incomplete, which the end of the stream reports.
					return Ok(if state.ending.is_some() {
						Progress::Done
					} else {
						Progress::More
					});
				}
			},
			_ => {},
		}
		if !state.finished() {
			state.drops.unread(|| format!("event {event_type}"));
		}
		Ok(Progress::More)
	}

	fn held_bytes(&self) -> usize {
		self.redacted_bytes
	}

	fn discard_held(&mut self) {
		self.redacted.clear();
		self.redacted_bytes = 0;
	}

	/// Converse names no reply or model.
	fn log_start(_start: &Start, _log: &StreamingUsageGuard) {}

	fn log_read(&mut self, log: &StreamingUsageGuard) {
		let reason = self.unlogged_stop_reason.take();
		let usage = self.unlogged_usage.take();
		if reason.is_none() && usage.is_none() {
			return;
		}
		log.update(|r| {
			let response = &mut r.response;
			if let Some(reason) = &reason {
				response.set_finish_reason(0, reason.clone());
			}
			if let Some(usage) = &usage {
				response.output_tokens = Some(usage.output_tokens as u64);
				response.input_tokens = Some(usage.input_tokens as u64);
				response.total_tokens = Some(usage.total_tokens as u64);
				response.cached_input_tokens = usage.cache_read_input_tokens.map(|i| i as u64);
				response.cache_creation_input_tokens = usage.cache_write_input_tokens.map(|i| i as u64);
				response.cache_creation_1h_input_tokens =
					usage.cache_write_input_tokens_for("1h").map(|i| i as u64);
			}
		});
	}

	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget, ending: Option<Strng>) {
		let mut calls = self.logged_tool_calls.take_output_messages(logged, ending);
		if calls.is_some() {
			log.update(|r| r.response.output_messages = calls.take());
		}
	}
}

impl StreamReader {
	fn read_start(
		&mut self,
		StartEvent {
			content_block_index: index,
			start,
		}: StartEvent,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<(), ProviderError> {
		if state.finished() {
			return Ok(());
		}
		// Text and reasoning start with their first delta.
		let Some(tool) = start.and_then(|start| start.tool_use) else {
			return Ok(());
		};
		let name = match &self.plan {
			Some(plan) => plan.restore_tool_name(&tool.name).to_string(),
			None => tool.name,
		};
		let call = self.next_tool;
		self.next_tool += 1;
		self.tools.insert(
			index,
			Tool {
				index: call,
				has_arguments: false,
			},
		);
		self.check_open_blocks()?;
		self.logged_tool_calls.start(
			&mut state.logged,
			index as usize,
			tool.tool_use_id.as_str(),
			name.as_str(),
			&serde_json::Value::Null,
		);
		emit(
			Event::ToolDelta {
				index: call,
				id: Some(tool.tool_use_id),
				name: Some(name),
				arguments: None,
				signature: None,
			},
			state,
		);
		Ok(())
	}

	/// Whether an unreadable delta may hold input for an open tool. Without that input, the client
	/// could run the tool with arguments the model never sent.
	fn is_open_tool_input(&self, payload: &[u8]) -> bool {
		let Ok(event) = serde_json::from_slice::<serde_json::Value>(payload) else {
			return !self.tools.is_empty();
		};
		event["delta"].get("toolUse").is_some()
			&& match event["contentBlockIndex"].as_i64() {
				Some(index) => u32::try_from(index).is_ok_and(|index| self.tools.contains_key(&index)),
				None => !self.tools.is_empty(),
			}
	}

	fn read_delta<'a>(
		&mut self,
		DeltaEvent {
			content_block_index: index,
			delta,
		}: DeltaEvent<'a>,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'a>, &mut StreamState),
	) -> Result<(), ProviderError> {
		if let Some(Delta::ToolUse { input }) = &delta {
			self
				.logged_tool_calls
				.append_arguments(&mut state.logged, index as usize, input);
		}
		if state.finished() {
			return Ok(());
		}
		let event = match delta {
			// Converse starts no text block before its first delta.
			Some(Delta::Text(text)) => {
				if self.texts.insert(index) {
					self.check_open_blocks()?;
				}
				Event::Text(text)
			},
			Some(Delta::ReasoningContent(Reasoning::Text(text))) => {
				if self.reasoning.insert(index) {
					self.check_open_blocks()?;
				}
				Event::Reasoning(text)
			},
			Some(Delta::ReasoningContent(Reasoning::Signature(signature))) => {
				if signature.is_empty() {
					return Ok(());
				}
				if self.reasoning.insert(index) {
					self.check_open_blocks()?;
					Event::SignatureOnly(signature)
				} else {
					Event::Signature(signature)
				}
			},
			Some(Delta::ToolUse { input }) => {
				let Some(tool) = self.tools.get_mut(&index) else {
					state
						.drops
						.unread(|| format!("contentBlockDelta[{index}].toolUse"));
					return Ok(());
				};
				if input.is_empty() {
					return Ok(());
				}
				tool.has_arguments = true;
				Event::ToolDelta {
					index: tool.index,
					id: None,
					name: None,
					arguments: Some(input),
					signature: None,
				}
			},
			Some(Delta::ReasoningContent(Reasoning::RedactedContent(data))) => {
				if let Some(data) = data.and_then(|s| BASE64_STANDARD.decode(s.as_bytes()).ok()) {
					let held = self
						.redacted
						.entry(index)
						.or_insert_with(|| Some(Vec::new()));
					if let Some(held) = held {
						self.redacted_bytes += data.len();
						held.extend(data);
					}
				} else {
					state
						.drops
						.unread(|| format!("contentBlockDelta[{index}].reasoningContent.redactedContent"));
					// Clients return this reasoning to Bedrock, which only accepts it unchanged.
					if let Some(Some(held)) = self.redacted.insert(index, None) {
						self.redacted_bytes -= held.len();
					}
				}
				return self.check_open_blocks();
			},
			None => return Ok(()),
		};
		emit(event, state);
		Ok(())
	}

	fn read_stop(
		&mut self,
		index: u32,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		let tool = self.tools.remove(&index);
		let text = self.texts.remove(&index);
		let reasoning = self.reasoning.remove(&index);
		if let Some(Some(data)) = self.redacted.remove(&index) {
			self.redacted_bytes -= data.len();
			emit(
				Event::RedactedReasoning(BASE64_STANDARD.encode(data)),
				state,
			);
		}
		if let Some(Tool {
			index,
			has_arguments,
		}) = tool
		{
			// Bedrock streams no input for a tool without arguments, and clients expect a JSON object.
			if !has_arguments {
				emit(
					Event::ToolDelta {
						index,
						id: None,
						name: None,
						arguments: Some("{}".into()),
						signature: None,
					},
					state,
				);
			}
			emit(Event::ToolDone { index }, state);
		} else if text {
			emit(Event::TextDone, state);
		} else if reasoning {
			emit(Event::ReasoningDone, state);
		}
	}

	fn check_open_blocks(&self) -> Result<(), ProviderError> {
		let open = self.tools.len() + self.texts.len() + self.reasoning.len() + self.redacted.len();
		if open > MAX_OPEN_BLOCKS {
			return Err(ProviderError {
				kind: ProviderErrorKind::Server,
				message: format!("More than {MAX_OPEN_BLOCKS} content blocks are open"),
			});
		}
		Ok(())
	}
}

fn header<'a>(message: &'a Message, name: &str) -> Option<&'a str> {
	message
		.headers()
		.iter()
		.find(|header| header.name().as_str() == name)
		.and_then(|header| header.value().as_string().ok())
		.map(StrBytes::as_str)
}

fn read_error(exception_type: &str, payload: &[u8]) -> ProviderError {
	let kind = match exception_type {
		"throttlingException" => ProviderErrorKind::RateLimited,
		"serviceUnavailableException" => ProviderErrorKind::Overloaded,
		"internalServerException" | "modelStreamErrorException" | "modelTimeoutException" => {
			ProviderErrorKind::Server
		},
		"validationException" => ProviderErrorKind::Other("invalid_request_error".into()),
		"accessDeniedException" => ProviderErrorKind::Other("authentication_error".into()),
		"resourceNotFoundException" => ProviderErrorKind::Other("not_found_error".into()),
		_ => ProviderErrorKind::Other("api_error".into()),
	};
	let message = serde_json::from_slice::<bedrock::ConverseErrorResponse>(payload).map_or_else(
		|_| String::from_utf8_lossy(payload).into_owned(),
		|error| error.message,
	);
	ProviderError { kind, message }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartEvent {
	content_block_index: u32,
	start: Option<BlockStart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlockStart {
	tool_use: Option<bedrock::ToolUseBlockStart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopEvent {
	content_block_index: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageStopEvent {
	stop_reason: String,
	additional_model_response_fields: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct MetadataEvent {
	usage: Option<TokenUsage>,
}

// Borrow delta strings from the message payload to avoid copying them through the shared types.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeltaEvent<'a> {
	content_block_index: u32,
	#[serde(borrow)]
	delta: Option<Delta<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Delta<'a> {
	Text(#[serde(borrow)] Cow<'a, str>),
	ToolUse {
		#[serde(borrow)]
		input: Cow<'a, str>,
	},
	ReasoningContent(#[serde(borrow)] Reasoning<'a>),
}

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reasoning<'a> {
	Text(#[serde(borrow)] Cow<'a, str>),
	Signature(#[serde(borrow)] Cow<'a, str>),
	RedactedContent(#[serde_as(as = "DefaultOnError<Option<BorrowCow>>")] Option<Cow<'a, str>>),
}
