//! Focused checks of the Interactions writer and reader, fed through the other readers and writers.

use bytes::Bytes;
use rstest::rstest;
use serde_json::{Value, json};

use crate::conversion::interactions;
use crate::conversion::ir::{self, DropReason, Dropped, ReadIntoIr, ToolArguments, WriteFromIr};
use crate::types::completions::typed as completions;
use crate::types::interactions as wire;
use crate::types::messages::typed as messages;
use crate::{AIError, InputFormat};

#[test]
fn sends_completions_tool_history() {
	let (request, dropped) = completions_to_interactions(json!({
		"model": "gemini-3-flash",
		"max_completion_tokens": 256,
		"stop": ["END"],
		"messages": [
			{"role": "system", "content": "Be brief."},
			{"role": "user", "content": [
				{"type": "text", "text": "What is in this picture, and the weather?"},
				{"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA", "detail": "low"}},
			]},
			{"role": "assistant", "content": null, "tool_calls": [
				{"id": "call_1", "type": "function",
					"function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}},
				{"id": "call_2", "type": "function", "function": {"name": "get_time", "arguments": ""}},
			]},
			{"role": "tool", "tool_call_id": "call_2", "content": "noon"},
			{"role": "tool", "tool_call_id": "call_1", "content": [{"type": "text", "text": "sunny"}]},
		],
		"tools": [{"type": "function", "function": {
			"name": "get_weather", "description": "Weather", "parameters": {"type": "object"},
		}}],
		"tool_choice": {"type": "function", "function": {"name": "get_weather"}},
	}));
	assert_eq!(dropped, vec![]);
	assert_eq!(
		request,
		json!({
			"model": "gemini-3-flash",
			"system_instruction": "Be brief.",
			"input": [
				{"type": "user_input", "content": [
					{"type": "text", "text": "What is in this picture, and the weather?"},
					{"type": "image", "data": "AAAA", "mime_type": "image/png", "resolution": "low"},
				]},
				{"type": "function_call", "id": "call_1", "name": "get_weather", "arguments": {"city": "Paris"}},
				{"type": "function_call", "id": "call_2", "name": "get_time", "arguments": {}},
				{"type": "function_result", "call_id": "call_2", "name": "get_time",
					"result": [{"type": "text", "text": "noon"}]},
				{"type": "function_result", "call_id": "call_1", "name": "get_weather",
					"result": [{"type": "text", "text": "sunny"}]},
			],
			"tools": [{"type": "function", "name": "get_weather", "description": "Weather",
				"parameters": {"type": "object"}}],
			"generation_config": {
				"max_output_tokens": 256,
				"stop_sequences": ["END"],
				"tool_choice": {"allowed_tools": {"mode": "any", "tools": ["get_weather"]}},
			},
			"store": false,
		})
	);
}

#[test]
fn records_messages_request_drops() {
	let (request, dropped) = messages_to_interactions(json!({
		"model": "gemini-3-flash",
		"max_tokens": 64,
		"temperature": 0.2,
		"top_k": 5,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
		"messages": [
			{"role": "user", "content": "hi"},
			{"role": "assistant", "content": [
				{"type": "thinking", "thinking": "hmm", "signature": "anthropic"},
				{"type": "redacted_thinking", "data": "opaque"},
				{"type": "text", "text": "ok"},
			]},
			{"role": "user", "content": "again"},
		],
		"tools": [
			{"name": "t", "input_schema": {"type": "object"}, "strict": true},
			{"type": "web_search_20250305", "name": "web_search"},
		],
		"metadata": {"user_id": "user_1"},
	}));
	assert_eq!(
		borrowed(&dropped),
		vec![
			("temperature", DropReason::Unsupported),
			("top_k", DropReason::Unsupported),
			("user", DropReason::Unsupported),
			("system[0].cache_control", DropReason::Unsupported),
			("messages[1].content[0]", DropReason::Unsupported),
			("messages[1].content[1]", DropReason::Unsupported),
			("tools[0].strict", DropReason::Unsupported),
			("tools[1]", DropReason::Unsupported),
		]
	);
	assert_eq!(
		request["input"],
		json!([
			{"type": "user_input", "content": [{"type": "text", "text": "hi"}]},
			{"type": "model_output", "content": [{"type": "text", "text": "ok"}]},
			{"type": "user_input", "content": [{"type": "text", "text": "again"}]},
		])
	);
	assert_eq!(request["system_instruction"], "sys");
}

