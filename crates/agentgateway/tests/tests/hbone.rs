use std::net::SocketAddr;
use std::sync::Arc;

use crate::common::gateway::AgentGateway;
use crate::common::hbone_server::{HboneTestServer, Mode, client_tls_config};
use crate::common::mock_ca_server::start_mock_ca_server;

#[tokio::test]
async fn test_hbone_gateway_serves_metrics() -> anyhow::Result<()> {
	use bytes::Bytes;
	use http::{Method, Request, StatusCode};
	use tokio::net::{TcpListener, TcpStream};

	agent_core::telemetry::testing::setup_test_logging();

	let ca_addr = start_mock_ca_server().await?;
	// Keep this listener open so the stats server can't be assigned the same port.
	let other_listener = TcpListener::bind("127.0.0.1:0").await?;
	let other_port = other_listener.local_addr()?.port();

	let (gw, stats_port) = start_metrics_gateway(ca_addr, other_port).await?;

	let tcp = TcpStream::connect(("127.0.0.1", gw.port())).await?;
	let tls = tokio_rustls::TlsConnector::from(Arc::new(client_tls_config("prometheus")))
		.connect(
			rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::UNSPECIFIED.into()),
			tcp,
		)
		.await?;
	let (h2, conn) = h2::client::handshake(tls).await?;
	tokio::spawn(conn);
	let mut h2 = h2.ready().await?;

	let mut connect = |authority: String| {
		let req = Request::builder()
			.method(Method::CONNECT)
			.uri(authority)
			.body(())
			.unwrap();
		h2.send_request(req, false).unwrap()
	};

	let (resp, mut send) = connect(format!("127.0.0.1:{stats_port}"));
	let resp = resp.await?;
	assert_eq!(resp.status(), StatusCode::OK);
	let mut recv = resp.into_body();
	send.send_data(
		Bytes::from_static(b"GET /metrics HTTP/1.1\r\nHost: agentgateway\r\nConnection: close\r\n\r\n"),
		true,
	)?;
	let mut body = Vec::new();
	while let Some(chunk) =
		tokio::time::timeout(std::time::Duration::from_secs(5), recv.data()).await?
	{
		let chunk = chunk?;
		recv.flow_control().release_capacity(chunk.len())?;
		body.extend_from_slice(&chunk);
	}
	let text = String::from_utf8_lossy(&body);
	assert!(text.starts_with("HTTP/1.1 200"), "{text}");
	assert!(text.contains("agentgateway_build_info"), "{text}");

	let (resp, _send) = connect(format!("127.0.0.1:{other_port}"));
	assert_eq!(resp.await?.status(), StatusCode::NOT_FOUND);

	gw.shutdown().await;
	Ok(())
}

async fn start_metrics_gateway(
	ca_addr: SocketAddr,
	other_port: u16,
) -> anyhow::Result<(AgentGateway, u16)> {
	const MAX_ATTEMPTS: usize = 5;
	let mut attempt = 1;
	loop {
		let stats_port = tokio::net::TcpListener::bind("127.0.0.1:0")
			.await?
			.local_addr()?
			.port();
		let gw_config = format!(
			r#"config:
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
  statsAddr: 0.0.0.0:{stats_port}
binds:
- port: $PORT
  tunnelProtocol: hboneGateway
  listeners:
  - name: default
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - host: 127.0.0.1:{other_port}
"#
		);
		match AgentGateway::new(gw_config).await {
			Ok(gw) => return Ok((gw, stats_port)),
			Err(error) if attempt < MAX_ATTEMPTS && is_addr_in_use(&error) => attempt += 1,
			Err(error) => return Err(error),
		}
	}
}

fn is_addr_in_use(error: &anyhow::Error) -> bool {
	error.chain().any(|cause| {
		cause
			.downcast_ref::<std::io::Error>()
			.is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
	})
}

