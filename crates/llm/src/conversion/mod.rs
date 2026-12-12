use agent_core::prelude::Strng;

use crate::AIError;

pub mod bedrock;
pub mod completions;
pub mod copilot;
pub mod gemini;
pub(crate) mod ir;
pub mod messages;
pub mod namespace_tools;
pub mod openai_compat;
pub mod responses;
pub mod systemone;
pub mod vertex;
pub mod vertex_gemini;

fn error_type(status: ::http::StatusCode) -> &'static str {
	match status {
		::http::StatusCode::BAD_REQUEST => "invalid_request_error",
		::http::StatusCode::UNAUTHORIZED => "authentication_error",
		::http::StatusCode::FORBIDDEN => "permission_error",
		::http::StatusCode::NOT_FOUND => "not_found_error",
		::http::StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
		_ => "api_error",
	}
}

fn error_message(bytes: &[u8]) -> String {
	serde_json::from_slice::<crate::types::bedrock::ConverseErrorResponse>(bytes)
		.map(|res| res.message)
		.unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

fn openai_error(error_type: &str, message: String) -> Result<bytes::Bytes, AIError> {
	let m = crate::types::completions::typed::ChatCompletionErrorResponse {
		event_id: None,
		error: crate::types::completions::typed::ChatCompletionError {
			r#type: Some(error_type.to_string()),
			message,
			param: None,
			code: (error_type == "rate_limit_error").then(|| "rate_limit_exceeded".into()),
			event_id: None,
		},
	};
	Ok(bytes::Bytes::from(
		serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
	))
}

/// Rough token estimate (words x 1.3) used for the promptCaching policy's minTokens.
pub(crate) fn estimate_tokens<'a>(texts: impl IntoIterator<Item = &'a str>) -> usize {
	let word_count: usize = texts
		.into_iter()
		.map(|t| t.split_whitespace().count())
		.sum();
	(word_count * 13) / 10
}

fn typed_decisions_request(
	request: &crate::types::decisions::Request,
) -> Result<async_openai::types::decisions::DecisionRequest, crate::AIError> {
	let mut request = serde_json::to_value(request).map_err(crate::AIError::RequestMarshal)?;
	if let Some(items) = request
		.get_mut("input")
		.and_then(serde_json::Value::as_array_mut)
	{
		// Older Decisions clients could omit the user role on message items.
		for item in items
			.iter_mut()
			.filter_map(serde_json::Value::as_object_mut)
		{
			if item.get("type").is_none_or(|kind| kind == "message") {
				item
					.entry("role")
					.or_insert(serde_json::Value::String("user".into()));
			}
			// The SDK requires a breakpoint mode that OpenAI defaults, and no translation keeps
			// cache breakpoints, so they are removed before parsing.
			for field in ["content", "output"] {
				let Some(parts) = item
					.get_mut(field)
					.and_then(serde_json::Value::as_array_mut)
				else {
					continue;
				};
				for part in parts
					.iter_mut()
					.filter_map(serde_json::Value::as_object_mut)
				{
					part.remove("prompt_cache_breakpoint");
				}
			}
		}
	}
	serde_json::from_value(request)
		.map_err(|err| crate::AIError::RequestParsing(crate::InputFormat::Decisions, err))
}

/// Google and SystemOne take text-only question instructions, so JSON parts are rendered as text
/// and image parts are rejected.
fn decisions_text_instructions(
	instructions: async_openai::types::decisions::QuestionParamInstructions,
) -> Result<String, crate::AIError> {
	use async_openai::types::decisions::{DecisionQuestionInputPart, QuestionParamInstructions};

	match instructions {
		QuestionParamInstructions::Text(text) => Ok(text),
		QuestionParamInstructions::Items(parts) => Ok(
			parts
				.into_iter()
				.map(|part| match part {
					DecisionQuestionInputPart::InputText(text) => Ok(text.text),
					DecisionQuestionInputPart::InputJson(json) => {
						serde_json::to_string(&json.data).map_err(crate::AIError::RequestMarshal)
					},
					DecisionQuestionInputPart::InputImage(_) => Err(crate::AIError::UnsupportedContent),
				})
				.collect::<Result<Vec<_>, _>>()?
				.join("\n"),
		),
	}
}

/// A piece of Decisions input history. Images are kept for providers that accept them.
enum HistoryPart {
	Text(String),
	Image(async_openai::types::decisions::DecisionInputImage),
}

