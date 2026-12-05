use std::collections::HashMap;

use base64::Engine;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use url::form_urlencoded;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::client_auth::{CertificateHeader, RawPrivateKeyJwt, sign_client_assertion};
use super::cross_app_access::{
	CrossAppAccessAuthConfig, CrossAppAccessEndpoint, CrossAppAccessProfile,
	CrossAppAccessSubjectToken,
};
use super::workload_authorization_grant::{
	WorkloadAuthorizationGrantAuthConfig, WorkloadAuthorizationGrantEndpoint,
	WorkloadAuthorizationGrantSubjectToken,
};
use super::*;
use crate::http::Body;
use crate::http::auth::JwtSigningAlg;
use crate::http::oauth::{
	CLIENT_ASSERTION_TYPE_JWT_BEARER, GRANT_TYPE_JWT_BEARER, GRANT_TYPE_TOKEN_EXCHANGE,
	TOKEN_TYPE_ACCESS, TOKEN_TYPE_ID, TOKEN_TYPE_ID_JAG, TOKEN_TYPE_JWT, TOKEN_TYPE_WAG,
};
use crate::serdes::FileOrInline;
use crate::types::agent::{BackendTrafficPolicy, SimpleBackendReference, Target};

fn policy_client() -> PolicyClient {
	PolicyClient::new(
		crate::test_helpers::proxymock::setup_proxy_test("{}")
			.unwrap()
			.inputs(),
	)
}

fn policy_client_with_dynamic_address_filter() -> PolicyClient {
	let mut inputs = Arc::unwrap_or_clone(
		crate::test_helpers::proxymock::setup_proxy_test("{}")
			.unwrap()
			.inputs(),
	);
	inputs.upstream =
		crate::client::Client::new(&inputs.cfg.dns, None, crate::BackendConfig::default(), None);
	PolicyClient::new(Arc::new(inputs))
}

fn token_body() -> serde_json::Value {
	json!({
		"access_token": "upstream-token",
		"token_type": "Bearer",
		"issued_token_type": TOKEN_TYPE_ACCESS,
		"expires_in": 3600,
	})
}

async fn mock_token_endpoint(body: ResponseTemplate) -> MockServer {
	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(body)
		.mount(&mock)
		.await;
	mock
}

fn endpoint(mock: &MockServer) -> Arc<SimpleBackendReference> {
	Arc::new(SimpleBackendReference::InlineBackend(Target::Address(
		*mock.address(),
	)))
}

fn base_auth(endpoint: Arc<SimpleBackendReference>) -> OAuthTokenExchangeAuth {
	OAuthTokenExchangeAuth {
		target: SimpleBackendReferenceWithPoliciesAndPath {
			target: SimpleBackendReferenceWithPolicies {
				target: endpoint,
				policies: vec![],
			},
			path: None,
		},
		path: "/token".into(),
		grant_type: OAuthGrantType::TokenExchange,
		subject_token: TokenSpec::default(),
		actor_token: None,
		audiences: vec![],
		scopes: vec![],
		resources: vec![],
		requested_token_type: None,
		client_auth: None,
		additional_params: BTreeMap::new(),
		grant_redemption: None,
		authorization_location: AuthorizationLocation::default(),
		cache: Some(InMemoryTokenCache::default()),
	}
}

fn auth(endpoint: Arc<SimpleBackendReference>) -> OAuthTokenExchangeAuth {
	OAuthTokenExchangeAuth {
		audiences: vec!["https://upstream.example".into()],
		..base_auth(endpoint)
	}
}

fn cross_app_access_endpoint(endpoint: Arc<SimpleBackendReference>) -> CrossAppAccessEndpoint {
	CrossAppAccessEndpoint {
		target: SimpleBackendReferenceWithPoliciesAndPath {
			target: SimpleBackendReferenceWithPolicies {
				target: endpoint,
				policies: vec![],
			},
			path: None,
		},
		path: "/token".into(),
		client_auth: OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: None,
			},
		},
		additional_params: BTreeMap::new(),
	}
}

fn cross_app_access_config(
	idp: Arc<SimpleBackendReference>,
	resource_as: Arc<SimpleBackendReference>,
) -> CrossAppAccessAuthConfig {
	CrossAppAccessAuthConfig {
		identity_provider: cross_app_access_endpoint(idp),
		resource_authorization_server: cross_app_access_endpoint(resource_as),
		audience: "https://resource-as.example".into(),
		profile: CrossAppAccessProfile::IdJag,
		resources: vec![],
		scopes: vec!["read".into()],
		access_token_scopes: None,
		subject_token: None,
		cache: Some(InMemoryTokenCache::default()),
	}
}

fn cross_app_access(
	idp: Arc<SimpleBackendReference>,
	resource_as: Arc<SimpleBackendReference>,
) -> CrossAppAccessAuth {
	cross_app_access_config(idp, resource_as).into()
}

fn cross_app_access_with_resources(
	idp: Arc<SimpleBackendReference>,
	resource_as: Arc<SimpleBackendReference>,
	resources: Vec<String>,
) -> CrossAppAccessAuth {
	let mut config = cross_app_access_config(idp, resource_as);
	config.resources = resources;
	config.into()
}

fn workload_authorization_grant_endpoint(
	endpoint: Arc<SimpleBackendReference>,
) -> WorkloadAuthorizationGrantEndpoint {
	WorkloadAuthorizationGrantEndpoint {
		target: SimpleBackendReferenceWithPoliciesAndPath {
			target: SimpleBackendReferenceWithPolicies {
				target: endpoint,
				policies: vec![],
			},
			path: None,
		},
		path: "/token".into(),
		client_auth: None,
		additional_params: BTreeMap::new(),
	}
}

fn workload_authorization_grant_config(
	wip: Arc<SimpleBackendReference>,
	authorization_server: Arc<SimpleBackendReference>,
) -> WorkloadAuthorizationGrantAuthConfig {
	WorkloadAuthorizationGrantAuthConfig {
		workload_identity_provider: workload_authorization_grant_endpoint(wip),
		authorization_server: workload_authorization_grant_endpoint(authorization_server),
		audience: "https://as.example".into(),
		resources: vec!["https://api.example".into()],
		scopes: vec!["read".into()],
		access_token_scopes: None,
		subject_token: None,
		cache: Some(InMemoryTokenCache::default()),
	}
}

fn client_secret_post(client_id: &str, client_secret: &str) -> OAuthClientAuth {
	OAuthClientAuth {
		client_id: client_id.into(),
		method: OAuthClientAuthMethod::ClientSecretPost {
			client_secret: Some(client_secret.to_string().into()),
		},
	}
}

fn wag_response() -> serde_json::Value {
	json!({
		"access_token": "wag-assertion",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_WAG,
		"expires_in": 60,
	})
}

fn exchange_req(subject: &str, token_type: &str) -> ExchangeRequest {
	ExchangeRequest {
		subject_token: subject.to_string().into(),
		subject_token_type: token_type_from_urn(token_type),
		..Default::default()
	}
}

fn token_type_from_urn(token_type: &str) -> OAuthTokenType {
	OAuthTokenType::from_urn(token_type).unwrap()
}

fn jwt_with_claims(claims: &serde_json::Value) -> String {
	let header = BASE64_URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
	let body = BASE64_URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
	format!("{header}.{body}.sig")
}

const TEST_EC_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgltxBTVDLg7C6vE1T
7OtwJIZ/dpm8ygE2MBTjPCY3hgahRANCAARYzu50EeBrT0rELmTGroaGtn0zdjxL
1lOGr9fGw5wOGcXO0+Gn5F5sIxGyTM0FwnUHFNz2SoixZR5dtxhNc+Lo
-----END PRIVATE KEY-----
";

const TEST_EC_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBEzCBugIBATAKBggqhkjOPQQDAjAWMRQwEgYDVQQDDAt0ZXN0LWNsaWVudDAe
Fw0yNjA3MjIwNDE0NThaFw0zNjA3MTkwNDE0NThaMBYxFDASBgNVBAMMC3Rlc3Qt
Y2xpZW50MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEWM7udBHga09KxC5kxq6G
hrZ9M3Y8S9ZThq/XxsOcDhnFztPhp+RebCMRskzNBcJ1BxTc9kqIsWUeXbcYTXPi
6DAKBggqhkjOPQQDAgNIADBFAiEAgECXIs3VPrp++0UvPRk1fVXbIo+p19qOQG8e
a/ilbAkCIDgWcfFL3rujLODULW5JbYq9n2xykz5cFTkvLAoAury0
-----END CERTIFICATE-----
";

const TEST_EC_CERT_DER_BASE64: &str = "MIIBEzCBugIBATAKBggqhkjOPQQDAjAWMRQwEgYDVQQDDAt0ZXN0LWNsaWVudDAeFw0yNjA3MjIwNDE0NThaFw0zNjA3MTkwNDE0NThaMBYxFDASBgNVBAMMC3Rlc3QtY2xpZW50MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEWM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq/XxsOcDhnFztPhp+RebCMRskzNBcJ1BxTc9kqIsWUeXbcYTXPi6DAKBggqhkjOPQQDAgNIADBFAiEAgECXIs3VPrp++0UvPRk1fVXbIo+p19qOQG8ea/ilbAkCIDgWcfFL3rujLODULW5JbYq9n2xykz5cFTkvLAoAury0";
const TEST_EC_CERT_SHA256_THUMBPRINT: &str = "LA9ZC2X4Pp6GweXI77YHyao7DPcTLuQKuNmauXVPCcs";

const TEST_MISMATCHED_CERT_PEM: &str =
	include_str!("../../../../tests/common/testdata/root-cert.pem");

const TEST_INVALID_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----
bm90IGEgY2VydGlmaWNhdGU=
-----END CERTIFICATE-----
";

fn claims_with_may_act(
	subject_token: &str,
	may_act: serde_json::Value,
) -> crate::http::jwt::Claims {
	let serde_json::Value::Object(inner) = json!({"may_act": may_act}) else {
		unreachable!()
	};
	crate::http::jwt::Claims {
		inner,
		jwt: subject_token.to_string().into(),
	}
}

fn backend_info() -> crate::http::auth::BackendInfo {
	crate::http::auth::BackendInfo {
		target: crate::types::agent::BackendTarget::Invalid,
		call_target: Target::Hostname(crate::strng::new("unused"), 0),
		inputs: crate::test_helpers::proxymock::setup_proxy_test("{}")
			.unwrap()
			.inputs(),
	}
}

fn incoming_request() -> crate::http::Request {
	::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, "Bearer subj")
		.body(Body::empty())
		.unwrap()
}

#[test]
fn missing_subject_token_is_invalid_request() {
	let auth = auth(Arc::new(SimpleBackendReference::Invalid));
	let req = ::http::Request::builder()
		.uri("http://upstream/")
		.body(Body::empty())
		.unwrap();

	assert!(matches!(
		auth.build_exchange_request(&req),
		Err(ProxyError::InvalidRequest)
	));
}

async fn sent_form_params(mock: &MockServer) -> HashMap<String, String> {
	let req = &mock.received_requests().await.unwrap()[0];
	form_urlencoded::parse(&req.body).into_owned().collect()
}

#[tokio::test]
async fn token_exchange_client_sends_and_caches_the_complete_request() {
	let first = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let second = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let exchange =
		TokenExchangeClient::new(Duration::from_secs(60), Duration::from_secs(4), 1024 * 1024);
	let audiences = vec!["audience-b".to_owned(), "audience-a".to_owned()];
	let scopes = vec!["write".to_owned(), "read".to_owned()];
	let resources = vec![
		"https://resource.example/two".to_owned(),
		"urn:resource:one".to_owned(),
	];
	let additional_parameters = vec![
		("options".to_owned(), "one".to_owned()),
		("options".to_owned(), "two".to_owned()),
	];
	let subject = SecretString::from("actor-jwt".to_owned());
	let first_endpoint = format!("{}/token", first.uri());
	exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &first_endpoint,
				subject_token: subject.clone(),
				audiences: &audiences,
				scopes: &scopes,
				resources: &resources,
				requested_token_type: Some(TOKEN_TYPE_ACCESS),
				additional_parameters: &additional_parameters,
			},
		)
		.await
		.unwrap();
	exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &first_endpoint,
				subject_token: subject.clone(),
				audiences: &audiences,
				scopes: &scopes,
				resources: &resources,
				requested_token_type: Some(TOKEN_TYPE_ACCESS),
				additional_parameters: &additional_parameters,
			},
		)
		.await
		.unwrap();
	let second_endpoint = format!("{}/token", second.uri());
	exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &second_endpoint,
				subject_token: subject,
				audiences: &audiences,
				scopes: &scopes,
				resources: &resources,
				requested_token_type: Some(TOKEN_TYPE_ACCESS),
				additional_parameters: &additional_parameters,
			},
		)
		.await
		.unwrap();

	let requests = first.received_requests().await.unwrap();
	assert_eq!(requests.len(), 1);
	let pairs = form_urlencoded::parse(&requests[0].body)
		.into_owned()
		.collect::<Vec<_>>();
	for pair in [
		("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
		("subject_token", "actor-jwt"),
		("subject_token_type", TOKEN_TYPE_JWT),
		("requested_token_type", TOKEN_TYPE_ACCESS),
		("audience", "audience-a"),
		("audience", "audience-b"),
		("scope", "read write"),
		("resource", "https://resource.example/two"),
		("resource", "urn:resource:one"),
		("options", "one"),
		("options", "two"),
	] {
		assert!(
			pairs
				.iter()
				.any(|actual| actual.0 == pair.0 && actual.1 == pair.1)
		);
	}
	assert_eq!(second.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn token_exchange_client_rejects_unsafe_endpoint_addresses() {
	let endpoint = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let exchange =
		TokenExchangeClient::new(Duration::from_secs(60), Duration::from_secs(4), 1024 * 1024);
	let error = exchange
		.exchange(
			&policy_client_with_dynamic_address_filter(),
			TokenExchangeRequest {
				endpoint: &format!("{}/token", endpoint.uri()),
				subject_token: SecretString::from("actor-jwt".to_owned()),
				audiences: &[],
				scopes: &[],
				resources: &[],
				requested_token_type: None,
				additional_parameters: &[],
			},
		)
		.await
		.unwrap_err();
	assert!(matches!(
		error,
		FetchError::Backend(BackendAuthError::Local(_))
	));
	assert!(endpoint.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn token_exchange_client_rejects_mismatched_issued_type_without_token_type() {
	let endpoint = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "upstream-token",
		"issued_token_type": TOKEN_TYPE_JWT,
	})))
	.await;
	let exchange =
		TokenExchangeClient::new(Duration::from_secs(60), Duration::from_secs(4), 1024 * 1024);
	let error = exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &format!("{}/token", endpoint.uri()),
				subject_token: SecretString::from("actor-jwt".to_owned()),
				audiences: &[],
				scopes: &[],
				resources: &[],
				requested_token_type: Some(TOKEN_TYPE_ACCESS),
				additional_parameters: &[],
			},
		)
		.await
		.unwrap_err();
	assert!(error.to_string().contains("expected"), "got: {error}");
}

#[rstest]
#[case::id_jag(TOKEN_TYPE_ID_JAG)]
#[case::wag(TOKEN_TYPE_WAG)]
#[tokio::test]
async fn token_exchange_client_rejects_grant_requested_type(#[case] grant_type: &str) {
	let endpoint = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "grant-assertion",
		"token_type": "N_A",
		"issued_token_type": grant_type,
	})))
	.await;
	let exchange =
		TokenExchangeClient::new(Duration::from_secs(60), Duration::from_secs(4), 1024 * 1024);
	let error = exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &format!("{}/token", endpoint.uri()),
				subject_token: SecretString::from("actor-jwt".to_owned()),
				audiences: &[],
				scopes: &[],
				resources: &[],
				requested_token_type: Some(grant_type),
				additional_parameters: &[],
			},
		)
		.await
		.unwrap_err();
	assert!(
		matches!(error, FetchError::Backend(BackendAuthError::Local(_))),
		"got: {error:?}"
	);
	assert!(endpoint.received_requests().await.unwrap().is_empty());
}

#[rstest]
#[case::id_jag(TOKEN_TYPE_ID_JAG)]
#[case::wag(TOKEN_TYPE_WAG)]
#[tokio::test]
async fn token_exchange_client_rejects_issued_grant_without_requested_type(
	#[case] grant_type: &str,
) {
	let endpoint = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "grant-assertion",
		"issued_token_type": grant_type,
	})))
	.await;
	let exchange =
		TokenExchangeClient::new(Duration::from_secs(60), Duration::from_secs(4), 1024 * 1024);
	let error = exchange
		.exchange(
			&policy_client(),
			TokenExchangeRequest {
				endpoint: &format!("{}/token", endpoint.uri()),
				subject_token: SecretString::from("actor-jwt".to_owned()),
				audiences: &[],
				scopes: &[],
				resources: &[],
				requested_token_type: None,
				additional_parameters: &[],
			},
		)
		.await
		.unwrap_err();
	assert!(
		error.to_string().contains("not a backend credential"),
		"got: {error}"
	);
}

#[rstest]
#[case::id_jag(TOKEN_TYPE_ID_JAG)]
#[case::wag(TOKEN_TYPE_WAG)]
#[tokio::test]
async fn oauth_token_exchange_rejects_issued_grant_labeled_bearer(#[case] grant_type: &str) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "grant-assertion",
		"token_type": "Bearer",
		"issued_token_type": grant_type,
	})))
	.await;
	let error = fetch_token(
		&policy_client(),
		&auth(endpoint(&mock)),
		exchange_req("subj-jwt", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(
		error.to_string().contains("not a backend credential"),
		"got: {error}"
	);
}

fn assert_proto_err_contains(proto: proto::OAuthTokenExchange, expected: &str) {
	let err = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap_err();
	assert!(
		matches!(err, ProtoError::Generic(ref m) if m.contains(expected)),
		"expected error containing {expected:?}, got {err:?}"
	);
}

#[test]
fn deserializes_minimal_config() {
	let a: OAuthTokenExchangeAuth =
		serde_json::from_str(r#"{"host": "localhost:8089", "path": "/oauth2/token"}"#).unwrap();
	assert!(matches!(
		a.target.target.target.as_ref(),
		SimpleBackendReference::InlineBackend(_)
	));
	assert_eq!(a.path, "/oauth2/token");
	assert!(a.cache.is_some());
}

#[test]
fn deserializes_token_endpoint_url() {
	let a: OAuthTokenExchangeAuth =
		serde_json::from_str(r#"{"host": "https://auth.example.com/v1/oauth/token"}"#).unwrap();
	a.validate_load().unwrap();
	assert_eq!(
		a.target.path.as_ref().map(|p| p.as_str()),
		Some("/v1/oauth/token")
	);
	assert!(matches!(
		a.target.target.target.as_ref(),
		SimpleBackendReference::InlineBackend(Target::Hostname(host, 443)) if host.as_str() == "auth.example.com"
	));
	assert!(matches!(
		a.target.target.policies.as_slice(),
		[BackendTrafficPolicy::BackendTLS(_)]
	));

	let a: OAuthTokenExchangeAuth = serde_json::from_str(
		r#"{"host": "https://auth.example.com/v1/oauth/token", "path": "/token"}"#,
	)
	.unwrap();
	assert_load_err(a, "path must not be set");
}

#[test]
fn deserializes_local_cache_config() {
	let a: OAuthTokenExchangeAuth = serde_json::from_str(
		r#"{
			"host": "localhost:8089",
			"cache": {
				"defaultTtl": "42s"
			}
		}"#,
	)
	.unwrap();

	assert!(a.cache.is_some());

	let cfg: TokenCacheConfig = serde_json::from_value(json!({"defaultTtl": "42s"})).unwrap();
	assert_eq!(cfg.default_ttl, Some(Duration::from_secs(42)));
}

#[test]
fn local_cache_config_can_disable_storage() {
	let a: OAuthTokenExchangeAuth = serde_json::from_str(
		r#"{
			"host": "localhost:8089",
			"cache": {
				"maxEntries": 0
			}
		}"#,
	)
	.unwrap();

	assert!(a.cache.is_none());
}

#[test]
fn deserializes_custom_subject_token_type_uri() {
	let auth = serde_json::from_str::<OAuthTokenExchangeAuth>(
		r#"{"host": "localhost:8089", "subjectToken": {"tokenType": "urn:company:domain:human"}}"#,
	)
	.expect("custom absolute URI token type should deserialize");
	assert_eq!(
		auth.subject_token.token_type.as_str(),
		"urn:company:domain:human"
	);
}

#[tokio::test]
async fn fails_closed_on_slow_endpoint() {
	let mock = mock_token_endpoint(
		ResponseTemplate::new(200)
			.set_body_json(token_body())
			.set_delay(Duration::from_secs(2)),
	)
	.await;
	let mut a = base_auth(endpoint(&mock));
	a.target.target.policies = vec![BackendTrafficPolicy::HTTP(crate::types::backend::HTTP {
		request_timeout: Some(Duration::from_millis(50)),
		..Default::default()
	})];

	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains("timeout"), "got: {err}");
}

#[tokio::test]
async fn sends_form_params() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = auth(endpoint(&mock));

	let tok = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj-jwt", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("exchange succeeds");
	assert_eq!(tok.expose_secret(), "upstream-token");

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["grant_type"], GRANT_TYPE_TOKEN_EXCHANGE);
	assert_eq!(pairs["subject_token"], "subj-jwt");
	assert_eq!(pairs["subject_token_type"], TOKEN_TYPE_ACCESS);
	assert_eq!(pairs["audience"], "https://upstream.example");
	for k in ["scope", "resource", "client_id", "requested_token_type"] {
		assert!(!pairs.contains_key(k), "unset param {k} must not be sent");
	}
}

