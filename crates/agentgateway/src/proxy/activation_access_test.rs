use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use tokio::io::AsyncWriteExt;

use super::*;
use crate::http::ext_authz::proto;
use crate::test_helpers::{MockInstance, extauthmock};
use crate::types::agent::{HostRedirectOverride, PolicyPhase, TrafficPolicy};
use crate::types::loadbalancer::hash_affinity_key;

const REWRITTEN_HOST: &str = "rewritten.example.com";

#[derive(Clone)]
struct CountingAuthz {
	calls: Arc<AtomicUsize>,
	allow: bool,
	gate: Option<GateHandle>,
}

#[async_trait::async_trait]
impl extauthmock::Handler for CountingAuthz {
	async fn check(
		&mut self,
		_request: &proto::CheckRequest,
	) -> Result<proto::CheckResponse, tonic::Status> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		if let Some(gate) = &self.gate {
			gate.park().await;
		}
		if !self.allow {
			return extauthmock::deny_response(proto::StatusCode::Forbidden, "denied");
		}
		let headers = [("x-ext-authz", "allowed"), ("host", REWRITTEN_HOST)]
			.map(|(key, value)| proto::HeaderValueOption {
				header: Some(proto::HeaderValue {
					key: key.into(),
					value: value.into(),
					raw_value: vec![],
				}),
				..Default::default()
			})
			.to_vec();
		extauthmock::allow_response(Some(proto::check_response::HttpResponse::OkResponse(
			proto::OkHttpResponse {
				headers,
				..Default::default()
			},
		)))
	}
}

fn backend_rbac_policy() -> TargetedPolicy {
	let rule: crate::http::authorization::RuleSet =
		serde_json::from_value(json!({"rules": ["request.headers['x-allow'] == 'yes'"]})).unwrap();
	backend_policy(
		"backend-rbac",
		service_target(Some(PORT)),
		BackendTrafficPolicy::Authorization(crate::types::agent::Authorization(Arc::new(rule))),
	)
}

const RESPONSE_HEADER: (&str, &str) = ("x-backend-policy", "applied");

fn response_header_policy() -> TargetedPolicy {
	let (name, value) = RESPONSE_HEADER;
	let modifier: crate::http::filters::HeaderModifier =
		serde_json::from_value(json!({"add": {name: value}})).unwrap();
	backend_policy(
		"backend-resp-hdr",
		service_target(Some(PORT)),
		BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(modifier)),
	)
}

fn assert_denied(resp: &crate::http::Response) {
	assert_eq!(resp.status(), StatusCode::FORBIDDEN);
	assert_eq!(resp.headers()[RESPONSE_HEADER.0], RESPONSE_HEADER.1);
}

async fn ext_authz_harness(
	allow: bool,
	with_activation: bool,
	gate: Option<GateHandle>,
) -> (Harness, Arc<AtomicUsize>, MockInstance) {
	let calls = Arc::new(AtomicUsize::new(0));
	let handler = CountingAuthz {
		calls: calls.clone(),
		allow,
		gate,
	};
	let srv = extauthmock::ExtAuthMock::new(move || handler.clone())
		.spawn()
		.await;
	let ext: crate::http::ext_authz::ExtAuthz = serde_json::from_value(json!({
		"host": srv.address.to_string(),
		"protocol": {"grpc": {}},
	}))
	.unwrap();
	let mut policies = vec![
		response_header_policy(),
		backend_policy(
			"backend-ext-authz",
			service_target(Some(PORT)),
			BackendTrafficPolicy::ExtAuthz(Arc::new(ext.with_configured_cache_store())),
		),
	];
	if with_activation {
		policies.push(activation_policy(policy(Duration::from_secs(30), 1)));
	}
	let mut h = Harness::with_policies(policies, simple_mock().await);
	h.t = h.t.with_connect_enabled();
	(h, calls, srv)
}

async fn connect_response(h: &mut Harness) -> String {
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
	conn
		.write_all(b"CONNECT checkout:80 HTTP/1.1\r\nHost: checkout:80\r\n\r\n")
		.await
		.unwrap();
	read_http_head(&mut conn).await
}

async fn assert_cold_http_and_connect_denied(h: &mut Harness) {
	let request = send_request(h.client(), Method::GET, "http://checkout/");
	let denied = tokio::time::timeout(Duration::from_secs(5), request)
		.await
		.expect("a denied request must not hold");
	assert_denied(&denied);

	let head = connect_response(h).await;
	assert!(head.starts_with("HTTP/1.1 403"), "{head}");
	let want = format!("{}: {}", RESPONSE_HEADER.0, RESPONSE_HEADER.1);
	assert!(head.contains(&want), "{head}");
	assert_eq!((h.pending(), h.held()), (0, 0));
	h.assert_no_outcomes();
}

