use serde_json::{Map, Value};

use crate::conversion::ir::{
	self, CacheMark, Document, Drops, Instructions, Item, ItemKind, Location, OutputFormat, Part,
	ReadIntoIr, Reasoning, ReasoningMode, RequestField, Role, Source, Speed, TextPart, Tool,
	ToolChoice, ToolResultContent, ToolResultPart,
};
use crate::types::anthropic_effort_for_thinking_budget;
use crate::types::messages::typed as messages;
use crate::{AIError, InputFormat, json, types};

impl ReadIntoIr<ir::Request> for &types::messages::Request {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
		json::convert::<_, messages::Request>(self)
			.map_err(|err| AIError::RequestParsing(InputFormat::Messages, err))?
			.into_ir(dropped)
	}
}

impl ReadIntoIr<ir::Request> for messages::Request {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
		let mut reader = Reader { dropped };
		let Self {
			messages,
			system,
			model,
			max_tokens,
			stop_sequences,
			stream,
			temperature,
			top_p,
			top_k,
			tools,
			tool_choice,
			mut metadata,
			thinking,
			output_config,
			cache_control,
			speed,
		} = self;

		let messages::OutputConfig { effort, format } = output_config.unwrap_or_default();

		let mut history = Vec::with_capacity(messages.len());
		for (index, message) in messages.into_iter().enumerate() {
			reader.read_message(index, message, &mut history)?;
		}
		ir::attach_thought_signatures(&mut history, reader.dropped);

		let (tool_choice, parallel_tool_calls) = tool_choice.map(read_tool_choice).unzip();

		Ok(ir::Request {
			model: Some(model),
			max_output_tokens: Some(max_tokens),
			instructions: system.map(Instructions::from),
			history,
			temperature,
			top_p,
			top_k,
			stop_sequences,
			stream,
			reasoning: read_reasoning(thinking, effort),
			output_format: format.map(OutputFormat::from),
			user_id: metadata
				.as_mut()
				.and_then(|metadata| metadata.fields.remove("user_id")),
			metadata: metadata.map_or_default(|metadata| metadata.fields.into_iter().collect()),
			tools: tools.into_iter().flatten().map(Tool::from).collect(),
			tool_choice,
			parallel_tool_calls: parallel_tool_calls.flatten(),
			cache: cache_control.map(CacheMark::from),
			speed: reader.read_speed(speed),
			service_tier: None,
		})
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	/// Splits a message into ordered items. A block that does not belong to the author's side, such
	/// as a tool call in a user turn, is not read.
	fn read_message(
		&mut self,
		index: usize,
		message: messages::Message,
		history: &mut Vec<Item>,
	) -> Result<(), AIError> {
		let role = match message.role {
			messages::Role::User => Role::User,
			messages::Role::Assistant => Role::Assistant,
			messages::Role::System => Role::System,
		};
		let message_location = Location {
			field: "messages",
			index,
			part: None,
			member: None,
		};
		let mut parts = Vec::new();
		for (part_index, block) in message.content.into_iter().enumerate() {
			let location = Location {
				part: Some(part_index),
				..message_location
			};
			let path = || location.to_string();
			let kind = match (role, block) {
				(_, messages::ContentBlock::Text(text)) => {
					parts.push((location, Part::Text(text.into())));
					continue;
				},
				(
					_,
					messages::ContentBlock::Image(messages::ContentImageBlock {
						source,
						cache_control,
					}),
				) => {
					let image = Part::Image {
						source: read_image_source(source),
						detail: None,
						cache: cache_control.map(CacheMark::from),
					};
					parts.push((location, image));
					continue;
				},
				(
					_,
					messages::ContentBlock::Document(messages::ContentDocumentBlock {
						source,
						cache_control,
						citations,
						context,
						title,
					}),
				) => {
					let document = Part::Document(Document {
						source: read_document_source(source),
						title,
						context,
						citations,
						cache: cache_control.map(CacheMark::from),
					});
					parts.push((location, document));
					continue;
				},
				(
					Role::Assistant,
					messages::ContentBlock::Thinking {
						thinking,
						signature,
					},
				) => ItemKind::Reasoning {
					text: thinking,
					signature,
				},
				(Role::Assistant, messages::ContentBlock::RedactedThinking { data }) => {
					ItemKind::RedactedReasoning { data }
				},
				(
					Role::Assistant,
					messages::ContentBlock::ToolUse {
						id,
						name,
						input,
						cache_control,
					},
				) => ItemKind::ToolCall {
					id,
					name,
					arguments: serde_json::to_string(&input)
						.map_err(AIError::RequestMarshal)?
						.into(),
					thought_signature: None,
					custom: false,
					cache: cache_control.map(CacheMark::from),
				},
				(
					Role::User,
					messages::ContentBlock::ToolResult {
						tool_use_id,
						content,
						cache_control,
						is_error,
					},
				) => ItemKind::ToolResult {
					call_id: tool_use_id,
					content: self.read_tool_result_content(content, path),
					is_error,
					cache: cache_control.map(CacheMark::from),
				},
				// Server tool calls and results are modeled once both halves can be normalized together.
				(
					_,
					messages::ContentBlock::SearchResult(messages::ContentSearchResultBlock {
						cache_control,
						..
					})
					| messages::ContentBlock::ServerToolUse { cache_control, .. }
					| messages::ContentBlock::WebSearchToolResult { cache_control, .. },
				) => {
					self.dropped.unread(path);
					let unread = Part::Unread {
						cache: cache_control.map(CacheMark::from),
					};
					parts.push((location, unread));
					continue;
				},
				(
					_,
					messages::ContentBlock::Thinking { .. }
					| messages::ContentBlock::RedactedThinking { .. }
					| messages::ContentBlock::ToolUse { .. }
					| messages::ContentBlock::ToolResult { .. }
					| messages::ContentBlock::Unknown,
				) => {
					self.dropped.unread(path);
					continue;
				},
			};
			push_message(role, message_location, &mut parts, history);
			history.push(Item { location, kind });
		}
		push_message(role, message_location, &mut parts, history);
		Ok(())
	}

