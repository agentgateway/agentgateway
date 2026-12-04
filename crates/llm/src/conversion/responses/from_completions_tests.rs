use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_http::RawBody;
use futures_util::{StreamExt, stream};
use http_body_util::BodyExt;
use serde_json::{Value, json};

use super::*;
use crate::types::RequestType;
use crate::{
	CacheTokenConvention, ContentScope, InputFormat, LLMInfo, LLMRequest, LLMResponse,
	LogContentFields, StreamingUsageReporter,
};

fn chat_request(value: Value) -> types::completions::Request {
	serde_json::from_value(value).expect("valid chat request")
}

fn translate_request(req: &types::completions::Request) -> Result<Value, AIError> {
	serde_json::to_value(super::translate_request(req)?).map_err(AIError::RequestMarshal)
}

#[test]
fn request_gates_reasoning_effort_by_model_support() {
	let supported = chat_request(json!({
		"model": "gpt-5",
		"reasoning_effort": "high",
		"messages": [{"role": "user", "content": "solve it"}]
	}));
	let translated = translate_request(&supported).expect("supported request");
	assert_eq!(translated["store"], false);
	assert_eq!(translated["reasoning"], json!({"effort": "high"}));
	assert!(translated.get("include").is_none());

	let unsupported = chat_request(json!({
		"model": "gpt-4o",
		"reasoning_effort": "high",
		"messages": [{"role": "user", "content": "solve it"}]
	}));
	let translated = translate_request(&unsupported).expect("non-reasoning model request");
	assert_eq!(translated["store"], false);
	assert!(translated.get("reasoning").is_none());
}

#[test]
fn request_rejects_conflicting_token_limits() {
	let conflicting = chat_request(json!({
		"model": "gpt-5",
		"messages": [{"role": "user", "content": "hello"}],
		"max_tokens": 100,
		"max_completion_tokens": 200
	}));
	assert!(matches!(
		translate_request(&conflicting),
		Err(AIError::UnsupportedConversion(_))
	));

	let agreeing = chat_request(json!({
		"model": "gpt-5",
		"messages": [{"role": "user", "content": "hello"}],
		"max_tokens": 100,
		"max_completion_tokens": 100
	}));
	let translated = translate_request(&agreeing).expect("agreeing limits are unambiguous");
	assert_eq!(translated["max_output_tokens"], 100);
}

