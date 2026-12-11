//! Test-only signing. The gateway only verifies, so everything that produces signatures and
//! signature headers lives here.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::jwk::Jwk;

use super::base::build_signature_base;
use crate::crypto::ed25519::{KeyPair, PublicKey};

/// The components every AAuth signature must cover.
pub const COMPONENTS: [&str; 4] = ["@method", "@authority", "@path", "signature-key"];

pub fn now() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs()
}

/// The Signature-Input value after `label=`: `("c1" "c2");created=N`. Component names are
/// lowercased, matching the signature base.
pub fn signature_params(components: &[&str], created: u64) -> String {
	let components: Vec<String> = components
		.iter()
		.map(|c| format!("\"{}\"", c.to_lowercase()))
		.collect();
	format!("({});created={created}", components.join(" "))
}

/// `label=hwk;kty="OKP";crv="Ed25519";x="..."`.
pub fn hwk_header(label: &str, key: &PublicKey) -> String {
	format!(
		r#"{label}=hwk;kty="OKP";crv="Ed25519";x="{}""#,
		URL_SAFE_NO_PAD.encode(key.as_bytes())
	)
}

/// `label=jwks_uri;id="...";dwk="...";kid="..."`.
pub fn jwks_uri_header(label: &str, id: &str, kid: &str, dwk: &str) -> String {
	format!(r#"{label}=jwks_uri;id="{id}";dwk="{dwk}";kid="{kid}""#)
}

/// `label=jwt;jwt="..."`.
pub fn jwt_header(label: &str, jwt: &str) -> String {
	format!(r#"{label}=jwt;jwt="{jwt}""#)
}

/// An OKP/Ed25519 JWK for `key`.
pub fn ed25519_jwk(key: &PublicKey, kid: Option<&str>) -> Jwk {
	let mut jwk = serde_json::json!({
		"kty": "OKP",
		"crv": "Ed25519",
		"x": URL_SAFE_NO_PAD.encode(key.as_bytes()),
	});
	if let Some(kid) = kid {
		jwk["kid"] = kid.into();
	}
	serde_json::from_value(jwk).unwrap()
}

/// `sha-256=:...:` for `body`.
pub fn content_digest(body: &[u8]) -> String {
	format!(
		"sha-256=:{}:",
		STANDARD.encode(crate::crypto::digest::sha256(body))
	)
}

/// Signature-Input and Signature header values.
pub struct Signed {
	pub signature_input: String,
	pub signature: String,
}

/// Sign a request per RFC 9421. `headers` must already hold every covered header, including
/// Signature-Key.
#[allow(clippy::too_many_arguments)]
pub fn sign(
	key: &KeyPair,
	label: &str,
	method: &str,
	authority: &str,
	path: &str,
	query: Option<&str>,
	headers: &HashMap<String, String>,
	components: &[&str],
	created: u64,
) -> Signed {
	let params = signature_params(components, created);
	let base =
		build_signature_base(method, authority, path, query, headers, components, &params).unwrap();
	Signed {
		signature_input: format!("{label}={params}"),
		signature: format!("{label}=:{}:", STANDARD.encode(key.sign(base.as_bytes()))),
	}
}
