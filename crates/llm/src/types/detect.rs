use agent_core::prelude::Strng;
use agent_core::strng;
use bytes::Bytes;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::webhook::ResponseChoice;
use crate::{
	AIError, InputFormat, LLMRequest, LLMRequestParams, LLMResponse, RequestType, ResponseType,
	SimpleChatCompletionMessage, StreamingUsageGuard, json, parse,
};

fn lookup<'a, T, const C: usize>(
	value: &'a Value,
	paths: [&[&str]; C],
	f: impl Fn(&'a Value) -> Option<T>,
) -> Option<T> {
	for path in paths {
		if let Some(s) = json::traverse(value, path).and_then(&f) {
			return Some(s);
		}
	}
	None
}

#[derive(Clone, Debug)]
pub enum Request {
	Raw(Bytes),
	Json(serde_json::Value),
	/// A multipart/form-data body, forwarded as-is; `model` comes from its form field.
	Multipart {
		body: Bytes,
		model: Option<String>,
	},
}

impl<'de> Deserialize<'de> for Request {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let v = Value::deserialize(deserializer)?;
		Ok(Request::Json(v))
	}
}

impl Request {
	pub fn new_raw(body: Bytes) -> Self {
		Self::Raw(body)
	}

	pub fn lookup<'a, T, const C: usize>(
		&'a self,
		path: [&[&str]; C],
		f: impl Fn(&'a Value) -> Option<T>,
	) -> Option<T> {
		match &self {
			Self::Raw(_) | Self::Multipart { .. } => None,
			Self::Json(b) => lookup(b, path, f),
		}
	}
}

impl RequestType for Request {
	fn input_format() -> crate::InputFormat {
		crate::InputFormat::Detect(None)
	}
	fn supports_model(&self) -> bool {
		false
	}

	fn body_is_json(&self) -> bool {
		matches!(self, Self::Json(_))
	}

	fn to_value(&self) -> serde_json::Result<serde_json::Value> {
		match self {
			Self::Raw(body) => serde_json::from_slice(body),
			Self::Multipart { .. } => Ok(Value::Null),
			Self::Json(body) => Ok(body.clone()),
		}
	}

	fn model(&mut self) -> &mut Option<String> {
		unimplemented!("model is not available");
	}

	fn prepend_prompts(&mut self, _prompts: Vec<SimpleChatCompletionMessage>) {
		// Not supported
	}

	fn append_prompts(&mut self, _prompts: Vec<SimpleChatCompletionMessage>) {
		// Not supported
	}

	fn to_llm_request(&self, provider: Strng, _tokenize: bool) -> Result<LLMRequest, AIError> {
		Ok(LLMRequest {
			input_format: InputFormat::Detect(None),
			cache_convention: crate::CacheTokenConvention::pending(),
			request_model: match self {
				Self::Multipart { model, .. } => model.as_deref().map(Into::into),
				_ => self.lookup(lookups::MODEL, |v| v.as_str()).map(Into::into),
			}
			.unwrap_or_default(),
			provider,
			streaming: self
				.lookup(lookups::STREAM, |v| v.as_bool())
				.unwrap_or_default(),
			params: LLMRequestParams {
				temperature: self.lookup(lookups::TEMPERATURE, |v| v.as_f64()),
				top_p: self.lookup(lookups::TOP_P, |v| v.as_f64()),
				frequency_penalty: self.lookup(lookups::FREQUENCY_PENALTY, |v| v.as_f64()),
				presence_penalty: self.lookup(lookups::PRESENCE_PENALTY, |v| v.as_f64()),
				seed: self.lookup(lookups::SEED, |v| v.as_i64()),
				max_tokens: self.lookup(lookups::MAX_TOKENS, |v| v.as_u64()),
				encoding_format: self
					.lookup(lookups::ENCODING_FORMAT, |v| v.as_str())
					.map(Into::into),
				dimensions: self.lookup(lookups::DIMENSIONS, |v| v.as_u64()),
				reasoning_effort: self
					.lookup(lookups::REASONING_EFFORT, |v| v.as_str())
					.and_then(crate::ReasoningEffort::parse),
			},
			..Default::default()
		})
	}

	fn get_messages(&self) -> Vec<SimpleChatCompletionMessage> {
		unimplemented!("get_messages is used for prompt guard; prompt guard is disabled for detect.")
	}

	fn set_messages(&mut self, _messages: Vec<SimpleChatCompletionMessage>) {
		unimplemented!("set_messages is used for prompt guard; prompt guard is disabled for detect.")
	}

	fn visit_text_mut(&mut self, _f: &mut dyn FnMut(crate::types::RequestText, &mut String)) {
		unimplemented!("visit_text_mut is used for prompt guard; prompt guard is disabled for detect.")
	}
}

