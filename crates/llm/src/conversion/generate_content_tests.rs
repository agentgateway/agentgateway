use serde_json::{Value, json};

use super::*;

fn req(v: Value) -> types::completions::Request {
	serde_json::from_value(v).expect("valid completions request")
}

fn to_gemini(v: Value) -> Value {
	let bytes = from_completions::translate(&req(v)).expect("translate ok");
	serde_json::from_slice(&bytes).expect("valid json")
}

fn gemini_response_bytes(v: Value) -> bytes::Bytes {
	bytes::Bytes::from(serde_json::to_vec(&v).expect("serialize gemini response"))
}

/// Run a Gemini response through the real `translate_response` entry and return the
/// client-facing JSON (after the untyped completions::Response round-trip + serialize),
/// so tests assert what a client actually receives, not the pre-deserialize intermediate.
fn resp(v: Value) -> Value {
	let out =
		to_completions::translate_response(&gemini_response_bytes(v)).expect("translate_response ok");
	let serialized = out.serialize().expect("serialize completions response");
	serde_json::from_slice(&serialized).expect("valid json")
}

/// Run a Gemini response through `translate_response` and return the `LLMResponse` used to
/// populate CEL/log fields.
fn llm_resp(v: Value) -> crate::LLMResponse {
	to_completions::translate_response(&gemini_response_bytes(v))
		.expect("translate_response ok")
		.to_llm_response(crate::LogContentFields::default())
}

// ---------- Request: roles, system, content ----------

#[test]
fn consecutive_same_role_messages_merge() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [
			{ "role": "user", "content": "a" },
			{ "role": "user", "content": "b" },
			{ "role": "assistant", "content": "c" }
		]
	}));
	// Two entries, not three: [user(a,b), model(c)]
	assert_eq!(g["contents"].as_array().unwrap().len(), 2);
	assert_eq!(g["contents"][0]["role"], "user");
	assert_eq!(g["contents"][0]["parts"].as_array().unwrap().len(), 2);
	assert_eq!(g["contents"][1]["role"], "model");
}

#[test]
fn empty_messages_get_synthetic_user_entry() {
	let g = to_gemini(json!({ "model": "gemini-2.5-flash", "messages": [] }));
	assert_eq!(g["contents"][0]["role"], "user");
	assert_eq!(g["contents"][0]["parts"][0]["text"], " ");
}

// ---------- Request: content parts / images ----------

#[test]
fn gs_url_without_extension_or_hint_is_rejected() {
	let err = from_completions::translate(&req(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": [
			{ "type": "image_url", "image_url": { "url": "gs://bucket/object" } }
		]}]
	})));
	assert!(
		err.is_err(),
		"extension-less gs:// with no MIME hint must be rejected before egress"
	);
}

#[test]
fn gs_url_uses_explicit_mime_hint() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": [
			{ "type": "image_url",
				"image_url": { "url": "gs://bucket/object", "format": "image/webp" } }
		]}]
	}));
	assert_eq!(
		g["contents"][0]["parts"][0]["fileData"]["mimeType"],
		"image/webp"
	);
}

// ---------- Request: content parts / files ----------

fn file_content(file: Value) -> Value {
	json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": [
			{ "type": "text", "text": "What is this document about?" },
			{ "type": "file", "file": file }
		]}]
	})
}

#[test]
fn file_data_url_becomes_inline_data() {
	let g = to_gemini(file_content(json!({
		"filename": "report.pdf",
		"file_data": "data:application/pdf;base64,JVBERi0xLjQK"
	})));
	let part = &g["contents"][0]["parts"][1];
	assert_eq!(part["inlineData"]["mimeType"], "application/pdf");
	assert_eq!(part["inlineData"]["data"], "JVBERi0xLjQK");
}

#[test]
fn file_gs_uri_takes_mime_from_filename() {
	// The gs:// object has no extension, so the mime can only come from `filename`.
	let g = to_gemini(file_content(json!({
		"filename": "report.pdf",
		"file_data": "gs://bucket/object"
	})));
	let part = &g["contents"][0]["parts"][1];
	assert_eq!(part["fileData"]["fileUri"], "gs://bucket/object");
	assert_eq!(part["fileData"]["mimeType"], "application/pdf");
}

#[test]
fn file_gs_uri_without_extension_or_hint_is_rejected() {
	let err = from_completions::translate(&req(file_content(json!({
		"file_data": "gs://bucket/object"
	}))));
	assert!(
		err.is_err(),
		"extension-less gs:// file with no MIME hint must be rejected before egress"
	);
}

#[test]
fn data_url_without_media_type_falls_back_to_filename() {
	let g = to_gemini(file_content(json!({
		"filename": "report.pdf",
		"file_data": "data:;base64,JVBERi0xLjQK"
	})));
	assert_eq!(
		g["contents"][0]["parts"][1]["inlineData"]["mimeType"],
		"application/pdf"
	);
}

#[test]
fn data_url_without_media_type_or_filename_is_rejected() {
	let err = from_completions::translate(&req(file_content(
		json!({ "file_data": "data:;base64,JVBERi0xLjQK" }),
	)));
	assert!(
		err.is_err(),
		"an empty mimeType is rejected by Vertex, so it must not be sent"
	);
}

#[test]
fn raw_base64_file_data_takes_mime_from_filename() {
	let g = to_gemini(file_content(json!({
		"filename": "report.pdf",
		"file_data": "JVBERi0xLjQK"
	})));
	let part = &g["contents"][0]["parts"][1];
	assert_eq!(part["inlineData"]["mimeType"], "application/pdf");
	assert_eq!(part["inlineData"]["data"], "JVBERi0xLjQK");
}

#[test]
fn raw_base64_file_data_without_a_mime_source_is_rejected() {
	let err = from_completions::translate(&req(file_content(json!({ "file_data": "JVBERi0xLjQK" }))));
	assert!(
		err.is_err(),
		"raw base64 with no filename or hint cannot yield the mimeType Vertex requires"
	);
}

#[test]
fn file_id_holding_a_gs_uri_becomes_file_data() {
	// Some clients put a bucket URI in `file_id` rather than `file_data`; Vertex can fetch
	// that directly, so it is honoured instead of being treated as an opaque OpenAI id.
	let g = to_gemini(file_content(json!({ "file_id": "gs://bucket/report.pdf" })));
	let part = &g["contents"][0]["parts"][1];
	assert_eq!(part["fileData"]["fileUri"], "gs://bucket/report.pdf");
	assert_eq!(part["fileData"]["mimeType"], "application/pdf");
}

#[test]
fn file_id_is_rejected_rather_than_dropped() {
	// Vertex has no OpenAI Files store, so an opaque file_id cannot be resolved. It must
	// error rather than silently vanish from the request (#3117).
	let err = from_completions::translate(&req(file_content(json!({ "file_id": "file-abc123" }))));
	let err = err.expect_err("opaque file_id must be rejected");
	// Load-bearing: classify_ai_request maps UnsupportedConversion to 400, InvalidResponse to 503.
	assert!(
		matches!(err, crate::AIError::UnsupportedConversion(_)),
		"bad client input must be a request error, got {err:?}"
	);
	assert!(
		format!("{err:?}").contains("file_id"),
		"error should name the field: {err:?}"
	);
}

#[test]
fn file_part_without_data_or_id_is_rejected() {
	let err = from_completions::translate(&req(file_content(json!({ "filename": "report.pdf" }))));
	assert!(
		err.is_err(),
		"a file part carrying no payload must be rejected"
	);
}

#[test]
fn rejected_signed_url_omits_query_from_error() {
	let err = from_completions::translate(&req(file_content(json!({
		"file_id": "https://storage.googleapis.com/bucket/object?X-Goog-Signature=secret"
	}))))
	.expect_err("extension-less URL without a MIME hint must be rejected");
	let msg = err.to_string();
	assert!(!msg.contains("secret"), "{msg}");
	assert!(
		msg.contains("https://storage.googleapis.com/bucket/object"),
		"{msg}"
	);
}

#[test]
fn empty_string_user_content_is_preserved() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "" }]
	}));
	// Distinct from the synthetic " " filler: an explicit "" round-trips as {text: ""}.
	assert_eq!(g["contents"][0]["role"], "user");
	assert_eq!(g["contents"][0]["parts"][0]["text"], "");
}

/// Gemini fetches a web image itself and reads its format, so a URL without one gets any image type.
#[rstest::rstest]
#[case::extension(json!({ "url": "https://example.com/cat.png" }), "image/png")]
#[case::signed(json!({ "url": "https://example.com/cat.webp?sig=a.b" }), "image/webp")]
#[case::hint(json!({ "url": "https://example.com/cat", "format": "image/gif" }), "image/gif")]
#[case::no_extension(json!({ "url": "http://example.com/cat" }), "image/jpeg")]
fn web_image_url_becomes_file_data(#[case] image_url: Value, #[case] media_type: &str) {
	let url = image_url["url"].clone();
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": [
			{ "type": "image_url", "image_url": image_url }
		]}]
	}));
	assert_eq!(
		g["contents"][0]["parts"][0]["fileData"],
		json!({ "mimeType": media_type, "fileUri": url })
	);
}

// ---------- Request: tools ----------

#[test]
fn tool_choice_mapping() {
	let auto = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tool_choice": "auto"
	}));
	assert_eq!(auto["toolConfig"]["functionCallingConfig"]["mode"], "AUTO");

	let none = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tool_choice": "none"
	}));
	assert_eq!(none["toolConfig"]["functionCallingConfig"]["mode"], "NONE");

	let required = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tool_choice": "required"
	}));
	assert_eq!(
		required["toolConfig"]["functionCallingConfig"]["mode"],
		"ANY"
	);

	let named = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tool_choice": { "type": "function", "function": { "name": "f" } }
	}));
	assert_eq!(named["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
	assert_eq!(
		named["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"][0],
		"f"
	);
}

#[rstest::rstest]
#[case::allowed_tools_object(json!({ "type": "allowed_tools", "allowed_tools": {
	"mode": "auto", "tools": [{ "type": "function", "function": { "name": "lookup" } }] } }))]
#[case::allowed_tools_array(json!({ "type": "allowed_tools", "allowed_tools": [{
	"mode": "auto", "tools": [{ "type": "function", "function": { "name": "lookup" } }] }] }))]
