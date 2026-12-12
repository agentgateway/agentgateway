use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use http::Response;
use rand::RngExt;

use crate::AIError;
use crate::types::bedrock;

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
		self.reply.is_empty()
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

		if is_valid_bedrock_tool_name(&original) && !self.is_taken(&original) {
			self.forward.insert(original.clone(), original.clone());
			return original;
		}

		let sanitized = make_valid_bedrock_tool_name(&original, |name| self.is_taken(name));
		self.forward.insert(original.clone(), sanitized.clone());
		if sanitized != original {
			self.reply.record_tool_name(sanitized.clone(), original);
		}
		sanitized
	}

	/// Whether `register` already handed out `name`, a valid Bedrock tool name. A handed-out name is
	/// either a key of `forward` kept as itself or a rename recorded in `reply`. A valid key of
	/// `forward` that was renamed was renamed only because it was already taken, so this is exact.
	fn is_taken(&self, name: &str) -> bool {
		self.forward.contains_key(name) || self.reply.has_tool_name(name)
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

fn make_valid_bedrock_tool_name(original: &str, is_taken: impl Fn(&str) -> bool) -> String {
	let base = sanitize_bedrock_tool_name_chars(original);
	if base.len() <= BEDROCK_TOOL_NAME_MAX_LEN && !is_taken(&base) {
		return base;
	}

	let mut hasher = std::collections::hash_map::DefaultHasher::new();
	original.hash(&mut hasher);
	let hash = format!("{:06x}", hasher.finish() & 0xFFFFFF);
	let prefix_len = BEDROCK_TOOL_NAME_MAX_LEN - 7;
	let prefix: String = base.chars().take(prefix_len).collect();
	let mut candidate = format!("{prefix}_{hash}");

	let mut counter = 0u32;
	while is_taken(&candidate) {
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
	use agent_http::Body;
	use bytes::Bytes;
	use types::bedrock;
	use types::completions::typed as completions;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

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
			ir::bedrock::RequestContext {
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
		let reply = resp.into_ir(ir::bedrock::ReplyContext {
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

	/// Chunks carry `message_id` and the requested model, which Converse does not name.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		message_id: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
	) -> Body {
		let created = u32::try_from(chrono::Utc::now().timestamp().max(0)).unwrap_or(u32::MAX);
		ir::stream::serve(
			b,
			buffer_limit,
			ir::bedrock::StreamReader::new(
				message_id.to_string(),
				model.to_string(),
				tool_name_map.map(|map| map.reply),
				log_content.tool_calls,
			),
			ir::completions::StreamWriter::new(created),
			log,
			log_content.completion,
			"bedrock converse stream fields not sent to completions",
		)
	}
}

pub mod from_messages {
	use agent_http::Body;
	use bytes::Bytes;
	use types::bedrock;
	use types::messages::typed as messages;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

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
			ir::bedrock::RequestContext {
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
		let mut dropped = ir::Drops::logged("bedrock reply fields not sent to messages");
		let reply = resp.into_ir(ir::bedrock::ReplyContext {
			id: helpers::generate_anthropic_message_id(),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		// Bedrock tool input is already JSON, so it goes to the client as sent.
		let options = ir::messages::ReplyOptions {
			keep_unparsed_tool_input: true,
		};
		let Ok(anthropic) = messages::MessagesResponse::from_ir(reply, (options, &mut dropped));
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

	/// Converse names no reply or model, so the reply gets a new message ID and the requested model.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::bedrock::StreamReader::new(
				helpers::generate_anthropic_message_id(),
				model.to_string(),
				tool_name_map.map(|map| map.reply),
				log_content.tool_calls,
			),
			ir::messages::StreamWriter::new(),
			log,
			log_content.completion,
			"bedrock converse stream fields not sent to messages",
		)
	}
}

pub mod from_responses {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use rand::RngExt;
	use types::bedrock;
	use types::responses::typed as responses;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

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
			request.reasoning.mode = Some(ir::RequestField::new(
				ir::ReasoningMode::Budget {
					tokens: ir::RequestField::new(tokens, "thinking_budget_tokens"),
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
			ir::bedrock::RequestContext {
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
		let reply = resp.into_ir(ir::bedrock::ReplyContext {
			id: format!("resp_{:016x}", rand::rng().random::<u64>()),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
		reuse_call_ids_as_item_ids(&mut typed);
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

	fn reuse_call_ids_as_item_ids(response: &mut responses::Response) {
		for item in &mut response.output {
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

	/// Namespaced calls go out under their namespace and own name.
	#[allow(clippy::too_many_arguments)]
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		model: &str,
		log_content: crate::LogContentFields,
		tool_name_map: Option<super::BedrockToolNameMap>,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::bedrock::StreamReader::new(
				// The writer makes up the response's ID.
				String::new(),
				model.to_string(),
				tool_name_map.map(|map| map.reply),
				log_content.tool_calls,
			),
			ir::responses::StreamWriter::new(namespaces).with_requested_model(model),
			log,
			log_content.completion,
			"bedrock converse stream fields not sent to responses",
		)
	}
}

pub use helpers::filter_native_beta_header;

pub(super) mod helpers {
	use std::collections::HashSet;
	use std::sync::LazyLock;

	use itertools::Itertools;

	use crate::AIError;
	use crate::conversion::ir;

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
		let Some(ir::RequestField {
			value: ir::ReasoningMode::Budget { .. },
			..
		}) = request.reasoning.mode
		else {
			return;
		};
		let capabilities = crate::model_catalog::anthropic_thinking_capabilities(model, catalog);
		let adaptive = capabilities.adaptive && !capabilities.legacy;
		if !adaptive && !ir::bedrock::reasons_by_effort(model) {
			request.reasoning.effort = None;
		}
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
}

pub fn message_id<T>(resp: &Response<T>) -> String {
	resp
		.headers()
		.get(agent_http::x_headers::X_AMZN_REQUESTID)
		.and_then(|s| s.to_str().ok().map(|s| s.to_owned()))
		.unwrap_or_else(|| format!("{:016x}", rand::rng().random::<u64>()))
}

pub mod from_generate_content {
	use bytes::Bytes;
	use types::bedrock;

	use super::helpers;
	use crate::bedrock::Provider;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, logged_response_parsing, types};

	pub fn translate(
		req: &types::generate_content::RequestWithContext,
		provider: &Provider,
		headers: Option<&http::HeaderMap>,
		prompt_caching: Option<&crate::PromptCachingConfig>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Result<super::BedrockRequest, AIError> {
		let mut dropped = ir::Drops::logged("gemini request fields not sent to bedrock");
		let mut request = req.into_ir(&mut dropped)?;
		helpers::effort_beside_budget(
			&mut request,
			req.model.as_deref().unwrap_or_default(),
			catalog,
		);
		let mut tool_names = super::BedrockToolNameMap::default();
		let mut converse = bedrock::ConverseRequest::from_ir(
			request,
			ir::bedrock::RequestContext {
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
		Ok(super::BedrockRequest {
			body: serde_json::to_vec(&converse).map_err(AIError::RequestMarshal)?,
			tool_name_map: tool_names,
			namespaces: Default::default(),
		})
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
		let mut dropped = ir::Drops::logged("bedrock reply fields not sent to gemini");
		let reply = resp.into_ir(ir::bedrock::ReplyContext {
			id: format!("bedrock-{}", chrono::Utc::now().timestamp_millis()),
			model,
			plan: tool_name_map.map(|map| &map.reply),
			dropped: &mut dropped,
		})?;
		Ok(Box::new(super::super::ProviderResponse {
			response: super::super::generate_content::write_client_reply(reply, &mut dropped),
			usage: provider_usage,
			id: None,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}
}
