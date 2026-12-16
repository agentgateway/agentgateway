use std::collections::{HashMap, HashSet};

use agent_core::strng;
use serde_json::{Map, Value, json};

use crate::AIError;
use crate::bedrock::Provider;
use crate::conversion::bedrock::BedrockToolNameMap;
use crate::conversion::bedrock::helpers::{
	self, CachePoint, insert_cache_point_on_prefix, maybe_insert_cache_point,
};
use crate::conversion::ir::messages::write_effort;
use crate::conversion::ir::{
	self, CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind,
	Location, OutputFormat, Part, Reasoning, ReasoningMode, Role, Side, Source, TextPart, Tool,
	ToolChoice, ToolResultContent, ToolResultPart, Turn, WriteFromIr, turns,
};
use crate::model_catalog::{self, Catalog};
use crate::types::messages::typed as messages;
use crate::types::{bedrock, thinking_budget_for_anthropic_effort};

/// What a Converse request needs beyond the IR.
pub struct RequestContext<'a> {
	pub provider: &'a Provider,
	/// Supplies `x-bedrock-metadata` and the client's `anthropic-beta` values.
	pub headers: Option<&'a http::HeaderMap>,
	pub catalog: Catalog<'a>,
	/// Receives the tool names the request had to rename, so the reply can restore them.
	pub tool_names: &'a mut BedrockToolNameMap,
	pub dropped: &'a mut Drops,
}

/// Converse requires a token limit; this is the one sent when the client gave none.
const DEFAULT_MAX_TOKENS: usize = 4096;

impl WriteFromIr<ir::Request> for bedrock::ConverseRequest {
	type Context<'a> = RequestContext<'a>;
	type Error = AIError;

