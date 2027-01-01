use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use crate::AIError;
use crate::conversion::ir::{
	Drops, ItemKind, ReadIntoIr, Reply, ReplyPart, Request, StopReason, ToolArguments, Usage,
	WriteFromIr,
};
use crate::types::responses;
use crate::types::responses::typed::{CreateResponse, Response, ResponseUsage};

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

/// The provider's total can count more than input plus output.
#[test]
fn reads_the_providers_total_tokens() {
	let usage: ResponseUsage = serde_json::from_value(json!({
		"input_tokens": 3, "input_tokens_details": {"cached_tokens": 0},
		"output_tokens": 4, "output_tokens_details": {"reasoning_tokens": 0},
		"total_tokens": 10,
	}))
	.unwrap();
	assert_eq!(Usage::from(&usage).total_tokens, Some(10));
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
				arguments: ToolArguments::from("{\"city\":".to_string()),
				thought_signature: None,
			},
		],
		stop_reason,
		usage: None,
		speed: None,
		service_tier: None,
		stop_details: None,
	}
}

#[rstest]
#[case::unsigned("", "incomplete")]
#[case::signed("sig_1", "completed")]
fn early_stop_leaves_signed_reasoning_completed(#[case] signature: &str, #[case] status: &str) {
	let mut reply = reasoning_reply(StopReason::Length);
	reply.parts = vec![ReplyPart::Reasoning {
		text: "Thinking.".to_string(),
		signature: signature.to_string(),
	}];
	let Ok(response) = Response::from_ir(reply, &mut Drops::new(false));
	let wire = serde_json::to_value(&response).expect("serializes");
	assert_eq!(wire["status"], "incomplete");
	assert_eq!(wire["output"][0]["status"], status);
}

#[rstest]
#[case::finished(r#"{"x": 1}"#, "completed")]
#[case::interrupted(r#"{"x": "#, "incomplete")]
fn early_stop_leaves_every_interrupted_call_incomplete(
	#[case] first_arguments: &str,
	#[case] first_status: &str,
) {
	let mut reply = reasoning_reply(StopReason::Length);
	reply.parts = [first_arguments, "{"]
		.map(|arguments| ReplyPart::ToolCall {
			id: "call_1".to_string(),
			name: "f".to_string(),
			arguments: arguments.to_string().into(),
			thought_signature: None,
		})
		.into();
	let Ok(response) = Response::from_ir(reply, &mut Drops::new(false));
	let wire = serde_json::to_value(&response).expect("serializes");
	assert_eq!(wire["output"][0]["status"], first_status);
	assert_eq!(wire["output"][1]["status"], "incomplete");
}

#[test]
fn replays_reasoning_written_to_responses() {
	let mut dropped = Drops::new(true);
	let Ok(response) = Response::from_ir(reasoning_reply(StopReason::Length), &mut dropped);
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
	assert_eq!(dropped.list, []);

	let request: CreateResponse = serde_json::from_value(json!({
		"model": "claude-opus-5-5",
		"input": [output[0], output[1]],
	}))
	.expect("parses");
	let request = request.into_ir(&mut dropped).expect("reads");
	let kinds: Vec<_> = request.history.into_iter().map(|item| item.kind).collect();
	assert!(matches!(
		kinds.as_slice(),
		[
			ItemKind::Reasoning { text, signature },
			ItemKind::RedactedReasoning { data },
		] if text == "Thinking." && signature == "sig_1" && data == "redacted_1"
	));
	assert_eq!(dropped.list, []);
}
