#[cfg(test)]
#[path = "openai_compat_tests.rs"]
mod tests;

pub mod from_responses {
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::conversion::namespace_tools::NamespaceToolMap;
	use crate::{AIError, json, types};

	pub struct TranslatedRequest {
		pub request: completions::Request,
		pub namespaces: NamespaceToolMap,
	}

	/// Translate an OpenAI Responses request into an OpenAI-compatible chat completions request.
	pub fn translate(req: &types::responses::Request) -> Result<Vec<u8>, AIError> {
		let translated = translate_request(req)?;
		serde_json::to_vec(&translated.request).map_err(AIError::RequestMarshal)
	}

	pub fn translate_request(req: &types::responses::Request) -> Result<TranslatedRequest, AIError> {
		let mut typed = json::convert::<_, responses::CreateResponse>(req)
			.map_err(|err| AIError::RequestParsing(crate::InputFormat::Responses, err))?;
		let namespaces = NamespaceToolMap::rewrite_request(&mut typed)?;
		move_tool_output_media(&mut typed);
		let mut dropped = ir::Drops::logged("responses request fields not sent to completions");
		let mut request = typed.into_ir(&mut dropped)?;
		require_media_in_user_messages(&request)?;
		require_image_urls(&request)?;
		// TODO(mk): Decide whether Chat Completions providers get an explicit `reasoning_effort: "none"`.
		if request
			.reasoning
			.effort
			.is_some_and(|effort| effort.value == ir::Effort::None)
		{
			request.reasoning.mode = None;
			request.reasoning.effort = None;
			dropped.unread("reasoning.effort");
		}
		// TODO(mk): Decide whether Chat Completions providers get unsigned reasoning as
		// `reasoning_content`.
		request.history.retain(|item| match &item.kind {
			ir::ItemKind::Reasoning { signature, .. } if signature.is_empty() => {
				dropped.unread(|| item.location.to_string());
				false
			},
			_ => true,
		});
		// Preserve the developer role for Responses instructions. The shared writer uses system.
		// TODO(mk): Move this role mapping into the shared conversion.
		if let Some(instructions) = request.instructions.take() {
			let ir::Instructions::Text(text) = instructions else {
				unreachable!("the Responses reader reads instructions as text");
			};
			let location = ir::Location {
				field: "instructions",
				index: 0,
				part: None,
				member: None,
			};
			request.history.insert(
				0,
				ir::Item {
					location,
					kind: ir::ItemKind::Message {
						role: ir::Role::Developer,
						parts: vec![(location, ir::Part::Text(text.into()))],
						plain: true,
					},
				},
			);
		}
		// Keep provider service-class selection under gateway control.
		let speed = request.speed.take();
		let service_tier = request.service_tier.take();
		if speed.is_some() || service_tier.is_some() {
			dropped.unread("service_tier");
		}
		let options = ir::completions::RequestOptions {
			keep_cache_breakpoints: true,
			separate_assistant_messages: true,
			keep_reasoning_effort: true,
		};
		Ok(TranslatedRequest {
			request: completions::Request::from_ir(request, (options, &mut dropped))?,
			namespaces,
		})
	}

	/// Chat Completions tool messages carry only text, so images and files from tool outputs move
	/// to a user message after the consecutive tool outputs.
	fn move_tool_output_media(req: &mut responses::CreateResponse) {
		use responses::{CustomToolCallOutputOutput, FunctionCallOutput, InputItem, InputParam, Item};

		let InputParam::Items(items) = &mut req.input else {
			return;
		};
		let mut out = Vec::with_capacity(items.len());
		let mut media = Vec::new();
		for mut item in std::mem::take(items) {
			match &mut item {
				InputItem::Item(Item::FunctionCallOutput(output)) => {
					if let FunctionCallOutput::Content(parts) = &mut output.output
						&& take_media(parts, &mut media)
					{
						output.output = FunctionCallOutput::Text(String::new());
					}
				},
				InputItem::Item(Item::CustomToolCallOutput(output)) => {
					if let CustomToolCallOutputOutput::List(parts) = &mut output.output
						&& take_media(parts, &mut media)
					{
						output.output = CustomToolCallOutputOutput::Text(String::new());
					}
				},
				_ => flush_media(&mut out, &mut media),
			}
			out.push(item);
		}
		flush_media(&mut out, &mut media);
		*items = out;
	}

