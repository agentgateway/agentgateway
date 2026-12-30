use agent_http::Body;
use bytes::{Bytes, BytesMut};
use serde::de::DeserializeOwned;
use tokio_util::codec::{BytesCodec, Decoder};

use super::passthrough::parser as passthrough_parser;
use super::sse_decoder::{SseDecoder, SseError, SseFrame};
use super::transform::{TransformEvent, parser as transform_parser};

pub fn json_passthrough<F: DeserializeOwned>(
	b: Body,
	buffer_limit: usize,
	mut f: impl FnMut(Option<anyhow::Result<F>>) + Send + 'static,
) -> Body {
	passthrough_parser(b, SseDecoder::new(buffer_limit), move |frame| {
		f(passthrough_json(frame));
	})
}

pub fn permissive_json_passthrough<F: DeserializeOwned>(
	b: Body,
	buffer_limit: usize,
	mut f: impl FnMut(Option<anyhow::Result<F>>) + Send + 'static,
) -> Body {
	crate::parse::passthrough::full_passthrough_parser(
		b,
		SseDecoder::new(buffer_limit),
		move |frame| f(passthrough_json(frame)),
	)
}

/// Re-encode an SSE stream of JSON events as one streamed JSON array (`[{...},\r\n{...}]`), the
/// shape Gemini's `:streamGenerateContent` returns without `?alt=sse`.
pub fn to_json_array(b: Body, buffer_limit: usize) -> Body {
	let decoder = WholeEvents(SseDecoder::new(buffer_limit));
	let mut first = true;
	transform_parser(b, decoder, BytesCodec::new(), move |event| {
		let mut out = BytesMut::new();
		match event {
			TransformEvent::Item(data) => {
				out.extend_from_slice(if first { b"[" } else { b",\r\n" });
				out.extend_from_slice(&data);
				first = false;
			},
			TransformEvent::Eof => out.extend_from_slice(if first { b"[]" } else { b"]" }),
			TransformEvent::Error => return None,
		}
		Some(out.freeze())
	})
}

/// An oversized event becomes an observer error rather than failing the client's stream, whose
/// bytes are forwarded either way.
fn passthrough_json<F: DeserializeOwned>(frame: SseFrame) -> Option<anyhow::Result<F>> {
	let data = match frame {
		SseFrame::Event(data) => data,
		SseFrame::TooLarge => return Some(Err(SseError::TooLarge.into())),
	};
	if data.as_ref() == b"[DONE]" {
		return None;
	}
	Some(serde_json::from_slice(&data).map_err(anyhow::Error::from))
}

/// Fails on an oversized event, since a translated stream that skipped one would be wrong.
struct WholeEvents(SseDecoder);

impl Decoder for WholeEvents {
	type Item = Bytes;
	type Error = SseError;

	fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Bytes>, SseError> {
		Self::whole(self.0.decode(src)?)
	}

	fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Bytes>, SseError> {
		Self::whole(self.0.decode_eof(src)?)
	}
}

impl WholeEvents {
	fn whole(frame: Option<SseFrame>) -> Result<Option<Bytes>, SseError> {
		match frame {
			None => Ok(None),
			Some(SseFrame::Event(data)) => Ok(Some(data)),
			Some(SseFrame::TooLarge) => Err(SseError::TooLarge),
		}
	}
}
