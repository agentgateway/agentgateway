use async_compression::tokio::bufread::{
	BrotliDecoder, BrotliEncoder, GzipDecoder, GzipEncoder, ZlibDecoder, ZlibEncoder, ZstdDecoder,
	ZstdEncoder,
};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use headers::{ContentEncoding, Header};
use http_body::Body;
use http_body_util::BodyExt;
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};
use tokio_util::io::{ReaderStream, StreamReader};

const GZIP: &str = "gzip";
const DEFLATE: &str = "deflate";
const BR: &str = "br";
const ZSTD: &str = "zstd";

mod policy;
pub use policy::{
	Compression, CompressionAlgorithm, CompressionRequest, CompressionResponse, RequestDecompression,
	ResponseCompression, ResponseCompressor,
};

/// Errors that can occur during compression/decompression operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("unsupported content encoding")]
	UnsupportedEncoding,
	#[error("body exceeded buffer limit")]
	LimitExceeded,
	#[error("decompression failed: {0}")]
	Io(#[from] std::io::Error),
	#[error("body read error: {0}")]
	Body(#[from] axum_core::Error),
}

impl From<Error> for axum_core::Error {
	fn from(e: Error) -> Self {
		axum_core::Error::new(e)
	}
}

enum EncodingDecision {
	None,
	Single(&'static str),
	Multiple,
	Unsupported,
}

/// Detects which single supported encoding is present in the Content-Encoding header.
///
/// Returns `Single(encoding)` if exactly one supported encoding is present.
/// Returns `None` if no encoding (or only `identity`) is present.
/// Returns `Multiple` if multiple encodings are present (chain decoding unsupported).
/// Returns `Unsupported` if an unknown encoding is present.
fn detect_encoding(ce: &ContentEncoding) -> EncodingDecision {
	let mut values = Vec::new();
	ce.encode(&mut values);
	let Some(value) = values.first() else {
		return EncodingDecision::None;
	};
	let Ok(raw) = value.to_str() else {
		return EncodingDecision::Unsupported;
	};

	let mut supported_count = 0;
	let mut single_supported = None;
	let mut has_unknown = false;

	for token in raw.split(',') {
		let token = token.trim();
		if token.is_empty() {
			continue;
		}
		if token.eq_ignore_ascii_case("identity") {
			// identity is a no-op encoding (RFC 9110 §8.4.1), skip it so
			// "identity, gzip" is treated the same as "gzip".
			continue;
		}

		if token.eq_ignore_ascii_case(GZIP) {
			supported_count += 1;
			single_supported = Some(GZIP);
		} else if token.eq_ignore_ascii_case(DEFLATE) {
			supported_count += 1;
			single_supported = Some(DEFLATE);
		} else if token.eq_ignore_ascii_case(BR) {
			supported_count += 1;
			single_supported = Some(BR);
		} else if token.eq_ignore_ascii_case(ZSTD) {
			supported_count += 1;
			single_supported = Some(ZSTD);
		} else {
			has_unknown = true;
		}
	}

	if has_unknown {
		return EncodingDecision::Unsupported;
	}

	// Strict policy: identity-only => None; >1 supported => Multiple.
	if supported_count == 0 {
		return EncodingDecision::None;
	}

	if supported_count > 1 {
		return EncodingDecision::Multiple;
	}

	match single_supported {
		Some(enc) => EncodingDecision::Single(enc),
		None => EncodingDecision::Unsupported,
	}
}

/// Decompresses an HTTP body stream, returning a new body that yields decompressed chunks.
///
/// Use this for streaming responses (SSE, large files) where you can't buffer the entire body.
/// If encoding is None or identity, returns the body unchanged.
/// If encoding is unsupported or multi-encoded, returns an error.
pub fn decompress_body(
	mut body: crate::http::Body,
	encoding: Option<&ContentEncoding>,
) -> Result<(crate::http::Body, Option<&'static str>), Error> {
	match encoding {
		None => Ok((body, None)),
		Some(ce) => match detect_encoding(ce) {
			EncodingDecision::Single(enc) => {
				let decoded = decompress_body_with_encoding(body.take_content(), enc)?;
				body.replace_content(decoded.into());
				Ok((body, Some(enc)))
			},
			EncodingDecision::None => Ok((body, None)),
			EncodingDecision::Multiple | EncodingDecision::Unsupported => Err(Error::UnsupportedEncoding),
		},
	}
}

fn decompress_body_with_encoding<B>(body: B, encoding: &str) -> Result<axum_core::body::Body, Error>
where
	B: Body + Send + Unpin + 'static,
	B::Data: Send,
	B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
	let byte_stream = body.into_data_stream().map_err(std::io::Error::other);
	let stream_reader = BufReader::new(StreamReader::new(byte_stream));

	let decoder: Box<dyn AsyncRead + Unpin + Send> = match encoding {
		GZIP => Box::new(GzipDecoder::new(stream_reader)),
		DEFLATE => Box::new(ZlibDecoder::new(stream_reader)),
		BR => Box::new(BrotliDecoder::new(stream_reader)),
		// Caps the window at 8 MiB (RFC 9659). Brotli decoding is limited to RFC 7932 windows (at most
		// 16 MiB) by default.
		ZSTD => Box::new(ZstdDecoder::new_for_http(stream_reader)),
		_ => return Err(Error::UnsupportedEncoding),
	};

	// Each decoded chunk consumes cooperative budget, so consumers that discard data still yield.
	let stream = ReaderStream::new(decoder).then(|chunk| async move {
		tokio::task::consume_budget().await;
		chunk
	});
	Ok(axum_core::body::Body::from_stream(stream))
}

/// Buffer and decompress within the attached body deadline, limiting decoded bytes.
/// Adds no timeout when no deadline is attached.
pub async fn to_bytes_with_decompression(
	body: crate::http::Body,
	encoding: Option<&ContentEncoding>,
	limit: usize,
) -> Result<(Option<&'static str>, Bytes), Error> {
	match encoding {
		None => {
			// No encoding - use optimized direct body read
			Ok((None, body.into_bytes(limit).await.map_err(map_body_error)?))
		},
		Some(ce) => match detect_encoding(ce) {
			EncodingDecision::Single(enc) => {
				let deadline = body.deadline();
				let read = decode_body(body.into_boxed(), enc, limit);
				let bytes = match deadline {
					Some(deadline) => tokio::time::timeout_at(deadline, read)
						.await
						.map_err(axum_core::Error::new)??,
					None => read.await?,
				};
				Ok((Some(enc), bytes))
			},
			EncodingDecision::None => Ok((None, body.into_bytes(limit).await.map_err(map_body_error)?)),
			EncodingDecision::Multiple | EncodingDecision::Unsupported => Err(Error::UnsupportedEncoding),
		},
	}
}

fn encoder<'a, R: tokio::io::AsyncBufRead + Unpin + Send + 'a>(
	reader: R,
	encoding: &str,
) -> Result<Box<dyn AsyncRead + Unpin + Send + 'a>, Error> {
	Ok(match encoding {
		GZIP => Box::new(GzipEncoder::new(reader)),
		DEFLATE => Box::new(ZlibEncoder::new(reader)),
		// The brotli default (11) is far too slow for on-the-fly compression; 4 matches nginx.
		BR => Box::new(BrotliEncoder::with_quality(
			reader,
			async_compression::Level::Precise(4),
		)),
		ZSTD => Box::new(ZstdEncoder::new(reader)),
		_ => return Err(Error::UnsupportedEncoding),
	})
}