#[tokio::test]
async fn sends_optional_params() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		scopes: vec!["read".into(), "write".into()],
		resources: vec!["https://upstream.example/api".into()],
		requested_token_type: Some(OAuthTokenType::AccessToken),
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: None,
			},
		}),
		..base_auth(endpoint(&mock))
	};

	fetch_token(&policy_client(), &a, exchange_req("subj", TOKEN_TYPE_JWT))
		.await
		.unwrap();
	let pairs = sent_form_params(&mock).await;
	assert!(!pairs.contains_key("audience"));
	assert_eq!(pairs["subject_token_type"], TOKEN_TYPE_JWT);
	assert_eq!(pairs["scope"], "read write");
	assert_eq!(pairs["resource"], "https://upstream.example/api");
	assert_eq!(pairs["requested_token_type"], TOKEN_TYPE_ACCESS);
	assert_eq!(pairs["client_id"], "gateway-client");
	assert!(
		!pairs.contains_key("client_secret"),
		"public client sends no secret"
	);
}

#[tokio::test]
async fn sends_custom_subject_token_type() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		subject_token: TokenSpec {
			source: AuthorizationLocation::default(),
			token_type: token_type_from_urn("urn:company:domain:human"),
		},
		..base_auth(endpoint(&mock))
	};

	fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", "urn:company:domain:human"),
	)
	.await
	.unwrap();
	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["subject_token_type"], "urn:company:domain:human");
	assert!(
		!pairs.contains_key("requested_token_type"),
		"requested_token_type must be omitted when unset"
	);
}

#[tokio::test]
async fn sends_google_sts_workload_identity_form_without_authorization_header() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let audience = "//iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/pool/providers/provider";
	let a = OAuthTokenExchangeAuth {
		audiences: vec![audience.into()],
		scopes: vec!["https://www.googleapis.com/auth/cloud-platform".into()],
		requested_token_type: Some(OAuthTokenType::AccessToken),
		..base_auth(endpoint(&mock))
	};

	fetch_token(
		&policy_client(),
		&a,
		exchange_req("external-id-token", TOKEN_TYPE_ID),
	)
	.await
	.unwrap();

	let req = &mock.received_requests().await.unwrap()[0];
	assert!(
		req.headers.get("authorization").is_none(),
		"Google STS requests should not send client auth when client_auth is unset"
	);
	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["grant_type"], GRANT_TYPE_TOKEN_EXCHANGE);
	assert_eq!(pairs["audience"], audience);
	assert_eq!(
		pairs["scope"],
		"https://www.googleapis.com/auth/cloud-platform"
	);
	assert_eq!(pairs["requested_token_type"], TOKEN_TYPE_ACCESS);
	assert_eq!(pairs["subject_token"], "external-id-token");
	assert_eq!(pairs["subject_token_type"], TOKEN_TYPE_ID);
}

#[rstest]
#[case(TOKEN_TYPE_JWT, "upstream-jwt")]
#[case(TOKEN_TYPE_ID, "upstream-id-token")]
#[tokio::test]
async fn accepts_requested_response_type(
	#[case] requested_token_type: &str,
	#[case] access_token: &str,
) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": access_token,
		"token_type": "Bearer",
		"issued_token_type": requested_token_type,
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		requested_token_type: Some(token_type_from_urn(requested_token_type)),
		..base_auth(endpoint(&mock))
	};

	let tok = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("requested response type should be accepted");
	assert_eq!(tok.expose_secret(), access_token);
}

#[tokio::test]
async fn client_secret_basic_uses_authorization_header() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: "gw client".into(),
			method: OAuthClientAuthMethod::ClientSecretBasic {
				client_secret: "s3cr3t".into(),
			},
		}),
		..base_auth(endpoint(&mock))
	};

	fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap();

	let req = &mock.received_requests().await.unwrap()[0];
	let header = req.headers["authorization"].to_str().unwrap();
	assert_eq!(
		header,
		format!("Basic {}", BASE64_STANDARD.encode("gw+client:s3cr3t"))
	);
	let pairs = sent_form_params(&mock).await;
	assert!(
		!pairs.contains_key("client_id"),
		"basic auth keeps creds out of the body"
	);
	assert!(!pairs.contains_key("client_secret"));
}

#[tokio::test]
async fn client_secret_post_uses_form_body() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: Some("s3cr3t".into()),
			},
		}),
		..base_auth(endpoint(&mock))
	};

	fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap();

	let req = &mock.received_requests().await.unwrap()[0];
	assert!(req.headers.get("authorization").is_none());
	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["client_id"], "gateway-client");
	assert_eq!(pairs["client_secret"], "s3cr3t");
}

#[tokio::test]
async fn jwt_bearer_sends_assertion() {
	// RFC 7523 response: a plain RFC 6749 body with no issued_token_type.
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "upstream-token",
		"token_type": "Bearer",
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		grant_type: OAuthGrantType::JwtBearer,
		..base_auth(endpoint(&mock))
	};

	let tok = fetch_token(
		&policy_client(),
		&a,
		exchange_req("the-jwt", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("jwt-bearer exchange succeeds");
	assert_eq!(tok.expose_secret(), "upstream-token");

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["grant_type"], GRANT_TYPE_JWT_BEARER);
	assert_eq!(pairs["assertion"], "the-jwt");
	for k in [
		"subject_token",
		"subject_token_type",
		"requested_token_type",
	] {
		assert!(!pairs.contains_key(k), "jwt-bearer must not send {k}");
	}
}

#[tokio::test]
async fn id_jag_chain_exchanges_two_legs_and_caches_final_token() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "id-jag-assertion",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_ID_JAG,
		"expires_in": 120,
	})))
	.await;
	let resource_as = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "resource-access-token",
		"token_type": "Bearer",
		"expires_in": 3600,
	})))
	.await;
	let identity = cross_app_access_with_resources(
		endpoint(&idp),
		endpoint(&resource_as),
		vec!["https://api.resource-as.example/chat".into()],
	);
	let a = identity.oauth_token_exchange();

	for _ in 0..2 {
		let tok = fetch_token(&policy_client(), a, exchange_req("id-token", TOKEN_TYPE_ID))
			.await
			.expect("id-jag chain succeeds");
		assert_eq!(tok.expose_secret(), "resource-access-token");
	}

	let idp_requests = idp.received_requests().await.unwrap();
	assert_eq!(idp_requests.len(), 1, "root cache stores the final bearer");
	let idp_pairs: HashMap<String, String> = form_urlencoded::parse(&idp_requests[0].body)
		.into_owned()
		.collect();
	assert_eq!(idp_pairs["requested_token_type"], TOKEN_TYPE_ID_JAG);
	assert_eq!(idp_pairs["audience"], "https://resource-as.example");
	assert_eq!(idp_pairs["subject_token_type"], TOKEN_TYPE_ID);
	assert_eq!(idp_pairs["scope"], "read");
	assert_eq!(
		idp_pairs["resource"], "https://api.resource-as.example/chat",
		"idp ID-JAG request must carry the target resource"
	);

	let resource_requests = resource_as.received_requests().await.unwrap();
	assert_eq!(resource_requests.len(), 1);
	let resource_pairs: HashMap<String, String> = form_urlencoded::parse(&resource_requests[0].body)
		.into_owned()
		.collect();
	assert_eq!(resource_pairs["grant_type"], GRANT_TYPE_JWT_BEARER);
	assert_eq!(resource_pairs["assertion"], "id-jag-assertion");
	// The jwt-bearer leg sends `scope` to select the access-token scopes, but omits `resource`
	// (bound via the ID-JAG claims).
	assert_eq!(resource_pairs["scope"], "read");
	assert!(!resource_pairs.contains_key("resource"));
}

#[tokio::test]
async fn id_jag_chain_omits_explicitly_empty_access_token_scopes() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "id-jag-assertion",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_ID_JAG,
	})))
	.await;
	let resource_as = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "resource-access-token",
		"token_type": "Bearer",
	})))
	.await;
	let mut config = cross_app_access_config(endpoint(&idp), endpoint(&resource_as));
	config.access_token_scopes = Some(vec![]);
	let identity = CrossAppAccessAuth::from(config);

	fetch_token(
		&policy_client(),
		identity.oauth_token_exchange(),
		exchange_req("id-token", TOKEN_TYPE_ID),
	)
	.await
	.expect("id-jag chain succeeds");

	let idp_pairs = sent_form_params(&idp).await;
	assert_eq!(idp_pairs["scope"], "read");
	let resource_pairs = sent_form_params(&resource_as).await;
	assert!(
		!resource_pairs.contains_key("scope"),
		"empty accessTokenScopes must omit scope"
	);
}

#[tokio::test]
async fn id_jag_intermediate_rejects_bearer_token_type() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "id-jag-assertion",
		"token_type": "Bearer",
		"issued_token_type": TOKEN_TYPE_ID_JAG,
	})))
	.await;
	let resource_as =
		mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let identity = cross_app_access(endpoint(&idp), endpoint(&resource_as));
	let a = identity.oauth_token_exchange();

	let err = fetch_token(&policy_client(), a, exchange_req("subj", TOKEN_TYPE_ID))
		.await
		.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("unsupported token_type for id-jag: Bearer"),
		"got: {err}"
	);
	assert!(resource_as.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn wag_chain_exchanges_two_legs_and_caches_final_token() {
	let wip = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(wag_response())).await;
	let authorization_server = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "resource-access-token",
		"token_type": "Bearer",
		"expires_in": 3600,
	})))
	.await;
	let auth = WorkloadAuthorizationGrantAuth::from(workload_authorization_grant_config(
		endpoint(&wip),
		endpoint(&authorization_server),
	));
	let a = auth.oauth_token_exchange();

	for _ in 0..2 {
		let tok = fetch_token(
			&policy_client(),
			a,
			exchange_req("workload-jwt", TOKEN_TYPE_JWT),
		)
		.await
		.expect("wag chain succeeds");
		assert_eq!(tok.expose_secret(), "resource-access-token");
	}

	let wip_requests = wip.received_requests().await.unwrap();
	assert_eq!(wip_requests.len(), 1, "root cache stores the final bearer");
	let wip_pairs = sent_form_params(&wip).await;
	assert_eq!(wip_pairs["grant_type"], GRANT_TYPE_TOKEN_EXCHANGE);
	assert_eq!(wip_pairs["requested_token_type"], TOKEN_TYPE_WAG);
	assert_eq!(wip_pairs["subject_token"], "workload-jwt");
	assert_eq!(wip_pairs["subject_token_type"], TOKEN_TYPE_JWT);
	assert_eq!(wip_pairs["audience"], "https://as.example");
	assert_eq!(wip_pairs["scope"], "read");
	// WAG sends `resource` to the authorization server, not the Workload Identity Provider.
	assert!(!wip_pairs.contains_key("resource"));
	// No client authentication unless configured.
	assert!(!wip_pairs.contains_key("client_id"));
	assert!(!wip_requests[0].headers.contains_key("authorization"));

	let as_requests = authorization_server.received_requests().await.unwrap();
	assert_eq!(as_requests.len(), 1);
	let as_pairs = sent_form_params(&authorization_server).await;
	assert_eq!(as_pairs["grant_type"], GRANT_TYPE_JWT_BEARER);
	assert_eq!(as_pairs["assertion"], "wag-assertion");
	assert_eq!(as_pairs["resource"], "https://api.example");
	// The WAG's `scope` claim carries the scopes; redemption omits `scope` by default.
	assert!(!as_pairs.contains_key("scope"));
	assert!(!as_pairs.contains_key("client_id"));
	assert!(!as_requests[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn wag_chain_sends_client_auth_only_to_its_endpoint() {
	let wip = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(wag_response())).await;
	let authorization_server =
		mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let mut config =
		workload_authorization_grant_config(endpoint(&wip), endpoint(&authorization_server));
	config.workload_identity_provider.client_auth =
		Some(client_secret_post("gateway-at-wip", "wip-secret"));
	config.authorization_server.client_auth = Some(client_secret_post("gateway-at-as", "as-secret"));
	let auth = WorkloadAuthorizationGrantAuth::from(config);

	fetch_token(
		&policy_client(),
		auth.oauth_token_exchange(),
		exchange_req("workload-jwt", TOKEN_TYPE_JWT),
	)
	.await
	.expect("wag chain succeeds");

	let wip_pairs = sent_form_params(&wip).await;
	assert_eq!(wip_pairs["client_id"], "gateway-at-wip");
	assert_eq!(wip_pairs["client_secret"], "wip-secret");
	let as_pairs = sent_form_params(&authorization_server).await;
	assert_eq!(as_pairs["client_id"], "gateway-at-as");
	assert_eq!(as_pairs["client_secret"], "as-secret");
}

#[rstest]
#[case::id_jag(json!({"access_token": "a", "token_type": "N_A", "issued_token_type": TOKEN_TYPE_ID_JAG}), "expected urn:ietf:params:oauth:token-type:wag")]
#[case::access_token(json!({"access_token": "a", "token_type": "N_A", "issued_token_type": TOKEN_TYPE_ACCESS}), "expected urn:ietf:params:oauth:token-type:wag")]
#[case::missing_issued_token_type(json!({"access_token": "a", "token_type": "N_A"}), "missing issued_token_type")]
#[case::bearer(json!({"access_token": "a", "token_type": "Bearer", "issued_token_type": TOKEN_TYPE_WAG}), "unsupported token_type for wag: Bearer")]
#[case::missing_token_type(json!({"access_token": "a", "issued_token_type": TOKEN_TYPE_WAG}), "missing token_type for wag")]
#[tokio::test]
async fn wag_intermediate_must_be_a_wag(
	#[case] wip_response: serde_json::Value,
	#[case] expected: &str,
) {
	let wip = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(wip_response)).await;
	let authorization_server =
		mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let auth = WorkloadAuthorizationGrantAuth::from(workload_authorization_grant_config(
		endpoint(&wip),
		endpoint(&authorization_server),
	));

	let err = fetch_token(
		&policy_client(),
		auth.oauth_token_exchange(),
		exchange_req("workload-jwt", TOKEN_TYPE_JWT),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains(expected), "got: {err}");
	assert!(
		authorization_server
			.received_requests()
			.await
			.unwrap()
			.is_empty()
	);
}

#[tokio::test]
async fn id_jag_grant_redemption_client_error_is_upstream_failure() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "id-jag-assertion",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_ID_JAG,
	})))
	.await;
	let resource_as = mock_token_endpoint(
		ResponseTemplate::new(400)
			.set_body_string(r#"{"error":"invalid_grant","error_description":"issuer not trusted"}"#),
	)
	.await;
	let identity = cross_app_access(endpoint(&idp), endpoint(&resource_as));
	let a = identity.oauth_token_exchange();

	let err = fetch_token(&policy_client(), a, exchange_req("subj", TOKEN_TYPE_ID))
		.await
		.unwrap_err();
	assert!(
		matches!(
			&err,
			FetchError::Backend(BackendAuthError::CredentialProvider(_))
		),
		"got: {err:?}"
	);
	let msg = err.to_string();
	assert!(msg.contains("grant redemption returned status 400"));
	assert!(!msg.contains("invalid_grant"), "got: {msg}");
	assert!(!msg.contains("issuer not trusted"), "got: {msg}");
	assert_eq!(
		err
			.into_proxy_error()
			.into_response_with_grpc(false)
			.status(),
		::http::StatusCode::BAD_GATEWAY
	);
}

fn identity_chaining(
	idp: Arc<SimpleBackendReference>,
	resource_as: Arc<SimpleBackendReference>,
) -> CrossAppAccessAuth {
	let mut config = cross_app_access_config(idp, resource_as);
	config.profile = CrossAppAccessProfile::IdentityChaining;
	config.subject_token = Some(CrossAppAccessSubjectToken {
		source: AuthorizationLocation::default(),
		token_type: OAuthTokenType::AccessToken,
	});
	config.into()
}

#[tokio::test]
async fn identity_chaining_names_the_protected_resource_when_redeeming_the_grant() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "jwt-authorization-grant",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_JWT,
	})))
	.await;
	let resource_as = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "domain-b-access-token",
		"token_type": "Bearer",
		"expires_in": 3600,
	})))
	.await;
	let mut config = cross_app_access_config(endpoint(&idp), endpoint(&resource_as));
	config.profile = CrossAppAccessProfile::IdentityChaining;
	config.subject_token = Some(CrossAppAccessSubjectToken {
		source: AuthorizationLocation::default(),
		token_type: OAuthTokenType::AccessToken,
	});
	config.resources = vec!["https://mcp.domain-b.example/mcp".into()];
	let chaining: CrossAppAccessAuth = config.into();

	let tok = fetch_token(
		&policy_client(),
		chaining.oauth_token_exchange(),
		exchange_req("domain-a-access-token", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("identity chaining succeeds");
	assert_eq!(tok.expose_secret(), "domain-b-access-token");

	let idp_pairs = sent_form_params(&idp).await;
	assert_eq!(idp_pairs["grant_type"], GRANT_TYPE_TOKEN_EXCHANGE);
	assert_eq!(idp_pairs["subject_token"], "domain-a-access-token");
	assert_eq!(idp_pairs["audience"], "https://resource-as.example");
	assert!(!idp_pairs.contains_key("requested_token_type"));
	assert!(!idp_pairs.contains_key("resource"));

	let resource_pairs = sent_form_params(&resource_as).await;
	assert_eq!(resource_pairs["grant_type"], GRANT_TYPE_JWT_BEARER);
	assert_eq!(resource_pairs["assertion"], "jwt-authorization-grant");
	assert_eq!(
		resource_pairs["resource"],
		"https://mcp.domain-b.example/mcp"
	);
	assert_eq!(resource_pairs["scope"], "read");

	assert_eq!(
		serde_json::to_value(&chaining).unwrap()["resources"],
		json!(["https://mcp.domain-b.example/mcp"])
	);
}

#[rstest]
#[case::bearer_access_token(
	json!({"access_token": "domain-a-token", "token_type": "Bearer", "issued_token_type": TOKEN_TYPE_ACCESS}),
	"issued_token_type urn:ietf:params:oauth:token-type:access_token, expected"
)]
#[case::jwt_labeled_bearer(
	json!({"access_token": "domain-a-token", "token_type": "Bearer", "issued_token_type": TOKEN_TYPE_JWT}),
	"unsupported token_type for identity chaining jwt grant: Bearer"
)]
#[case::missing_issued_token_type(
	json!({"access_token": "domain-a-token", "token_type": "N_A"}),
	"missing issued_token_type"
)]
#[case::missing_token_type(
	json!({"access_token": "domain-a-token", "issued_token_type": TOKEN_TYPE_JWT}),
	"missing token_type for identity chaining jwt grant"
)]
#[case::id_jag(
	json!({"access_token": "id-jag", "token_type": "N_A", "issued_token_type": TOKEN_TYPE_ID_JAG}),
	"expected urn:ietf:params:oauth:token-type:jwt"
)]
#[tokio::test]
async fn identity_chaining_never_sends_a_non_grant_to_the_resource_authorization_server(
	#[case] idp_response: serde_json::Value,
	#[case] expected: &str,
) {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(idp_response)).await;
	let resource_as =
		mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let chaining = identity_chaining(endpoint(&idp), endpoint(&resource_as));

	let err = fetch_token(
		&policy_client(),
		chaining.oauth_token_exchange(),
		exchange_req("domain-a-access-token", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains(expected), "got: {err}");
	assert!(resource_as.received_requests().await.unwrap().is_empty());
}

#[rstest]
#[case::without_token_type(json!({"access_token": "id-jag-assertion", "issued_token_type": TOKEN_TYPE_ID_JAG}), None)]
#[case::identity_chaining_grant(
	json!({"access_token": "jwt-grant", "token_type": "N_A", "issued_token_type": TOKEN_TYPE_JWT}),
	Some("expected urn:ietf:params:oauth:token-type:id-jag")
)]
#[tokio::test]
async fn id_jag_intermediate_response_contract(
	#[case] idp_response: serde_json::Value,
	#[case] expected_err: Option<&str>,
) {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(idp_response)).await;
	let resource_as =
		mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let identity = cross_app_access(endpoint(&idp), endpoint(&resource_as));

	let result = fetch_token(
		&policy_client(),
		identity.oauth_token_exchange(),
		exchange_req("id-token", TOKEN_TYPE_ID),
	)
	.await;
	let resource_calls = resource_as.received_requests().await.unwrap().len();
	match expected_err {
		None => {
			assert_eq!(result.unwrap().expose_secret(), "upstream-token");
			assert_eq!(resource_calls, 1);
		},
		Some(expected) => {
			let err = result.unwrap_err();
			assert!(err.to_string().contains(expected), "got: {err}");
			assert_eq!(resource_calls, 0);
		},
	}
}

#[test]
fn deserializes_identity_chaining_profile() {
	let auth: CrossAppAccessAuth = serde_json::from_value(json!({
		"identityProvider": {
			"host": "as-a.example.com:443",
			"path": "/token",
			"clientAuth": {"clientId": "gateway-at-a", "clientSecret": "a-secret"}
		},
		"resourceAuthorizationServer": {
			"host": "as-b.example.com:443",
			"path": "/token",
			"clientAuth": {"clientId": "gateway-at-b", "clientSecret": "b-secret"}
		},
		"audience": "https://as-b.example.com",
		"profile": "identityChaining",
		"subjectToken": {"tokenType": TOKEN_TYPE_ACCESS}
	}))
	.unwrap();
	auth.validate_load().unwrap();
	assert_eq!(auth.profile(), CrossAppAccessProfile::IdentityChaining);
	assert_eq!(auth.oauth_token_exchange().requested_token_type, None);

	let serialized = serde_json::to_value(&auth).unwrap();
	assert_eq!(serialized["profile"], "identityChaining");
}

#[test]
fn id_jag_profile_is_the_default_and_is_not_serialized() {
	let backend = || Arc::new(SimpleBackendReference::Invalid);
	let auth = cross_app_access(backend(), backend());
	assert_eq!(auth.profile(), CrossAppAccessProfile::IdJag);
	assert_eq!(
		auth.oauth_token_exchange().requested_token_type,
		Some(OAuthTokenType::IdJag)
	);
	let serialized = serde_json::to_value(&auth).unwrap();
	assert!(serialized.get("profile").is_none());
}

