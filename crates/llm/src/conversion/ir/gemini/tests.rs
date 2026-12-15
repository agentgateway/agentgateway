//! Focused checks of the Gemini writer and reader, fed through the other readers. Golden tests
//! in `golden_tests.rs` cover whole translations.

use rstest::rstest;
use serde_json::{Value, json};

use super::request::Extras;
use crate::conversion::ir::{self, DropReason, Dropped, ReadIntoIr, ToolArguments, WriteFromIr};
use crate::types::completions::typed as completions;
use crate::types::messages::typed as messages;
use crate::types::vertex_gemini as gemini;

#[test]
fn sends_completions_tool_history() {
	let (request, dropped) = completions_to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [
			{"role": "system", "content": "Be brief."},
			{"role": "user", "content": "Weather in Paris and Rome?"},
			{"role": "assistant", "content": null, "tool_calls": [
				{"id": "call_paris", "type": "function",
					"function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
					"extra_content": {"google": {"thought_signature": "sig_paris"}}},
				{"id": "call_rome", "type": "function",
					"function": {"name": "get_time", "arguments": ""}},
			]},
			{"role": "tool", "tool_call_id": "call_rome", "content": "noon"},
			{"role": "tool", "tool_call_id": "call_paris", "content": [{"type": "text", "text": "sunny"}]},
			{"role": "user", "content": "Thanks."},
		],
	}));
	assert_eq!(dropped, vec![]);
	assert_eq!(
		request,
		json!({
			"systemInstruction": {"parts": [{"text": "Be brief."}]},
			"contents": [
				{"role": "user", "parts": [{"text": "Weather in Paris and Rome?"}]},
				{"role": "model", "parts": [
					{"functionCall": {"name": "get_weather", "args": {"city": "Paris"}}, "thoughtSignature": "sig_paris"},
					{"functionCall": {"name": "get_time", "args": {}}},
				]},
				// Vertex pairs results with calls by position, so they follow the call order.
				{"role": "user", "parts": [
					{"functionResponse": {"name": "get_weather", "response": {"content": "sunny"}}},
					{"functionResponse": {"name": "get_time", "response": {"content": "noon"}}},
				]},
				{"role": "user", "parts": [{"text": "Thanks."}]},
			],
		})
	);
}

#[test]
fn records_messages_request_drops() {
	let (request, dropped) = messages_to_gemini(json!({
		"model": "gemini-2.5-flash",
		"max_tokens": 64,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
		"thinking": {"type": "enabled", "budget_tokens": 3000, "display": "summarized"},
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "hi", "citations": [{"type": "char_location", "cited_text": "hi", "document_index": 0, "start_char_index": 0, "end_char_index": 2}]},
				{"type": "image", "source": {"type": "base64", "media_type": "image/jpg", "data": "AAAA"}},
			]},
			{"role": "assistant", "content": [
				{"type": "thinking", "thinking": "hmm", "signature": "anthropic"},
				{"type": "redacted_thinking", "data": "opaque"},
				{"type": "text", "text": "ok"},
			]},
		],
		"tools": [{"name": "t", "input_schema": {"type": "object"}, "strict": true}],
		"tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
		"metadata": {"user_id": "user_1"},
	}));
	assert_eq!(
		borrowed(&dropped),
		vec![
			("system[0].cache_control", DropReason::Unsupported),
			("messages[0].content[0].citations", DropReason::Unsupported),
			("messages[1].content[0]", DropReason::Unsupported),
			("messages[1].content[1]", DropReason::Unsupported),
			("tools[0].strict", DropReason::Unsupported),
			("thinking.display", DropReason::Unsupported),
			("parallel_tool_calls", DropReason::Unsupported),
			("user", DropReason::Unsupported),
		]
	);
	assert_eq!(
		request["contents"][0]["parts"][1]["inlineData"]["mimeType"],
		"image/jpeg"
	);
	assert_eq!(
		request["contents"][1],
		json!({"role": "model", "parts": [{"text": "ok"}]})
	);
	assert_eq!(
		request["generationConfig"]["thinkingConfig"],
		json!({"thinkingBudget": 3000, "includeThoughts": true})
	);
}

