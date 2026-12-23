use std::collections::HashSet;

use agent_core::strng;
use serde_json::{Map, Value, json};

use super::{item_id, unsupported};
use crate::AIError;
use crate::conversion::ir::{
	self, CacheMark, Document, Drops, Effort, ImageDetail, Instructions, Item, ItemKind, Location,
	Part, Reasoning, ReasoningMode, Role, Source, TextPart, Tool, ToolResultContent, ToolResultPart,
	WriteFromIr, base64_data_url, join_text, keep_cache, object,
};
use crate::types::responses::{
	RawInputItem, Request as PassthroughRequest, RequestInput, RequestReasoning, typed as responses,
};

impl WriteFromIr<ir::Request> for PassthroughRequest {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	fn from_ir(req: ir::Request, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer {
			dropped,
			supports_cache: ir::supports_prompt_cache_breakpoint(
				req.model.as_deref().unwrap_or_default(),
			),
			custom_calls: HashSet::new(),
		};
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
			mut metadata,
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
		let model_name = model.as_deref().unwrap_or_default();

		// Responses lacks these; drop them rather than fail the request (#2662).
		if !stop_sequences.is_empty() {
			writer.dropped.unsupported("stop_sequences");
		}
		if top_k.is_some() {
			writer.dropped.unsupported("top_k");
		}
		if cache.is_some() {
			writer.dropped.unsupported("cache_control");
		}

		let (instructions, mut input) = writer.instructions(instructions);
		let reasoning = writer.reasoning(model_name, reasoning);

		let mut rest = Map::new();
		if let Some(format) = output_format {
			let text = responses::ResponseTextParam {
				format: format.into(),
				verbosity: None,
			};
			rest.insert("text".to_string(), json!(text));
		}
		if let Some(user_id) = user_id {
			metadata.entry("user_id".to_string()).or_insert(user_id);
		}
		if !metadata.is_empty() {
			let metadata = metadata
				.into_iter()
				.map(|(key, value)| (key, Value::String(value)))
				.collect();
			rest.insert("metadata".to_string(), Value::Object(metadata));
		}
		let tools = writer.tools(tools);
		if !tools.is_empty() {
			rest.insert("tools".to_string(), Value::Array(tools));
		}
		if let Some(choice) = tool_choice {
			rest.insert(
				"tool_choice".to_string(),
				json!(responses::ToolChoiceParam::from(choice)),
			);
		}
		if let Some(parallel_tool_calls) = parallel_tool_calls {
			rest.insert(
				"parallel_tool_calls".to_string(),
				Value::Bool(parallel_tool_calls.value),
			);
		}
		if let Some(speed) = speed {
			rest.insert(
				"service_tier".to_string(),
				json!(responses::ServiceTierResponses::from(speed)),
			);
		}

		for item in history {
			writer.item(item, &mut input)?;
		}

		let max_output_tokens = max_output_tokens
			.map(|tokens| {
				u32::try_from(tokens).map_err(|_| {
					AIError::UnsupportedConversion(strng::literal!(
						"max output tokens exceed responses max_output_tokens range"
					))
				})
			})
			.transpose()?;

		Ok(Self {
			input: RequestInput::Items(input),
			model,
			moderation: None,
			max_output_tokens,
			temperature,
			top_p,
			stream: Some(stream),
			instructions,
			vendor_extensions: None,
			reasoning,
			rest: Value::Object(rest),
		})
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	supports_cache: bool,
	/// IDs of custom tool calls in the history, whose results need the matching item type.
	custom_calls: HashSet<String>,
}

impl Writer<'_> {
	/// Use system message blocks when the instructions need cache breakpoints.
	fn instructions(
		&mut self,
		instructions: Option<Instructions>,
	) -> (Option<String>, Vec<RawInputItem>) {
		let parts = match instructions {
			None => return (None, Vec::new()),
			Some(Instructions::Text(text)) => return ((!text.is_empty()).then_some(text), Vec::new()),
			Some(Instructions::Parts(parts)) => parts,
		};
		let has_cache = parts.iter().any(|part| part.cache.is_some());
		if self.supports_cache && has_cache {
			let content = parts
				.into_iter()
				.enumerate()
				.map(|(index, part)| self.input_text(part, || format!("system[{index}]")))
				.collect();
			let mut input = Vec::new();
			push_input_message(responses::InputRole::System, content, &mut input);
			return (None, input);
		}
		let mut texts = Vec::with_capacity(parts.len());
		for (index, part) in parts.into_iter().enumerate() {
			if part.cache.is_some() {
				self
					.dropped
					.unsupported(|| format!("system[{index}].cache_control"));
			}
			texts.push(part.text);
		}
		let instructions = join_text(texts);
		(
			(!instructions.is_empty()).then_some(instructions),
			Vec::new(),
		)
	}