#[rstest]
#[case::effort(json!({"type": "adaptive"}), json!({"effort": "medium"}), json!({"thinking_level": "medium", "thinking_summaries": "auto"}))]
#[case::max_clamps(json!({"type": "adaptive"}), json!({"effort": "max"}), json!({"thinking_level": "xhigh", "thinking_summaries": "auto"}))]
#[case::budget(json!({"type": "enabled", "budget_tokens": 3000}), Value::Null, json!({"thinking_level": "medium", "thinking_summaries": "auto"}))]
#[case::omitted(json!({"type": "adaptive", "display": "omitted"}), json!({"effort": "high"}), json!({"thinking_level": "high", "thinking_summaries": "none"}))]
#[case::adaptive(json!({"type": "adaptive"}), Value::Null, Value::Null)]
#[case::between_tools_off(json!({"type": "between_tools"}), json!({"effort": "high"}), Value::Null)]
fn sends_messages_thinking(
	#[case] thinking: Value,
	#[case] output_config: Value,
	#[case] expected: Value,
) {
	let mut request = json!({
		"model": "gemini-3-flash",
		"max_tokens": 4096,
		"thinking": thinking,
		"messages": [{"role": "user", "content": "hi"}],
	});
	if !output_config.is_null() {
		request["output_config"] = output_config;
	}
	let (request, _) = messages_to_interactions(request);
	let config = &request["generation_config"];
	assert_eq!(config["thinking_level"], expected["thinking_level"]);
	assert_eq!(config["thinking_summaries"], expected["thinking_summaries"]);
}

#[test]
fn refuses_streamed_requests() {
	let request = completions_request(json!({
		"model": "gemini-3-flash",
		"stream": true,
		"messages": [{"role": "user", "content": "hi"}],
	}));
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let err = wire::CreateInteraction::from_ir(request, &mut dropped).expect_err("refuses a stream");
	assert!(err.to_string().contains("streaming"), "{err}");
}

#[test]
fn reads_reply_steps() {
	let (reply, dropped) = read_reply(json!({
		"id": "v1_abc",
		"object": "interaction",
		"status": "requires_action",
		"model": "gemini-3-flash",
		"service_tier": "standard",
		"steps": [
			{"type": "thought", "signature": "sig_thought", "summary": [{"type": "text", "text": "Need weather."}]},
			{"type": "google_search_call", "id": "s1", "arguments": {"queries": ["paris"]}},
			{"type": "model_output", "content": [
				{"type": "text", "text": "Checking.", "annotations": [
					{"type": "url_citation", "url": "https://example.com", "title": "Example", "start_index": 0, "end_index": 3},
					{"type": "place_citation", "place_id": "p"},
				]},
				{"type": "image", "data": "AAAA", "mime_type": "image/png"},
			]},
			{"type": "function_call", "id": "call_1", "name": "get_weather",
				"arguments": {"city": "Paris"}, "signature": "sig_call"},
			{"type": "function_call", "id": "call_2", "name": "get_time"},
		],
		"usage": {
			"total_input_tokens": 7, "total_output_tokens": 23, "total_thought_tokens": 49,
			"total_cached_tokens": 2, "total_tokens": 79,
		},
	}));
	assert_eq!(
		borrowed(&dropped),
		vec![
			("steps[1]", DropReason::Unread),
			("steps[2].content[0].annotations[1]", DropReason::Unread),
			("steps[2].content[1]", DropReason::Unread),
		]
	);
	assert_eq!(
		reply.parts,
		vec![
			ir::ReplyPart::Reasoning {
				text: "Need weather.".to_string(),
				signature: carrier(json!({"signature": "sig_thought"})),
			},
			ir::ReplyPart::Text {
				text: "Checking.".to_string(),
				citations: vec![ir::Citation {
					url: "https://example.com".to_string(),
					title: "Example".to_string(),
				}],
			},
			ir::ReplyPart::Reasoning {
				text: String::new(),
				signature: carrier(json!({"call_id": "call_1", "signature": "sig_call"})),
			},
			ir::ReplyPart::ToolCall {
				id: "call_1".to_string(),
				name: "get_weather".to_string(),
				arguments: ToolArguments(json!({"city": "Paris"}).to_string()),
			},
			ir::ReplyPart::ToolCall {
				id: "call_2".to_string(),
				name: "get_time".to_string(),
				arguments: ToolArguments("null".to_string()),
			},
		]
	);
	assert_eq!(reply.id, "v1_abc");
	assert_eq!(reply.model, "gemini-3-flash");
	assert_eq!(reply.stop_reason, ir::StopReason::Completed);
	assert_eq!(reply.service_tier.as_deref(), Some("default"));
	assert_eq!(
		reply.usage,
		Some(ir::Usage {
			input_tokens: 7,
			output_tokens: 72,
			reasoning_tokens: Some(49),
			cache_read_tokens: Some(2),
			..ir::Usage::default()
		})
	);
}

