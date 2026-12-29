use std::collections::HashMap;

use super::{Speed, ToolArguments};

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
	pub stop_details: Option<serde_json::Value>,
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
		/// Gemini's signature for the call, which the next request must send back with it.
		thought_signature: Option<String>,
	},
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
	SchemaEnforcementFailed,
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
	/// `cache_write_tokens` by how long the cache keeps them, when the provider said.
	pub cache_write_lifetimes: Option<CacheWriteLifetimes>,
	pub input_audio_tokens: Option<u64>,
	pub output_audio_tokens: Option<u64>,
	/// The provider's total, which can count more than input plus output. `None` means their sum.
	pub total_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheWriteLifetimes {
	pub five_minutes: u64,
	pub one_hour: u64,
}

/// An error the provider sent in place of a reply, or partway through a streamed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
	pub kind: ProviderErrorKind,
	pub message: String,
}

/// The kinds of provider error that client formats tell apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderErrorKind {
	RateLimited,
	Overloaded,
	/// The account has no credit or quota left.
	Billing,
	Server,
	/// Any other error, under the type name the provider used.
	Other(String),
}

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

	pub fn record_tool_name(&mut self, provider: String, client: String) {
		self.tool_names.insert(provider, client);
	}

	/// Whether `provider` was recorded as a renamed tool name.
	pub fn has_tool_name(&self, provider: &str) -> bool {
		self.tool_names.contains_key(provider)
	}

	pub fn restore_tool_name<'a>(&'a self, name: &'a str) -> &'a str {
		self.tool_names.get(name).map_or(name, String::as_str)
	}
}
