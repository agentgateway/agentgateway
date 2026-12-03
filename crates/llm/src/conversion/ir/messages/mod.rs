//! Anthropic Messages: reads requests and writes replies.

pub mod request {
	use serde_json::{Map, Value};

	use crate::conversion::ir::{
		CacheMark, Document, Drops, Effort, Instructions, Item, ItemKind, Location, OutputFormat, Part,
		Reasoning, ReasoningField, ReasoningMode, Request, Role, Source, TextPart, Tool, ToolChoice,
		ToolResultContent, ToolResultPart,
	};
	use crate::types::messages::typed as wire;
	use crate::{AIError, InputFormat, json as json_util, types};

	/// Reads a Messages request. Fails only on input that cannot be translated at all.
	pub fn parse(req: &types::messages::Request, dropped: &mut Drops) -> Result<Request, AIError> {
		let typed = json_util::convert::<_, wire::Request>(req)
			.map_err(|err| AIError::RequestParsing(InputFormat::Messages, err))?;
		let wire::Request {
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
			metadata,
			thinking,
			output_config,
			cache_control,
		} = typed;
		let wire::OutputConfig { effort, format } = output_config.unwrap_or_default();

		let mut history = Vec::with_capacity(messages.len());
		for (index, message) in messages.into_iter().enumerate() {
			read_message(index, message, dropped, &mut history)?;
		}

		let (tool_choice, parallel_tool_calls) = tool_choice.map(read_tool_choice).unzip();

		Ok(Request {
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
			metadata: metadata.map_or_default(|metadata| metadata.fields.into_iter().collect()),
			tools: tools.into_iter().flatten().map(read_tool).collect(),
			tool_choice,
			parallel_tool_calls: parallel_tool_calls.flatten(),
			cache: cache_control.map(CacheMark::from),
		})
	}

	fn read_reasoning(
		thinking: Option<wire::ThinkingInput>,
		effort: Option<wire::ThinkingEffort>,
	) -> Reasoning {
		let (mode, display) = match thinking {
			None => (None, None),
			Some(wire::ThinkingInput::Disabled {} | wire::ThinkingInput::BetweenTools {}) => {
				(Some(ReasoningMode::Off), None)
			},
			Some(wire::ThinkingInput::Adaptive { display }) => (Some(ReasoningMode::Adaptive), display),
			Some(wire::ThinkingInput::Enabled {
				budget_tokens,
				display,
			}) => (
				Some(ReasoningMode::Budget {
					tokens: ReasoningField::new(budget_tokens, "thinking.budget_tokens"),
					fallback_effort: crate::types::anthropic_effort_for_thinking_budget(budget_tokens).into(),
				}),
				display,
			),
		};
		Reasoning {
			mode: mode.map(|mode| ReasoningField::new(mode, "thinking")),
			effort: effort.map(|effort| ReasoningField::new(effort.into(), "output_config.effort")),
			display: display.map(|display| ReasoningField::new(display, "thinking.display")),
		}
	}

	fn read_tool(tool: wire::Tool) -> Tool {
		match tool {
			wire::Tool::Custom(wire::CustomTool {
				name,
				description,
				input_schema,
				strict,
				cache_control,
			}) => Tool::Function {
				name,
				description,
				parameters: Some(input_schema),
				strict,
				cache: cache_control.map(CacheMark::from),
			},
			wire::Tool::Server(wire::ServerTool {
				tool_type,
				name,
				cache_control,
				extra,
			}) => Tool::Server {
				kind: tool_type,
				name,
				cache: cache_control.map(CacheMark::from),
				config: extra,
			},
		}
	}

