use std::fmt;
use std::fmt::Formatter;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::Arc;

use agent_core::strng;
use agent_core::strng::Strng;
use futures_util::TryFutureExt;
use rustls::crypto::SupportedKxGroup;
#[cfg(feature = "crypto-aws-lc")]
use rustls::crypto::aws_lc_rs::kx_group;
use rustls::server::ParsedCertificate;
use rustls::{ServerConfig, SupportedCipherSuite};
use rustls_pki_types::{CertificateDer, InvalidDnsNameError, ServerName};
use tracing::warn;
use x509_parser::certificate::X509Certificate;

use crate::apply;
// Provider construction lives in the central `crypto` module; re-export its
// public factories through the existing `transport::tls` path.
pub use crate::crypto::tls::{provider, provider_with_options_validated};
use crate::serdes::schema;
use crate::transport::stream::Socket;
use crate::types::discovery::Identity;

pub static ALL_TLS_VERSIONS: &[&rustls::SupportedProtocolVersion] =
	&[&rustls::version::TLS12, &rustls::version::TLS13];

/// All currently supported cipher suites.
#[cfg(feature = "crypto-aws-lc")]
pub static ALL_CIPHER_SUITES: &[SupportedCipherSuite] = &[
	// TLS 1.3 cipher suites
	rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
	// TLS 1.2 cipher suites
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
];

/// All currently supported cipher suites (SymCrypt provider).
#[cfg(feature = "crypto-symcrypt")]
pub static ALL_CIPHER_SUITES: &[SupportedCipherSuite] = &[
	// TLS 1.3 cipher suites
	rustls_symcrypt::TLS13_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS13_AES_128_GCM_SHA256,
	rustls_symcrypt::TLS13_CHACHA20_POLY1305_SHA256,
	// TLS 1.2 cipher suites
	rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
	rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
	rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
	rustls_symcrypt::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
];

// Default cipher suites to use if user does not specify cipher suites
#[cfg(feature = "crypto-aws-lc")]
pub static DEFAULT_CIPHER_SUITES: &[SupportedCipherSuite] = &[
	rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
	rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
];

#[cfg(feature = "crypto-symcrypt")]
pub static DEFAULT_CIPHER_SUITES: &[SupportedCipherSuite] = &[
	rustls_symcrypt::TLS13_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS13_AES_128_GCM_SHA256,
	rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
	rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
	rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
];

#[cfg(all(feature = "crypto-aws-lc", not(feature = "fips")))]
pub static DEFAULT_KEY_EXCHANGE_GROUPS: &[&'static dyn SupportedKxGroup] = &[
	kx_group::X25519MLKEM768,
	kx_group::X25519,
	kx_group::SECP256R1,
	kx_group::SECP384R1,
];

// Bare X25519 is not an approved group; the AWS-LC FIPS module does report
// X25519MLKEM768 as approved, so the hybrid PQC group stays.
#[cfg(feature = "fips")]
pub static DEFAULT_KEY_EXCHANGE_GROUPS: &[&'static dyn SupportedKxGroup] = &[
	kx_group::X25519MLKEM768,
	kx_group::SECP256R1,
	kx_group::SECP384R1,
];