#[tokio::test]
async fn test_hbone_gateway_accepts_service_hostname() -> anyhow::Result<()> {
	use http::{Method, Request, StatusCode};
	use tokio::net::{TcpListener, TcpStream};

	agent_core::telemetry::testing::setup_test_logging();

	let ca_addr = start_mock_ca_server().await?;
	let app_port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
	let backend_port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();

	let gw_config = format!(
		r#"config:
  network: ""
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
services:
  - name: "gateway"
    namespace: "default"
    hostname: "gateway.default.svc.cluster.local"
    vips:
      - "/127.0.0.3"
    ports:
      80: {app_port}
binds:
- port: $PORT
  tunnelProtocol: hboneGateway
  listeners:
  - name: hbone
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - host: 127.0.0.1:{backend_port}
- port: {app_port}
  listeners:
  - name: app
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - host: 127.0.0.1:{backend_port}
"#
	);
	let gw = AgentGateway::new(gw_config).await?;

	let tcp = TcpStream::connect(("127.0.0.1", gw.port())).await?;
	let tls = tokio_rustls::TlsConnector::from(Arc::new(client_tls_config("client")))
		.connect(
			rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::UNSPECIFIED.into()),
			tcp,
		)
		.await?;
	let (h2, conn) = h2::client::handshake(tls).await?;
	tokio::spawn(conn);
	let mut h2 = h2.ready().await?;

	let mut connect = |authority: String| {
		let req = Request::builder()
			.method(Method::CONNECT)
			.uri(authority)
			.body(())
			.unwrap();
		h2.send_request(req, false).unwrap()
	};

	let (resp, _send) = connect("gateway.default.svc.cluster.local:80".to_string());
	assert_eq!(resp.await?.status(), StatusCode::OK);

	let (resp, _send) = connect("other.default.svc.cluster.local:80".to_string());
	assert_eq!(resp.await?.status(), StatusCode::BAD_REQUEST);

	gw.shutdown().await;
	Ok(())
}

#[tokio::test]
async fn test_hbone() -> anyhow::Result<()> {
	agent_core::telemetry::testing::setup_test_logging();

	const WAYPOINT_PREFIX: &[u8] = b"waypoint:";

	// Start the mock CA server that provides test certificates
	let ca_addr = start_mock_ca_server().await?;

	// Start the HBONE server in ReadWrite (echo) mode on an OS-assigned port
	// It will prefix all echoed data with "waypoint:" to prove the connection went through it
	let hbone_port = start_hbone_server(0, "test-server", WAYPOINT_PREFIX.to_vec(), None).await;

	// Configure agentgateway with CA and a workload that uses HBONE protocol
	let gw_config = format!(
		r#"config:
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
workloads:
  - uid: "test-hbone-workload"
    name: "test-server"
    namespace: "default"
    serviceAccount: "test-server"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.1"]
    protocol: HBONE
    hboneMtlsPort: {hbone_port}
    services:
      default/test-service.default.svc.cluster.local:
        8080: 8080
services:
  - name: "test-service"
    namespace: "default"
    hostname: "test-service.default.svc.cluster.local"
    vips:
      - "/127.0.0.1"
    ports:
      8080: 8080
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - service:
            name: default/test-service.default.svc.cluster.local
            port: 8080
"#
	);

	let gw = AgentGateway::new(gw_config).await?;

	// Connect directly via TCP to the gateway and send raw bytes
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use tokio::net::TcpStream;

	let mut stream = TcpStream::connect(("127.0.0.1", gw.port()))
		.await
		.expect("Failed to connect to gateway");

	// Send a test message
	let test_message = b"hello from client";
	stream
		.write_all(test_message)
		.await
		.expect("Failed to write");
	stream.flush().await.expect("Failed to flush");

	// Shutdown the write side to signal EOF to the server
	// This tells the server we're done sending and it can echo everything back
	stream.shutdown().await.expect("Failed to shutdown write");

	// Read all data until the connection closes
	let mut buffer = Vec::new();
	tokio::time::timeout(
		std::time::Duration::from_secs(2),
		stream.read_to_end(&mut buffer),
	)
	.await
	.expect("Timeout reading response")
	.expect("Failed to read");

	let response = String::from_utf8_lossy(&buffer);
	let expected = format!("waypoint:{}", std::str::from_utf8(test_message).unwrap());

	// Verify the HBONE server echoed back our message with the waypoint prefix
	assert_eq!(
		response.as_ref(),
		expected,
		"Expected 'waypoint:' prefix followed by echoed message"
	);

	// Gracefully close the connection to avoid connection reset errors during cleanup
	drop(stream);

	// Explicitly shutdown the gateway for cleaner teardown
	gw.shutdown().await;

	Ok(())
}

