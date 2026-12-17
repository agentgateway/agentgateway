use std::time::{Duration, Instant};

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};

use crate::common::gateway::AgentGateway;
use crate::tests::substrate::{
	ActorMcpSession, ReplaceablePolicyHandler, actor_completions_request, actor_get_request,
	actor_tunnel_request, mcp_calls_received, mcp_server_mock,
};

#[tokio::test]
async fn hybrid_resources_reload_and_survive_restart() -> anyhow::Result<()> {
	let dir = tempfile::tempdir()?;
	let database_url = format!("sqlite://{}", dir.path().join("config.db").display());
	let config = hybrid_config(&database_url);
	// TODO(mk): Close the race between unused_port() releasing the port and the database gateway binding it.
	let traffic_gateway_port = unused_port()?;

	let gateway = AgentGateway::new(config.clone()).await?;
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/llm.policy/notAPolicy",
			json!({"value": {}}),
		)
		.await;
	anyhow::ensure!(
		response.status() == StatusCode::UNPROCESSABLE_ENTITY,
		"unknown policy should be rejected by local config validation: {}",
		response.status()
	);
	put_model(&gateway, "db-model").await?;
	put_cors_policy(&gateway).await?;
	put_traffic_gateway(&gateway, traffic_gateway_port).await?;
	put_traffic_route(&gateway).await?;
	wait_for_models(&gateway, &["db-model"]).await?;
	wait_for_traffic_route(&gateway).await?;
	gateway.shutdown().await;

	let gateway = AgentGateway::new(config).await?;
	assert_resource(&gateway, "db-model").await?;
	assert_cors_policy(&gateway).await?;
	assert_traffic_gateway(&gateway).await?;
	wait_for_models(&gateway, &["db-model"]).await?;
	wait_for_traffic_route(&gateway).await?;

	put_model(&gateway, "renamed-model").await?;
	assert_resource(&gateway, "renamed-model").await?;
	wait_for_models(&gateway, &["renamed-model"]).await?;

	let response = gateway
		.send_request(
			Method::DELETE,
			"http://localhost/api/config/resources/llm.model/model-e2e",
		)
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	wait_for_models(&gateway, &[]).await?;

	Ok(())
}

fn unused_port() -> anyhow::Result<u16> {
	let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
	Ok(listener.local_addr()?.port())
}