#[rstest]
#[case::id_jag_without_request(
	CrossAppAccessProfile::IdJag,
	None,
	"grant_redemption for id-jag requires requested_token_type urn:ietf:params:oauth:token-type:id-jag"
)]
#[case::identity_chaining_with_request(
	CrossAppAccessProfile::IdentityChaining,
	Some(OAuthTokenType::AccessToken),
	"grant_redemption for identity chaining jwt grant requires requested_token_type to be unset"
)]
fn grant_redemption_requires_matching_request_form(
	#[case] profile: CrossAppAccessProfile,
	#[case] requested_token_type: Option<OAuthTokenType>,
	#[case] expected: &str,
) {
	let backend = || Arc::new(SimpleBackendReference::Invalid);
	let mut config = cross_app_access_config(backend(), backend());
	config.profile = profile;
	let mut oauth = CrossAppAccessAuth::from(config)
		.oauth_token_exchange()
		.clone();
	oauth.requested_token_type = requested_token_type;
	assert_load_err(oauth, expected);
}

#[tokio::test]
async fn private_key_jwt_sends_client_assertion_form_fields() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let private_key = PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: Some(FileOrInline::Inline(TEST_EC_CERT_PEM.to_string()).into()),
		certificate_header: Some(CertificateHeader::X5c),
		alg: JwtSigningAlg::Es256,
		kid: Some("kid-1".into()),
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.unwrap();
	let a = OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::PrivateKeyJwt(private_key),
		}),
		..base_auth(endpoint(&mock))
	};

	fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap();

	let req = &mock.received_requests().await.unwrap()[0];
	assert!(req.headers.get("authorization").is_none());
	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["client_id"], "gateway-client");
	assert_eq!(
		pairs["client_assertion_type"],
		CLIENT_ASSERTION_TYPE_JWT_BEARER
	);
	#[derive(serde::Deserialize)]
	struct AssertionClaims {
		iss: String,
		sub: String,
		aud: String,
		jti: String,
		nbf: u64,
		iat: u64,
		exp: u64,
	}
	let claims: AssertionClaims = decode_unverified_jwt_claims(&pairs["client_assertion"]).unwrap();
	let header = jsonwebtoken::decode_header(&pairs["client_assertion"]).unwrap();
	assert_eq!(header.x5c, Some(vec![TEST_EC_CERT_DER_BASE64.to_string()]));
	assert_eq!(header.x5t_s256, None);
	assert_eq!(claims.iss, "gateway-client");
	assert_eq!(claims.sub, "gateway-client");
	assert_eq!(claims.aud, "https://issuer.example/token");
	assert!(!claims.jti.is_empty());
	assert_eq!(claims.nbf, claims.iat);
	assert_eq!(claims.exp - claims.iat, 310);
}

#[test]
fn private_key_jwt_debug_redacts_key_and_certificate() {
	let raw = RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: Some(FileOrInline::Inline(TEST_EC_CERT_PEM.to_string()).into()),
		certificate_header: Some(CertificateHeader::X5c),
		alg: JwtSigningAlg::Es256,
		kid: Some("kid-1".into()),
		assertion_audience: Some("https://issuer.example/token".into()),
	};
	let raw_debug = format!("{raw:?}");
	assert!(!raw_debug.contains(TEST_EC_PRIVATE_KEY_PEM));
	assert!(!raw_debug.contains(TEST_EC_CERT_PEM));
	assert!(raw_debug.contains("[REDACTED]"));

	let private_key = PrivateKeyJwt::try_from(raw).unwrap();
	let debug = format!("{private_key:?}");
	assert!(!debug.contains(TEST_EC_PRIVATE_KEY_PEM));
	assert!(!debug.contains(TEST_EC_CERT_DER_BASE64));
	assert!(debug.contains("x5c: Some(\"[REDACTED]\")"));
	assert!(debug.contains("alg: Es256"));
}

#[test]
fn private_key_jwt_sets_x5t_s256_header() {
	crate::crypto::jwt::init();
	let private_key = serde_json::from_value::<PrivateKeyJwt>(json!({
		"signingKey": TEST_EC_PRIVATE_KEY_PEM,
		"certificate": TEST_EC_CERT_PEM,
		"certificateHeader": "x5t#S256",
		"alg": "ES256",
		"assertionAudience": "https://issuer.example/token",
	}))
	.unwrap();

	let assertion = sign_client_assertion("gateway-client", &private_key).unwrap();
	let header = jsonwebtoken::decode_header(&assertion).unwrap();
	assert_eq!(header.x5c, None);
	assert_eq!(
		header.x5t_s256.as_deref(),
		Some(TEST_EC_CERT_SHA256_THUMBPRINT)
	);
}

#[test]
fn private_key_jwt_signs_with_ps256() {
	crate::crypto::jwt::init();
	let signing_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_RSA_SHA256).unwrap();
	let public_key = signing_key.public_key_pem();
	let private_key = PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(signing_key.serialize_pem()),
		certificate: None,
		certificate_header: None,
		alg: JwtSigningAlg::Ps256,
		kid: None,
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.unwrap();

	let assertion = sign_client_assertion("gateway-client", &private_key).unwrap();
	assert_eq!(
		jsonwebtoken::decode_header(&assertion).unwrap().alg,
		jsonwebtoken::Algorithm::PS256
	);
	let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::PS256);
	validation.set_audience(&["https://issuer.example/token"]);
	validation.set_issuer(&["gateway-client"]);
	jsonwebtoken::decode::<serde_json::Value>(
		&assertion,
		&jsonwebtoken::DecodingKey::from_rsa_pem(public_key.as_bytes()).unwrap(),
		&validation,
	)
	.unwrap();
}

#[rstest]
#[case::missing_header(true, false, "certificate_header is required when certificate is set")]
#[case::missing_certificate(false, true, "certificate is required when certificate_header is set")]
fn private_key_jwt_requires_certificate_and_header_together(
	#[case] with_certificate: bool,
	#[case] with_certificate_header: bool,
	#[case] expected: &str,
) {
	let err = PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: with_certificate
			.then(|| FileOrInline::Inline(TEST_EC_CERT_PEM.to_string()))
			.map(Into::into),
		certificate_header: with_certificate_header.then_some(CertificateHeader::X5c),
		alg: JwtSigningAlg::Es256,
		kid: None,
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.expect_err("certificate and certificate_header must be configured together");
	assert!(err.contains(expected), "got: {err}");
}

#[test]
fn private_key_jwt_rejects_bad_key_at_deserialize_time() {
	let err = serde_json::from_str::<OAuthTokenExchangeAuth>(
		r#"{
			"host": "localhost:8089",
			"clientAuth": {
				"clientId": "gateway-client",
				"method": "privateKeyJwt",
				"signingKey": "not a key",
				"alg": "ES256",
				"assertionAudience": "https://issuer.example/token"
			}
		}"#,
	)
	.expect_err("bad key must fail during config load");
	assert!(err.to_string().contains("signing_key"), "got: {err}");
}

#[test]
fn private_key_jwt_rejects_non_certificate_pem_at_deserialize_time() {
	let config = format!(
		r#"{{
			"host": "localhost:8089",
			"clientAuth": {{
				"clientId": "gateway-client",
				"method": "privateKeyJwt",
				"signingKey": {signing_key:?},
				"certificate": {certificate:?},
				"certificateHeader": "x5c",
				"alg": "ES256",
				"assertionAudience": "https://issuer.example/token"
			}}
		}}"#,
		signing_key = TEST_EC_PRIVATE_KEY_PEM,
		certificate = TEST_EC_PRIVATE_KEY_PEM,
	);
	let err = serde_json::from_str::<OAuthTokenExchangeAuth>(&config)
		.expect_err("non-certificate PEM must fail during config load");
	assert!(
		err.to_string().contains("expected CERTIFICATE"),
		"got: {err}"
	);
}

#[test]
fn private_key_jwt_rejects_invalid_certificate_in_chain() {
	let err = PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: Some(
			FileOrInline::Inline(format!("{TEST_EC_CERT_PEM}{TEST_INVALID_CERT_PEM}")).into(),
		),
		certificate_header: Some(CertificateHeader::X5c),
		alg: JwtSigningAlg::Es256,
		kid: None,
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.expect_err("every x5c entry must be a valid X.509 certificate");
	assert!(
		err.contains("failed to parse oauth private_key_jwt certificate"),
		"got: {err}"
	);
}

#[test]
fn private_key_jwt_warns_but_accepts_mismatched_certificate() {
	PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: Some(FileOrInline::Inline(TEST_MISMATCHED_CERT_PEM.to_string()).into()),
		certificate_header: Some(CertificateHeader::X5c),
		alg: JwtSigningAlg::Es256,
		kid: None,
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.expect("a certificate mismatch must remain non-fatal");
}

#[test]
fn client_auth_rejects_unknown_fields() {
	let err = serde_json::from_str::<OAuthTokenExchangeAuth>(
		r#"{
			"host": "localhost:8089",
			"clientAuth": {
				"clientId": "gateway-client",
				"method": "clientSecretPost",
				"clientSecret": "secret",
				"clientSecrett": "typo"
			}
		}"#,
	)
	.expect_err("unknown clientAuth fields must fail during config load");
	assert!(
		err.to_string().contains("did not match any variant"),
		"got: {err}"
	);
}

#[test]
fn client_auth_defaults_to_basic_when_method_is_omitted() {
	let auth = serde_json::from_str::<OAuthTokenExchangeAuth>(
		r#"{
			"host": "localhost:8089",
			"clientAuth": {
				"clientId": "gateway-client",
				"clientSecret": "secret"
			}
		}"#,
	)
	.unwrap();
	let client_auth = auth.client_auth.expect("client auth");
	assert_eq!(client_auth.client_id, "gateway-client");
	assert!(matches!(
		client_auth.method,
		OAuthClientAuthMethod::ClientSecretBasic { .. }
	));
}

#[test]
fn cross_app_access_endpoint_rejects_unknown_fields() {
	let err = serde_json::from_str::<CrossAppAccessAuth>(
		r#"{
				"identityProvider": {
					"host": "idp.example.com:443",
					"clientAuth": {
						"clientId": "gateway-at-idp",
						"method": "clientSecretPost"
					}
				},
				"resourceAuthorizationServer": {
					"host": "chat.example.com:443",
					"tokenEndpointPat": "/oauth2/token",
					"clientAuth": {
						"clientId": "gateway-at-chat",
						"method": "clientSecretPost"
					}
				},
				"audience": "https://chat.example.com/"
			}"#,
	)
	.expect_err("unknown endpoint fields must fail during config load");
	assert!(err.to_string().contains("unknown field"), "got: {err}");
}

fn cross_app_access_local_config() -> CrossAppAccessAuth {
	let auth: CrossAppAccessAuth = serde_json::from_str(
		r#"{
				"identityProvider": {
					"host": "idp.example.com:443",
					"path": "/oauth2/token",
					"clientAuth": {
						"clientId": "gateway-at-idp",
						"method": "clientSecretBasic",
						"clientSecret": "mock-idp-client-secret"
					}
				},
				"resourceAuthorizationServer": {
					"host": "chat.example.com:443",
					"path": "/oauth2/token",
					"clientAuth": {
						"clientId": "gateway-at-chat",
						"method": "clientSecretBasic",
						"clientSecret": "mock-resource-authorization-server-client-secret"
					}
				},
				"audience": "https://chat.example.com/",
				"resources": ["https://api.chat.example.com/"],
				"scopes": ["chat.read", "chat.history"],
				"subjectToken": {
					"source": { "expression": "jwt.the_id_token" }
				},
				"cache": {
					"defaultTtl": "1h"
				}
			}"#,
	)
	.unwrap();
	auth.validate_load().unwrap();
	auth
}

#[test]
fn deserializes_cross_app_access_local_config_shape() {
	let auth = cross_app_access_local_config();
	let oauth = auth.oauth_token_exchange();
	assert_eq!(oauth.requested_token_type, Some(OAuthTokenType::IdJag));
	assert!(matches!(
		&oauth.subject_token.source,
		AuthorizationLocation::Expression(expression)
			if expression.original_expression == "jwt.the_id_token"
	));
	assert_eq!(oauth.subject_token.token_type, OAuthTokenType::IdToken);
	// The IdP token-exchange leg carries the configured resource (draft requires it there).
	assert_eq!(oauth.resources, ["https://api.chat.example.com/"]);
	// The jwt-bearer leg carries `scope` (selects access-token scopes) but not `resource`.
	let grant_redemption = oauth.grant_redemption.as_ref().expect("grant redemption");
	assert!(grant_redemption.resources.is_empty());
	assert_eq!(grant_redemption.scopes, ["chat.read", "chat.history"]);
}

#[rstest]
#[case::absent(None, &["read"])]
#[case::empty(Some(vec![]), &[])]
#[case::override_scopes(Some(vec!["backend.read".into()]), &["backend.read"])]
fn cross_app_access_resolves_access_token_scopes(
	#[case] access_token_scopes: Option<Vec<String>>,
	#[case] expected: &[&str],
) {
	let mut config = cross_app_access_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	config.access_token_scopes = access_token_scopes;

	let auth = CrossAppAccessAuth::from(config);
	assert_eq!(
		auth
			.oauth_token_exchange()
			.grant_redemption
			.as_ref()
			.expect("grant redemption")
			.scopes,
		expected
	);
}

#[test]
fn cross_app_access_subject_token_source_override() {
	let mut config = cross_app_access_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);

	// Unset: the id_token is read from the Authorization Bearer header.
	let auth = CrossAppAccessAuth::from(config.clone());
	let subject_token = &auth.oauth_token_exchange().subject_token;
	assert!(matches!(
		&subject_token.source,
		AuthorizationLocation::Header { name, .. } if name == ::http::header::AUTHORIZATION
	));
	assert_eq!(subject_token.token_type, OAuthTokenType::IdToken);

	// Overridden source; the exchange still declares an id_token subject.
	config.subject_token = Some(CrossAppAccessSubjectToken {
		source: serde_json::from_str(r#"{"expression": "jwt.the_id_token"}"#).unwrap(),
		..Default::default()
	});
	let auth = CrossAppAccessAuth::from(config);
	let subject_token = &auth.oauth_token_exchange().subject_token;
	let AuthorizationLocation::Expression(expr) = &subject_token.source else {
		panic!(
			"expected an expression source, got {:?}",
			subject_token.source
		);
	};
	assert_eq!(expr.original_expression, "jwt.the_id_token");
	assert_eq!(subject_token.token_type, OAuthTokenType::IdToken);
}

#[rstest]
#[case::access_token(TOKEN_TYPE_ACCESS)]
#[case::custom("urn:company:domain:human")]
fn cross_app_access_subject_token_type_override(#[case] token_type: &str) {
	let mut config = cross_app_access_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	let subject_token: CrossAppAccessSubjectToken =
		serde_json::from_value(json!({ "tokenType": token_type })).unwrap();
	assert_eq!(
		serde_json::to_value(&subject_token).unwrap()["tokenType"],
		token_type
	);
	config.subject_token = Some(subject_token);

	let auth = CrossAppAccessAuth::from(config);
	assert_eq!(
		auth
			.oauth_token_exchange()
			.subject_token
			.token_type
			.as_str(),
		token_type
	);
}

#[test]
fn cross_app_access_rejects_id_jag_subject_token_type() {
	let mut config = cross_app_access_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	config.subject_token = Some(CrossAppAccessSubjectToken {
		token_type: OAuthTokenType::IdJag,
		..Default::default()
	});

	let err = CrossAppAccessAuth::from(config)
		.validate_load()
		.unwrap_err();
	assert!(err.contains("subjectToken tokenType id-jag"));
}

#[test]
fn serializes_cross_app_access_local_config_shape() {
	let serialized = serde_json::to_value(cross_app_access_local_config()).unwrap();
	assert!(serialized.get("identityProvider").is_some());
	assert!(serialized.get("resourceAuthorizationServer").is_some());
	assert_eq!(serialized["audience"], "https://chat.example.com/");
	assert_eq!(
		serialized["resources"],
		json!(["https://api.chat.example.com/"])
	);
	assert_eq!(serialized["scopes"], json!(["chat.read", "chat.history"]));
	assert!(serialized.get("accessTokenScopes").is_none());
	assert_eq!(serialized["identityProvider"]["path"], "/oauth2/token");
	assert_eq!(
		serialized["subjectToken"]["source"],
		json!({ "expression": "jwt.the_id_token" })
	);
	assert_eq!(
		serialized["identityProvider"]["clientAuth"]["clientId"],
		"gateway-at-idp"
	);
	assert_eq!(
		serialized["resourceAuthorizationServer"]["clientAuth"]["clientId"],
		"gateway-at-chat"
	);
	assert!(serialized.get("oauthTokenExchange").is_none());
	assert!(serialized.get("cache").is_none());
}

#[rstest]
#[case::unset(None, None)]
#[case::matching(Some(vec!["read".into()]), None)]
#[case::empty(Some(vec![]), Some(json!([])))]
#[case::different(Some(vec!["backend.read".into()]), Some(json!(["backend.read"])))]
fn serializes_cross_app_access_scope_override(
	#[case] access_token_scopes: Option<Vec<String>>,
	#[case] expected: Option<serde_json::Value>,
) {
	let backend = || Arc::new(SimpleBackendReference::Invalid);
	let mut config = cross_app_access_config(backend(), backend());
	config.access_token_scopes = access_token_scopes;

	let serialized = serde_json::to_value(CrossAppAccessAuth::from(config)).unwrap();
	assert_eq!(serialized.get("accessTokenScopes"), expected.as_ref());
}

#[test]
fn serializes_cross_app_access_subject_token() {
	let backend = || {
		Arc::new(SimpleBackendReference::InlineBackend(Target::Hostname(
			crate::strng::new("idp.example.com"),
			443,
		)))
	};
	let mut config = cross_app_access_config(backend(), backend());

	// The default Bearer-header source is spelled out on the way back to config.
	let serialized = serde_json::to_value(CrossAppAccessAuth::from(config.clone())).unwrap();
	assert_eq!(
		serialized["subjectToken"]["source"],
		json!({ "header": { "name": "authorization", "prefix": "Bearer " } })
	);

	// A configured source is preserved on the way back to config.
	config.subject_token = Some(CrossAppAccessSubjectToken {
		source: serde_json::from_str(r#"{"expression": "jwt.the_id_token"}"#).unwrap(),
		token_type: OAuthTokenType::AccessToken,
	});
	let serialized = serde_json::to_value(CrossAppAccessAuth::from(config)).unwrap();
	assert_eq!(
		serialized["subjectToken"],
		json!({
			"source": { "expression": "jwt.the_id_token" },
			"tokenType": TOKEN_TYPE_ACCESS
		})
	);
}

#[rstest]
#[case::header(r#"{"header":{"name":"x-subject-token","prefix":"Token "}}"#)]
#[case::query_parameter(r#"{"queryParameter":{"name":"subject_token"}}"#)]
#[case::cookie(r#"{"cookie":{"name":"subject_token"}}"#)]
#[case::expression(r#"{"expression":"jwt.the_id_token"}"#)]
fn round_trips_cross_app_access_subject_token_source(#[case] source: &str) {
	let backend = || {
		Arc::new(SimpleBackendReference::InlineBackend(Target::Hostname(
			crate::strng::new("idp.example.com"),
			443,
		)))
	};
	let mut config = cross_app_access_config(backend(), backend());
	config.subject_token = Some(CrossAppAccessSubjectToken {
		source: serde_json::from_str(source).unwrap(),
		..Default::default()
	});

	let serialized = serde_json::to_value(CrossAppAccessAuth::from(config)).unwrap();
	assert_eq!(
		serialized["subjectToken"]["source"],
		serde_json::from_str::<serde_json::Value>(source).unwrap()
	);

	let mut round_trip_config = cross_app_access_config(backend(), backend());
	round_trip_config.subject_token =
		Some(serde_json::from_value(serialized["subjectToken"].clone()).unwrap());
	let round_tripped = CrossAppAccessAuth::from(round_trip_config);
	let round_tripped =
		serde_json::to_value(round_tripped).expect("round-tripped config should serialize");
	assert_eq!(
		round_tripped["subjectToken"]["source"],
		serialized["subjectToken"]["source"]
	);
}

#[test]
fn cross_app_access_validate_load_preserves_path_prefix() {
	let mut config = cross_app_access_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	config.resource_authorization_server.path = "oauth2/token".into();
	let auth = CrossAppAccessAuth::from(config);

	let err = auth.validate_load().expect_err("invalid path should fail");
	assert!(
		err.contains("crossAppAccess.resourceAuthorizationServer.path"),
		"got: {err}"
	);
}

#[test]
fn workload_authorization_grant_endpoint_rejects_unknown_fields() {
	let err = serde_json::from_str::<WorkloadAuthorizationGrantAuth>(
		r#"{
				"workloadIdentityProvider": { "host": "wip.example.com:443" },
				"authorizationServer": {
					"host": "as.example.com:443",
					"tokenEndpointPat": "/oauth2/token"
				},
				"audience": "https://as.example.com"
			}"#,
	)
	.expect_err("unknown endpoint fields must fail during config load");
	assert!(err.to_string().contains("unknown field"), "got: {err}");
}

fn workload_authorization_grant_local_config() -> WorkloadAuthorizationGrantAuth {
	let auth: WorkloadAuthorizationGrantAuth = serde_json::from_str(
		r#"{
				"workloadIdentityProvider": {
					"host": "wip.example.com:443",
					"path": "/token"
				},
				"authorizationServer": {
					"host": "as.example.com:443",
					"path": "/oauth2/token",
					"clientAuth": {
						"clientId": "gateway-at-as",
						"method": "clientSecretBasic",
						"clientSecret": "mock-as-client-secret"
					}
				},
				"audience": "https://as.example.com",
				"resources": ["https://api.example.com/"],
				"scopes": ["tickets.read"],
				"subjectToken": {
					"source": { "header": { "name": "x-workload-token" } }
				}
			}"#,
	)
	.unwrap();
	auth.validate_load().unwrap();
	auth
}

