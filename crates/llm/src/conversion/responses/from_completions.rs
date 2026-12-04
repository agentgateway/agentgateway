use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use agent_core::strng::{self, Strng};
use agent_http::Body;
use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::conversion::messages::StreamingToolCalls;
use crate::parse::sse::{SseJsonEvent, SseTermination};
use crate::types::ResponseType;
use crate::{AIError, StreamingUsageGuard, logged_response_parsing, parse, types};

#[cfg(test)]
#[path = "from_completions_tests.rs"]
mod tests;

const TERM_CONTINUE: u8 = 0;
const TERM_COMPLETE: u8 = 1;
const TERM_ABORT: u8 = 2;

fn unsupported(reason: impl Into<agent_core::prelude::Strng>) -> AIError {
	AIError::UnsupportedConversion(reason.into())
}

pub fn translate(req: &types::completions::Request) -> Result<Vec<u8>, AIError> {
	let translated = translate_request(req)?;
	serde_json::to_vec(&translated).map_err(AIError::RequestMarshal)
}

pub fn translate_request(
	req: &types::completions::Request,
) -> Result<types::responses::Request, AIError> {
	let raw = req.rest.as_object();
	validate_request(req, raw)?;

	let model = req.model.as_deref().unwrap_or_default();
	let supports_cache = crate::conversion::supports_prompt_cache_breakpoint(model);

	let mut input = Vec::new();
	let mut custom_calls = HashSet::new();
	for message in &req.messages {
		translate_message(message, supports_cache, &mut input, &mut custom_calls)?;
	}

	let mut rest = Map::from_iter([("store".into(), Value::Bool(false))]);
	if let Some(raw) = raw {
		for field in [
			"parallel_tool_calls",
			"service_tier",
			"prompt_cache_key",
			"prompt_cache_retention",
			"safety_identifier",
		] {
			if let Some(value) = raw.get(field).filter(|value| !value.is_null()) {
				rest.insert(field.into(), value.clone());
			}
		}
		if supports_cache
			&& let Some(options) = raw
				.get("prompt_cache_options")
				.filter(|value| !value.is_null())
		{
			rest.insert("prompt_cache_options".into(), options.clone());
		}
		if let Some(metadata) = translate_metadata(raw)? {
			rest.insert("metadata".into(), metadata);
		}
		let mut text = Map::new();
		if let Some(format) = raw.get("response_format").filter(|value| !value.is_null()) {
			text.insert("format".into(), translate_response_format(format)?);
		}
		if let Some(verbosity) = raw.get("verbosity").filter(|value| !value.is_null()) {
			text.insert("verbosity".into(), verbosity.clone());
		}
		if !text.is_empty() {
			rest.insert("text".into(), Value::Object(text));
		}
	}
	if let Some(user) = &req.user {
		rest.insert("user".into(), Value::String(user.clone()));
	}
	if let Some(tools) = req.tools.as_deref() {
		rest.insert("tools".into(), translate_tool_declarations(tools)?);
	}
	if let Some(choice) = req.tool_choice.as_ref().filter(|value| !value.is_null()) {
		rest.insert("tool_choice".into(), translate_tool_choice(choice)?);
	}
	if let Some(obfuscation) = req
		.stream_options
		.as_ref()
		.and_then(|options| options.rest.get("include_obfuscation"))
		.filter(|value| !value.is_null())
	{
		if !obfuscation.is_boolean() {
			return Err(unsupported(
				"chat stream_options.include_obfuscation must be a boolean",
			));
		}
		rest.insert(
			"stream_options".into(),
			json!({"include_obfuscation": obfuscation}),
		);
	}

	let reasoning = if crate::conversion::supports_reasoning_effort(model) {
		req
			.reasoning_effort
			.as_ref()
			.and_then(types::serialize_str)
			.map(|effort| types::responses::RequestReasoning {
				effort: Some(effort.to_string()),
				rest: Value::Object(Map::new()),
			})
	} else {
		None
	};

	let max_output_tokens = max_output_tokens(req)?;
	Ok(types::responses::Request {
		input: types::responses::RequestInput::Items(
			input
				.into_iter()
				.map(types::responses::RawInputItem::from_value)
				.collect(),
		),
		model: req.model.clone(),
		moderation: req.moderation.clone(),
		max_output_tokens,
		temperature: req.temperature,
		top_p: req.top_p,
		stream: req.stream,
		instructions: None,
		vendor_extensions: None,
		reasoning,
		rest: Value::Object(rest),
	})
}

fn translate_metadata(raw: &Map<String, Value>) -> Result<Option<Value>, AIError> {
	let Some(metadata) = raw.get("metadata").filter(|value| !value.is_null()) else {
		return Ok(None);
	};
	if !metadata.is_object() {
		return Err(unsupported("chat metadata must be an object"));
	}
	Ok(Some(metadata.clone()))
}

fn max_output_tokens(req: &types::completions::Request) -> Result<Option<u32>, AIError> {
	if let (Some(completion_tokens), Some(tokens)) = (req.max_completion_tokens, req.max_tokens)
		&& completion_tokens != tokens
	{
		return Err(unsupported(
			"chat 'max_tokens' and 'max_completion_tokens' disagree",
		));
	}
	Ok(req.max_completion_tokens.or(req.max_tokens))
}

// Reject only semantics that genuinely cannot be represented by Responses;
// unmapped Chat parameters (such as stop, seed, penalties, logprobs, and
// unknown extensions) are accepted and dropped so common SDK requests work.
fn validate_request(
	req: &types::completions::Request,
	raw: Option<&Map<String, Value>>,
) -> Result<(), AIError> {
	if req.stop.is_some()
		|| req.seed.is_some()
		|| req.frequency_penalty.is_some_and(|p| p != 0.0)
		|| req.presence_penalty.is_some_and(|p| p != 0.0)
	{
		tracing::debug!(
			"dropping unmapped chat completions sampling fields during responses translation"
		);
	}
	let Some(object) = raw else {
		return Ok(());
	};
	if object
		.get("n")
		.and_then(Value::as_i64)
		.is_some_and(|n| n != 1)
	{
		return Err(unsupported(
			"responses only supports one chat completion choice",
		));
	}
	if object
		.get("store")
		.and_then(Value::as_bool)
		.unwrap_or(false)
	{
		return Err(unsupported(
			"chat field 'store' cannot be represented by responses; the translation is stateless",
		));
	}
	if object.get("audio").is_some_and(|value| !value.is_null()) {
		return Err(unsupported(
			"chat field 'audio' cannot be represented by responses",
		));
	}
	if let Some(modalities) = object.get("modalities").filter(|value| !value.is_null()) {
		let valid = modalities
			.as_array()
			.is_some_and(|items| items.iter().all(|m| m.as_str() == Some("text")));
		if !valid {
			return Err(unsupported(
				"chat field 'modalities' cannot be represented by responses",
			));
		}
	}
	Ok(())
}

