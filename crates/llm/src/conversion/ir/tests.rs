//! Prefer golden tests in `golden_tests.rs` for general coverage of request and reply translations.
//! Keep focused cross-format and shared IR tests here, and test individual readers and writers in their format modules.

use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use crate::conversion::ir::{self, DropReason, Dropped, ReadIntoIr, WriteFromIr};
use crate::conversion::responses::from_messages;
use crate::types::messages::typed::MessagesResponse;
use crate::types::responses::typed as responses;
use crate::{AIError, types};

#[test]
fn records_nothing_when_off() {
	let request = request_with(json!({"top_k": 40, "stop_sequences": ["</end>"]}));
	let mut dropped = ir::Drops::new(false);
	let request = request.into_ir(&mut dropped).expect("reads");
	types::responses::Request::from_ir(request, &mut dropped).expect("writes");
	assert_eq!(dropped.list, []);
}

#[test]
fn skips_path_when_off() {
	let mut dropped = ir::Drops::new(false);
	dropped.record(DropReason::Unsupported, || {
		panic!("path built while not recording")
	});
	assert_eq!(dropped.list, []);
}

#[test]
fn records_messages_to_responses_request_drops() {
	let request = drop_request();
	let (_, dropped) = messages_to_responses(&request).expect("translates");
	let dropped = dropped
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	let unread = |path| (path, DropReason::Unread);
	let unsupported = |path| (path, DropReason::Unsupported);
	assert_eq!(
		dropped,
		vec![
			unread("messages[0].content[1]"),
			unread("messages[0].content[3].content[1]"),
			unsupported("stop_sequences"),
			unsupported("top_k"),
			unsupported("cache_control"),
			unsupported("system[0].cache_control.ttl"),
			unsupported("thinking.display"),
			unsupported("thinking.budget_tokens"),
			unsupported("messages[0].content[0].citations"),
			unsupported("messages[0].content[2].context"),
			unsupported("messages[0].content[2].title"),
		]
	);
}

#[test]
fn records_messages_to_completions_request_drops() {
	let (_, dropped) = messages_to_completions(&drop_request()).expect("translates");
	let dropped = dropped
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	let unread = |path| (path, DropReason::Unread);
	let unsupported = |path| (path, DropReason::Unsupported);
	assert_eq!(
		dropped,
		vec![
			unread("messages[0].content[1]"),
			unread("messages[0].content[3].content[1]"),
			unsupported("system[0].cache_control.ttl"),
			unsupported("messages[0].content[0].citations"),
			unsupported("messages[0].content[2]"),
			unsupported("thinking.budget_tokens"),
			unsupported("thinking.display"),
			unsupported("top_k"),
			unsupported("cache_control"),
		]
	);
}

#[test]
fn records_unmatched_gemini_signature() {
	let signature =
		crate::conversion::ir::ToolCallSignatureCarrier::encode("missing_call", "signature");
	let request = serde_json::from_value(json!({
		"model": "gemini-3.8-flash",
		"max_tokens": 64,
		"messages": [{
			"role": "assistant",
			"content": [{"type": "thinking", "thinking": "", "signature": signature}],
		}],
	}))
	.expect("failed to parse request");

	let (_, dropped) = messages_to_completions(&request).expect("translates");
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("messages[0].content[0]", DropReason::Unsupported)]
	);
}

#[test]
fn records_malformed_gemini_signature() {
	let request = serde_json::from_value(json!({
		"model": "gemini-3.8-flash",
		"max_tokens": 64,
		"messages": [{
			"role": "assistant",
			"content": [{
				"type": "thinking",
				"thinking": "",
				"signature": "agentgateway.gemini.thought-signature.v1:{",
			}],
		}],
	}))
	.expect("failed to parse request");

	let (_, dropped) = messages_to_completions(&request).expect("translates");
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("messages[0].content[0]", DropReason::Unread)]
	);
}

#[test]
fn drops_gemini_signature_for_messages() {
	let (request, dropped) = completions_to_messages(json!({
		"model": "claude-sonnet-4-5",
		"messages": [
			{"role": "user", "content": "weather?"},
			{"role": "assistant", "content": null, "tool_calls": [{
				"type": "function",
				"id": "call_1",
				"function": {"name": "lookup", "arguments": "{}"},
				"extra_content": {"google": {"thought_signature": "sig_1"}},
			}]},
			{"role": "tool", "tool_call_id": "call_1", "content": "sunny"},
		],
	}))
	.expect("translates");
	let wire = serde_json::to_value(request).expect("messages request serializes");
	assert_eq!(
		wire["messages"][1]["content"],
		json!([{"type": "tool_use", "id": "call_1", "name": "lookup", "input": {}}])
	);
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("messages[1]", DropReason::Unsupported)]
	);
}

#[test]
fn messages_remaps_invalid_tool_ids_and_pairs_out_of_order_results() {
	let ids = [
		"call_1__thought__AbC1/x+Yz==",
		"call_1__thought__AbC1+x/Yz==",
		"工具",
		"",
		"tool_call_0",
		"call-A_1",
	];
	let calls = ids.map(|id| {
		json!({
			"type": "function", "id": id, "function": {"name": "lookup", "arguments": "{}"}
		})
	});
	let mut messages = vec![
		json!({"role": "user", "content": "weather?"}),
		json!({"role": "assistant", "tool_calls": calls}),
	];
	for id in ids.iter().rev() {
		messages.push(json!({"role": "tool", "tool_call_id": id, "content": "sunny"}));
	}
	let (request, _) = completions_to_messages(json!({
		"model": "claude-sonnet-4-5", "messages": messages,
	}))
	.expect("translates");
	let wire = serde_json::to_value(request).expect("messages request serializes");
	let calls = &wire["messages"][1]["content"];
	let results = &wire["messages"][2]["content"];
	let valid = regex::Regex::new("^[a-zA-Z0-9_-]+$").unwrap();
	let mut seen = std::collections::HashSet::new();
	for (i, original) in ids.iter().enumerate() {
		let id = calls[i]["id"].as_str().expect("tool use id");
		assert!(valid.is_match(id), "invalid tool use id {id}");
		assert!(seen.insert(id), "duplicate tool use id {id}");
		assert_eq!(results[ids.len() - 1 - i]["tool_use_id"], id);
		if valid.is_match(original) {
			assert_eq!(id, *original);
		}
	}
}

/// Chat Completions takes one assistant message per turn, so consecutive assistant entries join.
#[test]
fn joins_consecutive_assistant_messages_for_completions() {
	let request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 64,
		"messages": [
			{"role": "user", "content": "weather?"},
			{"role": "assistant", "content": [{"type": "text", "text": "Checking."}]},
			{"role": "assistant", "content": [
				{"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {}},
			]},
		],
	}))
	.expect("failed to parse request");
	let (request, _) = messages_to_completions(&request).expect("translates");
	let wire = serde_json::to_value(request).expect("completions request serializes");
	assert_eq!(
		wire["messages"][1],
		json!({
			"role": "assistant",
			"content": [{"type": "text", "text": "Checking."}],
			"tool_calls": [{
				"type": "function",
				"id": "call_1",
				"function": {"name": "get_weather", "arguments": "{}"},
			}],
		})
	);
	assert_eq!(wire["messages"].as_array().map(Vec::len), Some(2));
}

