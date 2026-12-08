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
	use serde::Deserialize;
	use serde_json::{Value, json};

	use super::*;
	use crate::conversion::completions::parse_data_url;

	fn canonical_mime(mime: &str) -> &str {
		match mime {
			"image/jpg" => "image/jpeg",
			other => other,
		}
	}

	fn mime_from_ext_token(ext: &str) -> Option<&'static str> {
		Some(match ext.to_ascii_lowercase().as_str() {
			"png" => "image/png",
			"jpg" | "jpeg" => "image/jpeg",
			"webp" => "image/webp",
			"gif" => "image/gif",
			"heic" => "image/heic",
			"heif" => "image/heif",
			"pdf" => "application/pdf",
			"mp3" => "audio/mpeg",
			"wav" => "audio/wav",
			"mp4" => "video/mp4",
			"mov" => "video/quicktime",
			"webm" => "video/webm",
			"txt" => "text/plain",
			_ => return None,
		})
	}

	fn mime_from_extension(uri: &str) -> Option<&'static str> {
		let (_, ext) = uri.rsplit('/').next()?.rsplit_once('.')?;
		mime_from_ext_token(ext)
	}

	fn explicit_mime_hint(image_url: Option<&Value>) -> Option<String> {
		let obj = image_url?;
		let hint = ["format", "mime_type", "content_type"]
			.into_iter()
			.find_map(|k| obj.get(k).and_then(Value::as_str).filter(|h| !h.is_empty()))?;
		if hint.contains('/') {
			Some(hint.to_string())
		} else {
			mime_from_ext_token(hint).map(str::to_string)
		}
	}
	#[cfg(test)]
	pub fn translate(req: &types::completions::Request) -> Result<Vec<u8>, AIError> {
		translate_for_backend(req, true)
	}

	pub fn translate_for_backend(
		req: &types::completions::Request,
		supports_exclude_domains: bool,
	) -> Result<Vec<u8>, AIError> {
		let out = build_request_for_backend(req, supports_exclude_domains)?;
		serde_json::to_vec(&out).map_err(AIError::RequestMarshal)
	}

	fn build_request_for_backend(
		req: &types::completions::Request,
		supports_exclude_domains: bool,
	) -> Result<vg::GenerateContentRequest, AIError> {
		let model = req
			.model
			.as_deref()
			.ok_or_else(|| AIError::MissingField("model not specified".into()))?;

		let (system_text, contents) = messages_to_contents(&req.messages)?;

		// Invariant: empty contents to Vertex returns "contents is required".
		let contents = if contents.is_empty() {
			vec![vg::Content {
				role: Some("user".to_string()),
				parts: vec![text_part(" ")],
				rest: Value::Null,
			}]
		} else {
			contents
		};

		let system_instruction = (!system_text.is_empty()).then(|| vg::Content {
			role: None,
			parts: vec![text_part(&system_text.join("\n"))],
			rest: Value::Null,
		});

		let tools = build_tools(req, supports_exclude_domains)?;
		let has_web_search = tools.iter().any(|t| t.rest.get("googleSearch").is_some());
		let has_function_declarations = tools.iter().any(|t| !t.function_declarations.is_empty());
		let web_search_disabled = req
			.rest
			.get("web_search_options")
			.is_some_and(|v| !v.is_null())
			&& !has_web_search;
		let tool_config = if (has_web_search || web_search_disabled) && !has_function_declarations {
			if has_web_search
				&& req
					.tool_choice
					.as_ref()
					.is_some_and(|tc| tc.as_str() != Some("auto"))
			{
				tracing::warn!(
					"omitting toolConfig for search-only Gemini request without functionDeclarations"
				);
			}
			None
		} else {
			build_tool_config(req)
		};
		let generation_config = build_generation_config(req, model);

		let cached_content = req
			.rest
			.get("cachedContent")
			.or_else(|| req.rest.get("cached_content"))
			.and_then(Value::as_str)
			.map(str::to_string);

		let safety_settings = match req
			.rest
			.get("safetySettings")
			.or_else(|| req.rest.get("safety_settings"))
		{
			Some(v) => Vec::<vg::SafetySetting>::deserialize(v).unwrap_or_else(|e| {
				tracing::warn!(error = %e, "ignoring malformed safetySettings");
				Vec::new()
			}),
			None => Vec::new(),
		};

		let labels = req.rest.get("labels").and_then(|v| v.as_object().cloned());

		let (system_instruction, tools, tool_config) = if cached_content.is_some() {
			if req
				.rest
				.get("web_search_options")
				.is_some_and(|v| !v.is_null())
			{
				return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
					"Gemini does not support web_search_options alongside cachedContent"
				)));
			}
			let dropped: Vec<&str> = [
				("systemInstruction", system_instruction.is_some()),
				("tools", !tools.is_empty()),
				("toolConfig", tool_config.is_some()),
			]
			.into_iter()
			.filter_map(|(name, present)| present.then_some(name))
			.collect();
			if !dropped.is_empty() {
				tracing::warn!(
					dropped = ?dropped,
					"cachedContent is set; dropped cache-incompatible fields"
				);
			}
			(None, Vec::new(), None)
		} else {
			(system_instruction, tools, tool_config)
		};

		Ok(vg::GenerateContentRequest {
			contents,
			system_instruction,
			tools,
			tool_config,
			generation_config,
			safety_settings,
			cached_content,
			labels,
			rest: Default::default(),
		})
	}

	fn messages_to_contents(
		messages: &[types::completions::RequestMessage],
	) -> Result<(Vec<String>, Vec<vg::Content>), AIError> {
		use types::completions::Content;

		// base tool_call id -> (function name, position in the assistant's tool_calls). The index
		// lets the post-loop pass restore call order on the functionResponse parts.
		let mut call_meta: std::collections::HashMap<String, (String, usize)> = Default::default();
		let mut system_text: Vec<String> = Vec::new();
		let mut contents: Vec<vg::Content> = Vec::new();
		for m in messages {
			match m.role.as_str() {
				"system" | "developer" => {
					system_text.extend(content_text(&m.content).filter(|t| !t.is_empty()));
				},
				"user" => push_content(&mut contents, "user", user_parts(&m.content)?),
				"assistant" => {
					if let Some(calls) = &m.tool_calls {
						for (idx, c) in calls.iter().enumerate() {
							if let (Some(id), Some(name)) = (
								c.get("id").and_then(Value::as_str),
								c.get("function")
									.and_then(|f| f.get("name"))
									.and_then(Value::as_str),
							) {
								call_meta.insert(
									split_tool_call_id(id).0.to_string(),
									(name.to_string(), idx),
								);
							}
						}
					}
					let mut parts: Vec<_> = match &m.content {
						Some(Content::Text(t)) if !t.is_empty() => vec![text_part(t)],
						Some(Content::Array(arr)) => arr
							.iter()
							.filter(|p| p.r#type == "text")
							.filter_map(|p| p.text.as_deref().map(text_part))
							.collect(),
						_ => vec![],
					};
					parts.extend(m.tool_calls.iter().flatten().map(function_call_part));
					push_content(&mut contents, "model", parts);
				},
				"tool" | "function" => {
					let base_id = m
						.tool_call_id
						.as_deref()
						.map(|id| split_tool_call_id(id).0.to_string());
					let name = base_id
						.as_deref()
						.and_then(|id| call_meta.get(id))
						.map(|(name, _)| name.clone())
						.or_else(|| m.name.clone())
						.unwrap_or_default();

					let response = content_text(&m.content)
						.map(|t| json!({ "content": t }))
						.unwrap_or_else(|| json!({}));
					// Carry the base id as a transient correlation key, the post-loop pass orders the
					// responses to match the call order, then strips it.
					let part = vg::Part::FunctionResponse(vg::FunctionResponsePart {
						function_response: vg::FunctionResponse {
							name,
							id: base_id,
							response,
							rest: Value::Null,
						},
						rest: Value::Null,
					});
					push_content(&mut contents, "user", vec![part]);
				},
				_ => {},
			}
		}

		// Vertex rejects `id` and correlates functionResponse to functionCall positionally, so each
		// response group must follow the assistant's tool_calls order even when a client returns the
		// `tool` messages out of order. Reorder the functionResponse parts, then drop the now-unused
		// correlation id.
		for content in &mut contents {
			let mut ordered: Vec<vg::Part> = content
				.parts
				.iter()
				.filter(|p| matches!(p, vg::Part::FunctionResponse(_)))
				.cloned()
				.collect();
			if ordered.is_empty() {
				continue;
			}
			ordered.sort_by_key(|p| match p {
				vg::Part::FunctionResponse(fr) => fr
					.function_response
					.id
					.as_deref()
					.and_then(|id| call_meta.get(id))
					.map(|(_, idx)| *idx)
					.unwrap_or(usize::MAX),
				_ => usize::MAX,
			});
			for p in &mut ordered {
				if let vg::Part::FunctionResponse(fr) = p {
					fr.function_response.id = None;
				}
			}
			let mut ordered = ordered.into_iter();
			for p in &mut content.parts {
				if matches!(p, vg::Part::FunctionResponse(_)) {
					*p = ordered
						.next()
						.expect("one reordered response per functionResponse slot");
				}
			}
		}
		Ok((system_text, contents))
	}

	fn content_text(content: &Option<types::completions::Content>) -> Option<String> {
		use types::completions::Content;
		match content {
			Some(Content::Text(t)) => Some(t.clone()),
			Some(Content::Array(parts)) => Some(
				parts
					.iter()
					.filter(|p| p.r#type == "text")
					.filter_map(|p| p.text.as_deref())
					.collect::<String>(),
			),
			None => None,
		}
	}

	fn user_parts(content: &Option<types::completions::Content>) -> Result<Vec<vg::Part>, AIError> {
		use types::completions::Content;
		let mut parts = Vec::new();
		match content {
			// Preserve an explicit empty string as {text: ""} (distinct from the synthetic
			// " " filler, which only fires when a user turn has no text part at all).
			Some(Content::Text(t)) => parts.push(text_part(t)),
			Some(Content::Array(arr)) => {
				for p in arr {
					match p.r#type.as_str() {
						"text" => {
							if let Some(t) = &p.text {
								parts.push(text_part(t));
							}
						},
						"image_url" => {
							parts.push(image_part(p.rest.get("image_url"))?);
						},
						"file" => {
							parts.push(file_part(p.rest.get("file"))?);
						},
						_ => {},
					}
				}
			},
			_ => {},
		}
		Ok(parts)
	}

	fn inline_data_part(mime: &str, data: &str) -> vg::Part {
		vg::Part::InlineData(vg::InlineDataPart {
			inline_data: vg::Blob {
				mime_type: canonical_mime(mime).to_string(),
				data: data.to_string(),
				rest: Value::Null,
			},
			rest: Value::Null,
		})
	}

	fn file_data_part(mime: &str, uri: &str) -> vg::Part {
		vg::Part::FileData(vg::FileDataPart {
			file_data: vg::FileData {
				mime_type: Some(canonical_mime(mime).to_string()),
				file_uri: uri.to_string(),
				rest: Value::Null,
			},
			rest: Value::Null,
		})
	}

	fn image_part(image_url: Option<&Value>) -> Result<vg::Part, AIError> {
		let url = image_url
			.and_then(|u| u.get("url"))
			.and_then(Value::as_str)
			.unwrap_or_default();

		if let Some((mime, data)) = parse_data_url(url) {
			return Ok(inline_data_part(mime, data));
		}

		if url.starts_with("gs://") {
			// Vertex's fileData requires a mimeType for gs:// objects and won't infer one
			let Some(mime) =
				explicit_mime_hint(image_url).or_else(|| mime_from_extension(url).map(str::to_string))
			else {
				return Err(AIError::UnsupportedConversion(strng::new(format!(
					"gs:// image_url ({url}) has no recognised extension or MIME hint; pass image_url.format (or mime_type/content_type), or use an object with a known extension"
				))));
			};
			return Ok(file_data_part(&mime, url));
		}

		// http(s) and anything else are not fetchable by Vertex.
		Err(AIError::UnsupportedConversion(strng::new(format!(
			"native Gemini path rejects http(s) image_url ({url}); upload to gs:// or send inline data:"
		))))
	}

	/// Convert an OpenAI `file` content part into a Gemini part.
	///
	/// Inline `data:` payloads and raw base64 become `inlineData`; `gs://` and http(s) URIs in
	/// `file_data` or `file_id` become `fileData`, which Vertex fetches itself.
	fn file_part(file: Option<&Value>) -> Result<vg::Part, AIError> {
		let field = |k: &str| {
			file
				.and_then(|f| f.get(k))
				.and_then(Value::as_str)
				.unwrap_or_default()
		};
		let file_data = field("file_data");
		let file_id = field("file_id");
		let hinted_mime = || {
			explicit_mime_hint(file)
				.or_else(|| mime_from_extension(field("filename")).map(str::to_string))
		};

		if let Some((mime, data)) = parse_data_url(file_data) {
			if !mime.is_empty() {
				return Ok(inline_data_part(mime, data));
			}
			// RFC 2397 allows an absent media type; Vertex rejects an empty mimeType.
			let Some(mime) = hinted_mime() else {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"data: file_data has no media type; pass file.filename with a known extension (or mime_type/content_type)"
				)));
			};
			return Ok(inline_data_part(&mime, data));
		}

		if let Some(uri) = [file_data, file_id]
			.into_iter()
			.find(|u| u.starts_with("gs://") || u.starts_with("https://") || u.starts_with("http://"))
		{
			// Drop the query and fragment from http(s) URIs: signed URLs put the extension before
			// the query, and the query holds the signature, which must not appear in errors.
			// gs:// object names may contain '?' and '#' literally.
			let path = if uri.starts_with("gs://") {
				uri
			} else {
				uri.split(['?', '#']).next().unwrap_or(uri)
			};
			let Some(mime) = hinted_mime().or_else(|| mime_from_extension(path).map(str::to_string))
			else {
				return Err(AIError::UnsupportedConversion(strng::new(format!(
					"file ({path}) has no recognised extension or MIME hint; pass file.filename (or mime_type/content_type), or use a URI with a known extension"
				))));
			};
			return Ok(file_data_part(&mime, uri));
		}

		// Raw base64 without a data URL wrapper, as bedrock.rs also accepts; mime from filename.
		// A malformed `data:` value must not reach here, or its header becomes payload.
		if !file_data.is_empty() && !file_data.contains("://") && !file_data.starts_with("data:") {
			let Some(mime) = hinted_mime() else {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"raw base64 file_data has no MIME source; pass file.filename with a known extension (or mime_type/content_type), or wrap it in a data: URI"
				)));
			};
			return Ok(inline_data_part(&mime, file_data));
		}

		if !file_id.is_empty() {
			return Err(AIError::UnsupportedConversion(strng::new(format!(
				"native Gemini path cannot resolve OpenAI file_id ({file_id}); Vertex has no OpenAI Files store. Send file.file_data as an inline data: URI, or put a gs:// or http(s) URI in file.file_data or file.file_id"
			))));
		}

		Err(AIError::UnsupportedConversion(strng::new(
			"file content part carries no payload; send inline bytes in file.file_data, or a gs:// or http(s) URI in file.file_data or file.file_id",
		)))
	}

	fn text_part(text: &str) -> vg::Part {
		vg::Part::Text(vg::TextPart {
			text: text.to_string(),
			thought: None,
			thought_signature: None,
			rest: Value::Null,
		})
	}

	fn is_text_part(p: &vg::Part) -> bool {
		matches!(p, vg::Part::Text(_))
	}

	fn function_call_part(call: &Value) -> vg::Part {
		let func = call.get("function");
		let name = func
			.and_then(|f| f.get("name"))
			.and_then(Value::as_str)
			.unwrap_or_default()
			.to_string();
		let args = func
			.and_then(|f| f.get("arguments"))
			.and_then(Value::as_str)
			.and_then(|s| serde_json::from_str::<Value>(s).ok())
			.unwrap_or_else(|| json!({}));
		// Vertex rejects `id` on functionCall parts; recover any embedded thoughtSignature and drop the id
		let thought_signature = call
			.get("id")
			.and_then(Value::as_str)
			.and_then(|raw| split_tool_call_id(raw).1)
			.map(str::to_string);
		vg::Part::FunctionCall(vg::FunctionCallPart {
			function_call: vg::FunctionCall {
				name,
				id: None,
				args,
				rest: Value::Null,
			},
			thought: None,
			thought_signature,
			rest: Value::Null,
		})
	}

	/// Append `parts` as a content entry of `role`, merging compatible parts into the
	/// previous entry when the role matches (Gemini requires user/model alternation).
	///
	/// Function responses must remain in their own user entry: Gemini 3 rejects a
	/// functionResponse with sibling parts. Other user entries retain a text filler when
	/// necessary (for example, image-only turns).
	fn push_content(contents: &mut Vec<vg::Content>, role: &str, mut parts: Vec<vg::Part>) {
		if parts.is_empty() {
			return;
		}
		let has_function_response = parts
			.iter()
			.any(|p| matches!(p, vg::Part::FunctionResponse(_)));
		if let Some(last) = contents.last_mut()
			&& last.role.as_deref() == Some(role)
			&& last
				.parts
				.iter()
				.any(|p| matches!(p, vg::Part::FunctionResponse(_)))
				== has_function_response
		{
			if role == "user"
				&& !has_function_response
				&& !last.parts.iter().any(is_text_part)
				&& !parts.iter().any(is_text_part)
			{
				parts.push(text_part(" "));
			}
			last.parts.extend(parts);
			return;
		}
		if role == "user" && !has_function_response && !parts.iter().any(is_text_part) {
			parts.push(text_part(" "));
		}
		contents.push(vg::Content {
			role: Some(role.to_string()),
			parts,
			rest: Value::Null,
		});
	}

	fn build_tools(
		req: &types::completions::Request,
		supports_exclude_domains: bool,
	) -> Result<Vec<vg::Tool>, AIError> {
		let mut out = Vec::new();
		if let Some(tools) = &req.tools {
			let decls: Vec<vg::FunctionDeclaration> = tools
				.iter()
				.filter_map(|t| t.get("function"))
				.map(|f| vg::FunctionDeclaration {
					name: f
						.get("name")
						.and_then(Value::as_str)
						.unwrap_or_default()
						.to_string(),
					description: f
						.get("description")
						.and_then(Value::as_str)
						.map(str::to_string),
					parameters_json_schema: f
						.get("parameters")
						.filter(|v| !v.is_null())
						.map(normalize_gemini_schema),
					rest: Default::default(),
				})
				.collect();
			if !decls.is_empty() {
				out.push(vg::Tool {
					function_declarations: decls,
					rest: Default::default(),
				});
			}
		}
		if let Some(ws_tool) = build_web_search_tool(req, supports_exclude_domains)? {
			if !out.is_empty() {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"web_search_options cannot be combined with function tools on Gemini generateContent"
				)));
			}
			out.push(ws_tool);
		}
		Ok(out)
	}

	fn build_web_search_tool(
		req: &types::completions::Request,
		supports_exclude_domains: bool,
	) -> Result<Option<vg::Tool>, AIError> {
		let Some(raw) = req.rest.get("web_search_options").filter(|v| !v.is_null()) else {
			return Ok(None);
		};
		// When the caller explicitly disabled tools with tool_choice: "none", omit googleSearch
		// so Gemini does not execute a hosted search.
		if req.tool_choice.as_ref().and_then(Value::as_str) == Some("none") {
			return Ok(None);
		}
		let opts: types::completions::typed::WebSearchOptions = serde_json::from_value(raw.clone())
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Completions, err))?;

		if opts.search_context_size.is_some() {
			tracing::warn!(
				"web_search_options.search_context_size is not supported by Gemini grounding; ignoring"
			);
		}
		if opts.user_location.is_some() {
			tracing::warn!(
				"web_search_options.user_location is not supported by Gemini grounding; ignoring"
			);
		}
		if opts.max_uses.is_some() {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"web_search_options.max_uses is not supported by Gemini grounding"
			)));
		}
		if opts
			.allowed_domains
			.as_deref()
			.is_some_and(|d| !d.is_empty())
		{
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"web_search_options.allowed_domains is not supported by Gemini grounding"
			)));
		}

		let google_search = match opts.blocked_domains {
			Some(domains) if !domains.is_empty() => {
				if !supports_exclude_domains {
					return Err(AIError::UnsupportedConversion(strng::literal!(
						"web_search_options.blocked_domains is not supported by the Gemini Developer API"
					)));
				}
				json!({ "excludeDomains": domains })
			},
			_ => json!({}),
		};
		Ok(Some(vg::Tool {
			function_declarations: Vec::new(),
			rest: json!({ "googleSearch": google_search }),
		}))
	}

	fn build_tool_config(req: &types::completions::Request) -> Option<vg::ToolConfig> {
		let tc = req.tool_choice.as_ref()?;
		let cfg = match tc {
			Value::String(s) => match s.as_str() {
				"none" => vg::FunctionCallingConfig {
					mode: Some("NONE".into()),
					..Default::default()
				},
				"required" => vg::FunctionCallingConfig {
					mode: Some("ANY".into()),
					..Default::default()
				},
				_ => vg::FunctionCallingConfig {
					mode: Some("AUTO".into()),
					..Default::default()
				},
			},
			Value::Object(_) => {
				let name = tc
					.get("function")
					.and_then(|f| f.get("name"))
					.and_then(Value::as_str);
				vg::FunctionCallingConfig {
					mode: Some("ANY".into()),
					allowed_function_names: name.map(|n| vec![n.to_string()]).unwrap_or_default(),
					rest: Default::default(),
				}
			},
			_ => return None,
		};
		Some(vg::ToolConfig {
			function_calling_config: Some(cfg),
			rest: Default::default(),
		})
	}

	fn build_generation_config(
		req: &types::completions::Request,
		model: &str,
	) -> Option<vg::GenerationConfig> {
		let stop_sequences = match &req.stop {
			Some(Value::String(s)) => vec![s.clone()],
			Some(Value::Array(a)) => a
				.iter()
				.filter_map(Value::as_str)
				.map(str::to_string)
				.collect(),
			_ => Vec::new(),
		};

		let (response_mime_type, response_json_schema) = response_format(req);
		let thinking_config = thinking_config(req, model);

		let cfg = vg::GenerationConfig {
			temperature: req.temperature,
			top_p: req.top_p,
			top_k: req
				.rest
				.get("top_k")
				.and_then(Value::as_u64)
				.map(|v| v as u32),
			frequency_penalty: req.frequency_penalty,
			presence_penalty: req.presence_penalty,
			max_output_tokens: req.max_completion_tokens.or(req.max_tokens),
			stop_sequences,
			candidate_count: req.rest.get("n").and_then(Value::as_u64).map(|v| v as u32),
			seed: req.seed,
			response_mime_type,
			response_schema: None,
			response_json_schema,
			thinking_config,
			rest: Default::default(),
		};

		if cfg == vg::GenerationConfig::default() {
			None
		} else {
			Some(cfg)
		}
	}

	fn response_format(req: &types::completions::Request) -> (Option<String>, Option<Value>) {
		let Some(rf) = req.rest.get("response_format") else {
			return (None, None);
		};
		match rf.get("type").and_then(Value::as_str) {
			Some("json_object") => (Some("application/json".into()), None),
			Some("json_schema") => {
				// Unwrap OpenAI's {schema, strict, name, description}. `responseJsonSchema` accepts
				// raw JSON Schema ($defs/$ref/anyOf/additionalProperties) on both the Gemini API and
				// Vertex AI, so the schema passes through unchanged — no normalization needed.
				let schema = rf
					.get("json_schema")
					.and_then(|js| js.get("schema"))
					.cloned();
				(Some("application/json".into()), schema)
			},
			_ => (None, None),
		}
	}

	/// Rewrite the JSON Schema keywords that `parametersJsonSchema` accepts but does not enforce:
	/// `allOf` is flattened into its parent and `const` becomes a single-value `enum`.
	fn normalize_gemini_schema(schema: &Value) -> Value {
		let mut defs = serde_json::Map::new();
		for key in ["$defs", "definitions"] {
			if let Some(Value::Object(d)) = schema.get(key) {
				defs.extend(d.clone());
			}
		}
		let mut out = schema.clone();
		normalize_schema_node(&mut out, &defs, &mut Vec::new());
		for key in ["$defs", "definitions"] {
			if let Some(Value::Object(children)) = out.get_mut(key) {
				for (name, v) in children.iter_mut() {
					normalize_schema_node(v, &defs, &mut vec![name.clone()]);
				}
			}
		}
		out
	}

	/// `chain` holds the `$defs` names inlined on the path from the root to `node`.
	fn normalize_schema_node(
		node: &mut Value,
		defs: &serde_json::Map<String, Value>,
		chain: &mut Vec<String>,
	) {
		let Value::Object(map) = node else { return };
		let chain_len = chain.len();

		// `properties` is unioned by name and `required` is unioned; every other key is first-wins,
		// with the parent's own keys ahead of any member's. A `$ref` that collides with the parent's
		// stays in `allOf`. Members' own `allOf`s are appended to the parent's, so loop until none is
		// left.
		let mut unmerged = Vec::new();
		while let Some(Value::Array(members)) = map.remove("allOf") {
			// A lone member keeps its `$ref` unless the parent has one. Otherwise members can only be
			// merged by inlining their targets. A target already inlined into this node is dropped; one
			// inlined further up `chain` is recursive and stays a `$ref`.
			let inline_refs = members.len() > 1 || map.contains_key("$ref");
			for mut m in members {
				while inline_refs
					&& let Some(name) = m
						.get("$ref")
						.and_then(Value::as_str)
						.and_then(|r| {
							r.strip_prefix("#/$defs/")
								.or_else(|| r.strip_prefix("#/definitions/"))
						})
						.map(str::to_string)
					&& let Value::Object(mm) = &mut m
				{
					if chain[chain_len..].contains(&name) {
						mm.remove("$ref");
						break;
					}
					if chain.contains(&name) {
						break;
					}
					let Some(Value::Object(target)) = defs.get(&name) else {
						break;
					};
					mm.remove("$ref");
					for (k, v) in target {
						mm.entry(k.clone()).or_insert_with(|| v.clone());
					}
					chain.push(name);
				}
				let Value::Object(mm) = m else { continue };
				for (k, v) in mm {
					if k == "properties"
						&& let Value::Object(src) = v
					{
						if let Value::Object(dst) = map.entry("properties").or_insert_with(|| json!({})) {
							for (pk, pv) in src {
								dst.entry(pk).or_insert(pv);
							}
						}
					} else if k == "required"
						&& let Value::Array(src) = v
					{
						if let Value::Array(dst) = map.entry("required").or_insert_with(|| json!([])) {
							for item in src {
								if !dst.contains(&item) {
									dst.push(item);
								}
							}
						}
					} else if k == "allOf"
						&& let Value::Array(src) = v
					{
						if let Value::Array(dst) = map.entry("allOf").or_insert_with(|| json!([])) {
							dst.extend(src);
						}
					} else if k == "$ref" && map.get("$ref").is_some_and(|r| r != &v) {
						unmerged.push(json!({ "$ref": v }));
					} else {
						map.entry(k).or_insert(v);
					}
				}
			}
		}
		if !unmerged.is_empty() {
			map.insert("allOf".to_string(), Value::Array(unmerged));
		}

		if let Some(c) = map.remove("const") {
			map.insert("enum".to_string(), Value::Array(vec![c]));
		}

		for key in ["items", "additionalProperties"] {
			if let Some(v) = map.get_mut(key) {
				normalize_schema_node(v, defs, chain);
			}
		}
		if let Some(Value::Object(children)) = map.get_mut("properties") {
			for v in children.values_mut() {
				normalize_schema_node(v, defs, chain);
			}
		}
		for key in ["anyOf", "oneOf", "prefixItems"] {
			if let Some(Value::Array(children)) = map.get_mut(key) {
				for v in children.iter_mut() {
					normalize_schema_node(v, defs, chain);
				}
			}
		}
		chain.truncate(chain_len);
	}

	/// Model families that take a `thinkingLevel` string instead of an integer
	/// `thinkingBudget`, matched as a substring of the target model name. Gemini 2.5
	/// and older still take the budget. Gemini 4 rejects the budget outright ("Use
	/// thinkingLevel instead."); Gemini 3 accepts both but levels are the documented
	/// control.
	const THINKING_LEVEL_FAMILIES: &[&str] = &["gemini-3", "gemini-4", "gemma-4"];

	/// Subset of `THINKING_LEVEL_FAMILIES` that only supports toggling thinking on or
	/// off via the binary `high` / `minimal` levels. Gemma 4 on the Gemini API rejects
	/// `thinkingBudget` ("Thinking budget is not supported for this model.") and has no
	/// `low`/`medium` levels.
	/// See <https://ai.google.dev/gemma/docs/core/gemma_on_gemini_api#thinking>.
	const BINARY_THINKING_LEVEL_FAMILIES: &[&str] = &["gemma-4"];

	/// Subset of `THINKING_LEVEL_FAMILIES` whose lowest supported level is `low`; they
	/// reject `minimal`. Gemini 4 (e.g. gemini-4-argon) supports low/medium/high.
	const NO_MINIMAL_THINKING_LEVEL_FAMILIES: &[&str] = &["gemini-4"];

	fn matches_model_family(model: &str, families: &[&str]) -> bool {
		families.iter().any(|family| model.contains(family))
	}

	fn uses_thinking_levels(model: &str) -> bool {
		matches_model_family(model, THINKING_LEVEL_FAMILIES)
	}

	fn thinking_config(req: &types::completions::Request, model: &str) -> Option<vg::ThinkingConfig> {
		if let Some(tc) = req
			.rest
			.get("thinking_config")
			.or_else(|| req.rest.get("thinkingConfig"))
		{
			return vg::ThinkingConfig::deserialize(tc).ok();
		}

		let effort = req.reasoning_effort.as_ref()?;
		if uses_thinking_levels(model) {
			// Binary-level models clamp the shared scale to `minimal`/`high`. For them
			// `none` sends `minimal` rather than omitting thinkingConfig, because they
			// think by default when the config is absent and `minimal` is the only way
			// to switch thinking off. Models without a `minimal` level clamp it up to
			// `low`; for every other level model `none` omits thinkingConfig.
			let binary = matches_model_family(model, BINARY_THINKING_LEVEL_FAMILIES);
			let no_minimal = matches_model_family(model, NO_MINIMAL_THINKING_LEVEL_FAMILIES);
			let level = match effort {
				types::completions::typed::ReasoningEffort::None => {
					if binary {
						"minimal"
					} else {
						return None;
					}
				},
				types::completions::typed::ReasoningEffort::Minimal => {
					if no_minimal {
						"low"
					} else {
						"minimal"
					}
				},
				types::completions::typed::ReasoningEffort::Low => {
					if binary {
						"minimal"
					} else {
						"low"
					}
				},
				types::completions::typed::ReasoningEffort::Medium => {
					if binary {
						"high"
					} else {
						"medium"
					}
				},
				types::completions::typed::ReasoningEffort::High
				| types::completions::typed::ReasoningEffort::Xhigh
				| types::completions::typed::ReasoningEffort::Max => "high",
			};
			Some(vg::ThinkingConfig {
				thinking_level: Some(level.into()),
				thinking_budget: None,
				include_thoughts: Some(true),
				rest: Default::default(),
			})
		} else {
			// Gemini 2.5 takes the shared conservative budget scale. Some models cap the
			// thinking budget at 32K; check every target model's limit before raising it.
			// `none` omits thinkingConfig instead of sending budget 0.
			let budget = crate::types::thinking_budget_for_reasoning_effort(effort)? as i32;
			Some(vg::ThinkingConfig {
				thinking_level: None,
				thinking_budget: Some(budget),
				include_thoughts: Some(true),
				rest: Default::default(),
			})
		}
	}
}

