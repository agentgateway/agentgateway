use crate::AIError;
use crate::conversion::ir::{self, Drops, ReadIntoIr, ReplyPart, ReplyPlan, ToolArguments, Usage};
use crate::types::bedrock;

/// What a Converse reply does not carry itself.
pub struct ReplyContext<'a> {
	/// Converse names no reply, so the caller picks an ID in the client's format.
	pub id: String,
	/// Converse does not echo the model.
	pub model: &'a str,
	pub plan: Option<&'a ReplyPlan>,
	pub dropped: &'a mut Drops,
}

impl ReadIntoIr<ir::Reply> for bedrock::ConverseResponse {
	type Context<'a> = ReplyContext<'a>;
	type Error = AIError;

	fn into_ir(self, ctx: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let ReplyContext {
			id,
			model,
			plan,
			dropped,
		} = ctx;
		let Self {
			output,
			stop_reason,
			usage,
			trace,
			additional_model_response_fields,
			..
		} = self;
		if let Some(guardrail) = trace.as_ref().and_then(|trace| trace.guardrail.as_ref()) {
			tracing::trace!("Bedrock guardrail trace: {guardrail:?}");
		}
		let Some(bedrock::ConverseOutput::Message(message)) = output else {
			return Err(AIError::IncompleteResponse);
		};

		let parts = read_parts(message.content, plan, dropped);

		Ok(ir::Reply {
			id,
			model: model.to_string(),
			parts,
			stop_reason: read_stop_reason(stop_reason),
			usage: usage.as_ref().map(Usage::from),
			speed: None,
			service_tier: None,
			stop_details: additional_model_response_fields
				.and_then(|mut fields| bedrock::take_stop_details(&mut fields)),
		})
	}
}

fn read_parts(
	content: Vec<bedrock::ContentBlock>,
	plan: Option<&ReplyPlan>,
	dropped: &mut Drops,
) -> Vec<ReplyPart> {
	let mut parts = Vec::with_capacity(content.len());
	for (index, block) in content.into_iter().enumerate() {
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
			bedrock::ContentBlock::ReasoningContent(bedrock::ReasoningContentBlock::Simple { text }) => {
				ReplyPart::Reasoning {
					text,
					signature: String::new(),
				}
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
				name: match plan {
					Some(plan) => plan.restore_tool_name(&name).to_owned(),
					None => name,
				},
				arguments: ToolArguments::from(input.to_string()),
				thought_signature: None,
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
	parts
}

/// Converse does not say which stop sequence matched.
pub(super) const fn read_stop_reason(reason: bedrock::StopReason) -> ir::StopReason {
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
			cache_write_lifetimes: (!usage.cache_details.is_empty()).then(|| {
				let written = |ttl| usage.cache_write_input_tokens_for(ttl).unwrap_or_default() as u64;
				ir::CacheWriteLifetimes {
					five_minutes: written("5m"),
					one_hour: written("1h"),
				}
			}),
			reasoning_tokens: None,
			input_audio_tokens: None,
			output_audio_tokens: None,
			total_tokens: Some(usage.total_tokens as u64),
		}
	}
}