pub fn amend_request_info(llm_info: &mut LLMRequest, path: &str) {
	if path.ends_with(":streamRawPredict")
		|| path.ends_with(":streamGenerateContent")
		|| path.ends_with("/invoke-with-response-stream")
		|| path.ends_with("/converse-stream")
	{
		llm_info.streaming = true;
	}
	if let Some(model) = extract_model_from_path(path) {
		llm_info.request_model = model;
	}
}

/// Returns the path prefix before `/models/`, the model segment, and the method.
pub fn vertex_publisher_model_path(path: &str) -> Option<(&str, &str, &str)> {
	let (prefix, model_and_method) = path.rsplit_once("/models/")?;
	let (_, publisher) = prefix.rsplit_once("/publishers/")?;
	let (model, method) = model_and_method.rsplit_once(':')?;
	if [publisher, model, method]
		.into_iter()
		.any(|segment| segment.is_empty() || segment.contains('/'))
	{
		return None;
	}
	// Vertex's Anthropic count-tokens endpoint carries the model in the body.
	if model == "count-tokens" && matches!(method, "rawPredict" | "streamRawPredict") {
		return None;
	}
	Some((prefix, model, method))
}

/// Returns the path prefix before `/openai/deployments/`, the deployment segment, and the operation.
pub fn azure_deployment_path(path: &str) -> Option<(&str, &str, &str)> {
	let (prefix, rest) = path.split_once("/openai/deployments/")?;
	let (deployment, operation) = rest.split_once('/')?;
	[
		"chat/completions",
		"completions",
		"embeddings",
		"responses",
		"images/generations",
		"images/edits",
		"audio/speech",
		"audio/transcriptions",
		"audio/translations",
	]
	.contains(&operation)
	.then_some((prefix, deployment, operation))
}

pub fn extract_model_from_path(path: &str) -> Option<Strng> {
	let model = if let Some((_, model, _)) = vertex_publisher_model_path(path) {
		Some(model)
	} else if let Some((_, model, _)) = azure_deployment_path(path) {
		Some(model)
	} else if path.ends_with(":streamGenerateContent")
		|| path.ends_with(":generateContent")
		|| path.ends_with(":countTokens")
	{
		// Gemini API: /v1beta/models/{model}:suffix.
		if path.contains("/publishers/") {
			return None;
		}
		path
			.split_once("/models/")
			.and_then(|(_, rest)| rest.split_once(':').map(|(model, _)| model))
	} else if path.ends_with("/invoke-with-response-stream")
		|| path.ends_with("/invoke")
		|| path.ends_with("/converse-stream")
		|| path.ends_with("/converse")
	{
		path
			.split_once("/model/")
			.and_then(|(_, rest)| strip_bedrock_model_suffix(rest))
	} else {
		None
	};
	// Every shape above spans `/`, and the result is interpolated into upstream paths. Percent
	// decoding is what makes this load-bearing: `models/a%2F..%2F..:generateContent` matches an
	// `[^/]+` route regex, so the traversal only appears after this decode.
	model
		.map(|model| strng::new(percent_decode_str(model).decode_utf8_lossy()))
		.filter(|model| crate::model_path::is_safe_resource_name(model))
}

fn strip_bedrock_model_suffix(rest: &str) -> Option<&str> {
	[
		"/invoke-with-response-stream",
		"/invoke",
		"/converse-stream",
		"/converse",
	]
	.into_iter()
	.find_map(|suffix| rest.strip_suffix(suffix))
}

#[cfg(test)]
mod tests {
	use agent_core::strng;

	use super::*;

	fn llm_request() -> LLMRequest {
		LLMRequest {
			input_format: crate::InputFormat::Detect(None),
			cache_convention: crate::CacheTokenConvention::pending(),
			request_model: strng::new("unknown"),
			provider: strng::new("aws.bedrock"),
			..Default::default()
		}
	}

