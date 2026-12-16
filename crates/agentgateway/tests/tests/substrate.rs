use std::net::SocketAddr;

use agentgateway::test_helpers::{ateapimock, credprovidermock, oteltracemock};
use agentgateway::transport::stream::{SocketType, TLSConnectionInfo};
use agentgateway::transport::tls::TlsInfo;
use agentgateway::types::agent::{Backend, BackendWithPolicies, BindMode, TunnelProtocol};
use futures::FutureExt;
use protos::ateapi::{
	Actor, ActorState, ActorStatus, EgressPolicy, ResourceMetadata, ResumeActorResponse,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tonic_types::{ErrorDetails, StatusExt};

use crate::common::prelude::*;

const ACTOR_UID: &str = "6f1c2d3e-4a5b-6c7d-8e9f-0a1b2c3d4e5f";
const WORKER_SPIFFE_ID: &str = "spiffe://cluster.local/ns/ate-system/sa/ateworker";
// Port 1 is privileged and outside the ephemeral range: nothing in the test process listens there.
const UNREACHABLE_ADDR: &str = "127.0.0.1:1";

#[test]
fn substrate_control_api_wire_tags() {
	// Canonical Substrate tags: Actor.status=5 and actor credential request fields=1,2,3.
	let actor = <Actor as prost::Message>::decode(&b"\x2a\x04\x08\x02\x12\x00"[..]).unwrap();
	let status = actor.status.unwrap();
	assert_eq!(status.state, ActorState::Running as i32);
	assert!(status.worker_assignment.is_some());

	// WorkerAssignment.worker_spiffe_id is field 10 (wire tag 0x52 = (10 << 3) | 2).
	let decoded =
		<protos::ateapi::WorkerAssignment as prost::Message>::decode(&b"\x52\x01a"[..]).unwrap();
	assert_eq!(decoded.worker_spiffe_id, "a");

	let request = protos::ateapi::MintActorJwtRequest {
		actor: Some(protos::ateapi::ObjectRef {
			atespace: "a".into(),
			name: "b".into(),
		}),
		audiences: vec!["x".into()],
		expiration_seconds: 1,
		client_certificate_sha256: Vec::new(),
	};
	assert_eq!(
		prost::Message::encode_to_vec(&request),
		b"\x0a\x06\x0a\x01a\x12\x01b\x12\x01x\x18\x01",
	);
	let request = protos::ateapi::MintActorCertificateRequest {
		actor: Some(protos::ateapi::ObjectRef {
			atespace: "a".into(),
			name: "b".into(),
		}),
		actor_uid: "uid-1".into(),
		certificate_signing_request: vec![1, 2, 3],
	};
	assert_eq!(
		prost::Message::encode_to_vec(&request),
		b"\x0a\x06\x0a\x01a\x12\x01b\x12\x05uid-1\x1a\x03\x01\x02\x03",
	);
	let header = protos::ateapi::CredentialHeader {
		token_exchange: Some(protos::ateapi::TokenExchangeSource {
			token_url: "x".to_owned(),
			..Default::default()
		}),
		..Default::default()
	};
	assert_eq!(prost::Message::encode_to_vec(&header), b"\x2a\x03\x0a\x01x");
}

async fn send_request(io: MemoryClient, method: Method, url: &str) -> Response {
	let authority = url
		.strip_prefix("http://")
		.and_then(|url| url.split('/').next())
		.expect("Substrate ingress test URL has an HTTP authority");
	let mut labels = authority.split('.');
	let actor = labels
		.next()
		.expect("Substrate ingress test URL has an actor");
	let atespace = labels
		.next()
		.expect("Substrate ingress test URL has an atespace");
	let target_actor = format!("{atespace}/{actor}");
	send_request_headers(
		io,
		method,
		url,
		&[("ate-target-actor", target_actor.as_str())],
	)
	.await
}

#[derive(Clone)]
struct IngressHandler {
	pod_ip: String,
	calls: Arc<AtomicUsize>,
	resumed: bool,
	uid: &'static str,
}

#[derive(Clone)]
struct EgressHandler {
	uid: &'static str,
	state: Option<i32>,
	error: Option<tonic::Code>,
}

#[derive(Clone)]
struct CredentialEgressHandler {
	policy: Result<EgressPolicy, tonic::Status>,
	state: ActorState,
	mint_calls: Option<Arc<AtomicUsize>>,
	mint_delay: Duration,
	jwt_expiration_seconds: i64,
}

#[async_trait::async_trait]
impl ateapimock::Handler for CredentialEgressHandler {
	async fn get_actor(
		&mut self,
		request: &protos::ateapi::GetActorRequest,
	) -> Result<Actor, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		assert_eq!(
			(actor.atespace.as_str(), actor.name.as_str()),
			("demo", "my-actor")
		);
		Ok(Actor {
			metadata: Some(ResourceMetadata {
				uid: "uid-1".to_owned(),
				..Default::default()
			}),
			status: Some(ActorStatus {
				state: self.state as i32,
				worker_assignment: None,
			}),
		})
	}

	async fn get_actor_egress_policy(
		&mut self,
		request: &protos::ateapi::GetActorEgressPolicyRequest,
	) -> Result<EgressPolicy, tonic::Status> {
		if request.name != "default" {
			return Err(tonic::Status::invalid_argument("name must be default"));
		}
		let actor = request.actor.as_ref().unwrap();
		assert_eq!(
			(actor.atespace.as_str(), actor.name.as_str()),
			("demo", "my-actor")
		);
		self.policy.clone()
	}

	async fn mint_actor_jwt(
		&mut self,
		request: &protos::ateapi::MintActorJwtRequest,
	) -> Result<protos::ateapi::MintActorJwtResponse, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		assert_eq!(
			(actor.atespace.as_str(), actor.name.as_str()),
			("demo", "my-actor")
		);
		assert_eq!(request.audiences, ["https://api.example.com"]);
		assert_eq!(request.expiration_seconds, self.jwt_expiration_seconds);
		self
			.mint_calls
			.as_ref()
			.unwrap()
			.fetch_add(1, Ordering::Relaxed);
		tokio::time::sleep(self.mint_delay).await;
		Ok(protos::ateapi::MintActorJwtResponse {
			actor_jwt: "minted-actor-jwt".to_owned(),
		})
	}
}

#[derive(Clone)]
struct CredentialHandler {
	calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl credprovidermock::Handler for CredentialHandler {
	async fn fetch_secret(
		&mut self,
		request: &protos::credprovider::FetchSecretRequest,
	) -> Result<protos::credprovider::FetchSecretResponse, tonic::Status> {
		assert_eq!(
			request.uri,
			"ate-secret://kubernetes.io/default/upstream-token"
		);
		assert_eq!(
			request.actor_spiffe_id,
			"spiffe://substrate-actor.local/actor/demo/my-actor"
		);
		self.calls.fetch_add(1, Ordering::Relaxed);
		Ok(protos::credprovider::FetchSecretResponse {
			opaque_bytes: b"injected-token".to_vec(),
		})
	}
}

#[async_trait::async_trait]
impl ateapimock::Handler for EgressHandler {
	async fn get_actor(
		&mut self,
		request: &protos::ateapi::GetActorRequest,
	) -> Result<Actor, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		assert_eq!(
			(actor.atespace.as_str(), actor.name.as_str()),
			("demo", "my-actor")
		);
		if let Some(code) = self.error {
			return Err(tonic::Status::new(code, "GetActor failed"));
		}
		Ok(Actor {
			metadata: Some(ResourceMetadata {
				uid: self.uid.to_owned(),
				..Default::default()
			}),
			status: self.state.map(|state| ActorStatus {
				state,
				worker_assignment: None,
			}),
		})
	}
}

#[async_trait::async_trait]
impl ateapimock::Handler for IngressHandler {
	async fn resume_actor(
		&mut self,
		request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		assert_eq!(actor.atespace, "demo");
		assert_eq!(actor.name, "my-actor");
		self.calls.fetch_add(1, Ordering::Relaxed);
		Ok(ResumeActorResponse {
			actor: Some(Actor {
				metadata: Some(ResourceMetadata {
					uid: self.uid.to_owned(),
					..Default::default()
				}),
				status: Some(ActorStatus {
					state: 0,
					worker_assignment: Some(protos::ateapi::WorkerAssignment {
						worker_pod_ips: vec![self.pod_ip.clone()],
						worker_spiffe_id: WORKER_SPIFFE_ID.to_owned(),
					}),
				}),
			}),
			resumed: self.resumed,
		})
	}
}

#[derive(Clone)]
struct ParkingHandler {
	pod_ip: String,
	calls: Arc<AtomicUsize>,
	failures_before_success: usize,
	failure_code: tonic::Code,
	entered: Option<Arc<Notify>>,
	resumed: bool,
}

#[derive(Clone)]
struct RejectedResumeHandler {
	status: tonic::Status,
	calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ateapimock::Handler for RejectedResumeHandler {
	async fn resume_actor(
		&mut self,
		_request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		self.calls.fetch_add(1, Ordering::Relaxed);
		Err(self.status.clone())
	}
}

#[derive(Clone)]
struct SelectiveParkingHandler {
	pod_ip: String,
	parked_actor: String,
	entered: Arc<Notify>,
	release: Arc<Notify>,
	calls: Arc<AtomicUsize>,
	resumed: bool,
	uid: &'static str,
}

#[async_trait::async_trait]
impl ateapimock::Handler for SelectiveParkingHandler {
	async fn resume_actor(
		&mut self,
		request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		self.calls.fetch_add(1, Ordering::Relaxed);
		if actor.name == self.parked_actor {
			self.entered.notify_one();
			self.release.notified().await;
		}
		Ok(ResumeActorResponse {
			actor: Some(Actor {
				metadata: Some(ResourceMetadata {
					uid: self.uid.to_owned(),
					..Default::default()
				}),
				status: Some(ActorStatus {
					state: 0,
					worker_assignment: Some(protos::ateapi::WorkerAssignment {
						worker_pod_ips: vec![self.pod_ip.clone()],
						worker_spiffe_id: WORKER_SPIFFE_ID.to_owned(),
					}),
				}),
			}),
			resumed: self.resumed,
		})
	}
}

#[async_trait::async_trait]
impl ateapimock::Handler for ParkingHandler {
	async fn resume_actor(
		&mut self,
		_request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		let call = self.calls.fetch_add(1, Ordering::Relaxed);
		if call == 0 {
			self
				.entered
				.as_ref()
				.inspect(|entered| entered.notify_one());
		}
		if call < self.failures_before_success {
			return Err(tonic::Status::new(
				self.failure_code,
				"no free workers available",
			));
		}
		Ok(ResumeActorResponse {
			actor: Some(Actor {
				status: Some(ActorStatus {
					state: 0,
					worker_assignment: Some(protos::ateapi::WorkerAssignment {
						worker_pod_ips: vec![self.pod_ip.clone()],
						worker_spiffe_id: WORKER_SPIFFE_ID.to_owned(),
					}),
				}),
				..Default::default()
			}),
			resumed: self.resumed,
		})
	}
}

fn shared_test_ca() -> &'static TestCa {
	static CA: std::sync::OnceLock<TestCa> = std::sync::OnceLock::new();
	CA.get_or_init(TestCa::new)
}

async fn spiffe_actor_mock() -> (wiremock::MockServer, SocketAddr) {
	let actor = simple_mock().await;
	let tls_addr = shared_test_ca()
		.spawn_tls_forwarder(*actor.address(), WORKER_SPIFFE_ID)
		.await;
	(actor, tls_addr)
}

#[tokio::test]
async fn actor_ingress_resolves_the_dynamic_backend() {
	let (actor, actor_addr) = spiffe_actor_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor_addr.ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
			}
		}))
		.await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://my-actor.demo.actors.resources.substrate.ate.dev/",
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 1);
	let actor_requests = actor.received_requests().await.unwrap();
	assert_eq!(
		actor_requests[0].headers.get("x-ate-target-port").unwrap(),
		"80"
	);
}

struct TraceparentHandler(IngressHandler, Arc<StdMutex<Vec<String>>>);

#[async_trait::async_trait]
impl ateapimock::Handler for TraceparentHandler {
	async fn resume_actor(
		&mut self,
		request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		self.0.resume_actor(request).await
	}

	fn resume_actor_metadata(&mut self, metadata: &tonic::metadata::MetadataMap) {
		let tp = metadata.get("traceparent").and_then(|v| v.to_str().ok());
		self.1.lock().unwrap().extend(tp.map(str::to_owned));
	}
}

struct TraceHandler {
	spans: Arc<StdMutex<Vec<opentelemetry_proto::tonic::trace::v1::Span>>>,
}

#[async_trait::async_trait]
impl oteltracemock::Handler for TraceHandler {
	async fn export(
		&mut self,
		request: &opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest,
	) -> Result<
		opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse,
		tonic::Status,
	> {
		self.spans.lock().unwrap().extend(
			request
				.resource_spans
				.iter()
				.flat_map(|resource| &resource.scope_spans)
				.flat_map(|scope| &scope.spans)
				.cloned(),
		);
		oteltracemock::ok_response()
	}
}

#[tokio::test]
async fn actor_ingress_propagates_trace_context_to_resume_actor() {
	unsafe {
		std::env::set_var("OTEL_BLRP_SCHEDULE_DELAY", "20");
		std::env::set_var("OTEL_BSP_SCHEDULE_DELAY", "20");
	}
	let spans = Arc::new(StdMutex::new(Vec::new()));
	let otel = oteltracemock::OtelTraceMock::new({
		let spans = Arc::clone(&spans);
		move || TraceHandler {
			spans: Arc::clone(&spans),
		}
	})
	.spawn()
	.await;
	let (_actor, actor_addr) = spiffe_actor_mock().await;
	let seen = Arc::new(StdMutex::new(Vec::new()));
	let api = ateapimock::AteApiMock::new({
		let (seen, pod_ip) = (seen.clone(), actor_addr.ip().to_string());
		move || {
			let inner = IngressHandler {
				pod_ip: pod_ip.clone(),
				calls: Default::default(),
				resumed: true,
				uid: ACTOR_UID,
			};
			TraceparentHandler(inner, seen.clone())
		}
	})
	.spawn()
	.await;

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_frontend_policy(json!({"tracing": {"host": otel.address.to_string()}}))
		.await;
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
			}
		}))
		.await;

	let client_tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
	let response = send_request_headers(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://my-actor.demo.actors.resources.substrate.ate.dev/",
		&[
			("ate-target-actor", "demo/my-actor"),
			("traceparent", client_tp),
		],
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);

	// Same trace and sampled flag, but the gateway's own span as parent.
	let seen = seen.lock().unwrap().clone();
	assert_eq!(seen.len(), 1, "{seen:?}");
	assert_eq!(seen[0][..36], client_tp[..36]);
	assert_ne!(seen[0][36..52], client_tp[36..52]);
	assert!(seen[0].ends_with("-01"), "{}", seen[0]);

	tokio::time::timeout(Duration::from_secs(2), async {
		while spans.lock().unwrap().len() < 2 {
			tokio::task::yield_now().await;
		}
	})
	.await
	.unwrap();

	let spans = spans.lock().unwrap();
	let resume_actor = spans
		.iter()
		.find(|span| span.name == "substrate.ateapi.v1.Control/ResumeActor")
		.expect("ResumeActor client span should be exported");
	let request = spans
		.iter()
		.find(|span| {
			span.trace_id == resume_actor.trace_id && span.span_id == resume_actor.parent_span_id
		})
		.expect("parent request span should be exported");
	assert_eq!(resume_actor.trace_id, request.trace_id);
	assert_eq!(resume_actor.parent_span_id, request.span_id);
}

#[tokio::test]
async fn actor_ingress_parks_while_worker_capacity_recovers() {
	let (_actor, actor_addr) = spiffe_actor_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor_addr.ip().to_string();
		move || ParkingHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			failures_before_success: 2,
			failure_code: tonic::Code::ResourceExhausted,
			entered: None,
			resumed: true,
		}
	})
	.spawn()
	.await;

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
				"requestParking": {
					"budget": "1s",
					"max": 1,
					"retryInterval": "1ms",
					"retryFactor": 1.0,
				}
			}
		}))
		.await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://my-actor.demo.actors.resources.substrate.ate.dev/",
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn actor_ingress_sheds_when_request_parking_is_full() {
	let (_actor, actor_addr) = spiffe_actor_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let pod_ip = actor_addr.ip().to_string();
		move || ParkingHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			failures_before_success: 2,
			failure_code: tonic::Code::ResourceExhausted,
			entered: Some(entered.clone()),
			resumed: true,
		}
	})
	.spawn()
	.await;

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
				"requestParking": {
					"budget": "1s",
					"max": 1,
					"retryInterval": "100ms",
					"retryFactor": 1.0,
				}
			}
		}))
		.await;

	let first = tokio::spawn(send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://my-actor.demo.actors.resources.substrate.ate.dev/",
	));
	entered.notified().await;
	let second = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://another-actor.demo.actors.resources.substrate.ate.dev/",
	)
	.await;
	assert_eq!(second.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(first.await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn actor_ingress_keeps_cached_actor_available_when_parking_is_full() {
	let (_actor, actor_addr) = spiffe_actor_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let release = release.clone();
		let pod_ip = actor_addr.ip().to_string();
		move || SelectiveParkingHandler {
			pod_ip: pod_ip.clone(),
			parked_actor: "cold-actor".to_string(),
			entered: entered.clone(),
			release: release.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
				"requestParking": {
					"budget": "1s",
					"max": 1,
				}
			}
		}))
		.await;

	let running_actor = "http://running-actor.demo.actors.resources.substrate.ate.dev/";
	assert_eq!(
		send_request(gateway.serve_http(BIND_KEY), Method::GET, running_actor)
			.await
			.status(),
		StatusCode::OK
	);

	let cold = tokio::spawn(send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		"http://cold-actor.demo.actors.resources.substrate.ate.dev/",
	));
	entered.notified().await;

	assert_eq!(
		send_request(gateway.serve_http(BIND_KEY), Method::GET, running_actor)
			.await
			.status(),
		StatusCode::OK
	);
	assert_eq!(calls.load(Ordering::Relaxed), 2);

	release.notify_one();
	assert_eq!(cold.await.unwrap().status(), StatusCode::OK);
}

/// Asserts the access log emitted `ate.router.resume` for the request that used `path`. Every
/// caller needs its own path: the capture buffer is process-global.
async fn assert_logged_resume(path: &str, want: &str) {
	agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", path),
		("ate.router.resume", want),
	])
	.await
	.unwrap();
}

fn logged_route_duration(log: &Value) -> f64 {
	let duration = &log["ate.router.route.duration"];
	assert!(
		duration.as_str().is_none(),
		"the route duration must be a number, not a formatted string: {log:#?}"
	);
	duration
		.as_f64()
		.unwrap_or_else(|| panic!("no numeric ate.router.route.duration: {log:#?}"))
}

