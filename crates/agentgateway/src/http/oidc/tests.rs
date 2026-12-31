use std::sync::Arc;
use std::time::Duration;

use ::http::{Method, Request as HttpRequest, header};
use base64::Engine as _;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::http::auth::oauth::OAuthClientAuthMethod;
use crate::http::jwt;
use crate::proxy::ProxyError;
use crate::serdes::FileInlineOrRemote;
use crate::test_helpers;
use crate::test_helpers::proxymock::setup_proxy_test;

const TEST_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgltxBTVDLg7C6vE1T
7OtwJIZ/dpm8ygE2MBTjPCY3hgahRANCAARYzu50EeBrT0rELmTGroaGtn0zdjxL
1lOGr9fGw5wOGcXO0+Gn5F5sIxGyTM0FwnUHFNz2SoixZR5dtxhNc+Lo
-----END PRIVATE KEY-----
";
const TEST_KEY_ID: &str = "kid-1";
const TEST_ISSUER: &str = "https://issuer.example.com";
const TEST_CLIENT_ID: &str = "client-id";
const TEST_NONCE: &str = "nonce";

#[derive(Serialize)]
struct TestIdTokenClaims<'a> {
	iss: &'a str,
	aud: &'a str,
	exp: u64,
	nonce: &'a str,
	sub: &'a str,
}

fn policy_client() -> crate::proxy::httpproxy::PolicyClient {
	let proxy = setup_proxy_test("{}").expect("proxy test harness");
	crate::proxy::httpproxy::PolicyClient::new(proxy.inputs())
}

fn test_jwks() -> JwkSet {
	serde_json::from_value(json!({
		"keys": [{
			"use": "sig",
			"kty": "EC",
			"kid": TEST_KEY_ID,
			"crv": "P-256",
			"alg": "ES256",
			"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
			"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
		}]
	}))
	.expect("jwks json")
}

fn test_jwks_inline() -> FileInlineOrRemote {
	FileInlineOrRemote::Inline(serde_json::to_string(&test_jwks()).expect("jwks"))
}

fn test_jwt_validator(audience: &str) -> jwt::Jwt {
	let provider = jwt::Provider::from_jwks(
		test_jwks(),
		TEST_ISSUER.to_string(),
		Some(vec![audience.to_string()]),
		jwt::JWTValidationOptions::default(),
	)
	.expect("validator provider");
	jwt::Jwt::from_providers(
		vec![provider],
		jwt::Mode::Strict,
		crate::http::auth::AuthorizationLocation::bearer_header(),
		false,
	)
}

fn test_redirect_uri() -> RedirectUri {
	RedirectUri::parse("https://app.example.com/oauth/callback".into()).expect("redirect uri")
}

fn test_oidc_cookie_encoder() -> crate::http::sessionpersistence::Encoder {
	crate::http::sessionpersistence::Encoder::aes(
		"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
	)
	.expect("aes encoder")
}

fn provider_endpoint(value: impl AsRef<str>) -> ProviderEndpoint {
	value.as_ref().parse().expect("provider endpoint")
}

fn test_policy() -> OidcPolicy {
	let session = SessionConfig {
		cookie_name: "agw_oidc_s_test".into(),
		refresh_cookie_name: "agw_oidc_r_test".into(),
		transaction_cookie_prefix: "agw_oidc_t_test".into(),
		same_site: SameSiteMode::Lax,
		secure: CookieSecureMode::Never,
		ttl: Duration::from_secs(3600),
		transaction_ttl: Duration::from_secs(300),
		encoder: test_oidc_cookie_encoder(),
	};

	OidcPolicy {
		login: None,
		logout: None,
		refresh_cache: Default::default(),
		policy_id: PolicyId::policy("policy"),
		provider: Arc::new(Provider {
			issuer: TEST_ISSUER.into(),
			authorization_endpoint: provider_endpoint("https://issuer.example.com/authorize"),
			token_endpoint: provider_endpoint("https://issuer.example.com/token"),
			id_token_validator: test_jwt_validator(TEST_CLIENT_ID),
			bearer_validator: None,
		}),
		client: secret_client(
			TEST_CLIENT_ID,
			"client-secret",
			TokenEndpointAuth::ClientSecretBasic,
		),
		redirect_uri: test_redirect_uri(),
		session,
		scopes: vec!["openid".into(), "profile".into()],
		authorization_params: Default::default(),
		credentials: Default::default(),
	}
}

fn test_callback_policy(token_endpoint: ProviderEndpoint) -> OidcPolicy {
	let mut policy = test_policy();
	policy.provider = Arc::new(Provider {
		issuer: TEST_ISSUER.into(),
		authorization_endpoint: provider_endpoint("https://issuer.example.com/authorize"),
		token_endpoint,
		id_token_validator: test_jwt_validator(TEST_CLIENT_ID),
		bearer_validator: None,
	});
	policy
}

fn encoded_transaction(
	policy: &OidcPolicy,
	transaction_id: &str,
	csrf_state: &str,
	nonce: &str,
	original_uri: &str,
	expires_at_unix: u64,
) -> String {
	policy
		.session
		.encode_transaction(&TransactionState {
			policy_id: policy.policy_id.clone(),
			transaction_id: transaction_id.into(),
			csrf_state: csrf_state.into(),
			nonce: nonce.into(),
			pkce_verifier: SecretString::new("pkce-verifier".into()),
			original_uri: original_uri.into(),
			expires_at_unix,
		})
		.expect("encode transaction")
}

fn encoded_callback_state(transaction_id: &str, csrf_state: &str) -> String {
	super::callback::CallbackTransactionState {
		transaction_id: transaction_id.into(),
		csrf_state: csrf_state.into(),
	}
	.encode()
}

fn signed_id_token(nonce: &str) -> String {
	signed_token(TEST_CLIENT_ID, nonce, "JWT")
}

fn signed_token(aud: &str, nonce: &str, typ: &str) -> String {
	crate::crypto::jwt::init();
	let mut header = Header::new(Algorithm::ES256);
	header.kid = Some(TEST_KEY_ID.into());
	header.typ = Some(typ.into());
	jsonwebtoken::encode(
		&header,
		&TestIdTokenClaims {
			iss: TEST_ISSUER,
			aud,
			exp: now_unix() + 600,
			nonce,
			sub: "user-1",
		},
		&EncodingKey::from_ec_pem(TEST_PRIVATE_KEY_PEM.as_bytes()).expect("encoding key"),
	)
	.expect("signed id token")
}

fn request(method: Method, uri: &str, accept: Option<&str>) -> crate::http::Request {
	let mut builder = HttpRequest::builder().method(method).uri(uri);
	if let Some(accept) = accept {
		builder = builder.header(header::ACCEPT, accept);
	}
	builder.body(crate::http::Body::empty()).expect("request")
}

fn add_cookie(req: &mut crate::http::Request, cookie: String) {
	req
		.headers_mut()
		.append(header::COOKIE, cookie.parse().expect("cookie header"));
}

fn redirect_location(response: &crate::http::Response) -> String {
	response
		.headers()
		.get(header::LOCATION)
		.expect("location header")
		.to_str()
		.expect("location utf8")
		.to_string()
}

fn query_param(url: &str, key: &str) -> String {
	url::Url::parse(url)
		.expect("absolute url")
		.query_pairs()
		.find_map(|(k, v)| (k == key).then(|| v.into_owned()))
		.expect("query param")
}

fn parse_set_cookie(set_cookie: &str) -> cookie::Cookie<'static> {
	cookie::Cookie::parse(set_cookie.to_string())
		.expect("set-cookie")
		.into_owned()
}

fn secret_client(
	client_id: &str,
	client_secret: &str,
	token_endpoint_auth: TokenEndpointAuth,
) -> ClientConfig {
	ClientConfig {
		client_id: client_id.into(),
		method: client_secret_method(SecretString::new(client_secret.into()), token_endpoint_auth),
	}
}

/// The client-secret transport a compiled client uses; `None` for `privateKeyJwt`.
fn token_endpoint_auth(client: &ClientConfig) -> Option<TokenEndpointAuth> {
	match client.method {
		OAuthClientAuthMethod::ClientSecretBasic { .. } => Some(TokenEndpointAuth::ClientSecretBasic),
		OAuthClientAuthMethod::ClientSecretPost { .. } => Some(TokenEndpointAuth::ClientSecretPost),
		OAuthClientAuthMethod::PrivateKeyJwt(_) => None,
		OAuthClientAuthMethod::ClientSecretJwt(_) => {
			unreachable!("clientSecretJwt is only available for standalone client credentials")
		},
	}
}

fn explicit_local_oidc_config() -> LocalOidcConfig {
	LocalOidcConfig {
		issuer: TEST_ISSUER.into(),
		discovery: None,
		authorization_endpoint: Some(provider_endpoint("https://issuer.example.com/authorize")),
		token_endpoint: Some(provider_endpoint("https://issuer.example.com/token")),
		token_endpoint_auth: None,
		jwks: Some(test_jwks_inline()),
		client_id: TEST_CLIENT_ID.into(),
		client_secret: Some(SecretString::new("client-secret".into())),
		private_key_jwt: None,
		redirect_uri: test_redirect_uri().redirect_uri,
		scopes: vec!["profile".into(), "email".into()],
		authorization_params: Default::default(),
		session_ttl: None,
		login: None,
		logout: None,
		credentials: Default::default(),
		bearer: None,
	}
}

fn translated_policy_id(name: &str) -> PolicyId {
	PolicyId::policy(name)
}

async fn compile_local_policy(
	config: LocalOidcConfig,
	policy_id: PolicyId,
) -> Result<OidcPolicy, Error> {
	let resources = crate::resource_manager::ResourceFetcher::direct(crate::client::Client::new(
		&crate::client::Config {
			resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
			resolver_opts: hickory_resolver::config::ResolverOpts::default(),
			max_ttl: None,
		},
		None,
		crate::BackendConfig::default(),
		None,
	));
	config
		.compile(&resources, policy_id, &test_oidc_cookie_encoder())
		.await
}

