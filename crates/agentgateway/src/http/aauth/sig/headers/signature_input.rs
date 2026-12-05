use crate::http::aauth::sig::errors::Error;

#[derive(Debug, Clone)]
pub struct SignatureInput {
	pub label: String,
	pub components: Vec<String>,
	/// The `created` parameter (RFC 9421 §2.3), required for the freshness check.
	pub created: u64,
	/// The full Signature-Input value verbatim (everything after `label=`), preserved so the
	/// verifier can reproduce the `@signature-params` line byte-for-byte — parameter order and
	/// quoting are part of the signature base and any reformatting breaks verification.
	pub raw_value: String,
}

/// Parse a Signature-Input header value.
///
/// Format: `label=("comp1" "comp2" ...);created=1234567890[;other params]`. Only `created` is
/// interpreted; other parameters are carried in `raw_value` for the signature base.
pub fn parse_signature_input(header: &str) -> Result<SignatureInput, Error> {
	let (label, rest) = header
		.split_once('=')
		.ok_or_else(|| Error::InvalidHeader(format!("invalid signature-input header: {header}")))?;
	let label = label.trim().to_string();
	let rest = rest.trim();

	let components_start = rest
		.find('(')
		.ok_or_else(|| Error::InvalidHeader("missing components list".to_string()))?;
	let components_end = rest[components_start..]
		.find(')')
		.ok_or_else(|| Error::InvalidHeader("unclosed components list".to_string()))?
		+ components_start;

	let components: Vec<String> = rest[components_start + 1..components_end]
		.split_whitespace()
		.map(|s| s.trim_matches('"').to_string())
		.collect();

	// `created` is REQUIRED per RFC 9421 §4.1; reject its absence rather than silently using 0,
	// which would make the freshness check meaningless under a large `timestamp_tolerance`.
	let created = rest[components_end + 1..]
		.split(';')
		.find_map(|param| param.trim().strip_prefix("created="))
		.ok_or_else(|| {
			Error::InvalidHeader("signature-input missing 'created' parameter".to_string())
		})?;
	let created = created
		.parse()
		.map_err(|_| Error::InvalidHeader(format!("invalid created timestamp: {created}")))?;

	Ok(SignatureInput {
		label,
		components,
		created,
		raw_value: rest.to_string(),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_parse_signature_input_basic() {
		let header = r#"sig1=("@method" "@authority" "@path" "signature-key");created=1730217600"#;
		let parsed = parse_signature_input(header).unwrap();
		assert_eq!(parsed.label, "sig1");
		assert_eq!(
			parsed.components,
			vec!["@method", "@authority", "@path", "signature-key"]
		);
		assert_eq!(parsed.created, 1730217600);
	}

	#[test]
	fn test_parse_signature_input_keeps_other_params_verbatim() {
		let header =
			r#"sig-b26=("date" "@method" "@path");alg="ed25519";created=1618884473;keyid="test-key""#;
		let parsed = parse_signature_input(header).unwrap();
		assert_eq!(parsed.created, 1618884473);
		assert_eq!(
			parsed.raw_value,
			r#"("date" "@method" "@path");alg="ed25519";created=1618884473;keyid="test-key""#
		);
	}

	#[test]
	fn test_parse_signature_input_rejects_bad_timestamp() {
		let header = r#"sig1=("@method");created=notanumber"#;
		assert!(parse_signature_input(header).is_err());
	}

	#[test]
	fn test_parse_signature_input_rejects_missing_created() {
		// RFC 9421 §4.1 makes `created` required. Defaulting it to 0 would silently disable
		// the verifier's freshness check on misconfigured deployments.
		let header = r#"sig1=("@method" "@authority")"#;
		let err = parse_signature_input(header).unwrap_err();
		assert!(
			matches!(err, Error::InvalidHeader(ref m) if m.contains("created")),
			"unexpected error: {err}",
		);
	}
}
