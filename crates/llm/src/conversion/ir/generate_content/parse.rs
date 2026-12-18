use std::collections::BTreeMap;

use agent_core::strng;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use crate::conversion::ir::responses::ReasoningCarrier;
use crate::conversion::ir::{
	self, Drops, Effort, File, Instructions, Item, ItemKind, Location, OutputFormat, Part,
	ReadIntoIr, Reasoning, ReasoningMode, RequestField, Role, Source, TextPart, Tool, ToolChoice,
	ToolResultContent,
};
use crate::types::generate_content::typed as generate_content;
use crate::{AIError, InputFormat, json, types};

impl ReadIntoIr<ir::Request> for &types::generate_content::RequestWithContext {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// The model and streaming come from the request path, not the body.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
		let typed = json::convert::<_, generate_content::GenerateContentRequest>(&self.inner)
			.map_err(|err| AIError::RequestParsing(InputFormat::GenerateContent, err))?;
		let mut request = typed.into_ir(dropped)?;
		request.model.clone_from(&self.model);
		request.stream = self.streaming;
		Ok(request)
	}
}

impl ReadIntoIr<ir::Request> for generate_content::GenerateContentRequest {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// Refuses what only Gemini can honor: a cached prompt and several candidates.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
		let mut reader = Reader {
			dropped,
			pending_calls: Vec::new(),
		};
		let Self {
			contents,
			system_instruction,
			tools,
			tool_config,
			generation_config,
			safety_settings,
			cached_content,
			labels,
			rest,
		} = self;
		if cached_content.is_some() {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"gemini cachedContent can only be read by gemini"
			)));
		}
		if !safety_settings.is_empty() {
			reader.dropped.unread("safetySettings");
		}
		reader.unread_rest(&rest, String::new);

		let instructions = system_instruction.and_then(|content| reader.instructions(content));
		let mut history = Vec::with_capacity(contents.len());
		for (index, content) in contents.into_iter().enumerate() {
			reader.content(index, content, &mut history)?;
		}
		let tools = reader.tools(tools);
		let tool_choice = tool_config.and_then(|config| reader.tool_choice(config));
		let config = generation_config.unwrap_or_default();
		let generate_content::GenerationConfig {
			temperature,
			top_p,
			top_k,
			frequency_penalty,
			presence_penalty,
			max_output_tokens,
			stop_sequences,
			candidate_count,
			seed,
			response_mime_type,
			response_schema,
			response_json_schema,
			thinking_config,
			rest,
		} = config;
		if candidate_count.is_some_and(|count| count > 1) {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"gemini candidateCount above 1 can only be read by gemini"
			)));
		}
		for (field, present) in [
			("frequencyPenalty", frequency_penalty.is_some()),
			("presencePenalty", presence_penalty.is_some()),
			("seed", seed.is_some()),
		] {
			if present {
				reader
					.dropped
					.unread(|| format!("generationConfig.{field}"));
			}
		}
		reader.unread_rest(&rest, || "generationConfig".to_string());
		let output_format =
			reader.output_format(response_mime_type, response_schema, response_json_schema);

		Ok(ir::Request {
			model: None,
			max_output_tokens: max_output_tokens.map(|tokens| tokens as usize),
			speed: None,
			service_tier: None,
			instructions,
			history,
			temperature,
			top_p,
			top_k: top_k.map(|top_k| top_k as usize),
			stop_sequences,
			stream: false,
			reasoning: thinking_config.map_or_default(|config| reader.reasoning(config)),
			output_format,
			user_id: None,
			metadata: labels.map_or_default(|labels| reader.metadata(labels)),
			tools,
			tool_choice,
			parallel_tool_calls: None,
			cache: None,
		})
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
	/// Calls in the history without a result yet, by ID and name, oldest first.
	pending_calls: Vec<(String, String)>,
}

