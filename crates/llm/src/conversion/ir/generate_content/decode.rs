use std::borrow::Cow;
use std::collections::HashSet;

use crate::conversion::ir::{self, Drops, ReadIntoIr, ReplyPart, StopReason, ToolArguments, Usage};
use crate::types::generate_content::typed as generate_content;

impl ReadIntoIr<ir::Reply> for generate_content::GenerateContentResponse {
	type Context<'a> = &'a mut Drops;
	type Error = std::convert::Infallible;

	/// Reads the first candidate of a buffered reply; the IR has room for only one.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
		let mut reader = Reader { dropped };
		let Self {
			candidates,
			prompt_feedback,
			usage_metadata,
			response_id,
			model_version,
			rest: _,
		} = self;
		let id = response_id
			.filter(|id| !id.is_empty())
			.unwrap_or_else(|| format!("vertex-gemini-{}", chrono::Utc::now().timestamp_millis()));
		for index in 1..candidates.len() {
			reader.dropped.unread(|| format!("candidates[{index}]"));
		}

		let (parts, stop_reason) = match candidates.into_iter().next() {
			Some(candidate) => {
				let parts = candidate
					.content
					.map_or_default(|content| reader.read_parts(content.parts, &call_id_seed(&id)));
				(parts, read_stop_reason(candidate.finish_reason.as_deref()))
			},
			// A blocked prompt gets no candidate.
			None if prompt_feedback.is_some_and(|feedback| feedback.block_reason.is_some()) => {
				(Vec::new(), StopReason::ContentFilter)
			},
			None => (Vec::new(), StopReason::Completed),
		};

		Ok(ir::Reply {
			id,
			model: model_version.unwrap_or_default(),
			parts,
			stop_reason,
			speed: None,
			service_tier: usage_metadata.as_ref().and_then(service_tier),
			usage: usage_metadata.as_ref().map(Usage::from),
		})
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	/// `call_id_seed` and part position identify calls without a native ID.
	fn read_parts(
		&mut self,
		parts: Vec<generate_content::Part>,
		call_id_seed: &str,
	) -> Vec<ReplyPart> {
		let mut out = Vec::with_capacity(parts.len());
		let mut calls = 0;
		for (index, part) in parts.into_iter().enumerate() {
			// TODO(mk): Use the original candidate index in drop paths when decoding candidates separately.
			let path = || format!("candidates[0].content.parts[{index}]");
			match part {
				generate_content::Part::Text(generate_content::TextPart {
					text,
					thought,
					thought_signature,
					rest: _,
				}) => {
					// Only a call has a place to send its signature back.
					if thought_signature.is_some_and(|signature| !signature.is_empty()) {
						self
							.dropped
							.unread(|| format!("{}.thoughtSignature", path()));
					}
					if text.is_empty() {
						continue;
					}
					if thought == Some(true) {
						match out.last_mut() {
							Some(ReplyPart::Reasoning {
								text: joined,
								signature,
							}) if signature.is_empty() => joined.push_str(&text),
							_ => out.push(ReplyPart::Reasoning {
								text,
								signature: String::new(),
							}),
						}
					} else {
						match out.last_mut() {
							Some(ReplyPart::Text { text: joined, .. }) => joined.push_str(&text),
							_ => out.push(ReplyPart::Text {
								text,
								citations: Vec::new(),
							}),
						}
					}
				},
				generate_content::Part::FunctionCall(generate_content::FunctionCallPart {
					function_call:
						generate_content::FunctionCall {
							name,
							id,
							args,
							rest: _,
						},
					thought: _,
					thought_signature,
					rest: _,
				}) => {
					let id = id.unwrap_or_else(|| format!("call_{call_id_seed}_{calls}"));
					calls += 1;
					out.push(ReplyPart::ToolCall {
						id,
						name,
						arguments: ToolArguments::from(call_arguments(&args)),
						thought_signature: thought_signature.filter(|signature| !signature.is_empty()),
					});
				},
				generate_content::Part::FunctionResponse(_)
				| generate_content::Part::InlineData(_)
				| generate_content::Part::FileData(_)
				| generate_content::Part::ExecutableCode(_)
				| generate_content::Part::CodeExecutionResult(_)
				| generate_content::Part::ToolCall(_)
				| generate_content::Part::ToolResponse(_)
				| generate_content::Part::Unknown(_) => self.dropped.unread(path),
			}
		}
		out
	}
}

