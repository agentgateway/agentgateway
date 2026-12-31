use std::borrow::Cow;
use std::fmt::Debug;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::env::ENV;
use agent_core::strng::Strng;
use bytes::Bytes;
use cel::common::ast::OptimizedExpr;
use cel::context::VariableResolver;
use cel::objects::{BytesValue, ListValue, MapValue, StringValue};
use cel::types::dynamic::{DynamicType, DynamicValue};
use cel::{ExecutionError, FunctionContext, Value};
use chrono::{DateTime, FixedOffset};
use http::{Extensions, HeaderMap, Method, Uri, Version};
use once_cell::sync::Lazy;
use prometheus_client::encoding::EncodeLabelValue;
#[cfg(feature = "schema")]
pub use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use tracing::event;

use crate::cel::{Error, Expression, context, query};
use crate::http::ext_authz::ExtAuthzDynamicMetadata;
use crate::http::ext_proc::ExtProcDynamicMetadata;
use crate::http::transformation_cel::TransformationMetadata;
use crate::http::{Body, BodyInspection, RecordedBodyHandle, apikey, basicauth, jwt};
use crate::llm::{LLMInfo, LLMRequest};
use crate::mcp::guardrails::McpGuardrailsDynamicMetadata;
use crate::mcp::{MCPInfo, MCPTool, MCPView};
use crate::proxy::dtrace;
use crate::serdes::schema;
use crate::telemetry::metrics::GuardrailAction;
use crate::transport::tls::TlsInfo;
use crate::types::agent::Target;
use crate::{apply, llm};

#[derive(Debug, Default, cel::DynamicType)]
#[dynamic(rename_all = "camelCase")]
pub struct Executor<'a> {
	pub request: Option<RequestRef<'a>>,

	pub response: Option<ResponseRef<'a>>,

	pub proxy: ExtensionOrDirect<'a, ProxyContext>,

	pub env: &'a EnvContext,

	pub source: ExtensionOrDirect<'a, SourceContext>,

	pub destination: ExtensionOrDirect<'a, DestinationContext>,

	pub jwt: ExtensionOrDirect<'a, jwt::Claims>,

	#[dynamic(rename = "apiKey")]
	pub api_key: ExtensionOrDirect<'a, apikey::Claims>,

	#[dynamic(rename = "basicAuth")]
	pub basic_auth: ExtensionOrDirect<'a, basicauth::Claims>,

	pub llm: LLMView<'a>,

	#[dynamic(rename = "llmRequest")]
	pub llm_request: Option<&'a serde_json::Value>,

	/// Response from a virtual model callout, with `headers` and the decoded JSON `body`.
	pub callout: Option<&'a serde_json::Value>,

	pub mcp: Option<MCPView<'a>>,

	pub backend: ExtensionOrDirect<'a, BackendContext>,

	pub extauthz: ExtensionOrDirect<'a, ExtAuthzDynamicMetadata>,

	pub extproc: ExtensionOrDirect<'a, ExtProcDynamicMetadata>,

	#[dynamic(rename = "mcpGuardrails")]
	pub mcp_guardrails: ExtensionOrDirect<'a, McpGuardrailsDynamicMetadata>,

	pub guardrails: Option<&'a Vec<GuardrailInfo>>,

	pub upstream_calls: Option<&'a Vec<crate::telemetry::upstream::UpstreamCall>>,

	pub metadata: ExtensionOrDirect<'a, TransformationMetadata>,
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
#[dynamic(rename_all = "camelCase")]
pub struct ErrorContext {
	/// Broad classification of the failure, such as `UpstreamFailure` or `Timeout`.
	pub reason: String,
	/// Human-readable failure detail. Exact message is subject to change.
	pub message: String,
}

#[apply(schema!)]
#[derive(Default, cel::DynamicType)]
#[dynamic(rename_all = "camelCase")]
pub struct ProxyContext {
	/// The final gateway error when the response was synthesized from a failed request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<ErrorContext>,
	/// The bind that accepted the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub bind: Option<Strng>,
	/// The selected Gateway.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub gateway: Option<ProxyGatewayContext>,
	/// The selected listener.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub listener: Option<ProxyListenerContext>,
	/// The selected route.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub route: Option<ProxyRouteContext>,
	/// Time spent processing the request before sending the primary outbound call.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub request_processing_duration: Option<CelDuration>,
	/// Time spent waiting for the primary outbound call.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub upstream_duration: Option<CelDuration>,
	/// Time spent processing the primary outbound response before sending the downstream response.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub response_processing_duration: Option<CelDuration>,
}

impl ProxyContext {
	pub fn mutate<B>(req: &mut ::http::Request<B>, f: impl FnOnce(&mut Self)) {
		if req.extensions().get::<Self>().is_none() {
			req.extensions_mut().insert(Self::default());
		}
		f(req
			.extensions_mut()
			.get_mut::<Self>()
			.expect("proxy context must be present"));
	}

