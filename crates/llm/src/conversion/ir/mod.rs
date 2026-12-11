//! Owned request and reply models for typed-first translation.
//!
//! A reader decides what each wire part means; a writer decides how to encode it. Both record
//! what they leave out in one [`Drops`]. Streamed replies do not use these models yet.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::mem::DropGuard;

use serde_json::Value;

pub mod bedrock;
pub mod completions;
pub mod generate_content;
pub mod interactions;
pub mod messages;
pub mod responses;

/// Reads a wire value into an IR request or reply using the source format's context.
pub trait ReadIntoIr<Ir>: Sized {
	type Context<'a>;
	type Error;
	fn into_ir(self, ctx: Self::Context<'_>) -> Result<Ir, Self::Error>;
}

/// Writes an IR value to a wire format using the destination's context.
pub trait WriteFromIr<Ir>: Sized {
	type Context<'a>;
	type Error;
	fn from_ir(value: Ir, ctx: Self::Context<'_>) -> Result<Self, Self::Error>;
}

/// A chat request, as the client asked for it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Request {
	/// `None` when the client left the model to the gateway or provider.
	pub model: Option<String>,
	pub max_output_tokens: Option<usize>,
	pub speed: Option<Speed>,
	/// The capacity tier the client asked for, as sent, such as `priority` or `flex`. A faster
	/// tier also sets `speed`, for destinations that offer a speed instead.
	pub service_tier: Option<String>,
	/// The leading system prompt; later system turns stay in `history`.
	pub instructions: Option<Instructions>,
	pub history: Vec<Item>,
	pub temperature: Option<f32>,
	pub top_p: Option<f32>,
	pub top_k: Option<usize>,
	pub stop_sequences: Vec<String>,
	pub stream: bool,
	pub reasoning: Reasoning,
	pub output_format: Option<OutputFormat>,
	pub user_id: Option<String>,
	pub metadata: BTreeMap<String, String>,
	pub tools: Vec<Tool>,
	pub tool_choice: Option<ToolChoice>,
	pub parallel_tool_calls: Option<bool>,
	/// Request-wide automatic cache mark.
	pub cache: Option<CacheMark>,
}

/// Faster, pricier processing than the destination's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speed {
	Fast,
	Ultrafast,
}

/// The leading system prompt in the shape the client sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instructions {
	/// A plain string, which some destinations send in a different shape from a single part.
	Text(String),
	Parts(Vec<TextPart>),
}

/// One entry of the conversation history, in the order the client sent it.
///
/// A writer that needs turns treats consecutive entries from the same side as one turn: assistant
/// messages, reasoning and tool calls on one side; user messages and tool results on the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
	pub location: Location,
	pub kind: ItemKind,
}

/// What a history entry holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
	/// Text and media from one author, each part with its own location.
	Message {
		role: Role,
		parts: Vec<(Location, Part)>,
		/// Preserves the pre-IR choice of string or part array for a single text part.
		// TODO(mk): Remove once all routes use strings for eligible text.
		plain: bool,
	},
	Reasoning {
		text: String,
		signature: String,
	},
	RedactedReasoning {
		data: String,
	},
	ToolCall {
		id: String,
		name: String,
		/// Verbatim arguments may contain truncated JSON or, for custom tools, free-form text.
		arguments: String,
		custom: bool,
		cache: Option<CacheMark>,
	},
	ToolResult {
		call_id: String,
		content: ToolResultContent,
		is_error: Option<bool>,
		cache: Option<CacheMark>,
	},
}

impl ItemKind {
	/// Which side of the conversation the entry is on, for grouping entries into turns.
	pub const fn side(&self) -> Side {
		match self {
			Self::Message {
				role: Role::User, ..
			}
			| Self::ToolResult { .. } => Side::User,
			Self::Message {
				role: Role::Assistant,
				..
			}
			| Self::Reasoning { .. }
			| Self::RedactedReasoning { .. }
			| Self::ToolCall { .. } => Side::Assistant,
			Self::Message {
				role: Role::System | Role::Developer,
				..
			} => Side::System,
		}
	}
}

/// Which side of the conversation a history entry is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
	User,
	Assistant,
	System,
}

struct Turn {
	side: Side,
	items: Vec<Item>,
}

