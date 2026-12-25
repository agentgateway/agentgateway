use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::prelude::Strng;
pub use agent_core::serdes;
pub use agent_core::serdes::{JsonSchema, apply, attribute_alias, define_schema_aliases};
use tracing::warn;

define_schema_aliases!();

pub mod anthropic;
pub mod azure;
pub mod bedrock;
pub mod conversion;
pub mod copilot;
pub mod custom;
pub mod databricks;
pub mod gemini;
pub mod model_catalog;
pub mod openai;
pub mod parse;
pub mod tokenizer;
pub mod types;
pub mod vertex;

#[cfg(test)]
mod golden_tests;

pub trait Provider {
	const NAME: Strng;
}

/// A model id is interpolated into a single-segment slot of an upstream path
/// (`.../models/{model}:generateContent`), so a `/` in one is either a resource-style name
/// (`models/x`, `tunedModels/x`, a Bedrock inference-profile ARN) or an attempt to choose the
/// upstream path. Deciding that here keeps extraction and every path builder on the same answer.
pub mod model_path {
	/// One printable ASCII path segment: not a separator, not a dot segment, and nothing that
	/// changes meaning when the URL we build is parsed again upstream.
	pub fn is_safe_segment(segment: &str) -> bool {
		!segment.is_empty()
			&& segment != "."
			&& segment != ".."
			&& !segment.contains([
				'/', '\\', '%', '?', '#', '<', '>', '"', '`', '{', '}', '|', '^',
			])
			&& segment.chars().all(|c| c.is_ascii_graphic())
	}

	pub fn is_safe_resource_name(model: &str) -> bool {
		!model.is_empty() && model.split('/').all(is_safe_segment)
	}

	pub const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
		.add(b' ')
		.add(b'/')
		.add(b'\\')
		.add(b'%')
		.add(b'?')
		.add(b'#')
		.add(b'<')
		.add(b'>')
		.add(b'"')
		.add(b'`')
		.add(b'{')
		.add(b'}')
		.add(b'|')
		.add(b'^');

	/// [`SEGMENT`] plus `:`, which opens the `:{method}` suffix of a Google model path and never
	/// appears in a Google model id.
	pub const GOOGLE_SEGMENT: &percent_encoding::AsciiSet = &SEGMENT.add(b':');