#[test]
fn request_accepts_and_drops_unmapped_fields() {
	let request = chat_request(json!({
		"model": "gpt-5",
		"messages": [
			{"role": "user", "name": "alice", "content": "hello"},
			{
				"role": "assistant",
				"content": "",
				"reasoning_content": "private reasoning",
				"reasoning_signature": "sig-123",
				"tool_calls": [{
					"id": "call_1",
					"type": "function",
					"function": {"name": "ping", "arguments": "{}"}
				}]
			},
			{"role": "tool", "tool_call_id": "call_1", "content": "ok"},
			{"role": "assistant", "content": null, "tool_calls": []}
		],
		"stop": ["done"],
		"seed": 7,
		"logprobs": true,
		"top_logprobs": 3,
		"logit_bias": {"1": -100},
		"presence_penalty": 0.2,
		"frequency_penalty": -0.5,
		"modalities": ["text"],
		"stream_options": {"include_usage": false, "include_obfuscation": false},
		"an_unknown_extension": true
	}));

	let translated = translate_request(&request).expect("unmapped chat fields should be dropped");
	assert_eq!(translated["store"], false);
	assert_eq!(
		translated["stream_options"],
		json!({"include_obfuscation": false})
	);
	assert!(translated.get("include_obfuscation").is_none());
	assert!(translated.get("stop").is_none());
	assert!(translated.get("seed").is_none());
	// Empty assistant content alongside tool_calls is skipped; content:null + tool_calls:[] is kept.
	assert_eq!(
		translated["input"],
		json!([
			{"type": "message", "role": "user", "content": "hello"},
			{"type": "function_call", "call_id": "call_1", "name": "ping", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_1", "output": "ok"},
			{"type": "message", "role": "assistant", "content": ""}
		])
	);
}

#[test]
fn request_rejects_unrepresentable_semantics() {
	for extra in [
		json!({"n": 2}),
		json!({"n": -1}),
		json!({"store": true}),
		json!({"modalities": ["audio"]}),
		json!({"audio": {"voice": "alloy", "format": "wav"}}),
	] {
		let mut body = json!({
			"model": "gpt-5",
			"messages": [{"role": "user", "content": "hello"}]
		});
		body
			.as_object_mut()
			.unwrap()
			.extend(extra.as_object().unwrap().clone());
		let error = translate_request(&chat_request(body)).expect_err("must reject");
		assert!(
			matches!(error, AIError::UnsupportedConversion(_)),
			"{error}"
		);
	}
}

#[test]
fn assistant_array_content_emits_output_message_and_gates_cache_breakpoints() {
	let make_req = |model: &str| {
		chat_request(json!({
			"model": model,
			"messages": [{
				"role": "assistant",
				"content": [{
					"type": "text",
					"text": "42",
					"prompt_cache_breakpoint": {"mode": "explicit"}
				}]
			}]
		}))
	};

	let gpt56 = translate_request(&make_req("gpt-5.6")).expect("gpt-5.6 should translate");
	assert_eq!(
		gpt56["input"][0],
		json!({
			"type": "message",
			"id": "msg_0000000000000000",
			"role": "assistant",
			"status": "completed",
			"content": [{
				"type": "output_text",
				"text": "42",
				"annotations": [],
				"prompt_cache_breakpoint": {"mode": "explicit"}
			}]
		})
	);

	let gpt5 = translate_request(&make_req("gpt-5")).expect("gpt-5 should translate");
	assert_eq!(
		gpt5["input"][0],
		json!({
			"type": "message",
			"id": "msg_0000000000000000",
			"role": "assistant",
			"status": "completed",
			"content": [{
				"type": "output_text",
				"text": "42",
				"annotations": []
			}]
		})
	);
}

#[test]
fn assistant_refusal_history_top_level_and_array_are_scanned_and_emitted_as_output_messages() {
	let mut request = chat_request(json!({
		"model": "gpt-5",
		"messages": [
			{"role": "user", "content": "do something forbidden"},
			{"role": "assistant", "refusal": "Top-level refusal."},
			{
				"role": "assistant",
				"content": [{"type": "refusal", "refusal": "Array part refusal."}]
			}
		]
	}));

	let mut visited = Vec::new();
	request.visit_text_mut(&mut |ctx, text| {
		visited.push((ctx.scope, ctx.get_messages_idx, text.clone()));
	});
	// Refusal visits stay unindexed so webhook masking on regular content preserves structured history.
	assert!(visited.contains(&(
		ContentScope::Messages,
		None,
		"Top-level refusal.".to_string()
	)));
	assert!(visited.contains(&(
		ContentScope::Messages,
		None,
		"Array part refusal.".to_string()
	)));

	let translated = translate_request(&request).expect("refusal history should translate");
	assert_eq!(
		translated["input"][1],
		json!({
			"type": "message",
			"id": "msg_0000000000000001",
			"role": "assistant",
			"status": "completed",
			"content": [{"type": "refusal", "refusal": "Top-level refusal."}]
		})
	);
	assert_eq!(
		translated["input"][2],
		json!({
			"type": "message",
			"id": "msg_0000000000000002",
			"role": "assistant",
			"status": "completed",
			"content": [{"type": "refusal", "refusal": "Array part refusal."}]
		})
	);
}

#[test]
fn url_citations_replay_with_cache_breakpoint_and_reject_non_text_part() {
	let request = chat_request(json!({
		"model": "gpt-5.6",
		"messages": [{
			"role": "assistant",
			"content": [{
				"type": "text",
				"text": "see this",
				"prompt_cache_breakpoint": {"mode": "explicit"}
			}],
			"annotations": [{
				"type": "url_citation",
				"url_citation": {
					"url": "https://example.com",
					"title": "Example",
					"start_index": 0,
					"end_index": 8
				}
			}]
		}]
	}));

	let translated = translate_request(&request).expect("citations should replay");
	let message = &translated["input"][0];
	assert_eq!(message["status"], "completed");
	assert_eq!(message["id"], "msg_0000000000000000");
	assert_eq!(message["content"][0]["type"], "output_text");
	assert_eq!(
		message["content"][0]["prompt_cache_breakpoint"],
		json!({"mode": "explicit"})
	);
	assert_eq!(
		message["content"][0]["annotations"][0]["url"],
		"https://example.com"
	);

	let refusal_with_annotations = chat_request(json!({
		"model": "gpt-5.6",
		"messages": [{
			"role": "assistant",
			"content": [{"type": "refusal", "refusal": "no"}],
			"annotations": [{
				"type": "url_citation",
				"url_citation": {"url": "https://example.com", "title": "Example", "start_index": 0, "end_index": 2}
			}]
		}]
	}));
	assert!(matches!(
		translate_request(&refusal_with_annotations),
		Err(AIError::UnsupportedConversion(_))
	));
}

#[test]
fn allowed_tool_choices_and_strict_null_default() {
	let request = chat_request(json!({
		"model": "gpt-5",
		"messages": [{"role": "user", "content": "hello"}],
		"tools": [
			{"type": "function", "function": {"name": "lookup"}},
			{"type": "function", "function": {"name": "null_strict", "strict": null}},
			{"type": "function", "function": {"name": "strict_fn", "strict": true}}
		],
		"tool_choice": {
			"type": "allowed_tools",
			"allowed_tools": {
				"mode": "required",
				"tools": [{"type": "function", "function": {"name": "lookup"}}]
			}
		}
	}));

	let translated = translate_request(&request).expect("canonical allowed_tools should translate");
	assert_eq!(translated["tools"][0]["strict"], false);
	assert_eq!(translated["tools"][0]["parameters"], Value::Null);
	assert_eq!(translated["tools"][1]["strict"], false);
	assert_eq!(translated["tools"][2]["strict"], true);
	assert_eq!(
		translated["tool_choice"],
		json!({
			"type": "allowed_tools",
			"mode": "required",
			"tools": [{"type": "function", "name": "lookup"}]
		})
	);
}

#[test]
fn request_defaults_image_detail_skips_empty_array_and_gates_cache_options() {
	let make_req = |model: &str| {
		chat_request(json!({
			"model": model,
			"prompt_cache_options": {"mode": "explicit", "ttl": "30m"},
			"messages": [
				{
					"role": "user",
					"content": [
						{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}},
						{"type": "image_url", "image_url": "https://example.com/b.png"}
					]
				},
				{
					"role": "assistant",
					"content": [],
					"tool_calls": [{
						"id": "call_1",
						"type": "function",
						"function": {"name": "ping", "arguments": "{}"}
					}]
				}
			]
		}))
	};

	let gpt56 = translate_request(&make_req("gpt-5.6")).expect("gpt-5.6 should translate");
	assert_eq!(
		gpt56["prompt_cache_options"],
		json!({"mode": "explicit", "ttl": "30m"})
	);
	assert_eq!(gpt56["input"][0]["content"][0]["detail"], "auto");
	assert_eq!(gpt56["input"][0]["content"][1]["detail"], "auto");
	assert_eq!(gpt56["input"][1]["type"], "function_call");

	let gpt5 = translate_request(&make_req("gpt-5")).expect("gpt-5 should translate");
	assert!(gpt5.get("prompt_cache_options").is_none());
}