	/// Responses takes only an effort: a budget uses its fallback, adaptive defaults to `high`.
	fn reasoning(&mut self, model: &str, reasoning: Reasoning) -> Option<RequestReasoning> {
		let Reasoning {
			mode,
			effort,
			display,
		} = reasoning;
		if !ir::supports_reasoning_effort(model) {
			// Dropping the mode covers its display.
			if let Some(mode) = mode.filter(|mode| {
				!matches!(
					mode.value,
					ReasoningMode::Off | ReasoningMode::BetweenTools | ReasoningMode::Effort
				)
			}) {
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
		let effort_value = effort.map(|effort| effort.value);
		let rendered = match mode.map(|mode| mode.value) {
			None | Some(ReasoningMode::Effort) => effort_value,
			Some(ReasoningMode::Off | ReasoningMode::BetweenTools) => {
				if let Some(effort) = effort {
					self.dropped.unsupported(effort.path);
				}
				return None;
			},
			Some(ReasoningMode::Adaptive) => Some(effort_value.unwrap_or(Effort::High)),
			Some(ReasoningMode::Budget {
				tokens,
				fallback_effort,
			}) => {
				if effort.is_some() {
					self.dropped.unsupported(tokens.path);
				}
				Some(effort_value.unwrap_or(fallback_effort))
			},
		};
		rendered.map(|effort| RequestReasoning {
			effort: Some(<&str>::from(effort).to_owned()),
			rest: Value::Object(Map::new()),
		})
	}

	fn tools(&mut self, tools: Vec<Tool>) -> Vec<Value> {
		let mut out = Vec::with_capacity(tools.len());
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
					let mut value = Map::new();
					value.insert("type".to_string(), Value::String("function".to_string()));
					value.insert("name".to_string(), Value::String(name));
					if let Some(description) = description {
						value.insert("description".to_string(), Value::String(description));
					}
					if let Some(parameters) = parameters {
						value.insert("parameters".to_string(), parameters);
					}
					// Responses defaults to strict schemas, making optional properties required.
					value.insert("strict".to_string(), Value::Bool(strict.unwrap_or(false)));
					out.push(Value::Object(value));
				},
				Tool::Custom {
					name,
					description,
					format,
				} => {
					let mut value = Map::new();
					value.insert("type".to_string(), Value::String("custom".to_string()));
					value.insert("name".to_string(), Value::String(name));
					if let Some(description) = description {
						value.insert("description".to_string(), Value::String(description));
					}
					value.insert("format".to_string(), format);
					out.push(Value::Object(value));
				},
				// Responses cannot run an Anthropic server tool; drop it rather than fail the request.
				Tool::Server { kind, .. } => {
					tracing::warn!(%kind, "unsupported server tool in responses conversion");
					self.dropped.unsupported(|| format!("tools[{index}]"));
				},
			}
		}
		out
	}

	fn item(&mut self, item: Item, out: &mut Vec<RawInputItem>) -> Result<(), AIError> {
		let Item { location, kind } = item;
		let path = || location.to_string();
		match kind {
			ItemKind::Message {
				role: Role::User,
				parts,
				..
			} => self.user_message(parts, out)?,
			ItemKind::Message {
				role: Role::Assistant,
				parts,
				..
			} => self.assistant_message(parts, out),
			ItemKind::Message {
				role: Role::System,
				parts,
				..
			} => self.system_message(responses::InputRole::System, parts, out),
			ItemKind::Message {
				role: Role::Developer,
				parts,
				..
			} => self.system_message(responses::InputRole::Developer, parts, out),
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
				if cache.is_some() {
					self
						.dropped
						.unsupported(|| format!("{location}.cache_control"));
				}
				// Messages preserves the call ID, not the optional Responses item ID.
				if custom {
					self.custom_calls.insert(id.clone());
					out.push(RawInputItem::from_value(object([
						("type", "custom_tool_call".into()),
						("call_id", id.into()),
						("name", name.into()),
						("input", arguments.into_text().into()),
					])));
				} else {
					out.push(RawInputItem::from_value(object([
						("type", "function_call".into()),
						("call_id", id.into()),
						("name", name.into()),
						("arguments", arguments.into_text().into()),
						("status", "completed".into()),
					])));
				}
			},
			ItemKind::ToolResult {
				call_id,
				content,
				is_error,
				cache,
			} => {
				let status = if is_error.unwrap_or_default() {
					"incomplete"
				} else {
					"completed"
				};
				let output = self.tool_result_output(content, cache, path)?;
				if self.custom_calls.contains(&call_id) {
					// Custom tool outputs carry no status.
					if is_error.is_some() {
						self.dropped.unsupported(|| format!("{}.is_error", path()));
					}
					out.push(RawInputItem::from_value(object([
						("type", "custom_tool_call_output".into()),
						("call_id", call_id.into()),
						("output", output),
					])));
				} else {
					out.push(RawInputItem::from_value(object([
						("type", "function_call_output".into()),
						("call_id", call_id.into()),
						("output", output),
						("status", status.into()),
					])));
				}
			},
			// TODO: Round-trip summaries and OpenAI encrypted reasoning via signature/data, telling
			// them apart from foreign signatures.
			ItemKind::Reasoning { .. } | ItemKind::RedactedReasoning { .. } => {
				self.dropped.unsupported(path);
			},
		}
		Ok(())
	}

	fn user_message(
		&mut self,
		parts: Vec<(Location, Part)>,
		out: &mut Vec<RawInputItem>,
	) -> Result<(), AIError> {
		let mut content = Vec::with_capacity(parts.len());
		for (location, part) in parts {
			let path = || location.to_string();
			match part {
				Part::Text(text) => content.push(self.input_text(text, path)),
				Part::Image {
					source,
					detail,
					cache,
				} => {
					let mut value = image(source, detail)?;
					self.mark(&mut value, cache, path);
					content.push(value);
				},
				Part::Document(document) => content.push(self.document(document, path)?),
				Part::File(file) => {
					let mut value = input_file(file.data, file.id, file.url, file.filename);
					self.mark(&mut value, file.cache, path);
					content.push(value);
				},
				Part::Unread { cache } => self.mark_retained_prefix(&mut content, out, cache, path),
			}
		}
		push_input_message(responses::InputRole::User, content, out);
		Ok(())
	}

	fn assistant_message(&mut self, parts: Vec<(Location, Part)>, out: &mut Vec<RawInputItem>) {
		let mut content = Vec::with_capacity(parts.len());
		for (location, part) in parts {
			let path = || location.to_string();
			match part {
				Part::Text(TextPart {
					text,
					citations,
					cache,
				}) => {
					if citations.is_some() {
						self.dropped.unsupported(|| format!("{location}.citations"));
					}
					let mut value = object([
						("type", "output_text".into()),
						("text", text.into()),
						("annotations", Value::Array(Vec::new())),
					]);
					self.mark(&mut value, cache, path);
					content.push(value);
				},
				Part::Image { .. } | Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
				Part::Unread { cache } => self.mark_retained_prefix(&mut content, out, cache, path),
			}
		}
		push_output_message(content, out);
	}

	fn system_message(
		&mut self,
		role: responses::InputRole,
		parts: Vec<(Location, Part)>,
		out: &mut Vec<RawInputItem>,
	) {
		let mut content = Vec::with_capacity(parts.len());
		for (location, part) in parts {
			let path = || location.to_string();
			match part {
				Part::Text(text) => content.push(self.input_text(text, path)),
				Part::Image { .. } | Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
				Part::Unread { .. } => {},
			}
		}
		push_input_message(role, content, out);
	}

	fn input_text(&mut self, part: TextPart, path: impl Fn() -> String) -> Value {
		let TextPart {
			text,
			citations,
			cache,
		} = part;
		if citations.is_some() {
			self.dropped.unsupported(|| format!("{}.citations", path()));
		}
		let mut value = text_value(text);
		self.mark(&mut value, cache, path);
		value
	}

	/// An unsendable document is an error, not a drop: answering without it is worse than refusing.
	fn document(&mut self, document: Document, path: impl Fn() -> String) -> Result<Value, AIError> {
		let Document {
			source,
			title,
			context,
			citations,
			cache,
		} = document;
		if context.is_some() {
			self.dropped.unsupported(|| format!("{}.context", path()));
		}
		if citations.is_some() {
			self.dropped.unsupported(|| format!("{}.citations", path()));
		}
		if title.is_some() && !matches!(source, Source::Base64 { .. }) {
			self.dropped.unsupported(|| format!("{}.title", path()));
		}
		let mut value = match source {
			Source::Base64 { media_type, data } => {
				// OpenAI requires a filename alongside inline file data.
				let filename = match (title, media_type.as_str()) {
					(Some(title), _) => title,
					(None, "application/pdf") => "document.pdf".to_string(),
					(None, _) => "document".to_string(),
				};
				object([
					("type", "input_file".into()),
					("filename", filename.into()),
					("file_data", base64_data_url(&media_type, &data).into()),
				])
			},
			Source::Url(url) => object([("type", "input_file".into()), ("file_url", url.into())]),
			Source::File(file_id) => object([("type", "input_file".into()), ("file_id", file_id.into())]),
			Source::Text(data) => text_value(data),
			Source::Other(_) => {
				return unsupported("messages document source cannot be represented by responses");
			},
			Source::Incomplete(reason) => return unsupported(reason),
		};
		self.mark(&mut value, cache, path);
		Ok(value)
	}

	/// A plain string when the result is only unmarked text, otherwise an array of parts.
	fn tool_result_output(
		&mut self,
		content: ToolResultContent,
		cache: Option<CacheMark>,
		path: impl Fn() -> String,
	) -> Result<Value, AIError> {
		let mark_last = keep_cache(cache, self.supports_cache, self.dropped, &path);
		let content = match content {
			ToolResultContent::Text(text) if !mark_last => return Ok(Value::String(text)),
			ToolResultContent::Text(text) => vec![ToolResultPart::Text(text.into())],
			ToolResultContent::Parts(parts) => parts,
		};
		let requires_array = mark_last
			|| content.iter().any(|part| match part {
				ToolResultPart::Text(TextPart { cache, .. })
				| ToolResultPart::ToolReference { cache, .. }
				| ToolResultPart::Unread { cache } => self.supports_cache && cache.is_some(),
				ToolResultPart::Image { .. } | ToolResultPart::Document(_) => true,
			});
		if !requires_array {
			return Ok(Value::String(self.tool_result_text(content, &path)));
		}
		let mut values = Vec::with_capacity(content.len());
		for (index, part) in content.into_iter().enumerate() {
			let part_path = || format!("{}.content[{index}]", path());
			match part {
				ToolResultPart::Text(text) => values.push(self.input_text(text, part_path)),
				ToolResultPart::ToolReference { tool_name, cache } => {
					let mut value = text_value(tool_name);
					self.mark(&mut value, cache, part_path);
					values.push(value);
				},
				ToolResultPart::Image { source, cache } => {
					let mut value = image(source, None)?;
					self.mark(&mut value, cache, part_path);
					values.push(value);
				},
				ToolResultPart::Document(document) => values.push(self.document(document, part_path)?),
				ToolResultPart::Unread { cache } => {
					if values.is_empty() && self.supports_cache && cache.is_some() {
						values.push(text_value(String::new()));
					}
					self.mark_retained_prefix(&mut values, &mut [], cache, part_path);
				},
			}
		}
		if mark_last {
			if values.is_empty() {
				values.push(text_value(String::new()));
			}
			insert_breakpoint(values.last_mut().expect("values is not empty"));
		}
		Ok(Value::Array(values))
	}

	fn tool_result_text(
		&mut self,
		content: Vec<ToolResultPart>,
		path: impl Fn() -> String,
	) -> String {
		let mut texts = Vec::with_capacity(content.len());
		for (index, part) in content.into_iter().enumerate() {
			let part_path = || format!("{}.content[{index}]", path());
			let (text, cache) = match part {
				ToolResultPart::Text(TextPart {
					text,
					citations,
					cache,
				}) => {
					if citations.is_some() {
						self
							.dropped
							.unsupported(|| format!("{}.citations", part_path()));
					}
					(text, cache)
				},
				ToolResultPart::ToolReference { tool_name, cache } => (tool_name, cache),
				ToolResultPart::Unread { cache } => {
					let kept = keep_cache(cache, self.supports_cache, self.dropped, part_path);
					assert!(!kept, "a kept cache mark needs the array form");
					continue;
				},
				ToolResultPart::Image { .. } | ToolResultPart::Document(_) => {
					unreachable!("media needs the array form")
				},
			};
			let kept = keep_cache(cache, self.supports_cache, self.dropped, part_path);
			assert!(!kept, "a kept cache mark needs the array form");
			texts.push(text);
		}
		join_text(texts)
	}

	fn mark(&mut self, part: &mut Value, cache: Option<CacheMark>, path: impl FnOnce() -> String) {
		if keep_cache(cache, self.supports_cache, self.dropped, path) {
			insert_breakpoint(part);
		}
	}

	fn mark_retained_prefix(
		&mut self,
		content: &mut [Value],
		out: &mut [RawInputItem],
		cache: Option<CacheMark>,
		path: impl Fn() -> String,
	) {
		if !keep_cache(cache, self.supports_cache, self.dropped, &path) {
			return;
		}
		let prefix = match content.last_mut() {
			Some(part) => Some(part),
			None => out.last_mut().and_then(RawInputItem::last_content_part_mut),
		};
		match prefix {
			Some(part) => insert_breakpoint(part),
			None => self
				.dropped
				.unsupported(|| format!("{}.cache_control", path())),
		}
	}
}