async fn find_request_log(path: &str) -> Value {
	agent_core::telemetry::testing::eventually_find(&[("scope", "request"), ("http.path", path)])
		.await
		.unwrap()
}

fn actor_url(actor: &str, path: &str) -> String {
	format!("http://{actor}.demo.actors.resources.substrate.ate.dev{path}")
}

async fn resume_disposition_gateway(
	api_address: std::net::SocketAddr,
	actor_port: u16,
) -> agentgateway::test_helpers::proxymock::TestBind {
	let tls_addr = shared_test_ca()
		.spawn_tls_forwarder(
			SocketAddr::from(([127, 0, 0, 1], actor_port)),
			WORKER_SPIFFE_ID,
		)
		.await;
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api_address.to_string(),
				"connectTargetPort": tls_addr.port(),
			}
		}))
		.await;
	gateway
}

async fn actor_service_ingress_response(
	api_address: SocketAddr,
	request_parking: Value,
) -> Response {
	let dynamic = Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None);
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(dynamic.into())
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api_address.to_string(),
				"connectTargetPort": 80,
				"requestParking": request_parking,
			}
		}))
		.await;
	send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", "/"),
	)
	.await
}

#[tokio::test]
async fn actor_ingress_rejections_match_substrate_contract() {
	let response =
		actor_service_ingress_response(UNREACHABLE_ADDR.parse().unwrap(), json!({ "max": 0 })).await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(response.headers()["ate-error-reason"], "API_UNAVAILABLE");

	let api = ateapimock::AteApiMock::new(|| RejectedResumeHandler {
		status: tonic::Status::unavailable("resume unavailable"),
		calls: Default::default(),
	})
	.spawn()
	.await;
	let response = actor_service_ingress_response(
		api.address,
		json!({
			"budget": "100ms",
			"max": 1,
			"retryInterval": "10ms",
			"retryFactor": 1.0,
		}),
	)
	.await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(response.headers()["ate-error-reason"], "API_UNAVAILABLE");

	let status = tonic::Status::with_error_details(
		tonic::Code::ResourceExhausted,
		"resume refused",
		ErrorDetails::with_error_info("NO_CAPACITY", "ate.dev", std::collections::HashMap::new()),
	);
	let api = ateapimock::AteApiMock::new(move || RejectedResumeHandler {
		status: status.clone(),
		calls: Default::default(),
	})
	.spawn()
	.await;
	let response = actor_service_ingress_response(api.address, json!({ "max": 0 })).await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(response.headers()["ate-error-reason"], "NO_CAPACITY");

	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		move || RejectedResumeHandler {
			status: tonic::Status::failed_precondition("resume refused"),
			calls: calls.clone(),
		}
	})
	.spawn()
	.await;
	let response = actor_service_ingress_response(
		api.address,
		json!({
			"budget": "100ms",
			"max": 1,
			"retryInterval": "10ms",
			"retryFactor": 1.0,
		}),
	)
	.await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert!(!response.headers().contains_key("ate-error-reason"));
	assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn actor_ingress_reports_a_triggered_resume_as_a_cold_start() {
	const PATH: &str = "/resume-triggered";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let mut trace_rx = agentgateway::proxy::dtrace::track_expression(Some(
		agentgateway::cel::Expression::new_strict(format!("request.path == '{PATH}'")).unwrap(),
	));
	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 1);

	assert_logged_resume(PATH, "triggered").await;

	let mut events = Vec::new();
	while let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(50), trace_rx.recv()).await {
		events.push(serde_json::to_value(msg).unwrap())
	}
	let resumes: Vec<&serde_json::Value> = events
		.iter()
		.filter(|event| event["message"]["type"] == "policyEvent")
		.filter(|event| event["message"]["kind"] == "substrate")
		.map(|event| &event["message"]["details"]["resume"])
		.collect();
	assert_eq!(resumes, vec!["triggered"], "{events:#?}");
}

#[tokio::test]
async fn actor_ingress_reports_no_resume_when_the_actor_is_already_running() {
	const PATH: &str = "/resume-already-running";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: false,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 1);
	assert_logged_resume(PATH, "none").await;
}

#[tokio::test]
async fn actor_ingress_reports_no_resume_for_a_cache_hit_after_a_cold_start() {
	const COLD_PATH: &str = "/resume-cache-cold";
	const WARM_PATH: &str = "/resume-cache-warm";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	for path in [COLD_PATH, WARM_PATH] {
		let response = send_request(
			gateway.serve_http(BIND_KEY),
			Method::GET,
			&actor_url("my-actor", path),
		)
		.await;
		assert_eq!(response.status(), StatusCode::OK);
	}

	assert_eq!(
		calls.load(Ordering::Relaxed),
		1,
		"the second request must be served from the assignment cache"
	);
	assert_logged_resume(COLD_PATH, "triggered").await;
	assert_logged_resume(WARM_PATH, "none").await;
}

#[tokio::test]
async fn actor_ingress_logs_the_actor_uid_on_a_cold_start() {
	const PATH: &str = "/actor-uid-cold";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 1);

	let log = find_request_log(PATH).await;
	assert_eq!(log["ate.actor.uid"].as_str(), Some(ACTOR_UID), "{log:#?}");
}

#[tokio::test]
async fn actor_ingress_logs_the_actor_uid_from_the_assignment_cache() {
	const COLD_PATH: &str = "/actor-uid-cache-cold";
	const WARM_PATH: &str = "/actor-uid-cache-warm";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	for path in [COLD_PATH, WARM_PATH] {
		let response = send_request(
			gateway.serve_http(BIND_KEY),
			Method::GET,
			&actor_url("my-actor", path),
		)
		.await;
		assert_eq!(response.status(), StatusCode::OK);
	}

	assert_eq!(
		calls.load(Ordering::Relaxed),
		1,
		"the second request must be served from the assignment cache"
	);
	for path in [COLD_PATH, WARM_PATH] {
		let log = find_request_log(path).await;
		assert_eq!(
			log["ate.actor.uid"].as_str(),
			Some(ACTOR_UID),
			"{path}: {log:#?}"
		);
	}
}

#[tokio::test]
async fn actor_ingress_logs_actor_identity_under_the_upstream_spellings() {
	const PATH: &str = "/actor-identity-spelling";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);

	let log = find_request_log(PATH).await;
	assert_eq!(log["ate.actor.name"].as_str(), Some("my-actor"), "{log:#?}");
	assert_eq!(log["ate.actor.uid"].as_str(), Some(ACTOR_UID), "{log:#?}");
	assert_eq!(log["ate.atespace"].as_str(), Some("demo"), "{log:#?}");
	assert!(
		log.get("ate.actor.id").is_none(),
		"ate.actor.id was renamed to ate.actor.name: {log:#?}"
	);
}

#[tokio::test]
async fn actor_ingress_reports_a_joined_resume_for_a_follower_on_an_in_flight_resume() {
	const LEADER_PATH: &str = "/resume-join-leader";
	const FOLLOWER_PATH: &str = "/resume-join-follower";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let release = release.clone();
		let pod_ip = actor.address().ip().to_string();
		move || SelectiveParkingHandler {
			pod_ip: pod_ip.clone(),
			parked_actor: "my-actor".to_string(),
			entered: entered.clone(),
			release: release.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let leader = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", LEADER_PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	// The leader is inside ResumeActor, so the singleflight placeholder exists and the follower
	// cannot become a second leader or read a warm cache entry.
	entered.notified().await;
	let follower = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", FOLLOWER_PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	tokio::time::sleep(Duration::from_millis(200)).await;
	release.notify_one();

	assert_eq!(leader.await.unwrap().status(), StatusCode::OK);
	assert_eq!(follower.await.unwrap().status(), StatusCode::OK);
	assert_eq!(
		calls.load(Ordering::Relaxed),
		1,
		"the follower must have joined the leader's resume, not started its own"
	);

	assert_logged_resume(LEADER_PATH, "triggered").await;
	assert_logged_resume(FOLLOWER_PATH, "joined").await;
}

#[tokio::test]
async fn actor_ingress_reports_the_activation_time_for_a_triggered_resume() {
	const PATH: &str = "/route-duration-triggered";
	const GATE: Duration = Duration::from_millis(300);
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let release = release.clone();
		let pod_ip = actor.address().ip().to_string();
		move || SelectiveParkingHandler {
			pod_ip: pod_ip.clone(),
			parked_actor: "my-actor".to_string(),
			entered: entered.clone(),
			release: release.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let request = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	entered.notified().await;
	tokio::time::sleep(GATE).await;
	release.notify_one();
	assert_eq!(request.await.unwrap().status(), StatusCode::OK);

	assert_logged_resume(PATH, "triggered").await;
	let log = find_request_log(PATH).await;
	let duration = logged_route_duration(&log);
	assert!(
		duration >= 0.25,
		"a resume gated for {GATE:?} must report at least that long, got {duration}: {log:#?}"
	);
}

#[tokio::test]
async fn actor_ingress_reports_a_followers_own_wait_rather_than_the_leaders() {
	const LEADER_PATH: &str = "/route-duration-leader";
	const FOLLOWER_PATH: &str = "/route-duration-follower";
	const LEAD: Duration = Duration::from_millis(300);
	const FOLLOWER_WAIT: Duration = Duration::from_millis(200);
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let release = release.clone();
		let pod_ip = actor.address().ip().to_string();
		move || SelectiveParkingHandler {
			pod_ip: pod_ip.clone(),
			parked_actor: "my-actor".to_string(),
			entered: entered.clone(),
			release: release.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let leader = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", LEADER_PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	// The leader is inside ResumeActor. It stays there for LEAD before the follower is even sent,
	// so the two requests cannot have waited the same amount of time.
	entered.notified().await;
	tokio::time::sleep(LEAD).await;
	let follower = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", FOLLOWER_PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	// Both requests hold parking permits once the follower reaches actor resolution.
	let parked = &gateway.pi.metrics.substrate_request_parking_active;
	tokio::time::timeout(Duration::from_secs(2), async {
		while parked.get() != 2 {
			tokio::time::sleep(Duration::from_millis(1)).await;
		}
	})
	.await
	.expect("follower should park while the leader is held in ResumeActor");
	tokio::time::sleep(FOLLOWER_WAIT).await;
	release.notify_one();

	assert_eq!(leader.await.unwrap().status(), StatusCode::OK);
	assert_eq!(follower.await.unwrap().status(), StatusCode::OK);
	assert_eq!(
		calls.load(Ordering::Relaxed),
		1,
		"the follower must have joined the leader's resume, not started its own"
	);
	assert_logged_resume(LEADER_PATH, "triggered").await;
	assert_logged_resume(FOLLOWER_PATH, "joined").await;

	let leader_log = find_request_log(LEADER_PATH).await;
	let follower_log = find_request_log(FOLLOWER_PATH).await;
	let leader_duration = logged_route_duration(&leader_log);
	let follower_duration = logged_route_duration(&follower_log);
	assert!(
		leader_duration >= 0.45,
		"the leader waited {LEAD:?} + {FOLLOWER_WAIT:?}, got {leader_duration}: {leader_log:#?}"
	);
	assert!(
		follower_duration >= 0.15,
		"the follower parked on the guard for {FOLLOWER_WAIT:?}, got {follower_duration}: {follower_log:#?}"
	);
	assert!(
		leader_duration - follower_duration > 0.15,
		"a follower must report its own wait, not the leader's cached number: \
		 leader={leader_duration} follower={follower_duration}"
	);
}

#[tokio::test]
async fn actor_ingress_reports_a_near_zero_duration_for_a_cache_hit() {
	const COLD_PATH: &str = "/route-duration-cache-cold";
	const WARM_PATH: &str = "/route-duration-cache-warm";
	const GATE: Duration = Duration::from_millis(300);
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let entered = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let entered = entered.clone();
		let release = release.clone();
		let pod_ip = actor.address().ip().to_string();
		move || SelectiveParkingHandler {
			pod_ip: pod_ip.clone(),
			parked_actor: "my-actor".to_string(),
			entered: entered.clone(),
			release: release.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let cold = tokio::spawn({
		let io = gateway.serve_http(BIND_KEY);
		let url = actor_url("my-actor", COLD_PATH);
		async move { send_request(io, Method::GET, &url).await }
	});
	entered.notified().await;
	tokio::time::sleep(GATE).await;
	release.notify_one();
	assert_eq!(cold.await.unwrap().status(), StatusCode::OK);

	let warm = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", WARM_PATH),
	)
	.await;
	assert_eq!(warm.status(), StatusCode::OK);
	assert_eq!(
		calls.load(Ordering::Relaxed),
		1,
		"the second request must be served from the assignment cache"
	);

	let cold_log = find_request_log(COLD_PATH).await;
	let warm_log = find_request_log(WARM_PATH).await;
	let cold_duration = logged_route_duration(&cold_log);
	let warm_duration = logged_route_duration(&warm_log);
	assert!(
		warm_duration < 0.05,
		"a cache hit resolves without ateapi, got {warm_duration}: {warm_log:#?}"
	);
	assert!(
		cold_duration - warm_duration > 0.15,
		"a cache hit must not inherit the cold start's duration: \
		 cold={cold_duration} warm={warm_duration}"
	);
}

#[tokio::test]
async fn actor_ingress_emits_the_route_duration_as_a_number_of_seconds() {
	const PATH: &str = "/route-duration-number";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);

	let log = find_request_log(PATH).await;
	assert!(
		log["ate.router.route.duration"].is_number(),
		"a latency panel queries this arithmetically: {log:#?}"
	);
	assert!(
		log["duration"].as_str().is_some(),
		"the sibling `duration` is the formatted style this key must not copy: {log:#?}"
	);
}

#[tokio::test]
async fn actor_ingress_reports_no_resume_when_the_resume_fails() {
	const PATH: &str = "/resume-failed";
	let actor = simple_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor.address().ip().to_string();
		move || ParkingHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			failures_before_success: 1,
			failure_code: tonic::Code::NotFound,
			entered: None,
			resumed: true,
		}
	})
	.spawn()
	.await;
	let gateway = resume_disposition_gateway(api.address, actor.address().port()).await;

	let mut trace_rx = agentgateway::proxy::dtrace::track_expression(Some(
		agentgateway::cel::Expression::new_strict(format!("request.path == '{PATH}'")).unwrap(),
	));
	let response = send_request(
		gateway.serve_http(BIND_KEY),
		Method::GET,
		&actor_url("my-actor", PATH),
	)
	.await;
	assert_eq!(response.status(), StatusCode::NOT_FOUND);
	assert_eq!(calls.load(Ordering::Relaxed), 1);

	assert_logged_resume(PATH, "none").await;

	let mut events = Vec::new();
	while let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(50), trace_rx.recv()).await {
		events.push(serde_json::to_value(msg).unwrap())
	}
	let resumes: Vec<&serde_json::Value> = events
		.iter()
		.filter(|event| event["message"]["type"] == "policyEvent")
		.filter(|event| event["message"]["kind"] == "substrate")
		.map(|event| &event["message"]["details"]["resume"])
		.collect();
	assert_eq!(resumes, vec!["none"], "{events:#?}");
}

#[rstest::rstest]
#[case(false)]
#[case(true)]
#[tokio::test]
async fn actor_ingress_uses_the_original_connect_target_actor(#[case] http2: bool) {
	let (actor, actor_addr) = spiffe_actor_mock().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = actor_addr.ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;

	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15012".parse().unwrap();
	outer.tunnel_protocol = TunnelProtocol::Connect;
	let mut inner = simple_bind();
	inner.key = strng::literal!("bind/wildcard");
	inner.mode = BindMode::Internal;
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(shared_test_ca().spiffe_dynamic_backend())
		.with_bind(outer)
		.with_bind(inner)
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": actor_addr.port(),
			}
		}))
		.await;

	let mut io = SocketType::Memory(gateway.serve_tunnel(strng::literal!("outer")));
	let connect_target = "application.example:9090";
	let mut connection = None;
	if http2 {
		let (mut sender, driver) =
			hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
				.handshake(hyper_util::rt::TokioIo::new(io))
				.await
				.unwrap();
		connection = Some(tokio::spawn(driver));
		let mut response = sender
			.send_request(
				::http::Request::builder()
					.method(Method::CONNECT)
					.uri(connect_target)
					.header("ate-target-actor", "demo/my-actor")
					.body(Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		io = SocketType::Upgraded(hyper_util::rt::TokioIo::new(
			hyper::upgrade::on(&mut response).await.unwrap(),
		));
	} else {
		io.write_all(
	format!(
		"CONNECT {connect_target} HTTP/1.1\r\nHost: unrelated.example:8080\r\nate-target-actor: demo/my-actor\r\n\r\n"
	)
	.as_bytes(),
	)
	.await
	.unwrap();
		let mut response = Vec::new();
		loop {
			let mut chunk = [0; 1024];
			let n = io.read(&mut chunk).await.unwrap();
			assert!(n > 0, "CONNECT response unexpectedly closed");
			response.extend_from_slice(&chunk[..n]);
			if response.windows(4).any(|window| window == b"\r\n\r\n") {
				break;
			}
		}
		assert!(
			String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"),
			"unexpected CONNECT response: {}",
			String::from_utf8_lossy(&response),
		);
	}

	// The re-entered request's Host is unrelated to the actor. Native ingress
	// must use the original CONNECT routing header retained in SourceContext.
	io.write_all(b"GET / HTTP/1.1\r\nHost: irrelevant.example\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut tunneled = Vec::new();
	tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut tunneled))
		.await
		.expect("timed out waiting for tunneled response")
		.unwrap();
	assert!(
		String::from_utf8_lossy(&tunneled).starts_with("HTTP/1.1 200 OK\r\n"),
		"unexpected tunneled response: {}",
		String::from_utf8_lossy(&tunneled),
	);
	assert_eq!(calls.load(Ordering::Relaxed), 1);
	let actor_requests = actor.received_requests().await.unwrap();
	assert_eq!(
		actor_requests[0].headers.get("x-ate-target-port").unwrap(),
		"9090"
	);
	if let Some(connection) = connection {
		connection.abort();
	}
}

