//! Anthropic Messages: reads and writes requests and replies.

use crate::conversion::ir::Speed;
use crate::types::messages::typed as wire;

pub mod request {
	use std::collections::{BTreeMap, HashMap};

	use agent_core::strng;
	use serde_json::{Map, Value, json};

	use crate::conversion::ir::{
		CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind, Location,
		OutputFormat, Part, Reasoning, ReasoningField, ReasoningMode, Request, Role, Side, Source,
		Speed, TextPart, Tool, ToolChoice, ToolResultContent, ToolResultPart,
	};
	use crate::conversion::{self, GeminiThoughtSignature};
	use crate::model_catalog::{self, Catalog};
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
			speed,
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
			speed: read_speed(speed, dropped),
		})
	}

	fn read_speed(speed: Option<wire::Speed>, dropped: &mut Drops) -> Option<Speed> {
		match speed? {
			wire::Speed::Standard => None,
			wire::Speed::Fast => Some(Speed::Fast),
			wire::Speed::Unknown(_) => {
				dropped.unread(|| "speed".to_string());
				None
			},
		}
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

	/// Messages requires a token limit; this is the one sent when the client gave none.
	const DEFAULT_MAX_TOKENS: usize = 4096;

	/// Writes a Messages request. System and developer turns join the system prompt, and blank
	/// text is left out because Messages rejects it.
	pub fn render(
		req: Request,
		catalog: Catalog<'_>,
		dropped: &mut Drops,
	) -> Result<wire::Request, AIError> {
		let Request {
			model,
			max_output_tokens,
			instructions,
			history,
			temperature,
			top_p,
			top_k,
			stop_sequences,
			stream,
			reasoning,
			output_format,
			metadata,
			tools,
			tool_choice,
			parallel_tool_calls,
			cache,
			speed,
		} = req;
		let model = model.unwrap_or_default();
		let max_tokens = max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
		let mut w = RequestWriter { dropped };

		let (system_turns, history): (Vec<_>, Vec<_>) = history
			.into_iter()
			.partition(|item| item.kind.side() == Side::System);
		let system = w.system(instructions, system_turns);
		let messages = w.messages(history)?;
		let tools = w.tools(tools, tool_choice.as_ref())?;
		let tool_choice = w.tool_choice(tool_choice, parallel_tool_calls, !tools.is_empty());
		let (thinking, effort) = w.reasoning(reasoning, &model, max_tokens, catalog);
		let format = output_format.map(render_output_format);
		let metadata = w.metadata(metadata);
		let cache_control = cache.map(|CacheMark { ttl }| {
			w.drop_ttl(ttl, || "cache_control.ttl".to_string());
			wire::CacheControlEphemeral::Ephemeral { ttl: None }
		});

		Ok(wire::Request {
			messages,
			system,
			model,
			max_tokens,
			stop_sequences,
			stream,
			temperature,
			top_p,
			top_k,
			tools: (!tools.is_empty()).then_some(tools),
			tool_choice,
			metadata,
			thinking,
			output_config: (effort.is_some() || format.is_some())
				.then_some(wire::OutputConfig { effort, format }),
			cache_control,
			speed: speed.map(wire::Speed::from),
		})
	}

	/// State shared while writing one request.
	struct RequestWriter<'a> {
		dropped: &'a mut Drops,
	}

	impl RequestWriter<'_> {
		/// One string unless a block keeps a cache mark, which needs the block form.
		fn system(
			&mut self,
			instructions: Option<Instructions>,
			turns: Vec<Item>,
		) -> Option<wire::SystemPrompt> {
			let mut blocks = Vec::new();
			match instructions {
				None => {},
				Some(Instructions::Text(text)) => {
					self.system_block(unmarked(text), || "system".to_string(), &mut blocks);
				},
				Some(Instructions::Parts(parts)) => {
					for (index, part) in parts.into_iter().enumerate() {
						self.system_block(part, || format!("system[{index}]"), &mut blocks);
					}
				},
			}
			for item in turns {
				let ItemKind::Message { parts, .. } = item.kind else {
					unreachable!("only messages are on the system side");
				};
				for (location, part) in parts {
					match part {
						Part::Text(text) => self.system_block(text, || location.to_string(), &mut blocks),
						Part::Image { .. } | Part::Document(_) | Part::File(_) => {
							self.dropped.unsupported(|| location.to_string());
						},
					}
				}
			}
			if blocks.is_empty() {
				return None;
			}
			let marked = blocks
				.iter()
				.any(|wire::SystemContentBlock::Text { cache_control, .. }| cache_control.is_some());
			if marked {
				return Some(wire::SystemPrompt::Blocks(blocks));
			}
			let texts: Vec<_> = blocks
				.into_iter()
				.map(|wire::SystemContentBlock::Text { text, .. }| text)
				.collect();
			Some(wire::SystemPrompt::Text(texts.join("\n")))
		}

		fn system_block(
			&mut self,
			part: TextPart,
			path: impl Fn() -> String,
			blocks: &mut Vec<wire::SystemContentBlock>,
		) {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if text.trim().is_empty() {
				self.dropped.unsupported(path);
				return;
			}
			if citations.is_some() {
				self.dropped.unsupported(|| format!("{}.citations", path()));
			}
			blocks.push(wire::SystemContentBlock::Text {
				text,
				cache_control: self.cache(cache, path),
			});
		}

		/// Consecutive entries from one side form one message.
		fn messages(&mut self, history: Vec<Item>) -> Result<Vec<wire::Message>, AIError> {
			let mut out = Vec::new();
			let mut history = history.into_iter().peekable();
			while let Some(item) = history.next() {
				let side = item.kind.side();
				let mut turn = vec![item];
				while let Some(next) = history.next_if(|next| next.kind.side() == side) {
					turn.push(next);
				}
				let (role, content) = match side {
					Side::User => (wire::Role::User, self.user_turn(turn)?),
					Side::Assistant => (wire::Role::Assistant, self.assistant_turn(turn)),
					Side::System => unreachable!("system turns join the system prompt"),
				};
				if !content.is_empty() {
					out.push(wire::Message { role, content });
				}
			}
			Ok(out)
		}

		/// Messages requires the results of the previous turn's calls ahead of any other block.
		fn user_turn(&mut self, turn: Vec<Item>) -> Result<Vec<wire::ContentBlock>, AIError> {
			let mut results = Vec::new();
			let mut content = Vec::new();
			for Item { location, kind } in turn {
				match kind {
					ItemKind::Message { parts, .. } => {
						for (location, part) in parts {
							content.extend(self.user_part(location, part)?);
						}
					},
					ItemKind::ToolResult {
						call_id,
						content,
						is_error,
						cache,
					} => results.push(wire::ContentBlock::ToolResult {
						tool_use_id: call_id,
						content: self.tool_result(content, location)?,
						cache_control: self.cache(cache, || location.to_string()),
						is_error,
					}),
					ItemKind::Reasoning { .. }
					| ItemKind::RedactedReasoning { .. }
					| ItemKind::ToolCall { .. } => unreachable!("assistant items are not in a user turn"),
				}
			}
			results.append(&mut content);
			Ok(results)
		}

		fn user_part(
			&mut self,
			location: Location,
			part: Part,
		) -> Result<Option<wire::ContentBlock>, AIError> {
			let path = || location.to_string();
			Ok(match part {
				Part::Text(text) => self.text(text, path),
				Part::Image {
					source,
					detail,
					cache,
				} => {
					if detail.is_some_and(|detail| detail != ImageDetail::Auto) {
						self.dropped.unsupported(|| format!("{location}.detail"));
					}
					Some(wire::ContentBlock::Image(wire::ContentImageBlock {
						source: write_image_source(source)?,
						cache_control: self.cache(cache, path),
					}))
				},
				Part::Document(document) => {
					Some(wire::ContentBlock::Document(self.document(document, path)?))
				},
				Part::File(file) => Some(self.file(file, path)?),
			})
		}

		/// Messages reads a file only from inline data or a URL; it cannot fetch an OpenAI file.
		fn file(
			&mut self,
			file: File,
			path: impl Fn() -> String,
		) -> Result<wire::ContentBlock, AIError> {
			let File {
				data,
				id,
				url,
				filename,
				cache,
			} = file;
			let source = match (data.map(split_data_url), url) {
				(Some(Ok((media_type, data))), _) => {
					source_value("base64", [("media_type", media_type), ("data", data)])
				},
				(None, Some(url)) => url_source(url),
				(Some(Err(_)) | None, _) => {
					return Err(match id {
						Some(id) => AIError::UnsupportedConversion(strng::format!(
							"anthropic path cannot resolve OpenAI file_id ({id}); send file.file_data as an inline data: URI"
						)),
						None => AIError::UnsupportedConversion(strng::literal!(
							"file content part requires file.file_data as an inline base64 data: URI"
						)),
					});
				},
			};
			Ok(wire::ContentBlock::Document(wire::ContentDocumentBlock {
				source,
				cache_control: self.cache(cache, path),
				citations: None,
				context: None,
				title: filename,
			}))
		}

		fn document(
			&mut self,
			document: Document,
			path: impl Fn() -> String,
		) -> Result<wire::ContentDocumentBlock, AIError> {
			let Document {
				source,
				title,
				context,
				citations,
				cache,
			} = document;
			Ok(wire::ContentDocumentBlock {
				source: write_document_source(source)?,
				cache_control: self.cache(cache, path),
				citations,
				context,
				title,
			})
		}

		fn tool_result(
			&mut self,
			content: ToolResultContent,
			location: Location,
		) -> Result<wire::ToolResultContent, AIError> {
			let parts = match content {
				ToolResultContent::Text(text) => return Ok(wire::ToolResultContent::Text(text)),
				ToolResultContent::Parts(parts) => parts,
			};
			let mut out = Vec::with_capacity(parts.len());
			for (index, part) in parts.into_iter().enumerate() {
				let path = || format!("{location}.content[{index}]");
				out.push(match part {
					ToolResultPart::Text(TextPart {
						text,
						citations,
						cache,
					}) => wire::ToolResultContentPart::Text {
						text,
						citations,
						cache_control: self.cache(cache, path),
					},
					ToolResultPart::ToolReference { tool_name, cache } => {
						wire::ToolResultContentPart::ToolReference {
							tool_name,
							cache_control: self.cache(cache, path),
						}
					},
					ToolResultPart::Image { source, cache } => wire::ToolResultContentPart::Image {
						source: write_image_source(source)?,
						cache_control: self.cache(cache, path),
					},
					ToolResultPart::Document(document) => {
						let wire::ContentDocumentBlock {
							source,
							cache_control,
							citations,
							context,
							title,
						} = self.document(document, path)?;
						wire::ToolResultContentPart::Document {
							source,
							cache_control,
							citations,
							context,
							title,
						}
					},
					ToolResultPart::Unread { .. } => continue,
				});
			}
			Ok(wire::ToolResultContent::Array(out))
		}

		/// Reasoning stays where the client put it, which for a replayed turn is ahead of the text.
		fn assistant_turn(&mut self, turn: Vec<Item>) -> Vec<wire::ContentBlock> {
			let mut content = Vec::new();
			for Item { location, kind } in turn {
				let path = || location.to_string();
				match kind {
					ItemKind::Message { parts, .. } => {
						for (location, part) in parts {
							match part {
								Part::Text(text) => content.extend(self.text(text, || location.to_string())),
								Part::Image { .. } | Part::Document(_) | Part::File(_) => {
									self.dropped.unsupported(|| location.to_string());
								},
							}
						}
					},
					// Messages refuses a thinking block without the signature it issued, and another
					// provider's signature means nothing to it.
					ItemKind::Reasoning { text, signature } => {
						if signature.is_empty() || GeminiThoughtSignature::decode(&signature).is_some() {
							self.dropped.unsupported(path);
							continue;
						}
						content.push(wire::ContentBlock::Thinking {
							thinking: text,
							signature,
						});
					},
					ItemKind::RedactedReasoning { data } => {
						content.push(wire::ContentBlock::RedactedThinking { data });
					},
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						cache,
					} => content.push(wire::ContentBlock::ToolUse {
						id,
						name,
						// TODO(mk): Messages refuses an input that is not an object, such as a custom
						// tool's free text or arguments cut off by the token limit.
						input: conversion::tool_arguments_to_input(&arguments),
						cache_control: self.cache(cache, path),
					}),
					ItemKind::ToolResult { .. } => unreachable!("tool results are not in an assistant turn"),
				}
			}
			content
		}

		/// `None` for blank text, which Messages rejects.
		fn text(&mut self, part: TextPart, path: impl Fn() -> String) -> Option<wire::ContentBlock> {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if text.trim().is_empty() {
				self.dropped.unsupported(path);
				return None;
			}
			Some(wire::ContentBlock::Text(wire::ContentTextBlock {
				text,
				citations,
				cache_control: self.cache(cache, path),
			}))
		}

		/// Only function tools reach the model. Fails when the tool choice forces a tool that
		/// was left out.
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
						// TODO(mk): Messages supports strict tools; decide whether to send the flag.
						if strict == Some(true) {
							self
								.dropped
								.unsupported(|| format!("tools[{index}].strict"));
						}
						out.push(wire::Tool::Custom(wire::CustomTool {
							name,
							description,
							// Messages requires a schema even for a tool that takes no arguments.
							input_schema: parameters
								.unwrap_or_else(|| json!({"type": "object", "properties": {}})),
							strict: None,
							cache_control: self.cache(cache, || format!("tools[{index}]")),
						}));
					},
					Tool::Custom { name, .. } => {
						self.dropped.unsupported(|| format!("tools[{index}]"));
						dropped_names.push(name);
					},
					// A server tool belongs to the provider the client wrote for.
					Tool::Server { kind, name, .. } => {
						tracing::warn!(%kind, "unsupported server tool in messages conversion");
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
					"tool_choice requires a tool that messages cannot send"
				)));
			}
			Ok(out)
		}

		/// Messages asks whether to disable parallel calls, and only inside a tool choice.
		fn tool_choice(
			&mut self,
			choice: Option<ToolChoice>,
			parallel_tool_calls: Option<bool>,
			has_tools: bool,
		) -> Option<wire::ToolChoice> {
			let disable_parallel_tool_use = parallel_tool_calls.map(|parallel| !parallel);
			Some(match choice {
				Some(ToolChoice::Auto) => wire::ToolChoice::Auto {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::Required) => wire::ToolChoice::Any {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::Tool(name)) => wire::ToolChoice::Tool {
					name,
					disable_parallel_tool_use,
				},
				None if has_tools && parallel_tool_calls.is_some() => wire::ToolChoice::Auto {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::None) | None => {
					if parallel_tool_calls.is_some() {
						self
							.dropped
							.unsupported(|| "parallel_tool_calls".to_string());
					}
					return choice.map(|_| wire::ToolChoice::None {});
				},
			})
		}

		/// A model the catalog marks for adaptive thinking takes an effort; other models take a
		/// token budget below `max_tokens`.
		fn reasoning(
			&mut self,
			reasoning: Reasoning,
			model: &str,
			max_tokens: usize,
			catalog: Catalog<'_>,
		) -> (Option<wire::ThinkingInput>, Option<wire::ThinkingEffort>) {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			let capabilities = model_catalog::anthropic_thinking_capabilities(model, catalog);
			let effort_value = effort.and_then(|effort| render_effort(effort.value));
			let display_path = display.as_ref().map(|display| display.path);
			let display_value = display.map(|display| display.value);
			match mode.map(|mode| mode.value) {
				None => {
					let (Some(effort), Some(value)) = (effort, effort_value) else {
						return (None, None);
					};
					if capabilities.adaptive {
						return (
							Some(wire::ThinkingInput::Adaptive {
								display: display_value,
							}),
							Some(value),
						);
					}
					let budget = types::thinking_budget_for_anthropic_effort(value);
					(
						self.budget(budget, effort.path, max_tokens, display_value),
						None,
					)
				},
				Some(ReasoningMode::Off) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(|| effort.path.to_string());
					}
					if let Some(path) = display_path {
						self.dropped.unsupported(|| path.to_string());
					}
					(Some(wire::ThinkingInput::Disabled {}), None)
				},
				Some(ReasoningMode::Adaptive) => (
					Some(wire::ThinkingInput::Adaptive {
						display: display_value,
					}),
					effort_value,
				),
				Some(ReasoningMode::Budget {
					tokens,
					fallback_effort,
				}) => {
					if capabilities.adaptive && !capabilities.legacy {
						self.dropped.unsupported(|| tokens.path.to_string());
						return (
							Some(wire::ThinkingInput::Adaptive {
								display: display_value,
							}),
							effort_value.or_else(|| render_effort(fallback_effort)),
						);
					}
					(
						self.budget(tokens.value, tokens.path, max_tokens, display_value),
						effort_value,
					)
				},
			}
		}

		/// Messages takes a budget of at least 1024 tokens and below `max_tokens`.
		fn budget(
			&mut self,
			budget_tokens: u64,
			path: &'static str,
			max_tokens: usize,
			display: Option<String>,
		) -> Option<wire::ThinkingInput> {
			let Some(budget_tokens) =
				conversion::messages::cap_thinking_budget_to_max_tokens(budget_tokens, max_tokens)
			else {
				self.dropped.unsupported(|| path.to_string());
				return None;
			};
			Some(wire::ThinkingInput::Enabled {
				budget_tokens,
				display,
			})
		}

		/// Messages metadata takes only a user ID.
		fn metadata(&mut self, mut metadata: BTreeMap<String, String>) -> Option<wire::Metadata> {
			let user_id = metadata.remove("user_id");
			for key in metadata.keys() {
				self.dropped.unsupported(|| format!("metadata.{key}"));
			}
			user_id.map(|user_id| wire::Metadata {
				fields: HashMap::from([("user_id".to_string(), user_id)]),
			})
		}

		fn cache(
			&mut self,
			cache: Option<CacheMark>,
			path: impl FnOnce() -> String,
		) -> Option<wire::CacheControlEphemeral> {
			let CacheMark { ttl } = cache?;
			self.drop_ttl(ttl, || format!("{}.cache_control.ttl", path()));
			Some(wire::CacheControlEphemeral::Ephemeral { ttl: None })
		}

		// TODO(mk): every lifetime comes from OpenAI (30m/12h), which Messages does not offer (5m/1h).
		// Mapping 30m to 5m and 12h to 1h needs care: Messages rejects a 1h mark after a 5m one.
		fn drop_ttl(&mut self, ttl: Option<String>, path: impl FnOnce() -> String) {
			if ttl.is_some() {
				self.dropped.unsupported(path);
			}
		}
	}

	const fn render_effort(effort: Effort) -> Option<wire::ThinkingEffort> {
		match effort {
			Effort::None => None,
			Effort::Minimal | Effort::Low => Some(wire::ThinkingEffort::Low),
			Effort::Medium => Some(wire::ThinkingEffort::Medium),
			Effort::High => Some(wire::ThinkingEffort::High),
			Effort::Xhigh => Some(wire::ThinkingEffort::Xhigh),
			Effort::Max => Some(wire::ThinkingEffort::Max),
		}
	}

	/// Messages takes only a schema; any JSON object is a schema that allows any properties.
	fn render_output_format(format: OutputFormat) -> wire::OutputFormat {
		let schema = match format {
			OutputFormat::JsonObject => json!({"type": "object", "additionalProperties": true}),
			OutputFormat::JsonSchema { schema, .. } => schema,
		};
		wire::OutputFormat::JsonSchema { schema }
	}

	fn write_image_source(source: Source) -> Result<Value, AIError> {
		Ok(match source {
			Source::Base64 { media_type, data } => {
				source_value("base64", [("media_type", media_type), ("data", data)])
			},
			Source::Url(url) => url_source(url),
			Source::File(id) => source_value("file", [("file_id", id)]),
			Source::Text(_) | Source::Other(_) => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"image source cannot be represented by messages"
				)));
			},
			Source::Incomplete(reason) => {
				return Err(AIError::UnsupportedConversion(strng::new(reason)));
			},
		})
	}

	fn write_document_source(source: Source) -> Result<Value, AIError> {
		Ok(match source {
			Source::Text(data) => source_value(
				"text",
				[("media_type", "text/plain".to_string()), ("data", data)],
			),
			Source::Other(_) => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"document source cannot be represented by messages"
				)));
			},
			source => write_image_source(source)?,
		})
	}

	/// A base64 `data:` URL becomes inline data; any other URL is left for the provider to fetch.
	fn url_source(url: String) -> Value {
		match split_data_url(url) {
			Ok((media_type, data)) => {
				source_value("base64", [("media_type", media_type), ("data", data)])
			},
			Err(url) => source_value("url", [("url", url)]),
		}
	}

	/// The media type and payload of a base64 `data:` URL, moving the payload rather than copying
	/// it. Gives the URL back when it is not one.
	fn split_data_url(mut url: String) -> Result<(String, String), String> {
		let Some((media_type, data)) = conversion::completions::parse_data_url(&url) else {
			return Err(url);
		};
		let media_type = media_type.to_string();
		let start = url.len() - data.len();
		Ok((media_type, url.split_off(start)))
	}

	/// A source object that takes ownership of its fields; `json!` would copy them.
	fn source_value<const N: usize>(kind: &str, fields: [(&str, String); N]) -> Value {
		let mut source = Map::with_capacity(N + 1);
		source.insert("type".to_string(), Value::String(kind.to_string()));
		for (key, value) in fields {
			source.insert(key.to_string(), Value::String(value));
		}
		Value::Object(source)
	}

	fn unmarked(text: String) -> TextPart {
		TextPart {
			text,
			citations: None,
			cache: None,
		}
	}
}

