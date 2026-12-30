use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::BodyExt;
use tokio::runtime::Handle;

use super::*;

async fn spawn_admin(cfg: &str) -> (SocketAddr, agent_core::drain::DrainTrigger) {
	let config = Arc::new(crate::config::parse_config(cfg.to_string(), None).unwrap());
	let stores = crate::store::Stores::new(config.ipv6_enabled, config.threading_mode);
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
	(addr, drain_tx)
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
	let (addr, _drain_tx) = spawn_admin(cfg).await;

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
async fn loopback_admin_rejects_websites() {
	let (addr, _drain_tx) = spawn_admin("config:\n  adminAddr: localhost:0\n").await;
	for (host, origin, expected) in [
		("localhost:15000", "http://localhost:19000", 200),
		("evil.example:15000", "http://evil.example:15000", 403),
		("127.0.0.1:15000", "http://evil.example", 403),
	] {
		let resp = reqwest::Client::new()
			.get(format!("http://{addr}/config_dump"))
			.header("host", host)
			.header("origin", origin)
			.send()
			.await
			.unwrap();
		assert_eq!(resp.status(), expected, "host={host} origin={origin}");
	}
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