#[tokio::test]
async fn local_session_ttl_defaults_and_caps_expiry() {
	for (session_ttl, expected_ttl, expected_expiry) in [
		(None, 604800, 8200),
		(Some("30m"), 1800, 2800),
		(Some("24h"), 86400, 8200),
	] {
		let mut config = json!({
			"issuer": TEST_ISSUER,
			"authorizationEndpoint": "https://issuer.example.com/authorize",
			"tokenEndpoint": "https://issuer.example.com/token",
			"jwks": serde_json::to_string(&test_jwks()).expect("jwks"),
			"clientId": TEST_CLIENT_ID,
			"clientSecret": "client-secret",
			"redirectURI": "http://localhost:3000/oauth/callback"
		});
		if let Some(ttl) = session_ttl {
			config["sessionTtl"] = json!(ttl);
		}
		let config = serde_json::from_value(config).expect("oidc config");
		let policy = compile_local_policy(config, translated_policy_id("session-ttl"))
			.await
			.expect("compile oidc policy");
		assert_eq!(policy.session.ttl, Duration::from_secs(expected_ttl));
		let claims = json!({"exp": 8200}).as_object().unwrap().clone();
		assert_eq!(
			cap_session_expiry(1000, policy.session.ttl, &claims),
			expected_expiry,
		);
	}
}

#[test]
fn redirect_uri_rejects_ambiguous_values() {
	for raw in [
		"https://app.example.com",
		"https://app.example.com/",
		"https://app.example.com/oauth/../callback",
		"https://app.example.com/oauth/%2fcallback",
		"https://app.example.com/oauth/callback?x=1",
	] {
		assert!(RedirectUri::parse(raw.to_string()).is_err(), "{raw}");
	}
}

#[test]
fn normalize_original_uri_preserves_only_safe_local_targets() {
	let over_limit = format!("/{}", "a".repeat(2050));
	let cases = [
		("missing path", None, "/"),
		("local path", Some("/protected?x=1"), "/protected?x=1"),
		("scheme-relative path", Some("//evil.example/path"), "/"),
		(
			"percent-decoded scheme-relative path",
			Some("/%2Fevil.example/path"),
			"/",
		),
		("over limit", Some(over_limit.as_str()), "/"),
	];

	for (name, raw, expected) in cases {
		let path_and_query =
			raw.map(|raw| http::uri::PathAndQuery::try_from(raw).expect("path and query"));
		assert_eq!(
			super::session::normalize_original_uri(path_and_query.as_ref()),
			expected,
			"{name}"
		);
	}
}

#[test]
fn explicit_provider_config_rejects_relative_endpoints_during_deserialization() {
	let err = serde_json::from_value::<LocalOidcConfig>(json!({
		"issuer": TEST_ISSUER,
		"authorizationEndpoint": "/authorize",
		"tokenEndpoint": "https://issuer.example.com/token",
		"jwks": serde_json::to_string(&test_jwks()).expect("jwks"),
		"clientId": TEST_CLIENT_ID,
		"clientSecret": "client-secret",
		"redirectURI": "http://localhost:3000/oauth/callback"
	}))
	.expect_err("relative authorization endpoint should be rejected");

	assert!(err.to_string().contains("must be an absolute http(s) URL"));
}

fn browser_session(raw_id_token: String) -> BrowserSession {
	BrowserSession {
		policy_id: PolicyId::policy("policy"),
		subject: Some("user-1".into()),
		raw_id_token: SecretString::new(raw_id_token.into()),
		expires_at_unix: Some(now_unix() + 300),
	}
}

fn group_claim_id_token(groups: usize) -> String {
	let groups = (0..groups)
		.map(|i| format!("\"/acme/engineering/platform-team-{i:03}\""))
		.collect::<Vec<_>>()
		.join(",");
	format!("aGVhZGVy.{{\"sub\":\"user-1\",\"groups\":[{groups}]}}.c2lnbmF0dXJl")
}

fn incompressible_id_token(bytes: usize) -> String {
	let mut random = vec![0u8; bytes];
	crate::crypto::rand::fill(&mut random).expect("rng");
	base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
}

#[test]
fn browser_session_compresses_group_heavy_id_token() {
	let session = test_policy().session;
	let id_token = group_claim_id_token(120);
	assert!(id_token.len() > 3800);

	let encoded = session
		.encode_browser_session(&browser_session(id_token.clone()))
		.expect("encode group-heavy session");
	assert!(encoded.len() <= 3800, "encoded {} bytes", encoded.len());

	let decoded = session
		.decode_browser_session(&encoded)
		.expect("decode group-heavy session");
	assert_eq!(decoded.raw_id_token.expose_secret(), id_token);
}

#[test]
fn browser_session_decodes_payload_written_before_compression() {
	let session = test_policy().session;
	let expected = browser_session(signed_id_token(TEST_NONCE));
	let legacy = session
		.encoder
		.encrypt(&serde_json::to_string(&expected).expect("session json"))
		.expect("encrypt legacy payload");

	let decoded = session
		.decode_browser_session(&legacy)
		.expect("decode legacy payload");
	assert_eq!(
		decoded.raw_id_token.expose_secret(),
		expected.raw_id_token.expose_secret()
	);
}

#[test]
fn browser_session_rejects_oversized_incompressible_id_token() {
	let session = test_policy().session;
	let err = session
		.encode_browser_session(&browser_session(incompressible_id_token(4096)))
		.expect_err("incompressible token should not fit");
	assert!(matches!(err, Error::SessionCookieTooLarge));
}

#[tokio::test]
async fn apply_derives_claims_from_stored_id_token() {
	let policy = test_policy();
	let id_token = signed_id_token(TEST_NONCE);
	let encoded = policy
		.session
		.encode_browser_session(&BrowserSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			raw_id_token: SecretString::new(id_token.clone().into()),
			expires_at_unix: Some(now_unix() + 300),
		})
		.expect("encode session");
	let mut req = request(
		Method::GET,
		"https://app.example.com/protected",
		Some("text/html"),
	);
	add_cookie(
		&mut req,
		format!("{}={encoded}", policy.session.cookie_name),
	);

	let _ = test_helpers::test_policy(&policy, &mut req)
		.await
		.expect("browser policy apply");
	assert!(
		!req
			.extensions()
			.get::<super::AuthenticatedSession>()
			.unwrap()
			.can_logout
	);
	let claims = req
		.extensions()
		.get::<jwt::Claims>()
		.expect("claims extension");
	assert_eq!(claims.inner.get("sub"), Some(&json!("user-1")));
	assert_eq!(claims.jwt.expose_secret(), id_token);
}

#[tokio::test]
async fn apply_refreshes_expired_browser_session() {
	let mock = MockServer::start().await;
	let refreshed_id_token = signed_id_token(TEST_NONCE);
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(
			ResponseTemplate::new(200)
				.set_delay(Duration::from_millis(100))
				.set_body_json(json!({
					"id_token": refreshed_id_token,
					"refresh_token": "rotated-refresh-token"
				})),
		)
		.expect(2)
		.mount(&mock)
		.await;

	let policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));
	let encoded_session = policy
		.session
		.encode_browser_session(&BrowserSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			raw_id_token: SecretString::new(signed_id_token(TEST_NONCE).into()),
			expires_at_unix: Some(now_unix().saturating_sub(1)),
		})
		.expect("encode expired session");
	let encoded_refresh = policy
		.session
		.encode_refresh_session(&RefreshSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			refresh_token: SecretString::new("refresh-token".into()),
			expires_at_unix: now_unix() + 300,
		})
		.expect("encode refresh session");
	let make_request = || {
		let mut req = request(
			Method::GET,
			"https://app.example.com/protected",
			Some("text/html"),
		);
		add_cookie(
			&mut req,
			format!("{}={encoded_session}", policy.session.cookie_name),
		);
		add_cookie(
			&mut req,
			format!("{}={encoded_refresh}", policy.session.refresh_cookie_name),
		);
		req
	};
	let mut req = make_request();
	let initiating_policy = policy.clone();
	let initiating_request =
		tokio::spawn(async move { test_helpers::test_policy(&initiating_policy, &mut req).await });
	tokio::time::timeout(Duration::from_secs(5), async {
		while mock.received_requests().await.unwrap().is_empty() {
			tokio::time::sleep(Duration::from_millis(5)).await;
		}
	})
	.await
	.expect("refresh started");
	initiating_request.abort();
	assert!(initiating_request.await.unwrap_err().is_cancelled());

	let responses = futures::future::join_all((0..8).map(|_| {
		let mut req = make_request();
		let policy = policy.clone();
		let refreshed_id_token = &refreshed_id_token;
		async move {
			let response = test_helpers::test_policy(&policy, &mut req)
				.await
				.expect("refresh browser session");
			assert!(req.extensions().get::<AuthenticatedSession>().is_some());
			let claims = req.extensions().get::<jwt::Claims>().expect("claims");
			assert_eq!(claims.jwt.expose_secret(), refreshed_id_token);
			response
		}
	}))
	.await;
	let response = &responses[0];
	assert_eq!(
		response
			.response_headers
			.as_ref()
			.expect("refreshed session headers")[header::CACHE_CONTROL],
		"no-store"
	);
	for other in &responses[1..] {
		assert_eq!(other.response_headers, response.response_headers);
	}

	// Keep the clock frozen so wall-clock time under load cannot push us past the 30s cache TTL.
	tokio::time::pause();
	tokio::time::advance(Duration::from_secs(29)).await;
	let late_response = test_helpers::test_policy(&policy, &mut make_request())
		.await
		.expect("cached refresh");
	assert_eq!(late_response.response_headers, response.response_headers);
	let mut login_policy = policy.clone();
	login_policy.login = Some(OidcLogin {
		path: "/auth/start".into(),
		redirect: Some("/sign-in".into()),
	});
	let mut login_req = make_request();
	*login_req.uri_mut() = "https://app.example.com/auth/start?returnTo=%2Fapp"
		.parse()
		.unwrap();
	let login_response =
		direct_response(test_helpers::test_policy(&login_policy, &mut login_req).await);
	assert_eq!(login_response.headers()[header::LOCATION], "/app");
	// The refreshed session cookies are merged into the redirect.
	for (name, value) in response.response_headers.as_ref().expect("refresh cookies") {
		assert!(
			login_response
				.headers()
				.get_all(name)
				.iter()
				.any(|v| v == value)
		);
	}
	tokio::time::resume();

	assert_eq!(mock.received_requests().await.unwrap().len(), 1);

	let set_cookies: Vec<_> = response
		.response_headers
		.as_ref()
		.expect("refreshed session cookies")
		.get_all(header::SET_COOKIE)
		.iter()
		.map(|value| value.to_str().expect("set-cookie utf8"))
		.collect();
	let set_cookie = set_cookies
		.iter()
		.find(|cookie| cookie.starts_with(&policy.session.cookie_name))
		.expect("refreshed browser session cookie");
	let refreshed_session = policy
		.session
		.decode_browser_session(parse_set_cookie(set_cookie).value())
		.expect("decode refreshed session");
	assert_eq!(refreshed_session.subject.as_deref(), Some("user-1"));
	let refresh_cookie = set_cookies
		.iter()
		.find(|cookie| cookie.starts_with(&policy.session.refresh_cookie_name))
		.expect("refreshed refresh session cookie");
	let refreshed_refresh_session = policy
		.session
		.decode_refresh_session(parse_set_cookie(refresh_cookie).value())
		.expect("decode refreshed refresh session");
	assert_eq!(
		refreshed_refresh_session.refresh_token.expose_secret(),
		"rotated-refresh-token"
	);

	let requests = mock.received_requests().await.expect("requests");
	let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&requests[0].body)
		.into_owned()
		.collect();
	assert_eq!(
		form.get("grant_type").map(String::as_str),
		Some("refresh_token")
	);
	assert_eq!(
		form.get("refresh_token").map(String::as_str),
		Some("refresh-token")
	);

	tokio::time::pause();
	tokio::time::advance(Duration::from_secs(2)).await;
	tokio::time::resume();
	let _ = test_helpers::test_policy(&policy, &mut make_request())
		.await
		.expect("refresh after cache expiry");
	mock.verify().await;
}