#[test]
fn deserializes_workload_authorization_grant_local_config_shape() {
	let auth = workload_authorization_grant_local_config();
	let oauth = auth.oauth_token_exchange();
	assert_eq!(oauth.requested_token_type, Some(OAuthTokenType::Wag));
	assert_eq!(oauth.subject_token.token_type, OAuthTokenType::Jwt);
	assert_eq!(oauth.audiences, ["https://as.example.com"]);
	assert!(oauth.client_auth.is_none());
	// The WAG leg carries no `resource`; the jwt-bearer leg carries it (WAG section 5).
	assert!(oauth.resources.is_empty());
	let grant_redemption = oauth.grant_redemption.as_ref().expect("grant redemption");
	assert_eq!(grant_redemption.resources, ["https://api.example.com/"]);
	// The WAG's `scope` claim carries the scopes; redemption omits `scope` by default.
	assert!(grant_redemption.scopes.is_empty());
	assert_eq!(
		grant_redemption
			.client_auth
			.as_ref()
			.map(|c| c.client_id.as_str()),
		Some("gateway-at-as")
	);
}

#[rstest]
#[case::absent(None, &[])]
#[case::empty(Some(vec![]), &[])]
#[case::matching(Some(vec!["read".into()]), &["read"])]
#[case::override_scopes(Some(vec!["backend.read".into()]), &["backend.read"])]
fn workload_authorization_grant_resolves_access_token_scopes(
	#[case] access_token_scopes: Option<Vec<String>>,
	#[case] expected: &[&str],
) {
	let mut config = workload_authorization_grant_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	config.access_token_scopes = access_token_scopes;

	let auth = WorkloadAuthorizationGrantAuth::from(config);
	assert_eq!(
		auth
			.oauth_token_exchange()
			.grant_redemption
			.as_ref()
			.expect("grant redemption")
			.scopes,
		expected
	);
}

#[test]
fn serializes_workload_authorization_grant_local_config_shape() {
	let serialized = serde_json::to_value(workload_authorization_grant_local_config()).unwrap();
	assert_eq!(serialized["workloadIdentityProvider"]["path"], "/token");
	assert!(
		serialized["workloadIdentityProvider"]
			.get("clientAuth")
			.is_none()
	);
	assert_eq!(
		serialized["authorizationServer"]["clientAuth"]["clientId"],
		"gateway-at-as"
	);
	assert_eq!(serialized["audience"], "https://as.example.com");
	assert_eq!(serialized["resources"], json!(["https://api.example.com/"]));
	assert_eq!(serialized["scopes"], json!(["tickets.read"]));
	assert!(serialized.get("accessTokenScopes").is_none());
	assert_eq!(
		serialized["subjectToken"],
		json!({ "source": { "header": { "name": "x-workload-token" } } })
	);
	assert!(serialized.get("cache").is_none());
}

#[rstest]
#[case::unset(None, None)]
#[case::empty(Some(vec![]), None)]
#[case::matching(Some(vec!["read".into()]), Some(json!(["read"])))]
#[case::different(Some(vec!["backend.read".into()]), Some(json!(["backend.read"])))]
fn serializes_workload_authorization_grant_scope_override(
	#[case] access_token_scopes: Option<Vec<String>>,
	#[case] expected: Option<serde_json::Value>,
) {
	let backend = || Arc::new(SimpleBackendReference::Invalid);
	let mut config = workload_authorization_grant_config(backend(), backend());
	config.access_token_scopes = access_token_scopes;

	let serialized = serde_json::to_value(WorkloadAuthorizationGrantAuth::from(config)).unwrap();
	assert_eq!(serialized.get("accessTokenScopes"), expected.as_ref());
}

#[rstest]
#[case::empty_audience(
	|c: &mut WorkloadAuthorizationGrantAuthConfig| c.audience = String::new(),
	"workloadAuthorizationGrant audience must not be empty"
)]
#[case::wag_subject_token(
	|c: &mut WorkloadAuthorizationGrantAuthConfig| {
		c.subject_token = Some(WorkloadAuthorizationGrantSubjectToken {
			token_type: OAuthTokenType::Wag,
			..Default::default()
		})
	},
	"subjectToken tokenType wag"
)]
#[case::relative_authorization_server_path(
	|c: &mut WorkloadAuthorizationGrantAuthConfig| c.authorization_server.path = "oauth2/token".into(),
	"workloadAuthorizationGrant.authorizationServer.path"
)]
fn workload_authorization_grant_rejects_invalid_config(
	#[case] modify: fn(&mut WorkloadAuthorizationGrantAuthConfig),
	#[case] expected: &str,
) {
	let mut config = workload_authorization_grant_config(
		Arc::new(SimpleBackendReference::Invalid),
		Arc::new(SimpleBackendReference::Invalid),
	);
	modify(&mut config);

	let err = WorkloadAuthorizationGrantAuth::from(config)
		.validate_load()
		.expect_err("invalid config should fail");
	assert!(err.contains(expected), "got: {err}");
}

#[rstest]
#[case::default("", OAuthTokenType::IdToken)]
#[case::access_token(TOKEN_TYPE_ACCESS, OAuthTokenType::AccessToken)]
#[case::custom(
	"urn:company:domain:human",
	OAuthTokenType::Custom("urn:company:domain:human".into())
)]
fn cross_app_access_from_proto_derives_oauth_chain(
	#[case] token_type: &str,
	#[case] expected_token_type: OAuthTokenType,
) {
	let auth = CrossAppAccessAuth::from_proto(
		proto::CrossAppAccessAuth {
			identity_provider: Some(proto::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::BackendReference {
					kind: Some(proto::backend_reference::Kind::Backend(
						"default/idp".to_string(),
					)),
					..Default::default()
				}),
				token_endpoint_path: Some("/idp/token".to_string()),
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-idp".to_string(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				inline_policies: vec![],
			}),
			resource_authorization_server: Some(proto::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::BackendReference {
					kind: Some(proto::backend_reference::Kind::Backend(
						"default/resource-as".to_string(),
					)),
					..Default::default()
				}),
				token_endpoint_path: Some("/resource/token".to_string()),
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-resource".to_string(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				inline_policies: vec![],
			}),
			audience: "https://resource.example.com".to_string(),
			resources: vec!["https://api.example.com".to_string()],
			scopes: vec!["read".to_string()],
			access_token_scopes: None,
			subject_token: Some(proto::cross_app_access_auth::SubjectToken {
				source: Some(proto::AuthorizationLocation {
					kind: Some(proto::authorization_location::Kind::Expression(
						"jwt.the_id_token".to_string(),
					)),
				}),
				token_type: token_type.to_string(),
			}),
			cache: None,
			translation_error: None,
		},
		&mut Diagnostics::default(),
	)
	.unwrap();

	let oauth = auth.oauth_token_exchange();
	assert_eq!(oauth.requested_token_type, Some(OAuthTokenType::IdJag));
	assert_eq!(oauth.subject_token.token_type, expected_token_type);
	assert!(matches!(
		&oauth.subject_token.source,
		AuthorizationLocation::Expression(expression)
			if expression.original_expression == "jwt.the_id_token"
	));
	assert_eq!(oauth.audiences, ["https://resource.example.com"]);
	assert_eq!(oauth.resources, ["https://api.example.com"]);
	let grant_redemption = oauth.grant_redemption.as_ref().expect("grant redemption");
	assert_eq!(grant_redemption.scopes, ["read"]);
	assert!(grant_redemption.resources.is_empty());
}

#[rstest]
#[case::identity_provider("identityProvider")]
#[case::resource_authorization_server("resourceAuthorizationServer")]
fn cross_app_access_rejects_reserved_additional_param(#[case] endpoint: &str) {
	let mut config = json!({
		"identityProvider": {
			"host": "idp.example.com:443",
			"clientAuth": { "clientId": "gateway-at-idp", "method": "clientSecretPost" }
		},
		"resourceAuthorizationServer": {
			"host": "chat.example.com:443",
			"clientAuth": { "clientId": "gateway-at-chat", "method": "clientSecretPost" }
		},
		"audience": "https://chat.example.com/"
	});
	config[endpoint]["additionalParams"] = json!({ "assertion": "'x'" });
	let auth: CrossAppAccessAuth = serde_json::from_value(config).unwrap();
	let err = auth.validate_load().unwrap_err();
	assert!(err.contains("reserved"), "got: {err}");
}

#[tokio::test]
async fn cross_app_access_sends_additional_params_on_each_leg() {
	let idp = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "id-jag-assertion",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_ID_JAG,
	})))
	.await;
	let resource_as = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "resource-access-token",
		"token_type": "Bearer",
	})))
	.await;
	let auth: CrossAppAccessAuth = serde_json::from_value(json!({
		"identityProvider": {
			"host": format!("http://{}/token", idp.address()),
			"clientAuth": { "clientId": "gateway-at-idp", "method": "clientSecretPost" },
			"additionalParams": { "tenant": "request.headers['x-tenant']" }
		},
		"resourceAuthorizationServer": {
			"host": format!("http://{}/token", resource_as.address()),
			"clientAuth": { "clientId": "gateway-at-resource", "method": "clientSecretPost" },
			"additionalParams": { "workload": "request.headers['x-workload']" }
		},
		"audience": "https://resource-as.example"
	}))
	.unwrap();
	auth.validate_load().unwrap();

	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::CrossAppAccess(Box::new(auth)),
	);
	assert_eq!(backend_auth.cel_expressions().count(), 2);

	let mut req = ::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, "Bearer id-token")
		.header("x-tenant", "acme")
		.header("x-workload", "ticket-bot")
		.body(Body::empty())
		.unwrap();
	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();
	assert_eq!(
		req.headers()[::http::header::AUTHORIZATION],
		"Bearer resource-access-token"
	);

	let idp_pairs = sent_form_params(&idp).await;
	assert_eq!(idp_pairs["tenant"], "acme");
	assert!(!idp_pairs.contains_key("workload"));
	let resource_pairs = sent_form_params(&resource_as).await;
	assert_eq!(resource_pairs["workload"], "ticket-bot");
	assert!(!resource_pairs.contains_key("tenant"));
}

#[rstest]
#[case::absent(None, &["read"])]
#[case::empty(
	Some(proto::cross_app_access_auth::ScopeOverride { values: vec![] }),
	&[]
)]
#[case::override_scopes(
	Some(proto::cross_app_access_auth::ScopeOverride {
		values: vec!["backend.read".into()],
	}),
	&["backend.read"]
)]
fn cross_app_access_from_proto_resolves_access_token_scopes(
	#[case] access_token_scopes: Option<proto::cross_app_access_auth::ScopeOverride>,
	#[case] expected: &[&str],
) {
	let auth = CrossAppAccessAuth::from_proto(
		proto::CrossAppAccessAuth {
			identity_provider: Some(proto::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::BackendReference {
					kind: Some(proto::backend_reference::Kind::Backend(
						"default/idp".into(),
					)),
					..Default::default()
				}),
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-idp".into(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				..Default::default()
			}),
			resource_authorization_server: Some(proto::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::BackendReference {
					kind: Some(proto::backend_reference::Kind::Backend(
						"default/resource-as".into(),
					)),
					..Default::default()
				}),
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-resource".into(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				..Default::default()
			}),
			audience: "https://resource.example.com".into(),
			scopes: vec!["read".into()],
			access_token_scopes,
			..Default::default()
		},
		&mut Diagnostics::default(),
	)
	.unwrap();

	assert_eq!(
		auth
			.oauth_token_exchange()
			.grant_redemption
			.as_ref()
			.expect("grant redemption")
			.scopes,
		expected
	);
}

#[test]
fn cross_app_access_from_proto_rejects_malformed_subject_token_type() {
	let err = CrossAppAccessAuth::from_proto(
		proto::CrossAppAccessAuth {
			subject_token: Some(proto::cross_app_access_auth::SubjectToken {
				token_type: "https://".to_string(),
				..Default::default()
			}),
			..Default::default()
		},
		&mut Diagnostics::default(),
	)
	.unwrap_err();

	assert!(
		err
			.to_string()
			.contains("crossAppAccess.subjectToken.tokenType")
	);
}

#[test]
fn cross_app_access_from_proto_requires_token_endpoint() {
	let err = CrossAppAccessAuth::from_proto(
		proto::CrossAppAccessAuth {
			identity_provider: Some(proto::cross_app_access_auth::Endpoint {
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-idp".to_string(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				..Default::default()
			}),
			resource_authorization_server: Some(proto::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::BackendReference {
					kind: Some(proto::backend_reference::Kind::Backend(
						"default/resource-as".to_string(),
					)),
					..Default::default()
				}),
				client_auth: Some(proto::OAuthClientAuth {
					client_id: "gateway-at-resource".to_string(),
					method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
					..Default::default()
				}),
				..Default::default()
			}),
			..Default::default()
		},
		&mut Diagnostics::default(),
	)
	.unwrap_err();

	assert!(matches!(err, ProtoError::MissingRequiredField));
}

#[test]
fn workload_authorization_grant_registers_cel_expressions() {
	let auth: WorkloadAuthorizationGrantAuth = serde_json::from_value(json!({
		"workloadIdentityProvider": {
			"host": "https://wip.example/token",
			"additionalParams": {"tenant": "jwt.tenant_id"}
		},
		"authorizationServer": {
			"host": "https://as.example/token",
			"additionalParams": {"workload": "jwt.sub"}
		},
		"audience": "https://as.example",
		"subjectToken": {"source": {"expression": "request.headers['x-workload-token']"}}
	}))
	.unwrap();
	auth.validate_load().unwrap();

	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::WorkloadAuthorizationGrant(Box::new(auth)),
	);
	// The subject token source and each endpoint's additionalParams.
	assert_eq!(backend_auth.cel_expressions().count(), 3);
}

#[rstest]
#[case::missing_token_type(
	json!({
		"access_token": "upstream-token",
		"issued_token_type": TOKEN_TYPE_ACCESS,
		"expires_in": 3600,
	}),
	"missing token_type"
)]
#[case::empty_access_token(
	json!({
		"access_token": "",
		"token_type": "Bearer",
		"issued_token_type": TOKEN_TYPE_ACCESS,
		"expires_in": 3600,
	}),
	"empty access_token"
)]
#[tokio::test]
async fn rejects_invalid_token_response(
	#[case] response_body: serde_json::Value,
	#[case] expected: &str,
) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(response_body)).await;
	let a = auth(endpoint(&mock));

	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains(expected), "got: {err}");
	assert_eq!(
		err
			.into_proxy_error()
			.into_response_with_grpc(false)
			.status(),
		::http::StatusCode::BAD_GATEWAY
	);
}

#[rstest]
#[case::issued_type_mismatch(
	OAuthGrantType::TokenExchange,
	Some(TOKEN_TYPE_JWT),
	TOKEN_TYPE_ACCESS,
	"expected"
)]
#[case::explicit_access_mismatch(
	OAuthGrantType::TokenExchange,
	Some(TOKEN_TYPE_ACCESS),
	TOKEN_TYPE_JWT,
	"expected"
)]
#[tokio::test]
async fn rejects_mismatched_issued_token_type(
	#[case] grant_type: OAuthGrantType,
	#[case] requested_token_type: Option<&str>,
	#[case] issued_token_type: &str,
	#[case] expected_err: &str,
) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "t",
		"token_type": "Bearer",
		"issued_token_type": issued_token_type,
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		grant_type,
		requested_token_type: requested_token_type.map(token_type_from_urn),
		..base_auth(endpoint(&mock))
	};

	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains(expected_err), "got: {err}");
}

#[tokio::test]
async fn unset_requested_token_type_accepts_any_issued_type() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "t",
		"token_type": "Bearer",
		"issued_token_type": TOKEN_TYPE_JWT,
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		grant_type: OAuthGrantType::TokenExchange,
		requested_token_type: None,
		..base_auth(endpoint(&mock))
	};

	let token = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("unset requested_token_type should not validate issued_token_type");
	assert_eq!(token.expose_secret(), "t");

	let pairs = sent_form_params(&mock).await;
	assert!(
		!pairs.contains_key("requested_token_type"),
		"requested_token_type must be omitted when unset"
	);
}

#[tokio::test]
async fn unset_requested_token_type_accepts_response_without_issued_token_type() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "t",
		"token_type": "Bearer",
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		grant_type: OAuthGrantType::TokenExchange,
		requested_token_type: None,
		..base_auth(endpoint(&mock))
	};

	let token = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("unset requested_token_type should accept a missing issued_token_type");
	assert_eq!(token.expose_secret(), "t");
}

#[tokio::test]
async fn jwt_bearer_ignores_unexpected_issued_token_type() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "t",
		"token_type": "Bearer",
		"issued_token_type": "urn:ietf:params:oauth:token-type:saml2",
	})))
	.await;
	let a = OAuthTokenExchangeAuth {
		grant_type: OAuthGrantType::JwtBearer,
		..base_auth(endpoint(&mock))
	};

	let token = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.expect("jwt-bearer response should not validate unneeded issued_token_type");
	assert_eq!(token.expose_secret(), "t");
}

#[rstest]
#[case(400, ::http::StatusCode::BAD_REQUEST)]
#[case(401, ::http::StatusCode::INTERNAL_SERVER_ERROR)]
#[case(403, ::http::StatusCode::INTERNAL_SERVER_ERROR)]
#[case(503, ::http::StatusCode::BAD_GATEWAY)]
#[tokio::test]
async fn maps_token_endpoint_status_to_proxy_status(
	#[case] status: u16,
	#[case] expected_proxy_status: ::http::StatusCode,
) {
	let response = ResponseTemplate::new(status)
		.set_body_string(r#"{"error":"invalid_grant","error_description":"provider diagnostic"}"#);
	let mock = mock_token_endpoint(response).await;
	let a = auth(endpoint(&mock));

	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	if status != 400 {
		let msg = err.to_string();
		assert!(msg.contains(&format!("token endpoint returned status {status}")));
		assert!(!msg.contains("invalid_grant"), "got: {msg}");
		assert!(!msg.contains("provider diagnostic"), "got: {msg}");
	}
	assert_eq!(
		err
			.into_proxy_error()
			.into_response_with_grpc(false)
			.status(),
		expected_proxy_status
	);
}

#[tokio::test]
async fn invalid_token_endpoint_backend_is_local_failure() {
	let a = auth(Arc::new(SimpleBackendReference::Invalid));
	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	let FetchError::Backend(BackendAuthError::Local(source)) = &err else {
		panic!("expected local failure, got: {err:?}");
	};
	assert!(source.downcast_ref::<ProxyError>().is_some());

	assert_eq!(
		err
			.into_proxy_error()
			.into_response_with_grpc(false)
			.status(),
		::http::StatusCode::INTERNAL_SERVER_ERROR
	);
}

#[tokio::test]
async fn appends_additional_params() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = auth(endpoint(&mock));
	let req = ExchangeRequest {
		subject_token: "subj".to_string().into(),
		subject_token_type: OAuthTokenType::AccessToken,
		actor: None,
		extra_params: vec![
			("vendor_id".into(), "v1".into()),
			("org".into(), "o2".into()),
		],
		grant_redemption_params: vec![],
		cache_context: vec![],
	};

	fetch_token(&policy_client(), &a, req).await.unwrap();

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["vendor_id"], "v1");
	assert_eq!(pairs["org"], "o2");
}

#[test]
fn evaluates_additional_params() {
	let (expr, err) = cel::Expression::new_permissive("\"static-value\"".to_string());
	assert!(err.is_none(), "{err:?}");
	let a = OAuthTokenExchangeAuth {
		additional_params: BTreeMap::from([("p".to_string(), Arc::new(expr))]),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	};
	let req = ::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://example/")
		.body(Body::empty())
		.unwrap();

	let params = a.evaluate_additional_params(&req).unwrap();
	assert_eq!(params, vec![("p".to_string(), "static-value".to_string())]);
}

#[test]
fn rejects_reserved_additional_param() {
	let proto = proto::OAuthTokenExchange {
		additional_params: std::collections::HashMap::from([(
			"client_assertion".to_string(),
			"x".to_string(),
		)]),
		..Default::default()
	};
	let err = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap_err();
	assert!(
		matches!(err, ProtoError::Generic(ref m) if m.contains("reserved")),
		"got: {err:?}"
	);
}

#[test]
fn invalid_cel_additional_param_parses_permissively() {
	let proto = proto::OAuthTokenExchange {
		additional_params: HashMap::from([("p".to_string(), "((".to_string())]),
		..Default::default()
	};
	// Like the rest of the xDS path, a bad CEL expression is parsed permissively:
	// conversion succeeds and the expression fails when evaluated at request time
	// instead of rejecting the whole config push.
	let auth = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap();
	assert!(
		auth
			.evaluate_additional_params(&incoming_request())
			.is_err()
	);
}

fn assert_load_err(auth: OAuthTokenExchangeAuth, expected: &str) {
	let err = auth
		.validate_load()
		.expect_err("invalid local config should fail validation");
	assert!(
		err.contains(expected),
		"expected error containing {expected:?}, got {err:?}"
	);
}

