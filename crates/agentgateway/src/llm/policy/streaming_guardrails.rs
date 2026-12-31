//! Streaming guardrail infrastructure: `GuardedSseBody` and per-guardrail evaluators.
//!
//! `GuardedSseBody` implements **windowed guardrail evaluation**:
//!
//! 1. Incoming SSE byte frames are held (not forwarded) while text deltas are
//!    accumulated into a pending batch.
//! 2. When the batch reaches `eval_threshold` bytes of text (or the stream ends),
//!    all `StreamingEvaluator`s are run against a window consisting of an
//!    *overlap tail* from previously evaluated text plus the pending batch. The
//!    overlap ensures patterns spanning a batch boundary are still seen
//!    contiguously by at least one evaluation.
//! 3. **Pass** → the held frames are flushed to the client up to the last evaluated event, and
//!    buffering resumes. An event split across frames stays held until it is evaluated.
//!    **Block** → the held (never-forwarded) frames are discarded and a synthetic
//!    SSE error event is emitted. Content flushed by earlier passing windows
//!    cannot be retracted — an accepted accuracy/latency tradeoff.
//!
//! This is not 100% accurate: a guard that needs full-response context, or a
//! pattern spanning more than the overlap window, can be missed.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use ::http::HeaderMap;
use agent_llm::parse::sse_decoder::{SseDecoder, SseFrame};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body::Frame;
use pin_project_lite::pin_project;
use tokio_util::codec::Decoder;
use tracing::warn;

use super::{FailureMode, ResponseGuard, StreamingEvaluator, StreamingGuardrailOutcome};
use crate::cel::{LLMContext, RequestSnapshot};
use crate::llm::policy::{Policy, PromptGuard};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::log::GuardrailLog;
use crate::telemetry::metrics::{GuardrailAction, GuardrailPhase};

/// Text bytes accumulated before triggering a guardrail evaluation.
/// Larger values reduce guardrail API calls but increase time-to-first-byte
/// and the amount of content discarded on a mid-stream block.
pub const DEFAULT_EVAL_THRESHOLD: usize = 1024;

/// Tail bytes of previously evaluated text prepended to each new window so
/// patterns spanning a batch boundary are still seen contiguously.
pub const OVERLAP_BYTES: usize = 256;

/// Return the last `max_bytes` of `s`, respecting UTF-8 char boundaries.
pub fn tail_chars(s: &str, max_bytes: usize) -> &str {
	if s.len() <= max_bytes {
		return s;
	}
	let mut start = s.len() - max_bytes;
	while !s.is_char_boundary(start) {
		start += 1;
	}
	&s[start..]
}

/// Run all evaluators against a window. Returns the block if any evaluator blocked.
pub async fn evaluate_window(
	evaluators: &mut [Box<dyn StreamingEvaluator>],
	window: &str,
) -> Option<StreamingGuardrailOutcome> {
	for ev in evaluators.iter_mut() {
		match ev.evaluate(window).await {
			Ok(Some(blocked)) => {
				tracing::debug!("streaming guardrail blocked response window");
				return Some(blocked);
			},
			Ok(None) => {},
			Err(e) => match ev.failure_mode() {
				FailureMode::FailClosed => {
					warn!("streaming guardrail error, failing closed: {e}");
					return Some(StreamingGuardrailOutcome::Blocked(Bytes::from_static(
						b"Content blocked by guardrail policy",
					)));
				},
				FailureMode::FailOpen => {
					warn!("streaming guardrail error, failing open: {e}");
				},
			},
		}
	}
	None
}

/// Evaluate windows until one blocks
async fn evaluate_windows(
	mut evaluators: Vec<Box<dyn StreamingEvaluator>>,
	windows: Vec<String>,
) -> (
	Vec<Box<dyn StreamingEvaluator>>,
	Option<StreamingGuardrailOutcome>,
) {
	for window in windows {
		if let Some(blocked) = evaluate_window(&mut evaluators, &window).await {
			return (evaluators, Some(blocked));
		}
	}
	(evaluators, None)
}

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/// Construct a boxed `StreamingEvaluator` for the given `ResponseGuard`.
pub fn make_evaluator(
	guard: &ResponseGuard,
	client: PolicyClient,
	http_headers: HeaderMap,
	original: Option<Arc<RequestSnapshot>>,
	llm: Option<Arc<LLMContext>>,
	guardrail_log: GuardrailLog,
) -> Box<dyn StreamingEvaluator> {
	Box::new(ResponseGuardEvaluator {
		guard: guard.clone(),
		client,
		http_headers,
		original,
		llm,
		guardrail_log,
		worst_action: GuardrailAction::Allow,
	})
}

struct ResponseGuardEvaluator {
	guard: ResponseGuard,
	client: PolicyClient,
	http_headers: HeaderMap,
	original: Option<Arc<RequestSnapshot>>,
	llm: Option<Arc<LLMContext>>,
	guardrail_log: GuardrailLog,
	// Fold window results into one metric for the stream.
	worst_action: GuardrailAction,
}

impl ResponseGuardEvaluator {
	fn observe_action(&mut self, action: GuardrailAction) {
		self.worst_action = self.worst_action.max(action);
	}
}

impl Drop for ResponseGuardEvaluator {
	fn drop(&mut self) {
		Policy::record_guardrail_trip(&self.client, GuardrailPhase::Response, self.worst_action);
	}
}

impl StreamingEvaluator for ResponseGuardEvaluator {
	fn failure_mode(&self) -> FailureMode {
		self.guard.failure_mode()
	}

