//! Drive each route one upstream piece at a time and check client events, termination and telemetry.

use std::collections::VecDeque;
use std::fmt::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use agent_core::strng;
use agent_http::Body;
use bytes::Bytes;
use http_body::Body as _;
use rstest::rstest;
use serde_json::{Value, json};

use super::serve::MAX_FRAMES_PER_POLL;
use crate::conversion::ir::{CapturedDrops, capture_drops};
use crate::parse::transform::MAX_BATCH_BYTES;
use crate::{
	CacheTokenConvention, InputFormat, LLMInfo, LLMRequest, LLMResponse, LogContentFields,
	StreamingUsageGuard, StreamingUsageReporter,
};

mod agreement;

// TODO(mk): Share lifecycle tests across routes as they move onto `serve`.
mod bedrock_events;
mod bedrock_to_completions;
mod bedrock_to_messages;
mod bedrock_to_responses;
mod completions_to_messages;
mod completions_to_responses;
mod gemini_events;
mod gemini_to_completions;
mod gemini_to_messages;
mod gemini_to_responses;
mod messages_events;
mod messages_to_completions;
mod messages_to_responses;
mod responses_to_completions;
mod responses_to_messages;

const DONE: &str = "[DONE]";
const RESPONSES_TERMINAL_EVENTS: [&str; 3] = [
	"response.completed",
	"response.incomplete",
	"response.failed",
];
const LOG_ALL: LogContentFields = LogContentFields {
	completion: true,
	tool_calls: true,
};

struct Output {
	/// The client events written after each piece, with `[DONE]` as a string.
	after: Vec<Vec<Value>>,
	/// The client events written once the provider's body ended.
	at_end: Vec<Value>,
	text: String,
	/// The size of each data frame the client got.
	frame_sizes: Vec<usize>,
	error: Option<String>,
	telemetry: LLMResponse,
	/// What the translation logged as dropped.
	dropped: CapturedDrops,
}

impl Output {
	fn sent(&self) -> Vec<&Value> {
		self.after.iter().flatten().chain(&self.at_end).collect()
	}

	fn types(&self) -> Vec<&str> {
		self
			.sent()
			.into_iter()
			.map(|event| event["type"].as_str().unwrap())
			.collect()
	}

	fn of_type(&self, kind: &str) -> Vec<&Value> {
		self
			.sent()
			.into_iter()
			.filter(|event| event["type"] == kind)
			.collect()
	}

	fn terminal(&self) -> &Value {
		let terminal: Vec<&Value> = self
			.sent()
			.into_iter()
			.filter(|event| RESPONSES_TERMINAL_EVENTS.contains(&event["type"].as_str().unwrap()))
			.collect();
		assert_eq!(terminal.len(), 1, "{:?}", self.types());
		terminal[0]
	}
}

enum Piece {
	Data(Vec<u8>),
	Fail,
}

fn event(value: &Value) -> Piece {
	Piece::Data(format!("data: {value}\n\n").into_bytes())
}

fn raw(text: &str) -> Piece {
	Piece::Data(text.as_bytes().to_vec())
}

fn together(pieces: Vec<Piece>) -> Piece {
	Piece::Data(
		pieces
			.into_iter()
			.flat_map(|piece| match piece {
				Piece::Data(data) => data,
				Piece::Fail => panic!("a failed body has no data to share a chunk"),
			})
			.collect(),
	)
}

/// With `close` disabled, drop the client body while upstream is still open.
fn drive(
	translate: impl FnOnce(Body, StreamingUsageGuard) -> Body,
	pieces: Vec<Piece>,
	close: bool,
) -> Output {
	let (mut output, dropped) = capture_drops(|| drive_uncaptured(translate, pieces, close));
	output.dropped = dropped;
	output
}