#[tokio::test]
async fn apply_handles_refresh_failures() {
	let mock = MockServer::start().await;
	let policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));
	let encoded_session = policy
		.session
		.encode_browser_session(&BrowserSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			raw_id_token: SecretString::new(signed_id_token(TEST_NONCE).into()),
			expires_at_unix: Some(now_unix().saturating_sub(1)),
		})
		.expect("encode expired session");
	let encoded_refresh = policy
		.session
		.encode_refresh_session(&RefreshSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			refresh_token: SecretString::new("refresh-token".into()),
			expires_at_unix: now_unix() + 300,
		})
		.expect("encode refresh session");

	for (status, body, clear_cookie) in [
		(400, json!({"error": "invalid_grant"}), true),
		(
			200,
			json!({"refresh_token": "rotated-without-id-token"}),
			true,
		),
		(503, json!({"error": "temporarily_unavailable"}), false),
		(429, json!({"error": "rate_limited"}), false),
	] {
		tokio::time::pause();
		tokio::time::advance(Duration::from_secs(31)).await;
		tokio::time::resume();
		mock.reset().await;
		Mock::given(method("POST"))
			.and(path("/token"))
			.respond_with(ResponseTemplate::new(status).set_body_json(body))
			.expect(2)
			.mount(&mock)
			.await;
		for mode in ["navigate", "cors", "grpc"] {
			let mut req = request(Method::GET, "https://app.example.com/protected", None);
			req.headers_mut().insert(
				"sec-fetch-mode",
				(if mode == "grpc" { "cors" } else { mode })
					.parse()
					.unwrap(),
			);
			if mode == "grpc" {
				req
					.headers_mut()
					.insert(header::CONTENT_TYPE, "application/grpc".parse().unwrap());
			}
			add_cookie(
				&mut req,
				format!("{}={encoded_session}", policy.session.cookie_name),
			);
			add_cookie(
				&mut req,
				format!("{}={encoded_refresh}", policy.session.refresh_cookie_name),
			);
			let direct = test_helpers::test_policy(&policy, &mut req)
				.await
				.expect_err("refresh failure must end the request")
				.into_response_with_grpc(mode == "grpc");
			if mode == "navigate" {
				// Freeze the clock once the failure is cached so later modes cannot outlive the 1s TTL.
				tokio::time::pause();
			}
			assert_eq!(
				direct.status(),
				if mode == "grpc" {
					::http::StatusCode::OK
				} else if mode == "cors" {
					::http::StatusCode::UNAUTHORIZED
				} else {
					::http::StatusCode::FOUND
				}
			);
			let cookies: Vec<_> = direct
				.headers()
				.get_all(header::SET_COOKIE)
				.iter()
				.map(|value| parse_set_cookie(value.to_str().unwrap()))
				.collect();
			let cleared = cookies
				.iter()
				.find(|cookie| cookie.name() == policy.session.refresh_cookie_name);
			if clear_cookie {
				let cleared = cleared.expect("cleared refresh cookie");
				assert_eq!(cleared.value(), "");
				assert_eq!(cleared.max_age().unwrap().whole_seconds(), 0);
			} else {
				assert!(
					cleared.is_none(),
					"temporary failures preserve the refresh cookie"
				);
			}
			if mode == "grpc" {
				assert_eq!(direct.headers().get("grpc-status").unwrap(), "16");
			}
			if mode == "navigate" {
				assert!(cookies.iter().any(|cookie| {
					cookie
						.name()
						.starts_with(&policy.session.transaction_cookie_prefix)
				}));
			}
		}
		assert_eq!(mock.received_requests().await.unwrap().len(), 1);
		tokio::time::advance(Duration::from_secs(if clear_cookie { 31 } else { 2 })).await;
		tokio::time::resume();
		let mut req = request(Method::GET, "https://app.example.com/protected", None);
		add_cookie(
			&mut req,
			format!("{}={encoded_session}", policy.session.cookie_name),
		);
		add_cookie(
			&mut req,
			format!("{}={encoded_refresh}", policy.session.refresh_cookie_name),
		);
		direct_response(test_helpers::test_policy(&policy, &mut req).await);
		mock.verify().await;
	}
}

#[tokio::test]
async fn apply_redirects_unauthenticated_requests_to_login() {
	let cases = [
		(
			"http redirect uri keeps cookie non-secure",
			"http://127.0.0.1/private",
			"text/html",
			"http://127.0.0.1/oauth/callback",
			Some("redirect_uri=http%3A%2F%2F127.0.0.1%2Foauth%2Fcallback"),
			false,
		),
		(
			"https redirect uri marks cookie secure behind plain http",
			"http://127.0.0.1/private",
			"text/html",
			"https://app.example.com/oauth/callback",
			Some("redirect_uri=https%3A%2F%2Fapp.example.com%2Foauth%2Fcallback"),
			true,
		),
		(
			"json request",
			"https://app.example.com/private",
			"application/json",
			"https://app.example.com/oauth/callback",
			None,
			true,
		),
		(
			"callback path without query",
			"https://app.example.com/oauth/callback",
			"text/html",
			"https://app.example.com/oauth/callback",
			None,
			true,
		),
	];

	for (name, request_uri, accept, redirect_uri, expected_fragment, expect_secure_cookie) in cases {
		let mut policy = test_policy();
		policy.session.secure = CookieSecureMode::Auto;
		policy.redirect_uri = RedirectUri::parse(redirect_uri.to_string()).expect("redirect uri");
		policy.authorization_params = [("access_type".to_string(), "offline".to_string())].into();
		let mut req = request(Method::GET, request_uri, Some(accept));

		let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
		assert_eq!(response.status(), ::http::StatusCode::FOUND, "{name}");
		assert_eq!(
			query_param(&redirect_location(&response), "access_type"),
			"offline",
			"{name}"
		);

		let location = response
			.headers()
			.get(header::LOCATION)
			.expect("location header")
			.to_str()
			.expect("location utf8");
		assert!(
			location.starts_with("https://issuer.example.com/authorize?"),
			"{name}"
		);
		if let Some(expected_fragment) = expected_fragment {
			assert!(location.contains(expected_fragment), "{name}");
		}
		let cookie = response
			.headers()
			.get(header::SET_COOKIE)
			.expect("set-cookie header")
			.to_str()
			.expect("set-cookie utf8");
		assert_eq!(cookie.contains("Secure"), expect_secure_cookie, "{name}");
	}
}

#[tokio::test]
async fn apply_returns_unauthorized_for_fetch_requests() {
	let policy = test_policy();
	let mut req = request(Method::GET, "https://app.example.com/private", None);
	req
		.headers_mut()
		.insert("sec-fetch-mode", "cors".parse().unwrap());

	let err = test_helpers::test_policy(&policy, &mut req)
		.await
		.expect_err("fetch request should not redirect");
	assert!(matches!(
		&err,
		ProxyError::OidcFailure(Error::AuthenticationRequired)
	));
	assert_eq!(
		err.into_response_with_grpc(false).status(),
		::http::StatusCode::UNAUTHORIZED
	);
}

/// What the policy does with a request that is not handled by the callback or logout paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
	/// Claims set from the bearer or session, no direct response.
	Authenticated,
	/// `AuthenticationRequired` error (a 401).
	Rejected,
	/// Redirect to the identity provider's authorization endpoint.
	Login,
	/// No claims and no direct response: a later policy decides.
	Continue,
}

fn encoded_session_cookie(policy: &OidcPolicy) -> String {
	let encoded = policy
		.session
		.encode_browser_session(&browser_session(signed_id_token(TEST_NONCE)))
		.expect("encode session");
	format!("{}={encoded}", policy.session.cookie_name)
}

