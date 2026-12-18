use std::borrow::Cow;
use std::collections::HashMap;

use agent_core::strng;
use serde::Deserialize;

use super::decode::read_stop_reason;
use super::read_served_speed;
use crate::conversion::ir::ProviderError;
use crate::conversion::ir::stream::{Ending, Event, Progress, ReadEvents, Start, StreamState};
use crate::conversion::messages::StreamingToolCalls;
use crate::types::messages::typed::{
	ContentBlock, MessagesStreamEvent as Wire, Speed as WireSpeed, StopReason,
};
use crate::types::messages::{AccountingUsage, UsageIteration, served_tier, usage_lines};
use crate::{LogBudget, StreamingUsageGuard};

/// Skips unrecognized Anthropic events and deltas.
pub struct StreamReader {
	/// Open tool blocks, by Anthropic's block index.
	tools: HashMap<usize, Tool>,
	next_tool: u32,
	usage: AccountingUsage,
	tool_calls: StreamingToolCalls,
	stop_reason: Option<StopReason>,
	iterations: Vec<UsageIteration>,
	/// Whether usage changed since it was last logged.
	unlogged_usage: bool,
}

struct Tool {
	/// The call's index in the client's reply.
	index: u32,
	has_arguments: bool,
}

impl StreamReader {
	/// `log_tool_calls` logs the reply's tool calls, including those Anthropic runs itself.
	pub fn new(log_tool_calls: bool) -> Self {
		Self {
			tools: HashMap::new(),
			next_tool: 0,
			usage: AccountingUsage::default(),
			tool_calls: StreamingToolCalls::new(log_tool_calls),
			stop_reason: None,
			iterations: Vec::new(),
			unlogged_usage: false,
		}
	}
}

impl ReadEvents for StreamReader {
	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut LogBudget),
	) -> Result<Progress, ProviderError> {
		if let Ok(frame) = serde_json::from_slice::<DeltaFrame>(data)
			&& frame.kind == "content_block_delta"
		{
			if let Some(event) = self.read_delta(frame, state) {
				emit(event, &mut state.logged);
			}
			return Ok(Progress::More);
		}
		let Ok(wire) = serde_json::from_slice::<Wire>(data) else {
			return Ok(Progress::More);
		};
		match wire {
			Wire::MessageStart { message } => {
				self.usage = message.usage.accounting();
				self.unlogged_usage = true;
				state.usage = Some(self.usage.into());
				emit(
					Event::Start(Start {
						id: message.id,
						model: message.model,
						speed: read_served_speed(message.usage.speed.as_ref()),
						service_tier: message.usage.service_tier,
					}),
					&mut state.logged,
				);
			},
			// Anthropic runs a server tool itself, so only the log has its call.
			Wire::ContentBlockStart {
				index,
				content_block: ContentBlock::ServerToolUse {
					id, name, input, ..
				},
			} if !state.finished() => {
				self
					.tool_calls
					.start(&mut state.logged, index, id.as_str(), name.as_str(), &input);
			},
			Wire::ContentBlockStart {
				index,
				content_block: ContentBlock::ToolUse {
					id, name, input, ..
				},
			} if !state.finished() => {
				self
					.tool_calls
					.start(&mut state.logged, index, id.as_str(), name.as_str(), &input);
				let tool = self.next_tool;
				self.next_tool += 1;
				self.tools.insert(
					index,
					Tool {
						index: tool,
						has_arguments: false,
					},
				);
				emit(
					Event::ToolDelta {
						index: tool,
						id: Some(id),
						name: Some(name),
						arguments: None,
					},
					&mut state.logged,
				);
			},
			// Chat Completions clients expect a JSON object even when the tool takes no arguments.
			Wire::ContentBlockStop { index } => {
				if let Some(Tool {
					index,
					has_arguments: false,
				}) = self.tools.remove(&index)
				{
					emit(
						Event::ToolDelta {
							index,
							id: None,
							name: None,
							arguments: Some("{}".into()),
						},
						&mut state.logged,
					);
				}
			},
			Wire::MessageDelta { delta, usage } => {
				self.usage = usage.accumulate(self.usage);
				self.unlogged_usage = true;
				state.usage = Some(self.usage.into());
				if !usage.iterations.is_empty() {
					self.iterations = usage.iterations;
				}
				self.stop_reason = delta.stop_reason.or(self.stop_reason);
				let reason = delta
					.stop_reason
					.map(|reason| read_stop_reason(Some(reason), delta.stop_sequence))
					.or_else(|| state.ending.take().and_then(|ending| ending.reason));
				state.ending = Some(Ending { reason });
			},
			Wire::MessageStop => return Ok(Progress::Done),
			Wire::Error { error } => return Err(error.into()),
			Wire::ContentBlockStart { .. } | Wire::ContentBlockDelta { .. } | Wire::Ping => {},
		}
		Ok(Progress::More)
	}

	fn log_start(start: &Start, log: &StreamingUsageGuard) {
		let speed = start.speed.map(WireSpeed::from);
		log.update(|r| {
			r.response.provider_model = Some(strng::new(&start.model));
			r.response.response_id = Some(strng::new(&start.id));
			r.response.service_tier = served_tier(start.service_tier.as_deref(), speed.as_ref());
		});
	}

	fn log_read(&mut self, log: &StreamingUsageGuard) {
		if std::mem::take(&mut self.unlogged_usage) {
			log.update(|r| self.usage.apply(&mut r.response));
		}
	}

	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget) {
		let reason = self
			.stop_reason
			.as_ref()
			.and_then(crate::types::serialize_str);
		let mut lines = (!self.iterations.is_empty()).then(|| usage_lines(&self.iterations));
		let mut calls = self.tool_calls.take_output_messages(logged, reason.clone());
		log.update(|r| {
			if let Some(lines) = lines.take() {
				r.response.usage_lines = lines;
			}
			if let Some(reason) = &reason {
				r.response.set_finish_reason(0, reason.clone());
			}
			if calls.is_some() {
				r.response.output_messages = calls.take();
			}
		});
	}
}

