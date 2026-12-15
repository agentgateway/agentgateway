//! Chat Completions: reads and writes requests and replies.
//!
//! Many providers implement this format, so the translation stays provider-neutral
//! and applies provider-specific behavior through explicit model capability checks.

use serde_json::Value;

use crate::conversion::ir::{self, Speed};
use crate::types::completions::typed as completions;

pub mod decode;
pub mod parse;
pub mod render;
pub mod write;

fn stop_reason(reason: Option<completions::FinishReason>, rest: &Value) -> ir::StopReason {
	match reason {
		Some(completions::FinishReason::Length) => ir::StopReason::Length,
		Some(completions::FinishReason::ContentFilter) => ir::StopReason::ContentFilter,
		Some(completions::FinishReason::ToolCalls | completions::FinishReason::FunctionCall) | None => {
			ir::StopReason::Completed
		},
		Some(completions::FinishReason::Stop) => choice_stop_sequence(rest)
			.map_or(ir::StopReason::Completed, |sequence| {
				ir::StopReason::StopSequence(Some(sequence))
			}),
	}
}

// vLLM reports `stop_reason`; SGLang reports `matched_stop`.
fn choice_stop_sequence(rest: &Value) -> Option<String> {
	["stop_reason", "matched_stop"]
		.into_iter()
		.filter_map(|field| rest.get(field).and_then(Value::as_str))
		.find(|sequence| !sequence.is_empty())
		.map(str::to_owned)
}

impl From<completions::RequestMessageContentPartText> for ir::TextPart {
	fn from(text: completions::RequestMessageContentPartText) -> Self {
		let completions::RequestMessageContentPartText {
			text,
			prompt_cache_breakpoint,
		} = text;
		Self {
			text,
			citations: None,
			cache: prompt_cache_breakpoint.map(ir::CacheMark::from),
		}
	}
}

impl From<completions::PromptCacheBreakpointParam> for ir::CacheMark {
	fn from(breakpoint: completions::PromptCacheBreakpointParam) -> Self {
		Self {
			ttl: breakpoint.ttl.map(|ttl| match serde_json::to_value(ttl) {
				Ok(Value::String(ttl)) => ttl,
				other => unreachable!("cache TTLs serialize as strings: {other:?}"),
			}),
		}
	}
}

impl From<async_openai::types::chat::ImageDetail> for ir::ImageDetail {
	fn from(detail: async_openai::types::chat::ImageDetail) -> Self {
		use async_openai::types::chat::ImageDetail;
		match detail {
			ImageDetail::Auto => Self::Auto,
			ImageDetail::Low => Self::Low,
			ImageDetail::High => Self::High,
			ImageDetail::Original => Self::Original,
		}
	}
}

impl From<ir::ImageDetail> for async_openai::types::chat::ImageDetail {
	fn from(detail: ir::ImageDetail) -> Self {
		match detail {
			ir::ImageDetail::Auto => Self::Auto,
			ir::ImageDetail::Low => Self::Low,
			ir::ImageDetail::High => Self::High,
			ir::ImageDetail::Original => Self::Original,
		}
	}
}

impl From<completions::ReasoningEffort> for ir::Effort {
	fn from(effort: completions::ReasoningEffort) -> Self {
		match effort {
			completions::ReasoningEffort::None => Self::None,
			completions::ReasoningEffort::Minimal => Self::Minimal,
			completions::ReasoningEffort::Low => Self::Low,
			completions::ReasoningEffort::Medium => Self::Medium,
			completions::ReasoningEffort::High => Self::High,
			completions::ReasoningEffort::Xhigh => Self::Xhigh,
			completions::ReasoningEffort::Max => Self::Max,
		}
	}
}

impl From<ir::OutputFormat> for completions::ResponseFormat {
	fn from(value: ir::OutputFormat) -> Self {
		match value {
			ir::OutputFormat::JsonObject => Self::JsonObject,
			ir::OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => Self::JsonSchema {
				json_schema: completions::ResponseFormatJsonSchema {
					description,
					name: name.unwrap_or_else(|| "structured_output".to_string()),
					schema,
					strict,
				},
			},
		}
	}
}