/// The response the policy answered with, panicking if it continued or failed.
fn direct_response(result: Result<PolicyResponse, ProxyError>) -> crate::http::Response {
	match result {
		Err(ProxyError::DirectResponse { response, .. }) => response.into_response(),
		other => panic!("expected a direct response, got {other:?}"),
	}
}

fn assert_outcome(
	name: &str,
	result: Result<PolicyResponse, ProxyError>,
	req: &crate::http::Request,
	expected: Outcome,
) {
	match expected {
		Outcome::Authenticated => {
			let _ = result.expect(name);
			let claims = req.extensions().get::<jwt::Claims>().expect(name);
			assert_eq!(claims.inner.get("sub"), Some(&json!("user-1")), "{name}");
		},
		Outcome::Rejected => {
			let err = result.expect_err(name);
			assert!(
				matches!(&err, ProxyError::OidcFailure(Error::AuthenticationRequired)),
				"{name}: {err:?}"
			);
		},
		Outcome::Login => {
			let response = direct_response(result);
			assert_eq!(response.status(), ::http::StatusCode::FOUND, "{name}");
			assert!(
				redirect_location(&response).starts_with("https://issuer.example.com/authorize?"),
				"{name}"
			);
			assert!(req.extensions().get::<jwt::Claims>().is_none(), "{name}");
		},
		Outcome::Continue => {
			let _ = result.expect(name);
			assert!(req.extensions().get::<jwt::Claims>().is_none(), "{name}");
			assert!(
				req.extensions().get::<AuthenticatedSession>().is_none(),
				"{name}"
			);
		},
	}
}

#[tokio::test]
async fn apply_bearer_credentials() {
	let id_token = signed_id_token(TEST_NONCE);
	let wrong_audience = signed_token("other-client", TEST_NONCE, "JWT");
	// Rows without `Sec-Fetch-Mode` are navigations, so a bearer the policy does not consume
	// shows up as a login redirect rather than the same 401 an invalid bearer gets.
	for (name, credentials, bearer, fetch_mode, expected) in [
		(
			"session ignores bearer",
			OidcCredentials::Session,
			Some(id_token.as_str()),
			None,
			Outcome::Login,
		),
		(
			"valid bearer",
			OidcCredentials::SessionOrBearer,
			Some(id_token.as_str()),
			Some("cors"),
			Outcome::Authenticated,
		),
		(
			"invalid bearer",
			OidcCredentials::SessionOrBearer,
			Some("not-a-jwt"),
			Some("cors"),
			Outcome::Rejected,
		),
		(
			"wrong audience bearer",
			OidcCredentials::SessionOrBearer,
			Some(wrong_audience.as_str()),
			Some("cors"),
			Outcome::Rejected,
		),
		(
			"missing bearer",
			OidcCredentials::SessionOrBearer,
			None,
			None,
			Outcome::Login,
		),
		(
			"permissive valid bearer",
			OidcCredentials::Permissive,
			Some(id_token.as_str()),
			Some("cors"),
			Outcome::Authenticated,
		),
		(
			"permissive invalid bearer",
			OidcCredentials::Permissive,
			Some("not-a-jwt"),
			Some("cors"),
			Outcome::Continue,
		),
		(
			"permissive wrong audience bearer",
			OidcCredentials::Permissive,
			Some(wrong_audience.as_str()),
			Some("cors"),
			Outcome::Continue,
		),
	] {
		let mut policy = test_policy();
		policy.credentials = credentials;
		let mut req = request(Method::GET, "https://app.example.com/private", None);
		if let Some(fetch_mode) = fetch_mode {
			req
				.headers_mut()
				.insert("sec-fetch-mode", fetch_mode.parse().unwrap());
		}
		if let Some(bearer) = bearer {
			req.headers_mut().insert(
				header::AUTHORIZATION,
				format!("bearer {bearer}").parse().unwrap(),
			);
		}

		let result = test_helpers::test_policy(&policy, &mut req).await;
		assert_outcome(name, result, &req, expected);
		// The header is consumed only when the policy authenticated with it.
		assert_eq!(
			req.headers().get(header::AUTHORIZATION).is_some(),
			bearer.is_some() && expected != Outcome::Authenticated,
			"{name}"
		);
	}
}

#[tokio::test]
async fn bearer_audiences_are_independent_of_browser_sessions() {
	let config = LocalOidcConfig {
		credentials: Some(OidcCredentials::SessionOrBearer),
		bearer: Some(OidcBearer {
			audiences: vec!["other-client".into()],
		}),
		..explicit_local_oidc_config()
	};
	let policy = compile_local_policy(config, translated_policy_id("policy"))
		.await
		.expect("compile oidc policy");
	for (aud, typ, bearer, expected) in [
		("other-client", "at+jwt", true, Outcome::Authenticated),
		(TEST_CLIENT_ID, "JWT", true, Outcome::Rejected),
		("other-client", "JWT", false, Outcome::Rejected),
		(TEST_CLIENT_ID, "JWT", false, Outcome::Authenticated),
	] {
		let token = signed_token(aud, TEST_NONCE, typ);
		let mut req = request(Method::GET, "https://app.example.com/private", None);
		req
			.headers_mut()
			.insert("sec-fetch-mode", "cors".parse().unwrap());
		if bearer {
			req.headers_mut().insert(
				header::AUTHORIZATION,
				format!("Bearer {token}").parse().unwrap(),
			);
		} else {
			let encoded = policy
				.session
				.encode_browser_session(&browser_session(token))
				.expect("encode session");
			add_cookie(
				&mut req,
				format!("{}={encoded}", policy.session.cookie_name),
			);
		}
		let result = test_helpers::test_policy(&policy, &mut req).await;
		assert_outcome(aud, result, &req, expected);
	}
}

#[tokio::test]
async fn apply_session_with_bearer() {
	let id_token = signed_id_token(TEST_NONCE);
	for (name, credentials, bearer, expected) in [
		(
			"session without bearer",
			OidcCredentials::SessionOrBearer,
			None,
			Outcome::Authenticated,
		),
		(
			"session with valid bearer",
			OidcCredentials::SessionOrBearer,
			Some(id_token.as_str()),
			Outcome::Authenticated,
		),
		// The bearer is checked first, so a stale header loses the session. Accepted trade-off.
		(
			"session with invalid bearer",
			OidcCredentials::SessionOrBearer,
			Some("not-a-jwt"),
			Outcome::Rejected,
		),
		(
			"permissive session without bearer",
			OidcCredentials::Permissive,
			None,
			Outcome::Authenticated,
		),
		// Permissive ignores the invalid bearer, so the session still authenticates.
		(
			"permissive session with invalid bearer",
			OidcCredentials::Permissive,
			Some("not-a-jwt"),
			Outcome::Authenticated,
		),
	] {
		let mut policy = test_policy();
		policy.credentials = credentials;
		let mut req = request(Method::GET, "https://app.example.com/private", None);
		req
			.headers_mut()
			.insert("sec-fetch-mode", "cors".parse().unwrap());
		add_cookie(&mut req, encoded_session_cookie(&policy));
		if let Some(bearer) = bearer {
			req.headers_mut().insert(
				header::AUTHORIZATION,
				format!("bearer {bearer}").parse().unwrap(),
			);
		}

		let result = test_helpers::test_policy(&policy, &mut req).await;
		assert_outcome(name, result, &req, expected);
		if expected == Outcome::Authenticated {
			assert_eq!(
				req.extensions().get::<AuthenticatedSession>().is_some(),
				bearer != Some(id_token.as_str()),
				"{name}: only a session authentication marks the request as a session"
			);
		}
	}
}

#[tokio::test]
async fn route_jwt_replaces_passive_oidc_session_claims() {
	use crate::http::require_authentication::{AuthCredential, RequireAuthentication};

	let mut policy = test_policy();
	policy.credentials = OidcCredentials::Passive;
	let mut req = request(Method::GET, "https://app.example.com/private", None);
	add_cookie(&mut req, encoded_session_cookie(&policy));
	let bearer = signed_token("route", TEST_NONCE, "JWT");
	req.headers_mut().insert(
		header::AUTHORIZATION,
		format!("Bearer {bearer}").parse().unwrap(),
	);

	let _ = test_helpers::test_policy(&policy, &mut req).await.unwrap();
	assert!(req.extensions().get::<Authenticated>().is_some());

	let require_jwt = RequireAuthentication {
		accepts: vec![AuthCredential::JwtAuth],
		login_page: None,
	};
	assert!(
		test_helpers::test_policy(&require_jwt, &mut req)
			.await
			.is_err()
	);
	test_jwt_validator("route")
		.apply(None, &mut req)
		.await
		.unwrap();
	let _ = test_helpers::test_policy(&require_jwt, &mut req)
		.await
		.unwrap();
}