pub async fn encode_body(body: &[u8], encoding: &str) -> Result<Bytes, axum_core::Error> {
	let encoder = encoder(BufReader::new(body), encoding)?;

	// Preallocate assuming ~50% compression (it can grow if we are wrong)
	read_to_bytes(encoder, body.len() / 2)
		.await
		.map_err(Into::into)
}

/// Compress a body as it is sent instead of buffering it again. Trailers are passed through
/// after the encoded data.
///
/// Buffered LLM responses use this at the final response boundary: policies need plaintext while
/// evaluating and replacing `response.body`, but the selected upstream encoding must be restored
/// after those policies have finished.
pub fn encode_body_stream(
	body: axum_core::body::Body,
	encoding: &str,
) -> Result<axum_core::body::Body, Error> {
	let trailers = std::sync::Arc::new(std::sync::Mutex::new(None));
	let captured = trailers.clone();
	let byte_stream =
		TryStreamExt::map_err(http_body_util::BodyStream::new(body), std::io::Error::other)
			.try_filter_map(move |frame| {
				let data = match frame.into_data() {
					Ok(data) => Some(data),
					Err(frame) => {
						if let Ok(t) = frame.into_trailers() {
							*captured.lock().expect("trailers lock") = Some(t);
						}
						None
					},
				};
				std::future::ready(Ok(data))
			});
	let encoder = encoder(BufReader::new(StreamReader::new(byte_stream)), encoding)?;
	let frames = ReaderStream::new(encoder)
		.map_ok(http_body::Frame::data)
		.chain(
			futures_util::stream::once(async move {
				trailers
					.lock()
					.expect("trailers lock")
					.take()
					.map(|t| Ok(http_body::Frame::trailers(t)))
			})
			.filter_map(std::future::ready),
		);
	Ok(axum_core::body::Body::new(http_body_util::StreamBody::new(
		frames,
	)))
}

