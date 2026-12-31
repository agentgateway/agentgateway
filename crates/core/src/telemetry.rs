// Originally derived from https://github.com/istio/ztunnel (Apache 2.0 licensed)

// We build our own Date cacher, as formatting the date string is ~50% of the cost of the log
mod date;
pub use date::build as render_current_time;

// We have a force of tracing_appender to support batching writes, which leads to massive throughput benefits
pub mod log_metrics;
mod msg;
mod nonblocking;
mod worker;

use std::cell::RefCell;
use std::fmt::{Debug, Display, Write as FmtWrite};
use std::future::Future;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use std::{env, fmt, io};

use itertools::Itertools;
use nonblocking::NonBlocking;
use once_cell::sync::{Lazy, OnceCell};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use thiserror::Error;
use tracing::{Event, Subscriber, field, info, warn};
use tracing_core::Field;
use tracing_core::field::Visit;
use tracing_core::span::Record;
use tracing_log::NormalizeEvent;
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::{JsonVisitor, Writer};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry, filter, reload};
pub use value_bag::ValueBag;

pub static APPLICATION_START_TIME: Lazy<Instant> = Lazy::new(Instant::now);
static LOG_HANDLE: OnceCell<LogHandle> = OnceCell::new();
static DEFAULT_LEVEL: OnceCell<String> = OnceCell::new();
static NON_BLOCKING: OnceCell<(NonBlocking, bool)> = OnceCell::new();
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
	static CONNECTION_ID: u64;
	static REQUEST_ID: u64;
}

#[derive(Clone, Copy, Debug, Default)]
struct TaskLocalIds {
	connection_id: Option<u64>,
	request_id: Option<u64>,
}

pub fn connection_scope<F>(future: F) -> impl Future<Output = F::Output>
where
	F: Future,
{
	connection_scope_with(NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed), future)
}

pub fn connection_scope_with<F>(id: u64, future: F) -> impl Future<Output = F::Output>
where
	F: Future,
{
	CONNECTION_ID.scope(id, future)
}

pub fn request_scope<F>(future: F) -> impl Future<Output = F::Output>
where
	F: Future,
{
	REQUEST_ID.scope(NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed), future)
}

pub fn current_connection_id() -> Option<u64> {
	CONNECTION_ID.try_with(|id| *id).ok()
}

pub fn current_request_id() -> Option<u64> {
	REQUEST_ID.try_with(|id| *id).ok()
}

fn current_task_local_ids() -> TaskLocalIds {
	TaskLocalIds {
		connection_id: current_connection_id(),
		request_id: current_request_id(),
	}
}

pub trait OptionExt<T>: Sized {
	fn display(&self) -> Option<ValueBag>
	where
		T: Display;
	fn debug(&self) -> Option<ValueBag>
	where
		T: Debug;
	fn quoted(&self) -> Option<ValueBag>
	where
		T: Serialize;
	fn untrusted(&self) -> Option<ValueBag>
	where
		T: UntrustedText;
}

impl<T: 'static> OptionExt<T> for Option<T> {
	fn display(&self) -> Option<ValueBag>
	where
		T: Display,
	{
		self.as_ref().map(display)
	}
	fn debug(&self) -> Option<ValueBag>
	where
		T: Debug,
	{
		self.as_ref().map(debug)
	}
	fn quoted(&self) -> Option<ValueBag>
	where
		T: Serialize,
	{
		self.as_ref().map(quoted)
	}
	fn untrusted(&self) -> Option<ValueBag>
	where
		T: UntrustedText,
	{
		self.as_ref().map(untrusted)
	}
}

pub fn display<T: Display + 'static>(value: &T) -> ValueBag {
	let any: &dyn std::any::Any = value;
	if let Some(s) = any.downcast_ref::<crate::strng::Strng>() {
		ValueBag::from(s.as_str())
	} else if let Some(s) = any.downcast_ref::<String>() {
		ValueBag::from(s.as_str())
	} else {
		ValueBag::capture_display(value)
	}
}

pub fn debug<T: Debug + 'static>(value: &T) -> ValueBag {
	ValueBag::capture_debug(value)
}

pub fn quoted<T: Serialize + 'static>(value: &T) -> ValueBag {
	ValueBag::from_serde1(value)
}

