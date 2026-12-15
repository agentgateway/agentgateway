//! Google Gemini `generateContent`: writes requests and reads buffered replies.

use crate::conversion::ir;
use crate::types::generate_content::typed as generate_content;

pub mod schema;

pub mod request {
	use std::collections::HashMap;

	use agent_core::strng;
	use serde_json::{Map, Value, json};

	use crate::AIError;
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::completions::parse_data_url;
	use crate::conversion::ir::{
		self, CacheMark, Document, Drops, Effort, File, Instructions, Item, ItemKind, Location,
		OutputFormat, Part, Reasoning, ReasoningField, ReasoningMode, Side, Source, TextPart, Tool,
		ToolChoice, ToolResultContent, ToolResultPart, Turn, WriteFromIr, turns,
	};
	use crate::types::generate_content::typed as generate_content;

	/// Gemini settings with no place in the IR, which a route takes from the client's request.
	#[derive(Debug, Default)]
	pub struct Extras {
		pub frequency_penalty: Option<f32>,
		pub presence_penalty: Option<f32>,
		pub seed: Option<i64>,
		pub candidate_count: Option<u32>,
		/// Sent as is, in place of the config the reasoning controls would give.
		pub thinking_config: Option<generate_content::ThinkingConfig>,
		/// A cached prompt prefix. Gemini refuses a system instruction, tools or a tool config
		/// beside it, since the cache holds them.
		pub cached_content: Option<String>,
		pub safety_settings: Vec<generate_content::SafetySetting>,
		pub labels: Option<Map<String, Value>>,
		/// Media types the client named beside an image or file, by message and part index.
		pub media_types: HashMap<(usize, usize), String>,
		/// The function name a client sent beside a tool result, by message index, for a result
		/// that answers no call in the history.
		pub result_names: HashMap<usize, String>,
	}

	impl WriteFromIr<ir::Request> for generate_content::GenerateContentRequest {
		type Context<'a> = (Extras, &'a mut Drops);
		type Error = AIError;

		fn from_ir(
			req: ir::Request,
			(extras, dropped): Self::Context<'_>,
		) -> Result<Self, Self::Error> {
			let ir::Request {
				model,
				max_output_tokens,
				instructions,
				history,
				temperature,
				top_p,
				top_k,
				stop_sequences,
				// The URL, not the body, asks for a stream.
				stream: _,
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
			let Extras {
				frequency_penalty,
				presence_penalty,
				seed,
				candidate_count,
				thinking_config,
				cached_content,
				safety_settings,
				labels,
				media_types,
				result_names,
			} = extras;
			let mut writer = Writer {
				media_types,
				result_names,
				dropped,
			};
			let model =
				model.ok_or_else(|| AIError::MissingField(strng::literal!("model not specified")))?;

			let (system, contents) = writer.contents(instructions, history)?;
			let declarations = writer.tools(tools, tool_choice.as_ref())?;
			let thinking_config = match thinking_config {
				Some(config) => {
					writer.record_reasoning(reasoning);
					Some(config)
				},
				None => writer.thinking_config(&model, reasoning),
			};

			if parallel_tool_calls.is_some() {
				writer.dropped.unsupported("parallel_tool_calls");
			}
			if cache.is_some() {
				writer.dropped.unsupported("cache_control");
			}
			if speed.is_some() || service_tier.is_some() {
				writer.dropped.unsupported("service_tier");
			}
			if user_id.is_some() {
				writer.dropped.unsupported("user");
			}
			for key in metadata.keys() {
				writer.dropped.unsupported(|| format!("metadata.{key}"));
			}

			let (response_mime_type, response_json_schema) = match output_format {
				None => (None, None),
				Some(OutputFormat::JsonObject) => (Some("application/json".to_string()), None),
				// `responseJsonSchema` takes raw JSON Schema ($defs, $ref, anyOf,
				// additionalProperties) on both the Gemini API and Vertex AI, so it is not normalized.
				Some(OutputFormat::JsonSchema { schema, .. }) => {
					(Some("application/json".to_string()), Some(schema))
				},
			};
			let generation_config = generate_content::GenerationConfig {
				temperature,
				top_p,
				top_k: top_k.map(|top_k| u32::try_from(top_k).unwrap_or(u32::MAX)),
				frequency_penalty,
				presence_penalty,
				max_output_tokens: max_output_tokens
					.map(|tokens| {
						u32::try_from(tokens).map_err(|_| {
							AIError::UnsupportedConversion(strng::literal!(
								"max output tokens exceed gemini maxOutputTokens range"
							))
						})
					})
					.transpose()?,
				stop_sequences,
				candidate_count,
				seed,
				response_mime_type,
				response_schema: None,
				response_json_schema,
				thinking_config,
				rest: Value::default(),
			};

			let system_instruction = (!system.is_empty()).then(|| generate_content::Content {
				role: None,
				parts: vec![text_part(system.join("\n"))],
				rest: Value::default(),
			});
			let tools = if declarations.is_empty() {
				Vec::new()
			} else {
				vec![generate_content::Tool {
					function_declarations: declarations,
					rest: Value::default(),
				}]
			};
			let tool_config = tool_choice.map(generate_content::ToolConfig::from);
			let (system_instruction, tools, tool_config) = if cached_content.is_some() {
				let mut conflicting = Vec::new();
				for (field, present) in [
					("system", system_instruction.is_some()),
					("tools", !tools.is_empty()),
					("tool_choice", tool_config.is_some()),
				] {
					if present {
						conflicting.push(field);
						writer.dropped.unsupported(field);
					}
				}
				if !conflicting.is_empty() {
					tracing::warn!(
						dropped = ?conflicting,
						"cachedContent is set; dropped cache-incompatible fields"
					);
				}
				(None, Vec::new(), None)
			} else {
				(system_instruction, tools, tool_config)
			};

			Ok(Self {
				contents,
				system_instruction,
				tools,
				tool_config,
				generation_config: (generation_config != generate_content::GenerationConfig::default())
					.then_some(generation_config),
				safety_settings,
				cached_content,
				labels,
				rest: Value::default(),
			})
		}
	}

