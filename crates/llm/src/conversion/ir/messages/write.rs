use serde_json::Value;

use super::source_value;
use crate::conversion::ir::{
	self, Drops, ReplyPart, StopReason, ToolCallSignatureCarrier, WriteFromIr,
};
use crate::types::messages::typed as messages;

#[derive(Debug, Clone, Copy, Default)]
pub struct ReplyOptions {
	/// Retain tool calls whose inputs are non-object JSON or raw text.
	pub keep_unparsed_tool_input: bool,
}

impl WriteFromIr<ir::Reply> for messages::MessagesResponse {
	type Context<'a> = (ReplyOptions, &'a mut Drops);
	type Error = std::convert::Infallible;

	fn from_ir(reply: ir::Reply, (options, dropped): Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer {
			dropped,
			keep_unparsed_tool_input: options.keep_unparsed_tool_input,
		};
		let ir::Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
			service_tier,
			stop_details,
		} = reply;
		let refused = parts
			.iter()
			.any(|part| matches!(part, ReplyPart::Refusal(_)));
		let (content, calls_tool) = writer.content(parts);
		let (stop_reason, stop_sequence) = match stop_reason {
			StopReason::StopSequence(sequence) => (messages::StopReason::StopSequence, sequence),
			reason => (write_stop_reason(&reason, calls_tool, refused), None),
		};
		Ok(Self {
			content,
			stop_reason: Some(stop_reason),
			stop_sequence,
			stop_details,
			usage: messages::Usage {
				service_tier: service_tier.and_then(|tier| writer.service_tier(&tier)),
				speed: speed.map(messages::Speed::from),
				..usage.map_or_default(messages::Usage::from)
			},
			input_audio_tokens: usage.and_then(|usage| usage.input_audio_tokens.map(token_count)),
			output_audio_tokens: usage.and_then(|usage| usage.output_audio_tokens.map(token_count)),
			..Self::start(id, model)
		})
	}
}

impl From<ir::ProviderError> for messages::MessagesError {
	fn from(error: ir::ProviderError) -> Self {
		let r#type = match error.kind {
			ir::ProviderErrorKind::RateLimited => "rate_limit_error".to_string(),
			ir::ProviderErrorKind::Overloaded => "overloaded_error".to_string(),
			ir::ProviderErrorKind::Billing => "billing_error".to_string(),
			ir::ProviderErrorKind::Server => "api_error".to_string(),
			ir::ProviderErrorKind::Other(r#type) => r#type,
		};
		Self {
			r#type,
			message: error.message,
		}
	}
}

