//! OpenAI Responses: reads and writes requests and replies.

use agent_core::strng;
use rand::RngExt;

use crate::AIError;
use crate::conversion::ir::Speed;
use crate::types::responses::typed as responses;

mod decode;
mod parse;
mod read_stream;
mod render;
mod write;
mod write_stream;

pub use read_stream::StreamReader;
pub use write::mark_incomplete;
pub use write_stream::StreamWriter;

/// Clients may omit `content` on replay, so `encrypted_content` carries the complete
/// signed or redacted Anthropic thinking blocks. Owned once decoded.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningCarrier<S = String> {
	Thinking { thinking: S, signature: S },
	RedactedThinking { data: S },
}

impl<S: serde::Serialize> ReasoningCarrier<S> {
	pub fn encode(self) -> String {
		serde_json::to_string(&[self]).expect("serializing strings cannot fail")
	}
}

impl ReasoningCarrier {
	pub fn decode(carrier: &str) -> Option<Vec<Self>> {
		serde_json::from_str(carrier).ok()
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

fn item_id(prefix: &str) -> String {
	format!("{prefix}_{:016x}", rand::rng().random::<u64>())
}

fn unsupported<T>(reason: &'static str) -> Result<T, AIError> {
	Err(AIError::UnsupportedConversion(strng::new(reason)))
}

#[cfg(test)]
mod tests;