	/// Messages asks whether to disable parallel calls; the model keeps whether to allow them.
	fn read_tool_choice(choice: wire::ToolChoice) -> (ToolChoice, Option<bool>) {
		let (choice, disable_parallel_tool_use) = match choice {
			wire::ToolChoice::Auto {
				disable_parallel_tool_use,
			} => (ToolChoice::Auto, disable_parallel_tool_use),
			wire::ToolChoice::Any {
				disable_parallel_tool_use,
			} => (ToolChoice::Required, disable_parallel_tool_use),
			wire::ToolChoice::Tool {
				name,
				disable_parallel_tool_use,
			} => (ToolChoice::Tool(name), disable_parallel_tool_use),
			wire::ToolChoice::None {} => (ToolChoice::None, None),
		};
		(choice, disable_parallel_tool_use.map(|disable| !disable))
	}

	/// Splits a message into ordered items. A block that does not belong to the author's side, such
	/// as a tool call in a user turn, is not read.
	fn read_message(
		index: usize,
		message: wire::Message,
		dropped: &mut Drops,
		history: &mut Vec<Item>,
	) -> Result<(), AIError> {
		let role = match message.role {
			wire::Role::User => Role::User,
			wire::Role::Assistant => Role::Assistant,
			wire::Role::System => Role::System,
		};
		let message_location = Location {
			field: "messages",
			index,
			part: None,
		};
		let mut parts = Vec::new();
		for (part_index, block) in message.content.into_iter().enumerate() {
			let location = Location {
				part: Some(part_index),
				..message_location
			};
			let path = || location.to_string();
			let kind = match (role, block) {
				(_, wire::ContentBlock::Text(text)) => {
					parts.push((location, Part::Text(read_text(text))));
					continue;
				},
				(
					_,
					wire::ContentBlock::Image(wire::ContentImageBlock {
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
					wire::ContentBlock::Document(wire::ContentDocumentBlock {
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
					wire::ContentBlock::Thinking {
						thinking,
						signature,
					},
				) => ItemKind::Reasoning {
					text: thinking,
					signature,
				},
				(Role::Assistant, wire::ContentBlock::RedactedThinking { data }) => {
					ItemKind::RedactedReasoning { data }
				},
				(
					Role::Assistant,
					wire::ContentBlock::ToolUse {
						id,
						name,
						input,
						cache_control,
					},
				) => ItemKind::ToolCall {
					id,
					name,
					arguments: serde_json::to_string(&input).map_err(AIError::RequestMarshal)?,
					cache: cache_control.map(CacheMark::from),
				},
				(
					Role::User,
					wire::ContentBlock::ToolResult {
						tool_use_id,
						content,
						cache_control,
						is_error,
					},
				) => ItemKind::ToolResult {
					call_id: tool_use_id,
					content: read_tool_result_content(content, dropped, path),
					is_error,
					cache: cache_control.map(CacheMark::from),
				},
				// Server tool calls and results are modeled once both halves can be normalized together.
				(
					_,
					wire::ContentBlock::Thinking { .. }
					| wire::ContentBlock::RedactedThinking { .. }
					| wire::ContentBlock::ToolUse { .. }
					| wire::ContentBlock::ToolResult { .. }
					| wire::ContentBlock::SearchResult(_)
					| wire::ContentBlock::ServerToolUse { .. }
					| wire::ContentBlock::WebSearchToolResult { .. }
					| wire::ContentBlock::Unknown,
				) => {
					dropped.unread(path);
					continue;
				},
			};
			push_message(role, message_location, &mut parts, history);
			history.push(Item { location, kind });
		}
		push_message(role, message_location, &mut parts, history);
		Ok(())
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
			kind: ItemKind::Message {
				role,
				parts: std::mem::take(parts),
			},
		});
	}

	fn read_text(text: wire::ContentTextBlock) -> TextPart {
		let wire::ContentTextBlock {
			text,
			citations,
			cache_control,
		} = text;
		TextPart {
			text,
			citations,
			cache: cache_control.map(CacheMark::from),
		}
	}

	fn read_tool_result_content(
		content: wire::ToolResultContent,
		dropped: &mut Drops,
		path: impl Fn() -> String,
	) -> ToolResultContent {
		match content {
			wire::ToolResultContent::Text(text) => ToolResultContent::Text(text),
			wire::ToolResultContent::Array(parts) => {
				ToolResultContent::Parts(read_tool_result_parts(parts, dropped, path))
			},
		}
	}

	fn read_tool_result_parts(
		parts: Vec<wire::ToolResultContentPart>,
		dropped: &mut Drops,
		path: impl Fn() -> String,
	) -> Vec<ToolResultPart> {
		parts
			.into_iter()
			.enumerate()
			.map(|(index, part)| match part {
				wire::ToolResultContentPart::Text {
					text,
					citations,
					cache_control,
				} => ToolResultPart::Text(TextPart {
					text,
					citations,
					cache: cache_control.map(CacheMark::from),
				}),
				wire::ToolResultContentPart::ToolReference {
					tool_name,
					cache_control,
				} => ToolResultPart::ToolReference {
					tool_name,
					cache: cache_control.map(CacheMark::from),
				},
				wire::ToolResultContentPart::Image {
					source,
					cache_control,
				} => ToolResultPart::Image {
					source: read_image_source(source),
					cache: cache_control.map(CacheMark::from),
				},
				wire::ToolResultContentPart::Document {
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
				wire::ToolResultContentPart::SearchResult { cache_control, .. } => {
					dropped.unread(|| format!("{}.content[{index}]", path()));
					ToolResultPart::Unread {
						cache: cache_control.map(CacheMark::from),
					}
				},
				wire::ToolResultContentPart::Unknown => {
					dropped.unread(|| format!("{}.content[{index}]", path()));
					ToolResultPart::Unread { cache: None }
				},
			})
			.collect()
	}

	impl From<wire::SystemPrompt> for Instructions {
		fn from(system: wire::SystemPrompt) -> Self {
			match system {
				wire::SystemPrompt::Text(text) => Self::Text(text),
				wire::SystemPrompt::Blocks(blocks) => Self::Parts(
					blocks
						.into_iter()
						.map(|block| match block {
							wire::SystemContentBlock::Text {
								text,
								cache_control,
							} => TextPart {
								text,
								citations: None,
								cache: cache_control.map(CacheMark::from),
							},
						})
						.collect(),
				),
			}
		}
	}

	impl From<wire::OutputFormat> for OutputFormat {
		fn from(format: wire::OutputFormat) -> Self {
			match format {
				wire::OutputFormat::JsonSchema { schema } => Self::JsonSchema {
					name: None,
					description: None,
					schema,
					strict: None,
				},
			}
		}
	}

	impl From<wire::ThinkingEffort> for Effort {
		fn from(effort: wire::ThinkingEffort) -> Self {
			match effort {
				wire::ThinkingEffort::Low => Self::Low,
				wire::ThinkingEffort::Medium => Self::Medium,
				wire::ThinkingEffort::High => Self::High,
				wire::ThinkingEffort::Xhigh => Self::Xhigh,
				wire::ThinkingEffort::Max => Self::Max,
			}
		}
	}

	impl From<wire::CacheControlEphemeral> for CacheMark {
		fn from(cache: wire::CacheControlEphemeral) -> Self {
			match cache {
				wire::CacheControlEphemeral::Ephemeral { ttl } => Self { ttl },
			}
		}
	}

	/// A source missing a field is kept as incomplete, so only a writer that sends it refuses it.
	/// Takes the source by value to move payloads instead of copying them.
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
			_ => Source::Other(kind),
		})
	}

