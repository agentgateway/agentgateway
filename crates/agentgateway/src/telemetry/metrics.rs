use std::fmt::Debug;

pub use agent_core::metrics::OutboundCallSubtype;
use agent_core::metrics::{
	CustomField, DefaultedUnknown, EncodeArc, EncodeDebug, EncodeDisplay, MetricRegistry,
	OptionallyEncode, Prehashed,
};
use agent_core::strng::{self, RichStrng, Strng};
use agent_core::version;
use frozen_collections::FzHashSet;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter;
use prometheus_client::metrics::family::{Family, MetricConstructor};
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram as PromHistogram, NativeHistogramConfig};
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::{Metric, Unit};
use tracing::{debug, trace, warn};

use crate::HistogramMode;
use crate::http::substrate::ateattr::{ResumeDisposition, RouteOutcome};
use crate::mcp::MCPOperation;
use crate::proxy::ProxyResponseReason;
use crate::types::agent::TransportProtocol;

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct RouteIdentifier {
	pub bind: DefaultedUnknown<RichStrng>,
	pub gateway: DefaultedUnknown<NamespacedName>,
	pub listener: DefaultedUnknown<RichStrng>,
	pub route: DefaultedUnknown<NamespacedName>,
	pub route_rule: DefaultedUnknown<RichStrng>,
}

/// A `namespace/name` label value, joined only when encoded.
#[derive(Clone, Hash, Debug, PartialEq, Eq)]
pub struct NamespacedName {
	pub namespace: Strng,
	pub name: Strng,
}

impl std::fmt::Display for NamespacedName {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}/{}", self.namespace, self.name)
	}
}

impl prometheus_client::encoding::EncodeLabelValue for NamespacedName {
	fn encode(
		&self,
		encoder: &mut prometheus_client::encoding::LabelValueEncoder,
	) -> Result<(), std::fmt::Error> {
		use std::fmt::Write;
		encoder.write_str(&self.namespace)?;
		encoder.write_str("/")?;
		encoder.write_str(&self.name)
	}
}

#[derive(
	Copy, Clone, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue, Default,
)]
pub enum GuardrailPhase {
	#[default]
	Request,
	Response,
}

#[derive(
	Copy,
	Clone,
	Hash,
	Debug,
	PartialEq,
	Eq,
	PartialOrd,
	Ord,
	prometheus_client::encoding::EncodeLabelValue,
	Default,
	serde::Serialize,
	serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
