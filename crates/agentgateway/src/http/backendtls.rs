use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use ::spiffe::TrustDomain;
use agent_core::strng;
use agent_core::strng::Strng;
use arc_swap::ArcSwap;
use once_cell::sync::Lazy;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde::Serializer;
use tracing::{info, trace, warn};

use crate::control::spiffe::trust_domains_from_sans;
use crate::resource_manager::FileAccess;
use crate::serdes::{schema_de, schema_ser};
use crate::transport::tls;
use crate::types::agent::{parse_cert, parse_key};
use crate::types::discovery::Identity;
use crate::{apply, transport};

/// A client identity selected for authorized Substrate egress requests.
#[derive(Clone, Debug)]
pub(crate) struct ClientCertificate {
	certified_key: Arc<CertifiedKey>,
	validity: x509_parser::certificate::Validity,
	pub(crate) fingerprint: [u8; 32],
}

impl ClientCertificate {
	pub(crate) fn from_pem(certificate: &[u8], private_key: &[u8]) -> anyhow::Result<Self> {
		Self::from_der(
			crate::types::agent::parse_cert(certificate)?,
			crate::types::agent::parse_key(private_key)?,
		)
	}

	pub(crate) fn from_pem_bundle(pem: &[u8]) -> anyhow::Result<Self> {
		Self::from_pem(pem, pem)
	}

	pub(crate) fn from_der(
		chain: Vec<CertificateDer<'static>>,
		private_key: PrivateKeyDer<'static>,
	) -> anyhow::Result<Self> {
		use x509_parser::prelude::FromDer;

		use crate::crypto::digest::Sha256;

		let leaf = chain
			.first()
			.ok_or_else(|| anyhow::anyhow!("no certificate"))?;
		let (_, leaf) = x509_parser::certificate::X509Certificate::from_der(leaf.as_ref())
			.map_err(|err| anyhow::anyhow!("invalid client certificate: {err}"))?;
		if !leaf.validity().is_valid() {
			anyhow::bail!("client certificate is expired or not yet valid");
		}
		if leaf
			.basic_constraints()
			.ok()
			.flatten()
			.is_some_and(|constraints| constraints.value.ca)
		{
			anyhow::bail!("client certificate leaf is a CA");
		}
		if leaf
			.extended_key_usage()
			.map_err(|err| anyhow::anyhow!("invalid extended key usage: {err}"))?
			.is_some_and(|usage| !usage.value.client_auth)
		{
			anyhow::bail!("client certificate leaf does not permit client authentication");
		}
		let validity = leaf.validity().clone();
		let mut hasher = Sha256::new();
		for certificate in &chain {
			hasher.update((certificate.as_ref().len() as u64).to_be_bytes());
			hasher.update(certificate.as_ref());
		}
		let certified_key = Arc::new(CertifiedKey::from_der(
			chain,
			private_key,
			&transport::tls::provider(),
		)?);
		Ok(Self {
			certified_key,
			validity,
			fingerprint: hasher.finalize(),
		})
	}

	pub(crate) fn is_valid_now(&self) -> bool {
		self.validity.is_valid()
	}

	pub(crate) fn validity(&self) -> &x509_parser::certificate::Validity {
		&self.validity
	}

	pub(crate) fn leaf_sha256(&self) -> [u8; 32] {
		crate::crypto::digest::sha256(self.certified_key.cert[0].as_ref())
	}

	pub(crate) fn apply_to(&self, base: &VersionedBackendTLS) -> VersionedBackendTLS {
		VersionedBackendTLS {
			hostname_override: base.hostname_override.clone(),
			config: base.config.clone(),
			expected_identities: base.expected_identities.clone(),
			peer_identity_mode: base.peer_identity_mode,
			client_certificate: Some(self.clone()),
		}
	}
}

pub static SYSTEM_TRUST: Lazy<BackendTLS> =
	Lazy::new(|| ResolvedBackendTLS::default().try_into().unwrap());
#[derive(Debug)]
struct PerAlpnConfigData {
	config: Arc<ClientConfig>,
	roots: Arc<RootCertStore>,
	allow_custom_alpn: bool,
	h1: OnceLock<Arc<ClientConfig>>,
	h2: OnceLock<Arc<ClientConfig>>,
}

impl PerAlpnConfigData {
	fn new(config: Arc<ClientConfig>, roots: Arc<RootCertStore>, allow_custom_alpn: bool) -> Self {
		Self {
			config,
			roots,
			allow_custom_alpn,
			h1: OnceLock::new(),
			h2: OnceLock::new(),
		}
	}

	fn config_for(&self, version_override: Option<http::Version>) -> Arc<ClientConfig> {
		match version_override {
			Some(http::Version::HTTP_11) if self.allow_custom_alpn => self
				.h1
				.get_or_init(|| {
					let mut nc = Arc::unwrap_or_clone(self.config.clone());
					nc.alpn_protocols = vec![b"http/1.1".to_vec()];
					Arc::new(nc)
				})
				.clone(),
			Some(http::Version::HTTP_2) if self.allow_custom_alpn => self
				.h2
				.get_or_init(|| {
					let mut nc = Arc::unwrap_or_clone(self.config.clone());
					nc.alpn_protocols = vec![b"h2".to_vec()];
					Arc::new(nc)
				})
				.clone(),
			_ => self.config.clone(),
		}
	}
}

// a ClientConfig stores the ALPN, but we need to set it per request possibly. This struct helps manage that.
// The ArcSwap lets file-sourced certs hot-reload without a new xDS push.
#[derive(Clone, Debug)]
pub struct PerAlpnConfig {
	data: Arc<ArcSwap<PerAlpnConfigData>>,
	/// Aborts the cert-file watcher once every clone of this config is dropped.
	watcher: Option<Arc<WatcherHandle>>,
}

#[derive(Debug)]
struct WatcherHandle(tokio::task::JoinHandle<()>);

impl Drop for WatcherHandle {
	fn drop(&mut self) {
		self.0.abort();
	}
}

