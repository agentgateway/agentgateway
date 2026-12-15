use futures::FutureExt;
use serde_json::json;

use super::*;
use crate::proxy::request_builder::RequestBuilder;

#[tokio::test]
async fn warm_service_never_holds() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	h.sync(true);

	let large = vec![b'a'; 70 * 1024];
	let res = send_request_body(h.client(), Method::POST, "http://checkout/", &large).await;
	assert_eq!(res.status(), StatusCode::OK);
	assert_eq!(read_body(res.into_body()).await.body.len(), large.len());
	for method in [Method::PUT, Method::DELETE] {
		let res = send_request(h.client(), method, "http://checkout/").await;
		assert_eq!(res.status(), StatusCode::OK);
	}

	// More concurrent requests than maxPendingRequests, all multiplexed on one HTTP/2 connection.
	let h2 = h.t.serve_http2(BIND_KEY);
	let requests = (0..12).map(|_| {
		RequestBuilder::new(Method::GET, "http://checkout/")
			.version(::http::Version::HTTP_2)
			.send(h2.clone())
	});
	for res in futures_util::future::join_all(requests).await {
		assert_eq!(res.unwrap().status(), StatusCode::OK);
	}

	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

#[tokio::test]
async fn cold_service_holds_until_endpoint_arrives() {
	let targets = [
		service_target(Some(PORT)),
		service_target(None),
		PolicyTarget::Route(basic_named_route("unused".into()).name),
	];
	for target in targets {
		let mut h = Harness::with_policy(targeted_activation_policy(
			"activation",
			target,
			policy(Duration::from_secs(30), 4),
		))
		.await;
		let held = h.spawn_get();
		h.wait_for_pending(1).await;
		assert!(!held.is_finished());

		h.sync(true);
		assert_eq!(held.await.unwrap(), StatusCode::OK);
		assert_eq!(h.pending(), 0);
		h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
		assert_eq!(h.mock().received_requests().await.unwrap().len(), 1);
	}
}

#[tokio::test]
async fn max_pending_requests_overflow_is_rejected() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);
	assert_eq!(h.pending(), 1);

	h.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn max_wait_expiry_returns_503() {
	let h = Harness::new(policy(Duration::from_millis(50), 4)).await;
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn shorter_route_timeout_returns_504() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	h.t
		.attach_route_policy(json!({"timeout": {"requestTimeout": "50ms"}}))
		.await;
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::GATEWAY_TIMEOUT);
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::RequestDeadline, 1);
}

#[tokio::test]
async fn outer_route_timer_and_hold_timer_record_one_outcome() {
	// attempt_upstream wraps the hold in a timer for the same deadline. Whichever fires first, the
	// hold records request_deadline exactly once.
	let h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(Duration::from_secs(30), 4);
	for i in 1..=5 {
		let deadline = std::time::Instant::now() + Duration::from_millis(20);
		let res = tokio::time::timeout_at(
			tokio::time::Instant::from_std(deadline),
			hold_for_endpoints(&inputs, &pol, &svc, PORT, Some(deadline)),
		)
		.await;
		assert!(
			matches!(res, Err(_) | Ok(Err(ProxyError::RequestTimeout))),
			"{res:?}"
		);
		h.assert_only_outcome(ActivationOutcome::RequestDeadline, i);
		assert_eq!(h.pending(), 0);
	}
}