	/// Cache points fill Converse's limit in system, history, tool, then request order.
	fn from_ir(req: ir::Request, ctx: Self::Context<'_>) -> Result<Self, Self::Error> {
		let RequestContext {
			provider,
			headers,
			catalog,
			tool_names,
			dropped,
		} = ctx;
		let ir::Request {
			model,
			max_output_tokens,
			speed,
			service_tier,
			instructions,
			history,
			temperature,
			top_p,
			top_k,
			stop_sequences,
			stream: _,
			reasoning,
			output_format,
			user_id,
			mut metadata,
			tools,
			tool_choice,
			parallel_tool_calls,
			cache,
		} = req;
		let model = model.unwrap_or_default();
		let mut writer = Writer {
			dropped,
			tool_names,
			cache_points_used: 0,
			document_names: HashSet::new(),
			anthropic: is_anthropic(&model),
		};

		// Definitions claim their names first, so a call in the history cannot take one.
		for tool in &tools {
			let (Tool::Function { name, .. } | Tool::Custom { name, .. } | Tool::Server { name, .. }) =
				tool;
			writer.tool_names.register(name);
		}
		if let Some(ToolChoice::Tool(name)) = &tool_choice {
			writer.tool_names.register(name);
		}
		for item in &history {
			if let ItemKind::ToolCall { name, .. } = &item.kind {
				writer.tool_names.register(name);
			}
		}

		let thinking = writer.reasoning(reasoning, &model, catalog)?;
		let tools = writer.tools(tools);
		let tool_choice = if tools.is_empty() {
			if tool_choice.is_some() {
				writer.dropped.unsupported("tool_choice");
			}
			None
		} else {
			writer.tool_choice(tool_choice)
		};
		if let Some(parallel_tool_calls) = parallel_tool_calls {
			writer.dropped.unsupported(parallel_tool_calls.path);
		}

		let mut system = writer.system(instructions);
		let mut messages = writer.history(history, &mut system)?;
		let tool_config = (!tools.is_empty()).then(|| writer.tool_config(tools, tool_choice));
		match messages.split_last_mut() {
			Some((last, earlier)) => insert_cache_point_on_retained_prefix(
				&mut last.content,
				earlier,
				system.as_mut(),
				cache,
				&mut writer.cache_points_used,
			),
			None if cache.is_some() => writer.dropped.unsupported("cache_control"),
			None => {},
		}

		// Extended thinking rules out custom sampling.
		let (temperature, top_p, top_k) = if thinking.extended {
			for (field, present) in [
				("temperature", temperature.is_some()),
				("top_p", top_p.is_some()),
				("top_k", top_k.is_some()),
			] {
				if present {
					writer.dropped.unsupported(field);
				}
			}
			(None, None, None)
		} else {
			(temperature, top_p, top_k)
		};

		let mut fields = Map::new();
		if let Some((field, value)) = thinking.model_field {
			fields.insert(field.to_string(), value);
		}
		if let Some(top_k) = top_k {
			fields.insert("top_k".to_string(), top_k.into());
		}
		let speed = speed.filter(|_| service_tier.is_none());
		let service_tier = service_tier.and_then(|tier| writer.service_tier(&tier));
		// Fast is the only Anthropic speed above standard.
		if speed.is_some() {
			fields.insert("speed".to_string(), "fast".into());
		}
		if let Some(effort) = thinking.effort {
			fields.insert("output_config".to_string(), json!({ "effort": effort }));
		}
		let required_beta = speed.is_some().then_some(crate::anthropic::FAST_MODE_BETA);
		let betas = helpers::converse_betas(headers, required_beta);
		if !betas.is_empty() {
			fields.insert("anthropic_beta".to_string(), betas.into());
		}
		// Converse validates `requestMetadata`, so the client's metadata goes to the model. Only
		// Anthropic models take a `metadata` field.
		if let Some(user_id) = user_id {
			metadata.insert("user_id".to_string(), user_id);
		}
		if !metadata.is_empty() {
			if is_anthropic(&model) {
				fields.insert("metadata".to_string(), json!(metadata));
			} else {
				writer.dropped.unsupported("metadata");
			}
		}

		let mut request = Self {
			model_id: model,
			messages,
			system,
			inference_config: Some(bedrock::InferenceConfiguration {
				max_tokens: max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
				temperature,
				top_p,
				stop_sequences,
			}),
			output_config: output_format.map(|format| writer.output_config(format)),
			tool_config,
			guardrail_config: guardrail_config(provider),
			additional_model_request_fields: (!fields.is_empty()).then_some(Value::Object(fields)),
			prompt_variables: None,
			additional_model_response_field_paths: None,
			// An operator sets `x-bedrock-metadata`; Bedrock, not the gateway, rejects bad values.
			request_metadata: extract_metadata_from_headers(headers)
				.filter(|metadata| !metadata.is_empty()),
			performance_config: None,
			service_tier,
		};
		ensure_tool_config_for_history(&mut request);
		Ok(request)
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	tool_names: &'a mut BedrockToolNameMap,
	cache_points_used: usize,
	/// Converse requires each document's name to be unique within a request.
	document_names: HashSet<String>,
	anthropic: bool,
}

#[derive(Default)]
struct Thinking {
	model_field: Option<(&'static str, Value)>,
	effort: Option<messages::ThinkingEffort>,
	/// Thinking with a token budget, which rules out custom sampling.
	extended: bool,
}

impl Writer<'_> {
	fn reasoning(
		&mut self,
		reasoning: Reasoning,
		model: &str,
		catalog: Catalog<'_>,
	) -> Result<Thinking, AIError> {
		let Reasoning {
			mode,
			effort,
			display,
		} = reasoning;
		let capabilities = model_catalog::anthropic_thinking_capabilities(model, catalog);
		match mode.as_ref().map(|mode| &mode.value) {
			Some(ReasoningMode::Effort) => {
				if let Some(display) = display {
					self.dropped.unsupported(display.path);
				}
				return effort_reasoning(model, effort.map(|effort| effort.value), capabilities);
			},
			// A model that takes an effort, not a budget, reasons at the client's own effort.
			Some(ReasoningMode::Budget { tokens, .. }) if reasons_by_effort(model) => {
				self.dropped.unsupported(tokens.path);
				if let Some(display) = display {
					self.dropped.unsupported(display.path);
				}
				return effort_reasoning(model, effort.map(|effort| effort.value), capabilities);
			},
			_ => {},
		}
		let mut effort = effort.and_then(|effort| write_effort(effort.value));
		let mut extended = false;
		let (mut thinking, takes_display) = match mode.map(|mode| mode.value) {
			None => (None, false),
			// Omitting thinking is how an always-on model is left at its default.
			Some(ReasoningMode::Off) if capabilities.always_on => (None, false),
			Some(ReasoningMode::Off) if capabilities.between_tools => {
				(Some(json!({ "type": "between_tools" })), false)
			},
			Some(ReasoningMode::Off) => (Some(json!({ "type": "disabled" })), false),
			Some(ReasoningMode::BetweenTools) => (Some(json!({ "type": "between_tools" })), false),
			Some(ReasoningMode::Adaptive) => (Some(json!({ "type": "adaptive" })), true),
			// Adaptive-only Claude models need an effort even when the client sends a budget.
			Some(ReasoningMode::Budget { tokens, .. })
				if capabilities.adaptive && !capabilities.legacy =>
			{
				self.dropped.unsupported(tokens.path);
				effort.get_or_insert(messages::ThinkingEffort::High);
				(Some(json!({ "type": "adaptive" })), true)
			},
			Some(ReasoningMode::Budget { tokens, .. }) => {
				extended = true;
				(
					Some(json!({ "type": "enabled", "budget_tokens": tokens.value })),
					true,
				)
			},
			Some(ReasoningMode::Effort) => unreachable!("an effort mode returned above"),
		};
		if let Some(display) = display {
			match thinking.as_mut().filter(|_| takes_display) {
				Some(thinking) => thinking["display"] = Value::String(display.value),
				None => self.dropped.unsupported(display.path),
			}
		}
		Ok(Thinking {
			model_field: thinking.map(|thinking| ("thinking", thinking)),
			effort,
			extended,
		})
	}

