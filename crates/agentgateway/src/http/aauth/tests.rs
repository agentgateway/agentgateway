use std::collections::HashMap;

use super::*;
use crate::crypto::ed25519::KeyPair;
use crate::http::aauth::sig::test_support::{
	COMPONENTS, content_digest, ed25519_jwk, hwk_header, jwks_uri_header, now, sign,
};
use crate::test_helpers::{make_min_req_log, policy_client, test_policy};

const URL: &str = "https://example.com/api/data";

/// Runs the policy and returns the rejection response, if any. A rejection surfaces as
/// `ProxyError::DirectResponse` with the `AAuth` reason; any other error is a test failure.
async fn run_policy(policy: &AAuth, req: &mut Request) -> Option<crate::http::Response> {
	match test_policy(policy, req).await {
		Ok(_) => None,
		Err(ProxyError::DirectResponse { reason, response }) => {
			assert_eq!(reason, ProxyResponseReason::AAuth);
			Some(response.into_response())
		},
		Err(e) => panic!("policy failed: {e:?}"),
	}
}

async fn assert_rejected(policy: &AAuth, req: &mut Request) -> crate::http::Response {
	let resp = run_policy(policy, req).await.expect("expected rejection");
	assert_eq!(resp.status(), ::http::StatusCode::UNAUTHORIZED);
	assert!(req.extensions().get::<AAuthClaims>().is_none());
	resp
}

async fn assert_accepted(policy: &AAuth, req: &mut Request) -> Map<String, Value> {
	if let Some(resp) = run_policy(policy, req).await {
		let body = crate::http::read_body_with_limit(resp.into_body(), usize::MAX)
			.await
			.unwrap();
		panic!("expected accept, got: {}", String::from_utf8_lossy(&body));
	}
	req
		.extensions()
		.get::<AAuthClaims>()
		.expect("AAuthClaims should be attached")
		.inner
		.clone()
}

/// A request to `url` signed by `key` under the Signature-Key value `sig_key`. With a body, the
/// request carries a Content-Digest for it and the signature covers that header.
fn signed_request(
	url: &str,
	key: &KeyPair,
	sig_key: &str,
	created: u64,
	body: Option<&[u8]>,
) -> Request {
	let parsed = url::Url::parse(url).unwrap();
	let authority = match parsed.port() {
		Some(port) => format!("{}:{port}", parsed.host_str().unwrap()),
		None => parsed.host_str().unwrap().to_string(),
	};
	let mut headers = HashMap::from([("signature-key".to_string(), sig_key.to_string())]);
	let mut components = COMPONENTS.to_vec();
	if let Some(body) = body {
		headers.insert("content-digest".to_string(), content_digest(body));
		components.push("content-digest");
	}
	let method = if body.is_some() { "POST" } else { "GET" };
	let signed = sign(
		key,
		"sig1",
		method,
		&authority,
		parsed.path(),
		parsed.query(),
		&headers,
		&components,
		created,
	);
	headers.insert("signature-input".to_string(), signed.signature_input);
	headers.insert("signature".to_string(), signed.signature);

	let mut builder = ::http::Request::builder().method(method).uri(url);
	for (name, value) in &headers {
		builder = builder.header(name, value);
	}
	builder
		.body(
			body
				.map(|b| Body::from(b.to_vec()))
				.unwrap_or_else(Body::empty),
		)
		.unwrap()
}

fn hwk_request_at(created: u64) -> Request {
	let key = KeyPair::generate();
	signed_request(
		URL,
		&key,
		&hwk_header("sig1", &key.public_key()),
		created,
		None,
	)
}

fn hwk_request() -> Request {
	hwk_request_at(now())
}

fn empty_request() -> Request {
	::http::Request::builder()
		.uri(URL)
		.body(Body::empty())
		.unwrap()
}

fn policy(mode: Mode, required: RequiredScheme) -> AAuth {
	AAuth::new(mode, required, 60, false)
}

fn claim<'a>(claims: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
	claims.get(name).and_then(Value::as_str)
}

// ── modes ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn strict_mode_rejects_request_without_signature() {
	assert_rejected(
		&policy(Mode::Strict, RequiredScheme::Hwk),
		&mut empty_request(),
	)
	.await;
}

#[tokio::test]
async fn optional_mode_allows_request_without_signature() {
	let mut req = empty_request();
	assert!(
		run_policy(&policy(Mode::Optional, RequiredScheme::Hwk), &mut req)
			.await
			.is_none()
	);
	assert!(req.extensions().get::<AAuthClaims>().is_none());
}