	/// Escapes an id that fills one path segment but may legitimately contain `/` (a Bedrock
	/// inference-profile ARN, a tuned model), so it can never open a segment, query or fragment
	/// of its own, nor be a dot segment.
	pub fn encode_segment<'a>(
		id: &'a str,
		set: &'static percent_encoding::AsciiSet,
	) -> std::borrow::Cow<'a, str> {
		match id {
			"." => "%2E".into(),
			".." => "%2E%2E".into(),
			_ => percent_encoding::utf8_percent_encode(id, set).into(),
		}
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		#[test]
		fn safe_names_are_accepted() {
			for model in [
				"gemini-2.5-flash",
				"gemini@001",
				"claude-3-5-sonnet-20241022-v2:0",
				"models/gemini-2.5-flash",
				"tunedModels/abc",
				"publishers/google/models/gemini-2.5-flash",
				"arn:aws:bedrock:us-east-1:1234:application-inference-profile/my-profile",
			] {
				assert!(is_safe_resource_name(model), "{model}");
			}
		}

		#[test]
		fn unsafe_names_are_rejected() {
			for model in [
				"",
				" ",
				"..",
				".",
				"gemini-2.5-flash/../../locations/global/endpoints/openapi/chat/completions",
				"gemini-2.5-flash/..",
				"/gemini-2.5-flash",
				"gemini-2.5-flash/",
				"gemini//flash",
				"gemini-2.5-flash%2F..",
				"gemini\\..\\..",
				"gemini 2.5 flash",
				"gemini\n",
				// A query or fragment would re-shape the path we build, dropping the `:method` suffix.
				"gemini-2.5-flash?alt=sse",
				"gemini-2.5-flash#frag",
				"gemini-2.5-flash<x",
			] {
				assert!(!is_safe_resource_name(model), "{model}");
			}
		}

		const VERTEX_ANTHROPIC: &str = "vertex anthropic";
		const VERTEX_GEMINI: &str = "vertex gemini";
		const VERTEX_COUNT_TOKENS: &str = "vertex countTokens";
		const AZURE: &str = "azure";
		const BEDROCK: &str = "bedrock";
		/// These escape the model rather than validate it, so they always build a path.
		const ESCAPING: [&str; 3] = ["vertex embeddings", "gemini", BEDROCK];

		/// The model's segment in the path each builder makes from it, or `None` when the builder
		/// refuses the model or falls back to a fixed path.
		fn model_segments(model: &str) -> Vec<(&'static str, Option<String>)> {
			use crate::RouteType;
			use agent_core::strng;
			const VERTEX_FALLBACK: &str =
				"/v1/projects/p/locations/global/endpoints/openapi/chat/completions";
			const ANTHROPIC: (&str, &str) = (
				"/v1/projects/p/locations/global/publishers/anthropic/models/",
				":rawPredict",
			);
			const GOOGLE: &str = "/v1/projects/p/locations/global/publishers/google/models/";
			let vertex = crate::vertex::Provider {
				model_override: None,
				region: None,
				project_id: strng::new("p"),
			};
			let azure = crate::azure::Provider {
				model_override: None,
				resource_name: strng::new("r"),
				resource_type: crate::azure::AzureResourceType::OpenAI,
				api_version: Some(strng::new("2024-10-21")),
				project_name: None,
			};
			let bedrock = crate::bedrock::Provider {
				model_override: None,
				region: strng::new("us-east-1"),
				guardrail_identifier: None,
				guardrail_version: None,
				endpoint_preference: Default::default(),
			};
			let segment = |path: &str, templates: &[(&str, &str)]| {
				(path != VERTEX_FALLBACK).then(|| {
					templates
						.iter()
						.find_map(|&(prefix, suffix)| path.strip_prefix(prefix)?.strip_suffix(suffix))
						.unwrap_or_else(|| panic!("{model:?} built {path:?}, outside its template"))
						.to_string()
				})
			};
			let vertex_path = |route, native| vertex.get_path_for_model(route, model, false, native);
			vec![
				(
					VERTEX_ANTHROPIC,
					segment(
						vertex_path(RouteType::Completions, false).as_str(),
						&[ANTHROPIC],
					),
				),
				(
					VERTEX_GEMINI,
					segment(
						vertex_path(RouteType::Completions, true).as_str(),
						&[ANTHROPIC, (GOOGLE, ":generateContent")],
					),
				),
				(
					VERTEX_COUNT_TOKENS,
					segment(
						vertex_path(RouteType::GeminiCountTokens, false).as_str(),
						&[ANTHROPIC, (GOOGLE, ":countTokens")],
					),
				),
				(
					ESCAPING[0],
					segment(
						vertex_path(RouteType::Embeddings, false).as_str(),
						&[(GOOGLE, ":predict"), (GOOGLE, ":embedContent")],
					),
				),
				(
					AZURE,
					azure
						.get_path_for_model(RouteType::Completions, model)
						.and_then(|path| {
							segment(
								path.as_str(),
								&[(
									"/openai/deployments/",
									"/chat/completions?api-version=2024-10-21",
								)],
							)
						}),
				),
				(
					ESCAPING[1],
					segment(
						crate::gemini::native_gemini_path(RouteType::GenerateContent, model, false).as_str(),
						&[
							("/v1beta/models/", ":generateContent"),
							("/v1beta/tunedModels/", ":generateContent"),
						],
					),
				),
				(
					BEDROCK,
					segment(
						bedrock
							.get_path_for_route(
								RouteType::Completions,
								false,
								model,
								crate::bedrock::BedrockEndpoint::Runtime,
								false,
							)
							.as_str(),
						&[("/model/", "/converse")],
					),
				),
			]
		}

		/// `accepted_by` lists the validating builders that take `model`; every other one must
		/// refuse it. Whatever is built, the model fills exactly one segment of the provider's path
		/// template, without a `:` in Google paths, and names exactly the client's model once
		/// upstream decodes it.
		#[rstest::rstest]
		#[case::claude("claude-sonnet-4-5@20250929", &[VERTEX_ANTHROPIC, VERTEX_GEMINI, VERTEX_COUNT_TOKENS, AZURE])]
		#[case::claude_resource_name("publishers/anthropic/models/claude-opus-4-1", &[VERTEX_ANTHROPIC, VERTEX_GEMINI, VERTEX_COUNT_TOKENS])]
		#[case::gemini("gemini-2.5-pro", &[VERTEX_GEMINI, VERTEX_COUNT_TOKENS, AZURE])]
		#[case::gemini_resource_name("models/gemini-2.5-pro", &[VERTEX_GEMINI, VERTEX_COUNT_TOKENS])]
		#[case::gemini_at("gemini@..", &[VERTEX_GEMINI, VERTEX_COUNT_TOKENS, AZURE])]
		#[case::tuned_model("tunedModels/abc", &[])]
		#[case::embedding("text-embedding-004", &[AZURE])]
		#[case::azure_deployment("gpt-4o", &[AZURE])]
		#[case::bedrock_arn("arn:aws:bedrock:us-east-1:123:inference-profile/us.anthropic.claude-3-5-sonnet", &[])]
		#[case::traversal("claude-haiku-4-5/../../../../endpoints/1234:rawPredict#", &[])]
		#[case::traversal_gemini("gemini-2.5-flash/../../../../endpoints/openapi/chat/completions", &[])]
		#[case::traversal_azure("gpt-4o/../../files?", &[])]
		#[case::traversal_after_prefix("anthropic/../claude-opus-4", &[])]
		#[case::traversal_after_resource_name("publishers/google/models/gemini-2.0-flash-lite/../gemini-2.5-pro", &[])]
		#[case::traversal_after_tuned_model("tunedModels/../models/gemini-2.5-pro", &[])]
		#[case::embedded_claude_resource_name("claude-haiku-4-5/publishers/anthropic/models/claude-opus-4", &[])]
		#[case::embedded_gemini_resource_name("gemini-2.0-flash-lite/publishers/google/models/gemini-2.5-pro", &[])]
		#[case::query("gemini-2.5-pro?alt=sse", &[])]
		#[case::fragment("claude-haiku-4-5#", &[])]
		#[case::encoded_slash("gemini-2.5-pro%2F..%2Fendpoints", &[])]
		#[case::encoded_traversal("%2e%2e%2f%2e%2e%2f", &[])]
		#[case::encoded_dot_dot("%2e%2e", &[])]
		#[case::backslash("claude-haiku-4-5\\..\\x", &[])]
		#[case::space("gemini 2.5 pro", &[])]
		#[case::tab("gemini-2.5-pro\t", &[])]
		#[case::crlf("claude-haiku-4-5\r\nHost: evil", &[])]
		#[case::nul("gemini-2.5-pro\0", &[])]
		#[case::method_suffix("claude-haiku-4-5:streamRawPredict", &[AZURE])]
		#[case::method_suffix_gemini("gemini-2.5-pro:countTokens", &[AZURE])]
		#[case::method_suffix_other("x:predict", &[AZURE])]
		#[case::method_suffix_fragment("gemini-2.5-pro:generateContent#-flash-lite", &[])]
		#[case::fullwidth_slash("claude-haiku-4-5／..／x", &[])]
		#[case::fullwidth_dots("gemini-2.5-pro／．．", &[])]
		#[case::dot(".", &[])]
		#[case::dot_dot("..", &[])]
		#[case::dot_dot_resource_name("models/..", &[])]
		#[case::empty("", &[])]
		#[case::leading_slash("/claude-haiku-4-5", &[])]
		#[case::leading_slash_resource_name("/v1beta/models/gemini-2.5-pro", &[])]
		#[case::trailing_slash("gemini-2.5-pro/", &[])]
		fn test_path_model_stays_in_one_segment(#[case] model: &str, #[case] accepted_by: &[&str]) {
			let ids: Vec<&str> = [
				"",
				"publishers/anthropic/models/",
				"anthropic/",
				"publishers/google/models/",
				"models/",
				"google/",
				"tunedModels/",
			]
			.into_iter()
			.filter_map(|prefix| model.strip_prefix(prefix))
			.collect();
			for (builder, segment) in model_segments(model) {
				let accepts = accepted_by.contains(&builder) || ESCAPING.contains(&builder);
				assert_eq!(
					segment.is_some(),
					accepts,
					"{builder} on {model:?}: {segment:?}"
				);
				let Some(segment) = segment else { continue };
				assert!(
					segment != "."
						&& segment != ".."
						&& segment
							.chars()
							.all(|c| c.is_ascii_graphic() && !matches!(c, '/' | '\\' | '?' | '#'))
						&& (matches!(builder, AZURE | BEDROCK) || !segment.contains(':')),
					"{builder} on {model:?}: {segment:?}"
				);
				let decoded = percent_encoding::percent_decode_str(&segment)
					.decode_utf8()
					.unwrap();
				assert!(
					ids.contains(&&*decoded),
					"{builder} on {model:?} names {decoded:?}"
				);
			}
		}
	}
}

