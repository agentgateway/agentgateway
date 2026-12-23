use agent_core::prelude::Strng;

pub mod bedrock;
pub mod completions;
pub mod copilot;
pub mod gemini;
pub mod generate_content;
pub(crate) mod ir;
pub mod messages;
pub mod namespace_tools;
pub mod openai_compat;
pub mod responses;
pub mod systemone;
pub mod vertex;

/// Bound the id or model name repeated on every translated chunk.
pub(crate) fn stream_label(value: String) -> String {
	const MAX_LEN: usize = 1024;
	if value.len() <= MAX_LEN {
		return value;
	}
	label_hash(&value)
}

fn label_hash(value: &str) -> String {
	let mut hasher = std::hash::DefaultHasher::new();
	std::hash::Hash::hash(value, &mut hasher);
	format!("{:016x}", std::hash::Hasher::finish(&hasher))
}

/// Estimate for a retained tool or reasoning item and its generated IDs, excluding payload strings.
/// Charging per item also bounds streams of empty calls.
pub(crate) const HELD_ITEM_BYTES: usize = 512;

/// Records when a stream's first token arrived, or the gap since the token before.
pub(crate) fn record_token(
	last_token_at: &mut Option<std::time::Instant>,
	response: &mut crate::LLMResponse,
) {
	let now = std::time::Instant::now();
	match last_token_at.replace(now) {
		None => response.first_token = Some(now),
		Some(previous) => response
			.inter_chunk_latencies
			.record(now.duration_since(previous)),
	}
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

	fn error_status(&self) -> Option<http::StatusCode> {
		self.response.error_status()
	}
}

/// A billed reply whose output is withheld: the client receives the error, while accounting,
/// guards and logs use the response.
struct RejectedReply<T> {
	response: T,
	status: http::StatusCode,
	error: async_openai::error::WrappedError,
}

impl<T: crate::types::ResponseType> crate::types::ResponseType for RejectedReply<T> {
	fn to_llm_response(&self, log_content: crate::LogContentFields) -> crate::LLMResponse {
		self.response.to_llm_response(log_content)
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
		serde_json::to_vec(&self.error)
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::types::ResponseText, &mut String)) {
		self.response.visit_text_mut(f)
	}

	fn error_status(&self) -> Option<http::StatusCode> {
		Some(self.status)
	}
}

#[cfg(test)]
mod rerank_tests;

#[cfg(test)]
mod tests {
	use serde_json::json;

	use crate::conversion::ir::ToolArguments;

	#[test]
	fn stream_label_preserves_1024_bytes() {
		let label = "é".repeat(512);
		assert_eq!(super::stream_label(label.clone()), label);
	}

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

	#[rstest::rstest]
	#[case::empty("", json!({}))]
	#[case::object("{\"a\":1,\"b\":[2,null]}", json!({"a": 1, "b": [2, null]}))]
	#[case::array("[]", json!([]))]
	#[case::null("null", json!(null))]
	#[case::number("5", json!(5))]
	#[case::cut_off("{\"location\": \"Par", json!("{\"location\": \"Par"))]
	#[case::whitespace("  ", json!("  "))]
	fn tool_arguments_as_json(#[case] arguments: &str, #[case] expected: serde_json::Value) {
		assert_eq!(
			ToolArguments::from(arguments.to_string()).to_json(),
			expected
		);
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