async fn put_traffic_gateway(gateway: &AgentGateway, port: u16) -> anyhow::Result<()> {
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/traffic.gateway",
			json!({
				"resources": [{
					"value": {
						"name": "database",
						"port": port
					}
				}]
			}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	anyhow::ensure!(
		status == StatusCode::OK,
		"traffic gateway upsert failed ({status}): {}",
		String::from_utf8_lossy(&body)
	);
	Ok(())
}

async fn assert_traffic_gateway(gateway: &AgentGateway) -> anyhow::Result<()> {
	let response = gateway
		.send_request(
			Method::GET,
			"http://localhost/api/config/resources/traffic.gateway",
		)
		.await;
	anyhow::ensure!(
		response.status() == StatusCode::OK,
		"traffic gateway resource list failed: {}",
		response.status()
	);
	let body = response.into_body().collect().await?.to_bytes();
	let value: Value = serde_json::from_slice(&body)?;
	anyhow::ensure!(
		value["resources"].as_array().is_some_and(|resources| {
			resources.iter().any(|resource| {
				resource["source"] == "database"
					&& resource["id"] == "database"
					&& resource["value"]["name"] == "database"
			})
		}),
		"persisted traffic gateway did not match: {value}"
	);
	Ok(())
}

async fn put_traffic_route(gateway: &AgentGateway) -> anyhow::Result<()> {
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/traffic.route",
			json!({
				"resources": [{
					"value": {
						"name": "db-route",
						"gateways": ["default"],
						"matches": [{"path": {"exact": "/db-route"}}],
						"policies": {
							"directResponse": {
								"body": "database route",
								"status": 200
							}
						}
					}
				}]
			}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	anyhow::ensure!(
		status == StatusCode::OK,
		"traffic route upsert failed ({status}): {}",
		String::from_utf8_lossy(&body)
	);
	Ok(())
}

async fn wait_for_traffic_route(gateway: &AgentGateway) -> anyhow::Result<()> {
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		let response = gateway
			.send_request(Method::GET, "http://localhost/db-route")
			.await;
		if response.status() == StatusCode::OK {
			let body = response.into_body().collect().await?.to_bytes();
			if body == "database route" {
				return Ok(());
			}
		}
		if Instant::now() >= deadline {
			anyhow::bail!("timed out waiting for DB-backed traffic route");
		}
		tokio::time::sleep(Duration::from_millis(25)).await;
	}
}

async fn put_cors_policy(gateway: &AgentGateway) -> anyhow::Result<()> {
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/llm.policy/cors",
			json!({
				"value": {
					"allowOrigins": ["https://example.com"],
					"allowMethods": ["POST"],
					"allowHeaders": ["*"]
				}
			}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	anyhow::ensure!(
		status == StatusCode::OK,
		"policy upsert failed ({status}): {}",
		String::from_utf8_lossy(&body)
	);
	Ok(())
}

async fn assert_cors_policy(gateway: &AgentGateway) -> anyhow::Result<()> {
	let response = gateway
		.send_request(
			Method::GET,
			"http://localhost/api/config/resources/llm.policy",
		)
		.await;
	anyhow::ensure!(
		response.status() == StatusCode::OK,
		"policy resource list failed: {}",
		response.status()
	);
	let body = response.into_body().collect().await?.to_bytes();
	let value: Value = serde_json::from_slice(&body)?;
	anyhow::ensure!(
		value["resources"].as_array().is_some_and(|resources| {
			resources.len() == 1
				&& resources[0]["id"] == "cors"
				&& resources[0]["value"]["allowOrigins"][0] == "https://example.com"
		}),
		"persisted CORS policy did not match: {value}"
	);
	Ok(())
}

fn hybrid_config(database_url: &str) -> String {
	format!(
		r#"
config:
  database:
    url: {database_url}
  storage:
    mode: hybrid
gateways:
  default:
    port: $PORT
ui:
  gateways: default
llm:
  gateways: default
  models: []
"#,
	)
}

async fn put_model(gateway: &AgentGateway, name: &str) -> anyhow::Result<()> {
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/llm.model",
			json!({
				"resources": [{
					"value": {
						"id": "model-e2e",
						"name": name,
						"provider": "ollama",
						"params": {"model": "llama3"}
					}
				}]
			}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	anyhow::ensure!(
		status == StatusCode::OK,
		"model upsert failed ({status}): {}",
		String::from_utf8_lossy(&body)
	);
	Ok(())
}

async fn assert_resource(gateway: &AgentGateway, expected_name: &str) -> anyhow::Result<()> {
	let response = gateway
		.send_request(
			Method::GET,
			"http://localhost/api/config/resources/llm.model",
		)
		.await;
	anyhow::ensure!(
		response.status() == StatusCode::OK,
		"resource list failed: {}",
		response.status()
	);
	let body = response.into_body().collect().await?.to_bytes();
	let value: Value = serde_json::from_slice(&body)?;
	anyhow::ensure!(
		value["resources"].as_array().is_some_and(|resources| {
			resources.len() == 1
				&& resources[0]["id"] == "model-e2e"
				&& resources[0]["value"]["name"] == expected_name
		}),
		"persisted resource did not match model-e2e/{expected_name}: {value}"
	);
	Ok(())
}

async fn wait_for_models(gateway: &AgentGateway, expected: &[&str]) -> anyhow::Result<()> {
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		let response = gateway
			.send_request(Method::GET, "http://localhost/v1/models")
			.await;
		if response.status() == StatusCode::OK {
			let body = response.into_body().collect().await?.to_bytes();
			let value: Value = serde_json::from_slice(&body)?;
			let models = value["data"]
				.as_array()
				.into_iter()
				.flatten()
				.filter_map(|model| model["id"].as_str())
				.collect::<Vec<_>>();
			if models == expected {
				return Ok(());
			}
		}
		if Instant::now() >= deadline {
			anyhow::bail!("timed out waiting for models {expected:?}");
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

/// An MCP client outside any sandbox. It reaches the catalog through plain
/// routes on the test gateway that name the same two routers as the actor routes.
struct FrontDoor {
	port: u16,
	client: reqwest::Client,
}

impl FrontDoor {
	fn request(&self, method: Method, host: &str, path: &str) -> reqwest::RequestBuilder {
		self
			.client
			.request(method, format!("http://127.0.0.1:{}{path}", self.port))
			.header(http::header::HOST, host)
	}

	async fn json(&self, host: &str, path: &str) -> anyhow::Result<(StatusCode, Value)> {
		let response = self.request(Method::GET, host, path).send().await?;
		let status = response.status();
		let body = response.bytes().await?;
		Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
	}

	/// Sends one MCP message, returning the status, the session the gateway assigned, and the
	/// answer, which arrives as JSON or as the last event of a stream.
	async fn mcp(
		&self,
		path: &str,
		session: Option<&str>,
		message: Value,
	) -> anyhow::Result<(StatusCode, Option<String>, Value)> {
		let mut request = self
			.request(Method::POST, "mcp.internal", path)
			.header(http::header::ACCEPT, "application/json, text/event-stream")
			.json(&message);
		if let Some(session) = session {
			request = request
				.header("mcp-session-id", session)
				.header("mcp-protocol-version", "2025-06-18");
		}
		let response = request.send().await?;
		let status = response.status();
		let session = response
			.headers()
			.get("mcp-session-id")
			.and_then(|id| id.to_str().ok())
			.map(str::to_owned);
		let body = response.text().await?;
		let answer = body
			.lines()
			.filter_map(|line| line.strip_prefix("data:"))
			.filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
			.next_back()
			.or_else(|| serde_json::from_str(&body).ok())
			.unwrap_or(Value::String(body));
		Ok((status, session, answer))
	}

	/// Opens a session with the server at `path` and lists its tools. `Err` holds the status and
	/// body of a refused message. A reload between two messages ends the session, which refuses the
	/// second with its own 404.
	async fn tool_names(
		&self,
		path: &str,
	) -> anyhow::Result<Result<Vec<String>, (StatusCode, Value)>> {
		let (status, session, answer) = self
			.mcp(
				path,
				None,
				json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
					"protocolVersion": "2025-06-18",
					"capabilities": {},
					"clientInfo": {"name": "front-door", "version": "1"},
				}}),
			)
			.await?;
		if status != StatusCode::OK {
			return Ok(Err((status, answer)));
		}
		let session = session.as_deref();
		self
			.mcp(
				path,
				session,
				json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
			)
			.await?;
		let (status, _, answer) = self
			.mcp(
				path,
				session,
				json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
			)
			.await?;
		if status != StatusCode::OK {
			return Ok(Err((status, answer)));
		}
		let mut names = answer["result"]["tools"]
			.as_array()
			.ok_or_else(|| anyhow::anyhow!("no tools in {answer}"))?
			.iter()
			.filter_map(|tool| tool["name"].as_str().map(str::to_owned))
			.collect::<Vec<_>>();
		names.sort_unstable();
		Ok(Ok(names))
	}

	/// Waits for a reload to give the server at `path` exactly these tools; none means no server
	/// is served at the path.
	async fn wait_for_tools(&self, path: &str, expected: Option<&[&str]>) -> anyhow::Result<()> {
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			let got = self.tool_names(path).await?;
			let reached = match (&got, expected) {
				(Ok(names), Some(expected)) => names == expected,
				(Err((status, _)), None) => *status == StatusCode::NOT_FOUND,
				_ => false,
			};
			if reached {
				return Ok(());
			}
			if Instant::now() >= deadline {
				anyhow::bail!("timed out waiting for {path} to serve {expected:?}; last: {got:?}");
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	}

	async fn wait_for_models(&self, expected: &[&str]) -> anyhow::Result<Value> {
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			let (status, body) = self.json("llm.internal", "/v1/models").await?;
			let mut models = body["data"]
				.as_array()
				.into_iter()
				.flatten()
				.filter_map(|model| model["id"].as_str())
				.collect::<Vec<_>>();
			models.sort_unstable();
			if status == StatusCode::OK && models == expected {
				return Ok(body);
			}
			if Instant::now() >= deadline {
				anyhow::bail!("timed out waiting for models {expected:?}; last: {status} {body}");
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	}
}

async fn put_resources(gateway: &AgentGateway, kind: &str, values: Value) -> anyhow::Result<Value> {
	let resources = values
		.as_array()
		.expect("a list of resource values")
		.iter()
		.map(|value| json!({"value": value}))
		.collect::<Vec<_>>();
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			&format!("http://localhost/api/config/resources/{kind}"),
			json!({"resources": resources}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	anyhow::ensure!(
		status == StatusCode::OK,
		"{kind} upsert failed ({status}): {}",
		String::from_utf8_lossy(&body)
	);
	Ok(serde_json::from_slice(&body)?)
}

/// Deletes a resource. An ID is one path segment, so the `/` of an endpoint path is escaped.
async fn delete_resource(gateway: &AgentGateway, kind: &str, id: &str) -> anyhow::Result<()> {
	let response = gateway
		.send_request(
			Method::DELETE,
			&format!(
				"http://localhost/api/config/resources/{kind}/{}",
				id.replace('/', "%2F")
			),
		)
		.await;
	anyhow::ensure!(
		response.status() == StatusCode::OK,
		"{kind}/{id} delete failed: {}",
		response.status()
	);
	Ok(())
}

fn resource_ids(response: &Value) -> Vec<&str> {
	response["resources"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|resource| resource["id"].as_str())
		.collect()
}

/// Substrate's egress gateway as a second gateway on the same config store. It
/// is loaded from the store the way a running gateway reloads, and serves actors.
struct EgressGateway {
	gateway: agentgateway::test_helpers::proxymock::TestBind,
	file: agentgateway::ConfigSource,
	store: agentgateway::config_store::ConfigResourceStore,
	state: agentgateway::store::BindPreviousState,
	policy: std::sync::Arc<std::sync::Mutex<protos::ateapi::EgressPolicy>>,
	_api: agentgateway::test_helpers::MockInstance,
}

impl EgressGateway {
	const BIND: &str = "bind/15035";

	async fn new(database_url: &str) -> anyhow::Result<Self> {
		let policy = std::sync::Arc::new(std::sync::Mutex::new(protos::ateapi::EgressPolicy {
			rules: ["llm.internal", "mcp.internal"]
				.into_iter()
				.map(|host| protos::ateapi::EgressRule {
					http: Some(protos::ateapi::HttpRule {
						hostnames: vec![host.to_owned()],
						..Default::default()
					}),
					..Default::default()
				})
				.collect(),
			..Default::default()
		}));
		let api = agentgateway::test_helpers::ateapimock::AteApiMock::new({
			let policy = policy.clone();
			move || ReplaceablePolicyHandler {
				policy: policy.clone(),
			}
		})
		.spawn()
		.await;
		let file = format!(
			r#"
config:
  database:
    url: {database_url}
  storage:
    mode: hybrid
frontendPolicies:
  connect:
    mode: tunnel
  substrateEgressActorResolution:
    host: {api}
gateways:
  egress:
    port: 15035
    bindAddress: 127.0.0.1
llm:
  gateways: llm-internal
mcp:
  gateways: mcp-internal
binds:
- mode: internal
  protocol: AUTO
  listeners:
  - protocol: HTTP
    routes:
    - backends:
      - dynamic: {{}}
      policies:
        substrateEgress: &egressPolicy
          host: {api}
  - name: llm-internal
    hostname: llm.internal
    protocol: HTTP
    routes: []
  - name: mcp-internal
    hostname: mcp.internal
    protocol: HTTP
    routes: []
policies:
- name:
    name: llm-egress
    namespace: ""
  target:
    gateway:
      gatewayName: default
      gatewayNamespace: default
      listenerName: llm-internal
  phase: route
  policy:
    substrateEgress: *egressPolicy
- name:
    name: mcp-egress
    namespace: ""
  target:
    gateway:
      gatewayName: default
      gatewayNamespace: default
      listenerName: mcp-internal
  phase: route
  policy:
    substrateEgress: *egressPolicy
"#,
			api = api.address,
		);
		let store = agentgateway::config_store::setup(&agentgateway::database::DatabaseConfig {
			url: database_url.to_owned(),
			max_connections: Some(1),
		})
		.await?;
		let mut egress = Self {
			gateway: agentgateway::test_helpers::proxymock::setup_proxy_test("{}")?,
			file: agentgateway::ConfigSource::Static(file.into()),
			store,
			state: Default::default(),
			policy,
			_api: api,
		};
		egress.reload().await?;
		Ok(egress)
	}

	/// Loads the file config with the stored resources laid over it, as a config store change
	/// makes a running gateway do. Returns the ports of the binds in the loaded config.
	async fn reload(&mut self) -> anyhow::Result<Vec<u16>> {
		let materialized =
			agentgateway::config_store::materialize_hybrid_config(&self.file, &self.store).await?;
		let pi = &self.gateway.pi;
		let resources = agentgateway::resource_manager::ResourceFetcher::direct(pi.upstream.clone());
		let normalized = agentgateway::types::local::NormalizedLocalConfig::from_expanded(
			pi.cfg.as_ref(),
			&resources,
			pi.cfg.gateway(),
			materialized,
		)
		.await?;
		let ports = normalized
			.binds
			.iter()
			.map(|bind| bind.address.port())
			.collect();
		self.state = pi.stores.binds.sync_local(
			normalized.binds,
			normalized.listener_routes,
			normalized.listener_tcp_routes,
			normalized.listener_udp_routes,
			normalized.policies,
			normalized.backends,
			normalized.route_groups,
			std::mem::take(&mut self.state),
		)?;
		Ok(ports)
	}

	async fn get(&self, host: &str, path: &str) -> (StatusCode, Value) {
		actor_tunnel_request(&self.gateway, Self::BIND, 80, actor_get_request(host, path)).await
	}

	async fn mcp(&self, path: &'static str) -> (ActorMcpSession<'_>, StatusCode, Value) {
		ActorMcpSession::initialize(&self.gateway, Self::BIND, path, "Bearer caller-token").await
	}
}

fn catalog_config(database_url: &str) -> String {
	format!(
		r#"
config:
  database:
    url: {database_url}
  storage:
    mode: hybrid
gateways:
  default:
    port: $PORT
    listeners:
    - name: ui
    - name: llm
      hostname: llm.internal
    - name: mcp
      hostname: mcp.internal
ui:
  gateways: default/ui
llm:
  gateways: default/llm
mcp:
  gateways: default/mcp
"#,
	)
}

/// The catalog of models and MCP servers lives in the config store. The file
/// holds only empty `llm:` and `mcp:` sections and the two router routes, so an entry written
/// through the REST API is served without a restart and without a change to the file.
///
/// Two gateways share the store. The first is a whole gateway, written to through its REST API
/// and reloaded by its own store watcher; its router routes are plain routes, because the actor
/// tunnel needs the in-memory test proxy. The second is Substrate's egress gateway in that test
/// proxy, loaded from the same store, which shows the stored entries reach actors.
#[tokio::test]
async fn hybrid_catalog_entries_are_served_through_the_routers() -> anyhow::Result<()> {
	let dir = tempfile::tempdir()?;
	let database_url = format!("sqlite://{}", dir.path().join("config.db").display());
	let alpha = mcp_server_mock("alpha").await;
	let beta = mcp_server_mock("beta").await;
	let openai = agentgateway::test_helpers::proxymock::body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let anthropic = agentgateway::test_helpers::proxymock::body_mock(include_bytes!(
		"../../../llm/src/tests/response/anthropic/basic.json"
	))
	.await;
	let mcp_host =
		|server: &wiremock::MockServer| format!("http://localhost:{}/mcp", server.address().port());

	let gateway = AgentGateway::new(catalog_config(&database_url)).await?;
	let front = FrontDoor {
		port: gateway.port(),
		client: reqwest::Client::new(),
	};

	// With nothing stored, both routers answer and hold nothing.
	front.wait_for_models(&[]).await?;
	let Err((status, _)) = front.tool_names("/solo/mcp").await? else {
		anyhow::bail!("no server is stored yet");
	};
	assert_eq!(status, StatusCode::NOT_FOUND);
	let mut egress = EgressGateway::new(&database_url).await?;
	let (_, status, body) = egress.mcp("/solo/mcp").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
	let (status, body) = egress.get("llm.internal", "/v1/models").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"], json!([]), "{body}");
	let (status, body) = actor_tunnel_request(
		&egress.gateway,
		EgressGateway::BIND,
		80,
		actor_completions_request("gpt-catalog"),
	)
	.await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
	assert_eq!(body["error"]["code"], "model_not_found", "{body}");

	// One target with an endpoint is a server of its own.
	let stored = put_resources(
		&gateway,
		"mcp.target",
		json!([{"name": "alpha", "endpoint": "/solo/mcp", "mcp": {"host": mcp_host(&alpha)}}]),
	)
	.await?;
	assert_eq!(resource_ids(&stored), ["/solo/mcp:alpha"]);
	front.wait_for_tools("/solo/mcp", Some(&["echo"])).await?;

	// Settings stored for the endpoint apply to it: here, tool names always carry the target name.
	let stored = put_resources(
		&gateway,
		"mcp.settings",
		json!([{"endpoint": "/solo/mcp", "prefixMode": "always"}]),
	)
	.await?;
	assert_eq!(resource_ids(&stored), ["/solo/mcp"]);
	front
		.wait_for_tools("/solo/mcp", Some(&["alpha_echo"]))
		.await?;

	// Two targets on one endpoint are one merged server. One of them has a credential the gateway
	// holds.
	let stored = put_resources(
		&gateway,
		"mcp.target",
		json!([
			{"name": "alpha", "endpoint": "/merged/mcp", "mcp": {"host": mcp_host(&alpha)}},
			{"name": "beta", "endpoint": "/merged/mcp", "mcp": {"host": mcp_host(&beta)},
				"policies": {"backendAuth": {"key": "gateway-held-token"}}},
		]),
	)
	.await?;
	assert_eq!(
		resource_ids(&stored),
		["/merged/mcp:alpha", "/merged/mcp:beta"]
	);
	put_resources(
		&gateway,
		"mcp.settings",
		json!([{"endpoint": "/merged/mcp", "prefixMode": "always", "failureMode": "failOpen"}]),
	)
	.await?;
	front
		.wait_for_tools("/merged/mcp", Some(&["alpha_echo", "beta_echo"]))
		.await?;

	// Two models, each with its own upstream. A base URL holds the path prefix too: the provider's
	// own path, such as `/messages`, is appended to it. The key of the first model comes from the
	// gateway's environment; cargo sets this variable for the test.
	let stored = put_resources(
		&gateway,
		"llm.model",
		json!([
			{"name": "gpt-catalog", "provider": "openAI", "params": {
				"baseUrl": format!("http://localhost:{}/v1", openai.address().port()),
				"apiKey": "$CARGO_PKG_NAME",
			}},
			{"name": "claude-catalog", "provider": "anthropic", "params": {
				"baseUrl": format!("http://localhost:{}/v1", anthropic.address().port()),
				"apiKey": "gateway-anthropic-key",
			}},
		]),
	)
	.await?;
	assert_eq!(resource_ids(&stored), ["gpt-catalog", "claude-catalog"]);
	let listed = front
		.wait_for_models(&["claude-catalog", "gpt-catalog"])
		.await?;

	// The egress gateway, loaded from the same store, serves the same entries to actors.
	let ports = egress.reload().await?;
	// The stored entries join the file's sections, so neither section opens its default port. The
	// internal bind has port 0 and opens no socket.
	assert_eq!(ports, [15035, 0]);
	let (mut solo, status, body) = egress.mcp("/solo/mcp").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(solo.tool_names().await, ["alpha_echo"]);
	assert_eq!(solo.call_tool("alpha_echo").await, "alpha:echo");
	let (mut merged, status, body) = egress.mcp("/merged/mcp").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(merged.tool_names().await, ["alpha_echo", "beta_echo"]);
	assert_eq!(merged.call_tool("beta_echo").await, "beta:echo");
	let beta_calls = mcp_calls_received(&beta, "tools/call").await;
	assert_eq!(beta_calls.len(), 1);
	assert_eq!(
		beta_calls[0].0[http::header::AUTHORIZATION],
		"Bearer gateway-held-token"
	);

	// The model list tells a sandbox runtime which request format each model takes.
	let (status, actor_listed) = egress.get("llm.internal", "/v1/models").await;
	assert_eq!(status, StatusCode::OK, "{actor_listed}");
	assert_eq!(actor_listed, listed);
	let endpoints = |model: &str| {
		actor_listed["data"]
			.as_array()
			.unwrap()
			.iter()
			.find(|entry| entry["id"] == model)
			.unwrap_or_else(|| panic!("{model} is not listed in {actor_listed}"))["preferred_endpoints"]
			.clone()
	};
	assert_eq!(
		endpoints("gpt-catalog"),
		json!(["/chat/completions", "/responses"])
	);
	assert_eq!(endpoints("claude-catalog"), json!(["/messages"]));
	let (status, model) = egress
		.get("llm.internal", "/v1/models/claude-catalog")
		.await;
	assert_eq!(status, StatusCode::OK, "{model}");
	assert_eq!(
		model["preferred_endpoints"],
		json!(["/messages"]),
		"{model}"
	);

	// Each stored model is answered by its own upstream, with the gateway's key for it.
	let (status, body) = actor_tunnel_request(
		&egress.gateway,
		EgressGateway::BIND,
		80,
		actor_completions_request("gpt-catalog"),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let requests = openai.received_requests().await.unwrap();
	assert_eq!(requests.len(), 1);
	assert_eq!(requests[0].url.path(), "/v1/chat/completions");
	assert_eq!(
		requests[0].headers[http::header::AUTHORIZATION],
		"Bearer agentgateway"
	);
	let (status, body) = actor_tunnel_request(
		&egress.gateway,
		EgressGateway::BIND,
		80,
		http::Request::builder()
			.method(Method::POST)
			.uri("/v1/messages")
			.header(http::header::HOST, "llm.internal")
			.header("x-api-key", "sandbox-placeholder")
			.header(http::header::CONTENT_TYPE, "application/json")
			.body(agentgateway::http::Body::from(
				json!({
					"model": "claude-catalog",
					"max_tokens": 16,
					"messages": [{"role": "user", "content": "hello"}]
				})
				.to_string(),
			))?,
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let requests = anthropic.received_requests().await.unwrap();
	assert_eq!(requests.len(), 1);
	assert_eq!(requests[0].url.path(), "/v1/messages");
	assert_eq!(requests[0].headers["x-api-key"], "gateway-anthropic-key");

	// An entry is its targets and its settings. Deleting all of them removes the entry.
	delete_resource(&gateway, "mcp.target", "/merged/mcp:alpha").await?;
	front
		.wait_for_tools("/merged/mcp", Some(&["beta_echo"]))
		.await?;
	delete_resource(&gateway, "mcp.target", "/merged/mcp:beta").await?;
	delete_resource(&gateway, "mcp.settings", "/merged/mcp").await?;
	front.wait_for_tools("/merged/mcp", None).await?;
	delete_resource(&gateway, "llm.model", "gpt-catalog").await?;
	front.wait_for_models(&["claude-catalog"]).await?;
	egress.reload().await?;
	let (_, status, body) = egress.mcp("/merged/mcp").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
	let (_, status, body) = egress.mcp("/solo/mcp").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let (status, body) = egress.get("llm.internal", "/v1/models/gpt-catalog").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

	// An actor without a rule for either host gets neither, whatever is stored.
	egress.policy.lock().unwrap().rules.clear();
	let (_, status, body) = egress.mcp("/solo/mcp").await;
	assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
	let (status, body) = egress.get("llm.internal", "/v1/models").await;
	assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

	gateway.shutdown().await;
	Ok(())
}
