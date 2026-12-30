use std::fs;
use std::path::{Path, PathBuf};

use agent_core::strng;
use http_body_util::BodyExt;
use serde_json::{Value, json};

use super::*;
use crate::http::RequestBodyExt;
use crate::http::x_headers::TRACEPARENT;
use crate::telemetry::metrics::GuardrailAction;

#[tokio::test]
async fn retry_replays_input_and_records_each_rendered_llm_attempt() {
	use crate::http::retry::ReplayBody;
	let original = Bytes::from_static(
		br#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hello"}]}"#,
	);
	let mut body = Body::from(original.clone());
	body.record(4096);
	let (content, state) = body.into_replay_parts();
	let replay = ReplayBody::try_new(content, 4096).unwrap();
	let retry = replay.clone();
	let provider = custom_provider(custom::ProviderFormat::GenerateContent);
	let mut recordings = Vec::new();
	for replay in [replay, retry] {
		let body = state.wrap(http::RawBody::new(replay));
		assert_eq!(body.known_bytes(), Some(&original));
		let recording = body.recorded().unwrap().clone();
		let req = ::http::Request::builder()
			.uri("/v1/chat/completions")
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(body)
			.unwrap();
		let RequestResult::Success { request, .. } = provider
			.process_completions_request(
				&openai_test_backend_info(),
				None,
				req,
				false,
				&mut None,
				false,
				None,
			)
			.await
			.unwrap()
		else {
			panic!("expected forwarded request")
		};
		// Parsing input is not forwarding: only the translated payload is recorded.
		assert!(recording.bytes().is_empty());
		let sent = request.into_body().collect().await.unwrap().to_bytes();
		assert_ne!(sent, original);
		assert!(
			serde_json::from_slice::<Value>(&sent)
				.unwrap()
				.get("contents")
				.is_some()
		);
		assert!(recording.is_complete());
		assert_eq!(recording.bytes(), sent);
		recordings.push((recording, sent));
	}
	for (recording, sent) in recordings {
		assert_eq!(recording.bytes(), sent);
	}
}

fn llm_request_with_tokens(input_tokens: Option<u64>) -> LLMRequest {
	LLMRequest {
		input_tokens,
		input_format: InputFormat::Completions,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "test-model".into(),
		provider: "test-provider".into(),
		streaming: true,
		..Default::default()
	}
}

#[rstest::rstest]
#[case::responses_only(
	custom_provider(custom::ProviderFormat::Responses),
	"gpt-5",
	ChatFormat::OpenAIResponses
)]
#[case::copilot_responses_only(
	AIProvider::Copilot(copilot::Provider { model_override: None }),
	"gpt-5",
	ChatFormat::OpenAIResponses,
)]
#[case::copilot_supports_both(
	AIProvider::Copilot(copilot::Provider { model_override: None }),
	"gpt-5-mini",
	ChatFormat::OpenAICompletions,
)]
fn prefers_native_completions_over_responses(
	#[case] provider: AIProvider,
	#[case] model: &str,
	#[case] expected: ChatFormat,
	#[values(false, true)] streaming: bool,
) {
	let route = provider
		.chat_translation(InputFormat::Completions, model, streaming, false, None)
		.unwrap();
	assert_eq!(route.output, expected);
}

#[rstest::rstest]
fn vertex_gemini_uses_native_chat(#[values(false, true)] streaming: bool) {
	let provider = AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: None,
		region: None,
	});
	for input in [
		InputFormat::Completions,
		InputFormat::Messages,
		InputFormat::Responses,
	] {
		assert_eq!(
			provider
				.chat_translation(
					input,
					"google/gemini-2.5-flash-lite",
					streaming,
					false,
					None
				)
				.unwrap()
				.output,
			ChatFormat::GeminiGenerateContent,
			"{input:?}"
		);
	}
}

#[rstest::rstest]
fn messages_prefer_a_native_endpoint_over_gemini(#[values(false, true)] streaming: bool) {
	let mut provider = custom_provider(custom::ProviderFormat::GenerateContent);
	let AIProvider::Custom(custom) = &mut provider else {
		unreachable!("a custom provider");
	};
	let mut messages = custom.formats[0].clone();
	messages.format = custom::ProviderFormat::Messages;
	custom.formats.push(messages);
	assert_eq!(
		provider
			.chat_translation(
				InputFormat::Messages,
				"gemini-3-flash",
				streaming,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::AnthropicMessages
	);
}

/// A configured path names one Gemini method, so it cannot serve streamed requests too.
#[rstest::rstest]
#[case::default_path(None, true, ChatFormat::GeminiGenerateContent)]
#[case::configured_path_buffered(
	Some("/gemini:generateContent"),
	false,
	ChatFormat::GeminiGenerateContent
)]
#[case::configured_path_streamed(
	Some("/gemini:generateContent"),
	true,
	ChatFormat::OpenAICompletions
)]
fn a_configured_gemini_path_is_not_streamed_from(
	#[case] path: Option<&str>,
	#[case] streaming: bool,
	#[case] expected: ChatFormat,
	#[values(InputFormat::Messages, InputFormat::Responses)] input: InputFormat,
) {
	let config = |format, path: Option<&str>| custom::ProviderFormatConfig {
		format,
		path: path.map(strng::new),
	};
	let provider = AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![
			config(custom::ProviderFormat::GenerateContent, path),
			config(custom::ProviderFormat::Completions, None),
		],
	});
	let route = provider
		.chat_translation(input, "gemini-3-flash", streaming, false, None)
		.unwrap();
	assert_eq!(route.output, expected);
}

#[rstest::rstest]
fn streaming_is_refused_when_a_configured_gemini_path_is_the_only_format(
	#[values(InputFormat::Messages, InputFormat::Responses)] input: InputFormat,
) {
	let provider = AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![custom::ProviderFormatConfig {
			format: custom::ProviderFormat::GenerateContent,
			path: Some(strng::new("/gemini:generateContent")),
		}],
	});
	let Err(AIError::UnsupportedConversion(reason)) =
		provider.chat_translation(input, "gemini-3-flash", true, false, None)
	else {
		panic!("expected a refusal");
	};
	assert_eq!(
		reason.as_str(),
		format!("streaming {input:?} to provider custom")
	);
}

#[test]
fn bedrock_chat_translation_follows_endpoint_selection() {
	fn bedrock(pref: bedrock::BedrockEndpointPreference) -> AIProvider {
		AIProvider::Bedrock(BedrockProvider::new(bedrock::Provider {
			model_override: None,
			region: strng::new("us-east-1"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: pref,
		}))
	}

	let runtime = bedrock(bedrock::BedrockEndpointPreference::RuntimeOnly);
	// Runtime serves Claude natively, falling back to Converse for Responses.
	for (input, output) in [
		(InputFormat::Completions, ChatFormat::AnthropicMessages),
		(InputFormat::Messages, ChatFormat::AnthropicMessages),
		(InputFormat::Responses, ChatFormat::BedrockConverse),
	] {
		assert_eq!(
			runtime
				.chat_translation(
					input,
					"anthropic.claude-3-5-sonnet-20241022-v2:0",
					false,
					false,
					None
				)
				.unwrap()
				.output,
			output,
			"{input:?} on the Runtime endpoint"
		);
	}

	let catalog = crate::llm::catalog::ModelCatalog::from_json(
		r#"{"providers":{"aws.bedrock":{"models":{
			"anthropic.claude-sonnet-5":{"tags":["mantle","anthropic_messages"]},
			"openai.gpt-oss-120b":{"tags":["mantle","openai_completions","openai_responses"]}
		}}}}"#,
	);
	let catalog = Some(catalog.as_handle());
	let mantle = bedrock(bedrock::BedrockEndpointPreference::MantleOnly);
	// gpt-oss-120b serves the two OpenAI-compatible formats on Mantle.
	for (input, expected) in [
		(InputFormat::Completions, ChatFormat::OpenAICompletions),
		(InputFormat::Responses, ChatFormat::OpenAIResponses),
	] {
		assert_eq!(
			mantle
				.chat_translation(input, "openai.gpt-oss-120b", false, false, catalog)
				.unwrap()
				.output,
			expected,
			"{input:?} must pass through natively on the Mantle endpoint"
		);
	}
	// Claude serves the native Messages API on Mantle.
	assert_eq!(
		mantle
			.chat_translation(
				InputFormat::Messages,
				"anthropic.claude-sonnet-5",
				false,
				false,
				catalog
			)
			.unwrap()
			.output,
		ChatFormat::AnthropicMessages,
		"Messages must pass through natively for a Claude model on Mantle"
	);
}

#[tokio::test]
async fn bedrock_chat_cache_convention_follows_upstream_format() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("localhost", 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	};
	for (model, input, expected) in [
		(
			"openai.gpt-oss-120b",
			InputFormat::Completions,
			CacheTokenConvention::InputIncludesCache,
		),
		(
			"openai.gpt-oss-120b",
			InputFormat::Responses,
			CacheTokenConvention::InputIncludesCache,
		),
		(
			"openai.gpt-oss-120b",
			InputFormat::Messages,
			CacheTokenConvention::InputIncludesCache,
		),
	] {
		let provider = AIProvider::Bedrock(BedrockProvider::new(bedrock::Provider {
			model_override: None,
			region: strng::new("us-east-1"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: bedrock::BedrockEndpointPreference::MantleOnly,
		}));
		let body = if input == InputFormat::Responses {
			json!({"model": model, "input": "hello"})
		} else {
			json!({"model": model, "max_tokens": 64, "messages": [{"role": "user", "content": "hello"}]})
		};
		let req = ::http::Request::builder()
			.body(Body::from(serde_json::to_vec(&body).unwrap()))
			.unwrap();
		let result = match input {
			InputFormat::Completions => {
				provider
					.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
					.await
			},
			InputFormat::Responses => {
				provider
					.process_responses_request(&backend_info, None, req, false, &mut None, false, None)
					.await
			},
			InputFormat::Messages => {
				provider
					.process_messages_request(&backend_info, None, req, false, &mut None, false, None)
					.await
			},
			_ => unreachable!(),
		};
		let RequestResult::Success { llm_request, .. } = result.unwrap() else {
			panic!("expected forwarded request");
		};
		assert_eq!(llm_request.cache_convention, expected, "{model} {input:?}");
	}
}

// A Claude model only speaks the Anthropic Messages API on Mantle, so an inbound Chat Completions
// request must be translated to Messages, never sent to Mantle as OpenAI Chat Completions.
#[test]
fn bedrock_mantle_never_sends_completions_to_a_claude_model() {
	fn mantle_provider() -> AIProvider {
		AIProvider::Bedrock(BedrockProvider::new(bedrock::Provider {
			model_override: None,
			region: strng::new("us-east-1"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: bedrock::BedrockEndpointPreference::MantleOnly,
		}))
	}
	let mantle = mantle_provider();

	// Tag-driven: the imported catalog tags Claude with anthropic_messages only.
	let catalog = crate::llm::catalog::ModelCatalog::from_json(
		r#"{"providers":{"aws.bedrock":{"models":{
			"anthropic.claude-sonnet-5":{"tags":["mantle","anthropic_messages"]}
		}}}}"#,
	);
	assert_eq!(
		mantle
			.chat_translation(
				InputFormat::Completions,
				"anthropic.claude-sonnet-5",
				false,
				false,
				Some(catalog.as_handle())
			)
			.unwrap()
			.output,
		ChatFormat::AnthropicMessages,
		"a Completions request to a tagged Claude model must translate to Messages, not completions"
	);

	// Untagged fallback: the is_anthropic_model heuristic must also keep Completions off completions.
	assert_eq!(
		mantle
			.chat_translation(
				InputFormat::Completions,
				"anthropic.claude-opus-4-8",
				false,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::AnthropicMessages,
		"an untagged Claude model must still translate Completions to Messages"
	);
}

#[test]
fn gemini_inbound_selects_native_translation_only_for_gemini_upstreams() {
	let vertex = AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: None,
		region: None,
	});
	assert_eq!(
		vertex
			.chat_translation(
				InputFormat::GenerateContent,
				"gemini-2.5-flash",
				false,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::GeminiGenerateContent
	);
	// Vertex with a non-Gemini model has no Gemini-input translation.
	assert!(
		vertex
			.chat_translation(
				InputFormat::GenerateContent,
				"claude-sonnet-4-5",
				false,
				false,
				None
			)
			.is_err()
	);

	let gemini = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	assert_eq!(
		gemini
			.chat_translation(
				InputFormat::GenerateContent,
				"gemini-2.5-flash",
				false,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::GeminiGenerateContent
	);
	// Chat inbound on the Gemini API provider prefers our native conversions over the OpenAI-compat
	// shim, matching Vertex with a Gemini model.
	for input in [
		InputFormat::Completions,
		InputFormat::Messages,
		InputFormat::Responses,
	] {
		for streaming in [false, true] {
			assert_eq!(
				gemini
					.chat_translation(input, "gemini-2.5-flash", streaming, false, None)
					.unwrap()
					.output,
				ChatFormat::GeminiGenerateContent,
				"{input:?} streaming={streaming}"
			);
		}
	}
}

#[test]
fn responses_inbound_to_anthropic_renders_messages() {
	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let translation = provider
		.chat_translation(InputFormat::Responses, "claude-opus-4", false, false, None)
		.expect("translation");
	assert_eq!(translation.output, ChatFormat::AnthropicMessages);
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "claude-opus-4",
		"input": "hello",
	}))
	.expect("valid request");
	let rendered = translation
		.render_request(
			types::ChatRequest::Responses(request),
			&ChatRequestContext {
				catalog: None,
				provider: &provider,
				headers: &HeaderMap::new(),
				prompt_caching: None,
			},
		)
		.expect("renders");
	let body: Value = serde_json::from_slice(&rendered.body).expect("rendered JSON");
	assert_eq!(
		body["messages"],
		json!([{"role": "user", "content": [{"type": "text", "text": "hello"}]}])
	);
}

/// The in-process stream tests read a failed body's last output and its error together. Over a
/// connection the last output must still reach the client before the error ends the connection.
#[rstest::rstest]
#[case::responses(InputFormat::Responses, "response.failed")]
#[case::completions(InputFormat::Completions, "\"error\"")]
#[tokio::test]
async fn upstream_failure_still_sends_the_last_output_over_http1(
	#[case] input_format: InputFormat,
	#[case] failure: &str,
) {
	use std::sync::Mutex;

	use hyper_util::rt::TokioIo;
	use tokio::io::{AsyncReadExt, AsyncWriteExt};

	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;

	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let upstream: Vec<Result<Bytes, std::io::Error>> = vec![
		Ok(Bytes::from(
			[
				json!({"type": "message_start", "message": {
					"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-4",
					"content": [], "stop_reason": null, "stop_sequence": null,
					"usage": {"input_tokens": 10, "output_tokens": 1}}}),
				json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
				json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hello"}}),
			]
			.iter()
			.map(|event| format!("data: {event}\n\n"))
			.collect::<String>(),
		)),
		Err(std::io::Error::other("upstream connection dropped")),
	];
	let mut resp = Response::new(Body::from_stream(futures_util::stream::iter(upstream)));
	resp.headers_mut().insert(
		::http::header::CONTENT_TYPE,
		"text/event-stream".parse().unwrap(),
	);
	let translated = provider
		.process_streaming(
			PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
			LLMRequest {
				input_format,
				cache_convention: CacheTokenConvention::pending(),
				request_model: "claude-opus-4".into(),
				streaming: true,
				..Default::default()
			},
			LLMResponsePolicies::default(),
			None,
			LLMLogging::default(),
			None,
			resp,
		)
		.expect("the reply streams");

	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let response = Mutex::new(Some(translated));
	let server = tokio::spawn(async move {
		let (stream, _) = listener.accept().await.unwrap();
		let service = hyper::service::service_fn(move |_| {
			let response = response.lock().unwrap().take().expect("one request");
			async move { Ok::<_, std::convert::Infallible>(response) }
		});
		// The connection ends with the body's error.
		let _ = hyper::server::conn::http1::Builder::new()
			.serve_connection(TokioIo::new(stream), service)
			.await;
	});
	let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
	client
		.write_all(b"POST / HTTP/1.1\r\nhost: localhost\r\ncontent-length: 0\r\n\r\n")
		.await
		.unwrap();
	let mut received = Vec::new();
	let read_until_closed = async {
		let mut buffer = [0; 8192];
		while let Ok(read @ 1..) = client.read(&mut buffer).await {
			received.extend_from_slice(&buffer[..read]);
		}
		server.await.unwrap();
	};
	tokio::time::timeout(std::time::Duration::from_secs(10), read_until_closed)
		.await
		.expect("the server closes the connection");
	let received = String::from_utf8_lossy(&received);
	assert!(received.contains("Hello"), "{received}");
	assert!(received.contains(failure), "{received}");
	assert!(received.contains("Upstream stream failed"), "{received}");
}