#[test]
fn custom_tools_use_canonical_wire_format_flatten_grammar_and_preserve_output_arrays() {
	let request = chat_request(json!({
		"model": "gpt-5.6",
		"messages": [
			{"role": "user", "content": "run it"},
			{
				"role": "assistant",
				"tool_calls": [{
					"id": "call_1",
					"type": "custom",
					"custom": {"name": "shell", "input": "ls -l"}
				}]
			},
			{
				"role": "tool",
				"tool_call_id": "call_1",
				"content": [
					{"type": "text", "text": "line 1"},
					{"type": "text", "text": "line 2", "prompt_cache_breakpoint": {"mode": "explicit"}}
				]
			}
		],
		"tools": [{
			"type": "custom",
			"custom": {
				"name": "shell",
				"description": "run a command",
				"format": {
					"type": "grammar",
					"grammar": {"syntax": "lark", "definition": "start: /ls.*/"}
				}
			}
		}],
		"tool_choice": {"type": "custom", "custom": {"name": "shell"}}
	}));

	let normalized = request.get_messages_v2();
	assert_eq!(normalized[1].parts[0].id.as_deref(), Some("call_1"));
	assert_eq!(normalized[1].parts[0].name.as_deref(), Some("shell"));
	assert_eq!(normalized[1].parts[0].arguments, Some(json!("ls -l")));

	let translated = translate_request(&request).expect("custom tools should translate");
	assert_eq!(
		translated["tools"][0],
		json!({
			"type": "custom",
			"name": "shell",
			"description": "run a command",
			"format": {"type": "grammar", "syntax": "lark", "definition": "start: /ls.*/"}
		})
	);
	assert_eq!(
		translated["input"][1],
		json!({"type": "custom_tool_call", "call_id": "call_1", "name": "shell", "input": "ls -l"})
	);
	assert!(translated["input"][1].get("id").is_none());
	assert_eq!(
		translated["input"][2],
		json!({
			"type": "custom_tool_call_output",
			"call_id": "call_1",
			"output": [
				{"type": "input_text", "text": "line 1"},
				{"type": "input_text", "text": "line 2", "prompt_cache_breakpoint": {"mode": "explicit"}}
			]
		})
	);
}

