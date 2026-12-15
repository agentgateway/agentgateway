use std::io;

use agent_core::strng;
use bytes::Bytes;
use http::HeaderMap;
use http_body_util::BodyExt;
use serde_json::json;

use super::*;
use crate::bedrock::Provider;
use crate::types::{self, messages};

#[tokio::test]
async fn test_append_done_on_success_omits_done_after_error() {
	let mut body = crate::parse::sse::append_done_on_success(agent_http::Body::from_stream(
		futures_util::stream::iter(vec![
			Ok::<_, axum_core::Error>(Bytes::from_static(b"data: chunk\n\n")),
			Err(axum_core::Error::new(io::Error::other("boom"))),
		]),
	));

	let first = body
		.frame()
		.await
		.expect("first frame should be present")
		.expect("first frame should succeed")
		.into_data()
		.expect("first frame should contain data");
	assert_eq!(first, Bytes::from_static(b"data: chunk\n\n"));

	let second = body.frame().await.expect("error frame should be present");
	assert!(second.is_err(), "upstream error should be forwarded");
	assert!(
		body.frame().await.is_none(),
		"stream must terminate after an upstream error without appending [DONE]"
	);
}

#[tokio::test]
async fn test_append_done_on_success_does_not_repoll_after_eof() {
	let mut body = crate::parse::sse::append_done_on_success(agent_http::Body::from_stream(
		futures_util::stream::iter(vec![Ok::<_, axum_core::Error>(Bytes::from_static(
			b"data: chunk\n\n",
		))]),
	));

	assert!(body.frame().await.is_some(), "data frame should be present");
	assert!(
		body.frame().await.is_some(),
		"[DONE] frame should be present"
	);
	assert!(body.frame().await.is_none(), "stream should report EOF");
	assert!(body.frame().await.is_none(), "stream must remain at EOF");
}

#[test]
fn test_converse_betas_variants() {
	let headers = HeaderMap::new();
	assert!(helpers::converse_betas(Some(&headers), None).is_empty());

	let mut headers = HeaderMap::new();
	headers.insert("anthropic-beta", "computer-use-2025-01-24".parse().unwrap());
	assert_eq!(
		helpers::converse_betas(Some(&headers), None),
		vec!["computer-use-2025-01-24"]
	);

	let mut headers = HeaderMap::new();
	headers.insert(
		"anthropic-beta",
		"cache-control-2024-08-15,computer-use-2025-01-24,tool-examples-2025-10-29"
			.parse()
			.unwrap(),
	);
	assert_eq!(
		helpers::converse_betas(Some(&headers), None),
		vec!["computer-use-2025-01-24", "tool-examples-2025-10-29",]
	);

	let mut headers = HeaderMap::new();
	headers.insert(
		"anthropic-beta",
		" cache-control-2024-08-15 , computer-use-2025-01-24 "
			.parse()
			.unwrap(),
	);
	assert_eq!(
		helpers::converse_betas(Some(&headers), None),
		vec!["computer-use-2025-01-24",]
	);

	let mut headers = HeaderMap::new();
	headers.append(
		"anthropic-beta",
		"cache-control-2024-08-15".parse().unwrap(),
	);
	headers.append(
		"anthropic-beta",
		"interleaved-thinking-2025-05-14".parse().unwrap(),
	);
	headers.append(
		"anthropic-beta",
		"tool-search-tool-2025-10-19".parse().unwrap(),
	);
	// Converse rejects tool search, so it is dropped even though Bedrock otherwise accepts it.
	assert_eq!(
		helpers::converse_betas(Some(&headers), None),
		["interleaved-thinking-2025-05-14"]
	);

	let mut headers = HeaderMap::new();
	headers.insert(
		"anthropic-beta",
		"prompt-caching-2024-07-31".parse().unwrap(),
	);
	assert!(helpers::converse_betas(Some(&headers), None).is_empty());
}

// The betas Claude Code sends to a first-party gateway. Bedrock rejects the last three: the gateway
// maps advanced-tool-use to Bedrock's betas and drops the other two.
const CLAUDE_CODE_BETAS: &str = "claude-code-20250219,context-1m-2025-08-07,\
	interleaved-thinking-2025-05-14,advanced-tool-use-2025-11-20,extended-cache-ttl-2025-04-11,\
	prompt-caching-scope-2026-01-05";

fn native_beta_header(value: &str) -> Option<String> {
	let mut headers = HeaderMap::new();
	headers.insert("anthropic-beta", value.parse().unwrap());
	helpers::filter_native_beta_header(&mut headers).unwrap();
	assert!(headers.get_all("anthropic-beta").iter().count() <= 1);
	headers
		.get("anthropic-beta")
		.map(|v| v.to_str().unwrap().to_string())
}

#[test]
fn test_native_beta_header_allowlist() {
	assert_eq!(
		native_beta_header(CLAUDE_CODE_BETAS).as_deref(),
		Some(
			"claude-code-20250219,context-1m-2025-08-07,interleaved-thinking-2025-05-14,\
			 tool-search-tool-2025-10-19,tool-examples-2025-10-29"
		)
	);
	// The mapped betas collapse into the Bedrock ones the client also sent.
	assert_eq!(
		native_beta_header("tool-search-tool-2025-10-19,advanced-tool-use-2025-11-20").as_deref(),
		Some("tool-search-tool-2025-10-19,tool-examples-2025-10-29")
	);
	assert_eq!(
		native_beta_header("oauth-2025-04-20,prompt-caching-scope-2026-01-05"),
		None
	);
}

#[rstest::rstest]
#[case::not_sent(None, &["fast-mode-2026-02-01"])]
#[case::sent(Some("fast-mode-2026-02-01"), &["fast-mode-2026-02-01"])]
fn test_converse_adds_required_beta_once(#[case] sent: Option<&str>, #[case] expected: &[&str]) {
	let mut headers = HeaderMap::new();
	if let Some(sent) = sent {
		headers.insert("anthropic-beta", sent.parse().unwrap());
	}
	assert_eq!(
		helpers::converse_betas(Some(&headers), Some(crate::anthropic::FAST_MODE_BETA)),
		expected
	);
}

#[test]
fn test_converse_drops_betas_it_rejects() {
	let mut headers = HeaderMap::new();
	headers.insert(
		"anthropic-beta",
		format!("{CLAUDE_CODE_BETAS},compact-2026-09-04,thinking-display-updates-2026-08-18")
			.parse()
			.unwrap(),
	);
	assert_eq!(
		helpers::converse_betas(Some(&headers), None),
		vec![
			"claude-code-20250219",
			"context-1m-2025-08-07",
			"interleaved-thinking-2025-05-14",
			"tool-examples-2025-10-29",
			"thinking-display-updates-2026-08-18",
		]
	);
}

#[test]
fn test_metadata_from_header() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	// Simulate transformation CEL setting x-bedrock-metadata header
	let mut headers = HeaderMap::new();
	headers.insert(
		"x-bedrock-metadata",
		r#"{"user_id": "user123", "department": "engineering", "json_user": "{\"device_id\":\"abc\"}", "bad?key": "bad{}"}"#
			.parse()
			.unwrap(),
	);

	let req = messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: None,
		top_k: None,
		top_p: None,
		tools: None,
		tool_choice: None,
		thinking: None,
		output_config: None,
		cache_control: None,
		speed: None,
	};

	let (out, _) =
		super::from_messages::translate_internal(req, &provider, Some(&headers), None).unwrap();
	let metadata = out.request_metadata.unwrap();

	assert_eq!(metadata.get("user_id"), Some(&"user123".to_string()));
	assert_eq!(metadata.get("department"), Some(&"engineering".to_string()));
	assert_eq!(
		metadata.get("json_user"),
		Some(&r#"{"device_id":"abc"}"#.to_string())
	);
	assert_eq!(metadata.get("bad?key"), Some(&"bad{}".to_string()));
}

#[test]
fn test_output_config_effort_without_thinking_is_passed_through() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: Some(0.7),
		top_k: Some(50),
		top_p: Some(0.8),
		tools: None,
		tool_choice: None,
		thinking: None,
		output_config: Some(messages::typed::OutputConfig {
			effort: Some(messages::typed::ThinkingEffort::High),
			format: None,
		}),
		cache_control: None,
		speed: None,
	};

	let (out, _) = super::from_messages::translate_internal(req, &provider, None, None).unwrap();
	assert_eq!(
		out.additional_model_request_fields,
		Some(json!({
			"top_k": 50,
			"output_config": {
				"effort": "high"
			}
		}))
	);
	let inference = out.inference_config.unwrap();
	assert_eq!(inference.temperature, Some(0.7));
	assert_eq!(inference.top_p, Some(0.8));
}

