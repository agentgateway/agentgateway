use std::sync::atomic::{AtomicUsize, Ordering};

use axum::response::{IntoResponse, Response};
use futures::FutureExt;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::http::auth::{BackendAuth, BackendAuthKind, OAuthTokenExchangeAuth};
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::request_builder::RequestBuilder;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::Backend;

const LONG: Duration = Duration::from_secs(30);

struct ParkedUpstream {
	addr: SocketAddr,
	gate: Gate,
}

impl ParkedUpstream {
	async fn start(respond: impl Fn(usize) -> Response + Clone + Send + Sync + 'static) -> Self {
		let (gate, handle) = Gate::new();
		let answered = Arc::new(AtomicUsize::new(0));
		let router = axum::Router::new().fallback(move || async move {
			handle.park().await;
			respond(answered.fetch_add(1, Ordering::SeqCst))
		});
		let addr = serve_upstream(router).await;
		Self { addr, gate }
	}
}

fn activation() -> TargetedPolicy {
	activation_policy(policy(LONG, 1))
}

#[tokio::test]
async fn retry_after_scale_to_zero_holds() {
	let mut upstream = ParkedUpstream::start(|answered| match answered {
		0 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
		_ => StatusCode::OK.into_response(),
	})
	.await;
	let mut h = Harness::with_upstream(vec![activation()], upstream.addr);
	h.t
		.attach_route_policy(json!({"retry": {"attempts": 1, "codes": [503]}}))
		.await;
	h.sync(true);
	let stale = h.service();
	let request = h.spawn_get();
	upstream.gate.wait_reached("first attempt").await;
	h.sync_service(rebuilt_service(), false);
	upstream.gate.release_one();
	h.wait_for("the retry to hold", |h| h.held() == 1).await;
	assert!(stale.endpoints.iter().iter().next().is_some());

	h.sync_service(rebuilt_service(), true);
	upstream.gate.wait_reached("retry").await;
	upstream.gate.release_one();
	assert_eq!(request.await.unwrap(), StatusCode::OK);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	assert_eq!(h.pending(), 0);
}

async fn handoff_harness(token: (StatusCode, serde_json::Value)) -> (Harness, Gate, Gate) {
	let token_endpoint =
		ParkedUpstream::start(move |_| (token.0, axum::Json(token.1.clone())).into_response()).await;
	let upstream = ParkedUpstream::start(|_| StatusCode::OK.into_response()).await;
	let oauth: OAuthTokenExchangeAuth = serde_json::from_value(json!({
		"host": token_endpoint.addr.to_string(),
		"path": "/token",
		"cache": {"maxEntries": 0},
	}))
	.unwrap();
	let auth = BackendAuth::new(BackendAuthKind::OAuthTokenExchange(Box::new(oauth)));
	let auth = backend_policy(
		"backend-auth",
		service_target(Some(PORT)),
		BackendTrafficPolicy::BackendAuth(auth),
	);
	let h = Harness::with_upstream(vec![activation(), auth], upstream.addr);
	(h, token_endpoint.gate, upstream.gate)
}