/// A hold dropped without being polled again after `maxWait` records `max_wait`, not
/// `cancelled`, whichever timer the caller raced it against.
#[tokio::test]
async fn hold_dropped_after_max_wait_records_max_wait() {
	let h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(Duration::from_secs(30), 4);
	tokio::time::pause();
	let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);

	tokio::time::advance(Duration::from_secs(31)).await;
	drop(hold);
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn expired_request_deadline_fails_before_admission() {
	let h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(Duration::from_secs(30), 1);

	// Fill the only slot. An expired request must still report its deadline, not overload.
	let task = h.spawn_hold(pol);
	h.wait_for_pending(1).await;
	let err = hold_for_endpoints(&inputs, &pol, &svc, PORT, Some(std::time::Instant::now()))
		.await
		.unwrap_err();
	assert!(matches!(err, ProxyError::RequestTimeout), "{err:?}");
	h.assert_only_outcome(ActivationOutcome::RequestDeadline, 1);
	assert_eq!(h.pending(), 1);
	task.abort();
	assert!(task.await.unwrap_err().is_cancelled());
	assert_eq!(h.outcomes(ActivationOutcome::Cancelled), 1);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn unrelated_config_changes_do_not_abort_held_requests() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	// Replace the activation policy, add an unrelated route and policy, and resync discovery
	// without endpoints. None of these should release the held request.
	h.t
		.with_policy(activation_policy(policy(Duration::from_secs(20), 8)));
	let mut other = basic_named_route("other".into());
	other.key = "other".into();
	other.name.name = "other".into();
	other.hostnames = vec!["other.example".into()];
	h.t
		.pi
		.stores
		.binds
		.write()
		.insert_route(other, LISTENER_KEY);
	h.t
		.attach_route_policy(json!({"timeout": {"requestTimeout": "30s"}}))
		.await;
	h.sync(false);
	tokio::time::sleep(Duration::from_millis(50)).await;
	assert!(!held.is_finished());
	assert_eq!(h.pending(), 1);

	h.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
}

#[tokio::test]
async fn service_removal_releases_held_requests() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	h.remove_service();
	assert_eq!(held.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.outcomes(ActivationOutcome::ServiceRemoved), 1);
	assert_eq!(h.pending(), 0);
}

#[tokio::test]
async fn gateway_drain_releases_held_requests() {
	let h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	// The same wiring the gateway installs when it starts.
	let (trigger, watcher) = agent_core::drain::new();
	h.inputs().activation.release_on_drain(watcher);
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	tokio::time::timeout(
		Duration::from_secs(5),
		trigger.start_drain_and_wait(agent_core::drain::DrainMode::Graceful),
	)
	.await
	.expect("the activation drain watcher must release the drain");
	let status = tokio::time::timeout(Duration::from_secs(5), held)
		.await
		.expect("drain must release held requests promptly")
		.unwrap();
	assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.pending(), 0);

	// Requests arriving after the drain started fail without holding.
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	h.assert_only_outcome(ActivationOutcome::Draining, 2);
	assert!(h.mock().received_requests().await.unwrap().is_empty());
}

/// Parks one request, then makes an endpoint ready and runs `terminal` before the held task is
/// polled again, so the endpoint notification and the terminal signal are runnable together.
/// The paused clock keeps the race deterministic.
async fn race_wakeup<F: Future<Output = ()>>(terminal: impl FnOnce(&Harness) -> F) -> Harness {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	tokio::time::pause();
	let held = h.spawn_get();
	h.wait_for_pending(1).await;
	h.sync(true);
	terminal(&h).await;
	assert_eq!(held.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.pending(), 0);
	assert!(
		h.mock().received_requests().await.unwrap().is_empty(),
		"a held request must not dispatch once it has failed"
	);
	h
}

#[tokio::test]
async fn expired_hold_does_not_dispatch_on_simultaneous_wakeup() {
	let h = race_wakeup(|_| tokio::time::advance(Duration::from_secs(31))).await;
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
}

#[tokio::test]
async fn draining_hold_does_not_dispatch_on_simultaneous_wakeup() {
	let h = race_wakeup(|h| {
		h.inputs().activation.start_drain();
		tokio::task::yield_now()
	})
	.await;
	h.assert_only_outcome(ActivationOutcome::Draining, 1);
}

#[tokio::test]
async fn cancelled_hold_releases_capacity_and_gauge() {
	let h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let svc = h.service();

	let task = h.spawn_hold(policy(Duration::from_secs(30), 1));
	h.wait_for_pending(1).await;
	task.abort();
	assert!(task.await.unwrap_err().is_cancelled());
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);
	assert_eq!(registry_len(&inputs.activation), 0);

	// The single pending slot is free again.
	let err = tokio::time::timeout(
		Duration::from_secs(5),
		hold_for_endpoints(
			&inputs,
			&policy(Duration::from_millis(10), 1),
			&svc,
			PORT,
			None,
		),
	)
	.await
	.unwrap()
	.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	assert_eq!(h.outcomes(ActivationOutcome::MaxWait), 1);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 0);
}