#[test]
fn test_empty_output_config_is_omitted() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: Some(0.7),
		top_k: Some(50),
		top_p: Some(0.8),
		tools: None,
		tool_choice: None,
		thinking: Some(messages::typed::ThinkingInput::Adaptive { display: None }),
		output_config: Some(messages::typed::OutputConfig {
			effort: None,
			format: None,
		}),
		cache_control: None,
		speed: None,
	};

	let (out, _) = super::from_messages::translate_internal(req, &provider, None, None).unwrap();
	assert_eq!(
		out.additional_model_request_fields,
		Some(json!({
			"thinking": {
				"type": "adaptive"
			},
			"top_k": 50
		}))
	);

	let inference = out.inference_config.unwrap();
	assert_eq!(inference.temperature, Some(0.7));
	assert_eq!(inference.top_p, Some(0.8));
}

#[test]
fn test_thinking_and_output_config_are_both_passed_through() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let catalog = crate::model_catalog::TestCatalog::new([(
		"anthropic.claude-3-sonnet",
		&[crate::model_catalog::tags::ADAPTIVE_THINKING][..],
	)]);
	for adaptive in [false, true] {
		let req = messages::typed::Request {
			model: "anthropic.claude-3-sonnet".to_string(),
			messages: vec![messages::typed::Message {
				role: messages::typed::Role::User,
				content: vec![messages::typed::ContentBlock::Text(
					messages::typed::ContentTextBlock {
						text: "Hello".to_string(),
						citations: None,
						cache_control: None,
					},
				)],
			}],
			max_tokens: 100,
			metadata: None,
			system: None,
			stop_sequences: vec![],
			stream: false,
			temperature: None,
			top_k: None,
			top_p: None,
			tools: None,
			tool_choice: None,
			thinking: Some(messages::typed::ThinkingInput::Enabled {
				budget_tokens: 1024,
				display: Some("omitted".into()),
			}),
			output_config: Some(messages::typed::OutputConfig {
				effort: Some(messages::typed::ThinkingEffort::High),
				format: None,
			}),
			cache_control: None,
			speed: None,
		};

		let (out, _) = super::from_messages::translate_internal(
			req,
			&provider,
			None,
			if adaptive { Some(&catalog) } else { None },
		)
		.unwrap();
		let thinking = if adaptive {
			json!({"type": "adaptive", "display": "omitted"})
		} else {
			json!({"type": "enabled", "budget_tokens": 1024, "display": "omitted"})
		};
		assert_eq!(
			out.additional_model_request_fields,
			Some(json!({
				"thinking": thinking,
				"output_config": {
					"effort": "high"
				}
			}))
		);
	}
}

fn thinking_fields(
	model: &str,
	tags: &[(&str, &[&str])],
	thinking: messages::typed::ThinkingInput,
) -> Option<serde_json::Value> {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req = messages::typed::Request {
		model: model.to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 64,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: None,
		top_k: None,
		top_p: None,
		tools: None,
		tool_choice: None,
		thinking: Some(thinking),
		output_config: None,
		cache_control: None,
		speed: None,
	};
	let catalog = crate::model_catalog::TestCatalog::new(tags.iter().copied());
	let (out, _) =
		super::from_messages::translate_internal(req, &provider, None, Some(&catalog)).unwrap();
	out.additional_model_request_fields
}

fn disabled_thinking_fields(model: &str, tags: &[(&str, &[&str])]) -> Option<serde_json::Value> {
	thinking_fields(model, tags, messages::typed::ThinkingInput::Disabled {})
}

#[test]
fn test_disabled_thinking_dropped_for_always_on_model() {
	use crate::model_catalog::tags;
	let model = "global.anthropic.claude-opus-5-5";
	let fields = disabled_thinking_fields(
		model,
		&[(
			model,
			&[tags::ADAPTIVE_THINKING, tags::ALWAYS_ON_THINKING][..],
		)],
	);
	assert_eq!(fields, None);
}

#[test]
fn test_disabled_thinking_becomes_between_tools_for_tagged_model() {
	use crate::model_catalog::tags;
	let model = "global.anthropic.claude-sonnet-5-5";
	let fields = disabled_thinking_fields(
		model,
		&[(
			model,
			&[tags::ADAPTIVE_THINKING, tags::BETWEEN_TOOLS_THINKING][..],
		)],
	);
	assert_eq!(fields, Some(json!({"thinking": {"type": "between_tools"}})));
}

#[test]
fn test_disabled_thinking_kept_for_adaptive_model_without_always_on_tag() {
	use crate::model_catalog::tags;
	let model = "global.anthropic.claude-opus-4-7";
	let fields = disabled_thinking_fields(model, &[(model, &[tags::ADAPTIVE_THINKING][..])]);
	assert_eq!(fields, Some(json!({"thinking": {"type": "disabled"}})));
}

#[test]
fn test_disabled_thinking_kept_for_unknown_model() {
	let fields = disabled_thinking_fields("anthropic.claude-unknown", &[]);
	assert_eq!(fields, Some(json!({"thinking": {"type": "disabled"}})));
}

#[test]
fn test_between_tools_thinking_is_parsed_and_forwarded() {
	let body = json!({
		"model": "anthropic.claude-unknown",
		"max_tokens": 64,
		"messages": [{"role": "user", "content": "hi"}],
		"thinking": {"type": "between_tools"}
	});
	let req: messages::typed::Request = serde_json::from_value(body).unwrap();
	assert_eq!(
		req.thinking,
		Some(messages::typed::ThinkingInput::BetweenTools {})
	);
	let fields = thinking_fields(
		"anthropic.claude-unknown",
		&[],
		messages::typed::ThinkingInput::BetweenTools {},
	);
	assert_eq!(fields, Some(json!({"thinking": {"type": "between_tools"}})));
}

#[test]
fn test_adaptive_thinking_preserves_sampling_and_tool_choice() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: Some(0.7),
		top_k: Some(50),
		top_p: Some(0.8),
		tools: Some(vec![messages::typed::Tool::Custom(
			messages::typed::CustomTool {
				strict: None,
				name: "lookup".to_string(),
				description: Some("Lookup tool".to_string()),
				input_schema: json!({
					"type": "object",
					"properties": {
						"q": { "type": "string" }
					},
					"required": ["q"]
				}),
				cache_control: None,
			},
		)]),
		tool_choice: Some(messages::typed::ToolChoice::Tool {
			name: "lookup".to_string(),
			disable_parallel_tool_use: None,
		}),
		thinking: Some(messages::typed::ThinkingInput::Adaptive { display: None }),
		output_config: None,
		cache_control: None,
		speed: None,
	};

	let (out, _) = super::from_messages::translate_internal(req, &provider, None, None).unwrap();
	let inference = out.inference_config.unwrap();
	assert_eq!(inference.temperature, Some(0.7));
	assert_eq!(inference.top_p, Some(0.8));

	let tool_choice = out
		.tool_config
		.as_ref()
		.and_then(|cfg| cfg.tool_choice.as_ref());
	assert!(matches!(
		tool_choice,
		Some(types::bedrock::ToolChoice::Tool { name }) if name == "lookup"
	));

	assert_eq!(
		out.additional_model_request_fields,
		Some(json!({
			"thinking": {
				"type": "adaptive"
			},
			"top_k": 50
		}))
	);
}

#[test]
fn test_enabled_thinking_applies_sampling_constraints_and_preserves_tool_choice() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	// Manual extended thinking rejects forced tool use, so the client's tool_choice must be
	// forwarded unchanged rather than rewritten to `any`.
	let cases = [
		(
			Some(messages::typed::ToolChoice::Auto {
				disable_parallel_tool_use: None,
			}),
			Some(json!({ "auto": {} })),
		),
		(None, None),
		(Some(messages::typed::ToolChoice::None {}), None),
		(
			Some(messages::typed::ToolChoice::Any {
				disable_parallel_tool_use: None,
			}),
			Some(json!({ "any": {} })),
		),
		(
			Some(messages::typed::ToolChoice::Tool {
				name: "lookup".to_string(),
				disable_parallel_tool_use: None,
			}),
			Some(json!({ "tool": { "name": "lookup" } })),
		),
	];
	for (tool_choice, expected) in cases {
		let req = enabled_thinking_request_with_tool_choice(tool_choice);
		let (out, _) = super::from_messages::translate_internal(req, &provider, None, None).unwrap();
		let inference = out.inference_config.unwrap();
		assert_eq!(inference.temperature, None);
		assert_eq!(inference.top_p, None);

		let tool_choice = out
			.tool_config
			.as_ref()
			.and_then(|cfg| cfg.tool_choice.as_ref())
			.map(|tc| serde_json::to_value(tc).unwrap());
		assert_eq!(tool_choice, expected);
	}
}