/// Gemini 3 and later take a level, Gemini 2.5 a budget; no config leaves thinking on.
#[rstest]
#[case::level("gemini-3-pro", json!({"reasoning_effort": "medium"}), json!({"thinkingLevel": "medium", "includeThoughts": true}), &[])]
#[case::level_none("gemini-3-pro", json!({"reasoning_effort": "none"}), Value::Null, &["reasoning_effort"])]
#[case::level_from_low("gemini-4-argon", json!({"reasoning_effort": "minimal"}), json!({"thinkingLevel": "low", "includeThoughts": true}), &[])]
#[case::on_off("gemma-4-27b-it", json!({"reasoning_effort": "none"}), json!({"thinkingLevel": "minimal", "includeThoughts": true}), &[])]
#[case::on_off_medium("gemma-4-27b-it", json!({"reasoning_effort": "medium"}), json!({"thinkingLevel": "high", "includeThoughts": true}), &[])]
#[case::budget("gemini-2.5-pro", json!({"reasoning_effort": "max"}), json!({"thinkingBudget": 16384, "includeThoughts": true}), &[])]
#[case::budget_none("gemini-2.5-pro", json!({"reasoning_effort": "none"}), Value::Null, &["reasoning_effort"])]
#[case::override_config(
	"gemini-2.5-pro",
	json!({"reasoning_effort": "high", "thinking_config": {"thinkingBudget": 0}}),
	json!({"thinkingBudget": 0}),
	&["reasoning_effort"],
)]
fn sends_thinking_config(
	#[case] model: &str,
	#[case] fields: Value,
	#[case] expected: Value,
	#[case] dropped: &[&str],
) {
	let mut request = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
	request
		.as_object_mut()
		.unwrap()
		.extend(fields.as_object().unwrap().clone());
	let thinking_config = request.get("thinking_config").cloned();
	let extras = Extras {
		thinking_config: thinking_config.map(|config| serde_json::from_value(config).unwrap()),
		..Extras::default()
	};
	let (request, recorded) = completions_to_gemini_with(request, extras);
	assert_eq!(request["generationConfig"]["thinkingConfig"], expected);
	let paths: Vec<_> = recorded.iter().map(|(path, _)| path.as_str()).collect();
	assert_eq!(paths, dropped);
}

#[rstest]
#[case::budget_on_levels("gemini-3-pro", json!({"type": "enabled", "budget_tokens": 3000}), json!({"thinkingLevel": "medium", "includeThoughts": true}))]
#[case::adaptive_budget("gemini-2.5-flash", json!({"type": "adaptive"}), json!({"thinkingBudget": -1, "includeThoughts": true}))]
#[case::adaptive_levels("gemini-3-pro", json!({"type": "adaptive"}), json!({"includeThoughts": true}))]
fn sends_messages_thinking(#[case] model: &str, #[case] thinking: Value, #[case] expected: Value) {
	let (request, _) = messages_to_gemini(json!({
		"model": model,
		"max_tokens": 64,
		"thinking": thinking,
		"messages": [{"role": "user", "content": "hi"}],
	}));
	assert_eq!(request["generationConfig"]["thinkingConfig"], expected);
}

