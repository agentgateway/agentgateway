use super::{ReasoningCarrier, item_id};
use crate::conversion::ir::{
	self, Drops, ReplyPart, Speed, StopReason, ToolCallSignatureCarrier, Usage, WriteFromIr,
};
use crate::types;
use crate::types::responses::typed as responses;

impl WriteFromIr<ir::Reply> for responses::Response {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

	/// An early stop marks only the final output item incomplete. Signed or redacted reasoning is
	/// whole, because the client can send it back as it is.
	fn from_ir(reply: ir::Reply, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer {
			dropped,
			output: Vec::new(),
			message: Vec::new(),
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
		for part in parts {
			writer.part(part);
		}
		writer.end_message();
		let builder = types::responses::ResponseBuilder::new(id, model);
		let mut response = builder.response(responses::Status::Completed, None, None, None);
		writer.set_status(&mut response, &stop_reason);
		response.usage = usage.map(|usage| writer.usage(usage));
		response.service_tier = writer.service_tier(speed, service_tier);
		response.output = writer.output;
		if !matches!(response.status, responses::Status::Completed)
			&& let Some(item) = response.output.last_mut()
			&& !matches!(
				item,
				responses::OutputItem::Reasoning(responses::ReasoningItem {
					encrypted_content: Some(_),
					..
				})
			) {
			mark_incomplete(item);
		}
		Ok(response)
	}
}

pub(super) fn schema_enforcement_error() -> responses::ResponseError {
	responses::ResponseError {
		code: responses::ResponseErrorCode::Other("schema_enforcement_failed".to_string()),
		message: "Model output did not match the requested schema".to_string(),
		misalignment: None,
		param: None,
		r#type: None,
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	output: Vec<responses::OutputItem>,
	message: Vec<responses::OutputMessageContent>,
}

impl Writer<'_> {
	fn part(&mut self, part: ReplyPart) {
		match part {
			ReplyPart::Text { text, citations } => {
				// A Responses citation needs the cited span, which the IR does not keep.
				if !citations.is_empty() {
					self.dropped.unsupported("citations");
				}
				self
					.message
					.push(responses::OutputMessageContent::OutputText(
						responses::OutputTextContent {
							annotations: Vec::new(),
							logprobs: None,
							text,
						},
					));
			},
			ReplyPart::Refusal(refusal) => self.message.push(responses::OutputMessageContent::Refusal(
				responses::RefusalContent { refusal },
			)),
			ReplyPart::Reasoning { text, signature } => {
				let encrypted_content = (!signature.is_empty()).then(|| {
					ReasoningCarrier::Thinking {
						thinking: text.as_str(),
						signature: signature.as_str(),
					}
					.encode()
				});
				if text.is_empty() && encrypted_content.is_none() {
					return;
				}
				self.reasoning(text, encrypted_content);
			},
			ReplyPart::RedactedReasoning { data } => {
				let encrypted_content = ReasoningCarrier::RedactedThinking { data }.encode();
				self.reasoning(String::new(), Some(encrypted_content));
			},
			ReplyPart::Image { .. } => self.dropped.unsupported("image"),
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
				thought_signature,
			} => {
				if let Some(signature) = thought_signature {
					let carrier = ToolCallSignatureCarrier::encode(&id, &signature);
					self.reasoning(String::new(), Some(carrier));
				}
				self.end_message();
				self.output.push(responses::OutputItem::FunctionCall(
					responses::FunctionToolCall {
						arguments: arguments.into_text(),
						call_id: id,
						name,
						caller: None,
						id: None,
						status: Some(responses::OutputStatus::Completed),
						namespace: None,
						r#async: None,
					},
				));
			},
		}
	}