fn enabled_thinking_request_with_tool_choice(
	tool_choice: Option<messages::typed::ToolChoice>,
) -> messages::typed::Request {
	messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Text(
				messages::typed::ContentTextBlock {
					text: "Hello".to_string(),
					citations: None,
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: Some(0.7),
		top_k: Some(50),
		top_p: Some(0.8),
		tools: Some(vec![messages::typed::Tool::Custom(
			messages::typed::CustomTool {
				strict: None,
				name: "lookup".to_string(),
				description: Some("Lookup tool".to_string()),
				input_schema: json!({
					"type": "object",
					"properties": {
						"q": { "type": "string" }
					},
					"required": ["q"]
				}),
				cache_control: None,
			},
		)]),
		tool_choice,
		thinking: Some(messages::typed::ThinkingInput::Enabled {
			budget_tokens: 1024,
			display: None,
		}),
		output_config: None,
		cache_control: None,
		speed: None,
	}
}

#[test]
fn test_messages_image_url_to_bedrock_returns_error() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::typed::Request {
		model: "anthropic.claude-3-sonnet".to_string(),
		messages: vec![messages::typed::Message {
			role: messages::typed::Role::User,
			content: vec![messages::typed::ContentBlock::Image(
				messages::typed::ContentImageBlock {
					source: json!({
						"type": "url",
						"url": "https://example.com/sample.jpg"
					}),
					cache_control: None,
				},
			)],
		}],
		max_tokens: 100,
		metadata: None,
		system: None,
		stop_sequences: vec![],
		stream: false,
		temperature: None,
		top_k: None,
		top_p: None,
		tools: None,
		tool_choice: None,
		thinking: None,
		output_config: None,
		cache_control: None,
		speed: None,
	};

	let err = super::from_messages::translate_internal(req, &provider, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("URL image sources are unsupported")
	);
}

#[test]
fn test_completions_image_data_url_maps_to_converse_image_block() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::completions::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_tokens": 64,
		"messages": [{
			"role": "user",
			"content": [
				{ "type": "text", "text": "What is in this image?" },
				{
					"type": "image_url",
					"image_url": {
						"url": "data:image/jpeg;base64,/9j/4AAQSkZJRg=="
					}
				}
			]
		}]
	}))
	.expect("valid completions request");

	let translated = super::from_completions::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	let content = translated["messages"][0]["content"]
		.as_array()
		.expect("user message content");
	assert_eq!(content[0]["text"], json!("What is in this image?"));
	assert_eq!(content[1]["image"]["format"], json!("jpeg"));
	assert_eq!(
		content[1]["image"]["source"]["bytes"],
		json!("/9j/4AAQSkZJRg==")
	);
}

#[test]
fn test_completions_image_url_to_bedrock_returns_error() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::completions::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"messages": [{
			"role": "user",
			"content": [{
				"type": "image_url",
				"image_url": { "url": "https://example.com/sample.jpg" }
			}]
		}]
	}))
	.expect("valid completions request");

	let err = super::from_completions::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
}

#[test]
fn test_completions_request_metadata_only_uses_bedrock_header() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = types::completions::typed::Request {
		model: Some("anthropic.claude-3-sonnet".to_string()),
		moderation: None,
		messages: vec![types::completions::typed::RequestMessage::User(
			types::completions::typed::RequestUserMessage {
				content: types::completions::typed::RequestUserMessageContent::Text("Hello".to_string()),
				name: None,
			},
		)],
		stream: None,
		temperature: None,
		top_p: None,
		max_completion_tokens: Some(16),
		stop: None,
		tools: None,
		tool_choice: None,
		parallel_tool_calls: None,
		user: Some("user456".to_string()),
		vendor_extensions: Default::default(),
		frequency_penalty: None,
		logit_bias: None,
		logprobs: None,
		top_logprobs: None,
		n: None,
		modalities: None,
		prediction: None,
		audio: None,
		presence_penalty: None,
		response_format: None,
		seed: None,
		#[allow(deprecated)]
		function_call: None,
		#[allow(deprecated)]
		functions: None,
		metadata: Some(json!({
			"user_id": "user123",
			"department": "engineering",
			"json_user": r#"{"device_id":"from-body"}"#,
			"nonstr": 123
		})),
		#[allow(deprecated)]
		max_tokens: None,
		service_tier: None,
		web_search_options: None,
		stream_options: None,
		store: None,
		reasoning_effort: None,
	};
	let mut headers = HeaderMap::new();
	headers.insert(
		"x-bedrock-metadata",
		r#"{"json_user": "{\"device_id\":\"from-header\"}", "bad?key": "bad{}"}"#
			.parse()
			.unwrap(),
	);

	let (out, _) = super::from_completions::translate_internal(
		req,
		"anthropic.claude-3-sonnet".to_string(),
		&provider,
		Some(&headers),
		None,
		None,
	)
	.unwrap();
	let md = out.request_metadata.unwrap();

	assert!(!md.contains_key("user_id"));
	assert!(!md.contains_key("department"));
	assert_eq!(
		md.get("json_user"),
		Some(&r#"{"device_id":"from-header"}"#.to_string())
	);
	assert_eq!(md.get("bad?key"), Some(&"bad{}".to_string()));
	assert!(!md.contains_key("nonstr"));
}

#[test]
fn test_completions_json_schema_response_format_maps_to_converse_output_config() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let schema = json!({
		"type": "object",
		"properties": {
			"summary": { "type": "string" }
		},
		"required": ["summary"],
		"additionalProperties": false
	});

	let req = types::completions::typed::Request {
		model: Some("anthropic.claude-3-sonnet".to_string()),
		moderation: None,
		messages: vec![types::completions::typed::RequestMessage::User(
			types::completions::typed::RequestUserMessage {
				content: types::completions::typed::RequestUserMessageContent::Text(
					"Summarize".to_string(),
				),
				name: None,
			},
		)],
		stream: None,
		temperature: None,
		top_p: None,
		max_completion_tokens: Some(16),
		stop: None,
		tools: None,
		tool_choice: None,
		parallel_tool_calls: None,
		user: None,
		vendor_extensions: Default::default(),
		frequency_penalty: None,
		logit_bias: None,
		logprobs: None,
		top_logprobs: None,
		n: None,
		modalities: None,
		prediction: None,
		audio: None,
		presence_penalty: None,
		response_format: Some(types::completions::typed::ResponseFormat::JsonSchema {
			json_schema: types::completions::typed::ResponseFormatJsonSchema {
				description: Some("Structured summary".to_string()),
				name: "summary_schema".to_string(),
				schema: schema.clone(),
				strict: Some(true),
			},
		}),
		seed: None,
		#[allow(deprecated)]
		function_call: None,
		#[allow(deprecated)]
		functions: None,
		metadata: None,
		#[allow(deprecated)]
		max_tokens: None,
		service_tier: None,
		web_search_options: None,
		stream_options: None,
		store: None,
		reasoning_effort: None,
	};

	let (out, _) = super::from_completions::translate_internal(
		req,
		"anthropic.claude-3-sonnet".to_string(),
		&provider,
		None,
		None,
		None,
	)
	.unwrap();
	assert_eq!(
		out.output_config,
		Some(types::bedrock::OutputConfig {
			text_format: Some(types::bedrock::OutputFormat {
				r#type: types::bedrock::OutputFormatType::JsonSchema,
				structure: types::bedrock::OutputFormatStructure {
					json_schema: types::bedrock::JsonSchemaDefinition {
						schema: serde_json::to_string(&schema).unwrap(),
						name: Some("summary_schema".to_string()),
						description: Some("Structured summary".to_string()),
					},
				},
			}),
		})
	);
}