impl StreamReader {
	fn read_delta<'a>(
		&mut self,
		DeltaFrame { index, delta, .. }: DeltaFrame<'a>,
		state: &mut StreamState,
	) -> Option<Event<'a>> {
		match delta.kind.as_ref() {
			"text_delta" => delta.text.map(|Payload(text)| Event::Text(text)),
			"thinking_delta" => delta.thinking.map(|Payload(text)| Event::Reasoning(text)),
			"signature_delta" => delta.signature.map(|Payload(text)| Event::Signature(text)),
			"input_json_delta" => {
				let Payload(arguments) = delta.partial_json?;
				if !state.finished() {
					self
						.tool_calls
						.append_arguments(&mut state.logged, index, &arguments);
				}
				let tool = self.tools.get_mut(&index)?;
				if arguments.is_empty() {
					return None;
				}
				tool.has_arguments = true;
				Some(Event::ToolDelta {
					index: tool.index,
					id: None,
					name: None,
					arguments: Some(arguments),
				})
			},
			_ => None,
		}
	}
}

// Borrow delta strings from the SSE frame to avoid copying them through the shared event types.
#[derive(Deserialize)]
struct DeltaFrame<'a> {
	#[serde(rename = "type", borrow)]
	kind: Cow<'a, str>,
	index: usize,
	#[serde(borrow)]
	delta: Delta<'a>,
}

#[derive(Deserialize)]
struct Delta<'a> {
	#[serde(rename = "type", borrow)]
	kind: Cow<'a, str>,
	#[serde(borrow)]
	text: Option<Payload<'a>>,
	#[serde(borrow)]
	thinking: Option<Payload<'a>>,
	#[serde(borrow)]
	signature: Option<Payload<'a>>,
	#[serde(borrow)]
	partial_json: Option<Payload<'a>>,
}

// The wrapper lets Serde borrow the string inside `Option`.
#[derive(Deserialize)]
#[serde(transparent)]
struct Payload<'a>(#[serde(borrow)] Cow<'a, str>);
