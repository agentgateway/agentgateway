use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use reqwest::StatusCode;
use tokio::task::JoinHandle;

use super::*;
use crate::mcp::mergestream::Messages;
use crate::mcp::upstream::{IncomingRequestContext, UpstreamError};
use crate::proxy::activation::tests::{
	Gate, Harness, PORT, activation_policy, backend_policy, policy, rebuilt_service, serve_upstream,
	service, service_key, service_target, targeted_activation_policy, workload,
};
use crate::proxy::activation::{ActivationOutcome, Policy};
use crate::proxy::{ProxyError, dtrace};
use crate::store::{BackendPolicies, LocalWorkload};
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallLabels, OutboundCallSubtype};
use crate::types::agent::{
	Backend, BackendWithPolicies, McpBackend, McpListCache, McpTargetSpec, ResourceName,
	SimpleBackend, SimpleBackendReference, SseTargetSpec, StreamableHTTPTargetSpec, Target,
};
use crate::types::discovery::{Service, Workload};

const LONG: Duration = Duration::from_secs(30);
const FAST: Duration = Duration::from_secs(5);

fn service_reference() -> SimpleBackendReference {
	SimpleBackendReference::Service {
		name: service_key(),
		port: PORT,
	}
}

fn target_spec(backend: SimpleBackendReference, sse: bool) -> McpTargetSpec {
	if sse {
		let path = "/sse".to_string();
		McpTargetSpec::Sse(SseTargetSpec { backend, path })
	} else {
		let path = "/mcp".to_string();
		McpTargetSpec::Mcp(StreamableHTTPTargetSpec { backend, path })
	}
}

fn service_spec(sse: bool) -> McpTargetSpec {
	target_spec(service_reference(), sse)
}

fn mcp_harness(
	policies: Vec<TargetedPolicy>,
	targets: Vec<(&str, McpTargetSpec)>,
	stateful: bool,
	failure_mode: FailureMode,
) -> Harness {
	let list_cache = McpListCache {
		ttl: Duration::from_secs(60),
		key: Arc::new(crate::cel::Expression::new_strict("'all'").unwrap()),
	};
	let targets = targets.into_iter().map(|(name, spec)| {
		Arc::new(crate::types::agent::McpTarget {
			name: name.into(),
			condition: None,
			spec,
			list_cache: Some(list_cache.clone()),
			list_responses: Default::default(),
		})
	});
	let backend = Backend::MCP(
		ResourceName::new("mcp".into(), "".into()),
		McpBackend {
			targets: targets.collect(),
			stateful,
			prefix_mode: Default::default(),
			failure_mode,
			session_idle_ttl: crate::mcp::DEFAULT_SESSION_IDLE_TTL,
			sse_keep_alive: None,
			dns_rebinding_protection: false,
			server: None,
		},
	);
	let unused_upstream = SocketAddr::from(([127, 0, 0, 1], 1));
	let mut h = Harness::with_upstream(policies, unused_upstream);
	h.t = h
		.t
		.with_raw_backend(BackendWithPolicies::from(backend))
		.with_route(basic_named_route("/mcp".into()));
	h
}

fn single_target(policies: Vec<TargetedPolicy>, spec: McpTargetSpec, stateful: bool) -> Harness {
	mcp_harness(
		policies,
		vec![("mcp", spec)],
		stateful,
		FailureMode::FailClosed,
	)
}

fn activated(max_wait: Duration, max_pending_requests: u32) -> Vec<TargetedPolicy> {
	vec![activation_policy(policy(max_wait, max_pending_requests))]
}

fn activated_route(max_wait: Duration) -> Vec<TargetedPolicy> {
	let route = PolicyTarget::Route(basic_named_route("/mcp".into()).name);
	let activation = policy(max_wait, 4);
	vec![targeted_activation_policy("route", route, activation)]
}

