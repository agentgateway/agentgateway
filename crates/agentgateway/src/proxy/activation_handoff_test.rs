//! Retries and stale Services across a rebuild, demand handoff from a woken hold to the upstream
//! call, the calls and ports that must never hold, and client disconnects while held.

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::request_builder::RequestBuilder;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};

/// An upstream that reports each request as it arrives and answers only when the test releases
/// it, so a request can be observed in flight without timing assumptions.
struct ParkedUpstream {
	addr: SocketAddr,
	gate: Gate,
}

impl ParkedUpstream {
	/// Answers the first released request with `first_status`, if set, and every other with 200.
	async fn start(first_status: Option<StatusCode>) -> Self {
		let (gate, handle) = Gate::new();
		let first_status = Arc::new(std::sync::Mutex::new(first_status));
		let handler = move || {
			let (handle, first_status) = (handle.clone(), first_status.clone());
			async move {
				handle.park().await;
				first_status
					.lock()
					.unwrap()
					.take()
					.unwrap_or(StatusCode::OK)
			}
		};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			axum::serve(listener, axum::Router::new().fallback(handler))
				.await
				.unwrap()
		});
		Self { addr, gate }
	}
}

#[tokio::test]
async fn retry_after_rebuild_holds_once() {
	let mock = MockServer::start().await;
	Mock::given(wiremock::matchers::any())
		.respond_with(ResponseTemplate::new(503))
		.up_to_n_times(1)
		.with_priority(1)
		.mount(&mock)
		.await;
	Mock::given(wiremock::matchers::any())
		.respond_with(ResponseTemplate::new(200))
		.with_priority(2)
		.mount(&mock)
		.await;
	let mut h = Harness::with_policies(
		vec![activation_policy(policy(Duration::from_secs(30), 1))],
		mock,
	);
	h.t
		.attach_route_policy(json!({"retry": {"attempts": 1, "codes": [503]}}))
		.await;
	// The route resolves this Service once, before the hold and the retry.
	let stale = h.service();
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	// Rebuild the EndpointSet while the request waits, then add the endpoint to the new set.
	h.sync_service(rebuilt_service(), false);
	h.sync_service(rebuilt_service(), true);
	assert!(stale.endpoints.is_empty());
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(h.mock().received_requests().await.unwrap().len(), 2);
	// The retry saw the warm Service and neither held again nor counted a second dispatch.
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	assert_eq!(h.pending(), 0);
}