pub mod json {
	use serde::Serialize;
	use serde::de::DeserializeOwned;
	use serde_json::Value;

	pub fn traverse<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
		if path.is_empty() {
			return Some(value);
		}
		path.iter().try_fold(value, |target, token| match target {
			Value::Object(map) => map.get(*token),
			Value::Array(list) => parse_index(token).and_then(|x| list.get(x)),
			_ => None,
		})
	}

	fn parse_index(s: &str) -> Option<usize> {
		if s.starts_with('+') || (s.starts_with('0') && s.len() != 1) {
			return None;
		}
		s.parse().ok()
	}

	pub fn convert<I: Serialize, O: DeserializeOwned>(input: &I) -> Result<O, serde_json::Error> {
		let v = serde_json::to_value(input)?;
		serde_json::from_value::<O>(v)
	}
}

pub mod webhook {
	use serde::{Deserialize, Serialize};

	pub type Message = crate::SimpleChatCompletionMessage;

	#[derive(Debug, Clone, Serialize, Deserialize)]
	#[serde(rename_all = "snake_case")]
	pub struct ResponseChoice {
		/// message contains the role and text content of the response from the LLM model.
		pub message: Message,
	}
}

/// The HTTP endpoint class, such as `/v1/chat/completions` or `/v1/messages`.
///
/// This is used both for the client route we matched and for the upstream route
/// we finally send to. For chat, those can differ: a client Anthropic
/// `/v1/messages` request is `RouteType::Messages` and `InputFormat::Messages`,
/// but it may be translated and sent upstream as `RouteType::Completions`.
///
/// `RouteType` is about the HTTP endpoint. `InputFormat` is about the parsed
/// client payload and the response shape we owe back to that client. The main
/// difference is this type includes things like Detect and Passthrough.
#[apply(schema!)]
#[derive(Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RouteType {
	/// OpenAI /v1/chat/completions
	Completions,
	/// Anthropic /v1/messages
	Messages,
	/// OpenAI /v1/models
	Models,
	/// Send the request to the upstream LLM provider as-is
	Passthrough,
	/// Send the request to the upstream LLM provider as-is but attempt to extract information from it
	/// and apply a subset of policies (rate limit and telemetry; no guardrails).
	Detect,
	/// OpenAI /responses
	Responses,
	/// OpenAI /embeddings
	Embeddings,
	/// OpenAI /realtime (websockets)
	Realtime,
	/// Anthropic /v1/messages/count_tokens
	AnthropicTokenCount,
	/// Gemini models/{model}:generateContent and models/{model}:streamGenerateContent
	GenerateContent,
	/// Gemini models/{model}:countTokens
	GeminiCountTokens,
	/// Cohere /v2/rerank (document reranking)
	Rerank,
	/// OpenAI /v1/decisions
	Decisions,
	/// TypeSafe /v1/systemone
	SystemOne,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize)]
