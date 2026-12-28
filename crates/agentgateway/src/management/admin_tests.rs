use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::BodyExt;
use tokio::runtime::Handle;

use super::*;

async fn spawn_admin(
	cfg: &str,
) -> (
	SocketAddr,
	agent_core::drain::DrainTrigger,
	crate::store::BindStoreUpdater,
) {
	let config = Arc::new(crate::config::parse_config(cfg.to_string(), None).unwrap());
	let stores = crate::store::Stores::new(config.ipv6_enabled, config.threading_mode);
	let binds = stores.binds.clone();
	let client = crate::client::Client::new(&config.dns, None, Default::default(), None);
	let resource_manager =
		crate::resource_manager::ResourceManager::new(client).expect("resource manager");
	let shutdown = signal::Shutdown::new();
	let (drain_tx, drain_rx) = agent_core::drain::new();
	let svc = Service::new(
		config,
		crate::llm::catalog::ModelCatalog::empty(),
		None,
		stores,
		resource_manager,
		shutdown.trigger(),
		drain_rx,
		Handle::current(),
		&crate::ui::EMPTY_ASSETS_DIR,
	)
	.await
	.expect("admin server should bind");
	let addr = svc.address().expect("admin server should have an address");
	svc.spawn();
	(addr, drain_tx, binds)
}

#[tokio::test]
async fn test_admin_config_dump_redacts_secrets() {
	let cfg = r#"
config:
  adminAddr: localhost:0
  tracing:
    otlpEndpoint: http://localhost:4317
    headers:
      authorization: super-secret-otlp-token
      x-custom-header: visible-value
"#;
	let (addr, _drain_tx, _) = spawn_admin(cfg).await;

	let resp = reqwest::get(format!("http://{addr}/config_dump"))
		.await
		.expect("request should succeed");
	assert_eq!(resp.status(), reqwest::StatusCode::OK);

	let body = resp.text().await.unwrap();
	assert!(
		!body.contains("super-secret-otlp-token"),
		"config dump must not leak authorization header value: {body}"
	);
	assert!(
		body.contains("visible-value"),
		"config dump should preserve non-sensitive header values: {body}"
	);
}

#[tokio::test]
async fn trace_sse_stream_does_not_repoll_after_eof() {
	let stream = trace_sse_stream(crate::proxy::dtrace::TraceReceiver::closed_for_test());
	let mut body = crate::http::Body::from_stream(stream);

	assert!(
		body.frame().await.is_some(),
		"ready frame should be present"
	);
	assert!(body.frame().await.is_none(), "stream should report EOF");
	assert!(body.frame().await.is_none(), "stream must remain at EOF");
}

#[tokio::test]
async fn effective_policies() {
	use agent_xds::{Handler, XdsResource, XdsUpdate};
	use prost_reflect::DynamicMessage;

	use crate::types::proto::agent::Resource;

	let descriptor = protox::Compiler::new(["../protos/proto"])
		.unwrap()
		.open_file("resource.proto")
		.unwrap()
		.descriptor_pool()
		.get_message_by_name("agentgateway.dev.resource.Resource")
		.unwrap();
	for name in [
		"api_key_layers",
		"policy_overlap",
		"backend_layers",
		"ai_layers",
	] {
		let (addr, _drain_tx, binds) = spawn_admin("config:\n  adminAddr: localhost:0").await;
		let input = std::fs::read_to_string(format!(
			"src/management/testdata/effective_policies/{name}.yaml"
		))
		.unwrap();
		let resources: Vec<serde_json::Value> = crate::serdes::yaml::from_str(&input).unwrap();
		let mut updates = resources.into_iter().enumerate().map(|(i, json)| {
			let msg = DynamicMessage::deserialize(descriptor.clone(), json).unwrap();
			XdsUpdate::Update(XdsResource {
				name: format!("{name}/{i}").into(),
				resource: msg.transcode_to::<Resource>().unwrap(),
			})
		});
		binds.handle(Box::new(&mut updates)).unwrap();
		let response = reqwest::get(format!("http://{addr}/effective_policies"))
			.await
			.unwrap()
			.error_for_status()
			.unwrap();
		let body: serde_json::Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
		insta::with_settings!({
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => "testdata/effective_policies",
			sort_maps => true,
		}, {
			insta::assert_yaml_snapshot!(name, body);
		});
	}
}