// Keep the SymCrypt backend on the classical groups.
#[cfg(feature = "crypto-symcrypt")]
pub static DEFAULT_KEY_EXCHANGE_GROUPS: &[&'static dyn SupportedKxGroup] = &[
	rustls_symcrypt::X25519,
	rustls_symcrypt::SECP256R1,
	rustls_symcrypt::SECP384R1,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[allow(non_camel_case_types)]
pub enum CipherSuite {
	// TLS 1.3
	#[serde(alias = "TLS13_AES_256_GCM_SHA384")]
	TLS_AES_256_GCM_SHA384,
	#[serde(alias = "TLS13_AES_128_GCM_SHA256")]
	TLS_AES_128_GCM_SHA256,
	#[serde(alias = "TLS13_CHACHA20_POLY1305_SHA256")]
	TLS_CHACHA20_POLY1305_SHA256,

	// TLS 1.2
	#[serde(alias = "ECDHE-ECDSA-AES256-GCM-SHA384")]
	TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
	#[serde(alias = "ECDHE-ECDSA-AES128-GCM-SHA256")]
	TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
	#[serde(alias = "ECDHE-ECDSA-CHACHA20-POLY1305")]
	TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
	#[serde(alias = "ECDHE-RSA-AES256-GCM-SHA384")]
	TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
	#[serde(alias = "ECDHE-RSA-AES128-GCM-SHA256")]
	TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
	#[serde(alias = "ECDHE-RSA-CHACHA20-POLY1305")]
	TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
}

impl CipherSuite {
	pub const fn as_str_name(&self) -> &'static str {
		match self {
			// TLS 1.3
			CipherSuite::TLS_AES_256_GCM_SHA384 => "TLS_AES_256_GCM_SHA384",
			CipherSuite::TLS_AES_128_GCM_SHA256 => "TLS_AES_128_GCM_SHA256",
			CipherSuite::TLS_CHACHA20_POLY1305_SHA256 => "TLS_CHACHA20_POLY1305_SHA256",

			// TLS 1.2
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => {
				"TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384"
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => {
				"TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256"
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => {
				"TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256"
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
			CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => {
				"TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256"
			},
		}
	}

	#[cfg(feature = "crypto-aws-lc")]
	pub const fn to_supported_cipher_suite(&self) -> SupportedCipherSuite {
		match self {
			// TLS 1.3 cipher suites
			CipherSuite::TLS_AES_256_GCM_SHA384 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384
			},
			CipherSuite::TLS_AES_128_GCM_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256
			},
			CipherSuite::TLS_CHACHA20_POLY1305_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256
			},

			// TLS 1.2 cipher suites
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => {
				rustls::crypto::aws_lc_rs::cipher_suite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
			},
		}
	}

	#[cfg(feature = "crypto-symcrypt")]
	pub fn to_supported_cipher_suite(&self) -> SupportedCipherSuite {
		match self {
			// TLS 1.3 cipher suites
			CipherSuite::TLS_AES_256_GCM_SHA384 => rustls_symcrypt::TLS13_AES_256_GCM_SHA384,
			CipherSuite::TLS_AES_128_GCM_SHA256 => rustls_symcrypt::TLS13_AES_128_GCM_SHA256,
			CipherSuite::TLS_CHACHA20_POLY1305_SHA256 => rustls_symcrypt::TLS13_CHACHA20_POLY1305_SHA256,

			// TLS 1.2 cipher suites
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => {
				rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => {
				rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
			},
			CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => {
				rustls_symcrypt::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => {
				rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => {
				rustls_symcrypt::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
			},
			CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => {
				rustls_symcrypt::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
			},
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[allow(non_camel_case_types)]
pub enum KeyExchangeGroup {
	X25519,
	#[serde(rename = "P-256")]
	P256,
	#[serde(rename = "P-384")]
	P384,
	X25519_MLKEM768,
	MLKEM1024,
}

impl KeyExchangeGroup {
	pub const fn as_str_name(&self) -> &'static str {
		match self {
			KeyExchangeGroup::X25519 => "X25519",
			KeyExchangeGroup::P256 => "P-256",
			KeyExchangeGroup::P384 => "P-384",
			KeyExchangeGroup::X25519_MLKEM768 => "X25519_MLKEM768",
			KeyExchangeGroup::MLKEM1024 => "MLKEM1024",
		}
	}

	#[cfg(feature = "crypto-aws-lc")]
	pub(crate) fn supported_kx_group(&self) -> anyhow::Result<&'static dyn SupportedKxGroup> {
		Ok(match self {
			KeyExchangeGroup::X25519 => kx_group::X25519,
			KeyExchangeGroup::P256 => kx_group::SECP256R1,
			KeyExchangeGroup::P384 => kx_group::SECP384R1,
			KeyExchangeGroup::X25519_MLKEM768 => kx_group::X25519MLKEM768,
			KeyExchangeGroup::MLKEM1024 => kx_group::MLKEM1024,
		})
	}

	#[cfg(feature = "crypto-symcrypt")]
	pub(crate) fn supported_kx_group(&self) -> anyhow::Result<&'static dyn SupportedKxGroup> {
		Ok(match self {
			KeyExchangeGroup::X25519 => rustls_symcrypt::X25519,
			KeyExchangeGroup::P256 => rustls_symcrypt::SECP256R1,
			KeyExchangeGroup::P384 => rustls_symcrypt::SECP384R1,
			KeyExchangeGroup::X25519_MLKEM768 | KeyExchangeGroup::MLKEM1024 => {
				anyhow::bail!(
					"TLS key exchange group {} is unsupported by the SymCrypt backend",
					self.as_str_name()
				);
			},
		})
	}
}

/// Returns a shared rustls `KeyLog`. On release builds this always returns
/// `NoKeyLog` so TLS session secrets can never be logged in production. On
/// debug builds, honors `SSLKEYLOGFILE` (NSS keylog format) for use with
/// Wireshark/tcpdump decryption.
#[cfg(debug_assertions)]
pub fn key_log() -> Arc<dyn rustls::KeyLog> {
	static KEY_LOG: std::sync::LazyLock<Arc<dyn rustls::KeyLog>> = std::sync::LazyLock::new(|| {
		// KeyLogFile uses an internal mutex even when SSLKEYLOGFILE is unset, so
		// guard the env check to avoid any overhead when the user is not using it.
		if std::env::var("SSLKEYLOGFILE").is_ok() {
			Arc::new(rustls::KeyLogFile::new())
		} else {
			Arc::new(rustls::NoKeyLog)
		}
	});
	(*KEY_LOG).clone()
}

#[cfg(not(debug_assertions))]
pub fn key_log() -> Arc<dyn rustls::KeyLog> {
	Arc::new(rustls::NoKeyLog)
}

/// Startup warning when SSLKEYLOGFILE is honored (debug builds only).
pub fn warn_if_key_log_enabled() {
	#[cfg(debug_assertions)]
	if let Ok(path) = std::env::var("SSLKEYLOGFILE")
		&& !path.is_empty()
	{
		warn!("SSLKEYLOGFILE={path}; TLS session secrets will be written to disk (debug build only).");
	}
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
	#[error("tls handshake error: {0:?}")]
	Handshake(std::io::Error),
	#[error("{0}")]
	Anyhow(#[from] anyhow::Error),
}

pub async fn accept(conn: Socket, cfg: Arc<ServerConfig>) -> Result<Socket, Error> {
	let (ext, counter, inner) = conn.into_parts();
	let tls_cfg = cfg.clone();
	let stream = tokio_rustls::TlsAcceptor::from(tls_cfg)
		.accept(Box::new(inner))
		.map_err(Error::Handshake)
		.await?;
	Ok(Socket::from_tls(ext, counter, stream.into())?)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExtendedServerName {
	Native(ServerName<'static>),

	// A URI SAN
	URI(String),
}

impl TryFrom<String> for ExtendedServerName {
	type Error = InvalidDnsNameError;

	fn try_from(value: String) -> Result<Self, Self::Error> {
		if let Ok(v) = ServerName::try_from(value.clone()) {
			Ok(Self::Native(v))
		} else if value.contains("://") {
			Ok(Self::URI(value))
		} else {
			Err(InvalidDnsNameError)
		}
	}
}

impl ExtendedServerName {
	pub fn as_str(&self) -> std::borrow::Cow<'_, str> {
		match self {
			ExtendedServerName::Native(d) => d.to_str(),
			ExtendedServerName::URI(uri) => std::borrow::Cow::Borrowed(uri.as_str()),
		}
	}

	pub fn verify_server_name(
		&self,
		cert: &ParsedCertificate,
		der: &CertificateDer,
	) -> Result<(), rustls::Error> {
		match self {
			ExtendedServerName::Native(d) => rustls::client::verify_server_name(cert, d),
			ExtendedServerName::URI(want) => {
				use x509_parser::prelude::*;

				let (_, c) = X509Certificate::from_der(der)
					.map_err(|_e| rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding))?;
				let names = c
					.subject_alternative_name()
					.map_err(|_e| {
						rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName)
					})?
					.map(|x| &x.value.general_names);
				names
					.into_iter()
					.flatten()
					.filter_map(|n| match n {
						GeneralName::URI(uri) => Some(uri),
						_ => None,
					})
					.find(|cert_uri| **cert_uri == want.as_str())
					.ok_or_else(|| {
						rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName)
					})
					.map(|_| ())
			},
		}
	}
}

pub mod insecure {
	use std::sync::Arc;

	use rustls::client::WebPkiServerVerifier;
	use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
	use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
	use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
	use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

	#[derive(Debug)]
	pub struct NoServerNameVerification {
		inner: Arc<WebPkiServerVerifier>,
	}

	impl NoServerNameVerification {
		pub fn new(inner: Arc<WebPkiServerVerifier>) -> Self {
			Self { inner }
		}
	}

	impl ServerCertVerifier for NoServerNameVerification {
		fn verify_server_cert(
			&self,
			_end_entity: &CertificateDer<'_>,
			_intermediates: &[CertificateDer<'_>],
			_server_name: &ServerName<'_>,
			_ocsp: &[u8],
			_now: UnixTime,
		) -> Result<ServerCertVerified, rustls::Error> {
			match self
				.inner
				.verify_server_cert(_end_entity, _intermediates, _server_name, _ocsp, _now)
			{
				Ok(scv) => Ok(scv),
				Err(rustls::Error::InvalidCertificate(cert_error)) => {
					if matches!(
						cert_error,
						rustls::CertificateError::NotValidForName
							| rustls::CertificateError::NotValidForNameContext { .. }
					) {
						Ok(ServerCertVerified::assertion())
					} else {
						Err(rustls::Error::InvalidCertificate(cert_error))
					}
				},
				Err(e) => Err(e),
			}
		}

		fn verify_tls12_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.inner.verify_tls12_signature(message, cert, dss)
		}

		fn verify_tls13_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.inner.verify_tls13_signature(message, cert, dss)
		}

		fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
			self.inner.supported_verify_schemes()
		}
	}

	#[derive(Debug)]
	pub struct NoVerifier;

	impl ServerCertVerifier for NoVerifier {
		fn verify_server_cert(
			&self,
			_end_entity: &rustls_pki_types::CertificateDer,
			_intermediates: &[rustls_pki_types::CertificateDer],
			_server_name: &ServerName,
			_ocsp_response: &[u8],
			_now: UnixTime,
		) -> Result<ServerCertVerified, rustls::Error> {
			Ok(ServerCertVerified::assertion())
		}

		fn verify_tls12_signature(
			&self,
			_message: &[u8],
			_cert: &rustls_pki_types::CertificateDer,
			_dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			Ok(HandshakeSignatureValid::assertion())
		}

		fn verify_tls13_signature(
			&self,
			_message: &[u8],
			_cert: &rustls_pki_types::CertificateDer,
			_dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			Ok(HandshakeSignatureValid::assertion())
		}

		fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
			vec![
				SignatureScheme::RSA_PKCS1_SHA1,
				SignatureScheme::ECDSA_SHA1_Legacy,
				SignatureScheme::RSA_PKCS1_SHA256,
				SignatureScheme::ECDSA_NISTP256_SHA256,
				SignatureScheme::RSA_PKCS1_SHA384,
				SignatureScheme::ECDSA_NISTP384_SHA384,
				SignatureScheme::RSA_PKCS1_SHA512,
				SignatureScheme::ECDSA_NISTP521_SHA512,
				SignatureScheme::RSA_PSS_SHA256,
				SignatureScheme::RSA_PSS_SHA384,
				SignatureScheme::RSA_PSS_SHA512,
				SignatureScheme::ED25519,
				SignatureScheme::ED448,
			]
		}
	}

	#[derive(Debug)]
	pub struct AltHostnameVerifier {
		roots: Arc<rustls::RootCertStore>,
		alt_server_names: Arc<[super::ExtendedServerName]>,
	}

	impl AltHostnameVerifier {
		pub fn new(
			roots: Arc<rustls::RootCertStore>,
			alt_server_names: Arc<[super::ExtendedServerName]>,
		) -> Self {
			Self {
				roots,
				alt_server_names,
			}
		}
	}

	// A custom verifier that allows alternative server names to be accepted.
	// Build our own verifier, inspired by https://github.com/rustls/rustls/blob/ccb79947a4811412ee7dcddcd0f51ea56bccf101/rustls/src/webpki/server_verifier.rs#L239.
	impl ServerCertVerifier for AltHostnameVerifier {
		/// Will verify the certificate is valid in the following ways:
		/// - Signed by a  trusted `RootCertStore` CA
		/// - Not Expired
		fn verify_server_cert(
			&self,
			end_entity: &CertificateDer<'_>,
			intermediates: &[CertificateDer<'_>],
			_sn: &ServerName,
			ocsp_response: &[u8],
			now: UnixTime,
		) -> Result<ServerCertVerified, rustls::Error> {
			let cert = rustls::server::ParsedCertificate::try_from(end_entity)?;

			let algs = crate::crypto::tls::signature_verification_algorithms();
			rustls::client::verify_server_cert_signed_by_trust_anchor(
				&cert,
				&self.roots,
				intermediates,
				now,
				algs.all,
			)?;

			if !ocsp_response.is_empty() {
				tracing::trace!("Unvalidated OCSP response: {ocsp_response:?}");
			}

			// First attempt to verify the original server name...
			let mut last_error = None;
			for option in self.alt_server_names.iter() {
				match option.verify_server_name(&cert, end_entity) {
					Ok(_) => return Ok(ServerCertVerified::assertion()),
					Err(e) => {
						tracing::debug!("failed to verify alt hostname {option:?} ({e})",);
						last_error = Some(e)
					},
				}
			}
			Err(last_error.unwrap_or_else(|| rustls::Error::General("unexpected error".to_string())))
		}

		// Rest use the default implementations

		fn verify_tls12_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			rustls::crypto::verify_tls12_signature(
				message,
				cert,
				dss,
				&crate::crypto::tls::signature_verification_algorithms(),
			)
		}

		fn verify_tls13_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			rustls::crypto::verify_tls13_signature(
				message,
				cert,
				dss,
				&crate::crypto::tls::signature_verification_algorithms(),
			)
		}

		fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
			crate::crypto::tls::signature_verification_algorithms().supported_schemes()
		}
	}

	#[derive(Debug)]
	pub struct AllowInsecureMtlsVerifier {
		base: Arc<dyn ClientCertVerifier>,
	}

	impl AllowInsecureMtlsVerifier {
		pub fn new(base: Arc<dyn ClientCertVerifier>) -> Arc<Self> {
			Arc::new(Self { base })
		}
	}

	impl ClientCertVerifier for AllowInsecureMtlsVerifier {
		fn offer_client_auth(&self) -> bool {
			true
		}

		fn client_auth_mandatory(&self) -> bool {
			false
		}

		fn root_hint_subjects(&self) -> &[DistinguishedName] {
			self.base.root_hint_subjects()
		}

		fn verify_client_cert(
			&self,
			end_entity: &CertificateDer<'_>,
			intermediates: &[CertificateDer<'_>],
			now: UnixTime,
		) -> Result<ClientCertVerified, rustls::Error> {
			match self.base.verify_client_cert(end_entity, intermediates, now) {
				Ok(verified) => Ok(verified),
				Err(err) => {
					tracing::debug!(
						"allow_insecure_mtls: accepting client cert despite verification error: {err}"
					);
					Ok(ClientCertVerified::assertion())
				},
			}
		}

		fn verify_tls12_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.base.verify_tls12_signature(message, cert, dss)
		}

		fn verify_tls13_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.base.verify_tls13_signature(message, cert, dss)
		}

		fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
			self.base.supported_verify_schemes()
		}
	}
}

