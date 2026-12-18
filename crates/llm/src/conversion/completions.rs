use std::time::Instant;

use agent_core::strng;
use agent_http::Body;
use bytes::Bytes;
use http::Response;
use itertools::Itertools;
use tracing::debug;

use crate::{StreamingUsageGuard, logged_response_parsing, parse, types};

#[cfg(test)]
#[path = "completions_tests.rs"]
mod tests;

pub(crate) fn parse_chat_completion_error(
	bytes: &Bytes,
) -> Result<types::completions::typed::ChatCompletionErrorResponse, crate::AIError> {
	serde_json::from_slice::<types::completions::typed::ChatCompletionErrorResponse>(bytes)
		.map_err(logged_response_parsing(bytes))
}

/// Translate a Google error response into an OpenAI Chat Completions error response.
pub fn translate_google_error(bytes: &Bytes) -> Result<Bytes, crate::AIError> {
	let res = super::gemini::parse_google_error(bytes)?;
	let m = types::completions::typed::ChatCompletionErrorResponse {
		event_id: None,
		error: types::completions::typed::ChatCompletionError {
			r#type: Some(super::gemini::google_error_type(res.error.status.as_deref()).to_string()),
			message: res.error.message.clone(),
			param: None,
			code: res.error.status.clone().map(serde_json::Value::String),
			event_id: None,
		},
	};
	Ok(Bytes::from(
		serde_json::to_vec(&m).map_err(crate::AIError::ResponseMarshal)?,
	))
}

pub mod from_messages {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use serde_json::Value;
	use types::completions::typed as completions;
	use types::messages::typed as messages;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, logged_response_parsing, types};

	pub fn translate(req: &types::messages::Request) -> Result<Vec<u8>, AIError> {
		let xlated = translate_request(req)?;
		serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(
		req: &types::messages::Request,
	) -> Result<types::completions::typed::Request, AIError> {
		let mut dropped = ir::Drops::logged("messages request fields not sent to completions");
		let request = req.into_ir(&mut dropped)?;
		completions::Request::from_ir(request, (Default::default(), &mut dropped))
	}

	pub fn translate_response(bytes: &Bytes, model: &str) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		if resp.model.is_empty() {
			resp.model = model.to_string();
		}
		let provider_usage = resp.usage.as_ref().map(|u| super::super::ProviderUsage {
			input_tokens: u.prompt_tokens as u64,
			total_tokens: u.total_tokens as u64,
			reasoning_tokens: u
				.completion_tokens_details
				.as_ref()
				.and_then(|d| d.reasoning_tokens),
			// Messages has fewer tiers, so price at the one OpenAI reported.
			service_tier: resp.service_tier.as_ref().map(|tier| tier.as_str().into()),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let tool_calls = types::completions::typed_tool_calls(&resp);
		let anthropic = translate_response_internal(resp)?;
		let finish_reason = anthropic
			.stop_reason
			.as_ref()
			.and_then(crate::types::serialize_str);
		Ok(Box::new(super::super::ProviderResponse {
			response: anthropic,
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::Provider {
				tool_calls,
				finish_reason,
			},
		}))
	}

	pub(crate) fn translate_response_internal(
		resp: completions::Response,
	) -> Result<messages::MessagesResponse, AIError> {
		let mut dropped = ir::Drops::logged("completions reply fields not sent to messages");
		let reply = resp.into_ir(&mut dropped)?;
		let Ok(response) =
			messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
		Ok(response)
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::completions::StreamReader::new(log_content.tool_calls),
			ir::messages::StreamWriter::new(),
			log,
			log_content.completion,
			"completions stream fields not sent to messages",
		)
	}

	fn normalized_error_type(status: ::http::StatusCode, error_type: Option<&str>) -> &str {
		error_type.unwrap_or(match status {
			::http::StatusCode::BAD_REQUEST => "invalid_request_error",
			::http::StatusCode::UNAUTHORIZED | ::http::StatusCode::FORBIDDEN => "authentication_error",
			::http::StatusCode::NOT_FOUND => "not_found_error",
			::http::StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
			_ => "api_error",
		})
	}

	pub fn translate_error(bytes: &Bytes, status: ::http::StatusCode) -> Result<Bytes, AIError> {
		let mut res = super::parse_chat_completion_error(bytes)?;
		// Claude Code uses this marker to compact and retry a rejected prompt.
		// Do not override an existing capability marker or a different structured code.
		let context_overflow = status == ::http::StatusCode::BAD_REQUEST
			&& match res.error.code.as_ref().and_then(Value::as_str) {
				Some(code) => code == "context_length_exceeded",
				None => {
					let message = res.error.message.to_ascii_lowercase();
					[
						"prompt is too long",
						"input is too long for requested model",
						"exceeds the context window",
						"exceed context limit",
						"maximum context length is",
						"model's maximum context limit",
						"is longer than the model's context length",
						"input tokens exceed the configured limit",
						"exceeds the available context size",
					]
					.iter()
					.any(|pattern| message.contains(pattern))
				},
			};
		if context_overflow {
			res.error.r#type = Some("invalid_request_error".to_string());
			if !res.error.message.contains("capability_rejected:") {
				// Keep a whitespace boundary after the capability token.
				res.error.message = format!("capability_rejected: prompt_too_long {}", res.error.message);
			}
		}
		let m = messages::MessagesErrorResponse {
			r#type: "error".to_string(),
			error: messages::MessagesError {
				r#type: normalized_error_type(status, res.error.r#type.as_deref()).to_string(),
				message: res.error.message,
			},
		};
		Ok(Bytes::from(
			serde_json::to_vec(&m).map_err(AIError::ResponseMarshal)?,
		))
	}
}