#[test]
fn test_completions_reasoning_effort_maps_to_enabled_thinking_budget() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = types::completions::typed::Request {
		model: Some("anthropic.claude-3-sonnet".to_string()),
		moderation: None,
		messages: vec![types::completions::typed::RequestMessage::User(
			types::completions::typed::RequestUserMessage {
				content: types::completions::typed::RequestUserMessageContent::Text(
					"Deeply analyze this topic".to_string(),
				),
				name: None,
			},
		)],
		stream: None,
		temperature: None,
		top_p: None,
		max_completion_tokens: Some(64),
		stop: None,
		tools: None,
		tool_choice: None,
		parallel_tool_calls: None,
		user: None,
		vendor_extensions: Default::default(),
		frequency_penalty: None,
		logit_bias: None,
		logprobs: None,
		top_logprobs: None,
		n: None,
		modalities: None,
		prediction: None,
		audio: None,
		presence_penalty: None,
		response_format: None,
		seed: None,
		#[allow(deprecated)]
		function_call: None,
		#[allow(deprecated)]
		functions: None,
		metadata: None,
		#[allow(deprecated)]
		max_tokens: None,
		service_tier: None,
		web_search_options: None,
		stream_options: None,
		store: None,
		reasoning_effort: Some(types::completions::typed::ReasoningEffort::Xhigh),
	};

	let (out, _) = super::from_completions::translate_internal(
		req,
		"anthropic.claude-3-sonnet".to_string(),
		&provider,
		None,
		None,
		None,
	)
	.unwrap();

	assert_eq!(
		out.additional_model_request_fields,
		Some(json!({
			"thinking": {
				"type": "enabled",
				"budget_tokens": 8192
			}
		}))
	);
}

#[test]
fn test_completions_explicit_thinking_budget_forces_enabled_thinking() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = types::completions::typed::Request {
		model: Some("anthropic.claude-3-sonnet".to_string()),
		moderation: None,
		messages: vec![types::completions::typed::RequestMessage::User(
			types::completions::typed::RequestUserMessage {
				content: types::completions::typed::RequestUserMessageContent::Text(
					"Deeply analyze this topic".to_string(),
				),
				name: None,
			},
		)],
		stream: None,
		temperature: None,
		top_p: None,
		max_completion_tokens: Some(64),
		stop: None,
		tools: None,
		tool_choice: None,
		parallel_tool_calls: None,
		user: None,
		vendor_extensions: types::completions::typed::RequestVendorExtensions {
			top_k: None,
			thinking_budget_tokens: Some(3072),
		},
		frequency_penalty: None,
		logit_bias: None,
		logprobs: None,
		top_logprobs: None,
		n: None,
		modalities: None,
		prediction: None,
		audio: None,
		presence_penalty: None,
		response_format: None,
		seed: None,
		#[allow(deprecated)]
		function_call: None,
		#[allow(deprecated)]
		functions: None,
		metadata: None,
		#[allow(deprecated)]
		max_tokens: None,
		service_tier: None,
		web_search_options: None,
		stream_options: None,
		store: None,
		reasoning_effort: Some(types::completions::typed::ReasoningEffort::High),
	};

	let (out, _) = super::from_completions::translate_internal(
		req,
		"anthropic.claude-3-sonnet".to_string(),
		&provider,
		None,
		None,
		None,
	)
	.unwrap();

	assert_eq!(
		out.additional_model_request_fields,
		Some(json!({
			"thinking": {
				"type": "enabled",
				"budget_tokens": 3072
			}
		}))
	);
}

#[test]
fn test_responses_request_metadata_only_uses_bedrock_header() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 16,
		"input": "Hello",
		"metadata": {
			"safe": "ok",
			"json_user": "{\"device_id\":\"from-body\"}"
		}
	}))
	.expect("valid responses request");

	let mut headers = HeaderMap::new();
	headers.insert(
		"x-bedrock-metadata",
		r#"{"json_user": "{\"device_id\":\"from-header\"}", "bad?key": "bad{}"}"#
			.parse()
			.unwrap(),
	);

	let translated = super::from_responses::translate(&req, &provider, Some(&headers), None, None)
		.unwrap()
		.body;
	let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();
	let metadata = translated["requestMetadata"]
		.as_object()
		.expect("requestMetadata object");

	assert!(!metadata.contains_key("safe"));
	assert_eq!(
		translated["requestMetadata"]["json_user"],
		r#"{"device_id":"from-header"}"#
	);
	assert_eq!(translated["requestMetadata"]["bad?key"], "bad{}");
}

#[test]
fn test_responses_reasoning_effort_maps_to_enabled_thinking_budget() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-5",
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"reasoning": {
			"effort": "high"
		}
	}))
	.expect("valid responses request");

	let translated = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(
		translated["additionalModelRequestFields"],
		json!({
			"thinking": {
				"type": "enabled",
				"budget_tokens": 4096
			}
		})
	);
}

#[test]
fn test_responses_explicit_thinking_budget_forces_enabled_thinking() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-5",
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"reasoning": {
			"effort": "high"
		},
		"vendor_extensions": {
			"thinking_budget_tokens": 3072
		}
	}))
	.expect("valid responses request");

	let translated = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(
		translated["additionalModelRequestFields"],
		json!({
			"thinking": {
				"type": "enabled",
				"budget_tokens": 3072
			}
		})
	);
}

#[test]
fn test_responses_vendor_extension_thinking_budget_forces_enabled_thinking() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-5",
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"vendor_extensions": {
			"thinking_budget_tokens": 3072
		}
	}))
	.expect("valid responses request");

	let translated = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(
		translated["additionalModelRequestFields"],
		json!({
			"thinking": {
				"type": "enabled",
				"budget_tokens": 3072
			}
		})
	);
}

#[rstest::rstest]
#[case::nova_2(
	"amazon.nova-2-lite-v1:0",
	false,
	json!({"reasoningConfig": {"type": "enabled", "maxReasoningEffort": "low"}})
)]
#[case::gpt_oss("openai.gpt-oss-120b-1:0", false, json!({"reasoning_effort": "low"}))]
#[case::adaptive_claude(
	"anthropic.claude-3-sonnet",
	true,
	json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": "low"}})
)]
#[case::budget_claude(
	"anthropic.claude-3-sonnet",
	false,
	json!({"thinking": {"type": "enabled", "budget_tokens": 3072}})
)]
fn test_explicit_thinking_budget_beside_client_effort(
	#[case] model: &str,
	#[case] adaptive: bool,
	#[case] expected: serde_json::Value,
	#[values("completions", "responses")] route: &str,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let catalog = crate::model_catalog::TestCatalog::new([(
		model,
		&[crate::model_catalog::tags::ADAPTIVE_THINKING][..],
	)]);
	let catalog: crate::model_catalog::Catalog<'_> = if adaptive { Some(&catalog) } else { None };
	let fields = match route {
		"completions" => {
			let mut req: types::completions::typed::Request = serde_json::from_value(json!({
				"model": model,
				"max_completion_tokens": 64,
				"messages": [{"role": "user", "content": "Classify the intent."}],
				"reasoning_effort": "low",
			}))
			.expect("valid completions request");
			req.vendor_extensions.thinking_budget_tokens = Some(3072);
			let (out, _) = super::from_completions::translate_internal(
				req,
				model.to_string(),
				&provider,
				None,
				None,
				catalog,
			)
			.unwrap();
			out.additional_model_request_fields
		},
		_ => {
			let req: types::responses::Request = serde_json::from_value(json!({
				"model": model,
				"max_output_tokens": 64,
				"input": "Classify the intent.",
				"reasoning": {"effort": "low"},
				"vendor_extensions": {"thinking_budget_tokens": 3072},
			}))
			.expect("valid responses request");
			let body = super::from_responses::translate(&req, &provider, None, None, catalog)
				.unwrap()
				.body;
			let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
			Some(body["additionalModelRequestFields"].clone())
		},
	};
	assert_eq!(fields, Some(expected));
}

#[rstest::rstest]
#[case::nova("amazon.nova-2-lite-v1:0", true)]
#[case::claude("anthropic.claude-sonnet-4-5", false)]
fn test_responses_unsigned_reasoning_replay(#[case] model: &str, #[case] replayed: bool) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": model,
		"max_output_tokens": 64,
		"input": [
			{"role": "user", "content": "Hello"},
			{
				"type": "reasoning",
				"id": "rs_unsigned",
				"summary": [],
				"content": [{"type": "reasoning_text", "text": "Let me think."}],
			},
			{"role": "assistant", "content": "Hi!"},
			{"role": "user", "content": "Continue."},
		],
	}))
	.expect("valid responses request");
	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	let reasoning = json!({"reasoningContent": {"reasoningText": {"text": "Let me think."}}});
	let assistant = &body["messages"][1];
	assert_eq!(assistant["role"], json!("assistant"));
	assert_eq!(
		assistant["content"]
			.as_array()
			.unwrap()
			.contains(&reasoning),
		replayed
	);
}

