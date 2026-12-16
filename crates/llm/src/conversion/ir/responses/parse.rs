use std::collections::BTreeMap;

use agent_core::strng;
use serde_json::Value;

use super::ReasoningCarrier;
use crate::AIError;
use crate::conversion::GeminiThoughtSignature;
use crate::conversion::ir::{
	self, CacheMark, Document, Drops, File, Instructions, Item, ItemKind, Location, OutputFormat,
	Part, ReadIntoIr, Reasoning, ReasoningMode, RequestField, Role, Source, TextPart, Tool,
	ToolChoice, ToolResultContent, ToolResultPart,
};
use crate::types::responses::typed as responses;

impl ReadIntoIr<ir::Request> for responses::CreateResponse {
	type Context<'a> = &'a mut Drops;
	type Error = AIError;

	/// Callers flatten tool namespaces and keep the reply name map.
	fn into_ir(self, dropped: Self::Context<'_>) -> Result<ir::Request, Self::Error> {
		let mut reader = Reader { dropped };
		#[expect(
			deprecated,
			reason = "deprecated fields are still recorded when a client sends them"
		)]
		let Self {
			background,
			conversation,
			include,
			input,
			instructions,
			max_output_tokens,
			max_tool_calls,
			metadata,
			model,
			parallel_tool_calls,
			previous_response_id,
			prompt,
			prompt_cache_key,
			prompt_cache_retention,
			reasoning,
			safety_identifier,
			service_tier,
			store,
			stream,
			stream_options,
			temperature,
			text,
			tool_choice,
			tools,
			top_logprobs,
			top_p,
			truncation,
			context_management,
			prompt_cache_options,
			moderation,
			access_programs,
		} = self;
		// Only OpenAI can resolve state it stored, and without it the model answers out of context.
		for (present, refused) in [
			(
				previous_response_id.is_some(),
				"responses previous_response_id refers to a response stored by OpenAI; send the full history in input",
			),
			(
				conversation.is_some(),
				"responses conversation refers to a conversation stored by OpenAI; send the full history in input",
			),
			(
				prompt.is_some(),
				"responses prompt refers to a template stored by OpenAI; render it into instructions and input",
			),
		] {
			if present {
				return Err(AIError::UnsupportedConversion(strng::new(refused)));
			}
		}
		for (field, present) in [
			("background", background.is_some()),
			("include", include.is_some()),
			("max_tool_calls", max_tool_calls.is_some()),
			("prompt_cache_key", prompt_cache_key.is_some()),
			("prompt_cache_retention", prompt_cache_retention.is_some()),
			("store", store.is_some()),
			("stream_options", stream_options.is_some()),
			("top_logprobs", top_logprobs.is_some()),
			("truncation", truncation.is_some()),
			("context_management", context_management.is_some()),
			("prompt_cache_options", prompt_cache_options.is_some()),
			("moderation", moderation.is_some()),
			("access_programs", access_programs.is_some()),
		] {
			if present {
				reader.dropped.unread(field);
			}
		}

		let history = match input {
			responses::InputParam::Text(text) => {
				let location = Location {
					field: "input",
					index: 0,
					part: None,
					member: None,
				};
				vec![Item {
					location,
					kind: ItemKind::Message {
						role: Role::User,
						parts: vec![(location, Part::Text(text.into()))],
						plain: false,
					},
				}]
			},
			responses::InputParam::Items(items) => reader.read_items(items)?,
		};
		let tools = reader.read_tools(tools.unwrap_or_default())?;
		let (output_format, verbosity) = text
			.map(|text| (read_output_format(text.format), text.verbosity))
			.unzip();
		if verbosity.flatten().is_some() {
			reader.dropped.unread("text.verbosity");
		}

		Ok(ir::Request {
			model,
			max_output_tokens: max_output_tokens.map(|tokens| tokens as usize),
			instructions: instructions.map(Instructions::Text),
			history,
			temperature,
			top_p,
			top_k: None,
			stop_sequences: Vec::new(),
			stream: stream.unwrap_or_default(),
			reasoning: reasoning.map_or_default(|reasoning| reader.read_reasoning(reasoning)),
			output_format: output_format.flatten(),
			user_id: safety_identifier,
			metadata: metadata.map_or_default(BTreeMap::from_iter),
			tool_choice: tool_choice.and_then(|choice| reader.read_tool_choice(choice)),
			tools,
			parallel_tool_calls: parallel_tool_calls
				.map(|allowed| RequestField::new(allowed, "parallel_tool_calls")),
			cache: None,
			speed: service_tier.as_ref().and_then(super::read_speed),
			service_tier: service_tier.as_ref().map(enum_name),
		})
	}
}

