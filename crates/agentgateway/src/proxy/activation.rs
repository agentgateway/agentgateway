use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::drain::{DrainMode, DrainWatcher};
use agent_core::strng;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::http::filters::RequestDeadline;
use crate::proxy::ProxyError;
use crate::store::BackendPolicies;
use crate::telemetry::metrics::{ActivationLabels, ActivationMetrics, BackendLabels, GaugeGuard};
use crate::types::agent::{Backend, BackendTarget, PolicyTarget};
use crate::types::discovery::{NamespacedHostname, Service};
use crate::*;

/// Activation settings for a Service.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldEligibility {
	Eligible,
	Ineligible,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ActivationStart(Arc<Mutex<HashMap<NamespacedHostname, Instant>>>);

impl ActivationStart {
	fn start_for(&self, key: &NamespacedHostname, now: Instant) -> Instant {
		let mut starts = self.0.lock().expect("activation starts poisoned");
		*starts.entry(key.clone()).or_insert(now)
	}
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ContinuedSession;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResumedSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivationOutcome {
	Dispatched,
	MaxWait,
	RequestDeadline,
	Cancelled,
	Overloaded,
	ServiceRemoved,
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

#[derive(Debug)]
pub struct ActivationRegistry {
	services: Mutex<HashMap<NamespacedHostname, u32>>,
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
	pub(crate) fn start_drain(&self) {
		self.drain.send_replace(true);
	}

	pub(crate) fn release_on_drain(self: &Arc<Self>, drain: DrainWatcher, min_delay: Duration) {
		let registry = self.clone();
		tokio::spawn(async move {
			let mode = drain.wait_for_drain().await.mode();
			if mode == DrainMode::Graceful {
				tokio::time::sleep(min_delay).await;
			}
			registry.start_drain();
		});
	}

	fn try_acquire(&self, key: &NamespacedHostname, limit: NonZeroU32) -> Option<SlotGuard<'_>> {
		let mut services = self.services.lock().expect("activation registry poisoned");
		let held = services.entry(key.clone()).or_insert(0);
		if *held >= limit.get() {
			return None;
		}
		*held += 1;
		Some(SlotGuard {
			registry: self,
			key: key.clone(),
		})
	}
}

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

struct HoldRecord<'a> {
	metrics: &'a ActivationMetrics,
	backend: Strng,
	start: Instant,
	deadline: Instant,
	expired: ActivationOutcome,
	held: bool,
	done: bool,
}

impl HoldRecord<'_> {
	fn finish(&mut self, outcome: ActivationOutcome) {
		self.done = true;
		if self.held {
			let labels = BackendLabels {
				backend: self.backend.clone().into(),
			};
			self
				.metrics
				.hold_duration
				.get_or_create(&labels)
				.observe(self.start.elapsed().as_secs_f64());
		}
		let labels = ActivationLabels {
			backend: self.backend.clone().into(),
			outcome,
		};
		self.metrics.requests.get_or_create(&labels).inc();
	}
}

impl Drop for HoldRecord<'_> {
	fn drop(&mut self) {
		if !self.done {
			self.finish(if Instant::now() >= self.deadline {
				self.expired
			} else {
				ActivationOutcome::Cancelled
			});
		}
	}
}

fn current_service(
	inputs: &ProxyInputs,
	key: &NamespacedHostname,
	port: u16,
) -> Result<Option<Arc<Service>>, ActivationOutcome> {
	let discovery = inputs.stores.read_discovery();
	let svc = discovery
		.services
		.get_by_namespaced_host(key)
		.ok_or(ActivationOutcome::ServiceRemoved)?;
	let target_port = *svc
		.ports
		.get(&port)
		.ok_or(ActivationOutcome::ServiceRemoved)?;
	let ready = svc.endpoints.has_endpoint_for_port(port, target_port);
	Ok(ready.then_some(svc))
}

fn demand_guard(metrics: &ActivationMetrics, backend: Strng) -> GaugeGuard {
	let labels = BackendLabels {
		backend: backend.into(),
	};
	GaugeGuard::new(metrics.pending_requests.get_or_create(&labels).clone())
}

