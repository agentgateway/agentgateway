use std::fmt::Debug;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Instant;

use agent_core::drain::{DrainTrigger, DrainWatcher};
use agent_core::strng::Strng;
use agent_core::{drain, metrics, strng};
use agent_http::Body;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use itertools::Itertools;
use prometheus_client::registry::Registry;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::DuplexStream;
use tokio_rustls::TlsConnector;
use tracing::{info, trace};
#[cfg(feature = "crypto-aws-lc")]
use wiremock::tls_certs::MockTlsCertificates;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::http::Response;
use crate::http::backendtls::BackendTLS;
use crate::llm::{AIBackend, AIProvider, NamedAIProvider, catalog};
use crate::mcp::FailureMode;
use crate::proxy::Gateway;
use crate::proxy::request_builder::RequestBuilder;
use crate::store::Stores;
use crate::transport::stream::{Socket, TCPConnectionInfo};
#[cfg(feature = "crypto-aws-lc")]
use crate::transport::tls;
use crate::types::agent::{
	Backend, BackendReference, BackendTarget, BackendTrafficPolicy, BackendWithPolicies, Bind,
	BindKey, BindProtocol, BindSnapshot, FrontendPolicy, Listener, ListenerProtocol, ListenerSet,
	ListenerTarget, McpBackend, McpListCache, McpTarget, McpTargetSpec, PathMatch, PolicyInheritance,
	PolicyPhase, PolicyTarget, ResourceName, Route, RouteBackendReference, RouteMatch, RouteName,
	SimpleBackendReference, SseTargetSpec, StreamableHTTPTargetSpec, TCPRoute,
	TCPRouteBackendReference, Target, TargetedPolicy,
};
use crate::types::loadbalancer::EndpointSet;
use crate::types::local::LocalNamedAIProvider;
use crate::types::{frontend, local};
use crate::{ProxyInputs, client, mcp};

// Copied from examples/mcp-tls/certs/ca-cert.pem.
const MOCK_TLS_CA_CERT: &[u8] = b"-----BEGIN CERTIFICATE-----\n\
MIIBezCCASCgAwIBAgIRAOnmoc9aVSZkyJ59U9r+6KAwCgYIKoZIzj0EAwIwGzEZ\n\
MBcGA1UEAxMQYWdlbnRnYXRld2F5LmRldjAeFw0yNTEwMTUxOTQzMzZaFw0zNTEw\n\
MTMxOTQzMzZaMBsxGTAXBgNVBAMTEGFnZW50Z2F0ZXdheS5kZXYwWTATBgcqhkjO\n\
PQIBBggqhkjOPQMBBwNCAAScPuAg65+9D2YuOrFl4xAYOB6h2460QhZTIStE1PHP\n\
MIOUJAAqBdAWAH5JG4UiVUH/tKYEd73CfaBsHSNrOJlLo0UwQzAOBgNVHQ8BAf8E\n\
BAMCAQYwEgYDVR0TAQH/BAgwBgEB/wIBATAdBgNVHQ4EFgQUcwtMh/9FfJvcR9JU\n\
bISOus7YDMowCgYIKoZIzj0EAwIDSQAwRgIhAL2agfEI9TBl060Y0aGQ7SX69aLC\n\
7/ifjLmH38SGOWCJAiEA63NRyf5oz6rzvvIHpK8OM2hSHqWQFQnhBTCbyzNAe5U=\n\
-----END CERTIFICATE-----\n";

pub async fn send_request(
	io: Client<MemoryConnector, Body>,
	method: Method,
	url: &str,
) -> Response {
	RequestBuilder::new(method, url).send(io).await.unwrap()
}

pub async fn send_request_headers(
	io: Client<MemoryConnector, Body>,
	method: Method,
	url: &str,
	headers: &[(&str, &str)],
) -> Response {
	let hdrs = headers.iter().map(|(k, v)| {
		(
			HeaderName::try_from(*k).unwrap(),
			HeaderValue::try_from(*v).unwrap(),
		)
	});
	RequestBuilder::new(method, url)
		.headers(HeaderMap::from_iter(hdrs))
		.send(io)
		.await
		.unwrap()
}

pub async fn send_request_body(
	io: Client<MemoryConnector, Body>,
	method: Method,
	url: &str,
	body: &[u8],
) -> Response {
	RequestBuilder::new(method, url)
		.body(Body::from(body.to_vec()))
		.send(io)
		.await
		.unwrap()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestDump {
	#[serde(with = "http_serde::method")]
	pub method: ::http::Method,

	#[serde(with = "http_serde::uri")]
	pub uri: ::http::Uri,

	#[serde(with = "http_serde::header_map")]
	pub headers: ::http::HeaderMap,

	#[serde(with = "http_serde::version")]
	pub version: ::http::Version,

	pub body: Bytes,
}

pub async fn basic_setup() -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let mock = simple_mock().await;
	setup_mock(mock)
}

pub fn setup_mock(mock: MockServer) -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let t = base_gateway(&mock);
	let io = t.serve_http(BIND_KEY);
	(mock, t, io)
}

pub fn base_gateway(mock: &MockServer) -> TestBind {
	setup_proxy_test("{}")
		.unwrap()
		.with_backend(*mock.address())
		.with_bind(simple_bind())
		.with_route(basic_route(*mock.address()))
}

pub fn setup_tcp_mock(mock: MockServer) -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_backend(*mock.address())
		.with_bind(simple_tcp_bind())
		.with_tcp_route(basic_named_tcp_route(strng::format!("/{}", mock.address())));
	let io = t.serve_http(BIND_KEY);
	(mock, t, io)
}

pub fn setup_llm_mock(
	mock: MockServer,
	provider: AIProvider,
	tokenize: bool,
	config: &str,
) -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let provider = llm_named_provider(&mock, provider, tokenize);
	setup_llm_named_provider_mock(mock, provider, config)
}

pub fn setup_llm_named_provider_mock(
	mock: MockServer,
	provider: LocalNamedAIProvider,
	config: &str,
) -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let config = crate::config::parse_config(config.to_string(), None).unwrap();
	setup_llm_named_provider_mock_with_config(mock, provider, config)
}

