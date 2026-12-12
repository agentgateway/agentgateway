//! Discovery lock contention and same-poll terminal-condition tests for service activation.

use futures::FutureExt;

use super::*;

fn assert_single_hold_duration_observation(
	inputs: &ProxyInputs,
	backend: &str,
	outcome: ActivationOutcome,
) {
	let mut registry = prometheus_client::registry::Registry::default();
	registry.register(
		"backend_activation_hold_duration",
		"test",
		inputs.metrics.activation.hold_duration.clone(),
	);
	let mut encoded = String::new();
	prometheus_client::encoding::text::encode(&mut encoded, &registry).unwrap();
	let expected = format!(
		"backend_activation_hold_duration_count{{backend=\"{backend}\",outcome=\"{}\"}} 1",
		outcome.as_str()
	);
	assert!(
		encoded.lines().any(|line| line == expected),
		"expected line `{expected}` in:\n{encoded}"
	);
}

/// A discovery write can hold the lock past `maxWait` while it publishes an endpoint. A waiter
/// whose read is blocked behind it must fail on its deadline, releasing its slot and gauge while
/// the writer still holds the lock, rather than wait for the writer and dispatch late.
#[tokio::test]
async fn endpoint_published_after_max_wait_does_not_dispatch() {
	let max_wait = Duration::from_millis(200);
	let mut h = Harness::new(policy(max_wait, 4)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(max_wait, 4);
	let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);

	// An unrelated write wakes the waiter, so its next poll reads discovery.
	h.sync(false);
	let writer = h.spawn_stalled_writer(true);
	let err = tokio::time::timeout(Duration::from_secs(2), hold)
		.await
		.expect("a blocked read must not hold the request past maxWait")
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	// The slot and gauge are free while the writer still holds the lock.
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
	assert_eq!(h.pending(), 0);
	assert_eq!(registry_len(&inputs.activation), 0);

	h.finish_write(writer);
	assert!(!h.service().endpoints.is_empty());
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
}

/// Drain releases a waiter whose read is blocked behind a stalled discovery write.
#[tokio::test]
async fn drain_releases_waiter_blocked_behind_discovery_write() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 4)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let pol = policy(Duration::from_secs(30), 4);
	let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());

	h.sync(false);
	let writer = h.spawn_stalled_writer(false);
	assert!(hold.as_mut().now_or_never().is_none());
	inputs.activation.start_drain();
	let err = tokio::time::timeout(Duration::from_secs(2), hold)
		.await
		.expect("drain must release a waiter blocked behind a discovery write")
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	h.assert_only_outcome(ActivationOutcome::Draining, 1);
	assert_eq!(h.pending(), 0);
	assert_eq!(registry_len(&inputs.activation), 0);
	h.finish_write(writer);
}