pub mod trustdomain {
	use std::fmt::Debug;
	use std::sync::Arc;

	use rustls::client::danger::HandshakeSignatureValid;
	use rustls::pki_types::{CertificateDer, UnixTime};
	use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
	use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

	use crate::types::discovery::Identity;
	use crate::*;

	#[derive(Debug)]
	pub struct TrustDomainVerifier {
		base: Arc<dyn ClientCertVerifier>,
		allowed_trust_domains: Arc<[Strng]>,
	}

	impl TrustDomainVerifier {
		pub fn new(
			base: Arc<dyn ClientCertVerifier>,
			allowed_trust_domains: Arc<[Strng]>,
		) -> Arc<Self> {
			Arc::new(Self {
				base,
				allowed_trust_domains,
			})
		}

		fn verify_trust_domain(&self, client_cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
			use x509_parser::prelude::*;
			if self.allowed_trust_domains.is_empty() {
				// No restriction configured; rely on CA-level trust only.
				return Ok(());
			}
			let (_, c) = X509Certificate::from_der(client_cert)
				.map_err(|_e| rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding))?;
			let (ids, _) = super::sans(&c, super::PeerIdentityMode::Istio).map_err(|_e| {
				rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)
			})?;
			trace!(
				"verifying client identities {ids:?} against allowed trust domains {:?}",
				self.allowed_trust_domains
			);
			ids
				.iter()
				.find(|id| match id {
					Identity::Spiffe { trust_domain, .. } => {
						self.allowed_trust_domains.contains(trust_domain)
					},
				})
				.ok_or_else(|| {
					rustls::Error::InvalidCertificate(rustls::CertificateError::Other(rustls::OtherError(
						Arc::new(super::LocalError::Invalid(format!(
							"identity verification error: peer did not present an allowed trustdomain \
							(allowed: [{}]), got {}",
							self.allowed_trust_domains.join(", "),
							super::display_list(&ids)
						))),
					)))
				})
				.map(|_| ())
		}
	}

	// Implement our custom ClientCertVerifier logic. We only want to add an extra check, but
	// need a decent amount of boilerplate to do so.
	impl ClientCertVerifier for TrustDomainVerifier {
		fn root_hint_subjects(&self) -> &[DistinguishedName] {
			self.base.root_hint_subjects()
		}

		fn verify_client_cert(
			&self,
			end_entity: &CertificateDer<'_>,
			intermediates: &[CertificateDer<'_>],
			now: UnixTime,
		) -> Result<ClientCertVerified, rustls::Error> {
			let res = self
				.base
				.verify_client_cert(end_entity, intermediates, now)?;
			self.verify_trust_domain(end_entity)?;
			Ok(res)
		}

		fn verify_tls12_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.base.verify_tls12_signature(message, cert, dss)
		}

		fn verify_tls13_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			self.base.verify_tls13_signature(message, cert, dss)
		}

		fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
			self.base.supported_verify_schemes()
		}
	}

	#[cfg(test)]
	mod tests {
		use std::time::{Duration, SystemTime};

		use rcgen::{
			CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, Issuer, KeyPair,
			KeyUsagePurpose, SanType, SerialNumber,
		};
		use rustls::pki_types::CertificateDer;

		use super::*;

		/// Generate a leaf cert with a SPIFFE URI SAN for the given trust domain, signed by a test CA.
		fn make_spiffe_cert(trust_domain: &str) -> CertificateDer<'static> {
			let kp = KeyPair::generate().unwrap();
			let ca_kp = KeyPair::generate().unwrap();

			let mut params = CertificateParams::default();
			params.not_before = SystemTime::now().into();
			params.not_after = (SystemTime::now() + Duration::from_secs(3600)).into();
			params.serial_number = Some(SerialNumber::from_slice(&[1]));
			let mut dn = DistinguishedName::new();
			dn.push(DnType::OrganizationName, trust_domain);
			params.distinguished_name = dn;
			params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
			params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
			let spiffe_uri = format!("spiffe://{trust_domain}/ns/default/sa/test");
			params.subject_alt_names = vec![SanType::URI(spiffe_uri.try_into().unwrap())];

			let mut ca_params = CertificateParams::default();
			ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
			ca_params.not_before = SystemTime::now().into();
			ca_params.not_after = (SystemTime::now() + Duration::from_secs(3600)).into();
			let _ca_cert = ca_params.self_signed(&ca_kp).unwrap();
			let issuer = Issuer::from_params(&ca_params, &ca_kp);

			let cert = params.signed_by(&kp, &issuer).unwrap();
			CertificateDer::from(cert.der().to_vec())
		}

		/// Generate a leaf cert with an arbitrary URI SAN, signed by a test CA.
		fn make_cert_with_uri(uri: &str) -> CertificateDer<'static> {
			let kp = KeyPair::generate().unwrap();
			let ca_kp = KeyPair::generate().unwrap();

			let mut params = CertificateParams::default();
			params.not_before = SystemTime::now().into();
			params.not_after = (SystemTime::now() + Duration::from_secs(3600)).into();
			params.serial_number = Some(SerialNumber::from_slice(&[1]));
			params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
			params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
			params.subject_alt_names = vec![SanType::URI(uri.try_into().unwrap())];

			let mut ca_params = CertificateParams::default();
			ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
			ca_params.not_before = SystemTime::now().into();
			ca_params.not_after = (SystemTime::now() + Duration::from_secs(3600)).into();
			let issuer = Issuer::from_params(&ca_params, &ca_kp);

			let cert = params.signed_by(&kp, &issuer).unwrap();
			CertificateDer::from(cert.der().to_vec())
		}

		#[test]
		fn spiffe_id_populated_for_generic_id() {
			// A generic (non-Istio) SPIFFE ID: it does not match the rigid ns/sa format, so `identity`
			// stays None, but `spiffe_id` is populated from the URI SAN.
			let cert = make_cert_with_uri("spiffe://example.org/payments");
			let info = super::super::tls_info_from_der(&cert, super::super::PeerIdentityMode::Istio)
				.expect("parse cert");
			assert_eq!(
				info.spiffe_id.as_deref(),
				Some("spiffe://example.org/payments")
			);
			assert!(info.identity.is_none());
		}

		#[test]
		fn spiffe_id_populated_for_istio_id() {
			// An Istio-format SPIFFE ID populates both the generic `spiffe_id` and the parsed Istio
			// `identity`.
			let cert = make_spiffe_cert("td.example");
			let info = super::super::tls_info_from_der(&cert, super::super::PeerIdentityMode::Istio)
				.expect("parse cert");
			assert_eq!(
				info.spiffe_id.as_deref(),
				Some("spiffe://td.example/ns/default/sa/test")
			);
			let id = info.identity.expect("istio identity");
			assert_eq!(id.to_string(), "spiffe://td.example/ns/default/sa/test");
		}

		#[test]
		fn spiffe_mode_skips_istio_parse() {
			// In SPIFFE mode, even an Istio ns/sa-shaped SVID must NOT be interpreted as an Istio
			// identity: `identity` stays None, only `spiffe_id` is populated.
			let cert = make_spiffe_cert("td.example");
			let info = super::super::tls_info_from_der(&cert, super::super::PeerIdentityMode::Spiffe)
				.expect("parse cert");
			assert_eq!(
				info.spiffe_id.as_deref(),
				Some("spiffe://td.example/ns/default/sa/test")
			);
			assert!(info.identity.is_none());
		}

		#[test]
		fn spiffe_mode_generic_id_no_identity() {
			// A generic SPIFFE SVID yields only `spiffe_id`, no Istio identity, and no parse warning.
			let cert = make_cert_with_uri("spiffe://example.org/foo");
			let info = super::super::tls_info_from_der(&cert, super::super::PeerIdentityMode::Spiffe)
				.expect("parse cert");
			assert_eq!(info.spiffe_id.as_deref(), Some("spiffe://example.org/foo"));
			assert!(info.identity.is_none());
		}

		#[test]
		fn istio_mode_substrate_actor_id_no_identity() {
			let cert = make_cert_with_uri("spiffe://substrate-actor.local/atespace/demo/actor/example");
			let info = super::super::tls_info_from_der(&cert, super::super::PeerIdentityMode::Istio)
				.expect("parse cert");
			assert_eq!(
				info.spiffe_id.as_deref(),
				Some("spiffe://substrate-actor.local/atespace/demo/actor/example")
			);
			assert!(info.identity.is_none());
		}

		/// Minimal no-op ClientCertVerifier — only used to satisfy TrustDomainVerifier's
		/// constructor; none of its methods are called by verify_trust_domain.
		#[derive(Debug)]
		struct NopClientVerifier;

		impl ClientCertVerifier for NopClientVerifier {
			fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
				&[]
			}

			fn verify_client_cert(
				&self,
				_end_entity: &CertificateDer<'_>,
				_intermediates: &[CertificateDer<'_>],
				_now: UnixTime,
			) -> Result<ClientCertVerified, rustls::Error> {
				Ok(ClientCertVerified::assertion())
			}

			fn verify_tls12_signature(
				&self,
				_message: &[u8],
				_cert: &CertificateDer<'_>,
				_dss: &DigitallySignedStruct,
			) -> Result<HandshakeSignatureValid, rustls::Error> {
				Ok(HandshakeSignatureValid::assertion())
			}

			fn verify_tls13_signature(
				&self,
				_message: &[u8],
				_cert: &CertificateDer<'_>,
				_dss: &DigitallySignedStruct,
			) -> Result<HandshakeSignatureValid, rustls::Error> {
				Ok(HandshakeSignatureValid::assertion())
			}

			fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
				vec![]
			}
		}

		fn verifier(domains: &[&str]) -> Arc<TrustDomainVerifier> {
			let allowed: Arc<[Strng]> = domains.iter().map(strng::new).collect();
			TrustDomainVerifier::new(Arc::new(NopClientVerifier), allowed)
		}

		#[test]
		fn empty_list_always_passes() {
			let v = verifier(&[]);
			let cert = make_spiffe_cert("any.domain");
			assert!(v.verify_trust_domain(&cert).is_ok());
		}

		#[test]
		fn single_domain_matching_cert_passes() {
			let v = verifier(&["cluster.local"]);
			let cert = make_spiffe_cert("cluster.local");
			assert!(v.verify_trust_domain(&cert).is_ok());
		}

		#[test]
		fn single_domain_mismatched_cert_rejected() {
			let v = verifier(&["cluster.local"]);
			let cert = make_spiffe_cert("other.domain");
			assert!(v.verify_trust_domain(&cert).is_err());
		}

		#[test]
		fn multiple_domains_first_matches() {
			let v = verifier(&["cluster.local", "peer.cluster"]);
			let cert = make_spiffe_cert("cluster.local");
			assert!(v.verify_trust_domain(&cert).is_ok());
		}

		#[test]
		fn multiple_domains_second_matches() {
			let v = verifier(&["cluster.local", "peer.cluster"]);
			let cert = make_spiffe_cert("peer.cluster");
			assert!(v.verify_trust_domain(&cert).is_ok());
		}

		#[test]
		fn multiple_domains_no_match_rejected() {
			let v = verifier(&["cluster.local", "peer.cluster"]);
			let cert = make_spiffe_cert("untrusted.domain");
			assert!(v.verify_trust_domain(&cert).is_err());
		}
	}
}

