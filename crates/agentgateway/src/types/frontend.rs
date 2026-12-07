use std::num::NonZeroU32;
use std::time::Duration;

use frozen_collections::{FzHashSet, Len};
use serde::{Deserialize, Serialize};

use crate::telemetry::log::OrderedStringMap;
use crate::types::agent::SimpleBackendReferenceWithPolicies;
use crate::{apply, defaults, *};

fn empty_string_set(set: &Arc<FzHashSet<String>>) -> bool {
	set.is_empty()
}

/// A request path normalization rule. Rules are applied in a fixed order regardless of how they are
/// listed: `DecodeUnreserved`, `RejectEscapedSlash`, `UnescapeSlash`, `MergeSlash`, `DotSegment`.
/// Whenever percent-encoding is inspected, malformed escapes and `%00` are rejected.
#[apply(schema_enum!)]
pub enum PathNormalization {
	/// Collapse repeated slashes into one. `\` is treated as `/`
	MergeSlash,
	/// Resolve `.` and `..` segments (RFC 3986 section 5.2.4). `%2E` is treated as `.`, `\` as `/`,
	/// and parameters on dot segments (`..;x`) are ignored
	DotSegment,
	/// Decode percent-encoded unreserved characters (`A-Z a-z 0-9 - . _ ~`)
	DecodeUnreserved,
	/// Reject requests whose path contains `%2F` or `%5C`
	RejectEscapedSlash,
	/// Decode `%2F` and `%5C` into `/`. Mutually exclusive with `RejectEscapedSlash`
	UnescapeSlash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[allow(non_camel_case_types)]
pub enum TLSVersion {
	TLS_V1_0,
	TLS_V1_1,
	TLS_V1_2,
	TLS_V1_3,
}

impl From<TLSVersion> for super::agent::TLSVersion {
	fn from(value: TLSVersion) -> Self {
		match value {
			TLSVersion::TLS_V1_0 => super::agent::TLSVersion::TLS_V1_0,
			TLSVersion::TLS_V1_1 => super::agent::TLSVersion::TLS_V1_1,
			TLSVersion::TLS_V1_2 => super::agent::TLSVersion::TLS_V1_2,
			TLSVersion::TLS_V1_3 => super::agent::TLSVersion::TLS_V1_3,
		}
	}
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum HTTPHeaderCase {
	/// Encode HTTP/1 header names in lowercase.
	#[default]
	Lowercase,
	/// Preserve original HTTP/1 request header casing when encoding responses on the same connection.
	Preserve,
}

#[apply(schema!)]
#[serde_with::skip_serializing_none]
#[cfg_attr(feature = "schema", schemars(rename = "FrontendHTTP"))]
pub struct HTTP {
	/// Maximum request or response body size buffered by the frontend.
	/// Defaults to 2 MiB, or 32 MiB once the request enters LLM processing.
	#[serde(default)]
	pub max_buffer_size: Option<usize>,

	/// Maximum number of headers allowed in an HTTP/1 request. Changing this value causes a
	/// performance degradation, even when set lower than the default of 100.
	#[serde(default)]
	pub http1_max_headers: Option<usize>,
	/// How long an idle HTTP/1 connection may stay open.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::http1_idle_timeout")]
	pub http1_idle_timeout: Duration,
	/// Header casing behavior for HTTP/1 responses.
	#[serde(default)]
	pub http1_header_case: HTTPHeaderCase,

	/// HTTP/2 stream flow-control window size.
	#[serde(default)]
	pub http2_window_size: Option<u32>,
	/// HTTP/2 connection flow-control window size.
	#[serde(default)]
	pub http2_connection_window_size: Option<u32>,
	/// Maximum HTTP/2 frame size.
	#[serde(default)]
	pub http2_frame_size: Option<u32>,
	/// Maximum size of HTTP/2 request headers.
	#[serde(default)]
	pub http2_max_header_size: Option<u32>,
	/// Interval between HTTP/2 keepalive pings.
	#[serde(with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	#[serde(default)]
	pub http2_keepalive_interval: Option<Duration>,
	/// Time to wait for an HTTP/2 keepalive ping response.
	#[serde(with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	#[serde(default)]
	pub http2_keepalive_timeout: Option<Duration>,

	/// Maximum time a connection may stay open. After this duration, the connection is gracefully
	/// closed after the current in-flight request completes. Useful for even traffic distribution
	/// behind load balancers during scaling events.
	#[serde(with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	#[serde(default)]
	pub max_connection_duration: Option<Duration>,

	/// Maximum number of in-flight HTTP requests across this bind. This includes HTTP/1 requests
	/// and HTTP/2 streams. Requests over the limit are rejected immediately.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_concurrent_requests: Option<NonZeroU32>,