/// Gemini needs a text part beside media alone and refuses a request without contents.
#[rstest]
#[case::image_only(
	json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}]),
	json!([{"role": "user", "parts": [{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}, {"text": " "}]}]),
)]
#[case::empty(json!([]), json!([{"role": "user", "parts": [{"text": " "}]}]))]
#[case::mid_system(
	json!([
		{"role": "user", "content": "a"},
		{"role": "system", "content": "late"},
		{"role": "user", "content": "b"},
	]),
	// A later system turn stays in place, so the prefix before it is stable across calls.
	json!([{"role": "user", "parts": [{"text": "a"}, {"text": "late"}, {"text": "b"}]}]),
)]
fn fills_contents(#[case] messages: Value, #[case] expected: Value) {
	let (request, _) =
		completions_to_gemini(json!({"model": "gemini-2.5-flash", "messages": messages}));
	assert_eq!(request["contents"], expected);
}

/// Claude Code sends a `role: system` message after the first user turn and another one on every
/// later turn. Vertex's implicit cache matches on the request prefix, so each turn's request must
/// start with the previous turn's request: systemInstruction unchanged, earlier contents untouched.
#[test]
fn keeps_later_system_messages_in_place() {
	let turn = |n: usize| {
		let mut messages = vec![
			json!({"role": "user", "content": "read the files"}),
			json!({"role": "system", "content": "# Environment"}),
		];
		for i in 0..n {
			messages.push(json!({"role": "assistant", "content": [
				{"type": "tool_use", "id": format!("call_{i}"), "name": "Read", "input": {"i": i}}
			]}));
			messages.push(json!({"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": format!("call_{i}"), "content": format!("file {i}")}
			]}));
			messages
				.push(json!({"role": "system", "content": format!("<total_tokens>{i}</total_tokens>")}));
		}
		messages_to_gemini(json!({
			"model": "gemini-3.8-flash",
			"max_tokens": 1024,
			"system": "You are Claude Code.",
			"tools": [{"name": "Read", "input_schema": {"type": "object"}}],
			"messages": messages,
		}))
		.0
	};
	let (prev, next) = (turn(2), turn(3));
	assert_eq!(prev["systemInstruction"], next["systemInstruction"]);
	assert_eq!(
		next["systemInstruction"]["parts"][0]["text"],
		"You are Claude Code."
	);
	let (prev, next) = (
		prev["contents"].as_array().unwrap(),
		next["contents"].as_array().unwrap(),
	);
	assert!(next.len() > prev.len());
	assert_eq!(prev[..], next[..prev.len()]);
	// The later system text stays where it was sent.
	assert_eq!(prev[0]["parts"][1]["text"], "# Environment");
	assert_eq!(
		prev.last().unwrap()["parts"][0]["text"],
		"<total_tokens>1</total_tokens>"
	);
}

/// System messages ahead of the first turn are still instructions, not conversation.
#[test]
fn sends_leading_system_messages_as_instructions() {
	let (request, _) = messages_to_gemini(json!({
		"model": "gemini-3.8-flash",
		"max_tokens": 1024,
		"system": "a",
		"messages": [
			{"role": "system", "content": "b"},
			{"role": "user", "content": "hi"},
		],
	}));
	assert_eq!(request["systemInstruction"]["parts"][0]["text"], "a\nb");
	assert_eq!(request["contents"].as_array().unwrap().len(), 1);
}

#[rstest]
#[case::http_image(json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}), "rejects http(s) image_url")]
#[case::gs_image_without_extension(json!({"type": "image_url", "image_url": {"url": "gs://bucket/object"}}), "no recognised extension")]
#[case::file_id(json!({"type": "file", "file": {"file_id": "file-abc"}}), "cannot resolve OpenAI file_id")]
#[case::raw_base64_without_name(json!({"type": "file", "file": {"file_data": "AAAA"}}), "raw base64 file_data has no MIME source")]
fn refuses_media_vertex_cannot_read(#[case] part: Value, #[case] reason: &str) {
	let request = completions_request(json!({
		"model": "gemini-2.5-flash",
		"messages": [{"role": "user", "content": [part]}],
	}));
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let err = gemini::GenerateContentRequest::from_ir(request, (Extras::default(), &mut dropped))
		.unwrap_err();
	assert!(err.to_string().contains(reason), "{err}");
}