pub mod identity {
	use std::fmt::Debug;
	use std::sync::Arc;

	use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
	use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
	use rustls::server::ParsedCertificate;
	use rustls::{DigitallySignedStruct, SignatureScheme};
	use tracing::debug;

	use crate::types::discovery::Identity;
	use crate::*;

	#[derive(Debug)]
	pub struct IdentityVerifier {
		pub roots: Arc<rustls::RootCertStore>,
		pub identity: Vec<Identity>,
	}

	impl IdentityVerifier {
		fn verify_full_san(&self, server_cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
			use x509_parser::prelude::*;
			let (_, c) = X509Certificate::from_der(server_cert)
				.map_err(|_e| rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding))?;
			let (id, _) = super::sans(&c, super::PeerIdentityMode::Istio).map_err(|_e| {
				rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)
			})?;
			trace!(
				"verifying server identities {id:?} against {:?}",
				self.identity
			);
			for ident in id.iter() {
				if let Some(_i) = self.identity.iter().find(|id| id == &ident) {
					return Ok(());
				}
			}
			debug!("identity mismatch {id:?} != {:?}", self.identity);
			Err(rustls::Error::InvalidCertificate(
				rustls::CertificateError::Other(rustls::OtherError(Arc::new(super::LocalError::Invalid(
					format!(
						"identity verification error: peer did not present the expected trustdomain ({}), got {}",
						super::display_list(&self.identity),
						super::display_list(&id)
					),
				)))),
			))
		}
	}

	// Rustls doesn't natively validate URI SAN.
	// Build our own verifier, inspired by https://github.com/rustls/rustls/blob/ccb79947a4811412ee7dcddcd0f51ea56bccf101/rustls/src/webpki/server_verifier.rs#L239.
	impl ServerCertVerifier for IdentityVerifier {
		/// Will verify the certificate is valid in the following ways:
		/// - Signed by a  trusted `RootCertStore` CA
		/// - Not Expired
		fn verify_server_cert(
			&self,
			end_entity: &CertificateDer<'_>,
			intermediates: &[CertificateDer<'_>],
			_sn: &ServerName,
			ocsp_response: &[u8],
			now: UnixTime,
		) -> Result<ServerCertVerified, rustls::Error> {
			let cert = ParsedCertificate::try_from(end_entity)?;

			let algs = crate::crypto::tls::signature_verification_algorithms();
			rustls::client::verify_server_cert_signed_by_trust_anchor(
				&cert,
				&self.roots,
				intermediates,
				now,
				algs.all,
			)?;

			if !ocsp_response.is_empty() {
				trace!("Unvalidated OCSP response: {ocsp_response:?}");
			}

			self.verify_full_san(end_entity)?;

			Ok(ServerCertVerified::assertion())
		}

		// Rest use the default implementations

		fn verify_tls12_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			rustls::crypto::verify_tls12_signature(
				message,
				cert,
				dss,
				&crate::crypto::tls::signature_verification_algorithms(),
			)
		}

		fn verify_tls13_signature(
			&self,
			message: &[u8],
			cert: &CertificateDer<'_>,
			dss: &DigitallySignedStruct,
		) -> Result<HandshakeSignatureValid, rustls::Error> {
			rustls::crypto::verify_tls13_signature(
				message,
				cert,
				dss,
				&crate::crypto::tls::signature_verification_algorithms(),
			)
		}

		fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
			crate::crypto::tls::signature_verification_algorithms().supported_schemes()
		}
	}
}