pub mod reply {
	use serde_json::{Value, json};

	use crate::conversion::ir::{Citation, Drops, Reply, ReplyPart, StopReason, Usage};
	use crate::types::messages::typed as wire;

	/// Reads a buffered Messages reply. Server tool blocks are not read: a client of another API
	/// never offered those tools.
	pub fn parse(resp: wire::MessagesResponse, dropped: &mut Drops) -> Reply {
		let wire::MessagesResponse {
			id,
			r#type: _,
			role: _,
			content,
			model,
			stop_reason,
			stop_sequence,
			usage,
			input_audio_tokens,
			output_audio_tokens,
		} = resp;

		let mut parts = Vec::with_capacity(content.len());
		for (index, block) in content.into_iter().enumerate() {
			let path = || format!("content[{index}]");
			parts.push(match block {
				wire::ContentBlock::Text(wire::ContentTextBlock {
					text, citations, ..
				}) => ReplyPart::Text {
					citations: parse_citations(citations, path, dropped),
					text,
				},
				wire::ContentBlock::Thinking {
					thinking,
					signature,
				} => ReplyPart::Reasoning {
					text: thinking,
					signature,
				},
				wire::ContentBlock::ToolUse {
					id, name, input, ..
				} => ReplyPart::ToolCall {
					id,
					name,
					arguments: input,
				},
				wire::ContentBlock::RedactedThinking { .. }
				| wire::ContentBlock::ServerToolUse { .. }
				| wire::ContentBlock::WebSearchToolResult { .. }
				| wire::ContentBlock::ToolResult { .. }
				| wire::ContentBlock::Image(_)
				| wire::ContentBlock::Document(_)
				| wire::ContentBlock::SearchResult(_)
				| wire::ContentBlock::Unknown => {
					dropped.unread(path);
					continue;
				},
			});
		}

		let stop_reason = match stop_reason {
			None | Some(wire::StopReason::EndTurn | wire::StopReason::ToolUse) => StopReason::Completed,
			// Only server tools pause a turn, and this reader leaves their blocks out.
			Some(wire::StopReason::PauseTurn) => StopReason::Completed,
			Some(wire::StopReason::StopSequence) => {
				stop_sequence.map_or(StopReason::Completed, StopReason::StopSequence)
			},
			Some(wire::StopReason::MaxTokens) => StopReason::Length,
			Some(wire::StopReason::Refusal) => StopReason::ContentFilter,
			Some(wire::StopReason::ModelContextWindowExceeded) => StopReason::ContextWindow,
		};

		Reply {
			id,
			model,
			parts,
			stop_reason,
			usage: Some(parse_usage(&usage, input_audio_tokens, output_audio_tokens)),
			speed: super::served_speed(usage.speed.as_ref()),
			service_tier: usage.service_tier,
		}
	}

