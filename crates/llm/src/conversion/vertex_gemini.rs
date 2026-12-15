use agent_core::prelude::Strng;
use agent_core::strng;
use bytes::Bytes;

use crate::types::{ResponseType, vertex_gemini as vg};
use crate::{AIError, logged_response_parsing, types};

#[cfg(test)]
#[path = "vertex_gemini_tests.rs"]
mod tests;

/// Vertex rejects an `id` on functionCall/functionResponse parts and Gemini 3 hard-400s if a functionCall's signature is
/// not echoed back, but OpenAI clients drop unknown fields while reliably echoing `tool_call_id`.
/// So the signature rides inside the id as `<base-id>__thought__<signature>`, recovered before the
/// outbound Vertex request. Split on the first separator: the synthesized base id never contains it.
const THOUGHT_SIGNATURE_SEPARATOR: &str = "__thought__";

fn split_tool_call_id(raw: &str) -> (&str, Option<&str>) {
	match raw.split_once(THOUGHT_SIGNATURE_SEPARATOR) {
		Some((base, sig)) if !sig.is_empty() => (base, Some(sig)),
		_ => (raw, None),
	}
}

/// Embed an optional thoughtSignature into a tool_call id for the client to echo back. A call with
/// no signature keeps a plain id (no trailing separator), matching faithful passthrough.
fn join_tool_call_id(base: String, signature: Option<&str>) -> String {
	match signature {
		Some(sig) if !sig.is_empty() => format!("{base}{THOUGHT_SIGNATURE_SEPARATOR}{sig}"),
		_ => base,
	}
}

/// Passthrough for native Gemini inbound: forward the `:streamGenerateContent?alt=sse` SSE
/// bytes untouched while extracting usage for telemetry. Gemini attaches cumulative
/// `usageMetadata` to chunks with the full totals on the final event, so updating on every
/// chunk leaves the last event's counts in the log even on early client disconnect.
pub fn passthrough_stream(
	b: agent_http::Body,
	buffer_limit: usize,
	log: crate::StreamingUsageGuard,
	log_content: crate::LogContentFields,
) -> agent_http::Body {
	use std::time::Instant;
	let mut saw_token = false;
	crate::parse::sse::json_passthrough::<vg::GenerateContentResponse>(b, buffer_limit, move |f| {
		// Gemini never sends a [DONE] sentinel, so f(None) does not fire; all bookkeeping
		// happens per-chunk and the guard flushes on drop.
		let Some(Ok(chunk)) = f else {
			return;
		};
		if !saw_token {
			saw_token = true;
			log.update(|r| r.response.first_token = Some(Instant::now()));
		}
		if let Some(m) = &chunk.model_version {
			log.update(|r| {
				if r.response.provider_model.is_none() {
					r.response.provider_model = Some(strng::new(m));
				}
			});
		}
		record_provider_chunk(&log, &chunk);
		if let Some(um) = &chunk.usage_metadata {
			let (prompt, completion, total) = um.counts();
			log.update(|r| {
				r.response.input_tokens = Some(prompt);
				r.response.output_tokens = Some(completion);
				r.response.total_tokens = Some(total);
				r.response.cached_input_tokens = um.cached_content_token_count;
				r.response.reasoning_tokens = um.thoughts_token_count;
				r.response.service_tier = um
					.service_tier
					.as_deref()
					.or(um.traffic_type.as_deref())
					.map(strng::new);
			});
		}
		if log_content.completion {
			let text: String = chunk
				.candidates
				.first()
				.and_then(|c| c.content.as_ref())
				.map(|c| {
					c.parts
						.iter()
						.filter_map(|p| match p {
							vg::Part::Text(t) if t.thought != Some(true) => Some(t.text.as_str()),
							_ => None,
						})
						.collect()
				})
				.unwrap_or_default();
			if !text.is_empty() {
				log.update(|r| {
					let completion = r
						.response
						.completion
						.get_or_insert_with(|| vec![String::new()]);
					if let Some(first) = completion.first_mut() {
						first.push_str(&text);
					}
				});
			}
		}
	})
}

fn record_provider_chunk(log: &crate::StreamingUsageGuard, chunk: &vg::GenerateContentResponse) {
	if let Some(id) = &chunk.response_id {
		log.update(|r| r.response.response_id = Some(strng::new(id)));
	}
	for (i, candidate) in chunk.candidates.iter().enumerate() {
		if let Some(reason) = &candidate.finish_reason {
			let index = candidate.index.map_or(i, |index| index as usize);
			log.update(|r| r.response.set_finish_reason(index, strng::new(reason)));
		}
	}
}

pub mod from_completions {
	use std::collections::HashMap;

	use serde::Deserialize;
	use serde_json::Value;

	use super::*;
	use crate::InputFormat;
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::completions::typed as completions;

	pub fn translate(req: &types::completions::Request) -> Result<Vec<u8>, AIError> {
		let mut dropped = ir::Drops::logged("completions request fields not sent to vertex gemini");
		let mut value = serde_json::to_value(req)
			.map_err(|err| AIError::RequestParsing(InputFormat::Completions, err))?;
		// TODO(mk): Read before the Chat Completions reader, which refuses the `allowed_tools` object
		// and names a custom tool, where the old translation forced any call.
		let tool_choice = value
			.as_object_mut()
			.and_then(|request| request.remove("tool_choice"));
		drop_non_function_tools(&mut value, &mut dropped);
		let mut typed = serde_json::from_value::<completions::Request>(value)
			.map_err(|err| AIError::RequestParsing(InputFormat::Completions, err))?;
		drop_refusals(&mut typed);
		drop_custom_inputs(&mut typed, &mut dropped);
		keep_empty_function_results(&mut typed);
		// These go out through the extras, so the reader must not report them as dropped.
		typed.n = None;
		typed.seed = None;
		typed.frequency_penalty = None;
		typed.presence_penalty = None;
		let mut request = typed.into_ir(&mut dropped)?;
		request.tool_choice = tool_choice.as_ref().and_then(read_tool_choice);
		request.top_k = req
			.rest
			.get("top_k")
			.and_then(Value::as_u64)
			.map(|top_k| usize::try_from(top_k).unwrap_or(usize::MAX));
		let thinking_config = read_thinking_config(req, &mut request, &mut dropped);
		read_id_signatures(&mut request.history);
		read_function_results(&mut request.history, req);
		let request =
			vg::GenerateContentRequest::from_ir(request, (extras(req, thinking_config), &mut dropped))?;
		serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
	}

