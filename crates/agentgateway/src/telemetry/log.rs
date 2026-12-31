use std::borrow::Cow;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use agent_core::metrics::{CustomField, EncodeArc, Prehashed};
use agent_core::strng::{RichStrng, Strng};
use agent_core::telemetry::{
	OptionExt, ValueBag, current_connection_id, current_request_id, debug, display, quoted, untrusted,
};
use agent_core::{Timestamp, strng};
use bytes::{Buf, Bytes};
use crossbeam::atomic::AtomicCell;
use frozen_collections::FzHashSet;
use http_body::Frame;
use indexmap::IndexMap;
use itertools::Itertools;
use opentelemetry::KeyValue;
use opentelemetry::trace::{SpanKind, Status};
use opentelemetry_proto::tonic::common::v1::{
	AnyValue as ProtoAnyValue, ArrayValue, KeyValue as ProtoKeyValue, any_value,
};
use opentelemetry_proto::tonic::logs::v1::{LogRecord as ProtoLogRecord, SeverityNumber};
use opentelemetry_sdk::Resource;
use rust_decimal::prelude::ToPrimitive;
use serde::de::DeserializeOwned;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use tracing::{Level, debug, trace};
use value_bag::visit::Visit;

use crate::cel::{ContextBuilder, Expression, LLMContext};
use crate::http::substrate::ateattr;
use crate::http::substrate::ateattr::{ResumeDisposition, RouteOutcome};
use crate::http::{Request, health};
use crate::llm::catalog::{CostLookupStatus, ModelCatalog};
use crate::llm::{DetectedOperation, InputFormat};
use crate::mcp::{MCPInfo, MCPOperation};
use crate::proxy::{ProxyResponseReason, dtrace};
use crate::telemetry::metrics::{
	CostCatalogLookupLabels, ErrorTypeLabel, GenAIErrorType, GenAILabels, GenAILabelsTokenUsage,
	GenAIRequestDurationLabels, HTTPLabels, MCPCall, MCPOutcome, Metrics, NamespacedName,
	OutboundCallKind, OutboundCallLabels, RouteIdentifier, SubstrateRouteLabels, http_method_label,
};
use crate::telemetry::trc::TraceParent;
use crate::telemetry::{log_store, semconv, trc};
use crate::transport::stream::{TCPConnectionInfo, TLSConnectionInfo};
use crate::types::agent::{BackendInfo, BindKey, ListenerName, RouteName, Target};
use crate::types::loadbalancer::ActiveHandle;
use crate::{a2a, cel, llm, mcp};

fn u64_to_i64(value: Option<u64>) -> Option<i64> {
	value.map(|value| value.min(i64::MAX as u64) as i64)
}

fn u128_to_i64(value: u128) -> i64 {
	value.min(i64::MAX as u128) as i64
}

struct DatabaseAttributes {
	json: Box<str>,
	agentgateway_user: Option<String>,
	agentgateway_group: Option<String>,
	user_agent_name: Option<String>,
}

struct HttpSemconvAttributes<'a> {
	client_address: String,
	server_address: Option<&'a str>,
	server_port: Option<u16>,
	url_scheme: &'a str,
	url_path: Option<&'a str>,
	url_query: Option<&'a str>,
	network_protocol_version: Option<&'static str>,
}

impl<'a> HttpSemconvAttributes<'a> {
	fn new(log: &'a RequestLog) -> Self {
		let (url_path, url_query) = log.path.as_deref().map_or((None, None), |path| {
			let (path, query) = semconv::path_and_query(path);
			(Some(path), query)
		});

		Self {
			client_address: log.tcp_info.peer_addr.ip().to_string(),
			server_address: log.host.as_deref(),
			server_port: log.server_port,
			url_scheme: log.scheme.as_ref().map_or_else(
				|| {
					if log.tls_info.is_some() {
						"https"
					} else {
						"http"
					}
				},
				|scheme| scheme.as_str(),
			),
			url_path,
			url_query,
			network_protocol_version: log.version.as_ref().and_then(semconv::protocol_version),
		}
	}

	fn apply<'b>(&'b self, attributes: &mut Vec<(&'b str, Option<ValueBag<'b>>)>) {
		attributes
			.reserve(1 + usize::from(self.server_port.is_some()) + usize::from(self.url_query.is_some()));

		for (key, value) in &mut *attributes {
			match *key {
				"src.addr" => {
					*value = Some(self.client_address.as_str().into());
				},
				"http.host" => {
					*value = self.server_address.map(Into::into);
				},
				"http.path" => {
					*value = self.url_path.map(Into::into);
				},
				"http.version" => {
					*value = self.network_protocol_version.map(Into::into);
				},
				_ => {},
			}
			*key = semconv::http_attribute(key);
		}

		attributes.push((semconv::attribute::URL_SCHEME, Some(self.url_scheme.into())));

		if let Some(port) = self.server_port {
			attributes.push((
				semconv::attribute::SERVER_PORT,
				Some(i64::from(port).into()),
			));
		}

		if let Some(query) = self.url_query {
			attributes.push((semconv::attribute::URL_QUERY, Some(query.into())));
		}
	}
}

pub(super) fn database_llm_payload(
	mode: Option<crate::types::frontend::DatabaseLlmMode>,
	input_messages: Option<&[agent_llm::types::NormalizedMessage]>,
	info: Option<&LLMContext>,
) -> Option<log_store::StoredRequestLogPayload> {
	if mode == Some(crate::types::frontend::DatabaseLlmMode::Metadata) {
		return None;
	}
	let request_prompt_json = if mode == Some(crate::types::frontend::DatabaseLlmMode::Full) {
		input_messages
			.and_then(|messages| serde_json::to_value(messages).ok())
			.or_else(|| {
				info?
					.prompt
					.as_ref()
					.and_then(|prompt| serde_json::to_value(prompt.as_ref()).ok())
			})
	} else {
		info?
			.prompt
			.as_ref()
			.and_then(|prompt| serde_json::to_value(prompt.as_ref()).ok())
	};
	let response_completion_json = if mode == Some(crate::types::frontend::DatabaseLlmMode::Full) {
		info.and_then(|info| {
			// Response capture exposes visible text and structured tool calls separately. Recombine them
			// into the same provider-neutral message shape used for the stored request.
			let mut parts = info
				.completion
				.iter()
				.flatten()
				// Tool-call-only responses may initialize completion capture with an empty string. Omitting
				// it prevents a phantom empty assistant message in the conversation view.
				.filter(|completion| !completion.trim().is_empty())
				.map(|completion| agent_llm::types::NormalizedMessagePart::text(completion.as_str().into()))
				.collect::<Vec<_>>();
			parts.extend(info.tool_calls.iter().flatten().map(|call| {
				agent_llm::types::NormalizedMessagePart::tool_call(
					call.id.clone(),
					call.name.clone(),
					call.arguments.clone(),
				)
			}));
			if parts.is_empty() {
				return None;
			}
			serde_json::to_value([agent_llm::types::NormalizedMessage {
				role: "assistant".into(),
				parts,
			}])
			.ok()
		})
	} else {
		info.and_then(|info| {
			info
				.completion
				.as_ref()
				.and_then(|completion| serde_json::to_value(completion).ok())
		})
	};
	(request_prompt_json.is_some() || response_completion_json.is_some()).then_some(
		log_store::StoredRequestLogPayload {
			request_prompt_json,
			response_completion_json,
		},
	)
}

fn database_attributes(kv: &[(&str, Option<ValueBag>)]) -> DatabaseAttributes {
	let mut agentgateway_user = None;
	let mut agentgateway_group = None;
	let mut user_agent_name = None;
	for (key, value) in kv {
		let Some(value) = value else {
			continue;
		};
		match *key {
			"agentgateway.user" => {
				agentgateway_user = string_attribute(value);
			},
			"agentgateway.group" => {
				agentgateway_group = string_attribute(value);
			},
			"user_agent.name" => {
				user_agent_name = string_attribute(value);
			},
			_ => {},
		}
	}
	let json = serde_json::to_string(&DatabaseAttributeMap(kv))
		.unwrap_or_else(|_| "{}".to_string())
		.into_boxed_str();
	DatabaseAttributes {
		json,
		agentgateway_user,
		agentgateway_group,
		user_agent_name,
	}
}

struct DatabaseAttributeMap<'a>(&'a [(&'a str, Option<ValueBag<'a>>)]);

impl Serialize for DatabaseAttributeMap<'_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		let len = self.0.iter().filter(|(_, value)| value.is_some()).count();
		let mut map = serializer.serialize_map(Some(len))?;
		for (key, value) in self.0 {
			if let Some(value) = value {
				map.serialize_entry(key, value)?;
			}
		}
		map.end()
	}
}

fn string_attribute(value: &ValueBag) -> Option<String> {
	struct StringVisitor(Option<String>);

	impl<'v> Visit<'v> for StringVisitor {
		fn visit_any(&mut self, _value: ValueBag) -> Result<(), value_bag::Error> {
			Ok(())
		}

		fn visit_str(&mut self, value: &str) -> Result<(), value_bag::Error> {
			let value = value.trim();
			if !value.is_empty() {
				self.0 = Some(value.to_string());
			}
			Ok(())
		}
	}

	let mut visitor = StringVisitor(None);
	let _ = value.visit(&mut visitor);
	visitor.0
}

fn user_agent_name(req: Option<&cel::RequestSnapshot>) -> Option<String> {
	let value = req?
		.headers
		.get(::http::header::USER_AGENT)?
		.to_str()
		.ok()?
		.trim();
	if value.is_empty() {
		return None;
	}
	let end = value
		.find(|c: char| c == '/' || c.is_ascii_whitespace() || c == ';' || c == '(')
		.unwrap_or(value.len());
	let name = value[..end].trim();
	(!name.is_empty()).then(|| name.to_string())
}

fn api_key_name(req: Option<&cel::RequestSnapshot>) -> Option<String> {
	req?
		.api_key
		.as_ref()?
		.metadata
		.get("name")?
		.as_str()
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map(ToOwned::to_owned)
}

/// AsyncLog is a wrapper around an item that can be atomically set.
/// The intent is to provide additional info to the log after we have lost the RequestLog reference,
/// generally for things that rely on the response body.
#[derive(Clone)]
pub struct AsyncLog<T>(Arc<AtomicCell<Option<T>>>);

impl<T: Clone> AsyncLog<T> {
	// load_clone is only a best-effort snapshot. It temporarily removes the value so it can clone it,
	// then stores the clone back. A concurrent store/non_atomic_mutate between those operations can be
	// lost when we restore `cur`, so callers must not rely on this as an atomic read.
	pub fn load_clone(&self) -> Option<T> {
		let cur = self.0.take();
		self.0.store(cur.clone());
		cur
	}
}

impl<T> AsyncLog<T> {
	// non_atomic_mutate is a racey method to modify the current value.
	// If there is no current value, a default is used.
	// This is NOT atomically safe; during the mutation, loads() on the item will be empty.
	// This is ok for our usage cases
	pub fn non_atomic_mutate(&self, f: impl FnOnce(&mut T)) {
		let Some(mut cur) = self.0.take() else {
			return;
		};
		f(&mut cur);
		self.0.store(Some(cur));
	}
}

impl<T: Default> AsyncLog<T> {
	// Like non_atomic_mutate, but initializes with T::default() when the cell is empty
	// instead of skipping the mutation.
	pub fn mutate_or_default(&self, f: impl FnOnce(&mut T)) {
		let mut cur = self.0.take().unwrap_or_default();
		f(&mut cur);
		self.0.store(Some(cur));
	}
}

impl<T> AsyncLog<T> {
	pub fn store(&self, v: Option<T>) {
		self.0.store(v)
	}
	pub fn take(&self) -> Option<T> {
		self.0.take()
	}
}

impl<T: Copy> AsyncLog<T> {
	pub fn load(&self) -> Option<T> {
		self.0.load()
	}
}

impl<T> Default for AsyncLog<T> {
	fn default() -> Self {
		AsyncLog(Arc::new(AtomicCell::new(None)))
	}
}

impl<T: Debug> Debug for AsyncLog<T> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("AsyncLog").finish_non_exhaustive()
	}
}

/// Per-request accumulator of prompt-guard guardrail evaluations.
pub type GuardrailLog = AsyncLog<Vec<cel::GuardrailInfo>>;

/// Per-request accumulator of mcpGuardrails dynamic metadata.
pub type McpGuardrailsLog = AsyncLog<mcp::guardrails::McpGuardrailsDynamicMetadata>;

#[derive(serde::Serialize, Debug, Clone)]
pub struct MetricsConfig {
	pub metric_fields: MetricFields,
	pub excluded_metrics: FzHashSet<String>,
	/// Maximum distinct values recorded for each label whose values come from requests.
	pub label_value_limit: usize,
}

impl Default for MetricsConfig {
	fn default() -> Self {
		Self {
			metric_fields: Default::default(),
			excluded_metrics: Default::default(),
			label_value_limit: crate::telemetry::metrics::DEFAULT_LABEL_VALUE_LIMIT,
		}
	}
}

#[derive(serde::Serialize, Debug, Clone)]
pub struct Config {
	/// Deprecated: use frontendPolicies.accessLog
	pub filter: Option<Arc<cel::Expression>>,
	/// Deprecated: use frontendPolicies.accessLog
	pub fields: LoggingFields,
	/// Compiled standard attributes, replaced on config reload and snapshotted per request.
	#[serde(skip)]
	pub standard_attributes: Arc<arc_swap::ArcSwap<LoggingFields>>,
	/// Compiled `standardAttributes.session`, replaced on config reload.
	#[serde(skip)]
	pub session: Arc<arc_swap::ArcSwapOption<cel::Expression>>,
	/// Level sets the level for logs
	pub level: String,
	/// Format sets the logging format (text or json)
	pub format: crate::LoggingFormat,
	/// Optional request log database sink.
	pub database: Option<crate::database::DatabaseConfig>,
	pub otel_attribute_names: semconv::OtelAttributeNames,
}

#[derive(serde::Serialize, Default, Clone, Debug)]
pub struct LoggingFields {
	pub remove: Arc<FzHashSet<String>>,
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
}

#[derive(serde::Serialize, Default, Clone, Debug)]
pub struct MetricFields {
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
}

#[derive(Clone, Debug)]
pub struct OrderedStringMap<V> {
	map: hashbrown::HashMap<Box<str>, V>,
	order: Box<[Box<str>]>,
}

impl<V> OrderedStringMap<V> {}

impl<V> OrderedStringMap<V> {
	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}
	pub fn len(&self) -> usize {
		self.map.len()
	}
	pub fn contains_key(&self, k: &str) -> bool {
		self.map.contains_key(k)
	}
	pub fn values_unordered(&self) -> impl Iterator<Item = &V> {
		self.map.values()
	}
	pub fn iter(&self) -> impl Iterator<Item = (&Box<str>, &V)> {
		self
			.order
			.iter()
			.map(|k| (k, self.map.get(k).expect("key must be present")))
	}
}

impl<V> Default for OrderedStringMap<V> {
	fn default() -> Self {
		Self {
			map: Default::default(),
			order: Default::default(),
		}
	}
}

impl<V: Serialize> Serialize for OrderedStringMap<V> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		let mut m = serializer.serialize_map(Some(self.len()))?;
		for (k, v) in self.iter() {
			m.serialize_entry(k.as_ref(), v)?;
		}
		m.end()
	}
}

impl<'de, V: DeserializeOwned> Deserialize<'de> for OrderedStringMap<V> {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let im = IndexMap::<String, V>::deserialize(deserializer)?;
		Ok(OrderedStringMap::from_iter(im))
	}
}

#[cfg(feature = "schema")]
impl<V: schemars::JsonSchema> schemars::JsonSchema for OrderedStringMap<V> {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		format!("OrderedStringMap_{}", V::schema_name()).into()
	}

	fn json_schema(schema_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		<std::collections::BTreeMap<String, V>>::json_schema(schema_gen)
	}
}

impl<K, V> FromIterator<(K, V)> for OrderedStringMap<V>
where
	K: AsRef<str>,
{
	fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
		let items = iter.into_iter().collect_vec();
		let order: Box<[Box<str>]> = items.iter().map(|(k, _)| k.as_ref().into()).collect();
		let map: hashbrown::HashMap<Box<str>, V> = items
			.into_iter()
			.map(|(k, v)| (k.as_ref().into(), v))
			.collect();
		Self { map, order }
	}
}

impl LoggingFields {
	pub fn has(&self, k: &str) -> bool {
		(!self.remove.is_empty() && self.remove.contains(k)) || self.add.contains_key(k)
	}

	pub fn has_otel(&self, k: &str) -> bool {
		if self.remove.is_empty() && self.add.is_empty() {
			return false;
		}
		self.has(k) || semconv::latest_attribute(k).is_some_and(|latest| self.has(latest))
	}

	/// Evaluates `standardAttributes.user`. Failed evaluations return `None`.
	pub fn eval_user<'a>(&'a self, executor: &'a cel::Executor<'a>) -> Option<cel::Value<'a>> {
		executor.eval(self.add.map.get("agentgateway.user")?).ok()
	}
}

fn rename_otel_log_attributes<'a>(
	names: semconv::OtelAttributeNames,
	duration: Duration,
	mcp_status_code: Option<&'a str>,
	attributes: &mut Vec<(&'a str, Option<ValueBag<'a>>)>,
) {
	if names == semconv::OtelAttributeNames::Legacy {
		return;
	}
	semconv::apply_otel_attributes(names, attributes);
	semconv::apply_mcp_status_code(attributes, mcp_status_code);
	for (key, value) in attributes {
		if *key == semconv::attribute::AGW_DURATION && value.is_some() {
			*value = Some(duration.as_secs_f64().into());
		}
	}
}

fn json_value_to_value_bag(v: &Value) -> ValueBag<'_> {
	// serde_json::Number::as_f64 also succeeds for integers; only convert numbers
	// that were actually stored as f64 so large integers stay exact.
	if let Value::Number(n) = v
		&& n.is_f64()
		&& let Some(f) = n.as_f64()
	{
		ValueBag::from_f64(f)
	} else {
		ValueBag::capture_serde1(v)
	}
}

/// The incoming trace context picks which setting applies: `random_sampling` when the request has
/// no trace, `client_sampling` when it has one that is sampled, `parent_not_sampled` when it has
/// one that is not.
#[derive(Debug, Default)]
pub struct TraceSampler {
	pub random_sampling: Option<Arc<cel::Expression>>,
	pub client_sampling: Option<Arc<cel::Expression>>,
	pub parent_not_sampled: Option<Arc<cel::Expression>>,
}

impl TraceSampler {
	/// Exactly one of the three settings applies to any given request.
	pub fn trace_sampled(&self, req: &Request, tp: Option<&TraceParent>) -> (bool, &'static str) {
		let TraceSampler {
			random_sampling,
			client_sampling,
			parent_not_sampled,
		} = &self;
		let eval = |expr: &Option<Arc<cel::Expression>>, default: bool| match expr {
			Some(e) => cel::Executor::new_request(req).eval_rng(e.as_ref()),
			None => default,
		};

		match tp {
			None => match eval(random_sampling, false) {
				true => (true, "sample (random)"),
				false => (false, "not sampled (random)"),
			},
			Some(tp) if tp.is_sampled() => match eval(client_sampling, true) {
				true => (true, "sample (client)"),
				false => (false, "not sampled (client)"),
			},
			Some(_) => match eval(parent_not_sampled, false) {
				true => (true, "sample (unsampled parent)"),
				false => (false, "not sampled (unsampled parent)"),
			},
		}
	}
}

#[derive(Debug)]
pub struct CelLogging {
	pub cel_context: cel::ContextBuilder,
	pub filter: Option<Arc<cel::Expression>>,
	pub fields: LoggingFields,
	pub otlp_filter: Option<Arc<cel::Expression>>,
	pub otlp_fields: LoggingFields,
	pub standard_attributes: LoggingFields,
	pub database_fields: LoggingFields,
	pub metric_fields: MetricFields,
	pub otel_attribute_names: semconv::OtelAttributeNames,
}

