use std::borrow::Cow;

use agent_core::strng::Strng;
use async_openai::error::{ApiError, WrappedError};
use bytes::{BufMut, BytesMut};
use serde::Serialize;

use super::write::{finish_reason, schema_enforcement_error, write_service_tier};
use crate::conversion::generate_content::join_tool_call_id;
use crate::conversion::ir::stream::{Ending, Event, Start, WriteEvents};
use crate::conversion::ir::{self, Drops, ProviderError, StopReason};
use crate::types::completions::typed::{FinishReason, FunctionType, Role, ServiceTier, Usage};

pub struct StreamWriter {
	id: String,
	model: String,
	created: u32,
	service_tier: Option<ServiceTier>,
	started: bool,
	calls_tool: bool,
	client_finish_reason: Option<Strng>,
	output: BytesMut,
}

impl StreamWriter {
	pub fn new(created: u32) -> Self {
		Self {
			id: "unknown".to_string(),
			model: String::new(),
			created,
			service_tier: None,
			started: false,
			calls_tool: false,
			client_finish_reason: None,
			output: BytesMut::new(),
		}
	}
}

impl WriteEvents for StreamWriter {
	fn write(&mut self, event: Event<'_>, drops: &mut Drops) -> bool {
		let mut delta = Delta::default();
		match event {
			Event::Start(Start {
				id,
				model,
				speed,
				service_tier,
			}) => {
				self.id = crate::conversion::stream_label(id);
				self.model = crate::conversion::stream_label(model);
				self.service_tier = write_service_tier(speed, service_tier);
				return false;
			},
			Event::ServiceTier {
				speed,
				service_tier,
			} => {
				self.service_tier = write_service_tier(speed, service_tier);
				return false;
			},
			Event::Text(text) => delta.content = Some(text),
			Event::Refusal(text) => delta.refusal = Some(text),
			// Chat Completions has no per-part terminators.
			Event::TextDone | Event::ReasoningDone | Event::ToolDone { .. } => return false,
			Event::Reasoning(text) => delta.reasoning_content = Some(text),
			Event::Signature(signature) | Event::SignatureOnly(signature) => {
				delta.reasoning_signature = Some(signature);
			},
			Event::RedactedReasoning(_) => {
				drops.unsupported("redacted reasoning");
				return false;
			},
			Event::ToolDelta {
				index,
				id,
				name,
				arguments,
				signature,
			} => {
				self.calls_tool = true;
				let starts = id.is_some() || name.is_some();
				// Clients echo a call's ID, so it carries the signature Gemini needs back with the call.
				let id = match (id, signature) {
					(Some(id), signature) => Some(join_tool_call_id(id, signature.as_deref())),
					(None, Some(_)) => {
						drops.unsupported(|| format!("tool call {index} signature"));
						None
					},
					(None, None) => None,
				};
				delta.tool_calls = Some([ToolCall {
					index,
					id,
					r#type: starts.then_some(FunctionType::Function),
					function: Function { name, arguments },
				}]);
			},
		}
		self.emit(Some(delta), None, None);
		true
	}

	/// If the provider sent no ending, send only `[DONE]`.
	fn finish(&mut self, ending: Option<Ending>, usage: Option<ir::Usage>, drops: &mut Drops) {
		if let Some(Ending {
			reason,
			stop_details,
		}) = ending
		{
			if stop_details.is_some() {
				drops.unsupported("stop_details");
			}
			if reason == Some(StopReason::SchemaEnforcementFailed) {
				return self.end_with_error(schema_enforcement_error());
			}
			let finish = reason.and_then(|reason| finish_reason(&reason, self.calls_tool, drops));
			self.client_finish_reason = finish.as_ref().and_then(crate::types::serialize_str);
			self.emit(
				finish.map(|_| Delta::default()),
				finish,
				usage.map(Usage::from),
			);
		}
		self.output.extend_from_slice(DONE);
	}

	fn fail(&mut self, error: ProviderError, _usage: Option<ir::Usage>) {
		self.end_with_error(error.into());
	}

	fn started(&self) -> bool {
		self.started
	}

	fn ending_name(&self) -> Option<Strng> {
		self.client_finish_reason.clone()
	}

	fn output(&mut self) -> &mut BytesMut {
		&mut self.output
	}
}

impl StreamWriter {
	/// After model output, omit `[DONE]` so clients can detect the incomplete reply.
	fn end_with_error(&mut self, error: ApiError) {
		write_event(&mut self.output, &WrappedError { error });
		if !self.started {
			self.output.extend_from_slice(DONE);
		}
	}

	/// Only the first choice carries the assistant role.
	fn emit(
		&mut self,
		delta: Option<Delta<'_>>,
		finish_reason: Option<FinishReason>,
		usage: Option<Usage>,
	) {
		let choice = delta.map(|mut delta| {
			if !std::mem::replace(&mut self.started, true) {
				delta.role = Some(Role::Assistant);
			}
			Choice {
				index: 0,
				delta,
				finish_reason,
			}
		});
		let chunk = Chunk {
			id: &self.id,
			choices: choice.as_slice(),
			created: self.created,
			model: &self.model,
			service_tier: self.service_tier.as_ref(),
			system_fingerprint: (),
			object: CHUNK_OBJECT,
			usage,
		};
		write_event(&mut self.output, &chunk);
	}
}

fn write_event(output: &mut BytesMut, value: &impl Serialize) {
	// Compact JSON escapes newlines in strings, so each event needs only one data line.
	output.extend_from_slice(b"data: ");
	serde_json::to_writer(output.writer(), value)
		.expect("Completions events contain only JSON values");
	output.extend_from_slice(b"\n\n");
}

const CHUNK_OBJECT: &str = "chat.completion.chunk";
const DONE: &[u8] = b"data: [DONE]\n\n";

// The shared Completions types own every delta. These views borrow it from the provider's frame.
#[derive(Serialize)]
struct Chunk<'a> {
	id: &'a str,
	choices: &'a [Choice<'a>],
	created: u32,
	model: &'a str,
	service_tier: Option<&'a ServiceTier>,
	// Always null: the IR does not carry a provider's system fingerprint.
	system_fingerprint: (),
	object: &'static str,
	usage: Option<Usage>,
}

#[derive(Serialize)]
struct Choice<'a> {
	index: u32,
	delta: Delta<'a>,
	#[serde(skip_serializing_if = "Option::is_none")]
	finish_reason: Option<FinishReason>,
}

#[derive(Default, Serialize)]
struct Delta<'a> {
	content: Option<Cow<'a, str>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	refusal: Option<Cow<'a, str>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	tool_calls: Option<[ToolCall<'a>; 1]>,
	#[serde(skip_serializing_if = "Option::is_none")]
	role: Option<Role>,
	#[serde(skip_serializing_if = "Option::is_none")]
	reasoning_content: Option<Cow<'a, str>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	reasoning_signature: Option<Cow<'a, str>>,
}

#[derive(Serialize)]
struct ToolCall<'a> {
	index: u32,
	#[serde(skip_serializing_if = "Option::is_none")]
	id: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	r#type: Option<FunctionType>,
	function: Function<'a>,
}

#[derive(Serialize)]
struct Function<'a> {
	#[serde(skip_serializing_if = "Option::is_none")]
	name: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	arguments: Option<Cow<'a, str>>,
}
