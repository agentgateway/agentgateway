use bytes::Bytes;
use serde_json::{Value, json};

use super::{from_responses, to_responses};

#[rstest::rstest]
fn responses_to_completions_rejects_images_without_a_url(
	#[values(None, Some("message"))] message_type: Option<&str>,
	#[values(None, Some(""))] image_url: Option<&str>,
) {
	let mut message = json!({
		"role": "user",
		"content": [
			{"type": "input_text", "text": "Describe this image."},
			{"type": "input_image", "file_id": "file-image"}
		]
	});
	if let Some(message_type) = message_type {
		message["type"] = json!(message_type);
	}
	if let Some(image_url) = image_url {
		message["content"][1]["image_url"] = json!(image_url);
	}
	let request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": [message]
	}))
	.unwrap();

	let result = from_responses::translate(&request);
	assert!(
		matches!(&result, Err(crate::AIError::UnsupportedConversion(reason)) if reason.contains("image_url")),
		"{result:?}"
	);
}

#[rstest::rstest]
#[case::remote_file_url(json!({"type": "input_file", "file_url": "https://example.com/report.pdf"}))]
#[case::empty_data_and_id(json!({"type": "input_file", "file_data": "", "file_id": ""}))]
fn responses_to_completions_rejects_files_without_data_or_id(#[case] file: Value) {
	let request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": [{"role": "user", "content": [file]}]
	}))
	.unwrap();

	let result = from_responses::translate(&request);
	assert!(
		matches!(&result, Err(crate::AIError::UnsupportedConversion(reason)) if reason.contains("input_file")),
		"{result:?}"
	);
}

// The typed `message` item form has no assistant input role.
#[rstest::rstest]
#[case::easy_system(None, "system")]
#[case::easy_developer(None, "developer")]
#[case::easy_assistant(None, "assistant")]
#[case::typed_system(Some("message"), "system")]
#[case::typed_developer(Some("message"), "developer")]
fn responses_to_completions_rejects_media_outside_user_messages(
	#[case] message_type: Option<&str>,
	#[case] role: &str,
	#[values("input_image", "input_file")] kind: &str,
) {
	let part = match kind {
		"input_image" => json!({"type": kind, "image_url": "data:image/png;base64,AAAA"}),
		"input_file" => json!({"type": kind, "file_data": "data:application/pdf;base64,JVBERi0="}),
		_ => unreachable!("unknown media kind {kind}"),
	};
	let mut message = json!({
		"role": role,
		"content": [{"type": "input_text", "text": "Look at this."}, part]
	});
	if let Some(message_type) = message_type {
		message["type"] = json!(message_type);
	}
	let request = serde_json::from_value(json!({"model": "gpt-4o", "input": [message]})).unwrap();

	let result = from_responses::translate(&request);
	assert!(
		matches!(&result, Err(crate::AIError::UnsupportedConversion(reason)) if reason.contains("user messages")),
		"{result:?}"
	);
}

fn translate(input: &[u8]) -> Value {
	let response =
		to_responses::translate_response(&Bytes::copy_from_slice(input), "input-model", None)
			.expect("Chat Completions response should translate");
	serde_json::from_slice(&response.serialize().expect("response should serialize"))
		.expect("translated response should be JSON")
}

