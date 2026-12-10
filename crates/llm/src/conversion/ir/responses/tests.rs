use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use crate::AIError;
use crate::conversion::ir::{Drops, ReadIntoIr, Request, WriteFromIr};
use crate::types::responses;
use crate::types::responses::typed::Response;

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
