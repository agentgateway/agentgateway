#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt::{Debug, Display};
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::{fmt, io, str};

use agent_core::prelude::*;
use control::caclient::CaClient;
use hickory_resolver::config::{LookupIpStrategy, ResolverConfig, ResolverOpts};
use indexmap::IndexMap;
#[cfg(feature = "schema")]
pub use schemars::JsonSchema;
use serde::de::Visitor;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_with::serde_as;
pub use serdes::*;

use crate::store::Stores;
use crate::types::discovery::Identity;

pub mod a2a;
pub mod agentcore;
pub mod app;
pub mod aws;
pub mod cel;
pub mod client;
pub mod config;
pub mod config_store;
pub mod control;
pub mod crypto;
pub mod database;
pub mod http;
pub mod import;
pub mod json;
pub mod llm;
pub mod management;
pub mod mcp;
pub mod parse;
pub mod proxy;
pub mod resource_manager;
pub mod serdes;
pub mod state_manager;
pub mod store;
pub mod telemetry;
pub mod test_helpers;
pub mod transport;
pub mod types;
mod ui;
pub mod util;

use control::caclient;
use telemetry::{metrics, trc};

use crate::control::{AuthSource, RootCert};
use crate::telemetry::trc::Protocol;
use crate::types::agent::{ListenerTarget, PolicyTargetRef};

#[derive(serde::Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
/// NestedRawConfig represents a subset of the config that can be passed in. This is split out from static
/// and dynamic config
pub struct NestedRawConfig {
	config: Option<RawConfig>,
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct RawStandardAttributes {
	/// CEL expression used to populate the `agentgateway.user` request log attribute.
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub user: Option<String>,
	/// CEL expression used to populate the `agentgateway.group` request log attribute.
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub group: Option<String>,
	/// CEL expression identifying the session a request belongs to, exposed to CEL as `request.agent.session`.
	/// If unset, or if the expression fails, the session is detected from well-known agent headers
	/// such as `x-claude-code-session-id`. Return `null` to mark the request as having no session.
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub session: Option<String>,
}

/// Controls which IP address families the DNS resolver will query for
/// upstream (backend) connections.
///
///  Maps to hickory_resolver's `LookupIpStrategy` under the hood.
///
/// Can be set via the `DNS_LOOKUP_FAMILY` environment variable or the
/// `dns.lookupFamily` field in the config file.
///
/// See: <https://www.envoyproxy.io/docs/envoy/latest/api-v3/config/cluster/v3/cluster.proto#enum-config-cluster-v3-cluster-dnslookupfamily>
#[derive(serde::Deserialize, serde::Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub enum DnsLookupFamily {
	/// Query for both A and AAAA records in parallel and use all results.
	All,
	/// Automatically choose based on the `enable_ipv6` setting. When IPv6 is
	/// enabled this behaves like `V4Preferred`; otherwise `V4Only`.
	#[default]
	Auto,
	/// Query for both A and AAAA, but prefer IPv4 addresses when both are
	/// available.
	V4Preferred,
	/// Only query for A (IPv4) records.
	V4Only,
	/// Only query for AAAA (IPv6) records.
	V6Only,
}

impl DnsLookupFamily {
	pub fn from_env_str(s: &str) -> anyhow::Result<Self> {
		serde_json::from_value(serde_json::Value::String(s.to_owned()))
			.map_err(|e| anyhow::anyhow!("invalid DNS lookup family '{s}': {e}"))
	}

	/// Convert to hickory_resolver's `LookupIpStrategy`, using the
	/// `ipv6_enabled` flag to resolve the `Auto` case.
	pub fn to_lookup_strategy(self, ipv6_enabled: bool) -> LookupIpStrategy {
		match self {
			Self::All => LookupIpStrategy::Ipv4AndIpv6,
			Self::V4Preferred => LookupIpStrategy::Ipv4thenIpv6,
			Self::V4Only => LookupIpStrategy::Ipv4Only,
			Self::V6Only => LookupIpStrategy::Ipv6Only,
			Self::Auto => {
				if ipv6_enabled {
					LookupIpStrategy::Ipv4thenIpv6
				} else {
					LookupIpStrategy::Ipv4Only
				}
			},
		}
	}
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct RawDnsConfig {
	/// Controls which IP address families the DNS resolver will query for
	/// upstream connections.
	/// Accepted values: All, Auto, V4Preferred, V4Only, V6Only.
	/// Defaults to Auto (IPv4-only when enableIpv6 is false, both when true).
	lookup_family: Option<DnsLookupFamily>,

	/// Whether to enable EDNS0 (Extension Mechanisms for DNS) in the resolver.
	/// When `None`, the system-provided resolver setting is preserved.
	/// Can also be set via the `DNS_EDNS0` environment variable.
	edns0: Option<bool>,

	/// Maximum interval between DNS refreshes, regardless of the TTL returned by the server.
	/// Useful when upstream IPs change faster than their advertised TTL. Zero disables caching.
	#[serde(default, with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	max_ttl: Option<Duration>,
}

#[apply(schema_de!)]
#[derive(Default)]
// RawConfig represents the inputs a user can pass in. Config represents the internal representation of this.
pub struct RawConfig {
	/// Enable IPv6 address resolution and binding. Defaults to true.
	enable_ipv6: Option<bool>,

