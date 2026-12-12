//! Metrics for requests held while a backend Service scales up from zero.

use agent_core::metrics::{DefaultedUnknown, MetricRegistry};
use agent_core::strng::RichStrng;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Unit;

use super::{BackendLabels, FilteredRegistry, Histogram, build, histogram_family};
use crate::HistogramMode;
use crate::proxy::activation::ActivationOutcome;

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct ActivationLabels {
	pub backend: DefaultedUnknown<RichStrng>,
	pub outcome: ActivationOutcome,
}

/// Activation metric families, one field of the proxy's `Metrics`.
#[derive(Debug)]
pub struct ActivationMetrics {
	/// Active pre-handoff demand for eligible activation-enabled Service requests, including held
	/// cold waiters, woken dispatches, eligible warm or pinned calls before `requests_active` takes
	/// over, and active routed CONNECT tunnels.
	pub(crate) pending_requests: Family<BackendLabels, Gauge>,
	/// How long held activation waits lasted, by outcome.
	pub(crate) hold_duration: Histogram<ActivationLabels>,
	/// Total activation wait attempts, by outcome.
	pub(crate) requests: Family<ActivationLabels, Counter>,
}

impl ActivationMetrics {
	pub(super) fn register(
		registry: &mut FilteredRegistry<'_, impl MetricRegistry>,
		histogram_mode: HistogramMode,
	) -> Self {
		let pending_requests = Family::default();
		registry.register(
			"backend_activation_pending_requests",
			"Active pre-handoff demand for eligible activation-enabled backend service requests, including held cold waiters, woken dispatches, warm or pinned calls before requests_active takes over, and active routed CONNECT tunnels",
			pending_requests.clone(),
		);
		let hold_duration = histogram_family(histogram_mode, &super::HTTP_DURATION_BUCKETS);
		registry.register_with_unit(
			"backend_activation_hold_duration",
			"Time requests spent held waiting for backend service endpoint availability or discovery confirmation, by outcome (seconds). Requests rejected before they were held are not observed",
			Unit::Seconds,
			hold_duration.clone(),
		);
		let requests = build(
			registry,
			"backend_activation_requests",
			"Total requests that entered activation waiting for backend service endpoint availability or discovery confirmation, by outcome: dispatched, max_wait, request_deadline, cancelled, overloaded, service_removed, or draining. Includes requests rejected before they were held",
		);
		Self {
			pending_requests,
			hold_duration,
			requests,
		}
	}
}
