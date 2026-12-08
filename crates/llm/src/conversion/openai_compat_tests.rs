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

#[rstest::rstest]
#[case::web_search("web_search")]
#[case::web_search_2025_08_26("web_search_2025_08_26")]
#[case::web_search_preview("web_search_preview")]
#[case::web_search_preview_2025_03_11("web_search_preview_2025_03_11")]
fn responses_web_search_tools_translate_to_web_search_options(#[case] tool_type: &str) {
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "Latest news?",
		"tools": [
			{
				"type": tool_type,
				"search_context_size": "high",
				"user_location": {
					"type": "approximate",
					"city": "San Francisco",
					"country": "US"
				}
			}
		]
	}))
	.unwrap();
	let bytes = from_responses::translate(&request).unwrap();
	let out: Value = serde_json::from_slice(&bytes).unwrap();
	assert!(out.get("tools").is_none());
	assert_eq!(
		out["web_search_options"],
		json!({
			"search_context_size": "high",
			"user_location": {
				"type": "approximate",
				"approximate": {
					"city": "San Francisco",
					"country": "US"
				}
			}
		})
	);
}

#[rstest::rstest]
#[case::allowed_domains(
	json!([{"type": "web_search", "filters": {"allowed_domains": ["rust-lang.org"]}}]),
	"allowed_domains"
)]
#[case::blocked_domains(
	json!([{"type": "web_search", "filters": {"blocked_domains": ["spam.example.com"]}}]),
	"blocked_domains"
)]
#[case::external_web_access_false(
	json!([{"type": "web_search", "external_web_access": false}]),
	"external_web_access"
)]
#[case::search_content_types(
	json!([{"type": "web_search", "search_content_types": ["text"]}]),
	"search_content_types"
)]
#[case::duplicate_web_search(
	json!([{"type": "web_search"}, {"type": "web_search_preview"}]),
	"at most one"
)]
fn responses_web_search_rejects_unenforceable_options(
	#[case] tools: Value,
	#[case] expected_substr: &str,
) {
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "Search Rust docs",
		"tools": tools
	}))
	.unwrap();
	let err = from_responses::translate(&request).expect_err("expected unsupported conversion");
	assert!(
		matches!(&err, crate::AIError::UnsupportedConversion(msg) if msg.contains(expected_substr)),
		"unexpected error: {err:?}"
	);
}

#[test]
fn responses_web_search_honors_tool_choice_and_omits_orphan_tool_choice() {
	// tool_choice: "auto" on a search-only request must omit tool_choice (since tools is omitted).
	let auto_req: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "News?",
		"tools": [{"type": "web_search"}],
		"tool_choice": "auto"
	}))
	.unwrap();
	let auto_out: Value =
		serde_json::from_slice(&from_responses::translate(&auto_req).unwrap()).unwrap();
	assert!(auto_out.get("tools").is_none());
	assert!(auto_out.get("tool_choice").is_none());
	assert!(auto_out.get("web_search_options").is_some());

	// tool_choice: "none" must disable web_search by omitting web_search_options.
	let none_req: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "News?",
		"tools": [{"type": "web_search"}],
		"tool_choice": "none"
	}))
	.unwrap();
	let none_out: Value =
		serde_json::from_slice(&from_responses::translate(&none_req).unwrap()).unwrap();
	assert!(none_out.get("web_search_options").is_none());
	assert!(none_out.get("tools").is_none());
	assert!(none_out.get("tool_choice").is_none());

	// tool_choice: "none" on always-search Chat models (e.g. gpt-5-search-api) must error even without tools.
	for tools in [Some(json!([{"type": "web_search"}])), None] {
		let mut body = json!({
			"model": "gpt-5-search-api",
			"input": "News?",
			"tool_choice": "none"
		});
		if let Some(t) = tools {
			body["tools"] = t;
		}
		let req: crate::types::responses::Request = serde_json::from_value(body).unwrap();
		assert!(matches!(
			from_responses::translate(&req),
			Err(crate::AIError::UnsupportedConversion(_))
		));
	}

	// tool_choice: allowed_tools alongside web_search must error.
	let allowed_tools_req: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "News?",
		"tools": [
			{"type": "function", "name": "lookup", "parameters": {"type": "object"}},
			{"type": "web_search"}
		],
		"tool_choice": {
			"type": "allowed_tools",
			"mode": "auto",
			"tools": [{"type": "function", "name": "lookup"}]
		}
	}))
	.unwrap();
	assert!(matches!(
		from_responses::translate(&allowed_tools_req),
		Err(crate::AIError::UnsupportedConversion(_))
	));

	// tool_choice: "required" on search-only or mixed web_search+function, or forced built-in web_search_preview must error.
	for (tools, tc) in [
		(json!([{"type": "web_search_preview"}]), json!("required")),
		(
			json!([
				{"type": "function", "name": "lookup", "parameters": {"type": "object"}},
				{"type": "web_search"}
			]),
			json!("required"),
		),
		(
			json!([{"type": "web_search_preview"}]),
			json!({"type": "web_search_preview"}),
		),
	] {
		let req: crate::types::responses::Request = serde_json::from_value(json!({
			"model": "gpt-4o",
			"input": "News?",
			"tools": tools,
			"tool_choice": tc
		}))
		.unwrap();
		assert!(
			matches!(
				from_responses::translate(&req),
				Err(crate::AIError::UnsupportedConversion(_))
			),
			"expected UnsupportedConversion for tool_choice={tc}"
		);
	}

	// include: ["web_search_call.action.sources"] must error because Chat Completions only returns inline citations.
	let sources_req: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"input": "News?",
		"tools": [{"type": "web_search"}],
		"include": ["web_search_call.action.sources"]
	}))
	.unwrap();
	assert!(matches!(
		from_responses::translate(&sources_req),
		Err(crate::AIError::UnsupportedConversion(msg)) if msg.contains("web_search_call.action.sources")
	));
}