#[test]
fn gemini_thought_signature_round_trips_through_responses_reasoning_item() {
	let signature = "CqUBAbc123def456GHI789jklMNOpqrSTUvwxYZ0123456789+/aBcDeFgHiJkLmNoPqRsTuVwXyZ==";
	let mut upstream: Value = serde_json::from_slice(include_bytes!(
		"../tests/response/completions/tool_call.json"
	))
	.unwrap();
	upstream["choices"][0]["message"]["tool_calls"][0]["extra_content"] = json!({
		"google": {"thought_signature": signature}
	});

	let first_response = translate(&serde_json::to_vec(&upstream).unwrap());
	let output = first_response["output"].as_array().unwrap();
	assert_eq!(output[0]["type"], "reasoning");
	assert_eq!(output[1]["type"], "function_call");
	assert_eq!(output[1]["call_id"], "call_abc123");
	assert_eq!(output[2]["type"], "function_call");
	assert_eq!(output[2]["call_id"], "call_xyz789");

	let mut input = output.clone();
	input.push(json!({
		"type": "function_call_output",
		"call_id": "call_abc123",
		"output": "sunny"
	}));
	input.push(json!({
		"type": "function_call_output",
		"call_id": "call_xyz789",
		"output": "done"
	}));
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3.8-flash",
		"input": input,
		"tools": [],
		"store": false
	}))
	.unwrap();
	let mut translated = super::from_responses::translate_request(&request).unwrap();
	let next_request: Value = serde_json::to_value(&translated.request).unwrap();
	let calls = next_request["messages"][0]["tool_calls"]
		.as_array()
		.unwrap();

	assert_eq!(calls[0]["id"], "call_abc123");
	assert_eq!(
		calls[0]["extra_content"]["google"]["thought_signature"],
		signature
	);
	assert_eq!(calls[1]["id"], "call_xyz789");
	assert!(calls[1].get("extra_content").is_none());

	translated.request.strip_tool_call_extra_content();
	let other_provider: Value = serde_json::to_value(translated.request).unwrap();
	let calls = other_provider["messages"][0]["tool_calls"]
		.as_array()
		.unwrap();
	assert!(calls[0].get("extra_content").is_none());
}

#[rstest::rstest]
#[case::reasoning(
	include_bytes!("../tests/response/completions/reasoning.json"),
	"The user is asking for a sum.",
	"SIG-response=="
)]
#[case::reasoning_omitted(
	include_bytes!("../tests/response/completions/reasoning_omitted.json"),
	"",
	"SIG-omitted=="
)]
fn reasoning_signature_round_trips_through_responses_reasoning_item(
	#[case] reply: &[u8],
	#[case] reasoning: &str,
	#[case] signature: &str,
) {
	let first_response = translate(reply);
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "qwen3",
		"input": first_response["output"],
	}))
	.unwrap();
	let translated = super::from_responses::translate_request(&request).unwrap();
	let next_request = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(
		next_request["messages"],
		json!([{
			"role": "assistant",
			"content": "Two plus two is 4.",
			"reasoning_content": reasoning,
			"reasoning_signature": signature,
		}])
	);
}

#[test]
fn gemini_thought_signature_pairs_with_the_next_call_when_call_ids_repeat() {
	let carrier =
		|sig: &str| crate::conversion::ir::ToolCallSignatureCarrier::encode("call_dup", sig);
	let turn = |sig: &str| {
		vec![
			json!({"type":"reasoning","id":"rs","summary":[],"encrypted_content": carrier(sig)}),
			json!({"type":"function_call","call_id":"call_dup","name":"f","arguments":"{}"}),
			json!({"type":"function_call_output","call_id":"call_dup","output":"ok"}),
		]
	};
	let mut input = turn("sig1");
	input.extend(turn("sig2"));
	let request: crate::types::responses::Request = serde_json::from_value(
		json!({"model":"gemini-3.8-flash","input":input,"tools":[],"store":false}),
	)
	.unwrap();
	let translated = super::from_responses::translate_request(&request).unwrap();
	let v: Value = serde_json::to_value(&translated.request).unwrap();
	let sigs: Vec<_> = v["messages"]
		.as_array()
		.unwrap()
		.iter()
		.filter_map(|m| {
			m["tool_calls"][0]["extra_content"]["google"]["thought_signature"]
				.as_str()
				.map(str::to_owned)
		})
		.collect();
	assert_eq!(sigs, ["sig1", "sig2"]);
}