fn translate_message(
	message: &types::completions::RequestMessage,
	supports_cache: bool,
	input: &mut Vec<Value>,
	custom_calls: &mut HashSet<String>,
) -> Result<(), AIError> {
	if !matches!(
		message.role.as_str(),
		"system" | "developer" | "user" | "assistant" | "tool"
	) {
		return Err(unsupported(strng::format!(
			"chat message role '{}' is unsupported",
			message.role
		)));
	}
	if message.role == "tool" {
		let call_id = message
			.tool_call_id
			.as_ref()
			.ok_or_else(|| unsupported("tool message is missing tool_call_id"))?;
		let output = translate_tool_output(message.content.as_ref(), supports_cache)?;
		let item_type = if custom_calls.contains(call_id) {
			"custom_tool_call_output"
		} else {
			"function_call_output"
		};
		input.push(json!({"type": item_type, "call_id": call_id, "output": output}));
		return Ok(());
	}

	let content = translate_content(message.content.as_ref(), &message.role, supports_cache)?;
	let has_tool_calls = message.role == "assistant"
		&& message
			.tool_calls
			.as_ref()
			.is_some_and(|calls| !calls.is_empty());

	if message.role == "assistant" {
		let refusal = message
			.rest
			.get("refusal")
			.and_then(Value::as_str)
			.filter(|text| !text.is_empty());
		let annotations = message
			.rest
			.get("annotations")
			.and_then(Value::as_array)
			.filter(|annotations| !annotations.is_empty());

		if let Some(annotations) = annotations {
			input.push(cited_output_message(
				content.as_ref(),
				refusal,
				annotations,
				input.len(),
			)?);
		} else if let Some(refusal) = refusal {
			let mut parts = match content {
				Some(Value::String(text)) if !text.is_empty() => {
					vec![json!({"type": "output_text", "text": text, "annotations": []})]
				},
				Some(Value::Array(parts)) => parts,
				_ => Vec::new(),
			};
			parts.push(json!({"type": "refusal", "refusal": refusal}));
			input.push(assistant_output_message(parts, input.len()));
		} else {
			match content {
				Some(Value::Array(parts)) if parts.is_empty() && has_tool_calls => {},
				Some(Value::Array(parts)) => {
					input.push(assistant_output_message(parts, input.len()));
				},
				Some(Value::String(text)) if text.is_empty() && has_tool_calls => {},
				Some(other) => {
					input.push(json!({"type": "message", "role": "assistant", "content": other}));
				},
				None if !has_tool_calls => {
					input.push(json!({"type": "message", "role": "assistant", "content": ""}));
				},
				None => {},
			}
		}

		for call in message.tool_calls.iter().flatten() {
			input.push(translate_tool_call(call, custom_calls)?);
		}
		return Ok(());
	}

	input.push(json!({
		"type": "message",
		"role": message.role,
		"content": content.unwrap_or_else(|| Value::String(String::new())),
	}));
	Ok(())
}

fn assistant_output_message(parts: Vec<Value>, position: usize) -> Value {
	json!({
		"type": "message",
		"id": format!("msg_{position:016x}"),
		"role": "assistant",
		"status": "completed",
		"content": parts,
	})
}

fn translate_tool_call(call: &Value, custom_calls: &mut HashSet<String>) -> Result<Value, AIError> {
	let custom = call.get("type").and_then(Value::as_str) == Some("custom");
	let kind = if custom { "custom" } else { "function" };
	let declaration = if custom {
		call.get("custom")
	} else {
		call.get("function")
	}
	.ok_or_else(|| unsupported("only function and custom tool calls are supported"))?;
	let call_id = call
		.get("id")
		.and_then(Value::as_str)
		.ok_or_else(|| unsupported(strng::format!("{kind} tool call is missing its id")))?;
	let name = declaration
		.get("name")
		.and_then(Value::as_str)
		.ok_or_else(|| unsupported(strng::format!("{kind} tool call is missing its name")))?;
	let payload_field = if custom { "input" } else { "arguments" };
	let payload = declaration
		.get(payload_field)
		.and_then(Value::as_str)
		.ok_or_else(|| {
			unsupported(strng::format!(
				"{kind} tool call is missing its {payload_field}"
			))
		})?;
	if custom {
		custom_calls.insert(call_id.to_string());
		return Ok(json!({
			"type": "custom_tool_call",
			"call_id": call_id,
			"name": name,
			"input": payload,
		}));
	}
	Ok(json!({
		"type": "function_call",
		"call_id": call_id,
		"name": name,
		"arguments": payload,
	}))
}

fn cited_output_message(
	content: Option<&Value>,
	refusal: Option<&str>,
	annotations: &[Value],
	position: usize,
) -> Result<Value, AIError> {
	let parts = match content {
		Some(Value::String(text)) => vec![json!({"type": "output_text", "text": text})],
		Some(Value::Array(parts)) => parts.clone(),
		_ => {
			return Err(unsupported(
				"chat annotations without assistant content cannot be represented by responses",
			));
		},
	};
	let [part] = parts.as_slice() else {
		return Err(unsupported(
			"chat annotations across several content parts cannot be represented by responses",
		));
	};
	if part.get("type").and_then(Value::as_str) != Some("output_text") {
		return Err(unsupported(
			"chat annotations require an assistant text content part",
		));
	}
	let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
	let annotations = annotations
		.iter()
		.map(responses_annotation)
		.collect::<Result<Vec<_>, _>>()?;
	let mut output_part = json!({
		"type": "output_text",
		"text": text,
		"annotations": annotations,
	});
	if let Some(breakpoint) = part.get("prompt_cache_breakpoint")
		&& let Some(object) = output_part.as_object_mut()
	{
		object.insert("prompt_cache_breakpoint".into(), breakpoint.clone());
	}
	let mut content_parts = vec![output_part];
	if let Some(refusal) = refusal {
		content_parts.push(json!({"type": "refusal", "refusal": refusal}));
	}
	Ok(assistant_output_message(content_parts, position))
}

fn responses_annotation(annotation: &Value) -> Result<Value, AIError> {
	if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
		return Err(unsupported(strng::format!(
			"chat annotation '{}' cannot be represented by responses",
			annotation
				.get("type")
				.and_then(Value::as_str)
				.unwrap_or("unknown")
		)));
	}
	let mut citation = annotation
		.get("url_citation")
		.and_then(Value::as_object)
		.cloned()
		.ok_or_else(|| unsupported("chat url_citation is missing its citation"))?;
	citation.insert("type".into(), Value::String("url_citation".into()));
	Ok(Value::Object(citation))
}

fn translate_tool_output(
	content: Option<&types::completions::Content>,
	supports_cache: bool,
) -> Result<Value, AIError> {
	let Some(content) = content else {
		return Ok(Value::String(String::new()));
	};
	match content {
		types::completions::Content::Text(text) => Ok(Value::String(text.clone())),
		types::completions::Content::Array(parts) => {
			let parts = parts
				.iter()
				.map(|part| {
					if part.r#type != "text" {
						return Err(unsupported(strng::format!(
							"tool content part '{}' is unsupported",
							part.r#type
						)));
					}
					let text = part
						.text
						.as_deref()
						.ok_or_else(|| unsupported("tool text content is missing text"))?;
					Ok(with_cache_breakpoint(
						json!({"type": "input_text", "text": text}),
						part,
						supports_cache,
					))
				})
				.collect::<Result<Vec<_>, AIError>>()?;
			Ok(Value::Array(parts))
		},
	}
}