pub struct CelLoggingExecutor<'a> {
	pub executor: cel::Executor<'a>,
	pub filter: &'a Option<Arc<cel::Expression>>,
	pub fields: &'a LoggingFields,
	pub otlp_filter: &'a Option<Arc<cel::Expression>>,
	pub otlp_fields: &'a LoggingFields,
	pub standard_attributes: &'a LoggingFields,
	pub database_fields: &'a LoggingFields,
	pub metric_fields: &'a MetricFields,
}

impl<'a> CelLoggingExecutor<'a> {
	fn eval_filter(&self) -> bool {
		self.eval_filter_with(self.filter)
	}

	fn eval_otlp_filter(&self) -> bool {
		self.eval_filter_with(self.otlp_filter)
	}

	fn eval_filter_with(&self, filter: &Option<Arc<cel::Expression>>) -> bool {
		match filter.as_deref() {
			Some(f) => self.executor.eval_bool(f),
			None => true,
		}
	}

	pub fn eval(
		&self,
		fields: &'a OrderedStringMap<Arc<Expression>>,
	) -> Vec<(Cow<str>, Option<Value>)> {
		self.eval_keep_empty(fields, false)
	}

	pub fn eval_keep_empty(
		&self,
		fields: &'a OrderedStringMap<Arc<Expression>>,
		keep_empty: bool,
	) -> Vec<(Cow<str>, Option<Value>)> {
		let mut raws = Vec::with_capacity(fields.len());
		for (k, v) in fields.iter() {
			let field = self.executor.eval(v.as_ref());
			if let Err(err) = &field {
				trace!(target: "cel", ?err, expression=?v, "expression failed");
			}
			if let Ok(cel::Value::Null) = &field {
				trace!(target: "cel",  expression=?v, "expression evaluated to null");
			}
			let celv = field.ok().filter(|v| !matches!(v, cel::Value::Null));

			// We return Option here to match the schema but don't bother adding None values since they
			// will be dropped anyways
			if let Some(celv) = celv {
				Self::resolve_value(&mut raws, Cow::Borrowed(k.as_ref()), &celv, false);
			} else if keep_empty {
				raws.push((Cow::Borrowed(k.as_ref()), None));
			}
		}
		raws
	}

	fn resolve_value(
		raws: &mut Vec<(Cow<'a, str>, Option<Value>)>,
		k: Cow<'a, str>,
		celv: &cel::Value,
		always_flatten: bool,
	) {
		match agent_celx::FlattenSignal::from_value(celv) {
			Some(agent_celx::FlattenSignal::List(li)) => {
				raws.reserve(li.len());
				for (idx, v) in li.as_ref().iter().enumerate() {
					Self::resolve_value(raws, Cow::Owned(format!("{k}.{idx}")), v, false);
				}
				return;
			},
			Some(agent_celx::FlattenSignal::ListRecursive(li)) => {
				raws.reserve(li.len());
				for (idx, v) in li.as_ref().iter().enumerate() {
					Self::resolve_value(raws, Cow::Owned(format!("{k}.{idx}")), v, true);
				}
				return;
			},
			Some(agent_celx::FlattenSignal::Map(m)) => {
				raws.reserve(m.len());
				for (mk, mv) in m.iter() {
					Self::resolve_value(raws, Cow::Owned(format!("{k}.{mk}")), mv, false);
				}
				return;
			},
			Some(agent_celx::FlattenSignal::MapRecursive(m)) => {
				raws.reserve(m.len());
				for (mk, mv) in m.iter() {
					Self::resolve_value(raws, Cow::Owned(format!("{k}.{mk}")), mv, true);
				}
				return;
			},
			None => {},
		}

		if always_flatten {
			match celv {
				cel::Value::List(li) => {
					raws.reserve(li.len());
					for (idx, v) in li.as_ref().iter().enumerate() {
						let nk = Cow::Owned(format!("{k}.{idx}"));
						Self::resolve_value(raws, nk, v, true);
					}
				},
				cel::Value::Map(m) => {
					raws.reserve(m.len());
					for (mk, mv) in m.iter() {
						let nk = Cow::Owned(format!("{k}.{mk}"));
						Self::resolve_value(raws, nk, mv, true);
					}
				},
				_ => raws.push((k, celv.json().ok())),
			}
		} else {
			raws.push((k, celv.json().ok()));
		}
	}

	fn eval_additions(&self) -> Vec<(Cow<str>, Option<Value>)> {
		self.eval(&self.fields.add)
	}

	fn eval_otlp_additions(&self) -> Vec<(Cow<str>, Option<Value>)> {
		self.eval(&self.otlp_fields.add)
	}

	fn eval_standard_attributes(&self) -> Vec<(Cow<str>, Option<Value>)> {
		self.eval(&self.standard_attributes.add)
	}

	fn eval_database_additions(&self) -> Vec<(Cow<str>, Option<Value>)> {
		self.eval(&self.database_fields.add)
	}
}

impl CelLogging {
	pub fn new(cfg: Config, metrics: MetricsConfig) -> Self {
		let standard_attributes = cfg.standard_attributes.load().as_ref().clone();
		let mut cel_context = cel::ContextBuilder::new();
		if let Some(f) = &cfg.filter {
			cel_context.register_log_expression(f.as_ref());
		}
		for v in cfg.fields.add.values_unordered() {
			cel_context.register_log_expression(v.as_ref());
		}
		for v in standard_attributes.add.values_unordered() {
			cel_context.register_log_expression(v.as_ref());
		}
		for v in metrics.metric_fields.add.values_unordered() {
			cel_context.register_log_expression(v.as_ref());
		}
		if cfg.database.is_some() {
			cel_context.register_log_request();
		}

		Self {
			cel_context,
			filter: cfg.filter,
			fields: cfg.fields,
			otlp_filter: None,
			otlp_fields: LoggingFields::default(),
			standard_attributes,
			database_fields: LoggingFields::default(),
			metric_fields: metrics.metric_fields,
			otel_attribute_names: cfg.otel_attribute_names,
		}
	}

	pub fn register(&mut self, fields: &LoggingFields) {
		for v in fields.add.values_unordered() {
			self.cel_context.register_log_expression(v.as_ref());
		}
	}

	pub fn ctx(&mut self) -> &mut ContextBuilder {
		&mut self.cel_context
	}

	pub fn build<'a>(&'a self, inputs: CelLoggingBuildInputs<'a>) -> CelLoggingExecutor<'a> {
		let CelLogging {
			cel_context: _,
			filter,
			fields,
			otlp_filter,
			otlp_fields,
			standard_attributes,
			database_fields,
			metric_fields,
			otel_attribute_names: _,
		} = self;
		let mut executor = if inputs.req.is_none() && inputs.source_context.is_some() {
			// TCP case: use new_tcp_logger
			cel::Executor::new_tcp_logger(inputs.source_context, inputs.end_time)
		} else {
			// HTTP case: use new_logger
			cel::Executor::new_logger(
				inputs.req,
				inputs.resp,
				inputs.llm_response,
				inputs.mcp,
				inputs.guardrails,
				Some(inputs.end_time),
				inputs.proxy,
			)
		};
		executor.upstream_calls = inputs.upstream_calls;
		CelLoggingExecutor {
			executor,
			filter,
			fields,
			otlp_filter,
			otlp_fields,
			standard_attributes,
			database_fields,
			metric_fields,
		}
	}
}

pub struct CelLoggingBuildInputs<'a> {
	pub req: Option<&'a cel::RequestSnapshot>,
	pub resp: Option<&'a cel::ResponseSnapshot>,
	pub llm_response: Option<&'a LLMContext>,
	pub mcp: Option<&'a MCPInfo>,
	pub guardrails: Option<&'a Vec<cel::GuardrailInfo>>,
	pub end_time: &'a cel::RequestTime,
	pub proxy: Option<&'a cel::ProxyContext>,
	pub source_context: Option<&'a cel::SourceContext>,
	pub upstream_calls: Option<&'a Vec<crate::telemetry::upstream::UpstreamCall>>,
}

#[derive(Debug)]
pub struct DropOnLog {
	log: Option<RequestLog>,
	debug_tracer: Option<dtrace::DebugTracer>,
}

impl DropOnLog {
	pub fn as_mut(&mut self) -> Option<&mut RequestLog> {
		self.log.as_mut()
	}
	pub fn as_ref(&self) -> Option<&RequestLog> {
		self.log.as_ref()
	}
	pub fn with(&mut self, f: impl FnOnce(&mut RequestLog)) {
		if let Some(l) = self.log.as_mut() {
			f(l)
		}
	}

	/// Computes (health, eviction_duration, restore_health) for finish_request.
	/// `unhealthy` should already be evaluated (preferably with the shared CEL executor when available).
	/// When no CEL expression is set, the default treats 5xx, connection failures, or server-side
	/// gRPC failures as unhealthy.
	#[cfg(test)]
	fn default_unhealthy(log: &RequestLog) -> bool {
		Self::default_unhealthy_for_status(log, log.status)
	}

	fn default_unhealthy_for_status(
		log: &RequestLog,
		status: Option<crate::http::StatusCode>,
	) -> bool {
		if matches!(
			log.backend_protocol,
			Some(cel::BackendProtocol::tcp | cel::BackendProtocol::udp)
		) {
			return log.backend_connect_failed;
		}
		status.is_none_or(|s| s.is_server_error())
			|| log.grpc_status.load().is_some_and(|status| {
				// Only codes indicating a backend failure; client-induced codes (INVALID_ARGUMENT,
				// NOT_FOUND, UNIMPLEMENTED, etc.) must not degrade backend health.
				matches!(
					tonic::Code::from(status as i32),
					tonic::Code::Unknown
						| tonic::Code::DeadlineExceeded
						| tonic::Code::Internal
						| tonic::Code::Unavailable
						| tonic::Code::DataLoss
				)
			})
	}

	fn eviction_unhealthy(
		log: &RequestLog,
		status: Option<crate::http::StatusCode>,
		cel_exec: &CelLoggingExecutor<'_>,
		health_policy: &Option<health::Policy>,
	) -> bool {
		let default_unhealthy = Self::default_unhealthy_for_status(log, status);
		let Some(policy) = health_policy else {
			return default_unhealthy;
		};
		let Some(expr) = &policy.unhealthy_expression else {
			return default_unhealthy;
		};
		cel_exec.executor.eval_bool(expr.as_ref())
	}

	/// Returns (health, eviction_duration, restore_health).
	fn eviction_decision(
		health_policy: &Option<health::Policy>,
		retry_backoff: Option<Duration>,
		retry_after: Option<Duration>,
		current_health: f64,
		consecutive_failure_count: u64,
		times_ejected: u64,
		unhealthy: bool,
	) -> (bool, Option<Duration>, Option<f64>) {
		let Some(policy) = health_policy else {
			let health = !unhealthy;
			return (health, None, None);
		};
		let fallback_duration = retry_after.or(retry_backoff);
		policy.eviction_decision(
			current_health,
			consecutive_failure_count,
			times_ejected,
			unhealthy,
			fallback_duration,
		)
	}

	fn add_llm_metrics(
		log: &RequestLog,
		route_identifier: &RouteIdentifier,
		duration: Duration,
		llm_response: Option<&LLMContext>,
		custom_metric_fields: &CustomField,
	) {
		let request = log.llm_request.as_ref();
		let Some(provider) = llm_response
			.map(|response| response.provider.clone())
			.or_else(|| request.map(|request| request.provider.clone()))
		else {
			return;
		};
		let request_model = llm_response
			.map(|response| response.request_model.clone())
			.or_else(|| request.map(|request| request.request_model.clone()));
		// The request model is client supplied, so only admit it once the upstream accepted it or the
		// catalog knows it.
		let admit_request_model = (log.error.is_none()
			&& log.status.is_some_and(|status| status.is_success()))
			|| llm_response.is_some_and(|response| {
				matches!(
					response.cost_status,
					Some(CostLookupStatus::Exact | CostLookupStatus::Unpriced)
				)
			})
			|| request_model.as_ref().is_some_and(|model| {
				log
					.model_catalog
					.snapshot()
					.model(provider.as_str(), model.as_str())
					.is_some()
			});
		let limits = &log.metrics.label_limits;
		let gen_ai_labels: EncodeArc<GenAILabels> = Arc::new(GenAILabels {
			gen_ai_operation_name: request
				.map(|request| gen_ai_operation_name(request.input_format))
				.map(RichStrng::from)
				.into(),
			gen_ai_system: provider.into(),
			gen_ai_request_model: limits
				.gen_ai_request_model
				.limit(request_model, admit_request_model)
				.into(),
			gen_ai_response_model: limits
				.gen_ai_response_model
				.limit(
					llm_response.and_then(|response| response.response_model.clone()),
					true,
				)
				.into(),
			custom: custom_metric_fields.clone(),
			route: route_identifier.clone(),
		})
		.into();

		log
			.metrics
			.gen_ai_request_duration
			.get_or_create(&GenAIRequestDurationLabels {
				common: gen_ai_labels.clone(),
				error: gen_ai_operation_failed(log)
					.then_some(ErrorTypeLabel {
						error_type: GenAIErrorType::Other,
					})
					.into(),
			})
			.observe(duration.as_secs_f64());

		if let Some(llm_response) = llm_response {
			if let Some(status) = llm_response.cost_status {
				log
					.metrics
					.cost_catalog_lookups
					.get_or_create(&CostCatalogLookupLabels {
						status,
						common: gen_ai_labels.clone(),
					})
					.inc();
				// Pair the lookup metric with a debug line so an operator can see *why* a
				// request wasn't priced (e.g. response model "gpt-5.5-2026-04-23" vs catalog
				// "gpt-5.5") without scraping metrics.
				match status {
					CostLookupStatus::Missing => debug!(
						provider = %llm_response.provider,
						request_model = llm_response.request_model.as_str(),
						response_model = ?llm_response.response_model,
						"no model cost: model not found in catalog"
					),
					CostLookupStatus::Unpriced => debug!(
						provider = %llm_response.provider,
						request_model = llm_response.request_model.as_str(),
						response_model = ?llm_response.response_model,
						"no model cost: model found but has no rates"
					),
					CostLookupStatus::Exact | CostLookupStatus::NoCatalog => {},
				}
			}
			if let Some(cost) = llm_response
				.cost
				.as_ref()
				.and_then(|cost| cost.total().to_f64())
			{
				log
					.metrics
					.gen_ai_cost
					.get_or_create(&gen_ai_labels)
					.inc_by(cost);
			}
			if let Some(it) = llm_response.input_tokens {
				log
					.metrics
					.gen_ai_token_usage
					.get_or_create(&GenAILabelsTokenUsage {
						gen_ai_token_type: strng::literal!("input").into(),
						common: gen_ai_labels.clone(),
					})
					.observe(it as f64)
			}
			if let Some(ot) = llm_response.output_tokens {
				log
					.metrics
					.gen_ai_token_usage
					.get_or_create(&GenAILabelsTokenUsage {
						gen_ai_token_type: strng::literal!("output").into(),
						common: gen_ai_labels.clone(),
					})
					.observe(ot as f64)
			}
			if let Some(crt) = llm_response.cached_input_tokens {
				log
					.metrics
					.gen_ai_token_usage
					.get_or_create(&GenAILabelsTokenUsage {
						gen_ai_token_type: strng::literal!("input_cache_read").into(),
						common: gen_ai_labels.clone(),
					})
					.observe(crt as f64)
			}
			if let Some(cwt) = llm_response.cache_creation_input_tokens {
				log
					.metrics
					.gen_ai_token_usage
					.get_or_create(&GenAILabelsTokenUsage {
						gen_ai_token_type: strng::literal!("input_cache_write").into(),
						common: gen_ai_labels.clone(),
					})
					.observe(cwt as f64)
			}
			if let Some(ttft) = llm_response
				.time_to_first_token
				.and_then(|duration| duration.0.to_std().ok())
			{
				log
					.metrics
					.gen_ai_time_to_first_token
					.get_or_create(&gen_ai_labels)
					.observe(ttft.as_secs_f64());
			}
			if let Some(time_per_output_token) = llm_response
				.time_per_output_token
				.and_then(|duration| duration.0.to_std().ok())
			{
				log
					.metrics
					.gen_ai_time_per_output_token
					.get_or_create(&gen_ai_labels)
					.observe(time_per_output_token.as_secs_f64());
			}
			if !llm_response.inter_chunk_latencies.is_empty() {
				let hist = log
					.metrics
					.gen_ai_inter_chunk_latency
					.get_or_create(&gen_ai_labels);
				// Replay the bucketed summary: each bucket's mean is observed `count`
				// times, so the resulting histogram's per-bucket counts and sum are
				// identical to what observing every raw gap would have produced.
				for (count, mean) in llm_response.inter_chunk_latencies.iter() {
					for _ in 0..count {
						hist.observe(mean);
					}
				}
			}
		}
	}
}

impl From<RequestLog> for DropOnLog {
	fn from(log: RequestLog) -> Self {
		Self {
			log: Some(log),
			debug_tracer: dtrace::DebugTracer::active(),
		}
	}
}

fn proxy_context(log: &RequestLog) -> cel::ProxyContext {
	cel::ProxyContext {
		error: log
			.error
			.as_ref()
			.zip(log.reason)
			.map(|(message, reason)| cel::ErrorContext {
				reason: reason.to_string(),
				message: message.clone(),
			}),
		bind: log.bind_name.clone(),
		gateway: log
			.listener_name
			.as_ref()
			.map(|l| cel::ProxyGatewayContext {
				namespace: l.gateway_namespace.clone(),
				name: l.gateway_name.clone(),
			}),
		listener: log
			.listener_name
			.as_ref()
			.map(|l| cel::ProxyListenerContext {
				name: l.listener_name.clone(),
			}),
		route: log.route_name.as_ref().map(|r| cel::ProxyRouteContext {
			namespace: r.namespace.clone(),
			name: r.name.clone(),
			kind: r.kind.clone(),
			rule: r.rule_name.clone(),
		}),
		request_processing_duration: log
			.request_processing_duration
			.and_then(cel::CelDuration::from_std),
		upstream_duration: log.upstream_duration.and_then(cel::CelDuration::from_std),
		response_processing_duration: log
			.response_processing_duration
			.and_then(cel::CelDuration::from_std),
	}
}

impl RequestLog {
	pub fn new(
		cel: CelLogging,
		metrics: Arc<Metrics>,
		model_catalog: Arc<ModelCatalog>,
		start: Timestamp,
		tcp_info: TCPConnectionInfo,
	) -> Self {
		RequestLog {
			upstream_calls: Default::default(),
			cel,
			access_log_preset: None,
			database_llm: Default::default(),
			input_messages: Default::default(),
			metrics,
			model_catalog,
			start,
			request_processing_start: Instant::now(),
			request_processing_duration: None,
			upstream_duration: None,
			response_processing_start: None,
			response_processing_duration: None,
			connection_id: current_connection_id(),
			request_id: current_request_id(),
			tcp_info,
			tls_info: None,
			tracer: None,
			trace_spans: Arc::new(Mutex::new(Default::default())),
			otel_logger: None,
			endpoint: None,
			bind_name: None,
			listener_name: None,
			route_name: None,
			backend_info: None,
			backend_protocol: None,
			host: None,
			server_port: None,
			scheme: None,
			method: None,
			path: None,
			path_match: None,
			version: None,
			status: None,
			reason: None,
			retry_after: None,
			health_policy: None,
			delegated_provider_health_policy: None,
			retry_backoff: None,
			jwt_sub: None,
			retry_attempt: None,
			error: None,
			grpc_status: Default::default(),
			mcp_status: Default::default(),
			incoming_span: None,
			outgoing_span: None,
			model_discovery: false,
			llm_request: None,
			llm_response: Default::default(),
			original_model: None,
			guardrails: Default::default(),
			mcp_guardrails: Default::default(),
			pending_budgets: Vec::new(),
			budget_settlements: Vec::new(),
			concurrency_permits: Vec::new(),
			a2a_method: None,
			a2a_response: None,
			inference_pool: None,
			ate_actor_name: None,
			ate_actor_uid: None,
			ate_atespace: None,
			ate_router_resume: None,
			ate_router_route_duration: None,
			ate_router_outcome: None,
			request_handle: None,
			delegated_provider_request_handle: None,
			backend_connect_failed: false,
			request_snapshot: None,
			response_snapshot: None,
			source_context: None,
			response_bytes: 0,
		}
	}

