use std::cmp;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::spiffe::TrustDomain;
use anyhow::anyhow;
use hashbrown::Equivalent;
use heck::ToSnakeCase;
use once_cell::sync::Lazy;
use prometheus_client::encoding::EncodeLabelValue;
use regex::Regex;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::danger::ClientCertVerifier;
use rustls_pki_types::pem::{PemObject, SectionKind};
use secrecy::SecretString;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::control::caclient::CaClient;
use crate::control::spiffe::{SpiffeClient, normalize_trust_domains};
use crate::http::auth::{BackendAuth, BackendAuthCredential, BackendAuthKind};
use crate::http::authorization::RuleSet;
use crate::http::backendtls::ResolvedBackendTLS;
use crate::http::ext_proc::GrpcReferenceChannel;
use crate::http::{
	HeaderOrPseudo, HeaderValue, ext_authz, ext_proc, filters, health, remoteratelimit, retry,
	timeout,
};
use crate::mcp::{FailureMode, McpAuthorization};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::store::RequestPolicy;
use crate::telemetry::log::OrderedStringMap;
use crate::transport::tls;
use crate::types::discovery::{NamespacedHostname, Service};
use crate::types::local::{InternalBackend, SimpleLocalBackend, TargetOrUri};
use crate::types::{agent, backend, frontend};
use crate::{apply, *};

#[apply(schema_ser_schema!)]
#[derive(Eq, PartialEq)]
pub struct Bind {
	pub key: BindKey,
	pub address: SocketAddr,
	pub protocol: BindProtocol,
	pub tunnel_protocol: TunnelProtocol,
	/// Controls whether this bind opens an OS listener socket.
	/// `standard` (default) binds the `address`; `internal` does not bind a socket and is only
	/// reachable via in-process routing (e.g. CONNECT tunnel re-entry by other listeners).
	pub mode: BindMode,
}

impl Bind {
	/// An internal bind with no concrete port (address port 0) acts as the wildcard fallback:
	/// it handles CONNECT re-entry for any destination port that no other bind matches by port.
	pub fn is_wildcard(&self) -> bool {
		self.mode == BindMode::Internal && self.address.port() == 0
	}
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BindSnapshot {
	#[cfg_attr(feature = "schema", schemars(flatten))]
	pub bind: Arc<Bind>,
	pub listeners: Arc<ListenerSet>,
}

impl Serialize for BindSnapshot {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		let mut snapshot = serializer.serialize_struct("BindSnapshot", 6)?;
		snapshot.serialize_field("key", &self.key)?;
		snapshot.serialize_field("address", &self.address)?;
		snapshot.serialize_field("protocol", &self.protocol)?;
		snapshot.serialize_field("tunnelProtocol", &self.tunnel_protocol)?;
		snapshot.serialize_field("mode", &self.mode)?;
		snapshot.serialize_field("listeners", &self.listeners)?;
		snapshot.end()
	}
}

impl BindSnapshot {
	pub fn new(bind: Bind, listeners: ListenerSet) -> Self {
		Self {
			bind: Arc::new(bind),
			listeners: Arc::new(listeners),
		}
	}
}

impl std::ops::Deref for BindSnapshot {
	type Target = Bind;

	fn deref(&self) -> &Self::Target {
		&self.bind
	}
}

impl std::ops::DerefMut for BindSnapshot {
	fn deref_mut(&mut self) -> &mut Self::Target {
		Arc::make_mut(&mut self.bind)
	}
}

pub type BindKey = Strng;

#[apply(schema_ser_schema!)]
#[derive(Default)]
pub struct Listener {
	pub key: ListenerKey,
	// User facing name
	#[serde(flatten)]
	pub name: ListenerName,

	/// Can be a wildcard
	pub hostname: Strng,
	pub protocol: ListenerProtocol,
	/// Gateway phase traffic policies applied to all requests on the listener.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub inline_policies: Vec<TrafficPolicy>,
	/// If set, the listener's configuration is invalid, and every request on it fails.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<Strng>,
}

impl Listener {
	/// Reports whether the parts of the listener that affect how it is served are equal.
	/// Inline policies and the error are excluded: they are resolved per request, so changing them
	/// must not restart the serving listener.
	pub fn serving_eq(&self, other: &Self) -> bool {
		self.key == other.key
			&& self.name == other.name
			&& self.hostname == other.hostname
			&& self.protocol == other.protocol
	}

	pub fn matches(&self, hostname: &str) -> bool {
		let own = trim_root_dot(&self.hostname);
		let hostname = trim_root_dot(hostname);
		own.eq_ignore_ascii_case(hostname)
			|| own.is_empty()
			|| (own.starts_with("*") && ends_with_ignore_ascii_case(hostname, &own[1..]))
	}
}

/// `example.com.` and `example.com` name the same host, so matching ignores the final dot.
fn trim_root_dot(hostname: &str) -> &str {
	hostname.strip_suffix('.').unwrap_or(hostname)
}

fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
	s.len() >= suffix.len()
		&& s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

type Alpns = Vec<Vec<u8>>;

#[derive(Debug, Clone, Eq, PartialEq)]
struct ServerTlsInputs {
	cert_pem: Vec<u8>,
	key_pem: Vec<u8>,
	// If present, require and verify client certificates using these roots.
	root_pem: Option<Vec<u8>>,
	// If true, request client certs but allow absent or invalid certs as insecure fallback.
	allow_insecure_mtls: bool,
	// Default ALPNs configured at creation time.
	default_alpns: Alpns,
	// Default cipher suites configured at creation time.
	default_cipher_suites: Vec<crate::transport::tls::CipherSuite>,
	// Default key exchange groups configured at creation time.
	default_key_exchange_groups: Vec<crate::transport::tls::KeyExchangeGroup>,
	dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ServerTlsProfileKey {
	alpns: Alpns,
	min_version: Option<TLSVersion>,
	max_version: Option<TLSVersion>,
	// Order-sensitive: we intentionally preserve user-provided cipher suite ordering.
	cipher_suites: Vec<crate::transport::tls::CipherSuite>,
	key_exchange_groups: Vec<crate::transport::tls::KeyExchangeGroup>,
}

impl frontend::TLS {
	/// Fast path: no overrides
	fn is_fast_path(&self) -> bool {
		// empty list is the same as no overrides
		let no_cipher_suite_override = self
			.cipher_suites
			.as_deref()
			.is_none_or(|suites| suites.is_empty());

		self.alpn.is_none()
			&& self.min_version.is_none()
			&& self.max_version.is_none()
			&& self
				.key_exchange_groups
				.as_deref()
				.is_none_or(|groups| groups.is_empty())
			&& no_cipher_suite_override
	}

	fn server_tls_profile_key(&self, inputs: &ServerTlsInputs) -> ServerTlsProfileKey {
		let alpns = self
			.alpn
			.clone()
			.unwrap_or_else(|| inputs.default_alpns.clone());
		let min_version = self.min_version.map(Into::into);
		let max_version = self.max_version.map(Into::into);
		let cipher_suites = self
			.cipher_suites
			.clone()
			.filter(|suites| !suites.is_empty())
			.unwrap_or_else(|| inputs.default_cipher_suites.clone());
		let key_exchange_groups = self
			.key_exchange_groups
			.clone()
			.filter(|groups| !groups.is_empty())
			.unwrap_or_else(|| inputs.default_key_exchange_groups.clone());
		ServerTlsProfileKey {
			alpns,
			min_version,
			max_version,
			cipher_suites,
			key_exchange_groups,
		}
	}
}

#[derive(Debug, Clone)]
pub struct ServerTLSConfig {
	source: ServerTlsCertificateSource,
	/// Cached base config (built from `inputs` using defaults). Kept for fast path when no overrides
	/// are requested.
	base_config: Option<Arc<ServerConfig>>,
	/// Original inputs required to rebuild a fresh `ServerConfig` for a given profile.
	inputs: Option<Arc<ServerTlsInputs>>,
	/// Original strict verifier used when ALLOW_INSECURE_FALLBACK is enabled.
	insecure_fallback_verifier: Option<Arc<dyn ClientCertVerifier>>,
	per_profile_config: Arc<RwLock<HashMap<ServerTlsProfileKey, Arc<ServerConfig>>>>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum ServerTlsCertificateSource {
	Static,
	DynamicCa,
	IstioWorkload {
		mtls: bool,
		default_alpns: Alpns,
	},
	Spiffe {
		default_alpns: Alpns,
		/// Federated trust domains (beyond the gateway's own) whose client SVIDs this listener
		/// accepts; the local trust domain is always implicit.
		additional_trust_domains: Vec<TrustDomain>,
	},
}

impl Eq for ServerTLSConfig {}
impl PartialEq for ServerTLSConfig {
	fn eq(&self, other: &Self) -> bool {
		self.source == other.source && self.inputs == other.inputs
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelValue)]
#[allow(non_camel_case_types)]
pub enum TLSVersion {
	TLS_V1_0,
	TLS_V1_1,
	TLS_V1_2,
	TLS_V1_3,
}

impl ServerTLSConfig {
	pub fn new(config: Arc<ServerConfig>) -> Self {
		Self {
			source: ServerTlsCertificateSource::Static,
			base_config: Some(config),
			inputs: None,
			insecure_fallback_verifier: None,
			per_profile_config: Arc::new(Default::default()),
		}
	}

	pub fn from_pem(
		cert_pem: Vec<u8>,
		key_pem: Vec<u8>,
		root_pem: Option<Vec<u8>>,
		default_alpns: Alpns,
	) -> anyhow::Result<Self> {
		Self::from_pem_with_profile(
			cert_pem,
			key_pem,
			root_pem,
			default_alpns,
			None,
			None,
			None,
			None,
			false,
		)
	}

	#[allow(clippy::too_many_arguments)]
	pub fn from_pem_with_profile(
		cert_pem: Vec<u8>,
		key_pem: Vec<u8>,
		root_pem: Option<Vec<u8>>,
		default_alpns: Alpns,
		min_version: Option<TLSVersion>,
		max_version: Option<TLSVersion>,
		cipher_suites: Option<Vec<crate::transport::tls::CipherSuite>>,
		key_exchange_groups: Option<Vec<crate::transport::tls::KeyExchangeGroup>>,
		allow_insecure_mtls: bool,
	) -> anyhow::Result<Self> {
		let inputs = Arc::new(ServerTlsInputs {
			cert_pem,
			key_pem,
			root_pem,
			allow_insecure_mtls,
			default_alpns,
			default_cipher_suites: cipher_suites.clone().unwrap_or_default(),
			default_key_exchange_groups: key_exchange_groups.clone().unwrap_or_default(),
			dynamic_ca_cert_cache: Default::default(),
		});
		let suites = cipher_suites.as_deref().filter(|s| !s.is_empty());
		let groups = key_exchange_groups.as_deref().filter(|g| !g.is_empty());
		let (base, insecure_fallback_verifier) = Self::build_server_config(
			&inputs,
			None,
			min_version,
			max_version,
			suites.unwrap_or(&[]),
			groups.unwrap_or(&[]),
		)?;
		Ok(Self {
			source: ServerTlsCertificateSource::Static,
			base_config: Some(Arc::new(base)),
			inputs: Some(inputs),
			insecure_fallback_verifier,
			per_profile_config: Arc::new(Default::default()),
		})
	}

	#[allow(clippy::too_many_arguments)]
	pub fn dynamic_ca_with_profile(
		ca_cert_pem: Vec<u8>,
		ca_key_pem: Vec<u8>,
		default_alpns: Vec<Vec<u8>>,
		min_version: Option<TLSVersion>,
		max_version: Option<TLSVersion>,
		cipher_suites: Option<Vec<crate::transport::tls::CipherSuite>>,
		key_exchange_groups: Option<Vec<crate::transport::tls::KeyExchangeGroup>>,
		dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
	) -> anyhow::Result<Self> {
		let inputs = Arc::new(ServerTlsInputs {
			cert_pem: ca_cert_pem,
			key_pem: ca_key_pem,
			root_pem: None,
			allow_insecure_mtls: false,
			default_alpns,
			default_cipher_suites: cipher_suites.clone().unwrap_or_default(),
			default_key_exchange_groups: key_exchange_groups.clone().unwrap_or_default(),
			dynamic_ca_cert_cache,
		});
		let suites = cipher_suites.as_deref().filter(|s| !s.is_empty());
		let groups = key_exchange_groups.as_deref().filter(|g| !g.is_empty());
		let base = crate::types::dynamic_ca_cert::build_dynamic_ca_server_config(
			&inputs.cert_pem,
			&inputs.key_pem,
			None,
			&inputs.default_alpns,
			min_version,
			max_version,
			suites.unwrap_or(&[]),
			groups.unwrap_or(&[]),
			&inputs.dynamic_ca_cert_cache,
		)?;
		Ok(Self {
			source: ServerTlsCertificateSource::DynamicCa,
			base_config: Some(Arc::new(base)),
			inputs: Some(inputs),
			insecure_fallback_verifier: None,
			per_profile_config: Arc::new(Default::default()),
		})
	}

	/// new_invalid returns a ServerTLSConfig that always rejects connections
	pub fn new_invalid() -> Self {
		Self {
			source: ServerTlsCertificateSource::Static,
			base_config: None,
			inputs: None,
			insecure_fallback_verifier: None,
			per_profile_config: Arc::new(Default::default()),
		}
	}

	pub fn istio_workload(mtls: bool, default_alpns: Alpns) -> Self {
		Self {
			source: ServerTlsCertificateSource::IstioWorkload {
				mtls,
				default_alpns,
			},
			base_config: None,
			inputs: None,
			insecure_fallback_verifier: None,
			per_profile_config: Arc::new(Default::default()),
		}
	}

	/// Serving identity sourced from the SPIFFE Workload API
	pub fn spiffe(default_alpns: Alpns, additional_trust_domains: Vec<String>) -> Self {
		Self {
			source: ServerTlsCertificateSource::Spiffe {
				default_alpns,
				additional_trust_domains: normalize_trust_domains(&additional_trust_domains),
			},
			base_config: None,
			inputs: None,
			insecure_fallback_verifier: None,
			per_profile_config: Arc::new(Default::default()),
		}
	}

	/// config_for returns the appropriate config for the requested ALPN
	/// If none is return, it means the certificates were invalid.
	pub async fn config_for(
		&self,
		tls: Option<&frontend::TLS>,
		ca: Option<&Arc<CaClient>>,
		spiffe: Option<&Arc<SpiffeClient>>,
	) -> anyhow::Result<Arc<ServerConfig>> {
		if let ServerTlsCertificateSource::IstioWorkload {
			mtls,
			default_alpns,
		} = &self.source
		{
			let ca = ca.ok_or_else(|| anyhow!("CA is required for Istio workload TLS"))?;
			let alpns = tls
				.and_then(|t| t.alpn.clone())
				.unwrap_or_else(|| default_alpns.clone());
			let cert = ca.get_identity().await?;
			return Ok(Arc::new(cert.server_config(alpns, *mtls)?));
		}

		if let ServerTlsCertificateSource::Spiffe {
			default_alpns,
			additional_trust_domains,
		} = &self.source
		{
			let spiffe = spiffe.ok_or_else(|| anyhow!("SPIFFE source is required for spiffe TLS"))?;
			let alpns = tls
				.and_then(|t| t.alpn.clone())
				.unwrap_or_else(|| default_alpns.clone());
			return Ok(spiffe.server_config(alpns, additional_trust_domains.clone())?);
		}

		let inputs = match self.inputs.as_ref() {
			Some(i) => Arc::clone(i),
			None => {
				return self
					.base_config
					.clone()
					.ok_or_else(|| anyhow!("TLS config invalid"));
			},
		};

		// Fast path: no overrides
		if tls.is_none_or(|t| t.is_fast_path())
			&& let Some(c) = self.base_config.clone()
		{
			return Ok(c);
		}

		let key = match tls {
			Some(tls) => tls.server_tls_profile_key(&inputs),
			None => ServerTlsProfileKey {
				alpns: inputs.default_alpns.clone(),
				min_version: None,
				max_version: None,
				cipher_suites: inputs.default_cipher_suites.clone(),
				key_exchange_groups: inputs.default_key_exchange_groups.clone(),
			},
		};

		{
			let reader = self.per_profile_config.read().unwrap();
			if let Some(cached_config) = reader.get(&key) {
				return Ok(Arc::clone(cached_config));
			}
		}
		let mut writer = self.per_profile_config.write().unwrap();
		if let Some(cached_config) = writer.get(&key) {
			return Ok(Arc::clone(cached_config));
		}

		let base = match self.source {
			ServerTlsCertificateSource::Static => {
				let (base, _insecure_fallback_verifier) = Self::build_server_config(
					&inputs,
					Some(&key.alpns),
					key.min_version,
					key.max_version,
					&key.cipher_suites,
					&key.key_exchange_groups,
				)?;
				base
			},
			ServerTlsCertificateSource::DynamicCa => {
				crate::types::dynamic_ca_cert::build_dynamic_ca_server_config(
					&inputs.cert_pem,
					&inputs.key_pem,
					Some(&key.alpns),
					&inputs.default_alpns,
					key.min_version,
					key.max_version,
					&key.cipher_suites,
					&key.key_exchange_groups,
					&inputs.dynamic_ca_cert_cache,
				)?
			},
			ServerTlsCertificateSource::IstioWorkload { .. }
			| ServerTlsCertificateSource::Spiffe { .. } => unreachable!(),
		};
		let base = Arc::new(base);
		writer.insert(key.clone(), Arc::clone(&base));
		Ok(base)
	}

	pub fn allow_insecure_mtls(&self) -> bool {
		if matches!(
			self.source,
			ServerTlsCertificateSource::IstioWorkload { mtls: true, .. }
				| ServerTlsCertificateSource::Spiffe { .. }
		) {
			return false;
		}
		self
			.inputs
			.as_ref()
			.is_some_and(|inputs| inputs.allow_insecure_mtls)
	}

