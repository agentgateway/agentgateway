//! agent_xds defines the translation from XDS protobufs into our internal representation.
//! Error handling in translation is important. Rejecting a configuration can have catastrophic impacts
//! (a port 443 bind rejection could take down an entire site).
//! We take the following approach:
//! * We distinguish between Errors and Warnings. Since XDS doesn't have this concept, we return both of
//!   these as errors in the XDS layer, but a warning applies the resource *and then* errors.
//! * If something is invalid as result of an invalid user configuration (such as a bad CEL expression, bad Regex, etc)
//!   we ought to treat it as a warning.
//!   * When we warn, we should fail in context-specific ways. For example, a Regex route matcher may never match.
//!     An invalid backend may always return a 5xx error. A bad ext_authz config may allow or deny all requests, following
//!     configured `failureMode` semantics.
//! * If something is entirely invalid, such as sending an unknown enum, etc, we currently treat these as errors.
//! * We aim to generally specialize for the native Go agentgateway control plane. What may be impossible
//!   to happen in Agentgateway's controller may be possible with a third-party controller which may
//!   make the error/warning distinction not fully respected.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::Arc;

use ::http::{HeaderName, StatusCode};
use frozen_collections::FzHashSet;
use llm::{AIBackend, AIProvider, NamedAIProvider};

use super::agent::*;
use crate::http::auth::{AwsAuth, BackendAuth, BackendAuthKind, GcpAuth};
use crate::http::buffer::BufferBody;
use crate::http::transformation_cel::{Transformation, TransformerConfig};
use crate::http::{HeaderOrPseudo, Scheme, auth, authorization, health};
use crate::mcp::{FailureMode, McpAuthorization};
use crate::store::RequestPolicy;
use crate::telemetry::log::OrderedStringMap;
use crate::types::discovery::NamespacedHostname;
use crate::types::proto::ProtoError;
use crate::types::proto::agent::backend_policy_spec::ai::request_guard::Kind;
use crate::types::proto::agent::backend_policy_spec::ai::{
	ActionKind, RejectAuditAction, response_guard,
};
use crate::types::proto::agent::backend_policy_spec::backend_http::HttpVersion;
use crate::types::proto::agent::frontend_policy_spec::http::HttpHeaderCase;
use crate::types::proto::agent::mcp_target::Protocol;
use crate::types::proto::agent::traffic_policy_spec::ext_proc::{
	BodySendMode as XdsBodySendMode, HeaderTrailerSendMode as XdsHeaderTrailerSendMode,
};
use crate::types::proto::agent::traffic_policy_spec::host_rewrite::Mode;
use crate::types::{agent, backend, proto};
use crate::*;

#[derive(Debug, Default)]
pub struct Diagnostics {
	warnings: Vec<String>,
}

impl Diagnostics {
	pub fn add_warning(&mut self, warning: impl Into<String>) {
		self.warnings.push(warning.into());
	}

	pub fn is_empty(&self) -> bool {
		self.warnings.is_empty()
	}

	pub fn into_warnings(self) -> Vec<String> {
		self.warnings
	}
}

impl From<XdsBodySendMode> for http::ext_proc::BodySendMode {
	fn from(mode: XdsBodySendMode) -> Self {
		match mode {
			XdsBodySendMode::None => http::ext_proc::BodySendMode::None,
			XdsBodySendMode::Buffered => http::ext_proc::BodySendMode::Buffered,
			XdsBodySendMode::BufferedPartial => http::ext_proc::BodySendMode::BufferedPartial,
			XdsBodySendMode::FullDuplexStreamed => http::ext_proc::BodySendMode::FullDuplexStreamed,
		}
	}
}

impl From<XdsHeaderTrailerSendMode> for http::ext_proc::HeaderSendMode {
	fn from(mode: XdsHeaderTrailerSendMode) -> Self {
		match mode {
			XdsHeaderTrailerSendMode::Unset => http::ext_proc::HeaderSendMode::default(),
			XdsHeaderTrailerSendMode::Send => http::ext_proc::HeaderSendMode::Send,
			XdsHeaderTrailerSendMode::Skip => http::ext_proc::HeaderSendMode::Skip,
		}
	}
}

impl From<XdsHeaderTrailerSendMode> for http::ext_proc::TrailerSendMode {
	fn from(mode: XdsHeaderTrailerSendMode) -> Self {
		match mode {
			XdsHeaderTrailerSendMode::Unset => http::ext_proc::TrailerSendMode::default(),
			XdsHeaderTrailerSendMode::Send => http::ext_proc::TrailerSendMode::Send,
			XdsHeaderTrailerSendMode::Skip => http::ext_proc::TrailerSendMode::Skip,
		}
	}
}

fn provider_preset_from_proto(
	preset: proto::agent::ai_backend::ProviderPreset,
	provider_idx: usize,
) -> Result<llm::custom::ProviderPreset, ProtoError> {
	use proto::agent::ai_backend::ProviderPreset;

	match preset {
		ProviderPreset::Cohere => Ok(llm::custom::ProviderPreset::Cohere),
		ProviderPreset::Ollama => Ok(llm::custom::ProviderPreset::Ollama),
		ProviderPreset::Baseten => Ok(llm::custom::ProviderPreset::Baseten),
		ProviderPreset::Cerebras => Ok(llm::custom::ProviderPreset::Cerebras),
		ProviderPreset::Deepinfra => Ok(llm::custom::ProviderPreset::Deepinfra),
		ProviderPreset::Deepseek => Ok(llm::custom::ProviderPreset::Deepseek),
		ProviderPreset::Groq => Ok(llm::custom::ProviderPreset::Groq),
		ProviderPreset::Huggingface => Ok(llm::custom::ProviderPreset::Huggingface),
		ProviderPreset::Mistral => Ok(llm::custom::ProviderPreset::Mistral),
		ProviderPreset::Openrouter => Ok(llm::custom::ProviderPreset::Openrouter),
		ProviderPreset::Togetherai => Ok(llm::custom::ProviderPreset::Togetherai),
		ProviderPreset::Xai => Ok(llm::custom::ProviderPreset::XAI),
		ProviderPreset::Fireworks => Ok(llm::custom::ProviderPreset::Fireworks),
		ProviderPreset::Meta => Ok(llm::custom::ProviderPreset::Meta),
		ProviderPreset::Perplexity => Ok(llm::custom::ProviderPreset::Perplexity),
		ProviderPreset::Typesafe => Ok(llm::custom::ProviderPreset::Typesafe),
		ProviderPreset::Nebius => Ok(llm::custom::ProviderPreset::Nebius),
		ProviderPreset::Coreweave => Ok(llm::custom::ProviderPreset::Coreweave),
		ProviderPreset::Workersai => Ok(llm::custom::ProviderPreset::Workersai),
		ProviderPreset::Unspecified => Err(ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} requires a provider preset"
		))),
	}
}

fn override_ai_provider_model(provider: &mut AIProvider, model: &str) {
	let model = Some(strng::new(model));
	match provider {
		AIProvider::Anthropic(provider) => provider.model_override = model,
		AIProvider::OpenAI(provider) => provider.model_override = model,
		AIProvider::Copilot(provider) => provider.model_override = model,
		AIProvider::Gemini(provider) => provider.model_override = model,
		AIProvider::Custom(provider) => provider.model_override = model,
		AIProvider::Vertex(provider) => provider.model_override = model,
		AIProvider::Bedrock(provider) => provider.model_override = model,
		AIProvider::Azure(provider) => provider.model_override = model,
		AIProvider::Databricks(provider) => provider.model_override = model,
	}
}

struct ProviderConnection {
	host_override: Option<Target>,
	path_prefix: Option<Strng>,
	use_tls: bool,
}

fn resolve_provider_connection(
	preset: Option<llm::custom::ProviderPreset>,
	base_url: Option<&str>,
	host_override: Option<Target>,
	path_prefix: Option<Strng>,
	has_provider_backend: bool,
	provider_idx: usize,
) -> Result<ProviderConnection, ProtoError> {
	if preset.is_some() && has_provider_backend {
		return Err(ProtoError::Generic(format!(
			"AI backend provider preset at index {provider_idx} cannot set providerBackend"
		)));
	}
	if has_provider_backend
		&& (base_url.is_some() || host_override.is_some() || path_prefix.is_some())
	{
		return Err(ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} cannot combine providerBackend with an endpoint override"
		)));
	}
	if let Some(base_url) = base_url {
		if host_override.is_some() || path_prefix.is_some() {
			return Err(ProtoError::Generic(format!(
				"AI backend provider at index {provider_idx} cannot combine baseUrl with hostOverride or pathPrefix"
			)));
		}
		return provider_connection_from_url(base_url, provider_idx);
	}
	if let Some(host_override) = host_override {
		return Ok(ProviderConnection {
			host_override: Some(host_override),
			path_prefix,
			use_tls: false,
		});
	}
	if let Some(preset) = preset {
		let Some(base_url) = preset.base_url() else {
			return Err(ProtoError::Generic(format!(
				"AI backend provider preset at index {provider_idx} requires baseUrl"
			)));
		};
		return provider_connection_from_url(base_url, provider_idx);
	}
	Ok(ProviderConnection {
		host_override: None,
		path_prefix,
		use_tls: false,
	})
}

fn provider_connection_from_url(
	base_url: &str,
	provider_idx: usize,
) -> Result<ProviderConnection, ProtoError> {
	let url = url::Url::parse(base_url).map_err(|err| {
		ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} has an invalid baseUrl: {err}"
		))
	})?;
	if url.scheme() != "http" && url.scheme() != "https" {
		return Err(ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} baseUrl must use http or https"
		)));
	}
	if !url.username().is_empty()
		|| url.password().is_some()
		|| url.query().is_some()
		|| url.fragment().is_some()
	{
		return Err(ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} baseUrl cannot include user info, query parameters, or a fragment"
		)));
	}
	let host = url.host_str().ok_or_else(|| {
		ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} baseUrl must include a host"
		))
	})?;
	let port = url.port_or_known_default().ok_or_else(|| {
		ProtoError::Generic(format!(
			"AI backend provider at index {provider_idx} baseUrl must include a port"
		))
	})?;
	Ok(ProviderConnection {
		host_override: Some(Target::from((host, port))),
		path_prefix: {
			let path = url.path().trim_end_matches('/');
			Some(strng::new(if path.is_empty() { "/" } else { path }))
		},
		use_tls: url.scheme() == "https",
	})
}

fn permissive_cel_expression(
	diagnostics: &mut Diagnostics,
	context: impl AsRef<str>,
	original_expression: impl Into<String>,
) -> cel::Expression {
	let original_expression = original_expression.into();
	let (expression, err) = cel::Expression::new_permissive(original_expression.clone());
	if let Some(err) = err {
		diagnostics.add_warning(format!(
			"invalid CEL expression for {}: {err}; replacing {original_expression:?} with an expression that always fails",
			context.as_ref(),
		));
	}
	expression
}

pub(crate) fn permissive_cel_expression_arc(
	diagnostics: &mut Diagnostics,
	context: impl AsRef<str>,
	original_expression: impl Into<String>,
) -> Arc<cel::Expression> {
	Arc::new(permissive_cel_expression(
		diagnostics,
		context,
		original_expression,
	))
}

fn regex_or_warn_invalid(
	diagnostics: &mut Diagnostics,
	context: impl AsRef<str>,
	pattern: &str,
) -> Result<regex::Regex, regex::Error> {
	regex::Regex::new(pattern).inspect_err(|err| {
		diagnostics.add_warning(format!(
			"invalid regex for {}: {err}; replacing {pattern:?} with a matcher that never matches",
			context.as_ref(),
		));
	})
}

fn convert_tls_cipher_suites(
	raw_suites: &[i32],
	diagnostics: &mut Diagnostics,
) -> Option<Vec<crate::transport::tls::CipherSuite>> {
	if raw_suites.is_empty() {
		return None;
	}

	let mut out = Vec::with_capacity(raw_suites.len());
	for &raw in raw_suites {
		if raw == 0 {
			// CIPHER_SUITE_UNSPECIFIED
			continue;
		}
		match proto::agent::tls_config::CipherSuite::try_from(raw) {
			Ok(suite) => match crate::transport::tls::CipherSuite::try_from(suite) {
				Ok(suite) => out.push(suite),
				Err(e) => {
					diagnostics.add_warning(format!("unknown/unsupported TLS cipher suite {raw}: {e}"));
				},
			},
			Err(e) => {
				diagnostics.add_warning(format!("unknown TLS cipher suite enum value {raw}: {e}"));
			},
		}
	}
	if out.is_empty() { None } else { Some(out) }
}

fn convert_tls_key_exchange_groups(
	raw_groups: &[i32],
	diagnostics: &mut Diagnostics,
) -> Option<Vec<crate::transport::tls::KeyExchangeGroup>> {
	if raw_groups.is_empty() {
		return None;
	}

	let mut out = Vec::with_capacity(raw_groups.len());
	for &raw in raw_groups {
		if raw == 0 {
			// KEY_EXCHANGE_GROUP_UNSPECIFIED
			continue;
		}
		match proto::agent::tls_config::KeyExchangeGroup::try_from(raw) {
			Ok(group) => match crate::transport::tls::KeyExchangeGroup::try_from(group) {
				Ok(group) => out.push(group),
				Err(e) => {
					diagnostics.add_warning(format!(
						"unknown/unsupported TLS key exchange group {raw}: {e}"
					));
				},
			},
			Err(e) => {
				diagnostics.add_warning(format!(
					"unknown TLS key exchange group enum value {raw}: {e}"
				));
			},
		}
	}
	if out.is_empty() { None } else { Some(out) }
}

impl TryFrom<proto::agent::tls_config::CipherSuite> for crate::transport::tls::CipherSuite {
	type Error = anyhow::Error;