	fn read_tool_result_content(
		&mut self,
		content: messages::ToolResultContent,
		path: impl Fn() -> String,
	) -> ToolResultContent {
		match content {
			messages::ToolResultContent::Text(text) => ToolResultContent::Text(text),
			messages::ToolResultContent::Array(parts) => {
				ToolResultContent::Parts(self.read_tool_result_parts(parts, path))
			},
		}
	}

	fn read_tool_result_parts(
		&mut self,
		parts: Vec<messages::ToolResultContentPart>,
		path: impl Fn() -> String,
	) -> Vec<ToolResultPart> {
		parts
			.into_iter()
			.enumerate()
			.map(|(index, part)| match part {
				messages::ToolResultContentPart::Text {
					text,
					citations,
					cache_control,
				} => ToolResultPart::Text(TextPart {
					text,
					citations,
					cache: cache_control.map(CacheMark::from),
				}),
				messages::ToolResultContentPart::ToolReference {
					tool_name,
					cache_control,
				} => ToolResultPart::ToolReference {
					tool_name,
					cache: cache_control.map(CacheMark::from),
				},
				messages::ToolResultContentPart::Image {
					source,
					cache_control,
				} => ToolResultPart::Image {
					source: read_image_source(source),
					cache: cache_control.map(CacheMark::from),
				},
				messages::ToolResultContentPart::Document {
					source,
					cache_control,
					citations,
					context,
					title,
				} => ToolResultPart::Document(Document {
					source: read_document_source(source),
					title,
					context,
					citations,
					cache: cache_control.map(CacheMark::from),
				}),
				messages::ToolResultContentPart::SearchResult { cache_control, .. } => {
					self
						.dropped
						.unread(|| format!("{}.content[{index}]", path()));
					ToolResultPart::Unread {
						cache: cache_control.map(CacheMark::from),
					}
				},
				messages::ToolResultContentPart::Unknown => {
					self
						.dropped
						.unread(|| format!("{}.content[{index}]", path()));
					ToolResultPart::Unread { cache: None }
				},
			})
			.collect()
	}