	pub fn from_std_durations(
		request_processing_duration: Option<std::time::Duration>,
		upstream_duration: Option<std::time::Duration>,
		response_processing_duration: Option<std::time::Duration>,
	) -> Self {
		Self {
			error: None,
			bind: None,
			gateway: None,
			listener: None,
			route: None,
			request_processing_duration: request_processing_duration.and_then(CelDuration::from_std),
			upstream_duration: upstream_duration.and_then(CelDuration::from_std),
			response_processing_duration: response_processing_duration.and_then(CelDuration::from_std),
		}
	}
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct ProxyGatewayContext {
	/// The namespace of the selected Gateway.
	#[serde(default)]
	pub namespace: Strng,
	/// The name of the selected Gateway.
	#[serde(default)]
	pub name: Strng,
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct ProxyListenerContext {
	/// The name of the selected listener.
	#[serde(default)]
	pub name: Strng,
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct ProxyRouteContext {
	/// The namespace of the selected route.
	#[serde(default)]
	pub namespace: Strng,
	/// The name of the selected route.
	#[serde(default)]
	pub name: Strng,
	/// The kind of the selected route.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub kind: Option<Strng>,
	/// The selected route rule name, when available.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub rule: Option<Strng>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CelDuration(pub chrono::Duration);

impl CelDuration {
	pub fn from_std(duration: std::time::Duration) -> Option<Self> {
		chrono::Duration::from_std(duration).ok().map(Into::into)
	}
}

impl From<chrono::Duration> for CelDuration {
	fn from(duration: chrono::Duration) -> Self {
		Self(duration)
	}
}

impl From<CelDuration> for chrono::Duration {
	fn from(duration: CelDuration) -> Self {
		duration.0
	}
}

impl Serialize for CelDuration {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		let duration = ::cel::format_duration(&self.0).ok_or_else(|| {
			serde::ser::Error::custom(format!("duration too large to serialize: {:?}", self.0))
		})?;
		duration.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for CelDuration {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let duration = String::deserialize(deserializer)?;
		let (remaining, duration) = ::cel::parse_duration(&duration)
			.map_err(|err| serde::de::Error::custom(format!("invalid duration: {err:?}")))?;
		if !remaining.is_empty() {
			return Err(serde::de::Error::custom(format!(
				"invalid duration: trailing input {remaining:?}"
			)));
		}
		Ok(Self(duration))
	}
}

impl DynamicType for CelDuration {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> Value<'_> {
		Value::Duration(self.0)
	}
}

fn is_extension_or_direct_none<T: Send + Sync + 'static>(e: &ExtensionOrDirect<T>) -> bool {
	e.deref().is_none()
}

fn is_body_view_none(e: &BodyView) -> bool {
	e.is_none()
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct EnvContext {
	/// The name of the pod (when running on Kubernetes)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pod_name: Option<String>,
	/// The namespace of the pod (when running on Kubernetes)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub namespace: Option<String>,
	/// The Gateway we are running as (when running on Kubernetes)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub gateway: Option<String>,
}

impl Default for EnvContext {
	fn default() -> Self {
		Self {
			pod_name: (!ENV.pod_name.is_empty()).then(|| ENV.pod_name.clone()),
			namespace: (!ENV.pod_namespace.is_empty()).then(|| ENV.pod_namespace.clone()),
			gateway: (!ENV.gateway.is_empty()).then(|| ENV.gateway.clone()),
		}
	}
}

impl Default for &EnvContext {
	fn default() -> Self {
		static CONTEXT: Lazy<EnvContext> = Lazy::new(EnvContext::default);
		&CONTEXT
	}
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct SourceContext {
	#[serde(default = "dummy_address")]
	/// The IP address of the downstream connection.
	pub address: IpAddr,
	#[serde(default)]
	/// The port of the downstream connection.
	pub port: u16,
	#[serde(default = "dummy_address", rename = "rawAddress")]
	#[dynamic(rename = "rawAddress")]
	/// The original TCP peer IP address of the downstream connection.
	/// This can differ from the `address` when using tunneling protocols like PROXY.
	pub raw_address: IpAddr,
	#[serde(default, rename = "rawPort")]
	#[dynamic(rename = "rawPort")]
	/// The original TCP peer port of the downstream connection.
	/// This can differ from the `port` when using tunneling protocols like PROXY.
	pub raw_port: u16,
	/// The (Istio SPIFFE) identity of the downstream connection, if available.
	#[serde(flatten, default, deserialize_with = "none_if_empty")]
	#[dynamic(flatten)]
	pub tls_info: Option<crate::transport::tls::TlsInfo>,
	/// The TLS handshake of the downstream connection, when agentgateway terminated TLS on it:
	/// the server name (SNI), cipher suites, and key exchange groups the client offered, and the
	/// version, cipher suite, and key exchange group that were negotiated. Absent on a plaintext
	/// connection and on TLS passed through to the backend.
	#[serde(default, rename = "tls", skip_serializing_if = "Option::is_none")]
	#[dynamic(rename = "tls")]
	pub tls_handshake: Option<Arc<crate::transport::tls::TlsHandshakeInfo>>,
	/// The workload context of the downstream connection, resolved from the
	/// workload discovery store by source IP. Available when the source pod is
	/// known to the controller's workload discovery store.
	///
	/// Fields are nested under `unverified` to signal that they are derived
	/// from the source IP (not cryptographically authenticated). Policy
	/// authors should prefer `source.identity.*` for trust-sensitive checks.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub unverified_workload: Option<WorkloadContext>,
	/// HTTP CONNECT request headers, when this stream originated from a CONNECT
	/// tunnel. Empty otherwise. Exposed in CEL as `source.connectHeaders`, which
	/// supports the same accessors as `request.headers` (indexing, `join()`,
	/// `split()`, etc.).
	///
	/// CONNECT headers are client-supplied and unauthenticated at the transport
	/// layer, so trust decisions should validate the values (e.g. signature or
	/// issuer checks) rather than trusting header presence alone.
	#[serde(
		default,
		with = "http_serde::header_map",
		skip_serializing_if = "http::HeaderMap::is_empty"
	)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	#[dynamic(rename = "connectHeaders", with_value = "connect_headers_to_value")]
	pub connect_headers: http::HeaderMap,
	/// HTTP CONNECT target authority (`host:port`), when this stream originated from a CONNECT
	/// tunnel. Absent otherwise. Prefer this over `source.connectHeaders["host"]` because HTTP/2
	/// CONNECT requests carry the target in `:authority` without a `Host` header.
	///
	/// Like `source.connectHeaders`, this value is client-requested at the CONNECT layer rather
	/// than an authenticated upstream identity.
	#[serde(
		default,
		rename = "connectAuthority",
		skip_serializing_if = "Option::is_none"
	)]
	#[dynamic(rename = "connectAuthority")]
	pub connect_authority: Option<Strng>,
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct DestinationContext {
	#[serde(default = "dummy_address")]
	/// The IP address of the downstream request destination at agentgateway.
	pub address: IpAddr,
	#[serde(default)]
	/// The port of the downstream request destination at agentgateway.
	pub port: u16,
	/// The requested destination hostname, when known. For TLS connections this is the sniffed SNI.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub hostname: Option<Strng>,
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
/// Workload context wrapper. All fields live under `unverified` to make it
/// clear that the data is resolved by IP, not cryptographically verified.
pub struct WorkloadContext {
	/// The pod name of the source workload.
	#[serde(default)]
	pub name: Strng,
	/// The namespace of the source workload.
	#[serde(default)]
	pub namespace: Strng,
	/// The service account of the source workload.
	#[serde(default)]
	pub service_account: Strng,
}

impl SourceContext {
	pub fn from_tcp_connection(
		tcp: &crate::transport::stream::TCPConnectionInfo,
		tls_info: Option<crate::transport::tls::TlsInfo>,
		unverified_workload: Option<WorkloadContext>,
	) -> Self {
		let raw_peer_addr = tcp.raw_peer_addr.unwrap_or(tcp.peer_addr);
		Self {
			address: tcp.peer_addr.ip(),
			port: tcp.peer_addr.port(),
			raw_address: raw_peer_addr.ip(),
			raw_port: raw_peer_addr.port(),
			tls_info,
			tls_handshake: None,
			unverified_workload,
			connect_headers: http::HeaderMap::new(),
			connect_authority: None,
		}
	}
}

impl DestinationContext {
	pub fn from_tcp_connection(tcp: &crate::transport::stream::TCPConnectionInfo) -> Self {
		Self {
			address: tcp.local_addr.ip(),
			port: tcp.local_addr.port(),
			hostname: None,
		}
	}
}

impl WorkloadContext {
	/// Resolve the source workload from the discovery store by IP address.
	pub fn from_stores(
		stores: &crate::Stores,
		network: &Strng,
		addr: IpAddr,
	) -> Option<WorkloadContext> {
		let discovery = stores.read_discovery();
		discovery
			.workloads
			.find_address(&crate::types::discovery::NetworkAddress {
				network: network.clone(),
				address: addr,
			})
			.map(|w| WorkloadContext {
				name: w.name.clone(),
				namespace: w.namespace.clone(),
				service_account: w.service_account.clone(),
			})
	}
}
fn none_if_empty<'de, D>(deserializer: D) -> Result<Option<TlsInfo>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	let tls = TlsInfo::deserialize(deserializer)?;
	Ok(if tls == TlsInfo::default() {
		None
	} else {
		Some(tls)
	})
}

fn dummy_address() -> IpAddr {
	IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct BackendContext {
	/// The name of the backend being used. For example, `my-service` or `service/my-namespace/my-service:8080`.
	#[serde(default)]
	pub name: Strng,
	/// The resolved target for directly addressed backends, including the port for network endpoints.
	/// Absent for Service backends, whose workload endpoints are selected separately.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub endpoint: Option<Target>,
	/// The type of backend.
	#[serde(rename = "type")]
	#[serde(default)]
	pub backend_type: BackendType,
	/// The protocol of backend.
	#[serde(default)]
	pub protocol: BackendProtocol,
}

#[derive(
	Default, Copy, PartialEq, Eq, Hash, Debug, Clone, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[derive(cel::DynamicType)]
pub enum BackendType {
	#[dynamic(rename = "ai")]
	AI,
	#[dynamic(rename = "mcp")]
	MCP,
	#[dynamic(rename = "static")]
	Static,
	#[dynamic(rename = "dynamic")]
	Dynamic,
	#[dynamic(rename = "service")]
	Service,
	#[dynamic(rename = "unknown")]
	#[default]
	Unknown,
}

#[derive(
	Default,
	Copy,
	PartialEq,
	Eq,
	Hash,
	EncodeLabelValue,
	Debug,
	Clone,
	serde::Serialize,
	serde::Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[allow(non_camel_case_types)]
#[derive(cel::DynamicType)]
pub enum BackendProtocol {
	#[default]
	http,
	tcp,
	udp,
	a2a,
	mcp,
	llm,
}

struct ExecutorResolver<'a> {
	executor: &'a Executor<'a>,
}

static DUMP: Lazy<Expression> =
	Lazy::new(|| Expression::new_strict("variables()").expect("failed to compile"));

impl ExecutorResolver<'_> {
	pub fn slow_debug(&self) -> serde_json::Value {
		let expr = &DUMP;
		let cel_value = Value::resolve(expr.ast(), context(), self).unwrap_or(Value::Null);
		let mut v = cel_value.json().unwrap_or(serde_json::Value::Null);
		// Filter nulls which are just noisy
		if let serde_json::Value::Object(obj) = &mut v {
			obj.retain(|_k, v| v != &serde_json::Value::Null)
		}
		v
	}
}

impl<'a> VariableResolver<'a> for ExecutorResolver<'a> {
	fn resolve(&self, variable: &str) -> Option<Value<'a>> {
		self.executor.field(variable)
	}
	fn variables(&self) -> Option<Value<'a>> {
		match self.executor.materialize() {
			Value::Map(map) => {
				let variables = map
					.iter()
					.filter(|(_, value)| !matches!(value, Value::Null))
					.map(|(key, value)| (key, value.clone()))
					.collect();
				Some(Value::Map(MapValue::Borrow(variables)))
			},
			_ => None,
		}
	}
	// Skips the intermediate Value for the variable, for the ones most expressions read. A variable
	// that is not set has no members.
	fn resolve_member(&self, expr: &str, member: &str) -> Option<Option<Value<'a>>> {
		let e = self.executor;
		Some(match expr {
			"request" => e.request.field(member),
			"response" => e.response.field(member),
			"jwt" => e.jwt.field(member),
			"apiKey" => e.api_key.field(member),
			"basicAuth" => e.basic_auth.field(member),
			"source" => e.source.field(member),
			"backend" => e.backend.field(member),
			"llm" => e.llm.field(member),
			"llmRequest" => e.llm_request.field(member),
			"mcp" => e.mcp.field(member),
			_ => return None,
		})
	}
	fn resolve_direct(&self, field: &OptimizedExpr) -> Option<Option<Value<'a>>> {
		match field {
			// To avoid a conversion from a string key into a HeaderName, we have a hot path
			OptimizedExpr::HeaderLookup {
				request, header, ..
			} if *request => {
				let Some(r) = self.executor.request.as_ref() else {
					return Some(None);
				};
				let mut values = r.headers.as_ref().get_all(header).iter();
				let first = values.next();
				// Repeated headers are returned as a list; defer to the generic path for those.
				if values.next().is_some() {
					return None;
				}
				Some(first.map(|h| Headers::cow_to_value(r.headers.text(h))))
			},
			_ => None,
		}
	}
}