	pub fn include_src_identity_for_connection(
		&self,
		conn: &rustls::ServerConnection,
	) -> Option<tls::PeerIdentityMode> {
		// SPIFFE peers carry a raw SPIFFE ID that must not be reinterpreted as an Istio identity.
		if matches!(self.source, ServerTlsCertificateSource::Spiffe { .. }) {
			return Some(tls::PeerIdentityMode::Spiffe);
		}
		if matches!(
			self.source,
			ServerTlsCertificateSource::IstioWorkload { mtls: true, .. }
		) {
			return Some(tls::PeerIdentityMode::Istio);
		}
		if !self.allow_insecure_mtls() {
			return Some(tls::PeerIdentityMode::Istio);
		}

		let peer_certs = conn.peer_certificates()?;
		let (end_entity, intermediates) = peer_certs.split_first()?;

		let verifier = self.insecure_fallback_verifier.as_ref()?;

		let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
			Ok(duration) => rustls::pki_types::UnixTime::since_unix_epoch(duration),
			Err(_) => return None,
		};

		verifier
			.verify_client_cert(end_entity, intermediates, now)
			.is_ok()
			.then_some(tls::PeerIdentityMode::Istio)
	}

	fn build_server_config(
		inputs: &ServerTlsInputs,
		alpns: Option<&[Vec<u8>]>,
		min_version: Option<TLSVersion>,
		max_version: Option<TLSVersion>,
		cipher_suites: &[crate::transport::tls::CipherSuite],
		key_exchange_groups: &[crate::transport::tls::KeyExchangeGroup],
	) -> anyhow::Result<(ServerConfig, Option<Arc<dyn ClientCertVerifier>>)> {
		let provider =
			crate::transport::tls::provider_with_options_validated(cipher_suites, key_exchange_groups)?;

		let versions = tls_versions_for_range(min_version, max_version)?;
		let scb = ServerConfig::builder_with_provider(provider.clone())
			.with_protocol_versions(&versions)
			.map_err(|_| anyhow!("no cipher suite is usable with the configured TLS versions"))?;

		let mut insecure_fallback_verifier = None;

		let scb = if let Some(root) = &inputs.root_pem {
			let mut roots_store = rustls::RootCertStore::empty();
			let certs = CertificateDer::pem_slice_iter(root).collect::<Result<Vec<_>, _>>()?;
			roots_store.add_parsable_certificates(certs);
			let verify = rustls::server::WebPkiClientVerifier::builder_with_provider(
				Arc::new(roots_store),
				provider,
			)
			.build()?;
			let verify: Arc<dyn ClientCertVerifier> = if inputs.allow_insecure_mtls {
				insecure_fallback_verifier = Some(verify.clone());
				tls::insecure::AllowInsecureMtlsVerifier::new(verify)
			} else {
				verify
			};
			scb.with_client_cert_verifier(verify)
		} else {
			scb.with_no_client_auth()
		};

		let cert_chain = parse_cert(&inputs.cert_pem)?;
		let private_key = parse_key(&inputs.key_pem)?;
		let mut sc = scb.with_single_cert(cert_chain, private_key)?;
		sc.key_log = crate::transport::tls::key_log();
		sc.alpn_protocols = alpns
			.map(|a| a.to_vec())
			.unwrap_or_else(|| inputs.default_alpns.clone());
		Ok((sc, insecure_fallback_verifier))
	}
}

pub(super) fn tls_versions_for_range(
	min_version: Option<TLSVersion>,
	max_version: Option<TLSVersion>,
) -> anyhow::Result<Vec<&'static rustls::SupportedProtocolVersion>> {
	// rustls currently supports TLS1.2 and TLS1.3 in this repo (see `transport::tls::ALL_TLS_VERSIONS`).
	// If older versions are requested, reject early.
	fn ord(v: TLSVersion) -> anyhow::Result<u8> {
		match v {
			TLSVersion::TLS_V1_2 => Ok(12),
			TLSVersion::TLS_V1_3 => Ok(13),
			_ => Err(anyhow!("unsupported TLS version: {v:?}")),
		}
	}

	let min = min_version.map(ord).transpose()?;
	let max = max_version.map(ord).transpose()?;
	if let (Some(min), Some(max)) = (min, max)
		&& min > max
	{
		return Err(anyhow!("invalid TLS version range"));
	}

	let min = min.unwrap_or(12);
	let max = max.unwrap_or(13);

	let mut out = Vec::new();
	if min <= 12 && max >= 12 {
		out.push(&rustls::version::TLS12);
	}
	if min <= 13 && max >= 13 {
		out.push(&rustls::version::TLS13);
	}
	if out.is_empty() {
		return Err(anyhow!("invalid TLS version range"));
	}
	Ok(out)
}

impl serde::Serialize for ServerTLSConfig {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		// TODO: store raw pem
		use serde::ser::SerializeStruct;
		let source = match &self.source {
			ServerTlsCertificateSource::Static => "Static",
			ServerTlsCertificateSource::DynamicCa => "DynamicCa",
			ServerTlsCertificateSource::IstioWorkload { .. } => "IstioWorkload",
			ServerTlsCertificateSource::Spiffe { .. } => "SPIFFE",
		};
		let mut st = serializer.serialize_struct("ServerTLSConfig", 1)?;
		st.serialize_field("certificateSource", source)?;
		st.end()
	}
}

#[cfg(feature = "schema")]
impl JsonSchema for ServerTLSConfig {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"ServerTLSConfig".into()
	}

	fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		// Serialize-only dump view: the cert material isn't stored, only the source
		// discriminant is emitted. Typed as a plain string so the allowed values live
		// solely in the `Serialize` impl above rather than being duplicated here.
		schemars::json_schema!({
			"type": "object",
			"properties": { "certificateSource": { "type": "string" } }
		})
	}
}

pub fn parse_cert(cert: &[u8]) -> Result<Vec<CertificateDer<'static>>, anyhow::Error> {
	let parsed = <(SectionKind, Vec<u8>)>::pem_slice_iter(cert)
		.filter_map(|section| match section {
			Ok((SectionKind::Certificate, der)) => Some(Ok(CertificateDer::from(der))),
			Ok(_) => None,
			Err(err) => Some(Err(err)),
		})
		.collect::<Result<Vec<_>, _>>()?;
	if parsed.is_empty() {
		return Err(anyhow!("no certificate"));
	}
	Ok(parsed)
}

pub fn parse_key(key: &[u8]) -> Result<PrivateKeyDer<'static>, anyhow::Error> {
	let mut parsed = None;
	for section in <(SectionKind, Vec<u8>)>::pem_slice_iter(key) {
		let (kind, der) = section?;
		let key = match kind {
			SectionKind::PrivateKey => PrivateKeyDer::Pkcs8(der.into()),
			SectionKind::RsaPrivateKey => PrivateKeyDer::Pkcs1(der.into()),
			SectionKind::EcPrivateKey => PrivateKeyDer::Sec1(der.into()),
			_ => continue,
		};
		if parsed.replace(key).is_some() {
			return Err(anyhow!("multiple private keys"));
		}
	}
	parsed.ok_or_else(|| anyhow!("no key"))
}
#[derive(Debug, Clone, Default, Eq, PartialEq, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub enum ListenerProtocol {
	/// HTTP
	#[default]
	HTTP,
	/// HTTPS, terminating TLS then treating as HTTP
	HTTPS(ServerTLSConfig),
	/// TLS (passthrough or termination)
	TLS(Option<ServerTLSConfig>),
	/// Opaque TCP
	TCP,
	/// Opaque UDP
	UDP,
	HBONE,
}

impl ListenerProtocol {
	pub fn is_https(&self) -> bool {
		matches!(self, ListenerProtocol::HTTPS(_))
	}

	pub async fn tls(
		&self,
		tls: Option<&frontend::TLS>,
		ca: Option<&Arc<CaClient>>,
		spiffe: Option<&Arc<SpiffeClient>>,
	) -> Option<anyhow::Result<Arc<rustls::ServerConfig>>> {
		match self {
			ListenerProtocol::HTTPS(t) => Some(t.config_for(tls, ca, spiffe).await),
			ListenerProtocol::TLS(t) => match t.as_ref() {
				Some(t) => Some(t.config_for(tls, ca, spiffe).await),
				None => None,
			},
			_ => None,
		}
	}

	pub fn allow_insecure_mtls(&self) -> bool {
		match self {
			ListenerProtocol::HTTPS(t) => t.allow_insecure_mtls(),
			ListenerProtocol::TLS(Some(t)) => t.allow_insecure_mtls(),
			_ => false,
		}
	}

	pub fn include_src_identity_for_connection(
		&self,
		conn: &rustls::ServerConnection,
	) -> Option<tls::PeerIdentityMode> {
		match self {
			ListenerProtocol::HTTPS(t) => t.include_src_identity_for_connection(conn),
			ListenerProtocol::TLS(Some(t)) => t.include_src_identity_for_connection(conn),
			_ => Some(tls::PeerIdentityMode::Istio),
		}
	}
}

// Protocol of the entire bind.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, EncodeLabelValue, Serialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[allow(non_camel_case_types)]
pub enum BindProtocol {
	http,
	// Note: TLS can be TLS (passthrough or termination) or HTTPS
	tls,
	tcp,
	udp,
	/// Auto-detect protocol by peeking at the first byte of each connection.
	/// If the byte is 0x16 (TLS ClientHello), dispatch as `tls`; otherwise as `http`.
	auto,
}

#[apply(schema!)]
#[derive(Default, Copy, PartialEq, Eq, Hash, EncodeLabelValue)]
pub enum TunnelProtocol {
	#[default]
	Direct,
	HboneWaypoint,
	HboneGateway,
	Proxy,
	Connect,
}

// Controls whether a bind opens an OS listener socket.
#[apply(schema!)]
#[derive(Default, Copy, PartialEq, Eq, Hash, EncodeLabelValue)]
pub enum BindMode {
	/// Open a listener socket on the bind's address (the normal behavior).
	#[default]
	Standard,
	/// Do not open a socket. The bind is registered for routing only and is reachable
	/// via in-process re-entry (e.g. another listener redirecting CONNECT traffic to it).
	Internal,
}

// Protocol of the request
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, EncodeLabelValue)]
#[allow(non_camel_case_types)]
pub enum TransportProtocol {
	http,
	https,
	hbone,
	tcp,
	tls,
	udp,
}

pub type ListenerKey = Strng;

#[apply(schema_ser_schema!)]
pub struct Route {
	// Internal name
	pub key: RouteKey,
	/// Service this route targets (set when parentRef is a Service).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub service_key: Option<crate::types::discovery::NamespacedHostname>,
	/// Port of the targeted service this route is scoped to. Zero matches any port.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub service_port: u16,
	#[serde(flatten)]
	// User facing name of the route
	pub name: RouteName,
	/// Can be a wildcard
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub hostnames: Vec<Strng>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub matches: Vec<RouteMatch>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub backends: Vec<RouteBackendReference>,
	#[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
	#[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))]
	pub llm_router: Option<Arc<llm::model_router::ModelRouter>>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub inline_policies: Vec<TrafficPolicy>,
}

pub type RouteKey = Strng;
pub type RouteGroupKey = Strng;

#[apply(schema_ser_schema!)]
pub struct ModelRoute {
	pub key: RouteKey,
	pub name: Strng,
	pub router_key: BackendKey,
	pub kind: ModelRouteKind,
}

#[apply(schema_ser_schema!)]
pub enum ModelRouteKind {
	Concrete(crate::llm::model_router::ModelRoute),
	Virtual(crate::llm::model_router::VirtualModelRoute),
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "internal_benches"), derive(Default))]
pub struct RouteName {
	/// Name identifying this route.
	pub name: Strng,
	/// Namespace scoping this route, used in fully qualified `namespace/name` references.
	pub namespace: Strng,
	/// Specific rule within the route, for targeted policy references.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub rule_name: Option<Strng>,
	/// Resource kind used in policy target references.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub kind: Option<Strng>,
}

impl RouteName {
	pub fn as_route_target_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Route {
			name: self.name.as_ref(),
			namespace: self.namespace.as_ref(),
			rule_name: None,
			kind: self.kind.as_deref(),
		}
	}
	pub fn as_route_rule_target_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Route {
			name: self.name.as_ref(),
			namespace: self.namespace.as_ref(),
			rule_name: self.rule_name.as_deref(),
			kind: self.kind.as_deref(),
		}
	}
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub struct ListenerName {
	pub gateway_name: Strng,
	pub gateway_namespace: Strng,
	pub listener_name: Strng,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub listener_set: Option<ResourceName>,
}

impl Default for ListenerName {
	fn default() -> Self {
		Self {
			gateway_name: "default".into(),
			gateway_namespace: "default".into(),
			listener_name: "default".into(),
			listener_set: None,
		}
	}
}

impl ListenerName {
	pub fn as_gateway_name(&self) -> Strng {
		strng::format!("{}/{}", self.gateway_namespace, self.gateway_name)
	}
	pub fn as_gateway_target_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Gateway {
			gateway_name: self.gateway_name.as_ref(),
			gateway_namespace: self.gateway_namespace.as_ref(),
			listener_name: None,
			port: None,
		}
	}
	pub fn as_listener_target_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Gateway {
			gateway_name: self.gateway_name.as_ref(),
			gateway_namespace: self.gateway_namespace.as_ref(),
			listener_name: Some(self.listener_name.as_ref()),
			port: None,
		}
	}
	pub fn as_listenerset_target_ref(&self) -> Option<PolicyTargetRef<'_>> {
		self
			.listener_set
			.as_ref()
			.map(|ls| PolicyTargetRef::ListenerSet {
				name: ls.name.as_ref(),
				namespace: ls.namespace.as_ref(),
				section: None,
			})
	}

	pub fn as_listenerset_listener_target_ref(&self) -> Option<PolicyTargetRef<'_>> {
		self
			.listener_set
			.as_ref()
			.map(|ls| PolicyTargetRef::ListenerSet {
				name: ls.name.as_ref(),
				namespace: ls.namespace.as_ref(),
				section: Some(self.listener_name.as_ref()),
			})
	}
}

impl From<ListenerName> for ListenerTarget {
	fn from(l: ListenerName) -> Self {
		Self {
			gateway_name: l.gateway_name.clone(),
			gateway_namespace: l.gateway_namespace.clone(),
			listener_name: Some(l.listener_name.clone()),
			port: None,
		}
	}
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub struct ListenerTarget {
	/// Name of the gateway this target references.
	pub gateway_name: Strng,
	/// Namespace of the gateway this target references.
	pub gateway_namespace: Strng,
	/// Specific listener within the gateway; if unset, targets the gateway itself.
	pub listener_name: Option<Strng>,
	/// Port to target, as an alternative to listener_name.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub port: Option<u16>,
}

impl ListenerTarget {
	pub fn validate(&self) -> anyhow::Result<()> {
		anyhow::ensure!(
			!(self.listener_name.is_some() && self.port.is_some()),
			"gateway policy target cannot set both listener_name and port"
		);
		Ok(())
	}
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub struct ResourceName {
	/// Name identifying this resource.
	pub name: Strng,
	/// Namespace scoping this resource, used in fully qualified `namespace/name` references.
	pub namespace: Strng,
	/// Resource kind, set when the same namespace/name can exist under multiple resource types.
	#[serde(skip)]
	pub kind: Option<Strng>,
}

impl ResourceName {
	pub fn new(name: Strng, namespace: Strng) -> Self {
		Self {
			name,
			namespace,
			kind: None,
		}
	}
}

impl fmt::Display for ResourceName {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}/{}", self.namespace, self.name)
	}
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub struct TypedResourceName {
	pub kind: Strng,
	pub name: Strng,
	pub namespace: Strng,
}

impl fmt::Display for TypedResourceName {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}/{}/{}", self.kind, self.namespace, self.name)
	}
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub enum BackendTarget {
	Backend {
		name: Strng,
		namespace: Strng,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		section: Option<Strng>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		kind: Option<Strng>,
	},
	Service {
		hostname: Strng,
		namespace: Strng,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		port: Option<u16>,
	},
	Invalid,
}

#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub enum BackendTargetRef<'a> {
	Backend {
		name: &'a str,
		namespace: &'a str,
		section: Option<&'a str>,
		kind: Option<&'a str>,
	},
	Service {
		hostname: &'a str,
		namespace: &'a str,
		port: Option<u16>,
	},
	Invalid,
}

impl<'a> From<&'a BackendTarget> for BackendTargetRef<'a> {
	fn from(value: &'a BackendTarget) -> Self {
		match value {
			BackendTarget::Backend {
				name,
				namespace,
				section,
				kind,
			} => BackendTargetRef::Backend {
				name,
				namespace,
				section: section.as_deref(),
				kind: kind.as_deref(),
			},
			BackendTarget::Service {
				hostname,
				namespace,
				port,
			} => BackendTargetRef::Service {
				hostname,
				namespace,
				port: *port,
			},
			BackendTarget::Invalid => BackendTargetRef::Invalid,
		}
	}
}

impl BackendTargetRef<'_> {
	pub fn strip_section(&self) -> BackendTargetRef {
		match self {
			BackendTargetRef::Backend {
				name,
				namespace,
				kind,
				..
			} => BackendTargetRef::Backend {
				name,
				namespace,
				section: None,
				kind: *kind,
			},
			BackendTargetRef::Service {
				namespace,
				hostname,
				..
			} => BackendTargetRef::Service {
				namespace,
				hostname,
				port: None,
			},
			BackendTargetRef::Invalid => BackendTargetRef::Invalid,
		}
	}
}

#[apply(schema_ser_schema!)]
pub struct TCPRoute {
	// Internal name
	pub key: RouteKey,
	/// Service this route targets (set when parentRef is a Service).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub service_key: Option<crate::types::discovery::NamespacedHostname>,
	/// Port of the targeted service this route is scoped to. Zero matches any port.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub service_port: u16,
	// User facing name of the route
	#[serde(flatten)]
	pub name: RouteName,
	// Can be a wildcard. Not applicable for TCP, only for TLS
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub hostnames: Vec<Strng>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub backends: Vec<TCPRouteBackendReference>,
}

#[apply(schema_ser_schema!)]
pub struct UDPRoute {
	// Internal name
	pub key: RouteKey,
	// User facing name of the route
	#[serde(flatten)]
	pub name: RouteName,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub backends: Vec<TCPRouteBackendReference>,
}

