//! Gemini Interactions API: writes stateless requests and reads buffered replies.

use serde::{Deserialize, Serialize};

use crate::conversion::ir;
use crate::types::interactions as wire;

pub mod request {
	use std::collections::HashMap;

	use agent_core::strng;
	use serde_json::{Value, json};

	use super::{Carrier, Signature, Thought};
	use crate::AIError;
	use crate::conversion::completions::parse_data_url;
	use crate::conversion::ir::generate_content::request::extension_media_type;
	use crate::conversion::ir::{
		self, CacheMark, Document, Drops, Effort, File, ImageDetail, Instructions, Item, ItemKind,
		Location, OutputFormat, Part, Reasoning, ReasoningField, ReasoningMode, Role, Source, TextPart,
		Tool, ToolArguments, ToolChoice, ToolResultContent, ToolResultPart, WriteFromIr,
	};
	use crate::types::interactions as wire;

	impl WriteFromIr<ir::Request> for wire::CreateInteraction {
		type Context<'a> = &'a mut Drops;
		type Error = AIError;

		fn from_ir(req: ir::Request, dropped: Self::Context<'_>) -> Result<Self, Self::Error> {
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
				stream,
				reasoning,
				output_format,
				user_id,
				metadata,
				tools,
				tool_choice,
				parallel_tool_calls,
				cache,
			} = req;
			if stream {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"the gemini interactions api route does not support streaming yet"
				)));
			}
			let model =
				model.ok_or_else(|| AIError::MissingField(strng::literal!("model not specified")))?;
			let mut writer = Writer { dropped };
			// The Interactions API documents no sampling controls.
			for (field, present) in [
				("temperature", temperature.is_some()),
				("top_p", top_p.is_some()),
				("top_k", top_k.is_some()),
				("parallel_tool_calls", parallel_tool_calls.is_some()),
				("cache_control", cache.is_some()),
				("service_tier", speed.is_some() || service_tier.is_some()),
				("user", user_id.is_some()),
			] {
				if present {
					writer.dropped.unsupported(field);
				}
			}
			for key in metadata.keys() {
				writer.dropped.unsupported(|| format!("metadata.{key}"));
			}

			let (system, input) = writer.input(instructions, history)?;
			let tools = writer.tools(tools, tool_choice.as_ref())?;
			let (thinking_level, thinking_summaries) = writer.thinking(reasoning);
			let generation_config = wire::GenerationConfig {
				max_output_tokens: max_output_tokens.map(|tokens| tokens as u64),
				stop_sequences,
				tool_choice: tool_choice.map(tool_choice_value),
				thinking_level,
				thinking_summaries,
			};
			let response_format = output_format.map(|format| match format {
				OutputFormat::JsonObject => wire::ResponseFormat::Text {
					mime_type: "application/json".to_string(),
					schema: None,
				},
				OutputFormat::JsonSchema { schema, .. } => wire::ResponseFormat::Text {
					mime_type: "application/json".to_string(),
					schema: Some(schema),
				},
			});

			Ok(Self {
				model,
				input,
				system_instruction: (!system.is_empty()).then(|| system.join("\n")),
				tools,
				generation_config: (generation_config != wire::GenerationConfig::default())
					.then_some(generation_config),
				response_format,
				store: Some(false),
			})
		}
	}

	struct Writer<'a> {
		dropped: &'a mut Drops,
	}

	impl Writer<'_> {
		/// Interactions has one `system_instruction` field.
		fn input(
			&mut self,
			instructions: Option<Instructions>,
			history: Vec<Item>,
		) -> Result<(Vec<String>, Vec<wire::Step>), AIError> {
			let mut system = Vec::new();
			if let Some(instructions) = instructions {
				let text = match instructions {
					Instructions::Text(text) => text,
					Instructions::Parts(parts) => parts
						.into_iter()
						.enumerate()
						.map(|(index, part)| self.text(part, || format!("system[{index}]")))
						.collect(),
				};
				system.push(text);
			}
			let mut steps = Vec::new();
			// The function name of each call, by ID, for the results that answer it.
			let mut names = HashMap::new();
			// Signatures that came on a call, by call ID, put back once every call is read.
			let mut call_signatures = HashMap::new();
			for Item { location, kind } in history {
				let path = || location.to_string();
				let step = match kind {
					ItemKind::Message { role, parts, .. } => match role {
						Role::System | Role::Developer => {
							system.push(self.system_message(parts));
							continue;
						},
						Role::User => {
							let content = parts
								.into_iter()
								.filter(|(_, part)| !matches!(part, Part::Unread { .. }))
								.map(|(location, part)| self.user_content(location, part))
								.collect::<Result<Vec<_>, _>>()?;
							wire::KnownStep::UserInput { content }
						},
						Role::Assistant => wire::KnownStep::ModelOutput {
							content: self.assistant_content(parts),
						},
					},
					ItemKind::Reasoning { text, signature } => {
						let thoughts = match Carrier::decode(&signature) {
							Some(Carrier::One(signature)) => vec![Thought {
								signature,
								summary: text,
							}],
							Some(Carrier::Thoughts { thoughts }) => thoughts,
							// A signature from another API, or reasoning with none, cannot be replayed.
							None => {
								self.dropped.unsupported(path);
								continue;
							},
						};
						for Thought { signature, summary } in thoughts {
							match signature {
								Signature {
									call_id: Some(call_id),
									signature,
								} => {
									call_signatures.insert(call_id, (location, signature));
								},
								Signature {
									call_id: None,
									signature,
								} => steps.push(wire::Step::Known(wire::KnownStep::Thought {
									signature: Some(signature),
									summary: if summary.is_empty() {
										Vec::new()
									} else {
										vec![text_content(summary)]
									},
								})),
							}
						}
						continue;
					},
					ItemKind::RedactedReasoning { .. } => {
						self.dropped.unsupported(path);
						continue;
					},
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						custom: _,
						cache,
					} => {
						self.drop_cache(cache.as_ref(), path);
						let arguments = ToolArguments(arguments).to_object().unwrap_or_else(|| {
							self.dropped.unsupported(|| format!("{location}.arguments"));
							json!({})
						});
						names.insert(id.clone(), name.clone());
						wire::KnownStep::FunctionCall {
							id,
							name,
							arguments,
							signature: None,
						}
					},
					ItemKind::ToolResult {
						call_id,
						content,
						is_error,
						cache,
					} => {
						self.drop_cache(cache.as_ref(), path);
						wire::KnownStep::FunctionResult {
							name: names.get(&call_id).cloned(),
							call_id,
							result: self.tool_result(content, location)?,
							is_error,
						}
					},
				};
				steps.push(wire::Step::Known(step));
			}
			for step in &mut steps {
				if let wire::Step::Known(wire::KnownStep::FunctionCall { id, signature, .. }) = step
					&& let Some((_, carried)) = call_signatures.remove(id)
				{
					*signature = Some(carried);
				}
			}
			let mut unmatched = call_signatures.into_values().collect::<Vec<_>>();
			unmatched.sort_unstable_by_key(|(location, _)| (location.index, location.part));
			for (location, _) in unmatched {
				self.dropped.unsupported(|| location.to_string());
			}
			system.retain(|text| !text.is_empty());
			Ok((system, steps))
		}

		fn system_message(&mut self, parts: Vec<(Location, Part)>) -> String {
			let mut text = String::new();
			for (location, part) in parts {
				match part {
					Part::Text(part) => text.push_str(&self.text(part, || location.to_string())),
					Part::Image { .. } | Part::Document(_) | Part::File(_) => {
						self.dropped.unsupported(|| location.to_string());
					},
					Part::Unread { .. } => {},
				}
			}
			text
		}

		fn assistant_content(&mut self, parts: Vec<(Location, Part)>) -> Vec<wire::Content> {
			let mut content = Vec::new();
			for (location, part) in parts {
				match part {
					Part::Text(part) => {
						let text = self.text(part, || location.to_string());
						if !text.is_empty() {
							content.push(text_content(text));
						}
					},
					Part::Image { .. } | Part::Document(_) | Part::File(_) => {
						self.dropped.unsupported(|| location.to_string());
					},
					Part::Unread { .. } => {},
				}
			}
			content
		}

		fn user_content(&mut self, location: Location, part: Part) -> Result<wire::Content, AIError> {
			let path = || location.to_string();
			let content = match part {
				Part::Text(part) => return Ok(text_content(self.text(part, path))),
				Part::Image {
					source,
					detail,
					cache,
				} => {
					self.drop_cache(cache.as_ref(), path);
					wire::KnownContent::Image(wire::Media {
						resolution: detail.and_then(resolution).map(str::to_string),
						..media(source)?
					})
				},
				Part::Document(document) => return self.document(document, location),
				Part::File(file) => {
					self.drop_cache(file.cache.as_ref(), path);
					self::file(file)?
				},
				Part::Unread { .. } => unreachable!("unread parts are skipped before writing"),
			};
			Ok(wire::Content::Known(content))
		}

		fn document(
			&mut self,
			document: Document,
			location: impl std::fmt::Display,
		) -> Result<wire::Content, AIError> {
			let Document {
				source,
				title,
				context,
				citations,
				cache,
			} = document;
			for (field, present) in [
				("title", title.is_some()),
				("context", context.is_some()),
				("citations", citations.is_some()),
			] {
				if present {
					self.dropped.unsupported(|| format!("{location}.{field}"));
				}
			}
			self.drop_cache(cache.as_ref(), || location.to_string());
			Ok(match source {
				Source::Text(text) => text_content(text),
				source => wire::Content::Known(wire::KnownContent::Document(media(source)?)),
			})
		}

		fn tool_result(
			&mut self,
			content: ToolResultContent,
			location: Location,
		) -> Result<Vec<wire::Content>, AIError> {
			let parts = match content {
				ToolResultContent::Text(text) => return Ok(vec![text_content(text)]),
				ToolResultContent::Parts(parts) => parts,
			};
			let mut out = Vec::with_capacity(parts.len());
			for (index, part) in parts.into_iter().enumerate() {
				let path = || format!("{location}.content[{index}]");
				match part {
					ToolResultPart::Text(part) => out.push(text_content(self.text(part, path))),
					ToolResultPart::ToolReference { tool_name, cache } => {
						self.drop_cache(cache.as_ref(), path);
						out.push(text_content(tool_name));
					},
					ToolResultPart::Image { source, cache } => {
						self.drop_cache(cache.as_ref(), path);
						out.push(wire::Content::Known(wire::KnownContent::Image(media(
							source,
						)?)));
					},
					ToolResultPart::Document(document) => out.push(self.document(document, path())?),
					ToolResultPart::Unread { .. } => {},
				}
			}
			Ok(out)
		}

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
						if strict.is_some() {
							self
								.dropped
								.unsupported(|| format!("tools[{index}].strict"));
						}
						self.drop_cache(cache.as_ref(), || format!("tools[{index}]"));
						out.push(wire::Tool::Function {
							name,
							description,
							parameters: parameters.filter(|parameters| !parameters.is_null()),
						});
					},
					Tool::Custom { name, .. } | Tool::Server { name, .. } => {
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
					"tool_choice requires a tool that gemini interactions cannot send"
				)));
			}
			Ok(out)
		}

		/// The thinking level and whether to return thought summaries. Without a level the model
		/// thinks as it sees fit, so turning thinking off cannot be sent.
		fn thinking(&mut self, reasoning: Reasoning) -> (Option<String>, Option<String>) {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			let effort = match mode {
				None
				| Some(ReasoningField {
					value: ReasoningMode::Adaptive | ReasoningMode::Effort,
					..
				}) => effort,
				// Interactions cannot limit thinking to between tool calls, so that mode turns it off.
				Some(ReasoningField {
					value: ReasoningMode::Off | ReasoningMode::BetweenTools,
					path,
				}) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(effort.path);
					}
					Some(ReasoningField::new(Effort::None, path))
				},
				Some(ReasoningField {
					value: ReasoningMode::Budget {
						tokens,
						fallback_effort,
					},
					..
				}) => match effort {
					Some(effort) => {
						self.dropped.unsupported(tokens.path);
						Some(effort)
					},
					None => Some(ReasoningField::new(fallback_effort, tokens.path)),
				},
			};
			let level = effort.and_then(|effort| {
				let level = thinking_level(effort.value);
				if level.is_none() {
					self.dropped.unsupported(effort.path);
				}
				level
			});
			let summaries = match display {
				Some(display) if display.value == "omitted" => Some("none"),
				Some(_) => Some("auto"),
				None => level.map(|_| "auto"),
			};
			(level.map(str::to_string), summaries.map(str::to_string))
		}

		/// Interactions has no citations or cache marks on text.
		fn text(&mut self, part: TextPart, path: impl Fn() -> String) -> String {
			let TextPart {
				text,
				citations,
				cache,
			} = part;
			if citations.is_some() {
				self.dropped.unsupported(|| format!("{}.citations", path()));
			}
			self.drop_cache(cache.as_ref(), path);
			text
		}

		fn drop_cache(&mut self, cache: Option<&CacheMark>, path: impl FnOnce() -> String) {
			if cache.is_some() {
				self
					.dropped
					.unsupported(|| format!("{}.cache_control", path()));
			}
		}
	}

	const fn thinking_level(effort: Effort) -> Option<&'static str> {
		Some(match effort {
			Effort::None => return None,
			Effort::Minimal => "minimal",
			Effort::Low => "low",
			Effort::Medium => "medium",
			Effort::High => "high",
			Effort::Xhigh | Effort::Max => "xhigh",
		})
	}

	const fn resolution(detail: ImageDetail) -> Option<&'static str> {
		match detail {
			ImageDetail::Auto => None,
			ImageDetail::Low => Some("low"),
			ImageDetail::High => Some("high"),
			ImageDetail::Original => Some("ultra_high"),
		}
	}

	fn tool_choice_value(choice: ToolChoice) -> Value {
		match choice {
			ToolChoice::Auto => json!("auto"),
			ToolChoice::Required => json!("any"),
			ToolChoice::None => json!("none"),
			ToolChoice::Tool(name) => json!({ "allowed_tools": { "mode": "any", "tools": [name] } }),
			ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		}
	}

	fn media(source: Source) -> Result<wire::Media, AIError> {
		match source {
			Source::Base64 { media_type, data } => Ok(wire::Media {
				data: Some(data),
				mime_type: Some(media_type),
				..Default::default()
			}),
			Source::Url(url) => Ok(match parse_data_url(&url) {
				Some((media_type, data)) => wire::Media {
					data: Some(data.to_string()),
					mime_type: (!media_type.is_empty()).then(|| media_type.to_string()),
					..Default::default()
				},
				None => wire::Media {
					mime_type: media_type_from_extension(&url).map(str::to_string),
					uri: Some(url),
					..Default::default()
				},
			}),
			Source::File(_) | Source::Text(_) | Source::Other(_) => Err(AIError::UnsupportedConversion(
				strng::literal!("media source cannot be represented by gemini interactions"),
			)),
			Source::Incomplete(reason) => Err(AIError::UnsupportedConversion(strng::new(reason))),
		}
	}

	fn file(file: File) -> Result<wire::KnownContent, AIError> {
		let File {
			data,
			id,
			url,
			filename,
			cache: _,
		} = file;
		let named_type = filename.as_deref().and_then(media_type_from_extension);
		let media = match (data, url) {
			(Some(data), _) => match parse_data_url(&data) {
				Some((media_type, payload)) => wire::Media {
					mime_type: Some(media_type)
						.filter(|media_type| !media_type.is_empty())
						.or(named_type)
						.map(str::to_string),
					data: Some(payload.to_string()),
					..Default::default()
				},
				None => wire::Media {
					mime_type: named_type.map(str::to_string),
					data: Some(data),
					..Default::default()
				},
			},
			(None, Some(url)) => wire::Media {
				mime_type: named_type
					.or_else(|| media_type_from_extension(&url))
					.map(str::to_string),
				uri: Some(url),
				..Default::default()
			},
			(None, None) if id.is_some() => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"gemini interactions cannot resolve an OpenAI file_id; send the file inline as a data: URL"
				)));
			},
			(None, None) => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"file content part carries no payload"
				)));
			},
		};
		let Some(media_type) = media.mime_type.as_deref() else {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"file has no media type; send a data: URL or a filename with a known extension"
			)));
		};
		Ok(match media_type.split('/').next() {
			Some("image") => wire::KnownContent::Image(media),
			Some("audio") => wire::KnownContent::Audio(media),
			Some("video") => wire::KnownContent::Video(media),
			_ => wire::KnownContent::Document(media),
		})
	}

	fn media_type_from_extension(uri: &str) -> Option<&'static str> {
		let path = uri.split(['?', '#']).next().unwrap_or(uri);
		let (_, extension) = path.rsplit('/').next()?.rsplit_once('.')?;
		extension_media_type(extension)
	}

	fn text_content(text: String) -> wire::Content {
		wire::Content::Known(wire::KnownContent::Text {
			text,
			annotations: Vec::new(),
		})
	}
}