#[rstest]
#[case::token_endpoint_path(
	OAuthTokenExchangeAuth {
		path: "token".into(),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"must start with /"
)]
#[case::jwt_bearer_actor_token(
	OAuthTokenExchangeAuth {
		grant_type: OAuthGrantType::JwtBearer,
		actor_token: Some(ActorTokenSpec {
			source: ActorTokenSource::Request(AuthorizationLocation::default()),
			token_type: OAuthTokenType::default(),
			enforce_may_act: false,
		}),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"actor_token"
)]
#[case::enforce_may_act_non_jwt_actor_token(
	OAuthTokenExchangeAuth {
		actor_token: Some(ActorTokenSpec {
			source: ActorTokenSource::Request(AuthorizationLocation::Header {
				name: ::http::HeaderName::from_static("x-actor-token"),
				prefix: None,
			}),
			token_type: OAuthTokenType::AccessToken,
			enforce_may_act: true,
		}),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"requires actor_token.token_type"
)]
#[case::basic_without_secret(
	OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretBasic {
				client_secret: "".into(),
			},
		}),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"client_secret"
)]
#[case::empty_client_id(
	OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: String::new(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: Some("secret".into()),
			},
		}),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"client_id"
)]
#[case::empty_client_secret(
	OAuthTokenExchangeAuth {
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: Some("".into()),
			},
		}),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"client_secret"
)]
#[case::reserved_additional_param(
	OAuthTokenExchangeAuth {
		additional_params: BTreeMap::from([(
			"scope".into(),
			Arc::new(cel::Expression::new_strict(r#""read""#).unwrap()),
		)]),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"reserved"
)]
#[case::plain_oauth_id_jag(
	OAuthTokenExchangeAuth {
		requested_token_type: Some(OAuthTokenType::IdJag),
		audiences: vec!["https://resource-as.example".into()],
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"backendAuth.crossAppAccess"
)]
#[case::plain_oauth_wag(
	OAuthTokenExchangeAuth {
		requested_token_type: Some(OAuthTokenType::Wag),
		audiences: vec!["https://as.example".into()],
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"backendAuth.workloadAuthorizationGrant"
)]
#[case::expression_output_location(
	OAuthTokenExchangeAuth {
		authorization_location: AuthorizationLocation::Expression(Arc::new(cel::Expression::new_strict(r#""token""#).unwrap())),
		..base_auth(Arc::new(SimpleBackendReference::Invalid))
	},
	"credential extraction"
)]
#[test]
fn validate_load_rejects_invalid_local_config(
	#[case] auth: OAuthTokenExchangeAuth,
	#[case] expected: &str,
) {
	assert_load_err(auth, expected);
}

#[test]
fn accepts_supported_requested_token_types_from_proto() {
	for token_type in [TOKEN_TYPE_ACCESS, TOKEN_TYPE_JWT, TOKEN_TYPE_ID] {
		let auth = OAuthTokenExchangeAuth::from_proto(
			proto::OAuthTokenExchange {
				requested_token_type: Some(token_type.to_string()),
				..Default::default()
			},
			&mut Diagnostics::default(),
		)
		.unwrap();
		assert_eq!(
			auth.requested_token_type,
			Some(token_type_from_urn(token_type))
		);
	}
}

#[test]
fn private_key_jwt_client_auth_from_proto() {
	let auth = OAuthClientAuth::try_from(proto::OAuthClientAuth {
		client_id: "gateway-client".to_string(),
		method: proto::o_auth_client_auth::Method::PrivateKeyJwt as i32,
		private_key_jwt: Some(proto::o_auth_client_auth::PrivateKeyJwt {
			signing_key: TEST_EC_PRIVATE_KEY_PEM.to_string(),
			certificate: TEST_EC_CERT_PEM.to_string(),
			certificate_header: proto::o_auth_client_auth::private_key_jwt::CertificateHeader::X5c as i32,
			alg: proto::JwtSigningAlg::Es256 as i32,
			kid: Some("kid-1".to_string()),
			assertion_audience: "https://issuer.example/token".to_string(),
		}),
		..Default::default()
	})
	.unwrap();

	assert_eq!(auth.client_id, "gateway-client");
	match auth.method {
		OAuthClientAuthMethod::PrivateKeyJwt(private_key) => {
			let serialized = serde_json::to_value(private_key).unwrap();
			assert_eq!(serialized["alg"].as_str(), Some("ES256"));
			assert_eq!(serialized["kid"].as_str(), Some("kid-1"));
			assert_eq!(serialized["x5c"], json!([TEST_EC_CERT_DER_BASE64]));
			assert_eq!(
				serialized["assertionAudience"].as_str(),
				Some("https://issuer.example/token")
			);
		},
		other => panic!("expected privateKeyJwt client auth, got {other:?}"),
	}
}

#[test]
fn private_key_jwt_serialization_omits_unset_optional_headers() {
	let private_key = PrivateKeyJwt::try_from(RawPrivateKeyJwt {
		signing_key: SecretString::from(TEST_EC_PRIVATE_KEY_PEM),
		certificate: None,
		certificate_header: None,
		alg: JwtSigningAlg::Es256,
		kid: None,
		assertion_audience: Some("https://issuer.example/token".into()),
	})
	.unwrap();

	let serialized = serde_json::to_value(private_key).unwrap();
	assert!(serialized.get("kid").is_none());
	assert!(serialized.get("x5c").is_none());
	assert!(serialized.get("x5t#S256").is_none());
}

#[rstest]
#[case::unsupported_requested_token_type(
	proto::OAuthTokenExchange {
		requested_token_type: Some("urn:ietf:params:oauth:token-type:saml2".to_string()),
		..Default::default()
	},
	"unsupported requested_token_type"
)]
#[case::id_jag_unsupported_over_xds(
	proto::OAuthTokenExchange {
		requested_token_type: Some(TOKEN_TYPE_ID_JAG.to_string()),
		..Default::default()
	},
	"only supported by backendAuth.crossAppAccess"
)]
#[case::wag_unsupported_over_xds(
	proto::OAuthTokenExchange {
		requested_token_type: Some(TOKEN_TYPE_WAG.to_string()),
		..Default::default()
	},
	"only supported by backendAuth.workloadAuthorizationGrant"
)]
#[case::invalid_subject_token_type(
	proto::OAuthTokenExchange {
		subject_token: Some(proto::o_auth_token_exchange::TokenSpec {
			token_type: "not a uri".to_string(),
			..Default::default()
		}),
		..Default::default()
	},
	"unsupported subject_token.token_type"
)]
#[case::non_slash_token_endpoint_path(
	proto::OAuthTokenExchange {
		token_endpoint_path: Some("noslash".to_string()),
		..Default::default()
	},
	"must start with /"
)]
#[case::empty_client_id(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: String::new(),
			client_secret: Some("s".to_string()),
			method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
			..Default::default()
		}),
		..Default::default()
	},
	"client_id"
)]
#[case::empty_client_secret(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: "gateway-client".to_string(),
			client_secret: Some(String::new()),
			method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
			..Default::default()
		}),
		..Default::default()
	},
	"client_secret"
)]
#[case::private_key_jwt_missing_settings(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: "gateway-client".to_string(),
			method: proto::o_auth_client_auth::Method::PrivateKeyJwt as i32,
			..Default::default()
		}),
		..Default::default()
	},
	"private_key_jwt settings are required"
)]
#[case::private_key_jwt_with_client_secret(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: "gateway-client".to_string(),
			client_secret: Some("secret".to_string()),
			method: proto::o_auth_client_auth::Method::PrivateKeyJwt as i32,
			private_key_jwt: Some(proto::o_auth_client_auth::PrivateKeyJwt {
				signing_key: TEST_EC_PRIVATE_KEY_PEM.to_string(),
				alg: proto::JwtSigningAlg::Es256 as i32,
				assertion_audience: "https://issuer.example/token".to_string(),
				..Default::default()
			}),
		}),
		..Default::default()
	},
	"must not set client_secret"
)]
#[case::private_key_jwt_settings_with_secret_method(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: "gateway-client".to_string(),
			client_secret: Some("secret".to_string()),
			method: proto::o_auth_client_auth::Method::ClientSecretPost as i32,
			private_key_jwt: Some(proto::o_auth_client_auth::PrivateKeyJwt {
				signing_key: TEST_EC_PRIVATE_KEY_PEM.to_string(),
				alg: proto::JwtSigningAlg::Es256 as i32,
				assertion_audience: "https://issuer.example/token".to_string(),
				..Default::default()
			}),
		}),
		..Default::default()
	},
	"requires the PRIVATE_KEY_JWT method"
)]
#[case::private_key_jwt_certificate_without_header(
	proto::OAuthTokenExchange {
		client_auth: Some(proto::OAuthClientAuth {
			client_id: "gateway-client".to_string(),
			method: proto::o_auth_client_auth::Method::PrivateKeyJwt as i32,
			private_key_jwt: Some(proto::o_auth_client_auth::PrivateKeyJwt {
				signing_key: TEST_EC_PRIVATE_KEY_PEM.to_string(),
				certificate: TEST_EC_CERT_PEM.to_string(),
				alg: proto::JwtSigningAlg::Es256 as i32,
				assertion_audience: "https://issuer.example/token".to_string(),
				..Default::default()
			}),
			..Default::default()
		}),
		..Default::default()
	},
	"certificate_header is required when certificate is set"
)]
#[case::jwt_bearer_actor_token(
	proto::OAuthTokenExchange {
		grant_type: proto::o_auth_token_exchange::GrantType::JwtBearer as i32,
		actor_token: Some(proto::o_auth_token_exchange::ActorToken::default()),
		..Default::default()
	},
	"actor_token"
)]
#[case::actor_token_without_source(
	proto::OAuthTokenExchange {
		actor_token: Some(proto::o_auth_token_exchange::ActorToken::default()),
		..Default::default()
	},
	"actor_token.source"
)]
#[case::enforce_may_act_non_jwt_actor_token(
	proto::OAuthTokenExchange {
		actor_token: Some(proto::o_auth_token_exchange::ActorToken {
			source: Some(proto::AuthorizationLocation {
				kind: Some(proto::authorization_location::Kind::Header(
					proto::authorization_location::Header {
						name: "x-actor-token".to_string(),
						prefix: None,
					},
				)),
			}),
			token_type: TOKEN_TYPE_ACCESS.to_string(),
			enforce_may_act: true,
			token: None,
		}),
		..Default::default()
	},
	"requires actor_token.token_type"
)]
#[case::expression_output_location(
	proto::OAuthTokenExchange {
		authorization_location: Some(proto::AuthorizationLocation {
			kind: Some(proto::authorization_location::Kind::Expression(
				"foo".to_string(),
			)),
		}),
		..Default::default()
	},
	"credential extraction"
)]
#[test]
fn rejects_invalid_proto_config(#[case] proto: proto::OAuthTokenExchange, #[case] expected: &str) {
	assert_proto_err_contains(proto, expected);
}

#[test]
fn disabled_cache_from_proto_disables_storage() {
	let cfg = token_cache_config_from_proto(Some(proto::o_auth_token_exchange::TokenCache {
		in_memory: Some(proto::o_auth_token_exchange::token_cache::InMemory {
			max_entries: Some(0),
			default_ttl: None,
		}),
	}))
	.unwrap();

	assert!(cfg.into_cache().is_none());

	let auth = OAuthTokenExchangeAuth::from_proto(
		proto::OAuthTokenExchange {
			cache: Some(proto::o_auth_token_exchange::TokenCache {
				in_memory: Some(proto::o_auth_token_exchange::token_cache::InMemory {
					max_entries: Some(0),
					default_ttl: None,
				}),
			}),
			..Default::default()
		},
		&mut Diagnostics::default(),
	)
	.unwrap();

	assert!(auth.cache.is_none());
}

#[test]
fn cache_from_proto_defaults_to_in_memory_cache() {
	let cfg = token_cache_config_from_proto(None).unwrap();

	assert_eq!(cfg.max_entries, None);
	assert_eq!(cfg.default_ttl, None);
}

#[test]
fn in_memory_cache_from_proto_uses_default_ttl_and_capacity_defaults() {
	let cfg = token_cache_config_from_proto(Some(proto::o_auth_token_exchange::TokenCache {
		in_memory: Some(proto::o_auth_token_exchange::token_cache::InMemory {
			max_entries: None,
			default_ttl: Some(prost_types::Duration {
				seconds: 42,
				nanos: 0,
			}),
		}),
	}))
	.unwrap();

	assert_eq!(cfg.max_entries, None);
	assert_eq!(cfg.default_ttl, Some(Duration::from_secs(42)));
}

#[test]
fn in_memory_cache_from_proto_uses_default_ttl_for_negative_default_ttl() {
	let cfg = token_cache_config_from_proto(Some(proto::o_auth_token_exchange::TokenCache {
		in_memory: Some(proto::o_auth_token_exchange::token_cache::InMemory {
			max_entries: None,
			default_ttl: Some(prost_types::Duration {
				seconds: -1,
				nanos: 0,
			}),
		}),
	}))
	.unwrap();

	assert_eq!(cfg.default_ttl, None);
}

#[test]
fn in_memory_cache_from_proto_accepts_large_default_ttl() {
	let cfg = token_cache_config_from_proto(Some(proto::o_auth_token_exchange::TokenCache {
		in_memory: Some(proto::o_auth_token_exchange::token_cache::InMemory {
			max_entries: None,
			default_ttl: Some(prost_types::Duration {
				seconds: i64::MAX,
				nanos: 999_999_999,
			}),
		}),
	}))
	.unwrap();

	assert_eq!(
		cfg.default_ttl,
		Some(Duration::from_secs(i64::MAX as u64) + Duration::from_nanos(999_999_999))
	);
}

#[rstest]
#[case(TOKEN_TYPE_ACCESS, true)]
#[case(TOKEN_TYPE_JWT, true)]
#[case(TOKEN_TYPE_ID, true)]
#[case("urn:ietf:params:oauth:token-type:saml2", true)]
#[case("urn:company:domain:human", true)]
#[case("not a uri", false)]
#[case("https://tokens.example/custom#fragment", false)]
fn oauth_token_type_from_urn_cases(#[case] token_type: &str, #[case] expected: bool) {
	assert_eq!(OAuthTokenType::from_urn(token_type).is_some(), expected);
}

#[tokio::test]
async fn sends_actor_token() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = auth(endpoint(&mock));
	let req = ExchangeRequest {
		subject_token: "subj".to_string().into(),
		subject_token_type: OAuthTokenType::AccessToken,
		actor: Some(("actor-tok".to_string().into(), OAuthTokenType::Jwt)),
		extra_params: vec![],
		grant_redemption_params: vec![],
		cache_context: vec![],
	};

	fetch_token(&policy_client(), &a, req).await.unwrap();

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["actor_token"], "actor-tok");
	assert_eq!(pairs["actor_token_type"], TOKEN_TYPE_JWT);
}

fn actor_token_with_header(enforce_may_act: bool) -> ActorTokenSpec {
	ActorTokenSpec {
		source: ActorTokenSource::Request(AuthorizationLocation::Header {
			name: ::http::HeaderName::from_static("x-actor-token"),
			prefix: None,
		}),
		token_type: OAuthTokenType::Jwt,
		enforce_may_act,
	}
}

#[test]
fn actor_token_does_not_fallback_to_subject_claims() {
	let subject = "subject-token";
	let mut req = incoming_request();
	req
		.extensions_mut()
		.insert(claims_with_may_act(subject, json!({"sub": "actor-a"})));

	let err = actor_token_from_request(&actor_token_with_header(false), &req, subject).unwrap_err();
	assert!(matches!(err, ProxyError::InvalidRequest));
}

fn request_with_actor_header(subject: &str, actor: &str) -> crate::http::Request {
	::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, format!("Bearer {subject}"))
		.header("x-actor-token", actor)
		.body(Body::empty())
		.unwrap()
}

fn backend_auth_requiring_may_act(mock: &MockServer) -> crate::http::auth::BackendAuth {
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_with_header(true)),
		..auth(endpoint(mock))
	};
	crate::http::auth::BackendAuth::new(crate::http::auth::BackendAuthKind::OAuthTokenExchange(
		Box::new(a),
	))
}

#[test]
fn actor_token_authorization_from_proto() {
	let proto = proto::OAuthTokenExchange {
		actor_token: Some(proto::o_auth_token_exchange::ActorToken {
			source: Some(proto::AuthorizationLocation {
				kind: Some(proto::authorization_location::Kind::Header(
					proto::authorization_location::Header {
						name: "x-actor-token".to_string(),
						prefix: None,
					},
				)),
			}),
			enforce_may_act: true,
			token_type: TOKEN_TYPE_JWT.to_string(),
			token: None,
		}),
		..Default::default()
	};
	let auth = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap();
	assert!(auth.actor_token.unwrap().enforce_may_act);
}

fn inline_actor_token_proto(token: &str, enforce_may_act: bool) -> proto::OAuthTokenExchange {
	proto::OAuthTokenExchange {
		actor_token: Some(proto::o_auth_token_exchange::ActorToken {
			token: Some(token.to_string()),
			token_type: TOKEN_TYPE_JWT.to_string(),
			enforce_may_act,
			..Default::default()
		}),
		..Default::default()
	}
}

#[test]
fn inline_actor_token_from_proto() {
	let auth = OAuthTokenExchangeAuth::from_proto(
		inline_actor_token_proto(" actor-jwt\n", false),
		&mut Diagnostics::default(),
	)
	.unwrap();
	let spec = auth.actor_token.unwrap();
	let ActorTokenSource::Inline { token } = &spec.source else {
		panic!("expected an inline actor token source");
	};
	assert_eq!(token.expose_secret(), "actor-jwt");
	assert_eq!(spec.token_type, OAuthTokenType::Jwt);
}

#[rstest]
#[case::empty(
	inline_actor_token_proto("  ", false),
	"actor_token.token must not be empty"
)]
#[case::source_and_token(
	proto::OAuthTokenExchange {
		actor_token: Some(proto::o_auth_token_exchange::ActorToken {
			source: Some(proto::AuthorizationLocation {
				kind: Some(proto::authorization_location::Kind::Header(
					proto::authorization_location::Header {
						name: "x-actor-token".to_string(),
						prefix: None,
					},
				)),
			}),
			token: Some("actor-jwt".to_string()),
			..Default::default()
		}),
		..Default::default()
	},
	"mutually exclusive"
)]
#[case::jwt_bearer(
	proto::OAuthTokenExchange {
		grant_type: proto::o_auth_token_exchange::GrantType::JwtBearer as i32,
		..inline_actor_token_proto("actor-jwt", false)
	},
	"actor_token"
)]
fn rejects_invalid_inline_actor_token_from_proto(
	#[case] proto: proto::OAuthTokenExchange,
	#[case] expected: &str,
) {
	assert_proto_err_contains(proto, expected);
}

#[test]
fn inline_actor_token_is_redacted_when_serialized() {
	const SECRET: &str = "inline-actor-secret";
	let auth = OAuthTokenExchangeAuth::from_proto(
		inline_actor_token_proto(SECRET, false),
		&mut Diagnostics::default(),
	)
	.unwrap();
	let spec = auth.actor_token.unwrap();
	let dumped = serde_json::to_value(&spec).unwrap();
	assert_eq!(dumped["source"], json!({"token": "<redacted>"}));
	assert!(!dumped.to_string().contains(SECRET));
	assert!(!format!("{spec:?}").contains(SECRET));
}

fn backend_auth_from_proto(
	mock: &MockServer,
	proto: proto::OAuthTokenExchange,
) -> crate::http::auth::BackendAuth {
	// Only the actor token comes from the proto; the endpoint points at the mock.
	let actor_token = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default())
		.unwrap()
		.actor_token;
	let a = OAuthTokenExchangeAuth {
		actor_token,
		..auth(endpoint(mock))
	};
	crate::http::auth::BackendAuth::new(crate::http::auth::BackendAuthKind::OAuthTokenExchange(
		Box::new(a),
	))
}

#[tokio::test]
async fn dispatch_sends_inline_actor_token_and_leaves_request_untouched() {
	let actor = jwt_with_claims(&json!({"sub": "spiffe://example.org/gateway"}));
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = backend_auth_from_proto(&mock, inline_actor_token_proto(&actor, true));
	let subject = jwt_with_claims(&json!({"may_act": {"sub": "spiffe://example.org/gateway"}}));
	let mut req = request_with_actor_header(&subject, "unrelated-header-value");

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["actor_token"], actor);
	assert_eq!(pairs["actor_token_type"], TOKEN_TYPE_JWT);
	assert_eq!(
		req.headers().get("x-actor-token").unwrap(),
		"unrelated-header-value"
	);
}

#[tokio::test]
async fn inline_actor_token_not_allowed_by_may_act_is_refused_before_the_token_endpoint() {
	let actor = jwt_with_claims(&json!({"sub": "spiffe://example.org/gateway"}));
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = backend_auth_from_proto(&mock, inline_actor_token_proto(&actor, true));
	let subject = jwt_with_claims(&json!({"may_act": {"sub": "spiffe://example.org/other"}}));
	let mut req = request_with_actor_header(&subject, "unrelated-header-value");

	let err = crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::AuthorizationFailed),
		"got: {err:?}"
	);
	assert!(mock.received_requests().await.unwrap().is_empty());
}

#[rstest]
#[case::exact_match(json!({"sub": "actor-a"}), "actor-a", true)]
#[case::actor_in_allowed_list(json!({"sub": ["actor-a", "actor-b"]}), "actor-b", true)]
#[case::actor_not_allowed(json!({"sub": "actor-a"}), "actor-b", false)]
#[case::non_object_may_act_claim(json!("actor-a"), "actor-a", false)]
#[tokio::test]
async fn enforce_may_act_checks_validated_subject_claims(
	#[case] may_act: serde_json::Value,
	#[case] actor_sub: &str,
	#[case] expect_authorized: bool,
) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = backend_auth_requiring_may_act(&mock);

	let subject = jwt_with_claims(&json!({"sub": "subject-a"}));
	let actor = jwt_with_claims(&json!({"sub": actor_sub}));
	let mut req = request_with_actor_header(&subject, &actor);
	req
		.extensions_mut()
		.insert(claims_with_may_act(&subject, may_act));

	let result =
		crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req).await;
	if expect_authorized {
		result.unwrap();
	} else {
		assert!(matches!(
			result.unwrap_err(),
			ProxyError::AuthorizationFailed
		));
		assert!(mock.received_requests().await.unwrap().is_empty());
	}
}