	fn system(
		&mut self,
		instructions: Option<Instructions>,
	) -> Option<Vec<bedrock::SystemContentBlock>> {
		let mut blocks = Vec::new();
		match instructions? {
			Instructions::Text(text) => {
				self.system_text(text, None, || "system".to_string(), &mut blocks);
			},
			Instructions::Parts(parts) => {
				for (index, part) in parts.into_iter().enumerate() {
					let TextPart {
						text,
						citations,
						cache,
					} = part;
					let path = || format!("system[{index}]");
					if citations.is_some() {
						self.dropped.unsupported(|| format!("{}.citations", path()));
					}
					self.system_text(text, cache, path, &mut blocks);
				}
			},
		}
		(!blocks.is_empty()).then_some(blocks)
	}

	/// Converse rejects blank text. A blank block's breakpoint stays on the system text before it.
	fn system_text(
		&mut self,
		text: String,
		cache: Option<CacheMark>,
		path: impl FnOnce() -> String,
		blocks: &mut Vec<bedrock::SystemContentBlock>,
	) {
		if text.trim().is_empty() {
			self.dropped.unsupported(path);
			if matches!(
				blocks.last(),
				Some(bedrock::SystemContentBlock::Text { .. })
			) {
				maybe_insert_cache_point(blocks, cache, &mut self.cache_points_used);
			}
			return;
		}
		blocks.push(bedrock::SystemContentBlock::Text { text });
		maybe_insert_cache_point(blocks, cache, &mut self.cache_points_used);
	}

	/// Render later system turns as user reminders to preserve the cached prefix.
	fn history(
		&mut self,
		history: Vec<Item>,
		system: &mut Option<Vec<bedrock::SystemContentBlock>>,
	) -> Result<Vec<bedrock::Message>, AIError> {
		let mut messages = Vec::new();
		for Turn { side, items } in turns(history) {
			let role = match side {
				Side::System => {
					self.system_turn(items, &mut messages, system);
					continue;
				},
				Side::User => bedrock::Role::User,
				Side::Assistant => bedrock::Role::Assistant,
			};
			let mut content = Vec::new();
			for item in items {
				self.item(item, &mut content, &mut messages, system.as_mut())?;
			}
			if !content.is_empty() {
				push_or_merge_message(&mut messages, bedrock::Message { role, content });
			}
		}
		for message in &mut messages {
			if message.role == bedrock::Role::User {
				put_tool_results_first(&mut message.content);
			}
		}
		Ok(messages)
	}

	fn system_turn(
		&mut self,
		items: Vec<Item>,
		messages: &mut Vec<bedrock::Message>,
		system: &mut Option<Vec<bedrock::SystemContentBlock>>,
	) {
		let mut reminder = Vec::new();
		for item in items {
			let ItemKind::Message { parts, .. } = item.kind else {
				unreachable!("only messages are on the system side");
			};
			for (location, part) in parts {
				let Part::Text(TextPart {
					text,
					citations,
					cache,
				}) = part
				else {
					self.dropped.unsupported(|| location.to_string());
					continue;
				};
				if citations.is_some() {
					self.dropped.unsupported(|| format!("{location}.citations"));
				}
				if messages.is_empty() {
					let system = system.get_or_insert_default();
					self.system_text(text, cache, || location.to_string(), system);
				} else if text.trim().is_empty() {
					self.dropped.unsupported(|| location.to_string());
				} else {
					reminder.push(bedrock::ContentBlock::Text(format!(
						"<system-reminder>\n{text}\n</system-reminder>"
					)));
					maybe_insert_cache_point(&mut reminder, cache, &mut self.cache_points_used);
				}
			}
		}
		if !reminder.is_empty() {
			push_or_merge_message(
				messages,
				bedrock::Message {
					role: bedrock::Role::User,
					content: reminder,
				},
			);
		}
	}

