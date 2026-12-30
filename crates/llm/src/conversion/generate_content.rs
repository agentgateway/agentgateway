use agent_core::prelude::Strng;
use agent_core::strng;
use bytes::Bytes;

use crate::types::ResponseType;
use crate::types::generate_content::typed as generate_content;
use crate::{AIError, logged_response_parsing, types};

#[cfg(test)]
#[path = "generate_content_tests.rs"]
mod tests;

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
	let mut logged = crate::LogBudget::default();
	crate::parse::sse::json_passthrough::<generate_content::GenerateContentResponse>(
		b,
		buffer_limit,
		move |f| {
			// Gemini sends no [DONE] sentinel, so the guard flushes on drop.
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
								generate_content::Part::Text(t) if t.thought != Some(true) => Some(t.text.as_str()),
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
							logged.append(first, &text);
						}
					});
				}
			}
		},
	)
}

fn record_provider_chunk(
	log: &crate::StreamingUsageGuard,
	chunk: &generate_content::GenerateContentResponse,
) {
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
	use std::collections::{HashMap, HashSet};

	use serde::Deserialize;
	use serde_json::Value;

	use super::*;
	use crate::InputFormat;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::completions::typed as completions;

	pub fn translate(req: &types::completions::Request) -> Result<Vec<u8>, AIError> {
		let mut dropped =
			ir::Drops::logged("completions request fields not sent to gemini generateContent");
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
		let request = generate_content::GenerateContentRequest::from_ir(
			request,
			(extras(req, thinking_config), &mut dropped),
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
	) -> Option<generate_content::ThinkingConfig> {
		let (key, config) = ["thinking_config", "thinkingConfig"]
			.into_iter()
			.find_map(|key| Some((key, req.rest.get(key)?)))?;
		if let Ok(config) = generate_content::ThinkingConfig::deserialize(config) {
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
		thinking_config: Option<generate_content::ThinkingConfig>,
	) -> ir::generate_content::Extras {
		let field = |first: &str, second: &str| req.rest.get(first).or_else(|| req.rest.get(second));
		ir::generate_content::Extras {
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
				Some(settings) => Vec::<generate_content::SafetySetting>::deserialize(settings)
					.unwrap_or_else(|e| {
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
		ir::generate_content::extension_media_type(named).map(str::to_string)
	}

	/// Prefer exact IDs because parallel calls can share a base ID.
	fn read_id_signatures(history: &mut [ir::Item]) {
		let mut call_ids = HashSet::new();
		let mut by_base = HashMap::new();
		for item in history {
			match &mut item.kind {
				ir::ItemKind::ToolCall {
					id,
					thought_signature,
					..
				} => {
					let (base, signature) = split_tool_call_id(id);
					if let Some(signature) = signature {
						*thought_signature = Some((item.location, signature.to_string()));
					}
					call_ids.insert(id.as_str());
					by_base.insert(base, id.as_str());
				},
				ir::ItemKind::ToolResult { call_id, .. } => {
					if !call_ids.contains(call_id.as_str())
						&& let Some(&id) = by_base.get(split_tool_call_id(call_id).0)
					{
						id.clone_into(call_id);
					}
				},
				_ => {},
			}
		}
	}
}

pub mod to_completions {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;

	use super::join_tool_call_id;
	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::types::completions::typed as completions;
	use crate::types::generate_content::typed as generate_content;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

	/// # Errors
	///
	/// Returns an error if the Gemini response cannot be parsed or the translated response cannot
	/// be converted into the client response type.
	///
	/// # Panics
	///
	/// Panics if the Chat Completions writer violates its invariant of one choice per IR reply.
	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp: generate_content::GenerateContentResponse =
			serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
		let id = resp.response_id.as_deref().map(strng::new);
		let finish_reasons = resp.finish_reasons();
		let mut dropped =
			ir::Drops::logged("gemini generateContent reply fields not sent to completions");
		// An IR reply holds one candidate, so each further candidate is read on its own and becomes
		// its own choice. Its call IDs are seeded apart, as every candidate numbers its calls from 0.
		let mut candidates = std::mem::take(&mut resp.candidates).into_iter();
		resp.candidates.extend(candidates.next());
		let Ok(reply) = resp.into_ir(&mut dropped);
		let mut typed = completions_reply(reply, &mut dropped);
		let mut candidate_seed = None;
		for (index, candidate) in candidates
			.enumerate()
			.map(|(index, candidate)| (index + 1, candidate))
		{
			let reply_id =
				candidate_seed.get_or_insert_with(|| ir::generate_content::call_id_seed(&typed.id));
			let candidate = generate_content::GenerateContentResponse {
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

	/// Each call's thought signature moves into its ID, which Chat Completions clients echo back.
	fn write_id_signatures(parts: &mut [ir::ReplyPart]) {
		for part in parts {
			if let ir::ReplyPart::ToolCall {
				id,
				thought_signature,
				..
			} = part
				&& let Some(signature) = thought_signature.take()
			{
				*id = join_tool_call_id(std::mem::take(id), Some(&signature));
			}
		}
	}

	/// All chunks use the first Gemini event's model, falling back to `model` if absent.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		model: &str,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		let created = u32::try_from(chrono::Utc::now().timestamp().max(0)).unwrap_or(u32::MAX);
		ir::stream::serve(
			b,
			buffer_limit,
			ir::generate_content::StreamReader::new(
				format!("vertex-gemini-{created}"),
				model.to_string(),
				true,
				log_content.tool_calls,
			),
			ir::completions::StreamWriter::new(created),
			log,
			log_content.completion,
			"gemini generateContent stream fields not sent to completions",
		)
	}
}

pub mod from_messages {
	use super::*;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};

	pub fn translate(req: &types::messages::Request) -> Result<Vec<u8>, AIError> {
		let mut dropped =
			ir::Drops::logged("messages request fields not sent to gemini generateContent");
		let request = req.into_ir(&mut dropped)?;
		let request = generate_content::GenerateContentRequest::from_ir(
			request,
			(Default::default(), &mut dropped),
		)?;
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
		let request = generate_content::GenerateContentRequest::from_ir(
			request,
			(Default::default(), &mut dropped),
		)?;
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
	use agent_http::Body;

	use super::*;
	use crate::StreamingUsageGuard;
	use crate::conversion::ir::{self, WriteFromIr};
	use crate::types::messages::typed as messages;

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let (reply, meta) = read_reply(bytes)?;
		let mut dropped = ir::Drops::logged("gemini generateContent reply fields not sent to messages");
		let Ok(response) =
			messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
		Ok(meta.wrap(response))
	}

	/// The reply takes Gemini's response ID and model, falling back to a new message ID and `model`.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		model: &str,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::generate_content::StreamReader::new(
				super::super::bedrock::helpers::generate_anthropic_message_id(),
				model.to_string(),
				false,
				log_content.tool_calls,
			),
			ir::messages::StreamWriter::new(),
			log,
			log_content.completion,
			"gemini generateContent stream fields not sent to messages",
		)
	}
}

pub mod to_responses {
	use std::sync::Arc;

	use agent_http::Body;

	use super::*;
	use crate::conversion::ir::{self, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::types::responses::typed as responses;
	use crate::{StreamingUsageGuard, json};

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

	/// The reply takes Gemini's response ID and model, falling back to a new response ID and `model`.
	#[must_use]
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		model: &str,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<Arc<NamespaceToolMap>>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::generate_content::StreamReader::new(
				ir::responses::item_id("resp"),
				model.to_string(),
				false,
				log_content.tool_calls,
			),
			ir::responses::StreamWriter::new(namespaces).with_requested_model(model),
			log,
			log_content.completion,
			"gemini generateContent stream fields not sent to responses",
		)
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

	let resp: generate_content::GenerateContentResponse =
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
	let Ok(mut reply) = resp.into_ir(&mut dropped);
	make_call_ids_distinct(&mut reply);
	Ok((reply, meta))
}

fn make_call_ids_distinct(reply: &mut crate::conversion::ir::Reply) {
	use crate::conversion::ir::ReplyPart;
	use crate::conversion::ir::generate_content::{CallIds, call_id_seed};

	let seed = call_id_seed(&reply.id);
	let mut ids = CallIds::default();
	let calls = reply.parts.iter_mut().filter_map(|part| match part {
		ReplyPart::ToolCall { id, .. } => Some(id),
		_ => None,
	});
	for (index, id) in (0..).zip(calls) {
		*id = ids.take(Some(std::mem::take(id)), &seed, index);
	}
}

/// OpenAI clients echo tool IDs, so the ID carries the signature Gemini 3 requires on replay.
/// Vertex rejects the ID field on function calls and results.
/// The synthesized base ID cannot contain the separator.
const THOUGHT_SIGNATURE_SEPARATOR: &str = "__thought__";

fn split_tool_call_id(raw: &str) -> (&str, Option<&str>) {
	match raw.split_once(THOUGHT_SIGNATURE_SEPARATOR) {
		Some((base, sig)) if !sig.is_empty() => (base, Some(sig)),
		_ => (raw, None),
	}
}

pub(crate) fn join_tool_call_id(base: String, signature: Option<&str>) -> String {
	match signature {
		Some(sig) if !sig.is_empty() => format!("{base}{THOUGHT_SIGNATURE_SEPARATOR}{sig}"),
		_ => base,
	}
}