fn translate_content(
	content: Option<&types::completions::Content>,
	role: &str,
	supports_cache: bool,
) -> Result<Option<Value>, AIError> {
	let Some(content) = content else {
		return Ok(None);
	};
	match content {
		types::completions::Content::Text(text) => Ok(Some(Value::String(text.clone()))),
		types::completions::Content::Array(parts) => parts
			.iter()
			.map(|part| {
				if part.r#type == "text" {
					let text_value = part.text.clone().unwrap_or_default();
					let text_part = if role == "assistant" {
						json!({"type": "output_text", "text": text_value, "annotations": []})
					} else {
						json!({"type": "input_text", "text": text_value})
					};
					return Ok(with_cache_breakpoint(text_part, part, supports_cache));
				}
				if part.r#type == "refusal" && role == "assistant" {
					let refusal = part
						.rest
						.get("refusal")
						.and_then(Value::as_str)
						.unwrap_or_default();
					return Ok(json!({"type": "refusal", "refusal": refusal}));
				}
				if part.r#type == "image_url" && role == "user" {
					let image = part.rest.get("image_url").cloned().unwrap_or(Value::Null);
					return match image {
						Value::String(url) => Ok(with_cache_breakpoint(
							json!({"type": "input_image", "image_url": url, "detail": "auto"}),
							part,
							supports_cache,
						)),
						Value::Object(mut image) => {
							if let Some(url) = image.remove("url") {
								image.insert("image_url".into(), url);
							}
							if !image.contains_key("image_url") && !image.contains_key("file_id") {
								return Err(unsupported("image_url content is missing its URL"));
							}
							if image.get("detail").is_none_or(Value::is_null) {
								image.insert("detail".into(), Value::String("auto".into()));
							}
							image.insert("type".into(), Value::String("input_image".into()));
							Ok(with_cache_breakpoint(
								Value::Object(image),
								part,
								supports_cache,
							))
						},
						_ => Err(unsupported("image_url content is missing its URL")),
					};
				}
				if part.r#type == "file" && role == "user" {
					let file = part
						.rest
						.get("file")
						.and_then(Value::as_object)
						.ok_or_else(|| unsupported("file content is missing its file object"))?;
					let mut input_file =
						Map::from_iter([("type".into(), Value::String("input_file".into()))]);
					for field in ["file_data", "file_id", "file_url", "filename"] {
						if let Some(value) = file.get(field).filter(|value| !value.is_null()) {
							input_file.insert(field.into(), value.clone());
						}
					}
					if !input_file.contains_key("file_data")
						&& !input_file.contains_key("file_id")
						&& !input_file.contains_key("file_url")
					{
						return Err(unsupported(
							"file content must provide file_data, file_id, or file_url",
						));
					}
					return Ok(with_cache_breakpoint(
						Value::Object(input_file),
						part,
						supports_cache,
					));
				}
				Err(unsupported(strng::format!(
					"chat content part '{}' is unsupported",
					part.r#type
				)))
			})
			.collect::<Result<Vec<_>, _>>()
			.map(Value::Array)
			.map(Some),
	}
}

fn with_cache_breakpoint(
	mut part: Value,
	source: &types::completions::ContentPart,
	supports_cache: bool,
) -> Value {
	if supports_cache
		&& let Some(breakpoint) = source
			.rest
			.get("prompt_cache_breakpoint")
			.filter(|value| !value.is_null())
		&& let Some(object) = part.as_object_mut()
	{
		object.insert("prompt_cache_breakpoint".into(), breakpoint.clone());
	}
	part
}

fn translate_tool_declarations(tools: &[Value]) -> Result<Value, AIError> {
	tools
		.iter()
		.map(|tool| {
			let kind = match tool.get("type").and_then(Value::as_str) {
				Some(kind @ ("function" | "custom")) => kind,
				_ => return Err(unsupported("only function and custom tools are supported")),
			};
			let mut declaration = tool
				.get(kind)
				.and_then(Value::as_object)
				.cloned()
				.ok_or_else(|| unsupported(strng::format!("{kind} tool is missing its definition")))?;
			declaration.insert("type".into(), Value::String(kind.into()));
			if kind == "function" {
				// Responses defaults to strict schemas while Chat Completions defaults to non-strict,
				// and Responses requires the parameters key (nullable for parameterless functions).
				if declaration.get("strict").is_none_or(Value::is_null) {
					declaration.insert("strict".into(), Value::Bool(false));
				}
				declaration
					.entry("parameters".to_string())
					.or_insert(Value::Null);
			} else if let Some(format) = declaration.get_mut("format") {
				flatten_custom_tool_format(format);
			}
			Ok(Value::Object(declaration))
		})
		.collect::<Result<Vec<_>, _>>()
		.map(Value::Array)
}

fn flatten_custom_tool_format(format: &mut Value) {
	let Some(object) = format.as_object_mut() else {
		return;
	};
	if object.get("type").and_then(Value::as_str) != Some("grammar") {
		return;
	}
	if let Some(Value::Object(grammar)) = object.remove("grammar") {
		for (key, value) in grammar {
			object.entry(key).or_insert(value);
		}
	}
}

fn translate_allowed_tool_refs(tools: &Value) -> Result<Value, AIError> {
	tools
		.as_array()
		.ok_or_else(|| unsupported("chat allowed_tools tools must be an array"))?
		.iter()
		.map(|tool| {
			let kind = match tool.get("type").and_then(Value::as_str) {
				Some(kind @ ("function" | "custom")) => kind,
				_ => return Err(unsupported("only function and custom tools are supported")),
			};
			let mut reference = tool
				.get(kind)
				.and_then(Value::as_object)
				.cloned()
				.ok_or_else(|| unsupported(strng::format!("{kind} tool is missing its definition")))?;
			reference.insert("type".into(), Value::String(kind.into()));
			Ok(Value::Object(reference))
		})
		.collect::<Result<Vec<_>, _>>()
		.map(Value::Array)
}

fn translate_tool_choice(choice: &Value) -> Result<Value, AIError> {
	if choice.is_string() {
		return Ok(choice.clone());
	}
	if choice.get("type").and_then(Value::as_str) == Some("allowed_tools") {
		let allowed = choice
			.get("allowed_tools")
			.ok_or_else(|| unsupported("chat tool_choice allowed_tools is missing"))?;
		let allowed = match allowed.as_array().map(Vec::as_slice) {
			Some([allowed]) => allowed,
			Some(_) => {
				return Err(unsupported(
					"chat tool_choice supports a single allowed_tools constraint",
				));
			},
			None => allowed,
		};
		let mode = allowed
			.get("mode")
			.and_then(Value::as_str)
			.ok_or_else(|| unsupported("chat tool_choice allowed_tools is missing its mode"))?;
		let tools = allowed
			.get("tools")
			.ok_or_else(|| unsupported("chat tool_choice allowed_tools is missing its tools"))?;
		return Ok(json!({
			"type": "allowed_tools",
			"mode": mode,
			"tools": translate_allowed_tool_refs(tools)?,
		}));
	}
	for kind in ["function", "custom"] {
		if let Some(name) = choice
			.pointer(&format!("/{kind}/name"))
			.and_then(Value::as_str)
		{
			return Ok(json!({"type": kind, "name": name}));
		}
	}
	Err(unsupported("chat tool_choice is unsupported"))
}