	#[test]
	fn amend_request_info_detects_bedrock_converse_stream_and_decodes_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/model/arn:aws:bedrock:us-east-1:123456789012:application-inference-profile%2Fmy-profile/converse-stream",
		);

		assert!(llm_info.streaming);
		assert_eq!(
			llm_info.request_model,
			"arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/my-profile"
		);
	}

	#[test]
	fn amend_request_info_detects_bedrock_converse_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/model/anthropic.claude-3-5-sonnet-20241022-v2:0/converse",
		);

		assert!(!llm_info.streaming);
		assert_eq!(
			llm_info.request_model,
			"anthropic.claude-3-5-sonnet-20241022-v2:0"
		);
	}

	#[test]
	fn amend_request_info_extracts_vertex_raw_predict_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/projects/hello-world-project/locations/us-east5/publishers/anthropic/models/vertex-detect:rawPredict",
		);

		assert_eq!(llm_info.request_model, "vertex-detect");
		assert!(!llm_info.streaming);
	}

	#[test]
	fn amend_request_info_extracts_bedrock_invoke_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/model/us.anthropic.claude-haiku-4-5-20251001-v1:0/invoke",
		);

		assert_eq!(
			llm_info.request_model,
			"us.anthropic.claude-haiku-4-5-20251001-v1:0"
		);
		assert!(!llm_info.streaming);
	}

	#[test]
	fn amend_request_info_extracts_vertex_stream_raw_predict_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/projects/hello-world-project/locations/us-east5/publishers/anthropic/models/vertex-detect:streamRawPredict",
		);

		assert_eq!(llm_info.request_model, "vertex-detect");
		assert!(llm_info.streaming);
	}

	#[test]
	fn amend_request_info_extracts_vertex_gemini_generate_content_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/projects/hello-world-project/locations/global/publishers/google/models/gemini-2.5-flash:generateContent",
		);

		assert_eq!(llm_info.request_model, "gemini-2.5-flash");
		assert!(!llm_info.streaming);
	}

	#[test]
	fn amend_request_info_extracts_vertex_gemini_stream_generate_content_model() {
		let mut llm_info = llm_request();

		amend_request_info(
			&mut llm_info,
			"/projects/hello-world-project/locations/global/publishers/google/models/gemini-2.5-flash:streamGenerateContent",
		);

		assert_eq!(llm_info.request_model, "gemini-2.5-flash");
		assert!(llm_info.streaming);
	}

	#[test]
	fn extract_model_from_path_handles_bare_gemini_api_paths() {
		assert_eq!(
			extract_model_from_path("/v1beta/models/gemini-2.5-flash:generateContent").as_deref(),
			Some("gemini-2.5-flash")
		);
		assert_eq!(
			extract_model_from_path("/v1beta/models/gemini-2.5-flash:streamGenerateContent").as_deref(),
			Some("gemini-2.5-flash")
		);
		assert_eq!(
			extract_model_from_path("/v1beta/models/gemini-2.5-flash:countTokens").as_deref(),
			Some("gemini-2.5-flash")
		);
	}

	#[test]
	fn extract_model_from_path_handles_azure_deployments() {
		assert_eq!(
			extract_model_from_path("/openai/deployments/gpt-5/chat/completions").as_deref(),
			Some("gpt-5")
		);
		assert_eq!(
			extract_model_from_path("/proxy/openai/deployments/text-embedding-3-small/embeddings")
				.as_deref(),
			Some("text-embedding-3-small")
		);
		assert_eq!(
			extract_model_from_path("/openai/deployments/gpt-5/extensions/chat/completions"),
			None
		);
		assert_eq!(
			extract_model_from_path("/openai/deployments/gpt-5%2F..%2Fx/chat/completions"),
			None
		);
	}

	#[test]
	fn extract_model_from_path_handles_vertex_count_tokens() {
		assert_eq!(
			extract_model_from_path(
				"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:countTokens"
			)
			.as_deref(),
			Some("gemini-2.5-flash")
		);
		assert_eq!(
			extract_model_from_path(
				"/v1/projects/p/locations/us-east5/publishers/anthropic/models/count-tokens:rawPredict"
			),
			None
		);
	}

	#[rstest::rstest]
	#[case::vertex_publisher(
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash/../../../../locations/global/endpoints/openapi/chat/completions:generateContent"
	)]
	#[case::vertex_publisher_encoded(
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash%2F..%2F..%2Fendpoints%2Fopenapi%2Fchat%2Fcompletions:generateContent"
	)]
	#[case::vertex_raw_predict(
		"/v1/projects/p/locations/us-east5/publishers/anthropic/models/claude-sonnet-4-5%2F..%2F..%2Fendpoints%2Fopenapi%2Fchat%2Fcompletions:rawPredict"
	)]
	#[case::bare_gemini("/v1beta/models/gemini-2.5-flash/../../foo:generateContent")]
	#[case::bare_gemini_encoded(
		"/v1beta/models/gemini-2.5-flash%2F..%2F..%2Ffoo:streamGenerateContent"
	)]
	#[case::double_encoded("/v1beta/models/gemini-2.5-flash%252F..%252F..:countTokens")]
	#[case::backslash("/v1beta/models/gemini-2.5-flash%5C..%5C..:generateContent")]
	#[case::empty("/v1beta/models/:generateContent")]
	#[case::whitespace_only("/v1beta/models/%20%20:generateContent")]
	#[case::dot_dot_segment("/v1beta/models/..:generateContent")]
	fn extract_model_from_path_rejects_unsafe_model_segments(#[case] path: &str) {
		// A `/` here reaches the upstream path builders, which interpolate into a single-segment
		// slot; `%2F` is the interesting case because it still matches an `[^/]+` route regex.
		assert_eq!(extract_model_from_path(path), None, "{path}");
	}

	#[test]
	fn extract_model_from_path_keeps_resource_style_names() {
		// The model router percent-encodes `/` in a virtual-model target so it stays one segment
		// (`rewrite_path_model`); decoding it back must not look like traversal.
		assert_eq!(
			extract_model_from_path("/v1beta/models/tunedModels%2Fabc:generateContent").as_deref(),
			Some("tunedModels/abc")
		);
		assert_eq!(
			extract_model_from_path("/v1beta/models/models%2Fgemini-2.5-flash:countTokens").as_deref(),
			Some("models/gemini-2.5-flash")
		);
	}

	#[test]
	fn to_llm_response_extracts_gemini_native_usage() {
		let resp = Response::Json(serde_json::json!({
			"candidates": [{
				"content": {
					"role": "model",
					"parts": [{"text": "Hello!"}]
				},
				"finishReason": "STOP"
			}],
			"usageMetadata": {
				"promptTokenCount": 8,
				"candidatesTokenCount": 14,
				"totalTokenCount": 22
			},
			"modelVersion": "gemini-2.5-flash"
		}));

		let llm_response = resp.to_llm_response(crate::LogContentFields::default());

		assert_eq!(llm_response.input_tokens, Some(8));
		assert_eq!(llm_response.output_tokens, Some(14));
		assert_eq!(llm_response.total_tokens, Some(22));
	}

	#[test]
	fn to_llm_response_extracts_gemini_cloud_code_usage() {
		// Cloud Code (cloudcode-pa.googleapis.com) serves generateContent with the
		// whole Gemini payload nested under a `response` key, so the unwrapped
		// `usageMetadata` paths miss and usage is silently dropped.
		let resp = Response::Json(serde_json::json!({
			"response": {
				"candidates": [{
					"content": {
						"role": "model",
						"parts": [{"text": "Hello!"}]
					}
				}],
				"usageMetadata": {
					"promptTokenCount": 30460,
					"candidatesTokenCount": 3,
					"totalTokenCount": 30550,
					"thoughtsTokenCount": 87
				},
				"modelVersion": "gemini-3.6-flash"
			},
			"traceId": "fb9dce3e019159b5"
		}));

		let llm_response = resp.to_llm_response(crate::LogContentFields::default());

		assert_eq!(llm_response.input_tokens, Some(30460));
		assert_eq!(llm_response.output_tokens, Some(3));
		assert_eq!(llm_response.total_tokens, Some(30550));
	}

	#[test]
	fn to_llm_response_extracts_mistral_ocr_page_count() {
		// Mistral Document AI bills pages, not tokens
		let resp = Response::Json(serde_json::json!({
			"pages": [
				{"index": 0, "markdown": "# Title", "images": [], "dimensions": {"dpi": 200}},
				{"index": 1, "markdown": "body", "images": [], "dimensions": {"dpi": 200}}
			],
			"model": "mistral-ocr-latest",
			"usage_info": {
				"pages_processed": 2,
				"doc_size_bytes": 145349
			}
		}));

		let llm_response = resp.to_llm_response(crate::LogContentFields::default());

		assert_eq!(llm_response.pages, Some(2));
		assert_eq!(llm_response.input_tokens, None);
		assert_eq!(llm_response.output_tokens, None);
		assert_eq!(llm_response.total_tokens, None);
	}

	#[test]
	fn amend_from_stream_response_reports_usage_once_output_is_known() {
		use std::sync::{Arc, Mutex};

		// Mirrors the gateway reporter: only the first report_usage call is acted on.
		struct FirstReport {
			info: Arc<Mutex<crate::LLMInfo>>,
			reported: Arc<Mutex<Option<crate::LLMResponse>>>,
		}
		impl crate::StreamingUsageReporter for FirstReport {
			fn update(&self, f: &mut dyn FnMut(&mut crate::LLMInfo)) {
				f(&mut self.info.lock().unwrap())
			}
			fn report_usage(&mut self) {
				let mut reported = self.reported.lock().unwrap();
				if reported.is_none() {
					*reported = Some(self.info.lock().unwrap().response.clone());
				}
			}
		}

		let info = Arc::new(Mutex::new(crate::LLMInfo::new(
			llm_request(),
			LLMResponse::default(),
		)));
		let reported = Arc::new(Mutex::new(None));
		let mut log = StreamingUsageGuard::new(Box::new(FirstReport {
			info: info.clone(),
			reported: reported.clone(),
		}));

		for event in [
			serde_json::json!({"type": "message_start", "message": {"model": "claude-haiku-4-5", "usage": {"input_tokens": 15, "output_tokens": 1, "service_tier": "standard", "speed": "fast"}}}),
			serde_json::json!({"type": "message_delta", "usage": {"output_tokens": 21}}),
		] {
			amend_from_stream_response(&mut log, &StreamResponse { rest: event });
		}

		let reported = reported.lock().unwrap().clone().expect("usage reported");
		assert_eq!(reported.input_tokens, Some(15));
		assert_eq!(reported.output_tokens, Some(21));
		assert_eq!(reported.total_tokens, Some(36));
		assert_eq!(reported.service_tier.as_deref(), Some("fast"));
	}
}