impl Reader<'_> {
	/// Gemini takes only text in a system instruction.
	fn instructions(&mut self, content: generate_content::Content) -> Option<Instructions> {
		self.unread_rest(&content.rest, || "systemInstruction".to_string());
		let mut parts = Vec::new();
		for (index, part) in content.parts.into_iter().enumerate() {
			match part {
				generate_content::Part::Text(generate_content::TextPart {
					text,
					thought: None | Some(false),
					thought_signature: None,
					rest,
				}) => {
					self.unread_rest(&rest, || format!("systemInstruction.parts[{index}]"));
					parts.push(TextPart::from(text));
				},
				_ => self
					.dropped
					.unread(|| format!("systemInstruction.parts[{index}]")),
			}
		}
		match parts.len() {
			0 => None,
			1 => parts.pop().map(|part| Instructions::Text(part.text)),
			_ => Some(Instructions::Parts(parts)),
		}
	}

	/// Splits one content entry into history items in order. A part that does not belong to the
	/// author's side, such as a function call from the user, is not read.
	fn content(
		&mut self,
		index: usize,
		content: generate_content::Content,
		history: &mut Vec<Item>,
	) -> Result<(), AIError> {
		let generate_content::Content { role, parts, rest } = content;
		let entry = Location {
			field: "contents",
			index,
			part: None,
			member: None,
		};
		self.unread_rest(&rest, || entry.to_string());
		let role = match role.as_deref() {
			Some("model") => Role::Assistant,
			// `function` is the legacy role of a turn holding function responses.
			_ => Role::User,
		};
		let mut message = Vec::new();
		let flush = |message: &mut Vec<(Location, Part)>, history: &mut Vec<Item>| {
			if message.is_empty() {
				return;
			}
			let plain = matches!(message.as_slice(), [(_, Part::Text(_))]);
			history.push(Item {
				location: entry,
				kind: ItemKind::Message {
					role,
					parts: std::mem::take(message),
					plain,
				},
			});
		};
		for (part_index, part) in parts.into_iter().enumerate() {
			let location = Location {
				part: Some(part_index),
				..entry
			};
			let path = || location.to_string();
			match (role, part) {
				(_, generate_content::Part::Text(text)) if text.thought == Some(true) => {
					if role == Role::User {
						self.dropped.unread(path);
						continue;
					}
					flush(&mut message, history);
					for kind in self.thought(text, location) {
						history.push(Item { location, kind });
					}
				},
				(_, generate_content::Part::Text(text)) => {
					if text
						.thought_signature
						.as_ref()
						.is_some_and(|s| !s.is_empty())
					{
						self
							.dropped
							.unread(|| format!("{location}.thoughtSignature"));
					}
					self.unread_rest(&text.rest, path);
					message.push((location, Part::Text(TextPart::from(text.text))));
				},
				(
					_,
					generate_content::Part::InlineData(generate_content::InlineDataPart {
						inline_data:
							generate_content::Blob {
								mime_type,
								data,
								rest: mut blob_rest,
							},
						rest,
					}),
				) => {
					self.unread_rest(&rest, path);
					let display_name = take_display_name(&mut blob_rest);
					self.unread_rest(&blob_rest, path);
					let part = if mime_type.starts_with("image/") {
						image_part(Source::Base64 {
							media_type: mime_type,
							data,
						})
					} else {
						Part::File(File {
							data: Some(ir::base64_data_url(&mime_type, &data)),
							id: None,
							url: None,
							filename: Some(display_name.unwrap_or_else(|| file_name(&mime_type, location))),
							cache: None,
						})
					};
					message.push((location, part));
				},
				(
					_,
					generate_content::Part::FileData(generate_content::FileDataPart {
						file_data:
							generate_content::FileData {
								mime_type,
								file_uri,
								rest: mut file_rest,
							},
						rest,
					}),
				) => {
					if file_uri.starts_with("gs://") {
						return Err(AIError::UnsupportedConversion(strng::literal!(
							"gemini gs:// fileData can only be read by gemini"
						)));
					}
					self.unread_rest(&rest, path);
					let display_name = take_display_name(&mut file_rest);
					self.unread_rest(&file_rest, path);
					let part = match mime_type {
						Some(media_type) if media_type.starts_with("image/") => {
							image_part(Source::Url(file_uri))
						},
						_ => Part::File(File {
							data: None,
							id: None,
							filename: display_name.or_else(|| {
								let path = file_uri.split(['?', '#']).next().unwrap_or_default();
								path.rsplit('/').next().map(str::to_string)
							}),
							url: Some(file_uri),
							cache: None,
						}),
					};
					message.push((location, part));
				},
				(Role::Assistant, generate_content::Part::FunctionCall(call)) => {
					flush(&mut message, history);
					let kind = self.function_call(call, location);
					history.push(Item { location, kind });
				},
				(Role::User, generate_content::Part::FunctionResponse(response)) => {
					flush(&mut message, history);
					let kind = self.function_response(response, location);
					history.push(Item { location, kind });
				},
				(_, _) => self.dropped.unread(path),
			}
		}
		flush(&mut message, history);
		Ok(())
	}

	/// A thought this gateway signed replays as the reasoning it carries; any other thought
	/// replays from its text, since only Gemini can check a Gemini signature.
	fn thought(&mut self, text: generate_content::TextPart, location: Location) -> Vec<ItemKind> {
		let generate_content::TextPart {
			text,
			thought: _,
			thought_signature,
			rest,
		} = text;
		self.unread_rest(&rest, || location.to_string());
		let signature = thought_signature.filter(|signature| !signature.is_empty());
		if let Some(blocks) = signature.as_deref().and_then(decode_signature) {
			return blocks
				.into_iter()
				.map(|block| match block {
					ReasoningCarrier::Thinking {
						thinking,
						signature,
					} => ItemKind::Reasoning {
						text: thinking,
						signature,
					},
					ReasoningCarrier::RedactedThinking { data } => ItemKind::RedactedReasoning { data },
				})
				.collect();
		}
		if signature.is_some() {
			self
				.dropped
				.unread(|| format!("{location}.thoughtSignature"));
		}
		if text.is_empty() {
			return Vec::new();
		}
		vec![ItemKind::Reasoning {
			text,
			signature: String::new(),
		}]
	}

	/// A call without an ID gets one from its position, which its result finds by name.
	fn function_call(
		&mut self,
		part: generate_content::FunctionCallPart,
		location: Location,
	) -> ItemKind {
		let generate_content::FunctionCallPart {
			function_call:
				generate_content::FunctionCall {
					name,
					id,
					args,
					rest: call_rest,
				},
			thought: _,
			thought_signature,
			rest,
		} = part;
		if thought_signature.is_some_and(|signature| !signature.is_empty()) {
			self
				.dropped
				.unread(|| format!("{location}.thoughtSignature"));
		}
		self.unread_rest(&rest, || location.to_string());
		self.unread_rest(&call_rest, || format!("{location}.functionCall"));
		let id = id.filter(|id| !id.is_empty()).unwrap_or_else(|| {
			format!(
				"call_{}_{}",
				location.index,
				location.part.unwrap_or_default()
			)
		});
		self.pending_calls.push((id.clone(), name.clone()));
		let arguments = match args {
			Value::Null => String::new(),
			args => args.to_string(),
		};
		ItemKind::ToolCall {
			id,
			name,
			arguments: arguments.into(),
			thought_signature: None,
			custom: false,
			cache: None,
		}
	}

	/// A response without an ID answers the oldest unanswered call of the same name.
	fn function_response(
		&mut self,
		part: generate_content::FunctionResponsePart,
		location: Location,
	) -> ItemKind {
		let generate_content::FunctionResponsePart {
			function_response:
				generate_content::FunctionResponse {
					name,
					id,
					response,
					rest: response_rest,
				},
			rest,
		} = part;
		self.unread_rest(&rest, || location.to_string());
		self.unread_rest(&response_rest, || format!("{location}.functionResponse"));
		let id = id.filter(|id| !id.is_empty());
		let pending = match &id {
			Some(id) => self.pending_calls.iter().position(|(call, _)| call == id),
			None => self
				.pending_calls
				.iter()
				.position(|(_, call)| *call == name),
		};
		let answered = pending.map(|index| self.pending_calls.remove(index).0);
		let call_id = id.or(answered).unwrap_or_else(|| {
			format!(
				"call_{}_{}",
				location.index,
				location.part.unwrap_or_default()
			)
		});
		let (content, is_error) = response_content(response);
		ItemKind::ToolResult {
			call_id,
			content: ToolResultContent::Text(content),
			is_error,
			cache: None,
		}
	}

	fn tools(&mut self, tools: Vec<generate_content::Tool>) -> Vec<Tool> {
		let mut out = Vec::new();
		for (index, tool) in tools.into_iter().enumerate() {
			let generate_content::Tool {
				function_declarations,
				rest,
			} = tool;
			// Built-in tools such as `googleSearch` run inside Gemini.
			self.unread_rest(&rest, || format!("tools[{index}]"));
			for (position, declaration) in function_declarations.into_iter().enumerate() {
				let generate_content::FunctionDeclaration {
					name,
					description,
					parameters_json_schema,
					mut rest,
				} = declaration;
				let parameters = rest
					.as_object_mut()
					.and_then(|rest| rest.remove("parameters"))
					.map(|schema| super::schema::to_json_schema(&schema));
				self.unread_rest(&rest, || {
					format!("tools[{index}].functionDeclarations[{position}]")
				});
				out.push(Tool::Function {
					name,
					description,
					parameters: parameters_json_schema.or(parameters),
					strict: None,
					cache: None,
				});
			}
		}
		out
	}

	fn tool_choice(&mut self, config: generate_content::ToolConfig) -> Option<ToolChoice> {
		let generate_content::ToolConfig {
			function_calling_config,
			rest,
		} = config;
		self.unread_rest(&rest, || "toolConfig".to_string());
		let generate_content::FunctionCallingConfig {
			mode,
			mut allowed_function_names,
			rest,
		} = function_calling_config?;
		self.unread_rest(&rest, || "toolConfig.functionCallingConfig".to_string());
		let choice = match mode.as_deref() {
			Some("ANY") if allowed_function_names.len() == 1 => {
				ToolChoice::Tool(allowed_function_names.remove(0))
			},
			Some("ANY") => ToolChoice::Required,
			Some("NONE") => ToolChoice::None,
			Some("AUTO") | None => ToolChoice::Auto,
			// `VALIDATED` and later modes.
			Some(_) => {
				self.dropped.unread("toolConfig.functionCallingConfig.mode");
				ToolChoice::Auto
			},
		};
		if !allowed_function_names.is_empty() {
			self
				.dropped
				.unread("toolConfig.functionCallingConfig.allowedFunctionNames");
		}
		Some(choice)
	}

	/// `responseSchema` uses Gemini's OpenAPI dialect; `responseJsonSchema` is JSON Schema.
	fn output_format(
		&mut self,
		mime_type: Option<String>,
		schema: Option<Value>,
		json_schema: Option<Value>,
	) -> Option<OutputFormat> {
		let schema =
			json_schema.or_else(|| schema.map(|schema| super::schema::to_json_schema(&schema)));
		match (mime_type.as_deref(), schema) {
			(_, Some(schema)) => Some(OutputFormat::JsonSchema {
				name: None,
				description: None,
				schema,
				strict: None,
			}),
			(Some("application/json"), None) => Some(OutputFormat::JsonObject),
			(None | Some("text/plain"), None) => None,
			(Some(_), None) => {
				self.dropped.unread("generationConfig.responseMimeType");
				None
			},
		}
	}

	/// A budget of 0 turns thinking off and -1 leaves it to the model; a level is an effort.
	fn reasoning(&mut self, config: generate_content::ThinkingConfig) -> Reasoning {
		let generate_content::ThinkingConfig {
			thinking_level,
			thinking_budget,
			// Thoughts always reach the client, so it can send their signatures back.
			include_thoughts: _,
			rest,
		} = config;
		self.unread_rest(&rest, || "generationConfig.thinkingConfig".to_string());
		const BUDGET: &str = "generationConfig.thinkingConfig.thinkingBudget";
		const LEVEL: &str = "generationConfig.thinkingConfig.thinkingLevel";
		let effort = thinking_level.and_then(|level| {
			let effort = match level.to_ascii_lowercase().as_str() {
				"minimal" => Effort::Minimal,
				"low" => Effort::Low,
				"medium" => Effort::Medium,
				"high" => Effort::High,
				_ => {
					self.dropped.unread(LEVEL);
					return None;
				},
			};
			Some(RequestField::new(effort, LEVEL))
		});
		let mode = match thinking_budget {
			None if effort.is_some() => Some(ReasoningMode::Effort),
			None => None,
			Some(0) => Some(ReasoningMode::Off),
			Some(budget) if budget < 0 => Some(ReasoningMode::Adaptive),
			Some(budget) => {
				let tokens = budget as u64;
				Some(ReasoningMode::Budget {
					tokens: RequestField::new(tokens, BUDGET),
					fallback_effort: crate::types::anthropic_effort_for_thinking_budget(tokens).into(),
				})
			},
		};
		let mode_path = if thinking_budget.is_some() {
			BUDGET
		} else {
			LEVEL
		};
		Reasoning {
			mode: mode.map(|mode| RequestField::new(mode, mode_path)),
			effort,
			display: None,
		}
	}

	fn metadata(&mut self, labels: serde_json::Map<String, Value>) -> BTreeMap<String, String> {
		let mut metadata = BTreeMap::new();
		for (key, value) in labels {
			match value {
				Value::String(value) => {
					metadata.insert(key, value);
				},
				_ => self.dropped.unread(|| format!("labels.{key}")),
			}
		}
		metadata
	}

	/// Records each field a typed struct does not model.
	fn unread_rest(&mut self, rest: &Value, path: impl Fn() -> String) {
		let Value::Object(fields) = rest else {
			return;
		};
		for key in fields.keys() {
			self.dropped.unread(|| {
				let path = path();
				if path.is_empty() {
					key.clone()
				} else {
					format!("{path}.{key}")
				}
			});
		}
	}
}

