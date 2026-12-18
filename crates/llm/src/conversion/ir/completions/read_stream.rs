use std::collections::HashMap;

use agent_core::strng::{self, Strng};
use serde_json::Value;

use super::decode::{read_service_tier, read_stop_reason};
use crate::conversion::completions::{
	build_output_messages, finalize_streaming_tool_calls, record_completions_usage,
};
use crate::conversion::ir::stream::{Ending, Event, Progress, ReadEvents, Start, StreamState};
use crate::conversion::ir::{ProviderError, ProviderErrorKind, StopReason};
use crate::types::completions::typed::{
	ChatCompletionErrorResponse, FinishReason, StreamResponse, StreamResponseDelta, Usage,
};
use crate::{LogBudget, StreamingUsageGuard};

/// The finish reason and usage can arrive in either order. Wait for both or for `[DONE]`.
/// Defer Copilot's `error` finish reason until usage, `[DONE]`, or EOF so usage can still be read.
pub struct StreamReader {
	started: bool,
	pending_ending: Option<Ending>,
	logged_tools: Option<HashMap<u32, LoggedTool>>,
	usage: Option<Usage>,
	/// The finish reason the provider last sent, with the index of its choice.
	finish_reason: Option<(u32, Strng)>,
	service_tier: Option<Strng>,
	/// Set once the tier was emitted or reported as dropped.
	tier_accounted_for: bool,
	unlogged_usage: bool,
	unlogged_tier: bool,
}

#[derive(Default)]
struct LoggedTool {
	id: Option<String>,
	name: Option<String>,
	arguments: String,
}

impl StreamReader {
	pub fn new(log_tool_calls: bool) -> Self {
		Self {
			started: false,
			pending_ending: None,
			logged_tools: log_tool_calls.then(HashMap::new),
			usage: None,
			finish_reason: None,
			service_tier: None,
			tier_accounted_for: false,
			unlogged_usage: false,
			unlogged_tier: false,
		}
	}
}

impl ReadEvents for StreamReader {
	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		mut emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError> {
		if data == b"[DONE]" {
			// Messages requires a `message_start` even for an empty reply.
			if !std::mem::replace(&mut self.started, true) {
				emit(
					Event::Start(Start {
						id: String::new(),
						model: String::new(),
						speed: None,
						service_tier: None,
					}),
					state,
				);
			}
			if state.ending.is_none() {
				let ending = self
					.pending_ending
					.take()
					.unwrap_or(Ending { reason: None });
				state.ending = Some(Ok(ending));
			}
			return Ok(Progress::Done);
		}
		let (chunk, failed) = match serde_json::from_slice::<StreamResponse>(data) {
			Ok(chunk) => (chunk, false),
			Err(_) => match read_failed_chunk(data) {
				Some(chunk) => (chunk, true),
				None => {
					if let Ok(failure) = serde_json::from_slice::<ChatCompletionErrorResponse>(data) {
						return Err(failure.error.into());
					}
					state.drops.unread("chunk");
					return Ok(Progress::More);
				},
			},
		};
		// Skip Azure's prompt-filter preamble when choosing reply metadata.
		let preamble = chunk.choices.is_empty() && chunk.usage.is_none() && chunk.id.is_empty();
		if self.service_tier.is_none()
			&& let Some(tier) = &chunk.service_tier
		{
			self.service_tier = Some(strng::new(tier.as_str()));
			self.unlogged_tier = true;
		}
		if let Some(usage) = chunk.usage {
			state.usage = Some((&usage).into());
			self.usage = Some(usage);
			self.unlogged_usage = true;
		}
		if state.finished() {
			return Ok(Progress::More);
		}
		if matches!(state.ending, Some(Err(_))) {
			return Ok(self.progress(state));
		}
		// The tier goes out only with the reply's start.
		if self.started
			&& chunk.service_tier.is_some()
			&& !std::mem::replace(&mut self.tier_accounted_for, true)
		{
			state.drops.unread("service_tier");
		}
		if !self.started && !preamble {
			self.started = true;
			self.tier_accounted_for = chunk.service_tier.is_some();
			let (speed, service_tier) = read_service_tier(chunk.service_tier);
			emit(
				Event::Start(Start {
					id: chunk.id,
					model: chunk.model,
					speed,
					service_tier,
				}),
				state,
			);
		}
		for position in 1..chunk.choices.len() {
			state.drops.unread(|| format!("choices[{position}]"));
		}
		let Some(choice) = chunk.choices.into_iter().next() else {
			return Ok(self.progress(state));
		};
		self.read_delta(&choice.delta, state, &mut emit);
		if failed {
			self.finish_reason = Some((choice.index, strng::literal!("error")));
			self.pending_ending = None;
			state.ending = Some(Err(ProviderError {
				kind: ProviderErrorKind::Server,
				message: "Upstream chat completion ended with finish_reason: error".to_string(),
			}));
		} else if let Some(reason) = choice.finish_reason {
			self.finish_reason = crate::types::serialize_str(&reason).map(|name| (choice.index, name));
			let reason = match reason {
				FinishReason::ToolCalls | FinishReason::FunctionCall => StopReason::ToolUse,
				reason => read_stop_reason(Some(reason), &choice.rest),
			};
			self.pending_ending = Some(Ending {
				reason: Some(reason),
			});
			state.ending = None;
		}
		Ok(self.progress(state))
	}