	/// Path normalization rules applied before route matching. The normalized path is used for
	/// routing, policies and the upstream request. Access logs keep the original path.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub normalize: Vec<PathNormalization>,
}

impl HTTP {
	/// Rejects path normalization rules that contradict each other.
	pub fn validate(&self) -> anyhow::Result<()> {
		if self
			.normalize
			.contains(&PathNormalization::RejectEscapedSlash)
			&& self.normalize.contains(&PathNormalization::UnescapeSlash)
		{
			anyhow::bail!("normalize: rejectEscapedSlash and unescapeSlash are mutually exclusive");
		}
		Ok(())
	}
}

impl Default for HTTP {
	fn default() -> Self {
		Self {
			max_buffer_size: None,

			http1_max_headers: None,
			http1_idle_timeout: defaults::http1_idle_timeout(),
			http1_header_case: HTTPHeaderCase::Lowercase,

			http2_window_size: None,
			http2_connection_window_size: None,
			http2_frame_size: None,
			http2_max_header_size: None,

			http2_keepalive_interval: None,
			http2_keepalive_timeout: None,

			max_connection_duration: None,
			max_concurrent_requests: None,
			normalize: vec![],
		}
	}
}

#[apply(schema!)]
pub struct TLS {
	/// Maximum time allowed to complete the downstream TLS handshake.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::tls_handshake_timeout")]
	pub handshake_timeout: Duration,
	/// ALPN protocols advertised to downstream clients.
	#[serde(default)]
	pub alpn: Option<Vec<Vec<u8>>>,
	/// Minimum TLS version accepted from downstream clients.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub min_version: Option<TLSVersion>,
	/// Maximum TLS version accepted from downstream clients.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_version: Option<TLSVersion>,
	/// Cipher suites allowed for downstream TLS.
	#[cfg_attr(feature = "schema", schemars(with = "Option<Vec<String>>"))]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cipher_suites: Option<Vec<crate::transport::tls::CipherSuite>>,
	/// Key exchange groups allowed for negotiating TLS.
	#[cfg_attr(feature = "schema", schemars(with = "Option<Vec<String>>"))]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key_exchange_groups: Option<Vec<crate::transport::tls::KeyExchangeGroup>>,
}

impl Default for TLS {
	fn default() -> Self {
		Self {
			handshake_timeout: defaults::tls_handshake_timeout(),
			alpn: None,
			min_version: None,
			max_version: None,
			cipher_suites: None,
			key_exchange_groups: None,
		}
	}
}

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "FrontendTCP"))]
pub struct TCP {
	/// TCP keepalive settings for downstream connections.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub keepalives: Option<super::agent::KeepaliveConfig>,
	/// Maximum number of active downstream connections on this bind. Connections over the limit
	/// are closed immediately.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_connections: Option<NonZeroU32>,
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum ProxyVersion {
	/// Accept PROXY protocol v1.
	V1,
	/// Accept PROXY protocol v2.
	#[default]
	V2,
	/// Accept PROXY protocol v1 or v2.
	All,
}

impl ProxyVersion {
	pub fn allows_v1(self) -> bool {
		matches!(self, Self::V1 | Self::All)
	}

	pub fn allows_v2(self) -> bool {
		matches!(self, Self::V2 | Self::All)
	}
}

impl std::fmt::Display for ProxyVersion {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::V1 => f.write_str("v1"),
			Self::V2 => f.write_str("v2"),
			Self::All => f.write_str("all"),
		}
	}
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum ProxyMode {
	/// Require a PROXY protocol header on each connection.
	#[default]
	Strict,
	/// Accept connections with or without a PROXY protocol header.
	Optional,
}

#[apply(schema!)]
#[derive(Default, PartialEq, Eq)]
pub struct Proxy {
	/// PROXY protocol versions accepted from downstream clients.
	#[serde(default)]
	pub version: ProxyVersion,
	/// Whether downstream connections must include a PROXY protocol header.
	#[serde(default)]
	pub mode: ProxyMode,
}

#[apply(schema_enum!)]
pub enum ConnectMode {
	/// Reject HTTP CONNECT requests.
	Deny,
	/// Route HTTP CONNECT requests through normal route matching.
	Route,
	/// Treat HTTP CONNECT requests as tunnels.
	Tunnel,
}

#[apply(schema!)]
pub struct Connect {
	/// How downstream HTTP CONNECT requests are handled.
	pub mode: ConnectMode,
}

#[apply(schema!)]
pub struct NetworkAuthorization(
	/// CEL authorization rules for downstream network connections.
	pub crate::http::authorization::RuleSet,
);

#[derive(Debug, Clone, serde::Serialize)]
pub struct MetricsFieldsPolicy {
	/// Metric fields to add, computed from CEL expressions.
	#[serde(default, skip_serializing_if = "OrderedStringMap::is_empty")]
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
}