impl<'a> Executor<'a> {
	fn set_request(&mut self, req: &'a crate::http::Request) {
		self.request = Some(req.into());
		self.llm_request = req
			.body()
			.extension::<crate::json::ParsedJson>()
			.map(|body| &body.0);
		self.set_request_extensions(req.extensions());
	}
	fn set_request_extensions(&mut self, ext: &'a Extensions) {
		self.api_key = ExtensionOrDirect::Extension(ext);
		self.jwt = ExtensionOrDirect::Extension(ext);
		self.llm = LLMView::new(ext.get::<LLMContext>(), ext.get::<RequestModel>());
		self.mcp = ext.get::<MCPInfo>().map(MCPView::new);
		self.basic_auth = ExtensionOrDirect::Extension(ext);
		self.extauthz = ExtensionOrDirect::Extension(ext);
		self.extproc = ExtensionOrDirect::Extension(ext);
		self.mcp_guardrails = ExtensionOrDirect::Extension(ext);
		self.metadata = ExtensionOrDirect::Extension(ext);
		self.backend = ExtensionOrDirect::Extension(ext);
		self.proxy = ExtensionOrDirect::Extension(ext);
		self.source = ExtensionOrDirect::Extension(ext);
		self.destination = ExtensionOrDirect::Extension(ext);
	}
	fn set_request_snapshot(&mut self, req: &'a RequestSnapshot) {
		self.request = Some(req.into());
		self.api_key = ExtensionOrDirect::Direct(req.api_key.as_ref());
		self.jwt = ExtensionOrDirect::Direct(req.jwt.as_ref());
		self.llm = LLMView::new(req.llm.as_ref(), req.request_model.as_ref());
		self.basic_auth = ExtensionOrDirect::Direct(req.basic_auth.as_ref());
		self.extauthz = ExtensionOrDirect::Direct(req.extauthz.as_ref());
		self.extproc = ExtensionOrDirect::Direct(req.extproc.as_ref());
		self.mcp_guardrails = ExtensionOrDirect::Direct(req.mcp_guardrails.as_ref());
		self.metadata = ExtensionOrDirect::Direct(req.metadata.as_ref());
		self.backend = ExtensionOrDirect::Direct(req.backend.as_ref());
		self.proxy = ExtensionOrDirect::Direct(req.proxy.as_ref());
		self.source = ExtensionOrDirect::Direct(req.source.as_ref());
		self.destination = ExtensionOrDirect::Direct(req.destination.as_ref());
	}
	fn set_response(&mut self, resp: &'a crate::http::Response) {
		self.response = Some(resp.into());
		self.proxy = ExtensionOrDirect::Extension(resp.extensions());
		if let Some(llm) = resp.extensions().get::<LLMContext>() {
			self.llm = LLMView::Context(llm);
		}
		if let Some(extproc) = resp.extensions().get::<ExtProcDynamicMetadata>() {
			self.extproc = ExtensionOrDirect::Direct(Some(extproc));
		}
		if let Some(metadata) = resp.extensions().get::<TransformationMetadata>() {
			self.metadata = ExtensionOrDirect::Direct(Some(metadata));
		}
	}
	fn set_response_snapshot(&mut self, resp: &'a ResponseSnapshot) {
		self.response = Some(resp.into());
		self.proxy = ExtensionOrDirect::Direct(resp.proxy.as_ref());
		if let Some(metadata) = resp.metadata.as_ref() {
			self.metadata = ExtensionOrDirect::Direct(Some(metadata));
		}
	}
	pub fn new_empty() -> Self {
		Default::default()
	}
	pub fn new_mcp(req: Option<&'a RequestSnapshot>, mcp: &'a MCPInfo) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
		}
		this.mcp = Some(MCPView::new(mcp));
		this
	}
	pub fn new_buffered_request(req: &'a ::http::Request<Option<Bytes>>) -> Self {
		let mut this = Self::new_empty();
		this.request = Some(req.into());
		this.set_request_extensions(req.extensions());
		this
	}
	pub fn new_llm(req: Option<&'a RequestSnapshot>, llm_body: &'a serde_json::Value) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
		}
		this.llm_request = Some(llm_body);
		this
	}
	pub fn new_logger(
		req: Option<&'a RequestSnapshot>,
		resp: Option<&'a ResponseSnapshot>,
		llm: Option<&'a LLMContext>,
		mcp: Option<&'a MCPInfo>,
		guardrails: Option<&'a Vec<GuardrailInfo>>,
		end_time: Option<&'a RequestTime>,
		proxy: Option<&'a ProxyContext>,
	) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
			let request = this.request.as_mut().unwrap();
			request.body.recorded = req.recorded_body.as_ref();
			request.body_prefix = BodyPrefix(request.body.clone());
		}
		if let Some(resp) = resp {
			this.set_response_snapshot(resp);
			let response = this.response.as_mut().unwrap();
			response.body.recorded = resp.recorded_body.as_ref();
			response.body_prefix = BodyPrefix(response.body.clone());
		}
		this.llm = llm.into();
		this.mcp = mcp.map(MCPView::new);
		this.guardrails = guardrails;
		if let Some(proxy) = proxy {
			this.proxy = ExtensionOrDirect::Direct(Some(proxy));
		}
		if let Some(f) = this.request.as_mut() {
			f.end_time = end_time;
		}
		this
	}
	pub fn new_llm_rate_limit_streaming(
		req: Option<&'a RequestSnapshot>,
		llm: &'a LLMContext,
	) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
		}
		this.llm = LLMView::Context(llm);
		this
	}
	pub fn new_tcp_logger(
		source_context: Option<&'a SourceContext>,
		end_time: &'a RequestTime,
	) -> Self {
		let mut this = Self::new_empty();
		// For TCP connections, set the source context directly
		this.source = ExtensionOrDirect::Direct(source_context);
		if let Some(f) = this.request.as_mut() {
			f.end_time = Some(end_time);
		}
		this
	}
	pub fn new_tcp(
		source_context: Option<&'a SourceContext>,
		destination_context: &'a DestinationContext,
	) -> Self {
		let mut this = Self::new_empty();
		this.source = ExtensionOrDirect::Direct(source_context);
		this.destination = ExtensionOrDirect::Direct(Some(destination_context));
		this
	}
	pub fn new_source(source_context: &'a SourceContext) -> Self {
		let mut this = Self::new_empty();
		this.source = ExtensionOrDirect::Direct(Some(source_context));
		this
	}
	pub fn new_request(req: &'a crate::http::Request) -> Self {
		let mut this = Self::new_empty();
		this.set_request(req);
		this
	}
	pub fn new_request_and_response(
		req: &'a crate::http::Request,
		resp: &'a crate::http::Response,
	) -> Self {
		let mut this = Self::new_empty();
		this.set_request(req);
		this.set_response(resp);
		this
	}
	pub fn new_request_snapshot(req: Option<&'a RequestSnapshot>) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
		}
		this
	}
	pub fn new_response(
		req: Option<&'a RequestSnapshot>,
		response: &'a crate::http::Response,
	) -> Self {
		let mut this = Self::new_empty();
		if let Some(req) = req {
			this.set_request_snapshot(req);
		}
		this.set_response(response);
		this
	}
	pub fn debug_snapshot(&'a self) -> serde_json::Value {
		let resolver = ExecutorResolver { executor: self };
		resolver.slow_debug()
	}

	pub fn with_mcp_params(mut self, params: Option<&'a dyn DynamicType>) -> Self {
		if let Some(mcp) = self.mcp.as_mut() {
			mcp.params = params;
		}
		self
	}

	pub fn with_mcp_result(mut self, result: Option<&'a dyn DynamicType>) -> Self {
		if let Some(mcp) = self.mcp.as_mut() {
			mcp.result = result;
		}
		self
	}

	pub fn eval(&'a self, expr: &'a Expression) -> Result<Value<'a>, Error> {
		let resolver = ExecutorResolver { executor: self };
		let start = dtrace::timed_start();
		let res = Value::resolve(expr.ast(), context(), &resolver);
		if start.is_some() {
			dtrace::trace(|t| {
				t.cel_eval(
					start,
					Instant::now(),
					// TODO: include the source policy of the expression
					&expr.original_expression,
					resolver.slow_debug(),
					res
						.clone()
						.map(|v| v.json().unwrap_or_else(|e| json!({"error": e.to_string()})))
						.unwrap_or_else(|e| json!({"error": e.to_string()})),
				)
			});
		}
		match res {
			Ok(v) => Ok(v),
			Err(e) => {
				event!(
					target: "cel",
					tracing::Level::TRACE,
					"failed to evaluate expression: {}",
					e,
				);
				Err(e.into())
			},
		}
	}
	pub fn eval_bool(&self, expr: &Expression) -> bool {
		self
			.eval(expr)
			.map(|v| match v.as_bool() {
				Ok(b) => b,
				Err(e) => {
					event!(
						target: "cel",
						tracing::Level::TRACE,
						"failed to convert expression result to bool: {v:?}: {e}",
					);
					false
				},
			})
			.unwrap_or_default()
	}

	/// eval_rng evaluates a float (0.0-1.0) or a bool and evaluates to a bool. If a float is returned,
	/// it represents the likelihood true is returned.
	pub fn eval_rng(&self, expr: &Expression) -> bool {
		match self.eval(expr) {
			Ok(Value::Bool(b)) => b,
			Ok(Value::Float(f)) => {
				// Clamp this down to 0-1 rang; random_bool can panic
				let f = f.clamp(0.0, 1.0);
				rand::random_bool(f)
			},
			Ok(Value::Int(f)) => {
				// Clamp this down to 0-1 rang; random_bool can panic
				let f = f.clamp(0, 1);
				rand::random_bool(f as f64)
			},
			_ => false,
		}
	}
}

fn ext<T: Clone + Send + Sync + 'static>(req: &mut crate::http::Request, clear: bool) -> Option<T> {
	if clear {
		req.extensions_mut().remove()
	} else {
		req.extensions_mut().get().cloned()
	}
}

/// snapshot_request takes a request and returns a snapshot of its attributes.
/// Conditionally, EXTENSIONS ARE CLEARED. Do not use this if you still need the extensions later.
pub fn snapshot_request(req: &mut crate::http::Request, clear: bool) -> RequestSnapshot {
	RequestSnapshot {
		method: req.method().clone(),
		path: req.uri().clone(),
		host: req.uri().authority().cloned(),
		scheme: req.uri().scheme().cloned(),
		version: req.version(),
		headers: req.headers().clone(),
		body: req.body().inspection().map(BufferedBody::from),
		recorded_body: req.body().recorded().cloned(),

		jwt: ext::<jwt::Claims>(req, clear),
		api_key: ext::<apikey::Claims>(req, clear),
		basic_auth: ext::<basicauth::Claims>(req, clear),
		backend: ext::<BackendContext>(req, clear),
		proxy: ext::<ProxyContext>(req, clear),
		source: ext::<SourceContext>(req, clear),
		destination: ext::<DestinationContext>(req, clear),
		extauthz: ext::<ExtAuthzDynamicMetadata>(req, clear),
		extproc: ext::<ExtProcDynamicMetadata>(req, clear),
		mcp_guardrails: ext::<McpGuardrailsDynamicMetadata>(req, clear),
		metadata: ext::<TransformationMetadata>(req, clear),
		llm: ext::<LLMContext>(req, clear),
		request_model: ext::<RequestModel>(req, clear),
		agent: ext::<AgentContext>(req, clear),
		start_time: ext::<RequestTime>(req, clear),
	}
}

/// snapshot_response takes a response and returns a snapshot of its attributes.
/// EXTENSIONS ARE CLEARED. Do not use this if you still need the extensions later.
pub fn snapshot_response(resp: &mut crate::http::Response) -> ResponseSnapshot {
	ResponseSnapshot {
		code: resp.status(),
		grpc_status: crate::proxy::httpproxy::parse_grpc_status(resp.headers()),
		headers: resp.headers().clone(),
		body: resp.body().inspection().map(BufferedBody::from),
		recorded_body: resp.body().recorded().cloned(),
		metadata: resp.extensions_mut().remove::<TransformationMetadata>(),
		proxy: resp.extensions_mut().remove::<ProxyContext>(),
	}
}

#[derive(Debug, Clone)]
pub struct RequestSnapshot {
	pub method: http::Method,

	pub path: http::Uri,

	pub host: Option<::http::uri::Authority>,

	pub scheme: Option<::http::uri::Scheme>,

	pub version: http::Version,

	pub headers: http::HeaderMap,

	pub body: Option<BufferedBody>,
	pub recorded_body: Option<RecordedBodyHandle>,

	pub jwt: Option<jwt::Claims>,

	pub api_key: Option<apikey::Claims>,

	pub basic_auth: Option<basicauth::Claims>,

	pub backend: Option<BackendContext>,

	pub proxy: Option<ProxyContext>,

	pub source: Option<SourceContext>,

	pub destination: Option<DestinationContext>,

	pub start_time: Option<RequestTime>,

	pub extauthz: Option<ExtAuthzDynamicMetadata>,
	pub extproc: Option<ExtProcDynamicMetadata>,
	pub mcp_guardrails: Option<McpGuardrailsDynamicMetadata>,
	pub metadata: Option<TransformationMetadata>,

	pub llm: Option<LLMContext>,
	/// Backs `llm.requestModel` and `llm.originalModel` when `llm` is unset.
	pub request_model: Option<RequestModel>,

	pub agent: Option<AgentContext>,
}

#[derive(Debug, Clone, Serialize, cel::DynamicType)]
#[serde(rename_all = "camelCase")]
pub struct RequestRef<'a> {
	/// The request's method
	#[serde(with = "http_serde::method")]
	#[dynamic(with_value = "to_value_str")]
	pub method: &'a http::Method,

	/// The request's URI. For example, `https://example.com/path?key=value`
	pub uri: query::QueryAccessor<'a>,
	/// The request's path. For example, `/path`.
	pub path: &'a str,
	/// The request's path with query params. For example, `/path?key=value`.
	pub path_and_query: query::QueryAccessor<'a>,

	/// The hostname of the request. For example, `example.com`.
	#[serde(serialize_with = "crate::serde_authority_opt")]
	#[dynamic(with_value = "to_value_str_opt")]
	pub host: Option<&'a ::http::uri::Authority>,

	/// The scheme of the request. For example, `https`.
	#[serde(serialize_with = "crate::serde_scheme_opt")]
	#[dynamic(with_value = "to_value_str_opt")]
	pub scheme: Option<&'a ::http::uri::Scheme>,

	/// The request's version
	#[serde(with = "http_serde::version")]
	#[dynamic(with_value = "version_to_value")]
	pub version: http::Version,

	/// The request's headers
	pub headers: Headers<'a>,

	#[serde(skip_serializing_if = "is_body_view_none")]
	pub body: BodyView<'a>,

	/// The request body buffered up to `maxBufferSize`. Unlike `body`, this remains available when
	/// the complete body exceeds the limit and contains the first `maxBufferSize` bytes.
	#[serde(skip_serializing_if = "BodyPrefix::is_none")]
	pub body_prefix: BodyPrefix<'a>,

	#[serde(skip_serializing_if = "is_extension_or_direct_none")]
	pub start_time: ExtensionOrDirect<'a, RequestTime>,

	#[serde(skip_serializing_if = "Option::is_none")]
	pub end_time: Option<&'a RequestTime>,

	#[serde(skip_serializing_if = "is_extension_or_direct_none")]
	pub agent: ExtensionOrDirect<'a, AgentContext>,
}