	fn evaluate<'a>(
		&'a mut self,
		window: &'a str,
	) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
		Box::pin(async move {
			// Realtime reuses one evaluator for every response on a connection, so each window is
			// folded into the log as the most severe action per guard.
			let window_log = GuardrailLog::default();
			let result = match PromptGuard::evaluate_streaming_response_window(
				&self.guard,
				window,
				&self.client,
				&self.http_headers,
				self.original.as_deref(),
				self.llm.as_deref(),
				Some(&window_log),
			)
			.await
			{
				Ok((outcome, action)) => {
					self.observe_action(action);
					Ok(outcome)
				},
				Err(e) => {
					let action = match self.failure_mode() {
						FailureMode::FailClosed => GuardrailAction::Reject,
						FailureMode::FailOpen => GuardrailAction::FailOpen,
					};
					super::record_guardrail(
						Some(&window_log),
						GuardrailPhase::Response,
						self.guard.kind.name(),
						action,
						None,
					);
					self.observe_action(action);
					Err(e)
				},
			};
			super::merge_most_severe_guardrails(&self.guardrail_log, window_log);
			result
		})
	}
}

// ---------------------------------------------------------------------------
// GuardedSseBody
// ---------------------------------------------------------------------------

/// Synthetic SSE error event sent to the client when a guardrail blocks content.
///
/// Encoded as a single `data: {...}\n\n` SSE frame.
fn guardrail_blocked_sse_bytes(blocked: StreamingGuardrailOutcome) -> Bytes {
	let event = serde_json::Value::Object(blocked.into_event());
	let name = if event["type"] == "error" {
		"event: error\n"
	} else {
		""
	};
	Bytes::from(format!("{name}data: {event}\n\n"))
}

type EvalFuture = Pin<
	Box<
		dyn Future<
				Output = (
					Vec<Box<dyn StreamingEvaluator>>,
					Option<StreamingGuardrailOutcome>,
				),
			> + Send
			+ 'static,
	>,
>;

/// Internal state machine for `GuardedSseBody`.
enum GuardedBodyState {
	/// Reading from upstream, holding frames until the eval threshold is reached.
	Buffering,
	/// Evaluating the current window asynchronously. `eof` records whether the
	/// upstream is already exhausted (this is the final evaluation).
	Evaluating { fut: EvalFuture, eof: bool },
	/// Yield held frames in order, then return to `Buffering` (or `Done` if `eof`).
	Flushing { queue: VecDeque<Bytes>, eof: bool },
	/// Send the synthetic error event then close.
	Blocked(StreamingGuardrailOutcome),
	/// Done – no more frames.
	Done,
}

#[derive(Default)]
struct ResponseDelta {
	text: String,
	reasoning: String,
}

impl ResponseDelta {
	fn len(&self) -> usize {
		self.text.len() + self.reasoning.len()
	}

	fn is_empty(&self) -> bool {
		self.len() == 0
	}

	fn append(&mut self, delta: Self) {
		self.text.push_str(&delta.text);
		self.reasoning.push_str(&delta.reasoning);
	}

	fn take_windows(&mut self, overlap: &mut Self) -> Vec<String> {
		let mut windows = Vec::new();
		for (pending, tail) in [
			(&mut self.reasoning, &mut overlap.reasoning),
			(&mut self.text, &mut overlap.text),
		] {
			if pending.is_empty() {
				continue;
			}
			let window = format!("{tail}{}", std::mem::take(pending));
			*tail = tail_chars(&window, OVERLAP_BYTES).to_string();
			windows.push(window);
		}
		windows
	}
}

/// The most refusal parts remembered at once. Past it, a repeated refusal is evaluated again.
const MAX_EVALUATED_REFUSALS: usize = 256;

/// A final refusal event can repeat earlier deltas or contain the entire refusal.
#[derive(Default)]
struct EvaluatedRefusals(HashSet<(u64, u64)>);

impl EvaluatedRefusals {
	/// Returns whether the event's part is new. An event without indexes always counts as new.
	fn insert(&mut self, event: &serde_json::Value) -> bool {
		let index = |key| event.get(key).and_then(serde_json::Value::as_u64);
		let (Some(output), Some(content)) = (index("output_index"), index("content_index")) else {
			return true;
		};
		let new = self.0.insert((output, content));
		if self.0.len() > MAX_EVALUATED_REFUSALS {
			self.0.clear();
			self.0.insert((output, content));
		}
		new
	}

	fn finish_item(&mut self, event: &serde_json::Value) {
		let finished = event
			.get("output_index")
			.and_then(serde_json::Value::as_u64);
		self.0.retain(|(output, _)| Some(*output) != finished);
	}
}

pin_project! {
	// An `http_body::Body` wrapper that implements windowed guardrail evaluation.
	pub struct GuardedSseBody {
		#[pin]
		inner: agent_http::RawBody,
		evaluators: Vec<Box<dyn StreamingEvaluator>>,
		eval_threshold: usize,
		buffer_limit: usize,
		held_frames: VecDeque<Bytes>,
		held_bytes: usize,
		pending_text: ResponseDelta,
		overlap_tail: ResponseDelta,
		evaluated_refusals: EvaluatedRefusals,
		sse_decoder: SseDecoder,
		decode_buffer: bytes::BytesMut,
		state: GuardedBodyState,
		// Owns the rate-limit logger; dropped only when this body is fully consumed,
		// so telemetry is recorded at the correct time.
		logger: Option<crate::llm::AmendOnDrop>,
	}
}

