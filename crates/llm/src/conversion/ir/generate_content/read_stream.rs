use agent_core::strng::{self, Strng};
use serde::Deserialize;

use super::decode::{CallIds, call_arguments, read_stop_reason, service_tier};
use crate::conversion::completions::{build_output_messages, finalize_streaming_tool_calls};
use crate::conversion::generate_content::join_tool_call_id;
use crate::conversion::ir::stream::{
	Ending, Event, Progress, ReadEvents, SseDecoder, Start, StreamState,
};
use crate::conversion::ir::{self, ProviderError, ProviderErrorKind, StopReason};
use crate::types::gemini::GoogleError;
use crate::types::generate_content::typed::{GenerateContentResponse, Part};
use crate::{LogBudget, StreamingUsageGuard};

/// Gemini can send usage and more output after a finish reason. Only EOF ends the reply.
pub struct StreamReader {
	fallback_id: String,
	requested_model: String,
	started: bool,
	initial_tier: Option<String>,
	reported_tier_change: bool,
	call_id_seed: String,
	next_tool_index: u32,
	/// Whether the client's call IDs carry the thought signature. If not, calls that share an ID
	/// get distinct ones.
	signed_call_ids: bool,
	call_ids: CallIds,
	logged_calls: Option<Vec<LoggedCall>>,
	/// The driver can yield between parts without buffering their serialized chunks.
	pending_parts: Option<std::iter::Enumerate<std::vec::IntoIter<Part>>>,
	pending_metadata: Option<EventMetadata>,
}

struct LoggedCall {
	tool_index: u32,
	client_call_id: String,
	name: String,
	arguments: String,
}

struct EventMetadata {
	response_id: Option<Strng>,
	model: Option<Strng>,
	finish_reasons: Vec<(usize, Strng)>,
	usage: Option<(ir::Usage, Option<Strng>)>,
}

impl StreamReader {
	pub fn new(
		fallback_id: String,
		requested_model: String,
		signed_call_ids: bool,
		log_tool_calls: bool,
	) -> Self {
		Self {
			fallback_id,
			requested_model,
			started: false,
			initial_tier: None,
			reported_tier_change: false,
			call_id_seed: String::new(),
			next_tool_index: 0,
			signed_call_ids,
			call_ids: CallIds::default(),
			logged_calls: log_tool_calls.then(Vec::new),
			pending_parts: None,
			pending_metadata: None,
		}
	}
}

impl ReadEvents for StreamReader {
	type Frames = SseDecoder;

	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError> {
		assert!(
			self.pending_parts.is_none(),
			"the driver reads queued parts before the next event"
		);
		if data == b"[DONE]" {
			return Ok(Progress::More);
		}
		let Ok(event) = serde_json::from_slice::<GenerateContentResponse>(data) else {
			state.drops.unread("event");
			return Ok(Progress::More);
		};
		if let Some(error) = event.rest.get("error") {
			return Err(match GoogleError::deserialize(error) {
				Ok(error) => error.into(),
				Err(_) => ProviderError {
					kind: ProviderErrorKind::Server,
					message: error.to_string(),
				},
			});
		}
		self.pending_metadata = Some(EventMetadata::from(&event));
		if let Some(metadata) = &event.usage_metadata {
			state.usage = Some(metadata.into());
		}
		if state.finished() {
			return Ok(Progress::More);
		}
		let tier = event.usage_metadata.as_ref().and_then(service_tier);
		if !std::mem::replace(&mut self.started, true) {
			let id = event
				.response_id
				.filter(|id| !id.is_empty())
				.unwrap_or_else(|| std::mem::take(&mut self.fallback_id));
			self.call_id_seed = super::call_id_seed(&id).into_owned();
			let model = event
				.model_version
				.unwrap_or_else(|| std::mem::take(&mut self.requested_model));
			emit(
				Event::Start(Start {
					id,
					model,
					speed: None,
					service_tier: tier.clone(),
				}),
				state,
			);
			self.initial_tier = tier;
		} else if tier.is_some()
			&& tier != self.initial_tier
			&& !std::mem::replace(&mut self.reported_tier_change, true)
		{
			state.drops.unread("usageMetadata.serviceTier");
		}

		let GenerateContentResponse {
			candidates,
			prompt_feedback,
			..
		} = event;
		let blocked = prompt_feedback.is_some_and(|feedback| feedback.block_reason.is_some());
		for position in 1..candidates.len() {
			state.drops.unread(|| format!("candidates[{position}]"));
		}
		let reason = match candidates.into_iter().next() {
			Some(candidate) => {
				self.pending_parts = candidate
					.content
					.map(|content| content.parts.into_iter().enumerate());
				self.read_queued(state, &mut emit);
				candidate
					.finish_reason
					.as_deref()
					.map(|reason| read_stop_reason(Some(reason)))
			},
			None if blocked => Some(StopReason::ContentFilter),
			None => None,
		};
		if let Some(reason) = reason {
			state.ending = Some(Ok(Ending {
				reason: Some(reason),
			}));
		}
		Ok(Progress::More)
	}