/// The route resolves the Service once, so a retry after a rebuild must decide from the current
/// Service. Here the first attempt reaches a warm Service, the rebuild leaves it empty while that
/// attempt is in flight, and the retry parks until an endpoint returns.
#[tokio::test]
async fn retry_after_warm_to_cold_rebuild_holds() {
	let mut upstream = ParkedUpstream::start(Some(StatusCode::SERVICE_UNAVAILABLE)).await;
	let pol = activation_policy(policy(Duration::from_secs(30), 1));
	let mut h = Harness::with_upstream(vec![pol], upstream.addr);
	h.t
		.attach_route_policy(json!({"retry": {"attempts": 1, "codes": [503]}}))
		.await;
	h.sync(true);
	let warm = h.service();
	let held = h.spawn_get();
	// The first attempt stays parked in the upstream while the test rebuilds the Service.
	upstream.gate.wait_reached("upstream").await;

	h.sync_service(rebuilt_service(), false);
	assert!(
		!warm.endpoints.is_empty(),
		"the rebuild must leave the warm Service resolved by the route unchanged"
	);
	upstream.gate.release_one();
	h.wait_for_pending(1).await;
	assert!(!held.is_finished());

	h.sync_service(rebuilt_service(), true);
	upstream.gate.wait_reached("upstream").await;
	upstream.gate.release_one();
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn stale_empty_service_with_warm_current_skips_hold() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let stale = h.service();
	h.sync_service(rebuilt_service(), false);
	h.sync_service(rebuilt_service(), true);
	assert!(
		stale.endpoints.is_empty(),
		"the rebuild must leave the earlier Service empty"
	);

	let (current, guard) = hold_for_endpoints(
		&inputs,
		&policy(Duration::from_secs(30), 1),
		&stale,
		PORT,
		None,
	)
	.await
	.unwrap();
	assert!(!current.endpoints.is_empty());
	assert_eq!((registry_len(&inputs.activation), h.pending()), (0, 1));
	drop(guard);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

/// A parked OAuth token endpoint used to pause `backend_auth` between endpoint selection and the
/// upstream call, so tests can observe the post-activation pending demand guard directly.
struct ParkedTokenEndpoint {
	addr: SocketAddr,
	gate: Gate,
}

impl ParkedTokenEndpoint {
	async fn start(allow: bool) -> Self {
		let (gate, handle) = Gate::new();
		let handler = move || {
			let handle = handle.clone();
			async move {
				handle.park().await;
				if allow {
					(
						StatusCode::OK,
						axum::Json(json!({
							"access_token": "exchanged-token",
							"token_type": "Bearer",
							"expires_in": 3600,
						})),
					)
				} else {
					(
						StatusCode::BAD_REQUEST,
						axum::Json(json!({"error": "invalid_grant"})),
					)
				}
			}
		};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			axum::serve(listener, axum::Router::new().fallback(handler))
				.await
				.unwrap()
		});
		Self { addr, gate }
	}

	fn backend_auth(&self) -> crate::http::auth::BackendAuth {
		let oauth: crate::http::auth::OAuthTokenExchangeAuth = serde_json::from_value(json!({
			"host": self.addr.to_string(),
			"path": "/token",
			"cache": {"maxEntries": 0},
		}))
		.unwrap();
		crate::http::auth::BackendAuth::new(crate::http::auth::BackendAuthKind::OAuthTokenExchange(
			Box::new(oauth),
		))
	}
}

struct HandoffHarness {
	h: Harness,
	gate: Gate,
	upstream: ParkedUpstream,
	backend_auth: crate::http::auth::BackendAuth,
}

impl HandoffHarness {
	/// A cold Service with OAuth token-exchange `backend_auth`, which runs after activation and
	/// endpoint selection and before the upstream call, and a parked upstream, so the demand
	/// handoff can be observed without timing assumptions.
	async fn new(allow: bool) -> Self {
		let token_ep = ParkedTokenEndpoint::start(allow).await;
		let backend_auth = token_ep.backend_auth();
		let upstream = ParkedUpstream::start(None).await;
		let h = Harness::with_upstream(
			vec![
				activation_policy(policy(Duration::from_secs(30), 1)),
				backend_policy(
					"backend-auth",
					service_target(Some(PORT)),
					BackendTrafficPolicy::BackendAuth(backend_auth.clone()),
				),
			],
			upstream.addr,
		);
		Self {
			h,
			gate: token_ep.gate,
			upstream,
			backend_auth,
		}
	}

	fn spawn_authenticated_get(&self) -> tokio::task::JoinHandle<StatusCode> {
		let client = self.h.client();
		tokio::spawn(async move {
			RequestBuilder::new(Method::GET, "http://checkout/")
				.header(::http::header::AUTHORIZATION, "Bearer subject-token")
				.send(client)
				.await
				.unwrap()
				.status()
		})
	}

