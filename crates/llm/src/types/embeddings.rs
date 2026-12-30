use agent_core::prelude::Strng;
use agent_core::strng;
use serde::{Deserialize, Serialize};

use crate::types::RequestType;
use crate::{
	AIError, InputFormat, LLMRequest, LLMRequestParams, SimpleChatCompletionMessage, json,
};

fn default_object() -> String {
	"list".to_string()
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Response {
	#[serde(default = "default_object")]
	pub object: String,
	#[serde(default)]
	pub model: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Default, Deserialize, Clone, Serialize)]
pub struct Usage {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt_tokens: Option<u32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub total_tokens: Option<u32>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Request {
	pub model: Option<String>,
	pub input: serde_json::Value,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub user: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub encoding_format: Option<typed::EncodingFormat>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub dimensions: Option<u32>,

	// Everything else - passthrough
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl TryInto<typed::Request> for &Request {
	type Error = AIError;

	fn try_into(self) -> Result<typed::Request, Self::Error> {
		json::convert::<_, typed::Request>(self).map_err(AIError::RequestMarshal)
	}
}

impl RequestType for Request {
	fn input_format() -> crate::InputFormat {
		crate::InputFormat::Embeddings
	}
	fn body_is_json(&self) -> bool {
		true
	}
	fn model(&mut self) -> &mut Option<String> {
		&mut self.model
	}

	fn to_value(&self) -> serde_json::Result<serde_json::Value> {
		serde_json::to_value(self)
	}

	fn prepend_prompts(&mut self, _prompts: Vec<SimpleChatCompletionMessage>) {
		// Ignored
	}

	fn append_prompts(&mut self, _prompts: Vec<SimpleChatCompletionMessage>) {
		// Ignored
	}

	fn to_llm_request(&self, provider: Strng, _tokenize: bool) -> Result<LLMRequest, AIError> {
		let model = strng::new(self.model.as_deref().unwrap_or_default());
		Ok(LLMRequest {
			input_format: InputFormat::Embeddings,
			cache_convention: crate::CacheTokenConvention::pending(),
			request_model: model,
			provider,
			params: LLMRequestParams {
				temperature: None,
				top_p: None,
				frequency_penalty: None,
				presence_penalty: None,
				seed: None,
				max_tokens: None,
				encoding_format: self.encoding_format.as_ref().map(|f| match f {
					typed::EncodingFormat::Base64 => strng::literal!("base64"),
					typed::EncodingFormat::Float => strng::literal!("float"),
				}),
				dimensions: self.dimensions.map(|d| d as u64),
				reasoning_effort: None,
			},
			..Default::default()
		})
	}

	fn get_messages(&self) -> Vec<SimpleChatCompletionMessage> {
		unimplemented!("get_messages is used for prompt guard; prompt guard is disable for embeddings.")
	}

	fn set_messages(&mut self, _messages: Vec<SimpleChatCompletionMessage>) {
		unimplemented!("set_messages is used for prompt guard; prompt guard is disable for embeddings.")
	}

	fn visit_text_mut(&mut self, _f: &mut dyn FnMut(crate::types::RequestText, &mut String)) {
		unimplemented!(
			"visit_text_mut is used for prompt guard; prompt guard is disable for embeddings."
		)
	}
}

impl crate::types::ResponseType for Response {
	fn to_llm_response(&self, _log_content: crate::LogContentFields) -> crate::LLMResponse {
		crate::LLMResponse {
			input_tokens: self
				.usage
				.as_ref()
				.and_then(|u| u.prompt_tokens.or(u.total_tokens))
				.map(u64::from),
			input_image_tokens: None,
			input_text_tokens: None,
			input_audio_tokens: None,
			total_tokens: self
				.usage
				.as_ref()
				.and_then(|u| u.total_tokens.or(u.prompt_tokens))
				.map(u64::from),
			output_tokens: None,
			output_image_tokens: None,
			output_text_tokens: None,
			output_audio_tokens: None,
			service_tier: None,
			provider_model: Some(strng::new(&self.model)),
			..Default::default()
		}
	}

	fn to_webhook_choices(&self) -> Vec<crate::webhook::ResponseChoice> {
		vec![]
	}

	fn set_webhook_choices(
		&mut self,
		_resp: Vec<crate::webhook::ResponseChoice>,
	) -> anyhow::Result<()> {
		Ok(())
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		serde_json::to_vec(self)
	}

	fn visit_text_mut(&mut self, _f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {}
}

/// 'typed' provides a strictly-typed internal representation of the OpenAI embeddings API.
/// This is used as a normalization bridge for non-OpenAI providers (e.g. Bedrock, Vertex).
/// These providers are converted into these typed structs first to ensure validity,
/// and then converted back to the top-level passthrough-preserving structs for the client.
pub mod typed {
	use serde::{Deserialize, Serialize};