fn fail_open_with_cold_target(
	policies: Vec<TargetedPolicy>,
	warm: SocketAddr,
	stateful: bool,
	sse: bool,
) -> Harness {
	let warm = SimpleBackendReference::InlineBackend(Target::Address(warm));
	mcp_harness(
		policies,
		vec![
			("warm", target_spec(warm, false)),
			("cold", service_spec(sse)),
		],
		stateful,
		FailureMode::FailOpen,
	)
}

async fn wait_for_mcp_response_headers(h: &Harness) {
	let labels = OutboundCallLabels {
		kind: OutboundCallKind::Primary,
		subtype: OutboundCallSubtype::Mcp,
	};
	h.wait_for("the response headers", |h| {
		let calls = &h.inputs().metrics.upstream_call_duration;
		calls.get(&labels).is_some()
	})
	.await;
}

fn remove_activation(h: &Harness) {
	let stores = &h.inputs().stores;
	stores.binds.write().remove_policy("activation".into());
}

fn drain(h: &mut Harness, mut draining: LocalWorkload, replacement: SocketAddr) {
	draining.workload.capacity = 0;
	let replacement = workload("replacement", PORT, replacement);
	h.sync_discovery(vec![service()], vec![draining, replacement]);
}

fn hostname_workload(port: u16) -> LocalWorkload {
	let mut wl = workload("hostname", PORT, SocketAddr::from(([127, 0, 0, 1], port)));
	wl.workload = Workload {
		workload_ips: vec![],
		hostname: "localhost".into(),
		..wl.workload
	};
	wl
}

async fn post(
	io: SocketAddr,
	session: Option<String>,
	body: serde_json::Value,
) -> reqwest::Response {
	let mut req = mcp_json_post(&reqwest::Client::new(), &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2025-06-18");
	if let Some(session) = session {
		req = req.header("mcp-session-id", session);
	}
	req.send().await.unwrap()
}

fn session_id(response: &reqwest::Response) -> String {
	let id = response.headers()["mcp-session-id"].to_str().unwrap();
	id.to_string()
}

fn initialize_result(request: &serde_json::Value) -> serde_json::Value {
	let server = serde_json::json!({"name": "mock", "version": "1"});
	let result = serde_json::json!({
		"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": server,
	});
	serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
}

fn list_tools_body() -> serde_json::Value {
	serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
}

fn initialized_body() -> serde_json::Value {
	serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
}

fn ping_body() -> serde_json::Value {
	serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "ping"})
}

fn call_tool_body(name: &str) -> serde_json::Value {
	let params = serde_json::json!({"name": name, "arguments": {}});
	serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params})
}

async fn assert_tools_listed(response: reqwest::Response) {
	assert_eq!(response.status(), StatusCode::OK);
	let message = read_response_message(response).await;
	let tools = message["result"]["tools"].as_array().expect("tools");
	assert!(!tools.is_empty(), "{message}");
}

async fn assert_unavailable(response: reqwest::Response, id: serde_json::Value) {
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	let error = read_response_message(response).await;
	assert_eq!(error["id"], id, "{error}");
}

#[rstest::rstest]
#[tokio::test]
async fn new_session_wakes_service_and_lost_session_fails_fast(
	#[values(false, true)] sse: bool,
	#[values(false, true)] hostname: bool,
) {
	let (mock, lost) = if sse {
		(mock_sse_server().await, StatusCode::INTERNAL_SERVER_ERROR)
	} else {
		let mock = mock_streamable_http_server(true).await;
		(mock, StatusCode::NOT_FOUND)
	};
	let mut h = single_target(activated(LONG, 4), service_spec(sse), true);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	for wakes in 1..=2 {
		let init = tokio::spawn(post(io, None, mcp_initialize_body()));
		h.wait_for_pending(1).await;
		if hostname {
			let endpoint = hostname_workload(mock.addr.port());
			h.sync_discovery(vec![rebuilt_service()], vec![endpoint]);
		} else {
			h.sync_discovery(vec![service()], vec![workload("pod", PORT, mock.addr)]);
		}
		let init = init.await.unwrap();
		assert_eq!(init.status(), StatusCode::OK);
		let session = session_id(&init);
		let list = || post(io, Some(session.clone()), list_tools_body());
		assert_tools_listed(list().await).await;

		h.sync(false);
		let stale = tokio::time::timeout(FAST, list()).await;
		assert_eq!(stale.expect("a lost session must not hold").status(), lost);
		let delete = reqwest::Client::new()
			.delete(format!("http://{io}/mcp"))
			.header("mcp-session-id", session)
			.send();
		let deleted = tokio::time::timeout(FAST, delete).await;
		deleted.expect("DELETE must not hold").unwrap();
		assert_eq!(h.pending(), 0);
		h.assert_only_outcome(ActivationOutcome::Dispatched, wakes);
	}
}