impl PerAlpnConfig {
	pub fn new(
		config: Arc<ClientConfig>,
		roots: Arc<RootCertStore>,
		allow_custom_alpn: bool,
	) -> Self {
		Self {
			data: Arc::new(ArcSwap::new(Arc::new(PerAlpnConfigData::new(
				config,
				roots,
				allow_custom_alpn,
			)))),
			watcher: None,
		}
	}

	/// Held by the watcher instead of a `PerAlpnConfig`, which would keep its own abort guard alive.
	fn data_handle(&self) -> Arc<ArcSwap<PerAlpnConfigData>> {
		self.data.clone()
	}

	fn with_watcher(mut self, task: tokio::task::JoinHandle<()>) -> Self {
		self.watcher = Some(Arc::new(WatcherHandle(task)));
		self
	}

	#[cfg(test)]
	fn watcher_weak(&self) -> Option<std::sync::Weak<WatcherHandle>> {
		self.watcher.as_ref().map(Arc::downgrade)
	}

	pub fn config_for(&self, version_override: Option<http::Version>) -> Arc<ClientConfig> {
		self.data.load().config_for(version_override)
	}

	pub fn config_and_roots_for(
		&self,
		version_override: Option<http::Version>,
	) -> (Arc<ClientConfig>, Arc<RootCertStore>) {
		let data = self.data.load();
		(data.config_for(version_override), data.roots.clone())
	}

	fn has_client_identity(&self) -> bool {
		self
			.data
			.load()
			.config
			.client_auth_cert_resolver
			.has_certs()
	}
}

#[derive(Debug, Clone)]
pub struct BackendTLS {
	pub hostname_override: Option<ServerName<'static>>,
	pub source: BackendTLSSource,
	pub metadata: BackendTLSInfo,
}

/// Where the upstream `ClientConfig` comes from.
#[derive(Debug, Clone)]
pub enum BackendTLSSource {
	/// A fully-built config from inline cert/key/root (or system roots).
	Static(PerAlpnConfig),
	/// Sourced from the SPIFFE Workload API at connection time (SVID rotates), resolved via
	/// `SpiffeClient::client_config`. See `proxy::httpproxy::resolve_backend_tls`.
	Spiffe(SpiffeBackendTLS),
	/// The configured TLS could not be built. Connections fail rather than fall back to plaintext.
	Invalid(Strng),
}

/// Parameters needed to build a SPIFFE-sourced upstream `ClientConfig` at connection time.
#[derive(Debug, Clone)]
pub struct SpiffeBackendTLS {
	/// Explicit ALPN protocols; `None` means the default `h2,http/1.1` (and allows a per-request
	/// HTTP-version hint to narrow the offered set).
	pub alpn: Option<Vec<String>>,
	/// Expected upstream DNS names or SPIFFE IDs; empty means accept any local-domain SVID.
	pub verify_sans: Vec<String>,
	/// Trust domains derived from `verify_sans` when configuration is built.
	pub trust_domains: Vec<TrustDomain>,
}

impl BackendTLS {
	pub(crate) fn has_client_identity(&self) -> bool {
		match &self.source {
			BackendTLSSource::Static(config) => config.has_client_identity(),
			BackendTLSSource::Spiffe(_) => true,
			BackendTLSSource::Invalid(_) => false,
		}
	}

	/// Returns the static config for the requested HTTP version. Only valid for
	/// [`BackendTLSSource::Static`]; SPIFFE-sourced backends are resolved at connection time via
	/// `proxy::httpproxy::resolve_backend_tls` and must not reach here.
	pub fn base_config(&self) -> VersionedBackendTLS {
		let BackendTLSSource::Static(config) = &self.source else {
			panic!(
				"base_config is only valid for static backend TLS; SPIFFE backends resolve per connection"
			)
		};
		let config = config.config_for(None);
		VersionedBackendTLS {
			hostname_override: self.hostname_override.clone(),
			config,
			expected_identities: None,
			peer_identity_mode: tls::PeerIdentityMode::Istio,
			client_certificate: None,
		}
	}
}

#[derive(Debug, Clone)]
pub struct VersionedBackendTLS {
	pub hostname_override: Option<ServerName<'static>>,
	pub config: Arc<ClientConfig>,
	/// If set, `config` is shared across identity sets and the peer is verified against these
	/// identities with a verifier installed per connection. See `connect_config`.
	pub expected_identities: Option<ExpectedIdentities>,
	/// How to interpret the upstream server's SPIFFE identity when extracting peer TLS info.
	/// `Spiffe` for SPIFFE-sourced backends so their non-Istio SVIDs are not parsed as Istio identities.
	pub peer_identity_mode: tls::PeerIdentityMode,
	/// Client certificate selected for this connection.
	/// Dynamic client identity used for TLS and to partition pooled connections.
	pub(crate) client_certificate: Option<ClientCertificate>,
}

#[derive(Debug, Clone)]
pub struct ExpectedIdentities {
	pub roots: Arc<RootCertStore>,
	pub identities: ExpectedPeerIdentities,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub enum ExpectedPeerIdentities {
	Istio(Vec<Identity>),
	SubjectAltNames(Arc<[tls::ExtendedServerName]>),
}

impl VersionedBackendTLS {
	/// The config to establish a new connection with.
	pub fn connect_config(&self) -> Arc<ClientConfig> {
		if self.expected_identities.is_none() && self.client_certificate.is_none() {
			return self.config.clone();
		}
		let mut cc = ClientConfig::clone(&self.config);
		if let Some(expected) = &self.expected_identities {
			let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> = match &expected.identities
			{
				ExpectedPeerIdentities::Istio(identities) => Arc::new(tls::identity::IdentityVerifier {
					roots: expected.roots.clone(),
					identity: identities.clone(),
				}),
				ExpectedPeerIdentities::SubjectAltNames(sans) => {
					// Disable TLS session resumption so a session cached under a shared
					// IP or hostname cannot skip per-connection SAN verification.
					cc.resumption = rustls::client::Resumption::disabled();
					Arc::new(tls::insecure::AltHostnameVerifier::new(
						expected.roots.clone(),
						sans.clone(),
					))
				},
			};
			cc.dangerous().set_certificate_verifier(verifier);
		}
		if let Some(client_certificate) = &self.client_certificate {
			cc.client_auth_cert_resolver = Arc::new(SingleCertAndKey::from(
				client_certificate.certified_key.clone(),
			));
		}
		Arc::new(cc)
	}
}

// Used in the connection pool key, so it must cover everything that affects how the connection was verified.
impl std::hash::Hash for VersionedBackendTLS {
	fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
		// Hash the pointer address
		Arc::as_ptr(&self.config).hash(state);
		self.hostname_override.hash(state);
		self.peer_identity_mode.hash(state);
		self
			.client_certificate
			.as_ref()
			.map(|certificate| certificate.fingerprint)
			.hash(state);
		self
			.expected_identities
			.as_ref()
			.map(|e| (Arc::as_ptr(&e.roots), &e.identities))
			.hash(state);
	}
}