	fn source_object(
		source: Value,
		missing: &'static str,
	) -> Result<Map<String, Value>, &'static str> {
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
}

pub mod reply {
	use serde_json::{Value, json};

	use crate::conversion::ir::{Citation, Reply, ReplyPart, StopReason, Usage};
	use crate::types::messages::typed as wire;

	/// Every reply part has a Messages form, so nothing is dropped.
	pub fn render(reply: Reply) -> wire::MessagesResponse {
		let Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			service_tier,
		} = reply;
		let (stop_reason, stop_sequence) = match stop_reason {
			StopReason::StopSequence(sequence) => (wire::StopReason::StopSequence, Some(sequence)),
			reason => (render_stop_reason(reason, &parts), None),
		};
		wire::MessagesResponse {
			content: parts.into_iter().map(render_part).collect(),
			stop_reason: Some(stop_reason),
			stop_sequence,
			usage: wire::Usage {
				service_tier,
				..usage.map_or_default(render_usage)
			},
			input_audio_tokens: usage.and_then(|usage| usage.input_audio_tokens.map(token_count)),
			output_audio_tokens: usage.and_then(|usage| usage.output_audio_tokens.map(token_count)),
			..wire::MessagesResponse::start(id, model)
		}
	}

	/// A completed turn with a tool call or refusal has its own stop reason.
	pub fn render_stop_reason(reason: StopReason, parts: &[ReplyPart]) -> wire::StopReason {
		match reason {
			StopReason::Completed
				if parts
					.iter()
					.any(|part| matches!(part, ReplyPart::ToolCall { .. })) =>
			{
				wire::StopReason::ToolUse
			},
			StopReason::Completed
				if parts
					.iter()
					.any(|part| matches!(part, ReplyPart::Refusal(_))) =>
			{
				wire::StopReason::Refusal
			},
			StopReason::Completed => wire::StopReason::EndTurn,
			StopReason::StopSequence(_) => wire::StopReason::StopSequence,
			StopReason::Length => wire::StopReason::MaxTokens,
			StopReason::ContentFilter => wire::StopReason::Refusal,
			StopReason::ContextWindow => wire::StopReason::ModelContextWindowExceeded,
		}
	}

	fn render_part(part: ReplyPart) -> wire::ContentBlock {
		match part {
			ReplyPart::Text { text, citations } => wire::ContentBlock::Text(wire::ContentTextBlock {
				text,
				citations: render_citations(citations),
				cache_control: None,
			}),
			ReplyPart::Refusal(text) => wire::ContentBlock::text(text),
			ReplyPart::Reasoning { text, signature } => wire::ContentBlock::Thinking {
				thinking: text,
				signature,
			},
			ReplyPart::ToolCall {
				id,
				name,
				arguments,
			} => wire::ContentBlock::ToolUse {
				id,
				name,
				input: arguments,
				cache_control: None,
			},
		}
	}

	fn render_citations(citations: Vec<Citation>) -> Option<Value> {
		if citations.is_empty() {
			return None;
		}
		// A URL citation has no cited text or replay index; leave them empty rather than invent them.
		let citations = citations
			.into_iter()
			.map(|Citation { url, title }| {
				json!({
					"type": "web_search_result_location",
					"url": url,
					"title": title,
					"cited_text": "",
					"encrypted_index": "",
				})
			})
			.collect();
		Some(Value::Array(citations))
	}

	/// Messages counts cache reads and writes apart from `input_tokens`. Audio counts are not part
	/// of Messages usage; `render` reports them beside it.
	pub fn render_usage(usage: Usage) -> wire::Usage {
		let Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			input_audio_tokens: _,
			output_audio_tokens: _,
		} = usage;
		wire::Usage {
			input_tokens: token_count(
				input_tokens
					.saturating_sub(cache_write_tokens.unwrap_or_default())
					.saturating_sub(cache_read_tokens.unwrap_or_default()),
			),
			output_tokens: token_count(output_tokens),
			cache_creation_input_tokens: cache_write_tokens.map(token_count),
			cache_read_input_tokens: cache_read_tokens.map(token_count),
			..Default::default()
		}
	}

	/// Messages counts tokens as `usize`; a count past its range saturates.
	fn token_count(tokens: u64) -> usize {
		usize::try_from(tokens).unwrap_or(usize::MAX)
	}
}