pub enum InputFormat {
	#[default]
	Completions,
	Messages,
	Responses,
	Embeddings,
	Realtime,
	/// Anthropic-shaped /v1/messages/count_tokens body
	CountTokens,
	/// Forwarded as-is, with usage inspected from the response. The operation is what the model
	/// router recognizes the request path as, if anything.
	Detect(Option<DetectedOperation>),
	Rerank,
	Decisions,
	SystemOne,
	/// Native Gemini generateContent body
	GenerateContent,
	/// Native Gemini countTokens body
	GeminiCountTokens,
}

impl InputFormat {
	pub fn is_chat(&self) -> bool {
		matches!(
			self,
			InputFormat::Completions
				| InputFormat::Messages
				| InputFormat::Responses
				| InputFormat::GenerateContent
		)
	}

	pub fn supports_prompt_guard(&self) -> bool {
		match self {
			InputFormat::Completions => true,
			InputFormat::Messages => true,
			InputFormat::Responses => true,
			InputFormat::Decisions => false,
			InputFormat::SystemOne => false,
			InputFormat::GenerateContent => true,
			InputFormat::Realtime => false,
			InputFormat::Embeddings => false,
			InputFormat::CountTokens => false,
			InputFormat::GeminiCountTokens => false,
			InputFormat::Detect(_) => false,
			InputFormat::Rerank => false,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum DetectedOperation {
	Chat,
	TextCompletion,
	GenerateContent,
	Embeddings,
	CountTokens,
	Rerank,
	Decisions,
	Image,
	Ocr,
	Transcription,
	Speech,
	Compaction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatFormat {
	OpenAICompletions,
	OpenAIResponses,
	AnthropicMessages,
	BedrockConverse,
	GeminiGenerateContent,
}

impl ChatFormat {
	pub fn tag(&self) -> &'static str {
		use crate::model_catalog::tags;
		match self {
			ChatFormat::OpenAICompletions => tags::OPENAI_COMPLETIONS,
			ChatFormat::OpenAIResponses => tags::OPENAI_RESPONSES,
			ChatFormat::AnthropicMessages => tags::ANTHROPIC_MESSAGES,
			ChatFormat::BedrockConverse => tags::BEDROCK_CONVERSE,
			ChatFormat::GeminiGenerateContent => tags::GEMINI_GENERATE_CONTENT,
		}
	}
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LLMRequest {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_tokens: Option<u64>,
	pub input_format: InputFormat,
	pub cache_convention: CacheTokenConvention,
	pub request_model: Strng,
	/// The model the client asked for, before any virtual model or alias rewrite. Unset when the
	/// model was not rewritten.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub original_model: Option<Strng>,
	pub provider: Strng,
	pub streaming: bool,
	pub params: LLMRequestParams,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt: Option<Arc<Vec<SimpleChatCompletionMessage>>>,
	#[serde(skip)]
	pub provider_state: Option<ProviderState>,
	/// A native Gemini `:streamGenerateContent` without `?alt=sse`: the client expects the stream as
	/// a JSON array rather than SSE.
	#[serde(skip)]
	pub gemini_json_stream: bool,
}

#[derive(Debug, Clone)]
pub enum ProviderState {
	Bedrock {
		tool_names: Arc<conversion::bedrock::BedrockToolNameMap>,
		namespaces: Arc<conversion::namespace_tools::NamespaceToolMap>,
	},
	OpenAICompletions {
		namespaces: Arc<conversion::namespace_tools::NamespaceToolMap>,
	},
	AnthropicMessages {
		namespaces: Arc<conversion::namespace_tools::NamespaceToolMap>,
	},
	GeminiGenerateContent {
		namespaces: Arc<conversion::namespace_tools::NamespaceToolMap>,
	},
	VertexBatchEmbedContents,
	SystemOneDecisions(Arc<conversion::systemone::from_decisions::State>),
	DecisionsSystemOne(Arc<conversion::systemone::from_systemone::State>),
	GeminiSystemOne(Arc<conversion::gemini::from_systemone::State>),
	GeminiDecisions(Arc<conversion::gemini::from_decisions::State>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub enum CacheTokenConvention {
	#[default]
	InputIncludesCache,
	InputExcludesCache,
}

impl CacheTokenConvention {
	pub fn pending() -> Self {
		Self::InputIncludesCache
	}

	/// Normalize a provider-reported input token count so it always includes
	/// tokens read from and written to cache.
	pub fn include_cache_tokens(
		self,
		input_tokens: u64,
		cached_input_tokens: Option<u64>,
		cache_creation_input_tokens: Option<u64>,
	) -> u64 {
		match self {
			Self::InputIncludesCache => input_tokens,
			Self::InputExcludesCache => input_tokens
				.saturating_add(cached_input_tokens.unwrap_or_default())
				.saturating_add(cache_creation_input_tokens.unwrap_or_default()),
		}
	}
}

#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize, ::cel::DynamicType)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LLMRequestParams {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub temperature: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub top_p: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub frequency_penalty: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub presence_penalty: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub seed: Option<i64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub encoding_format: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub dimensions: Option<u64>,
	/// The reasoning effort requested by the client: OpenAI `reasoning_effort` or
	/// `reasoning.effort`, Anthropic `output_config.effort`, or Gemini `thinkingLevel`.
	/// Unset when the request does not specify one, in which case the provider default applies.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[dynamic(with_value = "reasoning_effort_to_value")]
	pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
	None,
	Minimal,
	Low,
	Medium,
	High,
	Xhigh,
	Max,
}

impl ReasoningEffort {
	/// Parses a provider effort or thinking level. Unknown values are None.
	pub fn parse(effort: &str) -> Option<Self> {
		Some(match effort.to_ascii_lowercase().as_str() {
			"none" => Self::None,
			"minimal" => Self::Minimal,
			"low" => Self::Low,
			"medium" => Self::Medium,
			"high" => Self::High,
			"xhigh" => Self::Xhigh,
			"max" => Self::Max,
			_ => return None,
		})
	}
}

fn reasoning_effort_to_value(effort: &Option<ReasoningEffort>) -> ::cel::Value<'_> {
	let effort = match effort {
		None => return ::cel::Value::Null,
		Some(ReasoningEffort::None) => "none",
		Some(ReasoningEffort::Minimal) => "minimal",
		Some(ReasoningEffort::Low) => "low",
		Some(ReasoningEffort::Medium) => "medium",
		Some(ReasoningEffort::High) => "high",
		Some(ReasoningEffort::Xhigh) => "xhigh",
		Some(ReasoningEffort::Max) => "max",
	};
	::cel::Value::String(effort.into())
}

impl PartialEq for LLMRequestParams {
	fn eq(&self, _: &Self) -> bool {
		false
	}
}

impl Eq for LLMRequestParams {}

#[derive(Debug, Clone)]
pub struct LLMInfo {
	pub request: LLMRequest,
	pub response: LLMResponse,
}

impl LLMInfo {
	pub fn new(req: LLMRequest, resp: LLMResponse) -> Self {
		Self {
			request: req,
			response: resp,
		}
	}

	pub fn input_tokens(&self) -> Option<u64> {
		self.response.input_tokens.or(self.request.input_tokens)
	}

	/// Return a cache-inclusive input token count with consistent semantics across providers.
	/// Falls back to the request-side tokenizer when the response has no usage count.
	pub fn normalized_input_tokens(&self) -> Option<u64> {
		self
			.response
			.input_tokens
			.map(|input_tokens| {
				self.request.cache_convention.include_cache_tokens(
					input_tokens,
					self.response.cached_input_tokens,
					self.response.cache_creation_input_tokens,
				)
			})
			.or(self.request.input_tokens)
	}
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LLMResponse {
	/// Provider-reported input tokens. Whether this includes cache tokens is described by the
	/// corresponding request's [`CacheTokenConvention`].
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_image_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_text_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_audio_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub count_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_image_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_text_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_audio_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub total_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub pages: Option<u64>,
	/// Seconds of input audio, for models billed by duration rather than tokens.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub audio_seconds: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reasoning_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	/// Subset of cache_creation_input_tokens written with a 1h TTL (Anthropic `cache_creation.ephemeral_1h_input_tokens`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_1h_input_tokens: Option<u64>,
	/// Subset of cache_creation_input_tokens written with a 12h TTL (OpenAI `cache_write_tokens_details.ttl_12h_tokens`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_12h_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cached_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub service_tier: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub provider_model: Option<Strng>,
	/// Underlying model that served the request, when the provider reports it out of band
	/// (Azure `x-ms-served-model`). Preferred over `provider_model` for pricing.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub served_model: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub response_id: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub finish_reasons: Option<Vec<Strng>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub completion: Option<Vec<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_messages: Option<Vec<types::OutputMessage>>,
	/// Per-pass usage when the provider ran several inference passes for one request (Anthropic
	/// `usage.iterations`). When set, cost is priced per line instead of from the totals above.
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub usage_lines: Vec<UsageLine>,
	#[serde(skip)]
	pub first_token: Option<Instant>,
	/// Timestamp of the most recently observed output token, used to compute
	/// inter_chunk_latencies. Not the same as first_token once more than one token has arrived.
	#[serde(skip)]
	pub last_token_at: Option<Instant>,
	/// Bucketed summary of gaps between consecutive output chunks, replayed into
	/// the inter-chunk-latency histogram at request completion.
	#[serde(skip)]
	pub inter_chunk_latencies: TokenGapSummary,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UsageLine {
	/// Provider model that ran this pass; `None` means the response's model.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model: Option<Strng>,
	pub input_tokens: u64,
	pub output_tokens: u64,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_1h_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cached_input_tokens: Option<u64>,
}

const MAX_FINISH_REASONS: usize = 128;

impl LLMResponse {
	pub fn set_finish_reason(&mut self, index: usize, reason: Strng) {
		if index >= MAX_FINISH_REASONS {
			return;
		}
		let reasons = self.finish_reasons.get_or_insert_default();
		if reasons.len() <= index {
			reasons.resize(index + 1, agent_core::strng::literal!("error"));
		}
		reasons[index] = reason;
	}
}

/// Upper bounds for bucketing inter-chunk gaps before they're replayed into the
/// Prometheus histogram at request completion. MUST stay numerically identical
/// to agentgateway::telemetry::metrics::OUTPUT_TOKEN_BUCKET — this crate can't
/// import that private constant, so the two arrays are kept in sync by hand.
const INTER_CHUNK_LATENCY_BUCKETS: [f64; 14] = [
	0.001, 0.01, 0.025, 0.05, 0.075, 0.1, 0.15, 0.2, 0.3, 0.4, 0.5, 0.75, 1.0, 2.5,
];

/// Fixed-size bucketed summary of gaps between consecutive streamed output
/// chunks. Avoids buffering one Duration per chunk (unbounded for very long
/// streaming responses) while still letting the exact per-bucket counts and
/// sum be replayed into the real histogram once labels are known, at request
/// completion.
#[derive(Debug, Clone)]
pub struct TokenGapSummary {
	// One (count, sum_of_values) pair per INTER_CHUNK_LATENCY_BUCKETS entry,
	// plus one trailing overflow bucket for values above the last boundary.
	buckets: [(u64, f64); INTER_CHUNK_LATENCY_BUCKETS.len() + 1],
}

impl Default for TokenGapSummary {
	fn default() -> Self {
		Self {
			buckets: [(0, 0.0); INTER_CHUNK_LATENCY_BUCKETS.len() + 1],
		}
	}
}

impl TokenGapSummary {
	pub fn record(&mut self, gap: Duration) {
		let v = gap.as_secs_f64();
		let idx = INTER_CHUNK_LATENCY_BUCKETS
			.iter()
			.position(|&upper| v <= upper)
			.unwrap_or(INTER_CHUNK_LATENCY_BUCKETS.len());
		let (count, sum) = &mut self.buckets[idx];
		*count += 1;
		*sum += v;
	}

	pub fn is_empty(&self) -> bool {
		self.buckets.iter().all(|(c, _)| *c == 0)
	}

	/// (count, mean_value) pairs in bucket order, for replaying into a
	/// Prometheus histogram at request completion.
	pub fn iter(&self) -> impl Iterator<Item = (u64, f64)> + '_ {
		self
			.buckets
			.iter()
			.map(|&(count, sum)| (count, if count == 0 { 0.0 } else { sum / count as f64 }))
	}
}

/// LogContentFields controls which response content is captured for observability.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogContentFields {
	/// Whether to capture the raw completion text.
	pub completion: bool,
	/// Whether to capture tool/function calls as structured output messages.
	pub tool_calls: bool,
}

/// How much of a stream's completion and tool calls is kept for logging.
const MAX_LOGGED_BYTES: usize = 32 * 1024 * 1024;

/// Completion and tool calls share one allowance for strings and entries. A partial
/// completion is useful, but a partial tool call would misstate what was called.
#[derive(Debug, Default)]
pub(crate) struct LogBudget {
	used: usize,
	cut: bool,
}

impl LogBudget {
	#[cfg(test)]
	pub(crate) fn with_room(bytes: usize) -> Self {
		Self {
			used: MAX_LOGGED_BYTES - bytes,
			cut: false,
		}
	}

	pub(crate) fn append(&mut self, logged: &mut String, text: &str) {
		logged.push_str(self.prefix(text));
	}

	pub(crate) fn prefix<'a>(&mut self, text: &'a str) -> &'a str {
		if self.cut {
			return "";
		}
		let fits = text.floor_char_boundary(MAX_LOGGED_BYTES - self.used);
		self.used += fits;
		self.cut = fits < text.len();
		&text[..fits]
	}

	pub(crate) fn admit(&mut self, bytes: usize) -> bool {
		self.replace(0, bytes)
	}

	pub(crate) fn replace(&mut self, old: usize, new: usize) -> bool {
		if self.cut {
			return false;
		}
		let retained = self.used - old;
		if new > MAX_LOGGED_BYTES - retained {
			self.cut = true;
			return false;
		}
		self.used = retained + new;
		true
	}

	pub(crate) fn set(&mut self, logged: &mut Option<String>, value: &str) {
		if logged.as_deref() != Some(value)
			&& self.replace(logged.as_ref().map_or(0, String::len), value.len())
		{
			*logged = Some(value.to_owned());
		}
	}

	/// The logged entry for `key`, or a new one while there is room for it.
	pub(crate) fn entry<'a, K: Eq + std::hash::Hash, V: Default>(
		&mut self,
		logged: &'a mut std::collections::HashMap<K, V>,
		key: K,
	) -> Option<&'a mut V> {
		match logged.entry(key) {
			std::collections::hash_map::Entry::Occupied(entry) => Some(entry.into_mut()),
			std::collections::hash_map::Entry::Vacant(entry) => self
				.admit(std::mem::size_of::<(K, V)>())
				.then(|| entry.insert(V::default())),
		}
	}

