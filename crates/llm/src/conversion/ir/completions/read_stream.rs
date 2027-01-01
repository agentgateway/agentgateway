use std::collections::HashMap;

use agent_core::strng::{self, Strng};
use serde_json::Value;

use super::decode::{read_service_tier, read_stop_reason};
use super::stop_sequence;
use crate::conversion::completions::{
	build_output_messages, finalize_streaming_tool_calls, record_completions_usage,
};
use crate::conversion::ir::stream::{
	Ending, Event, Progress, ReadEvents, SseDecoder, Start, StreamState,
};
use crate::conversion::ir::{ProviderError, ProviderErrorKind, StopReason};
use crate::types::completions::typed::{
	ChatCompletionErrorResponse, FinishReason, ServiceTier, StreamResponseDelta, Usage,
};
use crate::{LogBudget, StreamingUsageGuard};

/// The finish reason and usage can arrive in either order. Wait for both or for `[DONE]`.
/// Defer Copilot's `error` finish reason until usage, `[DONE]`, or EOF so usage can still be read.
pub struct StreamReader {
	started: bool,
	has_output: bool,
	pending_ending: Option<Ending>,
	logged_tools: Option<HashMap<u32, LoggedTool>>,
	has_usage: bool,
	unlogged_usage: Option<Usage>,
	/// The finish reason the provider last sent, with the index of its choice.
	finish_reason: Option<(u32, Strng)>,
	service_tier: Option<Strng>,
	/// Set once the tier was emitted or reported as dropped.
	tier_accounted_for: bool,
	unlogged_tier: bool,
	last_text: Option<TextKind>,
}