#[tokio::test]
async fn apply_permissive_decides_by_browser_signals() {
	let valid_bearer = format!("Bearer {}", signed_id_token(TEST_NONCE));
	for (name, credentials, uri, fetch_mode, accept, authorization, expected) in [
		// Browser navigations keep today's behavior.
		(
			"navigation without credential",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("navigate"),
			None,
			None,
			Outcome::Login,
		),
		(
			"navigation accepting anything",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("navigate"),
			Some("*/*"),
			None,
			Outcome::Login,
		),
		(
			"plain-http navigation accepting html",
			OidcCredentials::Permissive,
			"http://app.example.com/private",
			None,
			Some("text/html,application/xhtml+xml"),
			None,
			Outcome::Login,
		),
		// `Accept` is matched as media ranges: case-insensitively, ignoring parameters, and not
		// as a substring.
		(
			"plain-http navigation accepting html in upper case",
			OidcCredentials::Permissive,
			"http://app.example.com/private",
			None,
			Some("Text/HTML"),
			None,
			Outcome::Login,
		),
		(
			"plain-http navigation accepting html with quality",
			OidcCredentials::Permissive,
			"http://app.example.com/private",
			None,
			Some("application/json, text/html; q=0.9, */*;q=0.8"),
			None,
			Outcome::Login,
		),
		(
			"client accepting a subtype that starts with html",
			OidcCredentials::Permissive,
			"http://app.example.com/private",
			None,
			Some("text/htmlfoo"),
			None,
			Outcome::Continue,
		),
		// `fetch()` cannot complete login, and Node's `fetch()` sends `Sec-Fetch-Mode: cors` too,
		// so any mode other than `navigate` continues for a later policy to decide.
		(
			"fetch without credential",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("cors"),
			None,
			None,
			Outcome::Continue,
		),
		(
			"node fetch without credential",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("cors"),
			Some("*/*"),
			None,
			Outcome::Continue,
		),
		(
			"fetch accepting html",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("cors"),
			Some("text/html"),
			None,
			Outcome::Continue,
		),
		(
			"unknown fetch mode without credential",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("nested-navigate"),
			None,
			None,
			Outcome::Continue,
		),
		// Non-browser clients continue so a later policy can decide.
		(
			"client accepting anything",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			None,
			Some("*/*"),
			None,
			Outcome::Continue,
		),
		(
			"client without accept",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			None,
			None,
			None,
			Outcome::Continue,
		),
		// Credentials the policy does not recognize stay on the request for a later policy; they
		// do not change the decision, which depends only on whether this is a navigation.
		(
			"fetch with foreign bearer",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("cors"),
			None,
			Some("Bearer not-for-oidc"),
			Outcome::Continue,
		),
		(
			"client with foreign bearer",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			None,
			Some("*/*"),
			Some("Bearer not-for-oidc"),
			Outcome::Continue,
		),
		(
			"navigation with basic credential",
			OidcCredentials::Permissive,
			"https://app.example.com/private",
			Some("navigate"),
			Some("text/html"),
			Some("Basic dXNlcjpwYXNz"),
			Outcome::Login,
		),
		// The login path always starts login, even with a credential.
		(
			"login path with foreign bearer",
			OidcCredentials::Permissive,
			"https://app.example.com/auth/start",
			None,
			None,
			Some("Bearer not-for-oidc"),
			Outcome::Login,
		),
		(
			"login path with valid bearer",
			OidcCredentials::Permissive,
			"https://app.example.com/auth/start",
			None,
			None,
			Some(valid_bearer.as_str()),
			Outcome::Login,
		),
		// The other modes never continue.
		(
			"session mode client",
			OidcCredentials::Session,
			"https://app.example.com/private",
			None,
			Some("*/*"),
			None,
			Outcome::Login,
		),
		(
			"sessionOrBearer mode client",
			OidcCredentials::SessionOrBearer,
			"https://app.example.com/private",
			None,
			Some("*/*"),
			None,
			Outcome::Login,
		),
		(
			"sessionOrBearer login path with valid bearer",
			OidcCredentials::SessionOrBearer,
			"https://app.example.com/auth/start",
			None,
			None,
			Some(valid_bearer.as_str()),
			Outcome::Login,
		),
	] {
		let mut policy = test_policy();
		policy.credentials = credentials;
		policy.login = Some(OidcLogin {
			path: "/auth/start".into(),
			redirect: None,
		});
		let mut req = request(Method::GET, uri, accept);
		if let Some(fetch_mode) = fetch_mode {
			req
				.headers_mut()
				.insert("sec-fetch-mode", fetch_mode.parse().unwrap());
		}
		if let Some(authorization) = authorization {
			req
				.headers_mut()
				.insert(header::AUTHORIZATION, authorization.parse().unwrap());
		}

		let result = test_helpers::test_policy(&policy, &mut req).await;
		assert_outcome(name, result, &req, expected);
		assert_eq!(
			req.headers().get(header::AUTHORIZATION).is_some(),
			authorization.is_some(),
			"{name}: credentials the policy did not consume stay on the request"
		);
	}
}

#[tokio::test]
async fn apply_permissive_reads_every_accept_header_line() {
	let mut policy = test_policy();
	policy.credentials = OidcCredentials::Permissive;
	let mut req = request(
		Method::GET,
		"http://app.example.com/private",
		Some("application/json"),
	);
	req
		.headers_mut()
		.append(header::ACCEPT, "text/html".parse().unwrap());

	let result = test_helpers::test_policy(&policy, &mut req).await;
	assert_outcome("second accept line", result, &req, Outcome::Login);
}

/// Permissive fetches continue even when a login redirect is configured.
#[tokio::test]
async fn apply_permissive_fetch_continues_despite_login_redirect() {
	let mut policy = test_policy();
	policy.credentials = OidcCredentials::Permissive;
	policy.login = Some(OidcLogin {
		path: "/auth/start".into(),
		redirect: Some("/sign-in".into()),
	});
	let mut req = request(Method::GET, "https://app.example.com/private", None);
	req
		.headers_mut()
		.insert("sec-fetch-mode", "cors".parse().unwrap());

	let result = test_helpers::test_policy(&policy, &mut req).await;
	assert_outcome("fetch", result, &req, Outcome::Continue);

	// The same request in the other modes still gets the 401 with `Location`.
	policy.credentials = OidcCredentials::SessionOrBearer;
	let mut req = request(Method::GET, "https://app.example.com/private", None);
	req
		.headers_mut()
		.insert("sec-fetch-mode", "cors".parse().unwrap());
	let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
	assert_eq!(response.status(), ::http::StatusCode::UNAUTHORIZED);
	assert_eq!(redirect_location(&response), "/sign-in");
}

#[tokio::test]
async fn apply_permissive_continue_still_clears_refresh_cookie() {
	let mock = MockServer::start().await;
	let mut policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));
	policy.credentials = OidcCredentials::Permissive;
	let encoded_session = policy
		.session
		.encode_browser_session(&BrowserSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			raw_id_token: SecretString::new(signed_id_token(TEST_NONCE).into()),
			expires_at_unix: Some(now_unix().saturating_sub(1)),
		})
		.expect("encode expired session");
	let encoded_refresh = policy
		.session
		.encode_refresh_session(&RefreshSession {
			policy_id: policy.policy_id.clone(),
			subject: Some("user-1".into()),
			refresh_token: SecretString::new("refresh-token".into()),
			expires_at_unix: now_unix() + 300,
		})
		.expect("encode refresh session");
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
		.expect(1)
		.mount(&mock)
		.await;

	let mut req = request(Method::GET, "https://app.example.com/private", None);
	add_cookie(
		&mut req,
		format!("{}={encoded_session}", policy.session.cookie_name),
	);
	add_cookie(
		&mut req,
		format!("{}={encoded_refresh}", policy.session.refresh_cookie_name),
	);

	let response = test_helpers::test_policy(&policy, &mut req)
		.await
		.expect("non-browser request continues");
	assert!(req.extensions().get::<jwt::Claims>().is_none());
	let cleared = response
		.response_headers
		.expect("response headers")
		.get_all(header::SET_COOKIE)
		.iter()
		.map(|value| parse_set_cookie(value.to_str().unwrap()))
		.find(|cookie| cookie.name() == policy.session.refresh_cookie_name)
		.expect("cleared refresh cookie");
	assert_eq!(cleared.value(), "");
	assert_eq!(cleared.max_age().unwrap().whole_seconds(), 0);
	mock.verify().await;
}

#[tokio::test]
async fn apply_bypasses_cors_preflight_requests() {
	let policy = test_policy();
	let mut req = request(Method::OPTIONS, "https://app.example.com/private", None);
	req.headers_mut().insert(
		header::ORIGIN,
		"https://frontend.example.com".parse().unwrap(),
	);
	req.headers_mut().insert(
		header::ACCESS_CONTROL_REQUEST_METHOD,
		"GET".parse().unwrap(),
	);

	let response = test_helpers::test_policy(&policy, &mut req)
		.await
		.expect("preflight should bypass oidc");

	assert!(response.response_headers.is_none());
	assert!(req.extensions().get::<jwt::Claims>().is_none());
}

#[tokio::test]
async fn token_endpoint_auth_modes_shape_exchange_requests() {
	#[derive(Copy, Clone)]
	enum Expectation {
		AuthorizationHeader,
		FormBodyCredentials,
	}

	let cases = [
		(
			"client_secret_basic",
			TokenEndpointAuth::ClientSecretBasic,
			"client:id",
			"s e:c",
			Expectation::AuthorizationHeader,
		),
		(
			"client_secret_post",
			TokenEndpointAuth::ClientSecretPost,
			"client-id",
			"client-secret",
			Expectation::FormBodyCredentials,
		),
	];

	for (name, token_endpoint_auth, client_id, client_secret, expectation) in cases {
		let mock = MockServer::start().await;
		Mock::given(method("POST"))
			.and(path("/token"))
			.respond_with(ResponseTemplate::new(200).set_body_json(json!({
				"id_token": signed_id_token(TEST_NONCE)
			})))
			.mount(&mock)
			.await;

		let provider = Provider {
			issuer: TEST_ISSUER.into(),
			authorization_endpoint: provider_endpoint("https://issuer.example.com/authorize"),
			token_endpoint: provider_endpoint(format!("{}/token", mock.uri())),
			id_token_validator: test_jwt_validator(TEST_CLIENT_ID),
			bearer_validator: None,
		};
		let client_config = secret_client(client_id, client_secret, token_endpoint_auth);

		let response = provider::exchange_code(
			policy_client(),
			&provider,
			&client_config,
			"https://app.example.com/oauth/callback",
			"code",
			&SecretString::new("verifier".into()),
		)
		.await
		.expect(name);
		assert!(response.id_token.is_some(), "{name}");

		let request = &mock.received_requests().await.expect("requests")[0];
		let body = String::from_utf8(request.body.clone()).expect("utf8 body");
		match expectation {
			Expectation::AuthorizationHeader => {
				let encoded_client_id = url::form_urlencoded::Serializer::new(String::new())
					.append_pair("", client_id)
					.finish();
				let encoded_client_secret = url::form_urlencoded::Serializer::new(String::new())
					.append_pair("", client_secret)
					.finish();
				let expected_auth = format!(
					"Basic {}",
					base64::engine::general_purpose::STANDARD.encode(format!(
						"{}:{}",
						encoded_client_id.trim_start_matches('='),
						encoded_client_secret.trim_start_matches('=')
					))
				);
				assert_eq!(
					request
						.headers
						.get("authorization")
						.expect("authorization header")
						.to_str()
						.expect("authorization header value"),
					expected_auth.as_str(),
					"{name}"
				);
				assert!(!body.contains("client_id="), "{name}");
				assert!(!body.contains("client_secret="), "{name}");
			},
			Expectation::FormBodyCredentials => {
				assert!(!request.headers.contains_key("authorization"), "{name}");
				assert!(body.contains("client_id=client-id"), "{name}");
				assert!(body.contains("client_secret=client-secret"), "{name}");
			},
		}
	}
}

