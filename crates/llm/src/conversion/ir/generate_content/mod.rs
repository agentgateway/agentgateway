//! Google Gemini `generateContent`: writes requests and reads replies, and reads a Gemini
//! client's requests and writes the buffered replies it gets.

mod schema;

mod decode;
mod parse;
mod read_stream;
mod render;
mod write;

pub use decode::call_id_seed;
pub use read_stream::StreamReader;
pub use render::{Extras, extension_media_type};

#[cfg(test)]
mod tests;