pub(crate) fn gate_policy(
	backend: &Backend,
	policies: &BackendPolicies,
	eligibility: HoldEligibility,
) -> Option<Policy> {
	if eligibility == HoldEligibility::Ineligible
		|| policies.inference_routing.is_some()
		|| !matches!(backend, Backend::Service(_, _))
	{
		return None;
	}
	policies.activation
}

pub(crate) async fn resolve_service(
	inputs: &ProxyInputs,
	policy: Option<&Policy>,
	svc: &Arc<Service>,
	port: u16,
	extensions: &::http::Extensions,
) -> Result<(Arc<Service>, Option<GaugeGuard>), ProxyError> {
	let Some(policy) = policy else {
		return Ok((svc.clone(), None));
	};
	let key = svc.namespaced_hostname();
	let backend = strng::format!("{}:{}", svc.hostname, port);
	if extensions.get::<ResumedSession>().is_some() {
		let current = inputs
			.stores
			.read_discovery()
			.services
			.get_by_namespaced_host(&key)
			.ok_or(ProxyError::NoHealthyEndpoints)?;
		let demand = demand_guard(&inputs.metrics.activation, backend);
		return Ok((current, Some(demand)));
	}
	let request_deadline = extensions.get::<RequestDeadline>().copied();
	let start = Instant::now();
	if let Ok(Some(current)) = current_service(inputs, &key, port) {
		if request_deadline.is_some_and(|d| Instant::now() >= Instant::from_std(d.0)) {
			return Err(ProxyError::RequestTimeout);
		}
		let demand = demand_guard(&inputs.metrics.activation, backend);
		return Ok((current, Some(demand)));
	}
	let wait_start = extensions
		.get::<ActivationStart>()
		.map_or(start, |shared| shared.start_for(&key, start));
	let hold = Box::pin(hold(
		inputs,
		policy,
		key,
		port,
		backend,
		wait_start,
		request_deadline,
	));
	hold.await.map(|(svc, demand)| (svc, Some(demand)))
}

async fn hold(
	inputs: &ProxyInputs,
	policy: &Policy,
	key: NamespacedHostname,
	port: u16,
	backend: Strng,
	wait_start: Instant,
	request_deadline: Option<RequestDeadline>,
) -> Result<(Arc<Service>, GaugeGuard), ProxyError> {
	let max_wait = wait_start + policy.max_wait;
	let (deadline, expired) = match request_deadline.map(|d| Instant::from_std(d.0)) {
		Some(route) if route <= max_wait => (route, ActivationOutcome::RequestDeadline),
		_ => (max_wait, ActivationOutcome::MaxWait),
	};
	let mut record = HoldRecord {
		metrics: &inputs.metrics.activation,
		backend: backend.clone(),
		start: Instant::now(),
		deadline,
		expired,
		held: false,
		done: false,
	};
	let mut drained = inputs.activation.drain.subscribe();
	let check_terminal = || {
		if *inputs.activation.drain.borrow() {
			Err(ActivationOutcome::Draining)
		} else if Instant::now() >= deadline {
			Err(expired)
		} else {
			Ok(())
		}
	};
	let result = async {
		let mut changes = inputs.stores.read_discovery().subscribe_changes();
		let current = current_service(inputs, &key, port);
		check_terminal()?;
		if let Some(current) = current? {
			return Ok((current, demand_guard(record.metrics, backend)));
		}
		let _slot = inputs
			.activation
			.try_acquire(&key, policy.max_pending_requests)
			.ok_or(ActivationOutcome::Overloaded)?;
		record.held = true;
		let demand = demand_guard(record.metrics, backend);
		let ready = async {
			loop {
				changes
					.changed()
					.await
					.map_err(|_| ActivationOutcome::ServiceRemoved)?;
				let current = current_service(inputs, &key, port);
				check_terminal()?;
				if let Some(current) = current? {
					return Ok(current);
				}
			}
		};
		let current = tokio::select! {
			biased;
			_ = drained.wait_for(|draining| *draining) => Err(ActivationOutcome::Draining),
			_ = tokio::time::sleep_until(deadline) => Err(expired),
			res = ready => res,
		}?;
		Ok((current, demand))
	}
	.await;
	record.finish(
		result
			.as_ref()
			.err()
			.copied()
			.unwrap_or(ActivationOutcome::Dispatched),
	);
	result.map_err(ActivationOutcome::into_error)
}

#[cfg(test)]
#[path = "activation_harness.rs"]
pub(crate) mod tests;
