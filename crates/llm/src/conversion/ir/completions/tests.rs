use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use crate::conversion::ir::tests::{completions_reply, translate_completions, user_content};
use crate::conversion::ir::{self, DropReason, Drops};
use crate::types::completions::typed as completions;
use crate::{AIError, types};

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

#[test]
fn records_completions_reader_drops() {
	let request: types::completions::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"messages": [
			{"role": "user", "content": "hi"},
			{"role": "system", "content": "Be brief.", "name": "rules"},
			{"role": "function", "name": "lookup", "content": null},
		],
	}))
	.expect("failed to parse request");
	let mut dropped = Drops::new(true);
	let request = ir::completions::request::parse(&request, &mut dropped).expect("reads");
	// A legacy function message without content has nothing to send.
	assert_eq!(request.history.len(), 2);
	assert_eq!(
		drops(&dropped),
		vec![("messages[1].name", DropReason::Unread)]
	);
}

/// Chat Completions takes cache breakpoints only on text, so marks elsewhere are dropped even for
/// a model that supports them.
#[test]
fn records_completions_cache_drops() {
	let (request, dropped) = messages_to_completions(json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 64,
		"tools": [{
			"name": "lookup",
			"input_schema": {"type": "object"},
			"cache_control": {"type": "ephemeral"},
		}],
		"messages": [
			{"role": "user", "content": [
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="},
					"cache_control": {"type": "ephemeral"}},
			]},
			{"role": "assistant", "content": [
				{"type": "tool_use", "id": "call_1", "name": "lookup", "input": {},
					"cache_control": {"type": "ephemeral"}},
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "call_1", "content": "ok"},
			]},
		],
	}))
	.expect("translates");
	assert_eq!(
		drops(&dropped),
		vec![
			(
				"messages[0].content[0].cache_control",
				DropReason::Unsupported
			),
			(
				"messages[1].content[0].cache_control",
				DropReason::Unsupported
			),
			("tools[0].cache_control", DropReason::Unsupported),
		]
	);
	let wire = serde_json::to_value(request).expect("completions request serializes");
	assert_eq!(wire["messages"][0]["content"][0]["type"], "image_url");
	assert_eq!(wire["messages"][1]["tool_calls"][0]["id"], "call_1");
}

#[rstest]
#[case::thinking_off("gpt-5.6-luna", json!({"thinking": {"type": "disabled"}}))]
#[case::model_without_effort("gpt-4o", json!({}))]
fn drops_completions_reasoning_effort(#[case] model: &str, #[case] fields: Value) {
	let mut request = json!({
		"model": model,
		"max_tokens": 64,
		"output_config": {"effort": "high"},
		"messages": [{"role": "user", "content": "hi"}],
	});
	request
		.as_object_mut()
		.expect("request is an object")
		.extend(fields.as_object().expect("fields are an object").clone());
	let (request, dropped) = messages_to_completions(request).expect("translates");
	assert_eq!(request.reasoning_effort, None);
	assert_eq!(
		drops(&dropped),
		vec![("output_config.effort", DropReason::Unsupported)]
	);
}

fn messages_to_completions(request: Value) -> Result<(completions::Request, Drops), AIError> {
	let request: types::messages::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let mut dropped = Drops::new(true);
	let request = ir::messages::request::parse(&request, &mut dropped)?;
	let request = ir::completions::request::render(request, &mut dropped)?;
	Ok((request, dropped))
}

fn drops(dropped: &Drops) -> Vec<(&str, DropReason)> {
	dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect()
}
