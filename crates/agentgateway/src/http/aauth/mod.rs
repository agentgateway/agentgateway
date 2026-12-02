//! AAuth (HTTP Message Signature) authentication policy.
//!
//! Verifies incoming requests per [draft-hardt-oauth-aauth-protocol] and
//! [draft-hardt-httpbis-signature-key]. Three signature-key schemes are supported:
//!
//! - **`hwk`** (Header Web Key): pseudonymous; the public key is inlined in the `Signature-Key`
//!   header. No identity claim — useful for abuse prevention without authentication.
//! - **`jwks_uri`**: identified; the verifier fetches the signer's metadata from
//!   `{id}/.well-known/{dwk}`, follows `jwks_uri`, and selects a key by `kid`. Establishes
//!   agent identity without an authorization token.
//! - **`jwt`** (priority): authorized; the `Signature-Key` carries a JWT whose `cnf.jwk` binds
//!   the HTTP-signing key (RFC 7800). The JWT itself is verified against the issuer's JWKS.
//!
//! [draft-hardt-oauth-aauth-protocol]: https://datatracker.ietf.org/doc/draft-hardt-oauth-aauth-protocol/
//! [draft-hardt-httpbis-signature-key]: https://datatracker.ietf.org/doc/draft-hardt-httpbis-signature-key/

use std::collections::HashMap;

use ::cel::types::dynamic::DynamicType;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, ThumbprintHash};
use serde_json::{Map, Value};

use self::discovery::{JwksCache, validate_discovery_id, validate_dwk, validate_issuer};
use self::sig::SignatureKey;
use crate::crypto::ed25519::PublicKey;
use crate::http::{Body, BodyInspection, PolicyResponse, Request};
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, ProxyResponseReason, dtrace};
use crate::store::RequestPolicyTrait;
use crate::telemetry::log::RequestLog;
use crate::{apply, *}; // brings in apply, JsonSchema (under `schema` feature), schema_de!, schema_enum!, etc.

mod discovery;
mod sig;
mod tokens;

#[cfg(test)]
mod tests;

/// Captured by `dtrace::pol_result!` from the calling scope — referenced indirectly via
/// macro expansion, not directly in this file, so `dead_code` is the wrong lint.
const TRACE_POLICY_KIND: &str = "aauth";

/// Default clock skew tolerance for `Signature-Input;created` (seconds).
const DEFAULT_TIMESTAMP_TOLERANCE: u64 = 60;

// ────────────────────────────────────────────────────────────────────────────
// Config (deserializable)
// ────────────────────────────────────────────────────────────────────────────

/// User-facing AAuth policy configuration. Parsed from YAML and turned into [`AAuth`] via
/// [`LocalAAuthConfig::try_build`].
#[apply(schema_de!)]
pub struct LocalAAuthConfig {
	/// Controls whether requests must carry a valid AAuth signature.
	#[serde(default)]
	pub mode: Mode,

	/// Minimum acceptable signature-key scheme.
	///
	/// Ordered by strength: `hwk` < `jwks` < `agentJwt`. A request signed with a stronger
	/// scheme always satisfies a weaker requirement. These are policy levels, not wire tokens:
	/// `jwks` is satisfied by a `Signature-Key` scheme of `jwks_uri` (or `jwt`), and `agentJwt`
	/// by the `jwt` scheme.
	#[serde(default)]
	pub required_scheme: RequiredScheme,

	/// Maximum permitted clock skew in seconds between the signer's `created` timestamp and
	/// local time. Defaults to 60.
	#[serde(default = "default_timestamp_tolerance")]
	pub timestamp_tolerance: u64,

	/// Accept `http://` loopback URLs as `jwks_uri` discovery identifiers and token issuers.
	///
	/// Intended for local development against `http://localhost` only. Production deployments
	/// MUST leave this `false` — enabling it lets unauthenticated HTTP origins pose as AAuth
	/// servers.
	#[serde(default)]
	pub allow_insecure_http_issuer: bool,
}

fn default_timestamp_tolerance() -> u64 {
	DEFAULT_TIMESTAMP_TOLERANCE
}