#[tokio::test]
async fn token_exchange_bounds_transport_failures() {
	#[derive(Copy, Clone)]
	enum FailureMode {
		Timeout,
		OversizedBody,
	}

	let cases = [
		("timeout", FailureMode::Timeout),
		("oversized body", FailureMode::OversizedBody),
	];

	for (name, failure_mode) in cases {
		let mock = MockServer::start().await;
		let response = match failure_mode {
			FailureMode::Timeout => ResponseTemplate::new(200).set_delay(Duration::from_millis(200)),
			FailureMode::OversizedBody => {
				ResponseTemplate::new(200).set_body_string("x".repeat(70 * 1024))
			},
		};
		Mock::given(method("POST"))
			.and(path("/token"))
			.respond_with(response)
			.mount(&mock)
			.await;

		let provider = Provider {
			issuer: TEST_ISSUER.into(),
			authorization_endpoint: provider_endpoint("https://issuer.example.com/authorize"),
			token_endpoint: provider_endpoint(format!("{}/token", mock.uri())),
			id_token_validator: test_jwt_validator(TEST_CLIENT_ID),
			bearer_validator: None,
		};
		let client_config = secret_client(
			TEST_CLIENT_ID,
			"client-secret",
			TokenEndpointAuth::ClientSecretBasic,
		);

		let err = match failure_mode {
			FailureMode::Timeout => {
				provider::exchange_code_with_timeout(
					policy_client(),
					&provider,
					&client_config,
					"https://app.example.com/oauth/callback",
					"code",
					&SecretString::new("verifier".into()),
					Duration::from_millis(50),
				)
				.await
			},
			FailureMode::OversizedBody => {
				provider::exchange_code(
					policy_client(),
					&provider,
					&client_config,
					"https://app.example.com/oauth/callback",
					"code",
					&SecretString::new("verifier".into()),
				)
				.await
			},
		}
		.expect_err(name);
		assert!(matches!(err, Error::TokenExchangeFailed(_)), "{name}");
	}
}

#[tokio::test]
async fn callback_rejects_invalid_transaction_state() {
	let cases = [
		(
			"missing transaction",
			None,
			"tx-1",
			"test-state",
			Error::MissingTransaction,
		),
		(
			"csrf mismatch",
			Some(("expected-state", TEST_NONCE, "/protected")),
			"tx-1",
			"wrong-state",
			Error::CsrfMismatch,
		),
	];

	for (name, transaction, transaction_id, callback_csrf_state, expected_error) in cases {
		let policy = test_policy();
		let callback_state = encoded_callback_state(transaction_id, callback_csrf_state);
		let uri =
			format!("https://app.example.com/oauth/callback?code=auth-code&state={callback_state}");
		let mut req = request(Method::GET, &uri, Some("text/html"));
		if let Some((cookie_csrf_state, nonce, original_uri)) = transaction {
			let encoded = encoded_transaction(
				&policy,
				transaction_id,
				cookie_csrf_state,
				nonce,
				original_uri,
				now_unix() + 300,
			);
			add_cookie(
				&mut req,
				format!(
					"{}={encoded}",
					policy.session.transaction_cookie_name(transaction_id)
				),
			);
		}

		let err = test_helpers::test_policy(&policy, &mut req)
			.await
			.expect_err(name);
		match expected_error {
			Error::MissingTransaction => assert!(
				matches!(err, ProxyError::OidcFailure(Error::MissingTransaction)),
				"{name}"
			),
			Error::CsrfMismatch => assert!(
				matches!(err, ProxyError::OidcFailure(Error::CsrfMismatch)),
				"{name}"
			),
			_ => unreachable!("unexpected test error"),
		}
	}
}

#[tokio::test]
async fn callback_success_sets_session_cookie_and_clears_transaction_cookie() {
	let mock = MockServer::start().await;
	let id_token = signed_id_token(TEST_NONCE);
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"id_token": id_token,
			"refresh_token": "refresh-token"
		})))
		.mount(&mock)
		.await;

	let policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));
	let mut policy = policy;
	policy.session.secure = CookieSecureMode::Auto;
	let transaction_id = "tx-1";
	let callback_state = encoded_callback_state(transaction_id, "test-state");
	let encoded = encoded_transaction(
		&policy,
		transaction_id,
		"test-state",
		TEST_NONCE,
		"/protected",
		now_unix() + 300,
	);
	let uri = format!("http://127.0.0.1/oauth/callback?code=auth-code&state={callback_state}");
	let mut req = request(Method::GET, &uri, Some("text/html"));
	add_cookie(
		&mut req,
		format!(
			"{}={encoded}",
			policy.session.transaction_cookie_name(transaction_id)
		),
	);

	let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
	assert_eq!(response.status(), ::http::StatusCode::FOUND);
	assert_eq!(
		response.headers().get(header::LOCATION).unwrap(),
		"/protected"
	);
	let cookies: Vec<_> = response
		.headers()
		.get_all(header::SET_COOKIE)
		.iter()
		.map(|h| h.to_str().unwrap().to_string())
		.collect();
	assert!(
		cookies
			.iter()
			.any(|cookie| cookie.starts_with(&policy.session.cookie_name))
	);
	let session_cookie = cookies
		.iter()
		.find(|cookie| cookie.starts_with(&policy.session.cookie_name))
		.expect("session cookie");
	let session = policy
		.session
		.decode_browser_session(parse_set_cookie(session_cookie).value())
		.expect("decode session");
	assert_eq!(session.subject.as_deref(), Some("user-1"));
	let refresh_cookie = cookies
		.iter()
		.find(|cookie| cookie.starts_with(&policy.session.refresh_cookie_name))
		.expect("refresh cookie");
	let refresh_session = policy
		.session
		.decode_refresh_session(parse_set_cookie(refresh_cookie).value())
		.expect("decode refresh session");
	assert_eq!(
		refresh_session.refresh_token.expose_secret(),
		"refresh-token"
	);
	assert!(cookies.iter().all(|cookie| cookie.contains("Secure")));
	assert!(cookies.iter().any(|cookie| {
		cookie.starts_with(&policy.session.transaction_cookie_name(transaction_id))
			&& cookie.contains("Max-Age=0")
	}));
}

#[tokio::test]
async fn concurrent_login_attempts_use_distinct_transaction_cookies() {
	let mock = MockServer::start().await;
	let policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));

	let mut first_req = request(
		Method::GET,
		"https://app.example.com/protected",
		Some("text/html"),
	);
	let first_response = direct_response(test_helpers::test_policy(&policy, &mut first_req).await);
	let first_location = redirect_location(&first_response);
	let first_state = query_param(&first_location, "state");
	let first_cookie = parse_set_cookie(
		first_response
			.headers()
			.get(header::SET_COOKIE)
			.expect("first set-cookie")
			.to_str()
			.expect("first set-cookie utf8"),
	);
	let first_transaction = policy
		.session
		.decode_transaction(first_cookie.value())
		.expect("decode first transaction");

	let mut second_req = request(
		Method::GET,
		"https://app.example.com/protected",
		Some("text/html"),
	);

	let second_response = direct_response(test_helpers::test_policy(&policy, &mut second_req).await);
	let second_cookie = parse_set_cookie(
		second_response
			.headers()
			.get(header::SET_COOKIE)
			.expect("second set-cookie")
			.to_str()
			.expect("second set-cookie utf8"),
	);

	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"id_token": signed_id_token(&first_transaction.nonce)
		})))
		.mount(&mock)
		.await;

	assert_ne!(first_cookie.name(), second_cookie.name());
	assert!(
		first_cookie
			.name()
			.starts_with(&policy.session.transaction_cookie_prefix)
	);
	assert!(
		second_cookie
			.name()
			.starts_with(&policy.session.transaction_cookie_prefix)
	);

	let mut callback_req = request(
		Method::GET,
		&format!("https://app.example.com/oauth/callback?code=auth-code&state={first_state}"),
		Some("text/html"),
	);
	add_cookie(
		&mut callback_req,
		format!("{}={}", first_cookie.name(), first_cookie.value()),
	);
	add_cookie(
		&mut callback_req,
		format!("{}={}", second_cookie.name(), second_cookie.value()),
	);

	let callback_response =
		direct_response(test_helpers::test_policy(&policy, &mut callback_req).await);
	let set_cookies: Vec<_> = callback_response
		.headers()
		.get_all(header::SET_COOKIE)
		.iter()
		.map(|value| value.to_str().expect("set-cookie utf8").to_string())
		.collect();
	assert!(
		set_cookies
			.iter()
			.any(|cookie| cookie.starts_with(first_cookie.name()) && cookie.contains("Max-Age=0"))
	);
	assert!(
		!set_cookies
			.iter()
			.any(|cookie| cookie.starts_with(second_cookie.name()) && cookie.contains("Max-Age=0"))
	);
}

