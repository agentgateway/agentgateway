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

/// Older OpenAI chat models have no reasoning support and reject any reasoning effort.
fn supports_reasoning_effort(model: &str) -> bool {
	!["gpt-3.5", "gpt-4", "chatgpt-4o"]
		.iter()
		.any(|prefix| model.starts_with(prefix))
}

/// The `(major, minor)` version for a `gpt-<major>[.<minor>][-suffix]` model name, or `None`
/// for a name outside that scheme (a bare major with no minor parses as `(major, 0)`).
fn gpt_series_version(model: &str) -> Option<(u32, u32)> {
	let version = model.strip_prefix("gpt-")?.split('-').next()?;
	let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
	Some((major.parse().ok()?, minor.parse().ok()?))
}

fn supports_prompt_cache_breakpoint(model: &str) -> bool {
	gpt_series_version(model).is_some_and(|version| version >= (5, 6))
}

// OpenAI's Chat Completions refuses function tools beside reasoning for GPT-5 models after
// GPT-5.2, so those models get a `reasoning_effort` of `none`. Other models are left unchanged.
fn chat_completions_tools_require_no_reasoning(model: &str) -> bool {
	gpt_series_version(model).is_some_and(|version| version >= (5, 3))
}

#[cfg(test)]
mod tests;