#[apply(schema!)]
pub struct AccessLogFields {
	/// Access log field names to remove.
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashSet<String>")
	)]
	#[serde(default, skip_serializing_if = "empty_string_set")]
	pub remove: Arc<FzHashSet<String>>,
	/// Access log fields to add, computed from CEL expressions.
	#[serde(default, skip_serializing_if = "OrderedStringMap::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
}

#[apply(schema_enum!)]
pub enum AccessLogPreset {
	/// Use the OTel-aligned built-in HTTP field set for stdout access logs.
	Otel,
}

#[apply(schema!)]
pub struct LoggingPolicy {
	/// Selects the built-in fields for stdout access logs.
	/// If unset, human-oriented legacy fields are used.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub preset: Option<AccessLogPreset>,
	/// CEL expression that decides whether a request is logged.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub filter: Option<Arc<cel::Expression>>,
	/// Access log fields to add, computed from CEL expressions.
	#[serde(default, skip_serializing_if = "OrderedStringMap::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
	/// Access log field names to remove.
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashSet<String>")
	)]
	#[serde(default, skip_serializing_if = "empty_string_set")]
	pub remove: Arc<FzHashSet<String>>,
	/// OTLP log export settings.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub otlp: Option<OtlpLoggingConfig>,
	/// Database-specific access log settings.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub database: Option<DatabaseLoggingConfig>,
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub access_log_policy: Option<Arc<super::agent::AccessLogPolicy>>,
}

#[apply(schema!)]
pub struct DatabaseLoggingConfig {
	/// LLM detail stored in the database. `metadata` stores request metadata, usage, timing, and
	/// cost without prompt or completion content in the dedicated payload table. `full`
	/// additionally captures and stores prompt and completion content there. When omitted, legacy
	/// behavior is preserved: content captured by CEL expressions is also stored in the payload.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub llm: Option<DatabaseLlmMode>,
	/// Database-only fields to add, computed from CEL expressions.
	#[serde(default, skip_serializing_if = "OrderedStringMap::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	pub add: Arc<OrderedStringMap<Arc<cel::Expression>>>,
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum DatabaseLlmMode {
	/// Store LLM metadata without prompt or completion content.
	#[default]
	Metadata,
	/// Store LLM metadata and prompt/completion content.
	Full,
}

impl LoggingPolicy {
	/// Initializes the shared `AccessLogPolicy` from the OTLP config, if present.
	/// Must be called after deserialization so the `OnceCell`-backed logger is
	/// shared across requests instead of being recreated each time.
	pub fn init_access_log_policy(&mut self) {
		if let Some(otlp_cfg) = &self.otlp {
			self.access_log_policy = Some(Arc::new(super::agent::AccessLogPolicy {
				config: otlp_cfg.clone(),
				logger: once_cell::sync::OnceCell::new(),
			}));
		}
	}
}

#[apply(schema!)]
pub struct OtlpRetryConfig {
	/// Maximum retry attempts after the initial export attempt. Defaults to 3.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_retries: Option<u32>,
	/// Delay before the first retry attempt. Defaults to 100ms.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub initial_delay: Option<Duration>,
	/// Maximum delay between retry attempts. Defaults to 1.6s.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub max_delay: Option<Duration>,
}

#[apply(schema!)]
pub struct OtlpLoggingConfig {
	/// Backend that receives OTLP logs and policies used when connecting to it.
	#[serde(flatten)]
	pub(super) target: SimpleBackendReferenceWithPolicies,
	/// CEL expression that decides whether a request is exported over OTLP.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub filter: Option<Arc<cel::Expression>>,
	/// OTLP-specific access log fields. If unset, the parent access log fields are used.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub fields: Option<AccessLogFields>,
	/// OTLP protocol used to export logs.
	#[serde(default)]
	pub protocol: super::agent::TracingProtocol,
	/// OTLP HTTP path used to export logs.
	#[serde(
		default = "default_logs_path",
		skip_serializing_if = "is_default_logs_path"
	)]
	pub path: String,
	/// Retry policy for export attempts. Unset keeps defaults (3 retries, 100ms-1.6s backoff).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub retry: Option<OtlpRetryConfig>,
	/// Timeout per export attempt. Defaults to 10s; overrides OTEL_EXPORTER_OTLP_LOGS_TIMEOUT when set.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub timeout: Option<Duration>,
	/// Maximum log records queued for export. Defaults to 2048.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_queue_size: Option<usize>,
}

fn default_logs_path() -> String {
	"/v1/logs".to_string()
}

fn is_default_logs_path(path: &str) -> bool {
	path == "/v1/logs"
}