	fn try_from(value: proto::agent::tls_config::CipherSuite) -> Result<Self, Self::Error> {
		use crate::transport::tls::CipherSuite as Cs;
		match value {
			proto::agent::tls_config::CipherSuite::Unspecified => Err(anyhow::anyhow!(
				"unsupported cipher suite: CIPHER_SUITE_UNSPECIFIED"
			)),
			proto::agent::tls_config::CipherSuite::TlsAes256GcmSha384 => Ok(Cs::TLS_AES_256_GCM_SHA384),
			proto::agent::tls_config::CipherSuite::TlsAes128GcmSha256 => Ok(Cs::TLS_AES_128_GCM_SHA256),
			proto::agent::tls_config::CipherSuite::TlsChacha20Poly1305Sha256 => {
				Ok(Cs::TLS_CHACHA20_POLY1305_SHA256)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheEcdsaWithAes256GcmSha384 => {
				Ok(Cs::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheEcdsaWithAes128GcmSha256 => {
				Ok(Cs::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheEcdsaWithChacha20Poly1305Sha256 => {
				Ok(Cs::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheRsaWithAes256GcmSha384 => {
				Ok(Cs::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheRsaWithAes128GcmSha256 => {
				Ok(Cs::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256)
			},
			proto::agent::tls_config::CipherSuite::TlsEcdheRsaWithChacha20Poly1305Sha256 => {
				Ok(Cs::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256)
			},
		}
	}
}

impl TryFrom<proto::agent::tls_config::KeyExchangeGroup>
	for crate::transport::tls::KeyExchangeGroup
{
	type Error = anyhow::Error;

	fn try_from(value: proto::agent::tls_config::KeyExchangeGroup) -> Result<Self, Self::Error> {
		use crate::transport::tls::KeyExchangeGroup as Kx;
		match value {
			proto::agent::tls_config::KeyExchangeGroup::Unspecified => Err(anyhow::anyhow!(
				"unsupported key exchange group: KEY_EXCHANGE_GROUP_UNSPECIFIED"
			)),
			proto::agent::tls_config::KeyExchangeGroup::X25519 => Ok(Kx::X25519),
			proto::agent::tls_config::KeyExchangeGroup::P256 => Ok(Kx::P256),
			proto::agent::tls_config::KeyExchangeGroup::P384 => Ok(Kx::P384),
			proto::agent::tls_config::KeyExchangeGroup::X25519Mlkem768 => Ok(Kx::X25519_MLKEM768),
			proto::agent::tls_config::KeyExchangeGroup::Mlkem1024 => Ok(Kx::MLKEM1024),
		}
	}
}

fn server_tls_config_from_proto(
	value: &proto::agent::TlsConfig,
	diagnostics: &mut Diagnostics,
	dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
) -> ServerTLSConfig {
	// Defaults set here. These can be overridden by Frontend policy
	// TODO: this default only makes sense for HTTPS, distinguish from TLS
	let default_alpns = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

	// These are optional, so treat unknown/unsupported values as "unset".
	// rustls in this repo only supports TLS1.2/1.3.
	let map_tls_version = |raw: Option<i32>| {
		raw.and_then(
			|raw| match proto::agent::tls_config::TlsVersion::try_from(raw).ok() {
				Some(proto::agent::tls_config::TlsVersion::TlsV12) => Some(TLSVersion::TLS_V1_2),
				Some(proto::agent::tls_config::TlsVersion::TlsV13) => Some(TLSVersion::TLS_V1_3),
				_ => None,
			},
		)
	};
	let min_version = map_tls_version(value.min_version);
	let max_version = map_tls_version(value.max_version);
	let cipher_suites = convert_tls_cipher_suites(&value.cipher_suites, diagnostics);
	let key_exchange_groups =
		convert_tls_key_exchange_groups(&value.key_exchange_groups, diagnostics);

	let mtls_mode = proto::agent::tls_config::MtlsMode::try_from(value.mtls_mode).unwrap_or_default();
	let certificate_source =
		proto::agent::tls_config::CertificateSource::try_from(value.certificate_source)
			.unwrap_or_default();

	if certificate_source == proto::agent::tls_config::CertificateSource::IstioWorkload {
		let require_client_cert = match mtls_mode {
			proto::agent::tls_config::MtlsMode::Strict => true,
			proto::agent::tls_config::MtlsMode::Disable => false,
			proto::agent::tls_config::MtlsMode::AllowInsecureFallback => {
				diagnostics.add_warning(
					"ALLOW_INSECURE_FALLBACK is not supported with ISTIO_WORKLOAD certificates; disabling mTLS",
				);
				false
			},
		};
		return ServerTLSConfig::istio_workload(require_client_cert, default_alpns);
	}

	if certificate_source == proto::agent::tls_config::CertificateSource::Spiffe {
		// SPIFFE always requires client SVIDs (mutual TLS); mtls_mode does not apply.
		if mtls_mode != proto::agent::tls_config::MtlsMode::Strict {
			diagnostics.add_warning(
				"mtls_mode is ignored for SPIFFE certificates; client SVIDs are always required"
					.to_string(),
			);
		}
		return ServerTLSConfig::spiffe(default_alpns, value.spiffe_additional_trust_domains.clone());
	}

	if certificate_source == proto::agent::tls_config::CertificateSource::DynamicCa {
		if value.root.is_some() {
			diagnostics.add_warning("mTLS is not supported with DYNAMIC_CA certificates");
		}
		return match super::dynamic_ca_cert::build_dynamic_ca_tls_config_with_profile(
			value.cert.clone(),
			value.private_key.clone(),
			default_alpns,
			min_version,
			max_version,
			cipher_suites,
			key_exchange_groups,
			dynamic_ca_cert_cache,
		) {
			Ok(sc) => sc,
			Err(e) => {
				diagnostics.add_warning(format!("dynamic CA TLS CA is invalid: {e}"));
				ServerTLSConfig::new_invalid()
			},
		};
	}

	match ServerTLSConfig::from_pem_with_profile(
		value.cert.clone(),
		value.private_key.clone(),
		value.root.clone(),
		default_alpns,
		min_version,
		max_version,
		cipher_suites,
		key_exchange_groups,
		mtls_mode == proto::agent::tls_config::MtlsMode::AllowInsecureFallback,
	) {
		Ok(sc) => sc,
		Err(e) => {
			diagnostics.add_warning(format!("TLS certificate is invalid: {e}"));
			ServerTLSConfig::new_invalid()
		},
	}
}

fn route_backend_reference_from_proto(
	s: &proto::agent::RouteBackend,
	diagnostics: &mut Diagnostics,
) -> Result<RouteBackendReference, ProtoError> {
	let inline_policies = s
		.backend_policies
		.iter()
		.map(|spec| backend_policy_from_proto(spec, diagnostics))
		.collect::<Result<Vec<_>, _>>()?;
	let target = if let Some(rgk) = s.route_group_key.as_ref() {
		RouteBackendTarget::RouteGroup(strng::new(rgk))
	} else {
		let backend = resolve_reference(s.backend.as_ref());
		backend.into()
	};
	Ok(RouteBackendReference {
		weight: s.weight as usize,
		target,
		inline_policies,
	})
}

fn mcp_authorization_from_proto(
	rbac: &proto::agent::backend_policy_spec::McpAuthorization,
	diagnostics: &mut Diagnostics,
) -> McpAuthorization {
	let mut allow_exprs = Vec::new();
	// We do NOT want to NACK invalid CEL expressions. Instead, we ensure they always evaluate to errors.
	for allow_rule in &rbac.allow {
		allow_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"backend.mcpAuthorization.allow",
			allow_rule,
		));
	}

	let mut deny_exprs = Vec::new();
	for deny_rule in &rbac.deny {
		deny_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"backend.mcpAuthorization.deny",
			deny_rule,
		));
	}

	let mut require_exprs = Vec::new();
	for require_rule in &rbac.require {
		require_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"backend.mcpAuthorization.require",
			require_rule,
		));
	}

	let policy_set = authorization::PolicySet::new(allow_exprs, deny_exprs, require_exprs);
	McpAuthorization::new(authorization::RuleSet::new(policy_set))
}

fn mcp_authentication_from_proto(
	m: &proto::agent::backend_policy_spec::McpAuthentication,
	diagnostics: &mut Diagnostics,
) -> Result<McpAuthentication, ProtoError> {
	if m.jwks_inline.is_empty() {
		return Err(ProtoError::Generic(
			"MCP Authentication requires jwks_inline to be set.".to_string(),
		));
	}

	let audiences = (!m.audiences.is_empty()).then(|| m.audiences.clone());
	let jwt_validation_options = m
		.jwt_validation_options
		.as_ref()
		.map(|vo| http::jwt::JWTValidationOptions {
			required_claims: vo.required_claims.iter().cloned().collect(),
		})
		.unwrap_or_default();
	let jwt_provider = jwt_provider_from_inline_jwks_or_warn(
		diagnostics,
		"MCP Authentication",
		&m.jwks_inline,
		m.issuer.clone(),
		audiences,
		jwt_validation_options,
	);

	let mode = match proto::agent::backend_policy_spec::mcp_authentication::Mode::try_from(m.mode)
		.map_err(|_| ProtoError::EnumParse("invalid JWT mode".to_string()))?
	{
		proto::agent::backend_policy_spec::mcp_authentication::Mode::Optional => {
			McpAuthenticationMode::Optional
		},
		proto::agent::backend_policy_spec::mcp_authentication::Mode::Strict => {
			McpAuthenticationMode::Strict
		},
		proto::agent::backend_policy_spec::mcp_authentication::Mode::Permissive => {
			McpAuthenticationMode::Permissive
		},
	};

	let jwt_validator = http::jwt::Jwt::from_providers(
		jwt_provider.into_iter().collect(),
		mode.into(),
		http::auth::AuthorizationLocation::bearer_header(),
		false,
	);
	Ok(build_mcp_authentication(
		m.issuer.clone(),
		m.audiences.clone(),
		m.provider,
		convert_mcp_resource_metadata(m.resource_metadata.as_ref().map(|rm| rm.extra.iter())),
		std::sync::Arc::new(jwt_validator),
		mode,
		m.client_id.clone(),
		m.client_secret.clone().map(Into::into),
	))
}

fn jwt_provider_from_inline_jwks_or_warn(
	diagnostics: &mut Diagnostics,
	context: impl AsRef<str>,
	jwks_json: &str,
	issuer: String,
	audiences: Option<Vec<String>>,
	jwt_validation_options: http::jwt::JWTValidationOptions,
) -> Option<http::jwt::Provider> {
	let context = context.as_ref();
	let jwk_set = match serde_json::from_str::<jsonwebtoken::jwk::JwkSet>(jwks_json) {
		Ok(jwk_set) => jwk_set,
		Err(err) => {
			diagnostics.add_warning(format!("failed to parse JWKS for {context}: {err}"));
			return None;
		},
	};

	match http::jwt::Provider::from_jwks(jwk_set, issuer, audiences, jwt_validation_options) {
		Ok(provider) => Some(provider),
		Err(err) => {
			diagnostics.add_warning(format!(
				"failed to create JWT provider for {context}: {err}"
			));
			None
		},
	}
}

fn convert_mcp_provider(provider: i32) -> Option<McpIDP> {
	use proto::agent::backend_policy_spec::mcp_authentication::McpIdp;
	match provider {
		x if x == McpIdp::Unspecified as i32 => None,
		x if x == McpIdp::Auth0 as i32 => Some(McpIDP::Auth0 {}),
		x if x == McpIdp::Keycloak as i32 => Some(McpIDP::Keycloak {}),
		x if x == McpIdp::Okta as i32 => Some(McpIDP::Okta {}),
		x if x == McpIdp::Descope as i32 => Some(McpIDP::Descope {}),
		x if x == McpIdp::Authentik as i32 => Some(McpIDP::Authentik {}),
		x if x == McpIdp::Entra as i32 => Some(McpIDP::Entra {}),
		_ => None,
	}
}

fn convert_mcp_resource_metadata<'a, I, V>(entries: Option<I>) -> ResourceMetadata
where
	I: IntoIterator<Item = (&'a String, &'a V)>,
	V: serde::Serialize + 'a,
{
	let extra = entries
		.map(|entries| {
			entries
				.into_iter()
				.map(|(key, value)| {
					let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
					(key.clone(), value)
				})
				.collect()
		})
		.unwrap_or_default();
	ResourceMetadata { extra }
}

#[allow(clippy::too_many_arguments)]
fn build_mcp_authentication(
	issuer: String,
	audiences: Vec<String>,
	provider: i32,
	resource_metadata: ResourceMetadata,
	jwt_validator: Arc<http::jwt::Jwt>,
	mode: McpAuthenticationMode,
	client_id: Option<String>,
	client_secret: Option<secrecy::SecretString>,
) -> McpAuthentication {
	McpAuthentication {
		issuer,
		audiences,
		provider: convert_mcp_provider(provider),
		resource_metadata,
		jwt_validator,
		mode,
		client_id,
		client_secret,
	}
}

fn convert_route_type(proto_rt: i32, diagnostics: &mut Diagnostics) -> llm::RouteType {
	use proto::agent::backend_policy_spec::ai::RouteType as ProtoRT;

	match ProtoRT::try_from(proto_rt) {
		Ok(ProtoRT::Completions) | Ok(ProtoRT::Unspecified) => llm::RouteType::Completions,
		Ok(ProtoRT::Messages) => llm::RouteType::Messages,
		Ok(ProtoRT::Models) => llm::RouteType::Models,
		Ok(ProtoRT::Passthrough) => llm::RouteType::Passthrough,
		Ok(ProtoRT::Detect) => llm::RouteType::Detect,
		Ok(ProtoRT::Responses) => llm::RouteType::Responses,
		Ok(ProtoRT::AnthropicTokenCount) => llm::RouteType::AnthropicTokenCount,
		Ok(ProtoRT::Embeddings) => llm::RouteType::Embeddings,
		Ok(ProtoRT::Realtime) => llm::RouteType::Realtime,
		Ok(ProtoRT::Rerank) => llm::RouteType::Rerank,
		Ok(ProtoRT::Decisions) => llm::RouteType::Decisions,
		Ok(ProtoRT::SystemOne) => llm::RouteType::SystemOne,
		Ok(ProtoRT::GenerateContent) => llm::RouteType::GenerateContent,
		Ok(ProtoRT::GeminiCountTokens) => llm::RouteType::GeminiCountTokens,
		Err(_) => {
			diagnostics.add_warning(format!(
				"unknown proto RouteType value {}, defaulting to Completions",
				proto_rt
			));
			llm::RouteType::Completions
		},
	}
}

fn convert_mcp_guardrails(
	em: &proto::agent::backend_policy_spec::McpGuardrails,
	diagnostics: &mut Diagnostics,
) -> Result<crate::mcp::guardrails::McpGuardrails, ProtoError> {
	use proto::agent::backend_policy_spec::mcp_guardrails::expression::Action as ProtoExpressionAction;
	use proto::agent::backend_policy_spec::mcp_guardrails::processor::Kind as ProtoProcessorKind;
	use proto::agent::backend_policy_spec::mcp_guardrails::{
		Expression as ProtoExpression, FailureMode as ProtoFailureMode, Phase as ProtoPhase,
		Remote as ProtoRemote,
	};

	fn convert_methods(
		methods: &std::collections::HashMap<String, i32>,
		diagnostics: &mut Diagnostics,
	) -> std::collections::HashMap<String, crate::mcp::guardrails::Phase> {
		methods
			.iter()
			.map(|(k, v)| {
				let phase = match ProtoPhase::try_from(*v) {
					Ok(ProtoPhase::Off) => crate::mcp::guardrails::Phase::Off,
					Ok(ProtoPhase::Request) => crate::mcp::guardrails::Phase::Request,
					Ok(ProtoPhase::Response) => crate::mcp::guardrails::Phase::Response,
					Ok(ProtoPhase::Full) => crate::mcp::guardrails::Phase::Full,
					Err(_) => {
						diagnostics.add_warning(format!(
							"mcpGuardrails method {k}: unknown phase value {v}; disabling (Off)"
						));
						crate::mcp::guardrails::Phase::Off
					},
				};
				(k.clone(), phase)
			})
			.collect()
	}

	fn convert_remote(
		r: &ProtoRemote,
		diagnostics: &mut Diagnostics,
	) -> Result<crate::mcp::guardrails::Remote, ProtoError> {
		let failure_mode = match ProtoFailureMode::try_from(r.failure_mode).ok() {
			Some(ProtoFailureMode::Allow) => crate::mcp::guardrails::FailureMode::FailOpen,
			_ => crate::mcp::guardrails::FailureMode::FailClosed,
		};
		let target = Arc::new(resolve_simple_reference(r.target.as_ref()));
		let policies = backend_policies_from_proto(&r.inline_policies, diagnostics)?;
		let metadata = r
			.metadata
			.iter()
			.map(|(k, v)| {
				let ve = permissive_cel_expression_arc(
					diagnostics,
					format!("backend.mcpGuardrails.remote.metadata.{k}"),
					v,
				);
				Ok::<_, ProtoError>((k.to_owned(), ve))
			})
			.collect::<Result<HashMap<_, _>, _>>()?;
		let request_headers = crate::mcp::guardrails::HeaderFilter {
			allowed: parse_header_names(
				diagnostics,
				"backend.mcpGuardrails.remote.allowedRequestHeaders",
				&r.allowed_request_headers,
			),
			disallowed: parse_header_names(
				diagnostics,
				"backend.mcpGuardrails.remote.disallowedRequestHeaders",
				&r.disallowed_request_headers,
			),
		};
		Ok(crate::mcp::guardrails::Remote {
			target: SimpleBackendReferenceWithPolicies { target, policies },
			failure_mode,
			metadata,
			request_headers,
		})
	}

	fn convert_expression(
		e: &ProtoExpression,
		diagnostics: &mut Diagnostics,
	) -> Option<crate::mcp::guardrails::ExpressionProcessor> {
		let action = match e.action.as_ref() {
			Some(ProtoExpressionAction::Reject(m)) => {
				crate::mcp::guardrails::ExpressionAction::Reject(m.clone())
			},
			Some(ProtoExpressionAction::Transform(t)) => {
				crate::mcp::guardrails::ExpressionAction::Transform(permissive_cel_expression_arc(
					diagnostics,
					"backend.mcpGuardrails.expression.transform",
					t,
				))
			},
			None => {
				diagnostics.add_warning("mcpGuardrails expression processor has no action set; ignoring");
				return None;
			},
		};
		let condition = e.condition.as_ref().map(|c| {
			permissive_cel_expression_arc(diagnostics, "backend.mcpGuardrails.expression.condition", c)
		});
		Some(crate::mcp::guardrails::ExpressionProcessor { condition, action })
	}

	let mut processors = Vec::with_capacity(em.processors.len());
	for processor in &em.processors {
		let kind = match processor.kind.as_ref() {
			Some(ProtoProcessorKind::Remote(r)) => {
				crate::mcp::guardrails::ProcessorKind::Remote(convert_remote(r, diagnostics)?)
			},
			Some(ProtoProcessorKind::Expression(e)) => match convert_expression(e, diagnostics) {
				Some(e) => crate::mcp::guardrails::ProcessorKind::Expression(e),
				None => continue,
			},
			None => {
				diagnostics.add_warning("mcpGuardrails processor has no kind set; ignoring");
				continue;
			},
		};
		let methods = convert_methods(&processor.methods, diagnostics);
		if methods.is_empty() {
			diagnostics
				.add_warning("mcpGuardrails processor configured with no methods; it will never run");
		}
		processors.push(crate::mcp::guardrails::Processor { methods, kind });
	}

	let ext = crate::mcp::guardrails::McpGuardrails { processors };
	for w in ext.load_warnings() {
		diagnostics.add_warning(w);
	}
	Ok(ext)
}

// Parse configured header names, dropping (with a warning) any that aren't valid
// HTTP header names rather than failing the whole config.
fn parse_header_names(
	diagnostics: &mut Diagnostics,
	field: &str,
	names: &[String],
) -> Vec<HeaderOrPseudo> {
	names
		.iter()
		.filter_map(|n| match HeaderOrPseudo::try_from(n.as_str()) {
			Ok(h) => Some(h),
			Err(_) => {
				diagnostics.add_warning(format!("{field}: invalid header name {n:?}; ignoring"));
				None
			},
		})
		.collect()
}

fn convert_provider_format(
	proto_format: i32,
	provider_idx: usize,
) -> Result<llm::custom::ProviderFormat, ProtoError> {
	use proto::agent::ai_backend::ProviderFormat as ProtoFormat;

	match ProtoFormat::try_from(proto_format) {
		Ok(ProtoFormat::Unspecified) => Err(ProtoError::Generic(format!(
			"AI backend custom provider at index {provider_idx} has unspecified format"
		))),
		Ok(ProtoFormat::Completions) => Ok(llm::custom::ProviderFormat::Completions),
		Ok(ProtoFormat::Messages) => Ok(llm::custom::ProviderFormat::Messages),
		Ok(ProtoFormat::Responses) => Ok(llm::custom::ProviderFormat::Responses),
		Ok(ProtoFormat::Embeddings) => Ok(llm::custom::ProviderFormat::Embeddings),
		Ok(ProtoFormat::AnthropicTokenCount) => Ok(llm::custom::ProviderFormat::AnthropicTokenCount),
		Ok(ProtoFormat::Realtime) => Ok(llm::custom::ProviderFormat::Realtime),
		Ok(ProtoFormat::Rerank) => Ok(llm::custom::ProviderFormat::Rerank),
		Ok(ProtoFormat::Decisions) => Ok(llm::custom::ProviderFormat::Decisions),
		Ok(ProtoFormat::SystemOne) => Ok(llm::custom::ProviderFormat::SystemOne),
		Ok(ProtoFormat::Transcription) => Ok(llm::custom::ProviderFormat::Transcription),
		Ok(ProtoFormat::Speech) => Ok(llm::custom::ProviderFormat::Speech),
		Ok(ProtoFormat::AudioTranslation) => Ok(llm::custom::ProviderFormat::AudioTranslation),
		Ok(ProtoFormat::ImageGeneration) => Ok(llm::custom::ProviderFormat::ImageGeneration),
		Ok(ProtoFormat::ImageEdit) => Ok(llm::custom::ProviderFormat::ImageEdit),
		Ok(ProtoFormat::ImageVariation) => Ok(llm::custom::ProviderFormat::ImageVariation),
		Ok(ProtoFormat::Ocr) => Ok(llm::custom::ProviderFormat::Ocr),
		Err(_) => Err(ProtoError::Generic(format!(
			"AI backend custom provider at index {provider_idx} has unknown supported format value {proto_format}"
		))),
	}
}

fn convert_provider_format_config(
	proto_format: &proto::agent::ai_backend::ProviderFormatConfig,
	provider_idx: usize,
) -> Result<llm::custom::ProviderFormatConfig, ProtoError> {
	Ok(llm::custom::ProviderFormatConfig {
		format: convert_provider_format(proto_format.format, provider_idx)?,
		path: proto_format.path.as_ref().map(strng::new),
	})
}

fn convert_content_scopes(
	scopes: &[i32],
	default: fn() -> Vec<llm::ContentScope>,
) -> Result<Vec<llm::ContentScope>, ProtoError> {
	use proto::agent::backend_policy_spec::ai::ContentScope as ProtoScope;

	if scopes.is_empty() {
		return Ok(default());
	}
	scopes
		.iter()
		.map(|s| match ProtoScope::try_from(*s) {
			Ok(ProtoScope::SystemPrompt) => Ok(llm::ContentScope::SystemPrompt),
			Ok(ProtoScope::Messages) => Ok(llm::ContentScope::Messages),
			Ok(ProtoScope::ToolOutput) => Ok(llm::ContentScope::ToolOutput),
			Ok(ProtoScope::ToolInput) => Ok(llm::ContentScope::ToolInput),
			Ok(ProtoScope::Unspecified) | Err(_) => Err(ProtoError::Generic(format!(
				"unknown prompt guard content scope value {s}"
			))),
		})
		.collect()
}

fn header_modifier_from_proto(
	headers: &proto::agent::HeaderModifier,
) -> http::filters::HeaderModifier {
	let mut modifier = http::filters::HeaderModifier::default();
	let mut convert = || -> Result<(), ProtoError> {
		for h in &headers.add {
			modifier
				.add
				.push((h.name.as_str().try_into()?, h.value.as_str().try_into()?));
		}
		for h in &headers.set {
			modifier
				.set
				.push((h.name.as_str().try_into()?, h.value.as_str().try_into()?));
		}
		for h in &headers.remove {
			modifier.remove.push(h.as_str().try_into()?);
		}
		Ok(())
	};
	if let Err(e) = convert() {
		modifier.invalid = Some(strng::new(e.to_string()));
	}
	modifier
}

fn request_redirect_from_proto(
	rr: &proto::agent::RequestRedirect,
) -> Result<http::filters::RequestRedirect, ProtoError> {
	let port = default_as_none(rr.port)
		.map(|p| {
			u16::try_from(p)
				.ok()
				.and_then(NonZeroU16::new)
				.ok_or_else(|| ProtoError::Generic(format!("invalid redirect port {p}")))
		})
		.transpose()?;
	Ok(http::filters::RequestRedirect {
		scheme: default_as_none(rr.scheme.as_str())
			.map(Scheme::try_from)
			.transpose()?,
		authority: match (default_as_none(rr.host.as_str()), port) {
			(Some(h), Some(p)) => Some(HostRedirect::Full(format!("{h}:{p}").try_into()?)),
			(_, Some(p)) => Some(HostRedirect::Port(p)),
			(Some(h), _) => Some(HostRedirect::Host(h.try_into()?)),
			(None, None) => None,
		},
		path: match &rr.path {
			Some(proto::agent::request_redirect::Path::Full(f)) => {
				Some(PathRedirect::Full(strng::new(f)))
			},
			Some(proto::agent::request_redirect::Path::Prefix(f)) => {
				Some(PathRedirect::Prefix(strng::new(f)))
			},
			None => None,
		},
		status: default_as_none(rr.status)
			.map(|i| StatusCode::from_u16(i as u16))
			.transpose()?,
	})
}

fn request_mirrors_from_proto(
	m: &proto::agent::RequestMirrors,
) -> Vec<http::filters::RequestMirror> {
	m.mirrors
		.iter()
		.map(|m| http::filters::RequestMirror {
			backend: resolve_simple_reference(m.backend.as_ref()),
			percentage: m.percentage / 100.0,
		})
		.collect()
}

fn convert_rejection_body(
	rejection: &proto::agent::backend_policy_spec::ai::RequestRejection,
	diagnostics: &mut Diagnostics,
) -> (Bytes, Option<Arc<cel::Expression>>) {
	let body = Bytes::from(rejection.body.clone());
	if rejection.body_expression.is_empty() {
		return (body, None);
	}
	let expression = permissive_cel_expression(
		diagnostics,
		"guardrail rejection body",
		rejection.body_expression.clone(),
	)
	.without_response_attributes();
	let body = if body.is_empty() {
		llm::policy::RequestRejection::default().body
	} else {
		body
	};
	(body, Some(Arc::new(expression)))
}

fn convert_backend_ai_policy(
	ai: &proto::agent::backend_policy_spec::Ai,
	diagnostics: &mut Diagnostics,
) -> Result<llm::Policy, ProtoError> {
	let prompt_guard: Option<Result<_, ProtoError>> = ai.prompt_guard.as_ref().map(|pg| {
		let request = pg
			.request
			.iter()
			.map(|reqp| {
				let rejection = if let Some(resp) = &reqp.rejection {
					let (body, body_expression) = convert_rejection_body(resp, diagnostics);
					let status = u16::try_from(resp.status)
						.ok()
						.and_then(|c| StatusCode::from_u16(c).ok())
						.unwrap_or(StatusCode::FORBIDDEN);
					llm::policy::RequestRejection {
						body,
						body_expression,
						status,
						headers: resp.headers.as_ref().map(header_modifier_from_proto),
					}
				} else {
					//  use default response, since the response field is not optional on RequestGuard
					llm::policy::RequestRejection::default()
				};

				let kind = match reqp
					.kind
					.as_ref()
					.ok_or_else(|| ProtoError::EnumParse("unknown kind".to_string()))?
				{
					Kind::Regex(rr) => {
						llm::policy::RequestGuardKind::Regex(convert_regex_rules(rr, diagnostics))
					},
					Kind::Webhook(wh) => {
						llm::policy::RequestGuardKind::Webhook(convert_webhook(wh, diagnostics, false)?)
					},
					Kind::OpenaiModeration(m) => {
						let pols =
							retryable_backend_policies_from_proto(&m.inline_policies, diagnostics, false)?;
						let md = llm::policy::Moderation {
							model: m.model.as_deref().map(strng::new),
							action: convert_reject_audit(m.action),
							failure_mode: convert_guardrail_failure_mode(m.failure_mode),
							policies: pols,
						};
						llm::policy::RequestGuardKind::OpenAIModeration(md)
					},
					Kind::GoogleModelArmor(gma) => {
						let pols =
							retryable_backend_policies_from_proto(&gma.inline_policies, diagnostics, false)?;
						llm::policy::RequestGuardKind::GoogleModelArmor(llm::policy::GoogleModelArmor {
							template_id: strng::new(&gma.template_id),
							project_id: strng::new(&gma.project_id),
							location: gma.location.as_ref().map(strng::new),
							action: convert_reject_audit(gma.action),
							failure_mode: convert_guardrail_failure_mode(gma.failure_mode),
							policies: pols,
						})
					},
					Kind::BedrockGuardrails(bg) => {
						let pols =
							retryable_backend_policies_from_proto(&bg.inline_policies, diagnostics, false)?;
						llm::policy::RequestGuardKind::BedrockGuardrails(llm::policy::BedrockGuardrails {
							guardrail_identifier: strng::new(&bg.identifier),
							guardrail_version: strng::new(&bg.version),
							region: strng::new(&bg.region),
							action: convert_reject_audit(bg.action),
							failure_mode: convert_guardrail_failure_mode(bg.failure_mode),
							policies: pols,
						})
					},
					Kind::AzureContentSafety(acs) => {
						let pols =
							retryable_backend_policies_from_proto(&acs.inline_policies, diagnostics, false)?;
						llm::policy::RequestGuardKind::AzureContentSafety(convert_azure_content_safety(
							acs, pols,
						))
					},
				};
				Ok(llm::policy::RequestGuard {
					rejection,
					scope: convert_content_scopes(&reqp.scope, llm::policy::default_content_scope)?,
					kind,
				})
			})
			.collect::<Result<Vec<_>, ProtoError>>()?;

		let response = pg.response.iter().flat_map(|reqp| {
			let rejection = if let Some(resp) = &reqp.rejection {
				let (body, body_expression) = convert_rejection_body(resp, diagnostics);
				let status = u16::try_from(resp.status)
					.ok()
					.and_then(|c| StatusCode::from_u16(c).ok())
					.unwrap_or(StatusCode::FORBIDDEN);
				llm::policy::RequestRejection {
					body,
					body_expression,
					status,
					headers: resp.headers.as_ref().map(header_modifier_from_proto),
				}
			} else {
				//  use default response, since the response field is not optional on RequestGuard
				llm::policy::RequestRejection::default()
			};

			let kind = match reqp.kind.as_ref()? {
				response_guard::Kind::Regex(rr) => {
					llm::policy::ResponseGuardKind::Regex(convert_regex_rules(rr, diagnostics))
				},
				response_guard::Kind::Webhook(wh) => {
					llm::policy::ResponseGuardKind::Webhook(convert_webhook(wh, diagnostics, true).ok()?)
				},
				response_guard::Kind::GoogleModelArmor(gma) => {
					let pols =
						retryable_backend_policies_from_proto(&gma.inline_policies, diagnostics, true).ok()?;
					llm::policy::ResponseGuardKind::GoogleModelArmor(llm::policy::GoogleModelArmor {
						template_id: strng::new(&gma.template_id),
						project_id: strng::new(&gma.project_id),
						location: gma.location.as_ref().map(strng::new),
						action: convert_reject_audit(gma.action),
						failure_mode: convert_guardrail_failure_mode(gma.failure_mode),
						policies: pols,
					})
				},
				response_guard::Kind::BedrockGuardrails(bg) => {
					let pols =
						retryable_backend_policies_from_proto(&bg.inline_policies, diagnostics, true).ok()?;
					llm::policy::ResponseGuardKind::BedrockGuardrails(llm::policy::BedrockGuardrails {
						guardrail_identifier: strng::new(&bg.identifier),
						guardrail_version: strng::new(&bg.version),
						region: strng::new(&bg.region),
						action: convert_reject_audit(bg.action),
						failure_mode: convert_guardrail_failure_mode(bg.failure_mode),
						policies: pols,
					})
				},
				response_guard::Kind::AzureContentSafety(acs) => {
					let pols =
						retryable_backend_policies_from_proto(&acs.inline_policies, diagnostics, true).ok()?;
					let mut acs = convert_azure_content_safety(acs, pols);
					// Jailbreak detection only applies to requests.
					acs.detect_jailbreak = None;
					llm::policy::ResponseGuardKind::AzureContentSafety(acs)
				},
			};
			let scope = match convert_content_scopes(&reqp.scope, llm::policy::default_response_scope) {
				Ok(scope) => scope,
				Err(e) => return Some(Err(e)),
			};
			Some(Ok(llm::policy::ResponseGuard {
				rejection,
				scope,
				kind,
			}))
		});

		let streaming =
			match proto::agent::backend_policy_spec::ai::prompt_guard::Streaming::try_from(pg.streaming)
				.map_err(|_| ProtoError::EnumParse("invalid prompt guard streaming mode".to_string()))?
			{
				proto::agent::backend_policy_spec::ai::prompt_guard::Streaming::Enabled => {
					llm::policy::PromptGuardStreamingMode::Enabled
				},
				proto::agent::backend_policy_spec::ai::prompt_guard::Streaming::Disabled => {
					llm::policy::PromptGuardStreamingMode::Disabled
				},
			};

		let guard = llm::policy::PromptGuard {
			streaming,
			request,
			response: response.collect::<Result<Vec<_>, ProtoError>>()?,
		};
		guard.validate().map_err(ProtoError::Generic)?;
		Ok(guard)
	});

	let mut policy = llm::Policy {
		prompt_guard: prompt_guard.transpose()?,
		defaults: Some(
			ai.defaults
				.iter()
				.map(|(k, v)| serde_json::from_str(v).map(|v| (k.clone(), v)))
				.collect::<Result<_, _>>()?,
		),
		overrides: Some(
			ai.overrides
				.iter()
				.map(|(k, v)| serde_json::from_str(v).map(|v| (k.clone(), v)))
				.collect::<Result<_, _>>()?,
		),
		transformations: if ai.transformations.is_empty() {
			None
		} else {
			Some(
				ai.transformations
					.iter()
					.map(|(k, v)| {
						let ve = permissive_cel_expression_arc(
							diagnostics,
							format!("backend.ai.transformations.{k}"),
							v,
						);
						Ok::<_, ProtoError>((k.to_owned(), ve))
					})
					.collect::<Result<_, _>>()?,
			)
		},
		final_transformations: if ai.final_transformations.is_empty() {
			None
		} else {
			Some(
				ai.final_transformations
					.iter()
					.map(|(k, v)| {
						let ve = permissive_cel_expression_arc(
							diagnostics,
							format!("backend.ai.final_transformations.{k}"),
							v,
						);
						Ok::<_, ProtoError>((k.to_owned(), ve))
					})
					.collect::<Result<_, _>>()?,
			)
		},
		prompts: ai.prompts.as_ref().map(convert_prompt_enrichment),
		model_aliases: ai
			.model_aliases
			.iter()
			.map(|(k, v)| (strng::new(k), strng::new(v)))
			.collect(),
		wildcard_patterns: Arc::new(Vec::new()), // Will be populated by compile_model_alias_patterns()
		prompt_caching: ai.prompt_caching.as_ref().map(convert_prompt_caching),
		routes: ai
			.routes
			.iter()
			.map(|(k, v)| (strng::new(k), convert_route_type(*v, diagnostics)))
			.collect(),
	};

	// Compile wildcard patterns from model_aliases
	policy.compile_model_alias_patterns();

	Ok(policy)
}

fn backend_auth_credentials_from_proto(
	credentials: Vec<proto::agent::BackendAuthCredential>,
	diagnostics: &mut Diagnostics,
) -> Result<Vec<crate::http::auth::BackendAuthCredential>, ProtoError> {
	use proto::agent::backend_auth_credential::Source;
	credentials
		.into_iter()
		.map(|c| {
			let location = optional_authorization_location(c.location.as_ref())?
				.ok_or(ProtoError::MissingRequiredField)?;
			let source = match c.source.unwrap_or(Source::Value(String::new())) {
				Source::Value(value) => {
					auth::BackendAuthCredentialSource::Key(secrecy::SecretString::from(value).into())
				},
				Source::Gcp(g) => {
					auth::BackendAuthCredentialSource::Gcp(gcp_auth_from_proto(g, diagnostics))
				},
			};
			Ok(crate::http::auth::BackendAuthCredential { location, source })
		})
		.collect()
}

fn gcp_auth_from_proto(g: proto::agent::Gcp, diagnostics: &mut Diagnostics) -> GcpAuth {
	use proto::agent::gcp;
	let credential =
		g.credential.map(
			|credential| match auth::gcp::GcpCredential::new(credential.into()) {
				Ok(credential) => credential,
				Err(error) => {
					let reason = auth::gcp::sanitize_credential_error(&error);
					diagnostics.add_warning(format!(
						"GCP credential is invalid; requests using this policy will be rejected: {reason}"
					));
					auth::gcp::GcpCredential::new_invalid(reason)
				},
			},
		);
	match g.token_type {
		None | Some(gcp::TokenType::AccessToken(gcp::AccessToken {})) => GcpAuth::AccessToken {
			r#type: Some(auth::gcp::AccessToken),
			credential,
		},
		Some(gcp::TokenType::IdToken(gcp::IdToken { audience })) => GcpAuth::IdToken {
			r#type: auth::gcp::IdToken,
			audience,
			credential,
		},
	}
}

fn jwt_sign_from_proto(
	mut jwt_sign: proto::agent::JwtSign,
	diagnostics: &mut Diagnostics,
) -> Result<auth::jwt_sign::JwtSignAuth, String> {
	if let Some(error) = jwt_sign.translation_error.take() {
		let error = if error.trim().is_empty() {
			"jwtSign configuration is invalid".to_string()
		} else {
			error
		};
		return Ok(auth::jwt_sign::JwtSignAuth::new_invalid(error));
	}

	let ttl = convert_jwt_sign_ttl(jwt_sign.ttl.take())?;
	let location = optional_authorization_location(jwt_sign.authorization_location.as_ref())
		.map_err(|error| error.to_string())?;
	let alg = auth::signing_alg_from_proto(jwt_sign.alg)
		.ok_or_else(|| "unknown jwt_sign signing alg".to_string())?;
	let claims = jwt_sign
		.claims
		.into_iter()
		.map(|(key, value)| {
			let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
			(key, value)
		})
		.collect();
	let claim_expressions = jwt_sign
		.claim_expressions
		.into_iter()
		.map(|(name, expression)| {
			let expression =
				permissive_cel_expression_arc(diagnostics, format!("jwtSign claim {:?}", name), expression);
			(name, expression)
		})
		.collect();
	let required_claims = jwt_sign.required_claims.into_iter().collect();

	auth::jwt_sign::JwtSignAuth::try_new(
		jwt_sign.signing_key.trim(),
		alg,
		jwt_sign.kid,
		claims,
		claim_expressions,
		required_claims,
		ttl,
		location,
	)
}

fn backend_auth_kind_from_proto(
	s: proto::agent::BackendAuthPolicy,
	diagnostics: &mut Diagnostics,
) -> Result<Option<BackendAuthKind>, ProtoError> {
	use proto::agent::azure_explicit_config;
	use proto::agent::azure_managed_identity_credential::user_assigned_identity;
	Ok(Some(match s.kind {
		Some(proto::agent::backend_auth_policy::Kind::Passthrough(p)) => BackendAuthKind::Passthrough {
			location: optional_authorization_location(p.authorization_location.as_ref())?,
		},
		Some(proto::agent::backend_auth_policy::Kind::Key(k)) => BackendAuthKind::Key {
			value: secrecy::SecretString::from(k.secret).into(),
			location: optional_authorization_location(k.authorization_location.as_ref())?,
		},
		Some(proto::agent::backend_auth_policy::Kind::Gcp(g)) => {
			BackendAuthKind::Gcp(gcp_auth_from_proto(g, diagnostics))
		},
		Some(proto::agent::backend_auth_policy::Kind::Aws(a)) => {
			let service_name = if a.service_name.is_empty() {
				None
			} else {
				Some(a.service_name.clone())
			};
			let region = if a.region.is_empty() {
				None
			} else {
				Some(a.region.clone())
			};
			let assume_role = match a.assume_role {
				Some(assume_role) => {
					let tags = assume_role
						.tags
						.into_iter()
						.map(|tag| -> Result<_, ProtoError> {
							// A tag is dynamic iff expression is set; an unset proto value is
							// indistinguishable from an empty one, and STS allows empty values.
							if tag.expression.is_empty() {
								return Ok(auth::aws::AwsSessionTag {
									key: tag.key,
									value: Some(tag.value),
									expression: None,
								});
							}
							if !tag.value.is_empty() {
								return Err(ProtoError::Generic(format!(
									"session tag {:?} sets both value and expression",
									tag.key
								)));
							}
							// Permissive: a bad expression fails requests that hit this tag
							// (fail closed) instead of rejecting the whole policy update.
							let expression = permissive_cel_expression_arc(
								diagnostics,
								format!("AWS session tag {:?}", tag.key),
								tag.expression,
							);
							Ok(auth::aws::AwsSessionTag {
								key: tag.key,
								value: None,
								expression: Some(expression),
							})
						})
						.collect::<Result<Vec<_>, _>>()?;
					// An unset proto string is indistinguishable from an empty one; treat
					// empty as unset for both session name forms.
					let session_name = match (
						assume_role.session_name.is_empty(),
						assume_role.session_name_expression.is_empty(),
					) {
						(true, true) => None,
						(false, true) => Some(auth::aws::AwsSessionName::Static(assume_role.session_name)),
						// Permissive: a bad expression fails requests that hit this policy
						// (fail closed) instead of rejecting the whole policy update.
						(true, false) => Some(auth::aws::AwsSessionName::Dynamic {
							expression: permissive_cel_expression_arc(
								diagnostics,
								"AWS session name",
								assume_role.session_name_expression,
							),
						}),
						(false, false) => {
							return Err(ProtoError::Generic(
								"assumeRole sets both sessionName and sessionNameExpression".to_string(),
							));
						},
					};
					let external_id = if assume_role.external_id.is_empty() {
						None
					} else {
						auth::aws::validate_external_id(&assume_role.external_id)
							.map_err(|e| ProtoError::Generic(format!("assumeRole externalId: {e}")))?;
						Some(assume_role.external_id)
					};
					let tags = match auth::aws::AwsSessionTags::try_new(tags) {
						Ok(tags) => tags,
						Err(error) => {
							let reason = error.to_string();
							diagnostics.add_warning(format!(
								"AWS session tags are invalid; requests using this policy will be rejected: {reason}"
							));
							return Ok(Some(BackendAuthKind::Invalid {
								kind: "aws",
								reason,
							}));
						},
					};
					Some(auth::AwsAssumeRole {
						role_arn: assume_role.role_arn,
						session_name,
						tags,
						external_id,
					})
				},
				None => None,
			};
			let aws_auth = match a.kind {
				Some(proto::agent::aws::Kind::ExplicitConfig(config)) => {
					if assume_role.is_some() {
						return Err(ProtoError::Generic(
							"explicit AWS credentials cannot be combined with assumeRole".to_string(),
						));
					}
					AwsAuth::ExplicitConfig {
						access_key_id: config.access_key_id.into(),
						secret_access_key: config.secret_access_key.into(),
						region: if config.region.is_empty() {
							region.clone()
						} else {
							Some(config.region.clone())
						},
						session_token: config.session_token.map(|token| token.into()),
						service_name,
					}
				},
				Some(proto::agent::aws::Kind::Implicit(_)) => AwsAuth::Implicit {
					service_name,
					region,
					assume_role,
					source_credentials_cache: Default::default(),
					assume_role_cache: Default::default(),
				},
				None => return Err(ProtoError::MissingRequiredField),
			};
			BackendAuthKind::Aws(aws_auth)
		},
		Some(proto::agent::backend_auth_policy::Kind::Azure(a)) => {
			let kind = match a.kind {
				Some(proto::agent::azure::Kind::ExplicitConfig(config)) => {
					let src = match config.credential_source {
						Some(azure_explicit_config::CredentialSource::ClientSecret(cs)) => {
							auth::azure::AzureAuthCredentialSource::ClientSecret {
								tenant_id: cs.tenant_id,
								client_id: cs.client_id,
								client_secret: cs.client_secret.into(),
							}
						},
						Some(azure_explicit_config::CredentialSource::ManagedIdentityCredential(mic)) => {
							auth::azure::AzureAuthCredentialSource::ManagedIdentity {
								user_assigned_identity: mic.user_assigned_identity.and_then(|uami| {
									uami.id.map(|id| match id {
										user_assigned_identity::Id::ClientId(c) => {
											auth::azure::AzureUserAssignedIdentity::ClientId(c)
										},
										user_assigned_identity::Id::ObjectId(o) => {
											auth::azure::AzureUserAssignedIdentity::ObjectId(o)
										},
										user_assigned_identity::Id::ResourceId(r) => {
											auth::azure::AzureUserAssignedIdentity::ResourceId(r)
										},
									})
								}),
							}
						},
						Some(azure_explicit_config::CredentialSource::WorkloadIdentityCredential(_)) => {
							auth::azure::AzureAuthCredentialSource::WorkloadIdentity {}
						},
						None => {
							return Err(ProtoError::MissingRequiredField);
						},
					};
					auth::azure::AzureAuthKind::ExplicitConfig {
						credential_source: src,
						cached_cred: Default::default(),
					}
				},
				Some(proto::agent::azure::Kind::DeveloperImplicit(_)) => {
					auth::azure::AzureAuthKind::DeveloperImplicit {
						cached_cred: Default::default(),
					}
				},
				Some(proto::agent::azure::Kind::Implicit(_)) => auth::azure::AzureAuthKind::Implicit {
					cached_cred: Default::default(),
				},
				None => return Err(ProtoError::MissingRequiredField),
			};
			BackendAuthKind::Azure(auth::azure::AzureAuth {
				kind,
				scopes: a.scopes,
			})
		},
		Some(proto::agent::backend_auth_policy::Kind::OauthTokenExchange(mut s)) => {
			match s.translation_error.take() {
				Some(reason) => BackendAuthKind::Invalid {
					kind: "oauthTokenExchange",
					reason,
				},
				None => match auth::oauth::OAuthTokenExchangeAuth::from_proto(s, diagnostics) {
					Ok(auth) => BackendAuthKind::OAuthTokenExchange(Box::new(auth)),
					Err(error) => invalid_backend_auth("oauthTokenExchange", error, diagnostics),
				},
			}
		},
		Some(proto::agent::backend_auth_policy::Kind::OauthClientCredentials(mut s)) => {
			match s.translation_error.take() {
				Some(reason) => BackendAuthKind::Invalid {
					kind: "oauthClientCredentials",
					reason,
				},
				None => BackendAuthKind::OAuthClientCredentials(Box::new(
					auth::oauth::OAuthClientCredentialsAuth::from_proto(s, diagnostics)?,
				)),
			}
		},
		Some(proto::agent::backend_auth_policy::Kind::CrossAppAccess(mut s)) => {
			match s.translation_error.take() {
				Some(reason) => BackendAuthKind::Invalid {
					kind: "crossAppAccess",
					reason,
				},
				None => match auth::oauth::CrossAppAccessAuth::from_proto(s, diagnostics) {
					Ok(auth) => BackendAuthKind::CrossAppAccess(Box::new(auth)),
					Err(error) => invalid_backend_auth("crossAppAccess", error, diagnostics),
				},
			}
		},
		Some(proto::agent::backend_auth_policy::Kind::JwtSign(jwt_sign)) => {
			let jwt_sign = match jwt_sign_from_proto(jwt_sign, diagnostics) {
				Ok(jwt_sign) => jwt_sign,
				Err(error) => {
					// Match invalid TLS handling: accept the xDS resource with a warning,
					// but retain a runtime configuration that rejects when used.
					diagnostics.add_warning(format!(
						"jwtSign configuration is invalid; requests using this policy will be rejected: {error}"
					));
					auth::jwt_sign::JwtSignAuth::new_invalid(error)
				},
			};
			BackendAuthKind::JwtSign(Box::new(jwt_sign))
		},
		None => return Ok(None),
	}))
}

/// Rejecting the xDS resource would keep a fresh proxy unready and, on an update, leave the
/// previous policy in place. Accept it with a warning instead, and keep an auth kind that
/// rejects the requests that use it.
fn invalid_backend_auth(
	kind: &'static str,
	error: ProtoError,
	diagnostics: &mut Diagnostics,
) -> BackendAuthKind {
	let reason = error.to_string();
	diagnostics.add_warning(format!(
		"{kind} configuration is invalid; requests using this policy will be rejected: {reason}"
	));
	BackendAuthKind::Invalid { kind, reason }
}

fn listener_protocol_from_proto(
	protocol: proto::agent::Protocol,
	tls: Option<&proto::agent::TlsConfig>,
	diagnostics: &mut Diagnostics,
	dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
) -> Result<ListenerProtocol, ProtoError> {
	use crate::types::proto::agent::Protocol;
	match (protocol, tls) {
		(Protocol::Unknown, _) => Err(ProtoError::EnumParse("unknown protocol".into())),
		(Protocol::Http, None) => Ok(ListenerProtocol::HTTP),
		(Protocol::Https, Some(tls)) => Ok(ListenerProtocol::HTTPS(server_tls_config_from_proto(
			tls,
			diagnostics,
			dynamic_ca_cert_cache,
		))),
		// TLS termination
		(Protocol::Tls, Some(tls)) => Ok(ListenerProtocol::TLS(Some(server_tls_config_from_proto(
			tls,
			diagnostics,
			dynamic_ca_cert_cache,
		)))),
		// TLS passthrough
		(Protocol::Tls, None) => Ok(ListenerProtocol::TLS(None)),
		(Protocol::Tcp, None) => Ok(ListenerProtocol::TCP),
		(Protocol::Udp, None) => Ok(ListenerProtocol::UDP),
		(Protocol::Hbone, None) => Ok(ListenerProtocol::HBONE),
		(proto, tls) => Err(ProtoError::Generic(format!(
			"protocol {:?} is incompatible with {}",
			proto,
			if tls.is_some() {
				"tls"
			} else {
				"no tls config"
			}
		))),
	}
}

impl Bind {
	pub fn from_xds(
		s: &proto::agent::Bind,
		ipv6_enabled: bool,
		_diagnostics: &mut Diagnostics,
	) -> Result<Self, ProtoError> {
		let address = if cfg!(target_family = "unix") && ipv6_enabled {
			SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), s.port as u16)
		} else {
			SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), s.port as u16)
		};
		Ok(Self {
			key: s.key.clone().into(),
			address,
			protocol: match proto::agent::bind::Protocol::try_from(s.protocol)? {
				proto::agent::bind::Protocol::Http => BindProtocol::http,
				proto::agent::bind::Protocol::Tcp => BindProtocol::tcp,
				proto::agent::bind::Protocol::Tls => BindProtocol::tls,
				proto::agent::bind::Protocol::Udp => BindProtocol::udp,
			},
			tunnel_protocol: match proto::agent::bind::TunnelProtocol::try_from(s.tunnel_protocol)? {
				proto::agent::bind::TunnelProtocol::Direct => TunnelProtocol::Direct,
				proto::agent::bind::TunnelProtocol::HboneGateway => TunnelProtocol::HboneGateway,
				proto::agent::bind::TunnelProtocol::HboneWaypoint => TunnelProtocol::HboneWaypoint,
				proto::agent::bind::TunnelProtocol::Proxy => TunnelProtocol::Proxy,
				proto::agent::bind::TunnelProtocol::Connect => TunnelProtocol::Connect,
			},
			mode: match proto::agent::bind::Mode::try_from(s.mode)? {
				proto::agent::bind::Mode::Standard => BindMode::Standard,
				proto::agent::bind::Mode::Internal => BindMode::Internal,
			},
		})
	}
}

impl Listener {
	pub fn from_xds(
		s: &proto::agent::Listener,
		diagnostics: &mut Diagnostics,
		dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
		oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
	) -> Result<(Self, BindKey), ProtoError> {
		let proto = proto::agent::Protocol::try_from(s.protocol)?;
		let protocol =
			listener_protocol_from_proto(proto, s.tls.as_ref(), diagnostics, dynamic_ca_cert_cache)
				.map_err(|e| ProtoError::Generic(format!("{e}")))?;
		let l = Listener {
			key: strng::new(&s.key),
			name: s
				.name
				.as_ref()
				.ok_or(ProtoError::MissingRequiredField)?
				.into(),
			hostname: s.hostname.clone().into(),
			protocol,
			inline_policies: s
				.traffic_policies
				.iter()
				.map(|policy| traffic_policy_from_proto(policy, oidc_cookie_encoder, diagnostics))
				.collect::<Result<Vec<_>, _>>()?,
			error: s.error.as_deref().map(strng::new),
		};
		Ok((l, strng::new(&s.bind_key)))
	}
}

/// Convert a proto NamespacedHostname to the Rust type.
fn service_key_from_proto(
	sk: Option<&proto::workload::NamespacedHostname>,
) -> Option<NamespacedHostname> {
	sk.filter(|sk| !sk.namespace.is_empty() || !sk.hostname.is_empty())
		.map(|sk| NamespacedHostname {
			namespace: Strng::from(&sk.namespace),
			hostname: Strng::from(&sk.hostname),
		})
}

impl TCPRoute {
	pub fn from_xds(
		s: &proto::agent::TcpRoute,
		_diagnostics: &mut Diagnostics,
	) -> Result<(Self, ListenerKey), ProtoError> {
		let r = TCPRoute {
			key: strng::new(&s.key),
			service_key: service_key_from_proto(s.service_key.as_ref()),
			service_port: u16::try_from(s.service_port)
				.map_err(|_| ProtoError::Generic(format!("invalid service_port {}", s.service_port)))?,
			name: s
				.name
				.as_ref()
				.ok_or(ProtoError::MissingRequiredField)?
				.into(),
			hostnames: s.hostnames.iter().map(strng::new).collect(),
			backends: s
				.backends
				.iter()
				.map(|b| TCPRouteBackendReference {
					weight: b.weight as usize,
					backend: resolve_reference(b.backend.as_ref()),
					inline_policies: Vec::new(),
				})
				.collect::<Vec<_>>(),
		};
		Ok((r, strng::new(&s.listener_key)))
	}
}

impl UDPRoute {
	pub fn from_xds(s: &proto::agent::UdpRoute) -> Result<(Self, ListenerKey), ProtoError> {
		let r = UDPRoute {
			key: strng::new(&s.key),
			name: s
				.name
				.as_ref()
				.ok_or(ProtoError::MissingRequiredField)?
				.into(),
			backends: s
				.backends
				.iter()
				.map(|b| TCPRouteBackendReference {
					weight: b.weight as usize,
					backend: resolve_reference(b.backend.as_ref()),
					inline_policies: Vec::new(),
				})
				.collect(),
		};
		Ok((r, strng::new(&s.listener_key)))
	}
}

impl Route {
	pub fn from_xds(
		s: &proto::agent::Route,
		oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
		diagnostics: &mut Diagnostics,
	) -> Result<(Self, ListenerKey, Option<RouteGroupKey>), ProtoError> {
		let name: RouteName = s
			.name
			.as_ref()
			.ok_or(ProtoError::MissingRequiredField)?
			.into();
		let r = Route {
			key: strng::new(&s.key),
			service_key: service_key_from_proto(s.service_key.as_ref()),
			service_port: u16::try_from(s.service_port)
				.map_err(|_| ProtoError::Generic(format!("invalid service_port {}", s.service_port)))?,
			name,
			hostnames: s.hostnames.iter().map(strng::new).collect(),
			matches: s
				.matches
				.iter()
				.map(|m| route_match_from_proto(m, diagnostics))
				.collect::<Result<Vec<_>, _>>()?,
			backends: s
				.backends
				.iter()
				.map(|backend| route_backend_reference_from_proto(backend, diagnostics))
				.collect::<Result<Vec<_>, _>>()?,
			llm_router: None,
			inline_policies: s
				.traffic_policies
				.iter()
				.map(|policy| traffic_policy_from_proto(policy, oidc_cookie_encoder, diagnostics))
				.collect::<Result<Vec<_>, _>>()?,
		};
		Ok((
			r,
			strng::new(&s.listener_key),
			s.route_group_key
				.as_ref()
				.filter(|k| !k.is_empty())
				.map(strng::new),
		))
	}
}