#[tokio::test]
async fn streamed_responses_inbound_to_anthropic_restores_namespaced_calls() {
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;

	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let translation = provider
		.chat_translation(InputFormat::Responses, "claude-opus-4", true, false, None)
		.expect("a streaming translation");
	assert_eq!(translation.output, ChatFormat::AnthropicMessages);
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "claude-opus-4",
		"input": "hello",
		"stream": true,
		"tools": [{
			"type": "namespace",
			"name": "kernel",
			"description": "",
			"tools": [{"type": "function", "name": "js"}]
		}],
	}))
	.expect("valid request");
	let rendered = translation
		.render_request(
			types::ChatRequest::Responses(request),
			&ChatRequestContext {
				catalog: None,
				provider: &provider,
				headers: &HeaderMap::new(),
				prompt_caching: None,
			},
		)
		.expect("rendered");
	let body: Value = serde_json::from_slice(&rendered.body).expect("rendered JSON");
	assert_eq!(body["stream"], true);
	assert_eq!(body["tools"][0]["name"], "kernel__js");

	let upstream: String = [
		json!({"type": "message_start", "message": {
			"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-4",
			"content": [], "stop_reason": null, "stop_sequence": null,
			"usage": {"input_tokens": 10, "output_tokens": 1}}}),
		json!({"type": "content_block_start", "index": 0, "content_block":
			{"type": "tool_use", "id": "toolu_1", "name": "kernel__js", "input": {}}}),
		json!({"type": "content_block_delta", "index": 0, "delta":
			{"type": "input_json_delta", "partial_json": "{\"code\":\"1\"}"}}),
		json!({"type": "content_block_stop", "index": 0}),
		json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null},
			"usage": {"output_tokens": 5}}),
		json!({"type": "message_stop"}),
	]
	.iter()
	.map(|event| {
		format!(
			"event: {}\ndata: {event}\n\n",
			event["type"].as_str().unwrap()
		)
	})
	.collect();
	let mut resp = Response::new(Body::from(upstream));
	resp.headers_mut().insert(
		::http::header::CONTENT_TYPE,
		"text/event-stream".parse().unwrap(),
	);
	let log = AsyncLog::default();
	let translated = provider
		.process_streaming(
			PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
			LLMRequest {
				input_format: InputFormat::Responses,
				cache_convention: CacheTokenConvention::pending(),
				request_model: "claude-opus-4".into(),
				streaming: true,
				provider_state: rendered.provider_state,
				..Default::default()
			},
			LLMResponsePolicies::default(),
			None,
			LLMLogging {
				response: log.clone(),
				..Default::default()
			},
			None,
			resp,
		)
		.expect("Messages to Responses streams");
	let sent = translated.into_body().collect().await.unwrap().to_bytes();
	let events: Vec<Value> = std::str::from_utf8(&sent)
		.unwrap()
		.lines()
		.filter_map(|line| line.strip_prefix("data: "))
		.map(|data| serde_json::from_str(data).unwrap())
		.collect();
	let completed = events.last().unwrap();
	assert_eq!(completed["type"], "response.completed");
	let call = &completed["response"]["output"][0];
	assert_eq!(
		(&call["namespace"], &call["name"], &call["arguments"]),
		(&json!("kernel"), &json!("js"), &json!(r#"{"code":"1"}"#))
	);
	assert_eq!(completed["response"]["usage"]["total_tokens"], 15);
	assert_eq!(log.load_clone().unwrap().response.total_tokens, Some(15));
}

#[rstest::rstest]
#[case::anthropic(AIProvider::Anthropic(anthropic::Provider {
	model_override: None,
}))]
#[case::vertex(AIProvider::Vertex(vertex::Provider {
	project_id: strng::new("test-project"),
	model_override: None,
	region: None,
}))]
fn responses_inbound_to_anthropic_keeps_namespace_aliases(#[case] provider: AIProvider) {
	let translation = provider
		.chat_translation(InputFormat::Responses, "claude-opus-4", false, false, None)
		.expect("translation");
	assert_eq!(translation.output, ChatFormat::AnthropicMessages);
	let request: types::responses::Request = serde_json::from_value(json!({
		"model": "claude-opus-4",
		"input": "hello",
		"tools": [{
			"type": "namespace",
			"name": "kernel",
			"description": "",
			"tools": [{"type": "function", "name": "js"}]
		}],
	}))
	.expect("valid request");
	let rendered = translation
		.render_request(
			types::ChatRequest::Responses(request),
			&ChatRequestContext {
				catalog: None,
				provider: &provider,
				headers: &HeaderMap::new(),
				prompt_caching: None,
			},
		)
		.expect("rendered");
	let body: Value = serde_json::from_slice(&rendered.body).expect("rendered JSON");
	assert_eq!(body["tools"][0]["name"], "kernel__js");
	if matches!(provider, AIProvider::Vertex(_)) {
		assert_eq!(body.get("model"), None);
		assert!(body.get("anthropic_version").is_some());
	}
	assert!(matches!(
		rendered.provider_state,
		Some(ProviderState::AnthropicMessages { .. })
	));
}

#[test]
fn gemini_inbound_to_non_gemini_upstream_is_unsupported() {
	let anthropic = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let Err(err) = anthropic.chat_translation(
		InputFormat::GenerateContent,
		"claude-opus-4",
		false,
		false,
		None,
	) else {
		panic!("expected unsupported conversion");
	};
	assert!(matches!(err, AIError::UnsupportedConversion(_)));
	let msg = err.to_string();
	assert!(
		msg.contains("GenerateContent") && msg.contains("anthropic"),
		"{msg}"
	);

	let vertex = AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: None,
		region: None,
	});
	let Err(err) = vertex.chat_translation(
		InputFormat::GenerateContent,
		"claude-sonnet-4-5",
		false,
		false,
		None,
	) else {
		panic!("expected unsupported conversion");
	};
	let msg = err.to_string();
	assert!(
		msg.contains("GenerateContent") && msg.contains("vertex"),
		"{msg}"
	);
}

#[test]
fn custom_provider_generate_content_advertises_the_native_chat_format() {
	let provider = custom_provider(custom::ProviderFormat::GenerateContent);

	// Native Gemini input takes the direct passthrough.
	assert_eq!(
		provider
			.chat_translation(
				InputFormat::GenerateContent,
				"gemini-2.5-flash",
				false,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::GeminiGenerateContent
	);
	// Completions input prefers our native conversion over the compat shim, exactly like
	// Vertex with a Gemini model (the CHAT_TRANSLATIONS quirk).
	assert_eq!(
		provider
			.chat_translation(
				InputFormat::Completions,
				"gemini-2.5-flash",
				false,
				false,
				None
			)
			.unwrap()
			.output,
		ChatFormat::GeminiGenerateContent
	);

	// A custom provider that does not declare the format has no Gemini-input translation.
	let undeclared = custom_provider(custom::ProviderFormat::Completions);
	assert!(
		undeclared
			.chat_translation(
				InputFormat::GenerateContent,
				"gemini-2.5-flash",
				false,
				false,
				None
			)
			.is_err()
	);
}

#[tokio::test]
async fn custom_provider_completions_inbound_renders_native_gemini() {
	// With generateContent declared, the CHAT_TRANSLATIONS quirk applies to custom providers
	// too: OpenAI-compat input converts to the native request, and the conversion must not
	// assume a Vertex provider.
	let provider = custom_provider(custom::ProviderFormat::GenerateContent);
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{"model": "gemini-2.5-flash", "messages": [{"role": "user", "content": "hello"}]}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_completions_request(
			&openai_test_backend_info(),
			None,
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("completions request should process")
	else {
		panic!("expected forwarded request");
	};

	assert_eq!(upstream_route_type, RouteType::GenerateContent);
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::GeminiGenerateContent { .. })
	));

	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(
		forwarded.uri().path(),
		"/v1beta/models/gemini-2.5-flash:generateContent"
	);

	let body = forwarded.into_body().collect().await.unwrap().to_bytes();
	let json: Value = serde_json::from_slice(&body).expect("forwarded body should be JSON");
	assert!(json.get("contents").is_some(), "{json}");
	assert!(json.get("messages").is_none(), "{json}");
}

#[test]
fn custom_provider_declaring_gemini_count_tokens_renders_passthrough() {
	// countTokens has no cross-provider conversion, so the render gate must accept exactly
	// the providers that speak it natively, including a custom provider declaring it.
	let req: types::generate_content::CountTokensRequest =
		serde_json::from_value(json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}))
			.unwrap();

	let provider = custom_provider(custom::ProviderFormat::GeminiCountTokens);
	let body = provider
		.render_gemini_count_tokens_request(&req, "gemini-2.5-flash")
		.expect("declared format renders passthrough");
	let json: Value = serde_json::from_slice(&body).unwrap();
	assert!(json.get("contents").is_some(), "{json}");

	let undeclared = custom_provider(custom::ProviderFormat::Completions);
	assert!(
		undeclared
			.render_gemini_count_tokens_request(&req, "gemini-2.5-flash")
			.is_err()
	);
}

#[test]
fn gemini_render_is_passthrough_with_unknown_fields() {
	let provider = AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: None,
		region: None,
	});
	let translation = provider
		.chat_translation(
			InputFormat::GenerateContent,
			"gemini-2.5-flash",
			false,
			false,
			None,
		)
		.unwrap();

	let raw = json!({
		"contents": [{
			"role": "user",
			"parts": [
				{ "text": "describe this", "someNewPartField": 1 },
				{ "inlineData": { "mimeType": "image/png", "data": "AAAA" } }
			],
			"someNewContentField": true
		}],
		"systemInstruction": { "parts": [{ "text": "be brief" }] },
		"tools": [
			{ "functionDeclarations": [{
				"name": "get_weather",
				"parameters": { "type": "object" },
				"behavior": "BLOCKING"
			}] },
			{ "googleSearch": {} }
		],
		"toolConfig": { "functionCallingConfig": { "mode": "AUTO", "someNewKnob": 1 } },
		"generationConfig": {
			"temperature": 0.5,
			"thinkingConfig": { "thinkingLevel": "high", "someNewField": true },
			"responseModalities": ["TEXT"]
		},
		"safetySettings": [{
			"category": "HARM_CATEGORY_HATE_SPEECH",
			"threshold": "BLOCK_NONE",
			"someNewField": 1
		}],
		"modelArmorConfig": { "promptTemplateName": "projects/p/locations/l/templates/t" }
	});
	let inner: types::generate_content::Request =
		serde_json::from_value(raw.clone()).expect("valid request");
	let rendered = translation
		.render_request(
			types::ChatRequest::GenerateContent(inner),
			&ChatRequestContext {
				catalog: None,
				provider: &provider,
				headers: &HeaderMap::new(),
				prompt_caching: None,
			},
		)
		.expect("render");
	assert!(matches!(
		rendered.provider_state,
		Some(ProviderState::GeminiGenerateContent { .. })
	));
	let out: Value = serde_json::from_slice(&rendered.body).expect("valid body");
	assert_eq!(
		out, raw,
		"render must pass unknown fields through untouched"
	);
}

#[test]
fn gemini_error_passes_google_shape_through() {
	let provider = AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: None,
		region: None,
	});
	let translation = provider
		.chat_translation(
			InputFormat::GenerateContent,
			"gemini-2.5-flash",
			false,
			false,
			None,
		)
		.unwrap();
	assert!(matches!(
		provider.chat_error_format(translation, "gemini-2.5-flash"),
		ChatErrorFormat::Google
	));

	let body = bytes::Bytes::from_static(
		br#"{"error":{"code":400,"message":"bad request","status":"INVALID_ARGUMENT"}}"#,
	);
	let out = translation
		.error(
			&body,
			::http::StatusCode::BAD_REQUEST,
			ChatErrorFormat::Google,
		)
		.expect("error translation");
	assert_eq!(out, body);
}

#[test]
fn strip_alt_query_removes_only_alt() {
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/m:streamGenerateContent?alt=sse&%24alt=json%3Benum-encoding%3Dint&key=abc",
		http::Method::POST,
		&[],
	);
	strip_alt_query(&mut req);
	assert_eq!(req.uri().query(), Some("key=abc"));

	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/m:streamGenerateContent?alt=sse",
		http::Method::POST,
		&[],
	);
	strip_alt_query(&mut req);
	assert_eq!(req.uri().query(), None);

	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/m:generateContent?key=abc",
		http::Method::POST,
		&[],
	);
	strip_alt_query(&mut req);
	assert_eq!(req.uri().query(), Some("key=abc"));
}

#[test]
fn streaming_amend_on_drop_updates_local_rate_limit() {
	let rate_limit =
		crate::http::localratelimit::RateLimit::try_from(crate::http::localratelimit::RateLimitSpec {
			max_tokens: 10,
			tokens_per_fill: 10,
			fill_interval: std::time::Duration::from_secs(60),
			limit_type: crate::http::localratelimit::RateLimitType::Tokens,
			key: None,
		})
		.unwrap();
	let log = AsyncLog::default();
	log.store(Some(LLMInfo {
		request: llm_request_with_tokens(Some(2)),
		response: LLMResponse {
			input_tokens: Some(2),
			output_tokens: Some(4),
			..Default::default()
		},
	}));

	let mut amend = AmendOnDrop::new(
		log,
		LLMResponsePolicies {
			local_rate_limit: vec![rate_limit.shared_bucket()],
			..Default::default()
		},
		None,
		None,
	);
	amend.report_usage();

	let plain = ::http::Request::builder()
		.body(crate::http::Body::empty())
		.unwrap();
	let exec = cel::Executor::new_request(&plain);
	assert!(rate_limit.charge_tokens(Some(7), &exec).is_err());
	assert!(rate_limit.charge_tokens(Some(6), &exec).is_ok());
}

#[test]
fn streaming_amend_on_drop_uses_cache_inclusive_input_tokens() {
	let rate_limit =
		crate::http::localratelimit::RateLimit::try_from(crate::http::localratelimit::RateLimitSpec {
			max_tokens: 10,
			tokens_per_fill: 10,
			fill_interval: std::time::Duration::from_secs(60),
			limit_type: crate::http::localratelimit::RateLimitType::Tokens,
			key: None,
		})
		.unwrap();
	let mut request = llm_request_with_tokens(Some(5));
	request.cache_convention = CacheTokenConvention::InputExcludesCache;
	let log = AsyncLog::default();
	log.store(Some(LLMInfo {
		request,
		response: LLMResponse {
			input_tokens: Some(2),
			cached_input_tokens: Some(2),
			cache_creation_input_tokens: Some(1),
			output_tokens: Some(4),
			..Default::default()
		},
	}));

	let mut amend = AmendOnDrop::new(
		log,
		LLMResponsePolicies {
			local_rate_limit: vec![rate_limit.shared_bucket()],
			..Default::default()
		},
		None,
		None,
	);
	amend.report_usage();

	let plain = ::http::Request::builder()
		.body(crate::http::Body::empty())
		.unwrap();
	let exec = cel::Executor::new_request(&plain);
	assert!(rate_limit.charge_tokens(Some(7), &exec).is_err());
	assert!(rate_limit.charge_tokens(Some(6), &exec).is_ok());
}

fn test_root() -> &'static Path {
	Path::new("../llm/src/tests")
}

fn fixture_path(relative_path: &str) -> PathBuf {
	test_root().join(relative_path)
}

#[test]
fn response_prompt_guard_headers_copies_request_traceparent() {
	let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
		.parse()
		.unwrap();
	let mut response_headers = ::http::HeaderMap::new();
	response_headers.insert("x-upstream", "value".parse().unwrap());

	let headers = response_prompt_guard_headers(&response_headers, Some(&traceparent));

	assert_eq!(headers.get("x-upstream").unwrap(), "value");
	assert_eq!(
		headers.get(TRACEPARENT).unwrap(),
		"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
	);
	assert!(!response_headers.contains_key(TRACEPARENT));
}

#[test]
fn response_prompt_guard_headers_overwrites_upstream_traceparent() {
	let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
		.parse()
		.unwrap();
	let mut response_headers = ::http::HeaderMap::new();
	response_headers.insert(
		TRACEPARENT,
		"00-11111111111111111111111111111111-2222222222222222-01"
			.parse()
			.unwrap(),
	);

	let headers = response_prompt_guard_headers(&response_headers, Some(&traceparent));

	assert_eq!(
		headers.get(TRACEPARENT).unwrap(),
		"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
	);
	assert_eq!(
		response_headers.get(TRACEPARENT).unwrap(),
		"00-11111111111111111111111111111111-2222222222222222-01"
	);
}

#[tokio::test]
async fn test_passthrough() {
	let input_path = fixture_path("requests/completions/full.json");
	let openai_str = &fs::read_to_string(&input_path).expect("Failed to read input file");
	let openai_raw: Value = serde_json::from_str(openai_str).expect("Failed to parse input json");
	let openai: types::completions::Request =
		serde_json::from_str(openai_str).expect("Failed to parse input JSON");
	let t = serde_json::to_string_pretty(&openai).unwrap();
	let t2 = serde_json::to_string_pretty(&openai_raw).unwrap();
	assert_eq!(
		serde_json::from_str::<Value>(&t).unwrap(),
		serde_json::from_str::<Value>(&t2).unwrap(),
		"{t}\n{t2}"
	);
}

fn openai_inline_moderation_param() -> openai::ModerationParam {
	openai::ModerationParam {
		model: strng::new("omni-moderation-latest"),
		policy: Some(openai::ModerationPolicyParam {
			input: Some(openai::ModerationConfigParam {
				mode: openai::ModerationMode::Block,
			}),
			output: Some(openai::ModerationConfigParam {
				mode: openai::ModerationMode::Score,
			}),
		}),
	}
}

fn openai_inline_moderation_value() -> Value {
	json!({
		"model": "omni-moderation-latest",
		"policy": {
			"input": { "mode": "block" },
			"output": { "mode": "score" }
		}
	})
}

fn openai_test_backend_info() -> crate::http::auth::BackendInfo {
	let inputs = crate::test_helpers::proxymock::setup_proxy_test("{}")
		.unwrap()
		.pi;
	crate::http::auth::BackendInfo {
		target: crate::types::agent::BackendTarget::Invalid,
		call_target: Target::from(("api.openai.com", 443)),
		inputs,
	}
}

#[tokio::test]
async fn openai_inline_moderation_injected_for_completions() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: Some(openai_inline_moderation_param()),
	});
	let backend_info = openai_test_backend_info();
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "gpt-5",
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		upstream_route_type,
		..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(upstream_route_type, RouteType::Completions);
	assert_eq!(
		forwarded_json["moderation"],
		openai_inline_moderation_value()
	);
}

#[tokio::test]
async fn openai_inline_moderation_overrides_client_value_for_completions() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: Some(openai_inline_moderation_param()),
	});
	let backend_info = openai_test_backend_info();
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "gpt-5",
				"messages": [{"role": "user", "content": "hello"}],
				"moderation": {
					"model": "client-selected-model",
					"policy": {
						"input": { "mode": "score" },
						"output": { "mode": "score" }
					}
				}
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded, ..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(
		forwarded_json["moderation"],
		openai_inline_moderation_value()
	);
}

#[tokio::test]
async fn openai_client_moderation_passthrough_without_config() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let backend_info = openai_test_backend_info();
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
					"model": "gpt-5",
					"messages": [{"role": "user", "content": "hello"}],
					"moderation": {
						"model": "client-selected-model",
						"policy": {
							"input": {
								"mode": "future-mode",
								"future_option": { "enabled": true }
							},
							"output": { "mode": "block" }
						}
					},
					"future_top_level": { "enabled": true }
				}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded, ..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(
		forwarded_json["moderation"],
		json!({
			"model": "client-selected-model",
			"policy": {
				"input": {
					"mode": "future-mode",
					"future_option": { "enabled": true }
				},
				"output": { "mode": "block" }
			}
		})
	);
	assert_eq!(
		forwarded_json["future_top_level"],
		json!({ "enabled": true })
	);
}

#[tokio::test]
async fn openai_inline_moderation_injected_for_responses() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: Some(openai_inline_moderation_param()),
	});
	let backend_info = openai_test_backend_info();
	let req = ::http::Request::builder()
		.uri("/v1/responses")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "gpt-5",
				"input": "hello"
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		upstream_route_type,
		..
	} = provider
		.process_responses_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI responses request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(upstream_route_type, RouteType::Responses);
	assert_eq!(
		forwarded_json["moderation"],
		openai_inline_moderation_value()
	);
}

#[rstest::rstest]
#[case::client_value_kept(None, json!({"model": "client-model"}))]
#[case::provider_value_wins(
	Some(openai_inline_moderation_param()),
	openai_inline_moderation_value()
)]
fn moderation_reaches_responses_from_completions(
	#[case] configured: Option<openai::ModerationParam>,
	#[case] expected: Value,
) {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: configured,
	});
	let request = serde_json::from_value(json!({
		"model": "gpt-5",
		"messages": [{"role": "user", "content": "hello"}],
		"moderation": {"model": "client-model"},
	}))
	.unwrap();
	let rendered = ChatTranslation {
		input: InputFormat::Completions,
		output: ChatFormat::OpenAIResponses,
	}
	.render_request(
		types::ChatRequest::Completions(request),
		&ChatRequestContext {
			provider: &provider,
			headers: &HeaderMap::new(),
			prompt_caching: None,
			catalog: None,
		},
	)
	.unwrap();
	let forwarded: Value = serde_json::from_slice(&rendered.body).unwrap();
	assert_eq!(forwarded["moderation"], expected);
}