/// Once route resolution has resolved a cold Service, a discovery write holding the lock must not
/// block `resolve_service` or `hold_for_endpoints`: `maxWait` and drain still release the call
/// before the writer finishes, and a second concurrent arrival fails immediately as overloaded
/// once `maxPendingRequests` is reached.
#[tokio::test]
async fn resolve_service_behind_discovery_write_stays_bounded() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let writer = h.spawn_stalled_writer(true);
	let policies = BackendPolicies {
		activation: Some(policy(Duration::from_millis(50), 1)),
		..Default::default()
	};
	let eligible = HoldEligibility::Eligible;
	let resolve = resolve_service(&inputs, &policies, eligible, &svc, PORT, None);
	let err = tokio::time::timeout(Duration::from_secs(2), resolve)
		.await
		.expect("maxWait must release a request behind a discovery write")
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
	assert_eq!(h.pending(), 0);
	assert_eq!(registry_len(&inputs.activation), 0);

	// While one request is parked behind the stalled write, it publishes demand immediately and a
	// second concurrent request fails immediately as overloaded rather than parking unboundedly.
	let pol = policy(Duration::from_secs(30), 1);
	let mut first = Box::pin(hold_for_endpoints(&inputs, &pol, &svc, PORT, None));
	assert!(first.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);
	assert_eq!(registry_len(&inputs.activation), 1);

	let err = hold_for_endpoints(&inputs, &pol, &svc, PORT, None)
		.await
		.unwrap_err();
	assert!(
		matches!(err, ProxyError::ActivationCapacityExhausted),
		"{err:?}"
	);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);

	// Releasing the stalled write publishes the endpoint, so the admitted contended request
	// dispatches with a demand guard, frees its slot, and records Dispatched plus hold duration.
	h.finish_write(writer);
	let (warm, guard) = tokio::time::timeout(Duration::from_secs(2), first)
		.await
		.expect("releasing the discovery write unblocks the waiting request")
		.unwrap();
	assert!(!warm.endpoints.is_empty());
	assert_eq!(h.pending(), 1);
	assert_eq!(registry_len(&inputs.activation), 0);
	drop(guard);
	assert_eq!(h.pending(), 0);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
	assert_single_hold_duration_observation(&inputs, BACKEND, ActivationOutcome::Dispatched);

	// Drain also releases a request waiting behind a stalled discovery write. Pass a cold
	// snapshot so the contended probe parks behind the writer instead of taking the warm fast path.
	let cold_svc = Arc::new(service());
	let writer = h.spawn_stalled_writer(false);
	let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &cold_svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);
	assert_eq!(registry_len(&inputs.activation), 1);
	inputs.activation.start_drain();
	let err = tokio::time::timeout(Duration::from_secs(2), hold)
		.await
		.expect("drain must release a request behind a discovery write")
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	assert_eq!(h.outcomes(ActivationOutcome::Draining), 1);
	assert_eq!(h.pending(), 0);
	assert_eq!(registry_len(&inputs.activation), 0);
	h.finish_write(writer);
}

/// When an admitted request waits behind a stalled discovery write that removes the requested
/// port, it fails with `NoHealthyEndpoints`, frees its slot and gauge, and records
/// `ServiceRemoved` with one hold-duration observation.
#[tokio::test]
async fn contended_initial_read_removed_port_records_service_removed() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	let svc = h.service();
	let other_port = PORT + 1;
	let port_removed = Service {
		ports: HashMap::from([(other_port, other_port)]),
		..service()
	};
	let writer = h.spawn_stalled_writer_service(port_removed, false);
	let pol = policy(Duration::from_secs(30), 1);
	let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &svc, PORT, None));
	assert!(hold.as_mut().now_or_never().is_none());
	assert_eq!(h.pending(), 1);
	assert_eq!(registry_len(&inputs.activation), 1);

	h.finish_write(writer);
	let err = tokio::time::timeout(Duration::from_secs(2), hold)
		.await
		.expect("releasing the discovery write unblocks the waiting request")
		.unwrap_err();
	assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
	assert_eq!(h.pending(), 0);
	assert_eq!(registry_len(&inputs.activation), 0);
	h.assert_only_outcome(ActivationOutcome::ServiceRemoved, 1);
	assert_single_hold_duration_observation(&inputs, BACKEND, ActivationOutcome::ServiceRemoved);
}

/// When a Service is already warm, a routine discovery write holding the lock must not force
/// `resolve_service` into a cold-hold slot or reject concurrent requests as `Overloaded`.
#[tokio::test]
async fn warm_service_succeeds_during_discovery_write() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	h.sync(true);
	let inputs = h.inputs();
	let warm_svc = h.service();
	let writer = h.spawn_stalled_writer(true);
	let policies = BackendPolicies {
		activation: Some(policy(Duration::from_secs(30), 1)),
		..Default::default()
	};
	let resolved = futures_util::future::join_all((0..4).map(|_| {
		resolve_service(
			&inputs,
			&policies,
			HoldEligibility::Eligible,
			&warm_svc,
			PORT,
			None,
		)
	}))
	.await;
	for res in &resolved {
		let (svc, guard) = res
			.as_ref()
			.expect("warm Service must not fail Overloaded during discovery write");
		assert!(!svc.endpoints.is_empty() && guard.is_some());
	}
	assert_eq!((h.pending(), registry_len(&inputs.activation)), (4, 0));
	drop(resolved);
	assert_eq!(h.pending(), 0);
	h.assert_no_outcomes();
	h.finish_write(writer);
}