impl ModelRoute {
	pub fn from_xds(
		s: &proto::agent::ModelRoute,
		diagnostics: &mut Diagnostics,
	) -> Result<(Self, ListenerKey), ProtoError> {
		use proto::agent::model_route;
		use proto::agent::model_route::virtual_model;

		let model_match = s
			.r#match
			.as_ref()
			.ok_or_else(|| ProtoError::Generic("model route match is required".to_string()))?;
		if model_match.model.is_empty() {
			return Err(ProtoError::Generic(
				"model route match.model must not be empty".to_string(),
			));
		}
		let name = strng::new(&model_match.model);
		let llm_policy = s
			.ai_policy
			.as_ref()
			.map(|policy| convert_backend_ai_policy(policy, diagnostics).map(Arc::new))
			.transpose()?
			.unwrap_or_default();
		let authorization = s
			.authorization
			.as_ref()
			.map(|authorization| authorization_from_proto(authorization, diagnostics));
		let kind = match &s.kind {
			Some(model_route::Kind::ConcreteModel(concrete)) => {
				let visibility = match concrete.model_visibility() {
					model_route::concrete_model::ModelVisibility::Public => {
						llm::model_router::ModelVisibility::Public
					},
					model_route::concrete_model::ModelVisibility::Internal => {
						llm::model_router::ModelVisibility::Internal
					},
				};
				let backend = RouteBackendReference {
					weight: 1,
					target: resolve_reference(concrete.backend.as_ref()).into(),
					inline_policies: concrete
						.backend_policies
						.iter()
						.map(|policy| backend_policy_from_proto(policy, diagnostics))
						.collect::<Result<Vec<_>, _>>()?,
				};
				ModelRouteKind::Concrete(llm::model_router::ModelRoute {
					metadata: None,
					route_key: Some(strng::new(&s.key)),
					discovery: concrete.discovery_provider.as_ref().and_then(|provider| {
						// Invalid providers are reported by the backend carrying the same config.
						let provider_config = concrete
							.discovery_provider_config
							.as_ref()
							.and_then(|p| ai_provider_from_proto(p, 0).ok())
							.map(|(provider, _)| provider);
						llm::discovery::ModelDiscovery::new(
							strng::new(provider),
							provider_config.as_ref().and_then(|p| p.override_model()),
							llm_policy
								.transformations
								.as_ref()
								.and_then(|p| p.get("model"))
								.map(AsRef::as_ref),
						)
						.map(|d| llm::discovery::ModelDiscovery {
							provider_config,
							..d
						})
					}),
					id: None,
					name: model_match.model.clone(),
					created: s.created,
					visibility,
					header_matches: vec![],
					backend,
					policies: llm::model_router::ModelRoutePolicies {
						passthrough: None,
						llm: llm_policy.clone(),
						authorization,
					},
					backend_policies: vec![],
				})
			},
			Some(model_route::Kind::VirtualModel(virtual_model)) => {
				let routing = match &virtual_model.routing {
					Some(virtual_model::Routing::Weighted(weighted)) => {
						if weighted.targets.is_empty() {
							return Err(ProtoError::Generic(
								"model route weighted virtual model must have at least one target".to_string(),
							));
						}
						llm::model_router::VirtualModelRouting::Weighted(
							weighted
								.targets
								.iter()
								.map(|target| llm::model_router::WeightedTarget {
									model: target.model.clone(),
									weight: target.weight as usize,
									invalid: target.invalid,
									route: target.route.as_deref().map(strng::new),
								})
								.collect(),
						)
					},
					Some(virtual_model::Routing::Conditional(conditional)) => {
						if conditional.targets.is_empty() {
							return Err(ProtoError::Generic(
								"model route conditional virtual model must have at least one target".to_string(),
							));
						}
						let mut targets = Vec::with_capacity(conditional.targets.len());
						for (idx, target) in conditional.targets.iter().enumerate() {
							let when = target.when.as_ref().filter(|when| !when.is_empty());
							if when.is_none() && idx + 1 != conditional.targets.len() {
								return Err(ProtoError::Generic(
									"model route conditional fallback target must be last".to_string(),
								));
							}
							targets.push(llm::model_router::ConditionalTarget {
								model: target.model.clone(),
								when: when.map(|expr| {
									permissive_cel_expression_arc(
										diagnostics,
										format!("modelRoute.{}.conditional.when", model_match.model),
										expr.clone(),
									)
								}),
								invalid: target.invalid,
								route: target.route.as_deref().map(strng::new),
							});
						}
						llm::model_router::VirtualModelRouting::Conditional(targets)
					},
					Some(virtual_model::Routing::Callout(callout)) => {
						let field = |name: &str| format!("modelRoute.{}.callout.{name}", model_match.model);
						if !callout.transformation.contains_key("model") {
							return Err(ProtoError::Generic(
								"model route callout transformation must set model".to_string(),
							));
						}
						let cache = callout
							.cache
							.as_ref()
							.map(|cache| {
								if cache.ttl.is_empty() {
									return Err(ProtoError::MissingRequiredField);
								}
								Ok::<_, ProtoError>(http::ext_authz::CacheConfig {
									key: cache
										.key
										.iter()
										.map(|expr| {
											permissive_cel_expression_arc(diagnostics, field("cache.key"), expr)
										})
										.collect(),
									ttl: permissive_cel_expression_arc(diagnostics, field("cache.ttl"), &cache.ttl),
									max_entries: http::ext_authz::effective_cache_entries(cache.max_entries as usize),
								})
							})
							.transpose()?;
						let callout = llm::router_callout::VirtualModelCallout {
							target: SimpleBackendReferenceWithPoliciesAndPath {
								target: SimpleBackendReferenceWithPolicies {
									target: Arc::new(resolve_simple_reference(callout.target.as_ref())),
									policies: backend_policies_from_proto(&callout.inline_policies, diagnostics)?,
								},
								path: callout
									.path
									.as_deref()
									.map(::http::uri::PathAndQuery::try_from)
									.transpose()
									.map_err(|e| ProtoError::Generic(e.to_string()))?,
							},
							headers: callout
								.headers
								.iter()
								.map(|(k, v)| {
									Ok::<_, ProtoError>((
										HeaderOrPseudo::try_from(k.as_str())
											.map_err(|e| ProtoError::Generic(e.to_string()))?,
										permissive_cel_expression_arc(diagnostics, field(&format!("headers.{k}")), v),
									))
								})
								.collect::<Result<_, _>>()?,
							body: callout
								.body
								.as_ref()
								.map(|expr| permissive_cel_expression_arc(diagnostics, field("body"), expr)),
							transformation: callout
								.transformation
								.iter()
								.map(|(k, v)| {
									(
										k.clone(),
										permissive_cel_expression_arc(
											diagnostics,
											field(&format!("transformation.{k}")),
											v,
										),
									)
								})
								.collect(),
							failure_mode: match &callout.fallback_model {
								Some(model) => {
									llm::router_callout::VirtualModelCalloutFailureMode::Fallback(model.clone())
								},
								None => llm::router_callout::VirtualModelCalloutFailureMode::FailClosed,
							},
							fallback_route: callout.fallback_route.as_deref().map(strng::new),
							cache,
							cache_store: None,
						};
						llm::model_router::VirtualModelRouting::Callout(Arc::new(
							callout.with_configured_cache_store(),
						))
					},
					Some(virtual_model::Routing::Failover(failover)) => {
						llm::model_router::VirtualModelRouting::Failover {
							backend: RouteBackendReference {
								weight: 1,
								target: resolve_reference(failover.backend.as_ref()).into(),
								inline_policies: vec![],
							},
							targets: vec![],
						}
					},
					None => {
						return Err(ProtoError::Generic(
							"model route virtual model must specify routing".to_string(),
						));
					},
				};
				ModelRouteKind::Virtual(llm::model_router::VirtualModelRoute {
					name: model_match.model.clone(),
					metadata: None,
					created: s.created,
					llm_policy,
					routing,
				})
			},
			None => {
				return Err(ProtoError::Generic(
					"model route kind is required".to_string(),
				));
			},
		};

		Ok((
			ModelRoute {
				key: strng::new(&s.key),
				name,
				router_key: strng::new(&s.router_key),
				kind,
			},
			strng::new(&s.listener_key),
		))
	}
}

fn openai_moderation_from_proto(
	moderation: &proto::agent::ai_backend::open_ai::Moderation,
) -> Result<llm::openai::ModerationParam, ProtoError> {
	Ok(llm::openai::ModerationParam {
		model: if moderation.model.is_empty() {
			llm::openai::DEFAULT_MODERATION_MODEL
		} else {
			strng::new(&moderation.model)
		},
		policy: moderation
			.policy
			.as_ref()
			.map(openai_moderation_policy_from_proto)
			.transpose()?,
	})
}

fn openai_moderation_policy_from_proto(
	policy: &proto::agent::ai_backend::open_ai::ModerationPolicy,
) -> Result<llm::openai::ModerationPolicyParam, ProtoError> {
	Ok(llm::openai::ModerationPolicyParam {
		input: policy
			.input
			.as_ref()
			.map(openai_moderation_config_from_proto)
			.transpose()?,
		output: policy
			.output
			.as_ref()
			.map(openai_moderation_config_from_proto)
			.transpose()?,
	})
}

fn openai_moderation_config_from_proto(
	config: &proto::agent::ai_backend::open_ai::ModerationConfig,
) -> Result<llm::openai::ModerationConfigParam, ProtoError> {
	let mode = match proto::agent::ai_backend::open_ai::ModerationMode::try_from(config.mode)? {
		proto::agent::ai_backend::open_ai::ModerationMode::Score => llm::openai::ModerationMode::Score,
		proto::agent::ai_backend::open_ai::ModerationMode::Block => llm::openai::ModerationMode::Block,
		proto::agent::ai_backend::open_ai::ModerationMode::Unspecified => {
			return Err(ProtoError::EnumParse(
				"unknown OpenAI moderation mode".to_string(),
			));
		},
	};
	Ok(llm::openai::ModerationConfigParam { mode })
}

/// Converts an AI backend provider, returning the preset it was built from, if any.
fn ai_provider_from_proto(
	provider_config: &proto::agent::ai_backend::Provider,
	provider_idx: usize,
) -> Result<(AIProvider, Option<llm::custom::ProviderPreset>), ProtoError> {
	use proto::agent::ai_backend::provider;
	let mut preset = None;
	let mut provider = match &provider_config.provider {
		Some(provider::Provider::Openai(openai)) => {
			let moderation = openai
				.moderation
				.as_ref()
				.map(openai_moderation_from_proto)
				.transpose()?;
			AIProvider::OpenAI(llm::openai::Provider {
				model_override: openai.model.as_deref().map(strng::new),
				moderation,
			})
		},
		Some(provider::Provider::Copilot(copilot)) => AIProvider::Copilot(llm::copilot::Provider {
			model_override: copilot.model.as_deref().map(strng::new),
		}),
		Some(provider::Provider::Databricks(databricks)) => {
			if databricks.workspace.is_empty() {
				return Err(ProtoError::Generic(format!(
					"AI backend provider at index {provider_idx} requires a databricks workspace"
				)));
			}
			AIProvider::Databricks(llm::databricks::Provider {
				model_override: databricks.model.as_deref().map(strng::new),
				workspace: strng::new(&databricks.workspace),
			})
		},
		Some(provider::Provider::Gemini(gemini)) => AIProvider::Gemini(llm::gemini::Provider {
			model_override: gemini.model.as_deref().map(strng::new),
		}),
		Some(provider::Provider::Vertex(vertex)) => AIProvider::Vertex(llm::vertex::Provider {
			model_override: vertex.model.as_deref().map(strng::new),
			region: (!vertex.region.is_empty()).then(|| strng::new(&vertex.region)),
			project_id: strng::new(&vertex.project_id),
		}),
		Some(provider::Provider::Anthropic(anthropic)) => {
			AIProvider::Anthropic(llm::anthropic::Provider {
				model_override: anthropic.model.as_deref().map(strng::new),
			})
		},
		Some(provider::Provider::Bedrock(bedrock)) => AIProvider::bedrock(llm::bedrock::Provider {
			model_override: bedrock.model.as_deref().map(strng::new),
			region: strng::new(&bedrock.region),
			guardrail_identifier: bedrock.guardrail_identifier.as_deref().map(strng::new),
			guardrail_version: bedrock.guardrail_version.as_deref().map(strng::new),
			endpoint_preference: match bedrock.endpoint_preference() {
				proto::agent::ai_backend::BedrockEndpointPreference::MantlePreferred => {
					llm::bedrock::BedrockEndpointPreference::MantlePreferred
				},
				proto::agent::ai_backend::BedrockEndpointPreference::MantleOnly => {
					llm::bedrock::BedrockEndpointPreference::MantleOnly
				},
				proto::agent::ai_backend::BedrockEndpointPreference::RuntimeOnly => {
					llm::bedrock::BedrockEndpointPreference::RuntimeOnly
				},
				_ => llm::bedrock::BedrockEndpointPreference::RuntimePreferred,
			},
		}),
		Some(provider::Provider::Azure(azure)) => {
			let resource_type = match azure.resource_type() {
				proto::agent::ai_backend::AzureResourceType::Foundry => {
					llm::azure::AzureResourceType::Foundry
				},
				_ => llm::azure::AzureResourceType::OpenAI,
			};
			AIProvider::azure(llm::azure::Provider {
				model_override: azure.model.as_deref().map(strng::new),
				resource_name: strng::new(&azure.resource_name),
				resource_type,
				api_version: azure.api_version.as_deref().map(strng::new),
				project_name: azure.project_name.as_deref().map(strng::new),
			})
		},
		Some(provider::Provider::Azureopenai(_)) => {
			return Err(ProtoError::Generic(format!(
				"AI backend provider at index {provider_idx} uses deprecated azureOpenAI format; use azure instead"
			)));
		},
		Some(provider::Provider::Custom(custom)) => {
			if custom.formats.is_empty() {
				return Err(ProtoError::Generic(format!(
					"AI backend custom provider at index {provider_idx} must specify at least one format"
				)));
			}
			let formats = custom
				.formats
				.iter()
				.map(|format| convert_provider_format_config(format, provider_idx))
				.collect::<Result<Vec<_>, _>>()?;
			AIProvider::Custom(llm::custom::Provider {
				model_override: custom.model.as_deref().map(strng::new),
				provider_override: custom.provider_override.as_deref().map(strng::new),
				formats,
			})
		},
		Some(provider::Provider::ProviderPreset(provider_preset)) => {
			let provider_preset = proto::agent::ai_backend::ProviderPreset::try_from(*provider_preset)
				.map_err(|_| {
					ProtoError::Generic(format!(
						"AI backend provider at index {provider_idx} has an unknown provider preset {provider_preset}"
					))
				})?;
			let provider_preset = provider_preset_from_proto(provider_preset, provider_idx)?;
			preset = Some(provider_preset);
			AIProvider::Custom(provider_preset.provider(None))
		},
		None => {
			return Err(ProtoError::Generic(format!(
				"AI backend provider at index {provider_idx} is required"
			)));
		},
	};
	if let Some(model_override) = provider_config.model_override.as_deref() {
		override_ai_provider_model(&mut provider, model_override);
	}
	Ok((provider, preset))
}

pub(crate) fn backend_with_policies_from_proto(
	s: &proto::agent::Backend,
	diagnostics: &mut Diagnostics,
) -> Result<BackendWithPolicies, ProtoError> {
	use proto::agent::backend;
	let pols = s
		.inline_policies
		.iter()
		.map(|spec| backend_policy_from_proto(spec, diagnostics))
		.collect::<Result<Vec<_>, _>>()?;
	let name = s.name.as_ref().ok_or(ProtoError::MissingRequiredField)?;
	let backend = match &s.kind {
		Some(backend::Kind::Static(s)) => {
			let target = if !s.unix_path.is_empty() {
				Target::UnixSocket(std::path::PathBuf::from(&s.unix_path))
			} else {
				Target::from((s.host.as_str(), s.port as u16))
			};
			Backend::Opaque(name.into(), target)
		},
		// xDS-driven dynamic backends don't support a CEL target expression yet.
		Some(backend::Kind::Dynamic(_)) => Backend::Dynamic(name.into(), None),
		Some(backend::Kind::Aws(a)) => {
			let aws_config = match &a.service {
				Some(proto::agent::aws_backend::Service::AgentCore(ac)) => {
					let agentcore_cfg = crate::agentcore::AgentCoreConfig::new(
						ac.agent_runtime_arn.clone(),
						ac.qualifier.clone(),
					)
					.map_err(|e| ProtoError::Generic(e.to_string()))?;
					crate::aws::AwsBackendConfig {
						service: crate::aws::AwsService::AgentCore(agentcore_cfg),
					}
				},
				None => {
					return Err(ProtoError::Generic(
						"AwsBackend: missing service".to_string(),
					));
				},
			};
			Backend::Aws(name.into(), aws_config)
		},
		Some(backend::Kind::Ai(a)) => {
			if a.provider_groups.is_empty() {
				return Err(ProtoError::Generic(
					"AI backend must have at least one provider group".to_string(),
				));
			}

			let mut provider_groups = Vec::new();

			for group in &a.provider_groups {
				let mut local_provider_group = Vec::new();
				for (provider_idx, provider_config) in group.providers.iter().enumerate() {
					let mut pols = provider_config
						.inline_policies
						.iter()
						.map(|policy| backend_policy_from_proto(policy, diagnostics))
						.collect::<Result<Vec<_>, _>>()?;
					let (provider, preset) = ai_provider_from_proto(provider_config, provider_idx)?;

					let provider_name = if provider_config.name.is_empty() {
						strng::literal!("default")
					} else {
						strng::new(&provider_config.name)
					};
					let provider_backend = provider_config
						.provider_backend
						.as_ref()
						.map(|backend| resolve_simple_reference(Some(backend)));
					let host_override = provider_config
						.r#host_override
						.as_ref()
						.map(|o| Target::from((o.host.as_str(), o.port as u16)));
					let path_prefix = provider_config.path_prefix.as_ref().map(strng::new);
					let connection = resolve_provider_connection(
						preset,
						provider_config.base_url.as_deref(),
						host_override,
						path_prefix,
						provider_backend.is_some(),
						provider_idx,
					)?;
					if connection.use_tls {
						pols.push(BackendTrafficPolicy::BackendTLS(
							crate::http::backendtls::SYSTEM_TRUST.clone(),
						));
					}
					if matches!(provider, AIProvider::Custom(_))
						&& provider_backend.is_none()
						&& connection.host_override.is_none()
					{
						return Err(ProtoError::Generic(format!(
							"AI backend custom provider at index {provider_idx} requires providerBackend or hostOverride"
						)));
					}

					let np = NamedAIProvider {
						name: provider_name.clone(),
						provider,
						tokenize: false,
						provider_backend,
						host_override: connection.host_override,
						path_override: provider_config.path_override.as_ref().map(strng::new),
						path_prefix: connection.path_prefix,
						inline_policies: pols,
					};
					local_provider_group.push((provider_name, np));
				}

				if !local_provider_group.is_empty() {
					provider_groups.push(local_provider_group);
				}
			}

			if provider_groups.is_empty() {
				return Err(ProtoError::Generic(
					"AI backend must have at least one non-empty provider group".to_string(),
				));
			}

			let es = crate::types::loadbalancer::EndpointSet::new(provider_groups);
			Backend::AI(name.into(), AIBackend::new(es))
		},
		Some(proto::agent::backend::Kind::Mcp(m)) => Backend::MCP(
			name.into(),
			McpBackend {
				targets: m
					.targets
					.iter()
					.map(|t| mcp_target_from_proto(t, diagnostics).map(Arc::new))
					.collect::<Result<Vec<_>, _>>()?,
				stateful: match m.stateful_mode() {
					proto::agent::mcp_backend::StatefulMode::Stateful => true,
					proto::agent::mcp_backend::StatefulMode::Stateless => false,
				},
				prefix_mode: match m.prefix_mode() {
					proto::agent::mcp_backend::PrefixMode::Always => McpPrefixMode::Always,
					proto::agent::mcp_backend::PrefixMode::Conditional => McpPrefixMode::Conditional,
					proto::agent::mcp_backend::PrefixMode::Never => McpPrefixMode::Never,
				},
				failure_mode: match m.failure_mode() {
					proto::agent::mcp_backend::FailureMode::FailOpen => FailureMode::FailOpen,
					proto::agent::mcp_backend::FailureMode::FailClosed => FailureMode::FailClosed,
				},
				session_idle_ttl: crate::mcp::DEFAULT_SESSION_IDLE_TTL,
				sse_keep_alive: m.sse_keep_alive.map(convert_duration),
				dns_rebinding_protection: false,
				// Not yet exposed over xDS; only the local/static config surface
				// (`LocalMcpBackend`) supports these overrides today.
				server: None,
			},
		),
		Some(backend::Kind::Guardrail(_)) => {
			diagnostics.add_warning("guardrail backends are not yet implemented and will be ignored");
			Backend::Invalid
		},
		Some(backend::Kind::ModelRouter(_)) => {
			return Err(ProtoError::Generic(
				"model router backend must be dispatched through Store::insert_xds_model_router"
					.to_string(),
			));
		},
		None => {
			return Err(ProtoError::Generic("unknown backend".to_string()));
		},
	};
	Ok(BackendWithPolicies {
		backend,
		inline_policies: pols,
	})
}

fn mcp_target_from_proto(
	s: &proto::agent::McpTarget,
	diagnostics: &mut Diagnostics,
) -> Result<McpTarget, ProtoError> {
	let proto = proto::agent::mcp_target::Protocol::try_from(s.protocol)?;
	let backend = resolve_simple_reference(s.backend.as_ref());
	validate_mcp_target_name(&s.name).map_err(ProtoError::Generic)?;

	Ok(McpTarget {
		name: strng::new(&s.name),
		condition: s
			.condition
			.as_ref()
			.filter(|c| !c.is_empty())
			.map(|c| permissive_cel_expression_arc(diagnostics, format!("mcp target {}", s.name), c)),
		spec: match proto {
			Protocol::Sse => McpTargetSpec::Sse(SseTargetSpec {
				backend,
				path: if s.path.is_empty() {
					"/sse".to_string()
				} else {
					s.path.clone()
				},
			}),
			Protocol::Undefined | Protocol::StreamableHttp => {
				McpTargetSpec::Mcp(StreamableHTTPTargetSpec {
					backend,
					path: if s.path.is_empty() {
						"/mcp".to_string()
					} else {
						s.path.clone()
					},
				})
			},
		},
		list_cache: s.list_cache.as_ref().map(|lc| McpListCache {
			ttl: lc.ttl.map(convert_duration).unwrap_or_default(),
			key: permissive_cel_expression_arc(
				diagnostics,
				format!("mcp target {} list cache key", s.name),
				&lc.key,
			),
		}),
		list_responses: Default::default(),
	})
}

fn route_match_from_proto(
	s: &proto::agent::RouteMatch,
	diagnostics: &mut Diagnostics,
) -> Result<RouteMatch, ProtoError> {
	use crate::types::proto::agent::path_match::*;
	let path = match &s.path {
		None => PathMatch::PathPrefix(strng::new("/")),
		Some(proto::agent::PathMatch {
			kind: Some(Kind::PathPrefix(prefix)),
		}) => PathMatch::PathPrefix(strng::new(prefix)),
		Some(proto::agent::PathMatch {
			kind: Some(Kind::Exact(prefix)),
		}) => PathMatch::Exact(strng::new(prefix)),
		Some(proto::agent::PathMatch {
			kind: Some(Kind::Regex(r)),
		}) => PathMatch::regex(r)
			.inspect_err(|err| {
				diagnostics.add_warning(format!(
					"invalid regex for route.path: {err}; replacing {r:?} with a matcher that never matches",
				));
			})
			.map(PathMatch::Regex)
			.unwrap_or(PathMatch::Invalid),
		Some(proto::agent::PathMatch { kind: None }) => {
			return Err(ProtoError::Generic("invalid path match".to_string()));
		},
	};
	let method = s.method.as_ref().map(|m| MethodMatch {
		method: strng::new(&m.exact),
	});
	let headers = match convert_header_match(diagnostics, "route.headers", &s.headers) {
		Ok(h) => h,
		Err(e) => return Err(ProtoError::Generic(format!("invalid header match: {e}"))),
	};

	let query = s
		.query_params
		.iter()
		.map(|h| match &h.value {
			None => Err(ProtoError::Generic("invalid query match value".to_string())),
			Some(proto::agent::query_match::Value::Exact(e)) => Ok(QueryMatch {
				name: strng::new(&h.name),
				value: QueryValueMatch::Exact(strng::new(e)),
			}),
			Some(proto::agent::query_match::Value::Regex(e)) => Ok(QueryMatch {
				name: strng::new(&h.name),
				value: regex_or_warn_invalid(diagnostics, format!("route.queryParams.{}", h.name), e)
					.map(QueryValueMatch::Regex)
					.unwrap_or(QueryValueMatch::Invalid),
			}),
		})
		.collect::<Result<Vec<_>, _>>()?;
	Ok(RouteMatch {
		headers,
		path,
		method,
		query,
	})
}

fn default_as_none<T: Default + PartialEq>(i: T) -> Option<T> {
	if i == Default::default() {
		None
	} else {
		Some(i)
	}
}

fn authorization_from_proto(
	rbac: &proto::agent::traffic_policy_spec::Rbac,
	diagnostics: &mut Diagnostics,
) -> Authorization {
	// Convert allow rules
	let mut allow_exprs = Vec::new();
	for allow_rule in &rbac.allow {
		allow_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"traffic.authorization.allow",
			allow_rule,
		));
	}
	// Convert deny rules
	let mut deny_exprs = Vec::new();
	for deny_rule in &rbac.deny {
		deny_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"traffic.authorization.deny",
			deny_rule,
		));
	}

	let mut require_exprs = Vec::new();
	for require_rule in &rbac.require {
		require_exprs.push(permissive_cel_expression_arc(
			diagnostics,
			"traffic.authorization.require",
			require_rule,
		));
	}

	// Create PolicySet using the same pattern as in de_policies function
	let policy_set = authorization::PolicySet::new(allow_exprs, deny_exprs, require_exprs);
	Authorization(Arc::new(authorization::RuleSet::new(policy_set)))
}

fn transformation_from_proto(
	spec: &proto::agent::traffic_policy_spec::TransformationPolicy,
	diagnostics: &mut Diagnostics,
) -> Result<Transformation, ProtoError> {
	fn convert_transform(
		t: &Option<proto::agent::traffic_policy_spec::transformation_policy::Transform>,
		diagnostics: &mut Diagnostics,
	) -> Result<Option<Arc<TransformerConfig>>, ProtoError> {
		let Some(t) = t else {
			return Ok(None);
		};
		let mut config = TransformerConfig::default();
		for h in &t.set {
			config.set.push((
				crate::http::HeaderOrPseudo::try_from(h.name.as_str())
					.map_err(|e| ProtoError::Generic(e.to_string()))?,
				permissive_cel_expression(diagnostics, "transformation", &h.expression),
			));
		}
		for h in &t.add {
			config.add.push((
				crate::http::HeaderOrPseudo::try_from(h.name.as_str())
					.map_err(|e| ProtoError::Generic(e.to_string()))?,
				permissive_cel_expression(diagnostics, "transformation", &h.expression),
			));
		}
		for r in &t.remove {
			config.remove.push(
				::http::HeaderName::try_from(r.as_str()).map_err(|e| ProtoError::Generic(e.to_string()))?,
			);
		}
		config.body = t
			.body
			.as_ref()
			.map(|b| permissive_cel_expression(diagnostics, "transformation", &b.expression));
		for (k, v) in &t.metadata {
			config.metadata.push((
				k.clone().into(),
				permissive_cel_expression(diagnostics, "transformation", v),
			));
		}
		// The xDS proto does not carry replace yet, so it remains unset.
		Ok(Some(Arc::new(config)))
	}

	Ok(Transformation {
		request: convert_transform(&spec.request, diagnostics)?,
		response: convert_transform(&spec.response, diagnostics)?,
	})
}

fn backend_policy_from_proto(
	spec: &proto::agent::BackendPolicySpec,
	diagnostics: &mut Diagnostics,
) -> Result<BackendTrafficPolicy, ProtoError> {
	use crate::types::proto::agent::backend_policy_spec as bps;
	Ok(match &spec.kind {
		Some(bps::Kind::A2a(_)) => BackendTrafficPolicy::A2a(A2aPolicy {}),
		Some(bps::Kind::InferenceRouting(ir)) => {
			let failure_mode = match bps::inference_routing::FailureMode::try_from(ir.failure_mode)? {
				bps::inference_routing::FailureMode::Unknown
				| bps::inference_routing::FailureMode::FailClosed => http::ext_proc::FailureMode::FailClosed,
				bps::inference_routing::FailureMode::FailOpen => http::ext_proc::FailureMode::FailOpen,
			};
			BackendTrafficPolicy::InferenceRouting(http::ext_proc::InferenceRouting {
				target: Arc::new(resolve_simple_reference(ir.endpoint_picker.as_ref())),
				destination_mode: http::ext_proc::InferenceRoutingDestinationMode::Validated,
				failure_mode,
			})
		},
		Some(bps::Kind::SessionAffinity(sa)) => {
			BackendTrafficPolicy::SessionAffinity(http::sessionaffinity::Policy {
				source: permissive_cel_expression_arc(
					diagnostics,
					"backend.sessionAffinity.source",
					&sa.source,
				),
			})
		},
		Some(bps::Kind::BackendHttp(bhttp)) => {
			let ver = bps::backend_http::HttpVersion::try_from(bhttp.version)?;
			BackendTrafficPolicy::HTTP(backend::HTTP {
				version: match ver {
					HttpVersion::Unspecified => None,
					HttpVersion::Http1 => Some(::http::Version::HTTP_11),
					HttpVersion::Http2 => Some(::http::Version::HTTP_2),
				},
				request_timeout: bhttp.request_timeout.map(convert_duration),
				max_connection_duration: bhttp.max_connection_duration.map(convert_duration),
			})
		},
		Some(bps::Kind::BackendTcp(btcp)) => BackendTrafficPolicy::TCP(backend::TCP {
			connect_timeout: btcp.connect_timeout.map(convert_duration),
			keepalives: btcp
				.keepalive
				.as_ref()
				.map(types::agent::KeepaliveConfig::from),
		}),
		Some(bps::Kind::BackendTunnel(bt)) => BackendTrafficPolicy::Tunnel(backend::Tunnel {
			proxy: Arc::new(resolve_simple_reference(bt.proxy.as_ref())),
			mode: match bt.mode() {
				bps::backend_tunnel::Mode::Connect => backend::TunnelMode::Connect,
				bps::backend_tunnel::Mode::Auto => backend::TunnelMode::Auto,
			},
			policies: backend_policies_from_proto(&bt.inline_policies, diagnostics)?,
		}),
		Some(bps::Kind::BackendTls(btls)) => {
			let mode = bps::backend_tls::VerificationMode::try_from(btls.verification)?;
			let resolved = http::backendtls::ResolvedBackendTLS {
				cert: btls.cert.clone(),
				key: btls.key.clone(),
				root: btls.root.clone(),
				insecure: mode == bps::backend_tls::VerificationMode::InsecureAll,
				insecure_host: mode == bps::backend_tls::VerificationMode::InsecureHost,
				hostname: btls.hostname.clone(),
				alpn: btls.alpn.as_ref().map(|a| a.protocols.clone()),
				subject_alt_names: if btls.verify_subject_alt_names.is_empty() {
					None
				} else {
					Some(btls.verify_subject_alt_names.clone())
				},
				key_exchange_groups: convert_tls_key_exchange_groups(
					&btls.key_exchange_groups,
					diagnostics,
				),
				cert_path: btls.cert_path.as_ref().map(Into::into),
				key_path: btls.key_path.as_ref().map(Into::into),
				root_path: btls.root_path.as_ref().map(Into::into),
				spiffe: bps::backend_tls::CertificateSource::try_from(btls.certificate_source)
					.unwrap_or_default()
					== bps::backend_tls::CertificateSource::Spiffe,
			};
			let metadata = http::backendtls::BackendTLSInfo::from_resolved(&resolved);
			// A rejected policy must not leave the backend reachable in plaintext.
			let tls = resolved.try_into().unwrap_or_else(|e| {
				diagnostics.add_warning(format!(
					"invalid backend TLS policy, requests to the backend will fail: {e}"
				));
				http::backendtls::BackendTLS {
					hostname_override: None,
					source: http::backendtls::BackendTLSSource::Invalid(strng::new(e.to_string())),
					metadata,
				}
			});
			BackendTrafficPolicy::BackendTLS(tls)
		},
		Some(bps::Kind::Auth(auth)) => {
			let credentials = backend_auth_credentials_from_proto(auth.credentials.clone(), diagnostics)?;
			let auth_kind = backend_auth_kind_from_proto(auth.clone(), diagnostics)?;
			if auth_kind.is_none() && credentials.is_empty() {
				return Err(ProtoError::MissingRequiredField);
			}
			BackendTrafficPolicy::BackendAuth(BackendAuth {
				kind: auth_kind,
				credentials,
			})
		},
		Some(bps::Kind::McpAuthorization(rbac)) => {
			BackendTrafficPolicy::McpAuthorization(mcp_authorization_from_proto(rbac, diagnostics))
		},
		Some(bps::Kind::Authorization(rbac)) => {
			BackendTrafficPolicy::Authorization(authorization_from_proto(rbac, diagnostics))
		},
		Some(bps::Kind::McpAuthentication(ma)) => {
			BackendTrafficPolicy::McpAuthentication(mcp_authentication_from_proto(ma, diagnostics)?)
		},
		Some(bps::Kind::Ai(ai)) => {
			BackendTrafficPolicy::AI(Arc::new(convert_backend_ai_policy(ai, diagnostics)?))
		},
		Some(bps::Kind::ExtAuthz(ea)) => {
			BackendTrafficPolicy::ExtAuthz(Arc::new(external_auth_from_proto(ea, diagnostics)?))
		},
		Some(bps::Kind::McpGuardrails(em)) => {
			BackendTrafficPolicy::McpGuardrails(Arc::new(convert_mcp_guardrails(em, diagnostics)?))
		},
		Some(bps::Kind::Transformation(tp)) => {
			BackendTrafficPolicy::Transformation(Arc::new(transformation_from_proto(tp, diagnostics)?))
		},
		Some(bps::Kind::RequestHeaderModifier(rhm)) => {
			BackendTrafficPolicy::RequestHeaderModifier(header_modifier_from_proto(rhm))
		},
		Some(bps::Kind::ResponseHeaderModifier(rhm)) => {
			BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(header_modifier_from_proto(rhm)))
		},
		Some(bps::Kind::RequestRedirect(rr)) => {
			BackendTrafficPolicy::RequestRedirect(request_redirect_from_proto(rr)?)
		},
		Some(bps::Kind::UrlRewrite(ur)) => BackendTrafficPolicy::UrlRewrite(ur.try_into()?),
		Some(bps::Kind::RequestMirror(m)) => {
			let mirrors = request_mirrors_from_proto(m);
			BackendTrafficPolicy::RequestMirror(mirrors)
		},
		Some(bps::Kind::Health(h)) => BackendTrafficPolicy::Health(convert_health(h, diagnostics)),
		Some(bps::Kind::Retry(_)) => {
			return Err(ProtoError::Generic(
				"retry is not supported for this backend".to_string(),
			));
		},
		None => return Err(ProtoError::MissingRequiredField),
	})
}

/// Converts the inline policies of an HTTP callout that supports retries. With `skip_invalid`,
/// a policy that fails to convert is dropped instead of failing the whole list.
fn retryable_backend_policies_from_proto(
	specs: &[proto::agent::BackendPolicySpec],
	diagnostics: &mut Diagnostics,
	skip_invalid: bool,
) -> Result<RetryableBackendPolicies, ProtoError> {
	let mut policies = Vec::new();
	let mut retry = None;
	for spec in specs {
		let converted = match &spec.kind {
			Some(proto::agent::backend_policy_spec::Kind::Retry(r)) => {
				retry_from_proto(r, diagnostics).map(|r| retry = Some(Arc::new(r)))
			},
			_ => backend_policy_from_proto(spec, diagnostics).map(|p| policies.push(p)),
		};
		if let Err(e) = converted
			&& !skip_invalid
		{
			return Err(e);
		}
	}
	Ok(RetryableBackendPolicies::new(policies, retry))
}

