use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::errors::Error;
use crate::crypto::digest::{sha256, sha512};

/// Verify a `Content-Digest` header (RFC 9530) against the request body.
///
/// The header is a dictionary of `algorithm=:base64:` entries. Every entry with a supported
/// algorithm (`sha-256`, `sha-512`) must match the body; unsupported algorithms are skipped. At
/// least one supported entry is required, otherwise the body is effectively unverified.
pub fn verify_content_digest(header: &str, body: &[u8]) -> Result<(), Error> {
	let mut verified = false;
	for entry in header.split(',') {
		let (algorithm, value) = entry
			.trim()
			.split_once('=')
			.ok_or_else(|| Error::InvalidHeader(format!("invalid content-digest entry: {entry}")))?;
		let computed = match algorithm.trim().to_ascii_lowercase().as_str() {
			"sha-256" => sha256(body).to_vec(),
			"sha-512" => sha512(body).to_vec(),
			_ => continue,
		};
		let encoded = value
			.trim()
			.strip_prefix(':')
			.and_then(|v| v.strip_suffix(':'))
			.ok_or_else(|| Error::InvalidHeader(format!("invalid content-digest value: {value}")))?;
		if STANDARD.decode(encoded)? != computed {
			return Err(Error::ContentDigestMismatch);
		}
		verified = true;
	}
	if verified {
		Ok(())
	} else {
		Err(Error::UnsupportedAlgorithm(format!(
			"no supported content-digest algorithm in: {header}"
		)))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const BODY: &[u8] = br#"{"hello": "world"}"#;
	const SHA256: &str = "sha-256=:X48E9qOokqqrvdts8nOJRJN3OWDUoyWxBf7kbu9DBPE=:";
	const SHA512: &str = "sha-512=:WZDPaVn/7XgHaAy8pmojAkGWoRx2UFChF41A2svX+TaPm+AbwAgBWnrIiYllu7BNNyealdVLvRwEmTHWXvJwew==:";

	#[test]
	fn accepts_matching_digests() {
		verify_content_digest(SHA256, BODY).unwrap();
		verify_content_digest(SHA512, BODY).unwrap();
		verify_content_digest(&format!("{SHA256}, {SHA512}"), BODY).unwrap();
		// Case-insensitive algorithm names; unknown algorithms are skipped.
		let mixed = SHA256.replacen("sha-256", "SHA-256", 1);
		verify_content_digest(&format!("md5=:AAAA:, {mixed}"), BODY).unwrap();
	}

	#[test]
	fn rejects_mismatched_body() {
		assert!(matches!(
			verify_content_digest(SHA256, b"tampered"),
			Err(Error::ContentDigestMismatch)
		));
		// One bad entry fails the whole header.
		assert!(matches!(
			verify_content_digest(&format!("{SHA512}, sha-256=:AAAA:"), BODY),
			Err(Error::ContentDigestMismatch)
		));
	}

	#[test]
	fn rejects_unsupported_or_malformed() {
		assert!(matches!(
			verify_content_digest("md5=:AAAA:", BODY),
			Err(Error::UnsupportedAlgorithm(_))
		));
		assert!(verify_content_digest("sha-256=AAAA", BODY).is_err());
		assert!(verify_content_digest("garbage", BODY).is_err());
	}
}
