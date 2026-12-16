use serde_json::{Value, json};

use crate::conversion::GeminiThoughtSignature;
use crate::conversion::ir::{self, Drops, ReplyPart, StopReason, WriteFromIr};
use crate::types::messages::typed as messages;

/// How the reply is written where its callers differ.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReplyOptions {
	/// Send every tool call, passing input that is not an object as parsed JSON or a string,
	/// instead of leaving the call out.
	pub keep_unparsed_tool_input: bool,
}

impl WriteFromIr<ir::Reply> for messages::MessagesResponse {
	type Context<'a> = (ReplyOptions, &'a mut Drops);
	type Error = std::convert::Infallible;

	fn from_ir(reply: ir::Reply, (options, dropped): Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer {
			dropped,
			keep_unparsed_tool_input: options.keep_unparsed_tool_input,
		};
		let ir::Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
			service_tier,
		} = reply;
		let refused = parts
			.iter()
			.any(|part| matches!(part, ReplyPart::Refusal(_)));
		let (content, calls_tool) = writer.content(parts);
		let (stop_reason, stop_sequence) = match stop_reason {
			StopReason::StopSequence(sequence) => (messages::StopReason::StopSequence, sequence),
			reason => (write_stop_reason(&reason, calls_tool, refused), None),
		};
		Ok(Self {
			content,
			stop_reason: Some(stop_reason),
			stop_sequence,
			usage: messages::Usage {
				service_tier: service_tier.and_then(|tier| writer.service_tier(&tier)),
				speed: speed.map(messages::Speed::from),
				..usage.map_or_default(messages::Usage::from)
			},
			input_audio_tokens: usage.and_then(|usage| usage.input_audio_tokens.map(token_count)),
			output_audio_tokens: usage.and_then(|usage| usage.output_audio_tokens.map(token_count)),
			..Self::start(id, model)
		})
	}
}

/// A completed turn with a tool call or refusal has its own stop reason.
pub const fn write_stop_reason(
	reason: &StopReason,
	calls_tool: bool,
	refused: bool,
) -> messages::StopReason {
	match reason {
		StopReason::Completed if calls_tool => messages::StopReason::ToolUse,
		StopReason::Completed if refused => messages::StopReason::Refusal,
		StopReason::Completed => messages::StopReason::EndTurn,
		StopReason::StopSequence(_) => messages::StopReason::StopSequence,
		StopReason::ToolUse => messages::StopReason::ToolUse,
		StopReason::Length => messages::StopReason::MaxTokens,
		StopReason::ContentFilter => messages::StopReason::Refusal,
		StopReason::ContextWindow => messages::StopReason::ModelContextWindowExceeded,
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	keep_unparsed_tool_input: bool,
}

impl Writer<'_> {
	/// Returns the blocks the client receives and whether any of them is a tool call. Only
	/// delivered tool calls count when inferring the stop reason.
	fn content(&mut self, parts: Vec<ReplyPart>) -> (Vec<messages::ContentBlock>, bool) {
		let mut content = Vec::with_capacity(parts.len());
		let mut has_tool_calls = false;
		for part in parts {
			let carrier = match &part {
				ReplyPart::ToolCall {
					id,
					thought_signature: Some(signature),
					..
				} => Some(GeminiThoughtSignature::encode(id, signature)),
				_ => None,
			};
			let Some(block) = self.content_block(part) else {
				continue;
			};
			if matches!(block, messages::ContentBlock::ToolUse { .. }) {
				has_tool_calls = true;
				// A Gemini signature rides in a thinking block before its call, and only with a
				// call the client receives.
				if let Some(signature) = carrier {
					content.push(messages::ContentBlock::Thinking {
						thinking: String::new(),
						signature,
					});
				}
			}
			content.push(block);
		}
		(content, has_tool_calls)
	}

	/// Messages takes tool input only as an object, so a call with cut-off or non-object arguments
	/// is left out unless `keep_unparsed_tool_input` is set.
	fn content_block(&mut self, part: ReplyPart) -> Option<messages::ContentBlock> {
		let block = match part {
			// Messages refuses an empty text block when the client sends the turn back.
			ReplyPart::Text { text, .. } if text.is_empty() => return None,
			ReplyPart::Text { text, citations } => {
				messages::ContentBlock::Text(messages::ContentTextBlock {
					text,
					citations: write_citations(citations),
					cache_control: None,
				})
			},
			ReplyPart::Refusal(text) => messages::ContentBlock::text(text),
			ReplyPart::Reasoning { text, signature } => messages::ContentBlock::Thinking {
				thinking: text,
				signature,
			},
			ReplyPart::RedactedReasoning { data } => messages::ContentBlock::RedactedThinking { data },
			ReplyPart::Image { media_type, data } => {
				messages::ContentBlock::Image(messages::ContentImageBlock {
					source: json!({"type": "base64", "media_type": media_type, "data": data}),
					cache_control: None,
				})
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
				thought_signature: _,
			} if self.keep_unparsed_tool_input => messages::ContentBlock::ToolUse {
				input: arguments.to_json(),
				id,
				name,
				cache_control: None,
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
				thought_signature: _,
			} => {
				let Some(input) = arguments.to_object() else {
					// TODO(mk): Record the provider's path, such as `choices[0].message.tool_calls[1]`,
					// as the reader did before; an id alone is ambiguous when ids repeat.
					self.dropped.unsupported(|| format!("tool call {id}"));
					return None;
				};
				messages::ContentBlock::ToolUse {
					input,
					id,
					name,
					cache_control: None,
				}
			},
		};
		Some(block)
	}

	/// Messages names only `standard`, `priority` and `batch`; `default` is OpenAI's `standard`.
	fn service_tier(&mut self, tier: &str) -> Option<String> {
		let tier = match tier {
			"standard" | "default" => "standard",
			"priority" => "priority",
			"batch" => "batch",
			_ => {
				self.dropped.unsupported("service_tier");
				return None;
			},
		};
		Some(tier.to_string())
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
