use std::collections::HashSet;

use serde_json::json;

use super::{token_count, write_citations};
use crate::conversion::ir::{self, Drops, ReplyPart, StopReason, WriteFromIr};
use crate::conversion::{self, GeminiThoughtSignature};
use crate::types::messages::typed as messages;

/// How the reply is written where its callers differ.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReplyOptions {
	/// Send every tool call, passing input that is not an object as parsed JSON or a string,
	/// instead of leaving the call out.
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
		} = reply;
		let refused = parts
			.iter()
			.any(|part| matches!(part, ReplyPart::Refusal(_)));
		let mut content: Vec<_> = parts
			.into_iter()
			.filter_map(|part| writer.content_block(part))
			.collect();
		// A Gemini signature attests to its tool call, so it goes with a call left out.
		let calls: HashSet<String> = content
			.iter()
			.filter_map(|block| match block {
				messages::ContentBlock::ToolUse { id, .. } => Some(id.clone()),
				_ => None,
			})
			.collect();
		content.retain(|block| match block {
			messages::ContentBlock::Thinking { signature, .. } => {
				GeminiThoughtSignature::decode(signature)
					.is_none_or(|carrier| calls.contains(&carrier.call_id))
			},
			_ => true,
		});
		// Count only calls the client receives: a turn whose calls were all left out does not end in
		// `tool_use`.
		let calls_tool = content
			.iter()
			.any(|block| matches!(block, messages::ContentBlock::ToolUse { .. }));
		let (stop_reason, stop_sequence) = match stop_reason {
			StopReason::StopSequence(sequence) => (messages::StopReason::StopSequence, sequence),
			reason => (write_stop_reason(&reason, calls_tool, refused), None),
		};
		Ok(Self {
			content,
			stop_reason: Some(stop_reason),
			stop_sequence,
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
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	keep_unparsed_tool_input: bool,
}

impl Writer<'_> {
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
					source: json!({"type": "base64", "media_type": media_type, "data": data}),
					cache_control: None,
				})
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
			} if self.keep_unparsed_tool_input => messages::ContentBlock::ToolUse {
				input: conversion::tool_arguments_to_input(&arguments.0),
				id,
				name,
				cache_control: None,
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
			} => {
				let Some(input) = arguments.to_object() else {
					// TODO(mk): Record the provider's path, such as `choices[0].message.tool_calls[1]`,
					// as the reader did before; an id alone is ambiguous when ids repeat.
					self.dropped.unsupported(|| format!("tool call {id}"));
					return None;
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
}
