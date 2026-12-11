//! Chat Completions, Messages and Responses requests to the Gemini Interactions API, and its
//! buffered replies back, through the IR.

use std::collections::HashSet;

use agent_core::strng;
use bytes::Bytes;

use crate::conversion::ToolCallSource;
use crate::conversion::ir::{self, ReadIntoIr, WriteFromIr};
use crate::conversion::namespace_tools::NamespaceToolMap;
use crate::types::messages::typed as messages;
use crate::types::responses::typed as responses;
use crate::types::{ResponseType, interactions as wire};
use crate::{AIError, InputFormat, json, logged_response_parsing, types};

pub fn from_completions(req: &types::completions::Request) -> Result<Rendered, AIError> {
	let mut dropped = ir::Drops::logged("completions request fields not sent to gemini interactions");
	let request = req.into_ir(&mut dropped)?;
	write_request(request, &mut dropped)
}

pub fn from_messages(req: &types::messages::Request) -> Result<Rendered, AIError> {
	let mut dropped = ir::Drops::logged("messages request fields not sent to gemini interactions");
	let request = req.into_ir(&mut dropped)?;
	write_request(request, &mut dropped)
}

/// Namespaced tools are flattened for the request; the map restores them on the reply.
pub fn from_responses(req: &types::responses::Request) -> Result<Rendered, AIError> {
	let mut typed = json::convert::<_, responses::CreateResponse>(req)
		.map_err(|err| AIError::RequestParsing(InputFormat::Responses, err))?;
	refuse_stored_history(&typed)?;
	let namespaces = NamespaceToolMap::rewrite_request(&mut typed)?;
	let mut dropped = ir::Drops::logged("responses request fields not sent to gemini interactions");
	let request = typed.into_ir(&mut dropped)?;
	Ok(Rendered {
		namespaces,
		..write_request(request, &mut dropped)?
	})
}

/// A request body and what reading its reply needs.
pub struct Rendered {
	pub body: Vec<u8>,
	/// Calls the request already answered. A stateless reply can repeat them, and the client must
	/// not run them again.
	pub answered_calls: HashSet<String>,
	pub namespaces: NamespaceToolMap,
}

/// The request carries the whole history with storage off, so it cannot build on stored state.
fn refuse_stored_history(req: &responses::CreateResponse) -> Result<(), AIError> {
	let refused = if req.previous_response_id.is_some() {
		"responses previous_response_id cannot be represented by gemini interactions"
	} else if req.conversation.is_some() {
		"responses conversation cannot be represented by gemini interactions"
	} else if let responses::InputParam::Items(items) = &req.input
		&& items
			.iter()
			.any(|item| matches!(item, responses::InputItem::ItemReference(_)))
	{
		"responses item_reference cannot be represented by gemini interactions"
	} else {
		return Ok(());
	};
	Err(AIError::UnsupportedConversion(strng::new(refused)))
}

fn write_request(request: ir::Request, dropped: &mut ir::Drops) -> Result<Rendered, AIError> {
	let request = wire::CreateInteraction::from_ir(request, dropped)?;
	let answered_calls = request
		.input
		.iter()
		.filter_map(|step| match step {
			wire::Step::Known(wire::KnownStep::FunctionResult { call_id, .. }) => Some(call_id.clone()),
			_ => None,
		})
		.collect();
	Ok(Rendered {
		body: serde_json::to_vec(&request).map_err(AIError::RequestMarshal)?,
		answered_calls,
		namespaces: NamespaceToolMap::default(),
	})
}

pub fn to_completions(
	bytes: &Bytes,
	answered_calls: &HashSet<String>,
) -> Result<Box<dyn ResponseType>, AIError> {
	let (mut reply, meta) = read_reply(bytes, answered_calls)?;
	reply.parts = ir::interactions::reply::join_reasoning(reply.parts);
	let mut dropped = ir::Drops::logged("gemini interactions reply fields not sent to completions");
	let Ok(mut typed) = types::completions::typed::Response::from_ir(reply, &mut dropped);
	// The IR derives the total, but Gemini's can count more, such as tool-use tokens.
	if let (Some(usage), Some(total)) = (typed.usage.as_mut(), meta.total_tokens) {
		usage.total_tokens = u32::try_from(total).unwrap_or(u32::MAX);
	}
	let response =
		json::convert::<_, types::completions::Response>(&typed).map_err(AIError::ResponseParsing)?;
	Ok(meta.wrap(response))
}

