use futures::FutureExt;
use serde_json::json;

use super::*;
use crate::proxy::request_builder::RequestBuilder;

const LONG: Duration = Duration::from_secs(30);

fn two_port_service(other_port: u16) -> Service {
	Service {
		ports: HashMap::from([(PORT, PORT), (other_port, other_port)]),
		..service()
	}
}

#[tokio::test]
async fn warm_service_never_holds() {
	let mut h = Harness::new(policy(LONG, 1)).await;
	h.sync(true);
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
	for target in [
		service_target(Some(PORT)),
		service_target(None),
		PolicyTarget::Route(basic_named_route("unused".into()).name),
	] {
		let pol = targeted_activation_policy("activation", target, policy(LONG, 4));
		let mut h = Harness::with_policies(vec![pol], simple_mock().await);
		let held = h.spawn_get();
		h.wait_for_pending(1).await;
		assert_eq!(h.held(), 1);

		h.t.with_policy(activation_policy(policy(LONG, 8)));
		h.sync(false);
		tokio::time::sleep(Duration::from_millis(20)).await;
		assert!(!held.is_finished());

		h.sync(true);
		assert_eq!(held.await.unwrap(), StatusCode::OK);
		assert_eq!((h.pending(), h.held()), (0, 0));
		h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	}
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
	let mut h = Harness::new(policy(LONG, 4)).await;
	h.t
		.attach_route_policy(json!({"timeout": {"requestTimeout": "50ms"}}))
		.await;
	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::GATEWAY_TIMEOUT);
	h.assert_only_outcome(ActivationOutcome::RequestDeadline, 1);
	assert_eq!(h.pending(), 0);
}

#[rstest::rstest]
#[case::max_wait(None, ActivationOutcome::MaxWait)]
#[case::route_deadline(Some(Duration::from_secs(1)), ActivationOutcome::RequestDeadline)]
#[tokio::test]
async fn hold_dropped_after_deadline_records_expiry(
	#[case] route_timeout: Option<Duration>,
	#[case] want: ActivationOutcome,
) {
	let h = Harness::new(policy(LONG, 4)).await;
	let (inputs, svc) = (h.inputs(), h.service());
	tokio::time::pause();
	let deadline = route_timeout.map(|t| (tokio::time::Instant::now() + t).into_std());
	let mut hold = Box::pin(hold_for_endpoints(
		&inputs,
		policy(LONG, 4),
		&svc,
		PORT,
		deadline,
	));
	assert!(hold.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);

	tokio::time::advance(LONG + Duration::from_secs(1)).await;
	drop(hold);
	h.assert_only_outcome(want, 1);
	assert_eq!((h.pending(), h.held()), (0, 0));
}

