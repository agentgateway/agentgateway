use agent_core::strng;
use serde_json::Value;

use crate::AIError;
use crate::conversion::ir::{self, Drops, ReadIntoIr, ReplyPart, Speed, ToolArguments, Usage};
use crate::types::completions::typed as completions;

impl ReadIntoIr<ir::Reply> for completions::Response {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// The IR holds one choice, so additional choices are recorded as drops.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let mut reader = Reader { dropped };
		let Self {
			id,
			choices,
			model,
			usage,
			service_tier,
			..
		} = self;

		let (speed, service_tier) = read_service_tier(service_tier);
		for index in 1..choices.len() {
			reader.dropped.unread(|| format!("choices[{index}]"));
		}
		let choice = choices
			.into_iter()
			.next()
			.ok_or_else(|| AIError::InvalidResponse(strng::literal!("chat response missing choices")))?;
		let parts = reader.read_parts(choice.message);

		Ok(ir::Reply {
			id,
			model,
			parts,
			stop_reason: read_stop_reason(
				choice.finish_reason,
				super::choice_stop_sequence(&choice.rest),
			),
			speed,
			service_tier,
			usage: usage.as_ref().map(Usage::from),
		})
	}
}

pub(super) fn read_stop_reason(
	reason: Option<completions::FinishReason>,
	stop_sequence: Option<String>,
) -> ir::StopReason {
	match reason {
		Some(completions::FinishReason::Length) => ir::StopReason::Length,
		Some(completions::FinishReason::ContentFilter) => ir::StopReason::ContentFilter,
		// TODO(mk): Keep the tool stop and let writers decide once they know which calls survived.
		Some(completions::FinishReason::ToolCalls | completions::FinishReason::FunctionCall) | None => {
			ir::StopReason::Completed
		},
		Some(completions::FinishReason::Stop) => stop_sequence
			.map_or(ir::StopReason::Completed, |sequence| {
				ir::StopReason::StopSequence(Some(sequence))
			}),
	}
}

impl From<completions::ChatCompletionError> for ir::ProviderError {
	fn from(error: completions::ChatCompletionError) -> Self {
		use ir::ProviderErrorKind;
		let code = error.code.as_ref().and_then(Value::as_str);
		let kind = match (error.r#type, code) {
			(_, Some("rate_limit_exceeded")) => ProviderErrorKind::RateLimited,
			(_, Some("server_is_overloaded")) => ProviderErrorKind::Overloaded,
			(_, Some("insufficient_quota")) => ProviderErrorKind::Billing,
			(None, _) => ProviderErrorKind::Server,
			(Some(r#type), _) => match r#type.as_str() {
				"rate_limit_error" => ProviderErrorKind::RateLimited,
				"insufficient_quota" => ProviderErrorKind::Billing,
				"server_error" => ProviderErrorKind::Server,
				_ => ProviderErrorKind::Other(r#type),
			},
		};
		Self {
			kind,
			message: error.message,
		}
	}
}

/// A faster tier is the speed the reply was served with; any other is its capacity tier.
pub(super) fn read_service_tier(
	tier: Option<completions::ServiceTier>,
) -> (Option<Speed>, Option<String>) {
	let Some(tier) = tier else {
		return (None, None);
	};
	match super::read_speed(&tier) {
		Some(speed) => (Some(speed), None),
		None => (None, Some(tier.into())),
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	fn read_parts(&mut self, message: completions::ResponseMessage) -> Vec<ReplyPart> {
		if message.audio.is_some() {
			self.dropped.unread("choices[0].message.audio");
		}

		#[expect(deprecated, reason = "report drops of the predecessor to tool_calls")]
		if message.function_call.is_some() {
			self.dropped.unread("choices[0].message.function_call");
		}

		let mut parts = Vec::new();

		// Replay requires the signature even when the engine withholds the reasoning text.
		let text = message.reasoning().unwrap_or_default().to_string();
		let signature = message.reasoning_signature.unwrap_or_default();
		if !text.is_empty() || !signature.is_empty() {
			parts.push(ReplyPart::Reasoning { text, signature });
		}
		if let Some(text) = message.content.filter(|text| !text.is_empty()) {
			parts.push(ReplyPart::Text {
				text,
				citations: Vec::new(),
			});
		}
		if let Some(refusal) = message.refusal.filter(|refusal| !refusal.is_empty()) {
			parts.push(ReplyPart::Refusal(refusal));
		}

		for (idx, call) in message.tool_calls.into_iter().flatten().enumerate() {
			let completions::MessageToolCalls::Function(mut call) = call else {
				self
					.dropped
					.unread(|| format!("choices[0].message.tool_calls[{idx}]"));
				continue;
			};
			parts.push(ReplyPart::ToolCall {
				thought_signature: call.take_thought_signature(),
				arguments: ToolArguments::from(call.function.arguments),
				id: call.id,
				name: call.function.name,
			});
		}
		parts
	}
}