	/// DNS resolver settings.
	dns: Option<RawDnsConfig>,

	/// Local XDS path. If not specified, the current configuration file will be used.
	local_xds_path: Option<PathBuf>,

	/// Model cost catalog sources; entries are merged in order, with later entries taking precedence.
	model_catalog: Option<Vec<ModelCatalogSource>>,
	/// Primary database used by local runtime features. Request logs are also stored here unless
	/// `config.logging.database` sets its own `url` or `enabled: false`.
	database: Option<database::RawDatabaseConfig>,
	/// Controls whether UI-managed configuration is written to the config file or a DB overlay.
	storage: Option<RawStorageConfig>,
	/// Restricts which resource files configuration API validation and xDS backend TLS may use.
	/// The longest matching prefix wins. A tie goes to `deny`.
	file_access: Option<resource_manager::FileAccess>,

	/// Address of the Certificate Authority used to issue SPIFFE certificates.
	ca_address: Option<String>,
	/// Authentication token for communicating with the Certificate Authority.
	ca_auth_token: Option<String>,
	/// Address of the xDS control plane used for dynamic configuration.
	xds_address: Option<String>,
	/// Authentication token for communicating with the xDS control plane.
	xds_auth_token: Option<String>,
	/// Local SPIFFE Workload API configuration
	/// When set, listeners and backends may source their TLS identity from SPIFFE.
	spiffe: Option<RawSpiffeConfig>,
	/// Kubernetes namespace for this gateway instance.
	namespace: Option<String>,
	/// Name of this gateway. Required when xDS is configured.
	gateway: Option<String>,
	/// SPIFFE trust domain for this gateway.
	trust_domain: Option<String>,
	/// Comma-separated list of additional SPIFFE trust domains accepted on inbound HBONE
	/// connections. The local trust_domain is always implicitly included.
	additional_trust_domains: Option<String>,
	/// When true, skip SPIFFE trust-domain verification on inbound HBONE connections.
	skip_validate_trust_domain: Option<bool>,
	/// Elliptic curve for generated keys: the Certificate Authority CSR and dynamic CA leaf
	/// certificates. Defaults to P384.
	ecc_curve: Option<crate::control::caclient::EccCurve>,
	/// Kubernetes service account for this gateway, used in its SPIFFE identity.
	service_account: Option<String>,
	/// Identifier for the cluster this gateway runs in. Defaults to "Kubernetes".
	cluster_id: Option<String>,
	/// Network name for this gateway, used for locality-aware routing.
	network: Option<String>,

	/// Admin UI address in the format "ip:port", "localhost:port", "unix:/path/to/socket", or "off"
	admin_addr: Option<String>,
	/// Standard request log attributes populated for database-backed local runtime features.
	standard_attributes: Option<RawStandardAttributes>,
	/// Attribute names for request spans, OTLP access logs and the `otel` stdout access log
	/// preset. Defaults to `legacy`.
	///
	/// `latest` tracks OpenTelemetry semantic conventions v1.45.0 and GenAI semantic conventions
	/// v0.1.0. While those conventions are in Development status, `latest` follows them as they
	/// change, so a later release can rename attributes in `latest`.
	otel_attribute_names: Option<crate::telemetry::semconv::OtelAttributeNames>,
	/// Stats/metrics server address in the format "ip:port", "localhost:port", "unix:/path/to/socket", or "off"
	stats_addr: Option<String>,
	/// Histogram representation to collect. Native histograms are exposed only through the
	/// Prometheus protobuf format. Defaults to classic.
	#[serde(default)]
	histograms: HistogramMode,
	/// Readiness probe server address in the format "ip:port", "localhost:port", "unix:/path/to/socket", or "off"
	readiness_addr: Option<String>,

	/// Configuration for stateful session management
	session: Option<RawSession>,

	/// Gateway-wide settings for browser OIDC authentication.
	oidc: Option<RawOidc>,

	/// MCP gateway settings.
	mcp: Option<RawMcpConfig>,

	/// Additional request headers whose values should be redacted from trace and debug output.
	#[serde(default)]
	sensitive_headers: Vec<String>,

	/// Custom CEL functions available to all CEL expressions. These can define re-usable snippets that
	/// can be used in any expressions.
	/// Configure as a block string containing one or more definitions, for example:
	/// `customFunctions: |`
	/// `  isInternal() { request.headers["x-env"] == "internal" }`
	/// `  this.joined(prefix, parts...) { prefix + this + parts.join("") }`
	#[serde(default)]
	custom_functions: String,

	/// Maximum time to wait for connections to close gracefully during shutdown.
	#[serde(default, with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	connection_termination_deadline: Option<Duration>,
	/// Minimum time to allow for graceful connection termination. Defaults to zero.
	#[serde(default, with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	connection_min_termination_deadline: Option<Duration>,