#[derive(Clone, Copy, PartialEq)]
enum TextKind {
	Content,
	Refusal,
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
			has_output: false,
			pending_ending: None,
			logged_tools: log_tool_calls.then(HashMap::new),
			has_usage: false,
			unlogged_usage: None,
			finish_reason: None,
			service_tier: None,
			tier_accounted_for: false,
			unlogged_tier: false,
			last_text: None,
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
		if data == b"[DONE]" {
			// Even an empty reply needs a start event before it can end.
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
				state.ending = Some(if let Some(ending) = self.pending_ending.take() {
					Ok(ending)
				} else if self.has_output {
					Ok(Ending {
						reason: Some(StopReason::Completed),
					})
				} else {
					Err(ProviderError {
						kind: ProviderErrorKind::Server,
						message: "could not read content or a finish reason from the upstream response"
							.to_string(),
					})
				});
			}
			return Ok(Progress::Done);
		}
		let Ok(chunk) = serde_json::from_slice::<Chunk>(data) else {
			if let Ok(failure) = serde_json::from_slice::<ChatCompletionErrorResponse>(data) {
				return Err(failure.error.into());
			}
			state.drops.unread("chunk");
			return Ok(Progress::More);
		};
		// Skip Azure's prompt-filter preamble when choosing reply metadata.
		let preamble = chunk.choices.first.is_none() && chunk.usage.is_none() && chunk.id.is_empty();
		if self.service_tier.is_none()
			&& let Some(tier) = &chunk.service_tier
		{
			self.service_tier = Some(strng::new(tier.as_str()));
			self.unlogged_tier = true;
		}
		if let Some(usage) = chunk.usage {
			state.usage = Some((&usage).into());
			self.has_usage = true;
			self.unlogged_usage = Some(usage);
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
		for position in 1..=chunk.choices.skipped {
			state.drops.unread(|| format!("choices[{position}]"));
		}
		let Some(choice) = chunk.choices.first else {
			return Ok(self.progress(state));
		};
		self.read_delta(&choice.delta, state, &mut emit);
		match choice.finish_reason {
			Some(ChunkFinishReason::Error) => {
				self.finish_reason = Some((choice.index, strng::literal!("error")));
				self.pending_ending = None;
				state.ending = Some(Err(ProviderError {
					kind: ProviderErrorKind::Server,
					message: "Upstream chat completion ended with finish_reason: error".to_string(),
				}));
			},
			Some(ChunkFinishReason::Standard(reason)) => {
				self.finish_reason = crate::types::serialize_str(&reason).map(|name| (choice.index, name));
				let reason = read_stop_reason(
					Some(reason),
					stop_sequence(choice.stop_reason.as_ref(), choice.matched_stop.as_ref()),
				);
				self.pending_ending = Some(Ending {
					reason: Some(reason),
				});
				state.ending = None;
			},
			Some(ChunkFinishReason::Other(reason)) => {
				self.finish_reason = Some((choice.index, strng::new(&reason)));
				self.pending_ending = Some(Ending {
					reason: Some(StopReason::Completed),
				});
				state.ending = None;
			},
			None => {},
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
			log.update(|r| r.response.service_tier.clone_from(&self.service_tier));
		}
		if let Some(usage) = self.unlogged_usage.take() {
			log.update(|r| record_completions_usage(&mut r.response, &usage));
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
		if !self.has_usage {
			return Progress::More;
		}
		if let Some(ending) = self.pending_ending.take() {
			state.ending = Some(Ok(ending));
		}
		if state.ending.is_some() {
			Progress::Ended
		} else {
			Progress::More
		}
	}

	fn read_delta(
		&mut self,
		delta: &StreamResponseDelta,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		let mut has_output = false;
		#[expect(deprecated, reason = "report drops of the predecessor to tool_calls")]
		if delta.function_call.is_some() {
			has_output = true;
			state.drops.unread("choices[0].delta.function_call");
		}
		let emit = &mut |event: Event<'_>, state: &mut StreamState| {
			has_output = true;
			emit(event, state);
		};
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
			self.end_other_text(TextKind::Content, state, emit);
			emit(Event::Text(text.into()), state);
		}
		if let Some(refusal) = delta
			.refusal
			.as_deref()
			.filter(|refusal| !refusal.is_empty())
		{
			self.end_other_text(TextKind::Refusal, state, emit);
			emit(Event::Refusal(refusal.into()), state);
		}
		for call in delta.tool_calls.iter().flatten() {
			// A buffer failure mid-chunk must also stop logging later calls.
			if state.finished() {
				break;
			}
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
		self.has_output |= has_output;
	}

	/// Content and refusal are separate parts, but Chat Completions does not mark where one ends.
	fn end_other_text(
		&mut self,
		kind: TextKind,
		state: &mut StreamState,
		emit: &mut impl FnMut(Event<'_>, &mut StreamState),
	) {
		if self
			.last_text
			.replace(kind)
			.is_some_and(|last| last != kind)
		{
			emit(Event::TextDone, state);
		}
	}
}

/// Omit unused fields so malformed metadata cannot invalidate a whole chunk.
#[derive(serde::Deserialize)]
struct Chunk {
	id: String,
	#[serde(default)]
	model: String,
	service_tier: Option<ServiceTier>,
	usage: Option<Usage>,
	choices: Choices,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChunkFinishReason {
	Error,
	#[serde(untagged)]
	Standard(FinishReason),
	/// Preserve unknown finish reasons for logging.
	#[serde(untagged)]
	Other(String),
}

/// Count skipped choices for drop reporting without parsing their deltas.
struct Choices {
	first: Option<Choice>,
	skipped: usize,
}

#[derive(serde::Deserialize)]
struct Choice {
	#[serde(default)]
	index: u32,
	#[serde(default)]
	delta: StreamResponseDelta,
	finish_reason: Option<ChunkFinishReason>,
	stop_reason: Option<Value>,
	matched_stop: Option<Value>,
}

impl<'de> serde::Deserialize<'de> for Choices {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct FirstChoice;

		impl<'de> serde::de::Visitor<'de> for FirstChoice {
			type Value = Choices;

			fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
				formatter.write_str("a list of choices")
			}

			fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Choices, A::Error> {
				let first = seq.next_element()?;
				let mut skipped = 0;
				while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
					skipped += 1;
				}
				Ok(Choices { first, skipped })
			}
		}

		deserializer.deserialize_seq(FirstChoice)
	}
}