#[apply(schema_ser_schema!)]
pub struct TCPRouteBackendReference {
	#[serde(default = "default_weight")]
	pub weight: usize,
	#[cfg_attr(
		feature = "schema",
		schemars(with = "crate::types::local::LocalTCPBackend")
	)]
	pub backend: BackendReference,
	// Inline policies ("filters") of the route backend
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TCPRouteBackend {
	#[serde(default = "default_weight")]
	pub weight: usize,
	pub backend: BackendWithPolicies,
	// Inline policies ("filters") of the route backend
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

#[apply(schema!)]
pub struct RouteMatch {
	/// HTTP headers that must match for this route to apply.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub headers: Vec<HeaderMatch>,
	/// Path match rule (exact, prefix, or regex). Defaults to a "/" prefix match.
	#[serde(default = "default_route_match_path")]
	pub path: PathMatch,
	/// HTTP method that must match for this route to apply.
	#[serde(default, flatten, skip_serializing_if = "Option::is_none")]
	pub method: Option<MethodMatch>,
	/// Query parameters that must match for this route to apply.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub query: Vec<QueryMatch>,
}

fn default_route_match_path() -> PathMatch {
	PathMatch::PathPrefix("/".into())
}

#[apply(schema!)]
pub struct MethodMatch {
	/// HTTP method that must match for this route to apply.
	pub method: Strng,
}

#[apply(schema!)]
pub struct HeaderMatch {
	/// HTTP header or pseudo-header name (such as `:method`) to match.
	#[serde(serialize_with = "ser_display", deserialize_with = "de_parse")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub name: HeaderOrPseudo,
	/// Exact or regex pattern the header value must match.
	pub value: HeaderValueMatch,
}

#[apply(schema!)]
pub struct QueryMatch {
	/// Query parameter name to match.
	#[serde(serialize_with = "ser_display")]
	pub name: Strng,
	/// Exact or regex pattern the query parameter value must match.
	pub value: QueryValueMatch,
}

#[apply(schema!)]
pub enum QueryValueMatch {
	Exact(Strng),
	Regex(
		#[serde(with = "serde_regex")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		regex::Regex,
	),
	Invalid,
}

#[apply(schema!)]
pub enum HeaderValueMatch {
	Exact(
		#[serde(serialize_with = "ser_bytes", deserialize_with = "de_parse")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		HeaderValue,
	),
	Regex(
		#[serde(with = "serde_regex")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		regex::Regex,
	),
	Invalid,
}

impl HeaderValueMatch {
	pub(crate) fn matches(&self, have: &HeaderValue) -> bool {
		match self {
			HeaderValueMatch::Exact(want) => have == want,
			HeaderValueMatch::Regex(want) => have
				.to_str()
				.ok()
				.and_then(|have| want.find(have).map(|m| (have, m)))
				.is_some_and(|(have, m)| m.start() == 0 && m.end() == have.len()),
			HeaderValueMatch::Invalid => false,
		}
	}
}

#[apply(schema!)]
pub enum PathMatch {
	Exact(Strng),
	PathPrefix(Strng),
	Regex(
		#[serde(with = "serde_path_regex")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		regex::Regex,
	),
	Invalid,
}

const PATH_REGEX_PREFIX: &str = "^(?:";
const PATH_REGEX_SUFFIX: &str = ")$";

impl PathMatch {
	/// Compiles a path regex that must match the entire path.
	pub fn regex(pattern: &str) -> Result<regex::Regex, regex::Error> {
		// Validate the pattern on its own so it cannot escape the anchoring group.
		regex::Regex::new(pattern)?;
		regex::Regex::new(&format!("{PATH_REGEX_PREFIX}{pattern}{PATH_REGEX_SUFFIX}"))
	}

	/// Returns the user provided pattern of a regex built with [`PathMatch::regex`].
	pub fn regex_pattern(r: &regex::Regex) -> &str {
		r.as_str()
			.strip_prefix(PATH_REGEX_PREFIX)
			.and_then(|p| p.strip_suffix(PATH_REGEX_SUFFIX))
			.unwrap_or(r.as_str())
	}
}

mod serde_path_regex {
	use serde::{Deserialize, Deserializer, Serializer};

	use super::PathMatch;

	pub fn serialize<S: Serializer>(r: &regex::Regex, s: S) -> Result<S::Ok, S::Error> {
		s.serialize_str(PathMatch::regex_pattern(r))
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<regex::Regex, D::Error> {
		let pattern = String::deserialize(d)?;
		PathMatch::regex(&pattern).map_err(serde::de::Error::custom)
	}
}

#[apply(schema!)]
#[derive(Eq, PartialEq)]
pub enum HostRedirect {
	/// Replace the full authority, including host and optional port.
	Full(
		#[serde(serialize_with = "ser_display", deserialize_with = "de_parse")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		::http::uri::Authority,
	),
	/// Replace only the host and preserve the effective port.
	Host(
		#[serde(serialize_with = "ser_display", deserialize_with = "de_parse")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		::http::uri::Authority,
	),
	/// Replace only the port.
	Port(NonZeroU16),
	/// Use the selected backend host when possible.
	Auto,
	/// Leave the authority unchanged.
	None,
}

#[apply(schema!)]
#[derive(Eq, PartialEq, Copy)]
pub enum HostRedirectOverride {
	/// Use the selected backend host when possible.
	Auto,
	/// Leave the authority unchanged.
	None,
}

#[apply(schema!)]
#[derive(Eq, PartialEq)]
pub enum PathRedirect {
	/// Replace the full request path.
	Full(#[serde(deserialize_with = "de_redirect_path")] Strng),
	/// Replace only the matched path prefix.
	Prefix(#[serde(deserialize_with = "de_redirect_path")] Strng),
}

fn de_redirect_path<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Strng, D::Error> {
	let path = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(d)?;
	if !path.is_empty() && !path.starts_with('/') {
		return Err(serde::de::Error::custom(format!(
			"path {path:?} must start with '/'"
		)));
	}
	::http::uri::PathAndQuery::try_from(path.as_ref()).map_err(serde::de::Error::custom)?;
	Ok(strng::new(path))
}

#[apply(schema_ser_schema!)]
pub enum RouteBackendTarget {
	Service { name: NamespacedHostname, port: u16 },
	Backend(BackendKey),
	InlineBackend(Target),
	RouteGroup(RouteGroupKey),
	Invalid,
}

impl From<BackendReference> for RouteBackendTarget {
	fn from(value: BackendReference) -> Self {
		match value {
			BackendReference::Service { name, port } => Self::Service { name, port },
			BackendReference::Backend(key) => Self::Backend(key),
			BackendReference::InlineBackend(target) => Self::InlineBackend(target),
			BackendReference::Invalid => Self::Invalid,
		}
	}
}

impl RouteBackendTarget {
	pub fn as_backend_reference(&self) -> Option<BackendReference> {
		match self {
			Self::Service { name, port } => Some(BackendReference::Service {
				name: name.clone(),
				port: *port,
			}),
			Self::Backend(key) => Some(BackendReference::Backend(key.clone())),
			Self::InlineBackend(target) => Some(BackendReference::InlineBackend(target.clone())),
			Self::Invalid => Some(BackendReference::Invalid),
			Self::RouteGroup(_) => None,
		}
	}
}

#[apply(schema_ser_schema!)]
pub struct RouteBackendReference {
	#[serde(default = "default_weight")]
	pub weight: usize,
	#[serde(flatten)]
	pub target: RouteBackendTarget,
	// Inline policies ("filters") of the route backend
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteBackend {
	#[serde(default = "default_weight")]
	pub weight: usize,
	pub backend: BackendWithPolicies,
	// Inline policies ("filters") of the route backend
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

#[allow(unused)]
fn default_weight() -> usize {
	1
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendWithPolicies {
	pub backend: Backend,

	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

impl From<SimpleBackendWithPolicies> for BackendWithPolicies {
	fn from(backend: SimpleBackendWithPolicies) -> Self {
		Self {
			backend: Backend::from(backend.backend),
			inline_policies: backend.inline_policies,
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Backend {
	Service(Arc<Service>, u16),
	#[serde(rename = "host", serialize_with = "serialize_backend_tuple")]
	Opaque(ResourceName, Target), // Hostname or IP
	#[serde(rename = "mcp", serialize_with = "serialize_backend_tuple")]
	MCP(ResourceName, McpBackend),
	#[serde(rename = "ai", serialize_with = "serialize_backend_tuple")]
	AI(ResourceName, crate::llm::AIBackend),
	#[serde(rename = "llmRouter", serialize_with = "serialize_backend_tuple")]
	LLMRouter(ResourceName, Arc<crate::llm::model_router::ModelRouter>),
	#[serde(rename = "aws", serialize_with = "serialize_backend_tuple")]
	Aws(ResourceName, crate::aws::AwsBackendConfig),
	/// The second field, when set, is a CEL expression evaluated against the
	/// request (with any ext_proc/extAuthz dynamic metadata already attached)
	/// to compute the dial target. The expression and any policy that supplies
	/// its dynamic metadata are trusted to select that target. This replaces the
	/// default behavior of reading the request's current :authority/URI (see
	/// target_from_request).
	#[serde(serialize_with = "serialize_backend_tuple")]
	Dynamic(ResourceName, Option<Arc<crate::cel::Expression>>),
	/// In-process admin service backend. This is only valid for HTTP routes.
	#[serde(serialize_with = "serialize_backend_tuple")]
	Internal(ResourceName, InternalBackend),
	Invalid,
}

impl From<Backend> for BackendWithPolicies {
	fn from(val: Backend) -> Self {
		BackendWithPolicies {
			backend: val,
			inline_policies: vec![],
		}
	}
}

pub fn serialize_backend_tuple<S: Serializer, T: serde::Serialize>(
	name: &ResourceName,
	t: T,
	serializer: S,
) -> Result<S::Ok, S::Error> {
	#[derive(Debug, Clone, serde::Serialize)]
	#[serde(rename_all = "camelCase")]
	struct BackendTuple<'a, T: serde::Serialize> {
		#[serde(flatten)]
		name: &'a ResourceName,
		target: &'a T,
	}
	BackendTuple { name, target: &t }.serialize(serializer)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BackendReference {
	Service { name: NamespacedHostname, port: u16 },
	Backend(BackendKey),
	InlineBackend(Target),
	Invalid,
}

impl From<SimpleBackend> for Backend {
	fn from(value: SimpleBackend) -> Self {
		match value {
			SimpleBackend::Service(svc, port) => Backend::Service(svc, port),
			SimpleBackend::Opaque(name, target) => Backend::Opaque(name, target),
			SimpleBackend::Aws(name, cfg) => Backend::Aws(name, cfg),
			SimpleBackend::Invalid => Backend::Invalid,
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SimpleBackend {
	Service(Arc<Service>, u16),
	#[serde(rename = "host")]
	Opaque(ResourceName, Target), // Hostname or IP
	Aws(ResourceName, crate::aws::AwsBackendConfig),
	Invalid,
}

impl fmt::Display for SimpleBackend {
	fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
		match self {
			SimpleBackend::Service(service, port) => write!(f, "{}:{}", service.hostname, port),
			SimpleBackend::Opaque(name, _) => write!(f, "{}", name),
			SimpleBackend::Aws(name, _) => write!(f, "{}", name),
			SimpleBackend::Invalid => write!(f, "invalid"),
		}
	}
}

impl TryFrom<Backend> for SimpleBackend {
	type Error = anyhow::Error;

	fn try_from(value: Backend) -> Result<Self, Self::Error> {
		match value {
			Backend::Service(svc, port) => Ok(SimpleBackend::Service(svc, port)),
			Backend::Opaque(name, tgt) => Ok(SimpleBackend::Opaque(name, tgt)),
			Backend::Aws(rn, cfg) => Ok(SimpleBackend::Aws(rn, cfg)),
			Backend::Invalid => Ok(SimpleBackend::Invalid),
			_ => anyhow::bail!("unsupported backend type"),
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimpleBackendWithPolicies {
	pub backend: SimpleBackend,

	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

impl From<SimpleBackend> for SimpleBackendWithPolicies {
	fn from(value: SimpleBackend) -> Self {
		Self {
			backend: value,
			inline_policies: vec![],
		}
	}
}

#[derive(Eq, PartialEq)]
#[apply(schema_ser_schema!)]
#[cfg_attr(feature = "schema", schemars(with = "SimpleLocalBackend"))]
pub enum SimpleBackendReference {
	Service { name: NamespacedHostname, port: u16 },
	Backend(BackendKey),
	InlineBackend(Target),
	Invalid,
}

impl<'de> serde::Deserialize<'de> for SimpleBackendReference {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let slb = SimpleLocalBackend::deserialize(deserializer)?;
		match slb {
			SimpleLocalBackend::Service { name, port } => {
				Ok(SimpleBackendReference::Service { name, port })
			},
			SimpleLocalBackend::Opaque(t) => Ok(SimpleBackendReference::InlineBackend(t)),
			SimpleLocalBackend::Backend(n) => Ok(SimpleBackendReference::Backend(n)),
			SimpleLocalBackend::Invalid => Ok(SimpleBackendReference::Invalid),
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SimpleBackendReferenceWithPolicies {
	#[serde(flatten)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "crate::types::local::SimpleLocalBackend")
	)]
	pub target: Arc<SimpleBackendReference>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::SimpleLocalBackendPolicies>")
	)]
	/// Backend policies used when connecting to the service.
	pub policies: Vec<BackendTrafficPolicy>,
}

impl<'de> serde::Deserialize<'de> for SimpleBackendReferenceWithPolicies {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let ParsedBackendReference {
			target,
			path,
			retry,
		} = deserialize_backend_reference(deserializer)?;
		if path.is_some() {
			return Err(serde::de::Error::custom(
				"backend URL paths are not supported",
			));
		}
		reject_retry(retry)?;
		Ok(target)
	}
}

fn reject_retry<E: serde::de::Error>(retry: Option<Arc<retry::Policy>>) -> Result<(), E> {
	if retry.is_some() {
		return Err(E::custom("retry is not supported for this backend"));
	}
	Ok(())
}

/// A backend reference whose `host` URL may include a request path, such as `https://example.com/v1/route`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SimpleBackendReferenceWithPoliciesAndPath {
	#[serde(flatten)]
	pub target: SimpleBackendReferenceWithPolicies,
	/// Request path and query from the `host` URL.
	#[serde(
		skip_serializing_if = "Option::is_none",
		serialize_with = "crate::serdes::ser_display_option"
	)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub path: Option<::http::uri::PathAndQuery>,
}

impl<'de> serde::Deserialize<'de> for SimpleBackendReferenceWithPoliciesAndPath {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let ParsedBackendReference {
			target,
			path,
			retry,
		} = deserialize_backend_reference(deserializer)?;
		reject_retry(retry)?;
		Ok(Self { target, path })
	}
}

struct ParsedBackendReference {
	target: SimpleBackendReferenceWithPolicies,
	path: Option<::http::uri::PathAndQuery>,
	retry: Option<Arc<retry::Policy>>,
}

fn deserialize_backend_reference<'de, D>(
	deserializer: D,
) -> Result<ParsedBackendReference, D::Error>
where
	D: serde::Deserializer<'de>,
{
	#[derive(Debug, Clone, serde::Deserialize)]
	#[serde(rename_all = "camelCase", deny_unknown_fields)]
	pub struct Input {
		// Keep these wire fields explicit instead of flattening
		// SimpleLocalBackendWithSchema. Outer structs may use
		// deny_unknown_fields with #[serde(flatten)] target; if this helper
		// hides `host` behind another flattened enum, serde can report `host`
		// as unknown before this type gets to consume it.
		#[serde(default)]
		pub name: Option<NamespacedHostname>,
		#[serde(default)]
		pub port: Option<u16>,
		#[serde(default)]
		pub host: Option<TargetOrUri>,
		#[serde(default)]
		pub backend: Option<BackendKey>,

		#[serde(default)]
		/// Backend policies used when connecting to the service.
		pub policies: RetryableBackendPolicies,
	}

	let Input {
		name,
		port,
		host,
		backend,
		policies: RetryableBackendPolicies {
			mut policies,
			retry,
		},
	} = Input::deserialize(deserializer)?;

	let service = match (name, port) {
		(Some(name), Some(port)) => Some((name, port)),
		(None, None) => None,
		_ => {
			return Err(serde::de::Error::custom(
				"service backend requires both name and port",
			));
		},
	};

	let (target, tls, path) = match (service, host, backend) {
		(Some((name, port)), None, None) => {
			(SimpleBackendReference::Service { name, port }, false, None)
		},
		(None, Some(TargetOrUri::Target(t)), None) => {
			(SimpleBackendReference::InlineBackend(t), false, None)
		},
		(None, Some(TargetOrUri::Uri(uri)), None) => {
			let Some(uri_host) = uri.host() else {
				return Err(serde::de::Error::custom(anyhow::anyhow!(
					"backend URL must include a host"
				)));
			};
			let Some(scheme) = uri.scheme_str() else {
				return Err(serde::de::Error::custom(anyhow::anyhow!(
					"backend URL must include a scheme"
				)));
			};
			let default_port = match scheme {
				"http" => 80,
				"https" => 443,
				_ => {
					return Err(serde::de::Error::custom(anyhow::anyhow!(
						"backend URL scheme must be http or https"
					)));
				},
			};
			let port = uri.port_u16().unwrap_or(default_port);
			(
				SimpleBackendReference::InlineBackend(Target::from((uri_host, port))),
				scheme == "https",
				uri
					.path_and_query()
					.filter(|pq| pq.as_str() != "/")
					.cloned(),
			)
		},
		(None, None, Some(b)) => (SimpleBackendReference::Backend(b), false, None),
		(None, None, None) => (SimpleBackendReference::Invalid, false, None),
		_ => {
			return Err(serde::de::Error::custom(
				"backend must be exactly one of service, host, or backend",
			));
		},
	};

	if tls
		&& !policies
			.iter()
			.any(|policy| matches!(policy, BackendTrafficPolicy::BackendTLS(_)))
	{
		policies.push(BackendTrafficPolicy::BackendTLS(
			ResolvedBackendTLS::default()
				.try_into()
				.map_err(serde::de::Error::custom)?,
		));
	}

	Ok(ParsedBackendReference {
		target: SimpleBackendReferenceWithPolicies {
			target: Arc::new(target),
			policies,
		},
		path,
		retry,
	})
}

impl SimpleBackendReferenceWithPolicies {
	pub fn grpc_channel(&self, client: PolicyClient) -> GrpcReferenceChannel {
		GrpcReferenceChannel {
			target: self.target.clone(),
			client,
			policies: Arc::new(self.policies.clone()),
		}
	}
}

/// Boxed so the retry loop's state stays off the caller's future.
pub type CalloutFuture<'a> = std::pin::Pin<
	Box<dyn std::future::Future<Output = Result<crate::http::Response, ProxyError>> + Send + 'a>,
>;

/// Backend policies for an HTTP callout that supports `retry`. Retries replay the request, so
/// `call` takes a buffered request body.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RetryableBackendPolicies {
	#[serde(skip_serializing_if = "Vec::is_empty")]
	policies: Vec<BackendTrafficPolicy>,
	#[serde(skip_serializing_if = "Option::is_none")]
	retry: Option<Arc<retry::Policy>>,
}

impl RetryableBackendPolicies {
	pub fn new(policies: Vec<BackendTrafficPolicy>, retry: Option<Arc<retry::Policy>>) -> Self {
		Self { policies, retry }
	}

	pub fn is_empty(&self) -> bool {
		self.policies.is_empty() && self.retry.is_none()
	}

	pub fn has_retry(&self) -> bool {
		self.retry.is_some()
	}

	/// Returns these policies rewritten by `f`, keeping the retry policy.
	pub fn map_policies(
		&self,
		f: impl FnOnce(Vec<BackendTrafficPolicy>) -> Vec<BackendTrafficPolicy>,
	) -> Self {
		Self {
			policies: f(self.policies.clone()),
			retry: self.retry.clone(),
		}
	}

	/// Calls `backend` with these policies, retrying under the retry policy.
	pub fn call<'a>(
		&'a self,
		client: &'a PolicyClient,
		backend: Backend,
		req: ::http::Request<bytes::Bytes>,
	) -> CalloutFuture<'a> {
		let policies = &self.policies;
		Box::pin(crate::http::retry::retry_callout(
			req,
			self.retry.as_deref(),
			move |req| client.call_with_explicit_policies_list(req, backend.clone(), policies.clone()),
		))
	}

	pub fn policies(&self) -> &[BackendTrafficPolicy] {
		&self.policies
	}

	pub fn retry(&self) -> Option<&Arc<retry::Policy>> {
		self.retry.as_ref()
	}
}

impl From<Vec<BackendTrafficPolicy>> for RetryableBackendPolicies {
	fn from(policies: Vec<BackendTrafficPolicy>) -> Self {
		Self::new(policies, None)
	}
}

/// A backend reference for an HTTP callout that supports `retry`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RetryableBackend {
	#[serde(flatten)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "crate::types::local::SimpleLocalBackend")
	)]
	pub target: Arc<SimpleBackendReference>,
	#[serde(skip_serializing_if = "RetryableBackendPolicies::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::CalloutLocalBackendPolicies>")
	)]
	/// Backend policies used when connecting to the service.
	pub policies: RetryableBackendPolicies,
}

impl<'de> serde::Deserialize<'de> for RetryableBackend {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let ParsedBackendReference {
			target: SimpleBackendReferenceWithPolicies { target, policies },
			path,
			retry,
		} = deserialize_backend_reference(deserializer)?;
		if path.is_some() {
			return Err(serde::de::Error::custom(
				"backend URL paths are not supported",
			));
		}
		Ok(Self {
			target,
			policies: RetryableBackendPolicies::new(policies, retry),
		})
	}
}

impl RetryableBackend {
	/// Calls the target with its policies, retrying under the retry policy.
	pub fn call<'a>(
		&'a self,
		client: &'a PolicyClient,
		req: ::http::Request<bytes::Bytes>,
	) -> CalloutFuture<'a> {
		let target = &*self.target;
		let policies = &self.policies.policies;
		Box::pin(crate::http::retry::retry_callout(
			req,
			self.policies.retry.as_deref(),
			move |req| client.call_reference_with_policies(req, target, policies),
		))
	}

	/// A gRPC channel to the target. gRPC calls are not retried, so callers must reject a
	/// configured retry when loading the config.
	pub fn grpc_channel(&self, client: PolicyClient) -> GrpcReferenceChannel {
		GrpcReferenceChannel {
			target: self.target.clone(),
			client,
			policies: Arc::new(self.policies.policies.clone()),
		}
	}
}