async fn wake_and_park(
	h: &mut Harness,
	token_gate: &mut Gate,
) -> tokio::task::JoinHandle<StatusCode> {
	let request = RequestBuilder::new(Method::GET, "http://checkout/")
		.version(::http::Version::HTTP_2)
		.header(::http::header::AUTHORIZATION, "Bearer subject-token")
		.send(h.t.serve_http2(BIND_KEY));
	let request = tokio::spawn(async move { request.await.unwrap().status() });
	h.wait_for_pending(1).await;
	h.sync(true);
	token_gate.wait_reached("token exchange").await;
	assert_eq!((h.pending(), h.active(), h.held()), (1, 0, 0));
	request
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_demand_hands_off_to_active() {
	let token = json!({"access_token": "t", "token_type": "Bearer", "expires_in": 3600});
	let (mut h, mut token_gate, mut upstream_gate) = handoff_harness((StatusCode::OK, token)).await;
	let request = wake_and_park(&mut h, &mut token_gate).await;

	let labels = BackendLabels {
		backend: strng::new(BACKEND).into(),
	};
	let inputs = h.inputs();
	let metrics = &inputs.metrics;
	let pending = metrics
		.activation
		.pending_requests
		.get_or_create(&labels)
		.clone();
	let active = metrics.requests_active.get_or_create(&labels).clone();
	let stop = CancellationToken::new();
	let stop_on_drop = stop.clone().drop_guard();
	let (ready_tx, ready) = oneshot::channel();
	let sampler = std::thread::spawn(move || {
		let demand = || pending.get() + active.get();
		let mut min = demand();
		ready_tx.send(()).unwrap();
		while !stop.is_cancelled() {
			min = min.min(demand());
		}
		min
	});
	ready.await.unwrap();
	token_gate.release_one();
	upstream_gate.wait_reached("upstream").await;
	drop(stop_on_drop);
	assert!(sampler.join().unwrap() >= 1, "demand dipped to zero");
	assert_eq!((h.pending(), h.active()), (0, 1));

	upstream_gate.release_one();
	assert_eq!(request.await.unwrap(), StatusCode::OK);
	h.wait_for("active release", |h| h.active() == 0).await;
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[rstest::rstest]
#[case::failure(false)]
#[case::cancellation(true)]
#[tokio::test]
async fn pending_demand_is_released_before_upstream_call(#[case] cancel: bool) {
	let denied = json!({"error": "invalid_grant"});
	let (mut h, mut token_gate, mut upstream_gate) =
		handoff_harness((StatusCode::BAD_REQUEST, denied)).await;
	let request = wake_and_park(&mut h, &mut token_gate).await;
	if cancel {
		request.abort();
	} else {
		token_gate.release_one();
		assert_eq!(request.await.unwrap(), StatusCode::BAD_REQUEST);
	}
	h.wait_for_pending(0).await;
	assert_eq!(h.active(), 0);
	assert!(upstream_gate.received_nothing());
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn callouts_and_resumed_mcp_sessions_fail_fast() {
	let h = Harness::new(policy(LONG, 4)).await;
	let backend = SimpleBackendReference::Service {
		name: service_key(),
		port: PORT,
	};
	for (kind, subtype) in [
		(OutboundCallKind::Policy, OutboundCallSubtype::ExtAuthz),
		(OutboundCallKind::Mirror, OutboundCallSubtype::Http),
		(OutboundCallKind::Primary, OutboundCallSubtype::Mcp),
	] {
		let client = PolicyClient::new(h.inputs()).with_outbound(kind, subtype);
		let mut req = ::http::Request::builder()
			.uri("http://checkout/")
			.body(Body::empty())
			.unwrap();
		if subtype == OutboundCallSubtype::Mcp {
			req.extensions_mut().insert(ResumedSession);
		}
		let call = client.call_reference(req, &backend);
		let res = tokio::time::timeout(Duration::from_secs(5), call)
			.await
			.expect("must not hold");
		assert!(
			matches!(res, Err(ProxyError::NoHealthyEndpoints)),
			"{res:?}"
		);
	}
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

async fn assert_backend_not_held(
	mut h: Harness,
	backend: crate::types::agent::BackendWithPolicies,
	req: RequestBuilder,
) {
	let route = basic_named_route(backend.backend.name());
	h.t.with_policy(targeted_activation_policy(
		"route-activation",
		PolicyTarget::Route(route.name.clone()),
		policy(LONG, 4),
	));
	h.t = h.t.with_raw_backend(backend).with_route(route);
	let res = tokio::time::timeout(Duration::from_secs(5), req.send(h.client()))
		.await
		.expect("must not hold")
		.unwrap();
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

#[tokio::test]
async fn ai_provider_service_is_not_held() {
	let h = Harness::new(policy(LONG, 4)).await;
	let service = SimpleBackendReference::Service {
		name: service_key(),
		port: PORT,
	};
	let formats = vec![crate::llm::custom::ProviderFormat::Completions];
	let backend = custom_llm_backend("ai", service, formats);
	let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
	let req = RequestBuilder::new(Method::POST, "http://checkout/v1/chat/completions")
		.body(Body::from(body.to_string()));
	assert_backend_not_held(h, backend, req).await;
}

#[tokio::test]
async fn mcp_passthrough_is_not_held() {
	let mut h = Harness::new(policy(LONG, 4)).await;
	h.t = h.t.with_mcp_backend(h.upstream, false, false);
	let (mcp, target) = (h.upstream.to_string(), format!("/basic-{}", h.upstream));
	let service = Backend::Service(h.service(), PORT);
	let mcp = {
		let mut binds = h.t.pi.stores.binds.write();
		binds.insert_backend(target.into(), service.into());
		binds.backend(&format!("/{mcp}").into()).unwrap()
	};
	let url = "http://checkout/.well-known/oauth-protected-resource/mcp";
	let req = RequestBuilder::new(Method::GET, url);
	assert_backend_not_held(h, mcp.as_ref().clone(), req).await;
}

#[tokio::test]
async fn inference_pool_service_is_not_held() {
	let h = Harness::new(policy(LONG, 4)).await;
	let (inputs, cold) = (h.inputs(), h.service());
	let policies = BackendPolicies {
		activation: Some(policy(LONG, 4)),
		inference_routing: Some(crate::http::ext_proc::InferenceRouting {
			target: Arc::new(SimpleBackendReference::Invalid),
			destination_mode: Default::default(),
			failure_mode: Default::default(),
		}),
		..Default::default()
	};
	let backend = Backend::Service(cold.clone(), PORT);
	let gate = gate_policy(&backend, &policies, HoldEligibility::Eligible);
	let extensions = Default::default();
	let (svc, demand) = resolve_service(&inputs, gate.as_ref(), &cold, PORT, &extensions)
		.now_or_never()
		.expect("must not hold")
		.unwrap();
	assert!(Arc::ptr_eq(&svc, &cold) && demand.is_none());
	h.assert_no_outcomes();
}

#[tokio::test]
async fn http1_client_disconnect_releases_hold() {
	let h = Harness::new(policy(LONG, 1)).await;
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = TcpStream::connect(addr).await.unwrap();
	let req = b"GET / HTTP/1.1\r\nhost: checkout\r\n\r\n";
	conn.write_all(req).await.unwrap();
	h.wait_for_pending(1).await;

	drop(conn);
	h.wait_for_pending(0).await;
	assert_eq!(h.held(), 0);
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);
}

#[tokio::test]
async fn http2_stream_reset_releases_hold_and_keeps_connection() {
	let mut h = Harness::new(policy(LONG, 1)).await;
	let h2 = h.t.serve_http2(BIND_KEY);
	let send = || {
		let req = RequestBuilder::new(Method::GET, "http://checkout/");
		tokio::spawn(req.version(::http::Version::HTTP_2).send(h2.clone()))
	};
	let first = send();
	h.wait_for_pending(1).await;
	first.abort();
	h.wait_for_pending(0).await;
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);

	let second = send();
	h.wait_for_pending(1).await;
	h.sync(true);
	assert_eq!(second.await.unwrap().unwrap().status(), StatusCode::OK);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
}

#[tokio::test]
async fn held_request_streams_body_after_wake() {
	let mut h = Harness::new(policy(LONG, 1)).await;
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = TcpStream::connect(addr).await.unwrap();
	let head =
		b"POST / HTTP/1.1\r\nhost: checkout\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n";
	conn.write_all(head).await.unwrap();
	h.wait_for_pending(1).await;
	h.sync(true);
	conn.write_all(b"6\r\n world\r\n0\r\n\r\n").await.unwrap();
	assert!(read_http_head(&mut conn).await.starts_with("HTTP/1.1 200"));
	let received = h.mock().received_requests().await.unwrap();
	assert_eq!(received[0].body, b"hello world");
}

async fn assert_echo(stream: &mut TcpStream, msg: &[u8; 4]) {
	stream.write_all(msg).await.unwrap();
	let mut echo = [0u8; 4];
	tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut echo))
		.await
		.expect("echo")
		.unwrap();
	assert_eq!(&echo, msg);
}

async fn start_echo_server(upgrade_head: Option<&'static [u8]>) -> SocketAddr {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	tokio::spawn(async move {
		while let Ok((mut stream, _)) = listener.accept().await {
			tokio::spawn(async move {
				if let Some(head) = upgrade_head {
					let _ = read_http_head(&mut stream).await;
					stream.write_all(head).await.unwrap();
				}
				let (mut r, mut w) = stream.split();
				let _ = tokio::io::copy(&mut r, &mut w).await;
			});
		}
	});
	addr
}