#[tokio::test]
async fn actor_ingress_uses_backend_tunnel_for_connect() {
	let actor = simple_mock().await;
	let actor_address = *actor.address();
	let acceptor = shared_test_ca().server_acceptor(WORKER_SPIFFE_ID);
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let atunnel_address = listener.local_addr().unwrap();
	let atunnel = tokio::spawn(async move {
		let (stream, _) = listener.accept().await.unwrap();
		let mut downstream = acceptor.accept(stream).await.unwrap();
		let mut request = Vec::new();
		loop {
			let mut chunk = [0; 1024];
			let n = downstream.read(&mut chunk).await.unwrap();
			assert!(n > 0, "CONNECT request unexpectedly closed");
			request.extend_from_slice(&chunk[..n]);
			if request.windows(4).any(|window| window == b"\r\n\r\n") {
				break;
			}
		}
		let request = String::from_utf8(request).unwrap();
		assert!(
			request.starts_with("CONNECT application.example:9090 HTTP/1.1\r\n"),
			"unexpected tunnel request: {request:?}"
		);
		assert!(
			request.contains("ate-target-actor: demo/my-actor\r\n"),
			"tunnel request is missing the actor header: {request:?}"
		);
		downstream
			.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
			.await
			.unwrap();
		let mut upstream = TcpStream::connect(actor_address).await.unwrap();
		let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
	});

	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let pod_ip = atunnel_address.ip().to_string();
		move || IngressHandler {
			pod_ip: pod_ip.clone(),
			calls: calls.clone(),
			resumed: true,
			uid: ACTOR_UID,
		}
	})
	.spawn()
	.await;

	let dynamic_backend = Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None);
	let dynamic_name = dynamic_backend.name();
	let backend_tls = shared_test_ca().backend_tls().try_into().unwrap();
	let dynamic = BackendWithPolicies {
		backend: dynamic_backend,
		inline_policies: vec![BackendTrafficPolicy::Tunnel(backend::Tunnel {
			proxy: Arc::new(SimpleBackendReference::Backend(dynamic_name.clone())),
			mode: backend::TunnelMode::Connect,
			policies: vec![BackendTrafficPolicy::BackendTLS(backend_tls)],
		})],
	};
	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.tunnel_protocol = TunnelProtocol::Connect;
	let mut inner = simple_bind();
	inner.key = strng::literal!("bind/wildcard");
	inner.mode = BindMode::Internal;
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(dynamic)
		.with_bind(outer)
		.with_bind(inner)
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	gateway
		.attach_route_policy(json!({
			"substrateIngress": {
				"host": api.address.to_string(),
				"connectTargetPort": atunnel_address.port(),
			}
		}))
		.await;
	let mut io = gateway.serve_tunnel(strng::literal!("outer"));
	let authority = "application.example:9090";
	io.write_all(
		format!(
			"CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nate-target-actor: demo/my-actor\r\n\r\n"
		)
		.as_bytes(),
	)
	.await
	.unwrap();
	let mut response = [0; 128];
	let response_len = io.read(&mut response).await.unwrap();
	assert!(String::from_utf8_lossy(&response[..response_len]).starts_with("HTTP/1.1 200 OK\r\n"));

	io.write_all(b"GET / HTTP/1.1\r\nHost: irrelevant.example\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut response = Vec::new();
	tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut response))
		.await
		.expect("timed out waiting for tunneled response")
		.unwrap();
	assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"));
	assert_eq!(calls.load(Ordering::Relaxed), 1);
	let actor_requests = actor.received_requests().await.unwrap();
	assert_eq!(actor_requests.len(), 1);
	assert_eq!(
		actor_requests[0].headers.get("x-ate-target-port").unwrap(),
		"9090"
	);
	drop(io);
	atunnel.abort();
}

#[derive(Clone)]
struct ScriptedSpiffeIngressHandler {
	calls: Arc<AtomicUsize>,
	responses: Arc<[(String, String)]>,
}

#[async_trait::async_trait]
impl ateapimock::Handler for ScriptedSpiffeIngressHandler {
	async fn resume_actor(
		&mut self,
		_request: &protos::ateapi::ResumeActorRequest,
	) -> Result<ResumeActorResponse, tonic::Status> {
		let call = self.calls.fetch_add(1, Ordering::Relaxed);
		let (pod_ip, worker_spiffe_id) = &self.responses[call.min(self.responses.len() - 1)];
		Ok(ResumeActorResponse {
			actor: Some(Actor {
				metadata: Some(ResourceMetadata {
					uid: ACTOR_UID.to_owned(),
					..Default::default()
				}),
				status: Some(ActorStatus {
					state: ActorState::Running as i32,
					worker_assignment: Some(protos::ateapi::WorkerAssignment {
						worker_pod_ips: vec![pod_ip.clone()],
						worker_spiffe_id: worker_spiffe_id.clone(),
					}),
				}),
			}),
			resumed: false,
		})
	}
}

struct TestCa {
	ca_pem: Vec<u8>,
	issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
	client_cert_pem: Vec<u8>,
	client_key_pem: Vec<u8>,
}

impl TestCa {
	fn new() -> Self {
		let ca_key = rcgen::KeyPair::generate().unwrap();
		let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
		ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		let ca_cert = ca_params.self_signed(&ca_key).unwrap();
		let ca_pem = ca_cert.pem().into_bytes();
		let issuer = rcgen::Issuer::new(ca_params, ca_key);
		let (client_cert_pem, client_key_pem) = sign_spiffe_leaf(
			&issuer,
			"spiffe://cluster.local/ns/ate-system/sa/atenet-router",
			rcgen::ExtendedKeyUsagePurpose::ClientAuth,
		);
		Self {
			ca_pem,
			issuer,
			client_cert_pem,
			client_key_pem,
		}
	}

	fn server_acceptor(&self, uri: &str) -> tokio_rustls::TlsAcceptor {
		let (cert_pem, key_pem) = sign_spiffe_leaf(
			&self.issuer,
			uri,
			rcgen::ExtendedKeyUsagePurpose::ServerAuth,
		);
		mtls_server_acceptor(&self.ca_pem, &cert_pem, &key_pem)
	}

	fn backend_tls(&self) -> agentgateway::http::backendtls::ResolvedBackendTLS {
		agentgateway::http::backendtls::ResolvedBackendTLS {
			cert: Some(self.client_cert_pem.clone()),
			key: Some(self.client_key_pem.clone()),
			root: Some(self.ca_pem.clone()),
			..Default::default()
		}
	}

	fn spiffe_dynamic_backend(&self) -> BackendWithPolicies {
		BackendWithPolicies {
			backend: Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None),
			inline_policies: vec![BackendTrafficPolicy::BackendTLS(
				self.backend_tls().try_into().unwrap(),
			)],
		}
	}

	async fn spawn_tls_forwarder(&self, upstream_addr: SocketAddr, uri: &str) -> SocketAddr {
		let acceptor = self.server_acceptor(uri);
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			while let Ok((stream, _)) = listener.accept().await {
				let acceptor = acceptor.clone();
				tokio::spawn(async move {
					let Ok(mut tls) = acceptor.accept(stream).await else {
						return;
					};
					if let Ok(mut upstream) = TcpStream::connect(upstream_addr).await {
						let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
					}
				});
			}
		});
		addr
	}
}

fn sign_spiffe_leaf(
	issuer: &rcgen::Issuer<'_, rcgen::KeyPair>,
	uri: &str,
	eku: rcgen::ExtendedKeyUsagePurpose,
) -> (Vec<u8>, Vec<u8>) {
	let key = rcgen::KeyPair::generate().unwrap();
	let mut params = rcgen::CertificateParams::default();
	params.is_ca = rcgen::IsCa::NoCa;
	params.extended_key_usages = vec![eku];
	params
		.subject_alt_names
		.push(rcgen::SanType::URI(uri.try_into().unwrap()));
	let cert = params.signed_by(&key, issuer).unwrap();
	(cert.pem().into_bytes(), key.serialize_pem().into_bytes())
}

fn mtls_server_acceptor(
	ca_pem: &[u8],
	server_cert_pem: &[u8],
	server_key_pem: &[u8],
) -> tokio_rustls::TlsAcceptor {
	let mut roots = rustls::RootCertStore::empty();
	roots.add_parsable_certificates(agentgateway::types::agent::parse_cert(ca_pem).unwrap());
	let provider = agentgateway::transport::tls::provider();
	let client_verifier =
		rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
			.build()
			.unwrap();
	let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
		.with_protocol_versions(agentgateway::transport::tls::ALL_TLS_VERSIONS)
		.unwrap()
		.with_client_cert_verifier(client_verifier)
		.with_single_cert(
			agentgateway::types::agent::parse_cert(server_cert_pem).unwrap(),
			agentgateway::types::agent::parse_key(server_key_pem).unwrap(),
		)
		.unwrap();
	tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg))
}

async fn serve_tls_connect(
	acceptor: tokio_rustls::TlsAcceptor,
	stream: tokio::net::TcpStream,
	actor_address: SocketAddr,
	stale: bool,
) {
	let Ok(mut tls) = acceptor.accept(stream).await else {
		return;
	};
	let mut request = Vec::new();
	let mut chunk = [0; 1024];
	let mut ok = false;
	while let Ok(n) = tls.read(&mut chunk).await {
		if n == 0 {
			break;
		}
		request.extend_from_slice(&chunk[..n]);
		if request.windows(4).any(|w| w == b"\r\n\r\n") {
			ok = true;
			break;
		}
	}
	if !ok {
		return;
	}
	if stale {
		let _ = tls
			.write_all(b"HTTP/1.1 421 Misdirected Request\r\nx-ate-assignment-stale: true\r\n\r\n")
			.await;
		return;
	}
	let _ = tls
		.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
		.await;
	if let Ok(mut upstream) = TcpStream::connect(actor_address).await {
		let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
	}
}

async fn spawn_scripted_tls_atunnel_mock(
	actor_address: SocketAddr,
	steps: Vec<(tokio_rustls::TlsAcceptor, bool)>,
) -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	let accepted = Arc::new(AtomicUsize::new(0));
	let task_accepted = accepted.clone();
	let task = tokio::spawn(async move {
		for (acceptor, stale) in steps {
			let Ok((stream, _)) = listener.accept().await else {
				break;
			};
			task_accepted.fetch_add(1, Ordering::Relaxed);
			tokio::spawn(serve_tls_connect(acceptor, stream, actor_address, stale));
		}
	});
	(addr, accepted, task)
}

async fn spiffe_tunnel_ingress_gateway(
	api_address: SocketAddr,
	atunnel_port: u16,
	backend_tls: agentgateway::http::backendtls::ResolvedBackendTLS,
	cache_ttl: Option<&str>,
) -> TestBind {
	let backend_tls = backend_tls.try_into().unwrap();
	let dynamic_backend = Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None);
	let dynamic_name = dynamic_backend.name();
	let dynamic = BackendWithPolicies {
		backend: dynamic_backend,
		inline_policies: vec![BackendTrafficPolicy::Tunnel(backend::Tunnel {
			proxy: Arc::new(SimpleBackendReference::Backend(dynamic_name)),
			mode: backend::TunnelMode::Connect,
			policies: vec![BackendTrafficPolicy::BackendTLS(backend_tls)],
		})],
	};

	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(dynamic)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::literal!("/dynamic")));
	let mut policy = json!({
		"host": api_address.to_string(),
		"connectTargetPort": atunnel_port,
	});
	if let Some(ttl) = cache_ttl {
		policy["cacheTtl"] = json!(ttl);
	}
	gateway
		.attach_route_policy(json!({ "substrateIngress": policy }))
		.await;
	gateway
}

#[tokio::test]
async fn actor_ingress_verifies_worker_spiffe_san_over_backend_tunnel() {
	let actor = simple_mock().await;
	let actor_address = *actor.address();
	let ca = TestCa::new();

	let worker_pod_id = "spiffe://cluster.local/ns/ate-system/pod/worker-1";
	let attacker_id = "spiffe://cluster.local/ns/default/sa/attacker";

	for (
		name,
		presented_id,
		expected_id,
		insecure,
		insecure_host,
		static_sans,
		want_status,
		want_zero_dials,
	) in [
		(
			"matching ns/sa SPIFFE ID succeeds without insecureHost",
			WORKER_SPIFFE_ID,
			WORKER_SPIFFE_ID,
			false,
			false,
			None,
			StatusCode::OK,
			false,
		),
		(
			"matching pod-scoped SPIFFE ID succeeds",
			worker_pod_id,
			worker_pod_id,
			false,
			false,
			None,
			StatusCode::OK,
			false,
		),
		(
			"wrong SPIFFE ID signed by same CA is rejected",
			attacker_id,
			WORKER_SPIFFE_ID,
			false,
			false,
			None,
			StatusCode::SERVICE_UNAVAILABLE,
			false,
		),
		(
			"insecureHost on base backendTLS still rejects wrong SPIFFE ID",
			attacker_id,
			WORKER_SPIFFE_ID,
			false,
			true,
			None,
			StatusCode::SERVICE_UNAVAILABLE,
			false,
		),
		(
			"insecureHost on base backendTLS still accepts matching SPIFFE ID",
			WORKER_SPIFFE_ID,
			WORKER_SPIFFE_ID,
			false,
			true,
			None,
			StatusCode::OK,
			false,
		),
		(
			"static subjectAltNames allowlist rejecting worker SPIFFE ID fails before dialing",
			WORKER_SPIFFE_ID,
			WORKER_SPIFFE_ID,
			false,
			false,
			Some(vec![worker_pod_id.to_owned()]),
			StatusCode::SERVICE_UNAVAILABLE,
			true,
		),
		(
			"empty static subjectAltNames allowlist fails closed before dialing",
			WORKER_SPIFFE_ID,
			WORKER_SPIFFE_ID,
			false,
			false,
			Some(vec![]),
			StatusCode::SERVICE_UNAVAILABLE,
			true,
		),
		(
			"multi-SAN static subjectAltNames still narrows to expected worker SPIFFE ID",
			worker_pod_id,
			WORKER_SPIFFE_ID,
			false,
			false,
			Some(vec![WORKER_SPIFFE_ID.to_owned(), worker_pod_id.to_owned()]),
			StatusCode::SERVICE_UNAVAILABLE,
			false,
		),
		(
			"insecure backendTLS fails closed before dialing",
			WORKER_SPIFFE_ID,
			WORKER_SPIFFE_ID,
			true,
			false,
			None,
			StatusCode::SERVICE_UNAVAILABLE,
			true,
		),
	] {
		let (atunnel_addr, connections, atunnel_task) = spawn_scripted_tls_atunnel_mock(
			actor_address,
			vec![(ca.server_acceptor(presented_id), false)],
		)
		.await;

		let api = ateapimock::AteApiMock::new({
			let responses: Arc<[(String, String)]> =
				Arc::from([(atunnel_addr.ip().to_string(), expected_id.to_owned())]);
			let calls = Arc::new(AtomicUsize::new(0));
			move || ScriptedSpiffeIngressHandler {
				calls: calls.clone(),
				responses: responses.clone(),
			}
		})
		.spawn()
		.await;

		let mut backend_tls = ca.backend_tls();
		backend_tls.insecure = insecure;
		backend_tls.insecure_host = insecure_host;
		backend_tls.subject_alt_names = static_sans;

		let gateway =
			spiffe_tunnel_ingress_gateway(api.address, atunnel_addr.port(), backend_tls, None).await;

		let response = send_request_headers(
			gateway.serve_http("bind".into()),
			Method::GET,
			"http://application.example/",
			&[("ate-target-actor", "demo/my-actor")],
		)
		.await;
		assert_eq!(response.status(), want_status, "case: {name}");
		if want_zero_dials {
			assert_eq!(
				connections.load(Ordering::Relaxed),
				0,
				"case {name} must fail before dialing atunnel"
			);
		}
		atunnel_task.abort();
	}

	// SPIFFE-sourced backendTLS rejects per-connection expected SANs before dialing.
	let (atunnel_addr, connections, atunnel_task) = spawn_scripted_tls_atunnel_mock(
		actor_address,
		vec![(ca.server_acceptor(WORKER_SPIFFE_ID), false)],
	)
	.await;
	let api = ateapimock::AteApiMock::new({
		let responses: Arc<[(String, String)]> =
			Arc::from([(atunnel_addr.ip().to_string(), WORKER_SPIFFE_ID.to_owned())]);
		let calls = Arc::new(AtomicUsize::new(0));
		move || ScriptedSpiffeIngressHandler {
			calls: calls.clone(),
			responses: responses.clone(),
		}
	})
	.spawn()
	.await;
	let gateway = spiffe_tunnel_ingress_gateway(
		api.address,
		atunnel_addr.port(),
		agentgateway::http::backendtls::ResolvedBackendTLS {
			spiffe: true,
			..Default::default()
		},
		None,
	)
	.await;
	let response = send_request_headers(
		gateway.serve_http("bind".into()),
		Method::GET,
		"http://application.example/",
		&[("ate-target-actor", "demo/my-actor")],
	)
	.await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(
		connections.load(Ordering::Relaxed),
		0,
		"SPIFFE backendTLS with expected SANs must fail before dialing atunnel"
	);
	atunnel_task.abort();
}

#[tokio::test]
async fn actor_ingress_stale_assignment_retry_verifies_new_worker_spiffe_san() {
	let actor = simple_mock().await;
	let ca = TestCa::new();
	let worker1_id = "spiffe://cluster.local/ns/ns-a/sa/worker-1";
	let worker2_id = "spiffe://cluster.local/ns/ns-b/sa/worker-2";

	// Connection 1 serves cert1 with 421, and connection 2 serves cert2 with 200 on the same IP:port.
	let (atunnel_addr, _accepted, atunnel_task) = spawn_scripted_tls_atunnel_mock(
		*actor.address(),
		vec![
			(ca.server_acceptor(worker1_id), true),
			(ca.server_acceptor(worker2_id), false),
		],
	)
	.await;

	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let ip = atunnel_addr.ip().to_string();
		let responses: Arc<[(String, String)]> = Arc::from([
			(ip.clone(), worker1_id.to_owned()),
			(ip, worker2_id.to_owned()),
		]);
		move || ScriptedSpiffeIngressHandler {
			calls: calls.clone(),
			responses: responses.clone(),
		}
	})
	.spawn()
	.await;

	let gateway =
		spiffe_tunnel_ingress_gateway(api.address, atunnel_addr.port(), ca.backend_tls(), None).await;

	let response = send_request_headers(
		gateway.serve_http("bind".into()),
		Method::GET,
		"http://application.example/",
		&[("ate-target-actor", "demo/my-actor")],
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::Relaxed), 2);
	atunnel_task.abort();
}