struct Reader<'a> {
	dropped: &'a mut Drops,
}

impl Reader<'_> {
	fn read_items(&mut self, items: Vec<responses::InputItem>) -> Result<Vec<Item>, AIError> {
		let mut history = Vec::with_capacity(items.len());
		for (index, item) in items.into_iter().enumerate() {
			let location = Location {
				field: "input",
				index,
				part: None,
				member: None,
			};
			if let responses::InputItem::Item(responses::Item::Reasoning(reasoning)) = item {
				let kinds = self.read_reasoning_item(reasoning, location);
				history.extend(kinds.into_iter().map(|kind| Item { location, kind }));
				continue;
			}
			if let Some(kind) = self.read_item(item, location)? {
				history.push(Item { location, kind });
			}
		}
		ir::attach_thought_signatures(&mut history, self.dropped);
		Ok(history)
	}

	fn read_reasoning_item(
		&mut self,
		reasoning: responses::ReasoningItem,
		location: Location,
	) -> Vec<ItemKind> {
		let encrypted = reasoning.encrypted_content;
		if let Some(encrypted) = encrypted
			.as_ref()
			.filter(|encrypted| GeminiThoughtSignature::decode(encrypted).is_some())
		{
			return vec![ItemKind::Reasoning {
				text: String::new(),
				signature: encrypted.clone(),
			}];
		}
		// Signed reasoning replays from `encrypted_content` alone, as clients may drop `content`.
		// Reasoning a provider did not sign replays from its text.
		let Some(blocks) = encrypted.as_deref().and_then(ReasoningCarrier::decode) else {
			let unsigned: Vec<_> = reasoning
				.content
				.unwrap_or_default()
				.into_iter()
				.map(|content| {
					let responses::ReasoningItemContent::ReasoningText(content) = content;
					ItemKind::Reasoning {
						text: content.text,
						signature: String::new(),
					}
				})
				.collect();
			if unsigned.is_empty() {
				self.dropped.unread(|| location.to_string());
			}
			return unsigned;
		};
		blocks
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
			.collect()
	}

	fn read_item(
		&mut self,
		item: responses::InputItem,
		location: Location,
	) -> Result<Option<ItemKind>, AIError> {
		let item = match item {
			responses::InputItem::EasyMessage(responses::EasyInputMessage {
				role,
				content,
				phase,
				..
			}) => {
				if phase.is_some() {
					self.dropped.unread(|| format!("{location}.phase"));
				}
				let role = match role {
					responses::Role::User => Role::User,
					responses::Role::Assistant => Role::Assistant,
					responses::Role::System => Role::System,
					responses::Role::Developer => Role::Developer,
				};
				let kind = match content {
					responses::EasyInputContent::Text(text) => ItemKind::Message {
						role,
						parts: vec![(location, Part::Text(text.into()))],
						plain: true,
					},
					responses::EasyInputContent::ContentList(parts) => ItemKind::Message {
						role,
						parts: self.read_content(parts, location)?,
						plain: false,
					},
				};
				return Ok(Some(kind));
			},
			responses::InputItem::Item(item) => item,
			responses::InputItem::ItemReference(_) => {
				// An untyped item with an id also reads as a reference, whatever else it carries.
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"responses item_reference refers to an item stored by OpenAI; send the item itself, with its type, in input"
				)));
			},
			responses::InputItem::Program(_)
			| responses::InputItem::ProgramOutput(_)
			| responses::InputItem::CompactionTrigger(_) => {
				self.dropped.unread(|| location.to_string());
				return Ok(None);
			},
		};
		Ok(Some(match item {
			responses::Item::Message(responses::MessageItem::Input(responses::InputMessage {
				content,
				role,
				..
			})) => {
				let role = match role {
					responses::InputRole::User => Role::User,
					responses::InputRole::System => Role::System,
					responses::InputRole::Developer => Role::Developer,
				};
				ItemKind::Message {
					role,
					parts: self.read_content(content, location)?,
					plain: false,
				}
			},
			responses::Item::Message(responses::MessageItem::Output(message)) => ItemKind::Message {
				role: Role::Assistant,
				parts: self.read_output_content(message.content, location),
				plain: true,
			},
			responses::Item::FunctionCall(responses::FunctionToolCall {
				arguments,
				call_id,
				name,
				namespace,
				..
			}) => {
				if namespace.is_some_and(|namespace| !namespace.is_empty()) {
					self.dropped.unread(|| format!("{location}.namespace"));
				}
				ItemKind::ToolCall {
					id: call_id,
					name,
					arguments: arguments.into(),
					thought_signature: None,
					custom: false,
					cache: None,
				}
			},
			responses::Item::FunctionCallOutput(responses::FunctionCallOutputItemParam {
				call_id: Some(call_id),
				output,
				..
			}) if !call_id.is_empty() => ItemKind::ToolResult {
				call_id,
				content: match output {
					responses::FunctionCallOutput::Text(text) => ToolResultContent::Text(text),
					responses::FunctionCallOutput::Content(parts) => self.read_tool_output(parts, location),
				},
				is_error: None,
				cache: None,
			},
			// Codex sends heartbeats as tool output without a call ID.
			responses::Item::FunctionCallOutput(responses::FunctionCallOutputItemParam {
				output,
				..
			}) => ItemKind::Message {
				role: Role::User,
				parts: match output {
					responses::FunctionCallOutput::Text(text) => vec![(location, Part::Text(text.into()))],
					responses::FunctionCallOutput::Content(parts) => self.read_content(parts, location)?,
				},
				plain: false,
			},
			responses::Item::CustomToolCall(responses::CustomToolCall {
				call_id,
				input,
				name,
				..
			}) => ItemKind::ToolCall {
				id: call_id,
				name,
				arguments: input.into(),
				thought_signature: None,
				custom: true,
				cache: None,
			},
			responses::Item::CustomToolCallOutput(responses::CustomToolCallOutput {
				call_id,
				output,
				..
			}) => ItemKind::ToolResult {
				call_id,
				content: match output {
					responses::CustomToolCallOutputOutput::Text(text) => ToolResultContent::Text(text),
					responses::CustomToolCallOutputOutput::List(parts) => {
						self.read_tool_output(parts, location)
					},
				},
				is_error: None,
				cache: None,
			},
			_ => {
				self.dropped.unread(|| location.to_string());
				return Ok(None);
			},
		}))
	}

	fn read_content(
		&mut self,
		content: Vec<responses::InputContent>,
		location: Location,
	) -> Result<Vec<(Location, Part)>, AIError> {
		let mut parts = Vec::with_capacity(content.len());
		for (index, part) in content.into_iter().enumerate() {
			let location = Location {
				part: Some(index),
				..location
			};
			let part = match part {
				responses::InputContent::InputText(responses::InputTextContent {
					text,
					prompt_cache_breakpoint,
				}) => Part::Text(TextPart {
					text,
					citations: None,
					cache: prompt_cache_breakpoint.map(CacheMark::from),
				}),
				responses::InputContent::InputImage(responses::InputImageContent {
					detail,
					file_id,
					image_url,
					prompt_cache_breakpoint,
				}) => Part::Image {
					source: read_image_source(image_url, file_id),
					detail: Some(detail.into()),
					cache: prompt_cache_breakpoint.map(CacheMark::from),
				},
				responses::InputContent::InputFile(responses::InputFileContent {
					file_data,
					file_id,
					file_url,
					filename,
					detail,
					prompt_cache_breakpoint,
				}) => {
					if detail.is_some() {
						self.dropped.unread(|| format!("{location}.detail"));
					}
					// A `data:` URL is inline data, whichever field the client put it in.
					let (file_data, file_url) = match (file_data, file_url) {
						(None, Some(url)) if url.starts_with("data:") => (Some(url), None),
						other => other,
					};
					Part::File(File {
						data: file_data,
						id: file_id,
						url: file_url,
						filename,
						cache: prompt_cache_breakpoint.map(CacheMark::from),
					})
				},
			};
			parts.push((location, part));
		}
		Ok(parts)
	}

	fn read_output_content(
		&mut self,
		content: Vec<responses::OutputMessageContent>,
		location: Location,
	) -> Vec<(Location, Part)> {
		let mut parts = Vec::with_capacity(content.len());
		for (index, part) in content.into_iter().enumerate() {
			let location = Location {
				part: Some(index),
				..location
			};
			let text = match part {
				responses::OutputMessageContent::OutputText(responses::OutputTextContent {
					text,
					annotations,
					..
				}) => {
					if !annotations.is_empty() {
						self.dropped.unread(|| format!("{location}.annotations"));
					}
					text
				},
				responses::OutputMessageContent::Refusal(refusal) => refusal.refusal,
			};
			parts.push((location, Part::Text(text.into())));
		}
		parts
	}

	fn read_tool_output(
		&mut self,
		content: Vec<responses::InputContent>,
		location: Location,
	) -> ToolResultContent {
		let mut parts = Vec::with_capacity(content.len());
		for (index, part) in content.into_iter().enumerate() {
			parts.push(match part {
				responses::InputContent::InputText(responses::InputTextContent {
					text,
					prompt_cache_breakpoint,
				}) => ToolResultPart::Text(TextPart {
					text,
					citations: None,
					cache: prompt_cache_breakpoint.map(CacheMark::from),
				}),
				responses::InputContent::InputImage(responses::InputImageContent {
					file_id,
					image_url,
					prompt_cache_breakpoint,
					..
				}) => ToolResultPart::Image {
					source: read_image_source(image_url, file_id),
					cache: prompt_cache_breakpoint.map(CacheMark::from),
				},
				responses::InputContent::InputFile(responses::InputFileContent {
					file_data,
					file_id,
					file_url,
					filename,
					detail,
					prompt_cache_breakpoint,
				}) => {
					if detail.is_some() {
						self
							.dropped
							.unread(|| format!("{location}.output[{index}].detail"));
					}
					ToolResultPart::Document(Document {
						source: tool_output_file_source(file_data, file_url, file_id),
						title: filename,
						context: None,
						citations: None,
						cache: prompt_cache_breakpoint.map(CacheMark::from),
					})
				},
			});
		}
		ToolResultContent::Parts(parts)
	}

	fn read_reasoning(&mut self, reasoning: responses::Reasoning) -> Reasoning {
		let responses::Reasoning {
			effort,
			summary,
			mode,
			context,
		} = reasoning;
		if mode.is_some() {
			self.dropped.unread("reasoning.mode");
		}
		if context.is_some() {
			self.dropped.unread("reasoning.context");
		}
		// TODO(mk): Decide whether a summary request maps to a summarized display.
		let display = match summary {
			Some(_) => {
				self.dropped.unread("reasoning.summary");
				None
			},
			None => None,
		};
		let effort = self
			.read_effort(effort)
			.map(|effort| RequestField::new(effort, "reasoning.effort"));
		Reasoning {
			mode: effort
				.as_ref()
				.map(|effort| RequestField::new(ReasoningMode::Effort, effort.path)),
			effort,
			display,
		}
	}

	fn read_effort(&mut self, effort: Option<responses::ReasoningEffort>) -> Option<ir::Effort> {
		effort.map(Into::into)
	}

	fn read_tools(&mut self, tools: Vec<responses::Tool>) -> Result<Vec<Tool>, AIError> {
		let mut out = Vec::with_capacity(tools.len());
		for (index, tool) in tools.into_iter().enumerate() {
			out.push(match tool {
				responses::Tool::Function(responses::FunctionTool {
					name,
					parameters,
					strict,
					description,
					defer_loading,
					r#async,
					output_schema,
					allowed_callers,
				}) => {
					for (field, present) in [
						("defer_loading", defer_loading.is_some()),
						("async", r#async.is_some()),
						("output_schema", output_schema.is_some()),
						("allowed_callers", allowed_callers.is_some()),
					] {
						if present {
							self.dropped.unread(|| format!("tools[{index}].{field}"));
						}
					}
					Tool::Function {
						name,
						description,
						parameters,
						strict,
						cache: None,
					}
				},
				responses::Tool::Custom(responses::CustomToolParam {
					name,
					description,
					format,
					..
				}) => Tool::Custom {
					name,
					description,
					format: serde_json::to_value(format).map_err(AIError::RequestMarshal)?,
				},
				tool => {
					let Value::Object(mut config) =
						serde_json::to_value(tool).map_err(AIError::RequestMarshal)?
					else {
						unreachable!("Responses tools serialize as objects");
					};
					let Some(Value::String(kind)) = config.remove("type") else {
						unreachable!("Responses tools are tagged by type");
					};
					Tool::Server {
						name: kind.clone(),
						kind,
						cache: None,
						config: config.into_iter().collect(),
					}
				},
			});
		}
		Ok(out)
	}

	fn read_tool_choice(&mut self, choice: responses::ToolChoiceParam) -> Option<ToolChoice> {
		let choice = match choice {
			responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::Auto) => ToolChoice::Auto,
			responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::Required) => {
				ToolChoice::Required
			},
			responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::None) => ToolChoice::None,
			responses::ToolChoiceParam::Function(responses::ToolChoiceFunction { name }) => {
				ToolChoice::Tool(name)
			},
			responses::ToolChoiceParam::Custom(responses::ToolChoiceCustom { name }) => {
				ToolChoice::Custom(name)
			},
			responses::ToolChoiceParam::BuiltIn(_)
			| responses::ToolChoiceParam::AllowedTools(_)
			| responses::ToolChoiceParam::Mcp(_)
			| responses::ToolChoiceParam::ProgrammaticToolCalling
			| responses::ToolChoiceParam::ApplyPatch
			| responses::ToolChoiceParam::Shell => {
				self.dropped.unread("tool_choice");
				return None;
			},
		};
		Some(choice)
	}
}