#[tokio::test]
async fn permissive_mode_lets_invalid_signature_through() {
	let policy = policy(Mode::Permissive, RequiredScheme::Hwk);
	let mut req = hwk_request();
	*req.uri_mut() = "https://example.com/other".parse().unwrap();
	assert!(run_policy(&policy, &mut req).await.is_none());
	// No claims: the signature was not trusted.
	assert!(req.extensions().get::<AAuthClaims>().is_none());
}

// ── hwk ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn hwk_signature_accepted() {
	let claims = assert_accepted(
		&policy(Mode::Strict, RequiredScheme::Hwk),
		&mut hwk_request(),
	)
	.await;
	assert_eq!(claim(&claims, "scheme"), Some("hwk"));
	// Pseudonymous: no agent.
	assert!(claims.get("agent").is_none());
	assert!(claim(&claims, "thumbprint").is_some_and(|t| !t.is_empty()));
}

#[tokio::test]
async fn tampered_request_rejected() {
	let mut req = hwk_request();
	*req.uri_mut() = "https://example.com/other".parse().unwrap();
	assert_rejected(&policy(Mode::Strict, RequiredScheme::Hwk), &mut req).await;
}

#[tokio::test]
async fn stale_signature_rejected() {
	let mut req = hwk_request_at(now() - 120);
	assert_rejected(&policy(Mode::Strict, RequiredScheme::Hwk), &mut req).await;
}

#[tokio::test]
async fn scheme_below_requirement_gets_challenge() {
	let policy = policy(Mode::Strict, RequiredScheme::Jwks);
	let resp = assert_rejected(&policy, &mut hwk_request()).await;
	assert_eq!(
		resp.headers().get("AAuth-Requirement").unwrap(),
		"requirement=identity"
	);
}

// ── content-digest ──────────────────────────────────────────────────────────