/// Groups consecutive history entries from the same side into turns.
fn turns(history: impl IntoIterator<Item = Item>) -> impl Iterator<Item = Turn> {
	let mut history = history.into_iter().peekable();
	std::iter::from_fn(move || {
		let item = history.next()?;
		let side = item.kind.side();
		let mut items = vec![item];
		while let Some(next) = history.next_if(|next| next.kind.side() == side) {
			items.push(next);
		}
		Some(Turn { side, items })
	})
}

/// Where a history entry or part sits in the client's request, for drop paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
	/// The request field that holds the history, such as `messages`.
	pub field: &'static str,
	pub index: usize,
	/// The index in the entry's content array, when the location is one part of it.
	pub part: Option<usize>,
	/// The entry's field the item was read from, such as `reasoning_content`, when it is not the
	/// whole entry or a content part.
	pub member: Option<&'static str>,
}

impl fmt::Display for Location {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}[{}]", self.field, self.index)?;
		if let Some(part) = self.part {
			write!(f, ".content[{part}]")?;
		}
		if let Some(member) = self.member {
			write!(f, ".{member}")?;
		}
		Ok(())
	}
}

/// Who wrote a message in the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
	User,
	Assistant,
	/// A system turn inside the history, not the leading instructions.
	System,
	/// Instructions from the application developer, which OpenAI ranks above user turns.
	Developer,
}

/// One piece of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
	Text(TextPart),
	Image {
		source: Source,
		detail: Option<ImageDetail>,
		cache: Option<CacheMark>,
	},
	Document(Document),
	File(File),
	/// A block the reader does not model, with its cache mark so a writer can still place the
	/// breakpoint.
	Unread {
		cache: Option<CacheMark>,
	},
}

/// How closely the model should look at an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDetail {
	Auto,
	Low,
	High,
	/// The image at its full resolution.
	Original,
}

/// A file attached in OpenAI's shape. Unlike a [`Document`], the destination reads the file itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
	/// Inline content, usually a `data:` URL.
	pub data: Option<String>,
	/// A provider file ID.
	pub id: Option<String>,
	pub url: Option<String>,
	pub filename: Option<String>,
	pub cache: Option<CacheMark>,
}

/// Text with optional citations and cache mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPart {
	pub text: String,
	pub citations: Option<Value>,
	pub cache: Option<CacheMark>,
}

impl From<String> for TextPart {
	fn from(text: String) -> Self {
		Self {
			text,
			citations: None,
			cache: None,
		}
	}
}

/// A document given to the model, such as a PDF or plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
	pub source: Source,
	pub title: Option<String>,
	pub context: Option<String>,
	pub citations: Option<Value>,
	pub cache: Option<CacheMark>,
}

/// A tool result in the shape the client sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolResultContent {
	/// A plain string, which some destinations send in a different shape from a single part.
	Text(String),
	Parts(Vec<ToolResultPart>),
}

/// One piece of a tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolResultPart {
	Text(TextPart),
	/// A reference to a deferred tool definition, by name.
	ToolReference {
		tool_name: String,
		cache: Option<CacheMark>,
	},
	Image {
		source: Source,
		cache: Option<CacheMark>,
	},
	Document(Document),
	/// A part the reader does not model, with its cache mark so a writer can still place the
	/// breakpoint.
	Unread {
		cache: Option<CacheMark>,
	},
}

/// Where the bytes of an image or document come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
	Base64 {
		media_type: String,
		data: String,
	},
	Url(String),
	/// A provider file ID.
	File(String),
	/// Plain text carried as a document.
	Text(String),
	/// A source type the reader does not know.
	Other(String),
	/// A known type missing a required field, with the error to give if it is sent.
	Incomplete(&'static str),
}

/// Reasoning controls as the client gave them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reasoning {
	pub mode: Option<ReasoningField<ReasoningMode>>,
	/// Never derived from a budget.
	pub effort: Option<ReasoningField<Effort>>,
	/// How the client wants reasoning shown, such as `summarized`.
	pub display: Option<ReasoningField<String>>,
}

/// A reasoning setting and its location in the client's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReasoningField<T> {
	pub value: T,
	pub path: &'static str,
}

impl<T> ReasoningField<T> {
	pub const fn new(value: T, path: &'static str) -> Self {
		Self { value, path }
	}
}