#[test]
fn native_openai_web_search_validation_rejects_provider_only_fields() {
	for bad in [
		json!({"max_uses": 2}),
		json!({"allowed_domains": ["example.com"]}),
		json!({"blocked_domains": ["spam.com"]}),
	] {
		let req: crate::types::completions::Request = serde_json::from_value(json!({
			"model": "gpt-4o-search-preview",
			"messages": [{"role": "user", "content": "hi"}],
			"web_search_options": bad
		}))
		.unwrap();
		assert!(matches!(
			req.validate_openai_web_search_options(),
			Err(crate::AIError::UnsupportedConversion(_))
		));
	}

	let ok_req: crate::types::completions::Request = serde_json::from_value(json!({
		"model": "gpt-4o-search-preview",
		"messages": [{"role": "user", "content": "hi"}],
		"web_search_options": {"search_context_size": "high"}
	}))
	.unwrap();
	assert!(ok_req.validate_openai_web_search_options().is_ok());
}

#[test]
fn buffered_chat_annotations_preserve_url_citations_and_skip_unknown_types() {
	let mut input: Value =
		serde_json::from_slice(include_bytes!("../tests/response/completions/basic.json")).unwrap();
	input["choices"][0]["message"]["annotations"] = json!([
		{
			"type": "url_citation",
			"url_citation": {
				"url": "https://rust-lang.org",
				"title": "Rust",
				"start_index": 0,
				"end_index": 4
			}
		},
		{
			"type": "future_annotation_type",
			"payload": {"foo": "bar"}
		}
	]);
	let response = translate(&serde_json::to_vec(&input).unwrap());
	assert_eq!(
		response["output"][0]["content"][0]["annotations"],
		json!([
			{
				"type": "url_citation",
				"url": "https://rust-lang.org",
				"title": "Rust",
				"start_index": 0,
				"end_index": 4
			}
		])
	);
}

#[tokio::test]
async fn streaming_chat_annotations_on_terminal_chunk_emit_annotation_added_and_final() {
	use http_body_util::BodyExt;

	// Matches Anthropic and Gemini streaming where annotations arrive on the terminal chunk
	// alongside finish_reason and usage, plus an unknown annotation that must be skipped cleanly.
	let sse = concat!(
		"data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Rust is fast.\"}}]}\n\n",
		"data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"annotations\":[{\"type\":\"url_citation\",\"url_citation\":{\"url\":\"https://rust-lang.org\",\"title\":\"Rust\",\"start_index\":0,\"end_index\":13}},{\"type\":\"unknown_type\"}]},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8}}\n\n",
		"data: [DONE]\n\n",
	);

	struct NoopReporter;
	impl crate::StreamingUsageReporter for NoopReporter {
		fn update(&self, _f: &mut dyn FnMut(&mut crate::LLMInfo)) {}
		fn report_usage(&mut self) {}
	}

	let log = crate::StreamingUsageGuard::new(Box::new(NoopReporter));
	let body = to_responses::translate_stream(
		agent_http::Body::from(sse),
		1024 * 1024,
		log,
		crate::LogContentFields::default(),
		None,
	);
	let raw = body.collect().await.unwrap().to_bytes();
	let text = String::from_utf8(raw.to_vec()).unwrap();
	let events: Vec<Value> = text
		.lines()
		.filter_map(|line| line.strip_prefix("data: "))
		.map(|data| serde_json::from_str(data).unwrap())
		.collect();

	let expected_ann = json!({
		"type": "url_citation",
		"url": "https://rust-lang.org",
		"title": "Rust",
		"start_index": 0,
		"end_index": 13
	});
	let added = events
		.iter()
		.find(|e| e["type"] == "response.output_text.annotation.added")
		.expect("annotation.added event");
	assert_eq!(added["annotation_index"], 0);
	assert_eq!(added["annotation"], expected_ann);

	let part_done = events
		.iter()
		.find(|e| e["type"] == "response.content_part.done")
		.expect("content_part.done event");
	assert_eq!(part_done["part"]["annotations"], json!([expected_ann]));

	let completed = events
		.iter()
		.find(|e| e["type"] == "response.completed")
		.expect("response.completed event");
	assert_eq!(
		completed["response"]["output"][0]["content"][0]["annotations"],
		json!([expected_ann])
	);
}