/// The agent harness that sent the request, such as Claude Code or Codex.
#[apply(schema!)]
#[derive(Default, cel::DynamicType)]
pub struct AgentContext {
	/// The agent session the request belongs to, from `standardAttributes.session` or detected from
	/// well-known agent headers such as `x-claude-code-session-id`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub session: Option<Strng>,
}

#[derive(Debug, Clone)]
pub struct ResponseSnapshot {
	pub code: http::StatusCode,
	pub grpc_status: Option<u8>,
	pub headers: http::HeaderMap,
	pub body: Option<BufferedBody>,
	pub recorded_body: Option<RecordedBodyHandle>,
	pub metadata: Option<TransformationMetadata>,
	pub proxy: Option<ProxyContext>,
}

#[derive(Debug, Clone, Serialize, cel::DynamicType)]
pub struct ResponseRef<'a> {
	/// The HTTP status code of the response.
	pub code: u16,

	/// The gRPC status code of the response, when present.
	#[serde(rename = "grpcStatus", skip_serializing_if = "Option::is_none")]
	#[dynamic(rename = "grpcStatus")]
	pub grpc_status: Option<u8>,

	/// The headers of the response.
	pub headers: Headers<'a>,

	#[serde(skip_serializing_if = "is_body_view_none")]
	pub body: BodyView<'a>,

	/// The response body buffered up to `maxBufferSize`. Unlike `body`, this remains available when
	/// the complete body exceeds the limit and contains the first `maxBufferSize` bytes.
	#[serde(rename = "bodyPrefix", skip_serializing_if = "BodyPrefix::is_none")]
	#[dynamic(rename = "bodyPrefix")]
	pub body_prefix: BodyPrefix<'a>,
}

impl<'a> From<&'a ResponseSnapshot> for ResponseRef<'a> {
	fn from(value: &'a ResponseSnapshot) -> Self {
		Self {
			code: value.code.as_u16(),
			grpc_status: value.grpc_status,
			headers: Headers::new(&value.headers),
			body: BodyView {
				inspection: value.body.as_ref().map(|body| body.0.clone()),
				recorded: None,
			},
			body_prefix: BodyPrefix(BodyView {
				inspection: value.body.as_ref().map(|body| body.0.clone()),
				recorded: None,
			}),
		}
	}
}

/// Owned version of RequestRef for JSON serialization/deserialization.
#[apply(schema!)]
pub struct RequestRefSerde {
	/// The HTTP method of the request. For example, `GET`
	#[serde(default, with = "http_serde::method")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub method: http::Method,

	/// The complete URI of the request. For example, `http://example.com/path`.
	#[serde(default, with = "http_serde::uri")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub uri: http::Uri,

	/// The hostname of the request. For example, `example.com`.
	#[serde(default, with = "http_serde::option::authority")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub host: Option<::http::uri::Authority>,

	/// The scheme of the request. For example, `https`.
	#[serde(default, with = "http_serde::option::scheme")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub scheme: Option<::http::uri::Scheme>,

	/// The path of the request URI. For example, `/path`.
	#[serde(default)]
	pub path: String,

	/// The path and query of the request URI. For example, `/path?foo=bar`.
	#[serde(default, with = "http_serde::uri", rename = "pathAndQuery")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub path_and_query: http::Uri,

	/// The version of the request. For example, `HTTP/1.1`.
	#[serde(default, with = "http_serde::version")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub version: http::Version,

	/// The headers of the request.
	#[serde(default, with = "http_serde::header_map")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	pub headers: http::HeaderMap,

	/// The request's body, buffered up to `maxBufferSize`. If the body exceeds the max buffer size,
	/// this field is not available and will fail to evaluate.
	/// Including this attribute in an expression will trigger the body to be buffered.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<BufferedBody>,

	/// The request body buffered up to `maxBufferSize`. If the complete body exceeds the limit,
	/// this contains the first `maxBufferSize` bytes.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body_prefix: Option<BufferedBody>,

	/// The time the request started
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub start_time: Option<RequestTime>,
	/// The time the request completed
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub end_time: Option<RequestTime>,
	/// The agent harness that sent the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub agent: Option<AgentContext>,
}

#[apply(schema!)]
pub struct ResponseRefSerde {
	/// The HTTP status code of the response.
	#[serde(default)]
	pub code: u16,

	/// The gRPC status code of the response, when present.
	#[serde(
		default,
		rename = "grpcStatus",
		skip_serializing_if = "Option::is_none"
	)]
	pub grpc_status: Option<u8>,

	/// The headers of the response.
	#[serde(default, with = "http_serde::header_map")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	pub headers: http::HeaderMap,

	/// The response's body, buffered up to `maxBufferSize`. If the body exceeds the max buffer size,
	/// this field is not available and will fail to evaluate.
	/// Including this attribute in an expression will trigger the body to be buffered.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<BufferedBody>,

	/// The response body buffered up to `maxBufferSize`. If the complete body exceeds the limit,
	/// this contains the first `maxBufferSize` bytes.
	#[serde(
		default,
		rename = "bodyPrefix",
		skip_serializing_if = "Option::is_none"
	)]
	pub body_prefix: Option<BufferedBody>,
}

impl<'a> From<&'a RequestSnapshot> for RequestRef<'a> {
	fn from(value: &'a RequestSnapshot) -> Self {
		Self {
			method: &value.method,
			uri: query::QueryAccessor::uri_from_uri(&value.path),
			path: value.path.path(),
			path_and_query: query::QueryAccessor::path_and_query_from_uri(&value.path),
			host: value.host.as_ref(),
			scheme: value.scheme.as_ref(),
			version: value.version,
			headers: Headers::new(&value.headers),
			body: BodyView {
				inspection: value.body.as_ref().map(|body| body.0.clone()),
				recorded: None,
			},
			body_prefix: BodyPrefix(BodyView {
				inspection: value.body.as_ref().map(|body| body.0.clone()),
				recorded: None,
			}),
			start_time: value.start_time.as_ref().into(),
			end_time: None,
			agent: value.agent.as_ref().into(),
		}
	}
}

impl<'a> RequestRef<'a> {
	fn from_request<B>(req: &'a ::http::Request<B>, body: BodyView<'a>) -> Self {
		Self {
			method: req.method(),
			uri: query::QueryAccessor::uri_from_uri(req.uri()),
			path: req.uri().path(),
			path_and_query: query::QueryAccessor::path_and_query_from_uri(req.uri()),
			host: req.uri().authority(),
			scheme: req.uri().scheme(),
			version: req.version(),
			headers: Headers::new(req.headers()),
			body_prefix: BodyPrefix(body.clone()),
			body,
			start_time: req.extensions().into(),
			// Only known in snapshot phase...
			end_time: None,
			agent: req.extensions().into(),
		}
	}
}

impl<'a> From<&'a crate::http::Request> for RequestRef<'a> {
	fn from(req: &'a crate::http::Request) -> Self {
		Self::from_request(req, BodyView::managed(req.body()))
	}
}

impl<'a> From<&'a ::http::Request<Option<Bytes>>> for RequestRef<'a> {
	fn from(req: &'a ::http::Request<Option<Bytes>>) -> Self {
		let body = BodyView {
			inspection: req.body().clone().map(BodyInspection::Complete),
			recorded: None,
		};
		Self::from_request(req, body)
	}
}

impl<'a> From<&'a crate::http::Response> for ResponseRef<'a> {
	fn from(resp: &'a crate::http::Response) -> Self {
		Self {
			code: resp.status().as_u16(),
			grpc_status: crate::proxy::httpproxy::parse_grpc_status(resp.headers()),
			headers: Headers::new(resp.headers()),
			body: BodyView::managed(resp.body()),
			body_prefix: BodyPrefix(BodyView::managed(resp.body())),
		}
	}
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BufferedBody(#[cfg_attr(feature = "schema", schemars(with = "String"))] BodyInspection);

impl BufferedBody {
	pub fn complete(bytes: Bytes) -> Self {
		Self(BodyInspection::Complete(bytes))
	}

	pub fn bytes(&self) -> Option<&Bytes> {
		match &self.0 {
			BodyInspection::Complete(bytes) => Some(bytes),
			BodyInspection::Partial(_) => None,
		}
	}
}

impl From<BodyInspection> for BufferedBody {
	fn from(inspection: BodyInspection) -> Self {
		Self(inspection)
	}
}

impl Serialize for BufferedBody {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		use base64::Engine;
		match &self.0 {
			BodyInspection::Complete(bytes) => {
				let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
				serializer.serialize_str(&encoded)
			},
			BodyInspection::Partial(_) => serializer.serialize_none(),
		}
	}
}

impl<'de> Deserialize<'de> for BufferedBody {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		use base64::Engine;
		let s = String::deserialize(deserializer)?;
		let bytes = base64::engine::general_purpose::STANDARD
			.decode(&s)
			.map_err(serde::de::Error::custom)?;
		Ok(BufferedBody::complete(Bytes::from(bytes)))
	}
}

impl DynamicType for BufferedBody {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> Value<'_> {
		match &self.0 {
			BodyInspection::Complete(bytes) => Value::Bytes(BytesValue::Bytes(bytes.clone())),
			BodyInspection::Partial(_) => Value::Null,
		}
	}
}

/// CEL's body view combines two independent sources, not mutually exclusive variants:
/// inspection captures content available at evaluation/snapshot time; recording observes
/// bytes subsequently delivered and is exposed only to access-log evaluation.
///
/// Both can be present: a policy may inspect only a prefix, then forwarding records
/// the rest. The logger retains the inspection and adds the recording handle rather
/// than replacing one with the other. Complete inspection wins; otherwise recording
/// supplies `body` unless its limit was exceeded, and can always supply `body_prefix`.
/// Recorded bytes may be partial if delivery stopped early; observing EOF is not
/// required for logging (Hyper can stop polling after Content-Length bytes).
/// A complete snapshot is not necessarily the final wire content if a
/// later policy rewrites the body.
#[derive(Debug, Clone, Default)]
pub struct BodyView<'a> {
	// An owned snapshot of inspected bytes; it does not grow as forwarding proceeds.
	inspection: Option<BodyInspection>,
	// A live handle to passive recording, populated only by new_logger. Policies
	// must not depend on how much of the body happens to have been forwarded yet.
	recorded: Option<&'a RecordedBodyHandle>,
}

impl BodyView<'_> {
	fn managed(body: &Body) -> BodyView<'_> {
		BodyView {
			inspection: body.inspection(),
			recorded: None,
		}
	}

	fn bytes(&self) -> Option<Bytes> {
		// Complete inspected content wins, irrespective of the recording limit.
		if let Some(BodyInspection::Complete(bytes)) = &self.inspection {
			return Some(bytes.clone());
		}
		self
			.recorded
			.filter(|recorded| !recorded.exceeded_limit())
			.map(RecordedBodyHandle::bytes)
	}

	fn prefix_bytes(&self) -> Option<Bytes> {
		// Prefer complete inspection, then recording (even if truncated), then
		// partial inspection. Policies never have a recording handle.
		match (&self.inspection, self.recorded) {
			(Some(BodyInspection::Complete(bytes)), _) => Some(bytes.clone()),
			(_, Some(recorded)) => Some(recorded.bytes()),
			(Some(BodyInspection::Partial(bytes)), None) => Some(bytes.clone()),
			(None, None) => None,
		}
	}

	fn is_none(&self) -> bool {
		self.bytes().is_none()
	}
}

