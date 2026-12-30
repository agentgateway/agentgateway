//! Google Gemini `generateContent`: writes requests and reads replies.

mod schema;

mod decode;
mod read_stream;
mod render;

pub use decode::{CallIds, call_id_seed};
pub use read_stream::StreamReader;
pub use render::{Extras, extension_media_type};

#[cfg(test)]
mod tests;
