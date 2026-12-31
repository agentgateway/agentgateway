use std::collections::HashMap;
use std::sync::Arc;

use agent_core::telemetry::ValueBag;
use itertools::Itertools;
use once_cell::sync::OnceCell;
use opentelemetry::trace::{SpanContext, SpanId, SpanKind, Status, TraceId, TraceState};
use opentelemetry::{InstrumentationScope, Key, KeyValue, TraceFlags};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanEvents, SpanLinks, SpanProcessor};
pub use traceparent::TraceParent;

use crate::mcp::MCPInfo;
use crate::telemetry::log::{CelLoggingExecutor, LoggingFields, RequestLog};
use crate::telemetry::otlp::{OtlpProcessor, Traces};
use crate::telemetry::semconv;
use crate::telemetry::semconv::attribute::{AGW_DURATION, AGW_ERROR, AGW_SPAN_ID, AGW_TRACE_ID};
use crate::types::agent::TracingConfig;
use crate::{a2a, cel};

const SPAN_EXCLUDED_ATTRIBUTES: [&str; 5] =
	["error", AGW_ERROR, AGW_TRACE_ID, AGW_SPAN_ID, AGW_DURATION];

#[derive(Clone, Debug)]
pub struct Tracer {
	pub provider: super::NonBlockingDrop<SdkTracerProvider>,
	pub processor: SharedSpanProcessor,
	pub fields: Arc<LoggingFields>,
	pub(crate) filter: Option<Arc<cel::Expression>>,
}

/// Decides whether a trace span should be exported given an optional CEL *keep* filter.
/// Keep semantics (matching `accessLog.filter`): when `filter` evaluates to `true`, the span is
/// exported (returns true); otherwise it is dropped. On eval error / missing fields, `eval_bool`
/// returns false, so the span is dropped. `None` => no filtering (always export).
pub(crate) fn should_export_span(filter: Option<&cel::Expression>, exec: &cel::Executor) -> bool {
	match filter {
		Some(f) => exec.eval_bool(f),
		None => true,
	}
}

#[derive(Clone)]
pub struct SharedSpanProcessor {
	inner: Arc<dyn SpanProcessor>,
}

impl std::fmt::Debug for SharedSpanProcessor {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SharedSpanProcessor").finish()
	}
}

impl SharedSpanProcessor {
	pub fn new(processor: impl SpanProcessor + 'static) -> Self {
		Self {
			inner: Arc::new(processor),
		}
	}

	pub fn emit(&self, span: SpanData) {
		SpanProcessor::on_end(self, span);
	}
}

impl SpanProcessor for SharedSpanProcessor {
	fn on_start(&self, span: &mut opentelemetry_sdk::trace::Span, cx: &opentelemetry::Context) {
		self.inner.on_start(span, cx);
	}

	fn on_end(&self, span: SpanData) {
		self.inner.on_end(span);
	}

	fn force_flush(&self) -> opentelemetry_sdk::error::OTelSdkResult {
		self.inner.force_flush()
	}

	fn shutdown_with_timeout(
		&self,
		timeout: std::time::Duration,
	) -> opentelemetry_sdk::error::OTelSdkResult {
		self.inner.shutdown_with_timeout(timeout)
	}

	fn set_resource(&mut self, _resource: &Resource) {
		// Processors are built with their resource. The provider may call this later on a cloned
		// wrapper, where the inner processor is no longer uniquely owned.
	}
}

#[allow(clippy::too_many_arguments)]
pub fn trace_span_data(
	name: impl Into<std::borrow::Cow<'static, str>>,
	span_kind: SpanKind,
	span: &TraceParent,
	parent: Option<(&TraceParent, bool)>,
	start_time: std::time::SystemTime,
	end_time: std::time::SystemTime,
	attributes: Vec<KeyValue>,
	status: Status,
) -> SpanData {
	let (parent_span_id, parent_span_is_remote) = parent
		.map(|(parent, remote)| (SpanId::from(parent.span_id), remote))
		.unwrap_or((SpanId::INVALID, false));
	SpanData {
		span_context: SpanContext::new(
			TraceId::from(span.trace_id),
			SpanId::from(span.span_id),
			TraceFlags::new(span.flags),
			false,
			TraceState::default(),
		),
		parent_span_id,
		parent_span_is_remote,
		span_kind,
		name: name.into(),
		start_time,
		end_time,
		attributes,
		dropped_attributes_count: 0,
		events: SpanEvents::default(),
		links: SpanLinks::default(),
		status,
		instrumentation_scope: InstrumentationScope::builder("agentgateway").build(),
	}
}

