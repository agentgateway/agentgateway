use agent_core::strng;
use agent_core::strng::Strng;
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::types::{
	ContentScope, NormalizedMessage, NormalizedMessagePart, OutputMessage, OutputMessagePart,
	ResponseType, SimpleChatCompletionMessage,
};
use crate::webhook::{Message, ResponseChoice};
use crate::{AIError, InputFormat, LLMRequest, LLMRequestParams, LLMResponse, json};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Request {
	pub messages: Vec<RequestMessage>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model: Option<String>,

	#[serde(skip_serializing_if = "Option::is_none")]
	pub moderation: Option<serde_json::Value>,

	#[serde(skip_serializing_if = "Option::is_none")]
	pub top_p: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub temperature: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub stream: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub frequency_penalty: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub presence_penalty: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub seed: Option<i64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reasoning_effort: Option<typed::ReasoningEffort>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub stream_options: Option<StreamOptions>,

	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_tokens: Option<u32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_completion_tokens: Option<u32>,

	#[serde(skip_serializing_if = "Option::is_none")]
	pub stop: Option<serde_json::Value>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tools: Option<Vec<serde_json::Value>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tool_choice: Option<serde_json::Value>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub user: Option<String>,

	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl Request {
	pub fn normalize_openai_token_limit(&mut self) {
		if !self.requires_openai_max_completion_tokens() {
			return;
		}
		if self.max_completion_tokens.is_none() {
			self.max_completion_tokens = self.max_tokens;
		}
		self.max_tokens = None;
	}

	fn requires_openai_max_completion_tokens(&self) -> bool {
		self
			.model
			.as_deref()
			.is_some_and(|model| model.starts_with("gpt-") || model.contains("openai.gpt-"))
	}

	/// Reject provider-specific `web_search_options` extension fields (`max_uses`,
	/// `allowed_domains`, `blocked_domains`) before serializing a Chat Completions request to
	/// an OpenAI-compatible upstream that only accepts standard `search_context_size` and
	/// `user_location`.
	pub fn validate_openai_web_search_options(&self) -> Result<(), AIError> {
		let Some(obj) = self
			.rest
			.get("web_search_options")
			.and_then(serde_json::Value::as_object)
		else {
			return Ok(());
		};
		for field in ["max_uses", "allowed_domains", "blocked_domains"] {
			if obj.get(field).is_some_and(|v| !v.is_null()) {
				return Err(AIError::UnsupportedConversion(strng::new(format!(
					"web_search_options.{field} is not supported by OpenAI Chat Completions"
				))));
			}
		}
		Ok(())
	}
}

/// Options for streaming response. Only set this when you set `stream: true`.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct StreamOptions {
	/// If set, an additional chunk will be streamed before the `data: [DONE]` message. The `usage` field on this chunk shows the token usage statistics for the entire request, and the `choices` field will always be an empty array. All other chunks will also include a `usage` field, but with a null value.
	#[serde(default)]
	pub include_usage: bool,

	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Response {
	#[serde(default)]
	pub model: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub service_tier: Option<String>,
	pub usage: Option<Usage>,
	/// A list of chat completion choices. Can be more than one if `n` is greater than 1.
	#[serde(default)]
	pub choices: Vec<Choice>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Choice {
	#[serde(default)]
	pub message: ResponseMessage,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Default, Debug, Deserialize, Serialize, Clone, PartialEq)]
pub struct ResponseMessage {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub content: Option<ResponseContent>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub role: Option<String>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

/// A response message's `content`: usually a string, but some OpenAI-compatible providers
/// (Mistral reasoning models) send an array of typed parts such as `thinking` and `text`.
/// The parts are kept as received so a passthrough response is forwarded unchanged.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum ResponseContent {
	Text(String),
	Parts(Vec<serde_json::Value>),
}

impl From<String> for ResponseContent {
	fn from(s: String) -> Self {
		ResponseContent::Text(s)
	}
}

impl ResponseContent {
	/// The visible text: the string itself, or the `text` parts joined.
	pub fn text(&self) -> String {
		match self {
			ResponseContent::Text(s) => s.clone(),
			ResponseContent::Parts(parts) => parts
				.iter()
				.filter(|p| part_type(p) == Some("text"))
				.filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
				.collect(),
		}
	}

	/// Replaces the visible text. For parts, the first `text` part carries it and the other
	/// `text` parts are dropped; non-text parts such as `thinking` are left in place.
	pub fn set_text(&mut self, text: &str) {
		match self {
			ResponseContent::Text(s) => *s = text.to_string(),
			ResponseContent::Parts(parts) => {
				let mut replaced = false;
				parts.retain_mut(|p| {
					if part_type(p) != Some("text") {
						return true;
					}
					// Masking to "" drops the part instead of leaving `{"text":""}`.
					let keep = !replaced && !text.is_empty();
					replaced = true;
					if keep {
						p["text"] = serde_json::Value::String(text.to_string());
					}
					keep
				});
				if !replaced && !text.is_empty() {
					parts.push(serde_json::json!({"type": "text", "text": text}));
				}
			},
		}
	}

	/// Visits the answer text and the plaintext reasoning carried in `thinking` parts.
	fn visit_text_mut(&mut self, f: &mut dyn FnMut(ContentScope, &mut String)) {
		let parts = match self {
			ResponseContent::Text(s) => return f(ContentScope::Messages, s),
			ResponseContent::Parts(parts) => parts,
		};
		for part in parts {
			match part_type(part) {
				Some("text") => super::visit_json_at(part, &["text"], ContentScope::Messages, f),
				Some("thinking") => match part.get_mut("thinking") {
					Some(serde_json::Value::String(s)) => f(ContentScope::Messages, s),
					Some(serde_json::Value::Array(inner)) => {
						for p in inner.iter_mut().filter(|p| part_type(p) == Some("text")) {
							super::visit_json_at(p, &["text"], ContentScope::Messages, f);
						}
					},
					_ => {},
				},
				_ => {},
			}
		}
	}
}

fn part_type(part: &serde_json::Value) -> Option<&str> {
	part.get("type").and_then(serde_json::Value::as_str)
}

/// Deserializes a response `content` that may be a string or an array of typed parts into its
/// visible text. Used by the typed responses that feed format translations: only `text` parts
/// are kept, since a translated `thinking` block would be replayed as `reasoning_content`,
/// which providers sending parts (Mistral) reject on the next turn.
pub(crate) fn deserialize_content_text<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	#[derive(Deserialize)]
	#[serde(untagged)]
	enum Content {
		Text(String),
		Parts(Vec<Part>),
	}
	#[derive(Deserialize)]
	#[serde(tag = "type", rename_all = "lowercase")]
	enum Part {
		Text {
			text: String,
		},
		#[serde(other)]
		Other,
	}
	Ok(match Option::<Content>::deserialize(d)? {
		None => None,
		Some(Content::Text(s)) => Some(s),
		Some(Content::Parts(parts)) => {
			let mut text: Option<String> = None;
			for part in parts {
				if let Part::Text { text: t } = part {
					text.get_or_insert_default().push_str(&t);
				}
			}
			text
		},
	})
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct UsageCompletionDetails {
	pub reasoning_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub audio_tokens: Option<u64>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct UsagePromptDetails {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cached_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub audio_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_write_tokens: Option<u64>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Default, Debug, Deserialize, Clone, Serialize)]
pub struct Usage {
	/// Number of tokens in the prompt.
	#[serde(default)]
	pub prompt_tokens: u32,
	/// Number of tokens in the generated completion.
	#[serde(default)]
	pub completion_tokens: u32,
	/// Total number of tokens used in the request (prompt + completion).
	#[serde(default)]
	pub total_tokens: u32,
	/// Breakdown of tokens used in a completion.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub completion_tokens_details: Option<UsageCompletionDetails>,
	/// Breakdown of tokens used in the prompt.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt_tokens_details: Option<UsagePromptDetails>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_read_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl Usage {
	/// Output tokens, including reasoning. Gemini's OpenAI-compatible endpoint leaves reasoning
	/// out of `completion_tokens` but counts it in `total_tokens`.
	pub fn output_tokens(&self) -> u32 {
		self
			.completion_tokens
			.max(self.total_tokens.saturating_sub(self.prompt_tokens))
	}
}

impl Response {
	pub fn response_id(&self) -> Option<Strng> {
		self.rest.get("id").and_then(|v| v.as_str()).map(strng::new)
	}

	pub fn finish_reasons(&self) -> Option<Vec<Strng>> {
		super::finish_reasons(
			self
				.choices
				.iter()
				.map(|c| c.rest.get("finish_reason").and_then(|v| v.as_str())),
		)
	}
}

impl ResponseType for Response {
	fn to_llm_response(&self, log_content: crate::LogContentFields) -> LLMResponse {
		let output_messages = if log_content.tool_calls {
			extract_output_messages(&self.choices)
		} else {
			None
		};

		LLMResponse {
			cache_creation_1h_input_tokens: None,
			cache_creation_12h_input_tokens: None,
			usage_lines: Vec::new(),
			input_tokens: self.usage.as_ref().map(|u| u.prompt_tokens as u64),
			input_image_tokens: None,
			input_text_tokens: None,
			input_audio_tokens: self.usage.as_ref().and_then(|u| {
				u.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.audio_tokens)
			}),

			output_tokens: self.usage.as_ref().map(|u| u.output_tokens() as u64),
			output_image_tokens: None,
			output_text_tokens: None,
			output_audio_tokens: self.usage.as_ref().and_then(|u| {
				u.completion_tokens_details
					.as_ref()
					.and_then(|d| d.audio_tokens)
			}),

			total_tokens: self.usage.as_ref().map(|u| u.total_tokens as u64),
			pages: None,
			audio_seconds: None,
			count_tokens: None,

			reasoning_tokens: self.usage.as_ref().and_then(|u| {
				u.completion_tokens_details
					.as_ref()
					.and_then(|d| d.reasoning_tokens)
			}),
			cached_input_tokens: self.usage.as_ref().and_then(|u| {
				u.cache_read_input_tokens.or_else(|| {
					u.prompt_tokens_details
						.as_ref()
						.and_then(|d| d.cached_tokens)
				})
			}),
			cache_creation_input_tokens: self.usage.as_ref().and_then(|u| {
				u.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens)
			}),
			service_tier: self.service_tier.as_deref().map(Into::into),
			provider_model: Some(strng::new(&self.model)),
			served_model: None,
			response_id: self.response_id(),
			finish_reasons: self.finish_reasons(),
			completion: if log_content.completion {
				Some(
					self
						.choices
						.iter()
						.flat_map(|c| c.message.content.as_ref().map(ResponseContent::text))
						.collect_vec(),
				)
			} else {
				None
			},
			output_messages,
			first_token: Default::default(),
			last_token_at: Default::default(),
			inter_chunk_latencies: Default::default(),
		}
	}

	fn set_webhook_choices(&mut self, choices: Vec<ResponseChoice>) -> anyhow::Result<()> {
		if self.choices.len() != choices.len() {
			anyhow::bail!("webhook response message count mismatch");
		}
		for (m, wh) in self.choices.iter_mut().zip(choices) {
			m.message
				.content
				.get_or_insert_with(|| ResponseContent::Text(String::new()))
				.set_text(&wh.message.content);
		}
		Ok(())
	}

	fn to_webhook_choices(&self) -> Vec<ResponseChoice> {
		self
			.choices
			.iter()
			.map(|c| {
				let role = c.message.role.clone().unwrap_or_default().into();
				let content = c
					.message
					.content
					.as_ref()
					.map(ResponseContent::text)
					.unwrap_or_default()
					.into();
				ResponseChoice {
					message: Message { role, content },
				}
			})
			.collect()
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		serde_json::to_vec(&self)
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
		for c in &mut self.choices {
			visit_reasoning_text(&mut c.message.rest, f);
			let mut plain = |scope: ContentScope, text: &mut String| f(scope.into(), text);
			let f = &mut plain;
			if let Some(content) = &mut c.message.content {
				content.visit_text_mut(f);
			}
			super::visit_json_at(&mut c.message.rest, &["refusal"], ContentScope::Messages, f);
			super::visit_json_at(
				&mut c.message.rest,
				&["audio", "transcript"],
				ContentScope::Messages,
				f,
			);
			// tool call args are json-in-json, same as the request side
			if let Some(serde_json::Value::Array(calls)) = c.message.rest.get_mut("tool_calls") {
				for call in calls {
					super::visit_json_at(call, &["function", "arguments"], ContentScope::ToolInput, f);
					super::visit_json_at(call, &["custom", "input"], ContentScope::ToolInput, f);
				}
			}
			super::visit_json_at(
				&mut c.message.rest,
				&["function_call", "arguments"],
				ContentScope::ToolInput,
				f,
			);
		}
	}
}