#[tokio::test]
async fn enforce_may_act_ignores_validated_claims_for_a_different_subject_token() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = backend_auth_requiring_may_act(&mock);

	let subject = jwt_with_claims(&json!({"may_act": {"sub": "actor-a"}}));
	let actor = jwt_with_claims(&json!({"sub": "actor-b"}));
	let mut req = request_with_actor_header(&subject, &actor);
	req.extensions_mut().insert(claims_with_may_act(
		"some-other-subject",
		json!({"sub": "actor-b"}),
	));

	let err = crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap_err();
	assert!(matches!(err, ProxyError::AuthorizationFailed));
	assert!(mock.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn enforce_may_act_falls_back_to_unvalidated_subject_token_without_jwt_policy() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = backend_auth_requiring_may_act(&mock);

	let subject = jwt_with_claims(&json!({"may_act": {"sub": "actor-a"}}));
	let mut req = request_with_actor_header(&subject, &jwt_with_claims(&json!({"sub": "actor-a"})));

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();
}

fn actor_token_from_file(path: &std::path::Path, enforce_may_act: bool) -> ActorTokenSpec {
	serde_json::from_value(json!({
		"source": {"file": path},
		"tokenType": TOKEN_TYPE_JWT,
		"enforceMayAct": enforce_may_act,
	}))
	.unwrap()
}

fn actor_token_file_spec(path: &std::path::Path, max_age: Duration) -> ActorTokenSpec {
	ActorTokenSpec {
		source: ActorTokenSource::File(ActorTokenFile::with_max_age(path.to_path_buf(), max_age)),
		token_type: OAuthTokenType::Jwt,
		enforce_may_act: false,
	}
}

fn actor_file(spec: &ActorTokenSpec) -> &ActorTokenFile {
	match &spec.source {
		ActorTokenSource::File(file) => file,
		_ => panic!("expected a file actor token source"),
	}
}

fn rotate_file(path: &std::path::Path, contents: &[u8]) {
	let staged = path.with_extension("staged");
	std::fs::write(&staged, contents).unwrap();
	std::fs::rename(&staged, path).unwrap();
}

async fn current_token(file: &ActorTokenFile) -> String {
	file.token().await.unwrap().expose_secret().to_string()
}

#[tokio::test]
async fn actor_token_file_source_is_read_and_trimmed() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "actor-svid\n").unwrap();

	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, false)),
		..auth(Arc::new(SimpleBackendReference::Invalid))
	};
	let exchange = a.exchange_request(&mut incoming_request()).await.unwrap();
	let (token, token_type) = exchange.actor.unwrap();
	assert_eq!(token.expose_secret(), "actor-svid");
	assert_eq!(token_type, OAuthTokenType::Jwt);
}

#[test]
fn actor_token_file_is_not_read_when_the_config_is_parsed() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("not-written-yet.jwt");

	let spec = actor_token_from_file(&path, false);
	assert_eq!(actor_file(&spec).path(), path);
}

#[rstest]
#[case::missing(None, "No such file")]
#[case::empty(Some(&b""[..]), "is empty")]
#[case::whitespace_only(Some(&b" \n"[..]), "is empty")]
#[case::not_utf8(Some(&b"secret-part\xff\n"[..]), "not valid UTF-8")]
#[tokio::test]
async fn actor_token_file_read_errors_name_the_file_and_never_its_contents(
	#[case] contents: Option<&[u8]>,
	#[case] expected: &str,
) {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	if let Some(contents) = contents {
		std::fs::write(&path, contents).unwrap();
	}

	let err = format!(
		"{:#}",
		actor_token_file::read_token(&path, &Default::default()).unwrap_err()
	);
	assert!(err.contains(expected), "got: {err}");
	assert!(err.contains(&path.display().to_string()), "got: {err}");
	assert!(!err.contains("secret-part"), "got: {err}");

	let err = actor_file(&actor_token_file_spec(&path, Duration::ZERO))
		.token()
		.await
		.unwrap_err();
	assert!(
		err.to_string().contains(&path.display().to_string()),
		"got: {err}"
	);
}

#[tokio::test]
async fn actor_token_file_is_reused_until_it_is_older_than_max_age() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "first-svid").unwrap();
	let spec = actor_token_file_spec(&path, Duration::from_secs(3600));
	let file = actor_file(&spec);

	assert_eq!(current_token(file).await, "first-svid");
	rotate_file(&path, b"second-svid");
	assert_eq!(current_token(file).await, "first-svid");
	assert_eq!(current_token(&file.clone()).await, "first-svid");
}

#[tokio::test]
async fn actor_token_file_picks_up_a_rotated_file() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "first-svid\n").unwrap();
	let spec = actor_token_file_spec(&path, Duration::ZERO);
	let file = actor_file(&spec);

	assert_eq!(current_token(file).await, "first-svid");
	rotate_file(&path, b"second-svid\n");
	assert_eq!(current_token(file).await, "second-svid");
	std::fs::write(&path, "third-svid\n").unwrap();
	assert_eq!(current_token(file).await, "third-svid");
}

#[tokio::test]
async fn actor_token_file_keeps_the_last_good_token_when_a_refresh_fails() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "good-svid\n").unwrap();
	let spec = actor_token_file_spec(&path, Duration::ZERO);
	let file = actor_file(&spec);
	assert_eq!(current_token(file).await, "good-svid");

	rotate_file(&path, b"");
	assert_eq!(current_token(file).await, "good-svid");
	rotate_file(&path, b"\xff\xfe");
	assert_eq!(current_token(file).await, "good-svid");
	std::fs::remove_file(&path).unwrap();
	assert_eq!(current_token(file).await, "good-svid");

	rotate_file(&path, b"next-svid\n");
	assert_eq!(current_token(file).await, "next-svid");
}

#[tokio::test]
async fn actor_token_file_source_shows_the_path_and_never_the_token() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "actor-svid").unwrap();
	let spec = actor_token_from_file(&path, false);
	assert_eq!(current_token(actor_file(&spec)).await, "actor-svid");

	let serialized = serde_json::to_value(&spec).unwrap();
	assert_eq!(serialized["source"], json!({"file": path}));
	assert!(!serialized.to_string().contains("actor-svid"));
	let debug = format!("{spec:?}");
	assert!(debug.contains(&path.display().to_string()), "got: {debug}");
	assert!(!debug.contains("actor-svid"), "got: {debug}");
}

#[cfg(unix)]
#[rstest]
#[case::proc("/proc/self/environ")]
#[case::dev("/dev/zero")]
#[tokio::test]
async fn actor_token_file_refuses_builtin_denied_targets_at_read_time(#[case] target: &str) {
	if !std::path::Path::new(target).exists() {
		// /proc only exists on Linux; the case has nothing to check elsewhere.
		return;
	}
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(&path, "good-svid\n").unwrap();
	let spec = actor_token_file_spec(&path, Duration::ZERO);
	let file = actor_file(&spec);
	assert_eq!(current_token(file).await, "good-svid");

	let staged = path.with_extension("staged");
	std::os::unix::fs::symlink(target, &staged).unwrap();
	std::fs::rename(&staged, &path).unwrap();
	let err = format!(
		"{:#}",
		actor_token_file::read_token(&path, &Default::default()).unwrap_err()
	);
	assert!(err.contains("config.fileAccess"), "got: {err}");
	assert_eq!(current_token(file).await, "good-svid");
}

#[tokio::test]
async fn actor_token_file_read_checks_file_access() {
	let dir = tempfile::tempdir().unwrap();
	let denied = dir.path().join("denied");
	std::fs::create_dir(&denied).unwrap();
	let path = denied.join("svid.jwt");
	std::fs::write(&path, "denied-svid").unwrap();
	let file_access = crate::resource_manager::FileAccess {
		deny: vec![denied.clone()],
		..Default::default()
	};
	let err = format!(
		"{:#}",
		actor_token_file::read_token(&path, &file_access).unwrap_err()
	);
	assert!(err.contains("config.fileAccess"), "got: {err}");
	assert!(!err.contains("denied-svid"), "got: {err}");
}

#[tokio::test]
async fn actor_token_file_larger_than_the_cap_is_refused() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	let cap = actor_token_file::ACTOR_TOKEN_FILE_MAX_BYTES as usize;
	std::fs::write(&path, "a".repeat(cap)).unwrap();
	assert_eq!(
		actor_token_file::read_token(&path, &Default::default())
			.unwrap()
			.expose_secret()
			.len(),
		cap
	);

	std::fs::write(&path, "a".repeat(cap + 1)).unwrap();
	let err = format!(
		"{:#}",
		actor_token_file::read_token(&path, &Default::default()).unwrap_err()
	);
	assert!(err.contains("larger than"), "got: {err}");
	assert!(err.contains(&path.display().to_string()), "got: {err}");
}

#[cfg(unix)]
#[test]
fn actor_token_file_read_checks_the_file_it_opened() {
	let dir = tempfile::tempdir().unwrap();
	let denied = dir.path().join("denied");
	std::fs::create_dir(&denied).unwrap();
	let allowed_target = dir.path().join("allowed.txt");
	let denied_target = denied.join("dummy.txt");
	let fifo = dir.path().join("fifo");
	std::fs::write(&allowed_target, "ALLOWED-TOKEN\n").unwrap();
	std::fs::write(&denied_target, "DUMMY-DENIED-CONTENT\n").unwrap();
	assert!(
		std::process::Command::new("mkfifo")
			.arg(&fifo)
			.status()
			.unwrap()
			.success()
	);
	let path = dir.path().join("svid.jwt");
	std::os::unix::fs::symlink(&allowed_target, &path).unwrap();
	let file_access = crate::resource_manager::FileAccess {
		deny: vec![denied.clone()],
		..Default::default()
	};

	let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
	let flipper = {
		let stop = stop.clone();
		let path = path.clone();
		let staged = dir.path().join("svid.staged");
		let targets = [denied_target, fifo, allowed_target];
		std::thread::spawn(move || {
			for target in targets.iter().cycle() {
				if stop.load(std::sync::atomic::Ordering::Relaxed) {
					break;
				}
				std::os::unix::fs::symlink(target, &staged).unwrap();
				std::fs::rename(&staged, &path).unwrap();
			}
		})
	};
	let (done_tx, done_rx) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		let (mut accepted, mut refused) = (0, 0);
		let mut leaked = Vec::new();
		for _ in 0..5000 {
			match actor_token_file::read_token(&path, &file_access) {
				Ok(token) if token.expose_secret() == "ALLOWED-TOKEN" => accepted += 1,
				Ok(token) => leaked.push(token.expose_secret().to_string()),
				Err(_) => refused += 1,
			}
		}
		let _ = done_tx.send((accepted, refused, leaked));
	});
	let result = done_rx.recv_timeout(Duration::from_secs(60));
	stop.store(true, std::sync::atomic::Ordering::Relaxed);
	flipper.join().unwrap();
	let (accepted, refused, leaked) = result.expect("a read blocked on the swapped-in FIFO");
	assert!(
		leaked.is_empty(),
		"read a file that is not allowed: {leaked:?}"
	);
	assert!(
		accepted > 0 && refused > 0,
		"accepted {accepted}, refused {refused}"
	);
}

#[test]
fn actor_token_file_reads_at_most_once_per_max_age_under_contention() {
	const MAX_AGE: Duration = Duration::from_millis(20);
	let runtime = tokio::runtime::Builder::new_multi_thread()
		.worker_threads(4)
		.enable_all()
		.build()
		.unwrap();
	let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
	let file = {
		let reads = reads.clone();
		ActorTokenFile::with_reader(
			"/run/spiffe/svid.jwt".into(),
			MAX_AGE,
			Duration::from_secs(1),
			move |_| {
				reads.lock().unwrap().push(std::time::Instant::now());
				Ok(SecretString::from("svid"))
			},
		)
	};
	let deadline = std::time::Instant::now() + Duration::from_secs(2);
	let callers: Vec<_> = (0..32)
		.map(|_| {
			let file = file.clone();
			let handle = runtime.handle().clone();
			std::thread::spawn(move || {
				while std::time::Instant::now() < deadline {
					assert_eq!(
						handle.block_on(file.token()).unwrap().expose_secret(),
						"svid"
					);
				}
			})
		})
		.collect();
	for caller in callers {
		caller.join().unwrap();
	}
	let reads = reads.lock().unwrap();
	assert!(reads.len() > 1, "only {} reads", reads.len());
	let too_close: Vec<_> = reads
		.windows(2)
		.map(|pair| pair[1] - pair[0])
		.filter(|gap| *gap < MAX_AGE)
		.collect();
	assert!(
		too_close.is_empty(),
		"{} of {} reads started less than {MAX_AGE:?} after the previous one: {too_close:?}",
		too_close.len(),
		reads.len()
	);
}

#[rstest]
#[case::no_may_act(json!({"sub": "user"}))]
#[case::malformed_may_act(json!({"sub": "user", "may_act": "actor-a"}))]
#[case::empty_may_act(json!({"sub": "user", "may_act": {}}))]
#[tokio::test]
async fn subject_without_a_usable_may_act_is_refused_before_the_actor_token_file_is_read(
	#[case] claims: serde_json::Value,
) {
	let (read, _unblock) = StallingRead::new();
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(ActorTokenSpec {
			source: ActorTokenSource::File(read.file(Duration::ZERO, Duration::from_millis(200), None)),
			token_type: OAuthTokenType::Jwt,
			enforce_may_act: true,
		}),
		..auth(Arc::new(SimpleBackendReference::Invalid))
	};
	let mut req = ::http::Request::builder()
		.uri("http://upstream/")
		.header(
			::http::header::AUTHORIZATION,
			format!("Bearer {}", jwt_with_claims(&claims)),
		)
		.body(Body::empty())
		.unwrap();
	assert!(matches!(
		a.exchange_request(&mut req).await,
		Err(ProxyError::AuthorizationFailed)
	));
	assert_eq!(read.calls(), 0, "the actor token file must not be read");
}

struct StallingRead {
	calls: Arc<std::sync::atomic::AtomicUsize>,
	stall: Arc<std::sync::Mutex<Option<std::sync::mpsc::Receiver<String>>>>,
}

impl StallingRead {
	fn new() -> (Self, std::sync::mpsc::Sender<String>) {
		let (tx, rx) = std::sync::mpsc::channel();
		(
			Self {
				calls: Default::default(),
				stall: Arc::new(std::sync::Mutex::new(Some(rx))),
			},
			tx,
		)
	}

	fn file(&self, max_age: Duration, read_timeout: Duration, first: Option<&str>) -> ActorTokenFile {
		let calls = self.calls.clone();
		let stall = self.stall.clone();
		let first = first.map(str::to_string);
		ActorTokenFile::with_reader(
			"/run/spiffe/svid.jwt".into(),
			max_age,
			read_timeout,
			move |_| {
				let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
				if n == 0
					&& let Some(first) = &first
				{
					return Ok(SecretString::from(first.clone()));
				}
				let rx = stall
					.lock()
					.unwrap()
					.take()
					.expect("only one read may be in flight");
				let token = rx.recv().map_err(|e| anyhow::anyhow!("{e}"))?;
				*stall.lock().unwrap() = Some(rx);
				Ok(SecretString::from(token))
			},
		)
	}

	fn calls(&self) -> usize {
		self.calls.load(std::sync::atomic::Ordering::SeqCst)
	}
}

#[tokio::test]
async fn stalled_actor_token_file_refresh_serves_the_last_good_token() {
	let (read, unblock) = StallingRead::new();
	let file = read.file(
		Duration::ZERO,
		Duration::from_millis(200),
		Some("good-svid"),
	);
	assert_eq!(current_token(&file).await, "good-svid");

	let start = std::time::Instant::now();
	assert_eq!(current_token(&file).await, "good-svid");
	let starter = start.elapsed();
	assert!(
		starter >= Duration::from_millis(200) && starter < Duration::from_secs(2),
		"took {starter:?}"
	);

	let start = std::time::Instant::now();
	for _ in 0..10 {
		assert_eq!(current_token(&file).await, "good-svid");
	}
	assert!(
		start.elapsed() < Duration::from_millis(100),
		"requests waited behind a stalled read: {:?}",
		start.elapsed()
	);
	assert_eq!(read.calls(), 2, "only one stalled read may be in flight");

	unblock.send("next-svid".into()).unwrap();
	tokio::time::timeout(Duration::from_secs(5), async {
		while current_token(&file).await != "next-svid" {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await
	.expect("the token read after the stall should be used");
}

#[tokio::test]
async fn stalled_first_actor_token_file_read_fails_instead_of_hanging() {
	let (read, unblock) = StallingRead::new();
	let file = read.file(Duration::ZERO, Duration::from_millis(200), None);

	let start = std::time::Instant::now();
	let err = file.token().await.unwrap_err();
	assert!(err.to_string().contains("svid.jwt"), "got: {err}");
	assert!(
		start.elapsed() < Duration::from_secs(2),
		"took {:?}",
		start.elapsed()
	);
	unblock.send("first-svid".into()).unwrap();
}

#[test]
fn production_actor_token_files_share_a_reader_by_normalized_path() {
	let dir = tempfile::tempdir().unwrap();
	let base = dir.path().join("svid.jwt");
	let a = ActorTokenFile::new(base.clone());
	let dotted = dir.path().join(".").join("svid.jwt");
	assert!(a.shares_reader_with(&ActorTokenFile::new(dotted)));
	let doubled = PathBuf::from(format!("{}//svid.jwt", dir.path().display()));
	assert!(a.shares_reader_with(&ActorTokenFile::new(doubled)));
	// `..` can follow a symlink, so it is not folded away.
	let parent = dir.path().join("sub").join("..").join("svid.jwt");
	assert!(!a.shares_reader_with(&ActorTokenFile::new(parent)));
	assert!(!a.shares_reader_with(&ActorTokenFile::new(dir.path().join("other.jwt"))));
	// Test readers are never shared.
	assert!(!a.shares_reader_with(&ActorTokenFile::with_max_age(base, Duration::ZERO)));
}

#[tokio::test]
async fn hung_actor_token_file_holds_two_reads_across_policies_and_reloads() {
	use std::sync::atomic::{AtomicUsize, Ordering};
	const READ_TIMEOUT: Duration = Duration::from_millis(20);
	// Ten read timeouts make a read stuck; wait a little longer than that.
	const STUCK: Duration = Duration::from_millis(260);
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("hung.jwt");
	let calls = Arc::new(AtomicUsize::new(0));
	let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
	let policy = |token: &'static str| {
		let calls = calls.clone();
		let gate = gate.clone();
		ActorTokenFile::shared_with_reader(path.clone(), Duration::ZERO, READ_TIMEOUT, move |_| {
			calls.fetch_add(1, Ordering::SeqCst);
			let (open, cv) = &*gate;
			let _open = cv.wait_while(open.lock().unwrap(), |open| !*open).unwrap();
			Ok(SecretString::from(token))
		})
	};

	// Two policies in one configuration name the same hung file.
	let first = policy("svid");
	let second = policy("unused");
	assert!(first.shares_reader_with(&second));
	assert!(first.token().await.is_err());
	tokio::time::sleep(STUCK).await;
	assert!(second.token().await.is_err());
	assert_eq!(calls.load(Ordering::SeqCst), 2);

	// A reload drops both policies; the blocked reads keep the reader alive, so
	// the new policy shares it and its cap.
	drop((first, second));
	let reloaded = policy("unused");
	for _ in 0..3 {
		tokio::time::sleep(STUCK).await;
		assert!(reloaded.token().await.is_err());
	}
	let other = policy("unused");
	assert!(other.token().await.is_err());
	assert_eq!(
		calls.load(Ordering::SeqCst),
		2,
		"a hung file may hold only two blocking reads"
	);

	// Releasing the reads publishes their token to the reloaded policy.
	{
		let (open, cv) = &*gate;
		*open.lock().unwrap() = true;
		cv.notify_all();
	}
	tokio::time::timeout(Duration::from_secs(5), async {
		while !matches!(reloaded.token().await, Ok(t) if t.expose_secret() == "svid") {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await
	.expect("the released read should publish its token");

	// Once no policy or read holds it, the reader goes and a new one is built.
	drop((reloaded, other));
	tokio::time::timeout(Duration::from_secs(5), async {
		loop {
			let fresh =
				ActorTokenFile::shared_with_reader(path.clone(), Duration::ZERO, READ_TIMEOUT, |_| {
					Ok(SecretString::from("fresh"))
				});
			if matches!(fresh.token().await, Ok(t) if t.expose_secret() == "fresh") {
				break;
			}
			drop(fresh);
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await
	.expect("a released reader should not stay registered");
}

#[tokio::test]
async fn stuck_actor_token_file_read_does_not_block_later_reads() {
	use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
	let calls = Arc::new(AtomicUsize::new(0));
	let released = Arc::new(AtomicBool::new(false));
	let (release, stuck) = std::sync::mpsc::channel::<()>();
	let stuck = Arc::new(std::sync::Mutex::new(stuck));
	let file = {
		let (calls, released) = (calls.clone(), released.clone());
		// Read timeout 20ms, so a read still running after 200ms counts as stuck.
		ActorTokenFile::with_reader(
			"/run/spiffe/svid.jwt".into(),
			Duration::from_secs(60),
			Duration::from_millis(20),
			move |_| {
				if calls.fetch_add(1, Ordering::SeqCst) == 0 {
					// Blocks like a hung filesystem until the test releases it.
					let _ = stuck.lock().unwrap().recv();
					released.store(true, Ordering::SeqCst);
					return Err(anyhow::anyhow!("stuck read released"));
				}
				Ok(SecretString::from("fresh-svid"))
			},
		)
	};

	assert!(file.token().await.is_err());
	assert!(file.token().await.is_err());
	assert_eq!(
		calls.load(Ordering::SeqCst),
		1,
		"a read in progress is not repeated"
	);

	tokio::time::sleep(Duration::from_millis(250)).await;
	assert_eq!(current_token(&file).await, "fresh-svid");
	assert_eq!(calls.load(Ordering::SeqCst), 2);

	// The stuck read finishing late must not replace the newer token.
	drop(release);
	tokio::time::timeout(Duration::from_secs(5), async {
		while !released.load(Ordering::SeqCst) {
			tokio::time::sleep(Duration::from_millis(5)).await;
		}
	})
	.await
	.unwrap();
	tokio::time::sleep(Duration::from_millis(50)).await;
	assert_eq!(current_token(&file).await, "fresh-svid");
	assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// A read that blocks until its gate is opened, then returns `result`.
struct GatedRead {
	gate: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
	result: Option<&'static str>,
	done: Arc<std::sync::atomic::AtomicBool>,
}

#[tokio::test]
async fn failed_replacement_read_does_not_roll_back_a_newer_token() {
	use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
	let (open_a, gate_a) = std::sync::mpsc::channel::<()>();
	let (open_b, gate_b) = std::sync::mpsc::channel::<()>();
	let reads = Arc::new([
		GatedRead {
			gate: std::sync::Mutex::new(gate_a),
			result: Some("rotated-svid"),
			done: Arc::new(AtomicBool::new(false)),
		},
		GatedRead {
			gate: std::sync::Mutex::new(gate_b),
			result: None,
			done: Arc::new(AtomicBool::new(false)),
		},
	]);
	let calls = Arc::new(AtomicUsize::new(0));
	let file = {
		let (reads, calls) = (reads.clone(), calls.clone());
		// Read timeout 20ms, so read A counts as stuck after 200ms.
		ActorTokenFile::with_reader(
			"/run/spiffe/svid.jwt".into(),
			Duration::from_secs(60),
			Duration::from_millis(20),
			move |_| {
				let read = &reads[calls.fetch_add(1, Ordering::SeqCst)];
				let _ = read.gate.lock().unwrap().recv();
				read.done.store(true, Ordering::SeqCst);
				read
					.result
					.map(SecretString::from)
					.ok_or_else(|| anyhow::anyhow!("replacement read failed"))
			},
		)
	};
	let wait_done = |done: Arc<AtomicBool>| async move {
		tokio::time::timeout(Duration::from_secs(5), async {
			while !done.load(Ordering::SeqCst) {
				tokio::time::sleep(Duration::from_millis(5)).await;
			}
		})
		.await
		.unwrap();
		// Let the read publish its result after the closure returns.
		tokio::time::sleep(Duration::from_millis(50)).await;
	};

	// Read A starts and blocks; after it counts as stuck, replacement read B starts and blocks.
	assert!(file.token().await.is_err());
	tokio::time::sleep(Duration::from_millis(250)).await;
	assert!(file.token().await.is_err());
	assert_eq!(calls.load(Ordering::SeqCst), 2);

	// A finishes first and publishes the rotated token; then B fails.
	open_a.send(()).unwrap();
	wait_done(reads[0].done.clone()).await;
	assert_eq!(current_token(&file).await, "rotated-svid");
	open_b.send(()).unwrap();
	wait_done(reads[1].done.clone()).await;

	assert_eq!(current_token(&file).await, "rotated-svid");
	assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn hung_actor_token_file_holds_at_most_two_blocking_reads() {
	use std::sync::atomic::{AtomicUsize, Ordering};
	let calls = Arc::new(AtomicUsize::new(0));
	let (release, hung) = std::sync::mpsc::channel::<()>();
	let hung = Arc::new(std::sync::Mutex::new(hung));
	let file = {
		let calls = calls.clone();
		// Read timeout 10ms, so a read counts as stuck after 100ms.
		ActorTokenFile::with_reader(
			"/run/spiffe/svid.jwt".into(),
			Duration::ZERO,
			Duration::from_millis(10),
			move |_| {
				calls.fetch_add(1, Ordering::SeqCst);
				// Every read hangs, like a wedged filesystem, until the test ends.
				let _ = hung.lock().unwrap().recv();
				Err(anyhow::anyhow!("hung read released"))
			},
		)
	};

	// Ten stuck periods: without a cap this would start about ten blocking reads.
	for _ in 0..10 {
		assert!(file.token().await.is_err());
		tokio::time::sleep(Duration::from_millis(120)).await;
	}
	assert_eq!(calls.load(Ordering::SeqCst), 2);
	drop(release);
}

#[tokio::test]
async fn client_errors_are_reported_before_the_actor_token_file_is_read() {
	let (read, _unblock) = StallingRead::new();
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(ActorTokenSpec {
			source: ActorTokenSource::File(read.file(Duration::ZERO, Duration::from_millis(200), None)),
			token_type: OAuthTokenType::Jwt,
			enforce_may_act: false,
		}),
		..auth(Arc::new(SimpleBackendReference::Invalid))
	};

	let mut no_subject = ::http::Request::builder()
		.uri("http://upstream/")
		.body(Body::empty())
		.unwrap();
	assert!(matches!(
		a.exchange_request(&mut no_subject).await,
		Err(ProxyError::InvalidRequest)
	));

	let expired = crate::http::jwt::tests::build_signed_token_with_payload(
		"untrusted-key",
		json!({"exp": jsonwebtoken::get_current_timestamp() - 30}),
	);
	let mut expired_subject = ::http::Request::builder()
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, format!("Bearer {expired}"))
		.body(Body::empty())
		.unwrap();
	assert!(matches!(
		a.exchange_request(&mut expired_subject).await,
		Err(ProxyError::JwtAuthenticationFailure(_))
	));
	assert_eq!(read.calls(), 0, "the actor token file must not be read");
}

#[rstest]
#[case::yaml_file(
	"source:\n  file: /run/spiffe/intended.jwt\n  file: /run/spiffe/other.jwt\n",
	true
)]
#[case::yaml_nested(
	"source:\n  header:\n    name: x-actor-token\n    name: x-other\n",
	true
)]
#[case::json_file(
	r#"{"source": {"file": "/run/spiffe/intended.jwt", "file": "/run/spiffe/other.jwt"}}"#,
	false
)]
#[case::json_nested(
	r#"{"source": {"header": {"name": "x-actor-token", "name": "x-other"}}}"#,
	false
)]
fn actor_token_source_rejects_duplicate_keys(#[case] input: &str, #[case] yaml: bool) {
	let err = if yaml {
		crate::serdes::yaml::from_str::<ActorTokenSpec>(input)
			.expect_err("duplicate keys must be rejected")
			.to_string()
	} else {
		serde_json::from_str::<ActorTokenSpec>(input)
			.expect_err("duplicate keys must be rejected")
			.to_string()
	};
	assert!(err.contains("duplicate"), "got: {err}");
}