	/// TODO(mk): Tools without a function are left out before the typed read, as the old
	/// translation did. The typed read refuses a custom tool without a `format` and any other type,
	/// and the writer refuses a forced call when no function is left.
	fn drop_non_function_tools(request: &mut Value, dropped: &mut ir::Drops) {
		let Some(Value::Array(tools)) = request.get_mut("tools") else {
			return;
		};
		let mut index = 0;
		tools.retain(|tool| {
			let function = tool.get("function").is_some();
			if !function {
				dropped.unsupported(|| format!("tools[{index}]"));
			}
			index += 1;
			function
		});
	}

	fn read_tool_choice(choice: &Value) -> Option<ir::ToolChoice> {
		Some(match choice {
			Value::String(mode) => match mode.as_str() {
				"none" => ir::ToolChoice::None,
				"required" => ir::ToolChoice::Required,
				_ => ir::ToolChoice::Auto,
			},
			Value::Object(_) => match choice.pointer("/function/name").and_then(Value::as_str) {
				Some(name) => ir::ToolChoice::Tool(name.to_string()),
				None => ir::ToolChoice::Required,
			},
			_ => return None,
		})
	}

	/// TODO(mk): Send assistant refusals as model text.
	fn drop_refusals(request: &mut completions::Request) {
		for message in &mut request.messages {
			let completions::RequestMessage::Assistant(message) = message else {
				continue;
			};
			message.refusal = None;
			if let Some(completions::RequestAssistantMessageContent::Array(parts)) = &mut message.content
			{
				parts.retain(|part| {
					!matches!(
						part,
						completions::RequestAssistantMessageContentPart::Refusal(_)
					)
				});
			}
		}
	}

	/// TODO(mk): Send custom call input that parses as an object, as the Gemini writer would.
	fn drop_custom_inputs(request: &mut completions::Request, dropped: &mut ir::Drops) {
		for (index, message) in request.messages.iter_mut().enumerate() {
			let completions::RequestMessage::Assistant(message) = message else {
				continue;
			};
			for (call_index, call) in message.tool_calls.iter_mut().flatten().enumerate() {
				if let completions::MessageToolCalls::Custom(call) = call
					&& !call.custom.input.is_empty()
				{
					dropped
						.unsupported(|| format!("messages[{index}].tool_calls[{call_index}].custom.input"));
					call.custom.input.clear();
				}
			}
		}
	}

	/// TODO(mk): The reader skips a legacy `function` message without content. Keeping it sends
	/// `{"content": ""}` where the old translation sent `{}`.
	fn keep_empty_function_results(request: &mut completions::Request) {
		for message in &mut request.messages {
			if let completions::RequestMessage::Function(message) = message {
				message.content.get_or_insert_default();
			}
		}
	}

	/// TODO(mk): The IR reads a legacy `function` message as user text; this sends it as a function
	/// response, as the old translation did.
	fn read_function_results(history: &mut [ir::Item], req: &types::completions::Request) {
		for item in history {
			let index = item.location.index;
			let ir::ItemKind::Message { parts, .. } = &mut item.kind else {
				continue;
			};
			if req.messages[index].role != "function" {
				continue;
			}
			let text = std::mem::take(parts)
				.into_iter()
				.map(|(_, part)| match part {
					ir::Part::Text(part) => part.text,
					_ => unreachable!("a function message is read as text"),
				})
				.collect();
			item.kind = ir::ItemKind::ToolResult {
				call_id: String::new(),
				content: ir::ToolResultContent::Text(text),
				is_error: None,
				cache: None,
			};
		}
	}

	/// A Gemini thinking config the client sent, which goes out in place of the reasoning controls.
	/// TODO(mk): One Gemini cannot read is left out, and so are the reasoning controls, as the old
	/// translation did.
	fn read_thinking_config(
		req: &types::completions::Request,
		request: &mut ir::Request,
		dropped: &mut ir::Drops,
	) -> Option<vg::ThinkingConfig> {
		let (key, config) = ["thinking_config", "thinkingConfig"]
			.into_iter()
			.find_map(|key| Some((key, req.rest.get(key)?)))?;
		if let Ok(config) = vg::ThinkingConfig::deserialize(config) {
			return Some(config);
		}
		dropped.unsupported(key);
		let ir::Reasoning {
			mode,
			effort,
			display,
		} = std::mem::take(&mut request.reasoning);
		for path in [
			mode.map(|mode| mode.path),
			effort.map(|effort| effort.path),
			display.map(|display| display.path),
		]
		.into_iter()
		.flatten()
		{
			dropped.unsupported(path);
		}
		None
	}