#[tokio::test]
async fn max_pending_requests_is_shared_per_service() {
	let other_port = PORT + 1;
	let mut h = Harness::new(policy(LONG, 1)).await;
	h.sync_service(two_port_service(other_port), false);
	let (inputs, svc) = (h.inputs(), h.service());
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	let res = send_request(h.client(), Method::GET, "http://checkout/").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);

	let hold = |limit| hold_for_endpoints(&inputs, policy(LONG, limit), &svc, other_port, None);
	let err = hold(1).await.unwrap_err();
	assert!(matches!(err, ProxyError::ActivationCapacityExhausted));
	let mut second = Box::pin(hold(2));
	assert!(second.as_mut().now_or_never().is_none());
	let other_backend = format!("{HOSTNAME}:{other_port}");
	assert_eq!((h.held(), h.pending()), (2, 1));
	assert_eq!(pending_count(&inputs, &other_backend), 1);

	let expired = Some(std::time::Instant::now());
	let err = hold_for_endpoints(&inputs, policy(LONG, 1), &svc, PORT, expired).await;
	assert!(matches!(err, Err(ProxyError::RequestTimeout)));

	drop(second);
	assert_eq!(h.held(), 1);
	h.sync(true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	assert!(inputs.activation.services.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_service_or_port_fails_without_holding() {
	let mut h = Harness::new(policy(LONG, 1)).await;
	let (inputs, svc) = (h.inputs(), h.service());
	let other_port = PORT + 1;
	let resolve =
		|port| hold_for_endpoints(&inputs, policy(LONG, 1), &svc, port, None).now_or_never();
	let removed = |port| {
		let backend = format!("{HOSTNAME}:{port}");
		outcome_count(&inputs, &backend, ActivationOutcome::ServiceRemoved)
	};

	let res = resolve(other_port).expect("an unknown port must not hold");
	assert!(matches!(res, Err(ProxyError::NoHealthyEndpoints)));
	assert_eq!(removed(other_port), 1);

	h.sync_discovery(vec![], vec![]);
	let res = resolve(PORT).expect("a missing Service must not hold");
	assert!(matches!(res, Err(ProxyError::NoHealthyEndpoints)));
	assert_eq!((removed(PORT), h.pending()), (1, 0));
}

#[rstest::rstest]
#[case::service(vec![])]
#[case::port(vec![Service { ports: HashMap::from([(PORT + 1, PORT + 1)]), ..service() }])]
#[tokio::test]
async fn removal_releases_held_requests(#[case] remaining: Vec<Service>) {
	let mut h = Harness::new(policy(LONG, 1)).await;
	let held = h.spawn_get();
	h.wait_for_pending(1).await;
	h.sync_discovery(remaining, vec![workload("checkout", PORT + 1, h.upstream)]);
	assert_eq!(held.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
	h.assert_only_outcome(ActivationOutcome::ServiceRemoved, 1);
	assert_eq!((h.pending(), h.held()), (0, 0));
}

#[tokio::test]
async fn unusable_endpoint_keeps_request_held() {
	let mut h = Harness::new(policy(LONG, 4)).await;
	let named_ports = || Service {
		ports: HashMap::from([(PORT, 0), (PORT + 1, 0)]),
		..service()
	};
	h.sync_service(named_ports(), false);
	let held = h.spawn_get();
	h.wait_for_pending(1).await;

	let mut no_capacity = workload("no-capacity", PORT, h.upstream);
	no_capacity.workload.capacity = 0;
	let other_port = workload("other-port", PORT + 1, h.upstream);
	h.sync_discovery(vec![named_ports()], vec![no_capacity, other_port]);
	assert_eq!(h.service().endpoints.iter().iter().count(), 2);
	tokio::time::sleep(Duration::from_millis(50)).await;
	assert!(!held.is_finished());
	h.assert_no_outcomes();

	h.sync_service(named_ports(), true);
	assert_eq!(held.await.unwrap(), StatusCode::OK);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[tokio::test]
async fn drain_releases_holds_at_min_deadline() {
	let min_deadline = Duration::from_secs(10);
	let pol = policy(LONG, 4);
	let mut h = Harness::new(pol).await;
	let pi = Arc::make_mut(&mut h.t.pi);
	let cfg = Arc::make_mut(&mut pi.cfg);
	cfg.termination_min_deadline = min_deadline;
	cfg.termination_max_deadline = min_deadline * 2;
	let inputs = h.inputs();
	let (trigger, watcher) = agent_core::drain::new();
	tokio::spawn(crate::proxy::Gateway::new(inputs.clone(), watcher).run());

	tokio::time::pause();
	let start = tokio::time::Instant::now();
	tokio::spawn(trigger.start_drain_and_wait(DrainMode::Graceful));
	tokio::time::sleep(min_deadline / 2).await;

	let svc = h.service();
	let mut hold = Box::pin(hold_for_endpoints(&inputs, pol, &svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());
	h.sync(true);
	hold.await.expect("holds work during the drain window");
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);

	h.sync(false);
	let res = hold_for_endpoints(&inputs, pol, &svc, PORT, None).await;
	assert!(matches!(res, Err(ProxyError::NoHealthyEndpoints)));
	let elapsed = start.elapsed();
	assert!(
		elapsed >= min_deadline && elapsed < min_deadline + Duration::from_secs(1),
		"{elapsed:?}"
	);

	let late = hold_for_endpoints(&inputs, pol, &svc, PORT, None).now_or_never();
	assert!(matches!(late, Some(Err(ProxyError::NoHealthyEndpoints))));
	assert_eq!(h.outcomes(ActivationOutcome::Draining), 2);
	assert_eq!((h.pending(), h.held()), (0, 0));
}

#[rstest::rstest]
#[case::expired(false, ActivationOutcome::MaxWait)]
#[case::draining(true, ActivationOutcome::Draining)]
#[tokio::test]
async fn terminal_signal_wins_simultaneous_wakeup(
	#[case] drain: bool,
	#[case] want: ActivationOutcome,
) {
	let mut h = Harness::new(policy(LONG, 4)).await;
	let (inputs, svc) = (h.inputs(), h.service());
	tokio::time::pause();
	let mut hold = Box::pin(hold_for_endpoints(
		&inputs,
		policy(LONG, 4),
		&svc,
		PORT,
		None,
	));
	assert!(hold.as_mut().now_or_never().is_none());
	h.sync(true);
	if drain {
		inputs.activation.start_drain();
	} else {
		tokio::time::advance(LONG + Duration::from_secs(1)).await;
	}
	assert!(matches!(hold.await, Err(ProxyError::NoHealthyEndpoints)));
	h.assert_only_outcome(want, 1);
	assert_eq!((h.pending(), h.held()), (0, 0));
}

fn poll_during_blocked_lookup<F: Future<Output: Send> + Send + Unpin>(
	inputs: &ProxyInputs,
	request: F,
	during: impl FnOnce(),
) -> Option<F::Output> {
	let runtime = tokio::runtime::Handle::current();
	let polling = std::sync::Barrier::new(2);
	std::thread::scope(|s| {
		let mut lookup = None;
		let mut updates = std::iter::once_with(|| {
			lookup = Some(s.spawn(|| {
				let _runtime = runtime.enter();
				polling.wait();
				request.now_or_never()
			}));
			polling.wait();
			std::thread::sleep(Duration::from_millis(50));
			during();
			None
		})
		.flatten();
		agent_xds::Handler::handle(&inputs.stores.discovery, Box::new(&mut updates)).unwrap();
		drop(updates);
		lookup.unwrap().join().unwrap()
	})
}

#[rstest::rstest]
#[tokio::test]
async fn terminal_signal_during_blocked_lookup_fails(
	#[values(false, true)] parked: bool,
	#[values(false, true)] removed: bool,
	#[values(
		ActivationOutcome::MaxWait,
		ActivationOutcome::RequestDeadline,
		ActivationOutcome::Draining
	)]
	want: ActivationOutcome,
) {
	let pol = policy(LONG, 4);
	let mut h = Harness::new(pol).await;
	let inputs = h.inputs();
	tokio::time::pause();
	let route_deadline = (want == ActivationOutcome::RequestDeadline)
		.then(|| RequestDeadline(std::time::Instant::now() + LONG / 2));
	let mut request = Box::pin(hold(
		&inputs,
		&pol,
		service_key(),
		PORT,
		BACKEND.into(),
		tokio::time::Instant::now(),
		route_deadline,
	));
	if parked {
		assert!(request.as_mut().now_or_never().is_none());
	}
	if removed {
		h.sync_discovery(vec![], vec![]);
	} else {
		h.sync(true);
	}

	let res = poll_during_blocked_lookup(&inputs, request, || {
		if want == ActivationOutcome::Draining {
			inputs.activation.start_drain();
		} else {
			let _ = tokio::time::advance(LONG).now_or_never();
		}
	});
	let err = res.expect("the hold must end").unwrap_err();
	let status = if want == ActivationOutcome::RequestDeadline {
		StatusCode::GATEWAY_TIMEOUT
	} else {
		StatusCode::SERVICE_UNAVAILABLE
	};
	assert_eq!(err.http_status(), status);
	h.assert_only_outcome(want, 1);
	assert_eq!((h.pending(), h.held()), (0, 0));
}

#[rstest::rstest]
#[case::warm_request_deadline(true, Some(LONG / 2), StatusCode::GATEWAY_TIMEOUT, None)]
#[case::cold_max_wait(
	false,
	None,
	StatusCode::SERVICE_UNAVAILABLE,
	Some(ActivationOutcome::MaxWait)
)]
#[tokio::test]
async fn blocked_initial_lookup_counts_against_deadlines(
	#[case] warm: bool,
	#[case] route_timeout: Option<Duration>,
	#[case] status: StatusCode,
	#[case] outcome: Option<ActivationOutcome>,
) {
	let pol = policy(LONG, 4);
	let mut h = Harness::new(pol).await;
	h.sync(warm);
	let (inputs, svc) = (h.inputs(), h.service());
	tokio::time::pause();
	let deadline = route_timeout.map(|t| std::time::Instant::now() + t);
	let request = Box::pin(hold_for_endpoints(&inputs, pol, &svc, PORT, deadline));
	let res = poll_during_blocked_lookup(&inputs, request, || {
		let _ = tokio::time::advance(LONG).now_or_never();
	});
	let err = res
		.expect("the blocked lookup must use up the wait")
		.expect_err("an expired request must not dispatch");
	assert_eq!(err.http_status(), status);
	match outcome {
		Some(want) => h.assert_only_outcome(want, 1),
		None => h.assert_no_outcomes(),
	}
	assert_eq!((h.pending(), h.held()), (0, 0));
}