impl From<SimpleBackendReferenceWithPolicies> for RetryableBackend {
	fn from(
		SimpleBackendReferenceWithPolicies { target, policies }: SimpleBackendReferenceWithPolicies,
	) -> Self {
		Self {
			target,
			policies: policies.into(),
		}
	}
}

impl SimpleBackend {
	pub fn hostport(&self) -> String {
		match self {
			SimpleBackend::Service(svc, port) => {
				format!("{}:{port}", svc.hostname)
			},
			SimpleBackend::Aws(_, cfg) => format!("{}:{}", cfg.get_host(), 443),
			SimpleBackend::Opaque(_, tgt) => tgt.hostport(),
			SimpleBackend::Invalid => "invalid".to_string(),
		}
	}

	pub fn target(&self) -> BackendTargetRef {
		match self {
			SimpleBackend::Service(svc, port) => BackendTargetRef::Service {
				hostname: svc.hostname.as_ref(),
				namespace: svc.namespace.as_ref(),
				port: Some(*port),
			},
			SimpleBackend::Opaque(name, _) | SimpleBackend::Aws(name, _) => BackendTargetRef::Backend {
				name: name.name.as_ref(),
				namespace: name.namespace.as_ref(),
				section: None,
				kind: name.kind.as_deref(),
			},
			SimpleBackend::Invalid => BackendTargetRef::Invalid,
		}
	}

	pub fn backend_type(&self) -> cel::BackendType {
		match self {
			SimpleBackend::Service(_, _) => cel::BackendType::Service,
			SimpleBackend::Opaque(_, _) => cel::BackendType::Static,
			SimpleBackend::Aws(_, _) => cel::BackendType::Dynamic,
			SimpleBackend::Invalid => cel::BackendType::Unknown,
		}
	}

	pub fn backend_info(&self) -> BackendInfo {
		BackendInfo {
			backend_type: self.backend_type(),
			backend_name: strng::format!("{}", self),
		}
	}
}

impl Backend {
	pub fn target(&self) -> BackendTarget {
		match self {
			Backend::Service(svc, port) => BackendTarget::Service {
				hostname: svc.hostname.clone(),
				namespace: svc.namespace.clone(),
				port: Some(*port),
			},
			Backend::Opaque(name, _)
			| Backend::MCP(name, _)
			| Backend::AI(name, _)
			| Backend::LLMRouter(name, _)
			| Backend::Aws(name, _)
			| Backend::Dynamic(name, _)
			| Backend::Internal(name, _) => BackendTarget::Backend {
				name: name.name.clone(),
				namespace: name.namespace.clone(),
				section: None,
				kind: name.kind.clone(),
			},
			Backend::Invalid => BackendTarget::Invalid,
		}
	}

	pub fn target_ref(&self) -> BackendTargetRef {
		match self {
			Backend::Service(svc, port) => BackendTargetRef::Service {
				hostname: svc.hostname.as_ref(),
				namespace: svc.namespace.as_ref(),
				port: Some(*port),
			},
			Backend::Opaque(name, _)
			| Backend::MCP(name, _)
			| Backend::AI(name, _)
			| Backend::LLMRouter(name, _)
			| Backend::Aws(name, _)
			| Backend::Dynamic(name, _)
			| Backend::Internal(name, _) => BackendTargetRef::Backend {
				name: name.name.as_ref(),
				namespace: name.namespace.as_ref(),
				section: None,
				kind: name.kind.as_deref(),
			},
			Backend::Invalid => BackendTargetRef::Invalid,
		}
	}

	pub fn name(&self) -> Strng {
		match self {
			Backend::Service(svc, port) => strng::format!("{}:{}", svc.hostname.clone(), port),
			Backend::Opaque(name, _)
			| Backend::MCP(name, _)
			| Backend::AI(name, _)
			| Backend::LLMRouter(name, _)
			| Backend::Aws(name, _)
			| Backend::Dynamic(name, _)
			| Backend::Internal(name, _) => {
				let mut s = String::with_capacity(name.namespace.len() + name.name.len() + 1);
				s.push_str(&name.namespace);
				s.push('/');
				s.push_str(&name.name);
				strng::new(&s)
			},
			Backend::Invalid => strng::literal!("invalid"),
		}
	}

	pub fn backend_type(&self) -> cel::BackendType {
		match self {
			Backend::Service(_, _) => cel::BackendType::Service,
			Backend::Opaque(_, _) => cel::BackendType::Static,
			Backend::MCP(_, _) => cel::BackendType::MCP,
			Backend::AI(_, _) | Backend::LLMRouter(_, _) => cel::BackendType::AI,
			Backend::Aws(_, _) => cel::BackendType::Unknown,
			Backend::Dynamic(_, _) => cel::BackendType::Dynamic,
			Backend::Internal(_, _) => cel::BackendType::Unknown,
			Backend::Invalid => cel::BackendType::Unknown,
		}
	}

	pub fn backend_protocol(&self) -> Option<cel::BackendProtocol> {
		match self {
			Backend::MCP(_, _) => Some(cel::BackendProtocol::mcp),
			Backend::AI(_, _) | Backend::LLMRouter(_, _) => Some(cel::BackendProtocol::llm),
			_ => None,
		}
	}

	pub fn backend_info(&self) -> BackendInfo {
		BackendInfo {
			backend_type: self.backend_type(),
			backend_name: self.name(),
		}
	}
}

#[derive(Debug, Clone)]
pub struct BackendInfo {
	pub backend_type: cel::BackendType,
	pub backend_name: Strng,
}

/// Controls how upstream tool/prompt names are exposed to clients.
#[apply(schema_enum!)]
#[derive(Default)]
pub enum McpPrefixMode {
	/// Prefix names with the target name only when there are multiple targets.
	#[default]
	Conditional,
	/// Always prefix names, even with a single target.
	Always,
	/// Never prefix names; with multiple targets, calls are routed by looking
	/// up which target serves the name. Requires names to be unique across targets.
	Never,
}

#[apply(schema_ser_schema!)]
pub struct McpBackend {
	pub targets: Vec<Arc<McpTarget>>,
	pub stateful: bool,
	pub prefix_mode: McpPrefixMode,
	/// Behavior when one or more MCP targets fail to initialize or fail during fanout.
	/// Defaults to `failClosed`.
	pub failure_mode: FailureMode,
	#[serde(with = "crate::serdes::serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub session_idle_ttl: Duration,
	/// Interval at which SSE keep-alive comments are sent on long-lived MCP streams.
	/// Disabled when unset. Without it, a stream that legitimately carries no traffic
	/// (for example a `FailOpen` GET stream held open with no reachable upstream, or an
	/// idle session) is indistinguishable from a dead connection and is dropped by
	/// intermediaries such as load balancers and API gateways.
	#[serde(
		default,
		with = "crate::serdes::serde_dur_option",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub sse_keep_alive: Option<Duration>,
	/// When true, reject MCP requests whose Host/Origin is not localhost
	/// (`localhost`, `127.0.0.1`, `[::1]`, with optional port). Off by default:
	/// agentgateway is typically not a browser-facing localhost MCP server.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub dns_rebinding_protection: bool,
	/// Overrides for the MCP `serverInfo` and gateway instructions reported to clients on
	/// `initialize`/`server/discover` when multiplexing multiple targets. Unset fields fall
	/// back to the normal defaults.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub server: Option<McpServerOverrides>,
}

impl McpBackend {
	pub fn find(&self, name: &str) -> Option<Arc<McpTarget>> {
		self
			.targets
			.iter()
			.find(|target| target.name.as_str() == name)
			.cloned()
	}
}

/// Overrides for the MCP `serverInfo` (`name`/`version`/`title`) and the gateway
/// instructions preamble, applied only when multiplexing multiple targets.
#[apply(schema!)]
pub struct McpServerOverrides {
	/// Overrides `serverInfo.name`. Must be set together with `version` — setting only one
	/// would otherwise mix an overridden name with agentgateway's own version, or vice versa.
	/// Defaults to `agentgateway` when unset.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<Strng>,
	/// Overrides `serverInfo.version`. Must be set together with `name`, for the same reason.
	/// Defaults to the build version when unset.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub version: Option<Strng>,
	/// Overrides `serverInfo.title`. Unset by default.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub title: Option<Strng>,
	/// Overrides the gateway preamble prepended to merged upstream instructions.
	/// Defaults to a generic gateway description when unset.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub instructions: Option<Strng>,
}

impl McpServerOverrides {
	pub fn validate(&self) -> Result<(), String> {
		if self.name.is_some() != self.version.is_some() {
			return Err(
				"mcp server overrides: `name` and `version` must be set together, or left both unset"
					.to_string(),
			);
		}
		Ok(())
	}
}

#[apply(schema_ser_schema!)]
pub struct McpTarget {
	pub name: McpTargetName,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub condition: Option<Arc<crate::cel::Expression>>,
	#[serde(flatten)]
	pub spec: McpTargetSpec,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub list_cache: Option<McpListCache>,
	#[serde(skip)]
	pub list_responses: crate::mcp::ListResponses,
}

/// Caching for list pages (`tools/list`, `prompts/list`, ...) that the server does not mark as
/// cacheable for everyone: responses with `private` cache scope, `ttlMs: 0`, or no `ttlMs`.
/// `ttlMs: 0` is what most SDKs send by default, so it is treated like a missing hint.
/// Pages the server marks `public` with a positive `ttlMs` are always cached for that TTL.
#[apply(schema!)]
pub struct McpListCache {
	/// How long to cache a response. Capped by the server's `ttlMs` when it is positive.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub ttl: Duration,
	/// CEL expression identifying who may share a cached response. Requests that evaluate to the
	/// same string share entries; responses are not cached for requests where it does not
	/// evaluate to a string. Use verified identity such as `jwt.sub`: a client-controlled value
	/// such as a request header lets any client read another user's cached list. To share entries
	/// across all requests, use a constant string such as `"'all'"`.
	pub key: Arc<crate::cel::Expression>,
}

pub type McpTargetName = Strng;

// Gateway API SectionName: https://gateway-api.sigs.k8s.io/reference/spec/#sectionname
const MCP_TARGET_NAME_MAX_LEN: usize = 253;

static MCP_TARGET_NAME_RE: Lazy<Regex> = Lazy::new(|| {
	Regex::new(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$").unwrap()
});

pub fn validate_mcp_target_name(name: &str) -> Result<(), String> {
	if name.is_empty() {
		return Err("invalid MCP target name: must not be empty".to_string());
	}
	if name.len() > MCP_TARGET_NAME_MAX_LEN {
		return Err(format!(
			"invalid MCP target name {name:?}: length {} exceeds max {MCP_TARGET_NAME_MAX_LEN}",
			name.len()
		));
	}
	if !MCP_TARGET_NAME_RE.is_match(name) {
		return Err(format!(
			"invalid MCP target name {name:?}: must match Gateway API SectionName pattern (lowercase letters, digits, '-' and '.'; '+' and '_' are reserved MCP delimiters)"
		));
	}
	Ok(())
}

#[apply(schema_ser_schema!)]
pub enum McpTargetSpec {
	#[serde(rename = "sse")]
	Sse(SseTargetSpec),
	#[serde(rename = "mcp")]
	Mcp(StreamableHTTPTargetSpec),
	#[serde(rename = "stdio")]
	Stdio {
		cmd: String,
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		args: Vec<String>,
		#[serde(default, skip_serializing_if = "HashMap::is_empty")]
		env: HashMap<String, String>,
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		clear_env: bool,
	},
	#[serde(rename = "openapi")]
	OpenAPI(OpenAPITarget),
}

impl McpTargetSpec {
	pub fn backend(&self) -> Option<&SimpleBackendReference> {
		match self {
			McpTargetSpec::Sse(s) => Some(&s.backend),
			McpTargetSpec::Mcp(s) => Some(&s.backend),
			McpTargetSpec::OpenAPI(s) => Some(&s.backend),
			McpTargetSpec::Stdio { .. } => None,
		}
	}
}

#[apply(schema_ser_schema!)]
pub struct SseTargetSpec {
	pub backend: SimpleBackendReference,
	pub path: String,
}

#[apply(schema_ser_schema!)]
pub struct StreamableHTTPTargetSpec {
	pub backend: SimpleBackendReference,
	pub path: String,
}

#[apply(schema_ser_schema!)]
pub struct OpenAPITarget {
	pub backend: SimpleBackendReference,
	#[serde(skip_serializing)]
	#[cfg_attr(feature = "schema", schemars(with = "serde_json::value::RawValue"))]
	pub(crate) tools: crate::mcp::OpenAPITools,
	/// Path prepended to each operation path.
	pub prefix: String,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(with = "std::collections::HashMap<ListenerKey, Arc<Listener>>")
)]
pub struct ListenerSet {
	pub inner: HashMap<ListenerKey, Arc<Listener>>,
}

impl serde::Serialize for ListenerSet {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.inner.serialize(serializer)
	}
}

impl ListenerSet {
	pub fn from_list<const N: usize>(l: [Listener; N]) -> ListenerSet {
		let mut listeners = HashMap::with_capacity(l.len());
		for ls in l.into_iter() {
			listeners.insert(ls.key.clone(), Arc::new(ls));
		}
		ListenerSet { inner: listeners }
	}

	pub fn best_match(&self, host: &str) -> Option<Arc<Listener>> {
		self.best_match_filtered(host, |_| true)
	}

	/// Match only listeners with HTTP protocol (no TLS).
	pub fn best_match_http(&self, host: &str) -> Option<Arc<Listener>> {
		self.best_match_filtered(host, |p| matches!(p, ListenerProtocol::HTTP))
	}

	/// Match only listeners with TLS-capable protocol (HTTPS or TLS).
	pub fn best_match_tls(&self, host: &str) -> Option<Arc<Listener>> {
		self.best_match_filtered(host, |p| {
			matches!(p, ListenerProtocol::HTTPS(_) | ListenerProtocol::TLS(_))
		})
	}

	pub(crate) fn best_match_filtered(
		&self,
		host: &str,
		filter: impl Fn(&ListenerProtocol) -> bool,
	) -> Option<Arc<Listener>> {
		let host = trim_root_dot(host);
		if let Some(best) = self
			.inner
			.values()
			.filter(|l| filter(&l.protocol))
			.find(|l| trim_root_dot(&l.hostname).eq_ignore_ascii_case(host))
		{
			trace!("found best match for {host} (exact)");
			return Some(best.clone());
		}
		if let Some(best) = self
			.inner
			.values()
			.filter(|l| {
				filter(&l.protocol)
					&& l.hostname.starts_with("*")
					&& ends_with_ignore_ascii_case(host, &trim_root_dot(&l.hostname)[1..])
			})
			.max_by_key(|l| l.hostname.len())
		{
			trace!("found best match for {host} (wildcard {})", best.hostname);
			return Some(best.clone());
		}
		trace!("trying to find best match for {host} (empty hostname)");
		self
			.inner
			.values()
			.filter(|l| filter(&l.protocol))
			.find(|l| l.hostname.is_empty())
			.cloned()
	}

