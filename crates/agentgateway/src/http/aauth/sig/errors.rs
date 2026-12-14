use thiserror::Error;

/// Errors from RFC 9421 HTTP Message Signatures and the HTTP Signature Keys spec.
#[derive(Debug, Error)]
pub enum Error {
	#[error("label mismatch across headers")]
	LabelMismatch,

	#[error("signature created timestamp outside valid window")]
	TimestampExpired,

	#[error("missing required component: {0}")]
	MissingComponent(&'static str),

	#[error("signature verification failed: {0}")]
	InvalidSignature(String),

	#[error("unsupported algorithm: {0}")]
	UnsupportedAlgorithm(String),

	#[error("content-digest verification failed")]
	ContentDigestMismatch,

	#[error("invalid header format: {0}")]
	InvalidHeader(String),

	#[error("base64 decode error: {0}")]
	Base64(#[from] base64::DecodeError),
}