#[tokio::test]
async fn failed_holds_return_their_own_status() {
	let policies = activated(Duration::from_millis(500), 1);
	let mut h = single_target(policies, service_spec(false), true);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let send = || post(io, None, mcp_initialize_body());
	let first = tokio::spawn(send());
	h.wait_for_pending(1).await;
	let overflow = send().await;
	assert_eq!(overflow.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);

	assert_unavailable(first.await.unwrap(), 1.into()).await;
	assert_eq!(h.outcomes(ActivationOutcome::MaxWait), 1);

	h.t
		.attach_route_policy(serde_json::json!({"timeout": {"requestTimeout": "50ms"}}))
		.await;
	let timed_out = send().await;
	assert_eq!(timed_out.status(), StatusCode::GATEWAY_TIMEOUT);
	assert_eq!(h.outcomes(ActivationOutcome::RequestDeadline), 1);
	assert_eq!(h.pending(), 0);
}

#[rstest::rstest]
#[case::every_target(list_tools_body())]
#[case::addressed_target(call_tool_body("echo"))]
#[tokio::test]
async fn failed_stateless_handshake_echoes_the_request_id(
	#[case] mut body: serde_json::Value,
	#[values(serde_json::json!(42), serde_json::json!("req-42"))] id: serde_json::Value,
	#[values(false, true)] endpoint_lost: bool,
) {
	let (mut gate, handle) = Gate::new();
	let initialize = move |axum::Json(request): axum::Json<serde_json::Value>| async move {
		handle.park().await;
		let body = initialize_result(&request);
		([("mcp-session-id", "lost")], axum::Json(body))
	};
	let router = axum::Router::new().route("/mcp", axum::routing::post(initialize));
	let addr = serve_upstream(router).await;

	let (max_wait, expired) = if endpoint_lost {
		(LONG, 0)
	} else {
		(Duration::from_millis(100), 1)
	};
	let mut h = single_target(activated(max_wait, 1), service_spec(false), false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	if endpoint_lost {
		h.sync_discovery(vec![service()], vec![workload("pod", PORT, addr)]);
	}
	body["id"] = id.clone();
	let sent = tokio::spawn(post(io, None, body));
	if endpoint_lost {
		gate.wait_reached("initialize must arrive").await;
		h.sync(false);
		gate.release_one();
	}
	assert_unavailable(sent.await.unwrap(), id).await;
	h.assert_only_outcome(ActivationOutcome::MaxWait, expired);
}

#[tokio::test]
async fn cancelled_stateless_hold_deletes_the_session_of_a_warm_target() {
	let initialize = |axum::Json(request): axum::Json<serde_json::Value>| async move {
		let headers = [
			("content-type", "text/event-stream"),
			("mcp-session-id", "warm"),
		];
		(
			headers,
			format!("data: {}\n\n", initialize_result(&request)),
		)
	};
	let (deleted_tx, mut deleted) = tokio::sync::mpsc::unbounded_channel();
	let delete = move |headers: http::HeaderMap| async move {
		deleted_tx.send(headers["mcp-session-id"].clone()).unwrap();
	};
	let methods = axum::routing::post(initialize).delete(delete);
	let warm = serve_upstream(axum::Router::new().route("/mcp", methods)).await;

	let h = fail_open_with_cold_target(activated(LONG, 4), warm, false, false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let list = tokio::spawn(post(io, None, list_tools_body()));
	h.wait_for_pending(1).await;
	wait_for_mcp_response_headers(&h).await;
	assert!(deleted.try_recv().is_err());

	list.abort();
	h.wait_for_pending(0).await;
	assert_eq!(h.held(), 0);
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);
	let session = tokio::time::timeout(FAST, deleted.recv()).await;
	let session = session.expect("DELETE must reach the warm target").unwrap();
	assert_eq!(session, "warm");
}

#[rstest::rstest]
#[case::replicas(|a: SocketAddr, b: SocketAddr| (
	service(),
	vec![workload("a", PORT, a), workload("b", PORT, b)],
))]
#[case::hostname(|a: SocketAddr, _| (service(), vec![hostname_workload(a.port())]))]
#[case::service_target_port(|a: SocketAddr, _| {
	let mut endpoint = workload("a", PORT, a);
	endpoint.services.values_mut().for_each(HashMap::clear);
	let svc = Service {
		ports: HashMap::from([(PORT, a.port())]),
		..service()
	};
	(svc, vec![endpoint])
})]
#[tokio::test]
async fn stateless_handshake_reaches_one_endpoint(
	#[case] discovery: impl Fn(SocketAddr, SocketAddr) -> (Service, Vec<LocalWorkload>),
) {
	let (a, b) = (
		mock_streamable_http_server(true).await,
		mock_streamable_http_server(true).await,
	);
	let mut h = single_target(activated(LONG, 4), service_spec(false), false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let held = tokio::spawn(post(io, None, list_tools_body()));
	h.wait_for_pending(1).await;
	let (svc, endpoints) = discovery(a.addr, b.addr);
	h.sync_discovery(vec![svc], endpoints);
	assert_tools_listed(held.await.unwrap()).await;
	for _ in 0..10 {
		assert_tools_listed(post(io, None, list_tools_body()).await).await;
	}
	h.wait_for("demand release", |h| h.pending() == 0).await;
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

async fn open_legacy_sse(io: SocketAddr) -> (impl futures_util::Stream, String) {
	let stream = reqwest::Client::new()
		.get(format!("http://{io}/sse"))
		.header("accept", "text/event-stream")
		.send();
	let mut events = sse_stream::SseStream::from_bytes_stream(stream.await.unwrap().bytes_stream());
	let endpoint = events.next().await.unwrap().unwrap().data.unwrap();
	(events, format!("http://{io}{endpoint}"))
}

async fn post_legacy_sse(url: String, body: serde_json::Value) -> StatusCode {
	let req = mcp_json_post(&reqwest::Client::new(), &url, &body);
	req.send().await.unwrap().status()
}

async fn assert_legacy_sse_session_lost(h: &mut Harness, url: String) {
	h.sync(false);
	let lost = tokio::time::timeout(FAST, post_legacy_sse(url, list_tools_body())).await;
	let lost = lost.expect("a lost session must not hold");
	assert_eq!(lost, StatusCode::NOT_FOUND);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 0);
}

async fn assert_legacy_sse_accepts(url: &str, body: serde_json::Value) {
	let status = post_legacy_sse(url.to_string(), body).await;
	assert_eq!(status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn stateless_legacy_sse_session_without_upstream_id_follows_replaced_endpoint() {
	let (a, b) = (
		mock_streamable_http_server(false).await,
		mock_streamable_http_server(false).await,
	);
	let mut h = single_target(activated(LONG, 4), service_spec(false), false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let (_events, url) = open_legacy_sse(io).await;
	for pod in [a.addr, b.addr] {
		h.sync_discovery(vec![service()], vec![workload("pod", PORT, pod)]);
		assert_legacy_sse_accepts(&url, list_tools_body()).await;
	}
	assert_legacy_sse_session_lost(&mut h, url).await;
}

#[rstest::rstest]
#[case::upstream_session_id(false)]
#[case::upstream_stream(true)]
#[tokio::test]
async fn stateless_legacy_sse_session_stays_on_the_replica_of_its_upstream_session(
	#[case] sse: bool,
	#[values(false, true)] activation_removed: bool,
) {
	let ((a, requests), b) = if sse {
		let a = (mock_sse_server().await, HeaderCapture::default());
		(a, mock_sse_server().await)
	} else {
		let a = mock_streamable_http_server_with_capture(true).await;
		(a, mock_streamable_http_server(true).await)
	};
	let mut h = single_target(activated(LONG, 4), service_spec(sse), false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let (events, url) = open_legacy_sse(io).await;
	let init = tokio::spawn(post_legacy_sse(url.clone(), mcp_initialize_body()));
	h.wait_for_pending(1).await;
	let ping = post_legacy_sse(url.clone(), ping_body()).await;
	assert_eq!(ping, StatusCode::SERVICE_UNAVAILABLE);
	let replica = workload("replica", PORT, a.addr);
	h.sync_discovery(vec![service()], vec![replica.clone()]);
	assert_eq!(init.await.unwrap(), StatusCode::ACCEPTED);
	drain(&mut h, replica, b.addr);
	if activation_removed {
		remove_activation(&h);
	}
	for body in [initialized_body(), list_tools_body(), list_tools_body()] {
		assert_legacy_sse_accepts(&url, body).await;
	}
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	let received = requests.lock().unwrap().len();
	drop(events);
	if !sse {
		h.wait_for("DELETE on the replica that issued the session", |_| {
			requests.lock().unwrap().len() > received
		})
		.await;
	}
}

#[tokio::test]
async fn stateless_legacy_sse_session_moves_to_the_replica_that_issued_its_upstream_id() {
	let (a, b) = (
		mock_streamable_http_server(true).await,
		mock_streamable_http_server(true).await,
	);
	let mut h = single_target(activated(LONG, 4), service_spec(false), false);
	let replica = workload("replica", PORT, a.addr);
	h.sync_discovery(vec![service()], vec![workload("early", PORT, b.addr)]);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let (_events, url) = open_legacy_sse(io).await;
	post_legacy_sse(url.clone(), ping_body()).await;
	h.sync_discovery(vec![service()], vec![replica.clone()]);
	assert_legacy_sse_accepts(&url, mcp_initialize_body()).await;
	drain(&mut h, replica, b.addr);
	for body in [initialized_body(), list_tools_body()] {
		assert_legacy_sse_accepts(&url, body).await;
	}
}

#[rstest::rstest]
#[tokio::test]
async fn stateless_legacy_sse_session_is_unknown_after_scale_to_zero(
	#[values(false, true)] activation_removed: bool,
) {
	let mock = mock_streamable_http_server(true).await;
	let mut h = single_target(activated(LONG, 4), service_spec(false), false);
	h.sync_discovery(vec![service()], vec![workload("pod", PORT, mock.addr)]);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let (_events, url) = open_legacy_sse(io).await;
	assert_legacy_sse_accepts(&url, mcp_initialize_body()).await;
	if activation_removed {
		remove_activation(&h);
	}
	assert_legacy_sse_session_lost(&mut h, url).await;
}

#[rstest::rstest]
#[case::stateless(false, 3)]
#[case::legacy_sse_initialize(true, 2)]
#[tokio::test]
async fn fail_open_phases_share_one_max_wait(#[case] legacy_sse: bool, #[case] phases: u64) {
	let warm = mock_streamable_http_server(true).await;
	let max_wait = Duration::from_secs(1);
	let h = fail_open_with_cold_target(activated(max_wait, 4), warm.addr, legacy_sse, false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let (_events, url) = open_legacy_sse(io).await;
	let start = std::time::Instant::now();
	if legacy_sse {
		assert_legacy_sse_accepts(&url, mcp_initialize_body()).await;
	} else {
		assert_tools_listed(post(io, None, list_tools_body()).await).await;
	}
	let elapsed = start.elapsed();
	assert!(
		(max_wait..max_wait * 2).contains(&elapsed),
		"{phases} phases took {elapsed:?}"
	);
	h.assert_only_outcome(ActivationOutcome::MaxWait, phases);
}

#[tokio::test]
async fn fail_open_cold_service_gets_its_own_max_wait_after_another_expired() {
	let (upstream, requests) = mock_streamable_http_server_with_capture(false).await;
	let down = Service {
		name: "down".into(),
		hostname: "down.apps.svc.cluster.local".into(),
		..service()
	};
	let down_reference = SimpleBackendReference::Service {
		name: down.namespaced_hostname(),
		port: PORT,
	};
	let max_wait = Duration::from_secs(1);
	let mut h = mcp_harness(
		activated_route(max_wait),
		vec![
			("down", target_spec(down_reference, false)),
			("up", service_spec(false)),
		],
		false,
		FailureMode::FailOpen,
	);
	let services = vec![service(), down];
	let endpoint = workload("pod", PORT, upstream.addr);
	h.sync_discovery(services.clone(), vec![endpoint.clone()]);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let start = std::time::Instant::now();
	let list = tokio::spawn(post(io, None, list_tools_body()));
	h.wait_for("initialize on the warm Service", |_| {
		!requests.lock().unwrap().is_empty()
	})
	.await;
	h.sync_discovery(services.clone(), vec![]);
	h.wait_for_pending(1).await;
	assert!(start.elapsed() >= max_wait);
	h.sync_discovery(services, vec![endpoint]);
	assert_tools_listed(list.await.unwrap()).await;
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[rstest::rstest]
#[case::streamable(false)]
#[case::sse(true)]
#[tokio::test]
async fn fail_open_session_does_not_hold_again_for_a_cold_target(#[case] sse: bool) {
	let warm = mock_streamable_http_server(true).await;
	let max_wait = Duration::from_secs(1);
	let h = fail_open_with_cold_target(activated(max_wait, 4), warm.addr, true, sse);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let init = post(io, None, mcp_initialize_body()).await;
	assert_eq!(init.status(), StatusCode::OK);
	let session = session_id(&init);
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);

	let initialized = post(io, Some(session.clone()), initialized_body()).await;
	assert_eq!(initialized.status(), StatusCode::ACCEPTED);
	let stream = reqwest::Client::new()
		.get(format!("http://{io}/mcp"))
		.header("accept", "text/event-stream")
		.header("mcp-session-id", &session)
		.send();
	assert_eq!(stream.await.unwrap().status(), StatusCode::OK);
	let cold = post(io, Some(session.clone()), call_tool_body("cold_echo")).await;
	assert_unavailable(cold, 1.into()).await;
	assert_tools_listed(post(io, Some(session), list_tools_body()).await).await;
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
}

#[tokio::test]
async fn fail_open_session_without_activation_outlives_a_down_target() {
	let warm = mock_streamable_http_server(true).await;
	let h = fail_open_with_cold_target(vec![], warm.addr, true, false);
	let io = h.t.serve_real_listener(BIND_KEY).await;
	let init = post(io, None, mcp_initialize_body()).await;
	let called = post(io, Some(session_id(&init)), call_tool_body("cold_echo")).await;
	assert_eq!(called.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn list_cache_is_bypassed_only_for_activated_services() {
	let (opaque, opaque_lists) = mock_caching_streamable_http_server(None).await;
	let (activated, activated_lists) = mock_caching_streamable_http_server(None).await;
	let opaque_backend = SimpleBackendReference::InlineBackend(Target::Address(opaque.addr));
	let mut h = mcp_harness(
		activated_route(LONG),
		vec![
			("opaque", target_spec(opaque_backend, false)),
			("activated", service_spec(false)),
		],
		true,
		FailureMode::FailClosed,
	);
	let endpoint = workload("pod", PORT, activated.addr);
	h.sync_discovery(vec![service()], vec![endpoint]);
	let client = mcp_streamable_client(h.t.serve_real_listener(BIND_KEY).await).await;
	for _ in 0..2 {
		client.list_tools(None).await.unwrap();
	}
	assert_eq!(opaque_lists.load(Ordering::SeqCst), 1);
	assert_eq!(activated_lists.load(Ordering::SeqCst), 2);
	client.cancel().await.unwrap();
}

#[tokio::test]
async fn target_activation_prefers_route_and_skips_unscalable_backends() {
	let (route, portless) = (policy(LONG, 1), policy(LONG, 2));
	let target = service_target(None);
	let pol = targeted_activation_policy("service", target.clone(), portless);
	let mut h = Harness::with_upstream(vec![pol], SocketAddr::from(([127, 0, 0, 1], 1)));
	let svc = SimpleBackend::Service(h.service(), PORT);
	let resolve = |h: &Harness, inherited, backend| {
		let inputs = h.inputs();
		let binds = inputs.stores.read_binds();
		binds.mcp_target_activation(inherited, backend)
	};
	assert_eq!(resolve(&h, None, Some(&svc)), Some(portless));
	assert_eq!(resolve(&h, Some(route), Some(&svc)), Some(route));
	assert_eq!(resolve(&h, Some(route), None), None);

	let inference = crate::http::ext_proc::InferenceRouting {
		target: Arc::new(SimpleBackendReference::Invalid),
		destination_mode: Default::default(),
		failure_mode: Default::default(),
	};
	let inference = BackendTrafficPolicy::InferenceRouting(inference);
	h.t
		.with_policy(backend_policy("inference", target, inference));
	assert_eq!(resolve(&h, Some(route), Some(&svc)), None);
}

#[tokio::test]
async fn target_activation_does_not_report_a_policy_selection() {
	const PATH: &str = "/target-activation-probe";
	let filter = crate::cel::Expression::new_strict(format!("request.path == '{PATH}'")).unwrap();
	let mut events = dtrace::track_expression(Some(filter));
	let req = ::http::Request::builder()
		.uri(format!("http://gateway{PATH}"))
		.body(crate::http::Body::empty())
		.unwrap();
	let tracer = dtrace::DebugTracer::for_request(&req);
	assert!(tracer.is_some());

	let h = Harness::with_upstream(activated(LONG, 4), SocketAddr::from(([127, 0, 0, 1], 1)));
	let svc = SimpleBackend::Service(h.service(), PORT);
	let inputs = h.inputs();
	let activation = dtrace::with_trace(tracer, || {
		inputs
			.stores
			.read_binds()
			.mcp_target_activation(None, Some(&svc))
	});
	assert_eq!(activation, Some(policy(LONG, 4)));
	assert!(events.recv().await.is_none());
}

async fn sse_upstream(sends_headers: bool, sends_endpoint: bool) -> (SocketAddr, Arc<()>) {
	let open_streams = Arc::new(());
	let stream_guard = Arc::downgrade(&open_streams);
	let handler = move || async move {
		let stream_guard = stream_guard.upgrade();
		if !sends_headers {
			std::future::pending::<()>().await;
		}
		let event = axum::response::sse::Event::default();
		let endpoint = Ok::<_, std::convert::Infallible>(event.event("endpoint").data("/message"));
		let events = stream::iter(sends_endpoint.then_some(endpoint)).chain(stream::pending());
		axum::response::sse::Sse::new(events.inspect(move |_| {
			let _ = &stream_guard;
		}))
	};
	let router = axum::Router::new().route("/sse", axum::routing::get(handler));
	(serve_upstream(router).await, open_streams)
}

fn sse_relay(h: &Harness, activation: Option<Policy>) -> Relay {
	let target = McpTarget {
		name: "mcp".into(),
		condition: None,
		spec: service_spec(true),
		backend_policies: BackendPolicies {
			activation,
			..Default::default()
		},
		list_cache: Default::default(),
		backend: Some(SimpleBackend::Service(h.service(), PORT)),
	};
	Relay::new_for_request(
		McpBackendGroup {
			targets: vec![Arc::new(target)],
			stateful: false,
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(h.inputs()),
		&IncomingRequestContext::empty(),
	)
	.unwrap()
}

fn open_stream(relay: &Relay) -> JoinHandle<Result<Messages, UpstreamError>> {
	let upstreams = relay.upstreams.clone();
	let ctx = IncomingRequestContext::empty();
	tokio::spawn(async move {
		let upstream = upstreams.get("mcp").unwrap();
		tokio::time::timeout(FAST, upstream.get_event_stream("mcp", &ctx))
			.await
			.expect("the open must finish")
	})
}

fn pinned(relay: &Relay) -> Option<SocketAddr> {
	let upstream = relay.upstreams.get("mcp").unwrap();
	upstream.get_session_state().unwrap().backend
}

#[rstest::rstest]
#[tokio::test]
async fn stateless_sse_open_pins_its_replica_only_with_activation(
	#[values(false, true)] activated: bool,
) {
	let (upstream, _open_streams) = sse_upstream(true, true).await;
	let mut h = Harness::with_upstream(vec![], upstream);
	h.sync(true);
	let relay = sse_relay(&h, activated.then(|| policy(LONG, 4)));
	open_stream(&relay).await.unwrap().map(drop).unwrap();
	assert_eq!(pinned(&relay), activated.then_some(upstream));
}

#[tokio::test]
async fn sse_stop_does_not_wait_for_a_held_open() {
	let h = single_target(vec![], service_spec(true), true);
	let relay = sse_relay(&h, Some(policy(LONG, 4)));
	let held = open_stream(&relay);
	h.wait_for_pending(1).await;
	let ctx = IncomingRequestContext::empty();
	let stop = relay.upstreams.get("mcp").unwrap().delete("mcp", &ctx);
	let stopped = tokio::time::timeout(Duration::from_secs(1), stop).await;
	stopped.expect("stop must not wait for the hold").unwrap();
	assert!(matches!(
		held.await.unwrap(),
		Err(UpstreamError::Proxy(ProxyError::MCP(
			crate::mcp::Error::UnknownSession
		)))
	));
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);
}

#[rstest::rstest]
#[case::before_response_headers(false)]
#[case::before_endpoint_event(true)]
#[tokio::test]
async fn stalled_sse_open_joins_the_stream_of_a_concurrent_open(#[case] headers_arrive: bool) {
	let (stalled, stalled_streams) = sse_upstream(headers_arrive, false).await;
	let (kept, kept_streams) = sse_upstream(true, true).await;
	let mut h = Harness::with_upstream(vec![], stalled);
	h.sync(true);
	let relay = sse_relay(&h, Some(policy(LONG, 4)));
	let joined = open_stream(&relay);
	h.wait_for("the stalled open", |_| {
		Arc::strong_count(&stalled_streams) == 2
	})
	.await;
	if headers_arrive {
		wait_for_mcp_response_headers(&h).await;
		assert_eq!(pinned(&relay), None);
	}
	h.sync_discovery(vec![service()], vec![workload("kept", PORT, kept)]);
	for open in [open_stream(&relay), joined] {
		open.await.unwrap().map(drop).unwrap();
	}
	assert_eq!(pinned(&relay), Some(kept));
	assert_eq!(Arc::strong_count(&kept_streams), 2);
	h.wait_for("the stalled stream to close", |_| {
		Arc::strong_count(&stalled_streams) == 1
	})
	.await;
}