	pub fn span_writer(&self) -> SpanWriter {
		let inner = self.span_writer_inner().map(Arc::new);
		let upstream_calls = self
			.cel
			.cel_context
			.needs_upstream_calls()
			.then(|| self.upstream_calls.get_or_init(Default::default).clone());
		SpanWriter {
			inner,
			upstream_calls,
		}
	}
	pub fn insert_span_writer(&self, extensions: &mut ::http::Extensions) {
		// Inserted without tracing too, since it carries the `upstreamCalls` recorder.
		let writer = self.span_writer();
		if writer.is_enabled() || writer.upstream_calls.is_some() {
			extensions.insert(writer);
		}
	}
	fn span_writer_inner(&self) -> Option<SpanWriterInner> {
		// Early return if there is no tracer enabled at all
		self.tracer.as_ref()?;
		let tp = self.outgoing_span.clone()?;
		if !tp.is_sampled() {
			return None;
		}

		Some(SpanWriterInner {
			parent: tp,
			inner: self.trace_spans.clone(),
		})
	}

	fn finish_request_handle(
		&self,
		rh: ActiveHandle,
		end_time: Timestamp,
		cel_exec: &CelLoggingExecutor<'_>,
		health_policy: &Option<health::Policy>,
	) {
		self.finish_request_handle_with_attempt(
			rh,
			end_time,
			self.status,
			self.retry_after,
			cel_exec,
			health_policy,
		);
	}

	fn finish_request_handle_with_attempt(
		&self,
		rh: ActiveHandle,
		end_time: Timestamp,
		status: Option<crate::http::StatusCode>,
		retry_after: Option<Duration>,
		cel_exec: &CelLoggingExecutor<'_>,
		health_policy: &Option<health::Policy>,
	) {
		let unhealthy = DropOnLog::eviction_unhealthy(self, status, cel_exec, health_policy);
		let (health, eviction_duration, restore_health) = DropOnLog::eviction_decision(
			health_policy,
			self.retry_backoff,
			retry_after,
			rh.health_score(),
			rh.consecutive_failures(),
			rh.times_ejected(),
			unhealthy,
		);
		// A TCP connection's or UDP session's lifetime is not a response latency.
		let latency = (!matches!(
			self.backend_protocol,
			Some(cel::BackendProtocol::tcp | cel::BackendProtocol::udp)
		))
		.then(|| end_time.duration_since(&self.start));
		rh.finish_request(health, latency, eviction_duration, restore_health);
	}

	fn finish_delegated_provider_handle_with_attempt(
		&self,
		rh: ActiveHandle,
		end_time: Timestamp,
		status: Option<crate::http::StatusCode>,
		retry_after: Option<Duration>,
		cel_exec: &CelLoggingExecutor<'_>,
		endpoint_selected: bool,
	) {
		// Once an endpoint is selected, its failures feed the provider's aggregate
		// Service health. Do not also penalize the provider for the same failure.
		if endpoint_selected
			&& DropOnLog::eviction_unhealthy(
				self,
				status,
				cel_exec,
				&self.delegated_provider_health_policy,
			) {
			return;
		}
		self.finish_request_handle_with_attempt(
			rh,
			end_time,
			status,
			retry_after,
			cel_exec,
			&self.delegated_provider_health_policy,
		);
	}

	pub(crate) fn finalize_request_handle_for_attempt(
		&mut self,
		end_time: Timestamp,
		status: Option<crate::http::StatusCode>,
		retry_after: Option<Duration>,
		response_snapshot: Option<&cel::ResponseSnapshot>,
		llm_response: Option<&LLMContext>,
		mcp: Option<&MCPInfo>,
	) {
		let cel_end_time = cel::RequestTime(end_time.as_datetime());
		let proxy_timing = proxy_context(self);
		let cel_exec = self.cel.build(CelLoggingBuildInputs {
			req: self.request_snapshot.as_deref(),
			resp: response_snapshot,
			llm_response,
			mcp: mcp.filter(|m| !m.is_empty()),
			guardrails: None,
			end_time: &cel_end_time,
			source_context: self.source_context.as_ref(),
			upstream_calls: None,
			proxy: Some(&proxy_timing),
		});
		if let Some(rh) = self.delegated_provider_request_handle.take() {
			self.finish_delegated_provider_handle_with_attempt(
				rh,
				end_time,
				status,
				retry_after,
				&cel_exec,
				self.request_handle.is_some(),
			);
		}
		if let Some(rh) = self.request_handle.take() {
			self.finish_request_handle_with_attempt(
				rh,
				end_time,
				status,
				retry_after,
				&cel_exec,
				&self.health_policy,
			);
		}
	}
}

#[derive(Debug)]
pub struct RequestLog {
	pub upstream_calls: std::sync::OnceLock<crate::telemetry::upstream::UpstreamCalls>,
	pub cel: CelLogging,
	pub access_log_preset: Option<crate::types::frontend::AccessLogPreset>,
	/// Controls whether normalized LLM prompt/completion content is persisted in the database's
	/// dedicated payload table. `None` preserves the legacy behavior of persisting content captured
	/// by CEL expressions. This is independent from CEL attribute capture.
	pub database_llm: Option<crate::types::frontend::DatabaseLlmMode>,
	/// Provider-neutral input messages retained for full database payload logging.
	pub input_messages: Option<Arc<Vec<agent_llm::types::NormalizedMessage>>>,
	pub metrics: Arc<Metrics>,
	pub model_catalog: Arc<ModelCatalog>,
	pub start: Timestamp,
	pub request_processing_start: Instant,
	pub request_processing_duration: Option<Duration>,
	pub upstream_duration: Option<Duration>,
	pub response_processing_start: Option<Instant>,
	pub response_processing_duration: Option<Duration>,
	pub connection_id: Option<u64>,
	pub request_id: Option<u64>,
	pub tcp_info: TCPConnectionInfo,

	// Set only for TLS traffic
	pub tls_info: Option<TLSConnectionInfo>,

	// Set only if the trace is sampled
	pub tracer: Option<std::sync::Arc<trc::Tracer>>,
	/// Additional spans created during the request (e.g. upstream call spans).
	/// These are flushed on drop when tracing is enabled.
	pub trace_spans: Arc<Mutex<Vec<BufferedSpan>>>,

	// Set only if OTLP logging is configured
	pub otel_logger: Option<std::sync::Arc<OtelAccessLogger>>,

	pub endpoint: Option<Target>,

	pub bind_name: Option<BindKey>,
	pub listener_name: Option<ListenerName>,
	pub route_name: Option<RouteName>,
	pub backend_info: Option<BackendInfo>,
	pub backend_protocol: Option<cel::BackendProtocol>,

	pub host: Option<String>,
	pub scheme: Option<::http::uri::Scheme>,
	pub method: Option<::http::Method>,
	pub server_port: Option<u16>,
	pub path: Option<String>,
	pub path_match: Option<Strng>,
	pub version: Option<::http::Version>,
	pub status: Option<crate::http::StatusCode>,
	pub reason: Option<ProxyResponseReason>,
	pub retry_after: Option<Duration>,

	/// Health policy for the request handle's backend or endpoint.
	pub health_policy: Option<health::Policy>,
	/// Health policy for an AI provider that delegates endpoint selection to a Service or InferencePool.
	pub delegated_provider_health_policy: Option<health::Policy>,
	/// Retry backoff from route policy; used as fallback eviction duration when health_policy has no explicit duration.
	pub retry_backoff: Option<Duration>,

	pub jwt_sub: Option<String>,

	pub retry_attempt: Option<u8>,
	pub error: Option<String>,
	/// For TCP, whether the connection to the backend could not be established.
	pub backend_connect_failed: bool,

	pub grpc_status: AsyncLog<u8>,
	pub mcp_status: AsyncLog<mcp::MCPInfo>,

	pub incoming_span: Option<trc::TraceParent>,
	pub outgoing_span: Option<trc::TraceParent>,

	pub model_discovery: bool,
	pub llm_request: Option<llm::LLMRequest>,
	pub llm_response: AsyncLog<llm::LLMInfo>,
	pub original_model: Option<String>,
	pub guardrails: GuardrailLog,
	pub mcp_guardrails: McpGuardrailsLog,
	pub pending_budgets: Vec<crate::http::budget::MatchedBudgets>,
	pub budget_settlements: Vec<crate::http::budget::BudgetSettlement>,
	/// Slots taken by concurrency limits. The log lives until the response body is done, or until an
	/// upgraded connection or CONNECT tunnel closes, so dropping it releases the slots.
	pub concurrency_permits: Vec<crate::http::concurrencylimit::Permit>,

	pub a2a_method: Option<Strng>,
	pub a2a_response: Option<a2a::ResponseInfo>,

	pub inference_pool: Option<Target>,

	pub ate_actor_name: Option<String>,
	pub ate_actor_uid: Option<String>,
	pub ate_atespace: Option<String>,
	pub ate_router_resume: Option<ResumeDisposition>,
	pub ate_router_route_duration: Option<Duration>,
	pub ate_router_outcome: Option<RouteOutcome>,

	pub request_handle: Option<ActiveHandle>,
	/// Retained while a delegated Service endpoint gets its own request handle.
	pub delegated_provider_request_handle: Option<ActiveHandle>,
	pub request_snapshot: Option<Arc<cel::RequestSnapshot>>,
	pub response_snapshot: Option<cel::ResponseSnapshot>,
	/// Source context for TCP connections (where we don't have an HTTP request)
	pub source_context: Option<cel::SourceContext>,

	pub response_bytes: u64,
}

fn request_log_level(error: Option<&str>) -> &'static str {
	if error.is_some() { "error" } else { "info" }
}

fn gen_ai_operation_failed(request: &RequestLog) -> bool {
	// A provider 4xx (such as rate limiting) fails the GenAI operation even though
	// an inbound HTTP server span does not classify client errors as server failures.
	request.error.is_some()
		|| request.status.is_some_and(|status| {
			status.is_server_error()
				|| (status.is_client_error() && request.reason == Some(ProxyResponseReason::Upstream))
		})
}

fn mcp_outcome(request: &RequestLog, mcp: &MCPInfo) -> super::metrics::MCPOutcome {
	use super::metrics::MCPOutcome;

	if request.error.is_some()
		|| request
			.status
			.is_some_and(|status| status.is_client_error() || status.is_server_error())
	{
		return MCPOutcome::gateway_error;
	}
	if mcp.error.is_some() {
		return MCPOutcome::protocol_error;
	}
	if mcp.method_name.as_deref() == Some("tools/call") {
		return match mcp.tool.as_ref().and_then(|tool| tool.result.as_ref()) {
			Some(_) if mcp.is_tool_error() => MCPOutcome::tool_error,
			Some(_) => MCPOutcome::success,
			None => MCPOutcome::unknown,
		};
	}
	if request.status.is_some_and(|status| status.is_success()) {
		MCPOutcome::success
	} else {
		MCPOutcome::unknown
	}
}

fn gen_ai_operation_name(input_format: InputFormat) -> &'static str {
	match input_format {
		InputFormat::Completions | InputFormat::Messages | InputFormat::Responses => "chat",
		InputFormat::GenerateContent => "generate_content",
		InputFormat::Embeddings => "embeddings",
		// These operations have no standard GenAI operation name. Keep the custom values bounded.
		InputFormat::Realtime => "realtime",
		InputFormat::Rerank => "rerank",
		InputFormat::Decisions | InputFormat::SystemOne => "decisions",
		InputFormat::CountTokens | InputFormat::GeminiCountTokens => "count_tokens",
		InputFormat::Detect(Some(operation)) => match operation {
			DetectedOperation::Chat => "chat",
			DetectedOperation::TextCompletion => "text_completion",
			DetectedOperation::GenerateContent => "generate_content",
			DetectedOperation::Embeddings => "embeddings",
			DetectedOperation::CountTokens => "count_tokens",
			DetectedOperation::Rerank => "rerank",
			DetectedOperation::Decisions => "decisions",
			DetectedOperation::Image => "image_generation",
			DetectedOperation::Ocr => "ocr",
			DetectedOperation::Compaction => "compaction",
			DetectedOperation::Transcription => "transcription",
			DetectedOperation::Speech => "speech",
		},
		// The path is not a known serving endpoint; do not assume it is chat.
		InputFormat::Detect(None) => "unknown",
	}
}