	struct Writer<'a> {
		media_types: HashMap<(usize, usize), String>,
		result_names: HashMap<usize, String>,
		dropped: &'a mut Drops,
	}

	impl Writer<'_> {
		/// Gemini takes one system instruction, so every system and developer turn joins it, each
		/// on its own line.
		fn contents(
			&mut self,
			instructions: Option<Instructions>,
			history: Vec<Item>,
		) -> Result<(Vec<String>, Vec<generate_content::Content>), AIError> {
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
			let mut contents = Contents::default();
			// The name and turn position of each call, by ID, for the results that answer it.
			let mut calls = HashMap::new();
			for Turn { side, items } in turns(history) {
				match side {
					Side::User => self.user_turn(items, &calls, &mut contents)?,
					Side::Assistant => self.assistant_turn(items, &mut calls, &mut contents),
					Side::System => {
						for item in items {
							system.push(self.system_message(item));
						}
					},
				}
			}
			system.retain(|text| !text.is_empty());
			let mut contents = contents.0;
			// Vertex refuses a request without contents.
			if contents.is_empty() {
				contents.push(generate_content::Content {
					role: Some("user".to_string()),
					parts: vec![text_part(" ".to_string())],
					rest: Value::default(),
				});
			}
			Ok((system, contents))
		}

		fn system_message(&mut self, item: Item) -> String {
			let ItemKind::Message { parts, .. } = item.kind else {
				unreachable!("only messages are on the system side");
			};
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

		/// Function calls carry no ID on Vertex, so results are matched to calls by position: each
		/// run of results goes in the order of the calls it answers.
		fn user_turn(
			&mut self,
			turn: Vec<Item>,
			calls: &HashMap<String, (String, usize)>,
			contents: &mut Contents,
		) -> Result<(), AIError> {
			let mut responses = Vec::new();
			let flush = |responses: &mut Vec<(usize, generate_content::Part)>,
			             contents: &mut Contents| {
				responses.sort_by_key(|(position, _)| *position);
				contents.push("user", responses.drain(..).map(|(_, part)| part).collect());
			};
			for Item { location, kind } in turn {
				match kind {
					ItemKind::Message { parts: message, .. } => {
						flush(&mut responses, contents);
						let parts = message
							.into_iter()
							.filter(|(_, part)| !matches!(part, Part::Unread { .. }))
							.map(|(location, part)| self.user_part(location, part))
							.collect::<Result<_, _>>()?;
						contents.push("user", parts);
					},
					ItemKind::ToolResult {
						call_id,
						content,
						is_error,
						cache,
					} => {
						self.drop_cache(cache.as_ref(), || location.to_string());
						let (name, position) = match calls.get(&call_id) {
							Some(call) => call.clone(),
							None => (
								self
									.result_names
									.remove(&location.index)
									.unwrap_or_default(),
								usize::MAX,
							),
						};
						let content = self.tool_result(content, location);
						// Gemini reads an `error` key as a failed call and anything else as its output.
						let response = if is_error == Some(true) {
							json!({ "error": content })
						} else {
							json!({ "content": content })
						};
						responses.push((
							position,
							generate_content::Part::FunctionResponse(generate_content::FunctionResponsePart {
								function_response: generate_content::FunctionResponse {
									name,
									id: None,
									response,
									rest: Value::default(),
								},
								rest: Value::default(),
							}),
						));
					},
					ItemKind::Reasoning { .. }
					| ItemKind::RedactedReasoning { .. }
					| ItemKind::ToolCall { .. } => unreachable!("assistant items are not in a user turn"),
				}
			}
			flush(&mut responses, contents);
			Ok(())
		}

		/// The text of a tool result. Gemini 2.5 refuses media in a function response.
		fn tool_result(&mut self, content: ToolResultContent, location: Location) -> String {
			let parts = match content {
				ToolResultContent::Text(text) => return text,
				ToolResultContent::Parts(parts) => parts,
			};
			let mut text = String::new();
			for (index, part) in parts.into_iter().enumerate() {
				let path = || format!("{location}.content[{index}]");
				match part {
					ToolResultPart::Text(part) => text.push_str(&self.text(part, path)),
					ToolResultPart::ToolReference { tool_name, cache } => {
						self.drop_cache(cache.as_ref(), path);
						text.push_str(&tool_name);
					},
					ToolResultPart::Image { .. } | ToolResultPart::Document(_) => {
						self.dropped.unsupported(path);
					},
					ToolResultPart::Unread { .. } => {},
				}
			}
			text
		}

		fn user_part(
			&mut self,
			location: Location,
			part: Part,
		) -> Result<generate_content::Part, AIError> {
			let path = || location.to_string();
			let mut named_type = || {
				let part = location.part?;
				self.media_types.remove(&(location.index, part))
			};
			Ok(match part {
				Part::Text(part) => text_part(self.text(part, path)),
				Part::Image {
					source,
					detail,
					cache,
				} => {
					let named_type = named_type();
					self.drop_cache(cache.as_ref(), path);
					image(source, named_type, media_resolution(detail))?
				},
				Part::Document(Document {
					source,
					title,
					context,
					citations,
					cache,
				}) => {
					for (field, present) in [
						("title", title.is_some()),
						("context", context.is_some()),
						("citations", citations.is_some()),
					] {
						if present {
							self.dropped.unsupported(|| format!("{location}.{field}"));
						}
					}
					self.drop_cache(cache.as_ref(), path);
					document(source)?
				},
				Part::File(file) => {
					let named_type = named_type();
					self.drop_cache(file.cache.as_ref(), path);
					self::file(file, named_type)?
				},
				Part::Unread { .. } => unreachable!("unread parts are skipped before writing"),
			})
		}

		/// Reasoning text has no place in Gemini history; a Gemini thought signature goes back on
		/// the call it came with.
		fn assistant_turn(
			&mut self,
			turn: Vec<Item>,
			calls: &mut HashMap<String, (String, usize)>,
			contents: &mut Contents,
		) {
			let mut signatures = HashMap::new();
			let mut parts = Vec::new();
			// The ID of each call part, by its index in `parts`.
			let mut call_ids = Vec::new();
			let mut position = 0;
			for Item { location, kind } in turn {
				let path = || location.to_string();
				match kind {
					ItemKind::Message { parts: message, .. } => {
						for (location, part) in message {
							let path = || location.to_string();
							match part {
								Part::Text(part) => {
									let text = self.text(part, path);
									if !text.is_empty() {
										parts.push(text_part(text));
									}
								},
								Part::Image { .. } | Part::Document(_) | Part::File(_) => {
									self.dropped.unsupported(path);
								},
								Part::Unread { .. } => {},
							}
						}
					},
					ItemKind::Reasoning { signature, .. } => {
						match GeminiThoughtSignature::decode(&signature) {
							Some(carrier) => {
								signatures.insert(carrier.call_id, (location, carrier.signature));
							},
							None => self.dropped.unsupported(path),
						}
					},
					ItemKind::RedactedReasoning { .. } => self.dropped.unsupported(path),
					ItemKind::ToolCall {
						id,
						name,
						arguments,
						custom: _,
						cache,
					} => {
						self.drop_cache(cache.as_ref(), path);
						let args = match serde_json::from_str::<Value>(&arguments) {
							Ok(args @ Value::Object(_)) => args,
							_ => {
								if !arguments.trim().is_empty() {
									self.dropped.unsupported(|| format!("{location}.arguments"));
								}
								json!({})
							},
						};
						calls.insert(id.clone(), (name.clone(), position));
						position += 1;
						call_ids.push((parts.len(), id));
						parts.push(generate_content::Part::FunctionCall(
							generate_content::FunctionCallPart {
								function_call: generate_content::FunctionCall {
									name,
									id: None,
									args,
									rest: Value::default(),
								},
								thought: None,
								thought_signature: None,
								rest: Value::default(),
							},
						));
					},
					ItemKind::ToolResult { .. } => unreachable!("tool results are not in an assistant turn"),
				}
			}
			// A carrier may come after its call, so signatures are attached once the turn is read.
			for (index, id) in call_ids {
				if let Some((_, signature)) = signatures.remove(&id) {
					let generate_content::Part::FunctionCall(call) = &mut parts[index] else {
						unreachable!("call IDs index call parts");
					};
					call.thought_signature = Some(signature);
				}
			}
			let mut unmatched = signatures.into_values().collect::<Vec<_>>();
			unmatched.sort_unstable_by_key(|(location, _)| (location.index, location.part));
			for (location, _) in unmatched {
				self.dropped.unsupported(|| location.to_string());
			}
			contents.push("model", parts);
		}

		fn tools(
			&mut self,
			tools: Vec<Tool>,
			choice: Option<&ToolChoice>,
		) -> Result<Vec<generate_content::FunctionDeclaration>, AIError> {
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
						out.push(generate_content::FunctionDeclaration {
							name,
							description,
							parameters_json_schema: parameters
								.as_ref()
								.filter(|v| !v.is_null())
								.map(super::schema::normalize),
							rest: Value::default(),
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
					"tool_choice requires a tool that gemini cannot send"
				)));
			}
			Ok(out)
		}

		/// Gemini 3 and later take a thinking level; Gemini 2.5 takes a token budget. Without a
		/// config Gemini thinks as it sees fit, so turning thinking off is only possible where a
		/// level or budget says so.
		fn thinking_config(
			&mut self,
			model: &str,
			reasoning: Reasoning,
		) -> Option<generate_content::ThinkingConfig> {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			if let Some(display) = display {
				self.dropped.unsupported(display.path);
			}
			let thinking = |level: Option<&str>, budget: Option<i32>| generate_content::ThinkingConfig {
				thinking_level: level.map(str::to_string),
				thinking_budget: budget,
				include_thoughts: Some(true),
				rest: Value::default(),
			};
			let family = ThinkingFamily::of(model);
			let effort = match mode {
				None
				| Some(ReasoningField {
					value: ReasoningMode::Effort,
					..
				}) => effort?,
				// Gemini cannot limit thinking to between tool calls, so that mode turns it off.
				Some(ReasoningField {
					value: ReasoningMode::Off | ReasoningMode::BetweenTools,
					path,
				}) => {
					if let Some(effort) = effort {
						self.dropped.unsupported(effort.path);
					}
					ReasoningField::new(Effort::None, path)
				},
				// Dynamic thinking is the default on level models and budget -1 on budget models.
				Some(ReasoningField {
					value: ReasoningMode::Adaptive,
					..
				}) => match effort {
					Some(effort) => effort,
					None if family == ThinkingFamily::Budget => return Some(thinking(None, Some(-1))),
					None => return Some(thinking(None, None)),
				},
				Some(ReasoningField {
					value: ReasoningMode::Budget {
						tokens,
						fallback_effort,
					},
					..
				}) => {
					if family == ThinkingFamily::Budget {
						if let Some(effort) = effort {
							self.dropped.unsupported(effort.path);
						}
						let budget = i32::try_from(tokens.value).unwrap_or(i32::MAX);
						return Some(thinking(None, Some(budget)));
					}
					if effort.is_some() {
						self.dropped.unsupported(tokens.path);
					}
					effort.unwrap_or_else(|| ReasoningField::new(fallback_effort, tokens.path))
				},
			};
			let config = match family {
				ThinkingFamily::Budget => {
					effort_budget(effort.value).map(|budget| thinking(None, Some(budget)))
				},
				family => family
					.level(effort.value)
					.map(|level| thinking(Some(level), None)),
			};
			if config.is_none() {
				// Without a config the model still thinks.
				self.dropped.unsupported(effort.path);
			}
			config
		}

		/// Records every reasoning control as dropped, for a request whose thinking config is set
		/// another way.
		fn record_reasoning(&mut self, reasoning: Reasoning) {
			let Reasoning {
				mode,
				effort,
				display,
			} = reasoning;
			// An effort mode is dropped with its effort.
			for path in [
				mode
					.filter(|mode| mode.value != ReasoningMode::Effort)
					.map(|mode| mode.path),
				effort.map(|effort| effort.path),
				display.map(|display| display.path),
			]
			.into_iter()
			.flatten()
			{
				self.dropped.unsupported(path);
			}
		}

		/// Gemini has no citations or cache marks on text.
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

		/// Gemini caches by `cachedContent`, not by marks in the request.
		fn drop_cache(&mut self, cache: Option<&CacheMark>, path: impl FnOnce() -> String) {
			if cache.is_some() {
				self
					.dropped
					.unsupported(|| format!("{}.cache_control", path()));
			}
		}
	}

	/// The `contents` list, which merges neighbouring entries of one role because Gemini expects
	/// user and model turns to alternate.
	#[derive(Default)]
	struct Contents(Vec<generate_content::Content>);

	impl Contents {
		/// Gemini 3 refuses a function response beside other parts, so an entry holding function
		/// responses only merges with another such entry. A user entry with no text gets a blank
		/// text part, which Gemini needs beside media alone.
		fn push(&mut self, role: &str, mut parts: Vec<generate_content::Part>) {
			if parts.is_empty() {
				return;
			}
			let responses = parts.iter().any(is_function_response);
			let needs_text = |parts: &[generate_content::Part]| {
				role == "user"
					&& !responses
					&& !parts
						.iter()
						.any(|part| matches!(part, generate_content::Part::Text(_)))
			};
			if let Some(last) = self.0.last_mut()
				&& last.role.as_deref() == Some(role)
				&& last.parts.iter().any(is_function_response) == responses
			{
				if needs_text(&last.parts) && needs_text(&parts) {
					parts.push(text_part(" ".to_string()));
				}
				last.parts.extend(parts);
				return;
			}
			if needs_text(&parts) {
				parts.push(text_part(" ".to_string()));
			}
			self.0.push(generate_content::Content {
				role: Some(role.to_string()),
				parts,
				rest: Value::default(),
			});
		}
	}

	const fn is_function_response(part: &generate_content::Part) -> bool {
		matches!(part, generate_content::Part::FunctionResponse(_))
	}

	/// How a model family takes its thinking controls, matched as a substring of the model name.
	#[derive(Debug, Clone, Copy, PartialEq, Eq)]
	enum ThinkingFamily {
		/// Gemini 2.5 and older take a token budget.
		Budget,
		/// Gemini 3 takes the levels `minimal`, `low`, `medium` and `high`.
		Levels,
		/// Gemini 4 rejects a budget ("Use thinkingLevel instead.") and `minimal`.
		LevelsFromLow,
		/// Gemma 4 rejects a budget and only turns thinking on or off with `high` and `minimal`.
		/// See <https://ai.google.dev/gemma/docs/core/gemma_on_gemini_api#thinking>.
		OnOff,
	}

	impl ThinkingFamily {
		fn of(model: &str) -> Self {
			if model.contains("gemma-4") {
				Self::OnOff
			} else if model.contains("gemini-4") {
				Self::LevelsFromLow
			} else if model.contains("gemini-3") {
				Self::Levels
			} else {
				Self::Budget
			}
		}

		/// `None` leaves thinking to the model. An on-off model thinks unless sent `minimal`.
		const fn level(self, effort: Effort) -> Option<&'static str> {
			Some(match (self, effort) {
				(Self::OnOff, Effort::None | Effort::Minimal | Effort::Low) => "minimal",
				(Self::OnOff, _) | (_, Effort::High | Effort::Xhigh | Effort::Max) => "high",
				(_, Effort::None) => return None,
				(Self::LevelsFromLow, Effort::Minimal) | (_, Effort::Low) => "low",
				(_, Effort::Minimal) => "minimal",
				(_, Effort::Medium) => "medium",
			})
		}
	}

	/// The shared conservative budget scale. Some models cap the budget at 32K; check every model's
	/// limit before raising it. No effort leaves thinking to the model rather than sending 0, which
	/// Gemini 2.5 Pro refuses.
	const fn effort_budget(effort: Effort) -> Option<i32> {
		Some(match effort {
			Effort::None => return None,
			Effort::Minimal | Effort::Low => 1024,
			Effort::Medium => 2048,
			Effort::High => 4096,
			Effort::Xhigh => 8192,
			Effort::Max => 16384,
		})
	}

	/// Inline data stays inline; Gemini fetches a `gs://` or http(s) URL itself.
	fn image(
		source: Source,
		named_type: Option<String>,
		resolution: Option<generate_content::PartMediaResolution>,
	) -> Result<generate_content::Part, AIError> {
		match source {
			Source::Base64 { media_type, data } => Ok(inline_data(&media_type, data, resolution)),
			Source::Url(url) => {
				if let Some((media_type, data)) = parse_data_url(&url) {
					return Ok(inline_data(media_type, data.to_string(), resolution));
				}
				let web = url.starts_with("https://") || url.starts_with("http://");
				if !web && !url.starts_with("gs://") {
					return Err(AIError::UnsupportedConversion(strng::format!(
						"image_url ({url}) is not a data:, gs:// or http(s) URL"
					)));
				}
				// A signed URL puts the extension before the query, and the query holds the signature.
				let path = if web {
					url.split(['?', '#']).next().unwrap_or(&url)
				} else {
					url.as_str()
				};
				let media_type = named_type.or_else(|| media_type_from_extension(path).map(str::to_string));
				// Vertex refuses fileData without a media type. Both APIs read the fetched image's own
				// format, so any image type serves a web URL that names none.
				let Some(media_type) = media_type.or_else(|| web.then(|| "image/jpeg".to_string())) else {
					return Err(AIError::UnsupportedConversion(strng::format!(
						"gs:// image_url ({url}) has no recognised extension or MIME hint; pass image_url.format (or mime_type/content_type), or use an object with a known extension"
					)));
				};
				Ok(file_data(&media_type, url, resolution))
			},
			Source::File(_) | Source::Text(_) | Source::Other(_) => Err(AIError::UnsupportedConversion(
				strng::literal!("image source cannot be represented by gemini"),
			)),
			Source::Incomplete(reason) => Err(AIError::UnsupportedConversion(strng::new(reason))),
		}
	}

	fn document(source: Source) -> Result<generate_content::Part, AIError> {
		match source {
			Source::Base64 { media_type, data } => Ok(inline_data(&media_type, data, None)),
			Source::Text(text) => Ok(text_part(text)),
			Source::Url(url) => file(
				File {
					data: None,
					id: None,
					url: Some(url),
					filename: None,
					cache: None,
				},
				None,
			),
			Source::File(_) | Source::Other(_) => Err(AIError::UnsupportedConversion(strng::literal!(
				"document source cannot be represented by gemini"
			))),
			Source::Incomplete(reason) => Err(AIError::UnsupportedConversion(strng::new(reason))),
		}
	}

	/// Inline `data:` payloads and raw base64 become `inlineData`; `gs://` and http(s) URIs become
	/// `fileData`, which Vertex fetches itself. The media type comes from the data URL or else
	/// from a named type, the file name or the URI extension, since Vertex refuses an empty one.
	fn file(file: File, named_type: Option<String>) -> Result<generate_content::Part, AIError> {
		let File {
			data,
			id,
			url,
			filename,
			cache: _,
		} = file;
		let data = data.unwrap_or_default();
		let id = id.unwrap_or_default();
		let named_type = named_type.or_else(|| {
			filename
				.as_deref()
				.and_then(media_type_from_extension)
				.map(str::to_string)
		});

		if let Some((media_type, payload)) = parse_data_url(&data) {
			// RFC 2397 allows a data URL without a media type.
			let media_type = if media_type.is_empty() {
				named_type.as_deref()
			} else {
				Some(media_type)
			};
			let Some(media_type) = media_type else {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"data: file_data has no media type; pass file.filename with a known extension (or mime_type/content_type)"
				)));
			};
			return Ok(inline_data(media_type, payload.to_string(), None));
		}

		let fetchable = |uri: &str| {
			uri.starts_with("gs://") || uri.starts_with("https://") || uri.starts_with("http://")
		};
		if let Some(uri) = [&data, &id]
			.into_iter()
			.chain(url.as_ref())
			.find(|uri| fetchable(uri))
		{
			// A signed URL puts the extension before the query, and the query holds the signature,
			// which must not appear in errors. gs:// object names may hold '?' and '#'.
			let path = if uri.starts_with("gs://") {
				uri.as_str()
			} else {
				uri.split(['?', '#']).next().unwrap_or(uri)
			};
			let Some(media_type) = named_type
				.as_deref()
				.or_else(|| media_type_from_extension(path))
			else {
				return Err(AIError::UnsupportedConversion(strng::format!(
					"file ({path}) has no recognised extension or MIME hint; pass file.filename (or mime_type/content_type), or use a URI with a known extension"
				)));
			};
			return Ok(file_data(media_type, uri.clone(), None));
		}

		// Raw base64 without a data URL. A malformed `data:` value must not get here, or its
		// header becomes payload.
		if !data.is_empty() && !data.contains("://") && !data.starts_with("data:") {
			let Some(media_type) = named_type.as_deref() else {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"raw base64 file_data has no MIME source; pass file.filename with a known extension (or mime_type/content_type), or wrap it in a data: URI"
				)));
			};
			return Ok(inline_data(media_type, data, None));
		}

		if !id.is_empty() {
			return Err(AIError::UnsupportedConversion(strng::format!(
				"native Gemini path cannot resolve OpenAI file_id ({id}); Vertex has no OpenAI Files store. Send file.file_data as an inline data: URI, or put a gs:// or http(s) URI in file.file_data or file.file_id"
			)));
		}
		Err(AIError::UnsupportedConversion(strng::literal!(
			"file content part carries no payload; send inline bytes in file.file_data, or a gs:// or http(s) URI in file.file_data or file.file_id"
		)))
	}

	fn text_part(text: String) -> generate_content::Part {
		generate_content::Part::Text(generate_content::TextPart {
			text,
			thought: None,
			thought_signature: None,
			rest: Value::default(),
		})
	}

	/// `auto` sends no level, so only a client that asks for a resolution reaches a model that
	/// cannot take one. Gemini's high level is its closest to OpenAI's unscaled original.
	fn media_resolution(
		detail: Option<ir::ImageDetail>,
	) -> Option<generate_content::PartMediaResolution> {
		let level = match detail? {
			ir::ImageDetail::Auto => return None,
			ir::ImageDetail::Low => generate_content::MediaResolutionLevel::MediaResolutionLow,
			ir::ImageDetail::High | ir::ImageDetail::Original => {
				generate_content::MediaResolutionLevel::MediaResolutionHigh
			},
		};
		Some(generate_content::PartMediaResolution { level })
	}

	fn inline_data(
		media_type: &str,
		data: String,
		media_resolution: Option<generate_content::PartMediaResolution>,
	) -> generate_content::Part {
		generate_content::Part::InlineData(generate_content::InlineDataPart {
			inline_data: generate_content::Blob {
				mime_type: canonical_media_type(media_type).to_string(),
				data,
				rest: Value::default(),
			},
			rest: data_part_rest(media_resolution),
		})
	}

	fn file_data(
		media_type: &str,
		uri: String,
		media_resolution: Option<generate_content::PartMediaResolution>,
	) -> generate_content::Part {
		generate_content::Part::FileData(generate_content::FileDataPart {
			file_data: generate_content::FileData {
				mime_type: Some(canonical_media_type(media_type).to_string()),
				file_uri: uri,
				rest: Value::default(),
			},
			rest: data_part_rest(media_resolution),
		})
	}

	fn data_part_rest(media_resolution: Option<generate_content::PartMediaResolution>) -> Value {
		match media_resolution {
			Some(resolution) => json!({ "mediaResolution": resolution }),
			None => Value::default(),
		}
	}

	fn canonical_media_type(media_type: &str) -> &str {
		match media_type {
			"image/jpg" => "image/jpeg",
			other => other,
		}
	}

	fn media_type_from_extension(uri: &str) -> Option<&'static str> {
		let (_, extension) = uri.rsplit('/').next()?.rsplit_once('.')?;
		extension_media_type(extension)
	}

	/// The media type of a file extension, for files Vertex reads or is sent inline.
	pub fn extension_media_type(extension: &str) -> Option<&'static str> {
		Some(match extension.to_ascii_lowercase().as_str() {
			"png" => "image/png",
			"jpg" | "jpeg" => "image/jpeg",
			"webp" => "image/webp",
			"gif" => "image/gif",
			"heic" => "image/heic",
			"heif" => "image/heif",
			"pdf" => "application/pdf",
			"mp3" => "audio/mpeg",
			"wav" => "audio/wav",
			"mp4" => "video/mp4",
			"mov" => "video/quicktime",
			"webm" => "video/webm",
			"txt" => "text/plain",
			_ => return None,
		})
	}
}