#[rstest::rstest]
#[case::texts(
	json!([{"type": "input_text", "text": "a"}, {"type": "input_text", "text": "b"}]),
	json!([{"text": "a"}, {"text": "b"}])
)]
#[case::inline_image(
	json!([{"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo=", "detail": "auto"}]),
	json!([{"image": {"format": "png", "source": {"bytes": "iVBORw0KGgo="}}}])
)]
#[case::remote_image(
	json!([{"type": "input_image", "image_url": "https://example.com/a.png", "detail": "auto"}]),
	json!([])
)]
fn test_responses_tool_output_parts(
	#[case] output: serde_json::Value,
	#[case] expected: serde_json::Value,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [
			{"role": "user", "content": "Look it up."},
			{"type": "function_call", "call_id": "call_a", "name": "lookup", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_a", "output": output},
		],
	}))
	.expect("valid responses request");
	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(
		body["messages"][2]["content"][0]["toolResult"]["content"],
		expected
	);
}

#[rstest::rstest]
#[case::gpt_oss("openai.gpt-oss-120b-1:0", json!({"reasoning_effort": "none"}))]
#[case::deepseek("deepseek.v3-v1:0", json!({"reasoning_effort": "none"}))]
#[case::openai("openai.gpt-5-mini", json!({"reasoning": {"effort": "none"}}))]
#[case::nova_2("amazon.nova-2-lite-v1:0", serde_json::Value::Null)]
#[case::claude("anthropic.claude-sonnet-4-5", serde_json::Value::Null)]
fn test_responses_reasoning_effort_none(#[case] model: &str, #[case] expected: serde_json::Value) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": model,
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"reasoning": {"effort": "none"},
	}))
	.expect("valid responses request");
	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["additionalModelRequestFields"], expected);
}

#[rstest::rstest]
#[case::claude("anthropic.claude-sonnet-4-5", json!({"metadata": {"user_id": "u1"}}))]
#[case::nova("amazon.nova-pro-v1:0", serde_json::Value::Null)]
fn test_responses_safety_identifier_becomes_anthropic_user_id(
	#[case] model: &str,
	#[case] expected: serde_json::Value,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": model,
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"metadata": {"session": "s1"},
		"safety_identifier": "u1",
	}))
	.expect("valid responses request");
	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["additionalModelRequestFields"], expected);
}

#[test]
fn test_responses_extended_thinking_drops_sampling() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: crate::bedrock::BedrockEndpointPreference::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-sonnet",
		"max_output_tokens": 64,
		"input": "Classify the intent.",
		"temperature": 0.2,
		"top_p": 0.9,
		"vendor_extensions": {"thinking_budget_tokens": 3072},
	}))
	.expect("valid responses request");
	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["inferenceConfig"], json!({"maxTokens": 64}));
	assert_eq!(
		body["additionalModelRequestFields"],
		json!({"thinking": {"type": "enabled", "budget_tokens": 3072}})
	);
}