#[test]
fn openai_inline_moderation_injected_after_messages_translation() {
	let mut cases = Vec::new();
	for moderation in [None, Some(openai_inline_moderation_param())] {
		let configured = moderation.is_some();
		let provider = AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation,
		});
		for output in [ChatFormat::OpenAICompletions, ChatFormat::OpenAIResponses] {
			let request = serde_json::from_value(json!({
				"model": "gpt-5",
				"max_tokens": 64,
				"messages": [{"role": "user", "content": "hello"}]
			}))
			.unwrap();
			let rendered = ChatTranslation {
				input: InputFormat::Messages,
				output,
			}
			.render_request(
				types::ChatRequest::Messages(request),
				&ChatRequestContext {
					provider: &provider,
					headers: &HeaderMap::new(),
					prompt_caching: None,
					catalog: None,
				},
			)
			.unwrap();
			let forwarded: Value = serde_json::from_slice(&rendered.body).unwrap();
			cases.push(json!({
				"format": format!("{output:?}"),
				"moderation_configured": configured,
				"moderation": forwarded.get("moderation"),
			}));
		}
	}
	insta::assert_json_snapshot!(cases, @r#"
[
  {
    "format": "OpenAICompletions",
    "moderation_configured": false,
    "moderation": null
  },
  {
    "format": "OpenAIResponses",
    "moderation_configured": false,
    "moderation": null
  },
  {
    "format": "OpenAICompletions",
    "moderation_configured": true,
    "moderation": {
      "model": "omni-moderation-latest",
      "policy": {
        "input": {
          "mode": "block"
        },
        "output": {
          "mode": "score"
        }
      }
    }
  },
  {
    "format": "OpenAIResponses",
    "moderation_configured": true,
    "moderation": {
      "model": "omni-moderation-latest",
      "policy": {
        "input": {
          "mode": "block"
        },
        "output": {
          "mode": "score"
        }
      }
    }
  }
]
"#);
}

// The translated Messages request keeps the client's stream flag, with moderation applied.
#[test]
fn messages_to_responses_keeps_stream_flag() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: Some(openai_inline_moderation_param()),
	});
	for stream in [false, true] {
		let request = serde_json::from_value(json!({
			"model": "gpt-5",
			"max_tokens": 64,
			"stream": stream,
			"messages": [{"role": "user", "content": "hello"}]
		}))
		.unwrap();
		let rendered = ChatTranslation {
			input: InputFormat::Messages,
			output: ChatFormat::OpenAIResponses,
		}
		.render_request(
			types::ChatRequest::Messages(request),
			&ChatRequestContext {
				provider: &provider,
				headers: &HeaderMap::new(),
				prompt_caching: None,
				catalog: None,
			},
		)
		.unwrap();
		let forwarded: Value = serde_json::from_slice(&rendered.body).unwrap();
		assert_eq!(forwarded["stream"], json!(stream));
		assert_eq!(forwarded["moderation"], openai_inline_moderation_value());
		assert_eq!(forwarded["max_output_tokens"], json!(64));
	}
}

#[test]
fn openai_response_passthrough_preserves_moderation_fields() {
	let completion_response: types::completions::Response = serde_json::from_value(json!({
		"model": "gpt-5",
		"usage": null,
		"choices": [],
		"moderation": {
			"input": { "flagged": false },
			"output": { "flagged": true }
		}
	}))
	.expect("completion response should deserialize");
	let completion_roundtrip =
		serde_json::to_value(completion_response).expect("completion response should serialize");
	assert_eq!(
		completion_roundtrip["moderation"],
		json!({
			"input": { "flagged": false },
			"output": { "flagged": true }
		})
	);

	let responses_response: types::responses::Response = serde_json::from_value(json!({
		"id": "resp_123",
		"status": "completed",
		"output": [],
		"model": "gpt-5",
		"moderation": {
			"input": { "flagged": false },
			"output": { "flagged": true }
		}
	}))
	.expect("responses response should deserialize");
	let responses_roundtrip =
		serde_json::to_value(responses_response).expect("responses response should serialize");
	assert_eq!(
		responses_roundtrip["moderation"],
		json!({
			"input": { "flagged": false },
			"output": { "flagged": true }
		})
	);
}

#[tokio::test]
async fn openai_provider_normalizes_max_tokens_before_forwarding() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.openai.com", 443)),
		inputs,
	};
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "gpt-5.4",
				"max_tokens": 1024,
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert!(forwarded_json.get("max_tokens").is_none());
	assert_eq!(forwarded_json["max_completion_tokens"], json!(1024));
	assert_eq!(llm_request.params.max_tokens, Some(1024));
}

#[tokio::test]
async fn openai_provider_normalizes_max_tokens_after_model_alias() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.openai.com", 443)),
		inputs,
	};
	let policy = Policy {
		model_aliases: std::collections::HashMap::from([(
			strng::new("fast-model"),
			strng::new("gpt-5.4"),
		)]),
		..Default::default()
	};
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "fast-model",
				"max_tokens": 1024,
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_completions_request(
			&backend_info,
			Some(&policy),
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(forwarded_json["model"], json!("gpt-5.4"));
	assert!(forwarded_json.get("max_tokens").is_none());
	assert_eq!(forwarded_json["max_completion_tokens"], json!(1024));
	assert_eq!(llm_request.request_model, "gpt-5.4");
	assert_eq!(llm_request.params.max_tokens, Some(1024));
}

#[tokio::test]
async fn openai_provider_preserves_max_tokens_for_non_gpt_models() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("localhost", 11434)),
		inputs,
	};
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "llama3.1",
				"max_tokens": 1024,
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("OpenAI-compatible completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(forwarded_json["max_tokens"], json!(1024));
	assert!(forwarded_json.get("max_completion_tokens").is_none());
	assert_eq!(llm_request.params.max_tokens, Some(1024));
}

#[tokio::test]
async fn count_tokens_resolves_model_alias_once_for_upstream_request() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.anthropic.com", 443)),
		inputs,
	};
	let policy = Policy {
		model_aliases: std::collections::HashMap::from([
			(strng::new("short-name"), strng::new("middle-name")),
			(strng::new("middle-name"), strng::new("final-name")),
		]),
		..Default::default()
	};
	let req = ::http::Request::builder()
		.uri("/v1/messages/count_tokens")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "short-name",
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_count_tokens_request(&backend_info, req, Some(&policy), &mut None, None)
		.await
		.expect("count_tokens request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(forwarded_json["model"], json!("middle-name"));
	assert_eq!(llm_request.request_model, "middle-name");
}

#[tokio::test]
async fn count_tokens_uses_native_endpoint_after_model_alias() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: None,
		project_id: strng::new("test-project"),
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("us-central1-aiplatform.googleapis.com", 443)),
		inputs,
	};
	let policy = Policy {
		model_aliases: std::collections::HashMap::from([(
			strng::new("short-name"),
			strng::new("claude-3-5-sonnet"),
		)]),
		..Default::default()
	};
	let req = ::http::Request::builder()
		.uri("/v1/messages/count_tokens")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "short-name",
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		upstream_route_type,
		..
	} = provider
		.process_count_tokens_request(&backend_info, req, Some(&policy), &mut None, None)
		.await
		.expect("count_tokens request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(upstream_route_type, RouteType::AnthropicTokenCount);
	assert_eq!(forwarded_json["model"], json!("claude-3-5-sonnet"));
	assert_eq!(llm_request.request_model, "claude-3-5-sonnet");
}

fn gemini_generate_content_request(uri: &str) -> ::http::Request<Body> {
	::http::Request::builder()
		.uri(uri)
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"contents": [{"role": "user", "parts": [{"text": "hello"}]}],
				"someNewTopLevelField": {"a": true}
			}"#
				.to_vec(),
		))
		.unwrap()
}

fn vertex_backend_info() -> crate::http::auth::BackendInfo {
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;
	crate::http::auth::BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("aiplatform.googleapis.com", 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	}
}

#[tokio::test]
async fn gemini_generate_content_forwards_unknown_top_level_fields() {
	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: None,
		project_id: strng::new("test-project"),
	});
	let req = gemini_generate_content_request(
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
	);

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_gemini_request(
			&vertex_backend_info(),
			None,
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("generateContent request should process")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert!(!llm_request.streaming);

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(forwarded_json["someNewTopLevelField"], json!({"a": true}));
	assert_eq!(forwarded_json["contents"][0]["parts"][0]["text"], "hello");
	assert!(
		forwarded_json.get("model").is_none(),
		"the model rides the path, not the body: {forwarded_json}"
	);
}

#[tokio::test]
async fn gemini_stream_without_alt_sse_is_a_json_stream() {
	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: None,
		project_id: strng::new("test-project"),
	});
	for (uri, json_stream) in [
		(
			"https://example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent",
			true,
		),
		(
			"https://example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=json",
			true,
		),
		(
			"https://example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
			false,
		),
	] {
		let RequestResult::Success { llm_request, .. } = provider
			.process_gemini_request(
				&vertex_backend_info(),
				None,
				gemini_generate_content_request(uri),
				false,
				&mut None,
				false,
				None,
			)
			.await
			.expect("streaming request should process")
		else {
			panic!("expected forwarded request for {uri}");
		};
		assert!(llm_request.streaming, "{uri}");
		assert_eq!(llm_request.gemini_json_stream, json_stream, "{uri}");
	}
}

fn gemini_count_tokens_request(uri: &str) -> ::http::Request<Body> {
	::http::Request::builder()
		.uri(uri)
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"contents": [{"role": "user", "parts": [{"text": "hello"}]}],
				"someNewField": {"a": true}
			}"#
				.to_vec(),
		))
		.unwrap()
}

#[tokio::test]
async fn gemini_count_tokens_passes_body_through_on_vertex() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: None,
		project_id: strng::new("test-project"),
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("aiplatform.googleapis.com", 443)),
		inputs,
	};
	let req =
		gemini_count_tokens_request("https://example.com/v1beta/models/gemini-2.5-flash:countTokens");

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		upstream_route_type,
		..
	} = provider
		.process_gemini_count_tokens_request(&backend_info, None, req, &mut None)
		.await
		.expect("countTokens request should process")
	else {
		panic!("expected forwarded request");
	};

	assert_eq!(upstream_route_type, RouteType::GeminiCountTokens);
	assert_eq!(llm_request.input_format, InputFormat::GeminiCountTokens);
	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert!(!llm_request.streaming);

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(forwarded_json["someNewField"], json!({"a": true}));
	assert_eq!(forwarded_json["contents"][0]["parts"][0]["text"], "hello");
	assert!(
		forwarded_json.get("model").is_none(),
		"the model rides the path, not the body: {forwarded_json}"
	);
}

#[tokio::test]
async fn gemini_count_tokens_applies_model_alias_and_rewrites_upstream_path() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from((gemini::DEFAULT_HOST_STR, 443)),
		inputs,
	};
	let policy = Policy {
		model_aliases: std::collections::HashMap::from([(
			strng::new("fast"),
			strng::new("gemini-2.5-flash"),
		)]),
		..Default::default()
	};
	let req = gemini_count_tokens_request("https://example.com/v1beta/models/fast:countTokens");

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
		..
	} = provider
		.process_gemini_count_tokens_request(&backend_info, Some(&policy), req, &mut None)
		.await
		.expect("countTokens request should process")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(llm_request.request_model, "gemini-2.5-flash");

	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(
		forwarded.uri().path(),
		"/v1beta/models/gemini-2.5-flash:countTokens"
	);
	assert_eq!(forwarded.uri().query(), None);
	assert_eq!(
		forwarded.uri().authority().map(|a| a.as_str()),
		Some(gemini::DEFAULT_HOST_STR)
	);
}

#[tokio::test]
async fn gemini_count_tokens_on_non_gemini_upstream_is_unsupported() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.anthropic.com", 443)),
		inputs,
	};
	let req =
		gemini_count_tokens_request("https://example.com/v1beta/models/claude-opus-4:countTokens");

	let err = provider
		.process_gemini_count_tokens_request(&backend_info, None, req, &mut None)
		.await
		.expect_err("countTokens against a non-Gemini upstream must be rejected");
	assert!(matches!(err, AIError::UnsupportedConversion(_)), "{err}");
}

#[test]
fn gemini_count_tokens_response_reports_total_tokens() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let req = LLMRequest {
		input_format: InputFormat::GeminiCountTokens,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "gemini-2.5-flash".into(),
		provider: "gcp.gemini".into(),
		..Default::default()
	};
	let body = br#"{"totalTokens":31,"promptTokensDetails":[{"modality":"TEXT","tokenCount":31}]}"#;
	let buffered = BufferedResponse {
		managed_body: Body::empty(),
		parts: ::http::Response::new(()).into_parts().0,
		bytes: bytes::Bytes::from_static(body),
	};

	let log = AsyncLog::<llm::LLMInfo>::default();
	let resp = provider
		.process_gemini_count_tokens_response(req, buffered, None, &log)
		.expect("countTokens response should process");
	assert_eq!(
		log.take().expect("llm info").response.count_tokens,
		Some(31)
	);
	assert!(resp.headers().get(header::CONTENT_LENGTH).is_none());
}

#[tokio::test]
async fn anthropic_count_tokens_preserves_upstream_errors() {
	let provider = AIProvider::bedrock(bedrock::Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});
	let req = LLMRequest {
		input_format: InputFormat::CountTokens,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
		provider: "aws.bedrock".into(),
		..Default::default()
	};
	let body =
		bytes::Bytes::from_static(br#"{"message":"The provided model does not support CountTokens"}"#);
	let mut parts = ::http::Response::new(()).into_parts().0;
	parts.status = ::http::StatusCode::BAD_REQUEST;
	let buffered = BufferedResponse {
		managed_body: Body::empty(),
		parts,
		bytes: body.clone(),
	};

	let resp = provider
		.process_count_tokens_response(req, buffered, None, &Default::default())
		.expect("error response should process");
	assert_eq!(resp.status(), ::http::StatusCode::BAD_REQUEST);
	assert_eq!(resp.into_body().collect().await.unwrap().to_bytes(), body);
}

const BEDROCK_COUNT_TOKENS_BODY: &[u8] = br#"{
	"model": "global.anthropic.claude-opus-5-5",
	"system": "You are terse.",
	"messages": [{"role": "user", "content": "Count the tokens in this sentence, please."}]
}"#;

async fn bedrock_count_tokens(
	endpoint_preference: bedrock::BedrockEndpointPreference,
) -> RequestResult {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::bedrock(bedrock::Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference,
	});
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("bedrock-runtime.us-east-1.amazonaws.com", 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	};
	let req = ::http::Request::builder()
		.uri("/v1/messages/count_tokens")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(bytes::Bytes::from_static(
			BEDROCK_COUNT_TOKENS_BODY,
		)))
		.unwrap();
	provider
		.process_count_tokens_request(&backend_info, req, None, &mut None, None)
		.await
		.expect("count_tokens request should process")
}

#[tokio::test]
async fn bedrock_runtime_count_tokens_answers_locally() {
	let RequestResult::DirectResponse(resp) =
		bedrock_count_tokens(bedrock::BedrockEndpointPreference::RuntimeOnly).await
	else {
		panic!("Runtime count_tokens must not go upstream");
	};

	assert_eq!(resp.status(), ::http::StatusCode::OK);
	let json: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes())
		.expect("response should be JSON");
	let count = json["input_tokens"].as_u64().expect("input_tokens");
	assert!(count > 0, "local count must be non-zero");
	let req: types::count_tokens::Request =
		serde_json::from_slice(BEDROCK_COUNT_TOKENS_BODY).expect("count_tokens body");
	assert_eq!(count, local_token_count(&req));
}

#[tokio::test]
async fn bedrock_mantle_count_tokens_forwards_native_request() {
	let RequestResult::Success {
		request,
		upstream_route_type,
		llm_request,
		..
	} = bedrock_count_tokens(bedrock::BedrockEndpointPreference::MantleOnly).await
	else {
		panic!("Mantle count_tokens must go upstream");
	};

	assert_eq!(upstream_route_type, RouteType::AnthropicTokenCount);
	assert_eq!(
		llm_request.request_model,
		"global.anthropic.claude-opus-5-5"
	);
	let body: Value = serde_json::from_slice(&request.collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::from_slice::<Value>(BEDROCK_COUNT_TOKENS_BODY).unwrap()
	);
}