/// A completed turn with a tool call or refusal has its own stop reason.
pub const fn write_stop_reason(
	reason: &StopReason,
	calls_tool: bool,
	refused: bool,
) -> messages::StopReason {
	match reason {
		StopReason::Completed if calls_tool => messages::StopReason::ToolUse,
		StopReason::Completed if refused => messages::StopReason::Refusal,
		StopReason::Completed => messages::StopReason::EndTurn,
		StopReason::StopSequence(_) => messages::StopReason::StopSequence,
		StopReason::ToolUse => messages::StopReason::ToolUse,
		StopReason::Length => messages::StopReason::MaxTokens,
		StopReason::ContentFilter => messages::StopReason::Refusal,
		StopReason::ContextWindow => messages::StopReason::ModelContextWindowExceeded,
		StopReason::SchemaEnforcementFailed => messages::StopReason::SchemaEnforcementFailed,
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	keep_unparsed_tool_input: bool,
}

impl Writer<'_> {
	fn content(&mut self, parts: Vec<ReplyPart>) -> (Vec<messages::ContentBlock>, bool) {
		let mut content = Vec::with_capacity(parts.len());
		let mut calls_tool = false;
		for part in parts {
			let carrier = match &part {
				ReplyPart::ToolCall {
					id,
					thought_signature: Some(signature),
					..
				} => Some(ToolCallSignatureCarrier::encode(id, signature)),
				_ => None,
			};
			let Some(block) = self.content_block(part) else {
				continue;
			};
			// A client must not run a call whose arguments are cut off or malformed.
			calls_tool |=
				matches!(&block, messages::ContentBlock::ToolUse { input, .. } if input.is_object());
			// Carry the Gemini signature in a thinking block so the client can replay it.
			if let Some(signature) = carrier {
				content.push(messages::ContentBlock::Thinking {
					thinking: String::new(),
					signature,
				});
			}
			content.push(block);
		}
		(content, calls_tool)
	}

	/// Messages takes tool input only as an object, so a call with cut-off or non-object arguments
	/// is left out unless `keep_unparsed_tool_input` is set.
	fn content_block(&mut self, part: ReplyPart) -> Option<messages::ContentBlock> {
		let block = match part {
			// Messages refuses an empty text block when the client sends the turn back.
			ReplyPart::Text { text, .. } if text.is_empty() => return None,
			ReplyPart::Text { text, citations } => {
				messages::ContentBlock::Text(messages::ContentTextBlock {
					text,
					citations: write_citations(citations),
					cache_control: None,
				})
			},
			ReplyPart::Refusal(text) => messages::ContentBlock::text(text),
			ReplyPart::Reasoning { text, signature } => messages::ContentBlock::Thinking {
				thinking: text,
				signature,
			},
			ReplyPart::RedactedReasoning { data } => messages::ContentBlock::RedactedThinking { data },
			ReplyPart::Image { media_type, data } => {
				messages::ContentBlock::Image(messages::ContentImageBlock {
					source: source_value("base64", [("media_type", media_type), ("data", data)]),
					cache_control: None,
				})
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
				thought_signature: _,
			} => {
				let input = match arguments.to_object() {
					Some(input) => input,
					None if self.keep_unparsed_tool_input => arguments.to_json(),
					None => {
						// TODO(mk): Use the provider's tool-call path because call IDs can repeat.
						self.dropped.unsupported(|| format!("tool call {id}"));
						return None;
					},
				};
				messages::ContentBlock::ToolUse {
					input,
					id,
					name,
					cache_control: None,
				}
			},
		};
		Some(block)
	}

	/// Messages names only `standard`, `priority` and `batch`; `default` is OpenAI's `standard`.
	fn service_tier(&mut self, tier: &str) -> Option<String> {
		let tier = match tier {
			"standard" | "default" => "standard",
			"priority" => "priority",
			"batch" => "batch",
			_ => {
				self.dropped.unsupported("service_tier");
				return None;
			},
		};
		Some(tier.to_string())
	}
}

/// Messages counts cache reads and writes apart from `input_tokens`. Audio counts are not part
/// of Messages usage; the reply writer reports them beside it.
impl From<ir::Usage> for messages::Usage {
	fn from(usage: ir::Usage) -> Self {
		let ir::Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			cache_write_lifetimes,
			reasoning_tokens: _,
			input_audio_tokens: _,
			output_audio_tokens: _,
			total_tokens: _,
		} = usage;
		Self {
			input_tokens: token_count(
				input_tokens
					.saturating_sub(cache_write_tokens.unwrap_or_default())
					.saturating_sub(cache_read_tokens.unwrap_or_default()),
			),
			output_tokens: token_count(output_tokens),
			cache_creation_input_tokens: cache_write_tokens.map(token_count),
			cache_read_input_tokens: cache_read_tokens.map(token_count),
			cache_creation: cache_write_lifetimes.map(|written| messages::CacheCreation {
				ephemeral_5m_input_tokens: Some(token_count(written.five_minutes)),
				ephemeral_1h_input_tokens: Some(token_count(written.one_hour)),
			}),
			..Default::default()
		}
	}
}

fn write_citations(citations: Vec<ir::Citation>) -> Option<Value> {
	if citations.is_empty() {
		return None;
	}
	// A URL citation has no cited text or replay index; leave them empty rather than invent them.
	let citations = citations
		.into_iter()
		.map(|ir::Citation { url, title }| {
			ir::object([
				("type", "web_search_result_location".into()),
				("url", url.into()),
				("title", title.into()),
				("cited_text", "".into()),
				("encrypted_index", "".into()),
			])
		})
		.collect();
	Some(Value::Array(citations))
}

/// Messages counts tokens as `usize`; a count past its range saturates.
fn token_count(tokens: u64) -> usize {
	usize::try_from(tokens).unwrap_or(usize::MAX)
}