pub mod reply {
	use crate::conversion::GeminiThoughtSignature;
	use crate::conversion::ir::{
		Drops, ReadIntoIr, Reply, ReplyPart, StopReason, ToolArguments, Usage,
	};
	use crate::types::generate_content::typed as generate_content;

	impl ReadIntoIr<Reply> for generate_content::GenerateContentResponse {
		type Context<'a> = &'a mut Drops;
		type Error = std::convert::Infallible;

		/// Reads the first candidate of a buffered reply; the IR has room for only one.
		fn into_ir(self, dropped: Self::Context<'_>) -> Result<Reply, Self::Error> {
			let mut reader = Reader { dropped };
			let Self {
				candidates,
				prompt_feedback,
				usage_metadata,
				response_id,
				model_version,
				rest: _,
			} = self;
			let id = response_id
				.unwrap_or_else(|| format!("vertex-gemini-{}", chrono::Utc::now().timestamp_millis()));
			for index in 1..candidates.len() {
				reader.dropped.unread(|| format!("candidates[{index}]"));
			}

			let (parts, stop_reason) = match candidates.into_iter().next() {
				Some(candidate) => {
					let parts = candidate
						.content
						.map_or_default(|content| reader.read_parts(content.parts, &id));
					(parts, stop_reason(candidate.finish_reason.as_deref()))
				},
				// A blocked prompt gets no candidate.
				None if prompt_feedback.is_some_and(|feedback| feedback.block_reason.is_some()) => {
					(Vec::new(), StopReason::ContentFilter)
				},
				None => (Vec::new(), StopReason::Completed),
			};

			Ok(Reply {
				id,
				model: model_version.unwrap_or_default(),
				parts,
				stop_reason,
				speed: None,
				service_tier: usage_metadata.as_ref().and_then(service_tier),
				usage: usage_metadata.as_ref().map(Usage::from),
			})
		}
	}

