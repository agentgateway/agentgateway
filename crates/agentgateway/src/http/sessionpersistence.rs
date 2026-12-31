use crate::*;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "t")]
pub enum SessionState {
	#[serde(rename = "http")]
	HTTP(HTTPSessionState),
	#[serde(rename = "mcp")]
	MCP(MCPSessionState),
}

impl SessionState {
	pub fn encode(&self, encoder: &Encoder) -> Result<String, Error> {
		encoder.encrypt(&serde_json::to_string(self)?)
	}

	pub fn decode(session_id: &str, encoder: &Encoder) -> Result<SessionState, Error> {
		let session = encoder.decrypt(session_id)?;
		let state = serde_json::from_slice::<SessionState>(&session)
			.map_err(|_| Error::InvalidSessionEncoding)?;
		Ok(state)
	}
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct HTTPSessionState {
	pub backend: SocketAddr,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct MCPSessionState {
	#[serde(rename = "s")]
	pub sessions: Vec<MCPSession>,
	/// When an upstream has no session, we need to add our own randomness to avoid session collisions.
	/// This is mostly for logging/etc purposes
	#[serde(default, rename = "r", skip_serializing_if = "Option::is_none")]
	random_identifier: Option<String>,
	/// Backend that issued the session. If set, resuming requires it to match the serving backend.
	/// Only set with AES encoding, since base64 session IDs would expose backend names to clients.
	#[serde(default, rename = "k", skip_serializing_if = "Option::is_none")]
	pub backend: Option<String>,
	/// The `standardAttributes.user` that opened the session. If set, resuming requires the caller to be
	/// the same user. Only set with AES encoding, since base64 session IDs would expose it.
	#[serde(default, rename = "o", skip_serializing_if = "Option::is_none")]
	pub owner: Option<serde_json::Value>,
}

fn session_id() -> String {
	uuid::Uuid::new_v4().to_string()
}

impl MCPSessionState {
	pub fn new(
		sessions: Vec<MCPSession>,
		backend: Option<String>,
		owner: Option<serde_json::Value>,
	) -> Self {
		let random_identifier = if sessions.iter().any(|s| s.session.is_none()) {
			Some(session_id())
		} else {
			None
		};
		Self {
			sessions,
			random_identifier,
			backend,
			owner,
		}
	}
}

#[derive(Debug, Clone, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct MCPSession {
	#[serde(default, rename = "t", skip_serializing_if = "Option::is_none")]
	pub target_name: Option<String>,
	#[serde(default, rename = "s", skip_serializing_if = "Option::is_none")]
	pub session: Option<String>,
	#[serde(default, rename = "b", skip_serializing_if = "Option::is_none")]
	pub backend: Option<SocketAddr>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("invalid session encoding")]
	InvalidSessionEncoding,
	#[error("invalid session format: {0}")]
	InvalidSessionFormat(#[from] serde_json::Error),
	#[error("encryption: {0}")]
	Encryption(#[from] aes::Error),
}

#[derive(Debug, Clone)]
pub enum Encoder {
	Base64(base64::Encoder),
	Aes(Arc<aes::Encoder>),
}

impl Encoder {
	pub fn base64() -> Encoder {
		Encoder::Base64(base64::Encoder)
	}
	pub fn aes(key: &str) -> anyhow::Result<Encoder> {
		let key = hex::decode(key)?;
		// AES-256-GCM requires a 32-byte key (64 hex characters when encoded with `openssl rand -hex 32`).
		if key.len() != 32 {
			anyhow::bail!(
				"invalid AES-256-GCM key length: expected 32 bytes (64 hex characters), got {} bytes ({} hex characters)",
				key.len(),
				key.len() * 2,
			);
		}
		let enc = aes::Encoder::new(key.as_ref())?;
		Ok(Encoder::Aes(Arc::new(enc)))
	}
}

impl Serialize for Encoder {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		match self {
			Encoder::Base64(_) => serializer.serialize_str("base64"),
			Encoder::Aes(_) => serializer.serialize_str("aes"),
		}
	}
}

impl Encoder {
	pub fn encrypt(&self, plaintext: &str) -> Result<String, Error> {
		self.encrypt_bytes(plaintext.as_bytes())
	}
	pub fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<String, Error> {
		match self {
			Encoder::Base64(e) => Ok(e.encrypt(plaintext)),
			Encoder::Aes(e) => e.encrypt(plaintext).map_err(Into::into),
		}
	}
	pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, Error> {
		match self {
			Encoder::Base64(e) => e
				.decrypt(encoded)
				.map_err(|_| Error::InvalidSessionEncoding),
			Encoder::Aes(e) => e.decrypt(encoded).map_err(Into::into),
		}
	}
}

mod base64 {
	use base64::Engine;
	use base64::engine::general_purpose::URL_SAFE_NO_PAD;

	#[derive(Debug, Clone)]
	pub struct Encoder;

	impl Encoder {
		pub fn encrypt(&self, plaintext: &[u8]) -> String {
			URL_SAFE_NO_PAD.encode(plaintext)
		}
		pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
			URL_SAFE_NO_PAD.decode(encoded)
		}
	}
}

mod aes {
	use base64::Engine;
	use base64::engine::general_purpose::STANDARD;

	use crate::crypto::aead::{AeadError, Aes256Gcm};

	#[derive(Debug)]
	pub struct Encoder {
		key: Aes256Gcm,
	}

	impl Encoder {
		/// Create from a 32-byte key
		pub fn new(key: &[u8]) -> Result<Self, Error> {
			let key = Aes256Gcm::new(key).map_err(|_| Error::InvalidKey)?;
			Ok(Self { key })
		}

		/// Encrypt and base64 encode
		pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, Error> {
			let sealed = self
				.key
				.seal(plaintext)
				.map_err(|_| Error::EncryptionFailed)?;
			// Format: nonce || ciphertext+tag, base64 encoded
			Ok(STANDARD.encode(&sealed))
		}

		/// Decode and decrypt
		pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, Error> {
			let data = STANDARD.decode(encoded).map_err(|_| Error::InvalidFormat)?;
			self.key.open(&data).map_err(|e| match e {
				AeadError::InvalidFormat => Error::InvalidFormat,
				_ => Error::DecryptionFailed,
			})
		}
	}

	#[derive(Debug, thiserror::Error)]
	pub enum Error {
		#[error("invalid key")]
		InvalidKey,
		#[error("encryption failed")]
		EncryptionFailed,
		#[error("decryption failed")]
		DecryptionFailed,
		#[error("invalid format")]
		InvalidFormat,
	}

	#[cfg(test)]
	mod tests {
		use base64::Engine;

		use super::{Encoder, Error};

		#[test]
		fn short_ciphertexts_fail_cleanly() {
			let encoder = Encoder::new(&[0u8; 32]).expect("encoder");
			let short = base64::engine::general_purpose::STANDARD.encode([0u8; 11]);
			assert!(matches!(encoder.decrypt(&short), Err(Error::InvalidFormat)));
		}
	}
}
