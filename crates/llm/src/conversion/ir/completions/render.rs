use std::collections::HashMap;

use agent_core::strng;

use crate::AIError;
use crate::conversion::ir::{
	self, CacheMark, Document, Drops, Effort, File, Instructions, Item, ItemKind, Location, Part,
	Reasoning, ReasoningField, ReasoningMode, Role, Side, Source, TextPart, Tool, ToolChoice,
	ToolResultContent, ToolResultPart, Turn, WriteFromIr, base64_data_url, keep_cache, turns,
};
use crate::conversion::{self, GeminiThoughtSignature, supports_prompt_cache_breakpoint};
use crate::types::completions::typed as completions;

#[derive(Debug, Clone, Copy, Default)]
pub struct RequestOptions {
	/// Bypass model and part restrictions on cache breakpoints.
	pub keep_cache_breakpoints: bool,
	pub separate_assistant_messages: bool,
	/// Bypass model and tool-use restrictions on reasoning effort.
	pub keep_reasoning_effort: bool,
}

impl WriteFromIr<ir::Request> for completions::Request {
	type Context<'a> = (RequestOptions, &'a mut Drops);
	type Error = AIError;

	/// Instructions become a leading system message, preserving plain text or separate parts.
	fn from_ir(req: ir::Request, (options, dropped): Self::Context<'_>) -> Result<Self, Self::Error> {
		let mut writer = Writer {
			dropped,
			supports_cache: options.keep_cache_breakpoints
				|| supports_prompt_cache_breakpoint(req.model.as_deref().unwrap_or_default()),
			keep_cache_breakpoints: options.keep_cache_breakpoints,
			separate_assistant_messages: options.separate_assistant_messages,
			keep_reasoning_effort: options.keep_reasoning_effort,
		};
		let ir::Request {
			model,
			max_output_tokens,
			instructions,
			history,
			temperature,
			top_p,
			stop_sequences,
			stream,
			reasoning,
			output_format,
			user_id,
			metadata,
			tools,
			tool_choice,
			parallel_tool_calls,
			top_k,
			cache,
			speed,
			service_tier,
		} = req;

		let request_messages = writer.messages(instructions, history)?;
		let tools = writer.tools(tools, tool_choice.as_ref())?;
		let model_name = model.as_deref().unwrap_or_default();
		let tools_require_no_reasoning = !writer.keep_reasoning_effort
			&& !tools.is_empty()
			&& conversion::chat_completions_tools_require_no_reasoning(model_name);
		let reasoning_effort = writer.reasoning(model_name, reasoning, tools_require_no_reasoning);

		for key in metadata.keys() {
			writer.dropped.unsupported(|| format!("metadata.{key}"));
		}

		let max_completion_tokens = max_output_tokens
			.map(|tokens| {
				u32::try_from(tokens).map_err(|_| {
					AIError::UnsupportedConversion(strng::literal!(
						"max output tokens exceed completions max_completion_tokens range"
					))
				})
			})
			.transpose()?;

		// OpenAI rejects `tool_choice` and `parallel_tool_calls` without tools. A choice that
		// requires a tool is still sent, so the provider reports the error.
		let (tool_choice, parallel_tool_calls) = if tools.is_empty() {
			let tool_choice = match tool_choice {
				Some(ToolChoice::Auto | ToolChoice::None) => {
					writer.dropped.unsupported("tool_choice");
					None
				},
				choice => choice,
			};
			if parallel_tool_calls.is_some() {
				writer
					.dropped
					.unsupported("tool_choice.disable_parallel_tool_use");
			}
			(tool_choice, None)
		} else {
			(tool_choice, parallel_tool_calls)
		};

		if top_k.is_some() {
			writer.dropped.unsupported("top_k");
		}
		if cache.is_some() {
			writer.dropped.unsupported("cache_control");
		}

		Ok(Self {
			model,
			messages: request_messages,
			temperature,
			top_p,
			max_completion_tokens,
			user: user_id,
			stop: (!stop_sequences.is_empty()).then_some(completions::Stop::StringArray(stop_sequences)),
			stream: Some(stream),
			stream_options: stream.then_some(completions::StreamOptions {
				include_usage: Some(true),
				include_obfuscation: None,
			}),
			reasoning_effort,
			response_format: output_format.map(Into::into),
			tools: (!tools.is_empty()).then_some(tools),
			tool_choice: tool_choice.map(Into::into),
			parallel_tool_calls,
			service_tier: service_tier
				.map(completions::ServiceTier::from)
				.or_else(|| speed.map(completions::ServiceTier::from)),
			..Self::default()
		})
	}
}