/// Fields and items with no IR meaning are recorded, not silently ignored.
#[test]
fn records_responses_request_reads() {
	let request: types::responses::typed::CreateResponse = serde_json::from_value(json!({
		"model": "gpt-5",
		"store": false,
		"metadata": {"team": "a"},
		"reasoning": {"effort": "low", "summary": "auto"},
		"tools": [{"type": "web_search"}],
		"input": [
			{"type": "function_call_output", "output": "orphan"},
			{
				"type": "message",
				"id": "msg_2",
				"role": "assistant",
				"status": "completed",
				"content": [{"type": "output_text", "text": "hi", "annotations": [{"type": "file_citation", "file_id": "f", "filename": "f", "index": 0}]}],
			},
			{
				"type": "reasoning",
				"summary": [{"type": "summary_text", "text": "thought"}],
				"encrypted_content": "opaque",
			},
		],
	}))
	.expect("valid responses request");
	let mut dropped = ir::Drops::new(true);
	request.into_ir(&mut dropped).expect("reads");
	let dropped = dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	let unread = |path| (path, DropReason::Unread);
	assert_eq!(
		dropped,
		vec![
			unread("store"),
			unread("input[1].content[0].annotations"),
			unread("input[2]"),
			unread("reasoning.summary"),
		]
	);
}

#[rstest::rstest]
#[case::previous_response(
	json!({"previous_response_id": "resp_1"}),
	"responses previous_response_id refers to a response stored by OpenAI; send the full history in input"
)]
#[case::conversation(
	json!({"conversation": "conv_1"}),
	"responses conversation refers to a conversation stored by OpenAI; send the full history in input"
)]
#[case::prompt(
	json!({"prompt": {"id": "pmpt_1"}}),
	"responses prompt refers to a template stored by OpenAI; render it into instructions and input"
)]
#[case::item_reference(
	json!({"input": [{"type": "item_reference", "id": "msg_previous"}]}),
	"responses item_reference refers to an item stored by OpenAI; send the item itself, with its type, in input"
)]
#[case::untyped_message_with_id(
	json!({"input": [{"id": "msg_1", "role": "user", "content": "hi"}]}),
	"responses item_reference refers to an item stored by OpenAI; send the item itself, with its type, in input"
)]
fn responses_request_refuses_stored_state(#[case] fields: Value, #[case] refused: &str) {
	let mut request = json!({"model": "gpt-5", "input": "Continue."});
	request
		.as_object_mut()
		.expect("object")
		.extend(fields.as_object().expect("object").clone());
	let request: types::responses::typed::CreateResponse =
		serde_json::from_value(request).expect("valid responses request");
	let error = request
		.into_ir(&mut ir::Drops::new(true))
		.expect_err("stored state is refused");
	assert_eq!(
		error.to_string(),
		format!("unsupported conversion: {refused}")
	);
}

#[test]
fn records_responses_to_completions_request_drops() {
	let request: responses::CreateResponse = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"store": true,
		"text": {"format": {"type": "text"}, "verbosity": "low"},
		"tool_choice": {"type": "allowed_tools", "mode": "auto", "tools": []},
		"parallel_tool_calls": false,
		"input": [
			{
				"type": "message",
				"id": "msg_1",
				"role": "assistant",
				"status": "completed",
				"content": [
					{"type": "output_text", "text": "Checking.", "annotations": []},
					{"type": "refusal", "refusal": "No."},
				],
			},
			{"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "", "output": "orphaned"},
			{"type": "function_call_output", "call_id": "call_1", "output": [
				{"type": "input_text", "text": "ok"},
				{"type": "input_image", "image_url": "https://example.com/a.png"},
			]},
		],
	}))
	.expect("failed to parse request");
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	types::completions::typed::Request::from_ir(
		request,
		(ir::completions::RequestOptions::default(), &mut dropped),
	)
	.expect("writes");
	assert_eq!(
		dropped
			.list
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![
			("store", DropReason::Unread),
			("text.verbosity", DropReason::Unread),
			("tool_choice", DropReason::Unread),
			("input[3].content[1]", DropReason::Unsupported),
			("parallel_tool_calls", DropReason::Unsupported),
		]
	);
}

#[test]
fn records_messages_to_bedrock_request_drops() {
	let mut dropped = ir::Drops::new(true);
	let request = (&drop_request()).into_ir(&mut dropped).expect("reads");
	let provider = crate::bedrock::Provider {
		model_override: None,
		region: agent_core::strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let mut tool_names = crate::conversion::bedrock::BedrockToolNameMap::default();
	types::bedrock::ConverseRequest::from_ir(
		request,
		ir::bedrock::RequestContext {
			provider: &provider,
			headers: None,
			catalog: None,
			tool_names: &mut tool_names,
			dropped: &mut dropped,
		},
	)
	.expect("translates");
	let dropped = dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	let unread = |path| (path, DropReason::Unread);
	let unsupported = |path| (path, DropReason::Unsupported);
	assert_eq!(
		dropped,
		vec![
			unread("messages[0].content[1]"),
			unread("messages[0].content[3].content[1]"),
			unsupported("messages[0].content[0].citations"),
			unsupported("messages[0].content[2].context"),
			unsupported("messages[0].content[2]"),
			unsupported("top_k"),
		]
	);
}

#[rstest]
#[case::missing_type(json!({"data": "aGVsbG8="}), "messages image source missing type")]
#[case::base64_missing_media_type(
	json!({"type": "base64", "data": "aGVsbG8="}),
	"messages base64 image source missing media_type"
)]
#[case::base64_missing_data(
	json!({"type": "base64", "media_type": "image/png"}),
	"messages base64 image source missing data"
)]
#[case::url_missing_url(json!({"type": "url"}), "messages url image source missing url")]
#[case::file_missing_id(json!({"type": "file"}), "messages file image source missing file_id")]
#[case::text(
	json!({"type": "text", "data": "hello"}),
	"messages image source cannot be represented by responses"
)]
#[case::unknown(
	json!({"type": "unknown_source"}),
	"messages image source cannot be represented by responses"
)]
fn refuses_image(#[case] source: Value, #[case] error: &str) {
	let image = json!({"type": "image", "source": source});
	assert_eq!(refusal(user_content(&image)), error);
}

#[rstest]
#[case::base64_missing_media_type(
	json!({"type": "base64", "data": "aGVsbG8="}),
	"messages base64 document source missing media_type"
)]
#[case::text_missing_data(json!({"type": "text"}), "messages text document source missing data")]
#[case::content(
	json!({"type": "content", "content": []}),
	"messages document source cannot be represented by responses"
)]
fn refuses_document(
	#[case] source: Value,
	#[case] error: &str,
	#[values(false, true)] in_tool_result: bool,
) {
	let mut part = json!({"type": "document", "source": source});
	if in_tool_result {
		part = json!({"type": "tool_result", "tool_use_id": "call_1", "content": [part]});
	}
	assert_eq!(refusal(user_content(&part)), error);
}