	/// Wakes the Service and waits until the dispatched request is parked in `backend_auth`.
	async fn wake_and_park(&mut self) {
		self.h.wait_for_pending(1).await;
		self.h.sync(true);
		self
			.gate
			.wait_reached("backend_auth token exchange was never called")
			.await;
		assert_eq!(self.h.outcomes(ActivationOutcome::Dispatched), 1);
		// Between endpoint selection and the upstream call the request still counts as demand,
		// but no longer occupies a hold slot.
		assert_eq!(
			(
				self.h.pending(),
				self.h.active(),
				registry_len(&self.h.inputs().activation)
			),
			(1, 0, 0)
		);
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_demand_hands_off_to_active() {
	use std::sync::atomic::{AtomicBool, Ordering};

	let mut hh = HandoffHarness::new(true).await;
	let held = hh.spawn_authenticated_get();
	hh.wake_and_park().await;

	// Run a tight dedicated OS thread polling `pending + active` continuously while the handoff
	// runs on Tokio worker threads, so a gap between dropping pending and incrementing active
	// would be observable in parallel.
	let labels = BackendLabels {
		backend: strng::new(BACKEND).into(),
	};
	let m = &hh.h.inputs().metrics;
	let pending = m.activation.pending_requests.get_or_create(&labels).clone();
	let active = m.requests_active.get_or_create(&labels).clone();
	let done = Arc::new(AtomicBool::new(false));
	let done_sampler = done.clone();
	let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
	let (active_seen_tx, active_seen_rx) = tokio::sync::oneshot::channel();
	struct StopGuard(Arc<AtomicBool>, Option<std::thread::JoinHandle<(i64, u64)>>);
	impl Drop for StopGuard {
		fn drop(&mut self) {
			self.0.store(true, Ordering::Release);
			if let Some(h) = self.1.take() {
				let _ = h.join();
			}
		}
	}
	let mut sampler = StopGuard(
		done,
		Some(std::thread::spawn(move || {
			let mut active_seen_tx = Some(active_seen_tx);
			let (mut min_total, mut samples) = (pending.get() + active.get(), 0u64);
			let _ = ready_tx.send(());
			while !done_sampler.load(Ordering::Acquire) {
				let p = pending.get();
				let a = active.get();
				min_total = min_total.min(p + a);
				samples += 1;
				if p == 0
					&& a >= 1
					&& let Some(tx) = active_seen_tx.take()
				{
					let _ = tx.send(());
				}
				std::hint::spin_loop();
			}
			(min_total, samples)
		})),
	);
	ready_rx.recv().expect("sampler started");
	hh.gate.release_one();
	hh.upstream.gate.wait_reached("upstream").await;
	tokio::time::timeout(Duration::from_secs(5), active_seen_rx)
		.await
		.expect("sampler must observe active-only state after handoff")
		.expect("sampler exited before observing active-only state");
	sampler.0.store(true, Ordering::Release);
	let (min_total, samples) = sampler.1.take().unwrap().join().unwrap();
	assert!(
		min_total >= 1,
		"demand dipped below 1 during handoff (min_total={min_total}, samples={samples})"
	);
	// While the upstream works on it, the request counts only as active.
	assert_eq!((hh.h.pending(), hh.h.active()), (0, 1));
	hh.upstream.gate.release_one();
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	hh.h.wait_for("active release", |h| h.active() == 0).await;
	assert_eq!(hh.h.pending(), 0);
	hh.h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn handoff_releases_pending_on_post_activation_failure() {
	let mut hh = HandoffHarness::new(false).await;
	let held = hh.spawn_authenticated_get();
	hh.wake_and_park().await;

	hh.gate.release_one();
	assert_eq!(held.await.unwrap(), StatusCode::BAD_REQUEST);
	assert_eq!((hh.h.pending(), hh.h.active()), (0, 0));
	assert!(hh.upstream.gate.received_nothing());
	hh.h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn handoff_releases_pending_on_cancellation() {
	let mut hh = HandoffHarness::new(true).await;
	// Aborting an HTTP/2 request resets its stream, which drops the proxy's request future.
	let h2 = hh.h.t.serve_http2(BIND_KEY);
	let held = tokio::spawn(
		RequestBuilder::new(Method::GET, "http://checkout/")
			.version(::http::Version::HTTP_2)
			.header(::http::header::AUTHORIZATION, "Bearer subject-token")
			.send(h2.clone()),
	);
	hh.wake_and_park().await;

	held.abort();
	hh.h
		.wait_for("pending release after cancellation", |h| h.pending() == 0)
		.await;
	assert_eq!(hh.h.active(), 0);
	assert!(hh.upstream.gate.received_nothing());
	hh.h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

/// A client without metrics never counts the request in `requests_active`, so the pending demand
/// stays attached to the response body stream until the body completes rather than dropping after
/// response headers arrive.
#[tokio::test]
async fn client_without_metrics_keeps_demand_until_response() {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	let release_eof = Arc::new(tokio::sync::Notify::new());
	let release_eof_server = release_eof.clone();
	tokio::spawn(async move {
		for _ in 0..2 {
			let (mut stream, _) = listener.accept().await.unwrap();
			let _ = read_http_head(&mut stream).await;
			stream
				.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n")
				.await
				.unwrap();
			release_eof_server.notified().await;
			stream.write_all(b"6\r\n world\r\n0\r\n\r\n").await.unwrap();
		}
	});

	let pol = activation_policy(policy(Duration::from_secs(30), 1));
	let mut h = Harness::with_upstream(vec![pol], addr);
	let pi = Arc::make_mut(&mut h.t.pi);
	pi.upstream = crate::client::Client::new(&pi.cfg.dns, None, pi.cfg.backend.clone(), None);

	use http_body_util::BodyExt;
	for cold in [true, false] {
		let client = h.client();
		let req =
			tokio::spawn(async move { send_request(client, Method::GET, "http://checkout/").await });
		if cold {
			h.wait_for_pending(1).await;
			h.sync(true);
		}
		let mut resp = tokio::time::timeout(Duration::from_secs(5), req)
			.await
			.expect("response headers arrived")
			.unwrap();
		assert_eq!(resp.status(), StatusCode::OK);

		let mut first = Vec::new();
		tokio::time::timeout(Duration::from_secs(5), async {
			while first.len() < 5 {
				if let Ok(data) = resp
					.body_mut()
					.frame()
					.await
					.expect("body frame before EOF")
					.unwrap()
					.into_data()
				{
					first.extend_from_slice(&data);
				}
			}
		})
		.await
		.expect("first body bytes arrived");
		assert_eq!(first, b"hello");
		// Headers and first chunk have been read, but EOF has not arrived: demand must still be held.
		assert_eq!((h.pending(), h.active()), (1, 0));

		release_eof.notify_one();
		let rest = tokio::time::timeout(Duration::from_secs(5), resp.into_body().collect())
			.await
			.expect("remaining body arrived")
			.unwrap()
			.to_bytes();
		first.extend_from_slice(&rest);
		assert_eq!(first, b"hello world");
		h.wait_for_pending(0).await;
		h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	}
}

#[tokio::test]
async fn policy_callouts_and_mirrors_fail_fast() {
	let h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let base = PolicyClient::new(h.inputs());
	let backend = checkout_reference();
	for client in [
		base.clone(),
		base.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::ExtAuthz),
		base.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::ExtProc),
		base.with_outbound(OutboundCallKind::Mirror, OutboundCallSubtype::Http),
	] {
		let res = tokio::time::timeout(
			Duration::from_secs(5),
			client.call_reference(checkout_request(), &backend),
		)
		.await
		.expect("callouts must not hold");
		assert!(
			matches!(res, Err(ProxyError::NoHealthyEndpoints)),
			"{res:?}"
		);
	}
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

/// A stateful MCP session keeps the Service it started with. When the pinned endpoint leaves the
/// current Service after a rebuild, the call fails fast even though the stale Service still lists
/// the endpoint and its workload still exists.
#[tokio::test]
async fn pinned_call_uses_current_service_membership() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	h.sync(true);
	let inputs = h.inputs();
	let stale = h.service();
	// The rebuild leaves `stale` with its endpoint. The membership change then removes the
	// endpoint from the current Service only.
	h.sync_service(rebuilt_service(), true);
	let addr = h.upstream;
	let prev = std::mem::take(&mut h.prev);
	h.prev = inputs
		.stores
		.discovery
		.sync_local(
			vec![rebuilt_service()],
			vec![LocalWorkload {
				services: HashMap::new(),
				..workload(addr)
			}],
			prev,
		)
		.unwrap();
	assert!(!stale.endpoints.is_empty());
	assert!(h.service().endpoints.is_empty());

	let client =
		PolicyClient::new(inputs).with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp);
	let policies = crate::store::BackendPolicies {
		activation: Some(policy(Duration::from_secs(30), 4)),
		override_dest: Some(addr),
		..Default::default()
	};
	let res = tokio::time::timeout(
		Duration::from_secs(5),
		client.call_with_explicit_policies_untraced(
			checkout_request(),
			&crate::types::agent::SimpleBackend::Service(stale.clone(), PORT),
			policies.clone(),
		),
	)
	.await
	.expect("pinned calls must not hold");
	assert!(
		matches!(res, Err(ProxyError::NoHealthyEndpoints)),
		"{res:?}"
	);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
	assert!(h.mock().received_requests().await.unwrap().is_empty());

	// resolve_service itself never takes a discovery lock for a pinned call, so it returns
	// immediately even while a discovery writer holds the write lock.
	let writer = h.spawn_stalled_writer(true);
	let resolved = tokio::time::timeout(
		Duration::from_secs(1),
		resolve_service(
			&h.inputs(),
			&policies,
			HoldEligibility::Eligible,
			&stale,
			PORT,
			None,
		),
	)
	.await
	.expect("resolve_service must not block behind a discovery write for pinned calls")
	.unwrap();
	assert!(resolved.1.is_none());
	h.finish_write(writer);
}

/// A valid pinned primary MCP call (`override_dest`) takes no hold slot, still counts demand while
/// waiting in post-activation backend policies (such as `backend_auth`), and clears demand after
/// completion, while a `NoHold` cleanup DELETE takes no activation pending demand or hold slot and
/// is still counted in `requests_active` once dispatched upstream.
#[tokio::test]
async fn valid_pinned_mcp_call_counts_demand_through_backend_policies() {
	let mut hh = HandoffHarness::new(true).await;
	hh.h.sync(true);
	let (inputs, svc) = (hh.h.inputs(), hh.h.service());
	let policies = crate::store::BackendPolicies {
		activation: Some(policy(Duration::from_secs(30), 4)),
		override_dest: Some(hh.h.upstream),
		backend_auth: Some(hh.backend_auth.clone()),
		..Default::default()
	};
	let client = PolicyClient::new(inputs.clone())
		.with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp);
	let backend = crate::types::agent::SimpleBackend::Service(svc, PORT);

	for (method, no_hold, expected_pending) in [(Method::GET, false, 1), (Method::DELETE, true, 0)] {
		let mut req = ::http::Request::builder()
			.method(method)
			.uri("http://checkout/")
			.header(::http::header::AUTHORIZATION, "Bearer subject-token")
			.body(Body::empty())
			.unwrap();
		if no_hold {
			req.extensions_mut().insert(NoHold);
		}
		let call = tokio::spawn({
			let (client, backend, policies) = (client.clone(), backend.clone(), policies.clone());
			async move {
				client
					.call_with_explicit_policies_untraced(req, &backend, policies)
					.await
			}
		});
		hh.gate
			.wait_reached("pinned call reaches backend_auth")
			.await;
		assert_eq!(
			(
				hh.h.pending(),
				hh.h.active(),
				registry_len(&inputs.activation)
			),
			(expected_pending, 0, 0)
		);
		hh.gate.release_one();
		hh.upstream.gate.wait_reached("upstream").await;
		hh.h
			.wait_for("handoff to active", |h| h.pending() == 0 && h.active() == 1)
			.await;
		assert_eq!(registry_len(&inputs.activation), 0);
		hh.upstream.gate.release_one();
		let resp = tokio::time::timeout(Duration::from_secs(5), call)
			.await
			.expect("pinned call completes")
			.unwrap()
			.expect("pinned call succeeds");
		assert_eq!(resp.status(), StatusCode::OK);
		drop(resp);
		hh.h
			.wait_for("demand release", |h| h.pending() == 0 && h.active() == 0)
			.await;
		hh.h.assert_no_outcomes();
	}
}

/// A port the Service does not define can never gain endpoints, so it is not scale-up demand.
#[tokio::test]
async fn unknown_service_port_fails_without_holding() {
	let h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let other_port = PORT + 1;
	let err = tokio::time::timeout(
		Duration::from_secs(5),
		hold_for_endpoints(
			&inputs,
			&policy(Duration::from_secs(30), 1),
			&h.service(),
			other_port,
			None,
		),
	)
	.await
	.expect("an unknown port must not hold")
	.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	assert_eq!((registry_len(&inputs.activation), h.pending()), (0, 0));
	h.assert_no_outcomes();
	let other_backend = format!("{HOSTNAME}:{other_port}");
	for outcome in ALL_OUTCOMES {
		assert_eq!(outcome_count(&inputs, &other_backend, outcome), 0);
	}
}

#[tokio::test]
async fn ai_provider_service_is_not_held() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let backend = custom_llm_backend(
		"ai",
		checkout_reference(),
		vec![crate::llm::custom::ProviderFormat::Completions],
	);
	let ai_route = basic_named_route("/ai".into());
	// The route must reach the AI backend, or the 503 below would not exercise the AI path.
	assert_eq!(backend.backend.name().as_str(), "/ai");
	{
		let mut binds = h.t.pi.stores.binds.write();
		binds.insert_backend(backend.backend.name(), backend);
		binds.insert_route(ai_route.clone(), LISTENER_KEY);
	}
	// The Service-targeted policy and a route policy both reach the provider Service.
	h.t.with_policy(targeted_activation_policy(
		"route-activation",
		PolicyTarget::Route(ai_route.name),
		policy(Duration::from_secs(30), 4),
	));