impl Drop for DropOnLog {
	fn drop(&mut self) {
		let status = self
			.log
			.as_ref()
			.and_then(|log| log.status.map(|status| status.as_u16()));
		if let Some(debug_tracer) = &self.debug_tracer {
			let error = self.log.as_ref().and_then(|log| log.error.clone());
			debug_tracer.request_completed(status, error);
		} else {
			dtrace::trace(|t| {
				let error = self.log.as_ref().and_then(|log| log.error.clone());
				t.request_completed(status, error);
			});
		}
		let debug_tracer = self.debug_tracer.clone();
		dtrace::with_trace(debug_tracer, || {
			let Some(mut log) = self.log.take() else {
				return;
			};

			let route_identifier = RouteIdentifier {
				bind: (&log.bind_name).into(),
				gateway: log
					.listener_name
					.as_ref()
					.map(|l| NamespacedName {
						namespace: l.gateway_namespace.clone(),
						name: l.gateway_name.clone(),
					})
					.into(),
				listener: log.listener_name.as_ref().map(|l| &l.listener_name).into(),
				route: log
					.route_name
					.as_ref()
					.map(|l| NamespacedName {
						namespace: l.namespace.clone(),
						name: l.name.clone(),
					})
					.into(),
				route_rule: log
					.route_name
					.as_ref()
					.and_then(|l| l.rule_name.as_ref())
					.into(),
			};

			let is_tcp = matches!(
				&log.backend_protocol,
				&Some(cel::BackendProtocol::tcp | cel::BackendProtocol::udp)
			);
			// HTTP requests record a status once the final response is produced, so a missing status
			// means the request was dropped because the client went away.
			let downstream_disconnect = !is_tcp && log.status.is_none();
			if downstream_disconnect {
				log.reason = Some(ProxyResponseReason::DownstreamDisconnect);
				log
					.error
					.get_or_insert_with(|| "client disconnected before response".to_string());
			}

			let mut http_labels = HTTPLabels {
				backend: log
					.backend_info
					.as_ref()
					.map(|info| info.backend_name.clone())
					.into(),
				protocol: log.backend_protocol.into(),
				route: route_identifier.clone(),
				method: log.method.as_ref().map(http_method_label).into(),
				status: log.status.as_ref().map(|s| s.as_u16()).into(),
				reason: log.reason.into(),
				custom: CustomField::default(),
			};

			// Always run request_handle/finish_request first so LLM provider eviction (failover) runs
			// even when logging/tracing/metrics are disabled.
			let end_time = Timestamp::now();
			let duration = end_time.duration_since(&log.start);
			let enable_trace = log.tracer.is_some();

			let mut llm_response: Option<LLMContext> = log
				.llm_response
				.take()
				.map(|llm_info| LLMContext::from_llm_info(llm_info, Some(log.model_catalog.as_ref())));
			if let Some(llm_response) = llm_response.as_mut() {
				llm_response.set_token_timing(log.start.as_instant(), end_time.as_instant());
			}
			if let Some(llm_response) = llm_response.as_ref() {
				for settlement in std::mem::take(&mut log.budget_settlements) {
					settlement.settle(llm_response);
				}
			}

			let mcp = log.mcp_status.take();
			let guardrails = log.guardrails.take().filter(|g| !g.is_empty());
			let request_handle = log.request_handle.take();
			let delegated_provider_request_handle = log.delegated_provider_request_handle.take();
			let cel_end_time = cel::RequestTime(end_time.as_datetime());
			// The response snapshot is captured before the response body is drained, so
			// Trailer-only grpc-status values are learned later by the body observer. Copy the final
			// value back into the snapshot before evaluating access-log CEL fields.
			if let Some(grpc_status) = log.grpc_status.load()
				&& let Some(resp) = log.response_snapshot.as_mut()
			{
				resp.grpc_status = Some(grpc_status);
			}
			let proxy_timing = proxy_context(&log);
			if let Some(resp) = log.response_snapshot.as_mut() {
				resp.proxy = Some(proxy_timing.clone());
			}
			let upstream_calls = log
				.upstream_calls
				.get()
				.map(|calls| calls.take())
				.unwrap_or_default();
			let cel_exec = log.cel.build(CelLoggingBuildInputs {
				req: log.request_snapshot.as_deref(),
				resp: log.response_snapshot.as_ref(),
				llm_response: llm_response.as_ref(),
				mcp: mcp.as_ref().filter(|m| !m.is_empty()),
				guardrails: guardrails.as_ref(),
				end_time: &cel_end_time,
				proxy: Some(&proxy_timing),
				source_context: log.source_context.as_ref(),
				upstream_calls: Some(&upstream_calls),
			});
			// A client disconnect says nothing about the backend's health, so no result is recorded.
			if !downstream_disconnect {
				if let Some(rh) = delegated_provider_request_handle {
					log.finish_delegated_provider_handle_with_attempt(
						rh,
						end_time,
						log.status,
						log.retry_after,
						&cel_exec,
						request_handle.is_some(),
					);
				}
				if let Some(rh) = request_handle {
					log.finish_request_handle(rh, end_time, &cel_exec, &log.health_policy);
				}
			}

			let custom_metric_fields = CustomField::new(
				// For metrics, keep empty values which will become 'unknown'
				cel_exec
					.eval_keep_empty(&cel_exec.metric_fields.add, true)
					.into_iter()
					.map(|(k, v)| {
						(
							strng::new(k),
							v.and_then(|v| match v {
								Value::String(s) => Some(strng::new(s)),
								_ => None,
							}),
						)
					}),
			);
			http_labels.custom = custom_metric_fields.clone();
			let http_labels = Prehashed::new(http_labels);
			if !is_tcp {
				log.metrics.requests.get_or_create(&http_labels).inc();
			}
			if log.response_bytes > 0 {
				log
					.metrics
					.response_bytes
					.get_or_create(&http_labels)
					.inc_by(log.response_bytes);
			}
			// Record HTTP request duration for all requests
			log
				.metrics
				.request_duration
				.get_or_create(&http_labels)
				.observe(duration.as_secs_f64());
			if let (Some(route_duration), Some(outcome)) =
				(log.ate_router_route_duration, log.ate_router_outcome)
			{
				log
					.metrics
					.substrate_route_duration
					.get_or_create(&SubstrateRouteLabels {
						ate_router_outcome: outcome.into(),
						ate_router_resume: log.ate_router_resume.unwrap_or_default().into(),
					})
					.observe(route_duration.as_secs_f64());
			}

			if let Some(retry_count) = log.retry_attempt {
				log
					.metrics
					.retries
					.get_or_create(&http_labels)
					.inc_by(retry_count as u64);
			}
			if !is_tcp {
				let labels = http_labels.into_inner().into();
				if let Some(duration) = log.request_processing_duration {
					log
						.metrics
						.request_processing_duration
						.get_or_create(&labels)
						.observe(duration.as_secs_f64());
				}
				if let Some(duration) = log.response_processing_duration {
					log
						.metrics
						.response_processing_duration
						.get_or_create(&labels)
						.observe(duration.as_secs_f64());
				}
			}

			Self::add_llm_metrics(
				&log,
				&route_identifier,
				duration,
				llm_response.as_ref(),
				&custom_metric_fields,
			);
			if let Some(mcp) = &mcp
				&& mcp.method_name.is_some()
			{
				// Check mcp.method_name is set, so we don't count things like GET and DELETE
				let outcome = mcp_outcome(&log, mcp);
				let method = mcp.method_name.clone().map(|method| {
					if mcp::is_known_client_method(&method) {
						method
					} else {
						strng::literal!("_OTHER")
					}
				});
				// Servers commonly report a tool they do not have as a tool error.
				let unknown_tool = outcome == MCPOutcome::tool_error
					&& mcp
						.tool
						.as_ref()
						.and_then(|tool| tool.result.as_ref())
						.and_then(|result| result["content"][0]["text"].as_str())
						.is_some_and(|text| text.to_ascii_lowercase().contains("unknown tool"));
				// Resource names are client supplied, so only admit ones the server handled.
				let resource = log.metrics.label_limits.mcp_resource.limit(
					mcp.metric_resource_name().map(strng::new),
					matches!(outcome, MCPOutcome::success | MCPOutcome::tool_error) && !unknown_tool,
				);
				log
					.metrics
					.mcp_requests
					.get_or_create(&MCPCall {
						method: method.into(),
						outcome,
						resource_type: mcp.resource_type().into(),
						server: mcp.target_name().map(RichStrng::from).into(),
						resource: resource.into(),

						route: route_identifier.clone(),
						custom: custom_metric_fields.clone(),
					})
					.inc();
			}

			let level = request_log_level(log.error.as_deref());
			let level_filter = if level == "error" {
				Level::ERROR
			} else {
				Level::INFO
			};
			let maybe_enable_log = agent_core::telemetry::enabled("request", &level_filter);
			let otlp_log_enabled = log.otel_logger.is_some();
			// For now we only enable this log for LLM requests to keep cost/performance appropriate.
			let log_store_enabled = log_store::enabled()
				&& (log.model_discovery
					|| log.llm_request.is_some()
					|| llm_response.is_some()
					|| log
						.listener_name
						.as_ref()
						.is_some_and(|listener| listener.listener_name.as_str() == llm::LOCAL_LISTENER_NAME)
					|| log
						.route_name
						.as_ref()
						.is_some_and(|route| route.name.as_str() == llm::LOCAL_ROUTE_NAME));
			if !maybe_enable_log && !enable_trace && !log_store_enabled && !otlp_log_enabled {
				return;
			}
			let passes_log_filter = (maybe_enable_log || log_store_enabled) && cel_exec.eval_filter();
			let passes_otlp_filter = otlp_log_enabled && cel_exec.eval_otlp_filter();
			if !passes_log_filter && !enable_trace && !passes_otlp_filter {
				return;
			}

			let dur = format!("{}ms", duration.as_millis());
			let route_duration = log
				.ate_router_route_duration
				.map(|duration| duration.as_secs_f64());
			let grpc = log.grpc_status.load();

			let input_tokens = llm_response.as_ref().and_then(|l| l.input_tokens);
			let time_to_first_token = llm_response
				.as_ref()
				.and_then(|l| l.time_to_first_token)
				.and_then(|duration| duration.0.to_std().ok())
				.map(|duration| duration.as_secs_f64());
			let time_per_output_token = llm_response
				.as_ref()
				.and_then(|l| l.time_per_output_token)
				.and_then(|duration| duration.0.to_std().ok())
				.map(|duration| duration.as_secs_f64());
			let cost = llm_response.as_ref().and_then(|l| l.cost.as_ref());
			let usage_cost_total = cost.map(|b| b.total().to_string());
			let trace_cost_fields = if enable_trace {
				cost.map(|b| {
					let mut fields = vec![
						("agw.ai.usage.cost.input", b.input.to_string()),
						("agw.ai.usage.cost.output", b.output.to_string()),
						("agw.ai.usage.cost.cache_read", b.cache_read.to_string()),
						("agw.ai.usage.cost.cache_write", b.cache_write.to_string()),
						("agw.ai.usage.cost.reasoning", b.reasoning.to_string()),
						("agw.ai.usage.cost.input_audio", b.input_audio.to_string()),
						("agw.ai.usage.cost.output_audio", b.output_audio.to_string()),
						("agw.ai.usage.cost.pages", b.pages.to_string()),
						(
							"agw.ai.usage.cost.audio_duration",
							b.audio_duration.to_string(),
						),
					];
					fields.extend(
						[
							("agw.ai.usage.cost.cache_write_details.1h", b.cache_write_1h),
							(
								"agw.ai.usage.cost.cache_write_details.12h",
								b.cache_write_12h,
							),
						]
						.into_iter()
						.filter(|(_, v)| !v.is_zero())
						.map(|(k, v)| (k, v.to_string())),
					);
					fields
				})
			} else {
				None
			};

			// Falls back to the incoming trace so unsampled requests stay correlatable. There is no
			// span id to report when nothing was recorded.
			let trace_id = log
				.outgoing_span
				.as_ref()
				.or(log.incoming_span.as_ref())
				.map(|id| id.trace_id());
			let span_id = log.outgoing_span.as_ref().map(|id| id.span_id());
			let fields = cel_exec.fields;
			let operation_name = if log.model_discovery {
				Some("model_discovery")
			} else {
				log
					.llm_request
					.as_ref()
					.map(|request| gen_ai_operation_name(request.input_format))
			};
			let reason = log.reason.and_then(|r| match r {
				ProxyResponseReason::Upstream => None,
				_ => Some(r),
			});
			let mcp_target = mcp
				.as_ref()
				.and_then(|m| m.target_name())
				.map(str::to_owned);
			let mcp_resource_type = mcp.as_ref().and_then(|m| m.resource_type());
			let mcp_resource_uri = mcp.as_ref().and_then(|m| {
				if matches!(m.resource_type(), Some(MCPOperation::Resource)) {
					m.resource_name().map(str::to_owned)
				} else {
					None
				}
			});
			let mcp_tool_name = mcp.as_ref().and_then(|m| {
				if matches!(m.resource_type(), Some(MCPOperation::Tool)) {
					m.resource_name().map(str::to_owned)
				} else {
					None
				}
			});
			let mcp_prompt_name = mcp.as_ref().and_then(|m| {
				if matches!(m.resource_type(), Some(MCPOperation::Prompt)) {
					m.resource_name().map(str::to_owned)
				} else {
					None
				}
			});

			let guardrails_json = guardrails
				.as_ref()
				.map(|g| serde_json::Value::Array(g.iter().map(cel::GuardrailInfo::minimal).collect()));

			let standard_raws = cel_exec.eval_standard_attributes();
			let emit_ids = agent_core::telemetry::enabled("request", &Level::DEBUG);
			let mut kv = vec![
				(
					"connection.id",
					emit_ids
						.then_some(log.connection_id)
						.flatten()
						.map(Into::into),
				),
				(
					"request.id",
					emit_ids.then_some(log.request_id).flatten().map(Into::into),
				),
				("gateway", route_identifier.gateway.as_ref().map(display)),
				(
					"listener",
					route_identifier.listener.as_deref().map(display),
				),
				(
					"route_rule",
					route_identifier.route_rule.as_deref().map(display),
				),
				("route", route_identifier.route.as_ref().map(display)),
				("endpoint", log.endpoint.display()),
				("src.addr", Some(display(&log.tcp_info.peer_addr))),
				(
					"src.identity",
					log
						.tls_info
						.as_ref()
						.and_then(|tls| tls.src_identity.as_ref())
						.and_then(|tls| tls.identity.as_ref())
						.map(display),
				),
				("http.method", log.method.display()),
				("http.host", log.host.display()),
				("http.path", log.path.untrusted()),
				// TODO: incoming vs outgoing
				("http.version", log.version.as_ref().map(debug)),
				(
					"http.status",
					log.status.as_ref().map(|s| s.as_u16().into()),
				),
				("grpc.status", grpc.map(Into::into)),
				(
					"tls.sni",
					if log.host.is_none() {
						log
							.tls_info
							.as_ref()
							.and_then(|s| s.server_name.untrusted())
					} else {
						None
					},
				),
				("trace.id", trace_id.display()),
				("span.id", span_id.display()),
				("jwt.sub", log.jwt_sub.untrusted()),
				("protocol", log.backend_protocol.as_ref().map(debug)),
				("a2a.method", log.a2a_method.untrusted()),
				(
					"a2a.response.outcome",
					log.a2a_response.as_ref().map(|r| r.outcome.as_str().into()),
				),
				(
					"a2a.response.error_code",
					log
						.a2a_response
						.as_ref()
						.and_then(|r| r.error_code)
						.map(Into::into),
				),
				(
					"a2a.result.kind",
					log
						.a2a_response
						.as_ref()
						.and_then(|r| r.result_kind.as_ref())
						.map(untrusted),
				),
				(
					"a2a.task.state",
					log
						.a2a_response
						.as_ref()
						.and_then(|r| r.task_state.as_ref())
						.map(untrusted),
				),
				(
					"a2a.context.id",
					log
						.a2a_response
						.as_ref()
						.and_then(|r| r.context_id.as_ref())
						.map(untrusted),
				),
				(
					"mcp.method.name",
					mcp
						.as_ref()
						.and_then(|m| m.method_name.as_ref())
						.map(untrusted),
				),
				("mcp.target", mcp_target.as_ref().map(display)),
				("mcp.resource.type", mcp_resource_type.as_ref().map(display)),
				("mcp.resource.uri", mcp_resource_uri.untrusted()),
				("gen_ai.tool.name", mcp_tool_name.untrusted()),
				("gen_ai.prompt.name", mcp_prompt_name.untrusted()),
				(
					"mcp.session.id",
					mcp
						.as_ref()
						.and_then(|m| m.session_id.as_ref())
						.map(untrusted),
				),
				(
					"mcp.error.code",
					mcp
						.as_ref()
						.and_then(|m| m.error.as_ref())
						.map(|error| error.code.into()),
				),
				(
					"mcp.error.message",
					mcp
						.as_ref()
						.and_then(|m| m.error.as_ref())
						.map(|error| quoted(&error.message)),
				),
				(
					"inferencepool.selected_endpoint",
					log.inference_pool.display(),
				),
				(ateattr::ATE_ACTOR_NAME, log.ate_actor_name.display()),
				(ateattr::ATE_ACTOR_UID, log.ate_actor_uid.untrusted()),
				(ateattr::ATE_ATESPACE, log.ate_atespace.display()),
				(ateattr::ATE_ROUTER_RESUME, log.ate_router_resume.display()),
				(
					ateattr::ATE_ROUTER_ROUTE_DURATION,
					route_duration.map(Into::into),
				),
				// OpenTelemetry Gen AI Semantic Conventions v1.40.0
				("gen_ai.operation.name", operation_name.map(Into::into)),
				(
					"gen_ai.provider.name",
					log.llm_request.as_ref().map(|l| display(&l.provider)),
				),
				(
					"gen_ai.request.model",
					log
						.llm_request
						.as_ref()
						.map(|l| untrusted(&l.request_model)),
				),
				(
					"gen_ai.response.model",
					llm_response
						.as_ref()
						.and_then(|l| l.response_model.untrusted()),
				),
				(
					"gen_ai.response.id",
					llm_response
						.as_ref()
						.and_then(|l| l.response_id.untrusted()),
				),
				(
					"gen_ai.response.finish_reasons",
					llm_response
						.as_ref()
						.and_then(|l| l.finish_reasons.as_ref())
						.map(ValueBag::capture_serde1),
				),
				("agw.ai.original_model", log.original_model.untrusted()),
				("gen_ai.usage.input_tokens", input_tokens.map(Into::into)),
				(
					"gen_ai.usage.cache_creation.input_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.cache_creation_input_tokens)
						.map(Into::into),
				),
				(
					"gen_ai.usage.cache_read.input_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.cached_input_tokens)
						.map(Into::into),
				),
				(
					"gen_ai.usage.output_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.output_tokens)
						.map(Into::into),
				),
				// Not part of official semconv
				(
					"gen_ai.usage.reasoning_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.reasoning_tokens)
						.map(Into::into),
				),
				(
					"agw.ai.time_to_first_token",
					time_to_first_token.map(Into::into),
				),
				(
					"agw.ai.time_per_output_token",
					time_per_output_token.map(Into::into),
				),
				(
					"agw.ai.usage.cost.total",
					usage_cost_total.as_deref().map(Into::into),
				),
				// Not part of official semconv
				(
					"gen_ai.usage.output_image_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.output_image_tokens)
						.map(Into::into),
				),
				// Not part of official semconv
				(
					"gen_ai.usage.input_audio_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.input_audio_tokens)
						.map(Into::into),
				),
				// Not part of official semconv
				(
					"gen_ai.usage.output_audio_tokens",
					llm_response
						.as_ref()
						.and_then(|l| l.output_audio_tokens)
						.map(Into::into),
				),
				// Not part of official semconv
				(
					"gen_ai.usage.audio_seconds",
					llm_response
						.as_ref()
						.and_then(|l| l.audio_seconds)
						.map(Into::into),
				),
				(
					"gen_ai.request.temperature",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.temperature)
						.map(Into::into),
				),
				(
					"gen_ai.embeddings.dimension.count",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.dimensions)
						.map(Into::into),
				),
				(
					"gen_ai.request.encoding_formats",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.encoding_format.as_ref())
						.map(|f| ValueBag::capture_serde1(std::array::from_ref(f))),
				),
				(
					"gen_ai.request.top_p",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.top_p)
						.map(Into::into),
				),
				(
					"gen_ai.request.max_tokens",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.max_tokens)
						.map(|v| (v as i64).into()),
				),
				(
					"gen_ai.request.frequency_penalty",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.frequency_penalty)
						.map(Into::into),
				),
				(
					"gen_ai.request.presence_penalty",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.presence_penalty)
						.map(Into::into),
				),
				(
					"gen_ai.request.seed",
					log
						.llm_request
						.as_ref()
						.and_then(|l| l.params.seed)
						.map(Into::into),
				),
				// Not part of official semconv
				(
					"agw.ai.guardrails",
					guardrails_json.as_ref().map(json_value_to_value_bag),
				),
				("retry.attempt", log.retry_attempt.display()),
				("error", log.error.quoted()),
				("reason", reason.display()),
				("duration", Some(dur.as_str().into())),
			];

			let mut extra_kv_capacity =
				standard_raws.len() + trace_cost_fields.as_ref().map_or(0, |fields| fields.len());
			if passes_log_filter {
				extra_kv_capacity += fields.add.len();
			}
			kv.reserve_exact(extra_kv_capacity);
			kv.extend(
				standard_raws
					.iter()
					.map(|(k, v)| (k.as_ref(), v.as_ref().map(json_value_to_value_bag))),
			);
			let protocol_span_name = mcp
				.as_ref()
				.and_then(|mcp| mcp.method_name.clone())
				.or_else(|| {
					let request = log.request_snapshot.as_ref()?;
					crate::http::is_grpc_content_type(&request.headers)
						.then(|| strng::new(request.path.path().trim_start_matches('/')))
				});
			let use_otel_stdout = passes_log_filter
				&& maybe_enable_log
				&& matches!(
					log.access_log_preset.as_ref(),
					Some(crate::types::frontend::AccessLogPreset::Otel)
				);

			let trace_needs_otel = enable_trace
				&& log
					.outgoing_span
					.as_ref()
					.is_some_and(|span| span.is_sampled());

			let needs_otel = trace_needs_otel || passes_otlp_filter || use_otel_stdout;
			let otel_names = log.cel.otel_attribute_names;
			let mcp_status_code = mcp
				.as_ref()
				.and_then(|mcp| mcp.error.as_ref())
				.map(|error| error.code.to_string());
			let http_semconv = (needs_otel && !is_tcp).then(|| HttpSemconvAttributes::new(&log));

			let mut otel_kv = needs_otel.then(|| {
				let mut otel_kv = kv.clone();

				if let Some(http_semconv) = &http_semconv {
					http_semconv.apply(&mut otel_kv);
				}

				otel_kv
			});

			if trace_needs_otel && let Some(t) = &log.tracer {
				let otel_kv = otel_kv
					.as_mut()
					.expect("OTel attributes are built for sampled traces");
				let base_len = otel_kv.len();
				if let Some(trace_cost_fields) = &trace_cost_fields {
					otel_kv.extend(
						trace_cost_fields
							.iter()
							.map(|(key, value)| (*key, Some(value.as_str().into()))),
					);
				}
				t.send(
					&log,
					&end_time,
					&cel_exec,
					protocol_span_name.as_deref(),
					mcp.as_ref(),
					otel_kv.as_slice(),
				);
				otel_kv.truncate(base_len);
				// Flush any buffered spans created during request processing.
				// Does best effort, if the lock is poisoned, skip flushing.
				if log.outgoing_span.as_ref().is_some_and(|s| s.is_sampled())
					&& trc::should_export_span(t.filter.as_deref(), &cel_exec.executor)
					&& let Ok(mut spans) = log.trace_spans.lock()
				{
					for mut buffered_span in spans.drain(..) {
						semconv::apply_span_attributes(
							log.cel.otel_attribute_names,
							&mut buffered_span.attributes,
						);
						t.processor.emit(buffered_span.into_span_data());
					}
				}
			};
			if let Some(otel) = &log.otel_logger
				&& passes_otlp_filter
			{
				let mut otlp_kv = otel_kv
					.as_ref()
					.expect("OTel attributes are built when OTLP logging is enabled")
					.clone();
				otlp_kv.reserve(cel_exec.otlp_fields.add.len());
				for (k, v) in &mut otlp_kv {
					if cel_exec.otlp_fields.has_otel(k) {
						*v = None;
					}
				}
				rename_otel_log_attributes(
					otel_names,
					duration,
					mcp_status_code.as_deref(),
					&mut otlp_kv,
				);
				let otlp_raws = cel_exec.eval_otlp_additions();
				let mut additions = otlp_raws
					.iter()
					.map(|(k, v)| (k.as_ref(), v.as_ref().map(json_value_to_value_bag)))
					.collect_vec();
				semconv::apply_otel_attributes(otel_names, &mut additions);
				otlp_kv.extend(additions);
				otel.emit(level, "request", &otlp_kv);
			}

			if passes_log_filter {
				kv.reserve(fields.add.len());
				for (k, v) in &mut kv {
					// Remove filtered lines, or things we are about to add
					if fields.has(k) {
						*v = None;
					}
				}
				// To avoid lifetime issues need to store the expression before we give it to ValueBag reference.
				// TODO: we could allow log() to take a list of borrows and then a list of OwnedValueBag
				let raws = cel_exec.eval_additions();
				for (k, v) in &raws {
					// Preserve JSON numbers as numeric ValueBags so the core logger can control
					// JSON number formatting instead of serializing serde_json::Number directly.
					let eval = v.as_ref().map(json_value_to_value_bag);
					kv.push((k, eval));
				}

				if maybe_enable_log {
					if use_otel_stdout {
						let mut stdout_kv = otel_kv
							.as_ref()
							.expect("OTel attributes are built for the OTel stdout preset")
							.clone();

						stdout_kv.reserve(fields.add.len());

						for (k, v) in &mut stdout_kv {
							if fields.has_otel(k) {
								*v = None;
							}
						}
						rename_otel_log_attributes(
							otel_names,
							duration,
							mcp_status_code.as_deref(),
							&mut stdout_kv,
						);

						let mut additions = raws
							.iter()
							.map(|(k, v)| (k.as_ref(), v.as_ref().map(json_value_to_value_bag)))
							.collect_vec();
						semconv::apply_otel_attributes(otel_names, &mut additions);
						stdout_kv.extend(additions);

						agent_core::telemetry::log(level, "request", &stdout_kv);
					} else {
						agent_core::telemetry::log(level, "request", &kv);
					}
				}

				if log_store_enabled {
					let mut db_kv = kv.clone();
					for (k, v) in &mut db_kv {
						if cel_exec.database_fields.has(k) {
							*v = None;
						}
					}
					let db_raws = cel_exec.eval_database_additions();
					let default_db_raws = [
						(
							Cow::Borrowed("user_agent.name"),
							user_agent_name(log.request_snapshot.as_deref()).map(Value::String),
						),
						(
							Cow::Borrowed("agw.api_key.name"),
							api_key_name(log.request_snapshot.as_deref()).map(Value::String),
						),
					];
					db_kv.reserve(db_raws.len() + default_db_raws.len());
					for (k, v) in db_raws.iter().chain(default_db_raws.iter()) {
						let eval = v.as_ref().map(json_value_to_value_bag);
						db_kv.push((k, eval));
					}
					if let Some(cost) = cost {
						// Default log only puts totals; we want all of them.
						let cost_raws = [
							("agw.ai.usage.cost.total", cost.total()),
							("agw.ai.usage.cost.input", cost.input),
							("agw.ai.usage.cost.output", cost.output),
							("agw.ai.usage.cost.cacheRead", cost.cache_read),
							("agw.ai.usage.cost.cacheWrite", cost.cache_write),
							("agw.ai.usage.cost.reasoning", cost.reasoning),
							("agw.ai.usage.cost.inputAudio", cost.input_audio),
							("agw.ai.usage.cost.outputAudio", cost.output_audio),
							("agw.ai.usage.cost.pages", cost.pages),
							("agw.ai.usage.cost.audioDuration", cost.audio_duration),
						];
						let cache_write_details = [
							(
								"agw.ai.usage.cost.cacheWriteDetails.1h",
								cost.cache_write_1h,
							),
							(
								"agw.ai.usage.cost.cacheWriteDetails.12h",
								cost.cache_write_12h,
							),
						]
						.into_iter()
						.filter(|(_, v)| !v.is_zero());
						db_kv.reserve(cost_raws.len() + 2);
						for (k, v) in cost_raws.into_iter().chain(cache_write_details) {
							let eval = v.to_f64().map(ValueBag::from_f64);
							db_kv.push((k, eval));
						}
					}
					let attributes = database_attributes(&db_kv);
					let total_tokens = llm_response.as_ref().and_then(|llm| {
						llm
							.total_tokens
							.or_else(|| Some(llm.input_tokens?.saturating_add(llm.output_tokens?)))
					});
					let record = log_store::StoredRequestLog {
						id: uuid::Uuid::now_v7().to_string(),
						started_at: log.start.as_datetime().with_timezone(&chrono::Utc),
						completed_at: end_time.as_datetime().with_timezone(&chrono::Utc),
						duration_ms: u128_to_i64(duration.as_millis()),
						trace_id: trace_id.map(|id| id.to_string()),
						span_id: span_id.map(|id| id.to_string()),
						http_status: log.status.as_ref().map(|s| i64::from(s.as_u16())),
						error: log.error.clone(),
						gen_ai_operation_name: operation_name.map(str::to_owned),
						gen_ai_provider_name: log
							.llm_request
							.as_ref()
							.map(|request| request.provider.to_string()),
						gen_ai_request_model: log
							.llm_request
							.as_ref()
							.map(|request| request.request_model.to_string()),
						gen_ai_response_model: llm_response
							.as_ref()
							.and_then(|llm| llm.response_model.as_ref().map(ToString::to_string)),
						input_tokens: u64_to_i64(input_tokens),
						output_tokens: u64_to_i64(llm_response.as_ref().and_then(|llm| llm.output_tokens)),
						total_tokens: u64_to_i64(total_tokens),
						cache_read_input_tokens: u64_to_i64(
							llm_response
								.as_ref()
								.and_then(|llm| llm.cached_input_tokens),
						),
						cache_creation_input_tokens: u64_to_i64(
							llm_response
								.as_ref()
								.and_then(|llm| llm.cache_creation_input_tokens),
						),
						reasoning_tokens: u64_to_i64(
							llm_response.as_ref().and_then(|llm| llm.reasoning_tokens),
						),
						time_to_first_token_ms: time_to_first_token.map(|seconds| seconds * 1000.0),
						time_per_output_token_ms: time_per_output_token.map(|seconds| seconds * 1000.0),
						cost: cost.and_then(|cost| cost.total().to_f64()),
						agentgateway_user: attributes.agentgateway_user,
						agentgateway_group: attributes.agentgateway_group,
						user_agent_name: attributes.user_agent_name,
						has_payload: false,
						attributes_json: attributes.json,
						payload: None,
					};
					log_store::emit(log_store::PendingRequestLog {
						record,
						llm_mode: log.database_llm,
						input_messages: log.input_messages.take(),
						llm_response,
					});
				}
			}
		});
	}
}

