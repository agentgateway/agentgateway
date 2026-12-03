//! Chat Completions: writes requests and reads replies.
//!
//! Many providers implement this format, so the translation stays provider-neutral
//! and applies provider-specific behavior through explicit model capability checks.

use serde_json::Value;

use crate::conversion::ir::{StopReason, Usage};
use crate::types::completions::typed as wire;

pub mod request {
	use std::collections::HashMap;

	use agent_core::strng;

	use crate::AIError;
	use crate::conversion::ir::{
		CacheMark, Document, Drops, Effort, Instructions, Message, OutputFormat, Part, Reasoning,
		ReasoningField, ReasoningMode, Request, Role, Source, TextPart, Tool, ToolChoice,
		ToolResultContent, ToolResultPart,
	};
	use crate::conversion::{self, GeminiThoughtSignature};
	use crate::types::completions::typed as wire;

	pub fn render(req: Request, dropped: &mut Drops) -> Result<wire::Request, AIError> {
		let w = RequestWriter {
			supports_cache: conversion::supports_prompt_cache_breakpoint(&req.model),
			dropped,
		};
		w.render(req)
	}

	struct RequestWriter<'a> {
		supports_cache: bool,
		dropped: &'a mut Drops,
	}

	impl RequestWriter<'_> {
		fn render(mut self, req: Request) -> Result<wire::Request, AIError> {
			let Request {
				model,
				max_output_tokens,
				instructions,
				messages,
				temperature,
				top_p,
				stop_sequences,
				stream,
				reasoning,
				output_format,
				mut metadata,
				tools,
				tool_choice,
				parallel_tool_calls,
				top_k,
				cache,
			} = req;

			let request_messages = self.messages(instructions, messages)?;
			let tools = self.tools(tools, tool_choice.as_ref())?;
			let tools_require_no_reasoning =
				!tools.is_empty() && conversion::chat_completions_tools_require_no_reasoning(&model);
			let reasoning_effort = self.reasoning(&model, reasoning, tools_require_no_reasoning);

			let max_completion_tokens = Some(u32::try_from(max_output_tokens).map_err(|_| {
				AIError::UnsupportedConversion(strng::literal!(
					"messages max_tokens exceeds completions max_completion_tokens range"
				))
			})?);

			let user = metadata.remove("user_id");
			self.dropped.when_recording(|dropped| {
				if top_k.is_some() {
					dropped.unsupported(|| "top_k".to_string());
				}
				if cache.is_some() {
					dropped.unsupported(|| "cache_control".to_string());
				}
				for key in metadata.keys() {
					dropped.unsupported(|| format!("metadata.{key}"));
				}
			});

			// OpenAI rejects `tool_choice` and `parallel_tool_calls` without tools. A choice that
			// requires a tool is still sent, so the provider reports the error.
			let (tool_choice, parallel_tool_calls) = if tools.is_empty() {
				let tool_choice = match tool_choice {
					Some(ToolChoice::Auto | ToolChoice::None) => {
						self.dropped.unsupported(|| "tool_choice".to_string());
						None
					},
					choice => choice,
				};
				if parallel_tool_calls.is_some() {
					self
						.dropped
						.unsupported(|| "tool_choice.disable_parallel_tool_use".to_string());
				}
				(tool_choice, None)
			} else {
				(tool_choice, parallel_tool_calls)
			};

			Ok(wire::Request {
				model: Some(model),
				messages: request_messages,
				temperature,
				top_p,
				max_completion_tokens,
				user,
				stop: (!stop_sequences.is_empty()).then_some(wire::Stop::StringArray(stop_sequences)),
				stream: Some(stream),
				stream_options: stream.then_some(wire::StreamOptions {
					include_usage: Some(true),
					include_obfuscation: None,
				}),
				reasoning_effort,
				response_format: output_format.map(Into::into),
				tools: (!tools.is_empty()).then_some(tools),
				tool_choice: tool_choice.map(Into::into),
				parallel_tool_calls,
				..Default::default()
			})
		}

		fn messages(
			&mut self,
			instructions: Option<Instructions>,
			messages: Vec<Message>,
		) -> Result<Vec<wire::RequestMessage>, AIError> {
			let mut out = Vec::with_capacity(usize::from(instructions.is_some()) + messages.len());
			out.extend(instructions.map(|instructions| self.instructions(instructions)));
			messages
				.into_iter()
				.enumerate()
				.try_for_each(|(index, message)| self.message(index, message, &mut out))?;
			Ok(out)
		}

		/// Keeps the client's shape: a string stays a string, blocks stay separate parts.
		fn instructions(&mut self, instructions: Instructions) -> wire::RequestMessage {
			let content = match instructions {
				Instructions::Text(text) => wire::RequestSystemMessageContent::Text(text),
				Instructions::Parts(parts) => wire::RequestSystemMessageContent::Array(
					parts
						.into_iter()
						.enumerate()
						.map(|(index, part)| {
							wire::RequestSystemMessageContentPart::Text(
								self.text(part, || format!("system[{index}]")),
							)
						})
						.collect(),
				),
			};
			wire::RequestMessage::System(wire::RequestSystemMessage {
				content,
				name: None,
			})
		}

		fn reasoning(
			&mut self,
			model: &str,
			reasoning: Reasoning,
			tools_require_no_reasoning: bool,
		) -> Option<wire::ReasoningEffort> {
			let effort = self.reasoning_effort(model, reasoning);
			if tools_require_no_reasoning {
				if let Some(effort) = effort {
					self.dropped.unsupported(|| effort.path.to_string());
				}
				Some(wire::ReasoningEffort::None)
			} else {
				effort.map(|effort| effort.value.into())
			}
		}

		/// Chat Completions takes only an effort: a budget uses its fallback, adaptive defaults to
		/// `high`.
		fn reasoning_effort(
			&mut self,
			model: &str,
			reasoning: Reasoning,
		) -> Option<ReasoningField<Effort>> {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			let rendered = match &mode {
				None => effort,
				Some(ReasoningField {
					value: ReasoningMode::Off,
					..
				}) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(|| effort.path.to_string());
					}
					return None;
				},
				Some(ReasoningField {
					value: ReasoningMode::Adaptive,
					path,
				}) => Some(effort.unwrap_or_else(|| ReasoningField::new(Effort::High, path))),
				Some(ReasoningField {
					value: ReasoningMode::Budget {
						tokens,
						fallback_effort,
					},
					..
				}) => {
					if effort.is_some() {
						self.dropped.unsupported(|| tokens.path.to_string());
					}
					Some(effort.unwrap_or_else(|| ReasoningField::new(*fallback_effort, tokens.path)))
				},
			};
			if !conversion::supports_reasoning_effort(model) {
				// The display belongs to the mode, so it needs no drop of its own.
				if let Some(mode) = mode {
					self.dropped.unsupported(|| mode.path.to_string());
				}
				if let Some(effort) = effort {
					self.dropped.unsupported(|| effort.path.to_string());
				}
				return None;
			}
			if let Some(display) = display {
				self.dropped.unsupported(|| display.path.to_string());
			}
			rendered
		}

		fn tools(
			&mut self,
			tools: Vec<Tool>,
			choice: Option<&ToolChoice>,
		) -> Result<Vec<wire::Tool>, AIError> {
			let mut out = Vec::with_capacity(tools.len());
			let mut dropped_names = Vec::new();
			for (index, tool) in tools.into_iter().enumerate() {
				match tool {
					Tool::Function {
						name,
						description,
						parameters,
						strict,
						cache,
					} => {
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("tools[{index}].cache_control"));
						}
						out.push(wire::Tool::Function(wire::FunctionTool {
							function: wire::FunctionObject {
								name,
								description,
								parameters: Some(parameters),
								strict,
							},
						}));
					},
					// Chat Completions cannot run an Anthropic server tool; drop it rather than fail.
					Tool::Server { kind, name, .. } => {
						tracing::warn!(%kind, "unsupported server tool in completions conversion");
						self.dropped.unsupported(|| format!("tools[{index}]"));
						dropped_names.push(name);
					},
				}
			}
			// A choice of a tool the client never declared is left for the provider to refuse.
			let forced_tool_dropped = match choice {
				Some(ToolChoice::Tool(name)) => dropped_names.contains(name),
				Some(ToolChoice::Required) => out.is_empty() && !dropped_names.is_empty(),
				Some(ToolChoice::Auto | ToolChoice::None) | None => false,
			};
			if forced_tool_dropped {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"tool_choice requires a tool that completions cannot send"
				)));
			}
			Ok(out)
		}

		// TODO(mk): drop paths assume a Messages client, as in the Responses writer.
		fn message(
			&mut self,
			index: usize,
			msg: Message,
			out: &mut Vec<wire::RequestMessage>,
		) -> Result<(), AIError> {
			match msg.role {
				Role::System => {
					self.system_message(index, msg.parts, out);
					Ok(())
				},
				Role::Assistant => self.assistant_message(index, msg.parts, out),
				Role::User => {
					self.user_message(index, msg.parts, out);
					Ok(())
				},
			}
		}

		/// Tool results become tool messages ahead of the user's own parts, so each follows the
		/// assistant turn that made the call.
		fn user_message(
			&mut self,
			index: usize,
			parts: Vec<Part>,
			out: &mut Vec<wire::RequestMessage>,
		) {
			let mut content = Vec::new();
			for (part_index, part) in parts.into_iter().enumerate() {
				let path = || format!("messages[{index}].content[{part_index}]");
				match part {
					Part::Text(text) => {
						content.push(wire::RequestUserMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::Image { source, cache } => {
						// OpenAI rejects cache breakpoints on image parts, though the schema has one.
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{}.cache_control", path()));
						}
						match image_url(source) {
							Some(url) => content.push(wire::RequestUserMessageContentPart::ImageUrl(
								wire::RequestMessageContentPartImage {
									image_url: wire::ImageUrl { url, detail: None },
									prompt_cache_breakpoint: None,
								},
							)),
							None => self.dropped.unsupported(path),
						}
					},
					Part::ToolResult {
						call_id,
						content: result,
						is_error,
						cache,
					} => {
						if is_error.is_some() {
							self.dropped.unsupported(|| format!("{}.is_error", path()));
						}
						out.push(wire::RequestMessage::Tool(wire::RequestToolMessage {
							content: self.tool_result(result, cache, path),
							tool_call_id: call_id,
						}));
					},
					Part::Document(_)
					| Part::Reasoning { .. }
					| Part::RedactedReasoning { .. }
					| Part::ToolCall { .. } => self.dropped.unsupported(path),
					Part::Unread => {},
				}
			}
			if !content.is_empty() {
				out.push(wire::RequestMessage::User(wire::RequestUserMessage {
					content: wire::RequestUserMessageContent::Array(content),
					name: None,
				}));
			}
		}

		/// A string result stays a string unless it keeps a cache mark. Media and unread parts are
		/// not sent, but a cache mark on one of them moves to the last text part.
		fn tool_result(
			&mut self,
			content: ToolResultContent,
			cache: Option<CacheMark>,
			path: impl Fn() -> String,
		) -> wire::RequestToolMessageContent {
			let mut trailing = self.keep_cache(cache, &path);
			let parts = match content {
				ToolResultContent::Text(text) if !trailing => {
					return wire::RequestToolMessageContent::Text(text);
				},
				ToolResultContent::Text(text) => {
					return wire::RequestToolMessageContent::Array(vec![
						wire::RequestToolMessageContentPart::Text(wire::RequestMessageContentPartText {
							text,
							prompt_cache_breakpoint: Some(wire::PromptCacheBreakpointParam {
								mode: wire::PromptCacheBreakpointParamMode::Explicit,
								ttl: None,
							}),
						}),
					]);
				},
				ToolResultContent::Parts(parts) => parts,
			};
			let mut values = Vec::with_capacity(parts.len());
			for (index, part) in parts.into_iter().enumerate() {
				let part_path = || format!("{}.content[{index}]", path());
				match part {
					ToolResultPart::Text(text) => values.push(self.text(text, part_path)),
					ToolResultPart::ToolReference { tool_name, cache } => {
						values.push(wire::RequestMessageContentPartText {
							text: tool_name,
							prompt_cache_breakpoint: self.breakpoint(cache, part_path),
						});
					},
					ToolResultPart::Image { cache, .. }
					| ToolResultPart::Document(Document { cache, .. }) => {
						self.dropped.unsupported(part_path);
						if !trailing && self.supports_cache && cache.is_some() {
							trailing = true;
						}
					},
					ToolResultPart::Unread { cache } => {
						if !trailing && self.supports_cache && cache.is_some() {
							trailing = true;
						}
					},
				}
			}

			if trailing {
				let breakpoint = Some(wire::PromptCacheBreakpointParam {
					mode: wire::PromptCacheBreakpointParamMode::Explicit,
					ttl: None,
				});
				match values.last_mut() {
					Some(last) => last.prompt_cache_breakpoint = breakpoint,
					None => values.push(wire::RequestMessageContentPartText {
						text: String::new(),
						prompt_cache_breakpoint: breakpoint,
					}),
				}
			}
			wire::RequestToolMessageContent::Array(
				values
					.into_iter()
					.map(wire::RequestToolMessageContentPart::Text)
					.collect(),
			)
		}

		fn system_message(
			&mut self,
			index: usize,
			parts: Vec<Part>,
			out: &mut Vec<wire::RequestMessage>,
		) {
			let mut content = Vec::new();
			for (part_index, part) in parts.into_iter().enumerate() {
				let path = || format!("messages[{index}].content[{part_index}]");
				match part {
					Part::Text(text) => {
						content.push(wire::RequestSystemMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::Unread => {},
					_ => self.dropped.unsupported(path),
				}
			}
			if !content.is_empty() {
				out.push(wire::RequestMessage::System(wire::RequestSystemMessage {
					content: wire::RequestSystemMessageContent::Array(content),
					name: None,
				}));
			}
		}

		/// Chat Completions carries one reasoning text per turn, so reasoning parts are joined.
		fn assistant_message(
			&mut self,
			index: usize,
			parts: Vec<Part>,
			out: &mut Vec<wire::RequestMessage>,
		) -> Result<(), AIError> {
			// Gemini thought signatures ride in reasoning parts and go back on their tool calls. They
			// are attached after the loop because a carrier may come after its call.
			let mut gemini_signatures = HashMap::new();
			let mut content = Vec::new();
			let mut tool_calls = Vec::new();
			let mut reasoning_content: Option<String> = None;
			let mut signatures = Vec::new();
			for (part_index, part) in parts.into_iter().enumerate() {
				let path = || format!("messages[{index}].content[{part_index}]");
				match part {
					Part::Text(text) => {
						content.push(wire::RequestAssistantMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::ToolCall {
						id,
						name,
						arguments,
						cache,
					} => {
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{}.cache_control", path()));
						}
						tool_calls.push(wire::MessageToolCall {
							id,
							function: wire::FunctionCall {
								name,
								arguments: serde_json::to_string(&arguments).map_err(AIError::RequestMarshal)?,
							},
							extra_content: None,
						});
					},
					Part::Reasoning { text, signature } => {
						if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
							gemini_signatures.insert(carrier.call_id, (part_index, carrier.signature));
							continue;
						}
						match reasoning_content.as_mut() {
							Some(joined) => {
								joined.push_str("\n\n");
								joined.push_str(&text);
							},
							None => reasoning_content = Some(text),
						}
						signatures.push((part_index, signature));
					},
					// A redacted block holds nothing an OpenAI-compatible engine could replay.
					Part::RedactedReasoning { .. }
					| Part::Image { .. }
					| Part::Document(_)
					| Part::ToolResult { .. } => self.dropped.unsupported(path),
					Part::Unread => {},
				}
			}
			// A signature attests to one block, so it only survives a turn with exactly one.
			let reasoning_signature = match signatures.as_mut_slice() {
				[(_, signature)] if !signature.is_empty() => Some(std::mem::take(signature)),
				_ => {
					for (part_index, signature) in &signatures {
						if !signature.is_empty() {
							self
								.dropped
								.unsupported(|| format!("messages[{index}].content[{part_index}].signature"));
						}
					}
					None
				},
			};
			let tool_calls: Vec<_> = tool_calls
				.into_iter()
				.map(|mut call| {
					if let Some((_, signature)) = gemini_signatures.remove(&call.id) {
						call.set_thought_signature(signature);
					}
					wire::MessageToolCalls::Function(call)
				})
				.collect();
			if !gemini_signatures.is_empty() {
				let mut unmatched = gemini_signatures.into_values().collect::<Vec<_>>();
				unmatched.sort_unstable_by_key(|(part_index, _)| *part_index);
				for (part_index, _) in unmatched {
					self
						.dropped
						.unsupported(|| format!("messages[{index}].content[{part_index}]"));
				}
			}
			if content.is_empty() && tool_calls.is_empty() && reasoning_content.is_none() {
				return Ok(());
			}
			out.push(wire::RequestMessage::Assistant(
				wire::RequestAssistantMessage {
					content: (!content.is_empty())
						.then_some(wire::RequestAssistantMessageContent::Array(content)),
					tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
					reasoning_content,
					reasoning_signature,
					..Default::default()
				},
			));
			Ok(())
		}

		fn text(
			&mut self,
			part: TextPart,
			path: impl Fn() -> String,
		) -> wire::RequestMessageContentPartText {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if citations.is_some() {
				self.dropped.unsupported(|| format!("{}.citations", path()));
			}
			wire::RequestMessageContentPartText {
				text,
				prompt_cache_breakpoint: self.breakpoint(cache, path),
			}
		}

		fn breakpoint(
			&mut self,
			cache: Option<CacheMark>,
			path: impl FnOnce() -> String,
		) -> Option<wire::PromptCacheBreakpointParam> {
			self
				.keep_cache(cache, path)
				.then_some(wire::PromptCacheBreakpointParam {
					mode: wire::PromptCacheBreakpointParamMode::Explicit,
					ttl: None,
				})
		}

		/// Whether a cache mark becomes a breakpoint. Records what the destination cannot keep.
		fn keep_cache(&mut self, cache: Option<CacheMark>, path: impl FnOnce() -> String) -> bool {
			let Some(CacheMark { ttl }) = cache else {
				return false;
			};
			if !self.supports_cache {
				self
					.dropped
					.unsupported(|| format!("{}.cache_control", path()));
				return false;
			}
			if ttl.is_some() {
				self
					.dropped
					.unsupported(|| format!("{}.cache_control.ttl", path()));
			}
			true
		}
	}

	impl From<OutputFormat> for wire::ResponseFormat {
		fn from(value: OutputFormat) -> Self {
			match value {
				OutputFormat::JsonSchema { schema } => Self::JsonSchema {
					json_schema: wire::ResponseFormatJsonSchema {
						description: None,
						name: "structured_output".to_string(),
						schema,
						strict: None,
					},
				},
			}
		}
	}

	impl From<ToolChoice> for wire::ToolChoiceOption {
		fn from(choice: ToolChoice) -> Self {
			match choice {
				ToolChoice::Auto => Self::Mode(wire::ToolChoiceOptions::Auto),
				ToolChoice::Required => Self::Mode(wire::ToolChoiceOptions::Required),
				ToolChoice::None => Self::Mode(wire::ToolChoiceOptions::None),
				ToolChoice::Tool(name) => Self::Function(wire::NamedToolChoice {
					function: wire::FunctionName { name },
				}),
			}
		}
	}

	impl From<Effort> for wire::ReasoningEffort {
		fn from(effort: Effort) -> Self {
			match effort {
				Effort::Low => Self::Low,
				Effort::Medium => Self::Medium,
				Effort::High => Self::High,
				Effort::Xhigh => Self::Xhigh,
				Effort::Max => Self::Max,
			}
		}
	}

	fn image_url(source: Source) -> Option<String> {
		match source {
			Source::Base64 { media_type, data } => Some(format!("data:{media_type};base64,{data}")),
			Source::Url(url) => Some(url),
			Source::File(_) | Source::Text(_) | Source::Other(_) | Source::Incomplete(_) => None,
		}
	}
}

pub mod reply {
	use agent_core::strng;
	use serde_json::{Map, Value};

	use super::{parse_usage, stop_reason};
	use crate::AIError;
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{Drops, Reply, ReplyPart};
	use crate::types::completions::typed as wire;

	/// Reads the first choice of a buffered reply; Messages has room for only one.
	pub fn parse(resp: wire::Response, dropped: &mut Drops) -> Result<Reply, AIError> {
		let wire::Response {
			id,
			choices,
			model,
			usage,
			service_tier,
			..
		} = resp;

		for index in 1..choices.len() {
			dropped.unread(|| format!("choices[{index}]"));
		}
		let choice = choices
			.into_iter()
			.next()
			.ok_or_else(|| AIError::InvalidResponse(strng::literal!("chat response missing choices")))?;
		let message = choice.message;
		if message.audio.is_some() {
			dropped.unread(|| "choices[0].message.audio".to_string());
		}
		// Deprecated in favor of `tool_calls`, but older engines still send it.
		#[allow(deprecated)]
		if message.function_call.is_some() {
			dropped.unread(|| "choices[0].message.function_call".to_string());
		}

		let mut parts = Vec::new();

		// Engines report reasoning beside the text; Messages puts it first. Reasoning whose text is
		// withheld keeps its signature, which the next turn must replay.
		let text = message.reasoning().unwrap_or_default().to_string();
		let signature = message.reasoning_signature.unwrap_or_default();
		if !text.is_empty() || !signature.is_empty() {
			parts.push(ReplyPart::Reasoning { text, signature });
		}
		// Messages refuses an empty text block when the client sends the turn back.
		if let Some(text) = message.content.filter(|text| !text.is_empty()) {
			parts.push(ReplyPart::Text {
				text,
				citations: Vec::new(),
			});
		}
		if let Some(refusal) = message.refusal.filter(|refusal| !refusal.is_empty()) {
			parts.push(ReplyPart::Refusal(refusal));
		}

		let hit_token_limit = choice.finish_reason == Some(wire::FinishReason::Length);
		for (idx, call) in message.tool_calls.into_iter().flatten().enumerate() {
			let path = || format!("choices[0].message.tool_calls[{idx}]");
			let wire::MessageToolCalls::Function(call) = call else {
				dropped.unread(path);
				continue;
			};
			let arguments = match parse_tool_input(&call.function.arguments, hit_token_limit) {
				ParsedToolInput::Complete(input) => input,
				ParsedToolInput::Recovered(input) => {
					dropped.unread(|| format!("{}.function.arguments", path()));
					input
				},
				ParsedToolInput::Unusable => {
					dropped.unread(path);
					continue;
				},
			};
			// A Gemini thought signature rides in a reasoning part placed before its tool call.
			if let Some(signature) = call.thought_signature() {
				parts.push(ReplyPart::Reasoning {
					text: String::new(),
					signature: GeminiThoughtSignature::encode(&call.id, signature),
				});
			}
			parts.push(ReplyPart::ToolCall {
				arguments: Value::Object(arguments),
				id: call.id,
				name: call.function.name,
			});
		}

		Ok(Reply {
			id,
			model,
			parts,
			stop_reason: stop_reason(choice.finish_reason, &choice.rest),
			service_tier,
			usage: usage.as_ref().map(parse_usage),
		})
	}

	enum ParsedToolInput {
		Complete(Map<String, Value>),
		Recovered(Map<String, Value>),
		Unusable,
	}

	fn parse_tool_input(arguments: &str, hit_token_limit: bool) -> ParsedToolInput {
		if arguments.trim().is_empty() {
			return ParsedToolInput::Complete(Map::new());
		}
		match serde_json::from_str::<Value>(arguments) {
			Ok(Value::Object(input)) => ParsedToolInput::Complete(input),
			Ok(Value::Null) => ParsedToolInput::Complete(Map::new()),
			Err(err) if hit_token_limit && err.is_eof() => truncated_tool_input(arguments)
				.map_or(ParsedToolInput::Unusable, ParsedToolInput::Recovered),
			_ => ParsedToolInput::Unusable,
		}
	}

	fn truncated_tool_input(arguments: &str) -> Option<Map<String, Value>> {
		let arguments = arguments.trim_start();
		if !arguments.starts_with('{') {
			return None;
		}
		let parse_with_closing_brace =
			|text: &str| match serde_json::from_str::<Value>(&format!("{text}}}")) {
				Ok(Value::Object(input)) => Some(input),
				_ => None,
			};
		// A trailing 1 could be the start of 12, so wait for a delimiter before keeping it.
		if !arguments.ends_with(|c: char| c.is_ascii_digit())
			&& let Some(input) = parse_with_closing_brace(arguments)
		{
			return Some(input);
		}
		parse_with_closing_brace(&arguments[..complete_members_end(arguments)])
	}

	fn complete_members_end(arguments: &str) -> usize {
		// With no complete member, keep only the opening brace.
		let mut prefix_end = 1;
		let mut depth = 0usize;
		let mut in_string = false;
		let mut escaped = false;
		for (index, c) in arguments.char_indices() {
			if escaped {
				escaped = false;
				continue;
			}
			if in_string {
				match c {
					'\\' => escaped = true,
					'"' => in_string = false,
					_ => {},
				}
				continue;
			}
			match c {
				'"' => in_string = true,
				'{' | '[' => depth += 1,
				'}' | ']' => depth = depth.saturating_sub(1),
				',' if depth == 1 => prefix_end = index,
				_ => {},
			}
		}
		prefix_end
	}
}

fn stop_reason(reason: Option<wire::FinishReason>, rest: &Value) -> StopReason {
	match reason {
		Some(wire::FinishReason::Length) => StopReason::Length,
		Some(wire::FinishReason::ContentFilter) => StopReason::ContentFilter,
		Some(wire::FinishReason::ToolCalls | wire::FinishReason::FunctionCall) | None => {
			StopReason::Completed
		},
		Some(wire::FinishReason::Stop) => {
			choice_stop_sequence(rest).map_or(StopReason::Completed, StopReason::StopSequence)
		},
	}
}

// vLLM reports `stop_reason`; SGLang reports `matched_stop`.
fn choice_stop_sequence(rest: &Value) -> Option<String> {
	["stop_reason", "matched_stop"]
		.into_iter()
		.filter_map(|field| rest.get(field).and_then(Value::as_str))
		.find(|sequence| !sequence.is_empty())
		.map(str::to_owned)
}

/// Token usage, with cached tokens still counted in `input_tokens`.
/// Engines report cache counts under OpenAI's or Anthropic's field names.
fn parse_usage(usage: &wire::Usage) -> Usage {
	let prompt_details = usage.prompt_tokens_details.as_ref();
	Usage {
		input_tokens: u64::from(usage.prompt_tokens),
		output_tokens: u64::from(usage.output_tokens()),
		cache_read_tokens: prompt_details
			.and_then(|details| details.cached_tokens)
			.or(usage.cache_read_input_tokens),
		cache_write_tokens: prompt_details
			.and_then(|details| details.cache_write_tokens)
			.or(usage.cache_creation_input_tokens),
		input_audio_tokens: prompt_details.and_then(|details| details.audio_tokens),
		output_audio_tokens: usage
			.completion_tokens_details
			.as_ref()
			.and_then(|details| details.audio_tokens),
	}
}