#[tokio::test]
async fn callback_matching_uses_path_not_redirect_host_or_port() {
	let mock = MockServer::start().await;
	let id_token = signed_id_token(TEST_NONCE);
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"id_token": id_token
		})))
		.mount(&mock)
		.await;

	let policy = test_callback_policy(provider_endpoint(format!("{}/token", mock.uri())));
	let transaction_id = "tx-1";
	let callback_state = encoded_callback_state(transaction_id, "test-state");
	let encoded = encoded_transaction(
		&policy,
		transaction_id,
		"test-state",
		TEST_NONCE,
		"/protected",
		now_unix() + 300,
	);
	let uri =
		format!("https://edge.example.net:8443/oauth/callback?code=auth-code&state={callback_state}");
	let mut req = request(Method::GET, &uri, Some("text/html"));
	add_cookie(
		&mut req,
		format!(
			"{}={encoded}",
			policy.session.transaction_cookie_name(transaction_id)
		),
	);

	let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
	assert_eq!(
		response.headers().get(header::LOCATION).unwrap(),
		"/protected"
	);
}

#[tokio::test]
async fn local_oidc_config_compiles_supported_provider_sources() {
	let mock = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/.well-known/openid-configuration"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"issuer": mock.uri(),
			"authorization_endpoint": format!("{}/authorize", mock.uri()),
			"token_endpoint": format!("{}/token", mock.uri()),
			"jwks_uri": format!("{}/jwks", mock.uri()),
			"token_endpoint_auth_methods_supported": ["client_secret_post"]
		})))
		.mount(&mock)
		.await;
	Mock::given(method("GET"))
		.and(path("/jwks"))
		.respond_with(ResponseTemplate::new(200).set_body_json(test_jwks()))
		.mount(&mock)
		.await;

	let cases = [
		(
			"discovery",
			LocalOidcConfig {
				issuer: mock.uri(),
				discovery: None,
				authorization_endpoint: None,
				token_endpoint: None,
				token_endpoint_auth: None,
				jwks: None,
				client_id: TEST_CLIENT_ID.into(),
				client_secret: Some(SecretString::new("client-secret".into())),
				private_key_jwt: None,
				redirect_uri: "http://localhost:3000/oauth/callback".into(),
				scopes: vec![],
				authorization_params: Default::default(),
				session_ttl: None,
				login: None,
				logout: None,
				credentials: Default::default(),
				bearer: None,
			},
			provider_endpoint(format!("{}/authorize", mock.uri())),
			provider_endpoint(format!("{}/token", mock.uri())),
			TokenEndpointAuth::ClientSecretPost,
		),
		(
			"explicit",
			explicit_local_oidc_config(),
			provider_endpoint("https://issuer.example.com/authorize"),
			provider_endpoint("https://issuer.example.com/token"),
			TokenEndpointAuth::ClientSecretBasic,
		),
		(
			"explicit post",
			LocalOidcConfig {
				token_endpoint_auth: Some(TokenEndpointAuth::ClientSecretPost),
				..explicit_local_oidc_config()
			},
			provider_endpoint("https://issuer.example.com/authorize"),
			provider_endpoint("https://issuer.example.com/token"),
			TokenEndpointAuth::ClientSecretPost,
		),
	];

	for (
		name,
		config,
		expected_authorization_endpoint,
		expected_token_endpoint,
		expected_token_endpoint_auth,
	) in cases
	{
		let policy = compile_local_policy(config, translated_policy_id(name))
			.await
			.expect(name);

		assert_eq!(
			policy.provider.authorization_endpoint, expected_authorization_endpoint,
			"{name}"
		);
		assert_eq!(
			policy.provider.token_endpoint, expected_token_endpoint,
			"{name}"
		);
		assert_eq!(
			token_endpoint_auth(&policy.client),
			Some(expected_token_endpoint_auth),
			"{name}"
		);
	}
}

#[tokio::test]
async fn discovery_rejects_relative_provider_endpoints() {
	let mock = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/.well-known/openid-configuration"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"issuer": mock.uri(),
			"authorization_endpoint": "/authorize",
			"token_endpoint": format!("{}/token", mock.uri()),
			"jwks_uri": format!("{}/jwks", mock.uri()),
			"token_endpoint_auth_methods_supported": ["client_secret_post"]
		})))
		.mount(&mock)
		.await;

	let policy = LocalOidcConfig {
		issuer: mock.uri(),
		discovery: None,
		authorization_endpoint: None,
		token_endpoint: None,
		token_endpoint_auth: None,
		jwks: None,
		client_id: TEST_CLIENT_ID.into(),
		client_secret: Some(SecretString::new("client-secret".into())),
		private_key_jwt: None,
		redirect_uri: "http://localhost:3000/oauth/callback".into(),
		scopes: vec![],
		authorization_params: Default::default(),
		session_ttl: None,
		login: None,
		logout: None,
		credentials: Default::default(),
		bearer: None,
	};
	let err = compile_local_policy(policy, translated_policy_id("discovery-relative-endpoints"))
		.await
		.expect_err("relative discovery endpoint should fail");

	assert!(err.to_string().contains("invalid authorization endpoint"));
}

#[tokio::test]
async fn local_oidc_config_rejects_invalid_configuration() {
	let cases = [
		(
			"login redirect overlaps logout",
			LocalOidcConfig {
				login: Some(super::OidcLogin {
					path: "/auth/start".into(),
					redirect: Some("/auth/end?next=home".into()),
				}),
				logout: Some(super::OidcLogout {
					path: "/auth/end".into(),
					redirect: None,
				}),
				..explicit_local_oidc_config()
			},
			"login.redirect must differ",
		),
		(
			"external login redirect",
			LocalOidcConfig {
				login: Some(super::OidcLogin {
					path: "/auth/start".into(),
					redirect: Some("//evil.example".into()),
				}),
				..explicit_local_oidc_config()
			},
			"login.redirect must be a safe local path",
		),
		(
			"overlapping endpoints",
			LocalOidcConfig {
				login: Some(super::OidcLogin {
					path: "/auth".into(),
					redirect: None,
				}),
				logout: Some(super::OidcLogout {
					path: "/auth".into(),
					redirect: None,
				}),
				..explicit_local_oidc_config()
			},
			"logout.path must be a distinct local path",
		),
		(
			"partial explicit",
			LocalOidcConfig {
				issuer: TEST_ISSUER.into(),
				discovery: None,
				authorization_endpoint: None,
				token_endpoint: Some(provider_endpoint("https://issuer.example.com/token")),
				token_endpoint_auth: None,
				jwks: Some(test_jwks_inline()),
				client_id: TEST_CLIENT_ID.into(),
				client_secret: Some(SecretString::new("client-secret".into())),
				private_key_jwt: None,
				redirect_uri: "http://localhost:3000/oauth/callback".into(),
				scopes: vec![],
				authorization_params: Default::default(),
				session_ttl: None,
				login: None,
				logout: None,
				credentials: Default::default(),
				bearer: None,
			},
			"authorizationEndpoint, tokenEndpoint, and jwks must either all be set or all be omitted",
		),
		(
			"explicit with discovery override",
			LocalOidcConfig {
				discovery: Some(FileInlineOrRemote::Remote {
					url: "https://example.invalid/should-not-be-called"
						.parse()
						.expect("discovery override url"),
				}),
				..explicit_local_oidc_config()
			},
			"oidc discovery must be omitted when authorizationEndpoint, tokenEndpoint, and jwks are configured explicitly",
		),
		(
			"token endpoint auth without explicit provider",
			LocalOidcConfig {
				issuer: TEST_ISSUER.into(),
				discovery: None,
				authorization_endpoint: None,
				token_endpoint: None,
				token_endpoint_auth: Some(TokenEndpointAuth::ClientSecretPost),
				jwks: None,
				client_id: TEST_CLIENT_ID.into(),
				client_secret: Some(SecretString::new("client-secret".into())),
				private_key_jwt: None,
				redirect_uri: "http://localhost:3000/oauth/callback".into(),
				scopes: vec![],
				authorization_params: Default::default(),
				session_ttl: None,
				login: None,
				logout: None,
				credentials: Default::default(),
				bearer: None,
			},
			"tokenEndpointAuth must be omitted unless authorizationEndpoint, tokenEndpoint, and jwks are configured explicitly",
		),
	];

	for (name, config, expected_error_fragment) in cases {
		let err = compile_local_policy(config, translated_policy_id(name))
			.await
			.expect_err(name);
		assert!(err.to_string().contains(expected_error_fragment), "{name}");
	}
}

