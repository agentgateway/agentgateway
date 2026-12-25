use std::collections::HashSet;

use itertools::Itertools;
use serde_json::json;

use super::{
	JWTValidationOptions, JwkError, JwksSource, Jwt, LocalJwtConfig, Mode, Provider, TokenError,
};
use crate::telemetry::log::MetricsConfig;

type ProviderInfo = (&'static str, &'static str, &'static str);

fn bearer_location() -> crate::http::auth::AuthorizationLocation {
	crate::http::auth::AuthorizationLocation::bearer_header()
}

/// Makes a provider behave as if its remote keys were last fetched longer ago than its maximum age.
pub(crate) fn with_expired_signing_keys(mut provider: Provider) -> Provider {
	provider.maximum_key_age = Some(std::time::Duration::from_secs(10));
	provider.key_freshness = None;
	provider
}

#[test]
fn jwks_max_age_is_an_opt_in_remote_setting() {
	let remote: JwksSource =
		serde_json::from_value(json!({"url": "https://issuer.invalid/jwks", "maxAge": "10s"})).unwrap();
	assert!(matches!(
		remote,
		JwksSource::Remote { max_age: Some(age), .. } if age == std::time::Duration::from_secs(10)
	));
	let unbounded: JwksSource =
		serde_json::from_value(json!({"url": "https://issuer.invalid/jwks"})).unwrap();
	assert!(matches!(
		unbounded,
		JwksSource::Remote { max_age: None, .. }
	));
	// Only remote key sets are refetched, so maxAge is not accepted on a file source.
	assert!(
		serde_json::from_value::<JwksSource>(json!({"file": "/jwks.json", "maxAge": "10s"})).is_err()
	);
}

#[tokio::test]
async fn jwks_max_age_must_be_positive() {
	let config: LocalJwtConfig = serde_json::from_value(json!({
		"mode": "strict", "issuer": "https://issuer.invalid",
		"jwks": {"url": "https://issuer.invalid/jwks", "maxAge": "0s"}
	}))
	.unwrap();
	let error = config
		.try_into(&crate::resource_manager::ResourceFetcher::files_only())
		.await
		.unwrap_err();
	assert!(error.to_string().contains("positive"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn retained_validator_rejects_keys_after_maximum_age() {
	let (mut verifier, kid, issuer, audience) = setup_test_jwt();
	let token = build_signed_token(kid, issuer, audience, 4_000_000_000);
	verifier.providers[0].maximum_key_age = Some(std::time::Duration::from_secs(10));
	verifier.providers[0].key_freshness = Some(crate::resource_manager::ResourceFreshness::now());
	assert!(verifier.validate_claims(&token).is_ok());
	let retained = verifier.clone();
	tokio::time::advance(std::time::Duration::from_secs(10)).await;
	assert_eq!(
		retained.validate_claims(&token).unwrap_err(),
		TokenError::ExpiredSigningKeys
	);
}

#[tokio::test(start_paused = true)]
async fn unspecified_maximum_age_preserves_existing_validation() {
	let (verifier, kid, issuer, audience) = setup_test_jwt();
	let token = build_signed_token(kid, issuer, audience, 4_000_000_000);
	tokio::time::advance(std::time::Duration::from_secs(86400)).await;
	assert!(verifier.validate_claims(&token).is_ok());
}

#[test]
fn expired_provider_does_not_disable_an_independent_fresh_provider() {
	let (mut verifier, first, second) = setup_test_multi_jwt();
	verifier.providers[0] = with_expired_signing_keys(verifier.providers[0].clone());
	assert_eq!(
		verifier
			.validate_claims(&build_signed_token(
				first.0,
				first.1,
				first.2,
				4_000_000_000
			))
			.unwrap_err(),
		TokenError::ExpiredSigningKeys
	);
	assert!(
		verifier
			.validate_claims(&build_signed_token(
				second.0,
				second.1,
				second.2,
				4_000_000_000
			))
			.is_ok()
	);
}

#[test]
fn expired_keys_of_another_issuer_keep_the_issuer_mismatch_error() {
	let (mut verifier, first, _) = setup_test_multi_jwt();
	verifier.providers[0] = with_expired_signing_keys(verifier.providers[0].clone());
	// The kid matches the expired provider, but the issuer matches no provider.
	let error = verifier
		.validate_claims(&build_signed_token(
			first.0,
			"https://unknown-issuer.invalid",
			first.2,
			4_000_000_000,
		))
		.unwrap_err();
	assert!(
		matches!(&error, TokenError::Invalid(e) if *e.kind() == jsonwebtoken::errors::ErrorKind::InvalidIssuer),
		"{error:?}"
	);
}

// Deserialization: missing jwtValidationOptions defaults required_claims to ["exp"]
#[test]
fn test_deserialize_missing_jwt_validation_options_defaults_to_exp() {
	let json = r#"{
		"issuer": "https://example.com",
		"jwks": { "url": "https://example.com/.well-known/jwks.json" }
	}"#;
	let config: LocalJwtConfig = serde_json::from_str(json).unwrap();
	match config {
		LocalJwtConfig::Single {
			jwt_validation_options,
			..
		} => {
			assert_eq!(
				jwt_validation_options.required_claims,
				HashSet::from(["exp".to_owned()]),
				"missing jwtValidationOptions should default required_claims to [\"exp\"]"
			);
		},
		_ => panic!("expected Single variant"),
	}
}

// Deserialization: jwtValidationOptions present but requiredClaims omitted defaults to ["exp"]
#[test]
fn test_deserialize_jwt_validation_options_without_required_claims_defaults_to_exp() {
	let json = r#"{
		"issuer": "https://example.com",
		"jwks": { "url": "https://example.com/.well-known/jwks.json" },
		"jwtValidationOptions": {}
	}"#;
	let config: LocalJwtConfig = serde_json::from_str(json).unwrap();
	match config {
		LocalJwtConfig::Single {
			jwt_validation_options,
			..
		} => {
			assert_eq!(
				jwt_validation_options.required_claims,
				HashSet::from(["exp".to_owned()]),
				"omitted requiredClaims should default to [\"exp\"]"
			);
		},
		_ => panic!("expected Single variant"),
	}
}

// Deserialization: explicit empty requiredClaims results in empty set
#[test]
fn test_deserialize_empty_required_claims() {
	let json = r#"{
		"issuer": "https://example.com",
		"jwks": { "url": "https://example.com/.well-known/jwks.json" },
		"jwtValidationOptions": { "requiredClaims": [] }
	}"#;
	let config: LocalJwtConfig = serde_json::from_str(json).unwrap();
	match config {
		LocalJwtConfig::Single {
			jwt_validation_options,
			..
		} => {
			assert!(
				jwt_validation_options.required_claims.is_empty(),
				"explicit empty requiredClaims should be empty"
			);
		},
		_ => panic!("expected Single variant"),
	}
}

// Deserialization: Multi variant with jwtValidationOptions per provider
#[test]
fn test_deserialize_multi_provider_with_jwt_validation_options() {
	let json = r#"{
		"providers": [
			{
				"issuer": "https://idp-1.example.com",
				"jwks": { "url": "https://idp-1.example.com/.well-known/jwks.json" },
				"jwtValidationOptions": { "requiredClaims": [] }
			},
			{
				"issuer": "https://idp-2.example.com",
				"jwks": { "url": "https://idp-2.example.com/.well-known/jwks.json" },
				"jwtValidationOptions": { "requiredClaims": ["exp", "nbf"] }
			}
		]
	}"#;
	let config: LocalJwtConfig = serde_json::from_str(json).unwrap();
	match config {
		LocalJwtConfig::Multi { providers, .. } => {
			assert_eq!(providers.len(), 2);
			assert!(
				providers[0]
					.jwt_validation_options
					.required_claims
					.is_empty(),
				"first provider should have empty required_claims"
			);
			assert_eq!(
				providers[1].jwt_validation_options.required_claims,
				HashSet::from(["exp".to_owned(), "nbf".to_owned()]),
				"second provider should require exp and nbf"
			);
		},
		_ => panic!("expected Multi variant"),
	}
}

