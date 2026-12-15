use crate::AIError;
use crate::conversion::bedrock::BedrockToolNameMap;
use crate::conversion::ir::{self, Drops, ReadIntoIr, ReplyPart, ToolArguments, Usage};
use crate::types::bedrock;

/// What a Converse reply does not carry itself.
pub struct ReplyContext<'a> {
	/// Converse names no reply, so the caller picks an ID in the client's format.
	pub id: String,
	/// Converse does not echo the model.
	pub model: &'a str,
	/// Restores the client's tool names where the request had to rename them.
	pub tool_names: Option<&'a BedrockToolNameMap>,
	pub dropped: &'a mut Drops,
}

impl ReadIntoIr<ir::Reply> for bedrock::ConverseResponse {
	type Context<'a> = ReplyContext<'a>;
	type Error = AIError;

	/// Refuses a reply without a message.
	fn into_ir(self, ctx: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let ReplyContext {
			id,
			model,
			tool_names,
			dropped,
		} = ctx;
		let Self {
			output,
			stop_reason,
			usage,
			trace,
			..
		} = self;
		if let Some(guardrail) = trace.as_ref().and_then(|trace| trace.guardrail.as_ref()) {
			tracing::trace!("Bedrock guardrail trace: {guardrail:?}");
		}
		let Some(bedrock::ConverseOutput::Message(message)) = output else {
			return Err(AIError::IncompleteResponse);
		};

		let mut parts = Vec::with_capacity(message.content.len());
		for (index, block) in message.content.into_iter().enumerate() {
			parts.push(match block {
				bedrock::ContentBlock::Text(text) => ReplyPart::Text {
					text,
					citations: Vec::new(),
				},
				bedrock::ContentBlock::ReasoningContent(bedrock::ReasoningContentBlock::Structured {
					reasoning_text,
				}) => ReplyPart::Reasoning {
					text: reasoning_text.text,
					signature: reasoning_text.signature.unwrap_or_default(),
				},
				bedrock::ContentBlock::ReasoningContent(bedrock::ReasoningContentBlock::Simple {
					text,
				}) => ReplyPart::Reasoning {
					text,
					signature: String::new(),
				},
				bedrock::ContentBlock::ReasoningContent(bedrock::ReasoningContentBlock::Redacted {
					redacted_content,
				}) => ReplyPart::RedactedReasoning {
					data: redacted_content,
				},
				bedrock::ContentBlock::ToolUse(bedrock::ToolUseBlock {
					tool_use_id,
					name,
					input,
				}) => ReplyPart::ToolCall {
					id: tool_use_id,
					name: match tool_names {
						Some(tool_names) => tool_names.restore(&name),
						None => name,
					},
					arguments: ToolArguments(input.to_string()),
				},
				bedrock::ContentBlock::Image(bedrock::ImageBlock { format, source }) => ReplyPart::Image {
					media_type: format!("image/{format}"),
					data: source.bytes,
				},
				bedrock::ContentBlock::Document(_)
				| bedrock::ContentBlock::ToolResult(_)
				| bedrock::ContentBlock::CachePoint(_) => {
					dropped.unread(|| format!("output.message.content[{index}]"));
					continue;
				},
			});
		}

		Ok(ir::Reply {
			id,
			model: model.to_string(),
			parts,
			stop_reason: read_stop_reason(stop_reason),
			usage: usage.as_ref().map(Usage::from),
			speed: None,
			service_tier: None,
		})
	}
}

/// Converse does not say which stop sequence matched.
const fn read_stop_reason(reason: bedrock::StopReason) -> ir::StopReason {
	match reason {
		bedrock::StopReason::EndTurn => ir::StopReason::Completed,
		bedrock::StopReason::ToolUse => ir::StopReason::ToolUse,
		bedrock::StopReason::StopSequence => ir::StopReason::StopSequence(None),
		bedrock::StopReason::MaxTokens => ir::StopReason::Length,
		bedrock::StopReason::ModelContextWindowExceeded => ir::StopReason::ContextWindow,
		bedrock::StopReason::ContentFiltered | bedrock::StopReason::GuardrailIntervened => {
			ir::StopReason::ContentFilter
		},
	}
}

/// Converse counts cache reads and writes apart from `inputTokens`; the IR counts them in it.
impl From<&bedrock::TokenUsage> for ir::Usage {
	fn from(usage: &bedrock::TokenUsage) -> Self {
		let cache_read_tokens = usage.cache_read_input_tokens.map(|tokens| tokens as u64);
		let cache_write_tokens = usage.cache_write_input_tokens.map(|tokens| tokens as u64);
		Self {
			input_tokens: (usage.input_tokens as u64)
				.saturating_add(cache_read_tokens.unwrap_or_default())
				.saturating_add(cache_write_tokens.unwrap_or_default()),
			output_tokens: usage.output_tokens as u64,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens: None,
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}