async fn decode_body<B>(body: B, encoding: &str, limit: usize) -> Result<Bytes, Error>
where
	B: Body<Data = Bytes> + Send + Unpin + 'static,
	B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
	// Compose streaming decompression with optimized body reading
	let decompressed = decompress_body_with_encoding(body, encoding)?;
	read_body_with_limit(decompressed, limit).await
}

async fn read_to_bytes<R>(mut reader: R, initial_capacity: usize) -> Result<Bytes, Error>
where
	R: AsyncRead + Unpin,
{
	let mut buffer = bytes::BytesMut::with_capacity(initial_capacity);
	loop {
		let n = reader.read_buf(&mut buffer).await?;
		if n == 0 {
			break;
		}
	}
	Ok(buffer.freeze())
}

async fn read_body_with_limit(body: axum_core::body::Body, limit: usize) -> Result<Bytes, Error> {
	axum::body::to_bytes(body, limit)
		.await
		.map_err(map_body_error)
}

fn map_body_error(err: axum_core::Error) -> Error {
	if is_length_limit_error(&err) {
		Error::LimitExceeded
	} else {
		Error::Body(err)
	}
}

fn is_length_limit_error(err: &axum_core::Error) -> bool {
	agent_http::is_length_limit_error(err)
}

#[cfg(test)]
mod tests {
	use headers::HeaderMapExt;
	use http_body_util::BodyExt;

	use super::*;
	use crate::http::Body;