#[case::custom(json!({ "type": "custom", "custom": { "name": "lookup" } }))]
fn tool_choice_without_function_forces_any_call(#[case] choice: Value) {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "lookup" } }],
		"tool_choice": choice
	}));
	assert_eq!(
		g["toolConfig"],
		json!({ "functionCallingConfig": { "mode": "ANY" } })
	);
}

#[test]
fn required_choice_with_only_custom_tools_forces_any_call() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "custom", "custom": { "name": "run", "format": { "type": "text" } } }],
		"tool_choice": "required"
	}));
	assert_eq!(g.get("tools"), None);
	assert_eq!(
		g["toolConfig"],
		json!({ "functionCallingConfig": { "mode": "ANY" } })
	);
}

#[rstest::rstest]
#[case::custom_without_format(json!({ "type": "custom", "custom": { "name": "shell" } }))]
#[case::provider_extension(json!({ "type": "web_search" }))]
fn tool_without_function_leaves_functions(#[case] tool: Value) {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "lookup" } }, tool]
	}));
	assert_eq!(
		g["tools"],
		json!([{ "functionDeclarations": [{ "name": "lookup" }] }])
	);
}

#[rstest::rstest]
#[case::null(json!(null))]
#[case::malformed(json!({ "thinkingBudget": "high" }))]
fn unreadable_thinking_config_sends_none(#[case] config: Value) {
	let g = to_gemini(json!({
		"model": "gemini-2.5-pro", "messages": [{ "role": "user", "content": "x" }],
		"reasoning_effort": "high",
		"thinkingConfig": config
	}));
	assert_eq!(g.pointer("/generationConfig/thinkingConfig"), None);
}

#[test]
fn legacy_function_result_without_content_is_sent() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [
			{ "role": "user", "content": "x" },
			{ "role": "function", "name": "legacy", "content": null }
		]
	}));
	assert_eq!(
		g["contents"][1],
		json!({ "role": "user", "parts": [{ "functionResponse": {
			"name": "legacy", "response": { "content": "" } } }] })
	);
}

#[test]
fn custom_call_input_is_not_sent_as_args() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [
			{ "role": "user", "content": "x" },
			{ "role": "assistant", "tool_calls": [{ "id": "call_c", "type": "custom",
				"custom": { "name": "run", "input": "{\"x\":1}" } }] },
			{ "role": "tool", "tool_call_id": "call_c", "content": "ok" }
		]
	}));
	assert_eq!(
		g["contents"][1]["parts"][0]["functionCall"],
		json!({ "name": "run", "args": {} })
	);
}

#[test]
fn web_search_options_becomes_google_search_tool() {
	// Was dropped silently: the request reached Gemini with no tool, so no search ran.
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"web_search_options": {}
	}));
	assert_eq!(g["tools"], json!([{ "googleSearch": {} }]));
}

#[test]
fn web_search_options_keeps_function_tools() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "f" } }],
		"web_search_options": { "search_context_size": "low" }
	}));
	let tools = g["tools"].as_array().unwrap();
	assert_eq!(tools.len(), 2);
	assert_eq!(tools[0]["functionDeclarations"][0]["name"], "f");
	assert_eq!(tools[1], json!({ "googleSearch": {} }));
}

#[test]
fn web_search_options_kept_with_tool_choice_none() {
	// `tool_choice` governs function tools. Vertex's OpenAI-compatible endpoint also still searches
	// when given `tool_choice: "none"` with `web_search_options`.
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"tool_choice": "none", "web_search_options": {}
	}));
	assert_eq!(g["tools"], json!([{ "googleSearch": {} }]));
	assert_eq!(g["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
}

#[test]
fn web_search_options_null_adds_no_tool() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"web_search_options": null
	}));
	assert!(g.get("tools").is_none());
}

#[test]
fn web_search_options_adds_google_search_when_streaming() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
		"stream": true, "web_search_options": {}
	}));
	assert_eq!(g["tools"], json!([{ "googleSearch": {} }]));
}

#[test]
fn vertex_omits_tool_call_id_on_function_parts() {
	// Vertex generateContent rejects `id` on functionCall/functionResponse (unlike AI Studio):
	// "Invalid JSON payload received. Unknown name \"id\" ... Cannot find field". Encodes the
	// rule so a future blind snapshot accept can't silently reintroduce it.
	let g = to_gemini(json!({
		"model": "gemini-2.5-pro",
		"messages": [
			{ "role": "user", "content": "Weather in Berlin?" },
			{ "role": "assistant", "content": null, "tool_calls": [
				{ "id": "call_1", "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"location\":\"Berlin\"}" } }
			]},
			{ "role": "tool", "tool_call_id": "call_1", "name": "get_weather",
				"content": "{\"temp\":9}" }
		],
		"tools": [{ "type": "function", "function": {
			"name": "get_weather", "description": "Get the current weather in a location",
			"parameters": { "type": "object", "properties": { "location": { "type": "string" } } }
		}}]
	}));

	let fc = &g["contents"][1]["parts"][0]["functionCall"];
	assert_eq!(fc["name"], "get_weather");
	assert!(
		fc.get("id").is_none(),
		"functionCall must not carry `id`: Vertex rejects it"
	);

	let fr = &g["contents"][2]["parts"][0]["functionResponse"];
	assert_eq!(fr["name"], "get_weather");
	assert_eq!(
		g["contents"][2]["parts"].as_array().unwrap().len(),
		1,
		"functionResponse must not have sibling parts"
	);
	assert!(
		fr.get("id").is_none(),
		"functionResponse must not carry `id`: Vertex rejects it"
	);
}

#[test]
fn thought_signature_round_trips_through_tool_call_id() {
	// Gemini 3 thinking models attach a thoughtSignature to functionCall parts and HARD-400 on
	// the next turn if it isn't echoed back ("Function call is missing a thought_signature in
	// functionCall parts"). A non-standard field on the OpenAI tool_call won't survive, since
	// clients drop unknown fields, so the signature is encoded into `tool_call_id` (which clients
	// reliably echo) and recovered before the outbound Vertex request. Mirrors litellm.
	//
	// A realistically long, base64-shaped signature guards against id truncation in the channel.
	let sig = "CqUBAbc123def456GHI789jklMNOpqrSTUvwxYZ0123456789+/aBcDeFgHiJkLmNoPqRsTuVwXyZ==";

	// Decode: the signature must ride inside the client-facing tool_call_id, not a side field a
	// client would strip on the way back.
	let decoded = resp(json!({
		"responseId": "resp-1",
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "name": "get_weather", "args": { "city": "Berlin" } },
				"thoughtSignature": sig }
		]}, "finishReason": "STOP" }]
	}));
	let echoed_id = decoded["choices"][0]["message"]["tool_calls"][0]["id"]
		.as_str()
		.expect("tool call id")
		.to_string();
	assert!(
		echoed_id.contains(sig),
		"thoughtSignature must be encoded into tool_call_id (client-durable channel), got {echoed_id:?}"
	);

	// Encode: a client echoes only standard OpenAI fields (id/type/function). The signature must
	// be recovered from the id onto the Vertex functionCall part, and the raw id must not leak.
	let g = to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [
			{ "role": "user", "content": "weather in Berlin?" },
			{ "role": "assistant", "content": null, "tool_calls": [
				{ "id": echoed_id, "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"city\":\"Berlin\"}" } }
			]},
		]
	}));

	let fc_part = &g["contents"][1]["parts"][0];
	assert_eq!(fc_part["functionCall"]["name"], "get_weather");
	assert_eq!(
		fc_part["thoughtSignature"], sig,
		"thoughtSignature must be recovered from tool_call_id into the re-encoded request"
	);
	assert!(
		fc_part["functionCall"].get("id").is_none(),
		"raw tool_call_id (with embedded signature) must not leak to the Vertex functionCall"
	);
}

#[rstest::rstest]
#[case::both_signed("a__thought__first", Some("first"))]
#[case::only_second_signed("a", None)]
fn thought_signatures_stay_with_calls_that_share_a_base_id(
	#[case] first_id: &str,
	#[case] first_signature: Option<&str>,
) {
	let g = to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [
			{ "role": "user", "content": "x" },
			{ "role": "assistant", "content": null, "tool_calls": [
				{ "id": first_id, "type": "function",
					"function": { "name": "one", "arguments": "{}" } },
				{ "id": "a__thought__second", "type": "function",
					"function": { "name": "two", "arguments": "{}" } }
			]},
			{ "role": "tool", "tool_call_id": "a__thought__second", "content": "second result" },
			{ "role": "tool", "tool_call_id": first_id, "content": "first result" }
		]
	}));
	let parts = &g["contents"][1]["parts"];
	assert_eq!(parts[0]["thoughtSignature"].as_str(), first_signature);
	assert_eq!(parts[1]["thoughtSignature"], "second");
	assert_eq!(
		g["contents"][2]["parts"],
		json!([
			{"functionResponse": {"name": "one", "response": {"content": "first result"}}},
			{"functionResponse": {"name": "two", "response": {"content": "second result"}}}
		])
	);
}

#[test]
fn thought_signatures_stay_with_calls_that_share_a_native_id() {
	let decoded = resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "id": "a", "name": "one", "args": {} }, "thoughtSignature": "first" },
			{ "functionCall": { "id": "a", "name": "two", "args": {} }, "thoughtSignature": "second" }
		]}, "finishReason": "STOP" }]
	}));
	let calls = &decoded["choices"][0]["message"]["tool_calls"];
	assert_eq!(calls[0]["id"], "a__thought__first");
	assert_eq!(calls[1]["id"], "a__thought__second");
}