pub mod to_completions {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_http::Body;
	use serde_json::Value;

	use super::*;
	use crate::conversion::ToolCallSource;
	use crate::types::completions::typed as completions;
	use crate::{StreamingUsageGuard, json, parse};

	type LoggedToolCall = (Option<String>, Option<String>, String);
	type LoggedToolCalls = HashMap<u32, LoggedToolCall>;

	pub fn translate_response(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError> {
		let resp: vg::GenerateContentResponse =
			serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
		let typed = build_response(&resp);
		let inner =
			json::convert::<_, types::completions::Response>(&typed).map_err(AIError::ResponseParsing)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: inner,
			usage: None,
			id: resp.response_id.as_deref().map(strng::new),
			finish_reasons: resp.finish_reasons(),
			tool_calls: ToolCallSource::ClientResponse,
		}))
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

	fn build_response(resp: &vg::GenerateContentResponse) -> completions::Response {
		let model = resp.model_version.clone().unwrap_or_default();
		let id = resp
			.response_id
			.clone()
			.unwrap_or_else(|| format!("vertex-gemini-{}", chrono::Utc::now().timestamp_millis()));
		let created = chrono::Utc::now().timestamp() as u32;

		let choices = if resp.candidates.is_empty() {
			let blocked = resp
				.prompt_feedback
				.as_ref()
				.and_then(|pf| pf.block_reason.as_ref())
				.is_some();
			let finish = if blocked {
				completions::FinishReason::ContentFilter
			} else {
				completions::FinishReason::Stop
			};
			vec![completions::ChatChoice {
				rest: Default::default(),
				index: 0,
				message: completions::ResponseMessage {
					content: Some(String::new()),
					..completions::ResponseMessage::assistant()
				},
				finish_reason: Some(finish),
				logprobs: None,
			}]
		} else {
			resp
				.candidates
				.iter()
				.enumerate()
				.map(|(i, cand)| build_choice(i as u32, cand, &id))
				.collect()
		};

		completions::Response {
			id,
			object: "chat.completion".to_string(),
			created,
			model,
			choices,
			usage: resp.usage_metadata.as_ref().map(build_usage),
			service_tier: resp.usage_metadata.as_ref().and_then(openai_service_tier),
			system_fingerprint: None,
		}
	}

	fn byte_to_char_offset(text: &str, byte_offset: usize) -> usize {
		if byte_offset == 0 {
			return 0;
		}
		if byte_offset >= text.len() {
			return text.chars().count();
		}
		let mut boundary = byte_offset;
		while boundary > 0 && !text.is_char_boundary(boundary) {
			boundary -= 1;
		}
		if boundary != byte_offset {
			tracing::warn!(
				byte_offset,
				boundary,
				"Gemini grounding offset landed mid-codepoint; char index truncated"
			);
		}
		text[..boundary].chars().count()
	}

	/// Resolve `GroundingMetadata` supports against visible text parts indexed by `Segment.partIndex`.
	/// `part_spans[part_idx]` holds `(char_offset_in_concatenated_content, part_text)` for visible
	/// non-thought text parts, or `None` for thought / non-text parts.
	fn extract_grounding_citations(
		supports: &[vg::GroundingSupport],
		chunks: &[vg::GroundingChunk],
		part_spans: &[Option<(usize, &str)>],
	) -> Vec<completions::Annotation> {
		supports
			.iter()
			.flat_map(|support| {
				let Some(segment) = &support.segment else {
					return Vec::new();
				};
				let part_idx = segment.part_index.unwrap_or(0);
				let Some((part_char_offset, part_text)) = part_spans.get(part_idx).and_then(|s| *s) else {
					tracing::debug!(
						part_idx,
						num_parts = part_spans.len(),
						"skipping Gemini grounding support targeting non-text or out-of-range part"
					);
					return Vec::new();
				};
				let start_byte = segment.start_index.unwrap_or(0);
				let end_byte = segment.end_index.unwrap_or(0);
				if start_byte >= end_byte {
					return Vec::new();
				}
				let start_char =
					part_char_offset.saturating_add(byte_to_char_offset(part_text, start_byte));
				let end_char = part_char_offset.saturating_add(byte_to_char_offset(part_text, end_byte));
				if start_char >= end_char {
					return Vec::new();
				}
				let start_index = u32::try_from(start_char).unwrap_or(u32::MAX);
				let end_index = u32::try_from(end_char).unwrap_or(u32::MAX);
				support
					.grounding_chunk_indices
					.iter()
					.filter_map(|&chunk_index| {
						let chunk = chunks.get(chunk_index)?;
						let source = chunk.web.as_ref().or(chunk.retrieved_context.as_ref())?;
						let url = source.uri.as_deref().filter(|u| !u.is_empty())?;
						Some(completions::Annotation::UrlCitation {
							url_citation: completions::UrlCitation {
								url: url.to_string(),
								title: source.title.clone().unwrap_or_default(),
								start_index,
								end_index,
							},
						})
					})
					.collect::<Vec<_>>()
			})
			.collect()
	}

	fn visible_part_spans(content: Option<&vg::Content>) -> Vec<Option<(usize, &str)>> {
		let Some(content) = content else {
			return Vec::new();
		};
		let mut char_offset = 0usize;
		content
			.parts
			.iter()
			.map(|part| match part {
				vg::Part::Text(t) if t.thought != Some(true) => {
					let span = (char_offset, t.text.as_str());
					char_offset += t.text.chars().count();
					Some(span)
				},
				_ => None,
			})
			.collect()
	}

	fn build_choice(index: u32, cand: &vg::Candidate, request_id: &str) -> completions::ChatChoice {
		let decoded = decode_parts(cand.content.as_ref());

		// as parallel candidates reuse call indices starting at 0, incorporate the candidate index into the seed
		let seed = if index == 0 {
			request_id.to_string()
		} else {
			format!("{request_id}_{index}")
		};
		let tool_calls: Vec<completions::MessageToolCalls> = decoded
			.calls
			.iter()
			.enumerate()
			.map(|(idx, call)| {
				completions::MessageToolCalls::Function(completions::MessageToolCall {
					// Embed any thoughtSignature into the id so the client echoes it back (Gemini 3
					// requires it on the next turn) recovered before the outbound Vertex request.
					id: join_tool_call_id(
						tool_call_id(call.id, &seed, idx as u32),
						call.thought_signature,
					),
					function: completions::FunctionCall {
						name: call.name.to_string(),
						arguments: encode_args(call.args),
					},
					extra_content: None,
				})
			})
			.collect();

		let has_tool_calls = !tool_calls.is_empty();
		let finish = finish_with_tool_override(cand.finish_reason.as_deref(), has_tool_calls);
		let content = if decoded.content.is_empty() && (has_tool_calls || !decoded.reasoning.is_empty())
		{
			None
		} else {
			Some(decoded.content)
		};
		let reasoning = (!decoded.reasoning.is_empty()).then_some(decoded.reasoning);
		let tool_calls = has_tool_calls.then_some(tool_calls);
		let annotations = cand
			.grounding_metadata
			.as_ref()
			.map(|gm| {
				let part_spans = visible_part_spans(cand.content.as_ref());
				extract_grounding_citations(&gm.grounding_supports, &gm.grounding_chunks, &part_spans)
			})
			.filter(|anns| !anns.is_empty());

		completions::ChatChoice {
			rest: Default::default(),
			index,
			message: completions::ResponseMessage {
				content,
				tool_calls,
				annotations,
				reasoning_content: reasoning,
				// Known limitation: a Gemini-3 `thoughtSignature` on a reasoning-only turn (no tool call
				// to carry it in a tool_call id) is dropped, since the OpenAI shape has no signature slot.
				// Tool-call signatures still round-trip via the tool_call id.
				reasoning_signature: None,
				..completions::ResponseMessage::assistant()
			},
			finish_reason: Some(finish),
			logprobs: None,
		}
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
		total_visible_chars: usize,
		/// Coalesced parts matching `visible_part_spans` in non-streaming `build_choice`:
		/// `None` for thought / non-text parts, `Some((char_offset, text))` for visible text parts.
		stream_parts: Vec<Option<(usize, String)>>,
		last_part_was_thought: bool,
		grounding_chunks: Vec<vg::GroundingChunk>,
		pending_annotations: Vec<completions::Annotation>,
		pending_terminal: Option<completions::StreamResponse>,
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
				total_visible_chars: 0,
				stream_parts: Vec::new(),
				last_part_was_thought: false,
				grounding_chunks: Vec::new(),
				pending_annotations: Vec::new(),
				pending_terminal: None,
			}
		}

		fn record_parts(&mut self, content: Option<&vg::Content>) {
			let Some(content) = content else {
				return;
			};
			// Only the first part in an SSE event continues the previous part slot; any
			// subsequent part in a multi-part event opens an explicit new slot for `partIndex`.
			for (part_pos, part) in content.parts.iter().enumerate() {
				let may_coalesce = part_pos == 0;
				match part {
					vg::Part::Text(t) if t.thought == Some(true) => {
						if !may_coalesce || !self.last_part_was_thought {
							self.stream_parts.push(None);
							self.last_part_was_thought = true;
						}
					},
					vg::Part::Text(t) => {
						self.last_part_was_thought = false;
						if may_coalesce && let Some(Some((_, text))) = self.stream_parts.last_mut() {
							text.push_str(&t.text);
						} else {
							self
								.stream_parts
								.push(Some((self.total_visible_chars, t.text.clone())));
						}
						self.total_visible_chars += t.text.chars().count();
					},
					_ => {
						self.last_part_was_thought = false;
						self.stream_parts.push(None);
					},
				}
			}
		}

		pub(super) fn flush_pending(&mut self) -> Option<completions::StreamResponse> {
			let annotations = (!self.pending_annotations.is_empty())
				.then(|| std::mem::take(&mut self.pending_annotations));
			if let Some(mut terminal) = self.pending_terminal.take() {
				if let Some(anns) = annotations {
					if let Some(choice) = terminal.choices.first_mut() {
						choice.delta.annotations = Some(anns);
					} else {
						terminal.choices.push(completions::ChatChoiceStream {
							delta: completions::StreamResponseDelta {
								annotations: Some(anns),
								..Default::default()
							},
							..Default::default()
						});
					}
				}
				return Some(terminal);
			}
			let anns = annotations?;
			let id = self
				.stream_id
				.clone()
				.unwrap_or_else(|| format!("vertex-gemini-{}", self.created));
			Some(completions::StreamResponse {
				id,
				choices: vec![completions::ChatChoiceStream {
					delta: completions::StreamResponseDelta {
						annotations: Some(anns),
						..Default::default()
					},
					..Default::default()
				}],
				created: self.created,
				model: self.model_version.clone(),
				service_tier: None,
				system_fingerprint: None,
				object: "chat.completion.chunk".to_string(),
				usage: None,
			})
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
			self.record_parts(cand.and_then(|c| c.content.as_ref()));
			if !decoded.reasoning.is_empty() {
				delta.reasoning_content = Some(decoded.reasoning);
			}
			if !tool_calls.is_empty() {
				delta.tool_calls = Some(tool_calls);
			}
			if let Some(gm) = cand.and_then(|c| c.grounding_metadata.as_ref()) {
				// Replace stored chunks whenever the current event carries a non-empty list so
				// cumulative or per-event `groundingChunks` never corrupt 0-based chunk indices;
				// fall back to previously seen chunks only when this event omits them.
				if !gm.grounding_chunks.is_empty() {
					self.grounding_chunks = gm.grounding_chunks.clone();
				}
				if !gm.grounding_supports.is_empty() {
					let part_spans: Vec<Option<(usize, &str)>> = self
						.stream_parts
						.iter()
						.map(|p| p.as_ref().map(|(off, text)| (*off, text.as_str())))
						.collect();
					for ann in
						extract_grounding_citations(&gm.grounding_supports, &self.grounding_chunks, &part_spans)
					{
						if !self.pending_annotations.contains(&ann) {
							self.pending_annotations.push(ann);
						}
					}
				}
			}

			let has_delta = delta.role.is_some()
				|| delta.content.is_some()
				|| delta.reasoning_content.is_some()
				|| delta.tool_calls.is_some();
			// Gemini attaches cumulative usageMetadata to interim content chunks too; only
			// surface it on a terminal chunk (one carrying finish_reason, or a usage-only
			// chunk with no delta) so the client sees a single OpenAI-style final usage.
			let is_terminal = finish.is_some() || (!has_delta && chunk.usage_metadata.is_some());
			let usage = chunk
				.usage_metadata
				.as_ref()
				.filter(|_| is_terminal)
				.map(build_usage);
			let service_tier = chunk.usage_metadata.as_ref().and_then(openai_service_tier);

			// Hold terminal state until `flush_pending()` on Done/Eof so any trailing
			// `groundingMetadata` or final `usageMetadata` (even arriving after `finishReason`)
			// lands together in one single terminal chunk before `[DONE]`.
			if is_terminal {
				if let Some(existing) = self.pending_terminal.as_mut() {
					if let Some(f) = finish {
						if let Some(choice) = existing.choices.first_mut() {
							choice.finish_reason = Some(f);
						} else {
							existing.choices.push(completions::ChatChoiceStream {
								delta,
								finish_reason: Some(f),
								..Default::default()
							});
						}
					}
					if let Some(u) = usage {
						existing.usage = Some(u);
					}
					if let Some(tier) = service_tier {
						existing.service_tier = Some(tier);
					}
					if existing.model.is_empty() && !self.model_version.is_empty() {
						existing.model = self.model_version.clone();
					}
				} else {
					let choices = if has_delta || finish.is_some() {
						vec![completions::ChatChoiceStream {
							delta,
							finish_reason: finish,
							..Default::default()
						}]
					} else {
						vec![]
					};
					self.pending_terminal = Some(completions::StreamResponse {
						id,
						choices,
						created: self.created,
						model: self.model_version.clone(),
						service_tier,
						system_fingerprint: None,
						object: "chat.completion.chunk".to_string(),
						usage,
					});
				}
				return None;
			}
			if !has_delta {
				return None;
			}

			Some(completions::StreamResponse {
				id,
				choices: vec![completions::ChatChoiceStream {
					delta,
					finish_reason: None,
					..Default::default()
				}],
				created: self.created,
				model: self.model_version.clone(),
				service_tier,
				system_fingerprint: None,
				object: "chat.completion.chunk".to_string(),
				usage: None,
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
			let translated = match ev {
				parse::sse::SseJsonEvent::Data(Ok(chunk)) => {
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
					state.translate(&chunk)
				},
				parse::sse::SseJsonEvent::Data(Err(e)) => {
					tracing::debug!("failed to parse gemini stream chunk: {e}");
					return vec![];
				},
				parse::sse::SseJsonEvent::Done | parse::sse::SseJsonEvent::Eof => state.flush_pending(),
				parse::sse::SseJsonEvent::Error => return vec![],
			};

			match translated {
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
	fn openai_service_tier(um: &vg::UsageMetadata) -> Option<String> {
		let tier = match um.service_tier.as_deref().or(um.traffic_type.as_deref())? {
			"standard" | "ON_DEMAND" => "default",
			"flex" | "ON_DEMAND_FLEX" => "flex",
			"priority" | "ON_DEMAND_PRIORITY" => "priority",
			"PROVISIONED_THROUGHPUT" => "scale",
			_ => return None,
		};
		Some(tier.to_string())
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
