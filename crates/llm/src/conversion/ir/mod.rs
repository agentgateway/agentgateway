#![doc = include_str!("README.md")]

use serde_json::Value;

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

/// Builds a JSON object by moving each value in; `json!` would copy large payloads.
fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
	Value::Object(
		fields
			.into_iter()
			.map(|(key, value)| (key.to_string(), value))
			.collect(),
	)
}

fn join_text(mut texts: Vec<String>) -> String {
	if texts.len() == 1 {
		return texts.swap_remove(0);
	}
	texts.join("\n")
}

fn append_text(out: &mut String, text: String) {
	if out.is_empty() {
		*out = text;
	} else {
		out.push_str(&text);
	}
}

/// Tool input for a format that takes only JSON objects: custom tool text goes under `input`, and
/// arguments that are not an object are dropped for an empty one.
fn object_tool_input(
	arguments: ToolArguments,
	custom: bool,
	location: Location,
	dropped: &mut Drops,
) -> Value {
	if custom {
		return object([("input", arguments.into_text().into())]);
	}
	match arguments.to_json() {
		input @ Value::Object(_) => input,
		_ => {
			dropped.unsupported(|| format!("{location}.arguments"));
			Value::Object(serde_json::Map::new())
		},
	}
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

fn attach_thought_signatures(history: &mut Vec<Item>, dropped: &mut Drops) {
	// TODO(mk): Preserve Gemini call signatures across intervening user turns.
	for turn in history.chunk_by_mut(|a, b| a.kind.side() == b.kind.side()) {
		let mut carriers: Vec<_> = turn
			.iter()
			.enumerate()
			.filter_map(|(index, item)| match &item.kind {
				ItemKind::Reasoning { signature, .. } => Some(Some((
					index,
					item.location,
					ToolCallSignatureCarrier::decode(signature)?,
				))),
				_ => None,
			})
			.collect();
		// Match adjacent calls first because calls can share an ID and only some may be signed.
		for adjacent_only in [true, false] {
			for (index, item) in turn.iter_mut().enumerate() {
				if let ItemKind::ToolCall {
					id,
					thought_signature: thought_signature @ None,
					..
				} = &mut item.kind
					&& let Some(slot) = carriers.iter_mut().find(|slot| {
						slot.as_ref().is_some_and(|(carrier_index, _, carrier)| {
							carrier.call_id == *id && (!adjacent_only || carrier_index + 1 == index)
						})
					}) {
					let (_, location, carrier) = slot.take().expect("the slot was just matched");
					*thought_signature = Some((location, carrier.signature));
				}
			}
		}
		for (_, location, _) in carriers.into_iter().flatten() {
			dropped.unsupported(|| location.to_string());
		}
	}
	history.retain(|item| {
		!matches!(&item.kind, ItemKind::Reasoning { signature, .. }
			if ToolCallSignatureCarrier::decode(signature).is_some())
	});
}

/// Keeps its Gemini name: clients replay carriers already in their histories.
const CARRIER_PREFIX: &str = "agentgateway.gemini.thought-signature.v1:";

/// Opaque reasoning carries the signature through clients that lack a signature field.
/// The call ID ties it to the right parallel call without lengthening the public ID.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolCallSignatureCarrier<S = String> {
	pub call_id: S,
	pub signature: S,
}

impl<'a> ToolCallSignatureCarrier<&'a str> {
	pub fn encode(call_id: &'a str, signature: &'a str) -> String {
		let json = serde_json::to_string(&Self { call_id, signature })
			.expect("serializing two strings cannot fail");
		format!("{CARRIER_PREFIX}{json}")
	}
}

impl ToolCallSignatureCarrier {
	pub fn decode(carrier: &str) -> Option<Self> {
		serde_json::from_str(carrier.strip_prefix(CARRIER_PREFIX)?).ok()
	}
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