/// Text that originates outside the proxy, such as a client request body, an upstream response, or
/// a header. The text log format quotes and escapes it when it contains a space, quote, backslash, or
/// control character, so it cannot add fields or records. Other formats see the raw text.
#[repr(transparent)]
pub struct Untrusted<T>(T);

impl<T: Display> Display for Untrusted<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

/// Types that can be logged with [`untrusted`]; the text log writer recognizes each of them.
pub trait UntrustedText: Display + 'static {}
impl UntrustedText for crate::strng::Strng {}
impl UntrustedText for String {}

pub fn untrusted<T: UntrustedText>(value: &T) -> ValueBag {
	// SAFETY: Untrusted is repr(transparent) over T.
	let value = unsafe { &*(value as *const T as *const Untrusted<T>) };
	ValueBag::capture_display(value)
}

/// A safe function to determine if a target is enabled.
/// Do NOT use `tracing::enabled!` which is broken (https://github.com/tokio-rs/tracing/issues/3345)
pub fn enabled(target: &'static str, level: &tracing::Level) -> bool {
	if let Some(handle) = LOG_HANDLE.get() {
		handle
			.with_current(|f| f.filter().would_enable(target, level))
			.unwrap_or_default()
	} else {
		false
	}
}

// log is like using tracing macros, but allows arbitrary k/v pairs. Tracing requires compile-time keys!
// This does NOT respect tracing enable/log level; users can do that themselves before calling this function.
pub fn log(level: &str, target: &str, kv: &[(&str, Option<ValueBag>)]) {
	let Some((nb, json)) = NON_BLOCKING.get() else {
		return;
	};
	thread_local! {
		static BUF: RefCell<String> = const { RefCell::new(String::new()) };
	}

	// Re-use the buffer to reduce allocations
	let _ = BUF.with(|buf| {
		let borrow = buf.try_borrow_mut();
		let mut a;
		let mut b;
		let buf = match borrow {
			Ok(buf) => {
				a = buf;
				&mut *a
			},
			_ => {
				b = String::with_capacity(100);
				&mut b
			},
		};

		if *json {
			write_json_log(buf, level, target, kv)?;
		} else {
			date::write(buf);
			write!(buf, "\t{level}\t{target}")?;
			let start = buf.len();
			for (k, v) in kv {
				let Some(v) = v else {
					continue;
				};
				buf.push(' ');
				buf.push_str(k);
				buf.push('=');
				push_text_value(buf, v)?;
			}
			// Untrusted values are already escaped; this covers any other value.
			escape_control_chars(buf, start);
		}
		buf.push('\n');
		// Send a copy to the logging thread
		nb.write_vec(buf.as_bytes().to_vec())?;
		buf.clear();
		Ok::<(), anyhow::Error>(())
	});
}

fn push_text_value(buf: &mut String, v: &ValueBag) -> fmt::Result {
	if let Some(v) = v.downcast_ref::<Untrusted<crate::strng::Strng>>() {
		push_untrusted(buf, &v.0);
	} else if let Some(v) = v.downcast_ref::<Untrusted<String>>() {
		push_untrusted(buf, &v.0);
	} else if let Some(v) = v.to_borrowed_str() {
		buf.push_str(v);
	} else if let Some(seq) = v.to_str_seq::<Vec<Option<std::borrow::Cow<str>>>>()
		&& let Some(seq) = seq.into_iter().collect::<Option<Vec<_>>>()
	{
		// String lists can carry request data, so they get the same quoting as untrusted text.
		push_untrusted(buf, &seq.iter().join(","));
	} else {
		write!(buf, "{v}")?;
	}
	Ok(())
}

/// Writes `s` as-is, or quoted and escaped if it contains a space, quote, backslash, or control
/// character.
fn push_untrusted(buf: &mut String, s: &str) {
	// 0xC2 is the UTF-8 lead byte of the C1 controls (U+0080..=U+009F).
	let maybe_special = s.bytes().fold(false, |a, b| {
		a | (b <= b' ') | (b == b'"') | (b == b'\\') | (b == 0x7f) | (b == 0xc2)
	});
	if !maybe_special
		|| !s
			.chars()
			.any(|c| c == ' ' || c == '"' || c == '\\' || c.is_control())
	{
		buf.push_str(s);
		return;
	}
	buf.push('"');
	for c in s.chars() {
		match c {
			'"' | '\\' => {
				buf.push('\\');
				buf.push(c);
			},
			c if c.is_control() => buf.extend(c.escape_debug()),
			c => buf.push(c),
		}
	}
	buf.push('"');
}

