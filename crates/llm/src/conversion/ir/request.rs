use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde_json::Value;

use super::Drops;
use crate::conversion::GeminiThoughtSignature;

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
	pub parallel_tool_calls: Option<RequestField<bool>>,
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
		arguments: ToolArguments,
		/// Gemini's signature for the call and where the client sent it, which may be a separate
		/// reasoning entry.
		thought_signature: Option<(Location, String)>,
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

/// Tool-call arguments as they were sent, which may be cut off by the token limit, malformed, or
/// free-form text for a custom tool. Each writer takes the form its API allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArguments(String);

impl From<String> for ToolArguments {
	fn from(arguments: String) -> Self {
		Self(arguments)
	}
}

impl ToolArguments {
	pub fn as_str(&self) -> &str {
		&self.0
	}

	pub fn into_text(self) -> String {
		self.0
	}

	/// The arguments as JSON, for a destination that forwards whatever value was sent. Empty
	/// arguments, a common encoding of no arguments, become `{}`, and text that is not JSON becomes
	/// a JSON string.
	pub fn to_json(&self) -> Value {
		if self.0.is_empty() {
			return Value::Object(serde_json::Map::new());
		}
		serde_json::from_str(&self.0).unwrap_or_else(|_| Value::String(self.0.clone()))
	}

	/// The arguments as an object, for a destination that takes nothing else; empty or `null`
	/// arguments mean no input.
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

/// Which side of the conversation a history entry is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
	User,
	Assistant,
	System,
}

pub(super) struct Turn {
	pub(super) side: Side,
	pub(super) items: Vec<Item>,
}

/// Moves Gemini signatures that the client sent back apart from their calls, such as in a thinking
/// block, onto the calls. A signature goes to a call with its ID in the same assistant turn: first
/// to the call right after it, as replies are written, then in order when IDs repeat. One with no
/// such call is dropped.
pub(super) fn attach_thought_signatures(history: &mut Vec<Item>, dropped: &mut Drops) {
	// TODO(mk): Preserve Gemini call signatures across intervening user turns.
	for turn in history.chunk_by_mut(|a, b| a.kind.side() == b.kind.side()) {
		let mut carriers: Vec<_> = turn
			.iter()
			.enumerate()
			.filter_map(|(index, item)| match &item.kind {
				ItemKind::Reasoning { signature, .. } => Some(Some((
					index,
					item.location,
					GeminiThoughtSignature::decode(signature)?,
				))),
				_ => None,
			})
			.collect();
		// Calls that share an ID may not all be signed, so a carrier right before a call is its own.
		for adjacent_only in [true, false] {
			for (index, item) in turn.iter_mut().enumerate() {
				if let ItemKind::ToolCall {
					id,
					thought_signature: thought_signature @ None,
					..
				} = &mut item.kind
					&& let Some(slot) = carriers.iter_mut().find(|slot| {
						slot.as_ref().is_some_and(|(carrier_index, _, carrier)| {
							carrier.call_id == *id && (!adjacent_only || carrier_index + 1 == index)
						})
					}) {
					let (_, location, carrier) = slot.take().expect("the slot was just matched");
					*thought_signature = Some((location, carrier.signature));
				}
			}
		}
		for (_, location, _) in carriers.into_iter().flatten() {
			dropped.unsupported(|| location.to_string());
		}
	}
	history.retain(|item| {
		!matches!(&item.kind, ItemKind::Reasoning { signature, .. }
			if GeminiThoughtSignature::decode(signature).is_some())
	});
}

/// Groups consecutive history entries from the same side into turns.
pub(super) fn turns(history: impl IntoIterator<Item = Item>) -> impl Iterator<Item = Turn> {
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
	pub mode: Option<RequestField<ReasoningMode>>,
	/// Never derived from a budget.
	pub effort: Option<RequestField<Effort>>,
	/// How the client wants reasoning shown, such as `summarized`.
	pub display: Option<RequestField<String>>,
}

/// A setting and where the client's request put it, so a drop names the field the client sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestField<T> {
	pub value: T,
	pub path: &'static str,
}

impl<T> RequestField<T> {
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
		tokens: RequestField<u64>,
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