#[test]
fn buffered_response_rebases_citations_preserves_telemetry_moderation_and_null_call_id_fallback() {
	let body = Bytes::from(
		serde_json::to_vec(&json!({
			"id": "resp_1",
			"created_at": 123,
			"model": "gpt-5.4",
			"status": "completed",
			"service_tier": "priority",
			"moderation": {"flagged": false},
			"output": [
				{
					"type": "message",
					"role": "assistant",
					"phase": "commentary",
					"content": [{"type": "output_text", "text": "Checking. "}]
				},
				{
					"type": "message",
					"role": "assistant",
					"phase": "final_answer",
					"content": [{
						"type": "output_text",
						"text": "Done.",
						"annotations": [{
							"type": "url_citation",
							"url": "https://example.com",
							"title": "Example",
							"start_index": 0,
							"end_index": 5
						}]
					}]
				},
				{
					"type": "custom_tool_call",
					"id": "ctc_1",
					"call_id": null,
					"name": "shell",
					"input": "ls -l"
				}
			],
			"usage": {
				"input_tokens": 10,
				"output_tokens": 5,
				"input_tokens_details": {
					"cached_tokens": 2,
					"cache_write_tokens": 4,
					"cache_write_tokens_details": {"ttl_12h_tokens": 3}
				},
				"output_tokens_details": {"reasoning_tokens": 1}
			}
		}))
		.unwrap(),
	);

	let mut translated = translate_response(&body).expect("phased response should translate");

	let mut visited = Vec::new();
	translated.visit_text_mut(&mut |ctx, text| {
		visited.push((ctx.scope, text.clone()));
	});
	assert!(visited.contains(&(ContentScope::ToolInput, "ls -l".to_string())));

	let logged = translated.to_llm_response(LogContentFields {
		completion: true,
		tool_calls: true,
	});
	assert_eq!(logged.cache_creation_12h_input_tokens, Some(3));
	assert_eq!(logged.total_tokens, Some(15));
	assert_eq!(logged.reasoning_tokens, Some(1));
	assert_eq!(
		logged.finish_reasons.as_deref(),
		Some(&[strng::new("tool_calls")][..])
	);
	let messages = logged.output_messages.expect("custom tool call logged");
	assert!(matches!(
		&messages[0].content[0],
		crate::OutputMessagePart::ToolCall { id, name, .. }
			if id.as_str() == "ctc_1" && name.as_str() == "shell"
	));

	let wire: Value = serde_json::from_slice(&translated.serialize().unwrap()).unwrap();
	let content = wire["choices"][0]["message"]["content"].as_str().unwrap();
	assert_eq!(content, "Checking. Done.");
	let citation = &wire["choices"][0]["message"]["annotations"][0]["url_citation"];
	let start = citation["start_index"].as_u64().unwrap() as usize;
	let end = citation["end_index"].as_u64().unwrap() as usize;
	assert_eq!((start, end), (10, 15));
	assert_eq!(&content[start..end], "Done.");
	assert_eq!(
		wire["choices"][0]["message"]["tool_calls"][0],
		json!({"id": "ctc_1", "type": "custom", "custom": {"name": "shell", "input": "ls -l"}})
	);
	assert_eq!(wire["moderation"], json!({"flagged": false}));
	assert_eq!(wire["usage"]["total_tokens"], 15);
}

