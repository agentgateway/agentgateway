//! Translates a streamed reply one provider event at a time. A route starts one with `serve`.
//!
//! The writer consumes IR events before the next provider event is read, allowing deltas to
//! borrow from the provider frame. After client output ends, the reader can still collect
//! provider usage.

use std::borrow::Cow;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use tokio_util::codec::Decoder;

use super::{Drops, ProviderError, ProviderErrorKind, Speed, StopReason, Usage};
use crate::parse::sse_decoder::{SseDecoder, SseFrame};
use crate::parse::transform::MAX_BATCH_BYTES;
use crate::{LogBudget, StreamingUsageGuard};

mod serve;
#[cfg(test)]
mod tests;

pub use serve::serve;

pub enum Event<'a> {
	Start(Start),
	Text(Cow<'a, str>),
	Reasoning(Cow<'a, str>),
	/// The signature of the reasoning sent so far.
	Signature(Cow<'a, str>),
	ToolDelta {
		index: u32,
		id: Option<String>,
		name: Option<String>,
		arguments: Option<Cow<'a, str>>,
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
	/// Emit events while their deltas can still borrow from `data`.
	fn read(
		&mut self,
		data: &[u8],
		state: &mut StreamState,
		emit: impl FnMut(Event<'_>, &mut StreamState),
	) -> Result<Progress, ProviderError>;

	fn log_start(start: &Start, log: &StreamingUsageGuard);

	/// Flush pending log updates after each provider event.
	fn log_read(&mut self, log: &StreamingUsageGuard);

	/// Finalize the log once, including on client disconnect.
	fn log_close(&mut self, log: &StreamingUsageGuard, logged: &LogBudget);
}

pub enum Progress {
	More,
	/// The provider's last event.
	Done,
}

pub struct Ending {
	/// `None` when the provider ended the reply without a reason.
	pub reason: Option<StopReason>,
}

pub trait WriteEvents {
	/// Returns whether the event emitted model output that should count toward token timing.
	fn write(&mut self, event: Event<'_>) -> bool;

	/// `ending` is absent when the provider ended the reply without saying how. What the client
	/// format cannot express goes in `drops`.
	fn finish(&mut self, ending: Option<Ending>, usage: Option<Usage>, drops: &mut Drops);

	fn fail(&mut self, error: ProviderError);

	/// Whether the client has had any output.
	fn started(&self) -> bool;

	fn output(&mut self) -> &mut BytesMut;
}

#[derive(Default)]
pub struct StreamState {
	/// The provider's latest totals, which the writer sends with the reply's ending.
	pub usage: Option<Usage>,
	/// How the provider said the reply ended. A provider can say so before its last event.
	pub ending: Option<Ending>,
	/// Text and tool calls share the same logging budget.
	pub logged: LogBudget,
	/// What the reader and writer left out, until the reply is logged.
	pub drops: Drops,
	phase: Phase,
}

impl StreamState {
	pub fn finished(&self) -> bool {
		self.phase != Phase::Streaming
	}
}

struct Translation<R, W> {
	frames: SseDecoder,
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
	/// `buffer_limit` bounds each provider event.
	fn new(buffer_limit: usize, reader: R, writer: W) -> Self {
		Self {
			frames: SseDecoder::new(buffer_limit),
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

	/// Reads buffered provider events until they run out or their output reaches `MAX_BATCH_BYTES`.
	fn read_buffered(&mut self, telemetry: &mut Telemetry) {
		while self.state.phase != Phase::Closed && self.writer.output().len() < MAX_BATCH_BYTES {
			match self.frames.decode(&mut self.input) {
				Ok(Some(SseFrame::Event(data))) => self.read(&data, telemetry),
				Ok(Some(SseFrame::TooLarge)) => {
					self.fail(invalid("SSE event exceeds the size limit"));
				},
				Ok(None) => return,
				Err(error) => {
					self.fail(invalid(error.to_string()));
					return;
				},
			}
		}
	}

	fn finish(&mut self, telemetry: &mut Telemetry) {
		if self.state.phase == Phase::Closed {
			return;
		}
		match self.frames.decode_eof(&mut self.input) {
			Ok(Some(SseFrame::Event(data))) => self.read(&data, telemetry),
			Ok(Some(SseFrame::TooLarge)) => {
				self.fail(invalid("SSE event exceeds the size limit"));
			},
			Ok(None) => {},
			Err(_) => self.fail(invalid("Stream ended inside an event")),
		}
		if self.state.ending.is_none() {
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

	fn take_output(&mut self) -> Bytes {
		self.writer.output().split().freeze()
	}

	fn read(&mut self, frame: &[u8], telemetry: &mut Telemetry) {
		let writer = &mut self.writer;
		let result = self.reader.read(frame, &mut self.state, |event, state| {
			if state.finished() {
				return;
			}
			telemetry.event::<R>(&event, &mut state.logged);
			if writer.write(event) {
				telemetry.token();
			}
		});
		match result {
			Ok(Progress::More) => {},
			Ok(Progress::Done) => {
				self.end();
				self.state.phase = Phase::Closed;
			},
			Err(error) => self.fail(error),
		}
		self.reader.log_read(&telemetry.log);
	}

	fn end(&mut self) {
		if self.state.phase == Phase::Streaming {
			let state = &mut self.state;
			self
				.writer
				.finish(state.ending.take(), state.usage, &mut state.drops);
			self.state.phase = Phase::Finished;
		}
	}

	fn fail(&mut self, error: ProviderError) {
		if self.state.phase == Phase::Streaming {
			self.writer.fail(error);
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
			Event::Text(text) => {
				if let Some(completion) = &mut self.completion {
					logged.append(completion, text);
				}
			},
			Event::Reasoning(_) | Event::Signature(_) | Event::ToolDelta { .. } => {},
		}
	}

	fn token(&mut self) {
		let last_token_at = &mut self.last_token_at;
		self
			.log
			.update(|r| crate::conversion::record_token(last_token_at, &mut r.response));
	}
}
