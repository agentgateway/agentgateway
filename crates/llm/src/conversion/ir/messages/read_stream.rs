use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use agent_core::strng::{self, Strng};
use serde::Deserialize;

use super::decode::read_stop_reason;
use super::read_served_speed;
use crate::conversion::ir::stream::{
	Ending, Event, Progress, ReadEvents, SseDecoder, Start, StreamState,
};
use crate::conversion::ir::{ProviderError, ProviderErrorKind};
use crate::conversion::messages::StreamingToolCalls;
use crate::types::messages::typed::{
	ContentBlock, MessagesStreamEvent as Wire, Speed as WireSpeed, StopReason,
};
use crate::types::messages::{AccountingUsage, UsageIteration, served_tier, usage_lines};
use crate::{LogBudget, StreamingUsageGuard};

/// Anthropic sends one block at a time, so this many open blocks means a broken stream.
const MAX_OPEN_BLOCKS: usize = 256;

/// Skips the Anthropic events, blocks and deltas it cannot read, and marks them as dropped.
pub struct StreamReader {
	/// Open tool blocks, by Anthropic's block index.
	tools: HashMap<usize, Tool>,
	/// Open blocks left out of the client's reply. Their tool arguments are still logged.
	skipped: HashSet<usize>,
	open_text: Option<usize>,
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
			skipped: HashSet::new(),
			open_text: None,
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
	type Frames = SseDecoder;

	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError> {
		if let Ok(frame) = serde_json::from_slice::<DeltaFrame>(data)
			&& frame.kind == "content_block_delta"
		{
			if let Some(event) = self.read_delta(frame, state) {
				emit(event, state);
			}
			return Ok(Progress::More);
		}
		let Ok(wire) = serde_json::from_slice::<Wire>(data) else {
			state.drops.unread("event");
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
					state,
				);
			},
			// Anthropic runs a server tool itself, so only the log has its call.
			Wire::ContentBlockStart {
				index,
				content_block: ContentBlock::ServerToolUse {
					id, name, input, ..
				},
			} if !state.finished() => {
				state.drops.unread(|| format!("content[{index}]"));
				self.skipped.insert(index);
				self.check_open_blocks()?;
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
				let tool = self.next_tool;
				self.next_tool += 1;
				self.tools.insert(
					index,
					Tool {
						index: tool,
						has_arguments: false,
					},
				);
				self.check_open_blocks()?;
				self
					.tool_calls
					.start(&mut state.logged, index, id.as_str(), name.as_str(), &input);
				emit(
					Event::ToolDelta {
						index: tool,
						id: Some(id),
						name: Some(name),
						arguments: None,
						signature: None,
					},
					state,
				);
			},
			// Chat Completions clients expect a JSON object even when the tool takes no arguments.
			Wire::ContentBlockStop { index } => {
				self.skipped.remove(&index);
				if self.open_text.take_if(|open| *open == index).is_some() {
					emit(Event::TextDone, state);
				}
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
							signature: None,
						},
						state,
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
				// A delta without a stop reason only updates usage. An unknown reason still ends the reply.
				if delta.stop_reason.is_some() || names_stop_reason(data) {
					let reason = delta
						.stop_reason
						.map(|reason| read_stop_reason(Some(reason), delta.stop_sequence))
						.or_else(|| {
							state
								.ending
								.take()
								.and_then(Result::ok)
								.and_then(|ending| ending.reason)
						});
					state.ending = Some(Ok(Ending {
						reason,
						stop_details: None,
					}));
				}
			},
			Wire::MessageStop => {
				state.ending.get_or_insert(Ok(Ending {
					reason: None,
					stop_details: None,
				}));
				return Ok(Progress::Done);
			},
			Wire::Error { error } => return Err(error.into()),
			Wire::ContentBlockStart {
				content_block: ContentBlock::RedactedThinking { data },
				..
			} if !state.finished() => emit(Event::RedactedReasoning(data), state),
			Wire::ContentBlockStart {
				index,
				content_block: ContentBlock::Text(_),
			} => self.open_text = Some(index),
			Wire::ContentBlockStart {
				content_block: ContentBlock::Thinking { .. },
				..
			}
			| Wire::Ping => {},
			Wire::ContentBlockStart { index, .. } => {
				if !state.finished() {
					state.drops.unread(|| format!("content[{index}]"));
					self.skipped.insert(index);
					self.check_open_blocks()?;
				}
			},
			// A delta that `DeltaFrame` could not read.
			Wire::ContentBlockDelta { .. } => {
				if !state.finished() {
					state.drops.unread("event");
				}
			},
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

	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget, _ending: Option<Strng>) {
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
		if state.finished() {
			return None;
		}
		if let Delta::InputJsonDelta { partial_json } = &delta {
			self
				.tool_calls
				.append_arguments(&mut state.logged, index, partial_json);
		}
		if self.skipped.contains(&index) {
			return None;
		}
		let event = match delta {
			Delta::TextDelta { text } => Some(Event::Text(text)),
			Delta::ThinkingDelta { thinking } => Some(Event::Reasoning(thinking)),
			Delta::SignatureDelta { signature } => Some(Event::Signature(signature)),
			Delta::InputJsonDelta { partial_json } if partial_json.is_empty() => return None,
			Delta::InputJsonDelta { partial_json } => self.tools.get_mut(&index).map(|tool| {
				tool.has_arguments = true;
				Event::ToolDelta {
					index: tool.index,
					id: None,
					name: None,
					arguments: Some(partial_json),
					signature: None,
				}
			}),
			Delta::CitationsDelta {} => {
				state
					.drops
					.unsupported(|| format!("content[{index}].citations"));
				return None;
			},
			Delta::Other => None,
		};
		if event.is_none() {
			state.drops.unread(|| format!("content[{index}].delta"));
		}
		event
	}

	fn check_open_blocks(&self) -> Result<(), ProviderError> {
		if self.tools.len() + self.skipped.len() > MAX_OPEN_BLOCKS {
			return Err(ProviderError {
				kind: ProviderErrorKind::Server,
				message: format!("More than {MAX_OPEN_BLOCKS} content blocks are open"),
			});
		}
		Ok(())
	}
}