pub fn setup_llm_named_provider_mock_with_config(
	mock: MockServer,
	provider: LocalNamedAIProvider,
	config: crate::Config,
) -> (MockServer, TestBind, Client<MemoryConnector, Body>) {
	let t = setup_proxy_test_with_config(config);
	let resources = crate::resource_manager::ResourceFetcher::direct(t.pi.upstream.clone());
	let be = futures::executor::block_on(
		crate::types::local::LocalAIBackend::Provider(provider).translate(&resources),
	)
	.unwrap();
	let b = Backend::AI(
		ResourceName::new(strng::format!("{}", mock.address()), "".into()),
		be,
	);
	t.pi.stores.binds.write().insert_backend(b.name(), b.into());
	let t = t
		.with_bind(simple_bind())
		.with_route(basic_route(*mock.address()));
	let io = t.serve_http(BIND_KEY);
	(mock, t, io)
}

pub fn llm_named_provider(
	mock: &MockServer,
	provider: AIProvider,
	tokenize: bool,
) -> LocalNamedAIProvider {
	LocalNamedAIProvider {
		name: "default".into(),
		provider,
		host_override: Some(Target::Address(*mock.address())),
		path_override: None,
		path_prefix: None,
		tokenize,
		policies: None,
	}
}

pub fn custom_llm_backend(
	name: &str,
	provider_backend: SimpleBackendReference,
	supported_formats: Vec<crate::llm::custom::ProviderFormat>,
) -> BackendWithPolicies {
	custom_llm_backend_with_formats(
		name,
		provider_backend,
		supported_formats
			.into_iter()
			.map(|format| crate::llm::custom::ProviderFormatConfig { format, path: None })
			.collect(),
	)
}

pub fn custom_llm_backend_with_formats(
	name: &str,
	provider_backend: SimpleBackendReference,
	formats: Vec<crate::llm::custom::ProviderFormatConfig>,
) -> BackendWithPolicies {
	let provider = NamedAIProvider {
		name: "default".into(),
		provider: AIProvider::Custom(crate::llm::custom::Provider {
			model_override: None,
			provider_override: None,
			formats,
		}),
		provider_backend: Some(provider_backend),
		host_override: None,
		path_override: None,
		path_prefix: None,
		tokenize: false,
		inline_policies: vec![],
	};
	let providers = EndpointSet::new(vec![vec![(provider.name.clone(), provider)]]);
	Backend::AI(
		ResourceName::new(name.into(), "".into()),
		AIBackend::new(providers),
	)
	.into()
}

pub fn basic_route(target: SocketAddr) -> Route {
	basic_named_route(strng::format!("/{}", target.to_string()))
}

pub fn basic_named_route(target: Strng) -> Route {
	Route {
		key: "route".into(),
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: "route".into(),
			namespace: Default::default(),
			rule_name: None,
			kind: None,
		},
		hostnames: Default::default(),
		matches: vec![RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix("/".into()),
			method: None,
			query: vec![],
		}],
		llm_router: None,
		inline_policies: Default::default(),
		backends: vec![RouteBackendReference {
			weight: 1,
			target: BackendReference::Backend(target).into(),
			inline_policies: Default::default(),
		}],
	}
}

pub fn basic_named_tcp_route(target: Strng) -> TCPRoute {
	TCPRoute {
		key: "route".into(),
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: "route".into(),
			namespace: Default::default(),
			rule_name: None,
			kind: None,
		},
		hostnames: Default::default(),
		backends: vec![TCPRouteBackendReference {
			weight: 1,
			backend: BackendReference::Backend(target),
			inline_policies: Default::default(),
		}],
	}
}

pub const BIND_KEY: Strng = strng::literal!("bind");
pub const LISTENER_KEY: Strng = strng::literal!("listener");

pub fn simple_bind() -> BindSnapshot {
	BindSnapshot {
		bind: Arc::new(Bind {
			key: BIND_KEY,
			// not really used
			address: "127.0.0.1:0".parse().unwrap(),
			protocol: BindProtocol::http,
			tunnel_protocol: Default::default(),
			mode: Default::default(),
		}),
		listeners: Arc::new(ListenerSet::from_list([Listener {
			key: LISTENER_KEY,
			name: Default::default(),
			hostname: Default::default(),
			protocol: ListenerProtocol::HTTP,
			..Default::default()
		}])),
	}
}

pub fn waypoint_bind(protocol: ListenerProtocol) -> BindSnapshot {
	BindSnapshot {
		bind: Arc::new(Bind {
			key: BIND_KEY,
			address: "127.0.0.1:15008".parse().unwrap(),
			protocol: BindProtocol::http,
			tunnel_protocol: Default::default(),
			mode: Default::default(),
		}),
		listeners: Arc::new(ListenerSet::from_list([Listener {
			key: LISTENER_KEY,
			name: crate::types::agent::ListenerName {
				gateway_name: strng::literal!("default"),
				gateway_namespace: strng::literal!("default"),
				listener_name: strng::EMPTY,
				listener_set: None,
			},
			hostname: Default::default(),
			protocol,
			..Default::default()
		}])),
	}
}

pub fn simple_tcp_bind() -> BindSnapshot {
	BindSnapshot {
		bind: Arc::new(Bind {
			key: BIND_KEY,
			// not really used
			address: "127.0.0.1:0".parse().unwrap(),
			protocol: BindProtocol::tcp,
			tunnel_protocol: Default::default(),
			mode: Default::default(),
		}),
		listeners: Arc::new(ListenerSet::from_list([Listener {
			key: LISTENER_KEY,
			name: Default::default(),
			hostname: Default::default(),
			protocol: ListenerProtocol::TCP,
			..Default::default()
		}])),
	}
}

pub async fn body_mock(body: &[u8]) -> MockServer {
	let body = Arc::new(body.to_vec());
	let mock = wiremock::MockServer::start().await;
	Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(move |_: &wiremock::Request| {
			ResponseTemplate::new(200).set_body_raw(body.clone().to_vec(), "application/json")
		})
		.mount(&mock)
		.await;
	mock
}

pub async fn simple_mock() -> MockServer {
	let mock = wiremock::MockServer::start().await;
	Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(|req: &wiremock::Request| {
			let r = RequestDump {
				method: req.method.clone(),
				uri: req.url.to_string().parse().unwrap(),
				headers: req.headers.clone(),
				body: Bytes::copy_from_slice(&req.body),
				version: req.version,
			};
			ResponseTemplate::new(200).set_body_json(r)
		})
		.mount(&mock)
		.await;
	mock
}

