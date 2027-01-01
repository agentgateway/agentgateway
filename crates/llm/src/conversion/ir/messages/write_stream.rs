use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use agent_core::strng::Strng;
use bytes::{BufMut, BytesMut};
use serde::Serialize;
use serde_json::Value;

use super::write::write_stop_reason;
use crate::conversion::ir::stream::{Ending, Event, Start, WriteEvents};
use crate::conversion::ir::{
	self, Drops, ProviderError, StopReason, ToolArguments, ToolCallSignatureCarrier,
};
use crate::types::messages::typed::{
	ContentBlock, MessageDelta, MessageDeltaUsage, MessagesResponse, MessagesStreamEvent, Speed,
	StopReason as Stop, Usage,
};

/// An interrupted tool call resumes with its original block index.
pub struct StreamWriter {
	started: bool,
	next_block: usize,
	text: Option<usize>,
	thinking: Option<usize>,
	after_signature: bool,
	tools: HashMap<u32, Tool>,
	/// The call each open block belongs to.
	open_tool_blocks: BTreeMap<usize, u32>,
	tool_bytes: usize,
	/// Messages signals refusal in the stop reason.
	refused: bool,
	ended_as: Option<Strng>,
	output: BytesMut,
}

#[derive(Default)]
struct Tool {
	arguments: String,
	sent: usize,
	pending_id: Option<String>,
	pending_signature: Option<String>,
	opened: Option<Opened>,
}

struct Opened {
	block: usize,
	id: String,
	name: String,
}

impl StreamWriter {
	pub fn new() -> Self {
		Self {
			started: false,
			next_block: 0,
			text: None,
			thinking: None,
			after_signature: false,
			tools: HashMap::new(),
			open_tool_blocks: BTreeMap::new(),
			tool_bytes: 0,
			refused: false,
			ended_as: None,
			output: BytesMut::new(),
		}
	}
}

impl WriteEvents for StreamWriter {
	fn write(&mut self, event: Event<'_>, drops: &mut Drops) -> bool {
		self.refused |= matches!(event, Event::Refusal(_));
		match event {
			Event::Start(Start {
				id,
				model,
				speed,
				service_tier,
			}) => {
				if service_tier.is_some() {
					drops.unsupported("service_tier");
				}
				self.started = true;
				let mut message = MessagesResponse::start(id, model);
				message.usage.speed = speed.map(Speed::from);
				self.event(&MessagesStreamEvent::MessageStart { message });
				false
			},
			Event::ServiceTier { .. } => {
				drops.unsupported("service_tier");
				false
			},
			Event::Reasoning(thinking) => {
				let index = self.open_thinking();
				self.delta(
					index,
					Delta::ThinkingDelta {
						thinking: &thinking,
					},
				);
				true
			},
			// A signature on its own can represent withheld reasoning.
			Event::Signature(signature) => {
				if self.thinking.is_some() || self.next_block == 0 || self.after_signature {
					self.sign_thinking(&signature);
				} else {
					drops.unsupported("reasoning signature");
				}
				false
			},
			Event::SignatureOnly(signature) => {
				self.sign_thinking(&signature);
				false
			},
			Event::ReasoningDone => {
				self.close_thinking();
				false
			},
			Event::RedactedReasoning(data) => {
				self.close_text();
				self.close_tools();
				self.close_thinking();
				let index = self.new_block();
				self.event(&MessagesStreamEvent::ContentBlockStart {
					index,
					content_block: ContentBlock::RedactedThinking { data },
				});
				self.event(&MessagesStreamEvent::ContentBlockStop { index });
				false
			},
			// An empty text event can mark the start of a part.
			Event::Text(text) | Event::Refusal(text) => {
				let index = self.open_text();
				if text.is_empty() {
					return false;
				}
				self.delta(index, Delta::TextDelta { text: &text });
				true
			},
			Event::TextDone => {
				self.close_text();
				false
			},
			Event::ToolDelta {
				index,
				id,
				name,
				arguments,
				signature,
			} => self.tool_delta(index, id, name, arguments, signature),
			Event::ToolDone { index } => {
				self.close_tool(index);
				false
			},
		}
	}