struct Writer<'a> {
	dropped: &'a mut Drops,
	supports_cache: bool,
	keep_cache_breakpoints: bool,
	separate_assistant_messages: bool,
	keep_reasoning_effort: bool,
}

impl Writer<'_> {
	fn messages(
		&mut self,
		instructions: Option<Instructions>,
		history: Vec<Item>,
	) -> Result<Vec<completions::RequestMessage>, AIError> {
		let mut out = Vec::with_capacity(usize::from(instructions.is_some()) + history.len());
		out.extend(instructions.map(|instructions| self.instructions(instructions)));
		// TODO(mk): Preserve Gemini call signatures across intervening user turns.
		for Turn { side, items } in turns(history) {
			match side {
				Side::User => self.user_turn(items, &mut out)?,
				Side::Assistant if self.separate_assistant_messages => {
					for items in separate_messages(items) {
						self.assistant_turn(items, &mut out);
					}
				},
				Side::Assistant => self.assistant_turn(items, &mut out),
				Side::System => {
					for item in items {
						self.system_message(item, &mut out);
					}
				},
			}
		}
		Ok(out)
	}

	/// Keeps the client's shape: a string stays a string, blocks stay separate parts.
	fn instructions(&mut self, instructions: Instructions) -> completions::RequestMessage {
		let content = match instructions {
			Instructions::Text(text) => completions::RequestSystemMessageContent::Text(text),
			Instructions::Parts(parts) => completions::RequestSystemMessageContent::Array(
				parts
					.into_iter()
					.enumerate()
					.map(|(index, part)| {
						completions::RequestSystemMessageContentPart::Text(
							self.text(part, || format!("system[{index}]")),
						)
					})
					.collect(),
			),
		};
		completions::RequestMessage::System(completions::RequestSystemMessage {
			content,
			name: None,
		})
	}

	fn reasoning(
		&mut self,
		model: &str,
		reasoning: Reasoning,
		tools_require_no_reasoning: bool,
	) -> Option<completions::ReasoningEffort> {
		let effort = self.reasoning_effort(model, reasoning);
		if tools_require_no_reasoning {
			if let Some(effort) = effort {
				self.dropped.unsupported(effort.path);
			}
			Some(completions::ReasoningEffort::None)
		} else {
			effort.map(|effort| effort.value.into())
		}
	}

	/// Chat Completions takes only an effort:
	/// a budget uses its fallback, adaptive defaults to `high`.
	fn reasoning_effort(
		&mut self,
		model: &str,
		reasoning: Reasoning,
	) -> Option<ReasoningField<Effort>> {
		let Reasoning {
			mode,
			effort,
			display,
		} = reasoning;
		let rendered = match &mode {
			None
			| Some(ReasoningField {
				value: ReasoningMode::Effort,
				..
			}) => effort,
			Some(ReasoningField {
				value: ReasoningMode::Off | ReasoningMode::BetweenTools,
				..
			}) => {
				if let Some(effort) = effort {
					self.dropped.unsupported(effort.path);
				}
				return None;
			},
			Some(ReasoningField {
				value: ReasoningMode::Adaptive,
				path,
			}) => Some(effort.unwrap_or_else(|| ReasoningField::new(Effort::High, path))),
			Some(ReasoningField {
				value: ReasoningMode::Budget {
					tokens,
					fallback_effort,
				},
				..
			}) => {
				if effort.is_some() {
					self.dropped.unsupported(tokens.path);
				}
				Some(effort.unwrap_or_else(|| ReasoningField::new(*fallback_effort, tokens.path)))
			},
		};
		if !self.keep_reasoning_effort && !conversion::supports_reasoning_effort(model) {
			// The display belongs to the mode, so it needs no drop of its own. An effort mode is
			// dropped with its effort.
			if let Some(mode) = mode.filter(|mode| mode.value != ReasoningMode::Effort) {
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
		rendered
	}

	fn tools(
		&mut self,
		tools: Vec<Tool>,
		choice: Option<&ToolChoice>,
	) -> Result<Vec<completions::Tool>, AIError> {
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
					if cache.is_some() {
						self
							.dropped
							.unsupported(|| format!("tools[{index}].cache_control"));
					}
					out.push(completions::Tool::Function(completions::FunctionTool {
						function: completions::FunctionObject {
							name,
							description,
							parameters,
							strict,
						},
					}));
				},
				Tool::Custom { name, .. } => {
					self.dropped.unsupported(|| format!("tools[{index}]"));
					dropped_names.push(name);
				},
				// Chat Completions cannot run an Anthropic server tool; drop it rather than fail.
				Tool::Server { kind, name, .. } => {
					tracing::warn!(%kind, "unsupported server tool in completions conversion");
					self.dropped.unsupported(|| format!("tools[{index}]"));
					dropped_names.push(name);
				},
			}
		}
		// Leave undeclared names to the provider. A surviving function can share a dropped tool's name.
		let forced_tool_dropped = match choice {
			Some(ToolChoice::Tool(name)) => {
				dropped_names.contains(name)
					&& !out.iter().any(
						|tool| matches!(tool, completions::Tool::Function(tool) if tool.function.name == *name),
					)
			},
			Some(ToolChoice::Custom(_)) => true,
			Some(ToolChoice::Required) => out.is_empty() && !dropped_names.is_empty(),
			Some(ToolChoice::Auto | ToolChoice::None) | None => false,
		};
		if forced_tool_dropped {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"tool_choice requires a tool that completions cannot send"
			)));
		}
		Ok(out)
	}

	/// Tool results become tool messages ahead of the user's own messages, so each follows the
	/// assistant turn that made the call.
	fn user_turn(
		&mut self,
		turn: Vec<Item>,
		out: &mut Vec<completions::RequestMessage>,
	) -> Result<(), AIError> {
		let mut messages = Vec::new();
		for Item { location, kind } in turn {
			match kind {
				ItemKind::Message { parts, plain, .. } => messages.push((parts, plain)),
				ItemKind::ToolResult {
					call_id,
					content,
					is_error,
					cache,
				} => {
					if is_error.is_some() {
						self.dropped.unsupported(|| format!("{location}.is_error"));
					}
					out.push(completions::RequestMessage::Tool(
						completions::RequestToolMessage {
							content: self.tool_result(content, cache, || location.to_string()),
							tool_call_id: call_id,
						},
					));
				},
				ItemKind::Reasoning { .. }
				| ItemKind::RedactedReasoning { .. }
				| ItemKind::ToolCall { .. } => unreachable!("assistant items are not in a user turn"),
			}
		}
		for (parts, plain) in messages {
			self.user_message(parts, plain, out)?;
		}
		Ok(())
	}

	fn user_message(
		&mut self,
		parts: Vec<(Location, Part)>,
		plain: bool,
		out: &mut Vec<completions::RequestMessage>,
	) -> Result<(), AIError> {
		if let Some(text) = plain_text(plain, &parts) {
			out.push(completions::RequestMessage::User(
				completions::RequestUserMessage {
					content: completions::RequestUserMessageContent::Text(text),
					name: None,
				},
			));
			return Ok(());
		}
		let mut content = Vec::with_capacity(parts.len());
		for (location, part) in parts {
			let path = || location.to_string();
			match part {
				Part::Text(text) => {
					content.push(completions::RequestUserMessageContentPart::Text(
						self.text(text, path),
					));
				},
				Part::Image {
					source,
					detail,
					cache,
				} => {
					// OpenAI rejects cache breakpoints on image parts, though the schema has one.
					let prompt_cache_breakpoint = if self.keep_cache_breakpoints {
						self.breakpoint(cache, || format!("{location}.cache_control"))
					} else {
						if cache.is_some() {
							self
								.dropped
								.unsupported(|| format!("{location}.cache_control"));
						}
						None
					};
					match image_url(source) {
						Some(url) => content.push(completions::RequestUserMessageContentPart::ImageUrl(
							completions::RequestMessageContentPartImage {
								image_url: completions::ImageUrl {
									url,
									detail: detail.map(Into::into),
								},
								prompt_cache_breakpoint,
							},
						)),
						None => self.dropped.unsupported(path),
					}
				},
				Part::Document(_) => self.dropped.unsupported(path),
				Part::File(file) => {
					let part = self.file(file, path)?;
					content.push(completions::RequestUserMessageContentPart::File(part));
				},
				Part::Unread { .. } => {},
			}
		}
		// TODO(mk): Preserve empty user messages on the Responses route.
		if !content.is_empty() {
			out.push(completions::RequestMessage::User(
				completions::RequestUserMessage {
					content: completions::RequestUserMessageContent::Array(content),
					name: None,
				},
			));
		}
		Ok(())
	}

	fn file(
		&mut self,
		file: File,
		path: impl FnOnce() -> String,
	) -> Result<completions::RequestMessageContentPartFile, AIError> {
		let File {
			data,
			id,
			url,
			filename,
			cache,
		} = file;
		let data = data
			.filter(|data| !data.is_empty())
			.or_else(|| url.filter(|url| url.starts_with("data:")));
		let id = id.filter(|id| !id.is_empty());
		if data.is_none() && id.is_none() {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"input_file requires file_data, file_id, or a data URL in file_url for completions"
			)));
		}
		Ok(completions::RequestMessageContentPartFile {
			file: completions::FileObject {
				file_data: data,
				file_id: id,
				filename,
			},
			prompt_cache_breakpoint: self.breakpoint(cache, path),
		})
	}

	/// A string result stays a string unless it keeps a cache mark. Media and unread parts are
	/// not sent, but a cache mark on one of them moves to the last text part.
	fn tool_result(
		&mut self,
		content: ToolResultContent,
		cache: Option<CacheMark>,
		path: impl Fn() -> String,
	) -> completions::RequestToolMessageContent {
		let mut trailing = keep_cache(cache, self.supports_cache, self.dropped, &path);
		let parts = match content {
			ToolResultContent::Text(text) if !trailing => {
				return completions::RequestToolMessageContent::Text(text);
			},
			ToolResultContent::Text(text) => {
				return completions::RequestToolMessageContent::Array(vec![
					completions::RequestToolMessageContentPart::Text(
						completions::RequestMessageContentPartText {
							text,
							prompt_cache_breakpoint: Some(completions::PromptCacheBreakpointParam {
								mode: completions::PromptCacheBreakpointParamMode::Explicit,
								ttl: None,
							}),
						},
					),
				]);
			},
			ToolResultContent::Parts(parts) => parts,
		};
		let mut values = Vec::with_capacity(parts.len());
		for (index, part) in parts.into_iter().enumerate() {
			let part_path = || format!("{}.content[{index}]", path());
			match part {
				ToolResultPart::Text(text) => values.push(self.text(text, part_path)),
				ToolResultPart::ToolReference { tool_name, cache } => {
					values.push(completions::RequestMessageContentPartText {
						text: tool_name,
						prompt_cache_breakpoint: self.breakpoint(cache, part_path),
					});
				},
				ToolResultPart::Image { cache, .. } | ToolResultPart::Document(Document { cache, .. }) => {
					self.dropped.unsupported(part_path);
					if !trailing && self.supports_cache && cache.is_some() {
						trailing = true;
					}
				},
				ToolResultPart::Unread { cache } => {
					if !trailing && self.supports_cache && cache.is_some() {
						trailing = true;
					}
				},
			}
		}

		if trailing {
			let breakpoint = Some(completions::PromptCacheBreakpointParam {
				mode: completions::PromptCacheBreakpointParamMode::Explicit,
				ttl: None,
			});
			match values.last_mut() {
				Some(last) => last.prompt_cache_breakpoint = breakpoint,
				None => values.push(completions::RequestMessageContentPartText {
					text: String::new(),
					prompt_cache_breakpoint: breakpoint,
				}),
			}
		}
		completions::RequestToolMessageContent::Array(
			values
				.into_iter()
				.map(completions::RequestToolMessageContentPart::Text)
				.collect(),
		)
	}

	fn system_message(&mut self, item: Item, out: &mut Vec<completions::RequestMessage>) {
		let ItemKind::Message { role, parts, plain } = item.kind else {
			unreachable!("only messages are on the system side");
		};
		let text = plain_text(plain, &parts);
		let mut content = Vec::with_capacity(parts.len());
		if text.is_none() {
			for (location, part) in parts {
				let path = || location.to_string();
				match part {
					Part::Text(text) => content.push(self.text(text, path)),
					Part::Image { .. } | Part::Document(_) | Part::File(_) => {
						self.dropped.unsupported(path);
					},
					Part::Unread { .. } => {},
				}
			}
			if content.is_empty() {
				return;
			}
		}
		let message = match role {
			Role::Developer => {
				completions::RequestMessage::Developer(completions::RequestDeveloperMessage {
					content: match text {
						Some(text) => completions::RequestDeveloperMessageContent::Text(text),
						None => completions::RequestDeveloperMessageContent::Array(
							content
								.into_iter()
								.map(completions::RequestDeveloperMessageContentPart::Text)
								.collect(),
						),
					},
					name: None,
				})
			},
			Role::System => completions::RequestMessage::System(completions::RequestSystemMessage {
				content: match text {
					Some(text) => completions::RequestSystemMessageContent::Text(text),
					None => completions::RequestSystemMessageContent::Array(
						content
							.into_iter()
							.map(completions::RequestSystemMessageContentPart::Text)
							.collect(),
					),
				},
				name: None,
			}),
			Role::User | Role::Assistant => unreachable!("only system and developer turns are here"),
		};
		out.push(message);
	}

	/// One assistant message for the whole turn. Chat Completions carries one reasoning text per
	/// turn, so reasoning parts are joined.
	fn assistant_turn(&mut self, turn: Vec<Item>, out: &mut Vec<completions::RequestMessage>) {
		// Gemini thought signatures ride in reasoning parts and go back on their tool calls. They
		// are attached after the loop because a carrier may come after its call.
		let mut gemini_signatures = HashMap::new();
		let mut content = Vec::new();
		let mut tool_calls = Vec::new();
		let mut reasoning_content: Option<String> = None;
		let mut signatures = Vec::new();
		let mut plain_content = None;
		let message_count = turn
			.iter()
			.filter(|item| matches!(item.kind, ItemKind::Message { .. }))
			.count();
		for Item { location, kind } in turn {
			let path = || location.to_string();
			match kind {
				ItemKind::Message { parts, plain, .. } => {
					if message_count == 1
						&& let Some(text) = plain_text(plain, &parts)
					{
						plain_content = Some(text);
						continue;
					}
					for (location, part) in parts {
						let path = || location.to_string();
						match part {
							Part::Text(text) => {
								content.push(completions::RequestAssistantMessageContentPart::Text(
									self.text(text, path),
								));
							},
							Part::Image { .. } | Part::Document(_) | Part::File(_) => {
								self.dropped.unsupported(path);
							},
							Part::Unread { .. } => {},
						}
					}
				},
				ItemKind::ToolCall {
					id,
					name,
					arguments,
					custom,
					cache,
				} => {
					if cache.is_some() {
						self
							.dropped
							.unsupported(|| format!("{location}.cache_control"));
					}
					// A custom call goes out as a function call, whose arguments must be JSON.
					let arguments = if custom {
						serde_json::Value::String(arguments).to_string()
					} else {
						arguments
					};
					tool_calls.push(completions::MessageToolCall {
						id,
						function: completions::FunctionCall { name, arguments },
						extra_content: None,
					});
				},
				ItemKind::Reasoning { text, signature } => {
					if let Some(carrier) = GeminiThoughtSignature::decode(&signature) {
						gemini_signatures.insert(carrier.call_id, (location, carrier.signature));
						continue;
					}
					match reasoning_content.as_mut() {
						Some(joined) => {
							joined.push_str("\n\n");
							joined.push_str(&text);
						},
						None => reasoning_content = Some(text),
					}
					signatures.push((location, signature));
				},
				// A redacted block holds nothing an OpenAI-compatible engine could replay.
				ItemKind::RedactedReasoning { .. } => self.dropped.unsupported(path),
				ItemKind::ToolResult { .. } => unreachable!("tool results are not in an assistant turn"),
			}
		}
		// A signature attests to one block, so it only survives a turn with exactly one.
		let reasoning_signature = match signatures.as_mut_slice() {
			[(_, signature)] if !signature.is_empty() => Some(std::mem::take(signature)),
			_ => {
				for (location, signature) in &signatures {
					if !signature.is_empty() {
						self.dropped.unsupported(|| format!("{location}.signature"));
					}
				}
				None
			},
		};
		let tool_calls: Vec<_> = tool_calls
			.into_iter()
			.map(|mut call| {
				if let Some((_, signature)) = gemini_signatures.remove(&call.id) {
					call.set_thought_signature(signature);
				}
				completions::MessageToolCalls::Function(call)
			})
			.collect();
		if !gemini_signatures.is_empty() {
			let mut unmatched = gemini_signatures.into_values().collect::<Vec<_>>();
			unmatched.sort_unstable_by_key(|(location, _)| (location.index, location.part));
			for (location, _) in unmatched {
				self.dropped.unsupported(|| location.to_string());
			}
		}
		let content = match plain_content {
			Some(text) => Some(completions::RequestAssistantMessageContent::Text(text)),
			None => {
				(!content.is_empty()).then_some(completions::RequestAssistantMessageContent::Array(content))
			},
		};
		if content.is_none() && tool_calls.is_empty() && reasoning_content.is_none() {
			return;
		}
		out.push(completions::RequestMessage::Assistant(
			completions::RequestAssistantMessage {
				content,
				tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
				reasoning_content,
				reasoning_signature,
				..Default::default()
			},
		));
	}

	fn text(
		&mut self,
		part: TextPart,
		path: impl Fn() -> String,
	) -> completions::RequestMessageContentPartText {
		let TextPart {
			text,
			citations,
			cache,
		} = part;
		if citations.is_some() {
			self.dropped.unsupported(|| format!("{}.citations", path()));
		}
		completions::RequestMessageContentPartText {
			text,
			prompt_cache_breakpoint: self.breakpoint(cache, path),
		}
	}

	fn breakpoint(
		&mut self,
		cache: Option<CacheMark>,
		path: impl FnOnce() -> String,
	) -> Option<completions::PromptCacheBreakpointParam> {
		keep_cache(cache, self.supports_cache, self.dropped, path).then_some(
			completions::PromptCacheBreakpointParam {
				mode: completions::PromptCacheBreakpointParamMode::Explicit,
				ttl: None,
			},
		)
	}
}