#[test]
fn thought_signature_parallel_first_only_round_trips() {
	// Gemini 3 attaches a thoughtSignature to (often only) the first of several parallel calls
	// (js-genai #1275). Contract is faithful passthrough: we re-send exactly what we received, a
	// signature for call 0 and NONE for call 1 - we never synthesize a missing one. Same function
	// name twice also pins order, which is load-bearing once `id` is stripped (Vertex correlates
	// functionResponse to functionCall positionally).
	let sig = "CqUBAbc123def456GHI789jklMNOpqrSTUvwxYZ0123456789+/aBcDeFgHiJkLmNoPqRsTuVwXyZ==";

	let decoded = resp(json!({
		"responseId": "resp-1",
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "name": "get_weather", "args": { "city": "Columbus" } },
				"thoughtSignature": sig },
			{ "functionCall": { "name": "get_weather", "args": { "city": "Berlin" } } }
		]}, "finishReason": "STOP" }]
	}));
	let calls = decoded["choices"][0]["message"]["tool_calls"]
		.as_array()
		.expect("tool_calls");
	assert_eq!(calls.len(), 2);
	let id0 = calls[0]["id"].as_str().expect("id0").to_string();
	let id1 = calls[1]["id"].as_str().expect("id1").to_string();
	assert!(id0.contains(sig), "first call id must embed its signature");
	assert!(
		!id1.contains(sig),
		"second call received no signature; its id must stay plain (no synthesis)"
	);

	// Client echoes only standard fields + the tool results, in order.
	let g = to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [
			{ "role": "user", "content": "weather in Columbus and Berlin?" },
			{ "role": "assistant", "content": null, "tool_calls": [
				{ "id": id0, "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"city\":\"Columbus\"}" } },
				{ "id": id1, "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"city\":\"Berlin\"}" } }
			]},
			{ "role": "tool", "tool_call_id": id0, "name": "get_weather", "content": "{\"temp\":15}" },
			{ "role": "tool", "tool_call_id": id1, "name": "get_weather", "content": "{\"temp\":9}" }
		]
	}));

	let model_parts = g["contents"][1]["parts"].as_array().expect("model parts");
	assert_eq!(model_parts.len(), 2);
	// Order preserved (Columbus before Berlin), signature only on the call that had one.
	assert_eq!(model_parts[0]["functionCall"]["args"]["city"], "Columbus");
	assert_eq!(
		model_parts[0]["thoughtSignature"], sig,
		"first call must carry its recovered signature"
	);
	assert!(model_parts[0]["functionCall"].get("id").is_none());
	assert_eq!(model_parts[1]["functionCall"]["args"]["city"], "Berlin");
	assert!(
		model_parts[1].get("thoughtSignature").is_none(),
		"second call had no signature; must not synthesize or emit an empty one"
	);
	assert!(model_parts[1]["functionCall"].get("id").is_none());

	// functionResponse order must mirror the calls (positional correlation, no id).
	let responses: Vec<&Value> = g["contents"][2]["parts"]
		.as_array()
		.expect("response parts")
		.iter()
		.filter_map(|p| p.get("functionResponse"))
		.collect();
	assert_eq!(responses.len(), 2);
	assert_eq!(responses[0]["response"]["content"], "{\"temp\":15}");
	assert_eq!(responses[1]["response"]["content"], "{\"temp\":9}");
	assert!(responses[0].get("id").is_none());
}

#[test]
fn out_of_order_tool_results_reorder_to_call_order() {
	// Vertex rejects `id` and correlates functionResponse to functionCall positionally, so for
	// parallel calls to the SAME function name the tool results must be re-ordered to match the
	// assistant's tool_calls order. An OpenAI client may return `tool` messages in any order (the
	// linkage is tool_call_id); without reordering, Columbus's result would feed the Berlin call.
	let g = to_gemini(json!({
		"model": "gemini-2.5-pro",
		"messages": [
			{ "role": "user", "content": "weather in Columbus and Berlin?" },
			{ "role": "assistant", "content": null, "tool_calls": [
				{ "id": "call_a", "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"city\":\"Columbus\"}" } },
				{ "id": "call_b", "type": "function",
					"function": { "name": "get_weather", "arguments": "{\"city\":\"Berlin\"}" } }
			]},
			// Returned in REVERSE of the call order (allowed by the OpenAI spec).
			{ "role": "tool", "tool_call_id": "call_b", "name": "get_weather", "content": "{\"temp\":9}" },
			{ "role": "tool", "tool_call_id": "call_a", "name": "get_weather", "content": "{\"temp\":15}" }
		]
	}));

	// Calls retain tool_calls order.
	let calls = g["contents"][1]["parts"].as_array().expect("model parts");
	assert_eq!(calls[0]["functionCall"]["args"]["city"], "Columbus");
	assert_eq!(calls[1]["functionCall"]["args"]["city"], "Berlin");

	// Responses must be reordered to match: call_a (Columbus, temp 15) first, call_b (Berlin) second.
	let responses: Vec<&Value> = g["contents"][2]["parts"]
		.as_array()
		.expect("response parts")
		.iter()
		.filter_map(|p| p.get("functionResponse"))
		.collect();
	assert_eq!(responses.len(), 2);
	assert_eq!(
		responses[0]["response"]["content"], "{\"temp\":15}",
		"call_a (Columbus) result must come first to match the call order"
	);
	assert_eq!(responses[1]["response"]["content"], "{\"temp\":9}");
	assert!(responses[0].get("id").is_none());
}

// ---------- Request: generationConfig / structured outputs / thinking ----------

#[test]
fn response_format_json_schema_passes_through_to_response_json_schema() {
	let schema = json!({ "type": "object", "properties": { "a": { "type": "string" } } });
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"response_format": { "type": "json_schema", "json_schema": {
			"name": "out", "strict": true,
			"schema": schema
		}}
	}));
	assert_eq!(
		g["generationConfig"]["responseMimeType"],
		"application/json"
	);
	// The raw schema passes through verbatim; the wrapper fields (name/strict) are dropped.
	assert_eq!(g["generationConfig"]["responseJsonSchema"], schema);
	assert!(
		g["generationConfig"].get("responseSchema").is_none(),
		"the legacy responseSchema must not be set"
	);
}

#[test]
fn response_format_json_object_sets_mime_only() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"response_format": { "type": "json_object" }
	}));
	assert_eq!(
		g["generationConfig"]["responseMimeType"],
		"application/json"
	);
	assert!(g["generationConfig"].get("responseJsonSchema").is_none());
}

/// `responseJsonSchema` natively supports $defs/$ref/additionalProperties, so a Pydantic-style
/// schema passes through verbatim — no inlining, no key stripping.
#[test]
fn response_format_passes_pydantic_defs_and_refs_through() {
	let schema = json!({
		"$defs": {
			"CalendarEvent": {
				"additionalProperties": false,
				"properties": {
					"name": { "title": "Name", "type": "string" },
					"date": { "title": "Date", "type": "string" },
					"participants": { "items": { "type": "string" }, "title": "Participants", "type": "array" }
				},
				"required": ["name", "date", "participants"],
				"title": "CalendarEvent",
				"type": "object"
			}
		},
		"additionalProperties": false,
		"properties": {
			"events": { "items": { "$ref": "#/$defs/CalendarEvent" }, "title": "Events", "type": "array" }
		},
		"required": ["events"],
		"title": "EventsList",
		"type": "object"
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

/// A real-world Pydantic payload exercising every construct the legacy `responseSchema` normalizer
/// had to rewrite: top-level `$defs`, a `$ref` nested under `anyOf[0].items`, two `{type: null}`
/// anyOf branches, `default`, and `additionalProperties: false`. All of it is valid JSON Schema,
/// so `responseJsonSchema` carries it verbatim.
#[test]
fn response_format_passes_real_dialog_question_schema_through() {
	let schema = json!({
		"$defs": {
			"SelectOption": {
				"description": "A single option for select/multi_select/boolean questions.",
				"properties": {
					"id": { "title": "Id", "type": "string" },
					"label": { "title": "Label", "type": "string" }
				},
				"required": ["id", "label"],
				"title": "SelectOption",
				"type": "object",
				"additionalProperties": false
			}
		},
		"properties": {
			"information_id": { "enum": ["2l8I2VKmjQ"], "title": "Information Id", "type": "string" },
			"question_text": { "title": "Question Text", "type": "string" },
			"question_type": {
				"enum": ["select", "multi_select", "boolean", "number", "string", "address", "timespan"],
				"title": "Question Type",
				"type": "string"
			},
			"options": {
				"anyOf": [
					{ "items": { "$ref": "#/$defs/SelectOption" }, "type": "array" },
					{ "type": "null" }
				],
				"default": null,
				"title": "Options"
			},
			"copy_value_from": {
				"anyOf": [{ "type": "string" }, { "type": "null" }],
				"default": null,
				"title": "Copy Value From"
			}
		},
		"required": ["copy_value_from", "information_id", "options", "question_text", "question_type"],
		"title": "DialogQuestionDynamic",
		"type": "object",
		"additionalProperties": false
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

/// Translate a request whose `response_format` wraps `schema`; return the egress
/// `responseJsonSchema` (raw pass-through).
fn response_json_schema(schema: Value) -> Value {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"response_format": {
			"type": "json_schema",
			"json_schema": { "name": "T", "strict": true, "schema": schema }
		}
	}));
	g["generationConfig"]["responseJsonSchema"].clone()
}

/// Tool parameters egress as `parametersJsonSchema`: `allOf` is flattened into its parent and
/// `const` becomes a single-value `enum`, at any depth; every other keyword passes through. A
/// multi-member `allOf` inlines its `$ref` members so their fields merge; a lone one keeps its `$ref`.
#[test]
fn tool_parameters_flatten_allof_and_rewrite_const() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "T", "parameters": {
			"$defs": {
				"Click": {
					"type": "object",
					"properties": { "kind": { "const": "click" }, "x": { "type": ["integer", "null"] } },
					"additionalProperties": false
				},
				"A": { "properties": { "a": { "type": "string" } }, "required": ["a"] }
			},
			"type": "object",
			"allOf": [
				{ "$ref": "#/$defs/A" },
				{ "properties": { "b": { "type": "integer", "enum": [1, 2] } }, "required": ["b"] }
			],
			"properties": {
				"event": { "allOf": [{ "$ref": "#/$defs/Click" }], "description": "the event" }
			}
		} } }]
	}));
	assert_eq!(
		g["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
		json!({
			"$defs": {
				"Click": {
					"type": "object",
					"properties": { "kind": { "enum": ["click"] }, "x": { "type": ["integer", "null"] } },
					"additionalProperties": false
				},
				"A": { "properties": { "a": { "type": "string" } }, "required": ["a"] }
			},
			"type": "object",
			"properties": {
				"event": { "$ref": "#/$defs/Click", "description": "the event" },
				"a": { "type": "string" },
				"b": { "type": "integer", "enum": [1, 2] }
			},
			"required": ["a", "b"]
		})
	);
}