// Spawn a mock TLS server. It will always respond on h2,http/1.1 ALPN
// Note: wiremock generates test certs via rcgen (which uses aws_lc_rs internally).
// The OpenSSL KeyProvider cannot parse the DER keys that aws_lc_rs produces,
// so this function is only available with the crypto-aws-lc feature.
#[cfg(feature = "crypto-aws-lc")]
pub async fn tls_mock() -> (MockServer, MockTlsCertificates) {
	let _ = rustls::crypto::CryptoProvider::install_default(Arc::unwrap_or_clone(tls::provider()));
	let certs = wiremock::tls_certs::MockTlsCertificates::random();
	let mock = wiremock::MockServer::builder()
		.start_https(certs.get_server_config())
		.await;
	Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(|req: &wiremock::Request| {
			let r = RequestDump {
				method: req.method.clone(),
				uri: req.url.to_string().parse().unwrap(),
				headers: req.headers.clone(),
				body: Bytes::copy_from_slice(&req.body),
				version: req.version,
			};
			ResponseTemplate::new(200).set_body_json(r)
		})
		.mount(&mock)
		.await;
	(mock, certs)
}

pub struct TestBind {
	pub pi: Arc<ProxyInputs>,
	drain_rx: DrainWatcher,
	_drain_tx: DrainTrigger,

	// Counters to help make unique items
	routes: usize,
	policies: usize,
}

#[derive(Debug, Clone)]
pub struct MemoryConnector {
	tls_config: Option<BackendTLS>,
	io: Arc<Mutex<Option<DuplexStream>>>,
}

impl tower::Service<Uri> for MemoryConnector {
	type Response = TokioIo<Socket>;
	type Error = crate::http::Error;
	type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

	fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		Poll::Ready(Ok(()))
	}

	fn call(&mut self, dst: Uri) -> Self::Future {
		trace!("establish connection for {dst}");
		let mut io = self.io.lock().unwrap();
		let io = io.take().expect("MemoryConnector can only be called once");
		let io = Socket::from_memory(
			io,
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse().unwrap(),
				local_addr: "127.0.0.1:80".parse().unwrap(),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		);
		if let Some(tls_config) = self.tls_config.clone() {
			Box::pin(async move {
				let (ext, counter, inner) = io.into_parts();
				let tls = TlsConnector::from(tls_config.base_config().config)
					.connect(
						tls_config
							.hostname_override
							// This is basically "send no SNI", since IP is not a valid SNI
							.unwrap_or(ServerName::try_from("127.0.0.1").map_err(crate::http::Error::new)?),
						Box::new(inner),
					)
					.await
					.map_err(crate::http::Error::new)?;
				let socket = Socket::from_tls(ext, counter, tls.into()).map_err(crate::http::Error::new)?;
				Ok(TokioIo::new(socket))
			})
		} else {
			Box::pin(async move { Ok(TokioIo::new(io)) })
		}
	}
}

impl TestBind {
	pub fn with_bind(self, snapshot: BindSnapshot) -> Self {
		let mut binds = self.pi.stores.binds.write();
		let bind_key = snapshot.key.clone();
		for listener in snapshot.listeners.iter() {
			binds.insert_listener(listener.clone(), bind_key.clone());
		}
		binds.insert_bind(Arc::unwrap_or_clone(snapshot.bind));
		drop(binds);
		self
	}
	pub fn inputs(&self) -> Arc<ProxyInputs> {
		self.pi.clone()
	}
	pub fn with_route(self, r: Route) -> Self {
		self.pi.stores.binds.write().insert_route(r, LISTENER_KEY);
		self
	}

	pub fn with_tcp_route(self, r: TCPRoute) -> Self {
		self
			.pi
			.stores
			.binds
			.write()
			.insert_tcp_route(r, LISTENER_KEY);
		self
	}

	pub fn with_route_for_listener(self, listener_key: Strng, r: Route) -> Self {
		self.pi.stores.binds.write().insert_route(r, listener_key);
		self
	}

	pub fn with_tcp_route_for_listener(self, listener_key: Strng, r: TCPRoute) -> Self {
		self
			.pi
			.stores
			.binds
			.write()
			.insert_tcp_route(r, listener_key);
		self
	}

	/// Insert a service + workload via sync_local so endpoint linking is exercised.
	pub fn with_waypoint_service(self, backend_addr: SocketAddr) -> Self {
		self.with_waypoint_service_with_ports(&[(80, backend_addr)])
	}

	/// Insert a service-keyed route.
	pub fn with_service_route(self, r: Route) -> Self {
		let sk = r
			.service_key
			.clone()
			.expect("service route must have a service_key");
		self.pi.stores.binds.write().insert_service_route(r, sk);
		self
	}

