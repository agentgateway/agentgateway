use std::collections::BTreeMap;
use std::time::Instant;

use agent_core::strng::{self, Strng};
use agent_http::Body;
use bytes::Bytes;

use crate::types::completions::typed as completions;
use crate::types::messages::typed as messages;
use crate::{AIError, StreamingUsageGuard, parse, types};

const ANTHROPIC_MIN_THINKING_BUDGET_TOKENS: u64 = 1024;

fn cap_thinking_budget_to_max_tokens(budget_tokens: u64, max_tokens: usize) -> Option<u64> {
	let max_tokens = u64::try_from(max_tokens).unwrap_or(u64::MAX);
	if budget_tokens < ANTHROPIC_MIN_THINKING_BUDGET_TOKENS
		|| max_tokens <= ANTHROPIC_MIN_THINKING_BUDGET_TOKENS
	{
		return None;
	}
	Some(budget_tokens.min(max_tokens - 1))
}

/// Client cache marks take precedence: when the request already has any, the policy adds none, so
/// it can never place a default TTL mark ahead of a longer client TTL.
pub fn apply_prompt_caching(
	req: &mut types::messages::Request,
	caching: &crate::PromptCachingConfig,
) {
	if has_cache_control(req) {
		return;
	}
	let mark = |block: Option<&mut serde_json::Value>| {
		if let Some(block) = block.and_then(serde_json::Value::as_object_mut) {
			block.insert(
				"cache_control".into(),
				serde_json::json!({"type": "ephemeral"}),
			);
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
		tool.cache_control = Some(serde_json::json!({"type": "ephemeral"}));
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

	#[test]
	fn cap_thinking_budget_enforces_anthropic_bounds() {
		assert_eq!(cap_thinking_budget_to_max_tokens(1, 4096), None);
		assert_eq!(cap_thinking_budget_to_max_tokens(1024, 1024), None);
		assert_eq!(cap_thinking_budget_to_max_tokens(1024, 1025), Some(1024));
		assert_eq!(cap_thinking_budget_to_max_tokens(8192, 4096), Some(4095));
	}

	fn apply(req: serde_json::Value, caching: &crate::PromptCachingConfig) -> serde_json::Value {
		let mut req: types::messages::Request = serde_json::from_value(req).unwrap();
		apply_prompt_caching(&mut req, caching);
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
		let completions: serde_json::Value = serde_json::from_slice(
			&from_completions::translate(&completions, Some(&caching), None).unwrap(),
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

	fn translate_completions_req(req: serde_json::Value) -> Result<serde_json::Value, AIError> {
		let req: types::completions::Request = serde_json::from_value(req).unwrap();
		let bytes = from_completions::translate(&req, None, None)?;
		Ok(serde_json::from_slice(&bytes).unwrap())
	}

	#[test]
	fn web_search_options_translates_to_anthropic_server_tool() {
		let out = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "Latest Rust release?"}],
			"tools": [{
				"type": "function",
				"function": {
					"name": "get_weather",
					"parameters": {"type": "object"}
				}
			}],
			"web_search_options": {
				"max_uses": 3,
				"allowed_domains": ["rust-lang.org", "docs.rs"],
				"user_location": {
					"type": "approximate",
					"approximate": {
						"city": "San Francisco",
						"region": "California",
						"country": "US",
						"timezone": "America/Los_Angeles"
					}
				}
			}
		}))
		.unwrap();

		let tools = out["tools"].as_array().unwrap();
		assert_eq!(tools.len(), 2);
		assert_eq!(tools[0]["name"], "get_weather");
		assert_eq!(
			tools[1],
			serde_json::json!({
				"type": "web_search_20250305",
				"name": "web_search",
				"max_uses": 3,
				"allowed_domains": ["rust-lang.org", "docs.rs"],
				"user_location": {
					"type": "approximate",
					"city": "San Francisco",
					"region": "California",
					"country": "US",
					"timezone": "America/Los_Angeles"
				}
			})
		);
	}

	#[test]
	fn web_search_options_blocked_domains_and_empty_options() {
		let empty = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "News?"}],
			"web_search_options": {}
		}))
		.unwrap();
		assert_eq!(
			empty["tools"],
			serde_json::json!([{"type": "web_search_20250305", "name": "web_search"}])
		);

		let blocked = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "News?"}],
			"tool_choice": {"type": "function", "function": {"name": "web_search"}},
			"web_search_options": {"blocked_domains": ["spam.example.com"]}
		}))
		.unwrap();
		assert_eq!(
			blocked["tools"],
			serde_json::json!([{
				"type": "web_search_20250305",
				"name": "web_search",
				"blocked_domains": ["spam.example.com"]
			}])
		);

		let disabled = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "News?"}],
			"tool_choice": "none",
			"web_search_options": {}
		}))
		.unwrap();
		assert!(disabled.get("tools").is_none());
		assert!(disabled.get("tool_choice").is_none());
	}

	#[test]
	fn web_search_options_ignores_search_context_size_and_rejects_conflicts() {
		// Standard OpenAI search_context_size is ignored with a warning rather than failing.
		let with_ctx = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "News?"}],
			"web_search_options": {"search_context_size": "high"}
		}))
		.unwrap();
		assert_eq!(
			with_ctx["tools"],
			serde_json::json!([{"type": "web_search_20250305", "name": "web_search"}])
		);

		let err = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "Hello"}],
			"web_search_options": {"allowed_domains": ["a.com"], "blocked_domains": ["b.com"]}
		}))
		.expect_err("mutually exclusive domains must fail");
		assert!(
			matches!(&err, AIError::UnsupportedConversion(msg) if msg.contains("mutually exclusive")),
			"unexpected error: {err:?}"
		);

		let collision = translate_completions_req(serde_json::json!({
			"model": "claude-sonnet-4",
			"messages": [{"role": "user", "content": "Hello"}],
			"tools": [{
				"type": "function",
				"function": {"name": "web_search", "parameters": {"type": "object"}}
			}],
			"web_search_options": {}
		}))
		.expect_err("duplicate web_search tool name must fail");
		assert!(
			matches!(&collision, AIError::UnsupportedConversion(msg) if msg.contains("web_search")),
			"unexpected error: {collision:?}"
		);
	}

	#[test]
	fn response_extracts_web_search_citations_rebases_offsets_and_skips_server_tool_use() {
		let anthropic_resp = serde_json::json!({
			"id": "msg_ws_1",
			"type": "message",
			"role": "assistant",
			"model": "claude-sonnet-4",
			"stop_reason": "end_turn",
			"stop_sequence": null,
			"usage": {"input_tokens": 10, "output_tokens": 20},
			"content": [
				{
					"type": "text",
					"text": "Searching 🔍..."
				},
				{
					"type": "server_tool_use",
					"id": "srvtoolu_1",
					"name": "web_search",
					"input": {"query": "rust 1.85"}
				},
				{
					"type": "web_search_tool_result",
					"tool_use_id": "srvtoolu_1",
					"content": [{"type": "web_search_result", "url": "https://rust-lang.org", "title": "Rust"}]
				},
				{
					"type": "text",
					"text": "Rust is fast.",
					"citations": [
						{
							"type": "web_search_result_location",
							"url": "https://rust-lang.org",
							"title": "Rust",
							"cited_text": "fast",
							"encrypted_index": "abc"
						},
						{
							"type": "char_location",
							"cited_text": "ignored",
							"document_index": 0,
							"start_char_index": 0,
							"end_char_index": 4
						}
					]
				},
				{
					"type": "text",
					"text": " Very fast!",
					"citations": [
						{
							"type": "web_search_result_location",
							"url": "https://docs.rs",
							"title": "Docs.rs",
							"cited_text": "very fast",
							"encrypted_index": "def"
						}
					]
				}
			]
		});
		let bytes = Bytes::from(serde_json::to_vec(&anthropic_resp).unwrap());
		let resp = from_completions::translate_response(&bytes).unwrap();
		let out: serde_json::Value = serde_json::from_slice(&resp.serialize().unwrap()).unwrap();

		let msg = &out["choices"][0]["message"];
		assert_eq!(msg["content"], "Searching 🔍...Rust is fast. Very fast!");
		assert!(msg.get("tool_calls").is_none());
		// "Searching 🔍..." is 14 chars (emoji is 1 char, 4 bytes).
		// "Rust is fast." is 13 chars -> [14, 27].
		// " Very fast!" is 11 chars -> [27, 38].
		assert_eq!(
			msg["annotations"],
			serde_json::json!([
				{
					"type": "url_citation",
					"url_citation": {
						"url": "https://rust-lang.org",
						"title": "Rust",
						"start_index": 14,
						"end_index": 27
					}
				},
				{
					"type": "url_citation",
					"url_citation": {
						"url": "https://docs.rs",
						"title": "Docs.rs",
						"start_index": 27,
						"end_index": 38
					}
				}
			])
		);
	}

	#[tokio::test]
	async fn stream_emits_single_annotations_chunk_and_keeps_client_tool_indices() {
		use http_body_util::BodyExt;

		let sse = concat!(
			"event: message_start\n",
			"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Intro: \"}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"server_tool_use\",\"id\":\"srvtoolu_1\",\"name\":\"web_search\",\"input\":{}}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\\\"rust\\\"}\"}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"web_search_tool_result\",\"tool_use_id\":\"srvtoolu_1\",\"content\":[]}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"citations_delta\",\"citation\":{\"type\":\"web_search_result_location\",\"url\":\"https://rust-lang.org\",\"title\":\"Rust\",\"cited_text\":\"fast\"}}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"Rust is fast.\"}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":4,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":4,\"delta\":{\"type\":\"citations_delta\",\"citation\":{\"type\":\"web_search_result_location\",\"url\":\"https://docs.rs\",\"title\":\"Docs.rs\",\"cited_text\":\"safe\"}}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":4,\"delta\":{\"type\":\"text_delta\",\"text\":\" And safe.\"}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":4}\n\n",
			"event: content_block_start\n",
			"data: {\"type\":\"content_block_start\",\"index\":5,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_client\",\"name\":\"get_weather\",\"input\":{}}}\n\n",
			"event: content_block_delta\n",
			"data: {\"type\":\"content_block_delta\",\"index\":5,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\\\"NYC\\\"}\"}}\n\n",
			"event: content_block_stop\n",
			"data: {\"type\":\"content_block_stop\",\"index\":5}\n\n",
			"event: message_delta\n",
			"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":12}}\n\n",
			"event: message_stop\n",
			"data: {\"type\":\"message_stop\"}\n\n",
		);

		struct NoopReporter;
		impl crate::StreamingUsageReporter for NoopReporter {
			fn update(&self, _f: &mut dyn FnMut(&mut crate::LLMInfo)) {}
			fn report_usage(&mut self) {}
		}

		let log = StreamingUsageGuard::new(Box::new(NoopReporter));
		let body = from_completions::translate_stream(
			Body::from(sse),
			1024 * 1024,
			log,
			crate::LogContentFields::default(),
		);
		let raw = body.collect().await.unwrap().to_bytes();
		let text = String::from_utf8(raw.to_vec()).unwrap();
		let chunks: Vec<serde_json::Value> = text
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter(|data| *data != "[DONE]")
			.map(|data| serde_json::from_str(data).unwrap())
			.collect();

		// Only the client tool_use should be emitted, starting at index 0.
		let tool_call_chunks: Vec<&serde_json::Value> = chunks
			.iter()
			.filter(|c| c["choices"][0]["delta"].get("tool_calls").is_some())
			.collect();
		assert_eq!(tool_call_chunks.len(), 2);
		assert_eq!(
			tool_call_chunks[0]["choices"][0]["delta"]["tool_calls"][0]["index"],
			0
		);
		assert_eq!(
			tool_call_chunks[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
			"get_weather"
		);

		// All citations across both cited blocks are emitted in a single chunk on MessageDelta.
		let annotation_chunks: Vec<&serde_json::Value> = chunks
			.iter()
			.filter(|c| c["choices"][0]["delta"].get("annotations").is_some())
			.collect();
		assert_eq!(annotation_chunks.len(), 1);
		assert_eq!(
			annotation_chunks[0]["choices"][0]["finish_reason"],
			"tool_calls"
		);
		// "Intro: " = 7 chars; "Rust is fast." = 13 chars -> [7, 20]; " And safe." = 10 chars -> [20, 30].
		assert_eq!(
			annotation_chunks[0]["choices"][0]["delta"]["annotations"],
			serde_json::json!([
				{
					"type": "url_citation",
					"url_citation": {
						"url": "https://rust-lang.org",
						"title": "Rust",
						"start_index": 7,
						"end_index": 20
					}
				},
				{
					"type": "url_citation",
					"url_citation": {
						"url": "https://docs.rs",
						"title": "Docs.rs",
						"start_index": 20,
						"end_index": 30
					}
				}
			])
		);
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

pub mod from_completions {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;

	use crate::conversion::ToolCallSource;
	use crate::conversion::completions::parse_data_url;
	use crate::types::ResponseType;
	use crate::types::completions::typed as completions;
	use crate::types::completions::typed::UsagePromptDetails;
	use crate::types::messages::typed as messages;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	const ANTHROPIC_WEB_SEARCH_TOOL_TYPE: &str = "web_search_20250305";
	const ANTHROPIC_WEB_SEARCH_TOOL_NAME: &str = "web_search";

	fn build_web_search_tool(
		opts: &completions::WebSearchOptions,
		existing_tools: &[messages::Tool],
	) -> Result<messages::Tool, AIError> {
		if existing_tools
			.iter()
			.any(|t| t.name() == ANTHROPIC_WEB_SEARCH_TOOL_NAME)
		{
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"tools already contains a function named 'web_search', which conflicts with web_search_options"
			)));
		}
		if opts.search_context_size.is_some() {
			tracing::warn!(
				"web_search_options.search_context_size is not supported by Anthropic web search; ignoring"
			);
		}
		let allowed = opts.allowed_domains.as_deref().filter(|d| !d.is_empty());
		let blocked = opts.blocked_domains.as_deref().filter(|d| !d.is_empty());
		if allowed.is_some() && blocked.is_some() {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"web_search_options.allowed_domains and blocked_domains are mutually exclusive for Anthropic web search"
			)));
		}

		let mut extra = HashMap::new();
		if let Some(max_uses) = opts.max_uses {
			extra.insert("max_uses".to_string(), serde_json::json!(max_uses));
		}
		if let Some(domains) = allowed {
			extra.insert("allowed_domains".to_string(), serde_json::json!(domains));
		}
		if let Some(domains) = blocked {
			extra.insert("blocked_domains".to_string(), serde_json::json!(domains));
		}
		if let Some(loc) = &opts.user_location
			&& let Ok(serde_json::Value::Object(mut user_loc)) = serde_json::to_value(&loc.approximate)
		{
			user_loc.insert(
				"type".to_string(),
				serde_json::Value::String("approximate".to_string()),
			);
			extra.insert(
				"user_location".to_string(),
				serde_json::Value::Object(user_loc),
			);
		}

		Ok(messages::Tool::Server(messages::ServerTool {
			tool_type: ANTHROPIC_WEB_SEARCH_TOOL_TYPE.to_string(),
			name: ANTHROPIC_WEB_SEARCH_TOOL_NAME.to_string(),
			cache_control: None,
			extra,
		}))
	}

	fn extract_anthropic_url_citations(
		citations: &[serde_json::Value],
		block_start: usize,
		block_end: usize,
	) -> Vec<completions::Annotation> {
		if block_start >= block_end {
			return Vec::new();
		}
		let start_index = u32::try_from(block_start).unwrap_or(u32::MAX);
		let end_index = u32::try_from(block_end).unwrap_or(u32::MAX);
		citations
			.iter()
			.filter(|c| {
				c.get("type").and_then(serde_json::Value::as_str) == Some("web_search_result_location")
			})
			.filter_map(|c| {
				let url = c
					.get("url")
					.and_then(serde_json::Value::as_str)
					.filter(|u| !u.is_empty())?;
				let title = c
					.get("title")
					.and_then(serde_json::Value::as_str)
					.unwrap_or_default()
					.to_string();
				Some(completions::Annotation::UrlCitation {
					url_citation: completions::UrlCitation {
						url: url.to_string(),
						title,
						start_index,
						end_index,
					},
				})
			})
			.collect()
	}

	fn cache_control(
		breakpoint: &Option<completions::PromptCacheBreakpointParam>,
	) -> Option<messages::CacheControlEphemeral> {
		breakpoint
			.as_ref()
			.map(|_| messages::CacheControlEphemeral::Ephemeral { ttl: None })
	}

	fn user_content_to_messages(
		content: &completions::RequestUserMessageContent,
	) -> Result<Vec<messages::ContentBlock>, AIError> {
		let mut out = Vec::new();
		match content {
			completions::RequestUserMessageContent::Text(text) => {
				if !text.trim().is_empty() {
					out.push(messages::ContentBlock::text(text.clone()));
				}
			},
			completions::RequestUserMessageContent::Array(parts) => {
				for part in parts {
					match part {
						completions::RequestUserMessageContentPart::Text(text) => {
							if !text.text.trim().is_empty() {
								out.push(messages::ContentBlock::Text(messages::ContentTextBlock {
									text: text.text.clone(),
									citations: None,
									cache_control: cache_control(&text.prompt_cache_breakpoint),
								}));
							}
						},
						completions::RequestUserMessageContentPart::ImageUrl(image) => {
							let source = if let Some((media_type, data)) = parse_data_url(&image.image_url.url) {
								serde_json::json!({
									"type": "base64",
									"media_type": media_type,
									"data": data
								})
							} else {
								serde_json::json!({
									"type": "url",
									"url": image.image_url.url
								})
							};
							out.push(messages::ContentBlock::Image(messages::ContentImageBlock {
								source,
								cache_control: cache_control(&image.prompt_cache_breakpoint),
							}));
						},
						completions::RequestUserMessageContentPart::File(file) => {
							let file_data = file.file.file_data.as_deref().unwrap_or_default();
							let Some((media_type, data)) = parse_data_url(file_data) else {
								if let Some(file_id) = file.file.file_id.as_deref() {
									return Err(AIError::UnsupportedConversion(strng::new(format!(
										"anthropic path cannot resolve OpenAI file_id ({file_id}); send file.file_data as an inline data: URI"
									))));
								}
								return Err(AIError::UnsupportedConversion(strng::literal!(
									"file content part requires file.file_data as an inline base64 data: URI"
								)));
							};
							out.push(messages::ContentBlock::Document(
								messages::ContentDocumentBlock {
									source: serde_json::json!({
										"type": "base64",
										"media_type": media_type,
										"data": data
									}),
									cache_control: cache_control(&file.prompt_cache_breakpoint),
									citations: None,
									context: None,
									title: file.file.filename.clone(),
								},
							));
						},
						completions::RequestUserMessageContentPart::InputAudio(_) => {},
					}
				}
			},
		}
		Ok(out)
	}

	fn assistant_content_to_messages(
		msg: &completions::RequestAssistantMessage,
	) -> Vec<messages::ContentBlock> {
		let mut out = Vec::new();
		// An earlier thinking block is replayed ahead of the turn's text and tool calls, as the
		// provider requires, and only with the signature it was issued with: an unsigned block is
		// rejected.
		if let Some(signature) = msg.reasoning_signature.as_deref().filter(|s| !s.is_empty()) {
			out.push(messages::ContentBlock::Thinking {
				thinking: msg.reasoning_content.clone().unwrap_or_default(),
				signature: signature.to_string(),
			});
		}
		if let Some(content) = &msg.content {
			match content {
				completions::RequestAssistantMessageContent::Text(text) => {
					if !text.trim().is_empty() {
						out.push(messages::ContentBlock::text(text.clone()));
					}
				},
				completions::RequestAssistantMessageContent::Array(parts) => {
					for part in parts {
						match part {
							completions::RequestAssistantMessageContentPart::Text(text) => {
								if !text.text.trim().is_empty() {
									out.push(messages::ContentBlock::Text(messages::ContentTextBlock {
										text: text.text.clone(),
										citations: None,
										cache_control: cache_control(&text.prompt_cache_breakpoint),
									}));
								}
							},
							completions::RequestAssistantMessageContentPart::Refusal(refusal) => {
								if !refusal.refusal.trim().is_empty() {
									out.push(messages::ContentBlock::text(refusal.refusal.clone()));
								}
							},
						}
					}
				},
			}
		}
		if let Some(refusal) = &msg.refusal
			&& !refusal.trim().is_empty()
		{
			out.push(messages::ContentBlock::text(refusal.clone()));
		}
		if let Some(tool_calls) = &msg.tool_calls {
			for tool_call in tool_calls {
				match tool_call {
					completions::MessageToolCalls::Function(call) => {
						let input = crate::conversion::tool_arguments_to_input(&call.function.arguments);
						out.push(messages::ContentBlock::ToolUse {
							id: call.id.clone(),
							name: call.function.name.clone(),
							input,
							cache_control: None,
						});
					},
					completions::MessageToolCalls::Custom(call) => {
						let input = crate::conversion::tool_arguments_to_input(&call.custom.input);
						out.push(messages::ContentBlock::ToolUse {
							id: call.id.clone(),
							name: call.custom.name.clone(),
							input,
							cache_control: None,
						});
					},
				}
			}
		}
		out
	}

	fn tool_content_to_messages(
		content: &completions::RequestToolMessageContent,
	) -> messages::ToolResultContent {
		match content {
			completions::RequestToolMessageContent::Text(text) => {
				messages::ToolResultContent::Text(text.clone())
			},
			completions::RequestToolMessageContent::Array(parts) => {
				let parts = parts
					.iter()
					.map(|part| match part {
						completions::RequestToolMessageContentPart::Text(text) => {
							messages::ToolResultContentPart::Text {
								text: text.text.clone(),
								citations: None,
								cache_control: cache_control(&text.prompt_cache_breakpoint),
							}
						},
					})
					.collect();
				messages::ToolResultContent::Array(parts)
			},
		}
	}

	/// translate an OpenAI completions request to an anthropic messages request
	pub fn translate(
		req: &types::completions::Request,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<Vec<u8>, AIError> {
		let typed = json::convert::<_, completions::Request>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Completions, err))?;
		let model_id = typed.model.clone().unwrap_or_default();
		let mut xlated = translate_internal(typed, model_id, catalog)?;
		if let Some(caching) = prompt_caching {
			apply_prompt_caching(&mut xlated, caching);
		}
		serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)
	}

	fn apply_prompt_caching(req: &mut messages::Request, caching: &crate::PromptCachingConfig) {
		if has_cache_control(req) {
			return;
		}
		let mark = || Some(messages::CacheControlEphemeral::Ephemeral { ttl: None });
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

	fn has_cache_control(req: &mut messages::Request) -> bool {
		let system = matches!(&req.system, Some(messages::SystemPrompt::Blocks(blocks))
			if blocks.iter().any(|messages::SystemContentBlock::Text { cache_control, .. }| cache_control.is_some()));
		let content = req
			.messages
			.iter_mut()
			.flat_map(|message| &mut message.content)
			.any(|block| {
				// Tool results translated from Completions only hold text parts.
				let nested = matches!(block, messages::ContentBlock::ToolResult {
					content: messages::ToolResultContent::Array(parts),
					..
				} if parts.iter().any(|part| matches!(part, messages::ToolResultContentPart::Text {
					cache_control: Some(_),
					..
				})));
				nested || content_cache_control(block).is_some_and(|c| c.is_some())
			});
		let tools = req
			.tools
			.iter()
			.flatten()
			.any(|tool| tool.cache_control().is_some());
		system || content || tools
	}

	fn content_cache_control(
		block: &mut messages::ContentBlock,
	) -> Option<&mut Option<messages::CacheControlEphemeral>> {
		match block {
			messages::ContentBlock::Text(messages::ContentTextBlock { cache_control, .. })
			| messages::ContentBlock::Image(messages::ContentImageBlock { cache_control, .. })
			| messages::ContentBlock::Document(messages::ContentDocumentBlock {
				cache_control, ..
			})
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

	fn translate_internal(
		req: completions::Request,
		model_id: String,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<messages::Request, AIError> {
		let max_tokens = req.max_tokens();
		let stop_sequences = req.stop_sequence();
		let mut system_blocks = Vec::new();
		for message in &req.messages {
			match message {
				completions::RequestMessage::System(message) => match &message.content {
					completions::RequestSystemMessageContent::Text(text) => {
						if !text.trim().is_empty() {
							system_blocks.push(messages::SystemContentBlock::Text {
								text: text.clone(),
								cache_control: None,
							});
						}
					},
					completions::RequestSystemMessageContent::Array(parts) => {
						for part in parts {
							let completions::RequestSystemMessageContentPart::Text(text) = part;
							if !text.text.trim().is_empty() {
								system_blocks.push(messages::SystemContentBlock::Text {
									text: text.text.clone(),
									cache_control: cache_control(&text.prompt_cache_breakpoint),
								});
							}
						}
					},
				},
				completions::RequestMessage::Developer(message) => match &message.content {
					completions::RequestDeveloperMessageContent::Text(text) => {
						if !text.trim().is_empty() {
							system_blocks.push(messages::SystemContentBlock::Text {
								text: text.clone(),
								cache_control: None,
							});
						}
					},
					completions::RequestDeveloperMessageContent::Array(parts) => {
						for part in parts {
							let completions::RequestDeveloperMessageContentPart::Text(text) = part;
							if !text.text.trim().is_empty() {
								system_blocks.push(messages::SystemContentBlock::Text {
									text: text.text.clone(),
									cache_control: cache_control(&text.prompt_cache_breakpoint),
								});
							}
						}
					},
				},
				_ => {},
			}
		}
		let system = if system_blocks.is_empty() {
			None
		} else if system_blocks.iter().any(|block| match block {
			messages::SystemContentBlock::Text { cache_control, .. } => cache_control.is_some(),
		}) {
			Some(messages::SystemPrompt::Blocks(system_blocks))
		} else {
			Some(messages::SystemPrompt::Text(
				system_blocks
					.into_iter()
					.map(|block| match block {
						messages::SystemContentBlock::Text { text, .. } => text,
					})
					.collect::<Vec<_>>()
					.join("\n"),
			))
		};

		// Convert messages to Anthropic format
		let messages = req
			.messages
			.iter()
			.filter_map(|msg| {
				let (role, content) = match msg {
					completions::RequestMessage::System(_) | completions::RequestMessage::Developer(_) => {
						return None;
					},
					completions::RequestMessage::User(user) => {
						match user_content_to_messages(&user.content) {
							Ok(content) => (messages::Role::User, content),
							Err(err) => return Some(Err(err)),
						}
					},
					completions::RequestMessage::Assistant(assistant) => (
						messages::Role::Assistant,
						assistant_content_to_messages(assistant),
					),
					completions::RequestMessage::Tool(tool) => (
						messages::Role::User,
						vec![messages::ContentBlock::ToolResult {
							tool_use_id: tool.tool_call_id.clone(),
							content: tool_content_to_messages(&tool.content),
							cache_control: None,
							is_error: None,
						}],
					),
					completions::RequestMessage::Function(function) => {
						let mut blocks = Vec::new();
						if let Some(text) = &function.content
							&& !text.trim().is_empty()
						{
							blocks.push(messages::ContentBlock::text(text.clone()));
						}
						(messages::Role::User, blocks)
					},
				};
				if content.is_empty() {
					None
				} else {
					Some(Ok(messages::Message { role, content }))
				}
			})
			.collect::<Result<Vec<_>, _>>()?;

		let mut mapped_tools: Vec<messages::Tool> = req
			.tools
			.as_ref()
			.into_iter()
			.flatten()
			.filter_map(|tool| match tool {
				completions::Tool::Function(function_tool) => {
					Some(messages::Tool::Custom(messages::CustomTool {
						name: function_tool.function.name.clone(),
						strict: None,
						description: function_tool.function.description.clone(),
						input_schema: function_tool
							.function
							.parameters
							.clone()
							.unwrap_or_default(),
						cache_control: None,
					}))
				},
				_ => None,
			})
			.collect();
		let tool_choice_is_none = matches!(
			req.tool_choice,
			Some(completions::ToolChoiceOption::Mode(
				completions::ToolChoiceOptions::None
			))
		);
		if !tool_choice_is_none && let Some(web_search_options) = &req.web_search_options {
			mapped_tools.push(build_web_search_tool(web_search_options, &mapped_tools)?);
		}
		let tools = (req.tools.is_some() || !mapped_tools.is_empty()).then_some(mapped_tools);
		let metadata = req.user.map(|user| messages::Metadata {
			fields: HashMap::from([("user_id".to_string(), user)]),
		});

		let disable_parallel_tool_use = req.parallel_tool_calls.map(|p| !p);
		let has_tools = tools.as_ref().is_some_and(|tools| !tools.is_empty());
		let tool_choice = match req.tool_choice {
			Some(completions::ToolChoiceOption::Function(completions::NamedToolChoice { function })) => {
				Some(messages::ToolChoice::Tool {
					name: function.name,
					disable_parallel_tool_use,
				})
			},
			Some(completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Auto)) => {
				Some(messages::ToolChoice::Auto {
					disable_parallel_tool_use,
				})
			},
			Some(completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Required)) => {
				Some(messages::ToolChoice::Any {
					disable_parallel_tool_use,
				})
			},
			Some(completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::None)) => {
				if !has_tools && req.web_search_options.is_some() {
					None
				} else {
					Some(messages::ToolChoice::None {})
				}
			},
			None if disable_parallel_tool_use.is_some() && has_tools => {
				Some(messages::ToolChoice::Auto {
					disable_parallel_tool_use,
				})
			},
			_ => None,
		};
		let capabilities = crate::model_catalog::anthropic_thinking_capabilities(&model_id, catalog);
		let explicit_budget = req.vendor_extensions.thinking_budget_tokens;
		let effort = req
			.reasoning_effort
			.as_ref()
			.and_then(crate::types::anthropic_effort_for_reasoning_effort);
		let (thinking, effort) = if let Some(budget_tokens) = explicit_budget
			&& capabilities.legacy
		{
			(
				super::cap_thinking_budget_to_max_tokens(budget_tokens, max_tokens).map(|budget_tokens| {
					messages::ThinkingInput::Enabled {
						budget_tokens,
						display: None,
					}
				}),
				None,
			)
		} else if (explicit_budget.is_some() || effort.is_some()) && capabilities.adaptive {
			(
				Some(messages::ThinkingInput::Adaptive { display: None }),
				Some(effort.unwrap_or(messages::ThinkingEffort::High)),
			)
		} else {
			let budget_tokens =
				explicit_budget.or_else(|| effort.map(crate::types::thinking_budget_for_anthropic_effort));
			(
				budget_tokens
					.and_then(|budget_tokens| {
						super::cap_thinking_budget_to_max_tokens(budget_tokens, max_tokens)
					})
					.map(|budget_tokens| messages::ThinkingInput::Enabled {
						budget_tokens,
						display: None,
					}),
				None,
			)
		};

		let response_format = match req.response_format {
			Some(completions::ResponseFormat::JsonSchema { json_schema }) => {
				Some(messages::OutputFormat::JsonSchema {
					schema: json_schema.schema,
				})
			},
			Some(completions::ResponseFormat::JsonObject) => Some(messages::OutputFormat::JsonSchema {
				schema: serde_json::json!({
					"type": "object",
					"additionalProperties": true
				}),
			}),
			Some(completions::ResponseFormat::Text) | None => None,
		};
		let output_config = if response_format.is_some() || effort.is_some() {
			Some(messages::OutputConfig {
				effort,
				format: response_format,
			})
		} else {
			None
		};
		Ok(messages::Request {
			messages,
			system,
			model: model_id,
			max_tokens,
			stop_sequences,
			stream: req.stream.unwrap_or(false),
			temperature: req.temperature,
			top_p: req.top_p,
			top_k: None, // OpenAI doesn't have top_k
			tools,
			tool_choice,
			metadata,
			thinking,
			output_config,
			cache_control: None,
		})
	}

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<messages::MessagesResponse>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let usage = resp.usage.accounting();
		let provider_usage = Some(super::super::ProviderUsage {
			input_tokens: usage.input_tokens,
			total_tokens: usage.input_tokens.saturating_add(usage.output_tokens),
			cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
			usage_lines: crate::types::messages::usage_lines(&resp.usage.iterations),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons =
			types::finish_reasons([resp.stop_reason.as_ref().and_then(types::serialize_str)]);
		let openai = translate_response_internal(resp);
		let passthrough = json::convert::<_, types::completions::Response>(&openai)
			.map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	fn translate_response_internal(resp: messages::MessagesResponse) -> completions::Response {
		let accounting = resp.usage.accounting();
		// Convert Anthropic content blocks to OpenAI message content
		let mut tool_calls: Vec<completions::MessageToolCalls> = Vec::new();
		let mut annotations: Vec<completions::Annotation> = Vec::new();
		let mut content = None;
		let mut char_offset = 0usize;
		let mut reasoning_content: Option<String> = None;
		let mut reasoning_signatures = Vec::new();
		for block in resp.content {
			match block {
				messages::ContentBlock::Text(messages::ContentTextBlock {
					text, citations, ..
				}) => {
					// A message may contain multiple text blocks (e.g. text split around
					// citations); concatenate them into the single OpenAI `content` field and
					// rebase each block's citations onto the concatenated string.
					let block_start = char_offset;
					let block_end = block_start + text.chars().count();
					char_offset = block_end;
					content.get_or_insert_with(String::new).push_str(&text);
					if let Some(serde_json::Value::Array(items)) = citations {
						annotations.extend(extract_anthropic_url_citations(
							&items,
							block_start,
							block_end,
						));
					}
				},
				messages::ContentBlock::ToolUse {
					id, name, input, ..
				} => {
					let Some(args) = serde_json::to_string(&input).ok() else {
						continue;
					};
					tool_calls.push(completions::MessageToolCalls::Function(
						completions::MessageToolCall {
							id: id.clone(),
							function: completions::FunctionCall {
								name: name.clone(),
								arguments: args,
							},
							..Default::default()
						},
					));
				},
				// Server-executed tools (e.g. web_search) run upstream and must not be
				// emitted as client-side function `tool_calls`.
				messages::ContentBlock::ServerToolUse { .. } => continue,
				messages::ContentBlock::ToolResult { .. } => {
					// Should be on the request path, not the response path
					continue;
				},
				// Chat Completions carries one reasoning text, so several blocks are joined. The signature
				// attests to one block and only survives a response with exactly one.
				messages::ContentBlock::Thinking {
					thinking,
					signature,
				} => {
					match reasoning_content.as_mut() {
						Some(text) => {
							text.push_str("\n\n");
							text.push_str(&thinking);
						},
						None => reasoning_content = Some(thinking),
					}
					reasoning_signatures.push(signature);
				},
				messages::ContentBlock::RedactedThinking { .. } => {},

				// not currently supported
				messages::ContentBlock::Image { .. } => continue,
				messages::ContentBlock::Document(_) => continue,
				messages::ContentBlock::SearchResult(_) => continue,
				messages::ContentBlock::WebSearchToolResult { .. } => continue,
				messages::ContentBlock::Unknown => continue,
			}
		}
		let tool_calls = (!tool_calls.is_empty()).then_some(tool_calls);
		let annotations = (!annotations.is_empty()).then_some(annotations);
		let message = completions::ResponseMessage {
			content,
			tool_calls,
			annotations,
			reasoning_content,
			reasoning_signature: match reasoning_signatures.as_slice() {
				[signature] if !signature.is_empty() => Some(signature.clone()),
				_ => None,
			},
			..completions::ResponseMessage::assistant()
		};
		let finish_reason = resp.stop_reason.as_ref().map(super::translate_stop_reason);
		// Only one choice for anthropic
		let choice = completions::ChatChoice {
			rest: Default::default(),
			index: 0,
			message,
			finish_reason,
			logprobs: None,
		};

		let choices = vec![choice];
		// Convert usage from Anthropic format to OpenAI format
		let input_tokens = accounting
			.input_tokens
			.saturating_add(accounting.cache_read_input_tokens.unwrap_or_default())
			.saturating_add(accounting.cache_creation_input_tokens.unwrap_or_default());
		let usage = completions::Usage {
			prompt_tokens: input_tokens as u32,
			completion_tokens: accounting.output_tokens as u32,
			total_tokens: input_tokens.saturating_add(accounting.output_tokens) as u32,
			cache_read_input_tokens: accounting.cache_read_input_tokens,
			prompt_tokens_details: UsagePromptDetails::from_cache_tokens(
				accounting.cache_read_input_tokens,
				accounting.cache_creation_input_tokens,
			),
			cache_creation_input_tokens: accounting.cache_creation_input_tokens,
			..Default::default()
		};

		completions::Response {
			id: resp.id,
			object: "chat.completion".to_string(),
			// No date in anthropic response so just call it "now"
			created: chrono::Utc::now().timestamp() as u32,
			model: resp.model,
			choices,
			usage: Some(usage),
			service_tier: resp.usage.service_tier,
			system_fingerprint: None,
		}
	}

	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		let res = serde_json::from_slice::<messages::MessagesErrorResponse>(bytes).ok();
		let m = completions::ChatCompletionErrorResponse {
			event_id: None,
			error: completions::ChatCompletionError {
				r#type: Some("invalid_request_error".to_string()),
				message: res
					.map(|res| res.error.message)
					.unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
				param: None,
				code: None,
				event_id: None,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}

	// Same shape as OpenAI's mid-stream error, which the SDKs raise on.
	fn stream_error(error: messages::MessagesError) -> async_openai::error::WrappedError {
		// Anthropic error type → OpenAI type and code.
		let (r#type, code) = match error.r#type.as_str() {
			"rate_limit_error" => ("rate_limit_error", Some("rate_limit_exceeded")),
			"overloaded_error" => ("server_error", Some("server_is_overloaded")),
			"billing_error" => ("insufficient_quota", Some("insufficient_quota")),
			"api_error" => ("server_error", None),
			other => (other, None),
		};
		async_openai::error::WrappedError {
			error: async_openai::error::ApiError {
				message: error.message,
				r#type: Some(r#type.to_string()),
				param: None,
				code: code.map(str::to_string),
				misalignment: None,
			},
		}
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		/// An ongoing `tool_use` block. `emitted_arguments` tracks whether we have put any argument
		/// text on the wire yet, so `content_block_stop` can synthesize `{}` when Anthropic
		/// streamed nothing at all.
		struct OngoingToolCall {
			tool_index: u32,
			emitted_arguments: bool,
		}

		struct TextBlockCitations {
			start_char_offset: usize,
			char_len: usize,
			raw_citations: Vec<serde_json::Value>,
		}

		impl TextBlockCitations {
			fn new(start_char_offset: usize) -> Self {
				Self {
					start_char_offset,
					char_len: 0,
					raw_citations: Vec::new(),
				}
			}

			fn into_annotations(self) -> Vec<completions::Annotation> {
				if self.raw_citations.is_empty() {
					return Vec::new();
				}
				extract_anthropic_url_citations(
					&self.raw_citations,
					self.start_char_offset,
					self.start_char_offset + self.char_len,
				)
			}
		}

		let mut message_id = None;
		let mut model = String::new();
		// Anthropic states the role once in `message_start`, but the OpenAI chunk has no top-level
		// role field — it belongs on `choices[].delta`, so hold it until there is a chunk for it.
		let mut pending_role = None;
		let mut service_tier = None;
		let mut usage_acc = crate::types::messages::AccountingUsage::default();
		let created = chrono::Utc::now().timestamp() as u32;
		// let mut finish_reason = None;
		let mut saw_token = false;
		let mut last_token_at: Option<Instant> = None;
		let mut next_tool_index = 0u32;
		let mut ongoing_tool_calls: HashMap<usize, OngoingToolCall> = HashMap::new();
		let mut total_text_chars = 0usize;
		let mut active_text_blocks: std::collections::BTreeMap<usize, TextBlockCitations> =
			std::collections::BTreeMap::new();
		// Buffer citations across all text blocks and emit them once on `MessageDelta`:
		// OpenAI Chat streaming SDKs (e.g. openai-python) cannot merge multiple unindexed
		// `delta.annotations` arrays across chunks.
		let mut pending_annotations: Vec<completions::Annotation> = Vec::new();
		let mut completion = log_content.completion.then(String::new);
		let mut tool_calls = super::StreamingToolCalls::new(log_content.tool_calls);

		// https://docs.anthropic.com/en/docs/build-with-claude/streaming
		let body = parse::sse::json_transform::<
			messages::MessagesStreamEvent,
			completions::ChatStreamEvent,
		>(b, buffer_limit, move |f| {
			let mut mk = |mut choices: Vec<completions::ChatChoiceStream>,
			              usage: Option<completions::Usage>| {
				if let Some(first) = choices.first_mut() {
					first.delta.role = pending_role.take();
				}
				Some(completions::ChatStreamEvent::Chunk(
					completions::StreamResponse {
						id: message_id.clone().unwrap_or_else(|| "unknown".to_string()),
						model: model.clone(),
						object: "chat.completion.chunk".to_string(),
						system_fingerprint: None,
						service_tier: service_tier.clone(),
						created,
						choices,
						usage,
					},
				))
			};
			// ignore errors... what else can we do?
			let f = f.ok()?;

			// Extract info we need
			match f {
				messages::MessagesStreamEvent::MessageStart { message } => {
					usage_acc = message.usage.accounting();
					message_id = Some(message.id);
					pending_role = Some(match message.role {
						messages::Role::Assistant => completions::Role::Assistant,
						messages::Role::User => completions::Role::User,
						messages::Role::System => completions::Role::System,
					});
					model = message.model.clone();
					service_tier = message.usage.service_tier.clone();
					log.update(|r| {
						usage_acc.apply(&mut r.response);
						r.response.service_tier = crate::types::messages::served_tier(
							message.usage.service_tier.as_deref(),
							message.usage.speed.as_deref(),
						);
						r.response.provider_model = Some(strng::new(&message.model));
						r.response.response_id = message_id.as_deref().map(strng::new);
					});
					// no need to respond with anything yet
					None
				},

				messages::MessagesStreamEvent::ContentBlockStart {
					index,
					content_block,
				} => match content_block {
					messages::ContentBlock::Text(text_block) => {
						let mut state = TextBlockCitations::new(total_text_chars);
						if let Some(serde_json::Value::Array(items)) = text_block.citations {
							state.raw_citations.extend(items);
						}
						active_text_blocks.insert(index, state);
						None
					},
					messages::ContentBlock::ToolUse {
						id, name, input, ..
					} => {
						let tool_index = next_tool_index;
						next_tool_index += 1;
						tool_calls.start(index, id.as_str(), name.as_str(), &input);
						// `input` is always `{}` here: the payload arrives as `input_json_delta`s.
						ongoing_tool_calls.insert(
							index,
							OngoingToolCall {
								tool_index,
								emitted_arguments: false,
							},
						);

						let choice = completions::ChatChoiceStream::with_delta(
							completions::StreamResponseDelta::with_tool_calls(vec![
								completions::ChatCompletionMessageToolCallChunk {
									index: tool_index,
									id: Some(id),
									r#type: Some(completions::FunctionType::Function),
									function: Some(completions::FunctionCallStream {
										name: Some(name),
										arguments: None,
									}),
									extra_content: None,
								},
							]),
						);
						mk(vec![choice], None)
					},
					messages::ContentBlock::ServerToolUse {
						id, name, input, ..
					} => {
						tool_calls.start(index, id.as_str(), name.as_str(), &input);
						None
					},
					_ => None,
				},
				messages::MessagesStreamEvent::ContentBlockDelta { delta, index } => {
					let now = Instant::now();
					if !saw_token {
						saw_token = true;
						last_token_at = Some(now);
						log.update(|r| {
							r.response.first_token = Some(now);
						});
					} else if let Some(prev) = last_token_at.replace(now) {
						let gap = now.duration_since(prev);
						log.update(|r| r.response.inter_chunk_latencies.record(gap));
					}
					let mut dr = completions::StreamResponseDelta::default();
					let mut emit_chunk = true;
					match delta {
						messages::ContentBlockDelta::TextDelta { text } => {
							let chars = text.chars().count();
							let entry = active_text_blocks
								.entry(index)
								.or_insert_with(|| TextBlockCitations::new(total_text_chars));
							entry.char_len += chars;
							total_text_chars += chars;
							if let Some(completion) = completion.as_mut() {
								completion.push_str(&text);
							}
							dr.content = Some(text);
						},
						messages::ContentBlockDelta::ThinkingDelta { thinking } => {
							dr.reasoning_content = Some(thinking)
						},
						messages::ContentBlockDelta::InputJsonDelta { partial_json } => {
							tool_calls.append_arguments(index, &partial_json);
							match ongoing_tool_calls.get_mut(&index) {
								Some(_) if partial_json.is_empty() => emit_chunk = false,
								Some(ongoing) => {
									ongoing.emitted_arguments = true;
									dr.tool_calls = Some(vec![completions::ChatCompletionMessageToolCallChunk {
										index: ongoing.tool_index,
										id: None,
										r#type: None,
										function: Some(completions::FunctionCallStream {
											name: None,
											arguments: Some(partial_json),
										}),
										extra_content: None,
									}]);
								},
								None => emit_chunk = false,
							}
						},
						messages::ContentBlockDelta::SignatureDelta { signature } => {
							dr.reasoning_signature = Some(signature)
						},
						messages::ContentBlockDelta::CitationsDelta {
							citation,
							citations,
						} => {
							let entry = active_text_blocks
								.entry(index)
								.or_insert_with(|| TextBlockCitations::new(total_text_chars));
							entry
								.raw_citations
								.extend(citation.into_iter().chain(citations));
							emit_chunk = false;
						},
					};
					if emit_chunk {
						let choice = completions::ChatChoiceStream::with_delta(dr);
						mk(vec![choice], None)
					} else {
						None
					}
				},
				messages::MessagesStreamEvent::MessageDelta { usage, delta } => {
					usage_acc = usage.accumulate(usage_acc);
					let finish_reason = delta.stop_reason.as_ref().map(super::translate_stop_reason);
					let log_finish_reason = delta
						.stop_reason
						.as_ref()
						.and_then(crate::types::serialize_str);
					log.update(|r| {
						usage_acc.apply(&mut r.response);
						if !usage.iterations.is_empty() {
							r.response.usage_lines = crate::types::messages::usage_lines(&usage.iterations);
						}
						if let Some(completion) = completion.take() {
							r.response.completion = Some(vec![completion]);
						}
						if let Some(reason) = &log_finish_reason {
							r.response.set_finish_reason(0, reason.clone());
						}
						r.response.output_messages = tool_calls.take_output_messages(log_finish_reason.clone());
					});
					for (_, block) in std::mem::take(&mut active_text_blocks) {
						pending_annotations.extend(block.into_annotations());
					}
					let annotations =
						(!pending_annotations.is_empty()).then(|| std::mem::take(&mut pending_annotations));
					let choices = match (finish_reason, annotations) {
						(Some(finish_reason), annotations) => vec![completions::ChatChoiceStream {
							delta: completions::StreamResponseDelta {
								annotations,
								..Default::default()
							},
							finish_reason: Some(finish_reason),
							..Default::default()
						}],
						(None, Some(annotations)) => {
							vec![completions::ChatChoiceStream::with_delta(
								completions::StreamResponseDelta {
									annotations: Some(annotations),
									..Default::default()
								},
							)]
						},
						(None, None) => Vec::new(),
					};
					let cache_read_input_tokens = usage_acc.cache_read_input_tokens;
					let cache_creation_input_tokens = usage_acc.cache_creation_input_tokens;
					let prompt_tokens = usage_acc
						.input_tokens
						.saturating_add(cache_read_input_tokens.unwrap_or_default())
						.saturating_add(cache_creation_input_tokens.unwrap_or_default());
					let output_tokens = usage_acc.output_tokens;
					mk(
						choices,
						Some(completions::Usage {
							prompt_tokens: prompt_tokens as u32,
							completion_tokens: output_tokens as u32,
							total_tokens: prompt_tokens.saturating_add(output_tokens) as u32,
							cache_read_input_tokens,
							prompt_tokens_details: UsagePromptDetails::from_cache_tokens(
								cache_read_input_tokens,
								cache_creation_input_tokens,
							),
							cache_creation_input_tokens,
							..Default::default()
						}),
					)
				},
				messages::MessagesStreamEvent::ContentBlockStop { index } => {
					if let Some(ongoing) = ongoing_tool_calls.remove(&index) {
						if !ongoing.emitted_arguments {
							// If no arguments were emitted for a tool call, send a synthetic `{}`
							// for compatibility.
							let choice = completions::ChatChoiceStream::with_delta(
								completions::StreamResponseDelta::with_tool_calls(vec![
									completions::ChatCompletionMessageToolCallChunk {
										index: ongoing.tool_index,
										id: None,
										r#type: None,
										function: Some(completions::FunctionCallStream {
											name: None,
											arguments: Some("{}".to_string()),
										}),
										extra_content: None,
									},
								]),
							);
							mk(vec![choice], None)
						} else {
							None
						}
					} else if let Some(block) = active_text_blocks.remove(&index) {
						pending_annotations.extend(block.into_annotations());
						None
					} else {
						None
					}
				},
				messages::MessagesStreamEvent::MessageStop => {
					log.update(|r| {
						if let Some(completion) = completion.take() {
							r.response.completion = Some(vec![completion]);
						}
						if r.response.output_messages.is_none() {
							r.response.output_messages = tool_calls.take_output_messages(None);
						}
					});
					None
				},
				messages::MessagesStreamEvent::Ping => None,
				messages::MessagesStreamEvent::Error { error } => {
					log.update(|r| {
						if let Some(completion) = completion.take() {
							r.response.completion = Some(vec![completion]);
						}
						if r.response.output_messages.is_none() {
							r.response.output_messages = tool_calls.take_output_messages(None);
						}
					});
					// Send the error instead of ending the stream as a success.
					Some(completions::ChatStreamEvent::Error(stream_error(error)))
				},
			}
		});

		// [DONE] still follows the error; clients stop at the error.
		parse::sse::append_done_on_success(body)
	}
}

fn translate_stop_reason(resp: &messages::StopReason) -> completions::FinishReason {
	match resp {
		messages::StopReason::EndTurn => completions::FinishReason::Stop,
		messages::StopReason::MaxTokens => completions::FinishReason::Length,
		messages::StopReason::StopSequence => completions::FinishReason::Stop,
		messages::StopReason::ToolUse => completions::FinishReason::ToolCalls,
		messages::StopReason::Refusal => completions::FinishReason::ContentFilter,
		messages::StopReason::PauseTurn => {
			tracing::warn!(
				"Anthropic returned pause_turn; Chat Completions cannot carry server-tool continuation state, mapping to finish_reason=stop"
			);
			completions::FinishReason::Stop
		},
		messages::StopReason::ModelContextWindowExceeded => completions::FinishReason::Length,
	}
}

struct PendingStreamingToolCall {
	id: Strng,
	name: Strng,
	arguments: String,
}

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
		index: usize,
		id: impl Into<Strng>,
		name: impl Into<Strng>,
		input: &serde_json::Value,
	) {
		let Some(calls) = self.calls.as_mut() else {
			return;
		};
		let arguments = match input {
			serde_json::Value::Null => String::new(),
			serde_json::Value::Object(input) if input.is_empty() => String::new(),
			input => input.to_string(),
		};
		calls.insert(
			index,
			PendingStreamingToolCall {
				id: id.into(),
				name: name.into(),
				arguments,
			},
		);
	}

	pub(crate) fn append_arguments(&mut self, index: usize, arguments: &str) {
		if let Some(call) = self.calls.as_mut().and_then(|calls| calls.get_mut(&index)) {
			call.arguments.push_str(arguments);
		}
	}

	pub(crate) fn take_output_messages(
		&mut self,
		finish_reason: Option<Strng>,
	) -> Option<Vec<crate::OutputMessage>> {
		let content: Vec<_> = std::mem::take(self.calls.as_mut()?)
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

pub fn passthrough_stream(
	b: Body,
	buffer_limit: usize,
	log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
) -> Body {
	let mut saw_token = false;
	let mut last_token_at: Option<Instant> = None;
	let mut completion = log_content.completion.then(String::new);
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
						r.response.output_messages = tool_calls.take_output_messages(None);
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
						message.usage.speed.as_deref(),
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
				} => tool_calls.start(index, id.as_str(), name.as_str(), input),
				_ => {},
			},
			messages::MessagesStreamEvent::ContentBlockDelta { index, delta } => {
				let now = Instant::now();
				if !saw_token {
					saw_token = true;
					last_token_at = Some(now);
					log.update(|r| {
						r.response.first_token = Some(now);
					});
				} else if let Some(prev) = last_token_at.replace(now) {
					let gap = now.duration_since(prev);
					log.update(|r| r.response.inter_chunk_latencies.record(gap));
				}
				if let Some(c) = completion.as_mut()
					&& let messages::ContentBlockDelta::TextDelta { text } = &delta
				{
					c.push_str(text);
				}
				if let messages::ContentBlockDelta::InputJsonDelta { partial_json } = &delta {
					tool_calls.append_arguments(index, partial_json);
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
					r.response.output_messages = tool_calls.take_output_messages(finish_reason.clone());
				});
			},
			messages::MessagesStreamEvent::MessageStop => {
				log.update(|r| {
					if r.response.output_messages.is_none() {
						r.response.output_messages = tool_calls.take_output_messages(None);
					}
				});
			},
			messages::MessagesStreamEvent::ContentBlockStop { .. }
			| messages::MessagesStreamEvent::Ping => {},
			messages::MessagesStreamEvent::Error { .. } => {},
		}
	})
}