// Deserialization: the old key name "validationOptions" is rejected
#[test]
fn test_deserialize_rejects_old_validation_options_key() {
	let json = r#"{
		"issuer": "https://example.com",
		"jwks": { "url": "https://example.com/.well-known/jwks.json" },
		"validationOptions": { "requiredClaims": [] }
	}"#;
	let result = serde_json::from_str::<LocalJwtConfig>(json);
	assert!(
		result.is_err(),
		"old key 'validationOptions' should be rejected by deny_unknown_fields"
	);
}

#[test]
pub fn test_azure_jwks() {
	// Regression test for https://github.com/agentgateway/agentgateway/issues/477
	let azure_ad = json!({
		"keys": [{
			"kty": "RSA",
			"use": "sig",
			"kid": "PoVKeirIOvmTyLQ9G9BenBwos7k",
			"x5t": "PoVKeirIOvmTyLQ9G9BenBwos7k",
			"n": "ruYyUq1ElSb8QCCt0XWWRSFpUq0JkyfEvvlCa4fPDi0GZbSGgJg3qYa0co2RsBIYHczXkc71kHVpktySAgYK1KMK264e-s7Vymeq-ypHEDpRsaWric_kKEIvKZzRsyUBUWf0CUhtuUvAbDTuaFnQ4g5lfoa7u3vtsv1za5Gmn6DUPirrL_-xqijP9IsHGUKaTmB4M_qnAu6vUHCpXZnN0YTJDoK7XrVJFaKj8RrTdJB89GFJeTFHA2OX472ToyLdCDn5UatYwmht62nXGlH7_G1kW1YMpeSSwzpnMEzUUk7A8UXrvFTHXEpfXhsv0LA59dm9Hi1mIXaOe1w-icA_rQ",
			"e": "AQAB",
			"x5c": [
				"MIIC/jCCAeagAwIBAgIJAM52mWWK+FEeMA0GCSqGSIb3DQEBCwUAMC0xKzApBgNVBAMTImFjY291bnRzLmFjY2Vzc2NvbnRyb2wud2luZG93cy5uZXQwHhcNMjUwMzIwMDAwNTAyWhcNMzAwMzIwMDAwNTAyWjAtMSswKQYDVQQDEyJhY2NvdW50cy5hY2Nlc3Njb250cm9sLndpbmRvd3MubmV0MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAruYyUq1ElSb8QCCt0XWWRSFpUq0JkyfEvvlCa4fPDi0GZbSGgJg3qYa0co2RsBIYHczXkc71kHVpktySAgYK1KMK264e+s7Vymeq+ypHEDpRsaWric/kKEIvKZzRsyUBUWf0CUhtuUvAbDTuaFnQ4g5lfoa7u3vtsv1za5Gmn6DUPirrL/+xqijP9IsHGUKaTmB4M/qnAu6vUHCpXZnN0YTJDoK7XrVJFaKj8RrTdJB89GFJeTFHA2OX472ToyLdCDn5UatYwmht62nXGlH7/G1kW1YMpeSSwzpnMEzUUk7A8UXrvFTHXEpfXhsv0LA59dm9Hi1mIXaOe1w+icA/rQIDAQABoyEwHzAdBgNVHQ4EFgQUcZ2MLLOas+d9WbkFSnPdxag09YIwDQYJKoZIhvcNAQELBQADggEBABPXBmwv703IlW8Zc9Kj7W215+vyM5lrJjUubnl+s8vQVXvyN7bh5xP2hzEKWb+u5g/brSIKX/A7qP3m/z6C8R9GvP5WRtF2w1CAxYZ9TWTzTS1La78edME546QejjveC1gX9qcLbEwuLAbYpau2r3vlIqgyXo+8WLXA0neGIRa2JWTNy8FJo0wnUttGJz9LQE4L37nR3HWIxflmOVgbaeyeaj2VbzUE7MIHIkK1bqye2OiKU82w1QWLV/YCny0xdLipE1g2uNL8QVob8fTU2zowd2j54c1YTBDy/hTsxpXfCFutKwtELqWzYxKTqYfrRCc1h0V4DGLKzIjtggTC+CY="
			],
			"cloud_instance_name": "microsoftonline.com",
			"issuer": "https://login.microsoftonline.com/{tenantid}/v2.0"
	}]});
	let jwks = serde_json::from_value(azure_ad).unwrap();
	let p = Provider::from_jwks(
		jwks,
		"https://login.microsoftonline.com/test/v2.0".to_string(),
		Some(vec!["test-aud".to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	assert_eq!(
		p.keys.keys().collect_vec(),
		vec!["PoVKeirIOvmTyLQ9G9BenBwos7k"]
	);
}

#[test]
pub fn test_basic_jwks() {
	let azure_ad = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "XhO06x8JjWH1wwkWkyeEUxsooGEWoEdidEpwyd_hmuI",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(azure_ad).unwrap();
	let p = Provider::from_jwks(
		jwks,
		"https://example.com".to_string(),
		Some(vec!["test-aud".to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	assert_eq!(
		p.keys.keys().collect_vec(),
		vec!["XhO06x8JjWH1wwkWkyeEUxsooGEWoEdidEpwyd_hmuI"]
	);
}

#[test]
pub fn test_ed25519_jwks() {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "OKP",
				"kid": "ed25519-kid",
				"crv": "Ed25519",
				"alg": "EdDSA",
				"x": "2-Jj2UvNCvQiUPNYRgSi0cJSPiJI6Rs6D0UTeEpQVj8"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let p = Provider::from_jwks(
		jwks,
		"https://example.com".to_string(),
		Some(vec!["test-aud".to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	assert_eq!(p.keys.keys().collect_vec(), vec!["ed25519-kid"]);
	assert_eq!(
		p.keys["ed25519-kid"].validation.algorithms,
		vec![jsonwebtoken::Algorithm::EdDSA]
	);
}

#[test]
pub fn test_ed25519_jwt_validation() {
	crate::crypto::jwt::init();
	// Test fixture from jsonwebtoken 10.3.0 tests/eddsa/private_ed25519_key.pk8.
	const ED25519_PRIVATE_KEY: &[u8] = &[
		0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
		0x6a, 0xc3, 0xfd, 0xee, 0xee, 0x29, 0x8a, 0x92, 0x63, 0x8b, 0x70, 0x0c, 0x4b, 0x11, 0x7c, 0xc3,
		0x2e, 0x2d, 0x2a, 0xce, 0x0d, 0xfd, 0x78, 0x76, 0x94, 0xe2, 0x4c, 0xae, 0x8a, 0xd5, 0x82, 0x34,
	];

	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "OKP",
				"kid": "ed25519-kid",
				"crv": "Ed25519",
				"x": "2-Jj2UvNCvQiUPNYRgSi0cJSPiJI6Rs6D0UTeEpQVj8"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let issuer = "https://example.com";
	let aud = "test-aud";
	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![aud.to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};
	let now = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let claims = json!({
		"iss": issuer,
		"aud": aud,
		"sub": "test-user",
		"exp": now + 600,
	});
	let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
	header.kid = Some("ed25519-kid".to_string());
	let token = jsonwebtoken::encode(
		&header,
		&claims,
		&jsonwebtoken::EncodingKey::from_ed_der(ED25519_PRIVATE_KEY),
	)
	.unwrap();

	let claims = jwt.validate_claims(&token).unwrap();
	assert_eq!(
		claims.inner.get("sub"),
		Some(&serde_json::Value::String("test-user".to_string()))
	);
}

#[test]
pub fn test_rsa_1024_signature_rejected() {
	const TOKEN: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCIsImtpZCI6InJzYTEwMjQifQ.eyJpc3MiOiJodHRwczovL2V4YW1wbGUuY29tIiwic3ViIjoidGVzdC11c2VyIiwiZXhwIjo0MTAyNDQ0ODAwfQ.eV3t3npxnzI_eLLkiIadDiGgsj1CcBokvmWaHzzrj9UTIEbtr4weuX4IkZNZV_tUkI_dJE0ZSBZS2J4LReStjmLhCiJGXxNDiCkRYaKcB_zF6sctmM-KZz70jF6aDSmkH78qG6WFD-Wa25eDZnWHYtMfAkybsi1XOeCIe-RAhzE";
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "RSA",
				"kid": "rsa1024",
				"alg": "RS256",
				"e": "AQAB",
				"n": "wehkfEkAGfXNrM6yzcCdToPi6ocUKxSOidNJtZrqy6heBI_Euf3XtN_6r0zvJMHW-YN8wxS68c8jTF1r3BwZf258uOpzI2YFElSUPrYiImi1lErxh42hrw_bkzyqByyRgvNwZHz5qtGlk4lq-sqEWFJ80xZsk0yLsbNYUrBpNk8"
			}
		]
	});
	crate::crypto::jwt::init();
	let provider = Provider::from_jwks(
		serde_json::from_value(jwks).unwrap(),
		"https://example.com".to_string(),
		None,
		JWTValidationOptions::default(),
	)
	.unwrap();
	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};
	assert!(matches!(
		jwt.validate_claims(TOKEN),
		Err(TokenError::Invalid(_))
	));
}

#[test]
pub fn test_unusable_jwks_skipped() {
	let unusable = json!([
		{
			"use": "sig",
			"kty": "OKP",
			"kid": "okp-p256-kid",
			"crv": "P-256",
			"x": "2-Jj2UvNCvQiUPNYRgSi0cJSPiJI6Rs6D0UTeEpQVj8"
		},
		{
			"kty": "AKP",
			"kid": "pq-kid",
			"alg": "ML-DSA-65",
			"pub": "AAAA"
		},
		{
			"use": "enc",
			"kty": "RSA",
			"kid": "enc",
			"alg": "RSA-OAEP",
			"e": "AQAB",
			"n": "wehkfEkAGfXNrM6yzcCdToPi6ocUKxSOidNJtZrqy6heBI_Euf3XtN_6r0zvJMHW-YN8wxS68c8jTF1r3BwZf258uOpzI2YFElSUPrYiImi1lErxh42hrw_bkzyqByyRgvNwZHz5qtGlk4lq-sqEWFJ80xZsk0yLsbNYUrBpNk8"
		}
	]);
	let rsa = json!({
		"use": "sig",
		"kty": "RSA",
		"kid": "rsa1024",
		"alg": "RS256",
		"e": "AQAB",
		"n": "wehkfEkAGfXNrM6yzcCdToPi6ocUKxSOidNJtZrqy6heBI_Euf3XtN_6r0zvJMHW-YN8wxS68c8jTF1r3BwZf258uOpzI2YFElSUPrYiImi1lErxh42hrw_bkzyqByyRgvNwZHz5qtGlk4lq-sqEWFJ80xZsk0yLsbNYUrBpNk8"
	});
	let build = |keys: Vec<serde_json::Value>| {
		Provider::from_jwks(
			serde_json::from_value(json!({ "keys": keys })).unwrap(),
			"https://example.com".to_string(),
			None,
			JWTValidationOptions::default(),
		)
	};
	let mut mixed = unusable.as_array().unwrap().clone();
	mixed.push(rsa);
	let p = build(mixed).unwrap();
	assert_eq!(p.keys.keys().collect_vec(), vec!["rsa1024"]);
	assert!(matches!(
		build(unusable.as_array().unwrap().clone()),
		Err(JwkError::NoUsableKeys)
	));
}

fn setup_test_jwt() -> (Jwt, &'static str, &'static str, &'static str) {
	setup_test_jwt_with_required_claims(JWTValidationOptions::default().required_claims)
}

fn setup_test_jwt_with_required_claims(
	required_claims: HashSet<String>,
) -> (Jwt, &'static str, &'static str, &'static str) {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "XhO06x8JjWH1wwkWkyeEUxsooGEWoEdidEpwyd_hmuI",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();

	let issuer = "https://example.com";
	let allowed_aud = "allowed-aud";
	let kid = "XhO06x8JjWH1wwkWkyeEUxsooGEWoEdidEpwyd_hmuI";

	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![allowed_aud.to_string()]),
		JWTValidationOptions { required_claims },
	)
	.unwrap();

	(
		Jwt {
			mode: Mode::Strict,
			providers: vec![provider],
			location: bearer_location(),
			preserve_token: false,
		},
		kid,
		issuer,
		allowed_aud,
	)
}

fn build_signed_token(kid: &str, iss: &str, aud: &str, exp: u64) -> String {
	build_signed_token_with_payload(kid, json!({ "iss": iss, "aud": aud, "exp": exp }))
}

pub(crate) fn build_signed_token_with_payload(kid: &str, payload: serde_json::Value) -> String {
	// Test key matching the P-256 public coordinates in the JWKS fixtures.
	const TEST_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgltxBTVDLg7C6vE1T
7OtwJIZ/dpm8ygE2MBTjPCY3hgahRANCAARYzu50EeBrT0rELmTGroaGtn0zdjxL
1lOGr9fGw5wOGcXO0+Gn5F5sIxGyTM0FwnUHFNz2SoixZR5dtxhNc+Lo
-----END PRIVATE KEY-----
";
	crate::crypto::jwt::init();
	let header = jsonwebtoken::Header {
		alg: jsonwebtoken::Algorithm::ES256,
		kid: Some(kid.to_string()),
		..Default::default()
	};
	let key = jsonwebtoken::EncodingKey::from_ec_pem(TEST_PRIVATE_KEY_PEM.as_bytes()).unwrap();
	jsonwebtoken::encode(&header, &payload, &key).unwrap()
}

#[test]
pub fn test_configured_issuer_and_audiences_require_claims() {
	use std::time::{SystemTime, UNIX_EPOCH};

	use jsonwebtoken::errors::ErrorKind;

	// Even an explicitly empty requiredClaims list cannot make identity constraints optional.
	let (jwt, kid, issuer, allowed_aud) = setup_test_jwt_with_required_claims(HashSet::new());
	let exp = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs()
		+ 600;

	let cases = [
		("aud", json!({ "iss": issuer, "exp": exp })),
		("iss", json!({ "aud": allowed_aud, "exp": exp })),
	];
	for (missing_claim, payload) in cases {
		let token = build_signed_token_with_payload(kid, payload);
		match jwt.validate_claims(&token) {
			Err(TokenError::Invalid(error)) => assert!(
				matches!(error.kind(), ErrorKind::MissingRequiredClaim(claim) if claim == missing_claim),
				"expected missing {missing_claim}, got {error:?}"
			),
			other => panic!("expected missing {missing_claim}, got {other:?}"),
		}
	}
}

fn build_unsigned_token_without_kid(iss: &str, aud: &str, exp: u64) -> String {
	use base64::Engine as _;
	use base64::engine::general_purpose::URL_SAFE_NO_PAD;
	let header = json!({ "alg": "ES256" });
	let payload = json!({ "iss": iss, "aud": aud, "exp": exp });
	let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
	let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
	let s = URL_SAFE_NO_PAD.encode(b"sig");
	format!("{h}.{p}.{s}")
}

#[test]
fn test_nbf_validation() {
	use jsonwebtoken::errors::ErrorKind;

	let now = jsonwebtoken::get_current_timestamp();
	for required_claims in [
		JWTValidationOptions::default().required_claims,
		HashSet::new(),
		HashSet::from(["exp".to_owned(), "nbf".to_owned()]),
	] {
		let (jwt, kid, issuer, aud) = setup_test_jwt_with_required_claims(required_claims);
		for (nbf, accepted) in [(now - 600, true), (now + 30, true), (now + 864_000, false)] {
			let token = build_signed_token_with_payload(
				kid,
				json!({ "iss": issuer, "aud": aud, "exp": now + 900_000, "nbf": nbf }),
			);
			let result = jwt.validate_claims(&token);
			if accepted {
				assert!(result.is_ok(), "nbf={nbf}: {result:?}");
			} else {
				assert!(matches!(
					result,
					Err(TokenError::Invalid(error)) if *error.kind() == ErrorKind::ImmatureSignature
				));
			}
		}
	}
}

// Validate specific rejection reasons for tokens: audience, issuer, expiry, missing kid, unknown kid
#[test]
pub fn test_jwt_rejections_table() {
	use std::time::{SystemTime, UNIX_EPOCH};

	use jsonwebtoken::errors::ErrorKind;

	let (jwt, kid, issuer, allowed_aud) = setup_test_jwt();
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();

	#[derive(Copy, Clone)]
	enum Expected {
		Aud,
		Iss,
		Exp,
	}
	let cases = [
		(
			"aud_mismatch",
			issuer,
			"wrong-aud",
			now + 600,
			Expected::Aud,
		),
		(
			"iss_mismatch",
			"https://wrong.example.com",
			allowed_aud,
			now + 600,
			Expected::Iss,
		),
		("expired", issuer, allowed_aud, now - 100_000, Expected::Exp),
	];

	for (name, iss, aud, exp, expected) in cases {
		let token = build_signed_token(kid, iss, aud, exp);
		let res = jwt.validate_claims(&token);
		match res {
			Err(TokenError::Invalid(e)) => match expected {
				Expected::Aud => assert!(matches!(e.kind(), ErrorKind::InvalidAudience), "{name}"),
				Expected::Iss => assert!(matches!(e.kind(), ErrorKind::InvalidIssuer), "{name}"),
				Expected::Exp => assert!(matches!(e.kind(), ErrorKind::ExpiredSignature), "{name}"),
			},
			other => panic!("{name}: expected Invalid(..), got {:?}", other),
		}
	}

	// MissingKeyId: token header without kid
	let token_no_kid = build_unsigned_token_without_kid(issuer, allowed_aud, now + 600);
	let res = jwt.validate_claims(&token_no_kid);
	assert!(matches!(res, Err(TokenError::MissingKeyId)));

	// UnknownKeyId: kid not found among providers
	let token_unknown_kid = build_signed_token("non-existent-kid", issuer, allowed_aud, now + 600);
	let res = jwt.validate_claims(&token_unknown_kid);
	assert!(matches!(res, Err(TokenError::UnknownKeyId(_))));
}

// Strict mode: reject requests that are missing the Authorization header
#[tokio::test]
pub async fn test_apply_strict_missing_token() {
	// Build a Strict-mode Jwt with no providers (not needed for missing-token path)
	let jwt = super::Jwt {
		mode: super::Mode::Strict,
		providers: vec![],
		location: bearer_location(),
		preserve_token: false,
	};

	// Minimal Request without Authorization header
	let mut req = crate::http::Request::new(crate::http::Body::empty());

	// Minimal RequestLog
	let mut req_log = make_min_req_log();

	let res = jwt.apply(Some(&mut req_log), &mut req).await;
	assert!(matches!(res, Err(super::TokenError::Missing)));
}

// RFC 6750 §3: a request with no credentials is challenged, but without an error code.
#[tokio::test]
pub async fn test_missing_token_response_has_bare_bearer_challenge() {
	let jwt = super::Jwt {
		mode: super::Mode::Strict,
		providers: vec![],
		location: bearer_location(),
		preserve_token: false,
	};

	let mut req = crate::http::Request::new(crate::http::Body::empty());
	let mut req_log = make_min_req_log();

	let err = jwt
		.apply(Some(&mut req_log), &mut req)
		.await
		.expect_err("strict mode should reject a request without a token");
	let resp = crate::proxy::ProxyError::JwtAuthenticationFailure(err).into_response_with_grpc(false);

	assert_eq!(resp.status(), ::http::StatusCode::UNAUTHORIZED);
	assert_eq!(
		resp
			.headers()
			.get(::http::header::WWW_AUTHENTICATE)
			.unwrap(),
		"Bearer"
	);
}

// RFC 6750 §3.1: a rejected token is reported as `invalid_token` so clients know to refresh.
#[test]
pub fn test_expired_token_response_reports_invalid_token() {
	use std::time::{SystemTime, UNIX_EPOCH};

	let (jwt, kid, issuer, allowed_aud) = setup_test_jwt();
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let expired = build_signed_token(kid, issuer, allowed_aud, now - 100_000);

	let err = jwt
		.validate_claims(&expired)
		.expect_err("an expired token should be rejected");
	assert!(matches!(err, TokenError::Invalid(_)));
	let resp = crate::proxy::ProxyError::JwtAuthenticationFailure(err).into_response_with_grpc(false);

	assert_eq!(resp.status(), ::http::StatusCode::UNAUTHORIZED);
	assert_eq!(
		resp
			.headers()
			.get(::http::header::WWW_AUTHENTICATE)
			.unwrap(),
		r#"Bearer error="invalid_token", error_description="The bearer token has expired""#
	);
}

// Permissive mode: allow requests without a token and do not attach claims
#[tokio::test]
pub async fn test_apply_permissive_no_token_ok() {
	let base = setup_test_jwt().0;
	let jwt = Jwt {
		mode: Mode::Permissive,
		providers: base.providers.clone(),
		location: bearer_location(),
		preserve_token: false,
	};
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(res.is_ok());
	assert!(req.extensions().get::<super::Claims>().is_none());
}

// Permissive mode: invalid token does not fail the request and keeps the header
#[tokio::test]
pub async fn test_apply_permissive_invalid_token_ok_and_keeps_header() {
	let (base, kid, issuer, allowed_aud) = setup_test_jwt();
	let jwt = Jwt {
		mode: Mode::Permissive,
		providers: base.providers.clone(),
		location: bearer_location(),
		preserve_token: false,
	};
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	req.headers_mut().insert(
		crate::http::header::AUTHORIZATION,
		crate::http::HeaderValue::from_static("Bearer invalid-token"),
	);
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(res.is_ok());
	// Header should remain present on failure in permissive mode
	assert!(
		req
			.headers()
			.get(crate::http::header::AUTHORIZATION)
			.is_some()
	);
	assert!(req.extensions().get::<super::Claims>().is_none());
	let _ = (kid, issuer, allowed_aud); // silence unused
}

// Permissive mode: valid token attaches claims and removes the Authorization header
#[tokio::test]
pub async fn test_apply_permissive_valid_token_inserts_claims_and_removes_header() {
	use std::time::{SystemTime, UNIX_EPOCH};
	let (base, kid, issuer, allowed_aud) = setup_test_jwt();
	let jwt = Jwt {
		mode: Mode::Permissive,
		providers: base.providers.clone(),
		location: bearer_location(),
		preserve_token: false,
	};
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let token = build_signed_token(kid, issuer, allowed_aud, now + 600);
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	req.headers_mut().insert(
		crate::http::header::AUTHORIZATION,
		crate::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
	);
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(res.is_ok());
	assert!(
		req
			.headers()
			.get(crate::http::header::AUTHORIZATION)
			.is_none()
	);
	assert!(req.extensions().get::<super::Claims>().is_some());
}

// Optional mode: allow requests without a token and do not attach claims
#[tokio::test]
pub async fn test_apply_optional_no_token_ok() {
	let base = setup_test_jwt().0;
	let jwt = Jwt {
		mode: Mode::Optional,
		providers: base.providers.clone(),
		location: bearer_location(),
		preserve_token: false,
	};
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(res.is_ok());
	assert!(req.extensions().get::<super::Claims>().is_none());
}

// Optional mode: if a token is present but invalid, return an error
#[tokio::test]
pub async fn test_apply_optional_invalid_token_err() {
	let base = setup_test_jwt().0;
	let jwt = Jwt {
		mode: Mode::Optional,
		providers: base.providers.clone(),
		location: bearer_location(),
		preserve_token: false,
	};
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	req.headers_mut().insert(
		crate::http::header::AUTHORIZATION,
		crate::http::HeaderValue::from_static("Bearer invalid-token"),
	);
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(matches!(res, Err(TokenError::InvalidHeader(_))));
}

#[tokio::test]
pub async fn test_apply_optional_valid_token_respects_preserve_token() {
	use std::time::{SystemTime, UNIX_EPOCH};
	let (base, kid, issuer, allowed_aud) = setup_test_jwt();
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let token = build_signed_token(kid, issuer, allowed_aud, now + 600);
	for preserve_token in [false, true] {
		let jwt = Jwt {
			mode: Mode::Optional,
			providers: base.providers.clone(),
			location: bearer_location(),
			preserve_token,
		};
		let mut req = crate::http::Request::new(crate::http::Body::empty());
		req.headers_mut().insert(
			crate::http::header::AUTHORIZATION,
			crate::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
		);
		let mut log = make_min_req_log();
		let res = jwt.apply(Some(&mut log), &mut req).await;
		assert!(res.is_ok());
		assert_eq!(
			req
				.headers()
				.get(crate::http::header::AUTHORIZATION)
				.is_some(),
			preserve_token
		);
		assert!(req.extensions().get::<super::Claims>().is_some());
	}
}

#[tokio::test]
pub async fn test_apply_query_parameter_token_inserts_claims_and_removes_query_param() {
	use std::time::{SystemTime, UNIX_EPOCH};

	let (base, kid, issuer, allowed_aud) = setup_test_jwt();
	let jwt = Jwt {
		mode: Mode::Strict,
		providers: base.providers.clone(),
		location: crate::http::auth::AuthorizationLocation::QueryParameter {
			name: "token".into(),
		},
		preserve_token: false,
	};
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let token = build_signed_token(kid, issuer, allowed_aud, now + 600);
	let mut req = crate::http::Request::new(crate::http::Body::empty());
	*req.uri_mut() = format!("http://example.com/?token={token}&keep=yes")
		.parse()
		.unwrap();
	let mut log = make_min_req_log();
	let res = jwt.apply(Some(&mut log), &mut req).await;
	assert!(res.is_ok());
	assert_eq!(req.uri().to_string(), "http://example.com/?keep=yes");
	assert!(req.extensions().get::<super::Claims>().is_some());
}

fn make_min_req_log() -> crate::telemetry::log::RequestLog {
	use std::net::{IpAddr, Ipv4Addr, SocketAddr};
	use std::sync::Arc;

	use frozen_collections::FzHashSet;
	use prometheus_client::registry::Registry;

	use crate::telemetry::log;
	use crate::telemetry::log::{LoggingFields, RequestLog};
	use crate::telemetry::metrics::Metrics;
	use crate::transport::stream::TCPConnectionInfo;

	let log_cfg = log::Config {
		filter: None,
		fields: LoggingFields::default(),
		standard_attributes: Default::default(),
		session: Default::default(),
		level: "info".to_string(),
		format: crate::LoggingFormat::Text,
		database: None,
		otel_attribute_names: Default::default(),
	};
	let cel = log::CelLogging::new(log_cfg, MetricsConfig::default());
	let mut prom = Registry::default();
	let metrics = Arc::new(Metrics::new(
		&mut prom,
		FzHashSet::default(),
		Default::default(),
	));
	let start = agent_core::Timestamp::now();
	let tcp_info = TCPConnectionInfo {
		peer_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
		local_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080),
		start: start.as_instant(),
		raw_peer_addr: None,
	};
	RequestLog::new(
		cel,
		metrics,
		crate::llm::catalog::ModelCatalog::empty(),
		start,
		tcp_info,
	)
}

fn setup_test_multi_jwt() -> (Jwt, ProviderInfo, ProviderInfo) {
	setup_test_multi_jwt_with_kids("kid-1", "kid-2")
}

fn setup_test_multi_jwt_with_kids(
	kid1: &'static str,
	kid2: &'static str,
) -> (Jwt, ProviderInfo, ProviderInfo) {
	let jwks1 = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": kid1,
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks2 = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": kid2,
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks1 = serde_json::from_value(jwks1).unwrap();
	let jwks2 = serde_json::from_value(jwks2).unwrap();

	let issuer1 = "https://issuer-1.example.com";
	let issuer2 = "https://issuer-2.example.com";
	let aud1 = "aud-1";
	let aud2 = "aud-2";

	let provider1 = Provider::from_jwks(
		jwks1,
		issuer1.to_string(),
		Some(vec![aud1.to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();

	let provider2 = Provider::from_jwks(
		jwks2,
		issuer2.to_string(),
		Some(vec![aud2.to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();

	(
		Jwt {
			mode: Mode::Strict,
			providers: vec![provider1, provider2],
			location: bearer_location(),
			preserve_token: false,
		},
		(kid1, issuer1, aud1),
		(kid2, issuer2, aud2),
	)
}

// Multiple providers: tokens matching either provider's kid/issuer/audience are accepted
#[test]
pub fn test_validate_claims_multi_providers_accepts_both() {
	use std::time::{SystemTime, UNIX_EPOCH};
	let (jwt, (kid1, iss1, aud1), (kid2, iss2, aud2)) = setup_test_multi_jwt();
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();

	let token1 = build_signed_token(kid1, iss1, aud1, now + 600);
	let token2 = build_signed_token(kid2, iss2, aud2, now + 600);

	assert!(jwt.validate_claims(&token1).is_ok());
	assert!(jwt.validate_claims(&token2).is_ok());
}

// Multiple providers that publish the same key with the same kid.
// Multiple tokens are validated, one per issuer, and both are accepted.
#[test]
pub fn test_validate_claims_multi_providers_shared_kid_accepts_both() {
	let (jwt, (kid1, iss1, aud1), (kid2, iss2, aud2)) =
		setup_test_multi_jwt_with_kids("shared-kid", "shared-kid");
	let now = jsonwebtoken::get_current_timestamp();

	for (kid, iss, aud) in [(kid1, iss1, aud1), (kid2, iss2, aud2)] {
		let token = build_signed_token(kid, iss, aud, now + 600);
		let claims = jwt
			.validate_claims(&token)
			.unwrap_or_else(|e| panic!("token from {iss} should validate: {e:?}"));
		assert_eq!(claims.inner.get("iss"), Some(&json!(iss)));
	}
}

// Multiple providers that publish the same key under the same kid.
// The token's aud does not match either provider, so the token is rejected with InvalidAudience by the correct issuer.
#[test]
pub fn test_validate_claims_multi_providers_shared_kid_reports_matching_provider_error() {
	use jsonwebtoken::errors::ErrorKind;

	let (jwt, (kid1, iss1, aud1), (kid2, iss2, _)) =
		setup_test_multi_jwt_with_kids("shared-kid", "shared-kid");
	let now = jsonwebtoken::get_current_timestamp();

	for (kid, iss) in [(kid1, iss1), (kid2, iss2)] {
		let token = build_signed_token(kid, iss, "wrong-aud", now + 600);
		let result = jwt.validate_claims(&token);
		assert!(
			matches!(
				result,
				Err(TokenError::Invalid(ref error)) if *error.kind() == ErrorKind::InvalidAudience
			),
			"{iss}: expected InvalidAudience, got {result:?}"
		);
	}

	// No provider for the issuer, but the kid matches both providers.
	let token = build_signed_token(kid1, "https://unknown.example.com", aud1, now + 600);
	let result = jwt.validate_claims(&token);
	assert!(
		matches!(
			result,
			Err(TokenError::Invalid(ref error)) if *error.kind() == ErrorKind::InvalidIssuer
		),
		"expected InvalidIssuer, got {result:?}"
	);

	// No provider for the kid, but the issuer matches one provider.
	let token = build_signed_token("non-existent-kid", iss1, aud1, now + 600);
	assert!(matches!(
		jwt.validate_claims(&token),
		Err(TokenError::UnknownKeyId(_))
	));
}

// Multiple provider with the same kid but have different issuers.
// The provider with the matching issuer is used to validate the token, not just the kid.
#[test]
pub fn test_validate_claims_multi_providers_colliding_kid_different_keys() {
	let ed25519_jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "OKP",
				"kid": "shared-kid",
				"crv": "Ed25519",
				"x": "2-Jj2UvNCvQiUPNYRgSi0cJSPiJI6Rs6D0UTeEpQVj8"
			}
		]
	});
	let ec_jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "shared-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let ed25519_provider = Provider::from_jwks(
		serde_json::from_value(ed25519_jwks).unwrap(),
		"https://issuer-1.example.com".to_string(),
		Some(vec!["aud-1".to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	let ec_provider = Provider::from_jwks(
		serde_json::from_value(ec_jwks).unwrap(),
		"https://issuer-2.example.com".to_string(),
		Some(vec!["aud-2".to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();
	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![ed25519_provider, ec_provider],
		location: bearer_location(),
		preserve_token: false,
	};

	// Sign with the second provider's key and validate with the second provider's iss and aud.
	let token = build_signed_token(
		"shared-kid",
		"https://issuer-2.example.com",
		"aud-2",
		jsonwebtoken::get_current_timestamp() + 600,
	);
	let result = jwt.validate_claims(&token);
	assert!(result.is_ok(), "expected token to validate, got {result:?}");
}

// Multiple providers share the same issuer and kid, but the audiences are different.
// The provider with the matching audience, issuer, and kid is used to validate the token, not just the iss/kid.
#[test]
pub fn test_validate_claims_multi_providers_same_issuer() {
	use jsonwebtoken::errors::ErrorKind;

	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "shared-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let issuer = "https://issuer.example.com";
	let providers = ["aud-1", "aud-2"].map(|aud| {
		Provider::from_jwks(
			serde_json::from_value(jwks.clone()).unwrap(),
			issuer.to_string(),
			Some(vec![aud.to_string()]),
			JWTValidationOptions::default(),
		)
		.unwrap()
	});
	let jwt = Jwt {
		mode: Mode::Strict,
		providers: providers.into(),
		location: bearer_location(),
		preserve_token: false,
	};
	let now = jsonwebtoken::get_current_timestamp();

	for aud in ["aud-1", "aud-2"] {
		let token = build_signed_token("shared-kid", issuer, aud, now + 600);
		let result = jwt.validate_claims(&token);
		assert!(
			result.is_ok(),
			"{aud}: expected token to validate, got {result:?}"
		);
	}

	let token = build_signed_token("shared-kid", issuer, "aud-3", now + 600);
	let result = jwt.validate_claims(&token);
	assert!(
		matches!(
			result,
			Err(TokenError::Invalid(ref error)) if *error.kind() == ErrorKind::InvalidAudience
		),
		"expected InvalidAudience, got {result:?}"
	);
}

// Empty required_claims accepts tokens without exp claim
#[test]
pub fn test_empty_required_claims_accepts_token_without_exp() {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "no-exp-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let issuer = "https://no-exp-idp.example.com";
	let aud = "no-exp-aud";
	let kid = "no-exp-kid";

	let jwt_validation_options = JWTValidationOptions {
		required_claims: HashSet::new(),
	};

	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![aud.to_string()]),
		jwt_validation_options,
	)
	.unwrap();

	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};

	let token = build_signed_token_with_payload(
		kid,
		json!({ "iss": issuer, "aud": aud, "sub": "test-user" }),
	);
	let result = jwt.validate_claims(&token);
	assert!(
		result.is_ok(),
		"empty required_claims should accept tokens without exp claim"
	);

	let claims = result.unwrap();
	assert_eq!(
		claims.inner.get("sub"),
		Some(&serde_json::Value::String("test-user".to_string()))
	);
}

// Default required_claims (["exp"]): rejects tokens without exp claim
#[test]
pub fn test_default_required_claims_rejects_token_without_exp() {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "default-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let issuer = "https://default-idp.example.com";
	let aud = "default-aud";
	let kid = "default-kid";

	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![aud.to_string()]),
		JWTValidationOptions::default(),
	)
	.unwrap();

	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};

	let token = build_signed_token_with_payload(
		kid,
		json!({ "iss": issuer, "aud": aud, "sub": "test-user" }),
	);
	let result = jwt.validate_claims(&token);
	assert!(
		result.is_err(),
		"default required_claims ([\"exp\"]) should reject tokens without exp claim"
	);
}

// Empty required_claims still rejects expired tokens (exp is validated if present)
#[test]
pub fn test_empty_required_claims_still_rejects_expired_tokens() {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "expired-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let issuer = "https://expired-idp.example.com";
	let aud = "expired-aud";
	let kid = "expired-kid";

	let jwt_validation_options = JWTValidationOptions {
		required_claims: HashSet::new(),
	};

	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![aud.to_string()]),
		jwt_validation_options,
	)
	.unwrap();

	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};

	let token = build_signed_token_with_payload(
		kid,
		json!({ "iss": issuer, "aud": aud, "sub": "test-user", "exp": 0 }),
	);
	let result = jwt.validate_claims(&token);
	assert!(
		result.is_err(),
		"empty required_claims should still reject tokens with expired exp claim"
	);
}

