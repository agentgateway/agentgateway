//! Cross-implementation wire-compatibility tests against
//! `aauth-test-vectors.json` — the same fixtures used by the reference Python validator at
//! https://github.com/christian-posta/extauth-aauth-resource. Failures here indicate the Rust
//! implementation has diverged from the reference wire format.

use std::collections::HashMap;

use jsonwebtoken::jwk::{Jwk, ThumbprintHash};
use serde_json::Value;

use super::base::build_signature_base;
use super::headers::{parse_signature, parse_signature_input, parse_signature_key};
use super::test_support::{COMPONENTS, hwk_header, sign, signature_params};
use super::{prepare, verify_content_digest};
use crate::crypto::ed25519::KeyPair;

const VECTORS: &str = include_str!("aauth-test-vectors.json");

fn vectors() -> Value {
	serde_json::from_str(VECTORS).expect("test vectors must parse")
}

/// The reference Ed25519 key from the vectors.
fn reference_key() -> KeyPair {
	let hex = vectors()["test_keys"]["ed25519"]["private_key_bytes_hex"]
		.as_str()
		.unwrap()
		.to_string();
	let seed: Vec<u8> = (0..hex.len())
		.step_by(2)
		.map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
		.collect();
	KeyPair::from_seed(&seed)
}

#[test]
fn content_digest_matches_reference_vectors() {
	for tc in vectors()["content_digest_tests"].as_array().unwrap() {
		let body = tc["body_string"].as_str().unwrap().as_bytes();
		let expected = tc["expected_digest"].as_str().unwrap();
		verify_content_digest(expected, body)
			.unwrap_or_else(|e| panic!("content_digest case {} failed: {e}", tc["id"]));
	}
}

#[test]
fn jwk_thumbprint_matches_reference_vectors() {
	let mut checked = 0usize;
	for tc in vectors()["jwk_thumbprint_tests"].as_array().unwrap() {
		// Some vector cases (e.g. EC P-256) omit `expected_thumbprint`; just exercise the parser.
		let jwk: Jwk = serde_json::from_value(tc["jwk"].clone()).unwrap();
		let Some(expected) = tc["expected_thumbprint"].as_str() else {
			continue;
		};
		assert_eq!(
			jwk.thumbprint(ThumbprintHash::SHA256).unwrap(),
			expected,
			"thumbprint case {} mismatched",
			tc["id"]
		);
		checked += 1;
	}
	assert!(checked > 0, "no thumbprint cases exercised");
}

#[test]
fn signature_base_matches_reference_vectors() {
	for tc in vectors()["signature_base_tests"].as_array().unwrap() {
		let id = tc["id"].as_str().unwrap();
		let request = &tc["request"];

		let mut headers: HashMap<String, String> = request["headers"]
			.as_object()
			.unwrap()
			.iter()
			.map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
			.collect();
		if let Some(sk) = tc["signature_key_header"].as_str() {
			headers.insert("Signature-Key".to_string(), sk.to_string());
		}

		let covered: Vec<&str> = tc["covered_components"]
			.as_array()
			.unwrap()
			.iter()
			.map(|v| v.as_str().unwrap())
			.collect();
		let mut params = signature_params(
			&covered,
			tc["signature_params"]["created"].as_u64().unwrap(),
		);
		if let Some(keyid) = tc["signature_params"]["keyid"].as_str() {
			params.push_str(&format!(";keyid=\"{keyid}\""));
		}

		let base = build_signature_base(
			request["method"].as_str().unwrap(),
			request["authority"].as_str().unwrap(),
			request["path"].as_str().unwrap(),
			request["query"].as_str(),
			&headers,
			&covered,
			&params,
		)
		.unwrap_or_else(|e| panic!("signature_base case {id} failed to build: {e}"));
		// Some vectors only publish `expected_signature_input`, because the full base depends on
		// header values that differ between reference implementations.
		if let Some(expected_base) = tc["expected_signature_base"].as_str() {
			assert_eq!(base, expected_base, "signature_base case {id} mismatched");
		}
		if let Some(expected_input) = tc["expected_signature_input"].as_str() {
			let label = expected_input.split('=').next().unwrap();
			assert_eq!(
				format!("{label}={params}"),
				expected_input,
				"signature_input case {id} mismatched"
			);
		}
	}
}

