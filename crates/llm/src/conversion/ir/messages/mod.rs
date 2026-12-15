//! Anthropic Messages: reads and writes requests and replies.

use serde_json::{Value, json};

use crate::conversion::ir::{self, Speed};
use crate::types::messages::typed as messages;

pub mod decode;
pub mod parse;
pub mod render;
pub mod write;

impl From<messages::Tool> for ir::Tool {
	fn from(tool: messages::Tool) -> Self {
		match tool {
			messages::Tool::Custom(messages::CustomTool {
				name,
				description,
				input_schema,
				strict,
				cache_control,
			}) => Self::Function {
				name,
				description,
				parameters: Some(input_schema),
				strict,
				cache: cache_control.map(ir::CacheMark::from),
			},
			messages::Tool::Server(messages::ServerTool {
				tool_type,
				name,
				cache_control,
				extra,
			}) => Self::Server {
				kind: tool_type,
				name,
				cache: cache_control.map(ir::CacheMark::from),
				config: extra,
			},
		}
	}
}

impl From<messages::ContentTextBlock> for ir::TextPart {
	fn from(text: messages::ContentTextBlock) -> Self {
		let messages::ContentTextBlock {
			text,
			citations,
			cache_control,
		} = text;
		Self {
			text,
			citations,
			cache: cache_control.map(ir::CacheMark::from),
		}
	}
}

impl From<messages::SystemPrompt> for ir::Instructions {
	fn from(system: messages::SystemPrompt) -> Self {
		match system {
			messages::SystemPrompt::Text(text) => Self::Text(text),
			messages::SystemPrompt::Blocks(blocks) => Self::Parts(
				blocks
					.into_iter()
					.map(|block| match block {
						messages::SystemContentBlock::Text {
							text,
							cache_control,
						} => ir::TextPart {
							text,
							citations: None,
							cache: cache_control.map(ir::CacheMark::from),
						},
					})
					.collect(),
			),
		}
	}
}

impl From<messages::OutputFormat> for ir::OutputFormat {
	fn from(format: messages::OutputFormat) -> Self {
		match format {
			messages::OutputFormat::JsonSchema { schema } => Self::JsonSchema {
				name: None,
				description: None,
				schema,
				strict: None,
			},
		}
	}
}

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

impl From<messages::CacheControlEphemeral> for ir::CacheMark {
	fn from(cache: messages::CacheControlEphemeral) -> Self {
		match cache {
			messages::CacheControlEphemeral::Ephemeral { ttl } => Self { ttl },
		}
	}
}

/// Messages takes only a schema; any JSON object is a schema that allows any properties.
impl From<ir::OutputFormat> for messages::OutputFormat {
	fn from(format: ir::OutputFormat) -> Self {
		let schema = match format {
			ir::OutputFormat::JsonObject => json!({"type": "object", "additionalProperties": true}),
			ir::OutputFormat::JsonSchema { schema, .. } => schema,
		};
		Self::JsonSchema { schema }
	}
}

/// Messages counts cache reads and writes apart from `input_tokens`. Audio counts are not part
/// of Messages usage; the reply writer reports them beside it.
impl From<ir::Usage> for messages::Usage {
	fn from(usage: ir::Usage) -> Self {
		let ir::Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens: _,
			input_audio_tokens: _,
			output_audio_tokens: _,
		} = usage;
		Self {
			input_tokens: token_count(
				input_tokens
					.saturating_sub(cache_write_tokens.unwrap_or_default())
					.saturating_sub(cache_read_tokens.unwrap_or_default()),
			),
			output_tokens: token_count(output_tokens),
			cache_creation_input_tokens: cache_write_tokens.map(token_count),
			cache_read_input_tokens: cache_read_tokens.map(token_count),
			..Default::default()
		}
	}
}

fn write_citations(citations: Vec<ir::Citation>) -> Option<Value> {
	if citations.is_empty() {
		return None;
	}
	// A URL citation has no cited text or replay index; leave them empty rather than invent them.
	let citations = citations
		.into_iter()
		.map(|ir::Citation { url, title }| {
			json!({
				"type": "web_search_result_location",
				"url": url,
				"title": title,
				"cited_text": "",
				"encrypted_index": "",
			})
		})
		.collect();
	Some(Value::Array(citations))
}

/// Messages counts tokens as `usize`; a count past its range saturates.
fn token_count(tokens: u64) -> usize {
	usize::try_from(tokens).unwrap_or(usize::MAX)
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