/// Chat Completions cannot send a search result, so its cache mark moves to the text before it.
#[test]
fn keeps_completions_cache_mark_of_dropped_search_result() {
	let fixture =
		fs::read_to_string("src/tests/requests/messages/cache_control_dropped_server_tools.json")
			.expect("failed to read fixture");
	let mut request: Value = serde_json::from_str(&fixture).expect("fixture is JSON");
	request["model"] = json!("gpt-5.6-luna");
	let request = serde_json::from_value(request).expect("failed to parse request");
	let (request, _) = messages_to_completions(&request).expect("translates");
	let wire = serde_json::to_value(request).expect("completions request serializes");
	let tool = wire["messages"]
		.as_array()
		.expect("messages is an array")
		.iter()
		.find(|message| message["role"] == "tool")
		.expect("the tool result is sent");
	assert_eq!(
		tool["content"],
		json!([{
			"type": "text",
			"text": "tool result text",
			"prompt_cache_breakpoint": {"mode": "explicit"},
		}])
	);
}

#[test]
fn keeps_completions_choice_of_undeclared_tool() {
	let fixture = fs::read_to_string("src/tests/requests/messages/server_tools.json")
		.expect("failed to read fixture");
	let mut request: Value = serde_json::from_str(&fixture).expect("fixture is JSON");
	request["tool_choice"] = json!({"type": "tool", "name": "missing"});
	let request = serde_json::from_value(request).expect("failed to parse request");
	let (request, _) = messages_to_completions(&request).expect("translates");
	assert_eq!(
		serde_json::to_value(request.tool_choice).expect("tool choice serializes"),
		json!({"type": "function", "function": {"name": "missing"}})
	);
}

/// Responses has no media in assistant turns, so their sources go unchecked.
#[test]
fn skips_assistant_media() {
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": "describe it"},
			{"role": "assistant", "content": [
				{"type": "text", "text": "Here it is."},
				{"type": "image", "source": {"type": "url"}},
				{"type": "document", "source": {"type": "text"}},
			]},
		],
	}))
	.expect("failed to parse request");
	let request =
		from_messages::translate_request(&request).expect("assistant media is skipped, not refused");
	let wire = serde_json::to_value(request).expect("responses request serializes");
	assert_eq!(
		wire["input"][1]["content"],
		json!([{"type": "output_text", "text": "Here it is.", "annotations": []}])
	);
}

#[rstest]
#[case::unset(None, None)]
#[case::disabled(Some(true), Some(false))]
#[case::enabled(Some(false), Some(true))]
fn parallel_tool_calls(#[case] disable: Option<bool>, #[case] expected: Option<bool>) {
	let mut tool_choice = json!({"type": "auto"});
	if let Some(disable) = disable {
		tool_choice["disable_parallel_tool_use"] = json!(disable);
	}
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 1024,
		"tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
		"tool_choice": tool_choice,
		"messages": [{"role": "user", "content": "hello"}],
	}))
	.expect("failed to parse request");

	let read = (&request)
		.into_ir(&mut ir::Drops::new(false))
		.expect("reads");
	assert_eq!(
		read.parallel_tool_calls,
		expected.map(|allowed| ir::RequestField::new(allowed, "tool_choice.disable_parallel_tool_use"))
	);
	let wire = serde_json::to_value(from_messages::translate_request(&request).expect("translates"))
		.expect("responses request serializes");
	assert_eq!(wire["tool_choice"], json!("auto"));
	assert_eq!(
		wire.get("parallel_tool_calls").cloned(),
		expected.map(Value::Bool)
	);
}

#[rstest]
#[case::effort_only(json!({"output_config": {"effort": "medium"}}), json!({"effort": "medium"}), &[])]
#[case::adaptive_without_effort(json!({"thinking": {"type": "adaptive"}}), json!({"effort": "high"}), &[])]
#[case::disabled_with_effort(
	json!({"thinking": {"type": "disabled"}, "output_config": {"effort": "low"}}),
	Value::Null,
	&["output_config.effort"]
)]
#[case::effort_with_budget(
	json!({"thinking": {"type": "enabled", "budget_tokens": 1024}, "output_config": {"effort": "max"}}),
	json!({"effort": "max"}),
	&["thinking.budget_tokens"]
)]
fn sends_reasoning(#[case] fields: Value, #[case] reasoning: Value, #[case] dropped: &[&str]) {
	let (request, dropped_fields) = messages_to_responses(&request_with(fields)).expect("translates");
	let paths = dropped_fields
		.iter()
		.map(|dropped| dropped.path.as_str())
		.collect::<Vec<_>>();
	assert_eq!(paths, dropped);
	let wire = serde_json::to_value(request).expect("responses request serializes");
	assert_eq!(wire["reasoning"], reasoning);
}

/// The drop names the field that requested reasoning.
#[rstest]
#[case::thinking(json!({"thinking": {"type": "adaptive"}}), &["thinking"])]
#[case::effort(json!({"output_config": {"effort": "low"}}), &["output_config.effort"])]
#[case::adaptive_with_effort(
	json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": "low"}}),
	&["output_config.effort"]
)]
#[case::budget(
	json!({"thinking": {"type": "enabled", "budget_tokens": 1024}}),
	&["thinking.budget_tokens"]
)]
#[case::budget_with_effort(
	json!({
		"thinking": {"type": "enabled", "budget_tokens": 1024},
		"output_config": {"effort": "low"},
	}),
	&["thinking.budget_tokens", "output_config.effort"]
)]
fn drops_reasoning_with_tools(#[case] mut fields: Value, #[case] expected_paths: &[&str]) {
	fields["tools"] = json!([{"name": "lookup", "input_schema": {"type": "object"}}]);
	let (request, dropped) = messages_to_completions(&request_with(fields)).expect("translates");
	let wire = serde_json::to_value(request).expect("completions request serializes");
	assert_eq!(wire["reasoning_effort"], "none");
	let paths = dropped
		.iter()
		.map(|dropped| dropped.path.as_str())
		.collect::<Vec<_>>();
	assert_eq!(paths, expected_paths);
}

#[rstest]
#[case::gpt_5("gpt-5", "low")]
#[case::gpt_5_mini("gpt-5-mini", "low")]
#[case::gpt_5_chat("gpt-5-chat", "low")]
#[case::gpt_5_2("gpt-5.2", "low")]
#[case::gpt_5_3("gpt-5.3-codex", "none")]
#[case::gpt_5_6("gpt-5.6-terra", "none")]
#[case::gpt_6("gpt-6", "none")]
#[case::gpt_6_1_terra("gpt-6.1-terra", "none")]
#[case::not_gpt("o3", "low")]
fn reasoning_effort_with_tools_by_model(#[case] model: &str, #[case] expected: &str) {
	let fields = json!({
		"model": model,
		"output_config": {"effort": "low"},
		"tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
	});
	let (request, _) = messages_to_completions(&request_with(fields)).expect("translates");
	let wire = serde_json::to_value(request).expect("completions request serializes");
	assert_eq!(wire["reasoning_effort"], expected);
}