#[test]
fn signature_key_parsing_matches_reference_vectors() {
	let v = vectors();
	for tc in v["signature_key_header_tests"].as_array().unwrap() {
		let id = tc["id"].as_str().unwrap();
		let header = tc["expected_header"].as_str().unwrap();
		let parsed = parse_signature_key(header)
			.unwrap_or_else(|e| panic!("signature_key parsing case {} failed: {}", id, e));

		// Some vectors put parsed expectations under `parsed`, others use top-level fields.
		// Accept both shapes.
		let parsed_section = &tc["parsed"];
		let expected_label = parsed_section["label"]
			.as_str()
			.or_else(|| tc["label"].as_str())
			.unwrap_or_else(|| panic!("case {} has no expected label", id));
		let expected_scheme = parsed_section["scheme"]
			.as_str()
			.or_else(|| tc["scheme"].as_str())
			.unwrap_or_else(|| panic!("case {} has no expected scheme", id));
		assert_eq!(parsed.label, expected_label, "label mismatch on {}", id);
		assert_eq!(parsed.scheme, expected_scheme, "scheme mismatch on {}", id);

		let expected_params = parsed_section["params"]
			.as_object()
			.or_else(|| tc["params"].as_object());
		if let Some(expected_params) = expected_params {
			for (k, v) in expected_params {
				let Some(want) = v.as_str() else { continue };
				assert_eq!(
					parsed.params.get(k).map(String::as_str),
					Some(want),
					"param {} mismatch on {}",
					k,
					id
				);
			}
		}
	}
}

#[test]
fn signature_input_parsing_matches_reference_vectors() {
	let v = vectors();
	for tc in v["signature_input_parsing_tests"].as_array().unwrap() {
		let id = tc["id"].as_str().unwrap();
		let header = tc["input"].as_str().unwrap();
		let parsed = parse_signature_input(header)
			.unwrap_or_else(|e| panic!("signature_input parsing case {} failed: {}", id, e));
		let expected = &tc["expected"];
		assert_eq!(
			parsed.label,
			expected["label"].as_str().unwrap(),
			"label mismatch on {}",
			id
		);

		let expected_comps: Vec<&str> = expected["components"]
			.as_array()
			.unwrap()
			.iter()
			.map(|c| c.as_str().unwrap())
			.collect();
		assert_eq!(
			parsed
				.components
				.iter()
				.map(String::as_str)
				.collect::<Vec<_>>(),
			expected_comps,
			"components mismatch on {}",
			id
		);

		assert_eq!(
			parsed.created,
			expected["params"]["created"].as_u64().unwrap(),
			"created mismatch on {}",
			id
		);
		// Other parameters are not interpreted, only carried verbatim into the signature base.
		if let Some(keyid) = expected["params"]["keyid"].as_str() {
			assert!(
				parsed.raw_value.contains(&format!("keyid=\"{keyid}\"")),
				"keyid missing from raw value on {id}"
			);
		}
	}
}

#[test]
fn signature_parsing_matches_reference_vectors() {
	let v = vectors();
	for tc in v["signature_parsing_tests"].as_array().unwrap() {
		let id = tc["id"].as_str().unwrap();
		let header = tc["input"].as_str().unwrap();
		let (label, bytes) = parse_signature(header)
			.unwrap_or_else(|e| panic!("signature parsing case {} failed: {}", id, e));
		let expected = &tc["expected"];
		assert_eq!(
			label,
			expected["label"].as_str().unwrap(),
			"label mismatch on {}",
			id
		);

		// Decode the expected base64 to compare bytes — the same byte sequence may be encoded
		// with or without padding, so don't compare the string form.
		let expected_b64 = expected["signature_base64"].as_str().unwrap();
		use base64::Engine;
		let expected_bytes = base64::engine::general_purpose::STANDARD
			.decode(expected_b64)
			.unwrap_or_else(|e| panic!("expected base64 invalid on {}: {}", id, e));
		assert_eq!(bytes, expected_bytes, "signature bytes mismatch on {}", id);
	}
}