#[tokio::test]
async fn service_removed_before_hold_fails_without_capacity() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let svc = h.service();
	h.remove_service();

	let err = hold_for_endpoints(
		&inputs,
		&policy(Duration::from_secs(30), 1),
		&svc,
		PORT,
		None,
	)
	.await
	.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	h.assert_only_outcome(ActivationOutcome::ServiceRemoved, 1);
	assert_eq!(h.pending(), 0);
	// No per-Service limiter was ever registered, so no capacity was taken.
	assert_eq!(registry_len(&inputs.activation), 0);
}

/// A port removed from a cold Service can never gain endpoints, so its waiters fail at once and
/// free their slots, while the Service's other ports keep holding.
#[tokio::test]
async fn removed_port_releases_its_waiters() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let other_port = PORT + 1;
	let both_ports = Service {
		ports: HashMap::from([(PORT, PORT), (other_port, other_port)]),
		..service()
	};
	h.sync_service(both_ports, false);
	let inputs = h.inputs();
	let pol = policy(Duration::from_secs(30), 1);
	let held = {
		let inputs = inputs.clone();
		let svc = h.service();
		tokio::spawn(async move {
			hold_for_endpoints(&inputs, &pol, &svc, other_port, None)
				.await
				.map(|_| ())
		})
	};
	let other_backend = format!("{HOSTNAME}:{other_port}");
	h.wait_for("the other port to hold", |h| {
		registry_len(&h.inputs().activation) == 1
	})
	.await;

	// The same update publishes an endpoint for the remaining port, which cannot serve this one.
	h.sync(true);
	let err = tokio::time::timeout(Duration::from_secs(5), held)
		.await
		.expect("a removed port must release its waiter")
		.unwrap()
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	assert_eq!(
		outcome_count(&inputs, &other_backend, ActivationOutcome::ServiceRemoved),
		1
	);
	assert_eq!(
		outcome_count(&inputs, &other_backend, ActivationOutcome::Dispatched),
		0
	);
	assert_eq!(registry_len(&inputs.activation), 0);

	// The slot is free again, so a request on the remaining port, cold once more, holds.
	h.sync(false);
	let task = h.spawn_hold(pol);
	h.wait_for_pending(1).await;
	task.abort();
	assert!(task.await.unwrap_err().is_cancelled());
	h.assert_only_outcome(ActivationOutcome::Cancelled, 1);
}

#[tokio::test]
async fn service_ports_share_one_hold_queue() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let other_port = PORT + 1;
	h.sync_service(
		Service {
			ports: HashMap::from([(PORT, PORT), (other_port, other_port)]),
			..service()
		},
		false,
	);
	let inputs = h.inputs();
	let pol = policy(Duration::from_secs(30), 1);

	let task = h.spawn_hold(pol);
	h.wait_for_pending(1).await;
	let err = hold_for_endpoints(&inputs, &pol, &h.service(), other_port, None)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::ActivationCapacityExhausted),
		"{err:?}"
	);
	// Metrics stay labelled per port so they line up with requests_active.
	let other_backend = format!("{HOSTNAME}:{other_port}");
	assert_eq!(
		outcome_count(&inputs, &other_backend, ActivationOutcome::Overloaded),
		1
	);
	assert_eq!(registry_len(&inputs.activation), 1);
	task.abort();
	assert!(task.await.unwrap_err().is_cancelled());
	assert_eq!(registry_len(&inputs.activation), 0);
}

/// Each request checks its own policy's maxPendingRequests against the Service's shared held count,
/// so policies with different limits on one Service admit different numbers of held requests.
#[tokio::test]
async fn max_pending_requests_checks_shared_service_count() {
	let h = Harness::new(policy(Duration::from_secs(30), 2)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let limit_one = policy(Duration::from_secs(30), 1);
	let limit_two = policy(Duration::from_secs(30), 2);

	let first = h.spawn_hold(limit_one);
	h.wait_for_pending(1).await;
	// One request is already held for the Service, so a limit of 1 rejects the next one.
	let err = hold_for_endpoints(&inputs, &limit_one, &svc, PORT, None)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::ActivationCapacityExhausted),
		"{err:?}"
	);

	// A limit of 2 still admits a second held request against the same count.
	let second = h.spawn_hold(limit_two);
	h.wait_for_pending(2).await;
	let err = hold_for_endpoints(&inputs, &limit_two, &svc, PORT, None)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::ActivationCapacityExhausted),
		"{err:?}"
	);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 2);
	assert_eq!(registry_len(&inputs.activation), 1);
	first.abort();
	second.abort();
}

