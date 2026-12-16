use agent_core::strng;
use serde_json::Value;

use crate::AIError;
use crate::conversion::GeminiThoughtSignature;
use crate::conversion::ir::{self, Drops, ReadIntoIr, ReplyPart, Speed, ToolArguments, Usage};
use crate::types::completions::typed as completions;

impl ReadIntoIr<ir::Reply> for completions::Response {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// Converts a buffered Chat Completions reply to the IR.
	///
	/// The first choice becomes the reply. Additional choices are recorded as drops.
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
			stop_reason: read_stop_reason(choice.finish_reason, &choice.rest),
			speed,
			service_tier,
			usage: usage.as_ref().map(Usage::from),
		})
	}
}

fn read_stop_reason(reason: Option<completions::FinishReason>, rest: &Value) -> ir::StopReason {
	match reason {
		Some(completions::FinishReason::Length) => ir::StopReason::Length,
		Some(completions::FinishReason::ContentFilter) => ir::StopReason::ContentFilter,
		Some(completions::FinishReason::ToolCalls | completions::FinishReason::FunctionCall) | None => {
			ir::StopReason::Completed
		},
		Some(completions::FinishReason::Stop) => super::choice_stop_sequence(rest)
			.map_or(ir::StopReason::Completed, |sequence| {
				ir::StopReason::StopSequence(Some(sequence))
			}),
	}
}

/// A faster tier is the speed the reply was served with; any other is its capacity tier.
fn read_service_tier(tier: Option<completions::ServiceTier>) -> (Option<Speed>, Option<String>) {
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

		// Engines report reasoning beside the text; Messages puts it first. Reasoning whose text is
		// withheld keeps its signature, which the next turn must replay.
		let text = message.reasoning().unwrap_or_default().to_string();
		let signature = message.reasoning_signature.unwrap_or_default();
		if !text.is_empty() || !signature.is_empty() {
			parts.push(ReplyPart::Reasoning { text, signature });
		}
		if let Some(text) = message.content {
			parts.push(ReplyPart::Text {
				text,
				citations: Vec::new(),
			});
		}
		if let Some(refusal) = message.refusal.filter(|refusal| !refusal.is_empty()) {
			parts.push(ReplyPart::Refusal(refusal));
		}

		for (idx, call) in message.tool_calls.into_iter().flatten().enumerate() {
			let completions::MessageToolCalls::Function(call) = call else {
				self
					.dropped
					.unread(|| format!("choices[0].message.tool_calls[{idx}]"));
				continue;
			};
			// A Gemini thought signature rides in a reasoning part placed before its tool call.
			if let Some(signature) = call.thought_signature() {
				parts.push(ReplyPart::Reasoning {
					text: String::new(),
					signature: GeminiThoughtSignature::encode(&call.id, signature),
				});
			}
			parts.push(ReplyPart::ToolCall {
				arguments: ToolArguments::from(call.function.arguments),
				id: call.id,
				name: call.function.name,
			});
		}
		parts
	}
}