fn otlp_export_from_proto(
	e: &proto::agent::frontend_policy_spec::OtlpExport,
) -> Result<crate::telemetry::otlp::OtlpExport, ProtoError> {
	use std::num::{NonZeroU32, NonZeroUsize};

	use crate::telemetry::otlp::{OtlpExport, OtlpExportBatch, OtlpExportQueue};
	let bytes =
		|b: Option<u64>| b.and_then(|b| NonZeroUsize::new(usize::try_from(b).unwrap_or(usize::MAX)));
	Ok(OtlpExport {
		batch: e
			.batch
			.as_ref()
			.map(|b| {
				Ok::<_, ProtoError>(OtlpExportBatch {
					max_records: b.max_records.and_then(NonZeroU32::new),
					max_bytes: bytes(b.max_bytes),
					interval: b.interval.map(|d| d.try_into()).transpose()?,
				})
			})
			.transpose()?,
		queue: e.queue.as_ref().map(|q| OtlpExportQueue {
			max_records: q.max_records.and_then(NonZeroU32::new),
			max_bytes: bytes(q.max_bytes),
		}),
		concurrency: e.concurrency.and_then(NonZeroU32::new),
	})
}

fn retry_from_proto(
	r: &proto::agent::Retry,
	diagnostics: &mut Diagnostics,
) -> Result<http::retry::Policy, ProtoError> {
	let attempts = r.attempts.map(|a| a.clamp(0, 255) as u8).unwrap_or(1);
	let backoff = r.backoff.as_ref().map(|d| (*d).try_into()).transpose()?;
	let codes = r
		.retry_status_codes
		.iter()
		.map(|c| StatusCode::from_u16(*c as u16).map_err(|e| ProtoError::Generic(e.to_string())))
		.collect::<Result<Vec<_>, _>>()?;
	let precondition = if r.precondition.is_empty() {
		None
	} else {
		Some(permissive_cel_expression_arc(
			diagnostics,
			"retry.precondition",
			&r.precondition,
		))
	};
	let condition = if r.condition.is_empty() {
		None
	} else {
		Some(permissive_cel_expression_arc(
			diagnostics,
			"retry.condition",
			&r.condition,
		))
	};
	Ok(http::retry::Policy {
		attempts,
		backoff,
		codes: codes.into_boxed_slice(),
		precondition,
		condition,
	})
}

fn convert_health(
	h: &proto::agent::backend_policy_spec::Health,
	diagnostics: &mut Diagnostics,
) -> health::Policy {
	let unhealthy_expression = if h.unhealthy_condition.is_empty() {
		None
	} else {
		Some(permissive_cel_expression_arc(
			diagnostics,
			"backend.health.unhealthyCondition",
			&h.unhealthy_condition,
		))
	};
	let eviction = h.eviction.as_ref().map(|ev| health::Eviction {
		duration: ev.duration.map(convert_duration),
		restore_health: ev.restore_health,
		consecutive_failures: ev.consecutive_failures,
		health_threshold: ev.health_threshold,
	});
	health::Policy {
		unhealthy_expression,
		eviction,
	}
}

fn oidc_from_proto(
	oidc: &proto::agent::traffic_policy_spec::Oidc,
	oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
) -> Result<http::oidc::OidcPolicy, ProtoError> {
	use crate::types::proto::agent::traffic_policy_spec::oidc as po;
	let Some(oidc_cookie_encoder) = oidc_cookie_encoder else {
		return Err(ProtoError::Generic(
			"oidc requires a cookie encryption key; set OIDC_COOKIE_SECRET".to_string(),
		));
	};
	for (field, value) in [
		("policy_id", &oidc.policy_id),
		("issuer", &oidc.issuer),
		("jwks_inline", &oidc.jwks_inline),
	] {
		if value.is_empty() {
			return Err(ProtoError::Generic(format!("oidc {field} is required")));
		}
	}
	let client = match &oidc.client_auth {
		Some(client_auth) => {
			if !oidc.client_id.is_empty()
				|| !oidc.client_secret.is_empty()
				|| oidc.token_endpoint_auth != 0
			{
				return Err(ProtoError::Generic(
					"oidc client_id, client_secret, and token_endpoint_auth must be empty when client_auth is set"
						.to_string(),
				));
			}
			if client_auth.client_id.is_empty() {
				return Err(ProtoError::Generic(
					"oidc client_auth.client_id is required".to_string(),
				));
			}
			let client = http::oidc::ClientConfig::try_from(client_auth.clone())?;
			// The authorization code exchange always needs a credential; unlike token exchange,
			// a public (secretless) client is not supported here.
			let has_credential = match &client.method {
				http::auth::oauth::OAuthClientAuthMethod::ClientSecretBasic { client_secret } => {
					!secrecy::ExposeSecret::expose_secret(client_secret).is_empty()
				},
				http::auth::oauth::OAuthClientAuthMethod::ClientSecretPost { client_secret } => {
					client_secret
						.as_ref()
						.is_some_and(|secret| !secrecy::ExposeSecret::expose_secret(secret).is_empty())
				},
				http::auth::oauth::OAuthClientAuthMethod::PrivateKeyJwt(_) => true,
			};
			if !has_credential {
				return Err(ProtoError::Generic(
					"oidc client_auth requires a client_secret or private_key_jwt".to_string(),
				));
			}
			client
		},
		None => {
			for (field, value) in [
				("client_id", &oidc.client_id),
				("client_secret", &oidc.client_secret),
			] {
				if value.is_empty() {
					return Err(ProtoError::Generic(format!("oidc {field} is required")));
				}
			}
			let token_endpoint_auth = match po::TokenEndpointAuth::try_from(oidc.token_endpoint_auth)? {
				po::TokenEndpointAuth::ClientSecretBasic => {
					http::oidc::TokenEndpointAuth::ClientSecretBasic
				},
				po::TokenEndpointAuth::ClientSecretPost => http::oidc::TokenEndpointAuth::ClientSecretPost,
			};
			http::oidc::ClientConfig {
				client_id: oidc.client_id.clone(),
				method: http::oidc::client_secret_method(
					oidc.client_secret.clone().into(),
					token_endpoint_auth,
				),
			}
		},
	};
	let config_err = |e: http::oidc::Error| ProtoError::Generic(format!("invalid oidc policy: {e}"));
	let endpoint = |field: &str, value: &str| {
		http::oidc::ProviderEndpoint::try_from(value)
			.map_err(|e| ProtoError::Generic(format!("invalid oidc {field}: {e}")))
	};
	let login = oidc.login.as_ref().map(|l| http::oidc::OidcLogin {
		path: l.path.clone(),
		redirect: l.redirect.clone(),
	});
	let logout = oidc.logout.as_ref().map(|l| http::oidc::OidcLogout {
		path: l.path.clone(),
		redirect: l.redirect.clone(),
	});
	let policy_id = http::oidc::PolicyId::policy(&oidc.policy_id);
	let refresh_cache = http::oidc::RefreshCache::for_policy(&policy_id);
	let redirect_uri =
		http::oidc::validate_endpoints(oidc.redirect_uri.clone(), login.as_ref(), logout.as_ref())
			.map_err(config_err)?;
	http::oidc::PreparedOidcPolicy {
		bearer_audiences: None,
		provider: http::oidc::PreparedOidcProvider {
			issuer: oidc.issuer.clone(),
			authorization_endpoint: endpoint("authorization endpoint", &oidc.authorization_endpoint)?,
			token_endpoint: endpoint("token endpoint", &oidc.token_endpoint)?,
			id_token_jwks: serde_json::from_str(&oidc.jwks_inline)?,
		},
		client,
		redirect_uri,
		scopes: oidc.scopes.clone(),
		authorization_params: oidc
			.authorization_params
			.iter()
			.map(|(k, v)| (k.clone(), v.clone()))
			.collect(),
		session_ttl: oidc.session_ttl.map(TryInto::try_into).transpose()?,
		login,
		logout,
		credentials: match po::Credentials::try_from(oidc.credentials)? {
			po::Credentials::Session => http::oidc::OidcCredentials::Session,
			po::Credentials::SessionOrBearer => http::oidc::OidcCredentials::SessionOrBearer,
			po::Credentials::Permissive => http::oidc::OidcCredentials::Permissive,
		},
	}
	.compile(policy_id, oidc_cookie_encoder, refresh_cache)
	.map_err(config_err)
}

fn phased_traffic_policy_from_proto(
	spec: &proto::agent::TrafficPolicySpec,
	oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
	diagnostics: &mut Diagnostics,
) -> Result<PhasedTrafficPolicy, ProtoError> {
	let tp = traffic_policy_from_proto(spec, oidc_cookie_encoder, diagnostics)?;
	Ok(PhasedTrafficPolicy {
		phase: match proto::agent::traffic_policy_spec::PolicyPhase::try_from(spec.phase)? {
			proto::agent::traffic_policy_spec::PolicyPhase::Route => PolicyPhase::Route,
			proto::agent::traffic_policy_spec::PolicyPhase::Gateway => PolicyPhase::Gateway,
		},
		policy: tp,
	})
}

