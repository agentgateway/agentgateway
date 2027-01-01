//! Streamed and buffered replies must agree. Readers and writers are compared separately so their
//! mistakes cannot cancel out.

use std::collections::{BTreeMap, HashMap};

use agent_core::strng::Strng;
use bytes::BytesMut;

use super::*;
use crate::conversion::ir::stream::{Ending, Event, Start, Telemetry, Translation, WriteEvents};
use crate::conversion::ir::{
	self, Drops, ProviderError, ReadIntoIr, Reply, ReplyPart, StopReason, ToolArguments, Usage,
	WriteFromIr,
};
use crate::types::completions::typed as completions;
use crate::types::messages::typed::{
	ContentBlock, ContentBlockDelta, MessagesResponse, MessagesStreamEvent,
};

#[rstest]
#[case::text(
	json!({"content": "Hello"}),
	vec![
		json!({"role": "assistant", "content": ""}),
		json!({"content": "Hel"}),
		json!({"content": "lo"}),
	],
	"stop",
)]
#[case::refusal(
	json!({"content": null, "refusal": "I cannot help."}),
	vec![json!({"refusal": "I cannot "}), json!({"refusal": "help."})],
	"stop",
)]
#[case::text_then_refusal(
	json!({"content": "Well, ", "refusal": "no."}),
	vec![json!({"content": "Well, "}), json!({"refusal": "no."})],
	"stop",
)]
#[case::call_then_stop(
	json!({"content": null, "tool_calls": [call("a", "f", "{\"x\": 1}")]}),
	vec![
		json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "f", "arguments": "{\"x\""}}]}),
		json!({"tool_calls": [{"index": 0, "function": {"arguments": ": 1}"}}]}),
	],
	"stop",
)]
#[case::call_then_tool_calls(
	json!({"content": null, "tool_calls": [call("a", "f", "{}")]}),
	vec![json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "f", "arguments": "{}"}}]})],
	"tool_calls",
)]
#[case::interleaved_calls(
	json!({"content": null, "tool_calls": [call("a", "f", "{\"x\": 1}"), call("b", "g", "{\"y\":2}")]}),
	vec![
		json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "f", "arguments": "{\"x\""}}]}),
		json!({"tool_calls": [{"index": 1, "id": "b", "function": {"name": "g", "arguments": "{\"y\""}}]}),
		json!({"tool_calls": [{"index": 0, "function": {"arguments": ": 1}"}}]}),
		json!({"tool_calls": [{"index": 1, "function": {"arguments": ":2}"}}]}),
	],
	"tool_calls",
)]
#[case::signed_reasoning(
	json!({"reasoning_content": "Think.", "reasoning_signature": "sig", "content": "Hi"}),
	vec![
		json!({"reasoning_content": "Thi"}),
		json!({"reasoning_content": "nk."}),
		json!({"reasoning_signature": "sig"}),
		json!({"content": "Hi"}),
	],
	"stop",
)]
#[case::length(json!({"content": "Hel"}), vec![json!({"content": "Hel"})], "length")]
fn completions_stream_reads_as_buffered(
	#[case] message: Value,
	#[case] deltas: Vec<Value>,
	#[case] finish_reason: &str,
) {
	let mut body = json!({
		"id": "chatcmpl-1", "object": "chat.completion", "created": 1, "model": "gpt-x",
		"service_tier": "flex",
		"choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
		"usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5},
	});
	body["choices"][0]["message"]["role"] = json!("assistant");
	let buffered = serde_json::from_value::<completions::Response>(body)
		.unwrap()
		.into_ir(&mut Drops::default())
		.unwrap();

	let chunk = |choices: Value| {
		json!({
			"id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1, "model": "gpt-x",
			"service_tier": "flex", "choices": choices,
		})
	};
	let mut chunks: Vec<Value> = deltas
		.into_iter()
		.map(|delta| chunk(json!([{"index": 0, "delta": delta}])))
		.collect();
	chunks.push(chunk(
		json!([{"index": 0, "delta": {}, "finish_reason": finish_reason}]),
	));
	let mut usage = chunk(json!([]));
	usage["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5});
	chunks.push(usage);

	let mut translation = Translation::new(
		LIMIT,
		ir::completions::StreamReader::new(false),
		Collector::default(),
	);
	let mut telemetry = Telemetry::new(log().1, false);
	for data in chunks
		.iter()
		.map(Value::to_string)
		.chain([DONE.to_string()])
	{
		translation.push(format!("data: {data}\n\n").as_bytes());
		translation.read_buffered(&mut telemetry);
	}
	translation.finish(&mut telemetry);

	assert_eq!(translation.writer.into_reply(), buffered);
}

#[rstest]
#[case::text(
	vec![text("Hello")],
	vec![Event::Text("Hel".into()), Event::Text("lo".into())],
	StopReason::Completed,
)]
#[case::refusal(
	vec![ReplyPart::Refusal("I cannot help.".into())],
	vec![Event::Refusal("I cannot ".into()), Event::Refusal("help.".into())],
	StopReason::Completed,
)]
#[case::text_then_refusal(
	vec![text("Well, "), ReplyPart::Refusal("no.".into())],
	vec![Event::Text("Well, ".into()), Event::TextDone, Event::Refusal("no.".into())],
	StopReason::Completed,
)]
#[case::call(
	vec![tool_call("a", "f", "{\"x\": 1}")],
	vec![tool_start(0, "a", "f", "{\"x\""), tool_arguments(0, ": 1}")],
	StopReason::Completed,
)]
#[case::interleaved_calls(
	vec![tool_call("a", "f", "{\"x\": 1}"), tool_call("b", "g", "{\"y\":2}")],
	vec![
		tool_start(0, "a", "f", "{\"x\""),
		tool_start(1, "b", "g", "{\"y\""),
		tool_arguments(0, ": 1}"),
		tool_arguments(1, ":2}"),
	],
	StopReason::Completed,
)]
#[case::signed_reasoning(
	vec![ReplyPart::Reasoning { text: "Think.".into(), signature: "sig".into() }, text("Hi")],
	vec![
		Event::Reasoning("Thi".into()),
		Event::Reasoning("nk.".into()),
		Event::Signature("sig".into()),
		Event::Text("Hi".into()),
	],
	StopReason::Completed,
)]
#[case::call_with_null_arguments(
	vec![tool_call("a", "f", " null")],
	vec![tool_start(0, "a", "f", " nu"), tool_arguments(0, "ll")],
	StopReason::Completed,
)]
#[case::call_with_blank_arguments(
	vec![tool_call("a", "f", " \n")],
	vec![tool_start(0, "a", "f", " "), tool_arguments(0, "\n")],
	StopReason::Completed,
)]
#[case::call_after_leading_space(
	vec![tool_call("a", "f", " {\"x\": 1}")],
	vec![tool_start(0, "a", "f", " "), tool_arguments(0, "{\"x\""), tool_arguments(0, ": 1}")],
	StopReason::Completed,
)]
#[case::stop_sequence_after_call(
	vec![tool_call("a", "f", "{}")],
	vec![tool_start(0, "a", "f", "{}")],
	StopReason::StopSequence(Some("END".into())),
)]
#[case::length(vec![text("Hel")], vec![Event::Text("Hel".into())], StopReason::Length)]
fn messages_stream_writes_as_buffered(
	#[case] parts: Vec<ReplyPart>,
	#[case] events: Vec<Event<'static>>,
	#[case] stop_reason: StopReason,
) {
	let usage = Some(Usage {
		input_tokens: 3,
		output_tokens: 2,
		..Default::default()
	});
	let mut drops = Drops::default();
	let mut writer = ir::messages::StreamWriter::new();
	writer.write(
		Event::Start(Start {
			id: "msg_1".into(),
			model: "claude".into(),
			speed: None,
			service_tier: None,
		}),
		&mut drops,
	);
	for event in events {
		writer.write(event, &mut drops);
	}
	let ending = Ending {
		reason: Some(stop_reason.clone()),
		stop_details: None,
	};
	writer.finish(Some(ending), usage, &mut drops);
	let streamed = read_message(std::str::from_utf8(writer.output()).unwrap());

	let reply = Reply {
		id: "msg_1".into(),
		model: "claude".into(),
		parts,
		stop_reason,
		usage,
		speed: None,
		service_tier: None,
		stop_details: None,
	};
	let Ok(buffered) =
		MessagesResponse::from_ir(reply, (ir::messages::ReplyOptions::default(), &mut drops));

	assert_eq!(client_view(&streamed), client_view(&buffered));
}