	/// Whether something offered for logging was left out.
	pub(crate) fn cut(&self) -> bool {
		self.cut
	}
}

#[cfg(test)]
mod log_budget_tests {
	use super::*;

	#[test]
	fn log_budget_stops_at_the_limit() {
		let mut budget = LogBudget::with_room(4);
		let mut exact = String::new();
		budget.append(&mut exact, "aéa");
		assert_eq!(exact, "aéa");
		assert!(!budget.cut());
		assert!(!budget.admit(1));
		assert!(budget.cut());

		let mut budget = LogBudget::with_room(4);
		let mut logged = String::new();
		// "é" is two bytes, so only "aé" fits in the four left, and the "b" after it is not logged.
		budget.append(&mut logged, "aéé");
		assert_eq!(logged, "aé");
		assert!(budget.cut());
		budget.append(&mut logged, "b");
		assert_eq!(logged, "aé");
		assert!(!budget.admit(1));

		let mut budget = LogBudget::with_room(1);
		assert!(!budget.admit(2));
		assert!(!budget.admit(1));
	}

	#[test]
	fn log_budget_counts_new_entries_and_changed_values() {
		let entry_size = std::mem::size_of::<(u32, Option<String>)>();
		let mut budget = LogBudget::with_room(entry_size + 3);
		let mut calls = std::collections::HashMap::new();
		let call = budget.entry(&mut calls, 0).unwrap();
		for _ in 0..3 {
			budget.set(call, "id");
		}
		assert_eq!(call.as_deref(), Some("id"));
		assert!(!budget.cut());
		budget.set(call, "id2");
		assert_eq!(call.as_deref(), Some("id2"));
		assert!(!budget.cut());
		budget.set(call, "long");
		assert_eq!(call.as_deref(), Some("id2"));
		assert!(budget.cut());
		assert!(budget.entry(&mut calls, 0).is_some());
		assert!(budget.entry(&mut calls, 1).is_none());
		assert_eq!(calls.len(), 1);
	}
}