impl GuardedSseBody {
	/// Create a new `GuardedSseBody` with the default evaluation threshold.
	///
	/// * `inner` – the upstream SSE body.
	/// * `evaluators` – one evaluator per configured response guard.
	/// * `buffer_limit` – max bytes of held frames; reaching it forces an evaluation.
	/// * `logger` – rate-limit logger that must outlive the streaming response.
	// We do actually return Self; just wrapped in an http_body::Body. The annotation silences a false positive from clippy about that.
	#[allow(clippy::new_ret_no_self)]
	pub fn new(
		inner: agent_http::RawBody,
		evaluators: Vec<Box<dyn StreamingEvaluator>>,
		buffer_limit: usize,
		logger: Option<crate::llm::AmendOnDrop>,
	) -> agent_http::RawBody {
		Self::with_threshold(
			inner,
			evaluators,
			buffer_limit,
			logger,
			DEFAULT_EVAL_THRESHOLD,
		)
	}

	/// Like [`GuardedSseBody::new`] but with an explicit evaluation threshold.
	pub fn with_threshold(
		inner: agent_http::RawBody,
		evaluators: Vec<Box<dyn StreamingEvaluator>>,
		buffer_limit: usize,
		logger: Option<crate::llm::AmendOnDrop>,
		eval_threshold: usize,
	) -> agent_http::RawBody {
		agent_http::RawBody::new(Self {
			inner,
			evaluators,
			eval_threshold,
			buffer_limit,
			held_frames: VecDeque::new(),
			held_bytes: 0,
			pending_text: ResponseDelta::default(),
			overlap_tail: ResponseDelta::default(),
			evaluated_refusals: EvaluatedRefusals::default(),
			sse_decoder: SseDecoder::new(buffer_limit),
			decode_buffer: bytes::BytesMut::new(),
			state: GuardedBodyState::Buffering,
			logger,
		})
	}

	/// Extract text and reasoning deltas from an SSE event's data if present.
	fn extract_text_delta(
		data: Bytes,
		evaluated_refusals: &mut EvaluatedRefusals,
	) -> Option<ResponseDelta> {
		if data.as_ref() == b"[DONE]" {
			return None;
		}
		let v = serde_json::from_slice::<serde_json::Value>(&data).ok()?;
		let str_at = |v: &serde_json::Value, key: &str| v.get(key)?.as_str().map(str::to_string);
		let mut out = ResponseDelta::default();
		// OpenAI Responses
		match v.get("type").and_then(|t| t.as_str()) {
			Some("response.output_text.delta") => {
				out.text = str_at(&v, "delta")?;
				return Some(out);
			},
			Some("response.refusal.delta") => {
				out.text = str_at(&v, "delta")?;
				if !out.text.is_empty() {
					evaluated_refusals.insert(&v);
				}
				return Some(out);
			},
			Some(kind @ ("response.refusal.done" | "response.content_part.done")) => {
				let part = if kind == "response.refusal.done" {
					&v
				} else {
					v.get("part")?
				};
				out.text = str_at(part, "refusal").filter(|refusal| !refusal.is_empty())?;
				return evaluated_refusals.insert(&v).then_some(out);
			},
			Some("response.output_item.done") => {
				evaluated_refusals.finish_item(&v);
				return None;
			},
			Some("response.reasoning_text.delta" | "response.reasoning_summary_text.delta") => {
				out.reasoning = str_at(&v, "delta")?;
				return Some(out);
			},
			_ => {},
		}
		// OpenAI completions.
		if let Some(choices) = v.get("choices").and_then(|c| c.as_array()) {
			for delta in choices.iter().filter_map(|c| c.get("delta")) {
				out.text.extend(str_at(delta, "content"));
				out.text.extend(str_at(delta, "refusal"));
				out.reasoning.extend(str_at(delta, "reasoning"));
				out.reasoning.extend(str_at(delta, "reasoning_content"));
				for detail in delta
					.get("reasoning_details")
					.and_then(|d| d.as_array())
					.into_iter()
					.flatten()
				{
					let field = match detail.get("type").and_then(|t| t.as_str()) {
						Some("reasoning.text") => "text",
						Some("reasoning.summary") => "summary",
						_ => continue,
					};
					out.reasoning.extend(str_at(detail, field));
				}
			}
			return Some(out);
		}
		// Anthropic messages
		if let Some(delta) = v.get("delta").or_else(|| v.get("content_block")) {
			if let Some(text) = str_at(delta, "text") {
				out.text = text;
				return Some(out);
			}
			if let Some(thinking) = str_at(delta, "thinking") {
				out.reasoning = thinking;
				return Some(out);
			}
		}
		// Gemini
		if let Some(candidates) = v.get("candidates").and_then(|c| c.as_array()) {
			for part in candidates
				.iter()
				.filter_map(|c| c.get("content")?.get("parts")?.as_array())
				.flatten()
			{
				let Some(text) = part.get("text").and_then(|t| t.as_str()) else {
					continue;
				};
				if part.get("thought").and_then(|t| t.as_bool()) == Some(true) {
					out.reasoning.push_str(text);
				} else {
					out.text.push_str(text);
				}
			}
			return Some(out);
		}
		None
	}
}

impl http_body::Body for GuardedSseBody {
	type Data = Bytes;
	type Error = crate::http::Error;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
		let mut this = self.project();

