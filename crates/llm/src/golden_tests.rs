use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_core::strng;
use base64::Engine;
use bytes::Bytes;
use http_body_util::BodyExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::*;
use crate::conversion::ir;

fn fixture_path(relative_path: &str) -> PathBuf {
	Path::new("src/tests").join(relative_path)
}

fn snapshot_path_and_name(relative_path: &str, provider: &str) -> (String, String) {
	let rel = Path::new(relative_path);
	let parent = rel.parent().unwrap_or_else(|| Path::new(""));
	let stem = rel
		.file_stem()
		.unwrap_or_else(|| panic!("{relative_path}: missing filename"))
		.to_string_lossy();
	(
		format!("tests/{}", parent.display()),
		format!("{stem}.{provider}"),
	)
}

const ANTHROPIC: &str = "anthropic";
const BEDROCK: &str = "bedrock";
const BEDROCK_OPENAI: &str = "bedrock-openai";
const BEDROCK_OPENAI_GPT: &str = "bedrock-openai-gpt";
const VERTEX: &str = "vertex";
const OPENAI: &str = "openai";
const GEMINI: &str = "gemini";
const COMPLETIONS: &str = "completions";
const BEDROCK_TITAN: &str = "bedrock-titan";
const BEDROCK_COHERE: &str = "bedrock-cohere";
const BEDROCK_COHERE_V4: &str = "bedrock-cohere-v4";
const BEDROCK_NOVA: &str = "bedrock-nova";
const BEDROCK_PROMPT_CACHING: &str = "bedrock-prompt-caching";
const COHERE: &str = "cohere";
const COPILOT: &str = "copilot";
const VERTEX_GEMINI: &str = "vertex-gemini";
const GEMINI_NATIVE: &str = "gemini-native";
const RESPONSES: &str = "responses";
const VERTEX_EMBED_CONTENT: &str = "vertex-embed-content";
const SYSTEMONE: &str = "systemone";

mod requests {
	use super::*;

