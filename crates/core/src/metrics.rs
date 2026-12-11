use std::fmt::{Debug, Display, Error, Write};
use std::hash::{BuildHasher, Hash, Hasher};
use std::mem;
use std::ops::Deref;
use std::sync::Arc;

use prometheus_client::encoding::{
	EncodeLabelSet, EncodeLabelValue, LabelSetEncoder, LabelValueEncoder,
};
use prometheus_client::registry::{Metric, Registry, Unit};
use tracing::error;
use tracing::field::{DisplayValue, display};
use tracing_core::field::Value;

use crate::strng::{RichStrng, Strng};
pub use crate::tokio_metrics::TokioCollector;

pub const PREFIX: &str = "agentgateway";

/// The metric registration operations used by agentgateway metric groups.
pub trait MetricRegistry {
	fn register(&mut self, name: impl Into<String>, help: impl Into<String>, metric: impl Metric);

	fn register_with_unit(
		&mut self,
		name: impl Into<String>,
		help: impl Into<String>,
		unit: Unit,
		metric: impl Metric,
	);
}

impl MetricRegistry for Registry {
	fn register(&mut self, name: impl Into<String>, help: impl Into<String>, metric: impl Metric) {
		Registry::register(self, name, help, metric);
	}

	fn register_with_unit(
		&mut self,
		name: impl Into<String>,
		help: impl Into<String>,
		unit: Unit,
		metric: impl Metric,
	) {
		Registry::register_with_unit(self, name, help, unit, metric);
	}
}

/// Creates a metrics sub registry for agentgateway.
pub fn sub_registry(registry: &mut Registry) -> &mut Registry {
	registry.sub_registry_with_prefix(PREFIX)
}

