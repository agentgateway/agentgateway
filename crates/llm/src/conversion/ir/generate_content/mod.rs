//! Google Gemini `generateContent`: writes requests and reads buffered replies.

mod schema;

mod decode;
mod render;

pub use decode::call_id_seed;
pub use render::{Extras, extension_media_type};

#[cfg(test)]
mod tests;
