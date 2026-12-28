//! Google wire types the Gemini API has beyond `generateContent`: errors and decisions.

use serde::{Deserialize, Serialize};

/// Google's OpenAI-compatible shim (Gemini API and Vertex AI) return errors
/// following the standard Google Cloud error model, but consistently wrap
/// them in a JSON array when returned from the Vertex AI shim.
///
/// For the official Google Cloud error model, see:
/// https://cloud.google.com/apis/design/errors#http_mapping
///
/// For the observed non-standard array-wrapping behavior in the OpenAI shim, see:
/// https://github.com/openai/openai-node/issues/1734
#[derive(Debug, Deserialize, Serialize)]
pub struct GoogleErrorResponse {
	pub error: GoogleError,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GoogleError {
	/// The numeric HTTP status or a provider-specific string such as `safety`.
	pub code: serde_json::Value,
	/// The human-readable error message.
	pub message: String,
	/// The programmatic error status (e.g. "INVALID_ARGUMENT", "RESOURCE_EXHAUSTED").
	#[serde(default)]
	pub status: Option<String>,
}

/// Provider-only Google `/v1beta/decisions` wire types.
pub mod decisions {
	use indexmap::IndexMap;
	use serde::{Deserialize, Serialize};

	#[derive(Debug, Serialize)]
	pub struct Request {
		pub model: String,
		pub input: Input,
		pub questions: IndexMap<String, Question>,
	}

	#[derive(Debug, Serialize)]
	#[serde(untagged)]
	pub enum Input {
		Text(String),
		Content(Vec<Content>),
	}

	#[derive(Debug, Serialize)]
	#[serde(tag = "type", rename_all = "snake_case")]
	pub enum Content {
		Text {
			text: String,
		},
		Image {
			#[serde(flatten)]
			source: MediaSource,
			#[serde(skip_serializing_if = "Option::is_none")]
			resolution: Option<MediaResolution>,
		},
		Document {
			#[serde(flatten)]
			source: MediaSource,
			#[serde(skip_serializing_if = "Option::is_none")]
			resolution: Option<MediaResolution>,
		},
	}

	#[derive(Debug, Serialize)]
	#[serde(untagged)]
	pub enum MediaSource {
		Data { data: String, mime_type: String },
		Uri { uri: String },
	}

	#[derive(Debug, Serialize)]
	#[serde(rename_all = "snake_case")]
	pub enum MediaResolution {
		Low,
		High,
	}

	#[derive(Debug, Serialize)]
	#[serde(tag = "type", rename_all = "lowercase")]
	pub enum Question {
		Noul {
			instructions: String,
			#[serde(skip_serializing_if = "Option::is_none")]
			criteria: Option<NoulCriteria>,
		},
		Choice {
			instructions: String,
			criteria: IndexMap<String, String>,
		},
		Score {
			instructions: String,
			criteria: Vec<String>,
		},
	}

	#[derive(Debug, Serialize)]
	pub struct NoulCriteria {
		#[serde(skip_serializing_if = "Option::is_none")]
		pub true_description: Option<String>,
		#[serde(skip_serializing_if = "Option::is_none")]
		pub false_description: Option<String>,
	}

	#[derive(Debug, Deserialize)]
	pub struct Response {
		pub answers: IndexMap<String, Answer>,
		pub usage: Usage,
	}

	#[derive(Debug, Deserialize)]
	pub struct Usage {
		pub total_input_tokens: u32,
		pub total_output_tokens: u32,
	}

	#[derive(Debug, Deserialize)]
	#[serde(tag = "type", rename_all = "lowercase")]
	pub enum Answer {
		// Google's extra noul confidence is intentionally omitted from client responses.
		Noul {
			noul: f64,
		},
		Choice {
			choice: String,
			probabilities: IndexMap<String, f64>,
			// Gemini reports the top probability, unlike the TypeSafe/OpenAI confidence that is
			// calculated for clients. Kept for possible future use; not sent to clients.
			#[allow(dead_code)]
			confidence: Option<f64>,
		},
		Score {
			score: serde_json::Number,
			probabilities: IndexMap<String, f64>,
			// See Choice::confidence.
			#[allow(dead_code)]
			confidence: Option<f64>,
		},
	}
}
