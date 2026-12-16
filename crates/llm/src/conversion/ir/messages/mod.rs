//! Anthropic Messages: reads and writes requests and replies.

use crate::conversion::ir::{self, Speed};
use crate::types::messages::typed as messages;

mod decode;
mod parse;
mod render;
mod write;

pub(in crate::conversion::ir) use render::write_effort;
pub use write::{ReplyOptions, write_stop_reason};

impl From<messages::ThinkingEffort> for ir::Effort {
	fn from(effort: messages::ThinkingEffort) -> Self {
		match effort {
			messages::ThinkingEffort::Low => Self::Low,
			messages::ThinkingEffort::Medium => Self::Medium,
			messages::ThinkingEffort::High => Self::High,
			messages::ThinkingEffort::Xhigh => Self::Xhigh,
			messages::ThinkingEffort::Max => Self::Max,
		}
	}
}

/// Fast is the only Messages speed above standard, so ultrafast is sent as fast.
impl From<Speed> for messages::Speed {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast | Speed::Ultrafast => Self::Fast,
		}
	}
}

pub fn read_served_speed(speed: Option<&messages::Speed>) -> Option<Speed> {
	match speed? {
		messages::Speed::Fast => Some(Speed::Fast),
		messages::Speed::Standard | messages::Speed::Unknown(_) => None,
	}
}

#[cfg(test)]
mod tests;