/// Escapes control characters written after `start`, so a value cannot break a record across lines
/// or emit raw terminal control sequences.
fn escape_control_chars(buf: &mut String, start: usize) {
	// 0xC2 is the UTF-8 lead byte of the C1 controls (U+0080..=U+009F); it also matches other
	// characters, which the slow path writes unchanged.
	// A non-short-circuiting fold lets the scan vectorize.
	let has_control = buf.as_bytes()[start..]
		.iter()
		.fold(false, |a, &b| a | (b < 0x20) | (b == 0x7f) | (b == 0xc2));
	if !has_control {
		return;
	}
	let tail = buf.split_off(start);
	for c in tail.chars() {
		if c.is_control() {
			buf.extend(c.escape_debug());
		} else {
			buf.push(c);
		}
	}
}

fn write_json_log(
	buf: &mut String,
	level: &str,
	target: &str,
	kv: &[(&str, Option<ValueBag>)],
) -> anyhow::Result<()> {
	let mut sx = serde_json::Serializer::new(StringWriteAdaptor::new(buf));
	let mut s = sx.serialize_map(Some(kv.len() + 3))?;
	s.serialize_entry("level", level)?;
	s.serialize_entry("time", &date::build())?;
	s.serialize_entry("scope", target)?;
	for (k, v) in kv {
		match v {
			None => {},
			Some(i) => {
				s.serialize_key(k)?;
				if let Some(v) = i.to_borrowed_str() {
					s.serialize_value(v)?;
				} else if i.to_i64().is_none()
					&& i.to_u64().is_none()
					&& let Some(f) = i.to_f64()
					&& f.is_finite()
					&& serde_json_float_uses_exponent(f)
				{
					let raw = RawValue::from_string(f.to_string())?;
					s.serialize_value(&*raw)?;
				} else {
					s.serialize_value(i)?;
				}
			},
		}
	}
	s.end()?;
	Ok(())
}

fn serde_json_float_uses_exponent(value: f64) -> bool {
	let abs = value.abs();
	// serde_json delegates finite float formatting to zmij, which writes f64
	// values in fixed notation only for decimal exponents in -5..=15.
	abs != 0.0 && !(1e-5..1e16).contains(&abs)
}

pub fn setup_logging(default_level: &str, json: bool) -> nonblocking::WorkerGuard {
	Lazy::force(&APPLICATION_START_TIME);
	// To handle the 'reset', we store the default level in a global. Not great but gets the job done.
	DEFAULT_LEVEL.get_or_init(|| default_level.to_string());
	let (non_blocking, _guard) = nonblocking::NonBlockingBuilder::default()
		.lossy(false)
		.buffered_lines_limit(10000) // Buffer up to 10k lines to avoid blocking on logs
		.finish(std::io::stdout());
	log_metrics::init_global(&non_blocking.write_errors());
	let use_json = env::var("LOG_FORMAT").map(|f| f == "json").unwrap_or(json);
	let _ = NON_BLOCKING.set((non_blocking.clone(), use_json));
	tracing_subscriber::registry()
		.with(fmt_layer(non_blocking, default_level, use_json))
		.init();
	_guard
}

fn json_fmt(writer: NonBlocking) -> Box<dyn Layer<Registry> + Send + Sync + 'static> {
	let format = tracing_subscriber::fmt::layer()
		.with_writer(writer)
		.event_format(IstioJsonFormat())
		.fmt_fields(IstioJsonFormat());
	Box::new(format)
}

fn plain_fmt(writer: NonBlocking) -> Box<dyn Layer<Registry> + Send + Sync + 'static> {
	let format = tracing_subscriber::fmt::layer()
		.with_writer(writer)
		.event_format(IstioFormat())
		.fmt_fields(IstioFormat());
	Box::new(format)
}