/// A choice that requires a tool is still sent, so the provider reports the error.
#[rstest]
#[case::auto(
	json!({"type": "auto", "disable_parallel_tool_use": true}),
	None,
	&["tool_choice", "tool_choice.disable_parallel_tool_use"],
)]
#[case::none(json!({"type": "none"}), None, &["tool_choice"])]
#[case::any(
	json!({"type": "any", "disable_parallel_tool_use": true}),
	Some(json!("required")),
	&["tool_choice.disable_parallel_tool_use"],
)]
fn drops_tool_choice_without_tools(
	#[case] choice: Value,
	#[case] expected_choice: Option<Value>,
	#[case] expected_paths: &[&str],
) {
	let (request, dropped) =
		messages_to_completions(&request_with(json!({"tool_choice": choice}))).expect("translates");
	let wire = serde_json::to_value(request).expect("completions request serializes");
	assert_eq!(wire.get("tool_choice"), expected_choice.as_ref());
	assert_eq!(wire.get("parallel_tool_calls"), None);
	let paths = dropped
		.iter()
		.map(|dropped| dropped.path.as_str())
		.collect::<Vec<_>>();
	assert_eq!(paths, expected_paths);
}

/// Chat Completions takes cache breakpoints only on text, so marks elsewhere are dropped even for
/// a model that supports them.
#[test]
fn records_completions_cache_drops() {
	let request = serde_json::from_value(json!({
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
	.expect("failed to parse request");
	let (request, dropped) = messages_to_completions(&request).expect("translates");
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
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
#[case::thinking_off(json!({"model": "gpt-5.6-luna", "thinking": {"type": "disabled"}}))]
#[case::model_without_effort(json!({"model": "gpt-4o"}))]
fn drops_completions_reasoning_effort(#[case] mut fields: Value) {
	fields["output_config"] = json!({"effort": "high"});
	let (request, dropped) = messages_to_completions(&request_with(fields)).expect("translates");
	assert_eq!(request.reasoning_effort, None);
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![("output_config.effort", DropReason::Unsupported)]
	);
}

#[test]
fn records_completions_to_messages_request_drops() {
	let (request, dropped) = completions_to_messages(json!({
		"model": "claude-sonnet-4-5",
		"max_completion_tokens": 1024,
		"n": 2,
		"seed": 7,
		"reasoning_effort": "high",
		"messages": [
			{"role": "system", "content": "Be brief.", "name": "rules"},
			{"role": "user", "content": [
				{"type": "text", "text": " "},
				{"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk=", "detail": "low"}},
				{"type": "input_audio", "input_audio": {"data": "aGk=", "format": "wav"}},
				{"type": "text", "text": "hi", "prompt_cache_breakpoint": {"mode": "explicit", "ttl": "30m"}},
			]},
			{"role": "assistant", "reasoning_content": "unsigned", "tool_calls": [
				{"type": "function", "id": "call_1", "function": {"name": "lookup", "arguments": "{}"}},
			]},
			{"role": "tool", "tool_call_id": "call_1", "content": "ok"},
		],
		"tools": [
			{"type": "function", "function": {"name": "lookup", "strict": true}},
			{"type": "custom", "custom": {"name": "grep", "format": {"type": "text"}}},
		],
	}))
	.expect("translates");
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![
			("n", DropReason::Unread),
			("seed", DropReason::Unread),
			("messages[0].name", DropReason::Unread),
			("messages[1].content[2]", DropReason::Unread),
			("messages[1].content[0]", DropReason::Unsupported),
			("messages[1].content[1].detail", DropReason::Unsupported),
			(
				"messages[1].content[3].cache_control.ttl",
				DropReason::Unsupported
			),
			("messages[2].reasoning_content", DropReason::Unsupported),
			("tools[1]", DropReason::Unsupported),
			("reasoning_effort", DropReason::Unsupported),
		]
	);
	let wire = serde_json::to_value(request).expect("messages request serializes");
	assert_eq!(
		wire["tools"],
		json!([{
			"name": "lookup",
			"input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
			"strict": true,
		}])
	);
	assert_eq!(wire.get("thinking"), None);
	// Only the unsigned reasoning is left out; the call its result answers is still sent.
	assert_eq!(
		wire["messages"][1]["content"],
		json!([{"type": "tool_use", "id": "call_1", "name": "lookup", "input": {}}])
	);
}

/// Messages cannot send an OpenAI custom tool, so a choice that forces one is refused.
#[rstest]
#[case::named(json!({"type": "custom", "custom": {"name": "grep"}}))]
#[case::required(json!("required"))]
fn refuses_forced_custom_tool_for_messages(#[case] tool_choice: Value) {
	let error = completions_to_messages(json!({
		"model": "claude-sonnet-4-5",
		"messages": [{"role": "user", "content": "hi"}],
		"tools": [{"type": "custom", "custom": {"name": "grep", "format": {"type": "text"}}}],
		"tool_choice": tool_choice,
	}))
	.expect_err("refuses");
	assert!(
		matches!(&error, AIError::UnsupportedConversion(reason) if reason.contains("tool_choice")),
		"{error:?}"
	);
}

/// Messages takes `parallel_tool_calls` only inside a tool choice that allows tools.
#[rstest]
#[case::auto(json!("auto"), json!({"type": "auto", "disable_parallel_tool_use": true}), &[])]
#[case::required(json!("required"), json!({"type": "any", "disable_parallel_tool_use": true}), &[])]
#[case::none(json!("none"), json!({"type": "none"}), &["parallel_tool_calls"])]
#[case::allowed_tools(
	json!({"type": "allowed_tools", "allowed_tools": [{"mode": "auto", "tools": [{"type": "function", "function": {"name": "lookup"}}]}]}),
	json!({"type": "auto", "disable_parallel_tool_use": true}),
	&["tool_choice"]
)]
fn sends_completions_tool_choice(
	#[case] tool_choice: Value,
	#[case] expected: Value,
	#[case] dropped: &[&str],
) {
	let (request, drops) = completions_to_messages(json!({
		"model": "claude-sonnet-4-5",
		"messages": [{"role": "user", "content": "hi"}],
		"tools": [{"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}],
		"tool_choice": tool_choice,
		"parallel_tool_calls": false,
	}))
	.expect("translates");
	let wire = serde_json::to_value(request).expect("messages request serializes");
	assert_eq!(wire["tool_choice"], expected);
	assert_eq!(
		drops
			.iter()
			.map(|dropped| dropped.path.as_str())
			.collect::<Vec<_>>(),
		dropped
	);
}

#[rstest]
#[case::unset(None, None, &[])]
#[case::priority(Some("priority"), Some("fast"), &[])]
#[case::fast(Some("fast"), Some("fast"), &[])]
#[case::ultrafast(Some("ultrafast"), Some("fast"), &[])]
#[case::flex(Some("flex"), None, &["service_tier"])]
fn sends_completions_service_tier_as_speed(
	#[case] service_tier: Option<&str>,
	#[case] speed: Option<&str>,
	#[case] dropped: &[&str],
) {
	let mut request = json!({
		"model": "claude-sonnet-4-5",
		"messages": [{"role": "user", "content": "hi"}],
	});
	if let Some(service_tier) = service_tier {
		request["service_tier"] = json!(service_tier);
	}
	let (request, drops) = completions_to_messages(request).expect("translates");
	assert_eq!(request.speed.map(String::from).as_deref(), speed);
	assert_eq!(
		drops
			.iter()
			.map(|dropped| dropped.path.as_str())
			.collect::<Vec<_>>(),
		dropped
	);
}

#[rstest]
#[case::unset(None, None, &[])]
#[case::fast(Some("fast"), Some("priority"), &[])]
#[case::standard(Some("standard"), None, &[])]
#[case::unknown(Some("turbo"), None, &["speed"])]
fn sends_messages_speed_as_service_tier(
	#[case] speed: Option<&str>,
	#[case] service_tier: Option<&str>,
	#[case] dropped: &[&str],
) {
	let fields = speed.map_or_else(|| json!({}), |speed| json!({"speed": speed}));
	let (request, drops) = messages_to_completions(&request_with(fields)).expect("translates");
	assert_eq!(
		request.service_tier.map(String::from).as_deref(),
		service_tier
	);
	assert_eq!(
		drops
			.iter()
			.map(|dropped| dropped.path.as_str())
			.collect::<Vec<_>>(),
		dropped
	);
}

#[rstest]
#[case::unset(None, None, &[])]
#[case::priority(Some("priority"), Some("priority"), &[])]
#[case::default(Some("default"), Some("default"), &[])]
#[case::flex(Some("flex"), Some("flex"), &[])]
#[case::auto(Some("auto"), None, &[])]
#[case::fast(Some("fast"), None, &["service_tier"])]
fn sends_completions_service_tier_to_bedrock(
	#[case] service_tier: Option<&str>,
	#[case] bedrock_tier: Option<&str>,
	#[case] dropped: &[&str],
) {
	let mut request = json!({
		"model": "anthropic.claude-sonnet-4-5",
		"messages": [{"role": "user", "content": "hi"}],
	});
	if let Some(service_tier) = service_tier {
		request["service_tier"] = json!(service_tier);
	}
	let (request, drops) = completions_to_bedrock(request);
	assert_eq!(
		request.get("serviceTier"),
		bedrock_tier.map(|tier| json!({"type": tier})).as_ref()
	);
	// A named tier is never also sent as Anthropic's fast mode.
	assert_eq!(request.get("additionalModelRequestFields"), None);
	assert_eq!(
		drops
			.iter()
			.map(|dropped| dropped.path.as_str())
			.collect::<Vec<_>>(),
		dropped
	);
}

#[rstest]
#[case::anthropic("us.anthropic.claude-sonnet-4-5", Some(json!({"metadata": {"user_id": "u1"}})), &[])]
#[case::other("amazon.nova-pro-v1:0", None, &["metadata"])]
fn sends_completions_user_to_anthropic_models_on_bedrock(
	#[case] model: &str,
	#[case] fields: Option<Value>,
	#[case] dropped: &[&str],
) {
	let (request, drops) = completions_to_bedrock(json!({
		"model": model,
		"messages": [{"role": "user", "content": "hi"}],
		"user": "u1",
	}));
	assert_eq!(request.get("additionalModelRequestFields"), fields.as_ref());
	assert_eq!(
		drops
			.iter()
			.map(|dropped| dropped.path.as_str())
			.collect::<Vec<_>>(),
		dropped
	);
}

/// A system turn after the conversation starts stays in place, so the cached prefix before it holds.
#[test]
fn sends_later_completions_system_turns_to_bedrock_as_reminders() {
	let (request, _) = completions_to_bedrock(json!({
		"model": "anthropic.claude-sonnet-4-5",
		"messages": [
			{"role": "system", "content": "first"},
			{"role": "user", "content": "hi"},
			{"role": "assistant", "content": "hello"},
			{"role": "developer", "content": "later"},
			{"role": "user", "content": "next"},
		],
	}));
	assert_eq!(request["system"], json!([{"text": "first"}]));
	assert_eq!(
		request["messages"][2],
		json!({
			"role": "user",
			"content": [
				{"text": "<system-reminder>\nlater\n</system-reminder>"},
				{"text": "next"},
			],
		})
	);
}

#[test]
fn records_responses_to_messages_reply_drops() {
	let reply = reply(
		json!([
			{"type": "reasoning", "id": "rs_1", "summary": []},
			{"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": [{
				"type": "output_text",
				"text": "See the docs.",
				"annotations": [
					{"type": "url_citation", "url": "https://example.com", "title": "Example", "start_index": 0, "end_index": 3},
					{"type": "file_citation", "file_id": "file_1", "filename": "notes.txt", "index": 0},
				],
			}]},
			{"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{\"q\":\"docs\"}", "status": "completed"},
		]),
		Value::Null,
	);

	let (output, dropped) = responses_reply_to_messages(reply);
	let dropped = dropped
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	assert_eq!(
		dropped,
		vec![
			("output[0]", DropReason::Unread),
			("output[1].content[0].annotations[1]", DropReason::Unread),
		]
	);

	let wire = serde_json::to_value(output).expect("messages reply serializes");
	assert_eq!(
		wire["content"],
		json!([
			{"type": "text", "text": "See the docs.", "citations": [{
				"type": "web_search_result_location",
				"url": "https://example.com",
				"title": "Example",
				"cited_text": "",
				"encrypted_index": "",
			}]},
			{"type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": "docs"}},
		])
	);
	assert_eq!(wire["stop_reason"], "tool_use");
}

/// A legacy `function_call` is not read, so the reply has no call to run and ends the turn.
#[test]
fn drops_completions_legacy_function_call() {
	let reply = completions_reply(&json!([
		{"index": 0, "finish_reason": "function_call", "message": {
			"role": "assistant",
			"content": null,
			"function_call": {"name": "lookup", "arguments": "{\"q\":\"docs\"}"},
		}},
	]));
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(response) =
		MessagesResponse::from_ir(reply, (ir::messages::ReplyOptions::default(), &mut dropped));
	let wire = serde_json::to_value(response).expect("serializes");
	assert_eq!(wire["content"], json!([]));
	assert_eq!(wire["stop_reason"], "end_turn");
	let dropped = dropped
		.list
		.iter()
		.map(|dropped| (dropped.path.as_str(), dropped.reason))
		.collect::<Vec<_>>();
	assert_eq!(
		dropped,
		vec![("choices[0].message.function_call", DropReason::Unread)]
	);
}

#[rstest]
#[case::object("tool_calls", "{\"location\": \"Paris\"}", Some(json!({"location": "Paris"})), "tool_use")]
#[case::empty("tool_calls", "", Some(json!({})), "tool_use")]
#[case::null("tool_calls", "null", Some(json!({})), "tool_use")]
#[case::not_an_object("tool_calls", "[\"Paris\"]", None, "end_turn")]
#[case::not_json("tool_calls", "Paris", None, "end_turn")]
#[case::broken_in_a_finished_reply(
	"tool_calls",
	"{\"path\": \"/tmp\", \"recursive\": tru",
	None,
	"end_turn"
)]
#[case::cut_in_first_value("length", "{\"location\": \"Par", None, "max_tokens")]
#[case::cut_after_a_member(
	"length",
	"{\"path\": \"/data\", \"recursive\": true, \"dry_run\": tr",
	None,
	"max_tokens"
)]
#[case::object_at_token_limit("length", "{\"location\": \"Paris\"}", Some(json!({"location": "Paris"})), "max_tokens")]
fn reads_tool_arguments(
	#[case] finish_reason: &str,
	#[case] arguments: &str,
	#[case] expected: Option<Value>,
	#[case] expected_stop_reason: &str,
) {
	let reply = completions_reply(&json!([
		{"index": 0, "finish_reason": finish_reason, "message": {
			"role": "assistant",
			"content": null,
			"tool_calls": [
				{"type": "function", "id": "call_1", "function": {"name": "lookup", "arguments": arguments}},
			],
		}},
	]));
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(response) =
		MessagesResponse::from_ir(reply, (ir::messages::ReplyOptions::default(), &mut dropped));
	let wire = serde_json::to_value(response).expect("serializes");
	let dropped = dropped
		.list
		.iter()
		.map(|dropped| dropped.path.as_str())
		.collect::<Vec<_>>();
	match expected {
		Some(input) => {
			assert_eq!(wire["content"][0]["input"], input);
			assert_eq!(dropped, [] as [&str; 0]);
		},
		None => {
			assert_eq!(wire["content"], json!([]));
			assert_eq!(dropped, ["tool call call_1"]);
		},
	}
	assert_eq!(wire["stop_reason"], expected_stop_reason);
}

