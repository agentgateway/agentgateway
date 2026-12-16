use std::collections::BTreeMap;

use async_openai::types::chat::{
	ChatCompletionNamedToolChoiceCustom, ChatCompletionRequestMessageContentPartRefusal, CustomName,
	CustomToolChatCompletions, CustomToolProperties,
};
use serde_json::Value;

use crate::conversion::GeminiThoughtSignature;
use crate::conversion::ir::{
	self, CacheMark, Drops, File, ImageDetail, Instructions, Item, ItemKind, Location, OutputFormat,
	Part, ReadIntoIr, Reasoning, ReasoningMode, RequestField, Role, Source, Tool, ToolChoice,
	ToolResultContent, ToolResultPart,
};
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
			parallel_tool_calls: parallel_tool_calls
				.map(|allowed| RequestField::new(allowed, "parallel_tool_calls")),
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
			completions::RequestMessage::System(completions::RequestSystemMessage { content, name }) => {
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
					arguments: arguments.into(),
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
			completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Auto) => ToolChoice::Auto,
			completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Required) => {
				ToolChoice::Required
			},
			completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::None) => ToolChoice::None,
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
	let effort = effort.map(|effort| RequestField::new(effort.into(), "reasoning_effort"));
	match (budget_tokens, effort) {
		(Some(tokens), effort) => Reasoning {
			mode: Some(RequestField::new(
				ReasoningMode::Budget {
					tokens: RequestField::new(tokens, "thinking_budget_tokens"),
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
			mode: Some(RequestField::new(ReasoningMode::Effort, effort.path)),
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
