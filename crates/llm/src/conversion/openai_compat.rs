#[cfg(test)]
#[path = "openai_compat_tests.rs"]
mod tests;

pub mod from_responses {
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::{AIError, json, types};

	pub struct TranslatedRequest {
		pub request: completions::Request,
		pub namespaces: crate::conversion::namespace_tools::NamespaceToolMap,
	}

	/// Translate an OpenAI Responses request into an OpenAI-compatible chat completions request.
	pub fn translate(req: &types::responses::Request) -> Result<Vec<u8>, AIError> {
		let translated = translate_request(req)?;
		serde_json::to_vec(&translated.request).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(req: &types::responses::Request) -> Result<TranslatedRequest, AIError> {
		validate_raw_web_search_tools(req)?;
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Responses, err))?;
		let namespaces =
			crate::conversion::namespace_tools::NamespaceToolMap::rewrite_request(&mut typed)?;
		Ok(TranslatedRequest {
			request: translate_internal(typed)?,
			namespaces,
		})
	}

	/// Validate raw `web_search*` tool filters and `include` fields before typed `CreateResponse`
	/// conversion, because `async_openai::types::responses::WebSearchToolFilters` only models
	/// `allowed_domains` and would otherwise silently drop `blocked_domains` or other filter
	/// restrictions.
	fn validate_raw_web_search_tools(req: &types::responses::Request) -> Result<(), AIError> {
		if req
			.rest
			.get("include")
			.and_then(serde_json::Value::as_array)
			.is_some_and(|items| {
				items
					.iter()
					.any(|v| v.as_str() == Some("web_search_call.action.sources"))
			}) {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses include 'web_search_call.action.sources' cannot be returned by Chat Completions"
			)));
		}
		if req
			.rest
			.get("tool_choice")
			.and_then(serde_json::Value::as_str)
			== Some("none")
		{
			return Ok(());
		}
		let Some(tools) = req.rest.get("tools").and_then(serde_json::Value::as_array) else {
			return Ok(());
		};
		for tool in tools {
			let is_web_search = tool
				.get("type")
				.and_then(serde_json::Value::as_str)
				.is_some_and(|t| t == "web_search" || t.starts_with("web_search_"));
			if !is_web_search {
				continue;
			}
			if let Some(filters) = tool.get("filters").and_then(serde_json::Value::as_object) {
				for (key, val) in filters {
					let non_empty = match val {
						serde_json::Value::Null => false,
						serde_json::Value::Array(arr) => !arr.is_empty(),
						_ => true,
					};
					if non_empty {
						return Err(AIError::UnsupportedConversion(agent_core::strng::new(
							format!("Responses web_search filters.{key} cannot be enforced by Chat Completions"),
						)));
					}
				}
			}
		}
		Ok(())
	}

	fn cache_breakpoint(
		breakpoint: Option<responses::PromptCacheBreakpointConfig>,
	) -> Option<completions::PromptCacheBreakpointParam> {
		breakpoint.map(|_| completions::PromptCacheBreakpointParam {
			mode: completions::PromptCacheBreakpointParamMode::Explicit,
			ttl: None,
		})
	}

	fn translate_internal(req: responses::CreateResponse) -> Result<completions::Request, AIError> {
		use responses::{
			EasyInputContent, InputContent, InputItem, InputMessage, InputParam, InputRole,
			InputTextContent, Item, MessageItem, OutputMessageContent, Role as ResponsesRole,
			TextResponseFormatConfiguration,
		};

		let mut messages: Vec<completions::RequestMessage> = Vec::new();
		let mut gemini_signatures = std::collections::HashMap::new();

		if let Some(instructions) = &req.instructions {
			messages.push(completions::RequestMessage::Developer(
				completions::RequestDeveloperMessage {
					content: completions::RequestDeveloperMessageContent::Text(instructions.clone()),
					name: None,
				},
			));
		}

		let items = match &req.input {
			InputParam::Text(text) => vec![InputItem::from(InputMessage {
				content: vec![InputContent::InputText(InputTextContent {
					text: text.clone(),
					prompt_cache_breakpoint: None,
				})],
				role: InputRole::User,
				status: None,
			})],
			InputParam::Items(items) => items.clone(),
		};

		for item in items {
			match item {
				InputItem::EasyMessage(msg) => match msg.role {
					ResponsesRole::User => {
						let content = match msg.content {
							EasyInputContent::Text(text) => completions::RequestUserMessageContent::Text(text),
							EasyInputContent::ContentList(parts) => translate_user_content(parts)?,
						};
						messages.push(completions::RequestMessage::User(
							completions::RequestUserMessage {
								content,
								name: None,
							},
						));
					},
					ResponsesRole::Assistant => {
						let content = match msg.content {
							EasyInputContent::Text(text) => {
								completions::RequestAssistantMessageContent::Text(text)
							},
							EasyInputContent::ContentList(parts) => {
								completions::RequestAssistantMessageContent::Array(
									parts
										.into_iter()
										.map(|part| {
											translate_text_content(part)
												.map(completions::RequestAssistantMessageContentPart::Text)
										})
										.collect::<Result<_, _>>()?,
								)
							},
						};
						messages.push(completions::RequestMessage::Assistant(
							completions::RequestAssistantMessage {
								content: Some(content),
								..Default::default()
							},
						));
					},
					ResponsesRole::System | ResponsesRole::Developer => {
						let content = match msg.content {
							EasyInputContent::Text(text) => {
								completions::RequestDeveloperMessageContent::Text(text)
							},
							EasyInputContent::ContentList(parts) => {
								completions::RequestDeveloperMessageContent::Array(
									parts
										.into_iter()
										.map(|part| {
											translate_text_content(part)
												.map(completions::RequestDeveloperMessageContentPart::Text)
										})
										.collect::<Result<_, _>>()?,
								)
							},
						};
						messages.push(completions::RequestMessage::Developer(
							completions::RequestDeveloperMessage {
								content,
								name: None,
							},
						));
					},
				},
				InputItem::ItemReference(_) => continue,
				InputItem::Program(_) | InputItem::ProgramOutput(_) | InputItem::CompactionTrigger(_) => {
					tracing::debug!(
						"Skipping unsupported Responses input item for OpenAI-compatible chat completions"
					);
					continue;
				},
				InputItem::Item(item) => match item {
					Item::Reasoning(reasoning) => {
						if let Some(value) = reasoning
							.encrypted_content
							.as_deref()
							.and_then(crate::conversion::GeminiThoughtSignature::decode)
						{
							gemini_signatures.insert(value.call_id, value.signature);
						}
					},
					Item::Message(msg_item) => match msg_item {
						MessageItem::Input(msg) => match msg.role {
							InputRole::User => {
								messages.push(completions::RequestMessage::User(
									completions::RequestUserMessage {
										content: translate_user_content(msg.content)?,
										name: None,
									},
								));
							},
							InputRole::System => {
								messages.push(completions::RequestMessage::System(
									completions::RequestSystemMessage {
										content: completions::RequestSystemMessageContent::Array(
											msg
												.content
												.into_iter()
												.map(|part| {
													translate_text_content(part)
														.map(completions::RequestSystemMessageContentPart::Text)
												})
												.collect::<Result<_, _>>()?,
										),
										name: None,
									},
								));
							},
							InputRole::Developer => {
								messages.push(completions::RequestMessage::Developer(
									completions::RequestDeveloperMessage {
										content: completions::RequestDeveloperMessageContent::Array(
											msg
												.content
												.into_iter()
												.map(|part| {
													translate_text_content(part)
														.map(completions::RequestDeveloperMessageContentPart::Text)
												})
												.collect::<Result<_, _>>()?,
										),
										name: None,
									},
								));
							},
						},
						MessageItem::Output(msg) => {
							let text = msg
								.content
								.iter()
								.filter_map(|c| match c {
									OutputMessageContent::OutputText(t) => Some(t.text.clone()),
									_ => None,
								})
								.collect::<Vec<_>>()
								.join("\n");

							messages.push(completions::RequestMessage::Assistant(
								completions::RequestAssistantMessage {
									content: if text.is_empty() {
										None
									} else {
										Some(completions::RequestAssistantMessageContent::Text(text))
									},
									..Default::default()
								},
							));
						},
					},
					Item::FunctionCall(call) => {
						let mut function_call = completions::MessageToolCall {
							id: call.call_id.clone(),
							function: completions::FunctionCall {
								name: call.name.clone(),
								arguments: call.arguments.clone(),
							},
							extra_content: None,
						};
						if let Some(signature) = gemini_signatures.remove(&call.call_id) {
							function_call.set_thought_signature(signature);
						}
						let tool_call = completions::MessageToolCalls::Function(function_call);
						if let Some(completions::RequestMessage::Assistant(message)) = messages.last_mut()
							&& let Some(tool_calls) = &mut message.tool_calls
						{
							tool_calls.push(tool_call);
						} else {
							messages.push(completions::RequestMessage::Assistant(
								completions::RequestAssistantMessage {
									tool_calls: Some(vec![tool_call]),
									..Default::default()
								},
							));
						}
					},
					Item::FunctionCallOutput(output) => {
						let Some(call_id) = output.call_id.filter(|call_id| !call_id.is_empty()) else {
							continue;
						};
						let output_text = match output.output {
							responses::FunctionCallOutput::Text(text) => text,
							responses::FunctionCallOutput::Content(parts) => parts
								.iter()
								.filter_map(|part| match part {
									InputContent::InputText(t) => Some(t.text.clone()),
									_ => None,
								})
								.collect::<Vec<_>>()
								.join("\n"),
						};
						messages.push(completions::RequestMessage::Tool(
							completions::RequestToolMessage {
								content: completions::RequestToolMessageContent::Text(output_text),
								tool_call_id: call_id,
							},
						));
					},
					Item::CustomToolCall(call) => {
						let arguments = serde_json::to_string(&call.input).unwrap_or_else(|_| "{}".to_string());
						let tool_call = completions::MessageToolCalls::Function(completions::MessageToolCall {
							id: call.call_id.clone(),
							function: completions::FunctionCall {
								name: call.name.clone(),
								arguments,
							},
							extra_content: None,
						});
						if let Some(completions::RequestMessage::Assistant(message)) = messages.last_mut()
							&& let Some(tool_calls) = &mut message.tool_calls
						{
							tool_calls.push(tool_call);
						} else {
							messages.push(completions::RequestMessage::Assistant(
								completions::RequestAssistantMessage {
									tool_calls: Some(vec![tool_call]),
									..Default::default()
								},
							));
						}
					},
					Item::CustomToolCallOutput(output) => {
						let text = match &output.output {
							responses::CustomToolCallOutputOutput::Text(t) => t.clone(),
							_ => continue,
						};
						messages.push(completions::RequestMessage::Tool(
							completions::RequestToolMessage {
								content: completions::RequestToolMessageContent::Text(text),
								tool_call_id: output.call_id.clone(),
							},
						));
					},
					_ => continue,
				},
			}
		}

		let tool_choice_is_none = matches!(
			req.tool_choice.as_ref(),
			Some(responses::ToolChoiceParam::Option(
				responses::ToolChoiceOptions::None
			))
		);
		if tool_choice_is_none && req.model.as_deref().is_some_and(|m| m.contains("-search")) {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses tool_choice='none' cannot disable web search on always-search Chat models"
			)));
		}
		let mut web_search_options: Option<completions::WebSearchOptions> = None;
		let tools: Option<Vec<completions::Tool>> = match req.tools.as_ref() {
			Some(tools) => {
				let mut mapped = Vec::new();
				for tool in tools {
					match tool {
						responses::Tool::Function(func) => {
							mapped.push(completions::Tool::Function(completions::FunctionTool {
								function: completions::FunctionObject {
									name: func.name.clone(),
									description: func.description.clone(),
									parameters: func.parameters.clone(),
									strict: func.strict,
								},
							}));
						},
						responses::Tool::WebSearch(ws)
						| responses::Tool::WebSearch20250826(ws)
						| responses::Tool::WebSearchPreview(ws)
						| responses::Tool::WebSearchPreview20250311(ws) => {
							// When tool_choice is "none", omit web_search_options so the Chat
							// Completions backend cannot run a hosted web search.
							if tool_choice_is_none {
								continue;
							}
							if web_search_options.is_some() {
								return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
									"Chat Completions supports at most one web_search tool"
								)));
							}
							web_search_options = Some(translate_web_search_tool(ws)?);
						},
						_ => {},
					}
				}
				(!mapped.is_empty()).then_some(mapped)
			},
			None => None,
		};

		let parallel_tool_calls = tools.as_ref().and(req.parallel_tool_calls);
		let tool_choice = match req.tool_choice.as_ref() {
			Some(tc) => {
				use responses::{ToolChoiceFunction, ToolChoiceOptions, ToolChoiceParam};
				match tc {
					ToolChoiceParam::Option(ToolChoiceOptions::Required) if web_search_options.is_some() => {
						return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
							"Responses tool_choice='required' with web_search cannot be represented in Chat Completions"
						)));
					},
					ToolChoiceParam::BuiltIn(
						async_openai::types::responses::ToolChoiceTypes::WebSearchPreview
						| async_openai::types::responses::ToolChoiceTypes::WebSearchPreview20250311,
					) => {
						return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
							"Responses built-in web_search tool_choice cannot be forced in Chat Completions"
						)));
					},
					ToolChoiceParam::AllowedTools(_) if web_search_options.is_some() => {
						return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
							"Responses tool_choice 'allowed_tools' cannot be enforced alongside web_search in Chat Completions"
						)));
					},
					// OpenAI Chat Completions rejects `tool_choice` when `tools` is omitted.
					_ if tools.is_none() => None,
					ToolChoiceParam::Option(ToolChoiceOptions::Auto) => Some(
						completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Auto),
					),
					ToolChoiceParam::Option(ToolChoiceOptions::Required) => Some(
						completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::Required),
					),
					ToolChoiceParam::Option(ToolChoiceOptions::None) => Some(
						completions::ToolChoiceOption::Mode(completions::ToolChoiceOptions::None),
					),
					ToolChoiceParam::Function(ToolChoiceFunction { name }) => Some(
						completions::ToolChoiceOption::Function(completions::NamedToolChoice {
							function: completions::FunctionName { name: name.clone() },
						}),
					),
					ToolChoiceParam::BuiltIn(_)
					| ToolChoiceParam::AllowedTools(_)
					| ToolChoiceParam::Mcp(_)
					| ToolChoiceParam::Custom(_)
					| ToolChoiceParam::ProgrammaticToolCalling
					| ToolChoiceParam::ApplyPatch
					| ToolChoiceParam::Shell => {
						tracing::warn!(
							"Unsupported tool choice for OpenAI-compatible chat completions: {:?}",
							tc
						);
						None
					},
				}
			},
			None => None,
		};

		let reasoning_effort = req.reasoning.as_ref().and_then(|r| {
			r.effort.as_ref().and_then(|e| match e {
				responses::ReasoningEffort::Minimal => Some(completions::ReasoningEffort::Minimal),
				responses::ReasoningEffort::Low => Some(completions::ReasoningEffort::Low),
				responses::ReasoningEffort::Medium => Some(completions::ReasoningEffort::Medium),
				responses::ReasoningEffort::High => Some(completions::ReasoningEffort::High),
				responses::ReasoningEffort::Xhigh => Some(completions::ReasoningEffort::Xhigh),
				responses::ReasoningEffort::Max => Some(completions::ReasoningEffort::Max),
				responses::ReasoningEffort::None => None,
			})
		});

		let response_format = req.text.as_ref().and_then(|text| match &text.format {
			TextResponseFormatConfiguration::JsonSchema(json_schema) => {
				Some(completions::ResponseFormat::JsonSchema {
					json_schema: completions::ResponseFormatJsonSchema {
						description: json_schema.description.clone(),
						name: json_schema.name.clone(),
						schema: json_schema.schema.clone(),
						strict: json_schema.strict,
					},
				})
			},
			TextResponseFormatConfiguration::JsonObject => Some(completions::ResponseFormat::JsonObject),
			TextResponseFormatConfiguration::Text => None,
		});

		let stream = req.stream.unwrap_or(false);
		let stream_options = if stream {
			Some(completions::StreamOptions {
				include_usage: Some(true),
				include_obfuscation: None,
			})
		} else {
			None
		};

		#[allow(deprecated)]
		Ok(completions::Request {
			messages,
			tools,
			tool_choice,
			stream_options,
			reasoning_effort,
			response_format,
			stream: Some(stream),
			model: req.model.clone(),
			moderation: None,
			temperature: req.temperature,
			top_p: req.top_p,
			max_completion_tokens: req.max_output_tokens,
			parallel_tool_calls,
			vendor_extensions: completions::RequestVendorExtensions::default(),
			max_tokens: None,
			stop: None,
			user: None,
			frequency_penalty: None,
			presence_penalty: None,
			seed: None,
			store: None,
			metadata: None,
			logit_bias: None,
			logprobs: None,
			top_logprobs: None,
			n: None,
			modalities: None,
			prediction: None,
			audio: None,
			function_call: None,
			functions: None,
			service_tier: None,
			web_search_options,
		})
	}

	fn translate_web_search_tool(
		ws: &async_openai::types::responses::WebSearchTool,
	) -> Result<completions::WebSearchOptions, AIError> {
		if ws.external_web_access == Some(false) {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses web_search external_web_access=false cannot be enforced by Chat Completions"
			)));
		}
		if ws
			.filters
			.as_ref()
			.and_then(|f| f.allowed_domains.as_deref())
			.is_some_and(|d| !d.is_empty())
		{
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses web_search filters.allowed_domains cannot be enforced by Chat Completions"
			)));
		}
		if ws
			.search_content_types
			.as_deref()
			.is_some_and(|t| !t.is_empty())
		{
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses web_search search_content_types cannot be enforced by Chat Completions"
			)));
		}
		let search_context_size = ws.search_context_size.map(|size| match size {
			responses::WebSearchToolSearchContextSize::Low => completions::WebSearchContextSize::Low,
			responses::WebSearchToolSearchContextSize::Medium => {
				completions::WebSearchContextSize::Medium
			},
			responses::WebSearchToolSearchContextSize::High => completions::WebSearchContextSize::High,
		});
		let user_location = ws
			.user_location
			.as_ref()
			.map(|loc| completions::WebSearchUserLocation {
				r#type: completions::WebSearchUserLocationType::Approximate,
				approximate: completions::WebSearchLocation {
					country: loc.country.clone(),
					region: loc.region.clone(),
					city: loc.city.clone(),
					timezone: loc.timezone.clone(),
				},
			});
		Ok(completions::WebSearchOptions {
			search_context_size,
			user_location,
			max_uses: None,
			allowed_domains: None,
			blocked_domains: None,
		})
	}

	fn translate_user_content(
		content: Vec<responses::InputContent>,
	) -> Result<completions::RequestUserMessageContent, AIError> {
		use completions::RequestUserMessageContentPart;

		let mut parts = Vec::with_capacity(content.len());
		for part in content {
			parts.push(match part {
				responses::InputContent::InputText(text) => {
					RequestUserMessageContentPart::Text(completions::RequestMessageContentPartText {
						text: text.text,
						prompt_cache_breakpoint: cache_breakpoint(text.prompt_cache_breakpoint),
					})
				},
				responses::InputContent::InputImage(image) => {
					let url = image
						.image_url
						.filter(|url| !url.is_empty())
						.ok_or_else(|| {
							AIError::UnsupportedConversion(agent_core::strng::literal!(
								"Responses input_image requires image_url for Chat Completions"
							))
						})?;
					RequestUserMessageContentPart::ImageUrl(completions::RequestMessageContentPartImage {
						image_url: completions::ImageUrl {
							url,
							detail: Some(image.detail),
						},
						prompt_cache_breakpoint: cache_breakpoint(image.prompt_cache_breakpoint),
					})
				},
				responses::InputContent::InputFile(file) => {
					let file_data = file
						.file_data
						.filter(|data| !data.is_empty())
						.or_else(|| file.file_url.filter(|url| url.starts_with("data:")));
					let file_id = file.file_id.filter(|id| !id.is_empty());
					if file_data.is_none() && file_id.is_none() {
						return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
							"Responses input_file requires file_data, file_id, or a data URL in file_url for Chat Completions"
						)));
					}
					RequestUserMessageContentPart::File(completions::RequestMessageContentPartFile {
						file: completions::FileObject {
							file_data,
							file_id,
							filename: file.filename,
						},
						prompt_cache_breakpoint: cache_breakpoint(file.prompt_cache_breakpoint),
					})
				},
			});
		}
		Ok(completions::RequestUserMessageContent::Array(parts))
	}

	fn translate_text_content(
		part: responses::InputContent,
	) -> Result<completions::RequestMessageContentPartText, AIError> {
		match part {
			responses::InputContent::InputText(text) => Ok(completions::RequestMessageContentPartText {
				text: text.text,
				prompt_cache_breakpoint: cache_breakpoint(text.prompt_cache_breakpoint),
			}),
			responses::InputContent::InputImage(_) | responses::InputContent::InputFile(_) => {
				Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
					"Chat Completions accepts Responses image and file inputs only in user messages"
				)))
			},
		}
	}
}