#[derive(serde::Serialize, serde::Deserialize, Default, Copy, Eq, PartialEq, Clone, Debug)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(crate::JsonSchema))]
pub enum Protocol {
	#[default]
	Grpc,
	Http,
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct DeprecatedConfig {
	pub endpoint: Option<String>,
	#[serde(serialize_with = "crate::serdes::ser_sensitive_header_map")]
	pub headers: HashMap<String, String>,
	pub protocol: Protocol,
	pub fields: LoggingFields,
	pub random_sampling: Option<Arc<cel::Expression>>,
	pub client_sampling: Option<Arc<cel::Expression>>,
	pub path: String,
}

impl Tracer {
	pub fn new(
		config: &TracingConfig,
		fields: Arc<LoggingFields>,
		policy_client: crate::proxy::httpproxy::PolicyClient,
	) -> anyhow::Result<Tracer> {
		// Important: this may be called from the dataplane runtime (policy lazy init),
		// but we want exporter tasks/spans to run on the admin runtime when available.
		let exporter_runtime = policy_client
			.inputs
			.cfg
			.admin_runtime_handle
			.clone()
			.unwrap_or_else(tokio::runtime::Handle::current);

		let defaults = GLOBAL_RESOURCE_DEFAULTS.get();
		let mut resource_builder = Resource::builder();
		if let Some(d) = defaults {
			for kv in &d.attrs {
				resource_builder = resource_builder.with_attribute(kv.clone());
			}
		}
		resource_builder = resource_builder.with_attribute(KeyValue::new(
			"service.version",
			agent_core::version::BuildInfo::new().version,
		));
		let exec = cel::Executor::new_empty();
		let mut tracer_name: Option<String> = None;
		for (name, expr) in config.resources.iter() {
			let name: &str = name.as_ref();
			if let Ok(value) = exec.eval(expr.as_ref()) {
				use opentelemetry::Value;
				let otel_value = match value {
					cel::Value::String(s) => {
						if name == "service.name" && tracer_name.is_none() {
							tracer_name = Some(s.to_string());
						}
						Value::String(s.to_string().into())
					},
					cel::Value::Int(i) => Value::I64(i),
					cel::Value::UInt(u) => Value::I64(u as i64),
					cel::Value::Float(f) => Value::F64(f),
					cel::Value::Bool(b) => Value::Bool(b),
					_ => {
						let json_str = value
							.json()
							.ok()
							.and_then(|j| serde_json::to_string(&j).ok())
							.unwrap_or_else(|| format!("{:?}", value));
						Value::String(json_str.into())
					},
				};
				resource_builder =
					resource_builder.with_attribute(KeyValue::new(name.to_string(), otel_value));
			}
		}
		let tracer_name = tracer_name
			.or_else(|| defaults.and_then(|d| d.service_name.clone()))
			.unwrap_or_else(|| "agentgateway".to_string());
		resource_builder = resource_builder.with_service_name(tracer_name.clone());

		// Build once and reuse in the provider
		let resource = resource_builder.build();

		let processor = SharedSpanProcessor::new(OtlpProcessor::<Traces>::new(
			policy_client,
			&config.target,
			config.protocol,
			&config.path,
			config.export.as_ref(),
			&resource,
			exporter_runtime,
		)?);
		let provider = SdkTracerProvider::builder()
			.with_resource(resource)
			.with_span_processor(processor.clone())
			.build();
		Ok(Tracer {
			provider: super::NonBlockingDrop::new(provider),
			processor,
			fields,
			filter: config.filter.clone(),
		})
	}

	pub fn shutdown(&self) {
		let _ = self.provider.shutdown();
	}

