use std::collections::HashMap;

use super::errors::Error;

/// Build the signature base per RFC 9421 §2.5.
///
/// `signature_params` is the raw `Signature-Input` value after `label=` (`("comp1" ...);created=...`).
/// It is reproduced byte-for-byte as the `@signature-params` line: parameter order and quoting
/// are part of the signed bytes, so rebuilding the line from parsed fields would break
/// verification for any signer that orders parameters differently.
///
/// Each covered component becomes `"<name>": <value>` in order. Derived components (`@method`,
/// `@authority`, `@path`, `@query`) come from the request line; other names are looked up
/// case-insensitively in `headers`. Lines are joined with LF, no trailing newline.
pub fn build_signature_base(
	method: &str,
	authority: &str,
	path: &str,
	query: Option<&str>,
	headers: &HashMap<String, String>,
	covered_components: &[&str],
	signature_params: &str,
) -> Result<String, Error> {
	let mut lines = Vec::with_capacity(covered_components.len() + 1);
	for component in covered_components {
		let value = match component.strip_prefix('@') {
			Some("method") => method.to_uppercase(),
			Some("authority") => authority.to_lowercase(),
			Some("path") => path.to_string(),
			Some("query") => match query {
				Some(q) if q.starts_with('?') => q.to_string(),
				Some(q) => format!("?{q}"),
				None => "?".to_string(),
			},
			Some(_) => {
				return Err(Error::InvalidHeader(format!(
					"unknown derived component: {component}"
				)));
			},
			None => headers
				.iter()
				.find(|(k, _)| k.eq_ignore_ascii_case(component))
				.map(|(_, v)| v.trim().to_string())
				.ok_or_else(|| Error::InvalidHeader(format!("missing header: {component}")))?,
		};
		lines.push(format!("\"{}\": {}", component.to_lowercase(), value));
	}
	lines.push(format!("\"@signature-params\": {signature_params}"));
	Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::http::aauth::sig::test_support::signature_params;

	const COMPONENTS: [&str; 4] = ["@method", "@authority", "@path", "signature-key"];

	fn headers(sig_key: &str) -> HashMap<String, String> {
		HashMap::from([("Signature-Key".to_string(), sig_key.to_string())])
	}

	#[test]
	fn minimal_get() {
		let sig_key =
			r#"sig1=hwk;kty="OKP";crv="Ed25519";x="JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs""#;
		let base = build_signature_base(
			"GET",
			"resource.example",
			"/api/data",
			None,
			&headers(sig_key),
			&COMPONENTS,
			&signature_params(&COMPONENTS, 1730217600),
		)
		.unwrap();

		let expected = format!(
			"\"@method\": GET\n\"@authority\": resource.example\n\"@path\": /api/data\n\"signature-key\": {sig_key}\n\"@signature-params\": (\"@method\" \"@authority\" \"@path\" \"signature-key\");created=1730217600",
		);
		assert_eq!(base, expected);
	}

	#[test]
	fn includes_query() {
		let components = ["@method", "@authority", "@path", "@query", "signature-key"];
		let base = build_signature_base(
			"GET",
			"example.com",
			"/api",
			Some("user=alice&limit=10"),
			&headers("sig1=hwk"),
			&components,
			&signature_params(&components, 1),
		)
		.unwrap();
		assert!(base.contains("\"@query\": ?user=alice&limit=10"));
	}

	#[test]
	fn missing_header_errors() {
		let components = ["@method", "signature-key"];
		let result = build_signature_base(
			"GET",
			"example.com",
			"/",
			None,
			&HashMap::new(),
			&components,
			&signature_params(&components, 1),
		);
		assert!(result.is_err());
	}

	#[test]
	fn authority_is_lowercased() {
		let components = ["@authority", "signature-key"];
		let base = build_signature_base(
			"GET",
			"Example.COM:8443",
			"/",
			None,
			&headers("sig1=hwk"),
			&components,
			&signature_params(&components, 1),
		)
		.unwrap();
		assert!(base.contains("\"@authority\": example.com:8443"));
	}
}
