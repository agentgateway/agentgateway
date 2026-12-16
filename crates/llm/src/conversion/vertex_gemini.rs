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
		// Gemini's equivalent of `web_search_options` is the `googleSearch` tool. Its options
		// (`search_context_size`, `user_location`) have no Gemini counterpart.
		let web_search = typed.web_search_options.take();
		if let Some(options) = &web_search {
			for (field, present) in [
				(
					"web_search_options.search_context_size",
					options.search_context_size.is_some(),
				),
				(
					"web_search_options.user_location",
					options.user_location.is_some(),
				),
			] {
				if present {
					dropped.unsupported(field);
				}
			}
		}
		let google_search = web_search.is_some();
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
		let request = vg::GenerateContentRequest::from_ir(
			request,
			(extras(req, thinking_config, google_search), &mut dropped),
		)?;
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
		google_search: bool,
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
			google_search,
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
	use serde::Deserialize;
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
		let grounding = resp.candidates.first().and_then(grounding_extra);
		let Ok(reply) = resp.into_ir(&mut dropped);
		let reply_id = reply.id.clone();
		let mut typed = completions_reply(reply, &mut dropped);
		if let Some(choice) = typed.choices.first_mut() {
			choice.message.extra = grounding;
		}
		for (index, candidate) in candidates
			.enumerate()
			.map(|(index, candidate)| (index + 1, candidate))
		{
			let grounding = grounding_extra(&candidate);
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
			choice.message.extra = grounding;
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

	/// Maps Gemini `groundingMetadata` to the message fields Vertex's own OpenAI-compatible endpoint
	/// returns for the same response. The IR reply has no place for it, so it is read here.
	fn grounding_extra(candidate: &vg::Candidate) -> Option<Value> {
		let gm = candidate.rest.get("groundingMetadata")?;
		// Gemini counts offsets within one part; the message content joins the visible text parts,
		// so note where each part lands in it.
		let mut content = String::new();
		let mut spans = Vec::new();
		for part in candidate.content.iter().flat_map(|content| &content.parts) {
			spans.push(match part {
				vg::Part::Text(text) if text.thought != Some(true) => {
					let span = (content.len(), text.text.len());
					content.push_str(&text.text);
					Some(span)
				},
				_ => None,
			});
		}
		grounding_fields(gm, &content, &spans)
	}

	/// The `annotations` and `extra_properties` message fields for `groundingMetadata`, whose
	/// offsets count within the parts that `spans` place in `content`.
	fn grounding_fields(
		gm: &Value,
		content: &str,
		spans: &[Option<(usize, usize)>],
	) -> Option<Value> {
		let mut extra = serde_json::Map::new();
		let annotations = url_citations(gm, content, spans);
		if !annotations.is_empty() {
			extra.insert("annotations".into(), Value::from(annotations));
		}
		// Chat Completions has no field for the queries the model ran; use the one Vertex's
		// OpenAI-compatible endpoint uses. Read on its own so a malformed list drops only itself.
		let queries = gm
			.get("webSearchQueries")
			.and_then(|queries| Vec::<String>::deserialize(queries).ok())
			.filter(|queries| !queries.is_empty());
		if let Some(queries) = queries {
			extra.insert(
				"extra_properties".into(),
				serde_json::json!({ "google": { "web_search_queries": queries } }),
			);
		}
		(!extra.is_empty()).then_some(Value::Object(extra))
	}

	/// One `url_citation` annotation per (support, chunk) pair.
	fn url_citations(gm: &Value, content: &str, spans: &[Option<(usize, usize)>]) -> Vec<Value> {
		// Entries are read one by one, so a malformed entry drops only itself. A chunk keeps its
		// position, since supports refer to chunks by index.
		let entries = |field| {
			gm.get(field)
				.and_then(Value::as_array)
				.map(Vec::as_slice)
				.unwrap_or_default()
		};
		let chunks: Vec<_> = entries("groundingChunks")
			.iter()
			.map(|chunk| vg::GroundingChunk::deserialize(chunk).ok())
			.collect();
		let chunks = &chunks;
		entries("groundingSupports")
			.iter()
			.filter_map(|support| vg::GroundingSupport::deserialize(support).ok())
			.filter_map(|support| {
				let segment = support.segment.as_ref()?;
				// Offsets stay UTF-8 bytes, matching Vertex's OpenAI-compatible endpoint; OpenAI
				// defines them as character indices.
				let (offset, len) = (*spans.get(segment.part_index)?)?;
				let end = segment.end_index?;
				if segment.start_index >= end || end > len {
					return None;
				}
				let (start, end) = (offset + segment.start_index, offset + end);
				// Callers slice the content with these, so both must fall on character boundaries.
				(content.is_char_boundary(start) && content.is_char_boundary(end)).then_some((
					support.grounding_chunk_indices,
					start,
					end,
				))
			})
			.flat_map(|(indices, start, end)| {
				indices.into_iter().filter_map(move |i| {
					let web = chunks.get(i)?.as_ref()?.web.as_ref()?;
					let url = web.uri.as_deref().filter(|u| !u.is_empty())?;
					Some(serde_json::json!({
						"type": "url_citation",
						"url_citation": {
							"url": url,
							"title": web.title.as_deref().unwrap_or_default(),
							"start_index": start,
							"end_index": end,
						},
					}))
				})
			})
			.collect()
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
		/// The `index` of the answer this stream follows; Gemini omits a zero index.
		candidate: Option<u32>,
		/// Visible text streamed so far; streamed grounding offsets count within all of it.
		content: String,
		/// `groundingMetadata` fields received so far, sent with the finish reason as Vertex's
		/// OpenAI-compatible endpoint does.
		grounding: serde_json::Map<String, Value>,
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
				candidate: None,
				content: String::new(),
				grounding: serde_json::Map::new(),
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
			// Later chunks are matched by index, since they may list the answers in another order.
			if self.candidate.is_none() {
				self.candidate = chunk.candidates.first().map(|c| c.index.unwrap_or(0));
			}
			let cand = chunk
				.candidates
				.iter()
				.find(|c| Some(c.index.unwrap_or(0)) == self.candidate);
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

			if let Some(gm) = cand
				.and_then(|c| c.rest.get("groundingMetadata"))
				.and_then(Value::as_object)
			{
				// A later chunk may update only some fields; keep the others. Supports refer to
				// chunks by index, so the two are replaced together.
				for fields in [
					&["groundingChunks", "groundingSupports"][..],
					&["webSearchQueries"],
				] {
					let field = |name: &str| gm.get(name).filter(|value| !value.is_null());
					if fields.iter().any(|name| field(name).is_some()) {
						for name in fields {
							match field(name) {
								Some(value) => self.grounding.insert((*name).into(), value.clone()),
								None => self.grounding.remove(*name),
							};
						}
					}
				}
			}
			if !decoded.content.is_empty() {
				self.content.push_str(&decoded.content);
				delta.content = Some(decoded.content);
			}
			if finish.is_some() {
				let content = std::mem::take(&mut self.content);
				let grounding = std::mem::take(&mut self.grounding);
				if !grounding.is_empty() {
					// Streamed offsets have counted within all the text (part 0) in every stream seen
					// so far, so a support naming a later part is left out.
					let spans = [Some((0, content.len()))];
					delta.extra = grounding_fields(&Value::Object(grounding), &content, &spans);
				}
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
				|| delta.tool_calls.is_some()
				|| delta.extra.is_some();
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
		let mut dropped =
			ir::Drops::logged("messages request fields not sent to gemini generateContent");
		let request = req.into_ir(&mut dropped)?;
		let request = vg::GenerateContentRequest::from_ir(request, (Default::default(), &mut dropped))?;
		serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
	}
}

pub mod from_responses {
	use super::*;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::types::responses::typed as responses;
	use crate::{InputFormat, json};

	/// Namespaced tools are flattened for the request; the map restores them on the reply.
	pub fn translate(
		req: &types::responses::Request,
	) -> Result<(Vec<u8>, NamespaceToolMap), AIError> {
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(InputFormat::Responses, err))?;
		refuse_custom_tool_history(&typed)?;
		let namespaces = NamespaceToolMap::rewrite_request(&mut typed)?;
		let mut dropped =
			ir::Drops::logged("responses request fields not sent to gemini generateContent");
		let request = typed.into_ir(&mut dropped)?;
		let request = vg::GenerateContentRequest::from_ir(request, (Default::default(), &mut dropped))?;
		let body = serde_json::to_vec(&request).map_err(AIError::RequestMarshal)?;
		Ok((body, namespaces))
	}

	/// A custom tool call carries free-form text, but a Gemini function call takes only object
	/// arguments, so replaying one would show the model a call with the input missing. With the
	/// call refused, its output would reach Gemini as a function response with no name.
	fn refuse_custom_tool_history(req: &responses::CreateResponse) -> Result<(), AIError> {
		let responses::InputParam::Items(items) = &req.input else {
			return Ok(());
		};
		if items.iter().any(|item| {
			matches!(
				item,
				responses::InputItem::Item(
					responses::Item::CustomToolCall(_) | responses::Item::CustomToolCallOutput(_)
				)
			)
		}) {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"responses custom tool call history cannot be represented by gemini generateContent"
			)));
		}
		Ok(())
	}
}