	pub fn send<'v>(
		&self,
		request: &RequestLog,
		end: &agent_core::Timestamp,
		cel_exec: &CelLoggingExecutor,
		protocol_span_name: Option<&str>,
		mcp: Option<&MCPInfo>,
		attrs: &[(&str, Option<ValueBag<'v>>)],
	) {
		let Some(out_span) = request.outgoing_span.as_ref() else {
			return;
		};
		if !out_span.is_sampled() {
			return;
		}
		if !should_export_span(self.filter.as_deref(), &cel_exec.executor) {
			return;
		}
		let start = request.start.as_system_time();
		let end = end.as_system_time();

		let names = request.cel.otel_attribute_names;
		let mcp_status_code = mcp
			.and_then(|mcp| mcp.error.as_ref())
			.map(|error| error.code.to_string());
		let mut base = attrs
			.iter()
			.filter(|(k, _)| !self.fields.has_otel(k))
			.cloned()
			.collect_vec();
		semconv::apply_otel_attributes(names, &mut base);
		semconv::apply_mcp_status_code(&mut base, mcp_status_code.as_deref());
		let mut attributes = base
			.iter()
			.filter(|(k, _)| !SPAN_EXCLUDED_ATTRIBUTES.contains(k))
			.filter_map(|(k, v)| v.as_ref().map(|v| (k, v)))
			.map(|(k, v)| KeyValue::new(Key::new(k.to_string()), to_otel(v)))
			.collect_vec();

		// To avoid lifetime issues need to store the expression before we give it to ValueBag reference.
		// TODO: we could allow log() to take a list of borrows and then a list of OwnedValueBag
		let raws = cel_exec.eval(&self.fields.add);
		let mut span_name = None;
		let mut additions = Vec::with_capacity(raws.len());
		for (k, v) in &raws {
			if k == "span.name"
				&& let Some(serde_json::Value::String(s)) = v
			{
				span_name = Some(s.clone());
			} else if let Some(v) = v {
				additions.push((k.as_ref(), Some(ValueBag::capture_serde1(v))));
			}
		}
		semconv::apply_otel_attributes(names, &mut additions);
		attributes.extend(additions.iter().filter_map(|(k, v)| {
			v.as_ref()
				.map(|v| KeyValue::new(Key::new(k.to_string()), to_otel(v)))
		}));

		let span_name = span_name.unwrap_or_else(|| {
			protocol_span_name.map(str::to_owned).unwrap_or_else(|| {
				match (&request.method, &request.path_match) {
					(Some(method), Some(path_match)) => format!("{method} {path_match}"),
					_ => "unknown".to_string(),
				}
			})
		});
		let mcp_message = !self.fields.has_otel("mcp.error.message");
		let status = request_span_status(request, mcp, mcp_message, &mut attributes);

		self.processor.emit(trace_span_data(
			span_name,
			SpanKind::Server,
			out_span,
			request.incoming_span.as_ref().map(|parent| (parent, true)),
			start,
			end,
			attributes,
			status,
		));
	}
}

fn request_span_status(
	request: &RequestLog,
	mcp: Option<&MCPInfo>,
	mcp_message: bool,
	attributes: &mut Vec<KeyValue>,
) -> Status {
	let Some((error_type, description)) = request_error(request, mcp, mcp_message) else {
		return Status::default();
	};
	if !attributes
		.iter()
		.any(|attribute| attribute.key.as_str() == "error.type")
	{
		attributes.push(KeyValue::new("error.type", error_type));
	}
	Status::error(description)
}

fn request_error(
	request: &RequestLog,
	mcp: Option<&MCPInfo>,
	mcp_message: bool,
) -> Option<(String, String)> {
	if let Some(error) = mcp
		.and_then(|mcp| mcp.error.as_ref())
		.filter(|error| semconv::mcp_server_error(error.code))
	{
		let description = if mcp_message {
			error.message.clone()
		} else {
			String::new()
		};
		return Some((error.code.to_string(), description));
	}
	if let Some(code) = request
		.grpc_status
		.load()
		.map(|code| tonic::Code::from_i32(i32::from(code)))
		.filter(|code| semconv::grpc_server_error(*code))
	{
		return Some((
			semconv::grpc_status_code(code).to_string(),
			request.error.clone().unwrap_or_default(),
		));
	}
	if let Some(error) = &request.error {
		return Some((
			request
				.reason
				.map(|reason| reason.to_string())
				.unwrap_or_else(|| "_OTHER".to_string()),
			error.clone(),
		));
	}
	if let Some(status) = request.status.filter(http::StatusCode::is_server_error) {
		return Some((status.as_u16().to_string(), String::new()));
	}
	if let Some(a2a) = request
		.a2a_response
		.as_ref()
		.filter(|a2a| a2a.outcome == a2a::ResponseOutcome::Error)
	{
		let error_type = a2a
			.error_reason
			.as_ref()
			.map(ToString::to_string)
			.or_else(|| a2a.error_code.map(|code| code.to_string()))
			.unwrap_or_else(|| "_OTHER".to_string());
		return Some((error_type, a2a.error_message.clone().unwrap_or_default()));
	}
	if mcp.is_some_and(MCPInfo::is_tool_error) {
		// _OTHER, not v0.1.0's tool_error: https://github.com/open-telemetry/semantic-conventions-genai/pull/759
		return Some(("_OTHER".to_string(), String::new()));
	}
	None
}

pub(crate) fn to_otel(v: &ValueBag) -> opentelemetry::Value {
	if let Some(b) = v.to_str() {
		opentelemetry::Value::String(b.to_string().into())
	} else if let Some(b) = v.to_i64() {
		opentelemetry::Value::I64(b)
	} else if let Some(b) = v.to_f64() {
		opentelemetry::Value::F64(b)
	} else if let Some(seq) = v.to_str_seq::<Vec<Option<std::borrow::Cow<str>>>>()
		&& let Some(seq) = seq
			.into_iter()
			.map(|s| s.map(|s| s.into_owned().into()))
			.collect::<Option<Vec<_>>>()
	{
		opentelemetry::Value::Array(opentelemetry::Array::String(seq))
	} else {
		opentelemetry::Value::String(v.to_string().into())
	}
}

#[derive(Clone, Debug)]
pub(crate) struct GlobalResourceDefaults {
	pub(crate) service_name: Option<String>,
	pub(crate) attrs: Vec<KeyValue>,
}

static GLOBAL_RESOURCE_DEFAULTS: OnceCell<GlobalResourceDefaults> = OnceCell::new();

pub(crate) fn global_resource_defaults() -> Option<&'static GlobalResourceDefaults> {
	GLOBAL_RESOURCE_DEFAULTS.get()
}

/// Initialize defaults using gateway name/namespace from config.
///
/// Per the OpenTelemetry specification, the standardized environment variables
/// `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES` are also respected.
/// Config-derived values take precedence over env vars, which in turn take
/// precedence over the compiled-in defaults.
pub fn set_resource_defaults_from_config(cfg: &crate::Config) {
	let pm = &cfg.proxy_metadata;
	let mut attrs: Vec<KeyValue> = Vec::new();

	// Start with attributes from OTEL_RESOURCE_ATTRIBUTES (lowest precedence).
	// Format: key1=value1,key2=value2
	if let Ok(env_attrs) = std::env::var("OTEL_RESOURCE_ATTRIBUTES") {
		for pair in env_attrs.split(',') {
			let pair = pair.trim();
			if let Some((k, v)) = pair.split_once('=') {
				let k = k.trim();
				let v = v.trim();
				if !k.is_empty() {
					attrs.push(KeyValue::new(k.to_string(), v.to_string()));
				}
			}
		}
	}

	// Config-derived attributes override env-sourced ones.
	let mut push_if_present = |k: &'static str, v: &str| {
		if !v.is_empty() {
			// Remove any env-sourced duplicate so config wins.
			attrs.retain(|kv| kv.key.as_str() != k);
			attrs.push(KeyValue::new(k, v.to_string()));
		}
	};