/// Each `$defs` entry is normalized independently of the root, so a composition reused there is
/// inlined again; a lone `allOf` `$ref` beside the parent's own `$ref` is inlined; nested `allOf`s
/// from several members all merge; a target reached twice through one node is merged once.
#[test]
fn tool_parameters_allof_refs_are_not_dropped() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "T", "parameters": {
			"$defs": {
				"A": { "properties": { "a": { "type": "string" } }, "required": ["a"] },
				"B": { "properties": { "b": { "type": "string" } }, "required": ["b"] },
				"C": { "allOf": [{ "$ref": "#/$defs/A" }, { "$ref": "#/$defs/B" }] },
				"D": { "$ref": "#/$defs/A", "allOf": [{ "$ref": "#/$defs/B" }] },
				"E": { "allOf": [{ "allOf": [{ "$ref": "#/$defs/A" }] }, { "allOf": [{ "$ref": "#/$defs/B" }] }] },
				"L": { "allOf": [{ "$ref": "#/$defs/A" }, { "properties": { "l": { "type": "string" } } }] },
				"R": { "allOf": [{ "$ref": "#/$defs/A" }, { "properties": { "r": { "type": "string" } } }] },
				"F": { "allOf": [{ "$ref": "#/$defs/L" }, { "$ref": "#/$defs/R" }] }
			},
			"type": "object",
			"allOf": [{ "$ref": "#/$defs/A" }, { "$ref": "#/$defs/B" }]
		} } }]
	}));
	assert_eq!(
		g["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
		json!({
			"$defs": {
				"A": { "properties": { "a": { "type": "string" } }, "required": ["a"] },
				"B": { "properties": { "b": { "type": "string" } }, "required": ["b"] },
				"C": {
					"properties": { "a": { "type": "string" }, "b": { "type": "string" } },
					"required": ["a", "b"]
				},
				"D": { "$ref": "#/$defs/A", "properties": { "b": { "type": "string" } }, "required": ["b"] },
				"E": {
					"properties": { "a": { "type": "string" }, "b": { "type": "string" } },
					"required": ["a", "b"]
				},
				"L": {
					"properties": { "a": { "type": "string" }, "l": { "type": "string" } },
					"required": ["a"]
				},
				"R": {
					"properties": { "a": { "type": "string" }, "r": { "type": "string" } },
					"required": ["a"]
				},
				"F": {
					"properties": {
						"a": { "type": "string" },
						"l": { "type": "string" },
						"r": { "type": "string" }
					},
					"required": ["a"]
				}
			},
			"type": "object",
			"properties": { "a": { "type": "string" }, "b": { "type": "string" } },
			"required": ["a", "b"]
		})
	);
}

// Case 1: additionalProperties: false must be preserved at every level (responseJsonSchema
// supports it natively).
#[test]
fn response_json_schema_preserves_additional_properties_false() {
	let s = response_json_schema(json!({
		"type": "object",
		"additionalProperties": false,
		"properties": {
			"inner": {
				"type": "object",
				"additionalProperties": false,
				"properties": { "a": { "type": "string" } }
			}
		}
	}));
	assert_eq!(
		s["additionalProperties"], false,
		"top-level additionalProperties: false must be preserved: {s}"
	);
	assert_eq!(
		s["properties"]["inner"]["additionalProperties"], false,
		"nested additionalProperties: false must be preserved: {s}"
	);
}

// Case 5: string formats pass through to Gemini.
#[test]
fn response_json_schema_keeps_formats() {
	let schema = json!({
		"type": "object",
		"additionalProperties": false,
		"properties": {
			"when": { "type": "string", "format": "date-time" },
			"day": { "type": "string", "format": "date" },
			"at": { "type": "string", "format": "time" },
			"id": { "type": "string", "format": "uuid" },
			"mail": { "type": "string", "format": "email" },
			"big": { "type": "integer", "format": "int64" }
		}
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

// Case 11: Dict[str, X] emits a typed `additionalProperties` schema. responseJsonSchema supports
// it natively, so both the boolean false form and the Schema-object form pass through.
#[test]
fn response_json_schema_preserves_open_dict_additional_properties() {
	let s = response_json_schema(json!({
		"type": "object",
		"additionalProperties": false,
		"properties": {
			"meta": { "type": "object", "additionalProperties": { "type": "string" } }
		}
	}));
	assert_eq!(
		s["additionalProperties"], false,
		"top-level additionalProperties: false must be preserved: {s}"
	);
	assert_eq!(
		s["properties"]["meta"]["additionalProperties"]["type"], "string",
		"Schema-object form of additionalProperties must be preserved: {s}"
	);
}

// Case 11b: Dict[str, Model] puts a $ref under additionalProperties. responseJsonSchema resolves
// $defs/$ref server-side, so both pass through untouched.
#[test]
fn response_json_schema_keeps_ref_under_additional_properties() {
	let schema = json!({
		"$defs": {
			"Person": {
				"type": "object",
				"properties": { "name": { "type": "string" } },
				"required": ["name"]
			}
		},
		"type": "object",
		"properties": {
			"people": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Person" } }
		}
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

// Case 11c: Dict[str, Optional[str]] puts an anyOf null branch under additionalProperties.
// `{"type": "null"}` is valid JSON Schema, so responseJsonSchema carries it verbatim.
#[test]
fn response_json_schema_keeps_native_null_unions() {
	let schema = json!({
		"type": "object",
		"properties": {
			"meta": {
				"type": "object",
				"additionalProperties": { "anyOf": [{ "type": "string" }, { "type": "null" }] }
			}
		}
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

// Case 11d: an empty-object additionalProperties means "anything goes" and passes through as-is.
#[test]
fn response_json_schema_leaves_empty_additional_properties_alone() {
	let s = response_json_schema(json!({
		"type": "object",
		"properties": { "meta": { "type": "object", "additionalProperties": {} } }
	}));
	assert_eq!(
		s["properties"]["meta"]["additionalProperties"],
		json!({}),
		"empty additionalProperties must stay empty: {s}"
	);
}

#[test]
fn reasoning_effort_maps_to_thinking_level_on_gemini_3() {
	let g = to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [{ "role": "user", "content": "x" }],
		"reasoning_effort": "high"
	}));
	assert_eq!(
		g["generationConfig"]["thinkingConfig"]["thinkingLevel"],
		"high"
	);
}

#[test]
fn reasoning_effort_maps_to_thinking_level_on_gemma_4() {
	// Gemma 4 on the Gemini API only supports the binary `minimal` (off) / `high` (on)
	// thinking levels and rejects thinkingBudget with "Thinking budget is not supported
	// for this model." (agentgateway#4148). `none` maps to `minimal` because omitting
	// thinkingConfig leaves Gemma 4 thinking enabled. Matching is by family substring,
	// so any gemma-4-* variant (including a `models/` prefix) takes this path.
	// Full Gemma 4 family as documented, plus a `models/`-prefixed variant to prove
	// matching is by family substring rather than exact model id.
	for model in [
		"gemma-4-e2b-it",
		"gemma-4-e4b-it",
		"gemma-4-26b-a4b-it",
		"gemma-4-31b-it",
		"models/gemma-4-31b-it",
	] {
		for (effort, level) in [
			("none", "minimal"),
			("minimal", "minimal"),
			("low", "minimal"),
			("medium", "high"),
			("high", "high"),
			("xhigh", "high"),
			("max", "high"),
		] {
			let g = to_gemini(json!({
				"model": model,
				"messages": [{ "role": "user", "content": "x" }],
				"reasoning_effort": effort
			}));
			let tc = &g["generationConfig"]["thinkingConfig"];
			assert_eq!(tc["thinkingLevel"], level, "{model} effort={effort}: {g}");
			assert!(
				tc.get("thinkingBudget").is_none(),
				"{model} effort={effort} must not send thinkingBudget: {g}"
			);
		}
	}
}

#[test]
fn reasoning_effort_maps_to_thinking_level_on_gemini_4() {
	// Gemini 4 (e.g. gemini-4-argon) rejects the legacy numeric thinkingBudget
	// ("Thinking budget is not supported for this model. Use thinkingLevel
	// instead.") and supports low/medium/high but has no `minimal` level, so
	// `minimal` clamps up to `low`.
	for (effort, level) in [
		("minimal", "low"),
		("low", "low"),
		("medium", "medium"),
		("high", "high"),
		("xhigh", "high"),
		("max", "high"),
	] {
		let g = to_gemini(json!({
			"model": "gemini-4-argon",
			"messages": [{ "role": "user", "content": "x" }],
			"reasoning_effort": effort
		}));
		let tc = &g["generationConfig"]["thinkingConfig"];
		assert_eq!(tc["thinkingLevel"], level, "effort={effort}: {g}");
		assert!(
			tc.get("thinkingBudget").is_none(),
			"effort={effort} must not send thinkingBudget: {g}"
		);
	}
}

#[test]
fn reasoning_effort_none_omits_thinking_config_on_gemini_4() {
	// Gemini 4 has no off level, so `none` keeps the default behavior of
	// omitting thinkingConfig instead of sending an unsupported `minimal`.
	let g = to_gemini(json!({
		"model": "gemini-4-argon",
		"messages": [{ "role": "user", "content": "x" }],
		"reasoning_effort": "none"
	}));
	let gc = g.get("generationConfig");
	assert!(gc.is_none() || gc.unwrap().get("thinkingConfig").is_none());
}

#[test]
fn reasoning_effort_maps_to_thinking_budget_on_gemini_25() {
	for (effort, budget) in [("high", 4096), ("xhigh", 8192), ("max", 16384)] {
		let g = to_gemini(json!({
			"model": "gemini-2.5-flash",
			"messages": [{ "role": "user", "content": "x" }],
			"reasoning_effort": effort
		}));
		assert_eq!(
			g["generationConfig"]["thinkingConfig"]["thinkingBudget"],
			budget
		);
	}
}

#[test]
fn reasoning_effort_none_omits_thinking_config() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"reasoning_effort": "none"
	}));
	let gc = g.get("generationConfig");
	assert!(gc.is_none() || gc.unwrap().get("thinkingConfig").is_none());
}

// ---------- Request: cachedContent / labels ----------

#[test]
fn cached_content_strips_conflicting_fields() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "system", "content": "sys" }, { "role": "user", "content": "x" }],
		"tools": [{ "type": "function", "function": { "name": "f" } }],
		"tool_choice": "auto",
		"cachedContent": "projects/p/locations/l/cachedContents/abc"
	}));
	assert_eq!(
		g["cachedContent"],
		"projects/p/locations/l/cachedContents/abc"
	);
	assert!(g.get("systemInstruction").is_none() || g["systemInstruction"].is_null());
	assert!(g["tools"].as_array().map(|a| a.is_empty()).unwrap_or(true));
	assert!(g.get("toolConfig").is_none() || g["toolConfig"].is_null());
}

