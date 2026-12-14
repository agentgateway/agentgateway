//! AAuth JWTs carried by the `jwt` Signature-Key scheme (draft-hardt-oauth-aauth-protocol).
//!
//! - Agent tokens (`aa-agent+jwt`) are issued by an agent server. `iss` is the agent server,
//!   `sub` the agent's stable identifier, and `dwk` must be `aauth-agent.json`. They assert
//!   identity and are not bound to a resource, so `aud` is not checked.
//! - Auth tokens (`aa-auth+jwt`) are issued by an authorization server for this resource
//!   (`aud`). `agent` names the agent and must equal `act.sub` (RFC 8693); `sub` (the user)
//!   and/or `scope` describe the grant.
//!
//! Both bind the HTTP-signing key with `cnf.jwk` (RFC 7800) and require `exp` and `iat`. `jti`
//! is not checked: the gateway keeps no replay cache.

use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::{Map, Value};

use super::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
	Agent,
	Auth,
}

impl TokenKind {
	fn from_typ(typ: &str) -> Option<Self> {
		match typ {
			"aa-agent+jwt" => Some(Self::Agent),
			"aa-auth+jwt" => Some(Self::Auth),
			_ => None,
		}
	}

	/// The discovery document that names the issuer's JWKS.
	pub fn dwk(self) -> &'static str {
		match self {
			Self::Agent => "aauth-agent.json",
			Self::Auth => "aauth-issuer.json",
		}
	}

	/// Value of the `aauth.token_type` claim.
	pub fn name(self) -> &'static str {
		match self {
			Self::Agent => "agent+jwt",
			Self::Auth => "auth+jwt",
		}
	}

	pub fn error(self, description: impl Into<String>) -> Error {
		match self {
			Self::Agent => Error::InvalidAgentToken(description.into()),
			Self::Auth => Error::InvalidAuthToken(description.into()),
		}
	}
}

/// A token's routing data, read without verification to find its signing key.
pub struct UnverifiedToken<'a> {
	jwt: &'a str,
	pub kind: TokenKind,
	pub kid: String,
	pub issuer: String,
}

/// The verified contents of an agent or auth token.
pub struct VerifiedToken {
	pub kind: TokenKind,
	pub agent: String,
	/// The agent token's `sub`.
	pub agent_delegate: Option<String>,
	/// The auth token's `sub`.
	pub user: Option<String>,
	pub scopes: Option<Vec<String>>,
	pub claims: Map<String, Value>,
	/// The key that must have signed the HTTP request.
	pub cnf_jwk: Jwk,
}

/// Read `typ`, `kid`, and `iss` from a token without verifying it. Nothing returned here may be
/// trusted until [`UnverifiedToken::verify`] succeeds.
pub fn peek(jwt: &str) -> Result<UnverifiedToken<'_>, Error> {
	let unverified = jsonwebtoken::dangerous::insecure_decode::<Map<String, Value>>(jwt)
		.map_err(|e| Error::InvalidAuthToken(format!("invalid JWT: {e}")))?;
	let typ = unverified.header.typ.as_deref().unwrap_or("");
	let kind = TokenKind::from_typ(typ)
		.ok_or_else(|| Error::InvalidAuthToken(format!("unsupported JWT typ: {typ}")))?;
	let kid = unverified
		.header
		.kid
		.ok_or_else(|| kind.error("JWT missing 'kid' in header"))?;
	let issuer = unverified
		.claims
		.get("iss")
		.and_then(Value::as_str)
		.ok_or_else(|| kind.error("JWT missing 'iss' claim"))?
		.to_owned();
	Ok(UnverifiedToken {
		jwt,
		kind,
		kid,
		issuer,
	})
}

impl UnverifiedToken<'_> {
	/// Verify the token against its issuer's key. `audience` is the resource this request
	/// addresses; auth tokens must be issued for it.
	pub fn verify(&self, issuer_key: &Jwk, audience: &str) -> Result<VerifiedToken, Error> {
		let kind = self.kind;
		let algorithms = match &issuer_key.algorithm {
			AlgorithmParameters::OctetKeyPair(p) if p.curve == EllipticCurve::Ed25519 => {
				vec![Algorithm::EdDSA]
			},
			AlgorithmParameters::RSA(_) => vec![Algorithm::RS256, Algorithm::RS384, Algorithm::RS512],
			AlgorithmParameters::EllipticCurve(_) => vec![Algorithm::ES256, Algorithm::ES384],
			_ => return Err(kind.error("unsupported issuer key type")),
		};
		let key = DecodingKey::from_jwk(issuer_key)
			.map_err(|e| kind.error(format!("invalid issuer key: {e}")))?;

		let mut validation = Validation::new(algorithms[0]);
		validation.algorithms = algorithms;
		validation.set_required_spec_claims(&["exp", "iat"]);
		match kind {
			TokenKind::Agent => validation.validate_aud = false,
			TokenKind::Auth => validation.set_audience(&[audience]),
		}
		let claims = jsonwebtoken::decode::<Map<String, Value>>(self.jwt, &key, &validation)
			.map_err(|e| kind.error(format!("JWT validation failed: {e}")))?
			.claims;

		let claim = |name: &str| claims.get(name).and_then(Value::as_str).map(str::to_owned);
		let require =
			|name: &str| claim(name).ok_or_else(|| kind.error(format!("missing required claim: {name}")));
		let dwk = require("dwk")?;
		let cnf_jwk = claims
			.get("cnf")
			.and_then(|cnf| cnf.get("jwk"))
			.ok_or_else(|| kind.error("missing required claim: cnf.jwk"))?;
		let cnf_jwk: Jwk = serde_json::from_value(cnf_jwk.clone())
			.map_err(|e| kind.error(format!("invalid cnf.jwk: {e}")))?;

		let (agent, agent_delegate, user, scopes) = match kind {
			TokenKind::Agent => {
				if dwk != TokenKind::Agent.dwk() {
					return Err(kind.error(format!(
						"agent token dwk must be {:?}, got {dwk:?}",
						TokenKind::Agent.dwk()
					)));
				}
				(require("iss")?, Some(require("sub")?), None, None)
			},
			TokenKind::Auth => {
				let agent = require("agent")?;
				let act_sub = claims
					.get("act")
					.and_then(|act| act.get("sub"))
					.and_then(Value::as_str);
				if act_sub != Some(agent.as_str()) {
					return Err(kind.error("act.sub claim does not match agent"));
				}
				let user = claim("sub");
				// An empty `scope` counts as absent, so it cannot satisfy the sub-or-scope rule.
				let scopes = claim("scope")
					.map(|s| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
					.filter(|s| !s.is_empty());
				if user.is_none() && scopes.is_none() {
					return Err(kind.error("auth token must contain at least one of sub or scope"));
				}
				(agent, None, user, scopes)
			},
		};

		Ok(VerifiedToken {
			kind,
			agent,
			agent_delegate,
			user,
			scopes,
			claims,
			cnf_jwk,
		})
	}
}