#[rstest]
#[case::header(json!({"header": {"name": "x-actor-token"}}))]
#[case::expression(json!({"expression": "request.headers['x-actor-token']"}))]
fn actor_token_request_sources_still_deserialize(#[case] source: serde_json::Value) {
	let spec: ActorTokenSpec = serde_json::from_value(json!({"source": source.clone()})).unwrap();
	assert!(matches!(spec.source, ActorTokenSource::Request(_)));
	assert_eq!(serde_json::to_value(&spec).unwrap()["source"], source);
}

#[rstest]
#[case::sequence(json!(["/run/spiffe/svid.jwt"]), "invalid type")]
#[case::file_and_header(
	json!({"file": "/run/spiffe/svid.jwt", "header": {"name": "x-actor-token"}}),
	"unknown field `header`"
)]
#[case::file_not_a_string(json!({"file": 5}), "invalid type")]
#[case::misspelled_source(json!({"headers": {"name": "x-actor-token"}}), "unknown variant `headers`")]
fn actor_token_source_rejects_malformed_values(
	#[case] source: serde_json::Value,
	#[case] expected: &str,
) {
	let err = serde_json::from_value::<ActorTokenSpec>(json!({"source": source}))
		.expect_err("malformed actor token source must be rejected");
	assert!(err.to_string().contains(expected), "got: {err}");
}

#[test]
fn actor_token_sources_deserialize_from_yaml() {
	let spec: ActorTokenSpec =
		crate::serdes::yaml::from_str("source:\n  header:\n    name: x-actor-token\n").unwrap();
	assert!(matches!(
		spec.source,
		ActorTokenSource::Request(AuthorizationLocation::Header { .. })
	));

	let spec: ActorTokenSpec =
		crate::serdes::yaml::from_str("source:\n  file: /run/spiffe/svid.jwt\n").unwrap();
	assert_eq!(
		actor_file(&spec).path(),
		std::path::Path::new("/run/spiffe/svid.jwt")
	);
}

#[tokio::test]
async fn dispatch_sends_actor_token_from_file_and_leaves_request_untouched() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	let actor = jwt_with_claims(&json!({"sub": "spiffe://example.org/gateway"}));
	std::fs::write(&path, format!("{actor}\n")).unwrap();

	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, true)),
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let subject = jwt_with_claims(&json!({"may_act": {"sub": "spiffe://example.org/gateway"}}));
	let mut req = request_with_actor_header(&subject, "unrelated-header-value");

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	let pairs = sent_form_params(&mock).await;
	assert_eq!(pairs["actor_token"], actor);
	assert_eq!(pairs["actor_token_type"], TOKEN_TYPE_JWT);
	assert_eq!(
		req.headers().get("x-actor-token").unwrap(),
		"unrelated-header-value"
	);
}

#[tokio::test]
async fn dispatch_without_a_readable_actor_token_file_fails_before_the_token_endpoint() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("missing.jwt");

	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, false)),
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let mut req = incoming_request();

	let err = crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap_err();
	assert!(matches!(
		err,
		ProxyError::BackendAuthenticationFailed(crate::http::auth::BackendAuthError::Local(_))
	));
	assert!(mock.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn enforce_may_act_rejects_actor_token_from_file_not_named_by_subject() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	std::fs::write(
		&path,
		jwt_with_claims(&json!({"sub": "spiffe://example.org/other"})),
	)
	.unwrap();

	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, true)),
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let subject = jwt_with_claims(&json!({"may_act": {"sub": "spiffe://example.org/gateway"}}));
	let mut req = ::http::Request::builder()
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, format!("Bearer {subject}"))
		.body(Body::empty())
		.unwrap();

	let err = crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap_err();
	assert!(matches!(err, ProxyError::AuthorizationFailed));
	assert!(mock.received_requests().await.unwrap().is_empty());
}

struct NumberedTokenEndpoint(std::sync::atomic::AtomicUsize);

impl wiremock::Respond for NumberedTokenEndpoint {
	fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
		let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
		ResponseTemplate::new(200).set_body_json(json!({
			"access_token": format!("exchanged-{n}"),
			"token_type": "Bearer",
			"issued_token_type": TOKEN_TYPE_ACCESS,
			"expires_in": 3600,
		}))
	}
}

async fn sent_actor_tokens(mock: &MockServer) -> Vec<String> {
	mock
		.received_requests()
		.await
		.unwrap()
		.iter()
		.map(|req| {
			form_urlencoded::parse(&req.body)
				.find(|(k, _)| k == "actor_token")
				.map(|(_, v)| v.into_owned())
				.unwrap()
		})
		.collect()
}

#[tokio::test]
async fn rotated_actor_token_file_is_not_served_from_the_exchange_cache() {
	let dir = tempfile::tempdir().unwrap();
	let token_file = dir.path().join("svid.jwt");
	std::fs::write(&token_file, "first-svid\n").unwrap();

	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(NumberedTokenEndpoint(Default::default()))
		.mount(&mock)
		.await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_file_spec(&token_file, Duration::ZERO)),
		..auth(endpoint(&mock))
	};
	assert!(a.cache.is_some());
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let exchange = || async {
		let mut req = incoming_request();
		crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
			.await
			.unwrap();
		req
			.headers()
			.get(::http::header::AUTHORIZATION)
			.unwrap()
			.to_str()
			.unwrap()
			.to_string()
	};

	assert_eq!(exchange().await, "Bearer exchanged-1");
	assert_eq!(exchange().await, "Bearer exchanged-1");
	assert_eq!(sent_actor_tokens(&mock).await, vec!["first-svid"]);

	rotate_file(&token_file, b"second-svid\n");
	assert_eq!(exchange().await, "Bearer exchanged-2");
	assert_eq!(exchange().await, "Bearer exchanged-2");
	assert_eq!(
		sent_actor_tokens(&mock).await,
		vec!["first-svid", "second-svid"]
	);
}

fn encoded_forms(secret: &str) -> Vec<String> {
	let mut forms = vec![
		secret.to_string(),
		form_urlencoded::byte_serialize(secret.as_bytes()).collect(),
		percent_encoding::utf8_percent_encode(secret, percent_encoding::NON_ALPHANUMERIC).to_string(),
	];
	for pad in 0..3 {
		let shifted = format!("{}{secret}", "x".repeat(pad));
		let skip = pad.div_ceil(3) * 4;
		for engine in [&BASE64_STANDARD, &base64::prelude::BASE64_URL_SAFE] {
			let encoded = engine.encode(&shifted);
			let stable = &encoded[skip..encoded.len() - 4];
			forms.push(stable.to_string());
		}
	}
	forms
}

fn decoded_strings(value: &serde_json::Value, out: &mut Vec<String>) {
	match value {
		serde_json::Value::String(s) => {
			out.push(s.clone());
			for engine in [&BASE64_STANDARD, &base64::prelude::BASE64_URL_SAFE] {
				if let Ok(bytes) = engine.decode(s) {
					out.push(String::from_utf8_lossy(&bytes).into_owned());
				}
			}
		},
		serde_json::Value::Array(items) => items.iter().for_each(|v| decoded_strings(v, out)),
		serde_json::Value::Object(map) => map.iter().for_each(|(k, v)| {
			out.push(k.clone());
			decoded_strings(v, out)
		}),
		_ => {},
	}
}

fn trace_leaks(messages: &[serde_json::Value], secret: &str) -> Vec<String> {
	let forms = encoded_forms(secret);
	let mut leaks = Vec::new();
	for msg in messages {
		let raw = msg.to_string();
		let mut texts = vec![raw.clone()];
		decoded_strings(msg, &mut texts);
		if texts
			.iter()
			.any(|text| forms.iter().any(|form| text.contains(form.as_str())))
		{
			leaks.push(raw);
		}
	}
	leaks
}

#[test]
fn trace_leak_check_finds_every_encoding() {
	const SECRET: &str = "actor svid+/=must~not:be&traced";
	let forms = encoded_forms(SECRET);
	let form_body = format!(
		"grant_type=x&actor_token={}&z=1",
		form_urlencoded::byte_serialize(SECRET.as_bytes()).collect::<String>()
	);
	for (name, value) in [
		("raw", json!({"a": SECRET})),
		("form", json!({"a": form_body.clone()})),
		(
			"form base64",
			json!({"body": BASE64_STANDARD.encode(&form_body)}),
		),
		(
			"raw base64 offset 1",
			json!({"b": BASE64_STANDARD.encode(format!("k={SECRET}"))}),
		),
		(
			"raw base64 offset 2",
			json!({"b": BASE64_STANDARD.encode(format!("ke={SECRET}"))}),
		),
		(
			"nested",
			json!({"x": [{"y": format!("prefix {SECRET} suffix")}]}),
		),
	] {
		assert_eq!(
			trace_leaks(std::slice::from_ref(&value), SECRET).len(),
			1,
			"{name} should be found: {value} forms {forms:?}"
		);
	}
	assert!(trace_leaks(&[json!({"a": "nothing here"})], SECRET).is_empty());
}

#[tokio::test]
async fn debug_trace_does_not_show_the_token_endpoint_request() {
	const PATH: &str = "/oauth-actor-token-debug-trace-probe";
	const ACTOR: &str = "actor svid+/=must~not:be&traced";
	const CLIENT_SECRET: &str = "client secret+/=must~not:be&traced";
	let dir = tempfile::tempdir().unwrap();
	let token_path = dir.path().join("svid.jwt");
	std::fs::write(&token_path, ACTOR).unwrap();

	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let mut a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&token_path, false)),
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: Some(SecretString::from(CLIENT_SECRET)),
			},
		}),
		..auth(endpoint(&mock))
	};
	let transformation: crate::http::transformation_cel::Transformation =
		serde_json::from_value(json!({
			"request": {"set": {"x-token-endpoint-cel": "'constant'"}},
		}))
		.unwrap();
	a.target.target.policies = vec![
		BackendTrafficPolicy::RequestHeaderModifier(crate::http::filters::HeaderModifier {
			set: vec![(
				::http::HeaderName::from_static("x-token-endpoint-probe"),
				::http::HeaderValue::from_static("1"),
			)],
			..Default::default()
		}),
		BackendTrafficPolicy::Transformation(Arc::new(transformation)),
	];
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let mut trace_rx = crate::proxy::dtrace::track_expression(Some(
		cel::Expression::new_strict(format!("request.path == '{PATH}'")).unwrap(),
	));
	let req = ::http::Request::builder()
		.uri(format!("http://upstream{PATH}"))
		.header(::http::header::AUTHORIZATION, "Bearer subj")
		.body(Body::empty())
		.unwrap();

	crate::proxy::dtrace::DebugTracer::maybe_scope(req, |mut req| async move {
		crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
			.await
			.unwrap();
	})
	.await;
	let sent = sent_form_params(&mock).await;
	assert_eq!(sent["actor_token"], ACTOR);
	assert_eq!(sent["client_secret"], CLIENT_SECRET);
	let received = mock.received_requests().await.unwrap();
	assert_eq!(
		received[0].headers.get("x-token-endpoint-probe").unwrap(),
		"1"
	);
	assert_eq!(
		received[0].headers.get("x-token-endpoint-cel").unwrap(),
		"constant"
	);

	let mut messages = Vec::new();
	while let Ok(Some(msg)) = tokio::time::timeout(Duration::from_secs(2), trace_rx.recv()).await {
		messages.push(serde_json::to_value(&msg).unwrap());
	}
	let token_call_events = messages
		.iter()
		.filter(|msg| msg["scope"] == json!(["oidc"]))
		.count();
	assert!(
		token_call_events > 0,
		"the token endpoint call should be traced: {messages:?}"
	);
	// The issued access token is in the token endpoint response, which must not be traced either.
	for secret in [ACTOR, CLIENT_SECRET, "upstream-token"] {
		let leaks = trace_leaks(&messages, secret);
		assert!(leaks.is_empty(), "trace shows {secret:?}: {leaks:#?}");
	}
}

fn file_actor_backend_auth(
	mock: &MockServer,
	token_path: &std::path::Path,
	client_secret: &str,
) -> crate::http::auth::BackendAuth {
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(token_path, false)),
		client_auth: Some(OAuthClientAuth {
			client_id: "gateway-client".into(),
			method: OAuthClientAuthMethod::ClientSecretPost {
				client_secret: Some(SecretString::from(client_secret)),
			},
		}),
		..auth(endpoint(mock))
	};
	crate::http::auth::BackendAuth::new(crate::http::auth::BackendAuthKind::OAuthTokenExchange(
		Box::new(a),
	))
}

#[tokio::test]
async fn token_endpoint_calls_do_not_log_credentials_at_trace_level() {
	const ACTOR: &str = "actor svid+/=must~not:be&logged";
	const CLIENT_SECRET: &str = "client secret+/=must~not:be&logged";
	let dir = tempfile::tempdir().unwrap();
	let token_path = dir.path().join("svid.jwt");
	std::fs::write(&token_path, ACTOR).unwrap();
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = file_actor_backend_auth(&mock, &token_path, CLIENT_SECRET);
	let mut req = incoming_request();

	let logs = CapturedLogs::default();
	logs
		.capture(crate::http::auth::apply_backend_auth(
			&backend_info(),
			&backend_auth,
			&mut req,
		))
		.await
		.unwrap();

	let text = logs.text();
	assert!(text.contains("sending request"), "{text}");
	for secret in [ACTOR, CLIENT_SECRET] {
		let encoded: String = form_urlencoded::byte_serialize(secret.as_bytes()).collect();
		assert!(!text.contains(secret), "logs show {secret:?}: {text}");
		assert!(!text.contains(&encoded), "logs show {encoded:?}: {text}");
	}
}

#[rstest]
#[case::client_error(400)]
#[case::server_error(500)]
#[tokio::test]
async fn token_endpoint_error_bodies_do_not_reveal_sent_credentials(#[case] status: u16) {
	const ACTOR: &str = "actor svid+/=must~not:be&echoed";
	const CLIENT_SECRET: &str = "client secret+/=must~not:be&echoed";
	let encoded = |s: &str| form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
	let echo = format!(
		"bad request actor_token={} client_secret={} raw={ACTOR}",
		encoded(ACTOR),
		encoded(CLIENT_SECRET),
	);
	let dir = tempfile::tempdir().unwrap();
	let token_path = dir.path().join("svid.jwt");
	std::fs::write(&token_path, ACTOR).unwrap();
	let mock = mock_token_endpoint(ResponseTemplate::new(status).set_body_string(echo)).await;
	let backend_auth = file_actor_backend_auth(&mock, &token_path, CLIENT_SECRET);
	let mut req = incoming_request();

	let logs = CapturedLogs::default();
	let err = logs
		.capture(crate::http::auth::apply_backend_auth(
			&backend_info(),
			&backend_auth,
			&mut req,
		))
		.await
		.unwrap_err();

	let seen = format!("{err:?}\n{err}\n{}", logs.text());
	assert!(seen.contains("<redacted>"), "{seen}");
	for secret in [ACTOR, CLIENT_SECRET] {
		assert!(!seen.contains(secret), "{secret:?} shown: {seen}");
		assert!(!seen.contains(&encoded(secret)), "{secret:?} shown: {seen}");
	}
}

const JSON_ESCAPED_SECRET: &str = r#"client "secret" with \ backslash"#;