pub mod reply {
	use super::{Carrier, Signature, Thought};
	use crate::conversion::ir::{
		Citation, Drops, ReadIntoIr, Reply, ReplyPart, StopReason, ToolArguments, Usage,
	};
	use crate::types::interactions as wire;

	impl ReadIntoIr<Reply> for wire::Interaction {
		type Context<'a> = &'a mut Drops;
		type Error = std::convert::Infallible;

		fn into_ir(self, dropped: Self::Context<'_>) -> Result<Reply, Self::Error> {
			let Self {
				id,
				model,
				status,
				steps,
				usage,
				service_tier,
				errors,
			} = self;
			let mut parts = Vec::with_capacity(steps.len());
			for (index, step) in steps.into_iter().enumerate() {
				let path = || format!("steps[{index}]");
				match step {
					wire::Step::Known(wire::KnownStep::ModelOutput { content }) => {
						for (part, content) in content.into_iter().enumerate() {
							let path = || format!("steps[{index}].content[{part}]");
							match content {
								wire::Content::Known(wire::KnownContent::Text { text, annotations }) => {
									let citations = read_citations(annotations, dropped, path);
									parts.push(ReplyPart::Text { text, citations });
								},
								_ => dropped.unread(path),
							}
						}
					},
					wire::Step::Known(wire::KnownStep::Thought { signature, summary }) => {
						let mut text = String::new();
						for (part, content) in summary.into_iter().enumerate() {
							match content {
								wire::Content::Known(wire::KnownContent::Text { text: summary, .. }) => {
									text.push_str(&summary);
								},
								_ => dropped.unread(|| format!("steps[{index}].summary[{part}]")),
							}
						}
						let signature = signature
							.filter(|signature| !signature.is_empty())
							.map(|signature| {
								Carrier::One(Signature {
									call_id: None,
									signature,
								})
								.encode()
							})
							.unwrap_or_default();
						if !text.is_empty() || !signature.is_empty() {
							parts.push(ReplyPart::Reasoning { text, signature });
						}
					},
					wire::Step::Known(wire::KnownStep::FunctionCall {
						id,
						name,
						arguments,
						signature,
					}) => {
						// The client replays the signature as reasoning just before the call.
						if let Some(signature) = signature.filter(|signature| !signature.is_empty()) {
							parts.push(ReplyPart::Reasoning {
								text: String::new(),
								signature: Carrier::One(Signature {
									call_id: Some(id.clone()),
									signature,
								})
								.encode(),
							});
						}
						parts.push(ReplyPart::ToolCall {
							id,
							name,
							arguments: ToolArguments(arguments.to_string()),
						});
					},
					// Built-in tool steps and anything newer.
					wire::Step::Known(
						wire::KnownStep::UserInput { .. } | wire::KnownStep::FunctionResult { .. },
					)
					| wire::Step::Unknown(_) => dropped.unread(path),
				}
			}

			if !errors.is_empty() {
				dropped.unread("errors");
			}
			let stop_reason = match status.as_deref() {
				_ if filtered(&errors) => StopReason::ContentFilter,
				Some("incomplete" | "requires_continuation") => StopReason::Length,
				// `completed`, `requires_action` for client tool calls, and anything else.
				_ => StopReason::Completed,
			};

			Ok(Reply {
				id,
				model: model.unwrap_or_default(),
				parts,
				stop_reason,
				usage: usage.as_ref().map(Usage::from),
				speed: None,
				service_tier: service_tier.as_deref().and_then(service_tier_name),
			})
		}
	}