fn image(source: Source, detail: Option<ImageDetail>) -> Result<Value, AIError> {
	let detail = match detail {
		None | Some(ImageDetail::Auto) => "auto",
		Some(ImageDetail::Low) => "low",
		Some(ImageDetail::High) => "high",
		Some(ImageDetail::Original) => "original",
	};
	match source {
		Source::Base64 { media_type, data } => Ok(object([
			("type", "input_image".into()),
			("image_url", base64_data_url(&media_type, &data).into()),
			("detail", detail.into()),
		])),
		Source::Url(url) => Ok(object([
			("type", "input_image".into()),
			("image_url", url.into()),
			("detail", detail.into()),
		])),
		Source::File(file_id) => Ok(object([
			("type", "input_image".into()),
			("file_id", file_id.into()),
			("detail", detail.into()),
		])),
		Source::Text(_) | Source::Other(_) => {
			unsupported("messages image source cannot be represented by responses")
		},
		Source::Incomplete(reason) => unsupported(reason),
	}
}

fn input_file(
	data: Option<String>,
	id: Option<String>,
	url: Option<String>,
	filename: Option<String>,
) -> Value {
	let mut part = Map::new();
	part.insert("type".to_string(), Value::String("input_file".to_string()));
	for (key, field) in [
		("file_data", data),
		("file_id", id),
		("file_url", url),
		("filename", filename),
	] {
		if let Some(field) = field {
			part.insert(key.to_string(), Value::String(field));
		}
	}
	Value::Object(part)
}