/// Build the observability tool-call content parts from accumulated streaming deltas,
/// keyed by tool-call index. Synthesizes an id when the provider omitted one,
/// and returns `None` when there are no tool calls or `logged` had to cut what it kept.
pub(crate) fn finalize_streaming_tool_calls(
	logged: &crate::LogBudget,
	entries: impl IntoIterator<Item = (u32, Option<String>, Option<String>, String)>,
) -> Option<Vec<crate::OutputMessagePart>> {
	if logged.cut() {
		return None;
	}
	let parts: Vec<crate::OutputMessagePart> = entries
		.into_iter()
		.sorted_by_key(|(idx, ..)| *idx)
		.map(|(idx, id, name, arguments)| {
			let arguments = match serde_json::from_str(&arguments) {
				Ok(arguments) => arguments,
				Err(_) if arguments.trim().is_empty() => serde_json::Value::Object(Default::default()),
				Err(_) => serde_json::Value::String(arguments),
			};
			crate::OutputMessagePart::ToolCall {
				id: id.unwrap_or_else(|| format!("tool_call_{idx}")).into(),
				name: name.unwrap_or_default().into(),
				arguments,
			}
		})
		.collect();
	(!parts.is_empty()).then_some(parts)
}

/// Builds `output_messages` on `LLMResponse` from accumulated tool call parts.
pub(crate) fn build_output_messages(
	response: &mut crate::LLMResponse,
	tool_parts: Option<Vec<crate::OutputMessagePart>>,
	finish_reason: Option<agent_core::strng::Strng>,
) {
	if let Some(content) = tool_parts.filter(|parts| !parts.is_empty()) {
		response.output_messages = Some(vec![crate::OutputMessage {
			role: agent_core::strng::literal!("assistant"),
			content,
			finish_reason,
		}]);
	}
}

/// Logs a Chat Completions provider's token counts with its own total, which need not add up.
pub(crate) fn record_completions_usage(
	response: &mut crate::LLMResponse,
	usage: &types::completions::typed::Usage,
) {
	let counts = crate::conversion::ir::Usage::from(usage);
	response.input_tokens = Some(counts.input_tokens);
	response.input_audio_tokens = counts.input_audio_tokens;
	response.output_tokens = Some(counts.output_tokens);
	response.output_audio_tokens = counts.output_audio_tokens;
	response.total_tokens = Some(u64::from(usage.total_tokens));
	response.reasoning_tokens = counts.reasoning_tokens;
	response.cache_creation_input_tokens = counts.cache_write_tokens;
	response.cached_input_tokens = counts.cache_read_tokens;
}