	/// Why a failed or cancelled interaction has no reply to give. One stopped by a filter still
	/// has one.
	pub fn failure(interaction: &wire::Interaction) -> Option<String> {
		let status = interaction.status.as_deref()?;
		if !matches!(status, "failed" | "cancelled") || filtered(&interaction.errors) {
			return None;
		}
		let errors: Vec<_> = interaction
			.errors
			.iter()
			.map(|error| {
				format!(
					"{}: {}",
					error.code.as_deref().unwrap_or("unknown"),
					error.message.as_deref().unwrap_or_default()
				)
			})
			.collect();
		Some(if errors.is_empty() {
			format!("gemini interaction {status}")
		} else {
			format!("gemini interaction {status}: {}", errors.join("; "))
		})
	}

	/// Error codes are documented as URIs, so the last segment names the error.
	fn filtered(errors: &[wire::InteractionError]) -> bool {
		errors.iter().any(|error| {
			let code = error.code.as_deref().unwrap_or_default();
			let name = code.rsplit(['/', '#', ':']).next().unwrap_or(code);
			matches!(
				name.to_ascii_lowercase().as_str(),
				"safety" | "recitation" | "blocklist" | "prohibited_content" | "spii"
			)
		})
	}

	/// Chat Completions keeps one reasoning signature per reply, so every signed thought and call
	/// moves into one carrier, in order, where the first reasoning part was.
	pub fn join_reasoning(parts: Vec<ReplyPart>) -> Vec<ReplyPart> {
		let mut joined = Vec::with_capacity(parts.len());
		let mut slot = None;
		let mut text = String::new();
		let mut thoughts = Vec::new();
		for part in parts {
			let ReplyPart::Reasoning {
				text: summary,
				signature,
			} = part
			else {
				joined.push(part);
				continue;
			};
			slot.get_or_insert(joined.len());
			text.push_str(&summary);
			// A thought with no signature has nothing to replay.
			if let Some(carrier) = Carrier::decode(&signature) {
				let Carrier::One(signature) = carrier else {
					unreachable!("the reader carries one signature per reasoning part");
				};
				thoughts.push(Thought { signature, summary });
			}
		}
		if let Some(slot) = slot {
			let signature = if thoughts.is_empty() {
				String::new()
			} else {
				Carrier::Thoughts { thoughts }.encode()
			};
			joined.insert(slot, ReplyPart::Reasoning { text, signature });
		}
		joined
	}