#[test]
fn response_validation_errors_and_incomplete_reasons() {
	assert!(matches!(
		translate_response_value(&json!({"id": "resp_1", "model": "gpt-5", "status": "completed"})),
		Err(AIError::UnsupportedConversion(_))
	));
	for status in ["queued", "in_progress", "cancelled"] {
		assert!(matches!(
			translate_response_value(
				&json!({"id": "resp_1", "model": "gpt-5", "status": status, "output": []})
			),
			Err(AIError::UnsupportedConversion(_))
		));
	}
	let error_without_failed_status = translate_response_value(&json!({
		"id": "resp_1",
		"model": "gpt-5",
		"error": {"code": "rate_limit_exceeded", "message": "slow down"},
		"output": []
	}))
	.expect_err("non-null error must fail even if status is omitted");
	assert!(
		error_without_failed_status
			.to_string()
			.contains("rate_limit_exceeded")
	);

	let incomplete = |details: Value| {
		translate_response_value(&json!({
			"id": "resp_1",
			"model": "gpt-5",
			"status": "incomplete",
			"incomplete_details": details,
			"output": []
		}))
		.unwrap()
		.1
	};
	assert_eq!(incomplete(json!({"reason": "max_output_tokens"})), "length");
	assert_eq!(incomplete(json!({"reason": "max_tokens"})), "length");
	assert_eq!(
		incomplete(json!({"reason": "content_filter"})),
		"content_filter"
	);
	assert_eq!(incomplete(json!({"reason": "something_new"})), "length");
	assert_eq!(incomplete(Value::Null), "length");
}

#[test]
fn reasoning_summary_paragraphs_keep_their_boundaries() {
	let (translated, _) = translate_response_value(&json!({
		"id": "resp_1",
		"model": "gpt-5",
		"status": "completed",
		"output": [{
			"type": "reasoning",
			"id": "rs_1",
			"summary": [
				{"type": "summary_text", "text": "first"},
				{"type": "summary_text", "text": "second"}
			]
		}]
	}))
	.expect("supported response");

	assert_eq!(
		translated["choices"][0]["message"]["reasoning_content"],
		"first\nsecond"
	);
}

struct Capture(Arc<Mutex<LLMInfo>>);

impl StreamingUsageReporter for Capture {
	fn update(&self, f: &mut dyn FnMut(&mut LLMInfo)) {
		f(&mut self.0.lock().unwrap())
	}
	fn report_usage(&mut self) {}
}

fn captured_info() -> Arc<Mutex<LLMInfo>> {
	Arc::new(Mutex::new(LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Completions,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "gpt-5".into(),
			provider: "responses".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	}))
}

async fn translated_stream(input: &'static str, log: StreamingUsageGuard) -> String {
	let output = translate_stream(
		Body::from(input),
		1024 * 1024,
		log,
		LogContentFields {
			completion: true,
			tool_calls: true,
		},
	)
	.collect()
	.await
	.expect("valid stream")
	.to_bytes();
	String::from_utf8(output.to_vec()).expect("utf-8 stream")
}

async fn translated_events(input: &'static str, log: StreamingUsageGuard) -> Vec<Value> {
	translated_stream(input, log)
		.await
		.lines()
		.filter_map(|line| line.strip_prefix("data: "))
		.filter_map(|data| serde_json::from_str::<Value>(data).ok())
		.collect()
}