	fn finish(&mut self, ending: Option<Ending>, usage: Option<ir::Usage>, drops: &mut Drops) {
		// Leave the stream unterminated so the client can detect truncation.
		let Some(Ending {
			reason,
			stop_details,
		}) = ending
		else {
			return;
		};
		self.close_thinking();
		self.close_text();
		self.close_tools();
		let mut calls_tool = false;
		for (call, tool) in std::mem::take(&mut self.tools) {
			if tool.opened.is_some() {
				// A client must not run a call whose arguments are cut off or malformed.
				calls_tool |= ToolArguments::from(tool.arguments).to_object().is_some();
			} else {
				drops.unsupported(|| format!("tool call {call}"));
			}
		}
		if usage.is_some_and(|usage| {
			usage.input_audio_tokens.is_some() || usage.output_audio_tokens.is_some()
		}) {
			drops.unsupported("usage audio tokens");
		}
		let (stop_reason, stop_sequence) = stop_reason(reason, calls_tool, self.refused);
		self.ended_as = crate::types::serialize_str(&stop_reason);
		self.release_tools();
		let usage = usage.map(Usage::from);
		self.event(&MessagesStreamEvent::MessageDelta {
			delta: MessageDelta {
				stop_reason: Some(stop_reason),
				stop_sequence,
				stop_details,
			},
			usage: MessageDeltaUsage {
				input_tokens: Some(usage.as_ref().map_or(0, |u| u.input_tokens)),
				output_tokens: Some(usage.as_ref().map_or(0, |u| u.output_tokens)),
				cache_creation_input_tokens: usage.as_ref().and_then(|u| u.cache_creation_input_tokens),
				cache_read_input_tokens: usage.as_ref().and_then(|u| u.cache_read_input_tokens),
				cache_creation: usage.and_then(|u| u.cache_creation),
				..Default::default()
			},
		});
		self.event(&MessagesStreamEvent::MessageStop);
	}

	fn fail(&mut self, error: ProviderError, _usage: Option<ir::Usage>) {
		self.release_tools();
		self.event(&MessagesStreamEvent::Error {
			error: error.into(),
		});
	}

	fn started(&self) -> bool {
		self.started
	}

	fn ending_name(&self) -> Option<Strng> {
		self.ended_as.clone()
	}

	fn held_bytes(&self) -> usize {
		self.tool_bytes
	}

	fn output(&mut self) -> &mut BytesMut {
		&mut self.output
	}
}

impl StreamWriter {
	fn open_thinking(&mut self) -> usize {
		if let Some(index) = self.thinking {
			return index;
		}
		self.close_text();
		self.close_tools();
		let index = self.new_block();
		self.thinking = Some(index);
		self.event(&MessagesStreamEvent::ContentBlockStart {
			index,
			content_block: ContentBlock::Thinking {
				thinking: String::new(),
				signature: String::new(),
			},
		});
		index
	}

	fn sign_thinking(&mut self, signature: &str) {
		let index = self.open_thinking();
		self.delta(index, Delta::SignatureDelta { signature });
		self.close_thinking();
		self.after_signature = true;
	}

	fn open_text(&mut self) -> usize {
		if let Some(index) = self.text {
			return index;
		}
		self.close_tools();
		self.close_thinking();
		let index = self.new_block();
		self.text = Some(index);
		self.event(&MessagesStreamEvent::ContentBlockStart {
			index,
			content_block: ContentBlock::text(String::new()),
		});
		index
	}

	fn tool_delta(
		&mut self,
		call: u32,
		id: Option<String>,
		name: Option<String>,
		arguments: Option<Cow<'_, str>>,
		signature: Option<String>,
	) -> bool {
		let tool = self.tools.entry(call).or_insert_with(|| {
			self.tool_bytes += std::mem::size_of::<(u32, Tool)>();
			Tool::default()
		});
		let arguments = arguments.unwrap_or_default();
		self.tool_bytes += arguments.len();
		tool.arguments.push_str(&arguments);
		let was_open = tool.opened.is_some();
		// Gemini needs the signature back with the call, so it goes to the client in a thinking block.
		let mut signature_block = None;
		if let Some(opened) = &tool.opened {
			if let Some(signature) = signature {
				signature_block = Some((
					self.next_block,
					ToolCallSignatureCarrier::encode(&opened.id, &signature),
				));
				self.next_block += 1;
			}
		} else {
			if let Some(id) = id {
				self.tool_bytes =
					self.tool_bytes - tool.pending_id.as_ref().map_or(0, String::len) + id.len();
				tool.pending_id = Some(id);
			}
			if let Some(signature) = signature {
				self.tool_bytes = self.tool_bytes - tool.pending_signature.as_ref().map_or(0, String::len)
					+ signature.len();
				tool.pending_signature = Some(signature);
			}
			let Some(name) = name else {
				return false;
			};
			let id = tool.pending_id.take().unwrap_or_else(|| {
				let id = format!("tool_call_{call}");
				self.tool_bytes += id.len();
				id
			});
			self.tool_bytes += name.len();
			if let Some(signature) = tool.pending_signature.take() {
				self.tool_bytes -= signature.len();
				signature_block = Some((
					self.next_block,
					ToolCallSignatureCarrier::encode(&id, &signature),
				));
				self.next_block += 1;
			}
			self.next_block += 1;
			tool.opened = Some(Opened {
				block: self.next_block - 1,
				id,
				name,
			});
		}
		let has_unsent = tool.sent < tool.arguments.len();
		// Whitespace cannot change whether an already open call is waiting for input.
		let held = tool.sent == 0
			&& ((was_open && arguments.trim().is_empty()) || may_mean_no_input(&tool.arguments));
		if let Some((index, signature)) = signature_block {
			self.signature_block(index, &signature);
		}
		// An empty delta can still reopen an interrupted tool block.
		let block = self.open_tool(call);
		if held || !has_unsent {
			return false;
		}
		self.send_arguments(call, block);
		true
	}

