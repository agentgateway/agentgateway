use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use agent_core::strng;
use http::Response;
use rand::RngExt;

use crate::AIError;
use crate::conversion::ir::responses::ReasoningCarrier;
use crate::types::{bedrock, responses};

#[cfg(test)]
#[path = "bedrock_tests.rs"]
mod tests;

/// Bedrock Converse `toolSpec.name` length limit.
pub const BEDROCK_TOOL_NAME_MAX_LEN: usize = 64;

/// Serialized Bedrock request body plus any tool-name remapping applied for that request.
#[derive(Debug)]
pub struct BedrockRequest {
	pub body: Vec<u8>,
	pub tool_name_map: BedrockToolNameMap,
	pub namespaces: super::namespace_tools::NamespaceToolMap,
}

/// Per-request mapping between client tool names and Bedrock-safe tool names.
#[derive(Debug, Clone, Default)]
pub struct BedrockToolNameMap {
	forward: HashMap<String, String>,
	reply: crate::conversion::ir::ReplyPlan,
}

impl BedrockToolNameMap {
	pub fn is_empty(&self) -> bool {
		self.reply.tool_names.is_empty()
	}

	/// Return the Bedrock-safe name for `original`, registering a reverse mapping when sanitized.
	pub fn register(&mut self, original: &str) -> String {
		let original = if original.is_empty() {
			"tool".to_string()
		} else {
			original.to_string()
		};
		if let Some(mapped) = self.forward.get(&original) {
			return mapped.clone();
		}

		if is_valid_bedrock_tool_name(&original) && !self.forward.values().any(|used| used == &original)
		{
			self.forward.insert(original.clone(), original.clone());
			return original;
		}

		let sanitized = make_valid_bedrock_tool_name(&original, self.forward.values());
		self.forward.insert(original.clone(), sanitized.clone());
		if sanitized != original {
			self.reply.tool_names.insert(sanitized.clone(), original);
		}
		sanitized
	}

	/// Restore the client-facing tool name from a Bedrock response.
	pub fn restore(&self, sanitized: &str) -> String {
		self.reply.restore_tool_name(sanitized).to_owned()
	}
}

fn is_valid_bedrock_tool_name(name: &str) -> bool {
	!name.is_empty()
		&& name.len() <= BEDROCK_TOOL_NAME_MAX_LEN
		&& name
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn sanitize_bedrock_tool_name_chars(name: &str) -> String {
	let mut out = String::with_capacity(name.len());
	for c in name.chars() {
		if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
			out.push(c);
		} else {
			out.push('_');
		}
	}
	if out.is_empty() {
		"tool".to_string()
	} else {
		out
	}
}

fn make_valid_bedrock_tool_name<'a>(
	original: &str,
	used: impl Iterator<Item = &'a String> + Clone,
) -> String {
	let base = sanitize_bedrock_tool_name_chars(original);
	if base.len() <= BEDROCK_TOOL_NAME_MAX_LEN && !used.clone().any(|used| used == &base) {
		return base;
	}

	let mut hasher = std::collections::hash_map::DefaultHasher::new();
	original.hash(&mut hasher);
	let hash = format!("{:06x}", hasher.finish() & 0xFFFFFF);
	let prefix_len = BEDROCK_TOOL_NAME_MAX_LEN - 7;
	let prefix: String = base.chars().take(prefix_len).collect();
	let mut candidate = format!("{prefix}_{hash}");

	let mut counter = 0u32;
	while used.clone().any(|used| used == &candidate) {
		counter += 1;
		let suffix = format!("_{counter:x}");
		let trim = BEDROCK_TOOL_NAME_MAX_LEN.saturating_sub(suffix.len());
		candidate = format!(
			"{}{}",
			candidate.chars().take(trim).collect::<String>(),
			suffix
		);
	}
	candidate
}

fn restore_tool_name(map: Option<&BedrockToolNameMap>, name: &str) -> String {
	map
		.map(|m| m.restore(name))
		.unwrap_or_else(|| name.to_string())
}

fn responses_output_status(stop_reason: &bedrock::StopReason) -> responses::typed::OutputStatus {
	match stop_reason {
		bedrock::StopReason::MaxTokens
		| bedrock::StopReason::ModelContextWindowExceeded
		| bedrock::StopReason::ContentFiltered
		| bedrock::StopReason::GuardrailIntervened => responses::typed::OutputStatus::Incomplete,
		_ => responses::typed::OutputStatus::Completed,
	}
}

pub(super) struct CanonicalImage {
	media_type: String,
	bytes_base64: String,
}

impl CanonicalImage {
	fn image_format(media_type: &str) -> Option<&str> {
		media_type
			.strip_prefix("image/")
			.filter(|format| !format.is_empty())
	}