#[test]
fn test_embeddings_translation_titan() {
	let req = types::embeddings::Request {
		model: Some("amazon.titan-embed-text-v2:0".to_string()),
		input: json!("hello world"),
		user: None,
		encoding_format: None,
		dimensions: Some(1024),
		rest: json!({}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: bedrock::AmazonTitanV2EmbeddingRequest =
		serde_json::from_slice(&translated).unwrap();

	assert_eq!(bedrock_req.input_text, "hello world");
	assert_eq!(bedrock_req.dimensions, Some(1024));
}

#[test]
fn test_embeddings_titan_with_encoding_format() {
	let req = types::embeddings::Request {
		model: Some("amazon.titan-embed-text-v2:0".to_string()),
		input: json!("hello"),
		user: None,
		encoding_format: Some(types::embeddings::typed::EncodingFormat::Float),
		dimensions: None,
		rest: json!({"normalize": true}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: bedrock::AmazonTitanV2EmbeddingRequest =
		serde_json::from_slice(&translated).unwrap();

	assert_eq!(bedrock_req.normalize, Some(true));
	assert!(
		matches!(&bedrock_req.embedding_types, Some(v) if v.len() == 1),
		"expected one embedding type"
	);
}

#[test]
fn test_embeddings_titan_rejects_array_input() {
	let req = types::embeddings::Request {
		model: Some("amazon.titan-embed-text-v2:0".to_string()),
		input: json!(["hello", "world"]),
		user: None,
		encoding_format: None,
		dimensions: None,
		rest: json!({}),
	};

	assert!(
		from_embeddings::translate(&req).is_err(),
		"Titan should reject array input"
	);
}

#[test]
fn test_embeddings_cohere_with_passthrough_fields() {
	let req = types::embeddings::Request {
		model: Some("cohere.embed-english-v3".to_string()),
		input: json!(["hello", "world"]),
		user: None,
		encoding_format: None,
		dimensions: None,
		rest: json!({"input_type": "search_document", "truncate": "END"}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: bedrock::CohereEmbeddingRequest = serde_json::from_slice(&translated).unwrap();

	assert_eq!(bedrock_req.texts, vec!["hello", "world"]);
	assert_eq!(bedrock_req.input_type, "search_document");
	assert_eq!(bedrock_req.truncate, Some("END".to_string()));
	assert_eq!(bedrock_req.output_dimension, None);
}

#[test]
fn test_embeddings_translation_nova() {
	let req = types::embeddings::Request {
		model: Some("amazon.nova-2-multimodal-embeddings-v1:0".to_string()),
		input: json!("hello world"),
		user: None,
		encoding_format: None,
		dimensions: Some(1024),
		rest: json!({}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(bedrock_req["taskType"], "SINGLE_EMBEDDING");
	let params = &bedrock_req["singleEmbeddingParams"];
	assert_eq!(params["embeddingPurpose"], "GENERIC_INDEX");
	assert_eq!(params["embeddingDimension"], 1024);
	assert_eq!(params["text"]["truncationMode"], "END");
	assert_eq!(params["text"]["value"], "hello world");
}

#[test]
fn test_embeddings_nova_omits_dimension_when_unset() {
	let req = types::embeddings::Request {
		model: Some("amazon.nova-2-multimodal-embeddings-v1:0".to_string()),
		input: json!("hello"),
		user: None,
		encoding_format: None,
		dimensions: None,
		rest: json!({}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert!(
		bedrock_req["singleEmbeddingParams"]
			.get("embeddingDimension")
			.is_none(),
		"embeddingDimension should be omitted so the model default applies"
	);
}

#[test]
fn test_embeddings_nova_with_passthrough_fields() {
	let req = types::embeddings::Request {
		model: Some("amazon.nova-2-multimodal-embeddings-v1:0".to_string()),
		input: json!("hello"),
		user: None,
		encoding_format: None,
		dimensions: None,
		rest: json!({"embedding_purpose": "GENERIC_RETRIEVAL", "truncation_mode": "NONE"}),
	};

	let translated = from_embeddings::translate(&req).unwrap();
	let bedrock_req: bedrock::NovaEmbeddingRequest = serde_json::from_slice(&translated).unwrap();

	assert_eq!(
		bedrock_req.single_embedding_params.embedding_purpose,
		"GENERIC_RETRIEVAL"
	);
	assert_eq!(
		bedrock_req.single_embedding_params.text.truncation_mode,
		"NONE"
	);
}

#[test]
fn test_embeddings_nova_rejects_array_input() {
	let req = types::embeddings::Request {
		model: Some("amazon.nova-2-multimodal-embeddings-v1:0".to_string()),
		input: json!(["hello", "world"]),
		user: None,
		encoding_format: None,
		dimensions: None,
		rest: json!({}),
	};

	assert!(
		from_embeddings::translate(&req).is_err(),
		"Nova should reject array input"
	);
}

#[test]
fn test_embeddings_rejects_invalid_input() {
	for input in [json!(["hello", 42]), json!(42)] {
		let req = types::embeddings::Request {
			model: Some("cohere.embed-english-v3".to_string()),
			input,
			user: None,
			encoding_format: None,
			dimensions: None,
			rest: json!({}),
		};
		assert!(from_embeddings::translate(&req).is_err());
	}
}

#[test]
fn test_embeddings_response_translation_titan() {
	let model = "amazon.titan-embed-text-v2:0";
	let bedrock_resp = json!({
		"embedding": [0.1, 0.2, 0.3],
		"inputTextTokenCount": 3
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let headers = HeaderMap::new();

	let translated = from_embeddings::translate_response(&bytes, &headers, model).unwrap();
	let openai_resp = translated
		.serialize()
		.and_then(|b| serde_json::from_slice::<types::embeddings::Response>(&b))
		.unwrap();

	assert_eq!(openai_resp.object, "list");
	assert_eq!(openai_resp.usage.unwrap().prompt_tokens, 3);
}

#[test]
fn test_embeddings_response_titan_embeddings_by_type_fallback() {
	let model = "amazon.titan-embed-text-v2:0";
	let bedrock_resp = json!({
		"embeddingsByType": {
			"float": [0.4, 0.5, 0.6]
		},
		"inputTextTokenCount": 5
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let headers = HeaderMap::new();

	let translated = from_embeddings::translate_response(&bytes, &headers, model).unwrap();
	let openai_resp = translated
		.serialize()
		.and_then(|b| serde_json::from_slice::<types::embeddings::Response>(&b))
		.unwrap();

	assert_eq!(openai_resp.usage.unwrap().prompt_tokens, 5);
}

#[test]
fn test_embeddings_response_translation_cohere() {
	let model = "cohere.embed-english-v3";
	let bedrock_resp = json!({
		"embeddings": [[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]],
		"id": "123",
		"texts": ["hello", "world"]
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let mut headers = HeaderMap::new();
	headers.insert("x-amzn-bedrock-input-token-count", "10".parse().unwrap());

	let translated = from_embeddings::translate_response(&bytes, &headers, model).unwrap();
	let openai_resp = translated
		.serialize()
		.and_then(|b| serde_json::from_slice::<types::embeddings::typed::Response>(&b))
		.unwrap();

	assert_eq!(openai_resp.object, "list");
	assert_eq!(
		openai_resp.data[0].embedding,
		vec![0.1_f32, 0.2_f32, 0.3_f32]
	);
	assert_eq!(
		openai_resp.data[1].embedding,
		vec![0.4_f32, 0.5_f32, 0.6_f32]
	);
	assert_eq!(openai_resp.usage.prompt_tokens, 10);
}

#[test]
fn test_embeddings_response_translation_cohere_v4_uses_float_vectors() {
	let model = "cohere.embed-v4:0";
	let bedrock_resp = json!({
		"embeddings": {
			"float": [[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]],
			"int8": [[1, 2, 3], [4, 5, 6]]
		},
		"id": "123",
		"texts": ["hello", "world"]
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let headers = HeaderMap::new();

	let translated = from_embeddings::translate_response(&bytes, &headers, model).unwrap();
	let openai_resp = translated
		.serialize()
		.and_then(|b| serde_json::from_slice::<types::embeddings::typed::Response>(&b))
		.unwrap();

	assert_eq!(
		openai_resp.data[0].embedding,
		vec![0.1_f32, 0.2_f32, 0.3_f32]
	);
	assert_eq!(
		openai_resp.data[1].embedding,
		vec![0.4_f32, 0.5_f32, 0.6_f32]
	);
}

#[test]
fn test_embeddings_response_translation_cohere_v4_requires_float_vectors() {
	let model = "cohere.embed-v4:0";
	let bedrock_resp = json!({
		"embeddings": {
			"uint8": [[1, 2, 3]],
			"int8": [[-1, 0, 1]]
		},
		"id": "123",
		"texts": ["hello"]
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let headers = HeaderMap::new();

	let err = match from_embeddings::translate_response(&bytes, &headers, model) {
		Ok(_) => panic!("expected a response without float embeddings to fail"),
		Err(err) => err,
	};

	assert!(matches!(err, crate::AIError::ResponseParsing(_)));
	assert!(
		err
			.to_string()
			.contains("Cohere response did not include float embeddings; received types: int8, uint8")
	);
}

#[test]
fn test_embeddings_response_translation_nova() {
	let model = "amazon.nova-2-multimodal-embeddings-v1:0";
	let bedrock_resp = json!({
		"embeddings": [{"embedding": [0.25, 0.5, -0.75], "embeddingType": "TEXT"}]
	});
	let bytes = serde_json::to_vec(&bedrock_resp).unwrap();
	let mut headers = HeaderMap::new();
	headers.insert("x-amzn-bedrock-input-token-count", "7".parse().unwrap());

	let translated = from_embeddings::translate_response(&bytes, &headers, model).unwrap();
	let openai_resp: serde_json::Value = translated
		.serialize()
		.and_then(|b| serde_json::from_slice(&b))
		.unwrap();

	assert_eq!(openai_resp["object"], "list");
	assert_eq!(openai_resp["data"][0]["object"], "embedding");
	assert_eq!(openai_resp["data"][0]["index"], 0);
	assert_eq!(
		openai_resp["data"][0]["embedding"],
		json!([0.25, 0.5, -0.75])
	);
	assert_eq!(openai_resp["usage"]["prompt_tokens"], 7);
	assert_eq!(openai_resp["usage"]["total_tokens"], 7);
}

#[test]
fn test_messages_cache_creation_has_both_ttl_counts() {
	for (details, expected) in [
		(json!([]), serde_json::Value::Null),
		(
			json!([{"ttl": "5m", "inputTokens": 12}]),
			json!({"ephemeral_5m_input_tokens": 12, "ephemeral_1h_input_tokens": 0}),
		),
		(
			json!([{"ttl": "1h", "inputTokens": 7}]),
			json!({"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 7}),
		),
		(
			json!([{"ttl": "5m", "inputTokens": 12}, {"ttl": "1h", "inputTokens": 7}]),
			json!({"ephemeral_5m_input_tokens": 12, "ephemeral_1h_input_tokens": 7}),
		),
		(
			json!([{"ttl": "5m", "inputTokens": 0}]),
			json!({"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}),
		),
	] {
		let usage = serde_json::from_value(json!({
			"inputTokens": 3, "outputTokens": 1, "totalTokens": 4,
			"cacheDetails": details,
		}))
		.unwrap();
		assert_eq!(
			serde_json::to_value(helpers::cache_creation(&usage)).unwrap(),
			expected
		);
	}
}

#[test]
fn test_messages_error_translation_has_error_discriminator() {
	let translated =
		from_messages::translate_error(&Bytes::from_static(br#"{"message":"Model not found"}"#))
			.unwrap();
	assert_eq!(
		serde_json::from_slice::<serde_json::Value>(&translated).unwrap(),
		json!({
			"type": "error",
			"error": {"type": "invalid_request_error", "message": "Model not found"},
		})
	);
}

#[test]
fn test_embeddings_error_translation() {
	let error_body =
		bytes::Bytes::from(serde_json::to_vec(&json!({"message": "Model not found"})).unwrap());

	let translated = from_embeddings::translate_error(&error_body).unwrap();
	let error_resp: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(error_resp["error"]["type"], "invalid_request_error");
	assert_eq!(error_resp["error"]["message"], "Model not found");
}

#[test]
fn test_completions_error_translation_wraps_non_json_body() {
	let error_body = Bytes::from_static(
		b"<html><body><center>The plain HTTP request was sent to HTTPS port</center></body></html>",
	);

	let translated = from_completions::translate_error(&error_body).unwrap();
	let error_resp: serde_json::Value = serde_json::from_slice(&translated).unwrap();

	assert_eq!(error_resp["error"]["type"], "invalid_request_error");
	assert!(
		error_resp["error"]["message"]
			.as_str()
			.unwrap()
			.contains("plain HTTP request")
	);
}

#[test]
fn test_prompt_caching_message_offset() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-west-2"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let roles = ["user", "assistant", "user", "assistant", "user"];
	// (message count, offset, expected cached message index)
	for (count, offset, expected) in [
		(3, 0, Some(1)),
		(5, 2, Some(1)),
		(3, 100, Some(0)),
		(1, 0, None),
	] {
		let messages: Vec<_> = roles[..count]
			.iter()
			.map(|role| json!({"role": role, "content": "hi"}))
			.collect();
		let req: types::messages::Request = serde_json::from_value(json!({
			"model": "anthropic.claude-3-5-sonnet-20241022-v2:0",
			"max_tokens": 100,
			"messages": messages
		}))
		.unwrap();
		let caching = crate::PromptCachingConfig {
			cache_message_offset: offset,
			..Default::default()
		};
		let out = from_messages::translate(&req, &provider, None, Some(&caching), None).unwrap();
		let out: serde_json::Value = serde_json::from_slice(&out.body).unwrap();
		let cached = out["messages"].as_array().unwrap().iter().position(|m| {
			m["content"]
				.as_array()
				.unwrap()
				.iter()
				.any(|b| b.get("cachePoint").is_some())
		});
		assert_eq!(cached, expected, "count={count} offset={offset}");
	}
}

#[test]
fn test_prompt_caching_ttl_enforcement() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-west-2"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let model = "anthropic.claude-opus-4-5-20251101-v1:0";
	let catalog = crate::model_catalog::TestCatalog::new([])
		.with_cache_ttls([(model, &["1h"][..]), ("anthropic.claude-v2", &["1h"][..])]);
	let caching_1h = crate::PromptCachingConfig {
		cache_tools: true,
		min_tokens: None,
		ttl: Some("1h".into()),
		..Default::default()
	};
	let caching_none = crate::PromptCachingConfig {
		cache_tools: true,
		min_tokens: None,
		..Default::default()
	};

	// Client cache points without ttl -> rewritten to 1h; no extra cache points added.
	let req_client_no_ttl: types::messages::Request = serde_json::from_value(json!({
		"model": model,
		"max_tokens": 100,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
		"messages": [
			{"role": "user", "content": [{"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}}]},
			{"role": "assistant", "content": "hello"},
			{"role": "user", "content": "next"}
		],
		"tools": [{"name": "get_weather", "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral"}}]
	}))
	.unwrap();
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_client_no_ttl,
			&provider,
			None,
			Some(&caching_1h),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "1h");
	assert_eq!(out["messages"][0]["content"][1]["cachePoint"]["ttl"], "1h");
	assert!(
		out["messages"][1]["content"]
			.as_array()
			.unwrap()
			.iter()
			.all(|b| b.get("cachePoint").is_none())
	);
	assert_eq!(out["toolConfig"]["tools"][1]["cachePoint"]["ttl"], "1h");

	// Client cache point with 5m -> rewritten to 1h.
	let req_client_5m: types::messages::Request = serde_json::from_value(json!({
		"model": model,
		"max_tokens": 100,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
		"messages": [{"role": "user", "content": "hi"}]
	}))
	.unwrap();
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_client_5m,
			&provider,
			None,
			Some(&caching_1h),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "1h");

	// Policy-added cache points -> carry 1h.
	let req_unmarked: types::messages::Request = serde_json::from_value(json!({
		"model": model,
		"max_tokens": 100,
		"system": "You are helpful.",
		"messages": [
			{"role": "user", "content": "hi"},
			{"role": "assistant", "content": "hello"},
			{"role": "user", "content": "next"}
		],
		"tools": [{"name": "get_weather", "input_schema": {"type": "object"}}]
	}))
	.unwrap();
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_unmarked,
			&provider,
			None,
			Some(&caching_1h),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "1h");
	assert_eq!(out["messages"][1]["content"][1]["cachePoint"]["ttl"], "1h");
	assert_eq!(out["toolConfig"]["tools"][1]["cachePoint"]["ttl"], "1h");

	// Uncatalogued model -> client 5m cache point unchanged.
	let req_uncatalogued: types::messages::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-5-sonnet-20241022-v2:0",
		"max_tokens": 100,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
		"messages": [{"role": "user", "content": "hi"}]
	}))
	.unwrap();
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_uncatalogued,
			&provider,
			None,
			Some(&caching_1h),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "5m");

	// ttl unset -> client 5m cache point unchanged even when catalog prices 1h.
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_client_5m,
			&provider,
			None,
			Some(&caching_none),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "5m");

	// CachingSupport::None -> unchanged even if catalog prices 1h.
	let req_unsupported: types::messages::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-v2",
		"max_tokens": 100,
		"system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral", "ttl": "5m"}}],
		"messages": [{"role": "user", "content": "hi"}]
	}))
	.unwrap();
	let out: serde_json::Value = serde_json::from_slice(
		&from_messages::translate(
			&req_unsupported,
			&provider,
			None,
			Some(&caching_1h),
			Some(&catalog),
		)
		.unwrap()
		.body,
	)
	.unwrap();
	assert_eq!(out["system"][1]["cachePoint"]["ttl"], "5m");
}

#[test]
fn test_bedrock_tool_name_sanitizes_long_mcp_names() {
	let long_name = "mcp__plugin_atlassian_atlassian__createCompassComponentRelationship";
	assert!(long_name.len() > super::BEDROCK_TOOL_NAME_MAX_LEN);

	let mut map = super::BedrockToolNameMap::default();
	let sanitized = map.register(long_name);

	assert!(sanitized.len() <= super::BEDROCK_TOOL_NAME_MAX_LEN);
	assert!(
		sanitized
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
	);
	assert_eq!(map.restore(&sanitized), long_name);
}

#[test]
fn test_bedrock_tool_name_preserves_valid_short_names() {
	let mut map = super::BedrockToolNameMap::default();
	let name = "get_weather";
	assert_eq!(map.register(name), name);
	assert_eq!(map.restore(name), name);
	assert!(map.is_empty());
}

#[test]
fn test_bedrock_tool_name_sanitizes_invalid_characters() {
	let mut map = super::BedrockToolNameMap::default();
	let sanitized = map.register("my.tool/name");
	assert_eq!(sanitized, "my_tool_name");
}

#[test]
fn test_bedrock_tool_name_collisions_get_distinct_names() {
	let mut map = super::BedrockToolNameMap::default();
	// "my.tool" sanitizes to "my_tool", so the client's own "my_tool" must get another name.
	let first = map.register("my.tool");
	let second = map.register("my_tool");
	let third = map.register("my/tool");
	assert_eq!(first, "my_tool");
	assert_ne!(second, first);
	assert_ne!(third, first);
	assert_ne!(third, second);
	for (sanitized, original) in [
		(&first, "my.tool"),
		(&second, "my_tool"),
		(&third, "my/tool"),
	] {
		assert!(sanitized.len() <= super::BEDROCK_TOOL_NAME_MAX_LEN);
		assert_eq!(map.restore(sanitized), original);
	}
	// Registering again returns the same name.
	assert_eq!(map.register("my_tool"), second);
}

#[test]
fn test_messages_long_tool_names_fit_bedrock_tool_config() {
	use types::messages::typed as messages;

	let long_name = "mcp__plugin_atlassian_atlassian__createCompassComponentRelationship";
	let provider = Provider {
		model_override: None,
		region: strng::new("us-west-2"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::Request {
		model: "anthropic.claude-sonnet-4-20250514-v1:0".to_string(),
		max_tokens: 1024,
		messages: vec![messages::Message {
			role: messages::Role::User,
			content: vec![messages::ContentBlock::Text(messages::ContentTextBlock {
				text: "hello".to_string(),
				citations: None,
				cache_control: None,
			})],
		}],
		tools: Some(vec![messages::Tool::Custom(messages::CustomTool {
			strict: None,
			name: long_name.to_string(),
			description: Some("test".to_string()),
			input_schema: serde_json::json!({"type": "object"}),
			cache_control: None,
		})]),
		tool_choice: None,
		system: None,
		metadata: None,
		stop_sequences: vec![],
		stream: false,
		temperature: None,
		top_p: None,
		top_k: None,
		thinking: None,
		output_config: None,
		cache_control: None,
		speed: None,
	};

	let (out, tool_map) =
		super::from_messages::translate_internal(req, &provider, None, None).unwrap();
	let bedrock_name = out
		.tool_config
		.as_ref()
		.and_then(|tc| tc.tools.first())
		.and_then(|tool| match tool {
			types::bedrock::Tool::ToolSpec(spec) => Some(spec.name.clone()),
			_ => None,
		})
		.expect("tool spec");

	assert!(bedrock_name.len() <= super::BEDROCK_TOOL_NAME_MAX_LEN);
	assert_eq!(tool_map.restore(&bedrock_name), long_name);
}

#[test]
fn test_messages_long_tool_name_round_trip_response() {
	use types::messages::typed as messages;

	let long_name = "mcp__plugin_atlassian_atlassian__createCompassComponentRelationship";
	let provider = Provider {
		model_override: None,
		region: strng::new("us-west-2"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req = messages::Request {
		model: "anthropic.claude-sonnet-4-20250514-v1:0".to_string(),
		max_tokens: 1024,
		messages: vec![messages::Message {
			role: messages::Role::User,
			content: vec![messages::ContentBlock::Text(messages::ContentTextBlock {
				text: "hello".to_string(),
				citations: None,
				cache_control: None,
			})],
		}],
		tools: Some(vec![messages::Tool::Custom(messages::CustomTool {
			strict: None,
			name: long_name.to_string(),
			description: Some("test".to_string()),
			input_schema: serde_json::json!({"type": "object"}),
			cache_control: None,
		})]),
		tool_choice: None,
		system: None,
		metadata: None,
		stop_sequences: vec![],
		stream: false,
		temperature: None,
		top_p: None,
		top_k: None,
		thinking: None,
		output_config: None,
		cache_control: None,
		speed: None,
	};

	let (bedrock_req, tool_map) =
		super::from_messages::translate_internal(req, &provider, None, None).unwrap();
	let bedrock_name = bedrock_req
		.tool_config
		.as_ref()
		.and_then(|tc| tc.tools.first())
		.and_then(|tool| match tool {
			types::bedrock::Tool::ToolSpec(spec) => Some(spec.name.clone()),
			_ => None,
		})
		.expect("sanitized tool name");
	let model = "anthropic.claude-sonnet-4-20250514-v1:0";

	let bedrock_response = json!({
		"output": {
			"message": {
				"role": "assistant",
				"content": [{
					"toolUse": {
						"toolUseId": "toolu_01TestRoundTrip",
						"name": bedrock_name,
						"input": {"query": "test"}
					}
				}]
			}
		},
		"stopReason": "tool_use",
		"usage": {
			"inputTokens": 100,
			"outputTokens": 20,
			"totalTokens": 120
		}
	});
	let bytes = Bytes::from(serde_json::to_vec(&bedrock_response).unwrap());

	let response = super::from_messages::translate_response(&bytes, model, Some(&tool_map)).unwrap();
	let response_json: serde_json::Value =
		serde_json::from_slice(&response.serialize().unwrap()).unwrap();
	let tool_use_name = response_json["content"]
		.as_array()
		.and_then(|blocks| {
			blocks.iter().find_map(|block| {
				block
					.get("name")
					.and_then(|n| n.as_str())
					.filter(|_| block.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
			})
		})
		.expect("tool use block in response");

	assert_eq!(tool_use_name, long_name);
}

#[rstest::rstest]
#[case::assistant_image(
	json!({
		"role": "assistant",
		"content": [{"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo=", "detail": "auto"}]
	}),
	"bedrock image inputs are only supported on user messages"
)]
#[case::assistant_file(
	json!({
		"role": "assistant",
		"content": [{"type": "input_file", "filename": "a.pdf", "file_data": "data:application/pdf;base64,JVBE"}]
	}),
	"bedrock document inputs are only supported on user messages"
)]
#[case::system_file(
	json!({
		"type": "message",
		"role": "system",
		"content": [{"type": "input_file", "file_id": "file-abc123"}]
	}),
	"bedrock document inputs are only supported on user messages"
)]
fn test_responses_media_outside_user_messages_is_refused(
	#[case] message: serde_json::Value,
	#[case] expected: &str,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [message]
	}))
	.expect("valid responses request");

	let Err(AIError::UnsupportedConversion(message)) =
		super::from_responses::translate(&req, &provider, None, None, None)
	else {
		panic!("expected the request to be refused");
	};
	assert_eq!(message.as_str(), expected);
}

#[test]
fn test_responses_input_image_remote_url_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_image",
				"image_url": "https://example.com/sample.png",
				"detail": "auto"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("URL image sources are unsupported")
	);
}

#[test]
fn test_responses_input_image_non_base64_data_url_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_image",
				"image_url": "data:image/png,iVBORw0KGgo=",
				"detail": "auto"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("image data URLs must be base64-encoded")
	);
}

#[test]
fn test_responses_input_image_non_image_data_url_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_image",
				"image_url": "data:application/octet-stream;base64,iVBORw0KGgo=",
				"detail": "auto"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("image data URLs must use a non-empty image/* media type")
	);
}

#[test]
fn test_responses_input_image_empty_media_type_data_url_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_image",
				"image_url": "data:;base64,iVBORw0KGgo=",
				"detail": "auto"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("image data URLs must use a non-empty image/* media type")
	);
}