fn visit_reasoning_text(
	rest: &mut serde_json::Value,
	f: &mut dyn FnMut(crate::types::ResponseText, &mut String),
) {
	let signed = super::has_signature(rest);
	for field in ["reasoning", "reasoning_content"] {
		super::visit_json_at(
			rest,
			&[field],
			ContentScope::Messages,
			&mut |scope, text| {
				f(
					crate::types::ResponseText {
						scope,
						signed: signed && field == "reasoning_content",
					},
					text,
				);
			},
		);
	}
	if let Some(serde_json::Value::Array(details)) = rest.get_mut("reasoning_details") {
		for detail in details {
			let field = match detail.get("type").and_then(serde_json::Value::as_str) {
				Some("reasoning.text") => "text",
				Some("reasoning.summary") => "summary",
				_ => continue,
			};
			let signed = super::has_signature(detail);
			super::visit_json_at(
				detail,
				&[field],
				ContentScope::Messages,
				&mut |scope, text| {
					f(crate::types::ResponseText { scope, signed }, text);
				},
			);
		}
	}
}

fn extract_output_messages(choices: &[Choice]) -> Option<Vec<OutputMessage>> {
	let messages: Vec<OutputMessage> = choices
		.iter()
		.filter_map(|choice| {
			let mut content = Vec::new();

			if let Some(tc_array) = choice
				.message
				.rest
				.get("tool_calls")
				.and_then(|v| v.as_array())
			{
				for (idx, tc_item) in tc_array.iter().enumerate() {
					if let Some(function) = tc_item.get("function").and_then(|v| v.as_object()) {
						let id = tc_item
							.get("id")
							.and_then(|v| v.as_str())
							.map(strng::new)
							.unwrap_or_else(|| format!("tool_call_{idx}").into());
						let name = function.get("name").and_then(|v| v.as_str()).unwrap_or("");
						let arguments = function
							.get("arguments")
							.and_then(|v| v.as_str())
							.map(super::logged_tool_arguments)
							.unwrap_or(serde_json::Value::Object(Default::default()));

						content.push(OutputMessagePart::ToolCall {
							id,
							name: strng::new(name),
							arguments,
						});
					}
				}
			}

			let finish_reason = choice
				.rest
				.get("finish_reason")
				.and_then(|v| v.as_str())
				.map(strng::new);

			(!content.is_empty()).then(|| OutputMessage {
				role: strng::new(choice.message.role.as_deref().unwrap_or("assistant")),
				content,
				finish_reason,
			})
		})
		.collect();

	(!messages.is_empty()).then_some(messages)
}

/// The tool calls of the first choice, the only one a translated reply carries.
pub fn typed_tool_calls(resp: &typed::Response) -> Vec<OutputMessagePart> {
	let Some(choice) = resp.choices.first() else {
		return Vec::new();
	};
	choice
		.message
		.tool_calls
		.iter()
		.flatten()
		.filter_map(|call| match call {
			typed::MessageToolCalls::Function(call) => Some(OutputMessagePart::ToolCall {
				id: strng::new(&call.id),
				name: strng::new(&call.function.name),
				arguments: super::logged_tool_arguments(&call.function.arguments),
			}),
			// A real custom call does not parse yet: providers send it under `custom`, not `custom_tool`.
			typed::MessageToolCalls::Custom(_) => None,
		})
		.collect()
}

/// `rest` keys preserved when a masked text run collapses; see `scan_text_runs`.
const PRESERVED_REST_KEYS: &[&str] = &[
	// Anthropic-style cache breakpoint, accepted by OpenAI-compat providers (Bedrock, OpenRouter)
	"cache_control",
	// OpenAI explicit prompt-cache breakpoint
	"prompt_cache_breakpoint",
];