#[test]
fn labels_pass_through_at_top_level() {
	let g = to_gemini(json!({
		"model": "gemini-2.5-flash",
		"messages": [{ "role": "user", "content": "x" }],
		"labels": { "team": "ai" }
	}));
	assert_eq!(g["labels"]["team"], "ai");
}

// ---------- Response: content / reasoning / tool calls ----------

#[test]
fn response_reasoning_keys_off_thought_flag_only() {
	// Reasoning is identified solely by `thought: true`. A plain text part is content even if it
	// happens to start with "THOUGHT:" (no literal-prefix heuristic).
	let r = resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "text": "the plan", "thought": true },
			{ "text": "THOUGHT: not a marker" }
		]}, "finishReason": "STOP" }]
	}));
	assert_eq!(r["choices"][0]["message"]["reasoning_content"], "the plan");
	assert_eq!(
		r["choices"][0]["message"]["content"], "THOUGHT: not a marker",
		"a literal THOUGHT: prefix without the thought flag must stay as content"
	);
}

#[test]
fn response_joins_thoughts_split_by_text() {
	let r = resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "text": "alpha", "thought": true },
			{ "text": "middle" },
			{ "text": "beta", "thought": true }
		]}, "finishReason": "STOP" }]
	}));
	assert_eq!(r["choices"][0]["message"]["reasoning_content"], "alphabeta");
	assert_eq!(r["choices"][0]["message"]["content"], "middle");
}

#[test]
fn response_synthesizes_tool_call_id_when_absent() {
	let r = resp(json!({
		"responseId": "resp-abc",
		"candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "name": "a", "args": {} } },
			{ "functionCall": { "name": "a", "args": {} } }
		]}, "finishReason": "STOP" }]
	}));
	let calls = r["choices"][0]["message"]["tool_calls"].as_array().unwrap();
	// Parallel identical calls get distinct positional ids.
	assert_eq!(calls[0]["id"], "call_resp-abc_0");
	assert_eq!(calls[1]["id"], "call_resp-abc_1");
}

#[test]
fn response_grounding_becomes_url_citations() {
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [{ "text": "The policy rate is 2.5%. The next meeting is in January." }] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"webSearchQueries": ["policy rate"],
				"groundingChunks": [
					{ "web": { "uri": "https://a.example", "title": "a.example" } },
					{ "web": { "uri": "https://b.example", "title": "b.example" } },
					{ "retrievedContext": { "uri": "gs://bucket/doc" } }
				],
				"groundingSupports": [
					{ "segment": { "startIndex": 0, "endIndex": 24 }, "groundingChunkIndices": [0, 1] },
					{ "segment": { "startIndex": 25, "endIndex": 56 }, "groundingChunkIndices": [2] }
				]
			}
		}]
	}));
	assert_eq!(
		r["choices"][0]["message"]["annotations"],
		json!([
			{ "type": "url_citation", "url_citation": {
				"url": "https://a.example", "title": "a.example", "start_index": 0, "end_index": 24 } },
			{ "type": "url_citation", "url_citation": {
				"url": "https://b.example", "title": "b.example", "start_index": 0, "end_index": 24 } }
		]),
		"one citation per (support, chunk); chunks without `web` are skipped"
	);
	assert_eq!(
		r["choices"][0]["message"]["extra_properties"]["google"]["web_search_queries"],
		json!(["policy rate"])
	);
}

#[test]
fn response_grounding_offsets_follow_part_index() {
	// Offsets are UTF-8 bytes within the part `partIndex` names. The thought part is not in
	// `content`, and "—" is 3 bytes, so the second answer part starts at byte 23.
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [
				{ "text": "Look it up.", "thought": true },
				{ "text": "Rate: 2.5% — steady. " },
				{ "text": "Next meeting: January." }
			] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a.example" } }],
				"groundingSupports": [
					{ "segment": { "partIndex": 1, "endIndex": 22 }, "groundingChunkIndices": [0] },
					{ "segment": { "partIndex": 2, "startIndex": 14, "endIndex": 22 }, "groundingChunkIndices": [0] }
				]
			}
		}]
	}));
	let message = &r["choices"][0]["message"];
	let content = message["content"].as_str().unwrap();
	let spans: Vec<&str> = message["annotations"]
		.as_array()
		.unwrap()
		.iter()
		.map(|a| {
			let c = &a["url_citation"];
			&content
				[c["start_index"].as_u64().unwrap() as usize..c["end_index"].as_u64().unwrap() as usize]
		})
		.collect();
	assert_eq!(spans, ["Rate: 2.5% — steady.", "January."]);
}

#[test]
fn response_grounding_skips_unusable_citations() {
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [{ "text": "The policy rate is 2.5%." }] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"groundingChunks": [
					{ "web": { "uri": "", "title": "empty" } },
					{ "web": { "uri": "https://a.example", "title": "a.example" } }
				],
				"groundingSupports": [
					{ "segment": { "endIndex": 24 }, "groundingChunkIndices": [0, 5] },
					{ "groundingChunkIndices": [1] },
					{ "segment": { "startIndex": 3 }, "groundingChunkIndices": [1] },
					{ "segment": { "endIndex": 99 }, "groundingChunkIndices": [1] },
					{ "segment": { "partIndex": 4, "endIndex": 3 }, "groundingChunkIndices": [1] }
				]
			}
		}]
	}));
	assert!(
		r["choices"][0]["message"].get("annotations").is_none(),
		"empty URL, missing chunk, missing or out-of-range segment, missing part"
	);
}

#[test]
fn response_grounding_ignores_offsets_past_the_part() {
	// The bounds check must run before the part's offset is added, or this overflows.
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [{ "text": "a " }, { "text": "b" }] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a.example" } }],
				"groundingSupports": [{
					"segment": { "partIndex": 1, "startIndex": u64::MAX, "endIndex": 1 },
					"groundingChunkIndices": [0]
				}]
			}
		}]
	}));
	assert!(r["choices"][0]["message"].get("annotations").is_none());
}

#[test]
fn response_grounding_skips_offsets_inside_a_character() {
	// "—" spans bytes 6..9; an offset inside it cannot be used to slice `content`.
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [{ "text": "Rate: — steady." }] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a.example" } }],
				"groundingSupports": [{ "segment": { "startIndex": 7, "endIndex": 9 }, "groundingChunkIndices": [0] }]
			}
		}]
	}));
	assert!(r["choices"][0]["message"].get("annotations").is_none());
}

#[test]
fn malformed_search_queries_keep_citations() {
	let r = resp(json!({
		"candidates": [{
			"content": { "role": "model", "parts": [{ "text": "The policy rate is 2.5%." }] },
			"finishReason": "STOP",
			"groundingMetadata": {
				"webSearchQueries": null,
				"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a.example" } }],
				"groundingSupports": [{ "segment": { "endIndex": 24 }, "groundingChunkIndices": [0] }]
			}
		}]
	}));
	let message = &r["choices"][0]["message"];
	assert_eq!(message["annotations"].as_array().unwrap().len(), 1);
	assert!(message.get("extra_properties").is_none());
}

#[test]
fn response_without_grounding_has_no_annotations() {
	let r = resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [{ "text": "hi" }] }, "finishReason": "STOP" }]
	}));
	assert!(r["choices"][0]["message"].get("annotations").is_none());
	assert!(r["choices"][0]["message"].get("extra_properties").is_none());
}

fn grounded_candidate(url: &str, query: &str) -> Value {
	json!({
		"content": { "role": "model", "parts": [{ "text": "The policy rate is 2.5%." }] },
		"finishReason": "STOP",
		"groundingMetadata": {
			"webSearchQueries": [query],
			"groundingChunks": [{ "web": { "uri": url, "title": "t" } }],
			"groundingSupports": [{ "segment": { "endIndex": 24 }, "groundingChunkIndices": [0] }]
		}
	})
}

#[test]
fn response_grounding_per_candidate() {
	let r = resp(json!({ "candidates": [
		grounded_candidate("https://a.example", "first"),
		grounded_candidate("https://b.example", "second")
	]}));
	for (choice, url, query) in [
		(0, "https://a.example", "first"),
		(1, "https://b.example", "second"),
	] {
		let message = &r["choices"][choice]["message"];
		assert_eq!(message["annotations"][0]["url_citation"]["url"], url);
		assert_eq!(
			message["extra_properties"]["google"]["web_search_queries"],
			json!([query])
		);
	}
}

#[test]
fn response_grounding_skips_only_malformed_entries() {
	let mut candidate = grounded_candidate("https://a.example", "q");
	let metadata = &mut candidate["groundingMetadata"];
	metadata["groundingChunks"]
		.as_array_mut()
		.unwrap()
		.insert(0, json!({ "web": { "uri": 7 } }));
	metadata["groundingSupports"] = json!([
		{ "segment": { "startIndex": -1, "endIndex": 3 }, "groundingChunkIndices": [1] },
		{ "segment": { "endIndex": 24 }, "groundingChunkIndices": [0, 1] }
	]);
	let r = resp(json!({ "candidates": [candidate] }));
	assert_eq!(
		r["choices"][0]["message"]["annotations"],
		json!([{ "type": "url_citation", "url_citation": {
			"url": "https://a.example", "title": "t", "start_index": 0, "end_index": 24 } }]),
		"a malformed chunk keeps the index of the ones after it; a malformed support drops only itself"
	);
}

#[test]
fn rewritten_text_drops_citation_offsets() {
	let grounded = || {
		to_completions::translate_response(&gemini_response_bytes(json!({
			"candidates": [grounded_candidate("https://a.example", "q")]
		})))
		.expect("translate_response ok")
	};
	let message = |out: &dyn ResponseType| -> Value {
		serde_json::from_slice::<Value>(&out.serialize().unwrap()).unwrap()["choices"][0]["message"]
			.clone()
	};

	let mut unchanged = grounded();
	unchanged.visit_text_mut(&mut |_, _| {});
	assert!(message(unchanged.as_ref()).get("annotations").is_some());

	let mut masked = grounded();
	masked.visit_text_mut(&mut |_, text| *text = "x".into());
	assert!(message(masked.as_ref()).get("annotations").is_none());
	assert_eq!(
		message(masked.as_ref())["extra_properties"]["google"]["web_search_queries"],
		json!(["q"])
	);

	let mut replaced = grounded();
	let mut choices = replaced.to_webhook_choices();
	choices[0].message.content = "x".into();
	replaced.set_webhook_choices(choices).unwrap();
	assert!(message(replaced.as_ref()).get("annotations").is_none());
}