#[tokio::test]
async fn test_double_hbone() -> anyhow::Result<()> {
	agent_core::telemetry::testing::setup_test_logging();

	const WAYPOINT_PREFIX: &[u8] = b"waypoint:";

	// Start the mock CA server that provides test certificates
	let ca_addr = start_mock_ca_server().await?;

	// Start the waypoint HBONE server (the final destination) on an OS-assigned port
	// It echoes back data with "waypoint:" prefix
	// The waypoint must have the identity of the remote-server workload
	let waypoint_port = start_hbone_server(0, "remote-server", WAYPOINT_PREFIX.to_vec(), None).await;

	// Start the E/W gateway HBONE server on an OS-assigned port
	// It forwards connections to the waypoint's HBONE port
	let waypoint_addr: SocketAddr = format!("127.0.0.1:{}", waypoint_port).parse().unwrap();
	let gateway_port = start_hbone_forward_server(0, "ew-gateway", waypoint_addr, None).await;

	// Configure agentgateway with:
	// 1. AGW itself is on network "" (default)
	// 2. E/W gateway workload on network "remote"
	// 3. Remote workload on network "remote" with network_gateway pointing to E/W gateway
	// 4. Service that routes to the remote workload
	let gw_config = format!(
		r#"config:
  network: ""
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
workloads:
  # E/W Gateway on remote network
  - uid: "ew-gateway"
    name: "ew-gateway"
    namespace: "default"
    serviceAccount: "ew-gateway"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.1"]
    network: "remote"
    protocol: HBONE
    services: {{}}
  # Waypoint/workload on remote network (accessed through gateway)
  - uid: "remote-workload"
    name: "remote-server"
    namespace: "default"
    serviceAccount: "remote-server"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.2"]
    network: "remote"
    protocol: HBONE
    networkGateway:
      destination: "remote/127.0.0.1"
      hboneMtlsPort: {gateway_port}
    services:
      default/remote-service.default.svc.cluster.local:
        8080: 8080
services:
  - name: "remote-service"
    namespace: "default"
    hostname: "remote-service.default.svc.cluster.local"
    vips:
      - "/127.0.0.2"
    ports:
      8080: 8080
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - service:
            name: default/remote-service.default.svc.cluster.local
            port: 8080
"#
	);

	let gw = AgentGateway::new(gw_config).await?;

	// Connect to the gateway and send test data
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use tokio::net::TcpStream;

	let mut stream = TcpStream::connect(("127.0.0.1", gw.port()))
		.await
		.expect("Failed to connect to gateway");

	// Send a test message
	let test_message = b"hello from client";
	stream
		.write_all(test_message)
		.await
		.expect("Failed to write");
	stream.flush().await.expect("Failed to flush");

	// Shutdown the write side to signal EOF
	stream.shutdown().await.expect("Failed to shutdown write");

	// Read all data until the connection closes
	let mut buffer = Vec::new();
	tokio::time::timeout(
		std::time::Duration::from_secs(2),
		stream.read_to_end(&mut buffer),
	)
	.await
	.expect("Timeout reading response")
	.expect("Failed to read");

	let response = String::from_utf8_lossy(&buffer);
	let expected = format!("waypoint:{}", std::str::from_utf8(test_message).unwrap());

	// Verify the message went through double hbone:
	// Client -> AGW -> (outer HBONE to gateway) -> gateway forwards -> (inner HBONE to waypoint) -> waypoint echoes
	assert_eq!(
		response.as_ref(),
		expected,
		"Expected 'waypoint:' prefix followed by echoed message (double hbone path)"
	);

	// Gracefully close the connection
	drop(stream);

	// Explicitly shutdown the gateway for cleaner teardown
	gw.shutdown().await;

	Ok(())
}

