//! Holds requests for a Service that has no endpoints until an endpoint appears, so an external
//! autoscaler can scale the Service up from zero. Warm activation-enabled Services skip the hold
//! while still acquiring a demand guard, and Services without an activation policy bypass holding.

use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::drain::DrainWatcher;
use agent_core::strng;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::proxy::ProxyError;
use crate::store::BackendPolicies;
use crate::telemetry::metrics::{ActivationLabels, ActivationMetrics, BackendLabels, GaugeGuard};
use crate::types::agent::{Backend, BackendTarget, PolicyTarget};
use crate::types::discovery::{NamespacedHostname, Service};
use crate::*;

/// Activation settings for a Service.
// Parsing produces a plain value; runtime state lives in `ActivationRegistry` so policy reloads
// never reset in-flight counters.
#[apply(schema!)]
#[derive(Copy, PartialEq, Eq)]
#[cfg_attr(feature = "schema", schemars(rename = "ActivationPolicy"))]
pub struct Policy {
	/// Maximum time a request waits for the Service to gain an endpoint, from 1ms to 2m. A shorter
	/// route request timeout takes precedence.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub max_wait: Duration,
	/// Admission threshold for held requests, from 1 to 1024. The proxy keeps one held-request count
	/// per Service, shared across all its ports and routes, and holds a request only while that count
	/// is below the threshold of the policy that applies to the request.
	#[cfg_attr(feature = "schema", schemars(range(min = 1, max = 1024)))]
	pub max_pending_requests: NonZeroU32,
}

impl Policy {
	/// Bounds match the CRD so policies that bypass admission (local config, programmatic xDS) are
	/// held to the same limits.
	const MIN_MAX_WAIT: Duration = Duration::from_millis(1);
	const MAX_MAX_WAIT: Duration = Duration::from_secs(120);
	const MAX_PENDING_REQUESTS: u32 = 1024;

	pub(crate) fn validate(&self) -> anyhow::Result<()> {
		if !(Self::MIN_MAX_WAIT..=Self::MAX_MAX_WAIT).contains(&self.max_wait) {
			anyhow::bail!("activation.maxWait must be between 1ms and 2m");
		}
		if self.max_pending_requests.get() > Self::MAX_PENDING_REQUESTS {
			anyhow::bail!("activation.maxPendingRequests must be between 1 and 1024");
		}
		Ok(())
	}
}

/// Activation scales a whole Service, so it attaches to a Service (any port) or to the HTTP and
/// gRPC routes that send traffic to one. A kindless route is a local HTTP route. TCP and TLS
/// routes never hold, and Gateway, listener, and AgentgatewayBackend targets would hold traffic
/// that is not a scalable Service, so they are rejected.
pub(crate) fn validate_target(target: &PolicyTarget) -> anyhow::Result<()> {
	match target {
		PolicyTarget::Backend(BackendTarget::Service { .. }) => Ok(()),
		PolicyTarget::Route(route)
			if matches!(
				route.kind.as_deref(),
				None | Some("HTTPRoute" | "GRPCRoute")
			) =>
		{
			Ok(())
		},
		_ => anyhow::bail!("activation policy may only target a service, HTTPRoute, or GRPCRoute"),
	}
}

/// Marks a request that must never wait for activation even though it carries client traffic.
/// The DELETE that ends an upstream MCP session uses it: the session may already be gone, and the
/// client that owned it may have disconnected, so it must not become scale-up demand.
#[derive(Clone, Copy)]
pub(crate) struct NoHold;

/// Whether a backend call may wait for activation. Proxied requests and primary `PolicyClient`
/// calls, such as MCP upstream calls, carry client traffic and are eligible. Policy callouts and
/// mirrors fail fast, so a callout can never wait on itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldEligibility {
	Eligible,
	Ineligible,
}

/// How an activation attempt ended. Each attempt records exactly one outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivationOutcome {
	/// Discovery found an endpoint and the request continued to endpoint selection. Later
	/// policies, such as backend authentication or transformations, may still reject it.
	Dispatched,
	/// `maxWait` expired first. The client gets a 503.
	MaxWait,
	/// The route's request timeout expired first, either before the hold started or while the
	/// request was held. The client gets a 504.
	RequestDeadline,
	/// The request was dropped before any deadline while held or waiting to read discovery, usually
	/// because the client disconnected.
	Cancelled,
	/// The per-Service hold limit was full. The client gets a 503.
	Overloaded,
	/// The Service was deleted before or while the request was held.
	ServiceRemoved,
	/// The proxy started draining. Held requests fail so clients can retry on another replica.
	Draining,
}

