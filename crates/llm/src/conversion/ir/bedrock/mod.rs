//! Amazon Bedrock Converse: writes requests and reads buffered replies.
//!
//! The request writer targets Anthropic models: their own fields go in
//! `additionalModelRequestFields`.

mod decode;
mod render;

pub use decode::ReplyContext;
pub use render::{RequestContext, reasons_by_effort};

#[cfg(test)]
mod tests;
