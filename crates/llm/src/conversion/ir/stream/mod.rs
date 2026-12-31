//! Translates a streamed reply one provider event at a time. A route starts one with `serve`.
//!
//! The writer consumes IR events before the next provider event is read, allowing deltas to
//! borrow from the provider frame. After client output ends, the reader can still collect
//! provider usage.

use std::borrow::{Borrow, Cow};
use std::time::Instant;

use agent_core::strng::Strng;
use bytes::{Bytes, BytesMut};

use super::{Drops, ProviderError, ProviderErrorKind, Speed, StopReason, Usage};
use crate::parse::transform::MAX_BATCH_BYTES;
use crate::{LogBudget, StreamingUsageGuard};

mod frames;
mod serve;
#[cfg(test)]
mod tests;

pub use frames::{EventStream, Framed, Frames};
pub use serve::serve;

pub use crate::parse::sse_decoder::SseDecoder;

pub enum Event<'a> {
	Start(Start),
	/// The tier that served the reply, when it was not known at the start or has changed.
	ServiceTier {
		speed: Option<Speed>,
		service_tier: Option<String>,
	},
	Text(Cow<'a, str>),
	/// `TextDone` also ends a refusal.
	Refusal(Cow<'a, str>),
	/// The provider finished the text it was sending. Text after this starts a new part.
	TextDone,
	Reasoning(Cow<'a, str>),
	/// The signature of the reasoning sent so far.
	Signature(Cow<'a, str>),
	/// The signature of a reasoning block that has no text, apart from any reasoning sent so far.
	SignatureOnly(Cow<'a, str>),
	/// The provider finished the reasoning it was sending. Reasoning after this starts a new block.
	ReasoningDone,
	/// Reasoning the provider withheld, as data the client sends back unchanged.
	RedactedReasoning(String),
	ToolDelta {
		index: u32,
		id: Option<String>,
		name: Option<String>,
		arguments: Option<Cow<'a, str>>,
		/// The call's thought signature, which Gemini needs back with the call.
		signature: Option<String>,
	},
	/// The provider finished the tool call at `index`. A later part of it starts it again.
	ToolDone {
		index: u32,
	},
}

/// The reply's ID and model, as the provider first names them.
pub struct Start {
	pub id: String,
	pub model: String,
	pub speed: Option<Speed>,
	pub service_tier: Option<String>,
}

/// Translates provider events and logs provider-specific metadata.
pub trait ReadEvents {
	/// How the provider frames its events.
	type Frames: Frames;

	/// Emit events while their deltas can still borrow from `frame`.
	fn read(
		&mut self,
		frame: &<Self::Frames as Frames>::Frame,
		state: &mut StreamState,
		emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError>;

	/// Emits one more part of the current provider event before the driver reads the next.
	fn read_queued(
		&mut self,
		_state: &mut StreamState,
		_emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> bool {
		false
	}

	/// Bytes held across events, such as reasoning the provider sends in fragments. Together with what
	/// the writer holds, past the event size limit, the reply fails.
	fn held_bytes(&self) -> usize {
		0
	}

	/// Release buffered content when client output ends while the reader can still collect usage.
	fn discard_held(&mut self) {}

	/// Whether EOF without a reply ending should emit a client error.
	fn incomplete_is_error(&self) -> bool {
		true
	}

	fn log_start(start: &Start, log: &StreamingUsageGuard);

	/// Flush pending log updates after each provider event.
	fn log_read(&mut self, log: &StreamingUsageGuard);

	/// Finalize the log once, including on client disconnect. `ending` is how the client was told the
	/// reply ended, as `WriteEvents::ending_name` gives it.
	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget, ending: Option<Strng>);
}

pub enum Progress {
	More,
	/// End the client's reply with `StreamState::ending`, and read on for usage.
	Ended,
	/// The provider's last event.
	Done,
}

pub struct Ending {
	/// `None` means the reader saw the reply end but couldn't determine why.
	pub reason: Option<StopReason>,
}

pub trait WriteEvents {
	/// Returns whether the event emitted model output that should count toward token timing. What
	/// the client format cannot express goes in `drops`.
	fn write(&mut self, event: Event<'_>, drops: &mut Drops) -> bool;

	/// `ending` is absent after EOF without a provider reply ending. What the client format cannot
	/// express goes in `drops`.
	fn finish(&mut self, ending: Option<Ending>, usage: Option<Usage>, drops: &mut Drops);

	fn fail(&mut self, error: ProviderError, usage: Option<Usage>);

	fn fail_too_large(&mut self) {
		self.fail(invalid(crate::AIError::ResponseTooLarge.to_string()), None);
	}

	/// Whether the client has had any output.
	fn started(&self) -> bool;

	/// How the client was told the reply ended, in its format's words, for the log. `None` until it
	/// was told.
	fn ending_name(&self) -> Option<Strng>;

	/// Bytes held across events, such as a tool call waiting for its name. Past the event size limit,
	/// the reply fails.
	fn held_bytes(&self) -> usize {
		0
	}

	/// Writes the next queued event, and returns false once none is left. Queued events go out between
	/// batches, so closing events that each repeat the whole reply are not all held at once.
	fn write_queued(&mut self) -> bool {
		false
	}

	/// Whether events are queued, which `fail_too_large` discards.
	fn has_queued(&self) -> bool {
		false
	}

	fn output(&mut self) -> &mut BytesMut;
}

#[derive(Default)]
pub struct StreamState {
	/// The provider's latest totals, which the writer sends with the reply's ending.
	pub usage: Option<Usage>,
	/// How the provider said the reply ended, or that it failed. A provider can say so before its
	/// last event.
	pub ending: Option<Result<Ending, ProviderError>>,
	/// Text and tool calls share the same logging budget.
	pub logged: LogBudget,
	/// What the reader and writer left out, until the reply is logged.
	pub drops: Drops,
	/// The reply outgrew the buffer limit before its last event reached the client.
	pub discarded_event: bool,
	phase: Phase,
}

impl StreamState {
	pub fn finished(&self) -> bool {
		self.phase != Phase::Streaming
	}
}

struct Translation<R: ReadEvents, W> {
	frames: R::Frames,
	buffer_limit: usize,
	input: BytesMut,
	reader: R,
	writer: W,
	state: StreamState,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Phase {
	#[default]
	Streaming,
	/// Client output has ended, but the reader can still collect usage.
	Finished,
	/// Ignore further provider bytes while the HTTP body drains.
	Closed,
}

impl<R: ReadEvents, W: WriteEvents> Translation<R, W> {
	/// `buffer_limit` bounds each provider event, and what the reader and writer hold across events.
	fn new(buffer_limit: usize, reader: R, writer: W) -> Self {
		Self {
			frames: R::Frames::new(buffer_limit),
			buffer_limit,
			input: BytesMut::new(),
			reader,
			writer,
			state: StreamState {
				drops: Drops::when_logged(),
				..StreamState::default()
			},
		}
	}

	fn push(&mut self, chunk: &[u8]) {
		if self.state.phase != Phase::Closed {
			self.input.extend_from_slice(chunk);
		}
	}

	/// Writes queued events, then reads buffered provider events, until both run out or the output
	/// reaches `MAX_BATCH_BYTES`.
	fn read_buffered(&mut self, telemetry: &mut Telemetry) {
		while self.writer.output().len() < MAX_BATCH_BYTES {
			if self.writer.write_queued() {
				continue;
			}
			if self.state.phase == Phase::Closed {
				return;
			}
			if self.reader.read_queued(
				&mut self.state,
				Self::emitter(telemetry, &mut self.writer, self.buffer_limit),
			) {
				continue;
			}
			match self.frames.decode(&mut self.input) {
				Ok(Some(Framed::Event(frame))) => self.read(frame.borrow(), telemetry),
				Ok(Some(Framed::TooLarge)) => {
					self.fail(invalid(<R::Frames as Frames>::TOO_LARGE));
				},
				Ok(None) => return,
				Err(error) => {
					// The decoder cannot find the next event, so nothing after this is read.
					self.fail(invalid(error.to_string()));
					self.input.clear();
					self.state.phase = Phase::Closed;
				},
			}
		}
	}

	fn finish(&mut self, telemetry: &mut Telemetry) {
		if self.state.phase == Phase::Closed {
			return;
		}
		match self.frames.decode_eof(&mut self.input) {
			Ok(Some(Framed::Event(frame))) => self.read(frame.borrow(), telemetry),
			Ok(Some(Framed::TooLarge)) => {
				self.fail(invalid(<R::Frames as Frames>::TOO_LARGE));
			},
			Ok(None) => {},
			Err(_) => self.fail(invalid("Stream ended inside an event")),
		}
		if self.state.ending.is_none() && self.reader.incomplete_is_error() {
			self.fail(invalid("Stream ended before the reply finished"));
		}
		self.end();
		self.state.phase = Phase::Closed;
	}

	/// If output has started, send an error event before propagating the upstream body error.
	fn abort(&mut self, telemetry: &mut Telemetry) {
		if self.writer.started() {
			self.fail(invalid("Upstream stream failed"));
		} else if self.state.phase == Phase::Streaming {
			self.state.phase = Phase::Finished;
		}
		self.finish(telemetry);
	}

	/// Hands over the whole buffer, so the writer keeps no reference to the frame's allocation.
	fn take_output(&mut self) -> Bytes {
		std::mem::take(self.writer.output()).freeze()
	}

	fn read(&mut self, frame: &<R::Frames as Frames>::Frame, telemetry: &mut Telemetry) {
		let result = self.reader.read(
			frame,
			&mut self.state,
			Self::emitter(telemetry, &mut self.writer, self.buffer_limit),
		);
		if !self.state.finished()
			&& self.reader.held_bytes() + self.writer.held_bytes() > self.buffer_limit
		{
			self.writer.fail_too_large();
			self.state.phase = Phase::Finished;
		}
		match result {
			Ok(Progress::More) => {},
			Ok(Progress::Ended) => self.end(),
			Ok(Progress::Done) => {
				self.end();
				self.state.phase = Phase::Closed;
			},
			Err(error) => self.fail(error),
		}
		if self.state.finished() && self.reader.held_bytes() > 0 {
			self.reader.discard_held();
		}
		self.reader.log_read(&telemetry.log);
	}

	fn emitter<'a>(
		telemetry: &'a mut Telemetry,
		writer: &'a mut W,
		buffer_limit: usize,
	) -> impl FnMut(Event<'_>, &mut StreamState) + 'a {
		move |event, state| {
			if state.finished() {
				return;
			}
			telemetry.event::<R>(&event, &mut state.logged);
			if writer.write(event, &mut state.drops) {
				telemetry.token();
			}
			// One provider event can open many items, so the budget is checked after each.
			if writer.held_bytes() > buffer_limit {
				state.discarded_event = writer.has_queued();
				writer.fail_too_large();
				state.phase = Phase::Finished;
			}
		}
	}

	fn end(&mut self) {
		if self.state.phase == Phase::Streaming {
			let state = &mut self.state;
			match state.ending.take().transpose() {
				Ok(ending) => self.writer.finish(ending, state.usage, &mut state.drops),
				Err(error) => self.writer.fail(error, state.usage),
			}
			self.state.phase = Phase::Finished;
		}
	}

	fn fail(&mut self, error: ProviderError) {
		if self.state.phase == Phase::Streaming {
			self.reader.discard_held();
			self.writer.fail(error, self.state.usage);
			self.state.phase = Phase::Finished;
		}
	}
}

fn invalid(message: impl Into<String>) -> ProviderError {
	ProviderError {
		kind: ProviderErrorKind::Server,
		message: message.into(),
	}
}

/// What every route logs the same way: the reply's start and text, and the time of each token.
struct Telemetry {
	log: StreamingUsageGuard,
	completion: Option<String>,
	last_token_at: Option<Instant>,
}

impl Telemetry {
	fn new(log: StreamingUsageGuard, log_completion: bool) -> Self {
		Self {
			log,
			completion: log_completion.then(String::new),
			last_token_at: None,
		}
	}

	fn event<R: ReadEvents>(&mut self, event: &Event<'_>, logged: &mut LogBudget) {
		match event {
			Event::Start(start) => R::log_start(start, &self.log),
			Event::Text(text) | Event::Refusal(text) => {
				if let Some(completion) = &mut self.completion {
					logged.append(completion, text);
				}
			},
			Event::ServiceTier { .. }
			| Event::TextDone
			| Event::Reasoning(_)
			| Event::Signature(_)
			| Event::SignatureOnly(_)
			| Event::ReasoningDone
			| Event::RedactedReasoning(_)
			| Event::ToolDelta { .. }
			| Event::ToolDone { .. } => {},
		}
	}

	fn token(&mut self) {
		let last_token_at = &mut self.last_token_at;
		self
			.log
			.update(|r| crate::conversion::record_token(last_token_at, &mut r.response));
	}
}