impl ActivationOutcome {
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Dispatched => "dispatched",
			Self::MaxWait => "max_wait",
			Self::RequestDeadline => "request_deadline",
			Self::Cancelled => "cancelled",
			Self::Overloaded => "overloaded",
			Self::ServiceRemoved => "service_removed",
			Self::Draining => "draining",
		}
	}

	fn into_error(self) -> ProxyError {
		match self {
			Self::RequestDeadline => ProxyError::RequestTimeout,
			Self::Overloaded => ProxyError::ActivationCapacityExhausted,
			_ => ProxyError::NoHealthyEndpoints,
		}
	}
}

impl prometheus_client::encoding::EncodeLabelValue for ActivationOutcome {
	fn encode(
		&self,
		encoder: &mut prometheus_client::encoding::LabelValueEncoder,
	) -> Result<(), std::fmt::Error> {
		self.as_str().encode(encoder)
	}
}

/// Proxy-scoped activation state, owned by `ProxyInputs`.
///
/// The only bound on held requests is each Service's `maxPendingRequests`. Listener concurrency
/// limits and route authentication, which run before the hold, bound shared ingress.
#[derive(Debug)]
pub struct ActivationRegistry {
	// Held requests per Service, keyed by the whole Service, matching how it scales. An entry exists
	// exactly while its count is non-zero.
	services: Mutex<HashMap<NamespacedHostname, u32>>,
	// Sticky, so a hold that subscribes after the drain started still sees it.
	drain: watch::Sender<bool>,
}

impl Default for ActivationRegistry {
	fn default() -> Self {
		Self {
			services: Default::default(),
			drain: watch::channel(false).0,
		}
	}
}

impl ActivationRegistry {
	/// Releases every held request with an error so clients can retry on another replica before
	/// the drain deadline kills their connections.
	pub(crate) fn start_drain(&self) {
		self.drain.send_replace(true);
	}

	/// Starts the drain as soon as `drain` signals. Held requests would otherwise outlive the
	/// termination deadline and have their connections reset.
	pub(crate) fn release_on_drain(self: &Arc<Self>, drain: DrainWatcher) {
		let registry = self.clone();
		tokio::spawn(async move {
			let _release = drain.wait_for_drain().await;
			registry.start_drain();
		});
	}

	/// Takes one of the Service's hold slots if fewer than `limit` requests are held for it. The
	/// count is shared by every port and route of the Service, while each request checks its own
	/// policy's limit.
	fn try_acquire(&self, key: &NamespacedHostname, limit: NonZeroU32) -> Option<SlotGuard<'_>> {
		let mut services = self.services.lock().expect("activation registry poisoned");
		match services.get_mut(key) {
			Some(held) if *held >= limit.get() => return None,
			Some(held) => *held += 1,
			None => {
				services.insert(key.clone(), 1);
			},
		}
		Some(SlotGuard {
			registry: self,
			key: key.clone(),
		})
	}
}

/// One held request's slot in its Service's count. Dropping it releases the slot, and the last
/// slot removes the Service's entry.
#[derive(Debug)]
struct SlotGuard<'a> {
	registry: &'a ActivationRegistry,
	key: NamespacedHostname,
}

impl Drop for SlotGuard<'_> {
	fn drop(&mut self) {
		let mut services = self
			.registry
			.services
			.lock()
			.expect("activation registry poisoned");
		if let Some(held) = services.get_mut(&self.key) {
			*held -= 1;
			if *held == 0 {
				services.remove(&self.key);
			}
		}
	}
}

/// Records exactly one terminal outcome for an activation attempt.
///
/// The route timer in `attempt_upstream` and the hold's own timer can fire at the same instant,
/// and a client disconnect drops the hold without polling it again. When the hold is dropped
/// before it records an outcome, `Drop` records the outcome of the effective deadline if it has
/// passed and `cancelled` otherwise, so the outcome does not depend on which timer won.
struct HoldRecord<'a> {
	metrics: &'a ActivationMetrics,
	backend: Strng,
	start: Instant,
	/// The earlier of `maxWait` and the route deadline, and the outcome its expiry records.
	deadline: Instant,
	expired: ActivationOutcome,
	/// Set once the request takes a hold slot. Only held requests observe the hold duration, so
	/// cheap rejections before admission do not pull down hold latency.
	held: bool,
	done: bool,
}