fn fmt_layer(
	writer: NonBlocking,
	default_level: &str,
	use_json: bool,
) -> Box<dyn Layer<Registry> + Send + Sync + 'static> {
	let format = if use_json {
		json_fmt(writer)
	} else {
		plain_fmt(writer)
	};
	let filter = default_filter(default_level);
	let (layer, reload) = reload::Layer::new(format.with_filter(filter));
	LOG_HANDLE
		.set(reload)
		.map_or_else(|_| warn!("setup log handler failed"), |_| {});
	Box::new(layer)
}

fn default_filter(default_level: &str) -> filter::Targets {
	let levels = if default_level.is_empty() {
		"info"
	} else {
		default_level
	};
	const CUSTOM_TARGETS: &str = "rmcp=warn,hickory_server::server::server_future=off,typespec_client_core::http::policies::logging=warn";
	// Read from env var, but prefix with setting DNS logs to warn as they are noisy; they can be explicitly overridden
	let base: String = env::var("RUST_LOG").unwrap_or_else(|_| levels.to_string());
	let v = CUSTOM_TARGETS.to_string() + "," + base.as_str();
	filter::Targets::from_str(&v).expect("static filter should build")
}

// a handle to get and set the log level
type BoxLayer = Box<dyn Layer<Registry> + Send + Sync + 'static>;
type FilteredLayer = filter::Filtered<BoxLayer, filter::Targets, Registry>;
type LogHandle = reload::Handle<FilteredLayer, Registry>;

/// set_level dynamically updates the logging level to *include* level. If `reset` is true, it will
/// reset the entire logging configuration first.
pub fn set_level(reset: bool, level: &str) -> Result<(), Error> {
	if let Some(handle) = LOG_HANDLE.get() {
		// new_directive will be current_directive + level
		// it can be duplicate, but the Target's parse() will properly handle it
		let new_directive = if let Ok(current) = handle.with_current(|f| f.filter().to_string()) {
			if reset {
				let def = DEFAULT_LEVEL.get().cloned().unwrap_or("info".to_string());
				if level.is_empty() {
					default_filter(&def).to_string()
				} else {
					format!("{},{}", default_filter(&def), level)
				}
			} else {
				format!("{current},{level}")
			}
		} else {
			level.to_string()
		};

		// create the new Targets based on the new directives
		let new_filter = filter::Targets::from_str(&new_directive)?;
		info!("new log filter is {new_filter}");

		// set the new filter
		Ok(handle.modify(|layer| {
			*layer.filter_mut() = new_filter;
		})?)
	} else {
		warn!("failed to get log handle");
		Err(Error::Uninitialized)
	}
}

pub fn get_current_loglevel() -> Result<String, Error> {
	if let Some(handle) = LOG_HANDLE.get() {
		Ok(handle.with_current(|f| f.filter().to_string())?)
	} else {
		Err(Error::Uninitialized)
	}
}

#[derive(Error, Debug)]
pub enum Error {
	#[error("parse failure: {0}")]
	InvalidFilter(#[from] filter::ParseError),
	#[error("reload failure: {0}")]
	Reload(#[from] reload::Error),
	#[error("logging is not initialized")]
	Uninitialized,
}

// IstioFormat encodes logs in the "standard" Istio JSON formatting used in the rest of the code
struct IstioJsonFormat();

// IstioFormat encodes logs in the "standard" Istio formatting used in the rest of the code
struct IstioFormat();

struct Visitor<'writer> {
	res: std::fmt::Result,
	is_empty: bool,
	writer: Writer<'writer>,
	task_local_ids: Option<TaskLocalIds>,
}

impl Visitor<'_> {
	fn write_padded(&mut self, value: &impl Debug) -> std::fmt::Result {
		let padding = if self.is_empty {
			self.is_empty = false;
			""
		} else {
			" "
		};
		write!(self.writer, "{padding}{value:?}")
	}

	fn write_task_local_ids(&mut self) -> std::fmt::Result {
		let Some(ids) = self.task_local_ids.take() else {
			return Ok(());
		};
		if let Some(id) = ids.connection_id {
			self.write_padded(&format_args!("connection.id={id}"))?;
		}
		if let Some(id) = ids.request_id {
			self.write_padded(&format_args!("request.id={id}"))?;
		}
		Ok(())
	}
}