impl super::RequestType for Request {
	fn input_format() -> crate::InputFormat {
		crate::InputFormat::Completions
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
	fn prepend_prompts(&mut self, prompts: Vec<crate::types::SimpleChatCompletionMessage>) {
		self
			.messages
			.splice(..0, prompts.into_iter().map(convert_message));
	}

	fn append_prompts(&mut self, prompts: Vec<crate::types::SimpleChatCompletionMessage>) {
		self
			.messages
			.extend(prompts.into_iter().map(convert_message));
	}
	fn to_llm_request(&self, provider: Strng, tokenize: bool) -> Result<LLMRequest, AIError> {
		let model = strng::new(self.model.as_deref().unwrap_or_default());
		let input_tokens = if tokenize {
			Some(crate::tokenizer::num_tokens(
				&model,
				&self.get_messages_v2(),
				self.tools.iter().flatten(),
			))
		} else {
			None
		};
		// Pass the original body through
		let llm = LLMRequest {
			input_tokens,
			input_format: InputFormat::Completions,
			cache_convention: crate::CacheTokenConvention::pending(),
			request_model: model,
			provider,
			streaming: self.stream.unwrap_or_default(),
			params: LLMRequestParams {
				temperature: self.temperature.map(Into::into),
				top_p: self.top_p.map(Into::into),
				frequency_penalty: self.frequency_penalty.map(Into::into),
				presence_penalty: self.presence_penalty.map(Into::into),
				seed: self.seed,
				max_tokens: self
					.max_completion_tokens
					.or(self.max_tokens)
					.map(Into::into),
				encoding_format: None,
				dimensions: None,
				reasoning_effort: self.reasoning_effort.as_ref().map(|effort| match effort {
					typed::ReasoningEffort::None => crate::ReasoningEffort::None,
					typed::ReasoningEffort::Minimal => crate::ReasoningEffort::Minimal,
					typed::ReasoningEffort::Low => crate::ReasoningEffort::Low,
					typed::ReasoningEffort::Medium => crate::ReasoningEffort::Medium,
					typed::ReasoningEffort::High => crate::ReasoningEffort::High,
					typed::ReasoningEffort::Xhigh => crate::ReasoningEffort::Xhigh,
					typed::ReasoningEffort::Max => crate::ReasoningEffort::Max,
				}),
			},
			..Default::default()
		};
		Ok(llm)
	}

	fn get_messages(&self) -> Vec<SimpleChatCompletionMessage> {
		self
			.messages
			.iter()
			.map(|m| {
				let content = m
					.content
					.as_ref()
					.map(|c| match c {
						Content::Text(t) => strng::new(t),
						Content::Array(parts) => {
							super::join_text(parts.iter().filter_map(|part| part.text.as_deref()), ' ')
						},
					})
					.unwrap_or_default();
				SimpleChatCompletionMessage {
					role: strng::new(&m.role),
					content,
				}
			})
			.collect()
	}

	fn get_messages_v2(&self) -> Vec<NormalizedMessage> {
		let mut messages = self
			.messages
			.iter()
			.map(|message| {
				let mut parts = Vec::new();
				if let Some(rest) = message.rest.as_object() {
					let reasoning = rest
						.iter()
						.filter(|(key, _)| {
							key.as_str() == "reasoning"
								|| key.starts_with("reasoning_")
								|| key.as_str() == "thinking_blocks"
						})
						.map(|(key, value)| (key.clone(), value.clone()))
						.collect::<serde_json::Map<_, _>>();
					if !reasoning.is_empty() {
						parts.push(NormalizedMessagePart::reasoning(serde_json::Value::Object(
							reasoning,
						)));
					}
				}
				if matches!(message.role.as_str(), "tool" | "function") {
					if let Some(content) = &message.content
						&& let Ok(content) = serde_json::to_value(content)
					{
						parts.push(NormalizedMessagePart::tool_result(
							message.tool_call_id.as_deref().map(strng::new),
							message.name.as_deref().map(strng::new),
							content,
							None,
						));
					}
				} else {
					match &message.content {
						Some(Content::Text(text)) => parts.push(NormalizedMessagePart::text(strng::new(text))),
						Some(Content::Array(content)) => parts.extend(
							content
								.iter()
								.filter_map(|part| part.text.as_deref())
								.map(|text| NormalizedMessagePart::text(strng::new(text))),
						),
						None => {},
					}
				}
				parts.extend(
					message
						.tool_calls
						.iter()
						.flatten()
						.filter_map(crate::types::normalized_tool_call),
				);
				if let Some(function_call) = message.rest.get("function_call")
					&& let Some(call) = crate::types::normalized_tool_call(function_call)
				{
					parts.push(call);
				}
				NormalizedMessage {
					role: strng::new(&message.role),
					parts,
				}
			})
			.collect::<Vec<_>>();
		crate::types::attach_tool_result_names(&mut messages);
		messages
	}

	fn set_messages(&mut self, messages: Vec<SimpleChatCompletionMessage>) {
		self.messages = messages.into_iter().map(convert_message).collect();
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(super::RequestText, &mut String)) {
		for (index, msg) in self.messages.iter_mut().enumerate() {
			let scope = match msg.role.as_str() {
				"tool" | "function" => ContentScope::ToolOutput,
				"system" | "developer" => ContentScope::SystemPrompt,
				_ => ContentScope::Messages,
			};
			let content = super::RequestText::in_message(scope, index);
			match &mut msg.content {
				Some(Content::Text(text)) => f(content, text),
				Some(Content::Array(parts)) => {
					super::scan_text_runs(
						parts,
						" ",
						|p| p.text.as_mut(),
						|p| Some(&mut p.rest),
						PRESERVED_REST_KEYS,
						&mut |text| f(content, text),
					);
				},
				None => {},
			}

			let mut tool_text = |scope: ContentScope, text: &mut String| f(scope.into(), text);
			// in completions API, tool call args are json-in-json
			// avoiding parsing means a mask can potentially break the json
			for call in msg.tool_calls.iter_mut().flatten() {
				super::visit_json_at(
					call,
					&["function", "arguments"],
					ContentScope::ToolInput,
					&mut tool_text,
				);
				super::visit_json_at(
					call,
					&["custom", "input"],
					ContentScope::ToolInput,
					&mut tool_text,
				);
			}
			super::visit_json_at(
				&mut msg.rest,
				&["function_call", "arguments"],
				ContentScope::ToolInput,
				&mut tool_text,
			);
		}
	}
}

fn convert_message(r: SimpleChatCompletionMessage) -> RequestMessage {
	RequestMessage {
		role: r.role.to_string(),
		name: None,
		content: Some(Content::Text(r.content.to_string())),
		tool_call_id: None,
		tool_calls: None,
		rest: Default::default(),
	}
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestMessage {
	pub role: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub content: Option<Content>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tool_call_id: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tool_calls: Option<Vec<serde_json::Value>>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl RequestMessage {
	pub fn message_text(&self) -> Option<&str> {
		self.content.as_ref().and_then(|c| match c {
			Content::Text(t) => Some(t.as_str()),
			// TODO?
			Content::Array(_) => None,
		})
	}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
	Text(String),
	Array(Vec<ContentPart>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContentPart {
	pub r#type: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text: Option<String>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

impl TryInto<typed::Request> for &Request {
	type Error = AIError;

	fn try_into(self) -> Result<typed::Request, Self::Error> {
		json::convert::<_, typed::Request>(self).map_err(AIError::RequestMarshal)
	}
}

// 'typed' provides a typed accessor
pub mod typed {
	#![allow(deprecated)]
	#![allow(deprecated_in_future)]

	use std::collections::HashMap;

	use agent_core::strng::Strng;
	use async_openai::types::chat::{ChatChoiceLogprobs, ChatCompletionResponseMessageAudio};
	#[allow(deprecated)]
	#[allow(deprecated_in_future)]
	pub use async_openai::types::chat::{
		ChatCompletionAudio, ChatCompletionFunctionCall, ChatCompletionFunctions,
		ChatCompletionMessageCustomToolCall, ChatCompletionNamedToolChoice as NamedToolChoice,
		ChatCompletionRequestAssistantMessageAudio as RequestAssistantMessageAudio,
		ChatCompletionRequestAssistantMessageContent as RequestAssistantMessageContent,
		ChatCompletionRequestAssistantMessageContentPart as RequestAssistantMessageContentPart,
		ChatCompletionRequestDeveloperMessage as RequestDeveloperMessage,
		ChatCompletionRequestDeveloperMessageContent as RequestDeveloperMessageContent,
		ChatCompletionRequestDeveloperMessageContentPart as RequestDeveloperMessageContentPart,
		ChatCompletionRequestFunctionMessage as RequestFunctionMessage,
		ChatCompletionRequestMessageContentPartFile as RequestMessageContentPartFile,
		ChatCompletionRequestMessageContentPartImage as RequestMessageContentPartImage,
		ChatCompletionRequestMessageContentPartText as RequestMessageContentPartText,
		ChatCompletionRequestSystemMessage as RequestSystemMessage,
		ChatCompletionRequestSystemMessageContent as RequestSystemMessageContent,
		ChatCompletionRequestSystemMessageContentPart as RequestSystemMessageContentPart,
		ChatCompletionRequestToolMessage as RequestToolMessage,
		ChatCompletionRequestToolMessageContent as RequestToolMessageContent,
		ChatCompletionRequestToolMessageContentPart as RequestToolMessageContentPart,
		ChatCompletionRequestUserMessage as RequestUserMessage,
		ChatCompletionRequestUserMessageContent as RequestUserMessageContent,
		ChatCompletionRequestUserMessageContentPart as RequestUserMessageContentPart,
		ChatCompletionResponseMessageAnnotation as Annotation,
		ChatCompletionStreamOptions as StreamOptions, ChatCompletionTool as FunctionTool,
		ChatCompletionToolChoiceOption as ToolChoiceOption, ChatCompletionToolChoiceOption,
		ChatCompletionTools as Tool, FileObject, FinishReason, FunctionCall, FunctionCallStream,
		FunctionName, FunctionObject, FunctionType, ImageUrl, PredictionContent,
		PromptCacheBreakpointParam, PromptCacheBreakpointParamMode, ReasoningEffort, ResponseFormat,
		ResponseFormatJsonSchema, ResponseModalities as ChatCompletionModalities, Role,
		StopConfiguration as Stop, ToolChoiceOptions, UrlCitation, WebSearchContextSize,
		WebSearchUserLocationType,
	};
	use serde::{Deserialize, Serialize};

	/// Approximate location parameters for web search.
	#[derive(Clone, Serialize, Debug, Default, Deserialize, PartialEq)]
	pub struct WebSearchLocation {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub country: Option<String>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub region: Option<String>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub city: Option<String>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub timezone: Option<String>,
	}

	#[derive(Clone, Serialize, Debug, Deserialize, PartialEq)]
	pub struct WebSearchUserLocation {
		pub r#type: WebSearchUserLocationType,
		pub approximate: WebSearchLocation,
	}

	/// Options for the web search tool.
	/// Standard OpenAI Chat fields (`search_context_size`, `user_location`) serialize on the wire;
	/// provider-specific extension fields (`max_uses`, `allowed_domains`, `blocked_domains`) are
	/// deserialized-only on the typed struct (native passthrough requests are validated separately
	/// via [`super::Request::validate_openai_web_search_options`]).
	#[derive(Clone, Serialize, Debug, Default, Deserialize, PartialEq)]
	pub struct WebSearchOptions {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub search_context_size: Option<WebSearchContextSize>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub user_location: Option<WebSearchUserLocation>,
		#[serde(default, skip_serializing)]
		pub max_uses: Option<u32>,
		#[serde(default, skip_serializing)]
		pub allowed_domains: Option<Vec<String>>,
		#[serde(default, skip_serializing)]
		pub blocked_domains: Option<Vec<String>>,
	}

	/// Leniently deserialize `annotations`, skipping unknown annotation types or malformed items
	/// so upstream additive changes never fail response or stream-chunk parsing.
	fn deserialize_annotations_lenient<'de, D>(
		deserializer: D,
	) -> Result<Option<Vec<Annotation>>, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let Some(items) = Option::<Vec<serde_json::Value>>::deserialize(deserializer)? else {
			return Ok(None);
		};
		let parsed: Vec<Annotation> = items
			.into_iter()
			.filter_map(|item| match serde_json::from_value::<Annotation>(item) {
				Ok(ann) => Some(ann),
				Err(err) => {
					tracing::debug!(error = %err, "skipping unrecognized or malformed chat annotation");
					None
				},
			})
			.collect();
		Ok((!parsed.is_empty()).then_some(parsed))
	}

	#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
	pub struct MessageToolCall {
		pub id: String,
		pub function: FunctionCall,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub extra_content: Option<ExtraContent>,
	}

	#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
	pub struct ExtraContent {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub google: Option<GoogleExtraContent>,
	}

	#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
	pub struct GoogleExtraContent {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub thought_signature: Option<String>,
	}

	impl MessageToolCall {
		pub fn thought_signature(&self) -> Option<&str> {
			self
				.extra_content
				.as_ref()?
				.google
				.as_ref()?
				.thought_signature
				.as_deref()
		}

		pub fn set_thought_signature(&mut self, signature: String) {
			self.extra_content = Some(ExtraContent {
				google: Some(GoogleExtraContent {
					thought_signature: Some(signature),
				}),
			});
		}
	}

	/// A tool call delta of a streamed response. Gemini's OpenAI-compatible endpoint sends the
	/// thought signature in `extra_content` on the call's first delta.
	#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
	pub struct ChatCompletionMessageToolCallChunk {
		pub index: u32,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub id: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub r#type: Option<FunctionType>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub function: Option<FunctionCallStream>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub extra_content: Option<ExtraContent>,
	}

	impl ChatCompletionMessageToolCallChunk {
		pub fn thought_signature(&self) -> Option<&str> {
			self
				.extra_content
				.as_ref()?
				.google
				.as_ref()?
				.thought_signature
				.as_deref()
		}
	}

	#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
	#[serde(tag = "type", rename_all = "snake_case")]
	pub enum MessageToolCalls {
		Function(MessageToolCall),
		Custom(ChatCompletionMessageCustomToolCall),
	}

	/// Agentgateway fork of async-openai's `ChatCompletionRequestMessage`.
	///
	/// Identical wire format (`#[serde(tag = "role")]`, lowercase), but the `Assistant` variant
	/// uses our own [`RequestAssistantMessage`] so an inbound assistant turn can carry
	/// `reasoning_content` / `reasoning_signature`. async-openai's type has no field for those, so
	/// the alternative was reading them out of the loose request's untyped `rest` map and
	/// re-aligning by position — this keeps them on the message instead.
	#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
	#[serde(tag = "role", rename_all = "lowercase")]
	pub enum RequestMessage {
		Developer(RequestDeveloperMessage),
		System(RequestSystemMessage),
		User(RequestUserMessage),
		Assistant(RequestAssistantMessage),
		Tool(RequestToolMessage),
		Function(RequestFunctionMessage),
	}

	/// Agentgateway fork of async-openai's `ChatCompletionRequestAssistantMessage`, extended with
	/// the reasoning fields needed to replay a thinking block back to the model (see
	/// [`RequestMessage`]). The leading fields mirror the upstream layout one-to-one.
	#[allow(deprecated)]
	#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
	pub struct RequestAssistantMessage {
		#[serde(skip_serializing_if = "Option::is_none")]
		pub content: Option<RequestAssistantMessageContent>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub refusal: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub name: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub audio: Option<RequestAssistantMessageAudio>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub tool_calls: Option<Vec<MessageToolCalls>>,
		/// Deprecated upstream and replaced by `tool_calls`; kept for wire-format parity.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub function_call: Option<FunctionCall>,
		/// Agentgateway: reasoning text emitted on a prior turn, replayed back to the provider.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_content: Option<String>,
		/// Agentgateway: the Bedrock/Anthropic cryptographic attestation for `reasoning_content`.
		/// Required for the provider to accept a replayed thinking block.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_signature: Option<String>,
	}

	/// Represents a chat completion response returned by model, based on the provided input.
	#[derive(Debug, Deserialize, Clone, Serialize)]
	pub struct Response {
		/// A unique identifier for the chat completion.
		pub id: String,
		/// A list of chat completion choices. Can be more than one if `n` is greater than 1.
		pub choices: Vec<ChatChoice>,
		/// The Unix timestamp (in seconds) of when the chat completion was created.
		#[serde(default)]
		pub created: u32,
		/// The model used for the chat completion.
		#[serde(default)]
		pub model: String,
		/// The service tier used for processing the request. This field is only included if the `service_tier` parameter is specified in the request.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub service_tier: Option<String>,
		/// This fingerprint represents the backend configuration that the model runs with.
		///
		/// Can be used in conjunction with the `seed` request parameter to understand when backend changes have been made that might impact determinism.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub system_fingerprint: Option<String>,

		/// The object type, which is always `chat.completion`.
		#[serde(default, skip_serializing_if = "String::is_empty")]
		pub object: String,
		pub usage: Option<Usage>,
	}

	impl Response {
		pub fn finish_reasons(&self) -> Option<Vec<Strng>> {
			crate::types::finish_reasons(self.choices.iter().map(|c| {
				c.finish_reason
					.as_ref()
					.and_then(crate::types::serialize_str)
			}))
		}
	}

	#[derive(Default, Debug, Deserialize, Clone, Serialize)]
	pub struct UsageCompletionDetails {
		pub reasoning_tokens: Option<u64>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub audio_tokens: Option<u64>,
		#[serde(flatten, default)]
		pub rest: serde_json::Value,
	}

	#[derive(Default, Debug, Deserialize, Clone, Serialize)]
	pub struct UsagePromptDetails {
		pub cached_tokens: Option<u64>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub audio_tokens: Option<u64>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_write_tokens: Option<u64>,
		#[serde(flatten, default)]
		pub rest: serde_json::Value,
	}

	impl UsagePromptDetails {
		/// Omit the details only when neither cache count was reported.
		pub fn from_cache_tokens(
			cached_tokens: Option<u64>,
			cache_write_tokens: Option<u64>,
		) -> Option<Self> {
			match (cached_tokens, cache_write_tokens) {
				(None, None) => None,
				(cached_tokens, cache_write_tokens) => Some(Self {
					cached_tokens,
					cache_write_tokens,
					..Default::default()
				}),
			}
		}
	}

	// Forked typed from OpenAI to include custom cache token details other providers use.
	#[derive(Default, Debug, Deserialize, Clone, Serialize)]
	pub struct Usage {
		/// Number of tokens in the prompt.
		#[serde(default)]
		pub prompt_tokens: u32,
		/// Number of tokens in the generated completion.
		#[serde(default)]
		pub completion_tokens: u32,
		/// Total number of tokens used in the request (prompt + completion).
		#[serde(default)]
		pub total_tokens: u32,
		/// Breakdown of tokens used in a completion.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub completion_tokens_details: Option<UsageCompletionDetails>,
		/// Breakdown of tokens used in the prompt.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub prompt_tokens_details: Option<UsagePromptDetails>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_read_input_tokens: Option<u64>,
		/// Tokens written to cache (costs)
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_creation_input_tokens: Option<u64>,
	}

	impl Usage {
		/// Output tokens, including reasoning. Gemini's OpenAI-compatible endpoint leaves reasoning
		/// out of `completion_tokens` but counts it in `total_tokens`.
		pub fn output_tokens(&self) -> u32 {
			self
				.completion_tokens
				.max(self.total_tokens.saturating_sub(self.prompt_tokens))
		}
	}

	#[derive(Debug, Deserialize, Clone, Serialize)]
	/// Represents a streamed chunk of a chat completion response returned by model, based on the provided input.
	pub struct StreamResponse {
		/// A unique identifier for the chat completion. Each chunk has the same ID.
		pub id: String,
		/// A list of chat completion choices. Can contain more than one elements if `n` is greater than 1. Can also be empty for the last chunk if you set `stream_options: {"include_usage": true}`.
		pub choices: Vec<ChatChoiceStream>,

		/// The Unix timestamp (in seconds) of when the chat completion was created. Each chunk has the same timestamp.
		#[serde(default)]
		pub created: u32,
		/// The model to generate the completion.
		#[serde(default)]
		pub model: String,
		/// The service tier used for processing the request. This field is only included if the `service_tier` parameter is specified in the request.
		pub service_tier: Option<String>,
		/// This fingerprint represents the backend configuration that the model runs with.
		/// Can be used in conjunction with the `seed` request parameter to understand when backend changes have been made that might impact determinism.
		pub system_fingerprint: Option<String>,
		/// The object type, which is always `chat.completion.chunk`.
		#[serde(default)]
		pub object: String,

		/// An optional field that will only be present when you set `stream_options: {"include_usage": true}` in your request.
		/// When present, it contains a null value except for the last chunk which contains the token usage statistics for the entire request.
		pub usage: Option<Usage>,
	}

	#[derive(Default, Debug, Deserialize, Serialize, Clone, PartialEq)]
	pub struct ChatChoiceStream {
		/// The index of the choice in the list of choices.
		#[serde(default)]
		pub index: u32,
		/// The delta for this chunk. Providers are inconsistent about the final chunk: some send an
		/// empty object alongside `finish_reason`, others omit the field entirely, so treat a missing
		/// delta as an empty one rather than failing the whole chunk.
		#[serde(default)]
		pub delta: StreamResponseDelta,
		/// The reason the model stopped generating tokens. This will be
		/// `stop` if the model hit a natural stop point or a provided
		/// stop sequence,
		///
		/// `length` if the maximum number of tokens specified in the
		/// request was reached,
		/// `content_filter` if content was omitted due to a flag from our
		/// content filters,
		/// `tool_calls` if the model called a tool, or `function_call`
		/// (deprecated) if the model called a function.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub finish_reason: Option<FinishReason>,
		/// Log probability information for the choice.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub logprobs: Option<ChatChoiceLogprobs>,
		/// Fields outside the standard schema (engine extensions such as vLLM's `stop_reason` or SGLang's `matched_stop`),
		/// preserved so conversions can read them.
		#[serde(flatten, default)]
		pub rest: serde_json::Value,
	}

	impl ChatChoiceStream {
		pub fn with_delta(delta: StreamResponseDelta) -> Self {
			Self {
				delta,
				..Default::default()
			}
		}

		pub fn with_finish_reason(finish_reason: FinishReason) -> Self {
			Self {
				finish_reason: Some(finish_reason),
				..Default::default()
			}
		}
	}

	/// A chat completion delta generated by streamed model responses.
	#[derive(Default, Debug, Deserialize, Serialize, Clone, PartialEq)]
	pub struct StreamResponseDelta {
		/// The contents of the chunk message.
		#[serde(default, deserialize_with = "super::deserialize_content_text")]
		pub content: Option<String>,
		/// Deprecated and replaced by `tool_calls`. The name and arguments of a function that should be called, as generated by the model.
		#[deprecated]
		#[serde(skip_serializing_if = "Option::is_none")]
		pub function_call: Option<FunctionCallStream>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub tool_calls: Option<Vec<ChatCompletionMessageToolCallChunk>>,
		/// The role of the author of this message.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub role: Option<Role>,
		/// The refusal message generated by the model.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub refusal: Option<String>,

		/// Annotations for the streamed delta, such as URL citations from web search.
		#[serde(
			default,
			deserialize_with = "deserialize_annotations_lenient",
			skip_serializing_if = "Option::is_none"
		)]
		pub annotations: Option<Vec<Annotation>>,

		/// Agentgateway: added reasoning_content
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_content: Option<String>,

		/// Agentgateway: added reasoning_signature — the Bedrock/Anthropic cryptographic attestation
		/// that must accompany a thinking block when it is fed back in a subsequent request.
		/// Forwarded as-is from the upstream SignatureDelta event.
		///
		/// Note: this named field lives on the *response* delta only. The inbound *request* path
		/// uses the untyped `types::completions::RequestMessage` whose `rest: serde_json::Value`
		/// flatten map continues to hold `reasoning_signature` — so `extract_reasoning_replays` in
		/// `bedrock.rs` still finds the signature on the request side regardless of this field.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_signature: Option<String>,

		/// Agentgateway: add opaque passthrough for fields like reasoning, etc that we do not support
		#[serde(flatten)]
		pub extra: Option<serde_json::Value>,
	}

	#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
	pub struct ChatChoice {
		/// Fields outside the standard schema (engine extensions such as vLLM's `stop_reason` or SGLang's `matched_stop`),
		/// preserved so conversions can read them.
		#[serde(flatten, default)]
		pub rest: serde_json::Value,
		/// The index of the choice in the list of choices.
		#[serde(default)]
		pub index: u32,
		pub message: ResponseMessage,
		/// The reason the model stopped generating tokens. This will be `stop` if the model hit a natural stop point or a provided stop sequence,
		/// `length` if the maximum number of tokens specified in the request was reached,
		/// `content_filter` if content was omitted due to a flag from our content filters,
		/// `tool_calls` if the model called a tool, or `function_call` (deprecated) if the model called a function.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub finish_reason: Option<FinishReason>,
		/// Log probability information for the choice.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub logprobs: Option<ChatChoiceLogprobs>,
	}

	/// A chat completion message generated by the model.
	#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
	pub struct ResponseMessage {
		/// The contents of the message.
		#[serde(
			default,
			deserialize_with = "super::deserialize_content_text",
			skip_serializing_if = "Option::is_none"
		)]
		pub content: Option<String>,
		/// The refusal message generated by the model.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub refusal: Option<String>,
		/// The tool calls generated by the model, such as function calls.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub tool_calls: Option<Vec<MessageToolCalls>>,

		/// Annotations for the message, when applicable, as when using the web search tool.
		#[serde(
			default,
			deserialize_with = "deserialize_annotations_lenient",
			skip_serializing_if = "Option::is_none"
		)]
		pub annotations: Option<Vec<Annotation>>,

		/// The role of the author of this message.
		pub role: Role,

		/// Deprecated and replaced by `tool_calls`.
		/// The name and arguments of a function that should be called, as generated by the model.
		#[serde(skip_serializing_if = "Option::is_none")]
		#[deprecated]
		pub function_call: Option<FunctionCall>,

		/// If the audio output modality is requested, this object contains data about the audio response from the model. [Learn more](https://platform.openai.com/docs/guides/audio).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub audio: Option<ChatCompletionResponseMessageAudio>,

		/// Agentgateway: add reasoning, which is non-standard.
		///
		/// There is no consistent standard for OpenAI compatible endpoints in how to express 'reasoning'
		/// Deepseek: reasoning_content (https://api-docs.deepseek.com/guides/reasoning_model)
		/// z.ai: reasoning_content (https://docs.z.ai/api-reference/llm/chat-completion#response-message-reasoning-content
		/// OpenRouter: `reasoning` and `reasoning_details` (https://openrouter.ai/docs/use-cases/reasoning-tokens#reasoning_details-array-structure)
		/// LiteLLM: `reasoning_content` and `thinking_blocks` (https://docs.litellm.ai/docs/reasoning_content)
		///
		/// Since 3/4 of these use `reasoning_content`, it seems like a reasonable default.
		/// vLLM also uses `reasoning`; `reasoning()` reads either.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_content: Option<String>,

		/// Agentgateway: reasoning_signature — the Bedrock/Anthropic cryptographic attestation that
		/// must accompany a thinking block when replayed in a subsequent turn. Extracted from the
		/// Anthropic SignatureDelta event and forwarded verbatim so downstream consumers can preserve
		/// thinking blocks across conversation turns.
		///
		/// Note: this named field lives on the *response* message only. The inbound *request* path
		/// uses the untyped `types::completions::RequestMessage` whose `rest: serde_json::Value`
		/// flatten map continues to hold `reasoning_signature` — so `extract_reasoning_replays` in
		/// `bedrock.rs` still finds the signature on the request side regardless of this field.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_signature: Option<String>,

		/// Agentgateway: add opaque passthrough for fields like reasoning, etc that we do not support
		#[serde(flatten)]
		pub extra: Option<serde_json::Value>,
	}

	#[derive(Clone, Debug, Serialize, Deserialize, Default)]
	pub struct Request {
		/// A list of messages comprising the conversation so far. Depending on the [model](https://platform.openai.com/docs/models) you use, different message types (modalities) are supported, like [text](https://platform.openai.com/docs/guides/text-generation), [images](https://platform.openai.com/docs/guides/vision), and [audio](https://platform.openai.com/docs/guides/audio).
		pub messages: Vec<RequestMessage>, // min: 1

		/// ID of the model to use.
		/// See the [model endpoint compatibility](https://platform.openai.com/docs/models#model-endpoint-compatibility) table for details on which models work with the Chat API.
		/// Agentgateway: translated this to Option<> since the users can override the model.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub model: Option<String>,

		/// Configuration for running moderation on the request input and generated output.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub moderation: Option<serde_json::Value>,

		/// Whether or not to store the output of this chat completion request
		///
		/// for use in our [model distillation](https://platform.openai.com/docs/guides/distillation) or [evals](https://platform.openai.com/docs/guides/evals) products.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub store: Option<bool>, // nullable: true, default: false

		/// **o1 models only**
		///
		/// Constrains effort on reasoning for
		/// [reasoning models](https://platform.openai.com/docs/guides/reasoning).
		///
		/// Currently supported values are `low`, `medium`, and `high`. Reducing
		///
		/// reasoning effort can result in faster responses and fewer tokens
		/// used on reasoning in a response.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub reasoning_effort: Option<ReasoningEffort>,

		///  Developer-defined tags and values used for filtering completions in the [dashboard](https://platform.openai.com/chat-completions).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub metadata: Option<serde_json::Value>, // nullable: true

		/// Number between -2.0 and 2.0. Positive values penalize new tokens based on their existing frequency in the text so far, decreasing the model's likelihood to repeat the same line verbatim.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub frequency_penalty: Option<f32>, // min: -2.0, max: 2.0, default: 0

		/// Modify the likelihood of specified tokens appearing in the completion.
		///
		/// Accepts a json object that maps tokens (specified by their token ID in the tokenizer) to an associated bias value from -100 to 100.
		/// Mathematically, the bias is added to the logits generated by the model prior to sampling.
		/// The exact effect will vary per model, but values between -1 and 1 should decrease or increase likelihood of selection;
		/// values like -100 or 100 should result in a ban or exclusive selection of the relevant token.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub logit_bias: Option<HashMap<String, serde_json::Value>>, // default: null

		/// Whether to return log probabilities of the output tokens or not. If true, returns the log probabilities of each output token returned in the `content` of `message`.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub logprobs: Option<bool>,

		/// An integer between 0 and 20 specifying the number of most likely tokens to return at each token position, each with an associated log probability. `logprobs` must be set to `true` if this parameter is used.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub top_logprobs: Option<u8>,

		/// The maximum number of [tokens](https://platform.openai.com/tokenizer) that can be generated in the chat completion.
		///
		/// This value can be used to control [costs](https://openai.com/api/pricing/) for text generated via API.
		/// This value is now deprecated in favor of `max_completion_tokens`, and is
		/// not compatible with [o1 series models](https://platform.openai.com/docs/guides/reasoning).
		#[deprecated]
		#[serde(skip_serializing_if = "Option::is_none")]
		pub max_tokens: Option<u32>,

		/// An upper bound for the number of tokens that can be generated for a completion, including visible output tokens and [reasoning tokens](https://platform.openai.com/docs/guides/reasoning).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub max_completion_tokens: Option<u32>,

		/// How many chat completion choices to generate for each input message. Note that you will be charged based on the number of generated tokens across all of the choices. Keep `n` as `1` to minimize costs.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub n: Option<u8>, // min:1, max: 128, default: 1

		#[serde(skip_serializing_if = "Option::is_none")]
		pub modalities: Option<Vec<ChatCompletionModalities>>,

		/// Configuration for a [Predicted Output](https://platform.openai.com/docs/guides/predicted-outputs),which can greatly improve response times when large parts of the model response are known ahead of time. This is most common when you are regenerating a file with only minor changes to most of the content.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub prediction: Option<PredictionContent>,

		/// Parameters for audio output. Required when audio output is requested with `modalities: ["audio"]`. [Learn more](https://platform.openai.com/docs/guides/audio).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub audio: Option<ChatCompletionAudio>,

		/// Number between -2.0 and 2.0. Positive values penalize new tokens based on whether they appear in the text so far, increasing the model's likelihood to talk about new topics.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub presence_penalty: Option<f32>, // min: -2.0, max: 2.0, default 0

		/// An object specifying the format that the model must output. Compatible with [GPT-4o](https://platform.openai.com/docs/models/gpt-4o), [GPT-4o mini](https://platform.openai.com/docs/models/gpt-4o-mini), [GPT-4 Turbo](https://platform.openai.com/docs/models/gpt-4-and-gpt-4-turbo) and all GPT-3.5 Turbo models newer than `gpt-3.5-turbo-1106`.
		///
		/// Setting to `{ "type": "json_schema", "json_schema": {...} }` enables Structured Outputs which guarantees the model will match your supplied JSON schema. Learn more in the [Structured Outputs guide](https://platform.openai.com/docs/guides/structured-outputs).
		///
		/// Setting to `{ "type": "json_object" }` enables JSON mode, which guarantees the message the model generates is valid JSON.
		///
		/// **Important:** when using JSON mode, you **must** also instruct the model to produce JSON yourself via a system or user message. Without this, the model may generate an unending stream of whitespace until the generation reaches the token limit, resulting in a long-running and seemingly "stuck" request. Also note that the message content may be partially cut off if `finish_reason="length"`, which indicates the generation exceeded `max_tokens` or the conversation exceeded the max context length.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub response_format: Option<ResponseFormat>,

		///  This feature is in Beta.
		/// If specified, our system will make a best effort to sample deterministically, such that repeated requests
		/// with the same `seed` and parameters should return the same result.
		/// Determinism is not guaranteed, and you should refer to the `system_fingerprint` response parameter to monitor changes in the backend.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub seed: Option<i64>,

		/// Specifies the latency tier to use for processing the request. This parameter is relevant for customers subscribed to the scale tier service:
		/// - If set to 'auto', the system will utilize scale tier credits until they are exhausted.
		/// - If set to 'default', the request will be processed using the default service tier with a lower uptime SLA and no latency guarentee.
		/// - When not set, the default behavior is 'auto'.
		///
		/// When this parameter is set, the response body will include the `service_tier` utilized.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub service_tier: Option<String>,

		/// Up to 4 sequences where the API will stop generating further tokens.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub stop: Option<Stop>,

		/// If set, partial message deltas will be sent, like in ChatGPT.
		/// Tokens will be sent as data-only [server-sent events](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events/Using_server-sent_events#Event_stream_format)
		/// as they become available, with the stream terminated by a `data: [DONE]` message. [Example Python code](https://cookbook.openai.com/examples/how_to_stream_completions).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub stream: Option<bool>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub stream_options: Option<StreamOptions>,

		/// What sampling temperature to use, between 0 and 2. Higher values like 0.8 will make the output more random,
		/// while lower values like 0.2 will make it more focused and deterministic.
		///
		/// We generally recommend altering this or `top_p` but not both.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub temperature: Option<f32>, // min: 0, max: 2, default: 1,

		/// An alternative to sampling with temperature, called nucleus sampling,
		/// where the model considers the results of the tokens with top_p probability mass.
		/// So 0.1 means only the tokens comprising the top 10% probability mass are considered.
		///
		///  We generally recommend altering this or `temperature` but not both.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub top_p: Option<f32>, // min: 0, max: 1, default: 1

		/// A list of tools the model may call. Currently, only functions are supported as a tool.
		/// Use this to provide a list of functions the model may generate JSON inputs for. A max of 128 functions are supported.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub tools: Option<Vec<Tool>>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub tool_choice: Option<ChatCompletionToolChoiceOption>,

		/// Whether to enable [parallel function calling](https://platform.openai.com/docs/guides/function-calling/parallel-function-calling) during tool use.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub parallel_tool_calls: Option<bool>,

		/// A unique identifier representing your end-user, which can help OpenAI to monitor and detect abuse. [Learn more](https://platform.openai.com/docs/guides/safety-best-practices#end-user-ids).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub user: Option<String>,

		/// This tool searches the web for relevant results to use in a response.
		/// Learn more about the [web search tool](https://platform.openai.com/docs/guides/tools-web-search?api-mode=chat).
		#[serde(skip_serializing_if = "Option::is_none")]
		pub web_search_options: Option<WebSearchOptions>,

		/// Deprecated in favor of `tool_choice`.
		///
		/// Controls which (if any) function is called by the model.
		/// `none` means the model will not call a function and instead generates a message.
		/// `auto` means the model can pick between generating a message or calling a function.
		/// Specifying a particular function via `{"name": "my_function"}` forces the model to call that function.
		///
		/// `none` is the default when no functions are present. `auto` is the default if functions are present.
		#[deprecated]
		#[serde(skip_serializing_if = "Option::is_none")]
		pub function_call: Option<ChatCompletionFunctionCall>,

		/// Deprecated in favor of `tools`.
		///
		/// A list of functions the model may generate JSON inputs for.
		#[deprecated]
		#[allow(deprecated)]
		#[allow(deprecated_in_future)]
		#[serde(skip_serializing_if = "Option::is_none")]
		pub functions: Option<Vec<ChatCompletionFunctions>>,

		/// Agentgateway: vendor specific fields we allow only for internal creation
		#[serde(flatten, skip_serializing, skip_deserializing)]
		pub vendor_extensions: RequestVendorExtensions,
	}

	#[derive(Clone, Debug, Serialize, Default)]
	pub struct RequestVendorExtensions {
		/// Anthropic
		#[serde(skip_serializing_if = "Option::is_none")]
		pub top_k: Option<usize>,
		/// Anthropic
		#[serde(skip_serializing_if = "Option::is_none")]
		pub thinking_budget_tokens: Option<u64>,
	}

	/// A Chat Completions stream event: a chunk, or OpenAI's mid-stream error.
	#[derive(Serialize)]
	#[serde(untagged)]
	#[allow(clippy::large_enum_variant)]
	pub enum ChatStreamEvent {
		Chunk(StreamResponse),
		Error(async_openai::error::WrappedError),
	}

	#[derive(Debug, Deserialize, Serialize)]
	pub struct ChatCompletionErrorResponse {
		pub event_id: Option<String>,
		pub error: ChatCompletionError,
	}

	#[derive(Debug, Deserialize, Serialize)]
	pub struct ChatCompletionError {
		#[serde(skip_serializing_if = "Option::is_none")]
		pub r#type: Option<String>,
		pub message: String,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub param: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub code: Option<serde_json::Value>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub event_id: Option<String>,
	}

	#[allow(dead_code)]
	pub fn message_text(msg: &RequestMessage) -> Option<&str> {
		// All of these types support Vec<Text>... show we support those?
		// Right now, we don't support
		match msg {
			RequestMessage::Developer(RequestDeveloperMessage {
				content: RequestDeveloperMessageContent::Text(t),
				..
			}) => Some(t.as_str()),
			RequestMessage::System(RequestSystemMessage {
				content: RequestSystemMessageContent::Text(t),
				..
			}) => Some(t.as_str()),
			RequestMessage::Assistant(RequestAssistantMessage {
				content: Some(RequestAssistantMessageContent::Text(t)),
				..
			}) => Some(t.as_str()),
			RequestMessage::Tool(RequestToolMessage {
				content: RequestToolMessageContent::Text(t),
				..
			}) => Some(t.as_str()),
			RequestMessage::User(RequestUserMessage {
				content: RequestUserMessageContent::Text(t),
				..
			}) => Some(t.as_str()),
			_ => None,
		}
	}

	impl Request {
		pub fn max_tokens(&self) -> usize {
			self
				.max_completion_tokens
				.or(self.max_tokens)
				.unwrap_or(4096) as usize
		}

		pub fn stop_sequence(&self) -> Vec<String> {
			match &self.stop {
				Some(Stop::String(s)) => vec![s.clone()],
				Some(Stop::StringArray(s)) => s.clone(),
				_ => vec![],
			}
		}

		pub fn replace_original_image_detail_with_high(&mut self) {
			use async_openai::types::chat::ImageDetail;

			for message in &mut self.messages {
				let RequestMessage::User(RequestUserMessage {
					content: RequestUserMessageContent::Array(parts),
					..
				}) = message
				else {
					continue;
				};
				for part in parts {
					if let RequestUserMessageContentPart::ImageUrl(image) = part
						&& image.image_url.detail == Some(ImageDetail::Original)
					{
						image.image_url.detail = Some(ImageDetail::High);
					}
				}
			}
		}

		pub fn send_files_as_image_urls(&mut self) -> Result<(), crate::AIError> {
			for message in &mut self.messages {
				let RequestMessage::User(RequestUserMessage {
					content: RequestUserMessageContent::Array(parts),
					..
				}) = message
				else {
					continue;
				};
				for part in parts {
					let RequestUserMessageContentPart::File(file) = part else {
						continue;
					};
					let url = file
						.file
						.file_data
						.take()
						.filter(|data| data.starts_with("data:"))
						.ok_or_else(|| {
							crate::AIError::UnsupportedConversion(agent_core::strng::literal!(
								"this provider reads files only from a data URL in file_data"
							))
						})?;
					*part = RequestUserMessageContentPart::ImageUrl(RequestMessageContentPartImage {
						image_url: ImageUrl { url, detail: None },
						prompt_cache_breakpoint: file.prompt_cache_breakpoint.take(),
					});
				}
			}
			Ok(())
		}

		/// Remove `extra_content` (Gemini thought signatures) from replayed tool calls,
		/// for providers that would reject or mishandle the unknown field.
		pub fn strip_tool_call_extra_content(&mut self) {
			for message in &mut self.messages {
				if let RequestMessage::Assistant(assistant) = message {
					for call in assistant.tool_calls.iter_mut().flatten() {
						if let MessageToolCalls::Function(call) = call {
							call.extra_content = None;
						}
					}
				}
			}
		}
	}

	/// Reasoning text from `reasoning_content`, or `reasoning` (vLLM, OpenRouter).
	fn reasoning_text<'a>(
		reasoning_content: &'a Option<String>,
		extra: &'a Option<serde_json::Value>,
	) -> Option<&'a str> {
		reasoning_content
			.as_deref()
			.filter(|s| !s.is_empty())
			.or_else(|| extra.as_ref()?.get("reasoning")?.as_str())
			.filter(|s| !s.is_empty())
	}

	impl ResponseMessage {
		/// An empty assistant message.
		#[allow(deprecated)]
		pub fn assistant() -> Self {
			Self {
				content: None,
				refusal: None,
				tool_calls: None,
				annotations: None,
				role: Role::Assistant,
				function_call: None,
				audio: None,
				reasoning_content: None,
				reasoning_signature: None,
				extra: None,
			}
		}

		pub fn reasoning(&self) -> Option<&str> {
			reasoning_text(&self.reasoning_content, &self.extra)
		}
	}

	impl StreamResponseDelta {
		pub fn with_tool_calls(tool_calls: Vec<ChatCompletionMessageToolCallChunk>) -> Self {
			Self {
				tool_calls: Some(tool_calls),
				..Default::default()
			}
		}

		pub fn reasoning(&self) -> Option<&str> {
			reasoning_text(&self.reasoning_content, &self.extra)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_extract_tool_calls_from_response() {
		// Covers both single-call extraction and that multiple calls keep their order.
		let json_str = r#"{
			"id": "chatcmpl-test",
			"object": "chat.completion",
			"created": 1000000000,
			"model": "gpt-4",
			"choices": [
				{
					"index": 0,
					"message": {
						"role": "assistant",
						"content": null,
						"tool_calls": [
							{
								"id": "call_1",
								"type": "function",
								"function": {
									"name": "get_weather",
									"arguments": "{\"location\": \"San Francisco\"}"
								}
							},
							{
								"id": "call_2",
								"type": "function",
								"function": {
									"name": "func_b",
									"arguments": "{\"y\": 2}"
								}
							}
						]
					},
					"finish_reason": "tool_calls"
				}
			],
			"usage": {
				"prompt_tokens": 10,
				"completion_tokens": 20,
				"total_tokens": 30
			}
		}"#;

		let response: Response = serde_json::from_str(json_str).expect("Failed to parse JSON");
		let llm_response = response.to_llm_response(crate::LogContentFields {
			completion: true,
			tool_calls: true,
		});

		let messages = llm_response
			.output_messages
			.expect("output_messages should be present");
		assert_eq!(messages.len(), 1);
		assert_eq!(messages[0].role.as_str(), "assistant");
		assert_eq!(messages[0].finish_reason.as_deref(), Some("tool_calls"));

		let tool_calls: Vec<_> = messages[0].tool_calls();
		assert_eq!(tool_calls.len(), 2);

		assert_eq!(tool_calls[0].id.as_str(), "call_1");
		assert_eq!(tool_calls[0].name.as_str(), "get_weather");
		assert_eq!(
			tool_calls[0].arguments,
			serde_json::json!({"location": "San Francisco"})
		);
		assert_eq!(tool_calls[1].id.as_str(), "call_2");
		assert_eq!(tool_calls[1].name.as_str(), "func_b");
	}

	#[test]
	fn test_no_tool_calls_when_flag_false() {
		let json_str = r#"{
			"id": "chatcmpl-test",
			"object": "chat.completion",
			"created": 1000000000,
			"model": "gpt-4",
			"choices": [
				{
					"index": 0,
					"message": {
						"role": "assistant",
						"content": "Hello",
						"tool_calls": [
							{
								"id": "call_123",
								"type": "function",
								"function": {
									"name": "get_weather",
									"arguments": "{\"location\": \"San Francisco\"}"
								}
							}
						]
					},
					"finish_reason": "stop"
				}
			],
			"usage": {
				"prompt_tokens": 10,
				"completion_tokens": 20,
				"total_tokens": 30
			}
		}"#;

		let response: Response = serde_json::from_str(json_str).expect("Failed to parse JSON");
		let llm_response = response.to_llm_response(crate::LogContentFields::default());

		assert!(
			llm_response.output_messages.is_none(),
			"output_messages should be None when flag is false"
		);
	}

	#[test]
	fn test_no_output_messages_in_response() {
		let json_str = r#"{
			"id": "chatcmpl-test",
			"object": "chat.completion",
			"created": 1000000000,
			"model": "gpt-4",
			"choices": [
				{
					"index": 0,
					"message": {
						"role": "assistant",
						"content": "Hello, how can I help?"
					},
					"finish_reason": "stop"
				}
			],
			"usage": {
				"prompt_tokens": 10,
				"completion_tokens": 20,
				"total_tokens": 30
			}
		}"#;

		let response: Response = serde_json::from_str(json_str).expect("Failed to parse JSON");
		let llm_response = response.to_llm_response(crate::LogContentFields {
			completion: true,
			tool_calls: true,
		});

		assert!(llm_response.output_messages.is_none());
	}

	fn mistral_parts() -> serde_json::Value {
		serde_json::json!([
			{"type": "thinking", "thinking": [{"type": "text", "text": "plan"}], "closed": true},
			{"type": "text", "text": "Hello"},
			{"type": "text", "text": " world"}
		])
	}

	#[test]
	fn response_content_parts_round_trip_unchanged() {
		for content in [serde_json::json!("hello"), mistral_parts()] {
			let body = serde_json::json!({"role": "assistant", "index": 0, "content": content});
			let msg: ResponseMessage = serde_json::from_value(body.clone()).unwrap();
			assert_eq!(serde_json::to_value(&msg).unwrap(), body);
		}
	}

	#[test]
	fn response_content_parts_text_and_masking() {
		let mut content: ResponseContent = serde_json::from_value(mistral_parts()).unwrap();
		assert_eq!(content.text(), "Hello world");

		let mut seen = Vec::new();
		content.visit_text_mut(&mut |_, t| seen.push(t.clone()));
		assert_eq!(seen, ["plan", "Hello", " world"]);

		content.set_text("MASKED");
		assert_eq!(
			serde_json::to_value(&content).unwrap(),
			serde_json::json!([
				{"type": "thinking", "thinking": [{"type": "text", "text": "plan"}], "closed": true},
				{"type": "text", "text": "MASKED"}
			])
		);
		content.set_text("");
		assert_eq!(content.text(), "");
		assert_eq!(
			serde_json::to_value(&content)
				.unwrap()
				.as_array()
				.unwrap()
				.len(),
			1
		);
	}

	#[test]
	fn typed_responses_keep_only_text_parts() {
		let cases = [
			(serde_json::json!("hello"), Some("hello")),
			(serde_json::Value::Null, None),
			(mistral_parts(), Some("Hello world")),
			(
				serde_json::json!([{"type": "thinking", "thinking": [{"type": "text", "text": "plan"}]}]),
				None,
			),
		];
		for (content, text) in cases {
			let msg: typed::ResponseMessage = serde_json::from_value(
				serde_json::json!({"role": "assistant", "content": content.clone()}),
			)
			.unwrap();
			assert_eq!(msg.content.as_deref(), text, "{content}");
			assert_eq!(msg.reasoning_content, None, "{content}");

			let delta: typed::StreamResponseDelta =
				serde_json::from_value(serde_json::json!({"content": content.clone()})).unwrap();
			assert_eq!(delta.content.as_deref(), text, "{content}");
		}
		let delta: typed::StreamResponseDelta = serde_json::from_value(serde_json::json!({})).unwrap();
		assert_eq!(delta.content, None);
	}
}