/// Gemini does not say which stop sequence matched.
pub(super) fn read_stop_reason(reason: Option<&str>) -> StopReason {
	match reason {
		Some("MAX_TOKENS") => StopReason::Length,
		Some(
			"SAFETY"
			| "RECITATION"
			| "LANGUAGE"
			| "BLOCKLIST"
			| "PROHIBITED_CONTENT"
			| "SPII"
			| "UNEXPECTED_TOOL_CALL"
			| "TOO_MANY_TOOL_CALLS"
			| "IMAGE_SAFETY"
			| "IMAGE_PROHIBITED_CONTENT"
			| "IMAGE_RECITATION",
		) => StopReason::ContentFilter,
		// STOP, MALFORMED_FUNCTION_CALL, IMAGE_OTHER, NO_IMAGE, OTHER,
		// FINISH_REASON_UNSPECIFIED, none, and any future value.
		// TODO(mk): Give MALFORMED_FUNCTION_CALL its own stop reason once a destination can use it.
		_ => StopReason::Completed,
	}
}

/// Gemini service tiers and Vertex traffic types, as OpenAI service tiers.
pub(super) fn service_tier(metadata: &generate_content::UsageMetadata) -> Option<String> {
	let tier = match metadata
		.service_tier
		.as_deref()
		.or(metadata.traffic_type.as_deref())?
	{
		"standard" | "ON_DEMAND" => "default",
		"flex" | "ON_DEMAND_FLEX" => "flex",
		"priority" | "ON_DEMAND_PRIORITY" => "priority",
		"PROVISIONED_THROUGHPUT" => "scale",
		_ => return None,
	};
	Some(tier.to_string())
}

/// Gemini counts thoughts apart from the candidates; the IR counts them within the output.
impl From<&generate_content::UsageMetadata> for ir::Usage {
	fn from(metadata: &generate_content::UsageMetadata) -> Self {
		let (input_tokens, output_tokens, total_tokens) = metadata.counts();
		Self {
			input_tokens,
			output_tokens,
			cache_read_tokens: metadata.cached_content_token_count,
			cache_write_tokens: None,
			cache_write_lifetimes: None,
			reasoning_tokens: metadata.thoughts_token_count,
			input_audio_tokens: None,
			output_audio_tokens: None,
			total_tokens: Some(total_tokens),
		}
	}
}

/// Gemini may leave out `args` when a call has none.
pub(super) fn call_arguments(args: &serde_json::Value) -> String {
	if args.is_null() {
		"{}".to_string()
	} else {
		args.to_string()
	}
}

/// The IDs a reply's calls have taken. Gemini can repeat an ID or leave it empty, but clients
/// match each result to its call by ID.
#[derive(Default)]
pub struct CallIds(HashSet<String>);

impl CallIds {
	/// `id` if no earlier call took it, or else an ID made from the reply's seed and call `index`.
	pub fn take(&mut self, id: Option<String>, seed: &str, index: u32) -> String {
		let generated = format!("call_{seed}_{index}");
		let mut id = id
			.filter(|id| !id.is_empty())
			.unwrap_or_else(|| generated.clone());
		let mut attempt = 0;
		while !self.0.insert(id.clone()) {
			id = if attempt == 0 {
				generated.clone()
			} else {
				format!("{generated}_{attempt}")
			};
			attempt += 1;
		}
		id
	}
}

/// Bound the reply ID repeated in synthesized tool call IDs.
pub fn call_id_seed(reply_id: &str) -> Cow<'_, str> {
	const MAX_LEN: usize = 64;
	if reply_id.len() <= MAX_LEN {
		return Cow::Borrowed(reply_id);
	}
	Cow::Owned(crate::conversion::label_hash(reply_id))
}
