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

fn converse_with_messages(messages: serde_json::Value) -> bedrock::ConverseRequest {
	bedrock::ConverseRequest {
		model_id: "anthropic.claude-3-haiku-20240307-v1:0".to_string(),
		messages: serde_json::from_value(messages).expect("messages parse"),
		system: None,
		inference_config: None,
		output_config: None,
		tool_config: None,
		guardrail_config: None,
		additional_model_request_fields: None,
		prompt_variables: None,
		additional_model_response_field_paths: None,
		request_metadata: None,
		performance_config: None,
		service_tier: None,
	}
}

#[test]
fn tool_history_without_tools_is_flattened_to_text() {
	let mut req = converse_with_messages(json!([
		{"role": "user", "content": [{"text": "weather in Seattle?"}]},
		{"role": "assistant", "content": [
			{"toolUse": {"toolUseId": "call_1", "name": "get_weather", "input": {"location": "Seattle"}}}
		]},
		{"role": "user", "content": [
			{"toolResult": {"toolUseId": "call_1", "content": [{"text": "rain"}]}}
		]},
		{"role": "user", "content": [{"text": "summarize"}]}
	]));
	super::render::flatten_tool_history_without_tools(&mut req);
	assert!(
		req.tool_config.is_none(),
		"no tool may be offered when the request has none"
	);
	assert_eq!(
		serde_json::to_value(&req.messages[1].content).unwrap(),
		json!([{"text": "tool call get_weather (id call_1): {\"location\":\"Seattle\"}"}])
	);
	assert_eq!(
		serde_json::to_value(&req.messages[2].content).unwrap(),
		json!([{"text": "tool result (id call_1): rain"}])
	);
	assert_eq!(
		serde_json::to_value(&req.messages[0].content).unwrap(),
		json!([{"text": "weather in Seattle?"}])
	);
}

#[test]
fn tool_history_with_tools_is_left_structured() {
	let mut req = converse_with_messages(json!([
		{"role": "assistant", "content": [
			{"toolUse": {"toolUseId": "call_1", "name": "get_weather", "input": {}}}
		]},
		{"role": "user", "content": [
			{"toolResult": {"toolUseId": "call_1", "content": [{"text": "rain"}]}}
		]}
	]));
	req.tool_config = Some(bedrock::ToolConfiguration {
		tools: vec![bedrock::Tool::ToolSpec(bedrock::ToolSpecification {
			name: "get_weather".to_string(),
			description: None,
			input_schema: Some(bedrock::ToolInputSchema::Json(json!({"type": "object"}))),
		})],
		tool_choice: None,
	});
	super::render::flatten_tool_history_without_tools(&mut req);
	assert!(req.tool_config.is_some());
	assert!(matches!(
		req.messages[0].content[0],
		bedrock::ContentBlock::ToolUse(_)
	));
	assert!(matches!(
		req.messages[1].content[0],
		bedrock::ContentBlock::ToolResult(_)
	));
}

#[test]
fn tool_result_images_are_kept_as_content_blocks() {
	let mut req = converse_with_messages(json!([
		{"role": "assistant", "content": [
			{"toolUse": {"toolUseId": "call_1", "name": "screenshot", "input": {}}}
		]},
		{"role": "user", "content": [
			{"toolResult": {"toolUseId": "call_1", "content": [
				{"text": "see attached"},
				{"image": {"format": "png", "source": {"bytes": "aGk="}}}
			]}}
		]}
	]));
	super::render::flatten_tool_history_without_tools(&mut req);
	assert_eq!(
		serde_json::to_value(&req.messages[1].content).unwrap(),
		json!([
			{"text": "tool result (id call_1): see attached"},
			{"image": {"format": "png", "source": {"bytes": "aGk="}}}
		])
	);
}

#[test]
fn error_tool_results_are_marked_in_text() {
	let mut req = converse_with_messages(json!([
		{"role": "assistant", "content": [
			{"toolUse": {"toolUseId": "call_1", "name": "get_weather", "input": {}}}
		]},
		{"role": "user", "content": [
			{"toolResult": {"toolUseId": "call_1", "content": [{"text": "boom"}], "status": "error"}}
		]}
	]));
	super::render::flatten_tool_history_without_tools(&mut req);
	assert_eq!(
		serde_json::to_value(&req.messages[1].content).unwrap(),
		json!([{"text": "tool result (id call_1) (error): boom"}])
	);
}

#[test]
fn json_tool_results_are_serialized_to_text() {
	let mut req = converse_with_messages(json!([
		{"role": "assistant", "content": [
			{"toolUse": {"toolUseId": "call_1", "name": "get_weather", "input": {}}}
		]},
		{"role": "user", "content": [
			{"toolResult": {"toolUseId": "call_1", "content": [{"json": {"temp": 7}}]}}
		]}
	]));
	super::render::flatten_tool_history_without_tools(&mut req);
	assert_eq!(
		serde_json::to_value(&req.messages[1].content).unwrap(),
		json!([{"text": "tool result (id call_1): {\"temp\":7}"}])
	);
}