/// Controls how missing or invalid signatures are handled.
#[apply(schema_enum!)]
#[cfg_attr(feature = "schema", schemars(rename = "AAuthMode"))]
#[derive(Default)]
pub enum Mode {
	/// Require a valid AAuth signature meeting `requiredScheme`. Reject otherwise.
	/// This is the default.
	#[default]
	Strict,
	/// Verify the signature if present, but allow unsigned requests through.
	/// Useful for incremental rollout — log first, enforce later.
	Optional,
	/// Verify the signature if present, but allow requests with invalid signatures through.
	/// Useful for extracting AAuth claims for observability without enforcing — verification
	/// outcome is still recorded in logs.
	Permissive,
}

/// Minimum scheme strength accepted by the policy.
///
/// Strength hierarchy (low → high): `hwk` < `jwks` < `agentJwt`. A request signed at
/// level N satisfies any requirement at level ≤ N.
///
/// **Naming note:** the policy values here (`hwk`, `jwks`, `agentJwt`) are policy-level
/// identifiers for *categories* of signing schemes, NOT the on-the-wire Signature-Key
/// scheme tokens defined by draft-hardt-httpbis-signature-key. The mapping is:
///
/// | Policy value | Accepted `Signature-Key` schemes on the wire        |
/// |--------------|------------------------------------------------------|
/// | `hwk`        | any (`hwk`, `jwks_uri`, or `jwt`)                    |
/// | `jwks`       | `jwks_uri` or `jwt` — the bare `jwks` token is NOT  |
/// |              | a valid wire scheme and is rejected by the verifier  |
/// | `agentJwt`   | `jwt` (with `typ=aa-agent+jwt` or `typ=aa-auth+jwt`) |
///
/// `agentJwt` is the strongest level we support today; an `aa-auth+jwt` (authorization
/// token) is accepted at this level because it embeds the same agent identity that
/// `aa-agent+jwt` does. The gateway does not currently issue or require auth tokens
/// (draft-hardt-oauth-aauth-protocol §6.6 `requirement=auth-token`); agent identity is
/// the only token-level guarantee enforced.
#[apply(schema_enum!)]
#[cfg_attr(feature = "schema", schemars(rename = "AAuthRequiredScheme"))]
#[derive(Default)]
pub enum RequiredScheme {
	/// Accepts any signed request — pseudonymous `hwk`, identified `jwks_uri`, or
	/// JWT-bound `jwt`.
	#[default]
	Hwk,
	/// Requires identified scheme or stronger. On the wire this means
	/// `Signature-Key: ...=jwks_uri;...` or `Signature-Key: ...=jwt;...` — the bare
	/// `scheme=jwks` (used by some pre-04 drafts) is not a valid wire form and is
	/// rejected by the verifier.
	Jwks,
	/// Requires a JWT-bound signing key (`Signature-Key: ...=jwt;jwt="..."`). The JWT's
	/// `typ` may be `aa-agent+jwt` (agent identity) or `aa-auth+jwt` (authorization);
	/// both satisfy this requirement because both carry verified agent identity.
	///
	/// On rejection, the gateway advertises `AAuth-Requirement: requirement=agent-token`
	/// per draft-hardt-oauth-aauth-protocol §6.3.
	AgentJwt,
}

/// The Signature-Key scheme a request was signed under, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignatureScheme {
	/// Pseudonymous: an inline public key with no identity claim.
	Hwk,
	/// Identified: a key discovered via the agent's `/.well-known/...` document.
	Jwks,
	/// A key bound to a verified agent or auth token (`cnf.jwk`).
	Jwt,
}

impl SignatureScheme {
	fn parse(scheme: &str) -> Result<Self, Error> {
		match scheme {
			"hwk" => Ok(Self::Hwk),
			"jwks_uri" => Ok(Self::Jwks),
			"jwt" => Ok(Self::Jwt),
			other => Err(Error::invalid_signature(format!(
				"unsupported signature scheme: {other}"
			))),
		}
	}

	fn name(self) -> &'static str {
		match self {
			Self::Hwk => "hwk",
			Self::Jwks => "jwks_uri",
			Self::Jwt => "jwt",
		}
	}
}