/// Google Decisions and SystemOne take no conversation history, tool calls or system instructions,
/// and Google asks callers to serialize multi-turn context as text. Each item becomes a labelled
/// section, with separators written into the text.
fn decisions_history(
	items: Vec<async_openai::types::decisions::DecisionInputItem>,
) -> Result<Vec<HistoryPart>, crate::AIError> {
	use async_openai::types::decisions::{
		DecisionInputItem as Item, DecisionInputMessage as Message,
	};

	let mut history = Vec::new();
	for (i, item) in items.into_iter().enumerate() {
		let (label, parts) = match item {
			Item::Message(Message::User(message)) => ("user:".to_string(), user_parts(message.content)?),
			Item::Message(Message::Developer(message)) => {
				("developer:".to_string(), instruction_parts(message.content))
			},
			Item::Message(Message::System(message)) => {
				("system:".to_string(), instruction_parts(message.content))
			},
			Item::Message(Message::Assistant(message)) => {
				("assistant:".to_string(), assistant_parts(message.content))
			},
			Item::FunctionCall(call) => (
				format!(
					"function call {} (call_id {}):",
					tool_name(call.namespace, call.name),
					call.call_id
				),
				vec![HistoryPart::Text(call.arguments)],
			),
			Item::FunctionCallOutput(output) => (
				format!("function call output (call_id {}):", output.call_id),
				tool_output_parts(output.output),
			),
			Item::CustomToolCall(call) => (
				format!(
					"custom tool call {} (call_id {}):",
					tool_name(call.namespace, call.name),
					call.call_id
				),
				vec![HistoryPart::Text(call.input)],
			),
			Item::CustomToolCallOutput(output) => (
				format!("custom tool call output (call_id {}):", output.call_id),
				tool_output_parts(output.output),
			),
		};
		let separator = if i == 0 { "" } else { "\n\n" };
		history.push(HistoryPart::Text(format!("{separator}{label}")));
		history.extend(parts.into_iter().map(|part| match part {
			HistoryPart::Text(text) => HistoryPart::Text(format!("\n{text}")),
			image => image,
		}));
	}
	Ok(history)
}

fn user_parts(
	content: async_openai::types::decisions::DecisionInputContent,
) -> Result<Vec<HistoryPart>, crate::AIError> {
	use async_openai::types::decisions::{
		DecisionInputContent as Content, DecisionInputContentPart as Part,
	};

	match content {
		Content::Text(text) => Ok(vec![HistoryPart::Text(text)]),
		Content::DecisionInputContentParts(parts) => parts
			.into_iter()
			.map(|part| match part {
				Part::InputText(text) => Ok(HistoryPart::Text(text.text)),
				Part::InputImage(image) => Ok(HistoryPart::Image(image)),
				Part::InputJson(json) => serde_json::to_string(&json.data)
					.map(HistoryPart::Text)
					.map_err(crate::AIError::RequestMarshal),
			})
			.collect(),
	}
}

fn instruction_parts(
	content: async_openai::types::decisions::DecisionInputDeveloperContent,
) -> Vec<HistoryPart> {
	use async_openai::types::decisions::{
		DecisionInputDeveloperContent as Content, DecisionInputDeveloperContentPart as Part,
	};

	match content {
		Content::Text(text) => vec![HistoryPart::Text(text)],
		Content::DecisionInputDeveloperContentParts(parts) => parts
			.into_iter()
			.map(|Part::InputText(text)| HistoryPart::Text(text.text))
			.collect(),
	}
}

fn assistant_parts(
	content: async_openai::types::decisions::DecisionInputAssistantContent,
) -> Vec<HistoryPart> {
	use async_openai::types::decisions::{
		DecisionInputAssistantContent as Content, DecisionInputAssistantContentPart as Part,
	};

	match content {
		Content::Text(text) => vec![HistoryPart::Text(text)],
		Content::DecisionInputAssistantContentParts(parts) => parts
			.into_iter()
			.map(|part| match part {
				Part::OutputText(text) => HistoryPart::Text(text.text),
				Part::Refusal(refusal) => HistoryPart::Text(format!("(refusal) {}", refusal.refusal)),
			})
			.collect(),
	}
}

fn tool_output_parts(
	output: async_openai::types::decisions::DecisionInputToolOutputContent,
) -> Vec<HistoryPart> {
	use async_openai::types::decisions::{
		DecisionInputToolOutputContent as Content, DecisionInputToolOutputContentPart as Part,
	};

	match output {
		Content::Text(text) => vec![HistoryPart::Text(text)],
		Content::DecisionInputToolOutputContentParts(parts) => parts
			.into_iter()
			.map(|part| match part {
				Part::InputText(text) => HistoryPart::Text(text.text),
				Part::InputImage(image) => HistoryPart::Image(image),
			})
			.collect(),
	}
}

fn tool_name(namespace: Option<String>, name: String) -> String {
	match namespace {
		Some(namespace) => format!("{namespace}.{name}"),
		None => name,
	}
}

pub(crate) fn value_text(value: serde_json::Value) -> String {
	match value {
		serde_json::Value::String(s) => s,
		value => value.to_string(),
	}
}

