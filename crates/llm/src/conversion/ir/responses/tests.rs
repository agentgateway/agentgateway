use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use crate::AIError;
use crate::conversion::ir::responses::Via;
use crate::conversion::ir::responses::reply::ReplyOptions;
use crate::conversion::ir::{
	Drops, ItemKind, ReadIntoIr, Reply, ReplyPart, Request, StopReason, ToolArguments, WriteFromIr,
};
use crate::types::responses;
use crate::types::responses::typed::{CreateResponse, Response};

#[test]
fn refuses_max_tokens_over_u32() {
	let request = Request {
		max_output_tokens: Some(u32::MAX as usize + 1),
		..Request::default()
	};
	match responses::Request::from_ir(request, &mut Drops::new(false)) {
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"max output tokens exceed responses max_output_tokens range"
		),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

/// A Messages reply is always finished, so a reply it cannot show as finished is refused.
#[rstest]
#[case::failed("failed", json!([]), "responses failed body cannot be represented by messages")]
#[case::in_progress(
	"in_progress",
	json!([]),
	"non-final responses body cannot be represented by messages"
)]
#[case::in_progress_message(
	"completed",
	json!([{"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []}]),
	"in-progress responses message cannot be represented by messages"
)]
#[case::namespaced_call(
	"completed",
	json!([{"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}", "namespace": "docs", "status": "completed"}]),
	"responses namespaced/caller function calls cannot be represented by messages"
)]
#[case::in_progress_call(
	"completed",
	json!([{"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}", "status": "in_progress"}]),
	"in-progress responses function call cannot be represented by messages"
)]
#[case::other_item(
	"completed",
	json!([{"type": "web_search_call", "id": "ws_1", "status": "completed", "action": {"type": "search", "query": "docs"}}]),
	"responses output item cannot be represented by messages"
)]
fn refuses_reply_messages_cannot_show(
	#[case] status: &str,
	#[case] output: Value,
	#[case] expected: &str,
) {
	let fixture = fs::read_to_string("src/tests/response/responses/reasoning.json")
		.expect("failed to read fixture");
	let mut reply: Value = serde_json::from_str(&fixture).expect("fixture is JSON");
	reply["status"] = json!(status);
	reply["output"] = output;
	let reply: Response = serde_json::from_value(reply).expect("failed to parse reply");
	match reply.into_ir(&mut Drops::new(false)) {
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(reason.as_str(), expected),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

fn reasoning_reply(stop_reason: StopReason) -> Reply {
	Reply {
		id: "msg_provider".to_string(),
		model: "claude-opus-5-5".to_string(),
		parts: vec![
			ReplyPart::Reasoning {
				text: "Thinking.".to_string(),
				signature: "sig_1".to_string(),
			},
			ReplyPart::RedactedReasoning {
				data: "redacted_1".to_string(),
			},
			ReplyPart::Refusal("No.".to_string()),
			ReplyPart::ToolCall {
				id: "call_1".to_string(),
				name: "lookup".to_string(),
				arguments: ToolArguments("{\"city\":".to_string()),
			},
		],
		stop_reason,
		usage: None,
		speed: None,
		service_tier: None,
	}
}

/// Signed and redacted reasoning go out in the carrier, and the request reader replays them.
#[test]
fn replays_reasoning_written_to_responses() {
	let mut dropped = Drops::new(true);
	let Ok(response) = Response::from_ir(
		reasoning_reply(StopReason::Length),
		(ReplyOptions::default(), &mut dropped),
	);
	let wire = serde_json::to_value(&response).expect("serializes");
	assert_eq!(wire["id"], "msg_provider");
	assert_eq!(wire["status"], "incomplete");
	assert_eq!(wire["incomplete_details"]["reason"], "max_output_tokens");
	let output = wire["output"].as_array().expect("output is a list");
	let statuses: Vec<_> = output.iter().map(|item| item["status"].clone()).collect();
	assert_eq!(
		statuses,
		["completed", "completed", "completed", "incomplete"]
	);
	assert_eq!(output[2]["content"][0]["refusal"], "No.");
	assert_eq!(output[3]["arguments"], "{\"city\":");
	assert!(dropped.list.is_empty());

	let request: CreateResponse = serde_json::from_value(json!({
		"model": "claude-opus-5-5",
		"input": [output[0], output[1]],
	}))
	.expect("parses");
	let request = request
		.into_ir((Default::default(), &mut dropped))
		.expect("reads");
	let kinds: Vec<_> = request.history.into_iter().map(|item| item.kind).collect();
	assert!(matches!(
		kinds.as_slice(),
		[
			ItemKind::Reasoning { text, signature },
			ItemKind::RedactedReasoning { data },
		] if text == "Thinking." && signature == "sig_1" && data == "redacted_1"
	));
	assert!(dropped.list.is_empty());
}

/// The Chat Completions route keeps the output of its old translator.
#[test]
fn writes_reply_via_completions() {
	let mut dropped = Drops::new(true);
	let options = ReplyOptions {
		via: Some(Via::Completions),
	};
	let Ok(response) = Response::from_ir(
		reasoning_reply(StopReason::ContentFilter),
		(options, &mut dropped),
	);
	let wire = serde_json::to_value(&response).expect("serializes");
	assert_ne!(wire["id"], "msg_provider");
	assert_eq!(wire["status"], "failed");
	assert_eq!(wire["error"]["code"], "content_filter");
	let output = wire["output"].as_array().expect("output is a list");
	let types: Vec<_> = output.iter().map(|item| item["type"].clone()).collect();
	assert_eq!(types, ["reasoning", "reasoning", "function_call"]);
	assert_eq!(output[0]["encrypted_content"], Value::Null);
	assert_eq!(output[2]["id"], "call_1");
	let dropped: Vec<_> = dropped.list.iter().map(|d| d.path.as_str()).collect();
	assert_eq!(dropped, ["reasoning signature", "refusal"]);
}