/// Whether and how the model may reason before it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningMode {
	Off,
	/// Reasoning only between tool calls. A destination without this mode treats it as `Off`.
	BetweenTools,
	/// The model decides how much to reason.
	Adaptive,
	/// Reasoning at the effort given beside the mode, which the destination expresses its own way,
	/// such as adaptive thinking or a token budget. Effort without a mode is only output effort.
	Effort,
	Budget {
		tokens: ReasoningField<u64>,
		/// For destinations that take an effort instead of a budget.
		fallback_effort: Effort,
	},
}

/// How hard the model should reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
	/// No reasoning, for destinations that take it as an effort.
	None,
	Minimal,
	Low,
	Medium,
	High,
	Xhigh,
	Max,
}

impl From<Effort> for &'static str {
	fn from(effort: Effort) -> Self {
		match effort {
			Effort::None => "none",
			Effort::Minimal => "minimal",
			Effort::Low => "low",
			Effort::Medium => "medium",
			Effort::High => "high",
			Effort::Xhigh => "xhigh",
			Effort::Max => "max",
		}
	}
}

/// A required shape for the model's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputFormat {
	/// Any JSON object.
	JsonObject,
	JsonSchema {
		/// `None` lets the writer name the schema.
		name: Option<String>,
		description: Option<String>,
		schema: Value,
		strict: Option<bool>,
	},
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tool {
	Function {
		name: String,
		description: Option<String>,
		/// `None` when the function takes no declared parameters.
		parameters: Option<Value>,
		strict: Option<bool>,
		cache: Option<CacheMark>,
	},
	/// An OpenAI tool that takes free-form text instead of JSON arguments.
	Custom {
		name: String,
		description: Option<String>,
		/// The OpenAI input format, such as plain text or a grammar.
		format: Value,
	},
	/// A tool the source provider runs itself, such as Anthropic web search.
	Server {
		kind: String,
		name: String,
		cache: Option<CacheMark>,
		config: HashMap<String, Value>,
	},
}

/// Whether and which tool the model must call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolChoice {
	Auto,
	/// The model must call some tool.
	Required,
	None,
	/// The model must call the named function or provider tool.
	Tool(String),
	/// A function with the same name cannot satisfy a custom tool choice.
	Custom(String),
}

/// A prompt cache breakpoint on a part, tool or the whole request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheMark {
	pub ttl: Option<String>,
}

/// A finished, non-streamed model reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
	pub id: String,
	pub model: String,
	pub parts: Vec<ReplyPart>,
	pub stop_reason: StopReason,
	/// `None` when the provider reported no usage.
	pub usage: Option<Usage>,
	pub speed: Option<Speed>,
	/// The capacity tier the reply was served from.
	pub service_tier: Option<String>,
}

/// One piece of a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyPart {
	Text {
		text: String,
		citations: Vec<Citation>,
	},
	Refusal(String),
	/// Reasoning the model reported, with the signature a later turn must replay.
	Reasoning {
		text: String,
		signature: String,
	},
	/// Reasoning the provider encrypted, which a later turn must replay unchanged.
	RedactedReasoning {
		data: String,
	},
	Image {
		media_type: String,
		/// Base64-encoded bytes.
		data: String,
	},
	ToolCall {
		id: String,
		name: String,
		arguments: ToolArguments,
	},
}

/// Tool-call arguments as the provider sent them, which may be cut off by the token limit or not
/// JSON at all. Each writer takes the form its API allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArguments(pub String);

impl ToolArguments {
	pub fn into_text(self) -> String {
		self.0
	}

	/// The arguments as an object; empty or `null` arguments mean no input.
	pub fn to_object(&self) -> Option<Value> {
		if self.0.trim().is_empty() {
			return Some(Value::Object(serde_json::Map::new()));
		}
		match serde_json::from_str::<Value>(&self.0).ok()? {
			Value::Null => Some(Value::Object(serde_json::Map::new())),
			input @ Value::Object(_) => Some(input),
			_ => None,
		}
	}
}

/// A web page the reply text cites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citation {
	pub url: String,
	pub title: String,
}

/// Why the model stopped. Unless the provider said it stopped for a tool call, tool-call and
/// refusal stops are left to the writer, which sees the parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
	Completed,
	/// The output matched a client stop sequence: this one, or one the provider did not name.
	StopSequence(Option<String>),
	/// The provider said the model stopped to call a tool, even if no call survived reading.
	ToolUse,
	/// The output reached a token limit.
	Length,
	ContentFilter,
	ContextWindow,
}