#[test]
fn web_search_drops_are_recorded() {
	let (_, drops) = crate::conversion::ir::capture_drops(|| {
		to_gemini(json!({
			"model": "gemini-2.5-flash", "messages": [{ "role": "user", "content": "x" }],
			"web_search_options": { "search_context_size": "low" },
			"cached_content": "cachedContents/example"
		}))
	});
	assert_eq!(
		serde_json::to_value(&drops).unwrap()["unsupported"],
		json!([
			"web_search_options.search_context_size",
			"web_search_options"
		])
	);
}

// ---------- Response: finishReason table / usage ----------

#[test]
fn finish_reason_mapping_table() {
	let cases = [
		("MAX_TOKENS", "length"),
		("SAFETY", "content_filter"),
		("RECITATION", "content_filter"),
		("LANGUAGE", "content_filter"),
		("BLOCKLIST", "content_filter"),
		("PROHIBITED_CONTENT", "content_filter"),
		("SPII", "content_filter"),
		("UNEXPECTED_TOOL_CALL", "content_filter"),
		("TOO_MANY_TOOL_CALLS", "content_filter"),
		("IMAGE_SAFETY", "content_filter"),
		("MALFORMED_FUNCTION_CALL", "stop"),
		("OTHER", "stop"),
		("FINISH_REASON_UNSPECIFIED", "stop"),
		("SOME_FUTURE_VALUE", "stop"),
	];
	for (gemini, openai) in cases {
		let r = resp(json!({
			"candidates": [{ "content": { "role": "model", "parts": [{ "text": "x" }] },
				"finishReason": gemini }]
		}));
		assert_eq!(
			r["choices"][0]["finish_reason"], openai,
			"{gemini} should map to {openai}"
		);
	}
}

#[test]
fn usage_maps_cached_and_reasoning_tokens() {
	let r = resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [{ "text": "x" }] },
			"finishReason": "STOP" }],
		"usageMetadata": {
			"promptTokenCount": 100, "candidatesTokenCount": 50, "totalTokenCount": 150,
			"cachedContentTokenCount": 30, "thoughtsTokenCount": 20
		}
	}));
	assert_eq!(r["usage"]["prompt_tokens_details"]["cached_tokens"], 30);
	assert_eq!(
		r["usage"]["completion_tokens_details"]["reasoning_tokens"],
		20
	);
}

#[test]
fn cel_usage_fields_match_usage_metadata() {
	// The CEL/log token fields (via to_llm_response) come from Gemini's usageMetadata, with
	// output normalized to the cross-provider convention: candidates + thoughts (Gemini
	// reports them disjointly, other providers include reasoning in output).
	let r = llm_resp(json!({
		"candidates": [{ "content": { "role": "model", "parts": [{ "text": "x" }] },
			"finishReason": "STOP" }],
		"usageMetadata": {
			"promptTokenCount": 100, "candidatesTokenCount": 50, "totalTokenCount": 170,
			"cachedContentTokenCount": 30, "thoughtsTokenCount": 20
		}
	}));
	assert_eq!(r.input_tokens, Some(100));
	assert_eq!(r.output_tokens, Some(70));
	assert_eq!(r.total_tokens, Some(170));
	assert_eq!(r.cached_input_tokens, Some(30));
	assert_eq!(r.reasoning_tokens, Some(20));
}

#[test]
fn reply_keeps_reported_total_tokens() {
	let reply = json!({
		"candidates": [{ "content": { "role": "model", "parts": [{ "text": "x" }] },
			"finishReason": "STOP" }],
		"usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 5, "totalTokenCount": 22 }
	});
	assert_eq!(resp(reply.clone())["usage"]["total_tokens"], 22);
	assert_eq!(llm_resp(reply).total_tokens, Some(22));
}

// ---------- Streaming ----------

/// Feed one Gemini stream chunk through the per-stream translator and return the
/// emitted OpenAI chunk as JSON (`None` when the chunk produces nothing).
fn stream_chunk(state: &mut to_completions::StreamState, v: Value) -> Option<Value> {
	let chunk: generate_content::GenerateContentResponse =
		serde_json::from_value(v).expect("valid gemini stream chunk");
	state
		.translate(&chunk)
		.map(|sr| serde_json::to_value(sr).expect("serialize stream response"))
}

#[test]
fn streaming_thought_and_answer_split() {
	let mut s = to_completions::StreamState::new();
	let c = stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": { "role": "model", "parts": [
			{ "text": "thinking", "thought": true },
			{ "text": "answer" }
		]}}]}),
	)
	.unwrap();
	assert_eq!(c["choices"][0]["delta"]["reasoning_content"], "thinking");
	assert_eq!(c["choices"][0]["delta"]["content"], "answer");
}

#[test]
fn streaming_tool_call_has_id_index_and_overrides_finish() {
	let mut s = to_completions::StreamState::new();
	let c = stream_chunk(
		&mut s,
		json!({
			"responseId": "r1",
			"candidates": [{ "content": { "role": "model", "parts": [
				{ "functionCall": { "name": "get_weather", "args": { "city": "Berlin" } } }
			]}, "finishReason": "STOP" }]
		}),
	)
	.unwrap();
	let tc = &c["choices"][0]["delta"]["tool_calls"][0];
	assert_eq!(tc["index"], 0);
	assert_eq!(tc["id"], "call_r1_0");
	assert_eq!(tc["function"]["name"], "get_weather");
	assert_eq!(tc["function"]["arguments"], "{\"city\":\"Berlin\"}");
	// STOP is overridden to tool_calls when the candidate carries a function call.
	assert_eq!(c["choices"][0]["finish_reason"], "tool_calls");
}

#[test]
fn streaming_preserves_native_tool_call_id() {
	let mut s = to_completions::StreamState::new();
	let c = stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "id": "fc_native", "name": "a", "args": {} } }
		]}}]}),
	)
	.unwrap();
	assert_eq!(c["choices"][0]["delta"]["tool_calls"][0]["id"], "fc_native");
}

#[test]
fn streaming_tool_call_id_embeds_thought_signature() {
	// Streaming must embed each functionCall's thoughtSignature into its tool_call id exactly like
	// the non-streaming path, or the next turn 400s ("Function call is missing a thought_signature
	// ... position N"). Parallel calls in one chunk mirror the production failure. Cf. litellm #16895.
	let sig0 = "STREAM_SIG_ZERO_abc123==";
	let sig1 = "STREAM_SIG_ONE_def456==";
	let mut s = to_completions::StreamState::new();
	let c = stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": { "role": "model", "parts": [
			{ "functionCall": { "name": "get_weather", "args": { "city": "Columbus" } },
				"thoughtSignature": sig0 },
			{ "functionCall": { "name": "get_weather", "args": { "city": "Berlin" } },
				"thoughtSignature": sig1 }
		]}}]}),
	)
	.unwrap();
	let tcs = c["choices"][0]["delta"]["tool_calls"]
		.as_array()
		.expect("tool_calls");
	assert_eq!(tcs.len(), 2);
	let id0 = tcs[0]["id"].as_str().expect("id0");
	let id1 = tcs[1]["id"].as_str().expect("id1");
	assert!(
		id0.contains(sig0),
		"first streamed tool_call id must embed its signature, got {id0:?}"
	);
	assert!(
		id1.contains(sig1),
		"second streamed tool_call id must embed its signature, got {id1:?}"
	);
}

#[test]
fn streaming_trailing_usage_chunk_has_empty_choices() {
	let mut s = to_completions::StreamState::new();
	// Consume the role on a content chunk, then a usage-only trailing chunk.
	stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "hi" }] } }] }),
	);
	let c = stream_chunk(
		&mut s,
		json!({ "usageMetadata": {
			"promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7,
			"thoughtsTokenCount": 1, "cachedContentTokenCount": 3
		}}),
	)
	.unwrap();
	assert!(c["choices"].as_array().unwrap().is_empty());
	assert_eq!(c["usage"]["prompt_tokens"], 5);
	// completion_tokens includes thoughts (OpenAI semantics); the breakdown stays in details.
	assert_eq!(c["usage"]["completion_tokens"], 3);
	assert_eq!(c["usage"]["total_tokens"], 7);
	assert_eq!(
		c["usage"]["completion_tokens_details"]["reasoning_tokens"],
		1
	);
	assert_eq!(c["usage"]["prompt_tokens_details"]["cached_tokens"], 3);
}

#[test]
fn streaming_usage_suppressed_on_interim_content_chunks() {
	let mut s = to_completions::StreamState::new();
	// Real Gemini shape: cumulative usageMetadata rides on an interim content chunk. The client must
	// not see usage there, or clients that sum per-chunk usage over-count.
	let c1 = stream_chunk(
		&mut s,
		json!({
			"candidates": [{ "content": { "role": "model", "parts": [{ "text": "hi" }] } }],
			"usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 1, "totalTokenCount": 6 }
		}),
	)
	.unwrap();
	assert!(
		c1["usage"].is_null(),
		"interim content chunk must not carry usage"
	);
	assert_eq!(c1["choices"][0]["delta"]["content"], "hi");

	// The final chunk (carrying finish_reason) surfaces the single, final cumulative usage.
	let c2 = stream_chunk(
		&mut s,
		json!({
			"candidates": [{ "content": { "role": "model", "parts": [{ "text": "!" }] },
				"finishReason": "STOP" }],
			"usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7 }
		}),
	)
	.unwrap();
	assert_eq!(c2["usage"]["total_tokens"], 7);
	assert_eq!(c2["choices"][0]["finish_reason"], "stop");
}

#[test]
fn response_json_schema_gets_no_property_ordering() {
	// Issue #4227 is fixed by responseJsonSchema itself: the schema must egress byte-for-byte,
	// with nothing injected.
	let schema = json!({
		"type": "object",
		"properties": {
			"name": { "type": "string" },
			"when": { "type": "string" }
		},
		"required": ["name"]
	});
	assert_eq!(response_json_schema(schema.clone()), schema);
}

// ---------- Native Gemini inbound: SSE passthrough with usage extraction ----------

mod passthrough {
	use std::sync::{Arc, Mutex};

	use http_body_util::BodyExt;

