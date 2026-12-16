use std::collections::HashMap;

use serde_json::Value;

use super::Speed;

/// Information from request rendering needed to interpret the provider's reply.
#[derive(Clone, Debug, Default)]
pub struct ReplyPlan {
	/// Provider tool name to client tool name. Unchanged names need no entry.
	tool_names: HashMap<String, String>,
}

impl ReplyPlan {
	pub fn is_empty(&self) -> bool {
		self.tool_names.is_empty()
	}

	/// Records that the provider knows the client's tool `client` as `provider`.
	pub fn record_tool_name(&mut self, provider: String, client: String) {
		self.tool_names.insert(provider, client);
	}

	pub fn restore_tool_name<'a>(&'a self, name: &'a str) -> &'a str {
		self.tool_names.get(name).map_or(name, String::as_str)
	}
}

/// A finished, non-streamed model reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
	pub id: String,
	pub model: String,
	pub parts: Vec<ReplyPart>,
	pub stop_reason: StopReason,
	/// `None` when the provider reported no usage.
	pub usage: Option<Usage>,
	pub speed: Option<Speed>,
	/// The capacity tier the reply was served from.
	pub service_tier: Option<String>,
}

/// One piece of a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyPart {
	Text {
		text: String,
		citations: Vec<Citation>,
	},
	Refusal(String),
	/// Reasoning the model reported, with the signature a later turn must replay.
	Reasoning {
		text: String,
		signature: String,
	},
	/// Reasoning the provider encrypted, which a later turn must replay unchanged.
	RedactedReasoning {
		data: String,
	},
	Image {
		media_type: String,
		/// Base64-encoded bytes.
		data: String,
	},
	ToolCall {
		id: String,
		name: String,
		arguments: ToolArguments,
	},
}

/// Tool-call arguments as the provider sent them, which may be cut off by the token limit or not
/// JSON at all. Each writer takes the form its API allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArguments(String);

impl From<String> for ToolArguments {
	fn from(arguments: String) -> Self {
		Self(arguments)
	}
}

impl ToolArguments {
	pub fn as_str(&self) -> &str {
		&self.0
	}

	pub fn into_text(self) -> String {
		self.0
	}

	/// The arguments as an object; empty or `null` arguments mean no input.
	pub fn to_object(&self) -> Option<Value> {
		if self.0.trim().is_empty() {
			return Some(Value::Object(serde_json::Map::new()));
		}
		match serde_json::from_str::<Value>(&self.0).ok()? {
			Value::Null => Some(Value::Object(serde_json::Map::new())),
			input @ Value::Object(_) => Some(input),
			_ => None,
		}
	}
}

/// A web page the reply text cites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citation {
	pub url: String,
	pub title: String,
}

/// Why the model stopped. Unless the provider said it stopped for a tool call, tool-call and
/// refusal stops are left to the writer, which sees the parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
	Completed,
	/// The output matched a client stop sequence: this one, or one the provider did not name.
	StopSequence(Option<String>),
	/// The provider said the model stopped to call a tool, even if no call survived reading.
	ToolUse,
	/// The output reached a token limit.
	Length,
	ContentFilter,
	ContextWindow,
}

/// Token counts for one reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
	/// All input tokens, including those read from or written to the cache.
	pub input_tokens: u64,
	pub output_tokens: u64,
	/// Reasoning tokens, counted within `output_tokens`.
	pub reasoning_tokens: Option<u64>,
	/// `None` when the provider did not say, which is not the same as zero.
	pub cache_read_tokens: Option<u64>,
	pub cache_write_tokens: Option<u64>,
	pub input_audio_tokens: Option<u64>,
	pub output_audio_tokens: Option<u64>,
}
