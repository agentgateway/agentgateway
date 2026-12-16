//! OpenAI Responses: writes requests and reads buffered replies.
//!
//! Responses request parsing and buffered reply rendering are pending.

use agent_core::strng;

use crate::AIError;
use crate::conversion::ir::Speed;
use crate::types::responses::typed as responses;

pub mod decode;
pub mod parse;
pub mod render;
pub mod write;

pub use decode::read_incomplete_reason;
pub use write::mark_incomplete;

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