	pub fn insert(&mut self, v: Listener) {
		self.inner.insert(v.key.clone(), Arc::new(v));
	}

	pub fn contains(&self, key: &ListenerKey) -> bool {
		self.inner.contains_key(key)
	}

	pub fn get(&self, key: &ListenerKey) -> Option<&Listener> {
		self.inner.get(key).map(Arc::as_ref)
	}

	pub fn get_exactly_one(&self) -> anyhow::Result<Arc<Listener>> {
		if self.inner.len() != 1 {
			anyhow::bail!("expecting only one listener for TCP");
		}
		self
			.inner
			.iter()
			.next()
			.ok_or_else(|| anyhow::anyhow!("expecting one listener"))
			.map(|(_k, v)| v.clone())
	}

	pub fn remove(&mut self, key: &ListenerKey) -> Option<Arc<Listener>> {
		self.inner.remove(key)
	}

	pub fn iter(&self) -> impl Iterator<Item = &Listener> {
		self.inner.values().map(Arc::as_ref)
	}
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, Serialize)]
pub enum HostnameMatch {
	Exact(Strng),
	// *.example.com -> Wildcard(example.com)
	Wildcard(Strng),
	None,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, Serialize)]
pub enum HostnameMatchRef<'a> {
	Exact(&'a str),
	// *.example.com -> Wildcard(example.com)
	Wildcard(&'a str),
	None,
}
impl Equivalent<HostnameMatch> for HostnameMatchRef<'_> {
	fn equivalent(&self, key: &HostnameMatch) -> bool {
		self == &HostnameMatchRef::from(key)
	}
}

impl<'a> From<&'a HostnameMatch> for HostnameMatchRef<'a> {
	fn from(value: &'a HostnameMatch) -> Self {
		match value {
			HostnameMatch::Exact(e) => HostnameMatchRef::Exact(e.as_str()),
			HostnameMatch::Wildcard(w) => HostnameMatchRef::Wildcard(w.as_str()),
			HostnameMatch::None => HostnameMatchRef::None,
		}
	}
}

impl From<Strng> for HostnameMatch {
	fn from(s: Strng) -> Self {
		// Hostnames are case-insensitive; requests are looked up lowercased.
		let s = trim_root_dot(&s).to_ascii_lowercase();
		if let Some(s) = s.strip_prefix("*.") {
			HostnameMatch::Wildcard(strng::new(s))
		} else {
			HostnameMatch::Exact(strng::new(s))
		}
	}
}

impl HostnameMatch {
	pub fn all_matches_or_none<'a>(
		hostname: Option<&'a str>,
	) -> Box<dyn Iterator<Item = HostnameMatchRef<'a>> + '_> {
		match hostname {
			None => Box::new(std::iter::once(HostnameMatchRef::None)),
			Some(h) => Box::new(Self::all_matches(h)),
		}
	}
	pub fn all_matches<'a>(hostname: &'a str) -> impl Iterator<Item = HostnameMatchRef<'a>> + '_ {
		Self::all_actual_matches(hostname).chain(std::iter::once(HostnameMatchRef::None))
	}
	fn all_actual_matches<'a>(hostname: &'a str) -> impl Iterator<Item = HostnameMatchRef<'a>> + '_ {
		let hostname = trim_root_dot(hostname);
		let has_wildcard_prefix = hostname.starts_with("*.");

		let exact_match = if has_wildcard_prefix {
			None
		} else {
			Some(HostnameMatchRef::Exact(hostname))
		};

		let wildcards = hostname.char_indices().filter_map(move |(i, c)| {
			if c == '.' {
				Some(HostnameMatchRef::Wildcard(&hostname[i + 1..]))
			} else {
				None
			}
		});

		exact_match.into_iter().chain(wildcards)
	}
}

#[derive(Debug, Clone)]
pub struct SingleRouteMatch {
	route: Arc<Route>,
	index: usize,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(with = "std::collections::HashMap<RouteKey, Arc<Route>>")
)]
pub struct RouteSet {
	// Hostname -> []routes, sorted so that route matching can do a linear traversal
	inner: hashbrown::HashMap<HostnameMatch, Vec<SingleRouteMatch>>,
	// All routes
	all: HashMap<RouteKey, Arc<Route>>,
}

impl serde::Serialize for RouteSet {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.all.serialize(serializer)
	}
}

impl RouteSet {
	pub fn from_list(l: Vec<Route>) -> RouteSet {
		let mut rs = RouteSet::default();
		for ls in l.into_iter() {
			rs.insert(ls);
		}
		rs
	}

	pub fn get_hostname(
		&self,
		hnm: &HostnameMatchRef,
	) -> impl Iterator<Item = (&Arc<Route>, &RouteMatch)> {
		self.inner.get(hnm).into_iter().flatten().map(|rl| {
			(
				&rl.route,
				rl.route.matches.get(rl.index).expect("corrupted state"),
			)
		})
	}

	pub fn get_by_name(&self, name: &RouteName) -> Option<Arc<Route>> {
		self.all.values().find(|route| route.name == *name).cloned()
	}

	pub fn insert(&mut self, r: Route) {
		if self.all.contains_key(&r.key) {
			self.remove(&r.key);
		}
		let r = Arc::new(r);
		self.all.insert(r.key.clone(), r.clone());

		for hostname_match in Self::hostname_matchers(&r) {
			let v = self.inner.entry(hostname_match).or_default();
			for (idx, m) in r.matches.iter().enumerate() {
				let to_insert = v.binary_search_by(|existing| {
					let have_match = existing
						.route
						.matches
						.get(existing.index)
						.expect("corrupted state");

					cmp::Ordering::reverse(Self::compare_route(
						(m, &r.key),
						(have_match, &existing.route.key),
					))
				});
				let insert_idx = to_insert.unwrap_or_else(|pos| pos);
				v.insert(
					insert_idx,
					SingleRouteMatch {
						route: r.clone(),
						index: idx,
					},
				);
			}
		}
	}

	fn compare_route(a: (&RouteMatch, &RouteKey), b: (&RouteMatch, &RouteKey)) -> Ordering {
		let (a, a_key) = a;
		let (b, b_key) = b;
		// Compare RouteMatch according to Gateway API sorting requirements
		// 1. Path match type (Exact > PathPrefix > Regex)
		let path_rank1 = get_path_rank(&a.path);
		let path_rank2 = get_path_rank(&b.path);
		if path_rank1 != path_rank2 {
			return cmp::Ordering::reverse(path_rank1.cmp(&path_rank2));
		}
		// 2. Path length (longer paths first)
		let path_len1 = get_path_length(&a.path);
		let path_len2 = get_path_length(&b.path);
		if path_len1 != path_len2 {
			return cmp::Ordering::reverse(path_len1.cmp(&path_len2)); // Reverse order for longer first
		}
		// 3. Method match (routes with method matches first)
		let method1 = a.method.is_some();
		let method2 = b.method.is_some();
		if method1 != method2 {
			return cmp::Ordering::reverse(method1.cmp(&method2));
		}
		// 4. Number of header matches (more headers first)
		let header_count1 = a.headers.len();
		let header_count2 = b.headers.len();
		if header_count1 != header_count2 {
			return cmp::Ordering::reverse(header_count1.cmp(&header_count2));
		}
		// 5. Number of query matches (more query params first)
		let query_count1 = a.query.len();
		let query_count2 = b.query.len();
		if query_count1 != query_count2 {
			return cmp::Ordering::reverse(query_count1.cmp(&query_count2));
		}
		// Finally, by order in the route list. This is the tie-breaker
		a_key.cmp(b_key)
	}

	pub fn contains(&self, key: &RouteKey) -> bool {
		self.all.contains_key(key)
	}

	pub fn remove(&mut self, key: &RouteKey) {
		let Some(old_route) = self.all.remove(key) else {
			return;
		};

		for hostname_match in Self::hostname_matchers(&old_route) {
			let entry = self
				.inner
				.entry(hostname_match)
				.and_modify(|v| v.retain(|r| &r.route.key != key));
			match entry {
				hashbrown::hash_map::Entry::Occupied(v) => {
					if v.get().is_empty() {
						v.remove();
					}
				},
				hashbrown::hash_map::Entry::Vacant(_) => {},
			}
		}
	}

	fn hostname_matchers(r: &Route) -> Vec<HostnameMatch> {
		if r.hostnames.is_empty() {
			vec![HostnameMatch::None]
		} else {
			r.hostnames
				.iter()
				.map(|h| HostnameMatch::from(h.clone()))
				.collect()
		}
	}

	pub fn is_empty(&self) -> bool {
		self.inner.is_empty()
	}

	pub fn iter(&self) -> impl Iterator<Item = &Arc<Route>> {
		self.all.values()
	}
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(with = "std::collections::HashMap<RouteKey, TCPRoute>")
)]
pub struct TCPRouteSet {
	// Hostname -> []routes, sorted so that route matching can do a linear traversal
	inner: hashbrown::HashMap<HostnameMatch, Vec<RouteKey>>,
	// All routes
	all: HashMap<RouteKey, TCPRoute>,
}

impl serde::Serialize for TCPRouteSet {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.all.serialize(serializer)
	}
}

impl TCPRouteSet {
	pub fn from_list(l: Vec<TCPRoute>) -> Self {
		let mut rs = Self::default();
		for ls in l.into_iter() {
			rs.insert(ls);
		}
		rs
	}

	pub fn get_hostname(&self, hnm: &HostnameMatchRef) -> Option<&TCPRoute> {
		self
			.inner
			.get(hnm)
			.and_then(|r| r.first())
			.and_then(|rl| self.all.get(rl))
	}

	/// All routes for a hostname, in precedence order (oldest/alphabetical key first).
	pub fn get_hostname_routes(&self, hnm: &HostnameMatchRef) -> impl Iterator<Item = &TCPRoute> {
		self
			.inner
			.get(hnm)
			.into_iter()
			.flatten()
			.filter_map(|rl| self.all.get(rl))
	}

	pub fn insert(&mut self, r: TCPRoute) {
		if self.all.contains_key(&r.key) {
			self.remove(&r.key);
		}
		// Insert the route into all HashMap first so it's available during binary search
		self.all.insert(r.key.clone(), r.clone());

		for hostname_match in Self::hostname_matchers(&r) {
			let v = self.inner.entry(hostname_match).or_default();
			let to_insert = v.binary_search_by(|existing| existing.cmp(&r.key));
			let insert_idx = to_insert.unwrap_or_else(|pos| pos);
			v.insert(insert_idx, r.key.clone());
		}
	}

	pub fn contains(&self, key: &RouteKey) -> bool {
		self.all.contains_key(key)
	}

	pub fn remove(&mut self, key: &RouteKey) {
		let Some(old_route) = self.all.remove(key) else {
			return;
		};

		for hostname_match in Self::hostname_matchers(&old_route) {
			let entry = self
				.inner
				.entry(hostname_match)
				.and_modify(|v| v.retain(|r| r != key));
			match entry {
				hashbrown::hash_map::Entry::Occupied(v) => {
					if v.get().is_empty() {
						v.remove();
					}
				},
				hashbrown::hash_map::Entry::Vacant(_) => {},
			}
		}
	}

	fn hostname_matchers(r: &TCPRoute) -> Vec<HostnameMatch> {
		if r.hostnames.is_empty() {
			vec![HostnameMatch::None]
		} else {
			r.hostnames
				.iter()
				.map(|h| HostnameMatch::from(h.clone()))
				.collect()
		}
	}

	pub fn is_empty(&self) -> bool {
		self.inner.is_empty()
	}
}

// Helper functions for RouteMatch comparison
fn get_path_rank(path: &PathMatch) -> i32 {
	match path {
		// Best match: exact
		PathMatch::Exact(_) => 3,
		// Prefix/Regex -- we will defer to the length
		PathMatch::PathPrefix(_) => 2,
		PathMatch::Regex(_) => 2,
		PathMatch::Invalid => 0,
	}
}

fn get_path_length(path: &PathMatch) -> usize {
	match path {
		PathMatch::Exact(s) => s.len(),
		PathMatch::PathPrefix(s) => s.len(),
		PathMatch::Regex(r) => PathMatch::regex_pattern(r).len(),
		PathMatch::Invalid => 0,
	}
}

#[derive(Debug, Eq, PartialEq, Clone, Copy, serde::Serialize)]
pub enum IpFamily {
	Dual,
	IPv4,
	IPv6,
}

pub type PolicyKey = Strng;
pub type BackendKey = Strng;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetedPolicy {
	pub key: PolicyKey,
	pub name: Option<TypedResourceName>,
	pub target: PolicyTarget,
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub creation_timestamp: i64,
	#[serde(default, skip_serializing_if = "PolicyInheritance::is_default")]
	pub inheritance: PolicyInheritance,
	pub policy: PolicyType,
}

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PolicyInheritance {
	#[default]
	Default,
	Override,
}

impl PolicyInheritance {
	pub fn is_default(&self) -> bool {
		matches!(self, Self::Default)
	}
}

/// Configuration for dynamic tracing policy
#[apply(schema!)]
pub struct TracingConfig {
	/// Backend that receives exported traces and policies used when connecting to it.
	#[serde(flatten)]
	pub target: RetryableBackend,
	/// Span attributes to add, keyed by attribute name.
	#[serde(default)]
	pub attributes: OrderedStringMap<Arc<cel::Expression>>,
	/// Resource attributes to add to the tracer provider (OTel `Resource`).
	/// This can be used to set things like `service.name` dynamically.
	#[serde(default)]
	pub resources: OrderedStringMap<Arc<cel::Expression>>,
	/// Attribute keys to remove from the emitted span attributes.
	///
	/// This is applied before `attributes` are evaluated/added, so it can be used to drop
	/// default attributes or avoid duplication.
	#[serde(default)]
	pub remove: Vec<String>,
	/// Optional per-policy override for random sampling. If set, overrides global config for
	/// requests that use this frontend policy.
	#[serde(default, deserialize_with = "deserialize_sampling_expr_opt")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<crate::StringBoolFloat>"))]
	pub random_sampling: Option<Arc<cel::Expression>>,
	/// Optional per-policy override for client sampling. If set, overrides global config for
	/// requests that use this frontend policy. Only applies to requests arriving with a sampled
	/// `traceparent` (`-01`); use `parentNotSampled` for requests whose trace is not sampled.
	#[serde(default, deserialize_with = "deserialize_sampling_expr_opt")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<crate::StringBoolFloat>"))]
	pub client_sampling: Option<Arc<cel::Expression>>,
	/// Whether to trace a request that arrives with a `traceparent` whose sampled flag is unset
	/// (`-00`), meaning the client asked for it not to be traced. When this is `true` the request
	/// is traced anyway, and `-01` is sent upstream so downstream services trace it too. If
	/// unspecified, the client's choice is honored and the request is not traced.
	///
	/// Only one of `randomSampling`, `clientSampling` and `parentNotSampled` applies to any given
	/// request; the incoming `traceparent` decides which.
	#[serde(default, deserialize_with = "deserialize_sampling_expr_opt")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<crate::StringBoolFloat>"))]
	pub parent_not_sampled: Option<Arc<cel::Expression>>,
	/// Optional CEL filter with KEEP semantics. When set, only requests for which the expression
	/// evaluates to `true` have their trace span(s) exported; all other spans are dropped. When
	/// unset, no filtering is applied (all sampled spans are exported). Composes after sampling
	/// (only sampled spans are evaluated). This matches `accessLog.filter` (keep-semantics):
	/// `true` keeps. Missing/errored fields evaluate to `false`, so on eval error the span is
	/// dropped (fail closed).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub filter: Option<Arc<cel::Expression>>,
	/// OTLP HTTP path used to export traces.
	#[serde(default = "default_otlp_path")]
	pub path: String,
	/// OTLP protocol used to export traces. Defaults to HTTP.
	#[serde(default)]
	pub protocol: TracingProtocol,
	/// Batching and queueing of exported spans.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub export: Option<crate::telemetry::otlp::OtlpExport>,
}

fn default_otlp_path() -> String {
	"/v1/traces".to_string()
}

fn deserialize_sampling_expr_opt<'de, D>(
	deserializer: D,
) -> Result<Option<Arc<cel::Expression>>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	let v = Option::<crate::StringBoolFloat>::deserialize(deserializer)?;
	v.map(|v| cel::Expression::new_strict(&v.0))
		.transpose()
		.map(|o| o.map(Arc::new))
		.map_err(|e| serde::de::Error::custom(e.to_string()))
}

#[derive(serde::Serialize, serde::Deserialize, Default, Copy, Eq, PartialEq, Clone, Debug)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(crate::JsonSchema))]
pub enum TracingProtocol {
	/// Export over OTLP/gRPC.
	#[default]
	Grpc,
	/// Export over OTLP/HTTP.
	Http,
}

/// TracingPolicy holds both the configuration and the compiled OpenTelemetry tracer
#[derive(Clone, Debug)]
pub struct TracingPolicy {
	pub config: TracingConfig,
	/// CEL fields used by the tracer for span attributes. Stored so we can lazily
	/// create the tracer at first use with the correct attribute set.
	pub fields: Arc<crate::telemetry::log::LoggingFields>,
	/// Lazily initialized tracer. Created on first access in the dataplane
	/// using a PolicyClient so that backend routing and auth can be applied.
	pub tracer: once_cell::sync::OnceCell<Arc<crate::telemetry::trc::Tracer>>,
}

impl serde::Serialize for TracingPolicy {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		self.config.serialize(serializer)
	}
}

impl TracingPolicy {
	pub fn get_or_init(
		&self,
		policy_client: crate::proxy::httpproxy::PolicyClient,
	) -> anyhow::Result<&Arc<crate::telemetry::trc::Tracer>> {
		self.tracer.get_or_try_init(|| {
			let tracer =
				crate::telemetry::trc::Tracer::new(&self.config, self.fields.clone(), policy_client)?;
			Ok(Arc::new(tracer))
		})
	}
}