pub fn to_messages(
	bytes: &Bytes,
	answered_calls: &HashSet<String>,
) -> Result<Box<dyn ResponseType>, AIError> {
	let (reply, meta) = read_reply(bytes, answered_calls)?;
	let mut dropped = ir::Drops::logged("gemini interactions reply fields not sent to messages");
	let Ok(response) = messages::MessagesResponse::from_ir(reply, (Default::default(), &mut dropped));
	Ok(meta.wrap(response))
}

pub fn to_responses(
	bytes: &Bytes,
	answered_calls: &HashSet<String>,
	namespaces: Option<&NamespaceToolMap>,
) -> Result<Box<dyn ResponseType>, AIError> {
	let (reply, meta) = read_reply(bytes, answered_calls)?;
	let mut dropped = ir::Drops::logged("gemini interactions reply fields not sent to responses");
	let Ok(mut typed) = responses::Response::from_ir(reply, &mut dropped);
	if let (Some(usage), Some(total)) = (typed.usage.as_mut(), meta.total_tokens) {
		usage.total_tokens = u32::try_from(total).unwrap_or(u32::MAX);
	}
	if let Some(namespaces) = namespaces {
		namespaces.restore_response(&mut typed);
	}
	let response =
		json::convert::<_, types::responses::Response>(&typed).map_err(AIError::ResponseParsing)?;
	Ok(meta.wrap(response))
}

/// What the client format has no place for but the gateway logs.
struct ReplyMeta {
	id: String,
	status: Option<String>,
	total_tokens: Option<u64>,
	/// Messages has no field for reasoning tokens.
	usage: Option<super::ProviderUsage>,
}

impl ReplyMeta {
	fn wrap<T: ResponseType + 'static>(self, response: T) -> Box<dyn ResponseType> {
		Box::new(super::ProviderResponse {
			response,
			usage: self.usage,
			id: Some(strng::new(self.id)),
			finish_reasons: self.status.map(|status| vec![strng::new(status)]),
			tool_calls: ToolCallSource::ClientResponse,
		})
	}
}

fn read_reply(
	bytes: &Bytes,
	answered_calls: &HashSet<String>,
) -> Result<(ir::Reply, ReplyMeta), AIError> {
	let mut interaction: wire::Interaction =
		serde_json::from_slice(bytes).map_err(logged_response_parsing(bytes))?;
	if let Some(failure) = ir::interactions::reply::failure(&interaction) {
		return Err(AIError::InvalidResponse(strng::new(failure)));
	}
	interaction.steps.retain(|step| {
		!matches!(
			step,
			wire::Step::Known(wire::KnownStep::FunctionCall { id, .. }) if answered_calls.contains(id)
		)
	});
	let total_tokens = interaction
		.usage
		.as_ref()
		.and_then(|usage| usage.total_tokens);
	let meta = ReplyMeta {
		id: interaction.id.clone(),
		status: interaction.status.clone(),
		total_tokens,
		usage: interaction.usage.as_ref().map(|usage| {
			let ir::Usage {
				input_tokens,
				output_tokens,
				reasoning_tokens,
				..
			} = ir::Usage::from(usage);
			super::ProviderUsage {
				input_tokens,
				total_tokens: total_tokens.unwrap_or(input_tokens + output_tokens),
				reasoning_tokens,
				..Default::default()
			}
		}),
	};
	let mut dropped = ir::Drops::logged("gemini interactions reply fields not read");
	let Ok(reply) = interaction.into_ir(&mut dropped);
	Ok((reply, meta))
}