#[test]
fn test_responses_input_image_file_id_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_image",
				"file_id": "file-abc123",
				"detail": "auto"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
}

#[test]
fn test_responses_input_file_id_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_file",
				"file_id": "file-abc123"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("cannot resolve OpenAI file_id (file-abc123)"),
		"unexpected error: {err}"
	);
}

#[test]
fn test_responses_input_file_remote_url_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_file",
				"file_url": "https://example.com/report.pdf",
				"filename": "report.pdf"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("requires file.file_data as an inline base64 data: URI"),
		"unexpected error: {err}"
	);
}

#[test]
fn test_responses_input_file_unknown_format_is_rejected() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};

	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "gpt-4o",
		"max_output_tokens": 64,
		"input": [{
			"role": "user",
			"content": [{
				"type": "input_file",
				"file_data": "data:application/octet-stream;base64,dGVzdA==",
				"filename": "archive.zip"
			}]
		}]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(matches!(err, crate::AIError::UnsupportedConversion(_)));
	assert!(
		err
			.to_string()
			.contains("document format could not be determined"),
		"unexpected error: {err}"
	);
}

#[rstest::rstest]
#[case::auto(json!("auto"), json!({ "auto": {} }))]
#[case::required(json!("required"), json!({ "any": {} }))]
#[case::none(json!("none"), serde_json::Value::Null)]
#[case::function(
	json!({ "type": "function", "function": { "name": "lookup" } }),
	json!({ "tool": { "name": "lookup" } })
)]
fn test_completions_tool_choice_maps_to_converse(
	#[case] tool_choice: serde_json::Value,
	#[case] expected: serde_json::Value,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::completions::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-sonnet",
		"messages": [{ "role": "user", "content": "hi" }],
		"tools": [{ "type": "function", "function": { "name": "lookup" } }],
		"tool_choice": tool_choice
	}))
	.expect("valid completions request");

	let body = super::from_completions::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["toolConfig"]["toolChoice"], expected);
}