impl HoldRecord<'_> {
	fn finish(&mut self, outcome: ActivationOutcome) {
		self.done = true;
		let labels = ActivationLabels {
			backend: self.backend.clone().into(),
			outcome,
		};
		if self.held {
			self
				.metrics
				.hold_duration
				.get_or_create(&labels)
				.observe(self.start.elapsed().as_secs_f64());
		}
		self.metrics.requests.get_or_create(&labels).inc();
	}

	/// Records a failed outcome and returns the error the client gets for it.
	fn fail(&mut self, outcome: ActivationOutcome) -> ProxyError {
		self.finish(outcome);
		outcome.into_error()
	}

	fn deadline_passed(&self) -> bool {
		Instant::now() >= self.deadline
	}
}

impl Drop for HoldRecord<'_> {
	fn drop(&mut self) {
		if !self.done {
			self.finish(if self.deadline_passed() {
				self.expired
			} else {
				ActivationOutcome::Cancelled
			});
		}
	}
}

/// Result of a non-blocking probe of the discovery store for a Service.
enum ServiceProbe {
	Found(Arc<Service>),
	Missing,
	Contended,
}

/// Reads the Service currently in discovery for `key`, returning `Contended` instead of blocking
/// while a discovery write holds the lock, which can take any length of time.
fn try_current_service(inputs: &ProxyInputs, key: &NamespacedHostname) -> ServiceProbe {
	// The guard drops inside `match`, so it is never held across an await.
	match inputs.stores.discovery.try_read() {
		Some(discovery) => match discovery.services.get_by_namespaced_host(key) {
			Some(svc) => ServiceProbe::Found(svc),
			None => ServiceProbe::Missing,
		},
		None => ServiceProbe::Contended,
	}
}

/// Whether a Service can take a request on `port` now.
enum Readiness {
	Ready,
	/// The Service does not define the port, so the port can never gain endpoints. Checked before
	/// endpoints, because endpoints on another port cannot serve it.
	MissingPort,
	Cold,
}

fn classify(svc: &Service, port: u16) -> Readiness {
	let Some(&target_port) = svc.ports.get(&port) else {
		return Readiness::MissingPort;
	};
	if svc.endpoints.has_endpoint_for_port(port, target_port) {
		Readiness::Ready
	} else {
		Readiness::Cold
	}
}

/// Increments `pending_requests` for a backend label (`hostname:port`) until the returned guard
/// drops.
fn demand_guard_for(metrics: &ActivationMetrics, backend: Strng) -> GaugeGuard {
	let gauge = metrics
		.pending_requests
		.get_or_create(&BackendLabels {
			backend: backend.into(),
		})
		.clone();
	GaugeGuard::new(gauge)
}

/// Increments `pending_requests` for a Service port until the returned guard drops.
fn demand_guard(inputs: &ProxyInputs, svc: &Service, port: u16) -> GaugeGuard {
	demand_guard_for(
		&inputs.metrics.activation,
		strng::format!("{}:{}", svc.hostname, port),
	)
}

fn applicable_policy(policies: &BackendPolicies, eligibility: HoldEligibility) -> Option<&Policy> {
	if eligibility == HoldEligibility::Ineligible || policies.inference_routing.is_some() {
		return None;
	}
	policies.activation.as_ref()
}

/// Returns whether backend access policies (`authorization`, `ext_authz`) should run ahead of
/// backend-call construction so denied requests never hold or publish scaler demand.
///
/// Pinned `override_dest` calls never hold, so excluding them preserves fail-fast pinned lookup
/// ahead of external `ext_authz`.
pub(crate) fn gates_backend_access(
	backend: &Backend,
	policies: &BackendPolicies,
	eligibility: HoldEligibility,
) -> bool {
	matches!(backend, Backend::Service(_, _))
		&& policies.override_dest.is_none()
		&& applicable_policy(policies, eligibility).is_some()
}

