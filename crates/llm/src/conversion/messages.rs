use std::collections::BTreeMap;
use std::time::Instant;

use agent_core::strng::{self, Strng};
use agent_http::Body;
use bytes::Bytes;

use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
use crate::types::messages::typed as messages;
use crate::{AIError, StreamingUsageGuard, parse, types};

/// Client cache marks take precedence: when the request already has any, the policy adds none, so
/// it can never place a default TTL mark ahead of a longer client TTL. When `caching.ttl` is set
/// and the catalog prices that TTL for the request model, every cache marker (including client
/// markers) gets that TTL.
pub fn apply_prompt_caching(
	req: &mut types::messages::Request,
	caching: &crate::PromptCachingConfig,
	catalog: crate::model_catalog::Catalog<'_>,
) {
	let ttl = crate::model_catalog::resolve_cache_ttl(
		caching,
		req.model.as_deref().unwrap_or_default(),
		catalog,
	);
	if has_cache_control(req) {
		if let Some(ttl) = ttl {
			set_cache_control_ttl(req, ttl);
		}
		return;
	}
	let make_mark = || match ttl {
		Some(ttl) => serde_json::json!({"type": "ephemeral", "ttl": ttl}),
		None => serde_json::json!({"type": "ephemeral"}),
	};
	let mark = |block: Option<&mut serde_json::Value>| {
		if let Some(block) = block.and_then(serde_json::Value::as_object_mut) {
			block.insert("cache_control".into(), make_mark());
		}
	};
	if caching.cache_system
		&& let Some(system) = &mut req.system
		&& caching
			.min_tokens
			.is_none_or(|min| system_tokens(system) >= min)
	{
		mark(
			system
				.parts_mut()
				.and_then(|parts| parts.last_mut())
				.map(types::messages::TextPart::fields_mut),
		);
	}
	if caching.cache_messages && req.messages.len() >= 2 {
		let idx = (req.messages.len() - 2).saturating_sub(caching.cache_message_offset);
		// Thinking blocks cannot carry cache_control.
		let last_cacheable = req.messages[idx]
			.content
			.as_mut()
			.and_then(types::messages::ContentBlock::parts_mut)
			.and_then(|parts| {
				parts
					.iter_mut()
					.rev()
					.map(types::messages::ContentPart::fields_mut)
					.find(|block| {
						!matches!(
							block["type"].as_str(),
							Some("thinking" | "redacted_thinking")
						)
					})
			});
		mark(last_cacheable);
	}
	// Deferred tools cannot carry cache_control, so mark the last tool that is loaded up front.
	// https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool#prompt-caching
	if caching.cache_tools
		&& let Some(tool) = req
			.tools
			.iter_mut()
			.flatten()
			.rev()
			.find(|tool| tool.rest["defer_loading"] != true)
	{
		tool.cache_control = Some(make_mark());
	}
}

fn set_cache_control_ttl(req: &mut types::messages::Request, ttl: &str) {
	if let Some(obj) = req
		.cache_control
		.as_mut()
		.and_then(serde_json::Value::as_object_mut)
	{
		obj.insert("ttl".into(), serde_json::Value::String(ttl.to_string()));
	}
	if let Some(types::messages::TextBlock::Array(parts)) = &mut req.system {
		for part in parts {
			set_nested_cache_control_ttl(part.fields_mut(), ttl);
		}
	}
	for message in &mut req.messages {
		if let Some(types::messages::ContentBlock::Array(parts)) = &mut message.content {
			for part in parts {
				set_nested_cache_control_ttl(part.fields_mut(), ttl);
			}
		}
	}
	for tool in req.tools.iter_mut().flatten() {
		if let Some(obj) = tool
			.cache_control
			.as_mut()
			.and_then(serde_json::Value::as_object_mut)
		{
			obj.insert("ttl".into(), serde_json::Value::String(ttl.to_string()));
		}
	}
}

fn set_nested_cache_control_ttl(value: &mut serde_json::Value, ttl: &str) {
	match value {
		serde_json::Value::Array(blocks) => {
			for block in blocks {
				set_nested_cache_control_ttl(block, ttl);
			}
		},
		serde_json::Value::Object(block) => {
			if let Some(obj) = block
				.get_mut("cache_control")
				.and_then(serde_json::Value::as_object_mut)
			{
				obj.insert("ttl".into(), serde_json::Value::String(ttl.to_string()));
			}
			let children = types::messages::cache_control_children(block);
			for field in children {
				if let Some(child) = block.get_mut(*field) {
					set_nested_cache_control_ttl(child, ttl);
				}
			}
		},
		_ => {},
	}
}

/// Looks for cache_control only where the API accepts it, so a key with the same name inside tool
/// inputs or schemas is not mistaken for a mark.
fn has_cache_control(req: &types::messages::Request) -> bool {
	let system = match &req.system {
		Some(types::messages::TextBlock::Array(parts)) => parts
			.iter()
			.any(|part| has_nested_cache_control(part.fields())),
		_ => false,
	};
	let content = req
		.messages
		.iter()
		.filter_map(|message| match &message.content {
			Some(types::messages::ContentBlock::Array(parts)) => Some(parts),
			_ => None,
		})
		.flatten()
		.any(|part| has_nested_cache_control(part.fields()));
	let tools = req
		.tools
		.iter()
		.flatten()
		.any(|tool| tool.cache_control.is_some());
	req.cache_control.is_some() || system || content || tools
}

fn has_nested_cache_control(value: &serde_json::Value) -> bool {
	match value {
		serde_json::Value::Array(blocks) => blocks.iter().any(has_nested_cache_control),
		serde_json::Value::Object(block) => {
			block.get("cache_control").is_some_and(|c| !c.is_null())
				|| types::messages::cache_control_children(block)
					.iter()
					.filter_map(|field| block.get(*field))
					.any(has_nested_cache_control)
		},
		_ => false,
	}
}

