use rstest::rstest;
use serde_json::{Value, json};

use super::decode::ReplyContext;
use crate::conversion::ir::{DropReason, Drops, ReadIntoIr, Reply, ReplyPart, StopReason, Usage};
use crate::types::bedrock;

#[rstest]
#[case::end_turn("end_turn", StopReason::Completed)]
#[case::tool_use("tool_use", StopReason::ToolUse)]
#[case::stop_sequence("stop_sequence", StopReason::StopSequence(None))]
#[case::max_tokens("max_tokens", StopReason::Length)]
#[case::context_window("model_context_window_exceeded", StopReason::ContextWindow)]
#[case::content_filtered("content_filtered", StopReason::ContentFilter)]
#[case::guardrail_intervened("guardrail_intervened", StopReason::ContentFilter)]
fn reads_stop_reason(#[case] stop_reason: &str, #[case] expected: StopReason) {
	let reply = read(json!({
		"output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
		"stopReason": stop_reason,
	}));
	assert_eq!(reply.stop_reason, expected);
}

#[test]
fn reads_reasoning_and_images() {
	let reply = read(json!({
		"output": {"message": {"role": "assistant", "content": [
			{"reasoningContent": {"reasoningText": {"text": "signed", "signature": "sig"}}},
			{"reasoningContent": {"reasoningText": {"text": "unsigned"}}},
			{"reasoningContent": {"text": "simple"}},
			{"reasoningContent": {"redactedContent": "opaque"}},
			{"image": {"format": "png", "source": {"bytes": "aGk="}}},
		]}},
		"stopReason": "end_turn",
	}));
	assert_eq!(
		reply.parts,
		vec![
			ReplyPart::Reasoning {
				text: "signed".to_string(),
				signature: "sig".to_string(),
			},
			ReplyPart::Reasoning {
				text: "unsigned".to_string(),
				signature: String::new(),
			},
			ReplyPart::Reasoning {
				text: "simple".to_string(),
				signature: String::new(),
			},
			ReplyPart::RedactedReasoning {
				data: "opaque".to_string(),
			},
			ReplyPart::Image {
				media_type: "image/png".to_string(),
				data: "aGk=".to_string(),
			},
		]
	);
}

#[test]
fn counts_cache_tokens_as_input() {
	let reply = read(json!({
		"output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
		"stopReason": "end_turn",
		"usage": {
			"inputTokens": 16,
			"outputTokens": 9,
			"totalTokens": 2427,
			"cacheReadInputTokens": 15,
			"cacheWriteInputTokens": 2387,
		},
	}));
	assert_eq!(
		reply.usage,
		Some(Usage {
			input_tokens: 2418,
			output_tokens: 9,
			cache_read_tokens: Some(15),
			cache_write_tokens: Some(2387),
			cache_write_lifetimes: None,
			reasoning_tokens: None,
			input_audio_tokens: None,
			output_audio_tokens: None,
			total_tokens: Some(2427),
		})
	);
}

#[test]
fn records_blocks_without_a_reply_part() {
	let response: bedrock::ConverseResponse = serde_json::from_value(json!({
		"output": {"message": {"role": "assistant", "content": [
			{"text": "look"},
			{"document": {"format": "pdf", "name": "notes", "source": {"bytes": "aGk="}}},
		]}},
		"stopReason": "end_turn",
	}))
	.expect("parses");
	let mut dropped = Drops::new(true);
	let reply = response
		.into_ir(ReplyContext {
			id: "id".to_string(),
			model: "model",
			plan: None,
			dropped: &mut dropped,
		})
		.expect("reads");
	assert_eq!(reply.parts.len(), 1);
	assert_eq!(
		dropped
			.list
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("output.message.content[1]", DropReason::Unread)]
	);
}

fn read(response: Value) -> Reply {
	let response: bedrock::ConverseResponse = serde_json::from_value(response).expect("parses");
	response
		.into_ir(ReplyContext {
			id: "id".to_string(),
			model: "model",
			plan: None,
			dropped: &mut Drops::new(false),
		})
		.expect("reads")
}