/// Gemini cannot call a custom tool, so a choice that forces one is refused.
#[test]
fn refuses_custom_tool_choice() {
	let request = completions_request(json!({
		"model": "gemini-2.5-flash",
		"messages": [{"role": "user", "content": "hi"}],
		"tools": [
			{"type": "function", "function": {"name": "run"}},
			{"type": "custom", "custom": {"name": "run", "format": {"type": "text"}}},
		],
		"tool_choice": {"type": "custom", "custom": {"name": "run"}},
	}));
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let err = gemini::GenerateContentRequest::from_ir(request, (Extras::default(), &mut dropped))
		.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("tool_choice requires a tool that gemini cannot send"),
		"{err}"
	);
}

#[test]
fn cached_content_drops_what_the_cache_holds() {
	let request = json!({
		"model": "gemini-2.5-flash",
		"messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "x"}],
		"tools": [{"type": "function", "function": {"name": "f"}}],
		"tool_choice": "auto",
	});
	let extras = Extras {
		cached_content: Some("projects/p/locations/l/cachedContents/abc".to_string()),
		..Extras::default()
	};
	let (request, dropped) = completions_to_gemini_with(request, extras);
	assert_eq!(
		request["cachedContent"],
		"projects/p/locations/l/cachedContents/abc"
	);
	for field in ["systemInstruction", "tools", "toolConfig"] {
		assert!(request.get(field).is_none(), "{field} is sent");
	}
	let paths: Vec<_> = dropped.iter().map(|(path, _)| path.as_str()).collect();
	assert_eq!(paths, ["system", "tools", "tool_choice"]);
}

#[test]
fn sends_messages_tool_history() {
	let (request, _) = messages_to_gemini(json!({
		"model": "gemini-2.5-flash",
		"max_tokens": 64,
		"system": "Be brief.",
		"messages": [
			{"role": "user", "content": "weather?"},
			{"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {"city": "Paris"}}]},
			{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "sunny"}]},
		],
	}));
	assert_eq!(
		request["contents"],
		json!([
			{"role": "user", "parts": [{"text": "weather?"}]},
			{"role": "model", "parts": [{"functionCall": {"name": "get_weather", "args": {"city": "Paris"}}}]},
			{"role": "user", "parts": [{"functionResponse": {"name": "get_weather", "response": {"content": "sunny"}}}]},
		])
	);
}

#[test]
fn reads_reply_parts() {
	let (reply, dropped) = read_reply(json!({
		"responseId": "resp_1",
		"modelVersion": "gemini-3-pro",
		"candidates": [
			{
				"content": {"role": "model", "parts": [
					{"text": "Let me ", "thought": true},
					{"text": "think.", "thought": true},
					{"text": "Checking", "thoughtSignature": "sig_text"},
					{"text": " now."},
					{"functionCall": {"name": "get_weather", "args": {"city": "Paris"}}, "thoughtSignature": "sig_call"},
					{"functionCall": {"id": "native", "name": "get_time", "args": {}}},
					{"executableCode": {"language": "PYTHON", "code": "1"}},
				]},
				"finishReason": "STOP",
			},
			{"content": {"role": "model", "parts": [{"text": "other"}]}, "finishReason": "STOP"},
		],
		"usageMetadata": {
			"promptTokenCount": 10, "candidatesTokenCount": 5, "thoughtsTokenCount": 3,
			"cachedContentTokenCount": 4, "totalTokenCount": 18, "trafficType": "ON_DEMAND",
		},
	}));
	assert_eq!(
		borrowed(&dropped),
		vec![
			("candidates[1]", DropReason::Unread),
			(
				"candidates[0].content.parts[2].thoughtSignature",
				DropReason::Unread
			),
			("candidates[0].content.parts[6]", DropReason::Unread),
		]
	);
	assert_eq!(
		reply.parts,
		vec![
			ir::ReplyPart::Reasoning {
				text: "Let me think.".to_string(),
				signature: String::new(),
			},
			ir::ReplyPart::Text {
				text: "Checking now.".to_string(),
				citations: Vec::new(),
			},
			ir::ReplyPart::Reasoning {
				text: String::new(),
				signature: crate::conversion::GeminiThoughtSignature::encode("call_resp_1_0", "sig_call"),
			},
			ir::ReplyPart::ToolCall {
				id: "call_resp_1_0".to_string(),
				name: "get_weather".to_string(),
				arguments: ToolArguments(json!({"city": "Paris"}).to_string()),
			},
			ir::ReplyPart::ToolCall {
				id: "native".to_string(),
				name: "get_time".to_string(),
				arguments: ToolArguments(json!({}).to_string()),
			},
		]
	);
	assert_eq!(reply.stop_reason, ir::StopReason::Completed);
	assert_eq!(reply.service_tier.as_deref(), Some("default"));
	assert_eq!(
		reply.usage,
		Some(ir::Usage {
			input_tokens: 10,
			output_tokens: 8,
			cache_read_tokens: Some(4),
			reasoning_tokens: Some(3),
			..ir::Usage::default()
		})
	);
}