#[rstest]
#[case::completed(json!({"status": "completed"}), ir::StopReason::Completed)]
#[case::incomplete(json!({"status": "incomplete"}), ir::StopReason::Length)]
#[case::continuation(json!({"status": "requires_continuation"}), ir::StopReason::Length)]
#[case::safety(json!({"status": "failed", "errors": [{"code": "safety", "message": "blocked"}]}), ir::StopReason::ContentFilter)]
#[case::safety_uri(json!({"status": "failed", "errors": [{"code": "https://example.com/errors/safety"}]}), ir::StopReason::ContentFilter)]
#[case::unknown(json!({"status": "something_new"}), ir::StopReason::Completed)]
fn reads_status(#[case] reply: Value, #[case] expected: ir::StopReason) {
	let (reply, _) = read_reply(reply);
	assert_eq!(reply.stop_reason, expected);
}

/// A Messages client echoes the reply back; each signature returns to the step it came from.
#[test]
fn replays_signatures_through_messages() {
	let (reply, _) = read_reply(json!({
		"id": "v1_abc",
		"status": "requires_action",
		"steps": [
			{"type": "thought", "signature": "sig_thought", "summary": [{"type": "text", "text": "Need weather."}]},
			{"type": "function_call", "id": "call_1", "name": "get_weather",
				"arguments": {"city": "Paris"}, "signature": "sig_call"},
		],
	}));
	let mut dropped = ir::Drops::new(true);
	let Ok(response) = messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
	let response = serde_json::to_value(response).expect("messages reply serializes");
	let (request, dropped) = messages_to_interactions(json!({
		"model": "gemini-3-flash",
		"max_tokens": 64,
		"messages": [
			{"role": "user", "content": "weather?"},
			{"role": "assistant", "content": response["content"]},
			{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "sunny"}]},
		],
	}));
	assert_eq!(dropped, vec![]);
	assert_eq!(
		request["input"],
		json!([
			{"type": "user_input", "content": [{"type": "text", "text": "weather?"}]},
			{"type": "thought", "signature": "sig_thought", "summary": [{"type": "text", "text": "Need weather."}]},
			{"type": "function_call", "id": "call_1", "name": "get_weather",
				"arguments": {"city": "Paris"}, "signature": "sig_call"},
			{"type": "function_result", "call_id": "call_1", "name": "get_weather",
				"result": [{"type": "text", "text": "sunny"}]},
		])
	);
}

fn carrier(signature: Value) -> String {
	format!("{}{signature}", super::SIGNATURE_PREFIX)
}