/// Returns a demand guard for an already-validated pinned Service destination (`override_dest`)
/// when activation applies to the call.
pub(crate) fn pinned_demand(
	inputs: &ProxyInputs,
	policies: &BackendPolicies,
	eligibility: HoldEligibility,
	svc: &Service,
	port: u16,
) -> Option<GaugeGuard> {
	if policies.override_dest.is_some() && applicable_policy(policies, eligibility).is_some() {
		Some(demand_guard(inputs, svc, port))
	} else {
		None
	}
}

/// Returns the Service to select endpoints from, holding the request while an activation-enabled
/// Service has no endpoints, and the demand gauge the upstream client releases once it counts the
/// request as active.
///
/// InferencePool Services are never held: their endpoint picker selects the destination, and
/// passthrough mode bypasses Service endpoints entirely. `svc` may predate a discovery rebuild,
/// for example on a retry, so held calls select endpoints from the current Service. Once route
/// resolution has already resolved `svc`, this module bounds contended discovery reads without
/// blocking; initial route resolution in `proxy::resolve_backend` still reads discovery
/// synchronously before activation runs.
pub(crate) async fn resolve_service(
	inputs: &ProxyInputs,
	policies: &BackendPolicies,
	eligibility: HoldEligibility,
	svc: &Arc<Service>,
	port: u16,
	request_deadline: Option<std::time::Instant>,
) -> Result<(Arc<Service>, Option<GaugeGuard>), ProxyError> {
	let Some(activation) = applicable_policy(policies, eligibility) else {
		return Ok((svc.clone(), None));
	};
	if policies.override_dest.is_some() {
		// A pinned stateful MCP endpoint (`override_dest`) cannot return once its Service scaled to
		// zero, so it fails fast; `build_service_call` checks its membership against the current
		// Service inside the same discovery snapshot used to select the endpoint.
		return Ok((svc.clone(), None));
	}
	// Subscribe and mark the current state seen before the initial probe so a discovery write
	// committing between a cold probe and the boxed hold future still wakes the waiter. Warm
	// Services return immediately without boxing the hold future.
	let mut changes = inputs.stores.discovery.subscribe_changes();
	changes.borrow_and_update();
	match try_current_service(inputs, &svc.namespaced_hostname()) {
		ServiceProbe::Found(current) => match classify(&current, port) {
			Readiness::Ready => {
				let guard = demand_guard(inputs, &current, port);
				return Ok((current, Some(guard)));
			},
			Readiness::MissingPort => return Err(ProxyError::NoHealthyEndpoints),
			Readiness::Cold => {},
		},
		ServiceProbe::Missing => {
			inputs
				.metrics
				.activation
				.requests
				.get_or_create(&ActivationLabels {
					backend: strng::format!("{}:{}", svc.hostname, port).into(),
					outcome: ActivationOutcome::ServiceRemoved,
				})
				.inc();
			return Err(ProxyError::NoHealthyEndpoints);
		},
		// When a discovery write holds the lock, an already-warm caller snapshot proceeds
		// immediately rather than taking a cold-hold slot or failing Overloaded.
		ServiceProbe::Contended if matches!(classify(svc, port), Readiness::Ready) => {
			return Ok((svc.clone(), Some(demand_guard(inputs, svc, port))));
		},
		ServiceProbe::Contended => {
			// Fall through to the bounded admit-and-wait loop with `changes` marked changed so the
			// first pass runs `read_with` immediately without waiting for another write.
			changes.mark_changed();
		},
	}
	Box::pin(hold_after_probe(
		inputs,
		activation,
		svc,
		port,
		request_deadline,
		changes,
	))
	.await
	.map(|(svc, guard)| (svc, Some(guard)))
}