#[derive(Default)]
struct ProviderUsage {
	input_tokens: u64,
	total_tokens: u64,
	reasoning_tokens: Option<u64>,
	cache_creation_1h_input_tokens: Option<u64>,
	cache_creation_12h_input_tokens: Option<u64>,
	service_tier: Option<Strng>,
	usage_lines: Vec<crate::UsageLine>,
}

/// Keep what the provider reported when the response is translated to the client's format.
struct ProviderResponse<T> {
	response: T,
	usage: Option<ProviderUsage>,
	id: Option<Strng>,
	tool_calls: ToolCallSource,
	finish_reasons: Option<Vec<Strng>>,
}

enum ToolCallSource {
	Provider {
		tool_calls: Vec<crate::OutputMessagePart>,
		/// The client's finish reason, even when it received none of these calls.
		finish_reason: Option<Strng>,
	},
	ClientResponse,
}

impl<T: crate::types::ResponseType> crate::types::ResponseType for ProviderResponse<T> {
	fn to_llm_response(&self, log_content: crate::LogContentFields) -> crate::LLMResponse {
		let mut response = self.response.to_llm_response(log_content);
		if let Some(usage) = &self.usage {
			response.input_tokens = Some(usage.input_tokens);
			response.total_tokens = Some(usage.total_tokens);
			response.reasoning_tokens = usage.reasoning_tokens.or(response.reasoning_tokens);
			response.cache_creation_1h_input_tokens = usage
				.cache_creation_1h_input_tokens
				.or(response.cache_creation_1h_input_tokens);
			response.cache_creation_12h_input_tokens = usage
				.cache_creation_12h_input_tokens
				.or(response.cache_creation_12h_input_tokens);
			if usage.service_tier.is_some() {
				response.service_tier.clone_from(&usage.service_tier);
			}
			response.usage_lines.clone_from(&usage.usage_lines);
		}
		response.response_id = self.id.clone();
		response.finish_reasons = self.finish_reasons.clone();
		if log_content.tool_calls
			&& let ToolCallSource::Provider {
				tool_calls,
				finish_reason,
			} = &self.tool_calls
		{
			response.output_messages = (!tool_calls.is_empty()).then(|| {
				vec![crate::OutputMessage {
					role: agent_core::strng::literal!("assistant"),
					content: tool_calls.clone(),
					finish_reason: finish_reason.clone(),
				}]
			});
		}
		response
	}

	fn to_webhook_choices(&self) -> Vec<crate::webhook::ResponseChoice> {
		self.response.to_webhook_choices()
	}

	fn set_webhook_choices(
		&mut self,
		choices: Vec<crate::webhook::ResponseChoice>,
	) -> anyhow::Result<()> {
		self.response.set_webhook_choices(choices)
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		self.response.serialize()
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
		self.response.visit_text_mut(f)
	}

	fn log_client_tool_calls(&mut self) {
		self.tool_calls = ToolCallSource::ClientResponse;
	}
}

/// Older OpenAI chat models have no reasoning support and reject any reasoning effort.
pub(crate) fn supports_reasoning_effort(model: &str) -> bool {
	!["gpt-3.5", "gpt-4", "chatgpt-4o"]
		.iter()
		.any(|prefix| model.starts_with(prefix))
}

pub(crate) fn supports_prompt_cache_breakpoint(model: &str) -> bool {
	model
		.strip_prefix("gpt-")
		.and_then(|model| model.split('-').next())
		.and_then(|version| {
			let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
			Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
		})
		.is_some_and(|version| version >= (5, 6))
}

// OpenAI's Chat Completions refuses function tools beside reasoning for GPT-5 models after
// GPT-5.2, so those models get a `reasoning_effort` of `none`. Other models are left unchanged.
fn chat_completions_tools_require_no_reasoning(model: &str) -> bool {
	let supports_reasoning_with_tools = !model.starts_with("gpt-5")
		|| model == "gpt-5"
		|| model.starts_with("gpt-5-")
		|| model.starts_with("gpt-5.1")
		|| model.starts_with("gpt-5.2");
	!supports_reasoning_with_tools
}

/// Translate an OpenAI `tool_calls[].function.arguments` string into an Anthropic
/// `tool_use.input` value.
///
/// A tool call with no arguments is conventionally encoded as the empty string, which is not
/// valid JSON. Anthropic requires `tool_use.input` to be an object, so that becomes `{}`.
///
/// Everything else is parsed and passed through unchanged, including values that are malformed
/// or not an object (this would avoid changing silently the upstream response).
pub(crate) fn tool_arguments_to_input(arguments: &str) -> serde_json::Value {
	if arguments.is_empty() {
		return serde_json::json!({});
	}
	serde_json::from_str::<serde_json::Value>(arguments)
		.unwrap_or_else(|_| serde_json::Value::String(arguments.to_string()))
}

