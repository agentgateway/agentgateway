//! OpenAI Responses: writes requests and reads buffered replies.
//!
//! Responses request parsing and buffered reply rendering are pending.

use agent_core::strng;

use crate::AIError;
use crate::conversion::ir::{self, Speed};
use crate::types::responses::typed as responses;

pub mod request {
	use std::collections::BTreeMap;

	use agent_core::strng;
	use rand::RngExt;
	use serde_json::{Map, Value, json};

	use super::{ReasoningCarrier, Via, enum_name, unsupported};
	use crate::AIError;
	use crate::conversion::ir::{
		self, CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind,
		Location, OutputFormat, Part, ReadIntoIr, Reasoning, ReasoningField, ReasoningMode, Role,
		Source, Speed, TextPart, Tool, ToolChoice, ToolResultContent, ToolResultPart, WriteFromIr,
		base64_data_url, keep_cache,
	};
	use crate::conversion::{
		GeminiThoughtSignature, supports_prompt_cache_breakpoint, supports_reasoning_effort,
	};
	use crate::types::responses::{
		RawInputItem, Request as PassthroughRequest, RequestInput, RequestReasoning, typed as responses,
	};

	#[derive(Debug, Clone, Copy, Default)]
	pub struct RequestOptions {
		/// The route the request takes to the provider, when its clients expect what that route sent
		/// before the IR. `None` for routes with no such rules, whichever API they reach.
		// TODO(mk): Move each route to the default reading and remove this option.
		pub via: Option<Via>,
	}

	impl ReadIntoIr<ir::Request> for responses::CreateResponse {
		type Context<'a> = (RequestOptions, &'a mut Drops);
		type Error = AIError;