impl agent_http::BodyObserver for DropOnLog {
	fn on_error(&mut self, error: &crate::http::Error) {
		// Response headers have already been sent; retain the body failure in the log.
		if let Some(log) = self.as_mut()
			&& log.error.is_none()
		{
			log.error = Some(format!("response body failed: {error}"));
		}
	}
	fn on_frame(&mut self, frame: &Frame<Bytes>) {
		if let Some(trailer) = frame.trailers_ref()
			&& let Some(grpc) = self.as_mut().map(|log| log.grpc_status.clone())
		{
			crate::proxy::httpproxy::maybe_set_grpc_status(&grpc, trailer);
		}
		if let Some(log) = self.as_mut()
			&& let Some(data) = frame.data_ref()
		{
			log.response_bytes = log.response_bytes.saturating_add(data.remaining() as u64);
		}
	}
}

pub struct OtelAccessLogger {
	processor: super::otlp::OtlpProcessor<super::otlp::Logs>,
}

impl std::fmt::Debug for OtelAccessLogger {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("OtelAccessLogger").finish()
	}
}

fn to_any_value(v: &ValueBag) -> ProtoAnyValue {
	let value = if let Some(b) = v.to_str() {
		any_value::Value::StringValue(b.into_owned())
	} else if let Some(b) = v.to_i64() {
		any_value::Value::IntValue(b)
	} else if let Some(b) = v.to_f64() {
		any_value::Value::DoubleValue(b)
	} else if let Some(b) = v.to_bool() {
		any_value::Value::BoolValue(b)
	} else if let Some(seq) = v.to_str_seq::<Vec<Option<std::borrow::Cow<str>>>>()
		&& let Some(values) = seq
			.into_iter()
			.map(|s| {
				s.map(|s| ProtoAnyValue {
					value: Some(any_value::Value::StringValue(s.into_owned())),
				})
			})
			.collect::<Option<Vec<_>>>()
	{
		any_value::Value::ArrayValue(ArrayValue { values })
	} else {
		any_value::Value::StringValue(v.to_string())
	};
	ProtoAnyValue { value: Some(value) }
}

fn build_resource(defaults: Option<&trc::GlobalResourceDefaults>) -> Resource {
	let mut resource_builder = Resource::builder();
	if let Some(d) = defaults {
		for kv in &d.attrs {
			resource_builder = resource_builder.with_attribute(kv.clone());
		}
	}
	resource_builder = resource_builder.with_service_name(
		defaults
			.and_then(|d| d.service_name.clone())
			.unwrap_or_else(|| "agentgateway".to_string()),
	);
	resource_builder = resource_builder.with_attribute(KeyValue::new(
		"service.version",
		agent_core::version::BuildInfo::new().version,
	));
	resource_builder.build()
}

impl OtelAccessLogger {
	pub fn new(
		policy_client: crate::proxy::httpproxy::PolicyClient,
		target: &crate::types::agent::RetryableBackend,
		protocol: crate::types::agent::TracingProtocol,
		path: &str,
		export: Option<&super::otlp::OtlpExport>,
	) -> anyhow::Result<Self> {
		let resource = build_resource(trc::global_resource_defaults());
		let exporter_runtime = policy_client
			.inputs
			.cfg
			.admin_runtime_handle
			.clone()
			.unwrap_or_else(tokio::runtime::Handle::current);
		let processor = super::otlp::OtlpProcessor::new(
			policy_client,
			target,
			protocol,
			path,
			export,
			&resource,
			exporter_runtime,
		)?;
		Ok(Self { processor })
	}

	pub fn shutdown(&self) {
		let _ = self.processor.shutdown(Duration::from_secs(5));
	}

	fn emit<'v>(&self, level: &str, _target: &str, kv: &[(&str, Option<ValueBag<'v>>)]) {
		self.processor.enqueue(otlp_log_record(level, kv));
	}
}