#[rstest]
#[case::stop(json!([{"finishReason": "STOP"}]), ir::StopReason::Completed)]
#[case::max_tokens(json!([{"finishReason": "MAX_TOKENS"}]), ir::StopReason::Length)]
#[case::safety(json!([{"finishReason": "SAFETY"}]), ir::StopReason::ContentFilter)]
#[case::too_many_calls(json!([{"finishReason": "TOO_MANY_TOOL_CALLS"}]), ir::StopReason::ContentFilter)]
#[case::malformed_call(json!([{"finishReason": "MALFORMED_FUNCTION_CALL"}]), ir::StopReason::Completed)]
#[case::unknown(json!([{"finishReason": "SOMETHING_NEW"}]), ir::StopReason::Completed)]
#[case::no_candidate(json!([]), ir::StopReason::Completed)]
fn reads_finish_reason(#[case] candidates: Value, #[case] expected: ir::StopReason) {
	let (reply, _) = read_reply(json!({"candidates": candidates}));
	assert_eq!(reply.stop_reason, expected);
}

#[test]
fn reads_blocked_prompt_as_content_filter() {
	let (reply, _) = read_reply(json!({
		"promptFeedback": {"blockReason": "SAFETY"},
		"usageMetadata": {"promptTokenCount": 12, "totalTokenCount": 12},
	}));
	assert_eq!(reply.stop_reason, ir::StopReason::ContentFilter);
	assert_eq!(reply.parts, vec![]);
}

fn completions_request(request: Value) -> completions::Request {
	serde_json::from_value(request).expect("failed to parse request")
}

fn completions_to_gemini(request: Value) -> (Value, Vec<(String, DropReason)>) {
	completions_to_gemini_with(request, Extras::default())
}

fn completions_to_gemini_with(
	request: Value,
	extras: Extras,
) -> (Value, Vec<(String, DropReason)>) {
	let request = completions_request(request);
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let request =
		gemini::GenerateContentRequest::from_ir(request, (extras, &mut dropped)).expect("writes");
	(
		serde_json::to_value(request).expect("gemini request serializes"),
		paths(dropped.list),
	)
}

fn messages_to_gemini(request: Value) -> (Value, Vec<(String, DropReason)>) {
	let request: messages::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let request = gemini::GenerateContentRequest::from_ir(request, (Extras::default(), &mut dropped))
		.expect("writes");
	(
		serde_json::to_value(request).expect("gemini request serializes"),
		paths(dropped.list),
	)
}

fn read_reply(reply: Value) -> (ir::Reply, Vec<(String, DropReason)>) {
	let reply: gemini::GenerateContentResponse =
		serde_json::from_value(reply).expect("failed to parse reply");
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