	fn read_speed(&mut self, speed: Option<messages::Speed>) -> Option<Speed> {
		match speed? {
			messages::Speed::Standard => None,
			messages::Speed::Fast => Some(Speed::Fast),
			messages::Speed::Unknown(_) => {
				self.dropped.unread("speed");
				None
			},
		}
	}
}

fn read_reasoning(
	thinking: Option<messages::ThinkingInput>,
	effort: Option<messages::ThinkingEffort>,
) -> Reasoning {
	let (mode, display) = match thinking {
		None => (None, None),
		Some(messages::ThinkingInput::Disabled {}) => (Some(ReasoningMode::Off), None),
		Some(messages::ThinkingInput::BetweenTools {}) => (Some(ReasoningMode::BetweenTools), None),
		Some(messages::ThinkingInput::Adaptive { display }) => (Some(ReasoningMode::Adaptive), display),
		Some(messages::ThinkingInput::Enabled {
			budget_tokens,
			display,
		}) => (
			Some(ReasoningMode::Budget {
				tokens: RequestField::new(budget_tokens, "thinking.budget_tokens"),
				fallback_effort: anthropic_effort_for_thinking_budget(budget_tokens).into(),
			}),
			display,
		),
	};
	Reasoning {
		mode: mode.map(|mode| RequestField::new(mode, "thinking")),
		effort: effort.map(|effort| RequestField::new(effort.into(), "output_config.effort")),
		display: display.map(|display| RequestField::new(display, "thinking.display")),
	}
}

/// Messages asks whether to disable parallel calls; the model keeps whether to allow them.
fn read_tool_choice(choice: messages::ToolChoice) -> (ToolChoice, Option<RequestField<bool>>) {
	let (choice, disable_parallel_tool_use) = match choice {
		messages::ToolChoice::Auto {
			disable_parallel_tool_use,
		} => (ToolChoice::Auto, disable_parallel_tool_use),
		messages::ToolChoice::Any {
			disable_parallel_tool_use,
		} => (ToolChoice::Required, disable_parallel_tool_use),
		messages::ToolChoice::Tool {
			name,
			disable_parallel_tool_use,
		} => (ToolChoice::Tool(name), disable_parallel_tool_use),
		messages::ToolChoice::None {} => (ToolChoice::None, None),
	};
	let parallel_tool_calls = disable_parallel_tool_use
		.map(|disable| RequestField::new(!disable, "tool_choice.disable_parallel_tool_use"));
	(choice, parallel_tool_calls)
}

fn push_message(
	role: Role,
	location: Location,
	parts: &mut Vec<(Location, Part)>,
	history: &mut Vec<Item>,
) {
	if parts.is_empty() {
		return;
	}
	history.push(Item {
		location,
		// Deserialization normalizes strings to text blocks, losing the original wire shape.
		kind: ItemKind::Message {
			role,
			parts: std::mem::take(parts),
			plain: false,
		},
	});
}

/// A source missing a field is kept as incomplete, so only a writer that sends it refuses it.
fn read_image_source(source: Value) -> Source {
	image_source(source).unwrap_or_else(Source::Incomplete)
}

fn image_source(source: Value) -> Result<Source, &'static str> {
	let mut source = source_object(source, "messages image source missing type")?;
	let kind = take_field(&mut source, "type", "messages image source missing type")?;
	Ok(match kind.as_str() {
		"base64" => Source::Base64 {
			media_type: take_field(
				&mut source,
				"media_type",
				"messages base64 image source missing media_type",
			)?,
			data: take_field(
				&mut source,
				"data",
				"messages base64 image source missing data",
			)?,
		},
		"url" => Source::Url(take_field(
			&mut source,
			"url",
			"messages url image source missing url",
		)?),
		"file" => Source::File(take_field(
			&mut source,
			"file_id",
			"messages file image source missing file_id",
		)?),
		_ => Source::Other(kind),
	})
}

fn read_document_source(source: Value) -> Source {
	document_source(source).unwrap_or_else(Source::Incomplete)
}

