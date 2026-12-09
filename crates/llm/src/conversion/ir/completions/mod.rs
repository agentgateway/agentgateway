//! Chat Completions: reads and writes requests and replies.
//!
//! Many providers implement this format, so the translation stays provider-neutral
//! and applies provider-specific behavior through explicit model capability checks.

use serde_json::Value;

use crate::conversion::ir::{Speed, StopReason, Usage};
use crate::types::completions::typed as wire;

pub mod request {
	use std::collections::{BTreeMap, HashMap};

	use agent_core::strng;
	use async_openai::types::chat::{
		ChatCompletionNamedToolChoiceCustom, ChatCompletionRequestMessageContentPartRefusal,
		CustomName, CustomToolChatCompletions, CustomToolProperties,
	};
	use serde_json::Value;

	use crate::conversion::ir::{
		CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind, Location,
		OutputFormat, Part, Reasoning, ReasoningField, ReasoningMode, Request, Role, Side, Source,
		Speed, TextPart, Tool, ToolChoice, ToolResultContent, ToolResultPart,
	};
	use crate::conversion::{self, GeminiThoughtSignature};
	use crate::types::completions::typed as wire;
	use crate::{AIError, InputFormat, json as json_util, types};

	/// Reads a Chat Completions request. A leading system message becomes the instructions; later
	/// system and developer messages stay in the history.
	pub fn parse(req: &types::completions::Request, dropped: &mut Drops) -> Result<Request, AIError> {
		let typed = json_util::convert::<_, wire::Request>(req)
			.map_err(|err| AIError::RequestParsing(InputFormat::Completions, err))?;
		#[expect(
			deprecated,
			reason = "deprecated fields are still recorded when a client sends them"
		)]
		let wire::Request {
			messages,
			model,
			moderation,
			store,
			reasoning_effort,
			metadata,
			frequency_penalty,
			logit_bias,
			logprobs,
			top_logprobs,
			max_tokens,
			max_completion_tokens,
			n,
			modalities,
			prediction,
			audio,
			presence_penalty,
			response_format,
			seed,
			service_tier,
			stop,
			stream,
			stream_options,
			temperature,
			top_p,
			tools,
			tool_choice,
			parallel_tool_calls,
			user,
			web_search_options,
			function_call,
			functions,
			// Never deserialized: these fields only exist for requests built in code.
			vendor_extensions: _,
		} = typed;
		dropped.when_recording(|dropped| {
			for (field, present) in [
				("moderation", moderation.is_some()),
				("store", store.is_some()),
				("metadata", metadata.is_some()),
				("frequency_penalty", frequency_penalty.is_some()),
				("logit_bias", logit_bias.is_some()),
				("logprobs", logprobs.is_some()),
				("top_logprobs", top_logprobs.is_some()),
				// `max_completion_tokens` wins over the deprecated field.
				(
					"max_tokens",
					max_tokens.is_some() && max_completion_tokens.is_some(),
				),
				("n", n.is_some()),
				("modalities", modalities.is_some()),
				("prediction", prediction.is_some()),
				("audio", audio.is_some()),
				("presence_penalty", presence_penalty.is_some()),
				("seed", seed.is_some()),
				("stream_options", stream_options.is_some()),
				("web_search_options", web_search_options.is_some()),
				("function_call", function_call.is_some()),
				("functions", functions.is_some()),
			] {
				if present {
					dropped.unread(|| field.to_string());
				}
			}
		});

		let mut messages = messages.into_iter().enumerate().peekable();
		let instructions = messages
			.next_if(|(_, message)| matches!(message, wire::RequestMessage::System(_)))
			.map(|(index, message)| {
				let wire::RequestMessage::System(wire::RequestSystemMessage { content, name }) = message
				else {
					unreachable!("only a system message is taken as instructions");
				};
				if name.is_some() {
					dropped.unread(|| format!("messages[{index}].name"));
				}
				match content {
					wire::RequestSystemMessageContent::Text(text) => Instructions::Text(text),
					wire::RequestSystemMessageContent::Array(parts) => Instructions::Parts(
						parts
							.into_iter()
							.map(|wire::RequestSystemMessageContentPart::Text(text)| read_text(text))
							.collect(),
					),
				}
			});
		let mut history = Vec::with_capacity(messages.len());
		for (index, message) in messages {
			read_message(index, message, dropped, &mut history);
		}

		Ok(Request {
			model,
			max_output_tokens: max_completion_tokens
				.or(max_tokens)
				.map(|tokens| tokens as usize),
			instructions,
			history,
			temperature,
			top_p,
			top_k: None,
			stop_sequences: match stop {
				None => Vec::new(),
				Some(wire::Stop::String(sequence)) => vec![sequence],
				Some(wire::Stop::StringArray(sequences)) => sequences,
			},
			stream: stream.unwrap_or_default(),
			reasoning: Reasoning {
				mode: None,
				effort: reasoning_effort
					.map(|effort| ReasoningField::new(read_effort(effort), "reasoning_effort")),
				display: None,
			},
			output_format: response_format.and_then(read_output_format),
			metadata: user
				.map(|user| BTreeMap::from([("user_id".to_string(), user)]))
				.unwrap_or_default(),
			tools: tools
				.into_iter()
				.flatten()
				.map(read_tool)
				.collect::<Result<_, _>>()?,
			tool_choice: tool_choice.and_then(|choice| read_tool_choice(choice, dropped)),
			parallel_tool_calls,
			cache: None,
			speed: read_speed(service_tier, dropped),
		})
	}

	fn read_speed(service_tier: Option<wire::ServiceTier>, dropped: &mut Drops) -> Option<Speed> {
		let speed = super::read_speed(&service_tier?);
		if speed.is_none() {
			dropped.unread(|| "service_tier".to_string());
		}
		speed
	}

	fn read_message(
		index: usize,
		message: wire::RequestMessage,
		dropped: &mut Drops,
		history: &mut Vec<Item>,
	) {
		let location = Location {
			field: "messages",
			index,
			part: None,
			member: None,
		};
		let name_path = || format!("{location}.name");
		let kind = match message {
			wire::RequestMessage::System(wire::RequestSystemMessage { content, name }) => {
				if name.is_some() {
					dropped.unread(name_path);
				}
				let parts = match content {
					wire::RequestSystemMessageContent::Text(text) => vec![plain_part(location, text)],
					wire::RequestSystemMessageContent::Array(parts) => text_parts(
						location,
						parts
							.into_iter()
							.map(|wire::RequestSystemMessageContentPart::Text(text)| text),
					),
				};
				ItemKind::Message {
					role: Role::System,
					parts,
				}
			},
			wire::RequestMessage::Developer(wire::RequestDeveloperMessage { content, name }) => {
				if name.is_some() {
					dropped.unread(name_path);
				}
				let parts = match content {
					wire::RequestDeveloperMessageContent::Text(text) => vec![plain_part(location, text)],
					wire::RequestDeveloperMessageContent::Array(parts) => text_parts(
						location,
						parts
							.into_iter()
							.map(|wire::RequestDeveloperMessageContentPart::Text(text)| text),
					),
				};
				ItemKind::Message {
					role: Role::Developer,
					parts,
				}
			},
			wire::RequestMessage::User(wire::RequestUserMessage { content, name }) => {
				if name.is_some() {
					dropped.unread(name_path);
				}
				let parts = match content {
					wire::RequestUserMessageContent::Text(text) => vec![plain_part(location, text)],
					wire::RequestUserMessageContent::Array(parts) => {
						read_user_parts(location, parts, dropped)
					},
				};
				ItemKind::Message {
					role: Role::User,
					parts,
				}
			},
			wire::RequestMessage::Assistant(message) => {
				read_assistant(location, message, dropped, history);
				return;
			},
			wire::RequestMessage::Tool(wire::RequestToolMessage {
				content,
				tool_call_id,
			}) => ItemKind::ToolResult {
				call_id: tool_call_id,
				content: match content {
					wire::RequestToolMessageContent::Text(text) => ToolResultContent::Text(text),
					wire::RequestToolMessageContent::Array(parts) => ToolResultContent::Parts(
						parts
							.into_iter()
							.map(|wire::RequestToolMessageContentPart::Text(text)| {
								ToolResultPart::Text(read_text(text))
							})
							.collect(),
					),
				},
				is_error: None,
				cache: None,
			},
			// A legacy function result has no call to answer, so the model sees it as user text.
			wire::RequestMessage::Function(wire::RequestFunctionMessage { content, name: _ }) => {
				let Some(text) = content else {
					return;
				};
				ItemKind::Message {
					role: Role::User,
					parts: vec![plain_part(location, text)],
				}
			},
		};
		history.push(Item { location, kind });
	}

	/// Splits an assistant message into ordered items: reasoning, then text, then tool calls. A
	/// refusal is the assistant's own words, so it is read as text.
	fn read_assistant(
		location: Location,
		message: wire::RequestAssistantMessage,
		dropped: &mut Drops,
		history: &mut Vec<Item>,
	) {
		let wire::RequestAssistantMessage {
			content,
			refusal,
			name,
			audio,
			tool_calls,
			function_call,
			reasoning_content,
			reasoning_signature,
		} = message;
		for (field, present) in [
			("name", name.is_some()),
			("audio", audio.is_some()),
			("function_call", function_call.is_some()),
		] {
			if present {
				dropped.unread(|| format!("{location}.{field}"));
			}
		}

		let text = reasoning_content.unwrap_or_default();
		let signature = reasoning_signature.unwrap_or_default();
		if !text.is_empty() || !signature.is_empty() {
			history.push(Item {
				location: Location {
					member: Some("reasoning_content"),
					..location
				},
				kind: ItemKind::Reasoning { text, signature },
			});
		}

		let mut parts = match content {
			None => Vec::new(),
			Some(wire::RequestAssistantMessageContent::Text(text)) => vec![plain_part(location, text)],
			Some(wire::RequestAssistantMessageContent::Array(parts)) => {
				let parts = parts.into_iter().enumerate().map(|(index, part)| {
					let text = match part {
						wire::RequestAssistantMessageContentPart::Text(text) => read_text(text),
						wire::RequestAssistantMessageContentPart::Refusal(
							ChatCompletionRequestMessageContentPartRefusal { refusal },
						) => unmarked_text(refusal),
					};
					let location = Location {
						part: Some(index),
						..location
					};
					(location, Part::Text(text))
				});
				parts.collect()
			},
		};
		parts.extend(refusal.map(|refusal| plain_part(location, refusal)));
		if !parts.is_empty() {
			history.push(Item {
				location,
				kind: ItemKind::Message {
					role: Role::Assistant,
					parts,
				},
			});
		}

		for call in tool_calls.into_iter().flatten() {
			let (id, name, arguments) = match call {
				wire::MessageToolCalls::Function(call) => {
					// A Gemini thought signature rides in a reasoning item placed before its tool call.
					if let Some(signature) = call.thought_signature() {
						history.push(Item {
							location,
							kind: ItemKind::Reasoning {
								text: String::new(),
								signature: GeminiThoughtSignature::encode(&call.id, signature),
							},
						});
					}
					(call.id, call.function.name, call.function.arguments)
				},
				// A custom call carries free-form text, which stays as the call's arguments.
				wire::MessageToolCalls::Custom(call) => (call.id, call.custom.name, call.custom.input),
			};
			history.push(Item {
				location,
				kind: ItemKind::ToolCall {
					id,
					name,
					arguments,
					cache: None,
				},
			});
		}
	}

	fn read_user_parts(
		location: Location,
		parts: Vec<wire::RequestUserMessageContentPart>,
		dropped: &mut Drops,
	) -> Vec<(Location, Part)> {
		let mut out = Vec::with_capacity(parts.len());
		for (index, part) in parts.into_iter().enumerate() {
			let location = Location {
				part: Some(index),
				..location
			};
			let part = match part {
				wire::RequestUserMessageContentPart::Text(text) => Part::Text(read_text(text)),
				// A `data:` URL stays a URL here; a writer that needs inline bytes decodes it.
				wire::RequestUserMessageContentPart::ImageUrl(wire::RequestMessageContentPartImage {
					image_url: wire::ImageUrl { url, detail },
					prompt_cache_breakpoint,
				}) => Part::Image {
					source: Source::Url(url),
					detail: detail.map(read_image_detail),
					cache: prompt_cache_breakpoint.map(read_cache),
				},
				wire::RequestUserMessageContentPart::File(wire::RequestMessageContentPartFile {
					file: wire::FileObject {
						file_data,
						file_id,
						filename,
					},
					prompt_cache_breakpoint,
				}) => Part::File(File {
					data: file_data,
					id: file_id,
					url: None,
					filename,
					cache: prompt_cache_breakpoint.map(read_cache),
				}),
				wire::RequestUserMessageContentPart::InputAudio(_) => {
					dropped.unread(|| location.to_string());
					continue;
				},
			};
			out.push((location, part));
		}
		out
	}

	fn text_parts(
		location: Location,
		parts: impl Iterator<Item = wire::RequestMessageContentPartText>,
	) -> Vec<(Location, Part)> {
		parts
			.enumerate()
			.map(|(index, text)| {
				let location = Location {
					part: Some(index),
					..location
				};
				(location, Part::Text(read_text(text)))
			})
			.collect()
	}

	fn plain_part(location: Location, text: String) -> (Location, Part) {
		(location, Part::Text(unmarked_text(text)))
	}

	fn read_text(text: wire::RequestMessageContentPartText) -> TextPart {
		let wire::RequestMessageContentPartText {
			text,
			prompt_cache_breakpoint,
		} = text;
		TextPart {
			text,
			citations: None,
			cache: prompt_cache_breakpoint.map(read_cache),
		}
	}

	fn unmarked_text(text: String) -> TextPart {
		TextPart {
			text,
			citations: None,
			cache: None,
		}
	}

	fn read_cache(breakpoint: wire::PromptCacheBreakpointParam) -> CacheMark {
		CacheMark {
			ttl: breakpoint.ttl.map(|ttl| match serde_json::to_value(ttl) {
				Ok(Value::String(ttl)) => ttl,
				other => unreachable!("cache TTLs serialize as strings: {other:?}"),
			}),
		}
	}

	const fn read_image_detail(detail: async_openai::types::chat::ImageDetail) -> ImageDetail {
		use async_openai::types::chat::ImageDetail as Wire;
		match detail {
			Wire::Auto => ImageDetail::Auto,
			Wire::Low => ImageDetail::Low,
			Wire::High => ImageDetail::High,
			Wire::Original => ImageDetail::Original,
		}
	}

	const fn read_effort(effort: wire::ReasoningEffort) -> Effort {
		match effort {
			wire::ReasoningEffort::None => Effort::None,
			wire::ReasoningEffort::Minimal => Effort::Minimal,
			wire::ReasoningEffort::Low => Effort::Low,
			wire::ReasoningEffort::Medium => Effort::Medium,
			wire::ReasoningEffort::High => Effort::High,
			wire::ReasoningEffort::Xhigh => Effort::Xhigh,
			wire::ReasoningEffort::Max => Effort::Max,
		}
	}

	fn read_output_format(format: wire::ResponseFormat) -> Option<OutputFormat> {
		match format {
			wire::ResponseFormat::Text => None,
			wire::ResponseFormat::JsonObject => Some(OutputFormat::JsonObject),
			wire::ResponseFormat::JsonSchema {
				json_schema:
					wire::ResponseFormatJsonSchema {
						description,
						name,
						schema,
						strict,
					},
			} => Some(OutputFormat::JsonSchema {
				name: Some(name),
				description,
				schema,
				strict,
			}),
		}
	}

	fn read_tool(tool: wire::Tool) -> Result<Tool, AIError> {
		Ok(match tool {
			wire::Tool::Function(wire::FunctionTool {
				function:
					wire::FunctionObject {
						name,
						description,
						parameters,
						strict,
					},
			}) => Tool::Function {
				name,
				description,
				parameters,
				strict,
				cache: None,
			},
			wire::Tool::Custom(CustomToolChatCompletions {
				custom: CustomToolProperties {
					name,
					description,
					format,
				},
			}) => Tool::Custom {
				name,
				description,
				format: serde_json::to_value(format).map_err(AIError::RequestMarshal)?,
			},
		})
	}

	fn read_tool_choice(choice: wire::ToolChoiceOption, dropped: &mut Drops) -> Option<ToolChoice> {
		Some(match choice {
			wire::ToolChoiceOption::Mode(wire::ToolChoiceOptions::Auto) => ToolChoice::Auto,
			wire::ToolChoiceOption::Mode(wire::ToolChoiceOptions::Required) => ToolChoice::Required,
			wire::ToolChoiceOption::Mode(wire::ToolChoiceOptions::None) => ToolChoice::None,
			wire::ToolChoiceOption::Function(wire::NamedToolChoice {
				function: wire::FunctionName { name },
			})
			| wire::ToolChoiceOption::Custom(ChatCompletionNamedToolChoiceCustom {
				custom: CustomName { name },
			}) => ToolChoice::Tool(name),
			wire::ToolChoiceOption::AllowedTools(_) => {
				dropped.unread(|| "tool_choice".to_string());
				return None;
			},
		})
	}

	pub fn render(req: Request, dropped: &mut Drops) -> Result<wire::Request, AIError> {
		let w = RequestWriter {
			supports_cache: conversion::supports_prompt_cache_breakpoint(
				req.model.as_deref().unwrap_or_default(),
			),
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
				history,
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
				speed,
			} = req;

			let request_messages = self.messages(instructions, history)?;
			let tools = self.tools(tools, tool_choice.as_ref())?;
			let model_name = model.as_deref().unwrap_or_default();
			let tools_require_no_reasoning =
				!tools.is_empty() && conversion::chat_completions_tools_require_no_reasoning(model_name);
			let reasoning_effort = self.reasoning(model_name, reasoning, tools_require_no_reasoning);

			let max_completion_tokens = max_output_tokens
				.map(|tokens| {
					u32::try_from(tokens).map_err(|_| {
						AIError::UnsupportedConversion(strng::literal!(
							"max output tokens exceed completions max_completion_tokens range"
						))
					})
				})
				.transpose()?;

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
				model,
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
				service_tier: speed.map(wire::ServiceTier::from),
				..Default::default()
			})
		}

		fn messages(
			&mut self,
			instructions: Option<Instructions>,
			history: Vec<Item>,
		) -> Result<Vec<wire::RequestMessage>, AIError> {
			let mut out = Vec::with_capacity(usize::from(instructions.is_some()) + history.len());
			out.extend(instructions.map(|instructions| self.instructions(instructions)));
			let mut history = history.into_iter().peekable();
			while let Some(item) = history.next() {
				let side = item.kind.side();
				let mut turn = vec![item];
				while let Some(next) = history.next_if(|next| next.kind.side() == side) {
					turn.push(next);
				}
				match side {
					Side::User => self.user_turn(turn, &mut out),
					Side::Assistant => self.assistant_turn(turn, &mut out)?,
					Side::System => {
						for item in turn {
							self.system_message(item, &mut out);
						}
					},
				}
			}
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
								parameters,
								strict,
							},
						}));
					},
					Tool::Custom { name, .. } => {
						self.dropped.unsupported(|| format!("tools[{index}]"));
						dropped_names.push(name);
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

		/// Tool results become tool messages ahead of the user's own messages, so each follows the
		/// assistant turn that made the call.
		fn user_turn(&mut self, turn: Vec<Item>, out: &mut Vec<wire::RequestMessage>) {
			let mut messages = Vec::new();
			for Item { location, kind } in turn {
				match kind {
					ItemKind::Message { parts, .. } => messages.push(parts),
					ItemKind::ToolResult {
						call_id,
						content,
						is_error,
						cache,
					} => {
						if is_error.is_some() {
							self.dropped.unsupported(|| format!("{location}.is_error"));
						}
						out.push(wire::RequestMessage::Tool(wire::RequestToolMessage {
							content: self.tool_result(content, cache, || location.to_string()),
							tool_call_id: call_id,
						}));
					},
					ItemKind::Reasoning { .. }
					| ItemKind::RedactedReasoning { .. }
					| ItemKind::ToolCall { .. } => unreachable!("assistant items are not in a user turn"),
				}
			}
			for parts in messages {
				self.user_message(parts, out);
			}
		}

		fn user_message(&mut self, parts: Vec<(Location, Part)>, out: &mut Vec<wire::RequestMessage>) {
			let mut content = Vec::with_capacity(parts.len());
			for (location, part) in parts {
				let path = || location.to_string();
				match part {
					Part::Text(text) => {
						content.push(wire::RequestUserMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::Image { source, cache, .. } => {
						// OpenAI rejects cache breakpoints on image parts, though the schema has one.
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{location}.cache_control"));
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
					Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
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
			let mut dropped_non_text = false;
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
						dropped_non_text = true;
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
			if values.is_empty() && dropped_non_text {
				values.push(wire::RequestMessageContentPartText {
					text: "Non-text tool result content is unavailable to this model.".to_owned(),
					prompt_cache_breakpoint: None,
				});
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

		fn system_message(&mut self, item: Item, out: &mut Vec<wire::RequestMessage>) {
			let ItemKind::Message { parts, .. } = item.kind else {
				unreachable!("only messages are on the system side");
			};
			let mut content = Vec::with_capacity(parts.len());
			for (location, part) in parts {
				let path = || location.to_string();
				match part {
					Part::Text(text) => {
						content.push(wire::RequestSystemMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::Image { .. } | Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
				}
			}
			if !content.is_empty() {
				out.push(wire::RequestMessage::System(wire::RequestSystemMessage {
					content: wire::RequestSystemMessageContent::Array(content),
					name: None,
				}));
			}
		}

		/// One assistant message for the whole turn. Chat Completions carries one reasoning text per
		/// turn, so reasoning parts are joined.
		fn assistant_turn(
			&mut self,
			turn: Vec<Item>,
			out: &mut Vec<wire::RequestMessage>,
		) -> Result<(), AIError> {
			// Gemini thought signatures ride in reasoning parts and go back on their tool calls. They
			// are attached after the loop because a carrier may come after its call.
			let mut gemini_signatures = HashMap::new();
			let mut content = Vec::new();
			let mut tool_calls = Vec::new();
			let mut reasoning_content: Option<String> = None;
			let mut signatures = Vec::new();
			for Item { location, kind } in turn {
				let path = || location.to_string();
				match kind {
					ItemKind::Message { parts, .. } => {
						for (location, part) in parts {
							let path = || location.to_string();
							match part {
								Part::Text(text) => {
									content.push(wire::RequestAssistantMessageContentPart::Text(
										self.text(text, path),
									));
								},
								Part::Image { .. } | Part::Document(_) | Part::File(_) => {
									self.dropped.unsupported(path)
								},
							}
						}
					},
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						cache,
					} => {
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{location}.cache_control"));
						}
						tool_calls.push(wire::MessageToolCall {
							id,
							function: wire::FunctionCall { name, arguments },
							extra_content: None,
						});
					},
					ItemKind::Reasoning { text, signature } => {
						if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
							gemini_signatures.insert(carrier.call_id, (location, carrier.signature));
							continue;
						}
						match reasoning_content.as_mut() {
							Some(joined) => {
								joined.push_str("\n\n");
								joined.push_str(&text);
							},
							None => reasoning_content = Some(text),
						}
						signatures.push((location, signature));
					},
					// A redacted block holds nothing an OpenAI-compatible engine could replay.
					ItemKind::RedactedReasoning { .. } => self.dropped.unsupported(path),
					ItemKind::ToolResult { .. } => unreachable!("tool results are not in an assistant turn"),
				}
			}
			// A signature attests to one block, so it only survives a turn with exactly one.
			let reasoning_signature = match signatures.as_mut_slice() {
				[(_, signature)] if !signature.is_empty() => Some(std::mem::take(signature)),
				_ => {
					for (location, signature) in &signatures {
						if !signature.is_empty() {
							self.dropped.unsupported(|| format!("{location}.signature"));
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
				unmatched.sort_unstable_by_key(|(location, _)| (location.index, location.part));
				for (location, _) in unmatched {
					self.dropped.unsupported(|| location.to_string());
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
				OutputFormat::JsonObject => Self::JsonObject,
				OutputFormat::JsonSchema {
					name,
					description,
					schema,
					strict,
				} => Self::JsonSchema {
					json_schema: wire::ResponseFormatJsonSchema {
						description,
						name: name.unwrap_or_else(|| "structured_output".to_string()),
						schema,
						strict,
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
				Effort::None => Self::None,
				Effort::Minimal => Self::Minimal,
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
	use std::collections::HashMap;

	use agent_core::strng;
	use serde_json::{Map, Value};

	use super::{parse_usage, stop_reason};
	use crate::AIError;
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{Drops, Reply, ReplyPart, Speed, StopReason, Usage};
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

		let (speed, service_tier) = parse_service_tier(service_tier);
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

		for (idx, call) in message.tool_calls.into_iter().flatten().enumerate() {
			let path = || format!("choices[0].message.tool_calls[{idx}]");
			let wire::MessageToolCalls::Function(call) = call else {
				dropped.unread(path);
				continue;
			};
			let Some(arguments) = tool_input(&call.function.arguments) else {
				dropped.unread(path);
				continue;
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
			speed,
			service_tier,
			usage: usage.as_ref().map(parse_usage),
		})
	}

	fn tool_input(arguments: &str) -> Option<Map<String, Value>> {
		if arguments.trim().is_empty() {
			return Some(Map::new());
		}
		match serde_json::from_str::<Value>(arguments) {
			Ok(Value::Object(input)) => Some(input),
			Ok(Value::Null) => Some(Map::new()),
			_ => None,
		}
	}

	/// Writes a finished reply as a Chat Completions body with one choice. Chat Completions carries
	/// one text and one reasoning text, so several parts of each are joined.
	pub fn render(reply: Reply, dropped: &mut Drops) -> wire::Response {
		let Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
			service_tier,
		} = reply;
		let finish_reason = render_finish_reason(stop_reason, &parts, dropped);

		let mut content: Option<String> = None;
		let mut refusal: Option<String> = None;
		let mut reasoning_content: Option<String> = None;
		let mut signatures = Vec::new();
		// Gemini thought signatures ride in reasoning parts and go back on their tool calls.
		let mut gemini_signatures = HashMap::new();
		let mut tool_calls = Vec::new();
		for part in parts {
			match part {
				ReplyPart::Text { text, citations } => {
					if !citations.is_empty() {
						dropped.unsupported(|| "citations".to_string());
					}
					content.get_or_insert_default().push_str(&text);
				},
				ReplyPart::Refusal(text) => refusal.get_or_insert_default().push_str(&text),
				ReplyPart::Reasoning { text, signature } => {
					if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
						gemini_signatures.insert(carrier.call_id, carrier.signature);
						continue;
					}
					match reasoning_content.as_mut() {
						Some(joined) => {
							joined.push_str("\n\n");
							joined.push_str(&text);
						},
						None => reasoning_content = Some(text),
					}
					signatures.push(signature);
				},
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
				} => tool_calls.push(wire::MessageToolCall {
					id,
					function: wire::FunctionCall {
						name,
						arguments: arguments.to_string(),
					},
					extra_content: None,
				}),
			}
		}
		// A signature attests to one block, so it only survives a reply with exactly one.
		let reasoning_signature = match signatures.as_mut_slice() {
			[signature] if !signature.is_empty() => Some(std::mem::take(signature)),
			_ => {
				if signatures.iter().any(|signature| !signature.is_empty()) {
					dropped.unsupported(|| "reasoning signature".to_string());
				}
				None
			},
		};
		let tool_calls: Vec<_> = tool_calls
			.into_iter()
			.map(|mut call| {
				if let Some(signature) = gemini_signatures.remove(&call.id) {
					call.set_thought_signature(signature);
				}
				wire::MessageToolCalls::Function(call)
			})
			.collect();
		if !gemini_signatures.is_empty() {
			dropped.unsupported(|| "gemini thought signature".to_string());
		}

		let message = wire::ResponseMessage {
			content,
			refusal,
			tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
			reasoning_content,
			reasoning_signature,
			..wire::ResponseMessage::assistant()
		};
		wire::Response {
			id,
			choices: vec![wire::ChatChoice {
				rest: Value::default(),
				index: 0,
				message,
				finish_reason: Some(finish_reason),
				logprobs: None,
			}],
			// The reply carries no creation time, so it is the time of translation.
			created: u32::try_from(chrono::Utc::now().timestamp()).unwrap_or(u32::MAX),
			model,
			service_tier: render_service_tier(speed, service_tier),
			system_fingerprint: None,
			object: "chat.completion".to_string(),
			usage: usage.map(render_usage),
		}
	}

	/// A faster tier is the speed the reply was served with; any other is its capacity tier.
	fn parse_service_tier(tier: Option<wire::ServiceTier>) -> (Option<Speed>, Option<String>) {
		let Some(tier) = tier else {
			return (None, None);
		};
		match super::read_speed(&tier) {
			Some(speed) => (Some(speed), None),
			None => (None, Some(tier.into())),
		}
	}

	pub fn render_service_tier(
		speed: Option<Speed>,
		service_tier: Option<String>,
	) -> Option<wire::ServiceTier> {
		speed
			.map(wire::ServiceTier::from)
			.or_else(|| service_tier.map(wire::ServiceTier::from))
	}

	/// A completed turn with a tool call has its own finish reason. Chat Completions has no place
	/// for the stop sequence that matched or for running out of context.
	fn render_finish_reason(
		reason: StopReason,
		parts: &[ReplyPart],
		dropped: &mut Drops,
	) -> wire::FinishReason {
		match reason {
			StopReason::Completed
				if parts
					.iter()
					.any(|part| matches!(part, ReplyPart::ToolCall { .. })) =>
			{
				wire::FinishReason::ToolCalls
			},
			StopReason::Completed => wire::FinishReason::Stop,
			StopReason::StopSequence(_) => {
				dropped.unsupported(|| "stop_sequence".to_string());
				wire::FinishReason::Stop
			},
			StopReason::Length | StopReason::ContextWindow => wire::FinishReason::Length,
			StopReason::ContentFilter => wire::FinishReason::ContentFilter,
		}
	}

	/// Cache counts also go out under Anthropic's names, which some clients of this gateway read.
	fn render_usage(usage: Usage) -> wire::Usage {
		let Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			input_audio_tokens,
			output_audio_tokens,
		} = usage;
		let prompt_tokens_details =
			(cache_read_tokens.is_some() || cache_write_tokens.is_some() || input_audio_tokens.is_some())
				.then(|| wire::UsagePromptDetails {
					cached_tokens: cache_read_tokens,
					audio_tokens: input_audio_tokens,
					cache_write_tokens,
					..Default::default()
				});
		let completion_tokens_details =
			output_audio_tokens.map(|audio_tokens| wire::UsageCompletionDetails {
				audio_tokens: Some(audio_tokens),
				..Default::default()
			});
		wire::Usage {
			prompt_tokens: token_count(input_tokens),
			completion_tokens: token_count(output_tokens),
			total_tokens: token_count(input_tokens.saturating_add(output_tokens)),
			completion_tokens_details,
			prompt_tokens_details,
			cache_read_input_tokens: cache_read_tokens,
			cache_creation_input_tokens: cache_write_tokens,
		}
	}

	/// Chat Completions counts tokens as `u32`; a count past its range saturates.
	fn token_count(tokens: u64) -> u32 {
		u32::try_from(tokens).unwrap_or(u32::MAX)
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

impl From<Speed> for wire::ServiceTier {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast => wire::ServiceTier::Priority,
			Speed::Ultrafast => wire::ServiceTier::Ultrafast,
		}
	}
}

pub fn read_speed(tier: &wire::ServiceTier) -> Option<Speed> {
	match tier {
		wire::ServiceTier::Priority | wire::ServiceTier::Fast => Some(Speed::Fast),
		wire::ServiceTier::Ultrafast => Some(Speed::Ultrafast),
		wire::ServiceTier::Auto
		| wire::ServiceTier::Default
		| wire::ServiceTier::Flex
		| wire::ServiceTier::Scale
		| wire::ServiceTier::Unknown(_) => None,
	}
}
