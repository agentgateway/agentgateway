use agent_core::strng;
use serde::Deserialize;

use super::unsupported;
use crate::conversion::ir::{
	self, Citation, Drops, ReadIntoIr, ReplyPart, Speed, StopReason, ToolArguments, Usage,
};
use crate::types::responses::typed as responses;
use crate::{AIError, types};

impl ReadIntoIr<ir::Reply> for responses::Response {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// Refuses a failed or unfinished reply.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let mut reader = Reader { dropped };
		let (speed, service_tier) = read_service_tier(self.service_tier.as_ref());
		if self.error.is_some() {
			return unsupported("responses failed body cannot be represented by messages");
		}
		let stop_reason = match self.status {
			responses::Status::Completed => StopReason::Completed,
			responses::Status::Incomplete => match &self.incomplete_details {
				None => StopReason::Length,
				Some(details) => read_incomplete_reason(&details.reason)?,
			},
			responses::Status::Failed => {
				return unsupported("responses failed body cannot be represented by messages");
			},
			responses::Status::InProgress | responses::Status::Queued | responses::Status::Cancelled => {
				return unsupported("non-final responses body cannot be represented by messages");
			},
		};

		let parts = reader.read_parts(self.output)?;

		Ok(ir::Reply {
			id: self.id,
			model: self.model,
			parts,
			stop_reason,
			usage: self.usage.as_ref().map(Usage::from),
			speed,
			service_tier,
		})
	}
}

/// A faster tier is the speed the reply was served with; any other is its capacity tier.
fn read_service_tier(
	tier: Option<&responses::ServiceTierResponses>,
) -> (Option<Speed>, Option<String>) {
	let Some(tier) = tier else {
		return (None, None);
	};
	match super::read_speed(tier) {
		Some(speed) => (Some(speed), None),
		None => (
			None,
			types::serialize_str(tier).map(|tier| tier.to_string()),
		),
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	fn read_parts(&mut self, output: Vec<responses::OutputItem>) -> Result<Vec<ReplyPart>, AIError> {
		let mut parts = Vec::new();
		for (index, item) in output.into_iter().enumerate() {
			match item {
				responses::OutputItem::Message(message) => {
					if matches!(message.status, responses::OutputStatus::InProgress) {
						return unsupported("in-progress responses message cannot be represented by messages");
					}
					for (part_index, part) in message.content.into_iter().enumerate() {
						match part {
							responses::OutputMessageContent::OutputText(text) => {
								let path = || format!("output[{index}].content[{part_index}]");
								parts.push(ReplyPart::Text {
									citations: self.read_citations(text.annotations, path),
									text: text.text,
								});
							},
							responses::OutputMessageContent::Refusal(refusal) => {
								parts.push(ReplyPart::Refusal(refusal.refusal));
							},
						}
					}
				},
				responses::OutputItem::FunctionCall(call) => {
					if call.namespace.is_some() || call.caller.is_some() {
						return unsupported(
							"responses namespaced/caller function calls cannot be represented by messages",
						);
					}
					if matches!(call.status, Some(responses::OutputStatus::InProgress)) {
						return unsupported(
							"in-progress responses function call cannot be represented by messages",
						);
					}
					parts.push(ReplyPart::ToolCall {
						arguments: ToolArguments::from(call.arguments),
						id: call.call_id,
						name: call.name,
						thought_signature: None,
					});
				},
				// TODO: Carry reasoning summaries and encrypted reasoning, matching the request side.
				responses::OutputItem::Reasoning(_) => {
					self.dropped.unread(|| format!("output[{index}]"));
				},
				_ => return unsupported("responses output item cannot be represented by messages"),
			}
		}
		Ok(parts)
	}

	fn read_citations(
		&mut self,
		annotations: Vec<responses::Annotation>,
		path: impl Fn() -> String,
	) -> Vec<Citation> {
		let mut citations = Vec::new();
		for (index, annotation) in annotations.into_iter().enumerate() {
			match annotation {
				responses::Annotation::UrlCitation(citation) => {
					// async-openai keeps these fields private, so read them back through JSON.
					#[derive(Deserialize)]
					struct Fields {
						url: String,
						title: String,
					}
					let Fields { url, title } = serde_json::to_value(citation)
						.and_then(serde_json::from_value)
						.expect("a URL citation round-trips through JSON");
					citations.push(Citation { url, title });
				},
				_ => self
					.dropped
					.unread(|| format!("{}.annotations[{index}]", path())),
			}
		}
		citations
	}
}

/// Providers word incomplete reasons differently, so these match loosely.
pub fn read_incomplete_reason(reason: &str) -> Result<StopReason, AIError> {
	let reason = reason.to_ascii_lowercase();
	if reason == "content_filter" {
		Ok(StopReason::ContentFilter)
	} else if reason.contains("max") || reason.contains("token") {
		Ok(StopReason::Length)
	} else if reason.contains("context") {
		Ok(StopReason::ContextWindow)
	} else {
		Err(AIError::UnsupportedConversion(strng::format!(
			"responses incomplete reason {reason:?} cannot be represented by messages"
		)))
	}
}

/// Token usage, with cached tokens still counted in `input_tokens`. Responses always sends a
/// cached count, so zero says nothing and reads as unreported.
impl From<&responses::ResponseUsage> for ir::Usage {
	fn from(usage: &responses::ResponseUsage) -> Self {
		let reported = |tokens: u64| (tokens > 0).then_some(tokens);
		Self {
			input_tokens: u64::from(usage.input_tokens),
			output_tokens: u64::from(usage.output_tokens),
			cache_read_tokens: reported(u64::from(usage.input_tokens_details.cached_tokens)),
			cache_write_tokens: usage
				.input_tokens_details
				.cache_write_tokens
				.and_then(|tokens| u64::try_from(tokens).ok())
				.and_then(reported),
			reasoning_tokens: reported(u64::from(usage.output_tokens_details.reasoning_tokens)),
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}