	fn read_queued(
		&mut self,
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> bool {
		if state.finished() {
			self.pending_parts = None;
		}
		let Some((index, part)) = self.pending_parts.as_mut().and_then(Iterator::next) else {
			self.pending_parts = None;
			return false;
		};
		self.read_part(index, part, state, &mut emit);
		true
	}

	/// The first chunk may use the requested model before Gemini reports the actual model.
	fn log_start(_start: &Start, _log: &StreamingUsageGuard) {}

	fn log_read(&mut self, log: &StreamingUsageGuard) {
		let Some(EventMetadata {
			response_id,
			model,
			finish_reasons,
			usage,
		}) = self.pending_metadata.take()
		else {
			return;
		};
		log.update(|r| {
			if r.response.provider_model.is_none()
				&& let Some(model) = &model
			{
				r.response.provider_model = Some(model.clone());
			}
			if let Some(id) = &response_id {
				r.response.response_id = Some(id.clone());
			}
			for (index, reason) in &finish_reasons {
				r.response.set_finish_reason(*index, reason.clone());
			}
			if let Some((usage, service_tier)) = &usage {
				r.response.input_tokens = Some(usage.input_tokens);
				r.response.output_tokens = Some(usage.output_tokens);
				r.response.total_tokens = usage.total_tokens;
				r.response.cached_input_tokens = usage.cache_read_tokens;
				r.response.reasoning_tokens = usage.reasoning_tokens;
				r.response.service_tier.clone_from(service_tier);
			}
		});
	}

	fn log_close(
		&mut self,
		log: &StreamingUsageGuard,
		logged: &LogBudget,
		mut client_finish_reason: Option<Strng>,
	) {
		let calls = self.logged_calls.take().into_iter().flatten().map(|call| {
			(
				call.tool_index,
				Some(call.client_call_id),
				Some(call.name),
				call.arguments,
			)
		});
		let mut calls = finalize_streaming_tool_calls(logged, calls);
		if calls.is_some() {
			log.update(|r| {
				build_output_messages(&mut r.response, calls.take(), client_finish_reason.take());
			});
		}
	}
}

impl StreamReader {
	fn read_part(
		&mut self,
		index: usize,
		part: Part,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		match part {
			Part::Text(text) => {
				// Only a call has a place to send its signature back.
				if text
					.thought_signature
					.is_some_and(|signature| !signature.is_empty())
				{
					state
						.drops
						.unread(|| format!("candidates[0].content.parts[{index}].thoughtSignature"));
				}
				match text.thought {
					_ if text.text.is_empty() => {},
					Some(true) => emit(Event::Reasoning(text.text.into()), state),
					_ => emit(Event::Text(text.text.into()), state),
				}
			},
			Part::FunctionCall(call) => {
				let tool_index = self.next_tool_index;
				self.next_tool_index += 1;
				let id = call.function_call.id;
				let id = if self.signed_call_ids {
					id.unwrap_or_else(|| format!("call_{}_{tool_index}", self.call_id_seed))
				} else {
					self.call_ids.take(id, &self.call_id_seed, tool_index)
				};
				let signature = call
					.thought_signature
					.filter(|signature| !signature.is_empty());
				let arguments = call_arguments(&call.function_call.args);
				let logged_call = self.logged_calls.is_some().then(|| {
					let id_signature = signature.as_deref().filter(|_| self.signed_call_ids);
					LoggedCall {
						tool_index,
						client_call_id: join_tool_call_id(id.clone(), id_signature),
						name: call.function_call.name.clone(),
						arguments: arguments.clone(),
					}
				});
				emit(
					Event::ToolDelta {
						index: tool_index,
						id: Some(id),
						name: Some(call.function_call.name),
						arguments: Some(arguments.into()),
						signature,
					},
					state,
				);
				// Gemini sends each call whole.
				emit(Event::ToolDone { index: tool_index }, state);
				if let Some(logged_calls) = &mut self.logged_calls
					&& let Some(call) = logged_call
					&& !state.discarded_event
					&& state.logged.admit(
						std::mem::size_of::<LoggedCall>()
							+ call.client_call_id.len()
							+ call.name.len()
							+ call.arguments.len(),
					) {
					logged_calls.push(call);
				}
			},
			_ => state
				.drops
				.unread(|| format!("candidates[0].content.parts[{index}]")),
		}
	}
}

impl From<&GenerateContentResponse> for EventMetadata {
	fn from(event: &GenerateContentResponse) -> Self {
		let finish_reasons = event
			.candidates
			.iter()
			.enumerate()
			.filter_map(|(position, candidate)| {
				let index = candidate.index.map_or(position, |index| index as usize);
				let reason = candidate.finish_reason.as_deref()?;
				(index < crate::MAX_FINISH_REASONS).then(|| (index, logged_field(reason)))
			})
			.collect();
		let usage = event.usage_metadata.as_ref().map(|metadata| {
			let tier = metadata
				.service_tier
				.as_deref()
				.or(metadata.traffic_type.as_deref())
				.map(logged_field);
			(metadata.into(), tier)
		});
		Self {
			response_id: event.response_id.as_deref().map(logged_field),
			model: event.model_version.as_deref().map(logged_field),
			finish_reasons,
			usage,
		}
	}
}

/// Provider metadata is retained separately from the completion and tool-call log budget.
fn logged_field(value: &str) -> Strng {
	const MAX_FIELD_BYTES: usize = 4 * 1024;
	if value.len() > MAX_FIELD_BYTES {
		crate::conversion::label_hash(value).into()
	} else {
		strng::new(value)
	}
}

impl From<GoogleError> for ProviderError {
	fn from(error: GoogleError) -> Self {
		let kind = match error.status.as_deref() {
			Some("RESOURCE_EXHAUSTED") => ProviderErrorKind::RateLimited,
			Some("UNAVAILABLE") => ProviderErrorKind::Overloaded,
			None | Some("INTERNAL" | "UNKNOWN" | "DEADLINE_EXCEEDED") => ProviderErrorKind::Server,
			Some(status) => ProviderErrorKind::Other(
				crate::conversion::gemini::google_error_type(Some(status)).to_string(),
			),
		};
		Self {
			kind,
			message: error.message,
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn emits_complete_call_with_signature_separate_from_id() {
		let mut reader = StreamReader::new("fallback".into(), "model".into(), true, false);
		let mut state = StreamState::default();
		let event = json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": [
			{"functionCall": {"name": "lookup", "args": {}}, "thoughtSignature": "sig"},
		]}}]});
		let mut events = Vec::new();
		reader
			.read(event.to_string().as_bytes(), &mut state, |event, _| {
				events.push(match event {
					Event::Start(_) => "start".to_string(),
					Event::ToolDelta {
						index,
						id,
						signature,
						..
					} => format!("call {index} id={id:?} signature={signature:?}"),
					Event::ToolDone { index } => format!("done {index}"),
					_ => "other".to_string(),
				});
			})
			.unwrap();
		assert_eq!(
			events,
			[
				"start",
				r#"call 0 id=Some("call_r1_0") signature=Some("sig")"#,
				"done 0"
			]
		);
	}
}