async fn hold_after_probe(
	inputs: &ProxyInputs,
	policy: &Policy,
	svc: &Service,
	port: u16,
	request_deadline: Option<std::time::Instant>,
	mut changes: watch::Receiver<()>,
) -> Result<(Arc<Service>, GaugeGuard), ProxyError> {
	let key = svc.namespaced_hostname();
	let registry = &inputs.activation;
	let metrics = &inputs.metrics.activation;
	let start = Instant::now();
	// Validation bounds maxWait to 2m, so the fallback only guards against a policy built without
	// validation.
	let max_wait = start
		.checked_add(policy.max_wait)
		.unwrap_or_else(|| start + Policy::MAX_MAX_WAIT);
	let (deadline, expired) = match request_deadline.map(Instant::from_std) {
		Some(route) if route <= max_wait => (route, ActivationOutcome::RequestDeadline),
		_ => (max_wait, ActivationOutcome::MaxWait),
	};
	// Created before admission and the first awaited read in the wait loop so a hold dropped while
	// waiting records exactly one terminal outcome.
	let mut record = HoldRecord {
		metrics,
		backend: strng::format!("{}:{}", svc.hostname, port),
		start,
		deadline,
		expired,
		held: false,
		done: false,
	};

	// The drain flag is sticky, so subscribing before admission cannot miss a drain.
	let mut drained = registry.drain.subscribe();
	// Dropped when this returns: the slot bounds only parked requests, while the gauge moves to
	// the caller on dispatch.
	let (_slot, gauge) = admit_hold(
		registry,
		&key,
		policy.max_pending_requests,
		&mut record,
		&drained,
	)?;
	let sleep = tokio::time::sleep_until(deadline);
	tokio::pin!(sleep);

	// Either the Service was cold after `changes` was marked seen (so the first pass waits for a
	// change), or the initial probe was contended (so `mark_changed` lets the first pass run
	// `read_with` immediately without waiting for another write).
	let outcome = loop {
		let current = match run_bounded(
			async {
				// A change is only a hint to re-read. The sender lives in `inputs`, so it is never
				// closed here; pending avoids spinning if the channel were ever closed.
				if changes.changed().await.is_err() {
					std::future::pending::<()>().await;
				}
				inputs
					.stores
					.discovery
					.read_with(|d| d.services.get_by_namespaced_host(&key))
					.await
			},
			&mut drained,
			sleep.as_mut(),
			expired,
		)
		.await
		{
			Ok(current) => current,
			Err(outcome) => break outcome,
		};
		let Some(current) = current else {
			break ActivationOutcome::ServiceRemoved;
		};
		match classify(&current, port) {
			Readiness::Ready => {
				record.finish(ActivationOutcome::Dispatched);
				return Ok((current, gauge));
			},
			// A port removed while the Service is cold can never gain endpoints, like a removed
			// Service.
			Readiness::MissingPort => break ActivationOutcome::ServiceRemoved,
			Readiness::Cold => {},
		}
	};
	Err(record.fail(outcome))
}

/// Checks deadline and drain, takes a hold slot, marks the attempt held, and publishes pending
/// demand.
fn admit_hold<'a>(
	registry: &'a ActivationRegistry,
	key: &NamespacedHostname,
	limit: NonZeroU32,
	record: &mut HoldRecord<'_>,
	drained: &watch::Receiver<bool>,
) -> Result<(SlotGuard<'a>, GaugeGuard), ProxyError> {
	if record.deadline_passed() {
		return Err(record.fail(record.expired));
	}
	if *drained.borrow() {
		return Err(record.fail(ActivationOutcome::Draining));
	}
	let slot = registry
		.try_acquire(key, limit)
		.ok_or_else(|| record.fail(ActivationOutcome::Overloaded))?;
	record.held = true;
	let gauge = demand_guard_for(record.metrics, record.backend.clone());
	Ok((slot, gauge))
}

/// Awaits `work` bounded by `drained` and the shared pinned `sleep` timer, rechecking both
/// terminal conditions after `work` resolves so a request that passed its deadline or entered a
/// drain in the same poll fails rather than dispatching.
async fn run_bounded<T>(
	work: impl Future<Output = T>,
	drained: &mut watch::Receiver<bool>,
	mut sleep: Pin<&mut tokio::time::Sleep>,
	expired: ActivationOutcome,
) -> Result<T, ActivationOutcome> {
	let value = tokio::select! {
		biased;
		_ = drained.wait_for(|draining| *draining) => return Err(ActivationOutcome::Draining),
		_ = sleep.as_mut() => return Err(expired),
		value = work => value,
	};
	// Check drain and the deadline after the wait completes, immediately before acting on the
	// result: drain wins a tie with the deadline, matching the select order above.
	if *drained.borrow() {
		return Err(ActivationOutcome::Draining);
	}
	if Instant::now() >= sleep.deadline() {
		return Err(expired);
	}
	Ok(value)
}

#[cfg(test)]
#[path = "activation_harness.rs"]
pub(crate) mod tests;