#[apply(schema!)]
#[derive(cel::DynamicType, Default, Eq, PartialEq)]
pub struct TlsInfo {
	/// The (Istio SPIFFE) identity of the downstream connection, if available.
	#[serde(default)]
	pub identity: Option<IstioIdentity>,
	/// The raw SPIFFE ID (first `spiffe://` URI SAN) of the downstream client certificate, if
	/// present. Unlike `identity`, this is populated for any SPIFFE ID, not only the Istio
	/// `spiffe://td/ns/<ns>/sa/<sa>` format.
	#[serde(default)]
	pub spiffe_id: Option<Strng>,
	/// The subject alt names from the downstream certificate, if available.
	#[serde(default)]
	pub subject_alt_names: Vec<Strng>,
	/// The issuer from the downstream certificate, if available.
	#[serde(default)]
	pub issuer: Strng,
	/// The subject from the downstream certificate, if available.
	#[serde(default)]
	pub subject: Strng,
	/// The CN of the subject from the downstream certificate, if available.
	#[serde(default)]
	pub subject_cn: Option<Strng>,
	/// PEM of the downstream client certificate. Present only when the client presented a certificate during the TLS handshake.
	#[serde(default)]
	pub certificate: Option<Strng>,
}

/// The TLS handshake of a downstream connection that agentgateway terminated: what the client
/// offered in its ClientHello, and what the handshake negotiated.
///
/// Versions, cipher suites and key exchange groups are named as the Kubernetes API's frontend TLS
/// policy names them (`minProtocolVersion`, `cipherSuites`, `keyExchangeGroups` in
/// `AgentgatewayPolicy`), so a value read here can be compared with a configured one. The
/// standalone config accepts the same cipher suite and group names; it writes versions as
/// `TLS_V1_3`. A value the policy has no name for takes its rustls name, and one rustls does not
/// know is written as hex, such as `0x1399`.
#[apply(schema!)]
#[derive(cel::DynamicType, Default, Eq, PartialEq)]
pub struct TlsHandshakeInfo {
	/// The server name (SNI) the client sent in its ClientHello, when present.
	/// Unlike `destination.hostname`, which HTTP processing replaces with the normalized HTTP
	/// authority host, this retains the TLS handshake server name for request-phase policies.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sni: Option<Strng>,
	/// The negotiated protocol version: `1.3` or `1.2`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub version: Option<Strng>,
	/// The negotiated cipher suite, such as `TLS13_AES_256_GCM_SHA384` or
	/// `TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cipher_suite: Option<Strng>,
	/// The negotiated key exchange group, such as `X25519_MLKEM768` or `X25519`. Absent when the
	/// handshake ran no key exchange, as when a TLS 1.2 session is resumed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key_exchange_group: Option<Strng>,
	/// The cipher suites the client offered, in the client's order of preference, without GREASE
	/// values, and at most the first 64. A client that offers TLS 1.3 lists at least one TLS 1.3
	/// suite, one whose name starts with `TLS13_`.
	#[serde(default)]
	pub offered_cipher_suites: Vec<Strng>,
	/// The key exchange groups the client offered (its `supported_groups` extension), in the
	/// client's order of preference, without GREASE values, and at most the first 64.
	#[serde(default)]
	pub offered_key_exchange_groups: Vec<Strng>,
}