#[derive(Debug, Clone)]
pub enum Response {
	Raw(Bytes),
	Json(serde_json::Value),
}
impl Response {
	pub fn new_raw(body: Bytes) -> Self {
		Self::Raw(body)
	}
	pub fn lookup<'a, T, const C: usize>(
		&'a self,
		path: [&[&str]; C],
		f: impl Fn(&'a Value) -> Option<T>,
	) -> Option<T> {
		match &self {
			Self::Raw(_) => None,
			Self::Json(b) => lookup(b, path, f),
		}
	}
}

mod lookups {
	pub const MODEL: [&[&str]; 3] = [&["model"], &["message", "model"], &["interaction", "model"]];
	pub const TEMPERATURE: [&[&str]; 1] = [&["temperature"]];
	pub const STREAM: [&[&str]; 1] = [&["stream"]];
	pub const TOP_P: [&[&str]; 1] = [&["top_p"]];
	pub const FREQUENCY_PENALTY: [&[&str]; 1] = [&["frequency_penalty"]];
	pub const PRESENCE_PENALTY: [&[&str]; 1] = [&["presence_penalty"]];
	pub const SEED: [&[&str]; 1] = [&["seed"]];
	pub const MAX_TOKENS: [&[&str]; 2] = [&["max_completion_tokens"], &["max_tokens"]];
	pub const ENCODING_FORMAT: [&[&str]; 1] = [&["encoding_format"]];
	pub const DIMENSIONS: [&[&str]; 1] = [&["dimensions"]];
	pub const REASONING_EFFORT: [&[&str]; 5] = [
		// Completions
		&["reasoning_effort"],
		// Responses
		&["reasoning", "effort"],
		// Messages
		&["output_config", "effort"],
		// Gemini
		&["generationConfig", "thinkingConfig", "thinkingLevel"],
		// Gemini / Vertex Interactions
		&["generation_config", "thinking_level"],
	];
	pub const USAGE_INPUT_TOKENS: [&[&str]; 11] = [
		&["usage", "input_tokens"],
		&["message", "usage", "input_tokens"],
		// Responses streaming
		&["response", "usage", "input_tokens"],
		&["usage", "prompt_tokens"],
		// Bedrock converse
		&["usage", "inputTokens"],
		// Bedrock invoke
		&["metadata", "usage", "inputTokens"],
		// Bedrock invoke stream, any model format
		&["amazon-bedrock-invocationMetrics", "inputTokenCount"],
		// Gemini generateContent
		&["usageMetadata", "promptTokenCount"],
		// Gemini generateContent via Cloud Code, which wraps the payload in a
		// `response` envelope
		&["response", "usageMetadata", "promptTokenCount"],
		// Gemini / Vertex Interactions
		&["usage", "total_input_tokens"],
		&["interaction", "usage", "total_input_tokens"],
	];
	pub const USAGE_OUTPUT_TOKENS: [&[&str]; 10] = [
		&["usage", "output_tokens"],
		// Responses streaming
		&["response", "usage", "output_tokens"],
		&["usage", "completion_tokens"],
		// Bedrock converse
		&["usage", "outputTokens"],
		// Bedrock invoke
		&["metadata", "usage", "outputTokens"],
		// Bedrock invoke stream, any model format
		&["amazon-bedrock-invocationMetrics", "outputTokenCount"],
		// Gemini generateContent
		&["usageMetadata", "candidatesTokenCount"],
		// Gemini generateContent via Cloud Code
		&["response", "usageMetadata", "candidatesTokenCount"],
		// Gemini / Vertex Interactions
		&["usage", "total_output_tokens"],
		&["interaction", "usage", "total_output_tokens"],
	];
	pub const USAGE_TOTAL_TOKENS: [&[&str]; 5] = [
		&["usage", "total_tokens"],
		// Bedrock converse
		&["usage", "totalTokens"],
		// Gemini generateContent
		&["usageMetadata", "totalTokenCount"],
		// Gemini generateContent via Cloud Code
		&["response", "usageMetadata", "totalTokenCount"],
		// Gemini / Vertex Interactions streaming
		&["interaction", "usage", "total_tokens"],
	];
	pub const PAGES: [&[&str]; 1] = [&["usage_info", "pages_processed"]];
	pub const INPUT_IMAGE_TOKENS: [&[&str]; 1] = [&["usage", "input_tokens_details", "image_tokens"]];
	pub const INPUT_TEXT_TOKENS: [&[&str]; 2] = [
		&["usage", "input_tokens_details", "text_tokens"],
		// Audio transcriptions
		&["usage", "input_token_details", "text_tokens"],
	];
	pub const INPUT_AUDIO_TOKENS: [&[&str]; 2] = [
		&["usage", "prompt_tokens_details", "audio_tokens"],
		// Audio transcriptions
		&["usage", "input_token_details", "audio_tokens"],
	];
	pub const AUDIO_SECONDS: [&[&str]; 3] = [
		// OpenAI `usage.type: duration`, OpenRouter
		&["usage", "seconds"],
		// Mistral
		&["usage", "prompt_audio_seconds"],
		// Transcription verbose_json, which may omit usage
		&["duration"],
	];
	pub const OUTPUT_IMAGE_TOKENS: [&[&str]; 1] =
		[&["usage", "output_tokens_details", "image_tokens"]];
	pub const OUTPUT_TEXT_TOKENS: [&[&str]; 1] = [&["usage", "output_tokens_details", "text_tokens"]];
	pub const OUTPUT_AUDIO_TOKENS: [&[&str]; 1] =
		[&["usage", "completion_tokens_details", "audio_tokens"]];
	pub const REASONING: [&[&str]; 5] = [
		// Responses
		&["usage", "output_tokens_details", "reasoning_tokens"],
		// Responses streaming
		&[
			"response",
			"usage",
			"output_tokens_details",
			"reasoning_tokens",
		],
		// Completions
		&["usage", "completion_tokens_details", "reasoning_tokens"],
		// Gemini / Vertex Interactions
		&["usage", "total_thought_tokens"],
		&["interaction", "usage", "total_thought_tokens"],
	];
	pub const CACHE_CREATION_INPUT_TOKENS: [&[&str]; 8] = [
		// Responses
		&["usage", "input_tokens_details", "cache_write_tokens"],
		// Responses streaming
		&[
			"response",
			"usage",
			"input_tokens_details",
			"cache_write_tokens",
		],
		// Completions
		&["usage", "prompt_tokens_details", "cache_write_tokens"],
		// Provider-specific compatibility fields
		&["usage", "cache_creation_input_tokens"],
		&["message", "usage", "cache_creation_input_tokens"],
		&["usage", "cacheWriteInputTokens"],
		// Bedrock invoke
		&["metadata", "usage", "cacheWriteInputTokensCount"],
		&[
			"amazon-bedrock-invocationMetrics",
			"cacheWriteInputTokenCount",
		],
	];
	pub const CACHE_CREATION_12H_INPUT_TOKENS: [&[&str]; 2] = [
		// Responses
		&[
			"usage",
			"input_tokens_details",
			"cache_write_tokens_details",
			"ttl_12h_tokens",
		],
		// Responses streaming
		&[
			"response",
			"usage",
			"input_tokens_details",
			"cache_write_tokens_details",
			"ttl_12h_tokens",
		],
	];
	pub const CACHED_INPUT_TOKENS: [&[&str]; 10] = [
		// Message
		&["usage", "cache_read_input_tokens"],
		&["message", "usage", "cache_read_input_tokens"],
		// Responses
		&["usage", "input_tokens_details", "cached_tokens"],
		// Responses streaming
		&["response", "usage", "input_tokens_details", "cached_tokens"],
		// Completions
		&["usage", "prompt_tokens_details", "cached_tokens"],
		&["usage", "cacheReadInputTokens"],
		// Bedrock invoke
		&["metadata", "usage", "cacheReadInputTokenCount"],
		&[
			"amazon-bedrock-invocationMetrics",
			"cacheReadInputTokenCount",
		],
		// Gemini / Vertex Interactions
		&["usage", "total_cached_tokens"],
		&["interaction", "usage", "total_cached_tokens"],
	];
	pub const SERVICE_TIER: [&[&str]; 5] = [
		// Completions
		&["service_tier"],
		&["response", "service_tier"],
		// Messages
		&["usage", "service_tier"],
		&["message", "usage", "service_tier"],
		// Gemini / Vertex Interactions streaming
		&["interaction", "service_tier"],
	];
	// Messages fast mode; takes precedence over SERVICE_TIER when "fast".
	pub const SPEED: [&[&str]; 2] = [&["usage", "speed"], &["message", "usage", "speed"]];
}

