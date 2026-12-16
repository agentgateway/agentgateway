//! Pre-activation backend access policy (`authorization`, `ext_authz`) and policy-order tests.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use tokio::io::AsyncWriteExt;

use super::*;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::test_helpers::MockInstance;
use crate::transport::stream::TCPConnectionInfo;

/// Counting `ext_authz` handler with an optional gate so tests can park a request inside
/// `ext_authz` and observe scaler gauges while the check is in flight.
#[derive(Clone)]
struct CountingAuthz {
	calls: Arc<AtomicUsize>,
	allow: bool,
	gate: Option<GateHandle>,
}

#[async_trait::async_trait]
impl crate::test_helpers::extauthmock::Handler for CountingAuthz {
	async fn check(
		&mut self,
		_request: &crate::http::ext_authz::proto::CheckRequest,
	) -> Result<crate::http::ext_authz::proto::CheckResponse, tonic::Status> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		if let Some(gate) = &self.gate {
			gate.park().await;
		}
		if self.allow {
			use crate::http::ext_authz::proto::check_response::HttpResponse;
			use crate::http::ext_authz::proto::{HeaderValue, HeaderValueOption, OkHttpResponse};
			crate::test_helpers::extauthmock::allow_response(Some(HttpResponse::OkResponse(
				OkHttpResponse {
					headers: vec![HeaderValueOption {
						header: Some(HeaderValue {
							key: "x-ext-authz".into(),
							value: "allowed".into(),
							raw_value: vec![],
						}),
						append: None,
						append_action: 0,
					}],
					..Default::default()
				},
			)))
		} else {
			crate::test_helpers::extauthmock::deny_response(
				crate::http::ext_authz::proto::StatusCode::Forbidden,
				"denied",
			)
		}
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

fn backend_response_header_policy(header: &str, value: &str) -> TargetedPolicy {
	let modifier: crate::http::filters::HeaderModifier =
		serde_json::from_value(json!({"add": {header: value}})).unwrap();
	backend_policy(
		"backend-resp-hdr",
		service_target(Some(PORT)),
		BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(modifier)),
	)
}

async fn spawn_ext_authz_server(
	allow: bool,
	gate: Option<GateHandle>,
) -> (
	Arc<AtomicUsize>,
	Arc<crate::http::ext_authz::ExtAuthz>,
	MockInstance,
) {
	let calls = Arc::new(AtomicUsize::new(0));
	let handler = CountingAuthz {
		calls: calls.clone(),
		allow,
		gate,
	};
	let srv = crate::test_helpers::extauthmock::ExtAuthMock::new(move || handler.clone())
		.spawn()
		.await;
	let ext: crate::http::ext_authz::ExtAuthz = serde_json::from_value(json!({
		"host": srv.address.to_string(),
		"protocol": {"grpc": {}},
	}))
	.unwrap();
	(calls, Arc::new(ext.with_configured_cache_store()), srv)
}