	fn read_citations(
		annotations: Vec<wire::Annotation>,
		dropped: &mut Drops,
		path: impl Fn() -> String,
	) -> Vec<Citation> {
		let mut citations = Vec::new();
		for (index, annotation) in annotations.into_iter().enumerate() {
			match annotation {
				wire::Annotation::Known(wire::KnownAnnotation::UrlCitation { url, title }) => {
					citations.push(Citation {
						url,
						title: title.unwrap_or_default(),
					});
				},
				wire::Annotation::Other(_) => {
					dropped.unread(|| format!("{}.annotations[{index}]", path()));
				},
			}
		}
		citations
	}

	/// Gemini service tiers as OpenAI service tiers.
	fn service_tier_name(tier: &str) -> Option<String> {
		let tier = match tier {
			"standard" => "default",
			"flex" => "flex",
			"priority" => "priority",
			_ => return None,
		};
		Some(tier.to_string())
	}
}

/// Thought tokens are counted apart from the output; the IR counts them within it.
impl From<&wire::Usage> for ir::Usage {
	fn from(usage: &wire::Usage) -> Self {
		let thoughts = usage.total_thought_tokens.unwrap_or(0);
		Self {
			input_tokens: usage.total_input_tokens.unwrap_or(0),
			output_tokens: usage.total_output_tokens.unwrap_or(0) + thoughts,
			reasoning_tokens: usage.total_thought_tokens,
			cache_read_tokens: usage.total_cached_tokens,
			cache_write_tokens: None,
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}

/// Thought signatures carried in a client's opaque reasoning field, so they are only sent back to
/// the Interactions API.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Carrier {
	/// Every thought of a reply, in order, for a client that keeps one reasoning signature.
	Thoughts { thoughts: Vec<Thought> },
	/// One thought, whose summary is the reasoning text beside it, or the signature of one call.
	One(Signature),
}

/// A signature with a call ID came on that function call rather than a thought step.
#[derive(Serialize, Deserialize)]
struct Signature {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	call_id: Option<String>,
	signature: String,
}

#[derive(Serialize, Deserialize)]
struct Thought {
	#[serde(flatten)]
	signature: Signature,
	#[serde(default, skip_serializing_if = "String::is_empty")]
	summary: String,
}

const SIGNATURE_PREFIX: &str = "agentgateway.gemini.interactions-signature.v1:";

impl Carrier {
	fn encode(&self) -> String {
		let json = serde_json::to_string(self).expect("serializing strings cannot fail");
		format!("{SIGNATURE_PREFIX}{json}")
	}

	fn decode(carrier: &str) -> Option<Self> {
		serde_json::from_str(carrier.strip_prefix(SIGNATURE_PREFIX)?).ok()
	}
}

#[cfg(test)]
mod tests;