	/// Number of worker threads for the async runtime. Accepts a number or a string such as "auto".
	worker_threads: Option<StringOrInt>,

	/// Distributed tracing configuration.
	tracing: Option<RawTracing>,
	/// Logging configuration, including filter, level, format, and custom fields.
	logging: Option<RawLogging>,
	/// Metrics configuration, including metric removal and custom fields.
	metrics: Option<RawMetrics>,

	/// Configuration for upstream connections, including keepalives, timeouts, and pooling.
	#[serde(default)]
	backend: BackendConfig,

	/// Configuration for calls the gateway makes on its own behalf, such as cloud provider credential
	/// fetches, JWKS fetches, OIDC discovery, and external authorization.
	#[serde(default)]
	callouts: CalloutConfig,

	#[serde(
		default,
		rename = "listener",
		deserialize_with = "removed::rename_listener"
	)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	_listener: serdes::RenamedField,

	/// HBONE (HTTP/2 CONNECT tunnel) protocol configuration.
	hbone: Option<RawHBONE>,
}

mod removed {
	use serde::Deserializer;

	use crate::serdes;

	pub fn rename_listener<'de, D: Deserializer<'de>>(
		d: D,
	) -> Result<serdes::RenamedField, D::Error> {
		serdes::renamed_field("listener", "frontendPolicies", d).map(|_| serdes::RenamedField)
	}
}

#[apply(schema!)]
pub struct BackendConfig {
	/// TCP keepalive configuration for upstream connections.
	#[serde(default)]
	keepalives: types::agent::KeepaliveConfig,
	/// Maximum time to wait when establishing a connection to an upstream. Defaults to 11 seconds.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::connect_timeout")]
	connect_timeout: Duration,
	/// The maximum duration to keep an idle connection alive.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::pool_idle_timeout")]
	pool_idle_timeout: Duration,
	/// The maximum number of connections allowed in the pool, per hostname. If set, this will limit
	/// the total number of connections kept alive to any given host.
	/// Note: excess connections will still be created, they will just not remain idle.
	/// If unset, there is no limit
	#[serde(default)]
	pool_max_size: Option<usize>,
	/// Interval between HTTP/2 PING frames sent to upstream connections for liveness detection.
	/// PINGs are sent even on idle connections to proactively evict dead connections from the pool.
	/// Disabled by default ("0s"). Note: many gRPC servers enforce a minimum ping interval
	/// and will reject connections that ping more frequently.
	#[serde(default, with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	h2_keepalive_interval: Duration,
	/// Timeout waiting for a PING ACK before considering the connection dead and closing it.
	/// Only applies when h2_keepalive_interval is set. Defaults to 5s.
	#[serde(default = "defaults::h2_keepalive_timeout", with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	h2_keepalive_timeout: Duration,
	/// Allow dynamic backends to connect to loopback and link-local addresses (such as cloud
	/// metadata servers). Disabled by default, as this lets requests reach services local to the
	/// gateway.
	#[serde(default)]
	allow_dynamic_loopback: bool,
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	dynamic_backend_blocked_cidrs: Vec<ipnet::IpNet>,
}

#[apply(schema!)]
#[derive(Default)]
pub struct CalloutConfig {
	/// HTTP proxy to tunnel callouts through. If unset, the `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
	/// and `NO_PROXY` environment variables are used.
	/// Callouts to backends with their own tunnel policy, Kubernetes services, and loopback or
	/// link-local addresses (such as cloud metadata servers) are sent directly.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub tunnel: Option<CalloutTunnel>,
}

#[apply(schema!)]
pub struct CalloutTunnel {
	/// URL of the proxy, for example `http://proxy.example.com:3128`.
	#[serde(with = "http_serde::uri")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub url: ::http::Uri,
	/// Destinations that bypass the proxy, using `NO_PROXY` syntax: hostnames (matching subdomains),
	/// IP addresses, CIDRs, or `*`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub no_proxy: Vec<String>,
}

#[derive(serde::Serialize, Clone, Debug, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DynamicCaCertCacheConfig {
	#[serde(with = "serde_dur")]
	pub ttl: Duration,
	pub capacity: usize,
	pub ecc_curve: control::caclient::EccCurve,
}

impl Default for DynamicCaCertCacheConfig {
	fn default() -> Self {
		Self {
			ttl: Duration::from_secs(300),
			capacity: 256,
			ecc_curve: Default::default(),
		}
	}
}

impl Default for BackendConfig {
	fn default() -> Self {
		crate::BackendConfig {
			keepalives: Default::default(),
			connect_timeout: defaults::connect_timeout(),
			pool_idle_timeout: defaults::pool_idle_timeout(),
			pool_max_size: None,
			h2_keepalive_interval: Duration::ZERO,
			h2_keepalive_timeout: defaults::h2_keepalive_timeout(),
			allow_dynamic_loopback: false,
			dynamic_backend_blocked_cidrs: defaults::dynamic_backend_blocked_cidrs(),
		}
	}
}

