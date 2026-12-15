//! Owned request and reply models for typed-first translation.
//!
//! A reader decides what each wire part means; a writer decides how to encode it. Both record
//! what they leave out in one [`Drops`]. Streamed replies do not use these models yet.

mod drops;
mod reply;
mod request;

pub use drops::*;
pub use reply::*;
pub use request::*;

pub mod bedrock;
pub mod completions;
pub mod generate_content;
pub mod messages;
pub mod responses;

/// Reads a wire value into an IR request or reply using the source format's context.
pub trait ReadIntoIr<Ir>: Sized {
	type Context<'a>;
	type Error;
	fn into_ir(self, ctx: Self::Context<'_>) -> Result<Ir, Self::Error>;
}

/// Writes an IR value to a wire format using the destination's context.
pub trait WriteFromIr<Ir>: Sized {
	type Context<'a>;
	type Error;
	fn from_ir(value: Ir, ctx: Self::Context<'_>) -> Result<Self, Self::Error>;
}

fn base64_data_url(media_type: &str, data: &str) -> String {
	format!("data:{media_type};base64,{data}")
}

/// Whether a cache mark becomes a breakpoint, for destinations that take breakpoints without a
/// lifetime. Records what the destination cannot keep.
fn keep_cache(
	cache: Option<CacheMark>,
	supports_cache: bool,
	dropped: &mut Drops,
	path: impl FnOnce() -> String,
) -> bool {
	let Some(CacheMark { ttl }) = cache else {
		return false;
	};
	if !supports_cache {
		dropped.unsupported(|| format!("{}.cache_control", path()));
		return false;
	}
	if ttl.is_some() {
		dropped.unsupported(|| format!("{}.cache_control.ttl", path()));
	}
	true
}

#[cfg(test)]
mod tests;