#[test]
fn registry_slots_share_one_count_per_service() {
	let registry = ActivationRegistry::default();
	let cart = NamespacedHostname {
		namespace: NAMESPACE.into(),
		hostname: "cart.apps.svc.cluster.local".into(),
	};
	let limit = |n| NonZeroU32::new(n).unwrap();
	let first = registry.try_acquire(&service_key(), limit(2)).unwrap();
	// Each request checks its own limit against the shared count.
	assert!(registry.try_acquire(&service_key(), limit(1)).is_none());
	let second = registry.try_acquire(&service_key(), limit(2)).unwrap();
	assert!(registry.try_acquire(&service_key(), limit(2)).is_none());
	let third = registry.try_acquire(&service_key(), limit(3)).unwrap();
	let other = registry.try_acquire(&cart, limit(1)).unwrap();
	assert_eq!(registry_len(&registry), 2);

	drop(first);
	drop(second);
	assert_eq!(registry_len(&registry), 2);
	drop(third);
	assert_eq!(registry_len(&registry), 1);
	drop(other);
	assert_eq!(registry_len(&registry), 0);
}

#[test]
fn capacity_exhaustion_maps_to_unavailable() {
	let res = ProxyError::ActivationCapacityExhausted.into_response_with_grpc(false);
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert!(!ProxyError::ActivationCapacityExhausted.is_retryable());
	let status = tonic::Status::from(ProxyError::ActivationCapacityExhausted);
	assert_eq!(status.code(), tonic::Code::Unavailable);
}

/// An MCP passthrough to a cold Service with route activation and a portless `InferenceRouting`
/// policy on the Service must suppress activation and fail fast without holding.
#[tokio::test]
async fn mcp_passthrough_portless_inference_routing_skips_activation() {
	let route_activation = policy(Duration::from_secs(30), 4);
	let inference_policy = backend_policy(
		"inference-routing",
		service_target(None),
		BackendTrafficPolicy::InferenceRouting(crate::http::ext_proc::InferenceRouting {
			target: Arc::new(SimpleBackendReference::Invalid),
			destination_mode: Default::default(),
			failure_mode: Default::default(),
		}),
	);
	let h = Harness::with_policy(inference_policy).await;
	let inputs = h.inputs();
	let svc = h.service();
	let backend = crate::types::agent::SimpleBackend::Service(svc.clone(), PORT);
	let base_policies = crate::store::BackendPolicies {
		activation: Some(route_activation),
		..Default::default()
	};

	let binds = inputs.stores.read_binds();
	let passthrough = binds.mcp_passthrough_policies(&base_policies, &backend, &[]);
	assert!(
		passthrough.activation.is_none(),
		"portless InferenceRouting on the Service must suppress MCP passthrough activation"
	);
	assert!(
		binds
			.mcp_target_activation(Some(route_activation), Some(&backend))
			.is_none(),
		"portless InferenceRouting on the Service must suppress MCP target activation"
	);
	drop(binds);

	let client = crate::proxy::httpproxy::PolicyClient::new(inputs.clone()).with_outbound(
		crate::telemetry::metrics::OutboundCallKind::Primary,
		crate::telemetry::metrics::OutboundCallSubtype::Mcp,
	);
	let res = tokio::time::timeout(
		Duration::from_secs(5),
		client.call_with_explicit_policies_untraced(
			::http::Request::builder()
				.uri("http://checkout/")
				.body(Body::empty())
				.unwrap(),
			&backend,
			passthrough,
		),
	)
	.await
	.expect("cold InferencePool Service must fail fast without waiting for maxWait");
	let err = res.expect_err("cold Service with no endpoints must fail");
	assert!(
		matches!(err, ProxyError::NoHealthyEndpoints),
		"expected NoHealthyEndpoints, got {err:?}"
	);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
}