	struct Reader<'a> {
		dropped: &'a mut Drops,
	}

	impl Reader<'_> {
		/// Neighbouring thought or text parts join into one part. A call without a native ID gets one
		/// from the reply ID and its position, and its thought signature rides in a reasoning part
		/// placed before it.
		fn read_parts(&mut self, parts: Vec<generate_content::Part>, reply_id: &str) -> Vec<ReplyPart> {
			let mut out = Vec::with_capacity(parts.len());
			let mut calls = 0;
			for (index, part) in parts.into_iter().enumerate() {
				let path = || format!("candidates[0].content.parts[{index}]");
				match part {
					generate_content::Part::Text(generate_content::TextPart {
						text,
						thought,
						thought_signature,
						rest: _,
					}) => {
						// Only a call has a place to send its signature back.
						if thought_signature.is_some_and(|signature| !signature.is_empty()) {
							self
								.dropped
								.unread(|| format!("{}.thoughtSignature", path()));
						}
						if text.is_empty() {
							continue;
						}
						if thought == Some(true) {
							match out.last_mut() {
								Some(ReplyPart::Reasoning {
									text: joined,
									signature,
								}) if signature.is_empty() => joined.push_str(&text),
								_ => out.push(ReplyPart::Reasoning {
									text,
									signature: String::new(),
								}),
							}
						} else {
							match out.last_mut() {
								Some(ReplyPart::Text { text: joined, .. }) => joined.push_str(&text),
								_ => out.push(ReplyPart::Text {
									text,
									citations: Vec::new(),
								}),
							}
						}
					},
					generate_content::Part::FunctionCall(generate_content::FunctionCallPart {
						function_call:
							generate_content::FunctionCall {
								name,
								id,
								args,
								rest: _,
							},
						thought: _,
						thought_signature,
						rest: _,
					}) => {
						let id = id.unwrap_or_else(|| format!("call_{reply_id}_{calls}"));
						calls += 1;
						if let Some(signature) = thought_signature.filter(|signature| !signature.is_empty()) {
							out.push(ReplyPart::Reasoning {
								text: String::new(),
								signature: GeminiThoughtSignature::encode(&id, &signature),
							});
						}
						out.push(ReplyPart::ToolCall {
							id,
							name,
							arguments: ToolArguments(args.to_string()),
						});
					},
					generate_content::Part::FunctionResponse(_)
					| generate_content::Part::InlineData(_)
					| generate_content::Part::FileData(_)
					| generate_content::Part::ExecutableCode(_)
					| generate_content::Part::CodeExecutionResult(_)
					| generate_content::Part::ToolCall(_)
					| generate_content::Part::ToolResponse(_)
					| generate_content::Part::Unknown(_) => self.dropped.unread(path),
				}
			}
			out
		}
	}

	/// Gemini does not say which stop sequence matched.
	fn stop_reason(reason: Option<&str>) -> StopReason {
		match reason {
			Some("MAX_TOKENS") => StopReason::Length,
			Some(
				"SAFETY"
				| "RECITATION"
				| "LANGUAGE"
				| "BLOCKLIST"
				| "PROHIBITED_CONTENT"
				| "SPII"
				| "UNEXPECTED_TOOL_CALL"
				| "TOO_MANY_TOOL_CALLS"
				| "IMAGE_SAFETY"
				| "IMAGE_PROHIBITED_CONTENT"
				| "IMAGE_RECITATION",
			) => StopReason::ContentFilter,
			// STOP, MALFORMED_FUNCTION_CALL, IMAGE_OTHER, NO_IMAGE, OTHER,
			// FINISH_REASON_UNSPECIFIED, none, and any future value.
			_ => StopReason::Completed,
		}
	}

	/// Gemini service tiers and Vertex traffic types, as OpenAI service tiers.
	fn service_tier(metadata: &generate_content::UsageMetadata) -> Option<String> {
		let tier = match metadata
			.service_tier
			.as_deref()
			.or(metadata.traffic_type.as_deref())?
		{
			"standard" | "ON_DEMAND" => "default",
			"flex" | "ON_DEMAND_FLEX" => "flex",
			"priority" | "ON_DEMAND_PRIORITY" => "priority",
			"PROVISIONED_THROUGHPUT" => "scale",
			_ => return None,
		};
		Some(tier.to_string())
	}
}