	fn incomplete_is_error(&self) -> bool {
		false
	}

	fn log_start(start: &Start, log: &StreamingUsageGuard) {
		if start.id.is_empty() && start.model.is_empty() {
			return;
		}
		log.update(|r| {
			r.response.provider_model = Some(strng::new(&start.model));
			r.response.response_id = Some(strng::new(&start.id));
		});
	}

	fn log_read(&mut self, log: &StreamingUsageGuard) {
		if std::mem::take(&mut self.unlogged_tier) {
			log.update(|r| r.response.service_tier = self.service_tier.clone());
		}
		if std::mem::take(&mut self.unlogged_usage)
			&& let Some(usage) = &self.usage
		{
			log.update(|r| record_completions_usage(&mut r.response, usage));
		}
	}

	fn log_close(
		&mut self,
		log: &StreamingUsageGuard,
		logged: &LogBudget,
		mut ending: Option<Strng>,
	) {
		let calls = self.logged_tools.take().unwrap_or_default();
		let mut calls = finalize_streaming_tool_calls(
			logged,
			calls
				.into_iter()
				.map(|(index, tool)| (index, tool.id, tool.name, tool.arguments)),
		);
		log.update(|r| {
			if let Some((index, reason)) = &self.finish_reason {
				r.response
					.set_finish_reason(*index as usize, reason.clone());
			}
			if calls.is_some() {
				build_output_messages(&mut r.response, calls.take(), ending.take());
			}
		});
	}
}

impl StreamReader {
	fn progress(&mut self, state: &mut StreamState) -> Progress {
		if self.usage.is_none() {
			return Progress::More;
		}
		if let Some(ending) = self.pending_ending.take() {
			state.ending = Some(Ok(ending));
		}
		match state.ending.is_some() {
			true => Progress::Ended,
			false => Progress::More,
		}
	}

	fn read_delta(
		&mut self,
		delta: &StreamResponseDelta,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		if delta
			.refusal
			.as_deref()
			.is_some_and(|refusal| !refusal.is_empty())
		{
			state.drops.unread("choices[0].delta.refusal");
		}
		#[expect(deprecated, reason = "report drops of the predecessor to tool_calls")]
		if delta.function_call.is_some() {
			state.drops.unread("choices[0].delta.function_call");
		}
		if let Some(reasoning) = delta.reasoning() {
			emit(Event::Reasoning(reasoning.into()), state);
		}
		if let Some(signature) = delta
			.reasoning_signature
			.as_deref()
			.filter(|signature| !signature.is_empty())
		{
			emit(Event::Signature(signature.into()), state);
		}
		if let Some(text) = delta.content.as_deref().filter(|text| !text.is_empty()) {
			emit(Event::Text(text.into()), state);
		}
		for call in delta.tool_calls.iter().flatten() {
			let function = call.function.as_ref();
			let name = function.and_then(|f| f.name.as_ref());
			let arguments = function.and_then(|f| f.arguments.as_deref());
			if let Some(tools) = &mut self.logged_tools
				&& let Some(tool) = state.logged.entry(tools, call.index)
			{
				if let Some(id) = &call.id {
					state.logged.set(&mut tool.id, id);
				}
				if let Some(name) = name {
					state.logged.set(&mut tool.name, name);
				}
				state
					.logged
					.append(&mut tool.arguments, arguments.unwrap_or_default());
			}
			emit(
				Event::ToolDelta {
					index: call.index,
					id: call.id.clone(),
					name: name.cloned(),
					arguments: arguments.map(Into::into),
					signature: call.thought_signature().map(str::to_string),
				},
				state,
			);
		}
	}
}

// Strip Copilot's `error` finish reason so the shared decoder can read the rest of the chunk.
fn read_failed_chunk(data: &[u8]) -> Option<StreamResponse> {
	let mut chunk: Value = serde_json::from_slice(data).ok()?;
	let reason = chunk
		.get_mut("choices")?
		.get_mut(0)?
		.get_mut("finish_reason")?;
	if reason != "error" {
		return None;
	}
	*reason = Value::Null;
	serde_json::from_value(chunk).ok()
}