#[derive(Clone, Debug)]
pub struct AccessLogPolicy {
	pub config: crate::types::frontend::OtlpLoggingConfig,
	pub logger: once_cell::sync::OnceCell<Arc<crate::telemetry::log::OtelAccessLogger>>,
}

impl AccessLogPolicy {
	pub fn get_or_init(
		&self,
		policy_client: crate::proxy::httpproxy::PolicyClient,
	) -> anyhow::Result<&Arc<crate::telemetry::log::OtelAccessLogger>> {
		self.logger.get_or_try_init(|| {
			let logger = crate::telemetry::log::OtelAccessLogger::new(
				policy_client,
				&self.config.target,
				self.config.protocol,
				&self.config.path,
				self.config.export.as_ref(),
			)?;
			Ok(Arc::new(logger))
		})
	}
}

impl serde::Serialize for AccessLogPolicy {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		self.config.serialize(serializer)
	}
}

impl From<BackendTrafficPolicy> for PolicyType {
	fn from(value: BackendTrafficPolicy) -> Self {
		Self::Backend(value)
	}
}

impl From<FrontendPolicy> for PolicyType {
	fn from(value: FrontendPolicy) -> Self {
		Self::Frontend(value)
	}
}

impl From<TrafficPolicy> for PolicyType {
	fn from(value: TrafficPolicy) -> Self {
		// Default to route for simplicity.
		(value, PolicyPhase::Route).into()
	}
}
impl From<(TrafficPolicy, PolicyPhase)> for PolicyType {
	fn from((p, phase): (TrafficPolicy, PolicyPhase)) -> Self {
		Self::Traffic(PhasedTrafficPolicy { phase, policy: p })
	}
}

#[apply(schema!)]
#[derive(Copy, Default, Eq, PartialEq)]
pub enum PolicyPhase {
	#[default]
	Route,
	Gateway,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhasedTrafficPolicy {
	pub phase: PolicyPhase,
	#[serde(flatten)]
	pub policy: TrafficPolicy,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PolicyType {
	Frontend(FrontendPolicy),
	Traffic(PhasedTrafficPolicy),
	Backend(BackendTrafficPolicy),
}

impl PolicyType {
	pub fn as_traffic_gateway_phase(&self) -> Option<&TrafficPolicy> {
		match self {
			PolicyType::Traffic(t) if t.phase == PolicyPhase::Gateway => Some(&t.policy),
			_ => None,
		}
	}
	pub fn as_traffic_route_phase(&self) -> Option<&TrafficPolicy> {
		match self {
			PolicyType::Traffic(t) if t.phase == PolicyPhase::Route => Some(&t.policy),
			_ => None,
		}
	}
	pub fn as_backend(&self) -> Option<&BackendTrafficPolicy> {
		match self {
			PolicyType::Backend(t) => Some(t),
			_ => None,
		}
	}
	pub fn as_frontend(&self) -> Option<&FrontendPolicy> {
		match self {
			PolicyType::Frontend(t) => Some(t),
			_ => None,
		}
	}
}

pub type RouteTarget = RouteName;

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub struct ListenerSetTarget {
	/// Name of the listener set resource.
	pub name: Strng,
	/// Namespace of the listener set resource.
	pub namespace: Strng,
	/// Specific listener within the listener set to target.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub section: Option<Strng>,
}

#[apply(schema!)]
#[derive(Hash, Eq, PartialEq)]
pub enum PolicyTarget {
	Gateway(ListenerTarget),
	Route(RouteTarget),
	Backend(BackendTarget),
	ListenerSet(ListenerSetTarget),
}

impl PolicyTarget {
	pub fn validate(&self) -> anyhow::Result<()> {
		if let PolicyTarget::Gateway(target) = self {
			target.validate()?;
		}
		Ok(())
	}
}

impl Equivalent<PolicyTarget> for PolicyTargetRef<'_> {
	fn equivalent(&self, key: &PolicyTarget) -> bool {
		self == &PolicyTargetRef::from(key)
	}
}

#[derive(Hash, Eq, PartialEq)]
pub enum PolicyTargetRef<'a> {
	Gateway {
		gateway_name: &'a str,
		gateway_namespace: &'a str,
		listener_name: Option<&'a str>,
		port: Option<u16>,
	},
	Route {
		name: &'a str,
		namespace: &'a str,
		rule_name: Option<&'a str>,
		kind: Option<&'a str>,
	},
	Backend(BackendTargetRef<'a>),
	ListenerSet {
		name: &'a str,
		namespace: &'a str,
		section: Option<&'a str>,
	},
}

impl<'a> From<&'a PolicyTarget> for PolicyTargetRef<'a> {
	fn from(value: &'a PolicyTarget) -> Self {
		match value {
			PolicyTarget::Gateway(v) => PolicyTargetRef::Gateway {
				gateway_name: &v.gateway_name,
				gateway_namespace: v.gateway_namespace.as_ref(),
				listener_name: v.listener_name.as_deref(),
				port: v.port,
			},
			PolicyTarget::Route(v) => PolicyTargetRef::Route {
				name: &v.name,
				namespace: v.namespace.as_ref(),
				rule_name: v.rule_name.as_deref(),
				kind: v.kind.as_deref(),
			},
			PolicyTarget::Backend(v) => PolicyTargetRef::Backend(v.into()),
			PolicyTarget::ListenerSet(v) => PolicyTargetRef::ListenerSet {
				name: v.name.as_ref(),
				namespace: v.namespace.as_ref(),
				section: v.section.as_deref(),
			},
		}
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FrontendPolicy {
	#[serde(rename = "http")]
	HTTP(frontend::HTTP),
	#[serde(rename = "tls")]
	TLS(frontend::TLS),
	#[serde(rename = "tcp")]
	TCP(frontend::TCP),
	NetworkAuthorization(frontend::NetworkAuthorization),
	NetworkExtAuthz(Arc<ext_authz::ExtAuthz>),
	SubstrateEgressActorResolution(crate::http::substrate::EgressActorResolution),
	Proxy(frontend::Proxy),
	Connect(frontend::Connect),
	AccessLog(frontend::LoggingPolicy),
	Tracing(Arc<TracingPolicy>),
	Metrics(frontend::MetricsFieldsPolicy),
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TrafficPolicy {
	Timeout(timeout::Policy),
	Retry(retry::Policy),
	Delay(http::delay::Policy),
	#[serde(rename = "ai")]
	AI(Arc<llm::Policy>),
	Authorization(Authorization),
	RequireAuthentication(RequestPolicy<crate::http::require_authentication::RequireAuthentication>),
	LocalRateLimit(RequestPolicy<crate::http::localratelimit::RateLimits>),
	ConcurrencyLimit(RequestPolicy<crate::http::concurrencylimit::ConcurrencyLimits>),
	RemoteRateLimit(RequestPolicy<remoteratelimit::RemoteRateLimit>),
	ExtAuthz(RequestPolicy<ext_authz::ExtAuthz>),
	SubstrateEgress(RequestPolicy<crate::http::substrate::SubstrateEgress>),
	SubstrateIngress(RequestPolicy<crate::http::substrate::SubstrateIngress>),
	ExtProc(RequestPolicy<ext_proc::ExtProc>),
	JwtAuth(RequestPolicy<JwtAuthentication>),
	Oidc(RequestPolicy<crate::http::oidc::OidcAuthentication>),
	BasicAuth(RequestPolicy<crate::http::basicauth::BasicAuthentication>),
	#[serde(rename = "apiKey")]
	APIKey(RequestPolicy<crate::http::apikey::APIKeyAuthentication>),
	Transformation(RequestPolicy<crate::http::transformation_cel::Transformation>),
	Csrf(RequestPolicy<crate::http::csrf::Csrf>),

	RequestHeaderModifier(RequestPolicy<filters::HeaderModifier>),
	ResponseHeaderModifier(RequestPolicy<filters::HeaderModifier>),
	RequestRedirect(RequestPolicy<filters::RequestRedirect>),
	UrlRewrite(RequestPolicy<filters::UrlRewrite>),
	HostRewrite(agent::HostRedirectOverride),
	RequestMirror(Vec<filters::RequestMirror>),
	DirectResponse(RequestPolicy<filters::DirectResponse>),
	Buffer(RequestPolicy<http::buffer::Buffer>),
	Compression(RequestPolicy<http::compression::Compression>),
	#[serde(rename = "cors")]
	CORS(RequestPolicy<http::cors::Cors>),
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BackendTrafficPolicy {
	Authorization(Authorization),
	McpAuthorization(McpAuthorization),
	McpAuthentication(McpAuthentication),
	McpGuardrails(Arc<crate::mcp::guardrails::McpGuardrails>),
	A2a(A2aPolicy),
	#[serde(rename = "http")]
	HTTP(backend::HTTP),
	#[serde(rename = "tcp")]
	TCP(backend::TCP),
	Tunnel(backend::Tunnel),
	#[serde(rename = "backendTLS")]
	BackendTLS(http::backendtls::BackendTLS),
	BackendAuth(BackendAuth),
	InferenceRouting(ext_proc::InferenceRouting),
	#[serde(rename = "ai")]
	AI(Arc<llm::Policy>),
	ExtAuthz(Arc<ext_authz::ExtAuthz>),
	SessionAffinity(http::sessionaffinity::Policy),
	Transformation(Arc<crate::http::transformation_cel::Transformation>),
	Health(health::Policy),

	RequestHeaderModifier(filters::HeaderModifier),
	ResponseHeaderModifier(Arc<filters::HeaderModifier>),
	RequestRedirect(filters::RequestRedirect),
	UrlRewrite(filters::UrlRewrite),
	RequestMirror(Vec<filters::RequestMirror>),
}

impl BackendTrafficPolicy {
	pub fn backend_auth(auth: BackendAuthKind) -> Self {
		Self::BackendAuth(BackendAuth::new(auth))
	}
	pub fn backend_auth_credentials(credentials: Vec<BackendAuthCredential>) -> Self {
		Self::BackendAuth(BackendAuth {
			kind: None,
			credentials,
		})
	}
}

#[apply(schema!)]
pub struct A2aPolicy {}

#[apply(schema!)]
pub struct Authorization(pub Arc<RuleSet>);

// Do not use schema! as it will reject the `extra` field
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ResourceMetadata {
	#[serde(flatten)]
	pub extra: BTreeMap<String, Value>,
}

impl ResourceMetadata {
	/// Build RFC-compliant JSON for the protected resource metadata.
	///
	/// - Defaults computed `resource` and `authorization_servers`.
	/// - Converts any additional config keys from camelCase to snake_case.
	/// - Adds MCP-specific fields used by the gateway.
	pub fn to_rfc_json(&self, resource_uri: String, issuer: String) -> Value {
		let mut map = serde_json::Map::new();

		// Computed fields. User can override them if they explicitly configure them.
		map.insert("resource".into(), Value::String(resource_uri));
		map.insert(
			"authorization_servers".into(),
			Value::Array(vec![Value::String(issuer)]),
		);
		// MCP-specific additions
		map.insert(
			"mcp_protocol_version".into(),
			Value::String("2025-06-18".into()),
		);
		map.insert("resource_type".into(), Value::String("mcp-server".into()));

		// Copy user-provided extra keys, converting to snake_case
		for (key, value) in &self.extra {
			let snake = key.to_snake_case();
			map.insert(snake, value.clone());
		}

		Value::Object(map)
	}
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JwtAuthentication {
	#[serde(flatten)]
	pub jwt: crate::http::jwt::Jwt,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub mcp: Option<McpAuthentication>,
}

impl store::RequestPolicyTrait for JwtAuthentication {
	async fn apply(
		&self,
		client: &crate::proxy::httpproxy::PolicyClient,
		log: &mut crate::telemetry::log::RequestLog,
		req: &mut crate::http::Request,
	) -> Result<crate::http::PolicyResponse, ProxyError> {
		if let Some(auth) = &self.mcp {
			if !crate::mcp::auth::is_well_known_endpoint(req.uri().path()) {
				self.jwt.apply(Some(log), req).await.map_err(|e| {
					crate::mcp::auth::create_auth_required_response(
						crate::proxy::ProxyError::JwtAuthenticationFailure(e),
						req,
						auth,
					)
				})?;
			}

			if let Some(resp) = crate::mcp::auth::handle_mcp_request(req, auth, client).await? {
				return Err(ProxyError::direct_response(resp));
			}
			return Ok(crate::http::PolicyResponse::default());
		}

		self
			.jwt
			.apply(Some(log), req)
			.await
			.map_err(crate::proxy::ProxyError::JwtAuthenticationFailure)?;
		Ok(crate::http::PolicyResponse::default())
	}

	fn expressions(&self) -> impl Iterator<Item = &crate::cel::Expression> {
		self.jwt.expressions()
	}
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpAuthentication {
	pub issuer: String,
	pub audiences: Vec<String>,
	pub provider: Option<McpIDP>,
	pub resource_metadata: ResourceMetadata,
	pub jwt_validator: Arc<crate::http::jwt::Jwt>,
	pub mode: McpAuthenticationMode,
	pub client_id: Option<String>,
	#[serde(
		skip_serializing_if = "Option::is_none",
		serialize_with = "crate::serdes::ser_redact"
	)]
	pub client_secret: Option<SecretString>,
	/// Enable broker-callback mode (Entra provider): present Entra one registered callback URL
	/// for every MCP client and relay the authorization code back to each client's own redirect.
	pub broker_callback: bool,
	/// HMAC key that signs the stateless broker-callback state token. Required when
	/// `broker_callback` is set.
	#[serde(
		skip_serializing_if = "Option::is_none",
		serialize_with = "crate::serdes::ser_redact"
	)]
	pub signing_key: Option<SecretString>,
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum McpAuthenticationMode {
	/// A valid token, issued by a configured issuer, must be present.
	/// This is the default option.
	#[default]
	Strict,
	/// If a token exists, validate it.
	/// Warning: this allows requests without a JWT token! Additionally, 401 errors will not be returned,
	/// which will not trigger clients to initiate an oauth flow.
	Optional,
	/// Requests are never rejected. This is useful for usage of claims in later steps (authorization, logging, etc).
	/// Warning: this allows requests without a JWT token! Additionally, 401 errors will not be returned,
	/// which will not trigger clients to initiate an oauth flow.
	Permissive,
}

impl From<McpAuthenticationMode> for crate::http::jwt::Mode {
	fn from(value: McpAuthenticationMode) -> crate::http::jwt::Mode {
		match value {
			McpAuthenticationMode::Strict => crate::http::jwt::Mode::Strict,
			McpAuthenticationMode::Optional => crate::http::jwt::Mode::Optional,
			McpAuthenticationMode::Permissive => crate::http::jwt::Mode::Permissive,
		}
	}
}

// Non-xds config for MCP authentication
#[apply(schema_de!)]
pub struct LocalMcpAuthentication {
	/// Expected token issuer, matched against the JWT `iss` claim.
	pub issuer: String,
	/// Accepted token audiences, matched against the JWT `aud` claim.
	/// If unset, audience validation is disabled.
	pub audiences: Option<Vec<String>>,
	/// Identity provider type used to derive MCP authorization metadata and default JWKS URLs.
	pub provider: Option<McpIDP>,
	/// Protected resource metadata returned to MCP clients.
	pub resource_metadata: ResourceMetadata,
	/// JSON Web Key Set used to verify token signatures. Can be inline, from a file, or fetched remotely.
	/// If omitted, the JWKS URL is derived from the issuer and provider.
	#[serde(default)]
	pub jwks: Option<FileInlineOrRemote>,
	/// Controls whether MCP requests must include a valid JWT.
	#[serde(default)]
	pub mode: McpAuthenticationMode,
	/// Where to read the JWT from in incoming MCP requests.
	#[serde(default)]
	pub authorization_location: http::auth::AuthorizationLocation,
	/// Claim requirements to enforce after the token signature is verified.
	#[serde(default)]
	pub jwt_validation_options: http::jwt::JWTValidationOptions,
	/// OAuth client ID advertised to MCP clients when needed.
	pub client_id: Option<String>,
	/// OAuth client secret injected into proxied token requests for confidential clients.
	/// Currently used by the `entra` provider, whose Web-platform app registrations require a
	/// client secret at the token endpoint.
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub client_secret: Option<SecretString>,
	/// Broker-callback mode for the `entra` provider. When enabled, the gateway presents Entra a
	/// single, pre-registered Web redirect (`<served-metadata-path>/callback`) for every MCP
	/// client, then relays Entra's authorization code back to each client's own redirect URI. This
	/// collapses Entra's per-client redirect-URI registration (Entra has no DCR) to one URL and
	/// keeps every sign-in classified as a browser flow. Requires `signingKey` and `clientId`.
	/// Defaults to `false` (plain pass-through: Entra sees each client's own redirect URI).
	#[serde(default)]
	pub broker_callback: bool,
	/// HMAC-SHA256 key used to sign the stateless broker-callback state token. **Required when
	/// `brokerCallback` is enabled.** It is dedicated to callback integrity and is independent of
	/// `clientSecret` and the OAuth client credential, so it also works for public-client
	/// registrations and can be rotated on its own. The key is stable across gateway replicas, so
	/// any replica can verify a state token another replica issued (no shared session store).
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub signing_key: Option<SecretString>,
}

impl LocalMcpAuthentication {
	/// Derive the JWKS URL from the issuer and provider, for configs that do not set `jwks`.
	fn derived_jwks_url(&self) -> anyhow::Result<::http::Uri> {
		let issuer = self.issuer.trim_end_matches('/');
		Ok(match &self.provider {
			None | Some(McpIDP::Auth0 { .. }) | Some(McpIDP::Okta { .. }) => {
				format!("{issuer}/.well-known/jwks.json").parse()?
			},
			Some(McpIDP::Descope {}) => {
				// For agentic issuers (https://api.descope.com/v1/apps/agentic/{project-id}/{server-id}),
				// JWKS lives at the project level: https://api.descope.com/{project-id}/.well-known/jwks.json
				let parsed: url::Url = self.issuer.parse()?;
				let segments: Vec<&str> = parsed.path().trim_start_matches('/').split('/').collect();
				if segments.len() >= 5
					&& segments[0] == "v1"
					&& segments[1] == "apps"
					&& segments[2] == "agentic"
				{
					let project_id = segments[3];
					let base = format!(
						"{}://{}/{}",
						parsed.scheme(),
						parsed.host_str().unwrap_or_default(),
						project_id
					);
					format!("{base}/.well-known/jwks.json").parse()?
				} else {
					format!("{issuer}/.well-known/jwks.json").parse()?
				}
			},
			Some(McpIDP::Keycloak { .. }) => format!("{issuer}/protocol/openid-connect/certs").parse()?,
			Some(McpIDP::Authentik {}) => {
				// authentik issuers look like https://<host>/application/o/<app-slug>/
				// (note the trailing slash) and serve JWKS at {issuer}/jwks/.
				format!("{issuer}/jwks/").parse()?
			},
			Some(McpIDP::Entra { .. }) => http::oauth::entra_endpoints(&self.issuer)
				.map_err(|e| anyhow!(e))?
				.jwks_uri
				.parse()?,
		})
	}

	pub fn as_jwt(&self) -> anyhow::Result<http::jwt::LocalJwtConfig> {
		let jwks = match &self.jwks {
			None => FileInlineOrRemote::Remote {
				url: self.derived_jwks_url()?,
			},
			Some(FileInlineOrRemote::Remote { url }) => FileInlineOrRemote::Remote {
				url: if !url.to_string().is_empty() {
					url.clone()
				} else {
					self.derived_jwks_url()?
				},
			},
			Some(jwks @ (FileInlineOrRemote::Inline(_) | FileInlineOrRemote::File { .. })) => {
				jwks.clone()
			},
		};

		Ok(http::jwt::LocalJwtConfig::Single {
			mode: self.mode.into(),
			location: self.authorization_location.clone(),
			preserve_token: false,
			issuer: self.issuer.clone(),
			audiences: self.audiences.clone(),
			jwks,
			jwt_validation_options: self.jwt_validation_options.clone(),
		})
	}

	/// Translate the local (file/env) config into a runtime `McpAuthentication` with a ready validator.
	pub async fn translate(
		&self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<McpAuthentication> {
		if self.broker_callback {
			anyhow::ensure!(
				matches!(self.provider, Some(McpIDP::Entra {})),
				"mcpAuthentication.brokerCallback is only supported by the entra provider"
			);
			anyhow::ensure!(
				self.signing_key.is_some(),
				"mcpAuthentication.brokerCallback requires signingKey to be set"
			);
			anyhow::ensure!(
				self.client_id.is_some(),
				"mcpAuthentication.brokerCallback requires clientId to be set"
			);
		}
		let jwt_cfg = self.as_jwt()?;
		let jwt = jwt_cfg.try_into(resources).await?;
		Ok(McpAuthentication {
			issuer: self.issuer.clone(),
			audiences: self.audiences.clone().unwrap_or_default(),
			provider: self.provider.clone(),
			resource_metadata: self.resource_metadata.clone(),
			jwt_validator: Arc::new(jwt),
			mode: self.mode,
			client_id: self.client_id.clone(),
			client_secret: self.client_secret.clone(),
			broker_callback: self.broker_callback,
			signing_key: self.signing_key.clone(),
		})
	}
}

#[apply(schema!)]
pub enum McpIDP {
	Auth0 {},
	Keycloak {},
	Okta {},
	Descope {},
	Authentik {},
	Entra {},
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "String"))]
pub enum Target {
	Address(SocketAddr),
	Hostname(Strng, u16),
	/// Unix domain socket path (e.g., "unix:/path/to/socket")
	UnixSocket(PathBuf),
}

impl<'de> serde::Deserialize<'de> for Target {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		serdes::de_parse(deserializer)
	}
}

impl serde::Serialize for Target {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		serializer.serialize_str(&self.to_string())
	}
}