impl RequiredScheme {
	/// Whether a verification result satisfies this requirement.
	fn allows(self, presented: SignatureScheme) -> bool {
		use RequiredScheme::*;
		use SignatureScheme as S;
		matches!(
			(self, presented),
			(Hwk, _) | (Jwks, S::Jwks | S::Jwt) | (AgentJwt, S::Jwt)
		)
	}

	fn challenge_token(self) -> &'static str {
		match self {
			RequiredScheme::Hwk => "pseudonym",
			RequiredScheme::Jwks => "identity",
			RequiredScheme::AgentJwt => "agent-token",
		}
	}
}

// ────────────────────────────────────────────────────────────────────────────
// Runtime policy
// ────────────────────────────────────────────────────────────────────────────

/// Realized AAuth policy. Holds the verifier configuration and the JWKS cache.
///
/// JWKS fetches are performed via the per-request [`PolicyClient`] passed into
/// [`RequestPolicyTrait::apply`], so the policy itself does not hold a client handle.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AAuth {
	mode: Mode,
	required_scheme: RequiredScheme,
	timestamp_tolerance: u64,
	allow_insecure_http_issuer: bool,
	#[serde(skip)]
	jwks_cache: JwksCache,
}

impl LocalAAuthConfig {
	pub fn try_build(self) -> AAuth {
		AAuth {
			mode: self.mode,
			required_scheme: self.required_scheme,
			timestamp_tolerance: self.timestamp_tolerance,
			allow_insecure_http_issuer: self.allow_insecure_http_issuer,
			jwks_cache: JwksCache::default(),
		}
	}
}

impl AAuth {
	#[cfg(test)]
	pub fn new(
		mode: Mode,
		required_scheme: RequiredScheme,
		timestamp_tolerance: u64,
		allow_insecure_http_issuer: bool,
	) -> Self {
		Self {
			mode,
			required_scheme,
			timestamp_tolerance,
			allow_insecure_http_issuer,
			jwks_cache: JwksCache::default(),
		}
	}

	/// Build the value of the `AAuth-Requirement` response header advertised on
	/// insufficient-scheme rejections, per draft-hardt-oauth-aauth-protocol §6.
	///
	/// The value is an RFC 8941 Structured Field Dictionary keyed by `requirement=<token>`.
	/// We only emit identity-level challenges (`pseudonym` / `identity` / `agent-token`);
	/// `requirement=auth-token` (which would also carry `resource-token` / `auth-server`
	/// parameters) is not supported because the gateway does not currently mint or
	/// require authorization tokens.
	pub fn build_challenge_response(&self) -> String {
		format!("requirement={}", self.required_scheme.challenge_token())
	}
}

// ────────────────────────────────────────────────────────────────────────────
// CEL-visible claims
// ────────────────────────────────────────────────────────────────────────────

/// AAuth claims exposed to CEL expressions as `aauth.*`.
///
/// Common fields populated by the policy:
/// - `scheme`: one of `hwk`, `jwks_uri`, `jwt`.
/// - `agent`: the agent identifier (jwks `id`, agent-token `iss`, auth-token `agent`).
/// - `agent_delegate`: the agent token's stable `sub` (agent+jwt only).
/// - `user`: the user the agent acts for (auth+jwt only).
/// - `scope`: array of granted scopes (auth+jwt only).
/// - `token_type`: `agent+jwt` or `auth+jwt`.
/// - `thumbprint`: RFC 7638 thumbprint of the signing key.
/// - `jwt_claims`: full JWT claims object for downstream policy decisions.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "Map<String, Value>"))]
pub struct AAuthClaims {
	pub inner: Map<String, Value>,
}

impl DynamicType for AAuthClaims {
	fn auto_materialize(&self) -> bool {
		true
	}

	fn materialize(&self) -> cel::Value<'_> {
		self.inner.materialize()
	}

	fn field(&self, field: &str) -> Option<cel::Value<'_>> {
		self.inner.field(field)
	}
}

// ────────────────────────────────────────────────────────────────────────────
// Policy error
// ────────────────────────────────────────────────────────────────────────────

