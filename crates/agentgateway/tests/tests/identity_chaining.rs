use std::collections::HashMap;

use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rmcp::model::{
	CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ContentBlock,
	Implementation, ProtocolVersion, ServerCapabilities, ServerConfig,
};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::streamable_http_server::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpClientTransport, StreamableHttpServerConfig};
use rmcp::{ErrorData, RoleClient, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use url::form_urlencoded;
use wiremock::matchers::{method, path};

use crate::common::gateway::AgentGateway;
use crate::common::prelude::*;
use crate::tests::auth::{TEST_KEY_ID, TEST_PRIVATE_KEY_PEM, test_jwks};

const AS_A_ISSUER: &str = "https://as-a.example.com";
const AS_A_AUDIENCE: &str = "mcp-gateway";
const AS_B_ISSUER: &str = "https://as-b.example.com";
const MCP_B_SCOPE: &str = "mcp.tools";
const DOMAIN_B_TOKEN: &str = "domain-b-access-token";

const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const JWT_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:jwt";

#[tokio::test]
async fn example_config_chains_domain_a_token_to_domain_b_mcp_server() -> anyhow::Result<()> {
	let as_a = authorization_server_a(AS_B_ISSUER).await;
	let as_b = authorization_server_b().await;
	let mcp_b = domain_b_mcp_server().await;
	let gateway = example_gateway(&as_a, &as_b, &mcp_b).await?;

	let domain_a_token = domain_a_token();
	let client = mcp_client(&gateway, &domain_a_token).await?;
	let result = client.call_tool(CallToolRequestParams::new("ping")).await?;
	assert_eq!(result.content[0].as_text().unwrap().text, "pong");
	client.cancel().await?;

	let mcp_credentials = mcp_b.credentials.lock().unwrap().clone();
	assert!(!mcp_credentials.is_empty());
	assert!(
		mcp_credentials
			.iter()
			.all(|credential| credential.as_deref() == Some(&format!("Bearer {DOMAIN_B_TOKEN}"))),
		"the MCP server must only see domain B's token: {mcp_credentials:?}"
	);

	let as_a_requests = token_requests(&as_a).await;
	assert_eq!(as_a_requests.len(), 1, "the final token is cached");
	let leg_one = &as_a_requests[0];
	assert_eq!(leg_one["grant_type"], TOKEN_EXCHANGE);
	assert_eq!(leg_one["subject_token"], domain_a_token);
	assert_eq!(leg_one["subject_token_type"], ACCESS_TOKEN_TYPE);
	assert_eq!(leg_one["audience"], AS_B_ISSUER);
	assert_eq!(leg_one["scope"], MCP_B_SCOPE);
	assert!(!leg_one.contains_key("requested_token_type"));

	let as_b_requests = token_requests(&as_b).await;
	assert_eq!(as_b_requests.len(), 1);
	let leg_two = &as_b_requests[0];
	assert_eq!(leg_two["grant_type"], JWT_BEARER);
	assert_eq!(leg_two["scope"], MCP_B_SCOPE);
	assert!(!leg_two.contains_key("resource"));
	assert!(!leg_two.contains_key("subject_token"));

	gateway.shutdown().await;
	Ok(())
}

#[tokio::test]
async fn grant_for_another_audience_is_rejected_by_as_b() -> anyhow::Result<()> {
	// AS A returns valid response metadata but signs the grant for a different audience.
	let as_a = authorization_server_a("https://other-as.example.com").await;
	let as_b = authorization_server_b().await;
	let mcp_b = domain_b_mcp_server().await;
	let gateway = example_gateway(&as_a, &as_b, &mcp_b).await?;

	assert!(mcp_client(&gateway, &domain_a_token()).await.is_err());

	assert_eq!(token_requests(&as_a).await.len(), 1);
	assert_eq!(token_requests(&as_b).await.len(), 1);
	assert!(mcp_b.credentials.lock().unwrap().is_empty());

	gateway.shutdown().await;
	Ok(())
}

async fn example_gateway(
	as_a: &MockServer,
	as_b: &MockServer,
	mcp_b: &DomainBMcpServer,
) -> anyhow::Result<AgentGateway> {
	let example = std::fs::read_to_string(concat!(
		env!("CARGO_MANIFEST_DIR"),
		"/../../examples/traffic-cross-app-access/identity-chaining/gateway.yaml"
	))?;
	let mut config = example.replace("port: 3000", "port: $PORT");
	for (name, value) in [
		("$AS_A_ISSUER", AS_A_ISSUER.to_string()),
		("$AS_A_AUDIENCE", AS_A_AUDIENCE.to_string()),
		("$AS_A_JWKS_URL", format!("{}/jwks", as_a.uri())),
		("$AS_A_TOKEN_URL", format!("{}/token", as_a.uri())),
		("$AS_A_CLIENT_ID", "gateway-at-a".to_string()),
		("$AS_A_CLIENT_SECRET", "a-secret".to_string()),
		("$AS_B_ISSUER", AS_B_ISSUER.to_string()),
		("$AS_B_TOKEN_URL", format!("{}/token", as_b.uri())),
		("$AS_B_CLIENT_ID", "gateway-at-b".to_string()),
		("$AS_B_CLIENT_SECRET", "b-secret".to_string()),
		("$MCP_B_SCOPE", MCP_B_SCOPE.to_string()),
		("$MCP_B_URL", format!("http://{}/mcp", mcp_b.addr)),
	] {
		assert!(config.contains(name), "example no longer uses {name}");
		config = config.replace(name, &value);
	}
	let unfilled = config
		.lines()
		.filter(|line| !line.trim_start().starts_with('#') && line.replace("$PORT", "").contains('$'))
		.collect::<Vec<_>>();
	assert!(
		unfilled.is_empty(),
		"example has placeholders this test does not fill: {unfilled:?}"
	);
	AgentGateway::new(format!("config: {{}}\n{config}")).await
}

fn domain_a_token() -> String {
	sign(&json!({
		"iss": AS_A_ISSUER,
		"aud": AS_A_AUDIENCE,
		"sub": "alice",
		"exp": now() + 300,
	}))
}

async fn mcp_client(
	gateway: &AgentGateway,
	token: &str,
) -> anyhow::Result<RunningService<RoleClient, ClientConfig>> {
	let transport = StreamableHttpClientTransport::<reqwest::Client>::from_config(
		StreamableHttpClientTransportConfig::with_uri(format!(
			"http://127.0.0.1:{}/mcp",
			gateway.port()
		))
		.auth_header(token.to_string()),
	);
	Ok(
		ClientConfig::new(
			ClientCapabilities::default(),
			Implementation::new("identity-chaining-test".to_string(), "0".to_string()),
		)
		.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE)
		.serve(transport)
		.await?,
	)
}

