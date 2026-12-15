//! Google Gemini `generateContent`: writes requests and reads buffered replies.

use crate::conversion::ir;
use crate::types::generate_content::typed as generate_content;

pub mod schema;

pub mod decode;
pub mod render;

impl From<ir::ToolChoice> for generate_content::ToolConfig {
	fn from(choice: ir::ToolChoice) -> Self {
		let (mode, allowed_function_names) = match choice {
			ir::ToolChoice::Auto => ("AUTO", Vec::new()),
			ir::ToolChoice::Required => ("ANY", Vec::new()),
			ir::ToolChoice::None => ("NONE", Vec::new()),
			ir::ToolChoice::Tool(name) => ("ANY", vec![name]),
			ir::ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		};
		Self {
			function_calling_config: Some(generate_content::FunctionCallingConfig {
				mode: Some(mode.to_string()),
				allowed_function_names,
				rest: serde_json::Value::default(),
			}),
			rest: serde_json::Value::default(),
		}
	}
}

/// Gemini counts thoughts apart from the candidates; the IR counts them within the output.
impl From<&generate_content::UsageMetadata> for ir::Usage {
	fn from(metadata: &generate_content::UsageMetadata) -> Self {
		let (input_tokens, output_tokens, _) = metadata.counts();
		Self {
			input_tokens,
			output_tokens,
			cache_read_tokens: metadata.cached_content_token_count,
			cache_write_tokens: None,
			reasoning_tokens: metadata.thoughts_token_count,
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}

#[cfg(test)]
mod tests;