	fn send_arguments(&mut self, call: u32, index: usize) {
		let tool = self.tools.get_mut(&call).expect("the call opened");
		let delta = Delta::InputJsonDelta {
			partial_json: &tool.arguments[tool.sent..],
		};
		write_event(
			&mut self.output,
			"content_block_delta",
			&DeltaEvent { index, delta },
		);
		tool.sent = tool.arguments.len();
	}

	fn signature_block(&mut self, index: usize, signature: &str) {
		self.close_text();
		self.close_thinking();
		self.event(&MessagesStreamEvent::ContentBlockStart {
			index,
			content_block: ContentBlock::Thinking {
				thinking: String::new(),
				signature: String::new(),
			},
		});
		self.delta(index, Delta::SignatureDelta { signature });
		self.event(&MessagesStreamEvent::ContentBlockStop { index });
	}

	fn open_tool(&mut self, call: u32) -> usize {
		self.after_signature = false;
		self.close_text();
		self.close_thinking();
		let opened = self.tools[&call]
			.opened
			.as_ref()
			.expect("a tool call's block opens once it has a name");
		let index = opened.block;
		if self.open_tool_blocks.insert(index, call).is_none() {
			let content_block = ContentBlock::ToolUse {
				id: opened.id.clone(),
				name: opened.name.clone(),
				input: Value::Object(serde_json::Map::default()),
				cache_control: None,
			};
			self.event(&MessagesStreamEvent::ContentBlockStart {
				index,
				content_block,
			});
		}
		index
	}

	fn close_text(&mut self) {
		if let Some(index) = self.text.take() {
			self.event(&MessagesStreamEvent::ContentBlockStop { index });
		}
	}

	fn close_thinking(&mut self) {
		if let Some(index) = self.thinking.take() {
			self.event(&MessagesStreamEvent::ContentBlockStop { index });
		}
	}

	fn close_tool(&mut self, call: u32) {
		if let Some(index) = self
			.tools
			.get(&call)
			.and_then(|tool| tool.opened.as_ref())
			.map(|opened| opened.block)
			&& self.open_tool_blocks.remove(&index).is_some()
		{
			self.stop_tool(call, index);
		}
	}

	fn close_tools(&mut self) {
		for (index, call) in std::mem::take(&mut self.open_tool_blocks) {
			self.stop_tool(call, index);
		}
	}

	fn stop_tool(&mut self, call: u32, index: usize) {
		let tool = &self.tools[&call];
		// Held arguments such as a cut `null` must not reach the client as no input.
		if tool.sent < tool.arguments.len()
			&& ToolArguments::from(tool.arguments.clone())
				.to_object()
				.is_none()
		{
			self.send_arguments(call, index);
		}
		self.event(&MessagesStreamEvent::ContentBlockStop { index });
	}

	fn release_tools(&mut self) {
		self.tools = HashMap::new();
		self.open_tool_blocks = BTreeMap::new();
		self.tool_bytes = 0;
	}

	const fn new_block(&mut self) -> usize {
		self.after_signature = false;
		let block = self.next_block;
		self.next_block += 1;
		block
	}

	fn delta(&mut self, index: usize, delta: Delta<'_>) {
		write_event(
			&mut self.output,
			"content_block_delta",
			&DeltaEvent { index, delta },
		);
	}

	fn event(&mut self, event: &MessagesStreamEvent) {
		write_event(&mut self.output, event.event_name(), event);
	}
}

