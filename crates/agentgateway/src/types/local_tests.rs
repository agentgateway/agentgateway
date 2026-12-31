use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use secrecy::SecretString;

use crate::llm::{AIProvider, NamedAIProvider};
use crate::serdes::FileInlineOrRemote;
use crate::types::agent::{
	Backend, BackendTrafficPolicy, BindProtocol, ListenerTarget, PathMatch, PolicyPhase,
	PolicyTarget, PolicyType, ResourceName, RouteBackendTarget, SimpleBackendReference, Target,
	TrafficPolicy,
};
use crate::types::local::NormalizedLocalConfig;
use crate::*;

#[test]
fn merged_prompt_guards_validate_streaming_scopes() {
	let streaming: llm::policy::PromptGuard = serde_json::from_value(serde_json::json!({
		"streaming": "Enabled", "response": [{"regex": {"rules": []}}]
	}))
	.unwrap();
	let tools: llm::policy::PromptGuard = serde_json::from_value(serde_json::json!({
		"response": [{"regex": {"rules": []}, "scope": ["toolInput"]}]
	}))
	.unwrap();
	for (shared, model) in [(streaming.clone(), tools.clone()), (tools, streaming)] {
		let err = super::merge_prompt_guards(Some(shared), Some(model)).unwrap_err();
		assert!(
			err
				.to_string()
				.contains("streaming response guards only support the messages scope")
		);
	}
}

const TEST_OIDC_JWKS: &str = r#"{"keys":[{"use":"sig","kty":"EC","kid":"kid-1","crv":"P-256","alg":"ES256","x":"WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk","y":"xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"}]}"#;

struct ClearTracingEnv {
	_guard: tokio::sync::MutexGuard<'static, ()>,
	values: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl ClearTracingEnv {
	fn new() -> Self {
		let guard = crate::config::lock_env_for_tests();
		let keys = [
			"OTLP_ENDPOINT",
			"OTLP_HEADERS",
			"OTLP_PROTOCOL",
			"OTEL_EXPORTER_OTLP_ENDPOINT",
			"OTEL_EXPORTER_OTLP_HEADERS",
			"OTEL_EXPORTER_OTLP_PROTOCOL",
			"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
			"OTEL_EXPORTER_OTLP_TRACES_HEADERS",
			"OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
		];
		let values = keys
			.into_iter()
			.map(|key| {
				let value = std::env::var_os(key);
				unsafe {
					std::env::remove_var(key);
				}
				(key, value)
			})
			.collect();
		Self {
			_guard: guard,
			values,
		}
	}
}

impl Drop for ClearTracingEnv {
	fn drop(&mut self) {
		for (key, value) in &self.values {
			match value {
				Some(value) => unsafe {
					std::env::set_var(key, value);
				},
				None => unsafe {
					std::env::remove_var(key);
				},
			}
		}
	}
}

fn test_client() -> client::Client {
	client::Client::new(
		&client::Config {
			resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
			resolver_opts: hickory_resolver::config::ResolverOpts::default(),
			max_ttl: None,
		},
		None,
		BackendConfig::default(),
		None,
	)
}

fn test_config() -> crate::Config {
	let mut config = crate::config::parse_config("{}".to_string(), None).unwrap();
	config.oidc_cookie_encoder = Some(
		crate::http::sessionpersistence::Encoder::aes(
			"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
		)
		.expect("aes encoder"),
	);
	config
}

fn test_oidc_policy() -> super::FilterOrPolicy {
	super::FilterOrPolicy {
		oidc: Some(crate::http::oidc::LocalOidcConfig {
			issuer: "https://issuer.example.com".into(),
			discovery: None,
			authorization_endpoint: Some(
				"https://issuer.example.com/authorize"
					.parse()
					.expect("authorization endpoint"),
			),
			token_endpoint: Some(
				"https://issuer.example.com/token"
					.parse()
					.expect("token endpoint"),
			),
			token_endpoint_auth: None,
			jwks: Some(FileInlineOrRemote::Inline(TEST_OIDC_JWKS.to_string())),
			client_id: "client-id".into(),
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
		}),
		..Default::default()
	}
}

async fn normalize_test_policies(
	policies: Vec<super::LocalPolicy>,
) -> anyhow::Result<super::NormalizedLocalConfig> {
	let resources = crate::resource_manager::ResourceFetcher::direct(test_client());
	super::convert(
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		&test_config(),
		super::LocalConfig {
			config: Arc::new(None),
			binds: vec![],
			frontend_policies: Default::default(),
			policies,
			workloads: vec![],
			services: vec![],
			backends: vec![],
			route_groups: vec![],
			gateways: None,
			routes: None,
			tcp_routes: None,
			llm: None,
			mcp: None,
			ui: None,
			api_keys: vec![],
		},
	)
	.await
}

async fn normalize_test_yaml(yaml: &str) -> anyhow::Result<NormalizedLocalConfig> {
	let resources = crate::resource_manager::ResourceFetcher::direct(test_client());
	NormalizedLocalConfig::from(
		&test_config(),
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		yaml,
	)
	.await
}

async fn normalize_test_config(yaml_str: &str) -> anyhow::Result<NormalizedLocalConfig> {
	let client = test_client();
	let resources = crate::resource_manager::ResourceFetcher::direct(client);
	let mut config = crate::config::parse_config(yaml_str.to_string(), None).unwrap();
	config.oidc_cookie_encoder = test_config().oidc_cookie_encoder;

	NormalizedLocalConfig::from(
		&config,
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		yaml_str,
	)
	.await
}

#[tokio::test]
async fn tls_cert_and_key_can_share_pem_bundle() {
	let mut bundle = tempfile::NamedTempFile::new().unwrap();
	bundle
		.write_all(include_bytes!(
			"../../../../examples/mcp-tls/certs/cert.pem"
		))
		.unwrap();
	bundle
		.write_all(include_bytes!("../../../../examples/mcp-tls/certs/key.pem"))
		.unwrap();

	let path = bundle.path().to_path_buf();
	super::LocalTLSServerConfig {
		cert: Some(path.clone()),
		key: Some(path),
		..Default::default()
	}
	.into_server_tls_config_with_resources(
		Default::default(),
		&crate::resource_manager::ResourceFetcher::files_only(),
	)
	.await
	.expect("certificate and private key should load from one PEM bundle");
}

fn selected_ai_provider(normalized: &NormalizedLocalConfig) -> Arc<NamedAIProvider> {
	let backend = normalized
		.backends
		.iter()
		.find(|backend| matches!(backend.backend, Backend::AI(_, _)))
		.expect("expected generated AI backend");
	let Backend::AI(_, ai) = &backend.backend else {
		panic!("expected generated AI backend");
	};
	let (provider, _handle) = ai
		.select_provider(None, |_| Some(1.0))
		.expect("expected selected provider");
	provider
}

fn assert_hostname_target(target: &Target, expected_host: &str, expected_port: u16) {
	match target {
		Target::Hostname(host, port) => {
			assert_eq!(host.as_str(), expected_host);
			assert_eq!(*port, expected_port);
		},
		other => panic!("expected hostname target, got {other:?}"),
	}
}

#[tokio::test]
async fn test_local_dynamic_backend_reference_uses_generated_backend() {
	let normalized = normalize_test_yaml(
		r#"
binds:
- port: 1080
  listeners:
  - routes:
    - backends:
      - dynamic: {}
"#,
	)
	.await
	.expect("dynamic backend should normalize");

	let route = &normalized.listener_routes[0].1[0];
	let RouteBackendTarget::Backend(backend_key) = &route.backends[0].target else {
		panic!("expected route backend target");
	};
	assert_eq!(
		backend_key,
		"/ns/name/bind/1080/listener-1080-0/default/route0/backend0"
	);

	let backend = normalized
		.backends
		.iter()
		.find_map(|backend| match &backend.backend {
			Backend::Dynamic(name, _) => Some(name),
			_ => None,
		})
		.expect("normalized dynamic backend");
	assert_eq!(
		backend.to_string(),
		"/ns/name/bind/1080/listener-1080-0/default/route0/backend0"
	);
}

#[tokio::test]
async fn test_local_dynamic_backend_target_expression_normalizes() {
	let normalized = normalize_test_yaml(
		r#"
binds:
- port: 1080
  listeners:
  - routes:
    - backends:
      - dynamic:
          target: extproc.workerTarget
"#,
	)
	.await
	.expect("dynamic backend with a target expression should normalize");

	let expr = normalized
		.backends
		.iter()
		.find_map(|backend| match &backend.backend {
			Backend::Dynamic(_, expr) => Some(expr.clone()),
			_ => None,
		})
		.expect("normalized dynamic backend")
		.expect("target expression should be set");
	assert_eq!(expr.original_expression, "extproc.workerTarget");
}

#[tokio::test]
async fn test_named_dynamic_backend_target_expression_normalizes() {
	let normalized = normalize_test_yaml(
		r#"
backends:
- name: worker
  dynamic:
    target: extproc.workerTarget
"#,
	)
	.await
	.expect("named dynamic backend with a target expression should normalize");

	let expr = normalized
		.backends
		.iter()
		.find_map(|backend| match &backend.backend {
			Backend::Dynamic(_, expr) => expr.as_ref(),
			_ => None,
		})
		.expect("named dynamic backend target expression should be set");
	assert_eq!(expr.original_expression, "extproc.workerTarget");
}

#[test]
fn test_local_backend_policies_reject_unknown_fields() {
	// serde(flatten) disables deny_unknown_fields on the outer struct, but the
	// flattened SimpleLocalBackendPolicies still rejects leftover unknown keys.
	let err = crate::serdes::yaml::from_str::<super::LocalBackendPolicies>("mcpAuthorizatoin: {}")
		.unwrap_err();
	assert!(err.to_string().contains("unknown field"), "{err}");
}

#[tokio::test]
async fn test_multiple_wildcard_binds_rejected() {
	let err = normalize_test_yaml(
		r#"
binds:
- mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
- mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
"#,
	)
	.await
	.expect_err("two wildcard binds should be rejected");
	assert!(
		err.to_string().contains("at most one wildcard bind"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_auto_bind_allows_tls_routes_and_one_explicit_tcp_listener() {
	let normalized = normalize_test_yaml(
		r#"
binds:
- port: 1080
  protocol: AUTO
  listeners:
  - protocol: HTTP
    routes:
    - backends:
      - dynamic: {}
  - protocol: TLS
    hostname: "*"
    tcpRoutes:
    - backends:
      - host: "127.0.0.1:1"
  - protocol: TCP
    tcpRoutes:
    - backends:
      - host: "127.0.0.1:2"
"#,
	)
	.await
	.expect("TLS passthrough and explicit TCP listener should normalize");
	assert_eq!(normalized.binds[0].protocol, BindProtocol::auto);
}

#[tokio::test]
async fn test_explicit_port_zero_counts_as_wildcard() {
	// `port: 0` on an internal bind is the same wildcard sentinel as omitting the port. A portless
	// wildcard plus an explicit `port: 0` wildcard must still be rejected as two wildcards.
	let err = normalize_test_yaml(
		r#"
binds:
- mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
- port: 0
  mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
"#,
	)
	.await
	.expect_err("port: 0 and a portless wildcard are both wildcards and should be rejected");
	assert!(
		err.to_string().contains("at most one wildcard bind"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_single_explicit_port_zero_wildcard_allowed() {
	// A lone `port: 0` internal bind is a valid wildcard and normalizes to the same `bind/wildcard`
	// key as a portless one.
	let normalized = normalize_test_yaml(
		r#"
binds:
- port: 0
  mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
"#,
	)
	.await
	.expect("a single port: 0 internal bind should normalize");
	assert!(
		normalized.binds.iter().any(|b| b.key == "bind/wildcard"),
		"expected a bind/wildcard key, got: {:?}",
		normalized.binds.iter().map(|b| &b.key).collect::<Vec<_>>()
	);
}

#[tokio::test]
async fn test_single_wildcard_bind_with_exact_internal_bind_allowed() {
	// One exact internal bind (port 443) plus one wildcard internal bind is valid: the exact
	// bind is matched by port, the wildcard serves everything else.
	normalize_test_yaml(
		r#"
binds:
- port: 443
  mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
- mode: internal
  listeners:
  - routes:
    - backends:
      - dynamic: {}
"#,
	)
	.await
	.expect("one wildcard bind alongside an exact internal bind should normalize");
}

async fn test_config_parsing(test_name: &str) {
	// Make it static
	super::STARTUP_TIMESTAMP.get_or_init(|| 0);
	let test_dir = Path::new("src/types/local_tests");
	let input_path = test_dir.join(format!("{}_config.yaml", test_name));

	let yaml_str = fs::read_to_string(&input_path).unwrap();
	let normalized = normalize_test_config(&yaml_str)
		.await
		.unwrap_or_else(|e| panic!("Failed to normalize config from: {:?} {e}", input_path));

	insta::with_settings!({
		description => format!("Config normalization test for {}: YAML -> LocalConfig -> NormalizedLocalConfig -> YAML", test_name),
		omit_expression => true,
		prepend_module_to_snapshot => false,
		snapshot_path => "local_tests",
		sort_maps => true,
	}, {
		insta::assert_yaml_snapshot!(format!("{}_normalized", test_name), normalized);
	});
}

#[tokio::test]
async fn test_basic_config() {
	test_config_parsing("basic").await;
}

#[tokio::test]
async fn test_ui_oidc_config() {
	test_config_parsing("ui_oidc").await;
}

#[tokio::test]
async fn test_ui_gateway_auth_config() {
	test_config_parsing("ui_gateway_auth").await;
}

#[tokio::test]
async fn test_spiffe_tls_config_normalizes() {
	// A SPIFFE-sourced HTTPS listener needs no cert/key files and should normalize without
	// contacting the Workload API (the connection is established lazily at runtime). SPIFFE must be enabled
	// (spiffe.endpoint) for a listener to reference it.
	normalize_test_config(
		r#"
config:
  spiffe:
    endpoint: unix:///run/spire/agent.sock
binds:
- port: 3000
  listeners:
  - protocol: HTTPS
    tls:
      spiffe: {}
    routes:
    - backends:
      - host: example.com:80
"#,
	)
	.await
	.expect("spiffe TLS listener should normalize");
}

// `spiffe` sources its own identity and negotiation profile, so combining it with cert/key/root,
// tls.mode, insecure, or the cipher/kx profile knobs must be rejected rather than silently ignored.
#[rstest::rstest]
#[case::listener_cert_key(
	r#"
binds:
- port: 3000
  listeners:
  - protocol: HTTPS
    tls:
      cert: examples/tls/certs/cert.pem
      key: examples/tls/certs/key.pem
      spiffe: {}
    routes:
    - backends:
      - host: example.com:80
"#,
	"mutually exclusive"
)]
#[case::listener_mode(
	r#"
binds:
- port: 3000
  listeners:
  - protocol: HTTPS
    tls:
      mode: dynamicCa
      spiffe: {}
    routes:
    - backends:
      - host: example.com:80
"#,
	"cannot be combined with tls.mode"
)]
#[case::listener_tls_profile(
	r#"
binds:
- port: 3000
  listeners:
  - protocol: HTTPS
    tls:
      spiffe: {}
      keyExchangeGroups:
      - X25519
    routes:
    - backends:
      - host: example.com:80
"#,
	"cipherSuites/minTLSVersion/maxTLSVersion/keyExchangeGroups"
)]
#[case::backend_insecure(
	r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        backendTLS:
          spiffe: {}
          insecure: true
      backends:
      - host: example.com:443
"#,
	"mutually exclusive"
)]
#[case::backend_key_exchange_groups(
	r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        backendTLS:
          spiffe: {}
          keyExchangeGroups:
          - X25519
      backends:
      - host: example.com:443