impl From<ir::ToolChoice> for generate_content::ToolConfig {
	fn from(choice: ir::ToolChoice) -> Self {
		let (mode, allowed_function_names) = match choice {
			ir::ToolChoice::Auto => ("AUTO", Vec::new()),
			ir::ToolChoice::Required => ("ANY", Vec::new()),
			ir::ToolChoice::None => ("NONE", Vec::new()),
			ir::ToolChoice::Tool(name) => ("ANY", vec![name]),
			ir::ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		};
		Self {
			function_calling_config: Some(generate_content::FunctionCallingConfig {
				mode: Some(mode.to_string()),
				allowed_function_names,
				rest: serde_json::Value::default(),
			}),
			rest: serde_json::Value::default(),
		}
	}
}

/// Gemini counts thoughts apart from the candidates; the IR counts them within the output.
impl From<&generate_content::UsageMetadata> for ir::Usage {
	fn from(metadata: &generate_content::UsageMetadata) -> Self {
		let (input_tokens, output_tokens, _) = metadata.counts();
		Self {
			input_tokens,
			output_tokens,
			cache_read_tokens: metadata.cached_content_token_count,
			cache_write_tokens: None,
			reasoning_tokens: metadata.thoughts_token_count,
			input_audio_tokens: None,
			output_audio_tokens: None,
		}
	}
}

#[cfg(test)]
mod tests;