#[derive(Default)]
struct Collector {
	start: Option<Start>,
	parts: Vec<ReplyPart>,
	text_open: bool,
	/// Where each provider call index sits in `parts`.
	calls: HashMap<u32, usize>,
	ended: Option<(StopReason, Option<Usage>)>,
	output: BytesMut,
}

impl Collector {
	fn into_reply(self) -> Reply {
		let Start {
			id,
			model,
			speed,
			service_tier,
		} = self.start.expect("the reply started");
		let (stop_reason, usage) = self.ended.expect("the reply ended");
		Reply {
			id,
			model,
			parts: self.parts,
			stop_reason,
			usage,
			speed,
			service_tier,
			stop_details: None,
		}
	}

	fn open_text(&mut self, part: ReplyPart) {
		assert!(
			!self.text_open,
			"TextDone separates text from a refusal: {:?} then {part:?}",
			self.parts.last()
		);
		self.text_open = true;
		self.parts.push(part);
	}
}

impl WriteEvents for Collector {
	fn write(&mut self, event: Event<'_>, _drops: &mut Drops) -> bool {
		match event {
			Event::Start(start) => assert!(self.start.replace(start).is_none(), "one start"),
			Event::Text(delta) => match self.parts.last_mut() {
				Some(ReplyPart::Text { text, .. }) if self.text_open => text.push_str(&delta),
				_ => self.open_text(text(&delta)),
			},
			Event::Refusal(delta) => match self.parts.last_mut() {
				Some(ReplyPart::Refusal(refusal)) if self.text_open => refusal.push_str(&delta),
				_ => self.open_text(ReplyPart::Refusal(delta.into_owned())),
			},
			Event::TextDone => self.text_open = false,
			Event::Reasoning(delta) => {
				self.text_open = false;
				if let Some(ReplyPart::Reasoning { text, .. }) = self.parts.last_mut() {
					text.push_str(&delta);
				} else {
					self.parts.push(ReplyPart::Reasoning {
						text: delta.into_owned(),
						signature: String::new(),
					});
				}
			},
			Event::Signature(delta) => match self.parts.last_mut() {
				Some(ReplyPart::Reasoning { signature, .. }) => signature.push_str(&delta),
				last => panic!("signature after {last:?}"),
			},
			Event::ToolDelta {
				index,
				id,
				name,
				arguments,
				signature,
			} => {
				self.text_open = false;
				let delta = arguments.unwrap_or_default();
				if let Some(&position) = self.calls.get(&index) {
					let ReplyPart::ToolCall { arguments, .. } = &mut self.parts[position] else {
						unreachable!("`calls` points at tool calls");
					};
					assert_eq!((id, name, signature), (None, None, None));
					*arguments = ToolArguments::from(format!("{}{delta}", arguments.as_str()));
				} else {
					self.calls.insert(index, self.parts.len());
					self.parts.push(ReplyPart::ToolCall {
						id: id.expect("a call starts with its ID"),
						name: name.expect("a call starts with its name"),
						arguments: ToolArguments::from(delta.into_owned()),
						thought_signature: signature,
					});
				}
			},
			Event::ServiceTier { .. }
			| Event::SignatureOnly(_)
			| Event::ReasoningDone
			| Event::RedactedReasoning(_)
			| Event::ToolDone { .. } => {
				panic!("Chat Completions has no such event")
			},
		}
		true
	}