#[tokio::test]
async fn browser_login_and_logout_flow() {
	let mut policy = test_policy();
	policy.login = Some(super::OidcLogin {
		path: "/auth/start".into(),
		redirect: Some("/sign-in".into()),
	});
	policy.logout = Some(super::OidcLogout {
		path: "/auth/end".into(),
		redirect: Some("/signed-out".into()),
	});
	let mut req = request(
		Method::GET,
		"https://app.example.com/ui/llm/models?tab=all",
		None,
	);
	let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
	assert_eq!(
		response.headers()[header::LOCATION],
		"/sign-in?returnTo=%2Fui%2Fllm%2Fmodels%3Ftab%3Dall"
	);
	assert!(!response.headers().contains_key(header::SET_COOKIE));

	let mut req = request(Method::GET, "https://app.example.com/api/config", None);
	req
		.headers_mut()
		.insert("sec-fetch-mode", "cors".parse().unwrap());
	let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
	assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(response.headers()[header::LOCATION], "/sign-in");

	// A login page left behind the policy starts OAuth rather than redirecting to itself.
	for path in ["/sign-in", "/sign-in?returnTo=%2Fapp"] {
		let mut req = request(Method::GET, &format!("https://app.example.com{path}"), None);
		let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
		assert!(
			response.headers()[header::LOCATION]
				.to_str()
				.unwrap()
				.starts_with("https://issuer.example.com/authorize?")
		);
	}

	for (target, expected) in [
		("%2Fui%2Fllm%2Fmodels%3Ftab%3Dall", "/ui/llm/models?tab=all"),
		("https%3A%2F%2Fevil.example", "/"),
		("%2F%2Fevil.example", "/"),
		("%2Fauth%2Fend", "/"),
	] {
		let mut req = request(
			Method::GET,
			&format!("https://app.example.com/auth/start?returnTo={target}"),
			None,
		);
		let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
		assert!(
			response.headers()[header::LOCATION]
				.to_str()
				.unwrap()
				.starts_with("https://issuer.example.com/authorize?")
		);
		let cookie = response.headers()[header::SET_COOKIE]
			.to_str()
			.unwrap()
			.split(';')
			.next()
			.unwrap();
		let (_, value) = cookie.split_once('=').unwrap();
		let transaction = policy.session.decode_transaction(value).unwrap();
		assert_eq!(transaction.original_uri, expected);
	}

	for (method, origin, expected) in [
		(
			Method::GET,
			Some("https://app.example.com"),
			StatusCode::METHOD_NOT_ALLOWED,
		),
		(Method::POST, None, StatusCode::FORBIDDEN),
		(
			Method::POST,
			Some("https://evil.example"),
			StatusCode::FORBIDDEN,
		),
		(
			Method::POST,
			Some("https://app.example.com"),
			StatusCode::SEE_OTHER,
		),
	] {
		let mut req = request(method, "https://app.example.com/auth/end", None);
		if let Some(origin) = origin {
			req
				.headers_mut()
				.insert(header::ORIGIN, origin.parse().unwrap());
		}
		let result = test_helpers::test_policy(&policy, &mut req).await;
		let response = if expected == StatusCode::SEE_OTHER {
			direct_response(result)
		} else {
			let error = result.expect_err("logout rejection must be a proxy error");
			if expected == StatusCode::FORBIDDEN {
				assert!(matches!(&error, ProxyError::CsrfValidationFailed));
			} else {
				assert!(matches!(&error, ProxyError::MethodNotAllowed));
			}
			error.into_response_with_grpc(false)
		};
		assert_eq!(response.status(), expected);
		if expected == StatusCode::SEE_OTHER {
			assert_eq!(response.headers()[header::LOCATION], "/signed-out");
			let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
			assert!(cookie.starts_with(&format!("{}=;", policy.session.cookie_name)));
			assert!(cookie.contains("Max-Age=0"));
			assert!(cookie.contains("HttpOnly"));
			assert!(
				response
					.headers()
					.get_all(header::SET_COOKIE)
					.iter()
					.any(|value| {
						let cookie = parse_set_cookie(value.to_str().unwrap());
						cookie.name() == policy.session.refresh_cookie_name
							&& cookie.max_age().unwrap().whole_seconds() == 0
					})
			);
		} else {
			assert!(!response.headers().contains_key(header::SET_COOKIE));
		}
	}
	// Logout works without a custom login flow, and its redirect has useful defaults.
	policy.logout.as_mut().unwrap().redirect = None;
	for (login_redirect, expected) in [(Some("/sign-in"), "/sign-in"), (None, "/")] {
		policy.login = login_redirect.map(|redirect| super::OidcLogin {
			path: "/auth/start".into(),
			redirect: Some(redirect.into()),
		});
		let mut req = request(Method::POST, "https://app.example.com/auth/end", None);
		req
			.headers_mut()
			.insert(header::ORIGIN, "https://app.example.com".parse().unwrap());
		let response = direct_response(test_helpers::test_policy(&policy, &mut req).await);
		assert_eq!(response.status(), StatusCode::SEE_OTHER);
		assert_eq!(response.headers()[header::LOCATION], expected);
	}
}

fn test_private_key_jwt() -> crate::http::auth::oauth::PrivateKeyJwt {
	serde_json::from_value(json!({
		"signingKey": TEST_PRIVATE_KEY_PEM,
		"alg": "ES256",
		"kid": TEST_KEY_ID,
	}))
	.expect("private key jwt")
}

fn private_key_jwt_local_oidc_config() -> LocalOidcConfig {
	LocalOidcConfig {
		client_secret: None,
		private_key_jwt: Some(test_private_key_jwt()),
		..explicit_local_oidc_config()
	}
}

async fn mock_discovery(token_endpoint_auth_methods_supported: serde_json::Value) -> MockServer {
	let mock = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/.well-known/openid-configuration"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"issuer": mock.uri(),
			"authorization_endpoint": format!("{}/authorize", mock.uri()),
			"token_endpoint": format!("{}/token", mock.uri()),
			"jwks_uri": format!("{}/jwks", mock.uri()),
			"token_endpoint_auth_methods_supported": token_endpoint_auth_methods_supported,
		})))
		.mount(&mock)
		.await;
	Mock::given(method("GET"))
		.and(path("/jwks"))
		.respond_with(ResponseTemplate::new(200).set_body_json(test_jwks()))
		.mount(&mock)
		.await;
	mock
}

fn discovery_local_oidc_config(issuer: String) -> LocalOidcConfig {
	LocalOidcConfig {
		issuer,
		authorization_endpoint: None,
		token_endpoint: None,
		jwks: None,
		..private_key_jwt_local_oidc_config()
	}
}

#[tokio::test]
async fn private_key_jwt_shapes_exchange_requests() {
	crate::crypto::jwt::init();
	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"id_token": signed_id_token(TEST_NONCE)
		})))
		.mount(&mock)
		.await;
	let provider = Provider {
		issuer: TEST_ISSUER.into(),
		authorization_endpoint: provider_endpoint("https://issuer.example.com/authorize"),
		token_endpoint: provider_endpoint(format!("{}/token", mock.uri())),
		id_token_validator: test_jwt_validator(TEST_CLIENT_ID),
		bearer_validator: None,
	};
	let client_config = ClientConfig {
		client_id: TEST_CLIENT_ID.into(),
		method: OAuthClientAuthMethod::PrivateKeyJwt(
			serde_json::from_value(json!({
				"signingKey": TEST_PRIVATE_KEY_PEM,
				"alg": "ES256",
				"kid": TEST_KEY_ID,
				"assertionAudience": "https://issuer.example.com/token",
			}))
			.expect("private key jwt"),
		),
	};

	provider::exchange_code(
		policy_client(),
		&provider,
		&client_config,
		"https://app.example.com/oauth/callback",
		"code",
		&SecretString::new("verifier".into()),
	)
	.await
	.expect("exchange code");

	let request = &mock.received_requests().await.expect("requests")[0];
	assert!(!request.headers.contains_key("authorization"));
	let form: std::collections::HashMap<String, String> = url::form_urlencoded::parse(&request.body)
		.into_owned()
		.collect();
	assert_eq!(form["grant_type"], "authorization_code");
	assert_eq!(form["client_id"], TEST_CLIENT_ID);
	assert_eq!(
		form["client_assertion_type"],
		"urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
	);
	assert!(!form.contains_key("client_secret"));

	let mut validation = jsonwebtoken::Validation::new(Algorithm::ES256);
	validation.set_audience(&["https://issuer.example.com/token"]);
	validation.set_issuer(&[TEST_CLIENT_ID]);
	let assertion = jsonwebtoken::decode::<serde_json::Value>(
		&form["client_assertion"],
		&jsonwebtoken::DecodingKey::from_jwk(&test_jwks().keys[0]).expect("decoding key"),
		&validation,
	)
	.expect("assertion verifies with the client's public key");
	assert_eq!(assertion.header.kid.as_deref(), Some(TEST_KEY_ID));
	assert_eq!(assertion.claims["sub"], TEST_CLIENT_ID);
	assert!(assertion.claims["jti"].is_string());
}

#[tokio::test]
async fn local_oidc_config_compiles_private_key_jwt() {
	let policy = compile_local_policy(
		private_key_jwt_local_oidc_config(),
		translated_policy_id("explicit-private-key-jwt"),
	)
	.await
	.expect("explicit privateKeyJwt");
	let OAuthClientAuthMethod::PrivateKeyJwt(ref key) = policy.client.method else {
		panic!("expected PrivateKeyJwt");
	};
	assert_eq!(
		key.assertion_audience(),
		Some("https://issuer.example.com/token")
	);

	for (name, supported) in [
		(
			"advertised",
			json!(["client_secret_basic", "private_key_jwt"]),
		),
		("not advertised", serde_json::Value::Null),
		("empty list", json!([])),
	] {
		let mock = mock_discovery(supported).await;
		let policy = compile_local_policy(
			discovery_local_oidc_config(mock.uri()),
			translated_policy_id(name),
		)
		.await
		.expect(name);
		let OAuthClientAuthMethod::PrivateKeyJwt(ref key) = policy.client.method else {
			panic!("expected PrivateKeyJwt for {name}");
		};
		assert_eq!(
			key.assertion_audience(),
			Some(format!("{}/token", mock.uri()).as_str()),
			"{name}"
		);
	}
}

#[tokio::test]
async fn local_oidc_config_rejects_invalid_client_auth() {
	let mock = mock_discovery(json!(["client_secret_basic"])).await;
	let cases = [
		(
			"both",
			LocalOidcConfig {
				client_secret: Some(SecretString::new("client-secret".into())),
				..private_key_jwt_local_oidc_config()
			},
			"clientSecret and privateKeyJwt are mutually exclusive",
		),
		(
			"neither",
			LocalOidcConfig {
				private_key_jwt: None,
				..private_key_jwt_local_oidc_config()
			},
			"either clientSecret or privateKeyJwt must be set",
		),
		(
			"tokenEndpointAuth",
			LocalOidcConfig {
				token_endpoint_auth: Some(TokenEndpointAuth::ClientSecretPost),
				..private_key_jwt_local_oidc_config()
			},
			"tokenEndpointAuth must be omitted when privateKeyJwt is configured",
		),
		(
			"unsupported by provider",
			discovery_local_oidc_config(mock.uri()),
			"does not include private_key_jwt",
		),
	];

	for (name, config, expected) in cases {
		let err = compile_local_policy(config, translated_policy_id(name))
			.await
			.expect_err(name);
		assert!(err.to_string().contains(expected), "{name}: {err}");
	}
}