fn traffic_policy_from_proto(
	spec: &proto::agent::TrafficPolicySpec,
	oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
	diagnostics: &mut Diagnostics,
) -> Result<TrafficPolicy, ProtoError> {
	use crate::types::proto::agent::traffic_policy_spec as tps;
	Ok(match &spec.kind {
		Some(tps::Kind::Timeout(t)) => TrafficPolicy::Timeout(http::timeout::Policy {
			request_timeout: t.request.as_ref().map(|d| (*d).try_into()).transpose()?,
			backend_request_timeout: t
				.backend_request
				.as_ref()
				.map(|d| (*d).try_into())
				.transpose()?,
			response_idle_timeout: t
				.response_idle
				.as_ref()
				.map(|d| (*d).try_into())
				.transpose()?,
		}),
		Some(tps::Kind::Retry(r)) => TrafficPolicy::Retry(retry_from_proto(r, diagnostics)?),
		Some(tps::Kind::Delay(d)) => TrafficPolicy::Delay(http::delay::Policy {
			duration: permissive_cel_expression_arc(diagnostics, "delay.duration", &d.duration),
		}),
		Some(tps::Kind::LocalRateLimit(lrl)) => {
			let mut convert = |max_tokens: u64,
			                   tokens_per_fill: u64,
			                   fill_interval: Option<prost_types::Duration>,
			                   limit_type: i32,
			                   key: Option<&str>| {
				let t = tps::local_rate_limit::Type::try_from(limit_type)?;
				http::localratelimit::RateLimitSpec {
					max_tokens,
					tokens_per_fill,
					fill_interval: fill_interval
						.ok_or(ProtoError::MissingRequiredField)?
						.try_into()?,
					limit_type: match t {
						tps::local_rate_limit::Type::Request => http::localratelimit::RateLimitType::Requests,
						tps::local_rate_limit::Type::Token => http::localratelimit::RateLimitType::Tokens,
					},
					key: key
						.filter(|k| !k.is_empty())
						.map(|k| permissive_cel_expression_arc(diagnostics, "localRateLimit.key", k)),
				}
				.try_into()
				.map_err(|e| ProtoError::Generic(format!("invalid rate limit: {e}")))
			};
			let rules = if lrl.rules.is_empty() {
				vec![convert(
					lrl.max_tokens,
					lrl.tokens_per_fill,
					lrl.fill_interval,
					lrl.r#type,
					None,
				)?]
			} else {
				lrl
					.rules
					.iter()
					.map(|rule| {
						convert(
							rule.max_tokens,
							rule.tokens_per_fill,
							rule.fill_interval,
							rule.r#type,
							rule.key.as_deref(),
						)
					})
					.collect::<Result<Vec<_>, _>>()?
			};
			TrafficPolicy::LocalRateLimit(RequestPolicy::single(http::localratelimit::RateLimits(
				rules,
			)))
		},
		Some(tps::Kind::ConcurrencyLimit(cl)) => {
			let rules = cl
				.rules
				.iter()
				.enumerate()
				.map(|(i, rule)| {
					let key = rule
						.key
						.as_deref()
						.filter(|k| !k.trim().is_empty())
						.map(|k| {
							permissive_cel_expression_arc(
								diagnostics,
								format!("concurrencyLimit.rules[{i}].key"),
								k,
							)
						});
					http::concurrencylimit::ConcurrencyLimit::new(rule.limit, key)
				})
				.collect::<Vec<_>>();
			TrafficPolicy::ConcurrencyLimit(RequestPolicy::single(
				http::concurrencylimit::ConcurrencyLimits(rules),
			))
		},
		Some(tps::Kind::ExtAuthz(ea)) => TrafficPolicy::ExtAuthz(RequestPolicy::single(
			external_auth_from_proto(ea, diagnostics)?,
		)),
		Some(tps::Kind::Authorization(rbac)) => {
			TrafficPolicy::Authorization(authorization_from_proto(rbac, diagnostics))
		},
		Some(tps::Kind::Jwt(jwt)) => {
			let mode = match tps::jwt::Mode::try_from(jwt.mode)
				.map_err(|_| ProtoError::EnumParse("invalid JWT mode".to_string()))?
			{
				tps::jwt::Mode::Optional => http::jwt::Mode::Optional,
				tps::jwt::Mode::Strict => http::jwt::Mode::Strict,
				tps::jwt::Mode::Permissive => http::jwt::Mode::Permissive,
			};
			let providers = jwt
				.providers
				.iter()
				.map(|p| {
					let jwks_json = match &p.jwks_source {
						Some(tps::jwt_provider::JwksSource::Inline(inline)) => inline,
						None => {
							return Err(ProtoError::Generic(
								"JWT policy missing JWKS source".to_string(),
							));
						},
					};
					let audiences = if p.audiences.is_empty() {
						None
					} else {
						Some(p.audiences.clone())
					};
					let jwt_validation_options = p
						.jwt_validation_options
						.as_ref()
						.map(|vo| http::jwt::JWTValidationOptions {
							required_claims: vo.required_claims.iter().cloned().collect(),
						})
						.unwrap_or_default();
					Ok(jwt_provider_from_inline_jwks_or_warn(
						diagnostics,
						"JWT policy",
						jwks_json,
						p.issuer.clone(),
						audiences,
						jwt_validation_options,
					))
				})
				.collect::<Result<Vec<_>, _>>()?
				.into_iter()
				.flatten()
				.collect();
			let jwt_auth = http::jwt::Jwt::from_providers(
				providers,
				mode,
				authorization_location(
					diagnostics,
					"jwtAuthentication.authorizationLocation.expression",
					jwt.authorization_location.as_ref(),
					http::auth::AuthorizationLocation::bearer_header(),
				)?,
				jwt.preserve_token,
			);
			let mcp = match &jwt.mcp {
				Some(mcp) => {
					if jwt.providers.len() != 1 {
						return Err(ProtoError::Generic(format!(
							"JWT MCP extension requires exactly one provider, found {}",
							jwt.providers.len()
						)));
					}
					let provider = &jwt.providers[0];
					Some(build_mcp_authentication(
						provider.issuer.clone(),
						provider.audiences.clone(),
						mcp.provider,
						convert_mcp_resource_metadata(mcp.resource_metadata.as_ref().map(|rm| rm.extra.iter())),
						Arc::new(jwt_auth.clone()),
						match tps::jwt::Mode::try_from(jwt.mode)
							.map_err(|_| ProtoError::EnumParse("invalid JWT mode".to_string()))?
						{
							tps::jwt::Mode::Optional => McpAuthenticationMode::Optional,
							tps::jwt::Mode::Strict => McpAuthenticationMode::Strict,
							tps::jwt::Mode::Permissive => McpAuthenticationMode::Permissive,
						},
						mcp.client_id.clone(),
						mcp.client_secret.clone().map(Into::into),
					))
				},
				None => None,
			};
			TrafficPolicy::JwtAuth(RequestPolicy::single(JwtAuthentication {
				jwt: jwt_auth,
				mcp,
			}))
		},
		Some(tps::Kind::Transformation(tp)) => TrafficPolicy::Transformation(RequestPolicy::single(
			transformation_from_proto(tp, diagnostics)?,
		)),
		Some(tps::Kind::RemoteRateLimit(rrl)) => {
			let descriptors = rrl
				.descriptors
				.iter()
				.map(
					|d| -> Result<http::remoteratelimit::DescriptorEntry, ProtoError> {
						let entries: Vec<_> = d
							.entries
							.iter()
							.map(|e| {
								http::remoteratelimit::Descriptor(
									e.key.clone(),
									permissive_cel_expression(
										diagnostics,
										format!("traffic.remoteRateLimit.descriptors.{}", e.key),
										e.value.clone(),
									),
								)
							})
							.collect();
						Ok(http::remoteratelimit::DescriptorEntry {
							entries: Arc::new(entries),
							limit_type: match tps::remote_rate_limit::Type::try_from(d.r#type)
								.unwrap_or(tps::remote_rate_limit::Type::Requests)
							{
								tps::remote_rate_limit::Type::Requests => {
									http::localratelimit::RateLimitType::Requests
								},
								tps::remote_rate_limit::Type::Tokens => http::localratelimit::RateLimitType::Tokens,
							},
							limit_override: d.limit_override.as_ref().map(|expr| {
								permissive_cel_expression_arc(
									diagnostics,
									"traffic.remoteRateLimit.limitOverride",
									expr,
								)
							}),
							cost: d.cost.as_ref().map(|expr| {
								permissive_cel_expression_arc(diagnostics, "traffic.remoteRateLimit.cost", expr)
							}),
						})
					},
				)
				.collect::<Result<Vec<_>, _>>()?;
			let target = resolve_simple_reference(rrl.target.as_ref());
			let policies = backend_policies_from_proto(&rrl.inline_policies, diagnostics)?;
			let failure_mode = match tps::remote_rate_limit::FailureMode::try_from(rrl.failure_mode) {
				Ok(tps::remote_rate_limit::FailureMode::FailOpen) => {
					http::remoteratelimit::FailureMode::FailOpen
				},
				// Default to FailClosed (proto default is FAIL_CLOSED = 0)
				_ => http::remoteratelimit::FailureMode::FailClosed,
			};
			TrafficPolicy::RemoteRateLimit(RequestPolicy::single(
				http::remoteratelimit::RemoteRateLimit {
					domain: rrl.domain.clone(),
					target: SimpleBackendReferenceWithPolicies {
						target: Arc::new(target),
						policies,
					},
					descriptors: Arc::new(http::remoteratelimit::DescriptorSet(descriptors)),
					failure_mode,
				},
			))
		},
		Some(tps::Kind::Csrf(csrf_spec)) => {
			let additional_origins: std::collections::HashSet<String> =
				csrf_spec.additional_origins.iter().cloned().collect();
			TrafficPolicy::Csrf(RequestPolicy::single(crate::http::csrf::Csrf::new(
				additional_origins,
			)))
		},
		Some(tps::Kind::ExtProc(ep)) => {
			let target = resolve_simple_reference(ep.target.as_ref());
			let policies = backend_policies_from_proto(&ep.inline_policies, diagnostics)?;
			let failure_mode = match tps::ext_proc::FailureMode::try_from(ep.failure_mode) {
				Ok(tps::ext_proc::FailureMode::FailOpen) => http::ext_proc::FailureMode::FailOpen,
				_ => http::ext_proc::FailureMode::FailClosed,
			};

			let processing_options = ep
				.processing_options
				.as_ref()
				.map(|opts| http::ext_proc::ProcessingOptions {
					request_body_mode: opts.request_body_mode().into(),
					response_body_mode: opts.response_body_mode().into(),
					request_header_mode: opts.request_header_mode().into(),
					response_header_mode: opts.response_header_mode().into(),
					request_trailer_mode: opts.request_trailer_mode().into(),
					response_trailer_mode: opts.response_trailer_mode().into(),
					allow_mode_override: opts.allow_mode_override,
				})
				.unwrap_or_default();
			fn to_cel_attrs(
				diagnostics: &mut Diagnostics,
				context: &str,
				attrs: &HashMap<String, String>,
			) -> Option<HashMap<String, Arc<cel::Expression>>> {
				if attrs.is_empty() {
					None
				} else {
					Some(
						attrs
							.iter()
							.map(|(k, v)| {
								(
									k.clone(),
									permissive_cel_expression_arc(diagnostics, format!("{context}.{k}"), v),
								)
							})
							.collect(),
					)
				}
			}
			TrafficPolicy::ExtProc(RequestPolicy::single(http::ext_proc::ExtProc {
				target: SimpleBackendReferenceWithPolicies {
					target: Arc::new(target),
					policies,
				},
				failure_mode,
				request_attributes: to_cel_attrs(
					diagnostics,
					"traffic.extProc.requestAttributes",
					&ep.request_attributes,
				),
				response_attributes: to_cel_attrs(
					diagnostics,
					"traffic.extProc.responseAttributes",
					&ep.response_attributes,
				),
				metadata_context: if ep.metadata_context.is_empty() {
					None
				} else {
					Some(
						ep.metadata_context
							.iter()
							.fold(HashMap::new(), |mut meta, (namespace, data)| {
								meta.insert(
									namespace.to_string(),
									data
										.context
										.iter()
										.map(|(k, v)| {
											(
												k.clone(),
												permissive_cel_expression_arc(
													diagnostics,
													format!("traffic.extProc.metadataContext.{namespace}.{k}"),
													v,
												),
											)
										})
										.collect(),
								);
								meta
							}),
					)
				},
				processing_options,
			}))
		},
		Some(tps::Kind::RequestHeaderModifier(rhm)) => {
			TrafficPolicy::RequestHeaderModifier(RequestPolicy::single(header_modifier_from_proto(rhm)))
		},
		Some(tps::Kind::ResponseHeaderModifier(rhm)) => {
			TrafficPolicy::ResponseHeaderModifier(RequestPolicy::single(header_modifier_from_proto(rhm)))
		},
		Some(tps::Kind::RequestRedirect(rr)) => {
			TrafficPolicy::RequestRedirect(RequestPolicy::single(request_redirect_from_proto(rr)?))
		},
		Some(tps::Kind::UrlRewrite(ur)) => {
			TrafficPolicy::UrlRewrite(RequestPolicy::single(ur.try_into()?))
		},
		Some(tps::Kind::RequestMirror(m)) => {
			let mirrors = request_mirrors_from_proto(m);
			TrafficPolicy::RequestMirror(mirrors)
		},
		Some(tps::Kind::DirectResponse(dr)) => {
			let dr = http::filters::DirectResponse {
				body: bytes::Bytes::copy_from_slice(&dr.body),
				body_expression: (!dr.body_expression.is_empty()).then(|| {
					Arc::new(permissive_cel_expression(
						diagnostics,
						"direct response body",
						dr.body_expression.clone(),
					))
				}),
				headers: dr
					.headers
					.iter()
					.map(|h| {
						Ok((
							HeaderName::try_from(h.name.as_str())?,
							Arc::new(permissive_cel_expression(
								diagnostics,
								format!("direct response header {}", h.name),
								h.expression.clone(),
							)),
						))
					})
					.collect::<Result<_, ProtoError>>()?,
				status: StatusCode::from_u16(dr.status as u16)?,
			};
			dr.validate()
				.map_err(|e| ProtoError::Generic(e.to_string()))?;
			TrafficPolicy::DirectResponse(RequestPolicy::single(dr))
		},
		Some(tps::Kind::Cors(c)) => TrafficPolicy::CORS(RequestPolicy::single(
			http::cors::Cors::try_from(http::cors::CorsSerde {
				allow_credentials: c.allow_credentials,
				allow_headers: c.allow_headers.clone(),
				allow_methods: c.allow_methods.clone(),
				allow_origins: c.allow_origins.clone(),
				expose_headers: c.expose_headers.clone(),
				max_age: c.max_age.as_ref().map(|d| (*d).try_into()).transpose()?,
			})
			.map_err(|e| ProtoError::Generic(e.to_string()))?,
		)),
		Some(tps::Kind::Oidc(oidc)) => TrafficPolicy::Oidc(RequestPolicy::single(
			match oidc_from_proto(oidc, oidc_cookie_encoder) {
				Ok(policy) => http::oidc::OidcAuthentication::Valid(Box::new(policy)),
				Err(e) => {
					diagnostics.add_warning(format!("oidc policy rejects all requests: {e}"));
					http::oidc::OidcAuthentication::Invalid {
						reason: e.to_string(),
					}
				},
			},
		)),
		Some(tps::Kind::BasicAuth(ba)) => {
			let mode = match tps::basic_authentication::Mode::try_from(ba.mode)
				.map_err(|_| ProtoError::EnumParse("invalid Basic Auth mode".to_string()))?
			{
				tps::basic_authentication::Mode::Strict => http::basicauth::Mode::Strict,
				tps::basic_authentication::Mode::Optional => http::basicauth::Mode::Optional,
			};
			TrafficPolicy::BasicAuth(RequestPolicy::single(
				http::basicauth::BasicAuthentication::new(
					&ba.htpasswd_content,
					ba.realm.clone(),
					mode,
					authorization_location(
						diagnostics,
						"basicAuthentication.authorizationLocation.expression",
						ba.authorization_location.as_ref(),
						http::auth::AuthorizationLocation::basic_header(),
					)?,
				),
			))
		},
		Some(tps::Kind::ApiKeyAuth(ba)) => {
			let mode = match tps::api_key::Mode::try_from(ba.mode)
				.map_err(|_| ProtoError::EnumParse("invalid API Key mode".to_string()))?
			{
				tps::api_key::Mode::Strict => http::apikey::Mode::Strict,
				tps::api_key::Mode::Optional => http::apikey::Mode::Optional,
				tps::api_key::Mode::Permissive => http::apikey::Mode::Permissive,
			};
			let keys = ba
				.api_keys
				.iter()
				.map(|u| {
					let meta = u
						.metadata
						.as_ref()
						.map(serde_json::to_value)
						.transpose()?
						.unwrap_or_default();
					let key = match (u.key.is_empty(), u.key_hash.is_empty()) {
						(false, true) => http::apikey::APIKey::new(u.key.clone()).sha256(),
						(true, false) => {
							http::apikey::APIKeyHash::parse(&u.key_hash).map_err(ProtoError::Generic)?
						},
						_ => {
							return Err(ProtoError::Generic(
								"exactly one of API key or keyHash must be set".to_string(),
							));
						},
					};
					Ok::<_, ProtoError>((
						key,
						http::apikey::APIKeyPolicy {
							metadata: meta,
							allowed_models: Default::default(),
							budgets: None,
						},
					))
				})
				.collect::<Result<Vec<_>, _>>()?;
			TrafficPolicy::APIKey(RequestPolicy::single(http::apikey::APIKeyAuthentication {
				users: Arc::new(keys.into_iter().collect()),
				globals: Default::default(),
				mode,
				location: authorization_location(
					diagnostics,
					"apiKeyAuthentication.authorizationLocation.expression",
					ba.authorization_location.as_ref(),
					http::auth::AuthorizationLocation::bearer_header(),
				)?,
			}))
		},
		Some(tps::Kind::HostRewrite(hr)) => {
			let mode = tps::host_rewrite::Mode::try_from(hr.mode)?;
			TrafficPolicy::HostRewrite(match mode {
				Mode::None => agent::HostRedirectOverride::None,
				Mode::Auto => agent::HostRedirectOverride::Auto,
			})
		},
		Some(tps::Kind::Buffer(buffer)) => {
			use proto::agent::traffic_policy_spec::buffer;

			let to_body = |b: Option<proto::agent::traffic_policy_spec::buffer::BufferBody>| {
				b.map(|bb| BufferBody {
					max_bytes: bb.max_bytes.map(|v| v as usize),
					failure_mode: match buffer::FailureMode::try_from(bb.failure_mode) {
						Ok(buffer::FailureMode::FailOpen) => http::buffer::FailureMode::FailOpen,
						_ => http::buffer::FailureMode::FailClosed,
					},
				})
			};
			TrafficPolicy::Buffer(RequestPolicy::single(http::buffer::Buffer {
				request: to_body(buffer.request),
				response: to_body(buffer.response),
			}))
		},
		Some(tps::Kind::Compression(compression)) => {
			use proto::agent::traffic_policy_spec::compression::Algorithm;

			use crate::http::compression::CompressionAlgorithm;

			let algorithms = |values: &[i32]| -> Result<Vec<_>, ProtoError> {
				if values.is_empty() {
					return Err(ProtoError::Generic(
						"compression algorithms must not be empty".to_string(),
					));
				}
				values
					.iter()
					.map(|v| {
						Ok(match Algorithm::try_from(*v)? {
							Algorithm::Gzip => CompressionAlgorithm::Gzip,
							Algorithm::Brotli => CompressionAlgorithm::Brotli,
							Algorithm::Deflate => CompressionAlgorithm::Deflate,
							Algorithm::Zstd => CompressionAlgorithm::Zstd,
						})
					})
					.collect()
			};
			TrafficPolicy::Compression(RequestPolicy::single(http::compression::Compression {
				response: compression
					.response
					.as_ref()
					.map(|r| -> Result<_, ProtoError> {
						Ok(http::compression::CompressionResponse {
							compress: r
								.compress
								.as_ref()
								.map(|c| -> Result<_, ProtoError> {
									Ok(http::compression::ResponseCompression {
										algorithms: algorithms(&c.algorithms)?,
									})
								})
								.transpose()?,
						})
					})
					.transpose()?,
				request: compression
					.request
					.as_ref()
					.map(|r| -> Result<_, ProtoError> {
						Ok(http::compression::CompressionRequest {
							decompress: r
								.decompress
								.as_ref()
								.map(|d| -> Result<_, ProtoError> {
									Ok(http::compression::RequestDecompression {
										algorithms: algorithms(&d.algorithms)?,
									})
								})
								.transpose()?,
						})
					})
					.transpose()?,
			}))
		},
		None => return Err(ProtoError::MissingRequiredField),
	})
}

pub(crate) fn backend_policies_from_proto(
	policies: &[proto::agent::BackendPolicySpec],
	diagnostics: &mut Diagnostics,
) -> Result<Vec<BackendTrafficPolicy>, ProtoError> {
	policies
		.iter()
		.map(|policy| backend_policy_from_proto(policy, diagnostics))
		.collect()
}

fn external_auth_from_proto(
	ea: &proto::agent::traffic_policy_spec::ExternalAuth,
	diagnostics: &mut Diagnostics,
) -> Result<http::ext_authz::ExtAuthz, ProtoError> {
	use proto::agent::traffic_policy_spec::external_auth;

	let target = resolve_simple_reference(ea.target.as_ref());
	let failure_mode = match external_auth::FailureMode::try_from(ea.failure_mode) {
		Ok(external_auth::FailureMode::Allow) => http::ext_authz::FailureMode::Allow,
		Ok(external_auth::FailureMode::Deny) => http::ext_authz::FailureMode::Deny,
		Ok(external_auth::FailureMode::DenyWithStatus) => {
			let status = ea.status_on_error.unwrap_or(403) as u16;
			http::ext_authz::FailureMode::DenyWithStatus(status)
		},
		_ => http::ext_authz::FailureMode::Deny,
	};
	let include_request_body =
		ea.include_request_body
			.as_ref()
			.map(|body_opts| http::ext_authz::BodyOptions {
				max_request_bytes: body_opts.max_request_bytes,
				allow_partial_message: body_opts.allow_partial_message,
				pack_as_bytes: body_opts.pack_as_bytes,
			});
	let cache = ea
		.cache
		.as_ref()
		.map(|cache| {
			let key: Vec<_> = cache
				.key
				.iter()
				.map(|expr| permissive_cel_expression_arc(diagnostics, "traffic.extAuthz.cache.key", expr))
				.collect();
			if key.is_empty() {
				return Err(ProtoError::Generic(
					"traffic.extAuthz.cache.key must contain at least one expression".to_string(),
				));
			}
			if cache.ttl.is_empty() {
				return Err(ProtoError::MissingRequiredField);
			}
			let ttl =
				permissive_cel_expression_arc(diagnostics, "traffic.extAuthz.cache.ttl", &cache.ttl);
			let max_entries = http::ext_authz::effective_cache_entries(cache.max_entries as usize);
			Ok::<_, ProtoError>(http::ext_authz::CacheConfig {
				key,
				ttl,
				max_entries,
			})
		})
		.transpose()?;
	let protocol =
		match ea
			.protocol
			.as_ref()
			.ok_or(ProtoError::MissingRequiredField)?
		{
			external_auth::Protocol::Grpc(g) => {
				let metadata: HashMap<_, _> = g
					.metadata
					.iter()
					.map(|(k, v)| {
						let ve = permissive_cel_expression_arc(
							diagnostics,
							format!("traffic.extAuthz.grpc.metadata.{k}"),
							v,
						);
						Ok::<_, ProtoError>((k.to_owned(), ve))
					})
					.collect::<Result<_, _>>()?;
				http::ext_authz::Protocol::Grpc {
					context: Some(g.context.clone()),
					metadata: if metadata.is_empty() {
						None
					} else {
						Some(metadata)
					},
				}
			},
			external_auth::Protocol::Http(h) => http::ext_authz::Protocol::Http {
				path: h.path.as_ref().map(|expr| {
					permissive_cel_expression_arc(diagnostics, "traffic.extAuthz.http.path", expr)
				}),
				redirect: h.redirect.as_ref().map(|expr| {
					permissive_cel_expression_arc(diagnostics, "traffic.extAuthz.http.redirect", expr)
				}),
				body: h.body.as_ref().map(|expr| {
					permissive_cel_expression_arc(diagnostics, "traffic.extAuthz.http.body", expr)
				}),
				include_response_headers: h
					.include_response_headers
					.iter()
					.map(|k| HeaderName::try_from(k.as_str()))
					.collect::<Result<_, _>>()?,
				add_request_headers: h
					.add_request_headers
					.iter()
					.map(|(k, v)| {
						let tk = HeaderOrPseudo::try_from(k.as_str())?;
						let tv = permissive_cel_expression_arc(
							diagnostics,
							format!("traffic.extAuthz.http.addRequestHeaders.{k}"),
							v.as_str(),
						);
						Ok::<_, anyhow::Error>((tk, tv))
					})
					.collect::<Result<_, _>>()
					.map_err(|e| ProtoError::Generic(e.to_string()))?,
				metadata: h
					.metadata
					.iter()
					.map(|(k, v)| {
						let ve = permissive_cel_expression(
							diagnostics,
							format!("traffic.extAuthz.http.metadata.{k}"),
							v,
						)
						.without_response_attributes();
						Ok::<_, ProtoError>((k.to_owned(), Arc::new(ve)))
					})
					.collect::<Result<_, _>>()?,
			},
		};
	let cache_store = cache
		.as_ref()
		.map(|cache| crate::http::expiring_cache::ExpiringCache::new(cache.max_entries))
		.unwrap_or_else(crate::http::ext_authz::default_cache_store);
	let policies = retryable_backend_policies_from_proto(&ea.inline_policies, diagnostics, false)?;
	let ext_authz = http::ext_authz::ExtAuthz {
		protocol,
		target: RetryableBackend {
			target: Arc::new(target),
			policies,
		},
		failure_mode,
		include_request_headers: ea
			.include_request_headers
			.iter()
			.filter_map(
				|s| match crate::http::HeaderOrPseudo::try_from(s.as_str()) {
					Ok(h) => Some(h),
					Err(_) => {
						diagnostics.add_warning(format!(
							"invalid header in extauth include_request_headers; skipping: {s}"
						));
						None
					},
				},
			)
			.collect(),
		include_request_body,
		cache,
		cache_store,
	};
	ext_authz
		.validate()
		.map_err(|e| ProtoError::Generic(e.to_string()))?;
	Ok(ext_authz)
}

fn convert_duration(d: prost_types::Duration) -> Duration {
	// Proto duration fields are signed,
	// but the standard duration type only represents positive spans of time.
	// Clamp negative components at zero to avoid unexpected behaviors.
	let secs = d.seconds.max(0) as u64;
	let nanos = d.nanos.max(0) as u32;
	Duration::new(secs, nanos)
}

fn convert_jwt_sign_ttl(ttl: Option<prost_types::Duration>) -> Result<Option<Duration>, String> {
	const PROTOBUF_DURATION_MAX_SECONDS: i64 = 315_576_000_000;

	ttl
		.map(|ttl| {
			if ttl.seconds < 0 || ttl.nanos < 0 {
				return Err("jwtSign ttl must not be negative".to_string());
			}
			if ttl.seconds > PROTOBUF_DURATION_MAX_SECONDS || ttl.nanos >= 1_000_000_000 {
				return Err("jwtSign ttl is not a valid protobuf duration".to_string());
			}
			Ok(Duration::new(ttl.seconds as u64, ttl.nanos as u32))
		})
		.transpose()
}

pub(crate) fn authorization_location(
	diagnostics: &mut Diagnostics,
	context: impl AsRef<str>,
	location: Option<&proto::agent::AuthorizationLocation>,
	default: http::auth::AuthorizationLocation,
) -> Result<http::auth::AuthorizationLocation, ProtoError> {
	use proto::agent::authorization_location::Kind;

	let Some(location) = location else {
		return Ok(default);
	};

	match location.kind.as_ref() {
		Some(Kind::Header(header)) => Ok(http::auth::AuthorizationLocation::Header {
			name: header.name.parse()?,
			prefix: header.prefix.clone().map(Into::into),
		}),
		Some(Kind::QueryParameter(query)) => Ok(http::auth::AuthorizationLocation::QueryParameter {
			name: query.name.clone().into(),
		}),
		Some(Kind::Cookie(cookie)) => Ok(http::auth::AuthorizationLocation::Cookie {
			name: cookie.name.clone().into(),
		}),
		Some(Kind::Expression(expression)) => Ok(http::auth::AuthorizationLocation::Expression(
			permissive_cel_expression_arc(diagnostics, context, expression),
		)),
		None => Ok(default),
	}
}

/// Like [`authorization_location`], but returns `None` when the proto field is absent,
/// preserving the distinction between "not set" (default) and "explicitly configured".
pub(crate) fn optional_authorization_location(
	location: Option<&proto::agent::AuthorizationLocation>,
) -> Result<Option<http::auth::AuthorizationLocation>, ProtoError> {
	use proto::agent::authorization_location::Kind;

	let Some(location) = location else {
		return Ok(None);
	};

	match location.kind.as_ref() {
		Some(Kind::Header(header)) => Ok(Some(http::auth::AuthorizationLocation::Header {
			name: header.name.parse()?,
			prefix: header.prefix.clone().map(Into::into),
		})),
		Some(Kind::QueryParameter(query)) => {
			Ok(Some(http::auth::AuthorizationLocation::QueryParameter {
				name: query.name.clone().into(),
			}))
		},
		Some(Kind::Cookie(cookie)) => Ok(Some(http::auth::AuthorizationLocation::Cookie {
			name: cookie.name.clone().into(),
		})),
		Some(Kind::Expression(_)) => Err(ProtoError::Generic(
			"expression auth location is only supported for credential extraction".to_string(),
		)),
		None => Ok(None),
	}
}

fn frontend_policy_from_proto(
	spec: &proto::agent::FrontendPolicySpec,
	diagnostics: &mut Diagnostics,
) -> Result<FrontendPolicy, ProtoError> {
	use crate::types::frontend;
	use crate::types::proto::agent::frontend_policy_spec as fps;

	let map_tls_version = |raw: Option<i32>| {
		raw.and_then(
			|raw| match proto::agent::tls_config::TlsVersion::try_from(raw).ok() {
				Some(proto::agent::tls_config::TlsVersion::TlsV12) => Some(frontend::TLSVersion::TLS_V1_2),
				Some(proto::agent::tls_config::TlsVersion::TlsV13) => Some(frontend::TLSVersion::TLS_V1_3),
				_ => None,
			},
		)
	};

	Ok(match &spec.kind {
		Some(fps::Kind::Http(h)) => {
			use fps::http::Normalize;
			use frontend::PathNormalization;

			let http = frontend::HTTP {
				max_buffer_size: h.max_buffer_size.map(|v| v as usize),
				http1_max_headers: h.http1_max_headers.map(|v| v as usize),
				http1_idle_timeout: h
					.http1_idle_timeout
					.map(convert_duration)
					.unwrap_or_else(crate::defaults::http1_idle_timeout),
				http1_header_case: HttpHeaderCase::try_from(h.http1_header_case).map(|header_case| {
					match header_case {
						HttpHeaderCase::Lowercase => frontend::HTTPHeaderCase::Lowercase,
						HttpHeaderCase::Preserve => frontend::HTTPHeaderCase::Preserve,
					}
				})?,
				http2_window_size: h.http2_window_size,
				http2_connection_window_size: h.http2_connection_window_size,
				http2_frame_size: h.http2_frame_size,
				http2_max_header_size: h.http2_max_header_size,
				http2_keepalive_interval: h.http2_keepalive_interval.map(convert_duration),
				http2_keepalive_timeout: h.http2_keepalive_timeout.map(convert_duration),
				max_connection_duration: h.max_connection_duration.map(convert_duration),
				max_concurrent_requests: h
					.max_concurrent_requests
					.and_then(std::num::NonZeroU32::new),
				normalize: h
					.normalize
					.iter()
					.map(|raw| match Normalize::try_from(*raw) {
						Ok(Normalize::MergeSlash) => Ok(PathNormalization::MergeSlash),
						Ok(Normalize::DotSegment) => Ok(PathNormalization::DotSegment),
						Ok(Normalize::DecodeUnreserved) => Ok(PathNormalization::DecodeUnreserved),
						Ok(Normalize::RejectEscapedSlash) => Ok(PathNormalization::RejectEscapedSlash),
						Ok(Normalize::UnescapeSlash) => Ok(PathNormalization::UnescapeSlash),
						Ok(Normalize::Unspecified) | Err(_) => Err(ProtoError::EnumParse(format!(
							"invalid path normalization: {raw}"
						))),
					})
					.collect::<Result<_, _>>()?,
			};
			http
				.validate()
				.map_err(|e| ProtoError::Generic(e.to_string()))?;
			FrontendPolicy::HTTP(http)
		},
		Some(fps::Kind::Tls(t)) => {
			let cipher_suites = convert_tls_cipher_suites(&t.cipher_suites, diagnostics);
			let key_exchange_groups =
				convert_tls_key_exchange_groups(&t.key_exchange_groups, diagnostics);
			// The TLS config is built lazily on the first handshake, so report an unusable selection here.
			if let Err(e) = crate::transport::tls::provider_with_options_validated(
				cipher_suites.as_deref().unwrap_or_default(),
				key_exchange_groups.as_deref().unwrap_or_default(),
			) {
				diagnostics.add_warning(format!(
					"invalid frontend TLS policy, TLS handshakes will fail: {e}"
				));
			}
			FrontendPolicy::TLS(frontend::TLS {
				handshake_timeout: t
					.handshake_timeout
					.map(convert_duration)
					.unwrap_or_else(crate::defaults::tls_handshake_timeout),
				alpn: t
					.alpn
					.as_ref()
					.map(|t| t.protocols.iter().map(|s| s.as_bytes().to_vec()).collect()),
				min_version: map_tls_version(t.min_version),
				max_version: map_tls_version(t.max_version),
				cipher_suites,
				key_exchange_groups,
			})
		},
		Some(fps::Kind::Tcp(t)) => FrontendPolicy::TCP(frontend::TCP {
			keepalives: t
				.keepalives
				.as_ref()
				.map(types::agent::KeepaliveConfig::from),
			max_connections: t.max_connections.and_then(std::num::NonZeroU32::new),
		}),
		Some(fps::Kind::NetworkAuthorization(rbac)) => {
			let mut allow_exprs = Vec::new();
			for allow_rule in &rbac.allow {
				allow_exprs.push(permissive_cel_expression_arc(
					diagnostics,
					"frontend.networkAuthorization.allow",
					allow_rule,
				));
			}

			let mut deny_exprs = Vec::new();
			for deny_rule in &rbac.deny {
				deny_exprs.push(permissive_cel_expression_arc(
					diagnostics,
					"frontend.networkAuthorization.deny",
					deny_rule,
				));
			}

			let mut require_exprs = Vec::new();
			for require_rule in &rbac.require {
				require_exprs.push(permissive_cel_expression_arc(
					diagnostics,
					"frontend.networkAuthorization.require",
					require_rule,
				));
			}

			let policy_set = authorization::PolicySet::new(allow_exprs, deny_exprs, require_exprs);
			FrontendPolicy::NetworkAuthorization(frontend::NetworkAuthorization(
				authorization::RuleSet::new(policy_set),
			))
		},
		Some(fps::Kind::ProxyProtocol(p)) => {
			let version =
				match crate::types::proto::agent::frontend_policy_spec::proxy_protocol::Version::try_from(
					p.version,
				) {
					Ok(crate::types::proto::agent::frontend_policy_spec::proxy_protocol::Version::V1) => {
						frontend::ProxyVersion::V1
					},
					Ok(crate::types::proto::agent::frontend_policy_spec::proxy_protocol::Version::All) => {
						frontend::ProxyVersion::All
					},
					_ => frontend::ProxyVersion::V2,
				};
			let mode =
				match crate::types::proto::agent::frontend_policy_spec::proxy_protocol::Mode::try_from(
					p.mode,
				) {
					Ok(crate::types::proto::agent::frontend_policy_spec::proxy_protocol::Mode::Optional) => {
						frontend::ProxyMode::Optional
					},
					_ => frontend::ProxyMode::Strict,
				};
			FrontendPolicy::Proxy(frontend::Proxy { version, mode })
		},
		Some(fps::Kind::Connect(c)) => {
			let mode =
				match crate::types::proto::agent::frontend_policy_spec::connect::Mode::try_from(c.mode) {
					Ok(crate::types::proto::agent::frontend_policy_spec::connect::Mode::Route) => {
						frontend::ConnectMode::Route
					},
					Ok(crate::types::proto::agent::frontend_policy_spec::connect::Mode::Tunnel) => {
						frontend::ConnectMode::Tunnel
					},
					_ => frontend::ConnectMode::Deny,
				};
			FrontendPolicy::Connect(frontend::Connect { mode })
		},
		Some(fps::Kind::Logging(p)) => {
			let (add, rm) = p
				.fields
				.as_ref()
				.map(|f| {
					let add = f
						.add
						.iter()
						.map(|f| {
							let expr = permissive_cel_expression_arc(
								diagnostics,
								format!("frontend.logging.fields.add.{}", f.name),
								&f.expression,
							);
							Ok::<_, ProtoError>((f.name.clone(), expr))
						})
						.collect::<Result<Vec<_>, _>>()?;
					let rm = f.remove.clone();
					Ok::<_, ProtoError>((OrderedStringMap::from_iter(add), rm))
				})
				.transpose()?
				.unwrap_or_default();
			let otlp = p
				.otlp_access_log
				.as_ref()
				.map(|oal| -> Result<frontend::OtlpLoggingConfig, ProtoError> {
					let provider_backend = resolve_simple_reference(oal.provider_backend.as_ref());
					let policies =
						retryable_backend_policies_from_proto(&oal.inline_policies, diagnostics, false)?;
					let protocol = match fps::logging::otlp_access_log::Protocol::try_from(oal.protocol) {
						Ok(fps::logging::otlp_access_log::Protocol::Grpc) => {
							types::agent::TracingProtocol::Grpc
						},
						_ => types::agent::TracingProtocol::Http,
					};
					let path = oal.path.clone().unwrap_or_else(|| "/v1/logs".to_string());
					let fields = oal
						.fields
						.as_ref()
						.map(|f| {
							let add = f
								.add
								.iter()
								.map(|f| {
									let expr = permissive_cel_expression_arc(
										diagnostics,
										format!("frontend.logging.otlp.fields.add.{}", f.name),
										&f.expression,
									);
									Ok::<_, ProtoError>((f.name.clone(), expr))
								})
								.collect::<Result<Vec<_>, _>>()?;
							Ok::<_, ProtoError>(frontend::AccessLogFields {
								add: Arc::new(OrderedStringMap::from_iter(add)),
								remove: Arc::new(FzHashSet::new(f.remove.clone())),
							})
						})
						.transpose()?;
					Ok(frontend::OtlpLoggingConfig {
						target: RetryableBackend {
							target: Arc::new(provider_backend),
							policies,
						},
						export: oal
							.export
							.as_ref()
							.map(otlp_export_from_proto)
							.transpose()?,
						filter: oal.filter.as_ref().map(|expr| {
							permissive_cel_expression_arc(diagnostics, "frontend.logging.otlp.filter", expr)
						}),
						fields,
						protocol,
						path,
					})
				})
				.transpose()?;
			let preset = match fps::logging::Preset::try_from(p.preset) {
				Ok(fps::logging::Preset::Otel) => Some(frontend::AccessLogPreset::Otel),
				Ok(fps::logging::Preset::Unspecified) | Err(_) => None,
			};
			let mut logging_policy = frontend::LoggingPolicy {
				preset,
				filter: p
					.filter
					.as_ref()
					.map(|expr| permissive_cel_expression_arc(diagnostics, "frontend.logging.filter", expr)),
				add: Arc::new(add),
				remove: Arc::new(FzHashSet::new(rm)),
				otlp,
				database: None,
				access_log_policy: None,
			};
			logging_policy.init_access_log_policy();
			FrontendPolicy::AccessLog(logging_policy)
		},
		Some(fps::Kind::Tracing(t)) => {
			// Convert protobuf to TracingConfig
			let tracing_config = tracing_config_from_proto(t, diagnostics)?;

			// Prepare LoggingFields with the CEL attributes from TracingConfig
			let logging_fields = Arc::new(crate::telemetry::log::LoggingFields {
				remove: Arc::new(tracing_config.remove.iter().cloned().collect()),
				add: Arc::new(tracing_config.attributes.clone()),
			});

			FrontendPolicy::Tracing(Arc::new(types::agent::TracingPolicy {
				config: tracing_config,
				fields: logging_fields,
				tracer: once_cell::sync::OnceCell::new(),
			}))
		},
		Some(fps::Kind::Metrics(m)) => {
			let add = m
				.fields
				.as_ref()
				.map(|f| {
					f.add
						.iter()
						.map(|field| {
							let expr = permissive_cel_expression_arc(
								diagnostics,
								format!("frontend.metrics.fields.add.{}", field.name),
								&field.expression,
							);
							Ok::<_, ProtoError>((field.name.clone(), expr))
						})
						.collect::<Result<Vec<_>, _>>()
						.map(OrderedStringMap::from_iter)
				})
				.transpose()?
				.unwrap_or_default();
			FrontendPolicy::Metrics(frontend::MetricsFieldsPolicy { add: Arc::new(add) })
		},
		None => return Err(ProtoError::MissingRequiredField),
	})
}

fn tracing_config_from_proto(
	t: &proto::agent::frontend_policy_spec::Tracing,
	diagnostics: &mut Diagnostics,
) -> Result<types::agent::TracingConfig, ProtoError> {
	let provider_backend = resolve_simple_reference(t.provider_backend.as_ref());
	let policies = retryable_backend_policies_from_proto(&t.inline_policies, diagnostics, false)?;

	let attributes: OrderedStringMap<Arc<cel::Expression>> = t
		.attributes
		.iter()
		.map(|a| {
			(
				a.name.clone(),
				permissive_cel_expression_arc(
					diagnostics,
					format!("frontend.tracing.attributes.{}", a.name),
					&a.value,
				),
			)
		})
		.collect();

	let resources: OrderedStringMap<Arc<cel::Expression>> = t
		.resources
		.iter()
		.map(|a| {
			(
				a.name.clone(),
				permissive_cel_expression_arc(
					diagnostics,
					format!("frontend.tracing.resources.{}", a.name),
					&a.value,
				),
			)
		})
		.collect();

	// Optional per-policy sampling overrides
	let random_sampling = t
		.random_sampling
		.as_ref()
		.map(|s| permissive_cel_expression_arc(diagnostics, "frontend.tracing.randomSampling", s));
	let client_sampling = t
		.client_sampling
		.as_ref()
		.map(|s| permissive_cel_expression_arc(diagnostics, "frontend.tracing.clientSampling", s));
	let parent_not_sampled = t
		.parent_not_sampled
		.as_ref()
		.map(|s| permissive_cel_expression_arc(diagnostics, "frontend.tracing.parentNotSampled", s));
	let filter = t
		.filter
		.as_ref()
		.map(|s| permissive_cel_expression_arc(diagnostics, "frontend.tracing.filter", s));

	let path = t.path.clone().unwrap_or_else(|| "/v1/traces".to_string());

	let protocol =
		match crate::types::proto::agent::frontend_policy_spec::tracing::Protocol::try_from(t.protocol)
		{
			Ok(crate::types::proto::agent::frontend_policy_spec::tracing::Protocol::Grpc) => {
				types::agent::TracingProtocol::Grpc
			},
			_ => types::agent::TracingProtocol::Http,
		};

	Ok(types::agent::TracingConfig {
		target: RetryableBackend {
			target: Arc::new(provider_backend),
			policies,
		},
		export: t.export.as_ref().map(otlp_export_from_proto).transpose()?,
		attributes,
		resources,
		remove: t.remove.clone(),
		random_sampling,
		client_sampling,
		parent_not_sampled,
		filter,
		path,
		protocol,
	})
}

impl From<&proto::agent::KeepaliveConfig> for KeepaliveConfig {
	fn from(k: &proto::agent::KeepaliveConfig) -> Self {
		KeepaliveConfig {
			enabled: true,
			time: k
				.time
				.map(convert_duration)
				.unwrap_or_else(types::agent::defaults::keepalive_time),
			interval: k
				.interval
				.map(convert_duration)
				.unwrap_or_else(types::agent::defaults::keepalive_interval),
			retries: k
				.retries
				.unwrap_or_else(types::agent::defaults::keepalive_retries),
		}
	}
}

impl TryFrom<&proto::agent::UrlRewrite> for http::filters::UrlRewrite {
	type Error = ProtoError;
	fn try_from(ur: &proto::agent::UrlRewrite) -> Result<Self, Self::Error> {
		Ok(http::filters::UrlRewrite {
			authority: default_as_none(ur.host.as_str())
				.map(|h| h.try_into().map(HostRedirect::Host))
				.transpose()?,
			path: match &ur.path {
				Some(proto::agent::url_rewrite::Path::Full(f)) => Some(PathRedirect::Full(strng::new(f))),
				Some(proto::agent::url_rewrite::Path::Prefix(p)) => {
					Some(PathRedirect::Prefix(strng::new(p)))
				},
				None => None,
			},
		})
	}
}

fn policy_target_from_proto(t: &proto::agent::PolicyTarget) -> Result<PolicyTarget, ProtoError> {
	use crate::types::proto::agent::policy_target as tgt;
	match t.kind.as_ref() {
		Some(tgt::Kind::Gateway(g)) => Ok(PolicyTarget::Gateway(ListenerTarget {
			gateway_name: strng::new(&g.name),
			gateway_namespace: strng::new(&g.namespace),
			listener_name: g.listener.as_ref().map(Into::into),
			port: g
				.port
				.map(|p| {
					u16::try_from(p)
						.map_err(|_| ProtoError::Generic(format!("gateway target port out of range: {p}")))
				})
				.transpose()?,
		})),
		Some(tgt::Kind::Route(r)) => Ok(PolicyTarget::Route(RouteTarget {
			name: strng::new(&r.name),
			namespace: strng::new(&r.namespace),
			rule_name: r.route_rule.as_ref().map(Into::into),
			kind: (!r.kind.is_empty()).then(|| strng::new(&r.kind)),
		})),
		Some(tgt::Kind::Backend(b)) => Ok(PolicyTarget::Backend(BackendTarget::Backend {
			name: strng::new(&b.name),
			namespace: strng::new(&b.namespace),
			section: b.section.as_ref().map(Into::into),
			kind: b.kind.as_ref().map(Into::into),
		})),
		Some(tgt::Kind::Service(s)) => Ok(PolicyTarget::Backend(BackendTarget::Service {
			hostname: strng::new(&s.hostname),
			namespace: strng::new(&s.namespace),
			port: s.port.map(|p| p as u16),
		})),
		Some(tgt::Kind::ListenerSet(ls)) => Ok(PolicyTarget::ListenerSet(ListenerSetTarget {
			name: strng::new(&ls.name),
			namespace: strng::new(&ls.namespace),
			section: ls.section.as_deref().map(strng::new),
		})),
		None => Err(ProtoError::MissingRequiredField),
	}
}

pub(crate) fn targeted_policy_from_proto(
	p: &proto::agent::Policy,
	oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
	diagnostics: &mut Diagnostics,
) -> Result<TargetedPolicy, ProtoError> {
	use crate::types::proto::agent::policy as pol;

	let target = p
		.target
		.as_ref()
		.ok_or(ProtoError::MissingRequiredField)
		.and_then(policy_target_from_proto)?;

	let policy = match &p.kind {
		Some(pol::Kind::Traffic(spec)) => PolicyType::Traffic(phased_traffic_policy_from_proto(
			spec,
			oidc_cookie_encoder,
			diagnostics,
		)?),
		Some(pol::Kind::Backend(spec)) => {
			PolicyType::Backend(backend_policy_from_proto(spec, diagnostics)?)
		},
		Some(pol::Kind::Frontend(spec)) => {
			PolicyType::Frontend(frontend_policy_from_proto(spec, diagnostics)?)
		},
		Some(pol::Kind::Conditional(cond)) => {
			conditional_policy_from_proto(cond, oidc_cookie_encoder, diagnostics)?
		},
		None => return Err(ProtoError::MissingRequiredField),
	};

	// section-level MCP policies are expressable via proto but blocked by CRDs
	// drop and warn here
	if let PolicyTarget::Backend(BackendTarget::Backend {
		section: Some(section),
		..
	}) = &target
		&& let PolicyType::Backend(bp) = &policy
		&& let Some(kind) = match bp {
			BackendTrafficPolicy::McpAuthorization(_) => Some("mcpAuthorization"),
			BackendTrafficPolicy::McpAuthentication(_) => Some("mcpAuthentication"),
			BackendTrafficPolicy::McpGuardrails(_) => Some("mcpGuardrails"),
			_ => None,
		} {
		return Err(ProtoError::Generic(format!(
			"{kind} applies to the whole MCP backend and cannot target section {section}",
		)));
	}

	Ok(TargetedPolicy {
		key: strng::new(&p.key),
		name: p.name.as_ref().map(Into::into),
		target,
		creation_timestamp: p.creation_timestamp,
		inheritance: policy_inheritance_from_proto(p.inheritance),
		policy,
	})
}

fn policy_inheritance_from_proto(inheritance: i32) -> PolicyInheritance {
	match proto::agent::policy::Inheritance::try_from(inheritance) {
		Ok(proto::agent::policy::Inheritance::Override) => PolicyInheritance::Override,
		_ => PolicyInheritance::Default,
	}
}

fn conditional_policy_from_proto(
	cond: &proto::agent::ConditionalPolicies,
	oidc_cookie_encoder: Option<&http::sessionpersistence::Encoder>,
	diagnostics: &mut Diagnostics,
) -> Result<PolicyType, ProtoError> {
	use crate::types::proto::agent::conditional_policy as cp;

	let mut traffic = Vec::new();
	let mut expected_shape: Option<(&'static str, PolicyPhase)> = None;
	for policy in &cond.policies {
		let Some(kind) = &policy.kind else {
			return Err(ProtoError::MissingRequiredField);
		};
		match kind {
			cp::Kind::Traffic(spec) => {
				let traffic_policy =
					phased_traffic_policy_from_proto(spec, oidc_cookie_encoder, diagnostics)?;
				let policy_kind = traffic_policy_kind_name(&traffic_policy.policy);
				let policy_phase = traffic_policy.phase;
				if let Some((expected_kind, expected_phase)) = expected_shape {
					if expected_kind != policy_kind {
						return Err(ProtoError::Generic(format!(
							"conditional policies must all have the same traffic policy kind; found {policy_kind}, expected {expected_kind}",
						)));
					}
					if expected_phase != policy_phase {
						return Err(ProtoError::Generic(format!(
							"conditional policies must all have the same traffic policy phase; found {policy_phase:?}, expected {expected_phase:?}",
						)));
					}
				} else {
					expected_shape = Some((policy_kind, policy_phase));
				}
				let condition = policy.condition.as_deref().map(|condition| {
					permissive_cel_expression_arc(diagnostics, "policy.conditional.condition", condition)
				});
				traffic.push((condition, traffic_policy));
			},
		}
	}

	if traffic.is_empty() {
		return Err(ProtoError::MissingRequiredField);
	}
	let Some((_, phase)) = expected_shape else {
		return Err(ProtoError::MissingRequiredField);
	};
	Ok(PolicyType::Traffic(PhasedTrafficPolicy {
		phase,
		policy: conditional_traffic_policy_to_policy(traffic)?,
	}))
}

fn conditional_traffic_policy_to_policy(
	policies: Vec<(Option<Arc<cel::Expression>>, PhasedTrafficPolicy)>,
) -> Result<TrafficPolicy, ProtoError> {
	macro_rules! build {
		($variant:ident) => {{
			let mut inners = Vec::with_capacity(policies.len());
			for (condition, policy) in policies {
				let TrafficPolicy::$variant(request_policy) = policy.policy else {
					return Err(ProtoError::Generic(
						"conditional policies must all have the same traffic policy kind".to_string(),
					));
				};
				inners.extend(
					request_policy
						.into_policy_inners()
						.into_iter()
						.map(|mut inner| {
							inner.condition = condition.clone();
							inner
						}),
				);
			}
			Ok(TrafficPolicy::$variant(RequestPolicy::from_policy_inners(
				inners,
			)))
		}};
	}

	// We can just check the type of the first one because we verified before they are all the same
	match &policies[0].1.policy {
		TrafficPolicy::ExtAuthz(_) => build!(ExtAuthz),
		TrafficPolicy::ExtProc(_) => build!(ExtProc),
		TrafficPolicy::LocalRateLimit(_) => build!(LocalRateLimit),
		TrafficPolicy::ConcurrencyLimit(_) => build!(ConcurrencyLimit),
		TrafficPolicy::RemoteRateLimit(_) => build!(RemoteRateLimit),
		TrafficPolicy::JwtAuth(_) => build!(JwtAuth),
		TrafficPolicy::Oidc(_) => build!(Oidc),
		TrafficPolicy::BasicAuth(_) => build!(BasicAuth),
		TrafficPolicy::APIKey(_) => build!(APIKey),
		TrafficPolicy::Transformation(_) => build!(Transformation),
		TrafficPolicy::Csrf(_) => build!(Csrf),
		TrafficPolicy::RequestHeaderModifier(_) => build!(RequestHeaderModifier),
		TrafficPolicy::ResponseHeaderModifier(_) => build!(ResponseHeaderModifier),
		TrafficPolicy::RequestRedirect(_) => build!(RequestRedirect),
		TrafficPolicy::UrlRewrite(_) => build!(UrlRewrite),
		TrafficPolicy::DirectResponse(_) => build!(DirectResponse),
		TrafficPolicy::CORS(_) => build!(CORS),
		TrafficPolicy::Buffer(_) => build!(Buffer),
		TrafficPolicy::Compression(_) => build!(Compression),
		other => Err(ProtoError::Generic(format!(
			"conditional traffic policy kind {} is not supported",
			traffic_policy_kind_name(other)
		))),
	}
}

fn traffic_policy_kind_name(policy: &TrafficPolicy) -> &'static str {
	match policy {
		TrafficPolicy::Timeout(_) => "timeout",
		TrafficPolicy::Retry(_) => "retry",
		TrafficPolicy::Delay(_) => "delay",
		TrafficPolicy::AI(_) => "ai",
		TrafficPolicy::Authorization(_) => "authorization",
		TrafficPolicy::RequireAuthentication(_) => "requireAuthentication",
		TrafficPolicy::LocalRateLimit(_) => "localRateLimit",
		TrafficPolicy::ConcurrencyLimit(_) => "concurrencyLimit",
		TrafficPolicy::RemoteRateLimit(_) => "remoteRateLimit",
		TrafficPolicy::ExtAuthz(_) => "extAuthz",
		TrafficPolicy::SubstrateEgress(_) => "substrateEgress",
		TrafficPolicy::SubstrateIngress(_) => "substrateIngress",
		TrafficPolicy::ExtProc(_) => "extProc",
		TrafficPolicy::JwtAuth(_) => "jwt",
		TrafficPolicy::Oidc(_) => "oidc",
		TrafficPolicy::BasicAuth(_) => "basicAuth",
		TrafficPolicy::APIKey(_) => "apiKey",
		TrafficPolicy::Transformation(_) => "transformation",
		TrafficPolicy::Csrf(_) => "csrf",
		TrafficPolicy::RequestHeaderModifier(_) => "requestHeaderModifier",
		TrafficPolicy::ResponseHeaderModifier(_) => "responseHeaderModifier",
		TrafficPolicy::RequestRedirect(_) => "requestRedirect",
		TrafficPolicy::UrlRewrite(_) => "urlRewrite",
		TrafficPolicy::HostRewrite(_) => "hostRewrite",
		TrafficPolicy::RequestMirror(_) => "requestMirror",
		TrafficPolicy::DirectResponse(_) => "directResponse",
		TrafficPolicy::Buffer(_) => "buffer",
		TrafficPolicy::Compression(_) => "compression",
		TrafficPolicy::CORS(_) => "cors",
	}
}

impl From<&proto::agent::ResourceName> for ResourceName {
	fn from(value: &proto::agent::ResourceName) -> Self {
		ResourceName {
			name: strng::new(&value.name),
			namespace: strng::new(&value.namespace),
			kind: value.kind.as_ref().map(Into::into),
		}
	}
}

impl From<&proto::agent::TypedResourceName> for TypedResourceName {
	fn from(value: &proto::agent::TypedResourceName) -> Self {
		TypedResourceName {
			name: strng::new(&value.name),
			namespace: strng::new(&value.namespace),
			kind: strng::new(&value.kind),
		}
	}
}

impl From<&proto::agent::RouteName> for RouteName {
	fn from(value: &proto::agent::RouteName) -> Self {
		RouteName {
			name: strng::new(&value.name),
			namespace: strng::new(&value.namespace),
			rule_name: value.rule_name.as_ref().map(Into::into),
			kind: (!value.kind.is_empty()).then(|| strng::new(&value.kind)),
		}
	}
}

impl From<&proto::agent::ListenerName> for ListenerName {
	fn from(value: &proto::agent::ListenerName) -> Self {
		ListenerName {
			gateway_name: strng::new(&value.gateway_name),
			gateway_namespace: strng::new(&value.gateway_namespace),
			listener_name: strng::new(&value.listener_name),
			listener_set: value.listener_set.as_ref().map(Into::into),
		}
	}
}

pub(crate) fn resolve_simple_reference(
	target: Option<&proto::agent::BackendReference>,
) -> SimpleBackendReference {
	let Some(target) = target else {
		return SimpleBackendReference::Invalid;
	};
	match target.kind.as_ref() {
		None => SimpleBackendReference::Invalid,
		Some(proto::agent::backend_reference::Kind::Service(svc)) => {
			let ns = NamespacedHostname {
				namespace: strng::new(&svc.namespace),
				hostname: strng::new(&svc.hostname),
			};
			SimpleBackendReference::Service {
				name: ns,
				port: target.port as u16,
			}
		},
		Some(proto::agent::backend_reference::Kind::Backend(name)) => {
			SimpleBackendReference::Backend(name.into())
		},
		Some(proto::agent::backend_reference::Kind::Inline(inline)) => {
			let Ok(port) = u16::try_from(inline.port) else {
				return SimpleBackendReference::Invalid;
			};
			if inline.hostname.is_empty() || port == 0 {
				return SimpleBackendReference::Invalid;
			}
			SimpleBackendReference::InlineBackend(Target::from((inline.hostname.as_str(), port)))
		},
	}
}

fn convert_message(
	m: &proto::agent::backend_policy_spec::ai::Message,
) -> llm::SimpleChatCompletionMessage {
	llm::SimpleChatCompletionMessage {
		role: strng::new(&m.role),
		content: strng::new(&m.content),
	}
}

fn convert_prompt_enrichment(
	prompts: &proto::agent::backend_policy_spec::ai::PromptEnrichment,
) -> llm::policy::PromptEnrichment {
	llm::policy::PromptEnrichment {
		append: prompts.append.iter().map(convert_message).collect(),
		prepend: prompts.prepend.iter().map(convert_message).collect(),
	}
}

fn convert_prompt_caching(
	pc: &proto::agent::backend_policy_spec::ai::PromptCaching,
) -> llm::policy::PromptCachingConfig {
	llm::policy::PromptCachingConfig {
		cache_system: pc.cache_system,
		cache_messages: pc.cache_messages,
		cache_tools: pc.cache_tools,
		min_tokens: pc.min_tokens.map(|t| t as usize),
		cache_message_offset: pc.cache_message_offset.unwrap_or(0) as usize,
	}
}

fn convert_reject_audit(action: i32) -> llm::policy::RejectAuditAction {
	if action == RejectAuditAction::Audit as i32 {
		llm::policy::RejectAuditAction::Audit
	} else {
		llm::policy::RejectAuditAction::Reject
	}
}

fn convert_guardrail_failure_mode(mode: i32) -> llm::policy::FailureMode {
	match proto::agent::backend_policy_spec::ai::webhook::FailureMode::try_from(mode) {
		Ok(proto::agent::backend_policy_spec::ai::webhook::FailureMode::FailOpen) => {
			llm::policy::FailureMode::FailOpen
		},
		// Default to FailClosed (proto default is FAIL_CLOSED = 0)
		_ => llm::policy::FailureMode::FailClosed,
	}
}

fn convert_azure_content_safety(
	acs: &proto::agent::backend_policy_spec::ai::AzureContentSafety,
	policies: RetryableBackendPolicies,
) -> llm::policy::AzureContentSafety {
	llm::policy::AzureContentSafety {
		endpoint: strng::new(&acs.endpoint),
		action: convert_reject_audit(acs.action),
		failure_mode: convert_guardrail_failure_mode(acs.failure_mode),
		policies,
		cached_azure_auth: Default::default(),
		analyze_text: acs
			.analyze_text
			.as_ref()
			.map(|at| llm::policy::AnalyzeTextConfig {
				severity_threshold: at.severity_threshold,
				category_thresholds: at.category_thresholds.as_ref().map(|ct| {
					llm::policy::CategoryThresholds {
						hate: ct.hate,
						self_harm: ct.self_harm,
						sexual: ct.sexual,
						violence: ct.violence,
					}
				}),
				api_version: at.api_version.as_ref().map(strng::new),
				blocklist_names: if at.blocklist_names.is_empty() {
					None
				} else {
					Some(at.blocklist_names.clone())
				},
				halt_on_blocklist_hit: at.halt_on_blocklist_hit,
			}),
		detect_jailbreak: acs
			.detect_jailbreak
			.as_ref()
			.map(|dj| llm::policy::DetectJailbreakConfig {
				api_version: dj.api_version.as_ref().map(strng::new),
			}),
	}
}

/// Converts a webhook guard. With `skip_invalid_policies`, an inline policy that fails to convert
/// is dropped instead of failing the whole webhook.
fn convert_webhook(
	w: &proto::agent::backend_policy_spec::ai::Webhook,
	diagnostics: &mut Diagnostics,
	skip_invalid_policies: bool,
) -> Result<llm::policy::Webhook, ProtoError> {
	let target = RetryableBackend {
		target: Arc::new(resolve_simple_reference(w.backend.as_ref())),
		policies: retryable_backend_policies_from_proto(
			&w.inline_policies,
			diagnostics,
			skip_invalid_policies,
		)?,
	};

	let forward_header_matches = convert_header_match(
		diagnostics,
		"backend.ai.webhook.forwardHeaderMatches",
		&w.forward_header_matches,
	)?;

	let failure_mode = convert_guardrail_failure_mode(w.failure_mode);

	let headers: Vec<(HeaderOrPseudo, Arc<cel::Expression>)> = w
		.headers
		.iter()
		.filter_map(|(k, v)| {
			let header = match HeaderOrPseudo::try_from(k.as_str()) {
				Ok(h) => h,
				Err(_) => {
					diagnostics.add_warning(format!(
						"skipping webhook header {k:?}: invalid header or pseudo-header name"
					));
					return None;
				},
			};
			let expr =
				permissive_cel_expression_arc(diagnostics, format!("backend.ai.webhook.headers.{k}"), v);
			Some((header, expr))
		})
		.collect();

	Ok(llm::policy::Webhook {
		target,
		headers,
		forward_header_matches,
		failure_mode,
		action: convert_reject_audit(w.action),
	})
}

fn convert_regex_rules(
	rr: &proto::agent::backend_policy_spec::ai::RegexRules,
	diagnostics: &mut Diagnostics,
) -> llm::policy::RegexRules {
	let action_kind = proto::agent::backend_policy_spec::ai::ActionKind::try_from(rr.action).ok();
	let action = match action_kind {
		Some(ActionKind::ActionUnspecified) | Some(ActionKind::Mask) | None => {
			llm::policy::Action::Mask
		},
		Some(ActionKind::Reject) => llm::policy::Action::Reject,
		Some(ActionKind::Audit) => llm::policy::Action::Audit,
	};
	let rules: Vec<llm::policy::RegexRule> = rr
		.rules
		.iter()
		.filter_map(|r| match &r.kind {
			Some(proto::agent::backend_policy_spec::ai::regex_rule::Kind::Builtin(b)) => {
				match proto::agent::backend_policy_spec::ai::BuiltinRegexRule::try_from(*b) {
					Ok(builtin) => {
						let builtin = match builtin {
							proto::agent::backend_policy_spec::ai::BuiltinRegexRule::Ssn => {
								llm::policy::Builtin::Ssn
							},
							proto::agent::backend_policy_spec::ai::BuiltinRegexRule::CreditCard => {
								llm::policy::Builtin::CreditCard
							},
							proto::agent::backend_policy_spec::ai::BuiltinRegexRule::PhoneNumber => {
								llm::policy::Builtin::PhoneNumber
							},
							proto::agent::backend_policy_spec::ai::BuiltinRegexRule::Email => {
								llm::policy::Builtin::Email
							},
							proto::agent::backend_policy_spec::ai::BuiltinRegexRule::CaSin => {
								llm::policy::Builtin::CaSin
							},
							_ => {
								diagnostics.add_warning(format!("unknown builtin regex rule value {b}; skipping"));
								return None;
							},
						};
						Some(llm::policy::RegexRule::Builtin { builtin })
					},
					Err(_) => {
						diagnostics.add_warning(format!("invalid builtin regex rule value {b}; skipping"));
						None
					},
				}
			},
			Some(proto::agent::backend_policy_spec::ai::regex_rule::Kind::Regex(n)) => {
				match regex::Regex::new(n) {
					Ok(pattern) => Some(llm::policy::RegexRule::Regex { pattern }),
					Err(err) => {
						diagnostics.add_warning(format!("invalid regex pattern {n:?}: {err}; skipping"));
						None
					},
				}
			},
			None => None,
		})
		.collect();
	llm::policy::RegexRules {
		action,
		rules: rules.into(),
	}
}

fn resolve_reference(target: Option<&proto::agent::BackendReference>) -> BackendReference {
	let Some(target) = target else {
		return BackendReference::Invalid;
	};
	match target.kind.as_ref() {
		None => BackendReference::Invalid,
		Some(proto::agent::backend_reference::Kind::Service(svc)) => {
			let ns = NamespacedHostname {
				namespace: strng::new(&svc.namespace),
				hostname: strng::new(&svc.hostname),
			};
			BackendReference::Service {
				name: ns,
				port: target.port as u16,
			}
		},
		Some(proto::agent::backend_reference::Kind::Backend(name)) => {
			BackendReference::Backend(name.into())
		},
		Some(proto::agent::backend_reference::Kind::Inline(inline)) => {
			let Ok(port) = u16::try_from(inline.port) else {
				return BackendReference::Invalid;
			};
			if inline.hostname.is_empty() || port == 0 {
				return BackendReference::Invalid;
			}
			BackendReference::InlineBackend(Target::from((inline.hostname.as_str(), port)))
		},
	}
}

fn convert_header_match(
	diagnostics: &mut Diagnostics,
	context: &str,
	h: &[proto::agent::HeaderMatch],
) -> Result<Vec<HeaderMatch>, ProtoError> {
	let headers = h
		.iter()
		.map(|h| match &h.value {
			None => Err(ProtoError::Generic(
				"invalid header match value".to_string(),
			)),
			Some(proto::agent::header_match::Value::Exact(e)) => Ok(HeaderMatch {
				name: crate::http::HeaderOrPseudo::try_from(h.name.as_str())?,
				value: HeaderValueMatch::Exact(crate::http::HeaderValue::from_bytes(e.as_bytes())?),
			}),
			Some(proto::agent::header_match::Value::Regex(e)) => Ok(HeaderMatch {
				name: crate::http::HeaderOrPseudo::try_from(h.name.as_str())?,
				value: regex_or_warn_invalid(diagnostics, format!("{context}.{}", h.name), e)
					.map(HeaderValueMatch::Regex)
					.unwrap_or(HeaderValueMatch::Invalid),
			}),
		})
		.collect::<Result<Vec<_>, _>>()?;
	Ok(headers)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::store::RequestPolicyTrait;
	use crate::types::proto::agent::backend_policy_spec::Ai;

	#[test]
	fn mcp_guardrails_expression_from_proto() {
		use proto::agent::backend_policy_spec::McpGuardrails as ProtoGuardrails;
		use proto::agent::backend_policy_spec::mcp_guardrails::expression::Action;
		use proto::agent::backend_policy_spec::mcp_guardrails::processor::Kind as ProtoKind;
		use proto::agent::backend_policy_spec::mcp_guardrails::{
			Expression as ProtoExpression, Phase as ProtoPhase, Processor as ProtoProcessor,
		};

		use crate::mcp::guardrails::{ExpressionAction, ProcessorKind};

		let processor = |condition: Option<&str>, action: Option<Action>| ProtoProcessor {
			kind: Some(ProtoKind::Expression(ProtoExpression {
				condition: condition.map(str::to_string),
				action,
			})),
			methods: HashMap::from([("tools/call".to_string(), ProtoPhase::Request as i32)]),
		};
		let em = ProtoGuardrails {
			processors: vec![
				processor(
					Some("mcp.params.name == 'restricted_tool'"),
					Some(Action::Reject("This tool is unavailable".into())),
				),
				processor(None, Some(Action::Transform("mcp.params".into()))),
				// A processor without an action is dropped rather than failing the policy.
				processor(None, None),
			],
		};
		let mut diagnostics = Diagnostics::default();
		let ext = convert_mcp_guardrails(&em, &mut diagnostics).unwrap();
		assert_eq!(diagnostics.into_warnings().len(), 1);
		assert_eq!(ext.processors.len(), 2);

		let ProcessorKind::Expression(reject) = &ext.processors[0].kind else {
			panic!("expected expression")
		};
		assert!(reject.condition.is_some());
		assert_matches::assert_matches!(&reject.action, ExpressionAction::Reject(m) if m == "This tool is unavailable");

		let ProcessorKind::Expression(transform) = &ext.processors[1].kind else {
			panic!("expected expression")
		};
		assert!(transform.condition.is_none());
		assert_matches::assert_matches!(&transform.action, ExpressionAction::Transform(_));
	}

	#[test]
	fn prompt_guard_scope_from_proto() {
		use proto::agent::backend_policy_spec::ai::ContentScope as ProtoScope;

		// unset scope keeps today's default so existing configs are unaffected
		assert_eq!(
			convert_content_scopes(&[], llm::policy::default_content_scope).unwrap(),
			llm::policy::default_content_scope()
		);
		assert_eq!(
			convert_content_scopes(&[], llm::policy::default_response_scope).unwrap(),
			llm::policy::default_response_scope()
		);
		// opting in to tool scanning
		assert_eq!(
			convert_content_scopes(
				&[
					ProtoScope::Messages as i32,
					ProtoScope::ToolOutput as i32,
					ProtoScope::ToolInput as i32,
				],
				llm::policy::default_content_scope,
			)
			.unwrap(),
			vec![
				llm::ContentScope::Messages,
				llm::ContentScope::ToolOutput,
				llm::ContentScope::ToolInput,
			]
		);
		convert_content_scopes(
			&[ProtoScope::Unspecified as i32],
			llm::policy::default_content_scope,
		)
		.unwrap_err();
		convert_content_scopes(&[42], llm::policy::default_content_scope).unwrap_err();

		let ai = Ai {
			prompt_guard: Some(proto::agent::backend_policy_spec::ai::PromptGuard {
				request: vec![proto::agent::backend_policy_spec::ai::RequestGuard {
					rejection: None,
					kind: Some(Kind::Webhook(Default::default())),
					scope: vec![ProtoScope::ToolInput as i32],
				}],
				..Default::default()
			}),
			..Default::default()
		};
		let err = convert_backend_ai_policy(&ai, &mut Diagnostics::default()).unwrap_err();
		assert!(err.to_string().contains("do not support scope"), "{err}");

		// response guards: regex can opt in to tool calls, webhook cannot
		let convert_response_guard = |kind, scope| {
			let ai = Ai {
				prompt_guard: Some(proto::agent::backend_policy_spec::ai::PromptGuard {
					response: vec![proto::agent::backend_policy_spec::ai::ResponseGuard {
						rejection: None,
						kind: Some(kind),
						scope,
					}],
					..Default::default()
				}),
				..Default::default()
			};
			convert_backend_ai_policy(&ai, &mut Diagnostics::default())
		};
		let policy = convert_response_guard(
			response_guard::Kind::Regex(Default::default()),
			vec![ProtoScope::Messages as i32, ProtoScope::ToolInput as i32],
		)
		.unwrap();
		assert_eq!(
			policy.prompt_guard.unwrap().response[0].scope,
			vec![llm::ContentScope::Messages, llm::ContentScope::ToolInput]
		);
		let err = convert_response_guard(
			response_guard::Kind::Webhook(Default::default()),
			vec![ProtoScope::ToolInput as i32],
		)
		.unwrap_err();
		assert!(err.to_string().contains("non-default scope"), "{err}");
	}

	#[test]
	fn azure_content_safety_from_proto() {
		use proto::agent::backend_policy_spec::ai::azure_content_safety::{
			AnalyzeText, DetectJailbreak,
		};
		use proto::agent::backend_policy_spec::ai::{
			AzureContentSafety, PromptGuard, RejectAuditAction, RequestGuard, ResponseGuard, webhook,
		};

		let acs = AzureContentSafety {
			endpoint: "test.cognitiveservices.azure.com".to_string(),
			action: RejectAuditAction::Audit as i32,
			failure_mode: webhook::FailureMode::FailOpen as i32,
			analyze_text: Some(AnalyzeText {
				severity_threshold: Some(4),
				api_version: Some("2024-09-01".to_string()),
				blocklist_names: vec!["list-a".to_string()],
				halt_on_blocklist_hit: Some(true),
				category_thresholds: None,
			}),
			detect_jailbreak: Some(DetectJailbreak {
				api_version: Some("2024-02-15-preview".to_string()),
			}),
			..Default::default()
		};
		let ai = Ai {
			prompt_guard: Some(PromptGuard {
				request: vec![RequestGuard {
					rejection: None,
					kind: Some(Kind::AzureContentSafety(acs.clone())),
					scope: vec![],
				}],
				response: vec![ResponseGuard {
					rejection: None,
					kind: Some(response_guard::Kind::AzureContentSafety(acs)),
					scope: vec![],
				}],
				..Default::default()
			}),
			..Default::default()
		};

		let pg = convert_backend_ai_policy(&ai, &mut Diagnostics::default())
			.unwrap()
			.prompt_guard
			.unwrap();
		let llm::policy::RequestGuardKind::AzureContentSafety(req) = &pg.request[0].kind else {
			panic!("expected azure content safety request guard");
		};
		assert_eq!(req.endpoint.as_str(), "test.cognitiveservices.azure.com");
		assert_eq!(req.action, llm::policy::RejectAuditAction::Audit);
		assert_eq!(req.failure_mode, llm::policy::FailureMode::FailOpen);
		let at = req.analyze_text.as_ref().unwrap();
		assert_eq!(at.severity_threshold, Some(4));
		assert_eq!(at.api_version.as_deref(), Some("2024-09-01"));
		assert_eq!(at.blocklist_names, Some(vec!["list-a".to_string()]));
		assert_eq!(at.halt_on_blocklist_hit, Some(true));
		assert!(at.category_thresholds.is_none());
		assert_eq!(
			req
				.detect_jailbreak
				.as_ref()
				.unwrap()
				.api_version
				.as_deref(),
			Some("2024-02-15-preview")
		);

		let llm::policy::ResponseGuardKind::AzureContentSafety(resp) = &pg.response[0].kind else {
			panic!("expected azure content safety response guard");
		};
		assert_eq!(resp.failure_mode, llm::policy::FailureMode::FailOpen);
		assert!(resp.analyze_text.is_some());
		assert!(
			resp.detect_jailbreak.is_none(),
			"jailbreak detection is request-only"
		);
	}

	#[test]
	fn azure_category_thresholds_from_proto() {
		use proto::agent::backend_policy_spec::ai::azure_content_safety::AnalyzeText;
		use proto::agent::backend_policy_spec::ai::azure_content_safety::analyze_text::CategoryThresholds;
		use proto::agent::backend_policy_spec::ai::{AzureContentSafety, PromptGuard, RequestGuard};

		let acs = AzureContentSafety {
			endpoint: "test.cognitiveservices.azure.com".to_string(),
			analyze_text: Some(AnalyzeText {
				category_thresholds: Some(CategoryThresholds {
					hate: Some(4),
					self_harm: Some(2),
					sexual: Some(4),
					violence: Some(6),
				}),
				..Default::default()
			}),
			..Default::default()
		};
		let ai = Ai {
			prompt_guard: Some(PromptGuard {
				request: vec![RequestGuard {
					rejection: None,
					kind: Some(Kind::AzureContentSafety(acs)),
					scope: vec![],
				}],
				..Default::default()
			}),
			..Default::default()
		};
		let pg = convert_backend_ai_policy(&ai, &mut Diagnostics::default())
			.unwrap()
			.prompt_guard
			.unwrap();
		let llm::policy::RequestGuardKind::AzureContentSafety(req) = &pg.request[0].kind else {
			panic!("expected azure content safety request guard");
		};
		let at = req.analyze_text.as_ref().unwrap();
		assert_eq!(at.severity_threshold, None);
		let ct = at.category_thresholds.as_ref().unwrap();
		assert_eq!(ct.hate, Some(4));
		assert_eq!(ct.self_harm, Some(2));
		assert_eq!(ct.sexual, Some(4));
		assert_eq!(ct.violence, Some(6));
	}

	#[test]
	fn azure_thresholds_mutually_exclusive_from_proto() {
		use proto::agent::backend_policy_spec::ai::azure_content_safety::AnalyzeText;
		use proto::agent::backend_policy_spec::ai::azure_content_safety::analyze_text::CategoryThresholds;
		use proto::agent::backend_policy_spec::ai::{AzureContentSafety, PromptGuard, RequestGuard};

		let acs = AzureContentSafety {
			endpoint: "test.cognitiveservices.azure.com".to_string(),
			analyze_text: Some(AnalyzeText {
				severity_threshold: Some(2),
				category_thresholds: Some(CategoryThresholds {
					hate: Some(4),
					..Default::default()
				}),
				..Default::default()
			}),
			..Default::default()
		};
		let ai = Ai {
			prompt_guard: Some(PromptGuard {
				request: vec![RequestGuard {
					rejection: None,
					kind: Some(Kind::AzureContentSafety(acs)),
					scope: vec![],
				}],
				..Default::default()
			}),
			..Default::default()
		};
		let err = convert_backend_ai_policy(&ai, &mut Diagnostics::default()).unwrap_err();
		assert!(err.to_string().contains("mutually exclusive"), "{err}");
	}

	#[test]
	fn rejection_expression_does_not_buffer_llm_response() {
		let expression = "toJson(variables())";
		let proto = proto::agent::backend_policy_spec::ai::RequestRejection {
			body_expression: expression.to_string(),
			..Default::default()
		};
		let (_, xds) = convert_rejection_body(&proto, &mut Diagnostics::default());
		let local: llm::policy::RequestRejection =
			serde_json::from_value(serde_json::json!({"bodyExpression": expression})).unwrap();
		for expr in [xds, local.body_expression] {
			let attributes = expr.unwrap().attributes();
			assert!(attributes.contains(cel::Attributes::Request));
			assert!(!attributes.contains(cel::Attributes::ResponseBody));
		}
	}

	#[test]
	fn response_guard_rejection_headers_from_proto_are_applied() {
		use proto::agent::backend_policy_spec::ai::{PromptGuard, RequestRejection, ResponseGuard};

		let ai = Ai {
			prompt_guard: Some(PromptGuard {
				response: vec![ResponseGuard {
					rejection: Some(RequestRejection {
						body: br#"{"error":"blocked"}"#.to_vec(),
						status: 400,
						headers: Some(proto::agent::HeaderModifier {
							set: vec![proto::agent::Header {
								name: "content-type".to_string(),
								value: "application/json".to_string(),
							}],
							add: vec![proto::agent::Header {
								name: "x-guardrail".to_string(),
								value: "regex".to_string(),
							}],
							remove: vec!["server".to_string()],
						}),
						body_expression: String::new(),
					}),
					kind: Some(response_guard::Kind::Regex(Default::default())),
					scope: vec![],
				}],
				..Default::default()
			}),
			..Default::default()
		};

		let policy = convert_backend_ai_policy(&ai, &mut Diagnostics::default()).unwrap();
		let rejection = &policy.prompt_guard.unwrap().response[0].rejection;
		let headers = rejection.headers.as_ref().unwrap();
		assert_eq!(headers.set[0].0.as_str(), "content-type");
		assert_eq!(headers.set[0].1, "application/json");
		assert_eq!(headers.add[0].0.as_str(), "x-guardrail");
		assert_eq!(headers.add[0].1, "regex");
		assert_eq!(headers.remove[0].as_str(), "server");

		let response = rejection.as_response();
		assert_eq!(response.status(), StatusCode::BAD_REQUEST);
		assert_eq!(response.headers()["content-type"], "application/json");
		assert_eq!(response.headers()["x-guardrail"], "regex");
	}

	#[test]
	fn inline_backend_reference_validates_target() {
		let ip = proto::agent::BackendReference {
			kind: Some(proto::agent::backend_reference::Kind::Inline(
				proto::agent::backend_reference::Inline {
					hostname: "127.0.0.1".to_string(),
					port: 443,
				},
			)),
			..Default::default()
		};
		assert!(matches!(
			resolve_simple_reference(Some(&ip)),
			SimpleBackendReference::InlineBackend(Target::Address(address))
				if address == "127.0.0.1:443".parse().unwrap()
		));
		assert!(matches!(
			resolve_reference(Some(&ip)),
			BackendReference::InlineBackend(Target::Address(address))
				if address == "127.0.0.1:443".parse().unwrap()
		));

		for port in [0, u16::MAX as u32 + 1] {
			let invalid = proto::agent::BackendReference {
				kind: Some(proto::agent::backend_reference::Kind::Inline(
					proto::agent::backend_reference::Inline {
						hostname: "example.com".to_string(),
						port,
					},
				)),
				..Default::default()
			};
			assert!(matches!(
				resolve_simple_reference(Some(&invalid)),
				SimpleBackendReference::Invalid
			));
			assert!(matches!(
				resolve_reference(Some(&invalid)),
				BackendReference::Invalid
			));
		}
	}

	fn jwt_sign_from_proto_for_test(
		jwt_sign: proto::agent::JwtSign,
		diagnostics: &mut Diagnostics,
	) -> Box<auth::jwt_sign::JwtSignAuth> {
		let auth = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(proto::agent::backend_auth_policy::Kind::JwtSign(jwt_sign)),
				credentials: vec![],
			},
			diagnostics,
		)
		.expect("jwtSign policy conversion should succeed")
		.expect("jwtSign kind should be present");
		let BackendAuthKind::JwtSign(jwt_sign) = auth else {
			panic!("expected jwtSign auth kind");
		};
		jwt_sign
	}

	// Test-only ES256 key, shared with the http::auth jwtSign tests.
	const TEST_JWT_SIGN_EC_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgltxBTVDLg7C6vE1T
