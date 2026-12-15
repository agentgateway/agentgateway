//! Wire DTOs for the Gemini Interactions API (`POST /v1beta/interactions`), buffered only.
//!
//! References:
//! - <https://aistudio.google.com/docs/interactions-overview>
//! - <https://aistudio.google.com/api-reference/interactions-api/create-interaction>
//!
//! Steps and content are tagged by `type`. A step or content part that does not match its typed
//! shape reads as `Unknown`, so one unexpected piece does not fail the whole reply.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateInteraction {
	pub model: String,
	pub input: Vec<Step>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub system_instruction: Option<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub tools: Vec<Tool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub generation_config: Option<GenerationConfig>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub response_format: Option<ResponseFormat>,
	/// Interactions are stored by default; translated requests carry their whole history, so the
	/// gateway turns storage off.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub store: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GenerationConfig {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_output_tokens: Option<u64>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub stop_sequences: Vec<String>,
	/// `auto`, `any`, `none` or `validated`, or an `allowed_tools` object.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub tool_choice: Option<Value>,
	/// `minimal`, `low`, `medium`, `high` or `xhigh`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub thinking_level: Option<String>,
	/// `auto` or `none`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub thinking_summaries: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
	Text {
		mime_type: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		schema: Option<Value>,
	},
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Tool {
	Function {
		name: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		description: Option<String>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		parameters: Option<Value>,
	},
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Step {
	Known(KnownStep),
	Unknown(Value),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KnownStep {
	UserInput {
		content: Vec<Content>,
	},
	ModelOutput {
		#[serde(default)]
		content: Vec<Content>,
	},
	Thought {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		signature: Option<String>,
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		summary: Vec<Content>,
	},
	FunctionCall {
		id: String,
		name: String,
		#[serde(default)]
		arguments: Value,
		/// Seen on streamed calls; replayed as received.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		signature: Option<String>,
	},
	FunctionResult {
		call_id: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		name: Option<String>,
		result: Vec<Content>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		is_error: Option<bool>,
	},
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Content {
	Known(KnownContent),
	Unknown(Value),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KnownContent {
	Text {
		text: String,
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		annotations: Vec<Annotation>,
	},
	Image(Media),
	Audio(Media),
	Video(Media),
	Document(Media),
}

/// Inline `data` or a `uri` the API reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Media {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub data: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub uri: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub mime_type: Option<String>,
	/// `low`, `medium`, `high` or `ultra_high`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Annotation {
	Known(KnownAnnotation),
	Other(Value),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KnownAnnotation {
	UrlCitation {
		url: String,
		#[serde(default)]
		title: Option<String>,
	},
}

// ---------- Reply ----------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Interaction {
	#[serde(default)]
	pub id: String,
	#[serde(default)]
	pub model: Option<String>,
	/// `completed`, `requires_action`, `incomplete`, `failed`, `cancelled`, `in_progress` or
	/// `requires_continuation`.
	#[serde(default)]
	pub status: Option<String>,
	#[serde(default)]
	pub steps: Vec<Step>,
	#[serde(default)]
	pub usage: Option<Usage>,
	#[serde(default)]
	pub service_tier: Option<String>,
	#[serde(default)]
	pub errors: Vec<InteractionError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct InteractionError {
	#[serde(default)]
	pub code: Option<String>,
	#[serde(default)]
	pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Usage {
	#[serde(default)]
	pub total_input_tokens: Option<u64>,
	/// Excludes thought tokens.
	#[serde(default)]
	pub total_output_tokens: Option<u64>,
	#[serde(default)]
	pub total_thought_tokens: Option<u64>,
	#[serde(default)]
	pub total_cached_tokens: Option<u64>,
	#[serde(default)]
	pub total_tool_use_tokens: Option<u64>,
	#[serde(default)]
	pub total_tokens: Option<u64>,
}