/// Responses calls keep input that is not an object, but the client is not asked to run them.
#[rstest]
#[case::object("{}", json!({}), "tool_use")]
#[case::empty("", json!({}), "tool_use")]
#[case::null("null", json!({}), "tool_use")]
#[case::not_an_object("[]", json!([]), "end_turn")]
#[case::cut("{", json!("{"), "end_turn")]
fn responses_call_stop_reason_follows_its_arguments(
	#[case] arguments: &str,
	#[case] input: Value,
	#[case] stop_reason: &str,
) {
	let (response, _) = responses_reply_to_messages(reply(
		json!([{"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "f",
			"arguments": arguments, "status": "completed"}]),
		Value::Null,
	));
	let wire = serde_json::to_value(response).expect("serializes");
	assert_eq!(wire["content"][0]["input"], input);
	assert_eq!(wire["stop_reason"], stop_reason);
}

/// A Gemini signature belongs to its call, so a call left out takes its signature with it.
#[test]
fn drops_gemini_signature_with_its_tool_call() {
	let reply = completions_reply(&json!([
		{"index": 0, "finish_reason": "length", "message": {
			"role": "assistant",
			"content": null,
			"tool_calls": [{
				"type": "function",
				"id": "call_1",
				"function": {"name": "lookup", "arguments": "{\"city\":"},
				"extra_content": {"google": {"thought_signature": "sig_1"}},
			}],
		}},
	]));
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(response) =
		MessagesResponse::from_ir(reply, (ir::messages::ReplyOptions::default(), &mut dropped));
	let wire = serde_json::to_value(response).expect("serializes");
	assert_eq!(wire["content"], json!([]));
	assert_eq!(wire["stop_reason"], "max_tokens");
}