impl From<(&str, u16)> for Target {
	fn from((host, port): (&str, u16)) -> Self {
		let ip = host
			.strip_prefix('[')
			.and_then(|h| h.strip_suffix(']'))
			.unwrap_or(host);
		match ip.parse::<IpAddr>() {
			Ok(target) => Target::Address(SocketAddr::new(target, port)),
			Err(_) => Target::Hostname(host.into(), port),
		}
	}
}

impl TryFrom<&str> for Target {
	type Error = anyhow::Error;

	fn try_from(hostport: &str) -> Result<Self, Self::Error> {
		// Check for unix socket prefix
		if let Some(path) = hostport.strip_prefix("unix:") {
			return Ok(Target::UnixSocket(PathBuf::from(path)));
		}
		// Handles bracketed IPv6 (e.g. [::1]:80), which a plain split on ':' cannot.
		if let Ok(addr) = hostport.parse::<SocketAddr>() {
			return Ok(Target::Address(addr));
		}
		let Some((host, port)) = hostport.split_once(":") else {
			anyhow::bail!("invalid host:port: {hostport}");
		};
		let port: u16 = port.parse()?;
		Ok((host, port).into())
	}
}

impl Display for Target {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Target::Address(addr) => write!(f, "{addr}"),
			Target::Hostname(hostname, port) => write!(f, "{hostname}:{port}"),
			Target::UnixSocket(path) => write!(f, "unix:{}", path.display()),
		}
	}
}

impl Target {
	pub fn hostport(&self) -> String {
		match self {
			Target::Address(addr) => addr.to_string(),
			Target::Hostname(hostname, port) => format!("{hostname}:{port}"),
			Target::UnixSocket(path) => path
				.file_name()
				.and_then(|os| os.to_str())
				.unwrap_or_default()
				.to_string(),
		}
	}
}

#[apply(schema!)]
#[derive(Hash, PartialEq, Eq)]
pub struct KeepaliveConfig {
	/// Enable TCP keepalive probes on backend connections. Defaults to true.
	#[serde(default = "defaults::always_true")]
	pub enabled: bool,
	/// Idle time before the first keepalive probe is sent.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::keepalive_time")]
	pub time: Duration,
	/// Time between successive keepalive probes.
	#[serde(with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	#[serde(default = "defaults::keepalive_interval")]
	pub interval: Duration,
	/// Number of unacknowledged probes before the connection is considered dead.
	#[serde(default = "defaults::keepalive_retries")]
	pub retries: u32,
}

impl Default for KeepaliveConfig {
	fn default() -> Self {
		KeepaliveConfig {
			enabled: true,
			time: defaults::keepalive_time(),
			interval: defaults::keepalive_interval(),
			retries: defaults::keepalive_retries(),
		}
	}
}

pub mod defaults {
	use std::time::Duration;

	pub fn always_true() -> bool {
		true
	}
	pub fn keepalive_retries() -> u32 {
		9
	}
	pub fn keepalive_interval() -> Duration {
		Duration::from_secs(180)
	}
	pub fn keepalive_time() -> Duration {
		Duration::from_secs(180)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn spiffe_listener_normalizes_trust_domains_at_config_load() {
		let config = ServerTLSConfig::spiffe(
			vec![],
			["Z.example", "bad domain", "", "a_example", "z.EXAMPLE"]
				.map(String::from)
				.to_vec(),
		);
		let ServerTlsCertificateSource::Spiffe {
			additional_trust_domains,
			..
		} = config.source
		else {
			panic!("expected SPIFFE listener TLS");
		};
		assert_eq!(
			additional_trust_domains,
			[
				TrustDomain::new("a_example").unwrap(),
				TrustDomain::new("z.example").unwrap(),
			]
		);
	}

	#[cfg(feature = "fips")]
	fn fips_test_certificate() -> (Vec<u8>, Vec<u8>) {
		let key = rcgen::KeyPair::generate().expect("generate test key");
		let mut params =
			rcgen::CertificateParams::new(vec!["fips.example.com".to_string()]).expect("valid test name");
		params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		let cert = params.self_signed(&key).expect("generate test certificate");
		(cert.pem().into_bytes(), key.serialize_pem().into_bytes())
	}

	fn route_match(path: &'static str) -> RouteMatch {
		RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix(strng::new(path)),
			method: None,
			query: vec![],
		}
	}

	fn route(key: &'static str, hostnames: Vec<&'static str>, matches: Vec<RouteMatch>) -> Route {
		Route {
			key: strng::new(key),
			service_key: None,
			service_port: 0,
			name: RouteName::default(),
			hostnames: hostnames.into_iter().map(strng::new).collect(),
			matches,
			backends: vec![],
			llm_router: None,
			inline_policies: vec![],
		}
	}

	fn tcp_route(key: &'static str, hostnames: Vec<&'static str>) -> TCPRoute {
		TCPRoute {
			key: strng::new(key),
			service_key: None,
			service_port: 0,
			name: RouteName::default(),
			hostnames: hostnames.into_iter().map(strng::new).collect(),
			backends: vec![],
		}
	}

	#[test]
	fn frontend_tls_profile_preserves_listener_tls_defaults() {
		use crate::transport::tls::{CipherSuite, KeyExchangeGroup};

		let inputs = ServerTlsInputs {
			cert_pem: vec![],
			key_pem: vec![],
			root_pem: None,
			allow_insecure_mtls: false,
			default_alpns: vec![b"h2".to_vec()],
			default_cipher_suites: vec![CipherSuite::TLS_AES_128_GCM_SHA256],
			default_key_exchange_groups: vec![KeyExchangeGroup::P384],
			dynamic_ca_cert_cache: Default::default(),
		};

		let tls = frontend::TLS {
			alpn: Some(vec![b"http/1.1".to_vec()]),
			..Default::default()
		};
		let key = tls.server_tls_profile_key(&inputs);
		assert_eq!(key.cipher_suites, inputs.default_cipher_suites);
		assert_eq!(key.key_exchange_groups, inputs.default_key_exchange_groups);

		let tls = frontend::TLS {
			alpn: Some(vec![b"http/1.1".to_vec()]),
			cipher_suites: Some(vec![]),
			key_exchange_groups: Some(vec![]),
			..Default::default()
		};
		let key = tls.server_tls_profile_key(&inputs);
		assert_eq!(key.cipher_suites, inputs.default_cipher_suites);
		assert_eq!(key.key_exchange_groups, inputs.default_key_exchange_groups);

		let tls = frontend::TLS {
			alpn: Some(vec![b"http/1.1".to_vec()]),
			cipher_suites: Some(vec![CipherSuite::TLS_AES_256_GCM_SHA384]),
			key_exchange_groups: Some(vec![KeyExchangeGroup::X25519]),
			..Default::default()
		};
		let key = tls.server_tls_profile_key(&inputs);
		assert_eq!(key.cipher_suites, vec![CipherSuite::TLS_AES_256_GCM_SHA384]);
		assert_eq!(key.key_exchange_groups, vec![KeyExchangeGroup::X25519]);
	}

	#[tokio::test]
	async fn dynamic_ca_tls_config_applies_frontend_tls_profile() {
		let ca_key = rcgen::KeyPair::generate().expect("generate CA key");
		let mut ca_params = rcgen::CertificateParams::default();
		ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		let ca_cert = ca_params.self_signed(&ca_key).expect("generate CA cert");

		let tls_config = ServerTLSConfig::dynamic_ca_with_profile(
			ca_cert.pem().into_bytes(),
			ca_key.serialize_pem().into_bytes(),
			vec![b"h2".to_vec()],
			None,
			None,
			None,
			None,
			Default::default(),
		)
		.expect("build dynamic CA TLS config");

		let base = tls_config
			.config_for(None, None, None)
			.await
			.expect("base config");
		assert_eq!(base.alpn_protocols, vec![b"h2".to_vec()]);

		let frontend_tls = frontend::TLS {
			alpn: Some(vec![b"http/1.1".to_vec()]),
			..Default::default()
		};
		let profiled = tls_config
			.config_for(Some(&frontend_tls), None, None)
			.await
			.expect("profiled config");

		assert!(!Arc::ptr_eq(&base, &profiled));
		assert_eq!(profiled.alpn_protocols, vec![b"http/1.1".to_vec()]);
	}

	#[cfg(feature = "fips")]
	#[test]
	fn fips_config_static_frontend_tls_rejects_non_approved_cipher_suite() {
		use crate::transport::tls::CipherSuite;

		let (cert, key) = fips_test_certificate();
		let result = ServerTLSConfig::from_pem_with_profile(
			cert,
			key,
			None,
			vec![],
			None,
			None,
			Some(vec![CipherSuite::TLS_CHACHA20_POLY1305_SHA256]),
			None,
			false,
		);
		let err = match result {
			Ok(_) => panic!("non-approved frontend cipher suite was accepted"),
			Err(err) => err,
		};
		assert!(
			err.to_string().contains("TLS_CHACHA20_POLY1305_SHA256"),
			"error should name the configured cipher suite, got: {err}"
		);
	}

	#[cfg(feature = "fips")]
	#[test]
	fn fips_config_dynamic_ca_tls_rejects_non_approved_key_exchange_group() {
		use crate::transport::tls::KeyExchangeGroup;

		let (cert, key) = fips_test_certificate();
		let result = ServerTLSConfig::dynamic_ca_with_profile(
			cert,
			key,
			vec![],
			None,
			None,
			None,
			Some(vec![KeyExchangeGroup::X25519]),
			Default::default(),
		);
		let err = match result {
			Ok(_) => panic!("non-approved dynamic-CA key exchange group was accepted"),
			Err(err) => err,
		};
		assert!(
			err.to_string().contains("X25519"),
			"error should name the configured key exchange group, got: {err}"
		);
	}

	#[test]
	fn test_backend_type_categorization() {
		let opaque_backend = Backend::Opaque(
			ResourceName::new(strng::new("test-opaque"), strng::new("ns")),
			Target::Hostname(strng::new("example.com"), 443),
		);
		assert_eq!(opaque_backend.backend_type(), cel::BackendType::Static);
		assert_eq!(
			opaque_backend.backend_info().backend_type,
			cel::BackendType::Static
		);

		let invalid_backend = Backend::Invalid;
		assert_eq!(invalid_backend.backend_type(), cel::BackendType::Unknown);
		assert_eq!(
			invalid_backend.backend_info().backend_type,
			cel::BackendType::Unknown
		);

		let info = opaque_backend.backend_info();
		assert_eq!(info.backend_name, strng::new("ns/test-opaque"));
	}

	#[test]
	fn test_parse_key_ec_p256() {
		let ec_key = b"-----BEGIN EC PRIVATE KEY-----
MHcCAQEEIGfhD3tZlZOmw7LfyyERnPCyOnzmqiy1VcwiK36ro1H5oAoGCCqGSM49
AwEHoUQDQgAEwWSdCtU7tQGYtpNpJXSB5VN4yT1lRXzHh8UOgWWqiYXX1WYHk8vf
63XQuFFo4YbnXLIPdRxfxk9HzwyPw8jW8Q==
-----END EC PRIVATE KEY-----";

		let result = parse_key(ec_key);
		assert!(result.is_ok());

		let key = result.unwrap();
		match key {
			PrivateKeyDer::Sec1(_) => {}, // Expected
			_ => panic!("Expected SEC1 (EC) private key format"),
		}
	}

	#[test]
	fn test_parse_multiple_keys() {
		let key = include_bytes!("../../../../examples/mcp-tls/certs/key.pem");
		let bundle = [key.as_slice(), key.as_slice()].concat();
		assert_eq!(
			parse_key(&bundle).unwrap_err().to_string(),
			"multiple private keys"
		);
	}

	#[test]
	fn test_parse_key_ec_p384() {
		let ec_key = b"-----BEGIN EC PRIVATE KEY-----
MIGkAgEBBDDLaVsYgpuTvciGqF9ULn07Kk9k9bxvZxqMFQX3VIccWAMhP3qlKC9O
xK4lPQIqDnGgBwYFK4EEACKhZANiAASK2hFgrQdhSnKMTHUc0Kf42kwjAIvv0Nds
z766bcs7vNyDqYpw7Gtr5weUGnl8M9h6BpONpZIS9RECMPTdfsLmYqlX0DGsMR3v
L/VtP/WipvzV+9ejgYQwt0cOKYYCoSc=
-----END EC PRIVATE KEY-----";

		let result = parse_key(ec_key);
		assert!(result.is_ok());

		let key = result.unwrap();
		match key {
			PrivateKeyDer::Sec1(_) => {}, // Expected
			_ => panic!("Expected SEC1 (EC) private key format"),
		}
	}

	#[test]
	fn test_parse_key_pkcs8() {
		// Test existing PKCS8 support still works
		let pkcs8_key = b"-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg7oRJ3/tWjzNRdSXj
k2kj5FhI/GKfGpvAJbDe6A4VlzuhRANCAASTGTFE0FdYwKqcaUEZ3VhqKlpZLjY/
SGjfUH8wjCgRLFmKGfZSFZFh1xN9M5Bq6v1P6kNqW7nM7oA4VJWqKp5W
-----END PRIVATE KEY-----";

		let result = parse_key(pkcs8_key);
		assert!(result.is_ok());

		let key = result.unwrap();
		match key {
			PrivateKeyDer::Pkcs8(_) => {}, // Expected
			_ => panic!("Expected PKCS8 private key format"),
		}
	}

	#[test]
	fn test_parse_key_invalid() {
		let invalid_key = b"-----BEGIN INVALID KEY-----
InvalidKeyData
-----END INVALID KEY-----";

		let result = parse_key(invalid_key);
		assert!(result.is_err());
		let error_msg = result.unwrap_err().to_string();
		assert!(error_msg.contains("base64 decode error") || error_msg.contains("no key"));
	}

	#[test]
	fn test_parse_key_empty() {
		let empty_key = b"";
		let result = parse_key(empty_key);
		assert!(result.is_err());
	}

	#[test]
	fn test_target_unix_socket_parse() {
		// Test parsing a Unix socket path
		let target = Target::try_from("unix:/var/run/test.sock").unwrap();
		assert!(
			matches!(target, Target::UnixSocket(ref path) if path == std::path::Path::new("/var/run/test.sock"))
		);
	}

	#[test]
	fn test_target_unix_socket_display() {
		// Test Display implementation for UnixSocket
		let target = Target::UnixSocket(PathBuf::from("/var/run/test.sock"));
		assert_eq!(target.to_string(), "unix:/var/run/test.sock");
	}

	#[test]
	fn test_target_unix_socket_roundtrip() {
		// Test that parsing and display are consistent
		let original = "unix:/tmp/my-socket.sock";
		let target = Target::try_from(original).unwrap();
		assert_eq!(target.to_string(), original);
	}

	#[test]
	fn test_target_address_still_works() {
		// Ensure regular host:port still works
		let target = Target::try_from("127.0.0.1:8080").unwrap();
		assert!(matches!(target, Target::Address(_)));
	}