	pub fn with_waypoint_service_with_ports(self, ports: &[(u16, SocketAddr)]) -> Self {
		use crate::store::LocalWorkload;
		use crate::types::discovery::gatewayaddress::Destination;
		use crate::types::discovery::{GatewayAddress, NetworkAddress, Service, Workload};
		let port_map: std::collections::HashMap<u16, u16> =
			ports.iter().map(|(sp, a)| (*sp, a.port())).collect();
		let workload_ip = ports
			.first()
			.map(|(_, a)| a.ip())
			.unwrap_or_else(|| "127.0.0.1".parse().unwrap());
		let svc = Service {
			name: strng::literal!("my-svc"),
			namespace: strng::literal!("default"),
			hostname: strng::literal!("my-svc.default.svc.cluster.local"),
			vips: vec![NetworkAddress {
				network: strng::EMPTY,
				address: "127.0.0.1".parse().unwrap(),
			}],
			ports: port_map.clone(),
			waypoint: Some(GatewayAddress {
				destination: Destination::Hostname(crate::types::discovery::NamespacedHostname {
					namespace: strng::literal!("default"),
					hostname: strng::literal!("default.default.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
			..Default::default()
		};
		let wl = LocalWorkload {
			workload: Workload {
				uid: strng::literal!("test-wl-uid"),
				name: strng::literal!("test-wl"),
				namespace: strng::literal!("default"),
				workload_ips: vec![workload_ip],
				..Default::default()
			},
			services: std::collections::HashMap::from([(
				"default/my-svc.default.svc.cluster.local".to_string(),
				port_map,
			)]),
		};
		self
			.pi
			.stores
			.discovery
			.sync_local(vec![svc], vec![wl], Default::default())
			.unwrap();
		self
	}

	/// Like `with_waypoint_service` but sets `ingress_use_waypoint: true`.
	/// This creates a service that an ingress gateway should route through its waypoint.
	/// `waypoint_addr` is the address of the waypoint proxy.
	pub fn with_ingress_use_waypoint_service(
		self,
		backend_addr: SocketAddr,
		waypoint_addr: SocketAddr,
	) -> Self {
		use crate::store::LocalWorkload;
		use crate::types::discovery::gatewayaddress::Destination;
		use crate::types::discovery::{GatewayAddress, NetworkAddress, Service, Workload};

		// Create the waypoint service so hostname resolution works
		let wp_svc = Service {
			name: strng::literal!("waypoint"),
			namespace: strng::literal!("default"),
			hostname: strng::literal!("waypoint.default.svc.cluster.local"),
			vips: vec![NetworkAddress {
				network: strng::EMPTY,
				address: waypoint_addr.ip(),
			}],
			ports: std::collections::HashMap::from([(15008, 15008)]),
			..Default::default()
		};

		let svc = Service {
			name: strng::literal!("my-svc"),
			namespace: strng::literal!("default"),
			hostname: strng::literal!("my-svc.default.svc.cluster.local"),
			vips: vec![NetworkAddress {
				network: strng::EMPTY,
				address: "10.0.0.1".parse().unwrap(),
			}],
			ports: std::collections::HashMap::from([(80, backend_addr.port())]),
			waypoint: Some(GatewayAddress {
				destination: Destination::Hostname(crate::types::discovery::NamespacedHostname {
					namespace: strng::literal!("default"),
					hostname: strng::literal!("waypoint.default.svc.cluster.local"),
				}),
				hbone_mtls_port: waypoint_addr.port(),
			}),
			ingress_use_waypoint: true,
			..Default::default()
		};
		let wl = LocalWorkload {
			workload: Workload {
				uid: strng::literal!("test-wl-uid"),
				name: strng::literal!("test-wl"),
				namespace: strng::literal!("default"),
				workload_ips: vec![backend_addr.ip()],
				..Default::default()
			},
			services: std::collections::HashMap::from([(
				"default/my-svc.default.svc.cluster.local".to_string(),
				std::collections::HashMap::from([(80, backend_addr.port())]),
			)]),
		};
		// Waypoint workload backing the waypoint service VIP, so its SPIFFE identity
		// can be resolved for mTLS verification.
		let wp_wl = LocalWorkload {
			workload: Workload {
				uid: strng::literal!("test-waypoint-wl-uid"),
				name: strng::literal!("test-waypoint-wl"),
				namespace: strng::literal!("default"),
				service_account: strng::literal!("waypoint"),
				workload_ips: vec![waypoint_addr.ip()],
				..Default::default()
			},
			services: std::collections::HashMap::from([(
				"default/waypoint.default.svc.cluster.local".to_string(),
				std::collections::HashMap::from([(15008, 15008)]),
			)]),
		};
		self
			.pi
			.stores
			.discovery
			.sync_local(vec![wp_svc, svc], vec![wl, wp_wl], Default::default())
			.unwrap();
		self
	}

	pub fn with_route_group(
		self,
		key: agent_core::strng::Strng,
		routes: Vec<crate::types::agent::Route>,
	) -> Self {
		let mut binds = self.pi.stores.binds.write();
		for r in routes {
			binds.insert_route_into_group(r, key.clone());
		}
		drop(binds);
		self
	}

	pub fn with_backend(self, b: SocketAddr) -> Self {
		let b = Backend::Opaque(
			ResourceName::new(strng::format!("{}", b), "".into()),
			Target::Address(b),
		);
		self
			.pi
			.stores
			.binds
			.write()
			.insert_backend(b.name(), b.into());
		self
	}

	pub fn with_raw_backend(self, b: BackendWithPolicies) -> Self {
		self
			.pi
			.stores
			.binds
			.write()
			.insert_backend(b.backend.name(), b);
		self
	}

	pub fn with_mcp_backend(self, b: SocketAddr, stateful: bool, legacy_sse: bool) -> Self {
		self.with_mcp_backend_policies(b, stateful, legacy_sse, Default::default())
	}

	pub fn with_mcp_backend_policies(
		self,
		b: SocketAddr,
		stateful: bool,
		legacy_sse: bool,
		policies: Vec<BackendTrafficPolicy>,
	) -> Self {
		self.with_mcp_backend_and_target_policies(b, stateful, legacy_sse, policies, vec![], false)
	}

	pub fn with_mcp_backend_dns_rebinding_protection(
		self,
		b: SocketAddr,
		stateful: bool,
		legacy_sse: bool,
	) -> Self {
		self.with_mcp_backend_and_target_policies(b, stateful, legacy_sse, vec![], vec![], true)
	}

	// Like `with_mcp_backend_policies`, but also attaches `target_policies` to the
	// opaque backend behind the MCP target. Those flow into the target's resolved
	// backend policies and run on the upstream leg (e.g. a transformation reading
	// mcpGuardrails metadata).
	pub fn with_mcp_backend_and_target_policies(
		self,
		b: SocketAddr,
		stateful: bool,
		legacy_sse: bool,
		policies: Vec<BackendTrafficPolicy>,
		target_policies: Vec<BackendTrafficPolicy>,
		dns_rebinding_protection: bool,
	) -> Self {
		let opb = Backend::Opaque(
			ResourceName::new(strng::format!("basic-{}", b), "".into()),
			Target::Address(b),
		);
		let sb = SimpleBackendReference::Backend(strng::format!("/basic-{}", b));
		let b = Backend::MCP(
			ResourceName::new(strng::format!("{}", b), "".into()),
			McpBackend {
				targets: vec![Arc::new(McpTarget {
					name: "mcp".into(),
					condition: None,
					spec: if !legacy_sse {
						McpTargetSpec::Mcp(StreamableHTTPTargetSpec {
							backend: sb,
							path: "/mcp".to_string(),
						})
					} else {
						McpTargetSpec::Sse(SseTargetSpec {
							backend: sb,
							path: "/sse".to_string(),
						})
					},
					list_cache: None,
					list_responses: Default::default(),
				})],
				stateful,
				prefix_mode: Default::default(),
				failure_mode: FailureMode::FailClosed,
				session_idle_ttl: crate::mcp::DEFAULT_SESSION_IDLE_TTL,
				sse_keep_alive: None,
				dns_rebinding_protection,
				server: None,
			},
		);
		{
			let mut bw = self.pi.stores.binds.write();
			bw.insert_backend(
				opb.name(),
				BackendWithPolicies {
					backend: opb,
					inline_policies: target_policies,
				},
			);
			bw.insert_backend(
				b.name(),
				BackendWithPolicies {
					backend: b,
					inline_policies: policies,
				},
			);
		}
		self
	}

	pub fn with_multiplex_mcp_backend(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
	) -> Self {
		self.with_multiplex_mcp_backend_failure_mode(name, servers, stateful, FailureMode::FailClosed)
	}

	pub fn with_multiplex_mcp_backend_failure_mode(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
		failure_mode: FailureMode,
	) -> Self {
		self.with_multiplex_mcp_backend_options(
			name,
			servers,
			stateful,
			vec![],
			Default::default(),
			failure_mode,
			vec![],
			vec![],
		)
	}

	pub fn with_multiplex_mcp_backend_policies(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
		policies: Vec<BackendTrafficPolicy>,
	) -> Self {
		self.with_multiplex_mcp_backend_prefix_mode(
			name,
			servers,
			stateful,
			policies,
			Default::default(),
		)
	}

	pub fn with_multiplex_mcp_backend_prefix_mode(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
		policies: Vec<BackendTrafficPolicy>,
		prefix_mode: crate::types::agent::McpPrefixMode,
	) -> Self {
		self.with_multiplex_mcp_backend_options(
			name,
			servers,
			stateful,
			policies,
			prefix_mode,
			FailureMode::FailClosed,
			vec![],
			vec![],
		)
	}

	pub fn with_multiplex_mcp_backend_target_conditions(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
		conditions: Vec<Option<Arc<crate::cel::Expression>>>,
	) -> Self {
		self.with_multiplex_mcp_backend_options(
			name,
			servers,
			stateful,
			vec![],
			Default::default(),
			FailureMode::FailClosed,
			conditions,
			vec![],
		)
	}

	pub fn with_multiplex_mcp_backend_list_caches(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		list_caches: Vec<Option<McpListCache>>,
	) -> Self {
		self.with_multiplex_mcp_backend_options(
			name,
			servers,
			true,
			vec![],
			Default::default(),
			FailureMode::FailClosed,
			vec![],
			list_caches,
		)
	}

	#[allow(clippy::too_many_arguments)]
	fn with_multiplex_mcp_backend_options(
		self,
		name: &str,
		servers: Vec<(&str, SocketAddr, bool)>,
		stateful: bool,
		policies: Vec<BackendTrafficPolicy>,
		prefix_mode: crate::types::agent::McpPrefixMode,
		failure_mode: FailureMode,
		conditions: Vec<Option<Arc<crate::cel::Expression>>>,
		list_caches: Vec<Option<McpListCache>>,
	) -> Self {
		let b = Backend::MCP(
			ResourceName::new(name.into(), "".into()),
			McpBackend {
				targets: servers
					.iter()
					.zip(conditions.into_iter().chain(std::iter::repeat(None)))
					.zip(list_caches.into_iter().chain(std::iter::repeat(None)))
					.map(|(((name, addr, legacy_sse), condition), list_cache)| {
						let sb = SimpleBackendReference::Backend(strng::format!("/basic-{}", addr));
						Arc::new(McpTarget {
							name: strng::new(name),
							condition,
							spec: if !legacy_sse {
								McpTargetSpec::Mcp(StreamableHTTPTargetSpec {
									backend: sb,
									path: "/mcp".to_string(),
								})
							} else {
								McpTargetSpec::Sse(SseTargetSpec {
									backend: sb,
									path: "/sse".to_string(),
								})
							},
							list_cache,
							list_responses: Default::default(),
						})
					})
					.collect_vec(),
				stateful,
				prefix_mode,
				failure_mode,
				session_idle_ttl: crate::mcp::DEFAULT_SESSION_IDLE_TTL,
				sse_keep_alive: None,
				dns_rebinding_protection: false,
				server: None,
			},
		);
		{
			let mut bw = self.pi.stores.binds.write();
			for (_, b, _) in servers {
				let name = ResourceName::new(strng::format!("basic-{}", b), "".into());
				bw.insert_backend(
					name.to_string().into(),
					Backend::Opaque(name, Target::Address(b)).into(),
				)
			}
			bw.insert_backend(
				b.name(),
				BackendWithPolicies {
					backend: b,
					inline_policies: policies,
				},
			);
		}
		self
	}

	pub async fn attach_route_policy_builder(mut self, p: serde_json::Value) -> Self {
		self.attach_route_policy(p).await;
		self
	}
	pub async fn attach_backend(&mut self, p: serde_json::Value) {
		let b: local::FullLocalBackend = serde_json::from_value(p).unwrap();
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());

		let policies = match b.policies {
			Some(p) => p.translate(&resources).await.unwrap(),
			None => Vec::new(),
		};
		let local::FullLocalBackendSpec::Opaque(host) = b.spec else {
			panic!("attach_backend only supports Opaque (host) backends");
		};
		let bps = BackendWithPolicies {
			backend: Backend::Opaque(crate::types::local::local_name(b.name), host),
			inline_policies: policies,
		};
		self
			.pi
			.stores
			.binds
			.write()
			.insert_backend(bps.backend.name(), bps)
	}
	fn conversion_context(&self) -> local::ConversionContext<'_> {
		static EMPTY_KEYS: std::sync::LazyLock<crate::http::apikey::CompiledAPIKeys> =
			std::sync::LazyLock::new(Default::default);
		local::ConversionContext {
			config: &self.pi.cfg,
			global_api_keys: &EMPTY_KEYS,
		}
	}

	pub async fn attach_route(&mut self, p: serde_json::Value) {
		let pol: local::LocalRoute = serde_json::from_value(p).unwrap();
		self.routes += 1;
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let (route, backends) = local::convert_route(
			&resources,
			self.conversion_context(),
			pol,
			self.routes,
			LISTENER_KEY,
		)
		.await
		.unwrap();
		for b in backends {
			self
				.pi
				.stores
				.binds
				.write()
				.insert_backend(b.backend.name(), b);
		}
		self
			.pi
			.stores
			.binds
			.write()
			.insert_route(route, LISTENER_KEY);
	}
	pub async fn attach_route_policy(&mut self, p: serde_json::Value) {
		let oidc_key = strng::format!("oidc/{}", self.policies + 1);
		let pol: local::FilterOrPolicy = serde_json::from_value(p).unwrap();
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let pols = local::split_policies(
			&resources,
			pol,
			self.conversion_context().as_policy_context(oidc_key),
		)
		.await
		.unwrap();
		assert!(pols.backend_policies.is_empty());
		for v in pols.route_policies {
			self.policies += 1;
			let key = strng::format!("pol/{}", self.policies);
			self.with_policy(TargetedPolicy {
				key,
				name: None,
				creation_timestamp: 0,
				target: PolicyTarget::Route(RouteName {
					name: "route".into(),
					namespace: "".into(),
					rule_name: None,
					kind: None,
				}),
				inheritance: Default::default(),
				policy: (v, PolicyPhase::Route).into(),
			});
		}
	}

	pub async fn attach_gateway_policy(&mut self, p: serde_json::Value) {
		let oidc_key = strng::format!("pol/{}", self.policies + 1);
		let pol: local::FilterOrPolicy = serde_json::from_value(p).unwrap();
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let pols = local::split_policies(
			&resources,
			pol,
			self.conversion_context().as_policy_context(&oidc_key),
		)
		.await
		.unwrap();
		assert!(pols.backend_policies.is_empty());
		for v in pols.route_policies {
			self.policies += 1;
			let key = strng::format!("pol/{}", self.policies);
			self.with_policy(TargetedPolicy {
				key,
				name: None,
				creation_timestamp: 0,
				target: PolicyTarget::Gateway(crate::types::agent::ListenerTarget {
					gateway_name: "default".into(),
					gateway_namespace: "default".into(),
					listener_name: None,
					port: None,
				}),
				inheritance: Default::default(),
				policy: (v, PolicyPhase::Gateway).into(),
			});
		}
	}
	pub async fn attach_service_policy(&mut self, p: serde_json::Value) {
		let oidc_key = strng::format!("oidc/{}", self.policies + 1);
		let pol: local::FilterOrPolicy = serde_json::from_value(p).unwrap();
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let pols = local::split_policies(
			&resources,
			pol,
			self.conversion_context().as_policy_context(oidc_key),
		)
		.await
		.unwrap();
		assert!(pols.backend_policies.is_empty());
		for v in pols.route_policies {
			self.policies += 1;
			let key = strng::format!("pol/{}", self.policies);
			self.with_policy(TargetedPolicy {
				key,
				name: None,
				creation_timestamp: 0,
				target: PolicyTarget::Backend(BackendTarget::Service {
					hostname: strng::literal!("my-svc.default.svc.cluster.local"),
					namespace: strng::literal!("default"),
					port: None,
				}),
				inheritance: Default::default(),
				policy: (v, PolicyPhase::Route).into(),
			});
		}
	}
	pub async fn attach_frontend_policy(&mut self, p: serde_json::Value) {
		self.attach_frontend_policy_with_port(p, None).await;
	}

	pub async fn attach_frontend_policy_with_port(
		&mut self,
		p: serde_json::Value,
		port: Option<u16>,
	) {
		let cfg = serde_json::json!({
			"frontendPolicies": p,
		});
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let normalized = local::NormalizedLocalConfig::from(
			self.pi.cfg.as_ref(),
			&resources,
			self.pi.cfg.gateway(),
			&serde_json::to_string(&cfg).unwrap(),
		)
		.await
		.unwrap();
		self
			.pi
			.cfg
			.budget_policy
			.apply_registration(normalized.budget_registration.clone())
			.unwrap();
		for mut v in normalized.policies.into_iter() {
			if let PolicyTarget::Gateway(target) = &mut v.target {
				target.port = port;
			}
			self.policies += 1;
			self.with_policy(TargetedPolicy {
				key: strng::format!("pol/{}", self.policies),
				..v
			});
		}
	}
	pub async fn attached_backend_policy(&mut self, addr: &SocketAddr, p: serde_json::Value) {
		let pol: local::FilterOrPolicy = serde_json::from_value(p).unwrap();
		let resources = crate::resource_manager::ResourceFetcher::direct(self.pi.upstream.clone());
		let pols = local::split_policies_for_target(
			&resources,
			pol,
			self.conversion_context().as_policy_context(addr),
			true,
		)
		.await
		.unwrap();
		for v in pols.backend_policies.into_iter() {
			self.policies += 1;
			self.with_policy(TargetedPolicy {
				key: strng::format!("pol/{}", self.policies),
				name: None,
				creation_timestamp: 0,
				target: PolicyTarget::Backend(BackendTarget::Backend {
					name: addr.to_string().into(),
					namespace: Default::default(),
					section: None,
					kind: None,
				}),
				inheritance: Default::default(),
				policy: v.into(),
			});
		}
	}

	pub fn with_policy(&mut self, p: TargetedPolicy) {
		self.pi.stores.binds.write().insert_policy(p);
	}

	pub fn with_connect_enabled(self) -> Self {
		self.with_connect_mode(frontend::ConnectMode::Route)
	}

	pub fn with_connect_mode(self, mode: frontend::ConnectMode) -> Self {
		self.with_connect_policy(mode, None)
	}

	pub fn with_connect_mode_on_port(self, mode: frontend::ConnectMode, port: u16) -> Self {
		self.with_connect_policy(mode, Some(port))
	}

	pub fn with_connect_policy(mut self, mode: frontend::ConnectMode, port: Option<u16>) -> Self {
		self.with_policy(TargetedPolicy {
			key: strng::literal!("pol/frontend-connect"),
			name: None,
			creation_timestamp: 0,
			inheritance: PolicyInheritance::default(),
			target: PolicyTarget::Gateway(ListenerTarget {
				gateway_name: strng::literal!("default"),
				gateway_namespace: strng::literal!("default"),
				listener_name: None,
				port,
			}),
			policy: FrontendPolicy::Connect(frontend::Connect { mode }).into(),
		});
		self
	}

	fn memory_client(io: DuplexStream) -> Client<MemoryConnector, Body> {
		::hyper_util::client::legacy::Client::builder(TokioExecutor::new())
			.timer(TokioTimer::new())
			.build(MemoryConnector {
				tls_config: None,
				io: Arc::new(Mutex::new(Some(io))),
			})
	}

	pub fn serve_http(&self, bind_name: BindKey) -> Client<MemoryConnector, Body> {
		Self::memory_client(self.serve(bind_name))
	}
	pub fn serve_https(
		&self,
		bind_name: BindKey,
		sni: Option<&str>,
	) -> Client<MemoryConnector, Body> {
		let io = self.serve(bind_name);
		let tls: BackendTLS = crate::http::backendtls::ResolvedBackendTLS {
			cert: None,
			key: None,
			root: Some(MOCK_TLS_CA_CERT.to_vec()),
			hostname: sni.map(|s| s.to_string()),
			insecure: false,
			insecure_host: true,
			alpn: None,
			subject_alt_names: None,
			key_exchange_groups: None,
			cert_path: None,
			key_path: None,
			root_path: None,
			spiffe: false,
		}
		.try_into()
		.unwrap();
		::hyper_util::client::legacy::Client::builder(TokioExecutor::new())
			.timer(TokioTimer::new())
			.build(MemoryConnector {
				tls_config: Some(tls),
				io: Arc::new(Mutex::new(Some(io))),
			})
	}

	/// Like [`serve_https`], but lets the caller supply the trust root and an optional client
	/// certificate, so tests can drive mutual TLS — e.g. a SPIFFE listener that requires a client
	/// SVID. Hostname verification is skipped (`insecure_host`) because SPIFFE SVIDs carry a
	/// `spiffe://` URI SAN and no DNS SAN.
	pub fn serve_https_client_auth(
		&self,
		bind_name: BindKey,
		sni: Option<&str>,
		root_pem: Vec<u8>,
		client_cert_key_pem: Option<(Vec<u8>, Vec<u8>)>,
	) -> Client<MemoryConnector, Body> {
		let io = self.serve(bind_name);
		let (cert, key) = match client_cert_key_pem {
			Some((c, k)) => (Some(c), Some(k)),
			None => (None, None),
		};
		let tls: BackendTLS = crate::http::backendtls::ResolvedBackendTLS {
			cert,
			key,
			root: Some(root_pem),
			hostname: sni.map(|s| s.to_string()),
			insecure: false,
			insecure_host: true,
			alpn: None,
			subject_alt_names: None,
			key_exchange_groups: None,
			cert_path: None,
			key_path: None,
			root_path: None,
			spiffe: false,
		}
		.try_into()
		.unwrap();

		Client::builder(TokioExecutor::new())
			.timer(TokioTimer::new())
			.build(MemoryConnector {
				tls_config: Some(tls),
				io: Arc::new(Mutex::new(Some(io))),
			})
	}

	// The need to split http/http2 is a hyper limit, not our proxy
	pub fn serve_http2(&self, bind_name: BindKey) -> Client<MemoryConnector, Body> {
		let io = self.serve(bind_name);
		::hyper_util::client::legacy::Client::builder(TokioExecutor::new())
			.timer(TokioTimer::new())
			.http2_only(true)
			.build(MemoryConnector {
				tls_config: None,
				io: Arc::new(Mutex::new(Some(io))),
			})
	}
	pub fn serve_waypoint_http(&self, bind_name: BindKey) -> Client<MemoryConnector, Body> {
		Self::memory_client(self.serve_waypoint(bind_name, true))
	}

	pub fn serve_waypoint_tcp(&self, bind_name: BindKey) -> Client<MemoryConnector, Body> {
		Self::memory_client(self.serve_waypoint(bind_name, false))
	}

	pub fn serve_waypoint_http_port(
		&self,
		bind_name: BindKey,
		dst_port: u16,
	) -> Client<MemoryConnector, Body> {
		Self::memory_client(self.serve_waypoint_with_dst(bind_name, true, dst_port))
	}

	fn serve_waypoint(&self, bind_name: BindKey, is_http: bool) -> DuplexStream {
		self.serve_waypoint_with_dst(bind_name, is_http, 80)
	}

	fn serve_waypoint_with_dst(
		&self,
		bind_name: BindKey,
		is_http: bool,
		dst_port: u16,
	) -> DuplexStream {
		let (client, server) = tokio::io::duplex(8192);
		let server = Socket::from_memory(
			server,
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse().unwrap(),
				local_addr: SocketAddr::new("127.0.0.1".parse().unwrap(), dst_port),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		);
		let svc = self
			.pi
			.stores
			.read_discovery()
			.services
			.get_by_vip(&crate::types::discovery::NetworkAddress {
				network: self.pi.cfg.network.clone(),
				address: "127.0.0.1".parse().unwrap(),
			})
			.unwrap_or_else(|| Arc::new(crate::types::discovery::Service::default()));
		let pi = self.pi.clone();
		let drain = self.drain_rx.clone();
		tokio::spawn(async move {
			Gateway::handle_waypoint(bind_name, pi, svc, server, is_http, drain).await;
		});
		client
	}

	pub fn serve(&self, bind_name: BindKey) -> DuplexStream {
		let (client, server) = tokio::io::duplex(8192);
		let server = Socket::from_memory(
			server,
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse().unwrap(),
				local_addr: "127.0.0.1:80".parse().unwrap(),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		);
		let bind = self.pi.stores.read_binds().bind(&bind_name).unwrap();
		let bind = Gateway::proxy_bind(
			bind_name,
			bind.protocol,
			server,
			self.pi.clone(),
			self.drain_rx.clone(),
		);
		tokio::spawn(async move {
			info!("starting bind...");
			bind.await;
			info!("finished bind...");
		});
		client
	}

	/// Like [`Self::serve`], but the server-side socket already carries a downstream mTLS
	/// identity, simulating a connection tunneled over HBONE where the outer Istio mTLS
	/// layer authenticated the peer (see `Gateway::terminate_gateway_hbone`).
	pub fn serve_with_src_identity(
		&self,
		bind_name: BindKey,
		src_identity: crate::transport::tls::TlsInfo,
	) -> DuplexStream {
		let (client, server) = tokio::io::duplex(8192);
		let mut server = Socket::from_memory(
			server,
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse().unwrap(),
				local_addr: "127.0.0.1:80".parse().unwrap(),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		);
		server
			.ext_mut()
			.insert(crate::transport::stream::TLSConnectionInfo {
				src_identity: Some(src_identity),
				..Default::default()
			});
		let bind = self.pi.stores.read_binds().bind(&bind_name).unwrap();
		let bind = Gateway::proxy_bind(
			bind_name,
			bind.protocol,
			server,
			self.pi.clone(),
			self.drain_rx.clone(),
		);
		tokio::spawn(bind);
		client
	}

	pub fn serve_tunnel(&self, bind_name: BindKey) -> DuplexStream {
		self.serve_tunnel_with_tls_info(bind_name, None)
	}

	pub fn serve_tunnel_with_tls_info(
		&self,
		bind_name: BindKey,
		tls_info: Option<crate::transport::stream::TLSConnectionInfo>,
	) -> DuplexStream {
		let (client, server) = tokio::io::duplex(8192);
		let mut server = Socket::from_memory(
			server,
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse().unwrap(),
				local_addr: "127.0.0.1:80".parse().unwrap(),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		);
		if let Some(tls_info) = tls_info {
			server.ext_mut().insert(tls_info);
		}
		let bind = self.pi.stores.read_binds().bind(&bind_name).unwrap();
		let bind_protocol = bind.protocol;
		let tunnel_protocol = bind.tunnel_protocol;
		let pi = self.pi.clone();
		let drain = self.drain_rx.clone();
		tokio::spawn(async move {
			info!("starting tunnel bind...");
			Gateway::handle_tunnel(bind_name, bind_protocol, tunnel_protocol, server, pi, drain).await;
			info!("finished tunnel bind...");
		});
		client
	}

	pub async fn serve_real_listener(&self, bind_name: BindKey) -> SocketAddr {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();

		let pi = self.pi.clone();
		let drain_rx = self.drain_rx.clone();

		tokio::spawn(async move {
			info!("starting real listener on {}...", addr);
			loop {
				let (tcp_stream, peer_addr) = match listener.accept().await {
					Ok(conn) => conn,
					Err(e) => {
						info!("listener error: {}", e);
						break;
					},
				};
				info!("accepted connection from {}", peer_addr);

				let socket = Socket::from_tcp(tcp_stream).unwrap();

				let bind = Gateway::proxy_bind(
					bind_name.clone(),
					BindProtocol::http,
					socket,
					pi.clone(),
					drain_rx.clone(),
				);
				tokio::spawn(bind);
			}
			info!("finished real listener...");
		});

		addr
	}

	/// Only listeners started with `serve_gateway_listener` release their drain handle; other serve_*
	/// helpers hold one for the life of the test, so a drain after them never completes.
	pub async fn start_drain(self) {
		let Self {
			_drain_tx: drain_tx,
			drain_rx,
			..
		} = self;
		drop(drain_rx);
		tokio::time::timeout(
			std::time::Duration::from_secs(30),
			drain_tx.start_drain_and_wait(drain::DrainMode::Graceful),
		)
		.await
		.expect("drain did not complete; something still holds a DrainWatcher")
	}

	pub async fn serve_gateway_listener(&self, bind_name: BindKey) -> SocketAddr {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		listener.set_nonblocking(true).unwrap();
		let addr = listener.local_addr().unwrap();
		let bind = self.pi.stores.read_binds().bind(&bind_name).unwrap().bind;
		let (_tx, config) = tokio::sync::watch::channel(bind);
		let pi = self.pi.clone();
		let drain = self.drain_rx.clone();
		tokio::spawn(async move {
			Gateway::run_bind(pi, drain, config, listener)
				.await
				.unwrap();
		});
		addr
	}
}

pub fn setup_proxy_test(cfg: &str) -> anyhow::Result<TestBind> {
	agent_core::telemetry::testing::setup_test_logging();
	let config = crate::config::parse_config(cfg.to_string(), None)?;
	Ok(setup_proxy_test_with_config(config))
}

pub fn setup_proxy_test_with_config(config: crate::Config) -> TestBind {
	setup_proxy_test_with_config_and_spiffe(config, None)
}

/// Like [`setup_proxy_test`], but injects a `SpiffeClient` into [`ProxyInputs`] so SPIFFE-sourced
/// listeners/backends can be exercised (e.g. a `tls: spiffe` listener that requires a client SVID).
pub fn setup_proxy_test_with_spiffe(
	cfg: &str,
	spiffe: Option<Arc<crate::control::spiffe::SpiffeClient>>,
) -> anyhow::Result<TestBind> {
	agent_core::telemetry::testing::setup_test_logging();
	let config = crate::config::parse_config(cfg.to_string(), None)?;
	Ok(setup_proxy_test_with_config_and_spiffe(config, spiffe))
}

pub fn setup_proxy_test_with_config_and_spiffe(
	mut config: crate::Config,
	spiffe: Option<Arc<crate::control::spiffe::SpiffeClient>>,
) -> TestBind {
	// Mock backends listen on loopback.
	config.backend.allow_dynamic_loopback = true;
	agent_core::telemetry::testing::setup_test_logging();
	crate::crypto::init();
	let encoder = config.session_encoder.clone();
	let histogram_mode = config.histograms;
	let stores = Stores::new(config.ipv6_enabled, config.threading_mode);
	let client = client::Client::new(&config.dns, None, config.backend.clone(), None);
	let (drain_tx, drain_rx) = drain::new();
	let pi = Arc::new(ProxyInputs {
		cfg: Arc::new(config),
		stores: stores.clone(),
		metrics: Arc::new(crate::metrics::Metrics::new(
			metrics::sub_registry(&mut Registry::default()),
			Default::default(),
			histogram_mode,
		)),
		model_catalog: catalog::ModelCatalog::empty(),
		admin: None,
		stats: None,
		upstream: client.clone(),
		ca: None,
		spiffe,

		mcp_state: mcp::App::new(stores.clone(), encoder),
		admission: Default::default(),
		activation: Default::default(),
	});
	TestBind {
		pi,
		drain_rx,
		_drain_tx: drain_tx,

		routes: 0,
		policies: 0,
	}
}

pub async fn read_body_raw(body: impl Into<crate::http::Body>) -> Bytes {
	body.into().into_bytes(2_097_152).await.unwrap()
}

pub async fn read_body(body: impl Into<crate::http::Body>) -> RequestDump {
	let b = read_body_raw(body).await;
	serde_json::from_slice(&b).unwrap()
}

/// Check if `subset` is a subset of `superset`
/// Returns true if all keys/values in `subset` exist in `superset` with matching values
/// `superset` can have additional keys not present in `subset`
pub fn is_json_subset(subset: &Value, superset: &Value) -> bool {
	match (subset, superset) {
		// If both are objects, check that all keys in subset exist in superset with matching values
		(Value::Object(subset_map), Value::Object(superset_map)) => {
			subset_map.iter().all(|(key, subset_value)| {
				superset_map
					.get(key)
					.is_some_and(|superset_value| is_json_subset(subset_value, superset_value))
			})
		},

		// If both are arrays, check that subset array is a prefix or exact match of superset array
		(Value::Array(subset_arr), Value::Array(superset_arr)) => {
			subset_arr.len() <= superset_arr.len()
				&& subset_arr
					.iter()
					.zip(superset_arr.iter())
					.all(|(a, b)| is_json_subset(a, b))
		},

		// For primitive values, they must be exactly equal
		_ => subset == superset,
	}
}