impl field::Visit for Visitor<'_> {
	fn record_str(&mut self, field: &field::Field, value: &str) {
		if self.res.is_err() {
			return;
		}

		self.record_debug(field, &value)
	}

	fn record_debug(&mut self, field: &field::Field, val: &dyn std::fmt::Debug) {
		self.res = match field.name() {
			// Skip fields that are actually log metadata that have already been handled
			name if name.starts_with("log.") => Ok(()),
			// For the message, write out the message and a tab to separate the future fields
			"message" => write!(self.writer, "{val:?}\t").and_then(|_| self.write_task_local_ids()),
			// For the rest, k=v.
			_ => self
				.write_task_local_ids()
				.and_then(|_| self.write_padded(&format_args!("{}={:?}", field.name(), val))),
		}
	}
}

impl<'writer> FormatFields<'writer> for IstioFormat {
	fn format_fields<R: tracing_subscriber::field::RecordFields>(
		&self,
		writer: Writer<'writer>,
		fields: R,
	) -> std::fmt::Result {
		let mut visitor = Visitor {
			writer,
			res: Ok(()),
			is_empty: true,
			task_local_ids: None,
		};
		fields.record(&mut visitor);
		visitor.write_task_local_ids()?;
		visitor.res
	}
}

impl<S, N> FormatEvent<S, N> for IstioFormat
where
	S: Subscriber + for<'a> LookupSpan<'a>,
	N: for<'a> FormatFields<'a> + 'static,
{
	fn format_event(
		&self,
		ctx: &FmtContext<'_, S, N>,
		mut writer: Writer<'_>,
		event: &Event<'_>,
	) -> std::fmt::Result {
		let normalized_meta = event.normalized_metadata();
		SystemTime.format_time(&mut writer)?;
		let meta = normalized_meta.as_ref().unwrap_or_else(|| event.metadata());
		write!(
			writer,
			"\t{}\t",
			meta.level().to_string().to_ascii_lowercase()
		)?;

		let target = meta.target();
		// No need to prefix everything
		let target = target.strip_prefix("agentgateway::").unwrap_or(target);
		write!(writer, "{target}")?;
		let task_local_ids = current_task_local_ids();

		// Write out span fields. Istio logging outside of Rust doesn't really have this concept
		if let Some(scope) = ctx.event_scope() {
			for span in scope.from_root() {
				write!(writer, ":{}", span.metadata().name())?;
				let ext = span.extensions();
				if let Some(fields) = &ext.get::<FormattedFields<N>>()
					&& !fields.is_empty()
				{
					write!(writer, "{{{fields}}}")?;
				}
			}
		};
		let has_fields = event.fields().any(|_| true);
		// Insert tab only if there are fields or formatter-level context.
		if has_fields || task_local_ids.connection_id.is_some() || task_local_ids.request_id.is_some() {
			write!(writer, "\t")?;
		}

		let mut visitor = Visitor {
			writer: writer.by_ref(),
			res: Ok(()),
			is_empty: true,
			task_local_ids: Some(task_local_ids),
		};
		event.record(&mut visitor);
		visitor.write_task_local_ids()?;
		visitor.res?;

		writeln!(writer)
	}
}

struct JsonVisitory<S: SerializeMap> {
	serializer: S,
	state: Result<(), S::Error>,
}

impl<S: SerializeMap> JsonVisitory<S> {
	pub(crate) fn done(self) -> Result<S, S::Error> {
		let JsonVisitory { serializer, state } = self;
		state?;
		Ok(serializer)
	}
}