		loop {
			match this.state {
				// -----------------------------------------------------------------
				// Flushing: yield held frames one at a time.
				// -----------------------------------------------------------------
				GuardedBodyState::Flushing { queue, eof } => {
					if let Some(frame) = queue.pop_front() {
						return Poll::Ready(Some(Ok(Frame::data(frame))));
					} else if *eof {
						*this.state = GuardedBodyState::Done;
						return Poll::Ready(None);
					} else {
						*this.state = GuardedBodyState::Buffering;
					}
				},
				// -----------------------------------------------------------------
				// Blocked: yield synthetic error event, then done.
				// -----------------------------------------------------------------
				GuardedBodyState::Blocked(_) => {
					let GuardedBodyState::Blocked(blocked) =
						std::mem::replace(this.state, GuardedBodyState::Done)
					else {
						unreachable!()
					};
					return Poll::Ready(Some(Ok(Frame::data(guardrail_blocked_sse_bytes(blocked)))));
				},
				// -----------------------------------------------------------------
				// Done: stream exhausted.
				// -----------------------------------------------------------------
				GuardedBodyState::Done => {
					return Poll::Ready(None);
				},
				// -----------------------------------------------------------------
				// Evaluating: poll the guardrail future for the current window.
				// -----------------------------------------------------------------
				GuardedBodyState::Evaluating { fut, eof } => match fut.as_mut().poll(cx) {
					Poll::Pending => return Poll::Pending,
					Poll::Ready((evaluators, blocked_body)) => {
						*this.evaluators = evaluators;
						if let Some(body) = blocked_body {
							this.held_frames.clear();
							*this.held_bytes = 0;
							*this.state = GuardedBodyState::Blocked(body);
						} else {
							let queue = if *eof {
								*this.held_bytes = 0;
								std::mem::take(this.held_frames)
							} else {
								take_decoded(this.held_frames, this.held_bytes, this.decode_buffer.len())
							};
							*this.state = GuardedBodyState::Flushing { queue, eof: *eof };
						}
					},
				},
				// -----------------------------------------------------------------
				// Buffering: read from upstream, holding frames until threshold.
				// -----------------------------------------------------------------
				GuardedBodyState::Buffering => {
					match this.inner.as_mut().poll_frame(cx) {
						Poll::Pending => return Poll::Pending,
						Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e))),
						Poll::Ready(Some(Ok(frame))) => {
							let data = match frame.into_data() {
								Ok(data) => data,
								Err(frame) => return Poll::Ready(Some(Ok(frame))),
							};
							*this.held_bytes += data.len();
							this.decode_buffer.extend_from_slice(&data);
							this.held_frames.push_back(data);
							while let Some(sse_frame) = this
								.sse_decoder
								.decode(this.decode_buffer)
								.expect("decoding SSE fails only at end of stream")
							{
								take_text_delta(sse_frame, this.pending_text, this.evaluated_refusals);
							}

							let over_limit = *this.held_bytes >= *this.buffer_limit;
							if this.pending_text.len() >= *this.eval_threshold || over_limit {
								// An incomplete event can fill the buffer before we have any text to evaluate.
								if this.pending_text.is_empty() {
									let queue =
										take_decoded(this.held_frames, this.held_bytes, this.decode_buffer.len());
									*this.state = GuardedBodyState::Flushing { queue, eof: false };
									continue;
								}
								let windows = this.pending_text.take_windows(this.overlap_tail);
								let evaluators = std::mem::take(this.evaluators);
								let fut: EvalFuture = Box::pin(evaluate_windows(evaluators, windows));
								*this.state = GuardedBodyState::Evaluating { fut, eof: false };
							}
						},
						Poll::Ready(None) => {
							loop {
								match this.sse_decoder.decode_eof(this.decode_buffer) {
									Ok(Some(sse_frame)) => {
										take_text_delta(sse_frame, this.pending_text, this.evaluated_refusals)
									},
									Ok(None) => break,
									Err(e) => {
										warn!("SSE decode error at EOF in streaming guardrail body: {e}");
										break;
									},
								}
							}

							if this.pending_text.is_empty() {
								let queue = std::mem::take(this.held_frames);
								*this.held_bytes = 0;
								*this.state = GuardedBodyState::Flushing { queue, eof: true };
								continue;
							}

							let windows = this.pending_text.take_windows(this.overlap_tail);
							let evaluators = std::mem::take(this.evaluators);
							let fut: EvalFuture = Box::pin(evaluate_windows(evaluators, windows));
							*this.state = GuardedBodyState::Evaluating { fut, eof: true };
						},
					}
				},
			}
		}
	}
}

/// Takes the held frames up to the end of the last decoded event. The `undecoded` bytes at the end
/// belong to an event not yet evaluated, so they stay held.
fn take_decoded(
	held_frames: &mut VecDeque<Bytes>,
	held_bytes: &mut usize,
	undecoded: usize,
) -> VecDeque<Bytes> {
	let mut release = *held_bytes - undecoded;
	if release == 0 {
		return VecDeque::new();
	}

	*held_bytes = undecoded;
	if undecoded == 0 {
		return std::mem::take(held_frames);
	}

	let mut queue = VecDeque::new();
	while release > 0 {
		let mut frame = held_frames
			.pop_front()
			.expect("held frames cover the decoded bytes");
		if frame.len() > release {
			queue.push_back(frame.split_to(release));
			held_frames.push_front(frame);
			break;
		}
		release -= frame.len();
		queue.push_back(frame);
	}
	queue
}

/// An oversized event isn't evaluated, but its bytes are still forwarded.
fn take_text_delta(
	frame: SseFrame,
	pending_text: &mut ResponseDelta,
	evaluated_refusals: &mut EvaluatedRefusals,
) {
	match frame {
		SseFrame::Event(data) => {
			if let Some(delta) = GuardedSseBody::extract_text_delta(data, evaluated_refusals) {
				pending_text.append(delta);
			}
		},
		SseFrame::TooLarge => {
			warn!("SSE event over the buffer limit in streaming guardrail body; not evaluated")
		},
	}
}