impl<'de> Deserialize<'de> for Response {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let v = Value::deserialize(deserializer)?;
		Ok(Response::Json(v))
	}
}

impl ResponseType for Response {
	fn to_llm_response(&self, _log_content: crate::LogContentFields) -> LLMResponse {
		let input_tokens = self.lookup(lookups::USAGE_INPUT_TOKENS, |v| v.as_u64());
		let output_tokens = self.lookup(lookups::USAGE_OUTPUT_TOKENS, |v| v.as_u64());
		let total_tokens = self.lookup(lookups::USAGE_TOTAL_TOKENS, |v| v.as_u64());
		crate::LLMResponse {
			cache_creation_1h_input_tokens: None,
			cache_creation_12h_input_tokens: self
				.lookup(lookups::CACHE_CREATION_12H_INPUT_TOKENS, |v| v.as_u64()),
			count_tokens: None, // We never tokenize these, so always empty
			input_tokens,
			input_image_tokens: self.lookup(lookups::INPUT_IMAGE_TOKENS, |v| v.as_u64()),
			input_text_tokens: self.lookup(lookups::INPUT_TEXT_TOKENS, |v| v.as_u64()),
			input_audio_tokens: self.lookup(lookups::INPUT_AUDIO_TOKENS, |v| v.as_u64()),
			output_tokens,
			output_image_tokens: self.lookup(lookups::OUTPUT_IMAGE_TOKENS, |v| v.as_u64()),
			output_text_tokens: self.lookup(lookups::OUTPUT_TEXT_TOKENS, |v| v.as_u64()),
			output_audio_tokens: self.lookup(lookups::OUTPUT_AUDIO_TOKENS, |v| v.as_u64()),
			total_tokens: total_tokens.or_else(|| Some(input_tokens? + output_tokens?)),
			pages: self.lookup(lookups::PAGES, |v| v.as_u64()),
			audio_seconds: self.lookup(lookups::AUDIO_SECONDS, |v| v.as_f64()),
			reasoning_tokens: self.lookup(lookups::REASONING, |v| v.as_u64()),
			cache_creation_input_tokens: self
				.lookup(lookups::CACHE_CREATION_INPUT_TOKENS, |v| v.as_u64()),
			cached_input_tokens: self.lookup(lookups::CACHED_INPUT_TOKENS, |v| v.as_u64()),
			service_tier: self
				.lookup(lookups::SPEED, |v| v.as_str().filter(|s| *s == "fast"))
				.or_else(|| self.lookup(lookups::SERVICE_TIER, |v| v.as_str()))
				.map(Into::into),
			provider_model: self.lookup(lookups::MODEL, |v| v.as_str()).map(Into::into),
			served_model: None,
			response_id: None,
			finish_reasons: None,
			completion: None,
			output_messages: None,
			usage_lines: Vec::new(),
			// TODO: we could probably derive this
			first_token: None,
			last_token_at: None,
			inter_chunk_latencies: crate::TokenGapSummary::default(),
		}
	}