pub mod to_responses {
	use std::collections::HashMap;
	use std::time::Instant;

	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use rand::RngExt;
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::parse::sse::SseJsonEvent;
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, parse, types};

	type LoggedToolCall = (Option<String>, Option<String>, String);
	type LoggedToolCalls = HashMap<u32, LoggedToolCall>;

	/// Translate an OpenAI-compatible chat completions response into an OpenAI Responses response.
	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		namespaces: Option<&crate::conversion::namespace_tools::NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let tool_calls = types::completions::typed_tool_calls(&resp);
		let mut typed = translate_response_internal(resp, model);
		if let Some(namespaces) = namespaces {
			namespaces.restore_response(&mut typed);
		}
		let passthrough =
			json::convert::<_, types::responses::Response>(&typed).map_err(AIError::ResponseParsing)?;
		let finish_reason = Some(strng::new(&passthrough.status));
		Ok(Box::new(super::super::ProviderResponse {
			response: passthrough,
			usage: None,
			id,
			finish_reasons,
			tool_calls: ToolCallSource::Provider {
				tool_calls,
				finish_reason,
			},
		}))
	}

	// `async_openai::types::responses::UrlCitationBody` has private fields, so construct
	// `responses::Annotation::UrlCitation` through serde_json.
	fn translate_annotations(
		annotations: Option<&[completions::Annotation]>,
	) -> Vec<responses::Annotation> {
		annotations
			.into_iter()
			.flatten()
			.filter_map(|ann| match ann {
				completions::Annotation::UrlCitation { url_citation } => {
					match serde_json::from_value(serde_json::json!({
						"type": "url_citation",
						"url": url_citation.url,
						"title": url_citation.title,
						"start_index": url_citation.start_index,
						"end_index": url_citation.end_index,
					})) {
						Ok(ann) => Some(ann),
						Err(err) => {
							tracing::debug!(error = %err, "skipping url_citation annotation that failed to convert to Responses format");
							None
						},
					}
				},
			})
			.collect()
	}

	fn translate_response_internal(resp: completions::Response, model: &str) -> responses::Response {
		let response_id = format!("resp_{:016x}", rand::rng().random::<u64>());
		let response_builder = types::responses::ResponseBuilder::new(response_id, model.to_string());

		let choice = resp.choices.into_iter().next();

		let mut outputs: Vec<responses::OutputItem> = Vec::new();
		let mut text_parts: Vec<responses::OutputMessageContent> = Vec::new();
		let mut tool_calls: Vec<responses::OutputItem> = Vec::new();

		if let Some(choice) = &choice {
			if let Some(text) = choice.message.reasoning() {
				outputs.push(responses::OutputItem::Reasoning(responses::ReasoningItem {
					id: Some(format!("rs_{:016x}", rand::rng().random::<u64>())),
					summary: vec![],
					content: Some(vec![responses::ReasoningItemContent::ReasoningText(
						responses::ReasoningTextContent {
							text: text.to_string(),
						},
					)]),
					encrypted_content: None,
					status: Some(responses::OutputStatus::Completed),
				}));
			}
			if let Some(content) = &choice.message.content {
				text_parts.push(responses::OutputMessageContent::OutputText(
					responses::OutputTextContent {
						annotations: translate_annotations(choice.message.annotations.as_deref()),
						logprobs: None,
						text: content.clone(),
					},
				));
			}

			if let Some(tcs) = &choice.message.tool_calls {
				for tc in tcs {
					match tc {
						completions::MessageToolCalls::Function(f) => {
							if let Some(signature) = f.thought_signature() {
								tool_calls.push(responses::OutputItem::Reasoning(responses::ReasoningItem {
									id: Some(format!("rs_{:016x}", rand::rng().random::<u64>())),
									summary: vec![],
									content: None,
									encrypted_content: Some(crate::conversion::GeminiThoughtSignature::encode(
										&f.id, signature,
									)),
									status: Some(responses::OutputStatus::Completed),
								}));
							}
							tool_calls.push(responses::OutputItem::FunctionCall(
								responses::FunctionToolCall {
									arguments: f.function.arguments.clone(),
									call_id: f.id.clone(),
									name: f.function.name.clone(),
									caller: None,
									id: Some(f.id.clone()),
									status: Some(responses::OutputStatus::Completed),
									namespace: None,
									r#async: None,
								},
							));
						},
						completions::MessageToolCalls::Custom(_) => {},
					}
				}
			}
		}

		if !text_parts.is_empty() {
			outputs.push(responses::OutputItem::Message(responses::OutputMessage {
				id: format!("msg_{:016x}", rand::rng().random::<u64>()),
				role: responses::AssistantRole::Assistant,
				phase: None,
				content: text_parts,
				status: responses::OutputStatus::Completed,
			}));
		}
		outputs.extend(tool_calls);

		let finish_reason = choice.as_ref().and_then(|c| c.finish_reason.as_ref());

		let status = match finish_reason {
			Some(completions::FinishReason::Stop) | None => responses::Status::Completed,
			Some(completions::FinishReason::Length) => responses::Status::Incomplete,
			Some(completions::FinishReason::ToolCalls)
			| Some(completions::FinishReason::FunctionCall) => responses::Status::Completed,
			Some(completions::FinishReason::ContentFilter) => responses::Status::Failed,
		};

		let incomplete_details = match finish_reason {
			Some(completions::FinishReason::Length) => Some(responses::IncompleteDetails {
				reason: "max_tokens".to_string(),
			}),
			_ => None,
		};

		let error = match finish_reason {
			Some(completions::FinishReason::ContentFilter) => Some(responses::ResponseError {
				code: responses::ResponseErrorCode::Other("content_filter".to_string()),
				message: "Content filtered".to_string(),
				misalignment: None,
				param: None,
				r#type: None,
			}),
			_ => None,
		};

		let usage = resp.usage.map(|u| responses::ResponseUsage {
			input_tokens: u.prompt_tokens,
			output_tokens: u.output_tokens(),
			total_tokens: u.total_tokens,
			input_tokens_details: responses::InputTokenDetails {
				cached_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cached_tokens)
					.unwrap_or(0) as u32,
				cache_write_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens)
					.map(|tokens| tokens as i64),
				cache_write_tokens_details: None,
			},
			output_tokens_details: responses::OutputTokenDetails {
				reasoning_tokens: u
					.completion_tokens_details
					.as_ref()
					.and_then(|d| d.reasoning_tokens)
					.unwrap_or(0) as u32,
			},
		});

		let mut response = response_builder.response(status, usage, error, incomplete_details);
		response.output = outputs;
		response
	}

	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		use responses::{
			FunctionToolCall, OutputItem, OutputStatus, ReasoningItem,
			ResponseFunctionCallArgumentsDeltaEvent, ResponseOutputItemAddedEvent,
			ResponseReasoningTextDeltaEvent, ResponseStreamEvent, ResponseTextDeltaEvent,
		};

		let mut last_token_at: Option<Instant> = None;
		let mut sent_created = false;
		let mut sent_content_part = false;
		let mut flushed = false;

		let mut sequence_number: u64 = 0;
		let response_id = format!("resp_{:016x}", rand::rng().random::<u64>());
		let message_item_id = format!("msg_{:016x}", rand::rng().random::<u64>());
		let mut response_builder: Option<types::responses::ResponseBuilder> = None;

		// Output indexes follow arrival order. The message opens lazily so reasoning, which streams
		// first, takes index 0 as it does in the Responses API.
		let mut next_output_index: u32 = 0;
		let mut message_output_index: Option<u32> = None;
		// (item_id, output_index, text)
		let mut reasoning: Option<(String, u32, String)> = None;
		let mut tool_calls: HashMap<u32, (String, String, String, u32)> = HashMap::new();
		// Gemini thought signatures, each as a finished reasoning item: (output_index, item).
		let mut signature_items: Vec<(u32, OutputItem)> = Vec::new();
		let mut logged_tool_calls: Option<LoggedToolCalls> = log_content.tool_calls.then(HashMap::new);
		let mut completion = log_content.completion.then(String::new);
		// The full text, for `output_text.done` and the finished items: clients
		// (the SDKs' `get_final_response()`) read those, not the deltas.
		let mut text = String::new();
		let mut annotations: Vec<responses::Annotation> = Vec::new();
		let mut pending_stop_reason: Option<completions::FinishReason> = None;
		let mut pending_usage: Option<completions::Usage> = None;

		parse::sse::json_transform_multi::<completions::StreamResponse, ResponseStreamEvent, _>(
			b,
			buffer_limit,
			move |evt| {
				let mut events: Vec<(&'static str, ResponseStreamEvent)> = Vec::new();

				match evt {
					SseJsonEvent::Eof | SseJsonEvent::Error => return events,
					SseJsonEvent::Done => {
						// Fall through to namespace restoration for the terminal events too.
						if !flushed {
							flushed = true;
							let response_builder = response_builder.get_or_insert_with(|| {
								types::responses::ResponseBuilder::new(response_id.clone(), String::new())
							});
							flush_end(
								&mut events,
								&mut sequence_number,
								&mut tool_calls,
								&mut signature_items,
								&mut reasoning,
								&mut pending_stop_reason,
								&mut pending_usage,
								&message_item_id,
								&mut message_output_index,
								&mut next_output_index,
								&sent_content_part,
								&text,
								&annotations,
								&log,
								response_builder,
								&mut completion,
								&mut logged_tool_calls,
							);
						}
					},
					SseJsonEvent::Data(Err(e)) => {
						tracing::warn!(
							"Failed to parse OpenAI-compatible stream response during translation: {}",
							e
						);
						return events;
					},
					SseJsonEvent::Data(Ok(chunk)) => {
						if !sent_created {
							sent_created = true;
							let response_builder = response_builder.insert(
								types::responses::ResponseBuilder::new(response_id.clone(), chunk.model.clone()),
							);

							sequence_number += 1;
							events.push(("event", response_builder.created_event(sequence_number)));

							// `response.in_progress` follows `response.created` in the API's event order.
							sequence_number += 1;
							events.push((
								"event",
								ResponseStreamEvent::ResponseInProgress(responses::ResponseInProgressEvent {
									sequence_number,
									response: response_builder.response(
										responses::Status::InProgress,
										None,
										None,
										None,
									),
								}),
							));

							log.update(|r| {
								r.response.provider_model = Some(strng::new(&chunk.model));
								r.response.response_id = Some(strng::new(&chunk.id));
								if let Some(st) = &chunk.service_tier {
									r.response.service_tier = Some(strng::new(st));
								}
							});
						}

						if let Some(usage) = chunk.usage {
							pending_usage = Some(usage);
						}

						if let Some(choice) = chunk.choices.first() {
							if let Some(delta) = choice.delta.reasoning() {
								let (item_id, output_index, reasoning_text) = reasoning.get_or_insert_with(|| {
									let item_id = format!("rs_{:016x}", rand::rng().random::<u64>());
									let output_index = next_output_index;
									next_output_index += 1;
									sequence_number += 1;
									events.push((
										"event",
										ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
											sequence_number,
											output_index,
											item: OutputItem::Reasoning(ReasoningItem {
												id: Some(item_id.clone()),
												summary: vec![],
												content: None,
												encrypted_content: None,
												status: Some(OutputStatus::InProgress),
											}),
										}),
									));
									(item_id, output_index, String::new())
								});
								reasoning_text.push_str(delta);

								record_token(&mut last_token_at, &log);

								sequence_number += 1;
								events.push((
									"event",
									ResponseStreamEvent::ResponseReasoningTextDelta(
										ResponseReasoningTextDeltaEvent {
											sequence_number,
											item_id: item_id.clone(),
											output_index: *output_index,
											content_index: 0,
											delta: delta.to_string(),
										},
									),
								));
							}

							if let Some(content) = choice.delta.content.as_ref().filter(|c| !c.is_empty()) {
								if let Some(completion) = completion.as_mut() {
									completion.push_str(content);
								}
								text.push_str(content);
								let message_output_index = open_message(
									&mut events,
									&mut sequence_number,
									&mut message_output_index,
									&mut next_output_index,
									&message_item_id,
								);
								open_content_part(
									&mut events,
									&mut sequence_number,
									&mut sent_content_part,
									message_output_index,
									&message_item_id,
								);

								record_token(&mut last_token_at, &log);

								sequence_number += 1;
								events.push((
									"event",
									ResponseStreamEvent::ResponseOutputTextDelta(ResponseTextDeltaEvent {
										sequence_number,
										item_id: message_item_id.clone(),
										output_index: message_output_index,
										content_index: 0,
										delta: content.clone(),
										logprobs: None,
									}),
								));
							}

							if !flushed && let Some(delta_annotations) = choice.delta.annotations.as_deref() {
								let translated = translate_annotations(Some(delta_annotations));
								if !translated.is_empty() {
									let message_output_index = open_message(
										&mut events,
										&mut sequence_number,
										&mut message_output_index,
										&mut next_output_index,
										&message_item_id,
									);
									open_content_part(
										&mut events,
										&mut sequence_number,
										&mut sent_content_part,
										message_output_index,
										&message_item_id,
									);
									for ann in translated {
										let annotation_index = annotations.len() as u32;
										annotations.push(ann.clone());
										sequence_number += 1;
										events.push((
											"event",
											ResponseStreamEvent::ResponseOutputTextAnnotationAdded(
												responses::ResponseOutputTextAnnotationAddedEvent {
													sequence_number,
													output_index: message_output_index,
													content_index: 0,
													annotation_index,
													item_id: message_item_id.clone(),
													annotation: Some(ann),
												},
											),
										));
									}
								}
							}

							if let Some(tcs) = &choice.delta.tool_calls {
								// The message keeps its place ahead of the tool calls.
								open_message(
									&mut events,
									&mut sequence_number,
									&mut message_output_index,
									&mut next_output_index,
									&message_item_id,
								);
								for tc in tcs {
									let tool_index = tc.index;
									if let Some(logged_tool_calls) = logged_tool_calls.as_mut() {
										let logged_entry = logged_tool_calls.entry(tool_index).or_default();
										if let Some(id) = &tc.id {
											logged_entry.0 = Some(id.clone());
										}
										if let Some(function) = &tc.function {
											if let Some(name) = &function.name {
												logged_entry.1 = Some(name.clone());
											}
											if let Some(args) = &function.arguments {
												logged_entry.2.push_str(args);
											}
										}
									}

									let is_new = !tool_calls.contains_key(&tool_index);

									let entry = tool_calls.entry(tool_index).or_insert_with(|| {
										let item_id = format!("call_{:016x}", rand::rng().random::<u64>());
										if let Some(signature) = tc.thought_signature() {
											let output_index = next_output_index;
											next_output_index += 1;
											let reasoning_id = format!("rs_{:016x}", rand::rng().random::<u64>());
											let item = |status| {
												OutputItem::Reasoning(ReasoningItem {
													id: Some(reasoning_id.clone()),
													summary: vec![],
													content: None,
													encrypted_content: Some(
														crate::conversion::GeminiThoughtSignature::encode(&item_id, signature),
													),
													status: Some(status),
												})
											};
											sequence_number += 1;
											events.push((
												"event",
												ResponseStreamEvent::ResponseOutputItemAdded(
													ResponseOutputItemAddedEvent {
														sequence_number,
														output_index,
														item: item(OutputStatus::InProgress),
													},
												),
											));
											let done = item(OutputStatus::Completed);
											sequence_number += 1;
											events.push((
												"event",
												ResponseStreamEvent::ResponseOutputItemDone(
													responses::ResponseOutputItemDoneEvent {
														sequence_number,
														output_index,
														item: done.clone(),
													},
												),
											));
											signature_items.push((output_index, done));
										}
										let output_index = next_output_index;
										next_output_index += 1;
										(item_id, String::new(), String::new(), output_index)
									});

									if let Some(function) = &tc.function {
										if let Some(name) = &function.name {
											entry.1 = name.clone();
										}
										if let Some(args) = &function.arguments {
											entry.2.push_str(args);
										}
									}

									if is_new {
										record_token(&mut last_token_at, &log);

										sequence_number += 1;
										events.push((
											"event",
											ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
												sequence_number,
												output_index: entry.3,
												item: OutputItem::FunctionCall(FunctionToolCall {
													arguments: String::new(),
													call_id: entry.0.clone(),
													namespace: None,
													name: entry.1.clone(),
													caller: None,
													id: Some(entry.0.clone()),
													status: Some(OutputStatus::InProgress),
													r#async: None,
												}),
											}),
										));
									}

									if let Some(function) = &tc.function
										&& let Some(args) = &function.arguments
										&& !args.is_empty()
									{
										sequence_number += 1;
										events.push((
											"event",
											ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
												ResponseFunctionCallArgumentsDeltaEvent {
													sequence_number,
													item_id: entry.0.clone(),
													output_index: entry.3,
													delta: args.clone(),
												},
											),
										));
									}
								}
							}

							if let Some(reason) = &choice.finish_reason {
								pending_stop_reason = Some(*reason);
								if let Some(reason) = crate::types::serialize_str(reason) {
									log.update(|r| {
										r.response
											.set_finish_reason(choice.index as usize, reason.clone())
									});
								}
							}
						}

						if !flushed && pending_stop_reason.is_some() && pending_usage.is_some() {
							flushed = true;
							let response_builder = response_builder
								.as_ref()
								.expect("response builder is set after the first chunk");
							flush_end(
								&mut events,
								&mut sequence_number,
								&mut tool_calls,
								&mut signature_items,
								&mut reasoning,
								&mut pending_stop_reason,
								&mut pending_usage,
								&message_item_id,
								&mut message_output_index,
								&mut next_output_index,
								&sent_content_part,
								&text,
								&annotations,
								&log,
								response_builder,
								&mut completion,
								&mut logged_tool_calls,
							);
						}
					},
				}

				if let Some(namespaces) = &namespaces {
					for (_, event) in &mut events {
						namespaces.restore_event(event);
					}
				}
				events
			},
		)
	}

	/// Records the first token time, or the gap since the previous token.
	fn record_token(last_token_at: &mut Option<Instant>, log: &StreamingUsageGuard) {
		let now = Instant::now();
		match last_token_at.replace(now) {
			None => log.update(|r| r.response.first_token = Some(now)),
			Some(prev) => {
				let gap = now.duration_since(prev);
				log.update(|r| r.response.inter_chunk_latencies.record(gap));
			},
		}
	}

	/// Emits `content_part.added` once when the message's output_text part first opens.
	fn open_content_part(
		events: &mut Vec<(&'static str, responses::ResponseStreamEvent)>,
		sequence_number: &mut u64,
		sent_content_part: &mut bool,
		message_output_index: u32,
		message_item_id: &str,
	) {
		if *sent_content_part {
			return;
		}
		*sent_content_part = true;
		*sequence_number += 1;
		events.push((
			"event",
			responses::ResponseStreamEvent::ResponseContentPartAdded(
				responses::ResponseContentPartAddedEvent {
					sequence_number: *sequence_number,
					item_id: message_item_id.to_string(),
					output_index: message_output_index,
					content_index: 0,
					part: responses::OutputContent::OutputText(responses::OutputTextContent {
						text: String::new(),
						annotations: Vec::new(),
						logprobs: None,
					}),
				},
			),
		));
	}

	/// Emits the message's `output_item.added` the first time it is needed and returns its index.
	fn open_message(
		events: &mut Vec<(&'static str, responses::ResponseStreamEvent)>,
		sequence_number: &mut u64,
		message_output_index: &mut Option<u32>,
		next_output_index: &mut u32,
		message_item_id: &str,
	) -> u32 {
		*message_output_index.get_or_insert_with(|| {
			let output_index = *next_output_index;
			*next_output_index += 1;
			*sequence_number += 1;
			events.push((
				"event",
				responses::ResponseStreamEvent::ResponseOutputItemAdded(
					responses::ResponseOutputItemAddedEvent {
						sequence_number: *sequence_number,
						output_index,
						item: responses::OutputItem::Message(responses::OutputMessage {
							content: Vec::new(),
							id: message_item_id.to_string(),
							role: responses::AssistantRole::Assistant,
							phase: None,
							status: responses::OutputStatus::InProgress,
						}),
					},
				),
			));
			output_index
		})
	}

	#[allow(clippy::too_many_arguments)]
	fn flush_end(
		events: &mut Vec<(&'static str, responses::ResponseStreamEvent)>,
		sequence_number: &mut u64,
		tool_calls: &mut HashMap<u32, (String, String, String, u32)>,
		signature_items: &mut Vec<(u32, responses::OutputItem)>,
		reasoning: &mut Option<(String, u32, String)>,
		pending_stop_reason: &mut Option<completions::FinishReason>,
		pending_usage: &mut Option<completions::Usage>,
		message_item_id: &str,
		message_output_index: &mut Option<u32>,
		next_output_index: &mut u32,
		sent_content_part: &bool,
		text: &str,
		annotations: &[responses::Annotation],
		log: &StreamingUsageGuard,
		response_builder: &types::responses::ResponseBuilder,
		completion: &mut Option<String>,
		logged_tool_calls: &mut Option<LoggedToolCalls>,
	) {
		use responses::{
			AssistantRole, FunctionToolCall, IncompleteDetails, InputTokenDetails, OutputContent,
			OutputItem, OutputMessage, OutputMessageContent, OutputStatus, OutputTextContent,
			OutputTokenDetails, ReasoningItem, ReasoningItemContent, ReasoningTextContent,
			ResponseContentPartDoneEvent, ResponseError, ResponseFunctionCallArgumentsDoneEvent,
			ResponseOutputItemDoneEvent, ResponseReasoningTextDoneEvent, ResponseStreamEvent,
			ResponseTextDoneEvent, ResponseUsage,
		};

		let stop_reason = pending_stop_reason.take();
		let usage = pending_usage.take();
		let response_status = match stop_reason.as_ref() {
			Some(completions::FinishReason::Stop)
			| Some(completions::FinishReason::ToolCalls)
			| Some(completions::FinishReason::FunctionCall)
			| None => responses::Status::Completed,
			Some(completions::FinishReason::Length) => responses::Status::Incomplete,
			Some(completions::FinishReason::ContentFilter) => responses::Status::Failed,
		};
		let finish_reason = crate::types::serialize_str(&response_status);
		let tool_parts = logged_tool_calls.as_mut().and_then(|logged_tool_calls| {
			crate::conversion::completions::finalize_streaming_tool_calls(
				logged_tool_calls
					.drain()
					.map(|(idx, (id, name, arguments))| (idx, id, name, arguments)),
			)
		});
		let mut tool_parts = tool_parts;
		let mut finish_reason = finish_reason;
		log.update(|r| {
			if let Some(completion) = completion.take() {
				r.response.completion = Some(vec![completion]);
			}
			crate::conversion::completions::build_output_messages(
				&mut r.response,
				tool_parts.take(),
				finish_reason.take(),
			);
		});

		// Finished items, sorted into output order below — what `response.completed` carries.
		let mut output: Vec<(u32, OutputItem)> = std::mem::take(signature_items);

		if let Some((item_id, output_index, text)) = reasoning.take() {
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseReasoningTextDone(ResponseReasoningTextDoneEvent {
					sequence_number: *sequence_number,
					item_id: item_id.clone(),
					output_index,
					content_index: 0,
					text: text.clone(),
				}),
			));
			let item = OutputItem::Reasoning(ReasoningItem {
				id: Some(item_id),
				summary: vec![],
				content: Some(vec![ReasoningItemContent::ReasoningText(
					ReasoningTextContent { text },
				)]),
				encrypted_content: None,
				status: Some(OutputStatus::Completed),
			});
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
					sequence_number: *sequence_number,
					output_index,
					item: item.clone(),
				}),
			));
			output.push((output_index, item));
		}

		let message_output_index = open_message(
			events,
			sequence_number,
			message_output_index,
			next_output_index,
			message_item_id,
		);

		let mut sorted_tools: Vec<_> = tool_calls.drain().collect();
		sorted_tools.sort_by_key(|(_, (_, _, _, output_index))| *output_index);

		for (_, (item_id, name, buffer, output_index)) in sorted_tools {
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseFunctionCallArgumentsDone(
					ResponseFunctionCallArgumentsDoneEvent {
						sequence_number: *sequence_number,
						output_index,
						name: Some(name.clone()),
						item_id: item_id.clone(),
						arguments: buffer.clone(),
					},
				),
			));

			let item = OutputItem::FunctionCall(FunctionToolCall {
				arguments: buffer,
				call_id: item_id.clone(),
				namespace: None,
				name,
				caller: None,
				id: Some(item_id),
				status: Some(OutputStatus::Completed),
				r#async: None,
			});
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
					sequence_number: *sequence_number,
					output_index,
					item: item.clone(),
				}),
			));
			output.push((output_index, item));
		}

		let mut content = Vec::new();
		if *sent_content_part {
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseOutputTextDone(ResponseTextDoneEvent {
					sequence_number: *sequence_number,
					item_id: message_item_id.to_string(),
					output_index: message_output_index,
					content_index: 0,
					text: text.to_string(),
					logprobs: None,
				}),
			));
			*sequence_number += 1;
			events.push((
				"event",
				ResponseStreamEvent::ResponseContentPartDone(ResponseContentPartDoneEvent {
					sequence_number: *sequence_number,
					item_id: message_item_id.to_string(),
					output_index: message_output_index,
					content_index: 0,
					part: OutputContent::OutputText(OutputTextContent {
						annotations: annotations.to_vec(),
						logprobs: None,
						text: text.to_string(),
					}),
				}),
			));
			content.push(OutputMessageContent::OutputText(OutputTextContent {
				annotations: annotations.to_vec(),
				logprobs: None,
				text: text.to_string(),
			}));
		}

		let message = OutputItem::Message(OutputMessage {
			content,
			id: message_item_id.to_string(),
			role: AssistantRole::Assistant,
			phase: None,
			status: OutputStatus::Completed,
		});
		*sequence_number += 1;
		events.push((
			"event",
			ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
				sequence_number: *sequence_number,
				output_index: message_output_index,
				item: message.clone(),
			}),
		));
		output.push((message_output_index, message));
		output.sort_by_key(|(output_index, _)| *output_index);
		let output: Vec<OutputItem> = output.into_iter().map(|(_, item)| item).collect();

		if let Some(ref u) = usage {
			log.update(|r| {
				r.response.input_tokens = Some(u.prompt_tokens as u64);
				r.response.output_tokens = Some(u.output_tokens() as u64);
				r.response.total_tokens = Some(u.total_tokens as u64);
				r.response.cached_input_tokens = u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cached_tokens);
				r.response.cache_creation_input_tokens = u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens);
				r.response.reasoning_tokens = u
					.completion_tokens_details
					.as_ref()
					.and_then(|d| d.reasoning_tokens);
			});
		}

		let usage_obj = usage.map(|u| ResponseUsage {
			input_tokens: u.prompt_tokens,
			output_tokens: u.output_tokens(),
			total_tokens: u.total_tokens,
			input_tokens_details: InputTokenDetails {
				cached_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cached_tokens)
					.unwrap_or(0) as u32,
				cache_write_tokens: u
					.prompt_tokens_details
					.as_ref()
					.and_then(|d| d.cache_write_tokens)
					.or(u.cache_creation_input_tokens)
					.map(|tokens| tokens as i64),
				cache_write_tokens_details: None,
			},
			output_tokens_details: OutputTokenDetails {
				reasoning_tokens: u
					.completion_tokens_details
					.as_ref()
					.and_then(|d| d.reasoning_tokens)
					.unwrap_or(0) as u32,
			},
		});

		*sequence_number += 1;
		let mut done_event = match stop_reason {
			Some(completions::FinishReason::Stop)
			| Some(completions::FinishReason::ToolCalls)
			| Some(completions::FinishReason::FunctionCall)
			| None => response_builder.completed_event(*sequence_number, usage_obj),
			Some(completions::FinishReason::Length) => response_builder.incomplete_event(
				*sequence_number,
				usage_obj,
				IncompleteDetails {
					reason: "max_tokens".to_string(),
				},
			),
			Some(completions::FinishReason::ContentFilter) => response_builder.failed_event(
				*sequence_number,
				usage_obj,
				ResponseError {
					code: responses::ResponseErrorCode::Other("content_filter".to_string()),
					message: "Content filtered".to_string(),
					misalignment: None,
					param: None,
					r#type: None,
				},
			),
		};

		match &mut done_event {
			ResponseStreamEvent::ResponseCompleted(e) => e.response.output = output,
			ResponseStreamEvent::ResponseIncomplete(e) => e.response.output = output,
			ResponseStreamEvent::ResponseFailed(e) => e.response.output = output,
			_ => {},
		}

		events.push(("event", done_event));
	}
}