fn text_value(text: String) -> Value {
	object([("type", "input_text".into()), ("text", text.into())])
}

fn insert_breakpoint(part: &mut Value) {
	part
		.as_object_mut()
		.expect("rendered parts are JSON objects")
		.entry("prompt_cache_breakpoint")
		.or_insert_with(|| json!({"mode": "explicit"}));
}

fn push_input_message(
	role: responses::InputRole,
	content: Vec<Value>,
	out: &mut Vec<RawInputItem>,
) {
	if content.is_empty() {
		return;
	}
	out.push(RawInputItem::from_value(object([
		("type", "message".into()),
		("role", json!(role)),
		("content", Value::Array(content)),
	])));
}

fn push_output_message(content: Vec<Value>, out: &mut Vec<RawInputItem>) {
	if content.is_empty() {
		return;
	}
	out.push(RawInputItem::from_value(object([
		("type", "message".into()),
		("id", item_id("msg").into()),
		("role", "assistant".into()),
		("content", Value::Array(content)),
		("status", "completed".into()),
	])));
}

impl From<ir::OutputFormat> for responses::TextResponseFormatConfiguration {
	fn from(value: ir::OutputFormat) -> Self {
		match value {
			ir::OutputFormat::JsonObject => Self::JsonObject,
			ir::OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => Self::JsonSchema(responses::ResponseFormatJsonSchema {
				description,
				name: name.unwrap_or_else(|| "structured_output".to_string()),
				schema,
				// Responses defaults to strict schemas, which reject optional properties.
				strict: Some(strict.unwrap_or(false)),
			}),
		}
	}
}

impl From<ir::ToolChoice> for responses::ToolChoiceParam {
	fn from(choice: ir::ToolChoice) -> Self {
		match choice {
			ir::ToolChoice::Auto => Self::Option(responses::ToolChoiceOptions::Auto),
			ir::ToolChoice::Required => Self::Option(responses::ToolChoiceOptions::Required),
			ir::ToolChoice::None => Self::Option(responses::ToolChoiceOptions::None),
			ir::ToolChoice::Tool(name) => Self::Function(responses::ToolChoiceFunction { name }),
			ir::ToolChoice::Custom(name) => Self::Custom(responses::ToolChoiceCustom { name }),
		}
	}
}