mod defaults {
	use std::time::Duration;

	pub fn connect_timeout() -> Duration {
		// Most systems use 10s. Using 11s makes timeouts from this setting distinguishable
		// from another layer's 10s timeout.
		Duration::from_secs(11)
	}
	pub fn pool_idle_timeout() -> Duration {
		Duration::from_secs(90)
	}
	pub fn h2_keepalive_timeout() -> Duration {
		Duration::from_secs(5)
	}
	pub fn dynamic_backend_blocked_cidrs() -> Vec<ipnet::IpNet> {
		[
			"0.0.0.0/8",
			"127.0.0.0/8",
			"169.254.0.0/16",
			"::/128",
			"::1/128",
			"fe80::/10",
			"fd20:ce::254/128",
			"fd00:ec2::254/128",
			"fd00:ec2::23/128",
		]
		.into_iter()
		.map(|cidr| cidr.parse().expect("default CIDR is valid"))
		.collect()
	}

	/// Semi-trusted, controller-configured gRPC services that return body mutations do not impose
	/// a message-size limit.
	///
	/// Tonic otherwise defaults to a 4 MiB receive limit, which is too small for services that may
	/// legitimately return buffered HTTP or MCP bodies.
	pub const GRPC_MAX_DECODING_MESSAGE_SIZE: usize = usize::MAX;

	pub fn tls_handshake_timeout() -> Duration {
		Duration::from_secs(15)
	}
	pub fn http1_idle_timeout() -> Duration {
		// Default to 10 minutes
		Duration::from_secs(60 * 10)
	}
}

#[apply(schema_de!)]
pub struct RawHBONE {
	/// HTTP/2 per-stream flow-control window size in bytes. Defaults to 4 MiB.
	window_size: Option<u32>,
	/// HTTP/2 connection-level flow-control window size in bytes. Defaults to 16 MiB.
	connection_window_size: Option<u32>,
	/// HTTP/2 maximum frame size in bytes. Defaults to 1 MiB.
	frame_size: Option<u32>,
	/// Maximum concurrent streams per pooled connection. Defaults to 100.
	pool_max_streams_per_conn: Option<u16>,
	/// Duration after which unused pooled connections are released.
	#[serde(default, with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pool_unused_release_timeout: Option<Duration>,
}

#[apply(schema_de!)]
pub struct RawSession {
	/// The AES-256-GCM key used to protect session tokens, for example generated via
	/// `openssl rand -hex 32`. Set to `disabled` to leave sessions unencrypted.
	/// Defaults to the contents of `/var/run/secrets/agentgateway/session-key/key` if that file
	/// exists; otherwise a key is generated when the config file or database is writable.
	#[cfg_attr(feature = "schema", schemars(with = "FileOrInline"))]
	#[serde(
		serialize_with = "ser_redact",
		deserialize_with = "crate::serdes::deser_watched_secret"
	)]
	key: secrecy::SecretString,
}

#[apply(schema_de!)]
pub struct RawOidc {
	/// The AES-256-GCM key used to protect browser OIDC session cookies, for example generated via
	/// `openssl rand -hex 32`. Required when an `oidc` policy is configured.
	/// Defaults to the contents of `/var/run/secrets/agentgateway/oidc-cookie-key/key` if that
	/// file exists.
	#[cfg_attr(feature = "schema", schemars(with = "FileOrInline"))]
	#[serde(
		serialize_with = "ser_redact",
		deserialize_with = "crate::serdes::deser_watched_secret"
	)]
	cookie_secret: secrecy::SecretString,
}

#[apply(schema_de!)]
pub struct RawMcpConfig {
	/// Time to live for MCP sessions before they are closed automatically. Defaults to 30 minutes.
	#[serde(default, with = "serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	session_ttl: Option<Duration>,
}

#[apply(schema_de!)]
pub struct RawTracing {
	/// OTLP collector endpoint URL for exporting traces.
	otlp_endpoint: Option<String>,
	/// HTTP headers to include on OTLP trace exports, such as authentication headers.
	#[serde(default)]
	headers: HashMap<String, String>,
	/// OTLP transport protocol: `grpc` or `http`.
	#[serde(default)]
	otlp_protocol: Protocol,
	/// Custom fields to add to or remove from trace spans.
	fields: Option<RawLoggingFields>,
	/// Expression to determine the amount of *random sampling*.
	/// Random sampling will initiate a new trace span if the incoming request does not have a trace already.
	/// This should evaluate to either a float between 0.0-1.0 (0-100%) or true/false.
	/// This defaults to 'false'.
	random_sampling: Option<StringBoolFloat>,
	/// Expression to determine the amount of *client sampling*.
	/// Client sampling determines whether to initiate a new trace span if the incoming request does have a trace already.
	/// This should evaluate to either a float between 0.0-1.0 (0-100%) or true/false.
	/// This defaults to 'true'.
	client_sampling: Option<StringBoolFloat>,
	/// OTLP path. Default is /v1/traces
	path: Option<String>,
}