	use super::*;
	use crate::{
		CacheTokenConvention, InputFormat, LLMInfo, LLMRequest, LLMResponse, LogContentFields,
		StreamingUsageGuard, StreamingUsageReporter,
	};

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
				input_format: InputFormat::GenerateContent,
				cache_convention: CacheTokenConvention::pending(),
				request_model: "gemini-2.5-flash".into(),
				provider: "gcp.vertex_ai".into(),
				streaming: true,
				..Default::default()
			},
			response: LLMResponse::default(),
		}))
	}

	#[tokio::test]
	async fn passthrough_stream_forwards_bytes_and_extracts_final_usage() {
		// Cumulative usageMetadata on every chunk; the last SSE event carries the totals.
		let input = concat!(
			"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"reason\",\"thought\":true},{\"text\":\"Hel\"}]}}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":1,\"totalTokenCount\":8},",
			"\"modelVersion\":\"gemini-2.5-flash\",\"responseId\":\"r1\",\"someNewField\":true}\n\n",
			"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"lo\"}]},\"finishReason\":\"STOP\"}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":4,\"totalTokenCount\":13,\"thoughtsTokenCount\":2},",
			"\"modelVersion\":\"gemini-2.5-flash\",\"responseId\":\"r1\"}\n\n",
		);
		let captured = captured_info();
		let out = passthrough_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::new(Box::new(Capture(captured.clone()))),
			LogContentFields {
				completion: true,
				tool_calls: false,
			},
		)
		.collect()
		.await
		.expect("collect stream")
		.to_bytes();

		assert_eq!(
			out.as_ref(),
			input.as_bytes(),
			"stream must pass through byte-for-byte"
		);
		let info = captured.lock().unwrap();
		assert_eq!(info.response.input_tokens, Some(7));
		assert_eq!(
			info.response.output_tokens,
			Some(6),
			"last event wins; candidates + thoughts"
		);
		assert_eq!(info.response.total_tokens, Some(13));
		assert_eq!(info.response.reasoning_tokens, Some(2));
		assert_eq!(
			info.response.provider_model.as_deref(),
			Some("gemini-2.5-flash")
		);
		assert!(info.response.first_token.is_some());
		assert_eq!(
			info.response.completion,
			Some(vec!["Hello".to_string()]),
			"visible text accumulates across chunks, thought text excluded"
		);
	}

	#[tokio::test]
	async fn passthrough_stream_keeps_usage_from_before_disconnect() {
		// Simulates an early cut: only the first (interim) event arrives.
		let input = concat!(
			"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hi\"}]}}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":1,\"totalTokenCount\":8}}\n\n",
		);
		let captured = captured_info();
		let out = passthrough_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::new(Box::new(Capture(captured.clone()))),
			LogContentFields::default(),
		)
		.collect()
		.await
		.expect("collect stream")
		.to_bytes();

		assert_eq!(out.as_ref(), input.as_bytes());
		let info = captured.lock().unwrap();
		assert_eq!(info.response.input_tokens, Some(7));
		assert_eq!(info.response.output_tokens, Some(1));
		assert_eq!(info.response.total_tokens, Some(8));
		assert_eq!(
			info.response.completion, None,
			"completion logging disabled"
		);
	}

	fn body_from_frames(frames: &[&str]) -> agent_http::Body {
		let frames: Vec<Result<bytes::Bytes, std::convert::Infallible>> = frames
			.iter()
			.map(|f| Ok(bytes::Bytes::copy_from_slice(f.as_bytes())))
			.collect();
		agent_http::Body::from_stream(futures_util::stream::iter(frames))
	}

	async fn run_passthrough(body: agent_http::Body, captured: &Arc<Mutex<LLMInfo>>) -> bytes::Bytes {
		passthrough_stream(
			body,
			1024 * 1024,
			StreamingUsageGuard::new(Box::new(Capture(captured.clone()))),
			LogContentFields {
				completion: true,
				tool_calls: false,
			},
		)
		.collect()
		.await
		.expect("collect stream")
		.to_bytes()
	}

	/// Real Vertex chunking splits SSE events across TCP frames; the passthrough must reassemble
	/// events for usage extraction without altering what the client receives.
	#[tokio::test]
	async fn passthrough_stream_reassembles_events_split_across_frames() {
		let frames = [
			"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hel\"}]}}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":1,\"totalTokenCount\":8},",
			"\"modelVersion\":\"gemini-2.5-flash\"}\n",
			"\ndata: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[",
			"{\"functionCall\":{\"name\":\"get_weather\",\"id\":\"fc_1\",\"args\":{\"city\":\"Berlin\"}},",
			"\"thoughtSignature\":\"sig\"},{\"text\":\"lo\"}]},\"finishReason\":\"STOP\"}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":5,\"totalTokenCount\":12}}\n\n",
		];
		let captured = captured_info();
		let out = run_passthrough(body_from_frames(&frames), &captured).await;

		assert_eq!(out.as_ref(), frames.concat().as_bytes());
		let info = captured.lock().unwrap();
		assert_eq!(info.response.output_tokens, Some(5));
		assert_eq!(info.response.total_tokens, Some(12));
		assert_eq!(info.response.completion, Some(vec!["Hello".to_string()]));
	}

	/// An unparseable event must not poison the stream: the bytes still reach the client and the
	/// usage from the events around it is still recorded.
	#[tokio::test]
	async fn passthrough_stream_tolerates_malformed_events() {
		let input = concat!(
			"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hi\"}]}}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":1,\"totalTokenCount\":8}}\n\n",
			"data: {not json at all\n\n",
			"data: {\"candidates\":[{\"finishReason\":\"STOP\"}],",
			"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":2,\"totalTokenCount\":9}}\n\n",
		);
		let captured = captured_info();
		let out = run_passthrough(agent_http::Body::from(input), &captured).await;

		assert_eq!(out.as_ref(), input.as_bytes());
		let info = captured.lock().unwrap();
		assert_eq!(info.response.total_tokens, Some(9), "last valid event wins");
		assert_eq!(info.response.completion, Some(vec!["Hi".to_string()]));
	}

	/// A body that never completes an SSE event — the JSON-array variant Google serves without
	/// `alt=sse`, or a stream cut mid-event — surfaces as a stream error at EOF rather than as a
	/// silently-truncated success. Same strict `json_passthrough` behaviour as the completions,
	/// messages, and responses passthroughs; requests are what keep it unreachable, since
	/// `process_gemini_request` rejects `:streamGenerateContent` without `alt=sse` with a 400.
	#[tokio::test]
	async fn passthrough_stream_errors_on_bodies_that_are_not_sse() {
		let non_sse = r#"[{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}]}]"#;
		let truncated = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\"";
		for input in [non_sse, truncated] {
			let captured = captured_info();
			let err = passthrough_stream(
				agent_http::Body::from(input),
				1024 * 1024,
				StreamingUsageGuard::new(Box::new(Capture(captured.clone()))),
				LogContentFields::default(),
			)
			.collect()
			.await
			.expect_err("a body with no complete SSE event must not report success");
			assert!(
				err.to_string().contains("input ended inside an SSE event"),
				"{err}"
			);
			assert_eq!(captured.lock().unwrap().response.total_tokens, None);
		}
	}
}

#[rstest::rstest]
#[case::snake_case("thinking_config", json!({ "thinkingBudget": 0 }))]
#[case::camel_case("thinkingConfig", json!({ "includeThoughts": true }))]
fn explicit_thinking_config_passes_through(#[case] field: &str, #[case] config: Value) {
	let mut body = json!({
		"model": "gemini-2.5-pro",
		"messages": [{ "role": "user", "content": "x" }],
		"reasoning_effort": "high"
	});
	body[field] = config.clone();
	let g = to_gemini(body);
	assert_eq!(g["generationConfig"]["thinkingConfig"], config);
}

#[test]
fn reply_without_candidates_or_block_stops() {
	let r = resp(json!({ "candidates": [], "modelVersion": "gemini-2.5-pro" }));
	assert_eq!(r["choices"][0]["finish_reason"], "stop");
	assert_eq!(r["choices"][0]["message"]["content"], "");
}

#[test]
fn streaming_grounding_arrives_with_finish_reason() {
	let mut s = to_completions::StreamState::new();
	let text = |t: &str| json!({ "role": "model", "parts": [{ "text": t }] });
	let first = stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": text("Rates: ") }] }),
	)
	.unwrap();
	// Gemini can attach the metadata before the finish reason; it waits for the finish.
	let second = stream_chunk(
		&mut s,
		json!({ "candidates": [{
			"content": text("The policy rate is 2.5%."),
			"groundingMetadata": {
				"webSearchQueries": ["policy rate"],
				"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a" } }],
				"groundingSupports": [
					{ "segment": { "startIndex": 7, "endIndex": 31 }, "groundingChunkIndices": [0] }
				]
			}
		}]}),
	)
	.unwrap();
	for chunk in [&first, &second] {
		assert!(chunk["choices"][0]["delta"].get("annotations").is_none());
	}
	let last = stream_chunk(
		&mut s,
		json!({ "candidates": [{ "content": text(""), "finishReason": "STOP" }] }),
	)
	.unwrap();
	let delta = &last["choices"][0]["delta"];
	// Offsets count within all the streamed text, as in Vertex's OpenAI-compatible stream.
	assert_eq!(
		delta["annotations"],
		json!([{ "type": "url_citation", "url_citation": {
			"url": "https://a.example", "title": "a", "start_index": 7, "end_index": 31
		}}])
	);
	assert_eq!(
		delta["extra_properties"]["google"]["web_search_queries"],
		json!(["policy rate"])
	);
	assert_eq!(last["choices"][0]["finish_reason"], "stop");
}

#[test]
fn streaming_follows_the_first_answer_by_index() {
	let mut s = to_completions::StreamState::new();
	let answer = |index: u32, text: &str| json!({ "index": index, "content": { "role": "model", "parts": [{ "text": text }] } });
	let first = stream_chunk(
		&mut s,
		json!({ "candidates": [answer(0, "aaa"), answer(1, "bbb")] }),
	)
	.unwrap();
	assert_eq!(first["choices"][0]["delta"]["content"], "aaa");
	let grounded = |index: u32, url: &str| {
		let mut candidate = answer(index, "");
		candidate["finishReason"] = json!("STOP");
		candidate["groundingMetadata"] = json!({
			"groundingChunks": [{ "web": { "uri": url, "title": "t" } }],
			"groundingSupports": [{ "segment": { "endIndex": 3 }, "groundingChunkIndices": [0] }]
		});
		candidate
	};
	let last = stream_chunk(
		&mut s,
		json!({ "candidates": [
			grounded(1, "https://second.example"),
			grounded(0, "https://first.example")
		]}),
	)
	.unwrap();
	let annotations = &last["choices"][0]["delta"]["annotations"];
	assert_eq!(annotations.as_array().unwrap().len(), 1);
	assert_eq!(
		annotations[0]["url_citation"]["url"],
		"https://first.example"
	);
}