/// Outcome of a failed AAuth verification, used to shape the 401 response.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("invalid_signature: {description}")]
	InvalidSignature {
		description: String,
		required_components: Option<Vec<&'static str>>,
	},

	#[error("invalid_agent_token: {0}")]
	InvalidAgentToken(String),

	#[error("invalid_auth_token: {0}")]
	InvalidAuthToken(String),

	#[error("insufficient authentication level")]
	InsufficientLevel { challenge: String },
}

impl Error {
	fn invalid_signature(description: impl Into<String>) -> Self {
		Error::InvalidSignature {
			description: description.into(),
			required_components: None,
		}
	}

	fn invalid_signature_with_required(description: impl Into<String>) -> Self {
		Error::InvalidSignature {
			description: description.into(),
			required_components: Some(vec!["@method", "@authority", "@path", "signature-key"]),
		}
	}
}

// ────────────────────────────────────────────────────────────────────────────
// Apply (the actual policy logic)
// ────────────────────────────────────────────────────────────────────────────

impl AAuth {
	async fn apply_inner(&self, req: &mut Request, client: &PolicyClient) -> Result<(), Error> {
		let has_signature = ["signature-key", "signature-input", "signature"]
			.iter()
			.all(|h| req.headers().contains_key(*h));
		if !has_signature {
			return match self.mode {
				Mode::Strict => Err(Error::invalid_signature("missing signature headers")),
				Mode::Optional | Mode::Permissive => Ok(()),
			};
		}

		let sig_key = req
			.headers()
			.get("signature-key")
			.and_then(|h| h.to_str().ok())
			.ok_or_else(|| Error::invalid_signature("signature-key header is not valid text"))
			.and_then(|h| {
				sig::parse_signature_key(h).map_err(|e| Error::invalid_signature(e.to_string()))
			})?;
		let scheme = SignatureScheme::parse(&sig_key.scheme)?;
		if !self.required_scheme.allows(scheme) {
			return Err(Error::InsufficientLevel {
				challenge: self.build_challenge_response(),
			});
		}

		// `signed_authority` is what the client used as `@authority`: the request-line authority
		// (HTTP/2 `:authority`), falling back to `Host` (RFC 9421 §2.2.3). `audience` is the
		// resource the request addresses; auth tokens must be issued for it.
		let signed_authority = req
			.uri()
			.authority()
			.map(|a| a.as_str().to_owned())
			.or_else(|| {
				req
					.headers()
					.get(http::header::HOST)
					.and_then(|h| h.to_str().ok())
					.map(str::to_owned)
			})
			.ok_or_else(|| Error::invalid_signature("missing request authority"))?;
		let request_scheme = req.uri().scheme().map(|s| s.as_str()).unwrap_or("https");
		let audience = format!("{request_scheme}://{signed_authority}");

		// Everything that does not need the key runs first, so a stale or malformed signature
		// never triggers a key fetch.
		let headers = snapshot_headers_for_signature(req.headers());
		let prepared = sig::prepare(
			req.method().as_str(),
			&signed_authority,
			req.uri().path(),
			req.uri().query(),
			&headers,
			&sig_key,
			self.timestamp_tolerance,
		)
		.map_err(map_signing_error)?;

		let (signing_jwk, agent, token) = match scheme {
			SignatureScheme::Hwk => (hwk_jwk(&sig_key)?, None, None),
			SignatureScheme::Jwks => {
				let param = |name: &str| {
					sig_key.params.get(name).ok_or_else(|| {
						Error::invalid_signature(format!("jwks_uri: missing '{name}' parameter"))
					})
				};
				let (id, kid, dwk) = (param("id")?, param("kid")?, param("dwk")?);
				validate_discovery_id(id, self.allow_insecure_http_issuer)
					.and_then(|()| validate_dwk(dwk))
					.map_err(Error::invalid_signature)?;
				let jwk = self
					.jwks_cache
					.get(client, id, dwk, kid, self.allow_insecure_http_issuer)
					.await
					.map_err(Error::invalid_signature)?;
				(jwk, Some(id.clone()), None)
			},
			SignatureScheme::Jwt => {
				let jwt = sig_key.params.get("jwt").ok_or_else(|| {
					Error::InvalidAuthToken("jwt scheme missing 'jwt' parameter".to_string())
				})?;
				let unverified = tokens::peek(jwt)?;
				let kind = unverified.kind;
				validate_issuer(&unverified.issuer, self.allow_insecure_http_issuer)
					.map_err(|e| kind.error(e))?;
				let issuer_key = self
					.jwks_cache
					.get(
						client,
						&unverified.issuer,
						kind.dwk(),
						&unverified.kid,
						self.allow_insecure_http_issuer,
					)
					.await
					.map_err(|e| kind.error(e))?;
				let token = unverified.verify(&issuer_key, &audience)?;
				(
					token.cnf_jwk.clone(),
					Some(token.agent.clone()),
					Some(token),
				)
			},
		};

		let public_key = ed25519_public_key(&signing_jwk).map_err(|e| match &token {
			Some(token) => token.kind.error(format!("invalid cnf.jwk: {e}")),
			None => Error::invalid_signature(e),
		})?;
		prepared.verify(&public_key).map_err(map_signing_error)?;

		// A signature over `content-digest` only protects the body if the body matches it.
		// Buffer and check it only in that case, and only after the signature is valid.
		if prepared.covers_content_digest {
			let digest = headers.get("content-digest").cloned().unwrap_or_default();
			let body = match crate::http::inspect_body(req).await {
				Ok(BodyInspection::Complete(body)) => body,
				Ok(BodyInspection::Partial(_)) => {
					return Err(Error::invalid_signature(
						"request body exceeds the buffer limit; cannot verify content-digest",
					));
				},
				Err(e) => {
					return Err(Error::invalid_signature(format!(
						"failed to read request body: {e}"
					)));
				},
			};
			sig::verify_content_digest(&digest, &body).map_err(map_signing_error)?;
		}

		let mut claims = Map::new();
		claims.insert("scheme".into(), scheme.name().into());
		claims.insert(
			"thumbprint".into(),
			signing_jwk
				.thumbprint(ThumbprintHash::SHA256)
				.unwrap_or_default()
				.into(),
		);
		if let Some(agent) = agent {
			claims.insert("agent".into(), agent.into());
		}
		if let Some(token) = token {
			if let Some(delegate) = token.agent_delegate {
				claims.insert("agent_delegate".into(), delegate.into());
			}
			if let Some(user) = token.user {
				claims.insert("user".into(), user.into());
			}
			if let Some(scopes) = token.scopes {
				claims.insert("scope".into(), scopes.into());
			}
			claims.insert("token_type".into(), token.kind.name().into());
			claims.insert("jwt_claims".into(), Value::Object(token.claims));
		}
		req.extensions_mut().insert(AAuthClaims { inner: claims });
		Ok(())
	}
}