pub trait StreamingUsageReporter: Send {
	fn update(&self, f: &mut dyn FnMut(&mut LLMInfo));
	fn report_usage(&mut self);
}

pub struct StreamingUsageGuard {
	reporter: Box<dyn StreamingUsageReporter>,
}

impl StreamingUsageGuard {
	pub fn new(reporter: Box<dyn StreamingUsageReporter>) -> Self {
		Self { reporter }
	}

	pub fn update(&self, mut f: impl FnMut(&mut LLMInfo)) {
		self.reporter.update(&mut f);
	}

	pub fn report_usage(&mut self) {
		self.reporter.report_usage();
	}
}

impl Default for StreamingUsageGuard {
	fn default() -> Self {
		struct NoopReporter;

		impl StreamingUsageReporter for NoopReporter {
			fn update(&self, _f: &mut dyn FnMut(&mut LLMInfo)) {}
			fn report_usage(&mut self) {}
		}

		Self::new(Box::new(NoopReporter))
	}
}

pub use types::{
	ContentScope, OutputMessage, OutputMessagePart, RequestText, RequestType, ResponseText,
	ResponseType, SimpleChatCompletionMessage, ToolCall,
};

pub fn logged_response_parsing(bytes: &[u8]) -> impl FnOnce(serde_json::Error) -> AIError + '_ {
	|e| {
		const LOGGED_BODY_LIMIT: usize = 1024;
		let body = &bytes[..bytes.len().min(LOGGED_BODY_LIMIT)];
		warn!(
			error = %e,
			body = %String::from_utf8_lossy(body),
			"failed to parse response"
		);
		AIError::ResponseParsing(e)
	}
}