	fn finish(&mut self, ending: Option<Ending>, usage: Option<Usage>, _drops: &mut Drops) {
		let reason = ending
			.and_then(|ending| ending.reason)
			.expect("the provider gave a finish reason");
		assert!(self.ended.replace((reason, usage)).is_none(), "one ending");
	}

	fn fail(&mut self, error: ProviderError, _usage: Option<Usage>) {
		panic!("the stream failed: {error:?}");
	}

	fn started(&self) -> bool {
		self.start.is_some()
	}

	fn ending_name(&self) -> Option<Strng> {
		None
	}

	fn output(&mut self) -> &mut BytesMut {
		&mut self.output
	}
}

fn read_message(sse: &str) -> MessagesResponse {
	let mut events = sse
		.lines()
		.filter_map(|line| line.strip_prefix("data: "))
		.map(|data| serde_json::from_str::<MessagesStreamEvent>(data).unwrap());
	let Some(MessagesStreamEvent::MessageStart { mut message }) = events.next() else {
		panic!("the stream starts with message_start");
	};
	let mut open = BTreeMap::<usize, String>::new();
	for event in events.by_ref() {
		match event {
			MessagesStreamEvent::ContentBlockStart {
				index,
				content_block,
			} => {
				assert_eq!(index, message.content.len(), "blocks start in order");
				message.content.push(content_block);
				open.insert(index, String::new());
			},
			MessagesStreamEvent::ContentBlockDelta { index, delta } => {
				let input = open.get_mut(&index).expect("the block is open");
				match (&mut message.content[index], delta) {
					(ContentBlock::Text(block), ContentBlockDelta::TextDelta { text }) => {
						block.text.push_str(&text);
					},
					(
						ContentBlock::Thinking { thinking, .. },
						ContentBlockDelta::ThinkingDelta { thinking: delta },
					) => thinking.push_str(&delta),
					(
						ContentBlock::Thinking { signature, .. },
						ContentBlockDelta::SignatureDelta { signature: delta },
					) => signature.push_str(&delta),
					(ContentBlock::ToolUse { .. }, ContentBlockDelta::InputJsonDelta { partial_json }) => {
						input.push_str(&partial_json);
					},
					(block, delta) => panic!("{delta:?} in {block:?}"),
				}
			},
			MessagesStreamEvent::ContentBlockStop { index } => {
				let received = open.remove(&index).expect("the block is open");
				if let ContentBlock::ToolUse { input, .. } = &mut message.content[index]
					&& !received.is_empty()
				{
					*input = serde_json::from_str(&received).unwrap();
				}
			},
			MessagesStreamEvent::MessageDelta { delta, .. } => {
				message.stop_reason = delta.stop_reason;
				message.stop_sequence = delta.stop_sequence;
				break;
			},
			other => panic!("unexpected {other:?}"),
		}
	}
	assert!(open.is_empty(), "every block stops before the message ends");
	assert!(matches!(
		events.next(),
		Some(MessagesStreamEvent::MessageStop)
	));
	assert!(events.next().is_none(), "message_stop is last");
	message
}

fn client_view(message: &MessagesResponse) -> Value {
	json!({
		"id": message.id,
		"model": message.model,
		"content": message.content,
		"stop_reason": message.stop_reason,
		"stop_sequence": message.stop_sequence,
	})
}

fn call(id: &str, name: &str, arguments: &str) -> Value {
	json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
}

fn text(text: &str) -> ReplyPart {
	ReplyPart::Text {
		text: text.into(),
		citations: Vec::new(),
	}
}

fn tool_call(id: &str, name: &str, arguments: &str) -> ReplyPart {
	ReplyPart::ToolCall {
		id: id.into(),
		name: name.into(),
		arguments: ToolArguments::from(arguments.to_string()),
		thought_signature: None,
	}
}

fn tool_start(index: u32, id: &str, name: &str, arguments: &'static str) -> Event<'static> {
	Event::ToolDelta {
		index,
		id: Some(id.into()),
		name: Some(name.into()),
		arguments: Some(arguments.into()),
		signature: None,
	}
}

fn tool_arguments(index: u32, arguments: &'static str) -> Event<'static> {
	Event::ToolDelta {
		index,
		id: None,
		name: None,
		arguments: Some(arguments.into()),
		signature: None,
	}
}