/// Responses reasoning belongs with the following message. Gemini signatures belong with
/// their matching calls, even when they appear elsewhere in the turn.
fn separate_messages(items: Vec<Item>) -> Vec<Vec<Item>> {
	let mut carriers: HashMap<String, Vec<Item>> = HashMap::new();
	let mut rest = Vec::with_capacity(items.len());
	for item in items {
		match &item.kind {
			ItemKind::Reasoning { signature, .. } => match GeminiThoughtSignature::decode(signature) {
				Some(carrier) => carriers.entry(carrier.call_id).or_default().push(item),
				None => rest.push(item),
			},
			_ => rest.push(item),
		}
	}
	let mut groups: Vec<Vec<Item>> = Vec::new();
	let mut joins_previous = false;
	for item in rest {
		let message = matches!(item.kind, ItemKind::Message { .. });
		let after_reasoning = message
			&& joins_previous
			&& groups.last().is_some_and(|group| {
				group
					.iter()
					.all(|item| matches!(item.kind, ItemKind::Reasoning { .. }))
			});
		if (message && !after_reasoning) || !joins_previous {
			groups.push(Vec::new());
		}
		let group = groups.last_mut().expect("a group was just pushed");
		if let ItemKind::ToolCall { id, .. } = &item.kind
			&& let Some(carriers) = carriers.get_mut(id)
			&& !carriers.is_empty()
		{
			group.push(carriers.remove(0));
		}
		group.push(item);
		joins_previous = !message;
	}
	// Keep unmatched signatures so the writer can report each drop.
	let mut unmatched: Vec<_> = carriers.into_values().flatten().collect();
	unmatched.sort_unstable_by_key(|item| (item.location.index, item.location.part));
	groups.extend(unmatched.into_iter().map(|item| vec![item]));
	groups
}