/// Whether a `message_delta` frame has a stop reason, including one the gateway does not know.
fn names_stop_reason(data: &[u8]) -> bool {
	#[derive(Deserialize)]
	struct Frame {
		delta: Delta,
	}
	#[derive(Deserialize)]
	struct Delta {
		stop_reason: Option<serde::de::IgnoredAny>,
	}
	serde_json::from_slice::<Frame>(data).is_ok_and(|frame| frame.delta.stop_reason.is_some())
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

// Each variant reads only its own fields, so extra fields from the provider are ignored.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
enum Delta<'a> {
	TextDelta {
		#[serde(borrow)]
		text: Cow<'a, str>,
	},
	ThinkingDelta {
		#[serde(borrow)]
		thinking: Cow<'a, str>,
	},
	SignatureDelta {
		#[serde(borrow)]
		signature: Cow<'a, str>,
	},
	InputJsonDelta {
		#[serde(borrow)]
		partial_json: Cow<'a, str>,
	},
	CitationsDelta {},
	#[serde(other)]
	Other,
}

#[cfg(test)]
mod tests {
	use rstest::rstest;
	use serde_json::json;

	use super::*;

	#[test]
	fn closed_blocks_are_forgotten() {
		let mut reader = StreamReader::new(false);
		let mut state = StreamState::default();
		for index in 0..40 {
			for frame in [
				json!({"type": "content_block_start", "index": index, "content_block":
					{"type": "server_tool_use", "id": "srvtoolu_a", "name": "web_search", "input": {}}}),
				json!({"type": "content_block_stop", "index": index}),
			] {
				reader
					.read(frame.to_string().as_bytes(), &mut state, |_, _| {})
					.unwrap();
			}
		}
		assert_eq!(reader.skipped, HashSet::new());
	}

	#[rstest]
	#[case::tool_blocks(&["tool_use"])]
	#[case::skipped_blocks(&["server_tool_use", "a_new_block"])]
	#[case::mixed_blocks(&["tool_use", "server_tool_use", "a_new_block"])]
	fn too_many_open_blocks_fail_the_stream(#[case] kinds: &[&str]) {
		let mut reader = StreamReader::new(true);
		let mut state = StreamState::default();
		let mut start = |index: usize| {
			let frame = json!({"type": "content_block_start", "index": index, "content_block":
				{"type": kinds[index % kinds.len()], "id": format!("toolu_{index}"), "name": "lookup", "input": {}}});
			reader.read(frame.to_string().as_bytes(), &mut state, |_, _| {})
		};
		for index in 0..MAX_OPEN_BLOCKS {
			assert!(start(index).is_ok());
		}
		let error = start(MAX_OPEN_BLOCKS).err().unwrap();
		assert_eq!(error.message, "More than 256 content blocks are open");
		let logged = reader
			.tool_calls
			.take_output_messages(&state.logged, None)
			.map_or(0, |messages| messages[0].content.len());
		let tools = (0..MAX_OPEN_BLOCKS)
			.filter(|index| kinds[index % kinds.len()].ends_with("tool_use"))
			.count();
		assert_eq!(logged, tools);
	}

	#[test]
	fn delta_fields_of_other_types_are_ignored() {
		let mut reader = StreamReader::new(false);
		let mut state = StreamState::default();
		let frame = json!({"type": "content_block_delta", "index": 0, "delta":
			{"type": "text_delta", "text": "hello", "signature": {"version": 1}}});
		let mut text = None;
		reader
			.read(frame.to_string().as_bytes(), &mut state, |event, _| {
				if let Event::Text(Cow::Borrowed(delta)) = event {
					text = Some(delta.to_string());
				}
			})
			.unwrap();
		assert_eq!(text.as_deref(), Some("hello"));
	}
}