	fn item(
		&mut self,
		item: Item,
		content: &mut Vec<bedrock::ContentBlock>,
		messages: &mut [bedrock::Message],
		system: Option<&mut Vec<bedrock::SystemContentBlock>>,
	) -> Result<(), AIError> {
		let Item { location, kind } = item;
		let path = || location.to_string();
		match kind {
			ItemKind::Message {
				role,
				parts,
				plain: _,
			} => {
				let mut system = system;
				for (location, part) in parts {
					let part = if role == Role::User {
						part
					} else {
						self.user_only(part, &location)
					};
					self.part(location, part, content, messages, system.as_deref_mut())?;
				}
			},
			// An Anthropic model refuses replayed reasoning without the signature it issued.
			ItemKind::Reasoning { text, signature } => {
				if signature.is_empty() && self.anthropic {
					self.dropped.unsupported(path);
					return Ok(());
				}
				content.push(bedrock::ContentBlock::ReasoningContent(
					bedrock::ReasoningContentBlock::Structured {
						reasoning_text: bedrock::ReasoningText {
							text,
							signature: (!signature.is_empty()).then_some(signature),
						},
					},
				));
			},
			ItemKind::RedactedReasoning { data } => {
				content.push(bedrock::ContentBlock::ReasoningContent(
					bedrock::ReasoningContentBlock::Redacted {
						redacted_content: data,
					},
				));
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
				// Converse requires tool inputs to be JSON objects.
				let input = if custom {
					json!({ "input": arguments.into_text() })
				} else {
					match arguments.to_json() {
						input @ Value::Object(_) => input,
						_ => {
							self.dropped.unsupported(|| format!("{location}.arguments"));
							json!({})
						},
					}
				};
				content.push(bedrock::ContentBlock::ToolUse(bedrock::ToolUseBlock {
					tool_use_id: id,
					name: self.tool_names.register(&name),
					input,
				}));
				maybe_insert_cache_point(content, cache, &mut self.cache_points_used);
			},
			ItemKind::ToolResult {
				call_id,
				content: result,
				is_error,
				cache,
			} => self.tool_result(location, call_id, result, is_error, cache, content),
		}
		Ok(())
	}