	pub(super) fn from_data_url(url: &str) -> Result<Self, AIError> {
		if !url.starts_with("data:") {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image inputs must be base64 data URLs; remote URLs and file_ids are unsupported"
			)));
		}
		let Some((media_type, data)) = crate::conversion::completions::parse_data_url(url) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image data URLs must be base64-encoded"
			)));
		};
		let Some(_) = Self::image_format(media_type) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image data URLs must use a non-empty image/* media type"
			)));
		};
		Ok(Self {
			media_type: media_type.to_string(),
			bytes_base64: data.to_string(),
		})
	}

	pub(super) fn from_media_type_and_base64(
		media_type: &str,
		bytes_base64: &str,
	) -> Result<Self, AIError> {
		let Some(_) = Self::image_format(media_type) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image inputs must use a non-empty image/* media type"
			)));
		};
		Ok(Self {
			media_type: media_type.to_string(),
			bytes_base64: bytes_base64.to_string(),
		})
	}

	pub(super) fn into_bedrock_image_block(self) -> bedrock::ImageBlock {
		bedrock::ImageBlock {
			format: self
				.media_type
				.strip_prefix("image/")
				.unwrap_or(&self.media_type)
				.to_string(),
			source: bedrock::ImageSource {
				bytes: self.bytes_base64,
			},
		}
	}

	pub(super) fn into_bedrock_content_block(self) -> bedrock::ContentBlock {
		bedrock::ContentBlock::Image(self.into_bedrock_image_block())
	}
}

fn error_message(bytes: &[u8]) -> String {
	serde_json::from_slice::<bedrock::ConverseErrorResponse>(bytes)
		.map(|res| res.message)
		.unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

/// Translate a Bedrock error body into the OpenAI-shaped error envelope clients expect.
/// Bedrock returns the same error format across models, so every `from_*` module shares this.
fn invalid_request_error(bytes: &[u8]) -> Result<bytes::Bytes, AIError> {
	let m = crate::types::completions::typed::ChatCompletionErrorResponse {
		event_id: None,
		error: crate::types::completions::typed::ChatCompletionError {
			r#type: Some("invalid_request_error".to_string()),
			message: error_message(bytes),
			param: None,
			code: None,
			event_id: None,
		},
	};
	Ok(bytes::Bytes::from(
		serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
	))
}

impl From<&bedrock::TokenUsage> for super::ProviderUsage {
	fn from(u: &bedrock::TokenUsage) -> Self {
		Self {
			input_tokens: u.input_tokens as u64,
			total_tokens: u.total_tokens as u64,
			cache_creation_1h_input_tokens: u.cache_write_input_tokens_for("1h").map(|i| i as u64),
			..Default::default()
		}
	}
}

pub mod from_rerank {
	use crate::bedrock::Provider;
	use crate::types::ResponseType;
	use crate::{AIError, logged_response_parsing, types};

	/// Build a full Bedrock model ARN if the caller supplied a bare model id.
	fn model_arn(model: &str, region: &str) -> String {
		if model.starts_with("arn:") {
			model.to_string()
		} else {
			format!("arn:aws:bedrock:{region}::foundation-model/{model}")
		}
	}

	/// `max_tokens_per_doc` plus any unknown passthrough fields, for `additionalModelRequestFields`.
	fn additional_model_request_fields(req: &types::rerank::Request) -> Option<serde_json::Value> {
		let mut fields = match req.rest.as_object() {
			Some(map) if !map.is_empty() => map.clone(),
			_ => serde_json::Map::new(),
		};
		if let Some(max) = req.max_tokens_per_doc {
			fields.insert("max_tokens_per_doc".to_string(), max.into());
		}
		(!fields.is_empty()).then(|| serde_json::Value::Object(fields))
	}

	pub fn translate(req: &types::rerank::Request, provider: &Provider) -> Result<Vec<u8>, AIError> {
		if req.documents.is_empty() {
			return Err(AIError::MissingField("rerank documents".into()));
		}
		let model = req
			.model
			.as_deref()
			.ok_or_else(|| AIError::MissingField("model not specified".into()))?;
		let sources = req
			.documents
			.iter()
			.map(|d| types::bedrock::RerankSource {
				r#type: types::bedrock::RerankSourceType::Inline,
				inline_document_source: types::bedrock::RerankInlineDoc {
					r#type: types::bedrock::RerankContentType::Text,
					text_document: types::bedrock::RerankText { text: d.as_text() },
				},
			})
			.collect();
		let bedrock_req = types::bedrock::RerankRequest {
			queries: vec![types::bedrock::RerankQuery {
				r#type: types::bedrock::RerankContentType::Text,
				text_query: types::bedrock::RerankText {
					text: req.query.clone(),
				},
			}],
			sources,
			reranking_configuration: types::bedrock::RerankConfiguration {
				r#type: types::bedrock::RerankConfigType::BedrockRerankingModel,
				bedrock_reranking_configuration: types::bedrock::RerankInner {
					model_configuration: types::bedrock::RerankModelConfig {
						model_arn: model_arn(model, provider.region.as_str()),
						additional_model_request_fields: additional_model_request_fields(req),
					},
					number_of_results: req.top_n.unwrap_or(req.documents.len() as u32),
				},
			},
		};
		serde_json::to_vec(&bedrock_req).map_err(AIError::RequestMarshal)
	}

	/// Bedrock returns only `index` + `relevanceScore`; it does not echo document text.
	pub fn translate_response(bytes: &[u8]) -> Result<Box<dyn ResponseType>, AIError> {
		let resp: types::bedrock::RerankResponse =
			serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
		let results = resp
			.results
			.into_iter()
			.map(|r| types::rerank::RerankResult {
				index: r.index,
				relevance_score: r.relevance_score,
				document: None,
			})
			.collect();
		let out = types::rerank::Response {
			id: None,
			results,
			meta: None,
			rest: serde_json::Value::Null,
		};
		Ok(Box::new(out))
	}

	pub fn translate_error(bytes: &bytes::Bytes) -> Result<bytes::Bytes, AIError> {
		super::invalid_request_error(bytes)
	}
}

pub mod from_embeddings {
	use crate::types::ResponseType;
	use crate::{AIError, json, logged_response_parsing, types};

	pub fn translate(req: &types::embeddings::Request) -> Result<Vec<u8>, AIError> {
		let typed = json::convert::<_, types::embeddings::typed::Request>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Embeddings, err))?;

		let model = typed.model.as_str();

		// Bedrock has three embedding model families with incompatible APIs:
		// Cohere accepts batched text arrays; Titan and Nova accept a single string.
		if model.contains("nova") {
			// Nova only accepts a single string per InvokeModel; array input is rejected.
			let input = match &typed.input {
				types::embeddings::typed::EmbeddingInput::String(s) => s.to_string(),
				types::embeddings::typed::EmbeddingInput::Array(_) => {
					return Err(AIError::RequestParsing(
						crate::InputFormat::Embeddings,
						serde::de::Error::custom("Nova requires a single string input"),
					));
				},
			};
			let bedrock_req = types::bedrock::NovaEmbeddingRequest {
				task_type: types::bedrock::NovaEmbeddingTaskType::SingleEmbedding,
				single_embedding_params: types::bedrock::NovaSingleEmbeddingParams {
					embedding_purpose: req
						.rest
						.get("embedding_purpose")
						.and_then(|v| v.as_str())
						.unwrap_or("GENERIC_INDEX")
						.to_string(),
					// Nova calls OpenAI's `dimensions` parameter `embeddingDimension`.
					// https://docs.aws.amazon.com/nova/latest/userguide/embeddings-schema.html
					embedding_dimension: typed.dimensions,
					text: types::bedrock::NovaEmbeddingText {
						truncation_mode: req
							.rest
							.get("truncation_mode")
							.and_then(|v| v.as_str())
							.unwrap_or("END")
							.to_string(),
						value: input,
					},
				},
			};
			serde_json::to_vec(&bedrock_req).map_err(AIError::RequestMarshal)
		} else if model.contains("cohere") {
			let input = typed.input.as_strings();

			let bedrock_req = types::bedrock::CohereEmbeddingRequest {
				texts: input,
				input_type: req
					.rest
					.get("input_type")
					.and_then(|v| v.as_str())
					.unwrap_or("search_query")
					.to_string(),
				truncate: req
					.rest
					.get("truncate")
					.and_then(|v| v.as_str())
					.map(|s| s.to_string()),
				// Cohere Embed v4 calls OpenAI's `dimensions` parameter `output_dimension`.
				// https://docs.aws.amazon.com/bedrock/latest/userguide/model-parameters-embed-v4.html
				output_dimension: if model.contains("embed-v4") {
					typed.dimensions
				} else {
					None
				},
			};
			serde_json::to_vec(&bedrock_req).map_err(AIError::RequestMarshal)
		} else {
			// Titan only accepts a single string; array input is rejected.
			let input = match &typed.input {
				types::embeddings::typed::EmbeddingInput::String(s) => s.to_string(),
				types::embeddings::typed::EmbeddingInput::Array(_) => {
					return Err(AIError::RequestParsing(
						crate::InputFormat::Embeddings,
						serde::de::Error::custom("Titan requires a single string input"),
					));
				},
			};
			let bedrock_req = types::bedrock::AmazonTitanV2EmbeddingRequest {
				input_text: input,
				dimensions: typed.dimensions,
				normalize: req.rest.get("normalize").and_then(|v| v.as_bool()),
				// Map OpenAI encoding_format → Titan embedding_types (Base64→Binary, Float→Float)
				embedding_types: typed.encoding_format.as_ref().map(|f| match f {
					types::embeddings::typed::EncodingFormat::Base64 => {
						vec![types::bedrock::BedrockEmbeddingType::Binary]
					},
					types::embeddings::typed::EncodingFormat::Float => {
						vec![types::bedrock::BedrockEmbeddingType::Float]
					},
				}),
			};
			serde_json::to_vec(&bedrock_req).map_err(AIError::RequestMarshal)
		}
	}

	pub fn translate_response(
		bytes: &[u8],
		headers: &http::HeaderMap,
		model: &str,
	) -> Result<Box<dyn ResponseType>, AIError> {
		if model.contains("nova") {
			let resp: types::bedrock::NovaEmbeddingResponse =
				serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;

			// Like Cohere, Nova doesn't include token counts in the JSON body;
			// Bedrock surfaces them via response headers instead.
			let prompt_tokens = headers
				.get("x-amzn-bedrock-input-token-count")
				.and_then(|v| v.to_str().ok())
				.and_then(|v| v.parse::<u64>().ok())
				.unwrap_or(0);

			let typed_resp = types::embeddings::typed::Response {
				object: "list".to_string(),
				data: resp
					.embeddings
					.into_iter()
					.enumerate()
					.map(|(i, e)| types::embeddings::typed::Embedding {
						object: "embedding".to_string(),
						embedding: e.embedding,
						index: i as u32,
					})
					.collect(),
				model: model.to_string(),
				usage: types::embeddings::typed::Usage {
					prompt_tokens: prompt_tokens as u32,
					total_tokens: prompt_tokens as u32,
				},
			};
			// Convert the normalized internal typed response back to the passthrough-preserving OpenAI format
			let openai_resp = json::convert::<_, types::embeddings::Response>(&typed_resp)
				.map_err(AIError::ResponseParsing)?;
			Ok(Box::new(openai_resp))
		} else if model.contains("cohere") {
			let resp: types::bedrock::CohereEmbeddingResponse =
				serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
			let embeddings = match resp.embeddings {
				types::bedrock::CohereEmbeddings::ByIndex(embeddings) => embeddings,
				types::bedrock::CohereEmbeddings::ByType(mut embeddings) => {
					let Some(float_embeddings) = embeddings.remove("float") else {
						let mut received_types = embeddings.keys().map(String::as_str).collect::<Vec<_>>();
						received_types.sort_unstable();
						return Err(AIError::ResponseParsing(serde::de::Error::custom(format!(
							"Cohere response did not include float embeddings; received types: {}",
							if received_types.is_empty() {
								"none".to_string()
							} else {
								received_types.join(", ")
							}
						))));
					};
					float_embeddings
				},
			};

			// Cohere doesn't include token counts in the JSON body;
			// Bedrock surfaces them via response headers instead.
			let prompt_tokens = headers
				.get("x-amzn-bedrock-input-token-count")
				.and_then(|v| v.to_str().ok())
				.and_then(|v| v.parse::<u64>().ok())
				.unwrap_or(0);

			let typed_resp = types::embeddings::typed::Response {
				object: "list".to_string(),
				data: embeddings
					.into_iter()
					.enumerate()
					.map(|(i, e)| types::embeddings::typed::Embedding {
						object: "embedding".to_string(),
						embedding: e,
						index: i as u32,
					})
					.collect(),
				model: model.to_string(),
				usage: types::embeddings::typed::Usage {
					prompt_tokens: prompt_tokens as u32,
					total_tokens: prompt_tokens as u32,
				},
			};
			// Convert the normalized internal typed response back to the passthrough-preserving OpenAI format
			let openai_resp = json::convert::<_, types::embeddings::Response>(&typed_resp)
				.map_err(AIError::ResponseParsing)?;
			Ok(Box::new(openai_resp))
		} else {
			let mut resp: types::bedrock::AmazonTitanV2EmbeddingResponse =
				serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
			let typed_resp = types::embeddings::typed::Response {
				object: "list".to_string(),
				data: vec![types::embeddings::typed::Embedding {
					object: "embedding".to_string(),
					// Zero-clone optimization: Move the large vector out of the response body
					// to avoid expensive re-allocations during translation.
					embedding: if !resp.embedding.is_empty() {
						std::mem::take(&mut resp.embedding)
					} else {
						// When embedding_types is set, Titan returns results in embeddingsByType
						// instead of the top-level embedding field.
						resp
							.embeddings_by_type
							.remove("float")
							.and_then(|v| serde_json::from_value::<Vec<f32>>(v).ok())
							.unwrap_or_default()
					},
					index: 0,
				}],
				model: model.to_string(),
				usage: types::embeddings::typed::Usage {
					prompt_tokens: resp.input_text_token_count as u32,
					total_tokens: resp.input_text_token_count as u32,
				},
			};
			// Convert the normalized internal typed response back to the passthrough-preserving OpenAI format
			let openai_resp = json::convert::<_, types::embeddings::Response>(&typed_resp)
				.map_err(AIError::ResponseParsing)?;
			Ok(Box::new(openai_resp))
		}
	}

	pub fn translate_error(bytes: &bytes::Bytes) -> Result<bytes::Bytes, AIError> {
		super::invalid_request_error(bytes)
	}
}

pub mod from_completions {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_http::Body;
	use bytes::Bytes;
	use types::bedrock;
	use types::completions::typed as completions;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::types::completions::typed::UsagePromptDetails;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	/// translate an OpenAI completions request to a Bedrock converse request
	pub fn translate(
		req: &types::completions::Request,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<super::BedrockRequest, AIError> {
		let typed = json::convert::<_, completions::Request>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Completions, err))?;
		let model_id = typed.model.clone().unwrap_or_default();
		let (xlated, tool_name_map) =
			translate_internal(typed, model_id, provider, headers, prompt_caching, catalog)?;
		let body = serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)?;
		Ok(super::BedrockRequest {
			body,
			tool_name_map,
			namespaces: Default::default(),
		})
	}

	pub(super) fn translate_internal(
		req: completions::Request,
		model_id: String,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<(bedrock::ConverseRequest, super::BedrockToolNameMap), AIError> {
		let mut dropped = ir::Drops::logged("completions request fields not sent to bedrock");
		let mut request = req.into_ir(&mut dropped)?;
		helpers::effort_beside_budget(&mut request, &model_id, catalog);
		request.model = Some(model_id);
		let mut tool_names = super::BedrockToolNameMap::default();
		let mut converse = bedrock::ConverseRequest::from_ir(
			request,
			ir::bedrock::render::RequestContext {
				provider,
				headers,
				catalog,
				tool_names: &mut tool_names,
				dropped: &mut dropped,
			},
		)?;
		if let Some(caching) = prompt_caching {
			helpers::apply_prompt_caching(&mut converse, caching);
		}
		Ok((converse, tool_names))
	}

	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		tool_name_map: Option<&super::BedrockToolNameMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<bedrock::ConverseResponse>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let provider_usage = resp.usage.as_ref().map(super::super::ProviderUsage::from);
		let finish_reasons = types::finish_reasons([types::serialize_str(&resp.stop_reason)]);
		let mut dropped = ir::Drops::logged("bedrock reply fields not sent to completions");
		let reply = resp.into_ir(ir::bedrock::decode::ReplyContext {
			id: format!("bedrock-{}", chrono::Utc::now().timestamp_millis()),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		let Ok(mut openai) = completions::Response::from_ir(reply, &mut dropped);
		// A Chat Completions reply always carries usage, with zero counts when Bedrock reports none.
		openai.usage.get_or_insert_default();
		let passthrough = json::convert::<_, types::completions::Response>(&openai)
			.map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: provider_usage,
			id: None,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		let message = super::error_message(bytes);
		let m = completions::ChatCompletionErrorResponse {
			event_id: None,
			error: completions::ChatCompletionError {
				r#type: Some("invalid_request_error".to_string()),
				message,
				param: None,
				code: None,
				event_id: None,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		message_id: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
	) -> Body {
		// This is static for all chunks!
		let created = chrono::Utc::now().timestamp() as u32;
		let mut saw_token = false;
		let mut last_token_at: Option<Instant> = None;
		// Track tool call arguments by content block index
		let mut tool_calls: HashMap<i32, String> = HashMap::new();
		// Bedrock indexes every content block, while OpenAI indexes only tool calls.
		let mut next_tool_index = 0u32;
		let mut tool_index_map: HashMap<i32, u32> = HashMap::new();
		let mut logged_tool_calls =
			crate::conversion::messages::StreamingToolCalls::new(log_content.tool_calls);
		let mut completion = log_content.completion.then(String::new);
		let mut finish_reason = None;
		let model = model.to_string();
		let message_id = message_id.to_string();
		let body = parse::aws_sse::transform(b, buffer_limit, move |f| {
			let res = bedrock::ConverseStreamOutput::deserialize(f).ok()?;
			let mk = |choices: Vec<completions::ChatChoiceStream>, usage: Option<completions::Usage>| {
				Some(completions::StreamResponse {
					id: message_id.to_string(),
					model: model.to_string(),
					object: "chat.completion.chunk".to_string(),
					system_fingerprint: None,
					service_tier: None,
					created,
					choices,
					usage,
				})
			};

			match res {
				bedrock::ConverseStreamOutput::ContentBlockStart(start) => {
					// Track tool call starts for streaming
					if let Some(bedrock::ContentBlockStart::ToolUse(tu)) = start.start {
						tool_calls.insert(start.content_block_index, String::new());
						let tool_index = next_tool_index;
						next_tool_index += 1;
						tool_index_map.insert(start.content_block_index, tool_index);
						let name = super::restore_tool_name(tool_name_map.as_ref(), &tu.name);
						logged_tool_calls.start(
							start.content_block_index as usize,
							tu.tool_use_id.as_str(),
							name.as_str(),
							&serde_json::Value::Null,
						);
						// Emit the start of a tool call
						let d = completions::StreamResponseDelta::with_tool_calls(vec![
							completions::ChatCompletionMessageToolCallChunk {
								index: tool_index,
								id: Some(tu.tool_use_id),
								r#type: Some(completions::FunctionType::Function),
								function: Some(completions::FunctionCallStream {
									name: Some(name),
									arguments: None,
								}),
								extra_content: None,
							},
						]);
						let choice = completions::ChatChoiceStream::with_delta(d);
						mk(vec![choice], None)
					} else {
						// Text/reasoning starts don't need events in Universal format
						None
					}
				},
				bedrock::ConverseStreamOutput::ContentBlockDelta(d) => {
					let now = Instant::now();
					if !saw_token {
						saw_token = true;
						last_token_at = Some(now);
						log.update(|r| {
							r.response.first_token = Some(now);
						});
					} else if let Some(prev) = last_token_at.replace(now) {
						let gap = now.duration_since(prev);
						log.update(|r| r.response.inter_chunk_latencies.record(gap));
					}

					let delta = d.delta.and_then(|delta| {
						let mut dr = completions::StreamResponseDelta::default();
						match delta {
							bedrock::ContentBlockDelta::ReasoningContent(
								bedrock::ReasoningContentBlockDelta::Text(t),
							) => {
								dr.reasoning_content = Some(t);
							},
							bedrock::ContentBlockDelta::ReasoningContent(
								bedrock::ReasoningContentBlockDelta::RedactedContent(_),
							) => return None,
							bedrock::ContentBlockDelta::ReasoningContent(
								bedrock::ReasoningContentBlockDelta::Signature(sig),
							) => {
								// Forward the cryptographic signature so a replayed thinking block can be
								// validated by Bedrock on the next turn. Bedrock emits a single Signature
								// delta per reasoning block as the terminal piece, so a later overwrite
								// here would be a protocol change, not normal multi-chunk accumulation.
								dr.reasoning_signature = Some(sig);
							},
							bedrock::ContentBlockDelta::ReasoningContent(other) => {
								// `ReasoningContentBlockDelta` is `#[non_exhaustive]`; this arm catches
								// the `Unknown` variant and any future protocol additions that we have
								// not yet wired up explicitly. Log so a silently-introduced delta type
								// shows up in dev rather than being invisibly dropped.
								tracing::debug!(?other, "unhandled Bedrock reasoning content delta variant",);
							},
							bedrock::ContentBlockDelta::Text(t) => {
								if let Some(completion) = completion.as_mut() {
									completion.push_str(&t);
								}
								dr.content = Some(t);
							},
							bedrock::ContentBlockDelta::ToolUse(tu) => {
								logged_tool_calls.append_arguments(d.content_block_index as usize, &tu.input);
								// Accumulate tool call JSON and emit deltas
								if let (Some(arguments), Some(&tool_index)) = (
									tool_calls.get_mut(&d.content_block_index),
									tool_index_map.get(&d.content_block_index),
								) {
									arguments.push_str(&tu.input);
									dr.tool_calls = Some(vec![completions::ChatCompletionMessageToolCallChunk {
										index: tool_index,
										id: None, // Only sent in the first chunk
										r#type: None,
										function: Some(completions::FunctionCallStream {
											name: None,
											arguments: Some(tu.input),
										}),
										extra_content: None,
									}]);
								}
							},
						};
						Some(dr)
					});

					if let Some(delta) = delta {
						let choice = completions::ChatChoiceStream::with_delta(delta);
						mk(vec![choice], None)
					} else {
						None
					}
				},
				bedrock::ConverseStreamOutput::ContentBlockStop(stop) => {
					// Clean up tool call tracking for this content block
					let arguments = tool_calls.remove(&stop.content_block_index);
					let tool_index = tool_index_map.remove(&stop.content_block_index);
					match (arguments, tool_index) {
						// Bedrock streams an empty input for zero-argument tools; send `{}` so arguments are valid JSON.
						(Some(arguments), Some(tool_index)) if arguments.is_empty() => {
							let d = completions::StreamResponseDelta::with_tool_calls(vec![
								completions::ChatCompletionMessageToolCallChunk {
									index: tool_index,
									id: None,
									r#type: None,
									function: Some(completions::FunctionCallStream {
										name: None,
										arguments: Some("{}".to_string()),
									}),
									extra_content: None,
								},
							]);
							mk(vec![completions::ChatChoiceStream::with_delta(d)], None)
						},
						_ => None,
					}
				},
				bedrock::ConverseStreamOutput::MessageStart(start) => {
					// Just send a blob with the role
					let choice =
						completions::ChatChoiceStream::with_delta(completions::StreamResponseDelta {
							role: Some(match start.role {
								bedrock::Role::Assistant => completions::Role::Assistant,
								bedrock::Role::User => completions::Role::User,
							}),
							..Default::default()
						});
					mk(vec![choice], None)
				},
				bedrock::ConverseStreamOutput::MessageStop(stop) => {
					if let Some(reason) = crate::types::serialize_str(&stop.stop_reason) {
						log.update(|r| r.response.set_finish_reason(0, reason.clone()));
					}
					let translated_finish_reason = translate_stop_reason(&stop.stop_reason);
					finish_reason = crate::types::serialize_str(&translated_finish_reason);

					// Just send a blob with the finish reason
					let choice = completions::ChatChoiceStream::with_finish_reason(translated_finish_reason);
					mk(vec![choice], None)
				},
				bedrock::ConverseStreamOutput::Metadata(metadata) => {
					if let Some(usage) = metadata.usage {
						log.update(|r| {
							r.response.output_tokens = Some(usage.output_tokens as u64);
							r.response.input_tokens = Some(usage.input_tokens as u64);
							r.response.total_tokens = Some(usage.total_tokens as u64);
							r.response.cached_input_tokens = usage.cache_read_input_tokens.map(|i| i as u64);
							r.response.cache_creation_input_tokens =
								usage.cache_write_input_tokens.map(|i| i as u64);
							r.response.cache_creation_1h_input_tokens =
								usage.cache_write_input_tokens_for("1h").map(|i| i as u64);
							if let Some(completion) = completion.take() {
								r.response.completion = Some(vec![completion]);
							}
							r.response.output_messages =
								logged_tool_calls.take_output_messages(finish_reason.take());
						});

						let input_tokens = usage.input_tokens
							+ usage.cache_read_input_tokens.unwrap_or_default()
							+ usage.cache_write_input_tokens.unwrap_or_default();
						mk(
							vec![],
							Some(completions::Usage {
								prompt_tokens: input_tokens as u32,
								completion_tokens: usage.output_tokens as u32,
								total_tokens: usage.total_tokens as u32,
								cache_read_input_tokens: usage.cache_read_input_tokens.map(|i| i as u64),
								cache_creation_input_tokens: usage.cache_write_input_tokens.map(|i| i as u64),
								prompt_tokens_details: UsagePromptDetails::from_cache_tokens(
									usage.cache_read_input_tokens.map(|i| i as u64),
									usage.cache_write_input_tokens.map(|i| i as u64),
								),
								// TODO: can we get reasoning tokens?
								..Default::default()
							}),
						)
					} else {
						None
					}
				},
			}
		});

		parse::sse::append_done_on_success(body)
	}

	pub fn translate_stop_reason(
		resp: &bedrock::StopReason,
	) -> types::completions::typed::FinishReason {
		match resp {
			bedrock::StopReason::EndTurn => types::completions::typed::FinishReason::Stop,
			bedrock::StopReason::MaxTokens => types::completions::typed::FinishReason::Length,
			bedrock::StopReason::StopSequence => types::completions::typed::FinishReason::Stop,
			bedrock::StopReason::ContentFiltered => {
				types::completions::typed::FinishReason::ContentFilter
			},
			bedrock::StopReason::GuardrailIntervened => {
				types::completions::typed::FinishReason::ContentFilter
			},
			bedrock::StopReason::ToolUse => types::completions::typed::FinishReason::ToolCalls,
			bedrock::StopReason::ModelContextWindowExceeded => {
				types::completions::typed::FinishReason::Length
			},
		}
	}
}

pub mod from_messages {
	use std::collections::{HashMap, HashSet};
	use std::time::Instant;

	use agent_http::Body;
	use base64::Engine;
	use bytes::Bytes;
	use types::bedrock;
	use types::messages::typed as messages;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	/// translate an Anthropic messages request to a Bedrock converse request
	pub fn translate(
		req: &types::messages::Request,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<super::BedrockRequest, AIError> {
		let typed = json::convert::<_, messages::Request>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Messages, err))?;
		let (mut xlated, tool_name_map) = translate_internal(typed, provider, headers, catalog)?;
		if let Some(caching) = prompt_caching {
			helpers::apply_prompt_caching(&mut xlated, caching);
		}
		let body = serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)?;
		Ok(super::BedrockRequest {
			body,
			tool_name_map,
			namespaces: Default::default(),
		})
	}

	pub(super) fn translate_internal(
		req: messages::Request,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<(bedrock::ConverseRequest, super::BedrockToolNameMap), AIError> {
		let mut dropped = ir::Drops::logged("messages request fields not sent to bedrock");
		let request = req.into_ir(&mut dropped)?;
		let mut tool_names = super::BedrockToolNameMap::default();
		let converse = bedrock::ConverseRequest::from_ir(
			request,
			ir::bedrock::render::RequestContext {
				provider,
				headers,
				catalog,
				tool_names: &mut tool_names,
				dropped: &mut dropped,
			},
		)?;
		Ok((converse, tool_names))
	}

	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		tool_name_map: Option<&super::BedrockToolNameMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<bedrock::ConverseResponse>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let provider_usage = resp.usage.as_ref().map(super::super::ProviderUsage::from);
		let finish_reasons = types::finish_reasons([types::serialize_str(&resp.stop_reason)]);
		// The IR keeps no cache write lifetimes, so they come straight from the Bedrock usage.
		let cache_creation = resp.usage.as_ref().and_then(helpers::cache_creation);
		let mut dropped = ir::Drops::logged("bedrock reply fields not sent to messages");
		let reply = resp.into_ir(ir::bedrock::decode::ReplyContext {
			id: helpers::generate_anthropic_message_id(),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		// Bedrock tool input is already JSON, so it goes to the client as sent.
		let options = ir::messages::write::ReplyOptions {
			keep_unparsed_tool_input: true,
		};
		let Ok(mut anthropic) = messages::MessagesResponse::from_ir(reply, (options, &mut dropped));
		anthropic.usage.cache_creation = cache_creation;
		let passthrough = json::convert::<_, types::messages::Response>(&anthropic)
			.map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: provider_usage,
			id: None,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		let message = super::error_message(bytes);
		let m = types::messages::typed::MessagesErrorResponse {
			r#type: "error".to_owned(),
			error: types::messages::typed::MessagesError {
				r#type: "invalid_request_error".to_string(),
				message,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		_message_id: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
	) -> Body {
		let mut saw_token = false;
		let mut last_token_at: Option<Instant> = None;
		let mut seen_blocks: HashSet<i32> = HashSet::new();
		let mut redacted_blocks: HashMap<i32, Vec<u8>> = HashMap::new();
		let mut redacted_bytes = 0usize;
		let mut pending_reasoning_blocks: HashSet<i32> = HashSet::new();
		let mut pending_stop_reason: Option<bedrock::StopReason> = None;
		let mut pending_usage: Option<bedrock::TokenUsage> = None;
		let mut completion = log_content.completion.then(String::new);
		let mut tool_calls =
			crate::conversion::messages::StreamingToolCalls::new(log_content.tool_calls);
		let model = model.to_string();
		let mut failed = false;
		parse::aws_sse::transform_multi(b, buffer_limit, move |aws_event| {
			if failed {
				return vec![];
			}
			let event = match bedrock::ConverseStreamOutput::deserialize(aws_event) {
				Ok(e) => e,
				Err(e) => {
					tracing::error!(error = %e, "failed to deserialize bedrock stream event");
					return vec![(
						"error",
						serde_json::json!({
							"type": "error",
							"error": {
								"type": "api_error",
								"message": "Stream processing error"
							}
						}),
					)];
				},
			};

			match event {
				bedrock::ConverseStreamOutput::MessageStart(_start) => {
					let event = messages::MessagesStreamEvent::MessageStart {
						message: messages::MessagesResponse::start(
							helpers::generate_anthropic_message_id(),
							model.to_string(),
						),
					};
					let (event_name, event_data) = event.into_sse_tuple();
					vec![(event_name, serde_json::to_value(event_data).unwrap())]
				},
				bedrock::ConverseStreamOutput::ContentBlockStart(start) => {
					if matches!(
						start.start,
						Some(bedrock::ContentBlockStart::ReasoningContent)
					) {
						pending_reasoning_blocks.insert(start.content_block_index);
						return vec![];
					}
					seen_blocks.insert(start.content_block_index);
					let content_block = match start.start {
						Some(bedrock::ContentBlockStart::ToolUse(s)) => {
							let name = super::restore_tool_name(tool_name_map.as_ref(), &s.name);
							let input = serde_json::json!({});
							tool_calls.start(
								start.content_block_index as usize,
								s.tool_use_id.as_str(),
								name.as_str(),
								&input,
							);
							messages::ContentBlock::ToolUse {
								id: s.tool_use_id,
								name,
								input,
								cache_control: None,
							}
						},
						_ => messages::ContentBlock::text(String::new()),
					};

					let event = messages::MessagesStreamEvent::ContentBlockStart {
						index: start.content_block_index as usize,
						content_block,
					};
					let (event_name, event_data) = event.into_sse_tuple();
					vec![(event_name, serde_json::to_value(event_data).unwrap())]
				},
				bedrock::ConverseStreamOutput::ContentBlockDelta(delta) => {
					let mut out = Vec::new();

					// Synthesize ContentStart for first text/thinking delta on this index
					let first_for_index = !seen_blocks.contains(&delta.content_block_index);
					if first_for_index {
						seen_blocks.insert(delta.content_block_index);

						if let Some(ref d) = delta.delta {
							let content_block = match d {
								bedrock::ContentBlockDelta::Text(_) => {
									Some(messages::ContentBlock::text(String::new()))
								},
								bedrock::ContentBlockDelta::ReasoningContent(
									bedrock::ReasoningContentBlockDelta::RedactedContent(_),
								) => None,
								bedrock::ContentBlockDelta::ReasoningContent(_) => {
									Some(messages::ContentBlock::Thinking {
										thinking: String::new(),
										signature: String::new(),
									})
								},
								bedrock::ContentBlockDelta::ToolUse(_) => None,
							};

							if let Some(cb) = content_block {
								let event = messages::MessagesStreamEvent::ContentBlockStart {
									index: delta.content_block_index as usize,
									content_block: cb,
								};
								let (event_name, event_data) = event.into_sse_tuple();
								out.push((event_name, serde_json::to_value(event_data).unwrap()));
							}
						}
					}

					if let Some(d) = delta.delta {
						let now = Instant::now();
						if !saw_token {
							saw_token = true;
							last_token_at = Some(now);
							log.update(|r| {
								r.response.first_token = Some(now);
							});
						} else if let Some(prev) = last_token_at.replace(now) {
							let gap = now.duration_since(prev);
							log.update(|r| r.response.inter_chunk_latencies.record(gap));
						}

						let anthropic_delta = match d {
							bedrock::ContentBlockDelta::Text(text) => {
								if let Some(c) = completion.as_mut() {
									c.push_str(&text);
								}
								messages::ContentBlockDelta::TextDelta { text }
							},
							bedrock::ContentBlockDelta::ReasoningContent(rc) => match rc {
								bedrock::ReasoningContentBlockDelta::Text(t) => {
									messages::ContentBlockDelta::ThinkingDelta { thinking: t }
								},
								bedrock::ReasoningContentBlockDelta::Signature(sig) => {
									messages::ContentBlockDelta::SignatureDelta { signature: sig }
								},
								// Redacted content is emitted as a single block once it is complete.
								bedrock::ReasoningContentBlockDelta::RedactedContent(data) => {
									// Fragments produce no output until the block stops, so bound what is held.
									redacted_bytes += data.len();
									if redacted_bytes > buffer_limit {
										tracing::error!("bedrock redacted reasoning exceeded buffer limit");
										failed = true;
										redacted_blocks.clear();
										return vec![(
											"error",
											serde_json::json!({
												"type": "error",
												"error": {
													"type": "api_error",
													"message": "Stream processing error"
												}
											}),
										)];
									}
									redacted_blocks
										.entry(delta.content_block_index)
										.or_default()
										.extend(data);
									return out;
								},
								bedrock::ReasoningContentBlockDelta::Unknown => {
									messages::ContentBlockDelta::ThinkingDelta {
										thinking: String::new(),
									}
								},
							},
							bedrock::ContentBlockDelta::ToolUse(tu) => {
								tool_calls.append_arguments(delta.content_block_index as usize, &tu.input);
								messages::ContentBlockDelta::InputJsonDelta {
									partial_json: tu.input,
								}
							},
						};

						let event = messages::MessagesStreamEvent::ContentBlockDelta {
							index: delta.content_block_index as usize,
							delta: anthropic_delta,
						};
						let (event_name, event_data) = event.into_sse_tuple();
						out.push((event_name, serde_json::to_value(event_data).unwrap()));
					}

					out
				},
				bedrock::ConverseStreamOutput::ContentBlockStop(stop) => {
					let saw_delta = seen_blocks.remove(&stop.content_block_index);
					let pending_reasoning = pending_reasoning_blocks.remove(&stop.content_block_index);
					// Emit the deferred start for redacted or empty reasoning blocks.
					let content_block = if let Some(data) = redacted_blocks.remove(&stop.content_block_index)
					{
						redacted_bytes -= data.len();
						Some(messages::ContentBlock::RedactedThinking {
							data: base64::prelude::BASE64_STANDARD.encode(data),
						})
					} else if pending_reasoning && !saw_delta {
						Some(messages::ContentBlock::Thinking {
							thinking: String::new(),
							signature: String::new(),
						})
					} else {
						None
					};
					let mut out = Vec::new();
					if let Some(content_block) = content_block {
						let event = messages::MessagesStreamEvent::ContentBlockStart {
							index: stop.content_block_index as usize,
							content_block,
						};
						let (event_name, event_data) = event.into_sse_tuple();
						out.push((event_name, serde_json::to_value(event_data).unwrap()));
					}
					let event = messages::MessagesStreamEvent::ContentBlockStop {
						index: stop.content_block_index as usize,
					};
					let (event_name, event_data) = event.into_sse_tuple();
					out.push((event_name, serde_json::to_value(event_data).unwrap()));
					out
				},
				bedrock::ConverseStreamOutput::MessageStop(stop) => {
					if let Some(reason) = crate::types::serialize_str(&stop.stop_reason) {
						log.update(|r| r.response.set_finish_reason(0, reason.clone()));
					}
					pending_stop_reason = Some(stop.stop_reason);
					vec![]
				},
				bedrock::ConverseStreamOutput::Metadata(meta) => {
					if let Some(usage) = meta.usage {
						log.update(|r| {
							r.response.output_tokens = Some(usage.output_tokens as u64);
							r.response.input_tokens = Some(usage.input_tokens as u64);
							r.response.total_tokens = Some(usage.total_tokens as u64);
							r.response.cached_input_tokens = usage.cache_read_input_tokens.map(|i| i as u64);
							r.response.cache_creation_input_tokens =
								usage.cache_write_input_tokens.map(|i| i as u64);
							r.response.cache_creation_1h_input_tokens =
								usage.cache_write_input_tokens_for("1h").map(|i| i as u64);
							if let Some(c) = completion.take() {
								r.response.completion = Some(vec![c]);
							}
						});
						pending_usage = Some(usage);
					}

					let mut out = Vec::new();
					let stop = pending_stop_reason.take();
					let usage = pending_usage.take();
					let finish_reason = stop
						.as_ref()
						.map(|stop_reason| translate_stop_reason(*stop_reason))
						.as_ref()
						.and_then(crate::types::serialize_str);
					let mut output_messages = tool_calls.take_output_messages(finish_reason);
					log.update(|r| {
						if let Some(output_messages) = output_messages.take() {
							r.response.output_messages = Some(output_messages);
						}
					});

					if let (Some(stop_reason), Some(usage_data)) = (stop, usage) {
						let event = messages::MessagesStreamEvent::MessageDelta {
							delta: messages::MessageDelta {
								stop_reason: Some(translate_stop_reason(stop_reason)),
								stop_sequence: None,
							},
							usage: to_anthropic_message_delta_usage(usage_data),
						};
						let (event_name, event_data) = event.into_sse_tuple();
						out.push((event_name, serde_json::to_value(event_data).unwrap()));
					}

					let event = messages::MessagesStreamEvent::MessageStop;
					let (event_name, event_data) = event.into_sse_tuple();
					out.push((event_name, serde_json::to_value(event_data).unwrap()));

					out
				},
			}
		})
	}

	pub fn translate_stop_reason(
		stop_reason: bedrock::StopReason,
	) -> types::messages::typed::StopReason {
		match stop_reason {
			bedrock::StopReason::EndTurn => types::messages::typed::StopReason::EndTurn,
			bedrock::StopReason::MaxTokens => types::messages::typed::StopReason::MaxTokens,
			bedrock::StopReason::ModelContextWindowExceeded => {
				types::messages::typed::StopReason::ModelContextWindowExceeded
			},
			bedrock::StopReason::StopSequence => types::messages::typed::StopReason::StopSequence,
			bedrock::StopReason::ToolUse => types::messages::typed::StopReason::ToolUse,
			bedrock::StopReason::ContentFiltered | bedrock::StopReason::GuardrailIntervened => {
				types::messages::typed::StopReason::Refusal
			},
		}
	}

	fn to_anthropic_message_delta_usage(usage: bedrock::TokenUsage) -> messages::MessageDeltaUsage {
		messages::MessageDeltaUsage {
			cache_creation: helpers::cache_creation(&usage),
			input_tokens: Some(usage.input_tokens),
			output_tokens: Some(usage.output_tokens),
			cache_creation_input_tokens: usage.cache_write_input_tokens,
			cache_read_input_tokens: usage.cache_read_input_tokens,
			..Default::default()
		}
	}
}

pub mod from_responses {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_core::strng;
	use agent_http::Body;
	use base64::Engine;
	use bytes::Bytes;
	use rand::RngExt;
	use responses::{
		AssistantRole, FunctionToolCall, IncompleteDetails, InputTokenDetails, OutputContent,
		OutputItem, OutputMessage, OutputStatus, OutputTextContent, OutputTokenDetails, ReasoningItem,
		ReasoningItemContent, ReasoningTextContent, ResponseContentPartAddedEvent,
		ResponseContentPartDoneEvent, ResponseError, ResponseErrorCode, ResponseErrorEvent,
		ResponseFunctionCallArgumentsDeltaEvent, ResponseFunctionCallArgumentsDoneEvent,
		ResponseOutputItemAddedEvent, ResponseOutputItemDoneEvent, ResponseReasoningTextDeltaEvent,
		ResponseReasoningTextDoneEvent, ResponseStreamEvent, ResponseTextDeltaEvent, ResponseUsage,
	};
	use types::bedrock;
	use types::responses::typed as responses;

	use super::{ReasoningCarrier, helpers, responses_output_status};
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	// Bedrock Converse supported document formats:
	// https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_DocumentBlock.html
	fn media_type_to_doc_format(media_type: &str) -> Option<&'static str> {
		match media_type {
			"application/pdf" => Some("pdf"),
			"text/csv" => Some("csv"),
			"application/msword" => Some("doc"),
			"application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
			"application/vnd.ms-excel" => Some("xls"),
			"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
			"text/html" => Some("html"),
			"text/plain" => Some("txt"),
			"text/markdown" | "text/x-markdown" => Some("md"),
			_ => None,
		}
	}

	pub(in crate::conversion) fn derive_doc_format(
		media_type: Option<&str>,
		filename: Option<&str>,
	) -> Result<&'static str, AIError> {
		if let Some(fmt) = media_type.and_then(media_type_to_doc_format).or_else(|| {
			filename.and_then(|f| {
				mime_guess::from_path(f)
					.iter_raw()
					.find_map(media_type_to_doc_format)
			})
		}) {
			return Ok(fmt);
		}
		Err(AIError::UnsupportedConversion(strng::literal!(
			"bedrock document format could not be determined; provide a filename with a supported extension (pdf, csv, doc, docx, xls, xlsx, html, txt, md)"
		)))
	}

	// Bedrock document names may only contain alphanumerics, whitespace, hyphens,
	// parentheses, and square brackets, with no consecutive whitespace. Notably this
	// excludes periods, so "notes.txt" must be rewritten before sending.
	pub(in crate::conversion) fn sanitize_doc_name(filename: Option<&str>) -> String {
		let Some(name) = filename else {
			return "document".to_string();
		};
		// Drop the extension; format is carried separately in the document block.
		let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
		let mut out = String::with_capacity(stem.len());
		let mut last_was_space = false;
		for c in stem.chars() {
			let mapped = if c.is_ascii_alphanumeric() || matches!(c, '-' | '(' | ')' | '[' | ']') {
				last_was_space = false;
				c
			} else if last_was_space {
				continue;
			} else {
				last_was_space = true;
				' '
			};
			out.push(mapped);
		}
		let out = out.trim().to_string();
		if out.is_empty() {
			"document".to_string()
		} else {
			out
		}
	}

	/// translate an OpenAI responses request to a Bedrock converse request
	pub fn translate(
		req: &types::responses::Request,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<super::BedrockRequest, AIError> {
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Responses, err))?;
		let namespaces =
			crate::conversion::namespace_tools::NamespaceToolMap::rewrite_request(&mut typed)?;
		let explicit_thinking_budget = extract_responses_thinking_budget_tokens(req);
		let model_id = typed.model.clone().unwrap_or_default();
		let (xlated, tool_name_map) = translate_internal(
			typed,
			explicit_thinking_budget,
			model_id,
			provider,
			headers,
			prompt_caching,
			catalog,
		)?;
		let body = serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)?;
		Ok(super::BedrockRequest {
			body,
			tool_name_map,
			namespaces,
		})
	}

	pub(super) fn translate_internal(
		req: responses::CreateResponse,
		explicit_thinking_budget: Option<u64>,
		model_id: String,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<(bedrock::ConverseRequest, super::BedrockToolNameMap), AIError> {
		let mut dropped = ir::Drops::logged("responses request fields not sent to bedrock");
		let mut request = req.into_ir(&mut dropped)?;
		require_media_in_user_messages(&request)?;
		// Responses metadata labels a response OpenAI stores, and Anthropic's `metadata` takes only
		// `user_id`.
		for key in std::mem::take(&mut request.metadata).into_keys() {
			dropped.unread(|| format!("metadata.{key}"));
		}
		// A budget the gateway set replaces the client's reasoning mode. The client's effort stays
		// for models that take an effort, and picks the fallback where neither is given.
		if let Some(tokens) = explicit_thinking_budget {
			let effort = request.reasoning.effort.as_ref();
			request.reasoning.mode = Some(ir::ReasoningField::new(
				ir::ReasoningMode::Budget {
					tokens: ir::ReasoningField::new(tokens, "thinking_budget_tokens"),
					fallback_effort: effort.map_or_else(
						|| crate::types::anthropic_effort_for_thinking_budget(tokens).into(),
						|effort| effort.value,
					),
				},
				"thinking_budget_tokens",
			));
		}
		helpers::effort_beside_budget(&mut request, &model_id, catalog);
		request.model = Some(model_id);
		let mut tool_names = super::BedrockToolNameMap::default();
		let mut converse = bedrock::ConverseRequest::from_ir(
			request,
			ir::bedrock::render::RequestContext {
				provider,
				headers,
				catalog,
				tool_names: &mut tool_names,
				dropped: &mut dropped,
			},
		)?;
		if let Some(caching) = prompt_caching {
			helpers::apply_prompt_caching(&mut converse, caching);
		}
		Ok((converse, tool_names))
	}

	fn extract_responses_thinking_budget_tokens(req: &types::responses::Request) -> Option<u64> {
		req
			.vendor_extensions
			.as_ref()
			.and_then(|v| v.thinking_budget_tokens)
	}

	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		tool_name_map: Option<&super::BedrockToolNameMap>,
		namespaces: Option<&crate::conversion::namespace_tools::NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<bedrock::ConverseResponse>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let provider_usage = resp.usage.as_ref().map(super::super::ProviderUsage::from);
		let finish_reasons = types::finish_reasons([types::serialize_str(&resp.stop_reason)]);
		let mut dropped = ir::Drops::logged("bedrock reply fields not sent to responses");
		let reply = resp.into_ir(ir::bedrock::decode::ReplyContext {
			id: format!("resp_{:016x}", rand::rng().random::<u64>()),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		let stop_reason = reply.stop_reason.clone();
		let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
		keep_bedrock_reply_shape(&mut typed, &stop_reason);
		if let Some(namespaces) = namespaces {
			namespaces.restore_response(&mut typed);
		}
		let passthrough =
			json::convert::<_, types::responses::Response>(&typed).map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: provider_usage,
			id: None,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	/// Converse takes media only from the user. A Responses request with media elsewhere is refused
	/// rather than sent without it.
	fn require_media_in_user_messages(request: &ir::Request) -> Result<(), AIError> {
		for item in &request.history {
			let ir::ItemKind::Message { role, parts, .. } = &item.kind else {
				continue;
			};
			if *role == ir::Role::User {
				continue;
			}
			for (_, part) in parts {
				let message = match part {
					ir::Part::Image { .. } => {
						strng::literal!("bedrock image inputs are only supported on user messages")
					},
					ir::Part::Document(_) | ir::Part::File(_) => {
						strng::literal!("bedrock document inputs are only supported on user messages")
					},
					ir::Part::Text(_) | ir::Part::Unread { .. } => continue,
				};
				return Err(AIError::UnsupportedConversion(message));
			}
		}
		Ok(())
	}

	/// The reply shape Responses clients of Bedrock expect: a cut-off reply is incomplete with
	/// `max_tokens`, a filtered one fails, every item is incomplete when the reply stopped early,
	/// and call ids double as item ids.
	fn keep_bedrock_reply_shape(response: &mut responses::Response, stop_reason: &ir::StopReason) {
		match stop_reason {
			ir::StopReason::Length | ir::StopReason::ContextWindow => {
				response.incomplete_details = Some(responses::IncompleteDetails {
					reason: "max_tokens".to_string(),
				});
			},
			ir::StopReason::ContentFilter => {
				response.status = responses::Status::Failed;
				response.incomplete_details = None;
				response.error = Some(responses::ResponseError {
					code: responses::ResponseErrorCode::Other("content_filter".to_string()),
					message: "Content filtered by guardrails".to_string(),
					misalignment: None,
					param: None,
					r#type: None,
				});
			},
			_ => {},
		}
		let stopped_early = !matches!(response.status, responses::Status::Completed);
		for item in &mut response.output {
			if stopped_early {
				ir::responses::write::mark_incomplete(item);
			}
			if let responses::OutputItem::FunctionCall(call) = item {
				call.id = Some(call.call_id.clone());
			}
		}
	}

	pub fn translate_error(bytes: &Bytes) -> Result<Bytes, AIError> {
		let message = super::error_message(bytes);
		let m = crate::types::completions::typed::ChatCompletionErrorResponse {
			event_id: None,
			error: crate::types::completions::typed::ChatCompletionError {
				r#type: Some("invalid_request_error".to_string()),
				message,
				param: None,
				code: None,
				event_id: None,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}

	#[allow(clippy::too_many_arguments)]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		_message_id: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		let mut saw_token = false;
		let mut last_token_at: Option<Instant> = None;
		let mut pending_stop_reason: Option<bedrock::StopReason> = None;
		let mut pending_usage: Option<bedrock::TokenUsage> = None;
		// Terminal events must carry the full output even when content logging is disabled.
		let mut text = String::new();
		let mut completed_items: Vec<(u32, OutputItem)> = Vec::new();
		let mut logged_tool_calls =
			crate::conversion::messages::StreamingToolCalls::new(log_content.tool_calls);

		// Track tool calls for streaming: (content_block_index -> (item_id, name, arguments, output_index))
		// output_index is the stable position of this tool call in the response output array.
		let mut tool_calls: HashMap<i32, (String, String, String, u32)> = HashMap::new();

		// Track reasoning blocks: (content_block_index -> (item_id, output_index, text, signature, redacted_content))
		let mut reasoning_blocks: HashMap<i32, (String, u32, String, String, Vec<u8>)> = HashMap::new();

		// Output indices are assigned in stream order, so reasoning precedes the message it led to.
		let mut next_output_index: u32 = 0;
		let mut message_output_index: Option<u32> = None;

		// Track sequence numbers and item IDs
		let mut sequence_number: u64 = 0;
		let response_id = format!("resp_{:016x}", rand::rng().random::<u64>());

		// Track message item ID for text content
		let message_item_id = format!("msg_{:016x}", rand::rng().random::<u64>());
		let model = model.to_string();

		let response_builder = crate::types::responses::ResponseBuilder::new(response_id, model);

		let make_output_part = |text: String| {
			OutputContent::OutputText(OutputTextContent {
				annotations: Vec::new(),
				logprobs: None,
				text,
			})
		};

		parse::aws_sse::transform_multi(b, buffer_limit, move |aws_event| {
			tracing::debug!("Raw AWS event - headers: {:?}", aws_event.headers());
			if let Ok(body_str) = std::str::from_utf8(aws_event.payload()) {
				tracing::debug!("AWS event body: {}", body_str);
			}

			let event = match bedrock::ConverseStreamOutput::deserialize(aws_event) {
				Ok(e) => e,
				Err(e) => {
					tracing::error!(error = %e, "failed to deserialize bedrock stream event");
					sequence_number += 1;
					return vec![(
						"error",
						ResponseStreamEvent::ResponseError(ResponseErrorEvent {
							sequence_number,
							code: None,
							message: "Stream processing error".to_string(),
							param: None,
						}),
					)];
				},
			};

			let mut events = match event {
				bedrock::ConverseStreamOutput::MessageStart(_start) => {
					let mut events: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();

					sequence_number += 1;
					let created_event = response_builder.created_event(sequence_number);
					events.push(("event", created_event));

					events
				},
				bedrock::ConverseStreamOutput::ContentBlockStart(start) => {
					match start.start {
						Some(bedrock::ContentBlockStart::ToolUse(tu)) => {
							let tool_call_item_id = format!("call_{:016x}", rand::rng().random::<u64>());
							let output_index = next_output_index;
							next_output_index += 1;
							let restored_name = super::restore_tool_name(tool_name_map.as_ref(), &tu.name);
							logged_tool_calls.start(
								start.content_block_index as usize,
								tu.tool_use_id.as_str(),
								restored_name.as_str(),
								&serde_json::Value::Null,
							);
							tool_calls.insert(
								start.content_block_index,
								(
									tool_call_item_id.clone(),
									restored_name.clone(),
									String::new(),
									output_index,
								),
							);

							sequence_number += 1;
							let item_added_event =
								ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
									sequence_number,
									output_index,
									item: OutputItem::FunctionCall(FunctionToolCall {
										arguments: String::new(),
										call_id: tool_call_item_id.clone(),
										namespace: None,
										name: restored_name,
										caller: None,
										id: Some(tool_call_item_id),
										status: Some(OutputStatus::InProgress),
										r#async: None,
									}),
								});

							vec![("event", item_added_event)]
						},
						// Text and reasoning items are opened by their first delta.
						_ => vec![],
					}
				},
				bedrock::ConverseStreamOutput::ContentBlockDelta(delta) => {
					let mut out: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();

					let now = Instant::now();
					if !saw_token {
						saw_token = true;
						last_token_at = Some(now);
						log.update(|r| {
							r.response.first_token = Some(now);
						});
					} else if let Some(prev) = last_token_at.replace(now) {
						let gap = now.duration_since(prev);
						log.update(|r| r.response.inter_chunk_latencies.record(gap));
					}

					if let Some(d) = delta.delta {
						match d {
							bedrock::ContentBlockDelta::Text(delta) => {
								text.push_str(&delta);
								let output_index = *message_output_index.get_or_insert_with(|| {
									let output_index = next_output_index;
									next_output_index += 1;
									sequence_number += 1;
									out.push((
										"event",
										ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
											sequence_number,
											output_index,
											item: OutputItem::Message(OutputMessage {
												content: Vec::new(),
												id: message_item_id.clone(),
												role: AssistantRole::Assistant,
												phase: None,
												status: OutputStatus::InProgress,
											}),
										}),
									));
									sequence_number += 1;
									out.push((
										"event",
										ResponseStreamEvent::ResponseContentPartAdded(ResponseContentPartAddedEvent {
											sequence_number,
											item_id: message_item_id.clone(),
											output_index,
											content_index: 0,
											part: make_output_part(String::new()),
										}),
									));
									output_index
								});
								sequence_number += 1;
								let delta_event =
									ResponseStreamEvent::ResponseOutputTextDelta(ResponseTextDeltaEvent {
										sequence_number,
										item_id: message_item_id.clone(),
										output_index,
										content_index: 0,
										delta,
										logprobs: None,
									});
								out.push(("event", delta_event));
							},
							bedrock::ContentBlockDelta::ReasoningContent(rc) => {
								let (item_id, output_index, reasoning_text, signature, redacted_content) =
									reasoning_blocks
										.entry(delta.content_block_index)
										.or_insert_with(|| {
											let item_id = format!("rs_{:016x}", rand::rng().random::<u64>());
											let output_index = next_output_index;
											next_output_index += 1;
											sequence_number += 1;
											out.push((
												"event",
												ResponseStreamEvent::ResponseOutputItemAdded(
													ResponseOutputItemAddedEvent {
														sequence_number,
														output_index,
														item: OutputItem::Reasoning(ReasoningItem {
															id: Some(item_id.clone()),
															summary: vec![],
															content: None,
															encrypted_content: None,
															status: Some(OutputStatus::InProgress),
														}),
													},
												),
											));
											(
												item_id,
												output_index,
												String::new(),
												String::new(),
												Vec::new(),
											)
										});
								match rc {
									bedrock::ReasoningContentBlockDelta::Text(t) => {
										reasoning_text.push_str(&t);
										sequence_number += 1;
										let delta_event = ResponseStreamEvent::ResponseReasoningTextDelta(
											ResponseReasoningTextDeltaEvent {
												sequence_number,
												item_id: item_id.clone(),
												output_index: *output_index,
												content_index: 0,
												delta: t,
											},
										);
										out.push(("event", delta_event));
									},
									// Signatures and redacted content are only exposed once complete, on the item done event.
									bedrock::ReasoningContentBlockDelta::Signature(sig) => signature.push_str(&sig),
									bedrock::ReasoningContentBlockDelta::RedactedContent(data) => {
										redacted_content.extend(data);
									},
									bedrock::ReasoningContentBlockDelta::Unknown => {},
								}
							},
							bedrock::ContentBlockDelta::ToolUse(tu) => {
								logged_tool_calls.append_arguments(delta.content_block_index as usize, &tu.input);
								if let Some((item_id, _name, arguments, output_index)) =
									tool_calls.get_mut(&delta.content_block_index)
								{
									arguments.push_str(&tu.input);

									sequence_number += 1;
									let delta_event = ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
										ResponseFunctionCallArgumentsDeltaEvent {
											sequence_number,
											item_id: item_id.clone(),
											output_index: *output_index,
											delta: tu.input,
										},
									);
									out.push(("event", delta_event));
								}
							},
						}
					}

					out
				},
				bedrock::ConverseStreamOutput::ContentBlockStop(stop) => {
					let mut events: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();

					if let Some((item_id, name, mut arguments, output_index)) =
						tool_calls.remove(&stop.content_block_index)
					{
						// Bedrock streams an empty input for zero-argument tools; send `{}` so arguments are valid JSON.
						if arguments.is_empty() {
							arguments.push_str("{}");
							sequence_number += 1;
							events.push((
								"event",
								ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
									ResponseFunctionCallArgumentsDeltaEvent {
										sequence_number,
										item_id: item_id.clone(),
										output_index,
										delta: arguments.clone(),
									},
								),
							));
						}
						sequence_number += 1;
						let args_done_event = ResponseStreamEvent::ResponseFunctionCallArgumentsDone(
							ResponseFunctionCallArgumentsDoneEvent {
								name: Some(name.clone()),
								sequence_number,
								item_id: item_id.clone(),
								output_index,
								arguments: arguments.clone(),
							},
						);
						events.push(("event", args_done_event));

						let item = OutputItem::FunctionCall(FunctionToolCall {
							arguments,
							call_id: item_id.clone(),
							namespace: None,
							name,
							caller: None,
							id: Some(item_id),
							status: Some(OutputStatus::Completed),
							r#async: None,
						});
						completed_items.push((output_index, item.clone()));
						sequence_number += 1;
						let item_done_event =
							ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
								sequence_number,
								output_index,
								item,
							});
						events.push(("event", item_done_event));
					} else if let Some((item_id, output_index, reasoning_text, signature, redacted_content)) =
						reasoning_blocks.remove(&stop.content_block_index)
					{
						if !reasoning_text.is_empty() {
							sequence_number += 1;
							let text_done_event =
								ResponseStreamEvent::ResponseReasoningTextDone(ResponseReasoningTextDoneEvent {
									sequence_number,
									item_id: item_id.clone(),
									output_index,
									content_index: 0,
									text: reasoning_text.clone(),
								});
							events.push(("event", text_done_event));
						}
						let (content, encrypted_content) = if redacted_content.is_empty() {
							let encrypted_content = (!signature.is_empty()).then(|| {
								ReasoningCarrier::Thinking {
									thinking: reasoning_text.clone(),
									signature,
								}
								.encode()
							});
							(
								Some(vec![ReasoningItemContent::ReasoningText(
									ReasoningTextContent {
										text: reasoning_text,
									},
								)]),
								encrypted_content,
							)
						} else {
							let data = base64::prelude::BASE64_STANDARD.encode(redacted_content);
							(
								None,
								Some(ReasoningCarrier::RedactedThinking { data }.encode()),
							)
						};
						let item = OutputItem::Reasoning(ReasoningItem {
							id: Some(item_id),
							summary: vec![],
							content,
							encrypted_content,
							status: Some(OutputStatus::Completed),
						});
						completed_items.push((output_index, item.clone()));
						sequence_number += 1;
						let item_done_event =
							ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
								sequence_number,
								output_index,
								item,
							});
						events.push(("event", item_done_event));
					}

					events
				},
				bedrock::ConverseStreamOutput::MessageStop(stop) => {
					if let Some(reason) = crate::types::serialize_str(&stop.stop_reason) {
						log.update(|r| r.response.set_finish_reason(0, reason.clone()));
					}
					pending_stop_reason = Some(stop.stop_reason);
					vec![]
				},
				bedrock::ConverseStreamOutput::Metadata(meta) => {
					if let Some(usage) = meta.usage {
						log.update(|r| {
							r.response.output_tokens = Some(usage.output_tokens as u64);
							r.response.input_tokens = Some(usage.input_tokens as u64);
							r.response.total_tokens = Some(usage.total_tokens as u64);
							r.response.cached_input_tokens = usage.cache_read_input_tokens.map(|i| i as u64);
							r.response.cache_creation_input_tokens =
								usage.cache_write_input_tokens.map(|i| i as u64);
							r.response.cache_creation_1h_input_tokens =
								usage.cache_write_input_tokens_for("1h").map(|i| i as u64);
						});
						pending_usage = Some(usage);
					}

					let mut out: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();
					let stop = pending_stop_reason.take();
					let usage_data = pending_usage.take();
					let output_status = stop
						.as_ref()
						.map(responses_output_status)
						.unwrap_or(OutputStatus::Completed);

					if let Some(output_index) = message_output_index {
						sequence_number += 1;
						let part_done_event =
							ResponseStreamEvent::ResponseContentPartDone(ResponseContentPartDoneEvent {
								sequence_number,
								item_id: message_item_id.clone(),
								output_index,
								content_index: 0,
								part: make_output_part(text.clone()),
							});
						out.push(("event", part_done_event));

						let item = OutputItem::Message(OutputMessage {
							content: vec![responses::OutputMessageContent::OutputText(
								OutputTextContent {
									annotations: vec![],
									logprobs: None,
									text: text.clone(),
								},
							)],
							id: message_item_id.clone(),
							role: AssistantRole::Assistant,
							phase: None,
							status: output_status,
						});
						completed_items.push((output_index, item.clone()));
						sequence_number += 1;
						let message_done_event =
							ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
								sequence_number,
								output_index,
								item,
							});
						out.push(("event", message_done_event));
					}
					completed_items.sort_by_key(|(index, _)| *index);
					let output: Vec<_> = completed_items.drain(..).map(|(_, item)| item).collect();

					let response_status = match stop.as_ref() {
						Some(bedrock::StopReason::EndTurn)
						| Some(bedrock::StopReason::StopSequence)
						| Some(bedrock::StopReason::ToolUse)
						| None => responses::Status::Completed,
						Some(bedrock::StopReason::MaxTokens)
						| Some(bedrock::StopReason::ModelContextWindowExceeded) => responses::Status::Incomplete,
						Some(bedrock::StopReason::ContentFiltered)
						| Some(bedrock::StopReason::GuardrailIntervened) => responses::Status::Failed,
					};
					let finish_reason = crate::types::serialize_str(&response_status);
					log.update(|r| {
						r.response.completion = log_content.completion.then(|| vec![text.clone()]);
						r.response.output_messages =
							logged_tool_calls.take_output_messages(finish_reason.clone());
					});

					let usage_obj = usage_data.map(|u| {
						let input_tokens = u.input_tokens
							+ u.cache_read_input_tokens.unwrap_or_default()
							+ u.cache_write_input_tokens.unwrap_or_default();
						ResponseUsage {
							input_tokens: input_tokens as u32,
							output_tokens: u.output_tokens as u32,
							total_tokens: u.total_tokens as u32,
							input_tokens_details: InputTokenDetails {
								cached_tokens: u.cache_read_input_tokens.unwrap_or(0) as u32,
								cache_write_tokens: u.cache_write_input_tokens.map(|tokens| tokens as i64),
								cache_write_tokens_details: None,
							},
							output_tokens_details: OutputTokenDetails {
								reasoning_tokens: 0,
							},
						}
					});

					sequence_number += 1;
					let mut done_event = match stop {
						Some(bedrock::StopReason::EndTurn) | Some(bedrock::StopReason::StopSequence) | None => {
							response_builder.completed_event(sequence_number, usage_obj)
						},
						Some(bedrock::StopReason::MaxTokens)
						| Some(bedrock::StopReason::ModelContextWindowExceeded) => response_builder.incomplete_event(
							sequence_number,
							usage_obj,
							IncompleteDetails {
								reason: "max_tokens".to_string(),
							},
						),
						Some(bedrock::StopReason::ContentFiltered)
						| Some(bedrock::StopReason::GuardrailIntervened) => response_builder.failed_event(
							sequence_number,
							usage_obj,
							ResponseError {
								code: ResponseErrorCode::Other("content_filter".to_string()),
								message: "Content filtered by guardrails".to_string(),
								misalignment: None,
								param: None,
								r#type: None,
							},
						),
						Some(bedrock::StopReason::ToolUse) => {
							response_builder.completed_event(sequence_number, usage_obj)
						},
					};

					match &mut done_event {
						ResponseStreamEvent::ResponseCompleted(event) => event.response.output = output,
						ResponseStreamEvent::ResponseIncomplete(event) => event.response.output = output,
						ResponseStreamEvent::ResponseFailed(event) => event.response.output = output,
						_ => {},
					}

					out.push(("event", done_event));
					out
				},
			};
			if let Some(namespaces) = &namespaces {
				for (_, event) in &mut events {
					namespaces.restore_event(event);
				}
			}
			events
		})
	}
}

pub use helpers::filter_native_beta_header;

pub(super) mod helpers {
	use std::collections::{HashMap, HashSet};
	use std::sync::LazyLock;

	use itertools::Itertools;

	use crate::AIError;
	use crate::conversion::ir;
	use crate::types::messages::typed::CacheCreation;

	// Betas Bedrock accepts (Runtime, Mantle, and Converse); it rejects any other value. Checked
	// against Bedrock 2026-11-15. AGENTGATEWAY_BEDROCK_ANTHROPIC_BETA_HEADERS replaces this list,
	// and `default` in it expands to this list.
	const DEFAULT_ALLOWED_BETA_HEADERS: &[&str] = &[
		"afk-mode-2026-01-31",
		"auto-mode-classifier-2026-07-16",
		"claude-code-20250219",
		"compact-2026-01-12",
		"compact-2026-09-04",
		"computer-use-2024-10-22",
		"computer-use-2025-01-24",
		"computer-use-2025-11-24",
		"context-1m-2025-08-07",
		"context-management-2025-06-27",
		"dangerous-tool-use-2026-09-03",
		"dev-full-thinking-2025-05-14",
		"effort-2025-11-24",
		"fallback-credit-2026-06-01",
		"fallback-credit-2026-07-01",
		"fast-mode-2026-02-01",
		"fine-grained-tool-streaming-2025-05-14",
		"inline-tools-2026-09-15",
		"interleaved-thinking-2025-05-14",
		"mid-conversation-output-config-2026-07-01",
		"mid-conversation-system-2026-04-07",
		"mid-conversation-system-clear-at-2026-08-21",
		"mid-conversation-tool-changes-2026-07-01",
		"model-context-window-exceeded-2025-08-26",
		"output-128k-2025-02-19",
		"pdfs-2024-09-25",
		"per-turn-control-2026-07-01",
		"server-side-fallback-2026-06-01",
		"structured-outputs-2025-11-13",
		"structured-outputs-2025-12-15",
		"task-budgets-2026-03-13",
		"thinking-binding-controls-2026-08-01",
		"thinking-display-updates-2026-08-18",
		"thinking-token-count-2026-05-13",
		"token-counting-2024-11-01",
		"token-efficient-tools-2025-02-19",
		"tool-examples-2025-10-29",
		"tool-search-tool-2025-10-19",
		"web-search-2025-03-05",
	];
	// Accepted on the Anthropic Messages APIs, but rejected by Converse.
	const CONVERSE_UNSUPPORTED_BETA_HEADERS: &[&str] = &[
		"compact-2026-01-12",
		"compact-2026-09-04",
		"tool-search-tool-2025-10-19",
	];
	// First-party Anthropic betas that Bedrock splits into its own: advanced tool use is tool search
	// plus tool use examples there (programmatic tool calling has no Bedrock beta).
	const BEDROCK_BETA_HEADER_NAMES: &[(&str, &[&str])] = &[(
		"advanced-tool-use-2025-11-20",
		&["tool-search-tool-2025-10-19", "tool-examples-2025-10-29"],
	)];
	const ALLOWED_BETA_HEADERS_ENV: &str = "AGENTGATEWAY_BEDROCK_ANTHROPIC_BETA_HEADERS";
	const DEFAULT_SENTINEL: &str = "default";

	static ALLOWED_BETA_HEADERS: LazyLock<Vec<String>> = LazyLock::new(|| {
		let default_allowed_beta_headers = || {
			DEFAULT_ALLOWED_BETA_HEADERS
				.iter()
				.map(|feature| feature.to_string())
				.collect::<Vec<_>>()
		};
		let Ok(env) = std::env::var(ALLOWED_BETA_HEADERS_ENV) else {
			return default_allowed_beta_headers();
		};

		env
			.split(',')
			.map(str::trim)
			.filter(|feature| !feature.is_empty())
			.flat_map(|feature| {
				if feature == DEFAULT_SENTINEL {
					default_allowed_beta_headers()
				} else {
					vec![feature.to_string()]
				}
			})
			.collect()
	});
	use crate::types::bedrock;

	/// A Chat Completions or Responses effort says how hard to reason, not Anthropic's output
	/// effort. Beside the gateway's budget it reaches only models that take an effort or reason
	/// adaptively; a model with a fixed budget gets the budget alone.
	pub fn effort_beside_budget(
		request: &mut ir::Request,
		model: &str,
		catalog: crate::model_catalog::Catalog<'_>,
	) {
		let Some(ir::ReasoningField {
			value: ir::ReasoningMode::Budget { .. },
			..
		}) = request.reasoning.mode
		else {
			return;
		};
		let capabilities = crate::model_catalog::anthropic_thinking_capabilities(model, catalog);
		let adaptive = capabilities.adaptive && !capabilities.legacy;
		if !adaptive && !ir::bedrock::render::reasons_by_effort(model) {
			request.reasoning.effort = None;
		}
	}

	/// Bedrock requires `toolConfig` for tool history, so use a placeholder tool.
	pub fn ensure_tool_config_for_history(req: &mut bedrock::ConverseRequest) {
		if req.tool_config.is_some() {
			return;
		}
		let has_tool_blocks = req.messages.iter().any(|message| {
			message.content.iter().any(|block| {
				matches!(
					block,
					bedrock::ContentBlock::ToolUse(_) | bedrock::ContentBlock::ToolResult(_)
				)
			})
		});
		if has_tool_blocks {
			req.tool_config = Some(bedrock::ToolConfiguration {
				tools: vec![bedrock::Tool::ToolSpec(bedrock::ToolSpecification {
					name: "agentgateway_dummy_do_not_call".to_string(),
					description: None,
					input_schema: Some(bedrock::ToolInputSchema::Json(
						serde_json::json!({ "type": "object" }),
					)),
				})],
				tool_choice: None,
			});
		}
	}

	pub fn cache_creation(usage: &bedrock::TokenUsage) -> Option<CacheCreation> {
		(!usage.cache_details.is_empty()).then(|| CacheCreation {
			ephemeral_5m_input_tokens: Some(usage.cache_write_input_tokens_for("5m").unwrap_or_default()),
			ephemeral_1h_input_tokens: Some(usage.cache_write_input_tokens_for("1h").unwrap_or_default()),
		})
	}

	pub fn create_cache_point() -> bedrock::CachePointBlock {
		bedrock::CachePointBlock {
			ttl: None,
			r#type: bedrock::CachePointType::Default,
		}
	}

	pub trait CachePointTarget {
		fn push_cache_point(&mut self, cache_point: bedrock::CachePointBlock);
	}

	impl CachePointTarget for Vec<bedrock::ContentBlock> {
		fn push_cache_point(&mut self, cache_point: bedrock::CachePointBlock) {
			self.push(bedrock::ContentBlock::CachePoint(cache_point));
		}
	}

	impl CachePointTarget for Vec<bedrock::SystemContentBlock> {
		fn push_cache_point(&mut self, cache_point: bedrock::CachePointBlock) {
			self.push(bedrock::SystemContentBlock::CachePoint { cache_point });
		}
	}

	impl CachePointTarget for Vec<bedrock::Tool> {
		fn push_cache_point(&mut self, cache_point: bedrock::CachePointBlock) {
			self.push(bedrock::Tool::CachePoint(cache_point));
		}
	}

	pub trait CachePoint {
		fn cache_point(self) -> Option<bedrock::CachePointBlock>;
	}

	impl CachePoint for bedrock::CachePointBlock {
		fn cache_point(self) -> Option<bedrock::CachePointBlock> {
			Some(self)
		}
	}

	impl CachePoint for Option<ir::CacheMark> {
		fn cache_point(self) -> Option<bedrock::CachePointBlock> {
			let ir::CacheMark { ttl } = self?;
			Some(bedrock::CachePointBlock {
				ttl,
				..create_cache_point()
			})
		}
	}

	/// Place the breakpoint after the last eligible block in the retained prefix.
	pub fn insert_cache_point_on_retained_prefix(
		content: &mut Vec<bedrock::ContentBlock>,
		messages: &mut [bedrock::Message],
		system: Option<&mut Vec<bedrock::SystemContentBlock>>,
		breakpoint: impl CachePoint,
		cache_points_used: &mut usize,
	) {
		let prefix = std::iter::once(content)
			.chain(
				messages
					.iter_mut()
					.rev()
					.map(|message| &mut message.content),
			)
			.find(|blocks| {
				blocks
					.iter()
					.any(|block| !matches!(block, bedrock::ContentBlock::ReasoningContent(_)))
			});
		if let Some(prefix) = prefix {
			insert_cache_point_on_prefix(prefix, breakpoint, cache_points_used);
		} else if let Some(system) = system
			&& matches!(
				system.last(),
				Some(bedrock::SystemContentBlock::Text { .. })
			) {
			maybe_insert_cache_point(system, breakpoint, cache_points_used);
		}
	}

	pub fn insert_cache_point_on_prefix(
		content: &mut Vec<bedrock::ContentBlock>,
		breakpoint: impl CachePoint,
		cache_points_used: &mut usize,
	) {
		if *cache_points_used >= 4 {
			return;
		}
		let Some(point) = breakpoint.cache_point() else {
			return;
		};
		let Some(index) = content
			.iter()
			.rposition(|block| !matches!(block, bedrock::ContentBlock::ReasoningContent(_)))
		else {
			return;
		};
		if !matches!(content[index], bedrock::ContentBlock::CachePoint(_)) {
			content.insert(index + 1, bedrock::ContentBlock::CachePoint(point));
			*cache_points_used += 1;
		}
	}

	pub fn maybe_insert_cache_point(
		target: &mut impl CachePointTarget,
		breakpoint: impl CachePoint,
		cache_points_used: &mut usize,
	) {
		if *cache_points_used >= 4 {
			return;
		}
		if let Some(point) = breakpoint.cache_point() {
			target.push_cache_point(point);
			*cache_points_used += 1;
		}
	}

	fn has_cache_point(req: &bedrock::ConverseRequest) -> bool {
		let mut system = req.system.iter().flatten();
		let mut messages = req.messages.iter().flat_map(|m| &m.content);
		let mut tools = req.tool_config.iter().flat_map(|t| &t.tools);
		system.any(|b| matches!(b, bedrock::SystemContentBlock::CachePoint { .. }))
			|| messages.any(|b| matches!(b, bedrock::ContentBlock::CachePoint(_)))
			|| tools.any(|t| matches!(t, bedrock::Tool::CachePoint(_)))
	}

	pub fn apply_prompt_caching(
		req: &mut bedrock::ConverseRequest,
		caching: &crate::PromptCachingConfig,
	) {
		let support = prompt_caching_support(&req.model_id);
		tracing::debug!(
			?caching,
			model = req.model_id,
			?support,
			"prompt caching policy"
		);
		// Client cache points take precedence over the policy.
		if support == CachingSupport::None || has_cache_point(req) {
			return;
		}
		let mut cache_points_used = 0;
		if caching.cache_system
			&& let Some(system) = &mut req.system
			&& caching
				.min_tokens
				.is_none_or(|min| estimate_system_tokens(system) >= min)
		{
			maybe_insert_cache_point(system, create_cache_point(), &mut cache_points_used);
		}
		// Cache the conversation history, not the current turn; the offset moves the point further
		// back, clamped to the first message.
		if caching.cache_messages
			&& let Some(idx) = req.messages.len().checked_sub(2)
		{
			let idx = idx.saturating_sub(caching.cache_message_offset);
			insert_cache_point_on_prefix(
				&mut req.messages[idx].content,
				create_cache_point(),
				&mut cache_points_used,
			);
		}
		if caching.cache_tools
			&& support == CachingSupport::Full
			&& let Some(tool_config) = &mut req.tool_config
			&& !tool_config.tools.is_empty()
		{
			maybe_insert_cache_point(
				&mut tool_config.tools,
				create_cache_point(),
				&mut cache_points_used,
			);
		}
	}

	/// Where a model accepts cache points.
	/// https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-caching.html#prompt-caching-models
	#[derive(Debug, PartialEq)]
	enum CachingSupport {
		None,
		/// System and messages only; Nova models do not support cache points in tool definitions.
		NoTools,
		Full,
	}

	fn prompt_caching_support(model_id: &str) -> CachingSupport {
		let model_lower = model_id.to_lowercase();
		if model_lower.contains("anthropic.claude") {
			let excluded = ["claude-instant", "claude-v1", "claude-v2"];
			if excluded.iter().any(|pattern| model_lower.contains(pattern)) {
				return CachingSupport::None;
			}
			return CachingSupport::Full;
		}
		if model_lower.contains("amazon.nova") {
			return CachingSupport::NoTools;
		}
		if model_lower.contains(":application-inference-profile/") {
			// If they are using inference profiles, the model name is obscured; we have no clue whether
			// It's supported or not.
			// Instead, we assume true; if users want to use models without support they can turn off caching manually.
			return CachingSupport::Full;
		}
		CachingSupport::None
	}

	fn estimate_system_tokens(system: &[bedrock::SystemContentBlock]) -> usize {
		crate::conversion::estimate_tokens(system.iter().filter_map(|block| match block {
			bedrock::SystemContentBlock::Text { text } => Some(text.as_str()),
			bedrock::SystemContentBlock::CachePoint { .. } => None,
		}))
	}

	/// Extract metadata from x-bedrock-metadata header.
	/// Gateway operators can use CEL transformation to populate this header with extauthz data.
	pub fn extract_metadata_from_headers(
		headers: Option<&http::HeaderMap>,
	) -> Option<HashMap<String, String>> {
		const BEDROCK_METADATA_HEADER: &str = "x-bedrock-metadata";

		let header_value = headers?.get(BEDROCK_METADATA_HEADER)?;
		let json_str = header_value.to_str().ok()?;
		let json = serde_json::from_str::<serde_json::Value>(json_str).ok()?;
		Some(extract_flat_metadata(&json))
	}

	/// Extract flat key-value pairs from JSON for Bedrock requestMetadata.
	/// Only extracts top-level primitive values (strings, numbers, booleans).
	pub fn extract_flat_metadata(value: &serde_json::Value) -> HashMap<String, String> {
		let mut metadata = HashMap::new();

		if let serde_json::Value::Object(obj) = value {
			for (key, val) in obj {
				match val {
					serde_json::Value::String(s) => {
						metadata.insert(key.clone(), s.clone());
					},
					serde_json::Value::Number(n) => {
						metadata.insert(key.clone(), n.to_string());
					},
					serde_json::Value::Bool(b) => {
						metadata.insert(key.clone(), b.to_string());
					},
					_ => {}, // Skip nested objects, arrays, null
				}
			}
		}

		metadata
	}

	/// Betas for Converse's `additionalModelRequestFields.anthropic_beta`.
	/// A client header that is not valid text is ignored.
	pub fn converse_betas<'a>(
		headers: Option<&'a http::HeaderMap>,
		required: Option<&'static str>,
	) -> Vec<&'a str> {
		let requested = headers
			.and_then(|headers| beta_headers(headers, |_| true).ok())
			.unwrap_or_default();
		requested
			.into_iter()
			.chain(required)
			.filter(|feature| {
				ALLOWED_BETA_HEADERS.iter().any(|f| f == feature)
					&& !CONVERSE_UNSUPPORTED_BETA_HEADERS.contains(feature)
			})
			.unique()
			.collect()
	}

	/// Drops `anthropic-beta` values outside the allowlist from a native Anthropic Messages request,
	/// since Bedrock rejects the whole request for any value it does not support.
	pub fn filter_native_beta_header(headers: &mut http::HeaderMap) -> Result<(), AIError> {
		let joined = allowed_beta_headers(headers)?.join(",");
		headers.remove("anthropic-beta");
		if !joined.is_empty() {
			let value = http::HeaderValue::from_str(&joined)
				.map_err(|_| AIError::MissingField("Invalid anthropic-beta header value".into()))?;
			headers.insert("anthropic-beta", value);
		}
		Ok(())
	}

	/// Comma-separated `anthropic-beta` values, across all headers, that are in the allowlist.
	fn allowed_beta_headers(headers: &http::HeaderMap) -> Result<Vec<&str>, AIError> {
		beta_headers(headers, |feature| {
			ALLOWED_BETA_HEADERS.iter().any(|f| f == feature)
		})
	}

	/// Comma-separated `anthropic-beta` values, across all headers, mapped to their Bedrock names,
	/// deduplicated, and passing `filter`.
	fn beta_headers(
		headers: &http::HeaderMap,
		filter: impl Fn(&str) -> bool,
	) -> Result<Vec<&str>, AIError> {
		let mut features = Vec::new();
		let mut seen = HashSet::new();
		for value in headers.get_all("anthropic-beta") {
			let header_str = value
				.to_str()
				.map_err(|_| AIError::MissingField("Invalid anthropic-beta header value".into()))?;
			for feature in header_str.split(',').map(str::trim) {
				for feature in bedrock_beta_header_names(feature) {
					if filter(feature) && seen.insert(feature) {
						features.push(feature);
					}
				}
			}
		}
		Ok(features)
	}

	fn bedrock_beta_header_names(feature: &str) -> impl Iterator<Item = &str> {
		let mapped: Option<&[&str]> = BEDROCK_BETA_HEADER_NAMES
			.iter()
			.find(|(anthropic, _)| *anthropic == feature)
			.map(|(_, bedrock)| *bedrock);
		let unmapped = mapped.is_none().then_some(feature);
		mapped.unwrap_or_default().iter().copied().chain(unmapped)
	}

	pub fn generate_anthropic_message_id() -> String {
		let timestamp = chrono::Utc::now().timestamp_millis();
		let random: u32 = rand::random();
		format!("msg_{:x}{:08x}", timestamp, random)
	}

	/// Push a message, or merge it into the last message if roles match.
	/// Bedrock's Converse API requires strict user/assistant alternation;
	/// this handles the OpenAI convention where each parallel tool result
	/// is a separate `tool` role message (all mapped to Bedrock `User`).
	pub fn push_or_merge_message(messages: &mut Vec<bedrock::Message>, msg: bedrock::Message) {
		if let Some(last) = messages.last_mut()
			&& last.role == msg.role
		{
			last.content.extend(msg.content);
		} else {
			messages.push(msg);
		}
	}
}

pub fn message_id<T>(resp: &Response<T>) -> String {
	resp
		.headers()
		.get(agent_http::x_headers::X_AMZN_REQUESTID)
		.and_then(|s| s.to_str().ok().map(|s| s.to_owned()))
		.unwrap_or_else(|| format!("{:016x}", rand::rng().random::<u64>()))
}