#[tokio::test]
async fn vertex_anthropic_messages_prepares_vertex_body() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: Some(strng::new("us-central1")),
		project_id: strng::new("test-project"),
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("us-central1-aiplatform.googleapis.com", 443)),
		inputs,
	};
	let req = ::http::Request::builder()
		.uri("/v1/messages")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "claude-haiku-4-5-20251001",
				"max_tokens": 64,
				"messages": [{"role": "user", "content": "say hi"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		upstream_route_type,
		..
	} = provider
		.process_messages_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("Vertex Anthropic messages request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(upstream_route_type, RouteType::Messages);
	assert!(forwarded_json.get("model").is_none());
	assert_eq!(
		forwarded_json["anthropic_version"],
		json!("vertex-2023-10-16")
	);
}

#[tokio::test]
async fn vertex_anthropic_fast_mode_keeps_speed_without_unsupported_beta() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Vertex(vertex::Provider {
		model_override: None,
		region: Some(strng::new("us-central1")),
		project_id: strng::new("test-project"),
	});
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("us-central1-aiplatform.googleapis.com", 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	};
	let req = ::http::Request::builder()
		.uri("http://localhost/v1/messages")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.header("anthropic-beta", "claude-code-20250219")
		.body(Body::from(
			br#"{
				"model": "claude-haiku-4-5-20251001",
				"max_tokens": 64,
				"speed": "fast",
				"messages": [{"role": "user", "content": "say hi"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_messages_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("Vertex Anthropic messages request should process")
	else {
		panic!("expected forwarded request");
	};
	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	let betas: Vec<_> = forwarded
		.headers()
		.get_all("anthropic-beta")
		.iter()
		.collect();
	assert_eq!(betas, ["claude-code-20250219"]);
	let body = forwarded.into_body().collect().await.unwrap().to_bytes();
	let json: Value = serde_json::from_slice(&body).expect("forwarded body should be JSON");
	assert_eq!(json["speed"], "fast", "{json}");
}

#[rstest::rstest]
#[case::priority("priority", "claude-code-20250219,fast-mode-2026-02-01")]
#[case::ultrafast("ultrafast", "claude-code-20250219,fast-mode-2026-02-01")]
#[case::default("default", "claude-code-20250219")]
#[tokio::test]
async fn completions_to_anthropic_adds_fast_mode_beta_for_service_tier(
	#[case] service_tier: &str,
	#[case] expected: &str,
) {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Anthropic(anthropic::Provider {
		model_override: None,
	});
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.anthropic.com", 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	};
	let body = json!({
		"model": "claude-haiku-4-5-20251001",
		"service_tier": service_tier,
		"messages": [{"role": "user", "content": "say hi"}]
	});
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.header("anthropic-beta", "claude-code-20250219")
		.body(Body::from(serde_json::to_vec(&body).unwrap()))
		.unwrap();

	let RequestResult::Success {
		request: forwarded, ..
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let betas: Vec<_> = forwarded
		.headers()
		.get_all("anthropic-beta")
		.iter()
		.collect();
	assert_eq!(betas, [expected]);
}

#[test]
fn vertex_anthropic_drops_unsupported_beta_headers() {
	// Vertex rejects the whole request if any anthropic-beta value is one it does not support.
	let provider = vertex_provider("claude-haiku-4-5@20251001");
	for route_type in [RouteType::Messages, RouteType::AnthropicTokenCount] {
		for (beta, expected) in [
			(
				"claude-code-20250219,advisor-tool-2026-03-01",
				Some("claude-code-20250219"),
			),
			("advisor-tool-2026-03-01", None),
		] {
			let mut req = crate::http::tests_common::request(
				"https://example.com/v1/messages",
				::http::Method::POST,
				&[("anthropic-beta", beta)],
			);
			provider
				.set_required_fields(&mut req, route_type, None, None)
				.unwrap();
			assert_eq!(
				req
					.headers()
					.get("anthropic-beta")
					.map(|v| v.to_str().unwrap()),
				expected,
				"{route_type:?} / {beta}"
			);
		}
	}
}

#[tokio::test]
async fn provider_model_is_set_before_llm_transformations() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: Some("gcp/failover-model".into()),
		moderation: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.openai.com", 443)),
		inputs,
	};
	let policy = Policy {
		transformations: Some(
			[(
				"model".to_string(),
				std::sync::Arc::new(
					crate::cel::Expression::new_strict(r#"llmRequest.model.stripPrefix("gcp/")"#).unwrap(),
				),
			)]
			.into_iter()
			.collect(),
		),
		..Default::default()
	};
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "public-model",
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_completions_request(
			&backend_info,
			Some(&policy),
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(forwarded_json["model"], json!("failover-model"));
	assert_eq!(llm_request.request_model, "failover-model");
}

#[tokio::test]
async fn messages_to_completions_final_transformation() {
	use crate::llm::policy::Policy;

	async fn create_llm_request(vec_body: Vec<u8>, policy: Option<&Policy>) -> (Request, RouteType) {
		let provider = custom_provider(custom::ProviderFormat::Completions);
		let backend_info = openai_test_backend_info();
		let req = ::http::Request::builder()
			.uri("/v1/messages")
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(Body::from(vec_body))
			.unwrap();
		let RequestResult::Success {
			request: forwarded,
			upstream_route_type,
			..
		} = provider
			.process_messages_request(&backend_info, policy, req, false, &mut None, false, None)
			.await
			.expect("Anthropic messages request should translate to OpenAI completions")
		else {
			panic!("expected forwarded request");
		};
		(forwarded, upstream_route_type)
	}
	let expr = |e: &str| std::sync::Arc::new(crate::cel::Expression::new_strict(e).unwrap());

	let policy = Policy {
		final_transformations: Some(
			[
				// Only true final-conversion: `system` became messages[0].
				(
					"converted_message_count".to_string(),
					expr("llmRequest.messages.size()"),
				),
				// Mutate a field carried through the conversion.
				("max_tokens".to_string(), expr("32")),
				("reasoning_effort".to_string(), expr("fail(\"remove\")")),
			]
			.into_iter()
			.collect(),
		),
		..Default::default()
	};

	let vec_body = br#"{
				"model": "gpt-5.6",
				"max_tokens": 64,
				"system": "be brief",
				"messages": [{"role": "user", "content": "hello"}],
				"tools": [{
					"name": "get_weather",
					"description": "Look up the weather",
					"input_schema": {
						"type": "object",
						"properties": {"city": {"type": "string"}},
						"required": ["city"]
					}
				}]
			}"#
		.to_vec();

	let (forwarded, upstream_route_type) = create_llm_request(vec_body.clone(), Some(&policy)).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(upstream_route_type, RouteType::Completions);
	// The request really was converted to completions format.
	assert_eq!(forwarded_json["messages"][0]["role"], json!("system"));
	// 2 (system + user), not the 1 message the client sent.
	assert_eq!(forwarded_json["converted_message_count"], json!(2));
	assert_eq!(forwarded_json["max_tokens"], json!(32));
	// Indexing returns Null for a missing key too, so assert on key presence.
	let reasoning_effort = forwarded_json.get("reasoning_effort");
	assert!(
		reasoning_effort.is_none(),
		"reasoning_effort should be removed, got: {reasoning_effort:?}"
	);

	let (forwarded, upstream_route_type) = create_llm_request(vec_body, None).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(upstream_route_type, RouteType::Completions);
	// The request really was converted to completions format.
	assert_eq!(forwarded_json["messages"][0]["role"], json!("system"));
	// 2 (system + user), not the 1 message the client sent.
	assert_eq!(forwarded_json["max_completion_tokens"], json!(64));
	// Indexing returns Null for a missing key too, so assert on key presence.
	let reasoning_effort = forwarded_json.get("reasoning_effort");
	assert_eq!(reasoning_effort, Some(&json!("none")));
}

#[tokio::test]
async fn detect_final_transformations_skip_opaque_bodies() {
	use crate::llm::policy::Policy;

	async fn create_detect_request(
		content_type: &str,
		body: &[u8],
		policy: Option<&Policy>,
	) -> (Request, RouteType) {
		let provider = AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		});
		let backend_info = openai_test_backend_info();
		let req = ::http::Request::builder()
			.uri("/v1/passthrough")
			.header(::http::header::CONTENT_TYPE, content_type)
			.body(Body::from(body.to_vec()))
			.unwrap();
		let RequestResult::Success {
			request: forwarded,
			upstream_route_type,
			..
		} = provider
			.process_detect_request(&backend_info, policy, req, &mut None)
			.await
			.expect("detect request should process")
		else {
			panic!("expected forwarded request");
		};
		(forwarded, upstream_route_type)
	}

	let expr = |e: &str| std::sync::Arc::new(crate::cel::Expression::new_strict(e).unwrap());
	let policy = Policy {
		final_transformations: Some(
			[("max_tokens".to_string(), expr("32"))]
				.into_iter()
				.collect(),
		),
		..Default::default()
	};

	// Inner spaces and key order survive only if the body is never round-tripped through serde.
	let json_body = br#"{ "model": "gpt-4o", "max_tokens": 64 }"#;

	// A non-JSON content type is passed through opaquely even when the body happens to parse as
	// JSON, so final transformations must not rewrite (or re-serialize) it.
	let (forwarded, route_type) = create_detect_request("text/plain", json_body, Some(&policy)).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	assert_eq!(route_type, RouteType::Detect);
	assert_eq!(
		forwarded_body.as_ref(),
		json_body.as_slice(),
		"passthrough body must be forwarded byte-for-byte"
	);

	// A body that fails to parse falls back to raw passthrough, which must not become an error.
	let raw_body = b"\x00\x01not json at all";
	let (forwarded, route_type) =
		create_detect_request("application/octet-stream", raw_body, Some(&policy)).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	assert_eq!(route_type, RouteType::Detect);
	assert_eq!(forwarded_body.as_ref(), raw_body.as_slice());

	// Malformed JSON under a JSON content type takes the same raw fallback.
	let bad_json = br#"{"model": "gpt-4o", "#;
	let (forwarded, route_type) =
		create_detect_request("application/json", bad_json, Some(&policy)).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	assert_eq!(route_type, RouteType::Detect);
	assert_eq!(forwarded_body.as_ref(), bad_json.as_slice());

	// A genuine JSON detect body is still transformed: this is the behavior the guard preserves.
	let (forwarded, route_type) =
		create_detect_request("application/json", json_body, Some(&policy)).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(route_type, RouteType::Detect);
	assert_eq!(forwarded_json["max_tokens"], json!(32));
	assert_eq!(forwarded_json["model"], json!("gpt-4o"));

	// Without a policy the JSON body is unchanged apart from the parse/serialize round trip.
	let (forwarded, _) = create_detect_request("application/json", json_body, None).await;
	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(forwarded_json["max_tokens"], json!(64));
}

#[tokio::test]
async fn bedrock_transformed_provider_model_is_used_for_upstream_path() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::bedrock(bedrock::Provider {
		model_override: Some(strng::new("bedrock-runtime/us/amazon.nova-pro-v1:0")),
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("bedrock-runtime.us-east-1.amazonaws.com", 443)),
		inputs,
	};
	let policy = Policy {
		transformations: Some(
			[(
				"model".to_string(),
				std::sync::Arc::new(
					crate::cel::Expression::new_strict(
						r#"llmRequest.model.stripPrefix("bedrock-runtime/us/")"#,
					)
					.unwrap(),
				),
			)]
			.into_iter()
			.collect(),
		),
		..Default::default()
	};
	let expected_model = "amazon.nova-pro-v1:0";

	let req = ::http::Request::builder()
		.uri("https://gateway.example.com/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			json!({
				"model": "client-model",
				"messages": [{"role": "user", "content": "hello"}],
				"stream": true,
			})
			.to_string(),
		))
		.unwrap();

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_completions_request(
			&backend_info,
			Some(&policy),
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("Bedrock completions request should process")
	else {
		panic!("expected forwarded request");
	};

	assert_eq!(llm_request.request_model, expected_model);
	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("Bedrock upstream request should be finalized");
	assert_eq!(
		forwarded.uri().path(),
		format!("/model/{expected_model}/converse-stream")
	);
}

#[tokio::test]
async fn bedrock_provider_model_overrides_client_model() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let configured_model = "amazon.nova-pro-v1:0";
	let provider = AIProvider::bedrock(bedrock::Provider {
		model_override: Some(strng::new(configured_model)),
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("bedrock-runtime.us-east-1.amazonaws.com", 443)),
		inputs,
	};
	let req = ::http::Request::builder()
		.uri("https://gateway.example.com/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "client-model",
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_completions_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("Bedrock completions request should process")
	else {
		panic!("expected forwarded request");
	};

	assert_eq!(llm_request.request_model, configured_model);
	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("Bedrock upstream request should be finalized");
	assert_eq!(
		forwarded.uri().path(),
		format!("/model/{configured_model}/converse")
	);
}

#[tokio::test]
async fn llm_transformations_can_set_missing_model() {
	use crate::http::auth::BackendInfo;
	use crate::llm::policy::Policy;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.openai.com", 443)),
		inputs,
	};
	let policy = Policy {
		transformations: Some(
			[(
				"model".to_string(),
				std::sync::Arc::new(crate::cel::Expression::new_strict(r#""transformed-model""#).unwrap()),
			)]
			.into_iter()
			.collect(),
		),
		..Default::default()
	};
	let req = ::http::Request::builder()
		.uri("/v1/chat/completions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"messages": [{"role": "user", "content": "hello"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		..
	} = provider
		.process_completions_request(
			&backend_info,
			Some(&policy),
			req,
			false,
			&mut None,
			false,
			None,
		)
		.await
		.expect("OpenAI completions request should process")
	else {
		panic!("expected forwarded request");
	};

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");

	assert_eq!(forwarded_json["model"], json!("transformed-model"));
	assert_eq!(llm_request.request_model, "transformed-model");
}

#[test]
fn copilot_required_fields() {
	let provider = AIProvider::Copilot(copilot::Provider {
		model_override: None,
	});
	let mut authorization = HeaderValue::from_static("Bearer configured-token");
	authorization.set_sensitive(true);
	let mut req = ::http::Request::builder()
		.header(header::AUTHORIZATION, authorization)
		.header("editor-version", "custom-editor")
		.header("x-initiator", "incoming")
		.body(Body::empty())
		.unwrap();

	provider
		.set_required_fields(&mut req, RouteType::Completions, None, None)
		.unwrap();

	let headers = req.headers();
	assert_eq!(headers[header::CONTENT_TYPE], "application/json");
	assert_eq!(
		headers["editor-version"],
		concat!("agentgateway/", env!("CARGO_PKG_VERSION"))
	);
	assert_eq!(headers["openai-intent"], "conversation-agent");
	assert_eq!(headers["x-github-api-version"], "2025-10-01");
	assert_eq!(headers["x-initiator"], "agent");
	assert_eq!(headers["x-interaction-type"], "conversation-agent");
	assert_eq!(headers[header::AUTHORIZATION], "Bearer configured-token");
	assert!(headers[header::AUTHORIZATION].is_sensitive());
}

#[tokio::test]
async fn copilot_anthropic_model_uses_messages_route() {
	use crate::http::auth::BackendInfo;
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;

	let provider = AIProvider::Copilot(copilot::Provider {
		model_override: None,
	});
	let inputs = setup_proxy_test("{}").unwrap().pi;
	let backend_info = BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from(("api.githubcopilot.com", 443)),
		inputs,
	};
	let req = ::http::Request::builder()
		.uri("/v1/messages")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{
				"model": "claude-sonnet-4",
				"max_tokens": 64,
				"messages": [{"role": "user", "content": "say hi"}]
			}"#
				.to_vec(),
		))
		.unwrap();

	let RequestResult::Success {
		request: forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_messages_request(&backend_info, None, req, false, &mut None, false, None)
		.await
		.expect("Copilot Anthropic messages request should process")
	else {
		panic!("expected forwarded request");
	};

	assert_eq!(upstream_route_type, RouteType::Messages);
	assert_eq!(
		llm_request.cache_convention,
		CacheTokenConvention::InputExcludesCache
	);

	let mut setup_req =
		crate::http::tests_common::request("https://example.com/v1/messages", http::Method::POST, &[]);
	provider
		.setup_request(
			&mut setup_req,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(setup_req.uri().path(), "/v1/messages");

	let forwarded_body = forwarded.collect().await.unwrap().to_bytes();
	let forwarded_json: Value =
		serde_json::from_slice(&forwarded_body).expect("forwarded request should be JSON");
	assert_eq!(forwarded_json["model"], json!("claude-sonnet-4"));
	assert_eq!(forwarded_json["max_tokens"], json!(64));
}

#[test]
fn openai_token_limit_normalization_keeps_explicit_max_completion_tokens() {
	let mut request: types::completions::Request = serde_json::from_value(json!({
		"model": "gpt-5.4",
		"max_tokens": 1024,
		"max_completion_tokens": 2048,
		"messages": [{"role": "user", "content": "hello"}]
	}))
	.expect("valid completions request");

	request.normalize_openai_token_limit();

	assert_eq!(request.max_tokens, None);
	assert_eq!(request.max_completion_tokens, Some(2048));
}

#[test]
fn test_adaptive_thinking_without_effort_maps_to_high_reasoning_effort() {
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "claude-opus-4-6",
		"max_tokens": 256,
		"thinking": {
			"type": "adaptive"
		},
		"messages": [
			{
				"role": "user",
				"content": "Give one concise insight."
			}
		]
	}))
	.expect("valid messages request");

	let translated = conversion::completions::from_messages::translate(&request)
		.expect("messages->completions translation");
	let translated: Value =
		serde_json::from_slice(&translated).expect("translated request should be valid json");

	assert_eq!(translated.get("reasoning_effort"), Some(&json!("high")));
}

#[test]
fn test_completions_reasoning_effort_maps_to_enabled_thinking_budget() {
	let request: types::completions::Request = serde_json::from_value(json!({
		"model": "claude-opus-4-6",
		"messages": [
			{ "role": "user", "content": "Give one concise insight." }
		],
		"reasoning_effort": "minimal"
	}))
	.expect("valid completions request");

	let translated = conversion::messages::from_completions::translate(&request, None, None)
		.expect("completions->messages translation");
	let translated =
		serde_json::to_value(translated).expect("translated request should be valid json");

	assert_eq!(
		translated["thinking"],
		json!({
			"type": "enabled",
			"budget_tokens": 1024
		})
	);
	assert!(translated.get("output_config").is_none());
}

#[test]
fn test_completions_json_schema_response_format_maps_to_anthropic_output_config() {
	let request: types::completions::Request = serde_json::from_value(json!({
		"model": "claude-opus-4-6",
		"messages": [
			{ "role": "user", "content": "Return one short summary." }
		],
		"response_format": {
			"type": "json_schema",
			"json_schema": {
				"name": "summary_schema",
				"schema": {
					"type": "object",
					"properties": { "summary": { "type": "string" } },
					"required": ["summary"],
					"additionalProperties": false
				}
			}
		}
	}))
	.expect("valid completions request");

	let translated = conversion::messages::from_completions::translate(&request, None, None)
		.expect("completions->messages translation");
	let translated =
		serde_json::to_value(translated).expect("translated request should be valid json");

	assert_eq!(
		translated["output_config"]["format"],
		json!({
			"type": "json_schema",
			"schema": {
				"type": "object",
				"properties": { "summary": { "type": "string" } },
				"required": ["summary"],
				"additionalProperties": false
			}
		})
	);
}

#[test]
fn test_messages_output_config_format_maps_to_openai_response_format() {
	let request: types::messages::Request = serde_json::from_value(json!({
		"model": "claude-opus-4-6",
		"max_tokens": 256,
		"output_config": {
			"format": {
				"type": "json_schema",
				"schema": {
					"type": "object",
					"properties": { "answer": { "type": "number" } },
					"required": ["answer"],
					"additionalProperties": false
				}
			}
		},
		"messages": [
			{
				"role": "user",
				"content": "What is 2+2?"
			}
		]
	}))
	.expect("valid messages request");

	let translated = conversion::completions::from_messages::translate(&request)
		.expect("messages->completions translation");
	let translated: Value =
		serde_json::from_slice(&translated).expect("translated request should be valid json");

	assert_eq!(translated["response_format"]["type"], json!("json_schema"));
	assert_eq!(
		translated["response_format"]["json_schema"]["name"],
		json!("structured_output")
	);
	assert_eq!(
		translated["response_format"]["json_schema"]["schema"],
		json!({
			"type": "object",
			"properties": { "answer": { "type": "number" } },
			"required": ["answer"],
			"additionalProperties": false
		})
	);
}

/// Verifies that `process_response` routes a non-success response through
/// the buffered error path even when the request has `streaming: true`.
///
/// Constructs a Bedrock 400 JSON error response and passes it through
/// `process_response` with a streaming `LLMRequest`. Asserts the returned
/// body is non-empty, valid JSON, and preserves the original error message.
#[tokio::test]
async fn process_response_routes_streaming_error_to_buffered_path() {
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;

	let bedrock = AIProvider::bedrock(bedrock::Provider {
		model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
		region: strng::new("us-west-2"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});

	let error_json = r#"{"message":"Expected toolResult blocks at messages.2.content for the following Ids: tooluse_abc123"}"#;

	let req = LLMRequest {
		input_format: InputFormat::Completions,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "input-model".into(),
		streaming: true,
		..Default::default()
	};

	let body = Body::from(error_json.as_bytes().to_vec());
	let mut resp = Response::new(body);
	*resp.status_mut() = ::http::StatusCode::BAD_REQUEST;
	resp.headers_mut().insert(
		::http::header::CONTENT_TYPE,
		"application/json".parse().unwrap(),
	);

	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);

	let result = bedrock
		.process_response(
			client,
			req,
			LLMResponsePolicies::default(),
			None,
			Default::default(),
			None,
			resp,
		)
		.await
		.expect("process_response should succeed for error responses");

	assert_eq!(result.status(), ::http::StatusCode::BAD_REQUEST);

	let result_body = result.collect().await.unwrap().to_bytes();
	assert!(
		!result_body.is_empty(),
		"error response body must not be empty",
	);

	let parsed: Value =
		serde_json::from_slice(&result_body).expect("translated error should be valid JSON");

	let message = parsed
		.pointer("/error/message")
		.and_then(|v| v.as_str())
		.unwrap_or_default();
	assert!(
		message.contains("toolResult"),
		"translated error should preserve the original message, got: {message}",
	);
}