	push_if_present("k8s.pod.name", pm.pod_name.as_str());
	push_if_present("k8s.namespace.name", pm.pod_namespace.as_str());
	push_if_present("k8s.node.name", pm.node_name.as_str());
	if let Some(instance_ip) = &pm.instance_ip {
		attrs.retain(|kv| kv.key.as_str() != "k8s.pod.ip");
		attrs.push(KeyValue::new("k8s.pod.ip", instance_ip.clone()));
	}
	// `node_id` is derived from pod name/namespace, only set if we have those set
	if !pm.node_id.is_empty() && !pm.pod_name.is_empty() && !pm.pod_namespace.is_empty() {
		attrs.retain(|kv| kv.key.as_str() != "service.instance.id");
		attrs.push(KeyValue::new("service.instance.id", pm.node_id.clone()));
	}
	if let Some(ref self_id) = cfg.self_addr {
		attrs.retain(|kv| kv.key.as_str() != "host.name");
		attrs.push(KeyValue::new("host.name", self_id.hostname().to_string()));
	}
	// Use gateway name/namespace as authoritative service identity
	let (service_name, service_namespace) = if cfg.xds.address.is_some() {
		(cfg.xds.gateway.to_string(), cfg.xds.namespace.to_string())
	} else {
		(Default::default(), Default::default())
	};

	if !service_namespace.is_empty() {
		attrs.retain(|kv| kv.key.as_str() != "service.namespace");
		attrs.push(KeyValue::new("service.namespace", service_namespace));
	}

	// Resolve service name: config > OTEL_SERVICE_NAME env > default
	let resolved_service_name = if service_name.is_empty() {
		std::env::var("OTEL_SERVICE_NAME")
			.ok()
			.filter(|s| !s.is_empty())
	} else {
		Some(service_name)
	};

	let _ = GLOBAL_RESOURCE_DEFAULTS.set(GlobalResourceDefaults {
		service_name: resolved_service_name,
		attrs,
	});
}

mod traceparent {
	use std::fmt;

	use rand::RngExt;

	use crate::http::Request;
	use crate::http::x_headers::TRACEPARENT;

	/// Represents a traceparent, as defined by https://www.w3.org/TR/trace-context/
	#[derive(Clone, Eq, PartialEq)]
	pub struct TraceParent {
		pub version: u8,
		pub trace_id: u128,
		pub span_id: u64,
		pub flags: u8,
	}

	impl Default for TraceParent {
		fn default() -> Self {
			Self::new()
		}
	}

	impl TraceParent {
		pub fn new() -> Self {
			let mut rng = rand::rng();
			Self {
				version: 0,
				trace_id: rng.random(),
				span_id: rng.random(),
				flags: 0,
			}
		}
		pub fn insert_header(&self, req: &mut Request) {
			self.insert_headers(req.headers_mut());
		}
		pub fn insert_headers(&self, headers: &mut ::http::HeaderMap) {
			let hv = hyper::header::HeaderValue::from_bytes(format!("{self:?}").as_bytes()).unwrap();
			headers.insert(TRACEPARENT, hv);
		}
		pub fn from_request(req: &Request) -> Option<Self> {
			req
				.headers()
				.get(TRACEPARENT)
				.and_then(|b| b.to_str().ok())
				.and_then(|b| TraceParent::try_from(b).ok())
		}
		pub fn new_span(&self) -> Self {
			let mut rng = rand::rng();
			let mut cpy: TraceParent = self.clone();
			cpy.span_id = rng.random();
			cpy
		}
		pub fn trace_id(&self) -> String {
			format!("{:032x}", self.trace_id)
		}
		pub fn span_id(&self) -> String {
			format!("{:016x}", self.span_id)
		}
		pub fn is_sampled(&self) -> bool {
			(self.flags & 0x01) == 0x01
		}
		/// Only touches the sampled bit, so any other flags from the parent survive.
		pub fn set_sampled(&mut self, sampled: bool) {
			if sampled {
				self.flags |= 0x01;
			} else {
				self.flags &= !0x01;
			}
		}
	}

	impl fmt::Debug for TraceParent {
		fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
			write!(
				f,
				"{:02x}-{:032x}-{:016x}-{:02x}",
				self.version, self.trace_id, self.span_id, self.flags
			)
		}
	}

	impl fmt::Display for TraceParent {
		fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
			write!(f, "{:032x}", self.trace_id,)
		}
	}

	impl TryFrom<&str> for TraceParent {
		type Error = anyhow::Error;

		fn try_from(value: &str) -> Result<Self, Self::Error> {
			let segs: [&str; 4] = value
				.split('-')
				.collect::<Vec<_>>()
				.try_into()
				.map_err(|_| anyhow::anyhow!("traceparent malformed: expected 4 fields"))?;
			if [segs[0].len(), segs[1].len(), segs[2].len(), segs[3].len()] != [2, 32, 16, 2] {
				anyhow::bail!("traceparent malformed field lengths")
			}

			let version = u8::from_str_radix(segs[0], 16)?;
			let trace_id = u128::from_str_radix(segs[1], 16)?;
			let span_id = u64::from_str_radix(segs[2], 16)?;
			let flags = u8::from_str_radix(segs[3], 16)?;
			// W3C: version 0xff is forbidden, and all-zero trace-id / parent-id are invalid.
			if version == 0xff || trace_id == 0 || span_id == 0 {
				anyhow::bail!("traceparent has invalid W3C fields")
			}
			Ok(Self {
				version,
				trace_id,
				span_id,
				flags,
			})
		}
	}

	impl std::str::FromStr for TraceParent {
		type Err = anyhow::Error;

		fn from_str(value: &str) -> Result<Self, Self::Err> {
			Self::try_from(value)
		}
	}
}

