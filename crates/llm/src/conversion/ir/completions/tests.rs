use std::fs;

use serde_json::{Value, json};

use crate::AIError;
use crate::conversion::ir::tests::{completions_reply, translate_completions, user_content};
use crate::conversion::ir::{self, DropReason};

#[test]
fn refuses_completions_max_tokens_over_u32() {
	let mut request = user_content(&json!({"type": "text", "text": "hello"}));
	request["max_tokens"] = json!(u64::from(u32::MAX) + 1);
	let request = serde_json::from_value(request).expect("failed to parse request");
	match translate_completions(&request) {
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"max output tokens exceed completions max_completion_tokens range"
		),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

#[test]
fn refuses_completions_choice_of_dropped_tool() {
	let fixture = fs::read_to_string("src/tests/requests/messages/server_tools.json")
		.expect("failed to read fixture");
	let mut request: Value = serde_json::from_str(&fixture).expect("fixture is JSON");
	request["tool_choice"] = json!({"type": "tool", "name": "web_search"});
	let request = serde_json::from_value(request).expect("failed to parse request");
	match translate_completions(&request) {
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"tool_choice requires a tool that completions cannot send"
		),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

#[test]
fn records_completions_reply_drops() {
	let reply = completions_reply(&json!([
		{"index": 0, "finish_reason": "tool_calls", "message": {
			"role": "assistant",
			"content": null,
			"tool_calls": [
				{"type": "function", "id": "call_1", "function": {"name": "lookup", "arguments": "{\"q\":\"docs\"}"}},
				{"type": "custom", "id": "call_2", "custom": {"name": "grep", "input": "docs"}},
			],
		}},
		{"index": 1, "finish_reason": "stop", "message": {"role": "assistant", "content": "other"}},
	]));
	let mut dropped = ir::Drops::new(true);
	ir::completions::reply::parse(reply, &mut dropped).expect("parses");
	let dropped = dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	assert_eq!(
		dropped,
		vec![
			("choices[1]", DropReason::Unread),
			("choices[0].message.tool_calls[1]", DropReason::Unread),
		]
	);
}
