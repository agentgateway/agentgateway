use std::collections::HashMap;

use serde_json::json;

use crate::AIError;
use crate::conversion::ir::completions::request::RequestOptions;
use crate::conversion::ir::{
	DropReason, Drops, ReadIntoIr, Request, Tool, ToolChoice, WriteFromIr,
};
use crate::types::completions::typed as completions;

#[test]
fn refuses_completions_max_tokens_over_u32() {
	let request = Request {
		max_output_tokens: Some(u32::MAX as usize + 1),
		..Request::default()
	};
	match completions::Request::from_ir(request, (RequestOptions::default(), &mut Drops::new(false)))
	{
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"max output tokens exceed completions max_completion_tokens range"
		),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

#[test]
fn refuses_completions_choice_of_dropped_tool() {
	let request = Request {
		tools: vec![
			Tool::Server {
				kind: "web_search_20250305".into(),
				name: "web_search".into(),
				cache: None,
				config: HashMap::default(),
			},
			Tool::Function {
				name: "get_weather".into(),
				description: None,
				parameters: Some(json!({"type": "object"})),
				strict: None,
				cache: None,
			},
		],
		tool_choice: Some(ToolChoice::Tool("web_search".into())),
		..Request::default()
	};
	match completions::Request::from_ir(request, (RequestOptions::default(), &mut Drops::new(false)))
	{
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"tool_choice requires a tool that completions cannot send"
		),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

#[test]
fn records_completions_reply_drops() {
	let reply: completions::Response = serde_json::from_value(json!({
		"id": "chatcmpl-1",
		"object": "chat.completion",
		"created": 0,
		"model": "gpt-5",
		"choices": [
			{"index": 0, "finish_reason": "tool_calls", "message": {
				"role": "assistant",
				"content": null,
				"tool_calls": [
					{"type": "function", "id": "call_1", "function": {"name": "lookup", "arguments": "{\"q\":\"docs\"}"}},
					{"type": "custom", "id": "call_2", "custom": {"name": "grep", "input": "docs"}},
				],
			}},
			{"index": 1, "finish_reason": "stop", "message": {"role": "assistant", "content": "other"}},
		],
	}))
	.expect("failed to parse reply");
	let mut dropped = Drops::new(true);
	reply.into_ir(&mut dropped).expect("reads");
	assert_eq!(
		drops(&dropped),
		vec![
			("choices[1]", DropReason::Unread),
			("choices[0].message.tool_calls[1]", DropReason::Unread),
		]
	);
}

#[test]
fn records_completions_reader_drops() {
	let request: completions::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"messages": [
			{"role": "user", "content": "hi"},
			{"role": "system", "content": "Be brief.", "name": "rules"},
			{"role": "function", "name": "lookup", "content": null},
		],
	}))
	.expect("failed to parse request");
	let mut dropped = Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	// A legacy function message without content has nothing to send.
	assert_eq!(request.history.len(), 2);
	assert_eq!(
		drops(&dropped),
		vec![("messages[1].name", DropReason::Unread)]
	);
}

fn drops(dropped: &Drops) -> Vec<(&str, DropReason)> {
	dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect()
}