#[tokio::test]
async fn denied_requests_never_hold() {
	let mut h = Harness::with_policies(
		vec![
			activation_policy(policy(Duration::from_secs(30), 1)),
			backend_rbac_policy(),
			response_header_policy(),
		],
		simple_mock().await,
	);
	h.t = h.t.with_connect_enabled();
	assert_cold_http_and_connect_denied(&mut h).await;

	let (mut h, calls, _srv) = ext_authz_harness(false, true, None).await;
	assert_cold_http_and_connect_denied(&mut h).await;
	assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn allowed_request_is_authorized_once_before_holding() {
	let (mut h, calls, _srv) = ext_authz_harness(true, true, None).await;
	let held = h.spawn_get();
	h.wait_for_pending(1).await;
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	h.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	let received = h.mock().received_requests().await.unwrap();
	assert_eq!(received.len(), 1);
	assert_eq!(received[0].headers["x-ext-authz"], "allowed");
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn warm_request_publishes_no_demand_during_ext_authz() {
	let (mut gate, handle) = Gate::new();
	let (mut h, _calls, _srv) = ext_authz_harness(false, true, Some(handle)).await;
	h.sync(true);
	let client = h.client();
	let req =
		tokio::spawn(async move { send_request(client, Method::GET, "http://checkout/").await });
	gate.wait_reached("ext_authz").await;
	assert_eq!((h.pending(), h.active()), (0, 0));

	gate.release_one();
	assert_denied(&req.await.unwrap());
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_no_outcomes();
}

#[tokio::test]
async fn services_without_activation_keep_policy_order() {
	let (mut h, calls, _srv) = ext_authz_harness(false, false, None).await;
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	let head = connect_response(&mut h).await;
	assert!(head.starts_with("HTTP/1.1 503"), "{head}");
	assert_eq!(calls.load(Ordering::SeqCst), 0);

	h.sync(true);
	assert_denied(&send_request(h.client(), Method::GET, "http://checkout/").await);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}

const SESSION_HEADER: &str = "x-ext-authz";

fn session_affinity_policy() -> TargetedPolicy {
	let affinity: crate::http::sessionaffinity::Policy = serde_json::from_value(json!({
		"source": format!("request.headers['{SESSION_HEADER}']"),
	}))
	.unwrap();
	backend_policy(
		"session-affinity",
		service_target(Some(PORT)),
		BackendTrafficPolicy::SessionAffinity(affinity),
	)
}

fn sticky_port(h: &Harness, session: &str) -> u16 {
	let svc = h.service();
	let inputs = h.inputs();
	let discovery = inputs.stores.read_discovery();
	let key = Some(hash_affinity_key(session.as_bytes()));
	let (endpoint, _, _) = svc
		.endpoints
		.select_endpoint_with_affinity(&discovery.workloads, &svc, PORT, None, key)
		.unwrap();
	endpoint.port[&PORT]
}

fn forwarded_host_policy() -> TargetedPolicy {
	TargetedPolicy {
		key: "forwarded-host".into(),
		name: None,
		creation_timestamp: 0,
		target: PolicyTarget::Route(basic_named_route("unused".into()).name),
		inheritance: Default::default(),
		policy: (
			TrafficPolicy::HostRewrite(HostRedirectOverride::None),
			PolicyPhase::Route,
		)
			.into(),
	}
}

async fn assert_proxied(h: &mut Harness, head: String, cold: bool, endpoints: Vec<LocalWorkload>) {
	let initial = if cold { vec![] } else { endpoints.clone() };
	h.sync_discovery(vec![service()], initial);
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
	conn.write_all(head.as_bytes()).await.unwrap();
	if cold {
		h.wait_for_pending(1).await;
		h.sync_discovery(vec![service()], endpoints);
	}
	let response = read_http_head(&mut conn).await;
	assert!(response.starts_with("HTTP/1.1 200"), "{response}");
	if head.starts_with("CONNECT") {
		conn
			.write_all(b"GET / HTTP/1.1\r\nHost: checkout\r\n\r\n")
			.await
			.unwrap();
		let response = read_http_head(&mut conn).await;
		assert!(response.starts_with("HTTP/1.1 200"), "{response}");
	}
}

#[rstest::rstest]
#[tokio::test]
async fn session_affinity_ignores_ext_authz_header_mutation(
	#[values("GET /", "CONNECT checkout:80")] request: &str,
	#[values(false, true)] cold: bool,
) {
	let (mut h, calls, _srv) = ext_authz_harness(true, true, None).await;
	h.t.with_policy(session_affinity_policy());
	let other = simple_mock().await;
	let endpoints = vec![
		workload("first", PORT, *h.mock().address()),
		workload("second", PORT, *other.address()),
	];
	h.sync_discovery(vec![service()], endpoints.clone());
	let mutated = sticky_port(&h, "allowed");
	let session = (0..64)
		.map(|i| format!("session-{i}"))
		.find(|session| sticky_port(&h, session) != mutated)
		.unwrap();
	let sticky = sticky_port(&h, &session);

	let head =
		format!("{request} HTTP/1.1\r\nHost: checkout:80\r\n{SESSION_HEADER}: {session}\r\n\r\n");
	assert_proxied(&mut h, head, cold, endpoints).await;

	assert_eq!(calls.load(Ordering::SeqCst), 1);
	for mock in [h.mock(), &other] {
		let port = mock.address().port();
		let received = mock.received_requests().await.unwrap();
		assert_eq!(received.len(), usize::from(port == sticky), "port {port}");
		if !request.starts_with("CONNECT") {
			assert!(
				received
					.iter()
					.all(|r| r.headers[SESSION_HEADER] == "allowed")
			);
		}
	}
}

#[rstest::rstest]
#[tokio::test]
async fn wildcard_workload_target_ignores_ext_authz_host_rewrite(
	#[values("GET /", "CONNECT checkout.localhost:80")] request: &str,
	#[values(false, true)] cold: bool,
) {
	let (mut h, calls, _srv) = ext_authz_harness(true, true, None).await;
	h.t.with_policy(forwarded_host_policy());
	let mut wildcard = workload("wildcard", PORT, *h.mock().address());
	wildcard.workload.workload_ips.clear();
	wildcard.workload.hostname = "*.localhost".into();

	let head = format!("{request} HTTP/1.1\r\nHost: checkout.localhost:80\r\n\r\n");
	assert_proxied(&mut h, head, cold, vec![wildcard]).await;

	assert_eq!(calls.load(Ordering::SeqCst), 1);
	let received = h.mock().received_requests().await.unwrap();
	assert_eq!(received.len(), 1);
	if !request.starts_with("CONNECT") {
		assert_eq!(received[0].headers["host"], REWRITTEN_HOST);
	}
}