#[rstest]
#[case::client_error(400)]
#[case::server_error(500)]
#[tokio::test]
async fn token_endpoint_json_error_bodies_do_not_reveal_escaped_credentials(#[case] status: u16) {
	const ACTOR: &str = r#"actor "svid" \ must not be echoed"#;
	// serde_json escapes the quotes and backslashes, so the raw secret no longer
	// appears in the body text.
	let echo = json!({
		"error": "invalid_client",
		"error_description": format!("bad client_secret {JSON_ESCAPED_SECRET} for actor {ACTOR}"),
		"details": [{ "actor_token": ACTOR }],
	});
	let body = echo.to_string();
	assert!(!body.contains(JSON_ESCAPED_SECRET) && !body.contains(ACTOR));
	let dir = tempfile::tempdir().unwrap();
	let token_path = dir.path().join("svid.jwt");
	std::fs::write(&token_path, ACTOR).unwrap();
	let mock = mock_token_endpoint(ResponseTemplate::new(status).set_body_string(body)).await;
	let backend_auth = file_actor_backend_auth(&mock, &token_path, JSON_ESCAPED_SECRET);
	let mut req = incoming_request();

	let logs = CapturedLogs::default();
	let err = logs
		.capture(crate::http::auth::apply_backend_auth(
			&backend_info(),
			&backend_auth,
			&mut req,
		))
		.await
		.unwrap_err();

	let seen = format!("{err:?}\n{err}\n{}", logs.text());
	assert!(seen.contains("<redacted>"), "{seen}");
	for secret in [ACTOR, JSON_ESCAPED_SECRET] {
		let escaped = serde_json::to_string(secret).unwrap();
		let escaped = escaped.trim_matches('"');
		assert!(!seen.contains(secret), "{secret:?} shown: {seen}");
		assert!(!seen.contains(escaped), "{secret:?} shown escaped: {seen}");
		// Debug formatting escapes again; check that form too.
		let debug = format!("{escaped:?}");
		assert!(
			!seen.contains(debug.trim_matches('"')),
			"{secret:?} shown: {seen}"
		);
	}
}

#[rstest]
#[case::json_value(
	r#"{"error_description":"bad q\" \\ s"}"#,
	r#"{"error_description":"bad <redacted>"}"#
)]
#[case::json_key_and_nested(
	r#"{"q\" \\ s":[{"x":"q\" \\ s!"}]}"#,
	r#"{"<redacted>":[{"x":"<redacted>!"}]}"#
)]
#[case::json_unicode_escape(r#"{"e":"\u0071\" \\ s"}"#, r#"{"e":"<redacted>"}"#)]
#[case::raw_text(r#"error q" \ s here"#, "error <redacted> here")]
#[case::form_text("client_secret=q%22+%5C+s&x=1", "client_secret=<redacted>&x=1")]
#[case::invalid_json(r#"{"e": "q" \ s"#, r#"{"e": "<redacted>"#)]
fn redacts_sent_credentials_in_json_and_text(#[case] body: &str, #[case] expected: &str) {
	assert_eq!(
		super::transport::redact_sent_credentials_for_test(body.as_bytes(), &[r#"q" \ s"#]),
		expected
	);
}

#[tokio::test]
async fn rejects_na_token_type_as_non_bearer() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(json!({
		"access_token": "delegated-token",
		"token_type": "N_A",
		"issued_token_type": TOKEN_TYPE_ACCESS,
	})))
	.await;
	let a = auth(endpoint(&mock));

	let err = fetch_token(
		&policy_client(),
		&a,
		exchange_req("subj", TOKEN_TYPE_ACCESS),
	)
	.await
	.unwrap_err();
	assert!(err.to_string().contains("unsupported token_type: N_A"));
}

#[test]
fn subject_token_source_and_type_from_proto() {
	let proto = proto::OAuthTokenExchange {
		subject_token: Some(proto::o_auth_token_exchange::TokenSpec {
			source: Some(proto::AuthorizationLocation {
				kind: Some(proto::authorization_location::Kind::Header(
					proto::authorization_location::Header {
						name: "x-subject".to_string(),
						prefix: None,
					},
				)),
			}),
			token_type: String::new(),
		}),
		..Default::default()
	};
	let auth = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap();
	assert!(
		matches!(&auth.subject_token.source, AuthorizationLocation::Header { name, .. } if name.as_str() == "x-subject")
	);
	// Empty proto token_type defaults to access_token.
	assert_eq!(auth.subject_token.token_type, OAuthTokenType::AccessToken);
}

#[test]
fn authorization_location_from_proto() {
	let proto = proto::OAuthTokenExchange {
		authorization_location: Some(proto::AuthorizationLocation {
			kind: Some(proto::authorization_location::Kind::Header(
				proto::authorization_location::Header {
					name: "x-upstream-auth".to_string(),
					prefix: None,
				},
			)),
		}),
		..Default::default()
	};
	let auth = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap();
	assert!(matches!(
		auth.authorization_location,
		AuthorizationLocation::Header { ref name, .. } if name.as_str() == "x-upstream-auth"
	));
}

#[test]
fn query_parameter_authorization_location_from_proto() {
	let proto = proto::OAuthTokenExchange {
		authorization_location: Some(proto::AuthorizationLocation {
			kind: Some(proto::authorization_location::Kind::QueryParameter(
				proto::authorization_location::QueryParameter {
					name: "access_token".to_string(),
				},
			)),
		}),
		..Default::default()
	};
	let auth = OAuthTokenExchangeAuth::from_proto(proto, &mut Diagnostics::default()).unwrap();
	assert!(matches!(
		auth.authorization_location,
		AuthorizationLocation::QueryParameter { ref name } if name.as_str() == "access_token"
	));
}

#[tokio::test]
async fn dispatch_inserts_default_bearer_and_marks_explicit() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(auth(endpoint(&mock)))),
	);
	let mut req = incoming_request();

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	let hv = req
		.headers()
		.get(::http::header::AUTHORIZATION)
		.unwrap()
		.to_str()
		.unwrap();
	assert_eq!(hv, "Bearer upstream-token");
	let applied = req
		.extensions()
		.get::<crate::http::auth::AppliedBackendAuthLocation>()
		.unwrap();
	assert!(applied.explicit, "oauth output must be marked explicit");
}

#[tokio::test]
async fn dispatch_uses_configured_output_location_and_marks_explicit() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		authorization_location: AuthorizationLocation::Header {
			name: ::http::HeaderName::from_static("x-upstream-auth"),
			prefix: None,
		},
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let mut req = incoming_request();

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	let hv = req
		.headers()
		.get("x-upstream-auth")
		.unwrap()
		.to_str()
		.unwrap();
	assert_eq!(hv, "upstream-token");
	let applied = req
		.extensions()
		.get::<crate::http::auth::AppliedBackendAuthLocation>()
		.unwrap();
	assert!(
		applied.explicit,
		"configured location must be marked explicit"
	);
}

#[test]
fn classifies_exchanged_token_insertion_failures() {
	let cases = [
		(
			AuthorizationLocation::default(),
			"invalid\ntoken",
			true,
			::http::StatusCode::BAD_GATEWAY,
		),
		(
			AuthorizationLocation::Header {
				name: ::http::HeaderName::from_static("x-upstream-auth"),
				prefix: Some("invalid\n".into()),
			},
			"upstream-token",
			false,
			::http::StatusCode::INTERNAL_SERVER_ERROR,
		),
	];

	for (authorization_location, access_token, expect_provider, expected_status) in cases {
		let a = OAuthTokenExchangeAuth {
			authorization_location,
			..base_auth(Arc::new(SimpleBackendReference::Invalid))
		};
		let mut req = incoming_request();
		let err = a
			.insert_exchanged_token(&mut req, access_token)
			.expect_err("invalid exchanged-token insertion must fail");
		let is_provider = match &err {
			crate::proxy::ProxyError::BackendAuthenticationFailed(
				crate::http::auth::BackendAuthError::CredentialProvider(_),
			) => true,
			crate::proxy::ProxyError::BackendAuthenticationFailed(
				crate::http::auth::BackendAuthError::Local(_),
			) => false,
			other => panic!("unexpected error: {other:?}"),
		};
		assert_eq!(is_provider, expect_provider);
		assert_eq!(err.into_response_with_grpc(false).status(), expected_status);
	}
}

#[tokio::test]
async fn dispatch_supports_query_parameter_output_location() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		authorization_location: AuthorizationLocation::QueryParameter {
			name: "access_token".into(),
		},
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let mut req = incoming_request();

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	assert!(req.headers().get(::http::header::AUTHORIZATION).is_none());
	assert_eq!(req.uri().query(), Some("access_token=upstream-token"));
	let applied = req
		.extensions()
		.get::<crate::http::auth::AppliedBackendAuthLocation>()
		.unwrap();
	assert!(applied.explicit, "query output must be marked explicit");
}

#[tokio::test]
async fn dispatch_removes_input_token_locations_before_inserting_output() {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(ActorTokenSpec {
			source: ActorTokenSource::Request(AuthorizationLocation::Header {
				name: ::http::HeaderName::from_static("x-actor-token"),
				prefix: None,
			}),
			token_type: OAuthTokenType::Jwt,
			enforce_may_act: false,
		}),
		authorization_location: AuthorizationLocation::Header {
			name: ::http::HeaderName::from_static("x-upstream-auth"),
			prefix: None,
		},
		..auth(endpoint(&mock))
	};
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(a)),
	);
	let mut req = ::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, "Bearer subj")
		.header("x-actor-token", "actor")
		.body(Body::empty())
		.unwrap();

	crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap();

	assert!(req.headers().get(::http::header::AUTHORIZATION).is_none());
	assert!(req.headers().get("x-actor-token").is_none());
	assert_eq!(
		req
			.headers()
			.get("x-upstream-auth")
			.unwrap()
			.to_str()
			.unwrap(),
		"upstream-token"
	);
}

#[rstest]
#[case::past(|now| Some(json!(now - 30)), true)]
#[case::past_fractional(|now| Some(json!(now as f64 - 30.5)), true)]
#[case::exactly_now(|now| Some(json!(now)), true)]
#[case::future(|now| Some(json!(now + 600)), false)]
#[case::future_fractional(|now| Some(json!(now as f64 + 600.5)), false)]
#[case::missing_exp(|_| None, false)]
#[case::nonnumeric_exp(|_| Some(json!("expired")), false)]
fn rejects_only_expired_jwt_subject_tokens(
	#[case] exp: fn(u64) -> Option<serde_json::Value>,
	#[case] rejected: bool,
) {
	let auth = auth(Arc::new(SimpleBackendReference::Invalid));
	let mut req = incoming_request();
	let mut payload = serde_json::Map::new();
	if let Some(exp) = exp(jsonwebtoken::get_current_timestamp()) {
		payload.insert("exp".into(), exp);
	}
	let token =
		crate::http::jwt::tests::build_signed_token_with_payload("untrusted-key", payload.into());
	req.headers_mut().insert(
		::http::header::AUTHORIZATION,
		format!("Bearer {token}").parse().unwrap(),
	);
	let result = auth.build_exchange_request(&req);
	if rejected {
		assert!(matches!(result, Err(ProxyError::JwtAuthenticationFailure(
			crate::http::jwt::TokenError::Invalid(ref error)))
			if *error.kind() == jsonwebtoken::errors::ErrorKind::ExpiredSignature));
	} else {
		assert!(result.is_ok());
	}
}

#[test]
fn allows_opaque_subject_token() {
	let auth = auth(Arc::new(SimpleBackendReference::Invalid));
	assert!(auth.build_exchange_request(&incoming_request()).is_ok());
}

#[tokio::test]
async fn client_credentials_fetches_caches_and_attaches_token() {
	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/oauth/token"))
		.and(wiremock::matchers::header(
			"authorization",
			"Basic bXktY2xpZW50Om15LXNlY3JldA==",
		))
		.and(wiremock::matchers::body_string_contains(
			"grant_type=client_credentials",
		))
		.and(wiremock::matchers::body_string_contains("scope=read+write"))
		.and(wiremock::matchers::body_string_contains(
			"audience=https%3A%2F%2Fapi.example",
		))
		.and(wiremock::matchers::body_string_contains(
			"resource=https%3A%2F%2Fres.example",
		))
		.and(wiremock::matchers::body_string_contains("tenant=acme"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({
			"access_token": "m2m-token",
			"token_type": "Bearer",
			"expires_in": 600
		})))
		.expect(1)
		.mount(&mock)
		.await;

	let cc: OAuthClientCredentialsAuth = serde_json::from_value(json!({
		"host": format!("http://{}/oauth/token", mock.address()),
		"clientAuth": {
			"clientId": "my-client",
			"clientSecret": "my-secret"
		},
		"scopes": ["read", "write"],
		"audiences": ["https://api.example"],
		"resources": ["https://res.example"],
		"additionalParams": {
			"tenant": "request.headers['x-tenant']"
		}
	}))
	.unwrap();
	cc.validate_load().unwrap();

	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthClientCredentials(Box::new(cc)),
	);
	assert_eq!(backend_auth.cel_expressions().count(), 1);

	for _ in 0..2 {
		let mut req = ::http::Request::builder()
			.method(::http::Method::GET)
			.uri("http://upstream/")
			.header("x-tenant", "acme")
			.body(Body::empty())
			.unwrap();
		crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
			.await
			.unwrap();
		assert_eq!(
			req
				.headers()
				.get(::http::header::AUTHORIZATION)
				.unwrap()
				.to_str()
				.unwrap(),
			"Bearer m2m-token"
		);
	}
}

#[tokio::test]
async fn client_credentials_400_maps_to_backend_auth_failed() {
	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/oauth/token"))
		.respond_with(ResponseTemplate::new(400).set_body_json(json!({
			"error": "invalid_scope"
		})))
		.mount(&mock)
		.await;

	let cc: OAuthClientCredentialsAuth = serde_json::from_value(json!({
		"host": format!("http://{}/oauth/token", mock.address()),
		"clientAuth": {
			"clientId": "my-client",
			"clientSecret": "my-secret"
		}
	}))
	.unwrap();
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthClientCredentials(Box::new(cc)),
	);
	let mut req = ::http::Request::builder()
		.method(::http::Method::GET)
		.uri("http://upstream/")
		.body(Body::empty())
		.unwrap();
	let err = crate::http::auth::apply_backend_auth(&backend_info(), &backend_auth, &mut req)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::BackendAuthenticationFailed(_)),
		"expected BackendAuthenticationFailed, got {err:?}"
	);
}

#[test]
fn client_credentials_rejects_public_client() {
	let cc: OAuthClientCredentialsAuth = serde_json::from_value(json!({
		"host": "https://auth.example.com/oauth/token",
		"clientAuth": {
			"clientId": "public-client",
			"method": "clientSecretPost"
		}
	}))
	.unwrap();
	let err = cc.validate_load().unwrap_err();
	assert!(
		err.contains("client_secret") || err.contains("private_key_jwt"),
		"unexpected error: {err}"
	);
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
	fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
		self.0.lock().unwrap().extend_from_slice(buf);
		Ok(buf.len())
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}

impl CapturedLogs {
	async fn capture<F: std::future::Future>(&self, f: F) -> F::Output {
		use tracing::instrument::WithSubscriber;
		let writer = self.clone();
		let subscriber = tracing_subscriber::fmt()
			.with_ansi(false)
			.without_time()
			.with_max_level(tracing::Level::TRACE)
			.with_writer(move || writer.clone())
			.finish();
		f.with_subscriber(subscriber).await
	}

	fn text(&self) -> String {
		String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
	}

	/// Lines from this module only.
	fn oauth_lines(&self) -> String {
		self
			.text()
			.lines()
			.filter(|l| l.contains(" agentgateway::http::auth::oauth: "))
			.collect::<Vec<_>>()
			.join("\n")
	}

	fn actor_events(&self) -> Vec<String> {
		self
			.text()
			.lines()
			.filter(|l| l.contains("oauth token exchange actor "))
			.map(str::to_owned)
			.collect()
	}
}

const ACTOR_LOG_SECRET_CLAIM: &str = "actor-claim-that-must-not-be-logged";

fn logged_actor_token(sub: &str) -> String {
	jwt_with_claims(&json!({
		"iss": "https://issuer.example",
		"sub": sub,
		"secret": ACTOR_LOG_SECRET_CLAIM,
	}))
}

fn assert_no_token_material(logs: &str, tokens: &[&str]) {
	assert!(!logs.contains(ACTOR_LOG_SECRET_CLAIM), "{logs}");
	for token in tokens {
		assert!(!logs.contains(token), "{logs}");
		let payload = token.split('.').nth(1).unwrap();
		assert!(!logs.contains(payload), "{logs}");
	}
}

#[rstest]
#[case::allowed(true, "actor-a", "allowed")]
#[case::denied(true, "actor-b", "denied")]
#[case::not_enforced(false, "actor-b", "not_enforced")]
#[tokio::test]
async fn actor_token_exchange_logs_identity_and_may_act_outcome_separately(
	#[case] enforce_may_act: bool,
	#[case] actor_sub: &str,
	#[case] expected: &str,
) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let backend_auth = crate::http::auth::BackendAuth::new(
		crate::http::auth::BackendAuthKind::OAuthTokenExchange(Box::new(OAuthTokenExchangeAuth {
			actor_token: Some(actor_token_with_header(enforce_may_act)),
			..auth(endpoint(&mock))
		})),
	);
	let subject = jwt_with_claims(&json!({"sub": "subject-a", "may_act": {"sub": "actor-a"}}));
	let actor = logged_actor_token(actor_sub);
	let mut req = request_with_actor_header(&subject, &actor);

	let logs = CapturedLogs::default();
	let result = logs
		.capture(crate::http::auth::apply_backend_auth(
			&backend_info(),
			&backend_auth,
			&mut req,
		))
		.await;
	if expected == "denied" {
		assert!(matches!(result, Err(ProxyError::AuthorizationFailed)));
	} else {
		result.unwrap();
	}

	let events = logs.actor_events();
	assert_eq!(events.len(), 1, "{}", logs.text());
	let event = &events[0];
	assert!(
		event.contains(&format!("may_act=\"{expected}\"")),
		"{event}"
	);
	assert!(
		event.contains("actor_iss=\"https://issuer.example\""),
		"{event}"
	);
	assert!(
		event.contains(&format!("actor_sub=\"{actor_sub}\"")),
		"{event}"
	);
	assert!(event.contains("actor_token_source=\"request\""), "{event}");
	assert!(!event.contains("authorized"), "{event}");
	assert_no_token_material(&logs.oauth_lines(), &[&actor, &subject]);
}

#[tokio::test]
async fn actor_token_file_exchange_logs_file_source() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	let actor = logged_actor_token("spiffe://example.org/gateway");
	std::fs::write(&path, &actor).unwrap();

	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(token_body())).await;
	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, true)),
		..auth(endpoint(&mock))
	};
	let subject = jwt_with_claims(&json!({"may_act": {"sub": "spiffe://example.org/gateway"}}));
	let mut req = incoming_request_with_bearer(&subject);

	let logs = CapturedLogs::default();
	logs.capture(a.exchange_request(&mut req)).await.unwrap();

	let events = logs.actor_events();
	assert_eq!(events.len(), 1, "{}", logs.text());
	assert!(events[0].contains("may_act=\"allowed\""), "{}", events[0]);
	assert!(
		events[0].contains("actor_sub=\"spiffe://example.org/gateway\""),
		"{}",
		events[0]
	);
	assert!(
		events[0].contains("actor_token_source=\"file\""),
		"{}",
		events[0]
	);
	assert_no_token_material(&logs.oauth_lines(), &[&actor, &subject]);
}

#[tokio::test]
async fn subject_without_may_act_logs_denied_for_actor_token_file_without_identity() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("svid.jwt");
	let actor = logged_actor_token("spiffe://example.org/gateway");
	std::fs::write(&path, &actor).unwrap();

	let a = OAuthTokenExchangeAuth {
		actor_token: Some(actor_token_from_file(&path, true)),
		..auth(Arc::new(SimpleBackendReference::Invalid))
	};
	let subject = jwt_with_claims(&json!({"sub": "user"}));
	let mut req = incoming_request_with_bearer(&subject);

	let logs = CapturedLogs::default();
	assert!(matches!(
		logs.capture(a.exchange_request(&mut req)).await,
		Err(ProxyError::AuthorizationFailed)
	));

	let events = logs.actor_events();
	assert_eq!(events.len(), 1, "{}", logs.text());
	assert!(events[0].contains("may_act=\"denied\""), "{}", events[0]);
	assert!(
		events[0].contains("actor_token_source=\"file\""),
		"{}",
		events[0]
	);
	assert!(!events[0].contains("actor_sub"), "{}", events[0]);
	assert_no_token_material(&logs.oauth_lines(), &[&actor, &subject]);
}

#[rstest]
#[case::claims_object(json!({"iss": "i", "sub": "s".repeat(1000)}), Some("i"), Some(256))]
#[case::array_payload(json!(["i", "s"]), None, None)]
#[case::non_string_claims(json!({"iss": 1, "sub": {"id": "s"}}), None, None)]
#[tokio::test]
async fn actor_event_identity_is_bounded_and_read_only_from_a_claims_object(
	#[case] payload: serde_json::Value,
	#[case] expected_iss: Option<&str>,
	#[case] expected_sub_len: Option<usize>,
) {
	let actor = jwt_with_claims(&payload);
	let logs = CapturedLogs::default();
	logs
		.capture(async {
			log_actor_token_exchange(
				&actor_token_with_header(false),
				Some(&actor),
				MayActOutcome::NotEnforced,
			)
		})
		.await;
	let events = logs.actor_events();
	assert_eq!(events.len(), 1, "{}", logs.text());
	let event = &events[0];
	match expected_iss {
		Some(iss) => assert!(event.contains(&format!("actor_iss=\"{iss}\"")), "{event}"),
		None => assert!(!event.contains("actor_iss"), "{event}"),
	}
	match expected_sub_len {
		Some(n) => {
			assert!(
				event.contains(&format!("actor_sub=\"{}\"", "s".repeat(n))),
				"{event}"
			);
			assert!(!event.contains(&"s".repeat(n + 1)), "{event}");
		},
		None => assert!(!event.contains("actor_sub"), "{event}"),
	}
}

fn incoming_request_with_bearer(token: &str) -> crate::http::Request {
	::http::Request::builder()
		.uri("http://upstream/")
		.header(::http::header::AUTHORIZATION, format!("Bearer {token}"))
		.body(Body::empty())
		.unwrap()
}