impl Serialize for BodyView<'_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		match self.bytes() {
			Some(bytes) => BufferedBody::complete(bytes).serialize(serializer),
			None => serializer.serialize_none(),
		}
	}
}

impl DynamicType for BodyView<'_> {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> Value<'_> {
		match self.bytes() {
			Some(bytes) => Value::Bytes(BytesValue::Bytes(bytes)),
			None => Value::Null,
		}
	}
}

#[derive(Debug, Clone)]
pub struct BodyPrefix<'a>(BodyView<'a>);

impl BodyPrefix<'_> {
	fn is_none(&self) -> bool {
		self.0.prefix_bytes().is_none()
	}
}

impl Serialize for BodyPrefix<'_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		match self.0.prefix_bytes() {
			Some(bytes) => BufferedBody::complete(bytes).serialize(serializer),
			None => serializer.serialize_none(),
		}
	}
}

impl DynamicType for BodyPrefix<'_> {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> Value<'_> {
		match self.0.prefix_bytes() {
			Some(bytes) => Value::Bytes(BytesValue::Bytes(bytes)),
			None => Value::Null,
		}
	}
}

#[apply(schema!)]
pub struct RequestTime(
	#[serde(with = "serde_rfc3339")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub DateTime<FixedOffset>,
);

mod serde_rfc3339 {
	use chrono::{DateTime, FixedOffset};
	use serde::{Deserialize, Deserializer, Serializer};

	pub fn serialize<S>(value: &DateTime<FixedOffset>, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		serializer.serialize_str(&cel::functions::format_timestamp(value))
	}

	pub fn deserialize<'de, D>(deserializer: D) -> Result<DateTime<FixedOffset>, D::Error>
	where
		D: Deserializer<'de>,
	{
		let value = String::deserialize(deserializer)?;
		DateTime::parse_from_rfc3339(&value).map_err(serde::de::Error::custom)
	}
}

impl DynamicType for Target {
	fn auto_materialize(&self) -> bool {
		true
	}
	fn materialize(&self) -> Value<'_> {
		Value::from(self.to_string())
	}
}

impl DynamicType for RequestTime {
	fn auto_materialize(&self) -> bool {
		true
	}
	fn materialize(&self) -> Value<'_> {
		Value::Timestamp(self.0)
	}
}

impl PartialEq for RequestRef<'_> {
	fn eq(&self, _: &Self) -> bool {
		// Currently do not allow comparisons
		false
	}
}

/// Records one prompt-guard guardrail evaluation.
#[apply(schema!)]
#[derive(Default, cel::DynamicType)]
#[dynamic(rename_all = "camelCase")]
pub struct GuardrailInfo {
	/// The phase the guardrail was evaluated in: `request` or `response`.
	pub phase: Strng,
	/// The guard kind that was evaluated, such as `bedrockGuardrails`.
	pub guard: Strng,
	/// The action the guardrail took.
	pub action: GuardrailAction,
	#[serde(flatten, default)]
	#[dynamic(flatten)]
	pub detail: GuardDetail,
}

#[apply(schema!)]
#[derive(Default, cel::DynamicType)]
#[dynamic(rename_all = "camelCase")]
pub struct GuardDetail {
	/// The configured guardrail identifier.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub guardrail_id: Option<Strng>,
	/// The configured guardrail version.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub guardrail_version: Option<Strng>,
	/// The reason the guardrail reported for its action.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub action_reason: Option<String>,
	/// Assessment detail reported by the guardrail provider, redacted to metadata
	/// only. Content-bearing fields (such as the matched text) are never included.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub assessments: Vec<serde_json::Value>,
}

impl DynamicType for GuardrailAction {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> Value<'_> {
		Value::String(
			match self {
				GuardrailAction::Allow => "allow",
				GuardrailAction::FailOpen => "failOpen",
				GuardrailAction::Audit => "audit",
				GuardrailAction::Mask => "mask",
				GuardrailAction::Reject => "reject",
			}
			.into(),
		)
	}
}

impl GuardrailInfo {
	/// Minimal details about which guardrail was evaluated, its phase and its action.
	/// Does not include detailed reasons or assessments.
	pub fn minimal(&self) -> serde_json::Value {
		let mut entry = serde_json::json!({
			"phase": self.phase,
			"guard": self.guard,
			"action": self.action,
		});
		if let Some(id) = &self.detail.guardrail_id {
			entry["guardrailId"] = id.as_str().into();
		}
		entry
	}
}

/// The incoming request model, exposed as `llm.requestModel` and `llm.originalModel` before LLM
/// processing.
#[derive(Clone, Debug, cel::DynamicType)]
pub struct RequestModel {
	#[dynamic(rename = "requestModel")]
	pub request_model: Strng,
	#[dynamic(rename = "originalModel")]
	pub original_model: Strng,
}

#[derive(Debug, Default)]
pub enum LLMView<'a> {
	#[default]
	None,
	Context(&'a LLMContext),
	RequestModel(&'a RequestModel),
}

impl<'a> LLMView<'a> {
	fn new(llm: Option<&'a LLMContext>, request_model: Option<&'a RequestModel>) -> Self {
		match (llm, request_model) {
			(Some(llm), _) => Self::Context(llm),
			(None, Some(model)) => Self::RequestModel(model),
			(None, None) => Self::None,
		}
	}
}

impl<'a> From<Option<&'a LLMContext>> for LLMView<'a> {
	fn from(value: Option<&'a LLMContext>) -> Self {
		value.map_or(Self::None, Self::Context)
	}
}

impl DynamicType for LLMView<'_> {
	fn auto_materialize(&self) -> bool {
		match self {
			Self::None => true,
			Self::Context(llm) => llm.auto_materialize(),
			Self::RequestModel(model) => model.auto_materialize(),
		}
	}

	fn materialize(&self) -> Value<'_> {
		match self {
			Self::None => Value::Null,
			Self::Context(llm) => llm.materialize(),
			Self::RequestModel(model) => model.materialize(),
		}
	}

	fn field(&self, field: &str) -> Option<Value<'_>> {
		match self {
			Self::None => None,
			Self::Context(llm) => llm.field(field),
			Self::RequestModel(model) => model.field(field),
		}
	}
}

#[apply(schema!)]
#[derive(cel::DynamicType)]
pub struct LLMContext {
	/// Whether the LLM response is streamed. If it is streamed some fields may be inconsistent based on when accessed during the response flow.
	pub streaming: bool,
	/// The model requested for the LLM request. Before LLM processing, this is extracted from
	/// the incoming URL or body, before provider overrides. This may differ from the actual model used.
	#[dynamic(rename = "requestModel")]
	pub request_model: Strng,
	/// The model the client asked for, before any virtual model, alias, provider override, or
	/// request body rewrite. Equal to `requestModel` when the model was not rewritten.
	#[dynamic(rename = "originalModel")]
	pub original_model: Strng,
	/// The model that actually served the LLM response.
	#[dynamic(rename = "responseModel")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub response_model: Option<Strng>,
	/// The provider's identifier for the response.
	#[dynamic(rename = "responseId")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub response_id: Option<Strng>,
	/// The provider's reasons for ending generation, one per returned choice.
	#[dynamic(rename = "finishReasons")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub finish_reasons: Option<Vec<Strng>>,
	/// The provider of the LLM.
	pub provider: Strng,
	/// The total number of tokens in the input/prompt, including tokens read from or written to
	/// cache. This has consistent semantics across providers.
	#[dynamic(rename = "inputTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_tokens: Option<u64>,
	/// The provider-reported number of tokens in the input/prompt. This is inconsistent across
	/// providers: some include cached tokens while others exclude them.
	#[dynamic(rename = "providerInputTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub provider_input_tokens: Option<u64>,
	/// The number of image tokens in the input/prompt.
	#[dynamic(rename = "inputImageTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_image_tokens: Option<u64>,
	/// The number of text tokens in the input/prompt.
	/// Note: this field is only set in multi-modal calls where the total token count is split out by
	/// text/image/audio; for standard all-text calls, this is unset.
	#[dynamic(rename = "inputTextTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_text_tokens: Option<u64>,
	/// The number of audio tokens in the input/prompt.
	#[dynamic(rename = "inputAudioTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub input_audio_tokens: Option<u64>,
	/// Seconds of input audio, for models billed by duration rather than tokens (such as `whisper-1`).
	#[dynamic(rename = "audioSeconds")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub audio_seconds: Option<f64>,
	/// The number of tokens in the input/prompt read from cache (savings)
	#[dynamic(rename = "cachedInputTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cached_input_tokens: Option<u64>,
	/// Tokens written to cache (costs)
	#[dynamic(rename = "cacheCreationInputTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cache_creation_input_tokens: Option<u64>,
	/// The number of tokens in the output/completion.
	#[dynamic(rename = "outputTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_tokens: Option<u64>,
	/// The number of image tokens in the output/completion.
	#[dynamic(rename = "outputImageTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_image_tokens: Option<u64>,
	/// The number of text tokens in the output/completion.
	#[dynamic(rename = "outputTextTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_text_tokens: Option<u64>,
	/// The number of audio tokens in the output/completion.
	/// Note: this field is only set in multi-modal calls where the total token count is split out by
	/// text/image/audio; for standard all-text calls, this is unset.
	#[dynamic(rename = "outputAudioTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_audio_tokens: Option<u64>,
	/// The number of reasoning tokens in the output/completion.
	#[dynamic(rename = "reasoningTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reasoning_tokens: Option<u64>,
	/// The total number of input and output tokens for the request. Input tokens include tokens read
	/// from or written to cache, giving this field consistent semantics across providers.
	#[dynamic(rename = "totalTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub total_tokens: Option<u64>,
	/// The provider-reported total number of tokens for the request. This is inconsistent across
	/// providers because some include cached input tokens while others exclude them.
	#[dynamic(rename = "providerTotalTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub provider_total_tokens: Option<u64>,
	/// The service tier the provider served the request under.
	#[dynamic(rename = "serviceTier", with_value = "service_tier_to_value")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub service_tier: Option<llm::catalog::PricingTier>,
	// For now, not exposed to CEL; only used to piggy-back this field for metrics.
	#[serde(skip)]
	#[dynamic(skip)]
	pub first_token: Option<Instant>,
	// Not exposed to CEL; only used to piggy-back the per-token gaps for metrics.
	#[serde(skip)]
	#[dynamic(skip)]
	pub inter_chunk_latencies: llm::TokenGapSummary,
	/// Time from request start until the first response token is received.
	#[dynamic(rename = "timeToFirstToken")]
	#[serde(skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub time_to_first_token: Option<CelDuration>,
	/// Average time from first response token to response completion per output token.
	#[dynamic(rename = "timePerOutputToken")]
	#[serde(skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub time_per_output_token: Option<CelDuration>,
	/// The number of tokens in the request, when using the token counting endpoint
	/// These are not counted as 'input tokens' since they do not consume input tokens.
	#[dynamic(rename = "countTokens")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub count_tokens: Option<u64>,
	/// The prompt sent to the LLM. Warning: accessing this has some performance impacts for large prompts.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt: Option<Arc<Vec<llm::SimpleChatCompletionMessage>>>,
	/// The completion from the LLM. Warning: accessing this has some performance impacts for large responses.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub completion: Option<Vec<String>>,
	/// The tool calls from the LLM. Warning: accessing this has some performance impacts for large responses.
	#[dynamic(rename = "toolCalls")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tool_calls: Option<Vec<llm::ToolCall>>,
	/// The parameters for the LLM request.
	pub params: llm::LLMRequestParams,
	/// The realized USD cost of the request from the model cost catalog.
	/// Unset when the model could not be priced.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cost: Option<llm::catalog::Breakdown>,
	/// Effective model catalog rates in USD per 1M tokens after tier selection.
	/// Unset when the model could not be priced.
	#[dynamic(rename = "costRates")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cost_rates: Option<llm::catalog::CostRates>,
	/// Model catalog metadata for the model that served the request.
	/// Unset when the model is not in the catalog.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model: Option<Arc<llm::catalog::ModelInfo>>,
	#[dynamic(rename = "costStatus", with_value = "cost_status_to_value")]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cost_status: Option<llm::catalog::CostLookupStatus>,
}