#[derive(thiserror::Error, Debug)]
pub enum AIError {
	#[error("missing field: {0}")]
	MissingField(Strng),
	#[error("model not found")]
	ModelNotFound,
	#[error("message not found")]
	MessageNotFound,
	#[error("response was missing fields")]
	IncompleteResponse,
	#[error("streaming is not currently supported for this provider")]
	StreamingUnsupported,
	#[error("unsupported model")]
	UnsupportedModel,
	#[error("unsupported content")]
	UnsupportedContent,
	#[error("unsupported conversion: {0}")]
	UnsupportedConversion(Strng),
	#[error("request was too large")]
	RequestTooLarge,
	#[error("response was too large")]
	ResponseTooLarge,
	#[error("prompt guard failed")]
	PromptWebhookError,
	#[error("failed to parse {0:?} request: {1}")]
	RequestParsing(InputFormat, serde_json::Error),
	#[error("failed to marshal request: {0}")]
	RequestMarshal(serde_json::Error),
	#[error("failed to parse response: {0}")]
	ResponseParsing(serde_json::Error),
	#[error("invalid response: {0}")]
	InvalidResponse(Strng),
	#[error("failed to marshal response: {0}")]
	ResponseMarshal(serde_json::Error),
	#[error("unsupported content encoding: {0}")]
	UnsupportedEncoding(Strng),
	#[error("failed to decode response: {0}")]
	ResponseDecoding(axum_core::Error),
	#[error("failed to encode response: {0}")]
	Encoding(axum_core::Error),
	#[error("error computing tokens")]
	JoinError(#[from] tokio::task::JoinError),
}

#[apply(schema!)]
#[serde(default)]
pub struct PromptCachingConfig {
	/// Add cache markers to system prompts when supported by the provider.
	#[serde(rename = "cacheSystem")]
	pub cache_system: bool,