#[tokio::test]
async fn test_double_hbone_with_hostname() -> anyhow::Result<()> {
	agent_core::telemetry::testing::setup_test_logging();

	const WAYPOINT_PREFIX: &[u8] = b"waypoint:";

	// Start the mock CA server that provides test certificates
	let ca_addr = start_mock_ca_server().await?;

	// Start the waypoint HBONE server (the final destination) on an OS-assigned port
	// It echoes back data with "waypoint:" prefix
	// The waypoint must have the identity of the remote-server workload
	let waypoint_port = start_hbone_server(0, "remote-server", WAYPOINT_PREFIX.to_vec(), None).await;

	// Start the E/W gateway HBONE server on an OS-assigned port
	// It forwards connections to the waypoint's HBONE port
	let waypoint_addr: SocketAddr = format!("127.0.0.1:{}", waypoint_port).parse().unwrap();
	let gateway_port = start_hbone_forward_server(0, "ew-gateway", waypoint_addr, None).await;

	// Configure agentgateway with:
	// 1. AGW itself is on network "" (default)
	// 2. E/W gateway workload on network "remote"
	// 3. Remote workload on network "remote" with network_gateway pointing to E/W gateway
	// 4. Service that routes to the remote workload
	//
	// KEY DIFFERENCE FROM test_double_hbone:
	// - Service uses a hostname (backend.remote.svc.cluster.local) instead of IP-only VIP
	// - This validates that the hostname is preserved and passed to the gateway for resolution
	let gw_config = format!(
		r#"config:
  network: ""
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
workloads:
  # E/W Gateway on remote network
  - uid: "ew-gateway"
    name: "ew-gateway"
    namespace: "default"
    serviceAccount: "ew-gateway"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.1"]
    network: "remote"
    protocol: HBONE
    services: {{}}
  # Waypoint/workload on remote network (accessed through gateway)
  - uid: "remote-workload"
    name: "remote-server"
    namespace: "default"
    serviceAccount: "remote-server"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.2"]
    network: "remote"
    protocol: HBONE
    networkGateway:
      destination: "remote/127.0.0.1"
      hboneMtlsPort: {gateway_port}
    services:
      remote/backend.remote.svc.cluster.local:
        8080: 8080
services:
  - name: "backend"
    namespace: "remote"
    hostname: "backend.remote.svc.cluster.local"
    vips:
      - "/127.0.0.2"
    ports:
      8080: 8080
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - service:
            name: remote/backend.remote.svc.cluster.local
            port: 8080
"#
	);

	let gw = AgentGateway::new(gw_config).await?;

	// Connect to the gateway and send test data
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use tokio::net::TcpStream;

	let mut stream = TcpStream::connect(("127.0.0.1", gw.port()))
		.await
		.expect("Failed to connect to gateway");

	// Send a test message
	let test_message = b"hello from client with hostname";
	stream
		.write_all(test_message)
		.await
		.expect("Failed to write");
	stream.flush().await.expect("Failed to flush");

	// Shutdown the write side to signal EOF
	stream.shutdown().await.expect("Failed to shutdown write");

	// Read all data until the connection closes
	let mut buffer = Vec::new();
	tokio::time::timeout(
		std::time::Duration::from_secs(2),
		stream.read_to_end(&mut buffer),
	)
	.await
	.expect("Timeout reading response")
	.expect("Failed to read");

	let response = String::from_utf8_lossy(&buffer);
	let expected = format!("waypoint:{}", std::str::from_utf8(test_message).unwrap());

	// Verify the message went through double hbone with hostname preserved:
	// Client -> AGW (uses hostname for inner HBONE) -> Gateway -> Waypoint
	assert_eq!(
		response.as_ref(),
		expected,
		"Expected 'waypoint:' prefix followed by echoed message (double hbone with hostname)"
	);

	// Gracefully close the connection
	drop(stream);

	// Explicitly shutdown the gateway for cleaner teardown
	gw.shutdown().await;

	Ok(())
}