fn system_tokens(system: &types::messages::TextBlock) -> usize {
	match system {
		types::messages::TextBlock::Text(text) => super::estimate_tokens([text.as_str()]),
		types::messages::TextBlock::Array(parts) => {
			super::estimate_tokens(parts.iter().filter_map(types::messages::TextPart::text))
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[rstest::rstest]
	#[case::rate_limit("rate_limit_error", "rate_limit_error", Some("rate_limit_exceeded"))]
	#[case::overloaded("overloaded_error", "server_error", Some("server_is_overloaded"))]
	#[case::invalid_request("invalid_request_error", "invalid_request_error", None)]
	fn translate_error_keeps_the_error_category(
		#[case] anthropic: &str,
		#[case] r#type: &str,
		#[case] code: Option<&str>,
	) {
		let body =
			serde_json::json!({"type": "error", "error": {"type": anthropic, "message": "try later"}});
		let translated = from_completions::translate_error(&Bytes::from(body.to_string())).unwrap();
		let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();
		let mut expected = serde_json::json!({"type": r#type, "message": "try later"});
		if let Some(code) = code {
			expected["code"] = code.into();
		}
		assert_eq!(translated["error"], expected);
	}

	#[test]
	fn responses_second_turn_replays_reply_history() {
		let model = "claude-opus-4-6";
		let tools = serde_json::json!([{
			"type": "namespace",
			"name": "kernel",
			"description": "",
			"tools": [{"type": "function", "name": "js", "parameters": {"type": "object"}}]
		}]);
		let first: types::responses::Request = serde_json::from_value(serde_json::json!({
			"model": model,
			"input": "Run 1 + 1.",
			"tools": tools,
		}))
		.unwrap();
		let first = from_responses::translate(&first, None, None).unwrap();
		let reply = serde_json::json!({
			"id": "msg_1",
			"type": "message",
			"role": "assistant",
			"model": model,
			"content": [
				{"type": "thinking", "thinking": "Use the kernel.", "signature": "sig_1"},
				{"type": "redacted_thinking", "data": "redacted_1"},
				{"type": "tool_use", "id": "toolu_1", "name": "kernel__js", "input": {"code": "1 + 1"}}
			],
			"stop_reason": "tool_use",
			"stop_sequence": null,
			"usage": {"input_tokens": 10, "output_tokens": 5}
		});
		let reply =
			from_responses::translate_response(&Bytes::from(reply.to_string()), Some(&first.namespaces))
				.unwrap();
		let reply: serde_json::Value = serde_json::from_slice(&reply.serialize().unwrap()).unwrap();
		let mut input = vec![serde_json::json!({"role": "user", "content": "Run 1 + 1."})];
		input.extend(reply["output"].as_array().unwrap().iter().cloned());
		input.push(
			serde_json::json!({"type": "function_call_output", "call_id": "toolu_1", "output": "2"}),
		);
		let second: types::responses::Request = serde_json::from_value(serde_json::json!({
			"model": model,
			"input": input,
			"tools": tools,
			"reasoning": {"effort": "high"},
		}))
		.unwrap();
		let catalog = crate::model_catalog::TestCatalog::new([(
			model,
			&[crate::model_catalog::tags::ADAPTIVE_THINKING][..],
		)]);
		let caching = crate::PromptCachingConfig {
			min_tokens: None,
			..Default::default()
		};
		let second = from_responses::translate(&second, Some(&caching), Some(&catalog)).unwrap();
		let body = serde_json::to_value(&second.request).unwrap();
		assert_eq!(body["thinking"], serde_json::json!({"type": "adaptive"}));
		assert_eq!(
			body["messages"],
			serde_json::json!([
				{"role": "user", "content": [{"type": "text", "text": "Run 1 + 1."}]},
				{"role": "assistant", "content": [
					{"type": "thinking", "thinking": "Use the kernel.", "signature": "sig_1"},
					{"type": "redacted_thinking", "data": "redacted_1"},
					{
						"type": "tool_use",
						"id": "toolu_1",
						"name": "kernel__js",
						"input": {"code": "1 + 1"},
						"cache_control": {"type": "ephemeral"}
					}
				]},
				{"role": "user", "content": [
					{"type": "tool_result", "tool_use_id": "toolu_1", "content": "2"}
				]}
			])
		);
	}

	#[rstest::rstest]
	#[case::background(
		serde_json::json!({"background": true}),
		"responses background cannot be represented by messages"
	)]
	#[case::moderation(
		serde_json::json!({"moderation": {
			"model": "omni-moderation-latest",
			"policy": {"input": {"mode": "block"}, "output": {"mode": "block"}}
		}}),
		"responses moderation cannot be represented by messages"
	)]
	#[case::tool_output_word_file(
		tool_output(serde_json::json!([{
			"type": "input_file",
			"filename": "notes.doc",
			"file_data": "data:application/msword;base64,b25l"
		}])),
		"responses input_file in a tool output must be a base64 PDF data URL for messages"
	)]
	#[case::tool_output_file_id(
		tool_output(serde_json::json!([{"type": "input_file", "file_id": "file_1"}])),
		"responses input_file file_id cannot be resolved by messages; send file_data"
	)]
	#[case::word_file(
		serde_json::json!({"input": [{"role": "user", "content": [{
			"type": "input_file",
			"filename": "notes.doc",
			"file_data": "data:application/msword;base64,b25l"
		}]}]}),
		"file of type application/msword cannot be sent to messages; send a PDF or a text file"
	)]
	#[case::binary_text_file(
		serde_json::json!({"input": [{"role": "user", "content": [{
			"type": "input_file",
			"filename": "notes.txt",
			"file_data": "data:text/plain;base64,/w=="
		}]}]}),
		"text file is not base64-encoded UTF-8; messages cannot send it"
	)]
	#[case::custom_tool_history(
		serde_json::json!({"input": [
			{"role": "user", "content": "Rename foo to bar."},
			{"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1", "name": "apply_patch", "input": "*** Begin Patch"},
			{"type": "custom_tool_call_output", "id": "ctco_1", "call_id": "call_1", "output": "Done."}
		]}),
		"responses custom tool call history cannot be represented by messages"
	)]
	#[case::custom_tool_output_without_call(
		serde_json::json!({"input": [
			{"role": "user", "content": "Rename foo to bar."},
			{"type": "custom_tool_call_output", "id": "ctco_1", "call_id": "call_1", "output": "Done."}
		]}),
		"responses custom tool call history cannot be represented by messages"
	)]
	#[case::required_built_in_tool(
		serde_json::json!({"tools": [{"type": "web_search"}], "tool_choice": "required"}),
		"tool_choice requires a tool that messages cannot send"
	)]
	#[case::forced_built_in_tool(
		serde_json::json!({
			"tools": [{"type": "file_search", "vector_store_ids": ["vs_1"]}],
			"tool_choice": {"type": "file_search"}
		}),
		"responses built-in tool choice cannot be represented by messages"
	)]
	#[case::allowed_tools(
		serde_json::json!({
			"tools": [
				{"type": "function", "name": "lookup"},
				{"type": "function", "name": "delete"}
			],
			"tool_choice": {"type": "allowed_tools", "mode": "auto", "tools": [{"type": "function", "name": "lookup"}]}
		}),
		"allowed_tools tool choice is unsupported when translating Responses"
	)]
	fn refuses_request_messages_cannot_honor(
		#[case] fields: serde_json::Value,
		#[case] expected: &str,
	) {
		let mut request = serde_json::json!({"model": "claude-sonnet-4-5", "input": "hello"});
		for (key, value) in fields.as_object().expect("fields are an object") {
			request[key] = value.clone();
		}
		let request: types::responses::Request =
			serde_json::from_value(request).expect("failed to parse request");
		match from_responses::translate(&request, None, None) {
			Err(AIError::UnsupportedConversion(reason)) => assert_eq!(reason.as_str(), expected),
			Err(other) => panic!("expected a refusal, got {other:?}"),
			Ok(_) => panic!("expected a refusal"),
		}
	}

	#[rstest::rstest]
	#[case::pdf_only(
		serde_json::json!([{"type": "input_file", "filename": "report.pdf", "file_data": "data:application/pdf;base64,UERG"}]),
		serde_json::json!([{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "UERG"}, "title": "report.pdf"}])
	)]
	#[case::text_and_pdf(
		serde_json::json!([
			{"type": "input_text", "text": "Attached."},
			{"type": "input_file", "file_data": "data:application/pdf;base64,UERG"}
		]),
		serde_json::json!([
			{"type": "text", "text": "Attached."},
			{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "UERG"}}
		])
	)]
	fn sends_tool_output_pdfs_as_documents(
		#[case] output: serde_json::Value,
		#[case] expected: serde_json::Value,
	) {
		let mut request = tool_output(output);
		request["model"] = serde_json::json!("claude-sonnet-4-5");
		request["background"] = serde_json::json!(false);
		let request: types::responses::Request =
			serde_json::from_value(request).expect("failed to parse request");
		let translated = from_responses::translate(&request, None, None).expect("translates");
		let body = serde_json::to_value(translated.request).expect("serializes");
		assert_eq!(body["messages"][2]["content"][0]["content"], expected);
	}

	fn tool_output(output: serde_json::Value) -> serde_json::Value {
		serde_json::json!({"input": [
			{"role": "user", "content": "Look it up."},
			{"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_1", "output": output}
		]})
	}

	fn apply(req: serde_json::Value, caching: &crate::PromptCachingConfig) -> serde_json::Value {
		apply_with_catalog(req, caching, None)
	}

	fn apply_with_catalog(
		req: serde_json::Value,
		caching: &crate::PromptCachingConfig,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> serde_json::Value {
		let mut req: types::messages::Request = serde_json::from_value(req).unwrap();
		apply_prompt_caching(&mut req, caching, catalog);
		serde_json::to_value(&req).unwrap()
	}

	#[test]
	fn apply_prompt_caching_marks_system_history_and_tools() {
		let caching = crate::PromptCachingConfig {
			cache_tools: true,
			min_tokens: None,
			..Default::default()
		};
		let messages = apply(
			serde_json::json!({
				"model": "claude-sonnet-4",
				"system": "You are helpful.",
				"messages": [
					{"role": "user", "content": "Hello"},
					{"role": "assistant", "content": [{"type": "text", "text": "Hi"}]},
					{"role": "user", "content": "How are you?"}
				],
				"tools": [
					{"name": "get_weather", "input_schema": {"type": "object"}},
					// Deferred tools cannot carry cache_control.
					{"name": "get_time", "input_schema": {"type": "object"}, "defer_loading": true}
				]
			}),
			&caching,
		);
		let completions: types::completions::Request = serde_json::from_value(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [
				{"role": "system", "content": "You are helpful."},
				{"role": "user", "content": "Hello"},
				{"role": "assistant", "content": "Hi"},
				{"role": "user", "content": "How are you?"}
			],
			"tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}}}]
		}))
		.unwrap();
		let completions = serde_json::to_value(
			from_completions::translate(&completions, Some(&caching), None).unwrap(),
		)
		.unwrap();
		let mark = serde_json::json!({"type": "ephemeral"});
		for out in [messages, completions] {
			assert_eq!(out["system"][0]["cache_control"], mark);
			assert_eq!(out["messages"][1]["content"][0]["cache_control"], mark);
			assert!(
				out["messages"][2]["content"][0]
					.get("cache_control")
					.is_none()
			);
			assert_eq!(out["tools"][0]["cache_control"], mark);
			assert!(out["tools"][1].get("cache_control").is_none());
		}
	}

	#[test]
	fn apply_prompt_caching_skips_short_system_prompt() {
		let out = apply(
			serde_json::json!({
				"system": "You are helpful.",
				"messages": [{"role": "user", "content": "Hello"}]
			}),
			&crate::PromptCachingConfig::default(),
		);
		assert_eq!(out["system"], "You are helpful.");
	}

	#[test]
	fn apply_prompt_caching_defers_to_client_marks() {
		let request = |system_mark: serde_json::Value| {
			serde_json::json!({
				"system": [{"type": "text", "text": "a", "cache_control": system_mark}],
				"messages": [
					{"role": "assistant", "content": [
						{"type": "tool_use", "id": "t1", "name": "set", "input": {"cache_control": "on"}}
					]},
					{"role": "user", "content": "How are you?"}
				]
			})
		};
		let caching = crate::PromptCachingConfig {
			min_tokens: None,
			..Default::default()
		};
		let out = apply(
			request(serde_json::json!({"type": "ephemeral", "ttl": "1h"})),
			&caching,
		);
		assert_eq!(out["system"][0]["cache_control"]["ttl"], "1h");
		assert!(
			out["messages"][0]["content"][0]
				.get("cache_control")
				.is_none()
		);
		// The cache_control key in the tool input is tool data, not a client mark.
		let out = apply(request(serde_json::Value::Null), &caching);
		assert_eq!(
			out["messages"][0]["content"][0]["cache_control"],
			serde_json::json!({"type": "ephemeral"})
		);
		// Marks nested inside other blocks count as client marks too.
		let mut nested = request(serde_json::Value::Null);
		nested["messages"][1]["content"] = serde_json::json!([{
			"type": "search_result",
			"source": "https://example.com",
			"title": "Example",
			"content": [{"type": "text", "text": "result", "cache_control": {"type": "ephemeral", "ttl": "1h"}}]
		}]);
		let out = apply(nested, &caching);
		assert!(
			out["messages"][0]["content"][0]
				.get("cache_control")
				.is_none()
		);
		let mut web_fetch = request(serde_json::Value::Null);
		web_fetch["messages"][1]["content"] = serde_json::json!([{
			"type": "web_fetch_tool_result",
			"tool_use_id": "t2",
			"content": {
				"type": "web_fetch_result",
				"url": "https://example.com",
				"content": {
					"type": "document",
					"source": {"type": "text", "media_type": "text/plain", "data": "page"},
					"cache_control": {"type": "ephemeral", "ttl": "1h"}
				}
			}
		}]);
		let out = apply(web_fetch, &caching);
		assert!(
			out["messages"][0]["content"][0]
				.get("cache_control")
				.is_none()
		);
	}

	#[test]
	fn completions_reply_is_priced_at_the_tier_messages_served() {
		let reply = serde_json::json!({
			"id": "msg_fast",
			"type": "message",
			"role": "assistant",
			"model": "claude-opus-4-6",
			"content": [{"type": "text", "text": "Hi"}],
			"stop_reason": "end_turn",
			"stop_sequence": null,
			"usage": {
				"input_tokens": 10,
				"output_tokens": 2,
				"service_tier": "standard",
				"speed": "fast"
			}
		});
		let resp = from_completions::translate_response(&Bytes::from(reply.to_string())).unwrap();
		let llm = resp.to_llm_response(crate::LogContentFields::default());
		assert_eq!(llm.service_tier.as_deref(), Some("fast"));
	}

	#[test]
	fn unknown_stop_reason_finishes_as_stop() {
		let reply = serde_json::json!({
			"id": "msg_new",
			"type": "message",
			"role": "assistant",
			"model": "claude-opus-4-6",
			"content": [{"type": "text", "text": "Hi"}],
			"stop_reason": "new_reason",
			"stop_sequence": null,
			"usage": {"input_tokens": 10, "output_tokens": 2}
		});
		let resp = from_completions::translate_response(&Bytes::from(reply.to_string())).unwrap();
		let body: serde_json::Value = serde_json::from_slice(&resp.serialize().unwrap()).unwrap();
		assert_eq!(body["choices"][0]["message"]["content"], "Hi");
		assert_eq!(body["choices"][0]["finish_reason"], "stop");
		assert_eq!(body["usage"]["completion_tokens"], 2);
	}

	#[tokio::test]
	async fn unknown_stop_reason_preserves_stream_usage() {
		use http_body_util::BodyExt;

		let input = include_str!("../tests/response/anthropic/stream_basic.json")
			.replace("end_turn", "new_reason");
		let body = from_completions::translate_stream(
			Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			crate::LogContentFields::default(),
		);
		let output = body.collect().await.unwrap().to_bytes();
		let output = std::str::from_utf8(&output).unwrap();
		assert!(output.contains(r#""completion_tokens":21"#), "{output}");
		assert!(!output.contains(r#""finish_reason":""#), "{output}");
	}

	#[test]
	fn apply_prompt_caching_enforces_ttl_for_catalog_priced_model() {
		let catalog = crate::model_catalog::TestCatalog::new([])
			.with_cache_ttls([("claude-opus-4-5", &["1h"][..])]);
		let caching = crate::PromptCachingConfig {
			cache_tools: true,
			min_tokens: None,
			ttl: Some("1h".into()),
			..Default::default()
		};

		// Client marker without ttl -> rewritten to 1h; no extra markers added.
		let out = apply_with_catalog(
			serde_json::json!({
				"model": "claude-opus-4-5",
				"cache_control": {"type": "ephemeral"},
				"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
				"messages": [
					{"role": "user", "content": [{"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}}]},
					{"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
					{"role": "user", "content": "next"}
				],
				"tools": [{"name": "t", "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral"}}]
			}),
			&caching,
			Some(&catalog),
		);
		let mark_1h = serde_json::json!({"type": "ephemeral", "ttl": "1h"});
		assert_eq!(out["cache_control"], mark_1h);
		assert_eq!(out["system"][0]["cache_control"], mark_1h);
		assert_eq!(out["messages"][0]["content"][0]["cache_control"], mark_1h);
		assert!(
			out["messages"][1]["content"][0]
				.get("cache_control")
				.is_none()
		);
		assert_eq!(out["tools"][0]["cache_control"], mark_1h);

		// Client marker with 5m -> rewritten to 1h.
		let out = apply_with_catalog(
			serde_json::json!({
				"model": "claude-opus-4-5",
				"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
				"messages": [
					{"role": "user", "content": "hi"},
					{"role": "user", "content": "next"}
				]
			}),
			&caching,
			Some(&catalog),
		);
		assert_eq!(out["system"][0]["cache_control"], mark_1h);
		assert!(out["messages"][0]["content"].is_string());

		// Policy-added markers -> carry 1h (Messages and Completions->Messages).
		let out = apply_with_catalog(
			serde_json::json!({
				"model": "claude-opus-4-5",
				"system": "You are helpful.",
				"messages": [
					{"role": "user", "content": "Hello"},
					{"role": "user", "content": "How are you?"}
				],
				"tools": [{"name": "get_weather", "input_schema": {"type": "object"}}]
			}),
			&caching,
			Some(&catalog),
		);
		assert_eq!(out["system"][0]["cache_control"], mark_1h);
		assert_eq!(out["messages"][0]["content"][0]["cache_control"], mark_1h);
		assert_eq!(out["tools"][0]["cache_control"], mark_1h);

		let completions: types::completions::Request = serde_json::from_value(serde_json::json!({
			"model": "claude-opus-4-5",
			"messages": [
				{"role": "system", "content": "You are helpful."},
				{"role": "user", "content": "Hello"},
				{"role": "assistant", "content": "Hi!"},
				{"role": "user", "content": "How are you?"}
			],
			"tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}}}]
		}))
		.unwrap();
		let completions_out: serde_json::Value = serde_json::to_value(
			from_completions::translate(&completions, Some(&caching), Some(&catalog)).unwrap(),
		)
		.unwrap();
		assert_eq!(completions_out["system"][0]["cache_control"], mark_1h);
		assert_eq!(
			completions_out["messages"][1]["content"][0]["cache_control"],
			mark_1h
		);
		assert_eq!(completions_out["tools"][0]["cache_control"], mark_1h);

		// Uncatalogued model -> client marker unchanged, policy markers omit ttl.
		let uncatalogued_client = serde_json::json!({
			"model": "claude-unknown",
			"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
			"messages": [{"role": "user", "content": "hi"}]
		});
		let out = apply_with_catalog(uncatalogued_client.clone(), &caching, Some(&catalog));
		assert_eq!(out, uncatalogued_client);

		// ttl unset -> client marker unchanged even when catalog prices 1h.
		let caching_no_ttl = crate::PromptCachingConfig {
			min_tokens: None,
			..Default::default()
		};
		let client_5m = serde_json::json!({
			"model": "claude-opus-4-5",
			"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
			"messages": [{"role": "user", "content": "hi"}]
		});
		let out = apply_with_catalog(client_5m.clone(), &caching_no_ttl, Some(&catalog));
		assert_eq!(out, client_5m);
	}
}

fn anthropic_error_type(status: ::http::StatusCode) -> &'static str {
	match status {
		::http::StatusCode::BAD_REQUEST => "invalid_request_error",
		::http::StatusCode::UNAUTHORIZED | ::http::StatusCode::FORBIDDEN => "authentication_error",
		::http::StatusCode::NOT_FOUND => "not_found_error",
		::http::StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
		_ => "api_error",
	}
}

pub fn translate_anthropic_error(
	bytes: &Bytes,
	status: ::http::StatusCode,
) -> Result<Bytes, AIError> {
	if serde_json::from_slice::<messages::MessagesErrorResponse>(bytes).is_ok() {
		return Ok(bytes.clone());
	}
	let m = messages::MessagesErrorResponse {
		r#type: "error".to_string(),
		error: messages::MessagesError {
			r#type: anthropic_error_type(status).to_string(),
			message: String::from_utf8_lossy(bytes).into_owned(),
		},
	};
	Ok(Bytes::from(
		serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
	))
}

/// Translate a Google error response into an Anthropic Messages error response.
pub fn translate_google_error(bytes: &Bytes) -> Result<Bytes, AIError> {
	let res = super::gemini::parse_google_error(bytes)?;
	let m = messages::MessagesErrorResponse {
		r#type: "error".to_string(),
		error: messages::MessagesError {
			r#type: super::gemini::google_error_type(res.error.status.as_deref()).to_string(),
			message: res.error.message.clone(),
		},
	};
	Ok(Bytes::from(
		serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
	))
}

fn write_request(
	request: ir::Request,
	prompt_caching: Option<&crate::PromptCachingConfig>,
	catalog: crate::model_catalog::Catalog<'_>,
	dropped: &mut ir::Drops,
) -> Result<messages::Request, AIError> {
	let mut xlated = messages::Request::from_ir(request, (catalog, dropped))?;
	if let Some(caching) = prompt_caching {
		apply_typed_prompt_caching(&mut xlated, caching, catalog);
	}
	Ok(xlated)
}

fn apply_typed_prompt_caching(
	req: &mut messages::Request,
	caching: &crate::PromptCachingConfig,
	catalog: crate::model_catalog::Catalog<'_>,
) {
	let ttl = crate::model_catalog::resolve_cache_ttl(caching, &req.model, catalog);
	if has_typed_cache_control(req) {
		if let Some(ttl) = ttl {
			set_typed_cache_control_ttl(req, ttl);
		}
		return;
	}
	let mark = || {
		Some(messages::CacheControlEphemeral::Ephemeral {
			ttl: ttl.map(str::to_string),
		})
	};
	if caching.cache_system
		&& let Some(messages::SystemPrompt::Text(text)) = &mut req.system
		&& caching
			.min_tokens
			.is_none_or(|min| crate::conversion::estimate_tokens([text.as_str()]) >= min)
	{
		let text = std::mem::take(text);
		req.system = Some(messages::SystemPrompt::Blocks(vec![
			messages::SystemContentBlock::Text {
				text,
				cache_control: mark(),
			},
		]));
	}
	if caching.cache_messages && req.messages.len() >= 2 {
		let idx = (req.messages.len() - 2).saturating_sub(caching.cache_message_offset);
		if let Some(cache_control) = req.messages[idx]
			.content
			.iter_mut()
			.rev()
			.find_map(content_cache_control)
		{
			*cache_control = mark();
		}
	}
	if caching.cache_tools
		&& let Some(tool) = req.tools.as_mut().and_then(|tools| tools.last_mut())
	{
		match tool {
			messages::Tool::Custom(tool) => tool.cache_control = mark(),
			messages::Tool::Server(tool) => tool.cache_control = mark(),
		}
	}
}

fn set_typed_cache_control_ttl(req: &mut messages::Request, ttl: &str) {
	let set = |cc: &mut Option<messages::CacheControlEphemeral>| {
		if let Some(messages::CacheControlEphemeral::Ephemeral { ttl: existing }) = cc {
			*existing = Some(ttl.to_string());
		}
	};
	set(&mut req.cache_control);
	if let Some(messages::SystemPrompt::Blocks(blocks)) = &mut req.system {
		for messages::SystemContentBlock::Text { cache_control, .. } in blocks {
			set(cache_control);
		}
	}
	for message in &mut req.messages {
		for block in &mut message.content {
			if let messages::ContentBlock::ToolResult {
				content: messages::ToolResultContent::Array(parts),
				..
			} = block
			{
				for part in parts {
					match part {
						messages::ToolResultContentPart::Text { cache_control, .. }
						| messages::ToolResultContentPart::Image { cache_control, .. }
						| messages::ToolResultContentPart::Document { cache_control, .. }
						| messages::ToolResultContentPart::SearchResult { cache_control, .. }
						| messages::ToolResultContentPart::ToolReference { cache_control, .. } => {
							set(cache_control);
						},
						messages::ToolResultContentPart::Unknown => {},
					}
				}
			}
			if let Some(cache_control) = content_cache_control(block) {
				set(cache_control);
			}
		}
	}
	for tool in req.tools.iter_mut().flatten() {
		match tool {
			messages::Tool::Custom(tool) => set(&mut tool.cache_control),
			messages::Tool::Server(tool) => set(&mut tool.cache_control),
		}
	}
}

fn has_typed_cache_control(req: &mut messages::Request) -> bool {
	let system = matches!(&req.system, Some(messages::SystemPrompt::Blocks(blocks))
		if blocks.iter().any(|messages::SystemContentBlock::Text { cache_control, .. }| cache_control.is_some()));
	let content = req
		.messages
		.iter_mut()
		.flat_map(|message| &mut message.content)
		.any(|block| {
			let nested = matches!(block, messages::ContentBlock::ToolResult {
				content: messages::ToolResultContent::Array(parts),
				..
			} if parts.iter().any(|part| matches!(part,
				messages::ToolResultContentPart::Text { cache_control: Some(_), .. }
				| messages::ToolResultContentPart::Image { cache_control: Some(_), .. }
				| messages::ToolResultContentPart::Document { cache_control: Some(_), .. }
				| messages::ToolResultContentPart::SearchResult { cache_control: Some(_), .. }
				| messages::ToolResultContentPart::ToolReference { cache_control: Some(_), .. }
			)));
			nested || content_cache_control(block).is_some_and(|c| c.is_some())
		});
	let tools = req
		.tools
		.iter()
		.flatten()
		.any(|tool| tool.cache_control().is_some());
	req.cache_control.is_some() || system || content || tools
}

fn content_cache_control(
	block: &mut messages::ContentBlock,
) -> Option<&mut Option<messages::CacheControlEphemeral>> {
	match block {
		messages::ContentBlock::Text(messages::ContentTextBlock { cache_control, .. })
		| messages::ContentBlock::Image(messages::ContentImageBlock { cache_control, .. })
		| messages::ContentBlock::Document(messages::ContentDocumentBlock { cache_control, .. })
		| messages::ContentBlock::SearchResult(messages::ContentSearchResultBlock {
			cache_control,
			..
		})
		| messages::ContentBlock::ToolUse { cache_control, .. }
		| messages::ContentBlock::ToolResult { cache_control, .. }
		| messages::ContentBlock::ServerToolUse { cache_control, .. }
		| messages::ContentBlock::WebSearchToolResult { cache_control, .. } => Some(cache_control),
		messages::ContentBlock::Thinking { .. }
		| messages::ContentBlock::RedactedThinking { .. }
		| messages::ContentBlock::Unknown => None,
	}
}

// Use upstream metadata for accounting across client formats.
fn translate_reply<T>(
	bytes: &Bytes,
	drops: &'static str,
	write: impl FnOnce(ir::Reply, &mut ir::Drops) -> Result<T, AIError>,
) -> Result<super::ProviderResponse<T>, AIError> {
	let resp = serde_json::from_slice::<messages::MessagesResponse>(bytes)
		.map_err(crate::logged_response_parsing(bytes))?;
	let usage = resp.usage.accounting();
	let provider_usage = super::ProviderUsage {
		input_tokens: usage.input_tokens,
		total_tokens: usage.input_tokens.saturating_add(usage.output_tokens),
		cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
		service_tier: types::messages::served_tier(
			resp.usage.service_tier.as_deref(),
			resp.usage.speed.as_ref(),
		),
		usage_lines: types::messages::usage_lines(&resp.usage.iterations),
		..Default::default()
	};
	let id = strng::new(&resp.id);
	let finish_reasons =
		types::finish_reasons([resp.stop_reason.as_ref().and_then(types::serialize_str)]);
	let mut dropped = ir::Drops::logged(drops);
	let Ok(reply) = resp.into_ir(&mut dropped);
	Ok(super::ProviderResponse {
		response: write(reply, &mut dropped)?,
		usage: Some(provider_usage),
		id: Some(id),
		finish_reasons,
		tool_calls: super::ToolCallSource::ClientResponse,
	})
}

pub mod from_completions {
	use agent_http::Body;
	use bytes::Bytes;

	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::{ProviderResponse, RejectedReply};
	use crate::types::ResponseType;
	use crate::types::completions::typed as completions;
	use crate::types::messages::typed as messages;
	use crate::{AIError, StreamingUsageGuard, json, types};

	/// Translates a Chat Completions request to a Messages request.
	pub fn translate(
		req: &types::completions::Request,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<messages::Request, AIError> {
		let mut dropped = ir::Drops::logged("completions request fields not sent to messages");
		let request = req.into_ir(&mut dropped)?;
		super::write_request(request, prompt_caching, catalog, &mut dropped)
	}

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let mut schema_failed = false;
		let reply = super::translate_reply(
			bytes,
			"messages reply fields not sent to completions",
			|reply, dropped| {
				schema_failed = reply.stop_reason == ir::StopReason::SchemaEnforcementFailed;
				let Ok(openai) = completions::Response::from_ir(reply, dropped);
				json::convert::<_, types::completions::Response>(&openai).map_err(AIError::ResponseParsing)
			},
		)?;
		if !schema_failed {
			return Ok(Box::new(reply));
		}
		Ok(Box::new(ProviderResponse {
			response: RejectedReply {
				response: reply.response,
				// Bedrock reports the same failure as a 400.
				status: http::StatusCode::BAD_REQUEST,
				error: async_openai::error::WrappedError {
					error: ir::completions::schema_enforcement_error(),
				},
			},
			usage: reply.usage,
			id: reply.id,
			finish_reasons: reply.finish_reasons,
			tool_calls: reply.tool_calls,
		}))
	}

	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		let error = match serde_json::from_slice::<messages::MessagesErrorResponse>(bytes) {
			Ok(res) => ir::ProviderError::from(res.error).into(),
			Err(_) => async_openai::error::ApiError {
				message: String::from_utf8_lossy(bytes).into_owned(),
				r#type: Some("invalid_request_error".to_string()),
				param: None,
				code: None,
				misalignment: None,
			},
		};
		let m = completions::ChatCompletionErrorResponse {
			event_id: None,
			error: completions::ChatCompletionError {
				r#type: error.r#type,
				message: error.message,
				param: None,
				code: error.code.map(serde_json::Value::String),
				event_id: None,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		let created = chrono::Utc::now().timestamp() as u32;
		ir::stream::serve(
			b,
			buffer_limit,
			ir::messages::StreamReader::new(log_content.tool_calls),
			ir::completions::StreamWriter::new(created),
			log,
			log_content.completion,
			"messages stream fields not sent to completions",
		)
	}
}

/// Translation between OpenAI Responses clients and Anthropic Messages providers.
pub mod from_responses {
	use std::sync::Arc;

	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;

	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::types::ResponseType;
	use crate::types::messages::typed as messages;
	use crate::types::responses::typed as responses;
	use crate::{AIError, InputFormat, StreamingUsageGuard, json, types};

	pub struct TranslatedRequest {
		pub request: messages::Request,
		/// Aliases used to restore tool namespaces in the reply.
		pub namespaces: NamespaceToolMap,
	}

	pub fn translate(
		req: &types::responses::Request,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<TranslatedRequest, AIError> {
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(InputFormat::Responses, err))?;
		refuse_what_messages_cannot_honor(&typed)?;
		let namespaces = NamespaceToolMap::rewrite_request(&mut typed)?;
		let mut dropped = ir::Drops::logged("responses request fields not sent to messages");
		let request = typed.into_ir(&mut dropped)?;
		Ok(TranslatedRequest {
			request: super::write_request(request, prompt_caching, catalog, &mut dropped)?,
			namespaces,
		})
	}

	pub fn translate_response(
		bytes: &Bytes,
		namespaces: Option<&NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let response = super::translate_reply(
			bytes,
			"messages reply fields not sent to responses",
			|reply, dropped| {
				let Ok(mut response) = responses::Response::from_ir(reply, dropped);
				if let Some(namespaces) = namespaces {
					namespaces.restore_response(&mut response);
				}
				json::convert::<_, types::responses::Response>(&response).map_err(AIError::ResponseParsing)
			},
		)?;
		Ok(Box::new(response))
	}

	/// Namespaced calls go out under their namespace and own name.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<Arc<NamespaceToolMap>>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::messages::StreamReader::new(log_content.tool_calls),
			ir::responses::StreamWriter::new(namespaces),
			log,
			log_content.completion,
			"messages stream fields not sent to responses",
		)
	}

	/// Responses errors have the same body as Chat Completions errors.
	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		super::from_completions::translate_error(bytes)
	}

	fn refuse_what_messages_cannot_honor(req: &responses::CreateResponse) -> Result<(), AIError> {
		let refused = if req.background == Some(true) {
			"responses background cannot be represented by messages"
		} else if req.moderation.is_some() {
			"responses moderation cannot be represented by messages"
		} else if let responses::InputParam::Items(items) = &req.input
			&& items.iter().any(|item| {
				matches!(
					item,
					responses::InputItem::Item(
						responses::Item::CustomToolCall(_) | responses::Item::CustomToolCallOutput(_)
					)
				)
			}) {
			// Messages requires object inputs and a matching call for each tool result.
			"responses custom tool call history cannot be represented by messages"
		} else if matches!(
			req.tool_choice,
			Some(
				responses::ToolChoiceParam::Mcp(_)
					| responses::ToolChoiceParam::ProgrammaticToolCalling
					| responses::ToolChoiceParam::ApplyPatch
					| responses::ToolChoiceParam::Shell
					| responses::ToolChoiceParam::BuiltIn(_)
			)
		) {
			"responses built-in tool choice cannot be represented by messages"
		} else {
			return Ok(());
		};
		Err(AIError::UnsupportedConversion(strng::new(refused)))
	}
}

struct PendingStreamingToolCall {
	id: Strng,
	name: Strng,
	arguments: String,
}

/// The tool calls a stream logs, kept within the stream's `LogBudget`.
pub(crate) struct StreamingToolCalls {
	calls: Option<BTreeMap<usize, PendingStreamingToolCall>>,
}

impl StreamingToolCalls {
	pub(crate) fn new(enabled: bool) -> Self {
		Self {
			calls: enabled.then(BTreeMap::new),
		}
	}

	pub(crate) fn start(
		&mut self,
		logged: &mut crate::LogBudget,
		index: usize,
		id: impl Into<Strng>,
		name: impl Into<Strng>,
		input: &serde_json::Value,
	) {
		let Some(calls) = self.calls.as_mut() else {
			return;
		};
		if logged.cut() {
			return;
		}
		let (id, name) = (id.into(), name.into());
		let arguments = match input {
			serde_json::Value::Null => String::new(),
			serde_json::Value::Object(input) if input.is_empty() => String::new(),
			input => input.to_string(),
		};
		let entry = std::mem::size_of::<(usize, PendingStreamingToolCall)>();
		let previous = calls.get(&index).map_or(0, |call| {
			entry + call.id.len() + call.name.len() + call.arguments.len()
		});
		if !logged.replace(previous, entry + id.len() + name.len() + arguments.len()) {
			return;
		}
		calls.insert(
			index,
			PendingStreamingToolCall {
				id,
				name,
				arguments,
			},
		);
	}

	pub(crate) fn append_arguments(
		&mut self,
		logged: &mut crate::LogBudget,
		index: usize,
		arguments: &str,
	) {
		if let Some(call) = self.calls.as_mut().and_then(|calls| calls.get_mut(&index)) {
			logged.append(&mut call.arguments, arguments);
		}
	}

	pub(crate) fn discard(&mut self, index: usize) {
		if let Some(calls) = &mut self.calls {
			calls.remove(&index);
		}
	}

	pub(crate) fn take_output_messages(
		&mut self,
		logged: &crate::LogBudget,
		finish_reason: Option<Strng>,
	) -> Option<Vec<crate::OutputMessage>> {
		let calls = std::mem::take(self.calls.as_mut()?);
		if logged.cut() {
			return None;
		}
		let content: Vec<_> = calls
			.into_values()
			.map(|call| {
				let arguments = match serde_json::from_str(&call.arguments) {
					Ok(arguments) => arguments,
					Err(_) if call.arguments.trim().is_empty() => {
						serde_json::Value::Object(Default::default())
					},
					Err(_) => serde_json::Value::String(call.arguments),
				};
				crate::OutputMessagePart::ToolCall {
					id: call.id,
					name: call.name,
					arguments,
				}
			})
			.collect();
		(!content.is_empty()).then(|| {
			vec![crate::OutputMessage {
				role: strng::literal!("assistant"),
				content,
				finish_reason,
			}]
		})
	}
}

#[test]
fn completion_and_tool_calls_share_log_space() {
	let entry = std::mem::size_of::<(usize, PendingStreamingToolCall)>();
	let mut logged = crate::LogBudget::with_room(entry + "hello".len() + "id".len() + "f".len() + 2);
	let mut calls = StreamingToolCalls::new(true);
	let mut text = String::new();
	logged.append(&mut text, "hello");
	for _ in 0..2 {
		calls.start(&mut logged, 0, "id", "f", &serde_json::Value::Null);
	}
	calls.append_arguments(&mut logged, 0, "{}");
	assert_eq!(text, "hello");
	let messages = calls.take_output_messages(&logged, None).unwrap();
	assert_eq!(messages[0].content.len(), 1);

	let mut logged = crate::LogBudget::with_room(entry + 4);
	calls.start(&mut logged, 0, "id", "f", &serde_json::Value::Null);
	calls.append_arguments(&mut logged, 0, "{}");
	assert!(calls.take_output_messages(&logged, None).is_none());
}

pub fn passthrough_stream(
	b: Body,
	buffer_limit: usize,
	log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
) -> Body {
	let mut last_token_at: Option<Instant> = None;
	let mut completion = log_content.completion.then(String::new);
	let mut logged = crate::LogBudget::default();
	let mut tool_calls = StreamingToolCalls::new(log_content.tool_calls);
	let mut usage_acc = crate::types::messages::AccountingUsage::default();
	// https://platform.claude.com/docs/en/build-with-claude/streaming
	parse::sse::json_passthrough::<messages::MessagesStreamEvent>(b, buffer_limit, move |f| {
		// ignore errors... what else can we do?
		let Some(Ok(f)) = f else {
			// Stream ended ([DONE]): flush completion if not already set via MessageDelta
			if f.is_none() {
				log.update(|r| {
					if let Some(c) = completion.take() {
						r.response.completion = Some(vec![c]);
					}
					if r.response.output_messages.is_none() {
						r.response.output_messages = tool_calls.take_output_messages(&logged, None);
					}
				});
			}
			return;
		};

		// Extract info we need
		match f {
			messages::MessagesStreamEvent::MessageStart { message } => {
				usage_acc = message.usage.accounting();
				log.update(|r| {
					usage_acc.apply(&mut r.response);
					r.response.service_tier = crate::types::messages::served_tier(
						message.usage.service_tier.as_deref(),
						message.usage.speed.as_ref(),
					);
					r.response.provider_model = Some(strng::new(&message.model));
					r.response.response_id = Some(strng::new(&message.id));
				});
			},
			messages::MessagesStreamEvent::ContentBlockStart {
				index,
				content_block,
			} => match &content_block {
				messages::ContentBlock::ToolUse {
					id, name, input, ..
				}
				| messages::ContentBlock::ServerToolUse {
					id, name, input, ..
				} => tool_calls.start(&mut logged, index, id.as_str(), name.as_str(), input),
				_ => {},
			},
			messages::MessagesStreamEvent::ContentBlockDelta { index, delta } => {
				log.update(|r| crate::conversion::record_token(&mut last_token_at, &mut r.response));
				if let Some(c) = completion.as_mut()
					&& let messages::ContentBlockDelta::TextDelta { text } = &delta
				{
					logged.append(c, text);
				}
				if let messages::ContentBlockDelta::InputJsonDelta { partial_json } = &delta {
					tool_calls.append_arguments(&mut logged, index, partial_json);
				}
			},
			messages::MessagesStreamEvent::MessageDelta { usage, delta } => {
				usage_acc = usage.accumulate(usage_acc);
				let finish_reason = delta
					.stop_reason
					.as_ref()
					.and_then(crate::types::serialize_str);
				log.update(|r| {
					usage_acc.apply(&mut r.response);
					if !usage.iterations.is_empty() {
						r.response.usage_lines = crate::types::messages::usage_lines(&usage.iterations);
					}
					if let Some(c) = completion.take() {
						r.response.completion = Some(vec![c]);
					}
					if let Some(reason) = &finish_reason {
						r.response.set_finish_reason(0, reason.clone());
					}
					r.response.output_messages =
						tool_calls.take_output_messages(&logged, finish_reason.clone());
				});
			},
			messages::MessagesStreamEvent::MessageStop => {
				log.update(|r| {
					if r.response.output_messages.is_none() {
						r.response.output_messages = tool_calls.take_output_messages(&logged, None);
					}
				});
			},
			messages::MessagesStreamEvent::ContentBlockStop { .. }
			| messages::MessagesStreamEvent::Ping => {},
			messages::MessagesStreamEvent::Error { .. } => {},
		}
	})
}
