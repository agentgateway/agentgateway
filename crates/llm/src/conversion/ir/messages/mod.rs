//! Anthropic Messages: reads and writes requests and replies.

use serde_json::{Value, json};

use crate::conversion::ir::{self, Speed};
use crate::types::messages::typed as messages;

pub mod request {
	use std::collections::{BTreeMap, HashMap};

	use agent_core::strng;
	use base64::Engine;
	use serde_json::{Map, Value, json};

	use crate::conversion::ir::{
		self, CacheMark, Document, DropPath, Drops, Effort, File, ImageDetail, Instructions, Item,
		ItemKind, Location, OutputFormat, Part, ReadIntoIr, Reasoning, ReasoningField, ReasoningMode,
		Role, Side, Source, Speed, TextPart, Tool, ToolChoice, ToolResultContent, ToolResultPart, Turn,
		WriteFromIr, turns,
	};
	use crate::conversion::{self, GeminiThoughtSignature};
	use crate::model_catalog::{self, Catalog};
	use crate::types::messages::typed as messages;
	use crate::types::{anthropic_effort_for_thinking_budget, thinking_budget_for_anthropic_effort};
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

		/// Reads a Messages request. Fails only on input that cannot be translated at all.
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
						arguments: serde_json::to_string(&input).map_err(AIError::RequestMarshal)?,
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
			Some(messages::ThinkingInput::Adaptive { display }) => {
				(Some(ReasoningMode::Adaptive), display)
			},
			Some(messages::ThinkingInput::Enabled {
				budget_tokens,
				display,
			}) => (
				Some(ReasoningMode::Budget {
					tokens: ReasoningField::new(budget_tokens, "thinking.budget_tokens"),
					fallback_effort: anthropic_effort_for_thinking_budget(budget_tokens).into(),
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

	/// Messages asks whether to disable parallel calls; the model keeps whether to allow them.
	fn read_tool_choice(choice: messages::ToolChoice) -> (ToolChoice, Option<bool>) {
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
		(choice, disable_parallel_tool_use.map(|disable| !disable))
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

	impl WriteFromIr<ir::Request> for messages::Request {
		type Context<'a> = (Catalog<'a>, &'a mut Drops);
		type Error = AIError;

		/// Writes a Messages request. System and developer turns join the system prompt, and blank
		/// text is left out because Messages rejects it.
		fn from_ir(
			req: ir::Request,
			(catalog, dropped): Self::Context<'_>,
		) -> Result<Self, Self::Error> {
			let mut writer = Writer { dropped };
			let ir::Request {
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
				user_id,
				metadata,
				tools,
				tool_choice,
				parallel_tool_calls,
				cache,
				speed,
				service_tier,
			} = req;
			if service_tier.is_some() && speed.is_none() {
				writer.dropped.unsupported("service_tier");
			}
			let model = model.unwrap_or_default();
			let max_tokens = max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

			let (system_turns, history): (Vec<_>, Vec<_>) = history
				.into_iter()
				.partition(|item| item.kind.side() == Side::System);
			let system = writer.system(instructions, system_turns);
			let messages = writer.messages(history)?;
			let tools = writer.tools(tools, tool_choice.as_ref())?;
			let tool_choice = writer.tool_choice(tool_choice, parallel_tool_calls, !tools.is_empty());
			let (thinking, effort) = writer.reasoning(reasoning, &model, max_tokens, catalog);
			let format = output_format.map(messages::OutputFormat::from);
			let metadata = writer.metadata(user_id, &metadata);
			let cache_control = cache.map(|CacheMark { ttl }| {
				writer.drop_ttl(ttl.as_deref(), "cache_control.ttl");
				messages::CacheControlEphemeral::Ephemeral { ttl: None }
			});

			Ok(Self {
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
					.then_some(messages::OutputConfig { effort, format }),
				cache_control,
				speed: speed.map(messages::Speed::from),
			})
		}
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
	}

	impl Writer<'_> {
		/// One string unless a block keeps a cache mark, which needs the block form.
		fn system(
			&mut self,
			instructions: Option<Instructions>,
			turns: Vec<Item>,
		) -> Option<messages::SystemPrompt> {
			let mut blocks = Vec::new();
			match instructions {
				None => {},
				Some(Instructions::Text(text)) => {
					self.system_block(text.into(), || "system".to_string(), &mut blocks);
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
						Part::Unread { .. } => {},
					}
				}
			}
			if blocks.is_empty() {
				return None;
			}
			let marked = blocks
				.iter()
				.any(|messages::SystemContentBlock::Text { cache_control, .. }| cache_control.is_some());
			if marked {
				return Some(messages::SystemPrompt::Blocks(blocks));
			}
			let texts: Vec<_> = blocks
				.into_iter()
				.map(|messages::SystemContentBlock::Text { text, .. }| text)
				.collect();
			Some(messages::SystemPrompt::Text(texts.join("\n")))
		}

		fn system_block(
			&mut self,
			part: TextPart,
			path: impl Fn() -> String,
			blocks: &mut Vec<messages::SystemContentBlock>,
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
			blocks.push(messages::SystemContentBlock::Text {
				text,
				cache_control: self.cache(cache, path),
			});
		}

		/// Consecutive entries from one side form one message.
		fn messages(&mut self, history: Vec<Item>) -> Result<Vec<messages::Message>, AIError> {
			let mut out = Vec::new();
			for Turn { side, items } in turns(history) {
				let (role, content) = match side {
					Side::User => (messages::Role::User, self.user_turn(items)?),
					Side::Assistant => (messages::Role::Assistant, self.assistant_turn(items)),
					Side::System => unreachable!("system turns join the system prompt"),
				};
				if !content.is_empty() {
					out.push(messages::Message { role, content });
				}
			}
			Ok(out)
		}

		/// Messages requires the results of the previous turn's calls ahead of any other block.
		fn user_turn(&mut self, turn: Vec<Item>) -> Result<Vec<messages::ContentBlock>, AIError> {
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
					} => results.push(messages::ContentBlock::ToolResult {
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
		) -> Result<Option<messages::ContentBlock>, AIError> {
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
					Some(messages::ContentBlock::Image(messages::ContentImageBlock {
						source: write_image_source(source)?,
						cache_control: self.cache(cache, path),
					}))
				},
				Part::Document(document) => Some(messages::ContentBlock::Document(
					self.document(document, path)?,
				)),
				Part::File(file) => Some(self.file(file, path)?),
				Part::Unread { .. } => None,
			})
		}

		/// Messages reads a file only from inline data or a URL; it cannot fetch an OpenAI file.
		fn file(
			&mut self,
			file: File,
			path: impl Fn() -> String,
		) -> Result<messages::ContentBlock, AIError> {
			let File {
				data,
				id,
				url,
				filename,
				cache,
			} = file;
			let source = match (data.map(split_data_url), url.map(split_data_url)) {
				(Some(Ok((media_type, data))), _) | (None, Some(Ok((media_type, data)))) => {
					inline_file_source(&media_type, data, filename.as_deref())?
				},
				(None, Some(Err(url))) => source_value("url", [("url", url)]),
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
			Ok(messages::ContentBlock::Document(
				messages::ContentDocumentBlock {
					source,
					cache_control: self.cache(cache, path),
					citations: None,
					context: None,
					title: filename,
				},
			))
		}

		fn document(
			&mut self,
			document: Document,
			path: impl Fn() -> String,
		) -> Result<messages::ContentDocumentBlock, AIError> {
			let Document {
				source,
				title,
				context,
				citations,
				cache,
			} = document;
			Ok(messages::ContentDocumentBlock {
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
		) -> Result<messages::ToolResultContent, AIError> {
			let parts = match content {
				ToolResultContent::Text(text) => return Ok(messages::ToolResultContent::Text(text)),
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
					}) => messages::ToolResultContentPart::Text {
						text,
						citations,
						cache_control: self.cache(cache, path),
					},
					ToolResultPart::ToolReference { tool_name, cache } => {
						messages::ToolResultContentPart::ToolReference {
							tool_name,
							cache_control: self.cache(cache, path),
						}
					},
					ToolResultPart::Image { source, cache } => messages::ToolResultContentPart::Image {
						source: write_image_source(source)?,
						cache_control: self.cache(cache, path),
					},
					ToolResultPart::Document(document) => {
						let messages::ContentDocumentBlock {
							source,
							cache_control,
							citations,
							context,
							title,
						} = self.document(document, path)?;
						messages::ToolResultContentPart::Document {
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
			Ok(messages::ToolResultContent::Array(out))
		}

		/// Reasoning stays where the client put it, which for a replayed turn is ahead of the text.
		fn assistant_turn(&mut self, turn: Vec<Item>) -> Vec<messages::ContentBlock> {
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
								Part::Unread { .. } => {},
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
						content.push(messages::ContentBlock::Thinking {
							thinking: text,
							signature,
						});
					},
					ItemKind::RedactedReasoning { data } => {
						content.push(messages::ContentBlock::RedactedThinking { data });
					},
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						custom,
						cache,
					} => {
						// Messages requires tool inputs to be JSON objects.
						let input = if custom {
							json!({ "input": arguments })
						} else {
							match conversion::tool_arguments_to_input(&arguments) {
								input @ Value::Object(_) => input,
								_ => {
									self.dropped.unsupported(|| format!("{location}.arguments"));
									json!({})
								},
							}
						};
						content.push(messages::ContentBlock::ToolUse {
							id,
							name,
							input,
							cache_control: self.cache(cache, path),
						});
					},
					ItemKind::ToolResult { .. } => unreachable!("tool results are not in an assistant turn"),
				}
			}
			content
		}

		/// `None` for blank text, which Messages rejects.
		fn text(
			&mut self,
			part: TextPart,
			path: impl Fn() -> String,
		) -> Option<messages::ContentBlock> {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if text.trim().is_empty() {
				self.dropped.unsupported(path);
				return None;
			}
			Some(messages::ContentBlock::Text(messages::ContentTextBlock {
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
		) -> Result<Vec<messages::Tool>, AIError> {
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
						out.push(messages::Tool::Custom(messages::CustomTool {
							name,
							description,
							// Messages requires a schema even for a tool that takes no arguments, and a strict
							// tool's schema must forbid additional properties.
							input_schema: parameters.unwrap_or_else(
								|| json!({"type": "object", "properties": {}, "additionalProperties": false}),
							),
							strict,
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
				Some(ToolChoice::Custom(_)) => true,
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
		) -> Option<messages::ToolChoice> {
			let disable_parallel_tool_use = parallel_tool_calls.map(|parallel| !parallel);
			Some(match choice {
				Some(ToolChoice::Auto) => messages::ToolChoice::Auto {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::Required) => messages::ToolChoice::Any {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::Tool(name)) => messages::ToolChoice::Tool {
					name,
					disable_parallel_tool_use,
				},
				Some(ToolChoice::Custom(_)) => unreachable!("the writer refuses a custom tool choice"),
				None if has_tools && parallel_tool_calls.is_some() => messages::ToolChoice::Auto {
					disable_parallel_tool_use,
				},
				Some(ToolChoice::None) | None => {
					if parallel_tool_calls.is_some() {
						self.dropped.unsupported("parallel_tool_calls");
					}
					return choice.map(|_| messages::ToolChoice::None {});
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
		) -> (
			Option<messages::ThinkingInput>,
			Option<messages::ThinkingEffort>,
		) {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			let capabilities = model_catalog::anthropic_thinking_capabilities(model, catalog);
			let effort_value = effort.and_then(|effort| write_effort(effort.value));
			let display_path = display.as_ref().map(|display| display.path);
			let display_value = display.map(|display| display.value);
			match mode.map(|mode| mode.value) {
				None | Some(ReasoningMode::Effort) => {
					let (Some(effort), Some(value)) = (effort, effort_value) else {
						return (None, None);
					};
					if capabilities.adaptive {
						return (
							Some(messages::ThinkingInput::Adaptive {
								display: display_value,
							}),
							Some(value),
						);
					}
					let budget = thinking_budget_for_anthropic_effort(value);
					(
						self.budget(budget, effort.path, max_tokens, display_value),
						None,
					)
				},
				Some(mode @ (ReasoningMode::Off | ReasoningMode::BetweenTools)) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(effort.path);
					}
					if let Some(path) = display_path {
						self.dropped.unsupported(path);
					}
					let thinking = match mode {
						ReasoningMode::BetweenTools => messages::ThinkingInput::BetweenTools {},
						_ => messages::ThinkingInput::Disabled {},
					};
					(Some(thinking), None)
				},
				Some(ReasoningMode::Adaptive) => (
					Some(messages::ThinkingInput::Adaptive {
						display: display_value,
					}),
					effort_value,
				),
				Some(ReasoningMode::Budget {
					tokens,
					fallback_effort,
				}) => {
					if capabilities.adaptive && !capabilities.legacy {
						self.dropped.unsupported(tokens.path);
						return (
							Some(messages::ThinkingInput::Adaptive {
								display: display_value,
							}),
							effort_value.or_else(|| write_effort(fallback_effort)),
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
		) -> Option<messages::ThinkingInput> {
			let Some(budget_tokens) =
				conversion::messages::cap_thinking_budget_to_max_tokens(budget_tokens, max_tokens)
			else {
				self.dropped.unsupported(path);
				return None;
			};
			Some(messages::ThinkingInput::Enabled {
				budget_tokens,
				display,
			})
		}

		/// Messages metadata takes only a user ID.
		fn metadata(
			&mut self,
			user_id: Option<String>,
			metadata: &BTreeMap<String, String>,
		) -> Option<messages::Metadata> {
			for key in metadata.keys() {
				self.dropped.unsupported(|| format!("metadata.{key}"));
			}
			user_id.map(|user_id| messages::Metadata {
				fields: HashMap::from([("user_id".to_string(), user_id)]),
			})
		}

		fn cache(
			&mut self,
			cache: Option<CacheMark>,
			path: impl FnOnce() -> String,
		) -> Option<messages::CacheControlEphemeral> {
			let CacheMark { ttl } = cache?;
			self.drop_ttl(ttl.as_deref(), || format!("{}.cache_control.ttl", path()));
			Some(messages::CacheControlEphemeral::Ephemeral { ttl: None })
		}

		// TODO(mk): every lifetime comes from OpenAI (30m/12h), which Messages does not offer (5m/1h).
		// Mapping 30m to 5m and 12h to 1h needs care: Messages rejects a 1h mark after a 5m one.
		fn drop_ttl(&mut self, ttl: Option<&str>, path: impl DropPath) {
			if ttl.is_some() {
				self.dropped.unsupported(path);
			}
		}
	}

	pub(in crate::conversion::ir) const fn write_effort(
		effort: Effort,
	) -> Option<messages::ThinkingEffort> {
		match effort {
			Effort::None => None,
			Effort::Minimal | Effort::Low => Some(messages::ThinkingEffort::Low),
			Effort::Medium => Some(messages::ThinkingEffort::Medium),
			Effort::High => Some(messages::ThinkingEffort::High),
			Effort::Xhigh => Some(messages::ThinkingEffort::Xhigh),
			Effort::Max => Some(messages::ThinkingEffort::Max),
		}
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

	// Messages accepts inline PDFs and plain text. Use the extension for missing or generic MIME types.
	fn inline_file_source(
		media_type: &str,
		data: String,
		filename: Option<&str>,
	) -> Result<Value, AIError> {
		let generic =
			media_type.is_empty() || media_type.eq_ignore_ascii_case("application/octet-stream");
		let effective = filename
			.filter(|_| generic)
			.and_then(|name| mime_guess::from_path(name).first_raw())
			.unwrap_or(media_type)
			.to_ascii_lowercase();
		if effective == "application/pdf" {
			return Ok(source_value(
				"base64",
				[("media_type", effective), ("data", data)],
			));
		}
		if effective.starts_with("text/") {
			let text = base64::engine::general_purpose::STANDARD
				.decode(&data)
				.ok()
				.and_then(|bytes| String::from_utf8(bytes).ok())
				.ok_or_else(|| {
					AIError::UnsupportedConversion(strng::literal!(
						"text file is not base64-encoded UTF-8; messages cannot send it"
					))
				})?;
			return Ok(source_value(
				"text",
				[("media_type", "text/plain".to_string()), ("data", text)],
			));
		}
		Err(AIError::UnsupportedConversion(strng::format!(
			"file of type {media_type} cannot be sent to messages; send a PDF or a text file"
		)))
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
}

pub mod reply {
	use std::collections::HashSet;

	use serde_json::{Value, json};

	use super::{token_count, write_citations};
	use crate::conversion::ir::{
		self, Citation, Drops, ReadIntoIr, ReplyPart, StopReason, ToolArguments, Usage, WriteFromIr,
	};
	use crate::conversion::{self, GeminiThoughtSignature};
	use crate::types::messages::typed as messages;

	impl ReadIntoIr<ir::Reply> for messages::MessagesResponse {
		type Context<'a> = &'a mut Drops;
		type Error = std::convert::Infallible;

		/// Reads a buffered Messages reply. Server tool blocks are not read: a client of another API
		/// never offered those tools.
		fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Reply, Self::Error> {
			let mut reader = Reader { dropped };
			let Self {
				id,
				content,
				model,
				stop_reason,
				stop_sequence,
				usage,
				input_audio_tokens,
				output_audio_tokens,
				..
			} = self;

			let mut parts = Vec::with_capacity(content.len());
			for (index, block) in content.into_iter().enumerate() {
				let path = || format!("content[{index}]");
				parts.push(match block {
					messages::ContentBlock::Text(messages::ContentTextBlock {
						text, citations, ..
					}) => ReplyPart::Text {
						citations: reader.read_citations(citations, path),
						text,
					},
					messages::ContentBlock::Thinking {
						thinking,
						signature,
					} => ReplyPart::Reasoning {
						text: thinking,
						signature,
					},
					messages::ContentBlock::RedactedThinking { data } => {
						ReplyPart::RedactedReasoning { data }
					},
					messages::ContentBlock::ToolUse {
						id, name, input, ..
					} => ReplyPart::ToolCall {
						id,
						name,
						arguments: ToolArguments(input.to_string()),
					},
					messages::ContentBlock::ServerToolUse { .. }
					| messages::ContentBlock::WebSearchToolResult { .. }
					| messages::ContentBlock::ToolResult { .. }
					| messages::ContentBlock::Image(_)
					| messages::ContentBlock::Document(_)
					| messages::ContentBlock::SearchResult(_)
					| messages::ContentBlock::Unknown => {
						reader.dropped.unread(path);
						continue;
					},
				});
			}

			let stop_reason = match stop_reason {
				// A server-tool pause also ends the turn because its tool blocks were dropped.
				None
				| Some(
					messages::StopReason::EndTurn
					| messages::StopReason::ToolUse
					| messages::StopReason::PauseTurn,
				) => StopReason::Completed,
				Some(messages::StopReason::StopSequence) => StopReason::StopSequence(stop_sequence),
				Some(messages::StopReason::MaxTokens) => StopReason::Length,
				Some(messages::StopReason::Refusal) => StopReason::ContentFilter,
				Some(messages::StopReason::ModelContextWindowExceeded) => StopReason::ContextWindow,
			};

			Ok(ir::Reply {
				id,
				model,
				parts,
				stop_reason,
				usage: Some(read_usage(&usage, input_audio_tokens, output_audio_tokens)),
				speed: super::read_served_speed(usage.speed.as_ref()),
				service_tier: usage.service_tier,
			})
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
	}

	impl Reader<'_> {
		/// Only web search citations name a page; other kinds point into the request's documents.
		fn read_citations(
			&mut self,
			citations: Option<Value>,
			path: impl Fn() -> String,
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
					_ => self
						.dropped
						.unread(|| format!("{}.citations[{index}]", path())),
				}
			}
			out
		}
	}

	/// Messages counts cache reads and writes apart from `input_tokens`; the IR counts them in it.
	/// A reply that ran several iterations, such as a compaction, is counted across all of them.
	fn read_usage(
		usage: &messages::Usage,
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
			reasoning_tokens: None,
			input_audio_tokens: input_audio_tokens.map(|tokens| tokens as u64),
			output_audio_tokens: output_audio_tokens.map(|tokens| tokens as u64),
		}
	}

	/// How the reply is written where its callers differ.
	#[derive(Debug, Clone, Copy, Default)]
	pub struct ReplyOptions {
		/// Send every tool call, passing input that is not an object as parsed JSON or a string,
		/// instead of leaving the call out.
		pub keep_unparsed_tool_input: bool,
	}

	impl WriteFromIr<ir::Reply> for messages::MessagesResponse {
		type Context<'a> = (ReplyOptions, &'a mut Drops);
		type Error = std::convert::Infallible;

		fn from_ir(
			reply: ir::Reply,
			(options, dropped): Self::Context<'_>,
		) -> Result<Self, Self::Error> {
			let mut writer = Writer {
				dropped,
				keep_unparsed_tool_input: options.keep_unparsed_tool_input,
			};
			let ir::Reply {
				id,
				model,
				parts,
				stop_reason,
				usage,
				speed,
				service_tier,
			} = reply;
			let refused = parts
				.iter()
				.any(|part| matches!(part, ReplyPart::Refusal(_)));
			let mut content: Vec<_> = parts
				.into_iter()
				.filter_map(|part| writer.content_block(part))
				.collect();
			// A Gemini signature attests to its tool call, so it goes with a call left out.
			let calls: HashSet<String> = content
				.iter()
				.filter_map(|block| match block {
					messages::ContentBlock::ToolUse { id, .. } => Some(id.clone()),
					_ => None,
				})
				.collect();
			content.retain(|block| match block {
				messages::ContentBlock::Thinking { signature, .. } => {
					GeminiThoughtSignature::decode(signature)
						.is_none_or(|carrier| calls.contains(&carrier.call_id))
				},
				_ => true,
			});
			// Count only calls the client receives: a turn whose calls were all left out does not end in
			// `tool_use`.
			let calls_tool = content
				.iter()
				.any(|block| matches!(block, messages::ContentBlock::ToolUse { .. }));
			let (stop_reason, stop_sequence) = match stop_reason {
				StopReason::StopSequence(sequence) => (messages::StopReason::StopSequence, sequence),
				reason => (write_stop_reason(&reason, calls_tool, refused), None),
			};
			Ok(Self {
				content,
				stop_reason: Some(stop_reason),
				stop_sequence,
				usage: messages::Usage {
					service_tier: service_tier.and_then(|tier| writer.service_tier(&tier)),
					speed: speed.map(messages::Speed::from),
					..usage.map_or_default(messages::Usage::from)
				},
				input_audio_tokens: usage.and_then(|usage| usage.input_audio_tokens.map(token_count)),
				output_audio_tokens: usage.and_then(|usage| usage.output_audio_tokens.map(token_count)),
				..Self::start(id, model)
			})
		}
	}

	/// A completed turn with a tool call or refusal has its own stop reason.
	pub const fn write_stop_reason(
		reason: &StopReason,
		calls_tool: bool,
		refused: bool,
	) -> messages::StopReason {
		match reason {
			StopReason::Completed if calls_tool => messages::StopReason::ToolUse,
			StopReason::Completed if refused => messages::StopReason::Refusal,
			StopReason::Completed => messages::StopReason::EndTurn,
			StopReason::StopSequence(_) => messages::StopReason::StopSequence,
			StopReason::ToolUse => messages::StopReason::ToolUse,
			StopReason::Length => messages::StopReason::MaxTokens,
			StopReason::ContentFilter => messages::StopReason::Refusal,
			StopReason::ContextWindow => messages::StopReason::ModelContextWindowExceeded,
		}
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
		keep_unparsed_tool_input: bool,
	}

	impl Writer<'_> {
		/// Messages names only `standard`, `priority` and `batch`; `default` is OpenAI's `standard`.
		fn service_tier(&mut self, tier: &str) -> Option<String> {
			let tier = match tier {
				"standard" | "default" => "standard",
				"priority" => "priority",
				"batch" => "batch",
				_ => {
					self.dropped.unsupported("service_tier");
					return None;
				},
			};
			Some(tier.to_string())
		}

		/// Messages takes tool input only as an object, so a call with cut-off or non-object arguments
		/// is left out unless `keep_unparsed_tool_input` is set.
		fn content_block(&mut self, part: ReplyPart) -> Option<messages::ContentBlock> {
			let block = match part {
				// Messages refuses an empty text block when the client sends the turn back.
				ReplyPart::Text { text, .. } if text.is_empty() => return None,
				ReplyPart::Text { text, citations } => {
					messages::ContentBlock::Text(messages::ContentTextBlock {
						text,
						citations: write_citations(citations),
						cache_control: None,
					})
				},
				ReplyPart::Refusal(text) => messages::ContentBlock::text(text),
				ReplyPart::Reasoning { text, signature } => messages::ContentBlock::Thinking {
					thinking: text,
					signature,
				},
				ReplyPart::RedactedReasoning { data } => messages::ContentBlock::RedactedThinking { data },
				ReplyPart::Image { media_type, data } => {
					messages::ContentBlock::Image(messages::ContentImageBlock {
						source: json!({"type": "base64", "media_type": media_type, "data": data}),
						cache_control: None,
					})
				},
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
				} if self.keep_unparsed_tool_input => messages::ContentBlock::ToolUse {
					input: conversion::tool_arguments_to_input(&arguments.0),
					id,
					name,
					cache_control: None,
				},
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
				} => {
					let Some(input) = arguments.to_object() else {
						// TODO(mk): Record the provider's path, such as `choices[0].message.tool_calls[1]`,
						// as the reader did before; an id alone is ambiguous when ids repeat.
						self.dropped.unsupported(|| format!("tool call {id}"));
						return None;
					};
					messages::ContentBlock::ToolUse {
						input,
						id,
						name,
						cache_control: None,
					}
				},
			};
			Some(block)
		}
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

impl From<messages::ThinkingEffort> for ir::Effort {
	fn from(effort: messages::ThinkingEffort) -> Self {
		match effort {
			messages::ThinkingEffort::Low => Self::Low,
			messages::ThinkingEffort::Medium => Self::Medium,
			messages::ThinkingEffort::High => Self::High,
			messages::ThinkingEffort::Xhigh => Self::Xhigh,
			messages::ThinkingEffort::Max => Self::Max,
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

/// Messages takes only a schema; any JSON object is a schema that allows any properties.
impl From<ir::OutputFormat> for messages::OutputFormat {
	fn from(format: ir::OutputFormat) -> Self {
		let mut schema = match format {
			ir::OutputFormat::JsonObject => json!({"type": "object", "additionalProperties": true}),
			ir::OutputFormat::JsonSchema { schema, .. } => schema,
		};
		normalize_output_schema(&mut schema);
		Self::JsonSchema { schema }
	}
}

fn normalize_output_schema(schema: &mut Value) {
	let Some(node) = schema.as_object_mut() else {
		return;
	};
	if node.get("type").and_then(Value::as_str) == Some("object") {
		node
			.entry("additionalProperties")
			.or_insert(Value::Bool(false));
		node.remove("propertyOrdering");
	}
	for key in ["properties", "$defs", "definitions"] {
		if let Some(Value::Object(children)) = node.get_mut(key) {
			for child in children.values_mut() {
				normalize_output_schema(child);
			}
		}
	}
	for key in ["anyOf", "allOf"] {
		if let Some(Value::Array(children)) = node.get_mut(key) {
			for child in children {
				normalize_output_schema(child);
			}
		}
	}
	if let Some(child) = node.get_mut("items") {
		normalize_output_schema(child);
	}
}

/// Messages counts cache reads and writes apart from `input_tokens`. Audio counts are not part
/// of Messages usage; the reply writer reports them beside it.
impl From<ir::Usage> for messages::Usage {
	fn from(usage: ir::Usage) -> Self {
		let ir::Usage {
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens: _,
			input_audio_tokens: _,
			output_audio_tokens: _,
		} = usage;
		Self {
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
}

fn write_citations(citations: Vec<ir::Citation>) -> Option<Value> {
	if citations.is_empty() {
		return None;
	}
	// A URL citation has no cited text or replay index; leave them empty rather than invent them.
	let citations = citations
		.into_iter()
		.map(|ir::Citation { url, title }| {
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

/// Messages counts tokens as `usize`; a count past its range saturates.
fn token_count(tokens: u64) -> usize {
	usize::try_from(tokens).unwrap_or(usize::MAX)
}

/// Fast is the only Messages speed above standard, so ultrafast is sent as fast.
impl From<Speed> for messages::Speed {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast | Speed::Ultrafast => Self::Fast,
		}
	}
}

pub fn read_served_speed(speed: Option<&messages::Speed>) -> Option<Speed> {
	match speed? {
		messages::Speed::Fast => Some(Speed::Fast),
		messages::Speed::Standard | messages::Speed::Unknown(_) => None,
	}
}

#[cfg(test)]
mod tests;