#[tokio::test]
async fn actor_ingress_does_not_reuse_pooled_connection_across_worker_spiffe_ids() {
	let actor = simple_mock().await;
	let ca = TestCa::new();
	let worker1_id = "spiffe://cluster.local/ns/ns-a/sa/worker-1";
	let worker2_id = "spiffe://cluster.local/ns/ns-b/sa/worker-2";
	let acceptor1 = ca.server_acceptor(worker1_id);
	let acceptor2 = ca.server_acceptor(worker2_id);

	// Connection 1 succeeds with cert1 and enters the idle pool. Connection 2 serves cert1 again
	// when ResumeActor switches to worker2_id and must be rejected; connection 3 serves cert2.
	let (atunnel_addr, accepted, atunnel_task) = spawn_scripted_tls_atunnel_mock(
		*actor.address(),
		vec![
			(acceptor1.clone(), false),
			(acceptor1, false),
			(acceptor2, false),
		],
	)
	.await;

	let calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let calls = calls.clone();
		let ip = atunnel_addr.ip().to_string();
		let responses: Arc<[(String, String)]> = Arc::from([
			(ip.clone(), worker1_id.to_owned()),
			(ip, worker2_id.to_owned()),
		]);
		move || ScriptedSpiffeIngressHandler {
			calls: calls.clone(),
			responses: responses.clone(),
		}
	})
	.spawn()
	.await;

	let gateway = spiffe_tunnel_ingress_gateway(
		api.address,
		atunnel_addr.port(),
		ca.backend_tls(),
		Some("0s"),
	)
	.await;

	let client = gateway.serve_http("bind".into());
	for (want_status, want_accepted) in [
		(StatusCode::OK, 1),
		(StatusCode::SERVICE_UNAVAILABLE, 2),
		(StatusCode::OK, 3),
	] {
		let resp = send_request_headers(
			client.clone(),
			Method::GET,
			"http://application.example/",
			&[("ate-target-actor", "demo/my-actor")],
		)
		.await;
		assert_eq!(resp.status(), want_status);
		assert_eq!(accepted.load(Ordering::Relaxed), want_accepted);
	}
	atunnel_task.abort();
}

#[tokio::test]
async fn actor_ingress_rejects_missing_backend_tls() {
	for use_tunnel in [false, true] {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let accepted = Arc::new(AtomicUsize::new(0));
		let task_accepted = accepted.clone();
		let server_task = tokio::spawn(async move {
			while listener.accept().await.is_ok() {
				task_accepted.fetch_add(1, Ordering::Relaxed);
			}
		});

		let api = ateapimock::AteApiMock::new({
			let responses: Arc<[(String, String)]> =
				Arc::from([(addr.ip().to_string(), WORKER_SPIFFE_ID.to_owned())]);
			let calls = Arc::new(AtomicUsize::new(0));
			move || ScriptedSpiffeIngressHandler {
				calls: calls.clone(),
				responses: responses.clone(),
			}
		})
		.spawn()
		.await;

		let dynamic_backend = Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None);
		let dynamic_name = dynamic_backend.name();
		let dynamic = if use_tunnel {
			BackendWithPolicies {
				backend: dynamic_backend,
				inline_policies: vec![BackendTrafficPolicy::Tunnel(backend::Tunnel {
					proxy: Arc::new(SimpleBackendReference::Backend(dynamic_name)),
					mode: backend::TunnelMode::Connect,
					policies: vec![],
				})],
			}
		} else {
			dynamic_backend.into()
		};

		let mut gateway = setup_proxy_test("{}")
			.unwrap()
			.with_raw_backend(dynamic)
			.with_bind(simple_bind())
			.with_route(basic_named_route(strng::literal!("/dynamic")));
		gateway
			.attach_route_policy(json!({
				"substrateIngress": {
					"host": api.address.to_string(),
					"connectTargetPort": addr.port(),
				}
			}))
			.await;

		let response = send_request_headers(
			gateway.serve_http("bind".into()),
			Method::GET,
			"http://application.example/",
			&[("ate-target-actor", "demo/my-actor")],
		)
		.await;
		assert_eq!(
			response.status(),
			StatusCode::SERVICE_UNAVAILABLE,
			"use_tunnel={use_tunnel} without backendTLS must fail closed"
		);
		assert_eq!(
			accepted.load(Ordering::Relaxed),
			0,
			"use_tunnel={use_tunnel} without backendTLS must fail before dialing"
		);
		server_task.abort();
	}
}

fn actor_certificate(uri: &str) -> String {
	let mut params = rcgen::CertificateParams::default();
	params
		.subject_alt_names
		.push(rcgen::SanType::URI(uri.try_into().unwrap()));
	params
		.self_signed(&rcgen::KeyPair::generate().unwrap())
		.unwrap()
		.pem()
}

async fn substrate_egress_connect_status(
	handler: EgressHandler,
	certificate_uri: &str,
	payload: &[u8],
) -> StatusCode {
	let api = ateapimock::AteApiMock::new(move || handler.clone())
		.spawn()
		.await;
	substrate_egress_connect_status_at(api.address, certificate_uri, payload).await
}

async fn substrate_egress_connect_status_at(
	api_address: std::net::SocketAddr,
	certificate_uri: &str,
	payload: &[u8],
) -> StatusCode {
	let upstream = simple_mock().await;

	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15012".parse().unwrap();
	let mut inner = simple_bind();
	inner.address = "0.0.0.0:18080".parse().unwrap();
	inner.mode = BindMode::Internal;
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_backend(*upstream.address())
		.with_bind(outer)
		.with_bind(inner)
		.with_route(basic_route(*upstream.address()))
		.with_connect_mode_on_port(agentgateway::types::frontend::ConnectMode::Tunnel, 15012);
	gateway
		.attach_frontend_policy(json!({
			"substrateEgressActorResolution": {
				"host": api_address.to_string(),
			}
		}))
		.await;

	let mut io = gateway.serve_tunnel_with_tls_info(
		strng::literal!("outer"),
		Some(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(actor_certificate(certificate_uri).into()),
				..Default::default()
			}),
			..Default::default()
		}),
	);
	io.write_all(b"CONNECT 127.0.0.2:18080 HTTP/1.1\r\nHost: 127.0.0.2:18080\r\n\r\n")
		.await
		.unwrap();
	let mut response = Vec::new();
	loop {
		let mut chunk = [0; 1024];
		let n = io.read(&mut chunk).await.unwrap();
		assert!(n > 0, "CONNECT response unexpectedly closed");
		response.extend_from_slice(&chunk[..n]);
		if response.windows(4).any(|window| window == b"\r\n\r\n") {
			break;
		}
	}
	let response = String::from_utf8(response).unwrap();
	if response.starts_with("HTTP/1.1 200 OK\r\n") {
		io.write_all(payload).await.unwrap();
		StatusCode::OK
	} else if response.starts_with("HTTP/1.1 403 Forbidden\r\n") {
		StatusCode::FORBIDDEN
	} else if response.starts_with("HTTP/1.1 503 Service Unavailable\r\n") {
		StatusCode::SERVICE_UNAVAILABLE
	} else {
		panic!("unexpected CONNECT response: {response}")
	}
}

#[tokio::test]
async fn substrate_egress_actor_resolution_refreshes_on_long_lived_tunnel() {
	#[derive(Clone)]
	struct CountingHandler {
		calls: Arc<AtomicUsize>,
	}

	#[async_trait::async_trait]
	impl ateapimock::Handler for CountingHandler {
		async fn get_actor(
			&mut self,
			_request: &protos::ateapi::GetActorRequest,
		) -> Result<Actor, tonic::Status> {
			self.calls.fetch_add(1, Ordering::Relaxed);
			Ok(Actor {
				metadata: Some(ResourceMetadata {
					uid: "uid-1".to_owned(),
					..Default::default()
				}),
				status: Some(ActorStatus {
					state: ActorState::Running as i32,
					worker_assignment: None,
				}),
			})
		}
	}

	let first_calls = Arc::new(AtomicUsize::new(0));
	let first_api = ateapimock::AteApiMock::new({
		let calls = first_calls.clone();
		move || CountingHandler {
			calls: calls.clone(),
		}
	})
	.spawn()
	.await;
	let second_calls = Arc::new(AtomicUsize::new(0));
	let second_api = ateapimock::AteApiMock::new({
		let calls = second_calls.clone();
		move || CountingHandler {
			calls: calls.clone(),
		}
	})
	.spawn()
	.await;

	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15012".parse().unwrap();
	let mut inner = simple_bind();
	inner.address = "0.0.0.0:18080".parse().unwrap();
	inner.mode = BindMode::Internal;
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_bind(outer)
		.with_bind(inner)
		.with_connect_mode_on_port(agentgateway::types::frontend::ConnectMode::Tunnel, 15012);
	gateway
		.attach_frontend_policy(json!({
			"substrateEgressActorResolution": {
				"host": first_api.address.to_string(),
			}
		}))
		.await;

	let io = gateway.serve_tunnel_with_tls_info(
		strng::literal!("outer"),
		Some(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(
					actor_certificate("spiffe://substrate-actor.local/worker-for-actor/demo/my-actor").into(),
				),
				..Default::default()
			}),
			..Default::default()
		}),
	);
	let (mut sender, connection) =
		hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
			.handshake(hyper_util::rt::TokioIo::new(io))
			.await
			.unwrap();
	let connection = tokio::spawn(connection);

	let connect = || {
		::http::Request::builder()
			.method(Method::CONNECT)
			.uri("127.0.0.2:18080")
			.body(Body::empty())
			.unwrap()
	};
	assert_eq!(
		sender.send_request(connect()).await.unwrap().status(),
		StatusCode::OK
	);
	assert_eq!(first_calls.load(Ordering::Relaxed), 1);

	gateway
		.pi
		.stores
		.binds
		.write()
		.remove_policy(strng::literal!("pol/1"));
	gateway
		.attach_frontend_policy(json!({
			"substrateEgressActorResolution": {
				"host": second_api.address.to_string(),
			}
		}))
		.await;

	assert_eq!(
		sender.send_request(connect()).await.unwrap().status(),
		StatusCode::OK
	);
	assert_eq!(first_calls.load(Ordering::Relaxed), 1);
	assert_eq!(second_calls.load(Ordering::Relaxed), 1);
	connection.abort();
}

async fn open_actor_egress_tunnel(gateway: &TestBind, port: u16) -> tokio::io::DuplexStream {
	match open_actor_egress_tunnel_protocol(gateway, port, false).await {
		tokio_util::either::Either::Left(io) => io,
		tokio_util::either::Either::Right(_) => unreachable!(),
	}
}

async fn open_actor_egress_tunnel_protocol(
	gateway: &TestBind,
	port: u16,
	http2: bool,
) -> tokio_util::either::Either<tokio::io::DuplexStream, TokioIo<hyper::upgrade::Upgraded>> {
	open_named_actor_egress_tunnel(gateway, port, http2, "my-actor").await
}

async fn open_named_actor_egress_tunnel(
	gateway: &TestBind,
	port: u16,
	http2: bool,
	actor: &str,
) -> tokio_util::either::Either<tokio::io::DuplexStream, TokioIo<hyper::upgrade::Upgraded>> {
	open_actor_egress_tunnel_to(gateway, &format!("127.0.0.2:{port}"), http2, actor).await
}

fn actor_egress_connection(gateway: &TestBind, actor: &str) -> tokio::io::DuplexStream {
	gateway.serve_tunnel_with_tls_info(
		strng::literal!("outer"),
		Some(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(
					actor_certificate(&format!(
						"spiffe://substrate-actor.local/worker-for-actor/demo/{actor}"
					))
					.into(),
				),
				..Default::default()
			}),
			..Default::default()
		}),
	)
}

async fn open_actor_egress_tunnel_to(
	gateway: &TestBind,
	authority: &str,
	http2: bool,
	actor: &str,
) -> tokio_util::either::Either<tokio::io::DuplexStream, TokioIo<hyper::upgrade::Upgraded>> {
	let mut io = actor_egress_connection(gateway, actor);
	if http2 {
		let (mut sender, connection) =
			hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
				.handshake(TokioIo::new(io))
				.await
				.unwrap();
		tokio::spawn(connection);
		let mut response = sender
			.send_request(
				::http::Request::builder()
					.method(Method::CONNECT)
					.uri(authority)
					.body(Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		return tokio_util::either::Either::Right(TokioIo::new(
			hyper::upgrade::on(&mut response).await.unwrap(),
		));
	}
	io.write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes())
		.await
		.unwrap();
	let mut response = Vec::new();
	while !response.ends_with(b"\r\n\r\n") {
		response.push(io.read_u8().await.unwrap());
	}
	assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"));
	tokio_util::either::Either::Left(io)
}

#[rstest::rstest]
#[case(tonic::Code::Unavailable, StatusCode::SERVICE_UNAVAILABLE)]
#[case(tonic::Code::NotFound, StatusCode::FORBIDDEN)]
#[tokio::test]
async fn substrate_egress_rejects_hostname_connect_on_policy_error(
	#[case] code: tonic::Code,
	#[case] expected: StatusCode,
) {
	let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = upstream.local_addr().unwrap();
	let (gateway, _api) = substrate_tls_gateway(
		Err(tonic::Status::new(code, "egress policy lookup failed")),
		ActorState::Running,
		address,
		None,
	)
	.await;
	let authority = format!("localhost:{}", address.port());
	let request = ::http::Request::builder()
		.method(Method::CONNECT)
		.uri(&authority)
		.header(header::HOST, &authority)
		.body(Body::empty())
		.unwrap();
	let (status, _, _) = actor_exchange(actor_egress_connection(&gateway, "my-actor"), request).await;
	assert_eq!(status, expected);
	assert!(
		tokio::time::timeout(Duration::from_millis(50), upstream.accept())
			.await
			.is_err(),
		"denied CONNECT dialed the TCP backend"
	);
}

#[tokio::test]
async fn substrate_egress_relays_dns_correlated_tcp_without_client_bytes() {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let port = address.port();
	let upstream = tokio::spawn(async move {
		let (mut stream, _) = listener.accept().await.unwrap();
		stream.write_all(b"ready\n").await.unwrap();
	});
	let policy = EgressPolicy {
		rules: vec![
			protos::ateapi::EgressRule {
				tcp: Some(protos::ateapi::TcpRule {
					hostnames: vec!["localhost".to_owned()],
					ports: Some(protos::ateapi::Ports {
						numbers: vec![i32::from(port)],
						..Default::default()
					}),
				}),
				..Default::default()
			},
			protos::ateapi::EgressRule {
				https: Some(protos::ateapi::HttpsRule {
					hostnames: vec!["*".to_owned()],
					ports: Some(protos::ateapi::Ports {
						all: Some(protos::ateapi::AllPorts {}),
						numbers: vec![],
					}),
					..Default::default()
				}),
				..Default::default()
			},
		],
		..Default::default()
	};
	let (mut gateway, _api) =
		substrate_tls_gateway(Ok(policy), ActorState::Running, address, None).await;
	gateway
		.attach_frontend_policy_with_port(
			json!({
				"networkAuthorization": { "rules": ["destination.hostname == 'localhost'"] }
			}),
			Some(port),
		)
		.await;
	let authority = format!("localhost:{port}");
	let mut io = match open_actor_egress_tunnel_to(&gateway, &authority, false, "my-actor").await {
		tokio_util::either::Either::Left(io) => io,
		tokio_util::either::Either::Right(_) => unreachable!(),
	};
	let mut banner = [0; 6];
	tokio::time::timeout(Duration::from_secs(3), io.read_exact(&mut banner))
		.await
		.unwrap()
		.unwrap();
	assert_eq!(&banner, b"ready\n");
	upstream.await.unwrap();
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case(false, false, false, None)]
#[case(false, true, false, None)]
#[case(false, true, false, Some("0s"))]
#[case(true, false, false, None)]
#[case(true, true, false, None)]
#[case(false, true, true, None)]
#[tokio::test]
async fn substrate_egress_replaces_only_requested_credentials(
	#[case] https: bool,
	#[case] placeholder: bool,
	#[case] actor_jwt: bool,
	#[case] cache_ttl: Option<&str>,
	#[values(ActorState::Running, ActorState::Resuming)] state: ActorState,
	#[values(false, true)] outer_http2: bool,
) {
	let delayed_actor_jwt = actor_jwt && state == ActorState::Running;
	let jwt_expiration_seconds = if delayed_actor_jwt { 3 } else { 600 };
	let (upstream, backend_tls) = if https {
		let (upstream, certs) = tls_mock().await;
		let tls: agentgateway::http::backendtls::BackendTLS =
			agentgateway::http::backendtls::ResolvedBackendTLS {
				root: Some(certs.root_cert.pem().into_bytes()),
				hostname: Some("localhost".to_owned()),
				..Default::default()
			}
			.try_into()
			.unwrap();
		(upstream, vec![BackendTrafficPolicy::BackendTLS(tls)])
	} else {
		(simple_mock().await, vec![])
	};
	let port = upstream.address().port();
	let effects = Some(protos::ateapi::HttpRuleEffects {
		replace_headers: vec![protos::ateapi::CredentialHeader {
			header: "authorization".to_owned(),
			prefix: "Bearer ".to_owned(),
			credential_uri: if actor_jwt {
				String::new()
			} else {
				"ate-secret://kubernetes.io/default/upstream-token".to_owned()
			},
			actor_jwt: actor_jwt.then_some(protos::ateapi::ActorJwtSource {
				audiences: vec!["https://api.example.com".to_owned()],
				expiration_seconds: jwt_expiration_seconds,
			}),
			token_exchange: None,
		}],
	});
	let ports = Some(protos::ateapi::Ports {
		all: None,
		numbers: vec![i32::from(port)],
	});
	let rule = if https {
		protos::ateapi::EgressRule {
			https: Some(protos::ateapi::HttpsRule {
				hostnames: vec!["localhost".to_owned()],
				ports,
				effects,
				tls_effects: None,
			}),
			..Default::default()
		}
	} else {
		protos::ateapi::EgressRule {
			http: Some(protos::ateapi::HttpRule {
				hostnames: vec!["localhost".to_owned()],
				ports,
				effects,
			}),
			..Default::default()
		}
	};
	// A less specific rule has an unavailable provider. Only the winner may apply effects.
	let mut fallback = rule.clone();
	let fallback_effects = Some(protos::ateapi::HttpRuleEffects {
		replace_headers: vec![protos::ateapi::CredentialHeader {
			header: "authorization".to_owned(),
			credential_uri: "ate-secret://unconfigured/default/token".to_owned(),
			..Default::default()
		}],
	});
	let any_port = Some(protos::ateapi::Ports {
		all: Some(protos::ateapi::AllPorts {}),
		numbers: vec![],
	});
	if let Some(http) = fallback.http.as_mut() {
		http.ports = any_port.clone();
		http.effects = fallback_effects.clone();
	}
	if let Some(https) = fallback.https.as_mut() {
		https.ports = any_port;
		https.effects = fallback_effects;
	}
	let policy = EgressPolicy {
		rules: vec![fallback, rule],
		..Default::default()
	};
	let mint_calls = Arc::new(AtomicUsize::new(0));
	let api = ateapimock::AteApiMock::new({
		let mint_calls = mint_calls.clone();
		move || CredentialEgressHandler {
			policy: Ok(policy.clone()),
			state,
			mint_calls: actor_jwt.then(|| mint_calls.clone()),
			mint_delay: if delayed_actor_jwt {
				Duration::from_millis(1500)
			} else {
				Duration::ZERO
			},
			jwt_expiration_seconds,
		}
	})
	.spawn()
	.await;
	let credential_calls = Arc::new(AtomicUsize::new(0));
	let credential_provider = credprovidermock::CredentialProviderMock::new({
		let credential_calls = credential_calls.clone();
		move || CredentialHandler {
			calls: credential_calls.clone(),
		}
	})
	.spawn()
	.await;

	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15013".parse().unwrap();
	let inner = BindSnapshot::new(
		Bind {
			key: BIND_KEY,
			address: std::net::SocketAddr::from(([0, 0, 0, 0], port)),
			protocol: if https {
				BindProtocol::tls
			} else {
				BindProtocol::http
			},
			tunnel_protocol: Default::default(),
			mode: BindMode::Internal,
		},
		ListenerSet::from_list([Listener {
			key: LISTENER_KEY,
			name: Default::default(),
			hostname: Default::default(),
			protocol: if https {
				ListenerProtocol::HTTPS(crate::tests::tls::test_server_tls_config())
			} else {
				ListenerProtocol::HTTP
			},
			..Default::default()
		}]),
	);
	let mut gateway = crate::tests::dfp::setup_dfp_bind()
		.with_raw_backend(BackendWithPolicies {
			backend: Backend::Dynamic(
				ResourceName::new("dynamic".into(), "".into()),
				Some(Arc::new(
					agentgateway::cel::Expression::new_strict(
						r#"destination.address + ":" + string(destination.port)"#,
					)
					.unwrap(),
				)),
			),
			inline_policies: backend_tls,
		})
		.with_bind(outer)
		.with_bind(inner)
		.with_connect_mode_on_port(agentgateway::types::frontend::ConnectMode::Tunnel, 15013);
	gateway
		.attach_frontend_policy(json!({
			"substrateEgressActorResolution": { "host": api.address.to_string() },
			"accessLog": {
				"add": {
					"substrate.connect.authority": "destination.address + \":\" + string(destination.port)"
				}
			}
		}))
		.await;
	let mut credential_provider_config = json!({
		"uriAuthority": "kubernetes.io",
		"target": { "host": credential_provider.address.to_string() }
	});
	if let Some(ttl) = cache_ttl {
		credential_provider_config["cacheTtl"] = json!(ttl);
	}
	gateway
		.attach_route_policy(json!({
			"substrateEgress": {
				"host": api.address.to_string(),
				"credentialProviders": [credential_provider_config]
			}
		}))
		.await;

	let io = open_actor_egress_tunnel_protocol(&gateway, port, outer_http2).await;

	let path = format!("/substrate-egress-credentials-{https}-{placeholder}-{port}-{outer_http2}");
	let authorization = if placeholder {
		"AuThOrIzAtIoN: Bearer actor-supplied\r\n"
	} else {
		""
	};
	// The request's port must neither select a rule nor change the dynamic dial target.
	// Deliberately use the opposite URI scheme to exercise transport-based matching.
	let scheme = if https { "http" } else { "https" };
	let request = format!(
		"GET {scheme}://localhost:1{path} HTTP/1.1\r\nHost: localhost:1\r\n{authorization}Connection: close\r\n\r\n"
	);
	async fn exchange(mut io: impl AsyncRead + AsyncWrite + Unpin, request: &str) {
		io.write_all(request.as_bytes()).await.unwrap();
		let mut response = Vec::new();
		tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut response))
			.await
			.expect("timed out waiting for tunneled response")
			.unwrap();
		assert!(
			String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"),
			"{}",
			String::from_utf8_lossy(&response)
		);
	}
	if https {
		let tls: agentgateway::http::backendtls::BackendTLS =
			agentgateway::http::backendtls::ResolvedBackendTLS {
				root: Some(include_bytes!("../../../../examples/mcp-tls/certs/ca-cert.pem").to_vec()),
				insecure_host: true,
				alpn: Some(vec!["http/1.1".to_owned()]),
				..Default::default()
			}
			.try_into()
			.unwrap();
		let io = tokio_rustls::TlsConnector::from(tls.base_config().config)
			.connect(
				rustls_pki_types::ServerName::try_from("localhost").unwrap(),
				io,
			)
			.await
			.unwrap();
		exchange(io, &request).await;
	} else {
		exchange(io, &request).await;
	}

	assert_eq!(
		credential_calls.load(Ordering::Relaxed),
		usize::from(placeholder && !actor_jwt)
	);
	assert_eq!(
		mint_calls.load(Ordering::Relaxed),
		usize::from(placeholder && actor_jwt)
	);
	if delayed_actor_jwt {
		tokio::time::sleep(Duration::from_millis(700)).await;
		let io = open_actor_egress_tunnel_protocol(&gateway, port, outer_http2).await;
		exchange(io, &request).await;
		assert_eq!(mint_calls.load(Ordering::Relaxed), 2);
	}
	// A second request reuses the cached credential unless the provider's TTL is zero.
	let repeated = placeholder && !actor_jwt && !https;
	if repeated {
		let io = open_actor_egress_tunnel_protocol(&gateway, port, outer_http2).await;
		exchange(io, &request).await;
		assert_eq!(
			credential_calls.load(Ordering::Relaxed),
			1 + usize::from(cache_ttl == Some("0s"))
		);
	}
	let upstream_requests = upstream.received_requests().await.unwrap();
	assert_eq!(
		upstream_requests.len(),
		if delayed_actor_jwt || repeated { 2 } else { 1 }
	);
	assert_eq!(
		upstream_requests[0]
			.headers
			.get("authorization")
			.map(|v| v.to_str().unwrap()),
		placeholder.then_some(if actor_jwt {
			"Bearer minted-actor-jwt"
		} else {
			"Bearer injected-token"
		})
	);
	if actor_jwt {
		return;
	}
	let log = find_request_log(&path).await;
	assert_eq!(log["ate.actor.uid"].as_str(), Some("uid-1"), "{log:#?}");
	assert_eq!(log["ate.actor.name"].as_str(), Some("my-actor"), "{log:#?}");
	assert_eq!(log["ate.atespace"].as_str(), Some("demo"), "{log:#?}");
	assert_eq!(
		log["substrate.connect.authority"].as_str(),
		Some(format!("127.0.0.2:{port}").as_str()),
		"{log:#?}"
	);
	assert_eq!(log["http.status"].as_u64(), Some(200), "{log:#?}");
}