fn completions_request(request: Value) -> completions::Request {
	serde_json::from_value(request).expect("failed to parse request")
}

fn completions_to_interactions(request: Value) -> (Value, Vec<(String, DropReason)>) {
	let request = completions_request(request);
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let request = wire::CreateInteraction::from_ir(request, &mut dropped).expect("writes");
	(
		serde_json::to_value(request).expect("interactions request serializes"),
		paths(dropped.list),
	)
}

fn messages_to_interactions(request: Value) -> (Value, Vec<(String, DropReason)>) {
	let request: messages::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let request = wire::CreateInteraction::from_ir(request, &mut dropped).expect("writes");
	(
		serde_json::to_value(request).expect("interactions request serializes"),
		paths(dropped.list),
	)
}

fn read_reply(reply: Value) -> (ir::Reply, Vec<(String, DropReason)>) {
	let reply: wire::Interaction = serde_json::from_value(reply).expect("failed to parse reply");
	let mut dropped = ir::Drops::new(true);
	let Ok(reply) = reply.into_ir(&mut dropped);
	(reply, paths(dropped.list))
}

fn borrowed(dropped: &[(String, DropReason)]) -> Vec<(&str, DropReason)> {
	dropped
		.iter()
		.map(|(path, reason)| (path.as_str(), *reason))
		.collect()
}

fn paths(dropped: Vec<Dropped>) -> Vec<(String, DropReason)> {
	dropped
		.into_iter()
		.map(|dropped| (dropped.path, dropped.reason))
		.collect()
}

/// A stateless follow-up can repeat the call it answered; the client must not see it again.
#[rstest]
#[case::completions(InputFormat::Completions)]
#[case::messages(InputFormat::Messages)]
#[case::responses(InputFormat::Responses)]
fn answered_calls_are_not_requested_again(#[case] input: InputFormat) {
	let rendered = match input {
		InputFormat::Completions => interactions::from_completions(
			&serde_json::from_value(json!({
			"model": "gemini-3-flash",
			"messages": [
				{"role": "user", "content": "weather?"},
				{"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
					"function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
				{"role": "tool", "tool_call_id": "call_1", "content": "sunny"},
			],
			}))
			.expect("valid completions request"),
		),
		InputFormat::Messages => interactions::from_messages(
			&serde_json::from_value(json!({
				"model": "gemini-3-flash",
				"max_tokens": 64,
				"messages": [
					{"role": "user", "content": "weather?"},
					{"role": "assistant", "content": [{"type": "tool_use", "id": "call_1",
						"name": "get_weather", "input": {"city": "Paris"}}]},
					{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1",
						"content": "sunny"}]},
				],
			}))
			.expect("valid messages request"),
		),
		InputFormat::Responses => interactions::from_responses(
			&serde_json::from_value(json!({
				"model": "gemini-3-flash",
				"input": [
					{"role": "user", "content": "weather?"},
					{"type": "function_call", "call_id": "call_1", "name": "get_weather",
						"arguments": "{\"city\":\"Paris\"}"},
					{"type": "function_call_output", "call_id": "call_1", "output": "sunny"},
				],
			}))
			.expect("valid responses request"),
		),
		_ => unreachable!("only chat formats are cases"),
	}
	.expect("renders");
	let reply = Bytes::from(
		json!({
			"id": "v1_abc",
			"status": "completed",
			"steps": [
				{"type": "function_call", "id": "call_1", "name": "get_weather", "arguments": {"city": "Paris"}},
				{"type": "model_output", "content": [{"type": "text", "text": "Sunny in Paris."}]},
			],
		})
		.to_string(),
	);
	let response = match input {
		InputFormat::Completions => interactions::to_completions(&reply, &rendered.answered_calls),
		InputFormat::Messages => interactions::to_messages(&reply, &rendered.answered_calls),
		InputFormat::Responses => interactions::to_responses(&reply, &rendered.answered_calls, None),
		_ => unreachable!("only chat formats are cases"),
	}
	.expect("translates");
	let body = String::from_utf8(response.serialize().expect("serializes").to_vec()).unwrap();
	assert!(body.contains("Sunny in Paris."), "{body}");
	assert!(
		!body.contains("call_1"),
		"answered call reached the client: {body}"
	);
}