impl From<ir::ToolChoice> for completions::ToolChoiceOption {
	fn from(choice: ir::ToolChoice) -> Self {
		match choice {
			ir::ToolChoice::Auto => Self::Mode(completions::ToolChoiceOptions::Auto),
			ir::ToolChoice::Required => Self::Mode(completions::ToolChoiceOptions::Required),
			ir::ToolChoice::None => Self::Mode(completions::ToolChoiceOptions::None),
			ir::ToolChoice::Tool(name) => Self::Function(completions::NamedToolChoice {
				function: completions::FunctionName { name },
			}),
			ir::ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		}
	}
}

impl From<ir::Effort> for completions::ReasoningEffort {
	fn from(effort: ir::Effort) -> Self {
		match effort {
			ir::Effort::None => Self::None,
			ir::Effort::Minimal => Self::Minimal,
			ir::Effort::Low => Self::Low,
			ir::Effort::Medium => Self::Medium,
			ir::Effort::High => Self::High,
			ir::Effort::Xhigh => Self::Xhigh,
			ir::Effort::Max => Self::Max,
		}
	}
}

/// Token usage, with cached tokens still counted in `input_tokens`.
/// Engines report cache counts under OpenAI's or Anthropic's field names.
impl From<&completions::Usage> for ir::Usage {
	fn from(usage: &completions::Usage) -> Self {
		let prompt_details = usage.prompt_tokens_details.as_ref();
		let completion_details = usage.completion_tokens_details.as_ref();
		Self {
			input_tokens: u64::from(usage.prompt_tokens),
			input_audio_tokens: prompt_details.and_then(|d| d.audio_tokens),
			output_tokens: u64::from(usage.output_tokens()),
			reasoning_tokens: completion_details.and_then(|d| d.reasoning_tokens),
			output_audio_tokens: completion_details.and_then(|d| d.audio_tokens),
			cache_read_tokens: prompt_details
				.and_then(|d| d.cached_tokens)
				.or(usage.cache_read_input_tokens),
			cache_write_tokens: prompt_details
				.and_then(|d| d.cache_write_tokens)
				.or(usage.cache_creation_input_tokens),
		}
	}
}

/// Cache counts also go out under Anthropic's names, which some clients of this gateway read.
impl From<ir::Usage> for completions::Usage {
	fn from(usage: ir::Usage) -> Self {
		let ir::Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens,
			input_audio_tokens,
			output_audio_tokens,
		} = usage;
		let prompt_tokens_details =
			(cache_read_tokens.is_some() || cache_write_tokens.is_some() || input_audio_tokens.is_some())
				.then(|| completions::UsagePromptDetails {
					cached_tokens: cache_read_tokens,
					audio_tokens: input_audio_tokens,
					cache_write_tokens,
					..Default::default()
				});
		let completion_tokens_details = (reasoning_tokens.is_some() || output_audio_tokens.is_some())
			.then(|| completions::UsageCompletionDetails {
				reasoning_tokens,
				audio_tokens: output_audio_tokens,
				..Default::default()
			});
		Self {
			cache_creation_input_tokens: cache_write_tokens,
			cache_read_input_tokens: cache_read_tokens,
			completion_tokens: token_count(output_tokens),
			completion_tokens_details,
			prompt_tokens: token_count(input_tokens),
			prompt_tokens_details,
			total_tokens: token_count(input_tokens.saturating_add(output_tokens)),
		}
	}
}

/// Chat Completions counts tokens as `u32`; a count past its range saturates.
fn token_count(tokens: u64) -> u32 {
	u32::try_from(tokens).unwrap_or(u32::MAX)
}

impl From<Speed> for completions::ServiceTier {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast => Self::Priority,
			Speed::Ultrafast => Self::Ultrafast,
		}
	}
}

pub const fn read_speed(tier: &completions::ServiceTier) -> Option<Speed> {
	match tier {
		completions::ServiceTier::Priority | completions::ServiceTier::Fast => Some(Speed::Fast),
		completions::ServiceTier::Ultrafast => Some(Speed::Ultrafast),
		completions::ServiceTier::Auto
		| completions::ServiceTier::Default
		| completions::ServiceTier::Flex
		| completions::ServiceTier::Scale
		| completions::ServiceTier::Unknown(_) => None,
	}
}

#[cfg(test)]
mod tests;