#[apply(schema_de!)]
pub struct RawLogging {
	/// CEL expression that selects which requests are logged.
	filter: Option<String>,
	/// Custom fields to add to or remove from log entries.
	fields: Option<RawLoggingFields>,
	/// Log level: a single level (e.g. `info`), a comma-separated string of per-module levels (e.g. `info,agent_core=trace`), or a list of per-module levels (e.g. `[info, agent_core=trace]`).
	level: Option<RawLoggingLevel>,
	/// Log output format: `text` or `json`.
	format: Option<LoggingFormat>,
	/// Request log database. When omitted (or null), request logs are stored in `config.database`
	/// if it is set. Set `enabled: false` to turn off request log storage.
	database: Option<RawLoggingDatabase>,
}

/// Request log database. Without a `url`, request logs are stored in `config.database`.
#[apply(schema_de!)]
#[cfg_attr(
	feature = "schema",
	// A disabled store's settings are ignored, so these rules apply only when enabled is not false:
	// a url must not be blank, a pool size must be positive, and a non-null pool size requires a
	// non-null url.
	schemars(extend(
		"if" = {"properties": {"enabled": {"const": false}}, "required": ["enabled"]},
		"else" = {
			"properties": {"url": {"pattern": "\\S"}, "maxConnections": {"minimum": 1}},
			"if": {"properties": {"maxConnections": {"type": "integer"}}, "required": ["maxConnections"]},
			"then": {"properties": {"url": {"type": ["string", "object"]}}, "required": ["url"]}
		}
	))
)]
pub struct RawLoggingDatabase {
	/// Store request logs in a database. When omitted, request logs are stored if either `url` or
	/// `config.database.url` is set, and otherwise not. When true, one of them is required. When
	/// false, no request log store is started, even if `config.database` is set.
	enabled: Option<bool>,
	/// Connection URL for the request log database. A postgres:// or postgresql:// URL uses Postgres; any other value is treated as a SQLite database.
	/// A file is read once at startup.
	/// Defaults to `config.database`.
	url: Option<FileOrInline>,
	/// Username for a Postgres `url` that does not contain credentials. Can only be set together with
	/// `url`.
	/// A file is read once at startup.
	username: Option<FileOrInline>,
	/// Password for `username`. Surrounding whitespace is trimmed.
	/// A file is read once at startup.
	password: Option<FileOrInline>,
	/// Maximum number of connections to open in this database's connection pool. Defaults to 5.
	/// Can only be set together with `url`. Without a `url`, the `config.database` pool and its limit
	/// are used. With a `url`, the pool is shared only when its connection settings match
	/// `config.database`.
	max_connections: Option<u32>,
}

impl RawLoggingDatabase {
	/// The explicitly configured connection, if `url` is set.
	fn connection(&self) -> Option<database::RawDatabaseConfig> {
		self.url.as_ref().map(|url| database::RawDatabaseConfig {
			url: url.clone(),
			username: self.username.clone(),
			password: self.password.clone(),
			max_connections: self.max_connections,
		})
	}
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct RawStorageConfig {
	#[serde(default)]
	mode: ConfigStoreMode,
}

#[apply(schema!)]
#[derive(Default, Eq, PartialEq, Copy)]
pub enum ConfigStoreMode {
	/// Store all UI-managed configuration in the local config file.
	#[default]
	File,
	/// Read a file baseline and store UI-managed overlay resources in the configured database.
	Hybrid,
	/// Disallow write operations to the config from the UI
	ReadOnly,
}

#[apply(schema_de!)]
#[serde(untagged)]
pub enum RawLoggingLevel {
	Single(String),
	List(Vec<String>),
}

#[apply(schema!)]
#[derive(Default, Eq, PartialEq)]
pub enum LoggingFormat {
	#[default]
	Text,
	Json,
}

#[apply(schema!)]
#[derive(Default, Copy, Eq, PartialEq)]
pub enum HistogramMode {
	/// Collect classic histogram buckets only.
	#[default]
	Classic,
	/// Collect native histogram buckets only.
	Native,
	/// Collect both classic and native histogram buckets.
	Both,
}

#[apply(schema_de!)]
pub struct RawMetrics {
	/// Metric names to exclude from collection.
	#[serde(default)]
	remove: Vec<String>,
	/// Custom fields to add to all metrics. Values are not bounded; each distinct value creates a
	/// new time series.
	fields: Option<RawMetricFields>,
}

#[apply(schema_de!)]
pub struct RawMetricFields {
	/// Map of field name to a CEL expression that computes the value to add to metrics.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	add: IndexMap<String, String>,
}

#[apply(schema_de!)]
pub struct RawLoggingFields {
	/// Field names to remove from log entries.
	#[serde(default)]
	remove: Vec<String>,
	/// Map of field name to a CEL expression that computes the value to add to logs.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, String>")
	)]
	add: IndexMap<String, String>,
}

