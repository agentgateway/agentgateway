use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use super::base::build_signature_base;
use super::errors::Error;
use super::headers::{SignatureKey, parse_signature, parse_signature_input};
use crate::crypto::ed25519::PublicKey;

/// Components every AAuth signature must cover.
const REQUIRED_COMPONENTS: [&str; 4] = ["@method", "@authority", "@path", "signature-key"];

/// A signature that passed every check that does not need the signing key.
#[derive(Debug)]
pub struct PreparedSignature {
	base: String,
	signature: Vec<u8>,
	/// The signature covers `content-digest`, so the caller must check the body against it.
	pub covers_content_digest: bool,
}

/// Parse and check an RFC 9421 signature without resolving its key.
///
/// Checks that `Signature-Input` and `Signature` carry the same label as `sig_key`, that
/// `created` is within `timestamp_tolerance` seconds of now, and the AAuth coverage profile:
/// [`REQUIRED_COMPONENTS`] are covered, and `content-digest` / `authorization` are covered
/// whenever the request carries them. It then builds the signature base.
///
/// This runs before key resolution so a request that fails these checks never triggers a JWKS
/// fetch.
///
/// `authority` is the request authority the client signed against; `headers` must contain the
/// signature headers. Header names are matched case-insensitively.
pub fn prepare(
	method: &str,
	authority: &str,
	path: &str,
	query: Option<&str>,
	headers: &HashMap<String, String>,
	sig_key: &SignatureKey,
	timestamp_tolerance: u64,
) -> Result<PreparedSignature, Error> {
	let header = |name: &str| {
		headers
			.iter()
			.find(|(k, _)| k.eq_ignore_ascii_case(name))
			.map(|(_, v)| v.as_str())
	};
	let input = parse_signature_input(
		header("signature-input")
			.ok_or_else(|| Error::InvalidHeader("missing Signature-Input".to_string()))?,
	)?;
	let (label, signature) = parse_signature(
		header("signature").ok_or_else(|| Error::InvalidHeader("missing Signature".to_string()))?,
	)?;
	if sig_key.label != input.label || sig_key.label != label {
		return Err(Error::LabelMismatch);
	}

	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_err(|_| Error::InvalidHeader("system clock before UNIX epoch".to_string()))?
		.as_secs();
	if now.abs_diff(input.created) > timestamp_tolerance {
		tracing::debug!(
			created = input.created,
			now,
			tolerance = timestamp_tolerance,
			"http-message-sig: signature timestamp outside tolerance"
		);
		return Err(Error::TimestampExpired);
	}

	// Component identifiers are case-insensitive for header names (RFC 9421 §2).
	let covers = |name: &str| {
		input
			.components
			.iter()
			.any(|c| c.eq_ignore_ascii_case(name))
	};
	if let Some(missing) = REQUIRED_COMPONENTS.into_iter().find(|c| !covers(c)) {
		return Err(Error::MissingComponent(missing));
	}
	for name in ["content-digest", "authorization"] {
		if header(name).is_some() && !covers(name) {
			return Err(Error::InvalidSignature(format!(
				"{name} header present but not covered"
			)));
		}
	}

	let components: Vec<&str> = input.components.iter().map(String::as_str).collect();
	let base = build_signature_base(
		method,
		authority,
		path,
		query,
		headers,
		&components,
		&input.raw_value,
	)?;
	Ok(PreparedSignature {
		base,
		signature,
		covers_content_digest: covers("content-digest"),
	})
}

