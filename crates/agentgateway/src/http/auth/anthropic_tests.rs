use std::io::Write as _;

use serde_json::json;
use tempfile::NamedTempFile;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn policy_client() -> PolicyClient {
	PolicyClient::new(
		crate::test_helpers::proxymock::setup_proxy_test("{}")
			.unwrap()
			.inputs(),
	)
}

fn test_cache() -> ExpiringCache<TokenCacheKey, SecretString> {
	ExpiringCache::with_refresh_window(8, refresh_window)
}

fn identity_token_file(contents: &str) -> NamedTempFile {
	let mut file = NamedTempFile::new().unwrap();
	file.write_all(contents.as_bytes()).unwrap();
	file
}

fn rewrite(file: &NamedTempFile, contents: &str) {
	std::fs::write(file.path(), contents).unwrap();
}

fn auth(mock: &MockServer, file: &NamedTempFile) -> AnthropicWorkloadIdentityAuth {
	AnthropicWorkloadIdentityAuth {
		identity_token_file: file.path().to_path_buf(),
		federation_rule_id: "fdrl_test".into(),
		organization_id: "00000000-0000-0000-0000-000000000000".into(),
		service_account_id: "svac_test".into(),
		workspace_id: None,
		token_endpoint: Some(format!("{}/v1/oauth/token", mock.uri()).parse().unwrap()),
		restrict_file_access: false,
	}
}

fn token_response(token: &str, expires_in: u64) -> ResponseTemplate {
	ResponseTemplate::new(200).set_body_json(json!({
		"access_token": token,
		"token_type": "Bearer",
		"expires_in": expires_in,
	}))
}

async fn mock_token_endpoint(resp: ResponseTemplate) -> MockServer {
	let mock = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/v1/oauth/token"))
		.and(header("content-type", "application/json"))
		.respond_with(resp)
		.mount(&mock)
		.await;
	mock
}

async fn sent_bodies(mock: &MockServer) -> Vec<serde_json::Value> {
	mock
		.received_requests()
		.await
		.unwrap()
		.iter()
		.map(|r| serde_json::from_slice(&r.body).unwrap())
		.collect()
}

#[test]
fn deserializes_config() {
	let a: AnthropicWorkloadIdentityAuth = serde_json::from_value(json!({
		"identityTokenFile": "/var/run/secrets/anthropic.com/token",
		"federationRuleId": "fdrl_1",
		"organizationId": "org",
		"serviceAccountId": "svac_1",
		"workspaceId": "wrkspc_1",
	}))
	.unwrap();
	a.validate().unwrap();
	assert_eq!(a.token_endpoint().to_string(), DEFAULT_TOKEN_ENDPOINT);
	assert_eq!(a.workspace_id.as_deref(), Some("wrkspc_1"));
	assert!(!a.restrict_file_access);

	let a: AnthropicWorkloadIdentityAuth = serde_json::from_value(json!({
		"identityTokenFile": "/token",
		"federationRuleId": "fdrl_1",
		"organizationId": "org",
		"serviceAccountId": "svac_1",
		"tokenEndpoint": "https://proxy.example.com/v1/oauth/token",
	}))
	.unwrap();
	assert_eq!(
		a.token_endpoint().to_string(),
		"https://proxy.example.com/v1/oauth/token"
	);

	let err = serde_json::from_value::<AnthropicWorkloadIdentityAuth>(json!({
		"identityTokenFile": "/token",
		"federationRuleId": "fdrl_1",
		"organizationId": "org",
		"serviceAccountId": "svac_1",
		"apiKey": "nope",
	}))
	.unwrap_err();
	assert!(err.to_string().contains("unknown field"), "{err}");
}