	let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
	let res = tokio::time::timeout(
		Duration::from_secs(5),
		send_request_body(
			h.client(),
			Method::POST,
			"http://checkout/v1/chat/completions",
			body.to_string().as_bytes(),
		),
	)
	.await
	.expect("AI provider Services must fail fast");
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

#[tokio::test]
async fn inference_pool_service_is_not_held() {
	let h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let client = PolicyClient::new(h.inputs())
		.with_outbound(OutboundCallKind::Primary, OutboundCallSubtype::Mcp);
	let policies = crate::store::BackendPolicies {
		activation: Some(policy(Duration::from_secs(30), 4)),
		inference_routing: Some(crate::http::ext_proc::InferenceRouting {
			target: Arc::new(SimpleBackendReference::Invalid),
			destination_mode: Default::default(),
			failure_mode: Default::default(),
		}),
		..Default::default()
	};
	let res = tokio::time::timeout(
		Duration::from_secs(5),
		client.call_with_explicit_policies_untraced(
			checkout_request(),
			&crate::types::agent::SimpleBackend::Service(h.service(), PORT),
			policies,
		),
	)
	.await
	.expect("InferencePool Services must not hold");
	assert!(res.is_err(), "{res:?}");
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

#[tokio::test]
async fn http1_client_disconnect_releases_hold() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
	conn
		.write_all(b"GET / HTTP/1.1\r\nhost: checkout\r\n\r\n")
		.await
		.unwrap();
	h.wait_for_pending(1).await;

	// Closing the socket sends FIN. The proxy drops the parked request and frees its slot.
	drop(conn);
	h.wait_for_pending(0).await;
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);