#[tokio::test]
async fn covered_content_digest_is_checked_against_body() {
	let policy = policy(Mode::Strict, RequiredScheme::Hwk);
	let key = KeyPair::generate();
	let sig_key = hwk_header("sig1", &key.public_key());
	let body = br#"{"hello":"world"}"#;

	let mut req = signed_request(URL, &key, &sig_key, now(), Some(body));
	assert_accepted(&policy, &mut req).await;
	// The body is still there for the upstream.
	let forwarded = crate::http::read_body_with_limit(req.into_body(), usize::MAX)
		.await
		.unwrap();
	assert_eq!(forwarded.as_ref(), body);

	// Same signed headers, different body: the signature is valid but the body is not.
	let mut req = signed_request(URL, &key, &sig_key, now(), Some(body));
	*req.body_mut() = Body::from(r#"{"hello":"mallory"}"#);
	let resp = assert_rejected(&policy, &mut req).await;
	let error = crate::http::read_body_with_limit(resp.into_body(), usize::MAX)
		.await
		.unwrap();
	assert!(String::from_utf8_lossy(&error).contains("content-digest"));
}

// ── jwks_uri ────────────────────────────────────────────────────────────────

const ISSUER: &str = "https://issuer.example";
const AGENT_DWK: &str = "aauth-agent.json";

fn jwks_request(kid: &str) -> (Request, KeyPair) {
	let key = KeyPair::generate();
	let sig_key = jwks_uri_header("sig1", ISSUER, kid, AGENT_DWK);
	(signed_request(URL, &key, &sig_key, now(), None), key)
}

#[tokio::test]
async fn jwks_uri_signature_accepted() {
	let policy = policy(Mode::Strict, RequiredScheme::Jwks);
	let (mut req, key) = jwks_request("key-1");
	policy.jwks_cache.insert(
		ISSUER,
		AGENT_DWK,
		vec![ed25519_jwk(&key.public_key(), Some("key-1"))],
	);
	let claims = assert_accepted(&policy, &mut req).await;
	assert_eq!(claim(&claims, "scheme"), Some("jwks_uri"));
	assert_eq!(claim(&claims, "agent"), Some(ISSUER));
	assert!(claim(&claims, "thumbprint").is_some_and(|t| !t.is_empty()));
}

#[tokio::test]
async fn jwks_uri_unknown_kid_rejected() {
	let policy = policy(Mode::Strict, RequiredScheme::Jwks);
	let (mut req, _) = jwks_request("key-1");
	let decoy = ed25519_jwk(&KeyPair::generate().public_key(), Some("other"));
	policy.jwks_cache.insert(ISSUER, AGENT_DWK, vec![decoy]);
	assert_rejected(&policy, &mut req).await;
}

#[tokio::test]
async fn jwks_uri_wrong_key_rejected() {
	// The kid matches, but the published key is not the one that signed the request.
	let policy = policy(Mode::Strict, RequiredScheme::Jwks);
	let (mut req, _) = jwks_request("key-1");
	let decoy = ed25519_jwk(&KeyPair::generate().public_key(), Some("key-1"));
	policy.jwks_cache.insert(ISSUER, AGENT_DWK, vec![decoy]);
	assert_rejected(&policy, &mut req).await;
}

// ── policy plumbing ─────────────────────────────────────────────────────────

#[test]
fn required_scheme_ordering() {
	use SignatureScheme::*;
	for (required, accepted) in [
		(RequiredScheme::Hwk, [true, true]),
		(RequiredScheme::Jwks, [false, true]),
	] {
		for (presented, want) in [Hwk, Jwks].into_iter().zip(accepted) {
			assert_eq!(
				required.allows(presented),
				want,
				"{required:?} vs {presented:?}"
			);
		}
	}
}

#[test]
fn challenge_response_strings() {
	// RFC 8941 dictionary under `AAuth-Requirement` (draft-hardt-oauth-aauth-protocol §6).
	for (required, challenge) in [
		(RequiredScheme::Hwk, "requirement=pseudonym"),
		(RequiredScheme::Jwks, "requirement=identity"),
	] {
		assert_eq!(
			policy(Mode::Strict, required).build_challenge_response(),
			challenge
		);
	}
}

#[test]
fn signature_header_snapshot_combines_repeated_fields() {
	let mut headers = ::http::HeaderMap::new();
	headers.append("authorization", "AAuth first".parse().unwrap());
	headers.append("authorization", "AAuth second".parse().unwrap());
	headers.append("x-test", "  one  ".parse().unwrap());
	headers.append("x-test", "two".parse().unwrap());

	let snapshot = snapshot_headers_for_signature(&headers);
	assert_eq!(snapshot["authorization"], "AAuth first, AAuth second");
	assert_eq!(snapshot["x-test"], "one, two");
}

#[test]
fn local_aauth_config_deserialize_minimal() {
	let yaml = r#"
mode: strict
requiredScheme: hwk
"#;
	let cfg: LocalAAuthConfig = serde_norway::from_str(yaml).unwrap();
	assert_eq!(cfg.timestamp_tolerance, 60);
	assert!(!cfg.allow_insecure_http_issuer);
}

#[test]
fn local_aauth_config_deserialize_full() {
	let yaml = r#"
mode: optional
requiredScheme: jwks
timestampTolerance: 30
allowInsecureHttpIssuer: true
"#;
	let cfg: LocalAAuthConfig = serde_norway::from_str(yaml).unwrap();
	assert_eq!(cfg.timestamp_tolerance, 30);
	assert!(cfg.allow_insecure_http_issuer);
}

#[test]
fn local_aauth_config_rejects_unknown_field() {
	let yaml = r#"
mode: strict
requiredScheme: hwk
unknownField: nope
"#;
	let err = serde_norway::from_str::<LocalAAuthConfig>(yaml).unwrap_err();
	let msg = err.to_string();
	assert!(
		msg.contains("unknownField") || msg.contains("unknown field"),
		"expected deny_unknown_fields error, got: {}",
		msg
	);
}

#[tokio::test]
async fn verified_request_populates_log_fields() {
	let policy = policy(Mode::Strict, RequiredScheme::Hwk);
	let mut req = hwk_request();
	let client = policy_client();
	let mut log = make_min_req_log();

	let _ = policy
		.apply(&client, &mut log, &mut req)
		.await
		.expect("valid signature accepted");
	// Set directly on the log so the access log has them without a CEL request snapshot.
	assert_eq!(log.aauth_scheme.as_deref(), Some("hwk"));
	assert_eq!(log.aauth_agent, None, "hwk is pseudonymous");
}

#[tokio::test]
async fn rejected_request_leaves_log_fields_empty() {
	let policy = policy(Mode::Strict, RequiredScheme::Hwk);
	let mut req = empty_request();
	let client = policy_client();
	let mut log = make_min_req_log();

	assert!(policy.apply(&client, &mut log, &mut req).await.is_err());
	assert_eq!(log.aauth_scheme, None);
}