	fn test_request<I>(
		provider: &str,
		relative_path: &str,
		xlate: impl FnOnce(&mut I) -> Result<Vec<u8>, AIError>,
	) where
		I: DeserializeOwned + RequestType,
	{
		let input_path = fixture_path(relative_path);
		let input_str = fs::read_to_string(&input_path).expect("failed to read input file");
		let input_raw: Value = serde_json::from_str(&input_str).expect("failed to parse input JSON");
		let mut input_typed: I = serde_json::from_str(&input_str).expect("failed to parse input JSON");
		let (provider_response, dropped) = ir::capture_drops(|| xlate(&mut input_typed));
		let mut llm_request = input_typed
			.to_llm_request(
				strng::new(match provider {
					COMPLETIONS => OPENAI,
					BEDROCK_TITAN
					| BEDROCK_COHERE
					| BEDROCK_NOVA
					| BEDROCK_OPENAI
					| BEDROCK_OPENAI_GPT
					| BEDROCK_PROMPT_CACHING => BEDROCK,
					VERTEX_GEMINI => VERTEX,
					provider => provider,
				}),
				false,
			)
			.expect("failed to extract LLM request metadata");
		if llm_request.input_format.supports_prompt_guard() {
			llm_request.prompt = Some(input_typed.get_messages().into());
		}

		let mut report = match provider_response {
			Ok(body) => json!({
				"request": serde_json::from_slice::<Value>(&body).expect("failed to parse provider JSON"),
				"parsed": llm_request,
			}),
			Err(error) => json!({"error": error.to_string(), "parsed": llm_request}),
		};
		if !dropped.is_empty() {
			report["translation"] = json!(dropped);
		}
		let (snapshot_path, snapshot_name) = snapshot_path_and_name(relative_path, provider);

		insta::with_settings!({
			info => &input_raw,
			filters => vec![(r#""id": "msg_[0-9a-f]{16}""#, r#""id": "msg_redacted""#)],
			description => input_path.to_string_lossy().to_string(),
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => snapshot_path,
		}, {
			insta::assert_json_snapshot!(snapshot_name, report, {
				".request.id" => "[id]",
				".request.created" => "[date]",
				".request.metadata" => insta::sorted_redaction(),
				".request.additionalModelRequestFields.metadata" => insta::sorted_redaction(),
			});
		});
	}

	fn apply_test_prompts<R: RequestType + Serialize>(r: &mut R) -> Result<Vec<u8>, AIError> {
		apply_test_prompts_to(r);
		serde_json::to_vec(r).map_err(AIError::RequestMarshal)
	}

	fn apply_test_prompts_to<R: RequestType + ?Sized>(r: &mut R) {
		r.prepend_prompts(vec![
			SimpleChatCompletionMessage {
				role: strng::new("system"),
				content: strng::new("prepend system prompt"),
			},
			SimpleChatCompletionMessage {
				role: strng::new("user"),
				content: strng::new("prepend user message"),
			},
			SimpleChatCompletionMessage {
				role: strng::new("assistant"),
				content: strng::new("prepend assistant message"),
			},
		]);
		r.append_prompts(vec![
			SimpleChatCompletionMessage {
				role: strng::new("user"),
				content: strng::new("append user message"),
			},
			SimpleChatCompletionMessage {
				role: strng::new("system"),
				content: strng::new("append system prompt"),
			},
			SimpleChatCompletionMessage {
				role: strng::new("assistant"),
				content: strng::new("append assistant prompt"),
			},
		]);
	}

	const COMPLETION_REQUESTS: &[(&str, &[&str])] = &[
		("basic", &[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES]),
		(
			"prompt-cache-breakpoint",
			&[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES],
		),
		(
			"cache_control_blank_text",
			&[BEDROCK, ANTHROPIC, VERTEX_GEMINI, RESPONSES],
		),
		("full", &[ANTHROPIC, BEDROCK, RESPONSES]),
		("tool-call", &[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES]),
		(
			"parallel-tool-call",
			&[BEDROCK, VERTEX_GEMINI, ANTHROPIC, RESPONSES],
		),
		("reasoning", &[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES]),
		(
			"reasoning-adaptive",
			&[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES],
		),
		(
			"reasoning_max",
			&[ANTHROPIC, VERTEX_GEMINI, BEDROCK, RESPONSES],
		),
		(
			"reasoning_replay",
			&[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES],
		),
		(
			"reasoning_replay_unsigned",
			&[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES],
		),
		("image-url", &[ANTHROPIC, VERTEX_GEMINI, RESPONSES]),
		(
			"image-inline",
			&[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES],
		),
		(
			"image-file",
			&[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES],
		),
		(
			"file-inline",
			&[ANTHROPIC, BEDROCK, VERTEX_GEMINI, RESPONSES],
		),
		("file-uri", &[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES]),
		(
			"structured-output",
			&[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES],
		),
		(
			"multi-turn-tools",
			&[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES],
		),
		// Stands in for `full`, whose remote HTTP image the Gemini path rejects.
		(
			"generation-config",
			&[VERTEX_GEMINI, BEDROCK, ANTHROPIC, RESPONSES],
		),
		(
			"history-edge-cases",
			&[BEDROCK, ANTHROPIC, VERTEX_GEMINI, RESPONSES],
		),
		("service-tier-priority", &[ANTHROPIC, BEDROCK, RESPONSES]),
	];
	const MESSAGES_REQUESTS: &[(&str, &[&str])] = &[
		(
			"basic",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"system_message",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"tools",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"server_tools",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"reasoning",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"metadata",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"structured-output",
			&[
				ANTHROPIC,
				COMPLETIONS,
				BEDROCK,
				VERTEX,
				RESPONSES,
				VERTEX_GEMINI,
			],
		),
		(
			"cache_control",
			&[ANTHROPIC, COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"speed-fast",
			&[ANTHROPIC, COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"cache_control_dropped_blocks",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"cache_control_reasoning_prefix",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"cache_control_responses",
			&[RESPONSES, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"cache_control_unsupported",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"cache_control_dropped_server_tools",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"system_message_mid_conversation",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"system_message_single_block",
			&[COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"document_inline",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"gpt_adaptive_thinking_with_tools",
			&[COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"reasoning_unsupported_model",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"reasoning_replay",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"tool_history_without_tools",
			&[BEDROCK, COMPLETIONS, RESPONSES, VERTEX_GEMINI],
		),
		(
			"tool_reference",
			&[COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"tool_result_unknown_part",
			&[COMPLETIONS, BEDROCK, RESPONSES, VERTEX_GEMINI],
		),
		(
			"responses_agent_subset",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		("cache_control_unread_parts", &[RESPONSES]),
		(
			"tool_result_error",
			&[
				COMPLETIONS,
				RESPONSES,
				BEDROCK_PROMPT_CACHING,
				BEDROCK,
				VERTEX_GEMINI,
			],
		),
		(
			"citations",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"unknown_content",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"reasoning_enabled",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"stop_sequences",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"tool_result_empty",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"tool_result_image",
			&[COMPLETIONS, RESPONSES, BEDROCK, VERTEX_GEMINI],
		),
		(
			"document",
			&[ANTHROPIC, RESPONSES, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"document_unsupported_source",
			&[RESPONSES, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		("history-edge-cases", &[BEDROCK, VERTEX_GEMINI]),
		(
			"async_tools",
			&[ANTHROPIC, RESPONSES, COMPLETIONS, BEDROCK, VERTEX_GEMINI],
		),
	];
	const RESPONSES_REQUESTS: &[(&str, &[&str])] = &[
		(
			"namespace-tools",
			&[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI],
		),
		(
			"namespace-tools-long",
			&[BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		("basic", &[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI]),
		("instructions", &[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI]),
		("input-list", &[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI]),
		(
			"codex-assistant-history",
			&[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI],
		),
		(
			"parallel-tool-call",
			&[ANTHROPIC, BEDROCK, GEMINI, VERTEX_GEMINI],
		),
		(
			"structured-output",
			&[ANTHROPIC, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"structured-output-json-object",
			&[BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"input-media",
			&[ANTHROPIC, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		("input-images", &[COMPLETIONS, VERTEX_GEMINI]),
		("cache_control", &[BEDROCK, GEMINI, VERTEX_GEMINI]),
		(
			"cache_control_tool_outputs",
			&[ANTHROPIC, BEDROCK, COMPLETIONS],
		),
		("assistant-text-then-call", &[COMPLETIONS, VERTEX_GEMINI]),
		(
			"custom-tool-history",
			&[COMPLETIONS, BEDROCK, VERTEX_GEMINI],
		),
		(
			"reasoning-effort-minimal",
			&[ANTHROPIC, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"reasoning-effort-none",
			&[BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"system-roles",
			&[ANTHROPIC, BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		(
			"tool-choice-dropped-tool",
			&[BEDROCK, COMPLETIONS, VERTEX_GEMINI],
		),
		("history-edge-cases", &[BEDROCK, VERTEX_GEMINI]),
		("developer-between-tool-results", &[BEDROCK]),
		// Messages rejects the inline Office files in `history-edge-cases`.
		("history-edge-cases-stateless", &[ANTHROPIC]),
		(
			"previous-response-id",
			&[ANTHROPIC, BEDROCK, COMPLETIONS, GEMINI, VERTEX_GEMINI],
		),
		("empty-tools", &[COMPLETIONS, VERTEX_GEMINI]),
		(
			"async_tools",
			&[BEDROCK, COMPLETIONS, GEMINI, VERTEX_GEMINI],
		),
	];
	const COUNT_TOKENS_REQUESTS: &[(&str, &[&str])] = &[
		("basic", &[ANTHROPIC, VERTEX]),
		("with_system", &[ANTHROPIC, VERTEX]),
	];
	const EMBEDDINGS_REQUESTS: &[(&str, &[&str])] = &[
		(
			"basic",
			&[
				OPENAI,
				COPILOT,
				BEDROCK_TITAN,
				BEDROCK_COHERE,
				BEDROCK_NOVA,
				VERTEX,
			],
		),
		("cohere-v4", &[BEDROCK_COHERE]),
		("array", &[OPENAI, COPILOT, BEDROCK_COHERE, VERTEX]),
		("full", &[VERTEX]),
		("embed-content", &[VERTEX]),
		("batch-embed-contents", &[VERTEX]),
	];
	const RERANK_REQUESTS: &[(&str, &[&str])] = &[
		("basic", &[COHERE, BEDROCK, VERTEX]),
		("passthrough-fields", &[COHERE, BEDROCK, VERTEX]),
	];

	/// Native Gemini inbound bodies, used for both the render snapshots and the fidelity assertions
	/// in [`gemini_request_passthrough_is_lossless`].
	const GEMINI_REQUESTS: &[&str] = &[
		"text",
		"tools",
		"thinking",
		"structured-output",
		"image-inline",
		"passthrough-fields",
	];

	/// Gemini clients reaching other providers. Requests only Gemini can honor are refused.
	const GENERATE_CONTENT_REQUESTS: &[(&str, &[&str])] = &[
		(
			"conversation",
			&[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK],
		),
		("tools", &[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK]),
		(
			"tool-history",
			&[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK],
		),
		("thinking", &[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK]),
		(
			"reasoning-replay",
			&[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK],
		),
		(
			"structured-output",
			&[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK],
		),
		("media", &[ANTHROPIC, COMPLETIONS, RESPONSES, BEDROCK]),
		("passthrough-fields", &[COMPLETIONS]),
		("text", &[COMPLETIONS]),
		("image-inline", &[COMPLETIONS]),
	];

	#[test]
	fn from_generate_content() {
		let bedrock = bedrock::Provider {
			model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		for (name, providers) in GENERATE_CONTENT_REQUESTS {
			let path = format!("requests/gemini/{name}.json");
			for provider in *providers {
				match *provider {
					ANTHROPIC => test_request(
						ANTHROPIC,
						&path,
						|i: &mut types::generate_content::RequestWithContext| {
							i.model = Some("claude-sonnet-4-5".to_string());
							let request = conversion::messages::from_generate_content::translate(i, None, None)?;
							serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
						},
					),
					COMPLETIONS => test_request(
						COMPLETIONS,
						&path,
						|i: &mut types::generate_content::RequestWithContext| {
							i.model = Some("gpt-5".to_string());
							let request = conversion::completions::from_generate_content::translate_request(i)?;
							serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
						},
					),
					RESPONSES => test_request(
						RESPONSES,
						&path,
						|i: &mut types::generate_content::RequestWithContext| {
							i.model = Some("gpt-5".to_string());
							let request = conversion::responses::from_generate_content::translate_request(i)?;
							serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
						},
					),
					BEDROCK => test_request(
						BEDROCK,
						&path,
						|i: &mut types::generate_content::RequestWithContext| {
							i.model = Some("anthropic.claude-3-5-sonnet-20241022-v2:0".to_string());
							conversion::bedrock::from_generate_content::translate(i, &bedrock, None, None, None)
								.map(|r| r.body)
						},
					),
					other => panic!("unsupported provider in GENERATE_CONTENT_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn from_completions() {
		let catalog = model_catalog::TestCatalog::new([
			(
				"custom-adaptive-model",
				&[model_catalog::tags::ADAPTIVE_THINKING][..],
			),
			(
				"claude-opus-4-6",
				&[
					model_catalog::tags::ADAPTIVE_THINKING,
					model_catalog::tags::LEGACY_THINKING,
				][..],
			),
		]);
		let bedrock = bedrock::Provider {
			model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		for (name, providers) in COMPLETION_REQUESTS {
			let path = format!("requests/completions/{name}.json");
			for provider in *providers {
				match *provider {
					ANTHROPIC => test_request(ANTHROPIC, &path, |i| {
						conversion::messages::from_completions::translate(i, None, Some(&catalog))
							.and_then(|r| serde_json::to_vec(&r).map_err(AIError::RequestMarshal))
					}),
					BEDROCK => test_request(BEDROCK, &path, |i| {
						conversion::bedrock::from_completions::translate(
							i,
							&bedrock,
							None,
							None,
							Some(&catalog),
						)
						.map(|r| r.body)
					}),
					VERTEX_GEMINI => test_request(
						VERTEX_GEMINI,
						&path,
						|i: &mut types::completions::Request| {
							let mut resolved = i.clone();
							resolved.model = Some("gemini-2.5-pro".into());
							conversion::generate_content::from_completions::translate(&resolved)
						},
					),
					RESPONSES => test_request(RESPONSES, &path, |i: &mut types::completions::Request| {
						conversion::responses::from_completions::translate_request(i.clone())
							.and_then(|r| serde_json::to_vec(&r).map_err(AIError::RequestMarshal))
					}),
					other => panic!("unsupported provider in COMPLETION_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn from_completions_bedrock_reasoning() {
		// Rendering must use the resolved request model, even when configuration differs.
		for (model, provider) in [
			("openai.gpt-oss-120b-1:0", BEDROCK_OPENAI),
			("us.openai.gpt-5.6-luna", BEDROCK_OPENAI_GPT),
			("us.openai.gpt-5.6-sol", BEDROCK_OPENAI_GPT),
			("deepseek.v3.2", BEDROCK_OPENAI),
			("us.amazon.nova-2-lite-v1:0", BEDROCK_NOVA),
		] {
			let bedrock = bedrock::Provider {
				model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
				region: strng::new("us-west-2"),
				guardrail_identifier: None,
				guardrail_version: None,
				endpoint_preference: Default::default(),
			};
			test_request(
				provider,
				"requests/completions/reasoning.json",
				|i: &mut types::completions::Request| {
					let mut resolved = i.clone();
					resolved.model = Some(model.into());
					conversion::bedrock::from_completions::translate(&resolved, &bedrock, None, None, None)
						.map(|r| r.body)
				},
			);
		}
	}

	#[test]
	fn from_messages() {
		let bedrock = bedrock::Provider {
			model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		let vertex = vertex::Provider {
			model_override: Some(strng::new("anthropic/claude-sonnet-4-5")),
			region: Some(strng::new("us-central1")),
			project_id: strng::new("test-project-123"),
		};
		for (name, providers) in MESSAGES_REQUESTS {
			let path = format!("requests/messages/{name}.json");
			for provider in *providers {
				match *provider {
					ANTHROPIC => test_request(ANTHROPIC, &path, |i: &mut types::messages::Request| {
						serde_json::to_vec(i).map_err(AIError::RequestMarshal)
					}),
					COMPLETIONS => test_request(COMPLETIONS, &path, |i| {
						conversion::completions::from_messages::translate(i)
					}),
					BEDROCK => test_request(BEDROCK, &path, |i| {
						conversion::bedrock::from_messages::translate(i, &bedrock, None, None, None)
							.map(|r| r.body)
					}),
					BEDROCK_PROMPT_CACHING => test_request(
						BEDROCK_PROMPT_CACHING,
						&path,
						|i: &mut types::messages::Request| {
							let caching = crate::PromptCachingConfig {
								cache_tools: true,
								min_tokens: None,
								..Default::default()
							};
							// Nova supports caching, but not on tool definitions.
							i.model = Some("amazon.nova-pro-v1:0".to_string());
							let nova: serde_json::Value = serde_json::from_slice(
								&conversion::bedrock::from_messages::translate(
									i,
									&bedrock,
									None,
									Some(&caching),
									None,
								)?
								.body,
							)
							.unwrap();
							assert!(
								nova["toolConfig"]["tools"]
									.as_array()
									.unwrap()
									.iter()
									.all(|tool| tool.get("cachePoint").is_none())
							);
							// The policy only marks models known to support caching.
							i.model = Some("anthropic.claude-3-5-sonnet-20241022-v2:0".to_string());
							conversion::bedrock::from_messages::translate(i, &bedrock, None, Some(&caching), None)
								.map(|r| r.body)
						},
					),
					VERTEX => test_request(VERTEX, &path, |i: &mut types::messages::Request| {
						let body = serde_json::to_vec(i).map_err(AIError::RequestMarshal)?;
						vertex.prepare_anthropic_message_body(body)
					}),
					RESPONSES => test_request(RESPONSES, &path, |i| {
						conversion::responses::from_messages::translate(i)
					}),
					VERTEX_GEMINI => {
						test_request(VERTEX_GEMINI, &path, |i: &mut types::messages::Request| {
							let mut resolved = i.clone();
							resolved.model = Some("gemini-2.5-pro".into());
							conversion::generate_content::from_messages::translate(&resolved)
						})
					},
					other => panic!("unsupported provider in MESSAGES_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn from_responses() {
		let bedrock = bedrock::Provider {
			model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		for (name, providers) in RESPONSES_REQUESTS {
			let path = format!("requests/responses/{name}.json");
			for provider in *providers {
				match *provider {
					ANTHROPIC => test_request(ANTHROPIC, &path, |i| {
						conversion::messages::from_responses::translate(i, None, None)
							.and_then(|r| serde_json::to_vec(&r.request).map_err(AIError::RequestMarshal))
					}),
					BEDROCK => test_request(BEDROCK, &path, |i| {
						conversion::bedrock::from_responses::translate(i, &bedrock, None, None, None)
							.map(|r| r.body)
					}),
					provider @ (COMPLETIONS | GEMINI) => test_request(provider, &path, |i| {
						conversion::openai_compat::from_responses::translate(i)
					}),
					VERTEX_GEMINI => {
						test_request(VERTEX_GEMINI, &path, |i: &mut types::responses::Request| {
							let mut resolved = i.clone();
							resolved.model = Some("gemini-2.5-pro".into());
							conversion::generate_content::from_responses::translate(&resolved)
								.map(|(body, _)| body)
						})
					},
					other => panic!("unsupported provider in RESPONSES_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn embeddings() {
		let titan = "amazon.titan-embed-text-v2:0";
		let cohere = "cohere.embed-english-v3";
		let cohere_v4 = "cohere.embed-v4:0";
		let nova = "amazon.nova-2-multimodal-embeddings-v1:0";
		let vertex = vertex::Provider {
			model_override: None,
			region: Some(strng::new("global")),
			project_id: strng::new("test-project-123"),
		};
		for (name, providers) in EMBEDDINGS_REQUESTS {
			let path = format!("requests/embeddings/{name}.json");
			for provider in *providers {
				match *provider {
					OPENAI => test_request(OPENAI, &path, |i: &mut types::embeddings::Request| {
						serde_json::to_vec(i).map_err(AIError::RequestMarshal)
					}),
					COPILOT => test_request(COPILOT, &path, |i: &mut types::embeddings::Request| {
						conversion::copilot::from_embeddings::translate(i)
					}),
					BEDROCK_TITAN => test_request(
						BEDROCK_TITAN,
						&path,
						|i: &mut types::embeddings::Request| {
							let mut resolved = i.clone();
							resolved.model = Some(titan.into());
							conversion::bedrock::from_embeddings::translate(&resolved)
						},
					),
					BEDROCK_COHERE => test_request(
						BEDROCK_COHERE,
						&path,
						|i: &mut types::embeddings::Request| {
							let provider = if *name == "cohere-v4" {
								cohere_v4
							} else {
								cohere
							};
							let mut resolved = i.clone();
							resolved.model = Some(provider.into());
							conversion::bedrock::from_embeddings::translate(&resolved)
						},
					),
					BEDROCK_NOVA => {
						test_request(BEDROCK_NOVA, &path, |i: &mut types::embeddings::Request| {
							let mut resolved = i.clone();
							resolved.model = Some(nova.into());
							conversion::bedrock::from_embeddings::translate(&resolved)
						})
					},
					VERTEX => test_request(VERTEX, &path, |i: &mut types::embeddings::Request| {
						conversion::vertex::from_embeddings::translate(i, &vertex).map(|(body, state)| {
							if name == &"batch-embed-contents" {
								assert!(matches!(
									state,
									Some(ProviderState::VertexBatchEmbedContents)
								));
							}
							body
						})
					}),
					other => panic!("unsupported provider in EMBEDDINGS_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn rerank() {
		let bedrock = bedrock::Provider {
			model_override: Some(strng::new("configured-model-before-transformation")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		let vertex = vertex::Provider {
			model_override: Some(strng::new("semantic-ranker-default@latest")),
			region: Some(strng::new("global")),
			project_id: strng::new("test-project-123"),
		};
		for (name, providers) in RERANK_REQUESTS {
			let path = format!("requests/rerank/{name}.json");
			for provider in *providers {
				match *provider {
					COHERE => test_request(COHERE, &path, |i: &mut types::rerank::Request| {
						serde_json::to_vec(i).map_err(AIError::RequestMarshal)
					}),
					BEDROCK => test_request(BEDROCK, &path, |i: &mut types::rerank::Request| {
						let mut resolved = i.clone();
						resolved.model = Some("cohere.rerank-v3-5:0".into());
						conversion::bedrock::from_rerank::translate(&resolved, &bedrock)
					}),
					VERTEX => test_request(VERTEX, &path, |i: &mut types::rerank::Request| {
						conversion::vertex::from_rerank::translate(i, &vertex)
					}),
					other => panic!("unsupported provider in RERANK_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn decisions() {
		for name in ["basic", "full"] {
			let path = format!("requests/decisions/{name}.json");
			test_request(OPENAI, &path, |i: &mut types::decisions::Request| {
				serde_json::to_vec(i).map_err(AIError::RequestMarshal)
			});
			test_request(SYSTEMONE, &path, |i: &mut types::decisions::Request| {
				conversion::systemone::from_decisions::translate(i).map(|(body, _)| body)
			});
			test_request(GEMINI, &path, |i: &mut types::decisions::Request| {
				conversion::gemini::from_decisions::translate(i).map(|(body, _)| body)
			});
		}
	}

	#[test]
	fn decisions_history() {
		let path = "requests/decisions/history.json";
		test_request(OPENAI, path, |i: &mut types::decisions::Request| {
			serde_json::to_vec(i).map_err(AIError::RequestMarshal)
		});
		test_request(SYSTEMONE, path, |i: &mut types::decisions::Request| {
			conversion::systemone::from_decisions::translate(i).map(|(body, _)| body)
		});
		test_request(GEMINI, path, |i: &mut types::decisions::Request| {
			conversion::gemini::from_decisions::translate(i).map(|(body, _)| body)
		});
	}

	#[test]
	fn gemini_decisions_typed_values() {
		test_request(
			GEMINI,
			"requests/decisions/typed_values.json",
			|i: &mut types::decisions::Request| {
				conversion::gemini::from_decisions::translate(i).map(|(body, _)| body)
			},
		);
	}

	#[test]
	fn systemone() {
		for name in ["basic", "full", "object_state", "json_criteria"] {
			let path = format!("requests/systemone/{name}.json");
			test_request(SYSTEMONE, &path, |i: &mut types::systemone::Request| {
				serde_json::to_vec(i).map_err(AIError::RequestMarshal)
			});
			test_request(OPENAI, &path, |i: &mut types::systemone::Request| {
				conversion::systemone::from_systemone::translate(i).map(|(body, _)| body)
			});
			test_request(GEMINI, &path, |i: &mut types::systemone::Request| {
				conversion::gemini::from_systemone::translate(i).map(|(body, _)| body)
			});
		}
	}

	#[test]
	fn count_tokens() {
		let vertex = vertex::Provider {
			model_override: Some(strng::new("configured-model-before-transformation")),
			region: Some(strng::new("us-central1")),
			project_id: strng::new("test-project-123"),
		};
		for (name, providers) in COUNT_TOKENS_REQUESTS {
			let path = format!("requests/count-tokens/{name}.json");
			for provider in *providers {
				match *provider {
					ANTHROPIC => test_request(ANTHROPIC, &path, |i: &mut types::count_tokens::Request| {
						serde_json::to_vec(i).map_err(AIError::RequestMarshal)
					}),
					VERTEX => test_request(VERTEX, &path, |i: &mut types::count_tokens::Request| {
						let mut resolved = i.clone();
						resolved.model = Some("anthropic/claude-sonnet-4-5".into());
						let body = serde_json::to_vec(&resolved).map_err(AIError::RequestMarshal)?;
						vertex.prepare_anthropic_count_tokens_body(body)
					}),
					other => panic!("unsupported provider in COUNT_TOKENS_REQUESTS: {other}"),
				}
			}
		}
	}

	#[test]
	fn prompt_enrichment() {
		test_request::<types::messages::Request>(
			ANTHROPIC,
			"requests/policies/anthropic_with_system.json",
			apply_test_prompts,
		);
		test_request::<types::responses::Request>(
			OPENAI,
			"requests/policies/openai_with_inputs.json",
			apply_test_prompts,
		);
		test_request::<types::completions::Request>(
			OPENAI,
			"requests/policies/openai_with_messages.json",
			apply_test_prompts,
		);
		test_request::<types::responses::Request>(
			OPENAI,
			"requests/policies/openai_with_text_input.json",
			apply_test_prompts,
		);
		test_request::<types::responses::Request>(
			OPENAI,
			"requests/responses/assistant-history.json",
			apply_test_prompts,
		);
	}

	#[test]
	fn gemini_native() {
		// Native Gemini inbound: the "translation" is a re-serialize, so these snapshots exist to make
		// any change to the wire body visible in review. `gemini_request_passthrough_is_lossless`
		// asserts the fidelity property itself.
		for name in GEMINI_REQUESTS {
			let path = format!("requests/gemini/{name}.json");
			test_request(
				GEMINI_NATIVE,
				&path,
				|i: &mut types::generate_content::RequestWithContext| {
					serde_json::to_vec(&i.inner).map_err(AIError::RequestMarshal)
				},
			);
		}

		test_request(
			GEMINI_NATIVE,
			"requests/policies/gemini_with_system.json",
			|i: &mut types::generate_content::RequestWithContext| {
				apply_test_prompts_to(i);
				serde_json::to_vec(&i.inner).map_err(AIError::RequestMarshal)
			},
		);
	}

	/// Parse + render must lose nothing on the native Gemini path. JSON key order is not preserved
	/// (typed fields serialize in declaration order, then the `rest` flattens), so the assertion is
	/// deep value equality plus byte-stability from the second pass onwards.
	#[test]
	fn gemini_request_passthrough_is_lossless() {
		for name in GEMINI_REQUESTS {
			let relative = format!("requests/gemini/{name}.json");
			let input = fs::read_to_string(fixture_path(&relative)).expect("failed to read input file");
			let expected: Value = serde_json::from_str(&input).expect("failed to parse input JSON");

			let parsed: types::generate_content::RequestWithContext =
				serde_json::from_str(&input).expect("failed to parse");
			let rendered = serde_json::to_vec(&parsed.inner).expect("failed to render");
			let round_tripped: Value = serde_json::from_slice(&rendered).expect("rendered JSON");
			assert_eq!(round_tripped, expected, "{name}: passthrough lost content");

			let reparsed: types::generate_content::RequestWithContext =
				serde_json::from_slice(&rendered).expect("failed to re-parse");
			let rerendered = serde_json::to_vec(&reparsed.inner).expect("failed to re-render");
			assert_eq!(
				String::from_utf8_lossy(&rerendered),
				String::from_utf8_lossy(&rendered),
				"{name}: render is not byte-stable"
			);
		}
	}

	/// The only shape change the passthrough makes: `GenerationConfig`'s float fields are typed, so an
	/// integer-valued JSON number comes back as a float. Both forms are valid proto3 JSON.
	#[test]
	fn gemini_request_normalizes_integer_valued_floats() {
		let parsed: types::generate_content::RequestWithContext =
			serde_json::from_value(json!({ "generationConfig": { "temperature": 1, "topK": 40 } }))
				.expect("failed to parse");
		let rendered = serde_json::to_vec(&parsed.inner).expect("failed to render");
		assert_eq!(
			String::from_utf8_lossy(&rendered),
			r#"{"generationConfig":{"temperature":1.0,"topK":40}}"#
		);
	}

	#[test]
	fn get_messages() {
		fn extract<R: RequestType + DeserializeOwned>(fixture: &str, provider: &str) {
			let path = fixture_path(fixture);
			let input_str = fs::read_to_string(&path).expect("failed to read input file");
			let raw: Value = serde_json::from_str(&input_str).expect("failed to parse input JSON");
			let request: R = serde_json::from_str(&input_str).expect("failed to parse JSON");

			let messages: Vec<Value> = request
				.get_messages()
				.iter()
				.map(|message| {
					json!({
						"role": message.role.as_str(),
						"content": message.content.as_str(),
					})
				})
				.collect();

			let (snapshot_path, snapshot_name) = snapshot_path_and_name(fixture, provider);
			insta::with_settings!({
				info => &raw,
				description => path.to_string_lossy().to_string(),
				omit_expression => true,
				prepend_module_to_snapshot => false,
				snapshot_path => snapshot_path,
			}, {
				insta::assert_json_snapshot!(snapshot_name, messages);
			});
		}

		extract::<types::completions::Request>(
			"requests/completions/full.json",
			"get-messages-completions",
		);
		extract::<types::messages::Request>("requests/completions/full.json", "get-messages-messages");
		extract::<types::responses::Request>(
			"requests/responses/assistant-history.json",
			"get-messages-responses",
		);
		extract::<types::generate_content::RequestWithContext>(
			"requests/gemini/tools.json",
			"get-messages-gemini",
		);
		extract::<types::generate_content::RequestWithContext>(
			"requests/gemini/image-inline.json",
			"get-messages-gemini",
		);
	}

	#[test]
	fn get_messages_v2() {
		fn extract<R: RequestType + DeserializeOwned>(fixture: &str, provider: &str) {
			let path = fixture_path(fixture);
			let input_str = fs::read_to_string(&path).expect("failed to read input file");
			let raw: Value = serde_json::from_str(&input_str).expect("failed to parse input JSON");
			let request: R = serde_json::from_str(&input_str).expect("failed to parse JSON");

			let (snapshot_path, snapshot_name) = snapshot_path_and_name(fixture, provider);
			insta::with_settings!({
				info => &raw,
				description => path.to_string_lossy().to_string(),
				omit_expression => true,
				prepend_module_to_snapshot => false,
				snapshot_path => snapshot_path,
			}, {
				insta::assert_json_snapshot!(snapshot_name, request.get_messages_v2());
			});
		}

		extract::<types::completions::Request>(
			"requests/completions/tool-call.json",
			"get-messages-v2-completions",
		);
		extract::<types::messages::Request>(
			"requests/messages/tool_result_error.json",
			"get-messages-v2-messages",
		);
		extract::<types::responses::Request>(
			"requests/responses/parallel-tool-call.json",
			"get-messages-v2-responses",
		);
		extract::<types::responses::Request>(
			"requests/responses/empty-message.json",
			"get-messages-v2-responses",
		);
		extract::<types::generate_content::RequestWithContext>(
			"requests/gemini/tools.json",
			"get-messages-v2-gemini",
		);
	}
}

mod responses {
	use super::*;

	fn test_response(
		provider: &str,
		relative_path: &str,
		xlate: impl Fn(Bytes) -> Result<Box<dyn ResponseType>, AIError>,
	) {
		let input_path = fixture_path(relative_path);
		let provider_bytes = fs::read(&input_path)
			.unwrap_or_else(|e| panic!("{relative_path}: failed to read response input file: {e}"));
		let mut provider_value = serde_json::from_slice::<Value>(&provider_bytes)
			.unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&provider_bytes).to_string()));
		if let Value::String(raw) = &mut provider_value {
			*raw = raw.replace("\r\n", "\n");
		}

		let (provider_response, dropped) =
			ir::capture_drops(|| xlate(Bytes::copy_from_slice(&provider_bytes)));
		let mut report = match provider_response {
			Ok(resp) => {
				let llm_response = resp.to_llm_response(crate::LogContentFields {
					completion: false,
					tool_calls: true,
				});
				let raw = resp.serialize().expect("failed to serialize response");
				let mut resp_val = serde_json::from_slice::<Value>(&raw)
					.unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).to_string()));
				if let Value::String(raw) = &mut resp_val {
					*raw = raw.replace("\r\n", "\n");
				}
				let mut report = json!({
					"response": resp_val,
					"parsed": llm_response,
				});
				if let Some(status) = resp.error_status() {
					report["status"] = json!(status.as_u16());
				}
				report
			},
			Err(error) => json!({ "error": error.to_string() }),
		};
		if !dropped.is_empty() {
			report["translation"] = json!(dropped);
		}
		let (snapshot_path, snapshot_name) = snapshot_path_and_name(relative_path, provider);

		insta::with_settings!({
			info => &provider_value,
			description => input_path.to_string_lossy().to_string(),
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => snapshot_path,
		}, {
			insta::assert_json_snapshot!(snapshot_name, report, {
				".response.id" => "[id]",
				".response.output.*.id" => "[id]",
				".response.created" => "[date]",
				".response.created_at" => "[date]",
				// Bedrock replies carry no ID, so the gateway makes one from the time.
				".response.responseId" => insta::dynamic_redaction(|value, _| {
					match value.as_str() {
						Some(id) if id.starts_with("bedrock-") => "[id]".into(),
						_ => value,
					}
				}),
			});
		});
	}

	#[derive(Clone)]
	struct TestStreamingReporter {
		info: Arc<Mutex<LLMInfo>>,
	}

	impl StreamingUsageReporter for TestStreamingReporter {
		fn update(&self, f: &mut dyn FnMut(&mut LLMInfo)) {
			f(&mut self.info.lock().unwrap());
		}

		fn report_usage(&mut self) {}
	}

	async fn test_streaming(
		provider: &str,
		relative_path: &str,
		xlate: impl FnOnce(
			http::Response<agent_http::Body>,
			StreamingUsageGuard,
		) -> http::Response<agent_http::Body>,
	) {
		let input_path = fixture_path(relative_path);
		let input_bytes = fs::read(&input_path)
			.unwrap_or_else(|e| panic!("{relative_path}: failed to read streaming input file: {e}"));
		let output = run_stream(vec![Bytes::from(input_bytes)], xlate).await;
		if let Some(e) = output.error {
			panic!("{relative_path}: {provider}: stream failed: {e}");
		}
		let report = stream_report(&output.sent, &output.llm_response);
		let (snapshot_path, snapshot_name) = snapshot_path_and_name(relative_path, provider);

		insta::with_settings!({
			description => input_path.to_string_lossy().to_string(),
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => snapshot_path,
			filters => STREAM_FILTERS.to_vec(),
		}, {
			insta::assert_snapshot!(format!("{snapshot_name}-streaming"), report);
		});
	}

	/// What a client received from a stream: every byte sent, the error that ended the body early if
	/// any, and the telemetry the stream reported.
	struct StreamOutput {
		sent: Bytes,
		error: Option<String>,
		llm_response: LLMResponse,
	}

	/// Feeds a provider stream to `xlate` as the given body chunks.
	async fn run_stream(
		chunks: Vec<Bytes>,
		xlate: impl FnOnce(
			http::Response<agent_http::Body>,
			StreamingUsageGuard,
		) -> http::Response<agent_http::Body>,
	) -> StreamOutput {
		let info = Arc::new(Mutex::new(LLMInfo::new(
			LLMRequest {
				input_format: InputFormat::Detect(None),
				cache_convention: CacheTokenConvention::pending(),
				request_model: strng::literal!("input-model"),
				streaming: true,
				..Default::default()
			},
			LLMResponse::default(),
		)));
		let reporter = TestStreamingReporter { info: info.clone() };
		let body = agent_http::Body::from_stream(futures_util::stream::iter(
			chunks.into_iter().map(Ok::<_, std::io::Error>),
		));
		let mut response = http::Response::new(body);
		response
			.headers_mut()
			.insert("x-amzn-requestid", "request_id".parse().unwrap());
		let mut body = xlate(response, StreamingUsageGuard::new(Box::new(reporter))).into_body();
		let mut sent = bytes::BytesMut::new();
		let mut error = None;
		while let Some(frame) = body.frame().await {
			match frame {
				Ok(frame) => sent.extend_from_slice(frame.data_ref().map_or(&[][..], |data| data)),
				Err(e) => {
					error = Some(e.to_string());
					break;
				},
			}
		}
		drop(body);
		let llm_response = info.lock().unwrap().response.clone();
		StreamOutput {
			sent: sent.freeze(),
			error,
			llm_response,
		}
	}

	/// The client body, as text where it is text, followed by the telemetry.
	fn stream_report(response_bytes: &[u8], llm_response: &LLMResponse) -> String {
		let response_body = match String::from_utf8(response_bytes.to_vec()) {
			Ok(s)
				if !s
					.chars()
					.any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
			{
				s
			},
			Ok(s) => format!(
				"base64: {}",
				base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
			),
			Err(e) => format!(
				"base64: {}",
				base64::engine::general_purpose::STANDARD.encode(e.into_bytes())
			),
		}
		.replace("\r\n", "\n");
		format!(
			"{response_body}\n\n{}",
			serde_json::to_string_pretty(llm_response).unwrap()
		)
	}

	/// Generated ids and timestamps, which differ between runs.
	const STREAM_FILTERS: &[(&str, &str)] = &[
		(r#""created":[0-9]+"#, r#""created":123"#),
		(r#""created_at":[0-9]+"#, r#""created_at":123"#),
		(r#""id":"(resp|msg|call)_[0-9a-f]+""#, r#""id":"${1}_xxx""#),
		(r#""id":"(rs|fc)_[0-9a-f]{16}""#, r#""id":"${1}_xxx""#),
		(
			r#""item_id":"(msg|call)_[0-9a-f]+""#,
			r#""item_id":"${1}_xxx""#,
		),
		(
			r#""item_id":"(rs|fc)_[0-9a-f]{16}""#,
			r#""item_id":"${1}_xxx""#,
		),
		(r#""call_id":"call_[0-9a-f]+""#, r#""call_id":"call_xxx""#),
		(
			r#"\\"call_id\\":\\"call_[0-9a-f]+\\""#,
			r#"\"call_id\":\"call_xxx\""#,
		),
	];

	const COMPLETIONS_TO_COMPLETIONS: &str = "completions-completions";
	const COMPLETIONS_TO_MESSAGES: &str = "completions-messages";
	const COMPLETIONS_TO_RESPONSES: &str = "completions-responses";
	const COMPLETIONS_TO_DETECT: &str = "completions-detect";
	const MESSAGES_TO_MESSAGES: &str = "messages-messages";
	const MESSAGES_TO_COMPLETIONS: &str = "messages-completions";
	const MESSAGES_TO_RESPONSES: &str = "messages-responses";
	const MESSAGES_TO_DETECT: &str = "messages-detect";
	const BEDROCK_TO_COMPLETIONS: &str = "bedrock-completions";
	const BEDROCK_TO_MESSAGES: &str = "bedrock-messages";
	const BEDROCK_TO_RESPONSES: &str = "bedrock-responses";
	const BEDROCK_TO_DETECT: &str = "bedrock-detect";
	const RESPONSES_TO_RESPONSES: &str = "responses-responses";
	const RESPONSES_TO_DETECT: &str = "responses-detect";
	const RESPONSES_TO_MESSAGES: &str = "responses-messages";
	const RESPONSES_TO_COMPLETIONS: &str = "responses-completions";
	const VERTEX_GEMINI_TO_COMPLETIONS: &str = "vertex-gemini-completions";
	const VERTEX_GEMINI_TO_MESSAGES: &str = "vertex-gemini-messages";
	const VERTEX_GEMINI_TO_RESPONSES: &str = "vertex-gemini-responses";
	const GENERATE_CONTENT: &str = "generate-content";

	/// Replies from other providers served to a Gemini client, by provider fixture directory.
	const GENERATE_CONTENT_REPLIES: &[(&str, &[&str])] = &[
		(
			"anthropic",
			&[
				"basic",
				"tool",
				"thinking",
				"redacted_thinking",
				"refusal",
				"max_tokens",
				"schema_enforcement_failed",
			],
		),
		(
			"completions",
			&[
				"basic",
				"tool_call",
				"truncated_tool_call",
				"reasoning",
				"content_filter",
				"cache_write",
			],
		),
		("responses", &["basic", "tool", "reasoning", "max_tokens"]),
		(
			"bedrock",
			&[
				"basic",
				"tool",
				"reasoning",
				"reasoning_redacted",
				"model_context_window_exceeded",
			],
		),
	];

	const ALL_BEDROCK: &[&str] = &[
		BEDROCK_TO_COMPLETIONS,
		BEDROCK_TO_MESSAGES,
		BEDROCK_TO_RESPONSES,
	];
	const BEDROCK_RESPONSES: &[(&str, &[&str])] = &[
		("basic", ALL_BEDROCK),
		("tool", ALL_BEDROCK),
		("reasoning", ALL_BEDROCK),
		("reasoning_redacted", ALL_BEDROCK),
		("reasoning_unsigned", ALL_BEDROCK),
		("cache_write", ALL_BEDROCK),
		("max_tokens", ALL_BEDROCK),
		("guardrail_intervened", ALL_BEDROCK),
		("model_context_window_exceeded", ALL_BEDROCK),
	];
	const ALL_ANTHROPIC: &[&str] = &[
		MESSAGES_TO_MESSAGES,
		MESSAGES_TO_COMPLETIONS,
		MESSAGES_TO_RESPONSES,
		MESSAGES_TO_DETECT,
	];
	const ANTHROPIC_RESPONSES: &[(&str, &[&str])] = &[
		("basic", ALL_ANTHROPIC),
		(
			"iterations",
			&[
				MESSAGES_TO_MESSAGES,
				MESSAGES_TO_COMPLETIONS,
				MESSAGES_TO_RESPONSES,
			],
		),
		("tool", ALL_ANTHROPIC),
		("thinking", ALL_ANTHROPIC),
		("multiple_text_blocks", ALL_ANTHROPIC),
		("max_tokens", ALL_ANTHROPIC),
		("refusal", &[MESSAGES_TO_COMPLETIONS, MESSAGES_TO_RESPONSES]),
		(
			"schema_enforcement_failed",
			&[
				MESSAGES_TO_MESSAGES,
				MESSAGES_TO_COMPLETIONS,
				MESSAGES_TO_RESPONSES,
			],
		),
		(
			"redacted_thinking",
			&[MESSAGES_TO_COMPLETIONS, MESSAGES_TO_RESPONSES],
		),
	];
	const ALL_COMPLETIONS: &[&str] = &[
		COMPLETIONS_TO_COMPLETIONS,
		COMPLETIONS_TO_MESSAGES,
		COMPLETIONS_TO_RESPONSES,
		COMPLETIONS_TO_DETECT,
	];
	const ALL_RESPONSES: &[&str] = &[
		RESPONSES_TO_RESPONSES,
		RESPONSES_TO_MESSAGES,
		RESPONSES_TO_COMPLETIONS,
		RESPONSES_TO_DETECT,
	];
	const COMPLETIONS_RESPONSES: &[(&str, &[&str])] = &[
		(
			"content_filter",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		(
			"multiple_choices",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		("basic", ALL_COMPLETIONS),
		(
			"missing_model",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		(
			"stop_sequence",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		("audio", ALL_COMPLETIONS),
		(
			"cache_write",
			&[
				COMPLETIONS_TO_COMPLETIONS,
				COMPLETIONS_TO_MESSAGES,
				COMPLETIONS_TO_RESPONSES,
			],
		),
		("openrouter_reasoning", ALL_COMPLETIONS),
		("mistral_reasoning", ALL_COMPLETIONS),
		(
			"reasoning",
			&[
				COMPLETIONS_TO_COMPLETIONS,
				COMPLETIONS_TO_MESSAGES,
				COMPLETIONS_TO_RESPONSES,
			],
		),
		(
			"reasoning_omitted",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		("gemini_zero_completion_tokens", ALL_COMPLETIONS),
		("gemini_with_completion_tokens", ALL_COMPLETIONS),
		(
			"gemini_thinking",
			&[
				COMPLETIONS_TO_COMPLETIONS,
				COMPLETIONS_TO_MESSAGES,
				COMPLETIONS_TO_RESPONSES,
			],
		),
		("tool_call", ALL_COMPLETIONS),
		(
			"tool_call_finish_stop",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		(
			"refusal",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		(
			"truncated_tool_call",
			&[
				COMPLETIONS_TO_COMPLETIONS,
				COMPLETIONS_TO_MESSAGES,
				COMPLETIONS_TO_RESPONSES,
			],
		),
		(
			"custom_tool_call",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
	];
	const RESPONSES_RESPONSES: &[(&str, &[&str])] = &[
		(
			"basic",
			&[
				RESPONSES_TO_RESPONSES,
				RESPONSES_TO_DETECT,
				RESPONSES_TO_MESSAGES,
				RESPONSES_TO_COMPLETIONS,
			],
		),
		(
			"tool",
			&[
				RESPONSES_TO_MESSAGES,
				RESPONSES_TO_COMPLETIONS,
				RESPONSES_TO_RESPONSES,
				RESPONSES_TO_DETECT,
			],
		),
		(
			"reasoning",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
		("custom-tool", &[RESPONSES_TO_RESPONSES]),
		(
			"truncated_tool_call",
			&[
				RESPONSES_TO_RESPONSES,
				RESPONSES_TO_MESSAGES,
				RESPONSES_TO_COMPLETIONS,
			],
		),
		(
			"max_tokens",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
		(
			"incomplete_no_details",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
		(
			"content_filter",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
		(
			"context_window",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
		("failed", &[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS]),
		(
			"empty_tool_call",
			&[RESPONSES_TO_MESSAGES, RESPONSES_TO_COMPLETIONS],
		),
	];
	const EMBEDDING_RESPONSES: &[(&str, &str)] = &[
		("response/bedrock-titan/embeddings.json", BEDROCK_TITAN),
		("response/bedrock-cohere/embeddings.json", BEDROCK_COHERE),
		(
			"response/bedrock-cohere-v4/embeddings.json",
			BEDROCK_COHERE_V4,
		),
		("response/bedrock-nova/embeddings.json", BEDROCK_NOVA),
		("response/copilot/embeddings.json", COPILOT),
		("response/openai/gemini-embeddings.json", COPILOT),
		("response/vertex/embeddings.json", VERTEX),
		("response/vertex/embed-content.json", VERTEX_EMBED_CONTENT),
		(
			"response/vertex/batch-embed-contents.json",
			VERTEX_EMBED_CONTENT,
		),
		("response/openai/embeddings.json", OPENAI),
		("response/openai/gemini-embeddings.json", OPENAI),
	];
	const RERANK_RESPONSES: &[(&str, &str)] = &[
		("response/bedrock/rerank.json", BEDROCK),
		("response/vertex/rerank.json", VERTEX),
		("response/vertex/rerank-no-details.json", VERTEX),
		("response/cohere/rerank.json", COHERE),
	];
	const VERTEX_GEMINI_RESPONSES: &[&str] = &[
		"basic",
		"tool",
		"reasoning",
		"blocked",
		"max_tokens",
		"multiple_candidates",
	];
	const DETECT_RESPONSES: &[(&str, &str)] = &[
		("response/detect/bedrock-invoke.bin", BEDROCK_TO_DETECT),
		(
			"response/detect/bedrock-invoke-anthropic.bin",
			BEDROCK_TO_DETECT,
		),
		(
			"response/detect/bedrock-invoke-openai.bin",
			BEDROCK_TO_DETECT,
		),
		("response/detect/bedrock-basic.bin", BEDROCK_TO_DETECT),
		("response/detect/bedrock-broken.bin", BEDROCK_TO_DETECT),
		("response/detect/broken-sse", COMPLETIONS_TO_DETECT),
		("response/detect/non-json", COMPLETIONS_TO_DETECT),
		(
			"response/detect/stream-image-generation",
			COMPLETIONS_TO_DETECT,
		),
		(
			"response/detect/gemini-interactions.json",
			COMPLETIONS_TO_DETECT,
		),
		(
			"response/detect/stream-gemini-interactions",
			COMPLETIONS_TO_DETECT,
		),
	];
	const BEDROCK_STREAM_RESPONSES: &[(&str, &[&str])] = &[
		("basic", ALL_BEDROCK),
		("tool", ALL_BEDROCK),
		("tool_no_args", ALL_BEDROCK),
		("reasoning", ALL_BEDROCK),
		("reasoning_redacted", ALL_BEDROCK),
	];
	const ANTHROPIC_STREAM_RESPONSES: &[(&str, &[&str])] = &[
		("stream_basic", ALL_ANTHROPIC),
		("stream_iterations", ALL_ANTHROPIC),
		("stream_thinking", ALL_ANTHROPIC),
		("stream_message_delta_usage", ALL_ANTHROPIC),
		("stream_tool", ALL_ANTHROPIC),
		("stream_tool_empty_args", ALL_ANTHROPIC),
		("stream_error", ALL_ANTHROPIC),
		// Captured from the API: `max_tokens` cuts the tool input, and its block never stops.
		("stream_truncated_tool", ALL_ANTHROPIC),
		// Captured from the API, thinking deltas trimmed: thinking, text and two tool calls.
		("stream_thinking_parallel_tools", ALL_ANTHROPIC),
	];
	const COMPLETIONS_STREAM_RESPONSES: &[(&str, &[&str])] = &[
		("stream-content_filter", ALL_COMPLETIONS),
		("stream-azure_prompt_filter", ALL_COMPLETIONS),
		(
			"stream-copilot_finish_reason_error",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		("stream", ALL_COMPLETIONS),
		("stream_mistral_reasoning", ALL_COMPLETIONS),
		("stream_tool_empty_content", ALL_COMPLETIONS),
		("stream-gemini_thinking", ALL_COMPLETIONS),
		("stream-vllm_reasoning", ALL_COMPLETIONS),
		("stream-gemini_tool_signature", ALL_COMPLETIONS),
		// Captured from the API: four calls, each streamed whole before the next, then a usage chunk.
		("stream-parallel_tool_calls", ALL_COMPLETIONS),
		// Captured from the API: the token limit cuts the call's arguments.
		("stream-truncated_tool_call", ALL_COMPLETIONS),
		// Captured from the API: the token limit cuts the text.
		("stream-length", ALL_COMPLETIONS),
		(
			"stream-refusal",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
		(
			"stream-tool_call_finish_stop",
			&[COMPLETIONS_TO_MESSAGES, COMPLETIONS_TO_RESPONSES],
		),
	];
	const VERTEX_GEMINI_STREAM_RESPONSES: &[&str] = &[
		"stream_tool",
		// Thought text, signed text, then two calls, one signed.
		"stream_thinking_tools",
		"stream_max_tokens",
		"stream_safety",
	];
	const RESPONSES_STREAM_RESPONSES: &[(&str, &[&str])] = &[
		("stream", ALL_RESPONSES),
		("stream-custom-tool", ALL_RESPONSES),
		("stream-image", ALL_RESPONSES),
		("stream-refusal", ALL_RESPONSES),
		("stream-refusal-final-only", ALL_RESPONSES),
		("stream-error", ALL_RESPONSES),
		("stream-max_tokens", ALL_RESPONSES),
		("stream-incomplete_no_details", ALL_RESPONSES),
		("stream-content_filter", ALL_RESPONSES),
		("stream-context_window", ALL_RESPONSES),
		("stream-failed", ALL_RESPONSES),
		// Captured from the API, summary deltas trimmed: a reasoning summary in two parts with
		// encrypted reasoning, then two calls.
		("stream-reasoning-tools", ALL_RESPONSES),
		// Captured from the API: `max_output_tokens` cuts the call's arguments.
		("stream-truncated_tool_call", ALL_RESPONSES),
	];

	#[tokio::test]
	async fn namespace_tools_round_trip() {
		let request: types::responses::Request = serde_json::from_str(include_str!(
			"tests/requests/responses/namespace-tools.json"
		))
		.unwrap();
		let provider = bedrock::Provider {
			model_override: Some(strng::new("anthropic.claude-3-5-sonnet-20241022-v2:0")),
			region: strng::new("us-west-2"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: Default::default(),
		};
		let bedrock =
			conversion::bedrock::from_responses::translate(&request, &provider, None, None, None)
				.unwrap();
		let translated =
			conversion::openai_compat::from_responses::translate_request(&request).unwrap();
		let messages = conversion::messages::from_responses::translate(&request, None, None).unwrap();
		test_response(
			MESSAGES_TO_RESPONSES,
			"response/anthropic/namespace-tools.json",
			|bytes| {
				conversion::messages::from_responses::translate_response(&bytes, Some(&messages.namespaces))
			},
		);
		test_response(
			BEDROCK_TO_RESPONSES,
			"response/bedrock/namespace-tools.json",
			|bytes| {
				conversion::bedrock::from_responses::translate_response(
					&bytes,
					"input-model",
					Some(&bedrock.tool_name_map),
					Some(&bedrock.namespaces),
				)
			},
		);
		test_response(
			COMPLETIONS_TO_RESPONSES,
			"response/completions/namespace-tools.json",
			|bytes| {
				conversion::openai_compat::to_responses::translate_response(
					&bytes,
					"input-model",
					Some(&translated.namespaces),
				)
			},
		);
		test_streaming(
			BEDROCK_TO_RESPONSES,
			"response/bedrock/namespace-tools-stream.bin",
			|response, reporter| {
				response.map(|body| {
					conversion::bedrock::from_responses::translate_stream(
						body,
						1024 * 1024,
						reporter,
						"input-model",
						LogContentFields {
							completion: true,
							tool_calls: true,
						},
						Some(bedrock.tool_name_map),
						Some(Arc::new(bedrock.namespaces)),
					)
				})
			},
		)
		.await;
		test_streaming(
			COMPLETIONS_TO_RESPONSES,
			"response/completions/namespace-tools-stream.json",
			|response, reporter| {
				response.map(|body| {
					conversion::openai_compat::to_responses::translate_stream(
						body,
						1024 * 1024,
						reporter,
						LogContentFields {
							completion: true,
							tool_calls: true,
						},
						Some(Arc::new(translated.namespaces)),
					)
				})
			},
		)
		.await;
		// Exercise namespace restoration after Bedrock truncates/sanitizes a history-only name.
		let request = serde_json::from_str(include_str!(
			"tests/requests/responses/namespace-tools-long.json"
		))
		.unwrap();
		let translated =
			conversion::bedrock::from_responses::translate(&request, &provider, None, None, None)
				.unwrap();
		test_response(
			BEDROCK_TO_RESPONSES,
			"response/bedrock/namespace-tools-long.json",
			|bytes| {
				conversion::bedrock::from_responses::translate_response(
					&bytes,
					"input-model",
					Some(&translated.tool_name_map),
					Some(&translated.namespaces),
				)
			},
		);
	}

	#[test]
	fn buffered_chat() {
		for (name, providers) in BEDROCK_RESPONSES {
			let path = format!("response/bedrock/{name}.json");
			for provider in *providers {
				match *provider {
					BEDROCK_TO_MESSAGES => test_response(provider, &path, |i| {
						conversion::bedrock::from_messages::translate_response(&i, "input-model", None)
					}),
					BEDROCK_TO_COMPLETIONS => test_response(provider, &path, |i| {
						conversion::bedrock::from_completions::translate_response(&i, "input-model", None)
					}),
					BEDROCK_TO_RESPONSES => test_response(provider, &path, |i| {
						conversion::bedrock::from_responses::translate_response(&i, "input-model", None, None)
					}),
					other => panic!("unsupported provider in BEDROCK_RESPONSES: {other}"),
				}
			}
		}

		for (name, providers) in ANTHROPIC_RESPONSES {
			let path = format!("response/anthropic/{name}.json");
			for provider in *providers {
				match *provider {
					MESSAGES_TO_MESSAGES => test_response(provider, &path, |i| {
						serde_json::from_slice::<types::messages::Response>(&i)
							.map(|e| Box::new(e) as Box<dyn ResponseType>)
							.map_err(AIError::ResponseParsing)
					}),
					MESSAGES_TO_COMPLETIONS => test_response(provider, &path, |i| {
						conversion::messages::from_completions::translate_response(&i)
					}),
					MESSAGES_TO_RESPONSES => test_response(provider, &path, |i| {
						conversion::messages::from_responses::translate_response(&i, None)
					}),
					MESSAGES_TO_DETECT => test_response(provider, &path, |bytes| {
						Ok(Box::new(
							serde_json::from_slice::<types::detect::Response>(&bytes)
								.unwrap_or_else(|_| types::detect::Response::new_raw(bytes)),
						))
					}),
					other => panic!("unsupported provider in ANTHROPIC_RESPONSES: {other}"),
				}
			}
		}

		for (name, providers) in COMPLETIONS_RESPONSES {
			let path = format!("response/completions/{name}.json");
			for provider in *providers {
				match *provider {
					COMPLETIONS_TO_COMPLETIONS => test_response(provider, &path, |i| {
						serde_json::from_slice::<types::completions::Response>(&i)
							.map(|e| Box::new(e) as Box<dyn ResponseType>)
							.map_err(AIError::ResponseParsing)
					}),
					COMPLETIONS_TO_MESSAGES => test_response(provider, &path, |i| {
						conversion::completions::from_messages::translate_response(&i, "input-model")
					}),
					COMPLETIONS_TO_RESPONSES => test_response(provider, &path, |i| {
						conversion::openai_compat::to_responses::translate_response(&i, "input-model", None)
					}),
					COMPLETIONS_TO_DETECT => test_response(provider, &path, |bytes| {
						Ok(Box::new(
							serde_json::from_slice::<types::detect::Response>(&bytes)
								.unwrap_or_else(|_| types::detect::Response::new_raw(bytes)),
						))
					}),
					other => panic!("unsupported provider in COMPLETIONS_RESPONSES: {other}"),
				}
			}
		}

		for (name, providers) in RESPONSES_RESPONSES {
			let path = format!("response/responses/{name}.json");
			for provider in *providers {
				match *provider {
					RESPONSES_TO_RESPONSES => test_response(provider, &path, |bytes| {
						serde_json::from_slice::<types::responses::Response>(&bytes)
							.map(|response| Box::new(response) as Box<dyn ResponseType>)
							.map_err(AIError::ResponseParsing)
					}),
					RESPONSES_TO_DETECT => test_response(provider, &path, |bytes| {
						Ok(Box::new(
							serde_json::from_slice::<types::detect::Response>(&bytes)
								.unwrap_or_else(|_| types::detect::Response::new_raw(bytes)),
						))
					}),
					RESPONSES_TO_MESSAGES => test_response(provider, &path, |i| {
						conversion::responses::from_messages::translate_response(&i)
					}),
					RESPONSES_TO_COMPLETIONS => test_response(provider, &path, |i| {
						conversion::responses::from_completions::translate_response(&i)
					}),
					other => panic!("unsupported provider in RESPONSES_RESPONSES: {other}"),
				}
			}
		}

		for (provider, names) in GENERATE_CONTENT_REPLIES {
			for name in *names {
				let path = format!("response/{provider}/{name}.json");
				test_response(GENERATE_CONTENT, &path, |i| match *provider {
					"anthropic" => conversion::messages::from_generate_content::translate_response(&i),
					"completions" => {
						conversion::completions::from_generate_content::translate_response(&i, "input-model")
					},
					"responses" => conversion::responses::from_generate_content::translate_response(&i),
					"bedrock" => {
						conversion::bedrock::from_generate_content::translate_response(&i, "input-model", None)
					},
					other => panic!("unsupported provider in GENERATE_CONTENT_REPLIES: {other}"),
				});
			}
		}

		for name in VERTEX_GEMINI_RESPONSES {
			let path = format!("response/vertex-gemini/{name}.json");
			test_response(VERTEX_GEMINI_TO_COMPLETIONS, &path, |i| {
				conversion::generate_content::to_completions::translate_response(&i)
			});
			test_response(VERTEX_GEMINI_TO_MESSAGES, &path, |i| {
				conversion::generate_content::to_messages::translate_response(&i)
			});
			test_response(VERTEX_GEMINI_TO_RESPONSES, &path, |i| {
				conversion::generate_content::to_responses::translate_response(&i, None)
			});
			// The same responses served to a native Gemini client: body untouched, usage extracted.
			test_response(GEMINI_NATIVE, &path, |i| {
				serde_json::from_slice::<types::generate_content::Response>(&i)
					.map(|e| Box::new(e) as Box<dyn ResponseType>)
					.map_err(AIError::ResponseParsing)
			});
		}
	}

	/// Parse + render must lose nothing on the native Gemini path. JSON key order is not preserved
	/// (typed fields serialize in declaration order, then the `rest` flattens), so the assertion is
	/// deep value equality plus byte-stability from the second pass onwards.
	#[test]
	fn gemini_response_passthrough_is_lossless() {
		for name in ["basic", "tool", "reasoning"] {
			let relative = format!("response/vertex-gemini/{name}.json");
			let input = fs::read_to_string(fixture_path(&relative)).expect("failed to read input file");
			let expected: Value = serde_json::from_str(&input).expect("failed to parse input JSON");

			let parsed: types::generate_content::Response =
				serde_json::from_str(&input).expect("failed to parse");
			let rendered = ResponseType::serialize(&parsed).expect("failed to render");
			let round_tripped: Value = serde_json::from_slice(&rendered).expect("rendered JSON");
			assert_eq!(round_tripped, expected, "{name}: passthrough lost content");
		}
	}

	/// The one documented exception to response fidelity: an empty `candidates` array is dropped,
	/// which is what Google's own proto3 JSON encoder does with empty repeated fields (real blocked
	/// responses omit the key entirely). Every other field of a blocked response survives.
	#[test]
	fn gemini_response_omits_empty_candidates_array() {
		let input = fs::read_to_string(fixture_path("response/vertex-gemini/blocked.json"))
			.expect("failed to read input file");
		let mut expected: Value = serde_json::from_str(&input).expect("failed to parse input JSON");
		assert_eq!(expected["candidates"], json!([]));
		expected
			.as_object_mut()
			.expect("object")
			.shift_remove("candidates");

		let parsed: types::generate_content::Response =
			serde_json::from_str(&input).expect("failed to parse");
		let rendered = ResponseType::serialize(&parsed).expect("failed to render");
		let round_tripped: Value = serde_json::from_slice(&rendered).expect("rendered JSON");
		assert_eq!(round_tripped, expected);
	}

	#[test]
	fn embeddings() {
		let vertex = vertex::Provider {
			model_override: None,
			region: Some(strng::new("global")),
			project_id: strng::new("test-project-123"),
		};
		for (path, provider) in EMBEDDING_RESPONSES {
			match *provider {
				BEDROCK_TITAN | BEDROCK_COHERE | BEDROCK_COHERE_V4 | BEDROCK_NOVA => {
					let model = match *provider {
						BEDROCK_TITAN => "amazon.titan-embed-text-v2:0",
						BEDROCK_COHERE => "cohere.embed-english-v3",
						BEDROCK_COHERE_V4 => "cohere.embed-v4:0",
						_ => "amazon.nova-2-multimodal-embeddings-v1:0",
					};
					test_response(provider, path, |i| {
						conversion::bedrock::from_embeddings::translate_response(
							&i,
							&http::HeaderMap::new(),
							model,
						)
					});
				},
				VERTEX => test_response(provider, path, |i| {
					conversion::vertex::from_embeddings::translate_response(&i, &vertex, "text-embedding-004")
				}),
				VERTEX_EMBED_CONTENT => test_response(provider, path, |i| {
					conversion::vertex::from_embeddings::translate_response(&i, &vertex, "gemini-embedding-2")
				}),
				COPILOT => test_response(provider, path, |i| {
					conversion::copilot::from_embeddings::translate_response(&i, "text-embedding-3-small")
				}),
				OPENAI => test_response(provider, path, |i| {
					serde_json::from_slice::<types::embeddings::Response>(&i)
						.map(|e| Box::new(e) as Box<dyn ResponseType>)
						.map_err(AIError::ResponseParsing)
				}),
				other => panic!("unsupported provider in EMBEDDING_RESPONSES: {other}"),
			}
		}
	}

	#[test]
	fn rerank() {
		for (path, provider) in RERANK_RESPONSES {
			match *provider {
				BEDROCK => test_response(provider, path, |i| {
					conversion::bedrock::from_rerank::translate_response(&i)
				}),
				VERTEX => test_response(provider, path, |i| {
					conversion::vertex::from_rerank::translate_response(&i)
				}),
				COHERE => test_response(provider, path, |i| {
					types::rerank::parse_response_lenient(&i)
						.map(|e| Box::new(e) as Box<dyn ResponseType>)
						.map_err(AIError::ResponseParsing)
				}),
				other => panic!("unsupported provider in RERANK_RESPONSES: {other}"),
			}
		}
	}

	#[test]
	fn decisions() {
		let parse = |bytes: &[u8]| {
			serde_json::from_slice::<types::decisions::Response>(bytes)
				.map(|r| Box::new(r) as Box<dyn ResponseType>)
				.map_err(AIError::ResponseParsing)
		};
		test_response(OPENAI, "response/openai/decisions.json", |i| parse(&i));
		let req: types::decisions::Request =
			serde_json::from_slice(&fs::read(fixture_path("requests/decisions/full.json")).unwrap())
				.unwrap();
		let (_, state) = conversion::gemini::from_decisions::translate(&req).unwrap();
		test_response(OPENAI, "response/gemini/decisions.json", |i| {
			parse(&conversion::gemini::from_decisions::translate_response(
				&i, &state,
			)?)
		});
		let (_, state) = conversion::systemone::from_decisions::translate(&req).unwrap();
		test_response(SYSTEMONE, "response/systemone/decisions.json", |i| {
			parse(&conversion::systemone::from_decisions::translate_response(
				&i, &state,
			)?)
		});
	}

	#[test]
	fn systemone() {
		let req: types::systemone::Request =
			serde_json::from_slice(&fs::read(fixture_path("requests/systemone/full.json")).unwrap())
				.unwrap();
		let (_, state) = conversion::gemini::from_systemone::translate(&req).unwrap();
		test_response(SYSTEMONE, "response/gemini/systemone.json", |i| {
			let body = conversion::gemini::from_systemone::translate_response(&i, &state)?;
			serde_json::from_slice::<types::systemone::Response>(&body)
				.map(|r| Box::new(r) as Box<dyn ResponseType>)
				.map_err(AIError::ResponseParsing)
		});
		let (_, state) = conversion::systemone::from_systemone::translate(&req).unwrap();
		for path in [
			"response/openai/systemone.json",
			"response/openai/systemone_refusal.json",
		] {
			test_response(OPENAI, path, |i| {
				let body = conversion::systemone::from_systemone::translate_response(&i, &state)?;
				serde_json::from_slice::<types::systemone::Response>(&body)
					.map(|r| Box::new(r) as Box<dyn ResponseType>)
					.map_err(AIError::ResponseParsing)
			});
		}
	}

	#[test]
	fn gemini_decisions_typed_values() {
		let req = serde_json::from_slice(
			&fs::read(fixture_path("requests/decisions/typed_values.json")).unwrap(),
		)
		.unwrap();
		let (_, state) = conversion::gemini::from_decisions::translate(&req).unwrap();
		test_response(OPENAI, "response/gemini/typed_values.json", |i| {
			let body = conversion::gemini::from_decisions::translate_response(&i, &state)?;
			serde_json::from_slice::<types::decisions::Response>(&body)
				.map(|r| Box::new(r) as Box<dyn ResponseType>)
				.map_err(AIError::ResponseParsing)
		});
	}

	#[test]
	fn detect_buffered() {
		for (path, provider) in DETECT_RESPONSES {
			test_response(provider, path, |bytes| {
				Ok(Box::new(
					serde_json::from_slice::<types::detect::Response>(&bytes)
						.unwrap_or_else(|_| types::detect::Response::new_raw(bytes)),
				))
			});
		}
	}

	#[test]
	fn count_tokens() {
		let relative_path = "response/anthropic/count_tokens.json";
		let input_path = fixture_path(relative_path);
		let bytes = Bytes::from(
			fs::read(&input_path).unwrap_or_else(|e| panic!("failed to read count-tokens response: {e}")),
		);
		let provider_value: Value = serde_json::from_slice(&bytes).unwrap();
		let (returned_bytes, token_count) =
			types::count_tokens::Response::translate_response(bytes.clone()).unwrap();
		assert_eq!(returned_bytes, bytes);
		let response: types::count_tokens::Response = serde_json::from_slice(&returned_bytes).unwrap();
		let (snapshot_path, snapshot_name) = snapshot_path_and_name(relative_path, ANTHROPIC);

		insta::with_settings!({
			info => &provider_value,
			description => input_path.to_string_lossy().to_string(),
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => snapshot_path,
		}, {
			insta::assert_json_snapshot!(snapshot_name, json!({
				"input_tokens": response.input_tokens,
				"token_count": token_count,
			}));
		});
	}

	#[tokio::test]
	async fn streaming() {
		for (route, path) in stream_cases() {
			test_streaming(route, &path, |response, reporter| {
				translate_stream(route, response, reporter)
			})
			.await;
		}
	}

	/// Properties every stream route keeps, checked over the same fixtures as the goldens.
	mod stream_properties {
		use super::*;

		/// How far either side of an event's end the tests cut: into the blank line, the event's last
		/// line and the start of the next event.
		const NEAR: isize = 4;

		/// A provider's stream arrives in whatever pieces the network makes, so the client must receive
		/// the same thing however it was split.
		#[test]
		fn a_stream_reads_the_same_split_near_each_event_end() {
			for (route, path) in stream_cases() {
				let input = fixture(&path);
				let whole = run(route, vec![input.clone()]);
				let ends = event_ends(&path, &input);
				for shift in -NEAR..=NEAR {
					let cuts = ends
						.iter()
						.map(|end| end.saturating_add_signed(shift).min(input.len()));
					assert_eq!(
						run(route, split_at(&input, cuts)),
						whole,
						"{route} {path} split {shift:+} from each event end"
					);
				}
			}
		}

		/// One byte at a time puts a piece boundary at every offset, the hardest split a provider's
		/// stream can arrive in.
		#[test]
		fn a_stream_reads_the_same_one_byte_at_a_time() {
			for (route, path) in stream_cases() {
				let input = fixture(&path);
				let whole = run(route, vec![input.clone()]);
				let bytes = (0..input.len()).map(|i| input.slice(i..i + 1)).collect();
				assert_eq!(run(route, bytes), whole, "{route} {path}");
			}
		}

		/// A provider stream cut off before it finishes, cleanly between events or mid-event, still
		/// sends the client only whole events.
		#[test]
		fn a_stream_cut_off_sends_only_whole_client_events() {
			for (route, path) in stream_cases()
				.into_iter()
				.filter(|(route, _)| translates(route))
			{
				let input = fixture(&path);
				let cuts: std::collections::BTreeSet<usize> = event_ends(&path, &input)
					.into_iter()
					.flat_map(|end| (-NEAR..=NEAR).map(move |shift| end.saturating_add_signed(shift)))
					.filter(|&cut| cut <= input.len())
					.collect();
				for cut in cuts {
					let output = run(route, vec![input.slice(..cut)]);
					let problems = malformed_events(&output.sent);
					assert!(
						problems.is_empty(),
						"{route} {path} cut at {cut}: {problems:?}"
					);
				}
			}
		}

		/// Routes that write a different format than the provider's, so they make every client event.
		fn translates(route: &str) -> bool {
			!route.ends_with("-detect")
				&& ![
					COMPLETIONS_TO_COMPLETIONS,
					MESSAGES_TO_MESSAGES,
					RESPONSES_TO_RESPONSES,
				]
				.contains(&route)
		}

		fn fixture(path: &str) -> Bytes {
			Bytes::from(fs::read(fixture_path(path)).unwrap_or_else(|e| panic!("{path}: {e}")))
		}

		/// Where each event in a fixture ends: after its blank line in SSE, or after each whole frame in
		/// Bedrock's binary event stream.
		fn event_ends(path: &str, input: &[u8]) -> Vec<usize> {
			if !path.ends_with(".bin") {
				return sse_event_ends(input);
			}
			let mut ends = Vec::new();
			let mut at = 0;
			while let Some(prefix) = input.get(at..at + 4) {
				let next = at + u32::from_be_bytes(prefix.try_into().unwrap()) as usize;
				if next > input.len() {
					break;
				}
				ends.push(next);
				at = next;
			}
			ends
		}

		/// The input split at each offset, in order, including empty pieces.
		fn split_at(input: &Bytes, cuts: impl Iterator<Item = usize>) -> Vec<Bytes> {
			let mut offsets: Vec<usize> = cuts.collect();
			offsets.extend([0, input.len()]);
			offsets.sort_unstable();
			offsets
				.windows(2)
				.map(|pair| input.slice(pair[0]..pair[1]))
				.collect()
		}

		/// A stream's output with generated ids and timestamps replaced, so runs compare equal. Token
		/// times are measured, so only whether a first token was timed and how many gaps followed count.
		#[derive(Debug, PartialEq)]
		struct Output {
			sent: String,
			error: Option<String>,
			telemetry: String,
			first_token: bool,
			token_gaps: u64,
		}

		fn run(route: &'static str, chunks: Vec<Bytes>) -> Output {
			thread_local! {
				static RUNTIME: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
					.enable_all()
					.build()
					.unwrap();
			}
			let output = RUNTIME.with(|runtime| {
				runtime.block_on(run_stream(chunks, |response, reporter| {
					translate_stream(route, response, reporter)
				}))
			});
			Output {
				sent: normalized(&String::from_utf8_lossy(&output.sent)),
				error: output.error,
				telemetry: normalized(&serde_json::to_string_pretty(&output.llm_response).unwrap()),
				first_token: output.llm_response.first_token.is_some(),
				token_gaps: output
					.llm_response
					.inter_chunk_latencies
					.iter()
					.map(|(count, _)| count)
					.sum(),
			}
		}

		fn normalized(text: &str) -> String {
			static FILTERS: std::sync::LazyLock<Vec<(regex::Regex, &str)>> =
				std::sync::LazyLock::new(|| {
					STREAM_FILTERS
						.iter()
						.map(|(pattern, replacement)| (regex::Regex::new(pattern).unwrap(), *replacement))
						.collect()
				});
			FILTERS
				.iter()
				.fold(text.to_string(), |text, (pattern, replacement)| {
					pattern.replace_all(&text, *replacement).into_owned()
				})
		}

		/// Client SSE events that are cut off or carry data that is neither JSON nor `[DONE]`.
		fn malformed_events(body: &str) -> Vec<String> {
			let mut problems = Vec::new();
			if !body.is_empty() && !body.ends_with("\n\n") {
				problems.push(format!(
					"body ends mid-event: {:?}",
					&body[body.len().saturating_sub(80)..]
				));
			}
			for event in body.split_terminator("\n\n") {
				let data: Vec<&str> = event
					.lines()
					.filter_map(|line| line.strip_prefix("data:"))
					.map(str::trim_start)
					.collect();
				let data = data.join("\n");
				if data != "[DONE]" && serde_json::from_str::<Value>(&data).is_err() {
					problems.push(format!("event data is not JSON: {event:?}"));
				}
			}
			problems
		}
	}

	/// What a client receives when its provider stops sending half way through, without finishing:
	/// the behaviour a new stream translation has to keep or change on purpose.
	const STOPPED_STREAMS: &[(&str, &str)] = &[
		(
			MESSAGES_TO_COMPLETIONS,
			"response/anthropic/stream_tool.json",
		),
		(MESSAGES_TO_RESPONSES, "response/anthropic/stream_tool.json"),
		(
			COMPLETIONS_TO_MESSAGES,
			"response/completions/stream_tool_empty_content.json",
		),
		(
			COMPLETIONS_TO_RESPONSES,
			"response/completions/stream_tool_empty_content.json",
		),
		(RESPONSES_TO_MESSAGES, "response/responses/stream.json"),
		(RESPONSES_TO_COMPLETIONS, "response/responses/stream.json"),
		(
			VERTEX_GEMINI_TO_COMPLETIONS,
			"response/vertex-gemini/stream_thinking_tools.json",
		),
	];

	#[tokio::test]
	async fn stopped_streaming() {
		for (route, path) in STOPPED_STREAMS {
			let input = Bytes::from(fs::read(fixture_path(path)).unwrap());
			let ends = sse_event_ends(&input);
			assert!(ends.len() > 2, "{path}: too few events to stop half way");
			let stopped = input.slice(..ends[ends.len() / 2]);
			let output = run_stream(vec![stopped], |response, reporter| {
				translate_stream(route, response, reporter)
			})
			.await;
			let mut report = stream_report(&output.sent, &output.llm_response);
			if let Some(error) = output.error {
				report.push_str(&format!("\n\nbody error: {error}"));
			}
			let (snapshot_path, snapshot_name) = snapshot_path_and_name(path, route);
			insta::with_settings!({
				description => format!("{path}, stopped after {} of {} events", ends.len() / 2, ends.len()),
				omit_expression => true,
				prepend_module_to_snapshot => false,
				snapshot_path => snapshot_path,
				filters => STREAM_FILTERS.to_vec(),
			}, {
				insta::assert_snapshot!(format!("{snapshot_name}-stopped-streaming"), report);
			});
		}
	}

	/// Telemetry describes the provider's reply, not the client's format, so every route should log
	/// the same for a fixture. The snapshot lists each field that still differs. Detect records less
	/// than a translation, so a field it leaves out is not counted.
	#[tokio::test]
	async fn stream_telemetry_differences_between_routes() {
		let mut routes_by_fixture: std::collections::BTreeMap<String, Vec<&str>> = Default::default();
		for (route, path) in stream_cases() {
			routes_by_fixture.entry(path).or_default().push(route);
		}
		let mut report = String::new();
		for (path, routes) in routes_by_fixture
			.into_iter()
			.filter(|(_, routes)| routes.len() > 1)
		{
			let input = Bytes::from(fs::read(fixture_path(&path)).unwrap());
			let mut telemetry = Vec::new();
			for route in routes {
				let output = run_stream(vec![input.clone()], |response, reporter| {
					translate_stream(route, response, reporter)
				})
				.await;
				let mut fields = std::collections::BTreeMap::new();
				telemetry_fields(
					String::new(),
					serde_json::to_value(&output.llm_response).unwrap(),
					&mut fields,
				);
				telemetry.push((route, fields));
			}
			let names: std::collections::BTreeSet<&String> = telemetry
				.iter()
				.flat_map(|(_, fields)| fields.keys())
				.collect();
			let mut differences = Vec::new();
			for name in names {
				let mut values: Vec<(String, Vec<&str>)> = Vec::new();
				for (route, fields) in &telemetry {
					let value = match fields.get(name) {
						Some(value) => value.clone(),
						None if route.ends_with("-detect") => continue,
						None => "-".to_string(),
					};
					match values.iter_mut().find(|(seen, _)| *seen == value) {
						Some((_, routes)) => routes.push(route),
						None => values.push((value, vec![route])),
					}
				}
				if values.len() > 1 {
					let values: Vec<String> = values
						.iter()
						.map(|(value, routes)| format!("{value} ({})", routes.join(", ")))
						.collect();
					differences.push(format!("  {name}: {}", values.join(" | ")));
				}
			}
			if !differences.is_empty() {
				report.push_str(&format!("{path}\n{}\n\n", differences.join("\n")));
			}
		}
		insta::with_settings!({
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => "tests/response",
			filters => STREAM_FILTERS.to_vec(),
		}, {
			insta::assert_snapshot!("stream-telemetry-differences-between-routes", report);
		});
	}

	/// Each leaf of the telemetry by its path, such as `output_messages[0].finish_reason`, with long
	/// text shortened so the report stays readable.
	fn telemetry_fields(
		path: String,
		value: Value,
		fields: &mut std::collections::BTreeMap<String, String>,
	) {
		let join = |key: &str| {
			if path.is_empty() {
				key.to_string()
			} else {
				format!("{path}.{key}")
			}
		};
		match value {
			Value::Null => {},
			Value::Object(map) => {
				for (key, value) in map {
					telemetry_fields(join(&key), value, fields);
				}
			},
			Value::Array(items) => {
				for (index, value) in items.into_iter().enumerate() {
					telemetry_fields(format!("{path}[{index}]"), value, fields);
				}
			},
			Value::String(text) if text.chars().count() > 40 => {
				let start: String = text.chars().take(40).collect();
				fields.insert(path, format!("{start:?}…"));
			},
			leaf => {
				fields.insert(path, leaf.to_string());
			},
		}
	}

	/// Offsets just past each event of an SSE stream, which ends each event with a blank line.
	fn sse_event_ends(input: &[u8]) -> Vec<usize> {
		(0..input.len())
			.filter_map(|index| {
				let rest = &input[index..];
				[&b"\r\n\r\n"[..], b"\n\n"]
					.into_iter()
					.find(|ending| rest.starts_with(ending))
					.map(|ending| index + ending.len())
			})
			.collect()
	}

	/// Every provider stream fixture with each route it is registered for.
	fn stream_cases() -> Vec<(&'static str, String)> {
		let mut cases = Vec::new();
		for (name, routes) in BEDROCK_STREAM_RESPONSES {
			cases.extend(
				routes
					.iter()
					.map(|route| (*route, format!("response/bedrock/{name}.bin"))),
			);
		}
		for (name, routes) in ANTHROPIC_STREAM_RESPONSES {
			cases.extend(
				routes
					.iter()
					.map(|route| (*route, format!("response/anthropic/{name}.json"))),
			);
		}
		for (name, routes) in COMPLETIONS_STREAM_RESPONSES {
			cases.extend(
				routes
					.iter()
					.map(|route| (*route, format!("response/completions/{name}.json"))),
			);
		}
		for name in VERTEX_GEMINI_STREAM_RESPONSES {
			cases.push((
				VERTEX_GEMINI_TO_COMPLETIONS,
				format!("response/vertex-gemini/{name}.json"),
			));
		}
		for (name, routes) in RESPONSES_STREAM_RESPONSES {
			cases.extend(
				routes
					.iter()
					.map(|route| (*route, format!("response/responses/{name}.json"))),
			);
		}
		for (path, route) in DETECT_RESPONSES {
			cases.push((*route, path.to_string()));
		}
		cases
	}

	/// The gateway's stream handling for `route`: provider format, then client format.
	fn translate_stream(
		route: &str,
		response: http::Response<agent_http::Body>,
		reporter: StreamingUsageGuard,
	) -> http::Response<agent_http::Body> {
		const BUFFER_LIMIT: usize = 1024 * 1024;
		const LOG_CONTENT: LogContentFields = LogContentFields {
			completion: true,
			tool_calls: true,
		};
		let message_id = conversion::bedrock::message_id(&response);
		match route {
			BEDROCK_TO_COMPLETIONS => response.map(|body| {
				conversion::bedrock::from_completions::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					"input-model",
					&message_id,
					LOG_CONTENT,
					None,
				)
			}),
			BEDROCK_TO_MESSAGES => response.map(|body| {
				conversion::bedrock::from_messages::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					"input-model",
					LOG_CONTENT,
					None,
				)
			}),
			BEDROCK_TO_RESPONSES => response.map(|body| {
				conversion::bedrock::from_responses::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					"input-model",
					LOG_CONTENT,
					None,
					None,
				)
			}),
			BEDROCK_TO_DETECT => types::detect::passthrough_aws_stream(reporter, response),
			MESSAGES_TO_MESSAGES => response.map(|body| {
				conversion::messages::passthrough_stream(body, BUFFER_LIMIT, reporter, LOG_CONTENT)
			}),
			MESSAGES_TO_COMPLETIONS => response.map(|body| {
				conversion::messages::from_completions::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
				)
			}),
			MESSAGES_TO_RESPONSES => response.map(|body| {
				conversion::messages::from_responses::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
					None,
				)
			}),
			COMPLETIONS_TO_COMPLETIONS => {
				conversion::completions::passthrough_stream(reporter, LOG_CONTENT, response)
			},
			COMPLETIONS_TO_MESSAGES => response.map(|body| {
				conversion::completions::from_messages::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
				)
			}),
			COMPLETIONS_TO_RESPONSES => response.map(|body| {
				conversion::openai_compat::to_responses::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
					None,
				)
			}),
			VERTEX_GEMINI_TO_COMPLETIONS => response.map(|body| {
				conversion::generate_content::to_completions::translate_stream(
					body,
					BUFFER_LIMIT,
					"input-model",
					reporter,
					LOG_CONTENT,
				)
			}),
			RESPONSES_TO_RESPONSES => response.map(|body| {
				conversion::responses::passthrough_stream(body, BUFFER_LIMIT, reporter, LOG_CONTENT)
			}),
			RESPONSES_TO_MESSAGES => response.map(|body| {
				conversion::responses::from_messages::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
				)
			}),
			RESPONSES_TO_COMPLETIONS => response.map(|body| {
				conversion::responses::from_completions::translate_stream(
					body,
					BUFFER_LIMIT,
					reporter,
					LOG_CONTENT,
				)
			}),
			MESSAGES_TO_DETECT | COMPLETIONS_TO_DETECT | RESPONSES_TO_DETECT => {
				types::detect::passthrough_stream(reporter, response)
			},
			other => panic!("no stream translation for route {other}"),
		}
	}

	async fn translate_to_responses(body: String) -> (Vec<Value>, LLMResponse) {
		let output = run_stream(vec![Bytes::from(body)], |response, log| {
			response.map(|body| {
				conversion::openai_compat::to_responses::translate_stream(
					body,
					1024,
					log,
					LogContentFields::default(),
					None,
				)
			})
		})
		.await;
		assert!(output.error.is_none());
		(sse_events(&output.sent), output.llm_response)
	}

	fn sse_events(sent: &[u8]) -> Vec<Value> {
		std::str::from_utf8(sent)
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.map(|data| serde_json::from_str(data).unwrap())
			.collect()
	}

	fn event_types(events: &[Value]) -> Vec<&str> {
		events.iter().map(|e| e["type"].as_str().unwrap()).collect()
	}

	const FINISH_CHUNK: &str = r#"data: {"id":"c","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}

data: [DONE]

"#;

	#[tokio::test]
	async fn completions_to_responses_stream_fails_once_held_text_passes_the_buffer_limit() {
		let delta = json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": {"content": "x".repeat(100)}}]});
		let stream = |deltas: usize| format!("data: {delta}\n\n").repeat(deltas) + FINISH_CHUNK;

		let (events, logged) = translate_to_responses(stream(5)).await;
		let done = events.last().unwrap();
		assert_eq!(done["type"], "response.completed");
		assert_eq!(
			done["response"]["output"][0]["content"][0]["text"],
			"x".repeat(500)
		);
		assert_eq!(logged.total_tokens, Some(2));

		let (events, logged) = translate_to_responses(stream(6)).await;
		let failed = events.last().unwrap();
		assert_eq!(failed["type"], "response.failed");
		assert_eq!(failed["response"]["output"], json!([]));
		assert_eq!(logged.total_tokens, Some(2));

		// Usage that arrives before the failure, or on the chunk that causes it, still counts.
		let usage = json!({"id": "c", "model": "m", "choices": [], "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 19}});
		let mut overflowing = delta.clone();
		overflowing["usage"] = usage["usage"].clone();
		for body in [
			format!("data: {usage}\n\n") + &format!("data: {delta}\n\n").repeat(6),
			format!("data: {delta}\n\n").repeat(5) + &format!("data: {overflowing}\n\n"),
		] {
			let (events, logged) = translate_to_responses(body + "data: [DONE]\n\n").await;
			assert_eq!(events.last().unwrap()["type"], "response.failed");
			assert_eq!(logged.total_tokens, Some(19));
		}
	}

	/// Some providers report cache reads under Anthropic's name; the client and the log both count them.
	#[tokio::test]
	async fn completions_to_responses_stream_counts_cache_reads_under_anthropics_name() {
		let finish = json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
		"usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12, "cache_read_input_tokens": 4}});
		let (events, logged) =
			translate_to_responses(format!("data: {finish}\n\ndata: [DONE]\n\n")).await;
		assert_eq!(
			events.last().unwrap()["response"]["usage"]["input_tokens_details"]["cached_tokens"],
			4
		);
		assert_eq!(logged.cached_input_tokens, Some(4));
	}

	#[tokio::test]
	async fn completions_to_responses_stream_holds_a_repeated_tool_name_once() {
		let name = "f".repeat(400);
		let delta = json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": {"tool_calls": [
			{"index": 0, "id": "call_1", "function": {"name": name, "arguments": "{}"}}
		]}}]});
		let (events, _) =
			translate_to_responses(format!("data: {delta}\n\n").repeat(3) + FINISH_CHUNK).await;
		let done = events.last().unwrap();
		assert_eq!(done["type"], "response.completed");
		assert_eq!(done["response"]["output"][0]["name"], name);
	}

	/// Nothing reaches the client after the response ends, though usage the provider still sends counts.
	#[tokio::test]
	async fn completions_to_responses_stream_sends_nothing_after_the_response_ends() {
		let text = |text: String| json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": {"content": text}}]});
		let usage = json!({"id": "c", "model": "m", "choices": [],
		"usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 19}});
		let finish = FINISH_CHUNK.strip_suffix("data: [DONE]\n\n").unwrap();
		let body = format!(
			"data: {}\n\n{finish}data: {}\n\ndata: {}\n\ndata: {usage}\n\ndata: [DONE]\n\n",
			text("a".to_owned()),
			text("b".repeat(600)),
			text("b".repeat(600))
		);
		let (events, logged) = translate_to_responses(body).await;
		assert_eq!(
			event_types(&events),
			[
				"response.created",
				"response.in_progress",
				"response.output_item.added",
				"response.content_part.added",
				"response.output_text.delta",
				"response.output_text.done",
				"response.content_part.done",
				"response.output_item.done",
				"response.completed",
			]
		);
		assert_eq!(logged.total_tokens, Some(19));
	}

	#[rstest::rstest]
	#[case::fits(1168, "response.completed")]
	#[case::overflow(1167, "response.failed")]
	#[tokio::test]
	async fn bedrock_to_responses_stream_limits_held_text(
		#[case] limit: usize,
		#[case] terminal: &str,
	) {
		// The fixture's text is 656 bytes in all, and its content part counts as `HELD_ITEM_BYTES` more.
		let input = fs::read(fixture_path("response/bedrock/basic.bin")).unwrap();
		let (events, logged) = bedrock_to_responses(input, limit, None).await;
		assert_eq!(events.last().unwrap()["type"], terminal);
		assert_eq!(logged.total_tokens, Some(1657));
	}

	#[tokio::test]
	async fn bedrock_to_responses_stream_counts_restored_tool_names_toward_the_buffer_limit() {
		let original_name = "f".repeat(400);
		let mut tool_names = conversion::bedrock::BedrockToolNameMap::default();
		let bedrock_name = tool_names.register(&original_name);
		let mut input = bedrock_event("messageStart", json!({"role": "assistant"}));
		for index in 0..3 {
			input.extend(bedrock_event(
				"contentBlockStart",
				json!({"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": format!("t{index}"), "name": bedrock_name}}}),
			));
			input.extend(bedrock_event(
				"contentBlockDelta",
				json!({"contentBlockIndex": index, "delta": {"toolUse": {"input": "{}"}}}),
			));
			input.extend(bedrock_event(
				"contentBlockStop",
				json!({"contentBlockIndex": index}),
			));
		}
		input.extend(bedrock_event(
			"messageStop",
			json!({"stopReason": "tool_use"}),
		));
		input.extend(bedrock_event(
			"metadata",
			json!({"usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}, "metrics": {"latencyMs": 1}}),
		));

		// Two restored names fit, but the third exceeds the allowance.
		let limit = 3 * conversion::HELD_ITEM_BYTES + 2 * original_name.len() + 6;
		let (events, _) = bedrock_to_responses(input, limit, Some(tool_names)).await;
		assert_eq!(events.last().unwrap()["type"], "response.failed");
	}

	#[rstest::rstest]
	#[case::signed(vec![json!({"text":"x".repeat(300)}), json!({"signature":"sig"})])]
	#[case::redacted(vec![json!({"redactedContent":"YWFh".repeat(125)})])]
	#[tokio::test]
	async fn bedrock_responses_count_completed_reasoning_and_end_once(
		#[case] deltas: Vec<Value>,
		#[values((1024, "response.failed"), (2048, "response.completed"))] (limit, terminal): (
			usize,
			&str,
		),
	) {
		let metadata = bedrock_event(
			"metadata",
			json!({"usage":{"inputTokens":1,"outputTokens":1,"totalTokens":2}}),
		);
		let mut input = bedrock_event("messageStart", json!({"role":"assistant"}));
		for delta in deltas {
			input.extend(bedrock_event(
				"contentBlockDelta",
				json!({"contentBlockIndex":0,"delta":{"reasoningContent":delta}}),
			));
		}
		input.extend(bedrock_event(
			"contentBlockStop",
			json!({"contentBlockIndex":0}),
		));
		input.extend(bedrock_event(
			"messageStop",
			json!({"stopReason":"end_turn"}),
		));
		input.extend(&metadata);
		input.extend(&metadata);
		let (events, logged) = bedrock_to_responses(input, limit, None).await;
		assert_eq!(events.last().unwrap()["type"], terminal);
		assert_eq!(
			event_types(&events)
				.into_iter()
				.filter(|ty| matches!(*ty, "response.failed" | "response.completed"))
				.count(),
			1
		);
		assert_eq!(logged.total_tokens, Some(2));
	}

	async fn bedrock_to_responses(
		input: Vec<u8>,
		limit: usize,
		tool_names: Option<conversion::bedrock::BedrockToolNameMap>,
	) -> (Vec<Value>, LLMResponse) {
		let output = run_stream(vec![Bytes::from(input)], |response, log| {
			response.map(|body| {
				conversion::bedrock::from_responses::translate_stream(
					body,
					limit,
					log,
					"input-model",
					LogContentFields::default(),
					tool_names,
					None,
				)
			})
		})
		.await;
		assert!(output.error.is_none());
		(sse_events(&output.sent), output.llm_response)
	}

	fn bedrock_event(event_type: &str, payload: Value) -> Vec<u8> {
		use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
		let message = Message::new(serde_json::to_vec(&payload).unwrap())
			.add_header(Header::new(
				":event-type",
				HeaderValue::String(event_type.to_string().into()),
			))
			.add_header(Header::new(
				":message-type",
				HeaderValue::String("event".to_string().into()),
			));
		let mut encoded = Vec::new();
		aws_smithy_eventstream::frame::write_message_to(&message, &mut encoded).unwrap();
		encoded
	}

	#[tokio::test]
	async fn completions_to_messages_stream_fails_once_unnamed_tool_arguments_pass_the_buffer_limit()
	{
		let chunk = |call: Value| {
			let chunk = json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": {"tool_calls": [call]}}]});
			format!("data: {chunk}\n\n")
		};
		let finish = r#"data: {"id":"c","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}

data: [DONE]

"#;
		let translate = |input: String, buffer_limit: usize| async move {
			let output = run_stream(vec![Bytes::from(input)], |response, log| {
				response.map(|body| {
					conversion::completions::from_messages::translate_stream(
						body,
						buffer_limit,
						log,
						LogContentFields::default(),
					)
				})
			})
			.await;
			let events = sse_events(&output.sent);
			let arguments: String = events
				.iter()
				.filter_map(|event| event["delta"]["partial_json"].as_str())
				.collect();
			(
				events.last().unwrap()["type"].clone(),
				arguments,
				output.llm_response.total_tokens,
			)
		};

		// One call whose arguments all arrive before its name.
		let arguments = json!({"text": "x".repeat(1178)}).to_string();
		let (first, rest) = arguments.split_at(400);
		let (second, third) = rest.split_at(400);
		let argument_chunk = |part: &str| chunk(json!({"index": 0, "function": {"arguments": part}}));
		let prefix = argument_chunk(first) + &argument_chunk(second);
		let last = argument_chunk(third);
		let name = chunk(json!({"index": 0, "id": "call_1", "function": {"name": "f"}}));
		let input = format!("{prefix}{last}{name}{finish}");
		assert_eq!(
			translate(input.clone(), 2048).await,
			(json!("message_stop"), arguments.clone(), Some(2))
		);
		assert_eq!(
			translate(input, 1024).await,
			(json!("error"), String::new(), Some(2))
		);

		// Usage that arrives before the failure, or on the chunk that causes it, still counts.
		let usage = json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 19});
		let early = json!({"id": "c", "model": "m", "choices": [], "usage": usage});
		let overflowing = json!({"id": "c", "model": "m", "usage": usage, "choices": [{"index": 0, "delta": {"tool_calls": [
				{"index": 0, "function": {"arguments": third}}
		]}}]});
		for input in [
			format!("data: {early}\n\n{prefix}{last}"),
			format!("{prefix}data: {overflowing}\n\n"),
		] {
			assert_eq!(
				translate(input + "data: [DONE]\n\n", 1024).await,
				(json!("error"), String::new(), Some(19))
			);
		}

		// Two calls that each fit but together do not.
		let input = [
			chunk(json!({"index": 0, "function": {"arguments": "x".repeat(600)}})),
			chunk(json!({"index": 1, "function": {"arguments": "y".repeat(600)}})),
			chunk(json!({"index": 0, "id": "call_1", "function": {"name": "f"}})),
			chunk(json!({"index": 1, "id": "call_2", "function": {"name": "g"}})),
			finish.to_string(),
		]
		.concat();
		assert_eq!(
			translate(input, 1024).await,
			(json!("error"), String::new(), Some(2))
		);
	}

	#[tokio::test]
	async fn messages_to_completions_stream_shortens_a_long_message_id_and_model() {
		let start = json!({"type": "message_start", "message": {
			"id": "i".repeat(1025), "type": "message", "role": "assistant", "model": "m".repeat(1025),
			"content": [], "usage": {"input_tokens": 1, "output_tokens": 1}
		}});
		let delta = json!({"type": "content_block_delta", "index": 0,
			"delta": {"type": "text_delta", "text": "a"}});
		let input = format!(
			"event: message_start\ndata: {start}\n\n{}{}",
			format!("event: content_block_delta\ndata: {delta}\n\n").repeat(2),
			"event: message_stop\ndata: {\"type\": \"message_stop\"}\n\n"
		);
		let output = run_stream(vec![Bytes::from(input)], |response, log| {
			response.map(|body| {
				conversion::messages::from_completions::translate_stream(
					body,
					1024 * 1024,
					log,
					LogContentFields::default(),
				)
			})
		})
		.await;
		assert_short_stream_labels(&output.sent);
		assert_eq!(
			output.llm_response.provider_model,
			Some("m".repeat(1025).into())
		);
		assert_eq!(
			output.llm_response.response_id,
			Some("i".repeat(1025).into())
		);
	}

	#[rstest::rstest]
	#[case::requested_model(None)]
	#[case::provider_model(Some("v".repeat(1025)))]
	#[tokio::test]
	async fn gemini_to_completions_stream_shortens_a_long_response_id_and_model(
		#[case] version: Option<String>,
	) {
		let id = "r".repeat(1025);
		let mut chunk = json!({
				"responseId": id,
				"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}, "finishReason": "STOP"}]
		});
		if let Some(version) = &version {
			chunk["modelVersion"] = json!(version);
		}
		let input = format!("data: {chunk}\n\n").repeat(2);
		let output = run_stream(vec![Bytes::from(input)], |response, log| {
			response.map(|body| {
				conversion::generate_content::to_completions::translate_stream(
					body,
					1024 * 1024,
					&"m".repeat(1025),
					log,
					LogContentFields::default(),
				)
			})
		})
		.await;
		assert_short_stream_labels(&output.sent);
		assert_eq!(output.llm_response.response_id, Some(id.into()));
		assert_eq!(output.llm_response.provider_model, version.map(Into::into));
	}

	#[tokio::test]
	async fn bedrock_to_completions_stream_shortens_a_long_message_id_and_model() {
		let mut input = bedrock_event("messageStart", json!({"role": "assistant"}));
		for _ in 0..2 {
			input.extend(bedrock_event(
				"contentBlockDelta",
				json!({"contentBlockIndex": 0, "delta": {"text": "a"}}),
			));
		}
		input.extend(bedrock_event(
			"messageStop",
			json!({"stopReason": "end_turn"}),
		));
		let output = run_stream(vec![Bytes::from(input)], |response, log| {
			response.map(|body| {
				conversion::bedrock::from_completions::translate_stream(
					body,
					1024 * 1024,
					log,
					&"m".repeat(1025),
					&"r".repeat(1025),
					LogContentFields::default(),
					None,
				)
			})
		})
		.await;
		assert_short_stream_labels(&output.sent);
	}

	/// Every chunk's id and model are at most 1024 bytes and the same as on the first chunk.
	fn assert_short_stream_labels(sent: &[u8]) {
		let chunks: Vec<Value> = std::str::from_utf8(sent)
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.collect();
		assert!(chunks.len() > 1, "{chunks:?}");
		for chunk in &chunks {
			assert!(chunk["id"].as_str().unwrap().len() <= 1024, "{chunk}");
			assert!(chunk["model"].as_str().unwrap().len() <= 1024, "{chunk}");
			assert_eq!(chunk["id"], chunks[0]["id"]);
			assert_eq!(chunk["model"], chunks[0]["model"]);
		}
	}

	#[tokio::test]
	async fn completions_stream_records_late_usage_without_reopening_messages() {
		let finish = json!({"id":"c","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}});
		let late = json!({"id":"c","model":"m","choices":[{"index":0,"delta":{"content":"late"}}]});
		let usage = json!({"id":"c","model":"m","choices":[],"usage":{
				"prompt_tokens":10,"completion_tokens":2,"total_tokens":14,"cache_read_input_tokens":4,
				"prompt_tokens_details":{"audio_tokens":3},"completion_tokens_details":{"audio_tokens":1}
		}});
		let body = Bytes::from(format!(
			"data: {finish}\n\ndata: {late}\n\ndata: {usage}\n\ndata: [DONE]\n\n"
		));
		for route in [
			COMPLETIONS_TO_MESSAGES,
			COMPLETIONS_TO_RESPONSES,
			COMPLETIONS_TO_COMPLETIONS,
		] {
			let output = run_stream(vec![body.clone()], |response, log| {
				translate_stream(route, response, log)
			})
			.await;
			assert!(output.error.is_none());
			if route == COMPLETIONS_TO_MESSAGES {
				let events: Vec<_> = std::str::from_utf8(&output.sent)
					.unwrap()
					.lines()
					.filter_map(|line| line.strip_prefix("event: "))
					.collect();
				assert_eq!(events, ["message_start", "message_delta", "message_stop"]);
			}
			let info = output.llm_response;
			assert_eq!(info.total_tokens, Some(14), "{route}");
			assert_eq!(info.cached_input_tokens, Some(4), "{route}");
			assert_eq!(info.input_audio_tokens, Some(3), "{route}");
			assert_eq!(info.output_audio_tokens, Some(1), "{route}");
		}
	}

	#[tokio::test]
	async fn completions_to_messages_stream_preserves_cache_usage() {
		let input = r#"data: {"id":"chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"model":"gpt-5","usage":{"prompt_tokens":100,"completion_tokens":5,"total_tokens":105,"prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30}}}

data: [DONE]

"#;
		let output = conversion::completions::from_messages::translate_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			LogContentFields::default(),
		)
		.collect()
		.await
		.unwrap()
		.to_bytes();
		let delta = String::from_utf8(output.to_vec())
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.find(|event| event["type"] == "message_delta")
			.unwrap();

		assert_eq!(
			delta["usage"],
			json!({
				"input_tokens": 50,
				"output_tokens": 5,
				"cache_creation_input_tokens": 30,
				"cache_read_input_tokens": 20,
			})
		);
	}

	#[tokio::test]
	async fn completions_to_messages_stream_starts_with_served_speed() {
		let input = r#"data: {"id":"chunk","choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":"stop"}],"model":"gpt-5","service_tier":"priority","usage":null}

data: [DONE]

"#;
		let output = conversion::completions::from_messages::translate_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			LogContentFields::default(),
		)
		.collect()
		.await
		.unwrap()
		.to_bytes();
		let start = String::from_utf8(output.to_vec())
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.find(|event| event["type"] == "message_start")
			.unwrap();

		assert_eq!(start["message"]["usage"]["speed"], "fast");
		assert!(start["message"]["usage"].get("service_tier").is_none());
	}

	#[tokio::test]
	async fn completions_to_messages_stream_reports_matched_stop_sequence() {
		let input = r#"data: {"id":"chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop","matched_stop":"STOPPROBE"}],"model":"gpt-5","usage":null}

data: {"id":"chunk","choices":[],"model":"gpt-5","usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}

data: [DONE]

"#;
		let output = conversion::completions::from_messages::translate_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			LogContentFields::default(),
		)
		.collect()
		.await
		.unwrap()
		.to_bytes();
		let delta = String::from_utf8(output.to_vec())
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.find(|event| event["type"] == "message_delta")
			.unwrap();

		assert_eq!(
			delta["delta"],
			json!({
				"stop_reason": "stop_sequence",
				"stop_sequence": "STOPPROBE",
			})
		);
	}

	/// Anthropic streams a single empty `input_json_delta` for a tool call with no arguments.
	/// OpenAI clients concatenate the deltas and parse the result, so the concatenation has to be
	/// a JSON object: forwarding `""` verbatim makes the client's *next* request fail upstream with
	/// `tool_use.input: Input should be a valid dictionary`.
	#[tokio::test]
	async fn messages_to_completions_stream_emits_object_for_empty_tool_arguments() {
		let input = r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_01A","name":"get_time","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: message_stop
data: {"type":"message_stop"}

"#;
		let output = conversion::messages::from_completions::translate_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			LogContentFields::default(),
		)
		.collect()
		.await
		.unwrap()
		.to_bytes();

		// Accumulate `arguments` across chunks exactly as an OpenAI client does.
		let arguments: String = String::from_utf8(output.to_vec())
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.filter_map(|chunk| {
				chunk["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
					.as_str()
					.map(str::to_string)
			})
			.collect();

		assert!(
			serde_json::from_str::<serde_json::Map<String, Value>>(&arguments).is_ok(),
			"streamed tool arguments must concatenate to a JSON object, got {arguments:?}"
		);
		assert_eq!(arguments, "{}");
	}

	#[rstest::rstest]
	#[case::completions("response/completions/basic.json", |b: Bytes| {
		conversion::completions::from_messages::translate_response(&b, "input-model")
	})]
	#[case::responses("response/responses/basic.json", |b: Bytes| {
		conversion::responses::from_messages::translate_response(&b)
	})]
	fn openai_ultrafast_reply_to_messages_is_priced_as_ultrafast(
		#[case] path: &str,
		#[case] xlate: fn(Bytes) -> Result<Box<dyn ResponseType>, AIError>,
	) {
		let mut reply: Value = serde_json::from_slice(&fs::read(fixture_path(path)).unwrap()).unwrap();
		reply["service_tier"] = json!("ultrafast");
		let resp = xlate(Bytes::from(reply.to_string())).expect("translates");

		let body: Value = serde_json::from_slice(&resp.serialize().unwrap()).unwrap();
		assert_eq!(body["usage"]["speed"], "fast");
		let llm = resp.to_llm_response(LogContentFields::default());
		assert_eq!(llm.service_tier.as_deref(), Some("ultrafast"));
	}

	#[tokio::test]
	async fn messages_to_completions_stream_reports_served_fast_tier() {
		let input = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":1,"service_tier":"standard","speed":"fast"}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: message_stop
data: {"type":"message_stop"}

"#;
		let output = conversion::messages::from_completions::translate_stream(
			agent_http::Body::from(input),
			1024 * 1024,
			StreamingUsageGuard::default(),
			LogContentFields::default(),
		)
		.collect()
		.await
		.unwrap()
		.to_bytes();

		let tiers: Vec<Value> = String::from_utf8(output.to_vec())
			.unwrap()
			.lines()
			.filter_map(|line| line.strip_prefix("data: "))
			.filter_map(|data| serde_json::from_str::<Value>(data).ok())
			.map(|chunk| chunk["service_tier"].clone())
			.collect();
		assert!(!tiers.is_empty());
		assert!(tiers.iter().all(|tier| tier == "priority"), "{tiers:?}");
	}

	#[test]
	fn responses_usage_allows_missing_cache_write_tokens() {
		let event = serde_json::from_value::<types::responses::typed::ResponseStreamEvent>(json!({
			"type": "response.completed",
			"sequence_number": 1,
			"response": {
				"created_at": 1,
				"id": "response",
				"model": "gpt-5",
				"object": "response",
				"output": [],
				"status": "completed",
				"usage": {
					"input_tokens": 10,
					"input_tokens_details": {
						"cached_tokens": 4
					},
					"output_tokens": 2,
					"output_tokens_details": {
						"reasoning_tokens": 0
					},
					"total_tokens": 12
				}
			}
		}))
		.unwrap();

		let types::responses::typed::ResponseStreamEvent::ResponseCompleted(completed) = event else {
			panic!("expected response.completed");
		};
		assert_eq!(
			completed
				.response
				.usage
				.unwrap()
				.input_tokens_details
				.cache_write_tokens,
			None
		);
	}

	#[tokio::test]
	async fn passthrough_stream_records_inter_chunk_latencies() {
		let input_bytes = fs::read(fixture_path("response/completions/stream.json"))
			.expect("failed to read streaming input file");
		let info = Arc::new(Mutex::new(LLMInfo::new(
			LLMRequest {
				input_format: InputFormat::Detect(None),
				cache_convention: CacheTokenConvention::pending(),
				request_model: strng::literal!("input-model"),
				streaming: true,
				..Default::default()
			},
			LLMResponse::default(),
		)));
		let reporter = TestStreamingReporter { info: info.clone() };
		let response = http::Response::new(agent_http::Body::from(input_bytes));
		let response = crate::conversion::completions::passthrough_stream(
			StreamingUsageGuard::new(Box::new(reporter)),
			crate::LogContentFields::default(),
			response,
		);
		// Drain the body so the passthrough closures actually run.
		let _ = response.collect().await.unwrap().to_bytes();

		let llm_response = info.lock().unwrap().response.clone();
		// The fixture has many content-bearing chunks; every one after the first
		// token should record a gap.
		assert!(!llm_response.inter_chunk_latencies.is_empty());
		assert!(llm_response.first_token.is_some());
	}

	#[tokio::test]
	async fn responses_deltas_after_message_stop_are_ignored() {
		let input = fs::read_to_string(fixture_path("response/responses/stream.json")).unwrap();
		let delta = input
			.lines()
			.find(|line| line.starts_with("data: ") && line.contains("response.output_text.delta"))
			.unwrap();
		let output = run_stream(
			vec![Bytes::from(format!("{input}{delta}\n\n"))],
			|response, log| translate_stream(RESPONSES_TO_MESSAGES, response, log),
		)
		.await;
		assert!(output.error.is_none());
		assert_eq!(
			sse_events(&output.sent).last().unwrap()["type"],
			"message_stop"
		);
	}

	#[tokio::test]
	async fn done_preserves_the_messages_refusal_stop_reason() {
		let messages = run_stream(vec![refusal_without_completed_event()], |response, log| {
			translate_stream(RESPONSES_TO_MESSAGES, response, log)
		})
		.await;
		let message_delta = sse_events(&messages.sent)
			.into_iter()
			.find(|event| event["type"] == "message_delta")
			.unwrap();
		assert_eq!(message_delta["delta"]["stop_reason"], "refusal");
	}

	mod responses_to_completions {
		use super::*;

		#[rstest::rstest]
		#[case::after_text(
			"response/responses/stream.json",
			&[("call_xxx", "get_weather", r#"{"location":"San Francisco"}"#)],
		)]
		#[case::after_reasoning(
			"response/responses/stream-reasoning-tools.json",
			&[
				("call_0m5XTkq6comyj3r4SONpBTXZ", "get_weather", r#"{"location":"Lima"}"#),
				("call_EhD84f4ZTehLjOmF8AP5r0ph", "get_time", r#"{"location":"Lima"}"#),
			],
		)]
		#[tokio::test]
		async fn reassembles_tool_calls_by_consecutive_index(
			#[case] fixture: &str,
			#[case] expected: &[(&str, &str, &str)],
		) {
			let input = fs::read(fixture_path(fixture)).unwrap();
			let chunks = stream_chunks(input.into()).await;
			// SDKs concatenate deltas by tool index.
			let mut calls: Vec<(String, String, String)> = Vec::new();
			for chunk in chunks {
				for call in chunk["choices"][0]["delta"]["tool_calls"]
					.as_array()
					.into_iter()
					.flatten()
				{
					let index = usize::try_from(call["index"].as_u64().unwrap()).unwrap();
					assert!(index <= calls.len(), "call {index} skips an index");
					if index == calls.len() {
						calls.push(Default::default());
					}
					let (id, name, arguments) = &mut calls[index];
					for (field, value) in [
						(id, &call["id"]),
						(name, &call["function"]["name"]),
						(arguments, &call["function"]["arguments"]),
					] {
						field.push_str(value.as_str().unwrap_or_default());
					}
				}
			}
			let expected: Vec<(String, String, String)> = expected
				.iter()
				.map(|(id, name, arguments)| (id.to_string(), name.to_string(), arguments.to_string()))
				.collect();
			assert_eq!(calls, expected);
		}

		#[rstest::rstest]
		#[case::streamed("response/responses/stream-refusal.json")]
		#[case::final_only("response/responses/stream-refusal-final-only.json")]
		#[tokio::test]
		async fn keeps_refusal_out_of_content_and_finishes_with_stop(#[case] fixture: &str) {
			let input = fs::read(fixture_path(fixture)).unwrap();
			let chunks = stream_chunks(input.into()).await;
			let delta = |field: &str| -> String {
				chunks
					.iter()
					.filter_map(|chunk| chunk["choices"][0]["delta"][field].as_str())
					.collect()
			};
			assert_eq!(delta("refusal"), "I cannot help with that.");
			assert_eq!(delta("content"), "");
			assert_eq!(
				chunks.last().unwrap()["choices"][0]["finish_reason"],
				"stop"
			);
		}

		#[tokio::test]
		async fn done_emits_one_stop_for_a_refusal() {
			let chunks = stream_chunks(refusal_without_completed_event()).await;
			let finish_reasons: Vec<_> = chunks
				.iter()
				.filter_map(|chunk| chunk["choices"][0]["finish_reason"].as_str())
				.collect();
			assert_eq!(finish_reasons, ["stop"]);
		}

		async fn stream_chunks(input: Bytes) -> Vec<Value> {
			let output = run_stream(vec![input], |response, log| {
				translate_stream(RESPONSES_TO_COMPLETIONS, response, log)
			})
			.await;
			assert!(output.error.is_none());
			std::str::from_utf8(&output.sent)
				.unwrap()
				.lines()
				.filter_map(|line| line.strip_prefix("data: "))
				.filter(|data| *data != "[DONE]")
				.map(|data| serde_json::from_str(data).unwrap())
				.collect()
		}
	}

	fn refusal_without_completed_event() -> Bytes {
		let input = fs::read_to_string(fixture_path("response/responses/stream-refusal.json")).unwrap();
		let input: String = input
			.split_inclusive("\n\n")
			.filter(|event| !event.contains("response.completed"))
			.collect();
		assert!(input.ends_with("data: [DONE]\n\n"));
		Bytes::from(input)
	}

	#[tokio::test]
	async fn responses_translation_records_inter_chunk_latencies() {
		let input_bytes = fs::read(fixture_path("response/responses/stream.json"))
			.expect("failed to read streaming input file");
		let info = Arc::new(Mutex::new(LLMInfo::new(
			LLMRequest {
				input_format: InputFormat::Detect(None),
				cache_convention: CacheTokenConvention::pending(),
				request_model: strng::literal!("input-model"),
				streaming: true,
				..Default::default()
			},
			LLMResponse::default(),
		)));
		let reporter = TestStreamingReporter { info: info.clone() };
		let response = crate::conversion::responses::from_messages::translate_stream(
			agent_http::Body::from(input_bytes),
			1024 * 1024,
			StreamingUsageGuard::new(Box::new(reporter)),
			crate::LogContentFields::default(),
		);
		// Drain the body so the translation closures actually run.
		let _ = response.collect().await.unwrap().to_bytes();

		let llm_response = info.lock().unwrap().response.clone();
		// The fixture has many content-bearing chunks; every one after the first
		// token should record a gap.
		assert!(!llm_response.inter_chunk_latencies.is_empty());
		assert!(llm_response.first_token.is_some());
	}
}

#[test]
fn messages_to_responses_accepts_and_drops_unrepresentable_fields() {
	let input: types::messages::Request = serde_json::from_value(json!({
		"model": "claude-sonnet-4-20250514",
		"max_tokens": 1024,
		"stop_sequences": ["</end>", "\n\nHuman:"],
		"top_k": 40,
		"messages": [{
			"role": "user",
			"content": [{"type": "text", "text": "hello"}]
		}]
	}))
	.expect("failed to parse request");
	let body = conversion::responses::from_messages::translate(&input)
		.expect("stop_sequences/top_k should be accepted and dropped");
	let body: Value = serde_json::from_slice(&body).expect("translated request should be JSON");
	assert!(body.get("stop").is_none());
	assert!(body.get("top_k").is_none());
	assert_eq!(body["input"][0]["content"][0]["text"], "hello");
}

#[test]
fn messages_to_responses_rejects_malformed_image_source() {
	let error_sources = [
		// base64 missing media_type
		json!({"type": "base64", "data": "aGVsbG8="}),
		// base64 missing data
		json!({"type": "base64", "media_type": "image/png"}),
		// url missing url
		json!({"type": "url"}),
		// file missing file_id
		json!({"type": "file"}),
		// unknown source type
		json!({"type": "unknown_source"}),
	];
	for (i, source) in error_sources.iter().enumerate() {
		let input: types::messages::Request = serde_json::from_value(json!({
			"model": "claude-sonnet-4-20250514",
			"max_tokens": 1024,
			"messages": [{
				"role": "user",
				"content": [{"type": "image", "source": source}]
			}]
		}))
		.expect("failed to parse request");
		let err = conversion::responses::from_messages::translate(&input).unwrap_err();
		assert!(
			matches!(err, AIError::UnsupportedConversion(_)),
			"expected UnsupportedConversion for error source #{i} ({source}), got {err:?}"
		);
	}
}

#[test]
fn completions_to_messages_rejects_non_inline_file() {
	let error_files = [
		// OpenAI Files API reference
		json!({"file_id": "file-abc123"}),
		// raw base64 without a data: URI
		json!({"file_data": "JVBERi0xLjQK", "filename": "report.pdf"}),
		// remote URL
		json!({"file_data": "https://example.com/report.pdf"}),
		// no content
		json!({"filename": "report.pdf"}),
	];
	for (i, file) in error_files.iter().enumerate() {
		let input: types::completions::Request = serde_json::from_value(json!({
			"model": "claude-sonnet-4-20250514",
			"messages": [{
				"role": "user",
				"content": [{"type": "file", "file": file}]
			}]
		}))
		.expect("failed to parse request");
		let err = conversion::messages::from_completions::translate(&input, None, None).unwrap_err();
		assert!(
			matches!(err, AIError::UnsupportedConversion(_)),
			"expected UnsupportedConversion for error file #{i} ({file}), got {err:?}"
		);
	}
}

#[test]
fn messages_to_responses_maps_anthropic_runtime_features() {
	let input: types::messages::Request = serde_json::from_value(json!({
		"model": "gpt-5.6-terra",
		"max_tokens": 1024,
		"context_management": {
			"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]
		},
		"thinking": {"type": "enabled", "budget_tokens": 2048},
		"system": [
			{"type": "text", "text": "stable instructions"},
			{
				"type": "text",
				"text": "cached instructions",
				"cache_control": {"type": "ephemeral"}
			}
		],
		"messages": [{
			"role": "user",
			"content": [{
				"type": "text",
				"text": "hello",
				"cache_control": {"type": "ephemeral"}
			}]
		}]
	}))
	.expect("failed to parse request");
	let body = conversion::responses::from_messages::translate(&input)
		.expect("runtime features should translate");
	let body: Value = serde_json::from_slice(&body).expect("translated request should be JSON");

	assert!(body.get("context_management").is_none());
	assert_eq!(body["reasoning"]["effort"], "medium");
	assert_eq!(body["input"][0]["role"], "system");
	assert_eq!(
		body["input"][0]["content"][1]["prompt_cache_breakpoint"]["mode"],
		"explicit"
	);
	assert_eq!(
		body["input"][1]["content"][0]["prompt_cache_breakpoint"]["mode"],
		"explicit"
	);
}

mod response_guardrails {
	use super::*;

	fn test_scopes<T: ResponseType + DeserializeOwned>(path: &str) {
		let input = fs::read_to_string(fixture_path(path)).unwrap();
		let mut response: T = serde_json::from_str(&input).unwrap();
		let mut scanned = Vec::new();
		response.visit_text_mut(&mut |content, text| {
			scanned.push(json!({"scope": content.scope, "signed": content.signed, "text": text}));
		});
		scanned.sort_by_cached_key(Value::to_string);
		let mut masked = serde_json::Map::new();
		for scope in [
			ContentScope::Messages,
			ContentScope::ToolInput,
			ContentScope::ToolOutput,
		] {
			let mut response: T = serde_json::from_str(&input).unwrap();
			response.visit_text_mut(&mut |content, text| {
				if content.scope == scope && !content.signed {
					*text = "<masked>".into();
				}
			});
			let name = serde_json::to_value(scope)
				.unwrap()
				.as_str()
				.unwrap()
				.to_owned();
			masked.insert(
				name,
				serde_json::from_slice(&response.serialize().unwrap()).unwrap(),
			);
		}
		let (snapshot_path, snapshot_name) = snapshot_path_and_name(path, "guardrails");
		insta::with_settings!({
			snapshot_path => snapshot_path,
			prepend_module_to_snapshot => false,
			omit_expression => true,
		}, {
			insta::assert_json_snapshot!(snapshot_name, json!({"scanned": scanned, "masked": masked}));
		});
	}

	#[test]
	fn response_scopes() {
		test_scopes::<types::completions::Response>("response/completions/guardrails.json");
		test_scopes::<types::messages::Response>("response/anthropic/guardrails.json");
		test_scopes::<types::generate_content::Response>("response/vertex-gemini/guardrails.json");
		test_scopes::<types::responses::Response>("response/responses/guardrails.json");
	}
}

/// The visitor must line up with `get_messages()`, which defines a webhook's message indexes.
mod request_text {
	use super::*;

	fn check<R: RequestType + DeserializeOwned>(dir: &str) {
		for entry in fs::read_dir(fixture_path(dir)).expect("failed to read fixtures") {
			let path = entry.expect("failed to read entry").path();
			if path.extension().is_none_or(|ext| ext != "json") {
				continue;
			}
			let input = fs::read_to_string(&path).expect("failed to read fixture");
			let Ok(mut request) = serde_json::from_str::<R>(&input) else {
				continue;
			};
			let sent = request.get_messages();
			let before = serde_json::to_string(&request.to_value().unwrap()).unwrap();

			let mut joined = vec![String::new(); sent.len()];
			request.visit_text_mut(&mut |content, text| {
				if let Some(message) = content.get_messages_idx {
					let out = joined
						.get_mut(message)
						.unwrap_or_else(|| panic!("{path:?}: message {message} out of range"));
					out.push(' ');
					out.push_str(text);
				}
			});

			for (index, (message, text)) in sent.iter().zip(&joined).enumerate() {
				// a thought is in the message but not visited as part of it
				if !text
					.split_whitespace()
					.eq(message.content.split_whitespace())
				{
					assert!(
						input.contains("\"thought\""),
						"{path:?}: message {index} is {:?} but visited {text:?}",
						message.content
					);
				}
			}
			let after = serde_json::to_string(&request.to_value().unwrap()).unwrap();
			assert_eq!(before, after, "{path:?}: visiting changed the request");
		}
	}

	#[test]
	fn lines_up_with_get_messages() {
		check::<types::completions::Request>("requests/completions");
		check::<types::messages::Request>("requests/messages");
		check::<types::responses::Request>("requests/responses");
		check::<types::generate_content::RequestWithContext>("requests/gemini");
	}
}