impl<S: SerializeMap> Visit for JsonVisitory<S> {
	fn record_bool(&mut self, field: &Field, value: bool) {
		// If previous fields serialized successfully, continue serializing,
		// otherwise, short-circuit and do nothing.
		if self.state.is_ok() {
			self.state = self.serializer.serialize_entry(field.name(), &value)
		}
	}

	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		if self.state.is_ok() {
			self.state = self
				.serializer
				.serialize_entry(field.name(), &format_args!("{value:?}"))
		}
	}

	fn record_u64(&mut self, field: &Field, value: u64) {
		if self.state.is_ok() {
			self.state = self.serializer.serialize_entry(field.name(), &value)
		}
	}

	fn record_i64(&mut self, field: &Field, value: i64) {
		if self.state.is_ok() {
			self.state = self.serializer.serialize_entry(field.name(), &value)
		}
	}

	fn record_f64(&mut self, field: &Field, value: f64) {
		if self.state.is_ok() {
			self.state = self.serializer.serialize_entry(field.name(), &value)
		}
	}

	fn record_str(&mut self, field: &Field, value: &str) {
		if self.state.is_ok() {
			self.state = self.serializer.serialize_entry(field.name(), &value)
		}
	}
}
pub struct WriteAdaptor<'a> {
	fmt_write: &'a mut dyn fmt::Write,
}
impl<'a> WriteAdaptor<'a> {
	pub fn new(fmt_write: &'a mut dyn fmt::Write) -> Self {
		Self { fmt_write }
	}
}
impl io::Write for WriteAdaptor<'_> {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		let s = std::str::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

		self.fmt_write.write_str(s).map_err(io::Error::other)?;

		Ok(s.len())
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}
pub struct StringWriteAdaptor<'a> {
	s: &'a mut String,
}
impl<'a> StringWriteAdaptor<'a> {
	pub fn new(s: &'a mut String) -> Self {
		Self { s }
	}
}
impl io::Write for StringWriteAdaptor<'_> {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		let s = std::str::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

		self.s.push_str(s);

		Ok(s.len())
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}
impl<S, N> FormatEvent<S, N> for IstioJsonFormat
where
	S: Subscriber + for<'lookup> LookupSpan<'lookup>,
	N: for<'writer> FormatFields<'writer> + 'static,
{
	fn format_event(
		&self,
		ctx: &FmtContext<'_, S, N>,
		mut writer: Writer<'_>,
		event: &Event<'_>,
	) -> fmt::Result
	where
		S: Subscriber + for<'a> LookupSpan<'a>,
	{
		let meta = event.normalized_metadata();
		let meta = meta.as_ref().unwrap_or_else(|| event.metadata());
		let mut write = || {
			let mut timestamp = String::with_capacity(28);
			let mut w = Writer::new(&mut timestamp);
			SystemTime.format_time(&mut w)?;
			let mut sx = serde_json::Serializer::new(WriteAdaptor::new(&mut writer));
			let mut serializer = sx.serialize_map(event.fields().try_len().ok())?;
			serializer.serialize_entry("level", &meta.level().as_str().to_ascii_lowercase())?;
			serializer.serialize_entry("time", &timestamp)?;
			serializer.serialize_entry("scope", meta.target())?;
			let task_local_ids = current_task_local_ids();
			if let Some(id) = task_local_ids.connection_id {
				serializer.serialize_entry("connection.id", &id)?;
			}
			if let Some(id) = task_local_ids.request_id {
				serializer.serialize_entry("request.id", &id)?;
			}
			let mut v = JsonVisitory {
				serializer,
				state: Ok(()),
			};
			event.record(&mut v);

			let mut serializer = v.done()?;
			if let Some(scope) = ctx.event_scope() {
				for span in scope.from_root() {
					let ext = span.extensions();
					if let Some(fields) = &ext.get::<FormattedFields<N>>() {
						let json = serde_json::from_str::<serde_json::Value>(fields)?;
						serializer.serialize_entry(span.metadata().name(), &json)?;
					}
				}
			};
			SerializeMap::end(serializer)?;
			Ok::<(), anyhow::Error>(())
		};
		write().map_err(|_| fmt::Error)?;
		writeln!(writer)
	}
}

// Copied from tracing_subscriber json
impl<'a> FormatFields<'a> for IstioJsonFormat {
	/// Format the provided `fields` to the provided `writer`, returning a result.
	fn format_fields<R: RecordFields>(&self, mut writer: Writer<'_>, fields: R) -> fmt::Result {
		use tracing_subscriber::field::VisitOutput;
		let mut v = JsonVisitor::new(&mut writer);
		fields.record(&mut v);
		v.finish()
	}

	fn add_fields(
		&self,
		_current: &'a mut FormattedFields<Self>,
		_fields: &Record<'_>,
	) -> fmt::Result {
		// We could implement this but tracing doesn't give us an easy or efficient way to do so.
		// for not just disallow it.
		debug_assert!(false, "add_fields is inefficient and should not be used");
		Ok(())
	}
}