		/// Reads a Responses request. Fields only OpenAI acts on, such as stored conversation state,
		/// are recorded as dropped; a route that must refuse them checks before reading. Namespace
		/// tools must already be flattened: the caller keeps the map that restores their names in the
		/// reply.
		fn into_ir(self, (options, dropped): Self::Context<'_>) -> Result<ir::Request, Self::Error> {
			let via_completions = options.via == Some(Via::Completions);
			let mut reader = Reader {
				dropped,
				via_completions,
			};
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
			for (field, present) in [
				("background", background.is_some()),
				("conversation", conversation.is_some()),
				("include", include.is_some()),
				("max_tool_calls", max_tool_calls.is_some()),
				("previous_response_id", previous_response_id.is_some()),
				("prompt", prompt.is_some()),
				("prompt_cache_key", prompt_cache_key.is_some()),
				("prompt_cache_retention", prompt_cache_retention.is_some()),
				("safety_identifier", safety_identifier.is_some()),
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
				metadata: reader.read_metadata(metadata),
				tool_choice: tool_choice.and_then(|choice| reader.read_tool_choice(choice, &tools)),
				tools,
				parallel_tool_calls,
				cache: None,
				speed: service_tier.and_then(|tier| reader.read_speed(&tier)),
			})
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
		via_completions: bool,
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
			Ok(history)
		}

		/// Replays reasoning this gateway wrote into `encrypted_content`: a Gemini thought signature,
		/// or the carrier for signed and redacted reasoning. Other reasoning means nothing to another
		/// provider.
		fn read_reasoning_item(
			&mut self,
			reasoning: responses::ReasoningItem,
			location: Location,
		) -> Vec<ItemKind> {
			let Some(encrypted) = reasoning.encrypted_content else {
				self.dropped.unread(|| location.to_string());
				return Vec::new();
			};
			if GeminiThoughtSignature::decode(&encrypted).is_some() {
				return vec![ItemKind::Reasoning {
					text: String::new(),
					signature: encrypted,
				}];
			}
			let Some(blocks) = ReasoningCarrier::decode(&encrypted) else {
				self.dropped.unread(|| location.to_string());
				return Vec::new();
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

		/// `None` for an item that has no meaning outside OpenAI, already recorded as unread.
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
						responses::Role::System if !self.via_completions => Role::System,
						responses::Role::System | responses::Role::Developer => Role::Developer,
					};
					let kind = match content {
						responses::EasyInputContent::Text(text) => ItemKind::Message {
							role,
							parts: vec![(location, Part::Text(text.into()))],
							plain: true,
						},
						responses::EasyInputContent::ContentList(parts) => ItemKind::Message {
							role,
							parts: self.read_content(role, parts, location)?,
							plain: false,
						},
					};
					return Ok(Some(kind));
				},
				responses::InputItem::Item(item) => item,
				responses::InputItem::ItemReference(_)
				| responses::InputItem::Program(_)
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
						parts: self.read_content(role, content, location)?,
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
						arguments,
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
				// A custom call carries free-form text, which the old Chat Completions translator sent as
				// a JSON string.
				responses::Item::CustomToolCall(responses::CustomToolCall {
					call_id,
					input,
					name,
					..
				}) => ItemKind::ToolCall {
					id: call_id,
					name,
					arguments: if self.via_completions {
						Value::String(input).to_string()
					} else {
						input
					},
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
						responses::CustomToolCallOutputOutput::List(_) if self.via_completions => {
							self.dropped.unread(|| location.to_string());
							return Ok(None);
						},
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

		/// Refuses media outside user turns, which the Responses API itself rejects.
		fn read_content(
			&mut self,
			role: Role,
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
					responses::InputContent::InputImage(_) | responses::InputContent::InputFile(_)
						if role != Role::User =>
					{
						return unsupported(
							"responses image and file inputs are allowed only in user messages",
						);
					},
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

		/// A refusal is the assistant's own words, so it is read as text. The old Chat Completions
		/// translator joined the text parts with newlines and dropped refusals.
		fn read_output_content(
			&mut self,
			content: Vec<responses::OutputMessageContent>,
			location: Location,
		) -> Vec<(Location, Part)> {
			let mut texts = Vec::with_capacity(content.len());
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
					responses::OutputMessageContent::Refusal(_) if self.via_completions => {
						self.dropped.unread(|| location.to_string());
						continue;
					},
					responses::OutputMessageContent::Refusal(refusal) => refusal.refusal,
				};
				texts.push((location, text));
			}
			if self.via_completions {
				let text = texts
					.into_iter()
					.map(|(_, text)| text)
					.collect::<Vec<_>>()
					.join("\n");
				if text.is_empty() {
					return Vec::new();
				}
				return vec![(location, Part::Text(text.into()))];
			}
			texts
				.into_iter()
				.map(|(location, text)| (location, Part::Text(text.into())))
				.collect()
		}

		/// The old Chat Completions translator sent only the text parts, joined into one string.
		fn read_tool_output(
			&mut self,
			content: Vec<responses::InputContent>,
			location: Location,
		) -> ToolResultContent {
			if self.via_completions {
				return ToolResultContent::Text(self.read_tool_output_text(content, location));
			}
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

		fn read_tool_output_text(
			&mut self,
			content: Vec<responses::InputContent>,
			location: Location,
		) -> String {
			let mut texts = Vec::with_capacity(content.len());
			for (index, part) in content.into_iter().enumerate() {
				match part {
					responses::InputContent::InputText(responses::InputTextContent {
						text,
						prompt_cache_breakpoint,
					}) => {
						if prompt_cache_breakpoint.is_some() {
							self
								.dropped
								.unread(|| format!("{location}.output[{index}].prompt_cache_breakpoint"));
						}
						texts.push(text);
					},
					responses::InputContent::InputImage(_) | responses::InputContent::InputFile(_) => {
						self
							.dropped
							.unread(|| format!("{location}.output[{index}]"));
					},
				}
			}
			texts.join("\n")
		}

		fn read_metadata(
			&mut self,
			metadata: Option<std::collections::HashMap<String, String>>,
		) -> BTreeMap<String, String> {
			match metadata {
				Some(_) if self.via_completions => {
					self.dropped.unread("metadata");
					BTreeMap::new()
				},
				metadata => metadata.map_or_default(BTreeMap::from_iter),
			}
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
				Some(summary) if self.via_completions => Some(ReasoningField::new(
					enum_name(&summary),
					"reasoning.summary",
				)),
				Some(_) => {
					self.dropped.unread("reasoning.summary");
					None
				},
				None => None,
			};
			Reasoning {
				mode: None,
				effort: self
					.read_effort(effort)
					.map(|effort| ReasoningField::new(effort, "reasoning.effort")),
				display,
			}
		}

		/// A `none` effort is left out, so the provider uses its default.
		fn read_effort(&mut self, effort: Option<responses::ReasoningEffort>) -> Option<ir::Effort> {
			match effort? {
				responses::ReasoningEffort::None => {
					self.dropped.unread("reasoning.effort");
					None
				},
				effort => Some(effort.into()),
			}
		}

		/// Tools OpenAI runs itself become server tools, which a writer can drop by name.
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

		fn read_speed(&mut self, tier: &responses::ServiceTierResponses) -> Option<Speed> {
			let speed = super::read_speed(tier);
			if speed.is_none() {
				self.dropped.unread("service_tier");
			}
			speed
		}

		/// A choice that forces a built-in tool or limits the allowed tools is dropped, since no
		/// other provider can enforce it.
		fn read_tool_choice(
			&mut self,
			choice: responses::ToolChoiceParam,
			tools: &[Tool],
		) -> Option<ToolChoice> {
			let choice = match choice {
				responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::Auto) => ToolChoice::Auto,
				responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::Required) => {
					ToolChoice::Required
				},
				responses::ToolChoiceParam::Option(responses::ToolChoiceOptions::None) => ToolChoice::None,
				responses::ToolChoiceParam::Function(responses::ToolChoiceFunction { name }) => {
					ToolChoice::Tool(name)
				},
				responses::ToolChoiceParam::Custom(responses::ToolChoiceCustom { name })
					if !self.via_completions =>
				{
					ToolChoice::Tool(name)
				},
				responses::ToolChoiceParam::Custom(_)
				| responses::ToolChoiceParam::BuiltIn(_)
				| responses::ToolChoiceParam::AllowedTools(_)
				| responses::ToolChoiceParam::Mcp(_)
				| responses::ToolChoiceParam::ProgrammaticToolCalling
				| responses::ToolChoiceParam::ApplyPatch
				| responses::ToolChoiceParam::Shell => {
					self.dropped.unread("tool_choice");
					return None;
				},
			};
			// The writer refuses a choice it cannot keep; the old translator dropped it.
			if self.via_completions
				&& !tools
					.iter()
					.any(|tool| matches!(tool, Tool::Function { .. }))
			{
				self.dropped.unread("tool_choice");
				return None;
			}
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

	/// Messages takes an inline document in a tool result only as a PDF, and cannot resolve an
	/// OpenAI file ID. A URL is left for the provider to fetch.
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

	fn read_output_format(
		format: responses::TextResponseFormatConfiguration,
	) -> Option<OutputFormat> {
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

	impl WriteFromIr<ir::Request> for PassthroughRequest {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		/// Writes a Responses request. Refuses parts the destination would misread.
		fn from_ir(req: ir::Request, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
			let mut writer = Writer {
				dropped,
				supports_cache: supports_prompt_cache_breakpoint(req.model.as_deref().unwrap_or_default()),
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
				metadata,
				tools,
				tool_choice,
				parallel_tool_calls,
				cache,
				speed,
			} = req;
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
					Value::Bool(parallel_tool_calls),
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
	}

	impl Writer<'_> {
		/// With a usable cache mark, blocks go in a system message so each keeps its breakpoint;
		/// otherwise they join `instructions`.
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
				push_input_message("system", content, &mut input);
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
			let instructions = texts.join("\n");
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
			if !supports_reasoning_effort(model) {
				// Dropping the mode covers its display.
				if let Some(mode) = mode.filter(|mode| mode.value != ReasoningMode::Off) {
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
				None => effort_value,
				Some(ReasoningMode::Off) => {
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
				} => self.system_message("system", parts, out),
				ItemKind::Message {
					role: Role::Developer,
					parts,
					..
				} => self.system_message("developer", parts, out),
				ItemKind::ToolCall {
					id,
					name,
					arguments,
					cache,
				} => {
					if cache.is_some() {
						self
							.dropped
							.unsupported(|| format!("{location}.cache_control"));
					}
					// Messages preserves the call ID, not the optional Responses item ID.
					out.push(RawInputItem::from_value(json!({
						"type": "function_call",
						"call_id": id,
						"name": name,
						"arguments": arguments,
						"status": "completed",
					})));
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
					out.push(RawInputItem::from_value(json!({
						"type": "function_call_output",
						"call_id": call_id,
						"output": output,
						"status": status,
					})));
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
				}
			}
			push_input_message("user", content, out);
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
						let mut value = json!({
							"type": "output_text",
							"text": text,
							"annotations": [],
						});
						self.mark(&mut value, cache, path);
						content.push(value);
					},
					Part::Image { .. } | Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
				}
			}
			push_output_message(content, out);
		}

		fn system_message(
			&mut self,
			role: &'static str,
			parts: Vec<(Location, Part)>,
			out: &mut Vec<RawInputItem>,
		) {
			let mut content = Vec::with_capacity(parts.len());
			for (location, part) in parts {
				let path = || location.to_string();
				match part {
					Part::Text(text) => content.push(self.input_text(text, path)),
					Part::Image { .. } | Part::Document(_) | Part::File(_) => self.dropped.unsupported(path),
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
		fn document(
			&mut self,
			document: Document,
			path: impl Fn() -> String,
		) -> Result<Value, AIError> {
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
			// Only inline data carries a filename.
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
					json!({
						"type": "input_file",
						"filename": filename,
						"file_data": base64_data_url(&media_type, &data),
					})
				},
				Source::Url(url) => json!({
					"type": "input_file",
					"file_url": url,
				}),
				Source::File(file_id) => json!({
					"type": "input_file",
					"file_id": file_id,
				}),
				Source::Text(data) => json!({
					"type": "input_text",
					"text": data,
				}),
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
			// Responses sends a lone unmarked text as a string either way.
			let content = match content {
				ToolResultContent::Text(text) => vec![ToolResultPart::Text(text.into())],
				ToolResultContent::Parts(parts) => parts,
			};
			let mark_last = keep_cache(cache, self.supports_cache, self.dropped, &path);
			let requires_array = mark_last
				|| content.iter().any(|part| match part {
					ToolResultPart::Text(TextPart { cache, .. })
					| ToolResultPart::ToolReference { cache, .. } => self.supports_cache && cache.is_some(),
					ToolResultPart::Image { .. } | ToolResultPart::Document(_) => true,
					ToolResultPart::Unread { .. } => false,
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
					ToolResultPart::Unread { .. } => {},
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

		/// The text parts joined by newlines, moved rather than copied when there is only one.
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
					ToolResultPart::Unread { .. } => continue,
					ToolResultPart::Image { .. } | ToolResultPart::Document(_) => {
						unreachable!("media needs the array form")
					},
				};
				let kept = keep_cache(cache, self.supports_cache, self.dropped, part_path);
				assert!(!kept, "a kept cache mark needs the array form");
				texts.push(text);
			}
			if texts.len() == 1 {
				return texts.swap_remove(0);
			}
			texts.join("\n")
		}

		fn mark(&mut self, part: &mut Value, cache: Option<CacheMark>, path: impl FnOnce() -> String) {
			if keep_cache(cache, self.supports_cache, self.dropped, path) {
				insert_breakpoint(part);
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
			Source::Base64 { media_type, data } => Ok(json!({
				"type": "input_image",
				"image_url": base64_data_url(&media_type, &data),
				"detail": detail,
			})),
			Source::Url(url) => Ok(json!({
				"type": "input_image",
				"image_url": url,
				"detail": detail,
			})),
			Source::File(file_id) => Ok(json!({
				"type": "input_image",
				"file_id": file_id,
				"detail": detail,
			})),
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

	/// An `input_text` part that takes ownership of `text`; `json!` would copy it.
	fn text_value(text: String) -> Value {
		let mut part = Map::new();
		part.insert("type".to_string(), Value::String("input_text".to_string()));
		part.insert("text".to_string(), Value::String(text));
		Value::Object(part)
	}

	fn insert_breakpoint(part: &mut Value) {
		part
			.as_object_mut()
			.expect("rendered parts are JSON objects")
			.entry("prompt_cache_breakpoint")
			.or_insert_with(|| json!({"mode": "explicit"}));
	}

	fn push_input_message(role: &'static str, content: Vec<Value>, out: &mut Vec<RawInputItem>) {
		if content.is_empty() {
			return;
		}
		let mut item = Map::new();
		item.insert("type".to_string(), Value::String("message".to_string()));
		item.insert("role".to_string(), Value::String(role.to_string()));
		item.insert("content".to_string(), Value::Array(content));
		out.push(RawInputItem::from_value(Value::Object(item)));
	}

	fn push_output_message(content: Vec<Value>, out: &mut Vec<RawInputItem>) {
		if content.is_empty() {
			return;
		}
		let mut item = Map::new();
		item.insert("type".to_string(), Value::String("message".to_string()));
		let id = format!("msg_{:016x}", rand::rng().random::<u64>());
		item.insert("id".to_string(), Value::String(id));
		item.insert("role".to_string(), Value::String("assistant".to_string()));
		item.insert("content".to_string(), Value::Array(content));
		item.insert("status".to_string(), Value::String("completed".to_string()));
		out.push(RawInputItem::from_value(Value::Object(item)));
	}
}

pub mod reply {
	use agent_core::strng;
	use rand::RngExt;
	use serde::Deserialize;

	use super::{ReasoningCarrier, Via, unsupported};
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{
		Citation, Drops, ReadIntoIr, Reply, ReplyPart, Speed, StopReason, ToolArguments, Usage,
		WriteFromIr,
	};
	use crate::types::responses::typed as responses;
	use crate::{AIError, types};

	impl ReadIntoIr<Reply> for responses::Response {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		/// Refuses a failed or unfinished reply.
		fn into_ir(self, dropped: Self::Context<'_>) -> Result<Reply, Self::Error> {
			let mut reader = Reader { dropped };
			let (speed, service_tier) = read_service_tier(self.service_tier.as_ref());
			if self.error.is_some() {
				return unsupported("responses failed body cannot be represented by messages");
			}
			let stop_reason = match self.status {
				responses::Status::Completed => StopReason::Completed,
				responses::Status::Incomplete => match &self.incomplete_details {
					None => StopReason::Length,
					Some(details) => read_incomplete_reason(&details.reason)?,
				},
				responses::Status::Failed => {
					return unsupported("responses failed body cannot be represented by messages");
				},
				responses::Status::InProgress
				| responses::Status::Queued
				| responses::Status::Cancelled => {
					return unsupported("non-final responses body cannot be represented by messages");
				},
			};

			let parts = reader.read_parts(self.output)?;

			Ok(Reply {
				id: self.id,
				model: self.model,
				parts,
				stop_reason,
				usage: self.usage.as_ref().map(Usage::from),
				speed,
				service_tier,
			})
		}
	}

	/// A faster tier is the speed the reply was served with; any other is its capacity tier.
	fn read_service_tier(
		tier: Option<&responses::ServiceTierResponses>,
	) -> (Option<Speed>, Option<String>) {
		let Some(tier) = tier else {
			return (None, None);
		};
		match super::read_speed(tier) {
			Some(speed) => (Some(speed), None),
			None => (
				None,
				types::serialize_str(tier).map(|tier| tier.to_string()),
			),
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
	}

	impl Reader<'_> {
		fn read_parts(
			&mut self,
			output: Vec<responses::OutputItem>,
		) -> Result<Vec<ReplyPart>, AIError> {
			let mut parts = Vec::new();
			for (index, item) in output.into_iter().enumerate() {
				match item {
					responses::OutputItem::Message(message) => {
						if matches!(message.status, responses::OutputStatus::InProgress) {
							return unsupported(
								"in-progress responses message cannot be represented by messages",
							);
						}
						for (part_index, part) in message.content.into_iter().enumerate() {
							match part {
								responses::OutputMessageContent::OutputText(text) => {
									let path = || format!("output[{index}].content[{part_index}]");
									parts.push(ReplyPart::Text {
										citations: self.read_citations(text.annotations, path),
										text: text.text,
									});
								},
								responses::OutputMessageContent::Refusal(refusal) => {
									parts.push(ReplyPart::Refusal(refusal.refusal));
								},
							}
						}
					},
					responses::OutputItem::FunctionCall(call) => {
						if call.namespace.is_some() || call.caller.is_some() {
							return unsupported(
								"responses namespaced/caller function calls cannot be represented by messages",
							);
						}
						if matches!(call.status, Some(responses::OutputStatus::InProgress)) {
							return unsupported(
								"in-progress responses function call cannot be represented by messages",
							);
						}
						parts.push(ReplyPart::ToolCall {
							arguments: ToolArguments(call.arguments),
							id: call.call_id,
							name: call.name,
						});
					},
					// TODO: Carry reasoning summaries and encrypted reasoning, matching the request side.
					responses::OutputItem::Reasoning(_) => {
						self.dropped.unread(|| format!("output[{index}]"));
					},
					_ => return unsupported("responses output item cannot be represented by messages"),
				}
			}
			Ok(parts)
		}

		fn read_citations(
			&mut self,
			annotations: Vec<responses::Annotation>,
			path: impl Fn() -> String,
		) -> Vec<Citation> {
			let mut citations = Vec::new();
			for (index, annotation) in annotations.into_iter().enumerate() {
				match annotation {
					responses::Annotation::UrlCitation(citation) => {
						// async-openai keeps these fields private, so read them back through JSON.
						#[derive(Deserialize)]
						struct Fields {
							url: String,
							title: String,
						}
						let Fields { url, title } = serde_json::to_value(citation)
							.and_then(serde_json::from_value)
							.expect("a URL citation round-trips through JSON");
						citations.push(Citation { url, title });
					},
					_ => self
						.dropped
						.unread(|| format!("{}.annotations[{index}]", path())),
				}
			}
			citations
		}
	}

	/// Providers word incomplete reasons differently, so these match loosely.
	pub fn read_incomplete_reason(reason: &str) -> Result<StopReason, AIError> {
		let reason = reason.to_ascii_lowercase();
		if reason == "content_filter" {
			Ok(StopReason::ContentFilter)
		} else if reason.contains("max") || reason.contains("token") {
			Ok(StopReason::Length)
		} else if reason.contains("context") {
			Ok(StopReason::ContextWindow)
		} else {
			Err(AIError::UnsupportedConversion(strng::format!(
				"responses incomplete reason {reason:?} cannot be represented by messages"
			)))
		}
	}

	#[derive(Debug, Clone, Copy, Default)]
	pub struct ReplyOptions {
		/// The route the reply came back through, when its clients expect what that route sent
		/// before the IR. `None` for routes with no such rules, whichever API they reach.
		// TODO(mk): Move each route to the default output and remove this option.
		pub via: Option<Via>,
	}

	impl WriteFromIr<Reply> for responses::Response {
		type Context<'a> = (ReplyOptions, &'a mut Drops);
		type Error = std::convert::Infallible;

		/// Writes a buffered reply. Items keep the order of the reply's parts, and consecutive text
		/// and refusals share one message item. When the provider stopped early, only the last item
		/// is incomplete, unless `via` names a route that kept its old output.
		fn from_ir(reply: Reply, (options, dropped): Self::Context<'_>) -> Result<Self, Self::Error> {
			let mut writer = Writer {
				dropped,
				via: options.via,
				output: Vec::new(),
				message: Vec::new(),
			};
			let Reply {
				id,
				model,
				parts,
				stop_reason,
				usage,
				speed,
				service_tier,
			} = reply;
			for part in parts {
				writer.part(part);
			}
			writer.end_message();
			let (status, incomplete_details, error) = writer.status(&stop_reason);
			let usage = usage.map(|usage| writer.usage(usage));
			let service_tier = writer.service_tier(speed, service_tier);
			// A Responses id names a response stored by OpenAI, which the old translator would not
			// pass off as its own.
			let id = match writer.via {
				Some(Via::Completions) => item_id("resp"),
				None => id,
			};

			let builder = types::responses::ResponseBuilder::new(id, model);
			let mut response = builder.response(status, usage, error, incomplete_details);
			response.output = writer.output;
			if writer.via.is_none()
				&& matches!(response.status, responses::Status::Incomplete)
				&& let Some(item) = response.output.last_mut()
			{
				mark_incomplete(item);
			}
			response.service_tier = service_tier;
			Ok(response)
		}
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
		via: Option<Via>,
		output: Vec<responses::OutputItem>,
		/// Text and refusals waiting to become one message item.
		message: Vec<responses::OutputMessageContent>,
	}

	impl Writer<'_> {
		fn part(&mut self, part: ReplyPart) {
			match part {
				ReplyPart::Text { text, citations } => {
					// A Responses citation needs the cited span, which the IR does not keep.
					if !citations.is_empty() {
						self.dropped.unsupported("citations");
					}
					self
						.message
						.push(responses::OutputMessageContent::OutputText(
							responses::OutputTextContent {
								annotations: Vec::new(),
								logprobs: None,
								text,
							},
						));
				},
				ReplyPart::Refusal(_) if self.via == Some(Via::Completions) => {
					self.dropped.unsupported("refusal");
				},
				ReplyPart::Refusal(refusal) => self.message.push(responses::OutputMessageContent::Refusal(
					responses::RefusalContent { refusal },
				)),
				// The client sends `encrypted_content` back with the next turn, and the request reader
				// replays it: a Gemini signature as it is, any other in the carrier.
				ReplyPart::Reasoning { text, signature } => {
					let encrypted_content = if signature.is_empty() {
						None
					} else if GeminiThoughtSignature::decode(&signature).is_some() {
						Some(signature)
					} else if self.via == Some(Via::Completions) {
						self.dropped.unsupported("reasoning signature");
						None
					} else {
						Some(
							ReasoningCarrier::Thinking {
								thinking: text.clone(),
								signature,
							}
							.encode(),
						)
					};
					if text.is_empty() && encrypted_content.is_none() {
						return;
					}
					self.reasoning(text, encrypted_content);
				},
				ReplyPart::RedactedReasoning { data } => {
					let encrypted_content = ReasoningCarrier::RedactedThinking { data }.encode();
					self.reasoning(String::new(), Some(encrypted_content));
				},
				ReplyPart::ToolCall {
					id,
					name,
					arguments,
				} => {
					self.end_message();
					let item_id = (self.via == Some(Via::Completions)).then(|| id.clone());
					self.output.push(responses::OutputItem::FunctionCall(
						responses::FunctionToolCall {
							arguments: arguments.into_text(),
							call_id: id,
							name,
							caller: None,
							id: item_id,
							status: Some(responses::OutputStatus::Completed),
							namespace: None,
							r#async: None,
						},
					));
				},
			}
		}

		fn reasoning(&mut self, text: String, encrypted_content: Option<String>) {
			self.end_message();
			self
				.output
				.push(responses::OutputItem::Reasoning(responses::ReasoningItem {
					id: Some(item_id("rs")),
					summary: Vec::new(),
					content: (!text.is_empty()).then(|| {
						vec![responses::ReasoningItemContent::ReasoningText(
							responses::ReasoningTextContent { text },
						)]
					}),
					encrypted_content,
					status: Some(responses::OutputStatus::Completed),
				}));
		}

		fn end_message(&mut self) {
			if self.message.is_empty() {
				return;
			}
			self
				.output
				.push(responses::OutputItem::Message(responses::OutputMessage {
					id: item_id("msg"),
					role: responses::AssistantRole::Assistant,
					phase: None,
					content: std::mem::take(&mut self.message),
					status: responses::OutputStatus::Completed,
				}));
		}

		/// Responses has incomplete reasons for a token limit and for filtered content only.
		fn status(
			&mut self,
			reason: &StopReason,
		) -> (
			responses::Status,
			Option<responses::IncompleteDetails>,
			Option<responses::ResponseError>,
		) {
			let via_completions = self.via == Some(Via::Completions);
			let incomplete_reason = match reason {
				StopReason::Completed => None,
				StopReason::StopSequence(_) => {
					self.dropped.unsupported("stop_sequence");
					None
				},
				StopReason::Length if via_completions => Some("max_tokens"),
				StopReason::ContextWindow if via_completions => Some("model_context_window_exceeded"),
				StopReason::Length | StopReason::ContextWindow => Some("max_output_tokens"),
				StopReason::ContentFilter if via_completions => {
					let error = responses::ResponseError {
						code: responses::ResponseErrorCode::Other("content_filter".to_string()),
						message: "Content filtered".to_string(),
						misalignment: None,
						param: None,
						r#type: None,
					};
					return (responses::Status::Failed, None, Some(error));
				},
				StopReason::ContentFilter => Some("content_filter"),
			};
			match incomplete_reason {
				None => (responses::Status::Completed, None, None),
				Some(reason) => (
					responses::Status::Incomplete,
					Some(responses::IncompleteDetails {
						reason: reason.to_string(),
					}),
					None,
				),
			}
		}

		/// Responses counts cached and reasoning tokens inside the input and output counts, as the
		/// IR does, and has no place for audio counts.
		fn usage(&mut self, usage: Usage) -> responses::ResponseUsage {
			let Usage {
				input_tokens,
				output_tokens,
				cache_read_tokens,
				cache_write_tokens,
				reasoning_tokens,
				input_audio_tokens,
				output_audio_tokens,
			} = usage;
			if input_audio_tokens.is_some() || output_audio_tokens.is_some() {
				self.dropped.unsupported("usage audio tokens");
			}
			responses::ResponseUsage {
				input_tokens: token_count(input_tokens),
				input_tokens_details: responses::InputTokenDetails {
					cached_tokens: token_count(cache_read_tokens.unwrap_or_default()),
					cache_write_tokens: cache_write_tokens
						.map(|tokens| i64::try_from(tokens).unwrap_or(i64::MAX)),
					cache_write_tokens_details: None,
				},
				output_tokens: token_count(output_tokens),
				output_tokens_details: responses::OutputTokenDetails {
					reasoning_tokens: token_count(reasoning_tokens.unwrap_or_default()),
				},
				total_tokens: token_count(input_tokens.saturating_add(output_tokens)),
			}
		}

		fn service_tier(
			&mut self,
			speed: Option<Speed>,
			service_tier: Option<String>,
		) -> Option<responses::ServiceTierResponses> {
			if self.via == Some(Via::Completions) {
				if speed.is_some() || service_tier.is_some() {
					self.dropped.unsupported("service_tier");
				}
				return None;
			}
			if let Some(speed) = speed {
				return Some(speed.into());
			}
			let tier = serde_json::from_value(serde_json::Value::String(service_tier?)).ok();
			if tier.is_none() {
				self.dropped.unsupported("service_tier");
			}
			tier
		}
	}

	fn mark_incomplete(item: &mut responses::OutputItem) {
		let incomplete = responses::OutputStatus::Incomplete;
		match item {
			responses::OutputItem::Message(message) => message.status = incomplete,
			responses::OutputItem::Reasoning(reasoning) => reasoning.status = Some(incomplete),
			responses::OutputItem::FunctionCall(call) => call.status = Some(incomplete),
			_ => unreachable!("the reply writer writes only messages, reasoning and function calls"),
		}
	}

	fn item_id(prefix: &str) -> String {
		format!("{prefix}_{:016x}", rand::rng().random::<u64>())
	}

	/// Responses counts tokens as `u32`; a count past its range saturates.
	fn token_count(tokens: u64) -> u32 {
		u32::try_from(tokens).unwrap_or(u32::MAX)
	}
}

// TODO(mk): Remove this enum. Drop each rule below, or move it into the reader or writer when the
// route really needs it, until no variant is left.
/// A route whose clients expect what it sent before the IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
	/// Chat Completions. Requests: system input becomes developer input, assistant text is joined
	/// and refusals dropped, tool output is joined text, custom calls carry JSON strings, and a tool
	/// choice needs a function tool. Replies: a fresh response id, cut-off replies use the Chat
	/// Completions reasons, filtered ones fail, refusals and signatures other than Gemini's are
	/// dropped, and no service tier is sent.
	Completions,
}