#[test]
fn gemini_thought_signature_prefers_the_next_call_over_an_earlier_detached_one() {
	let carrier =
		|sig: &str| crate::conversion::ir::ToolCallSignatureCarrier::encode("call_dup", sig);
	let call =
		json!({"type": "function_call", "call_id": "call_dup", "name": "f", "arguments": "{}"});
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3.8-flash",
		"input": [
			{"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": carrier("sig_detached")},
			{
				"type": "message",
				"role": "assistant",
				"content": [{"type": "output_text", "text": "Checking."}],
			},
			call,
			call,
			{"type": "reasoning", "id": "rs_2", "summary": [], "encrypted_content": carrier("sig_adjacent")},
			call,
		],
	}))
	.unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	let sigs: Vec<_> = wire["messages"]
		.as_array()
		.unwrap()
		.iter()
		.filter_map(|message| message["tool_calls"].as_array())
		.flatten()
		.map(|call| call["extra_content"]["google"]["thought_signature"].as_str())
		.collect();
	assert_eq!(sigs, [Some("sig_detached"), None, Some("sig_adjacent")]);
}

#[test]
fn gemini_thought_signature_reaches_its_call_across_an_assistant_message() {
	let carrier = crate::conversion::ir::ToolCallSignatureCarrier::encode("call_a", "sig_a");
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3.8-flash",
		"input": [
			{"type": "reasoning", "id": "rs", "summary": [], "encrypted_content": carrier},
			{
				"type": "message",
				"role": "assistant",
				"content": [{"type": "output_text", "text": "Checking."}],
			},
			{"type": "function_call", "call_id": "call_a", "name": "f", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_a", "output": "ok"},
		],
	}))
	.unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(wire["messages"][0]["content"], "Checking.");
	assert_eq!(
		wire["messages"][1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
		"sig_a"
	);
}

#[rstest::rstest]
#[case::tools_on_a_model_without_tool_reasoning("gpt-5.6-luna", true, Some("high"))]
#[case::model_without_reasoning("gpt-4o", false, Some("high"))]
#[case::unset("gpt-5.6-luna", true, None)]
fn responses_to_completions_sends_reasoning_effort_as_set(
	#[case] model: &str,
	#[case] with_tool: bool,
	#[case] effort: Option<&str>,
) {
	let mut request = json!({"model": model, "input": "Hi"});
	if with_tool {
		request["tools"] = json!([{"type": "function", "name": "f", "parameters": {"type": "object"}}]);
	}
	if let Some(effort) = effort {
		request["reasoning"] = json!({"effort": effort});
	}
	let request = serde_json::from_value(request).unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(wire.get("reasoning_effort").and_then(Value::as_str), effort);
}

#[rstest::rstest]
fn responses_to_completions_sends_no_service_tier(
	#[values("auto", "default", "flex", "priority", "fast")] tier: &str,
) {
	let request = serde_json::from_value(json!({
		"model": "gpt-5.6-luna",
		"input": "Hi",
		"service_tier": tier,
	}))
	.unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(wire.get("service_tier"), None);
}

#[test]
fn responses_to_completions_keeps_a_choice_of_a_function_named_like_a_built_in() {
	let request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "Hi",
		"tools": [
			{"type": "web_search_preview"},
			{"type": "function", "name": "web_search_preview", "parameters": {"type": "object"}},
		],
		"tool_choice": {"type": "function", "name": "web_search_preview"},
	}))
	.unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(wire["tools"][0]["function"]["name"], "web_search_preview");
	assert_eq!(
		wire["tool_choice"]["function"]["name"],
		"web_search_preview"
	);
}

#[rstest::rstest]
#[case::function(json!({"type": "function", "name": "lookup"}), true)]
#[case::custom(json!({"type": "custom", "name": "lookup"}), false)]
fn responses_to_completions_keeps_the_kind_of_tool_chosen(
	#[case] choice: Value,
	#[case] sent: bool,
) {
	let request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "Hi",
		"tools": [
			{"type": "custom", "name": "lookup", "format": {"type": "text"}},
			{"type": "function", "name": "lookup", "parameters": {"type": "object"}},
		],
		"tool_choice": choice,
	}))
	.unwrap();
	match from_responses::translate_request(&request) {
		Ok(translated) => {
			assert!(
				sent,
				"a custom tool choice must not be sent as a function choice"
			);
			let wire = serde_json::to_value(&translated.request).unwrap();
			assert_eq!(wire["tool_choice"]["function"]["name"], "lookup");
		},
		Err(error) => {
			assert!(!sent, "a function choice must be sent: {error}");
			assert_eq!(
				error.to_string(),
				"unsupported conversion: tool_choice requires a tool that completions cannot send"
			);
		},
	}
}

