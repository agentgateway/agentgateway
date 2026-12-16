#![doc = include_str!("README.md")]

mod drops;
mod reply;
mod request;
mod thought_signature;

pub use drops::*;
pub use reply::*;
pub use request::*;
pub use thought_signature::*;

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

pub fn parse_data_url(url: &str) -> Option<(&str, &str)> {
	let raw = url.strip_prefix("data:")?;
	let (meta, data) = raw.split_once(',')?;
	// RFC 2397 allows media-type parameters before the encoding marker:
	// data:<mediatype>[;param=value]*;base64,<data>
	let idx = meta.len().checked_sub(";base64".len())?;
	if !meta.get(idx..)?.eq_ignore_ascii_case(";base64") {
		return None;
	}
	// Parameters such as charset are not part of the media type.
	let media_type = meta.get(..idx)?.split(';').next().unwrap_or_default();
	Some((media_type, data))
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
