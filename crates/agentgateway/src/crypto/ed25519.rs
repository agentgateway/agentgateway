//! Ed25519 signatures (RFC 8032).
//!
//! Always backed by aws-lc-rs: SymCrypt has no Ed25519 hook here, so
//! `crypto-symcrypt` falls back to aws-lc-rs, as it does for JWT.

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};

/// Length in bytes of an Ed25519 public key.
pub const PUBLIC_KEY_LEN: usize = 32;

/// An Ed25519 public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicKey([u8; PUBLIC_KEY_LEN]);

impl PublicKey {
	/// Returns `None` unless `bytes` is exactly [`PUBLIC_KEY_LEN`] bytes long.
	pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
		bytes.try_into().ok().map(Self)
	}

	pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
		&self.0
	}

	/// Whether `signature` is a valid signature of `message` under this key.
	pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
		UnparsedPublicKey::new(&ED25519, self.0)
			.verify(message, signature)
			.is_ok()
	}
}

#[cfg(test)]
pub use testing::KeyPair;

#[cfg(test)]
mod testing {
	use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};

	use super::PublicKey;

	/// Test-only signing key. The gateway itself only verifies.
	pub struct KeyPair {
		inner: Ed25519KeyPair,
		pkcs8: Vec<u8>,
	}

	impl KeyPair {
		pub fn generate() -> Self {
			Self::wrap(Ed25519KeyPair::generate().expect("generate Ed25519 key"))
		}

		/// Derives a key from a 32-byte RFC 8032 seed.
		pub fn from_seed(seed: &[u8]) -> Self {
			Self::wrap(Ed25519KeyPair::from_seed_unchecked(seed).expect("valid Ed25519 seed"))
		}

		fn wrap(inner: Ed25519KeyPair) -> Self {
			let pkcs8 = inner.to_pkcs8().expect("encode PKCS#8").as_ref().to_vec();
			Self { inner, pkcs8 }
		}

		pub fn public_key(&self) -> PublicKey {
			PublicKey::from_bytes(self.inner.public_key().as_ref()).expect("32-byte public key")
		}

		pub fn sign(&self, message: &[u8]) -> Vec<u8> {
			self.inner.sign(message).as_ref().to_vec()
		}

		/// PKCS#8 DER encoding, e.g. for `jsonwebtoken::EncodingKey::from_ed_der`.
		pub fn pkcs8_der(&self) -> &[u8] {
			&self.pkcs8
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn sign_verify_round_trip() {
		let key = KeyPair::generate();
		let signature = key.sign(b"hello world");
		assert!(key.public_key().verify(b"hello world", &signature));
		assert!(!key.public_key().verify(b"different", &signature));
	}

	#[test]
	fn verify_rejects_malformed_signature() {
		let key = KeyPair::generate().public_key();
		assert!(!key.verify(b"data", &[0u8; 63]));
		assert!(!key.verify(b"data", &[0u8; 65]));
	}

	#[test]
	fn from_bytes_requires_exact_length() {
		assert!(PublicKey::from_bytes(&[0u8; 31]).is_none());
		assert!(PublicKey::from_bytes(&[0u8; 33]).is_none());
		assert!(PublicKey::from_bytes(&[0u8; 32]).is_some());
	}

	// RFC 8032 §7.1, TEST 1.
	#[test]
	fn seed_derives_rfc8032_public_key() {
		let seed = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
		let public = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
		assert_eq!(
			KeyPair::from_seed(&seed).public_key().as_bytes(),
			public.as_slice()
		);
	}

	fn hex(s: &str) -> Vec<u8> {
		(0..s.len())
			.step_by(2)
			.map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
			.collect()
	}
}
