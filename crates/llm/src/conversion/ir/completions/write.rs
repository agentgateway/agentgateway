use std::collections::HashMap;

use serde_json::Value;

use crate::conversion::GeminiThoughtSignature;
use crate::conversion::ir::{self, Drops, ReplyPart, Speed, StopReason, WriteFromIr};
use crate::types::completions::typed as completions;

impl WriteFromIr<ir::Reply> for completions::Response {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

	/// Converts an IR reply to a buffered Chat Completions reply.
	///
	/// Emits one choice and joins text and reasoning into their respective message fields.
	fn from_ir(reply: ir::Reply, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer { dropped };
		let ir::Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
			service_tier,
		} = reply;
		let finish_reason = writer.finish_reason(&stop_reason, &parts);
		let message = writer.message(parts);

		Ok(Self {
			id,
			choices: vec![completions::ChatChoice {
				rest: Value::default(),
				index: 0,
				message,
				finish_reason: Some(finish_reason),
				logprobs: None,
			}],
			// The reply carries no creation time, so it is the time of translation.
			created: u32::try_from(chrono::Utc::now().timestamp()).unwrap_or(u32::MAX),
			model,
			service_tier: write_service_tier(speed, service_tier),
			system_fingerprint: None,
			object: "chat.completion".to_string(),
			usage: usage.map(completions::Usage::from),
		})
	}
}

pub fn write_service_tier(
	speed: Option<Speed>,
	service_tier: Option<String>,
) -> Option<completions::ServiceTier> {
	speed
		.map(completions::ServiceTier::from)
		.or_else(|| service_tier.map(completions::ServiceTier::from))
}

struct Writer<'a> {
	dropped: &'a mut Drops,
}

impl Writer<'_> {
	fn message(&mut self, parts: Vec<ReplyPart>) -> completions::ResponseMessage {
		let mut content: Option<String> = None;
		let mut refusal: Option<String> = None;
		let mut reasoning_content: Option<String> = None;
		let mut signatures = Vec::new();
		// Gemini thought signatures ride in reasoning parts and go back on their tool calls.
		let mut gemini_signatures = HashMap::new();
		let mut tool_calls = Vec::new();
		for part in parts {
			match part {
				ReplyPart::Text { text, citations } => {
					if !citations.is_empty() {
						self.dropped.unsupported("citations");
					}
					content.get_or_insert_default().push_str(&text);
				},
				ReplyPart::Refusal(text) => refusal.get_or_insert_default().push_str(&text),
				ReplyPart::Image { .. } => self.dropped.unsupported("image"),
				ReplyPart::Reasoning { text, signature } => {
					if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
						gemini_signatures.insert(carrier.call_id, carrier.signature);
						continue;
					}
					// Streams send reasoning blocks back to back, so a buffered reply does too.
					reasoning_content.get_or_insert_default().push_str(&text);
					signatures.push(signature);
				},
				ReplyPart::RedactedReasoning { .. } => self.dropped.unsupported("redacted_reasoning"),
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
				} => tool_calls.push(completions::MessageToolCall {
					id,
					function: completions::FunctionCall {
						name,
						arguments: arguments.into_text(),
					},
					extra_content: None,
				}),
			}
		}
		// A signature attests to one block, so it only survives a reply with exactly one.
		let reasoning_signature = match signatures.as_mut_slice() {
			[signature] if !signature.is_empty() => Some(std::mem::take(signature)),
			_ => {
				if signatures.iter().any(|signature| !signature.is_empty()) {
					self.dropped.unsupported("reasoning signature");
				}
				None
			},
		};
		let tool_calls: Vec<_> = tool_calls
			.into_iter()
			.map(|mut call| {
				if let Some(signature) = gemini_signatures.remove(&call.id) {
					call.set_thought_signature(signature);
				}
				completions::MessageToolCalls::Function(call)
			})
			.collect();
		if !gemini_signatures.is_empty() {
			self.dropped.unsupported("gemini thought signature");
		}

		completions::ResponseMessage {
			content,
			refusal,
			tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
			reasoning_content,
			reasoning_signature,
			..completions::ResponseMessage::assistant()
		}
	}

	/// A completed turn with a tool call has its own finish reason. Chat Completions has no place
	/// for the stop sequence that matched or for running out of context.
	fn finish_reason(
		&mut self,
		reason: &StopReason,
		parts: &[ReplyPart],
	) -> completions::FinishReason {
		match reason {
			StopReason::Completed
				if parts
					.iter()
					.any(|part| matches!(part, ReplyPart::ToolCall { .. })) =>
			{
				completions::FinishReason::ToolCalls
			},
			StopReason::Completed => completions::FinishReason::Stop,
			StopReason::StopSequence(sequence) => {
				if sequence.is_some() {
					self.dropped.unsupported("stop_sequence");
				}
				completions::FinishReason::Stop
			},
			StopReason::ToolUse => completions::FinishReason::ToolCalls,
			StopReason::Length | StopReason::ContextWindow => completions::FinishReason::Length,
			StopReason::ContentFilter => completions::FinishReason::ContentFilter,
		}
	}
}