// Provide both TLS paths for the same name. The policy must choose between them,
// even when the HTTPS listener is a more specific static listener match.
async fn substrate_tls_gateway(
	policy: Result<EgressPolicy, tonic::Status>,
	state: ActorState,
	upstream: std::net::SocketAddr,
	root: Option<Vec<u8>>,
) -> (TestBind, agentgateway::test_helpers::MockInstance) {
	let api = ateapimock::AteApiMock::new(move || CredentialEgressHandler {
		policy: policy.clone(),
		state,
		mint_calls: None,
		mint_delay: Duration::ZERO,
		jwt_expiration_seconds: 600,
	})
	.spawn()
	.await;
	let gateway = substrate_tls_gateway_for_api(api.address, upstream, root, vec![]).await;
	(gateway, api)
}

async fn substrate_tls_gateway_for_api(
	api: SocketAddr,
	upstream: SocketAddr,
	root: Option<Vec<u8>>,
	credential_providers: Vec<Value>,
) -> TestBind {
	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15013".parse().unwrap();
	outer.mode = BindMode::Internal;
	let tls_listener = strng::literal!("passthrough");
	let tcp_listener = strng::literal!("tcp");
	let inner = BindSnapshot::new(
		Bind {
			key: BIND_KEY,
			address: std::net::SocketAddr::from(([0, 0, 0, 0], upstream.port())),
			protocol: BindProtocol::auto,
			tunnel_protocol: Default::default(),
			mode: BindMode::Internal,
		},
		ListenerSet::from_list([
			Listener {
				key: LISTENER_KEY,
				name: Default::default(),
				hostname: "localhost".into(),
				protocol: ListenerProtocol::HTTPS(crate::tests::tls::test_server_tls_config()),
				..Default::default()
			},
			Listener {
				key: tls_listener.clone(),
				name: Default::default(),
				hostname: Default::default(),
				protocol: ListenerProtocol::TLS(None),
				..Default::default()
			},
			Listener {
				key: tcp_listener.clone(),
				name: Default::default(),
				hostname: Default::default(),
				protocol: ListenerProtocol::TCP,
				..Default::default()
			},
		]),
	);
	let backend_tls = root
		.map(|root| {
			let tls = agentgateway::http::backendtls::ResolvedBackendTLS {
				root: Some(root),
				hostname: Some("localhost".to_owned()),
				..Default::default()
			}
			.try_into()
			.unwrap();
			BackendTrafficPolicy::BackendTLS(tls)
		})
		.into_iter()
		.collect();
	let mut tls_route = basic_named_tcp_route("/passthrough".into());
	tls_route.key = "tls-route".into();
	let mut tcp_route = basic_named_tcp_route("/dynamic".into());
	tcp_route.key = "tcp-route".into();
	let mut gateway = setup_proxy_test("{}")
		.unwrap()
		.with_raw_backend(BackendWithPolicies {
			backend: Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None),
			inline_policies: backend_tls,
		})
		.with_raw_backend(BackendWithPolicies {
			backend: Backend::Dynamic(ResourceName::new("passthrough".into(), "".into()), None),
			inline_policies: vec![],
		})
		.with_backend(upstream)
		.with_bind(outer)
		.with_bind(inner)
		.with_route(basic_named_route("/dynamic".into()))
		.with_tcp_route_for_listener(tls_listener, tls_route)
		.with_tcp_route_for_listener(tcp_listener, tcp_route)
		.with_connect_mode_on_port(agentgateway::types::frontend::ConnectMode::Tunnel, 15013);
	gateway
		.attach_frontend_policy(json!({
				"substrateEgressActorResolution": { "host": api.to_string() },
				"tls": { "handshakeTimeout": "1s" }
		}))
		.await;
	gateway
		.attach_route_policy(json!({
			"substrateEgress": {
				"host": api.to_string(),
				"credentialProviders": credential_providers
			}
		}))
		.await;
	gateway
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case::actor_minted(Some(true), true)]
#[case::credential_provider(Some(false), true)]
#[case::tls_only(None, true)]
#[case::untrusted_server(None, false)]
#[tokio::test]
async fn substrate_egress_presents_selected_client_certificate(
	#[case] actor_minted: Option<bool>,
	#[case] trust_server: bool,
) {
	use agentgateway::crypto::digest::sha256;
	use agentgateway::crypto::{jwt, provider};
	use base64::Engine as _;
	use base64::prelude::BASE64_URL_SAFE_NO_PAD as B64;
	use protos::{ateapi as api, credprovider as creds};

	const URI: &str = "ate-secret://kubernetes.io/default/ns/cert/client.pem";

	#[derive(Clone)]
	struct Issuer {
		ca: Arc<rcgen::Issuer<'static, rcgen::KeyPair>>,
		issued: Arc<StdMutex<std::collections::HashMap<String, Vec<u8>>>>,
		policy: EgressPolicy,
	}

	#[async_trait::async_trait]
	impl ateapimock::Handler for Issuer {
		async fn get_actor(&mut self, req: &api::GetActorRequest) -> Result<Actor, tonic::Status> {
			Ok(Actor {
				metadata: Some(ResourceMetadata {
					uid: req.actor.as_ref().unwrap().name.clone(),
					..Default::default()
				}),
				status: Some(ActorStatus {
					state: ActorState::Running as i32,
					..Default::default()
				}),
			})
		}

		async fn get_actor_egress_policy(
			&mut self,
			_req: &api::GetActorEgressPolicyRequest,
		) -> Result<EgressPolicy, tonic::Status> {
			Ok(self.policy.clone())
		}

		async fn mint_actor_certificate(
			&mut self,
			req: &api::MintActorCertificateRequest,
		) -> Result<api::MintActorCertificateResponse, tonic::Status> {
			let actor = req.actor.as_ref().unwrap();
			let mut csr = rcgen::CertificateSigningRequestParams::from_der(
				&req.certificate_signing_request.as_slice().into(),
			)
			.unwrap();
			csr.params.subject_alt_names.push(rcgen::SanType::URI(
				format!("spiffe://substrate-actor.local/actor/demo/{}", actor.name)
					.try_into()
					.unwrap(),
			));
			csr.params.not_before = std::time::SystemTime::now().into();
			csr.params.not_after = csr.params.not_before + Duration::from_secs(3600);
			csr.params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
			let der = csr.signed_by(&self.ca).unwrap().der().to_vec();
			self
				.issued
				.lock()
				.unwrap()
				.insert(actor.name.clone(), der.clone());
			Ok(api::MintActorCertificateResponse {
				actor_certificates: vec![der],
			})
		}

		async fn mint_actor_jwt(
			&mut self,
			req: &api::MintActorJwtRequest,
		) -> Result<api::MintActorJwtResponse, tonic::Status> {
			let claims = if req.client_certificate_sha256.is_empty() {
				json!({})
			} else {
				json!({ "cnf": { "x5t#S256": B64.encode(&req.client_certificate_sha256) } })
			};
			Ok(api::MintActorJwtResponse {
				actor_jwt: jsonwebtoken::encode(
					&jsonwebtoken::Header::default(),
					&claims,
					&jsonwebtoken::EncodingKey::from_secret(b"substrate egress test signing key").unwrap(),
				)
				.unwrap(),
			})
		}
	}

	#[async_trait::async_trait]
	impl credprovidermock::Handler for Issuer {
		async fn fetch_secret(
			&mut self,
			req: &creds::FetchSecretRequest,
		) -> Result<creds::FetchSecretResponse, tonic::Status> {
			assert_eq!(req.uri, URI);
			let actor = req
				.actor_spiffe_id
				.strip_prefix("spiffe://substrate-actor.local/actor/demo/")
				.unwrap();
			let mut params = rcgen::CertificateParams::default();
			params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
			let key = rcgen::KeyPair::generate().unwrap();
			let cert = params.signed_by(&key, &self.ca).unwrap();
			self
				.issued
				.lock()
				.unwrap()
				.insert(actor.to_owned(), cert.der().to_vec());
			Ok(creds::FetchSecretResponse {
				opaque_bytes: format!("{}{}", cert.pem(), key.serialize_pem()).into_bytes(),
			})
		}
	}

	jwt::init();
	let mut ca_params = rcgen::CertificateParams::default();
	ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
	let ca_key = rcgen::KeyPair::generate().unwrap();
	let ca_cert = ca_params.self_signed(&ca_key).unwrap();
	let ca = Arc::new(rcgen::Issuer::new(ca_params, ca_key));
	let server_key = rcgen::KeyPair::generate().unwrap();
	let server_cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
		.unwrap()
		.signed_by(&server_key, &ca)
		.unwrap();
	let mut roots = rustls::RootCertStore::empty();
	roots.add(ca_cert.der().clone()).unwrap();
	let verifier =
		rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
			.build()
			.unwrap();
	let server_tls = rustls::ServerConfig::builder_with_provider(provider())
		.with_safe_default_protocol_versions()
		.unwrap();
	let server_tls = if actor_minted.is_some() {
		server_tls.with_client_cert_verifier(verifier)
	} else {
		server_tls.with_no_client_auth()
	};
	let server_tls = server_tls
		.with_single_cert(
			vec![server_cert.der().clone()],
			rustls_pki_types::PrivatePkcs8KeyDer::from(server_key.serialize_der()).into(),
		)
		.unwrap();
	let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_tls));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let upstream = listener.local_addr().unwrap();
	let mut server = tokio::task::JoinSet::new();
	server.spawn(async move {
		let mut connections = tokio::task::JoinSet::new();
		for connection_id in 0..=u64::MAX {
			let (tcp, _) = listener.accept().await.unwrap();
			let acceptor = acceptor.clone();
			connections.spawn(async move {
				let Ok(tls) = acceptor.accept(tcp).await else {
					return;
				};
				let peer = tls
					.get_ref()
					.1
					.peer_certificates()
					.map(|chain| B64.encode(&chain[0]));
				let _ = hyper::server::conn::http1::Builder::new()
					.serve_connection(
						TokioIo::new(tls),
						service_fn(|req: http::Request<hyper::body::Incoming>| {
							let body = json!({
								"peer": peer,
								"authorization": req.headers().get(header::AUTHORIZATION).map(|h| h.to_str().unwrap()),
								"connection": connection_id,
							})
							.to_string();
							async move { Ok::<_, Infallible>(Response::new(Body::from(body))) }
						}),
					)
					.await;
			});
		}
	});

	use api::client_certificate_source::Source;
	let source = actor_minted.map(|actor_minted| {
		if actor_minted {
			Source::ActorCertificate(api::ActorClientCertificateSource {
				key_type: api::ActorCertificateKeyType::EcdsaP384.into(),
			})
		} else {
			Source::CredentialProviderBundle(protos::ateapi::ClientCertificateProviderBundle {
				credential_uri: URI.to_owned(),
			})
		}
	});
	let effects = Some(api::HttpRuleEffects {
		replace_headers: vec![api::CredentialHeader {
			header: "authorization".to_owned(),
			prefix: "Bearer ".to_owned(),
			actor_jwt: Some(api::ActorJwtSource {
				audiences: vec!["https://localhost".to_owned()],
				expiration_seconds: 600,
			}),
			..Default::default()
		}],
	});
	let original_port = upstream.port();
	let rule = api::EgressRule {
		https: Some(api::HttpsRule {
			hostnames: vec!["localhost".to_owned()],
			ports: Some(api::Ports {
				numbers: vec![original_port.into()],
				..Default::default()
			}),
			effects,
			tls_effects: Some(api::HttpsUpstreamTlsEffects {
				client_certificate: source.map(|source| api::ClientCertificateSource {
					source: Some(source),
				}),
			}),
		}),
		..Default::default()
	};
	let issuer = Issuer {
		ca,
		issued: Default::default(),
		policy: EgressPolicy {
			rules: vec![rule],
			..Default::default()
		},
	};
	let control = ateapimock::AteApiMock::new({
		let issuer = issuer.clone();
		move || issuer.clone()
	})
	.spawn()
	.await;
	let credential_provider = credprovidermock::CredentialProviderMock::new({
		let issuer = issuer.clone();
		move || issuer.clone()
	})
	.spawn()
	.await;
	let gateway = substrate_tls_gateway_for_api(
		control.address,
		upstream,
		trust_server.then(|| ca_cert.pem().into_bytes()),
		vec![json!({
			"uriAuthority": "kubernetes.io",
			"target": { "host": credential_provider.address.to_string() }
		})],
	)
	.await;
	let downstream_tls = agentgateway::http::backendtls::ResolvedBackendTLS {
		root: Some(include_bytes!("../../../../examples/mcp-tls/certs/ca-cert.pem").to_vec()),
		insecure_host: true,
		alpn: Some(vec!["http/1.1".to_owned()]),
		..Default::default()
	}
	.try_into()
	.unwrap();
	let connector = tokio_rustls::TlsConnector::from(downstream_tls.base_config().config);

	let exchange = async |actor: &str| {
		let io = open_named_actor_egress_tunnel(&gateway, original_port, false, actor).await;
		let io = connector
			.connect("localhost".try_into().unwrap(), io)
			.await
			.unwrap();
		let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
			.await
			.unwrap();
		let mut downstream = tokio::task::JoinSet::new();
		downstream.spawn(connection);
		let response = sender
			.send_request(
				http::Request::builder()
					.uri("/client-certificate")
					.header(header::HOST, "localhost:1")
					.header(header::AUTHORIZATION, "Bearer placeholder")
					.body(Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		let status = response.status();
		let body = response.into_body().collect().await.unwrap().to_bytes();
		if !trust_server {
			assert_eq!(
				status,
				StatusCode::SERVICE_UNAVAILABLE,
				"{}",
				String::from_utf8_lossy(&body)
			);
			return (0, None);
		}
		assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
		let observed: Value = serde_json::from_slice(&body).unwrap();
		let peer = observed["peer"]
			.as_str()
			.map(|peer| B64.decode(peer).unwrap());
		let token = observed["authorization"]
			.as_str()
			.unwrap()
			.strip_prefix("Bearer ")
			.unwrap();
		let claims: Value =
			serde_json::from_slice(&B64.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
		if let Some(peer) = &peer {
			assert_eq!(peer, &issuer.issued.lock().unwrap()[actor]);
			assert_eq!(claims["cnf"]["x5t#S256"], B64.encode(sha256(peer)));
		} else {
			assert!(actor_minted.is_none());
			assert!(claims.get("cnf").is_none());
			assert!(issuer.issued.lock().unwrap().is_empty());
		}
		(observed["connection"].as_u64().unwrap(), peer)
	};

	tokio::time::timeout(Duration::from_secs(10), async {
		let first = exchange("my-actor").await;
		if !trust_server {
			return;
		}
		assert_eq!(exchange("my-actor").await, first);
		let second = exchange("other-actor").await;
		if actor_minted.is_some() {
			assert_ne!(second.0, first.0);
			assert_ne!(second.1, first.1);
		} else {
			assert_eq!(second, first);
		}
		assert_eq!(exchange("my-actor").await, first);
	})
	.await
	.expect("timed out testing intercepted HTTPS with client authentication");
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case(true, true, false)]
#[case(false, true, false)]
#[case(false, true, true)]
#[case(true, false, false)]
#[tokio::test]
async fn substrate_egress_selects_tls_from_policy_and_rechecks_http(
	#[case] intercept: bool,
	#[case] allowed_request: bool,
	#[case] use_connect_ip: bool,
	#[values(ActorState::Running, ActorState::Resuming)] state: ActorState,
) {
	let (upstream, certs) = tls_mock().await;
	let port = upstream.address().port();
	let ports = Some(protos::ateapi::Ports {
		numbers: vec![i32::from(port)],
		..Default::default()
	});
	let https_name = if intercept { "localhost" } else { "*" };
	let tls_name = if intercept { "*" } else { "localhost" };
	let mut hostnames = vec![https_name.to_owned()];
	if allowed_request {
		hostnames.push("*".to_owned());
	}
	let policy = EgressPolicy {
		rules: vec![
			protos::ateapi::EgressRule {
				tls_passthrough: Some(protos::ateapi::TlsPassthroughRule {
					hostnames: vec![tls_name.to_owned()],
					ports: ports.clone(),
				}),
				..Default::default()
			},
			protos::ateapi::EgressRule {
				https: Some(protos::ateapi::HttpsRule {
					hostnames,
					ports,
					effects: None,
					tls_effects: None,
				}),
				..Default::default()
			},
		],
		..Default::default()
	};
	let (gateway, _api) = substrate_tls_gateway(
		Ok(policy),
		state,
		*upstream.address(),
		Some(certs.root_cert.pem().into_bytes()),
	)
	.await;
	let gateway = if use_connect_ip {
		gateway.with_raw_backend(BackendWithPolicies {
			backend: Backend::Dynamic(
				ResourceName::new("passthrough".into(), "".into()),
				Some(Arc::new(
					agentgateway::cel::Expression::new_strict(
						r#"destination.address + ":" + string(destination.port)"#,
					)
					.unwrap(),
				)),
			),
			inline_policies: vec![],
		})
	} else {
		gateway
	};
	let io = open_actor_egress_tunnel(&gateway, port).await;
	let mut roots = certs.root_cert.pem().into_bytes();
	roots.extend_from_slice(include_bytes!(
		"../../../../examples/mcp-tls/certs/ca-cert.pem"
	));
	let tls: agentgateway::http::backendtls::BackendTLS =
		agentgateway::http::backendtls::ResolvedBackendTLS {
			root: Some(roots),
			insecure_host: true,
			alpn: Some(vec!["http/1.1".to_owned()]),
			..Default::default()
		}
		.try_into()
		.unwrap();
	let mut io = tokio::time::timeout(
		Duration::from_secs(3),
		tokio_rustls::TlsConnector::from(tls.base_config().config).connect(
			rustls_pki_types::ServerName::try_from("localhost").unwrap(),
			io,
		),
	)
	.await
	.expect("TLS handshake timed out")
	.unwrap();
	let gateway_cert = pem::parse(include_bytes!(
		"../../../../examples/mcp-tls/certs/cert.pem"
	))
	.unwrap();
	assert_eq!(
		io.get_ref().1.peer_certificates().unwrap()[0].as_ref() == gateway_cert.contents(),
		intercept
	);
	// An HTTPS SNI match does not authorize a different request authority.
	// Passthrough forwards this request untouched; the gateway cannot inspect it.
	io.write_all(b"GET /tls-selection HTTP/1.1\r\nHost: 127.0.0.1:1\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut response = Vec::new();
	tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut response))
		.await
		.unwrap()
		.unwrap();
	let expected = if allowed_request {
		"HTTP/1.1 200 OK"
	} else {
		"HTTP/1.1 403 Forbidden"
	};
	assert!(
		String::from_utf8_lossy(&response).starts_with(expected),
		"{}",
		String::from_utf8_lossy(&response)
	);
	assert_eq!(
		upstream.received_requests().await.unwrap().len(),
		usize::from(allowed_request)
	);
	if !allowed_request {
		let endpoint = format!("127.0.0.1:{port}");
		let log = agent_core::telemetry::testing::eventually_find(&[
			("http.path", "/tls-selection"),
			("endpoint", &endpoint),
		])
		.await
		.unwrap();
		assert_eq!(log["ate.egress.decision"], "denied");
		assert_eq!(log["protocol"], "https");
	}
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case(false, "websocket")]
#[case(true, "websocket")]
#[case(false, "WebSocket")]
#[case(true, "WebSocket")]
#[case(false, "h2c\r\nUpgrade: websocket")]
#[case(true, "h2c\r\nUpgrade: websocket")]
#[case(false, "CONNECT")]
#[case(true, "CONNECT")]
#[case(false, "custom-protocol")]
#[case(true, "custom-protocol")]
#[tokio::test]
async fn substrate_egress_allows_websockets_and_denies_other_upgrades(
	#[case] https: bool,
	#[case] upgrade: &str,
	#[values(false, true)] rejection_route: bool,
	#[values(false, true)] policy_allowed: bool,
) {
	let (upstream, root) = if https {
		let (upstream, certs) = tls_mock().await;
		(upstream, Some(certs.root_cert.pem().into_bytes()))
	} else {
		(simple_mock().await, None)
	};
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let port = address.port();
	let upstream_address = *upstream.address();
	let (connected, mut connections) = tokio::sync::mpsc::unbounded_channel();
	let forwarder = tokio::spawn(async move {
		loop {
			let (mut downstream, _) = listener.accept().await.unwrap();
			connected.send(()).unwrap();
			tokio::spawn(async move {
				let mut upstream = TcpStream::connect(upstream_address).await.unwrap();
				let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
			});
		}
	});
	let ports = Some(protos::ateapi::Ports {
		numbers: vec![i32::from(port)],
		..Default::default()
	});
	let rule = if https {
		protos::ateapi::EgressRule {
			https: Some(protos::ateapi::HttpsRule {
				hostnames: vec!["localhost".to_owned()],
				ports,
				effects: None,
				tls_effects: None,
			}),
			..Default::default()
		}
	} else {
		protos::ateapi::EgressRule {
			http: Some(protos::ateapi::HttpRule {
				hostnames: vec!["localhost".to_owned()],
				ports,
				effects: None,
			}),
			..Default::default()
		}
	};
	let (mut gateway, _api) = substrate_tls_gateway(
		Ok(EgressPolicy {
			rules: if policy_allowed { vec![rule] } else { vec![] },
			..Default::default()
		}),
		ActorState::Running,
		address,
		root,
	)
	.await;
	if rejection_route {
		gateway
			.attach_route(json!({
				"name": "reject-upgrades",
				"matches": if upgrade == "CONNECT" { json!([{ "method": "CONNECT" }]) } else { json!([{
					"path": { "exact": format!("/upgrade-{port}-true") },
					"headers": [{ "name": "upgrade", "value": { "regex": ".+" } }]
				}]) },
				"policies": {
					"directResponse": {
						"status": 403,
						"body": "WebSocket egress is not supported"
					}
				}
			}))
			.await;
	}
	let gateway = if https {
		gateway
	} else {
		let mut inner = simple_bind();
		inner.address = std::net::SocketAddr::from(([0, 0, 0, 0], port));
		inner.mode = BindMode::Internal;
		inner.protocol = BindProtocol::auto;
		gateway.with_bind(inner)
	};

	async fn exchange(mut io: impl AsyncRead + AsyncWrite + Unpin, request: &str) -> Vec<u8> {
		io.write_all(request.as_bytes()).await.unwrap();
		let mut response = Vec::new();
		while !response.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
			let mut buf = [0; 256];
			let n = io.read(&mut buf).await.unwrap();
			assert_ne!(n, 0, "connection closed before HTTP response headers");
			response.extend_from_slice(&buf[..n]);
		}
		let headers_end = response.windows(4).position(|b| b == b"\r\n\r\n").unwrap() + 4;
		let content_length = std::str::from_utf8(&response[..headers_end])
			.unwrap()
			.lines()
			.filter_map(|line| line.split_once(':'))
			.find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
			.map(|(_, value)| value.trim().parse::<usize>().unwrap())
			.expect("response has a content length");
		let received = response.len();
		response.resize(headers_end + content_length, 0);
		io.read_exact(&mut response[received..]).await.unwrap();
		response
	}

	let websocket = upgrade.eq_ignore_ascii_case("websocket");
	for upgrading in [false, true] {
		let path = format!("/upgrade-{port}-{upgrading}");
		let connect_host = format!("connect-{port}.example");
		let io = open_actor_egress_tunnel(&gateway, port).await;
		let headers = if upgrading {
			format!(
				"Connection: close, UpGrAdE\r\nUpGrAdE: {upgrade}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
			)
		} else {
			"Connection: close\r\n".to_owned()
		};
		let request = if upgrading && upgrade == "CONNECT" {
			format!(
				"CONNECT {connect_host}:443 HTTP/1.1\r\nHost: {connect_host}:443\r\nConnection: close\r\n\r\n"
			)
		} else {
			format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n")
		};
		let response = tokio::time::timeout(Duration::from_secs(3), async {
			if https {
				let tls: agentgateway::http::backendtls::BackendTLS =
					agentgateway::http::backendtls::ResolvedBackendTLS {
						root: Some(include_bytes!("../../../../examples/mcp-tls/certs/ca-cert.pem").to_vec()),
						alpn: Some(vec!["http/1.1".to_owned()]),
						..Default::default()
					}
					.try_into()
					.unwrap();
				let handshake = tokio_rustls::TlsConnector::from(tls.base_config().config)
					.connect(
						rustls_pki_types::ServerName::try_from("localhost").unwrap(),
						io,
					)
					.await;
				if !policy_allowed {
					assert!(handshake.is_err(), "denied TLS handshake completed");
					return Vec::new();
				}
				let io = handshake.unwrap();
				exchange(io, &request).await
			} else {
				exchange(io, &request).await
			}
		})
		.await
		.expect("timed out waiting for HTTP response");
		if !upgrading && !policy_allowed {
			let endpoint = format!("localhost:{port}");
			let log = if https {
				agent_core::telemetry::testing::eventually_find(&[
					("endpoint", &endpoint),
					("protocol", "tls"),
				])
				.await
				.unwrap()
			} else {
				find_request_log(&path).await
			};
			assert_eq!(log["ate.egress.decision"], "denied");
			assert_eq!(log["ate.egress.reason"], "no_matching_rule");
			assert_eq!(log["endpoint"], endpoint);
			assert_eq!(log["protocol"], if https { "tls" } else { "http" });
			assert_eq!(log["ate.actor.uid"], "uid-1");
			assert_eq!(log["ate.actor.name"], "my-actor");
			assert_eq!(log["ate.atespace"], "demo");
		}
		if https && !policy_allowed {
			assert!(response.is_empty());
			assert!(
				tokio::time::timeout(Duration::from_millis(50), connections.recv())
					.await
					.is_err(),
				"denied TLS opened an upstream connection"
			);
			assert!(upstream.received_requests().await.unwrap().is_empty());
			continue;
		}
		let forwarded = policy_allowed && (!upgrading || (websocket && !rejection_route));
		let expected = if forwarded {
			"HTTP/1.1 200 OK\r\n"
		} else {
			"HTTP/1.1 403 Forbidden\r\n"
		};
		assert!(
			response.starts_with(expected.as_bytes()),
			"{}",
			String::from_utf8_lossy(&response)
		);
		if !forwarded {
			let body = response
				.split_at(response.windows(4).position(|b| b == b"\r\n\r\n").unwrap() + 4)
				.1;
			let expected =
				if (!upgrading && !policy_allowed) || (websocket && (!policy_allowed || rejection_route)) {
					"actor egress policy denied"
				} else if upgrade == "CONNECT" {
					"CONNECT egress is not supported"
				} else {
					"Only WebSocket upgrades are supported for actor egress"
				};
			assert_eq!(body, expected.as_bytes());
		}
		if !forwarded {
			assert!(
				tokio::time::timeout(Duration::from_millis(50), connections.recv())
					.await
					.is_err(),
				"denied upgrade opened an upstream connection"
			);
		} else if !upgrading {
			connections.recv().await.unwrap();
		}
		assert_eq!(
			upstream.received_requests().await.unwrap().len(),
			usize::from(policy_allowed) + usize::from(upgrading && forwarded)
		);
	}
	forwarder.abort();
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case("unmatched-sni")]
#[case("unmatched-port")]
#[case("passthrough-port")]
#[case("empty-policy")]
#[case("http-rule")]
#[case("before-network-authorization")]
#[case("before-network-ext-authz")]
#[case("before-gateway-ext-authz")]
#[case("before-route-ext-authz")]
#[case("before-cors")]
#[case("before-route-match")]
#[tokio::test]
async fn substrate_egress_tls_denial_closes_at_client_hello_without_dialing(
	#[case] kind: &str,
	#[values(false, true)] http2: bool,
) {
	let (upstream, certs) = tls_mock().await;
	let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
	let address = listener.local_addr().unwrap();
	let port = address.port();
	let upstream_address = *upstream.address();
	let (connected, mut connections) = tokio::sync::mpsc::unbounded_channel();
	let forwarding_listener = listener.clone();
	let mut forwarder = tokio::spawn(async move {
		loop {
			let (mut downstream, _) = forwarding_listener.accept().await.unwrap();
			connected.send(()).unwrap();
			tokio::spawn(async move {
				let mut upstream = TcpStream::connect(upstream_address).await.unwrap();
				let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
			});
		}
	});

	let authz = simple_mock().await;

	// The same destination must work when allowed, then fail the TLS handshake
	// without even opening a TCP connection when its policy disallows it.
	for allowed in [true, false] {
		let hostname = if !allowed && kind.starts_with("unmatched-sni") {
			"allowed.example"
		} else {
			"localhost"
		};
		let rule_port = if !allowed && matches!(kind, "unmatched-port" | "passthrough-port") {
			if port == 443 { 444 } else { 443 }
		} else {
			port
		};
		let ports = Some(protos::ateapi::Ports {
			numbers: vec![i32::from(rule_port)],
			..Default::default()
		});
		let rule = if !allowed && kind == "passthrough-port" {
			protos::ateapi::EgressRule {
				tls_passthrough: Some(protos::ateapi::TlsPassthroughRule {
					hostnames: vec![hostname.to_owned()],
					ports,
				}),
				..Default::default()
			}
		} else if !allowed && kind == "http-rule" {
			protos::ateapi::EgressRule {
				http: Some(protos::ateapi::HttpRule {
					hostnames: vec![hostname.to_owned()],
					ports,
					effects: None,
				}),
				..Default::default()
			}
		} else {
			protos::ateapi::EgressRule {
				https: Some(protos::ateapi::HttpsRule {
					hostnames: vec![hostname.to_owned()],
					ports,
					effects: None,
					tls_effects: None,
				}),
				..Default::default()
			}
		};
		let policy = EgressPolicy {
			rules: if !allowed && (kind == "empty-policy" || kind.starts_with("before-")) {
				vec![]
			} else {
				vec![rule]
			},
			..Default::default()
		};
		let (mut gateway, _api) = substrate_tls_gateway(
			Ok(policy),
			ActorState::Running,
			address,
			Some(certs.root_cert.pem().into_bytes()),
		)
		.await;
		let authz_policy = json!({
			"host": authz.address().to_string(),
			"protocol": { "http": {} }
		});
		match kind {
			"before-network-authorization" => {
				gateway
					.attach_frontend_policy_with_port(
						json!({
							"networkAuthorization": { "rules": [if allowed { "true" } else { "false" }] }
						}),
						Some(port),
					)
					.await;
			},
			"before-network-ext-authz" => {
				gateway
					.attach_frontend_policy_with_port(json!({ "networkExtAuthz": authz_policy }), Some(port))
					.await;
			},
			"before-gateway-ext-authz" => {
				gateway
					.attach_gateway_policy(json!({ "extAuthz": authz_policy }))
					.await;
			},
			"before-route-ext-authz" => {
				gateway
					.attach_route_policy(json!({ "extAuthz": authz_policy }))
					.await;
			},
			"before-cors" => {
				gateway
					.attach_route_policy(json!({
						"cors": { "allowOrigins": ["http://example.com"], "allowMethods": ["GET"] }
					}))
					.await;
			},
			"before-route-match" if !allowed => {
				gateway.pi.stores.binds.write().remove_route("route".into());
			},
			_ => {},
		}
		let io = open_actor_egress_tunnel(&gateway, port).await;
		let tls: agentgateway::http::backendtls::BackendTLS =
			agentgateway::http::backendtls::ResolvedBackendTLS {
				root: Some(include_bytes!("../../../../examples/mcp-tls/certs/ca-cert.pem").to_vec()),
				alpn: Some(vec![if http2 { "h2" } else { "http/1.1" }.to_owned()]),
				..Default::default()
			}
			.try_into()
			.unwrap();
		let io = tokio::time::timeout(
			Duration::from_secs(3),
			tokio_rustls::TlsConnector::from(tls.base_config().config).connect(
				rustls_pki_types::ServerName::try_from("localhost").unwrap(),
				io,
			),
		)
		.await
		.expect("TLS handshake timed out");
		if !allowed {
			let err = io.expect_err("gateway must reject denied TLS at ClientHello");
			assert!(
				matches!(
					err.kind(),
					std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
				),
				"expected connection closure at ClientHello, got {err}"
			);
			assert!(
				connections.try_recv().is_err(),
				"denied TLS opened an upstream connection"
			);
			assert!(
				listener.accept().now_or_never().is_none(),
				"denied TLS queued an upstream connection"
			);
			assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
			assert_eq!(
				authz.received_requests().await.unwrap().len(),
				usize::from(kind.ends_with("ext-authz")),
				"denied TLS must not call auth services"
			);
			continue;
		}
		let io = io.expect("allowed TLS handshake failed");
		let authority = "localhost";
		let request = ::http::Request::builder()
			.method(Method::GET)
			.uri(format!("https://{authority}/https-denial"))
			.header(header::HOST, authority)
			.header(header::ORIGIN, "http://example.com")
			.header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
			.body(Body::empty())
			.unwrap();
		let (response, connection) = tokio::time::timeout(Duration::from_secs(3), async {
			if http2 {
				let (mut sender, connection) =
					hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
						.handshake(TokioIo::new(io))
						.await
						.unwrap();
				let connection = tokio::spawn(connection);
				(sender.send_request(request).await.unwrap(), connection)
			} else {
				let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
					.await
					.unwrap();
				let connection = tokio::spawn(connection);
				(sender.send_request(request).await.unwrap(), connection)
			}
		})
		.await
		.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		if kind == "before-cors" {
			assert_eq!(
				response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
				Some(&::http::HeaderValue::from_static("http://example.com"))
			);
		}
		tokio::time::timeout(Duration::from_secs(3), response.into_body().collect())
			.await
			.unwrap()
			.unwrap();
		connections.recv().await.unwrap();
		assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
		assert_eq!(
			authz.received_requests().await.unwrap().len(),
			usize::from(kind.ends_with("ext-authz")),
			"denied HTTPS must not call auth services"
		);
		connection.abort();
		// Keep the listener open, but stop accepting before testing denial so
		// an upstream dial cannot hide behind a delayed accept notification.
		forwarder.abort();
		assert!((&mut forwarder).await.unwrap_err().is_cancelled());
	}
}

