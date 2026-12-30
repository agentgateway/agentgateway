//! Amazon Bedrock Converse: writes requests and reads buffered and streamed replies.
//!
//! The request writer targets Anthropic models: their own fields go in
//! `additionalModelRequestFields`.

mod decode;
mod read_stream;
mod render;

pub use decode::ReplyContext;
pub use read_stream::StreamReader;
pub use render::{RequestContext, reasons_by_effort};

#[cfg(test)]
mod tests;