// Keep provider state in the client API's opaque reasoning field so long signatures do not alter
// public tool IDs. The embedded call ID preserves the association across parallel tool calls.
const GEMINI_THOUGHT_SIGNATURE_PREFIX: &str = "agentgateway.gemini.thought-signature.v1:";

/// Borrowed to encode, owned once decoded.
#[derive(serde::Serialize, serde::Deserialize)]
struct GeminiThoughtSignature<S = String> {
	call_id: S,
	signature: S,
}

impl<'a> GeminiThoughtSignature<&'a str> {
	fn encode(call_id: &'a str, signature: &'a str) -> String {
		let json = serde_json::to_string(&Self { call_id, signature })
			.expect("serializing two strings cannot fail");
		format!("{GEMINI_THOUGHT_SIGNATURE_PREFIX}{json}")
	}
}

impl GeminiThoughtSignature {
	fn decode(carrier: &str) -> Option<Self> {
		serde_json::from_str(carrier.strip_prefix(GEMINI_THOUGHT_SIGNATURE_PREFIX)?).ok()
	}
}

#[cfg(test)]
mod rerank_tests;

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::tool_arguments_to_input;

	#[test]
	fn thinking_budget_buckets() {
		use crate::types::messages::typed::ThinkingEffort::{High, Low, Max, Medium, Xhigh};
		for (budget, expected) in [
			(0, Low),
			(1024, Low),
			(2047, Low),
			(2048, Medium),
			(4095, Medium),
			(4096, High),
			(8191, High),
			(8192, Xhigh),
			(16383, Xhigh),
			(16384, Max),
			(u64::MAX, Max),
		] {
			assert_eq!(
				crate::types::anthropic_effort_for_thinking_budget(budget),
				expected,
				"budget {budget}"
			);
		}
	}

	#[test]
	fn empty_arguments_become_an_empty_object() {
		assert_eq!(tool_arguments_to_input(""), json!({}));
	}

	#[test]
	fn everything_else_passes_through() {
		// Valid JSON is forwarded as parsed, whatever shape it has.
		assert_eq!(tool_arguments_to_input("{}"), json!({}));
		assert_eq!(
			tool_arguments_to_input("{\"a\":1,\"b\":[2,null]}"),
			json!({"a": 1, "b": [2, null]})
		);
		assert_eq!(tool_arguments_to_input("[]"), json!([]));
		// Non-object JSON is forwarded as parsed; malformed JSON is kept verbatim as a string instead of being degraded to `{}`
		assert_eq!(tool_arguments_to_input("null"), json!(null));
		assert_eq!(tool_arguments_to_input("5"), json!(5));
		assert_eq!(
			tool_arguments_to_input("{\"location\": \"Par"),
			json!("{\"location\": \"Par")
		);
		assert_eq!(tool_arguments_to_input("  "), json!("  "));
	}

	#[rstest::rstest]
	#[case::cut_off("length", true, Some("max_tokens"))]
	#[case::call_dropped("tool_calls", true, Some("end_turn"))]
	#[case::logging_disabled("length", false, None)]
	fn tool_calls_are_logged_as_the_provider_sent_them(
		#[case] finish_reason: &str,
		#[case] tool_calls: bool,
		#[case] logged_finish_reason: Option<&str>,
	) {
		let provider = json!({
			"id": "chatcmpl-1",
			"object": "chat.completion",
			"created": 1,
			"model": "gpt-x",
			"choices": [{
				"index": 0,
				"message": {
					"role": "assistant",
					"content": null,
					"tool_calls": [{
						"id": "call_1",
						"type": "function",
						"function": {"name": "get_weather", "arguments": "{\"location\": \"Par"},
					}],
				},
				"finish_reason": finish_reason,
			}, {
				"index": 1,
				"message": {
					"role": "assistant",
					"content": null,
					"tool_calls": [{
						"id": "call_2",
						"type": "function",
						"function": {"name": "get_time", "arguments": "{}"},
					}],
				},
				"finish_reason": "tool_calls",
			}],
		});
		let bytes = bytes::Bytes::from(serde_json::to_vec(&provider).unwrap());
		let response = super::completions::from_messages::translate_response(&bytes, "gpt-x").unwrap();

		let logged = response.to_llm_response(crate::LogContentFields {
			completion: false,
			tool_calls,
		});

		let expected = logged_finish_reason.map(|finish_reason| {
			json!([{
				"role": "assistant",
				"content": [{
					"type": "tool_call",
					"id": "call_1",
					"name": "get_weather",
					"arguments": "{\"location\": \"Par",
				}],
				"finish_reason": finish_reason,
			}])
		});
		assert_eq!(
			logged
				.output_messages
				.map(|m| serde_json::to_value(m).unwrap()),
			expected
		);
	}
}