	// The only slot is free well before maxWait.
	let held = h.spawn_get();
	h.wait_for_pending(1).await;
	h.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
}

#[tokio::test]
async fn http2_stream_reset_releases_hold_and_keeps_connection() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let h2 = h.t.serve_http2(BIND_KEY);
	let send = |h2: Client<MemoryConnector, Body>| {
		tokio::spawn(
			RequestBuilder::new(Method::GET, "http://checkout/")
				.version(::http::Version::HTTP_2)
				.send(h2),
		)
	};
	let first = send(h2.clone());
	h.wait_for_pending(1).await;

	// Dropping the client request sends RST_STREAM for that stream only.
	first.abort();
	h.wait_for_pending(0).await;
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);

	// A new stream on the same connection takes the freed slot and completes once warm. The memory
	// connector only has one connection, so this also proves the connection survived the reset.
	let second = send(h2);
	h.wait_for_pending(1).await;
	h.sync(true);
	assert_eq!(second.await.unwrap().unwrap().status(), StatusCode::OK);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
}

#[tokio::test]
async fn held_chunked_post_without_content_length() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
	conn
		.write_all(
			b"POST / HTTP/1.1\r\nhost: checkout\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n5\r\nhello\r\n",
		)
		.await
		.unwrap();
	h.wait_for_pending(1).await;

	h.sync(true);
	conn.write_all(b"6\r\n world\r\n0\r\n\r\n").await.unwrap();
	let mut response = Vec::new();
	tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut response))
		.await
		.expect("response")
		.unwrap();
	let response = String::from_utf8_lossy(&response);
	assert!(response.starts_with("HTTP/1.1 200"), "{response}");

	let received = h.mock().received_requests().await.unwrap();
	assert_eq!(received.len(), 1);
	assert_eq!(received[0].body, b"hello world");
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