// Ordered by severity so guards can retain the most severe result.
pub enum GuardrailAction {
	#[default]
	Allow,
	FailOpen,
	// Guard ran in observe mode: the verdict was recorded but not enforced.
	Audit,
	Mask,
	Reject,
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct GuardrailLabels {
	pub phase: GuardrailPhase,
	pub action: GuardrailAction,
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct MinimalHTTPLabels {
	pub backend: DefaultedUnknown<RichStrng>,

	#[prometheus(flatten)]
	pub route: RouteIdentifier,

	#[prometheus(flatten)]
	pub custom: CustomField,
}

impl From<HTTPLabels> for MinimalHTTPLabels {
	fn from(value: HTTPLabels) -> Self {
		Self {
			backend: value.backend,
			route: value.route,
			custom: value.custom,
		}
	}
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct HTTPLabels {
	pub backend: DefaultedUnknown<RichStrng>,
	pub protocol: DefaultedUnknown<EncodeDebug<crate::cel::BackendProtocol>>,

	pub method: DefaultedUnknown<EncodeDisplay<http::Method>>,
	pub status: DefaultedUnknown<EncodeDisplay<u16>>,
	pub reason: DefaultedUnknown<EncodeDisplay<ProxyResponseReason>>,

	#[prometheus(flatten)]
	pub route: RouteIdentifier,

	#[prometheus(flatten)]
	pub custom: CustomField,
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct GenAILabels {
	pub gen_ai_operation_name: DefaultedUnknown<RichStrng>,
	pub gen_ai_system: DefaultedUnknown<RichStrng>,
	pub gen_ai_request_model: DefaultedUnknown<RichStrng>,
	pub gen_ai_response_model: DefaultedUnknown<RichStrng>,

	#[prometheus(flatten)]
	pub route: RouteIdentifier,

	#[prometheus(flatten)]
	pub custom: CustomField,
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct GenAILabelsTokenUsage {
	pub gen_ai_token_type: DefaultedUnknown<RichStrng>,

	#[prometheus(flatten)]
	pub common: EncodeArc<GenAILabels>,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct ErrorTypeLabel {
	pub error_type: GenAIErrorType,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq)]
pub enum GenAIErrorType {
	Other,
}

impl prometheus_client::encoding::EncodeLabelValue for GenAIErrorType {
	fn encode(
		&self,
		encoder: &mut prometheus_client::encoding::LabelValueEncoder,
	) -> Result<(), std::fmt::Error> {
		match self {
			Self::Other => "_OTHER".encode(encoder),
		}
	}
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct GenAIRequestDurationLabels {
	#[prometheus(flatten)]
	pub common: EncodeArc<GenAILabels>,

	#[prometheus(flatten)]
	pub error: OptionallyEncode<ErrorTypeLabel>,
}

#[derive(Clone, Hash, Default, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct CostCatalogLookupLabels {
	pub status: crate::llm::catalog::CostLookupStatus,

	#[prometheus(flatten)]
	pub common: EncodeArc<GenAILabels>,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct OAuthTokenCacheLookupLabels {
	pub grant: OAuthGrant,
	pub result: OAuthTokenCacheLookup,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct OAuthTokenCacheSkipLabels {
	pub grant: OAuthGrant,
	pub reason: OAuthTokenCacheSkipReason,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct OAuthTokenFetchLabels {
	pub grant: OAuthGrant,
	pub result: OAuthTokenFetchResult,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct OAuthGrantLabels {
	pub grant: OAuthGrant,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum OAuthGrant {
	client_credentials,
	token_exchange,
	jwt_bearer,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum OAuthTokenCacheLookup {
	hit,
	/// A stored endpoint rejection was returned without calling the endpoint.
	negative_hit,
	miss,
	/// This caller was elected to fetch a replacement for a token near expiry.
	refresh,
	/// The policy has no token cache.
	disabled,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum OAuthTokenCacheSkipReason {
	/// The token endpoint returned a token with no lifetime left.
	token_expired,
	/// The incoming credential the token was issued for expires too soon.
	subject_near_expiry,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum OAuthTokenFetchResult {
	success,
	error,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct MCPCall {
	pub method: DefaultedUnknown<RichStrng>,
	pub outcome: MCPOutcome,

	pub resource_type: DefaultedUnknown<MCPOperation>,
	pub server: DefaultedUnknown<RichStrng>,
	pub resource: DefaultedUnknown<RichStrng>,

	#[prometheus(flatten)]
	pub route: RouteIdentifier,

	#[prometheus(flatten)]
	pub custom: CustomField,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum MCPOutcome {
	success,
	tool_error,
	protocol_error,
	gateway_error,
	unknown,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum TelemetrySignal {
	logs,
	traces,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum ExportOutcome {
	exported,
	/// Dropped because the export queue was full.
	queue_full,
	/// Rejected by the receiver in a partial success response.
	rejected,
	/// Dropped after a non-retryable export failure.
	non_retryable,
	/// Dropped after the last retry failed.
	retries_exhausted,
	/// Dropped because the exporter was shutting down.
	shutdown,
}

#[derive(
	Clone, Copy, Hash, Debug, PartialEq, Eq, prometheus_client::encoding::EncodeLabelValue,
)]
#[allow(non_camel_case_types)]
pub enum ExportResult {
	ok,
	retry,
	fatal,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct ExportRecordLabels {
	pub signal: TelemetrySignal,
	pub outcome: ExportOutcome,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct ExportRequestLabels {
	pub signal: TelemetrySignal,
	pub result: ExportResult,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct TCPLabels {
	pub bind: DefaultedUnknown<RichStrng>,
	pub gateway: DefaultedUnknown<RichStrng>,
	pub listener: DefaultedUnknown<RichStrng>,
	pub protocol: TransportProtocol,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct ConnectLabels {
	pub transport: DefaultedUnknown<RichStrng>,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct BackendLabels {
	pub backend: DefaultedUnknown<RichStrng>,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct AdmissionLabels {
	pub bind: DefaultedUnknown<RichStrng>,
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct SubstrateRouteLabels {
	pub ate_router_outcome: EncodeDisplay<RouteOutcome>,
	pub ate_router_resume: EncodeDisplay<ResumeDisposition>,
}

#[derive(
	Copy,
	Clone,
	Hash,
	Debug,
	PartialEq,
	Eq,
	prometheus_client::encoding::EncodeLabelValue,
	Default,
	serde::Serialize,
	serde::Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum OutboundCallKind {
	/// The primary backend call
	#[default]
	Primary,
	/// A callout as part of a policy execution
	Policy,
	/// A mirrored call
	Mirror,
}

impl OutboundCallKind {
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Primary => "Primary",
			Self::Policy => "Policy",
			Self::Mirror => "Mirror",
		}
	}
}

#[derive(Copy, Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct OutboundCallLabels {
	pub kind: OutboundCallKind,
	pub subtype: OutboundCallSubtype,
}

type Counter = Family<Prehashed<HTTPLabels>, counter::Counter>;
type Histogram<T> = Family<T, PromHistogram, HistogramConstructor>;
type TCPCounter = Family<TCPLabels, counter::Counter>;

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct HistogramConstructor {
	mode: HistogramMode,
	buckets: &'static [f64],
}

impl MetricConstructor<PromHistogram> for HistogramConstructor {
	fn new_metric(&self) -> PromHistogram {
		match self.mode {
			HistogramMode::Classic => PromHistogram::new(self.buckets.iter().copied()),
			HistogramMode::Native => PromHistogram::new_native(NativeHistogramConfig::default()),
			HistogramMode::Both => PromHistogram::new_classic_and_native(
				self.buckets.iter().copied(),
				NativeHistogramConfig::default(),
			),
		}
	}
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct BuildLabel {
	tag: &'static str,
}

#[derive(Debug)]
pub struct Metrics {
	pub requests: Counter,
	pub requests_active: Family<BackendLabels, Gauge>,
	pub request_duration: Histogram<Prehashed<HTTPLabels>>,
	pub request_processing_duration: Histogram<MinimalHTTPLabels>,
	pub substrate_route_duration: Histogram<SubstrateRouteLabels>,
	pub response_processing_duration: Histogram<MinimalHTTPLabels>,
	pub response_bytes: Family<Prehashed<HTTPLabels>, counter::Counter>,

	pub mcp_requests: Family<MCPCall, counter::Counter>,

	pub gen_ai_token_usage: Histogram<GenAILabelsTokenUsage>,
	pub gen_ai_cost: Family<EncodeArc<GenAILabels>, counter::Counter<f64>>,
	pub gen_ai_request_duration: Histogram<GenAIRequestDurationLabels>,
	pub gen_ai_time_per_output_token: Histogram<EncodeArc<GenAILabels>>,
	pub gen_ai_time_to_first_token: Histogram<EncodeArc<GenAILabels>>,
	pub gen_ai_inter_chunk_latency: Histogram<EncodeArc<GenAILabels>>,

	pub tls_handshake_duration: Histogram<TCPLabels>,

	pub downstream_connection: TCPCounter,
	pub tcp_downstream_rx_bytes: Family<TCPLabels, counter::Counter>,
	pub tcp_downstream_tx_bytes: Family<TCPLabels, counter::Counter>,
	pub downstream_connections_shed: Family<AdmissionLabels, counter::Counter>,
	pub requests_shed: Family<AdmissionLabels, counter::Counter>,

	pub upstream_connect_duration: Histogram<ConnectLabels>,
	pub upstream_connections_active: Family<BackendLabels, Gauge>,
	pub upstream_call_duration: Histogram<OutboundCallLabels>,

	// metrics for guardrail checks (allow/mask/reject) for request/response
	pub guardrail_checks: Family<GuardrailLabels, counter::Counter>,

	pub cost_catalog_lookups: Family<CostCatalogLookupLabels, counter::Counter>,

	pub oauth_token_cache_lookups: Family<OAuthTokenCacheLookupLabels, counter::Counter>,
	pub oauth_token_cache_skips: Family<OAuthTokenCacheSkipLabels, counter::Counter>,
	pub oauth_token_fetches: Family<OAuthTokenFetchLabels, counter::Counter>,
	pub oauth_token_fetch_duration: Histogram<OAuthGrantLabels>,

	// metrics for request retries
	pub retries: Counter,

	pub telemetry_export_records: Family<ExportRecordLabels, counter::Counter>,
	pub telemetry_export_requests: Family<ExportRequestLabels, counter::Counter>,

	// Number of requests currently waiting for a Substrate actor to become routable.
	pub substrate_request_parking_active: Gauge,

	pub label_limits: LabelLimits,
}

/// Label values that come from requests, each bounded by a [LabelValueLimit].
#[derive(Debug)]
pub struct LabelLimits {
	pub gen_ai_request_model: LabelValueLimit,
	pub gen_ai_response_model: LabelValueLimit,
	pub mcp_resource: LabelValueLimit,
}

pub const DEFAULT_LABEL_VALUE_LIMIT: usize = 1000;

impl LabelLimits {
	fn new(max: usize) -> Self {
		Self {
			gen_ai_request_model: LabelValueLimit::new("gen_ai_request_model", max),
			gen_ai_response_model: LabelValueLimit::new("gen_ai_response_model", max),
			mcp_resource: LabelValueLimit::new("resource", max),
		}
	}
}

/// Bounds the distinct values recorded for a label. A new value is only admitted when vouched for
/// (for example, the upstream accepted it); once admitted it is always recorded. Anything else is
/// recorded as `_OTHER`.
#[derive(Debug)]
pub struct LabelValueLimit {
	name: &'static str,
	max: usize,
	seen: arc_swap::ArcSwap<std::collections::HashSet<Strng>>,
	warned: std::sync::atomic::AtomicBool,
}

impl LabelValueLimit {
	fn new(name: &'static str, max: usize) -> Self {
		Self {
			name,
			max,
			seen: Default::default(),
			warned: Default::default(),
		}
	}

	pub fn limit(&self, value: Option<Strng>, admit: bool) -> Option<Strng> {
		let value = value?;
		{
			let seen = self.seen.load();
			if seen.contains(&value) {
				return Some(value);
			}
			if !admit {
				return Some(strng::literal!("_OTHER"));
			}
			if seen.len() >= self.max {
				if !self.warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
					warn!(
						"metric label {} reached its limit of {} distinct values; new values are recorded as \"_OTHER\" (set METRICS_LABEL_VALUE_LIMIT to raise it)",
						self.name, self.max
					);
				}
				return Some(strng::literal!("_OTHER"));
			}
		}
		// Admissions are bounded by the limit, so copying the set on each one is cheap overall and
		// keeps the lookup path lock-free.
		let mut admitted = false;
		self.seen.rcu(|seen| {
			admitted = seen.len() < self.max || seen.contains(&value);
			let mut seen = std::collections::HashSet::clone(seen);
			if admitted {
				seen.insert(value.clone());
			}
			seen
		});
		Some(if admitted {
			value
		} else {
			strng::literal!("_OTHER")
		})
	}
}

/// Collapses extension methods to `_OTHER`, following the OpenTelemetry `http.request.method` rules.
pub fn http_method_label(method: &http::Method) -> http::Method {
	static OTHER: std::sync::LazyLock<http::Method> =
		std::sync::LazyLock::new(|| http::Method::from_bytes(b"_OTHER").expect("valid method"));
	match *method {
		http::Method::GET
		| http::Method::HEAD
		| http::Method::POST
		| http::Method::PUT
		| http::Method::DELETE
		| http::Method::CONNECT
		| http::Method::OPTIONS
		| http::Method::TRACE
		| http::Method::PATCH => method.clone(),
		_ if method.as_str() == "QUERY" => method.clone(),
		_ => OTHER.clone(),
	}
}

// FilteredRegistry is a wrapper around Registry that allows to filter out certain metrics.
// Note: this currently only excludes them from the registry, but the underlying metrics are still
// stored. This can result in memory cost, etc to store the labels.
// A more robust future solution would be to have a sort of `Disabled` metric that does not store;
// note that even still, we would be computing the labels (and then dropping them), but in many cases
// the same labels are shared by many metrics, and are cheap to construct, so likely not a major concern.
struct FilteredRegistry<'a, R> {
	registry: &'a mut R,
	removes: FzHashSet<String>,
}

impl<R: MetricRegistry> FilteredRegistry<'_, R> {
	fn should_skip(&self, name: &str, unit: Option<&Unit>) -> bool {
		let mut names = vec![
			name.to_string(),
			format!("{}_total", name),
			format!("{}_{}_total", agent_core::metrics::PREFIX, name),
			format!("{}_{}", agent_core::metrics::PREFIX, name),
		];
		if let Some(unit) = unit {
			names.extend_from_slice(&[
				format!("{}_{}", name, unit.as_str()),
				format!("{}_{}_total", name, unit.as_str()),
				format!(
					"{}_{}_{}_total",
					agent_core::metrics::PREFIX,
					name,
					unit.as_str()
				),
				format!("{}_{}_{}", agent_core::metrics::PREFIX, name, unit.as_str()),
			])
		}

		for n in names.into_iter() {
			let exclude = self.removes.contains(&n);
			trace!(name = n, exclude, "check metric for exclusion");
			if exclude {
				return true;
			}
		}
		false
	}
	fn register(&mut self, name: impl Into<String>, help: impl Into<String>, metric: impl Metric) {
		let name = name.into();
		if self.should_skip(&name, None) {
			debug!("skip register metric: {}", name);
			return;
		}
		self.registry.register(name, help, metric);
	}

	fn register_with_unit(
		&mut self,
		name: impl Into<String>,
		help: impl Into<String>,
		unit: Unit,
		metric: impl Metric,
	) {
		let name = name.into();
		if self.should_skip(&name, Some(&unit)) {
			debug!("skip register metric: {}_{}", name, unit.as_str());
			return;
		}
		self.registry.register_with_unit(name, help, unit, metric);
	}
}

impl Metrics {
	pub fn with_label_value_limit(mut self, limit: usize) -> Self {
		self.label_limits = LabelLimits::new(limit);
		self
	}

	pub fn new<R: MetricRegistry>(
		registry: &mut R,
		removes: FzHashSet<String>,
		histogram_mode: HistogramMode,
	) -> Self {
		let mut registry = FilteredRegistry { registry, removes };
		registry.register(
			"build",
			"Agentgateway build information",
			Info::new(BuildLabel {
				tag: version::BuildInfo::new().version,
			}),
		);

		let gen_ai_token_usage = histogram_family(histogram_mode, &TOKEN_USAGE_BUCKET);
		registry.register(
			"gen_ai_client_token_usage",
			"Number of tokens used per request",
			gen_ai_token_usage.clone(),
		);

		let gen_ai_cost = Family::<EncodeArc<GenAILabels>, _>::default();
		registry.register_with_unit(
			"gen_ai_client_cost",
			"Cumulative USD cost of generative AI requests",
			Unit::Other("usd".to_string()),
			gen_ai_cost.clone(),
		);

		let gen_ai_request_duration = histogram_family(histogram_mode, &REQUEST_DURATION_BUCKET);
		registry.register(
			"gen_ai_server_request_duration",
			"Duration of a generative AI request in seconds; failed operations have error_type=\"_OTHER\" and successful operations omit the label",
			gen_ai_request_duration.clone(),
		);

		let gen_ai_time_per_output_token = histogram_family(histogram_mode, &OUTPUT_TOKEN_BUCKET);
		registry.register(
			"gen_ai_server_time_per_output_token",
			"Time to generate each output token for a given request",
			gen_ai_time_per_output_token.clone(),
		);

		let gen_ai_time_to_first_token = histogram_family(histogram_mode, &FIRST_TOKEN_BUCKET);
		registry.register(
			"gen_ai_server_time_to_first_token",
			"Time to generate the first token for a given request",
			gen_ai_time_to_first_token.clone(),
		);

		let gen_ai_inter_chunk_latency = histogram_family(histogram_mode, &OUTPUT_TOKEN_BUCKET);
		registry.register(
			"gen_ai_server_inter_chunk_latency",
			"Time between consecutive output chunks for a given request",
			gen_ai_inter_chunk_latency.clone(),
		);

		Metrics {
			label_limits: LabelLimits::new(DEFAULT_LABEL_VALUE_LIMIT),
			substrate_request_parking_active: {
				let m = Gauge::default();
				registry.register(
					"substrate_request_parking_active",
					"Number of requests waiting for a Substrate actor to become routable",
					m.clone(),
				);
				m
			},
			requests: build(
				&mut registry,
				"requests",
				"The total number of HTTP requests sent",
			),
			requests_active: {
				let m = Family::<BackendLabels, Gauge>::default();
				registry.register(
					"requests_active",
					"Number of HTTP requests to a backend currently awaiting a complete response",
					m.clone(),
				);
				m
			},
			guardrail_checks: {
				let m = Family::<GuardrailLabels, _>::default();
				registry.register(
					"guardrail_checks",
					"Total number of guardrail checks",
					m.clone(),
				);
				m
			},
			cost_catalog_lookups: {
				let m = Family::<CostCatalogLookupLabels, _>::default();
				registry.register(
					"cost_catalog_lookups",
					"Total number of model cost catalog lookups by resolution status",
					m.clone(),
				);
				m
			},
			oauth_token_cache_lookups: {
				let m = Family::<OAuthTokenCacheLookupLabels, _>::default();
				registry.register(
					"oauth_token_cache_lookups",
					"Total number of OAuth token cache lookups by grant and result",
					m.clone(),
				);
				m
			},
			oauth_token_cache_skips: {
				let m = Family::<OAuthTokenCacheSkipLabels, _>::default();
				registry.register(
					"oauth_token_cache_skips",
					"Total number of issued OAuth tokens returned without being cached, by reason",
					m.clone(),
				);
				m
			},
			oauth_token_fetches: {
				let m = Family::<OAuthTokenFetchLabels, _>::default();
				registry.register(
					"oauth_token_fetches",
					"Total number of OAuth token endpoint calls by grant and result",
					m.clone(),
				);
				m
			},
			oauth_token_fetch_duration: {
				let m = histogram_family(histogram_mode, &HTTP_REQUEST_DURATION_BUCKET);
				registry.register_with_unit(
					"oauth_token_fetch_duration",
					"Duration of OAuth token endpoint calls (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			downstream_connection: build(
				&mut registry,
				"downstream_connections",
				"The total number of downstream connections and UDP sessions established",
			),
			downstream_connections_shed: build(
				&mut registry,
				"downstream_connections_shed",
				"Total downstream connections closed by the active connection limit",
			),
			requests_shed: build(
				&mut registry,
				"requests_shed",
				"Total downstream requests rejected by the in-flight request limit",
			),

			mcp_requests: build(
				&mut registry,
				"mcp_requests",
				"Total number of MCP requests",
			),

			gen_ai_token_usage,
			gen_ai_cost,
			gen_ai_request_duration,
			gen_ai_time_per_output_token,
			gen_ai_time_to_first_token,
			gen_ai_inter_chunk_latency,

			response_bytes: {
				let m = Family::<Prehashed<HTTPLabels>, _>::default();
				registry.register_with_unit(
					"response",
					"Total HTTP response bytes received",
					Unit::Bytes,
					m.clone(),
				);
				m
			},
			request_duration: {
				let m = histogram_family(histogram_mode, &HTTP_REQUEST_DURATION_BUCKET);
				registry.register_with_unit(
					"request_duration",
					"Duration of HTTP requests (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			request_processing_duration: {
				let m = histogram_family(histogram_mode, &PROCESSING_DURATION_BUCKETS);
				registry.register_with_unit(
					"request_processing",
					"Duration from receiving an HTTP request to sending the primary outbound call (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			substrate_route_duration: {
				let m = histogram_family(histogram_mode, &HTTP_REQUEST_DURATION_BUCKET);
				registry.register_with_unit(
					"atenet_router_route_duration",
					"Time from receiving a Substrate request to resolving its worker endpoint",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			response_processing_duration: {
				let m = histogram_family(histogram_mode, &PROCESSING_DURATION_BUCKETS);
				registry.register_with_unit(
					"response_processing",
					"Duration from receiving the primary outbound response to sending the HTTP response (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			tcp_downstream_rx_bytes: {
				let m = Family::<TCPLabels, _>::default();
				registry.register_with_unit(
					"downstream_received",
					"Total bytes received from downstream TCP connections and UDP sessions",
					Unit::Bytes,
					m.clone(),
				);
				m
			},
			tcp_downstream_tx_bytes: {
				let m = Family::<TCPLabels, _>::default();
				registry.register_with_unit(
					"downstream_sent",
					"Total bytes sent to downstream TCP connections and UDP sessions",
					Unit::Bytes,
					m.clone(),
				);
				m
			},
			upstream_connect_duration: {
				let m = histogram_family(histogram_mode, &CONNECT_DURATION_BUCKET);
				registry.register_with_unit(
					"upstream_connect_duration",
					"Duration to establish upstream connection (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			upstream_connections_active: {
				let m = Family::<BackendLabels, Gauge>::default();
				registry.register(
					"upstream_connections_active",
					"Number of currently open upstream connections",
					m.clone(),
				);
				m
			},
			upstream_call_duration: {
				let m = histogram_family(histogram_mode, &HTTP_REQUEST_DURATION_BUCKET);
				registry.register_with_unit(
					"upstream_call_duration",
					"Duration of outbound calls made by agentgateway (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			tls_handshake_duration: {
				let m = histogram_family(histogram_mode, &CONNECT_DURATION_BUCKET);
				registry.register_with_unit(
					"tls_handshake_duration",
					"Duration to complete inbound TLS/HTTPS handshake (seconds)",
					Unit::Seconds,
					m.clone(),
				);
				m
			},
			retries: build(
				&mut registry,
				"retries",
				"The total number of request retries",
			),
			telemetry_export_records: {
				let m = Family::<ExportRecordLabels, _>::default();
				registry.register(
					"telemetry_export_records",
					"Total number of OTLP log and span records by export outcome",
					m.clone(),
				);
				m
			},
			telemetry_export_requests: {
				let m = Family::<ExportRequestLabels, _>::default();
				registry.register(
					"telemetry_export_requests",
					"Total number of OTLP export requests by result",
					m.clone(),
				);
				m
			},
		}
	}
}

/// Increments a gauge for as long as the guard is alive.
#[derive(Debug)]
pub struct GaugeGuard(Gauge);

impl GaugeGuard {
	pub fn new(gauge: Gauge) -> Self {
		gauge.inc();
		Self(gauge)
	}
}

impl Drop for GaugeGuard {
	fn drop(&mut self) {
		self.0.dec();
	}
}

fn histogram_family<T>(mode: HistogramMode, buckets: &'static [f64]) -> Histogram<T>
where
	T: Clone + std::hash::Hash + Eq,
{
	Family::new_with_constructor(HistogramConstructor { mode, buckets })
}

fn build<T: Clone + std::hash::Hash + Eq + Send + Sync + Debug + EncodeLabelSet + 'static>(
	registry: &mut FilteredRegistry<'_, impl MetricRegistry>,
	name: &str,
	help: &str,
) -> Family<T, counter::Counter> {
	let m = Family::<T, _>::default();
	registry.register(name, help, m.clone());
	m
}

// https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/#metric-gen_aiclienttokenusage
const TOKEN_USAGE_BUCKET: [f64; 14] = [
	1., 4., 16., 64., 256., 1024., 4096., 16384., 65536., 262144., 1048576., 4194304., 16777216.,
	67108864.,
];
// https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/#metric-gen_aiserverrequestduration
const REQUEST_DURATION_BUCKET: [f64; 14] = [
	0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.64, 1.28, 2.56, 5.12, 10.24, 20.48, 40.96, 81.92,
];
// Finer-grained, exponentially growing buckets for TCP/TLS connect.
// Keep in seconds (Prometheus convention). Prioritize sub-second resolution, with a few larger outlier buckets.
const CONNECT_DURATION_BUCKET: [f64; 10] = [
	0.0005, // 0.5 ms
	0.0015, // 1.5 ms
	0.0043, // 4.3 ms
	0.0126, // 12.6 ms
	0.0368, // 36.8 ms
	0.108,  // 108 ms
	0.316,  // 316 ms
	0.924,  // 924 ms
	2.71,   // 2.71 s
	8.0,    // 8 s
];
// HTTP request duration buckets - general purpose for all HTTP traffic
// Covers 1ms to ~80 seconds with exponential growth
const HTTP_REQUEST_DURATION_BUCKET: [f64; 14] = [
	0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 80.0,
];
// Internal processing time
// Covers 50us to 250ms with growth.
const PROCESSING_DURATION_BUCKETS: [f64; 10] = [
	0.00005, // 50us
	0.0001,  // 100us
	0.00025, // 250us
	0.0005,  // 500us
	0.001,   // 1ms
	0.0025,  // 2.5ms
	0.005,   // 5ms
	0.01,    // 10ms
	0.05,    // 50ms
	0.25,    // 250ms
];

// https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/#metric-gen_aiservertime_per_output_token
// NOTE: the spec has SHOULD, but is not smart enough to handle the faster LLMs.
// We have added 0.001 (1000 TPS)
const OUTPUT_TOKEN_BUCKET: [f64; 14] = [
	0.001, 0.01, 0.025, 0.05, 0.075, 0.1, 0.15, 0.2, 0.3, 0.4, 0.5, 0.75, 1.0, 2.5,
];
// https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/#metric-gen_aiservertime_to_first_token
const FIRST_TOKEN_BUCKET: [f64; 16] = [
	0.001, 0.005, 0.01, 0.02, 0.04, 0.06, 0.08, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];

#[cfg(test)]
mod tests {
	use prometheus_client::encoding::prometheus_protobuf;
	use prometheus_client::registry::Registry;

	use super::*;

	#[test]
	fn histogram_mode_controls_collected_representations() {
		for (mode, want_classic, want_native) in [
			(HistogramMode::Classic, true, false),
			(HistogramMode::Native, false, true),
			(HistogramMode::Both, true, true),
		] {
			let mut registry = Registry::default();
			let metrics = Metrics::new(&mut registry, Default::default(), mode);
			metrics
				.request_duration
				.get_or_create(&Prehashed::new(HTTPLabels::default()))
				.observe(1.0);

			let families = prometheus_protobuf::encode(&registry).expect("protobuf encoding succeeds");
			let histogram = families
				.iter()
				.find(|family| family.name == "request_duration_seconds")
				.and_then(|family| family.metric.first())
				.and_then(|metric| metric.histogram.as_ref())
				.expect("request duration histogram is encoded");

			assert_eq!(!histogram.bucket.is_empty(), want_classic, "mode: {mode:?}");
			assert_eq!(
				!histogram.positive_span.is_empty(),
				want_native,
				"mode: {mode:?}"
			);
		}
	}
}