"#,
	"keyExchangeGroups"
)]
#[tokio::test]
async fn spiffe_rejected_incompatible_option(#[case] yaml: &str, #[case] expected_error: &str) {
	let err = normalize_test_config(yaml)
		.await
		.expect_err("incompatible SPIFFE option combination must be rejected");
	assert!(
		err.to_string().contains(expected_error),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_spiffe_backend_tls_config_normalizes() {
	// A SPIFFE-sourced upstream (backend) mTLS policy needs no cert/key files; the ClientConfig is
	// built lazily from the SPIFFE Workload API at connection time. SPIFFE must be enabled (spiffe.endpoint).
	normalize_test_config(
		r#"
config:
  spiffe:
    endpoint: unix:///run/spire/agent.sock
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        backendTLS:
          spiffe: {}
          subjectAltNames:
          - spiffe://example.org/ns/test/sa/upstream
      backends:
      - host: example.com:443
"#,
	)
	.await
	.expect("spiffe backend TLS should normalize");
}

#[tokio::test]
async fn test_mcp_config() {
	test_config_parsing("mcp").await;
}

#[tokio::test]
async fn test_named_mcp_backend_config() {
	test_config_parsing("named_mcp_backend").await;
}

#[tokio::test]
async fn mcp_target_reference_is_stable_across_reload() {
	let yaml = |targets: &[&str]| {
		let targets: String = targets
			.iter()
			.map(|n| format!("  - name: {n}\n    mcp:\n      host: http://{n}.example.com/mcp\n"))
			.collect();
		format!("mcp:\n  port: 3000\n  targets:\n{targets}")
	};
	let old = normalize_test_yaml(&yaml(&["jira"])).await.unwrap();
	let new = normalize_test_yaml(&yaml(&["docs", "jira"])).await.unwrap();

	let jira_ref = old
		.backends
		.iter()
		.find_map(|b| match &b.backend {
			Backend::MCP(_, mcp) => mcp.targets[0].spec.backend().cloned(),
			_ => None,
		})
		.unwrap();
	let SimpleBackendReference::Backend(key) = jira_ref else {
		panic!("expected a backend reference");
	};
	let resolved = new
		.backends
		.iter()
		.find(|b| b.backend.name() == key)
		.unwrap();
	let Backend::Opaque(_, target) = &resolved.backend else {
		panic!("expected an opaque backend");
	};
	assert_hostname_target(target, "jira.example.com", 80);
}

#[tokio::test]
async fn test_mcp_to_aws_backend_config() {
	test_config_parsing("mcp_to_aws_backend").await;
}

#[tokio::test]
async fn test_llm_config() {
	test_config_parsing("llm").await;
}

#[tokio::test]
async fn test_llm_simple_config() {
	test_config_parsing("llm_simple").await;
}

#[tokio::test]
async fn test_llm_provider_reference_config() {
	test_config_parsing("llm_provider_reference").await;
}

#[tokio::test]
async fn test_keyed_rate_limit_config() {
	test_config_parsing("keyed_rate_limit").await;
}

#[tokio::test]
async fn test_llm_virtual_model_config() {
	test_config_parsing("llm_virtual_model").await;
}

#[tokio::test]
async fn test_llm_virtual_model_failover_config() {
	test_config_parsing("llm_virtual_model_failover").await;
}

#[tokio::test]
async fn test_llm_virtual_model_conditional_config() {
	test_config_parsing("llm_virtual_model_conditional").await;
}

#[tokio::test]
async fn test_backend_auth_credentials_config() {
	test_config_parsing("backend_auth_credentials").await;
}

#[tokio::test]
async fn test_llm_conditional_virtual_model_requires_fallback_last() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: concrete
    provider: openAI
  virtualModels:
  - name: smart
    routing:
      conditional:
        targets:
        - model: concrete
        - when: json(request.body).route == "fast"
          model: concrete
"#,
	)
	.await
	.expect_err("fallback target must be last");
	assert!(
		err
			.to_string()
			.contains("virtual model smart conditional fallback target must be last"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_conditional_virtual_model_rejects_unknown_target() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: concrete
    provider: openAI
  virtualModels:
  - name: smart
    routing:
      conditional:
        targets:
        - model: missing
"#,
	)
	.await
	.expect_err("unknown target should fail");
	assert!(
		err
			.to_string()
			.contains("virtual model target missing does not match any llm.models entry"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_conditional_virtual_model_rejects_unknown_target_before_expression_compile() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: concrete
    provider: openAI
  virtualModels:
  - name: smart
    routing:
      conditional:
        targets:
        - model: concrete
  - name: simple
    routing:
      conditional:
        targets:
        - when: json(request.body).route == "legacy"
          model: concrete
        - model: missing
"#,
	)
	.await
	.expect_err("unknown target should fail before expression compilation");
	assert!(
		err
			.to_string()
			.contains("virtual model target missing does not match any llm.models entry"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_model_rejects_multiple_wildcards() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: '*foo*'
    provider: openAI
"#,
	)
	.await
	.expect_err("model name with multiple wildcards should fail");
	assert!(
		err
			.to_string()
			.contains("model name wildcard may only appear once: '*foo*'"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_model_rejects_middle_wildcard() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: foo*bar
    provider: openAI
"#,
	)
	.await
	.expect_err("model name with middle wildcard should fail");
	assert!(
		err
			.to_string()
			.contains("model name wildcard must be either at the beginning or the end: 'foo*bar'"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_model_accepts_stable_id() {
	normalize_test_config(
		r#"
llm:
  models:
  - id: 4f8572ff-20c4-49c1-b7c3-d1519ad1e860
    name: ollama/*
    provider: ollama
"#,
	)
	.await
	.expect("model id should be accepted");
}

#[tokio::test]
async fn test_llm_model_accepts_display_name() {
	normalize_test_config(
		r#"
llm:
  models:
  - name: "*"
    displayName: Gemini (us-east5)
    provider: ollama
"#,
	)
	.await
	.expect("model displayName should be accepted");
}

#[tokio::test]
async fn test_llm_model_preset_without_default_endpoint_requires_base_url() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - name: "@cf/*"
    provider: workersai
"#,
	)
	.await
	.expect_err("workersai without baseUrl should fail");
	assert!(
		err.to_string().contains("must set params.baseUrl"),
		"{err:?}"
	);

	normalize_test_config(
		r#"
llm:
  models:
  - name: "@cf/*"
    provider: workersai
    params:
      baseUrl: https://api.cloudflare.com/client/v4/accounts/acct/ai/v1
"#,
	)
	.await
	.expect("workersai with baseUrl should be accepted");
}

#[tokio::test]
async fn test_llm_model_rejects_duplicate_id() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - id: shared
    name: ollama/*
    provider: ollama
  - id: shared
    name: openai/*
    provider: openAI
"#,
	)
	.await
	.expect_err("duplicate model id should fail");
	assert!(
		err
			.to_string()
			.contains("llm.models contains duplicate model id: shared"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_model_rejects_empty_id() {
	let err = normalize_test_config(
		r#"
llm:
  models:
  - id: ""
    name: ollama/*
    provider: ollama
"#,
	)
	.await
	.expect_err("empty model id should fail");
	assert!(
		err
			.to_string()
			.contains("llm.models model id cannot be empty"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_llm_weighted_virtual_model_allows_authorized_target() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: concrete
    provider: openAI
    authorization:
      rules:
      - 'request.headers["x-user"] == "admin"'
  virtualModels:
  - name: smart
    routing:
      weighted:
        targets:
        - model: concrete
"#,
	)
	.await
	.expect("weighted target authorization should be preserved on selected target");

	let routes = &normalized.listener_routes[0].1;
	let llm_route = routes
		.iter()
		.find(|route| route.key == "llm:request")
		.expect("expected single LLM request route");
	assert!(
		llm_route.llm_router.is_none(),
		"LLM request route should route through the LLMRouter backend"
	);
	assert!(
		llm_route
			.backends
			.iter()
			.any(|backend| matches!(&backend.target, RouteBackendTarget::Backend(name) if name.as_str() == "/llm:router")),
		"LLM request route should target the LLMRouter backend"
	);
	assert!(
		normalized
			.backends
			.iter()
			.any(|backend| matches!(&backend.backend, Backend::LLMRouter(name, _) if name.name.as_str() == "llm:router")),
		"normalized config should contain the LLMRouter backend"
	);
}

#[tokio::test]
async fn test_llm_conditional_virtual_model_allows_authorized_internal_target() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: concrete
    visibility: internal
    provider: openAI
    authorization:
      rules:
      - 'request.headers["x-user"] == "admin"'
  virtualModels:
  - name: smart
    routing:
      conditional:
        targets:
        - model: concrete
"#,
	)
	.await
	.expect("conditional virtual model should preserve target authorization");

	let routes = &normalized.listener_routes[0].1;
	assert!(
		!routes
			.iter()
			.any(|route| route.key.contains("model:concrete")),
		"internal concrete model should not have a direct route"
	);
	let llm_route = routes
		.iter()
		.find(|route| route.key == "llm:request")
		.expect("expected single LLM request route");
	assert!(
		llm_route.llm_router.is_none(),
		"LLM request route should route through the LLMRouter backend"
	);
	assert!(
        llm_route
            .backends
            .iter()
            .any(|backend| matches!(&backend.target, RouteBackendTarget::Backend(name) if name.as_str() == "/llm:router")),
        "LLM request route should target the LLMRouter backend"
    );
	assert!(
        normalized
            .backends
            .iter()
            .any(|backend| matches!(&backend.backend, Backend::LLMRouter(name, _) if name.name.as_str() == "llm:router")),
        "normalized config should contain the LLMRouter backend"
    );
	assert!(
		!routes
			.iter()
			.any(|route| route.key.contains("virtual-model")),
		"virtual model routing should not generate HTTP routes"
	);
}

#[tokio::test]
async fn test_llm_custom_provider_config() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: local-custom
    provider:
      custom:
        formats:
        - type: completions
        - type: messages
          path: /api/messages
    params:
      model: upstream-custom
      baseUrl: http://custom.example.com:8080
"#,
	)
	.await
	.expect("custom LLM provider should normalize");

	let provider = selected_ai_provider(&normalized);
	let AIProvider::Custom(custom_provider) = &provider.provider else {
		panic!("expected custom provider");
	};
	assert_eq!(
		custom_provider.model_override.as_deref(),
		Some("upstream-custom")
	);
	assert_eq!(provider.path_prefix.as_deref(), Some("/"));
	assert!(custom_provider.formats.iter().any(|format| format.format
		== crate::llm::custom::ProviderFormat::Messages
		&& format.path.as_deref() == Some("/api/messages")));
	assert_hostname_target(
		provider
			.host_override
			.as_ref()
			.expect("expected host override"),
		"custom.example.com",
		8080,
	);
}

#[tokio::test]
async fn test_llm_openai_inline_moderation_config() {
	let normalized = normalize_test_yaml(
		r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - ai:
          name: openai
          provider:
            openAI:
              model: gpt-5
              moderation:
                policy:
                  input:
                    mode: block
                  output:
                    mode: score
"#,
	)
	.await
	.expect("OpenAI inline moderation config should normalize");

	let provider = selected_ai_provider(&normalized);
	let AIProvider::OpenAI(openai_provider) = &provider.provider else {
		panic!("expected OpenAI provider");
	};
	let moderation = openai_provider
		.moderation
		.as_ref()
		.expect("expected inline moderation config");
	assert_eq!(moderation.model.as_str(), "omni-moderation-latest");
	let policy = moderation
		.policy
		.as_ref()
		.expect("expected moderation policy");
	assert_eq!(
		policy.input.as_ref().map(|config| config.mode),
		Some(crate::llm::openai::ModerationMode::Block)
	);
	assert_eq!(
		policy.output.as_ref().map(|config| config.mode),
		Some(crate::llm::openai::ModerationMode::Score)
	);
}

#[tokio::test]
async fn test_llm_synthetic_provider_defaults_do_not_override_host_override() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: hosted-groq
    provider: groq
    params:
      hostOverride: proxy.example.com:8443
      pathPrefix: /proxy/openai
"#,
	)
	.await
	.expect("synthetic LLM provider should normalize with explicit host override");

	let provider = selected_ai_provider(&normalized);
	assert!(matches!(provider.provider, AIProvider::Custom(_)));
	assert_hostname_target(
		provider
			.host_override
			.as_ref()
			.expect("expected host override"),
		"proxy.example.com",
		8443,
	);
	assert_eq!(provider.path_prefix.as_deref(), Some("/proxy/openai"));
}

#[tokio::test]
async fn test_llm_base_url_does_not_override_explicit_path_prefix() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: proxied-groq
    provider: groq
    params:
      baseUrl: https://api.groq.com/openai/v1
      pathPrefix: /gateway/openai
"#,
	)
	.await
	.expect("synthetic LLM provider should normalize with explicit path prefix");

	let provider = selected_ai_provider(&normalized);
	assert!(matches!(provider.provider, AIProvider::Custom(_)));
	assert_hostname_target(
		provider
			.host_override
			.as_ref()
			.expect("expected host override"),
		"api.groq.com",
		443,
	);
	assert_eq!(provider.path_prefix.as_deref(), Some("/gateway/openai"));
}

#[tokio::test]
async fn test_llm_base_url_does_not_override_explicit_host_override() {
	let normalized = normalize_test_config(
		r#"
llm:
  models:
  - name: proxied-fireworks
    provider: fireworks
    params:
      baseUrl: https://api.fireworks.ai/inference/v1
      hostOverride: proxy.example.com:8443
"#,
	)
	.await
	.expect("synthetic LLM provider should normalize with explicit host override");

	let provider = selected_ai_provider(&normalized);
	assert!(matches!(provider.provider, AIProvider::Custom(_)));
	assert_hostname_target(
		provider
			.host_override
			.as_ref()
			.expect("expected host override"),
		"proxy.example.com",
		8443,
	);
	assert_eq!(provider.path_prefix.as_deref(), Some("/inference/v1"));
}

#[tokio::test]
async fn test_mcp_simple_config() {
	test_config_parsing("mcp_simple").await;
}

#[tokio::test]
async fn test_mcp_endpoints_config() {
	test_config_parsing("mcp_endpoints").await;
}

#[tokio::test]
async fn test_llm_mcp_same_port_is_rejected() {
	let err = normalize_test_yaml(
		r#"
llm:
  port: 3000
  models:
  - name: gpt-4
    provider: openAI
mcp:
  port: 3000
  targets:
  - name: time
    stdio:
      cmd: uvx
"#,
	)
	.await
	.expect_err("same-port LLM and MCP should be rejected");
	assert!(
		err
			.to_string()
			.contains("top-level llm and mcp cannot use the same port 3000"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_gateway_bind_address_is_per_gateway() {
	let normalized = normalize_test_yaml(
		r#"
gateways:
  private:
    port: 3000
    bindAddress: 127.0.0.1
  shared:
    port: 4000
    bindAddress: 0.0.0.0
    listeners:
    - name: first
      hostname: first.example.com
    - name: second
      hostname: second.example.com
"#,
	)
	.await
	.expect("gateways with different bind addresses should normalize");
	assert_eq!(normalized.binds.len(), 2);
	let private = normalized
		.binds
		.iter()
		.find(|b| b.address.port() == 3000)
		.unwrap();
	let shared = normalized
		.binds
		.iter()
		.find(|b| b.address.port() == 4000)
		.unwrap();
	assert_eq!(private.address, "127.0.0.1:3000".parse().unwrap());
	assert_eq!(shared.address, "0.0.0.0:4000".parse().unwrap());
	assert_eq!(shared.listeners.iter().count(), 2);
}

#[tokio::test]
async fn test_gateway_bind_address_rejects_invalid_ip() {
	let err =
		normalize_test_yaml("gateways:\n  private:\n    port: 3000\n    bindAddress: localhost\n")
			.await
			.expect_err("bindAddress must be an IP address");
	assert!(err.to_string().contains("IP address"), "{err:?}");
}

#[tokio::test]
async fn test_gateways_attach_llm_mcp_and_ui_to_one_listener() {
	let normalized = normalize_test_yaml(&format!(
		r#"
gateways:
  public:
    port: 3000
llm:
  gateways: public
  pathPrefix: /openai/
  models:
  - name: gpt-4
    provider: openAI
mcp:
  gateways: [public]
  targets:
  - name: time
    stdio:
      cmd: uvx
ui:
  basePath: /gateway
  gateways: [public]
  policies:
    oidc:
      issuer: https://issuer.example.com
      authorizationEndpoint: https://issuer.example.com/authorize
      tokenEndpoint: https://issuer.example.com/token
      jwks: '{TEST_OIDC_JWKS}'
      clientId: client-id
      clientSecret: client-secret
      redirectURI: http://localhost:3000/gateway/oauth/callback
"#,
	))
	.await
	.expect("gateway-attached LLM, MCP, and UI should normalize");

	assert_eq!(
		serde_json::to_value(&normalized.runtime_config).unwrap()["endpoints"],
		serde_json::json!({
			"llm": { "kind": "sameOrigin", "port": 3000, "basePath": "/gateway/openai" },
			"mcp": { "kind": "sameOrigin", "port": 3000, "basePath": "/gateway" }
		})
	);
	assert_eq!(normalized.binds.len(), 1);
	assert_eq!(normalized.binds[0].address.port(), 3000);
	assert_eq!(
		normalized.binds[0]
			.listeners
			.iter()
			.map(|listener| listener.key.as_str())
			.collect::<Vec<_>>(),
		vec!["gateway/public"],
	);

	let routes = normalized
		.listener_routes
		.iter()
		.find(|(listener, _)| listener.as_str() == "gateway/public")
		.map(|(_, routes)| routes)
		.expect("public gateway listener routes");
	assert!(
		routes
			.iter()
			.any(|route| route.key.as_str() == "gateway/public/llm:request")
	);
	let mcp_route = routes
		.iter()
		.find(|route| route.key.as_str() == "gateway/public/mcp:default")
		.expect("MCP route");
	assert_eq!(
		mcp_route
			.matches
			.iter()
			.map(|route_match| match &route_match.path {
				PathMatch::PathPrefix(path) => path.as_str(),
				other => panic!("expected path prefix match, got {other:?}"),
			})
			.collect::<Vec<_>>(),
		vec!["/mcp", "/sse", "/.well-known"],
	);
	let ui_route = routes
		.iter()
		.find(|route| route.key.as_str() == "gateway/public/ui")
		.expect("UI route");
	assert!(ui_route.matches.iter().any(
		|route_match| matches!(&route_match.path, PathMatch::Exact(path) if path.as_str() == "/")
	));
	assert!(ui_route.matches.iter().any(
		|route_match| matches!(&route_match.path, PathMatch::PathPrefix(path) if path.as_str() == "/ui")
	));
	assert!(ui_route.matches.iter().any(
		|route_match| matches!(&route_match.path, PathMatch::PathPrefix(path) if path.as_str() == "/api/budgets")
	));
	assert!(ui_route.matches.iter().any(
		|route_match| matches!(&route_match.path, PathMatch::Exact(path) if path.as_str() == "/oauth/callback")
	));
	assert!(
		ui_route
			.inline_policies
			.iter()
			.any(|policy| matches!(policy, TrafficPolicy::Oidc(_)))
	);
	assert!(normalized.backends.iter().any(|backend| {
		matches!(&backend.backend, Backend::Internal(name, _) if name.name.as_str() == "ui")
	}));
}

#[tokio::test]
async fn test_ui_oidc_under_base_path() {
	let normalized = normalize_test_yaml(&format!(
		r#"
gateways:
  default:
    port: 3000
ui:
  basePath: /team/agw
  policies:
    oidc:
      issuer: https://issuer.example.com
      authorizationEndpoint: https://issuer.example.com/authorize
      tokenEndpoint: https://issuer.example.com/token
      jwks: '{TEST_OIDC_JWKS}'
      clientId: client-id
      clientSecret: client-secret
      redirectURI: https://tools.example.com/team/agw/oauth/callback
"#
	))
	.await
	.expect("UI under a base path should normalize");

	let ui_route = normalized
		.listener_routes
		.iter()
		.flat_map(|(_, routes)| routes)
		.find(|route| route.key.as_str() == "gateway/default/ui")
		.expect("UI route");
	assert!(ui_route.matches.iter().any(
		|route_match| matches!(&route_match.path, PathMatch::Exact(path) if path.as_str() == "/oauth/callback")
	));
	assert!(normalized.backends.iter().any(|backend| matches!(
		&backend.backend,
		Backend::Internal(_, crate::types::local::InternalBackend::Ui { base_path }) if base_path == "/team/agw"
	)));
	let oidc = ui_route
		.inline_policies
		.iter()
		.find_map(|policy| match policy {
			TrafficPolicy::Oidc(oidc) => Some(oidc.clone().into_policy_inners()),
			_ => None,
		})
		.expect("UI OIDC policy");
	let crate::http::oidc::OidcAuthentication::Valid(oidc) = &*oidc[0].pol else {
		panic!("UI OIDC policy is invalid");
	};
	assert_eq!(oidc.redirect_uri.callback_path.path(), "/oauth/callback");
	assert_eq!(
		oidc.login.as_ref().and_then(|v| v.redirect.as_deref()),
		Some("/team/agw/ui/login")
	);
	assert_eq!(
		oidc.logout.as_ref().and_then(|v| v.redirect.as_deref()),
		Some("/team/agw/ui/login")
	);
}

#[tokio::test]
async fn test_default_gateway_is_implicit_for_attached_surfaces_and_routes() {
	let normalized = normalize_test_yaml(&format!(
		r#"
gateways:
  default:
    port: 3000
routes:
- name: app
  matches:
  - path:
      exact: /app
  backends:
  - host: example.com:80
llm:
  models:
  - name: gpt-4
    provider: openAI
mcp:
  targets:
  - name: time
    stdio:
      cmd: uvx
ui:
  policies:
    oidc:
      issuer: https://issuer.example.com
      authorizationEndpoint: https://issuer.example.com/authorize
      tokenEndpoint: https://issuer.example.com/token
      jwks: '{TEST_OIDC_JWKS}'
      clientId: client-id
      clientSecret: client-secret
      redirectURI: http://localhost:3000/oauth/callback
"#,
	))
	.await
	.expect("default gateway should be implicit");

	assert_eq!(normalized.binds.len(), 1);
	assert_eq!(normalized.binds[0].address.port(), 3000);
	let routes = normalized
		.listener_routes
		.iter()
		.find(|(listener, _)| listener.as_str() == "gateway/default")
		.map(|(_, routes)| routes)
		.expect("default gateway listener routes");
	assert!(
		routes
			.iter()
			.any(|route| route.key.as_str() == "gateway/default/default/app")
	);
	assert!(
		routes
			.iter()
			.any(|route| route.key.as_str() == "gateway/default/llm:request")
	);
	assert!(
		routes
			.iter()
			.any(|route| route.key.as_str() == "gateway/default/mcp:default")
	);
	assert!(
		routes
			.iter()
			.any(|route| route.key.as_str() == "gateway/default/ui")
	);
}

#[tokio::test]
async fn test_explicit_llm_mcp_ports_take_precedence_over_default_gateway() {
	let normalized = normalize_test_yaml(
		r#"
gateways:
  default:
    port: 8080
llm:
  port: 4000
  models:
  - name: gpt-4
    provider: openAI
mcp:
  port: 3000
  targets:
  - name: time
    stdio:
      cmd: uvx
"#,
	)
	.await
	.expect("explicit LLM/MCP ports should stay port-bound");

	assert_eq!(
		normalized
			.binds
			.iter()
			.map(|bind| bind.address.port())
			.collect::<Vec<_>>(),
		vec![8080, 4000, 3000],
	);
	assert!(normalized.listener_routes.iter().any(|(listener, routes)| {
		listener.as_str() == "llm"
			&& routes
				.iter()
				.any(|route| route.key.as_str() == "llm:request")
	}));
	assert!(normalized.listener_routes.iter().any(|(listener, routes)| {
		listener.as_str() == "mcp"
			&& routes
				.iter()
				.any(|route| route.key.as_str() == "mcp:default")
	}));
}

#[tokio::test]
async fn test_llm_gateways_preserves_route_policies() {
	let normalized = normalize_test_yaml(
		r#"
gateways:
  public:
    port: 3000
llm:
  gateways: [public]
  policies:
    authorization:
      rules:
      - 'request.path == "/"'
  models:
  - name: gpt-4
    provider: openAI
"#,
	)
	.await
	.expect("llm.gateways should allow route-level llm.policies");

	let llm_route = normalized
		.listener_routes
		.iter()
		.find(|(listener, _)| listener.as_str() == "gateway/public")
		.and_then(|(_, routes)| {
			routes
				.iter()
				.find(|route| route.key.as_str() == "gateway/public/llm:request")
		})
		.expect("gateway-attached LLM route");
	assert!(
		llm_route
			.inline_policies
			.iter()
			.any(|policy| matches!(policy, TrafficPolicy::Authorization(_)))
	);
}

#[tokio::test]
async fn test_llm_policies_retry() {
	let normalized = normalize_test_yaml(
		r#"
gateways:
  public:
    port: 3000
llm:
  gateways: [public]
  policies:
    retry:
      attempts: 2
      codes: [429]
      backoff: 5s
  models:
  - name: gpt-4
    provider: openAI
"#,
	)
	.await
	.expect("llm.policies should accept retry");

	let llm_route = normalized
		.listener_routes
		.iter()
		.find(|(listener, _)| listener.as_str() == "gateway/public")
		.and_then(|(_, routes)| {
			routes
				.iter()
				.find(|route| route.key.as_str() == "gateway/public/llm:request")
		})
		.expect("gateway-attached LLM route");
	let retry = llm_route
		.inline_policies
		.iter()
		.find_map(|policy| match policy {
			TrafficPolicy::Retry(p) => Some(p),
			_ => None,
		})
		.expect("retry policy on LLM route");
	assert_eq!(retry.attempts, 2);
	assert_eq!(retry.backoff, Some(std::time::Duration::from_secs(5)));
	assert_eq!(&*retry.codes, &[::http::StatusCode::TOO_MANY_REQUESTS]);
}

#[tokio::test]
async fn test_ui_policies_rejects_non_ui_policy() {
	for field in ["ai", "requestHeaderModifier", "responseHeaderModifier"] {
		let err = normalize_test_yaml(&format!(
			r#"
gateways:
  public:
    port: 3000
ui:
  gateways: [public]
  policies:
    {field}: {{}}
"#,
		))
		.await
		.expect_err("ui.policies should reject non-UI policies");

		assert!(
			err
				.to_string()
				.contains(&format!("unknown field `{field}`")),
			"{err:?}"
		);
	}
}

#[tokio::test]
async fn test_local_mcp_target_name_wiring_rejects_plus() {
	let yaml = r#"
mcp:
  targets:
  - name: "bad+name"
    stdio:
      cmd: echo
"#;
	normalize_test_yaml(yaml)
		.await
		.expect_err("MCP target name containing '+' should be rejected");
}

#[tokio::test]
async fn test_local_mcp_target_name_wiring_rejects_underscore() {
	let yaml = r#"
mcp:
  targets:
  - name: "bad_name"
    stdio:
      cmd: echo
"#;
	normalize_test_yaml(yaml)
		.await
		.expect_err("MCP target name containing '_' should be rejected");
}

#[tokio::test]
async fn test_local_mcp_target_condition_requires_multiplexing() {
	let err = normalize_test_yaml(
		r#"
mcp:
  targets:
  - name: only
    condition: 'true'
    stdio:
      cmd: echo
"#,
	)
	.await
	.expect_err("a condition on a single MCP target should be rejected");
	assert!(
		err
			.to_string()
			.contains("mcp target condition requires at least two configured targets"),
		"{err:?}"
	);
}

#[tokio::test]
async fn test_local_mcp_stdio_target_rejects_policies() {
	let yaml = r#"
mcp:
  targets:
  - name: everything
    stdio:
      cmd: echo
    policies:
      backendTLS: {}
"#;
	normalize_test_yaml(yaml)
		.await
		.expect_err("policies on a stdio MCP target should be rejected");
}

#[tokio::test]
async fn test_local_mcp_target_rejects_mcp_policies() {
	let guardrails_yaml = r#"
mcp:
  targets:
  - name: everything
    mcp:
      host: localhost:8080
    policies:
      mcpGuardrails:
        processors: []
"#;
	let err = normalize_test_yaml(guardrails_yaml)
		.await
		.expect_err("mcpGuardrails on an MCP target should be rejected");
	assert!(
		err.to_string().contains("mcpGuardrails"),
		"error should mention mcpGuardrails, got: {err}"
	);

	let authorization_yaml = r#"
mcp:
  targets:
  - name: everything
    mcp:
      host: localhost:8080
    policies:
      mcpAuthorization:
        rules:
        - 'mcp.tool.name == "echo"'
"#;
	let err = normalize_test_yaml(authorization_yaml)
		.await
		.expect_err("mcpAuthorization on an MCP target should be rejected");
	assert!(
		err.to_string().contains("mcpAuthorization"),
		"error should mention mcpAuthorization, got: {err}"
	);
}

#[tokio::test]
async fn test_aws_config() {
	test_config_parsing("aws").await;
}

#[tokio::test]
async fn test_gateway_config() {
	test_config_parsing("gateway").await;
}

#[tokio::test]
async fn test_inference_routing_requires_service_backend() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8000
        policies:
          inferenceRouting:
            endpointPicker:
              host: 127.0.0.1:9002
"#;

	let err = normalize_test_config(input).await.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("inferenceRouting is only supported on service route backends"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_inference_routing_service_backend_config() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - service:
          name: default/my-model
          port: 8000
        policies:
          inferenceRouting:
            endpointPicker:
              host: 127.0.0.1:9002
            destinationMode: passthrough
"#;

	normalize_test_config(input)
		.await
		.expect("service backends should allow inference routing");
}

#[tokio::test]
async fn test_session_affinity_service_backend_config() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - service:
          name: default/my-model
          port: 8000
        policies:
          sessionAffinity:
            source: request.headers["x-session-id"]
"#;

	let normalized = normalize_test_config(input)
		.await
		.expect("service backends should allow session affinity");
	let policies = &normalized.listener_routes[0].1[0].backends[0].inline_policies;
	assert!(
		policies
			.iter()
			.any(|policy| matches!(policy, BackendTrafficPolicy::SessionAffinity(_))),
		"expected a normalized session affinity policy"
	);
}

#[tokio::test]
async fn test_local_ext_authz_conditional_policy() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        extAuthz:
          conditional:
          - condition: request.path == "/admin"
            host: 127.0.0.1:9000
          - host: 127.0.0.1:9001
      backends:
      - host: 127.0.0.1:8000
"#;

	let normalized = normalize_test_yaml(input).await.unwrap();
	let route = &normalized.listener_routes[0].1[0];
	let Some(TrafficPolicy::ExtAuthz(ext_authz)) = route
		.inline_policies
		.iter()
		.find(|policy| matches!(policy, TrafficPolicy::ExtAuthz(_)))
	else {
		panic!("expected extAuthz policy");
	};
	let entries = ext_authz.iter().collect::<Vec<_>>();
	assert_eq!(entries.len(), 2);
	assert_eq!(
		entries[0].condition.as_ref().unwrap().original_expression,
		"request.path == \"/admin\""
	);
	assert!(entries[1].condition.is_none());
}

#[tokio::test]
async fn test_local_ext_authz_http_include_response_headers() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        extAuthz:
          host: 127.0.0.1:9000
          protocol:
            http:
              includeResponseHeaders:
              - x-auth-request-user
      backends:
      - host: 127.0.0.1:8000
"#;

	normalize_test_yaml(input)
		.await
		.expect("http extAuthz includeResponseHeaders should accept header names");
}

#[tokio::test]
async fn test_local_backend_ext_authz_policy() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8000
        policies:
          extAuthz:
            host: 127.0.0.1:9000
      - host: 127.0.0.1:8001
"#;

	let normalized = normalize_test_yaml(input).await.unwrap();
	let route = &normalized.listener_routes[0].1[0];
	assert!(route.inline_policies.is_empty());
	assert!(matches!(
		route.backends[0].inline_policies.as_slice(),
		[BackendTrafficPolicy::ExtAuthz(_)]
	));
	assert!(route.backends[1].inline_policies.is_empty());
}

#[tokio::test]
async fn test_local_ext_authz_conditional_fallback_must_be_last() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        extAuthz:
          conditional:
          - host: 127.0.0.1:9000
          - condition: request.path == "/admin"
            host: 127.0.0.1:9001
      backends:
      - host: 127.0.0.1:8000
"#;

	let err = normalize_test_yaml(input).await.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("conditional policy entries without condition must be last"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_local_ext_authz_conditional_reports_field_errors() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        extAuthz:
          conditional:
          - condition: 1
            host: 127.0.0.1:9000
      backends:
      - host: 127.0.0.1:8000
"#;

	let err = normalize_test_yaml(input).await.unwrap_err();
	assert!(
		err.to_string().contains("invalid type: integer `1`"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_local_conditional_policy_types() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        directResponse:
          conditional:
          - condition: request.path == "/direct"
            status: 403
            body: denied
          - status: 404
            body: missing
        transformations:
          conditional:
          - condition: request.path == "/transform"
            request:
              set:
                x-test: "'transform'"
          - response:
              add:
                x-fallback: "'true'"
        extProc:
          conditional:
          - condition: request.path == "/process"
            host: 127.0.0.1:9000
          - host: 127.0.0.1:9001
        localRateLimit:
          conditional:
          - condition: request.path == "/local-limit"
            maxTokens: 10
            tokensPerFill: 1
            fillInterval: 1s
          - maxTokens: 1
            tokensPerFill: 1
            fillInterval: 60s
        remoteRateLimit:
          conditional:
          - condition: request.path == "/remote-limit"
            domain: agentgateway
            host: 127.0.0.1:9002
            descriptors:
            - entries:
              - key: user
                value: '"test-user"'
          - domain: fallback
            host: 127.0.0.1:9003
            descriptors:
            - entries:
              - key: user
                value: '"fallback"'
        buffer:
          request:
            maxBytes: 10
          response:
            maxBytes: 20
      backends:
      - host: 127.0.0.1:8000
"#;

	let normalized = normalize_test_yaml(input).await.unwrap();
	let route = &normalized.listener_routes[0].1[0];

	for policy in [
		"directResponse",
		"transformation",
		"extProc",
		"localRateLimit",
		"remoteRateLimit",
	] {
		let (len, fallback_is_none) = route
			.inline_policies
			.iter()
			.find_map(|p| match (policy, p) {
				("directResponse", TrafficPolicy::DirectResponse(p)) => {
					let entries = p.iter().collect::<Vec<_>>();
					Some((entries.len(), entries[1].condition.is_none()))
				},
				("transformation", TrafficPolicy::Transformation(p)) => {
					let entries = p.iter().collect::<Vec<_>>();
					Some((entries.len(), entries[1].condition.is_none()))
				},
				("extProc", TrafficPolicy::ExtProc(p)) => {
					let entries = p.iter().collect::<Vec<_>>();
					Some((entries.len(), entries[1].condition.is_none()))
				},
				("localRateLimit", TrafficPolicy::LocalRateLimit(p)) => {
					let entries = p.iter().collect::<Vec<_>>();
					Some((entries.len(), entries[1].condition.is_none()))
				},
				("remoteRateLimit", TrafficPolicy::RemoteRateLimit(p)) => {
					let entries = p.iter().collect::<Vec<_>>();
					Some((entries.len(), entries[1].condition.is_none()))
				},
				_ => None,
			})
			.unwrap_or_else(|| panic!("expected {policy} policy"));

		assert_eq!(len, 2, "expected two {policy} entries");
		assert!(fallback_is_none, "expected {policy} fallback condition");
	}

	let buffer = route
		.inline_policies
		.iter()
		.find_map(|p| match p {
			TrafficPolicy::Buffer(p) => Some(p.iter().next().expect("buffer policy entry").pol.as_ref()),
			_ => None,
		})
		.expect("expected buffer policy");
	assert_eq!(buffer.request.as_ref().unwrap().max_bytes, Some(10));
	assert_eq!(buffer.response.as_ref().unwrap().max_bytes, Some(20));
}

#[tokio::test]
async fn test_delay_policy() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        delay:
          duration: 2s
      backends:
      - host: 127.0.0.1:8000
    - policies:
        delay:
          duration: 'request.headers["x-chaos"] == "1" ? 500 : 0'
      backends:
      - host: 127.0.0.1:8000
"#;

	let normalized = normalize_test_yaml(input).await.unwrap();
	let routes = &normalized.listener_routes[0].1;

	let delay_of = |i: usize| {
		routes[i]
			.inline_policies
			.iter()
			.find_map(|p| match p {
				TrafficPolicy::Delay(p) => Some(p),
				_ => None,
			})
			.expect("expected delay policy")
	};

	// A bare duration literal is wrapped into a CEL `duration(...)` call.
	assert_eq!(
		delay_of(0).duration.original_expression,
		r#"duration("2s")"#
	);
	// A CEL expression is preserved as-is.
	assert_eq!(
		delay_of(1).duration.original_expression,
		r#"request.headers["x-chaos"] == "1" ? 500 : 0"#
	);
}

#[tokio::test]
async fn test_inference_routing_rejects_failure_mode() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - service:
          name: default/my-model
          port: 8000
        policies:
          inferenceRouting:
            endpointPicker:
              host: 127.0.0.1:9002
            failureMode: failOpen
"#;

	let err = normalize_test_config(input).await.unwrap_err();
	assert!(
		err.to_string().contains("failureMode"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_inference_routing_rejects_named_backend_policies() {
	let input = r#"
backends:
- name: model
  host: 127.0.0.1:8000
  policies:
    inferenceRouting:
      endpointPicker:
        host: 127.0.0.1:9002
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - backend: model
"#;

	let err = normalize_test_config(input).await.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("inferenceRouting is only supported on service route backends, not named backends"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_inference_routing_rejects_ai_provider_policies() {
	let input = r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - ai:
          name: openai
          provider:
            openAI: {}
          policies:
            inferenceRouting:
              endpointPicker:
                host: 127.0.0.1:9002
"#;

	let err = normalize_test_config(input).await.unwrap_err();
	assert!(
		err.to_string().contains(
			"inferenceRouting is only supported on service route backends, not AI provider policies"
		),
		"unexpected error: {err}"
	);
}

#[test]
fn test_migrate_deprecated_local_config_moves_fields() {
	let _env = ClearTracingEnv::new();
	let input = r#"# yaml-language-server: $schema=./config.schema.json
# Gateway settings
config:
  logging:
    level: info
    filter: request.path == "/foo"
    fields:
      remove:
        - foo
      add:
        region: request.host
  tracing:
    otlpEndpoint: otlp.default.svc.cluster.local:4317
    headers:
      authorization: token
    otlpProtocol: http

# Public listeners
binds:
  - port: 8080 # keep this port
    listeners: []
"#;
	let out = super::migrate_deprecated_local_config(input).unwrap();
	assert!(
		out.starts_with("# yaml-language-server: $schema=./config.schema.json\n# Gateway settings\n")
	);
	assert!(
		out
			.contains("# Public listeners\nbinds:\n  - port: 8080 # keep this port\n    listeners: []\n"),
		"{out}"
	);
	let unchanged = "# Current config\nbinds: [] # no listeners\n";
	assert_eq!(
		super::migrate_deprecated_local_config(unchanged).unwrap(),
		unchanged
	);
	let v: serde_json::Value = crate::serdes::yaml::from_str(&out).unwrap();
	let cfg = v.get("config").unwrap();
	let logging = cfg.get("logging").unwrap();
	assert_eq!(logging.get("level").unwrap(), "info");
	assert!(logging.get("filter").is_none());
	assert!(logging.get("fields").is_none());
	assert!(cfg.get("tracing").is_none());
	let frontend = v.get("frontendPolicies").unwrap();
	assert!(frontend.get("logging").is_none());
	let access_log = frontend.get("accessLog").unwrap();
	assert_eq!(
		access_log.get("filter").unwrap(),
		"request.path == \"/foo\""
	);
	assert_eq!(
		access_log.get("add").unwrap().get("region").unwrap(),
		"request.host"
	);
	assert_eq!(access_log.get("remove").unwrap()[0], "foo");
	let tracing = frontend.get("tracing").unwrap();
	assert_eq!(
		tracing.get("inlineBackend").unwrap(),
		"otlp.default.svc.cluster.local:4317"
	);
	assert_eq!(tracing.get("protocol").unwrap(), "http");
}

#[test]
fn test_migrate_deprecated_tracing_https_endpoint_adds_backend_tls() {
	let _env = ClearTracingEnv::new();
	let input = r#"
config:
  tracing:
    otlpEndpoint: https://tracing.example.com:4318
    otlpProtocol: http
"#;
	let out = super::migrate_deprecated_local_config(input).unwrap();
	let v: serde_json::Value = crate::serdes::yaml::from_str(&out).unwrap();
	let tracing = v.get("frontendPolicies").unwrap().get("tracing").unwrap();
	let policies = tracing
		.get("policies")
		.and_then(|p| p.get("policies"))
		.and_then(serde_json::Value::as_array)
		.expect("https tracing endpoint should add backend TLS policy");
	assert!(
		policies.iter().any(|policy| {
			policy
				.get("backendTLS")
				.and_then(|tls| tls.get("systemRoots"))
				.and_then(serde_json::Value::as_bool)
				.unwrap_or(false)
		}),
		"https tracing endpoint should use system root TLS"
	);
}

#[test]
fn test_migrate_deprecated_tracing_https_endpoint_uses_default_port_and_path() {
	let _env = ClearTracingEnv::new();
	let input = r#"
config:
  tracing:
    otlpEndpoint: https://tracing.example.com/api/public/otel/v1/traces
    otlpProtocol: http
"#;
	let out = super::migrate_deprecated_local_config(input).unwrap();
	let v: serde_json::Value = crate::serdes::yaml::from_str(&out).unwrap();
	let tracing = v.get("frontendPolicies").unwrap().get("tracing").unwrap();
	assert_eq!(
		tracing.get("inlineBackend").unwrap(),
		"tracing.example.com:443"
	);
	assert_eq!(tracing.get("path").unwrap(), "/api/public/otel/v1/traces");
}

#[rstest::rstest]
#[case::https_scheme("https://tracing.example.com:4318", "http", "tracing.example.com:4318")]
#[case::http_scheme("http://tracing.example.com:4318", "http", "tracing.example.com:4318")]
#[case::grpc_scheme("grpc://tracing.example.com:4317", "grpc", "tracing.example.com:4317")]
#[case::no_scheme("tracing.example.com:4317", "grpc", "tracing.example.com:4317")]
fn test_deprecated_tracing_endpoint_schemes(
	#[case] endpoint: &str,
	#[case] protocol: &str,
	#[case] expected: &str,
) {
	let _env = ClearTracingEnv::new();
	let input =
		format!("config:\n  tracing:\n    otlpEndpoint: {endpoint}\n    otlpProtocol: {protocol}\n");
	let out = super::migrate_deprecated_local_config(&input).unwrap();
	let v: serde_json::Value = crate::serdes::yaml::from_str(&out).unwrap();
	let tracing = v.get("frontendPolicies").unwrap().get("tracing").unwrap();
	assert_eq!(tracing.get("inlineBackend").unwrap(), expected);
}

#[rstest::rstest]
#[case::unrecognized_scheme("nateisgreat://tracing.example.com:4317")]
fn test_deprecated_tracing_endpoint_unrecognized_scheme_error(#[case] endpoint: &str) {
	let _env = ClearTracingEnv::new();
	let input =
		format!("config:\n  tracing:\n    otlpEndpoint: {endpoint}\n    otlpProtocol: grpc\n");
	let err = super::migrate_deprecated_local_config(&input)
		.unwrap_err()
		.to_string();
	assert!(
		err.contains("tracing"),
		"error message should mention 'tracing': {err}"
	);
	assert!(
		err.contains("failed"),
		"error message should mention 'failed': {err}"
	);
	assert!(
		err.contains(endpoint),
		"error message should include the invalid endpoint: {err}"
	);
}

#[tokio::test]
async fn test_targeted_gateway_phase_oidc_accepts_gateway_and_listener_targets() {
	for target in [
		PolicyTarget::Gateway(ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		}),
		PolicyTarget::Gateway(ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: Some("listener".into()),
			port: None,
		}),
	] {
		let normalized = normalize_test_policies(vec![super::LocalPolicy {
			name: ResourceName::new("oidc".into(), "default".into()),
			target,
			phase: PolicyPhase::Gateway,
			policy: test_oidc_policy(),
		}])
		.await
		.expect("gateway/listener target should accept gateway-phase oidc");

		let policy = normalized.policies.first().expect("normalized policy");
		match &policy.policy {
			PolicyType::Traffic(traffic) => {
				assert_eq!(traffic.phase, PolicyPhase::Gateway);
				assert!(matches!(traffic.policy, TrafficPolicy::Oidc(_)));
			},
			other => panic!("expected traffic policy, got {other:?}"),
		}
	}
}

#[tokio::test]
async fn test_listener_gateway_policy_surface_supports_oidc() {
	let normalized = normalize_test_yaml(&format!(
		r#"
binds:
- port: 3000
  listeners:
  - policies:
      oidc:
        issuer: https://issuer.example.com
        authorizationEndpoint: https://issuer.example.com/authorize
        tokenEndpoint: https://issuer.example.com/token
        jwks: '{TEST_OIDC_JWKS}'
        clientId: client-id
        clientSecret: client-secret
        redirectURI: http://localhost:3000/oauth/callback
    routes:
    - backends:
      - host: 127.0.0.1:8080
"#
	))
	.await
	.expect("listener policies should normalize gateway-phase oidc");

	assert!(normalized.policies.iter().any(|policy| {
		matches!(
			&policy.policy,
			PolicyType::Traffic(traffic)
				if traffic.phase == PolicyPhase::Gateway
					&& matches!(traffic.policy, TrafficPolicy::Oidc(_))
		)
	}));
}

#[tokio::test]
async fn test_mcp_named_backend_reference_reuses_existing_backend() {
	let normalized = normalize_test_yaml(
		r#"
backends:
- name: shared-upstream
  host: example.com:443
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - mcp:
          targets:
          - name: remote
            mcp:
              backend: shared-upstream
              path: /mcp
"#,
	)
	.await
	.expect("named MCP backend reference should normalize");

	assert_eq!(
		normalized.backends.len(),
		2,
		"should keep the explicit backend plus the MCP backend, without a synthetic target backend"
	);

	let mcp_backend = normalized
		.backends
		.iter()
		.find(|backend| matches!(backend.backend, crate::types::agent::Backend::MCP(_, _)))
		.expect("normalized MCP backend");

	let crate::types::agent::Backend::MCP(_, mcp_backend) = &mcp_backend.backend else {
		panic!("expected MCP backend");
	};
	let target = mcp_backend.targets.first().expect("remote target");
	let crate::types::agent::McpTargetSpec::Mcp(target_spec) = &target.spec else {
		panic!("expected streamable MCP target");
	};
	assert_eq!(
		target_spec.backend,
		crate::types::agent::SimpleBackendReference::Backend("/shared-upstream".into())
	);
	assert_eq!(target_spec.path, "/mcp");
}

#[tokio::test]
async fn test_mcp_named_backend_reference_requires_path_for_mcp() {
	let err = normalize_test_yaml(
		r#"
backends:
- name: shared-upstream
  host: example.com:443
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - mcp:
          targets:
          - name: remote
            mcp:
              backend: shared-upstream
"#,
	)
	.await
	.expect_err("named MCP backend reference should require a path");

	assert!(
		err
			.to_string()
			.contains("path is required when backend is set"),
		"{err}"
	);
}

// A route referencing a top-level backend by its bare name must resolve to the
// backend's store key (`/name` for the empty local namespace), otherwise the
// lookup at request time fails with a misleading `service not found`.
// See https://github.com/agentgateway/agentgateway/issues/3662.
#[tokio::test]
async fn test_named_backend_reference_resolves_bare_name() {
	let normalized = normalize_test_yaml(
		r#"
backends:
- name: upstream
  host: example.com:80
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - backend: upstream
    - backends:
      - backend: /upstream
"#,
	)
	.await
	.expect("bare and qualified named backend references should normalize");

	let routes = &normalized.listener_routes[0].1;
	let backend_name = normalized
		.backends
		.iter()
		.find_map(|backend| match &backend.backend {
			Backend::Opaque(_, _) => Some(backend.backend.name()),
			_ => None,
		})
		.expect("normalized opaque backend");
	assert_eq!(backend_name.as_str(), "/upstream");

	for route in routes {
		let RouteBackendTarget::Backend(reference) = &route.backends[0].target else {
			panic!("expected backend reference target");
		};
		// Both spellings must resolve to the exact key the backend is registered under.
		assert_eq!(
			reference.as_str(),
			backend_name.as_str(),
			"reference must match registered key"
		);
	}
}

#[tokio::test]
async fn test_tcp_named_backend_reference_resolves_bare_name() {
	let normalized = normalize_test_yaml(
		r#"
backends:
- name: upstream
  host: example.com:80
binds:
- port: 3000
  protocol: AUTO
  listeners:
  - protocol: TCP
    tcpRoutes:
    - backends:
      - backend: upstream
"#,
	)
	.await
	.expect("bare TCP named backend reference should normalize");

	let backend_name = normalized
		.backends
		.iter()
		.find_map(|backend| match &backend.backend {
			Backend::Opaque(_, _) => Some(backend.backend.name()),
			_ => None,
		})
		.expect("normalized opaque backend");
	assert_eq!(backend_name.as_str(), "/upstream");

	let tcp_route = &normalized.listener_tcp_routes[0].1[0];
	let crate::types::agent::BackendReference::Backend(tcp_reference) =
		&tcp_route.backends[0].backend
	else {
		panic!("expected TCP backend reference");
	};
	assert_eq!(tcp_reference.as_str(), backend_name.as_str());
}

#[test]
fn test_mcp_backend_host_rejects_mixed_host_and_backend() {
	let err = serde_json::from_value::<super::McpBackendHost>(serde_json::json!({
		"host": "https://example.com/mcp",
		"backend": "shared-upstream"
	}))
	.expect_err("mixed host and backend should be rejected");

	assert!(
		err
			.to_string()
			.contains("cannot mix host/port with backend for MCP target backend configuration"),
		"{err}"
	);
}

#[rstest::rstest]
#[case::host_only(serde_json::json!({ "host": "https://example.com" }), Ok("/from-spec"))]
#[case::host_root(serde_json::json!({ "host": "https://example.com/" }), Ok("/from-spec"))]
#[case::host_path(serde_json::json!({ "host": "https://example.com/api" }), Ok("/api"))]
#[case::host_parts_root(serde_json::json!({ "host": "example.com", "port": 80, "path": "/" }), Ok("/from-spec"))]
#[case::host_parts_path(serde_json::json!({ "host": "example.com", "port": 80, "path": "/api" }), Ok("/api"))]
#[case::reference(serde_json::json!({ "backend": "example" }), Ok("/from-spec"))]
#[case::reference_path(serde_json::json!({ "backend": "example", "path": "/api" }), Ok("/api"))]
#[case::relative(serde_json::json!({ "backend": "example", "path": "api" }), Err("must start with"))]
#[case::authority(serde_json::json!({ "backend": "example", "path": "//example.com/api" }), Err("must start with"))]
#[case::query(serde_json::json!({ "backend": "example", "path": "/api?v=1" }), Err("must start with"))]
#[case::backslash(serde_json::json!({ "backend": "example", "path": "/api\\v1" }), Err("must start with"))]
#[case::space(serde_json::json!({ "backend": "example", "path": "/api v1" }), Err("must start with"))]
#[tokio::test]
async fn test_openapi_target_prefix(
	#[case] mut target: serde_json::Value,
	#[case] expected: Result<&str, &str>,
	#[values(false, true)] multiple_servers: bool,
) {
	let servers = if multiple_servers {
		serde_json::json!([{ "url": "https://example.com/v1" }, { "url": "https://example.com/v2" }])
	} else {
		serde_json::json!([{ "url": "https://example.com/from-spec" }])
	};
	target["schema"] = serde_json::json!(
		serde_json::json!({
			"openapi": "3.0.0",
			"info": { "title": "Test", "version": "1.0.0" },
			"servers": servers,
			"paths": {}
		})
		.to_string()
	);
	let local: super::LocalBackend = serde_json::from_value(serde_json::json!({
		"mcp": { "targets": [{ "name": "example", "openapi": target }] }
	}))
	.unwrap();
	let resources = crate::resource_manager::ResourceFetcher::direct(test_client());
	let result = local
		.as_backends(
			ResourceName::new("test-mcp".into(), "".into()),
			&resources,
			crate::mcp::DEFAULT_SESSION_IDLE_TTL,
		)
		.await;
	let expected = match expected {
		Ok("/from-spec") if multiple_servers => Err("multiple servers"),
		e => e,
	};
	let backends = match (result, expected) {
		(Err(err), Err(msg)) => {
			let err = err.to_string();
			assert!(err.contains("openapi MCP target 'example'"), "{err}");
			assert!(err.contains(msg), "{err}");
			return;
		},
		(result, _) => result.unwrap(),
	};
	let mcp = backends
		.iter()
		.find_map(|b| match &b.backend {
			Backend::MCP(_, mcp) => Some(mcp),
			_ => None,
		})
		.unwrap();
	let crate::types::agent::McpTargetSpec::OpenAPI(target) = &mcp.targets[0].spec else {
		panic!("expected OpenAPI target");
	};
	assert_eq!(Ok(target.prefix.as_str()), expected);
}

#[tokio::test]
async fn test_top_level_backend_targeted_transformations_are_backend_policies() {
	let normalized = normalize_test_yaml(
		r#"
backends:
- name: upstream-1
  host: 127.0.0.1:8000
policies:
- name:
    name: add-header
    namespace: ""
  target:
    backend:
      backend:
        name: upstream-1
        namespace: ""
  policy:
    transformations:
      request:
        set:
          x-test: "'backend'"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - backend: upstream-1
"#,
	)
	.await
	.expect("backend-targeted transformations should normalize");

	let policy = normalized
		.policies
		.iter()
		.find(|policy| {
			policy
				.name
				.as_ref()
				.is_some_and(|name| name.name.as_str() == "add-header")
		})
		.expect("expected top-level add-header policy");

	assert!(
		matches!(policy.target, PolicyTarget::Backend(_)),
		"expected backend target, got {:?}",
		policy.target
	);
	assert!(
		matches!(
			&policy.policy,
			PolicyType::Backend(BackendTrafficPolicy::Transformation(_))
		),
		"expected BackendTrafficPolicy::Transformation, got {:?}",
		policy.policy
	);
	assert!(
		policy.policy.as_backend().is_some(),
		"backend-targeted transformations must surface via as_backend()"
	);
}

#[tokio::test]
async fn test_top_level_backend_targeted_conditional_transformations_are_rejected() {
	let err = normalize_test_yaml(
		r#"
backends:
- name: upstream-1
  host: 127.0.0.1:8000
policies:
- name:
    name: add-header
    namespace: ""
  target:
    backend:
      backend:
        name: upstream-1
        namespace: ""
  policy:
    transformations:
      conditional:
      - request:
          set:
            x-test: "'backend'"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - backend: upstream-1
"#,
	)
	.await
	.expect_err("conditional transformations on backend targets should fail");

	assert!(
		err
			.to_string()
			.contains("conditional transformations are not supported on backend-targeted policies"),
		"unexpected error: {err}"
	);
}

#[tokio::test]
async fn test_oauth_token_exchange_reports_validation_errors_from_local_config() {
	let err = normalize_test_yaml(
		r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8080
        policies:
          backendAuth:
            oauthTokenExchange:
              host: 127.0.0.1:9000
              clientAuth:
                clientId: gateway-client
                clientSecret: ""
"#,
	)
	.await
	.expect_err("empty client secret should fail at config load");

	assert!(
		err.to_string().contains("client_secret"),
		"returned unexpected error: {err}"
	);
}

#[test]
fn test_de_backend_auth_accepts_each_shape() {
	use serde::de::IntoDeserializer;

	let parse = |v: serde_json::Value| -> super::LocalBackendAuth {
		super::de_backend_auth::<serde_json::Value>(v.into_deserializer())
			.unwrap()
			.unwrap()
	};

	let copilot_scalar = parse(serde_json::json!("copilot"));
	assert!(matches!(
		copilot_scalar.kind,
		Some(super::LocalBackendAuthKind::Copilot)
	));
	assert!(copilot_scalar.credentials.is_empty());

	let plain_key = parse(serde_json::json!({"key": "plain-secret"}));
	assert!(matches!(
		plain_key.kind,
		Some(super::LocalBackendAuthKind::Key { location: None, .. })
	));
	assert!(plain_key.credentials.is_empty());

	let full_key = parse(serde_json::json!({"key": {"value": "explicit-secret"}}));
	assert!(matches!(
		full_key.kind,
		Some(super::LocalBackendAuthKind::Key { .. })
	));
	assert!(full_key.credentials.is_empty());

	let expression_key = parse(serde_json::json!({"key": {"expression": "jwt.sub"}}));
	assert!(matches!(
		expression_key.kind,
		Some(super::LocalBackendAuthKind::Key {
			value: None,
			expression: Some(_),
			..
		})
	));

	let full_with_credentials = parse(serde_json::json!({
		"key": {"value": "explicit-secret"},
		"credentials": [{"location": {"header": {"name": "x-token"}}, "key": "tok"}],
	}));
	assert!(matches!(
		full_with_credentials.kind,
		Some(super::LocalBackendAuthKind::Key { .. })
	));
	assert_eq!(full_with_credentials.credentials.len(), 1);

	let plain_key_with_credentials = parse(serde_json::json!({
		"key": "plain-secret",
		"credentials": [{"location": {"header": {"name": "x-token"}}, "key": "tok"}],
	}));
	assert!(matches!(
		plain_key_with_credentials.kind,
		Some(super::LocalBackendAuthKind::Key { location: None, .. })
	));
	assert_eq!(plain_key_with_credentials.credentials.len(), 1);

	let credentials_only = parse(serde_json::json!({
		"credentials": [{"location": {"header": {"name": "x-token"}}, "key": "tok"}],
	}));
	assert!(credentials_only.kind.is_none());
	assert_eq!(credentials_only.credentials.len(), 1);
}

#[test]
fn test_de_backend_auth_rejects_unknown_fields() {
	use serde::de::IntoDeserializer;

	let cred = serde_json::json!([{"location": {"header": {"name": "x-token"}}, "key": "tok"}]);
	let location = serde_json::json!({"header": {"name": "x-api-key"}});
	for v in [
		serde_json::json!({"key": "main-key", "credentials": [], "credentails": []}),
		serde_json::json!({"key": "main-key", "credentials": cred, "credentails": cred}),
		serde_json::json!({"key": "main-key", "credentials": cred, "location": location}),
		serde_json::json!({"key": {"file": "/tmp/key"}, "credentials": cred, "location": location}),
		serde_json::json!({"credentials": cred, "credentails": cred}),
		serde_json::json!({"key": {"value": "main-key"}, "credentials": cred, "credentails": cred}),
		serde_json::json!({"key": "plain-secret", "credentails": cred}),
		serde_json::json!({"key": "plain-secret", "location": location}),
	] {
		let res = super::de_backend_auth::<serde_json::Value>(v.clone().into_deserializer());
		assert!(res.is_err(), "expected {v} to be rejected");
	}
}

/// A file-backed `backendAuth` key has to participate in config reloads, the
/// same way `backendTLS` files and `jwtSign.signingKey` already do. Before this
/// was resolved through the resource manager, the path was consumed during
/// deserialization: the value was correct at startup and then frozen, so a
/// rotated Kubernetes Secret was never picked up and the gateway kept
/// presenting a retired credential until something else forced a reload.
#[tokio::test]
async fn backend_auth_key_file_is_a_tracked_resource() {
	let dir = tempfile::tempdir().unwrap();
	let token = dir.path().join("token");
	// Trailing newline on purpose: `echo` and Kubernetes Secrets both add one,
	// and the value must still be trimmed.
	fs::write(&token, "first-token\n").unwrap();

	let manager = crate::resource_manager::ResourceManager::new(test_client()).unwrap();
	let resources = crate::resource_manager::ResourceFetcher::managed(manager.clone());
	let mut changes = manager.subscribe_changes();

	let yaml = format!(
		r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8080
        policies:
          backendAuth:
            key:
              file: {}
"#,
		token.display()
	);
	NormalizedLocalConfig::from(
		&test_config(),
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		&yaml,
	)
	.await
	.expect("config with a file-backed backendAuth key should load");

	// Mark whatever the initial fetch produced as seen, so the assertion below
	// can only pass on a notification caused by the rewrite.
	let _ = changes.borrow_and_update();

	// Rewriting the file must reach the manager, which is what triggers a
	// reload and re-reads the credential.
	fs::write(&token, "second-token\n").unwrap();
	tokio::time::timeout(std::time::Duration::from_secs(10), changes.changed())
		.await
		.expect("a change to the key file should notify the resource manager")
		.expect("resource change channel should stay open");
}

async fn assert_referenced_file_is_watched(
	contents: &str,
	rewritten: &str,
	yaml: impl FnOnce(&Path) -> String,
) {
	let dir = tempfile::tempdir().unwrap();
	let file = dir.path().join("referenced");
	fs::write(&file, contents).unwrap();

	let manager = crate::resource_manager::ResourceManager::new(test_client()).unwrap();
	let resources = crate::resource_manager::ResourceFetcher::managed(manager.clone());
	let mut changes = manager.subscribe_changes();

	NormalizedLocalConfig::from(
		&test_config(),
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		&yaml(&file),
	)
	.await
	.expect("config with a referenced file should load");

	let _ = changes.borrow_and_update();

	fs::write(&file, rewritten).unwrap();
	tokio::time::timeout(std::time::Duration::from_secs(10), changes.changed())
		.await
		.expect("a change to the referenced file should notify the resource manager")
		.expect("resource change channel should stay open");
}

#[tokio::test]
async fn basic_auth_htpasswd_file_is_a_tracked_resource() {
	assert_referenced_file_is_watched(
		"alice:$apr1$saltsalt$X8aAqtalfR6pZ6Jbhuyx1/\n",
		"bob:$apr1$saltsalt$X8aAqtalfR6pZ6Jbhuyx1/\n",
		|file| {
			format!(
				r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        basicAuth:
          htpasswd:
            file: {}
      backends:
      - host: 127.0.0.1:8080
"#,
				file.display()
			)
		},
	)
	.await;
}

#[tokio::test]
async fn llm_api_key_file_is_a_tracked_resource() {
	assert_referenced_file_is_watched("first-key\n", "second-key\n", |file| {
		format!(
			r#"
llm:
  models:
  - name: concrete
    provider: openAI
    params:
      apiKey:
        file: {}
"#,
			file.display()
		)
	})
	.await;
}

#[tokio::test]
async fn gcp_credential_file_is_a_tracked_resource() {
	assert_referenced_file_is_watched(
		r#"{"type":"gdch_service_account"}"#,
		r#"{"type":"gdch_service_account","project":"rotated"}"#,
		|file| {
			format!(
				r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8080
        policies:
          backendAuth:
            gcp:
              type: idToken
              audience: https://aud.example
              credential:
                file: {}
"#,
				file.display()
			)
		},
	)
	.await;
}

#[tokio::test]
async fn oauth_client_secret_file_is_a_tracked_resource() {
	assert_referenced_file_is_watched("first-secret\n", "second-secret\n", |file| {
		format!(
			r#"
binds:
- port: 3000
  listeners:
  - routes:
    - backends:
      - host: 127.0.0.1:8080
        policies:
          backendAuth:
            oauthTokenExchange:
              host: 127.0.0.1:9000
              clientAuth:
                clientId: gateway-client
                clientSecret:
                  file: {}
"#,
			file.display()
		)
	})
	.await;
}

/// A backend TLS file resolved by a serde hook during the parse is watched like a
/// file the load fetched itself.
#[tokio::test]
async fn parse_time_backend_tls_files_become_managed_dependencies() {
	let root = tempfile::NamedTempFile::new().unwrap();
	fs_err::write(
		root.path(),
		include_bytes!("../../tests/common/testdata/root-cert.pem"),
	)
	.unwrap();
	let manager = crate::resource_manager::ResourceManager::new(test_client()).unwrap();
	let resources = crate::resource_manager::ResourceFetcher::managed(manager.clone());
	let yaml = format!(
		r#"
frontendPolicies:
  substrateEgressActorResolution:
    host: 127.0.0.1:6443
    policies:
      backendTLS:
        root: {}
"#,
		root.path().display()
	);
	NormalizedLocalConfig::from(
		&test_config(),
		&resources,
		ListenerTarget {
			gateway_name: "name".into(),
			gateway_namespace: "ns".into(),
			listener_name: None,
			port: None,
		},
		&yaml,
	)
	.await
	.unwrap();
	let mut changes = manager.subscribe_changes();
	fs_err::write(
		root.path(),
		include_bytes!("../../../../examples/mcp-tls/certs/cert.pem"),
	)
	.unwrap();
	tokio::time::timeout(std::time::Duration::from_secs(10), changes.changed())
		.await
		.expect("a rotation of the root certificate is published")
		.unwrap();
}

/// The `llm` and `mcp` sections attach to a named listener of a bind, as they
/// attach to a gateway.
#[tokio::test]
async fn sections_attach_to_a_named_listener_of_a_bind() {
	let normalized = normalize_test_yaml(
		r#"
llm:
  gateways: llm-internal
  models:
  - name: gpt-5
    provider: openAI
mcp:
  gateways: mcp-internal
  endpoints:
  - path: /time/mcp
    targets:
    - name: time
      stdio:
        cmd: uvx
binds:
- mode: internal
  protocol: AUTO
  listeners:
  - protocol: HTTP
    routes:
    - name: other
      backends:
      - dynamic: {}
  - name: llm-internal
    hostname: llm.internal
    protocol: HTTP
    routes: []
  - name: mcp-internal
    hostname: mcp.internal
    protocol: HTTP
    routes: []
"#,
	)
	.await
	.expect("sections attached to bind listeners should load");

	// The sections open no port of their own.
	assert_eq!(normalized.binds.len(), 1);
	let route_names = |listener_name: &str| {
		normalized
			.listener_routes
			.iter()
			.filter(|(listener, _)| listener.as_str().ends_with(&format!("/{listener_name}")))
			.flat_map(|(_, routes)| routes)
			.map(|route| route.key.to_string())
			.collect::<Vec<_>>()
	};
	let mcp_routes = route_names("mcp-internal");
	assert_eq!(mcp_routes.len(), 1, "{mcp_routes:?}");
	assert!(mcp_routes[0].ends_with("/mcp:/time/mcp"), "{mcp_routes:?}");
	assert!(!route_names("llm-internal").is_empty());
	// The unnamed listener keeps only its own route.
	let other_routes = normalized
		.listener_routes
		.iter()
		.filter(|(listener, _)| !listener.as_str().ends_with("-internal"))
		.flat_map(|(_, routes)| routes)
		.count();
	assert_eq!(other_routes, 1);
}

#[tokio::test]
async fn a_bind_listener_cannot_share_its_name_with_a_gateway() {
	let err = normalize_test_yaml(
		r#"
gateways:
  shared:
    port: 15400
binds:
- port: 8080
  listeners:
  - name: shared
    routes: []
"#,
	)
	.await
	.expect_err("a listener named like a gateway should be rejected");
	assert!(err.to_string().contains("listener name shared"), "{err}");
}

async fn auth_warnings(yaml: &str) -> Vec<String> {
	let mut config = normalize_test_yaml(yaml).await.unwrap();
	for bind in &mut config.binds {
		Arc::make_mut(&mut bind.bind).mode = crate::types::agent::BindMode::Internal;
	}
	let stores = store::Stores::default();
	let state = stores
		.binds
		.sync_local(
			config.binds,
			config.listener_routes,
			config.listener_tcp_routes,
			config.listener_udp_routes,
			config.policies,
			config.backends,
			config.route_groups,
			Default::default(),
		)
		.unwrap();
	stores
		.read_binds()
		.auth_policy_overlap_warnings(&state.binds)
}

#[tokio::test]
async fn auth_policy_overlap_llm() {
	for (gateway, route, warn) in [
		("mode: strict", "apiKey: {mode: strict}", true),
		("mode: permissive", "apiKey: {mode: strict}", true),
		("mode: permissive", "requireAuthentication: [apiKey]", false),
		(
			"location: {header: {name: X-Key}}",
			"apiKey: {location: {header: {name: x-key, prefix: 'Key '}}}",
			true,
		),
		(
			"location: {header: {name: x-key}}",
			"apiKey: {location: {header: {name: x-other}}}",
			false,
		),
		(
			r#"location: {expression: 'request.headers["authorization"]'}"#,
			"apiKey: {}",
			false,
		),
		(
			"location: {cookie: {name: session}}",
			"apiKey: {location: {cookie: {name: session}}}",
			true,
		),
		(
			"location: {queryParameter: {name: token}}",
			"apiKey: {location: {queryParameter: {name: Token}}}",
			false,
		),
	] {
		let warnings = auth_warnings(&format!(
			r#"
apiKeys: [{{key: sk-global-1234}}]
gateways:
  default:
    port: 15400
    apiKey: {{{gateway}}}
llm:
  models: [{{name: gpt-5, provider: openAI}}]
  policies:
    {route}
"#
		))
		.await;
		assert_eq!(
			warnings.len(),
			usize::from(warn),
			"{gateway} {route}: {warnings:?}"
		);
		if warn {
			assert!(warnings[0].contains("listener 'default'"));
			assert!(warnings[0].contains("route 'llm:request'"));
			assert!(warnings[0].contains("requireAuthentication: [apiKey]"));
		}
	}
}

#[tokio::test]
async fn auth_policy_overlap_basic_auth() {
	let warnings = auth_warnings(
		r#"
gateways:
  default:
    port: 15400
    basicAuth:
      htpasswd: "alice:{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g="
      authorizationLocation: {header: {name: Proxy-Authorization}}
routes:
- name: app
  policies:
    basicAuth:
      mode: strict
      htpasswd: "alice:{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g="
      authorizationLocation: {header: {name: proxy-authorization}}
  backends: [{host: '127.0.0.1:8080'}]
"#,
	)
	.await;
	assert_eq!(warnings.len(), 1);
	assert!(warnings[0].contains("requireAuthentication: [basicAuth]"));
	assert!(!warnings[0].contains("401"));
}

#[tokio::test]
async fn auth_policy_overlap_jwt() {
	for preserve in [false, true] {
		let warnings = auth_warnings(&format!(
			r#"
gateways:
  default:
    port: 15400
    jwtAuth:
      mode: permissive
      preserveToken: {preserve}
      issuer: https://issuer.example.com
      jwks: '{TEST_OIDC_JWKS}'
llm:
  models: [{{name: gpt-5, provider: openAI}}]
  policies:
    jwtAuth:
      mode: strict
      issuer: https://issuer.example.com
      audiences: [llm]
      jwks: '{TEST_OIDC_JWKS}'
"#
		))
		.await;
		assert_eq!(warnings.len(), usize::from(!preserve), "{warnings:?}");
		if !preserve {
			assert!(warnings[0].contains("preserveToken: true"));
			assert!(!warnings[0].contains("requireAuthentication"));
		}
	}
}

#[tokio::test]
async fn auth_policy_overlap_uses_targeted_policy_priority() {
	let config = r#"
apiKeys: [{key: sk-global-1234}]
gateways:
  default:
    port: 15400
    apiKey: {mode: permissive}
routes:
- name: app
  backends: [{host: '127.0.0.1:8080'}]
policies:
- name: {namespace: ns, name: a}
  target: {route: {namespace: default, name: app}}
  policy: {apiKey: {mode: strict}}
- name: {namespace: ns, name: b}
  target: {route: {namespace: default, name: app}}
  policy: {apiKey: {location: {header: {name: x-other}}}}
"#;
	assert_eq!(auth_warnings(config).await.len(), 1);
	assert!(
		auth_warnings(&config.replace("name: a}", "name: z}"))
			.await
			.is_empty()
	);
}

#[tokio::test]
async fn auth_policy_overlap_checks_only_direct_routes() {
	let warnings = auth_warnings(
		r#"
apiKeys: [{key: sk-global-1234}]
gateways:
  default:
    port: 15400
    apiKey: {mode: strict}
routes:
- name: direct
  matches: [{path: {exact: /direct}}]
  policies: {apiKey: {mode: strict}}
- name: parent
  matches: [{path: {exact: /one}}]
  policies: {apiKey: {mode: strict}}
  backends: [{routeGroup: children}]
routeGroups:
- name: children
  routes:
  - name: override
    matches: [{path: {exact: /one}}]
    policies: {apiKey: {location: {header: {name: X-Other}}}}
  - name: unreachable
    matches: [{path: {exact: /two}}]
    policies: {apiKey: {mode: strict}}
"#,
	)
	.await;
	assert_eq!(warnings.len(), 1, "{warnings:?}");
	assert!(warnings[0].contains("route 'direct'"));
}