// ────────────────────────────────────────────────────────────────────────────
// Trait integration
// ────────────────────────────────────────────────────────────────────────────

impl RequestPolicyTrait for AAuth {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut Request,
	) -> Result<PolicyResponse, ProxyError> {
		match self.apply_inner(req, client).await {
			Ok(()) => {
				if let Some(claims) = req.extensions().get::<AAuthClaims>() {
					let field = |k: &str| {
						claims
							.inner
							.get(k)
							.and_then(Value::as_str)
							.map(String::from)
					};
					log.aauth_scheme = field("scheme");
					log.aauth_agent = field("agent");
				}
				dtrace::pol_result!(dtrace::Info, Apply, "verified AAuth signature");
				Ok(PolicyResponse::default())
			},
			// Permissive mode reports the failure but lets the request through unauthenticated.
			// No claims are inserted because the signature wasn't validated.
			Err(e) if self.mode == Mode::Permissive => {
				dtrace::pol_result!(
					dtrace::Warn,
					Skip,
					"AAuth verification failed in permissive mode: {e}"
				);
				Ok(PolicyResponse::default())
			},
			Err(e) => {
				dtrace::pol_result!(dtrace::Error, Apply, "AAuth rejected request: {e}");
				let resp = render_error_response(e);
				Err(ProxyError::direct_response_from(
					ProxyResponseReason::AAuth,
					resp,
				))
			},
		}
	}
}

