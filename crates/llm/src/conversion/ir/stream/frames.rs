//! Splits a provider body into events, each bounded by the event size limit.
//!
//! An event over the limit is reported once as `Framed::TooLarge` and skipped, so the reader can
//! still collect usage from later events.

use std::borrow::Borrow;
use std::fmt::Display;

use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};
use aws_smithy_types::event_stream::Message;
use bytes::{Buf, Bytes, BytesMut};
use tokio_util::codec::Decoder;

use crate::parse::sse_decoder::{SseDecoder, SseError, SseFrame};

pub trait Frames {
	/// What the reader gets for each event.
	type Frame: ?Sized;
	type Item: Borrow<Self::Frame>;
	type Error: Display;
	/// The client error for an event over the limit.
	const TOO_LARGE: &'static str;

	fn new(max_event_bytes: usize) -> Self;

	fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Framed<Self::Item>>, Self::Error>;

	/// Errors when the input ends inside an event.
	fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Framed<Self::Item>>, Self::Error>;
}

pub enum Framed<T> {
	Event(T),
	TooLarge,
}

/// Each event's data.
impl Frames for SseDecoder {
	type Frame = [u8];
	type Item = Bytes;
	type Error = SseError;
	const TOO_LARGE: &'static str = "SSE event exceeds the size limit";

	fn new(max_event_bytes: usize) -> Self {
		Self::new(max_event_bytes)
	}

	fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Framed<Bytes>>, SseError> {
		Decoder::decode(self, src).map(|frame| frame.map(Framed::from))
	}

	fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Framed<Bytes>>, SseError> {
		Decoder::decode_eof(self, src).map(|frame| frame.map(Framed::from))
	}
}

impl From<SseFrame> for Framed<Bytes> {
	fn from(frame: SseFrame) -> Self {
		match frame {
			SseFrame::Event(data) => Self::Event(data),
			SseFrame::TooLarge => Self::TooLarge,
		}
	}
}

/// AWS EventStream messages, as Bedrock streams them.
pub struct EventStream {
	decoder: MessageFrameDecoder,
	max_event_bytes: usize,
	/// Bytes of an oversized message still to drop.
	skipping: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum EventStreamError {
	#[error("input ended inside an EventStream message")]
	Truncated,
	#[error(transparent)]
	Protocol(#[from] aws_smithy_eventstream::error::Error),
}

/// The prelude holds the message's total length, its headers' length and the prelude's CRC.
const PRELUDE_BYTES: usize = 12;

impl Frames for EventStream {
	type Frame = Message;
	type Item = Message;
	type Error = EventStreamError;
	const TOO_LARGE: &'static str = "EventStream message exceeds the size limit";

	fn new(max_event_bytes: usize) -> Self {
		Self {
			decoder: MessageFrameDecoder::new(),
			max_event_bytes,
			skipping: 0,
		}
	}

	fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Framed<Message>>, EventStreamError> {
		if self.skipping > 0 {
			let dropped = self.skipping.min(src.len());
			src.advance(dropped);
			self.skipping -= dropped;
			if self.skipping > 0 {
				return Ok(None);
			}
		}
		let Some(prelude) = src.get(..PRELUDE_BYTES) else {
			return Ok(None);
		};
		let len = u32::from_be_bytes(prelude[..4].try_into().expect("four bytes")) as usize;
		if len > self.max_event_bytes {
			self.skipping = len;
			return Ok(Some(Framed::TooLarge));
		}
		// The decoder takes the prelude out of `src` before the rest arrives, so it gets only whole
		// messages.
		if src.len() < len {
			return Ok(None);
		}
		match self.decoder.decode_frame(src)? {
			DecodedFrame::Complete(message) => Ok(Some(Framed::Event(message))),
			DecodedFrame::Incomplete => unreachable!("the message is buffered whole"),
		}
	}

	fn decode_eof(
		&mut self,
		src: &mut BytesMut,
	) -> Result<Option<Framed<Message>>, EventStreamError> {
		if let Some(frame) = self.decode(src)? {
			return Ok(Some(frame));
		}
		if self.skipping > 0 || !src.is_empty() {
			return Err(EventStreamError::Truncated);
		}
		Ok(None)
	}
}

#[cfg(test)]
mod tests {
	use aws_smithy_eventstream::frame::write_message_to;

	use super::*;

	fn encode(payload: &[u8]) -> Vec<u8> {
		let mut encoded = Vec::new();
		write_message_to(&Message::new(payload.to_vec()), &mut encoded).unwrap();
		encoded
	}

	fn payloads(frames: &mut EventStream, src: &mut BytesMut) -> Vec<Option<Vec<u8>>> {
		let mut decoded = Vec::new();
		while let Some(frame) = frames.decode(src).unwrap() {
			decoded.push(match frame {
				Framed::Event(message) => Some(message.payload().to_vec()),
				Framed::TooLarge => None,
			});
		}
		decoded
	}

	#[test]
	fn decodes_messages_split_at_any_byte() {
		let input = [encode(b"first"), encode(b"second")].concat();
		let mut frames = EventStream::new(1024);
		let mut src = BytesMut::new();
		let mut decoded = Vec::new();
		for byte in input {
			src.extend_from_slice(&[byte]);
			decoded.extend(payloads(&mut frames, &mut src));
		}
		assert_eq!(decoded, [Some(b"first".to_vec()), Some(b"second".to_vec())]);
		assert!(frames.decode_eof(&mut src).unwrap().is_none());
	}

	#[test]
	fn skips_an_oversized_message_and_reads_the_next() {
		let large = encode(&[b'x'; 64]);
		let small = encode(b"after");
		let mut frames = EventStream::new(large.len() - 1);
		let mut src = BytesMut::from(&large[..=PRELUDE_BYTES]);
		assert_eq!(payloads(&mut frames, &mut src), [None]);
		src.extend_from_slice(&large[PRELUDE_BYTES + 1..]);
		src.extend_from_slice(&small);
		assert_eq!(payloads(&mut frames, &mut src), [Some(b"after".to_vec())]);
	}

	#[test]
	fn input_ending_inside_a_message_is_truncated() {
		let message = encode(b"cut");
		let mut frames = EventStream::new(1024);
		let mut src = BytesMut::from(&message[..message.len() - 1]);
		assert!(matches!(
			frames.decode_eof(&mut src),
			Err(EventStreamError::Truncated)
		));
	}

	#[test]
	fn input_ending_inside_a_skipped_message_is_truncated() {
		let message = encode(&[b'x'; 64]);
		let mut frames = EventStream::new(16);
		let mut src = BytesMut::from(&message[..message.len() - 1]);
		assert!(matches!(
			frames.decode(&mut src),
			Ok(Some(Framed::TooLarge))
		));
		assert!(matches!(
			frames.decode_eof(&mut src),
			Err(EventStreamError::Truncated)
		));
	}
}