pub mod to_messages {
	use super::*;
	use crate::conversion::ir::{self, WriteFromIr};
	use crate::types::messages::typed as messages;

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let (reply, meta) = read_reply(bytes)?;
		let mut dropped = ir::Drops::logged("gemini generateContent reply fields not sent to messages");
		let Ok(response) =
			messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
		Ok(meta.wrap(response))
	}
}

pub mod to_responses {
	use super::*;
	use crate::conversion::ir::{self, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::json;
	use crate::types::responses::typed as responses;

	pub fn translate_response(
		bytes: &Bytes,
		namespaces: Option<&NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let (reply, meta) = read_reply(bytes)?;
		let mut dropped =
			ir::Drops::logged("gemini generateContent reply fields not sent to responses");
		let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
		// The IR derives the total, but Gemini's can count more, such as tool-use prompt tokens.
		if let (Some(usage), Some(total)) = (typed.usage.as_mut(), meta.total_tokens) {
			usage.total_tokens = u32::try_from(total).unwrap_or(u32::MAX);
		}
		if let Some(namespaces) = namespaces {
			namespaces.restore_response(&mut typed);
		}
		let response =
			json::convert::<_, types::responses::Response>(&typed).map_err(AIError::ResponseParsing)?;
		Ok(meta.wrap(response))
	}
}

/// What the client format has no place for but the gateway logs.
struct ReplyMeta {
	id: Option<Strng>,
	finish_reasons: Option<Vec<Strng>>,
	total_tokens: Option<u64>,
	/// Messages has no field for reasoning tokens.
	usage: Option<super::ProviderUsage>,
}

impl ReplyMeta {
	fn wrap<T: ResponseType + 'static>(self, response: T) -> Box<dyn ResponseType> {
		Box::new(super::ProviderResponse {
			response,
			usage: self.usage,
			id: self.id,
			finish_reasons: self.finish_reasons,
			tool_calls: super::ToolCallSource::ClientResponse,
		})
	}
}

/// Reads the first candidate; Messages and Responses replies have room for only one.
fn read_reply(bytes: &Bytes) -> Result<(crate::conversion::ir::Reply, ReplyMeta), AIError> {
	use crate::conversion::ir::{self, ReadIntoIr};

	let resp: vg::GenerateContentResponse =
		serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
	let usage = resp.usage_metadata.as_ref();
	let meta = ReplyMeta {
		id: resp.response_id.as_deref().map(strng::new),
		finish_reasons: resp.finish_reasons(),
		total_tokens: usage.map(|metadata| metadata.counts().2),
		usage: usage.map(|metadata| {
			let (input_tokens, _, total_tokens) = metadata.counts();
			super::ProviderUsage {
				input_tokens,
				total_tokens,
				reasoning_tokens: metadata.thoughts_token_count,
				service_tier: metadata
					.service_tier
					.as_deref()
					.or(metadata.traffic_type.as_deref())
					.map(strng::new),
				..Default::default()
			}
		}),
	};
	let mut dropped = ir::Drops::logged("gemini generateContent reply fields not read");
	let Ok(reply) = resp.into_ir(&mut dropped);
	Ok((reply, meta))
}