	fn part(
		&mut self,
		location: Location,
		part: Part,
		content: &mut Vec<bedrock::ContentBlock>,
		messages: &mut [bedrock::Message],
		system: Option<&mut Vec<bedrock::SystemContentBlock>>,
	) -> Result<(), AIError> {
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
				// Converse rejects blank text.
				if text.trim().is_empty() {
					self.dropped.unsupported(path);
					insert_cache_point_on_retained_prefix(
						content,
						messages,
						system,
						cache,
						&mut self.cache_points_used,
					);
					return Ok(());
				}
				content.push(bedrock::ContentBlock::Text(text));
				maybe_insert_cache_point(content, cache, &mut self.cache_points_used);
			},
			Part::Image {
				source,
				detail,
				cache,
			} => {
				if detail.is_some_and(|detail| detail != ImageDetail::Auto) {
					self.dropped.unsupported(|| format!("{location}.detail"));
				}
				content.push(image(source)?.into_bedrock_content_block());
				maybe_insert_cache_point(content, cache, &mut self.cache_points_used);
			},
			Part::Document(Document {
				source,
				title,
				context,
				citations,
				cache,
			}) => {
				if context.is_some() {
					self.dropped.unsupported(|| format!("{location}.context"));
				}
				if citations.is_some() {
					self.dropped.unsupported(|| format!("{location}.citations"));
				}
				let Source::Base64 { media_type, data } = source else {
					self.dropped.unsupported(path);
					insert_cache_point_on_retained_prefix(
						content,
						messages,
						system,
						cache,
						&mut self.cache_points_used,
					);
					return Ok(());
				};
				let format = derive_doc_format(Some(&media_type), title.as_deref())?;
				content.push(self.document(format, title.as_deref(), data));
				maybe_insert_cache_point(content, cache, &mut self.cache_points_used);
			},
			Part::File(file) => {
				let (block, cache) = self.file(file, &location)?;
				content.push(block);
				maybe_insert_cache_point(content, cache, &mut self.cache_points_used);
			},
			Part::Unread { cache } => insert_cache_point_on_retained_prefix(
				content,
				messages,
				system,
				cache,
				&mut self.cache_points_used,
			),
		}
		Ok(())
	}

	/// Converse reads a file only from inline data; it cannot fetch an OpenAI file or a URL.
	/// Converse takes images and documents only from the user. Another author's media is dropped,
	/// and its breakpoint stays on what is sent before it.
	fn user_only(&mut self, part: Part, location: &Location) -> Part {
		let cache = match part {
			Part::Image { cache, .. }
			| Part::Document(Document { cache, .. })
			| Part::File(File { cache, .. }) => cache,
			Part::Text(_) | Part::Unread { .. } => return part,
		};
		self.dropped.unsupported(|| location.to_string());
		Part::Unread { cache }
	}

	fn file(
		&mut self,
		file: File,
		location: &Location,
	) -> Result<(bedrock::ContentBlock, Option<CacheMark>), AIError> {
		let File {
			data,
			id,
			url,
			filename,
			cache,
		} = file;
		// Raw base64 without a `data:` wrapper takes its format from the filename.
		let inline = match data.as_deref() {
			Some(raw) if !raw.starts_with("data:") => Some((None, raw)),
			data => data
				.and_then(ir::parse_data_url)
				.map(|(media_type, data)| (Some(media_type), data)),
		};
		let Some((media_type, data)) = inline else {
			return Err(match id {
				Some(id) => AIError::UnsupportedConversion(strng::format!(
					"bedrock path cannot resolve OpenAI file_id ({id}); send file.file_data as an inline data: URI"
				)),
				None => AIError::UnsupportedConversion(strng::literal!(
					"file content part requires file.file_data as an inline base64 data: URI"
				)),
			});
		};
		if url.is_some() {
			self.dropped.unsupported(|| format!("{location}.url"));
		}
		let format = derive_doc_format(media_type, filename.as_deref())?;
		let block = self.document(format, filename.as_deref(), data.to_string());
		Ok((block, cache))
	}

	fn document(
		&mut self,
		format: &str,
		filename: Option<&str>,
		data: String,
	) -> bedrock::ContentBlock {
		let base = sanitize_doc_name(filename);
		let mut name = base.clone();
		let mut index = 1;
		while !self.document_names.insert(name.clone()) {
			index += 1;
			name = format!("{base} [{index}]");
		}
		bedrock::ContentBlock::Document(bedrock::DocumentBlock {
			format: format.to_string(),
			name,
			source: bedrock::DocumentSource { bytes: data },
		})
	}

	/// Converse cache points cannot go inside a tool result.
	fn tool_result(
		&mut self,
		location: Location,
		call_id: String,
		result: ToolResultContent,
		is_error: Option<bool>,
		cache: Option<CacheMark>,
		content: &mut Vec<bedrock::ContentBlock>,
	) {
		let mut inner = None;
		let blocks = match result {
			ToolResultContent::Text(text) => vec![bedrock::ToolResultContentBlock::Text(text)],
			ToolResultContent::Parts(parts) => {
				let mut blocks = Vec::with_capacity(parts.len());
				for (index, part) in parts.into_iter().enumerate() {
					let path = || format!("{location}.content[{index}]");
					match part {
						ToolResultPart::Text(TextPart {
							text,
							citations,
							cache,
						}) => {
							if citations.is_some() {
								self.dropped.unsupported(|| format!("{}.citations", path()));
							}
							inner = cache.or(inner);
							blocks.push(bedrock::ToolResultContentBlock::Text(text));
						},
						ToolResultPart::ToolReference { tool_name, cache } => {
							inner = cache.or(inner);
							blocks.push(bedrock::ToolResultContentBlock::Text(tool_name));
						},
						ToolResultPart::Image { source, cache } => {
							inner = cache.or(inner);
							match image(source).ok() {
								Some(image) => blocks.push(bedrock::ToolResultContentBlock::Image(
									image.into_bedrock_image_block(),
								)),
								None => self.dropped.unsupported(path),
							}
						},
						ToolResultPart::Document(Document { cache, .. }) => {
							inner = cache.or(inner);
							self.dropped.unsupported(path);
						},
						ToolResultPart::Unread { cache } => inner = cache.or(inner),
					}
				}
				blocks
			},
		};
		content.push(bedrock::ContentBlock::ToolResult(
			bedrock::ToolResultBlock {
				tool_use_id: call_id,
				content: blocks,
				status: is_error.map(|is_error| {
					if is_error {
						bedrock::ToolResultStatus::Error
					} else {
						bedrock::ToolResultStatus::Success
					}
				}),
			},
		));
		maybe_insert_cache_point(content, cache.or(inner), &mut self.cache_points_used);
	}

	/// Move a dropped server tool's cache mark to the preceding tool to retain the cached prefix.
	fn tools(&mut self, tools: Vec<Tool>) -> Vec<(bedrock::Tool, Option<CacheMark>)> {
		let mut out: Vec<(bedrock::Tool, Option<CacheMark>)> = Vec::with_capacity(tools.len());
		for (index, tool) in tools.into_iter().enumerate() {
			match tool {
				Tool::Function {
					name,
					description,
					parameters,
					strict,
					cache,
				} => {
					if strict.is_some() {
						self
							.dropped
							.unsupported(|| format!("tools[{index}].strict"));
					}
					let spec = bedrock::ToolSpecification {
						name: self.tool_names.register(&name),
						description,
						// Converse requires a schema even for parameterless tools.
						input_schema: Some(bedrock::ToolInputSchema::Json(
							parameters.unwrap_or_else(|| json!({"type": "object", "properties": {}})),
						)),
					};
					out.push((bedrock::Tool::ToolSpec(spec), cache));
				},
				Tool::Custom { .. } => self.dropped.unsupported(|| format!("tools[{index}]")),
				Tool::Server { cache, .. } => {
					self.dropped.unsupported(|| format!("tools[{index}]"));
					if let Some((_, marked)) = out.last_mut()
						&& marked.is_none()
					{
						*marked = cache;
					}
				},
			}
		}
		out
	}

	fn service_tier(&mut self, tier: &str) -> Option<bedrock::ServiceTier> {
		let tier_type = match tier {
			"priority" => bedrock::ServiceTierType::Priority,
			"default" => bedrock::ServiceTierType::Default,
			"flex" => bedrock::ServiceTierType::Flex,
			"auto" => return None,
			_ => {
				self.dropped.unsupported("service_tier");
				return None;
			},
		};
		Some(bedrock::ServiceTier { tier_type })
	}

	fn tool_choice(&mut self, choice: Option<ToolChoice>) -> Option<bedrock::ToolChoice> {
		match choice? {
			ToolChoice::Auto => Some(bedrock::ToolChoice::Auto {}),
			ToolChoice::Required => Some(bedrock::ToolChoice::Any {}),
			ToolChoice::Tool(name) => Some(bedrock::ToolChoice::Tool {
				name: self.tool_names.register(&name),
			}),
			// Converse has no tool choice for disabling tools or selecting a custom tool.
			ToolChoice::None | ToolChoice::Custom(_) => {
				self.dropped.unsupported("tool_choice");
				None
			},
		}
	}

	fn tool_config(
		&mut self,
		tools: Vec<(bedrock::Tool, Option<CacheMark>)>,
		tool_choice: Option<bedrock::ToolChoice>,
	) -> bedrock::ToolConfiguration {
		let mut out = Vec::with_capacity(tools.len() * 2);
		for (tool, cache) in tools {
			out.push(tool);
			maybe_insert_cache_point(&mut out, cache, &mut self.cache_points_used);
		}
		bedrock::ToolConfiguration {
			tools: out,
			tool_choice,
		}
	}

	/// Converse takes only a schema; any JSON object is a schema that allows any properties.
	fn output_config(&mut self, format: OutputFormat) -> bedrock::OutputConfig {
		let (name, description, schema) = match format {
			OutputFormat::JsonObject => (
				None,
				None,
				json!({ "type": "object", "additionalProperties": true }),
			),
			OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => {
				if strict.is_some() {
					self.dropped.unsupported("output_format.strict");
				}
				(name, description, schema)
			},
		};
		bedrock::OutputConfig {
			text_format: Some(bedrock::OutputFormat {
				r#type: bedrock::OutputFormatType::JsonSchema,
				structure: bedrock::OutputFormatStructure {
					json_schema: bedrock::JsonSchemaDefinition {
						schema: schema.to_string(),
						name,
						description,
					},
				},
			}),
		}
	}
}

