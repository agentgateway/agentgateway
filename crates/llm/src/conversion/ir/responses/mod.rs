//! OpenAI Responses: writes requests and reads buffered replies.
//!
//! Responses request parsing and buffered reply rendering are pending.

use agent_core::strng;

use crate::AIError;
use crate::conversion::ir::{self, Speed};
use crate::types::responses::typed as responses;

pub mod decode;
pub mod parse;
pub mod render;
pub mod write;

/// Clients may omit `content` on replay, so `encrypted_content` carries the complete
/// signed or redacted Anthropic thinking blocks.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningCarrier {
	Thinking { thinking: String, signature: String },
	RedactedThinking { data: String },
}

impl ReasoningCarrier {
	pub fn encode(self) -> String {
		serde_json::to_string(&[self]).expect("serializing strings cannot fail")
	}

	pub fn decode(carrier: &str) -> Option<Vec<Self>> {
		serde_json::from_str(carrier).ok()
	}
}

fn unsupported<T>(reason: &'static str) -> Result<T, AIError> {
	Err(AIError::UnsupportedConversion(strng::new(reason)))
}

fn enum_name(value: &impl serde::Serialize) -> String {
	match serde_json::to_value(value) {
		Ok(serde_json::Value::String(name)) => name,
		Ok(serde_json::Value::Object(mut object)) => match object.remove("type") {
			Some(serde_json::Value::String(name)) => name,
			other => unreachable!("tagged enum without a type: {other:?}"),
		},
		other => unreachable!("not a named enum value: {other:?}"),
	}
}

impl From<responses::PromptCacheBreakpointConfig> for ir::CacheMark {
	fn from(breakpoint: responses::PromptCacheBreakpointConfig) -> Self {
		Self {
			ttl: breakpoint.ttl.map(|ttl| enum_name(&ttl)),
		}
	}
}

impl From<ir::OutputFormat> for responses::TextResponseFormatConfiguration {
	fn from(value: ir::OutputFormat) -> Self {
		match value {
			ir::OutputFormat::JsonObject => Self::JsonObject,
			ir::OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => Self::JsonSchema(responses::ResponseFormatJsonSchema {
				description,
				name: name.unwrap_or_else(|| "structured_output".to_string()),
				schema,
				// Responses defaults to strict schemas, which reject optional properties.
				strict: Some(strict.unwrap_or(false)),
			}),
		}
	}
}

impl From<ir::ToolChoice> for responses::ToolChoiceParam {
	fn from(choice: ir::ToolChoice) -> Self {
		match choice {
			ir::ToolChoice::Auto => Self::Option(responses::ToolChoiceOptions::Auto),
			ir::ToolChoice::Required => Self::Option(responses::ToolChoiceOptions::Required),
			ir::ToolChoice::None => Self::Option(responses::ToolChoiceOptions::None),
			ir::ToolChoice::Tool(name) => Self::Function(responses::ToolChoiceFunction { name }),
			ir::ToolChoice::Custom(name) => Self::Custom(responses::ToolChoiceCustom { name }),
		}
	}
}

/// Token usage, with cached tokens still counted in `input_tokens`. Responses always sends a
/// cached count, so zero says nothing and reads as unreported.
impl From<&responses::ResponseUsage> for ir::Usage {
	fn from(usage: &responses::ResponseUsage) -> Self {
		let reported = |tokens: u64| (tokens > 0).then_some(tokens);
		Self {
			input_tokens: u64::from(usage.input_tokens),
			output_tokens: u64::from(usage.output_tokens),
			cache_read_tokens: reported(u64::from(usage.input_tokens_details.cached_tokens)),
			cache_write_tokens: usage
				.input_tokens_details
				.cache_write_tokens
				.and_then(|tokens| u64::try_from(tokens).ok())
				.and_then(reported),
			reasoning_tokens: reported(u64::from(usage.output_tokens_details.reasoning_tokens)),
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}

impl From<Speed> for responses::ServiceTierResponses {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast => Self::Priority,
			Speed::Ultrafast => Self::Ultrafast,
		}
	}
}

const fn read_speed(tier: &responses::ServiceTierResponses) -> Option<Speed> {
	match tier {
		responses::ServiceTierResponses::Priority | responses::ServiceTierResponses::Fast => {
			Some(Speed::Fast)
		},
		responses::ServiceTierResponses::Ultrafast => Some(Speed::Ultrafast),
		responses::ServiceTierResponses::Auto
		| responses::ServiceTierResponses::Default
		| responses::ServiceTierResponses::Flex
		| responses::ServiceTierResponses::Scale => None,
	}
}

#[cfg(test)]
mod tests;