#[tokio::test]
async fn upstream_encoding_is_applied_after_messages_response_translation() {
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;

	let provider = custom_provider(custom::ProviderFormat::Completions);
	let mut req = llm_request_with_tokens(None);
	req.input_format = InputFormat::Messages;
	req.request_model = "gpt-4o".into();
	req.streaming = false;
	let upstream_body = br#"{"id":"chatcmpl-1","object":"chat.completion","created":0,"model":"gpt-4o","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Hello!"}}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#;
	let compressed = crate::http::compression::encode_body(upstream_body, "br")
		.await
		.unwrap();
	let upstream = ::http::Response::builder()
		.header(::http::header::CONTENT_ENCODING, "br")
		.header(::http::header::CONTENT_LENGTH, compressed.len())
		.body(Body::from(compressed))
		.unwrap();

	let response = provider
		.process_response(
			PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
			req,
			LLMResponsePolicies::default(),
			None,
			Default::default(),
			None,
			upstream,
		)
		.await
		.unwrap();

	// Keep the response plain while later response policies can still replace its body.
	assert!(
		!response
			.headers()
			.contains_key(::http::header::CONTENT_ENCODING)
	);
	assert!(
		response
			.extensions()
			.get::<crate::cel::BufferedBody>()
			.is_none()
	);
	let (parts, body) = response.into_parts();
	let mut body: Value = serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(body["type"], "message");
	assert_eq!(body["content"][0]["text"], "Hello!");
	// Stand in for a later response-body policy mutation.
	body["policy_applied"] = true.into();
	let mut response = Response::from_parts(parts, Body::from(serde_json::to_vec(&body).unwrap()));

	encode_deferred_response(&mut response);
	assert_eq!(response.headers()[::http::header::CONTENT_ENCODING], "br");
	assert!(
		!response
			.headers()
			.contains_key(::http::header::CONTENT_LENGTH)
	);
	let content_encoding = response.headers().typed_get::<ContentEncoding>();
	let (_, body) = crate::http::compression::to_bytes_with_decompression(
		response.into_body(),
		content_encoding.as_ref(),
		1024 * 1024,
	)
	.await
	.unwrap();
	let body: Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["type"], "message");
	assert_eq!(body["policy_applied"], true);
}

async fn guard_messages_reply(
	stop_reason: &str,
	guard: Value,
	webhook: (u16, Value),
	content: LogContentFields,
) -> (
	Result<Response, AIError>,
	LLMLogging,
	crate::http::localratelimit::RateLimit,
) {
	use wiremock::{Mock, MockServer, ResponseTemplate};

	let server = MockServer::start().await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(webhook.0).set_body_json(webhook.1))
		.mount(&server)
		.await;
	let mut guard = guard;
	if let Some(webhook) = guard.get_mut("webhook") {
		webhook["target"] = json!({"host": server.address().to_string()});
	}
	let rate_limit =
		crate::http::localratelimit::RateLimit::try_from(crate::http::localratelimit::RateLimitSpec {
			max_tokens: 20,
			tokens_per_fill: 20,
			fill_interval: std::time::Duration::from_secs(60),
			limit_type: crate::http::localratelimit::RateLimitType::Tokens,
			key: None,
		})
		.unwrap();
	let logging = LLMLogging {
		content,
		..Default::default()
	};
	let mut req = llm_request_with_tokens(Some(45));
	req.streaming = false;
	let upstream = json!({
		"id": "msg_1",
		"type": "message",
		"role": "assistant",
		"model": "claude-opus-5-6",
		"content": [
			{"type": "text", "text": "ssn 123-45-6789"},
			{"type": "tool_use", "id": "toolu_1", "name": "save_note", "input": {"note": "ssn 123-45-6789"}},
		],
		"stop_reason": stop_reason,
		"stop_sequence": null,
		"usage": {"input_tokens": 45, "output_tokens": 10},
	});
	let resp = custom_provider(custom::ProviderFormat::Messages)
		.process_response(
			crate::test_helpers::policy_client(),
			req,
			LLMResponsePolicies {
				local_rate_limit: vec![rate_limit.shared_bucket()],
				prompt_guard: vec![serde_json::from_value(guard).unwrap()],
				..Default::default()
			},
			None,
			logging.clone(),
			None,
			Response::new(Body::from(upstream.to_string())),
		)
		.await;
	(resp, logging, rate_limit)
}

const LOG_ALL: LogContentFields = LogContentFields {
	completion: true,
	tool_calls: true,
};

fn ssn_guard(action: &str) -> Value {
	json!({
		"scope": ["messages", "toolInput"],
		"rejection": {"body": "blocked", "status": 403},
		"regex": {"action": action, "rules": [{"builtin": "ssn"}]},
	})
}

#[rstest::rstest]
#[case::passed(
	json!({"regex": {"action": "reject", "rules": [{"pattern": "absent"}]}}),
	(200, json!({})),
	Some(GuardrailAction::Allow),
	Some(("ssn 123-45-6789", "ssn 123-45-6789"))
)]
#[case::masked(
	ssn_guard("mask"),
	(200, json!({})),
	Some(GuardrailAction::Mask),
	Some(("ssn <SSN>", "ssn <SSN>"))
)]
// Webhooks only inspect messages.
#[case::masked_by_webhook(
	json!({"webhook": {}}),
	(200, json!({"action": {"body": {"choices": [
		{"message": {"role": "assistant", "content": "ssn hidden"}}
	]}}})),
	Some(GuardrailAction::Mask),
	Some(("ssn hidden", "ssn 123-45-6789"))
)]
#[case::rejected(ssn_guard("reject"), (200, json!({})), Some(GuardrailAction::Reject), None)]
#[case::rejected_by_webhook(
	json!({"webhook": {}}),
	(200, json!({"action": {"body": "blocked", "status_code": 403}})),
	Some(GuardrailAction::Reject),
	None
)]
#[case::guard_failed(json!({"webhook": {}}), (503, json!({})), None, None)]
#[tokio::test]
async fn schema_failure_is_guarded_only_in_logs(
	#[case] guard: Value,
	#[case] webhook: (u16, Value),
	#[case] action: Option<GuardrailAction>,
	#[case] logged: Option<(&str, &str)>,
) {
	let (resp, logging, rate_limit) =
		guard_messages_reply("schema_enforcement_failed", guard, webhook, LOG_ALL).await;

	let resp = resp.expect("the guard outcome does not replace the schema error");
	assert_eq!(resp.status(), ::http::StatusCode::BAD_REQUEST);
	let body = resp.into_body().collect().await.unwrap().to_bytes();
	assert_eq!(
		serde_json::from_slice::<Value>(&body).unwrap(),
		json!({"error": {
			"message": "Model output did not match the requested schema",
			"type": "schema_enforcement_failed",
			"param": null,
			"code": "schema_enforcement_failed",
		}})
	);

	let response = logging.response.take().unwrap().response;
	assert_eq!(response.input_tokens, Some(45));
	assert_eq!(response.output_tokens, Some(10));
	assert_eq!(
		response.finish_reasons,
		Some(vec!["schema_enforcement_failed".into()])
	);
	assert_eq!(
		response.completion,
		logged.map(|(text, _)| vec![text.to_string()])
	);
	assert_eq!(
		response
			.output_messages
			.map(|m| serde_json::to_value(m).unwrap()[0]["content"][0]["arguments"].clone()),
		logged.map(|(_, note)| json!({"note": note}))
	);
	assert_eq!(
		logging
			.guardrails
			.take()
			.unwrap_or_default()
			.first()
			.map(|g| g.action),
		action
	);

	let plain = ::http::Request::new(Body::empty());
	let exec = cel::Executor::new_request(&plain);
	assert!(rate_limit.charge_tokens(Some(11), &exec).is_err());
	assert!(rate_limit.charge_tokens(Some(10), &exec).is_ok());
}

#[rstest::rstest]
#[case::nothing_logged(false, false, None)]
#[case::completion_logged(true, false, Some(GuardrailAction::Reject))]
#[case::tool_calls_logged(false, true, Some(GuardrailAction::Reject))]
#[tokio::test]
async fn schema_failure_is_guarded_only_when_content_is_logged(
	#[case] completion: bool,
	#[case] tool_calls: bool,
	#[case] action: Option<GuardrailAction>,
) {
	let content = LogContentFields {
		completion,
		tool_calls,
	};
	let (resp, logging, _) = guard_messages_reply(
		"schema_enforcement_failed",
		ssn_guard("reject"),
		(200, json!({})),
		content,
	)
	.await;
	assert_eq!(resp.unwrap().status(), ::http::StatusCode::BAD_REQUEST);

	let response = logging.response.take().unwrap().response;
	assert_eq!(response.output_tokens, Some(10));
	assert!(response.completion.is_none());
	assert!(response.output_messages.is_none());
	let guardrails = logging.guardrails.take().unwrap_or_default();
	assert_eq!(guardrails.first().map(|g| g.action), action);
}

#[tokio::test]
async fn guard_outcome_replaces_other_replies() {
	let (resp, ..) = guard_messages_reply(
		"tool_use",
		ssn_guard("reject"),
		(200, json!({})),
		LogContentFields::default(),
	)
	.await;
	let resp = resp.unwrap();
	assert_eq!(resp.status(), ::http::StatusCode::FORBIDDEN);
	assert_eq!(
		resp.into_body().collect().await.unwrap().to_bytes(),
		"blocked"
	);

	let (resp, ..) = guard_messages_reply(
		"tool_use",
		json!({"webhook": {}}),
		(503, json!({})),
		LogContentFields::default(),
	)
	.await;
	assert!(matches!(resp, Err(AIError::PromptWebhookError)));
}

#[test]
fn openai_completions_error_translates_to_messages_client() {
	let provider = custom_provider(custom::ProviderFormat::Completions);
	let mut req = llm_request_with_tokens(None);
	req.input_format = InputFormat::Messages;
	req.request_model = "gpt-4o".into();

	let error = Bytes::from_static(
		br#"{"error":{"message":"bad request","type":"invalid_request_error","param":null,"code":400}}"#,
	);
	let translated = provider
		.process_error(&req, ::http::StatusCode::BAD_REQUEST, &error, None)
		.expect("OpenAI error should translate to messages error");
	let body: Value = serde_json::from_slice(&translated).expect("translated error should be JSON");

	assert_eq!(body["type"], json!("error"));
	assert_eq!(body["error"]["type"], json!("invalid_request_error"));
	assert_eq!(body["error"]["message"], json!("bad request"));
}

#[tokio::test]
async fn context_overflow_reaches_messages_client_with_status_and_request_id() {
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;

	for (provider, model, format, error, expected_message) in [
		(
			AIProvider::Copilot(copilot::Provider {
				model_override: None,
			}),
			"gpt-6-astra",
			ChatFormat::OpenAIResponses,
			json!({"message": "Your input exceeds the context window of this model. Please adjust your input and try again."}),
			"capability_rejected: prompt_too_long Your input exceeds the context window of this model. Please adjust your input and try again.",
		),
		(
			custom_provider(custom::ProviderFormat::Completions),
			"gpt-4o",
			ChatFormat::OpenAICompletions,
			json!({"type": "invalid_request_error", "code": "context_length_exceeded", "message": "input rejected"}),
			"capability_rejected: prompt_too_long input rejected",
		),
	] {
		assert_eq!(
			provider
				.chat_translation(InputFormat::Messages, model, false, false, None)
				.unwrap()
				.output,
			format,
		);
		for streaming in [false, true] {
			let mut req = llm_request_with_tokens(None);
			req.input_format = InputFormat::Messages;
			req.request_model = model.into();
			req.streaming = streaming;
			let upstream = ::http::Response::builder()
				.status(::http::StatusCode::BAD_REQUEST)
				.header(::http::header::CONTENT_TYPE, "application/json")
				.header("x-request-id", "overflow-regression")
				.body(Body::from(
					serde_json::to_vec(&json!({"error": error})).unwrap(),
				))
				.unwrap();
			let response = provider
				.process_response(
					PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
					req,
					LLMResponsePolicies::default(),
					None,
					Default::default(),
					None,
					upstream,
				)
				.await
				.unwrap();
			assert_eq!(response.status(), ::http::StatusCode::BAD_REQUEST);
			assert_eq!(response.headers()["x-request-id"], "overflow-regression");
			let body: Value =
				serde_json::from_slice(&response.collect().await.unwrap().to_bytes()).unwrap();
			assert_eq!(
				body,
				json!({
					"type": "error",
					"error": {"type": "invalid_request_error", "message": expected_message}
				})
			);
		}
	}
}

#[test]
fn custom_messages_error_translates_to_completions_client() {
	let provider = custom_provider(custom::ProviderFormat::Messages);
	let mut req = llm_request_with_tokens(None);
	req.input_format = InputFormat::Completions;
	req.request_model = "claude-test".into();

	let error = Bytes::from_static(
		br#"{"type":"error","error":{"type":"invalid_request_error","message":"bad request"}}"#,
	);
	let translated = provider
		.process_error(&req, ::http::StatusCode::BAD_REQUEST, &error, None)
		.expect("Anthropic error should translate to completions error");
	let body: Value = serde_json::from_slice(&translated).expect("translated error should be JSON");

	assert_eq!(body["error"]["type"], json!("invalid_request_error"));
	assert_eq!(body["error"]["message"], json!("bad request"));
}

#[test]
fn foundry_claude_messages_error_uses_anthropic_shape() {
	let provider = AIProvider::azure(azure::Provider {
		model_override: None,
		resource_name: strng::new("example"),
		resource_type: azure::AzureResourceType::Foundry,
		api_version: None,
		project_name: Some(strng::new("project")),
	});
	let mut req = llm_request_with_tokens(None);
	req.input_format = InputFormat::Messages;
	req.request_model = "claude-haiku-4-5".into();

	let error = Bytes::from_static(
		br#"{"type":"error","error":{"type":"invalid_request_error","message":"bad request"}}"#,
	);
	let translated = provider
		.process_error(&req, ::http::StatusCode::BAD_REQUEST, &error, None)
		.expect("Foundry Claude messages error should stay Anthropic-shaped");
	let body: Value = serde_json::from_slice(&translated).expect("translated error should be JSON");

	assert_eq!(body["type"], json!("error"));
	assert_eq!(body["error"]["type"], json!("invalid_request_error"));
	assert_eq!(body["error"]["message"], json!("bad request"));
}

#[tokio::test]
async fn process_streaming_bedrock_completions_normalizes_sse_headers_and_done() {
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;
	let bedrock = AIProvider::bedrock(bedrock::Provider {
		model_override: Some(strng::new("openai.gpt-oss-120b-1:0")),
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});

	let body = Body::from(
		fs::read(fixture_path("response/bedrock/basic.bin"))
			.expect("failed to read Bedrock streaming fixture"),
	);
	let mut resp = Response::new(body);
	resp.headers_mut().insert(
		::http::header::CONTENT_TYPE,
		"application/vnd.amazon.eventstream".parse().unwrap(),
	);
	resp.headers_mut().insert(
		crate::http::x_headers::X_AMZN_REQUESTID,
		"request_id".parse().unwrap(),
	);

	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let translated = bedrock
		.process_streaming(
			client,
			LLMRequest {
				input_format: InputFormat::Completions,
				cache_convention: CacheTokenConvention::pending(),
				request_model: "input-model".into(),
				streaming: true,
				..Default::default()
			},
			LLMResponsePolicies::default(),
			None,
			Default::default(),
			None,
			resp,
		)
		.expect("Bedrock streaming translation should succeed");

	crate::http::tests_common::assert_header(
		&translated,
		::http::header::CONTENT_TYPE,
		"text/event-stream",
	);

	let body = translated.collect().await.unwrap().to_bytes();
	let text = String::from_utf8(body.to_vec()).expect("stream should be valid UTF-8");
	assert!(
		text.ends_with("data: [DONE]\n\n"),
		"translated Bedrock completions stream must end with [DONE], got:\n{text}",
	);
	assert!(
		!text.contains("event: \n"),
		"translated Bedrock completions stream must not emit empty event fields:\n{text}",
	);
}

mod messages_to_completions_stream {
	use std::convert::Infallible;
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};

	use bytes::Bytes;
	use futures_util::StreamExt;

	use super::*;
	use crate::proxy::httpproxy::PolicyClient;
	use crate::telemetry::log::AsyncLog;
	use crate::test_helpers::proxymock::setup_proxy_test;

	const MODEL: &str = "claude-haiku-4-5-20251001";

	#[test]
	fn route_selects_anthropic_messages() {
		let translation = provider()
			.chat_translation(InputFormat::Completions, MODEL, true, false, None)
			.expect("a streaming translation");
		assert_eq!(translation.output, ChatFormat::AnthropicMessages);
	}

	#[tokio::test]
	async fn serves_tool_call_finish_and_usage_and_logs_both_calls() {
		let input = fs::read(fixture_path(
			"response/anthropic/stream_thinking_parallel_tools.json",
		))
		.unwrap();
		let (resp, log) = start(Body::from(input));
		let body = resp.into_body().collect().await.unwrap().to_bytes();
		let text = String::from_utf8(body.to_vec()).unwrap();
		let mut events: Vec<&str> = text
			.split_terminator("\n\n")
			.map(|event| event.strip_prefix("data: ").unwrap())
			.collect();
		assert_eq!(events.pop(), Some("[DONE]"));
		let last: Value = serde_json::from_str(events.last().unwrap()).unwrap();
		assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
		assert_eq!(last["usage"]["total_tokens"], 907);

		let log = log.load_clone().unwrap().response;
		assert_eq!(log.provider_model.as_deref(), Some(MODEL));
		assert_eq!(log.total_tokens, Some(907));
		assert_eq!(
			log.finish_reasons.as_deref(),
			Some(&[strng::literal!("tool_use")][..])
		);
		assert_eq!(log.output_messages.unwrap()[0].tool_calls().len(), 2);
		assert!(log.first_token.is_some());
	}

	#[tokio::test]
	async fn client_disconnect_logs_what_was_read() {
		let input = [
			json!({"type": "message_start", "message": {
				"id": "msg_test", "type": "message", "role": "assistant", "model": MODEL,
				"content": [], "stop_reason": null, "stop_sequence": null,
				"usage": {"input_tokens": 10, "output_tokens": 1}}}),
			json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
			json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hi"}}),
		];
		let (resp, log) = start(Body::from_stream(futures_util::stream::iter(
			input.map(|event| Ok::<_, Infallible>(sse(event))),
		)));
		let mut body = resp.into_body();
		body.frame().await.unwrap().unwrap();
		drop(body);
		let response = log.load_clone().unwrap().response;
		assert_eq!(response.provider_model.as_deref(), Some(MODEL));
		assert_eq!(response.input_tokens, Some(10));
		assert_eq!(response.completion, Some(vec!["Hi".to_string()]));
	}

	#[tokio::test]
	async fn upstream_reads_pause_when_client_stops_polling() {
		const DELTAS: usize = 200;
		let mut input = vec![
			json!({"type": "message_start", "message": {
				"id": "msg_test", "type": "message", "role": "assistant", "model": MODEL,
				"content": [], "stop_reason": null, "stop_sequence": null,
				"usage": {"input_tokens": 10, "output_tokens": 1}}}),
			json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
		];
		for i in 0..DELTAS {
			input.push(json!({"type": "content_block_delta", "index": 0,
				"delta": {"type": "text_delta", "text": format!("{i} ")}}));
		}
		input.push(json!({"type": "content_block_stop", "index": 0}));
		input.push(json!({"type": "message_delta",
			"delta": {"stop_reason": "end_turn", "stop_sequence": null},
			"usage": {"output_tokens": 200}}));
		input.push(json!({"type": "message_stop"}));
		let total = input.len();

		let pulled = Arc::new(AtomicUsize::new(0));
		let counter = pulled.clone();
		let upstream = Body::from_stream(
			futures_util::stream::iter(
				input
					.into_iter()
					.map(|event| Ok::<_, Infallible>(sse(event))),
			)
			.inspect(move |_| {
				counter.fetch_add(1, Ordering::SeqCst);
			}),
		);
		let (resp, _) = start(upstream);
		let mut body = resp.into_body();
		let mut frames = 0;
		while let Some(frame) = body.frame().await {
			frame.unwrap();
			frames += 1;
			let read = pulled.load(Ordering::SeqCst);
			assert!(
				read <= frames + 4,
				"{read} upstream reads for {frames} frames"
			);
			if frames == 5 {
				for _ in 0..10 {
					tokio::task::yield_now().await;
				}
				assert_eq!(pulled.load(Ordering::SeqCst), read, "nothing reads ahead");
			}
		}
		assert_eq!(pulled.load(Ordering::SeqCst), total);
	}

	fn provider() -> AIProvider {
		AIProvider::Anthropic(anthropic::Provider {
			model_override: None,
		})
	}

	fn start(upstream: Body) -> (Response, AsyncLog<LLMInfo>) {
		let log = AsyncLog::default();
		let mut resp = Response::new(upstream);
		resp.headers_mut().insert(
			::http::header::CONTENT_TYPE,
			"text/event-stream".parse().unwrap(),
		);
		let translated = provider()
			.process_streaming(
				PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
				LLMRequest {
					input_format: InputFormat::Completions,
					cache_convention: CacheTokenConvention::pending(),
					request_model: MODEL.into(),
					streaming: true,
					..Default::default()
				},
				LLMResponsePolicies::default(),
				None,
				LLMLogging {
					response: log.clone(),
					content: agent_llm::LogContentFields {
						completion: true,
						tool_calls: true,
					},
					..Default::default()
				},
				None,
				resp,
			)
			.expect("Messages to Completions streams");
		(translated, log)
	}

	fn sse(event: Value) -> Bytes {
		Bytes::from(format!(
			"event: {}\ndata: {event}\n\n",
			event["type"].as_str().unwrap()
		))
	}
}