/// Claude requires tool results before other user content.
fn put_tool_results_first(content: &mut Vec<bedrock::ContentBlock>) {
	let ordered = !content
		.iter()
		.skip_while(|block| {
			matches!(
				block,
				bedrock::ContentBlock::ToolResult(_) | bedrock::ContentBlock::CachePoint(_)
			)
		})
		.any(|block| matches!(block, bedrock::ContentBlock::ToolResult(_)));
	if ordered {
		return;
	}
	let mut results = Vec::new();
	let mut rest = Vec::new();
	let mut marks_result = false;
	for block in content.drain(..) {
		match block {
			bedrock::ContentBlock::ToolResult(_) => {
				marks_result = true;
				results.push(block);
			},
			bedrock::ContentBlock::CachePoint(_) if marks_result => results.push(block),
			_ => {
				marks_result = false;
				rest.push(block);
			},
		}
	}
	results.append(&mut rest);
	*content = results;
}

/// Bedrock model IDs name the provider, as in `anthropic.claude-…` or `us.anthropic.claude-…`.
fn is_anthropic(model: &str) -> bool {
	let model = model.to_ascii_lowercase();
	model.contains("anthropic.") || model.contains("claude")
}

/// Models of these families take an effort in their own field and no token budget.
pub fn reasons_by_effort(model: &str) -> bool {
	let model = model.to_ascii_lowercase();
	["gpt-oss", "deepseek", "openai.", "amazon.nova-2-"]
		.iter()
		.any(|family| model.contains(family))
}