// ────────────────────────────────────────────────────────────────────────────
// Helpers
// ────────────────────────────────────────────────────────────────────────────

/// The inline key of an `hwk` Signature-Key, as a JWK.
fn hwk_jwk(sig_key: &SignatureKey) -> Result<Jwk, Error> {
	let param = |name: &str| {
		sig_key
			.params
			.get(name)
			.ok_or_else(|| Error::invalid_signature(format!("hwk: missing '{name}' parameter")))
	};
	let jwk = serde_json::json!({ "kty": param("kty")?, "crv": param("crv")?, "x": param("x")? });
	serde_json::from_value(jwk).map_err(|e| Error::invalid_signature(format!("invalid hwk key: {e}")))
}

/// AAuth HTTP signatures are Ed25519 only.
fn ed25519_public_key(jwk: &Jwk) -> Result<PublicKey, String> {
	match &jwk.algorithm {
		AlgorithmParameters::OctetKeyPair(p) if p.curve == EllipticCurve::Ed25519 => URL_SAFE_NO_PAD
			.decode(&p.x)
			.ok()
			.and_then(|bytes| PublicKey::from_bytes(&bytes))
			.ok_or_else(|| "invalid Ed25519 public key".to_string()),
		_ => Err("signing key must be OKP/Ed25519".to_string()),
	}
}

fn snapshot_headers_for_signature(headers: &::http::HeaderMap) -> HashMap<String, String> {
	let mut header_map = HashMap::with_capacity(headers.len());
	for (name, value) in headers {
		if let Ok(s) = value.to_str() {
			header_map
				.entry(name.as_str().to_owned())
				.and_modify(|existing: &mut String| {
					existing.push_str(", ");
					existing.push_str(s.trim());
				})
				.or_insert_with(|| s.trim().to_owned());
		}
	}
	header_map
}

/// Name the required components in the response when coverage is what failed.
fn map_signing_error(error: sig::Error) -> Error {
	match error {
		sig::Error::MissingComponent(_) => Error::invalid_signature_with_required(error.to_string()),
		_ => Error::invalid_signature(error.to_string()),
	}
}

/// Build the 401 response for a rejected AAuth request.
fn render_error_response(error: Error) -> ::http::Response<Body> {
	use ::http::{Response as HttpResponse, StatusCode};
	use serde_json::json;

	let (status, body, extra_header): (StatusCode, Value, Option<(&'static str, String)>) =
		match error {
			Error::InsufficientLevel { challenge } => (
				StatusCode::UNAUTHORIZED,
				json!({}),
				// `AAuth-Requirement` is the spec-defined challenge header
				// (draft-hardt-oauth-aauth-protocol §6); the value is an RFC 8941
				// Structured Field Dictionary built by `build_challenge_response`.
				Some(("AAuth-Requirement", challenge)),
			),
			Error::InvalidSignature {
				description,
				required_components,
			} => {
				let mut body = json!({
					"error": "invalid_signature",
					"error_description": description,
				});
				if let Some(rc) = required_components {
					body["required_components"] = json!(rc);
				}
				(StatusCode::UNAUTHORIZED, body, None)
			},
			Error::InvalidAgentToken(description) => (
				StatusCode::UNAUTHORIZED,
				json!({
					"error": "invalid_agent_token",
					"error_description": description,
				}),
				None,
			),
			Error::InvalidAuthToken(description) => (
				StatusCode::UNAUTHORIZED,
				json!({
					"error": "invalid_auth_token",
					"error_description": description,
				}),
				None,
			),
		};

	let body_bytes = body.to_string();
	let mut builder = HttpResponse::builder()
		.status(status)
		.header(::http::header::CONTENT_TYPE, "application/json");
	if let Some((name, value)) = extra_header {
		builder = builder.header(name, value);
	}
	builder
		.body(Body::from(body_bytes))
		.expect("response builder fields are static")
}
