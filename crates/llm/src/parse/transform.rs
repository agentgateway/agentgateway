use std::pin::Pin;
use std::task::{Context, Poll, ready};

use ::http::HeaderMap;
use agent_http::{Body, RawBody as AxumBody};
use bytes::{Bytes, BytesMut};
use http_body::Body as HttpBody;
use pin_project_lite::pin_project;
use tokio_util::codec::{Decoder, Encoder};

pin_project! {
	pub struct TransformedBody<D, E, F, T> {
		#[pin]
		body: AxumBody,
		decoder: D,
		decode_buffer: BytesMut,
		encoded: BytesMut,
		buffered_trailers: Option<HeaderMap>,
		encoder: E,
		handler: F,
		upstream_done: bool,
		finished: bool,
		pending_error: Option<axum_core::Error>,
		_phantom: std::marker::PhantomData<T>,
	}
}

/// Translation stops for a poll once this much output is ready, so one large read is not translated
/// in one go. Each frame holds whole events, as guardrails and clients read them, so a frame can pass
/// this by the output of the event that reached it.
pub(crate) const MAX_BATCH_BYTES: usize = 64 * 1024;

pub enum TransformEvent<T> {
	Item(T),
	Eof,
	Error,
}

fn encode_event<Input, E, F, I, T>(
	event: TransformEvent<Input>,
	handler: &mut F,
	encoder: &mut E,
	buffer: &mut BytesMut,
) -> Result<(), axum_core::Error>
where
	F: FnMut(TransformEvent<Input>) -> I,
	I: IntoIterator<Item = T>,
	E: Encoder<T>,
	E::Error: Into<axum_core::BoxError>,
{
	for item in handler(event) {
		encoder
			.encode(item, buffer)
			.map_err(axum_core::Error::new)?;
	}
	Ok(())
}

/// Adds the handler's error output, or failing that keeps `error` to return once the output is sent.
fn encode_error<Input, E, F, I, T>(
	error: axum_core::Error,
	handler: &mut F,
	encoder: &mut E,
	encoded: &mut BytesMut,
	pending_error: &mut Option<axum_core::Error>,
) where
	F: FnMut(TransformEvent<Input>) -> I,
	I: IntoIterator<Item = T>,
	E: Encoder<T>,
	E::Error: Into<axum_core::BoxError>,
{
	let preceding_len = encoded.len();
	match encode_event(TransformEvent::Error, handler, encoder, encoded) {
		Err(e) => *pending_error = Some(e),
		Ok(()) if encoded.len() == preceding_len => *pending_error = Some(error),
		Ok(()) => {},
	}
}

pub fn parser<D, E, F, I, T>(body: Body, decoder: D, encoder: E, handler: F) -> Body
where
	D: Decoder + Send + 'static,
	D::Error: Send + Into<axum_core::BoxError> + 'static,
	F: FnMut(TransformEvent<D::Item>) -> I + Send + 'static,
	I: IntoIterator<Item = T>,
	E: Encoder<T> + Send + 'static,
	E::Error: Send + Into<axum_core::BoxError> + 'static,
	T: Send + 'static,
{
	body.transform_stream(|body| {
		AxumBody::new(TransformedBody {
			body,
			decoder,
			handler,
			decode_buffer: BytesMut::new(),
			encoded: BytesMut::new(),
			buffered_trailers: None,
			encoder,
			upstream_done: false,
			finished: false,
			pending_error: None,
			_phantom: std::marker::PhantomData,
		})
	})
}

impl<D, E, F, I, T> HttpBody for TransformedBody<D, E, F, T>
where
	D: Decoder + Send + 'static,
	D::Error: Send + Into<axum_core::BoxError> + 'static,
	E: Encoder<T> + Send + 'static,
	E::Error: Send + Into<axum_core::BoxError> + 'static,
	F: FnMut(TransformEvent<D::Item>) -> I + Send + 'static,
	I: IntoIterator<Item = T>,
{
	type Data = Bytes;
	type Error = axum_core::Error;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
		let mut this = self.project();
		loop {
			if !this.encoded.is_empty() {
				return Poll::Ready(Some(Ok(http_body::Frame::data(
					std::mem::take(this.encoded).freeze(),
				))));
			}
			if let Some(error) = this.pending_error.take() {
				return Poll::Ready(Some(Err(error)));
			}
			if *this.finished {
				return Poll::Ready(
					std::mem::take(this.buffered_trailers)
						.map(|trailer| Ok(http_body::Frame::trailers(trailer))),
				);
			}

			match translate_buffered(
				*this.upstream_done,
				this.decode_buffer,
				&mut *this.decoder,
				this.handler,
				&mut *this.encoder,
				this.encoded,
			) {
				Err(e) => {
					*this.finished = true;
					encode_error(
						e,
						this.handler,
						&mut *this.encoder,
						this.encoded,
						this.pending_error,
					);
					continue;
				},
				Ok(drained) => *this.finished = drained && *this.upstream_done,
			}
			if !this.encoded.is_empty() || *this.finished {
				continue;
			}

			// Everything buffered is translated; read more.
			match ready!(this.body.as_mut().poll_frame(cx)) {
				Some(Ok(frame)) => {
					if let Some(data) = frame.data_ref() {
						this.decode_buffer.extend_from_slice(data);
					}
					if let Ok(trailer) = frame.into_trailers() {
						*this.buffered_trailers = Some(trailer);
					}
				},
				Some(Err(e)) => {
					*this.finished = true;
					encode_error(
						e,
						this.handler,
						&mut *this.encoder,
						this.encoded,
						this.pending_error,
					);
					continue;
				},
				None => *this.upstream_done = true,
			}
			cx.waker().wake_by_ref();
			return Poll::Pending;
		}
	}
}

/// Translate buffered input until it runs out or the output reaches `MAX_BATCH_BYTES`. Returns
/// whether the input ran out; once `upstream_done`, that is the end of the stream.
fn translate_buffered<D, E, F, I, T>(
	upstream_done: bool,
	buf: &mut BytesMut,
	decoder: &mut D,
	handler: &mut F,
	encoder: &mut E,
	encode_buf: &mut BytesMut,
) -> Result<bool, axum_core::Error>
where
	D: Decoder,
	D::Error: Into<axum_core::BoxError>,
	F: FnMut(TransformEvent<D::Item>) -> I,
	I: IntoIterator<Item = T>,
	E: Encoder<T>,
	E::Error: Into<axum_core::BoxError>,
{
	while encode_buf.len() < MAX_BATCH_BYTES {
		let decoded = if upstream_done {
			decoder.decode_eof(buf)
		} else {
			decoder.decode(buf)
		};
		match decoded.map_err(axum_core::Error::new)? {
			Some(item) => encode_event(TransformEvent::Item(item), handler, encoder, encode_buf)?,
			None => {
				if upstream_done {
					encode_event(TransformEvent::Eof, handler, encoder, encode_buf)?;
				}
				return Ok(true);
			},
		}
	}
	Ok(false)
}