	fn extras(
		req: &types::completions::Request,
		thinking_config: Option<vg::ThinkingConfig>,
	) -> ir::gemini::request::Extras {
		let field = |first: &str, second: &str| req.rest.get(first).or_else(|| req.rest.get(second));
		ir::gemini::request::Extras {
			frequency_penalty: req.frequency_penalty,
			presence_penalty: req.presence_penalty,
			seed: req.seed,
			candidate_count: req
				.rest
				.get("n")
				.and_then(Value::as_u64)
				.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
			thinking_config,
			cached_content: field("cachedContent", "cached_content")
				.and_then(Value::as_str)
				.map(str::to_string),
			safety_settings: match field("safetySettings", "safety_settings") {
				Some(settings) => Vec::<vg::SafetySetting>::deserialize(settings).unwrap_or_else(|e| {
					tracing::warn!(error = %e, "ignoring malformed safetySettings");
					Vec::new()
				}),
				None => Vec::new(),
			},
			labels: req.rest.get("labels").and_then(Value::as_object).cloned(),
			media_types: media_types(req),
			result_names: req
				.messages
				.iter()
				.enumerate()
				.filter(|(_, message)| matches!(message.role.as_str(), "tool" | "function"))
				.filter_map(|(index, message)| Some((index, message.name.clone()?)))
				.collect(),
		}
	}

	/// The media type a client named beside an `image_url` or `file` part, which the Chat
	/// Completions schema has no field for.
	fn media_types(req: &types::completions::Request) -> HashMap<(usize, usize), String> {
		let mut out = HashMap::new();
		for (index, message) in req.messages.iter().enumerate() {
			let Some(types::completions::Content::Array(parts)) = &message.content else {
				continue;
			};
			for (part, content) in parts.iter().enumerate() {
				let object = match content.r#type.as_str() {
					"image_url" => content.rest.get("image_url"),
					"file" => content.rest.get("file"),
					_ => None,
				};
				if let Some(media_type) = object.and_then(named_media_type) {
					out.insert((index, part), media_type);
				}
			}
		}
		out
	}

	fn named_media_type(object: &Value) -> Option<String> {
		let named = ["format", "mime_type", "content_type"]
			.into_iter()
			.find_map(|key| {
				object
					.get(key)
					.and_then(Value::as_str)
					.filter(|named| !named.is_empty())
			})?;
		if named.contains('/') {
			return Some(named.to_string());
		}
		ir::gemini::request::extension_media_type(named).map(str::to_string)
	}

	/// Calls keep their full IDs, signature included, so calls that share a base ID keep their own
	/// signatures.
	fn read_id_signatures(history: &mut Vec<ir::Item>) {
		let mut call_ids = HashMap::new();
		let mut out = Vec::with_capacity(history.len());
		for mut item in history.drain(..) {
			match &mut item.kind {
				ir::ItemKind::ToolCall { id, .. } => {
					let (base, signature) = split_tool_call_id(id);
					if let Some(signature) = signature {
						out.push(ir::Item {
							location: item.location,
							kind: ir::ItemKind::Reasoning {
								text: String::new(),
								signature: GeminiThoughtSignature::encode(id, signature),
							},
						});
					}
					call_ids.insert(base.to_string(), id.clone());
				},
				ir::ItemKind::ToolResult { call_id, .. } => {
					if let Some(id) = call_ids.get(split_tool_call_id(call_id).0) {
						*call_id = id.clone();
					}
				},
				_ => {},
			}
			out.push(item);
		}
		*history = out;
	}
}

pub mod to_completions {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_http::Body;
	use serde_json::Value;

	use super::*;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::{GeminiThoughtSignature, ToolCallSource};
	use crate::types::completions::typed as completions;
	use crate::{StreamingUsageGuard, json, parse};

	type LoggedToolCall = (Option<String>, Option<String>, String);
	type LoggedToolCalls = HashMap<u32, LoggedToolCall>;

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp: vg::GenerateContentResponse =
			serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
		let id = resp.response_id.as_deref().map(strng::new);
		let finish_reasons = resp.finish_reasons();
		let reported_total = resp
			.usage_metadata
			.as_ref()
			.map(|metadata| metadata.counts().2);
		let mut dropped = ir::Drops::logged("vertex gemini reply fields not sent to completions");
		// An IR reply holds one candidate, so each further candidate is read on its own and becomes
		// its own choice. Its call IDs are seeded apart, as every candidate numbers its calls from 0.
		let mut candidates = std::mem::take(&mut resp.candidates).into_iter();
		resp.candidates.extend(candidates.next());
		let Ok(reply) = resp.into_ir(&mut dropped);
		let reply_id = reply.id.clone();
		let mut typed = completions_reply(reply, &mut dropped);
		for (index, candidate) in candidates
			.enumerate()
			.map(|(index, candidate)| (index + 1, candidate))
		{
			let candidate = vg::GenerateContentResponse {
				candidates: vec![candidate],
				response_id: Some(format!("{reply_id}_{index}")),
				..Default::default()
			};
			let Ok(reply) = candidate.into_ir(&mut dropped);
			let mut choice = completions_reply(reply, &mut dropped)
				.choices
				.pop()
				.expect("a completions reply has one choice");
			choice.index = u32::try_from(index).unwrap_or(u32::MAX);
			typed.choices.push(choice);
		}
		// The IR derives the total, but Gemini's can count more, such as tool-use prompt tokens.
		if let (Some(usage), Some(total)) = (typed.usage.as_mut(), reported_total) {
			usage.total_tokens = u32::try_from(total).unwrap_or(u32::MAX);
		}
		let inner =
			json::convert::<_, types::completions::Response>(&typed).map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: inner,
			usage: None,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	fn completions_reply(mut reply: ir::Reply, dropped: &mut ir::Drops) -> completions::Response {
		write_id_signatures(&mut reply.parts);
		join_reasoning(&mut reply.parts);
		let Ok(mut response) = completions::Response::from_ir(reply, dropped);
		// TODO(mk): The Chat Completions writer leaves out empty content, which the old translation sent.
		for choice in &mut response.choices {
			let message = &mut choice.message;
			if message.content.is_none()
				&& message.tool_calls.is_none()
				&& message.reasoning_content.is_none()
			{
				message.content = Some(String::new());
			}
		}
		response
	}