/// How many offered cipher suites or groups are kept. A ClientHello can list tens of thousands;
/// browsers list fewer than 20.
const MAX_OFFERED: usize = 64;

impl TlsHandshakeInfo {
	/// Records what the client offered, from its ClientHello, before the handshake completes.
	pub fn offered(client_hello: &rustls::server::ClientHello<'_>) -> Self {
		Self {
			sni: client_hello.server_name().map(strng::new),
			offered_cipher_suites: client_hello
				.cipher_suites()
				.iter()
				.map(|cs| u16::from(*cs))
				.filter(|v| !is_grease(*v))
				.take(MAX_OFFERED)
				.map(|v| cipher_suite_name(rustls::CipherSuite::from(v)))
				.collect(),
			offered_key_exchange_groups: client_hello
				.named_groups()
				.unwrap_or_default()
				.iter()
				.map(|g| u16::from(*g))
				.filter(|v| !is_grease(*v))
				.take(MAX_OFFERED)
				.map(|v| group_name(rustls::NamedGroup::from(v)))
				.collect(),
			..Default::default()
		}
	}

	/// Fills in what the handshake negotiated.
	pub fn set_negotiated(&mut self, conn: &rustls::CommonState) {
		self.version = conn.protocol_version().map(|v| match v {
			rustls::ProtocolVersion::TLSv1_3 => strng::literal!("1.3"),
			rustls::ProtocolVersion::TLSv1_2 => strng::literal!("1.2"),
			v => enum_name(v.as_str(), u16::from(v)),
		});
		self.cipher_suite = conn
			.negotiated_cipher_suite()
			.map(|cs| cipher_suite_name(cs.suite()));
		self.key_exchange_group = conn
			.negotiated_key_exchange_group()
			.map(|g| group_name(g.name()));
	}