impl PartialEq for VersionedBackendTLS {
	fn eq(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.config, &other.config)
			&& self.hostname_override == other.hostname_override
			&& self.peer_identity_mode == other.peer_identity_mode
			&& self
				.client_certificate
				.as_ref()
				.map(|certificate| certificate.fingerprint)
				== other
					.client_certificate
					.as_ref()
					.map(|certificate| certificate.fingerprint)
			&& match (&self.expected_identities, &other.expected_identities) {
				(Some(a), Some(b)) => Arc::ptr_eq(&a.roots, &b.roots) && a.identities == b.identities,
				(None, None) => true,
				_ => false,
			}
	}
}

impl Eq for VersionedBackendTLS {}

impl serde::Serialize for BackendTLS {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		serde::Serialize::serialize(&self.metadata, serializer)
	}
}

#[apply(schema_ser!)]
#[derive(Default)]
pub struct BackendTLSInfo {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cert: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub root: Option<Strng>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cert_path: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub key_path: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub root_path: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub hostname: Option<String>,
	#[serde(default, skip_serializing_if = "is_false")]
	pub insecure: bool,
	#[serde(default, skip_serializing_if = "is_false")]
	pub insecure_host: bool,
	#[serde(default, skip_serializing_if = "is_false")]
	pub system_roots: bool,
	#[serde(default, skip_serializing_if = "is_false")]
	pub spiffe: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub alpn: Option<Vec<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub subject_alt_names: Option<Vec<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub key_exchange_groups: Option<Vec<tls::KeyExchangeGroup>>,
}

impl BackendTLSInfo {
	pub fn from_resolved(tls: &ResolvedBackendTLS) -> Self {
		Self {
			cert: tls.cert.as_ref().map(pem_to_string),
			root: tls.root.as_ref().map(pem_to_string),
			cert_path: tls.cert_path.as_deref().map(path_to_string),
			key_path: tls.key_path.as_deref().map(path_to_string),
			root_path: tls.root_path.as_deref().map(path_to_string),
			hostname: tls.hostname.clone(),
			insecure: tls.insecure,
			insecure_host: tls.insecure_host,
			system_roots: tls.root.is_none() && tls.root_path.is_none() && !tls.spiffe,
			spiffe: tls.spiffe,
			alpn: tls.alpn.clone(),
			subject_alt_names: tls.subject_alt_names.clone(),
			key_exchange_groups: tls.key_exchange_groups.clone(),
		}
	}
}

fn path_to_string(path: &std::path::Path) -> String {
	path.to_string_lossy().into_owned()
}

fn pem_to_string(pem: impl AsRef<[u8]>) -> Strng {
	strng::new(String::from_utf8_lossy(pem.as_ref()))
}