#[cfg(feature = "crypto-aws-lc")]
#[rstest::rstest]
#[case("opaque")]
#[case("server-first")]
#[case("missing-sni")]
#[case("missing-https-listener")]
#[case("api-unavailable")]
#[case("missing-policy")]
#[case("static-backend")]
#[tokio::test]
async fn substrate_egress_rejects_unrecognized_or_unauthorized_connections(
	#[case] kind: &str,
	#[values(ActorState::Running, ActorState::Resuming)] state: ActorState,
) {
	let (upstream, _certs) = tls_mock().await;
	let raw_upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = if matches!(kind, "opaque" | "server-first" | "static-backend") {
		raw_upstream.local_addr().unwrap()
	} else {
		*upstream.address()
	};
	let port = address.port();
	let ports = Some(protos::ateapi::Ports {
		numbers: vec![i32::from(port)],
		..Default::default()
	});
	let rule = protos::ateapi::EgressRule {
		tls_passthrough: Some(protos::ateapi::TlsPassthroughRule {
			hostnames: vec!["localhost".to_owned()],
			ports,
		}),
		..Default::default()
	};
	let policy = if kind == "api-unavailable" {
		Err(tonic::Status::unavailable("control API unavailable"))
	} else if kind == "missing-policy" {
		Err(tonic::Status::not_found("actor has no egress policy"))
	} else {
		Ok(EgressPolicy {
			rules: vec![rule],
			..Default::default()
		})
	};
	let (gateway, _api) = substrate_tls_gateway(policy, state, address, None).await;
	let gateway = if kind == "static-backend" {
		gateway.with_raw_backend(BackendWithPolicies {
			backend: Backend::Opaque(
				ResourceName::new("passthrough".into(), "".into()),
				Target::Address(address),
			),
			inline_policies: vec![],
		})
	} else {
		gateway
	};

	let mut io = open_actor_egress_tunnel(&gateway, port).await;
	if kind == "opaque" || kind == "server-first" {
		if kind == "opaque" {
			io.write_all(b"opaque tcp").await.unwrap();
		}
		let mut buf = [0; 1];
		assert_eq!(
			tokio::time::timeout(Duration::from_secs(3), io.read(&mut buf))
				.await
				.unwrap()
				.unwrap(),
			0
		);
	} else {
		let tls: agentgateway::http::backendtls::BackendTLS =
			agentgateway::http::backendtls::ResolvedBackendTLS {
				insecure: true,
				..Default::default()
			}
			.try_into()
			.unwrap();
		let name = if kind == "missing-sni" {
			"127.0.0.1"
		} else if kind == "missing-https-listener" {
			"denied.example"
		} else {
			"localhost"
		};
		let result = tokio::time::timeout(
			Duration::from_secs(3),
			tokio_rustls::TlsConnector::from(tls.base_config().config).connect(
				rustls_pki_types::ServerName::try_from(name.to_owned()).unwrap(),
				io,
			),
		)
		.await
		.unwrap();
		assert!(result.is_err(), "unauthorized TLS handshake succeeded");
	}
	assert!(upstream.received_requests().await.unwrap().is_empty());
	assert!(
		tokio::time::timeout(Duration::from_millis(50), raw_upstream.accept())
			.await
			.is_err(),
		"denied traffic dialed the raw TCP backend"
	);
}