	/// TODO(mk): Joins thoughts split by visible text with nothing between them, as the old
	/// translation did.
	fn join_reasoning(parts: &mut Vec<ir::ReplyPart>) {
		let mut first = None;
		let mut joined = String::new();
		for (index, part) in parts.iter().enumerate() {
			if let ir::ReplyPart::Reasoning { text, .. } = part {
				first.get_or_insert(index);
				joined.push_str(text);
			}
		}
		let Some(first) = first else {
			return;
		};
		let mut index = 0;
		parts.retain(|part| {
			let keep = index == first || !matches!(part, ir::ReplyPart::Reasoning { .. });
			index += 1;
			keep
		});
		let ir::ReplyPart::Reasoning { text, .. } = &mut parts[first] else {
			unreachable!("the first reasoning part is kept in place");
		};
		*text = joined;
	}

	/// Each call's thought signature moves from its reasoning carrier into the call ID, which Chat
	/// Completions clients echo back. Gemini can repeat a call ID, so a carrier goes to the call
	/// that follows it.
	fn write_id_signatures(parts: &mut Vec<ir::ReplyPart>) {
		let mut carrier = None;
		parts.retain_mut(|part| match part {
			ir::ReplyPart::Reasoning { signature, .. } => {
				let Some(decoded) = GeminiThoughtSignature::decode(signature) else {
					return true;
				};
				carrier = Some(decoded);
				false
			},
			ir::ReplyPart::ToolCall { id, .. } => {
				if let Some(carrier) = carrier.take() {
					assert_eq!(
						carrier.call_id, *id,
						"the Gemini reader puts each signature before its call"
					);
					*id = join_tool_call_id(std::mem::take(id), Some(&carrier.signature));
				}
				true
			},
			_ => true,
		});
		assert!(
			carrier.is_none(),
			"the Gemini reader puts each signature before its call"
		);
	}