fn drive_uncaptured(
	translate: impl FnOnce(Body, StreamingUsageGuard) -> Body,
	pieces: Vec<Piece>,
	close: bool,
) -> Output {
	let (info, log) = log();
	let upstream = Upstream::default();
	let mut body = translate(upstream.body(), log);
	let mut text = String::new();
	let mut frame_sizes = Vec::new();
	let mut after = Vec::new();
	let mut error = None;
	let mut ended = false;
	for piece in pieces {
		upstream.push(match piece {
			Piece::Data(data) => Ok(Bytes::from(data)),
			Piece::Fail => Err(std::io::Error::other("upstream failed")),
		});
		let mut events = Vec::new();
		if !ended {
			ended = read(
				&mut body,
				&mut events,
				&mut text,
				&mut frame_sizes,
				&mut error,
			);
		}
		after.push(events);
	}
	let mut at_end = Vec::new();
	if close {
		upstream.close();
		if !ended {
			ended = read(
				&mut body,
				&mut at_end,
				&mut text,
				&mut frame_sizes,
				&mut error,
			);
		}
		assert!(ended, "the client body ends once the provider's body does");
	}
	drop(body);
	let telemetry = info.lock().unwrap().response.clone();
	Output {
		after,
		at_end,
		text,
		frame_sizes,
		error,
		telemetry,
		dropped: CapturedDrops::default(),
	}
}

/// A log for a streamed Chat Completions request, and what it records.
fn log() -> (Arc<Mutex<LLMInfo>>, StreamingUsageGuard) {
	let info = Arc::new(Mutex::new(LLMInfo::new(
		LLMRequest {
			input_format: InputFormat::Completions,
			cache_convention: CacheTokenConvention::pending(),
			request_model: strng::literal!("input-model"),
			streaming: true,
			..Default::default()
		},
		LLMResponse::default(),
	)));
	let log = StreamingUsageGuard::new(Box::new(Reporter(info.clone())));
	(info, log)
}

/// Reads the client body until it waits for the provider. Returns whether it ended.
///
/// A self-wake can mean the poll hit its frame limit. Poll again before feeding more input.
fn read(
	body: &mut Body,
	events: &mut Vec<Value>,
	sent: &mut String,
	frame_sizes: &mut Vec<usize>,
	error: &mut Option<String>,
) -> bool {
	let woken = Arc::new(Woken::default());
	let waker = Waker::from(woken.clone());
	let mut cx = Context::from_waker(&waker);
	loop {
		woken.0.store(false, Ordering::SeqCst);
		match Pin::new(&mut *body).poll_frame(&mut cx) {
			Poll::Pending if woken.0.load(Ordering::SeqCst) => {},
			Poll::Pending => return false,
			Poll::Ready(None) => return true,
			Poll::Ready(Some(Err(e))) => {
				*error = Some(e.to_string());
				return true;
			},
			Poll::Ready(Some(Ok(frame))) => {
				let Ok(data) = frame.into_data() else {
					continue;
				};
				assert!(
					data.is_unique(),
					"the translation keeps no reference to a frame it sent"
				);
				frame_sizes.push(data.len());
				let text = String::from_utf8(data.to_vec()).unwrap();
				assert!(text.ends_with("\n\n"), "whole client events: {text:?}");
				sent.push_str(&text);
				events.extend(
					text
						.lines()
						.filter_map(|line| line.strip_prefix("data: "))
						.map(|data| match data {
							DONE => Value::from(DONE),
							data => serde_json::from_str(data).unwrap(),
						}),
				);
			},
		}
	}
}

#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
	fn wake(self: Arc<Self>) {
		self.0.store(true, Ordering::SeqCst);
	}
}

#[derive(Clone, Default)]
struct Upstream(Arc<Mutex<Pieces>>);

#[derive(Default)]
struct Pieces {
	waiting: VecDeque<Result<Bytes, std::io::Error>>,
	closed: bool,
}

impl Upstream {
	fn body(&self) -> Body {
		let upstream = self.0.clone();
		Body::from_stream(futures_util::stream::poll_fn(move |_| {
			let mut pieces = upstream.lock().unwrap();
			match pieces.waiting.pop_front() {
				Some(piece) => Poll::Ready(Some(piece)),
				None if pieces.closed => Poll::Ready(None),
				None => Poll::Pending,
			}
		}))
	}

	fn push(&self, piece: Result<Bytes, std::io::Error>) {
		self.0.lock().unwrap().waiting.push_back(piece);
	}