/// A model of another family takes the effort in its own field. An Anthropic model reasons
/// adaptively when the catalog says it can, and otherwise within a budget matched to the effort.
fn effort_reasoning(
	model: &str,
	effort: Option<Effort>,
	capabilities: model_catalog::AnthropicThinkingCapabilities,
) -> Result<Thinking, AIError> {
	let Some(effort) = effort else {
		return Ok(Thinking::default());
	};
	let name = <&'static str>::from(effort);
	let model = model.to_ascii_lowercase();
	let field = if model.contains("gpt-oss") || model.contains("deepseek") {
		("reasoning_effort", json!(name))
	} else if model.contains("openai.") {
		("reasoning", json!({ "effort": name }))
	} else if model.contains("amazon.nova-2-") {
		match effort {
			Effort::None => return Ok(Thinking::default()),
			Effort::Low | Effort::Medium | Effort::High => (
				"reasoningConfig",
				json!({ "type": "enabled", "maxReasoningEffort": name }),
			),
			Effort::Minimal | Effort::Xhigh | Effort::Max => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"Nova 2 reasoning_effort must be low, medium, or high"
				)));
			},
		}
	} else {
		let Some(effort) = write_effort(effort) else {
			return Ok(Thinking::default());
		};
		if capabilities.adaptive {
			return Ok(Thinking {
				model_field: Some(("thinking", json!({ "type": "adaptive" }))),
				effort: Some(effort),
				extended: false,
			});
		}
		let budget_tokens = thinking_budget_for_anthropic_effort(effort);
		return Ok(Thinking {
			model_field: Some((
				"thinking",
				json!({ "type": "enabled", "budget_tokens": budget_tokens }),
			)),
			effort: None,
			extended: true,
		});
	};
	Ok(Thinking {
		model_field: Some(field),
		effort: None,
		extended: false,
	})
}

/// Converse takes only inline image bytes.
fn image(source: Source) -> Result<CanonicalImage, AIError> {
	match source {
		Source::Base64 { media_type, data } => {
			CanonicalImage::from_media_type_and_base64(&media_type, &data)
		},
		Source::Url(url) if url.starts_with("data:") => CanonicalImage::from_data_url(&url),
		_ => Err(AIError::UnsupportedConversion(strng::literal!(
			"bedrock image source must be base64 (media_type + data); URL image sources are unsupported"
		))),
	}
}

fn guardrail_config(provider: &Provider) -> Option<bedrock::GuardrailConfiguration> {
	let (Some(identifier), Some(version)) =
		(&provider.guardrail_identifier, &provider.guardrail_version)
	else {
		return None;
	};
	Some(bedrock::GuardrailConfiguration {
		guardrail_identifier: identifier.to_string(),
		guardrail_version: version.to_string(),
		trace: Some("enabled".to_string()),
	})
}

struct CanonicalImage {
	media_type: String,
	bytes_base64: String,
}

impl CanonicalImage {
	fn image_format(media_type: &str) -> Option<&str> {
		media_type
			.strip_prefix("image/")
			.filter(|format| !format.is_empty())
	}