	#[derive(Default)]
	struct DecodedParts<'a> {
		content: String,
		reasoning: String,
		calls: Vec<DecodedCall<'a>>,
	}

	/// Borrows the function-call fields from the source content; the callers own the single
	/// `String`/`Value` allocation the typed message requires, so the decode itself clones nothing.
	struct DecodedCall<'a> {
		id: Option<&'a str>,
		name: &'a str,
		args: &'a Value,
		thought_signature: Option<&'a str>,
	}

	fn decode_parts<'a>(content: Option<&'a vg::Content>) -> DecodedParts<'a> {
		let mut out = DecodedParts::default();
		let Some(content) = content else {
			return out;
		};
		for part in &content.parts {
			match part {
				vg::Part::Text(t) if t.thought == Some(true) => out.reasoning.push_str(&t.text),
				vg::Part::Text(t) => out.content.push_str(&t.text),
				vg::Part::FunctionCall(fc) => out.calls.push(DecodedCall {
					id: fc.function_call.id.as_deref(),
					name: &fc.function_call.name,
					args: &fc.function_call.args,
					thought_signature: fc.thought_signature.as_deref(),
				}),
				_ => {},
			}
		}
		out
	}

	fn encode_args(args: &Value) -> String {
		serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string())
	}

	fn tool_call_id(native: Option<&str>, seed: &str, index: u32) -> String {
		native
			.map(str::to_string)
			.unwrap_or_else(|| format!("call_{seed}_{index}"))
	}

	fn map_finish_reason(reason: Option<&str>) -> completions::FinishReason {
		use completions::FinishReason;
		match reason {
			Some("MAX_TOKENS") => FinishReason::Length,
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
			) => FinishReason::ContentFilter,
			// STOP, MALFORMED_FUNCTION_CALL, IMAGE_OTHER, NO_IMAGE, OTHER,
			// FINISH_REASON_UNSPECIFIED, None, and any future value.
			_ => FinishReason::Stop,
		}
	}

	fn finish_with_tool_override(
		reason: Option<&str>,
		saw_tool_call: bool,
	) -> completions::FinishReason {
		let mapped = map_finish_reason(reason);
		if saw_tool_call && matches!(mapped, completions::FinishReason::Stop) {
			completions::FinishReason::ToolCalls
		} else {
			mapped
		}
	}

	/// Per-stream state for translating native Gemini SSE chunks into OpenAI
	/// `chat.completion.chunk`s. Carries the cross-chunk invariants: `role` is emitted
	/// once, tool-call ids/indices are assigned in order, and the finish reason gets the
	/// tool-call override if any function call was seen in the stream.
	pub(super) struct StreamState {
		created: u32,
		stream_id: Option<String>,
		model_version: String,
		role_emitted: bool,
		saw_function_call: bool,
		tool_index: u32,
	}

	impl StreamState {
		pub(super) fn new() -> Self {
			Self {
				created: chrono::Utc::now().timestamp() as u32,
				stream_id: None,
				model_version: String::new(),
				role_emitted: false,
				saw_function_call: false,
				tool_index: 0,
			}
		}
		pub(super) fn translate(
			&mut self,
			chunk: &vg::GenerateContentResponse,
		) -> Option<completions::StreamResponse> {
			let id = self
				.stream_id
				.get_or_insert_with(|| {
					chunk
						.response_id
						.clone()
						.unwrap_or_else(|| format!("vertex-gemini-{}", self.created))
				})
				.clone();
			if self.model_version.is_empty()
				&& let Some(m) = &chunk.model_version
			{
				self.model_version = m.clone();
			}

			let mut delta = completions::StreamResponseDelta::default();
			if !self.role_emitted {
				self.role_emitted = true;
				delta.role = Some(completions::Role::Assistant);
			}

			// Use only the first answer; streaming multiple `candidates` is rare (most models return
			// one, some reject asking for more) and unsupported here. Non-streaming returns all.
			let cand = chunk.candidates.first();
			let decoded = decode_parts(cand.and_then(|c| c.content.as_ref()));

			let mut tool_calls = Vec::new();
			for call in &decoded.calls {
				self.saw_function_call = true;
				let idx = self.tool_index;
				self.tool_index += 1;
				tool_calls.push(completions::ChatCompletionMessageToolCallChunk {
					index: idx,
					id: Some(join_tool_call_id(
						tool_call_id(call.id, &id, idx),
						call.thought_signature,
					)),
					r#type: Some(completions::FunctionType::Function),
					function: Some(completions::FunctionCallStream {
						name: Some(call.name.to_string()),
						arguments: Some(encode_args(call.args)),
					}),
					extra_content: None,
				});
			}

			// `saw_function_call` carries across chunks, so a finish reason in a later chunk still
			// upgrades to `tool_calls` when an earlier chunk emitted the call.
			let finish = match cand.and_then(|c| c.finish_reason.as_deref()) {
				Some(reason) => Some(finish_with_tool_override(
					Some(reason),
					self.saw_function_call,
				)),
				None
					if chunk.candidates.is_empty()
						&& chunk
							.prompt_feedback
							.as_ref()
							.and_then(|pf| pf.block_reason.as_ref())
							.is_some() =>
				{
					Some(completions::FinishReason::ContentFilter)
				},
				None => None,
			};

			if !decoded.content.is_empty() {
				delta.content = Some(decoded.content);
			}
			if !decoded.reasoning.is_empty() {
				delta.reasoning_content = Some(decoded.reasoning);
			}
			if !tool_calls.is_empty() {
				delta.tool_calls = Some(tool_calls);
			}

			let has_delta = delta.role.is_some()
				|| delta.content.is_some()
				|| delta.reasoning_content.is_some()
				|| delta.tool_calls.is_some();
			// Gemini attaches cumulative usageMetadata to interim content chunks too; only surface it
			// on a terminal chunk (one carrying finish_reason, or a usage-only chunk with no delta) so
			// the client sees a single OpenAI-style final usage rather than a growing total on every
			// chunk. Telemetry and rate-limit accounting read the cumulative counts separately in
			// translate_stream, so suppressing it here does not affect them.
			let usage = chunk
				.usage_metadata
				.as_ref()
				.filter(|_| finish.is_some() || !has_delta)
				.map(build_usage);
			let choices = if has_delta || finish.is_some() {
				vec![completions::ChatChoiceStream {
					delta,
					finish_reason: finish,
					..Default::default()
				}]
			} else {
				vec![]
			};
			if choices.is_empty() && usage.is_none() {
				return None;
			}

			Some(completions::StreamResponse {
				id,
				choices,
				created: self.created,
				model: self.model_version.clone(),
				service_tier: chunk.usage_metadata.as_ref().and_then(openai_service_tier),
				system_fingerprint: None,
				object: "chat.completion.chunk".to_string(),
				usage,
			})
		}
	}

	/// Translate a native Gemini `:streamGenerateContent?alt=sse` stream into OpenAI
	/// `chat.completion.chunk` SSE. Gemini ends the HTTP stream without a `[DONE]`
	/// sentinel, so one is appended on successful close.
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		model: Strng,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		let mut state = StreamState::new();
		let mut saw_token = false;
		let mut last_token_at: Option<Instant> = None;
		let mut completion = log_content.completion.then(String::new);
		let mut tool_calls: Option<LoggedToolCalls> = log_content.tool_calls.then(HashMap::new);
		let body = parse::sse::json_transform_multi::<
			vg::GenerateContentResponse,
			completions::StreamResponse,
			_,
		>(b, buffer_limit, move |ev| {
			let chunk = match ev {
				parse::sse::SseJsonEvent::Data(Ok(c)) => c,
				parse::sse::SseJsonEvent::Data(Err(e)) => {
					tracing::debug!("failed to parse gemini stream chunk: {e}");
					return vec![];
				},
				parse::sse::SseJsonEvent::Done
				| parse::sse::SseJsonEvent::Eof
				| parse::sse::SseJsonEvent::Error => return vec![],
			};

			let now = Instant::now();
			if !saw_token {
				saw_token = true;
				last_token_at = Some(now);
				log.update(|r| r.response.first_token = Some(now));
			} else if let Some(prev) = last_token_at.replace(now) {
				let gap = now.duration_since(prev);
				log.update(|r| r.response.inter_chunk_latencies.record(gap));
			}
			if let Some(m) = &chunk.model_version {
				log.update(|r| {
					if r.response.provider_model.is_none() {
						r.response.provider_model = Some(strng::new(m));
					}
				});
			}
			record_provider_chunk(&log, &chunk);
			if let Some(um) = &chunk.usage_metadata {
				let (prompt, completion, total) = um.counts();
				log.update(|r| {
					r.response.input_tokens = Some(prompt);
					r.response.output_tokens = Some(completion);
					r.response.total_tokens = Some(total);
					r.response.cached_input_tokens = um.cached_content_token_count;
					r.response.reasoning_tokens = um.thoughts_token_count;
					r.response.service_tier = um
						.service_tier
						.as_deref()
						.or(um.traffic_type.as_deref())
						.map(strng::new);
				});
			}

			match state.translate(&chunk) {
				// Gemini may omit modelVersion on a chunk
				Some(mut sr) => {
					if sr.model.is_empty() {
						sr.model = model.to_string();
					}
					if let Some(choice) = sr.choices.first() {
						if let Some(content) = &choice.delta.content
							&& let Some(completion) = completion.as_mut()
						{
							completion.push_str(content);
						}
						if let Some(calls) = &choice.delta.tool_calls {
							for call in calls {
								if let Some(tool_calls) = tool_calls.as_mut() {
									let entry = tool_calls.entry(call.index).or_default();
									if let Some(id) = &call.id {
										entry.0 = Some(id.clone());
									}
									if let Some(function) = &call.function {
										if let Some(name) = &function.name {
											entry.1 = Some(name.clone());
										}
										if let Some(arguments) = &function.arguments {
											entry.2.push_str(arguments);
										}
									}
								}
							}
						}
						if let Some(finish_reason) = choice
							.finish_reason
							.as_ref()
							.and_then(crate::types::serialize_str)
						{
							let tool_parts = tool_calls.as_mut().and_then(|tool_calls| {
								crate::conversion::completions::finalize_streaming_tool_calls(
									tool_calls
										.drain()
										.map(|(idx, (id, name, arguments))| (idx, id, name, arguments)),
								)
							});
							let mut tool_parts = tool_parts;
							let mut finish_reason = Some(finish_reason);
							log.update(|r| {
								if let Some(completion) = completion.take() {
									r.response.completion = Some(vec![completion]);
								}
								crate::conversion::completions::build_output_messages(
									&mut r.response,
									tool_parts.take(),
									finish_reason.take(),
								);
							});
						}
					}
					vec![("", sr)]
				},
				None => vec![],
			}
		});
		parse::sse::append_done_on_success(body)
	}

	/// Maps Gemini service tiers and Vertex traffic types to OpenAI service tiers.
	fn openai_service_tier(um: &vg::UsageMetadata) -> Option<completions::ServiceTier> {
		let tier = match um.service_tier.as_deref().or(um.traffic_type.as_deref())? {
			"standard" | "ON_DEMAND" => completions::ServiceTier::Default,
			"flex" | "ON_DEMAND_FLEX" => completions::ServiceTier::Flex,
			"priority" | "ON_DEMAND_PRIORITY" => completions::ServiceTier::Priority,
			"PROVISIONED_THROUGHPUT" => completions::ServiceTier::Scale,
			_ => return None,
		};
		Some(tier)
	}

	fn build_usage(um: &vg::UsageMetadata) -> completions::Usage {
		let (prompt, completion, total) = um.counts();
		completions::Usage {
			prompt_tokens: prompt as u32,
			completion_tokens: completion as u32,
			total_tokens: total as u32,
			prompt_tokens_details: um.cached_content_token_count.map(|c| {
				completions::UsagePromptDetails {
					cached_tokens: Some(c),
					..Default::default()
				}
			}),
			completion_tokens_details: um.thoughts_token_count.map(|t| {
				completions::UsageCompletionDetails {
					reasoning_tokens: Some(t),
					..Default::default()
				}
			}),
			..Default::default()
		}
	}
}