#[tokio::test]
async fn process_streaming_exposes_request_llm_context_to_response_cel() {
	use crate::cel::{Executor, Expression, LLMContext};
	use crate::proxy::httpproxy::PolicyClient;
	use crate::test_helpers::proxymock::setup_proxy_test;
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});

	let mut resp = Response::new(Body::from("data: [DONE]\n\n"));
	resp.headers_mut().insert(
		::http::header::CONTENT_TYPE,
		"text/event-stream".parse().unwrap(),
	);

	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let translated = provider
		.process_streaming(
			client,
			LLMRequest {
				input_format: InputFormat::Completions,
				cache_convention: CacheTokenConvention::pending(),
				request_model: "input-model".into(),
				provider: "openai".into(),
				streaming: true,
				..Default::default()
			},
			LLMResponsePolicies::default(),
			None,
			Default::default(),
			None,
			resp,
		)
		.expect("streaming translation should succeed");

	let ctx = translated
		.extensions()
		.get::<LLMContext>()
		.expect("streaming responses must carry the request-side LLM context");
	assert_eq!(ctx.provider, "openai");
	assert!(ctx.streaming);
	assert!(ctx.response_model.is_none());

	let executor = Executor::new_response(None, &translated);
	let expr = Expression::new_strict(
		"llm.provider == \"openai\" && llm.requestModel == \"input-model\" && llm.streaming \
		 && !has(llm.responseModel)",
	)
	.unwrap();
	assert!(executor.eval_bool(&expr));
}

#[test]
fn setup_request_openai_applies_prefixed_path_without_host_override() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/messages?trace=repro",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Messages,
			None,
			None,
			Some("/v1/custom"),
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(
		req.uri().authority().map(|a| a.as_str()),
		Some("api.openai.com")
	);
	assert_eq!(req.uri().path(), "/v1/custom/chat/completions");
	assert_eq!(req.uri().query(), Some("trace=repro"));
}

#[rstest::rstest]
#[case::v1("/v1", "/v1/systemone")]
#[case::nested("/openai/v1", "/openai/v1/systemone")]
#[case::root("/", "/v1/systemone")]
fn setup_request_custom_detect_replaces_v1_with_path_prefix(
	#[case] path_prefix: &str,
	#[case] expected_path: &str,
) {
	let mut req =
		crate::http::tests_common::request("https://example.com/v1/systemone", http::Method::POST, &[]);

	AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![],
	})
	.setup_request(
		&mut req,
		RouteType::Detect,
		None,
		None,
		Some(path_prefix),
		true,
		None,
		None,
	)
	.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), expected_path);
}

#[rstest::rstest]
#[case::v1("/v1/audio/speech", "/custom/tts")]
#[case::nested("/tenant/v1/audio/speech", "/custom/tts")]
#[case::unversioned("/audio/speech", "/custom/tts")]
#[case::other_format("/v1/ocr", "/v1/ocr")]
fn setup_request_custom_detect_uses_format_path(
	#[case] request_path: &str,
	#[case] expected_path: &str,
) {
	let mut req = crate::http::tests_common::request(
		&format!("https://example.com{request_path}"),
		http::Method::POST,
		&[],
	);

	AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![custom::ProviderFormatConfig {
			format: custom::ProviderFormat::Speech,
			path: Some(strng::literal!("/custom/tts")),
		}],
	})
	.setup_request(
		&mut req,
		RouteType::Detect,
		None,
		None,
		None,
		true,
		None,
		None,
	)
	.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), expected_path);
}

#[test]
fn setup_request_openai_normalizes_trailing_slash_in_path_prefix() {
	let provider = AIProvider::OpenAI(openai::Provider {
		model_override: None,
		moderation: None,
	});
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/messages?trace=repro",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Messages,
			None,
			None,
			Some("/v1/custom/"),
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/v1/custom/chat/completions");
	assert_eq!(req.uri().query(), Some("trace=repro"));
}

#[test]
fn setup_request_custom_path_override_wins_over_format_path() {
	let provider = AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![custom::ProviderFormatConfig {
			format: custom::ProviderFormat::Messages,
			path: Some(strng::literal!("/api/messages")),
		}],
	});
	let llm_request = LLMRequest {
		input_format: InputFormat::Completions,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "input-model".into(),
		..Default::default()
	};
	let mut req = crate::http::tests_common::request(
		"https://proxy.example.com/v1/chat/completions?trace=repro",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Completions,
			Some(&llm_request),
			Some("/override/messages"),
			None,
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/override/messages");
	assert_eq!(req.uri().query(), None);
}

#[test]
fn setup_request_drops_inbound_query_only_when_translated() {
	let llm_request = LLMRequest {
		input_format: InputFormat::Messages,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "model".into(),
		..Default::default()
	};
	for (provider, route_type, expected_query) in [
		(
			AIProvider::Gemini(gemini::Provider {
				model_override: None,
			}),
			RouteType::Completions,
			None,
		),
		(
			AIProvider::Anthropic(anthropic::Provider {
				model_override: None,
			}),
			RouteType::Messages,
			Some("beta=true"),
		),
		(
			AIProvider::bedrock(bedrock::Provider {
				model_override: None,
				region: strng::new("us-east-1"),
				guardrail_identifier: None,
				guardrail_version: None,
				endpoint_preference: bedrock::BedrockEndpointPreference::MantleOnly,
			}),
			RouteType::Messages,
			Some("beta=true"),
		),
	] {
		let mut req = crate::http::tests_common::request(
			"https://example.com/v1/messages?beta=true",
			http::Method::POST,
			&[],
		);
		provider
			.setup_request(
				&mut req,
				route_type,
				Some(&llm_request),
				None,
				None,
				false,
				None,
				None,
			)
			.expect("setup_request should succeed");
		assert_eq!(req.uri().query(), expected_query, "{route_type:?}");
	}
}

#[test]
fn setup_request_preserves_gemini_query_auth_with_host_override() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let decision_request = serde_json::from_value(json!({
		"model": "gemini-decision-1",
		"input": "test",
		"questions": [{"type": "predicate", "instructions": "test?"}]
	}))
	.expect("decision request should parse");
	let (_, state) = conversion::gemini::from_decisions::translate(&decision_request)
		.expect("decision request should translate");
	let llm_request = LLMRequest {
		input_format: InputFormat::Decisions,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "gemini-decision-1".into(),
		provider_state: Some(ProviderState::GeminiDecisions(state.into())),
		..Default::default()
	};
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/decisions?key=client-key&foo=bar",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Decisions,
			Some(&llm_request),
			None,
			None,
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/v1/decisions");
	assert_eq!(req.uri().query(), Some("key=client-key"));
}

#[test]
fn setup_request_drops_gemini_query_auth_when_api_key_header_is_present() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let decision_request = serde_json::from_value(json!({
		"model": "gemini-decision-1",
		"input": "test",
		"questions": [{"type": "predicate", "instructions": "test?"}]
	}))
	.expect("decision request should parse");
	let (_, state) = conversion::gemini::from_decisions::translate(&decision_request)
		.expect("decision request should translate");
	let llm_request = LLMRequest {
		input_format: InputFormat::Decisions,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "gemini-decision-1".into(),
		provider_state: Some(ProviderState::GeminiDecisions(state.into())),
		..Default::default()
	};
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/decisions?key=client-key&foo=bar",
		http::Method::POST,
		&[("x-goog-api-key", "backend-key")],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Decisions,
			Some(&llm_request),
			None,
			None,
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/v1/decisions");
	assert_eq!(req.uri().query(), None);
	assert_eq!(req.headers()["x-goog-api-key"], "backend-key");
}

#[test]
fn setup_request_drops_translated_query_with_host_override() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let llm_request = LLMRequest {
		input_format: InputFormat::Messages,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "gemini-2.5-flash".into(),
		provider_state: Some(ProviderState::GeminiGenerateContent {
			namespaces: Default::default(),
		}),
		..Default::default()
	};
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/messages?beta=true",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Completions,
			Some(&llm_request),
			None,
			None,
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/v1/messages");
	assert_eq!(req.uri().query(), None);
}

#[test]
fn setup_request_custom_generate_content_defaults_to_the_native_path() {
	// A static configured path cannot carry the model or the streaming method, so the
	// default for the native Gemini chat format is the canonical Gemini API shape.
	let provider = custom_provider(custom::ProviderFormat::GenerateContent);
	for (streaming, expected_path, expected_query) in [
		(
			false,
			"/v1beta/models/gemini-2.5-flash:generateContent",
			None,
		),
		(
			true,
			"/v1beta/models/gemini-2.5-flash:streamGenerateContent",
			Some("alt=sse"),
		),
	] {
		let llm_request = LLMRequest {
			input_format: InputFormat::GenerateContent,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "gemini-2.5-flash".into(),
			streaming,
			provider_state: Some(ProviderState::GeminiGenerateContent {
				namespaces: Default::default(),
			}),
			..Default::default()
		};
		let mut req = crate::http::tests_common::request(
			"https://gemini.example.com/v1beta/models/gemini-2.5-flash:generateContent",
			http::Method::POST,
			&[],
		);

		provider
			.setup_request(
				&mut req,
				RouteType::GenerateContent,
				Some(&llm_request),
				None,
				None,
				false,
				None,
				None,
			)
			.expect("setup_request should succeed");

		assert_eq!(req.uri().path(), expected_path, "streaming={streaming}");
		assert_eq!(req.uri().query(), expected_query, "streaming={streaming}");
	}
}

#[test]
fn setup_request_custom_count_tokens_defaults_to_the_native_path() {
	// Regression: with no configured path, countTokens used to fall through to the
	// OpenAI default and land on /v1/chat/completions.
	let provider = custom_provider(custom::ProviderFormat::GeminiCountTokens);
	let llm_request = LLMRequest {
		input_format: InputFormat::GeminiCountTokens,
		cache_convention: CacheTokenConvention::pending(),
		request_model: "gemini-2.5-flash".into(),
		..Default::default()
	};
	let mut req = crate::http::tests_common::request(
		"https://gemini.example.com/v1beta/models/gemini-2.5-flash:countTokens",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::GeminiCountTokens,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(
		req.uri().path(),
		"/v1beta/models/gemini-2.5-flash:countTokens"
	);
	assert_eq!(req.uri().query(), None);
}

fn llm_request_for_path(request_model: &str) -> LLMRequest {
	LLMRequest {
		input_format: InputFormat::Messages,
		cache_convention: CacheTokenConvention::pending(),
		request_model: request_model.into(),
		..Default::default()
	}
}

fn assert_prefixed_host_override_path(
	provider: AIProvider,
	request_model: &str,
	expected_path: &str,
	expected_query: Option<&str>,
) {
	let llm_request = llm_request_for_path(request_model);
	let mut req = crate::http::tests_common::request(
		"https://proxy.example.com/v1/messages?trace=repro",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Messages,
			Some(&llm_request),
			None,
			Some("/proxy/"),
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), expected_path);
	assert_eq!(req.uri().query(), expected_query);
}

fn native_gemini_llm_request(request_model: &str, streaming: bool) -> LLMRequest {
	LLMRequest {
		input_format: InputFormat::GenerateContent,
		cache_convention: CacheTokenConvention::pending(),
		request_model: request_model.into(),
		streaming,
		provider_state: Some(ProviderState::GeminiGenerateContent {
			namespaces: Default::default(),
		}),
		..Default::default()
	}
}

#[test]
fn setup_request_gemini_native_builds_generate_content_path() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let llm_request = native_gemini_llm_request("gemini-2.5-flash", false);
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Completions,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(
		req.uri().authority().map(|a| a.as_str()),
		Some("generativelanguage.googleapis.com")
	);
	assert_eq!(
		req.uri().path(),
		"/v1beta/models/gemini-2.5-flash:generateContent"
	);
	assert_eq!(req.uri().query(), None);
}

#[test]
fn setup_request_gemini_native_streaming_adds_alt_sse_and_strips_client_api_keys() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	// The client's own alt=sse is dropped in favour of the path-provided one. Credential query
	// parameters are stripped while unrelated parameters survive.
	let llm_request = native_gemini_llm_request("models/gemini-2.5-flash", true);
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse&key=abc&%24key=def&keep=yes",
		http::Method::POST,
		&[("authorization", "Bearer AIzaOperatorKey")],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::GenerateContent,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(
		req.uri().path(),
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent"
	);
	assert_eq!(req.uri().query(), Some("alt=sse&keep=yes"));
}

#[test]
fn setup_request_strips_query_api_keys_only_for_native_gemini() {
	for (provider, expected_query) in [
		(
			AIProvider::Gemini(gemini::Provider {
				model_override: None,
			}),
			"alt=sse&keep=yes",
		),
		(
			AIProvider::Vertex(vertex::Provider {
				model_override: None,
				region: None,
				project_id: strng::new("test-project"),
			}),
			"alt=sse&key=abc&%24key=def&keep=yes",
		),
	] {
		let llm_request = native_gemini_llm_request("gemini-2.5-flash", true);
		let mut req = crate::http::tests_common::request(
			"https://proxy.example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse&key=abc&%24key=def&keep=yes",
			http::Method::POST,
			&[("authorization", "Bearer ya29.operator-token")],
		);

		provider
			.setup_request(
				&mut req,
				RouteType::Completions,
				Some(&llm_request),
				None,
				None,
				true,
				None,
				None,
			)
			.expect("setup_request should succeed");

		assert_eq!(
			req.uri().path(),
			"/v1beta/models/gemini-2.5-flash:streamGenerateContent"
		);
		assert_eq!(req.uri().query(), Some(expected_query));
	}
}

#[test]
fn setup_request_gemini_without_native_state_keeps_compat_path() {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let llm_request = LLMRequest {
		input_format: InputFormat::Completions,
		provider_state: None,
		..native_gemini_llm_request("gemini-2.5-flash", false)
	};
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/chat/completions?key=abc&%24key=def",
		http::Method::POST,
		&[("authorization", "Bearer AIzaOperatorKey")],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Completions,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(req.uri().path(), "/v1beta/openai/chat/completions");
	assert_eq!(req.uri().query(), Some("key=abc&%24key=def"));
}

#[test]
fn setup_request_gemini_applies_path_prefix_with_host_override() {
	assert_prefixed_host_override_path(
		AIProvider::Gemini(gemini::Provider {
			model_override: None,
		}),
		"gemini-2.5-pro",
		"/proxy/v1beta/openai/chat/completions",
		Some("trace=repro"),
	);
}

#[test]
fn setup_request_vertex_applies_path_prefix_with_host_override() {
	assert_prefixed_host_override_path(
		AIProvider::Vertex(vertex::Provider {
			model_override: None,
			region: Some(strng::new("us-central1")),
			project_id: strng::new("example-project"),
		}),
		"gemini-2.5-pro",
		"/proxy/v1/projects/example-project/locations/us-central1/endpoints/openapi/chat/completions",
		Some("trace=repro"),
	);
}

#[test]
fn setup_request_bedrock_applies_path_prefix_with_host_override() {
	assert_prefixed_host_override_path(
		AIProvider::bedrock(bedrock::Provider {
			model_override: None,
			region: strng::new("us-east-1"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		}),
		"anthropic.claude-3-5-sonnet-20241022-v2:0",
		"/proxy/anthropic/v1/messages",
		Some("trace=repro"),
	);
}

#[test]
fn setup_request_bedrock_sets_signing_region_with_host_override() {
	let provider = AIProvider::bedrock(bedrock::Provider {
		model_override: None,
		region: strng::new("ca-central-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	});
	let mut req = crate::http::tests_common::request(
		"https://bedrock-vpce.example.com/model/example/converse",
		http::Method::POST,
		&[],
	);

	provider
		.setup_request(
			&mut req,
			RouteType::Messages,
			None,
			None,
			None,
			true,
			None,
			None,
		)
		.expect("setup_request should succeed");

	assert_eq!(
		req.uri().authority().map(|authority| authority.as_str()),
		Some("bedrock-vpce.example.com")
	);
	assert_eq!(
		req
			.extensions()
			.get::<bedrock::AwsRegion>()
			.map(|region| region.region.as_str()),
		Some("ca-central-1")
	);
}

#[rstest::rstest]
#[case::foundry(
	azure::AzureResourceType::Foundry,
	Some(custom::ProviderFormat::SystemOne)
)]
#[case::openai(
	azure::AzureResourceType::OpenAI,
	Some(custom::ProviderFormat::Decisions)
)]
fn azure_decisions_capability(
	#[case] resource_type: azure::AzureResourceType,
	#[case] expected: Option<custom::ProviderFormat>,
) {
	let provider = AIProvider::azure(azure::Provider {
		api_version: None,
		model_override: None,
		project_name: None,
		resource_name: strng::new("example"),
		resource_type,
	});
	assert_eq!(
		provider.non_chat_provider_format_for(InputFormat::Decisions, "deployment-alias"),
		expected
	);
}