7OtwJIZ/dpm8ygE2MBTjPCY3hgahRANCAARYzu50EeBrT0rELmTGroaGtn0zdjxL
1lOGr9fGw5wOGcXO0+Gn5F5sIxGyTM0FwnUHFNz2SoixZR5dtxhNc+Lo
-----END PRIVATE KEY-----
";

	fn jwt_sign_proto_for_test() -> proto::agent::JwtSign {
		proto::agent::JwtSign {
			signing_key: "not a PEM key".to_string(),
			alg: proto::agent::JwtSigningAlg::Es256 as i32,
			claims: HashMap::from([(
				"iss".to_string(),
				prost_wkt_types::Value {
					kind: Some(prost_wkt_types::value::Kind::StringValue(
						"acct.user".to_string(),
					)),
				},
			)]),
			..Default::default()
		}
	}

	fn test_policy_target() -> proto::agent::PolicyTarget {
		proto::agent::PolicyTarget {
			kind: Some(proto::agent::policy_target::Kind::Route(
				proto::agent::policy_target::RouteTarget {
					name: "route".to_string(),
					namespace: "default".to_string(),
					route_rule: None,
					kind: "HTTPRoute".to_string(),
				},
			)),
		}
	}

	#[rstest::rstest]
	#[case::oauth_token_exchange(
		proto::agent::backend_auth_policy::Kind::OauthTokenExchange(proto::agent::OAuthTokenExchange {
			translation_error: Some("missing Secret default/oauth-client".to_string()),
			token_endpoint_path: Some("valid-looking-but-ignored".to_string()),
			..Default::default()
		}),
		"oauthTokenExchange",
		"missing Secret default/oauth-client"
	)]
	#[case::cross_app_access(
		proto::agent::backend_auth_policy::Kind::CrossAppAccess(proto::agent::CrossAppAccessAuth {
			translation_error: Some("secret default/idp-signing-key not found".to_string()),
			..Default::default()
		}),
		"crossAppAccess",
		"secret default/idp-signing-key not found"
	)]
	fn backend_auth_translation_error_becomes_invalid(
		#[case] kind: proto::agent::backend_auth_policy::Kind,
		#[case] variant: &str,
		#[case] detail: &str,
	) {
		let mut diagnostics = Diagnostics::default();
		let kind = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(kind),
				..Default::default()
			},
			&mut diagnostics,
		)
		.expect("translation error must be accepted")
		.expect("backend auth kind must be retained");

		assert_eq!(
			serde_json::to_value(&kind).unwrap(),
			json!({"invalid": {"kind": variant, "translationError": detail}})
		);
		assert!(diagnostics.is_empty());
	}

	#[rstest::rstest]
	#[case::oauth_token_exchange(proto::agent::backend_auth_policy::Kind::OauthTokenExchange(
		proto::agent::OAuthTokenExchange {
			token_endpoint_path: Some("missing-leading-slash".to_string()),
			..Default::default()
		}
	), "oauthTokenExchange", "must start with /")]
	#[case::cross_app_access(
		proto::agent::backend_auth_policy::Kind::CrossAppAccess(
			proto::agent::CrossAppAccessAuth::default()
		),
		"crossAppAccess",
		"missing required field"
	)]
	fn backend_auth_proxy_validation_failure_becomes_invalid(
		#[case] kind: proto::agent::backend_auth_policy::Kind,
		#[case] variant: &str,
		#[case] detail: &str,
	) {
		let mut diagnostics = Diagnostics::default();
		let kind = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(kind),
				..Default::default()
			},
			&mut diagnostics,
		)
		.expect("proxy validation failure must not reject the xDS resource")
		.expect("backend auth kind must be retained");

		let serialized = serde_json::to_value(&kind).unwrap();
		assert_eq!(serialized["invalid"]["kind"], variant, "{serialized}");
		let warnings = diagnostics.into_warnings();
		assert_eq!(warnings.len(), 1, "{warnings:?}");
		assert!(warnings[0].contains(variant), "{warnings:?}");
		assert!(warnings[0].contains(detail), "{warnings:?}");
	}

	const TEST_EC_SIGNING_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg8vzpi1sZ7oaBgeTD