#[tokio::test]
async fn stream_closes_immediately_after_terminal_event_even_if_upstream_stays_open() {
	let pending_body = |payload: &'static str| {
		let s =
			stream::once(
				async move { Ok::<_, axum_core::Error>(Bytes::from_static(payload.as_bytes())) },
			)
			.chain(stream::pending());
		Body::from(RawBody::from_stream(s))
	};

	let completed_payload = concat!(
		"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"created_at\":123}}\n\n",
		"data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
		"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"status\":\"completed\",\"output\":[]}}\n\n",
	);
	let body = translate_stream(
		pending_body(completed_payload),
		1024 * 1024,
		StreamingUsageGuard::default(),
		LogContentFields::default(),
	);
	let collected = tokio::time::timeout(Duration::from_secs(2), body.collect())
		.await
		.expect("completed stream must not wait for upstream EOF")
		.expect("valid stream")
		.to_bytes();
	let text = String::from_utf8(collected.to_vec()).unwrap();
	assert!(text.contains("data: [DONE]"), "{text}");

	let failed_payload = "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\",\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
	let body = translate_stream(
		pending_body(failed_payload),
		1024 * 1024,
		StreamingUsageGuard::default(),
		LogContentFields::default(),
	);
	let collected = tokio::time::timeout(Duration::from_secs(2), body.collect())
		.await
		.expect("failed stream must not wait for upstream EOF")
		.expect("valid stream")
		.to_bytes();
	let text = String::from_utf8(collected.to_vec()).unwrap();
	assert!(text.contains("boom"), "{text}");
	assert!(!text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn stream_handles_phased_messages_rebased_citations_moderation_and_reasoning() {
	let input = r#"data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5.4","created_at":123,"service_tier":"priority","usage":null}}

data: {"type":"response.reasoning_text.delta","output_index":0,"content_index":0,"delta":"raw"}

data: {"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"sum1"}

data: {"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":1,"delta":"sum2"}

data: {"type":"response.output_item.added","output_index":1,"item":{"type":"message","role":"assistant","phase":"commentary","content":[]}}

data: {"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"Checking. ","obfuscation":"xxxx"}

data: {"type":"response.output_item.added","output_index":2,"item":{"type":"message","role":"assistant","phase":"final_answer","content":[]}}

data: {"type":"response.output_text.delta","output_index":2,"content_index":0,"delta":"Done."}

data: {"type":"response.output_text.annotation.added","output_index":2,"content_index":0,"annotation":{"type":"url_citation","url":"https://example.com","title":"Example","start_index":0,"end_index":5}}

data: {"type":"response.completed","response":{"id":"resp_1","model":"gpt-5.4","status":"completed","moderation":{"flagged":false},"output":[{"type":"reasoning","id":"rs_1"},{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Checking. "}]},{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done."}]}],"usage":{"input_tokens":3,"output_tokens":5}},"obfuscation":"yyy"}

data: [DONE]

"#;
	let info = captured_info();
	let events = translated_events(
		input,
		StreamingUsageGuard::new(Box::new(Capture(info.clone()))),
	)
	.await;

	assert_eq!(events[0]["choices"][0]["delta"]["role"], "assistant");
	assert_eq!(events[0]["choices"][0]["delta"]["reasoning_content"], "raw");
	assert_eq!(
		events[1]["choices"][0]["delta"]["reasoning_content"],
		"\nsum1"
	);
	assert_eq!(
		events[2]["choices"][0]["delta"]["reasoning_content"],
		"\nsum2"
	);
	assert_eq!(events[3]["choices"][0]["delta"]["content"], "Checking. ");
	assert_eq!(events[3]["obfuscation"], "xxxx");
	assert_eq!(events[4]["choices"][0]["delta"]["content"], "Done.");
	let citation = &events[5]["choices"][0]["delta"]["annotations"][0]["url_citation"];
	assert_eq!(citation["url"], "https://example.com");
	assert_eq!(citation["start_index"], 10);
	assert_eq!(citation["end_index"], 15);
	assert_eq!(events[6]["choices"][0]["finish_reason"], "stop");
	assert_eq!(events[6]["moderation"], json!({"flagged": false}));
	assert_eq!(events[6]["obfuscation"], "yyy");
	assert_eq!(events[7]["usage"]["total_tokens"], 8);

	let info = info.lock().unwrap();
	assert_eq!(info.response.total_tokens, Some(8));
	assert_eq!(
		info.response.completion.as_deref(),
		Some(["Checking. Done.".to_string()].as_slice())
	);
}

#[tokio::test]
async fn stream_reconciles_terminal_only_items_and_handles_empty_tool_arg_events() {
	// Terminal-only response: reasoning, text + citations, and tool call appear only in response.completed.output.
	let terminal_only = r#"data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5","created_at":123}}

data: {"type":"response.completed","response":{"id":"resp_1","model":"gpt-5","status":"completed","output":[{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"thinking"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Calling tool","annotations":[{"type":"url_citation","url":"https://example.com","title":"Ex","start_index":0,"end_index":7}]}]},{"type":"function_call","call_id":null,"id":"fc_1","name":"ping","arguments":"{\"ok\":true}"}]}}

data: [DONE]

"#;
	let events = translated_events(terminal_only, StreamingUsageGuard::default()).await;
	assert_eq!(
		events[0]["choices"][0]["delta"]["reasoning_content"],
		"thinking"
	);
	assert_eq!(events[1]["choices"][0]["delta"]["content"], "Calling tool");
	assert_eq!(
		events[2]["choices"][0]["delta"]["annotations"][0]["url_citation"]["url"],
		"https://example.com"
	);
	assert_eq!(
		events[3]["choices"][0]["delta"]["tool_calls"][0]["id"],
		"fc_1"
	);
	assert_eq!(
		events[3]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
		"{\"ok\":true}"
	);
	assert_eq!(events[4]["choices"][0]["finish_reason"], "tool_calls");

	// Empty .delta must not block .done recovery, and empty .done must not emit an extra chunk.
	let empty_delta_then_done = r#"data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5","created_at":123}}

data: {"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_1","name":"f"}}

data: {"type":"response.function_call_arguments.delta","output_index":0,"delta":""}

data: {"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"a\":1}"}

data: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_2","name":"empty"}}

data: {"type":"response.function_call_arguments.done","output_index":1,"arguments":""}

data: {"type":"response.completed","response":{"id":"resp_1","model":"gpt-5","status":"completed","output":[]}}

data: [DONE]

"#;
	let events = translated_events(empty_delta_then_done, StreamingUsageGuard::default()).await;
	let emitted_args: Vec<_> = events
		.iter()
		.filter_map(|e| e.pointer("/choices/0/delta/tool_calls/0/function/arguments"))
		.collect();
	assert_eq!(
		emitted_args,
		vec![&json!(""), &json!(""), &json!("{\"a\":1}"), &json!("")]
	);
}

#[tokio::test]
async fn stream_preserves_usage_when_later_event_has_null_usage_and_ignores_ttft_before_response() {
	let before_response =
		"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\ndata: [DONE]\n\n";
	let info = captured_info();
	let events = translated_events(
		before_response,
		StreamingUsageGuard::new(Box::new(Capture(info.clone()))),
	)
	.await;
	assert!(
		events[0]["error"]["message"]
			.as_str()
			.unwrap()
			.contains("before the response")
	);
	assert!(
		info.lock().unwrap().response.first_token.is_none(),
		"invalid event before response.created must not record TTFT"
	);

	let null_usage = concat!(
		"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"created_at\":123,\"usage\":{\"input_tokens\":4,\"output_tokens\":6,\"total_tokens\":10}}}\n\n",
		"data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"\",\"model\":\"\",\"usage\":null}}\n\n",
		"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"status\":\"completed\",\"output\":[]}}\n\n",
	);
	let info = captured_info();
	let events = translated_events(
		null_usage,
		StreamingUsageGuard::new(Box::new(Capture(info.clone()))),
	)
	.await;
	assert_eq!(events[0]["id"], "resp_1");
	assert_eq!(events[0]["model"], "gpt-5");
	let info = info.lock().unwrap();
	assert_eq!(info.response.input_tokens, Some(4));
	assert_eq!(info.response.total_tokens, Some(10));
}

#[tokio::test]
async fn stream_errors_on_unsupported_items_malformed_json_and_early_eof() {
	let unsupported_item = "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"web_search_call\",\"id\":\"ws_1\"}}\n\n";
	let events = translated_events(unsupported_item, StreamingUsageGuard::default()).await;
	assert!(
		events[0]["error"]["message"]
			.as_str()
			.unwrap()
			.contains("'web_search_call' is unsupported")
	);

	let malformed = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\ndata: not-json\n\n";
	let events = translated_events(malformed, StreamingUsageGuard::default()).await;
	assert!(
		events[0]["error"]["message"]
			.as_str()
			.unwrap()
			.contains("unreadable")
	);

	let truncated = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"4\"}\n\n";
	let events = translated_events(truncated, StreamingUsageGuard::default()).await;
	assert_eq!(events.len(), 2);
	assert!(
		events[1]["error"]["message"]
			.as_str()
			.unwrap()
			.contains("ended before completion")
	);

	let no_type_error = "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\",\"error\":{\"code\":\"rate_limit\",\"message\":\"slow\"}}}\n\n";
	let events = translated_events(no_type_error, StreamingUsageGuard::default()).await;
	assert_eq!(events[0]["error"]["type"], "server_error");
	assert_eq!(events[0]["error"]["code"], "rate_limit");

	let completed_with_error = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"error\":{\"code\":\"server_error\",\"message\":\"hidden failure\"},\"output\":[]}}\n\n";
	let raw = translated_stream(completed_with_error, StreamingUsageGuard::default()).await;
	assert!(raw.contains("hidden failure"), "{raw}");
	assert!(!raw.contains("[DONE]"), "{raw}");
}