#[apply(schema_de!)]
pub struct RawSpiffeConfig {
	/// SPIFFE Workload API Endpoint (e.g. `unix:///run/spire/agent.sock`).
	endpoint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StringOrInt(String);

impl<'de> Deserialize<'de> for StringOrInt {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		struct StringOrIntVisitor();

		impl Visitor<'_> for StringOrIntVisitor {
			type Value = StringOrInt;

			fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
				formatter.write_str("string or int")
			}

			fn visit_str<E>(self, value: &str) -> Result<StringOrInt, E>
			where
				E: de::Error,
			{
				Ok(StringOrInt(value.to_owned()))
			}

			fn visit_i64<E>(self, value: i64) -> Result<StringOrInt, E> {
				Ok(StringOrInt(value.to_string()))
			}

			fn visit_u64<E>(self, value: u64) -> Result<StringOrInt, E> {
				Ok(StringOrInt(value.to_string()))
			}
		}

		deserializer.deserialize_any(StringOrIntVisitor())
	}
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for StringOrInt {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"StringOrInt".into()
	}

	fn schema_id() -> std::borrow::Cow<'static, str> {
		"StringOrInt".into()
	}

	fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		schemars::json_schema!({
			"type": ["string", "integer"]
		})
	}
}

#[derive(Clone, Debug)]
pub struct StringBoolFloat(String);

impl<'de> Deserialize<'de> for StringBoolFloat {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		struct StringBoolFloatVisitor();

		impl Visitor<'_> for StringBoolFloatVisitor {
			type Value = StringBoolFloat;

			fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
				formatter.write_str("string, bool, float, or int")
			}

			fn visit_str<E>(self, value: &str) -> Result<StringBoolFloat, E> {
				Ok(StringBoolFloat(value.to_owned()))
			}

			fn visit_f64<E>(self, value: f64) -> Result<StringBoolFloat, E> {
				Ok(StringBoolFloat(value.to_string()))
			}

			fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
				Ok(StringBoolFloat(v.to_string()))
			}

			fn visit_i64<E>(self, value: i64) -> Result<StringBoolFloat, E> {
				Ok(StringBoolFloat(value.to_string()))
			}

			fn visit_u64<E>(self, value: u64) -> Result<StringBoolFloat, E> {
				Ok(StringBoolFloat(value.to_string()))
			}
		}

		deserializer.deserialize_any(StringBoolFloatVisitor())
	}
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for StringBoolFloat {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"StringBoolFloat".into()
	}

	fn schema_id() -> std::borrow::Cow<'static, str> {
		"StringBoolFloat".into()
	}

	fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		schemars::json_schema!({
			"type": ["string", "number", "boolean"]
		})
	}
}

#[serde_as]
#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
	pub ipv6_enabled: bool,
	pub network: Strng,
	/// How the gateway discovers its own workload for locality-aware load balancing.
	/// `None` disables locality filtering — any LoadBalancer config on services is ignored.
	pub self_identity: Option<types::discovery::SelfIdentitySource>,
	#[serde(with = "serde_dur")]
	pub termination_max_deadline: Duration,
	#[serde(with = "serde_dur")]
	pub termination_min_deadline: Duration,
	/// Specify the number of worker threads the Tokio Runtime will use.
	pub num_worker_threads: usize,
	pub admin_addr: Address,
	pub admin_ui_enabled: bool,
	pub stats_addr: Address,
	pub histograms: HistogramMode,
	pub readiness_addr: Address,
	// For waypoint identification
	pub self_addr: Option<types::discovery::WaypointIdentity>,
	pub hbone: Arc<agent_hbone::Config>,
	/// XDS address to use. If unset, XDS will not be used.
	pub xds: XDSConfig,
	pub ca: Option<caclient::Config>,
	/// Connection to the local SPIFFE Workload API, enabling SPIFFE-sourced TLS on binds.
	pub spiffe: Option<control::spiffe::Config>,

	pub tracing: Option<trc::DeprecatedConfig>,
	pub metrics: crate::telemetry::log::MetricsConfig,
	pub logging: crate::telemetry::log::Config,
	pub database: Option<database::DatabaseConfig>,
	pub storage: StorageConfig,
	pub file_access: resource_manager::FileAccess,
	#[serde_as(as = "Vec<serde_with::DisplayFromStr>")]
	pub sensitive_headers: Vec<::http::HeaderName>,

	pub dns: client::Config,
	pub proxy_metadata: ProxyMetadata,
	pub threading_mode: ThreadingMode,
	pub session_encoder: http::sessionpersistence::Encoder,
	/// True when neither SESSION_KEY nor config.session.key is set, so a key may be generated.
	#[serde(skip)]
	pub session_key_unset: bool,
	/// Runtime cookie/session crypto for browser OIDC flows.
	pub oidc_cookie_encoder: Option<http::sessionpersistence::Encoder>,
	/// Handle for tasks/spans emitted on the admin runtime.
	#[serde(skip)]
	pub admin_runtime_handle: Option<tokio::runtime::Handle>,
	/// Process-wide budget policy used by standalone configuration.
	#[serde(skip)]
	pub budget_policy: Arc<http::budget::BudgetPolicy>,
	/// Tracks standalone config reload outcomes so the admin API can report the
	/// configuration the runtime is actually running, even when a newer config
	/// was rejected.
	#[serde(skip)]
	pub config_reload_status: Arc<ConfigReloadStatus>,

	pub backend: BackendConfig,
	pub callouts: CalloutConfig,
	pub mcp: McpConfig,
	pub dynamic_ca_cert_cache: DynamicCaCertCacheConfig,
	pub model_catalog: ModelCatalogConfig,
}

