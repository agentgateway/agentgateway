use std::time::{Duration, Instant};

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};

use crate::common::gateway::AgentGateway;

#[tokio::test]
async fn hybrid_resources_reload_and_survive_restart() -> anyhow::Result<()> {
	let dir = tempfile::tempdir()?;
	let database_url = format!("sqlite://{}", dir.path().join("config.db").display());
	let config = hybrid_config(&database_url);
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

#[tokio::test]
async fn hybrid_api_key_can_read_only_its_own_budget() -> anyhow::Result<()> {
	let dir = tempfile::tempdir()?;
	let database_url = format!("sqlite://{}", dir.path().join("config.db").display());
	let config = hybrid_config(&database_url)
		+ r#"  pathPrefix: /llm
  policies:
    apiKey:
      mode: permissive
      keys: []
"#;
	let gateway = AgentGateway::new(config).await?;
	let budget = |amount| {
		json!({
			"name": "tokens",
			"limit": {"unit": "Tokens", "amount": amount},
			"onBudgetExceeded": "Block"
		})
	};
	let response = gateway
		.send_request_json_method(
			Method::PUT,
			"http://localhost/api/config/resources/llm.apiKey",
			json!({"resources": [
				{"value": {"key": "sk-budget", "metadata": {"name": "shared"}, "budgets": [budget(0)]}},
				{"value": {"key": "sk-other", "metadata": {"name": "shared"}, "budgets": [budget(40)]}},
				{"value": {"key": "sk-unbudgeted", "metadata": {"name": "shared"}}}
			]}),
		)
		.await;
	let status = response.status();
	let body = response.into_body().collect().await?.to_bytes();
	assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

	let client = reqwest::Client::new();
	let get = |path: &str| client.get(format!("http://localhost:{}{path}", gateway.port()));
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		let response = get("/llm/v1/models")
			.bearer_auth("sk-budget")
			.send()
			.await?;
		if response.status() == StatusCode::TOO_MANY_REQUESTS {
			break;
		}
		anyhow::ensure!(Instant::now() < deadline, "budgeted DB key was not loaded");
		tokio::time::sleep(Duration::from_millis(25)).await;
	}
	assert_eq!(
		get("/llm/v1/models")
			.bearer_auth("sk-other")
			.send()
			.await?
			.status(),
		StatusCode::OK
	);

	let path = "/llm/v1/budget?apiKeyName=shared";
	for (key, expected) in [("sk-budget", "0"), ("sk-other", "40")] {
		let response = get(path).bearer_auth(key).send().await?;
		assert_eq!(response.status(), StatusCode::OK, "budget status for {key}");
		assert_eq!(response.headers()["cache-control"], "no-store");
		let body: Value = serde_json::from_slice(&response.bytes().await?)?;
		let budgets = body["budgets"].as_array().expect("budget status array");
		assert_eq!(budgets.len(), 1);
		assert_eq!(budgets[0]["name"], "tokens");
		assert_eq!(budgets[0]["limit"]["amount"], expected);
		assert_eq!(budgets[0]["usage"]["remaining"], expected);
		assert_eq!(budgets[0]["usage"]["exceeded"], expected == "0");
	}
	let response = get(path).bearer_auth("sk-unbudgeted").send().await?;
	assert_eq!(response.status(), StatusCode::OK);
	let body: Value = serde_json::from_slice(&response.bytes().await?)?;
	assert_eq!(body["budgets"], json!([]));
	assert_eq!(get(path).send().await?.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(
		get(path).bearer_auth("sk-invalid").send().await?.status(),
		StatusCode::UNAUTHORIZED
	);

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