/// Signed or redacted reasoning in a Responses reasoning item's `encrypted_content`: a JSON list of
/// Anthropic thinking blocks. Replay needs only this, as clients may drop `content`. OpenAI's own
/// encrypted reasoning is not JSON, so it never reads as a carrier.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ReasoningCarrier {
	Thinking { thinking: String, signature: String },
	RedactedThinking { data: String },
}

impl ReasoningCarrier {
	pub(crate) fn encode(self) -> String {
		serde_json::to_string(&[self]).expect("serializing strings cannot fail")
	}

	pub(crate) fn decode(carrier: &str) -> Option<Vec<Self>> {
		serde_json::from_str(carrier).ok()
	}
}

fn unsupported<T>(reason: &'static str) -> Result<T, AIError> {
	Err(AIError::UnsupportedConversion(strng::new(reason)))
}

/// The wire name of a unit enum value, or of an object's `type` tag.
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
		}
	}
}

/// Token usage, with cached tokens still counted in `input_tokens`. Responses always sends a
/// cached count, so zero says nothing and reads as unreported.
impl From<&responses::ResponseUsage> for ir::Usage {
	fn from(usage: &responses::ResponseUsage) -> Self {
		let reported = |tokens: u64| (tokens > 0).then_some(tokens);
		Self {
			input_tokens: u64::from(usage.input_tokens),
			output_tokens: u64::from(usage.output_tokens),
			cache_read_tokens: reported(u64::from(usage.input_tokens_details.cached_tokens)),
			cache_write_tokens: usage
				.input_tokens_details
				.cache_write_tokens
				.and_then(|tokens| u64::try_from(tokens).ok())
				.and_then(reported),
			reasoning_tokens: reported(u64::from(usage.output_tokens_details.reasoning_tokens)),
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}

impl From<Speed> for responses::ServiceTierResponses {
	fn from(speed: Speed) -> Self {
		match speed {
			Speed::Fast => Self::Priority,
			Speed::Ultrafast => Self::Ultrafast,
		}
	}
}

fn read_speed(tier: &responses::ServiceTierResponses) -> Option<Speed> {
	match tier {
		responses::ServiceTierResponses::Priority | responses::ServiceTierResponses::Fast => {
			Some(Speed::Fast)
		},
		responses::ServiceTierResponses::Ultrafast => Some(Speed::Ultrafast),
		responses::ServiceTierResponses::Auto
		| responses::ServiceTierResponses::Default
		| responses::ServiceTierResponses::Flex
		| responses::ServiceTierResponses::Scale => None,
	}
}

#[cfg(test)]
mod tests;