#[cfg(test)]
mod tests {
	use std::future::ready;
	use std::net::SocketAddr;
	use std::sync::{Arc, Mutex};
	use std::time::Instant;

	use agent_core::{Timestamp, strng};
	use opentelemetry::trace::SpanKind;
	use opentelemetry_sdk::error::OTelSdkResult;
	use opentelemetry_sdk::trace::{SimpleSpanProcessor, SpanData, SpanExporter};
	use prometheus_client::registry::Registry;

	use super::*;
	use crate::llm::catalog::ModelCatalog;
	use crate::telemetry::log::{
		CelLogging, CelLoggingExecutor, LoggingFields, MetricFields, RequestLog,
	};
	use crate::telemetry::metrics::Metrics;
	use crate::transport::stream::TCPConnectionInfo;

	#[test]
	fn to_otel_exports_string_sequences_as_arrays() {
		let reasons = vec![strng::new("stop"), strng::new("length")];
		assert_eq!(
			to_otel(&ValueBag::capture_serde1(&reasons)),
			opentelemetry::Value::Array(opentelemetry::Array::String(vec![
				"stop".into(),
				"length".into()
			]))
		);
	}

	#[test]
	fn traceparent_parses_valid_and_rejects_malformed() {
		let valid = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
		assert_eq!(
			format!("{:?}", TraceParent::try_from(valid).unwrap()),
			valid
		);

		// 55 chars but no hyphens: must not panic on segment indexing.
		assert!(TraceParent::try_from("0".repeat(55).as_str()).is_err());
		// Wrong field count and wrong field lengths.
		assert!(TraceParent::try_from("00-4bf9-00f067aa0ba902b7-01").is_err());
		assert!(
			TraceParent::try_from("00-4bf92f3577b34da6a3ce929d0e0e47360-0f067aa0ba902b7-01").is_err()
		);
		// Non-hex in a correctly-shaped value.
		assert!(
			TraceParent::try_from("zz-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_err()
		);
		// W3C-invalid values: forbidden version, all-zero trace-id, all-zero parent-id.
		assert!(
			TraceParent::try_from("ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_err()
		);
		assert!(
			TraceParent::try_from("00-00000000000000000000000000000000-00f067aa0ba902b7-01").is_err()
		);
		assert!(
			TraceParent::try_from("00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01").is_err()
		);
	}

	#[derive(Clone, Debug, Default)]
	struct RecordingSpanExporter {
		spans: Arc<Mutex<Vec<SpanData>>>,
	}

	impl RecordingSpanExporter {
		fn finished_spans(&self) -> Vec<SpanData> {
			self.spans.lock().unwrap().clone()
		}
	}

	impl SpanExporter for RecordingSpanExporter {
		fn export(
			&self,
			batch: Vec<SpanData>,
		) -> impl std::future::Future<Output = OTelSdkResult> + Send {
			self.spans.lock().unwrap().extend(batch);
			ready(Ok(()))
		}
	}

	fn test_tracer() -> (Tracer, RecordingSpanExporter) {
		let exporter = RecordingSpanExporter::default();
		let processor = SharedSpanProcessor::new(SimpleSpanProcessor::new(exporter.clone()));
		let provider = SdkTracerProvider::builder()
			.with_span_processor(processor.clone())
			.build();
		(
			Tracer {
				provider: crate::telemetry::NonBlockingDrop::new(provider),
				processor,
				fields: Arc::new(LoggingFields::default()),
				filter: None,
			},
			exporter,
		)
	}

	fn test_request_log() -> RequestLog {
		let cel = CelLogging {
			cel_context: crate::cel::ContextBuilder::new(),
			filter: None,
			fields: LoggingFields::default(),
			otlp_filter: None,
			otlp_fields: LoggingFields::default(),
			metric_fields: MetricFields::default(),
			standard_attributes: LoggingFields::default(),
			database_fields: LoggingFields::default(),
			otel_attribute_names: Default::default(),
		};
		let mut registry = Registry::default();
		let metrics = Arc::new(Metrics::new(
			&mut registry,
			Default::default(),
			Default::default(),
		));
		RequestLog::new(
			cel,
			metrics,
			ModelCatalog::empty(),
			Timestamp::now(),
			TCPConnectionInfo {
				peer_addr: "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
				local_addr: "127.0.0.1:8080".parse::<SocketAddr>().unwrap(),
				start: Instant::now(),
				raw_peer_addr: None,
			},
		)
	}

	#[test]
	fn send_uses_incoming_span_as_parent_and_preserves_manual_ids() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.method = Some(http::Method::GET);
		request.path_match = Some(strng::new("/trace"));

		let mut incoming = TraceParent::new();
		incoming.flags = 1;
		let mut outgoing = incoming.new_span();
		outgoing.flags = 1;
		request.incoming_span = Some(incoming.clone());
		request.outgoing_span = Some(outgoing.clone());

		let filter = None;
		let fields = LoggingFields::default();
		let otlp_filter = None;
		let otlp_fields = LoggingFields::default();
		let metric_fields = Arc::new(MetricFields::default());
		let database_fields = LoggingFields::default();
		let standard_attributes = LoggingFields::default();
		let cel_exec = CelLoggingExecutor {
			executor: crate::cel::Executor::new_empty(),
			filter: &filter,
			fields: &fields,
			otlp_filter: &otlp_filter,
			otlp_fields: &otlp_fields,
			metric_fields: &metric_fields,
			standard_attributes: &standard_attributes,
			database_fields: &database_fields,
		};

		tracer.send(&request, &Timestamp::now(), &cel_exec, None, None, &[]);
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		assert_eq!(spans.len(), 1);
		let span = &spans[0];
		assert_eq!(span.span_kind, SpanKind::Server);
		assert_eq!(span.span_context.trace_id(), outgoing.trace_id.into());
		assert_eq!(span.span_context.span_id(), outgoing.span_id.into());
		assert_eq!(span.parent_span_id, incoming.span_id.into());
		assert!(span.parent_span_is_remote);
		assert!(span.links.iter().next().is_none());
	}

	/// A span forced by `parentNotSampled` reflects that decision in its own flags, and stays a
	/// child of the unsampled remote parent.
	#[test]
	fn send_exports_forced_span_from_unsampled_parent() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.method = Some(http::Method::GET);
		request.path_match = Some(strng::new("/trace"));

		let incoming = TraceParent::new();
		let mut outgoing = incoming.new_span();
		outgoing.set_sampled(true);
		assert!(!incoming.is_sampled());
		request.incoming_span = Some(incoming.clone());
		request.outgoing_span = Some(outgoing.clone());

		let filter = None;
		let fields = LoggingFields::default();
		let otlp_filter = None;
		let otlp_fields = LoggingFields::default();
		let metric_fields = Arc::new(MetricFields::default());
		let database_fields = LoggingFields::default();
		let standard_attributes = LoggingFields::default();
		let cel_exec = CelLoggingExecutor {
			executor: crate::cel::Executor::new_empty(),
			filter: &filter,
			fields: &fields,
			otlp_filter: &otlp_filter,
			otlp_fields: &otlp_fields,
			metric_fields: &metric_fields,
			standard_attributes: &standard_attributes,
			database_fields: &database_fields,
		};

		tracer.send(&request, &Timestamp::now(), &cel_exec, None, None, &[]);
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		assert_eq!(spans.len(), 1);
		let span = &spans[0];
		assert_eq!(span.span_context.trace_id(), outgoing.trace_id.into());
		assert_eq!(span.span_context.span_id(), outgoing.span_id.into());
		assert_eq!(span.parent_span_id, incoming.span_id.into());
		assert!(span.parent_span_is_remote);
		assert!(span.span_context.is_sampled());
	}