/// Records the `traceparent` each Substrate gRPC call receives, tagged by method.
#[derive(Clone)]
struct Traceparents<H> {
	inner: H,
	pending: Option<String>,
	seen: Arc<StdMutex<Vec<(&'static str, String)>>>,
}

impl<H> Traceparents<H> {
	fn new(inner: H, seen: Arc<StdMutex<Vec<(&'static str, String)>>>) -> Self {
		Self {
			inner,
			pending: None,
			seen,
		}
	}

	fn stash(&mut self, metadata: &tonic::metadata::MetadataMap) {
		self.pending = metadata
			.get("traceparent")
			.and_then(|v| v.to_str().ok())
			.map(str::to_owned);
	}

	fn record(&mut self, method: &'static str) {
		if let Some(tp) = self.pending.take() {
			self.seen.lock().unwrap().push((method, tp));
		}
	}
}

#[async_trait::async_trait]
impl ateapimock::Handler for Traceparents<CredentialEgressHandler> {
	fn metadata(&mut self, metadata: &tonic::metadata::MetadataMap) {
		self.stash(metadata);
	}

	async fn get_actor(
		&mut self,
		request: &protos::ateapi::GetActorRequest,
	) -> Result<Actor, tonic::Status> {
		self.record("GetActor");
		self.inner.get_actor(request).await
	}

	async fn get_actor_egress_policy(
		&mut self,
		request: &protos::ateapi::GetActorEgressPolicyRequest,
	) -> Result<EgressPolicy, tonic::Status> {
		self.record("GetActorEgressPolicy");
		self.inner.get_actor_egress_policy(request).await
	}
}

#[async_trait::async_trait]
impl credprovidermock::Handler for Traceparents<CredentialHandler> {
	fn metadata(&mut self, metadata: &tonic::metadata::MetadataMap) {
		self.stash(metadata);
	}

	async fn fetch_secret(
		&mut self,
		request: &protos::credprovider::FetchSecretRequest,
	) -> Result<protos::credprovider::FetchSecretResponse, tonic::Status> {
		self.record("FetchSecret");
		self.inner.fetch_secret(request).await
	}
}

struct CollectTraces(Arc<StdMutex<Vec<opentelemetry_proto::tonic::trace::v1::Span>>>);

#[async_trait::async_trait]
impl oteltracemock::Handler for CollectTraces {
	async fn export(
		&mut self,
		request: &opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest,
	) -> Result<
		opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse,
		tonic::Status,
	> {
		self.0.lock().unwrap().extend(
			request
				.resource_spans
				.iter()
				.flat_map(|resource| &resource.scope_spans)
				.flat_map(|scope| &scope.spans)
				.cloned(),
		);
		oteltracemock::ok_response()
	}
}

fn hex_id(id: &[u8]) -> String {
	id.iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn substrate_egress_propagates_trace_context_to_policy_and_credential_calls() {
	unsafe {
		// Drop export time to make tests fast
		std::env::set_var("OTEL_BSP_SCHEDULE_DELAY", "20");
	}
	let spans = Arc::new(StdMutex::new(Vec::new()));
	let otel = oteltracemock::OtelTraceMock::new({
		let spans = spans.clone();
		move || CollectTraces(spans.clone())
	})
	.spawn()
	.await;
	let upstream = simple_mock().await;
	let port = upstream.address().port();
	let policy = EgressPolicy {
		rules: vec![protos::ateapi::EgressRule {
			http: Some(protos::ateapi::HttpRule {
				hostnames: vec!["localhost".to_owned()],
				ports: Some(protos::ateapi::Ports {
					numbers: vec![i32::from(port)],
					..Default::default()
				}),
				effects: Some(protos::ateapi::HttpRuleEffects {
					replace_headers: vec![protos::ateapi::CredentialHeader {
						header: "authorization".to_owned(),
						prefix: "Bearer ".to_owned(),
						credential_uri: "ate-secret://kubernetes.io/default/upstream-token".to_owned(),
						actor_jwt: None,
						token_exchange: None,
					}],
				}),
			}),
			..Default::default()
		}],
		..Default::default()
	};
	let seen = Arc::new(StdMutex::new(Vec::new()));
	let api = ateapimock::AteApiMock::new({
		let seen = seen.clone();
		move || {
			Traceparents::new(
				CredentialEgressHandler {
					policy: Ok(policy.clone()),
					state: ActorState::Running,
					mint_calls: None,
					mint_delay: Duration::ZERO,
					jwt_expiration_seconds: 600,
				},
				seen.clone(),
			)
		}
	})
	.spawn()
	.await;
	let credential_provider = credprovidermock::CredentialProviderMock::new({
		let seen = seen.clone();
		move || {
			Traceparents::new(
				CredentialHandler {
					calls: Default::default(),
				},
				seen.clone(),
			)
		}
	})
	.spawn()
	.await;

	let mut outer = simple_bind();
	outer.key = strng::literal!("outer");
	outer.address = "127.0.0.1:15014".parse().unwrap();
	let mut inner = simple_bind();
	inner.address = std::net::SocketAddr::from(([0, 0, 0, 0], port));
	inner.mode = BindMode::Internal;
	let mut gateway = crate::tests::dfp::setup_dfp_bind()
		.with_bind(outer)
		.with_bind(inner)
		.with_connect_mode_on_port(agentgateway::types::frontend::ConnectMode::Tunnel, 15014);
	gateway
		.attach_frontend_policy(json!({
			"tracing": { "host": otel.address.to_string() },
			"substrateEgressActorResolution": {
				"host": api.address.to_string(),
			}
		}))
		.await;
	gateway
		.attach_route_policy(json!({
			"substrateEgress": {
				"host": api.address.to_string(),
				"credentialProviders": [{
					"uriAuthority": "kubernetes.io",
					"target": { "host": credential_provider.address.to_string() }
				}]
			}
		}))
		.await;

	let mut io = gateway.serve_tunnel_with_tls_info(
		strng::literal!("outer"),
		Some(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(
					actor_certificate("spiffe://substrate-actor.local/worker-for-actor/demo/my-actor").into(),
				),
				..Default::default()
			}),
			..Default::default()
		}),
	);
	io.write_all(
		format!("CONNECT 127.0.0.2:{port} HTTP/1.1\r\nHost: 127.0.0.2:{port}\r\n\r\n").as_bytes(),
	)
	.await
	.unwrap();
	let mut connect_response = [0; 128];
	let response_len = io.read(&mut connect_response).await.unwrap();
	assert!(
		String::from_utf8_lossy(&connect_response[..response_len]).starts_with("HTTP/1.1 200 OK\r\n")
	);

	let client_tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
	io.write_all(
		format!(
			"GET / HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer actor-supplied\r\ntraceparent: {client_tp}\r\nConnection: close\r\n\r\n"
		)
		.as_bytes(),
	)
	.await
	.unwrap();
	let mut response = Vec::new();
	tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut response))
		.await
		.expect("timed out waiting for tunneled response")
		.unwrap();
	assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"));

	// CONNECT-time GetActor precedes any request trace, so only the two
	// request-path calls carry one. Each continues the client's sampled trace
	// under a gateway span.
	let seen = seen.lock().unwrap().clone();
	let methods: Vec<_> = seen.iter().map(|(method, _)| *method).collect();
	assert_eq!(methods, ["GetActorEgressPolicy", "FetchSecret"], "{seen:?}");
	for (method, tp) in &seen {
		assert_eq!(tp[..36], client_tp[..36], "{method}: {tp}");
		assert_ne!(tp[36..52], client_tp[36..52], "{method}: {tp}");
		assert!(tp.ends_with("-01"), "{method}: {tp}");
	}

	// The traceparent each server received names that call's exported client
	// span, which is a child of the gateway's request span.
	tokio::time::timeout(Duration::from_secs(2), async {
		while spans.lock().unwrap().len() < 3 {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await
	.expect("timed out waiting for exported spans");
	let spans = spans.lock().unwrap();
	let request = spans
		.iter()
		.find(|span| hex_id(&span.parent_span_id) == client_tp[36..52])
		.expect("request span should be exported");
	for (method, tp) in &seen {
		let path = match *method {
			"GetActorEgressPolicy" => "/substrate.ateapi.v1.Control/GetActorEgressPolicy",
			"FetchSecret" => "/substrate.credprovider.v1.CredentialProvider/FetchSecret",
			other => panic!("unexpected method {other}"),
		};
		let span = spans
			.iter()
			.find(|span| {
				span.name == "Substrate"
					&& span.attributes.iter().any(|attribute| {
						attribute.key == "http.path"
							&& matches!(
								attribute.value.as_ref().and_then(|value| value.value.as_ref()),
								Some(
									opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
										value
									)
								) if value == path
							)
					})
			})
			.unwrap_or_else(|| panic!("{path} span should be exported"));
		assert_eq!(hex_id(&span.span_id), tp[36..52], "{path}");
		assert_eq!(span.parent_span_id, request.span_id, "{path}");
	}
}

#[tokio::test]
async fn substrate_egress_rejects_invalid_or_unavailable_actors_at_connect_time() {
	let running = Some(ActorState::Running as i32);
	assert_eq!(
		substrate_egress_connect_status(
			EgressHandler {
				uid: "uid-1",
				state: running,
				error: Some(tonic::Code::NotFound)
			},
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor",
			b"",
		)
		.await,
		StatusCode::FORBIDDEN,
	);
	for uri in [
		"spiffe://substrate-actor.local/actor/demo/my-actor",
		"spiffe://substrate-actor.local/ateom-for-actor/demo/my-actor",
	] {
		assert_eq!(
			substrate_egress_connect_status(
				EgressHandler {
					uid: "uid-1",
					state: running,
					error: None
				},
				uri,
				b"",
			)
			.await,
			StatusCode::FORBIDDEN,
			"{uri}",
		);
	}
	assert_eq!(
		substrate_egress_connect_status(
			EgressHandler {
				uid: "uid-1",
				state: running,
				error: Some(tonic::Code::Unavailable)
			},
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor",
			b"",
		)
		.await,
		StatusCode::SERVICE_UNAVAILABLE,
	);
}

#[tokio::test]
async fn substrate_egress_reports_an_unreachable_actor_service_as_unavailable() {
	let closed = UNREACHABLE_ADDR.parse().unwrap();
	assert_eq!(
		substrate_egress_connect_status_at(
			closed,
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor",
			b"",
		)
		.await,
		StatusCode::SERVICE_UNAVAILABLE,
	);
}

#[rstest::rstest]
#[case::unspecified(Some(ActorState::Unspecified as i32))]
#[case::suspending(Some(ActorState::Suspending as i32))]
#[case::suspended(Some(ActorState::Suspended as i32))]
#[case::pausing(Some(ActorState::Pausing as i32))]
#[case::paused(Some(ActorState::Paused as i32))]
#[case::crashed(Some(ActorState::Crashed as i32))]
#[case::deleting(Some(ActorState::Deleting as i32))]
#[case::unknown(Some(999))]
#[case::missing_status(None)]
#[tokio::test]
async fn substrate_egress_rejects_actor_states_without_worker_placement(
	#[case] state: Option<i32>,
) {
	assert_eq!(
		substrate_egress_connect_status(
			EgressHandler {
				uid: "uid-1",
				state,
				error: None,
			},
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor",
			b"",
		)
		.await,
		StatusCode::FORBIDDEN,
	);
}

#[rstest::rstest]
#[case::running(ActorState::Running)]
#[case::resuming(ActorState::Resuming)]
#[tokio::test]
async fn substrate_egress_accepts_valid_actor_connect_before_protocol_detection(
	#[case] state: ActorState,
) {
	for payload in [
		b"GET / HTTP/1.1\r\nHost: allowed.example\r\n\r\n".as_slice(),
		b"\x16\x03\x03\x00\x01\x00".as_slice(),
		b"opaque tcp".as_slice(),
	] {
		assert_eq!(
			substrate_egress_connect_status(
				EgressHandler {
					uid: "uid-1",
					state: Some(state as i32),
					error: None
				},
				"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor",
				payload,
			)
			.await,
			StatusCode::OK,
		);
	}
}

/// Serves an actor's egress policy that the test replaces between requests.
#[derive(Clone)]
struct ReplaceablePolicyHandler {
	policy: Arc<StdMutex<EgressPolicy>>,
}

#[async_trait::async_trait]
impl ateapimock::Handler for ReplaceablePolicyHandler {
	async fn get_actor(
		&mut self,
		_request: &protos::ateapi::GetActorRequest,
	) -> Result<Actor, tonic::Status> {
		Ok(Actor {
			metadata: Some(ResourceMetadata {
				uid: "uid-1".to_owned(),
				..Default::default()
			}),
			status: Some(ActorStatus {
				state: ActorState::Running as i32,
				worker_assignment: None,
			}),
		})
	}

	async fn get_actor_egress_policy(
		&mut self,
		_request: &protos::ateapi::GetActorEgressPolicyRequest,
	) -> Result<EgressPolicy, tonic::Status> {
		Ok(self.policy.lock().unwrap().clone())
	}
}

/// Sends one request from the actor through a new egress tunnel to `port`.
async fn actor_tunnel_request(
	gateway: &TestBind,
	outer_bind: &str,
	port: u16,
	request: ::http::Request<Body>,
) -> (StatusCode, Value) {
	let (status, _, body) = actor_tunnel_response(gateway, outer_bind, port, request).await;
	let body = serde_json::from_slice(&body)
		.unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
	(status, body)
}

/// Like [`actor_tunnel_request`], returning the response headers and the body as received.
async fn actor_tunnel_response(
	gateway: &TestBind,
	outer_bind: &str,
	port: u16,
	request: ::http::Request<Body>,
) -> (StatusCode, HeaderMap, bytes::Bytes) {
	let io = actor_tunnel(gateway, outer_bind, port).await;
	actor_exchange(io, request).await
}

/// Opens an egress tunnel from the actor to `port`.
async fn actor_tunnel(gateway: &TestBind, outer_bind: &str, port: u16) -> tokio::io::DuplexStream {
	let mut io = gateway.serve_tunnel_with_tls_info(
		strng::new(outer_bind),
		Some(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(
					actor_certificate("spiffe://substrate-actor.local/worker-for-actor/demo/my-actor").into(),
				),
				..Default::default()
			}),
			..Default::default()
		}),
	);
	io.write_all(
		format!("CONNECT 127.0.0.2:{port} HTTP/1.1\r\nHost: 127.0.0.2:{port}\r\n\r\n").as_bytes(),
	)
	.await
	.unwrap();
	let mut response = Vec::new();
	while !response.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
		let mut buf = [0; 128];
		let n = io.read(&mut buf).await.unwrap();
		assert_ne!(n, 0, "CONNECT closed before responding");
		response.extend_from_slice(&buf[..n]);
	}
	assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"));
	io
}