/// Token counts for one reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
	/// All input tokens, including those read from or written to the cache.
	pub input_tokens: u64,
	pub output_tokens: u64,
	/// Reasoning tokens, counted within `output_tokens`.
	pub reasoning_tokens: Option<u64>,
	/// `None` when the provider did not say, which is not the same as zero.
	pub cache_read_tokens: Option<u64>,
	pub cache_write_tokens: Option<u64>,
	pub input_audio_tokens: Option<u64>,
	pub output_audio_tokens: Option<u64>,
}

/// The fields and parts one translation left out, kept only while `recording`.
#[derive(Debug)]
pub struct Drops {
	recording: bool,
	list: Vec<Dropped>,
}

impl Drops {
	/// When not `recording`, marks are ignored and their paths are never built.
	pub const fn new(recording: bool) -> Self {
		Self {
			recording,
			list: Vec::new(),
		}
	}

	/// Records only when debug logging is on. Logs the drops under `message` when the
	/// guard goes out of scope, including when the translation fails.
	pub fn logged(message: &'static str) -> DropGuard<Self, impl FnOnce(Self)> {
		let recording = tracing::enabled!(tracing::Level::DEBUG);
		#[cfg(test)]
		let recording = recording || CAPTURED.try_with(|_| ()).is_ok();

		DropGuard::new(Self::new(recording), move |drops| {
			if !drops.list.is_empty() {
				tracing::debug!(dropped = ?drops.list, "{message}");

				#[cfg(test)]
				let _ = CAPTURED.try_with(|captured| {
					let mut captured = captured.borrow_mut();
					for Dropped { path, reason } in drops.list {
						match reason {
							DropReason::Unsupported => captured.unsupported.push(path),
							DropReason::Unread => captured.unread.push(path),
						}
					}
				});
			}
		})
	}

	pub fn unsupported(&mut self, path: impl DropPath) {
		self.record(DropReason::Unsupported, path);
	}

	pub fn unread(&mut self, path: impl DropPath) {
		self.record(DropReason::Unread, path);
	}

	pub fn record(&mut self, reason: DropReason, path: impl DropPath) {
		if self.recording {
			self.list.push(Dropped {
				path: path.build(),
				reason,
			});
		}
	}
}

#[cfg(test)]
tokio::task_local! {
	static CAPTURED: std::cell::RefCell<CapturedDrops>;
}

#[cfg(test)]
pub(crate) fn capture_drops<T>(f: impl FnOnce() -> T) -> (T, CapturedDrops) {
	CAPTURED.sync_scope(Default::default(), || {
		let result = f();
		(result, CAPTURED.with(std::cell::RefCell::take))
	})
}

#[cfg(test)]
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct CapturedDrops {
	#[serde(skip_serializing_if = "Vec::is_empty")]
	unsupported: Vec<String>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	unread: Vec<String>,
}

#[cfg(test)]
impl CapturedDrops {
	pub(crate) fn is_empty(&self) -> bool {
		self.unsupported.is_empty() && self.unread.is_empty()
	}
}

/// The path of a dropped field: a fixed name, or a closure that builds it only while recording.
pub trait DropPath {
	fn build(self) -> String;
}

impl DropPath for &'static str {
	fn build(self) -> String {
		self.to_string()
	}
}

impl<F: FnOnce() -> String> DropPath for F {
	fn build(self) -> String {
		self()
	}
}

/// A supplied field or part that did not reach the destination. Holds no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
	path: String,
	reason: DropReason,
}

/// Why a field or part did not reach the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
	/// The source adapter does not model this field or part.
	Unread,
	/// The model holds it, but the destination cannot express it.
	Unsupported,
}

fn base64_data_url(media_type: &str, data: &str) -> String {
	format!("data:{media_type};base64,{data}")
}

/// Whether a cache mark becomes a breakpoint, for destinations that take breakpoints without a
/// lifetime. Records what the destination cannot keep.
fn keep_cache(
	cache: Option<CacheMark>,
	supports_cache: bool,
	dropped: &mut Drops,
	path: impl FnOnce() -> String,
) -> bool {
	let Some(CacheMark { ttl }) = cache else {
		return false;
	};
	if !supports_cache {
		dropped.unsupported(|| format!("{}.cache_control", path()));
		return false;
	}
	if ttl.is_some() {
		dropped.unsupported(|| format!("{}.cache_control.ttl", path()));
	}
	true
}

#[cfg(test)]
mod tests;