#[derive(serde::Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCatalogConfig {
	pub sources: Vec<ModelCatalogSource>,
}

#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StorageConfig {
	pub mode: ConfigStoreMode,
}

type ReloadWaiters = Vec<tokio::sync::oneshot::Sender<Result<(), String>>>;

/// Tracks the latest standalone reload outcome for `/api/runtime` and the
/// config writes waiting for the next local reload to complete.
#[derive(Debug, Default)]
pub struct ConfigReloadStatus {
	waiters: tokio::sync::Mutex<ReloadWaiters>,
	state: std::sync::RwLock<ConfigReloadState>,
}

#[derive(Debug, Default)]
struct ConfigReloadState {
	config: Option<types::local::RuntimeConfigInfo>,
	last_error: Option<String>,
}

impl ConfigReloadStatus {
	/// Error of the most recent failed reload, if any.
	pub fn last_error(&self) -> Option<String> {
		self.state.read().unwrap().last_error.clone()
	}

	fn record_success(&self, config: types::local::RuntimeConfigInfo) {
		*self.state.write().unwrap() = ConfigReloadState {
			config: Some(config),
			last_error: None,
		};
	}

	fn record_failure(&self, error: String) {
		self.state.write().unwrap().last_error = Some(error);
	}
}

/// A source of model cost catalog data.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(untagged)]
pub enum ModelCatalogSource {
	File {
		/// Path to a file on disk containing the model cost catalog.
		file: PathBuf,
	},
	Inline {
		/// Model cost catalog provided inline as a string.
		inline: String,
	},
	InlineCatalog {
		/// Model cost catalog provided inline as structured data.
		inline: llm::catalog::Catalog,
	},
}

#[apply(schema!)]
pub struct McpConfig {
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub session_ttl: Duration,
}

impl Config {
	pub fn gateway(&self) -> ListenerTarget {
		ListenerTarget {
			gateway_name: self.xds.gateway.clone(),
			gateway_namespace: self.xds.namespace.clone(),
			listener_name: None,
			port: None,
		}
	}
	pub fn gateway_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Gateway {
			gateway_name: self.xds.gateway.as_ref(),
			gateway_namespace: self.xds.namespace.as_ref(),
			listener_name: None,
			port: None,
		}
	}
	pub fn gateway_port_ref(&self, port: u16) -> PolicyTargetRef {
		PolicyTargetRef::Gateway {
			gateway_name: self.xds.gateway.as_ref(),
			gateway_namespace: self.xds.namespace.as_ref(),
			listener_name: None,
			port: Some(port),
		}
	}
}

#[derive(serde::Serialize, Copy, PartialOrd, PartialEq, Eq, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum ThreadingMode {
	#[default]
	Multithreaded,
	// Experimental; do not use beyond testing
	ThreadPerCore,
}

#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct XDSConfig {
	/// XDS address to use. If unset, XDS will not be used.
	pub address: Option<String>,
	pub auth: AuthSource,
	pub ca_cert: RootCert,
	/// Additional headers sent with every xDS request.
	#[serde(serialize_with = "crate::serdes::ser_sensitive_header_vec")]
	pub headers: Vec<(String, String)>,
	pub namespace: Strng,
	pub gateway: Strng,

	pub local_config: Option<ConfigSource>,
}

#[derive(Clone, Debug)]
pub enum ConfigSource {
	File(PathBuf),
	Static(Bytes),
}

impl Serialize for ConfigSource {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		match self {
			ConfigSource::File(name) => serializer.serialize_str(&name.to_string_lossy()),
			ConfigSource::Static(_) => serializer.serialize_str("static"),
		}
	}
}

impl ConfigSource {
	pub async fn read_to_string(&self) -> anyhow::Result<String> {
		Ok(match self {
			ConfigSource::File(path) => fs_err::tokio::read_to_string(path).await?,
			ConfigSource::Static(data) => std::str::from_utf8(data).map(|s| s.to_string())?,
		})
	}
}

#[derive(Debug, Clone)]
pub struct ProxyInputs {
	pub cfg: Arc<Config>,
	pub stores: Stores,

	pub upstream: client::Client,

	pub metrics: Arc<metrics::Metrics>,
	pub model_catalog: Arc<llm::catalog::ModelCatalog>,

	pub admin: Option<management::admin::AdminService>,
	pub stats: Option<management::metrics_server::MetricsService>,
	pub mcp_state: mcp::App,
	pub ca: Option<Arc<CaClient>>,
	pub spiffe: Option<Arc<control::spiffe::SpiffeClient>>,
	pub admission: Arc<proxy::admission::AdmissionRegistry>,
}