#[test]
fn label_consistency_cases_behave_as_expected() {
	// Reach into the header strings directly (without invoking the byte-decoding signature
	// parser) — vectors use placeholder values like `sig1=:abc123==:` that aren't valid base64.
	// We only need the label here.
	fn label_of(s: &str) -> Option<&str> {
		s.split('=').next()
	}

	let v = vectors();
	for tc in v["label_consistency_tests"].as_array().unwrap() {
		let id = tc["id"].as_str().unwrap();
		let sk_label = label_of(tc["signature_key"].as_str().unwrap()).unwrap();
		let si_label = label_of(tc["signature_input"].as_str().unwrap()).unwrap();
		let s_label = label_of(tc["signature"].as_str().unwrap()).unwrap();
		let consistent = sk_label == si_label && sk_label == s_label;
		assert_eq!(
			consistent,
			tc["expected_valid"].as_bool().unwrap(),
			"label consistency case {} mismatched",
			id
		);
	}
}

/// Sign with the reference key and verify, with a query and an authority that differs from the
/// listener the gateway received the request on.
#[test]
fn end_to_end_hwk_round_trip() {
	let key = reference_key();
	let sig_key_value = hwk_header("sig1", &key.public_key());
	let mut headers = HashMap::from([("Signature-Key".to_string(), sig_key_value.clone())]);
	let components = ["@method", "@authority", "@path", "@query", "signature-key"];
	let query = Some("user=alice&limit=10");
	let created = super::test_support::now();
	let signed = sign(
		&key,
		"sig1",
		"GET",
		"resource.example",
		"/api/data",
		query,
		&headers,
		&components,
		created,
	);
	headers.insert("Signature-Input".to_string(), signed.signature_input);
	headers.insert("Signature".to_string(), signed.signature);

	let sig_key = parse_signature_key(&sig_key_value).unwrap();
	prepare(
		"GET",
		"resource.example",
		"/api/data",
		query,
		&headers,
		&sig_key,
		60,
	)
	.unwrap()
	.verify(&key.public_key())
	.expect("verification should succeed");
}

/// Regression test for an interop bug found via the Go `sign-request` reference client.
///
/// The Go signer emits `Signature-Input` parameters in `created;alg;keyid` order. The verifier
/// must reproduce the `@signature-params` line byte-for-byte (RFC 9421 §2.5). An earlier
/// version rebuilt the parameters from parsed fields in a fixed order, which produced a
/// different signature base and failed verification even though every value matched.
#[test]
fn verifier_preserves_signature_input_param_ordering() {
	let key = reference_key();
	let sig_key_value = hwk_header("sig", &key.public_key());
	let created = super::test_support::now();
	let params = format!(
		r#"("@method" "@authority" "@path" "signature-key");created={created};alg="ed25519";keyid="sig""#
	);

	let mut headers = HashMap::from([("Signature-Key".to_string(), sig_key_value.clone())]);
	let base = format!(
		"\"@method\": GET\n\"@authority\": example.com\n\"@path\": /\n\"signature-key\": {sig_key_value}\n\"@signature-params\": {params}"
	);
	let signature = base64::Engine::encode(
		&base64::engine::general_purpose::STANDARD,
		key.sign(base.as_bytes()),
	);
	headers.insert("Signature-Input".to_string(), format!("sig={params}"));
	headers.insert("Signature".to_string(), format!("sig=:{signature}:"));

	let sig_key = parse_signature_key(&sig_key_value).unwrap();
	prepare("GET", "example.com", "/", None, &headers, &sig_key, 60)
		.unwrap()
		.verify(&key.public_key())
		.expect("verifier must preserve the original parameter ordering");
	// Sanity: the helper's default ordering would not have produced this base.
	assert_ne!(params, signature_params(&COMPONENTS, created));
}