#[tokio::test]
async fn test_double_hbone_http() -> anyhow::Result<()> {
	agent_core::telemetry::testing::setup_test_logging();

	// Start the mock CA server that provides test certificates
	let ca_addr = start_mock_ca_server().await?;

	// Start a mock HTTP server that will be our backend
	let backend_mock = wiremock::MockServer::start().await;
	wiremock::Mock::given(wiremock::matchers::method("GET"))
		.and(wiremock::matchers::path("/test"))
		.respond_with(wiremock::ResponseTemplate::new(200).set_body_string("Hello from backend!"))
		.mount(&backend_mock)
		.await;

	// Parse the backend address
	let backend_addr = backend_mock.address();

	// Configure agentgateway with HTTP routing instead of TCP:
	// 1. AGW itself is on network "" (default)
	// 2. E/W gateway workload on network "remote" (we'll use the backend mock as a simple forwarding target)
	// 3. Remote workload on network "remote" with a gateway
	// 4. HTTP route to the service
	//
	// For simplicity, we'll use the backend mock directly as the "waypoint"
	// In a real scenario, the gateway would forward to a real waypoint
	let gw_config = format!(
		r#"config:
  network: ""
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
workloads:
  # Backend workload (simulates remote workload accessible via gateway)
  - uid: "backend-workload"
    name: "backend-server"
    namespace: "default"
    serviceAccount: "backend-server"
    trustDomain: "cluster.local"
    workloadIps: ["{backend_ip}"]
    network: ""
    protocol: TCP
    services:
      default/backend.default.svc.cluster.local:
        8080: {backend_port}
services:
  - name: "backend"
    namespace: "default"
    hostname: "backend.default.svc.cluster.local"
    vips:
      - "/{backend_ip}"
    ports:
      8080: {backend_port}
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: HTTP
    routes:
    - name: default
      backends:
        - service:
            name: default/backend.default.svc.cluster.local
            port: 8080
"#,
		backend_ip = backend_addr.ip(),
		backend_port = backend_addr.port()
	);

	let gw = AgentGateway::new(gw_config).await?;

	// Send an HTTP request through the gateway
	let resp = gw
		.send_request(
			http::Method::GET,
			&format!("http://localhost:{}/test", gw.port()),
		)
		.await;

	// Verify we got the expected response from the backend
	assert_eq!(resp.status(), http::StatusCode::OK);

	// Collect the body using http_body_util
	use http_body_util::BodyExt;
	let body = resp
		.into_body()
		.collect()
		.await
		.expect("Failed to collect body");
	let body_bytes = body.to_bytes();
	let body_text = String::from_utf8_lossy(&body_bytes);
	assert_eq!(body_text, "Hello from backend!");

	// Gracefully shutdown
	gw.shutdown().await;

	Ok(())
}

