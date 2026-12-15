//! Google Gemini `generateContent`: writes requests and reads buffered replies.

pub mod schema;

pub mod decode;
pub mod render;

#[cfg(test)]
mod tests;
