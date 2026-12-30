//! Google Gemini `generateContent`: writes requests and reads replies, and reads a Gemini
//! client's requests and writes the buffered replies it gets.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::conversion::ir::responses::ReasoningCarrier;

mod schema;

mod decode;
mod parse;
mod read_stream;
mod render;
mod write;

pub use decode::call_id_seed;
pub use read_stream::StreamReader;
pub use render::{Extras, extension_media_type};

/// Reasoning from another provider travels to a Gemini client in a thought signature and back on
/// the next turn. Gemini clients treat a signature as base64 bytes, so the carrier is base64 too.
fn encode_signature(carrier: ReasoningCarrier) -> String {
	STANDARD.encode(carrier.encode())
}

/// `None` for a signature this gateway did not write, such as one from Gemini itself.
fn decode_signature(signature: &str) -> Option<Vec<ReasoningCarrier>> {
	let bytes = STANDARD.decode(signature).ok()?;
	ReasoningCarrier::decode(std::str::from_utf8(&bytes).ok()?)
}

#[cfg(test)]
mod tests;