	#[test]
	fn test_target_hostname_still_works() {
		// Ensure hostname:port still works
		let target = Target::try_from("example.com:443").unwrap();
		assert!(matches!(target, Target::Hostname(h, 443) if h.as_str() == "example.com"));
	}

	#[test]
	fn test_target_ipv6_roundtrip() {
		let target = Target::try_from("[::1]:8080").unwrap();
		assert!(matches!(target, Target::Address(addr) if addr.to_string() == "[::1]:8080"));
		let json = serde_json::to_value(&target).unwrap();
		let target: Target = serde_json::from_value(json).unwrap();
		assert_eq!(target.to_string(), "[::1]:8080");
	}

	#[test]
	fn test_target_from_bracketed_ipv6() {
		assert_eq!(
			Target::from(("[::1]", 80)),
			Target::Address("[::1]:80".parse().unwrap())
		);
	}

	#[test]
	fn test_target_deserializes_from_json_value() {
		let target: Target = serde_json::from_value(serde_json::json!("127.0.0.1:8080")).unwrap();
		assert!(matches!(target, Target::Address(addr) if addr.to_string() == "127.0.0.1:8080"));
	}

	#[test]
	fn test_all_matches_subdomain() {
		let matches: Vec<_> = HostnameMatch::all_matches("api.example.com").collect();

		assert_eq!(matches.len(), 4);
		assert_eq!(matches[0], HostnameMatchRef::Exact("api.example.com"));
		assert_eq!(matches[1], HostnameMatchRef::Wildcard("example.com"));
		assert_eq!(matches[2], HostnameMatchRef::Wildcard("com"));
		assert_eq!(matches[3], HostnameMatchRef::None);

		let matches: Vec<_> = HostnameMatch::all_matches("*.example.com").collect();

		assert_eq!(matches.len(), 3);
		assert_eq!(matches[0], HostnameMatchRef::Wildcard("example.com"));
		assert_eq!(matches[1], HostnameMatchRef::Wildcard("com"));
		assert_eq!(matches[2], HostnameMatchRef::None);

		let matches: Vec<_> = HostnameMatch::all_matches("localhost").collect();

		assert_eq!(matches.len(), 2);
		assert_eq!(matches[0], HostnameMatchRef::Exact("localhost"));
		assert_eq!(matches[1], HostnameMatchRef::None);
	}

	#[test]
	fn test_route_set_iter() {
		// Create test routes with unique keys
		let route1 = route("route-1", vec![], vec![]);
		let route2 = route("route-2", vec![], vec![]);
		let route3 = route("route-3", vec![], vec![]);

		// Build RouteSet
		let route_set = RouteSet::from_list(vec![route1, route2, route3]);

		// Call iter() and collect keys
		let keys: std::collections::HashSet<_> = route_set.iter().map(|r| r.key.clone()).collect();

		// Verify all routes are returned
		assert_eq!(keys.len(), 3);
		assert!(keys.contains(&strng::new("route-1")));
		assert!(keys.contains(&strng::new("route-2")));
		assert!(keys.contains(&strng::new("route-3")));
	}

	#[test]
	fn test_route_set_insert_upsert_replaces_match_indexes() {
		let mut route_set = RouteSet::default();
		route_set.insert(route(
			"route-1",
			vec![],
			vec![route_match("/first"), route_match("/second")],
		));
		route_set.insert(route("route-1", vec![], vec![route_match("/first")]));

		let got: Vec<_> = route_set.get_hostname(&HostnameMatchRef::None).collect();
		assert_eq!(got.len(), 1);
		assert_eq!(got[0].0.key, strng::new("route-1"));
		match &got[0].1.path {
			PathMatch::PathPrefix(path) => assert_eq!(path.as_str(), "/first"),
			_ => panic!("expected PathPrefix match"),
		}
	}

	#[test]
	fn test_route_set_insert_upsert_cleans_old_hostname_entries() {
		let mut route_set = RouteSet::default();
		route_set.insert(route(
			"route-1",
			vec!["old.example.com"],
			vec![route_match("/old")],
		));
		route_set.insert(route(
			"route-1",
			vec!["new.example.com"],
			vec![route_match("/new")],
		));
		route_set.remove(&strng::new("route-1"));
		route_set.insert(route(
			"route-2",
			vec!["old.example.com"],
			vec![route_match("/current")],
		));

		let got: Vec<_> = route_set
			.get_hostname(&HostnameMatchRef::Exact("old.example.com"))
			.collect();
		assert_eq!(got.len(), 1);
		assert_eq!(got[0].0.key, strng::new("route-2"));
	}

	#[test]
	fn test_tcp_route_set_insert_upsert_cleans_old_hostname_entries() {
		let mut route_set = TCPRouteSet::default();
		route_set.insert(tcp_route("tcp-1", vec!["old.example.com"]));
		route_set.insert(tcp_route("tcp-1", vec!["new.example.com"]));
		route_set.remove(&strng::new("tcp-1"));
		route_set.insert(tcp_route("tcp-2", vec!["old.example.com"]));

		let got = route_set
			.get_hostname(&HostnameMatchRef::Exact("old.example.com"))
			.expect("route should be present");
		assert_eq!(got.key, strng::new("tcp-2"));
	}

	#[test]
	fn test_tcp_route_set_prefers_alphabetical_route_key_for_same_timestamp() {
		let mut route_set = TCPRouteSet::default();
		route_set.insert(tcp_route("1781085600/default/beta-route.00.tcp", vec![]));
		route_set.insert(tcp_route("1781085600/default/alpha-route.00.tcp", vec![]));

		let got = route_set
			.get_hostname(&HostnameMatchRef::None)
			.expect("route should be present");
		assert_eq!(got.key, strng::new("1781085600/default/alpha-route.00.tcp"));
	}

	#[test]
	fn test_local_mcp_authentication_entra_provider() {
		let yaml = r#"
issuer: "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/v2.0"
audiences: ["api://client-id-guid", "client-id-guid"]
jwks: '{"keys":[]}'
provider:
  entra: {}
clientId: "client-id-guid"
clientSecret: "s3cret"
resourceMetadata:
  mcpResourceUri: "mcp://test"
"#;
		// Parse via yaml, matching how config files are loaded (map-style enum variants).
		let auth: LocalMcpAuthentication = serdes::yaml::from_str(yaml).unwrap();
		assert!(matches!(auth.provider, Some(McpIDP::Entra {})));
		assert_eq!(auth.client_id.as_deref(), Some("client-id-guid"));
		assert!(auth.client_secret.is_some());
		assert!(auth.as_jwt().is_ok());
	}

	#[test]
	fn test_local_mcp_authentication_without_audiences() {
		let yaml = r#"
issuer: "https://example.com"
jwks: '{"keys":[]}'
resourceMetadata: {}
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		assert_eq!(auth.audiences, None);

		match auth.as_jwt().unwrap() {
			http::jwt::LocalJwtConfig::Single { audiences, .. } => {
				assert_eq!(audiences, None);
			},
			_ => panic!("Expected LocalJwtConfig::Single"),
		}
	}

	#[test]
	fn test_local_mcp_authentication_default_jwt_validation_options() {
		let yaml = r#"
issuer: "https://example.com"
audiences: ["aud1"]
jwks: '{"keys":[]}'
resourceMetadata:
  mcpResourceUri: "mcp://test"
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		assert_eq!(
			auth.jwt_validation_options.required_claims,
			std::collections::HashSet::from(["exp".to_owned()]),
			"default required_claims should be [\"exp\"]"
		);
	}

	#[test]
	fn test_local_mcp_authentication_jwt_validation_options_present_but_required_claims_missing() {
		let yaml = r#"
issuer: "https://example.com"
audiences: ["aud1"]
jwks: '{"keys":[]}'
resourceMetadata:
  mcpResourceUri: "mcp://test"
jwtValidationOptions: {}
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		assert_eq!(
			auth.jwt_validation_options.required_claims,
			std::collections::HashSet::from(["exp".to_owned()]),
			"omitted requiredClaims should default to [\"exp\"]"
		);
	}

	#[test]
	fn test_local_mcp_authentication_with_empty_required_claims() {
		let yaml = r#"
issuer: "https://enterprise-idp.example.com"
audiences: ["enterprise-aud"]
jwks: '{"keys":[]}'
resourceMetadata:
  mcpResourceUri: "mcp://test"
jwtValidationOptions:
  requiredClaims: []
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		assert!(
			auth.jwt_validation_options.required_claims.is_empty(),
			"required_claims should be empty"
		);
	}

	#[test]
	fn test_local_mcp_authentication_with_custom_required_claims() {
		let yaml = r#"
issuer: "https://enterprise-idp.example.com"
audiences: ["enterprise-aud"]
jwks: '{"keys":[]}'
resourceMetadata:
  mcpResourceUri: "mcp://test"
jwtValidationOptions:
  requiredClaims: ["exp", "nbf"]
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		assert_eq!(
			auth.jwt_validation_options.required_claims,
			std::collections::HashSet::from(["exp".to_owned(), "nbf".to_owned()])
		);
	}

	#[test]
	fn test_local_mcp_authentication_as_jwt_propagates_jwt_validation_options() {
		let yaml = r#"
issuer: "https://enterprise-idp.example.com"
audiences: ["enterprise-aud"]
jwks: '{"keys":[]}'
resourceMetadata:
  mcpResourceUri: "mcp://test"
jwtValidationOptions:
  requiredClaims: []
"#;
		let auth: LocalMcpAuthentication = serde_norway::from_str(yaml).unwrap();
		let jwt_config = auth.as_jwt().unwrap();

		match jwt_config {
			http::jwt::LocalJwtConfig::Single {
				jwt_validation_options,
				..
			} => {
				assert!(
					jwt_validation_options.required_claims.is_empty(),
					"jwt_validation_options should be propagated to LocalJwtConfig"
				);
			},
			_ => panic!("Expected LocalJwtConfig::Single"),
		}
	}

	#[test]
	fn test_local_mcp_authentication_authentik_jwks_derivation() {
		let auth: LocalMcpAuthentication = serde_json::from_value(serde_json::json!({
			"issuer": "https://authentik.example.com/application/o/mcp/",
			"audiences": ["my-client-id"],
			"provider": {"authentik": {}},
			"resourceMetadata": {},
		}))
		.unwrap();
		let jwt_config = auth.as_jwt().unwrap();

		match jwt_config {
			http::jwt::LocalJwtConfig::Single { jwks, .. } => match jwks {
				FileInlineOrRemote::Remote { url } => {
					assert_eq!(
						url.to_string(),
						"https://authentik.example.com/application/o/mcp/jwks/"
					);
				},
				other => panic!("expected remote JWKS, got {other:?}"),
			},
			_ => panic!("Expected LocalJwtConfig::Single"),
		}
	}

	fn make_aws_config() -> crate::aws::AwsBackendConfig {
		crate::aws::AwsBackendConfig {
			service: crate::aws::AwsService::AgentCore(
				crate::agentcore::AgentCoreConfig::new(
					"arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc123".to_string(),
					None,
				)
				.unwrap(),
			),
		}
	}

	fn make_aws_simple_backend() -> SimpleBackend {
		SimpleBackend::Aws(
			ResourceName::new(strng::new("test-aws"), strng::new("ns")),
			make_aws_config(),
		)
	}

	#[test]
	fn test_simple_backend_aws_to_backend_conversion() {
		let sb = make_aws_simple_backend();
		let backend: Backend = sb.into();
		assert!(
			matches!(backend, Backend::Aws(ref name, ref config) if name.name.as_str() == "test-aws" && config == &make_aws_config())
		);
	}

	#[test]
	fn test_backend_aws_to_simple_backend_roundtrip() {
		let backend = Backend::Aws(
			ResourceName::new(strng::new("test-aws"), strng::new("ns")),
			make_aws_config(),
		);
		let sb: SimpleBackend = backend.try_into().unwrap();
		assert!(
			matches!(sb, SimpleBackend::Aws(ref name, ref config) if name.name.as_str() == "test-aws" && config == &make_aws_config())
		);
	}

	#[test]
	fn test_simple_backend_aws_display() {
		let sb = make_aws_simple_backend();
		assert_eq!(sb.to_string(), "ns/test-aws");
	}

	#[test]
	fn test_simple_backend_aws_hostport() {
		let sb = make_aws_simple_backend();
		assert_eq!(
			sb.hostport(),
			"bedrock-agentcore.us-east-1.amazonaws.com:443"
		);
	}

	#[test]
	fn test_simple_backend_aws_target_ref() {
		let sb = make_aws_simple_backend();
		assert_eq!(
			sb.target(),
			BackendTargetRef::Backend {
				name: "test-aws",
				namespace: "ns",
				section: None,
				kind: None,
			}
		);
	}

	#[test]
	fn test_simple_backend_aws_backend_type() {
		let sb = make_aws_simple_backend();
		assert_eq!(sb.backend_type(), cel::BackendType::Dynamic);
		assert_eq!(sb.backend_info().backend_type, cel::BackendType::Dynamic);
		assert_eq!(sb.backend_info().backend_name, strng::new("ns/test-aws"));
	}

	#[test]
	fn validate_mcp_target_name_accepts_section_name_compliant() {
		for name in [
			"time",
			"everything",
			"my-target",
			"svc.ns",
			"a",
			"a1",
			"123",
			"a-b.c-d",
			"a.b.c",
		] {
			assert!(
				validate_mcp_target_name(name).is_ok(),
				"expected {name:?} to be accepted"
			);
		}
	}

	#[test]
	fn validate_mcp_target_name_rejects_reserved_delimiters() {
		for name in [
			"bad+name",
			"+leading",
			"trailing+",
			"foo_bar",
			"_lead",
			"trail_",
		] {
			validate_mcp_target_name(name).expect_err(&format!("expected {name:?} to be rejected"));
		}
	}

	#[test]
	fn validate_mcp_target_name_rejects_invalid_section_name_shapes() {
		for name in [
			"",
			"Foo",
			"foo!",
			"-leading",
			"trailing-",
			".leading",
			"trailing.",
			"a..b",
			"a/b",
			"a b",
		] {
			validate_mcp_target_name(name).expect_err(&format!("expected {name:?} to be rejected"));
		}
	}

	#[test]
	fn validate_mcp_target_name_enforces_max_length() {
		let ok = "a".repeat(MCP_TARGET_NAME_MAX_LEN);
		assert!(validate_mcp_target_name(&ok).is_ok());

		let too_long = "a".repeat(MCP_TARGET_NAME_MAX_LEN + 1);
		let err = validate_mcp_target_name(&too_long).expect_err("expected rejection");
		assert!(err.contains("exceeds max"), "unexpected message: {err}");
	}

	fn listener(key: &str, hostname: &str, protocol: ListenerProtocol) -> Listener {
		Listener {
			key: strng::new(key),
			name: ListenerName::default(),
			hostname: strng::new(hostname),
			protocol,
			..Default::default()
		}
	}

	#[test]
	fn best_match_filtered_picks_longest_wildcard() {
		let set = ListenerSet::from_list([
			listener("broad", "*.example.com", ListenerProtocol::HTTP),
			listener("specific", "*.sub.example.com", ListenerProtocol::HTTP),
			listener("empty", "", ListenerProtocol::HTTP),
		]);

		// Longest wildcard suffix wins.
		let m = set.best_match("a.sub.example.com").expect("match");
		assert_eq!(m.key.as_str(), "specific");

		// Only the broader wildcard matches.
		let m = set.best_match("a.example.com").expect("match");
		assert_eq!(m.key.as_str(), "broad");

		// Falls back to empty hostname when no wildcard matches.
		let m = set.best_match("other.test").expect("match");
		assert_eq!(m.key.as_str(), "empty");
	}

	#[test]
	fn best_match_filtered_exact_beats_wildcard() {
		let set = ListenerSet::from_list([
			listener("wild", "*.example.com", ListenerProtocol::HTTP),
			listener("exact", "a.example.com", ListenerProtocol::HTTP),
		]);
		let m = set.best_match("a.example.com").expect("match");
		assert_eq!(m.key.as_str(), "exact");
		let m = set.best_match("a.example.com.").expect("match");
		assert_eq!(m.key.as_str(), "exact");
		assert!(m.matches("a.example.com."));
	}

	#[test]
	fn best_match_filtered_protocol_filter_does_not_affect_tiebreak() {
		// More-specific wildcard belongs to TLS; HTTP filter must skip it
		// and pick the broader HTTP wildcard rather than tying with the TLS one.
		let set = ListenerSet::from_list([
			listener("http-broad", "*.example.com", ListenerProtocol::HTTP),
			listener(
				"tls-specific",
				"*.sub.example.com",
				ListenerProtocol::TLS(None),
			),
		]);

		let m = set.best_match_http("a.sub.example.com").expect("match");
		assert_eq!(m.key.as_str(), "http-broad");

		let m = set.best_match_tls("a.sub.example.com").expect("match");
		assert_eq!(m.key.as_str(), "tls-specific");

		// And when both protocols offer the same specificity, each filter
		// returns its own bucket without cross-contamination.
		let set = ListenerSet::from_list([
			listener("http-spec", "*.sub.example.com", ListenerProtocol::HTTP),
			listener("tls-spec", "*.sub.example.com", ListenerProtocol::TLS(None)),
			listener("http-broad", "*.example.com", ListenerProtocol::HTTP),
		]);
		let m = set.best_match_http("a.sub.example.com").expect("match");
		assert_eq!(m.key.as_str(), "http-spec");
		let m = set.best_match_tls("a.sub.example.com").expect("match");
		assert_eq!(m.key.as_str(), "tls-spec");
	}

	#[test]
	fn backend_url_path() {
		let backend: SimpleBackendReferenceWithPoliciesAndPath =
			serde_json::from_value(serde_json::json!({
				"host": "https://example.com/v1/route?x=1",
			}))
			.expect("deserialize backend with path");
		assert!(matches!(
			backend.target.target.as_ref(),
			SimpleBackendReference::InlineBackend(Target::Hostname(host, 443)) if host.as_str() == "example.com"
		));
		assert_eq!(backend.path.unwrap().as_str(), "/v1/route?x=1");

		let err = serde_json::from_value::<SimpleBackendReferenceWithPolicies>(serde_json::json!({
			"host": "https://example.com/v1/route",
		}))
		.expect_err("path should be rejected");
		assert!(
			err
				.to_string()
				.contains("backend URL paths are not supported")
		);
	}
}