	/// Add cache markers to chat messages when supported by the provider.
	#[serde(rename = "cacheMessages")]
	pub cache_messages: bool,

	/// Add cache markers to tool definitions when supported by the provider.
	#[serde(rename = "cacheTools")]
	pub cache_tools: bool,

	/// Minimum prompt size required before cache markers are added.
	#[serde(rename = "minTokens")]
	pub min_tokens: Option<usize>,

	/// Message offset used when choosing where to place cache markers.
	#[serde(rename = "cacheMessageOffset")]
	pub cache_message_offset: usize,
}

impl Default for PromptCachingConfig {
	fn default() -> Self {
		Self {
			cache_system: true,
			cache_messages: true,
			cache_tools: false,
			min_tokens: Some(1024),
			cache_message_offset: 0,
		}
	}
}

#[cfg(test)]
mod token_gap_summary_tests {
	use super::*;

	#[test]
	fn empty_summary_reports_empty() {
		assert!(TokenGapSummary::default().is_empty());
	}

	#[test]
	fn record_buckets_and_sums_correctly() {
		let mut summary = TokenGapSummary::default();
		// Falls in the first bucket (upper bound 0.001).
		summary.record(Duration::from_micros(500));
		// Falls in the last defined bucket (upper bound 2.5).
		summary.record(Duration::from_millis(2000));
		summary.record(Duration::from_millis(2400));
		// Exceeds every defined bucket; goes into the overflow bucket.
		summary.record(Duration::from_secs(10));

		assert!(!summary.is_empty());

		let buckets: Vec<(u64, f64)> = summary.iter().collect();
		assert_eq!(buckets.len(), INTER_CHUNK_LATENCY_BUCKETS.len() + 1);

		// First bucket: one observation of 0.0005s.
		assert_eq!(buckets[0], (1, 0.0005));

		// Last defined bucket (index 13, upper bound 2.5): two observations,
		// mean should be their average.
		let last_defined = buckets[INTER_CHUNK_LATENCY_BUCKETS.len() - 1];
		assert_eq!(last_defined.0, 2);
		assert!((last_defined.1 - 2.2).abs() < 1e-9);

		// Overflow bucket: one observation of 10s.
		let overflow = buckets[INTER_CHUNK_LATENCY_BUCKETS.len()];
		assert_eq!(overflow, (1, 10.0));

		// All other buckets remain untouched.
		for (i, &(count, mean)) in buckets.iter().enumerate() {
			if i == 0
				|| i == INTER_CHUNK_LATENCY_BUCKETS.len() - 1
				|| i == INTER_CHUNK_LATENCY_BUCKETS.len()
			{
				continue;
			}
			assert_eq!(count, 0);
			assert_eq!(mean, 0.0);
		}
	}
}

#[cfg(test)]
mod finish_reason_tests {
	use agent_core::strng;

	use super::*;

	#[test]
	fn unreported_positions_are_error() {
		let mut response = LLMResponse::default();
		response.set_finish_reason(1, strng::new("stop"));
		assert_eq!(
			response.finish_reasons,
			Some(vec![strng::new("error"), strng::new("stop")])
		);
		response.set_finish_reason(0, strng::new("length"));
		assert_eq!(
			response.finish_reasons,
			Some(vec![strng::new("length"), strng::new("stop")])
		);
	}

	#[test]
	fn ignores_out_of_range_index() {
		let mut response = LLMResponse::default();
		response.set_finish_reason(MAX_FINISH_REASONS, strng::new("stop"));
		assert_eq!(response.finish_reasons, None);
	}

	#[test]
	fn buffered_missing_positions_are_error() {
		assert_eq!(
			types::finish_reasons([None, Some("length")]),
			Some(vec![strng::new("error"), strng::new("length")])
		);
		assert_eq!(types::finish_reasons([None::<&str>, None]), None);
	}

	#[test]
	fn responses_nonterminal_status_has_no_finish_reason() {
		assert_eq!(types::responses::finish_reason("queued", None), None);
		assert_eq!(types::responses::finish_reason("in_progress", None), None);
		assert_eq!(
			types::responses::finish_reason("incomplete", Some("max_output_tokens")),
			Some(strng::new("max_output_tokens"))
		);
	}
}
