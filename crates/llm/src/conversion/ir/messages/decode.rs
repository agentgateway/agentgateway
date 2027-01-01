use serde_json::Value;

use crate::conversion::ir::{
	self, Citation, Drops, ProviderErrorKind, ReadIntoIr, ReplyPart, StopReason, ToolArguments, Usage,
};
use crate::types::messages::typed as messages;

impl ReadIntoIr<ir::Reply> for messages::MessagesResponse {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

	/// Cross-format replies omit server tool blocks because the client never offered those tools.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let mut reader = Reader { dropped };
		let Self {
			id,
			content,
			model,
			stop_reason,
			stop_sequence,
			usage,
			input_audio_tokens,
			output_audio_tokens,
			..
		} = self;

		let parts = reader.read_parts(content);
		let stop_reason = read_stop_reason(stop_reason, stop_sequence);

		Ok(ir::Reply {
			id,
			model,
			parts,
			stop_reason,
			usage: Some(read_usage(&usage, input_audio_tokens, output_audio_tokens)),
			speed: super::read_served_speed(usage.speed.as_ref()),
			service_tier: usage.service_tier,
			stop_details: None,
		})
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	fn read_parts(&mut self, content: Vec<messages::ContentBlock>) -> Vec<ReplyPart> {
		let mut parts = Vec::with_capacity(content.len());
		for (index, block) in content.into_iter().enumerate() {
			let path = || format!("content[{index}]");
			parts.push(match block {
				messages::ContentBlock::Text(messages::ContentTextBlock {
					text, citations, ..
				}) => ReplyPart::Text {
					citations: self.read_citations(citations, path),
					text,
				},
				messages::ContentBlock::Thinking {
					thinking,
					signature,
				} => ReplyPart::Reasoning {
					text: thinking,
					signature,
				},
				messages::ContentBlock::RedactedThinking { data } => ReplyPart::RedactedReasoning { data },
				messages::ContentBlock::ToolUse {
					id, name, input, ..
				} => ReplyPart::ToolCall {
					id,
					name,
					arguments: ToolArguments::from(input.to_string()),
					thought_signature: None,
				},
				messages::ContentBlock::ServerToolUse { .. }
				| messages::ContentBlock::WebSearchToolResult { .. }
				| messages::ContentBlock::ToolResult { .. }
				| messages::ContentBlock::Image(_)
				| messages::ContentBlock::Document(_)
				| messages::ContentBlock::SearchResult(_)
				| messages::ContentBlock::Unknown => {
					self.dropped.unread(path);
					continue;
				},
			});
		}
		parts
	}

	/// Only web search citations name a page; other kinds point into the request's documents.
	fn read_citations(
		&mut self,
		citations: Option<Value>,
		path: impl Fn() -> String,
	) -> Vec<Citation> {
		let Some(Value::Array(citations)) = citations else {
			return Vec::new();
		};
		let mut out = Vec::new();
		for (index, citation) in citations.into_iter().enumerate() {
			match (
				citation.get("type").and_then(Value::as_str),
				citation.get("url").and_then(Value::as_str),
				citation.get("title").and_then(Value::as_str),
			) {
				(Some("web_search_result_location"), Some(url), Some(title)) => out.push(Citation {
					url: url.to_string(),
					title: title.to_string(),
				}),
				_ => self
					.dropped
					.unread(|| format!("{}.citations[{index}]", path())),
			}
		}
		out
	}
}

pub fn read_stop_reason(
	reason: Option<messages::StopReason>,
	stop_sequence: Option<String>,
) -> StopReason {
	match reason {
		// A server-tool pause also ends the turn because its tool blocks were dropped.
		None
		| Some(
			messages::StopReason::EndTurn
			| messages::StopReason::ToolUse
			| messages::StopReason::PauseTurn,
		) => StopReason::Completed,
		Some(messages::StopReason::StopSequence) => StopReason::StopSequence(stop_sequence),
		Some(messages::StopReason::MaxTokens) => StopReason::Length,
		Some(messages::StopReason::Refusal) => StopReason::ContentFilter,
		Some(messages::StopReason::ModelContextWindowExceeded) => StopReason::ContextWindow,
		Some(messages::StopReason::SchemaEnforcementFailed) => StopReason::SchemaEnforcementFailed,
	}
}

/// Messages counts cache reads and writes apart from `input_tokens`; the IR counts them in it.
/// A reply that ran several iterations, such as a compaction, is counted across all of them.
fn read_usage(
	usage: &messages::Usage,
	input_audio_tokens: Option<usize>,
	output_audio_tokens: Option<usize>,
) -> Usage {
	Usage {
		input_audio_tokens: input_audio_tokens.map(|tokens| tokens as u64),
		output_audio_tokens: output_audio_tokens.map(|tokens| tokens as u64),
		..usage.accounting().into()
	}
}

impl From<crate::types::messages::AccountingUsage> for Usage {
	fn from(accounting: crate::types::messages::AccountingUsage) -> Self {
		Self {
			input_tokens: accounting
				.input_tokens
				.saturating_add(accounting.cache_read_input_tokens.unwrap_or_default())
				.saturating_add(accounting.cache_creation_input_tokens.unwrap_or_default()),
			output_tokens: accounting.output_tokens,
			cache_read_tokens: accounting.cache_read_input_tokens,
			cache_write_tokens: accounting.cache_creation_input_tokens,
			cache_write_lifetimes: None,
			reasoning_tokens: None,
			input_audio_tokens: None,
			output_audio_tokens: None,
			total_tokens: None,
		}
	}
}

impl From<messages::MessagesError> for ir::ProviderError {
	fn from(error: messages::MessagesError) -> Self {
		let messages::MessagesError { r#type, message } = error;
		let kind = match r#type.as_str() {
			"rate_limit_error" => ProviderErrorKind::RateLimited,
			"overloaded_error" => ProviderErrorKind::Overloaded,
			"billing_error" => ProviderErrorKind::Billing,
			"api_error" => ProviderErrorKind::Server,
			_ => ProviderErrorKind::Other(r#type),
		};
		Self { kind, message }
	}
}