/// Mod testing gives access to a test logger, which stores logs in memory for querying.
/// Inspired by https://github.com/dbrgn/tracing-test
pub mod testing {
	use std::collections::HashMap;
	use std::fmt::{Debug, Display, Formatter};
	use std::io;
	use std::io::IoSlice;
	use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
	use std::time::Duration;

	use once_cell::sync::Lazy;
	use serde_json::Value;
	use tracing_subscriber::fmt;
	use tracing_subscriber::fmt::writer::Tee;
	use tracing_subscriber::layer::SubscriberExt;
	use tracing_subscriber::util::SubscriberInitExt;

	use crate::telemetry::{
		APPLICATION_START_TIME, IstioJsonFormat, NON_BLOCKING, fmt_layer, nonblocking,
	};

	#[derive(Debug)]
	pub enum LogError {
		// Wanted to equal the value, its missing
		Missing(String),
		// Want to be absent but it is present
		Present(String),
		// Mismatch: want, got
		Mismatch(String, String),
	}

	impl Display for LogError {
		fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
			match self {
				LogError::Missing(_v) => {
					write!(f, "missing")
				},
				LogError::Present(v) => {
					write!(f, "{v:?} found unexpectedly")
				},
				LogError::Mismatch(want, got) => {
					write!(f, "{want:?} != {got:?}")
				},
			}
		}
	}

	/// eventually_find waits until at least one log line matches the given keys.
	/// If not found, panics
	pub async fn eventually_find(want: &[(&str, &str)]) -> Option<Value> {
		crate::test_helpers::check_eventually(
			Duration::from_secs(5),
			|| async { find(want).into_iter().next() },
			|log| log.is_some(),
		)
		.await
		.unwrap()
	}

	/// assert_contains asserts the logs contain a line with the matching keys.
	/// Common keys to match one are "target" and "message"; most of the rest are custom.
	pub fn find(want: &[(&str, &str)]) -> Vec<Value> {
		let want: HashMap<&str, &str> = HashMap::from_iter(want.iter().cloned());
		let logs = {
			let b = global_buf();
			let buf = b.lock().unwrap();
			std::str::from_utf8(&buf)
				.expect("Logs contain invalid UTF8")
				.to_string()
		};
		let found: Vec<Value> = logs
			.lines()
			.map(|line| serde_json::from_str::<serde_json::Value>(line).expect("log must be valid json"))
			.flat_map(|log| {
				for (k, v) in &want {
					let Some(have) = log.get(k) else {
						if !v.is_empty() {
							// Wanted value, found none
							return None;
						}
						continue;
					};
					let have = match have {
						Value::Number(n) => format!("{n}"),
						Value::String(v) => v.clone(),
						_ => panic!("find currently only supports string/number values"),
					};
					if v.is_empty() {
						// Wanted NO value, found something
						return None;
					}
					// TODO fuzzy match
					if *v != have {
						// Wanted value, but it mismatched
						return None;
					}
				}
				Some(log)
			})
			.collect();

		found
	}

	/// MockWriter will store written logs
	#[derive(Debug, Clone)]
	pub struct MockWriter {
		buf: Arc<Mutex<Vec<u8>>>,
	}

	impl MockWriter {
		pub fn new(buf: Arc<Mutex<Vec<u8>>>) -> Self {
			Self { buf }
		}

		fn buf(&self) -> io::Result<MutexGuard<Vec<u8>>> {
			self
				.buf
				.lock()
				.map_err(|_| io::Error::from(io::ErrorKind::Other))
		}
	}

	impl io::Write for MockWriter {
		fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
			let mut target = self.buf()?;
			target.write(buf)
		}

		fn flush(&mut self) -> io::Result<()> {
			self.buf()?.flush()
		}

		fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
			let mut target = self.buf()?;
			let mut n = 0;
			for b in bufs {
				n += target.write(b.as_ref())?;
			}
			Ok(n)
		}
	}

	impl fmt::MakeWriter<'_> for MockWriter {
		type Writer = Self;

		fn make_writer(&self) -> Self::Writer {
			MockWriter::new(self.buf.clone())
		}
	}

	// Global buffer to store logs in
	fn global_buf() -> Arc<Mutex<Vec<u8>>> {
		static GLOBAL_BUF: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
		GLOBAL_BUF
			.get_or_init(|| Arc::new(Mutex::new(vec![])))
			.clone()
	}
	static TRACING: Lazy<()> = Lazy::new(setup_test_logging_internal);

	pub fn setup_test_logging() {
		Lazy::force(&TRACING);
	}

	fn setup_test_logging_internal() {
		Lazy::force(&APPLICATION_START_TIME);
		let mock_writer = MockWriter::new(global_buf());
		let (non_blocking, _guard) = nonblocking::NonBlockingBuilder::default()
			.lossy(false)
			.buffered_lines_limit(1)
			.finish(Tee::new(std::io::stdout(), mock_writer.clone()));
		let _ = NON_BLOCKING.set((non_blocking.clone(), true));
		// Ensure we do not close until the program ends
		Box::leak(Box::new(_guard));
		let layer: fmt::Layer<_, _, _, _> = fmt::layer()
			.event_format(IstioJsonFormat())
			.fmt_fields(IstioJsonFormat())
			.with_writer(mock_writer);
		tracing_subscriber::registry()
			.with(fmt_layer(non_blocking, "", true))
			.with(layer)
			.init();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn text_log_escapes_control_chars() {
		let mut buf = "time\tinfo\trequest".to_string();
		let start = buf.len();
		buf.push_str(" model=gpt\n2026\tinfo\x1b[2K\u{85} é");
		escape_control_chars(&mut buf, start);
		assert_eq!(
			buf,
			"time\tinfo\trequest model=gpt\\n2026\\tinfo\\u{1b}[2K\\u{85} é"
		);
	}

	#[test]
	fn untrusted_text_is_quoted_only_when_needed() {
		let cases = [
			("gpt-4o-mini", "gpt-4o-mini"),
			("café", "café"),
			("foo bar=baz", "\"foo bar=baz\""),
			("\"", "\"\\\"\""),
			("a\\b", "\"a\\\\b\""),
			("x\n2026\tinfo", "\"x\\n2026\\tinfo\""),
			("\x1b[2J\u{9b}31m", "\"\\u{1b}[2J\\u{9b}31m\""),
		];
		for (input, want) in cases {
			let mut buf = String::new();
			push_untrusted(&mut buf, input);
			assert_eq!(buf, want, "input {input:?}");
		}
	}

	#[test]
	fn text_log_quotes_string_lists() {
		let cases: [(&[&str], &str); 3] = [
			(&["stop"], "stop"),
			(&["stop", "length"], "stop,length"),
			(&["x user=admin "], "\"x user=admin \""),
		];
		for (input, want) in cases {
			let mut buf = String::new();
			push_text_value(&mut buf, &ValueBag::capture_serde1(&input)).unwrap();
			assert_eq!(buf, want, "input {input:?}");
		}
	}

	#[test]
	fn json_log_writes_floats_without_exponents() {
		let value = ValueBag::from_f64(1.2e41);
		let kv = [("large_float", Some(value))];
		let mut buf = String::new();

		write_json_log(&mut buf, "info", "test", &kv).expect("log should serialize");

		let value = json_field_value(&buf, "large_float");
		assert!(!value.contains('e'));
		assert!(!value.contains('E'));
		assert!(!value.starts_with('"'));
		let parsed: serde_json::Value = serde_json::from_str(&buf).expect("log must be valid json");
		assert_eq!(parsed["large_float"].as_f64(), Some(1.2e41));
	}

	#[test]
	fn json_log_uses_normal_float_path_without_exponents() {
		let value = ValueBag::from_f64(123.456);
		let kv = [("ordinary_float", Some(value))];
		let mut buf = String::new();

		write_json_log(&mut buf, "info", "test", &kv).expect("log should serialize");

		assert_eq!(json_field_value(&buf, "ordinary_float"), "123.456");
	}

	fn json_field_value<'a>(json: &'a str, field: &str) -> &'a str {
		let prefix = format!("\"{field}\":");
		let start = json.find(&prefix).expect("field should be present") + prefix.len();
		let end = json[start..]
			.find([',', '}'])
			.map(|idx| start + idx)
			.expect("field should be followed by delimiter");
		&json[start..end]
	}
}