	fn from_data_url(url: &str) -> Result<Self, AIError> {
		if !url.starts_with("data:") {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image inputs must be base64 data URLs; remote URLs and file_ids are unsupported"
			)));
		}
		let Some((media_type, data)) = crate::conversion::ir::parse_data_url(url) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image data URLs must be base64-encoded"
			)));
		};
		let Some(_) = Self::image_format(media_type) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image data URLs must use a non-empty image/* media type"
			)));
		};
		Ok(Self {
			media_type: media_type.to_string(),
			bytes_base64: data.to_string(),
		})
	}

	fn from_media_type_and_base64(media_type: &str, bytes_base64: &str) -> Result<Self, AIError> {
		let Some(_) = Self::image_format(media_type) else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"bedrock image inputs must use a non-empty image/* media type"
			)));
		};
		Ok(Self {
			media_type: media_type.to_string(),
			bytes_base64: bytes_base64.to_string(),
		})
	}

	fn into_bedrock_image_block(self) -> bedrock::ImageBlock {
		bedrock::ImageBlock {
			format: self
				.media_type
				.strip_prefix("image/")
				.unwrap_or(&self.media_type)
				.to_string(),
			source: bedrock::ImageSource {
				bytes: self.bytes_base64,
			},
		}
	}

	fn into_bedrock_content_block(self) -> bedrock::ContentBlock {
		bedrock::ContentBlock::Image(self.into_bedrock_image_block())
	}
}

// Bedrock Converse supported document formats:
// https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_DocumentBlock.html
fn media_type_to_doc_format(media_type: &str) -> Option<&'static str> {
	match media_type {
		"application/pdf" => Some("pdf"),
		"text/csv" => Some("csv"),
		"application/msword" => Some("doc"),
		"application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
		"application/vnd.ms-excel" => Some("xls"),
		"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
		"text/html" => Some("html"),
		"text/plain" => Some("txt"),
		"text/markdown" | "text/x-markdown" => Some("md"),
		_ => None,
	}
}

fn derive_doc_format(
	media_type: Option<&str>,
	filename: Option<&str>,
) -> Result<&'static str, AIError> {
	if let Some(fmt) = media_type.and_then(media_type_to_doc_format).or_else(|| {
		filename.and_then(|f| {
			mime_guess::from_path(f)
				.iter_raw()
				.find_map(media_type_to_doc_format)
		})
	}) {
		return Ok(fmt);
	}
	Err(AIError::UnsupportedConversion(strng::literal!(
		"bedrock document format could not be determined; provide a filename with a supported extension (pdf, csv, doc, docx, xls, xlsx, html, txt, md)"
	)))
}

// Bedrock document names may only contain alphanumerics, whitespace, hyphens,
// parentheses, and square brackets, with no consecutive whitespace. Notably this
// excludes periods, so "notes.txt" must be rewritten before sending.
fn sanitize_doc_name(filename: Option<&str>) -> String {
	let Some(name) = filename else {
		return "document".to_string();
	};
	// Drop the extension; format is carried separately in the document block.
	let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
	let mut out = String::with_capacity(stem.len());
	let mut last_was_space = false;
	for c in stem.chars() {
		let mapped = if c.is_ascii_alphanumeric() || matches!(c, '-' | '(' | ')' | '[' | ']') {
			last_was_space = false;
			c
		} else if last_was_space {
			continue;
		} else {
			last_was_space = true;
			' '
		};
		out.push(mapped);
	}
	let out = out.trim().to_string();
	if out.is_empty() {
		"document".to_string()
	} else {
		out
	}
}

/// Bedrock requires `toolConfig` for tool history, so use a placeholder tool.
fn ensure_tool_config_for_history(req: &mut bedrock::ConverseRequest) {
	if req.tool_config.is_some() {
		return;
	}
	let has_tool_blocks = req.messages.iter().any(|message| {
		message.content.iter().any(|block| {
			matches!(
				block,
				bedrock::ContentBlock::ToolUse(_) | bedrock::ContentBlock::ToolResult(_)
			)
		})
	});
	if has_tool_blocks {
		req.tool_config = Some(bedrock::ToolConfiguration {
			tools: vec![bedrock::Tool::ToolSpec(bedrock::ToolSpecification {
				name: "agentgateway_dummy_do_not_call".to_string(),
				description: None,
				input_schema: Some(bedrock::ToolInputSchema::Json(
					serde_json::json!({ "type": "object" }),
				)),
			})],
			tool_choice: None,
		});
	}
}

/// Place the breakpoint after the last eligible block in the retained prefix.
fn insert_cache_point_on_retained_prefix(
	content: &mut Vec<bedrock::ContentBlock>,
	messages: &mut [bedrock::Message],
	system: Option<&mut Vec<bedrock::SystemContentBlock>>,
	breakpoint: impl CachePoint,
	cache_points_used: &mut usize,
) {
	let prefix = std::iter::once(content)
		.chain(
			messages
				.iter_mut()
				.rev()
				.map(|message| &mut message.content),
		)
		.find(|blocks| {
			blocks
				.iter()
				.any(|block| !matches!(block, bedrock::ContentBlock::ReasoningContent(_)))
		});
	if let Some(prefix) = prefix {
		insert_cache_point_on_prefix(prefix, breakpoint, cache_points_used);
	} else if let Some(system) = system
		&& matches!(
			system.last(),
			Some(bedrock::SystemContentBlock::Text { .. })
		) {
		maybe_insert_cache_point(system, breakpoint, cache_points_used);
	}
}

/// Extract metadata from x-bedrock-metadata header.
/// Gateway operators can use CEL transformation to populate this header with extauthz data.
fn extract_metadata_from_headers(
	headers: Option<&http::HeaderMap>,
) -> Option<HashMap<String, String>> {
	const BEDROCK_METADATA_HEADER: &str = "x-bedrock-metadata";

	let header_value = headers?.get(BEDROCK_METADATA_HEADER)?;
	let json_str = header_value.to_str().ok()?;
	let json = serde_json::from_str::<serde_json::Value>(json_str).ok()?;
	Some(extract_flat_metadata(&json))
}

/// Extract flat key-value pairs from JSON for Bedrock requestMetadata.
/// Only extracts top-level primitive values (strings, numbers, booleans).
fn extract_flat_metadata(value: &serde_json::Value) -> HashMap<String, String> {
	let mut metadata = HashMap::new();

	if let serde_json::Value::Object(obj) = value {
		for (key, val) in obj {
			match val {
				serde_json::Value::String(s) => {
					metadata.insert(key.clone(), s.clone());
				},
				serde_json::Value::Number(n) => {
					metadata.insert(key.clone(), n.to_string());
				},
				serde_json::Value::Bool(b) => {
					metadata.insert(key.clone(), b.to_string());
				},
				_ => {}, // Skip nested objects, arrays, null
			}
		}
	}

	metadata
}

/// Push a message, or merge it into the last message if roles match.
/// Bedrock's Converse API requires strict user/assistant alternation;
/// this handles the OpenAI convention where each parallel tool result
/// is a separate `tool` role message (all mapped to Bedrock `User`).
fn push_or_merge_message(messages: &mut Vec<bedrock::Message>, msg: bedrock::Message) {
	if let Some(last) = messages.last_mut()
		&& last.role == msg.role
	{
		last.content.extend(msg.content);
	} else {
		messages.push(msg);
	}
}
