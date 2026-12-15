//! Amazon Bedrock Converse: writes requests and reads buffered replies.
//!
//! The request writer targets Anthropic models: their own fields go in
//! `additionalModelRequestFields`.

pub mod decode;
pub mod render;

#[cfg(test)]
mod tests;