impl ProxyInputs {
	/// Create a new `ProxyInputs` for embedding agentgateway as a library.
	///
	/// This constructor is intended for use cases where the gateway is embedded
	/// directly into another application, bypassing [`app::run`] which creates
	/// its own admin servers, signal handlers, and XDS state management.
	#[allow(clippy::too_many_arguments)]
	pub fn new(
		cfg: Arc<Config>,
		stores: Stores,
		upstream: client::Client,
		metrics: Arc<metrics::Metrics>,
		mcp_state: mcp::App,
		model_catalog: Option<llm::catalog::ModelCatalog>,
		ca: Option<Arc<CaClient>>,
		spiffe: Option<Arc<control::spiffe::SpiffeClient>>,
	) -> Self {
		Self {
			cfg,
			stores,
			upstream,
			metrics,
			model_catalog: Arc::new(model_catalog.unwrap_or_default()),
			admin: None,
			stats: None,
			mcp_state,
			ca,
			spiffe,
			admission: Default::default(),
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
// Address is a management listener address. It may bind TCP, bind localhost on
// both IPv4 and IPv6, bind a Unix domain socket, or disable the listener.
pub enum Address {
	// Do not bind this listener.
	Off,
	// Bind to localhost (dual stack) on a specific port
	// (ipv6_enabled, port)
	Localhost(bool, u16),
	// Bind to an explicit IP/port
	SocketAddr(SocketAddr),
	// Bind to a Unix domain socket.
	UnixSocket(PathBuf),
}

impl Display for Address {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Address::Off => write!(f, "off"),
			Address::Localhost(_, port) => write!(f, "localhost:{port}"),
			Address::SocketAddr(s) => write!(f, "{s}"),
			Address::UnixSocket(path) => write!(f, "unix:{}", path.display()),
		}
	}
}

impl IntoIterator for Address {
	type Item = SocketAddr;
	type IntoIter = <Vec<std::net::SocketAddr> as IntoIterator>::IntoIter;

	fn into_iter(self) -> Self::IntoIter {
		match self {
			Address::Off | Address::UnixSocket(_) => vec![].into_iter(),
			Address::Localhost(ipv6_enabled, port) => {
				if ipv6_enabled {
					vec![
						SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
						SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
					]
					.into_iter()
				} else {
					vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)].into_iter()
				}
			},
			Address::SocketAddr(s) => vec![s].into_iter(),
		}
	}
}

impl Address {
	fn new(ipv6_enabled: bool, s: &str) -> anyhow::Result<Self> {
		if s == "off" {
			Ok(Address::Off)
		} else if let Some(path) = s.strip_prefix("unix:") {
			if path.trim().is_empty() {
				anyhow::bail!("unix socket path must not be empty")
			}
			Ok(Address::UnixSocket(PathBuf::from(path)))
		} else if s.starts_with("localhost:") {
			let (_host, ports) = s.split_once(':').expect("already checked it has a :");
			let port: u16 = ports.parse()?;
			Ok(Address::Localhost(ipv6_enabled, port))
		} else {
			Ok(Address::SocketAddr(s.parse()?))
		}
	}

	pub fn port(&self) -> u16 {
		match self {
			Address::Off | Address::UnixSocket(_) => 0,
			Address::Localhost(_, port) => *port,
			Address::SocketAddr(s) => s.port(),
		}
	}

	/// The port when bound on all interfaces, which is what a meshed caller could reach.
	pub fn wildcard_port(&self) -> Option<u16> {
		match self {
			Address::SocketAddr(s) if s.ip().is_unspecified() => Some(s.port()),
			_ => None,
		}
	}

	// with_ipv6 unconditionally overrides the IPv6 setting for the address
	pub fn with_ipv6(self, ipv6: bool) -> Self {
		match self {
			Address::Localhost(_, port) => Address::Localhost(ipv6, port),
			x => x,
		}
	}

	// maybe_downgrade_ipv6 updates the V6 setting, ONLY if the address was already V6
	pub fn maybe_downgrade_ipv6(self, updated_v6: bool) -> Self {
		match self {
			Address::Localhost(true, port) => Address::Localhost(updated_v6, port),
			x => x,
		}
	}
}

const IPV6_DISABLED_LO: &str = "/proc/sys/net/ipv6/conf/lo/disable_ipv6";

fn read_sysctl(key: &str) -> io::Result<String> {
	let mut file = File::open(key)?;
	let mut data = String::new();
	file.read_to_string(&mut data)?;
	Ok(data.trim().to_string())
}

pub fn ipv6_enabled_on_localhost() -> io::Result<bool> {
	read_sysctl(IPV6_DISABLED_LO).map(|s| s != "1")
}

#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyMetadata {
	pub instance_ip: Option<String>,
	pub pod_name: String,
	pub pod_namespace: String,
	pub node_name: String,
	pub role: String,
	pub node_id: String,
}