fn read_image_source(image_url: Option<String>, file_id: Option<String>) -> Source {
	match (
		image_url.filter(|url| !url.is_empty()),
		file_id.filter(|id| !id.is_empty()),
	) {
		(Some(url), _) => Source::Url(url),
		(None, Some(id)) => Source::File(id),
		(None, None) => Source::Incomplete("responses input_image missing image_url and file_id"),
	}
}

/// Messages tool results accept inline PDFs and cannot resolve OpenAI file IDs.
///
/// TODO(mk): Keep the source and let the Messages writer refuse it, so other destinations can send it.
fn tool_output_file_source(
	file_data: Option<String>,
	file_url: Option<String>,
	file_id: Option<String>,
) -> Source {
	match (file_data, file_url, file_id) {
		(Some(data), _, _) => match crate::conversion::completions::parse_data_url(&data) {
			Some((media_type, _)) if media_type.eq_ignore_ascii_case("application/pdf") => {
				Source::Url(data)
			},
			_ => Source::Incomplete(
				"responses input_file in a tool output must be a base64 PDF data URL for messages",
			),
		},
		(None, Some(url), _) => Source::Url(url),
		(None, None, Some(_)) => Source::Incomplete(
			"responses input_file file_id cannot be resolved by messages; send file_data",
		),
		(None, None, None) => {
			Source::Incomplete("responses input_file needs file_data, file_url or file_id")
		},
	}
}