	/// Only web search citations name a page; other kinds point into the request's documents.
	fn parse_citations(
		citations: Option<Value>,
		path: impl Fn() -> String,
		dropped: &mut Drops,
	) -> Vec<Citation> {
		let Some(Value::Array(citations)) = citations else {
			return Vec::new();
		};
		let mut out = Vec::new();
		for (index, citation) in citations.into_iter().enumerate() {
			match (
				citation.get("type").and_then(Value::as_str),
				citation.get("url").and_then(Value::as_str),
				citation.get("title").and_then(Value::as_str),
			) {
				(Some("web_search_result_location"), Some(url), Some(title)) => out.push(Citation {
					url: url.to_string(),
					title: title.to_string(),
				}),
				_ => dropped.unread(|| format!("{}.citations[{index}]", path())),
			}
		}
		out
	}

	/// Messages counts cache reads and writes apart from `input_tokens`; the IR counts them in it.
	/// A reply that ran several iterations, such as a compaction, is counted across all of them.
	fn parse_usage(
		usage: &wire::Usage,
		input_audio_tokens: Option<usize>,
		output_audio_tokens: Option<usize>,
	) -> Usage {
		let accounting = usage.accounting();
		Usage {
			input_tokens: accounting
				.input_tokens
				.saturating_add(accounting.cache_read_input_tokens.unwrap_or_default())
				.saturating_add(accounting.cache_creation_input_tokens.unwrap_or_default()),
			output_tokens: accounting.output_tokens,
			cache_read_tokens: accounting.cache_read_input_tokens,
			cache_write_tokens: accounting.cache_creation_input_tokens,
			input_audio_tokens: input_audio_tokens.map(|tokens| tokens as u64),
			output_audio_tokens: output_audio_tokens.map(|tokens| tokens as u64),
		}
	}

	/// Every reply part has a Messages form, so nothing is dropped.
	pub fn render(reply: Reply) -> wire::MessagesResponse {
		let Reply {
			id,
			model,
			parts,
			stop_reason,
			usage,
			speed,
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
				speed: speed.map(wire::Speed::from),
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

/// Fast is the only Messages speed above standard, so ultrafast is sent as fast.
impl From<Speed> for wire::Speed {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast | Speed::Ultrafast => wire::Speed::Fast,
		}
	}
}

pub fn served_speed(speed: Option<&wire::Speed>) -> Option<Speed> {
	match speed? {
		wire::Speed::Fast => Some(Speed::Fast),
		wire::Speed::Standard | wire::Speed::Unknown(_) => None,
	}
}

#[cfg(test)]
mod tests;