async fn spawn_ext_authz_harness(
	allow: bool,
	with_activation: bool,
	gate: Option<GateHandle>,
	extra_policies: Vec<TargetedPolicy>,
) -> (Harness, Arc<AtomicUsize>, MockInstance) {
	let (calls, ext, srv) = spawn_ext_authz_server(allow, gate).await;
	let mut policies = Vec::new();
	if with_activation {
		policies.push(activation_policy(policy(Duration::from_secs(30), 1)));
	}
	policies.push(backend_policy(
		"backend-ext-authz",
		service_target(Some(PORT)),
		BackendTrafficPolicy::ExtAuthz(ext),
	));
	policies.extend(extra_policies);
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

async fn assert_cold_http_and_connect_denied(h: &mut Harness, header: (&str, &str)) {
	let (name, value) = header;
	let denied = tokio::time::timeout(
		Duration::from_secs(5),
		send_request(h.client(), Method::GET, "http://checkout/"),
	)
	.await
	.expect("backend access deny must not hold");
	assert_eq!(denied.status(), StatusCode::FORBIDDEN);
	assert_eq!(
		denied.headers().get(name).and_then(|v| v.to_str().ok()),
		Some(value)
	);

	let head = connect_response(h).await;
	assert!(head.starts_with("HTTP/1.1 403"), "{head}");
	let want = format!("{name}: {value}");
	assert!(
		head.lines().any(|line| line.eq_ignore_ascii_case(&want)),
		"expected header `{want}` in CONNECT response head:\n{head}"
	);
	assert_eq!((h.pending(), registry_len(&h.inputs().activation)), (0, 0));
	h.assert_no_outcomes();
}

/// Backend `authorization` and `ext_authz` run before activation on both HTTP and routed CONNECT:
/// denied traffic on a cold Service takes no hold slot, publishes no pending demand, records no
/// activation outcome, and still receives configured backend response headers; allowed traffic
/// runs `ext_authz` once and preserves request header mutations across the hold.
#[tokio::test]
async fn backend_access_policies_run_before_activation() {
	let resp_hdr = backend_response_header_policy("x-backend-policy", "applied");
	let expected_hdr = ("x-backend-policy", "applied");

	// 1. Backend CEL authorization denial on a cold Service (HTTP + routed CONNECT).
	let mut h_rbac = Harness::with_policies(
		vec![
			activation_policy(policy(Duration::from_secs(30), 1)),
			backend_rbac_policy(),
			resp_hdr.clone(),
		],
		simple_mock().await,
	);
	h_rbac.t = h_rbac.t.with_connect_enabled();
	assert_cold_http_and_connect_denied(&mut h_rbac, expected_hdr).await;

	// 2. Backend ext_authz denial on a cold Service (HTTP + routed CONNECT).
	let (mut h_deny, deny_calls, _deny_srv) =
		spawn_ext_authz_harness(false, true, None, vec![resp_hdr]).await;
	assert_cold_http_and_connect_denied(&mut h_deny, expected_hdr).await;
	assert_eq!(deny_calls.load(Ordering::SeqCst), 2);

	// 3. Allowed backend ext_authz runs exactly once and preserves request header mutations across
	// the activation hold.
	let (mut h_allow, allow_calls, _allow_srv) =
		spawn_ext_authz_harness(true, true, None, vec![]).await;
	let held = h_allow.spawn_get();
	h_allow.wait_for_pending(1).await;
	h_allow.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(allow_calls.load(Ordering::SeqCst), 1);
	let received = h_allow.mock().received_requests().await.unwrap();
	assert_eq!(received.len(), 1);
	assert_eq!(
		received[0]
			.headers
			.get("x-ext-authz")
			.and_then(|v| v.to_str().ok()),
		Some("allowed")
	);
	assert_eq!(h_allow.pending(), 0);
	h_allow.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

/// On a warm activation-enabled Service, a request parked inside backend `ext_authz` publishes no
/// pending or active scaler demand before authorization completes, and denial still applies
/// configured backend response headers.
#[tokio::test]
async fn warm_ext_authz_denial_publishes_no_demand_while_parked() {
	let resp_hdr = backend_response_header_policy("x-backend-policy", "applied");
	let (mut gate, handle) = Gate::new();
	let (mut h, calls, _srv) =
		spawn_ext_authz_harness(false, true, Some(handle), vec![resp_hdr]).await;
	h.sync(true);

	let client = h.client();
	let req =
		tokio::spawn(async move { send_request(client, Method::GET, "http://checkout/").await });
	gate.wait_reached("ext_authz was never called").await;
	assert_eq!(
		(
			h.pending(),
			h.active(),
			registry_len(&h.inputs().activation)
		),
		(0, 0, 0)
	);

	gate.release_one();
	let denied = req.await.unwrap();
	assert_eq!(denied.status(), StatusCode::FORBIDDEN);
	assert_eq!(
		denied
			.headers()
			.get("x-backend-policy")
			.and_then(|v| v.to_str().ok()),
		Some("applied")
	);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_no_outcomes();
}

/// Non-activation Services keep the post-routing policy order: when a Service without an
/// activation policy has no endpoints, endpoint selection fails with 503 before backend
/// `ext_authz` runs, and when warm, backend access denials still apply `response_header_modifier`.
#[tokio::test]
async fn non_activation_service_preserves_post_routing_access_order() {
	let resp_hdr = backend_response_header_policy("x-backend-policy", "applied");
	let (mut h, calls, _srv) = spawn_ext_authz_harness(false, false, None, vec![resp_hdr]).await;

	// Cold non-activation Service fails endpoint selection before backend ext_authz runs (HTTP +
	// routed CONNECT).
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(calls.load(Ordering::SeqCst), 0);

	let head = connect_response(&mut h).await;
	assert!(head.starts_with("HTTP/1.1 503"), "{head}");
	assert_eq!(calls.load(Ordering::SeqCst), 0);

	// Once warm, backend ext_authz runs after endpoint selection and still applies configured
	// backend response headers on 403 denials.
	h.sync(true);
	let denied = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(denied.status(), StatusCode::FORBIDDEN);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	assert_eq!(
		denied
			.headers()
			.get("x-backend-policy")
			.and_then(|v| v.to_str().ok()),
		Some("applied")
	);
}

/// Pinned activation-enabled calls (`override_dest`) validate endpoint membership ahead of
/// `ext_authz` and attach pending demand only after `ext_authz` succeeds:
/// 1. A stale pin (endpoint no longer in discovery) fails fast with `NoHealthyEndpoints` before
///    `ext_authz` runs and publishes no demand.
/// 2. A valid pin parked inside a denying `ext_authz` publishes no pending or active demand while
///    parked, and returns 403 on release with zero activation outcomes.
#[tokio::test]
async fn pinned_ext_authz_checks_membership_before_authz_and_defers_demand() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let (mut gate, handle) = Gate::new();
	let (calls, ext, _srv) = spawn_ext_authz_server(false, Some(handle)).await;
	let inputs = h.inputs();
	let client = PolicyClient::new(inputs.clone())
		.with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp);
	let policies = crate::store::BackendPolicies {
		activation: Some(policy(Duration::from_secs(30), 4)),
		override_dest: Some(h.upstream),
		ext_authz: crate::store::BackendPolicy::from_arc(ext),
		..Default::default()
	};
	let pinned_request = || {
		let mut req = checkout_request();
		req.extensions_mut().insert(TCPConnectionInfo {
			peer_addr: "127.0.0.1:12345".parse().unwrap(),
			local_addr: "127.0.0.1:80".parse().unwrap(),
			start: std::time::Instant::now(),
			raw_peer_addr: None,
		});
		req
	};

	// 1. Stale pin: endpoint is absent from discovery, so build_service_call fails fast before
	// ext_authz ever runs.
	let stale_backend = crate::types::agent::SimpleBackend::Service(h.service(), PORT);
	let stale_res = tokio::time::timeout(
		Duration::from_secs(5),
		client.call_with_explicit_policies_untraced(pinned_request(), &stale_backend, policies.clone()),
	)
	.await
	.expect("stale pinned call must fail fast");
	assert!(
		matches!(stale_res, Err(ProxyError::NoHealthyEndpoints)),
		"{stale_res:?}"
	);
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	assert_eq!(
		(h.pending(), h.active(), registry_len(&inputs.activation)),
		(0, 0, 0)
	);
	h.assert_no_outcomes();

	// 2. Valid pin: endpoint exists in discovery, so build_service_call succeeds and ext_authz
	// runs; while parked in ext_authz, pending demand must stay 0, and release denies with 403.
	h.sync(true);
	let valid_backend = crate::types::agent::SimpleBackend::Service(h.service(), PORT);
	let call = tokio::spawn({
		let (client, backend, policies) = (client.clone(), valid_backend, policies);
		async move {
			client
				.call_with_explicit_policies_untraced(pinned_request(), &backend, policies)
				.await
		}
	});
	gate
		.wait_reached("ext_authz was never called for valid pin")
		.await;
	assert_eq!(
		(h.pending(), h.active(), registry_len(&inputs.activation)),
		(0, 0, 0)
	);

	gate.release_one();
	let err = tokio::time::timeout(Duration::from_secs(5), call)
		.await
		.expect("denied pinned call completes")
		.unwrap()
		.unwrap_err();
	assert_eq!(
		err.into_response_with_grpc(false).status(),
		StatusCode::FORBIDDEN
	);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	assert_eq!(
		(h.pending(), h.active(), registry_len(&inputs.activation)),
		(0, 0, 0)
	);
	h.assert_no_outcomes();
}