fn is_false(value: &bool) -> bool {
	!*value
}
static SYSTEM_ROOT: Lazy<rustls_native_certs::CertificateResult> =
	Lazy::new(rustls_native_certs::load_native_certs);

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalBackendTLS {
	/// Client certificate file to present to the backend.
	cert: Option<PathBuf>,
	/// Private key file for the client certificate.
	key: Option<PathBuf>,
	/// Root certificate bundle used to verify the backend certificate. If unset, the system trust
	/// store is used.
	root: Option<PathBuf>,
	/// Server name to use for TLS verification and SNI. If unset, the backend hostname is used.
	hostname: Option<String>,
	/// Skip certificate trust verification for the backend connection.
	#[serde(default)]
	insecure: bool,
	/// Skip hostname verification for the backend certificate.
	#[serde(default)]
	insecure_host: bool,
	/// ALPN protocols to offer to the backend.
	#[serde(default)]
	alpn: Option<Vec<String>>,
	/// Additional subject alternative names accepted for the backend certificate.
	#[serde(default)]
	pub subject_alt_names: Option<Vec<String>>,
	/// Key exchange groups allowed for negotiating TLS.
	#[serde(default)]
	key_exchange_groups: Option<Vec<tls::KeyExchangeGroup>>,
	/// Get the gateway's client identity and trust roots from the SPIFFE Workload API.
	/// Mutually exclusive with `cert`/`key`/`root`/`insecure`/`insecureHost`.
	/// Verify upstream DNS names or SPIFFE IDs via `subjectAltNames` (e.g. `spiffe://td/ns/foo/sa/bar`).
	/// Only SPIFFE IDs select additional trust domains' Workload API bundles; DNS names do not.
	/// The backend must match one of the listed SANs. If `subjectAltNames` is omitted, any SVID
	/// from the gateway's local trust domain is accepted.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spiffe: Option<LocalSpiffeBackendTLS>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalSpiffeBackendTLS {}

#[derive(Default, Debug)]
pub struct ResolvedBackendTLS {
	pub cert: Option<Vec<u8>>,
	pub key: Option<Vec<u8>>,
	pub root: Option<Vec<u8>>,
	// If set, override the SNI. Otherwise, it will automatically be set.
	pub hostname: Option<String>,
	pub insecure: bool,
	pub insecure_host: bool,
	pub alpn: Option<Vec<String>>,
	pub subject_alt_names: Option<Vec<String>>,
	pub key_exchange_groups: Option<Vec<tls::KeyExchangeGroup>>,
	/// Files to read `cert`/`key`/`root` from; watched and reloaded on change.
	pub cert_path: Option<PathBuf>,
	pub key_path: Option<PathBuf>,
	pub root_path: Option<PathBuf>,
	pub spiffe: bool,
}

/// Everything but the cert/key/root material, which file-sourced configs re-read on each reload.
#[derive(Clone, Default)]
struct TlsSettings {
	insecure: bool,
	insecure_host: bool,
	subject_alt_names: Option<Vec<String>>,
	key_exchange_groups: Option<Vec<tls::KeyExchangeGroup>>,
	alpn: Option<Vec<String>>,
}

#[derive(Default)]
struct CertMaterial {
	cert: Option<Vec<u8>>,
	key: Option<Vec<u8>>,
	root: Option<Vec<u8>>,
}

pub(crate) fn system_trust_with_extra_roots(
	pem: &[u8],
) -> anyhow::Result<Arc<VersionedBackendTLS>> {
	let (config, _, _) = build_client_config(CertMaterial::default(), &TlsSettings::default(), pem)?;
	Ok(Arc::new(VersionedBackendTLS {
		config: Arc::new(config),
		..SYSTEM_TRUST.base_config()
	}))
}

fn build_client_config(
	material: CertMaterial,
	settings: &TlsSettings,
	extra_roots: &[u8],
) -> anyhow::Result<(ClientConfig, Arc<RootCertStore>, bool)> {
	let mut roots = rustls::RootCertStore::empty();
	if let Some(root) = material.root {
		let certs = CertificateDer::pem_slice_iter(&root).collect::<Result<Vec<_>, _>>()?;
		let (valid, invalid) = roots.add_parsable_certificates(certs);
		trace!(valid, invalid, "added root certificates")
	} else {
		// Skip unparsable native roots instead of panicking.
		let (valid, invalid) = roots.add_parsable_certificates(SYSTEM_ROOT.certs.clone());
		trace!(valid, invalid, "added system root certificates")
	}
	if !extra_roots.is_empty() {
		for cert in parse_cert(extra_roots)? {
			roots.add(cert)?;
		}
	}
	let roots = Arc::new(roots);
	let provider = transport::tls::provider_with_options_validated(
		&[],
		settings.key_exchange_groups.as_deref().unwrap_or_default(),
	)?;
	let ccb = ClientConfig::builder_with_provider(provider.clone())
		.with_protocol_versions(transport::tls::ALL_TLS_VERSIONS)
		.expect("client config must be valid")
		.with_root_certificates(roots.clone());

	let mut cc = match (material.cert, material.key) {
		(Some(cert), Some(key)) => {
			let cert_chain = parse_cert(&cert)?;
			let private_key = parse_key(&key)?;
			ccb.with_client_auth_cert(cert_chain, private_key)?
		},
		_ => ccb.with_no_client_auth(),
	};
	if settings.insecure_host {
		let inner =
			rustls::client::WebPkiServerVerifier::builder_with_provider(roots.clone(), provider)
				.build()?;
		let verifier = Arc::new(tls::insecure::NoServerNameVerification::new(inner));
		cc.dangerous().set_certificate_verifier(verifier);
	} else if settings.insecure {
		cc.dangerous()
			.set_certificate_verifier(Arc::new(tls::insecure::NoVerifier));
	} else if let Some(alt_sans) = &settings.subject_alt_names {
		let sans = alt_sans
			.iter()
			.cloned()
			.map(tls::ExtendedServerName::try_from)
			.collect::<Result<Arc<_>, _>>()?;
		cc.dangerous()
			.set_certificate_verifier(Arc::new(tls::insecure::AltHostnameVerifier::new(
				roots.clone(),
				sans,
			)));
	}
	cc.key_log = transport::tls::key_log();
	let allow_custom_alpn = settings.alpn.is_none();
	if let Some(a) = &settings.alpn {
		cc.alpn_protocols = a.iter().map(|b| b.as_bytes().to_vec()).collect();
	} else {
		cc.alpn_protocols = vec![b"h2".into(), b"http/1.1".into()];
	}
	Ok((cc, roots, allow_custom_alpn))
}

/// Limits which files file-sourced backend TLS may read, from `config.fileAccess`.
/// xDS conversion has no access to the gateway config, so it is set once at startup.
static FILE_ACCESS: Lazy<ArcSwap<FileAccess>> = Lazy::new(Default::default);

pub fn set_file_access(file_access: FileAccess) {
	FILE_ACCESS.store(Arc::new(file_access));
}

/// Files a config reads its cert, key and root from, and the access rules they must pass.
#[derive(Clone)]
struct FileSources {
	cert: Option<PathBuf>,
	key: Option<PathBuf>,
	root: Option<PathBuf>,
	file_access: Arc<FileAccess>,
}

impl FileSources {
	fn is_empty(&self) -> bool {
		self.cert.is_none() && self.key.is_none() && self.root.is_none()
	}

	fn paths(&self) -> Vec<PathBuf> {
		[&self.cert, &self.key, &self.root]
			.into_iter()
			.flatten()
			.cloned()
			.collect()
	}

	fn read(&self) -> anyhow::Result<CertMaterial> {
		anyhow::ensure!(
			self.cert.is_some() == self.key.is_some(),
			"backend TLS cert_path and key_path must be set together"
		);
		let read = |path: &Option<PathBuf>| {
			path
				.as_deref()
				.map(|path| -> anyhow::Result<Vec<u8>> {
					self.file_access.check(path)?;
					Ok(fs_err::read(path)?)
				})
				.transpose()
		};
		Ok(CertMaterial {
			cert: read(&self.cert)?,
			key: read(&self.key)?,
			root: read(&self.root)?,
		})
	}
}

fn reload_client_config(
	files: &FileSources,
	settings: &TlsSettings,
) -> anyhow::Result<(ClientConfig, Arc<RootCertStore>, bool)> {
	build_client_config(files.read()?, settings, &[])
}

fn reload_and_publish(
	data: &ArcSwap<PerAlpnConfigData>,
	files: &FileSources,
	settings: &TlsSettings,
) -> anyhow::Result<()> {
	let (config, roots, allow_custom_alpn) = reload_client_config(files, settings)?;
	data.store(Arc::new(PerAlpnConfigData::new(
		Arc::new(config),
		roots,
		allow_custom_alpn,
	)));
	Ok(())
}

/// Reloads the config when the files change; rotation doesn't produce a new xDS resource.
fn spawn_cert_file_watcher(
	config: &PerAlpnConfig,
	files: FileSources,
	settings: TlsSettings,
) -> PerAlpnConfig {
	// Plain unit tests have no Tokio runtime; skip the watcher there.
	let Ok(rt) = tokio::runtime::Handle::try_current() else {
		trace!("skipping backend TLS cert/key/root file watch: no Tokio runtime available");
		return config.clone();
	};
	let paths = files.paths();
	let data = config.data_handle();
	let task = rt.spawn(async move {
		// Retry on watch errors (e.g. inotify limits) so hot-reload isn't lost for good.
		const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
		loop {
			let mut watched = match crate::util::watch_files_with_options(
				paths.clone(),
				crate::util::WatchFilesOptions::default()
					// Rotation tools often replace files atomically; re-establish the watch on that.
					.reload_on_disappearance(true)
					.close_on_removal(true),
			) {
				Ok(w) => w,
				Err(e) => {
					warn!(
						"failed to watch backend TLS cert/key/root files, retrying in {RETRY_DELAY:?}: {e}"
					);
					tokio::time::sleep(RETRY_DELAY).await;
					continue;
				},
			};
			loop {
				let Some(invalidated) = watched.changed_invalidated().await else {
					warn!("backend TLS cert/key/root file watch closed unexpectedly, re-establishing");
					break;
				};
				match reload_and_publish(&data, &files, &settings) {
					Ok(()) => {
						info!("reloaded backend TLS config after cert/key/root file change");
					},
					Err(e) => {
						warn!("failed to reload backend TLS cert/key/root files, keeping previous config: {e}");
					},
				}
				if invalidated {
					break;
				}
			}
		}
	});
	config.clone().with_watcher(task)
}

impl ResolvedBackendTLS {
	pub fn try_into(self) -> anyhow::Result<BackendTLS> {
		self.try_into_with(FILE_ACCESS.load_full())
	}

	/// Like `try_into`, with `file_access` limiting where `cert_path`/`key_path`/`root_path` may point.
	fn try_into_with(self, file_access: Arc<FileAccess>) -> anyhow::Result<BackendTLS> {
		let metadata = BackendTLSInfo::from_resolved(&self);
		let hostname_override = self.hostname.map(|s| s.try_into()).transpose()?;

		if self.cert.is_some() != self.key.is_some() {
			anyhow::bail!("backend TLS requires both cert and key")
		}
		let source: BackendTLSSource = if self.spiffe {
			if self.cert.is_some()
				|| self.key.is_some()
				|| self.root.is_some()
				|| self.insecure
				|| self.insecure_host
				|| self.key_exchange_groups.is_some()
				|| self.cert_path.is_some()
				|| self.key_path.is_some()
				|| self.root_path.is_some()
			{
				anyhow::bail!(
					"backend TLS 'spiffe' is mutually exclusive with 'cert'/'key'/'root'/'insecure'/'insecureHost'/'keyExchangeGroups'"
				);
			}
			let verify_sans = self.subject_alt_names.unwrap_or_default();
			let trust_domains = trust_domains_from_sans(&verify_sans)?;
			BackendTLSSource::Spiffe(SpiffeBackendTLS {
				alpn: self.alpn,
				verify_sans,
				trust_domains,
			})
		} else {
			let files = FileSources {
				cert: self.cert_path,
				key: self.key_path,
				root: self.root_path,
				file_access,
			};
			let should_watch = !files.is_empty();
			// Files are re-read on every reload, so inline values would be lost.
			if should_watch && (self.cert.is_some() || self.key.is_some() || self.root.is_some()) {
				anyhow::bail!(
					"backend TLS cert/key/root must not mix inline values with file paths: once any of cert_path/key_path/root_path is set, cert/key/root must be unset"
				);
			}
			let settings = TlsSettings {
				insecure: self.insecure,
				insecure_host: self.insecure_host,
				subject_alt_names: self.subject_alt_names,
				key_exchange_groups: self.key_exchange_groups,
				alpn: self.alpn,
			};

			let (cc, roots, allow_custom_alpn) = if should_watch {
				reload_client_config(&files, &settings)?
			} else {
				build_client_config(
					CertMaterial {
						cert: self.cert,
						key: self.key,
						root: self.root,
					},
					&settings,
					&[],
				)?
			};
			let config = PerAlpnConfig::new(Arc::new(cc), roots, allow_custom_alpn);
			let config = if should_watch {
				spawn_cert_file_watcher(&config, files, settings)
			} else {
				config
			};
			BackendTLSSource::Static(config)
		};

		Ok(BackendTLS {
			hostname_override,
			source,
			metadata,
		})
	}
}

impl LocalBackendTLS {
	pub async fn try_into(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<BackendTLS> {
		let cert = match self.cert {
			Some(path) => Some(
				resources
					.fetch(crate::resource_manager::ResourceRef::File(path))
					.await?
					.to_vec(),
			),
			None => None,
		};
		let key = match self.key {
			Some(path) => Some(
				resources
					.fetch(crate::resource_manager::ResourceRef::File(path))
					.await?
					.to_vec(),
			),
			None => None,
		};
		let root = match self.root {
			Some(path) => Some(
				resources
					.fetch(crate::resource_manager::ResourceRef::File(path))
					.await?
					.to_vec(),
			),
			None => None,
		};

		ResolvedBackendTLS {
			cert,
			key,
			root,
			hostname: self.hostname,
			insecure: self.insecure,
			insecure_host: self.insecure_host,
			alpn: self.alpn,
			subject_alt_names: self.subject_alt_names,
			key_exchange_groups: self.key_exchange_groups,
			cert_path: None,
			key_path: None,
			root_path: None,
			spiffe: self.spiffe.is_some(),
		}
		.try_into()
	}
}

#[cfg(test)]
mod hot_reload_tests {
	use std::path::Path;
	use std::time::Duration;

	use rcgen::{CertificateParams, KeyPair};

	use super::*;

	fn self_signed_cert_key() -> (Vec<u8>, Vec<u8>) {
		let key = KeyPair::generate().unwrap();
		let params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
		let cert = params.self_signed(&key).unwrap();
		(cert.pem().into_bytes(), key.serialize_pem().into_bytes())
	}

	fn write_cert_key(dir: &Path) -> (PathBuf, PathBuf) {
		let (cert, key) = self_signed_cert_key();
		let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
		std::fs::write(&cert_path, cert).unwrap();
		std::fs::write(&key_path, key).unwrap();
		(cert_path, key_path)
	}

	fn from_files(file_access: FileAccess, cert: &Path, key: &Path) -> anyhow::Result<BackendTLS> {
		ResolvedBackendTLS {
			insecure: true,
			cert_path: Some(cert.to_path_buf()),
			key_path: Some(key.to_path_buf()),
			..Default::default()
		}
		.try_into_with(Arc::new(file_access))
	}

	/// Polls until the config differs from `previous` (reloads are debounced by 250ms).
	async fn next_config(tls: &BackendTLS, previous: &Arc<ClientConfig>) -> Arc<ClientConfig> {
		let mut current = tls.base_config().config;
		for _ in 0..50 {
			if !Arc::ptr_eq(previous, &current) {
				break;
			}
			tokio::time::sleep(Duration::from_millis(100)).await;
			current = tls.base_config().config;
		}
		current
	}

	#[test]
	fn inline_cert_with_file_based_root_is_rejected() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, _) = write_cert_key(dir.path());
		let (cert, key) = self_signed_cert_key();

		let err = ResolvedBackendTLS {
			insecure: true,
			cert: Some(cert),
			key: Some(key),
			root_path: Some(cert_path),
			..Default::default()
		}
		.try_into_with(Default::default())
		.expect_err("inline cert/key alongside a file-based root must be rejected");
		assert!(
			err
				.to_string()
				.contains("must not mix inline values with file paths")
		);
	}

	#[test]
	fn cert_path_and_key_path_must_be_set_together() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());

		for (cert, key) in [(Some(cert_path), None), (None, Some(key_path))] {
			let err = ResolvedBackendTLS {
				insecure: true,
				cert_path: cert,
				key_path: key,
				..Default::default()
			}
			.try_into_with(Default::default())
			.expect_err("a cert without a key (or the reverse) must be rejected");
			assert!(err.to_string().contains("must be set together"));
		}
	}

	#[test]
	fn files_must_pass_file_access() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());

		let deny = FileAccess {
			deny: vec![dir.path().to_path_buf()],
			..Default::default()
		};
		let err = from_files(deny, &cert_path, &key_path).expect_err("denied file must be rejected");
		assert!(err.to_string().contains("config.fileAccess"));
	}

	#[tokio::test]
	async fn reloads_client_cert_on_file_change() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());
		let tls = from_files(Default::default(), &cert_path, &key_path).unwrap();
		let before = tls.base_config().config;

		// Let the watcher register before the files are rewritten.
		tokio::time::sleep(Duration::from_millis(300)).await;
		write_cert_key(dir.path());

		let after = next_config(&tls, &before).await;
		assert!(
			!Arc::ptr_eq(&before, &after),
			"expected backend TLS config to hot-reload after cert/key file rotation"
		);
	}

	#[tokio::test]
	async fn keeps_reloading_after_a_delete_and_recreate_rotation() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());
		let tls = from_files(Default::default(), &cert_path, &key_path).unwrap();
		let initial = tls.base_config().config;
		tokio::time::sleep(Duration::from_millis(300)).await;

		// Delete and recreate, so the watcher has to re-establish its watch.
		std::fs::remove_file(&cert_path).unwrap();
		std::fs::remove_file(&key_path).unwrap();
		write_cert_key(dir.path());
		let after_recreate = next_config(&tls, &initial).await;
		assert!(
			!Arc::ptr_eq(&initial, &after_recreate),
			"expected reload after delete-and-recreate rotation"
		);

		// Let the re-established watch settle before the next rotation.
		tokio::time::sleep(Duration::from_millis(300)).await;
		write_cert_key(dir.path());
		let after_second_rotation = next_config(&tls, &after_recreate).await;
		assert!(
			!Arc::ptr_eq(&after_recreate, &after_second_rotation),
			"watcher must still be running after a delete-and-recreate rotation, not stopped"
		);
	}

	#[cfg(unix)]
	#[test]
	fn reload_keeps_previous_config_if_a_file_is_not_allowed() {
		let dir = tempfile::tempdir().unwrap();
		let outside = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());
		let outside_cert = outside.path().join("cert.pem");
		std::fs::copy(&cert_path, &outside_cert).unwrap();
		let files = FileSources {
			cert: Some(cert_path.clone()),
			key: Some(key_path),
			root: None,
			file_access: Arc::new(FileAccess {
				allow: vec![dir.path().to_path_buf()],
				..Default::default()
			}),
		};
		let settings = TlsSettings {
			insecure: true,
			..Default::default()
		};
		let (config, roots, allow_custom_alpn) = reload_client_config(&files, &settings).unwrap();
		let tls = PerAlpnConfig::new(Arc::new(config), roots, allow_custom_alpn);
		let before = tls.config_for(None);

		std::fs::remove_file(&cert_path).unwrap();
		std::os::unix::fs::symlink(&outside_cert, &cert_path).unwrap();

		let error = reload_and_publish(&tls.data_handle(), &files, &settings).unwrap_err();
		assert!(error.to_string().contains("config.fileAccess"), "{error}");
		let after = tls.config_for(None);
		assert!(
			Arc::ptr_eq(&before, &after),
			"a disallowed file must not be loaded"
		);
	}

	#[tokio::test]
	async fn watcher_task_stops_once_config_is_dropped() {
		let dir = tempfile::tempdir().unwrap();
		let (cert_path, key_path) = write_cert_key(dir.path());
		let tls = from_files(Default::default(), &cert_path, &key_path).unwrap();

		let BackendTLSSource::Static(config) = &tls.source else {
			panic!("expected a static backend TLS source");
		};
		let weak = config
			.watcher_weak()
			.expect("watcher should be attached while the config is alive");
		assert!(
			weak.upgrade().is_some(),
			"watcher guard should still be alive"
		);

		drop(tls);

		assert!(
			weak.upgrade().is_none(),
			"dropping every clone of BackendTLS must drop (and abort) its watcher guard"
		);
	}

	#[test]
	fn info_reports_file_paths_instead_of_pem() {
		let info = BackendTLSInfo::from_resolved(&ResolvedBackendTLS {
			cert_path: Some("/certs/tls.crt".into()),
			key_path: Some("/certs/tls.key".into()),
			root_path: Some("/certs/ca.crt".into()),
			..Default::default()
		});
		assert_eq!(info.cert_path.as_deref(), Some("/certs/tls.crt"));
		assert_eq!(info.key_path.as_deref(), Some("/certs/tls.key"));
		assert_eq!(info.root_path.as_deref(), Some("/certs/ca.crt"));
		assert!(info.cert.is_none() && info.root.is_none());
		assert!(!info.system_roots);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn spiffe_backend_derives_trust_domains_at_config_load() {
		let sans = [
			"spiffe://Z.example/service",
			"api.partner.example",
			"spiffe://a_example/service",
			"spiffe://z.EXAMPLE/another",
		]
		.map(String::from)
		.to_vec();
		let config = ResolvedBackendTLS {
			spiffe: true,
			subject_alt_names: Some(sans.clone()),
			..Default::default()
		}
		.try_into()
		.unwrap();
		let BackendTLSSource::Spiffe(config) = config.source else {
			panic!("expected SPIFFE backend TLS");
		};
		assert_eq!(
			config.trust_domains,
			[
				TrustDomain::new("a_example").unwrap(),
				TrustDomain::new("z.example").unwrap(),
			]
		);
		assert_eq!(config.verify_sans, sans);
	}

	#[test]
	fn spiffe_backend_dns_sans_do_not_add_trust_domains() {
		let sans = vec![
			"federated.example".to_string(),
			"api.partner.example".to_string(),
		];
		let config = ResolvedBackendTLS {
			spiffe: true,
			subject_alt_names: Some(sans.clone()),
			..Default::default()
		}
		.try_into()
		.unwrap();
		let BackendTLSSource::Spiffe(config) = config.source else {
			panic!("expected SPIFFE backend TLS");
		};
		assert!(config.trust_domains.is_empty());
		assert_eq!(config.verify_sans, sans);
	}

	#[test]
	fn spiffe_backend_rejects_invalid_sans_at_config_load() {
		for san in [
			"",
			"bad domain",
			"https://example.org/service",
			"spiffe://",
			"spiffe://example.org:443/service",
			"spiffe://example.org/service?query=1",
		] {
			let result = ResolvedBackendTLS {
				spiffe: true,
				subject_alt_names: Some(vec![
					"spiffe://example.org/valid".to_string(),
					san.to_string(),
				]),
				..Default::default()
			}
			.try_into();
			assert!(
				result
					.unwrap_err()
					.to_string()
					.contains("invalid SPIFFE verification SAN"),
				"invalid SAN {san:?} must reject the backend TLS configuration"
			);
		}
	}

	#[test]
	fn spiffe_backend_without_sans_has_no_federated_domains() {
		let config = ResolvedBackendTLS {
			spiffe: true,
			..Default::default()
		}
		.try_into()
		.unwrap();
		let BackendTLSSource::Spiffe(config) = config.source else {
			panic!("expected SPIFFE backend TLS");
		};
		assert!(config.trust_domains.is_empty());
		assert!(config.verify_sans.is_empty());
	}

	#[cfg(feature = "fips")]
	#[test]
	fn fips_config_backend_tls_rejects_non_approved_key_exchange_group() {
		let result = ResolvedBackendTLS {
			insecure: true,
			key_exchange_groups: Some(vec![tls::KeyExchangeGroup::X25519]),
			..Default::default()
		}
		.try_into();
		let err = match result {
			Ok(_) => panic!("non-approved backend key exchange group was accepted"),
			Err(err) => err,
		};
		assert!(
			err.to_string().contains("X25519"),
			"error should name the configured key exchange group, got: {err}"
		);
	}

	#[test]
	fn dynamic_client_certificate_validates_pem_and_key_pair() {
		let key = rcgen::KeyPair::generate().unwrap();
		let mut params = rcgen::CertificateParams::default();
		params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
		let certificate = params.self_signed(&key).unwrap();
		let pem = certificate.pem();
		let key_pem = key.serialize_pem();

		let bundle = format!("{pem}{key_pem}");
		let dynamic = ClientCertificate::from_pem_bundle(bundle.as_bytes()).unwrap();
		assert_ne!(dynamic.fingerprint, [0; 32]);

		let other_key = rcgen::KeyPair::generate().unwrap().serialize_pem();
		assert!(ClientCertificate::from_pem_bundle(format!("{pem}{other_key}").as_bytes()).is_err());
		assert!(ClientCertificate::from_pem_bundle(pem.as_bytes()).is_err());
		assert!(ClientCertificate::from_pem_bundle(format!("{bundle}{other_key}").as_bytes()).is_err());
		assert!(ClientCertificate::from_pem(b"not PEM", key_pem.as_bytes()).is_err());
	}

	#[test]
	fn dynamic_client_certificate_allows_absent_extended_key_usage() {
		for (usages, accepted) in [
			(vec![], true),
			(vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth], true),
			(vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth], false),
		] {
			let key = rcgen::KeyPair::generate().unwrap();
			let mut params = rcgen::CertificateParams::default();
			params.extended_key_usages = usages.clone();
			let certificate = params.self_signed(&key).unwrap();
			let result =
				ClientCertificate::from_pem(certificate.pem().as_bytes(), key.serialize_pem().as_bytes());
			assert_eq!(result.is_ok(), accepted, "usages: {usages:?}");
		}
	}

	#[test]
	fn dynamic_client_certificate_reuses_only_matching_backend_pool() {
		use std::collections::hash_map::DefaultHasher;
		use std::hash::{Hash, Hasher};

		let key = rcgen::KeyPair::generate().unwrap();
		let mut params = rcgen::CertificateParams::default();
		params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
		let certificate = params.self_signed(&key).unwrap();
		let dynamic =
			ClientCertificate::from_pem(certificate.pem().as_bytes(), key.serialize_pem().as_bytes())
				.unwrap();
		let base = SYSTEM_TRUST.base_config();
		let same_certificate = dynamic.apply_to(&base);
		let same_certificate_again = dynamic.apply_to(&base);
		let other_base = ResolvedBackendTLS::default()
			.try_into()
			.unwrap()
			.base_config();
		let other_key = rcgen::KeyPair::generate().unwrap();
		let mut other_params = rcgen::CertificateParams::default();
		other_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
		let other_certificate = other_params.self_signed(&other_key).unwrap();
		let other_dynamic = ClientCertificate::from_pem(
			other_certificate.pem().as_bytes(),
			other_key.serialize_pem().as_bytes(),
		)
		.unwrap();

		assert!(Arc::ptr_eq(
			&same_certificate.config,
			&same_certificate_again.config
		));
		assert_eq!(same_certificate, same_certificate_again);
		assert_ne!(same_certificate, other_dynamic.apply_to(&base));
		assert_ne!(same_certificate, dynamic.apply_to(&other_base));

		let mut first_hash = DefaultHasher::new();
		same_certificate.hash(&mut first_hash);
		let mut second_hash = DefaultHasher::new();
		same_certificate_again.hash(&mut second_hash);
		assert_eq!(first_hash.finish(), second_hash.finish());
	}

	fn ca_and_leaf(uri_san: &str) -> (Vec<u8>, CertificateDer<'static>, Vec<u8>) {
		let ca_key = rcgen::KeyPair::generate().unwrap();
		let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
		ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		let ca_cert = ca_params.self_signed(&ca_key).unwrap();
		let issuer = rcgen::Issuer::new(ca_params, ca_key);

		let leaf_key = rcgen::KeyPair::generate().unwrap();
		let mut leaf_params = rcgen::CertificateParams::default();
		leaf_params.is_ca = rcgen::IsCa::NoCa;
		leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
		leaf_params
			.subject_alt_names
			.push(rcgen::SanType::URI(uri_san.try_into().unwrap()));
		let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
		(
			ca_cert.pem().into_bytes(),
			leaf_cert.der().clone(),
			leaf_key.serialize_pem().into_bytes(),
		)
	}

	#[tokio::test]
	async fn expected_sans_enforces_exact_uri_san_and_separates_pool_keys() {
		use std::collections::hash_map::DefaultHasher;
		use std::hash::{Hash, Hasher};

		let worker_a = "spiffe://cluster.local/ns/ate-system/sa/ateworker";
		let worker_b = "spiffe://cluster.local/ns/default/sa/attacker";
		let (ca_pem, leaf_a_der, leaf_a_key_pem) = ca_and_leaf(worker_a);

		// Even when insecure_host is enabled on the base policy, expected_sans enforces exact SAN matching.
		let tls = ResolvedBackendTLS {
			root: Some(ca_pem),
			insecure_host: true,
			..Default::default()
		}
		.try_into_with(Default::default())
		.unwrap();
		let BackendTLSSource::Static(per_alpn) = &tls.source else {
			panic!("expected static backend TLS");
		};
		let (base_config, roots) = per_alpn.config_and_roots_for(None);

		let make_versioned = |san: &str| VersionedBackendTLS {
			hostname_override: None,
			config: base_config.clone(),
			expected_identities: Some(ExpectedIdentities {
				roots: roots.clone(),
				identities: ExpectedPeerIdentities::SubjectAltNames(Arc::from(vec![
					tls::ExtendedServerName::try_from(san.to_owned()).unwrap(),
				])),
			}),
			peer_identity_mode: tls::PeerIdentityMode::Spiffe,
			client_certificate: None,
		};

		let expect_a = make_versioned(worker_a);
		let expect_b = make_versioned(worker_b);
		assert_ne!(expect_a, expect_b);
		let hash_of = |v: &VersionedBackendTLS| {
			let mut h = DefaultHasher::new();
			v.hash(&mut h);
			h.finish()
		};
		assert_ne!(hash_of(&expect_a), hash_of(&expect_b));

		let server_cfg = Arc::new(
			rustls::ServerConfig::builder_with_provider(transport::tls::provider())
				.with_protocol_versions(transport::tls::ALL_TLS_VERSIONS)
				.unwrap()
				.with_no_client_auth()
				.with_single_cert(vec![leaf_a_der], parse_key(&leaf_a_key_pem).unwrap())
				.unwrap(),
		);
		let handshake = |client_cfg: Arc<ClientConfig>| {
			let server_cfg = server_cfg.clone();
			async move {
				let (client_io, server_io) = tokio::io::duplex(4096);
				let server = tokio::spawn(async move {
					let _ = tokio_rustls::TlsAcceptor::from(server_cfg)
						.accept(server_io)
						.await;
				});
				let server_name = ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
				let res = tokio_rustls::TlsConnector::from(client_cfg)
					.connect(server_name, client_io)
					.await;
				let _ = server.await;
				res
			}
		};

		assert!(
			handshake(expect_a.connect_config()).await.is_ok(),
			"matching SPIFFE URI SAN must verify"
		);
		assert!(
			handshake(expect_b.connect_config()).await.is_err(),
			"mismatched SPIFFE URI SAN signed by the same CA must be rejected"
		);
	}
}