	#[tokio::test]
	async fn test_decompress_unsupported() {
		let body = Body::from("hello");
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_static("unsupported"),
		);
		let ce = headers.typed_get::<ContentEncoding>().unwrap();
		let result = decompress_body(body, Some(&ce));
		assert!(matches!(result, Err(Error::UnsupportedEncoding)));
	}

	#[tokio::test]
	async fn test_to_bytes_limit_exceeded() {
		let body = Body::from("this is too long");
		let result = to_bytes_with_decompression(body, None, 5).await;
		assert!(matches!(result, Err(Error::LimitExceeded)));
	}

	#[tokio::test]
	async fn test_to_bytes_unsupported() {
		let body = Body::from("hello");
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_static("unsupported"),
		);
		let ce = headers.typed_get::<ContentEncoding>().unwrap();
		let result = to_bytes_with_decompression(body, Some(&ce), 100).await;
		assert!(matches!(result, Err(Error::UnsupportedEncoding)));
	}

	#[tokio::test]
	async fn test_identity_passthrough() {
		let body = Body::from("hello");
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_static("identity"),
		);
		let ce = headers.typed_get::<ContentEncoding>().unwrap();
		let (encoding, bytes) = to_bytes_with_decompression(body, Some(&ce), 100)
			.await
			.unwrap();
		assert!(encoding.is_none());
		assert_eq!(bytes, Bytes::from_static(b"hello"));
	}

	#[tokio::test]
	async fn test_multi_encoding_rejected() {
		// Multiple encodings (e.g., "gzip, br") should be rejected since we don't
		// support chain decoding
		let body = Body::from("hello");
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_static("gzip, br"),
		);
		let ce = headers.typed_get::<ContentEncoding>().unwrap();
		let result = to_bytes_with_decompression(body, Some(&ce), 100).await;
		assert!(matches!(result, Err(Error::UnsupportedEncoding)));
	}

	#[tokio::test]
	async fn test_identity_gzip_allowed() {
		// identity, gzip should be treated as gzip (identity is a no-op per RFC 9110)
		let original = b"hello world";
		let compressed = encode_body(original, GZIP).await.unwrap();
		let body = Body::from(compressed);
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_static("identity, gzip"),
		);
		let ce = headers.typed_get::<ContentEncoding>().unwrap();
		let (decompressed_body, encoding) = decompress_body(body, Some(&ce)).unwrap();
		let bytes = decompressed_body.collect().await.unwrap().to_bytes();
		assert_eq!(bytes, original.as_slice());
		assert_eq!(encoding, Some(GZIP));
	}

	fn make_content_encoding(enc: &str) -> ContentEncoding {
		let mut headers = crate::http::HeaderMap::new();
		headers.insert(
			crate::http::header::CONTENT_ENCODING,
			crate::http::HeaderValue::from_str(enc).unwrap(),
		);
		headers.typed_get::<ContentEncoding>().unwrap()
	}

	#[tokio::test]
	async fn test_streaming_decompression_round_trip() {
		// Test decompress_body (streaming path used for SSE/MCP)
		let original = b"hello world from a streaming decompressor test";
		let compressed = encode_body(original, GZIP).await.unwrap();
		let body = Body::from(compressed);
		let ce = make_content_encoding(GZIP);
		let (decompressed_body, enc) = decompress_body(body, Some(&ce)).unwrap();
		let bytes = decompressed_body.collect().await.unwrap().to_bytes();
		assert_eq!(bytes, original.as_slice());
		assert_eq!(enc, Some(GZIP));
	}

	#[tokio::test]
	async fn test_streaming_decompression_none_passthrough() {
		// decompress_body with no encoding returns the body unchanged
		let body = Body::from("hello");
		let (body, enc) = decompress_body(body, None).unwrap();
		let bytes = body.collect().await.unwrap().to_bytes();
		assert_eq!(bytes.as_ref(), b"hello");
		assert!(enc.is_none());
	}

	#[tokio::test]
	async fn test_buffered_decompression_round_trip() {
		// Test to_bytes_with_decompression (buffered path used for non-streaming LLM responses)
		let original = b"buffered decompression test payload";
		let compressed = encode_body(original, GZIP).await.unwrap();
		let body = Body::from(compressed);
		let ce = make_content_encoding(GZIP);
		let (enc, bytes) = to_bytes_with_decompression(body, Some(&ce), 1024)
			.await
			.unwrap();
		assert_eq!(bytes, original.as_slice());
		assert_eq!(enc, Some(GZIP));
	}

	#[tokio::test]
	async fn test_buffered_decompression_limit_exceeded() {
		// Decompressed output exceeds the limit
		let original = b"this payload will exceed the tiny limit after decompression";
		let compressed = encode_body(original, GZIP).await.unwrap();
		let body = Body::from(compressed);
		let ce = make_content_encoding(GZIP);
		let result = to_bytes_with_decompression(body, Some(&ce), 10).await;
		assert!(matches!(result, Err(Error::LimitExceeded)));
	}

	#[tokio::test]
	async fn test_oversized_window_rejected() {
		// Empty streams declaring windows the decoder would allocate up front: Large Window Brotli
		// with a 1 GiB window, and a zstd frame with a 16 MiB window.
		let cases: [(&str, &[u8]); 2] = [
			(BR, &[0x11, 0xde]),
			(
				ZSTD,
				&[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x70, 0x01, 0x00, 0x00],
			),
		];
		for (enc, stream) in cases {
			let ce = make_content_encoding(enc);
			let result =
				to_bytes_with_decompression(Body::from(Bytes::from_static(stream)), Some(&ce), 1024).await;
			assert!(matches!(result, Err(Error::Body(_))), "{enc}: {result:?}");
		}
	}

	#[tokio::test(start_paused = true)]
	async fn test_buffered_decompression_deadline() {
		use std::convert::Infallible;
		use std::time::Duration;

		use futures_util::StreamExt;
		use tokio::time::{Instant, advance};

		let compressed = encode_body(b"hello", GZIP).await.unwrap();
		let stream = futures_util::stream::once(async move {
			Ok::<_, Infallible>(compressed.slice(..compressed.len() - 1))
		})
		.chain(futures_util::stream::pending());
		let mut body = Body::from_stream(stream);
		let start = Instant::now();
		body.set_deadline(start + Duration::from_secs(5));
		advance(Duration::from_secs(3)).await;

		let ce = make_content_encoding(GZIP);
		let result = to_bytes_with_decompression(body, Some(&ce), 1024).await;
		assert!(matches!(result, Err(Error::Body(_))));
		assert_eq!(Instant::now() - start, Duration::from_secs(5));
	}
}