async fn authorization_server_a(grant_audience: &'static str) -> MockServer {
	let server = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/jwks"))
		.respond_with(ResponseTemplate::new(200).set_body_json(test_jwks()))
		.mount(&server)
		.await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(move |req: &wiremock::Request| {
			let form = form(&req.body);
			if form["client_id"] != "gateway-at-a" || form["client_secret"] != "a-secret" {
				return invalid_grant();
			}
			let Ok(subject) = verify(&form["subject_token"], (AS_A_ISSUER, AS_A_AUDIENCE)) else {
				return invalid_grant();
			};
			let grant = sign(&json!({
				"iss": AS_A_ISSUER,
				"aud": grant_audience,
				"sub": subject["sub"],
				"exp": now() + 60,
			}));
			ResponseTemplate::new(200).set_body_json(json!({
				"access_token": grant,
				"issued_token_type": JWT_TOKEN_TYPE,
				"token_type": "N_A",
				"expires_in": 60,
			}))
		})
		.mount(&server)
		.await;
	server
}

async fn authorization_server_b() -> MockServer {
	let server = MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(|req: &wiremock::Request| {
			let form = form(&req.body);
			if form["client_id"] != "gateway-at-b" || form["client_secret"] != "b-secret" {
				return invalid_grant();
			}
			if verify(&form["assertion"], (AS_A_ISSUER, AS_B_ISSUER)).is_err() {
				return invalid_grant();
			}
			ResponseTemplate::new(200).set_body_json(json!({
				"access_token": DOMAIN_B_TOKEN,
				"token_type": "Bearer",
				"expires_in": 300,
			}))
		})
		.mount(&server)
		.await;
	server
}

struct DomainBMcpServer {
	addr: std::net::SocketAddr,
	credentials: Arc<StdMutex<Vec<Option<String>>>>,
}

async fn domain_b_mcp_server() -> DomainBMcpServer {
	let credentials = Arc::<StdMutex<Vec<Option<String>>>>::default();
	let service = StreamableHttpService::new(
		|| Ok(DomainBServer),
		LocalSessionManager::default().into(),
		StreamableHttpServerConfig::default()
			.with_sse_retry(None)
			.with_sse_keep_alive(None),
	);
	let recorded = credentials.clone();
	let router = axum::Router::new()
		.nest_service("/mcp", service)
		.layer(axum::middleware::from_fn(
			move |req: axum::extract::Request, next: axum::middleware::Next| {
				let recorded = recorded.clone();
				async move {
					recorded.lock().unwrap().push(
						req
							.headers()
							.get(header::AUTHORIZATION)
							.map(|value| value.to_str().unwrap().to_string()),
					);
					next.run(req).await
				}
			},
		));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, router).await });
	DomainBMcpServer { addr, credentials }
}

struct DomainBServer;

#[tool_router]
impl DomainBServer {
	#[tool(description = "Reply pong")]
	fn ping(&self) -> Result<CallToolResult, ErrorData> {
		Ok(CallToolResult::success(vec![ContentBlock::text("pong")]))
	}
}

#[tool_handler]
impl ServerHandler for DomainBServer {
	fn get_info(&self) -> ServerConfig {
		ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
	}
}

fn sign(claims: &Value) -> String {
	jsonwebtoken::encode(
		&Header {
			alg: Algorithm::ES256,
			kid: Some(TEST_KEY_ID.into()),
			..Header::default()
		},
		claims,
		&EncodingKey::from_ec_pem(TEST_PRIVATE_KEY_PEM.as_bytes()).unwrap(),
	)
	.unwrap()
}

fn verify(token: &str, (issuer, audience): (&str, &str)) -> jsonwebtoken::errors::Result<Value> {
	let mut validation = Validation::new(Algorithm::ES256);
	validation.set_issuer(&[issuer]);
	validation.set_audience(&[audience]);
	let key = DecodingKey::from_jwk(&test_jwks().keys[0])?;
	jsonwebtoken::decode::<Value>(token, &key, &validation).map(|data| data.claims)
}

fn invalid_grant() -> ResponseTemplate {
	ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"}))
}

fn form(body: &[u8]) -> HashMap<String, String> {
	form_urlencoded::parse(body).into_owned().collect()
}

async fn token_requests(server: &MockServer) -> Vec<HashMap<String, String>> {
	server
		.received_requests()
		.await
		.unwrap()
		.into_iter()
		.filter(|req| req.url.path() == "/token")
		.map(|req| form(&req.body))
		.collect()
}

fn now() -> u64 {
	jsonwebtoken::get_current_timestamp()
}