fn read_output_format(format: responses::TextResponseFormatConfiguration) -> Option<OutputFormat> {
	match format {
		responses::TextResponseFormatConfiguration::Text => None,
		responses::TextResponseFormatConfiguration::JsonObject => Some(OutputFormat::JsonObject),
		responses::TextResponseFormatConfiguration::JsonSchema(
			responses::ResponseFormatJsonSchema {
				description,
				name,
				schema,
				strict,
			},
		) => Some(OutputFormat::JsonSchema {
			name: Some(name),
			description,
			schema,
			strict,
		}),
	}
}

fn enum_name(value: &impl serde::Serialize) -> String {
	match serde_json::to_value(value) {
		Ok(serde_json::Value::String(name)) => name,
		Ok(serde_json::Value::Object(mut object)) => match object.remove("type") {
			Some(serde_json::Value::String(name)) => name,
			other => unreachable!("tagged enum without a type: {other:?}"),
		},
		other => unreachable!("not a named enum value: {other:?}"),
	}
}

impl From<responses::PromptCacheBreakpointConfig> for ir::CacheMark {
	fn from(breakpoint: responses::PromptCacheBreakpointConfig) -> Self {
		Self {
			ttl: breakpoint.ttl.map(|ttl| enum_name(&ttl)),
		}
	}
}
