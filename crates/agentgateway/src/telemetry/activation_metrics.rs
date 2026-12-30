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

#[derive(Debug)]
pub struct ActivationMetrics {
	pub(crate) pending_requests: Family<BackendLabels, Gauge>,
	pub(crate) hold_duration: Histogram<BackendLabels>,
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
			"Requests for backend services with an activation policy that requests_active does not count yet, including requests held for an endpoint and open CONNECT tunnels",
			pending_requests.clone(),
		);
		let hold_duration = histogram_family(histogram_mode, &super::HTTP_REQUEST_DURATION_BUCKET);
		registry.register_with_unit(
			"backend_activation_hold_duration",
			"Time requests were held waiting for a backend service endpoint (seconds). Requests rejected before they were held are not observed",
			Unit::Seconds,
			hold_duration.clone(),
		);
		let requests = build(
			registry,
			"backend_activation_requests",
			"Total requests that found no endpoint for a backend service with an activation policy, by outcome: dispatched, max_wait, request_deadline, cancelled, overloaded, service_removed, or draining",
		);
		Self {
			pending_requests,
			hold_duration,
			requests,
		}
	}
}