impl LLMContext {
	pub fn from_llm_info(value: LLMInfo, model_catalog: Option<&llm::catalog::ModelCatalog>) -> Self {
		let projection = model_catalog.map(|catalog| catalog.project(&value));
		let normalized_input_tokens = value.normalized_input_tokens();
		let cache_convention = value.request.cache_convention;

		let resp = value.response;
		let mut base = LLMContext {
			provider_input_tokens: resp.input_tokens,
			output_tokens: resp.output_tokens,
			output_image_tokens: resp.output_image_tokens,
			output_text_tokens: resp.output_text_tokens,
			output_audio_tokens: resp.output_audio_tokens,
			count_tokens: resp.count_tokens,
			total_tokens: None,
			provider_total_tokens: resp.total_tokens,
			first_token: resp.first_token,
			inter_chunk_latencies: resp.inter_chunk_latencies,
			time_to_first_token: None,
			time_per_output_token: None,
			reasoning_tokens: resp.reasoning_tokens,
			input_image_tokens: resp.input_image_tokens,
			input_text_tokens: resp.input_text_tokens,
			input_audio_tokens: resp.input_audio_tokens,
			audio_seconds: resp.audio_seconds,
			cached_input_tokens: resp.cached_input_tokens,
			cache_creation_input_tokens: resp.cache_creation_input_tokens,
			service_tier: resp
				.service_tier
				.as_deref()
				.and_then(|tier| llm::catalog::PricingTier::detect(&value.request.provider, tier)),
			response_model: resp.provider_model,
			response_id: resp.response_id.filter(|id| !id.is_empty()),
			finish_reasons: resp.finish_reasons,
			// Not always set
			completion: resp.completion,
			tool_calls: resp.output_messages.map(|msgs| {
				msgs
					.into_iter()
					.flat_map(|m| m.content)
					.map(|part| match part {
						llm::OutputMessagePart::ToolCall {
							id,
							name,
							arguments,
						} => llm::ToolCall {
							id,
							name,
							arguments,
						},
					})
					.collect()
			}),
			..LLMContext::from(value.request)
		};

		base.input_tokens = normalized_input_tokens;
		base.total_tokens = match (base.input_tokens, base.output_tokens) {
			(Some(input), Some(output)) => Some(input.saturating_add(output)),
			_ => resp.total_tokens.map(|total| {
				cache_convention.include_cache_tokens(
					total,
					resp.cached_input_tokens,
					resp.cache_creation_input_tokens,
				)
			}),
		};

		if let Some(projection) = projection {
			base.cost = projection.cost;
			base.cost_rates = projection.cost_rates;
			base.model = projection.model;
			base.cost_status = Some(projection.status);
		}

		base
	}

	pub fn set_token_timing(&mut self, request_start: Instant, response_end: Instant) {
		let Some(first_token) = self.first_token else {
			return;
		};
		self.time_to_first_token =
			chrono::Duration::from_std(first_token.duration_since(request_start))
				.ok()
				.map(Into::into);
		if let Some(output_tokens) = self
			.output_tokens
			.filter(|output_tokens| *output_tokens > 0)
		{
			let first_to_last = response_end.duration_since(first_token);
			let time_per_output_token =
				Duration::from_secs_f64(first_to_last.as_secs_f64() / output_tokens as f64);
			self.time_per_output_token = chrono::Duration::from_std(time_per_output_token)
				.ok()
				.map(Into::into);
		}
	}
}

impl From<llm::LLMRequest> for LLMContext {
	fn from(info: LLMRequest) -> Self {
		let LLMRequest {
			input_tokens,
			input_format: _, // Expose this?
			cache_convention: _,
			request_model,
			original_model,
			provider,
			streaming,
			params,
			prompt,
			provider_state: _,
			gemini_json_stream: _,
		} = info;
		LLMContext {
			streaming,
			original_model: original_model.unwrap_or_else(|| request_model.clone()),
			request_model,
			provider,
			input_tokens,
			provider_input_tokens: None,
			params,
			prompt,

			first_token: None,
			inter_chunk_latencies: llm::TokenGapSummary::default(),
			time_to_first_token: None,
			time_per_output_token: None,
			count_tokens: None,
			response_model: None,
			response_id: None,
			finish_reasons: None,
			output_tokens: None,
			output_image_tokens: None,
			output_text_tokens: None,
			output_audio_tokens: None,
			total_tokens: None,
			provider_total_tokens: None,
			completion: None,
			tool_calls: None,
			reasoning_tokens: None,
			input_image_tokens: None,
			input_text_tokens: None,
			input_audio_tokens: None,
			audio_seconds: None,
			cached_input_tokens: None,
			cache_creation_input_tokens: None,
			service_tier: None,
			cost: None,
			cost_rates: None,
			cost_status: None,
			model: None,
		}
	}
}

fn to_value_str<'a, T: AsRef<str>>(c: &'a &'a T) -> Value<'a> {
	Value::String(c.as_ref().into())
}
fn to_value_str_opt<'a, T: AsRef<str>>(c: &'a Option<&'a T>) -> Value<'a> {
	match c {
		None => Value::Null,
		Some(c) => Value::String(c.as_ref().into()),
	}
}
#[derive(Debug, Clone, Copy)]
pub struct SecretStringValue<'a>(&'a SecretString);

impl DynamicType for SecretStringValue<'_> {
	fn materialize(&self) -> Value<'_> {
		Value::String("<redacted>".into())
	}

	fn call_function<'a, 'rf>(
		&self,
		name: &str,
		ftx: &mut FunctionContext<'a, 'rf>,
	) -> Option<cel::ResolveResult<'a>>
	where
		Self: 'a,
	{
		match name {
			"unredacted" => {
				if !ftx.args.is_empty() {
					return Some(Err(ExecutionError::invalid_argument_count(
						0,
						ftx.args.len(),
					)));
				}
				Some(Ok(Value::String(self.0.expose_secret().into())))
			},
			_ => None,
		}
	}
}

pub fn secret_string_to_value(secret: &SecretString) -> Value<'_> {
	Value::Dynamic(DynamicValue::new_owned(SecretStringValue(secret)))
}
fn cost_status_to_value(c: &Option<llm::catalog::CostLookupStatus>) -> Value<'_> {
	c.map_or(Value::Null, |status| {
		Value::String(llm::catalog::status_name(status).into())
	})
}

fn service_tier_to_value(c: &Option<llm::catalog::PricingTier>) -> Value<'_> {
	match c {
		None => Value::Null,
		Some(llm::catalog::PricingTier::Standard) => Value::String("standard".into()),
		Some(llm::catalog::PricingTier::Flex) => Value::String("flex".into()),
		Some(llm::catalog::PricingTier::Priority) => Value::String("priority".into()),
		Some(llm::catalog::PricingTier::Reserved) => Value::String("reserved".into()),
		Some(llm::catalog::PricingTier::Ultrafast) => Value::String("ultrafast".into()),
		Some(llm::catalog::PricingTier::Fast) => Value::String("fast".into()),
		Some(llm::catalog::PricingTier::Unknown(value)) => Value::String(value.as_str().into()),
	}
}

fn version_to_value<'a>(c: &'a http::Version) -> Value<'a> {
	Value::String(crate::http::version_str(c).into())
}