#[test]
fn validate_rejects_missing_settings() {
	let base = json!({
		"identityTokenFile": "/token",
		"federationRuleId": "fdrl_1",
		"organizationId": "org",
		"serviceAccountId": "svac_1",
	});
	for (field, value, want) in [
		(
			"identityTokenFile",
			json!(""),
			"identityTokenFile must be set",
		),
		(
			"federationRuleId",
			json!(" "),
			"federationRuleId must be set",
		),
		("organizationId", json!(""), "organizationId must be set"),
		(
			"serviceAccountId",
			json!(""),
			"serviceAccountId must be set",
		),
		("workspaceId", json!(""), "workspaceId must not be empty"),
		(
			"tokenEndpoint",
			json!("/v1/oauth/token"),
			"tokenEndpoint must be an http or https URL",
		),
	] {
		let mut cfg = base.clone();
		cfg[field] = value;
		let a: AnthropicWorkloadIdentityAuth = serde_json::from_value(cfg).unwrap();
		let err = a.validate().unwrap_err().to_string();
		assert!(err.contains(want), "{field}: {err}");
	}
}

#[test]
fn refresh_schedule_matches_sdks() {
	// A one-hour token is cached until 30s before expiry and refreshed from 120s before.
	let ttl = Duration::from_secs(3600) - MANDATORY_REFRESH_BEFORE_EXPIRY;
	assert_eq!(ttl - refresh_window(ttl), Duration::from_secs(3600 - 120));
	// Short-lived tokens refresh halfway through their cached lifetime.
	assert_eq!(
		refresh_window(Duration::from_secs(30)),
		Duration::from_secs(15)
	);
}

#[tokio::test]
async fn exchanges_identity_token_and_caches_access_token() {
	let mock = mock_token_endpoint(token_response("sk-ant-oat01-first", 3600)).await;
	let file = identity_token_file("identity-jwt-1\n");
	let mut auth = auth(&mock, &file);
	auth.workspace_id = Some("wrkspc_test".into());
	let cache = test_cache();
	let client = policy_client();

	let token = get_token(&cache, &client, &auth, None).await.unwrap();
	assert_eq!(token.expose_secret(), "sk-ant-oat01-first");

	// A rotated identity token is not exchanged while the cached access token is fresh.
	rewrite(&file, "identity-jwt-2");
	let token = get_token(&cache, &client, &auth, None).await.unwrap();
	assert_eq!(token.expose_secret(), "sk-ant-oat01-first");

	assert_eq!(
		sent_bodies(&mock).await,
		vec![json!({
			"grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
			"assertion": "identity-jwt-1",
			"federation_rule_id": "fdrl_test",
			"organization_id": "00000000-0000-0000-0000-000000000000",
			"service_account_id": "svac_test",
			"workspace_id": "wrkspc_test",
		})]
	);
}

#[tokio::test]
async fn rereads_identity_token_file_on_each_exchange() {
	// expires_in within the mandatory refresh margin, so nothing is cached.
	let mock = mock_token_endpoint(token_response("sk-ant-oat01-short", 30)).await;
	let file = identity_token_file("identity-jwt-1");
	let auth = auth(&mock, &file);
	let cache = test_cache();
	let client = policy_client();

	get_token(&cache, &client, &auth, None).await.unwrap();
	rewrite(&file, "identity-jwt-2");
	get_token(&cache, &client, &auth, None).await.unwrap();

	let assertions: Vec<_> = sent_bodies(&mock)
		.await
		.into_iter()
		.map(|b| b["assertion"].as_str().unwrap().to_string())
		.collect();
	assert_eq!(assertions, ["identity-jwt-1", "identity-jwt-2"]);
	// workspace_id is omitted when unset.
	assert!(sent_bodies(&mock).await[0].get("workspace_id").is_none());
}

#[tokio::test]
async fn separate_settings_get_separate_tokens() {
	let mock = mock_token_endpoint(token_response("sk-ant-oat01-x", 3600)).await;
	let file = identity_token_file("identity-jwt");
	let first = auth(&mock, &file);
	let mut second = auth(&mock, &file);
	second.federation_rule_id = "fdrl_other".into();
	let cache = test_cache();
	let client = policy_client();

	get_token(&cache, &client, &first, None).await.unwrap();
	get_token(&cache, &client, &second, None).await.unwrap();
	get_token(&cache, &client, &first, None).await.unwrap();
	assert_eq!(sent_bodies(&mock).await.len(), 2);
}