fn translate_response_format(format: &Value) -> Result<Value, AIError> {
	match format.get("type").and_then(Value::as_str) {
		Some("text" | "json_object") => Ok(format.clone()),
		Some("json_schema") => {
			let mut schema = format
				.get("json_schema")
				.cloned()
				.unwrap_or_else(|| json!({}));
			schema
				.as_object_mut()
				.ok_or_else(|| unsupported("json_schema must be an object"))?
				.insert("type".into(), Value::String("json_schema".into()));
			Ok(schema)
		},
		_ => Err(unsupported("chat response_format is unsupported")),
	}
}

pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
	let response: Value = serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
	let (translated_value, finish_reason) = translate_response_value(&response)?;
	let typed = serde_json::from_value::<types::completions::Response>(translated_value)
		.map_err(AIError::ResponseParsing)?;
	let provider_usage = extract_provider_usage(response.get("usage"));
	let id = response
		.get("id")
		.and_then(Value::as_str)
		.filter(|id| !id.is_empty())
		.map(strng::new);
	Ok(Box::new(super::super::ProviderResponse {
		response: typed,
		usage: provider_usage,
		id,
		finish_reasons: Some(vec![strng::new(finish_reason)]),
	}))
}

fn extract_provider_usage(usage: Option<&Value>) -> Option<super::super::ProviderUsage> {
	let usage = usage.filter(|u| !u.is_null())?;
	let input_tokens = usage
		.get("input_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(0);
	let output_tokens = usage
		.get("output_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(0);
	let total_tokens = usage
		.get("total_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(input_tokens + output_tokens);
	Some(super::super::ProviderUsage {
		input_tokens,
		total_tokens,
		reasoning_tokens: usage
			.pointer("/output_tokens_details/reasoning_tokens")
			.and_then(Value::as_u64),
		cache_creation_12h_input_tokens: usage
			.pointer("/input_tokens_details/cache_write_tokens_details/ttl_12h_tokens")
			.and_then(Value::as_u64),
		..Default::default()
	})
}

fn tool_call_id(item: &Value) -> Option<&str> {
	item
		.get("call_id")
		.and_then(Value::as_str)
		.filter(|id| !id.is_empty())
		.or_else(|| {
			item
				.get("id")
				.and_then(Value::as_str)
				.filter(|id| !id.is_empty())
		})
}

fn translate_response_value(response: &Value) -> Result<(Value, &'static str), AIError> {
	let status = response
		.get("status")
		.and_then(Value::as_str)
		.unwrap_or("completed");
	if status == "failed" || response.get("error").is_some_and(|e| !e.is_null()) {
		let code = response
			.pointer("/error/code")
			.and_then(Value::as_str)
			.unwrap_or("server_error");
		let message = response
			.pointer("/error/message")
			.and_then(Value::as_str)
			.unwrap_or("responses request failed");
		return Err(AIError::InvalidResponse(strng::format!(
			"{code}: {message}"
		)));
	}
	if !matches!(status, "completed" | "incomplete") {
		return Err(unsupported(strng::format!(
			"responses body with status '{status}' cannot be represented as chat"
		)));
	}
	let output = response
		.get("output")
		.and_then(Value::as_array)
		.ok_or_else(|| unsupported("responses body is missing its output"))?;

	let mut text: Option<String> = None;
	let mut text_chars = 0usize;
	let mut refusal = String::new();
	let mut annotations = Vec::new();
	let mut reasoning_parts: Vec<&str> = Vec::new();
	let mut tool_calls = Vec::new();
	for item in output {
		match item.get("type").and_then(Value::as_str) {
			Some("message") => {
				for part in item
					.get("content")
					.and_then(Value::as_array)
					.into_iter()
					.flatten()
				{
					match part.get("type").and_then(Value::as_str) {
						Some("output_text") => {
							let part_text = part.get("text").and_then(Value::as_str).unwrap_or_default();
							annotations.extend(translate_annotations(part, text_chars));
							text.get_or_insert_default().push_str(part_text);
							text_chars += part_text.chars().count();
						},
						Some("refusal") => refusal.push_str(
							part
								.get("refusal")
								.and_then(Value::as_str)
								.unwrap_or_default(),
						),
						Some(other) => {
							return Err(unsupported(strng::format!(
								"responses message content part '{other}' is unsupported"
							)));
						},
						None => {
							return Err(unsupported(
								"responses message content part is missing its type",
							));
						},
					}
				}
			},
			Some("custom_tool_call") => {
				let id = tool_call_id(item)
					.ok_or_else(|| unsupported("responses custom tool call is missing its id"))?;
				let name = item
					.get("name")
					.and_then(Value::as_str)
					.ok_or_else(|| unsupported("responses custom tool call is missing its name"))?;
				let input = item
					.get("input")
					.and_then(Value::as_str)
					.ok_or_else(|| unsupported("responses custom tool call is missing its input"))?;
				tool_calls.push(json!({
					"id": id,
					"type": "custom",
					"custom": {"name": name, "input": input},
				}));
			},
			Some("function_call") => {
				let id = tool_call_id(item)
					.ok_or_else(|| unsupported("responses function call is missing its id"))?;
				let name = item
					.get("name")
					.and_then(Value::as_str)
					.ok_or_else(|| unsupported("responses function call is missing its name"))?;
				let arguments = item
					.get("arguments")
					.and_then(Value::as_str)
					.ok_or_else(|| unsupported("responses function call is missing its arguments"))?;
				tool_calls.push(json!({
					"id": id,
					"type": "function",
					"function": {"name": name, "arguments": arguments},
				}));
			},
			Some("reasoning") => {
				let parts = item
					.get("content")
					.and_then(Value::as_array)
					.into_iter()
					.flatten()
					.filter(|part| part.get("type").and_then(Value::as_str) == Some("reasoning_text"))
					.chain(
						item
							.get("summary")
							.and_then(Value::as_array)
							.into_iter()
							.flatten(),
					);
				reasoning_parts.extend(parts.filter_map(|part| part.get("text").and_then(Value::as_str)));
			},
			Some(other) => {
				return Err(unsupported(strng::format!(
					"responses output item '{other}' is unsupported"
				)));
			},
			None => return Err(unsupported("responses output item is missing its type")),
		}
	}

	let finish = if status == "incomplete" {
		incomplete_finish_reason(response)
	} else if !tool_calls.is_empty() {
		"tool_calls"
	} else {
		"stop"
	};

	let mut message = json!({"role": "assistant", "content": text});
	let object = message.as_object_mut().expect("message object");
	if !refusal.is_empty() {
		object.insert("refusal".into(), Value::String(refusal));
	}
	if !reasoning_parts.is_empty() {
		object.insert(
			"reasoning_content".into(),
			Value::String(reasoning_parts.join("\n")),
		);
	}
	if !tool_calls.is_empty() {
		object.insert("tool_calls".into(), Value::Array(tool_calls));
	}
	if !annotations.is_empty() {
		object.insert("annotations".into(), Value::Array(annotations));
	}

	let mut translated = json!({
		"id": response.get("id").cloned().unwrap_or_else(|| json!("")),
		"object": "chat.completion",
		"created": response.get("created_at").cloned().unwrap_or_else(|| json!(0)),
		"model": response.get("model").cloned().unwrap_or_else(|| json!("")),
		"choices": [{"index": 0, "message": message, "finish_reason": finish}],
		"usage": translate_usage(response.get("usage")),
	});
	if let Some(tier) = response.get("service_tier").filter(|v| !v.is_null()) {
		translated["service_tier"] = tier.clone();
	}
	if let Some(moderation) = response.get("moderation").filter(|v| !v.is_null()) {
		translated["moderation"] = moderation.clone();
	}
	Ok((translated, finish))
}

fn translate_annotations(part: &Value, text_offset: usize) -> Vec<Value> {
	part
		.get("annotations")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(|annotation| translate_annotation(annotation, text_offset))
		.collect()
}

fn translate_annotation(annotation: &Value, text_offset: usize) -> Option<Value> {
	match annotation.get("type").and_then(Value::as_str) {
		Some("url_citation") => {
			let mut citation = annotation.as_object().cloned().unwrap_or_default();
			citation.remove("type");
			if text_offset > 0 {
				for key in ["start_index", "end_index"] {
					if let Some(idx) = citation.get(key).and_then(Value::as_u64) {
						citation.insert(key.into(), json!(idx.saturating_add(text_offset as u64)));
					}
				}
			}
			Some(json!({"type": "url_citation", "url_citation": citation}))
		},
		_ => None,
	}
}

fn is_supported_output_item(item: &Value) -> bool {
	matches!(
		item.get("type").and_then(Value::as_str),
		Some("message" | "function_call" | "custom_tool_call" | "reasoning")
	)
}

fn incomplete_finish_reason(response: &Value) -> &'static str {
	let Some(reason) = response
		.pointer("/incomplete_details/reason")
		.and_then(Value::as_str)
	else {
		return "length";
	};
	let normalized = reason.to_ascii_lowercase();
	if normalized == "content_filter" {
		return "content_filter";
	}
	if !normalized.contains("max") && !normalized.contains("token") && !normalized.contains("context")
	{
		tracing::warn!(
			reason,
			"unrecognized Responses incomplete reason; mapping to length"
		);
	}
	"length"
}

fn translate_usage(usage: Option<&Value>) -> Value {
	let Some(usage) = usage.filter(|usage| !usage.is_null()) else {
		return Value::Null;
	};
	let input_tokens = usage
		.get("input_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(0);
	let output_tokens = usage
		.get("output_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(0);
	let total_tokens = usage
		.get("total_tokens")
		.and_then(Value::as_u64)
		.unwrap_or(input_tokens + output_tokens);
	let mut prompt_details = Map::from_iter([(
		"cached_tokens".to_string(),
		usage
			.pointer("/input_tokens_details/cached_tokens")
			.cloned()
			.unwrap_or_else(|| json!(0)),
	)]);
	if let Some(written) = usage
		.pointer("/input_tokens_details/cache_write_tokens")
		.filter(|v| !v.is_null())
	{
		prompt_details.insert("cache_write_tokens".into(), written.clone());
	}
	json!({
		"prompt_tokens": input_tokens,
		"completion_tokens": output_tokens,
		"total_tokens": total_tokens,
		"prompt_tokens_details": prompt_details,
		"completion_tokens_details": {
			"reasoning_tokens": usage
				.pointer("/output_tokens_details/reasoning_tokens")
				.cloned()
				.unwrap_or_else(|| json!(0)),
		},
	})
}

struct StreamState {
	id: String,
	model: String,
	service_tier: Option<String>,
	created: u64,
	tools: HashMap<u32, (u32, bool)>,
	tool_argument_deltas: HashSet<u32>,
	emitted_text: HashSet<(u32, u32)>,
	emitted_refusals: HashSet<(u32, u32)>,
	emitted_annotations: HashSet<(u32, u32)>,
	emitted_reasoning: HashSet<u32>,
	part_text_offsets: HashMap<(u32, u32), usize>,
	emitted_text_chars: usize,
	finished: bool,
	saw_response: bool,
	saw_choice: bool,
	reasoning_section: Option<(&'static str, u32, u64)>,
	last_token_at: Option<Instant>,
	log: StreamingUsageGuard,
	completion: Option<String>,
	tool_calls: StreamingToolCalls,
	termination: Arc<AtomicU8>,
}

type StreamChunks = Vec<(&'static str, Value)>;

impl StreamState {
	fn new(
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		termination: Arc<AtomicU8>,
	) -> Self {
		Self {
			id: String::new(),
			model: String::new(),
			service_tier: None,
			created: 0,
			tools: HashMap::new(),
			tool_argument_deltas: HashSet::new(),
			emitted_text: HashSet::new(),
			emitted_refusals: HashSet::new(),
			emitted_annotations: HashSet::new(),
			emitted_reasoning: HashSet::new(),
			part_text_offsets: HashMap::new(),
			emitted_text_chars: 0,
			finished: false,
			saw_response: false,
			saw_choice: false,
			reasoning_section: None,
			last_token_at: None,
			log,
			completion: log_content.completion.then(String::new),
			tool_calls: StreamingToolCalls::new(log_content.tool_calls),
			termination,
		}
	}

	fn update_response_metadata(&mut self, response: &Value) {
		self.saw_response = true;
		if let Some(id) = response
			.get("id")
			.and_then(Value::as_str)
			.filter(|id| !id.is_empty())
		{
			self.id = id.to_string();
		}
		if let Some(model) = response
			.get("model")
			.and_then(Value::as_str)
			.filter(|model| !model.is_empty())
		{
			self.model = model.to_string();
		}
		if let Some(created) = response.get("created_at").and_then(Value::as_u64) {
			self.created = created;
		}
		if let Some(tier) = response
			.get("service_tier")
			.and_then(Value::as_str)
			.filter(|tier| !tier.is_empty())
		{
			self.service_tier = Some(tier.to_string());
		}
		update_stream_log(&self.log, response);
	}

	fn record_token_latency(&mut self) {
		let now = Instant::now();
		let prev = self.last_token_at.replace(now);
		self.log.update(|r| {
			if r.response.first_token.is_none() {
				r.response.first_token = Some(now);
			} else if let Some(prev) = prev {
				r.response
					.inter_chunk_latencies
					.record(now.duration_since(prev));
			}
		});
	}

	fn emit_delta(&mut self, delta: Value, event: &Value) -> StreamChunks {
		self.emit_deltas(vec![delta], event)
	}

	fn emit_deltas(&mut self, deltas: Vec<Value>, event: &Value) -> StreamChunks {
		if deltas.is_empty() {
			return StreamChunks::new();
		}
		if !self.saw_response {
			return self.terminal_error(json!({
				"message": "upstream Responses stream sent output before the response",
				"type": "server_error",
			}));
		}
		self.record_token_latency();
		deltas
			.into_iter()
			.map(|delta| {
				let delta = self.choice_delta(delta);
				(
					"",
					with_obfuscation(self.stream_chunk(delta, None, Value::Null), event),
				)
			})
			.collect()
	}

	fn choice_delta(&mut self, mut delta: Value) -> Value {
		if !self.saw_choice
			&& let Some(object) = delta.as_object_mut()
		{
			self.saw_choice = true;
			object.insert("role".into(), Value::String("assistant".into()));
		}
		delta
	}

	fn stream_chunk(&self, delta: Value, finish_reason: Option<&str>, usage: Value) -> Value {
		let mut chunk = json!({
			"id": self.id,
			"object": "chat.completion.chunk",
			"created": self.created,
			"model": self.model,
			"choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
			"usage": usage,
		});
		if let Some(tier) = &self.service_tier {
			chunk["service_tier"] = Value::String(tier.clone());
		}
		chunk
	}

	fn usage_chunk(&self, usage: Value) -> Value {
		let mut chunk = self.stream_chunk(Value::Null, None, usage);
		chunk["choices"] = Value::Array(Vec::new());
		chunk
	}

	fn open_tool_call(&mut self, output: u32, item: &Value) -> Value {
		let is_custom = item.get("type").and_then(Value::as_str) == Some("custom_tool_call");
		let next_index = self.tools.len() as u32;
		let (index, _) = *self.tools.entry(output).or_insert((next_index, is_custom));
		let call_id = tool_call_id(item).unwrap_or_default();
		let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
		let initial_payload = item
			.get(if is_custom { "input" } else { "arguments" })
			.and_then(Value::as_str)
			.unwrap_or_default();

		self
			.tool_calls
			.start(index as usize, call_id, name, &Value::Null);
		if !initial_payload.is_empty() {
			self.tool_argument_deltas.insert(output);
			self
				.tool_calls
				.append_arguments(index as usize, initial_payload);
		}

		let id_value = tool_call_id(item)
			.map(|id| Value::String(id.to_string()))
			.unwrap_or(Value::Null);
		let name_value = item.get("name").cloned().unwrap_or(Value::Null);
		let opening = if is_custom {
			json!({
				"index": index,
				"id": id_value,
				"type": "custom",
				"custom": {"name": name_value, "input": initial_payload},
			})
		} else {
			json!({
				"index": index,
				"id": id_value,
				"type": "function",
				"function": {"name": name_value, "arguments": initial_payload},
			})
		};
		json!({"tool_calls": [opening]})
	}

	fn note_text_emitted(&mut self, key: (u32, u32), text: &str) {
		self
			.part_text_offsets
			.entry(key)
			.or_insert(self.emitted_text_chars);
		self.emitted_text_chars += text.chars().count();
	}

	fn record_text_part(&mut self, output: u32, content_idx: u32, text: &str) -> Option<Value> {
		let key = (output, content_idx);
		if text.is_empty() || !self.emitted_text.insert(key) {
			return None;
		}
		self.note_text_emitted(key, text);
		if let Some(recorded) = self.completion.as_mut() {
			recorded.push_str(text);
		}
		Some(json!({"content": text}))
	}

	fn record_refusal_part(&mut self, output: u32, content_idx: u32, refusal: &str) -> Option<Value> {
		if refusal.is_empty() || !self.emitted_refusals.insert((output, content_idx)) {
			return None;
		}
		Some(json!({"refusal": refusal}))
	}

	fn record_part_annotations(
		&mut self,
		output: u32,
		content_idx: u32,
		part: &Value,
	) -> Option<Value> {
		let key = (output, content_idx);
		if self.emitted_annotations.contains(&key) {
			return None;
		}
		let offset = self
			.part_text_offsets
			.get(&key)
			.copied()
			.unwrap_or(self.emitted_text_chars);
		let annotations = translate_annotations(part, offset);
		if annotations.is_empty() {
			return None;
		}
		self.emitted_annotations.insert(key);
		Some(json!({"annotations": annotations}))
	}

	fn reconcile_output_item(&mut self, out_idx: u32, item: &Value) -> Vec<Value> {
		match item.get("type").and_then(Value::as_str) {
			Some("function_call" | "custom_tool_call") => {
				if !self.tools.contains_key(&out_idx) {
					return vec![self.open_tool_call(out_idx, item)];
				}
				if self.tool_argument_deltas.contains(&out_idx) {
					return Vec::new();
				}
				let (index, is_custom) = self.tools[&out_idx];
				let payload = item
					.get(if is_custom { "input" } else { "arguments" })
					.and_then(Value::as_str)
					.unwrap_or_default();
				if payload.is_empty() {
					return Vec::new();
				}
				self.tool_argument_deltas.insert(out_idx);
				self.tool_calls.append_arguments(index as usize, payload);
				let delta = if is_custom {
					json!({"tool_calls": [{"index": index, "custom": {"input": payload}}]})
				} else {
					json!({"tool_calls": [{"index": index, "function": {"arguments": payload}}]})
				};
				vec![delta]
			},
			Some("message") => {
				let mut deltas = Vec::new();
				for (idx, part) in item
					.get("content")
					.and_then(Value::as_array)
					.into_iter()
					.flatten()
					.enumerate()
				{
					let part_idx = idx as u32;
					match part.get("type").and_then(Value::as_str) {
						Some("output_text") => {
							if let Some(text) = part.get("text").and_then(Value::as_str)
								&& let Some(delta) = self.record_text_part(out_idx, part_idx, text)
							{
								deltas.push(delta);
							}
							if let Some(delta) = self.record_part_annotations(out_idx, part_idx, part) {
								deltas.push(delta);
							}
						},
						Some("refusal") => {
							if let Some(refusal) = part.get("refusal").and_then(Value::as_str)
								&& let Some(delta) = self.record_refusal_part(out_idx, part_idx, refusal)
							{
								deltas.push(delta);
							}
						},
						_ => {},
					}
				}
				deltas
			},
			Some("reasoning") => {
				if !self.emitted_reasoning.insert(out_idx) {
					return Vec::new();
				}
				let parts: Vec<&str> = item
					.get("content")
					.and_then(Value::as_array)
					.into_iter()
					.flatten()
					.filter(|part| part.get("type").and_then(Value::as_str) == Some("reasoning_text"))
					.chain(
						item
							.get("summary")
							.and_then(Value::as_array)
							.into_iter()
							.flatten(),
					)
					.filter_map(|part| part.get("text").and_then(Value::as_str))
					.filter(|text| !text.is_empty())
					.collect();
				if parts.is_empty() {
					return Vec::new();
				}
				let joined = parts.join("\n");
				let text = if self.reasoning_section.is_some() {
					format!("\n{joined}")
				} else {
					joined
				};
				self.reasoning_section = Some(("final", out_idx, 0));
				vec![json!({"reasoning_content": text})]
			},
			_ => Vec::new(),
		}
	}

	fn flush_log(&mut self, finish_reason: Option<Strng>) {
		let completion = self.completion.take();
		let output_messages = self.tool_calls.take_output_messages(finish_reason.clone());
		self.log.update(|record| {
			if let Some(reason) = &finish_reason {
				record.response.set_finish_reason(0, reason.clone());
			}
			if let Some(text) = &completion {
				record.response.completion = Some(vec![text.clone()]);
			}
			if record.response.output_messages.is_none() {
				record.response.output_messages = output_messages.clone();
			}
		});
	}

	fn terminal_error(&mut self, error: Value) -> StreamChunks {
		if self.finished {
			return StreamChunks::new();
		}
		self.finished = true;
		self.termination.store(TERM_ABORT, Ordering::Release);
		self.flush_log(None);
		vec![("", json!({"error": error}))]
	}

	fn unsupported_output_item(&mut self, item: &Value) -> StreamChunks {
		let kind = item
			.get("type")
			.and_then(Value::as_str)
			.unwrap_or("unknown");
		self.terminal_error(json!({
			"message": format!("responses output item '{kind}' is unsupported"),
			"type": "server_error",
		}))
	}

	fn summary_aware_text(&mut self, kind: &str, event: &Value, text: &str) -> String {
		let section = match kind {
			"response.reasoning_text.delta" => (
				"text",
				output_index(event),
				event
					.get("content_index")
					.and_then(Value::as_u64)
					.unwrap_or(0),
			),
			"response.reasoning_summary_text.delta" => (
				"summary",
				output_index(event),
				event
					.get("summary_index")
					.and_then(Value::as_u64)
					.unwrap_or(0),
			),
			_ => return text.to_string(),
		};
		let started_new_section = self.reasoning_section.is_some_and(|last| last != section);
		self.reasoning_section = Some(section);
		if started_new_section {
			format!("\n{text}")
		} else {
			text.to_string()
		}
	}
}

pub fn translate_stream(
	body: Body,
	buffer_limit: usize,
	log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
) -> Body {
	let termination = Arc::new(AtomicU8::new(TERM_CONTINUE));
	let mut state = StreamState::new(log, log_content, termination.clone());
	let transformed =
		parse::sse::json_transform_multi::<Value, Value, _>(body, buffer_limit, move |event| {
			let event = match event {
				SseJsonEvent::Data(Ok(event)) => event,
				// Decoding into Value only fails on malformed JSON, not unknown Responses event types.
				SseJsonEvent::Data(Err(err)) => {
					tracing::warn!("failed to parse responses stream event: {err}");
					return state.terminal_error(json!({
						"message": "upstream sent an unreadable Responses stream event",
						"type": "server_error",
					}));
				},
				SseJsonEvent::Done | SseJsonEvent::Eof | SseJsonEvent::Error => {
					return state.terminal_error(json!({
						"message": "upstream Responses stream ended before completion",
						"type": "server_error",
					}));
				},
			};
			if state.finished {
				return StreamChunks::new();
			}
			if let Some(response) = event.get("response") {
				state.update_response_metadata(response);
			}
			let kind = event
				.get("type")
				.and_then(Value::as_str)
				.unwrap_or_default();
			match kind {
				"response.output_text.delta"
				| "response.refusal.delta"
				| "response.reasoning_summary_text.delta"
				| "response.reasoning_text.delta" => {
					let Some(text) = event.get("delta").and_then(Value::as_str) else {
						return state.terminal_error(json!({
							"message": "upstream Responses stream sent a delta without its text",
							"type": "server_error",
						}));
					};
					let key = (output_index(&event), content_index(&event));
					let field = match kind {
						"response.output_text.delta" => {
							if !text.is_empty() {
								state.emitted_text.insert(key);
								state.note_text_emitted(key, text);
							}
							if let Some(recorded) = state.completion.as_mut() {
								recorded.push_str(text);
							}
							"content"
						},
						"response.refusal.delta" => {
							if !text.is_empty() {
								state.emitted_refusals.insert(key);
							}
							"refusal"
						},
						_ => {
							if !text.is_empty() {
								state.emitted_reasoning.insert(key.0);
							}
							"reasoning_content"
						},
					};
					let delta = json!({ field: state.summary_aware_text(kind, &event, text) });
					state.emit_delta(delta, &event)
				},
				"response.output_text.done" => {
					let Some(text) = event.get("text").and_then(Value::as_str) else {
						return StreamChunks::new();
					};
					let Some(delta) =
						state.record_text_part(output_index(&event), content_index(&event), text)
					else {
						return StreamChunks::new();
					};
					state.emit_delta(delta, &event)
				},
				"response.refusal.done" => {
					let Some(refusal) = event.get("refusal").and_then(Value::as_str) else {
						return StreamChunks::new();
					};
					let Some(delta) =
						state.record_refusal_part(output_index(&event), content_index(&event), refusal)
					else {
						return StreamChunks::new();
					};
					state.emit_delta(delta, &event)
				},
				"response.content_part.done" => {
					let out_idx = output_index(&event);
					let part_idx = content_index(&event);
					let part = &event["part"];
					let mut deltas = Vec::new();
					match part.get("type").and_then(Value::as_str) {
						Some("refusal") => {
							if let Some(delta) = part
								.get("refusal")
								.and_then(Value::as_str)
								.and_then(|text| state.record_refusal_part(out_idx, part_idx, text))
							{
								deltas.push(delta);
							}
						},
						Some("output_text") => {
							if let Some(delta) = part
								.get("text")
								.and_then(Value::as_str)
								.and_then(|text| state.record_text_part(out_idx, part_idx, text))
							{
								deltas.push(delta);
							}
							if let Some(delta) = state.record_part_annotations(out_idx, part_idx, part) {
								deltas.push(delta);
							}
						},
						_ => {},
					}
					state.emit_deltas(deltas, &event)
				},
				"response.output_item.added" => {
					let item = &event["item"];
					if !is_supported_output_item(item) {
						return state.unsupported_output_item(item);
					}
					if matches!(
						item.get("type").and_then(Value::as_str),
						Some("function_call" | "custom_tool_call")
					) {
						let delta = state.open_tool_call(output_index(&event), item);
						return state.emit_delta(delta, &event);
					}
					StreamChunks::new()
				},
				"response.output_item.done" => {
					let item = &event["item"];
					if !is_supported_output_item(item) {
						return state.unsupported_output_item(item);
					}
					let deltas = state.reconcile_output_item(output_index(&event), item);
					state.emit_deltas(deltas, &event)
				},
				"response.function_call_arguments.delta"
				| "response.function_call_arguments.done"
				| "response.custom_tool_call_input.delta"
				| "response.custom_tool_call_input.done" => {
					let output = output_index(&event);
					let custom = kind.starts_with("response.custom_tool_call_input");
					let is_done = kind.ends_with(".done");
					let field = if is_done {
						if state.tool_argument_deltas.contains(&output) {
							return StreamChunks::new();
						}
						if custom { "input" } else { "arguments" }
					} else {
						"delta"
					};
					let Some(arguments) = event.get(field).and_then(Value::as_str) else {
						return state.terminal_error(json!({
							"message": "upstream Responses stream sent tool call arguments without their text",
							"type": "server_error",
						}));
					};
					let Some((index, _)) = state.tools.get(&output).copied() else {
						return state.terminal_error(json!({
							"message": "upstream Responses stream sent tool call arguments before the tool call",
							"type": "server_error",
						}));
					};
					if is_done && arguments.is_empty() {
						return StreamChunks::new();
					}
					if !arguments.is_empty() {
						state.tool_argument_deltas.insert(output);
					}
					state.tool_calls.append_arguments(index as usize, arguments);
					let delta = if custom {
						json!({"tool_calls": [{"index": index, "custom": {"input": arguments}}]})
					} else {
						json!({"tool_calls": [{"index": index, "function": {"arguments": arguments}}]})
					};
					state.emit_delta(delta, &event)
				},
				"response.output_text.annotation.added" => {
					let key = (output_index(&event), content_index(&event));
					let offset = state
						.part_text_offsets
						.get(&key)
						.copied()
						.unwrap_or(state.emitted_text_chars);
					let Some(annotation) = translate_annotation(&event["annotation"], offset) else {
						return StreamChunks::new();
					};
					state.emitted_annotations.insert(key);
					state.emit_delta(json!({"annotations": [annotation]}), &event)
				},
				"response.failed" | "error" => state.terminal_error(stream_error_payload(&event)),
				"response.completed" | "response.incomplete" => {
					let response = event.get("response").unwrap_or(&event);
					if response.get("error").is_some_and(|e| !e.is_null()) {
						return state.terminal_error(stream_error_payload(&event));
					}
					let output = response
						.get("output")
						.and_then(Value::as_array)
						.cloned()
						.unwrap_or_default();
					if let Some(item) = output.iter().find(|item| !is_supported_output_item(item)) {
						return state.unsupported_output_item(item);
					}
					let mut pending_deltas = Vec::new();
					for (idx, item) in output.iter().enumerate() {
						pending_deltas.extend(state.reconcile_output_item(idx as u32, item));
					}
					let mut chunks = state.emit_deltas(pending_deltas, &event);
					if state.finished {
						return chunks;
					}
					let finish = if kind == "response.incomplete" {
						incomplete_finish_reason(response)
					} else if state.tools.is_empty() {
						"stop"
					} else {
						"tool_calls"
					};
					let usage = translate_usage(response.get("usage"));
					state.finished = true;
					state.termination.store(TERM_COMPLETE, Ordering::Release);
					state.flush_log(Some(strng::new(finish)));
					let delta = state.choice_delta(json!({}));
					let mut finish_chunk = state.stream_chunk(delta, Some(finish), Value::Null);
					if let Some(moderation) = response.get("moderation").filter(|v| !v.is_null()) {
						finish_chunk["moderation"] = moderation.clone();
					}
					chunks.push(("", with_obfuscation(finish_chunk, &event)));
					if !usage.is_null() {
						chunks.push(("", with_obfuscation(state.usage_chunk(usage), &event)));
					}
					chunks
				},
				_ => StreamChunks::new(),
			}
		});
	parse::sse::finish_sse_stream(transformed, move || {
		match termination.load(Ordering::Acquire) {
			TERM_COMPLETE => SseTermination::Complete,
			TERM_ABORT => SseTermination::Abort,
			_ => SseTermination::Continue,
		}
	})
}

fn output_index(event: &Value) -> u32 {
	event
		.get("output_index")
		.and_then(Value::as_u64)
		.unwrap_or(0) as u32
}

fn content_index(event: &Value) -> u32 {
	event
		.get("content_index")
		.and_then(Value::as_u64)
		.unwrap_or(0) as u32
}

fn with_obfuscation(mut chunk: Value, event: &Value) -> Value {
	if let Some(obfuscation) = event.get("obfuscation").filter(|value| !value.is_null())
		&& let Some(object) = chunk.as_object_mut()
	{
		object.insert("obfuscation".into(), obfuscation.clone());
	}
	chunk
}

fn stream_error_payload(event: &Value) -> Value {
	for pointer in ["/response/error", "/error"] {
		if let Some(error) = event.pointer(pointer).filter(|error| !error.is_null()) {
			let mut payload = error.clone();
			if let Some(object) = payload.as_object_mut() {
				object
					.entry("type")
					.or_insert_with(|| Value::String("server_error".into()));
			}
			return payload;
		}
	}
	let mut error = event.as_object().cloned().unwrap_or_default();
	error.remove("type");
	error.remove("response");
	error.remove("sequence_number");
	error
		.entry("message")
		.or_insert_with(|| Value::String("Responses request failed".into()));
	error
		.entry("type")
		.or_insert_with(|| Value::String("server_error".into()));
	Value::Object(error)
}

fn update_stream_log(log: &StreamingUsageGuard, response: &Value) {
	log.update(|record| {
		if let Some(id) = response
			.get("id")
			.and_then(Value::as_str)
			.filter(|id| !id.is_empty())
		{
			record.response.response_id = Some(strng::new(id));
		}
		if let Some(model) = response
			.get("model")
			.and_then(Value::as_str)
			.filter(|model| !model.is_empty())
		{
			record.response.provider_model = Some(strng::new(model));
		}
		if let Some(tier) = response
			.get("service_tier")
			.and_then(Value::as_str)
			.filter(|tier| !tier.is_empty())
		{
			record.response.service_tier = Some(strng::new(tier));
		}
		let Some(usage) = response.get("usage").filter(|usage| !usage.is_null()) else {
			return;
		};
		let input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
		let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
		record.response.input_tokens = input_tokens;
		record.response.output_tokens = output_tokens;
		record.response.total_tokens = usage
			.get("total_tokens")
			.and_then(Value::as_u64)
			.or_else(|| input_tokens.zip(output_tokens).map(|(i, o)| i + o));
		record.response.cached_input_tokens = usage
			.pointer("/input_tokens_details/cached_tokens")
			.and_then(Value::as_u64);
		record.response.cache_creation_input_tokens = usage
			.pointer("/input_tokens_details/cache_write_tokens")
			.and_then(Value::as_u64);
		record.response.cache_creation_12h_input_tokens = usage
			.pointer("/input_tokens_details/cache_write_tokens_details/ttl_12h_tokens")
			.and_then(Value::as_u64);
		record.response.reasoning_tokens = usage
			.pointer("/output_tokens_details/reasoning_tokens")
			.and_then(Value::as_u64);
	});
}