/// A signature Gemini put on a call comes back on that call after a Chat Completions round trip.
#[test]
fn returns_gemini_thought_signature_through_completions() {
	let reply: types::generate_content::typed::GenerateContentResponse =
		serde_json::from_value(json!({
			"responseId": "resp_1",
			"candidates": [{
				"content": {"role": "model", "parts": [
					{"functionCall": {"name": "get_weather", "args": {}}, "thoughtSignature": "sig_call"},
				]},
				"finishReason": "STOP",
			}],
		}))
		.expect("failed to parse reply");
	let mut dropped = ir::Drops::new(true);
	let Ok(reply) = reply.into_ir(&mut dropped);
	let Ok(reply) = types::completions::typed::Response::from_ir(reply, &mut dropped);
	let message = serde_json::to_value(&reply.choices[0].message).expect("message serializes");
	let request: types::completions::typed::Request = serde_json::from_value(json!({
		"model": "gemini-3-pro",
		"messages": [
			{"role": "user", "content": "weather?"},
			{"role": "assistant", "content": null, "tool_calls": message["tool_calls"]},
			{"role": "tool", "tool_call_id": "call_resp_1_0", "content": "sunny"},
		],
	}))
	.expect("failed to parse request");
	let request = request.into_ir(&mut dropped).expect("reads");
	let request = types::generate_content::typed::GenerateContentRequest::from_ir(
		request,
		(ir::generate_content::Extras::default(), &mut dropped),
	)
	.expect("writes");
	let request = serde_json::to_value(request).expect("gemini request serializes");
	assert_eq!(
		request["contents"][1]["parts"][0]["thoughtSignature"],
		"sig_call"
	);
	assert_eq!(
		request["contents"][2]["parts"][0]["functionResponse"]["name"],
		"get_weather"
	);
}

#[test]
fn skips_empty_completions_text_and_refusal() {
	let reply = completions_reply(&json!([
		{"index": 0, "finish_reason": "stop", "message": {
			"role": "assistant",
			"content": "",
			"refusal": "",
		}},
	]));
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(response) =
		MessagesResponse::from_ir(reply, (ir::messages::ReplyOptions::default(), &mut dropped));
	let wire = serde_json::to_value(response).expect("serializes");
	assert_eq!(wire["content"], json!([]));
	assert_eq!(wire["stop_reason"], "end_turn");
}

/// Responses counts cached tokens inside `input_tokens`; Messages counts them apart.
#[test]
fn splits_cache_from_input() {
	let reply = reply(
		json!([]),
		json!({
			"input_tokens": 100,
			"input_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 20},
			"output_tokens": 7,
			"output_tokens_details": {"reasoning_tokens": 0},
			"total_tokens": 107,
		}),
	);

	let (output, _) = responses_reply_to_messages(reply);
	let wire = serde_json::to_value(output).expect("messages reply serializes");
	assert_eq!(
		wire["usage"],
		json!({
			"input_tokens": 50,
			"output_tokens": 7,
			"cache_read_input_tokens": 30,
			"cache_creation_input_tokens": 20,
			"service_tier": "standard",
		})
	);
}