	#[test]
	fn send_skips_export_when_not_sampled() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		let outgoing = TraceParent::new();
		assert!(!outgoing.is_sampled());
		request.outgoing_span = Some(outgoing);

		let filter = None;
		let fields = LoggingFields::default();
		let otlp_filter = None;
		let otlp_fields = LoggingFields::default();
		let metric_fields = Arc::new(MetricFields::default());
		let database_fields = LoggingFields::default();
		let standard_attributes = LoggingFields::default();
		let cel_exec = CelLoggingExecutor {
			executor: crate::cel::Executor::new_empty(),
			filter: &filter,
			fields: &fields,
			otlp_filter: &otlp_filter,
			otlp_fields: &otlp_fields,
			metric_fields: &metric_fields,
			standard_attributes: &standard_attributes,
			database_fields: &database_fields,
		};

		tracer.send(&request, &Timestamp::now(), &cel_exec, None, None, &[]);
		let _ = tracer.provider.force_flush();

		assert!(exporter.finished_spans().is_empty());
	}

	fn test_llm_request() -> crate::llm::LLMRequest {
		crate::llm::LLMRequest {
			input_format: crate::llm::InputFormat::Responses,
			request_model: "test-model".into(),
			provider: "test-provider".into(),
			..Default::default()
		}
	}

	#[test]
	fn send_exports_gen_ai_server_error_status() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.status = Some(http::StatusCode::INTERNAL_SERVER_ERROR);
		request.llm_request = Some(test_llm_request());
		let mut outgoing = TraceParent::new();
		outgoing.flags = 1;
		request.outgoing_span = Some(outgoing);

		let filter = None;
		let fields = LoggingFields::default();
		let otlp_filter = None;
		let otlp_fields = LoggingFields::default();
		let metric_fields = Arc::new(MetricFields::default());
		let database_fields = LoggingFields::default();
		let standard_attributes = LoggingFields::default();
		let cel_exec = CelLoggingExecutor {
			executor: crate::cel::Executor::new_empty(),
			filter: &filter,
			fields: &fields,
			otlp_filter: &otlp_filter,
			otlp_fields: &otlp_fields,
			metric_fields: &metric_fields,
			standard_attributes: &standard_attributes,
			database_fields: &database_fields,
		};

		tracer.send(&request, &Timestamp::now(), &cel_exec, None, None, &[]);
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		assert_eq!(spans.len(), 1);
		assert_eq!(spans[0].status, Status::error(""));
		assert!(
			spans[0]
				.attributes
				.contains(&KeyValue::new("error.type", "500"))
		);
	}

	#[test]
	fn request_span_classifies_http_and_gen_ai_errors() {
		for (status, gen_ai, expected, expected_error_type) in [
			(http::StatusCode::OK, false, Status::default(), None),
			(
				http::StatusCode::TOO_MANY_REQUESTS,
				false,
				Status::default(),
				None,
			),
			(
				http::StatusCode::TOO_MANY_REQUESTS,
				true,
				Status::default(),
				None,
			),
			(
				http::StatusCode::INTERNAL_SERVER_ERROR,
				false,
				Status::error(""),
				Some("500"),
			),
		] {
			let mut request = test_request_log();
			request.status = Some(status);
			if gen_ai {
				request.llm_request = Some(test_llm_request());
			}
			let mut attributes = Vec::new();

			assert_eq!(
				request_span_status(&request, None, true, &mut attributes),
				expected,
				"status {status}, gen_ai {gen_ai}",
			);
			assert_eq!(
				attributes
					.iter()
					.find(|attribute| attribute.key.as_str() == "error.type")
					.map(|attribute| attribute.value.as_str().into_owned()),
				expected_error_type.map(str::to_string),
			);
		}
	}

	#[test]
	fn request_span_preserves_recorded_error_and_custom_error_type() {
		let mut request = test_request_log();
		request.error = Some("connection failed".to_string());
		request.reason = Some(crate::proxy::ProxyResponseReason::UpstreamFailure);
		let mut attributes = vec![KeyValue::new("error.type", "custom")];

		assert_eq!(
			request_span_status(&request, None, true, &mut attributes),
			Status::error("connection failed"),
		);
		assert_eq!(
			attributes
				.iter()
				.filter(|attribute| attribute.key.as_str() == "error.type")
				.count(),
			1,
		);
		assert!(attributes.contains(&KeyValue::new("error.type", "custom")));
	}

	fn span_error(
		request: &RequestLog,
		mcp: Option<&MCPInfo>,
		mcp_message: bool,
	) -> (Status, Option<String>) {
		let mut attributes = Vec::new();
		let status = request_span_status(request, mcp, mcp_message, &mut attributes);
		let error_type = attributes
			.iter()
			.find(|attribute| attribute.key.as_str() == "error.type")
			.map(|attribute| attribute.value.as_str().into_owned());
		(status, error_type)
	}

	#[test]
	fn request_span_classifies_grpc_server_errors() {
		use tonic::Code;
		for (code, expected) in [
			(Code::Ok, None),
			(Code::Cancelled, None),
			(Code::InvalidArgument, None),
			(Code::NotFound, None),
			(Code::PermissionDenied, None),
			(Code::ResourceExhausted, None),
			(Code::Unauthenticated, None),
			(Code::Unknown, Some("UNKNOWN")),
			(Code::DeadlineExceeded, Some("DEADLINE_EXCEEDED")),
			(Code::Unimplemented, Some("UNIMPLEMENTED")),
			(Code::Internal, Some("INTERNAL")),
			(Code::Unavailable, Some("UNAVAILABLE")),
			(Code::DataLoss, Some("DATA_LOSS")),
		] {
			let mut request = test_request_log();
			request.status = Some(http::StatusCode::OK);
			request.grpc_status.store(Some(code as u8));
			let expected_status = match expected {
				Some(_) => Status::error(""),
				None => Status::default(),
			};
			assert_eq!(
				span_error(&request, None, true),
				(expected_status, expected.map(str::to_string)),
				"{code:?}"
			);
		}

		let mut request = test_request_log();
		request.error = Some("upstream connect failed".to_string());
		request.reason = Some(crate::proxy::ProxyResponseReason::UpstreamFailure);
		request.grpc_status.store(Some(Code::Unavailable as u8));
		assert_eq!(
			span_error(&request, None, true),
			(
				Status::error("upstream connect failed"),
				Some("UNAVAILABLE".to_string())
			),
		);
	}

	fn mcp_with_error(code: i32) -> MCPInfo {
		MCPInfo {
			method_name: Some(strng::literal!("tools/call")),
			error: Some(crate::mcp::MCPError {
				code,
				message: "tool failed".to_string(),
			}),
			..Default::default()
		}
	}

	#[test]
	fn request_span_classifies_mcp_errors() {
		let mut request = test_request_log();
		request.status = Some(http::StatusCode::OK);
		for (code, error) in [
			(-32603, true),
			(-32000, true),
			(-32001, true),
			(-32042, true),
			(-32700, false),
			(-32600, false),
			(-32601, false),
			(-32602, false),
			(-32002, false),
		] {
			let expected = if error {
				(Status::error("tool failed"), Some(code.to_string()))
			} else {
				(Status::default(), None)
			};
			assert_eq!(
				span_error(&request, Some(&mcp_with_error(code)), true),
				expected,
				"{code}"
			);
		}

		assert_eq!(
			span_error(&request, Some(&mcp_with_error(-32603)), false),
			(Status::error(""), Some("-32603".to_string())),
		);

		let mut tool = MCPInfo {
			method_name: Some(strng::literal!("tools/call")),
			..Default::default()
		};
		tool.set_tool("server".into(), "echo".into());
		tool.tool.as_mut().unwrap().result = Some(serde_json::json!({"isError": true}));
		assert_eq!(
			span_error(&request, Some(&tool), true),
			(Status::error(""), Some("_OTHER".to_string())),
		);
		tool.tool.as_mut().unwrap().result = Some(serde_json::json!({"isError": false}));
		assert_eq!(
			span_error(&request, Some(&tool), true),
			(Status::default(), None)
		);

		request.status = Some(http::StatusCode::BAD_GATEWAY);
		assert_eq!(
			span_error(&request, Some(&mcp_with_error(-32603)), true),
			(Status::error("tool failed"), Some("-32603".to_string())),
		);
		assert_eq!(
			span_error(&request, Some(&mcp_with_error(-32602)), true),
			(Status::error(""), Some("502".to_string())),
		);
	}

	#[test]
	fn request_span_classifies_a2a_errors() {
		let response = |outcome, reason: Option<&str>, code: Option<i64>| a2a::ResponseInfo {
			outcome,
			error_code: code,
			error_reason: reason.map(Into::into),
			error_message: Some("Task not found".to_string()),
			result_kind: None,
			task_state: None,
			context_id: None,
		};
		use a2a::ResponseOutcome::{Error, Success};
		for (status, outcome, reason, code, expected) in [
			(
				http::StatusCode::OK,
				Error,
				Some("TASK_NOT_FOUND"),
				Some(-32001),
				Some((Status::error("Task not found"), "TASK_NOT_FOUND")),
			),
			(
				http::StatusCode::OK,
				Error,
				None,
				Some(-32001),
				Some((Status::error("Task not found"), "-32001")),
			),
			(
				http::StatusCode::OK,
				Error,
				None,
				None,
				Some((Status::error("Task not found"), "_OTHER")),
			),
			(
				http::StatusCode::NOT_FOUND,
				Error,
				Some("TASK_NOT_FOUND"),
				Some(-32001),
				Some((Status::error("Task not found"), "TASK_NOT_FOUND")),
			),
			(
				http::StatusCode::INTERNAL_SERVER_ERROR,
				Error,
				Some("TASK_NOT_FOUND"),
				Some(-32001),
				Some((Status::error(""), "500")),
			),
			(http::StatusCode::OK, Success, None, None, None),
		] {
			let mut request = test_request_log();
			request.status = Some(status);
			request.a2a_response = Some(response(outcome, reason, code));
			let expected = match expected {
				Some((status, error_type)) => (status, Some(error_type.to_string())),
				None => (Status::default(), None),
			};
			assert_eq!(
				span_error(&request, None, true),
				expected,
				"{status} {reason:?} {code:?}"
			);
		}
	}

	#[test]
	fn request_span_keeps_custom_error_type_for_protocol_errors() {
		let request = test_request_log();
		request.grpc_status.store(Some(tonic::Code::Internal as u8));
		let mut attributes = vec![KeyValue::new("error.type", "custom")];
		assert_eq!(
			request_span_status(
				&request,
				Some(&mcp_with_error(-32603)),
				true,
				&mut attributes
			),
			Status::error("tool failed"),
		);
		assert_eq!(attributes, [KeyValue::new("error.type", "custom")]);
	}

	#[test]
	fn should_export_span_keep_filter_cases() {
		use crate::cel::{Executor, Expression, snapshot_request, snapshot_response};

		// Keep-semantics: the expression returns `true` for spans we want to export.
		// Here we export everything except the noisy probe/SSE-connection spans.
		let keep_expr = Expression::new_strict(
			"!((request.method == 'GET' && response.code == 405) || (mcp != null && request.method == 'GET' && response.code == 200))",
		)
		.unwrap();

		fn req(method: ::http::Method) -> crate::http::Request {
			::http::Request::builder()
				.method(method)
				.uri("http://example.com/")
				.body(crate::http::Body::empty())
				.unwrap()
		}
		fn resp(code: u16) -> crate::http::Response {
			::http::Response::builder()
				.status(code)
				.body(crate::http::Body::empty())
				.unwrap()
		}

		let mcp = crate::mcp::MCPInfo {
			method_name: Some(strng::literal!("tools/call")),
			..Default::default()
		};

		// GET + 405, no mcp => drop (should_export == false)
		{
			let req_snap = snapshot_request(&mut req(::http::Method::GET), true);
			let resp_snap = snapshot_response(&mut resp(405));
			let exec = Executor::new_logger(
				Some(&req_snap),
				Some(&resp_snap),
				None,
				None,
				None,
				None,
				None,
			);
			assert!(!should_export_span(Some(&keep_expr), &exec));
		}

		// GET + 200, mcp present => drop (false)
		{
			let req_snap = snapshot_request(&mut req(::http::Method::GET), true);
			let resp_snap = snapshot_response(&mut resp(200));
			let exec = Executor::new_logger(
				Some(&req_snap),
				Some(&resp_snap),
				None,
				Some(&mcp),
				None,
				None,
				None,
			);
			assert!(!should_export_span(Some(&keep_expr), &exec));
		}

		// POST + 200, mcp present (tool call) => keep (true)
		{
			let req_snap = snapshot_request(&mut req(::http::Method::POST), true);
			let resp_snap = snapshot_response(&mut resp(200));
			let exec = Executor::new_logger(
				Some(&req_snap),
				Some(&resp_snap),
				None,
				Some(&mcp),
				None,
				None,
				None,
			);
			assert!(should_export_span(Some(&keep_expr), &exec));
		}

		// GET + 200, no mcp => keep (true)
		{
			let req_snap = snapshot_request(&mut req(::http::Method::GET), true);
			let resp_snap = snapshot_response(&mut resp(200));
			let exec = Executor::new_logger(
				Some(&req_snap),
				Some(&resp_snap),
				None,
				None,
				None,
				None,
				None,
			);
			assert!(should_export_span(Some(&keep_expr), &exec));
		}

		// GET + no response snapshot (unknown status) => expression errors => drop (false).
		// Under keep-semantics, eval errors fail closed (the span is dropped).
		{
			let req_snap = snapshot_request(&mut req(::http::Method::GET), true);
			let exec = Executor::new_logger(Some(&req_snap), None, None, None, None, None, None);
			assert!(!should_export_span(Some(&keep_expr), &exec));
		}

		// filter == None => keep (true)
		{
			let exec = Executor::new_empty();
			assert!(should_export_span(None, &exec));
		}
	}
}