#[tokio::test]
async fn azure_foundry_uses_systemone_with_deployment_alias() {
	let provider = AIProvider::azure(azure::Provider {
		api_version: None,
		model_override: Some(strng::new("deployment-alias")),
		project_name: Some(strng::new("test-project")),
		resource_name: strng::new("example"),
		resource_type: azure::AzureResourceType::Foundry,
	});

	// Decisions translates the body to SystemOne and applies the deployment alias.
	let req = ::http::Request::builder()
		.uri("/v1/decisions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			serde_json::to_vec(&json!({
				"input": "I was charged twice for my subscription.",
				"model": "foundry-decision",
				"questions": [{"instructions": "Is this a billing issue?", "name": "billing", "type": "predicate"}]
			}))
			.unwrap(),
		))
		.unwrap();
	let RequestResult::Success {
		llm_request,
		request,
		upstream_route_type,
	} = provider
		.process_decisions_request(&openai_test_backend_info(), None, req, false, &mut None)
		.await
		.expect("Foundry Decisions should convert")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(upstream_route_type, RouteType::SystemOne);
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::SystemOneDecisions(_))
	));
	let body: Value = serde_json::from_slice(&request.collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(body["model"], "deployment-alias");

	// Native SystemOne preserves the body while applying the same deployment alias.
	let mut native_body = body.clone();
	native_body["model"] = json!("foundry-decision");
	let req = ::http::Request::builder()
		.uri("/v1/systemone")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(serde_json::to_vec(&native_body).unwrap()))
		.unwrap();
	let RequestResult::Success {
		llm_request,
		request,
		upstream_route_type,
	} = provider
		.process_systemone_request(&openai_test_backend_info(), None, req, false, &mut None)
		.await
		.expect("Foundry SystemOne should forward natively")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(upstream_route_type, RouteType::SystemOne);
	assert!(llm_request.provider_state.is_none());
	let native_body: Value =
		serde_json::from_slice(&request.collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(native_body, body);
}

#[test]
fn setup_request_azure_applies_path_prefix_with_host_override() {
	assert_prefixed_host_override_path(
		AIProvider::azure(azure::Provider {
			model_override: None,
			resource_name: strng::new("example"),
			resource_type: azure::AzureResourceType::OpenAI,
			api_version: Some(strng::new("2024-02-15-preview")),
			project_name: None,
		}),
		"gpt-4.1",
		"/proxy/openai/deployments/gpt-4.1/chat/completions",
		Some("api-version=2024-02-15-preview&trace=repro"),
	);
}

#[rstest::rstest]
#[case::default(
	None,
	None,
	false,
	"https://example.cognitiveservices.azure.com/providers/microsoft/v1/systemone?trace=repro"
)]
#[case::host_only(None, None, true, "https://proxy.example.com/v1/decisions?trace=repro")]
#[case::path_override(
	Some("/custom/systemone?version=42"),
	Some("/proxy/"),
	true,
	"https://proxy.example.com/custom/systemone?version=42"
)]
#[case::prefixed_base_url(
	None,
	Some("/proxy/"),
	true,
	"https://proxy.example.com/proxy/providers/microsoft/v1/systemone?trace=repro"
)]
#[case::root_base_url(
	None,
	Some("/"),
	true,
	"https://proxy.example.com/providers/microsoft/v1/systemone?trace=repro"
)]
fn setup_request_azure_foundry_systemone(
	#[case] path_override: Option<&str>,
	#[case] path_prefix: Option<&str>,
	#[case] has_host_override: bool,
	#[case] expected_uri: &str,
) {
	let provider = AIProvider::azure(azure::Provider {
		api_version: Some(strng::new("2024-02-15-preview")),
		model_override: None,
		project_name: Some(strng::new("test-project")),
		resource_name: strng::new("example"),
		resource_type: azure::AzureResourceType::Foundry,
	});
	for route in [RouteType::Decisions, RouteType::SystemOne] {
		assert_eq!(
			provider.default_connector_target(route),
			Some(Target::Hostname(
				strng::new("example.cognitiveservices.azure.com"),
				443
			))
		);
	}
	let mut llm_request = llm_request_for_path("deployment-alias");
	llm_request.input_format = InputFormat::Decisions;
	let mut req = crate::http::tests_common::request(
		"https://proxy.example.com/v1/decisions?trace=repro",
		http::Method::POST,
		&[],
	);
	provider
		.setup_request(
			&mut req,
			RouteType::SystemOne,
			Some(&llm_request),
			path_override,
			path_prefix,
			has_host_override,
			None,
			None,
		)
		.unwrap();
	assert_eq!(req.uri().to_string(), expected_uri);
}

#[rstest::rstest]
#[case::anthropic("claude-sonnet-4", None)]
#[case::decision("microsoft-decision-1", Some(custom::ProviderFormat::SystemOne))]
fn copilot_decisions_capability(
	#[case] model: &str,
	#[case] expected: Option<custom::ProviderFormat>,
) {
	let provider = AIProvider::Copilot(copilot::Provider {
		model_override: None,
	});
	assert_eq!(
		provider.non_chat_provider_format_for(InputFormat::Decisions, model),
		expected
	);
	assert!(
		provider
			.chat_translation(
				InputFormat::Completions,
				"microsoft-decision-1",
				false,
				false,
				None
			)
			.is_err()
	);
}

#[tokio::test]
async fn copilot_uses_systemone_with_model_override() {
	let provider = AIProvider::Copilot(copilot::Provider {
		model_override: Some(strng::new("microsoft-decision-1")),
	});

	let req = ::http::Request::builder()
		.uri("/v1/decisions")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			serde_json::to_vec(&json!({
				"input": "I was charged twice for my subscription.",
				"model": "decision-alias",
				"questions": [{"instructions": "Is this a billing issue?", "name": "billing", "type": "predicate"}]
			}))
			.unwrap(),
		))
		.unwrap();
	let RequestResult::Success {
		llm_request,
		request,
		upstream_route_type,
	} = provider
		.process_decisions_request(&openai_test_backend_info(), None, req, false, &mut None)
		.await
		.expect("Copilot Decisions should convert")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(upstream_route_type, RouteType::SystemOne);
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::SystemOneDecisions(_))
	));
	let body: Value = serde_json::from_slice(&request.collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(body["model"], "microsoft-decision-1");

	let mut native_body = body.clone();
	native_body["model"] = json!("decision-alias");
	let req = ::http::Request::builder()
		.uri("/v1/systemone")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(serde_json::to_vec(&native_body).unwrap()))
		.unwrap();
	let RequestResult::Success {
		llm_request,
		request,
		upstream_route_type,
	} = provider
		.process_systemone_request(&openai_test_backend_info(), None, req, false, &mut None)
		.await
		.expect("Copilot SystemOne should forward natively")
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(upstream_route_type, RouteType::SystemOne);
	assert!(llm_request.provider_state.is_none());
	let native_body: Value =
		serde_json::from_slice(&request.collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(native_body, body);
}

#[rstest::rstest]
#[case::default(
	None,
	None,
	false,
	"https://api.githubcopilot.com/v1/systemone?trace=repro"
)]
#[case::host_only(None, None, true, "https://proxy.example.com/v1/decisions?trace=repro")]
#[case::path_override(
	Some("/custom/systemone?version=42"),
	Some("/proxy/"),
	true,
	"https://proxy.example.com/custom/systemone?version=42"
)]
#[case::prefixed_base_url(
	None,
	Some("/proxy/"),
	true,
	"https://proxy.example.com/proxy/v1/systemone?trace=repro"
)]
#[case::root_base_url(
	None,
	Some("/"),
	true,
	"https://proxy.example.com/v1/systemone?trace=repro"
)]
fn setup_request_copilot_systemone(
	#[case] path_override: Option<&str>,
	#[case] path_prefix: Option<&str>,
	#[case] has_host_override: bool,
	#[case] expected_uri: &str,
) {
	let provider = AIProvider::Copilot(copilot::Provider {
		model_override: None,
	});
	for route in [RouteType::Decisions, RouteType::SystemOne] {
		assert_eq!(
			provider.default_connector_target(route),
			Some(Target::Hostname(copilot::DEFAULT_HOST, 443))
		);
	}
	let mut llm_request = llm_request_for_path("microsoft-decision-1");
	llm_request.input_format = InputFormat::Decisions;
	let mut req = crate::http::tests_common::request(
		"https://proxy.example.com/v1/decisions?trace=repro",
		http::Method::POST,
		&[],
	);
	provider
		.setup_request(
			&mut req,
			RouteType::SystemOne,
			Some(&llm_request),
			path_override,
			path_prefix,
			has_host_override,
			None,
			None,
		)
		.unwrap();
	assert_eq!(req.uri().to_string(), expected_uri);
}

#[test]
fn completions_response_missing_message_and_usage_fields() {
	// Gemini's OpenAI-compat endpoint can omit `message` from choices and
	// `completion_tokens` from usage. Verify deserialization succeeds with defaults.
	let json = r#"{
		"id": "1",
		"object": "chat.completion",
		"created": 0,
		"model": "google/gemini-2.5-flash",
		"choices": [{"index": 0, "finish_reason": "length"}],
		"usage": {"prompt_tokens": 5, "total_tokens": 12}
	}"#;
	let resp: types::completions::Response = serde_json::from_str(json).unwrap();
	assert_eq!(resp.choices.len(), 1);
	assert_eq!(resp.choices[0].message.content, None);
	assert_eq!(resp.choices[0].message.role, None);
	let usage = resp.usage.unwrap();
	assert_eq!(usage.prompt_tokens, 5);
	assert_eq!(usage.completion_tokens, 0);
	assert_eq!(usage.total_tokens, 12);
}

#[test]
fn completions_to_messages_response_allows_missing_openai_metadata() {
	let body = Bytes::from_static(
		br#"{
			"id": "chatcmpl-1",
			"model": "gpt-5-mini",
			"choices": [{
				"message": {"role": "assistant", "content": "hi"},
				"finish_reason": "stop"
			}],
			"usage": {
				"completion_tokens": 16,
				"prompt_tokens": 9,
				"prompt_tokens_details": {"cached_tokens": 0},
				"total_tokens": 25
			},
			"copilot_usage": {
				"token_details": []
			}
		}"#,
	);

	conversion::completions::from_messages::translate_response(&body, "")
		.expect("messages response translation should not require OpenAI metadata");
}

