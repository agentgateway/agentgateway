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

fn translate_request(input: Value) -> Value {
	let request = serde_json::from_value(json!({"model": "gpt-4o", "input": input})).unwrap();
	let body = from_responses::translate(&request).expect("request should translate");
	let translated: Value = serde_json::from_slice(&body).unwrap();
	translated["messages"].clone()
}

fn tool_call(kind: &str, call_id: &str) -> Value {
	json!({
		"type": kind, "id": format!("item_{call_id}"), "call_id": call_id,
		"name": "screenshot", "arguments": "{}", "input": "{}"
	})
}

const IMAGE: &str = "data:image/png;base64,AAAA";
const PDF: &str = "data:application/pdf;base64,JVBERi0=";

#[rstest::rstest]
#[case::function("function_call", "function_call_output")]
#[case::custom("custom_tool_call", "custom_tool_call_output")]
fn responses_to_completions_moves_tool_output_media_to_a_user_message(
	#[case] call_kind: &str,
	#[case] output_kind: &str,
) {
	let messages = translate_request(json!([
		{"role": "user", "content": "What is on the screen?"},
		tool_call(call_kind, "call_1"),
		{"type": output_kind, "call_id": "call_1", "output": [
			{"type": "input_text", "text": "screenshot attached"},
			{"type": "input_image", "image_url": IMAGE},
			{"type": "input_file", "filename": "a.pdf", "file_data": PDF}
		]}
	]));

	assert_eq!(messages.as_array().map(Vec::len), Some(4), "{messages}");
	assert_eq!(
		messages[2],
		json!({"role": "tool", "tool_call_id": "call_1", "content": "screenshot attached"})
	);
	assert_eq!(messages[3]["role"], "user");
	assert_eq!(messages[3]["content"][0]["type"], "image_url");
	assert_eq!(messages[3]["content"][0]["image_url"]["url"], IMAGE);
	assert_eq!(messages[3]["content"][1]["type"], "file");
	assert_eq!(messages[3]["content"][1]["file"]["file_data"], PDF);
}

#[test]
fn responses_to_completions_keeps_parallel_tool_messages_together() {
	let messages = translate_request(json!([
		{"role": "user", "content": "Take two screenshots."},
		tool_call("function_call", "call_1"),
		tool_call("function_call", "call_2"),
		{"type": "function_call_output", "call_id": "call_1", "output": [
			{"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
		]},
		{"type": "function_call_output", "call_id": "call_2", "output": [
			{"type": "input_image", "image_url": "data:image/png;base64,BBBB"}
		]},
		{"role": "user", "content": "Compare them."}
	]));

	let roles: Vec<&Value> = messages
		.as_array()
		.unwrap()
		.iter()
		.map(|m| &m["role"])
		.collect();
	assert_eq!(
		roles,
		["user", "assistant", "tool", "tool", "user", "user"],
		"{messages}"
	);
	assert_eq!(messages[2]["content"], "");
	assert_eq!(messages[3]["content"], "");
	let images: Vec<&Value> = messages[4]["content"]
		.as_array()
		.unwrap()
		.iter()
		.map(|p| &p["image_url"]["url"])
		.collect();
	assert_eq!(
		images,
		["data:image/png;base64,AAAA", "data:image/png;base64,BBBB"]
	);
	assert_eq!(messages[5]["content"], "Compare them.");
}

#[test]
fn responses_to_completions_rejects_tool_output_images_without_a_url() {
	let request = serde_json::from_value(json!({"model": "gpt-4o", "input": [
		tool_call("function_call", "call_1"),
		{"type": "function_call_output", "call_id": "call_1", "output": [
			{"type": "input_image", "file_id": "file-image"}
		]}
	]}))
	.unwrap();

	let result = from_responses::translate(&request);
	assert!(
		matches!(&result, Err(crate::AIError::UnsupportedConversion(reason)) if reason.contains("image_url")),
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

#[test]
fn gemini_thought_signature_pairs_with_the_next_call_when_call_ids_repeat() {
	let carrier = |sig: &str| crate::conversion::GeminiThoughtSignature::encode("call_dup", sig);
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