/// Chat Completions keeps one reasoning signature, yet every thought must go back as received.
#[test]
fn replays_every_thought_through_completions() {
	let reply = Bytes::from(
		json!({
			"id": "v1_abc",
			"status": "requires_action",
			"steps": [
				{"type": "thought", "signature": "sig_a", "summary": [{"type": "text", "text": "Plan."}]},
				{"type": "thought", "signature": "sig_b"},
				{"type": "function_call", "id": "call_1", "name": "get_weather", "arguments": {"city": "Paris"}},
			],
		})
		.to_string(),
	);
	let response = interactions::to_completions(&reply, &Default::default()).expect("translates");
	let response: Value =
		serde_json::from_slice(&response.serialize().expect("serializes")).expect("valid json");
	let message = &response["choices"][0]["message"];
	assert_eq!(message["reasoning_content"], "Plan.");
	let (request, dropped) = completions_to_interactions(json!({
		"model": "gemini-3-flash",
		"messages": [
			{"role": "user", "content": "weather?"},
			message,
			{"role": "tool", "tool_call_id": "call_1", "content": "sunny"},
		],
	}));
	assert_eq!(dropped, vec![]);
	assert_eq!(
		request["input"],
		json!([
			{"type": "user_input", "content": [{"type": "text", "text": "weather?"}]},
			{"type": "thought", "signature": "sig_a", "summary": [{"type": "text", "text": "Plan."}]},
			{"type": "thought", "signature": "sig_b"},
			{"type": "function_call", "id": "call_1", "name": "get_weather", "arguments": {"city": "Paris"}},
			{"type": "function_result", "call_id": "call_1", "name": "get_weather",
				"result": [{"type": "text", "text": "sunny"}]},
		])
	);
}

#[rstest]
#[case::failed(json!({"status": "failed"}), Some("gemini interaction failed"))]
#[case::failed_with_errors(
	json!({"status": "failed", "errors": [{"code": "https://example.com/errors/internal", "message": "boom"}]}),
	Some("gemini interaction failed: https://example.com/errors/internal: boom")
)]
#[case::cancelled(json!({"status": "cancelled"}), Some("gemini interaction cancelled"))]
#[case::filtered_uri(
	json!({"status": "failed", "errors": [{"code": "https://example.com/errors/safety"}]}),
	None
)]
#[case::completed(json!({"status": "completed"}), None)]
fn failed_interactions_are_errors(#[case] mut reply: Value, #[case] expected: Option<&str>) {
	reply["id"] = json!("v1_abc");
	let reply = Bytes::from(reply.to_string());
	let result = interactions::to_messages(&reply, &Default::default());
	match (result, expected) {
		(Err(AIError::InvalidResponse(reason)), Some(expected)) => {
			assert_eq!(reason.as_str(), expected)
		},
		(Ok(_), None) => {},
		(result, _) => panic!("unexpected result: {:?}", result.err()),
	}
}

#[rstest]
#[case::previous_response(json!({"previous_response_id": "resp_1", "input": "and now?"}), "previous_response_id")]
#[case::conversation(json!({"conversation": "conv_1", "input": "and now?"}), "conversation")]
#[case::item_reference(json!({"input": [{"type": "item_reference", "id": "msg_1"}]}), "item_reference")]
fn refuses_stored_responses_history(#[case] mut request: Value, #[case] field: &str) {
	request["model"] = json!("gemini-3-flash");
	let request = serde_json::from_value(request).expect("valid responses request");
	let Err(AIError::UnsupportedConversion(reason)) = interactions::from_responses(&request) else {
		panic!("a request built on stored history must be refused");
	};
	assert!(reason.contains(field), "{reason}");
}
