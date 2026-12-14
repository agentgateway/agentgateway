//! HTTP Message Signature verification.
//!
//! - RFC 9421: HTTP Message Signatures (Ed25519)
//! - RFC 9530: Content-Digest
//! - draft-hardt-httpbis-signature-key: the Signature-Key header (`hwk`, `jwks_uri`, `jwt`)
//!
//! The gateway only verifies; signing for tests lives in `test_support`.

mod base;
mod digest;
mod errors;
mod headers;
mod verify;

#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod test_vectors;

pub use digest::verify_content_digest;
pub use errors::Error;
pub use headers::{SignatureKey, parse_signature_key};
pub use verify::prepare;
