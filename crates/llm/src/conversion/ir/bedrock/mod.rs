//! Amazon Bedrock Converse: writes requests and reads buffered replies.
//!
//! The request writer targets Anthropic models: their own fields go in
//! `additionalModelRequestFields`.

use crate::conversion::ir;
use crate::types::bedrock;

pub mod decode;
pub mod render;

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

#[cfg(test)]
mod tests;
