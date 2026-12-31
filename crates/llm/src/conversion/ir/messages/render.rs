use std::collections::{BTreeMap, HashMap};

use agent_core::strng;
use base64::Engine;
use serde_json::{Value, json};

use super::source_value;
use crate::AIError;
use crate::conversion::ir::{
	self, CacheMark, Document, DropPath, Drops, Effort, File, ImageDetail, Instructions, Item,
	ItemKind, Location, Part, Reasoning, ReasoningMode, RequestField, Side, Source, TextPart, Tool,
	ToolChoice, ToolResultContent, ToolResultPart, Turn, WriteFromIr, turns,
};
use crate::model_catalog::{self, Catalog};
use crate::types::messages::typed as messages;
use crate::types::thinking_budget_for_anthropic_effort;

/// Messages requires a token limit; this is the one sent when the client gave none.
const DEFAULT_MAX_TOKENS: usize = 4096;

impl WriteFromIr<ir::Request> for messages::Request {
	type Context<'a> = (Catalog<'a>, &'a mut Drops);
	type Error = AIError;

	/// Messages requires system and developer instructions in the system prompt.
	fn from_ir(req: ir::Request, (catalog, dropped): Self::Context<'_>) -> Result<Self, Self::Error> {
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
		let texts = blocks
			.into_iter()
			.map(|messages::SystemContentBlock::Text { text, .. }| text)
			.collect();
		Some(messages::SystemPrompt::Text(ir::join_text(texts)))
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
				// Messages refuses a thinking block without the signature it issued.
				ItemKind::Reasoning { text, signature } => {
					if signature.is_empty() {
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
					thought_signature,
					custom,
					cache,
				} => {
					if let Some((location, _)) = thought_signature {
						self.dropped.unsupported(|| location.to_string());
					}
					// Messages requires tool inputs to be JSON objects.
					let input = ir::object_tool_input(arguments, custom, location, self.dropped);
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
	fn text(&mut self, part: TextPart, path: impl Fn() -> String) -> Option<messages::ContentBlock> {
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

	/// A forced tool choice must still resolve after unsupported tools are dropped.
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
		parallel_tool_calls: Option<RequestField<bool>>,
		has_tools: bool,
	) -> Option<messages::ToolChoice> {
		let disable_parallel_tool_use = parallel_tool_calls.map(|parallel| !parallel.value);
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
				if let Some(parallel_tool_calls) = parallel_tool_calls {
					self.dropped.unsupported(parallel_tool_calls.path);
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
		let Some(budget_tokens) = cap_thinking_budget_to_max_tokens(budget_tokens, max_tokens) else {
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
		Ok((media_type, data)) => source_value("base64", [("media_type", media_type), ("data", data)]),
		Err(url) => source_value("url", [("url", url)]),
	}
}

/// Returns the original URL when it cannot be converted to inline data.
fn split_data_url(mut url: String) -> Result<(String, String), String> {
	let Some((media_type, data)) = ir::parse_data_url(&url) else {
		return Err(url);
	};
	let media_type = media_type.to_string();
	let start = url.len() - data.len();
	Ok((media_type, url.split_off(start)))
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
	let is_object = match node.get("type") {
		Some(Value::String(kind)) => kind == "object",
		Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind.as_str() == Some("object")),
		_ => false,
	};
	if is_object {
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

const ANTHROPIC_MIN_THINKING_BUDGET_TOKENS: u64 = 1024;

pub fn cap_thinking_budget_to_max_tokens(budget_tokens: u64, max_tokens: usize) -> Option<u64> {
	let max_tokens = u64::try_from(max_tokens).unwrap_or(u64::MAX);
	if budget_tokens < ANTHROPIC_MIN_THINKING_BUDGET_TOKENS
		|| max_tokens <= ANTHROPIC_MIN_THINKING_BUDGET_TOKENS
	{
		return None;
	}
	Some(budget_tokens.min(max_tokens - 1))
}
