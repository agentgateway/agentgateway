//! Chat Completions: reads and writes requests and replies.
//!
//! Many providers implement this format, so the translation stays provider-neutral
//! and applies provider-specific behavior through explicit model capability checks.

use serde_json::Value;

use crate::conversion::ir::{self, Speed};
use crate::types::completions::typed as completions;

pub mod request {
	use std::collections::{BTreeMap, HashMap};

	use agent_core::strng;
	use async_openai::types::chat::{
		ChatCompletionNamedToolChoiceCustom, ChatCompletionRequestMessageContentPartRefusal,
		CustomName, CustomToolChatCompletions, CustomToolProperties,
	};

	use crate::conversion::ir::{
		self, CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind,
		Location, OutputFormat, Part, ReadIntoIr, Reasoning, ReasoningField, ReasoningMode, Role, Side,
		Source, TextPart, Tool, ToolChoice, ToolResultContent, ToolResultPart, Turn, WriteFromIr,
		base64_data_url, keep_cache, turns,
	};
	use crate::conversion::{self, GeminiThoughtSignature, supports_prompt_cache_breakpoint};
	use crate::types::completions::typed as completions;
	use crate::{AIError, InputFormat, json, types};

	impl ReadIntoIr<ir::Request> for &types::completions::Request {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
			json::convert::<_, completions::Request>(self)
				.map_err(|err| AIError::RequestParsing(InputFormat::Completions, err))?
				.into_ir(dropped)
		}
	}

	impl ReadIntoIr<ir::Request> for completions::Request {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		/// A leading system message becomes instructions.
		/// Later system messages and all developer messages stay in history.
		fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
			let mut reader = Reader { dropped };
			let Self {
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

				#[expect(deprecated, reason = "fallback when max_completion_tokens is absent")]
				max_tokens,
				#[expect(deprecated, reason = "report drops of the predecessor to tool_choice")]
				function_call,
				#[expect(deprecated, reason = "report drops of the predecessor to tools")]
				functions,

				// Set only by the gateway itself.
				vendor_extensions,
			} = self;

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
					reader.dropped.unread(field);
				}
			}

			let (instructions, history) = reader.read_messages(messages);
			let max_output_tokens = max_completion_tokens
				.or(max_tokens)
				.map(|tokens| tokens as usize);
			let stop_sequences = match stop {
				None => Vec::new(),
				Some(completions::Stop::String(sequence)) => vec![sequence],
				Some(completions::Stop::StringArray(sequences)) => sequences,
			};
			let tools = tools
				.into_iter()
				.flatten()
				.map(read_tool)
				.collect::<Result<_, _>>()?;

			Ok(ir::Request {
				model,
				max_output_tokens,
				instructions,
				history,
				temperature,
				top_p,
				top_k: vendor_extensions.top_k,
				stop_sequences,
				stream: stream.unwrap_or_default(),
				speed: service_tier.as_ref().and_then(super::read_speed),
				service_tier: service_tier.map(|tier| tier.as_str().to_string()),
				reasoning: read_reasoning(reasoning_effort, vendor_extensions.thinking_budget_tokens),
				output_format: response_format.and_then(read_output_format),
				tools,
				tool_choice: tool_choice.and_then(|choice| reader.read_tool_choice(choice)),
				parallel_tool_calls,
				user_id: user,
				metadata: BTreeMap::new(),
				cache: None,
			})
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
	}

	impl Reader<'_> {
		fn read_messages(
			&mut self,
			messages: Vec<completions::RequestMessage>,
		) -> (Option<Instructions>, Vec<Item>) {
			let mut messages = messages.into_iter().enumerate().peekable();
			let instructions = messages
				.next_if(|(_, message)| matches!(message, completions::RequestMessage::System(_)))
				.map(|(index, message)| {
					let completions::RequestMessage::System(completions::RequestSystemMessage {
						content,
						name,
					}) = message
					else {
						unreachable!("only a system message is taken as instructions");
					};
					if name.is_some() {
						self.dropped.unread(|| format!("messages[{index}].name"));
					}
					match content {
						completions::RequestSystemMessageContent::Text(text) => Instructions::Text(text),
						completions::RequestSystemMessageContent::Array(parts) => Instructions::Parts(
							parts
								.into_iter()
								.map(|completions::RequestSystemMessageContentPart::Text(text)| text.into())
								.collect(),
						),
					}
				});
			let mut history = Vec::with_capacity(messages.len());
			for (index, message) in messages {
				self.read_message(index, message, &mut history);
			}
			(instructions, history)
		}

		fn read_message(
			&mut self,
			index: usize,
			message: completions::RequestMessage,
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
				completions::RequestMessage::System(completions::RequestSystemMessage {
					content,
					name,
				}) => {
					if name.is_some() {
						self.dropped.unread(name_path);
					}
					let (parts, plain) = match content {
						completions::RequestSystemMessageContent::Text(text) => {
							(vec![plain_part(location, text)], true)
						},
						completions::RequestSystemMessageContent::Array(parts) => (
							text_parts(
								location,
								parts
									.into_iter()
									.map(|completions::RequestSystemMessageContentPart::Text(text)| text),
							),
							false,
						),
					};
					ItemKind::Message {
						role: Role::System,
						parts,
						plain,
					}
				},
				completions::RequestMessage::Developer(completions::RequestDeveloperMessage {
					content,
					name,
				}) => {
					if name.is_some() {
						self.dropped.unread(name_path);
					}
					let (parts, plain) = match content {
						completions::RequestDeveloperMessageContent::Text(text) => {
							(vec![plain_part(location, text)], true)
						},
						completions::RequestDeveloperMessageContent::Array(parts) => (
							text_parts(
								location,
								parts
									.into_iter()
									.map(|completions::RequestDeveloperMessageContentPart::Text(text)| text),
							),
							false,
						),
					};
					ItemKind::Message {
						role: Role::Developer,
						parts,
						plain,
					}
				},
				completions::RequestMessage::User(completions::RequestUserMessage { content, name }) => {
					if name.is_some() {
						self.dropped.unread(name_path);
					}
					let (parts, plain) = match content {
						completions::RequestUserMessageContent::Text(text) => {
							(vec![plain_part(location, text)], true)
						},
						completions::RequestUserMessageContent::Array(parts) => {
							(self.read_user_parts(location, parts), false)
						},
					};
					ItemKind::Message {
						role: Role::User,
						parts,
						plain,
					}
				},
				completions::RequestMessage::Assistant(message) => {
					self.read_assistant(location, message, history);
					return;
				},
				completions::RequestMessage::Tool(completions::RequestToolMessage {
					content,
					tool_call_id,
				}) => ItemKind::ToolResult {
					call_id: tool_call_id,
					content: match content {
						completions::RequestToolMessageContent::Text(text) => ToolResultContent::Text(text),
						completions::RequestToolMessageContent::Array(parts) => ToolResultContent::Parts(
							parts
								.into_iter()
								.map(|completions::RequestToolMessageContentPart::Text(text)| {
									ToolResultPart::Text(text.into())
								})
								.collect(),
						),
					},
					is_error: None,
					cache: None,
				},
				// A legacy function result has no call to answer, so the model sees it as user text.
				completions::RequestMessage::Function(completions::RequestFunctionMessage {
					content,
					name: _,
				}) => {
					let Some(text) = content else {
						return;
					};
					ItemKind::Message {
						role: Role::User,
						parts: vec![plain_part(location, text)],
						plain: true,
					}
				},
			};
			history.push(Item { location, kind });
		}

		/// Splits an assistant message into ordered items: reasoning, then text, then tool calls. A
		/// refusal is the assistant's own words, so it is read as text.
		fn read_assistant(
			&mut self,
			location: Location,
			message: completions::RequestAssistantMessage,
			history: &mut Vec<Item>,
		) {
			let completions::RequestAssistantMessage {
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
					self.dropped.unread(|| format!("{location}.{field}"));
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

			let plain = matches!(
				content,
				Some(completions::RequestAssistantMessageContent::Text(_))
			) && refusal.is_none();
			let mut parts = match content {
				None => Vec::new(),
				Some(completions::RequestAssistantMessageContent::Text(text)) => {
					vec![plain_part(location, text)]
				},
				Some(completions::RequestAssistantMessageContent::Array(parts)) => {
					let parts = parts.into_iter().enumerate().map(|(index, part)| {
						let text = match part {
							completions::RequestAssistantMessageContentPart::Text(text) => text.into(),
							completions::RequestAssistantMessageContentPart::Refusal(
								ChatCompletionRequestMessageContentPartRefusal { refusal },
							) => refusal.into(),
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
						plain,
					},
				});
			}

			for call in tool_calls.into_iter().flatten() {
				let (id, name, arguments, custom) = match call {
					completions::MessageToolCalls::Function(call) => {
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
						(call.id, call.function.name, call.function.arguments, false)
					},
					completions::MessageToolCalls::Custom(call) => {
						(call.id, call.custom.name, call.custom.input, true)
					},
				};
				history.push(Item {
					location,
					kind: ItemKind::ToolCall {
						id,
						name,
						arguments,
						custom,
						cache: None,
					},
				});
			}
		}

		fn read_user_parts(
			&mut self,
			location: Location,
			parts: Vec<completions::RequestUserMessageContentPart>,
		) -> Vec<(Location, Part)> {
			let mut out = Vec::with_capacity(parts.len());
			for (index, part) in parts.into_iter().enumerate() {
				let location = Location {
					part: Some(index),
					..location
				};
				let part = match part {
					completions::RequestUserMessageContentPart::Text(text) => Part::Text(text.into()),
					// A `data:` URL stays a URL here; a writer that needs inline bytes decodes it.
					completions::RequestUserMessageContentPart::ImageUrl(
						completions::RequestMessageContentPartImage {
							image_url: completions::ImageUrl { url, detail },
							prompt_cache_breakpoint,
						},
					) => Part::Image {
						source: Source::Url(url),
						detail: detail.map(ImageDetail::from),
						cache: prompt_cache_breakpoint.map(CacheMark::from),
					},
					completions::RequestUserMessageContentPart::File(
						completions::RequestMessageContentPartFile {
							file:
								completions::FileObject {
									file_data,
									file_id,
									filename,
								},
							prompt_cache_breakpoint,
						},
					) => Part::File(File {
						data: file_data,
						id: file_id,
						url: None,
						filename,
						cache: prompt_cache_breakpoint.map(CacheMark::from),
					}),
					completions::RequestUserMessageContentPart::InputAudio(_) => {
						self.dropped.unread(|| location.to_string());
						continue;
					},
				};
				out.push((location, part));
			}
			out
		}

		fn read_tool_choice(&mut self, choice: completions::ToolChoiceOption) -> Option<ToolChoice> {
			Some(match choice {
				completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Auto) => {
					ToolChoice::Auto
				},
				completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Required) => {
					ToolChoice::Required
				},
				completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::None) => {
					ToolChoice::None
				},
				completions::ToolChoiceOption::Function(completions::NamedToolChoice {
					function: completions::FunctionName { name },
				}) => ToolChoice::Tool(name),
				completions::ToolChoiceOption::Custom(ChatCompletionNamedToolChoiceCustom {
					custom: CustomName { name },
				}) => ToolChoice::Custom(name),
				completions::ToolChoiceOption::AllowedTools(_) => {
					self.dropped.unread("tool_choice");
					return None;
				},
			})
		}
	}

	fn text_parts(
		location: Location,
		parts: impl Iterator<Item = completions::RequestMessageContentPartText>,
	) -> Vec<(Location, Part)> {
		parts
			.enumerate()
			.map(|(index, text)| {
				let location = Location {
					part: Some(index),
					..location
				};
				(location, Part::Text(text.into()))
			})
			.collect()
	}

	fn plain_part(location: Location, text: String) -> (Location, Part) {
		(location, Part::Text(text.into()))
	}

	/// Chat Completions asks the model to reason at an effort. A token budget comes only from the
	/// gateway itself, and the effort then stands in for the budget where a destination takes none.
	fn read_reasoning(
		effort: Option<completions::ReasoningEffort>,
		budget_tokens: Option<u64>,
	) -> Reasoning {
		let effort = effort.map(|effort| ReasoningField::new(effort.into(), "reasoning_effort"));
		match (budget_tokens, effort) {
			(Some(tokens), effort) => Reasoning {
				mode: Some(ReasoningField::new(
					ReasoningMode::Budget {
						tokens: ReasoningField::new(tokens, "thinking_budget_tokens"),
						fallback_effort: effort.as_ref().map_or_else(
							|| types::anthropic_effort_for_thinking_budget(tokens).into(),
							|effort| effort.value,
						),
					},
					"thinking_budget_tokens",
				)),
				effort,
				display: None,
			},
			(None, Some(effort)) => Reasoning {
				mode: Some(ReasoningField::new(ReasoningMode::Effort, effort.path)),
				effort: Some(effort),
				display: None,
			},
			(None, None) => Reasoning::default(),
		}
	}

	fn read_output_format(format: completions::ResponseFormat) -> Option<OutputFormat> {
		match format {
			completions::ResponseFormat::Text => None,
			completions::ResponseFormat::JsonObject => Some(OutputFormat::JsonObject),
			completions::ResponseFormat::JsonSchema {
				json_schema:
					completions::ResponseFormatJsonSchema {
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

	fn read_tool(tool: completions::Tool) -> Result<Tool, AIError> {
		Ok(match tool {
			completions::Tool::Function(completions::FunctionTool {
				function:
					completions::FunctionObject {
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
			completions::Tool::Custom(CustomToolChatCompletions {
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

	#[derive(Debug, Clone, Copy, Default)]
	pub struct RequestOptions {
		/// Bypass model and part restrictions on cache breakpoints.
		pub keep_cache_breakpoints: bool,
		pub separate_assistant_messages: bool,
		/// Bypass model and tool-use restrictions on reasoning effort.
		pub keep_reasoning_effort: bool,
	}

	impl WriteFromIr<ir::Request> for completions::Request {
		type Context<'a> = (RequestOptions, &'a mut Drops);
		type Error = AIError;

		/// Instructions become a leading system message, preserving plain text or separate parts.
		fn from_ir(
			req: ir::Request,
			(options, dropped): Self::Context<'_>,
		) -> Result<Self, Self::Error> {
			let mut writer = Writer {
				dropped,
				supports_cache: options.keep_cache_breakpoints
					|| supports_prompt_cache_breakpoint(req.model.as_deref().unwrap_or_default()),
				keep_cache_breakpoints: options.keep_cache_breakpoints,
				separate_assistant_messages: options.separate_assistant_messages,
				keep_reasoning_effort: options.keep_reasoning_effort,
			};
			let ir::Request {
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
				user_id,
				metadata,
				tools,
				tool_choice,
				parallel_tool_calls,
				top_k,
				cache,
				speed,
				service_tier,
			} = req;

			let request_messages = writer.messages(instructions, history)?;
			let tools = writer.tools(tools, tool_choice.as_ref())?;
			let model_name = model.as_deref().unwrap_or_default();
			let tools_require_no_reasoning = !writer.keep_reasoning_effort
				&& !tools.is_empty()
				&& conversion::chat_completions_tools_require_no_reasoning(model_name);
			let reasoning_effort = writer.reasoning(model_name, reasoning, tools_require_no_reasoning);

			for key in metadata.keys() {
				writer.dropped.unsupported(|| format!("metadata.{key}"));
			}

			let max_completion_tokens = max_output_tokens
				.map(|tokens| {
					u32::try_from(tokens).map_err(|_| {
						AIError::UnsupportedConversion(strng::literal!(
							"max output tokens exceed completions max_completion_tokens range"
						))
					})
				})
				.transpose()?;

			// OpenAI rejects `tool_choice` and `parallel_tool_calls` without tools. A choice that
			// requires a tool is still sent, so the provider reports the error.
			let (tool_choice, parallel_tool_calls) = if tools.is_empty() {
				let tool_choice = match tool_choice {
					Some(ToolChoice::Auto | ToolChoice::None) => {
						writer.dropped.unsupported("tool_choice");
						None
					},
					choice => choice,
				};
				if parallel_tool_calls.is_some() {
					writer
						.dropped
						.unsupported("tool_choice.disable_parallel_tool_use");
				}
				(tool_choice, None)
			} else {
				(tool_choice, parallel_tool_calls)
			};

			if top_k.is_some() {
				writer.dropped.unsupported("top_k");
			}
			if cache.is_some() {
				writer.dropped.unsupported("cache_control");
			}

			Ok(Self {
				model,
				messages: request_messages,
				temperature,
				top_p,
				max_completion_tokens,
				user: user_id,
				stop: (!stop_sequences.is_empty())
					.then_some(completions::Stop::StringArray(stop_sequences)),
				stream: Some(stream),
				stream_options: stream.then_some(completions::StreamOptions {
					include_usage: Some(true),
					include_obfuscation: None,
				}),
				reasoning_effort,
				response_format: output_format.map(Into::into),
				tools: (!tools.is_empty()).then_some(tools),
				tool_choice: tool_choice.map(Into::into),
				parallel_tool_calls,
				service_tier: service_tier
					.map(completions::ServiceTier::from)
					.or_else(|| speed.map(completions::ServiceTier::from)),
				..Self::default()
			})
		}
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
		supports_cache: bool,
		keep_cache_breakpoints: bool,
		separate_assistant_messages: bool,
		keep_reasoning_effort: bool,
	}

	impl Writer<'_> {
		fn messages(
			&mut self,
			instructions: Option<Instructions>,
			history: Vec<Item>,
		) -> Result<Vec<completions::RequestMessage>, AIError> {
			let mut out = Vec::with_capacity(usize::from(instructions.is_some()) + history.len());
			out.extend(instructions.map(|instructions| self.instructions(instructions)));
			// TODO(mk): Preserve Gemini call signatures across intervening user turns.
			for Turn { side, items } in turns(history) {
				match side {
					Side::User => self.user_turn(items, &mut out)?,
					Side::Assistant if self.separate_assistant_messages => {
						for items in separate_messages(items) {
							self.assistant_turn(items, &mut out);
						}
					},
					Side::Assistant => self.assistant_turn(items, &mut out),
					Side::System => {
						for item in items {
							self.system_message(item, &mut out);
						}
					},
				}
			}
			Ok(out)
		}

		/// Keeps the client's shape: a string stays a string, blocks stay separate parts.
		fn instructions(&mut self, instructions: Instructions) -> completions::RequestMessage {
			let content = match instructions {
				Instructions::Text(text) => completions::RequestSystemMessageContent::Text(text),
				Instructions::Parts(parts) => completions::RequestSystemMessageContent::Array(
					parts
						.into_iter()
						.enumerate()
						.map(|(index, part)| {
							completions::RequestSystemMessageContentPart::Text(
								self.text(part, || format!("system[{index}]")),
							)
						})
						.collect(),
				),
			};
			completions::RequestMessage::System(completions::RequestSystemMessage {
				content,
				name: None,
			})
		}

		fn reasoning(
			&mut self,
			model: &str,
			reasoning: Reasoning,
			tools_require_no_reasoning: bool,
		) -> Option<completions::ReasoningEffort> {
			let effort = self.reasoning_effort(model, reasoning);
			if tools_require_no_reasoning {
				if let Some(effort) = effort {
					self.dropped.unsupported(effort.path);
				}
				Some(completions::ReasoningEffort::None)
			} else {
				effort.map(|effort| effort.value.into())
			}
		}

		/// Chat Completions takes only an effort:
		/// a budget uses its fallback, adaptive defaults to `high`.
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
				None
				| Some(ReasoningField {
					value: ReasoningMode::Effort,
					..
				}) => effort,
				Some(ReasoningField {
					value: ReasoningMode::Off | ReasoningMode::BetweenTools,
					..
				}) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(effort.path);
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
						self.dropped.unsupported(tokens.path);
					}
					Some(effort.unwrap_or_else(|| ReasoningField::new(*fallback_effort, tokens.path)))
				},
			};
			if !self.keep_reasoning_effort && !conversion::supports_reasoning_effort(model) {
				// The display belongs to the mode, so it needs no drop of its own. An effort mode is
				// dropped with its effort.
				if let Some(mode) = mode.filter(|mode| mode.value != ReasoningMode::Effort) {
					self.dropped.unsupported(mode.path);
				}
				if let Some(effort) = effort {
					self.dropped.unsupported(effort.path);
				}
				return None;
			}
			if let Some(display) = display {
				self.dropped.unsupported(display.path);
			}
			rendered
		}

		fn tools(
			&mut self,
			tools: Vec<Tool>,
			choice: Option<&ToolChoice>,
		) -> Result<Vec<completions::Tool>, AIError> {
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
						out.push(completions::Tool::Function(completions::FunctionTool {
							function: completions::FunctionObject {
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
			// Leave undeclared names to the provider. A surviving function can share a dropped tool's name.
			let forced_tool_dropped = match choice {
				Some(ToolChoice::Tool(name)) => {
					dropped_names.contains(name)
						&& !out.iter().any(
							|tool| matches!(tool, completions::Tool::Function(tool) if tool.function.name == *name),
						)
				},
				Some(ToolChoice::Custom(_)) => true,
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
		fn user_turn(
			&mut self,
			turn: Vec<Item>,
			out: &mut Vec<completions::RequestMessage>,
		) -> Result<(), AIError> {
			let mut messages = Vec::new();
			for Item { location, kind } in turn {
				match kind {
					ItemKind::Message { parts, plain, .. } => messages.push((parts, plain)),
					ItemKind::ToolResult {
						call_id,
						content,
						is_error,
						cache,
					} => {
						if is_error.is_some() {
							self.dropped.unsupported(|| format!("{location}.is_error"));
						}
						out.push(completions::RequestMessage::Tool(
							completions::RequestToolMessage {
								content: self.tool_result(content, cache, || location.to_string()),
								tool_call_id: call_id,
							},
						));
					},
					ItemKind::Reasoning { .. }
					| ItemKind::RedactedReasoning { .. }
					| ItemKind::ToolCall { .. } => unreachable!("assistant items are not in a user turn"),
				}
			}
			for (parts, plain) in messages {
				self.user_message(parts, plain, out)?;
			}
			Ok(())
		}

		fn user_message(
			&mut self,
			parts: Vec<(Location, Part)>,
			plain: bool,
			out: &mut Vec<completions::RequestMessage>,
		) -> Result<(), AIError> {
			if let Some(text) = plain_text(plain, &parts) {
				out.push(completions::RequestMessage::User(
					completions::RequestUserMessage {
						content: completions::RequestUserMessageContent::Text(text),
						name: None,
					},
				));
				return Ok(());
			}
			let mut content = Vec::with_capacity(parts.len());
			for (location, part) in parts {
				let path = || location.to_string();
				match part {
					Part::Text(text) => {
						content.push(completions::RequestUserMessageContentPart::Text(
							self.text(text, path),
						));
					},
					Part::Image {
						source,
						detail,
						cache,
					} => {
						// OpenAI rejects cache breakpoints on image parts, though the schema has one.
						let prompt_cache_breakpoint = if self.keep_cache_breakpoints {
							self.breakpoint(cache, || format!("{location}.cache_control"))
						} else {
							if cache.is_some() {
								self
									.dropped
									.unsupported(|| format!("{location}.cache_control"));
							}
							None
						};
						match image_url(source) {
							Some(url) => content.push(completions::RequestUserMessageContentPart::ImageUrl(
								completions::RequestMessageContentPartImage {
									image_url: completions::ImageUrl {
										url,
										detail: detail.map(Into::into),
									},
									prompt_cache_breakpoint,
								},
							)),
							None => self.dropped.unsupported(path),
						}
					},
					Part::Document(_) => self.dropped.unsupported(path),
					Part::File(file) => {
						let part = self.file(file, path)?;
						content.push(completions::RequestUserMessageContentPart::File(part));
					},
					Part::Unread { .. } => {},
				}
			}
			// TODO(mk): Preserve empty user messages on the Responses route.
			if !content.is_empty() {
				out.push(completions::RequestMessage::User(
					completions::RequestUserMessage {
						content: completions::RequestUserMessageContent::Array(content),
						name: None,
					},
				));
			}
			Ok(())
		}

		fn file(
			&mut self,
			file: File,
			path: impl FnOnce() -> String,
		) -> Result<completions::RequestMessageContentPartFile, AIError> {
			let File {
				data,
				id,
				url,
				filename,
				cache,
			} = file;
			let data = data
				.filter(|data| !data.is_empty())
				.or_else(|| url.filter(|url| url.starts_with("data:")));
			let id = id.filter(|id| !id.is_empty());
			if data.is_none() && id.is_none() {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"input_file requires file_data, file_id, or a data URL in file_url for completions"
				)));
			}
			Ok(completions::RequestMessageContentPartFile {
				file: completions::FileObject {
					file_data: data,
					file_id: id,
					filename,
				},
				prompt_cache_breakpoint: self.breakpoint(cache, path),
			})
		}

		/// A string result stays a string unless it keeps a cache mark. Media and unread parts are
		/// not sent, but a cache mark on one of them moves to the last text part.
		fn tool_result(
			&mut self,
			content: ToolResultContent,
			cache: Option<CacheMark>,
			path: impl Fn() -> String,
		) -> completions::RequestToolMessageContent {
			let mut trailing = keep_cache(cache, self.supports_cache, self.dropped, &path);
			let parts = match content {
				ToolResultContent::Text(text) if !trailing => {
					return completions::RequestToolMessageContent::Text(text);
				},
				ToolResultContent::Text(text) => {
					return completions::RequestToolMessageContent::Array(vec![
						completions::RequestToolMessageContentPart::Text(
							completions::RequestMessageContentPartText {
								text,
								prompt_cache_breakpoint: Some(completions::PromptCacheBreakpointParam {
									mode: completions::PromptCacheBreakpointParamMode::Explicit,
									ttl: None,
								}),
							},
						),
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
						values.push(completions::RequestMessageContentPartText {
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
				let breakpoint = Some(completions::PromptCacheBreakpointParam {
					mode: completions::PromptCacheBreakpointParamMode::Explicit,
					ttl: None,
				});
				match values.last_mut() {
					Some(last) => last.prompt_cache_breakpoint = breakpoint,
					None => values.push(completions::RequestMessageContentPartText {
						text: String::new(),
						prompt_cache_breakpoint: breakpoint,
					}),
				}
			}
			completions::RequestToolMessageContent::Array(
				values
					.into_iter()
					.map(completions::RequestToolMessageContentPart::Text)
					.collect(),
			)
		}

		fn system_message(&mut self, item: Item, out: &mut Vec<completions::RequestMessage>) {
			let ItemKind::Message { role, parts, plain } = item.kind else {
				unreachable!("only messages are on the system side");
			};
			let text = plain_text(plain, &parts);
			let mut content = Vec::with_capacity(parts.len());
			if text.is_none() {
				for (location, part) in parts {
					let path = || location.to_string();
					match part {
						Part::Text(text) => content.push(self.text(text, path)),
						Part::Image { .. } | Part::Document(_) | Part::File(_) => {
							self.dropped.unsupported(path);
						},
						Part::Unread { .. } => {},
					}
				}
				if content.is_empty() {
					return;
				}
			}
			let message = match role {
				Role::Developer => {
					completions::RequestMessage::Developer(completions::RequestDeveloperMessage {
						content: match text {
							Some(text) => completions::RequestDeveloperMessageContent::Text(text),
							None => completions::RequestDeveloperMessageContent::Array(
								content
									.into_iter()
									.map(completions::RequestDeveloperMessageContentPart::Text)
									.collect(),
							),
						},
						name: None,
					})
				},
				Role::System => completions::RequestMessage::System(completions::RequestSystemMessage {
					content: match text {
						Some(text) => completions::RequestSystemMessageContent::Text(text),
						None => completions::RequestSystemMessageContent::Array(
							content
								.into_iter()
								.map(completions::RequestSystemMessageContentPart::Text)
								.collect(),
						),
					},
					name: None,
				}),
				Role::User | Role::Assistant => unreachable!("only system and developer turns are here"),
			};
			out.push(message);
		}

		/// One assistant message for the whole turn. Chat Completions carries one reasoning text per
		/// turn, so reasoning parts are joined.
		fn assistant_turn(&mut self, turn: Vec<Item>, out: &mut Vec<completions::RequestMessage>) {
			// Gemini thought signatures ride in reasoning parts and go back on their tool calls. They
			// are attached after the loop because a carrier may come after its call.
			let mut gemini_signatures = HashMap::new();
			let mut content = Vec::new();
			let mut tool_calls = Vec::new();
			let mut reasoning_content: Option<String> = None;
			let mut signatures = Vec::new();
			let mut plain_content = None;
			let message_count = turn
				.iter()
				.filter(|item| matches!(item.kind, ItemKind::Message { .. }))
				.count();
			for Item { location, kind } in turn {
				let path = || location.to_string();
				match kind {
					ItemKind::Message { parts, plain, .. } => {
						if message_count == 1
							&& let Some(text) = plain_text(plain, &parts)
						{
							plain_content = Some(text);
							continue;
						}
						for (location, part) in parts {
							let path = || location.to_string();
							match part {
								Part::Text(text) => {
									content.push(completions::RequestAssistantMessageContentPart::Text(
										self.text(text, path),
									));
								},
								Part::Image { .. } | Part::Document(_) | Part::File(_) => {
									self.dropped.unsupported(path);
								},
								Part::Unread { .. } => {},
							}
						}
					},
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						custom,
						cache,
					} => {
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{location}.cache_control"));
						}
						// A custom call goes out as a function call, whose arguments must be JSON.
						let arguments = if custom {
							serde_json::Value::String(arguments).to_string()
						} else {
							arguments
						};
						tool_calls.push(completions::MessageToolCall {
							id,
							function: completions::FunctionCall { name, arguments },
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
					completions::MessageToolCalls::Function(call)
				})
				.collect();
			if !gemini_signatures.is_empty() {
				let mut unmatched = gemini_signatures.into_values().collect::<Vec<_>>();
				unmatched.sort_unstable_by_key(|(location, _)| (location.index, location.part));
				for (location, _) in unmatched {
					self.dropped.unsupported(|| location.to_string());
				}
			}
			let content = match plain_content {
				Some(text) => Some(completions::RequestAssistantMessageContent::Text(text)),
				None => (!content.is_empty())
					.then_some(completions::RequestAssistantMessageContent::Array(content)),
			};
			if content.is_none() && tool_calls.is_empty() && reasoning_content.is_none() {
				return;
			}
			out.push(completions::RequestMessage::Assistant(
				completions::RequestAssistantMessage {
					content,
					tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
					reasoning_content,
					reasoning_signature,
					..Default::default()
				},
			));
		}

		fn text(
			&mut self,
			part: TextPart,
			path: impl Fn() -> String,
		) -> completions::RequestMessageContentPartText {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if citations.is_some() {
				self.dropped.unsupported(|| format!("{}.citations", path()));
			}
			completions::RequestMessageContentPartText {
				text,
				prompt_cache_breakpoint: self.breakpoint(cache, path),
			}
		}

		fn breakpoint(
			&mut self,
			cache: Option<CacheMark>,
			path: impl FnOnce() -> String,
		) -> Option<completions::PromptCacheBreakpointParam> {
			keep_cache(cache, self.supports_cache, self.dropped, path).then_some(
				completions::PromptCacheBreakpointParam {
					mode: completions::PromptCacheBreakpointParamMode::Explicit,
					ttl: None,
				},
			)
		}
	}

	/// Responses reasoning belongs with the following message. Gemini signatures belong with
	/// their matching calls, even when they appear elsewhere in the turn.
	fn separate_messages(items: Vec<Item>) -> Vec<Vec<Item>> {
		let mut carriers: HashMap<String, Vec<Item>> = HashMap::new();
		let mut rest = Vec::with_capacity(items.len());
		for item in items {
			match &item.kind {
				ItemKind::Reasoning { signature, .. } => match GeminiThoughtSignature::decode(signature) {
					Some(carrier) => carriers.entry(carrier.call_id).or_default().push(item),
					None => rest.push(item),
				},
				_ => rest.push(item),
			}
		}
		let mut groups: Vec<Vec<Item>> = Vec::new();
		let mut joins_previous = false;
		for item in rest {
			let message = matches!(item.kind, ItemKind::Message { .. });
			let after_reasoning = message
				&& joins_previous
				&& groups.last().is_some_and(|group| {
					group
						.iter()
						.all(|item| matches!(item.kind, ItemKind::Reasoning { .. }))
				});
			if (message && !after_reasoning) || !joins_previous {
				groups.push(Vec::new());
			}
			let group = groups.last_mut().expect("a group was just pushed");
			if let ItemKind::ToolCall { id, .. } = &item.kind
				&& let Some(carriers) = carriers.get_mut(id)
				&& !carriers.is_empty()
			{
				group.push(carriers.remove(0));
			}
			group.push(item);
			joins_previous = !message;
		}
		// Keep unmatched signatures so the writer can report each drop.
		let mut unmatched: Vec<_> = carriers.into_values().flatten().collect();
		unmatched.sort_unstable_by_key(|item| (item.location.index, item.location.part));
		groups.extend(unmatched.into_iter().map(|item| vec![item]));
		groups
	}

	fn plain_text(plain: bool, parts: &[(Location, Part)]) -> Option<String> {
		match parts {
			[
				(
					_,
					Part::Text(TextPart {
						text,
						citations: None,
						cache: None,
					}),
				),
			] if plain => Some(text.clone()),
			_ => None,
		}
	}

	fn image_url(source: Source) -> Option<String> {
		match source {
			Source::Base64 { media_type, data } => Some(base64_data_url(&media_type, &data)),
			Source::Url(url) => Some(url),
			Source::File(_) | Source::Text(_) | Source::Other(_) | Source::Incomplete(_) => None,
		}
	}
}

pub mod reply {
	use std::collections::HashMap;

	use agent_core::strng;
	use serde_json::Value;

	use super::stop_reason;
	use crate::AIError;
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{
		self, Drops, ReadIntoIr, ReplyPart, Speed, StopReason, ToolArguments, Usage, WriteFromIr,
	};
	use crate::types::completions::typed as completions;

	impl ReadIntoIr<ir::Reply> for completions::Response {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		/// Converts a buffered Chat Completions reply to the IR.
		///
		/// The first choice becomes the reply. Additional choices are recorded as drops.
		fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
			let mut reader = Reader { dropped };
			let Self {
				id,
				choices,
				model,
				usage,
				service_tier,
				..
			} = self;

			let (speed, service_tier) = read_service_tier(service_tier);
			for index in 1..choices.len() {
				reader.dropped.unread(|| format!("choices[{index}]"));
			}
			let choice = choices.into_iter().next().ok_or_else(|| {
				AIError::InvalidResponse(strng::literal!("chat response missing choices"))
			})?;
			let parts = reader.read_parts(choice.message);

			Ok(ir::Reply {
				id,
				model,
				parts,
				stop_reason: stop_reason(choice.finish_reason, &choice.rest),
				speed,
				service_tier,
				usage: usage.as_ref().map(Usage::from),
			})
		}
	}

	/// A faster tier is the speed the reply was served with; any other is its capacity tier.
	fn read_service_tier(tier: Option<completions::ServiceTier>) -> (Option<Speed>, Option<String>) {
		let Some(tier) = tier else {
			return (None, None);
		};
		match super::read_speed(&tier) {
			Some(speed) => (Some(speed), None),
			None => (None, Some(tier.into())),
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
	}

	impl Reader<'_> {
		fn read_parts(&mut self, message: completions::ResponseMessage) -> Vec<ReplyPart> {
			if message.audio.is_some() {
				self.dropped.unread("choices[0].message.audio");
			}

			#[expect(deprecated, reason = "report drops of the predecessor to tool_calls")]
			if message.function_call.is_some() {
				self.dropped.unread("choices[0].message.function_call");
			}

			let mut parts = Vec::new();

			// Engines report reasoning beside the text; Messages puts it first. Reasoning whose text is
			// withheld keeps its signature, which the next turn must replay.
			let text = message.reasoning().unwrap_or_default().to_string();
			let signature = message.reasoning_signature.unwrap_or_default();
			if !text.is_empty() || !signature.is_empty() {
				parts.push(ReplyPart::Reasoning { text, signature });
			}
			if let Some(text) = message.content {
				parts.push(ReplyPart::Text {
					text,
					citations: Vec::new(),
				});
			}
			if let Some(refusal) = message.refusal.filter(|refusal| !refusal.is_empty()) {
				parts.push(ReplyPart::Refusal(refusal));
			}

			for (idx, call) in message.tool_calls.into_iter().flatten().enumerate() {
				let completions::MessageToolCalls::Function(call) = call else {
					self
						.dropped
						.unread(|| format!("choices[0].message.tool_calls[{idx}]"));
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
					arguments: ToolArguments(call.function.arguments),
					id: call.id,
					name: call.function.name,
				});
			}
			parts
		}
	}

	impl WriteFromIr<ir::Reply> for completions::Response {
		type Context<'a> = &'a mut Drops;
		type Error = std::convert::Infallible;

		/// Converts an IR reply to a buffered Chat Completions reply.
		///
		/// Emits one choice and joins text and reasoning into their respective message fields.
		fn from_ir(reply: ir::Reply, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
			let mut writer = Writer { dropped };
			let ir::Reply {
				id,
				model,
				parts,
				stop_reason,
				usage,
				speed,
				service_tier,
			} = reply;
			let finish_reason = writer.finish_reason(&stop_reason, &parts);
			let message = writer.message(parts);

			Ok(Self {
				id,
				choices: vec![completions::ChatChoice {
					rest: Value::default(),
					index: 0,
					message,
					finish_reason: Some(finish_reason),
					logprobs: None,
				}],
				// The reply carries no creation time, so it is the time of translation.
				created: u32::try_from(chrono::Utc::now().timestamp()).unwrap_or(u32::MAX),
				model,
				service_tier: write_service_tier(speed, service_tier),
				system_fingerprint: None,
				object: "chat.completion".to_string(),
				usage: usage.map(completions::Usage::from),
			})
		}
	}

	pub fn write_service_tier(
		speed: Option<Speed>,
		service_tier: Option<String>,
	) -> Option<completions::ServiceTier> {
		speed
			.map(completions::ServiceTier::from)
			.or_else(|| service_tier.map(completions::ServiceTier::from))
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
	}

	impl Writer<'_> {
		fn message(&mut self, parts: Vec<ReplyPart>) -> completions::ResponseMessage {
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
							self.dropped.unsupported("citations");
						}
						content.get_or_insert_default().push_str(&text);
					},
					ReplyPart::Refusal(text) => refusal.get_or_insert_default().push_str(&text),
					ReplyPart::Image { .. } => self.dropped.unsupported("image"),
					ReplyPart::Reasoning { text, signature } => {
						if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
							gemini_signatures.insert(carrier.call_id, carrier.signature);
							continue;
						}
						// Streams send reasoning blocks back to back, so a buffered reply does too.
						reasoning_content.get_or_insert_default().push_str(&text);
						signatures.push(signature);
					},
					ReplyPart::RedactedReasoning { .. } => self.dropped.unsupported("redacted_reasoning"),
					ReplyPart::ToolCall {
						id,
						name,
						arguments,
					} => tool_calls.push(completions::MessageToolCall {
						id,
						function: completions::FunctionCall {
							name,
							arguments: arguments.0,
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
						self.dropped.unsupported("reasoning signature");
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
					completions::MessageToolCalls::Function(call)
				})
				.collect();
			if !gemini_signatures.is_empty() {
				self.dropped.unsupported("gemini thought signature");
			}

			completions::ResponseMessage {
				content,
				refusal,
				tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
				reasoning_content,
				reasoning_signature,
				..completions::ResponseMessage::assistant()
			}
		}

		/// A completed turn with a tool call has its own finish reason. Chat Completions has no place
		/// for the stop sequence that matched or for running out of context.
		fn finish_reason(
			&mut self,
			reason: &StopReason,
			parts: &[ReplyPart],
		) -> completions::FinishReason {
			match reason {
				StopReason::Completed
					if parts
						.iter()
						.any(|part| matches!(part, ReplyPart::ToolCall { .. })) =>
				{
					completions::FinishReason::ToolCalls
				},
				StopReason::Completed => completions::FinishReason::Stop,
				StopReason::StopSequence(sequence) => {
					if sequence.is_some() {
						self.dropped.unsupported("stop_sequence");
					}
					completions::FinishReason::Stop
				},
				StopReason::ToolUse => completions::FinishReason::ToolCalls,
				StopReason::Length | StopReason::ContextWindow => completions::FinishReason::Length,
				StopReason::ContentFilter => completions::FinishReason::ContentFilter,
			}
		}
	}
}

fn stop_reason(reason: Option<completions::FinishReason>, rest: &Value) -> ir::StopReason {
	match reason {
		Some(completions::FinishReason::Length) => ir::StopReason::Length,
		Some(completions::FinishReason::ContentFilter) => ir::StopReason::ContentFilter,
		Some(completions::FinishReason::ToolCalls | completions::FinishReason::FunctionCall) | None => {
			ir::StopReason::Completed
		},
		Some(completions::FinishReason::Stop) => choice_stop_sequence(rest)
			.map_or(ir::StopReason::Completed, |sequence| {
				ir::StopReason::StopSequence(Some(sequence))
			}),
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

impl From<completions::RequestMessageContentPartText> for ir::TextPart {
	fn from(text: completions::RequestMessageContentPartText) -> Self {
		let completions::RequestMessageContentPartText {
			text,
			prompt_cache_breakpoint,
		} = text;
		Self {
			text,
			citations: None,
			cache: prompt_cache_breakpoint.map(ir::CacheMark::from),
		}
	}
}

impl From<completions::PromptCacheBreakpointParam> for ir::CacheMark {
	fn from(breakpoint: completions::PromptCacheBreakpointParam) -> Self {
		Self {
			ttl: breakpoint.ttl.map(|ttl| match serde_json::to_value(ttl) {
				Ok(Value::String(ttl)) => ttl,
				other => unreachable!("cache TTLs serialize as strings: {other:?}"),
			}),
		}
	}
}

impl From<async_openai::types::chat::ImageDetail> for ir::ImageDetail {
	fn from(detail: async_openai::types::chat::ImageDetail) -> Self {
		use async_openai::types::chat::ImageDetail;
		match detail {
			ImageDetail::Auto => Self::Auto,
			ImageDetail::Low => Self::Low,
			ImageDetail::High => Self::High,
			ImageDetail::Original => Self::Original,
		}
	}
}

impl From<ir::ImageDetail> for async_openai::types::chat::ImageDetail {
	fn from(detail: ir::ImageDetail) -> Self {
		match detail {
			ir::ImageDetail::Auto => Self::Auto,
			ir::ImageDetail::Low => Self::Low,
			ir::ImageDetail::High => Self::High,
			ir::ImageDetail::Original => Self::Original,
		}
	}
}

impl From<completions::ReasoningEffort> for ir::Effort {
	fn from(effort: completions::ReasoningEffort) -> Self {
		match effort {
			completions::ReasoningEffort::None => Self::None,
			completions::ReasoningEffort::Minimal => Self::Minimal,
			completions::ReasoningEffort::Low => Self::Low,
			completions::ReasoningEffort::Medium => Self::Medium,
			completions::ReasoningEffort::High => Self::High,
			completions::ReasoningEffort::Xhigh => Self::Xhigh,
			completions::ReasoningEffort::Max => Self::Max,
		}
	}
}

impl From<ir::OutputFormat> for completions::ResponseFormat {
	fn from(value: ir::OutputFormat) -> Self {
		match value {
			ir::OutputFormat::JsonObject => Self::JsonObject,
			ir::OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => Self::JsonSchema {
				json_schema: completions::ResponseFormatJsonSchema {
					description,
					name: name.unwrap_or_else(|| "structured_output".to_string()),
					schema,
					strict,
				},
			},
		}
	}
}

impl From<ir::ToolChoice> for completions::ToolChoiceOption {
	fn from(choice: ir::ToolChoice) -> Self {
		match choice {
			ir::ToolChoice::Auto => Self::Mode(completions::ToolChoiceOptions::Auto),
			ir::ToolChoice::Required => Self::Mode(completions::ToolChoiceOptions::Required),
			ir::ToolChoice::None => Self::Mode(completions::ToolChoiceOptions::None),
			ir::ToolChoice::Tool(name) => Self::Function(completions::NamedToolChoice {
				function: completions::FunctionName { name },
			}),
			ir::ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		}
	}
}

impl From<ir::Effort> for completions::ReasoningEffort {
	fn from(effort: ir::Effort) -> Self {
		match effort {
			ir::Effort::None => Self::None,
			ir::Effort::Minimal => Self::Minimal,
			ir::Effort::Low => Self::Low,
			ir::Effort::Medium => Self::Medium,
			ir::Effort::High => Self::High,
			ir::Effort::Xhigh => Self::Xhigh,
			ir::Effort::Max => Self::Max,
		}
	}
}

/// Token usage, with cached tokens still counted in `input_tokens`.
/// Engines report cache counts under OpenAI's or Anthropic's field names.
impl From<&completions::Usage> for ir::Usage {
	fn from(usage: &completions::Usage) -> Self {
		let prompt_details = usage.prompt_tokens_details.as_ref();
		let completion_details = usage.completion_tokens_details.as_ref();
		Self {
			input_tokens: u64::from(usage.prompt_tokens),
			input_audio_tokens: prompt_details.and_then(|d| d.audio_tokens),
			output_tokens: u64::from(usage.output_tokens()),
			reasoning_tokens: completion_details.and_then(|d| d.reasoning_tokens),
			output_audio_tokens: completion_details.and_then(|d| d.audio_tokens),
			cache_read_tokens: prompt_details
				.and_then(|d| d.cached_tokens)
				.or(usage.cache_read_input_tokens),
			cache_write_tokens: prompt_details
				.and_then(|d| d.cache_write_tokens)
				.or(usage.cache_creation_input_tokens),
		}
	}
}

/// Cache counts also go out under Anthropic's names, which some clients of this gateway read.
impl From<ir::Usage> for completions::Usage {
	fn from(usage: ir::Usage) -> Self {
		let ir::Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens,
			input_audio_tokens,
			output_audio_tokens,
		} = usage;
		let prompt_tokens_details =
			(cache_read_tokens.is_some() || cache_write_tokens.is_some() || input_audio_tokens.is_some())
				.then(|| completions::UsagePromptDetails {
					cached_tokens: cache_read_tokens,
					audio_tokens: input_audio_tokens,
					cache_write_tokens,
					..Default::default()
				});
		let completion_tokens_details = (reasoning_tokens.is_some() || output_audio_tokens.is_some())
			.then(|| completions::UsageCompletionDetails {
				reasoning_tokens,
				audio_tokens: output_audio_tokens,
				..Default::default()
			});
		Self {
			cache_creation_input_tokens: cache_write_tokens,
			cache_read_input_tokens: cache_read_tokens,
			completion_tokens: token_count(output_tokens),
			completion_tokens_details,
			prompt_tokens: token_count(input_tokens),
			prompt_tokens_details,
			total_tokens: token_count(input_tokens.saturating_add(output_tokens)),
		}
	}
}

/// Chat Completions counts tokens as `u32`; a count past its range saturates.
fn token_count(tokens: u64) -> u32 {
	u32::try_from(tokens).unwrap_or(u32::MAX)
}

impl From<Speed> for completions::ServiceTier {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast => Self::Priority,
			Speed::Ultrafast => Self::Ultrafast,
		}
	}
}

pub const fn read_speed(tier: &completions::ServiceTier) -> Option<Speed> {
	match tier {
		completions::ServiceTier::Priority | completions::ServiceTier::Fast => Some(Speed::Fast),
		completions::ServiceTier::Ultrafast => Some(Speed::Ultrafast),
		completions::ServiceTier::Auto
		| completions::ServiceTier::Default
		| completions::ServiceTier::Flex
		| completions::ServiceTier::Scale
		| completions::ServiceTier::Unknown(_) => None,
	}
}

#[cfg(test)]
mod tests;
