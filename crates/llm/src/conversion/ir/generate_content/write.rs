use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use crate::conversion::ir::responses::ReasoningCarrier;
use crate::conversion::ir::{Drops, Reply, ReplyPart, StopReason, Usage, WriteFromIr};
use crate::types::generate_content::typed as generate_content;

impl WriteFromIr<Reply> for generate_content::GenerateContentResponse {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

	fn from_ir(reply: Reply, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
		let Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
			service_tier: _,
		} = reply;
		if speed.is_some() {
			dropped.unsupported("speed");
		}
		let refused = parts
			.iter()
			.any(|part| matches!(part, ReplyPart::Refusal(_)));
		let parts = parts
			.into_iter()
			.filter_map(|part| write_part(part, dropped))
			.collect();
		let finish_reason = match stop_reason {
			StopReason::Completed if refused => "SAFETY",
			StopReason::Completed | StopReason::StopSequence(_) | StopReason::ToolUse => "STOP",
			StopReason::Length | StopReason::ContextWindow => "MAX_TOKENS",
			StopReason::ContentFilter => "SAFETY",
		};
		Ok(Self {
			candidates: vec![generate_content::Candidate {
				content: Some(generate_content::Content {
					role: Some("model".to_string()),
					parts,
					rest: Value::default(),
				}),
				finish_reason: Some(finish_reason.to_string()),
				index: Some(0),
				rest: Value::default(),
			}],
			prompt_feedback: None,
			usage_metadata: usage.map(usage_metadata),
			response_id: Some(id),
			model_version: Some(model),
			rest: Value::default(),
		})
	}
}

/// Reasoning goes back as a thought, its signature carried for the next turn. A call whose
/// arguments are not an object is left out, since Gemini takes arguments only as one.
fn write_part(part: ReplyPart, dropped: &mut Drops) -> Option<generate_content::Part> {
	let thought = |text: String, carrier: Option<ReasoningCarrier>| {
		generate_content::Part::Text(generate_content::TextPart {
			text,
			thought: Some(true),
			thought_signature: carrier.map(encode_signature),
			rest: Value::default(),
		})
	};
	Some(match part {
		ReplyPart::Text { text, citations } => {
			if !citations.is_empty() {
				dropped.unsupported("citations");
			}
			if text.is_empty() {
				return None;
			}
			text_part(text)
		},
		ReplyPart::Refusal(text) => text_part(text),
		ReplyPart::Reasoning { text, signature } if signature.is_empty() => {
			if text.is_empty() {
				return None;
			}
			thought(text, None)
		},
		ReplyPart::Reasoning { text, signature } => thought(
			text.clone(),
			Some(ReasoningCarrier::Thinking {
				thinking: text,
				signature,
			}),
		),
		ReplyPart::RedactedReasoning { data } => thought(
			String::new(),
			Some(ReasoningCarrier::RedactedThinking { data }),
		),
		ReplyPart::Image { media_type, data } => {
			generate_content::Part::InlineData(generate_content::InlineDataPart {
				inline_data: generate_content::Blob {
					mime_type: media_type,
					data,
					rest: Value::default(),
				},
				rest: Value::default(),
			})
		},
		ReplyPart::ToolCall {
			id,
			name,
			arguments,
			thought_signature,
		} => {
			let Some(args) = arguments.to_object() else {
				dropped.unsupported("tool_call.arguments");
				return None;
			};
			generate_content::Part::FunctionCall(generate_content::FunctionCallPart {
				function_call: generate_content::FunctionCall {
					name,
					id: Some(id),
					args,
					rest: Value::default(),
				},
				thought: None,
				thought_signature,
				rest: Value::default(),
			})
		},
	})
}

fn text_part(text: String) -> generate_content::Part {
	generate_content::Part::Text(generate_content::TextPart {
		text,
		thought: None,
		thought_signature: None,
		rest: Value::default(),
	})
}

/// Gemini counts thoughts apart from the candidates; the IR counts them within the output.
fn usage_metadata(usage: Usage) -> generate_content::UsageMetadata {
	let reasoning = usage.reasoning_tokens.unwrap_or(0);
	generate_content::UsageMetadata {
		traffic_type: None,
		service_tier: None,
		prompt_token_count: Some(usage.input_tokens),
		candidates_token_count: Some(usage.output_tokens.saturating_sub(reasoning)),
		total_token_count: Some(
			usage
				.total_tokens
				.unwrap_or(usage.input_tokens.saturating_add(usage.output_tokens)),
		),
		cached_content_token_count: usage.cache_read_tokens,
		thoughts_token_count: usage.reasoning_tokens,
		rest: Value::default(),
	}
}

/// Reasoning from another provider travels to the client in a thought signature and back on the
/// next turn. Gemini clients treat a signature as base64 bytes, so the carrier is base64 too.
fn encode_signature(carrier: ReasoningCarrier) -> String {
	STANDARD.encode(carrier.encode())
}