	/// Moves all but the text parts to `media` and reports whether that left no parts.
	fn take_media(
		parts: &mut Vec<responses::InputContent>,
		media: &mut Vec<responses::InputContent>,
	) -> bool {
		let (text, other): (Vec<_>, Vec<_>) = std::mem::take(parts)
			.into_iter()
			.partition(|part| matches!(part, responses::InputContent::InputText(_)));
		let moved = !other.is_empty();
		*parts = text;
		media.extend(other);
		moved && parts.is_empty()
	}

	fn flush_media(out: &mut Vec<responses::InputItem>, media: &mut Vec<responses::InputContent>) {
		if !media.is_empty() {
			out.push(responses::InputItem::from(responses::InputMessage {
				content: std::mem::take(media),
				role: responses::InputRole::User,
				status: None,
			}));
		}
	}

	/// The Responses API itself rejects images and files outside user messages.
	fn require_media_in_user_messages(request: &ir::Request) -> Result<(), AIError> {
		let media_outside_user_message = request.history.iter().any(|item| match &item.kind {
			ir::ItemKind::Message { role, parts, .. } => {
				*role != ir::Role::User
					&& parts.iter().any(|(_, part)| {
						matches!(
							part,
							ir::Part::Image { .. } | ir::Part::Document(_) | ir::Part::File(_)
						)
					})
			},
			_ => false,
		});
		if media_outside_user_message {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"responses image and file inputs are allowed only in user messages"
			)));
		}
		Ok(())
	}

	/// Reject unresolved images so the provider cannot answer from an incomplete prompt.
	fn require_image_urls(request: &ir::Request) -> Result<(), AIError> {
		let has_image_without_url = request
			.history
			.iter()
			.filter_map(|item| match &item.kind {
				ir::ItemKind::Message { parts, .. } => Some(parts),
				_ => None,
			})
			.flatten()
			.any(|(_, part)| match part {
				ir::Part::Image { source, .. } => !matches!(source, ir::Source::Url(_)),
				_ => false,
			});
		if has_image_without_url {
			return Err(AIError::UnsupportedConversion(agent_core::strng::literal!(
				"Responses input_image requires image_url for Chat Completions"
			)));
		}
		Ok(())
	}
}

pub mod to_responses {
	use agent_core::strng;
	use agent_http::Body;
	use bytes::Bytes;
	use types::completions::typed as completions;
	use types::responses::typed as responses;

	use crate::conversion::ToolCallSource;
	use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
	use crate::types::ResponseType;
	use crate::{AIError, StreamingUsageGuard, json, logged_response_parsing, types};

	/// Translate an OpenAI-compatible chat completions response into an OpenAI Responses response.
	pub fn translate_response(
		bytes: &Bytes,
		model: &str,
		namespaces: Option<&crate::conversion::namespace_tools::NamespaceToolMap>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		let mut resp = serde_json::from_slice::<completions::Response>(bytes)
			.map_err(logged_response_parsing(bytes))?;
		resp.model = model.to_string();
		let id = Some(strng::new(&resp.id));
		let finish_reasons = resp.finish_reasons();
		let tool_calls = types::completions::typed_tool_calls(&resp);
		let mut dropped = ir::Drops::logged("completions reply fields not sent to responses");
		// Preserve empty replies on this route. The shared reader requires a choice.
		let reply = if resp.choices.is_empty() {
			ir::Reply {
				id: resp.id,
				model: resp.model,
				parts: Vec::new(),
				stop_reason: ir::StopReason::Completed,
				usage: resp.usage.as_ref().map(ir::Usage::from),
				speed: None,
				service_tier: None,
			}
		} else {
			resp.into_ir(&mut dropped)?
		};
		let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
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

	/// Namespaced calls go out under their namespace and own name.
	pub fn translate_stream(
		b: Body,
		buffer_limit: usize,
		log: StreamingUsageGuard,
		log_content: crate::LogContentFields,
		namespaces: Option<std::sync::Arc<crate::conversion::namespace_tools::NamespaceToolMap>>,
	) -> Body {
		ir::stream::serve(
			b,
			buffer_limit,
			ir::completions::StreamReader::new(log_content.tool_calls),
			ir::responses::StreamWriter::new(namespaces),
			log,
			log_content.completion,
			"completions stream fields not sent to responses",
		)
	}
}