#[tokio::test]
async fn inserts_bearer_token_without_api_key_rewrite() {
	let mut req = ::http::Request::new(Body::empty());
	insert_token(&mut req, &SecretString::from("sk-ant-oat01-abc")).unwrap();
	let value = &req.headers()[AUTHORIZATION];
	assert_eq!(value, "Bearer sk-ant-oat01-abc");
	assert!(value.is_sensitive());
	assert!(
		req
			.extensions()
			.get::<AppliedBackendAuthLocation>()
			.is_some_and(|l| l.explicit)
	);
}

#[rstest::rstest]
#[case::invalid_grant(400, true)]
#[case::unauthorized(401, true)]
#[case::rate_limited(429, false)]
#[case::unavailable(503, false)]
#[tokio::test]
async fn classifies_token_endpoint_errors(#[case] status: u16, #[case] local: bool) {
	let mock = mock_token_endpoint(
		ResponseTemplate::new(status).set_body_json(json!({"error": "invalid_grant"})),
	)
	.await;
	let file = identity_token_file("identity-jwt");
	let err = get_token(&test_cache(), &policy_client(), &auth(&mock, &file), None)
		.await
		.unwrap_err();
	assert_eq!(matches!(err, BackendAuthError::Local(_)), local, "{err}");
	assert!(err.to_string().contains(&status.to_string()), "{err}");
}

#[rstest::rstest]
#[case::missing_expires_in(json!({"access_token": "sk-ant-oat01-x"}), "missing expires_in")]
#[case::empty_token(json!({"access_token": "", "expires_in": 60}), "empty access_token")]
#[case::wrong_token_type(
	json!({"access_token": "sk-ant-oat01-x", "token_type": "MAC", "expires_in": 60}),
	"unsupported token_type"
)]
#[tokio::test]
async fn rejects_unusable_token_responses(#[case] body: serde_json::Value, #[case] want: &str) {
	let mock = mock_token_endpoint(ResponseTemplate::new(200).set_body_json(body)).await;
	let file = identity_token_file("identity-jwt");
	let err = get_token(&test_cache(), &policy_client(), &auth(&mock, &file), None)
		.await
		.unwrap_err();
	assert!(
		matches!(err, BackendAuthError::CredentialProvider(_)),
		"{err}"
	);
	assert!(err.to_string().contains(want), "{err}");
}

#[tokio::test]
async fn identity_token_file_problems_are_local_errors() {
	let mock = mock_token_endpoint(token_response("sk-ant-oat01-x", 3600)).await;
	let client = policy_client();

	let empty = identity_token_file("  \n");
	let err = get_token(&test_cache(), &client, &auth(&mock, &empty), None)
		.await
		.unwrap_err();
	assert!(matches!(err, BackendAuthError::Local(_)), "{err}");
	assert!(err.to_string().contains("is empty"), "{err}");

	let missing = identity_token_file("identity-jwt");
	let mut missing_auth = auth(&mock, &missing);
	missing_auth.identity_token_file = missing.path().with_extension("missing");
	let err = get_token(&test_cache(), &client, &missing_auth, None)
		.await
		.unwrap_err();
	assert!(matches!(err, BackendAuthError::Local(_)), "{err}");

	assert!(sent_bodies(&mock).await.is_empty());
}

#[tokio::test]
async fn enforces_file_access_when_restricted() {
	let mock = mock_token_endpoint(token_response("sk-ant-oat01-x", 3600)).await;
	let file = identity_token_file("identity-jwt");
	let auth = auth(&mock, &file);
	let deny = FileAccess {
		allow: vec![],
		deny: vec![file.path().parent().unwrap().to_path_buf()],
	};

	let err = get_token(&test_cache(), &policy_client(), &auth, Some(&deny))
		.await
		.unwrap_err();
	assert!(matches!(err, BackendAuthError::Local(_)), "{err:#}");
	assert!(format!("{err:#}").contains("fileAccess"), "{err:#}");
	assert!(sent_bodies(&mock).await.is_empty());

	get_token(
		&test_cache(),
		&policy_client(),
		&auth,
		Some(&FileAccess::default()),
	)
	.await
	.unwrap();
}