#[cfg(test)]
mod tests {
	use http_body_util::BodyExt as _;

	use super::*;

	struct RecordingEvaluator(Arc<std::sync::Mutex<Vec<String>>>);

	impl StreamingEvaluator for RecordingEvaluator {
		fn evaluate<'a>(
			&'a mut self,
			window: &'a str,
		) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
			self.0.lock().unwrap().push(window.to_string());
			Box::pin(async move { Ok(None) })
		}
	}

	struct PassEvaluator;

	impl StreamingEvaluator for PassEvaluator {
		fn evaluate<'a>(
			&'a mut self,
			_window: &'a str,
		) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
			Box::pin(async move { Ok(None) })
		}
	}

	struct BlockEvaluator;

	impl StreamingEvaluator for BlockEvaluator {
		fn evaluate<'a>(
			&'a mut self,
			_window: &'a str,
		) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
			Box::pin(async move {
				Ok(Some(StreamingGuardrailOutcome::Blocked(
					Bytes::from_static(b"blocked"),
				)))
			})
		}
	}

	struct PatternEvaluator {
		pattern: regex::Regex,
	}

	impl StreamingEvaluator for PatternEvaluator {
		fn evaluate<'a>(
			&'a mut self,
			window: &'a str,
		) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
			Box::pin(async move {
				if self.pattern.is_match(window) {
					return Ok(Some(StreamingGuardrailOutcome::Blocked(
						Bytes::from_static(b"blocked"),
					)));
				}
				Ok(None)
			})
		}
	}

	struct ErrorEvaluator {
		mode: crate::llm::policy::FailureMode,
	}

	impl StreamingEvaluator for ErrorEvaluator {
		fn failure_mode(&self) -> crate::llm::policy::FailureMode {
			self.mode
		}

		fn evaluate<'a>(
			&'a mut self,
			_window: &'a str,
		) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>> {
			Box::pin(async move { Err(anyhow::anyhow!("simulated evaluator error")) })
		}
	}

	#[rstest::rstest]
	#[case::anthropic(
		r#"{"type":"error","error":{"message":"no"}}"#,
		"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"no\"}}\n\n"
	)]
	#[case::openai(
		"{\n\"error\": {\"message\": \"no\"}\n}",
		"data: {\"error\":{\"message\":\"no\"}}\n\n"
	)]
	#[case::responses(
		r#"{"type":"error","code":"blocked","message":"no"}"#,
		"event: error\ndata: {\"type\":\"error\",\"code\":\"blocked\",\"message\":\"no\"}\n\n"
	)]
	#[case::bare_error(
		r#"{"type":"permission_error","message":"no"}"#,
		"data: {\"error\":{\"type\":\"permission_error\",\"message\":\"no\"}}\n\n"
	)]
	#[case::plain_text(
		"no",
		"data: {\"error\":{\"type\":\"guardrail_blocked\",\"code\":\"guardrail_intervention\",\"message\":\"no\"}}\n\n"
	)]
	fn rejection_stream_event(#[case] body: &'static str, #[case] expected: &str) {
		let event = guardrail_blocked_sse_bytes(StreamingGuardrailOutcome::Blocked(body.into()));
		assert_eq!(event, expected);
	}

	fn sse_bytes(content: &str) -> Bytes {
		Bytes::from(format!("data: {}\n\n", content))
	}

	fn delta_bytes(text: &str) -> Bytes {
		sse_bytes(&format!(
			"{{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}",
			text
		))
	}

	fn make_body(chunks: Vec<Bytes>) -> agent_http::RawBody {
		use std::convert::Infallible;

		use futures_util::stream;
		let stream = stream::iter(chunks.into_iter().map(Ok::<Bytes, Infallible>));
		agent_http::RawBody::from_stream(stream)
	}

	fn contains(haystack: &[u8], needle: &[u8]) -> bool {
		haystack.windows(needle.len()).any(|w| w == needle)
	}

	#[tokio::test]
	async fn test_pass_through() {
		let chunk = delta_bytes("hello");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk.clone(), done.clone()]);

		let guarded = GuardedSseBody::new(body, vec![Box::new(PassEvaluator)], 1024 * 1024, None);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(bytes.starts_with(&chunk));
	}

	#[tokio::test]
	async fn test_block() {
		let chunk = delta_bytes("bad content");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk, done]);

		let guarded = GuardedSseBody::new(body, vec![Box::new(BlockEvaluator)], 1024 * 1024, None);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"bad content"));
	}

	fn pattern_evaluator(pattern: &str) -> PatternEvaluator {
		PatternEvaluator {
			pattern: regex::Regex::new(pattern).unwrap(),
		}
	}

	#[tokio::test]
	async fn test_regex_blocks_matching_response() {
		let chunk = delta_bytes("my SSN is 123-45-6789");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk, done]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("SSN"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"SSN"));
	}

	fn gemini_delta_bytes(text: &str, thought: &str) -> Bytes {
		sse_bytes(&format!(
			"{{\"candidates\":[{{\"content\":{{\"role\":\"model\",\"parts\":[{{\"text\":\"{}\",\"thought\":true}},{{\"text\":\"{}\"}}]}}}}]}}",
			thought, text
		))
	}

	#[tokio::test]
	async fn test_gemini_sse_text_is_evaluated() {
		let chunk1 = gemini_delta_bytes("my SSN", "planning the answer");
		let chunk2 = gemini_delta_bytes(" is 123-45-6789", "still planning");
		let body = make_body(vec![chunk1, chunk2]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("SSN is"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"123-45-6789"));
	}

	#[tokio::test]
	async fn test_crlf_split_between_reads_is_evaluated() {
		let crlf = |chunk: Bytes| {
			String::from_utf8(chunk.to_vec())
				.unwrap()
				.replace('\n', "\r\n")
		};
		let input = crlf(gemini_delta_bytes("my SSN", "")) + &crlf(gemini_delta_bytes(" is 1", ""));
		let split = input.find("\r\n\r\n").unwrap() + 3;
		let body = make_body(vec![
			Bytes::from(input[..split].to_string()),
			Bytes::from(input[split..].to_string()),
		]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("SSN is"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"SSN"));
	}

	#[tokio::test]
	async fn test_text_after_an_oversized_event_is_evaluated() {
		let mut chunk = delta_bytes(&"x".repeat(300)).to_vec();
		chunk.extend_from_slice(&delta_bytes("my SSN is 1"));
		let body = make_body(vec![Bytes::from(chunk)]);

		let guarded = GuardedSseBody::new(body, vec![Box::new(pattern_evaluator("SSN is"))], 256, None);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"SSN"));
	}

	fn gemini_candidates_bytes(candidates: serde_json::Value) -> Bytes {
		sse_bytes(&serde_json::json!({ "candidates": candidates }).to_string())
	}

	#[tokio::test]
	async fn test_gemini_sse_evaluates_every_candidate() {
		// candidateCount is client-controlled: the guard-relevant text sits in candidates[1]
		// behind a candidates[0] that only carries a thought part.
		let chunk = gemini_candidates_bytes(serde_json::json!([
			{ "content": { "role": "model", "parts": [{ "text": "planning", "thought": true }] } },
			{ "content": { "role": "model", "parts": [{ "text": "my SSN is 123-45-6789" }] } }
		]));
		let body = make_body(vec![chunk]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("SSN"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"123-45-6789"));
	}

	#[tokio::test]
	async fn test_gemini_sse_scans_past_a_candidate_without_content() {
		// A candidate can carry only a finishReason; that must not end the scan.
		let chunk = gemini_candidates_bytes(serde_json::json!([
			{ "finishReason": "STOP" },
			{ "content": { "role": "model", "parts": [{ "text": "forbidden words" }] } }
		]));
		let body = make_body(vec![chunk]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"forbidden"));
	}

	fn text_delta(chunk: serde_json::Value) -> Option<Vec<String>> {
		GuardedSseBody::extract_text_delta(
			Bytes::from(chunk.to_string()),
			&mut EvaluatedRefusals::default(),
		)
		.map(|mut delta| delta.take_windows(&mut ResponseDelta::default()))
	}

	fn refusal_delta(output: u64, content: u64, text: &str) -> serde_json::Value {
		serde_json::json!({"type": "response.refusal.delta", "output_index": output,
			"content_index": content, "delta": text})
	}

	fn refusal_done(output: u64, content: u64, text: &str) -> serde_json::Value {
		serde_json::json!({"type": "response.refusal.done", "output_index": output,
			"content_index": content, "refusal": text})
	}

	fn refusal_part_done(output: u64, content: u64, text: &str) -> serde_json::Value {
		serde_json::json!({"type": "response.content_part.done", "output_index": output,
			"content_index": content, "part": {"type": "refusal", "refusal": text}})
	}

	#[rstest::rstest]
	#[case::streamed(
		vec![refusal_delta(0, 0, "N"), refusal_delta(0, 0, "o."), refusal_done(0, 0, "No."), refusal_part_done(0, 0, "No.")],
		"No.",
	)]
	#[case::final_events(vec![refusal_done(0, 0, "No."), refusal_part_done(0, 0, "No.")], "No.")]
	#[case::final_part(vec![refusal_part_done(0, 0, "No.")], "No.")]
	#[case::empty_events_before_final_part(
		vec![refusal_delta(0, 0, ""), refusal_done(0, 0, ""), refusal_part_done(0, 0, "No.")],
		"No.",
	)]
	#[case::parts_finish_after_all_deltas(
		vec![refusal_delta(0, 0, "No."), refusal_delta(0, 1, "Never."), refusal_done(0, 0, "No."), refusal_done(0, 1, "Never.")],
		"No.Never.",
	)]
	#[case::same_content_index_in_the_next_item(
		vec![refusal_delta(0, 0, "No."), refusal_done(0, 0, "No."), refusal_part_done(1, 0, "Never.")],
		"No.Never.",
	)]
	#[case::missing_indexes(
		vec![
			serde_json::json!({"type": "response.refusal.done", "refusal": "No."}),
			serde_json::json!({"type": "response.refusal.done", "refusal": "Never."}),
		],
		"No.Never.",
	)]
	#[case::text_part(
		vec![serde_json::json!({"type": "response.content_part.done", "output_index": 0, "content_index": 0,
			"part": {"type": "output_text", "text": "Hi"}})],
		"",
	)]
	#[tokio::test]
	async fn evaluates_each_refusal_once(
		#[case] events: Vec<serde_json::Value>,
		#[case] expected: &str,
	) {
		let sent: Vec<Bytes> = events
			.iter()
			.map(|event| sse_bytes(&event.to_string()))
			.collect();
		let windows = Arc::new(std::sync::Mutex::new(Vec::new()));
		let guarded = GuardedSseBody::new(
			make_body(sent.clone()),
			vec![Box::new(RecordingEvaluator(windows.clone()))],
			1024 * 1024,
			None,
		);
		assert_eq!(guarded.collect().await.unwrap().to_bytes(), sent.concat());
		assert_eq!(windows.lock().unwrap().concat(), expected);
	}

	#[test]
	fn evaluated_refusals_stay_bounded() {
		let mut evaluated = EvaluatedRefusals::default();
		for content in 0..3 * MAX_EVALUATED_REFUSALS as u64 {
			assert!(evaluated.insert(&refusal_delta(0, content, "No.")));
			assert!(!evaluated.insert(&refusal_done(0, content, "No.")));
			assert!(evaluated.0.len() <= MAX_EVALUATED_REFUSALS);
		}
		evaluated.finish_item(&serde_json::json!({"output_index": 0}));
		assert!(evaluated.0.is_empty());
	}

	#[test]
	fn test_extract_text_delta_matches_one_arm_per_chunk_shape() {
		assert_eq!(
			text_delta(serde_json::json!({ "type": "response.output_text.delta", "delta": "a" })),
			Some(vec!["a".to_string()])
		);
		assert_eq!(
			text_delta(serde_json::json!({ "choices": [{ "delta": { "content": "b" } }] })),
			Some(vec!["b".to_string()])
		);
		assert_eq!(
			text_delta(serde_json::json!({ "type": "content_block_delta", "delta": { "text": "c" } })),
			Some(vec!["c".to_string()])
		);
		assert_eq!(
			text_delta(serde_json::json!({
				"candidates": [
					{ "content": { "parts": [{ "text": "d" }] } },
					{ "content": { "parts": [{ "text": "e" }, { "text": "skip", "thought": true }] } }
				]
			})),
			Some(vec!["skip".to_string(), "de".to_string()])
		);
		assert_eq!(text_delta(serde_json::json!({ "usageMetadata": {} })), None);
	}

	#[tokio::test]
	async fn test_gemini_sse_evaluates_thought_parts() {
		let chunk = gemini_delta_bytes("all good", "forbidden");
		let body = make_body(vec![chunk.clone()]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(!contains(&bytes, b"forbidden"));
		assert!(contains(&bytes, b"guardrail_blocked"));
	}

	#[rstest::rstest]
	#[case::responses(serde_json::json!({"type": "response.reasoning_text.delta", "delta": "forbidden"}))]
	#[case::responses_summary(serde_json::json!({"type": "response.reasoning_summary_text.delta", "delta": "forbidden"}))]
	#[case::completions(serde_json::json!({"choices": [{"delta": {"reasoning": "forbidden", "content": "fine"}}]}))]
	#[case::completions_reasoning_content(serde_json::json!({"choices": [{"delta": {"reasoning_content": "forbidden", "content": null}}]}))]
	#[case::completions_details(serde_json::json!({"choices": [{"delta": {"reasoning_details": [{"type": "reasoning.text", "text": "forbidden"}]}}]}))]
	#[case::completions_summary(serde_json::json!({"choices": [{"delta": {"reasoning_details": [{"type": "reasoning.summary", "summary": "forbidden"}]}}]}))]
	#[case::second_choice(serde_json::json!({"choices": [{"delta": {"content": "fine"}}, {"delta": {"reasoning_content": "forbidden"}}]}))]
	#[case::anthropic(serde_json::json!({"type": "content_block_delta", "delta": {"type": "thinking_delta", "thinking": "forbidden"}}))]
	#[case::anthropic_start(serde_json::json!({"type": "content_block_start", "content_block": {"type": "thinking", "thinking": "forbidden", "signature": "opaque"}}))]
	#[case::responses_refusal(serde_json::json!({"type": "response.refusal.delta", "delta": "forbidden"}))]
	#[case::responses_final_refusal(serde_json::json!({"type": "response.refusal.done", "refusal": "forbidden"}))]
	#[case::responses_final_refusal_part(serde_json::json!({"type": "response.content_part.done", "output_index": 0, "content_index": 0, "part": {"type": "refusal", "refusal": "forbidden"}}))]
	#[case::completions_refusal(serde_json::json!({"choices": [{"delta": {"content": null, "refusal": "forbidden"}}]}))]
	#[tokio::test]
	async fn reasoning_or_refusal_delta_is_blocked_before_forwarding(
		#[case] chunk: serde_json::Value,
	) {
		let chunk = sse_bytes(&chunk.to_string());
		// Exercise partial SSE frames as well as reasoning-only responses at EOF.
		let split = chunk.len() / 2;
		let body = make_body(vec![chunk.slice(..split), chunk.slice(split..)]);
		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
		);
		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"forbidden"));
	}

	#[rstest::rstest]
	#[case::reasoning(false)]
	#[case::answer(true)]
	#[tokio::test]
	async fn interleaved_reasoning_preserves_overlap(#[case] match_answer: bool) {
		let chunks: Vec<_> = [("credit", "fine"), (" card", "also fine")]
			.into_iter()
			.map(|(a, r)| {
				if match_answer {
					gemini_delta_bytes(a, r)
				} else {
					gemini_delta_bytes(r, a)
				}
			})
			.collect();
		// Check both a single window at EOF and a match spanning evaluation windows.
		for threshold in [4, DEFAULT_EVAL_THRESHOLD] {
			let guarded = GuardedSseBody::with_threshold(
				make_body(chunks.clone()),
				vec![Box::new(pattern_evaluator("credit card"))],
				1024 * 1024,
				None,
				threshold,
			);
			let bytes = guarded.collect().await.unwrap().to_bytes();
			assert!(contains(&bytes, b"guardrail_blocked"));
			assert!(!contains(&bytes, b" card"));
		}
	}

	#[tokio::test]
	async fn reasoning_and_answer_do_not_match_across_streams() {
		let guarded = GuardedSseBody::new(
			make_body(vec![gemini_delta_bytes("card", "credit")]),
			vec![Box::new(pattern_evaluator(r"credit\s*card"))],
			1024 * 1024,
			None,
		);
		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(!contains(&bytes, b"guardrail_blocked"));
	}

	#[tokio::test]
	async fn opaque_reasoning_is_not_scanned() {
		let chunks = vec![
			sse_bytes(
				r#"{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"forbidden"}}"#,
			),
			sse_bytes(
				r#"{"type":"content_block_start","content_block":{"type":"redacted_thinking","data":"forbidden"}}"#,
			),
			sse_bytes(
				r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.encrypted","data":"forbidden"}]}}]}"#,
			),
		];
		let expected: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
		let guarded = GuardedSseBody::new(
			make_body(chunks),
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
		);
		assert_eq!(
			guarded.collect().await.unwrap().to_bytes().as_ref(),
			expected
		);
	}

	#[tokio::test]
	async fn test_regex_passes_non_matching_response() {
		let chunk = delta_bytes("hello world");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk.clone(), done]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("SSN"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(bytes.starts_with(&chunk));
		assert!(!contains(&bytes, b"guardrail_blocked"));
	}

	#[tokio::test]
	async fn test_regex_accumulates_within_batch() {
		let chunk1 = delta_bytes("my credit");
		let chunk2 = delta_bytes(" card");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk1, chunk2, done]);

		let guarded = GuardedSseBody::new(
			body,
			vec![Box::new(pattern_evaluator("credit card"))],
			1024 * 1024,
			None,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"credit"));
	}

	#[tokio::test]
	async fn test_windowed_incremental_flush_then_block() {
		let chunk1 = delta_bytes("this part is fine");
		let chunk2 = delta_bytes("forbidden words here");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk1.clone(), chunk2, done]);

		let guarded = GuardedSseBody::with_threshold(
			body,
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
			4,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"this part is fine"));
		assert!(!contains(&bytes, b"forbidden"));
		assert!(contains(&bytes, b"guardrail_blocked"));
	}

	#[test]
	fn full_release_reuses_the_held_frame_storage() {
		let mut frames: VecDeque<Bytes> =
			[Bytes::from_static(b"abc"), Bytes::from_static(b"def")].into();
		let mut held = 6;
		let first = std::ptr::from_ref(&frames[0]);
		let released = take_decoded(&mut frames, &mut held, 0);
		assert_eq!(held, 0);
		assert!(frames.is_empty());
		assert_eq!(released.len(), 2);
		assert_eq!(first, std::ptr::from_ref(&released[0]));
	}

	#[tokio::test]
	async fn test_event_split_across_frames_is_held_until_evaluated() {
		let fine = delta_bytes("this part is fine");
		let blocked = delta_bytes("forbidden words here");
		let split = blocked.windows(5).position(|w| w == b"words").unwrap();
		let first = [fine.as_ref(), &blocked[..split]].concat();
		let body = make_body(vec![
			Bytes::from(first),
			blocked.slice(split..),
			sse_bytes("[DONE]"),
		]);

		let guarded = GuardedSseBody::with_threshold(
			body,
			vec![Box::new(pattern_evaluator("forbidden"))],
			1024 * 1024,
			None,
			4,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		let expected = [
			fine,
			guardrail_blocked_sse_bytes(StreamingGuardrailOutcome::Blocked("blocked".into())),
		]
		.concat();
		assert_eq!(bytes, expected);
	}

	#[tokio::test]
	async fn test_overlap_catches_boundary_spanning_pattern() {
		let chunk1 = delta_bytes("my credit");
		let chunk2 = delta_bytes(" card number");
		let done = sse_bytes("[DONE]");
		let body = make_body(vec![chunk1, chunk2, done]);

		let guarded = GuardedSseBody::with_threshold(
			body,
			vec![Box::new(pattern_evaluator("credit card"))],
			1024 * 1024,
			None,
			4,
		);

		let bytes = guarded.collect().await.unwrap().to_bytes();
		assert!(contains(&bytes, b"guardrail_blocked"));
		assert!(!contains(&bytes, b"card number"));
	}

	#[test]
	fn test_tail_chars_respects_utf8_boundaries() {
		let s = "héllo wörld";
		let t = tail_chars(s, 4);
		assert!(t.len() <= 4);
		assert!(s.ends_with(t));
		let s2 = "aé";
		assert_eq!(tail_chars(s2, 1), "");
		assert_eq!(tail_chars(s2, 2), "é");
	}

	#[tokio::test]
	async fn evaluate_window_fail_closed_blocks_on_error() {
		use crate::llm::policy::FailureMode;
		let mut evs: Vec<Box<dyn StreamingEvaluator>> = vec![Box::new(ErrorEvaluator {
			mode: FailureMode::FailClosed,
		})];
		assert_eq!(
			evaluate_window(&mut evs, "some text")
				.await
				.map(|StreamingGuardrailOutcome::Blocked(body)| body)
				.as_deref(),
			Some(&b"Content blocked by guardrail policy"[..])
		);
	}

	#[tokio::test]
	async fn evaluate_window_fail_open_passes_on_error() {
		use crate::llm::policy::FailureMode;
		let mut evs: Vec<Box<dyn StreamingEvaluator>> = vec![Box::new(ErrorEvaluator {
			mode: FailureMode::FailOpen,
		})];
		assert!(evaluate_window(&mut evs, "some text").await.is_none());
	}
}