/// For a multi-port Service with named target ports (`svc.ports = {80: 0, 90: 0}`), an endpoint
/// that only exposes port 80 must NOT prematurely wake requests targeting port 90: port 90 stays
/// cold, publishes pending demand, and dispatches cleanly once an endpoint mapping port 90 arrives.
#[tokio::test]
async fn multi_port_named_target_port_holds_until_requested_port_endpoint_arrives() {
	let port_a = 80u16;
	let port_b = 90u16;
	let mock_a = simple_mock().await;
	let mock_b = simple_mock().await;
	let mut h = Harness::with_policy(targeted_activation_policy(
		"activation",
		service_target(None),
		policy(Duration::from_secs(30), 4),
	))
	.await;

	let multi_port_service = || Service {
		ports: HashMap::from([(port_a, 0), (port_b, 0)]),
		..service()
	};
	let wl_a = LocalWorkload {
		workload: Workload {
			uid: "checkout-a".into(),
			name: "checkout-a".into(),
			namespace: NAMESPACE.into(),
			workload_ips: vec![mock_a.address().ip()],
			..Default::default()
		},
		services: HashMap::from([(
			format!("{NAMESPACE}/{HOSTNAME}"),
			HashMap::from([(port_a, mock_a.address().port())]),
		)]),
	};
	let wl_b = LocalWorkload {
		workload: Workload {
			uid: "checkout-b".into(),
			name: "checkout-b".into(),
			namespace: NAMESPACE.into(),
			workload_ips: vec![mock_b.address().ip()],
			..Default::default()
		},
		services: HashMap::from([(
			format!("{NAMESPACE}/{HOSTNAME}"),
			HashMap::from([(port_b, mock_b.address().port())]),
		)]),
	};

	// Sync the multi-port Service with an endpoint mapping ONLY port A (port B has no mapping).
	let old = std::mem::take(&mut h.prev);
	h.prev = h
		.inputs()
		.stores
		.discovery
		.sync_local(vec![multi_port_service()], vec![wl_a.clone()], old)
		.unwrap();

	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(Duration::from_secs(30), 4);
	let backend_b = format!("{HOSTNAME}:{port_b}");

	// Port A is already warm and resolves immediately without holding.
	let (warm_svc, warm_guard) = hold_for_endpoints(&inputs, &pol, &svc, port_a, None)
		.await
		.expect("port A has a mapped endpoint and must be ready");
	assert!(!warm_svc.endpoints.is_empty());
	drop(warm_guard);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 0);

	// Port B has no eligible endpoint yet, so it must hold (NOT dispatch and 503) and publish
	// pending demand for `hostname:90`.
	let client = crate::proxy::httpproxy::PolicyClient::new(inputs.clone()).with_outbound(
		crate::telemetry::metrics::OutboundCallKind::Primary,
		crate::telemetry::metrics::OutboundCallSubtype::Http,
	);
	let backend = crate::types::agent::SimpleBackend::Service(svc.clone(), port_b);
	let call_policies = BackendPolicies {
		activation: Some(pol),
		..Default::default()
	};
	let held = tokio::spawn(async move {
		client
			.call_with_explicit_policies_untraced(checkout_request(), &backend, call_policies)
			.await
	});
	h.wait_for("port B pending demand", |h| {
		pending_count(&h.inputs(), &backend_b) == 1
	})
	.await;
	assert!(
		!held.is_finished(),
		"request for named port B must stay held while only port A has an endpoint"
	);

	// Publishing an endpoint with a port B mapping wakes the held request and succeeds 200 OK.
	let old = std::mem::take(&mut h.prev);
	h.prev = h
		.inputs()
		.stores
		.discovery
		.sync_local(vec![multi_port_service()], vec![wl_a, wl_b], old)
		.unwrap();

	let resp = tokio::time::timeout(Duration::from_secs(5), held)
		.await
		.expect("port B waiter must dispatch once an endpoint maps port B")
		.unwrap()
		.expect("port B call must succeed instead of returning 503");
	assert_eq!(resp.status(), StatusCode::OK);
	drop(resp);
	assert_eq!(pending_count(&inputs, &backend_b), 0);
	assert_eq!(
		outcome_count(&inputs, &backend_b, ActivationOutcome::Dispatched),
		1
	);
	assert_eq!(mock_b.received_requests().await.unwrap().len(), 1);
	assert_eq!(mock_a.received_requests().await.unwrap().len(), 0);
}