#[rstest::rstest]
#[case::safety_identifier(json!({"safety_identifier": "user-1"}), Some("user-1"))]
#[case::metadata_user_id(json!({"metadata": {"user_id": "user-1"}}), None)]
fn responses_to_completions_sends_only_the_end_user_as_user(
	#[case] fields: Value,
	#[case] user: Option<&str>,
) {
	let mut request = json!({"model": "gpt-5.6-luna", "input": "Hi"});
	request
		.as_object_mut()
		.unwrap()
		.extend(fields.as_object().unwrap().clone());
	let request = serde_json::from_value(request).unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let wire = serde_json::to_value(&translated.request).unwrap();
	assert_eq!(wire.get("user").and_then(Value::as_str), user);
}

#[test]
fn completions_to_responses_completes_a_reply_without_choices() {
	let response = translate(
		&serde_json::to_vec(&json!({
			"id": "chatcmpl-1",
			"object": "chat.completion",
			"created": 1,
			"model": "provider-model",
			"choices": [],
			"usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
		}))
		.unwrap(),
	);
	assert_eq!(response["status"], "completed");
	assert_eq!(response["output"], json!([]));
	assert_eq!(response["usage"]["input_tokens"], 10);
	assert_eq!(response["usage"]["output_tokens"], 5);
}

#[test]
fn completions_to_responses_keeps_the_provider_total_tokens() {
	let response = translate(
		&serde_json::to_vec(&json!({
			"id": "chatcmpl-1",
			"object": "chat.completion",
			"created": 1,
			"model": "provider-model",
			"choices": [{
				"index": 0,
				"message": {"role": "assistant", "content": "Hi."},
				"finish_reason": "stop",
			}],
			"usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 14},
		}))
		.unwrap(),
	);
	assert_eq!(response["usage"]["total_tokens"], 14);
}
fn translated_messages(input: Value) -> Vec<Value> {
	let request: crate::types::responses::Request =
		serde_json::from_value(json!({"model": "gpt-5.1", "input": input})).unwrap();
	let translated = from_responses::translate_request(&request).unwrap();
	let request = serde_json::to_value(&translated.request).unwrap();
	request["messages"].as_array().unwrap().clone()
}

#[rstest::rstest]
#[case::typed_empty_array(json!({"type": "message", "role": "assistant", "content": []}))]
#[case::easy_empty_array(json!({"role": "assistant", "content": []}))]
#[case::easy_empty_text(json!({"role": "assistant", "content": ""}))]
fn responses_to_completions_folds_an_empty_assistant_message_into_the_next_tool_call(
	#[case] empty_assistant: Value,
) {
	let messages = translated_messages(json!([
		{"role": "user", "content": "run it"},
		empty_assistant,
		{"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{}"},
		{"type": "function_call_output", "call_id": "c1", "output": "ok"}
	]));

	let roles: Vec<_> = messages
		.iter()
		.map(|m| m["role"].as_str().unwrap())
		.collect();
	assert_eq!(roles, ["user", "assistant", "tool"], "{messages:?}");
	assert_eq!(messages[1]["tool_calls"][0]["id"], "c1");
	assert!(
		messages[1]["content"].is_null() || messages[1]["content"] == json!(""),
		"{messages:?}"
	);
}

#[rstest::rstest]
#[case::typed_empty_array(json!({"type": "message", "role": "assistant", "content": []}))]
#[case::easy_empty_array(json!({"role": "assistant", "content": []}))]
#[case::easy_empty_text(json!({"role": "assistant", "content": ""}))]
fn responses_to_completions_drops_an_empty_assistant_message_without_tool_calls(
	#[case] empty_assistant: Value,
) {
	let messages = translated_messages(json!([
		{"role": "user", "content": "hello"},
		empty_assistant,
		{"role": "user", "content": "still there?"}
	]));

	let roles: Vec<_> = messages
		.iter()
		.map(|m| m["role"].as_str().unwrap())
		.collect();
	assert_eq!(roles, ["user", "user"], "{messages:?}");
}