/// Sends one request over what the actor has inside its tunnel: the tunnel itself, or TLS in it.
async fn actor_exchange(
	io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
	request: ::http::Request<Body>,
) -> (StatusCode, HeaderMap, bytes::Bytes) {
	let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
		.await
		.unwrap();
	tokio::spawn(connection);
	let response = tokio::time::timeout(Duration::from_secs(5), sender.send_request(request))
		.await
		.expect("timed out waiting for the tunneled response")
		.unwrap();
	let status = response.status();
	let headers = response.headers().clone();
	let body = read_body_raw(Body::new(response.into_body())).await;
	(status, headers, body)
}

fn actor_completions_request(model: &str) -> ::http::Request<Body> {
	::http::Request::builder()
		.method(Method::POST)
		.uri("/v1/chat/completions")
		.header(header::HOST, "llm.internal")
		// The sandbox holds only a placeholder key.
		.header(header::AUTHORIZATION, "Bearer sandbox-placeholder")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			json!({
				"model": model,
				"messages": [{"role": "user", "content": "hello"}]
			})
			.to_string(),
		))
		.unwrap()
}

fn actor_get_request(host: &str, path: &str) -> ::http::Request<Body> {
	::http::Request::builder()
		.method(Method::GET)
		.uri(path)
		.header(header::HOST, host)
		.header(header::AUTHORIZATION, "Bearer sandbox-placeholder")
		.body(Body::empty())
		.unwrap()
}

/// `frontendPolicies` on a gateway override the top-level ones for its port, so
/// one gateway of a config can answer plain requests while the others take only CONNECT tunnels.
#[tokio::test]
async fn gateway_frontend_policies_override_the_connect_mode_of_one_port() {
	let gateway = crate::tests::llm::setup_local_llm_config(
		r#"
frontendPolicies:
  connect:
    mode: tunnel
gateways:
  egress:
    port: 15041
    bindAddress: 127.0.0.1
  api:
    port: 15042
    bindAddress: 127.0.0.1
    frontendPolicies:
      connect:
        mode: deny
routes:
- name: tunneled
  gateways: egress
  policies:
    directResponse:
      status: 200
      body: tunneled
- name: plain
  gateways: api
  policies:
    directResponse:
      status: 200
      body: plain
"#,
	)
	.await;
	let get = || actor_get_request("api.internal", "/");

	// The top-level policy still applies to the gateway that sets none of its own.
	let (status, _, _) = actor_exchange(gateway.serve_tunnel(strng::new("bind/15041")), get()).await;
	assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

	let (status, _, body) =
		actor_exchange(gateway.serve_tunnel(strng::new("bind/15042")), get()).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(body, "plain");
}

/// The config has the shape of the catalog additions merged into
/// Substrate's egress gateway config, without TLS and with test addresses.
///
/// The egress policy's host rule for `llm.internal` is the only gate. Nothing here limits which
/// of the gateway's models an actor may call.
#[tokio::test]
async fn substrate_egress_serves_gateway_models_to_actors_allowed_the_model_host() {
	const EGRESS_BIND: &str = "bind/15031";
	let provider = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let provider_port = provider.address().port();
	let rules = vec![
		protos::ateapi::EgressRule {
			http: Some(protos::ateapi::HttpRule {
				hostnames: vec!["llm.internal".to_owned()],
				..Default::default()
			}),
			..Default::default()
		},
		// An ordinary allowed host, served by the dynamic route.
		protos::ateapi::EgressRule {
			http: Some(protos::ateapi::HttpRule {
				hostnames: vec!["localhost".to_owned()],
				ports: Some(protos::ateapi::Ports {
					all: None,
					numbers: vec![i32::from(provider_port)],
				}),
				..Default::default()
			}),
			..Default::default()
		},
	];
	let policy = Arc::new(StdMutex::new(EgressPolicy {
		rules: rules.clone(),
		..Default::default()
	}));
	let api = ateapimock::AteApiMock::new({
		let policy = policy.clone();
		move || ReplaceablePolicyHandler {
			policy: policy.clone(),
		}
	})
	.spawn()
	.await;
	let config = format!(
		r#"
frontendPolicies:
  connect:
    mode: tunnel
  substrateEgressActorResolution:
    host: {api}
gateways:
  egress:
    port: 15031
    bindAddress: 127.0.0.1
llm:
  gateways: llm-internal
  models:
  - name: gpt-5
    provider: openAI
    params:
      baseUrl: http://{provider}/v1
      apiKey: gateway-provider-key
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
"#,
		api = api.address,
		// A provider named by host, as a real one is: the upstream Host is then rewritten to it.
		provider = format_args!("localhost:{provider_port}"),
	);
	let gateway = crate::tests::llm::setup_local_llm_config(&config).await;
	let upstream_requests = || async { provider.received_requests().await.unwrap() };

	// A configured model is answered by the provider configured on the gateway, with the gateway's
	// own key in place of the actor's placeholder.
	let (status, body) = actor_tunnel_request(
		&gateway,
		EGRESS_BIND,
		80,
		actor_completions_request("gpt-5"),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["object"], "chat.completion", "{body}");
	let requests = upstream_requests().await;
	assert_eq!(requests.len(), 1);
	assert_eq!(requests[0].url.path(), "/v1/chat/completions");
	assert_eq!(
		requests[0].headers[header::AUTHORIZATION],
		"Bearer gateway-provider-key"
	);
	assert_eq!(requests[0].headers[header::HOST], "localhost");
	let upstream_body: Value = serde_json::from_slice(&requests[0].body).unwrap();
	assert_eq!(upstream_body["model"], "gpt-5");

	// Other hosts carry on: the dynamic route still dials the authorized name.
	let (status, body) = actor_tunnel_request(
		&gateway,
		EGRESS_BIND,
		provider_port,
		actor_get_request("localhost", "/other-host"),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let requests = upstream_requests().await;
	assert_eq!(requests.len(), 2);
	assert_eq!(requests[1].url.path(), "/other-host");
	// The dynamic route forwards what the actor sent, as before.
	assert_eq!(
		requests[1].headers[header::AUTHORIZATION],
		"Bearer sandbox-placeholder"
	);

	// An actor whose policy has no rule for `llm.internal` is denied by the egress policy itself.
	policy.lock().unwrap().rules = rules[1..].to_vec();
	let (status, body) = actor_tunnel_request(
		&gateway,
		EGRESS_BIND,
		80,
		actor_completions_request("gpt-5"),
	)
	.await;
	assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
	assert_eq!(body, "actor egress policy denied");
	assert_eq!(upstream_requests().await.len(), 2);
}

/// An MCP server over Streamable HTTP that answers `initialize` in plain JSON.
async fn mcp_server_mock() -> MockServer {
	let server = MockServer::start().await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(|request: &wiremock::Request| {
			let message: Value = serde_json::from_slice(&request.body).unwrap();
			if message.get("id").is_none() {
				return ResponseTemplate::new(202);
			}
			ResponseTemplate::new(200).set_body_json(json!({
				"jsonrpc": "2.0",
				"id": message["id"],
				"result": {
					"protocolVersion": message["params"]["protocolVersion"],
					"capabilities": {"tools": {}},
					"serverInfo": {"name": "mock", "version": "1"},
				},
			}))
		})
		.mount(&server)
		.await;
	server
}

/// An actor's MCP `initialize` request to `http://mcp.internal<path>`.
fn actor_mcp_initialize_request(path: &str) -> ::http::Request<Body> {
	::http::Request::builder()
		.method(Method::POST)
		.uri(path)
		.header(header::HOST, "mcp.internal")
		.header(header::AUTHORIZATION, "Bearer caller-token")
		.header(header::CONTENT_TYPE, "application/json")
		.header(header::ACCEPT, "application/json, text/event-stream")
		.body(Body::from(
			json!({
				"jsonrpc": "2.0",
				"id": 1,
				"method": "initialize",
				"params": {
					"protocolVersion": "2025-06-18",
					"capabilities": {},
					"clientInfo": {"name": "sandbox", "version": "1"},
				},
			})
			.to_string(),
		))
		.unwrap()
}

/// The config has the shape of the catalog additions merged into
/// Substrate's egress gateway config, without TLS, with test addresses, and with the MCP servers in
/// the file rather than in the config store.
///
/// The egress policy's host rule for `mcp.internal` is the only gate. Nothing here limits which
/// of the gateway's MCP servers an actor may call.
#[tokio::test]
async fn substrate_egress_serves_gateway_mcp_servers_to_actors_allowed_the_mcp_host() {
	const EGRESS_BIND: &str = "bind/15033";
	let alpha = mcp_server_mock().await;
	let rules = vec![protos::ateapi::EgressRule {
		http: Some(protos::ateapi::HttpRule {
			hostnames: vec!["mcp.internal".to_owned()],
			..Default::default()
		}),
		..Default::default()
	}];
	let policy = Arc::new(StdMutex::new(EgressPolicy {
		rules: rules.clone(),
		..Default::default()
	}));
	let api = ateapimock::AteApiMock::new({
		let policy = policy.clone();
		move || ReplaceablePolicyHandler {
			policy: policy.clone(),
		}
	})
	.spawn()
	.await;
	let config = format!(
		r#"
frontendPolicies:
  connect:
    mode: tunnel
  substrateEgressActorResolution:
    host: {api}
gateways:
  egress:
    port: 15033
    bindAddress: 127.0.0.1
mcp:
  gateways: mcp-internal
  endpoints:
  - path: /solo/mcp
    targets:
    - name: alpha
      mcp:
        host: http://localhost:{alpha}/mcp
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
  - name: mcp-internal
    hostname: mcp.internal
    protocol: HTTP
    routes: []
policies:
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
		alpha = alpha.address().port(),
	);
	let gateway = crate::tests::llm::setup_local_llm_config(&config).await;

	let initialize = |path: &'static str| {
		actor_tunnel_request(
			&gateway,
			EGRESS_BIND,
			80,
			actor_mcp_initialize_request(path),
		)
	};

	// The gateway dials the MCP server itself, by the server's own name.
	let (status, body) = initialize("/solo/mcp").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let requests = alpha.received_requests().await.unwrap();
	assert_eq!(requests.len(), 1);
	assert_eq!(requests[0].headers[header::HOST], "localhost");

	// A path no server is served under.
	let (status, body) = initialize("/absent/mcp").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

	// An actor whose policy has no rule for `mcp.internal` is denied by the egress policy itself.
	policy.lock().unwrap().rules = vec![];
	let (status, body) = initialize("/solo/mcp").await;
	assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
	assert_eq!(body, "actor egress policy denied");
	// The egress policy is a route policy, and no route matches a path no server is served
	// under. So this actor can tell which paths exist, but reaches none of them.
	let (status, body) = initialize("/absent/mcp").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
	assert_eq!(alpha.received_requests().await.unwrap().len(), 1);
}

/// An actor's egress policy that selects an actor certificate, and the issuer
/// of that certificate.
#[derive(Clone)]
struct ActorCertificatePolicyHandler {
	policy: EgressPolicy,
	ca: Arc<rcgen::Issuer<'static, rcgen::KeyPair>>,
	minted: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ateapimock::Handler for ActorCertificatePolicyHandler {
	async fn get_actor(
		&mut self,
		_request: &protos::ateapi::GetActorRequest,
	) -> Result<Actor, tonic::Status> {
		Ok(Actor {
			metadata: Some(ResourceMetadata {
				uid: "uid-1".to_owned(),
				..Default::default()
			}),
			status: Some(ActorStatus {
				state: ActorState::Running as i32,
				worker_assignment: None,
			}),
		})
	}

	async fn get_actor_egress_policy(
		&mut self,
		_request: &protos::ateapi::GetActorEgressPolicyRequest,
	) -> Result<EgressPolicy, tonic::Status> {
		Ok(self.policy.clone())
	}

	async fn mint_actor_certificate(
		&mut self,
		request: &protos::ateapi::MintActorCertificateRequest,
	) -> Result<protos::ateapi::MintActorCertificateResponse, tonic::Status> {
		let actor = request.actor.as_ref().unwrap();
		let mut csr = rcgen::CertificateSigningRequestParams::from_der(
			&request.certificate_signing_request.as_slice().into(),
		)
		.unwrap();
		csr.params.subject_alt_names.push(rcgen::SanType::URI(
			format!(
				"spiffe://substrate-actor.local/actor/{}/{}",
				actor.atespace, actor.name
			)
			.try_into()
			.unwrap(),
		));
		csr.params.not_before = std::time::SystemTime::now().into();
		csr.params.not_after = csr.params.not_before + Duration::from_secs(3600);
		csr.params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
		self.minted.fetch_add(1, Ordering::SeqCst);
		Ok(protos::ateapi::MintActorCertificateResponse {
			actor_certificates: vec![csr.signed_by(&self.ca).unwrap().der().to_vec()],
		})
	}
}

/// An actor may call `https://mcp.internal`, which the gateway intercepts, and
/// its policy may select a client certificate for that name. The certificate is for a connection
/// to the name the actor called. The gateway serves that name itself and opens no such
/// connection, so it never asks for the certificate.
///
/// The MCP server here is plain HTTP. A call that carried the certificate would be refused before
/// it is dialed, because a client certificate needs TLS to the upstream.
#[cfg(feature = "crypto-aws-lc")]
#[tokio::test]
async fn substrate_egress_selects_no_client_certificate_for_gateway_mcp_servers() {
	const EGRESS_BIND: &str = "bind/15037";
	let alpha = mcp_server_mock().await;
	let mut ca_params = rcgen::CertificateParams::default();
	ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
	let minted = Arc::new(AtomicUsize::new(0));
	let handler = ActorCertificatePolicyHandler {
		policy: EgressPolicy {
			rules: vec![protos::ateapi::EgressRule {
				https: Some(protos::ateapi::HttpsRule {
					hostnames: vec!["mcp.internal".to_owned()],
					ports: None,
					effects: None,
					tls_effects: Some(protos::ateapi::HttpsUpstreamTlsEffects {
						client_certificate: Some(protos::ateapi::ClientCertificateSource {
							source: Some(
								protos::ateapi::client_certificate_source::Source::ActorCertificate(
									protos::ateapi::ActorClientCertificateSource {
										key_type: protos::ateapi::ActorCertificateKeyType::EcdsaP384.into(),
									},
								),
							),
						}),
					}),
				}),
				..Default::default()
			}],
			..Default::default()
		},
		ca: Arc::new(rcgen::Issuer::new(
			ca_params,
			rcgen::KeyPair::generate().unwrap(),
		)),
		minted: minted.clone(),
	};
	let api = ateapimock::AteApiMock::new(move || handler.clone())
		.spawn()
		.await;
	let config = format!(
		r#"
frontendPolicies:
  connect:
    mode: tunnel
  substrateEgressActorResolution:
    host: {api}
gateways:
  egress:
    port: 15037
    bindAddress: 127.0.0.1
mcp:
  gateways: mcp-internal
  endpoints:
  - path: /solo/mcp
    targets:
    - name: alpha
      mcp:
        host: http://localhost:{alpha}/mcp
binds:
- mode: internal
  protocol: AUTO
  listeners:
  - name: mcp-internal
    hostname: mcp.internal
    protocol: HTTPS
    tls:
      cert: {certs}/cert.pem
      key: {certs}/key.pem
    routes: []
policies:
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
    substrateEgress: 
      host: {api}
"#,
		api = api.address,
		alpha = alpha.address().port(),
		certs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/mcp-tls/certs"),
	);
	let gateway = crate::tests::llm::setup_local_llm_config(&config).await;

	let io = actor_tunnel(&gateway, EGRESS_BIND, 443).await;
	// The gateway's test certificate is not issued for the name the actor calls.
	let tls: agentgateway::http::backendtls::BackendTLS =
		agentgateway::http::backendtls::ResolvedBackendTLS {
			root: Some(include_bytes!("../../../../examples/mcp-tls/certs/ca-cert.pem").to_vec()),
			insecure_host: true,
			alpn: Some(vec!["http/1.1".to_owned()]),
			..Default::default()
		}
		.try_into()
		.unwrap();
	let io = tokio_rustls::TlsConnector::from(tls.base_config().config)
		.connect("mcp.internal".try_into().unwrap(), io)
		.await
		.unwrap();
	let (status, _, body) = actor_exchange(io, actor_mcp_initialize_request("/solo/mcp")).await;

	assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
	assert_eq!(alpha.received_requests().await.unwrap().len(), 1);
	assert_eq!(minted.load(Ordering::SeqCst), 0);
}
