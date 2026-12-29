use serde_json::Value;

use crate::conversion::ir::{
	self, Drops, ProviderErrorKind, ReplyPart, Speed, StopReason, WriteFromIr, append_text,
};
use crate::types::completions::typed as completions;

impl WriteFromIr<ir::Reply> for completions::Response {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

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
			stop_details,
		} = reply;
		if stop_details.is_some() {
			writer.dropped.unsupported("stop_details");
		}
		let calls_tool = parts
			.iter()
			.any(|part| matches!(part, ReplyPart::ToolCall { .. }));
		let finish_reason = finish_reason(&stop_reason, calls_tool, writer.dropped);
		let message = writer.message(parts);

		Ok(Self {
			id,
			choices: vec![completions::ChatChoice {
				rest: Value::default(),
				index: 0,
				message,
				finish_reason,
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

impl From<ir::ProviderError> for async_openai::error::ApiError {
	fn from(error: ir::ProviderError) -> Self {
		let (r#type, code) = match error.kind {
			ProviderErrorKind::RateLimited => ("rate_limit_error".into(), Some("rate_limit_exceeded")),
			ProviderErrorKind::Overloaded => ("server_error".into(), Some("server_is_overloaded")),
			ProviderErrorKind::Billing => ("insufficient_quota".into(), Some("insufficient_quota")),
			ProviderErrorKind::Server => ("server_error".into(), None),
			ProviderErrorKind::Other(r#type) => (r#type, None),
		};
		Self {
			message: error.message,
			r#type: Some(r#type),
			param: None,
			code: code.map(str::to_string),
			misalignment: None,
		}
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
		let mut tool_calls = Vec::new();
		for part in parts {
			match part {
				ReplyPart::Text { text, citations } => {
					if !citations.is_empty() {
						self.dropped.unsupported("citations");
					}
					append_text(content.get_or_insert_default(), text);
				},
				ReplyPart::Refusal(text) => append_text(refusal.get_or_insert_default(), text),
				ReplyPart::Image { .. } => self.dropped.unsupported("image"),
				ReplyPart::Reasoning { text, signature } => {
					// Streams send reasoning blocks back to back, so a buffered reply does too.
					append_text(reasoning_content.get_or_insert_default(), text);
					signatures.push(signature);
				},
				ReplyPart::RedactedReasoning { .. } => self.dropped.unsupported("redacted_reasoning"),
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
					thought_signature,
				} => {
					let mut call = completions::MessageToolCall {
						id,
						function: completions::FunctionCall {
							name,
							arguments: arguments.into_text(),
						},
						extra_content: None,
					};
					if let Some(signature) = thought_signature {
						call.set_thought_signature(signature);
					}
					tool_calls.push(completions::MessageToolCalls::Function(call));
				},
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

		completions::ResponseMessage {
			content,
			refusal,
			tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
			reasoning_content,
			reasoning_signature,
			..completions::ResponseMessage::assistant()
		}
	}
}

/// A completed turn with a tool call has its own finish reason. Chat Completions has no place
/// for the stop sequence that matched or for running out of context. Output that failed schema
/// enforcement has no finish reason, as clients receive [`schema_enforcement_error`].
pub fn finish_reason(
	reason: &StopReason,
	calls_tool: bool,
	dropped: &mut Drops,
) -> Option<completions::FinishReason> {
	Some(match reason {
		StopReason::Completed if calls_tool => completions::FinishReason::ToolCalls,
		StopReason::Completed => completions::FinishReason::Stop,
		StopReason::StopSequence(sequence) => {
			if sequence.is_some() {
				dropped.unsupported("stop_sequence");
			}
			completions::FinishReason::Stop
		},
		StopReason::ToolUse => completions::FinishReason::ToolCalls,
		StopReason::Length | StopReason::ContextWindow => completions::FinishReason::Length,
		StopReason::ContentFilter => completions::FinishReason::ContentFilter,
		StopReason::SchemaEnforcementFailed => return None,
	})
}

pub fn schema_enforcement_error() -> async_openai::error::ApiError {
	async_openai::error::ApiError {
		message: "Model output did not match the requested schema".to_string(),
		r#type: Some("schema_enforcement_failed".to_string()),
		param: None,
		code: Some("schema_enforcement_failed".to_string()),
		misalignment: None,
	}
}