pub fn passthrough_stream(
	mut log: StreamingUsageGuard,
	log_content: crate::LogContentFields,
	resp: Response<Body>,
) -> Response<Body> {
	#[derive(Default)]
	struct PendingPassthroughToolCall {
		id: Option<String>,
		name: Option<String>,
		arguments: String,
	}

	fn finalize_tool_calls(
		logged: &crate::LogBudget,
		pending: &mut std::collections::HashMap<u32, PendingPassthroughToolCall>,
	) -> Option<Vec<crate::OutputMessagePart>> {
		finalize_streaming_tool_calls(
			logged,
			pending
				.drain()
				.map(|(idx, call)| (idx, call.id, call.name, call.arguments)),
		)
	}

	let mut completion = log_content.completion.then(String::new);
	let mut logged = crate::LogBudget::default();
	let mut finish_reason = None;
	let mut pending_tool_calls: Option<std::collections::HashMap<u32, PendingPassthroughToolCall>> =
		log_content.tool_calls.then(std::collections::HashMap::new);
	let buffer_limit = agent_http::response_buffer_limit(&resp);
	resp.map(|b| {
		let mut last_token_at: Option<Instant> = None;
		parse::sse::json_passthrough::<types::completions::typed::StreamResponse>(
			b,
			buffer_limit,
			move |f| {
				match f {
					Some(Ok(f)) => {
						if let Some(reason) = f
							.choices
							.first()
							.and_then(|choice| choice.finish_reason.as_ref())
						{
							finish_reason = crate::types::serialize_str(reason);
						}
						for choice in &f.choices {
							if let Some(reason) = choice
								.finish_reason
								.as_ref()
								.and_then(crate::types::serialize_str)
							{
								log.update(|r| {
									r.response
										.set_finish_reason(choice.index as usize, reason.clone())
								});
							}
						}
						if let Some(c) = completion.as_mut()
							&& let Some(delta) = f.choices.first().and_then(|c| c.delta.content.as_deref())
						{
							logged.append(c, delta);
						}
						if let Some(pending) = pending_tool_calls.as_mut()
							&& let Some(deltas) = f.choices.first().and_then(|c| c.delta.tool_calls.as_ref())
						{
							for chunk in deltas {
								let Some(entry) = logged.entry(pending, chunk.index) else {
									continue;
								};
								if let Some(id) = &chunk.id {
									logged.set(&mut entry.id, id);
								}
								if let Some(function) = &chunk.function {
									if let Some(name) = &function.name {
										logged.set(&mut entry.name, name);
									}
									if let Some(args) = &function.arguments {
										logged.append(&mut entry.arguments, args);
									}
								}
							}
						}
						log.update(|r| {
							crate::conversion::record_token(&mut last_token_at, &mut r.response);
							if r.response.provider_model.is_none() && !f.model.is_empty() {
								r.response.provider_model = Some(strng::new(&f.model));
							}
							if r.response.response_id.is_none() && !f.id.is_empty() {
								r.response.response_id = Some(strng::new(&f.id));
							}
							if r.response.service_tier.is_none()
								&& let Some(tier) = &f.service_tier
							{
								r.response.service_tier = Some(tier.as_str().into());
							}
						});
						if let Some(u) = f.usage {
							log.update(|r| {
								record_completions_usage(&mut r.response, &u);
								if let Some(c) = completion.take() {
									r.response.completion = Some(vec![c]);
								}
								let tool_parts = pending_tool_calls
									.as_mut()
									.and_then(|pending| finalize_tool_calls(&logged, pending));
								build_output_messages(&mut r.response, tool_parts, finish_reason.take());
							});

							log.report_usage();
						}
					},
					Some(Err(e)) => {
						debug!("failed to parse streaming response: {e}");
					},
					None => {
						// We are done, try to set completion if we haven't already
						// This is useful in case we never see "usage"
						log.update(|r| {
							if let Some(c) = completion.take() {
								r.response.completion = Some(vec![c]);
							}
							let tool_parts = pending_tool_calls
								.as_mut()
								.and_then(|pending| finalize_tool_calls(&logged, pending));
							build_output_messages(&mut r.response, tool_parts, finish_reason.take());
						});
					},
				}
			},
		)
	})
}

pub mod from_generate_content {
	use agent_core::strng;
	use bytes::Bytes;
	use types::completions::typed as completions;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, logged_response_parsing, types};

	pub fn translate_request(
		req: &types::generate_content::RequestWithContext,
	) -> Result<completions::Request, AIError> {
		let mut dropped = ir::Drops::logged("gemini request fields not sent to completions");
		let request = req.into_ir(&mut dropped)?;
		completions::Request::from_ir(request, (Default::default(), &mut dropped))
	}

	pub fn translate_response(bytes: &Bytes, model: &str) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		if resp.model.is_empty() {
			resp.model = model.to_string();
		}
		let provider_usage = resp.usage.as_ref().map(|u| super::super::ProviderUsage {
			input_tokens: u.prompt_tokens as u64,
			total_tokens: u.total_tokens as u64,
			reasoning_tokens: u
				.completion_tokens_details
				.as_ref()
				.and_then(|d| d.reasoning_tokens),
			service_tier: resp.service_tier.as_ref().map(|tier| tier.as_str().into()),
			..Default::default()
		});
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let mut dropped = ir::Drops::logged("completions reply fields not sent to gemini");
		let reply = resp.into_ir(&mut dropped)?;
		Ok(Box::new(super::super::ProviderResponse {
			response: super::super::generate_content::write_client_reply(reply, &mut dropped),
			usage: provider_usage,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::ClientResponse,
		}))
	}
}