/// Expose a captured CONNECT `HeaderMap` to CEL with the same accessors as
/// `request.headers` (map indexing, `join()`, `split()`, `redacted()`, etc.).
fn connect_headers_to_value(headers: &http::HeaderMap) -> Value<'_> {
	Value::Dynamic(DynamicValue::new_owned(Headers::new(headers)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadersMode {
	First,
	Join,
	Raw,
	Split,
}

#[derive(Debug, Clone)]
pub struct Headers<'a> {
	headers: &'a http::HeaderMap,
	redact_sensitive: bool,
	mode: HeadersMode,
}

impl<'a> Headers<'a> {
	const REDACTED: &'static str = "<redacted>";

	pub fn new(headers: &'a http::HeaderMap) -> Self {
		Self {
			headers,
			redact_sensitive: false,
			mode: HeadersMode::First,
		}
	}

	fn as_ref(&self) -> &http::HeaderMap {
		self.headers
	}

	fn redacted(mut self) -> Self {
		self.redact_sensitive = true;
		self
	}

	fn join(mut self) -> Self {
		self.mode = HeadersMode::Join;
		self
	}

	fn raw(mut self) -> Self {
		self.mode = HeadersMode::Raw;
		self
	}

	fn split(mut self) -> Self {
		self.mode = HeadersMode::Split;
		self
	}

	fn cookie_value(&self, name: &str) -> Result<Value<'static>, ExecutionError> {
		for header in self.as_ref().get_all(http::header::COOKIE) {
			let header = String::from_utf8_lossy(header.as_bytes());
			// Pairs without a name or `=` cannot match any requested cookie.
			for cookie in cookie::Cookie::split_parse(header).flatten() {
				if cookie.name() == name {
					return Ok(Value::from(cookie.value().to_string()));
				}
			}
		}
		Err(ExecutionError::no_such_key(name))
	}

	/// Decodes a header value, replacing invalid UTF-8 sequences with U+FFFD.
	fn text(&self, value: &'a http::HeaderValue) -> Cow<'a, str> {
		if self.redact_sensitive && value.is_sensitive() {
			Cow::Borrowed(Self::REDACTED)
		} else {
			String::from_utf8_lossy(value.as_bytes())
		}
	}

	fn cow_to_value(value: Cow<'_, str>) -> Value<'_> {
		match value {
			Cow::Borrowed(value) => Value::from(value),
			Cow::Owned(value) => Value::from(value),
		}
	}

	fn joined_value(values: Vec<Cow<'_, str>>) -> Value<'_> {
		if values.len() == 1 {
			return Self::cow_to_value(values.into_iter().next().unwrap());
		}
		let joined = values
			.into_iter()
			.map(Cow::into_owned)
			.collect::<Vec<_>>()
			.join(",");
		Value::from(joined)
	}

	fn split_header_values(values: Vec<Cow<'_, str>>) -> Vec<Cow<'_, str>> {
		values
			.into_iter()
			.flat_map(|value| {
				value
					.split(',')
					.map(|part| Cow::Owned(part.trim().to_string()))
					.collect::<Vec<_>>()
			})
			.collect()
	}

	fn raw_list_value(values: Vec<Cow<'_, str>>) -> Value<'_> {
		let items = values
			.into_iter()
			.map(Self::cow_to_value)
			.collect::<Vec<_>>();
		Value::List(ListValue::PartiallyOwned(items.into()))
	}

	fn default_value(values: Vec<Cow<'_, str>>) -> Value<'_> {
		if values.len() == 1 {
			return Self::cow_to_value(values.into_iter().next().unwrap());
		}
		Self::raw_list_value(values)
	}

	fn split_list_value(values: Vec<Cow<'_, str>>) -> Value<'_> {
		let items = Self::split_header_values(values)
			.into_iter()
			.map(Self::cow_to_value)
			.collect::<Vec<_>>();
		Value::List(ListValue::PartiallyOwned(items.into()))
	}

	fn lookup_value(&self, name: impl http::header::AsHeaderName) -> Option<Value<'_>> {
		let mut values = self.headers.get_all(name).iter();
		let first = self.text(values.next()?);
		let mut rest = values.peekable();
		if rest.peek().is_none() && matches!(self.mode, HeadersMode::First | HeadersMode::Join) {
			return Some(Self::cow_to_value(first));
		}
		let values = std::iter::once(first)
			.chain(rest.map(|value| self.text(value)))
			.collect::<Vec<_>>();
		match self.mode {
			HeadersMode::First => Some(Self::default_value(values)),
			HeadersMode::Join => Some(Self::joined_value(values)),
			HeadersMode::Raw => Some(Self::raw_list_value(values)),
			HeadersMode::Split => Some(Self::split_list_value(values)),
		}
	}
}

impl Serialize for Headers<'_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		http_serde::header_map::serialize(self.as_ref(), serializer)
	}
}

impl DynamicType for Headers<'_> {
	fn materialize(&self) -> Value<'_> {
		let mut map = vector_map::VecMap::with_capacity(self.as_ref().len());
		for name in self.as_ref().keys() {
			if let Some(value) = self.lookup_value(name) {
				map.insert(cel::objects::KeyRef::from(name.as_str()), value);
			}
		}
		Value::Map(cel::objects::MapValue::Borrow(map))
	}

	fn field(&self, field: &str) -> Option<Value<'_>> {
		self.lookup_value(field)
	}

	fn call_function<'a, 'rf>(
		&self,
		name: &str,
		ftx: &mut FunctionContext<'a, 'rf>,
	) -> Option<cel::ResolveResult<'a>>
	where
		Self: 'a,
	{
		match name {
			"cookie" => {
				if ftx.args.len() != 1 {
					return Some(Err(ExecutionError::invalid_argument_count(
						1,
						ftx.args.len(),
					)));
				}
				let name = match ftx.arg::<StringValue>(0) {
					Ok(name) => name,
					Err(err) => return Some(Err(err)),
				};
				Some(self.cookie_value(name.as_ref()))
			},
			"redacted" | "join" | "raw" | "split" => {
				if !ftx.args.is_empty() {
					return Some(Err(ExecutionError::invalid_argument_count(
						0,
						ftx.args.len(),
					)));
				}
				let next = match name {
					"redacted" => self.clone().redacted(),
					"join" => self.clone().join(),
					"raw" => self.clone().raw(),
					"split" => self.clone().split(),
					_ => unreachable!(),
				};
				Some(Ok(Value::Dynamic(DynamicValue::new_owned(next))))
			},
			_ => None,
		}
	}
}

/// Wrapper for values that can come from HTTP Extensions or direct references.
///
/// This enum is used in `Executor` to support two patterns:
/// - **Extension**: Value is looked up from `http::Extensions` at access time
/// - **Direct**: Value is a direct optional reference (used when building from snapshots)
///
/// # Serialization
///
/// When serialized, this type dereferences to the underlying value:
/// - If present: serializes the value of type `T`
/// - If absent: serializes as `null`
///
/// # Deserialization
///
/// This type does **not** support deserialization. Use `ExecutorSerde` with `Option<T>`
/// fields for deserialization, then convert to `Executor` using `as_executor()`.
#[derive(Debug, Clone)]
pub enum ExtensionOrDirect<'a, T> {
	Extension(&'a http::Extensions),
	Direct(Option<&'a T>),
}

impl<'a, T: Serialize + Send + Sync + 'static> Serialize for ExtensionOrDirect<'a, T> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		match self.deref() {
			Some(v) => v.serialize(serializer),
			None => serializer.serialize_none(),
		}
	}
}

impl<'a, T> From<&'a http::Extensions> for ExtensionOrDirect<'a, T> {
	fn from(value: &'a Extensions) -> Self {
		Self::Extension(value)
	}
}
impl<'a, T> From<Option<&'a T>> for ExtensionOrDirect<'a, T> {
	fn from(value: Option<&'a T>) -> Self {
		Self::Direct(value)
	}
}

impl<T> Default for ExtensionOrDirect<'_, T> {
	fn default() -> Self {
		Self::Direct(None)
	}
}

impl<'a, T: Send + Sync + 'static> ExtensionOrDirect<'a, T> {
	fn deref(&self) -> Option<&'a T> {
		match self {
			ExtensionOrDirect::Extension(e) => e.get::<T>(),
			ExtensionOrDirect::Direct(t) => *t,
		}
	}
}

impl<'a, T> DynamicType for ExtensionOrDirect<'a, T>
where
	T: DynamicType + Debug + Send + Sync + 'static,
{
	fn auto_materialize(&self) -> bool {
		match self.deref() {
			Some(v) => v.auto_materialize(),
			None => true, // Null should auto-materialize
		}
	}
	fn materialize(&self) -> Value<'_> {
		match self.deref() {
			Some(t) => t.materialize(),
			None => Value::Null,
		}
	}

	fn field(&self, field: &str) -> Option<Value<'_>> {
		match self.deref() {
			Some(t) => t.field(field),
			None => None,
		}
	}
}

/// Owned version of Executor for JSON serialization/deserialization.
///
/// `ExecutorSerde` is a fully-owned representation that can be deserialized from JSON,
/// stored, and later converted to an `Executor<'_>` for use with CEL expressions.
///
/// JSON -> ExecutorSerde -> Executor<'_> -> CEL -> JSON should be consistent.
#[apply(schema!)]
#[derive(Default)]
pub struct ExecutorSerde {
	/// `request` contains attributes about the incoming HTTP request
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub request: Option<RequestRefSerde>,

	/// `response` contains attributes about the HTTP response
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub response: Option<ResponseRefSerde>,

	/// `proxy` contains proxy timing information for the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub proxy: Option<ProxyContext>,

	/// `env` contains selected process environment attributes exposed to CEL.
	/// This does NOT expose raw environment variables, but rather a subset of well-known variables.
	//  TODO: in the future we can, but we should add an allow-list of vars to avoid security issues.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub env: Option<EnvContext>,

	/// `jwt` contains the claims from a verified JWT token. This is only present if the JWT policy is enabled.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub jwt: Option<jwt::Claims>,

	/// `apiKey` contains the claims from a verified API Key. This is only present if the API Key policy is enabled.
	/// In addition to `key`, user-supplied metadata fields are flattened into this object; for example,
	/// `apiKey.group`. Metadata values are plain JSON and are not treated as secrets.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub api_key: Option<apikey::Claims>,

	/// `basicAuth` contains the claims from a verified basic authentication Key. This is only present if the Basic authentication policy is enabled.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub basic_auth: Option<basicauth::Claims>,

	/// `llm` contains attributes about an LLM request or response. This is only present when using an `ai` backend.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub llm: Option<LLMContext>,

	/// `llmRequest` contains the raw JSON LLM request during route and LLM policies.
	/// Policies occurring after LLM processing, such as logs, will not have this field present.
	#[serde(rename = "llmRequest", skip_serializing_if = "Option::is_none")]
	pub llm_request: Option<serde_json::Value>,

	/// `source` contains attributes about the source of the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub source: Option<SourceContext>,

	/// `destination` contains attributes about the downstream request destination at agentgateway.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub destination: Option<DestinationContext>,

	/// `mcp` contains attributes about the MCP request.
	/// Request-time CEL includes identity fields (`tool`, `prompt`, `resource`,
	/// `task`) plus `methodName`. Post-request CEL may also include fields like
	/// `sessionId`, tool payloads, and list results.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<MCPView<'static>>"))]
	pub mcp: Option<MCPInfo>,

	/// `backend` contains information about the backend being used.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub backend: Option<BackendContext>,

	/// `extauthz` contains dynamic metadata from ext_authz filters
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub extauthz: Option<ExtAuthzDynamicMetadata>,

	/// `extproc` contains dynamic metadata from ext_proc filters
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub extproc: Option<ExtProcDynamicMetadata>,

	/// `mcpGuardrails` contains dynamic metadata returned by mcpGuardrails policy processors.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		rename = "mcpGuardrails"
	)]
	pub mcp_guardrails: Option<McpGuardrailsDynamicMetadata>,

	/// `guardrails` contains entries for prompt-guard guardrail evaluations, in either the
	/// request or response phase. Only present in CEL that runs after the request completes,
	/// such as log and metric fields.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub guardrails: Option<Vec<GuardrailInfo>>,

	/// `upstreamCalls` lists the outbound calls made for this request, such as MCP target and policy calls.
	/// It's only filled in for access log expressions that reference it.
	/// Its request headers are the ones sent to the backend. `request.headers` still has the client's headers.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub upstream_calls: Option<Vec<crate::telemetry::upstream::UpstreamCall>>,

	/// `metadata` contains values set by transformation metadata expressions.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub metadata: Option<TransformationMetadata>,
}

impl ExecutorSerde {
	/// Converts this owned representation into an `Executor` that borrows from it.
	///
	/// # Lifetime Requirements
	///
	/// The returned `Executor<'_>` borrows data from this `ExecutorSerde`. The
	/// `ExecutorSerde` **must outlive** the returned `Executor`.
	///
	/// # Example
	///
	/// ```ignore
	/// let snapshot: ExecutorSerde = serde_json::from_str(json_str)?;
	///
	/// // This is OK - snapshot outlives executor
	/// {
	///     let executor = snapshot.as_executor();
	///     let result = executor.eval(&expression)?;
	/// } // executor dropped here
	///
	/// // This is WRONG - would cause use-after-free
	/// // let executor = {
	/// //     let snapshot: ExecutorSerde = serde_json::from_str(json_str)?;
	/// //     snapshot.as_executor() // ERROR: returns reference to dropped value
	/// // };
	/// ```
	///
	/// # Returns
	///
	/// An `Executor<'_>` with all fields populated from this snapshot. Fields that
	/// are `None` in the snapshot will be absent in the executor.
	pub fn as_executor(&self) -> Executor<'_> {
		let mut exec = Executor::new_empty();
		if let Some(env) = &self.env {
			exec.env = env;
		}