	fn to_webhook_choices(&self) -> Vec<ResponseChoice> {
		unimplemented!(
			"to_webhook_choices is used for prompt guard; prompt guard is disabled for detect."
		)
	}

	fn set_webhook_choices(&mut self, _resp: Vec<ResponseChoice>) -> anyhow::Result<()> {
		unimplemented!(
			"set_webhook_choices is used for prompt guard; prompt guard is disabled for detect."
		)
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		match self {
			Self::Raw(bytes) => Ok(bytes.to_vec()),
			Self::Json(v) => Ok(serde_json::to_vec(v)?),
		}
	}

	fn visit_text_mut(&mut self, _f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
		unimplemented!("visit_text_mut is used for prompt guard; prompt guard is disabled for detect.")
	}
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct StreamResponse {
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl StreamResponse {
	fn set_if<'a, T: Copy, const C: usize>(
		&'a self,
		log: &StreamingUsageGuard,
		paths: [&[&str]; C],
		cvt: impl Fn(&'a Value) -> Option<T>,
		apply: impl Fn(&mut crate::LLMInfo, T),
	) -> Option<T> {
		if let Some(res) = lookup(&self.rest, paths, cvt) {
			log.update(|l| apply(l, res));
			Some(res)
		} else {
			None
		}
	}
}

pub fn amend_from_stream_response(log: &mut StreamingUsageGuard, f: &StreamResponse) {
	let input_tokens = f.set_if(
		log,
		lookups::USAGE_INPUT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.input_tokens = Some(v),
	);
	let output_tokens = f.set_if(
		log,
		lookups::USAGE_OUTPUT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.output_tokens = Some(v),
	);
	let _input_image_tokens = f.set_if(
		log,
		lookups::INPUT_IMAGE_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.input_image_tokens = Some(v),
	);
	let _input_text_tokens = f.set_if(
		log,
		lookups::INPUT_TEXT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.input_text_tokens = Some(v),
	);
	let _input_audio_tokens = f.set_if(
		log,
		lookups::INPUT_AUDIO_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.input_audio_tokens = Some(v),
	);
	let _output_image_tokens = f.set_if(
		log,
		lookups::OUTPUT_IMAGE_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.output_image_tokens = Some(v),
	);
	let _output_text_tokens = f.set_if(
		log,
		lookups::OUTPUT_TEXT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.output_text_tokens = Some(v),
	);
	let _output_audio_tokens = f.set_if(
		log,
		lookups::OUTPUT_AUDIO_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.output_audio_tokens = Some(v),
	);
	let audio_seconds = f.set_if(
		log,
		lookups::AUDIO_SECONDS,
		|v| v.as_f64(),
		|l, v| l.response.audio_seconds = Some(v),
	);
	let total_tokens = f.set_if(
		log,
		lookups::USAGE_TOTAL_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.total_tokens = Some(v),
	);
	let _reasoning_tokens = f.set_if(
		log,
		lookups::REASONING,
		|v| v.as_u64(),
		|l, v| l.response.reasoning_tokens = Some(v),
	);
	let _cache_creation_input_tokens = f.set_if(
		log,
		lookups::CACHE_CREATION_INPUT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.cache_creation_input_tokens = Some(v),
	);
	let _cache_creation_12h_input_tokens = f.set_if(
		log,
		lookups::CACHE_CREATION_12H_INPUT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.cache_creation_12h_input_tokens = Some(v),
	);
	let _cached_input_tokens = f.set_if(
		log,
		lookups::CACHED_INPUT_TOKENS,
		|v| v.as_u64(),
		|l, v| l.response.cached_input_tokens = Some(v),
	);
	let _provider_model = f.set_if(
		log,
		lookups::MODEL,
		|v| v.as_str(),
		|l, v| l.response.provider_model = Some(v.into()),
	);
	f.set_if(
		log,
		lookups::SERVICE_TIER,
		|v| v.as_str(),
		|l, v| l.response.service_tier = Some(v.into()),
	);
	f.set_if(
		log,
		lookups::SPEED,
		|v| v.as_str().filter(|s| *s == "fast"),
		|l, v| l.response.service_tier = Some(v.into()),
	);
	// Input and output may arrive in different events (Anthropic sends input in message_start and
	// output in message_delta), so derive the total from the accumulated values.
	if total_tokens.is_none() && (input_tokens.is_some() || output_tokens.is_some()) {
		log.update(|l| {
			if let (Some(input), Some(output)) = (l.response.input_tokens, l.response.output_tokens) {
				l.response.total_tokens = Some(input + output);
			}
		});
	}
	// Reporting usage is one-shot, so wait until output is known; reporting on input alone (e.g.
	// Anthropic message_start) would drop the output tokens. Drop reports if this never happens.
	if output_tokens.is_some() || total_tokens.is_some() || audio_seconds.is_some() {
		log.report_usage();
	}
}

pub fn passthrough_stream(
	mut log: StreamingUsageGuard,
	resp: agent_http::Response,
) -> agent_http::Response {
	let buffer_limit = agent_http::response_buffer_limit(&resp);
	resp.map(|b| {
		parse::sse::permissive_json_passthrough::<StreamResponse>(b, buffer_limit, move |f| match f {
			Some(Ok(f)) => amend_from_stream_response(&mut log, &f),
			Some(Err(e)) => debug!("failed to parse streaming response: {e}"),
			None => {},
		})
	})
}

pub fn passthrough_aws_stream(
	mut log: StreamingUsageGuard,
	resp: agent_http::Response,
) -> agent_http::Response {
	use base64::Engine;
	let buffer_limit = agent_http::response_buffer_limit(&resp);
	resp.map(|b| {
		parse::aws_sse::inspect(b, buffer_limit, move |msg| {
			if let Ok(parsed) = serde_json::from_slice::<StreamResponse>(msg.payload()) {
				// Unfortunately bedrock invoke double-nests the actual content in an inner `bytes` key base64 encoded.
				if let Some(obj) = parsed.rest.as_object()
					&& obj.len() <= 2
					&& let Some(serde_json::Value::String(s)) = obj.get("bytes")
					&& let Ok(by) = base64::prelude::BASE64_STANDARD.decode(s)
					&& let Ok(v) = serde_json::from_slice(by.as_slice())
				{
					let ns = crate::types::detect::StreamResponse { rest: v };
					amend_from_stream_response(&mut log, &ns);
				} else {
					amend_from_stream_response(&mut log, &parsed);
				}
			}
		})
	})
}