pub struct Deferred<'a, F, T>
where
	F: FnOnce(&'a T),
	T: ?Sized,
{
	param: &'a T,
	deferred_fn: Option<F>,
}

impl<'a, F, T> Deferred<'a, F, T>
where
	F: FnOnce(&'a T),
	T: ?Sized,
{
	pub fn new(param: &'a T, deferred_fn: F) -> Self {
		Self {
			param,
			deferred_fn: Some(deferred_fn),
		}
	}
}

impl<'a, F, T> Drop for Deferred<'a, F, T>
where
	F: FnOnce(&'a T),
	T: ?Sized,
{
	fn drop(&mut self) {
		if let Some(deferred_fn) = mem::take(&mut self.deferred_fn) {
			(deferred_fn)(self.param);
		} else {
			error!("defer deferred record failed, event is gone");
		}
	}
}

pub trait DeferRecorder {
	#[must_use = "metric will be dropped (and thus recorded) immediately if not assigned"]
	/// Perform a record operation on this object when the returned [Deferred] object is
	/// dropped.
	fn defer_record<'a, F>(&'a self, record: F) -> Deferred<'a, F, Self>
	where
		F: FnOnce(&'a Self),
	{
		Deferred::new(self, record)
	}
}

pub trait Recorder<E, T> {
	/// Record the given event
	fn record(&self, event: E, meta: T);
}

pub trait IncrementRecorder<E>: Recorder<E, u64> {
	/// Record the given event by incrementing the counter by count
	fn increment(&self, event: E);
}

impl<E, R> IncrementRecorder<E> for R
where
	R: Recorder<E, u64>,
{
	fn increment(&self, event: E) {
		self.record(event, 1);
	}
}

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
// DefaultedUnknown is a wrapper around an Option that encodes as "unknown" when missing, rather than ""
pub struct DefaultedUnknown<T>(Option<T>);

impl DefaultedUnknown<RichStrng> {
	pub fn display(&self) -> Option<DisplayValue<&str>> {
		self.as_ref().map(|rs| display(rs.as_str()))
	}
	pub fn to_value(&self) -> Option<impl Value + '_> {
		self.as_ref().map(|rs| rs.as_str())
	}
}

impl<T> DefaultedUnknown<T> {
	pub fn inner(self) -> Option<T> {
		self.0
	}
	pub fn as_ref(&self) -> Option<&T> {
		self.0.as_ref()
	}
}

impl<T: Deref> DefaultedUnknown<T> {
	pub fn as_deref(&self) -> Option<&T::Target> {
		self.0.as_deref()
	}
}

impl<T> Default for DefaultedUnknown<T> {
	fn default() -> Self {
		Self(None)
	}
}

// Surely there is a less verbose way to do this, but I cannot find one.

impl From<String> for DefaultedUnknown<String> {
	fn from(t: String) -> Self {
		if t.is_empty() {
			DefaultedUnknown(None)
		} else {
			DefaultedUnknown(Some(t))
		}
	}
}

impl From<RichStrng> for DefaultedUnknown<RichStrng> {
	fn from(t: RichStrng) -> Self {
		if t.is_empty() {
			DefaultedUnknown(None)
		} else {
			DefaultedUnknown(Some(t))
		}
	}
}

impl From<String> for DefaultedUnknown<RichStrng> {
	fn from(t: String) -> Self {
		if t.is_empty() {
			DefaultedUnknown(None)
		} else {
			DefaultedUnknown(Some(t.into()))
		}
	}
}

impl From<Strng> for DefaultedUnknown<RichStrng> {
	fn from(t: Strng) -> Self {
		if t.is_empty() {
			DefaultedUnknown(None)
		} else {
			DefaultedUnknown(Some(t.into()))
		}
	}
}

impl From<Option<Strng>> for DefaultedUnknown<RichStrng> {
	fn from(t: Option<Strng>) -> Self {
		DefaultedUnknown(t.map(RichStrng::from))
	}
}

impl From<&Option<Strng>> for DefaultedUnknown<RichStrng> {
	fn from(t: &Option<Strng>) -> Self {
		DefaultedUnknown(t.as_ref().map(RichStrng::from))
	}
}

impl From<Option<&Strng>> for DefaultedUnknown<RichStrng> {
	fn from(t: Option<&Strng>) -> Self {
		DefaultedUnknown(t.map(RichStrng::from))
	}
}

impl<T> From<Option<T>> for DefaultedUnknown<T> {
	fn from(t: Option<T>) -> Self {
		DefaultedUnknown(t)
	}
}

impl<T> From<DefaultedUnknown<T>> for Option<T> {
	fn from(val: DefaultedUnknown<T>) -> Self {
		val.0
	}
}

impl<T: EncodeLabelValue> EncodeLabelValue for DefaultedUnknown<T> {
	fn encode(&self, writer: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
		match self {
			DefaultedUnknown(Some(i)) => i.encode(writer),
			DefaultedUnknown(None) => writer.write_str("unknown"),
		}
	}
}

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
// EncodeDisplay is a wrapper around a type that will be encoded with display
pub struct EncodeDisplay<T>(T);

impl<T: Display> EncodeLabelValue for EncodeDisplay<T> {
	fn encode(&self, writer: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
		writer.write_str(&self.0.to_string())
	}
}

impl<T: Display> From<T> for EncodeDisplay<T> {
	fn from(value: T) -> Self {
		EncodeDisplay(value)
	}
}

impl<T: Display> From<Option<T>> for DefaultedUnknown<EncodeDisplay<T>> {
	fn from(t: Option<T>) -> Self {
		DefaultedUnknown(t.map(EncodeDisplay::from))
	}
}

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
// EncodeDebug is a wrapper around a type that will be encoded with display
pub struct EncodeDebug<T>(T);

impl<T: Debug> EncodeLabelValue for EncodeDebug<T> {
	fn encode(&self, writer: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
		write!(writer, "{:?}", self.0)
	}
}

impl<T: Debug> From<T> for EncodeDebug<T> {
	fn from(value: T) -> Self {
		EncodeDebug(value)
	}
}

impl<T: Debug> From<Option<T>> for DefaultedUnknown<EncodeDebug<T>> {
	fn from(t: Option<T>) -> Self {
		DefaultedUnknown(t.map(EncodeDebug::from))
	}
}

/// A label set whose hash is computed once, so repeated metric lookups with the same labels hash a
/// single u64 instead of every label value.
#[derive(Clone, Debug)]
pub struct Prehashed<T> {
	value: T,
	hash: u64,
}

impl<T: Hash> Prehashed<T> {
	pub fn new(value: T) -> Self {
		let hash =
			std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one(&value);
		Self { value, hash }
	}
}

impl<T> Prehashed<T> {
	pub fn into_inner(self) -> T {
		self.value
	}
}

impl<T> Hash for Prehashed<T> {
	fn hash<H: Hasher>(&self, state: &mut H) {
		state.write_u64(self.hash)
	}
}

impl<T: PartialEq> PartialEq for Prehashed<T> {
	fn eq(&self, other: &Self) -> bool {
		self.hash == other.hash && self.value == other.value
	}
}

impl<T: Eq> Eq for Prehashed<T> {}

impl<T: EncodeLabelSet> EncodeLabelSet for Prehashed<T> {
	fn encode(&self, encoder: &mut LabelSetEncoder) -> Result<(), Error> {
		self.value.encode(encoder)
	}
}

/// EncodeArc makes a shared `Arc<T>` label set encodable, with its hash computed once.
#[derive(Hash, PartialEq, Eq, Clone, Debug)]
pub struct EncodeArc<T>(Prehashed<Arc<T>>);

impl<T: Hash + Default> Default for EncodeArc<T> {
	fn default() -> Self {
		Arc::new(T::default()).into()
	}
}

impl<T: EncodeLabelSet> EncodeLabelSet for EncodeArc<T> {
	fn encode(&self, encoder: &mut LabelSetEncoder) -> Result<(), Error> {
		self.0.value.encode(encoder)
	}
}

impl<T: Hash> From<Arc<T>> for EncodeArc<T> {
	fn from(value: Arc<T>) -> Self {
		EncodeArc(Prehashed::new(value))
	}
}

/// OptionallyEncode is a wrapper that will optionally encode the entire label set.
/// This differs from something like DefaultedUnknown which handles only the value - this makes the
/// entire label not show up.
#[derive(Clone, Hash, Default, Debug, PartialEq, Eq)]
pub struct OptionallyEncode<T>(Option<T>);

impl<T> From<Option<T>> for OptionallyEncode<T> {
	fn from(t: Option<T>) -> Self {
		OptionallyEncode(t)
	}
}

impl<T: EncodeLabelSet> EncodeLabelSet for OptionallyEncode<T> {
	fn encode(&self, encoder: &mut LabelSetEncoder) -> Result<(), std::fmt::Error> {
		match &self.0 {
			None => Ok(()),
			Some(ll) => ll.encode(encoder),
		}
	}
}

#[derive(Hash, PartialEq, Eq, Clone, Debug, Default)]
pub struct CustomField(Arc<[(RichStrng, DefaultedUnknown<RichStrng>)]>);

impl CustomField {
	pub fn new<K: Into<Strng>, V: Into<Strng>>(i: impl Iterator<Item = (K, Option<V>)>) -> Self {
		Self(
			i.into_iter()
				.map(|(k, v)| (RichStrng::from(k), DefaultedUnknown(v.map(RichStrng::from))))
				.collect(),
		)
	}
}

impl EncodeLabelSet for CustomField {
	fn encode(&self, encoder: &mut LabelSetEncoder) -> Result<(), Error> {
		self.0.as_ref().encode(encoder)
	}
}

#[derive(Copy, Clone, Hash, Debug, PartialEq, Eq, Default)]
pub enum OutboundCallSubtype {
	// Primary
	#[default]
	Http,
	Llm,
	Mcp,

	// Policy
	ExtAuthz,
	Substrate,
	ExtProc,
	Guardrail,
	RateLimit,
	Oidc,
	Callout,
	Custom(&'static str),
}

impl OutboundCallSubtype {
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Http => "Http",
			Self::Llm => "Llm",
			Self::Mcp => "Mcp",
			Self::ExtAuthz => "ExtAuthz",
			Self::Substrate => "Substrate",
			Self::ExtProc => "ExtProc",
			Self::Guardrail => "Guardrail",
			Self::RateLimit => "RateLimit",
			Self::Oidc => "Oidc",
			Self::Callout => "Callout",
			Self::Custom(name) => name,
		}
	}
}

impl serde::Serialize for OutboundCallSubtype {
	fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.serialize_str(self.as_str())
	}
}

impl<'de> serde::Deserialize<'de> for OutboundCallSubtype {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let s = String::deserialize(deserializer)?;
		Ok(match s.as_str() {
			"Http" => Self::Http,
			"Llm" => Self::Llm,
			"Mcp" => Self::Mcp,
			"ExtAuthz" => Self::ExtAuthz,
			"Substrate" => Self::Substrate,
			"ExtProc" => Self::ExtProc,
			"Guardrail" => Self::Guardrail,
			"RateLimit" => Self::RateLimit,
			"Oidc" => Self::Oidc,
			"Callout" => Self::Callout,
			_ => return Err(serde::de::Error::custom(format!("unknown subtype {s}"))),
		})
	}
}

impl EncodeLabelValue for OutboundCallSubtype {
	fn encode(&self, encoder: &mut LabelValueEncoder) -> Result<(), Error> {
		self.as_str().encode(encoder)
	}
}