	fn waiting(&self) -> usize {
		self.0.lock().unwrap().waiting.len()
	}

	fn close(&self) {
		self.0.lock().unwrap().closed = true;
	}
}

struct Reporter(Arc<Mutex<LLMInfo>>);

impl StreamingUsageReporter for Reporter {
	fn update(&self, f: &mut dyn FnMut(&mut LLMInfo)) {
		f(&mut self.0.lock().unwrap());
	}
	fn report_usage(&mut self) {}
}

fn gaps(telemetry: &LLMResponse) -> u64 {
	telemetry
		.inter_chunk_latencies
		.iter()
		.map(|(count, _)| count)
		.sum()
}

const LIMIT: usize = 1024 * 1024;

/// The final group contains events emitted at EOF.
fn events_by_piece(output: &Output, describe: fn(&Value) -> String) -> Vec<Vec<String>> {
	output
		.after
		.iter()
		.chain([&output.at_end])
		.map(|events| events.iter().map(describe).collect())
		.collect()
}

fn telemetry(output: &Output) -> Value {
	serde_json::to_value(&output.telemetry).unwrap()
}

fn assert_chunk_boundaries_preserve_reply(
	run: impl Fn(Vec<Piece>) -> Output,
	pieces: impl Fn() -> Vec<Piece>,
) -> Value {
	let Piece::Data(data) = together(pieces()) else {
		unreachable!("pieces in one are data");
	};
	let fragments = data
		.chunks(5)
		.map(|bytes| Piece::Data(bytes.to_vec()))
		.collect();
	let runs = [
		run(pieces()),
		run(vec![Piece::Data(data.clone())]),
		run(fragments),
	];
	let provider = String::from_utf8_lossy(&data);
	let [apart, rest @ ..] = runs.map(|output| {
		(
			events_without_made_up_values(&output, &provider),
			telemetry_without_durations(&output),
			json!(output.dropped),
		)
	});
	for (events, log, dropped) in rest {
		assert_eq!(events, apart.0, "the client gets the same events");
		assert_eq!(log, apart.1, "the log is the same");
		assert_eq!(dropped, apart.2, "the drops are the same");
	}
	apart.1
}

fn events_without_timestamps(output: &Output) -> Vec<Value> {
	output
		.sent()
		.into_iter()
		.map(|event| {
			let mut event = event.clone();
			if let Some(fields) = event.as_object_mut() {
				fields.remove("created");
			}
			event
		})
		.collect()
}

/// The client's events without their times, with each ID the gateway made up named by the order it
/// first appeared. IDs the provider sent are kept.
fn events_without_made_up_values(output: &Output, provider: &str) -> Vec<Value> {
	let mut made_up = Vec::new();
	output
		.sent()
		.into_iter()
		.map(|event| {
			let mut event = event.clone();
			name_made_up(&mut event, provider, &mut made_up);
			event
		})
		.collect()
}

fn name_made_up(value: &mut Value, provider: &str, made_up: &mut Vec<String>) {
	match value {
		Value::Object(fields) => {
			fields.remove("created");
			fields.remove("created_at");
			for (key, field) in fields.iter_mut() {
				if let ("id" | "item_id" | "call_id", Value::String(id)) = (key.as_str(), &mut *field)
					&& !provider.contains(&format!("\"{id}\""))
				{
					let order = made_up
						.iter()
						.position(|seen| seen == id)
						.unwrap_or_else(|| {
							made_up.push(id.clone());
							made_up.len() - 1
						});
					*id = format!("made-up-{order}");
				} else {
					name_made_up(field, provider, made_up);
				}
			}
		},
		Value::Array(items) => items
			.iter_mut()
			.for_each(|item| name_made_up(item, provider, made_up)),
		_ => {},
	}
}

fn telemetry_without_durations(output: &Output) -> Value {
	let mut logged = telemetry(output);
	let fields = logged.as_object_mut().unwrap();
	fields.insert(
		"first_token".to_string(),
		json!(output.telemetry.first_token.is_some()),
	);
	fields.insert(
		"inter_chunk_latencies".to_string(),
		json!(gaps(&output.telemetry)),
	);
	logged
}