fn document_source(source: Value) -> Result<Source, &'static str> {
	let mut source = source_object(source, "messages document source missing type")?;
	let kind = take_field(&mut source, "type", "messages document source missing type")?;
	Ok(match kind.as_str() {
		"base64" => Source::Base64 {
			media_type: take_field(
				&mut source,
				"media_type",
				"messages base64 document source missing media_type",
			)?,
			data: take_field(
				&mut source,
				"data",
				"messages base64 document source missing data",
			)?,
		},
		"url" => Source::Url(take_field(
			&mut source,
			"url",
			"messages url document source missing url",
		)?),
		"file" => Source::File(take_field(
			&mut source,
			"file_id",
			"messages file document source missing file_id",
		)?),
		"text" => Source::Text(take_field(
			&mut source,
			"data",
			"messages text document source missing data",
		)?),
		"content" => {
			let content = source
				.remove("content")
				.ok_or("messages content document source missing content")?;
			let text = match content {
				Value::String(text) => text,
				Value::Array(blocks) => {
					let mut texts = Vec::with_capacity(blocks.len());
					for block in blocks {
						let mut block =
							source_object(block, "messages content document block must be an object")?;
						let kind = take_field(
							&mut block,
							"type",
							"messages content document block missing type",
						)?;
						if kind != "text" {
							return Err("messages content document block must be text");
						}
						texts.push(take_field(
							&mut block,
							"text",
							"messages content document text block missing text",
						)?);
					}
					texts.join("\n\n")
				},
				_ => return Err("messages content document source content must be text or an array"),
			};
			if text.is_empty() {
				// Keep an empty content source unsupported for destinations that cannot
				// represent it, including the shared refusal behavior.
				Source::Other("content".to_string())
			} else {
				Source::Text(text)
			}
		},
		_ => Source::Other(kind),
	})
}

fn source_object(source: Value, missing: &'static str) -> Result<Map<String, Value>, &'static str> {
	match source {
		Value::Object(source) => Ok(source),
		_ => Err(missing),
	}
}

fn take_field(
	source: &mut Map<String, Value>,
	field: &str,
	missing: &'static str,
) -> Result<String, &'static str> {
	match source.remove(field) {
		Some(Value::String(value)) => Ok(value),
		_ => Err(missing),
	}
}

impl From<messages::Tool> for ir::Tool {
	fn from(tool: messages::Tool) -> Self {
		match tool {
			messages::Tool::Custom(messages::CustomTool {
				name,
				description,
				input_schema,
				strict,
				cache_control,
			}) => Self::Function {
				name,
				description,
				parameters: Some(input_schema),
				strict,
				cache: cache_control.map(ir::CacheMark::from),
			},
			messages::Tool::Server(messages::ServerTool {
				tool_type,
				name,
				cache_control,
				extra,
			}) => Self::Server {
				kind: tool_type,
				name,
				cache: cache_control.map(ir::CacheMark::from),
				config: extra,
			},
		}
	}
}

impl From<messages::ContentTextBlock> for ir::TextPart {
	fn from(text: messages::ContentTextBlock) -> Self {
		let messages::ContentTextBlock {
			text,
			citations,
			cache_control,
		} = text;
		Self {
			text,
			citations,
			cache: cache_control.map(ir::CacheMark::from),
		}
	}
}

impl From<messages::SystemPrompt> for ir::Instructions {
	fn from(system: messages::SystemPrompt) -> Self {
		match system {
			messages::SystemPrompt::Text(text) => Self::Text(text),
			messages::SystemPrompt::Blocks(blocks) => Self::Parts(
				blocks
					.into_iter()
					.map(|block| match block {
						messages::SystemContentBlock::Text {
							text,
							cache_control,
						} => ir::TextPart {
							text,
							citations: None,
							cache: cache_control.map(ir::CacheMark::from),
						},
					})
					.collect(),
			),
		}
	}
}

impl From<messages::OutputFormat> for ir::OutputFormat {
	fn from(format: messages::OutputFormat) -> Self {
		match format {
			messages::OutputFormat::JsonSchema { schema } => Self::JsonSchema {
				name: None,
				description: None,
				schema,
				strict: None,
			},
		}
	}
}

impl From<messages::CacheControlEphemeral> for ir::CacheMark {
	fn from(cache: messages::CacheControlEphemeral) -> Self {
		match cache {
			messages::CacheControlEphemeral::Ephemeral { ttl } => Self { ttl },
		}
	}
}