VWsl9p/gozcpT/HlS4oEEuJEnauhRANCAASaGYTRrMZziCMEUyqX7Ti0/F6MSTi4
m3ImPOZA7+P/Z9JgKSu1v5GeNDfsY6paTdIOWYv8aI0RuyLdjU55Rzar
-----END PRIVATE KEY-----";

	#[rstest::rstest]
	#[case::malformed_signing_key(
		"-----BEGIN PRIVATE KEY-----\nKEY-MATERIAL-MARKER\n-----END PRIVATE KEY-----",
		proto::agent::JwtSigningAlg::Es256,
		"",
		"signing_key"
	)]
	#[case::signing_key_alg_mismatch(
		TEST_EC_SIGNING_KEY,
		proto::agent::JwtSigningAlg::Rs256,
		"",
		"signing_key"
	)]
	#[case::malformed_certificate(
		TEST_EC_SIGNING_KEY,
		proto::agent::JwtSigningAlg::Es256,
		"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----",
		"certificate"
	)]
	fn invalid_private_key_jwt_is_retained_as_invalid(
		#[values("oauthTokenExchange", "crossAppAccess")] variant: &str,
		#[case] signing_key: &str,
		#[case] alg: proto::agent::JwtSigningAlg,
		#[case] certificate: &str,
		#[case] want: &str,
	) {
		use proto::agent::o_auth_client_auth::private_key_jwt::CertificateHeader;

		let private_key_jwt = proto::agent::OAuthClientAuth {
			client_id: "client".to_string(),
			method: proto::agent::o_auth_client_auth::Method::PrivateKeyJwt as i32,
			private_key_jwt: Some(proto::agent::o_auth_client_auth::PrivateKeyJwt {
				signing_key: signing_key.to_string(),
				certificate: certificate.to_string(),
				certificate_header: if certificate.is_empty() {
					CertificateHeader::Unspecified
				} else {
					CertificateHeader::X5c
				} as i32,
				alg: alg as i32,
				assertion_audience: "https://idp.example/token".to_string(),
				..Default::default()
			}),
			..Default::default()
		};
		let endpoint = |name: &str, client_auth: proto::agent::OAuthClientAuth| {
			Some(proto::agent::cross_app_access_auth::Endpoint {
				token_endpoint: Some(proto::agent::BackendReference {
					kind: Some(proto::agent::backend_reference::Kind::Backend(format!(
						"default/{name}"
					))),
					..Default::default()
				}),
				client_auth: Some(client_auth),
				..Default::default()
			})
		};
		let secret_post = proto::agent::OAuthClientAuth {
			client_id: "client".to_string(),
			method: proto::agent::o_auth_client_auth::Method::ClientSecretPost as i32,
			..Default::default()
		};
		let kind = match variant {
			"oauthTokenExchange" => proto::agent::backend_auth_policy::Kind::OauthTokenExchange(
				proto::agent::OAuthTokenExchange {
					client_auth: Some(private_key_jwt),
					..Default::default()
				},
			),
			"crossAppAccess" => {
				proto::agent::backend_auth_policy::Kind::CrossAppAccess(proto::agent::CrossAppAccessAuth {
					identity_provider: endpoint("idp", private_key_jwt),
					resource_authorization_server: endpoint("resource-as", secret_post),
					audience: "https://resource.example".to_string(),
					..Default::default()
				})
			},
			other => unreachable!("unexpected variant {other}"),
		};
		let mut diagnostics = Diagnostics::default();
		let kind = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(kind),
				..Default::default()
			},
			&mut diagnostics,
		)
		.expect("invalid client credential must not reject the xDS resource")
		.expect("backend auth kind must be retained");

		let serialized = serde_json::to_string(&kind).unwrap();
		assert!(serialized.contains("\"invalid\""), "{serialized}");
		assert!(serialized.contains(variant), "{serialized}");
		let warnings = diagnostics.into_warnings();
		assert_eq!(warnings.len(), 1, "{warnings:?}");
		assert!(warnings[0].contains(want), "{warnings:?}");
		for key_line in signing_key
			.lines()
			.filter(|line| !line.starts_with("-----"))
		{
			assert!(
				!serialized.contains(key_line) && !warnings[0].contains(key_line),
				"key material leaked: {serialized} {warnings:?}"
			);
		}
	}

	fn conditional_traffic_policy(
		condition: &str,
		kind: proto::agent::traffic_policy_spec::Kind,
	) -> proto::agent::ConditionalPolicy {
		proto::agent::ConditionalPolicy {
			condition: Some(condition.to_string()),
			kind: Some(proto::agent::conditional_policy::Kind::Traffic(
				proto::agent::TrafficPolicySpec {
					phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
					kind: Some(kind),
				},
			)),
		}
	}

	fn fallback_conditional_traffic_policy(
		kind: proto::agent::traffic_policy_spec::Kind,
	) -> proto::agent::ConditionalPolicy {
		proto::agent::ConditionalPolicy {
			condition: None,
			kind: Some(proto::agent::conditional_policy::Kind::Traffic(
				proto::agent::TrafficPolicySpec {
					phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
					kind: Some(kind),
				},
			)),
		}
	}

	#[test]
	fn test_targeted_policy_from_proto_conditional_traffic_same_kind() -> Result<(), ProtoError> {
		let policy = proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(test_policy_target()),
			creation_timestamp: 123,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Conditional(
				proto::agent::ConditionalPolicies {
					policies: vec![
						conditional_traffic_policy(
							"request.path == '/a'",
							proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
								proto::agent::HeaderModifier::default(),
							),
						),
						conditional_traffic_policy(
							"request.path == '/b'",
							proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
								proto::agent::HeaderModifier::default(),
							),
						),
					],
				},
			)),
		};

		let policy = targeted_policy_from_proto(&policy, None, &mut Diagnostics::default())?;
		assert_eq!(policy.creation_timestamp, 123);
		let PolicyType::Traffic(PhasedTrafficPolicy {
			policy: TrafficPolicy::RequestHeaderModifier(policies),
			..
		}) = policy.policy
		else {
			panic!("expected conditional request header modifier policy");
		};
		assert_eq!(policies.iter().count(), 2);
		Ok(())
	}

	#[test]
	fn test_targeted_policy_from_proto_rejects_mcp_policy_on_sub_backend() {
		let policy = |section: Option<String>| proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(proto::agent::PolicyTarget {
				kind: Some(proto::agent::policy_target::Kind::Backend(
					proto::agent::policy_target::BackendTarget {
						name: "mcp".to_string(),
						namespace: "default".to_string(),
						section,
						kind: None,
					},
				)),
			}),
			creation_timestamp: 0,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Backend(
				proto::agent::BackendPolicySpec {
					kind: Some(proto::agent::backend_policy_spec::Kind::McpAuthorization(
						proto::agent::backend_policy_spec::McpAuthorization::default(),
					)),
				},
			)),
		};

		let err = targeted_policy_from_proto(
			&policy(Some("server".to_string())),
			None,
			&mut Diagnostics::default(),
		)
		.unwrap_err();
		assert!(err.to_string().contains("mcpAuthorization"), "{err}");
		targeted_policy_from_proto(&policy(None), None, &mut Diagnostics::default()).unwrap();
	}

	#[test]
	fn test_targeted_policy_from_proto_conditional_empty_condition_is_fallback()
	-> Result<(), ProtoError> {
		let policy = proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(test_policy_target()),
			creation_timestamp: 0,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Conditional(
				proto::agent::ConditionalPolicies {
					policies: vec![
						conditional_traffic_policy(
							"request.path == '/a'",
							proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
								proto::agent::HeaderModifier::default(),
							),
						),
						fallback_conditional_traffic_policy(
							proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
								proto::agent::HeaderModifier::default(),
							),
						),
					],
				},
			)),
		};

		let policy = targeted_policy_from_proto(&policy, None, &mut Diagnostics::default())?;
		let PolicyType::Traffic(PhasedTrafficPolicy {
			policy: TrafficPolicy::RequestHeaderModifier(policies),
			..
		}) = policy.policy
		else {
			panic!("expected conditional request header modifier policy");
		};
		let entries = policies.iter().collect::<Vec<_>>();
		assert_eq!(entries.len(), 2);
		assert!(entries[0].condition.is_some());
		assert!(entries[1].condition.is_none());
		Ok(())
	}

	#[test]
	fn test_targeted_policy_from_proto_conditional_invalid_condition_never_matches()
	-> Result<(), ProtoError> {
		let policy = proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(test_policy_target()),
			creation_timestamp: 0,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Conditional(
				proto::agent::ConditionalPolicies {
					policies: vec![conditional_traffic_policy(
						"request.path ==",
						proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
							proto::agent::HeaderModifier::default(),
						),
					)],
				},
			)),
		};

		let mut diagnostics = Diagnostics::default();
		let policy = targeted_policy_from_proto(&policy, None, &mut diagnostics)?;
		let PolicyType::Traffic(PhasedTrafficPolicy {
			policy: TrafficPolicy::RequestHeaderModifier(policies),
			..
		}) = policy.policy
		else {
			panic!("expected conditional request header modifier policy");
		};
		let entries = policies.iter().collect::<Vec<_>>();
		assert_eq!(entries.len(), 1);
		let condition = entries[0]
			.condition
			.as_ref()
			.expect("non-empty invalid condition should remain conditional");
		assert_eq!(condition.original_expression, "request.path ==");
		assert!(!crate::cel::Executor::new_empty().eval_bool(condition));
		assert_eq!(diagnostics.into_warnings().len(), 1);
		Ok(())
	}

	#[test]
	fn test_targeted_policy_from_proto_conditional_rate_limit() -> Result<(), ProtoError> {
		let local_rate_limit = || {
			proto::agent::traffic_policy_spec::Kind::LocalRateLimit(
				proto::agent::traffic_policy_spec::LocalRateLimit {
					max_tokens: 10,
					tokens_per_fill: 10,
					fill_interval: Some(prost_types::Duration {
						seconds: 1,
						nanos: 0,
					}),
					r#type: proto::agent::traffic_policy_spec::local_rate_limit::Type::Token as i32,
					rules: vec![
						proto::agent::traffic_policy_spec::local_rate_limit::Rule {
							max_tokens: 10,
							tokens_per_fill: 10,
							fill_interval: Some(prost_types::Duration {
								seconds: 1,
								nanos: 0,
							}),
							r#type: proto::agent::traffic_policy_spec::local_rate_limit::Type::Token as i32,
							key: None,
						},
						proto::agent::traffic_policy_spec::local_rate_limit::Rule {
							max_tokens: 5,
							tokens_per_fill: 5,
							fill_interval: Some(prost_types::Duration {
								seconds: 60,
								nanos: 0,
							}),
							r#type: proto::agent::traffic_policy_spec::local_rate_limit::Type::Request as i32,
							key: None,
						},
					],
				},
			)
		};
		let policy = proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(test_policy_target()),
			creation_timestamp: 0,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Conditional(
				proto::agent::ConditionalPolicies {
					policies: vec![
						conditional_traffic_policy("request.path == '/a'", local_rate_limit()),
						conditional_traffic_policy("request.path == '/b'", local_rate_limit()),
					],
				},
			)),
		};

		let policy = targeted_policy_from_proto(&policy, None, &mut Diagnostics::default())?;
		let PolicyType::Traffic(PhasedTrafficPolicy {
			policy: TrafficPolicy::LocalRateLimit(policies),
			..
		}) = policy.policy
		else {
			panic!("expected conditional local rate limit policy");
		};
		assert_eq!(policies.iter().count(), 2);
		assert!(policies.iter().all(|policy| policy.pol.len() == 2));
		Ok(())
	}

	#[test]
	fn test_targeted_policy_from_proto_rejects_mixed_conditional_traffic_kinds() {
		let policy = proto::agent::Policy {
			key: "policy".to_string(),
			name: None,
			target: Some(test_policy_target()),
			creation_timestamp: 0,
			inheritance: proto::agent::policy::Inheritance::Default as i32,
			kind: Some(proto::agent::policy::Kind::Conditional(
				proto::agent::ConditionalPolicies {
					policies: vec![
						conditional_traffic_policy(
							"request.path == '/a'",
							proto::agent::traffic_policy_spec::Kind::RequestHeaderModifier(
								proto::agent::HeaderModifier::default(),
							),
						),
						conditional_traffic_policy(
							"request.path == '/b'",
							proto::agent::traffic_policy_spec::Kind::RequestRedirect(
								proto::agent::RequestRedirect::default(),
							),
						),
					],
				},
			)),
		};

		let err = targeted_policy_from_proto(&policy, None, &mut Diagnostics::default())
			.expect_err("mixed conditional traffic kinds should be rejected");
		assert!(
			err
				.to_string()
				.contains("must all have the same traffic policy kind")
		);
	}

	fn build_unsigned_token(kid: &str) -> String {
		use base64::Engine as _;
		use base64::engine::general_purpose::URL_SAFE_NO_PAD;

		let header = json!({ "alg": "ES256", "kid": kid });
		let payload = json!({
			"iss": "https://issuer.example.com",
			"aud": "audience",
			"exp": 4_102_444_800_u64,
		});
		let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
		let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
		let s = URL_SAFE_NO_PAD.encode(b"sig");
		format!("{h}.{p}.{s}")
	}

	#[test]
	fn test_traffic_jwt_invalid_jwks_warns_and_validates_no_keys() -> Result<(), ProtoError> {
		use proto::agent::traffic_policy_spec as tps;

		use crate::http::jwt::TokenError;

		let spec = proto::agent::TrafficPolicySpec {
			phase: tps::PolicyPhase::Route as i32,
			kind: Some(tps::Kind::Jwt(tps::Jwt {
				mode: tps::jwt::Mode::Strict as i32,
				providers: vec![tps::JwtProvider {
					issuer: "https://issuer.example.com".to_string(),
					audiences: vec!["audience".to_string()],
					jwks_source: Some(tps::jwt_provider::JwksSource::Inline(
						r#"{"keys":[{"kty":"EC","crv":"P-256","x":"x","y":"y"}]}"#.to_string(),
					)),
					..Default::default()
				}],
				..Default::default()
			})),
		};

		let mut diagnostics = Diagnostics::default();
		let policy = traffic_policy_from_proto(&spec, None, &mut diagnostics)?;
		let warnings = diagnostics.into_warnings();
		assert_eq!(warnings.len(), 1);
		assert!(warnings[0].contains("failed to create JWT provider"));

		let TrafficPolicy::JwtAuth(policy) = policy else {
			panic!("expected JWT auth policy");
		};
		let jwt = &policy
			.iter()
			.next()
			.expect("expected single JWT policy")
			.pol
			.jwt;
		assert!(matches!(
			jwt.validate_claims(&build_unsigned_token("kid")),
			Err(TokenError::UnknownKeyId(kid)) if kid == "kid"
		));
		Ok(())
	}

	#[test]
	fn oidc_policy_from_proto() -> Result<(), ProtoError> {
		use proto::agent::traffic_policy_spec as tps;

		let encoder = http::sessionpersistence::Encoder::aes(&"ab".repeat(32)).unwrap();
		let valid = tps::Oidc {
			policy_id: "default/oidc".to_string(),
			issuer: "https://issuer.example.com".to_string(),
			authorization_endpoint: "https://issuer.example.com/authorize".to_string(),
			token_endpoint: "https://issuer.example.com/token".to_string(),
			jwks_inline: r#"{"keys":[]}"#.to_string(),
			client_id: "client".to_string(),
			client_secret: "secret".to_string(),
			redirect_uri: "https://app.example.com/oauth/callback".to_string(),
			..Default::default()
		};
		let signing_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
			.unwrap()
			.serialize_pem();
		let private_key_jwt = tps::Oidc {
			client_id: String::new(),
			client_secret: String::new(),
			client_auth: Some(proto::agent::OAuthClientAuth {
				client_id: "client".to_string(),
				method: proto::agent::o_auth_client_auth::Method::PrivateKeyJwt as i32,
				private_key_jwt: Some(proto::agent::o_auth_client_auth::PrivateKeyJwt {
					signing_key,
					alg: proto::agent::JwtSigningAlg::Es256 as i32,
					assertion_audience: "https://issuer.example.com/token".to_string(),
					..Default::default()
				}),
				..Default::default()
			}),
			..valid.clone()
		};
		let cases = [
			("valid", valid.clone(), Some(&encoder), true),
			("no cookie encoder", valid.clone(), None, false),
			(
				"private key jwt",
				private_key_jwt.clone(),
				Some(&encoder),
				true,
			),
			(
				"client auth with client secret",
				tps::Oidc {
					client_secret: "secret".to_string(),
					..private_key_jwt.clone()
				},
				Some(&encoder),
				false,
			),
			(
				"client auth with token endpoint auth",
				tps::Oidc {
					token_endpoint_auth: tps::oidc::TokenEndpointAuth::ClientSecretPost as i32,
					..private_key_jwt.clone()
				},
				Some(&encoder),
				false,
			),
			(
				"client auth without credential",
				tps::Oidc {
					client_auth: Some(proto::agent::OAuthClientAuth {
						client_id: "client".to_string(),
						method: proto::agent::o_auth_client_auth::Method::ClientSecretPost as i32,
						..Default::default()
					}),
					..private_key_jwt.clone()
				},
				Some(&encoder),
				false,
			),
			(
				"missing client secret",
				tps::Oidc {
					client_secret: String::new(),
					..valid.clone()
				},
				Some(&encoder),
				false,
			),
			(
				"malformed token endpoint",
				tps::Oidc {
					token_endpoint: "not a url".to_string(),
					..valid.clone()
				},
				Some(&encoder),
				false,
			),
		];
		for (name, oidc, encoder, want_valid) in cases {
			let spec = proto::agent::TrafficPolicySpec {
				kind: Some(tps::Kind::Oidc(oidc)),
				..Default::default()
			};
			let mut diagnostics = Diagnostics::default();
			let policy = traffic_policy_from_proto(&spec, encoder, &mut diagnostics)?;
			assert_eq!(diagnostics.into_warnings().is_empty(), want_valid, "{name}");
			let TrafficPolicy::Oidc(policy) = policy else {
				panic!("{name}: expected OIDC policy");
			};
			let entry = policy.iter().next().expect("expected single OIDC policy");
			assert_eq!(
				matches!(entry.pol.as_ref(), http::oidc::OidcAuthentication::Valid(_)),
				want_valid,
				"{name}"
			);
		}
		Ok(())
	}

	#[tokio::test]
	async fn mcp_empty_jwks_loads_and_rejects_authentication() -> Result<(), ProtoError> {
		use proto::agent::traffic_policy_spec as tps;

		use crate::http::jwt::TokenError;

		let spec = proto::agent::TrafficPolicySpec {
			kind: Some(tps::Kind::Jwt(tps::Jwt {
				mode: tps::jwt::Mode::Strict as i32,
				providers: vec![tps::JwtProvider {
					issuer: "https://issuer.example.com".into(),
					jwks_source: Some(tps::jwt_provider::JwksSource::Inline(
						r#"{"keys":[]}"#.into(),
					)),
					..Default::default()
				}],
				mcp: Some(Default::default()),
				..Default::default()
			})),
			..Default::default()
		};
		let mut diagnostics = Diagnostics::default();
		let TrafficPolicy::JwtAuth(policy) = traffic_policy_from_proto(&spec, None, &mut diagnostics)?
		else {
			panic!("expected JWT auth policy");
		};
		let jwt = &policy.iter().next().expect("expected JWT policy").pol;
		let mcp = jwt.mcp.as_ref().expect("expected MCP extension");
		let legacy = mcp_authentication_from_proto(
			&proto::agent::backend_policy_spec::McpAuthentication {
				issuer: "https://issuer.example.com".into(),
				jwks_inline: r#"{"keys":[]}"#.into(),
				mode: proto::agent::backend_policy_spec::mcp_authentication::Mode::Strict as i32,
				..Default::default()
			},
			&mut diagnostics,
		)?;
		assert!(diagnostics.into_warnings().is_empty());

		for validator in [
			&jwt.jwt,
			mcp.jwt_validator.as_ref(),
			legacy.jwt_validator.as_ref(),
		] {
			let mut request = ::http::Request::new(crate::http::Body::empty());
			assert!(matches!(
				validator.apply(None, &mut request).await,
				Err(TokenError::Missing)
			));
			request.headers_mut().insert(
				::http::header::AUTHORIZATION,
				format!("Bearer {}", build_unsigned_token("kid"))
					.parse()
					.unwrap(),
			);
			assert!(matches!(
				validator.apply(None, &mut request).await,
				Err(TokenError::UnknownKeyId(kid)) if kid == "kid"
			));
		}
		Ok(())
	}

	#[test]
	fn test_policy_spec_to_csrf_policy() -> Result<(), ProtoError> {
		// Test CSRF policy conversion with deduplication
		let csrf_spec = crate::types::proto::agent::traffic_policy_spec::Csrf {
			additional_origins: vec![
				"https://trusted.com".to_string(),
				"https://app.example.com".to_string(),
				"https://trusted.com".to_string(), // duplicate - should be deduplicated
				"https://another.com".to_string(),
			],
		};

		let spec = proto::agent::TrafficPolicySpec {
			phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
			kind: Some(proto::agent::traffic_policy_spec::Kind::Csrf(csrf_spec)),
		};

		let policy = traffic_policy_from_proto(&spec, None, &mut Diagnostics::default())?;

		if let TrafficPolicy::Csrf(_csrf_policy) = policy {
			// We can't directly access the HashSet since it's private, but we can test
			// the policy works by creating a test that would use the contains() method
			// This verifies the conversion worked and the HashSet deduplication happened

			// For now, just verify we got a CSRF policy
			// In a real implementation, you'd add a test helper method to the Csrf struct
			// to verify the contents
			Ok(())
		} else {
			panic!("Expected CSRF policy variant, got: {policy:?}");
		}
	}

	#[test]
	fn test_ext_proc_processing_options_default_header_trailer_modes() -> Result<(), ProtoError> {
		let spec = proto::agent::TrafficPolicySpec {
			phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
			kind: Some(proto::agent::traffic_policy_spec::Kind::ExtProc(
				proto::agent::traffic_policy_spec::ExtProc {
					processing_options: Some(
						proto::agent::traffic_policy_spec::ext_proc::ProcessingOptions::default(),
					),
					..Default::default()
				},
			)),
		};

		let policy = traffic_policy_from_proto(&spec, None, &mut Diagnostics::default())?;
		let TrafficPolicy::ExtProc(policy) = policy else {
			panic!("expected ext_proc policy");
		};
		let processing_options = policy
			.iter()
			.next()
			.expect("expected single ext_proc policy")
			.pol
			.processing_options;

		assert!(matches!(
			processing_options.request_header_mode,
			crate::http::ext_proc::HeaderSendMode::Send
		));
		assert!(matches!(
			processing_options.response_header_mode,
			crate::http::ext_proc::HeaderSendMode::Send
		));
		assert!(matches!(
			processing_options.request_trailer_mode,
			crate::http::ext_proc::TrailerSendMode::Send
		));
		assert!(matches!(
			processing_options.response_trailer_mode,
			crate::http::ext_proc::TrailerSendMode::Send
		));
		Ok(())
	}

	#[test]
	fn test_ext_proc_processing_options_explicit_none_body_modes() -> Result<(), ProtoError> {
		use proto::agent::traffic_policy_spec::ext_proc::BodySendMode;

		let spec = proto::agent::TrafficPolicySpec {
			phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
			kind: Some(proto::agent::traffic_policy_spec::Kind::ExtProc(
				proto::agent::traffic_policy_spec::ExtProc {
					processing_options: Some(
						proto::agent::traffic_policy_spec::ext_proc::ProcessingOptions {
							request_body_mode: BodySendMode::None as i32,
							response_body_mode: BodySendMode::None as i32,
							..Default::default()
						},
					),
					..Default::default()
				},
			)),
		};

		let policy = traffic_policy_from_proto(&spec, None, &mut Diagnostics::default())?;
		let TrafficPolicy::ExtProc(policy) = policy else {
			panic!("expected ext_proc policy");
		};
		let processing_options = policy
			.iter()
			.next()
			.expect("expected single ext_proc policy")
			.pol
			.processing_options;

		assert!(matches!(
			processing_options.request_body_mode,
			crate::http::ext_proc::BodySendMode::None
		));
		assert!(matches!(
			processing_options.response_body_mode,
			crate::http::ext_proc::BodySendMode::None
		));
		Ok(())
	}

	#[test]
	fn test_ext_proc_processing_options_allow_mode_override() -> Result<(), ProtoError> {
		let spec = proto::agent::TrafficPolicySpec {
			phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
			kind: Some(proto::agent::traffic_policy_spec::Kind::ExtProc(
				proto::agent::traffic_policy_spec::ExtProc {
					processing_options: Some(
						proto::agent::traffic_policy_spec::ext_proc::ProcessingOptions {
							allow_mode_override: true,
							..Default::default()
						},
					),
					..Default::default()
				},
			)),
		};

		let policy = traffic_policy_from_proto(&spec, None, &mut Diagnostics::default())?;
		let TrafficPolicy::ExtProc(policy) = policy else {
			panic!("expected ext_proc policy");
		};
		let processing_options = policy
			.iter()
			.next()
			.expect("expected single ext_proc policy")
			.pol
			.processing_options;

		assert!(processing_options.allow_mode_override);
		Ok(())
	}

	#[test]
	fn test_backend_policy_spec_to_ai_policy() -> Result<(), ProtoError> {
		use proto::agent::backend_policy_spec::ai::RouteType;

		let spec = proto::agent::BackendPolicySpec {
			kind: Some(proto::agent::backend_policy_spec::Kind::Ai(Ai {
				defaults: vec![
					("temperature".to_string(), "0.7".to_string()),
					("max_tokens".to_string(), "2000".to_string()),
					(
						"object_value".to_string(),
						"{\"key\":\"value\"}".to_string(),
					),
				]
				.into_iter()
				.collect(),
				overrides: vec![
					("model".to_string(), "\"gpt-4\"".to_string()),
					("frequency_penalty".to_string(), "0.5".to_string()),
					("array_value".to_string(), "[1,2,3]".to_string()),
				]
				.into_iter()
				.collect(),
				transformations: vec![(
					"system".to_string(),
					"\"Always answer in JSON\"".to_string(),
				)]
				.into_iter()
				.collect(),
				final_transformations: vec![("max_tokens".to_string(), "80".to_string())]
					.into_iter()
					.collect(),
				prompt_guard: None,
				prompts: None,
				model_aliases: Default::default(),
				prompt_caching: None,
				routes: vec![
					(
						"/v1/chat/completions".to_string(),
						RouteType::Completions as i32,
					),
					("/v1/messages".to_string(), RouteType::Messages as i32),
					("/v1/detect".to_string(), RouteType::Detect as i32),
					(
						"/v1beta/models".to_string(),
						RouteType::GenerateContent as i32,
					),
					(
						"/v1beta/models:countTokens".to_string(),
						RouteType::GeminiCountTokens as i32,
					),
				]
				.into_iter()
				.collect(),
			})),
		};

		let policy = backend_policy_from_proto(&spec, &mut Diagnostics::default())?;

		if let BackendTrafficPolicy::AI(ai_policy) = policy {
			let defaults = ai_policy.defaults.as_ref().expect("defaults should be set");
			let overrides = ai_policy
				.overrides
				.as_ref()
				.expect("overrides should be set");
			let transformation_policy = ai_policy
				.transformations
				.as_ref()
				.expect("transformation_policy should be set");

			let post_transformation_policy = ai_policy
				.final_transformations
				.as_ref()
				.expect("final_transformations should be set");

			// Verify defaults have correct types and values
			let temp_val = defaults.get("temperature").unwrap();
			assert!(temp_val.is_f64(), "temperature should be f64");
			assert_eq!(temp_val.as_f64().unwrap(), 0.7);

			let tokens_val = defaults.get("max_tokens").unwrap();
			assert!(tokens_val.is_u64(), "max_tokens should be u64");
			assert_eq!(tokens_val.as_u64().unwrap(), 2000);

			let obj_val = defaults.get("object_value").unwrap();
			assert!(obj_val.is_object(), "object_value should be an object");
			assert_eq!(obj_val, &json!({"key": "value"}));

			// Verify overrides have correct types and values
			let model_val = overrides.get("model").unwrap();
			assert!(model_val.is_string(), "model should be a string");
			assert_eq!(model_val.as_str().unwrap(), "gpt-4");

			let freq_val = overrides.get("frequency_penalty").unwrap();
			assert!(freq_val.is_f64(), "frequency_penalty should be f64");
			assert_eq!(freq_val.as_f64().unwrap(), 0.5);

			let array_val = overrides.get("array_value").unwrap();
			assert!(array_val.is_array(), "array_value should be an array");
			assert_eq!(array_val, &json!([1, 2, 3]));
			assert!(transformation_policy.get("system").is_some());
			assert!(post_transformation_policy.get("max_tokens").is_some());

			// Verify routes conversion
			assert_eq!(ai_policy.routes.len(), 5);
			assert_eq!(
				ai_policy.routes.get("/v1/chat/completions"),
				Some(&llm::RouteType::Completions)
			);
			assert_eq!(
				ai_policy.routes.get("/v1/messages"),
				Some(&llm::RouteType::Messages)
			);
			assert_eq!(
				ai_policy.routes.get("/v1/detect"),
				Some(&llm::RouteType::Detect)
			);
			assert_eq!(
				ai_policy.routes.get("/v1beta/models"),
				Some(&llm::RouteType::GenerateContent)
			);
			assert_eq!(
				ai_policy.routes.get("/v1beta/models:countTokens"),
				Some(&llm::RouteType::GeminiCountTokens)
			);
		} else {
			panic!("Expected AI policy variant");
		}

		Ok(())
	}

	#[test]
	fn test_backend_policy_spec_to_transformation_policy() -> Result<(), ProtoError> {
		let spec = proto::agent::BackendPolicySpec {
			kind: Some(proto::agent::backend_policy_spec::Kind::Transformation(
				proto::agent::traffic_policy_spec::TransformationPolicy {
					request: Some(
						proto::agent::traffic_policy_spec::transformation_policy::Transform {
							set: vec![proto::agent::traffic_policy_spec::HeaderTransformation {
								name: "x-backend-req".to_string(),
								expression: "\"backend-req\"".to_string(),
							}],
							..Default::default()
						},
					),
					response: Some(
						proto::agent::traffic_policy_spec::transformation_policy::Transform {
							add: vec![proto::agent::traffic_policy_spec::HeaderTransformation {
								name: "x-backend-resp".to_string(),
								expression: "\"backend-resp\"".to_string(),
							}],
							..Default::default()
						},
					),
				},
			)),
		};

		let policy = backend_policy_from_proto(&spec, &mut Diagnostics::default())?;
		let BackendTrafficPolicy::Transformation(transformation) = policy else {
			panic!("Expected Transformation policy variant");
		};
		assert_eq!(transformation.expressions().count(), 2);
		Ok(())
	}

	#[test]
	fn test_backend_policy_spec_to_authorization_policy() -> Result<(), ProtoError> {
		let spec = proto::agent::BackendPolicySpec {
			kind: Some(proto::agent::backend_policy_spec::Kind::Authorization(
				proto::agent::traffic_policy_spec::Rbac {
					allow: vec!["request.headers['x-model-access'] == 'allowed'".to_string()],
					..Default::default()
				},
			)),
		};

		let policy = backend_policy_from_proto(&spec, &mut Diagnostics::default())?;
		assert!(matches!(policy, BackendTrafficPolicy::Authorization(_)));
		Ok(())
	}

	#[rstest::rstest]
	#[case::diagnostic(
		"secret default/recognizable-marker not found",
		"secret default/recognizable-marker not found"
	)]
	#[case::empty(" \t", "jwtSign configuration is invalid")]
	fn jwt_sign_translation_error_becomes_runtime_invalid(
		#[case] translation_error: &str,
		#[case] expected: &str,
	) {
		let mut diagnostics = Diagnostics::default();
		let jwt_sign = jwt_sign_from_proto_for_test(
			proto::agent::JwtSign {
				signing_key: "not a PEM key".to_string(),
				alg: i32::MAX,
				// translation_error takes precedence over normal field validation.
				ttl: Some(prost_types::Duration {
					seconds: -1,
					nanos: 0,
				}),
				translation_error: Some(translation_error.to_string()),
				..Default::default()
			},
			&mut diagnostics,
		);
		assert_eq!(
			serde_json::to_value(jwt_sign).expect("invalid jwtSign should serialize"),
			json!({"translationError": expected})
		);
		assert!(diagnostics.is_empty());
	}

	#[test]
	fn jwt_sign_conversion_errors_become_runtime_invalid() {
		let invalid_key = jwt_sign_proto_for_test();
		let mut unknown_alg = jwt_sign_proto_for_test();
		unknown_alg.alg = i32::MAX;
		let mut expression_location = jwt_sign_proto_for_test();
		expression_location.authorization_location = Some(proto::agent::AuthorizationLocation {
			kind: Some(proto::agent::authorization_location::Kind::Expression(
				"request.headers['authorization']".to_string(),
			)),
		});

		let cases = [
			(
				"invalid signing key",
				invalid_key,
				"failed to parse jwtSign signingKey",
			),
			(
				"unknown algorithm",
				unknown_alg,
				"unknown jwt_sign signing alg",
			),
			(
				"expression location",
				expression_location,
				"expression auth location is only supported for credential extraction",
			),
		];

		for (name, jwt_sign, expected) in cases {
			let mut diagnostics = Diagnostics::default();
			let jwt_sign = jwt_sign_from_proto_for_test(jwt_sign, &mut diagnostics);
			let serialized = serde_json::to_value(jwt_sign).expect("invalid jwtSign should serialize");
			assert!(
				serialized["translationError"]
					.as_str()
					.is_some_and(|error| error.contains(expected)),
				"{name} did not produce the expected runtime-invalid diagnostic: {serialized}"
			);
			let warnings = diagnostics.into_warnings();
			assert_eq!(warnings.len(), 1, "{name} should produce one warning");
			assert!(warnings[0].contains(expected));
		}
	}

	#[test]
	fn jwt_sign_claim_expressions_from_proto() {
		let mut proto = jwt_sign_proto_for_test();
		proto.signing_key = TEST_JWT_SIGN_EC_KEY.to_string();
		proto.claim_expressions =
			HashMap::from([("sub".to_string(), r#"request.headers["user"]"#.to_string())]);
		proto.required_claims = vec!["sub".to_string()];
		let mut diagnostics = Diagnostics::default();
		let jwt_sign = jwt_sign_from_proto_for_test(proto, &mut diagnostics);
		let exprs: Vec<_> = jwt_sign.cel_expressions().collect();
		assert_eq!(exprs.len(), 1);
		assert_eq!(exprs[0].original_expression, r#"request.headers["user"]"#);
		let serialized = serde_json::to_value(jwt_sign).expect("jwtSign should serialize");
		assert_eq!(
			serialized["claimExpressions"],
			json!({"sub": r#"request.headers["user"]"#})
		);
		assert_eq!(serialized["requiredClaims"], json!(["sub"]));
		assert!(diagnostics.is_empty(), "valid expressions must not warn");
	}

	#[test]
	fn jwt_sign_bad_claim_expression_warns_and_serializes() {
		let mut proto = jwt_sign_proto_for_test();
		proto.signing_key = TEST_JWT_SIGN_EC_KEY.to_string();
		proto.claim_expressions = HashMap::from([("sub".to_string(), "this is not cel".to_string())]);
		let mut diagnostics = Diagnostics::default();
		let jwt_sign = jwt_sign_from_proto_for_test(proto, &mut diagnostics);
		// Permissive compile keeps the original expression but fails closed when signing.
		let serialized = serde_json::to_value(jwt_sign).expect("jwtSign should serialize");
		assert_eq!(
			serialized["claimExpressions"]["sub"],
			json!("this is not cel")
		);
		let warnings = diagnostics.into_warnings();
		assert_eq!(warnings.len(), 1, "bad expression must warn");
		assert!(warnings[0].contains("jwtSign claim \"sub\""));
		assert!(warnings[0].contains("always fails"));
	}

	#[test]
	fn jwt_sign_ttl_preserves_fractional_duration() {
		assert_eq!(
			convert_jwt_sign_ttl(Some(prost_types::Duration {
				seconds: 1,
				nanos: 500_000_000,
			}))
			.unwrap(),
			Some(Duration::from_millis(1500))
		);
	}

	#[test]
	fn convert_duration_negative_seconds_and_nanos_becomes_zero() {
		assert_eq!(
			convert_duration(prost_types::Duration {
				seconds: -1,
				nanos: -500_000_000,
			}),
			Duration::ZERO
		);
	}

	#[test]
	fn convert_duration_mixed_sign_clamps_negative_component() {
		assert_eq!(
			convert_duration(prost_types::Duration {
				seconds: -1,
				nanos: 500_000_000,
			}),
			Duration::from_millis(500)
		);
	}

	#[rstest::rstest]
	#[case::negative(-1, 0)]
	#[case::invalid_nanos(1, 1_000_000_000)]
	fn invalid_jwt_sign_ttl_becomes_runtime_invalid(#[case] seconds: i64, #[case] nanos: i32) {
		let mut diagnostics = Diagnostics::default();
		let jwt_sign = jwt_sign_from_proto_for_test(
			proto::agent::JwtSign {
				ttl: Some(prost_types::Duration { seconds, nanos }),
				..Default::default()
			},
			&mut diagnostics,
		);
		let serialized = serde_json::to_value(jwt_sign).expect("invalid jwtSign should serialize");
		assert!(
			serialized["translationError"]
				.as_str()
				.is_some_and(|error| error.contains("ttl"))
		);
		assert_eq!(diagnostics.into_warnings().len(), 1);
	}

	#[test]
	fn test_backend_auth_aws_region_conversion() -> Result<(), ProtoError> {
		let auth = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(proto::agent::backend_auth_policy::Kind::Aws(
					proto::agent::Aws {
						kind: Some(proto::agent::aws::Kind::Implicit(
							proto::agent::AwsImplicit {},
						)),
						service_name: "bedrock-agentcore".to_string(),
						assume_role: None,
						region: "us-east-1".to_string(),
					},
				)),
				credentials: vec![],
			},
			&mut Diagnostics::default(),
		)?;
		let Some(BackendAuthKind::Aws(AwsAuth::Implicit {
			service_name,
			region,
			..
		})) = auth
		else {
			panic!("Expected implicit AWS auth, got {auth:?}");
		};
		assert_eq!(service_name.as_deref(), Some("bedrock-agentcore"));
		assert_eq!(region.as_deref(), Some("us-east-1"));
		Ok(())
	}

	#[test]
	fn aws_session_tag_validation_warns_and_fails_closed() {
		for (key, value, invalid) in [
			("cost-center", "cc#42", true),
			("cost-center", "R&D", true),
			("cost-center", "Team (Payments)", true),
			("cost-center", "a,b", true),
			("cost#center", "payments", true),
			("cost-center", "payments", false),
			("cost-center", "", false),
			("équipe", "研发 Payments_1.:/=+-@", false),
		] {
			let mut diagnostics = Diagnostics::default();
			let auth = backend_auth_kind_from_proto(
				proto::agent::BackendAuthPolicy {
					kind: Some(proto::agent::backend_auth_policy::Kind::Aws(
						proto::agent::Aws {
							kind: Some(proto::agent::aws::Kind::Implicit(
								proto::agent::AwsImplicit {},
							)),
							assume_role: Some(proto::agent::AwsAssumeRole {
								role_arn: "arn:aws:iam::123456789012:role/backend".to_string(),
								tags: vec![proto::agent::AwsSessionTag {
									key: key.to_string(),
									value: value.to_string(),
									..Default::default()
								}],
								..Default::default()
							}),
							..Default::default()
						},
					)),
					..Default::default()
				},
				&mut diagnostics,
			)
			.expect("invalid tags should not reject the resource")
			.expect("AWS auth must be retained");
			let warnings = diagnostics.into_warnings();
			if invalid {
				let BackendAuthKind::Invalid { kind, reason } = auth else {
					panic!("invalid tags must reject requests");
				};
				assert_eq!(kind, "aws");
				assert!(reason.contains("contains characters STS does not accept"));
				assert_eq!(warnings.len(), 1);
				assert!(warnings[0].contains(&reason));
			} else {
				assert!(matches!(auth, BackendAuthKind::Aws(_)));
				assert!(warnings.is_empty());
			}
		}
	}

	#[test]
	fn invalid_gcp_credential_becomes_runtime_invalid() {
		for token_type in [
			None,
			Some(proto::agent::gcp::TokenType::IdToken(
				proto::agent::gcp::IdToken {
					audience: Some("https://aud.example".to_string()),
				},
			)),
		] {
			let mut diagnostics = Diagnostics::default();
			let auth = backend_auth_kind_from_proto(
				proto::agent::BackendAuthPolicy {
					kind: Some(proto::agent::backend_auth_policy::Kind::Gcp(
						proto::agent::Gcp {
							credential: Some(
								r#"{"type":"service_account","project_id":"project","private_key_id":"key-id","private_key":"PRIVATE_KEY"}"#.to_string(),
							),
							token_type,
						},
					)),
					..Default::default()
				},
				&mut diagnostics,
			)
			.expect("invalid credentials should not reject the resource");
			let credential = match auth {
				Some(BackendAuthKind::Gcp(
					GcpAuth::AccessToken { credential, .. } | GcpAuth::IdToken { credential, .. },
				)) => credential.expect("explicit credential must be retained"),
				_ => panic!("expected GCP auth"),
			};
			assert_eq!(
				credential.invalid_reason(),
				Some("GCP credential is missing required field `client_email`")
			);
			let warnings = diagnostics.into_warnings();
			assert_eq!(warnings.len(), 1);
			assert!(warnings[0].contains("client_email"));
			assert!(!warnings[0].contains("PRIVATE_KEY"));
		}
	}

	#[test]
	fn malformed_and_unsupported_gcp_credentials_warn_without_leaking_values() {
		for (credential, expected_warning) in [
			("{MARKER", "failed to parse GCP credential JSON"),
			(r#"{"type":"MARKER"}"#, "unsupported GCP credential type"),
		] {
			let mut diagnostics = Diagnostics::default();
			let auth = backend_auth_kind_from_proto(
				proto::agent::BackendAuthPolicy {
					kind: Some(proto::agent::backend_auth_policy::Kind::Gcp(
						proto::agent::Gcp {
							credential: Some(credential.to_string()),
							token_type: None,
						},
					)),
					..Default::default()
				},
				&mut diagnostics,
			)
			.expect("invalid credentials should not reject the resource");
			assert!(matches!(auth, Some(BackendAuthKind::Gcp(_))));
			let warnings = diagnostics.into_warnings();
			assert_eq!(warnings.len(), 1);
			assert!(warnings[0].contains(expected_warning));
			assert!(!warnings[0].contains("MARKER"));
		}
	}

	#[test]
	fn test_backend_auth_azure_scope_conversion() -> Result<(), ProtoError> {
		let auth = backend_auth_kind_from_proto(
			proto::agent::BackendAuthPolicy {
				kind: Some(proto::agent::backend_auth_policy::Kind::Azure(
					proto::agent::Azure {
						kind: Some(proto::agent::azure::Kind::Implicit(
							proto::agent::AzureImplicit {},
						)),
						scopes: vec!["https://graph.microsoft.com/.default".to_string()],
					},
				)),
				credentials: vec![],
			},
			&mut Diagnostics::default(),
		)?;
		let Some(BackendAuthKind::Azure(auth::azure::AzureAuth { scopes, .. })) = auth else {
			panic!("Expected Azure auth, got {auth:?}");
		};
		assert_eq!(scopes, ["https://graph.microsoft.com/.default"]);
		Ok(())
	}

	#[test]
	fn test_concrete_model_route_from_xds() -> Result<(), ProtoError> {
		use proto::agent::backend_reference;
		use proto::agent::model_route::concrete_model::ModelVisibility;
		use proto::agent::model_route::{ConcreteModel, Kind};

		let mut proto_route = proto::agent::ModelRoute {
			key: "default/gpt-5-mini".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 1_704_067_200,
			r#match: Some(proto::agent::model_route::Match {
				model: "gpt-5-mini".to_string(),
			}),
			kind: Some(Kind::ConcreteModel(ConcreteModel {
				model_visibility: ModelVisibility::Internal as i32,
				backend: Some(proto::agent::BackendReference {
					port: 0,
					kind: Some(backend_reference::Kind::Backend(
						"default/openai".to_string(),
					)),
				}),
				backend_policies: vec![],
				..Default::default()
			})),
			ai_policy: Some(proto::agent::backend_policy_spec::Ai {
				transformations: [("model".to_string(), "\"gpt-5-mini\"".to_string())].into(),
				..Default::default()
			}),
			authorization: Some(proto::agent::traffic_policy_spec::Rbac {
				allow: vec!["request.headers['x-model-access'] == 'allowed'".to_string()],
				deny: vec![],
				require: vec![],
			}),
		};

		let (route, listener) = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())?;
		assert_eq!(listener.as_str(), "default/gw.http");
		assert_eq!(route.key.as_str(), "default/gpt-5-mini");
		assert_eq!(route.name.as_str(), "gpt-5-mini");
		let ModelRouteKind::Concrete(model) = route.kind else {
			panic!("expected concrete model route");
		};
		assert_eq!(model.name, "gpt-5-mini");
		assert_eq!(model.created, 1_704_067_200);
		assert_eq!(
			model.visibility,
			llm::model_router::ModelVisibility::Internal
		);
		assert!(model.policies.llm.routes.is_empty());
		assert!(model.policies.authorization.is_some());
		assert!(model.policies.llm.transformations.is_some());
		assert_eq!(
			llm::model_router::classify_route("/v1/messages"),
			Some(llm::RouteType::Messages)
		);
		assert_eq!(model.backend.weight, 1);
		match model.backend.target {
			RouteBackendTarget::Backend(key) => {
				assert_eq!(key.as_str(), "default/openai");
			},
			other => panic!("expected backend target, got {other:?}"),
		}
		proto_route.r#match.as_mut().unwrap().model = "openai/*".to_string();
		let Some(Kind::ConcreteModel(concrete)) = proto_route.kind.as_mut() else {
			unreachable!();
		};
		concrete.discovery_provider = Some("openai".to_string());
		concrete.discovery_provider_config = Some(proto::agent::ai_backend::Provider {
			provider: Some(proto::agent::ai_backend::provider::Provider::Openai(
				Default::default(),
			)),
			..Default::default()
		});
		proto_route.ai_policy.as_mut().unwrap().transformations = [(
			"model".to_string(),
			"llmRequest.model.stripPrefix(\"openai/\")".to_string(),
		)]
		.into();
		let (route, _) = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())?;
		let ModelRouteKind::Concrete(model) = route.kind else {
			panic!("expected concrete model route");
		};
		let discovery = model.discovery.unwrap();
		assert_eq!(discovery.provider, "openai");
		assert!(matches!(
			discovery.provider_config,
			Some(AIProvider::OpenAI(_))
		));
		assert_eq!(
			discovery.transformation.apply("gpt-5-mini").unwrap(),
			"openai/gpt-5-mini"
		);
		Ok(())
	}

	#[test]
	fn test_model_route_rejects_missing_match() {
		use proto::agent::model_route::{ConcreteModel, Kind};

		let proto_route = proto::agent::ModelRoute {
			key: "default/gpt-5-mini".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 0,
			r#match: None,
			kind: Some(Kind::ConcreteModel(ConcreteModel::default())),
			ai_policy: None,
			authorization: None,
		};

		let err = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())
			.expect_err("missing match should be rejected");
		assert!(
			err.to_string().contains("model route match is required"),
			"{err}"
		);
	}

	#[test]
	fn test_virtual_model_route_from_xds() -> Result<(), ProtoError> {
		use proto::agent::model_route::virtual_model::{Routing, Weighted, weighted};
		use proto::agent::model_route::{Kind, VirtualModel};

		let proto_route = proto::agent::ModelRoute {
			key: "default/fast".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 1_704_153_600,
			r#match: Some(proto::agent::model_route::Match {
				model: "fast".to_string(),
			}),
			kind: Some(Kind::VirtualModel(VirtualModel {
				routing: Some(Routing::Weighted(Weighted {
					targets: vec![
						weighted::Target {
							route: None,
							model: "openai/gpt-5-mini".to_string(),
							weight: 40,
							invalid: true,
						},
						weighted::Target {
							route: None,
							model: "anthropic/claude-haiku-4-5".to_string(),
							weight: 60,
							invalid: false,
						},
					],
				})),
			})),
			ai_policy: None,
			authorization: None,
		};

		let (route, listener) = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())?;
		assert_eq!(listener.as_str(), "default/gw.http");
		let ModelRouteKind::Virtual(model) = route.kind else {
			panic!("expected virtual model route");
		};
		assert_eq!(model.name, "fast");
		assert_eq!(model.created, 1_704_153_600);
		assert!(model.llm_policy.routes.is_empty());
		let llm::model_router::VirtualModelRouting::Weighted(targets) = model.routing else {
			panic!("expected weighted routing");
		};
		assert_eq!(targets.len(), 2);
		assert_eq!(targets[0].model, "openai/gpt-5-mini");
		assert_eq!(targets[0].weight, 40);
		assert!(targets[0].invalid);
		assert_eq!(targets[1].model, "anthropic/claude-haiku-4-5");
		assert_eq!(targets[1].weight, 60);
		assert!(!targets[1].invalid);
		Ok(())
	}

	#[test]
	fn test_conditional_model_route_from_xds() -> Result<(), ProtoError> {
		use proto::agent::model_route::virtual_model::{Conditional, Routing, conditional};
		use proto::agent::model_route::{Kind, VirtualModel};

		let proto_route = proto::agent::ModelRoute {
			key: "default/smart".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 0,
			r#match: Some(proto::agent::model_route::Match {
				model: "smart".to_string(),
			}),
			kind: Some(Kind::VirtualModel(VirtualModel {
				routing: Some(Routing::Conditional(Conditional {
					targets: vec![
						conditional::Target {
							route: None,
							model: "gpt-5-large".to_string(),
							when: Some(r#"request.headers["x-tier"] == "premium""#.to_string()),
							invalid: true,
						},
						conditional::Target {
							route: None,
							model: "gpt-5-mini".to_string(),
							when: None,
							invalid: false,
						},
					],
				})),
			})),
			ai_policy: None,
			authorization: None,
		};

		let (route, listener) = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())?;
		assert_eq!(listener.as_str(), "default/gw.http");
		let ModelRouteKind::Virtual(model) = route.kind else {
			panic!("expected virtual model route");
		};
		let llm::model_router::VirtualModelRouting::Conditional(targets) = model.routing else {
			panic!("expected conditional routing");
		};
		assert_eq!(targets.len(), 2);
		assert_eq!(targets[0].model, "gpt-5-large");
		assert!(targets[0].when.is_some());
		assert!(targets[0].invalid);
		assert_eq!(targets[1].model, "gpt-5-mini");
		assert!(targets[1].when.is_none());
		assert!(!targets[1].invalid);
		Ok(())
	}

	#[test]
	fn test_conditional_model_route_rejects_fallback_before_last() {
		use proto::agent::model_route::virtual_model::{Conditional, Routing, conditional};
		use proto::agent::model_route::{Kind, VirtualModel};

		let proto_route = proto::agent::ModelRoute {
			key: "default/smart".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 0,
			r#match: Some(proto::agent::model_route::Match {
				model: "smart".to_string(),
			}),
			kind: Some(Kind::VirtualModel(VirtualModel {
				routing: Some(Routing::Conditional(Conditional {
					targets: vec![
						conditional::Target {
							route: None,
							model: "gpt-5-mini".to_string(),
							when: None,
							invalid: false,
						},
						conditional::Target {
							route: None,
							model: "gpt-5-large".to_string(),
							when: Some("true".to_string()),
							invalid: false,
						},
					],
				})),
			})),
			ai_policy: None,
			authorization: None,
		};

		let err = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())
			.expect_err("fallback before last should be rejected");
		assert!(
			err
				.to_string()
				.contains("model route conditional fallback target must be last"),
			"{err}"
		);
	}

	#[test]
	fn test_failover_model_route_from_xds() -> Result<(), ProtoError> {
		use proto::agent::backend_reference;
		use proto::agent::model_route::virtual_model::{Failover, Routing};
		use proto::agent::model_route::{Kind, VirtualModel};

		let proto_route = proto::agent::ModelRoute {
			key: "default/resilient".to_string(),
			listener_key: "default/gw.http".to_string(),
			router_key: String::new(),
			created: 0,
			r#match: Some(proto::agent::model_route::Match {
				model: "resilient".to_string(),
			}),
			kind: Some(Kind::VirtualModel(VirtualModel {
				routing: Some(Routing::Failover(Failover {
					backend: Some(proto::agent::BackendReference {
						port: 0,
						kind: Some(backend_reference::Kind::Backend(
							"default/resilient/failover.http".to_string(),
						)),
					}),
				})),
			})),
			ai_policy: None,
			authorization: None,
		};

		let (route, _) = ModelRoute::from_xds(&proto_route, &mut Diagnostics::default())?;
		let ModelRouteKind::Virtual(model) = route.kind else {
			panic!("expected virtual model route");
		};
		let llm::model_router::VirtualModelRouting::Failover { backend, .. } = model.routing else {
			panic!("expected failover routing");
		};
		assert_eq!(backend.weight, 1);
		assert!(backend.inline_policies.is_empty());
		match backend.target {
			RouteBackendTarget::Backend(key) => {
				assert_eq!(key.as_str(), "default/resilient/failover.http");
			},
			other => panic!("expected backend target, got {other:?}"),
		}
		Ok(())
	}

	#[test]
	fn test_backend_kind_aws_conversion() -> Result<(), ProtoError> {
		use proto::agent::aws_backend::Service;

		let arn = "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc123".to_string();
		let qualifier = Some("v1".to_string());
		let proto_backend = proto::agent::Backend {
			key: "test-ns/aws-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "aws-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Aws(proto::agent::AwsBackend {
				service: Some(Service::AgentCore(proto::agent::AwsAgentCoreBackend {
					agent_runtime_arn: arn.clone(),
					qualifier: qualifier.clone(),
				})),
			})),
			inline_policies: vec![],
		};

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::Aws(name, config) = &bw.backend else {
			panic!("Expected Backend::Aws, got {:?}", bw.backend);
		};
		assert_eq!(name.to_string(), "test-ns/aws-backend");
		assert_eq!(config.region(), "us-east-1");
		assert_eq!(config.service_name(), "bedrock-agentcore");
		assert_eq!(
			config.get_host(),
			"bedrock-agentcore.us-east-1.amazonaws.com"
		);
		let path = config.get_path();
		assert!(path.starts_with("/runtimes/"));
		assert!(path.contains("qualifier=v1"));
		Ok(())
	}

	fn mcp_proto_backend(sse_keep_alive: Option<prost_types::Duration>) -> proto::agent::Backend {
		proto::agent::Backend {
			key: "test-ns/mcp-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "mcp-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Mcp(proto::agent::McpBackend {
				targets: vec![],
				stateful_mode: proto::agent::mcp_backend::StatefulMode::Stateless as i32,
				prefix_mode: proto::agent::mcp_backend::PrefixMode::Conditional as i32,
				failure_mode: proto::agent::mcp_backend::FailureMode::FailClosed as i32,
				sse_keep_alive,
			})),
			inline_policies: vec![],
		}
	}

	#[test]
	fn test_backend_kind_mcp_sse_keep_alive_from_xds() -> Result<(), ProtoError> {
		let proto_backend = mcp_proto_backend(Some(prost_types::Duration {
			seconds: 10,
			nanos: 0,
		}));

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::MCP(_, mcp_backend) = &bw.backend else {
			panic!("Expected Backend::MCP, got {:?}", bw.backend);
		};
		assert_eq!(mcp_backend.sse_keep_alive, Some(Duration::from_secs(10)));
		Ok(())
	}

	#[test]
	fn test_backend_kind_mcp_sse_keep_alive_unset_from_xds() -> Result<(), ProtoError> {
		let proto_backend = mcp_proto_backend(None);

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::MCP(_, mcp_backend) = &bw.backend else {
			panic!("Expected Backend::MCP, got {:?}", bw.backend);
		};
		assert_eq!(mcp_backend.sse_keep_alive, None);
		Ok(())
	}

	#[tokio::test]
	async fn test_vertex_provider_empty_region_is_none() -> Result<(), ProtoError> {
		use proto::agent::ai_backend::Vertex;
		use proto::agent::ai_backend::provider::Provider;

		let proto_backend = proto::agent::Backend {
			key: "test-ns/vertex-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "vertex-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Ai(proto::agent::AiBackend {
				provider_groups: vec![proto::agent::ai_backend::ProviderGroup {
					providers: vec![proto::agent::ai_backend::Provider {
						name: "vertex".to_string(),
						host_override: None,
						path_override: None,
						path_prefix: None,
						base_url: None,
						model_override: None,
						provider_backend: None,
						provider: Some(Provider::Vertex(Vertex {
							model: None,
							region: "".to_string(),
							project_id: "my-project".to_string(),
						})),
						inline_policies: vec![],
					}],
				}],
			})),
			inline_policies: vec![],
		};

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::AI(_, ai_backend) = &bw.backend else {
			panic!("Expected Backend::AI, got {:?}", bw.backend);
		};
		let providers = ai_backend.providers.iter();
		let (provider, _) = providers.iter().next().unwrap();
		let AIProvider::Vertex(vertex) = &provider.provider else {
			panic!("Expected AIProvider::Vertex");
		};
		assert!(vertex.region.is_none(), "empty region should map to None");
		Ok(())
	}

	#[tokio::test]
	async fn test_vertex_provider_with_region() -> Result<(), ProtoError> {
		use proto::agent::ai_backend::Vertex;
		use proto::agent::ai_backend::provider::Provider;

		let proto_backend = proto::agent::Backend {
			key: "test-ns/vertex-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "vertex-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Ai(proto::agent::AiBackend {
				provider_groups: vec![proto::agent::ai_backend::ProviderGroup {
					providers: vec![proto::agent::ai_backend::Provider {
						name: "vertex".to_string(),
						host_override: None,
						path_override: None,
						path_prefix: None,
						base_url: None,
						model_override: None,
						provider_backend: None,
						provider: Some(Provider::Vertex(Vertex {
							model: None,
							region: "us-central1".to_string(),
							project_id: "my-project".to_string(),
						})),
						inline_policies: vec![],
					}],
				}],
			})),
			inline_policies: vec![],
		};

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::AI(_, ai_backend) = &bw.backend else {
			panic!("Expected Backend::AI, got {:?}", bw.backend);
		};
		let providers = ai_backend.providers.iter();
		let (provider, _) = providers.iter().next().unwrap();
		let AIProvider::Vertex(vertex) = &provider.provider else {
			panic!("Expected AIProvider::Vertex");
		};
		assert_eq!(vertex.region.as_deref(), Some("us-central1"));
		Ok(())
	}

	#[tokio::test]
	async fn test_custom_provider_state_from_xds() -> Result<(), ProtoError> {
		use proto::agent::ai_backend::provider::Provider;
		use proto::agent::ai_backend::{Custom, ProviderFormat, ProviderFormatConfig};
		use proto::agent::backend_reference;

		let proto_backend = proto::agent::Backend {
			key: "test-ns/custom-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "custom-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Ai(proto::agent::AiBackend {
				provider_groups: vec![proto::agent::ai_backend::ProviderGroup {
					providers: vec![proto::agent::ai_backend::Provider {
						name: "custom".to_string(),
						host_override: None,
						path_override: None,
						path_prefix: None,
						base_url: None,
						model_override: None,
						provider_backend: Some(proto::agent::BackendReference {
							port: 8000,
							kind: Some(backend_reference::Kind::Service(
								backend_reference::Service {
									namespace: "test-ns".to_string(),
									hostname: "llm-pool.test-ns.inference.cluster.local".to_string(),
								},
							)),
						}),
						provider: Some(Provider::Custom(Custom {
							formats: vec![
								ProviderFormatConfig {
									format: ProviderFormat::Completions as i32,
									path: None,
								},
								ProviderFormatConfig {
									format: ProviderFormat::Messages as i32,
									path: Some("/api/messages".to_string()),
								},
							],
							model: None,
							provider_override: None,
						})),
						inline_policies: vec![],
					}],
				}],
			})),
			inline_policies: vec![],
		};

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::AI(_, ai_backend) = &bw.backend else {
			panic!("Expected Backend::AI, got {:?}", bw.backend);
		};
		let providers = ai_backend.providers.iter();
		let (provider, _) = providers.iter().next().unwrap();
		let AIProvider::Custom(custom) = &provider.provider else {
			panic!("Expected AIProvider::Custom");
		};
		assert_eq!(custom.formats.len(), 2);
		assert!(
			custom
				.formats
				.iter()
				.any(|format| format.format == llm::custom::ProviderFormat::Completions)
		);
		assert!(custom.formats.iter().any(|format| format.format
			== llm::custom::ProviderFormat::Messages
			&& format.path.as_deref() == Some("/api/messages")));
		let Some(SimpleBackendReference::Service { name, port }) = provider.provider_backend.as_ref()
		else {
			panic!("Expected custom provider backend reference to resolve to a Service");
		};
		assert_eq!(name.namespace.as_str(), "test-ns");
		assert_eq!(
			name.hostname.as_str(),
			"llm-pool.test-ns.inference.cluster.local"
		);
		assert_eq!(*port, 8000);
		Ok(())
	}

	#[tokio::test]
	async fn test_provider_preset_from_xds() -> Result<(), ProtoError> {
		use proto::agent::ai_backend::ProviderPreset;
		use proto::agent::ai_backend::provider::Provider;

		let proto_backend = proto::agent::Backend {
			key: "test-ns/ollama-backend".to_string(),
			name: Some(proto::agent::ResourceName {
				name: "ollama-backend".to_string(),
				namespace: "test-ns".to_string(),
				kind: None,
			}),
			kind: Some(proto::agent::backend::Kind::Ai(proto::agent::AiBackend {
				provider_groups: vec![proto::agent::ai_backend::ProviderGroup {
					providers: vec![proto::agent::ai_backend::Provider {
						name: "ollama".to_string(),
						host_override: None,
						path_override: None,
						path_prefix: None,
						base_url: Some("https://ollama.example/v2".to_string()),
						model_override: Some("llama3.3".to_string()),
						provider_backend: None,
						provider: Some(Provider::ProviderPreset(ProviderPreset::Ollama as i32)),
						inline_policies: vec![],
					}],
				}],
			})),
			inline_policies: vec![],
		};

		let bw = backend_with_policies_from_proto(&proto_backend, &mut Diagnostics::default())?;
		let Backend::AI(_, ai_backend) = &bw.backend else {
			panic!("Expected Backend::AI, got {:?}", bw.backend);
		};
		let providers = ai_backend.providers.iter();
		let (provider, _) = providers.iter().next().unwrap();
		let AIProvider::Custom(custom) = &provider.provider else {
			panic!("Expected AIProvider::Custom");
		};
		assert_eq!(custom.provider_override.as_deref(), Some("ollama"));
		assert_eq!(custom.model_override.as_deref(), Some("llama3.3"));
		assert!(custom.supports(llm::custom::ProviderFormat::Responses));
		assert_eq!(
			provider.host_override,
			Some(Target::from(("ollama.example", 443)))
		);
		assert_eq!(provider.path_prefix.as_deref(), Some("/v2"));
		assert_eq!(provider.inline_policies.len(), 1);
		Ok(())
	}

	#[test]
	fn test_provider_connection_precedence() -> Result<(), ProtoError> {
		for base_url in ["http://override.example", "http://override.example/"] {
			let connection = provider_connection_from_url(base_url, 0)?;
			assert_eq!(connection.path_prefix.as_deref(), Some("/"));
		}

		let explicit = resolve_provider_connection(
			Some(llm::custom::ProviderPreset::Ollama),
			Some("https://override.example/v2/"),
			None,
			None,
			false,
			0,
		)?;
		assert_eq!(
			explicit.host_override,
			Some(Target::from(("override.example", 443)))
		);
		assert_eq!(explicit.path_prefix.as_deref(), Some("/v2"));
		assert!(explicit.use_tls);

		let default = resolve_provider_connection(
			Some(llm::custom::ProviderPreset::Ollama),
			None,
			None,
			None,
			false,
			0,
		)?;
		assert_eq!(
			default.host_override,
			Some(Target::from(("localhost", 11434)))
		);
		assert_eq!(default.path_prefix.as_deref(), Some("/v1"));
		assert!(!default.use_tls);

		assert!(
			resolve_provider_connection(
				Some(llm::custom::ProviderPreset::Ollama),
				None,
				None,
				None,
				true,
				0,
			)
			.is_err()
		);
		let workersai = resolve_provider_connection(
			Some(llm::custom::ProviderPreset::Workersai),
			Some("https://api.cloudflare.com/client/v4/accounts/acct/ai/v1"),
			None,
			None,
			false,
			0,
		)?;
		assert_eq!(
			workersai.path_prefix.as_deref(),
			Some("/client/v4/accounts/acct/ai/v1")
		);
		assert!(
			resolve_provider_connection(
				Some(llm::custom::ProviderPreset::Workersai),
				None,
				None,
				None,
				false,
				0,
			)
			.is_err()
		);
		assert!(
			resolve_provider_connection(None, Some("ftp://provider.example"), None, None, false, 0)
				.is_err()
		);
		assert!(
			resolve_provider_connection(
				None,
				Some("https://provider.example?query=value"),
				None,
				None,
				false,
				0
			)
			.is_err()
		);
		Ok(())
	}

	#[test]
	fn test_frontend_policy_spec_metrics() -> Result<(), ProtoError> {
		use crate::types::proto::agent::frontend_policy_spec as fps;

		let spec = proto::agent::FrontendPolicySpec {
			kind: Some(fps::Kind::Metrics(fps::Metrics {
				fields: Some(fps::metrics::Fields {
					add: vec![
						fps::metrics::Field {
							name: "team".to_string(),
							expression: "jwt.team".to_string(),
						},
						fps::metrics::Field {
							name: "org".to_string(),
							expression: r#"request.headers["x-org-id"]"#.to_string(),
						},
					],
				}),
			})),
		};

		let mut diag = Diagnostics::default();
		let policy = frontend_policy_from_proto(&spec, &mut diag)?;
		let FrontendPolicy::Metrics(metrics) = policy else {
			panic!("Expected Metrics policy variant, got: {policy:?}");
		};

		assert_eq!(metrics.add.len(), 2);
		assert!(metrics.add.contains_key("team"), "expected team field");
		assert!(metrics.add.contains_key("org"), "expected org field");
		Ok(())
	}

	#[test]
	fn test_frontend_policy_spec_metrics_empty_fields() -> Result<(), ProtoError> {
		use crate::types::proto::agent::frontend_policy_spec as fps;

		let spec = proto::agent::FrontendPolicySpec {
			kind: Some(fps::Kind::Metrics(fps::Metrics { fields: None })),
		};

		let mut diag = Diagnostics::default();
		let policy = frontend_policy_from_proto(&spec, &mut diag)?;
		let FrontendPolicy::Metrics(metrics) = policy else {
			panic!("Expected Metrics policy variant, got: {policy:?}");
		};

		assert_eq!(metrics.add.len(), 0);
		Ok(())
	}

	#[test]
	fn test_frontend_policy_spec_http_normalize() {
		use crate::types::frontend::PathNormalization;
		use crate::types::proto::agent::frontend_policy_spec as fps;

		let spec = |normalize: &[fps::http::Normalize]| proto::agent::FrontendPolicySpec {
			kind: Some(fps::Kind::Http(fps::Http {
				normalize: normalize.iter().map(|n| *n as i32).collect(),
				..Default::default()
			})),
		};

		let policy = frontend_policy_from_proto(
			&spec(&[
				fps::http::Normalize::MergeSlash,
				fps::http::Normalize::DotSegment,
				fps::http::Normalize::DecodeUnreserved,
				fps::http::Normalize::RejectEscapedSlash,
			]),
			&mut Diagnostics::default(),
		)
		.expect("valid normalize rules");
		let FrontendPolicy::HTTP(http) = policy else {
			panic!("Expected HTTP policy variant, got: {policy:?}");
		};
		assert_eq!(
			http.normalize,
			vec![
				PathNormalization::MergeSlash,
				PathNormalization::DotSegment,
				PathNormalization::DecodeUnreserved,
				PathNormalization::RejectEscapedSlash,
			]
		);

		let err = frontend_policy_from_proto(
			&spec(&[
				fps::http::Normalize::RejectEscapedSlash,
				fps::http::Normalize::UnescapeSlash,
			]),
			&mut Diagnostics::default(),
		)
		.expect_err("conflicting escaped slash rules");
		assert!(err.to_string().contains("mutually exclusive"), "{err}");

		for raw in [fps::http::Normalize::Unspecified as i32, 99] {
			let spec = proto::agent::FrontendPolicySpec {
				kind: Some(fps::Kind::Http(fps::Http {
					normalize: vec![raw],
					..Default::default()
				})),
			};
			let err = frontend_policy_from_proto(&spec, &mut Diagnostics::default())
				.expect_err("unknown normalize value");
			assert!(matches!(err, ProtoError::EnumParse(_)), "{raw}: {err}");
		}
	}

	#[test]
	fn test_convert_webhook_empty_headers() -> Result<(), ProtoError> {
		let wh = proto::agent::backend_policy_spec::ai::Webhook {
			backend: None,
			headers: Default::default(),
			forward_header_matches: vec![],
			failure_mode: 0,
			action: 0,
			inline_policies: vec![],
		};
		let mut diag = Diagnostics::default();
		let result = convert_webhook(&wh, &mut diag, false)?;
		assert!(
			result.headers.is_empty(),
			"empty headers map should produce empty vec"
		);
		assert!(diag.is_empty(), "no warnings expected for empty headers");
		Ok(())
	}

	#[test]
	fn test_convert_webhook_with_headers() -> Result<(), ProtoError> {
		let mut headers = std::collections::HashMap::new();
		headers.insert(
			"x-tenant".to_string(),
			r#"request.headers["x-tenant"]"#.to_string(),
		);
		headers.insert("x-user".to_string(), "jwt.sub".to_string());
		let wh = proto::agent::backend_policy_spec::ai::Webhook {
			backend: None,
			headers,
			forward_header_matches: vec![],
			failure_mode: 0,
			action: 0,
			inline_policies: vec![],
		};
		let mut diag = Diagnostics::default();
		let result = convert_webhook(&wh, &mut diag, false)?;
		assert_eq!(result.headers.len(), 2, "both headers should be parsed");
		// Verify header names are valid
		let names: std::collections::HashSet<_> =
			result.headers.iter().map(|(h, _)| h.to_string()).collect();
		assert!(
			names.contains("x-tenant"),
			"x-tenant header name should be present"
		);
		assert!(
			names.contains("x-user"),
			"x-user header name should be present"
		);
		assert!(diag.is_empty(), "no warnings expected for valid headers");
		Ok(())
	}

	#[test]
	fn test_convert_webhook_path_pseudo_header() -> Result<(), ProtoError> {
		let mut headers = std::collections::HashMap::new();
		headers.insert(":path".to_string(), r#""/custom/guardrail""#.to_string());
		let wh = proto::agent::backend_policy_spec::ai::Webhook {
			backend: None,
			headers,
			forward_header_matches: vec![],
			failure_mode: 0,
			action: 0,
			inline_policies: vec![],
		};
		let mut diag = Diagnostics::default();
		let result = convert_webhook(&wh, &mut diag, false)?;
		assert_eq!(result.headers.len(), 1);
		// :path is a valid pseudo-header
		let p = &result.headers[0];
		assert_eq!(p.0.to_string(), ":path");
		assert!(
			diag.is_empty(),
			"no warnings expected for valid :path pseudo-header"
		);
		Ok(())
	}

	#[test]
	fn test_convert_webhook_invalid_header_names_skipped() {
		let mut headers = std::collections::HashMap::new();
		headers.insert("x-valid".to_string(), "request.path".to_string());
		headers.insert("\0invalid".to_string(), "request.path".to_string());
		headers.insert("".to_string(), "request.path".to_string());
		let wh = proto::agent::backend_policy_spec::ai::Webhook {
			backend: None,
			headers,
			forward_header_matches: vec![],
			failure_mode: 0,
			action: 0,
			inline_policies: vec![],
		};
		let mut diag = Diagnostics::default();
		// convert_webhook returns Result, but invalid header names produce warnings not errors
		let result = convert_webhook(&wh, &mut diag, false)
			.expect("invalid header names should produce warnings, not errors");
		assert_eq!(
			result.headers.len(),
			1,
			"only the valid header should be kept"
		);
		assert_eq!(result.headers[0].0.to_string(), "x-valid");
		assert!(
			!diag.is_empty(),
			"warnings expected for invalid header names"
		);
		assert!(
			diag
				.into_warnings()
				.iter()
				.any(|w| w.contains("skipping webhook header"))
		);
	}

	#[tokio::test]
	async fn server_tls_config_from_proto_maps_spiffe_source() {
		use proto::agent::tls_config::{CertificateSource, MtlsMode};

		// mtls_mode is ignored for SPIFFE (client SVIDs are always required); a non-Strict mode warns.
		let tls = proto::agent::TlsConfig {
			certificate_source: CertificateSource::Spiffe as i32,
			mtls_mode: MtlsMode::Disable as i32,
			..Default::default()
		};
		let mut diags = Diagnostics::default();
		let cfg =
			server_tls_config_from_proto(&tls, &mut diags, crate::DynamicCaCertCacheConfig::default());

		let err = cfg
			.config_for(None, None, None)
			.await
			.expect_err("SPIFFE config_for should require a SpiffeClient");
		assert!(
			err.to_string().contains("SPIFFE source is required"),
			"unexpected error: {err}"
		);

		assert!(
			diags
				.warnings
				.iter()
				.any(|w| w.contains("mtls_mode is ignored for SPIFFE")),
			"expected the mtls_mode-ignored warning, got {:?}",
			diags.warnings
		);

		// Strict is the clean path the controller emits for SPIFFE: no warning.
		let strict = proto::agent::TlsConfig {
			certificate_source: CertificateSource::Spiffe as i32,
			mtls_mode: MtlsMode::Strict as i32,
			..Default::default()
		};
		let mut strict_diags = Diagnostics::default();
		let _ = server_tls_config_from_proto(
			&strict,
			&mut strict_diags,
			crate::DynamicCaCertCacheConfig::default(),
		);
		assert!(
			strict_diags.warnings.is_empty(),
			"Strict mtls_mode should not warn for SPIFFE, got {:?}",
			strict_diags.warnings
		);
	}

	#[test]
	fn backend_policy_from_proto_maps_spiffe_source() {
		use crate::http::backendtls::BackendTLSSource;
		use crate::types::proto::agent::backend_policy_spec as bps;

		let spec = proto::agent::BackendPolicySpec {
			kind: Some(bps::Kind::BackendTls(bps::BackendTls {
				certificate_source: bps::backend_tls::CertificateSource::Spiffe as i32,
				verify_subject_alt_names: vec!["spiffe://example.org/ns/default/sa/upstream".to_string()],
				..Default::default()
			})),
		};
		let policy = backend_policy_from_proto(&spec, &mut Diagnostics::default())
			.expect("backend TLS policy should translate");

		let BackendTrafficPolicy::BackendTLS(bt) = policy else {
			panic!("expected a BackendTLS policy");
		};
		let BackendTLSSource::Spiffe(spiffe) = bt.source else {
			panic!("expected a SPIFFE-sourced upstream TLS config");
		};
		assert_eq!(
			spiffe.verify_sans,
			vec!["spiffe://example.org/ns/default/sa/upstream".to_string()]
		);
	}

	#[test]
	fn backend_policy_from_proto_invalid_tls_fails_closed() {
		use crate::http::backendtls::BackendTLSSource;
		use crate::types::proto::agent::backend_policy_spec as bps;

		let spec = proto::agent::BackendPolicySpec {
			kind: Some(bps::Kind::BackendTls(bps::BackendTls {
				certificate_source: bps::backend_tls::CertificateSource::Spiffe as i32,
				verification: bps::backend_tls::VerificationMode::InsecureAll as i32,
				..Default::default()
			})),
		};
		let mut diagnostics = Diagnostics::default();
		let policy = backend_policy_from_proto(&spec, &mut diagnostics)
			.expect("an invalid backend TLS policy should still be stored");

		let BackendTrafficPolicy::BackendTLS(bt) = policy else {
			panic!("expected a BackendTLS policy");
		};
		assert!(matches!(bt.source, BackendTLSSource::Invalid(_)));
		assert_eq!(diagnostics.into_warnings().len(), 1);
	}

	#[cfg(feature = "fips")]
	#[test]
	fn fips_backend_policy_from_proto_non_approved_group_fails_closed() {
		use crate::http::backendtls::BackendTLSSource;
		use crate::types::proto::agent::backend_policy_spec as bps;

		let spec = proto::agent::BackendPolicySpec {
			kind: Some(bps::Kind::BackendTls(bps::BackendTls {
				verification: bps::backend_tls::VerificationMode::InsecureAll as i32,
				key_exchange_groups: vec![proto::agent::tls_config::KeyExchangeGroup::X25519 as i32],
				..Default::default()
			})),
		};
		let mut diagnostics = Diagnostics::default();
		let policy = backend_policy_from_proto(&spec, &mut diagnostics)
			.expect("a non-approved backend TLS policy should still be stored");

		let BackendTrafficPolicy::BackendTLS(bt) = policy else {
			panic!("expected a BackendTLS policy");
		};
		let BackendTLSSource::Invalid(err) = bt.source else {
			panic!("expected an invalid backend TLS source");
		};
		assert!(
			err.contains("X25519"),
			"error should name the group, got: {err}"
		);
		assert_eq!(diagnostics.into_warnings().len(), 1);
	}

	#[cfg(feature = "fips")]
	#[rstest::rstest]
	#[case::cipher_suite(
		vec![proto::agent::tls_config::CipherSuite::TlsChacha20Poly1305Sha256 as i32],
		vec![],
		"TLS_CHACHA20_POLY1305_SHA256"
	)]
	#[case::key_exchange_group(
		vec![],
		vec![proto::agent::tls_config::KeyExchangeGroup::X25519 as i32],
		"X25519"
	)]
	fn fips_frontend_policy_from_proto_non_approved_tls_warns(
		#[case] cipher_suites: Vec<i32>,
		#[case] key_exchange_groups: Vec<i32>,
		#[case] expected: &str,
	) {
		use crate::types::proto::agent::frontend_policy_spec as fps;

		let spec = proto::agent::FrontendPolicySpec {
			kind: Some(fps::Kind::Tls(fps::Tls {
				cipher_suites,
				key_exchange_groups,
				..Default::default()
			})),
		};
		let mut diagnostics = Diagnostics::default();
		let policy = frontend_policy_from_proto(&spec, &mut diagnostics)
			.expect("a non-approved frontend TLS policy should still be stored");

		assert!(matches!(policy, FrontendPolicy::TLS(_)));
		let warnings = diagnostics.into_warnings();
		assert_eq!(warnings.len(), 1, "{warnings:?}");
		assert!(
			warnings[0].contains(expected),
			"warning should name {expected}, got: {}",
			warnings[0]
		);
	}

	#[test]
	fn frontend_policy_from_proto_approved_tls_does_not_warn() {
		use crate::types::proto::agent::frontend_policy_spec as fps;

		let spec = proto::agent::FrontendPolicySpec {
			kind: Some(fps::Kind::Tls(fps::Tls {
				cipher_suites: vec![proto::agent::tls_config::CipherSuite::TlsAes128GcmSha256 as i32],
				key_exchange_groups: vec![proto::agent::tls_config::KeyExchangeGroup::P256 as i32],
				..Default::default()
			})),
		};
		let mut diagnostics = Diagnostics::default();
		frontend_policy_from_proto(&spec, &mut diagnostics).expect("valid frontend TLS policy");
		assert!(diagnostics.into_warnings().is_empty());
	}

	#[test]
	fn compression_from_proto() {
		use proto::agent::traffic_policy_spec::Compression as ProtoCompression;
		use proto::agent::traffic_policy_spec::compression::{
			Algorithm, Request, RequestDecompression, Response, ResponseCompression,
		};

		use crate::http::compression::CompressionAlgorithm;

		let spec = |response: Vec<i32>, request: Vec<i32>| proto::agent::TrafficPolicySpec {
			phase: proto::agent::traffic_policy_spec::PolicyPhase::Route as i32,
			kind: Some(proto::agent::traffic_policy_spec::Kind::Compression(
				ProtoCompression {
					response: Some(Response {
						compress: Some(ResponseCompression {
							algorithms: response,
						}),
					}),
					request: Some(Request {
						decompress: Some(RequestDecompression {
							algorithms: request,
						}),
					}),
				},
			)),
		};

		let policy = traffic_policy_from_proto(
			&spec(
				vec![Algorithm::Zstd as i32, Algorithm::Brotli as i32],
				vec![Algorithm::Gzip as i32],
			),
			None,
			&mut Diagnostics::default(),
		)
		.unwrap();
		let TrafficPolicy::Compression(policy) = policy else {
			panic!("expected compression policy");
		};
		let compression = &policy.iter().next().unwrap().pol;
		assert_eq!(
			compression
				.response
				.as_ref()
				.and_then(|r| r.compress.as_ref())
				.unwrap()
				.algorithms,
			vec![CompressionAlgorithm::Zstd, CompressionAlgorithm::Brotli]
		);
		assert_eq!(
			compression
				.request
				.as_ref()
				.and_then(|r| r.decompress.as_ref())
				.unwrap()
				.algorithms,
			vec![CompressionAlgorithm::Gzip]
		);

		let gzip = || vec![Algorithm::Gzip as i32];
		for (response, request) in [
			(vec![99], gzip()),
			(gzip(), vec![Algorithm::Gzip as i32, 99]),
			(vec![], gzip()),
			(gzip(), vec![]),
		] {
			assert!(
				traffic_policy_from_proto(&spec(response, request), None, &mut Diagnostics::default())
					.is_err(),
				"unknown or empty algorithms must be rejected"
			);
		}
	}
}