fn otlp_log_record(level: &str, kv: &[(&str, Option<ValueBag<'_>>)]) -> ProtoLogRecord {
	let (severity_number, severity_text) = match level {
		"error" => (SeverityNumber::Error, "ERROR"),
		"warn" => (SeverityNumber::Warn, "WARN"),
		"debug" => (SeverityNumber::Debug, "DEBUG"),
		"trace" => (SeverityNumber::Trace, "TRACE"),
		_ => (SeverityNumber::Info, "INFO"),
	};
	let now = SystemTime::now()
		.duration_since(SystemTime::UNIX_EPOCH)
		.map(|d| d.as_nanos() as u64)
		.unwrap_or_default();
	let mut record = ProtoLogRecord {
		time_unix_nano: now,
		observed_time_unix_nano: now,
		severity_number: severity_number as i32,
		severity_text: severity_text.to_string(),
		attributes: Vec::with_capacity(kv.len()),
		..Default::default()
	};

	let mut trace_id_val: Option<u128> = None;
	let mut span_id_val: Option<u64> = None;
	let mut method = None;
	let mut path = None;
	let mut status = None;

	for &(k, ref v) in kv {
		let Some(v) = v else { continue };

		match k {
			"trace.id" | semconv::attribute::AGW_TRACE_ID => {
				if let Some(s) = v.to_str()
					&& let Ok(id) = u128::from_str_radix(&s, 16)
				{
					trace_id_val = Some(id);
				}
			},
			"span.id" | semconv::attribute::AGW_SPAN_ID => {
				if let Some(s) = v.to_str()
					&& let Ok(id) = u64::from_str_radix(&s, 16)
				{
					span_id_val = Some(id);
				}
			},
			"http.request.method" => method = Some(v),
			"url.path" => path = Some(v),
			"http.response.status_code" => status = Some(v),
			_ => {},
		}
		record.attributes.push(ProtoKeyValue {
			key: k.to_string(),
			value: Some(to_any_value(v)),
			..Default::default()
		});
	}

	if let Some(tid) = trace_id_val {
		record.trace_id = tid.to_be_bytes().to_vec();
		record.span_id = span_id_val.unwrap_or_default().to_be_bytes().to_vec();
	}

	let body = [method, path, status].into_iter().flatten().join(" ");
	if !body.is_empty() {
		record.body = Some(ProtoAnyValue {
			value: Some(any_value::Value::StringValue(body)),
		});
	}
	record
}

// SpanWriter is a construct that can start otel spans
#[derive(Debug, Default, Clone)]
pub struct SpanWriter {
	pub(crate) upstream_calls: Option<crate::telemetry::upstream::UpstreamCalls>,
	inner: Option<Arc<SpanWriterInner>>,
}

pub fn copy_span_writer(source: &::http::Extensions, target: &mut ::http::Extensions) {
	if let Some(writer) = source.get::<SpanWriter>() {
		target.insert(writer.clone());
	}
}

impl SpanWriter {
	pub(crate) fn is_enabled(&self) -> bool {
		self.inner.is_some()
	}

	/// Marks an outbound request to be recorded in `upstreamCalls` when it is sent.
	pub(crate) fn record_outbound(
		&self,
		extensions: &mut ::http::Extensions,
		labels: OutboundCallLabels,
	) {
		// Mirrors run detached and can finish after the request is logged, so they aren't recorded.
		if matches!(labels.kind, OutboundCallKind::Mirror) {
			extensions.remove::<crate::telemetry::upstream::OutboundRequest>();
			return;
		}
		if let Some(calls) = &self.upstream_calls {
			extensions.insert(crate::telemetry::upstream::OutboundRequest {
				calls: calls.clone(),
				labels,
			});
		}
	}

	pub fn start(&self, name: impl Into<Cow<'static, str>>) -> SpanWriteOnDrop {
		let mut span = match &self.inner {
			Some(i) => i.start(name),
			None => SpanWriteOnDrop::default(),
		};
		span.upstream_calls = self.upstream_calls.clone();
		span
	}

	pub fn start_outbound(&self, labels: OutboundCallLabels) -> SpanWriteOnDrop {
		let mut span = match &self.inner {
			Some(i) => i.start_with_details(
				labels.subtype.as_str(),
				SpanKind::Client,
				vec![
					KeyValue::new("agentgateway.outbound.kind", labels.kind.as_str()),
					KeyValue::new("agentgateway.outbound.subtype", labels.subtype.as_str()),
				],
			),
			None => SpanWriteOnDrop::default(),
		};
		span.upstream_calls = self.upstream_calls.clone();
		span
	}
}

#[derive(Debug, Clone)]
pub struct SpanWriterInner {
	parent: trc::TraceParent,
	inner: Arc<Mutex<Vec<BufferedSpan>>>,
}

impl SpanWriterInner {
	pub fn start(&self, name: impl Into<Cow<'static, str>>) -> SpanWriteOnDrop {
		self.start_with_details(name, SpanKind::Server, Vec::new())
	}

	fn start_with_details(
		&self,
		name: impl Into<Cow<'static, str>>,
		span_kind: SpanKind,
		attributes: Vec<KeyValue>,
	) -> SpanWriteOnDrop {
		// Create a unique child span ID for this recorded span.
		let child = self.parent.new_span();

		SpanWriteOnDrop {
			upstream_calls: None,
			name: Some(name.into()),
			span_kind,
			start_time: Some(SystemTime::now()),
			attributes,
			status: Status::default(),
			inner: self.inner.clone(),
			parent: Some(self.parent.clone()),
			span: Some(child),
		}
	}
}

pub struct SpanWriteOnDrop {
	upstream_calls: Option<crate::telemetry::upstream::UpstreamCalls>,
	name: Option<Cow<'static, str>>,
	span_kind: SpanKind,
	start_time: Option<SystemTime>,
	attributes: Vec<KeyValue>,
	status: Status,
	inner: Arc<Mutex<Vec<BufferedSpan>>>,
	parent: Option<trc::TraceParent>,
	span: Option<trc::TraceParent>,
}
impl Default for SpanWriteOnDrop {
	fn default() -> Self {
		Self {
			upstream_calls: None,
			name: None,
			span_kind: SpanKind::Internal,
			start_time: None,
			attributes: Vec::new(),
			status: Status::default(),
			inner: Arc::default(),
			parent: None,
			span: None,
		}
	}
}
impl SpanWriteOnDrop {
	pub fn span_writer(&self) -> SpanWriter {
		let inner = self.span.clone().map(|parent| {
			Arc::new(SpanWriterInner {
				parent,
				inner: self.inner.clone(),
			})
		});
		SpanWriter {
			inner,
			upstream_calls: self.upstream_calls.clone(),
		}
	}

	pub fn rename_span(&mut self, name: impl Into<Cow<'static, str>>) {
		if self.parent.is_some() {
			self.name = Some(name.into());
		}
	}

	pub fn inject_context(&self, req: &mut Request) {
		if let Some(span) = &self.span {
			span.insert_header(req);
		}
	}

	pub fn inject_headers(&self, headers: &mut ::http::HeaderMap) {
		if let Some(span) = &self.span {
			span.insert_headers(headers);
		}
	}

	pub fn inject_grpc_context<T>(&self, req: &mut tonic::Request<T>) {
		let Some(span) = &self.span else {
			return;
		};
		let traceparent = format!("{span:?}");
		if let Ok(value) = tonic::metadata::MetadataValue::try_from(traceparent.as_str()) {
			req.metadata_mut().insert("traceparent", value);
		}
	}

	pub fn add_attribute(&mut self, attribute: KeyValue) {
		if self.parent.is_some() {
			self.attributes.push(attribute);
		}
	}

	pub fn set_error(&mut self, error_type: impl Into<String>, description: impl Into<String>) {
		if self.parent.is_some() {
			self
				.attributes
				.push(KeyValue::new("error.type", error_type.into()));
			self.status = Status::error(description.into());
		}
	}

	pub fn record_http_client_status(&mut self, status: http::StatusCode) {
		self.add_attribute(KeyValue::new("http.status", i64::from(status.as_u16())));
		if status.is_client_error() || status.is_server_error() {
			// This is an outbound client span. A received error response is a successful
			// transport result, but the operation represented by the span failed.
			self.set_error(status.as_u16().to_string(), String::new());
		}
	}

	pub fn record_grpc_result<T>(&mut self, result: &Result<tonic::Response<T>, tonic::Status>) {
		match result {
			Ok(_) => self.add_attribute(KeyValue::new("grpc.status", 0_i64)),
			Err(status) => self.record_grpc_error(status),
		}
	}

	pub fn record_grpc_status(&mut self, code: tonic::Code) {
		self.add_attribute(KeyValue::new("grpc.status", i64::from(code as i32)));
	}

	pub fn record_grpc_error(&mut self, status: &tonic::Status) {
		self.record_grpc_status(status.code());
		self.set_error(semconv::grpc_status_code(status.code()), status.to_string());
	}
}
impl Drop for SpanWriteOnDrop {
	fn drop(&mut self) {
		let (Some(name), Some(parent), Some(span)) =
			(self.name.take(), self.parent.take(), self.span.take())
		else {
			return;
		};
		let end_time = SystemTime::now();

		// Store for later flush when the request log is finalized.
		if let Ok(mut spans) = self.inner.lock() {
			spans.push(BufferedSpan {
				name,
				span_kind: self.span_kind.clone(),
				start_time: self.start_time.unwrap_or(end_time),
				end_time,
				attributes: std::mem::take(&mut self.attributes),
				status: std::mem::take(&mut self.status),
				parent,
				span,
			});
		}
	}
}

#[derive(Debug)]
pub struct BufferedSpan {
	name: Cow<'static, str>,
	span_kind: SpanKind,
	start_time: SystemTime,
	end_time: SystemTime,
	attributes: Vec<KeyValue>,
	status: Status,
	parent: trc::TraceParent,
	span: trc::TraceParent,
}

impl BufferedSpan {
	fn into_span_data(self) -> opentelemetry_sdk::trace::SpanData {
		trc::trace_span_data(
			self.name,
			self.span_kind,
			&self.span,
			Some((&self.parent, false)),
			self.start_time,
			self.end_time,
			self.attributes,
			self.status,
		)
	}
}

#[cfg(test)]
mod tests {
	use std::future::ready;
	use std::net::SocketAddr;
	use std::sync::{Arc, Mutex};
	use std::time::Instant;

	use opentelemetry::trace::SpanKind;
	use opentelemetry_sdk::error::OTelSdkResult;
	use opentelemetry_sdk::trace::{SimpleSpanProcessor, SpanData, SpanExporter};
	use prometheus_client::encoding::text::encode;
	use prometheus_client::registry::Registry;

	use super::*;
	use crate::telemetry::metrics::{
		Metrics, OutboundCallKind, OutboundCallLabels, OutboundCallSubtype,
	};
	use crate::telemetry::trc;
	use crate::transport::stream::TCPConnectionInfo;
	use crate::types::frontend::{DatabaseLlmMode, LoggingPolicy};

	#[test]
	fn otlp_access_log_carries_a_body_and_timestamp() {
		let kv = [
			("http.request.method", Some(ValueBag::from("POST"))),
			("url.path", Some(ValueBag::from("/v1/messages"))),
			("http.response.status_code", Some(ValueBag::from(200_i64))),
		];
		let record = otlp_log_record("info", &kv);
		assert_eq!(
			record.body.and_then(|b| b.value),
			Some(any_value::Value::StringValue(
				"POST /v1/messages 200".to_string()
			))
		);
		assert!(record.time_unix_nano > 0);
		assert_eq!(record.attributes.len(), 3);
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

	fn test_tracer() -> (Arc<trc::Tracer>, RecordingSpanExporter) {
		test_tracer_with_fields(LoggingFields::default())
	}

	fn test_tracer_with_fields(fields: LoggingFields) -> (Arc<trc::Tracer>, RecordingSpanExporter) {
		let exporter = RecordingSpanExporter::default();
		let processor = trc::SharedSpanProcessor::new(SimpleSpanProcessor::new(exporter.clone()));
		let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
			.with_span_processor(processor.clone())
			.build();
		(
			Arc::new(trc::Tracer {
				provider: crate::telemetry::NonBlockingDrop::new(provider),
				processor,
				fields: Arc::new(fields),
				filter: None,
			}),
			exporter,
		)
	}

	fn test_request_log_with_registry() -> (RequestLog, Registry) {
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
		let log = RequestLog::new(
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
		);
		(log, registry)
	}

	fn test_request_log() -> RequestLog {
		test_request_log_with_registry().0
	}

	fn metric_test_llm_request() -> llm::LLMRequest {
		llm::LLMRequest {
			input_format: llm::InputFormat::Responses,
			request_model: "test-model".into(),
			provider: "test-provider".into(),
			..Default::default()
		}
	}

	fn encoded_metrics(registry: &Registry) -> String {
		let mut encoded = String::new();
		encode(&mut encoded, registry).unwrap();
		encoded
	}

	#[test]
	fn mcp_outcomes() {
		use crate::telemetry::metrics::MCPOutcome::*;
		let ok = Some(http::StatusCode::OK);
		let bad = Some(http::StatusCode::BAD_GATEWAY);
		for (status, is_error, rpc_error, expected) in [
			(ok, Some(false), false, success),
			(ok, Some(true), false, tool_error),
			(ok, None, true, protocol_error),
			(bad, Some(true), false, gateway_error),
			(ok, None, false, unknown),
		] {
			let mut log = test_request_log();
			log.status = status;
			let mut mcp = MCPInfo {
				method_name: Some("tools/call".into()),
				..Default::default()
			};
			mcp.set_tool("server".into(), "echo".into());
			mcp.tool.as_mut().unwrap().result = is_error.map(|e| serde_json::json!({"isError": e}));
			if rpc_error {
				mcp.capture_error(&rmcp::ErrorData::invalid_params("bad", None));
			}
			assert_eq!(mcp_outcome(&log, &mcp), expected);
		}
	}

	#[test]
	fn substrate_route_metric_uses_resolution_outcome_not_application_status() {
		let (mut log, registry) = test_request_log_with_registry();
		log.status = Some(crate::http::StatusCode::NOT_FOUND);
		log.ate_router_resume = Some(ateattr::ResumeDisposition::Triggered);
		log.ate_router_route_duration = Some(Duration::from_millis(10));
		log.ate_router_outcome = Some(ateattr::RouteOutcome::Ok);
		drop(DropOnLog::from(log));

		let mut encoded = String::new();
		prometheus_client::encoding::text::encode(&mut encoded, &registry).unwrap();
		assert!(
			encoded.contains("atenet_router_route_duration_seconds_bucket")
				&& encoded.contains("ate_router_outcome=\"ok\"")
				&& encoded.contains("ate_router_resume=\"triggered\""),
			"{encoded}"
		);
		assert!(!encoded.contains("ate_router_outcome=\"resume_error\""));
	}

	fn sampler_request() -> crate::http::Request {
		::http::Request::builder()
			.method(::http::Method::GET)
			.uri("http://example.com/trace")
			.body(crate::http::Body::empty())
			.unwrap()
	}

	fn sampling_expr(v: &str) -> Option<Arc<cel::Expression>> {
		Some(Arc::new(cel::Expression::new_strict(v).unwrap()))
	}

	fn traceparent(sampled: bool) -> TraceParent {
		let mut tp = TraceParent::new();
		tp.flags = u8::from(sampled);
		tp
	}

	/// The full sampling matrix. `parentNotSampled` is the only new capability: every other cell
	/// pins pre-existing behavior. `incoming` is `None` for a request with no `traceparent`,
	/// otherwise the parent's sampled flag.
	#[test]
	fn trace_sampled_matrix() {
		// (random, client, parent_not_sampled, incoming, sampled)
		let cases = [
			// No incoming traceparent: `randomSampling` applies, default off.
			(None, None, None, None, false),
			(Some("true"), None, None, None, true),
			(Some("false"), None, None, None, false),
			// Incoming `-01`: `clientSampling` applies, default on.
			(None, None, None, Some(true), true),
			(None, Some("true"), None, Some(true), true),
			(None, Some("false"), None, Some(true), false),
			// Incoming `-00`: `parentNotSampled` applies, default off.
			(None, None, None, Some(false), false),
			(None, None, Some("false"), Some(false), false),
			(None, None, Some("true"), Some(false), true),
			// `clientSampling` has no say over an unsampled parent, in either direction.
			(None, Some("true"), None, Some(false), false),
			(None, Some("false"), Some("true"), Some(false), true),
			(None, Some("true"), Some("false"), Some(false), false),
			// `parentNotSampled` has no say over an already-sampled parent.
			(None, Some("false"), Some("true"), Some(true), false),
			// `randomSampling` has no say once a traceparent is present.
			(Some("false"), None, None, Some(true), true),
			(Some("true"), None, None, Some(false), false),
		];

		for (random, client, parent_not_sampled, incoming, want) in cases {
			let sampler = TraceSampler {
				random_sampling: random.and_then(sampling_expr),
				client_sampling: client.and_then(sampling_expr),
				parent_not_sampled: parent_not_sampled.and_then(sampling_expr),
			};
			let tp = incoming.map(traceparent);
			let (got, reason) = sampler.trace_sampled(&sampler_request(), tp.as_ref());
			assert_eq!(
				got, want,
				"random={random:?} client={client:?} parentNotSampled={parent_not_sampled:?} incoming={incoming:?} reason={reason}"
			);
		}
	}

	#[test]
	fn trace_sampled_reports_unsampled_parent_reason() {
		let req = sampler_request();
		let unsampled = traceparent(false);

		let (_, honored) = TraceSampler::default().trace_sampled(&req, Some(&unsampled));
		assert_eq!(honored, "not sampled (unsampled parent)");

		let (_, forced) = TraceSampler {
			parent_not_sampled: sampling_expr("true"),
			..Default::default()
		}
		.trace_sampled(&req, Some(&unsampled));
		assert_eq!(forced, "sample (unsampled parent)");
	}

	fn llm_context_with_content() -> LLMContext {
		let request = llm::LLMRequest {
			input_format: llm::InputFormat::Responses,
			request_model: "test-model".into(),
			provider: "test-provider".into(),
			prompt: Some(Arc::new(vec![llm::SimpleChatCompletionMessage {
				role: "user".into(),
				content: "hello".into(),
			}])),
			..Default::default()
		};
		let mut context = LLMContext::from(request);
		context.completion = Some(vec!["world".to_string()]);
		context
	}

	#[test]
	fn gen_ai_request_duration_records_success_and_failure_outcomes() {
		for (status, error, reason, expected_error_type) in [
			(http::StatusCode::OK, None, None, None),
			(
				http::StatusCode::BAD_REQUEST,
				None,
				Some(ProxyResponseReason::DirectResponse),
				None,
			),
			(
				http::StatusCode::TOO_MANY_REQUESTS,
				None,
				Some(ProxyResponseReason::DirectResponse),
				None,
			),
			(http::StatusCode::TOO_MANY_REQUESTS, None, None, None),
			(
				http::StatusCode::BAD_REQUEST,
				Some("invalid request"),
				Some(ProxyResponseReason::InvalidRequest),
				Some("_OTHER"),
			),
			(
				http::StatusCode::TOO_MANY_REQUESTS,
				None,
				Some(ProxyResponseReason::Upstream),
				Some("_OTHER"),
			),
			(
				http::StatusCode::INTERNAL_SERVER_ERROR,
				None,
				Some(ProxyResponseReason::Upstream),
				Some("_OTHER"),
			),
			(
				http::StatusCode::BAD_GATEWAY,
				Some("connection failed"),
				Some(ProxyResponseReason::UpstreamFailure),
				Some("_OTHER"),
			),
			(
				http::StatusCode::INTERNAL_SERVER_ERROR,
				Some("unclassified failure"),
				None,
				Some("_OTHER"),
			),
		] {
			let (mut log, registry) = test_request_log_with_registry();
			log.status = Some(status);
			log.error = error.map(str::to_string);
			log.reason = reason;
			log.llm_request = Some(metric_test_llm_request());

			drop(DropOnLog::from(log));

			let encoded = encoded_metrics(&registry);
			let count = encoded
				.lines()
				.find(|line| line.starts_with("gen_ai_server_request_duration_count"))
				.unwrap_or_else(|| panic!("no GenAI request duration count in:\n{encoded}"));
			match expected_error_type {
				Some(expected) => assert!(
					count.contains(&format!("error_type=\"{expected}\"")),
					"expected error.type {expected} in: {count}"
				),
				None => assert!(
					!count.contains("error_type="),
					"successful request unexpectedly has error.type: {count}"
				),
			}
		}
	}

	#[test]
	fn grpc_refusal_by_the_proxy_logs_its_grpc_status() {
		use crate::http::jwt::TokenError;
		use crate::proxy::ProxyError;
		use crate::proxy::httpproxy::{resolve_response, set_final_response_fields};

		let refusal = || {
			Err(ProxyError::JwtAuthenticationFailure(
				TokenError::UnknownKeyId("rotated".into()),
			))
		};

		let mut log = test_request_log();
		let (mut response, reason) = resolve_response(refusal(), &mut log, true);
		set_final_response_fields(&mut log, &reason, &mut response);
		assert_eq!(response.status(), http::StatusCode::OK);
		assert_eq!(
			log.grpc_status.load(),
			Some(tonic::Code::Unauthenticated as u8)
		);

		let mut log = test_request_log();
		log.grpc_status.store(Some(tonic::Code::Internal as u8));
		let (mut response, reason) = resolve_response(refusal(), &mut log, false);
		set_final_response_fields(&mut log, &reason, &mut response);
		assert_eq!(response.status(), http::StatusCode::UNAUTHORIZED);
		assert_eq!(log.grpc_status.load(), None);
	}

	#[test]
	fn mcp_authorization_denial_sets_internal_error_context() {
		use crate::mcp;
		use crate::proxy::ProxyError;
		use crate::proxy::httpproxy::resolve_response;

		let error = ProxyError::MCP(mcp::Error::Authorization(
			rmcp::model::RequestId::Number(7),
			"tool".to_string(),
			"private-item".to_string(),
		));
		let mut log = test_request_log();
		let (response, reason) = resolve_response(Err(error), &mut log, false);
		let detail = "mcp: authorization denied for tool: private-item";
		assert_eq!(reason, ProxyResponseReason::Authorization);
		assert_eq!(log.reason, Some(ProxyResponseReason::Authorization));
		assert_eq!(log.error.as_deref(), Some(detail));
		let context = response
			.extensions()
			.get::<crate::cel::ProxyContext>()
			.unwrap();
		let error = context.error.as_ref().unwrap();
		assert_eq!(error.reason, "Authorization");
		assert_eq!(error.message, detail);
	}

	#[test]
	fn gen_ai_duration_preserves_response_failures_and_snapshot_metadata() {
		use crate::http::transformation_cel::TransformationMetadata;
		use crate::proxy::ProxyError;
		use crate::proxy::httpproxy::{resolve_response, set_final_response_fields};

		for upstream_failed in [false, true] {
			for policy in ["none", "error", "direct"] {
				let (mut log, registry) = test_request_log_with_registry();
				log.llm_request = Some(metric_test_llm_request());
				log
					.cel
					.ctx()
					.register_log_expression(&Expression::new_strict("proxy.error").unwrap());
				let initial = if upstream_failed {
					Err(ProxyError::NoHealthyEndpoints)
				} else {
					Ok(::http::Response::new(crate::http::Body::empty()))
				};
				let (mut response, mut reason) = resolve_response(initial, &mut log, false);
				let original_reason = reason;
				let metadata = TransformationMetadata(serde_json::Map::from_iter([(
					"marker".to_string(),
					serde_json::json!("retained"),
				)]));
				response.extensions_mut().insert(metadata.clone());
				match policy {
					"error" => {
						(response, reason) = resolve_response(
							Err(ProxyError::ProcessingString("policy failed".to_string())),
							&mut log,
							false,
						);
						response.extensions_mut().insert(metadata.clone());
					},
					"direct" => {
						let mut replacement = ::http::Response::builder()
							.status(http::StatusCode::TOO_MANY_REQUESTS)
							.body(crate::http::Body::empty())
							.unwrap();
						replacement.extensions_mut().insert(metadata.clone());
						(response, reason) = resolve_response(
							Err(ProxyError::direct_response(replacement)),
							&mut log,
							false,
						);
					},
					_ => {},
				}
				let expected_reason = match policy {
					"error" => ProxyError::ProcessingString("policy failed".to_string()).as_reason(),
					"direct" => ProxyResponseReason::DirectResponse,
					_ => original_reason,
				};
				assert_eq!(reason, expected_reason);
				let failed = upstream_failed || policy == "error";
				assert_eq!(log.error.is_some(), failed);
				if upstream_failed {
					assert!(
						log
							.error
							.as_ref()
							.unwrap()
							.contains(&ProxyError::NoHealthyEndpoints.to_string())
					);
				}
				if policy == "error" {
					assert!(log.error.as_ref().unwrap().contains("policy failed"));
				}
				// Resolution must leave extensions intact for the single final snapshot.
				assert!(log.response_snapshot.is_none());
				assert_eq!(
					response
						.extensions()
						.get::<TransformationMetadata>()
						.unwrap()
						.0,
					metadata.0
				);
				assert_eq!(
					response
						.extensions()
						.get::<cel::ProxyContext>()
						.and_then(|context| context.error.as_ref())
						.is_some(),
					failed
				);
				set_final_response_fields(&mut log, &reason, &mut response);
				assert_eq!(log.status, Some(response.status()));
				assert_eq!(log.reason, Some(reason));
				let snapshot = log.response_snapshot.as_ref().unwrap();
				assert_eq!(snapshot.metadata.as_ref().unwrap().0, metadata.0);
				let error = snapshot
					.proxy
					.as_ref()
					.and_then(|context| context.error.as_ref());
				assert_eq!(error.is_some(), failed);
				if let Some(error) = error {
					assert_eq!(Some(&error.message), log.error.as_ref());
					assert_eq!(
						error.reason,
						if policy == "direct" {
							original_reason
						} else {
							reason
						}
						.to_string()
					);
				}
				drop(DropOnLog::from(log));
				let encoded = encoded_metrics(&registry);
				let count = encoded
					.lines()
					.find(|line| line.starts_with("gen_ai_server_request_duration_count"))
					.unwrap();
				assert_eq!(count.contains("error_type=\"_OTHER\""), failed, "{count}");
			}
		}
	}

	#[test]
	fn gen_ai_metrics_use_the_request_operation() {
		for (format, operation) in [
			(InputFormat::Completions, "chat"),
			(InputFormat::Messages, "chat"),
			(InputFormat::Responses, "chat"),
			(InputFormat::GenerateContent, "generate_content"),
			(InputFormat::Embeddings, "embeddings"),
			(InputFormat::Realtime, "realtime"),
			(InputFormat::Rerank, "rerank"),
			(InputFormat::Decisions, "decisions"),
			(InputFormat::CountTokens, "count_tokens"),
			(InputFormat::GeminiCountTokens, "count_tokens"),
			(InputFormat::Detect(None), "unknown"),
			(InputFormat::Detect(Some(DetectedOperation::Chat)), "chat"),
			(
				InputFormat::Detect(Some(DetectedOperation::TextCompletion)),
				"text_completion",
			),
		] {
			for streaming in [false, true] {
				for has_response in [false, true] {
					let (mut log, registry) = test_request_log_with_registry();
					let mut request = metric_test_llm_request();
					request.input_format = format;
					request.streaming = streaming;
					log.llm_request = Some(request.clone());
					if has_response {
						log.llm_response.store(Some(llm::LLMInfo::new(
							request,
							llm::LLMResponse {
								input_tokens: Some(10),
								..Default::default()
							},
						)));
						log.status = Some(http::StatusCode::OK);
					} else {
						log.error = Some("connection failed".to_string());
					}
					drop(DropOnLog::from(log));
					let encoded = encoded_metrics(&registry);
					let counts: Vec<_> = encoded
						.lines()
						.filter(|line| {
							line.starts_with("gen_ai_server_request_duration_count")
								|| line.starts_with("gen_ai_client_token_usage_count")
						})
						.collect();
					assert_eq!(counts.len(), if has_response { 2 } else { 1 });
					for count in counts {
						assert!(
							count.contains(&format!("gen_ai_operation_name=\"{operation}\"")),
							"{count}"
						);
					}
				}
			}
		}
	}

	#[test]
	fn gen_ai_request_duration_requires_a_recognized_llm_operation() {
		let (mut log, registry) = test_request_log_with_registry();
		log.status = Some(http::StatusCode::BAD_GATEWAY);
		log.error = Some("connection failed".to_string());
		log.reason = Some(ProxyResponseReason::UpstreamFailure);

		drop(DropOnLog::from(log));

		let encoded = encoded_metrics(&registry);
		assert!(
			!encoded
				.lines()
				.any(|line| line.starts_with("gen_ai_server_request_duration_count")),
			"non-GenAI request emitted a GenAI duration observation:\n{encoded}"
		);
	}

	#[test]
	fn gen_ai_error_type_is_specific_to_request_duration() {
		let (mut log, registry) = test_request_log_with_registry();
		let request = metric_test_llm_request();
		let response = llm::LLMResponse {
			input_tokens: Some(10),
			output_tokens: Some(5),
			..Default::default()
		};
		log.status = Some(http::StatusCode::INTERNAL_SERVER_ERROR);
		log.llm_request = Some(request.clone());
		log
			.llm_response
			.store(Some(llm::LLMInfo::new(request, response)));

		drop(DropOnLog::from(log));

		let encoded = encoded_metrics(&registry);
		let duration_count = encoded
			.lines()
			.find(|line| line.starts_with("gen_ai_server_request_duration_count"))
			.unwrap_or_else(|| panic!("no GenAI request duration count in:\n{encoded}"));
		assert!(duration_count.contains("error_type=\"_OTHER\""));
		for token_line in encoded
			.lines()
			.filter(|line| line.starts_with("gen_ai_client_token_usage"))
		{
			assert!(
				!token_line.contains("error_type="),
				"token metric unexpectedly has error.type: {token_line}"
			);
		}
	}

	#[test]
	fn database_llm_omitted_preserves_legacy_payload_without_capture_requirements() {
		let policy: LoggingPolicy = serde_json::from_value(serde_json::json!({
			"database": {}
		}))
		.unwrap();
		let mut log = test_request_log();

		crate::proxy::httpproxy::apply_logging_policy_to_log(&mut log, &policy);

		assert_eq!(log.database_llm, None);
		assert!(!log.cel.cel_context.needs_llm_prompt());
		assert!(!log.cel.cel_context.needs_llm_completion());
		assert!(database_llm_payload(None, None, Some(&llm_context_with_content())).is_some());
	}

	#[test]
	fn database_llm_full_enables_capture_requirements() {
		let policy: LoggingPolicy = serde_json::from_value(serde_json::json!({
			"database": {"llm": "full"}
		}))
		.unwrap();
		let mut log = test_request_log();

		crate::proxy::httpproxy::apply_logging_policy_to_log(&mut log, &policy);

		assert_eq!(log.database_llm, Some(DatabaseLlmMode::Full));
		assert!(!log.cel.cel_context.needs_llm_prompt());
		assert!(log.cel.cel_context.needs_llm_completion());
		assert!(log.cel.cel_context.needs_llm_tool_calls());
	}

	#[test]
	fn database_llm_metadata_does_not_persist_captured_content() {
		let context = llm_context_with_content();
		assert!(database_llm_payload(Some(DatabaseLlmMode::Metadata), None, Some(&context)).is_none());
	}

	#[test]
	fn database_add_can_capture_content_without_enabling_payload_storage() {
		let policy: LoggingPolicy = serde_json::from_value(serde_json::json!({
			"database": {
				"llm": "metadata",
				"add": {"my.prompt": "llm.prompt"}
			}
		}))
		.unwrap();
		let mut log = test_request_log();
		let database = policy.database.as_ref().unwrap();
		for expression in database.add.values_unordered() {
			log
				.cel
				.cel_context
				.register_log_expression(expression.as_ref());
		}

		crate::proxy::httpproxy::apply_logging_policy_to_log(&mut log, &policy);

		assert!(log.cel.cel_context.needs_llm_prompt());
		assert!(!log.cel.cel_context.needs_llm_completion());
		assert!(log.cel.database_fields.add.contains_key("my.prompt"));
		assert!(
			database_llm_payload(
				Some(DatabaseLlmMode::Metadata),
				None,
				Some(&llm_context_with_content())
			)
			.is_none()
		);
	}

	#[test]
	fn database_llm_full_persists_content_in_payload_only() {
		let mut context = llm_context_with_content();
		context.completion = Some(vec![String::new()]);
		context.tool_calls = Some(vec![agent_llm::types::ToolCall {
			id: "call-1".into(),
			name: "lookup".into(),
			arguments: serde_json::json!({"query": "weather"}),
		}]);
		let messages = vec![agent_llm::types::NormalizedMessage {
			role: "user".into(),
			parts: vec![agent_llm::types::NormalizedMessagePart::text(
				"hello".into(),
			)],
		}];
		let payload =
			database_llm_payload(Some(DatabaseLlmMode::Full), Some(&messages), Some(&context)).unwrap();
		assert_eq!(
			payload.request_prompt_json,
			Some(serde_json::json!([{
				"role": "user",
				"parts": [{"type": "text", "text": "hello"}]
			}]))
		);
		assert_eq!(
			payload.response_completion_json,
			Some(serde_json::json!([{
				"role": "assistant",
				"parts": [
					{
						"type": "toolCall",
						"id": "call-1",
						"name": "lookup",
						"arguments": {"query": "weather"}
					}
				]
			}]))
		);
	}

	#[test]
	fn default_health_treats_server_grpc_status_as_unhealthy() {
		let mut log = test_request_log();
		log.status = Some(http::StatusCode::OK);
		log.grpc_status.store(Some(13));
		assert!(DropOnLog::default_unhealthy(&log));

		log.grpc_status.store(Some(3));
		assert!(!DropOnLog::default_unhealthy(&log));

		log.grpc_status.store(Some(0));
		assert!(!DropOnLog::default_unhealthy(&log));
	}

	#[tokio::test]
	async fn delegated_provider_is_evicted_when_endpoint_selection_fails() {
		let endpoints = crate::types::loadbalancer::EndpointSet::<()>::new_empty(1);
		let provider = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let mut log = test_request_log();
		log.delegated_provider_request_handle =
			Some(endpoints.start_request("provider".into(), &provider));
		log.delegated_provider_health_policy = Some(health::Policy {
			eviction: Some(health::Eviction {
				consecutive_failures: Some(1),
				duration: Some(Duration::from_secs(30)),
				..Default::default()
			}),
			..Default::default()
		});
		log.status = Some(http::StatusCode::SERVICE_UNAVAILABLE);
		drop(DropOnLog::from(log));
		assert_eq!(provider.consecutive_failures(), 1);
		assert_eq!(provider.times_ejected(), 1);
	}

	#[tokio::test]
	async fn delegated_provider_does_not_double_count_endpoint_failure() {
		let endpoints = crate::types::loadbalancer::EndpointSet::<()>::new_empty(1);
		let provider = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let endpoint = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let mut log = test_request_log();
		log.delegated_provider_request_handle =
			Some(endpoints.start_request("provider".into(), &provider));
		log.delegated_provider_health_policy = Some(health::Policy {
			eviction: Some(health::Eviction {
				consecutive_failures: Some(1),
				..Default::default()
			}),
			..Default::default()
		});
		log.request_handle = Some(endpoints.start_request("endpoint".into(), &endpoint));
		log.status = Some(http::StatusCode::SERVICE_UNAVAILABLE);
		drop(DropOnLog::from(log));
		assert_eq!(provider.consecutive_failures(), 0);
		assert_eq!(provider.times_ejected(), 0);
		assert_eq!(endpoint.consecutive_failures(), 1);
	}

	#[tokio::test]
	async fn delegated_provider_stays_healthy_after_inference_fail_open() {
		let endpoints = crate::types::loadbalancer::EndpointSet::<()>::new_empty(1);
		let provider = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let endpoint = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		endpoints
			.start_request("provider".into(), &provider)
			.finish_request(false, Some(Duration::ZERO), None, None);
		assert_eq!(provider.consecutive_failures(), 1);
		let mut log = test_request_log();
		log.delegated_provider_request_handle =
			Some(endpoints.start_request("provider".into(), &provider));
		log.delegated_provider_health_policy = Some(health::Policy {
			eviction: Some(health::Eviction {
				consecutive_failures: Some(1),
				..Default::default()
			}),
			..Default::default()
		});
		log.request_handle = Some(endpoints.start_request("endpoint".into(), &endpoint));
		log.status = Some(http::StatusCode::OK);
		drop(DropOnLog::from(log));
		assert_eq!(provider.consecutive_failures(), 0);
		assert_eq!(provider.times_ejected(), 0);
		assert_eq!(endpoint.consecutive_failures(), 0);
	}

	#[tokio::test]
	async fn delegated_provider_retry_attempt_is_recorded_once() {
		let endpoints = crate::types::loadbalancer::EndpointSet::<()>::new_empty(1);
		let provider = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let endpoint = Arc::new(crate::types::loadbalancer::EndpointInfo::new());
		let mut log = test_request_log();
		log.delegated_provider_request_handle =
			Some(endpoints.start_request("provider".into(), &provider));
		log.request_handle = Some(endpoints.start_request("endpoint".into(), &endpoint));
		log.finalize_request_handle_for_attempt(
			Timestamp::now(),
			Some(http::StatusCode::SERVICE_UNAVAILABLE),
			None,
			None,
			None,
			None,
		);
		assert_eq!(provider.consecutive_failures(), 0);
		assert_eq!(endpoint.consecutive_failures(), 1);
		drop(DropOnLog::from(log));
		assert_eq!(provider.consecutive_failures(), 0);
		assert_eq!(endpoint.consecutive_failures(), 1);
	}

	#[test]
	fn downstream_disconnect_does_not_affect_backend_health() {
		let endpoints = crate::types::loadbalancer::EndpointSet::<()>::new_empty(1);
		let info = Arc::new(crate::types::loadbalancer::EndpointInfo::new());

		// The client went away while the upstream response was still being processed.
		let (mut log, registry) = test_request_log_with_registry();
		log.reason = Some(ProxyResponseReason::Upstream);
		log.request_handle = Some(endpoints.start_request("ep".into(), &info));
		drop(DropOnLog::from(log));
		assert_eq!(info.consecutive_failures(), 0);
		assert!(
			encoded_metrics(&registry).contains("reason=\"DownstreamDisconnect\""),
			"{}",
			encoded_metrics(&registry)
		);

		let mut log = test_request_log();
		log.status = Some(http::StatusCode::SERVICE_UNAVAILABLE);
		log.reason = Some(ProxyResponseReason::Upstream);
		log.request_handle = Some(endpoints.start_request("ep".into(), &info));
		drop(DropOnLog::from(log));
		assert_eq!(info.consecutive_failures(), 1);
	}

	#[test]
	fn span_writer_flushes_recorded_spans_as_children_of_request_span() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.tracer = Some(tracer.clone());

		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		request.outgoing_span = Some(outgoing.clone());

		{
			let _span = request.span_writer().start("buffered child span");
		}

		drop(DropOnLog::from(request));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		assert_eq!(spans.len(), 2);

		let child = spans
			.iter()
			.find(|span| span.name.as_ref() == "buffered child span")
			.expect("buffered span should be exported");
		assert_eq!(child.span_kind, SpanKind::Server);
		assert_eq!(child.parent_span_id, outgoing.span_id.into());
		assert_eq!(child.span_context.trace_id(), outgoing.trace_id.into());
		assert!(!child.parent_span_is_remote);
	}

	#[test]
	fn span_writer_records_outbound_client_span_and_propagates_it() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.tracer = Some(tracer.clone());

		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		request.outgoing_span = Some(outgoing.clone());

		let mut outbound_request = ::http::Request::new(crate::http::Body::empty());
		{
			let mut span = request.span_writer().start_outbound(OutboundCallLabels {
				kind: OutboundCallKind::Policy,
				subtype: OutboundCallSubtype::ExtAuthz,
			});
			span.inject_context(&mut outbound_request);
			span.set_error(
				ProxyResponseReason::ExtAuth.to_string(),
				"authorization denied",
			);
		}
		let propagated = trc::TraceParent::from_request(&outbound_request).unwrap();

		drop(DropOnLog::from(request));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		let child = spans
			.iter()
			.find(|span| span.name.as_ref() == OutboundCallSubtype::ExtAuthz.as_str())
			.expect("outbound span should be exported");
		assert_eq!(child.span_kind, SpanKind::Client);
		assert_eq!(child.parent_span_id, outgoing.span_id.into());
		assert_eq!(child.span_context.trace_id(), outgoing.trace_id.into());
		assert_eq!(child.span_context.span_id(), propagated.span_id.into());
		assert!(child.attributes.contains(&KeyValue::new(
			"agentgateway.outbound.kind",
			OutboundCallKind::Policy.as_str(),
		)));
		assert!(child.attributes.contains(&KeyValue::new(
			"agentgateway.outbound.subtype",
			OutboundCallSubtype::ExtAuthz.as_str(),
		)));
		assert!(child.attributes.contains(&KeyValue::new(
			"error.type",
			ProxyResponseReason::ExtAuth.to_string(),
		)));
		assert_eq!(child.status, Status::error("authorization denied"));
	}

	#[test]
	fn outbound_client_span_classifies_http_response_status() {
		let (tracer, _exporter) = test_tracer();
		let mut request = test_request_log();
		request.tracer = Some(tracer);
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		request.outgoing_span = Some(outgoing);

		for (status, expected) in [
			(http::StatusCode::OK, Status::default()),
			(http::StatusCode::FOUND, Status::default()),
			(http::StatusCode::TOO_MANY_REQUESTS, Status::error("")),
			(http::StatusCode::INTERNAL_SERVER_ERROR, Status::error("")),
		] {
			let mut span = request.span_writer().start_outbound(OutboundCallLabels {
				kind: OutboundCallKind::Primary,
				subtype: OutboundCallSubtype::Llm,
			});
			span.record_http_client_status(status);

			assert_eq!(span.status, expected, "status {status}");
			assert!(
				span
					.attributes
					.contains(&KeyValue::new("http.status", i64::from(status.as_u16()),))
			);
			let error_type = span
				.attributes
				.iter()
				.find(|attribute| attribute.key.as_str() == "error.type");
			if status.is_client_error() || status.is_server_error() {
				assert_eq!(
					error_type.map(|attribute| attribute.value.as_str().into_owned()),
					Some(status.as_u16().to_string()),
				);
			} else {
				assert!(error_type.is_none());
			}
		}
	}

	#[test]
	fn span_writer_noops_for_unsampled_outgoing_span() {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.tracer = Some(tracer.clone());

		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 0;
		request.outgoing_span = Some(outgoing);

		{
			let mut span = request.span_writer().start("buffered child span");
			span.rename_span("renamed child span");
		}

		drop(DropOnLog::from(request));
		let _ = tracer.provider.force_flush();

		assert!(exporter.finished_spans().is_empty());
	}

	#[test]
	fn llm_span_uses_cache_inclusive_input_tokens() {
		let request = llm::LLMRequest {
			input_format: InputFormat::Messages,
			cache_convention: llm::CacheTokenConvention::InputExcludesCache,
			request_model: strng::literal!("claude"),
			provider: strng::literal!("anthropic"),
			params: llm::LLMRequestParams {
				encoding_format: Some(strng::literal!("float")),
				..Default::default()
			},
			..Default::default()
		};
		let response = llm::LLMResponse {
			input_tokens: Some(50),
			cached_input_tokens: Some(40),
			cache_creation_input_tokens: Some(10),
			input_audio_tokens: Some(3),
			output_tokens: Some(20),
			output_audio_tokens: Some(4),
			reasoning_tokens: Some(5),
			total_tokens: Some(70),
			response_id: Some(strng::literal!("msg_123")),
			finish_reasons: Some(vec![strng::literal!("end_turn")]),
			..Default::default()
		};

		let (tracer, exporter) = test_tracer();
		let mut log = test_request_log();
		log.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		log.outgoing_span = Some(outgoing);
		log.llm_request = Some(request.clone());
		log
			.llm_response
			.store(Some(llm::LLMInfo::new(request, response)));

		drop(DropOnLog::from(log));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		let span = spans
			.iter()
			.find(|span| span.name.as_ref() == "unknown")
			.expect("request span should be exported");
		let value = |key: &str| {
			span
				.attributes
				.iter()
				.find(|attr| attr.key.as_str() == key)
				.map(|attr| &attr.value)
		};
		assert_eq!(
			value("gen_ai.usage.input_tokens"),
			Some(&opentelemetry::Value::I64(100))
		);
		assert_eq!(
			value("gen_ai.usage.cache_read.input_tokens"),
			Some(&opentelemetry::Value::I64(40))
		);
		assert_eq!(
			value("gen_ai.usage.cache_creation.input_tokens"),
			Some(&opentelemetry::Value::I64(10))
		);
		assert_eq!(
			value("gen_ai.usage.reasoning_tokens"),
			Some(&opentelemetry::Value::I64(5))
		);
		assert_eq!(
			value("gen_ai.usage.input_audio_tokens"),
			Some(&opentelemetry::Value::I64(3))
		);
		assert_eq!(
			value("gen_ai.usage.output_audio_tokens"),
			Some(&opentelemetry::Value::I64(4))
		);
		assert_eq!(
			value("gen_ai.response.id"),
			Some(&opentelemetry::Value::String("msg_123".into()))
		);
		assert_eq!(
			value("gen_ai.response.finish_reasons"),
			Some(&opentelemetry::Value::Array(opentelemetry::Array::String(
				vec!["end_turn".into()]
			)))
		);
		assert_eq!(
			value("gen_ai.request.encoding_formats"),
			Some(&opentelemetry::Value::Array(opentelemetry::Array::String(
				vec!["float".into()]
			)))
		);
	}

	#[tokio::test]
	async fn llm_cost_breakdown_span_attributes() {
		let catalog_file = tempfile::NamedTempFile::new().unwrap();
		fs_err::write(
			catalog_file.path(),
			r#"{"providers":{"openai":{"models":{"my-model":{"rates":{"input":"1","output":"2","perPage":"0.005"}}}}}}"#,
		)
		.unwrap();
		let catalog = ModelCatalog::new(vec![crate::ModelCatalogSource::File {
			file: catalog_file.path().to_path_buf(),
		}])
		.await
		.unwrap();
		let request = llm::LLMRequest {
			input_format: InputFormat::Completions,
			cache_convention: llm::CacheTokenConvention::InputIncludesCache,
			request_model: strng::literal!("my-model"),
			provider: strng::literal!("openai"),
			..Default::default()
		};
		let response = llm::LLMResponse {
			input_tokens: Some(1_000_000),
			output_tokens: Some(0),
			pages: Some(4),
			..Default::default()
		};
		for _ in 0..20 {
			let projection = catalog.project(&llm::LLMInfo::new(request.clone(), response.clone()));
			if projection.cost.is_some() {
				break;
			}
			tokio::time::sleep(Duration::from_millis(25)).await;
		}

		let (tracer, exporter) = test_tracer();
		let mut log = test_request_log();
		log.model_catalog = catalog;
		log.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		log.outgoing_span = Some(outgoing);
		log.llm_request = Some(request.clone());
		log
			.llm_response
			.store(Some(llm::LLMInfo::new(request, response)));

		drop(DropOnLog::from(log));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		let span = spans
			.iter()
			.find(|span| span.name.as_ref() == "unknown")
			.expect("request span should be exported");
		let has = |key: &str| span.attributes.iter().any(|attr| attr.key.as_str() == key);
		for expected in [
			"agw.ai.usage.cost.total", // lossless decimal total (also on the structured log)
			"agw.ai.usage.cost.input", // a span-only exact breakdown component
		] {
			assert!(has(expected), "expected {expected} span attribute");
		}
		let value = |key: &str| {
			span
				.attributes
				.iter()
				.find(|attr| attr.key.as_str() == key)
				.map(|attr| attr.value.to_string())
		};
		// 1M input tokens at $1/1M plus 4 pages at $0.005/page: the page line is priced per page.
		assert_eq!(value("agw.ai.usage.cost.pages").as_deref(), Some("0.020"));
		assert_eq!(value("agw.ai.usage.cost.total").as_deref(), Some("1.020"));
		assert!(
			span
				.attributes
				.iter()
				.all(|attr| attr.key.as_str() != "gen_ai.usage.cost"),
			"cost must not be emitted under the GenAI semantic convention namespace"
		);
		assert!(
			span
				.attributes
				.iter()
				.all(|attr| attr.key.as_str() != "agw.usage.cost"),
			"cost should use the AGW AI usage namespace"
		);
	}

	#[test]
	fn original_model_span_attribute() {
		let (tracer, exporter) = test_tracer();
		let mut log = test_request_log();
		log.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		log.outgoing_span = Some(outgoing);
		log.llm_request = Some(metric_test_llm_request());
		log.original_model = Some("smart-model".to_string());

		drop(DropOnLog::from(log));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		let span = spans
			.iter()
			.find(|span| span.name.as_ref() == "unknown")
			.expect("request span should be exported");
		let value = |key: &str| {
			span
				.attributes
				.iter()
				.find(|attr| attr.key.as_str() == key)
				.map(|attr| attr.value.to_string())
		};
		assert_eq!(value("gen_ai.request.model").as_deref(), Some("test-model"));
		assert_eq!(
			value("agw.ai.original_model").as_deref(),
			Some("smart-model")
		);
	}

	#[test]
	fn a2a_response_span_attributes() {
		let (tracer, exporter) = test_tracer();
		let mut log = test_request_log();
		log.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		log.outgoing_span = Some(outgoing);
		log.backend_protocol = Some(cel::BackendProtocol::a2a);
		log.a2a_method = Some(strng::literal!("tasks/send"));
		log.a2a_response = Some(a2a::ResponseInfo {
			outcome: a2a::ResponseOutcome::Error,
			error_code: Some(-32602),
			error_reason: None,
			error_message: None,
			result_kind: Some(strng::literal!("task")),
			task_state: Some(strng::literal!("failed")),
			context_id: Some(strng::literal!("ctx-123")),
		});

		drop(DropOnLog::from(log));
		let _ = tracer.provider.force_flush();

		let spans = exporter.finished_spans();
		let span = spans
			.iter()
			.find(|span| span.name.as_ref() == "unknown")
			.expect("request span should be exported");
		let has = |key: &str| span.attributes.iter().any(|attr| attr.key.as_str() == key);
		for expected in [
			"a2a.response.outcome",
			"a2a.response.error_code",
			"a2a.result.kind",
			"a2a.task.state",
			"a2a.context.id",
		] {
			assert!(has(expected), "expected {expected} span attribute");
		}
	}

	fn export_request_span(
		names: semconv::OtelAttributeNames,
		fields: LoggingFields,
		setup: impl FnOnce(&mut RequestLog),
	) -> Vec<KeyValue> {
		export_request_span_data(names, fields, setup).attributes
	}

	fn export_request_span_data(
		names: semconv::OtelAttributeNames,
		fields: LoggingFields,
		setup: impl FnOnce(&mut RequestLog),
	) -> SpanData {
		let (tracer, exporter) = test_tracer_with_fields(fields);
		let mut log = test_request_log();
		log.cel.otel_attribute_names = names;
		log.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		log.outgoing_span = Some(outgoing);
		setup(&mut log);

		drop(DropOnLog::from(log));
		let _ = tracer.provider.force_flush();

		exporter
			.finished_spans()
			.into_iter()
			.find(|span| span.span_kind == SpanKind::Server)
			.expect("request span should be exported")
	}

	fn span_value<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a opentelemetry::Value> {
		attributes
			.iter()
			.find(|attr| attr.key.as_str() == key)
			.map(|attr| &attr.value)
	}

	fn renamed_request(log: &mut RequestLog) {
		log.retry_attempt = Some(2);
		log.error = Some("upstream failed".to_string());
		log.grpc_status.store(Some(14));
		log.jwt_sub = Some("subject".to_string());
		log.tls_info = Some(TLSConnectionInfo {
			src_identity: None,
			server_name: Some("sni.example.com".to_string()),
			negotiated_alpn: None,
			handshake: None,
		});
	}

	#[test]
	fn request_span_uses_legacy_attribute_names_by_default() {
		let attributes = export_request_span(
			Default::default(),
			LoggingFields::default(),
			renamed_request,
		);
		assert_eq!(
			span_value(&attributes, "grpc.status"),
			Some(&opentelemetry::Value::I64(14))
		);
		for present in [
			"retry.attempt",
			"tls.sni",
			"jwt.sub",
			"trace.id",
			"duration",
		] {
			assert!(
				span_value(&attributes, present).is_some(),
				"missing {present}"
			);
		}
		for absent in [
			"rpc.status_code",
			"rpc.system.name",
			"agw.retry.attempt",
			"agw.jwt.sub",
			"error",
		] {
			assert_eq!(span_value(&attributes, absent), None, "unexpected {absent}");
		}
	}

	#[test]
	fn request_span_uses_latest_attribute_names() {
		let attributes = export_request_span(
			semconv::OtelAttributeNames::Latest,
			LoggingFields::default(),
			renamed_request,
		);
		assert_eq!(
			span_value(&attributes, "agw.retry.attempt"),
			Some(&opentelemetry::Value::I64(2))
		);
		assert_eq!(
			span_value(&attributes, "rpc.status_code"),
			Some(&opentelemetry::Value::String("UNAVAILABLE".into()))
		);
		assert_eq!(
			span_value(&attributes, "rpc.system.name"),
			Some(&opentelemetry::Value::String("grpc".into()))
		);
		assert_eq!(
			span_value(&attributes, "server.address"),
			Some(&opentelemetry::Value::String("sni.example.com".into()))
		);
		assert!(span_value(&attributes, "agw.jwt.sub").is_some());
		for absent in [
			"retry.attempt",
			"http.request.resend_count",
			"grpc.status",
			"tls.sni",
			"jwt.sub",
			"trace.id",
			"span.id",
			"duration",
			"error",
			"agw.trace.id",
			"agw.span.id",
			"agw.duration",
			"agw.error",
		] {
			assert_eq!(span_value(&attributes, absent), None, "unexpected {absent}");
		}
	}

	#[test]
	fn request_span_duplicates_attribute_names() {
		let attributes = export_request_span(
			semconv::OtelAttributeNames::Duplicate,
			LoggingFields::default(),
			renamed_request,
		);
		assert_eq!(
			span_value(&attributes, "grpc.status"),
			Some(&opentelemetry::Value::I64(14))
		);
		assert_eq!(
			span_value(&attributes, "rpc.status_code"),
			Some(&opentelemetry::Value::String("UNAVAILABLE".into()))
		);
		for present in [
			"retry.attempt",
			"agw.retry.attempt",
			"rpc.system.name",
			"tls.sni",
			"server.address",
			"jwt.sub",
			"agw.jwt.sub",
			"trace.id",
			"duration",
		] {
			assert!(
				span_value(&attributes, present).is_some(),
				"missing {present}"
			);
		}
		for absent in [
			"agw.trace.id",
			"agw.span.id",
			"agw.duration",
			"error",
			"agw.error",
		] {
			assert_eq!(span_value(&attributes, absent), None, "unexpected {absent}");
		}
	}

	fn export_outbound_span(names: semconv::OtelAttributeNames) -> Vec<KeyValue> {
		let (tracer, exporter) = test_tracer();
		let mut request = test_request_log();
		request.cel.otel_attribute_names = names;
		request.tracer = Some(tracer.clone());
		let mut outgoing = trc::TraceParent::new();
		outgoing.flags = 1;
		request.outgoing_span = Some(outgoing);
		{
			let mut span = request.span_writer().start_outbound(OutboundCallLabels {
				kind: OutboundCallKind::Policy,
				subtype: OutboundCallSubtype::ExtAuthz,
			});
			span.add_attribute(KeyValue::new("http.method", "POST"));
			span.add_attribute(KeyValue::new("http.host", "authz.example.com"));
			span.add_attribute(KeyValue::new("http.path", "/check?debug=1"));
			span.add_attribute(KeyValue::new("mcp.target", "everything"));
			span.record_http_client_status(http::StatusCode::OK);
			span.record_grpc_status(tonic::Code::PermissionDenied);
		}
		drop(DropOnLog::from(request));
		let _ = tracer.provider.force_flush();
		exporter
			.finished_spans()
			.into_iter()
			.find(|span| span.name.as_ref() == OutboundCallSubtype::ExtAuthz.as_str())
			.expect("outbound span should be exported")
			.attributes
	}

	#[test]
	fn outbound_span_attribute_names() {
		let legacy = [
			("http.method", opentelemetry::Value::from("POST")),
			("http.host", "authz.example.com".into()),
			("http.path", "/check?debug=1".into()),
			("mcp.target", "everything".into()),
			("http.status", 200_i64.into()),
			("grpc.status", 7_i64.into()),
		];
		let latest = [
			("http.request.method", opentelemetry::Value::from("POST")),
			("server.address", "authz.example.com".into()),
			("url.path", "/check".into()),
			("url.query", "debug=1".into()),
			("agw.mcp.target", "everything".into()),
			("http.response.status_code", 200_i64.into()),
			("rpc.status_code", "PERMISSION_DENIED".into()),
			("rpc.system.name", "grpc".into()),
		];
		let has = |attributes: &[KeyValue], expected: &[(&str, opentelemetry::Value)]| {
			expected
				.iter()
				.all(|(key, value)| span_value(attributes, key) == Some(value))
		};
		let absent = |attributes: &[KeyValue], keys: &[(&str, opentelemetry::Value)]| {
			keys
				.iter()
				.all(|(key, _)| span_value(attributes, key).is_none())
		};

		let attributes = export_outbound_span(semconv::OtelAttributeNames::Legacy);
		assert!(
			has(&attributes, &legacy) && absent(&attributes, &latest),
			"{attributes:?}"
		);
		let attributes = export_outbound_span(semconv::OtelAttributeNames::Duplicate);
		assert!(
			has(&attributes, &legacy) && has(&attributes, &latest),
			"{attributes:?}"
		);
		let attributes = export_outbound_span(semconv::OtelAttributeNames::Latest);
		assert!(
			has(&attributes, &latest) && absent(&attributes, &legacy),
			"{attributes:?}"
		);
	}

	fn usage_and_a2a_request(log: &mut RequestLog) {
		let request = llm::LLMRequest {
			request_model: strng::literal!("gpt"),
			provider: strng::literal!("openai"),
			..Default::default()
		};
		let response = llm::LLMResponse {
			reasoning_tokens: Some(5),
			output_image_tokens: Some(6),
			input_audio_tokens: Some(3),
			output_audio_tokens: Some(4),
			audio_seconds: Some(1.5),
			..Default::default()
		};
		log.llm_request = Some(request.clone());
		log
			.llm_response
			.store(Some(llm::LLMInfo::new(request, response)));
		log.a2a_method = Some(strng::literal!("message/send"));
		log.a2a_response = Some(a2a::ResponseInfo {
			outcome: a2a::ResponseOutcome::Success,
			error_code: None,
			error_reason: None,
			error_message: None,
			result_kind: None,
			task_state: None,
			context_id: Some(strng::literal!("ctx-123")),
		});
	}

	const USAGE_AND_A2A_NAMES: [(&str, &str); 7] = [
		(
			"gen_ai.usage.reasoning_tokens",
			"gen_ai.usage.reasoning.output_tokens",
		),
		(
			"gen_ai.usage.output_image_tokens",
			"gen_ai.usage.image.output_tokens",
		),
		(
			"gen_ai.usage.input_audio_tokens",
			"gen_ai.usage.audio.input_tokens",
		),
		(
			"gen_ai.usage.output_audio_tokens",
			"gen_ai.usage.audio.output_tokens",
		),
		("gen_ai.usage.audio_seconds", "agw.ai.usage.audio_seconds"),
		("a2a.method", "a2a.method.name"),
		("a2a.context.id", "gen_ai.conversation.id"),
	];

	#[test]
	fn request_span_usage_and_a2a_attribute_names() {
		let legacy_values = [
			opentelemetry::Value::I64(5),
			opentelemetry::Value::I64(6),
			opentelemetry::Value::I64(3),
			opentelemetry::Value::I64(4),
			opentelemetry::Value::F64(1.5),
			opentelemetry::Value::String("message/send".into()),
			opentelemetry::Value::String("ctx-123".into()),
		];
		let latest_value = |i: usize| match i {
			5 => opentelemetry::Value::String("SendMessage".into()),
			_ => legacy_values[i].clone(),
		};
		for (names, legacy, latest) in [
			(semconv::OtelAttributeNames::Legacy, true, false),
			(semconv::OtelAttributeNames::Duplicate, true, true),
			(semconv::OtelAttributeNames::Latest, false, true),
		] {
			let attributes = export_request_span(names, LoggingFields::default(), usage_and_a2a_request);
			for (i, (legacy_name, latest_name)) in USAGE_AND_A2A_NAMES.into_iter().enumerate() {
				assert_eq!(
					span_value(&attributes, legacy_name),
					legacy.then_some(&legacy_values[i]),
					"{legacy_name} {names:?}"
				);
				assert_eq!(
					span_value(&attributes, latest_name).cloned(),
					latest.then(|| latest_value(i)),
					"{latest_name} {names:?}"
				);
			}
		}
	}

	#[test]
	fn field_rules_match_legacy_and_latest_names() {
		let pairs = [("jwt.sub", "agw.jwt.sub")]
			.into_iter()
			.chain(USAGE_AND_A2A_NAMES);
		for (legacy, latest) in pairs {
			for rule in [legacy, latest] {
				let fields = LoggingFields {
					remove: Arc::new(FzHashSet::new(vec![rule.to_string()])),
					add: Default::default(),
				};
				for names in [
					semconv::OtelAttributeNames::Legacy,
					semconv::OtelAttributeNames::Duplicate,
					semconv::OtelAttributeNames::Latest,
				] {
					let attributes = export_request_span(names, fields.clone(), |log| {
						renamed_request(log);
						usage_and_a2a_request(log);
					});
					assert_eq!(span_value(&attributes, legacy), None, "{rule} {names:?}");
					assert_eq!(span_value(&attributes, latest), None, "{rule} {names:?}");
				}
			}
		}
	}

	#[test]
	fn sni_rule_applies_to_renamed_sni() {
		let fields = LoggingFields {
			remove: Arc::new(FzHashSet::new(vec!["tls.sni".to_string()])),
			add: Default::default(),
		};
		for names in [
			semconv::OtelAttributeNames::Legacy,
			semconv::OtelAttributeNames::Duplicate,
			semconv::OtelAttributeNames::Latest,
		] {
			let attributes = export_request_span(names, fields.clone(), renamed_request);
			assert_eq!(span_value(&attributes, "tls.sni"), None, "{names:?}");
			assert_eq!(span_value(&attributes, "server.address"), None, "{names:?}");

			let attributes = export_request_span(names, fields.clone(), |log| {
				renamed_request(log);
				log.host = Some("api.example.com".into());
			});
			assert_eq!(
				span_value(&attributes, "server.address"),
				Some(&opentelemetry::Value::String("api.example.com".into())),
				"{names:?}"
			);
		}
	}

	#[test]
	fn field_overrides_use_selected_attribute_names() {
		let fields = LoggingFields {
			remove: Default::default(),
			add: Arc::new(OrderedStringMap::from_iter([(
				"route",
				Arc::new(cel::Expression::new_strict("'override'").unwrap()),
			)])),
		};
		let overridden = Some(opentelemetry::Value::String("override".into()));
		for (names, route, agw_route) in [
			(semconv::OtelAttributeNames::Legacy, true, false),
			(semconv::OtelAttributeNames::Duplicate, true, true),
			(semconv::OtelAttributeNames::Latest, false, true),
		] {
			let attributes = export_request_span(names, fields.clone(), |_| {});
			assert_eq!(
				span_value(&attributes, "route").cloned(),
				route.then(|| overridden.clone()).flatten(),
				"{names:?}"
			);
			assert_eq!(
				span_value(&attributes, "agw.route").cloned(),
				agw_route.then(|| overridden.clone()).flatten(),
				"{names:?}"
			);
		}
	}

	const ALL_NAMES: [semconv::OtelAttributeNames; 3] = [
		semconv::OtelAttributeNames::Legacy,
		semconv::OtelAttributeNames::Duplicate,
		semconv::OtelAttributeNames::Latest,
	];

	fn assert_protocol_error(
		setup: impl Fn(&mut RequestLog),
		status: opentelemetry::trace::Status,
		error_type: &str,
		legacy: &[(&str, opentelemetry::Value)],
		latest: &[(&str, opentelemetry::Value)],
	) {
		for names in ALL_NAMES {
			let span = export_request_span_data(names, LoggingFields::default(), &setup);
			assert_eq!(span.status, status, "{names:?}");
			assert_eq!(
				span_value(&span.attributes, "error.type"),
				Some(&opentelemetry::Value::String(error_type.to_string().into())),
				"{names:?}"
			);
			let (has_legacy, has_latest) = match names {
				semconv::OtelAttributeNames::Legacy => (true, false),
				semconv::OtelAttributeNames::Duplicate => (true, true),
				semconv::OtelAttributeNames::Latest => (false, true),
			};
			for (key, value) in legacy {
				assert_eq!(
					span_value(&span.attributes, key),
					has_legacy.then_some(value),
					"{key} {names:?}"
				);
			}
			for (key, value) in latest {
				assert_eq!(
					span_value(&span.attributes, key),
					has_latest.then_some(value),
					"{key} {names:?}"
				);
			}
		}
	}

	fn grpc_error_request(log: &mut RequestLog) {
		log.status = Some(http::StatusCode::OK);
		log.grpc_status.store(Some(tonic::Code::Unavailable as u8));
	}

	fn mcp_error_request(log: &mut RequestLog) {
		log.status = Some(http::StatusCode::OK);
		log.backend_protocol = Some(cel::BackendProtocol::mcp);
		let mut mcp = MCPInfo {
			method_name: Some("tools/call".into()),
			..Default::default()
		};
		mcp.capture_error(&rmcp::ErrorData::internal_error("tool failed", None));
		log.mcp_status.store(Some(mcp));
	}

	fn a2a_error_request(log: &mut RequestLog) {
		log.status = Some(http::StatusCode::OK);
		log.backend_protocol = Some(cel::BackendProtocol::a2a);
		log.a2a_method = Some(strng::literal!("tasks/get"));
		log.a2a_response = Some(a2a::ResponseInfo {
			outcome: a2a::ResponseOutcome::Error,
			error_code: Some(-32001),
			error_reason: Some(strng::literal!("TASK_NOT_FOUND")),
			error_message: Some("Task not found".to_string()),
			result_kind: None,
			task_state: None,
			context_id: None,
		});
	}

	#[test]
	fn grpc_error_sets_span_status_in_every_mode() {
		use opentelemetry::Value;
		assert_protocol_error(
			grpc_error_request,
			opentelemetry::trace::Status::error(""),
			"UNAVAILABLE",
			&[("grpc.status", Value::I64(14))],
			&[
				("rpc.status_code", Value::String("UNAVAILABLE".into())),
				("rpc.system.name", Value::String("grpc".into())),
			],
		);
	}

	#[test]
	fn mcp_error_sets_span_status_in_every_mode() {
		use opentelemetry::Value;
		assert_protocol_error(
			mcp_error_request,
			opentelemetry::trace::Status::error("tool failed"),
			"-32603",
			&[
				("mcp.error.code", Value::I64(-32603)),
				("mcp.error.message", Value::String("tool failed".into())),
			],
			&[
				("rpc.status_code", Value::String("-32603".into())),
				("agw.mcp.error.message", Value::String("tool failed".into())),
			],
		);
		for names in ALL_NAMES {
			let attributes = export_request_span(names, LoggingFields::default(), mcp_error_request);
			for absent in ["agw.mcp.error.code", "rpc.system.name"] {
				assert_eq!(span_value(&attributes, absent), None, "{absent} {names:?}");
			}
		}
	}

	#[test]
	fn mcp_error_rules_apply_to_status() {
		for (rule, description) in [
			("mcp.error.message", ""),
			("agw.mcp.error.message", ""),
			("mcp.error.code", "tool failed"),
			("rpc.status_code", "tool failed"),
		] {
			let fields = LoggingFields {
				remove: Arc::new(FzHashSet::new(vec![rule.to_string()])),
				add: Default::default(),
			};
			for names in ALL_NAMES {
				let span = export_request_span_data(names, fields.clone(), mcp_error_request);
				assert_eq!(
					span.status,
					opentelemetry::trace::Status::error(description),
					"{rule} {names:?}"
				);
				if rule.ends_with("code") {
					for key in ["mcp.error.code", "rpc.status_code"] {
						assert_eq!(
							span_value(&span.attributes, key),
							None,
							"{rule} {key} {names:?}"
						);
					}
				}
			}
		}
	}

	#[test]
	fn a2a_error_sets_span_status_in_every_mode() {
		use opentelemetry::Value;
		assert_protocol_error(
			a2a_error_request,
			opentelemetry::trace::Status::error("Task not found"),
			"TASK_NOT_FOUND",
			&[
				("a2a.response.error_code", Value::I64(-32001)),
				("a2a.response.outcome", Value::String("error".into())),
			],
			&[
				("agw.a2a.response.error_code", Value::I64(-32001)),
				("agw.a2a.response.outcome", Value::String("error".into())),
			],
		);
	}

	#[test]
	fn otel_log_attributes_render_mcp_status_code_as_text() {
		let code = Some(ValueBag::from(-32603_i64));
		for (names, expected) in [
			(
				semconv::OtelAttributeNames::Legacy,
				vec![("mcp.error.code", Some(-32603), None)],
			),
			(
				semconv::OtelAttributeNames::Duplicate,
				vec![
					("mcp.error.code", Some(-32603), None),
					("rpc.status_code", None, Some("-32603")),
				],
			),
			(
				semconv::OtelAttributeNames::Latest,
				vec![("rpc.status_code", None, Some("-32603"))],
			),
		] {
			let mut kv = vec![("mcp.error.code", code.clone())];
			rename_otel_log_attributes(names, Duration::ZERO, Some("-32603"), &mut kv);
			let actual = kv
				.iter()
				.map(|(key, value)| {
					let value = value.as_ref().unwrap();
					(*key, value.to_i64(), value.to_borrowed_str())
				})
				.collect::<Vec<_>>();
			assert_eq!(actual, expected, "{names:?}");
		}
	}

	#[test]
	fn otlp_log_record_reads_trace_context() {
		let trace_id = "0af7651916cd43dd8448eb211c80319c";
		let span_id = "b7ad6b7169203331";
		let kv = [
			("agw.trace.id", Some(ValueBag::from(trace_id))),
			("agw.span.id", Some(ValueBag::from(span_id))),
			("agw.duration", Some(ValueBag::from("3ms"))),
		];
		let record = otlp_log_record("info", &kv);
		assert_eq!(
			record.trace_id,
			u128::from_str_radix(trace_id, 16).unwrap().to_be_bytes()
		);
		assert_eq!(
			record.span_id,
			u64::from_str_radix(span_id, 16).unwrap().to_be_bytes()
		);
		let keys = record
			.attributes
			.iter()
			.map(|kv| kv.key.as_str())
			.collect::<Vec<_>>();
		assert_eq!(keys, ["agw.trace.id", "agw.span.id", "agw.duration"]);
	}
}