		// Set request if present
		if let Some(req) = &self.request {
			exec.request = Some(RequestRef {
				method: &req.method,
				uri: query::QueryAccessor::uri_from_uri(&req.uri),
				path: &req.path,
				path_and_query: query::QueryAccessor::path_and_query_from_uri(&req.path_and_query),
				host: req.host.as_ref(),
				scheme: req.scheme.as_ref(),
				version: req.version,
				headers: Headers::new(&req.headers),
				body: BodyView {
					inspection: req.body.as_ref().map(|body| body.0.clone()),
					recorded: None,
				},
				body_prefix: BodyPrefix(BodyView {
					inspection: req
						.body_prefix
						.as_ref()
						.or(req.body.as_ref())
						.map(|body| body.0.clone()),
					recorded: None,
				}),
				start_time: ExtensionOrDirect::Direct(req.start_time.as_ref()),
				end_time: req.end_time.as_ref(),
				agent: ExtensionOrDirect::Direct(req.agent.as_ref()),
			});
		}

		// Set response if present
		if let Some(resp) = &self.response {
			exec.response = Some(ResponseRef {
				code: resp.code,
				grpc_status: resp.grpc_status,
				headers: Headers::new(&resp.headers),
				body: BodyView {
					inspection: resp.body.as_ref().map(|body| body.0.clone()),
					recorded: None,
				},
				body_prefix: BodyPrefix(BodyView {
					inspection: resp
						.body_prefix
						.as_ref()
						.or(resp.body.as_ref())
						.map(|body| body.0.clone()),
					recorded: None,
				}),
			});
		}
		exec.proxy = ExtensionOrDirect::Direct(self.proxy.as_ref());
		exec.llm_request = self.llm_request.as_ref();

		// Set all the ExtensionOrDirect fields
		exec.source = ExtensionOrDirect::Direct(self.source.as_ref());
		exec.destination = ExtensionOrDirect::Direct(self.destination.as_ref());
		exec.jwt = ExtensionOrDirect::Direct(self.jwt.as_ref());
		exec.api_key = ExtensionOrDirect::Direct(self.api_key.as_ref());
		exec.basic_auth = ExtensionOrDirect::Direct(self.basic_auth.as_ref());
		exec.llm = self.llm.as_ref().into();
		exec.backend = ExtensionOrDirect::Direct(self.backend.as_ref());
		exec.extauthz = ExtensionOrDirect::Direct(self.extauthz.as_ref());
		exec.extproc = ExtensionOrDirect::Direct(self.extproc.as_ref());
		exec.mcp_guardrails = ExtensionOrDirect::Direct(self.mcp_guardrails.as_ref());
		exec.guardrails = self.guardrails.as_ref();
		exec.upstream_calls = self.upstream_calls.as_ref();
		exec.metadata = ExtensionOrDirect::Direct(self.metadata.as_ref());
		exec.mcp = self.mcp.as_ref().map(MCPView::new);

		exec
	}
}

pub fn full_example_executor() -> ExecutorSerde {
	let mut req_headers = HeaderMap::new();
	req_headers.insert("foo", "bar".parse().unwrap());
	req_headers.insert("user-agent", "example".parse().unwrap());
	req_headers.insert("accept", "application/json".parse().unwrap());
	let mut resp_headers = HeaderMap::new();
	resp_headers.insert("content-type", "application/json".parse().unwrap());

	ExecutorSerde {
		request: Some(RequestRefSerde {
			method: Method::GET,
			uri: "http://example.com/api/test?k=v".parse::<Uri>().unwrap(),
			host: Some("example.com".parse().unwrap()),
			scheme: Some(::http::uri::Scheme::HTTP),
			path: "/api/test".to_string(),
			path_and_query: "/api/test?k=v".parse::<Uri>().unwrap(),
			version: Version::HTTP_11,
			headers: req_headers,
			body: Some(BufferedBody::complete(Bytes::from(r#"{"model": "fast"}"#))),
			body_prefix: Some(BufferedBody::complete(Bytes::from(r#"{"model": "fast"}"#))),
			start_time: Some(RequestTime(
				chrono::DateTime::parse_from_rfc3339("2000-01-01T12:00:00Z").unwrap(),
			)),
			end_time: Some(RequestTime(
				chrono::DateTime::parse_from_rfc3339("2000-01-01T12:00:01.12345678Z").unwrap(),
			)),
			agent: Some(AgentContext {
				session: Some("e96634a3-fa28-4083-b354-55542e2dca01".into()),
			}),
		}),
		response: Some(ResponseRefSerde {
			code: 200,
			grpc_status: None,
			headers: resp_headers,
			body: Some(BufferedBody::complete(Bytes::from(r#"{"ok": true}"#))),
			body_prefix: Some(BufferedBody::complete(Bytes::from(r#"{"ok": true}"#))),
		}),
		proxy: Some(ProxyContext {
			error: Some(ErrorContext {
				reason: "UpstreamFailure".to_string(),
				message: "upstream call failed: connection refused".to_string(),
			}),
			bind: Some("bind".into()),
			gateway: Some(ProxyGatewayContext {
				namespace: "ns-1".into(),
				name: "gw-1".into(),
			}),
			listener: Some(ProxyListenerContext {
				name: "http".into(),
			}),
			route: Some(ProxyRouteContext {
				namespace: "ns-1".into(),
				name: "route-1".into(),
				kind: Some("HTTPRoute".into()),
				rule: Some("rule-1".into()),
			}),
			request_processing_duration: Some(chrono::Duration::milliseconds(12).into()),
			upstream_duration: Some(chrono::Duration::milliseconds(675).into()),
			response_processing_duration: Some(chrono::Duration::milliseconds(6).into()),
		}),
		env: Some(EnvContext {
			pod_name: Some("pod-1".to_string()),
			namespace: Some("ns-1".to_string()),
			gateway: Some("gw-1".to_string()),
		}),
		source: Some(SourceContext {
			address: "127.0.0.1".parse().unwrap(),
			port: 12345,
			raw_address: "127.0.0.1".parse().unwrap(),
			raw_port: 12345,
			tls_info: Some(TlsInfo {
				identity: None,
				spiffe_id: None,
				subject_alt_names: vec!["san".into()],
				issuer: Default::default(),
				subject: Default::default(),
				subject_cn: Some("cn".into()),
				certificate: Default::default(),
			}),
			tls_handshake: Some(Arc::new(crate::transport::tls::TlsHandshakeInfo {
				sni: Some("example.com".into()),
				version: Some("1.3".into()),
				cipher_suite: Some("TLS13_AES_256_GCM_SHA384".into()),
				key_exchange_group: Some("X25519_MLKEM768".into()),
				offered_cipher_suites: vec![
					"TLS13_AES_128_GCM_SHA256".into(),
					"TLS13_AES_256_GCM_SHA384".into(),
				],
				offered_key_exchange_groups: vec!["X25519_MLKEM768".into(), "X25519".into()],
			})),
			unverified_workload: Some(WorkloadContext {
				name: "pod-1".into(),
				namespace: "ns-1".into(),
				service_account: "sa-1".into(),
			}),
			connect_headers: http::HeaderMap::from_iter([(
				http::HeaderName::from_static("x-custom-header"),
				http::HeaderValue::from_static("custom-value"),
			)]),
			connect_authority: Some("example.com:443".into()),
		}),
		destination: Some(DestinationContext {
			address: "10.0.0.1".parse().unwrap(),
			port: 8080,
			hostname: Some("example.com".into()),
		}),
		jwt: Some(jwt::Claims {
			inner: serde_json::Map::from_iter(vec![
				("sub".to_string(), json!("test-user")),
				("iss".to_string(), json!("agentgateway.dev")),
				("exp".to_string(), json!(1900650294)),
			]),
			jwt: SecretString::new("fake.jwt.token".into()),
		}),
		api_key: Some(apikey::Claims {
			key: apikey::APIKey::new("test-api-key-id"),
			metadata: json!({"role": "admin"}),
		}),
		basic_auth: Some(basicauth::Claims {
			username: "alice".into(),
		}),
		llm_request: Some(json!({
			"model": "provider/model"
		})),
		llm: Some(LLMContext {
			streaming: false,
			request_model: "gpt-4".into(),
			original_model: "gpt-4".into(),
			response_model: Some("gpt-4-turbo".into()),
			response_id: Some("chatcmpl-123".into()),
			finish_reasons: Some(vec!["stop".into()]),
			provider: "fake-ai".into(),
			input_tokens: Some(100),
			provider_input_tokens: Some(100),
			input_image_tokens: Some(60),
			input_text_tokens: Some(40),
			input_audio_tokens: Some(5),
			audio_seconds: None,
			cached_input_tokens: Some(20),
			cache_creation_input_tokens: Some(10),
			output_tokens: Some(50),
			output_image_tokens: Some(30),
			output_text_tokens: Some(20),
			output_audio_tokens: Some(3),
			reasoning_tokens: Some(30),
			total_tokens: Some(150),
			provider_total_tokens: Some(150),
			service_tier: Some(llm::catalog::PricingTier::Standard),
			first_token: None,
			inter_chunk_latencies: llm::TokenGapSummary::default(),
			time_to_first_token: Some(chrono::Duration::milliseconds(123).into()),
			time_per_output_token: Some(chrono::Duration::milliseconds(7).into()),
			count_tokens: Some(10),

			prompt: None,
			completion: Some(vec!["Hello".to_string()]),
			tool_calls: None,
			params: llm::LLMRequestParams {
				temperature: Some(0.7),
				top_p: Some(1.0),
				frequency_penalty: Some(0.0),
				presence_penalty: Some(0.0),
				seed: Some(42),
				max_tokens: Some(1024),
				encoding_format: None,
				dimensions: None,
				reasoning_effort: None,
			},
			cost: None,
			cost_rates: None,
			cost_status: None,
			model: None,
		}),
		mcp: Some(MCPInfo {
			method_name: Some("tools/call".into()),
			session_id: Some("session-123".to_string()),
			target: None,
			tool: Some(MCPTool {
				target: "my-mcp-server".to_string(),
				name: "get_weather".to_string(),
				arguments: Some(serde_json::Map::from_iter([(
					"userId".to_string(),
					json!("123"),
				)])),
				result: Some(json!({
					"content": [],
					"structuredContent": {
						"status": "ok",
						"forecast": "sunny",
					},
					"isError": false,
				})),
				error: None,
			}),
			prompt: None,
			resource: None,
			task: None,
			tools_list: None,
			prompts_list: None,
			resources_list: None,
			resource_templates_list: None,
			error: None,
		}),
		backend: Some(BackendContext {
			name: "my-backend".into(),
			endpoint: Some(Target::Hostname("example.com".into(), 443)),
			backend_type: BackendType::Service,
			protocol: BackendProtocol::http,
		}),
		extauthz: Some(ExtAuthzDynamicMetadata::default()),
		extproc: Some(ExtProcDynamicMetadata::default()),
		upstream_calls: None,
		mcp_guardrails: Some(McpGuardrailsDynamicMetadata::default()),
		guardrails: Some(vec![GuardrailInfo {
			phase: "request".into(),
			guard: "bedrockGuardrails".into(),
			action: GuardrailAction::Reject,
			detail: GuardDetail {
				guardrail_id: Some("gr-abc123".into()),
				guardrail_version: Some("1".into()),
				action_reason: Some("Guardrail blocked.".into()),
				assessments: vec![],
			},
		}]),
		metadata: Some(TransformationMetadata::default()),
	}
}

#[cfg(test)]
#[path = "types_test.rs"]
mod types_test;