impl PreparedSignature {
	/// Verify the Ed25519 signature over the signature base.
	pub fn verify(&self, key: &PublicKey) -> Result<(), Error> {
		if key.verify(self.base.as_bytes(), &self.signature) {
			Ok(())
		} else {
			tracing::debug!(
				signature_base = %self.base.replace('\n', "\\n"),
				"http-message-sig: Ed25519 signature verification failed"
			);
			Err(Error::InvalidSignature(
				"Ed25519 signature verification failed".to_string(),
			))
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::crypto::ed25519::KeyPair;
	use crate::http::aauth::sig::headers::parse_signature_key;
	use crate::http::aauth::sig::test_support::{COMPONENTS, hwk_header, now, sign};

	/// Headers for a request signed by `key` over `components`, plus the parsed Signature-Key.
	fn signed(
		key: &KeyPair,
		authority: &str,
		components: &[&str],
		extra: &[(&str, &str)],
	) -> (HashMap<String, String>, SignatureKey) {
		let mut headers: HashMap<String, String> = extra
			.iter()
			.map(|(k, v)| (k.to_string(), v.to_string()))
			.collect();
		let sig_key = hwk_header("sig1", &key.public_key());
		headers.insert("Signature-Key".to_string(), sig_key.clone());
		let signed = sign(
			key,
			"sig1",
			"GET",
			authority,
			"/",
			None,
			&headers,
			components,
			now(),
		);
		headers.insert("Signature-Input".to_string(), signed.signature_input);
		headers.insert("Signature".to_string(), signed.signature);
		(headers, parse_signature_key(&sig_key).unwrap())
	}

	fn prepare_get(
		headers: &HashMap<String, String>,
		sig_key: &SignatureKey,
		authority: &str,
	) -> Result<PreparedSignature, Error> {
		prepare("GET", authority, "/", None, headers, sig_key, 60)
	}

	#[test]
	fn round_trip() {
		let key = KeyPair::generate();
		let (headers, sig_key) = signed(&key, "example.com", &COMPONENTS, &[]);
		let prepared = prepare_get(&headers, &sig_key, "example.com").unwrap();
		assert!(!prepared.covers_content_digest);
		prepared.verify(&key.public_key()).unwrap();
	}

	#[test]
	fn wrong_key_or_authority_fails_verification() {
		let key = KeyPair::generate();
		let (headers, sig_key) = signed(&key, "example.com", &COMPONENTS, &[]);
		let prepared = prepare_get(&headers, &sig_key, "example.com").unwrap();
		assert!(prepared.verify(&KeyPair::generate().public_key()).is_err());
		// The verifier uses the authority it is given, not the one the client signed.
		let other = prepare_get(&headers, &sig_key, "other.example").unwrap();
		assert!(other.verify(&key.public_key()).is_err());
	}

	#[test]
	fn label_mismatch_rejected() {
		let key = KeyPair::generate();
		let (mut headers, sig_key) = signed(&key, "example.com", &COMPONENTS, &[]);
		let input = headers["Signature-Input"].replacen("sig1=", "sig2=", 1);
		headers.insert("Signature-Input".to_string(), input);
		assert!(matches!(
			prepare_get(&headers, &sig_key, "example.com"),
			Err(Error::LabelMismatch)
		));
	}

	#[test]
	fn stale_timestamp_rejected() {
		let key = KeyPair::generate();
		let sig_key_value = hwk_header("sig1", &key.public_key());
		let mut headers = HashMap::from([("Signature-Key".to_string(), sig_key_value.clone())]);
		let signed = sign(
			&key,
			"sig1",
			"GET",
			"example.com",
			"/",
			None,
			&headers,
			&COMPONENTS,
			now() - 120,
		);
		headers.insert("Signature-Input".to_string(), signed.signature_input);
		headers.insert("Signature".to_string(), signed.signature);
		let sig_key = parse_signature_key(&sig_key_value).unwrap();
		assert!(matches!(
			prepare_get(&headers, &sig_key, "example.com"),
			Err(Error::TimestampExpired)
		));
	}

	#[test]
	fn missing_required_component_rejected() {
		let key = KeyPair::generate();
		let components = ["@authority", "@path", "signature-key"];
		let (headers, sig_key) = signed(&key, "example.com", &components, &[]);
		assert!(matches!(
			prepare_get(&headers, &sig_key, "example.com"),
			Err(Error::MissingComponent("@method"))
		));
	}

	#[test]
	fn present_but_uncovered_headers_rejected() {
		let key = KeyPair::generate();
		for name in ["Authorization", "Content-Digest"] {
			let (headers, sig_key) = signed(&key, "example.com", &COMPONENTS, &[(name, "x")]);
			let err = prepare_get(&headers, &sig_key, "example.com").unwrap_err();
			assert!(err.to_string().contains("not covered"), "{name}: {err}");
		}
	}

	#[test]
	fn coverage_matches_header_names_case_insensitively() {
		// A client that lists `"Authorization"` must satisfy the lowercase coverage rule.
		let key = KeyPair::generate();
		let components = [
			"@method",
			"@authority",
			"@path",
			"signature-key",
			"Authorization",
		];
		let (headers, sig_key) = signed(
			&key,
			"example.com",
			&components,
			&[("Authorization", "Bearer x")],
		);
		prepare_get(&headers, &sig_key, "example.com")
			.unwrap()
			.verify(&key.public_key())
			.unwrap();
	}

	#[test]
	fn reports_content_digest_coverage() {
		let key = KeyPair::generate();
		let components = [
			"@method",
			"@authority",
			"@path",
			"signature-key",
			"content-digest",
		];
		let (headers, sig_key) = signed(
			&key,
			"example.com",
			&components,
			&[("Content-Digest", "sha-256=:AA==:")],
		);
		let prepared = prepare_get(&headers, &sig_key, "example.com").unwrap();
		assert!(prepared.covers_content_digest);
		prepared.verify(&key.public_key()).unwrap();
	}
}
