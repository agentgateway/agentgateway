use std::borrow::Cow;

use rstest::rstest;
use serde_json::{Value, json};

use super::StreamReader;
use super::render::cap_thinking_budget_to_max_tokens;
use crate::conversion::ir::stream::{Event, ReadEvents, StreamState};
use crate::conversion::ir::{
	DropReason, Drops, Effort, ReadIntoIr, Reasoning, ReasoningMode, RequestField, WriteFromIr,
};
use crate::{AIError, InputFormat, types};

const BUDGET: RequestField<ReasoningMode> = RequestField::new(
	ReasoningMode::Budget {
		tokens: RequestField::new(1024, "thinking.budget_tokens"),
		fallback_effort: Effort::Low,
	},
	"thinking",
);

#[test]
fn requires_max_tokens() {
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"messages": [{"role": "user", "content": "hello"}],
	}))
	.expect("failed to parse request");
	assert!(matches!(
		(&request).into_ir(&mut Drops::new(false)),
		Err(AIError::RequestParsing(InputFormat::Messages, _))
	));
}

/// A block on the wrong side of the conversation is left unread rather than moved to another turn.
#[rstest]
#[case::call_in_user_turn(
	"user",
	json!({"type": "tool_use", "id": "call_1", "name": "lookup", "input": {}})
)]
#[case::result_in_assistant_turn(
	"assistant",
	json!({"type": "tool_result", "tool_use_id": "call_1", "content": "ok"})
)]
#[case::reasoning_in_user_turn(
	"user",
	json!({"type": "thinking", "thinking": "hmm", "signature": "sig"})
)]
fn skips_misplaced_blocks(#[case] role: &str, #[case] block: Value) {
	let request: types::messages::typed::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 64,
		"messages": [{"role": role, "content": [{"type": "text", "text": "hi"}, block]}],
	}))
	.expect("failed to parse request");
	let mut dropped = Drops::new(true);
	let read = request.into_ir(&mut dropped).expect("reads");
	assert_eq!(read.history.len(), 1);
	assert_eq!(
		dropped
			.list
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("messages[0].content[1]", DropReason::Unread)]
	);
}

#[rstest]
#[case::budget(
	json!({"thinking": {"type": "enabled", "budget_tokens": 1024}}),
	Reasoning { mode: Some(BUDGET), effort: None, display: None }
)]
#[case::budget_with_effort(
	json!({
		"thinking": {"type": "enabled", "budget_tokens": 1024, "display": "summarized"},
		"output_config": {"effort": "max"},
	}),
	Reasoning {
		mode: Some(BUDGET),
		effort: Some(RequestField::new(Effort::Max, "output_config.effort")),
		display: Some(RequestField::new("summarized".to_string(), "thinking.display")),
	}
)]
#[case::effort_only(
	json!({"output_config": {"effort": "medium"}}),
	Reasoning {
		mode: None,
		effort: Some(RequestField::new(Effort::Medium, "output_config.effort")),
		display: None,
	}
)]
fn reads_reasoning(#[case] fields: Value, #[case] expected: Reasoning) {
	let mut request = json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 1024,
		"messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}],
	});
	let Value::Object(fields) = fields else {
		panic!("fields are an object");
	};
	request
		.as_object_mut()
		.expect("request is an object")
		.extend(fields);
	let request: types::messages::typed::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let read = request.into_ir(&mut Drops::new(false)).expect("reads");
	assert_eq!(read.reasoning, expected);
}

/// Messages names only `standard`, `priority` and `batch`.
#[rstest]
#[case::openai_default("default", Some("standard"))]
#[case::standard("standard", Some("standard"))]
#[case::priority("priority", Some("priority"))]
#[case::batch("batch", Some("batch"))]
#[case::flex("flex", None)]
#[case::scale("scale", None)]
fn writes_reply_service_tier(#[case] tier: &str, #[case] expected: Option<&str>) {
	let reply = crate::conversion::ir::Reply {
		id: "msg_1".to_string(),
		model: "gemini-3-pro".to_string(),
		parts: Vec::new(),
		stop_reason: crate::conversion::ir::StopReason::Completed,
		usage: None,
		speed: None,
		service_tier: Some(tier.to_string()),
		stop_details: None,
	};
	let mut dropped = Drops::new(true);
	let Ok(response) = types::messages::typed::MessagesResponse::from_ir(
		reply,
		(super::ReplyOptions::default(), &mut dropped),
	);
	assert_eq!(response.usage.service_tier.as_deref(), expected);
	assert_eq!(dropped.list.is_empty(), expected.is_some());
}

#[test]
fn cap_thinking_budget_enforces_anthropic_bounds() {
	assert_eq!(cap_thinking_budget_to_max_tokens(1, 4096), None);
	assert_eq!(cap_thinking_budget_to_max_tokens(1024, 1024), None);
	assert_eq!(cap_thinking_budget_to_max_tokens(1024, 1025), Some(1024));
	assert_eq!(cap_thinking_budget_to_max_tokens(8192, 4096), Some(4095));
}

#[rstest]
#[case::text(
	r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi there"}}"#,
	true
)]
#[case::reasoning(r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me see"}}"#, true)]
#[case::escaped_text(
	r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi\nthere"}}"#,
	false
)]
fn streamed_deltas_borrow_from_the_frame_unless_escaped(
	#[case] frame: &str,
	#[case] borrowed: bool,
) {
	let frame_bytes = frame.as_bytes().as_ptr_range();
	let mut deltas = 0;
	StreamReader::new(false)
		.read(frame.as_bytes(), &mut StreamState::default(), |event, _| {
			let (Event::Text(delta) | Event::Reasoning(delta)) = event else {
				panic!("expected a text or reasoning delta");
			};
			let from_frame =
				matches!(&delta, Cow::Borrowed(text) if frame_bytes.contains(&text.as_ptr()));
			assert_eq!(from_frame, borrowed, "{delta:?}");
			deltas += 1;
		})
		.unwrap();
	assert_eq!(deltas, 1);
}