async fn assert_echo(stream: &mut tokio::net::TcpStream, msg: &[u8; 4]) {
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

#[tokio::test]
async fn routed_connect_holds_and_keeps_demand_until_tunnel_closes() {
	let upstream_addr = start_echo_server(None).await;

	let mut h = Harness::with_upstream(
		vec![activation_policy(policy(Duration::from_secs(30), 1))],
		upstream_addr,
	);
	h.t = h.t.with_connect_enabled();
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let connect = b"CONNECT checkout:80 HTTP/1.1\r\nHost: checkout:80\r\n\r\n";
	let mut first = tokio::net::TcpStream::connect(addr).await.unwrap();
	first.write_all(connect).await.unwrap();
	h.wait_for_pending(1).await;

	h.sync(true);
	// Exchange bytes over the open tunnel: connect_raw does not track requests_active, so
	// pending_requests must stay at 1 while the tunnel is open.
	assert!(read_http_head(&mut first).await.starts_with("HTTP/1.1 200"));
	assert_echo(&mut first, b"ping").await;
	assert_eq!((h.pending(), h.active()), (1, 0));

	// A second CONNECT tunnel arriving while the Service is already warm must also keep demand
	// counted until it closes.
	let mut second = tokio::net::TcpStream::connect(addr).await.unwrap();
	second.write_all(connect).await.unwrap();
	let head = read_http_head(&mut second).await;
	assert!(head.starts_with("HTTP/1.1 200"), "{head}");
	assert_eq!((h.pending(), h.active()), (2, 0));

	drop(first);
	h.wait_for_pending(1).await;
	assert_echo(&mut second, b"pong").await;
	assert_eq!((h.pending(), h.active()), (1, 0));

	drop(second);
	h.wait_for_pending(0).await;
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

/// An HTTP 101 upgrade completes its empty response body immediately while the upgraded socket
/// stays open. Demand must transfer to the upgraded connection task until that socket closes.
#[tokio::test]
async fn http_upgrade_keeps_demand_until_connection_closes() {
	let upstream_addr = start_echo_server(Some(
		b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
	))
	.await;

	let pol = activation_policy(policy(Duration::from_secs(30), 1));
	let mut h = Harness::with_upstream(vec![pol], upstream_addr);
	let addr = h.t.serve_real_listener(BIND_KEY).await;
	let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
	let req =
		b"GET /ws HTTP/1.1\r\nHost: checkout\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
	conn.write_all(req).await.unwrap();
	h.wait_for_pending(1).await;

	h.sync(true);
	assert!(read_http_head(&mut conn).await.starts_with("HTTP/1.1 101"));

	assert_echo(&mut conn, b"ping").await;
	assert_eq!(h.pending() + h.active(), 1);

	drop(conn);
	h.wait_for("demand release after upgrade close", |h| {
		h.pending() == 0 && h.active() == 0
	})
	.await;
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}