fn plain_text(plain: bool, parts: &[(Location, Part)]) -> Option<String> {
	match parts {
		[
			(
				_,
				Part::Text(TextPart {
					text,
					citations: None,
					cache: None,
				}),
			),
		] if plain => Some(text.clone()),
		_ => None,
	}
}

fn image_url(source: Source) -> Option<String> {
	match source {
		Source::Base64 { media_type, data } => Some(base64_data_url(&media_type, &data)),
		Source::Url(url) => Some(url),
		Source::File(_) | Source::Text(_) | Source::Other(_) | Source::Incomplete(_) => None,
	}
}

impl From<ir::ImageDetail> for async_openai::types::chat::ImageDetail {
	fn from(detail: ir::ImageDetail) -> Self {
		match detail {
			ir::ImageDetail::Auto => Self::Auto,
			ir::ImageDetail::Low => Self::Low,
			ir::ImageDetail::High => Self::High,
			ir::ImageDetail::Original => Self::Original,
		}
	}
}

impl From<ir::OutputFormat> for completions::ResponseFormat {
	fn from(value: ir::OutputFormat) -> Self {
		match value {
			ir::OutputFormat::JsonObject => Self::JsonObject,
			ir::OutputFormat::JsonSchema {
				name,
				description,
				schema,
				strict,
			} => Self::JsonSchema {
				json_schema: completions::ResponseFormatJsonSchema {
					description,
					name: name.unwrap_or_else(|| "structured_output".to_string()),
					schema,
					strict,
				},
			},
		}
	}
}

impl From<ir::ToolChoice> for completions::ToolChoiceOption {
	fn from(choice: ir::ToolChoice) -> Self {
		match choice {
			ir::ToolChoice::Auto => Self::Mode(completions::ToolChoiceOptions::Auto),
			ir::ToolChoice::Required => Self::Mode(completions::ToolChoiceOptions::Required),
			ir::ToolChoice::None => Self::Mode(completions::ToolChoiceOptions::None),
			ir::ToolChoice::Tool(name) => Self::Function(completions::NamedToolChoice {
				function: completions::FunctionName { name },
			}),
			ir::ToolChoice::Custom(_) => unreachable!("the writer refuses a custom tool choice"),
		}
	}
}

impl From<ir::Effort> for completions::ReasoningEffort {
	fn from(effort: ir::Effort) -> Self {
		match effort {
			ir::Effort::None => Self::None,
			ir::Effort::Minimal => Self::Minimal,
			ir::Effort::Low => Self::Low,
			ir::Effort::Medium => Self::Medium,
			ir::Effort::High => Self::High,
			ir::Effort::Xhigh => Self::Xhigh,
			ir::Effort::Max => Self::Max,
		}
	}
}