	/// A short description of the offer, for the log line of a failed handshake.
	pub fn offer_summary(&self) -> String {
		format!(
			"offered cipher suites [{}], key exchange groups [{}]",
			self.offered_cipher_suites.join(" "),
			self.offered_key_exchange_groups.join(" ")
		)
	}
}

/// GREASE values (RFC 8701) are random placeholders a client adds to keep servers tolerant of
/// unknown values; they say nothing about the client.
fn is_grease(v: u16) -> bool {
	v & 0x0f0f == 0x0a0a && v >> 8 == v & 0xff
}

/// rustls's name, which is also the frontend policy's: TLS 1.3 suites start with `TLS13_`
/// (`TLS13_AES_256_GCM_SHA384`, where IANA writes `TLS_AES_256_GCM_SHA384`).
fn cipher_suite_name(cs: rustls::CipherSuite) -> Strng {
	enum_name(cs.as_str(), u16::from(cs))
}

/// The frontend policy's name for a group it can configure, else rustls's name.
fn group_name(g: rustls::NamedGroup) -> Strng {
	match g {
		rustls::NamedGroup::X25519 => strng::literal!("X25519"),
		rustls::NamedGroup::secp256r1 => strng::literal!("P-256"),
		rustls::NamedGroup::secp384r1 => strng::literal!("P-384"),
		rustls::NamedGroup::X25519MLKEM768 => strng::literal!("X25519_MLKEM768"),
		rustls::NamedGroup::MLKEM1024 => strng::literal!("MLKEM1024"),
		g => enum_name(g.as_str(), u16::from(g)),
	}
}

fn enum_name(name: Option<&'static str>, value: u16) -> Strng {
	match name {
		Some(n) => strng::new(n),
		None => strng::format!("0x{value:04x}"),
	}
}

#[apply(schema!)]
#[derive(cel::DynamicType, Eq, PartialEq)]
pub struct IstioIdentity {
	/// The trust domain of the identity.
	trust_domain: Strng,
	/// The namespace of the identity.
	namespace: Strng,
	/// The service account of the identity.
	service_account: Strng,
}

impl IstioIdentity {
	/// Create a new IstioIdentity from SPIFFE URI components.
	pub fn new(trust_domain: Strng, namespace: Strng, service_account: Strng) -> Self {
		Self {
			trust_domain,
			namespace,
			service_account,
		}
	}
}

impl fmt::Display for IstioIdentity {
	fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"spiffe://{}/ns/{}/sa/{}",
			self.trust_domain, self.namespace, self.service_account
		)
	}
}

/// How to interpret the peer certificate's SPIFFE identity when extracting [`TlsInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerIdentityMode {
	/// Parse the peer SVID as an Istio `spiffe://<td>/ns/<ns>/sa/<sa>` identity (populates
	/// `TlsInfo.identity`), in addition to the raw `spiffe_id`.
	Istio,
	/// SPIFFE peer: capture the raw `spiffe_id` only; do not attempt Istio ns/sa parsing. SPIFFE and
	/// Istio are distinct trust systems, so a SPIFFE peer is never interpreted as an Istio identity.
	Spiffe,
}

pub fn identity_from_connection(
	conn: &rustls::CommonState,
	mode: PeerIdentityMode,
) -> Option<TlsInfo> {
	let cert = conn.peer_certificates().and_then(|certs| certs.first())?;
	tls_info_from_der(cert, mode)
}