#[test]
fn streaming_partial_grounding_keeps_earlier_fields() {
	for (later, queries) in [
		(json!({ "webSearchQueries": ["later"] }), "later"),
		(json!({}), "earlier"),
		(Value::Null, "earlier"),
		(
			json!({ "groundingChunks": null, "webSearchQueries": null }),
			"earlier",
		),
	] {
		let mut s = to_completions::StreamState::new();
		stream_chunk(
			&mut s,
			json!({ "candidates": [{
				"content": { "role": "model", "parts": [{ "text": "abc" }] },
				"groundingMetadata": {
					"webSearchQueries": ["earlier"],
					"groundingChunks": [{ "web": { "uri": "https://a.example", "title": "a" } }],
					"groundingSupports": [{ "segment": { "endIndex": 3 }, "groundingChunkIndices": [0] }]
				}
			}]}),
		)
		.unwrap();
		let last = stream_chunk(
			&mut s,
			json!({ "candidates": [{
				"content": { "role": "model", "parts": [{ "text": "" }] },
				"finishReason": "STOP",
				"groundingMetadata": later
			}]}),
		)
		.unwrap();
		let delta = &last["choices"][0]["delta"];
		assert_eq!(delta["annotations"].as_array().unwrap().len(), 1, "{later}");
		assert_eq!(
			delta["extra_properties"]["google"]["web_search_queries"],
			json!([queries])
		);
	}
}

/// A signed call on an on-demand turn whose total counts tool-use prompt tokens.
fn signed_call_reply(name: &str) -> bytes::Bytes {
	gemini_response_bytes(json!({
		"responseId": "resp-1",
		"modelVersion": "gemini-3-pro",
		"candidates": [{
			"content": { "role": "model", "parts": [{
				"functionCall": { "name": name, "args": { "code": "1 + 1" } },
				"thoughtSignature": "c2lnbmVk"
			}] },
			"finishReason": "STOP"
		}],
		"usageMetadata": {
			"promptTokenCount": 10,
			"candidatesTokenCount": 5,
			"toolUsePromptTokenCount": 7,
			"totalTokenCount": 22,
			"trafficType": "ON_DEMAND"
		}
	}))
}

fn client_json(response: &dyn ResponseType) -> Value {
	serde_json::from_slice(&response.serialize().expect("serialize")).expect("valid json")
}

/// The call a request sends back to Gemini, with the signature it carried.
fn sent_call(request: &[u8]) -> Value {
	let request: Value = serde_json::from_slice(request).expect("valid json");
	let parts = request["contents"][1]["parts"]
		.as_array()
		.expect("assistant parts");
	parts
		.iter()
		.find(|part| part.get("functionCall").is_some())
		.cloned()
		.expect("function call part")
}

#[test]
fn messages_reply_keeps_provider_usage_and_tier() {
	let response = to_messages::translate_response(&signed_call_reply("lookup")).expect("translates");
	let llm = response.to_llm_response(crate::LogContentFields::default());
	assert_eq!(llm.total_tokens, Some(22));
	assert_eq!(llm.service_tier.as_deref(), Some("ON_DEMAND"));
	let body = client_json(response.as_ref());
	assert_eq!(body["usage"]["service_tier"], "standard");
	assert_eq!(body["id"], "resp-1");
}

#[test]
fn responses_reply_keeps_provider_usage_and_tier() {
	let response =
		to_responses::translate_response(&signed_call_reply("lookup"), None).expect("translates");
	let llm = response.to_llm_response(crate::LogContentFields::default());
	assert_eq!(llm.total_tokens, Some(22));
	assert_eq!(llm.service_tier.as_deref(), Some("ON_DEMAND"));
	let body = client_json(response.as_ref());
	assert_eq!(body["usage"]["total_tokens"], 22);
}

#[test]
fn responses_reply_restores_namespaced_tool() {
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3-pro",
		"input": "Run it.",
		"tools": [{
			"type": "namespace",
			"name": "mcp__node_repl",
			"description": "Node kernel.",
			"tools": [{ "type": "function", "name": "js", "parameters": { "type": "object" } }]
		}]
	}))
	.expect("valid responses request");
	let (body, namespaces) = from_responses::translate(&request).expect("translates");
	let body: Value = serde_json::from_slice(&body).expect("valid json");
	assert_eq!(
		body["tools"][0]["functionDeclarations"][0]["name"],
		"mcp__node_repl__js"
	);

	let response =
		to_responses::translate_response(&signed_call_reply("mcp__node_repl__js"), Some(&namespaces))
			.expect("translates");
	let reply = client_json(response.as_ref());
	let call = reply["output"]
		.as_array()
		.expect("output")
		.iter()
		.find(|item| item["type"] == "function_call")
		.expect("function_call item");
	assert_eq!(call["namespace"], "mcp__node_repl");
	assert_eq!(call["name"], "js");
}

#[test]
fn messages_signed_call_round_trips() {
	let response = to_messages::translate_response(&signed_call_reply("lookup")).expect("translates");
	let reply = client_json(response.as_ref());
	let call_id = reply["content"]
		.as_array()
		.expect("content")
		.iter()
		.find(|block| block["type"] == "tool_use")
		.expect("tool_use block")["id"]
		.clone();
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "gemini-3-pro",
		"max_tokens": 64,
		"messages": [
			{ "role": "user", "content": "Run it." },
			{ "role": "assistant", "content": reply["content"] },
			{ "role": "user", "content": [
				{ "type": "tool_result", "tool_use_id": call_id, "content": "2" }
			] }
		]
	}))
	.expect("valid messages request");
	let call = sent_call(&from_messages::translate(&request).expect("translates"));
	assert_eq!(call["functionCall"]["name"], "lookup");
	assert_eq!(call["thoughtSignature"], "c2lnbmVk");
}

#[test]
fn responses_signed_call_round_trips() {
	let response =
		to_responses::translate_response(&signed_call_reply("lookup"), None).expect("translates");
	let reply = client_json(response.as_ref());
	let output = reply["output"].as_array().expect("output");
	let call_id = output
		.iter()
		.find(|item| item["type"] == "function_call")
		.expect("function_call item")["call_id"]
		.clone();
	let mut input = vec![json!({ "role": "user", "content": "Run it." })];
	input.extend(output.iter().cloned());
	input.push(json!({ "type": "function_call_output", "call_id": call_id, "output": "2" }));
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3-pro",
		"input": input
	}))
	.expect("valid responses request");
	let (body, _) = from_responses::translate(&request).expect("translates");
	let call = sent_call(&body);
	assert_eq!(call["functionCall"]["name"], "lookup");
	assert_eq!(call["thoughtSignature"], "c2lnbmVk");
}

/// Gemini may sign only one of two calls that share an ID, and the signature must come back on
/// that call.
#[test]
fn responses_signature_stays_on_its_call_when_ids_repeat() {
	let reply = gemini_response_bytes(json!({
		"responseId": "resp-1",
		"candidates": [{
			"content": { "role": "model", "parts": [
				{ "functionCall": { "id": "a", "name": "lookup", "args": {} } },
				{ "functionCall": { "id": "a", "name": "lookup", "args": {} }, "thoughtSignature": "second" }
			] },
			"finishReason": "STOP"
		}]
	}));
	let response = to_responses::translate_response(&reply, None).expect("translates");
	let reply = client_json(response.as_ref());
	let mut input = vec![json!({ "role": "user", "content": "Run it twice." })];
	input.extend(reply["output"].as_array().expect("output").iter().cloned());
	input.push(json!({ "type": "function_call_output", "call_id": "a", "output": "1" }));
	input.push(json!({ "type": "function_call_output", "call_id": "a", "output": "2" }));
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "gemini-3-pro",
		"input": input
	}))
	.expect("valid responses request");
	let (body, _) = from_responses::translate(&request).expect("translates");
	let body: Value = serde_json::from_slice(&body).expect("valid json");
	let signatures: Vec<_> = body["contents"][1]["parts"]
		.as_array()
		.expect("assistant parts")
		.iter()
		.map(|part| part.get("thoughtSignature").cloned())
		.collect();
	assert_eq!(signatures, [None, Some(json!("second"))]);
}

#[rstest::rstest]
#[case::call_and_output(json!([
	{ "role": "user", "content": "Rename foo to bar." },
	{ "type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1", "name": "apply_patch", "input": "*** Begin Patch" },
	{ "type": "custom_tool_call_output", "call_id": "call_1", "output": "Done." }
]))]
#[case::output_without_call(json!([
	{ "role": "user", "content": "Rename foo to bar." },
	{ "type": "custom_tool_call_output", "call_id": "call_1", "output": "Done." }
]))]
fn responses_custom_tool_history_is_refused(#[case] input: Value) {
	let request: types::responses::Request =
		serde_json::from_value(json!({ "model": "gemini-3-pro", "input": input }))
			.expect("valid responses request");
	match from_responses::translate(&request) {
		Err(AIError::UnsupportedConversion(reason)) => assert_eq!(
			reason.as_str(),
			"responses custom tool call history cannot be represented by gemini generateContent"
		),
		Err(other) => panic!("expected a refusal, got {other:?}"),
		Ok(_) => panic!("expected a refusal"),
	}
}

#[rstest::rstest]
#[case::auto("auto", Value::Null)]
#[case::low("low", json!({ "level": "MEDIA_RESOLUTION_LOW" }))]
#[case::high("high", json!({ "level": "MEDIA_RESOLUTION_HIGH" }))]
fn image_detail_sets_part_media_resolution(#[case] detail: &str, #[case] expected: Value) {
	let out = to_gemini(json!({
		"model": "gemini-3-pro",
		"messages": [{ "role": "user", "content": [
			{ "type": "image_url", "image_url": { "url": "https://example.com/cat.png", "detail": detail } }
		] }]
	}));
	assert_eq!(out["contents"][0]["parts"][0]["mediaResolution"], expected);
}
