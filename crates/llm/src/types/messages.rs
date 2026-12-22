use agent_core::prelude::Strng;
use agent_core::strng;
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::types::{
	ContentScope, NormalizedMessage, NormalizedMessagePart, OutputMessage, OutputMessagePart,
	RequestText, RequestType, ResponseType, SimpleChatCompletionMessage, visit_json_at,
};
use crate::webhook::{Message, MessagePart, ResponseChoice};
use crate::{AIError, InputFormat, LLMRequest, LLMRequestParams, LLMResponse};

#[derive(Debug, Deserialize, Clone, Serialize, Default)]
pub struct Request {
	pub messages: Vec<RequestMessage>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub system: Option<TextBlock>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub top_p: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub temperature: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub stream: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tools: Option<Vec<Tool>>,
	/// Kept as raw JSON so fields we do not model (such as scope) pass through unchanged.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_control: Option<serde_json::Value>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_config: Option<RequestOutputConfig>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct RequestOutputConfig {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub effort: Option<String>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Tool {
	#[serde(flatten)]
	pub rest: serde_json::Value,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_control: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Clone, Serialize, Default)]
pub struct RequestMessage {
	pub role: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub content: Option<ContentBlock>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
#[serde(untagged)]
pub enum ContentBlock {
	Text(String),
	Array(Vec<ContentPart>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ContentPart {
	Text {
		r#type: String,
		text: String,
		#[serde(flatten, default)]
		rest: serde_json::Value,
	},
	Unknown(serde_json::Value),
}

#[derive(Debug, Deserialize, Clone, Serialize)]
#[serde(untagged)]
pub enum TextBlock {
	Text(String),
	Array(Vec<TextPart>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TextPart {
	Text {
		r#type: String,
		text: String,
		#[serde(flatten, default)]
		rest: serde_json::Value,
	},
	Unknown(serde_json::Value),
}

/// Fields of a request block that hold nested blocks which may carry cache_control. Walking only
/// these keeps a key with the same name inside tool inputs or schemas from being treated as a mark.
pub(crate) fn cache_control_children(
	block: &serde_json::Map<String, serde_json::Value>,
) -> &'static [&'static str] {
	match block.get("type").and_then(serde_json::Value::as_str) {
		None if block.contains_key("role") => &["content"],
		Some(
			"tool_result"
			| "mcp_tool_result"
			| "search_result"
			| "web_fetch_tool_result"
			| "web_fetch_result"
			| "content",
		) => &["content"],
		Some("document") => &["source"],
		_ => &[],
	}
}

impl TextBlock {
	/// The blocks of this prompt, turning a non-empty string into a single text block.
	pub(crate) fn parts_mut(&mut self) -> Option<&mut Vec<TextPart>> {
		if let TextBlock::Text(text) = self
			&& !text.is_empty()
		{
			*self = TextBlock::Array(vec![TextPart::Text {
				r#type: "text".to_string(),
				text: std::mem::take(text),
				rest: serde_json::Value::Object(Default::default()),
			}]);
		}
		match self {
			TextBlock::Array(parts) => Some(parts),
			TextBlock::Text(_) => None,
		}
	}
}

impl ContentBlock {
	/// The blocks of this content, turning a non-empty string into a single text block.
	pub(crate) fn parts_mut(&mut self) -> Option<&mut Vec<ContentPart>> {
		if let ContentBlock::Text(text) = self
			&& !text.is_empty()
		{
			*self = ContentBlock::Array(vec![ContentPart::Text {
				r#type: "text".to_string(),
				text: std::mem::take(text),
				rest: serde_json::Value::Object(Default::default()),
			}]);
		}
		match self {
			ContentBlock::Array(parts) => Some(parts),
			ContentBlock::Text(_) => None,
		}
	}
}

impl TextPart {
	/// The JSON object holding this block's own fields, such as cache_control.
	pub(crate) fn fields(&self) -> &serde_json::Value {
		match self {
			TextPart::Text { rest, .. } => rest,
			TextPart::Unknown(block) => block,
		}
	}

	pub(crate) fn fields_mut(&mut self) -> &mut serde_json::Value {
		match self {
			TextPart::Text { rest, .. } => rest,
			TextPart::Unknown(block) => block,
		}
	}

	pub(crate) fn text(&self) -> Option<&str> {
		match self {
			TextPart::Text { text, .. } => Some(text),
			TextPart::Unknown(_) => None,
		}
	}

	fn text_mut(&mut self) -> Option<&mut String> {
		match self {
			TextPart::Text { text, rest, .. } if !crate::types::has_signature(rest) => Some(text),
			_ => None,
		}
	}

	fn rest_mut(&mut self) -> Option<&mut serde_json::Value> {
		match self {
			TextPart::Text { rest, .. } => Some(rest),
			TextPart::Unknown(_) => None,
		}
	}
}

impl ContentPart {
	/// The JSON object holding this block's own fields, such as cache_control.
	pub(crate) fn fields(&self) -> &serde_json::Value {
		match self {
			ContentPart::Text { rest, .. } => rest,
			ContentPart::Unknown(block) => block,
		}
	}

	pub(crate) fn fields_mut(&mut self) -> &mut serde_json::Value {
		match self {
			ContentPart::Text { rest, .. } => rest,
			ContentPart::Unknown(block) => block,
		}
	}

	fn text(&self) -> Option<&str> {
		match self {
			ContentPart::Text { text, .. } => Some(text),
			ContentPart::Unknown(_) => None,
		}
	}

	fn text_mut(&mut self) -> Option<&mut String> {
		match self {
			ContentPart::Text { text, rest, .. } if !crate::types::has_signature(rest) => Some(text),
			_ => None,
		}
	}

	fn rest_mut(&mut self) -> Option<&mut serde_json::Value> {
		match self {
			ContentPart::Text { rest, .. } => Some(rest),
			ContentPart::Unknown(_) => None,
		}
	}
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Response {
	pub id: String,
	pub r#type: String,
	pub role: String,
	pub model: String,
	pub stop_reason: Option<String>,
	pub stop_sequence: Option<String>,
	pub usage: Usage,
	pub content: Vec<Content>,
	#[serde(skip)]
	pub input_audio_tokens: Option<u64>,
	#[serde(skip)]
	pub output_audio_tokens: Option<u64>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize, Default)]
pub struct Content {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text: Option<String>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct Usage {
	pub input_tokens: u64,
	pub output_tokens: u64,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_read_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub service_tier: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub speed: Option<typed::Speed>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub iterations: Vec<UsageIteration>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

/// Anthropic reports fast mode in `usage.speed` rather than `service_tier`; treat it as the "fast"
/// service tier so it is priced at fast rates.
pub(crate) fn served_tier(
	service_tier: Option<&str>,
	speed: Option<&typed::Speed>,
) -> Option<Strng> {
	match speed {
		Some(typed::Speed::Fast) => Some(strng::literal!("fast")),
		_ => service_tier.map(Into::into),
	}
}

#[derive(Debug, Deserialize, Clone, Serialize, PartialEq, Eq)]
pub struct UsageIteration {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model: Option<String>,
	#[serde(default)]
	pub input_tokens: u64,
	#[serde(default)]
	pub output_tokens: u64,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_read_input_tokens: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation: Option<UsageIterationCacheCreation>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone, Serialize, PartialEq, Eq)]
pub struct UsageIterationCacheCreation {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ephemeral_1h_input_tokens: Option<u64>,
	#[serde(flatten, default)]
	pub rest: serde_json::Value,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AccountingUsage {
	pub input_tokens: u64,
	pub output_tokens: u64,
	pub cache_creation_input_tokens: Option<u64>,
	pub cache_read_input_tokens: Option<u64>,
	pub cache_creation_1h_input_tokens: Option<u64>,
}

impl AccountingUsage {
	pub(crate) fn apply(&self, response: &mut crate::LLMResponse) {
		response.input_tokens = Some(self.input_tokens);
		response.output_tokens = Some(self.output_tokens);
		response.total_tokens = Some(self.input_tokens.saturating_add(self.output_tokens));
		response.cached_input_tokens = self.cache_read_input_tokens;
		response.cache_creation_input_tokens = self.cache_creation_input_tokens;
		response.cache_creation_1h_input_tokens = self.cache_creation_1h_input_tokens;
	}

	fn with_iterations(mut self, iterations: &[UsageIteration]) -> Self {
		if iterations.is_empty() {
			return self;
		}

		self.input_tokens = iterations
			.iter()
			.map(|usage| usage.input_tokens)
			.fold(0, u64::saturating_add);
		self.output_tokens = iterations
			.iter()
			.map(|usage| usage.output_tokens)
			.fold(0, u64::saturating_add);
		self.cache_creation_input_tokens = sum_optional(
			iterations
				.iter()
				.map(|usage| usage.cache_creation_input_tokens),
		)
		.or(self.cache_creation_input_tokens);
		self.cache_read_input_tokens =
			sum_optional(iterations.iter().map(|usage| usage.cache_read_input_tokens))
				.or(self.cache_read_input_tokens);
		self.cache_creation_1h_input_tokens = sum_optional(iterations.iter().map(|usage| {
			usage
				.cache_creation
				.as_ref()
				.and_then(|cache| cache.ephemeral_1h_input_tokens)
		}))
		.or(self.cache_creation_1h_input_tokens);
		self
	}
}

pub(crate) fn usage_lines(iterations: &[UsageIteration]) -> Vec<crate::UsageLine> {
	iterations
		.iter()
		.map(|i| crate::UsageLine {
			model: i.model.as_deref().map(strng::new),
			input_tokens: i.input_tokens,
			output_tokens: i.output_tokens,
			cache_creation_input_tokens: i.cache_creation_input_tokens,
			cache_creation_1h_input_tokens: i
				.cache_creation
				.as_ref()
				.and_then(|c| c.ephemeral_1h_input_tokens),
			cached_input_tokens: i.cache_read_input_tokens,
		})
		.collect()
}

fn sum_optional(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
	values.flatten().reduce(u64::saturating_add)
}

impl Usage {
	pub fn cache_creation_1h_input_tokens(&self) -> Option<u64> {
		self
			.rest
			.get("cache_creation")?
			.get("ephemeral_1h_input_tokens")?
			.as_u64()
	}

	pub(crate) fn accounting(&self) -> AccountingUsage {
		AccountingUsage {
			input_tokens: self.input_tokens,
			output_tokens: self.output_tokens,
			cache_creation_input_tokens: self.cache_creation_input_tokens,
			cache_read_input_tokens: self.cache_read_input_tokens,
			cache_creation_1h_input_tokens: self.cache_creation_1h_input_tokens(),
		}
		.with_iterations(&self.iterations)
	}
}

pub fn get_messages_helper(
	messages: &[RequestMessage],
	system: &Option<TextBlock>,
) -> Vec<SimpleChatCompletionMessage> {
	let mut out = Vec::new();
	if let Some(system) = system {
		let content = match system {
			TextBlock::Text(t) => strng::new(t),
			TextBlock::Array(parts) => {
				crate::types::join_text(parts.iter().filter_map(TextPart::text), '\n')
			},
		};
		if !content.is_empty() {
			out.push(SimpleChatCompletionMessage {
				role: strng::literal!("system"),
				content,
			});
		}
	}

	out.extend(messages.iter().map(|m| {
		let content = m
			.content
			.as_ref()
			.map(|c| match c {
				ContentBlock::Text(t) => strng::new(t),
				ContentBlock::Array(parts) => {
					crate::types::join_text(parts.iter().filter_map(ContentPart::text), ' ')
				},
			})
			.unwrap_or_default();
		SimpleChatCompletionMessage {
			role: strng::new(&m.role),
			content,
		}
	}));
	out
}

pub fn get_messages_v2_helper(
	messages: &[RequestMessage],
	system: &Option<TextBlock>,
) -> Vec<NormalizedMessage> {
	let mut out = system
		.as_ref()
		.map(|system| NormalizedMessage {
			role: strng::literal!("system"),
			parts: match system {
				TextBlock::Text(text) => {
					vec![NormalizedMessagePart::text(strng::new(text))]
				},
				TextBlock::Array(parts) => parts
					.iter()
					.filter_map(TextPart::text)
					.map(|text| NormalizedMessagePart::text(strng::new(text)))
					.collect(),
			},
		})
		.into_iter()
		.collect::<Vec<_>>();
	out.extend(messages.iter().map(|message| NormalizedMessage {
		role: strng::new(&message.role),
		parts: match &message.content {
			Some(ContentBlock::Text(text)) => {
				vec![NormalizedMessagePart::text(strng::new(text))]
			},
			Some(ContentBlock::Array(parts)) => {
				parts.iter().filter_map(normalized_anthropic_part).collect()
			},
			None => Vec::new(),
		},
	}));
	crate::types::attach_tool_result_names(&mut out);
	out
}

/// `rest` keys preserved when a masked text run collapses; see `scan_text_runs`.
const PRESERVED_REST_KEYS: &[&str] = &[
	// Anthropic prompt-cache breakpoint
	"cache_control",
];

impl RequestType for Request {
	fn input_format() -> crate::InputFormat {
		crate::InputFormat::Messages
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

	fn prepend_prompts(&mut self, prompts: Vec<SimpleChatCompletionMessage>) {
		prepend_prompts_helper(&mut self.messages, &mut self.system, prompts);
	}

	fn append_prompts(&mut self, prompts: Vec<SimpleChatCompletionMessage>) {
		append_prompts_helper(&mut self.messages, &mut self.system, prompts);
	}

	fn to_llm_request(&self, provider: Strng, tokenize: bool) -> Result<LLMRequest, AIError> {
		let model = strng::new(self.model.as_deref().unwrap_or_default());
		let input_tokens = if tokenize {
			Some(crate::tokenizer::num_tokens(
				&model,
				&self.get_messages_v2(),
				self
					.rest
					.get("tools")
					.and_then(serde_json::Value::as_array)
					.into_iter()
					.flatten(),
			))
		} else {
			None
		};
		// Pass the original body through
		let llm = LLMRequest {
			input_tokens,
			input_format: InputFormat::Messages,
			cache_convention: crate::CacheTokenConvention::pending(),
			request_model: model,
			provider,
			streaming: self.stream.unwrap_or_default(),
			params: LLMRequestParams {
				temperature: self.temperature.map(Into::into),
				top_p: self.top_p.map(Into::into),
				frequency_penalty: None,
				presence_penalty: None,
				seed: None,
				max_tokens: self.max_tokens,
				encoding_format: None,
				dimensions: None,
				reasoning_effort: self
					.output_config
					.as_ref()
					.and_then(|c| c.effort.as_deref())
					.and_then(crate::ReasoningEffort::parse),
			},
			..Default::default()
		};
		Ok(llm)
	}

	fn get_messages(&self) -> Vec<SimpleChatCompletionMessage> {
		get_messages_helper(&self.messages, &self.system)
	}

	fn get_messages_v2(&self) -> Vec<NormalizedMessage> {
		get_messages_v2_helper(&self.messages, &self.system)
	}

	fn get_webhook_messages(&self) -> Vec<Message> {
		crate::types::attach_tool_calls(
			self.get_messages(),
			self.messages.iter().map(|m| match &m.content {
				Some(ContentBlock::Array(parts)) => parts
					.iter()
					.filter_map(|part| match part {
						ContentPart::Unknown(value) => tool_call_part(value),
						ContentPart::Text { .. } => None,
					})
					.collect(),
				_ => vec![],
			}),
		)
	}

	fn set_messages(&mut self, messages: Vec<SimpleChatCompletionMessage>) {
		let (system_prompts, message_prompts): (Vec<_>, Vec<_>) = messages
			.into_iter()
			.partition(|m| m.role.as_str() == "system");

		self.system = if system_prompts.is_empty() {
			None
		} else {
			Some(TextBlock::Array(
				system_prompts
					.into_iter()
					.map(|p| TextPart::Text {
						r#type: "text".to_string(),
						text: p.content.to_string(),
						rest: Default::default(),
					})
					.collect(),
			))
		};
		self.messages = message_prompts.into_iter().map(Into::into).collect();
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(RequestText, &mut String)) {
		// get_messages() omits an empty system prompt, so it takes no index
		let has_system = match &self.system {
			Some(TextBlock::Text(text)) => !text.is_empty(),
			Some(TextBlock::Array(parts)) => parts
				.iter()
				.any(|part| part.text().is_some_and(|text| !text.is_empty())),
			None => false,
		};
		let system = if has_system {
			RequestText::in_message(ContentScope::SystemPrompt, 0)
		} else {
			ContentScope::SystemPrompt.into()
		};
		match &mut self.system {
			Some(TextBlock::Text(text)) => f(system, text),
			Some(TextBlock::Array(parts)) => {
				crate::types::scan_text_runs(
					parts,
					"\n",
					TextPart::text_mut,
					TextPart::rest_mut,
					PRESERVED_REST_KEYS,
					&mut |text| f(system, text),
				);
			},
			None => {},
		}
		for (index, msg) in self.messages.iter_mut().enumerate() {
			let content =
				RequestText::in_message(ContentScope::Messages, index + usize::from(has_system));
			match &mut msg.content {
				Some(ContentBlock::Text(text)) => f(content, text),
				Some(ContentBlock::Array(parts)) => {
					for part in parts.iter_mut() {
						if let ContentPart::Unknown(value) = part {
							visit_tool_part_text(value, &mut |scope, text| f(scope.into(), text));
						}
					}
					crate::types::scan_text_runs(
						parts,
						" ",
						ContentPart::text_mut,
						ContentPart::rest_mut,
						PRESERVED_REST_KEYS,
						&mut |text| f(content, text),
					);
				},
				None => {},
			}
		}
	}
}

fn normalized_anthropic_part(part: &ContentPart) -> Option<NormalizedMessagePart> {
	match part {
		ContentPart::Text { text, .. } => Some(NormalizedMessagePart::text(strng::new(text))),
		ContentPart::Unknown(value) => match value.get("type").and_then(serde_json::Value::as_str) {
			Some("tool_use" | "server_tool_use" | "mcp_tool_use") => {
				crate::types::normalized_tool_call(value)
			},
			Some(item_type) if item_type == "tool_result" || item_type.ends_with("_tool_result") => {
				Some(NormalizedMessagePart::tool_result(
					value
						.get("tool_use_id")
						.or_else(|| value.get("id"))
						.and_then(serde_json::Value::as_str)
						.map(strng::new),
					value
						.get("name")
						.and_then(serde_json::Value::as_str)
						.map(strng::new),
					value
						.get("content")
						.cloned()
						.unwrap_or_else(|| serde_json::Value::Null),
					value.get("is_error").and_then(serde_json::Value::as_bool),
				))
			},
			Some("thinking" | "redacted_thinking") => {
				Some(NormalizedMessagePart::reasoning(value.clone()))
			},
			_ => None,
		},
	}
}

fn tool_call_part(block: &serde_json::Value) -> Option<MessagePart> {
	let string = |key| block.get(key).and_then(serde_json::Value::as_str);
	matches!(
		string("type"),
		Some("tool_use" | "server_tool_use" | "mcp_tool_use")
	)
	.then(|| {
		MessagePart::tool_call(
			string("id"),
			string("name").unwrap_or_default(),
			block.get("input"),
		)
	})
}

// visit every documented part type
// known-ignored items should be listed
// unknown items should be logged for future review
// https://github.com/anthropics/anthropic-sdk-typescript/blob/main/.stats.yml
// may give us a way to keep an eye on changes
fn visit_tool_part_text(
	value: &mut serde_json::Value,
	f: &mut dyn FnMut(ContentScope, &mut String),
) {
	if !crate::types::has_signature(value) {
		visit_part_text(value, f);
	}
}

fn visit_part_text(value: &mut serde_json::Value, f: &mut dyn FnMut(ContentScope, &mut String)) {
	match value.get("type").and_then(|t| t.as_str()) {
		Some(
			"tool_result"
			| "mcp_tool_result"
			| "code_execution_tool_result"
			| "bash_code_execution_tool_result"
			| "text_editor_code_execution_tool_result"
			| "tool_search_tool_result"
			| "web_fetch_tool_result"
			| "advisor_tool_result"
			| "web_search_tool_result",
		) => {
			if let Some(content) = value.get_mut("content") {
				visit_content_text(content, ContentScope::ToolOutput, f);
			}
		},
		Some("mcp_tool_listing") => {
			if let Some(serde_json::Value::Array(tools)) = value.get_mut("tools") {
				for tool in tools {
					visit_json_at(tool, &["description"], ContentScope::ToolOutput, f);
					if let Some(schema) = tool.get_mut("input_schema") {
						crate::types::visit_json_schema_text(schema, &mut |text| {
							f(ContentScope::ToolOutput, text)
						});
					}
				}
			}
		},
		Some("tool_use" | "server_tool_use" | "mcp_tool_use") => {
			visit_json_at(value, &["input"], ContentScope::ToolInput, f);
		},
		// User-provided context blocks: message content, not tool traffic.
		Some("document" | "search_result") => visit_content_text(value, ContentScope::Messages, f),
		// Replayed conversation summary.
		Some("compaction") => {
			if value
				.get("encrypted_content")
				.is_none_or(serde_json::Value::is_null)
			{
				visit_json_at(value, &["content"], ContentScope::Messages, f);
			}
		},
		Some("thinking") => visit_json_at(value, &["thinking"], ContentScope::Messages, f),
		// Mid-conversation system instructions: text blocks under `content`.
		Some("mid_conv_system") => {
			if let Some(content) = value.get_mut("content") {
				visit_content_text(content, ContentScope::SystemPrompt, f);
			}
		},
		// No readable text: base64 payloads and file/tool references.
		Some("image" | "container_upload" | "tool_addition" | "tool_removal" | "fallback") => {},
		// Signature/encrypted content the API integrity-checks on replay; a mask would 400.
		Some("redacted_thinking") => {},
		other => {
			tracing::debug!(
				block_type = other.unwrap_or("<none>"),
				"unrecognized content block; not scanned by prompt guards"
			);
		},
	}
}

fn visit_content_text(
	value: &mut serde_json::Value,
	scope: ContentScope,
	f: &mut dyn FnMut(ContentScope, &mut String),
) {
	use serde_json::Value;
	if crate::types::has_signature(value) {
		return;
	}
	match value {
		Value::String(text) => f(scope, text),
		Value::Array(parts) => {
			for part in parts {
				visit_content_text(part, scope, f);
			}
		},
		Value::Object(_) => match value.get("type").and_then(Value::as_str) {
			Some("text" | "advisor_result") => visit_json_at(value, &["text"], scope, f),
			Some("document") => {
				visit_json_at(value, &["title"], scope, f);
				visit_json_at(value, &["context"], scope, f);
				if let Some(source) = value.get_mut("source") {
					visit_document_source(source, scope, f);
				}
			},
			Some("search_result" | "web_fetch_result") => {
				visit_json_at(value, &["title"], scope, f);
				visit_json_at(value, &["source"], scope, f);
				visit_json_at(value, &["url"], scope, f);
				if let Some(content) = value.get_mut("content") {
					visit_content_text(content, scope, f);
				}
			},
			Some("web_search_result") => {
				visit_json_at(value, &["title"], scope, f);
				visit_json_at(value, &["url"], scope, f);
			},
			Some(
				"code_execution_result" | "bash_code_execution_result" | "encrypted_code_execution_result",
			) => {
				visit_json_at(value, &["stdout"], scope, f);
				visit_json_at(value, &["stderr"], scope, f);
			},
			Some("text_editor_code_execution_view_result") => {
				if value.get("file_type").and_then(Value::as_str) == Some("text") {
					visit_json_at(value, &["content"], scope, f);
				}
			},
			Some("text_editor_code_execution_str_replace_result") => {
				visit_json_at(value, &["lines"], scope, f)
			},
			Some("text_editor_code_execution_tool_result_error" | "tool_search_tool_result_error") => {
				visit_json_at(value, &["error_message"], scope, f);
			},
			// Other result variants carry IDs, status codes, media, or encrypted data.
			_ => {},
		},
		_ => {},
	}
}

fn visit_document_source(
	source: &mut serde_json::Value,
	scope: ContentScope,
	f: &mut dyn FnMut(ContentScope, &mut String),
) {
	match source.get("type").and_then(serde_json::Value::as_str) {
		Some("text") => visit_json_at(source, &["data"], scope, f),
		Some("content") => {
			if let Some(content) = source.get_mut("content") {
				visit_content_text(content, scope, f);
			}
		},
		_ => {},
	}
}

pub fn prepend_prompts_helper(
	messages: &mut Vec<RequestMessage>,
	system: &mut Option<TextBlock>,
	prompts: Vec<SimpleChatCompletionMessage>,
) {
	let (system_prompts, message_prompts): (Vec<_>, Vec<_>) = prompts
		.into_iter()
		.partition(|p| p.role.as_str() == "system");

	if !system_prompts.is_empty() {
		let mut items: Vec<TextPart> = match std::mem::take(system) {
			Some(TextBlock::Array(existing)) => existing,
			Some(TextBlock::Text(text)) => vec![TextPart::Text {
				r#type: "text".to_string(),
				text,
				rest: Default::default(),
			}],
			None => Vec::new(),
		};

		items.splice(
			0..0,
			system_prompts.into_iter().map(|p| TextPart::Text {
				r#type: "text".to_string(),
				text: p.content.to_string(),
				rest: Default::default(),
			}),
		);

		*system = Some(TextBlock::Array(items));
	}

	if !message_prompts.is_empty() {
		messages.splice(..0, message_prompts.into_iter().map(Into::into));
	}
}

pub fn append_prompts_helper(
	messages: &mut Vec<RequestMessage>,
	system: &mut Option<TextBlock>,
	prompts: Vec<SimpleChatCompletionMessage>,
) {
	let (system_prompts, message_prompts): (Vec<_>, Vec<_>) = prompts
		.into_iter()
		.partition(|p| p.role.as_str() == "system");

	if !system_prompts.is_empty() {
		let mut items: Vec<TextPart> = match std::mem::take(system) {
			Some(TextBlock::Text(text)) => vec![TextPart::Text {
				r#type: "text".to_string(),
				text,
				rest: Default::default(),
			}],
			Some(TextBlock::Array(existing)) => existing,
			None => Vec::new(),
		};

		items.extend(system_prompts.into_iter().map(|p| TextPart::Text {
			r#type: "text".to_string(),
			text: p.content.to_string(),
			rest: Default::default(),
		}));

		*system = Some(TextBlock::Array(items));
	}

	if !message_prompts.is_empty() {
		messages.extend(message_prompts.into_iter().map(Into::into));
	}
}

impl From<SimpleChatCompletionMessage> for RequestMessage {
	fn from(r: SimpleChatCompletionMessage) -> Self {
		RequestMessage {
			role: r.role.to_string(),
			content: Some(ContentBlock::Text(r.content.to_string())),
			rest: Default::default(),
		}
	}
}

fn extract_output_message(resp: &Response) -> Option<Vec<OutputMessage>> {
	let mut content = Vec::new();

	for c in &resp.content {
		let typ = c.rest.get("type").and_then(|v| v.as_str());
		if matches!(typ, Some("tool_use" | "server_tool_use")) {
			let id = c.rest.get("id").and_then(|v| v.as_str()).unwrap_or("");
			let name = c.rest.get("name").and_then(|v| v.as_str()).unwrap_or("");
			let arguments = c
				.rest
				.get("input")
				.cloned()
				.unwrap_or(serde_json::Value::Object(Default::default()));
			content.push(OutputMessagePart::ToolCall {
				id: strng::new(id),
				name: strng::new(name),
				arguments,
			});
		}
	}

	if content.is_empty() {
		return None;
	}

	Some(vec![OutputMessage {
		role: strng::new(&resp.role),
		content,
		finish_reason: resp.stop_reason.as_deref().map(strng::new),
	}])
}

impl ResponseType for Response {
	fn to_llm_response(&self, log_content: crate::LogContentFields) -> LLMResponse {
		let usage = self.usage.accounting();
		let output_messages = if log_content.tool_calls {
			extract_output_message(self)
		} else {
			None
		};

		LLMResponse {
			input_tokens: Some(usage.input_tokens),
			input_image_tokens: None,
			input_text_tokens: None,
			input_audio_tokens: self.input_audio_tokens,
			output_tokens: Some(usage.output_tokens),
			output_image_tokens: None,
			output_text_tokens: None,
			output_audio_tokens: self.output_audio_tokens,
			total_tokens: Some(usage.output_tokens.saturating_add(usage.input_tokens)),
			pages: None,
			audio_seconds: None,
			provider_model: Some(strng::new(&self.model)),
			served_model: None,
			response_id: Some(strng::new(&self.id)),
			finish_reasons: super::finish_reasons([self.stop_reason.as_deref()]),
			count_tokens: None,
			reasoning_tokens: None,
			cache_creation_input_tokens: usage.cache_creation_input_tokens,
			cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
			cache_creation_12h_input_tokens: None,
			cached_input_tokens: usage.cache_read_input_tokens,
			service_tier: served_tier(
				self.usage.service_tier.as_deref(),
				self.usage.speed.as_ref(),
			),
			usage_lines: usage_lines(&self.usage.iterations),
			completion: if log_content.completion {
				Some(
					self
						.content
						.iter()
						.flat_map(|c| c.text.clone())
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
		if self.content.len() != choices.len() {
			anyhow::bail!("webhook response message count mismatch");
		}
		for (m, wh) in self.content.iter_mut().zip(choices) {
			// only text blocks carry text; tool calls and thinking are not maskable here
			if let Some(text) = &mut m.text {
				*text = wh.message.content.to_string();
			}
		}
		Ok(())
	}

	fn to_webhook_choices(&self) -> Vec<ResponseChoice> {
		self
			.content
			.iter()
			.map(|c| {
				let content = c.text.clone().unwrap_or_default();
				ResponseChoice {
					message: Message {
						role: "assistant".into(),
						content: content.into(),
						parts: tool_call_part(&c.rest).into_iter().collect(),
						tool_only: false,
					},
				}
			})
			.collect()
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		serde_json::to_vec(&self)
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
		for c in &mut self.content {
			let signed = crate::types::has_signature(&c.rest);
			let mut visit =
				|scope, text: &mut String| f(crate::types::ResponseText { scope, signed }, text);
			match &mut c.text {
				Some(text) => visit(ContentScope::Messages, text),
				None => visit_part_text(&mut c.rest, &mut visit),
			}
		}
	}
}

// 'typed' provides a typed accessor
pub mod typed {
	use async_openai::types::chat::PromptCacheBreakpointParam;
	use serde::{Deserialize, Deserializer, Serialize};
	use serde_json::Value;

	use crate::serdes::is_default;

	#[derive(Copy, Clone, Deserialize, Serialize, Debug, PartialEq, Eq, Default)]
	#[serde(rename_all = "snake_case")]
	pub enum Role {
		#[default]
		User,
		Assistant,
		System,
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case")]
	pub struct ContentTextBlock {
		pub text: String,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub citations: Option<Value>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case")]
	pub struct ContentImageBlock {
		pub source: Value,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case")]
	pub struct ContentSearchResultBlock {
		pub content: Vec<Value>,
		pub source: String,
		pub title: String,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case")]
	pub struct ContentDocumentBlock {
		pub source: Value,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub citations: Option<Value>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub context: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub title: Option<String>,
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case", tag = "type")]
	pub enum ContentBlock {
		Text(ContentTextBlock),
		Image(ContentImageBlock),
		Document(ContentDocumentBlock),
		SearchResult(ContentSearchResultBlock),
		Thinking {
			thinking: String,
			signature: String,
		},
		RedactedThinking {
			data: String,
		},
		/// Tool use content
		ToolUse {
			id: String,
			name: String,
			input: serde_json::Value,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		/// Tool result content
		ToolResult {
			tool_use_id: String,
			/// Optional on the wire; a result without content reads as empty text.
			#[serde(default, skip_serializing_if = "ToolResultContent::is_empty_text")]
			content: ToolResultContent,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
			#[serde(skip_serializing_if = "Option::is_none")]
			is_error: Option<bool>,
		},
		ServerToolUse {
			id: String,
			name: String,
			input: serde_json::Value,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		/// Web search tool result content
		WebSearchToolResult {
			tool_use_id: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			content: Option<serde_json::Value>,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		// There are LOTs of possible values; since we don't support them all, just allow them without failing
		#[serde(other)]
		Unknown,
	}

	impl ContentBlock {
		pub fn text(text: String) -> Self {
			Self::Text(ContentTextBlock {
				text,
				citations: None,
				cache_control: None,
			})
		}
	}

	#[derive(Debug, Serialize, Deserialize, Clone)]
	#[serde(untagged)]
	pub enum ToolResultContent {
		/// The text contents of the tool message.
		Text(String),
		/// An array of content parts with a defined type. For tool messages, only type `text` is supported.
		Array(Vec<ToolResultContentPart>),
	}

	impl Default for ToolResultContent {
		fn default() -> Self {
			Self::Text(String::new())
		}
	}

	impl ToolResultContent {
		const fn is_empty_text(&self) -> bool {
			matches!(self, Self::Text(text) if text.is_empty())
		}
	}

	#[derive(Debug, Serialize, Deserialize, Clone)]
	#[serde(tag = "type", rename_all = "snake_case")]
	pub enum ToolResultContentPart {
		Text {
			text: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			citations: Option<Value>,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		Image {
			source: Value,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		Document {
			source: Value,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
			#[serde(skip_serializing_if = "Option::is_none")]
			citations: Option<Value>,
			#[serde(skip_serializing_if = "Option::is_none")]
			context: Option<String>,
			#[serde(skip_serializing_if = "Option::is_none")]
			title: Option<String>,
		},
		SearchResult {
			content: Vec<Value>,
			source: String,
			title: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		ToolReference {
			tool_name: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
		// Same tolerance as ContentBlock: an unrecognized part must not reject the whole request
		#[serde(other)]
		Unknown,
	}

	#[derive(Clone, Deserialize, Serialize, Debug, PartialEq, Eq)]
	#[serde(rename_all = "snake_case", tag = "type")]
	pub enum CacheControlEphemeral {
		Ephemeral {
			#[serde(default)]
			#[serde(skip_serializing_if = "Option::is_none")]
			ttl: Option<String>,
		},
	}

	#[derive(Clone, Deserialize, Serialize, Debug)]
	#[serde(rename_all = "snake_case")]
	pub struct Message {
		pub role: Role,
		#[serde(deserialize_with = "deserialize_content")]
		pub content: Vec<ContentBlock>,
	}

	// Custom deserializer that handles both string and array formats
	fn deserialize_content<'de, D>(deserializer: D) -> Result<Vec<ContentBlock>, D::Error>
	where
		D: Deserializer<'de>,
	{
		use serde::de::Error;
		use serde_json::Value;

		let value = Value::deserialize(deserializer)?;

		match value {
			// If it's a string, wrap it in a Text content block
			Value::String(text) => Ok(vec![ContentBlock::Text(ContentTextBlock {
				text,
				citations: None,
				cache_control: None,
			})]),
			// If it's an array, deserialize normally
			Value::Array(_) => Vec::<ContentBlock>::deserialize(value).map_err(D::Error::custom),
			// Reject other types
			_ => Err(D::Error::custom(
				"content must be either a string or an array",
			)),
		}
	}

	/// System prompt format - can be either a simple string or an array of content blocks
	#[derive(Clone, Debug, Serialize, Deserialize)]
	#[serde(untagged)]
	pub enum SystemPrompt {
		Text(String),
		Blocks(Vec<SystemContentBlock>),
	}

	/// System content block for structured system prompts
	#[derive(Clone, Debug, Serialize, Deserialize)]
	#[serde(tag = "type", rename_all = "snake_case")]
	pub enum SystemContentBlock {
		Text {
			text: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			cache_control: Option<CacheControlEphemeral>,
		},
	}

	impl From<CacheControlEphemeral> for super::super::completions::typed::PromptCacheBreakpointParam {
		fn from(_: CacheControlEphemeral) -> Self {
			PromptCacheBreakpointParam {
				mode: super::super::completions::typed::PromptCacheBreakpointParamMode::Explicit,
				ttl: None,
			}
		}
	}

	/// Messages `speed`, asked for in a request and reported in its usage.
	#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
	#[serde(from = "String", into = "String")]
	pub enum Speed {
		Standard,
		Fast,
		Unknown(String),
	}

	impl From<String> for Speed {
		fn from(speed: String) -> Self {
			match speed.as_str() {
				"standard" => Speed::Standard,
				"fast" => Speed::Fast,
				_ => Speed::Unknown(speed),
			}
		}
	}

	impl From<Speed> for String {
		fn from(speed: Speed) -> Self {
			match speed {
				Speed::Standard => "standard".to_string(),
				Speed::Fast => "fast".to_string(),
				Speed::Unknown(speed) => speed,
			}
		}
	}

	#[derive(Deserialize, Serialize, Default, Debug)]
	pub struct Request {
		/// The User/Assistent prompts.
		pub messages: Vec<Message>,
		/// The System prompt - can be a string or array of content blocks
		#[serde(skip_serializing_if = "Option::is_none")]
		pub system: Option<SystemPrompt>,
		/// The model to use.
		pub model: String,
		/// The maximum number of tokens to generate before stopping.
		pub max_tokens: usize,
		/// The stop sequences to use.
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		pub stop_sequences: Vec<String>,
		/// Whether to incrementally stream the response.
		#[serde(default, skip_serializing_if = "is_default")]
		pub stream: bool,
		/// Amount of randomness injected into the response.
		///
		/// Defaults to 1.0. Ranges from 0.0 to 1.0. Use temperature closer to 0.0 for analytical /
		/// multiple choice, and closer to 1.0 for creative and generative tasks. Note that even
		/// with temperature of 0.0, the results will not be fully deterministic.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub temperature: Option<f32>,
		/// Use nucleus sampling.
		///
		/// In nucleus sampling, we compute the cumulative distribution over all the options for each
		/// subsequent token in decreasing probability order and cut it off once it reaches a particular
		/// probability specified by top_p. You should either alter temperature or top_p, but not both.
		/// Recommended for advanced use cases only. You usually only need to use temperature.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub top_p: Option<f32>,
		/// Only sample from the top K options for each subsequent token.
		/// Used to remove "long tail" low probability responses. Learn more technical details here.
		/// Recommended for advanced use cases only. You usually only need to use temperature.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub top_k: Option<usize>,
		/// Tools that the model may use
		#[serde(skip_serializing_if = "Option::is_none")]
		pub tools: Option<Vec<Tool>>,
		/// How the model should use tools
		#[serde(skip_serializing_if = "Option::is_none")]
		pub tool_choice: Option<ToolChoice>,
		/// Request metadata
		#[serde(skip_serializing_if = "Option::is_none")]
		pub metadata: Option<Metadata>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub thinking: Option<ThinkingInput>,

		#[serde(skip_serializing_if = "Option::is_none")]
		pub output_config: Option<OutputConfig>,

		/// Automatic caching: marks the last cacheable block of the request.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,

		/// Ask for faster processing (`fast`). Requires the `fast-mode` beta header on the wire.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub speed: Option<Speed>,
	}

	#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq, Default)]
	pub struct OutputConfig {
		#[serde(skip_serializing_if = "Option::is_none")]
		pub effort: Option<ThinkingEffort>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub format: Option<OutputFormat>,
	}

	#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
	#[serde(rename_all = "snake_case", tag = "type")]
	pub enum OutputFormat {
		JsonSchema { schema: serde_json::Value },
	}

	#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
	#[serde(rename_all = "snake_case", tag = "type")]
	pub enum ThinkingInput {
		Enabled {
			budget_tokens: u64,
			#[serde(default, skip_serializing_if = "Option::is_none")]
			display: Option<String>,
		},
		Disabled {},
		Adaptive {
			#[serde(default, skip_serializing_if = "Option::is_none")]
			display: Option<String>,
		},
		BetweenTools {},
	}

	#[derive(Clone, Copy, Serialize, Deserialize, Debug, Eq, PartialEq)]
	#[serde(rename_all = "snake_case")]
	pub enum ThinkingEffort {
		Low,
		Medium,
		High,
		Xhigh,
		Max,
	}

	/// Response body for the Messages API.
	#[derive(Debug, Serialize, Deserialize, Clone)]
	pub struct MessagesResponse {
		/// Unique object identifier.
		/// The format and length of IDs may change over time.
		pub id: String,
		/// Object type.
		/// For Messages, this is always "message".
		pub r#type: String,
		/// Conversational role of the generated message.
		/// This will always be "assistant".
		pub role: Role,
		/// Content generated by the model.
		/// This is an array of content blocks, each of which has a type that determines its shape.
		/// Currently, the only type in responses is "text".
		///
		/// Example:
		/// `[{"type": "text", "text": "Hi, I'm Claude."}]`
		///
		/// If the request input messages ended with an assistant turn, then the response content
		/// will continue directly from that last turn. You can use this to constrain the model's
		/// output.
		///
		/// For example, if the input messages were:
		/// `[ {"role": "user", "content": "What's the Greek name for Sun? (A) Sol (B) Helios (C) Sun"},
		///    {"role": "assistant", "content": "The best answer is ("} ]`
		///
		/// Then the response content might be:
		/// `[{"type": "text", "text": "B)"}]`
		pub content: Vec<ContentBlock>,
		/// The model that handled the request.
		pub model: String,
		/// The provider's stop reason, if present and recognized.
		#[serde(default, deserialize_with = "known_stop_reason")]
		pub stop_reason: Option<StopReason>,
		/// Which custom stop sequence was generated, if any.
		/// This value will be a non-null string if one of your custom stop sequences was generated.
		pub stop_sequence: Option<String>,
		/// Billing and rate-limit usage.
		/// Anthropic's API bills and rate-limits by token counts, as tokens represent the underlying
		/// cost to our systems.
		///
		/// Under the hood, the API transforms requests into a format suitable for the model. The
		/// model's output then goes through a parsing stage before becoming an API response. As a
		/// result, the token counts in usage will not match one-to-one with the exact visible
		/// content of an API request or response.
		///
		/// For example, output_tokens will be non-zero, even for an empty string response from Claude.
		pub usage: Usage,

		// Internal fields not shown to user but used for our internal accounting.
		#[serde(skip)]
		pub input_audio_tokens: Option<usize>,
		#[serde(skip)]
		pub output_audio_tokens: Option<usize>,
	}

	impl MessagesResponse {
		/// The empty assistant message carried by a stream's `message_start` event.
		pub fn start(id: String, model: String) -> Self {
			Self {
				id,
				model,
				r#type: "message".to_string(),
				role: Role::Assistant,
				content: Vec::new(),
				stop_reason: None,
				stop_sequence: None,
				usage: Usage::default(),
				input_audio_tokens: None,
				output_audio_tokens: None,
			}
		}
	}

	#[derive(Clone, Serialize, Deserialize, Debug)]
	#[serde(rename_all = "snake_case", tag = "type")]
	pub enum MessagesStreamEvent {
		MessageStart {
			message: MessagesResponse,
		},
		ContentBlockStart {
			index: usize,
			content_block: ContentBlock,
		},
		ContentBlockDelta {
			index: usize,
			delta: ContentBlockDelta,
		},
		ContentBlockStop {
			index: usize,
		},
		MessageDelta {
			delta: MessageDelta,
			// Absent on Bedrock's guardrail responses.
			#[serde(default)]
			usage: MessageDeltaUsage,
		},
		MessageStop,
		Ping,
		Error {
			error: MessagesError,
		},
	}

	impl MessagesStreamEvent {
		/// Get the SSE event name for this event type
		#[allow(dead_code)] // Used by Bedrock streaming translation
		pub fn event_name(&self) -> &'static str {
			match self {
				Self::MessageStart { .. } => "message_start",
				Self::ContentBlockStart { .. } => "content_block_start",
				Self::ContentBlockDelta { .. } => "content_block_delta",
				Self::ContentBlockStop { .. } => "content_block_stop",
				Self::MessageDelta { .. } => "message_delta",
				Self::MessageStop => "message_stop",
				Self::Ping => "ping",
				Self::Error { .. } => "error",
			}
		}

		/// Convert to (event_name, self) tuple for transform_multi
		#[allow(dead_code)] // Used by Bedrock streaming translation
		pub fn into_sse_tuple(self) -> (&'static str, Self) {
			let name = self.event_name();
			(name, self)
		}
	}

	// Note: event_name() and into_sse_tuple() are used by Bedrock streaming translation

	#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
	#[serde(rename_all = "snake_case", tag = "type")]
	#[allow(clippy::enum_variant_names)]
	pub enum ContentBlockDelta {
		TextDelta {
			text: String,
		},
		InputJsonDelta {
			partial_json: String,
		},
		ThinkingDelta {
			thinking: String,
		},
		SignatureDelta {
			signature: String,
		},
		CitationsDelta {
			#[serde(default)]
			citations: Vec<serde_json::Value>,
		},
	}

	#[derive(Clone, Serialize, Deserialize, Debug, Default, Eq, PartialEq)]
	pub struct MessageDeltaUsage {
		/// Cumulative input tokens
		pub input_tokens: Option<usize>,
		/// Cumulative output tokens
		pub output_tokens: Option<usize>,
		/// Cumulative cache creation tokens
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_creation_input_tokens: Option<usize>,
		/// Cumulative cache read tokens
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_read_input_tokens: Option<usize>,
		/// Cache creation tokens split by TTL
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub cache_creation: Option<CacheCreation>,
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		pub iterations: Vec<super::UsageIteration>,
	}

	impl MessageDeltaUsage {
		/// Merges this delta onto the usage accumulated so far; fields absent from the delta are kept.
		pub(crate) fn accumulate(&self, prev: super::AccountingUsage) -> super::AccountingUsage {
			super::AccountingUsage {
				input_tokens: self.input_tokens.map_or(prev.input_tokens, |t| t as u64),
				output_tokens: self.output_tokens.map_or(prev.output_tokens, |t| t as u64),
				cache_creation_input_tokens: self
					.cache_creation_input_tokens
					.map(|t| t as u64)
					.or(prev.cache_creation_input_tokens),
				cache_read_input_tokens: self
					.cache_read_input_tokens
					.map(|t| t as u64)
					.or(prev.cache_read_input_tokens),
				cache_creation_1h_input_tokens: CacheCreation::ephemeral_1h(&self.cache_creation)
					.or(prev.cache_creation_1h_input_tokens),
			}
			.with_iterations(&self.iterations)
		}
	}

	/// Cache creation tokens split by TTL.
	#[derive(Clone, Serialize, Deserialize, Debug, Default, Eq, PartialEq)]
	pub struct CacheCreation {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub ephemeral_5m_input_tokens: Option<usize>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub ephemeral_1h_input_tokens: Option<usize>,
	}

	impl CacheCreation {
		pub fn ephemeral_1h(c: &Option<CacheCreation>) -> Option<u64> {
			c.as_ref()?.ephemeral_1h_input_tokens.map(|i| i as u64)
		}
	}

	#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
	pub struct MessageDelta {
		/// The provider's stop reason, if present and recognized.
		#[serde(default, deserialize_with = "known_stop_reason")]
		pub stop_reason: Option<StopReason>,
		/// Which custom stop sequence was generated, if any.
		/// This value will be a non-null string if one of your custom stop sequences was generated.
		pub stop_sequence: Option<String>,
	}

	/// Response body for the Messages API.
	#[derive(Debug, Deserialize, Serialize, Clone)]
	pub struct MessagesErrorResponse {
		pub r#type: String,
		pub error: MessagesError,
	}

	#[derive(Debug, Deserialize, Serialize, Clone)]
	pub struct MessagesError {
		pub r#type: String,
		pub message: String,
	}

	/// Reason for stopping the response generation.
	#[derive(Copy, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
	#[serde(rename_all = "snake_case")]
	pub enum StopReason {
		/// The model reached a natural stopping point.
		EndTurn,
		/// The requested max_tokens or the model's maximum was exceeded.
		MaxTokens,
		/// One of the provided custom stop_sequences was generated.
		StopSequence,
		/// The model invoked one or more tools.
		ToolUse,
		/// The model's response was refused.
		Refusal,
		/// The model paused generation (for long-running responses).
		PauseTurn,
		/// The model exceeded the context window.
		ModelContextWindowExceeded,
	}

	/// Treat unknown stop reasons as `None` so the reply and its usage still decode.
	fn known_stop_reason<'de, D: Deserializer<'de>>(
		deserializer: D,
	) -> Result<Option<StopReason>, D::Error> {
		use serde::de::IntoDeserializer;
		let Some(reason) = Option::<String>::deserialize(deserializer)? else {
			return Ok(None);
		};
		let reason: Result<_, serde::de::value::Error> =
			StopReason::deserialize(reason.into_deserializer());
		Ok(reason.ok())
	}

	/// Billing and rate-limit usage.
	#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
	pub struct Usage {
		/// The number of input tokens which were used.
		pub input_tokens: usize,

		/// The number of output tokens which were used.
		pub output_tokens: usize,

		/// The number of input tokens used to create the cache entry.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_creation_input_tokens: Option<usize>,

		/// The number of input tokens read from the cache.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_read_input_tokens: Option<usize>,

		/// Cache creation tokens split by TTL.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		pub cache_creation: Option<CacheCreation>,

		/// The service tier used to serve the request.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub service_tier: Option<String>,

		/// The speed used to serve the request.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub speed: Option<Speed>,

		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		pub iterations: Vec<super::UsageIteration>,
	}

	impl Usage {
		pub(crate) fn accounting(&self) -> super::AccountingUsage {
			super::AccountingUsage {
				input_tokens: self.input_tokens as u64,
				output_tokens: self.output_tokens as u64,
				cache_creation_input_tokens: self.cache_creation_input_tokens.map(|tokens| tokens as u64),
				cache_read_input_tokens: self.cache_read_input_tokens.map(|tokens| tokens as u64),
				cache_creation_1h_input_tokens: CacheCreation::ephemeral_1h(&self.cache_creation),
			}
			.with_iterations(&self.iterations)
		}
	}

	/// Tool definition. A client-defined custom tool always carries `input_schema` and no `type`
	/// tag. An Anthropic server tool (`web_search_20250305`, `bash_20250124`, `computer_20250124`,
	/// `text_editor_20250728`, `code_execution_20250522`, etc.) is tagged with `type` and never
	/// carries `input_schema` since it runs server-side. `Custom` is tried first so existing custom
	/// tool payloads (no `type` field) keep matching without a discriminant lookup.
	#[derive(Debug, Serialize, Deserialize)]
	#[serde(untagged)]
	pub enum Tool {
		Custom(CustomTool),
		Server(ServerTool),
	}

	impl Tool {
		pub fn name(&self) -> &str {
			match self {
				Tool::Custom(tool) => &tool.name,
				Tool::Server(tool) => &tool.name,
			}
		}

		pub fn cache_control(&self) -> Option<&CacheControlEphemeral> {
			match self {
				Tool::Custom(tool) => tool.cache_control.as_ref(),
				Tool::Server(tool) => tool.cache_control.as_ref(),
			}
		}
	}

	#[derive(Debug, Serialize, Deserialize)]
	pub struct CustomTool {
		/// Name of the tool
		pub name: String,
		/// Description of the tool
		#[serde(skip_serializing_if = "Option::is_none")]
		pub description: Option<String>,
		/// JSON schema for tool input
		pub input_schema: serde_json::Value,
		/// Enforce the tool input schema strictly.
		#[serde(skip_serializing_if = "Option::is_none")]
		pub strict: Option<bool>,
		/// Create a cache control breakpoint at this content block
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
	}

	/// An Anthropic server-executed tool (runs upstream of the provider, e.g. `web_search_20250305`).
	/// We don't model every server tool's specific fields — just enough to round-trip the block
	/// without failing deserialization. Providers that can't execute a server tool (e.g. Bedrock)
	/// drop it rather than crash the whole request; see `conversion::bedrock`.
	#[derive(Debug, Serialize, Deserialize)]
	pub struct ServerTool {
		/// Discriminant, e.g. "web_search_20250305"
		#[serde(rename = "type")]
		pub tool_type: String,
		/// Name of the tool
		pub name: String,
		/// Create a cache control breakpoint at this content block
		#[serde(skip_serializing_if = "Option::is_none")]
		pub cache_control: Option<CacheControlEphemeral>,
		/// Any other server-tool-specific fields (max_uses, allowed_domains, etc.)
		#[serde(flatten)]
		pub extra: std::collections::HashMap<String, serde_json::Value>,
	}

	/// Tool choice configuration
	#[derive(Debug, Serialize, Deserialize)]
	#[serde(tag = "type", rename_all = "snake_case")]
	pub enum ToolChoice {
		/// Let model choose whether to use tools
		Auto {
			#[serde(default, skip_serializing_if = "Option::is_none")]
			disable_parallel_tool_use: Option<bool>,
		},
		/// Model must use one of the provided tools
		Any {
			#[serde(default, skip_serializing_if = "Option::is_none")]
			disable_parallel_tool_use: Option<bool>,
		},
		/// Model must use a specific tool
		Tool {
			name: String,
			#[serde(default, skip_serializing_if = "Option::is_none")]
			disable_parallel_tool_use: Option<bool>,
		},
		/// Model must not use any tools
		None {},
	}

	/// Message metadata
	#[derive(Debug, Serialize, Deserialize, Default)]
	pub struct Metadata {
		/// Custom metadata fields
		#[serde(flatten)]
		pub fields: std::collections::HashMap<String, String>,
	}

	fn extract_output_message_from_typed(
		resp: &MessagesResponse,
	) -> Option<Vec<super::OutputMessage>> {
		let mut content = Vec::new();

		for block in &resp.content {
			match block {
				ContentBlock::ToolUse {
					id, name, input, ..
				}
				| ContentBlock::ServerToolUse {
					id, name, input, ..
				} => {
					content.push(super::OutputMessagePart::ToolCall {
						id: agent_core::strng::new(id),
						name: agent_core::strng::new(name),
						arguments: input.clone(),
					});
				},
				_ => {},
			}
		}

		if content.is_empty() {
			return None;
		}

		let finish_reason = resp.stop_reason.as_ref().map(|sr| {
			let s = serde_json::to_value(sr)
				.ok()
				.and_then(|v| v.as_str().map(String::from))
				.unwrap_or_default();
			agent_core::strng::new(&s)
		});

		let role_str = match resp.role {
			Role::User => "user",
			Role::Assistant => "assistant",
			Role::System => "system",
		};

		Some(vec![super::OutputMessage {
			role: agent_core::strng::new(role_str),
			content,
			finish_reason,
		}])
	}

	impl super::ResponseType for MessagesResponse {
		fn to_llm_response(&self, log_content: crate::LogContentFields) -> crate::LLMResponse {
			let usage = self.usage.accounting();
			let output_messages = if log_content.tool_calls {
				extract_output_message_from_typed(self)
			} else {
				None
			};

			crate::LLMResponse {
				input_tokens: Some(usage.input_tokens),
				input_image_tokens: None,
				input_text_tokens: None,
				input_audio_tokens: self.input_audio_tokens.map(|i| i as u64),
				output_tokens: Some(usage.output_tokens),
				output_image_tokens: None,
				output_text_tokens: None,
				output_audio_tokens: self.output_audio_tokens.map(|i| i as u64),
				total_tokens: Some(usage.input_tokens.saturating_add(usage.output_tokens)),
				pages: None,
				audio_seconds: None,
				reasoning_tokens: None,
				cache_creation_input_tokens: usage.cache_creation_input_tokens,
				cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
				cache_creation_12h_input_tokens: None,
				cached_input_tokens: usage.cache_read_input_tokens,
				service_tier: super::served_tier(
					self.usage.service_tier.as_deref(),
					self.usage.speed.as_ref(),
				),
				usage_lines: super::usage_lines(&self.usage.iterations),
				provider_model: Some(agent_core::strng::new(&self.model)),
				served_model: None,
				response_id: Some(agent_core::strng::new(&self.id)),
				finish_reasons: crate::types::finish_reasons([self
					.stop_reason
					.as_ref()
					.and_then(crate::types::serialize_str)]),
				count_tokens: None,
				completion: if log_content.completion {
					Some(
						self
							.content
							.iter()
							.filter_map(|c| match c {
								ContentBlock::Text(t) => Some(t.text.clone()),
								_ => None,
							})
							.collect(),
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

		fn set_webhook_choices(
			&mut self,
			choices: Vec<crate::webhook::ResponseChoice>,
		) -> anyhow::Result<()> {
			if self.content.len() != choices.len() {
				anyhow::bail!("webhook response message count mismatch");
			}
			for (block, wh) in self.content.iter_mut().zip(choices) {
				if let ContentBlock::Text(t) = block {
					t.text = wh.message.content.to_string();
				}
			}
			Ok(())
		}

		fn to_webhook_choices(&self) -> Vec<crate::webhook::ResponseChoice> {
			self
				.content
				.iter()
				.map(|c| {
					let content = match c {
						ContentBlock::Text(t) => t.text.clone(),
						_ => String::new(),
					};
					let part = serde_json::to_value(c)
						.ok()
						.and_then(|block| super::tool_call_part(&block));
					crate::webhook::ResponseChoice {
						message: crate::webhook::Message {
							role: "assistant".into(),
							content: content.into(),
							parts: part.into_iter().collect(),
							tool_only: false,
						},
					}
				})
				.collect()
		}

		fn serialize(&self) -> serde_json::Result<Vec<u8>> {
			serde_json::to_vec(&self)
		}

		fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
			for block in &mut self.content {
				if let ContentBlock::Thinking {
					thinking,
					signature,
				} = block
				{
					f(
						crate::types::ResponseText {
							scope: crate::types::ContentScope::Messages,
							signed: !signature.is_empty(),
						},
						thinking,
					);
					continue;
				}
				let mut plain =
					|scope: crate::types::ContentScope, text: &mut String| f(scope.into(), text);
				let f = &mut plain;
				match block {
					ContentBlock::Text(t) => f(crate::types::ContentScope::Messages, &mut t.text),
					ContentBlock::ToolUse { input, .. } | ContentBlock::ServerToolUse { input, .. } => {
						crate::types::visit_json_strings(input, &mut |text| {
							f(crate::types::ContentScope::ToolInput, text)
						});
					},
					ContentBlock::ToolResult { content, .. } => {
						let scope = crate::types::ContentScope::ToolOutput;
						match content {
							ToolResultContent::Text(text) => f(scope, text),
							ToolResultContent::Array(parts) => {
								for part in parts {
									match part {
										ToolResultContentPart::Text { text, .. } => f(scope, text),
										ToolResultContentPart::Document {
											source,
											title,
											context,
											..
										} => {
											super::visit_document_source(source, scope, f);
											for text in title.iter_mut().chain(context.iter_mut()) {
												f(scope, text);
											}
										},
										ToolResultContentPart::SearchResult {
											content,
											source,
											title,
											..
										} => {
											f(scope, source);
											f(scope, title);
											for part in content {
												super::visit_content_text(part, scope, f);
											}
										},
										_ => {},
									}
								}
							},
						}
					},
					ContentBlock::WebSearchToolResult {
						content: Some(content),
						..
					} => {
						super::visit_content_text(content, crate::types::ContentScope::ToolOutput, f);
					},
					_ => {},
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::types::ResponseType;

	#[test]
	fn tool_result_parts_accept_tool_reference_and_unknown_types() {
		let parsed: typed::ToolResultContent = serde_json::from_value(serde_json::json!([
			{"type": "tool_reference", "tool_name": "mcp__example__list_widgets"},
			{"type": "future_block", "foo": 1}
		]))
		.expect("unrecognized tool_result parts must not fail parsing");
		let typed::ToolResultContent::Array(parts) = parsed else {
			panic!("expected array content");
		};
		assert!(matches!(
			&parts[0],
			typed::ToolResultContentPart::ToolReference { tool_name, .. } if tool_name == "mcp__example__list_widgets"
		));
		assert!(matches!(parts[1], typed::ToolResultContentPart::Unknown));
	}

	fn make_typed_response_with_tool_use() -> typed::MessagesResponse {
		typed::MessagesResponse {
			content: vec![
				typed::ContentBlock::Text(typed::ContentTextBlock {
					text: "I'll call the tool.".to_string(),
					citations: None,
					cache_control: None,
				}),
				typed::ContentBlock::ToolUse {
					id: "toolu_01A".to_string(),
					name: "get_weather".to_string(),
					input: serde_json::json!({"location": "San Francisco"}),
					cache_control: None,
				},
				typed::ContentBlock::ServerToolUse {
					id: "srvtoolu_01B".to_string(),
					name: "web_search".to_string(),
					input: serde_json::json!({"query": "rust programming"}),
					cache_control: None,
				},
			],
			stop_reason: Some(typed::StopReason::ToolUse),
			usage: typed::Usage {
				input_tokens: 100,
				output_tokens: 50,
				..Default::default()
			},
			..typed::MessagesResponse::start(
				"msg_test".to_string(),
				"claude-sonnet-4-20250514".to_string(),
			)
		}
	}

	#[test]
	fn test_typed_response_output_messages_populated_when_flag_true() {
		let response = make_typed_response_with_tool_use();
		let llm_response = response.to_llm_response(crate::LogContentFields {
			completion: true,
			tool_calls: true,
		});

		let messages = llm_response
			.output_messages
			.expect("output_messages should be Some");
		assert_eq!(messages.len(), 1);
		assert_eq!(messages[0].role.as_str(), "assistant");
		assert_eq!(messages[0].finish_reason.as_deref(), Some("tool_use"));

		let tool_calls = messages[0].tool_calls();
		assert_eq!(tool_calls.len(), 2);

		assert_eq!(tool_calls[0].id.as_str(), "toolu_01A");
		assert_eq!(tool_calls[0].name.as_str(), "get_weather");
		assert_eq!(
			tool_calls[0].arguments,
			serde_json::json!({"location":"San Francisco"})
		);

		assert_eq!(tool_calls[1].id.as_str(), "srvtoolu_01B");
		assert_eq!(tool_calls[1].name.as_str(), "web_search");
		assert_eq!(
			tool_calls[1].arguments,
			serde_json::json!({"query":"rust programming"})
		);
	}

	#[test]
	fn test_typed_response_text_only_omits_output_messages() {
		let response = typed::MessagesResponse {
			content: vec![typed::ContentBlock::Text(typed::ContentTextBlock {
				text: "Hello!".to_string(),
				citations: None,
				cache_control: None,
			})],
			stop_reason: Some(typed::StopReason::EndTurn),
			usage: typed::Usage {
				input_tokens: 50,
				output_tokens: 20,
				..Default::default()
			},
			..typed::MessagesResponse::start(
				"msg_test2".to_string(),
				"claude-sonnet-4-20250514".to_string(),
			)
		};

		let llm_response = response.to_llm_response(crate::LogContentFields {
			completion: true,
			tool_calls: true,
		});
		assert!(llm_response.output_messages.is_none());
	}

	#[test]
	fn test_weakly_typed_response_output_messages_from_rest() {
		let response = Response {
			id: "msg_test3".to_string(),
			r#type: "message".to_string(),
			role: "assistant".to_string(),
			model: "claude-sonnet-4-20250514".to_string(),
			stop_reason: Some("tool_use".to_string()),
			stop_sequence: None,
			usage: Usage {
				input_tokens: 100,
				output_tokens: 50,
				cache_creation_input_tokens: None,
				cache_read_input_tokens: None,
				service_tier: None,
				speed: None,
				iterations: vec![],
				rest: Default::default(),
			},
			content: vec![
				Content {
					text: Some("I'll call the tool.".to_string()),
					rest: serde_json::json!({"type": "text"}),
				},
				Content {
					text: None,
					rest: serde_json::json!({
						"type": "tool_use",
						"id": "toolu_01A",
						"name": "get_weather",
						"input": {"location": "San Francisco"}
					}),
				},
			],
			input_audio_tokens: None,
			output_audio_tokens: None,
			rest: Default::default(),
		};

		let llm_response = response.to_llm_response(crate::LogContentFields {
			completion: true,
			tool_calls: true,
		});

		let messages = llm_response
			.output_messages
			.expect("output_messages should be Some");
		assert_eq!(messages[0].role.as_str(), "assistant");
		assert_eq!(messages[0].finish_reason.as_deref(), Some("tool_use"));

		assert_eq!(messages[0].content.len(), 1);

		let tool_calls = messages[0].tool_calls();
		assert_eq!(tool_calls.len(), 1);
		assert_eq!(tool_calls[0].id.as_str(), "toolu_01A");
		assert_eq!(tool_calls[0].name.as_str(), "get_weather");
		assert_eq!(
			tool_calls[0].arguments,
			serde_json::json!({"location":"San Francisco"})
		);
	}
}