#[test]
fn records_messages_to_completions_reply_drops() {
	let (reply, dropped) = messages_reply_to_completions(
		&json!([
			{"type": "redacted_thinking", "data": "opaque"},
			{"type": "text", "text": "See the docs.", "citations": [
				{"type": "web_search_result_location", "url": "https://example.com", "title": "Example", "cited_text": "docs", "encrypted_index": ""},
				{"type": "char_location", "cited_text": "docs", "document_index": 0, "start_char_index": 0, "end_char_index": 4},
			]},
			{"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {"query": "docs"}},
		]),
		"stop_sequence",
		Some("</end>"),
	);
	assert_eq!(
		dropped
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![
			("content[1].citations[1]", DropReason::Unread),
			("content[2]", DropReason::Unread),
			("stop_sequence", DropReason::Unsupported),
			("redacted_reasoning", DropReason::Unsupported),
			("citations", DropReason::Unsupported),
		]
	);
	let wire = serde_json::to_value(reply).expect("completions reply serializes");
	assert_eq!(wire["choices"][0]["message"]["content"], "See the docs.");
	assert_eq!(wire["choices"][0]["finish_reason"], "stop");
}

#[test]
fn records_completions_to_responses_reply_drops() {
	let mut reply = completions_reply(&json!([
		{"index": 0, "finish_reason": "stop", "stop_reason": "</end>", "message": {
			"role": "assistant",
			"content": "Done.",
		}},
	]));
	reply.service_tier = Some("batch".to_string().into());
	reply.usage = Some(
		serde_json::from_value(json!({
			"prompt_tokens": 10,
			"completion_tokens": 5,
			"total_tokens": 15,
			"prompt_tokens_details": {"audio_tokens": 4},
		}))
		.expect("failed to parse usage"),
	);
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(response) = responses::Response::from_ir(reply, &mut dropped);
	assert_eq!(
		dropped
			.list
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		vec![
			("stop_sequence", DropReason::Unsupported),
			("usage audio tokens", DropReason::Unsupported),
			("service_tier", DropReason::Unsupported),
		]
	);
	let wire = serde_json::to_value(response).expect("responses reply serializes");
	assert_eq!(wire["status"], "completed");
	assert_eq!(wire["output"][0]["content"][0]["text"], "Done.");
}

/// Chat Completions has no finish reason for a paused turn or an exceeded context window.
#[rstest]
#[case::pause_turn("pause_turn", "stop")]
#[case::context_window("model_context_window_exceeded", "length")]
#[case::refusal("refusal", "content_filter")]
fn sends_messages_stop_reason_as_finish_reason(#[case] stop_reason: &str, #[case] expected: &str) {
	let (reply, _) =
		messages_reply_to_completions(&json!([{"type": "text", "text": "Hi"}]), stop_reason, None);
	let wire = serde_json::to_value(reply).expect("completions reply serializes");
	assert_eq!(wire["choices"][0]["finish_reason"], expected);
}

#[rstest]
#[case::fast(Some("fast"), Some("priority"))]
#[case::standard(Some("standard"), Some("standard"))]
#[case::unset(None, Some("standard"))]
fn sends_messages_served_speed_as_service_tier(
	#[case] speed: Option<&str>,
	#[case] expected: Option<&str>,
) {
	let reply: MessagesResponse = serde_json::from_value(json!({
		"id": "msg_1",
		"type": "message",
		"role": "assistant",
		"model": "claude-opus-4-6",
		"content": [{"type": "text", "text": "Hi"}],
		"stop_reason": "end_turn",
		"stop_sequence": null,
		"usage": {"input_tokens": 1, "output_tokens": 1, "service_tier": "standard", "speed": speed},
	}))
	.expect("failed to parse reply");
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let Ok(reply) = types::completions::typed::Response::from_ir(reply, &mut dropped);
	assert_eq!(reply.service_tier.map(String::from).as_deref(), expected);
}

/// Match streaming when Converse reports a tool-use stop without a tool call.
#[rstest]
#[case::completions(bedrock_reply_to_completions, "/choices/0/finish_reason", "tool_calls")]
#[case::messages(bedrock_reply_to_messages, "/stop_reason", "tool_use")]
fn keeps_bedrock_tool_use_stop(
	#[case] translate: fn(&Value) -> Value,
	#[case] pointer: &str,
	#[case] expected: &str,
) {
	let reply = translate(&json!({
		"output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
		"stopReason": "tool_use",
	}));
	assert_eq!(reply.pointer(pointer), Some(&json!(expected)));
}

#[test]
fn sends_bedrock_image_to_messages() {
	let reply = bedrock_reply_to_messages(&json!({
		"output": {"message": {"role": "assistant", "content": [
			{"image": {"format": "png", "source": {"bytes": "aGk="}}},
		]}},
		"stopReason": "end_turn",
	}));
	assert_eq!(
		reply["content"],
		json!([{
			"type": "image",
			"source": {"type": "base64", "media_type": "image/png", "data": "aGk="},
		}])
	);
}

#[test]
fn joins_bedrock_reasoning_for_completions_as_streamed() {
	let reply = bedrock_reply_to_completions(&json!({
		"output": {"message": {"role": "assistant", "content": [
			{"reasoningContent": {"reasoningText": {"text": "signed", "signature": "sig"}}},
			{"reasoningContent": {"reasoningText": {"text": "unsigned"}}},
			{"reasoningContent": {"text": "simple"}},
			{"text": "answer"},
		]}},
		"stopReason": "end_turn",
	}));
	let message = &reply["choices"][0]["message"];
	assert_eq!(message["reasoning_content"], "signedunsignedsimple");
	assert!(message.get("reasoning_signature").is_none());
}

/// Match streaming's output item order.
#[test]
fn keeps_bedrock_reply_order_for_responses() {
	let reply = bedrock_reply_to_responses(&json!({
		"output": {"message": {"role": "assistant", "content": [
			{"text": "first"},
			{"reasoningContent": {"reasoningText": {"text": "thinking", "signature": "sig"}}},
			{"text": "second"},
			{"toolUse": {"toolUseId": "call_1", "name": "lookup", "input": {"q": "x"}}},
		]}},
		"stopReason": "tool_use",
	}));
	let items = reply["output"]
		.as_array()
		.expect("output is a list")
		.iter()
		.map(|item| item["type"].as_str().expect("items have a type"))
		.collect::<Vec<_>>();
	assert_eq!(items, ["message", "reasoning", "message", "function_call"]);
	assert_eq!(reply["status"], "completed");
}

#[test]
fn records_responses_reply_drops() {
	let reply = ir::Reply {
		id: "resp_1".to_string(),
		model: "model".to_string(),
		parts: vec![
			ir::ReplyPart::Text {
				text: "cited".to_string(),
				citations: vec![ir::Citation {
					url: "https://example.com".to_string(),
					title: "Example".to_string(),
				}],
			},
			ir::ReplyPart::Image {
				media_type: "image/png".to_string(),
				data: "aGk=".to_string(),
			},
		],
		stop_reason: ir::StopReason::StopSequence(Some("END".to_string())),
		usage: None,
		speed: None,
		service_tier: Some("turbo".to_string()),
	};
	let mut dropped = ir::Drops::new(true);
	let Ok(_) = responses::Response::from_ir(reply, &mut dropped);
	assert_eq!(
		dropped
			.list
			.iter()
			.map(|dropped| (dropped.path.as_str(), dropped.reason))
			.collect::<Vec<_>>(),
		[
			("citations", DropReason::Unsupported),
			("image", DropReason::Unsupported),
			("stop_sequence", DropReason::Unsupported),
			("service_tier", DropReason::Unsupported),
		]
	);
}

fn drop_request() -> types::messages::Request {
	serde_json::from_value(json!({
		"model": "gpt-5.6-terra",
		"max_tokens": 1024,
		"stop_sequences": ["</end>"],
		"top_k": 40,
		"cache_control": {"type": "ephemeral"},
		"thinking": {"type": "enabled", "budget_tokens": 2048, "display": "summarized"},
		"output_config": {"effort": "low"},
		"system": [{"type": "text", "text": "cached", "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
		"messages": [{
			"role": "user",
			"content": [
				{"type": "text", "text": "hello", "citations": []},
				{"type": "mystery"},
				{"type": "document", "source": {"type": "url", "url": "https://example.com/a.pdf"}, "title": "a.pdf", "context": "ctx"},
				{"type": "tool_result", "tool_use_id": "call_1", "content": [{"type": "text", "text": "ok"}, {"type": "mystery"}]}
			]
		}]
	}))
	.expect("failed to parse request")
}

fn completions_to_messages(
	request: Value,
) -> Result<(types::messages::typed::Request, Vec<Dropped>), AIError> {
	let request: types::completions::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped)?;
	let request = types::messages::typed::Request::from_ir(request, (None, &mut dropped))?;
	Ok((request, dropped.list))
}

fn completions_to_bedrock(request: Value) -> (Value, Vec<Dropped>) {
	let request: types::completions::Request =
		serde_json::from_value(request).expect("failed to parse request");
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped).expect("reads");
	let provider = crate::bedrock::Provider {
		model_override: None,
		region: agent_core::strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let mut tool_names = crate::conversion::bedrock::BedrockToolNameMap::default();
	let request = types::bedrock::ConverseRequest::from_ir(
		request,
		ir::bedrock::RequestContext {
			provider: &provider,
			headers: None,
			catalog: None,
			tool_names: &mut tool_names,
			dropped: &mut dropped,
		},
	)
	.expect("translates");
	(
		serde_json::to_value(request).expect("serializes"),
		dropped.list,
	)
}

fn messages_to_responses(
	request: &types::messages::Request,
) -> Result<(types::responses::Request, Vec<Dropped>), AIError> {
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped)?;
	let request = types::responses::Request::from_ir(request, &mut dropped)?;
	Ok((request, dropped.list))
}

fn messages_to_completions(
	request: &types::messages::Request,
) -> Result<(types::completions::typed::Request, Vec<Dropped>), AIError> {
	let mut dropped = ir::Drops::new(true);
	let request = request.into_ir(&mut dropped)?;
	let request = types::completions::typed::Request::from_ir(
		request,
		(ir::completions::RequestOptions::default(), &mut dropped),
	)?;
	Ok((request, dropped.list))
}

fn refusal(request: Value) -> String {
	let request: types::messages::Request =
		serde_json::from_value(request).expect("failed to parse request");
	match messages_to_responses(&request) {
		Err(AIError::UnsupportedConversion(reason)) => reason.to_string(),
		other => panic!("expected a refusal, got {other:?}"),
	}
}

/// A one-message request with `fields` added at the top level.
fn request_with(fields: Value) -> types::messages::Request {
	let mut request = user_content(&json!({"type": "text", "text": "hello"}));
	let Value::Object(fields) = fields else {
		panic!("fields are an object");
	};
	for (key, value) in fields {
		request[&key] = value;
	}
	serde_json::from_value(request).expect("failed to parse request")
}

fn user_content(part: &Value) -> Value {
	json!({
		"model": "gpt-5.6-luna",
		"max_tokens": 1024,
		"messages": [{"role": "user", "content": [part]}],
	})
}

fn responses_reply_to_messages(reply: responses::Response) -> (MessagesResponse, Vec<Dropped>) {
	let mut dropped = ir::Drops::new(true);
	let reply = reply.into_ir(&mut dropped).expect("reads");
	let options = ir::messages::ReplyOptions {
		keep_unparsed_tool_input: true,
	};
	let Ok(response) = MessagesResponse::from_ir(reply, (options, &mut dropped));
	(response, dropped.list)
}

fn messages_reply_to_completions(
	content: &Value,
	stop_reason: &str,
	stop_sequence: Option<&str>,
) -> (types::completions::typed::Response, Vec<Dropped>) {
	let reply: MessagesResponse = serde_json::from_value(json!({
		"id": "msg_1",
		"type": "message",
		"role": "assistant",
		"model": "claude-sonnet-4-5",
		"content": content,
		"stop_reason": stop_reason,
		"stop_sequence": stop_sequence,
		"usage": {"input_tokens": 1, "output_tokens": 1},
	}))
	.expect("failed to parse reply");
	let mut dropped = ir::Drops::new(true);
	let Ok(reply) = reply.into_ir(&mut dropped);
	let Ok(reply) = types::completions::typed::Response::from_ir(reply, &mut dropped);
	(reply, dropped.list)
}

fn completions_reply(choices: &Value) -> types::completions::typed::Response {
	serde_json::from_value(json!({
		"id": "chatcmpl-1",
		"object": "chat.completion",
		"created": 0,
		"model": "gpt-5",
		"choices": choices,
	}))
	.expect("failed to parse reply")
}

/// The reasoning fixture with its output and usage replaced.
fn reply(output: Value, usage: Value) -> responses::Response {
	let fixture = fs::read_to_string("src/tests/response/responses/reasoning.json")
		.expect("failed to read fixture");
	let mut reply: Value = serde_json::from_str(&fixture).expect("fixture is JSON");
	reply["output"] = output;
	reply["usage"] = usage;
	serde_json::from_value(reply).expect("failed to parse reply")
}

fn bedrock_reply_to_responses(response: &Value) -> Value {
	let bytes = bytes::Bytes::from(serde_json::to_vec(response).expect("serializes"));
	let reply =
		crate::conversion::bedrock::from_responses::translate_response(&bytes, "model", None, None)
			.expect("translates");
	serde_json::from_slice(&reply.serialize().expect("serializes")).expect("is JSON")
}

fn bedrock_reply_to_messages(response: &Value) -> Value {
	let bytes = bytes::Bytes::from(serde_json::to_vec(response).expect("serializes"));
	let reply = crate::conversion::bedrock::from_messages::translate_response(&bytes, "model", None)
		.expect("translates");
	serde_json::from_slice(&reply.serialize().expect("serializes")).expect("is JSON")
}

fn bedrock_reply_to_completions(response: &Value) -> Value {
	let bytes = bytes::Bytes::from(serde_json::to_vec(response).expect("serializes"));
	let reply =
		crate::conversion::bedrock::from_completions::translate_response(&bytes, "model", None)
			.expect("translates");
	serde_json::from_slice(&reply.serialize().expect("serializes")).expect("is JSON")
}

#[test]
fn plain_base64_data_url() {
	assert_eq!(
		ir::parse_data_url("data:application/pdf;base64,JVBERi0xLjQK"),
		Some(("application/pdf", "JVBERi0xLjQK"))
	);
}

#[test]
fn media_type_parameters_are_dropped() {
	// RFC 2397 permits parameters before the encoding marker.
	assert_eq!(
		ir::parse_data_url("data:text/plain;charset=utf-8;base64,dGVzdA=="),
		Some(("text/plain", "dGVzdA=="))
	);
}

#[test]
fn empty_media_type_is_preserved() {
	assert_eq!(
		ir::parse_data_url("data:;base64,dGVzdA=="),
		Some(("", "dGVzdA=="))
	);
}

#[test]
fn non_base64_encodings_are_rejected() {
	assert_eq!(ir::parse_data_url("data:image/png,iVBORw0KGgo="), None);
	assert_eq!(ir::parse_data_url("data:text/plain;charset=utf-8,hi"), None);
}

#[test]
fn non_data_urls_are_rejected() {
	assert_eq!(ir::parse_data_url("https://example.com/cat.png"), None);
	assert_eq!(ir::parse_data_url("data:no-comma"), None);
}