#[rstest::rstest]
#[case::auto(json!("auto"), json!({ "auto": {} }))]
#[case::required(json!("required"), json!({ "any": {} }))]
#[case::none(json!("none"), serde_json::Value::Null)]
#[case::hosted_tool(json!({ "type": "file_search" }), serde_json::Value::Null)]
#[case::shell(json!({ "type": "shell" }), serde_json::Value::Null)]
fn test_responses_tool_choice_maps_to_converse(
	#[case] tool_choice: serde_json::Value,
	#[case] expected: serde_json::Value,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-sonnet",
		"input": "hi",
		"tools": [{ "type": "function", "name": "lookup", "parameters": { "type": "object" } }],
		"tool_choice": tool_choice
	}))
	.expect("valid responses request");

	let body = super::from_responses::translate(&req, &provider, None, None, None)
		.unwrap()
		.body;
	let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
	assert_eq!(body["toolConfig"]["toolChoice"], expected);
}

#[test]
fn test_completions_file_id_to_bedrock_returns_error() {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::completions::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-sonnet",
		"messages": [{
			"role": "user",
			"content": [{ "type": "file", "file": { "file_id": "file-123" } }]
		}]
	}))
	.expect("valid completions request");

	let err = super::from_completions::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(
		err
			.to_string()
			.contains("cannot resolve OpenAI file_id (file-123)"),
		"{err}"
	);
}

#[rstest::rstest]
#[case::data_url_not_base64(
	json!({
		"role": "user",
		"content": [{ "type": "input_file", "filename": "a.pdf", "file_data": "data:application/pdf,JVBE" }]
	}),
	"requires file.file_data as an inline base64 data: URI"
)]
fn test_responses_file_input_to_bedrock_returns_error(
	#[case] message: serde_json::Value,
	#[case] expected: &str,
) {
	let provider = Provider {
		model_override: None,
		region: strng::new("us-east-1"),
		guardrail_identifier: None,
		guardrail_version: None,
		endpoint_preference: Default::default(),
	};
	let req: types::responses::Request = serde_json::from_value(json!({
		"model": "anthropic.claude-3-sonnet",
		"input": [message]
	}))
	.expect("valid responses request");

	let err = super::from_responses::translate(&req, &provider, None, None, None).unwrap_err();
	assert!(err.to_string().contains(expected), "{err}");
}