#[tokio::test]
async fn bedrock_from_messages_stream_captures_completion() {
	let input_bytes =
		fs::read(fixture_path("response/bedrock/basic.bin")).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
			provider: "bedrock".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::bedrock::from_messages::translate_stream(
		body,
		buffer_limit,
		logger,
		"us.anthropic.claude-haiku-4-5-20251001-v1:0",
		llm::LogContentFields {
			completion: true,
			tool_calls: true,
		},
		None,
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	let completion = info
		.response
		.completion
		.expect("completion should be set for bedrock streaming");
	assert!(
		!completion.join("").is_empty(),
		"completion should contain response text"
	);
}

#[tokio::test]
async fn bedrock_from_messages_stream_skips_completion_when_disabled() {
	let input_bytes =
		fs::read(fixture_path("response/bedrock/basic.bin")).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
			provider: "bedrock".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::bedrock::from_messages::translate_stream(
		body,
		buffer_limit,
		logger,
		"us.anthropic.claude-haiku-4-5-20251001-v1:0",
		llm::LogContentFields::default(),
		None,
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	assert!(
		info.response.completion.is_none(),
		"completion should not be set when log_content.completion is false"
	);
	assert!(
		info.response.output_messages.is_none(),
		"output messages should not be set when log_content.tool_calls is false"
	);
}

#[tokio::test]
async fn bedrock_from_messages_stream_captures_tool_calls() {
	let input_bytes =
		fs::read(fixture_path("response/bedrock/tool.bin")).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
			provider: "bedrock".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let body = conversion::bedrock::from_messages::translate_stream(
		body,
		1024 * 1024,
		logger,
		"us.anthropic.claude-haiku-4-5-20251001-v1:0",
		llm::LogContentFields {
			completion: false,
			tool_calls: true,
		},
		None,
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	assert!(info.response.completion.is_none());
	let output_messages = info
		.response
		.output_messages
		.expect("output messages should be set for Bedrock tool calls");
	assert_eq!(
		output_messages[0].finish_reason.as_deref(),
		Some("tool_use")
	);
	let tool_calls = output_messages[0].tool_calls();
	assert_eq!(tool_calls.len(), 2);
	assert_eq!(tool_calls[0].name.as_str(), "top_song");
	assert_eq!(tool_calls[0].arguments, serde_json::json!({"sign": "WZPZ"}));
	assert_eq!(tool_calls[1].name.as_str(), "hello");
	assert_eq!(
		tool_calls[1].arguments,
		serde_json::json!({"sign": "world"})
	);
}

#[tokio::test]
async fn messages_passthrough_stream_captures_completion() {
	let input_path = fixture_path("response/anthropic/stream_basic.json");
	let input_bytes = fs::read(&input_path).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "claude-haiku-4-5-20251001".into(),
			provider: "anthropic".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::messages::passthrough_stream(
		body,
		buffer_limit,
		logger,
		llm::LogContentFields {
			completion: true,
			tool_calls: true,
		},
	);
	// Consume the body to drive the stream to completion
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	let completion = info
		.response
		.completion
		.expect("completion should be set for messages streaming");
	assert_eq!(
		completion.join(""),
		"Hi there! How are you doing today? Is there anything I can help you with?"
	);
}

#[tokio::test]
async fn messages_passthrough_stream_skips_completion_when_disabled() {
	let input_path = fixture_path("response/anthropic/stream_basic.json");
	let input_bytes = fs::read(&input_path).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "claude-haiku-4-5-20251001".into(),
			provider: "anthropic".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::messages::passthrough_stream(
		body,
		buffer_limit,
		logger,
		llm::LogContentFields::default(),
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	assert!(
		info.response.completion.is_none(),
		"completion should not be set when log_content.completion is false"
	);
	assert!(
		info.response.output_messages.is_none(),
		"output messages should not be set when log_content.tool_calls is false"
	);
}

#[tokio::test]
async fn messages_passthrough_stream_captures_tool_calls() {
	let input_bytes =
		fs::read(fixture_path("response/anthropic/stream_tool.json")).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "claude-haiku-4-5-20251001".into(),
			provider: "anthropic".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let body = conversion::messages::passthrough_stream(
		body,
		1024 * 1024,
		logger,
		llm::LogContentFields {
			completion: false,
			tool_calls: true,
		},
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	assert!(info.response.completion.is_none());
	let output_messages = info
		.response
		.output_messages
		.expect("output messages should be set for Anthropic tool calls");
	assert_eq!(
		output_messages[0].finish_reason.as_deref(),
		Some("tool_use")
	);
	let tool_calls = output_messages[0].tool_calls();
	assert_eq!(tool_calls.len(), 1);
	assert_eq!(tool_calls[0].id.as_str(), "toolu_01A");
	assert_eq!(tool_calls[0].name.as_str(), "get_weather");
	assert_eq!(
		tool_calls[0].arguments,
		serde_json::json!({"location": "San Francisco"})
	);
}

#[tokio::test]
async fn responses_passthrough_stream_captures_completion_and_tool_calls() {
	let input_path = fixture_path("response/responses/stream.json");
	let input_bytes = fs::read(&input_path).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Responses,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "gpt-4.1-mini".into(),
			provider: "openai".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::responses::passthrough_stream(
		body,
		buffer_limit,
		logger,
		llm::LogContentFields {
			completion: true,
			tool_calls: true,
		},
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	let completion = info
		.response
		.completion
		.expect("completion should be set for responses streaming");
	assert_eq!(completion.join(""), "Hello");
	let output_messages = info
		.response
		.output_messages
		.expect("output messages should be set for responses streaming");
	assert_eq!(
		output_messages[0].finish_reason.as_deref(),
		Some("completed")
	);
	let tool_calls = output_messages[0].tool_calls();
	assert_eq!(tool_calls.len(), 1);
	assert_eq!(tool_calls[0].id.as_str(), "call_xxx");
	assert_eq!(tool_calls[0].name.as_str(), "get_weather");
	assert_eq!(
		tool_calls[0].arguments,
		serde_json::json!({"location": "San Francisco"})
	);
}

#[tokio::test]
async fn responses_passthrough_stream_preserves_moderation_chunks() {
	let input_bytes = br#"event: response.completed
data: {"type":"response.completed","sequence_number":1,"response":{"created_at":123,"id":"resp_123","model":"gpt-5","object":"response","output":[],"status":"completed","moderation":{"input":{"flagged":false},"output":{"flagged":true}}}}

data: [DONE]

"#;
	let body = Body::from(input_bytes.to_vec());
	let log = AsyncLog::default();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Responses,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "gpt-5".into(),
			provider: "openai".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::responses::passthrough_stream(
		body,
		buffer_limit,
		logger,
		llm::LogContentFields::default(),
	);
	let output = body.collect().await.unwrap().to_bytes();
	let text = String::from_utf8(output.to_vec()).expect("stream should be valid UTF-8");

	assert!(text.contains(r#""moderation":{"input":{"flagged":false},"output":{"flagged":true}}"#));
	assert!(text.contains("data: [DONE]"));
}

#[tokio::test]
async fn responses_passthrough_stream_skips_completion_when_disabled() {
	let input_path = fixture_path("response/responses/stream.json");
	let input_bytes = fs::read(&input_path).expect("Failed to read fixture");
	let body = Body::from(input_bytes);
	let log = AsyncLog::default();
	let log2 = log.clone();
	let llmresp = LLMInfo {
		request: LLMRequest {
			input_format: InputFormat::Responses,
			cache_convention: CacheTokenConvention::pending(),
			request_model: "gpt-4.1-mini".into(),
			provider: "openai".into(),
			streaming: true,
			..Default::default()
		},
		response: LLMResponse::default(),
	};
	log.store(Some(llmresp));
	let logger = AmendOnDrop::new(log, LLMResponsePolicies::default(), None, None).into_llm();
	let buffer_limit = 1024 * 1024;
	let body = conversion::responses::passthrough_stream(
		body,
		buffer_limit,
		logger,
		llm::LogContentFields::default(),
	);
	let _ = body.collect().await.unwrap();
	let info = log2
		.take()
		.expect("log should have LLMInfo after stream completes");
	assert!(
		info.response.completion.is_none(),
		"completion should not be set when log_content.completion is false"
	);
	assert!(
		info.response.output_messages.is_none(),
		"output messages should not be set when log_content.tool_calls is false"
	);
}

#[test]
fn responses_to_completions_media_parts_per_provider() {
	let image = json!({
		"type": "input_image",
		"image_url": "data:image/png;base64,AAAA",
		"detail": "original"
	});
	let file = json!({
		"type": "input_file",
		"file_data": "data:application/pdf;base64,JVBERi0=",
		"filename": "report.pdf",
		"prompt_cache_breakpoint": {"mode": "explicit"}
	});
	let rendered: serde_json::Map<String, Value> = [
		(
			"gemini",
			AIProvider::Gemini(gemini::Provider {
				model_override: None,
			}),
		),
		("vertex", vertex_provider("google/gemini-2.5-flash")),
		(
			"custom",
			custom_provider(custom::ProviderFormat::Completions),
		),
	]
	.into_iter()
	.map(|(name, provider)| {
		let parts = json!({
			"image": render_as_completions_part(&provider, image.clone()).unwrap(),
			"file": render_as_completions_part(&provider, file.clone()).unwrap(),
		});
		(name.to_string(), parts)
	})
	.collect();
	insta::assert_json_snapshot!(rendered, @r#"
	{
	  "gemini": {
	    "image": {
	      "type": "image_url",
	      "image_url": {
	        "url": "data:image/png;base64,AAAA",
	        "detail": "original"
	      }
	    },
	    "file": {
	      "type": "image_url",
	      "image_url": {
	        "url": "data:application/pdf;base64,JVBERi0="
	      },
	      "prompt_cache_breakpoint": {
	        "mode": "explicit"
	      }
	    }
	  },
	  "vertex": {
	    "image": {
	      "type": "image_url",
	      "image_url": {
	        "url": "data:image/png;base64,AAAA",
	        "detail": "high"
	      }
	    },
	    "file": {
	      "type": "image_url",
	      "image_url": {
	        "url": "data:application/pdf;base64,JVBERi0="
	      },
	      "prompt_cache_breakpoint": {
	        "mode": "explicit"
	      }
	    }
	  },
	  "custom": {
	    "image": {
	      "type": "image_url",
	      "image_url": {
	        "url": "data:image/png;base64,AAAA",
	        "detail": "original"
	      }
	    },
	    "file": {
	      "type": "file",
	      "file": {
	        "file_data": "data:application/pdf;base64,JVBERi0=",
	        "filename": "report.pdf"
	      },
	      "prompt_cache_breakpoint": {
	        "mode": "explicit"
	      }
	    }
	  }
	}
	"#);
}

#[rstest::rstest]
#[case::file_id_only(json!({"type": "input_file", "file_id": "file-abc"}))]
#[case::base64_without_data_url(
	json!({"type": "input_file", "file_data": "JVBERi0=", "filename": "report.pdf"})
)]
fn responses_to_completions_rejects_files_google_cannot_read(#[case] file: Value) {
	let gemini = AIProvider::Gemini(gemini::Provider {
		model_override: None,
	});
	let result = render_as_completions_part(&gemini, file);
	assert!(
		matches!(&result, Err(AIError::UnsupportedConversion(reason)) if reason.contains("data URL")),
		"{result:?}"
	);
}

fn render_as_completions_part(provider: &AIProvider, part: Value) -> Result<Value, AIError> {
	let request = serde_json::from_value(json!({
		"model": "m",
		"input": [{"role": "user", "content": [part]}]
	}))
	.unwrap();
	let rendered = ChatTranslation {
		input: InputFormat::Responses,
		output: ChatFormat::OpenAICompletions,
	}
	.render_request(
		types::ChatRequest::Responses(request),
		&ChatRequestContext {
			provider,
			headers: &HeaderMap::new(),
			prompt_caching: None,
			catalog: None,
		},
	)?;
	let body: Value = serde_json::from_slice(&rendered.body).unwrap();
	Ok(body["messages"][0]["content"][0].clone())
}

fn vertex_provider(model: &str) -> AIProvider {
	AIProvider::Vertex(vertex::Provider {
		model_override: Some(strng::new(model)),
		region: None,
		project_id: strng::new("test-project"),
	})
}

fn custom_provider(format: custom::ProviderFormat) -> AIProvider {
	AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: None,
		formats: vec![custom::ProviderFormatConfig { format, path: None }],
	})
}

#[tokio::test]
async fn read_body_decodes_gzip_request_before_json_parse() {
	// Regression: a gzip-compressed request body (Content-Encoding: gzip) must be
	// decompressed before the JSON parse. Clients such as the Claude Code harness
	// gzip request bodies above a size threshold; previously the reader handed the
	// raw compressed bytes to serde_json and failed with a misleading
	// "LLM request body must be valid JSON" 400, even for tiny payloads.
	let provider = custom_provider(custom::ProviderFormat::Messages);

	let plaintext =
		br#"{"model":"claude-sonnet-4-5","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#;
	let gz = crate::http::compression::encode_body(plaintext, "gzip")
		.await
		.expect("gzip encode");
	// The payload is genuinely compressed (gzip magic) and tiny, so this exercises
	// content-encoding decoding rather than the buffer-size path.
	assert_eq!(&gz[..2], &[0x1f, 0x8b]);

	let req = ::http::Request::builder()
		.uri("/v1/messages")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.header(::http::header::CONTENT_ENCODING, "gzip")
		.body(Body::from(gz.to_vec()))
		.unwrap();

	let (parts, _body, parsed) = provider
		.read_body_and_default_model::<types::messages::Request>(None, req, &mut None)
		.await
		.expect("gzip request body should decode and parse as JSON");

	assert_eq!(parsed.model.as_deref(), Some("claude-sonnet-4-5"));
	// The encoding header is stripped now that the body is plaintext.
	assert!(
		parts
			.headers
			.get(::http::header::CONTENT_ENCODING)
			.is_none()
	);
}

#[tokio::test]
async fn read_body_path_model_outranks_body_model() {
	// The model router authorizes the URI model, so that is the one the provider must receive.
	let provider = custom_provider(custom::ProviderFormat::Messages);
	for body in [
		json!({"model": "claude-opus-4-6", "max_tokens": 8, "messages": []}),
		json!({"max_tokens": 8, "messages": []}),
	] {
		let req = ::http::Request::builder()
			.uri(
				"/v1/projects/p/locations/us-east5/publishers/anthropic/models/claude-haiku-4-5:rawPredict",
			)
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(Body::from(serde_json::to_vec(&body).unwrap()))
			.unwrap();
		let (parts, _, parsed) = provider
			.read_body_and_default_model::<types::messages::Request>(None, req, &mut None)
			.await
			.expect("rawPredict request should parse");
		assert_eq!(parsed.model.as_deref(), Some("claude-haiku-4-5"), "{body}");
		assert_eq!(
			parts
				.extensions
				.get::<model_router::OriginalModel>()
				.map(|m| m.0.as_str()),
			Some("claude-haiku-4-5")
		);
	}
}

#[tokio::test]
async fn read_body_cached_json_respects_mutations_and_limits() {
	let provider = custom_provider(custom::ProviderFormat::Messages);
	let original = json!({
		"model": "claude-sonnet-4-5",
		"max_tokens": 8,
		"messages": [{"role": "user", "content": "hi"}],
	});
	for case in [
		"uncached",
		"cached",
		"policy",
		"replacement",
		"limit",
		"encoding",
	] {
		let mut req = ::http::Request::builder()
			.uri("/v1/messages")
			.header(::http::header::CONTENT_TYPE, "application/json")
			.body(Body::from(serde_json::to_vec(&original).unwrap()))
			.unwrap();
		if case != "uncached" {
			req
				.body_mut()
				.insert_extension(json::ParsedJson(original.clone()));
		}
		let mut policy = None;
		match case {
			"policy" => {
				policy = Some(Policy {
					overrides: Some(HashMap::from([("model".to_string(), json!("overridden"))])),
					..Default::default()
				})
			},
			"replacement" => {
				let mut replacement = original.clone();
				replacement["model"] = json!("replaced");
				req.replace_body_bytes(serde_json::to_vec(&replacement).unwrap().into());
			},
			"limit" => {
				req.extensions_mut().insert(http::BufferLimit(1));
			},
			"encoding" => {
				req
					.headers_mut()
					.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
			},
			_ => {},
		}
		let result = provider
			.read_body_and_default_model::<types::messages::Request>(policy.as_ref(), req, &mut None)
			.await;
		if case == "limit" {
			assert!(matches!(result, Err(AIError::RequestTooLarge)));
			continue;
		}
		if case == "encoding" {
			assert!(
				result.is_err(),
				"cached JSON must not bypass decoding errors"
			);
			continue;
		}
		let (_, body, parsed) = result.unwrap();
		assert!(body.extension::<json::ParsedJson>().is_none());
		assert_eq!(
			parsed.model.as_deref(),
			Some(match case {
				"policy" => "overridden",
				"replacement" => "replaced",
				_ => "claude-sonnet-4-5",
			})
		);
	}
}

#[test]
fn custom_provider_name_falls_back_to_custom() {
	let provider = custom_provider(custom::ProviderFormat::Completions);
	assert_eq!(provider.provider(), strng::literal!("custom"));
}

#[test]
fn custom_provider_override_drives_provider_name() {
	let provider = AIProvider::Custom(custom::Provider {
		model_override: None,
		provider_override: Some(strng::literal!("cohere")),
		formats: vec![custom::ProviderFormatConfig {
			format: custom::ProviderFormat::Rerank,
			path: None,
		}],
	});
	assert_eq!(provider.provider(), strng::literal!("cohere"));
}

#[test]
fn vertex_anthropic_model_uses_exclusive_convention() {
	let provider = vertex_provider("anthropic/claude-sonnet-4-5");
	assert_eq!(
		cache_convention_for(&provider, None, None, "anthropic/claude-sonnet-4-5", ""),
		CacheTokenConvention::InputExcludesCache,
	);
}

#[test]
fn vertex_non_anthropic_model_uses_inclusive_convention() {
	let provider = vertex_provider("gemini-2.0-flash");
	assert_eq!(
		cache_convention_for(&provider, None, None, "gemini-2.0-flash", ""),
		CacheTokenConvention::InputIncludesCache,
	);
}

#[test]
fn custom_messages_backend_uses_exclusive_convention() {
	let provider = custom_provider(custom::ProviderFormat::Messages);
	assert_eq!(
		cache_convention_for(
			&provider,
			Some(custom::ProviderFormat::Messages),
			None,
			"some-model",
			""
		),
		CacheTokenConvention::InputExcludesCache,
	);
}

#[test]
fn custom_completions_backend_uses_inclusive_convention() {
	let provider = custom_provider(custom::ProviderFormat::Completions);
	assert_eq!(
		cache_convention_for(
			&provider,
			Some(custom::ProviderFormat::Completions),
			None,
			"some-model",
			""
		),
		CacheTokenConvention::InputIncludesCache,
	);
}

#[test]
fn fixed_providers_classify_by_family() {
	assert_eq!(
		cache_convention_for(
			&AIProvider::Anthropic(anthropic::Provider {
				model_override: None
			}),
			None,
			None,
			"claude-sonnet-4-5",
			""
		),
		CacheTokenConvention::InputExcludesCache,
	);
	assert_eq!(
		cache_convention_for(
			&AIProvider::OpenAI(openai::Provider {
				model_override: None,
				moderation: None,
			}),
			Some(custom::ProviderFormat::Completions),
			None,
			"gpt-4o",
			""
		),
		CacheTokenConvention::InputIncludesCache,
	);
	let foundry = AIProvider::azure(azure::Provider {
		model_override: None,
		resource_name: strng::new("example"),
		resource_type: azure::AzureResourceType::Foundry,
		api_version: None,
		project_name: Some(strng::new("project")),
	});
	assert_eq!(
		cache_convention_for(&foundry, None, None, "claude-haiku-4-5", ""),
		CacheTokenConvention::InputExcludesCache,
	);
	assert_eq!(
		cache_convention_for(&foundry, None, None, "gpt-4o", ""),
		CacheTokenConvention::InputIncludesCache,
	);
	let bedrock = AIProvider::Bedrock(BedrockProvider::new(bedrock::Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: bedrock::BedrockEndpointPreference::MantleOnly,
	}));
	for (path, expected) in [
		(
			"/v1/chat/completions",
			CacheTokenConvention::InputIncludesCache,
		),
		("/v1/responses", CacheTokenConvention::InputIncludesCache),
		(
			"/anthropic/v1/messages",
			CacheTokenConvention::InputExcludesCache,
		),
		(
			"/model/m/converse",
			CacheTokenConvention::InputExcludesCache,
		),
	] {
		assert_eq!(
			cache_convention_for(&bedrock, None, None, "m", path),
			expected,
			"{path}"
		);
	}
}

#[test]
fn query_requests_sse_matches_alt_query_parameter() {
	let uri = |s: &str| s.parse::<::http::Uri>().expect("valid uri");
	assert!(query_requests_sse(&uri(
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
	)));
	assert!(query_requests_sse(&uri(
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent?key=abc&alt=sse"
	)));
	assert!(!query_requests_sse(&uri(
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent"
	)));
	assert!(!query_requests_sse(&uri(
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=json"
	)));
	assert!(!query_requests_sse(&uri(
		"/v1beta/models/gemini-2.5-flash:streamGenerateContent?halt=sse"
	)));
}

#[tokio::test]
async fn provider_with_empty_service_fails_over_to_next_priority() {
	use crate::test_helpers::proxymock::{
		BIND_KEY, basic_named_route, body_mock, send_request_body, setup_proxy_test, simple_bind,
	};
	use crate::types::agent::{Backend, ResourceName};
	use crate::types::discovery::{NamespacedHostname, Service};
	use crate::types::loadbalancer::EndpointSet;

	let upstream = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let provider = |name: &str, provider_backend| NamedAIProvider {
		name: name.into(),
		provider: AIProvider::Custom(custom::Provider {
			model_override: None,
			provider_override: None,
			formats: vec![custom::ProviderFormatConfig {
				format: custom::ProviderFormat::Completions,
				path: None,
			}],
		}),
		provider_backend: Some(provider_backend),
		host_override: None,
		path_override: None,
		path_prefix: None,
		tokenize: false,
		inline_policies: vec![],
	};
	let empty = NamespacedHostname {
		namespace: "default".into(),
		hostname: "empty.default.svc.cluster.local".into(),
	};
	let providers = EndpointSet::new(vec![
		vec![(
			"empty".into(),
			provider(
				"empty",
				SimpleBackendReference::Service {
					name: empty.clone(),
					port: 80,
				},
			),
		)],
		vec![(
			"backup".into(),
			provider(
				"backup",
				SimpleBackendReference::Backend(strng::format!("/{}", upstream.address())),
			),
		)],
	]);
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_backend(*upstream.address())
		.with_bind(simple_bind())
		.with_raw_backend(
			Backend::AI(
				ResourceName::new("llm".into(), "".into()),
				AIBackend::new(providers),
			)
			.into(),
		)
		.with_route(basic_named_route(strng::literal!("/llm")));
	t.pi
		.stores
		.discovery
		.sync_local(
			vec![Service {
				name: "empty".into(),
				namespace: empty.namespace.clone(),
				hostname: empty.hostname.clone(),
				ports: std::collections::HashMap::from([(80, 80)]),
				..Default::default()
			}],
			vec![],
			Default::default(),
		)
		.unwrap();

	let res = send_request_body(
		t.serve_http(BIND_KEY),
		::http::Method::POST,
		"http://lo/v1/chat/completions",
		include_bytes!("../../../llm/src/tests/requests/completions/basic.json"),
	)
	.await;
	assert_eq!(res.status(), 200);
	assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn provider_health_tracks_epp_failure_and_fail_open() {
	use std::collections::HashMap;

	use crate::http::ext_proc::{FailureMode, InferenceRouting, InferenceRoutingDestinationMode};
	use crate::store::LocalWorkload;
	use crate::test_helpers::proxymock::{
		BIND_KEY, basic_named_route, body_mock, send_request_body, setup_proxy_test, simple_bind,
	};
	use crate::types::agent::{Backend, BackendTrafficPolicy, ResourceName};
	use crate::types::discovery::{NamespacedHostname, Service, Workload};
	use crate::types::loadbalancer::EndpointSet;

	for mode in [FailureMode::FailClosed, FailureMode::FailOpen] {
		let primary = body_mock(include_bytes!(
			"../../../llm/src/tests/response/completions/basic.json"
		))
		.await;
		let backup = body_mock(include_bytes!(
			"../../../llm/src/tests/response/completions/basic.json"
		))
		.await;
		let service = NamespacedHostname {
			namespace: "default".into(),
			hostname: "model.default.svc.cluster.local".into(),
		};
		let provider = |name: &str, provider_backend, inline_policies| NamedAIProvider {
			name: name.into(),
			provider: AIProvider::Custom(custom::Provider {
				model_override: None,
				provider_override: None,
				formats: vec![custom::ProviderFormatConfig {
					format: custom::ProviderFormat::Completions,
					path: None,
				}],
			}),
			provider_backend: Some(provider_backend),
			host_override: None,
			path_override: None,
			path_prefix: None,
			tokenize: false,
			inline_policies,
		};
		let providers = EndpointSet::new(vec![
			vec![(
				"primary".into(),
				provider(
					"primary",
					SimpleBackendReference::Service {
						name: service.clone(),
						port: 8000,
					},
					vec![BackendTrafficPolicy::InferenceRouting(InferenceRouting {
						target: Arc::new(SimpleBackendReference::InlineBackend(Target::Address(
							"127.0.0.1:1".parse().unwrap(),
						))),
						destination_mode: InferenceRoutingDestinationMode::Validated,
						failure_mode: mode,
					})],
				),
			)],
			vec![(
				"backup".into(),
				provider(
					"backup",
					SimpleBackendReference::Backend(strng::format!("/{}", backup.address())),
					vec![],
				),
			)],
		]);
		let primary_info = providers
			.find_endpoint(|provider, info| (provider.name.as_str() == "primary").then(|| info.clone()))
			.unwrap();
		let t = setup_proxy_test("{}")
			.unwrap()
			.with_backend(*backup.address())
			.with_bind(simple_bind())
			.with_raw_backend(
				Backend::AI(
					ResourceName::new("llm".into(), "".into()),
					AIBackend::new(providers),
				)
				.into(),
			)
			.with_route(basic_named_route(strng::literal!("/llm")));
		let backend_addr = *primary.address();
		t.pi
			.stores
			.discovery
			.sync_local(
				vec![Service {
					name: "model".into(),
					namespace: service.namespace.clone(),
					hostname: service.hostname.clone(),
					ports: HashMap::from([(8000, backend_addr.port())]),
					..Default::default()
				}],
				vec![LocalWorkload {
					workload: Workload {
						uid: "model-wl".into(),
						workload_ips: vec![backend_addr.ip()],
						..Default::default()
					},
					services: HashMap::from([(
						format!("default/{}", service.hostname),
						HashMap::from([(8000, backend_addr.port())]),
					)]),
				}],
				Default::default(),
			)
			.unwrap();

		let send = || {
			send_request_body(
				t.serve_http(BIND_KEY),
				::http::Method::POST,
				"http://lo/v1/chat/completions",
				include_bytes!("../../../llm/src/tests/requests/completions/basic.json"),
			)
		};
		let first = send().await;
		if mode == FailureMode::FailOpen {
			assert_eq!(first.status(), 200);
			assert_eq!(primary.received_requests().await.unwrap().len(), 1);
			assert_eq!(primary_info.consecutive_failures(), 0);
			assert_eq!(primary_info.times_ejected(), 0);
		} else {
			assert!(first.status().is_server_error());
			assert_eq!(primary_info.consecutive_failures(), 1);
			assert_eq!(primary_info.times_ejected(), 1);
			let second = send().await;
			assert_eq!(second.status(), 200);
			assert_eq!(backup.received_requests().await.unwrap().len(), 1);
		}
	}
}
