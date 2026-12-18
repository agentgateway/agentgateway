//! Anthropic Messages: reads and writes requests and replies.

use serde_json::{Map, Value};

use crate::conversion::ir::{self, Speed};
use crate::types::messages::typed as messages;

mod decode;
mod parse;
mod read_stream;
mod render;
mod write;
mod write_stream;

pub use read_stream::StreamReader;
pub(in crate::conversion::ir) use render::write_effort;
pub use write::{ReplyOptions, write_stop_reason};
pub use write_stream::StreamWriter;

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

/// A source object that takes ownership of its fields; `json!` would copy them.
fn source_value<const N: usize>(kind: &str, fields: [(&str, String); N]) -> Value {
	let mut source = Map::with_capacity(N + 1);
	source.insert("type".to_string(), Value::String(kind.to_string()));
	for (key, value) in fields {
		source.insert(key.to_string(), Value::String(value));
	}
	Value::Object(source)
}

#[cfg(test)]
mod tests;