	fn reasoning(&mut self, text: String, encrypted_content: Option<String>) {
		self.end_message();
		self
			.output
			.push(responses::OutputItem::Reasoning(responses::ReasoningItem {
				id: Some(item_id("rs")),
				summary: Vec::new(),
				content: (!text.is_empty()).then(|| {
					vec![responses::ReasoningItemContent::ReasoningText(
						responses::ReasoningTextContent { text },
					)]
				}),
				encrypted_content,
				status: Some(responses::OutputStatus::Completed),
			}));
	}

	fn end_message(&mut self) {
		if self.message.is_empty() {
			return;
		}
		self
			.output
			.push(responses::OutputItem::Message(responses::OutputMessage {
				id: item_id("msg"),
				role: responses::AssistantRole::Assistant,
				phase: None,
				content: std::mem::take(&mut self.message),
				status: responses::OutputStatus::Completed,
			}));
	}

	fn set_status(&mut self, response: &mut responses::Response, stop_reason: &StopReason) {
		match stop_reason {
			StopReason::Completed | StopReason::ToolUse | StopReason::StopSequence(None) => {},
			StopReason::StopSequence(Some(_)) => self.dropped.unsupported("stop_sequence"),
			StopReason::Length | StopReason::ContextWindow | StopReason::ContentFilter => {
				let reason = if stop_reason == &StopReason::ContentFilter {
					"content_filter"
				} else {
					"max_output_tokens"
				};
				response.status = responses::Status::Incomplete;
				response.incomplete_details = Some(responses::IncompleteDetails {
					reason: reason.to_string(),
				});
			},
			StopReason::SchemaEnforcementFailed => {
				response.status = responses::Status::Failed;
				response.error = Some(schema_enforcement_error());
			},
		}
	}

	fn usage(&mut self, usage: Usage) -> responses::ResponseUsage {
		if usage.input_audio_tokens.is_some() || usage.output_audio_tokens.is_some() {
			self.dropped.unsupported("usage audio tokens");
		}
		response_usage(&usage)
	}

	fn service_tier(
		&mut self,
		speed: Option<Speed>,
		service_tier: Option<String>,
	) -> Option<responses::ServiceTierResponses> {
		if let Some(speed) = speed {
			return Some(speed.into());
		}
		let tier = serde_json::from_value(serde_json::Value::String(service_tier?)).ok();
		if tier.is_none() {
			self.dropped.unsupported("service_tier");
		}
		tier
	}
}

/// The totals already include cached input and reasoning output.
pub(super) fn response_usage(usage: &Usage) -> responses::ResponseUsage {
	let Usage {
		input_tokens,
		output_tokens,
		cache_read_tokens,
		cache_write_tokens,
		reasoning_tokens,
		input_audio_tokens: _,
		output_audio_tokens: _,
		total_tokens,
	} = *usage;
	responses::ResponseUsage {
		input_tokens: token_count(input_tokens),
		input_tokens_details: responses::InputTokenDetails {
			cached_tokens: token_count(cache_read_tokens.unwrap_or_default()),
			cache_write_tokens: cache_write_tokens
				.map(|tokens| i64::try_from(tokens).unwrap_or(i64::MAX)),
			cache_write_tokens_details: None,
		},
		output_tokens: token_count(output_tokens),
		output_tokens_details: responses::OutputTokenDetails {
			reasoning_tokens: token_count(reasoning_tokens.unwrap_or_default()),
		},
		total_tokens: token_count(
			total_tokens.unwrap_or_else(|| input_tokens.saturating_add(output_tokens)),
		),
	}
}

pub fn mark_incomplete(item: &mut responses::OutputItem) {
	let incomplete = responses::OutputStatus::Incomplete;
	match item {
		responses::OutputItem::Message(message) => message.status = incomplete,
		responses::OutputItem::Reasoning(reasoning) => reasoning.status = Some(incomplete),
		responses::OutputItem::FunctionCall(call) => call.status = Some(incomplete),
		_ => unreachable!("the reply writer writes only messages, reasoning and function calls"),
	}
}

fn token_count(tokens: u64) -> u32 {
	u32::try_from(tokens).unwrap_or(u32::MAX)
}
