use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const LINGER_TIMEOUT: Duration = Duration::from_secs(1);

/// Request body that clears `pending` once it is read to completion.
pub struct TrackBodyEof<B> {
	inner: B,
	pending: Arc<AtomicBool>,
}

impl<B> TrackBodyEof<B> {
	pub fn new(inner: B, pending: Arc<AtomicBool>) -> Self {
		Self { inner, pending }
	}
}

impl<B: Body<Data = Bytes> + Unpin> Body for TrackBodyEof<B> {
	type Data = Bytes;
	type Error = B::Error;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
		let res = Pin::new(&mut self.inner).poll_frame(cx);
		if matches!(res, Poll::Ready(None)) || self.inner.is_end_stream() {
			self.pending.store(false, Ordering::Relaxed);
		}
		res
	}

	fn is_end_stream(&self) -> bool {
		self.inner.is_end_stream()
	}

	fn size_hint(&self) -> SizeHint {
		self.inner.size_hint()
	}
}

/// On shutdown, if the request body was left unread, sends FIN and then discards incoming data
/// for a short time before closing. Closing a socket with unread data makes the kernel send a
/// RST, which can arrive before the client reads the response.
pub struct LingeringClose<IO> {
	inner: IO,
	body_pending: Arc<AtomicBool>,
	deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<IO> LingeringClose<IO> {
	pub fn new(inner: IO, body_pending: Arc<AtomicBool>) -> Self {
		Self {
			inner,
			body_pending,
			deadline: None,
		}
	}
}

impl<IO: AsyncRead + Unpin> AsyncRead for LingeringClose<IO> {
	fn poll_read(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &mut ReadBuf<'_>,
	) -> Poll<io::Result<()>> {
		Pin::new(&mut self.inner).poll_read(cx, buf)
	}
}

impl<IO: AsyncRead + AsyncWrite + Unpin> AsyncWrite for LingeringClose<IO> {
	fn poll_write(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &[u8],
	) -> Poll<io::Result<usize>> {
		Pin::new(&mut self.inner).poll_write(cx, buf)
	}

	fn poll_write_vectored(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		bufs: &[io::IoSlice<'_>],
	) -> Poll<io::Result<usize>> {
		Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
	}

	fn is_write_vectored(&self) -> bool {
		self.inner.is_write_vectored()
	}

	fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		if self.deadline.is_some() {
			return Poll::Ready(Ok(()));
		}
		Pin::new(&mut self.inner).poll_flush(cx)
	}

	fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		let this = &mut *self;
		if this.deadline.is_none() {
			ready!(Pin::new(&mut this.inner).poll_shutdown(cx))?;
			if !this.body_pending.load(Ordering::Relaxed) {
				return Poll::Ready(Ok(()));
			}
			this.deadline = Some(Box::pin(tokio::time::sleep(LINGER_TIMEOUT)));
		}
		let deadline = this.deadline.as_mut().expect("deadline set above");
		let mut discard = [0u8; 4096];
		loop {
			if deadline.as_mut().poll(cx).is_ready() {
				return Poll::Ready(Ok(()));
			}
			let mut buf = ReadBuf::new(&mut discard);
			match ready!(Pin::new(&mut this.inner).poll_read(cx, &mut buf)) {
				Ok(()) if !buf.filled().is_empty() => continue,
				_ => return Poll::Ready(Ok(())),
			}
		}
	}
}