/// If `maxWait` or drain fires while a cold request is parked behind a stalled discovery writer
/// that then publishes a warm Service, `hold_for_endpoints` fails with the terminal outcome
/// instead of dispatching.
#[tokio::test]
async fn contended_initial_read_rechecks_deadline_and_drain() {
	let mut h = Harness::new(policy(Duration::from_secs(30), 1)).await;
	let inputs = h.inputs();
	tokio::time::pause();

	for (pol, drain, want) in [
		(
			policy(Duration::from_millis(50), 1),
			false,
			ActivationOutcome::MaxWait,
		),
		(
			policy(Duration::from_secs(30), 1),
			true,
			ActivationOutcome::Draining,
		),
	] {
		h.sync(false);
		let cold_svc = h.service();
		let writer = h.spawn_stalled_writer(true);
		let mut hold = Box::pin(hold_for_endpoints(&inputs, &pol, &cold_svc, PORT, None));
		assert!(hold.as_mut().now_or_never().is_none());
		if drain {
			inputs.activation.start_drain();
		} else {
			tokio::time::advance(Duration::from_millis(60)).await;
		}
		h.finish_write(writer);
		let err = tokio::time::timeout(Duration::from_secs(2), hold)
			.await
			.expect("contended initial read must not dispatch")
			.unwrap_err();
		assert!(matches!(err, ProxyError::NoHealthyEndpoints), "{err:?}");
		assert_eq!(
			(h.outcomes(want), h.outcomes(ActivationOutcome::Dispatched)),
			(1, 0)
		);
		assert_eq!((h.pending(), registry_len(&inputs.activation)), (0, 0));
	}
}

/// Directly exercises the post-work drain and deadline rechecks in `run_bounded` when the work
/// future itself crosses the terminal boundary in the same poll immediately before returning
/// `Poll::Ready`.
#[tokio::test]
async fn run_bounded_rechecks_drain_and_deadline_after_same_poll_work() {
	// Drain flips inside the same poll that resolves `work`, so only the post-work check rejects it.
	let registry = ActivationRegistry::default();
	let mut drained = registry.drain.subscribe();
	let sleep = tokio::time::sleep_until(tokio::time::Instant::now() + Duration::from_secs(30));
	tokio::pin!(sleep);
	let outcome = run_bounded(
		async {
			registry.start_drain();
		},
		&mut drained,
		sleep.as_mut(),
		ActivationOutcome::MaxWait,
	)
	.await;
	assert_eq!(outcome, Err(ActivationOutcome::Draining));

	// Work crosses `sleep.deadline()` during its own poll and returns Ready without yielding back
	// to `select!`, so only the post-work `Instant::now() >= sleep.deadline()` check rejects it.
	// Pausing time before creating `sleep` prevents the timer from winning `select!` under load
	// before `work` is polled; resuming inside `work` advances the clock synchronously past the
	// deadline within that single poll.
	tokio::time::pause();
	let registry = ActivationRegistry::default();
	let mut drained = registry.drain.subscribe();
	let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
	let sleep = tokio::time::sleep_until(deadline);
	tokio::pin!(sleep);
	let mut work_ran = false;
	let outcome = run_bounded(
		async {
			work_ran = true;
			tokio::time::resume();
			std::thread::sleep(
				deadline.saturating_duration_since(tokio::time::Instant::now()) + Duration::from_millis(1),
			);
		},
		&mut drained,
		sleep.as_mut(),
		ActivationOutcome::MaxWait,
	)
	.await;
	assert!(work_ran, "work future must run rather than losing to sleep");
	assert_eq!(outcome, Err(ActivationOutcome::MaxWait));
}