/// Verifies that outbound double-HBONE CONNECTs carry `x-istio-source: gateway`,
/// `x-forwarded-network`, and `baggage` (inner only). The waypoint role mapping
/// (`HboneWaypoint → "waypoint"`) is covered by the unit tests in `client::tests`.
#[tokio::test]
async fn test_hbone_carries_istio_headers() -> anyhow::Result<()> {
	agent_core::telemetry::testing::setup_test_logging();

	let ca_addr = start_mock_ca_server().await?;

	let (waypoint_tx, mut waypoint_rx) = tokio::sync::mpsc::unbounded_channel::<http::HeaderMap>();
	let waypoint_port =
		start_hbone_server(0, "remote-server", b"waypoint:".to_vec(), Some(waypoint_tx)).await;

	let (gateway_tx, mut gateway_rx) = tokio::sync::mpsc::unbounded_channel::<http::HeaderMap>();
	let waypoint_addr: SocketAddr = format!("127.0.0.1:{}", waypoint_port).parse().unwrap();
	let gateway_port =
		start_hbone_forward_server(0, "ew-gateway", waypoint_addr, Some(gateway_tx)).await;

	let gw_config = format!(
		r#"config:
  network: "network-1"
  namespace: default
  serviceAccount: default
  trustDomain: cluster.local
  caAddress: "http://{ca_addr}"
workloads:
  - uid: "ew-gateway"
    name: "ew-gateway"
    namespace: "default"
    serviceAccount: "ew-gateway"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.1"]
    network: "remote"
    protocol: HBONE
    services: {{}}
  - uid: "remote-workload"
    name: "remote-server"
    namespace: "default"
    serviceAccount: "remote-server"
    trustDomain: "cluster.local"
    workloadIps: ["127.0.0.2"]
    network: "remote"
    protocol: HBONE
    networkGateway:
      destination: "remote/127.0.0.1"
      hboneMtlsPort: {gateway_port}
    services:
      default/remote-service.default.svc.cluster.local:
        8080: 8080
services:
  - name: "remote-service"
    namespace: "default"
    hostname: "remote-service.default.svc.cluster.local"
    vips:
      - "/127.0.0.2"
    ports:
      8080: 8080
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: TCP
    tcpRoutes:
    - name: default
      backends:
        - service:
            name: default/remote-service.default.svc.cluster.local
            port: 8080
"#
	);

	let gw = AgentGateway::new(gw_config).await?;

	use tokio::io::AsyncWriteExt;
	use tokio::net::TcpStream;
	let mut stream = TcpStream::connect(("127.0.0.1", gw.port()))
		.await
		.expect("connect to gw");
	stream.write_all(b"hi").await.expect("write");
	stream.shutdown().await.expect("shutdown");

	let outer = tokio::time::timeout(std::time::Duration::from_secs(5), gateway_rx.recv())
		.await
		.expect("timeout waiting for outer CONNECT headers")
		.expect("gateway closed without forwarding headers");
	assert_eq!(
		outer.get("x-istio-source").map(|v| v.to_str().unwrap()),
		Some("gateway"),
		"outer: expected x-istio-source: gateway",
	);
	assert_eq!(
		outer
			.get("x-forwarded-network")
			.map(|v| v.to_str().unwrap()),
		Some("network-1"),
		"outer: expected x-forwarded-network: network-1",
	);
	assert!(
		outer.get("baggage").is_none(),
		"outer: baggage must only appear on the inner CONNECT",
	);

	// --- inner CONNECT (to waypoint / workload): x-istio-source: gateway, x-forwarded-network + baggage ---
	let inner = tokio::time::timeout(std::time::Duration::from_secs(5), waypoint_rx.recv())
		.await
		.expect("timeout waiting for inner CONNECT headers")
		.expect("waypoint closed without forwarding headers");
	assert_eq!(
		inner.get("x-istio-source").map(|v| v.to_str().unwrap()),
		Some("gateway"),
		"inner: expected x-istio-source: gateway",
	);
	assert_eq!(
		inner
			.get("x-forwarded-network")
			.map(|v| v.to_str().unwrap()),
		Some("network-1"),
		"inner: expected x-forwarded-network: network-1",
	);
	assert!(
		inner.get("baggage").is_some(),
		"inner: expected baggage header on inner CONNECT",
	);

	drop(stream);
	gw.shutdown().await;
	Ok(())
}

async fn start_hbone_server(
	port: u16,
	name: &str,
	waypoint_message: Vec<u8>,
	header_tx: Option<tokio::sync::mpsc::UnboundedSender<http::HeaderMap>>,
) -> u16 {
	let name = name.to_string();
	let mut server = HboneTestServer::new(Mode::ReadWrite, &name, waypoint_message, port).await;
	if let Some(tx) = header_tx {
		server.capture_headers(tx);
	}
	let actual_port = server.port();
	tokio::spawn(async move {
		server.run().await;
	});
	actual_port
}

async fn start_hbone_forward_server(
	port: u16,
	name: &str,
	forward_to: SocketAddr,
	header_tx: Option<tokio::sync::mpsc::UnboundedSender<http::HeaderMap>>,
) -> u16 {
	let name = name.to_string();
	let mut server = HboneTestServer::new(Mode::Forward(forward_to), &name, vec![], port).await;
	if let Some(tx) = header_tx {
		server.capture_headers(tx);
	}
	let actual_port = server.port();
	tokio::spawn(async move {
		server.run().await;
	});
	actual_port
}