pub mod from_messages {
	use super::*;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};

	pub fn translate(req: &types::messages::Request) -> Result<Vec<u8>, AIError> {
		let mut dropped = ir::Drops::logged("messages request fields not sent to vertex gemini");
		let request = req.into_ir(&mut dropped)?;
		let request = vg::GenerateContentRequest::from_ir(
			request,
			(ir::gemini::request::Extras::default(), &mut dropped),
		)?;
		serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
	}
}

pub mod to_messages {
	use std::time::Instant;

	use agent_http::Body;

	use super::*;
	use crate::conversion::ir::{self, ReadIntoIr, StopReason, WriteFromIr};
	use crate::conversion::{
		GeminiThoughtSignature, ProviderResponse, ProviderUsage, ToolCallSource,
	};
	use crate::types::messages::typed as messages;
	use crate::{StreamingUsageGuard, parse};

	type Events = Vec<(&'static str, messages::MessagesStreamEvent)>;

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let resp: vg::GenerateContentResponse =
			serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
		let id = resp.response_id.as_deref().map(strng::new);
		let finish_reasons = resp.finish_reasons();
		// Messages counts cached tokens apart from `input_tokens`; the log keeps Gemini's count, which
		// includes them.
		let usage = resp.usage_metadata.as_ref().map(provider_usage);
		let mut dropped = ir::Drops::logged("vertex gemini reply fields not sent to messages");
		let Ok(reply) = resp.into_ir(&mut dropped);
		let options = ir::messages::reply::ReplyOptions {
			keep_unparsed_tool_input: false,
		};
		let Ok(response) = messages::MessagesResponse::from_ir(reply, (options, &mut dropped));
		Ok(Box::new(ProviderResponse {
			response,
			usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}

	fn provider_usage(metadata: &vg::UsageMetadata) -> ProviderUsage {
		let (input_tokens, _, total_tokens) = metadata.counts();
		ProviderUsage {
			input_tokens,
			total_tokens,
			reasoning_tokens: metadata.thoughts_token_count,
			..Default::default()
		}
	}

	/// The kind of the content block open in the stream. Messages has one block open at a time.
	#[derive(Debug, Clone, Copy, PartialEq, Eq)]
	enum BlockKind {
		Text,
		Thinking,
	}

	struct StreamState {
		id: Option<String>,
		model: String,
		message_started: bool,
		message_stopped: bool,
		next_block: usize,
		open_block: Option<(BlockKind, usize)>,
		calls: u32,
		saw_token: bool,
		last_token_at: Option<Instant>,
		stop_reason: Option<StopReason>,
		usage: messages::Usage,
		/// The stop reason sent in `message_delta`, logged again at stream close.
		sent_stop_reason: Option<Strng>,
		/// Each is `None` when the matching log_content flag is off.
		logged_calls: Option<Vec<crate::OutputMessagePart>>,
		logged_completion: Option<String>,
	}

	impl StreamState {
		fn new(model: Strng, log_content: crate::LogContentFields) -> Self {
			Self {
				id: None,
				model: model.to_string(),
				message_started: false,
				message_stopped: false,
				next_block: 0,
				open_block: None,
				calls: 0,
				saw_token: false,
				last_token_at: None,
				stop_reason: None,
				usage: messages::Usage::default(),
				sent_stop_reason: None,
				logged_calls: log_content.tool_calls.then(Vec::new),
				logged_completion: log_content.completion.then(String::new),
			}
		}

		fn record_token(&mut self, log: &StreamingUsageGuard) {
			let now = Instant::now();
			if !self.saw_token {
				self.saw_token = true;
				self.last_token_at = Some(now);
				log.update(|r| r.response.first_token = Some(now));
			} else if let Some(prev) = self.last_token_at.replace(now) {
				let gap = now.duration_since(prev);
				log.update(|r| r.response.inter_chunk_latencies.record(gap));
			}
		}

		/// Returns the index of an open block of `kind`, opening one if needed.
		fn open(&mut self, kind: BlockKind, out: &mut Events) -> usize {
			if let Some((open, index)) = self.open_block
				&& open == kind
			{
				return index;
			}
			self.close(out);
			let index = self.next_block;
			self.next_block += 1;
			let content_block = match kind {
				BlockKind::Text => messages::ContentBlock::text(String::new()),
				BlockKind::Thinking => messages::ContentBlock::Thinking {
					thinking: String::new(),
					signature: String::new(),
				},
			};
			out.push(
				messages::MessagesStreamEvent::ContentBlockStart {
					index,
					content_block,
				}
				.into_sse_tuple(),
			);
			self.open_block = Some((kind, index));
			index
		}

		fn close(&mut self, out: &mut Events) {
			if let Some((_, index)) = self.open_block.take() {
				out.push(messages::MessagesStreamEvent::ContentBlockStop { index }.into_sse_tuple());
			}
		}

		/// A block that opens and closes in one go, such as a tool call.
		fn whole_block(
			&mut self,
			content_block: messages::ContentBlock,
			delta: messages::ContentBlockDelta,
			out: &mut Events,
		) {
			self.close(out);
			let index = self.next_block;
			self.next_block += 1;
			out.push(
				messages::MessagesStreamEvent::ContentBlockStart {
					index,
					content_block,
				}
				.into_sse_tuple(),
			);
			out.push(messages::MessagesStreamEvent::ContentBlockDelta { index, delta }.into_sse_tuple());
			out.push(messages::MessagesStreamEvent::ContentBlockStop { index }.into_sse_tuple());
		}

		fn log_content(&self, log: &StreamingUsageGuard) {
			if self.logged_calls.is_none() && self.logged_completion.is_none() {
				return;
			}
			let calls = self.logged_calls.clone();
			let completion = self.logged_completion.clone();
			let finish_reason = self.sent_stop_reason.clone();
			let mut pending = Some((calls, completion, finish_reason));
			log.update(|r| {
				let Some((calls, completion, finish_reason)) = pending.take() else {
					return;
				};
				crate::conversion::completions::build_output_messages(
					&mut r.response,
					calls,
					finish_reason,
				);
				if let Some(completion) = completion {
					r.response.completion = Some(vec![completion]);
				}
			});
		}

		/// Sends `message_delta` and `message_stop` once. Without a finish reason from Gemini, only a
		/// clean close (`force`) ends the message, as `end_turn`.
		fn finish(&mut self, force: bool, out: &mut Events, log: &StreamingUsageGuard) {
			if self.message_stopped || !self.message_started {
				return;
			}
			let reason = match self.stop_reason.take() {
				Some(reason) => reason,
				None if force => StopReason::Completed,
				None => return,
			};
			self.close(out);
			let stop_reason = ir::messages::reply::write_stop_reason(&reason, self.calls > 0, false);
			self.sent_stop_reason = crate::types::serialize_str(&stop_reason);
			self.log_content(log);
			let usage = &self.usage;
			out.push(
				messages::MessagesStreamEvent::MessageDelta {
					delta: messages::MessageDelta {
						stop_reason: Some(stop_reason),
						stop_sequence: None,
					},
					usage: messages::MessageDeltaUsage {
						input_tokens: Some(usage.input_tokens),
						output_tokens: Some(usage.output_tokens),
						cache_creation_input_tokens: None,
						cache_read_input_tokens: usage.cache_read_input_tokens,
						cache_creation: None,
						iterations: Vec::new(),
					},
				}
				.into_sse_tuple(),
			);
			out.push(messages::MessagesStreamEvent::MessageStop.into_sse_tuple());
			self.message_stopped = true;
		}

		fn translate(
			&mut self,
			chunk: vg::GenerateContentResponse,
			log: &StreamingUsageGuard,
		) -> Events {
			let mut out = Vec::new();
			record_provider_chunk(log, &chunk);
			if let Some(model) = &chunk.model_version {
				if !self.message_started {
					self.model.clone_from(model);
				}
				log.update(|r| {
					if r.response.provider_model.is_none() {
						r.response.provider_model = Some(strng::new(model));
					}
				});
			}
			if let Some(metadata) = &chunk.usage_metadata {
				// The log keeps Gemini's counts, as the native stream does; the client gets Messages
				// usage, which counts cached tokens apart from `input_tokens`.
				let (input, output, total) = metadata.counts();
				log.update(|r| {
					r.response.input_tokens = Some(input);
					r.response.output_tokens = Some(output);
					r.response.total_tokens = Some(total);
					r.response.cached_input_tokens = metadata.cached_content_token_count;
					r.response.reasoning_tokens = metadata.thoughts_token_count;
				});
				self.usage = messages::Usage::from(ir::Usage::from(metadata));
			}
			let id = self
				.id
				.get_or_insert_with(|| {
					chunk
						.response_id
						.clone()
						.unwrap_or_else(|| format!("vertex-gemini-{}", chrono::Utc::now().timestamp_millis()))
				})
				.clone();
			if !self.message_started {
				self.message_started = true;
				out.push(
					messages::MessagesStreamEvent::MessageStart {
						message: messages::MessagesResponse::start(id.clone(), self.model.clone()),
					}
					.into_sse_tuple(),
				);
			}

			let candidate = chunk.candidates.into_iter().next();
			let finish_reason = candidate.as_ref().and_then(|c| c.finish_reason.clone());
			let parts = candidate.and_then(|c| c.content).map(|c| c.parts);
			for part in parts.into_iter().flatten() {
				match part {
					vg::Part::Text(vg::TextPart { text, .. }) if text.is_empty() => {},
					vg::Part::Text(vg::TextPart {
						text,
						thought: Some(true),
						..
					}) => {
						self.record_token(log);
						let index = self.open(BlockKind::Thinking, &mut out);
						out.push(
							messages::MessagesStreamEvent::ContentBlockDelta {
								index,
								delta: messages::ContentBlockDelta::ThinkingDelta { thinking: text },
							}
							.into_sse_tuple(),
						);
					},
					vg::Part::Text(vg::TextPart { text, .. }) => {
						self.record_token(log);
						let index = self.open(BlockKind::Text, &mut out);
						if let Some(completion) = self.logged_completion.as_mut() {
							completion.push_str(&text);
						}
						out.push(
							messages::MessagesStreamEvent::ContentBlockDelta {
								index,
								delta: messages::ContentBlockDelta::TextDelta { text },
							}
							.into_sse_tuple(),
						);
					},
					vg::Part::FunctionCall(vg::FunctionCallPart {
						function_call: call,
						thought_signature,
						..
					}) => {
						self.record_token(log);
						// Numbered as the buffered reader numbers them.
						let call_id = call
							.id
							.unwrap_or_else(|| format!("call_{id}_{}", self.calls));
						self.calls += 1;
						// The signature rides in a thinking block ahead of its call, as in a buffered
						// reply, and comes back on the next turn's call.
						if let Some(signature) = thought_signature.filter(|s| !s.is_empty()) {
							self.whole_block(
								messages::ContentBlock::Thinking {
									thinking: String::new(),
									signature: String::new(),
								},
								messages::ContentBlockDelta::SignatureDelta {
									signature: GeminiThoughtSignature::encode(&call_id, &signature),
								},
								&mut out,
							);
						}
						let args = match call.args {
							serde_json::Value::Null => serde_json::Value::Object(Default::default()),
							args => args,
						};
						if let Some(calls) = self.logged_calls.as_mut() {
							calls.push(crate::OutputMessagePart::ToolCall {
								id: strng::new(&call_id),
								name: strng::new(&call.name),
								arguments: args.clone(),
							});
						}
						self.whole_block(
							messages::ContentBlock::ToolUse {
								id: call_id,
								name: call.name,
								input: serde_json::Value::Object(Default::default()),
								cache_control: None,
							},
							messages::ContentBlockDelta::InputJsonDelta {
								partial_json: args.to_string(),
							},
							&mut out,
						);
					},
					_ => {},
				}
			}

			if finish_reason.is_some() {
				self.stop_reason = Some(ir::gemini::reply::stop_reason(finish_reason.as_deref()));
			} else if chunk
				.prompt_feedback
				.is_some_and(|feedback| feedback.block_reason.is_some())
			{
				self.stop_reason = Some(StopReason::ContentFilter);
			}
			// Gemini reports usage on the chunk with the finish reason, so the message can end here.
			self.finish(false, &mut out, log);
			out
		}

		fn on_done(&mut self, log: &StreamingUsageGuard) -> Events {
			let mut out = Vec::new();
			self.finish(true, &mut out, log);
			// Content can arrive after the finish reason; log it too.
			self.log_content(log);
			out
		}
	}

	/// Translates a native Gemini `:streamGenerateContent?alt=sse` stream into Messages events.
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		model: Strng,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		let mut state = StreamState::new(model, log_content);
		// Gemini sends no [DONE]; one appended on a clean close ends the message.
		let b = parse::sse::append_done_on_success(b);
		parse::sse::json_transform_multi::<vg::GenerateContentResponse, messages::MessagesStreamEvent, _>(
			b,
			buffer_limit,
			move |ev| match ev {
				parse::sse::SseJsonEvent::Data(Ok(chunk)) => state.translate(chunk, &log),
				parse::sse::SseJsonEvent::Data(Err(e)) => {
					tracing::debug!("failed to parse gemini stream chunk: {e}");
					vec![]
				},
				parse::sse::SseJsonEvent::Done | parse::sse::SseJsonEvent::Eof => state.on_done(&log),
				// A failed stream is not ended as if it were complete.
				parse::sse::SseJsonEvent::Error => vec![],
			},
		)
	}
}