	#[derive(Debug, Serialize, Default, Clone, Copy, PartialEq, Deserialize)]
	#[serde(rename_all = "lowercase")]
	pub enum EncodingFormat {
		#[default]
		Float,
		Base64,
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	pub struct Request {
		pub model: String,
		pub input: EmbeddingInput,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub user: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub encoding_format: Option<EncodingFormat>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub dimensions: Option<u32>,
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	#[serde(untagged)]
	pub enum EmbeddingInput {
		String(String),
		Array(Vec<String>),
	}

	impl EmbeddingInput {
		pub fn as_strings(&self) -> Vec<String> {
			match self {
				EmbeddingInput::String(s) => vec![s.clone()],
				EmbeddingInput::Array(arr) => arr.clone(),
			}
		}

		pub fn first(&self) -> Option<&str> {
			match self {
				EmbeddingInput::String(s) => Some(s),
				EmbeddingInput::Array(arr) => arr.first().map(|s| s.as_str()),
			}
		}
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	pub struct Response {
		pub object: String,
		pub model: String,
		pub data: Vec<Embedding>,
		pub usage: Usage,
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	pub struct Embedding {
		pub index: u32,
		pub object: String,
		pub embedding: Vec<f32>,
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	pub struct Usage {
		pub prompt_tokens: u32,
		pub total_tokens: u32,
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::types::ResponseType;

	#[test]
	fn voyage_response_without_prompt_tokens() {
		let raw = r#"{
			"object": "list",
			"data": [
				{
					"object": "embedding",
					"embedding": [0.1, -0.2, 0.3],
					"index": 0
				}
			],
			"model": "voyage-3-lite",
			"usage": {
				"total_tokens": 8
			}
		}"#;

		let resp: Response = serde_json::from_str(raw).unwrap();
		let usage = resp.usage.as_ref().unwrap();
		assert_eq!(usage.prompt_tokens, None);
		assert_eq!(usage.total_tokens, Some(8));

		let llm_resp = resp.to_llm_response(crate::LogContentFields::default());
		assert_eq!(llm_resp.input_tokens, Some(8));
		assert_eq!(llm_resp.total_tokens, Some(8));
		assert_eq!(llm_resp.output_tokens, None);
		assert_eq!(llm_resp.provider_model.as_deref(), Some("voyage-3-lite"));

		let info = crate::LLMInfo::new(
			LLMRequest {
				input_format: InputFormat::Embeddings,
				cache_convention: crate::CacheTokenConvention::pending(),
				request_model: strng::literal!("voyage-3-lite"),
				provider: strng::literal!("openai"),
				..Default::default()
			},
			llm_resp,
		);
		assert_eq!(info.normalized_input_tokens(), Some(8));

		let serialized: serde_json::Value =
			serde_json::from_slice(&ResponseType::serialize(&resp).unwrap()).unwrap();
		assert_eq!(serialized["usage"], json!({"total_tokens": 8}));
	}

	#[test]
	fn usage_variants_map_tokens_and_roundtrip() {
		let parse = |usage_field: &str| {
			let raw =
				format!(r#"{{"object":"list","data":[],"model":"text-embedding-3-small"{usage_field}}}"#);
			let resp: Response = serde_json::from_str(&raw).unwrap();
			let llm_resp = resp.to_llm_response(crate::LogContentFields::default());
			let serialized: serde_json::Value =
				serde_json::from_slice(&ResponseType::serialize(&resp).unwrap()).unwrap();
			(llm_resp, serialized)
		};

		let (both, serialized) = parse(r#","usage":{"prompt_tokens":5,"total_tokens":8}"#);
		assert_eq!(both.input_tokens, Some(5));
		assert_eq!(both.total_tokens, Some(8));
		assert_eq!(
			serialized["usage"],
			json!({"prompt_tokens": 5, "total_tokens": 8})
		);

		let (prompt_only, serialized) = parse(r#","usage":{"prompt_tokens":8}"#);
		assert_eq!(prompt_only.input_tokens, Some(8));
		assert_eq!(prompt_only.total_tokens, Some(8));
		assert_eq!(serialized["usage"], json!({"prompt_tokens": 8}));

		let (null_prompt, serialized) = parse(r#","usage":{"prompt_tokens":null,"total_tokens":8}"#);
		assert_eq!(null_prompt.input_tokens, Some(8));
		assert_eq!(null_prompt.total_tokens, Some(8));
		assert_eq!(serialized["usage"], json!({"total_tokens": 8}));

		let (empty, serialized) = parse(r#","usage":{}"#);
		assert_eq!(empty.input_tokens, None);
		assert_eq!(empty.total_tokens, None);
		assert_eq!(serialized["usage"], json!({}));

		let (absent, serialized) = parse("");
		assert_eq!(absent.input_tokens, None);
		assert_eq!(absent.total_tokens, None);
		assert!(serialized.get("usage").is_none());

		let (extra, serialized) = parse(r#","usage":{"total_tokens":8,"extra_tokens":2}"#);
		assert_eq!(extra.input_tokens, Some(8));
		assert_eq!(extra.total_tokens, Some(8));
		assert_eq!(
			serialized["usage"],
			json!({"total_tokens": 8, "extra_tokens": 2})
		);
	}
}