#[rstest::rstest]
#[case::easy_text(json!({"role": "assistant", "content": "Running it."}))]
#[case::easy_parts(json!({"role": "assistant", "content": [{"type": "input_text", "text": "Running it."}]}))]
#[case::typed_output(json!({
	"type": "message", "role": "assistant", "id": "msg_1", "status": "completed",
	"content": [{"type": "output_text", "text": "Running it.", "annotations": []}]
}))]
fn responses_to_completions_merges_assistant_text_after_a_tool_call(#[case] text_message: Value) {
	let messages = translated_messages(json!([
		{"role": "user", "content": "run it"},
		{"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{}"},
		text_message,
		{"type": "function_call_output", "call_id": "c1", "output": "ok"}
	]));

	let roles: Vec<_> = messages
		.iter()
		.map(|m| m["role"].as_str().unwrap())
		.collect();
	assert_eq!(roles, ["user", "assistant", "tool"], "{messages:?}");
	assert_eq!(messages[1]["tool_calls"][0]["id"], "c1");
	assert!(
		messages[1]["content"].to_string().contains("Running it."),
		"{messages:?}"
	);
}

#[rstest::rstest]
fn completions_to_responses_omits_the_message_item_for_a_tool_call_only_reply(
	#[values(json!(null), json!(""))] content: Value,
) {
	let body = json!({
		"id": "chatcmpl-1",
		"object": "chat.completion",
		"created": 1772656915,
		"model": "gpt-5.1",
		"choices": [{
			"index": 0,
			"message": {
				"role": "assistant",
				"content": content,
				"tool_calls": [{
					"id": "c1",
					"type": "function",
					"function": {"name": "shell", "arguments": "{}"}
				}]
			},
			"finish_reason": "tool_calls"
		}]
	});

	let response = translate(body.to_string().as_bytes());
	let types: Vec<_> = response["output"]
		.as_array()
		.unwrap()
		.iter()
		.map(|item| item["type"].as_str().unwrap())
		.collect();
	assert_eq!(types, ["function_call"]);
}

struct NoopReporter;

impl crate::StreamingUsageReporter for NoopReporter {
	fn update(&self, _: &mut dyn FnMut(&mut crate::LLMInfo)) {}
	fn report_usage(&mut self) {}
}

fn chunk(delta: Value, finish_reason: Option<&str>) -> String {
	let chunk = json!({
		"id": "chatcmpl-1",
		"object": "chat.completion.chunk",
		"created": 1772656915,
		"model": "gpt-5.1",
		"choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
	});
	format!("data: {chunk}\n\n")
}

/// The `response.output_item.done` items in the order a streaming client receives them.
async fn streamed_done_items(chunks: &[String]) -> Vec<Value> {
	use http_body_util::BodyExt;

	let body = agent_http::Body::from(format!("{}data: [DONE]\n\n", chunks.concat()));
	let translated = to_responses::translate_stream(
		body,
		1024 * 1024,
		crate::StreamingUsageGuard::new(Box::new(NoopReporter)),
		crate::LogContentFields {
			completion: true,
			tool_calls: true,
		},
		None,
	);
	let bytes = translated.collect().await.unwrap().to_bytes();
	String::from_utf8(bytes.to_vec())
		.unwrap()
		.lines()
		.filter_map(|line| line.strip_prefix("data: "))
		.filter_map(|data| serde_json::from_str::<Value>(data).ok())
		.filter(|event| event["type"] == "response.output_item.done")
		.collect()
}

#[tokio::test]
async fn streamed_tool_call_only_reply_has_no_message_item() {
	let chunks = [
		chunk(json!({"role": "assistant", "content": ""}), None),
		chunk(
			json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
				"function": {"name": "shell", "arguments": "{}"}}]}),
			None,
		),
		chunk(json!({}), Some("tool_calls")),
	];

	let done = streamed_done_items(&chunks).await;
	let types: Vec<_> = done
		.iter()
		.map(|event| event["item"]["type"].as_str().unwrap())
		.collect();
	assert_eq!(types, ["function_call"]);
}