const UPGRADE_REQUEST: &[u8] =
	b"GET /ws HTTP/1.1\r\nHost: checkout\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
const UPGRADE_RESPONSE: &[u8] =
	b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";

#[rstest::rstest]
#[case::connect(
	None,
	b"CONNECT checkout:80 HTTP/1.1\r\nHost: checkout:80\r\n\r\n",
	"HTTP/1.1 200"
)]
#[case::upgrade(Some(UPGRADE_RESPONSE), UPGRADE_REQUEST, "HTTP/1.1 101")]
#[tokio::test]
async fn long_lived_connection_counts_until_it_closes(
	#[case] upgrade_head: Option<&'static [u8]>,
	#[case] request: &'static [u8],
	#[case] want: &str,
) {
	let upstream = start_echo_server(upgrade_head).await;
	let mut h = Harness::with_upstream(vec![activation()], upstream);
	h.t = h.t.with_connect_enabled();
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let demand = |h: &Harness| h.pending() + h.active();

	let mut cold = TcpStream::connect(addr).await.unwrap();
	cold.write_all(request).await.unwrap();
	h.wait_for_pending(1).await;
	h.sync(true);
	assert!(read_http_head(&mut cold).await.starts_with(want));
	let mut warm = TcpStream::connect(addr).await.unwrap();
	warm.write_all(request).await.unwrap();
	assert!(read_http_head(&mut warm).await.starts_with(want));
	assert_echo(&mut cold, b"ping").await;
	assert_echo(&mut warm, b"pong").await;
	assert_eq!(demand(&h), 2);

	drop(cold);
	h.wait_for("demand release", |h| demand(h) == 1).await;
	assert_echo(&mut warm, b"ping").await;
	drop(warm);
	h.wait_for("demand release", |h| demand(h) == 0).await;
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn upgrade_without_activation_stops_counting_after_response() {
	let upstream = start_echo_server(Some(UPGRADE_RESPONSE)).await;
	let mut h = Harness::with_upstream(vec![], upstream);
	h.sync(true);
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = TcpStream::connect(addr).await.unwrap();
	conn.write_all(UPGRADE_REQUEST).await.unwrap();
	let head = read_http_head(&mut conn).await;
	assert!(head.starts_with("HTTP/1.1 101"));
	h.wait_for("active release", |h| h.active() == 0).await;
	assert_echo(&mut conn, b"ping").await;
	assert_eq!((h.pending(), h.active()), (0, 0));
}