// Requiring additional claims (e.g., "nbf") rejects tokens missing those claims
#[test]
pub fn test_required_claims_with_nbf_rejects_missing_nbf() {
	let jwks = json!({
		"keys": [
			{
				"use": "sig",
				"kty": "EC",
				"kid": "nbf-kid",
				"crv": "P-256",
				"alg": "ES256",
				"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
				"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
			}
		]
	});
	let jwks = serde_json::from_value(jwks).unwrap();
	let issuer = "https://nbf-idp.example.com";
	let aud = "nbf-aud";
	let kid = "nbf-kid";

	let jwt_validation_options = JWTValidationOptions {
		required_claims: HashSet::from(["exp".to_owned(), "nbf".to_owned()]),
	};

	let provider = Provider::from_jwks(
		jwks,
		issuer.to_string(),
		Some(vec![aud.to_string()]),
		jwt_validation_options,
	)
	.unwrap();

	let jwt = Jwt {
		mode: Mode::Strict,
		providers: vec![provider],
		location: bearer_location(),
		preserve_token: false,
	};

	// Token with exp but without nbf should be rejected when nbf is required
	use std::time::{SystemTime, UNIX_EPOCH};
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs();
	let token = build_signed_token(kid, issuer, aud, now + 600);
	let result = jwt.validate_claims(&token);
	assert!(
		result.is_err(),
		"required_claims with nbf should reject tokens missing nbf claim"
	);
}
