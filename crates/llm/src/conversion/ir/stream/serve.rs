//! Drain buffered output before polling upstream. A batch can exceed `MAX_BATCH_BYTES`
//! to keep an event whole.

use std::pin::Pin;
use std::task::{Context, Poll, ready};

use ::http::HeaderMap;
use agent_http::{Body, RawBody};
use bytes::Bytes;
use http_body::{Body as HttpBody, Frame};
use pin_project_lite::pin_project;

use super::{ReadEvents, Telemetry, Translation, WriteEvents};
use crate::StreamingUsageGuard;

/// Yield after this many upstream frames even if none produced client output.
pub const MAX_FRAMES_PER_POLL: usize = 32;

/// Translate an SSE body on demand. `buffer_limit` applies to each provider event.
/// The route supplies the log message for dropped fields in `dropped`.
pub fn serve<R, W>(
	body: Body,
	buffer_limit: usize,
	reader: R,
	writer: W,
	log: StreamingUsageGuard,
	log_completion: bool,
	dropped: &'static str,
) -> Body
where
	R: ReadEvents + Send + 'static,
	R::Frames: Send,
	W: WriteEvents + Send + 'static,
{
	let served = Served {
		reply: Translation::new(buffer_limit, reader, writer),
		telemetry: Telemetry::new(log, log_completion),
		dropped,
		closed: false,
	};
	body.transform_stream(|upstream| {
		RawBody::new(IrBody {
			upstream,
			served,
			trailers: None,
			state: State::Reading,
		})
	})
}

pin_project! {
	struct IrBody<R: ReadEvents, W: WriteEvents> {
		#[pin]
		upstream: RawBody,
		served: Served<R, W>,
		trailers: Option<HeaderMap>,
		state: State,
	}
}

enum State {
	Reading,
	/// Yield once after the final output, so the connection sends what it buffered before the body
	/// error closes it.
	Failing(axum_core::Error),
	/// Return the body error after sending any final output.
	Failed(axum_core::Error),
	Done,
}

impl<R: ReadEvents, W: WriteEvents> HttpBody for IrBody<R, W> {
	type Data = Bytes;
	type Error = axum_core::Error;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
		let mut this = self.project();
		let mut frames_read = 0;
		loop {
			let output = this.served.read_buffered();
			if !output.is_empty() {
				return Poll::Ready(Some(Ok(Frame::data(output))));
			}
			match this.state {
				State::Reading => {},
				State::Failing(_) => {
					let State::Failing(error) = std::mem::replace(this.state, State::Done) else {
						unreachable!("matched as failing");
					};
					*this.state = State::Failed(error);
					cx.waker().wake_by_ref();
					return Poll::Pending;
				},
				State::Failed(_) => {
					this.served.close();
					let State::Failed(error) = std::mem::replace(this.state, State::Done) else {
						unreachable!("matched as failed");
					};
					return Poll::Ready(Some(Err(error)));
				},
				State::Done => {
					this.served.close();
					return Poll::Ready(this.trailers.take().map(|t| Ok(Frame::trailers(t))));
				},
			}
			if frames_read == MAX_FRAMES_PER_POLL {
				cx.waker().wake_by_ref();
				return Poll::Pending;
			}
			let output = match ready!(this.upstream.as_mut().poll_frame(cx)) {
				Some(Ok(frame)) => {
					frames_read += 1;
					match frame.into_data() {
						Ok(data) => this.served.push(&data),
						Err(frame) => {
							if let Ok(trailers) = frame.into_trailers() {
								*this.trailers = Some(trailers);
							}
						},
					}
					continue;
				},
				Some(Err(error)) => {
					*this.state = if this.served.reply.state.finished() {
						State::Done
					} else {
						State::Failing(error)
					};
					this.served.abort()
				},
				None => {
					*this.state = State::Done;
					this.served.finish()
				},
			};
			if !output.is_empty() {
				return Poll::Ready(Some(Ok(Frame::data(output))));
			}
		}
	}
}

struct Served<R: ReadEvents, W: WriteEvents> {
	reply: Translation<R, W>,
	telemetry: Telemetry,
	/// The message the reply's drops are logged under.
	dropped: &'static str,
	closed: bool,
}

impl<R: ReadEvents, W: WriteEvents> Served<R, W> {
	fn push(&mut self, chunk: &[u8]) {
		self.reply.push(chunk);
	}

	fn read_buffered(&mut self) -> Bytes {
		self.reply.read_buffered(&mut self.telemetry);
		self.reply.take_output()
	}

	fn finish(&mut self) -> Bytes {
		self.reply.finish(&mut self.telemetry);
		self.reply.take_output()
	}

	fn abort(&mut self) -> Bytes {
		self.reply.abort(&mut self.telemetry);
		self.reply.take_output()
	}

	/// Logs what the reply produced and dropped, once, after the last output or when the client
	/// goes away.
	fn close(&mut self) {
		if std::mem::replace(&mut self.closed, true) {
			return;
		}
		self.reply.state.drops.log(self.dropped);
		let log = &self.telemetry.log;
		self.reply.reader.log_close(
			log,
			&self.reply.state.logged,
			self.reply.writer.ending_name(),
		);
		if let Some(completion) = self.telemetry.completion.take() {
			let mut completion = Some(vec![completion]);
			log.update(|r| r.response.completion = completion.take());
		}
	}
}

impl<R: ReadEvents, W: WriteEvents> Drop for Served<R, W> {
	fn drop(&mut self) {
		self.close();
	}
}