/// Parse a DER-encoded peer certificate into a [`TlsInfo`].
fn tls_info_from_der(der: &[u8], mode: PeerIdentityMode) -> Option<TlsInfo> {
	use x509_parser::prelude::*;
	let cert = match X509Certificate::from_der(der) {
		Ok((_, a)) => a,
		Err(e) => {
			warn!("invalid certificate: {e}");
			return None;
		},
	};

	let (issuer, subject, subject_cn) = names(&cert);
	let (istio, sans) = sans(&cert, mode).ok()?;
	// The generic SPIFFE ID is the first URI SAN with the spiffe:// scheme. This is independent of
	// the Istio-specific `identity` parse below, which only accepts the ns/sa format.
	let spiffe_id = sans.iter().find(|s| s.starts_with("spiffe://")).cloned();
	let certificate = Some(certificate(cert));
	Some(TlsInfo {
		spiffe_id,
		identity: istio.into_iter().next().map(|i| {
			let Identity::Spiffe {
				trust_domain,
				namespace,
				service_account,
			} = i;
			IstioIdentity {
				trust_domain,
				namespace,
				service_account,
			}
		}),
		subject_alt_names: sans,
		issuer,
		subject,
		subject_cn,
		certificate,
	})
}
fn names(cert: &X509Certificate) -> (Strng, Strng, Option<Strng>) {
	let issuer = cert.issuer().to_string().into();
	let subject = cert.subject().to_string().into();
	let subject_cn = cert
		.subject
		.iter_common_name()
		.find_map(|x| x.as_str().ok())
		.map(strng::new);
	(issuer, subject, subject_cn)
}
fn sans(
	cert: &X509Certificate,
	mode: PeerIdentityMode,
) -> anyhow::Result<(Vec<Identity>, Vec<Strng>)> {
	use x509_parser::prelude::*;
	let names = cert
		.subject_alternative_name()?
		.map(|x| &x.value.general_names);

	if let Some(names) = names {
		// In SPIFFE mode we do not attempt to interpret the peer as an Istio identity, so skip the
		// ns/sa parse entirely.
		let istio = if mode == PeerIdentityMode::Istio {
			names
				.iter()
				.filter_map(|n| {
					let id = match n {
						GeneralName::URI(uri) => Identity::from_str(uri),
						_ => return None,
					};

					id.ok()
				})
				.collect()
		} else {
			Vec::new()
		};
		let generic = names
			.iter()
			.filter_map(|n| match n {
				GeneralName::URI(uri) => Some(strng::new(uri)),
				GeneralName::DNSName(n) => Some(strng::new(n)),
				GeneralName::IPAddress(ip) => match ip.len() {
					4 => {
						let array: [u8; 4] = (*ip).try_into().unwrap();
						Some(strng::new(IpAddr::V4(Ipv4Addr::from(array)).to_string()))
					},
					16 => {
						let array: [u8; 16] = (*ip).try_into().unwrap();
						Some(strng::new(IpAddr::V6(Ipv6Addr::from(array)).to_string()))
					},
					_ => None,
				},
				_ => None,
			})
			.collect();
		return Ok((istio, generic));
	}
	Ok((Vec::default(), Vec::default()))
}
fn certificate(cert: X509Certificate) -> Strng {
	let pem_block = pem::Pem::new("CERTIFICATE", cert.as_raw().to_vec());
	let pem_string = pem::encode(&pem_block);
	Strng::from(pem_string)
}

#[derive(thiserror::Error, Debug)]
enum LocalError {
	#[error("{0}")]
	Invalid(String),
}

fn display_list<T: ToString>(i: &[T]) -> String {
	i.iter()
		.map(|id| id.to_string())
		.collect::<Vec<String>>()
		.join(",")
}

#[cfg(test)]
mod handshake_info_tests {
	use super::*;

	#[test]
	fn grease_values() {
		for v in [0x0a0a, 0x1a1a, 0xfafa] {
			assert!(is_grease(v), "{v:#06x}");
		}
		for v in [0x1302, 0x11ec, 0x001d, 0x0a1a, 0xc030] {
			assert!(!is_grease(v), "{v:#06x}");
		}
	}

	#[test]
	fn names() {
		// The Kubernetes API's frontend policy names (AgentgatewayPolicy), so a value can be
		// compared with a configured one.
		assert_eq!(
			cipher_suite_name(rustls::CipherSuite::TLS13_AES_256_GCM_SHA384),
			"TLS13_AES_256_GCM_SHA384"
		);
		assert_eq!(
			cipher_suite_name(rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384),
			"TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384"
		);
		assert_eq!(
			cipher_suite_name(rustls::CipherSuite::from(0x1399)),
			"0x1399"
		);
		for g in [
			KeyExchangeGroup::X25519,
			KeyExchangeGroup::P256,
			KeyExchangeGroup::P384,
			KeyExchangeGroup::X25519_MLKEM768,
			KeyExchangeGroup::MLKEM1024,
		] {
			let named = match g {
				KeyExchangeGroup::X25519 => rustls::NamedGroup::X25519,
				KeyExchangeGroup::P256 => rustls::NamedGroup::secp256r1,
				KeyExchangeGroup::P384 => rustls::NamedGroup::secp384r1,
				KeyExchangeGroup::X25519_MLKEM768 => rustls::NamedGroup::X25519MLKEM768,
				KeyExchangeGroup::MLKEM1024 => rustls::NamedGroup::MLKEM1024,
			};
			assert_eq!(group_name(named), g.as_str_name());
		}
		assert_eq!(group_name(rustls::NamedGroup::secp521r1), "secp521r1");
		assert_eq!(group_name(rustls::NamedGroup::from(0x1399)), "0x1399");
		// The standalone config takes the same names: TLS13_ is an alias there.
		for (rustls_suite, policy) in [
			(
				rustls::CipherSuite::TLS13_AES_256_GCM_SHA384,
				CipherSuite::TLS_AES_256_GCM_SHA384,
			),
			(
				rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
				CipherSuite::TLS_CHACHA20_POLY1305_SHA256,
			),
			(
				rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
				CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
			),
		] {
			let name = cipher_suite_name(rustls_suite);
			let parsed: CipherSuite =
				serde_json::from_value(serde_json::Value::String(name.to_string())).unwrap();
			assert_eq!(parsed, policy, "{name}");
		}
	}
}