fn stop_reason(
	reason: Option<StopReason>,
	calls_tool: bool,
	refused: bool,
) -> (Stop, Option<String>) {
	match reason {
		Some(StopReason::StopSequence(sequence)) => (Stop::StopSequence, sequence),
		Some(reason) => (write_stop_reason(&reason, calls_tool, refused), None),
		None => (Stop::EndTurn, None),
	}
}

/// Blank or `null` arguments mean no input, which clients expect as a block without deltas.
fn may_mean_no_input(arguments: &str) -> bool {
	"null".starts_with(arguments.trim())
}

fn write_event(output: &mut BytesMut, name: &str, value: &impl Serialize) {
	// Compact JSON escapes newlines in strings, so each event needs only one data line.
	output.extend_from_slice(b"event: ");
	output.extend_from_slice(name.as_bytes());
	output.extend_from_slice(b"\ndata: ");
	serde_json::to_writer(output.writer(), value).expect("Messages events contain only JSON values");
	output.extend_from_slice(b"\n\n");
}

// Borrow delta payloads to avoid copying them for serialization.
#[derive(Serialize)]
#[serde(tag = "type", rename = "content_block_delta")]
struct DeltaEvent<'a> {
	index: usize,
	delta: Delta<'a>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
enum Delta<'a> {
	TextDelta { text: &'a str },
	ThinkingDelta { thinking: &'a str },
	InputJsonDelta { partial_json: &'a str },
	SignatureDelta { signature: &'a str },
}

#[cfg(test)]
mod tests {
	use std::time::Instant;

	use rstest::rstest;
	use serde_json::json;

	use super::*;

	#[test]
	fn emits_redacted_reasoning_in_a_separate_block() {
		let mut writer = StreamWriter::new();
		let mut drops = Drops::default();
		for event in [
			Event::Reasoning("first".into()),
			Event::Signature("sig-1".into()),
			Event::RedactedReasoning("opaque".to_string()),
			Event::Text("Hi".into()),
		] {
			writer.write(event, &mut drops);
		}
		let sent = String::from_utf8(writer.output().to_vec()).unwrap();
		let blocks: Vec<Value> = sent
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.map(|data| serde_json::from_str::<Value>(data).unwrap())
			.filter(|event| event["type"] != "content_block_delta")
			.collect();
		assert_eq!(
			blocks,
			[
				json!({"type": "content_block_start", "index": 0,
					"content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
				json!({"type": "content_block_stop", "index": 0}),
				json!({"type": "content_block_start", "index": 1,
					"content_block": {"type": "redacted_thinking", "data": "opaque"}}),
				json!({"type": "content_block_stop", "index": 1}),
				json!({"type": "content_block_start", "index": 2,
					"content_block": {"type": "text", "text": ""}}),
			]
		);
	}

	fn tool_delta(name: Option<&str>, arguments: &'static str) -> Event<'static> {
		Event::ToolDelta {
			index: 0,
			id: None,
			name: name.map(str::to_string),
			arguments: Some(arguments.into()),
			signature: None,
		}
	}

	#[rstest]
	#[case::inside_null([tool_delta(Some("f"), "n"), tool_delta(None, " "), tool_delta(None, "ull")], "n ull")]
	#[case::with_a_late_name([tool_delta(None, "{"), tool_delta(None, "}"), tool_delta(Some("f"), " ")], "{} ")]
	fn blank_fragments_reach_the_client_with_the_arguments(
		#[case] fragments: [Event<'static>; 3],
		#[case] sent: &str,
	) {
		let mut writer = StreamWriter::new();
		let mut drops = Drops::when_logged();
		let wrote = fragments.map(|fragment| writer.write(fragment, &mut drops));
		assert_eq!(wrote, [false, false, true]);
		let output = String::from_utf8(writer.output().to_vec()).unwrap();
		let (_, delta) = output.trim_end().rsplit_once("data: ").unwrap();
		let delta: Value = serde_json::from_str(delta).unwrap();
		assert_eq!(delta["delta"]["partial_json"], sent);
	}

	#[test]
	fn blank_fragments_cost_no_more_than_sent_ones() {
		let time = |fragment| {
			let mut writer = StreamWriter::new();
			let mut drops = Drops::when_logged();
			writer.write(tool_delta(Some("f"), ""), &mut drops);
			let start = Instant::now();
			for _ in 0..20_000 {
				writer.write(tool_delta(None, fragment), &mut drops);
			}
			start.elapsed()
		};
		let (blank, sent) = (time(" "), time("1"));
		assert!(blank < sent * 3, "blank {blank:?}, sent {sent:?}");
	}
}