/// Gemini names inline data only by an optional `displayName`; OpenAI wants a file name.
fn take_display_name(rest: &mut Value) -> Option<String> {
	match rest.as_object_mut()?.remove("displayName")? {
		Value::String(name) => Some(name),
		_ => None,
	}
}

/// A file name for inline data, from its position and media type.
fn file_name(media_type: &str, location: Location) -> String {
	let extension = match media_type {
		"application/pdf" => "pdf",
		"text/plain" => "txt",
		"text/csv" => "csv",
		other => other.rsplit('/').next().unwrap_or("bin"),
	};
	format!(
		"contents-{}-{}.{extension}",
		location.index,
		location.part.unwrap_or_default()
	)
}

fn image_part(source: Source) -> Part {
	Part::Image {
		source,
		detail: None,
		cache: None,
	}
}

/// Gemini asks for a function's output under `output` and its failure under `error`; any other
/// shape is sent as JSON.
fn response_content(response: Value) -> (String, Option<bool>) {
	let text = |value: Value| match value {
		Value::String(text) => text,
		value => value.to_string(),
	};
	match response {
		Value::Object(mut fields) if fields.len() == 1 => {
			if let Some(error) = fields.remove("error") {
				return (text(error), Some(true));
			}
			match fields.remove("output").or_else(|| fields.remove("content")) {
				Some(output) => (text(output), None),
				None => (Value::Object(fields).to_string(), None),
			}
		},
		Value::Null => (String::new(), None),
		response => (text(response), None),
	}
}

/// `None` for a signature this gateway did not write, such as one from Gemini itself.
fn decode_signature(signature: &str) -> Option<Vec<ReasoningCarrier>> {
	let bytes = STANDARD.decode(signature).ok()?;
	ReasoningCarrier::decode(std::str::from_utf8(&bytes).ok()?)
}
