use std::borrow::Cow;
use std::cmp::Ordering;
use std::convert::{TryFrom, TryInto};
use std::fmt::{Debug, Display, Formatter};
use std::ops;
use std::ops::Deref;
use std::sync::Arc;

use bytes::Bytes;
use cel::types::dynamic::{DynamicType, DynamicValue};
use serde::de::Error as DeError;
use serde::ser::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::common::ast::{CallExpr, EntryExpr, Expr, OptimizedExpr, operators};
use crate::common::types;
use crate::common::types::Type;
use crate::common::value::CelVal;
use crate::context::{Context, SingleVarResolver, VariableResolver};
use crate::functions::FunctionContext;
pub use crate::types::bytes::BytesValue;
pub use crate::types::list::ListValue;
pub use crate::types::map::{Key, KeyRef, MapValue};
pub use crate::types::opaque::{Opaque, OpaqueValue};
pub use crate::types::optional::OptionalValue;
pub use crate::types::string::StringValue;
use crate::types::time::{TsOp, checked_op};
use crate::{ExecutionError, Expression};

pub trait TryIntoValue<'a> {
	type Error: std::error::Error + 'static + Send + Sync;
	fn try_into_value(self) -> Result<Value<'a>, Self::Error>;
}

impl<'a, T: serde::Serialize> TryIntoValue<'a> for T {
	type Error = crate::ser::SerializationError;
	fn try_into_value(self) -> Result<Value<'a>, Self::Error> {
		crate::ser::to_value(self)
	}
}

#[derive(Clone)]
pub enum Value<'a> {
	List(ListValue<'a>),
	Map(MapValue<'a>),

	// Atoms
	Int(i64),
	UInt(u64),
	Float(f64),
	Bool(bool),

	Duration(chrono::Duration),
	Timestamp(chrono::DateTime<chrono::FixedOffset>),

	/// User-defined object values implementing [`Opaque`].
	Object(OpaqueValue<'a>),
	Dynamic(DynamicValue<'a>),

	String(StringValue<'a>),
	Bytes(BytesValue<'a>),

	Null,
	Type(Type<'static>),
}

impl Serialize for Value<'_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self
			.json()
			.map_err(|e| S::Error::custom(e.to_string()))?
			.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for Value<'static> {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let js = serde_json::Value::deserialize(deserializer)?;
		crate::to_value(&js).map_err(|e| D::Error::custom(format!("{}", e)))
	}
}

impl<'a> Value<'a> {
	pub fn maybe_materialize(&self) -> Value<'_> {
		if self.auto_materialize() {
			self.materialize()
		} else {
			Value::Dynamic(DynamicValue::new(self))
		}
	}
	pub fn always_materialize(&self) -> Cow<'_, Value<'a>> {
		if let Value::Dynamic(d) = self {
			Cow::Owned(d.materialize())
		} else {
			Cow::Borrowed(self)
		}
	}
	pub fn always_materialize_owned(self) -> Value<'a> {
		if let Value::Dynamic(d) = self {
			d.materialize()
		} else {
			self
		}
	}
}
impl Value<'_> {
	pub fn as_unsigned(&self) -> Result<usize, ExecutionError> {
		match self {
			Value::Int(i) => {
				usize::try_from(*i).map_err(|_e| ExecutionError::Conversion("usize", self.as_static()))
			},
			Value::UInt(u) => {
				usize::try_from(*u).map_err(|_e| ExecutionError::Conversion("usize", self.as_static()))
			},
			Value::Dynamic(d) => {
				let res = d.materialize().as_unsigned();
				debug_assert!(res.is_err(), "numbers should be auto_materialized");
				res
			},
			_ => Err(ExecutionError::Conversion("usize", self.as_static())),
		}
	}

	pub fn as_signed(&self) -> Result<i64, ExecutionError> {
		match self {
			Value::Int(i) => Ok(*i),
			Value::UInt(u) => {
				i64::try_from(*u).map_err(|_e| ExecutionError::Conversion("i64", self.as_static()))
			},
			Value::Dynamic(d) => {
				let res = d.materialize().as_signed();
				debug_assert!(res.is_err(), "numbers should be auto_materialized");
				res
			},
			_ => Err(ExecutionError::Conversion("i64", self.as_static())),
		}
	}

	pub fn as_bool(&self) -> Result<bool, ExecutionError> {
		match self {
			Value::Bool(b) => Ok(*b),
			Value::Dynamic(d) => {
				let res = d.materialize().as_bool();
				debug_assert!(res.is_err(), "bools should be auto_materialized");
				res
			},
			_ => Err(ExecutionError::Conversion("bool", self.as_static())),
		}
	}

	/// as_bytes converts a Value into bytes
	/// warning: callers are responsible for materializing values due to ownership
	pub fn as_bytes_pre_materialized(&self) -> Result<&[u8], ExecutionError> {
		match self {
			Value::String(b) => Ok(b.as_ref().as_bytes()),
			Value::Bytes(b) => Ok(b.as_ref()),
			_ => Err(ExecutionError::Conversion("bytes", self.as_static())),
		}
	}
	/// warning: callers are responsible for materializing values due to ownership
	pub fn as_bytes_owned(&self) -> Result<Bytes, ExecutionError> {
		match self {
			Value::String(s) => Ok(Bytes::copy_from_slice(s.as_ref().as_bytes())),
			Value::Bytes(BytesValue::Bytes(b)) => Ok(b.clone()),
			Value::Bytes(b) => Ok(Bytes::copy_from_slice(b.as_ref())),
			Value::Dynamic(d) => {
				// No assertion here as there are viable cases for not auto materializing bytes/string
				d.materialize().as_bytes_owned()
			},
			_ => Err(ExecutionError::Conversion("bytes", self.as_static())),
		}
	}

	pub fn as_string(&self) -> Result<String, ExecutionError> {
		self.as_str().map(|s| s.into_owned())
	}

	// Note: may allocate
	pub fn as_str(&self) -> Result<Cow<'_, str>, ExecutionError> {
		match self {
			Value::String(v) => Ok(Cow::Borrowed(v.as_ref())),
			Value::Bool(v) => {
				if *v {
					Ok(Cow::Borrowed("true"))
				} else {
					Ok(Cow::Borrowed("false"))
				}
			},
			Value::Int(v) => Ok(Cow::Owned(v.to_string())),
			Value::UInt(v) => Ok(Cow::Owned(v.to_string())),
			Value::Bytes(v) => {
				use base64::Engine;
				Ok(Cow::Owned(
					base64::prelude::BASE64_STANDARD.encode(v.as_ref()),
				))
			},
			_ => Err(ExecutionError::Conversion("string", self.as_static())),
		}
	}
}

fn _assert_covariant<'short>(v: Value<'static>) -> Value<'short> {
	v // ✅ If this compiles, Value is covariant in 'a
}

impl PartialEq for Value<'_> {
	fn eq(&self, other: &Self) -> bool {
		match (self, other) {
			(Value::Dynamic(a), b) => a.materialize() == *b,
			(a, Value::Dynamic(b)) => *a == b.materialize(),
			(Value::Map(a), Value::Map(b)) => a == b,
			(Value::List(a), Value::List(b)) => {
				a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a == b)
			},
			(Value::Int(a), Value::Int(b)) => a == b,
			(Value::UInt(a), Value::UInt(b)) => a == b,
			(Value::Float(a), Value::Float(b)) => a == b,
			(Value::String(a), Value::String(b)) => a.as_ref() == b.as_ref(),
			(Value::Bytes(a), Value::Bytes(b)) => a.as_ref() == b.as_ref(),
			(Value::Bool(a), Value::Bool(b)) => a == b,
			(Value::Null, Value::Null) => true,

			(Value::Duration(a), Value::Duration(b)) => a == b,

			(Value::Timestamp(a), Value::Timestamp(b)) => a == b,
			// Allow different numeric types to be compared without explicit casting.
			(Value::Int(a), Value::UInt(b)) => a
				.to_owned()
				.try_into()
				.map(|a: u64| a == *b)
				.unwrap_or(false),
			(Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
			(Value::UInt(a), Value::Int(b)) => a
				.to_owned()
				.try_into()
				.map(|a: i64| a == *b)
				.unwrap_or(false),
			(Value::UInt(a), Value::Float(b)) => (*a as f64) == *b,
			(Value::Float(a), Value::Int(b)) => *a == (*b as f64),
			(Value::Float(a), Value::UInt(b)) => *a == (*b as f64),
			(Value::Object(a), Value::Object(b)) => a.eq(b),
			(Value::Type(a), Value::Type(b)) => a == b,
			(_, _) => false,
		}
	}
}

/// For `map()` / `filter()`, whose loop step is `@result + [e]` or `cond ? @result + [e] : @result`
/// under an always-true loop condition, the optional `cond` and the `[e]` appended on each step.
/// Users cannot name `@result`, so nothing observes the list between steps and it can be built in
/// place instead of copied on every step.
fn append_step(
	comprehension: &crate::common::ast::ComprehensionExpr,
) -> Option<(Option<&Expression>, &Expression)> {
	let is_accu = |e: &Expression| matches!(&e.expr, Expr::Ident(n) if *n == comprehension.accu_var);
	let always = matches!(
		&comprehension.loop_cond.expr,
		Expr::Literal(CelVal::Boolean(true)) | Expr::Inline(Value::Bool(true))
	);
	if comprehension.accu_var != "@result" || !always {
		return None;
	}
	let (cond, add) = match &comprehension.loop_step.expr {
		Expr::Call(call)
			if call.func_name == operators::CONDITIONAL
				&& call.args.len() == 3
				&& is_accu(&call.args[2]) =>
		{
			(Some(&call.args[0]), &call.args[1])
		},
		_ => (None, &comprehension.loop_step),
	};
	let Expr::Call(add) = &add.expr else {
		return None;
	};
	if add.func_name != operators::ADD
		|| add.target.is_some()
		|| add.args.len() != 2
		|| !is_accu(&add.args[0])
	{
		return None;
	}
	let elems = &add.args[1];
	match &elems.expr {
		Expr::List(l) if l.optional_indices.is_empty() => Some((cond, elems)),
		Expr::Inline(Value::List(_)) => Some((cond, elems)),
		_ => None,
	}
}

/// For `all()` / `exists()`, which fold `@result && x` / `@result || x` until it is decided, the value
/// of `x` that decides the result (`false` for `&&`, `true` for `||`) and `x` itself. Until then
/// `@result` is always the opposite value.
fn quantifier(
	comprehension: &crate::common::ast::ComprehensionExpr,
) -> Option<(bool, &Expression)> {
	let is_accu = |e: &Expression| matches!(&e.expr, Expr::Ident(n) if *n == comprehension.accu_var);
	let (Expr::Call(cond), Expr::Call(step)) =
		(&comprehension.loop_cond.expr, &comprehension.loop_step.expr)
	else {
		return None;
	};
	let deciding = match step.func_name.as_str() {
		operators::LOGICAL_AND => false,
		operators::LOGICAL_OR => true,
		_ => return None,
	};
	let init = match &comprehension.accu_init.expr {
		Expr::Literal(CelVal::Boolean(b)) | Expr::Inline(Value::Bool(b)) => *b,
		_ => return None,
	};
	match step.args.as_slice() {
		[accu, x]
			if init != deciding
				&& cond.func_name == operators::NOT_STRICTLY_FALSE
				&& is_accu(accu)
				&& is_accu(&comprehension.result) =>
		{
			Some((deciding, x))
		},
		_ => None,
	}
}

/// Applies an ordering operator. NaN compared against any number is false.
fn compare<'a>(left: &Value<'_>, right: &Value<'_>, op: fn(Ordering) -> bool) -> ResolveResult<'a> {
	match left.partial_cmp(right) {
		Some(o) => Ok(Value::Bool(op(o))),
		None
			if matches!(left, Value::Int(_) | Value::UInt(_) | Value::Float(_))
				&& matches!(right, Value::Int(_) | Value::UInt(_) | Value::Float(_)) =>
		{
			Ok(Value::Bool(false))
		},
		None => Err(ExecutionError::ValuesNotComparable(
			left.as_static(),
			right.as_static(),
		)),
	}
}

impl Eq for Value<'_> {}

impl PartialOrd for Value<'_> {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		match (self, other) {
			(Value::Dynamic(a), b) => a.materialize().partial_cmp(b),
			(a, Value::Dynamic(b)) => a.partial_cmp(&b.materialize()),
			(Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
			(Value::UInt(a), Value::UInt(b)) => Some(a.cmp(b)),
			(Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
			(Value::String(a), Value::String(b)) => Some(a.as_ref().cmp(b.as_ref())),
			(Value::Bytes(a), Value::Bytes(b)) => Some(a.as_ref().cmp(b.as_ref())),
			(Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
			(Value::Null, Value::Null) => Some(Ordering::Equal),

			(Value::Duration(a), Value::Duration(b)) => Some(a.cmp(b)),

			(Value::Timestamp(a), Value::Timestamp(b)) => Some(a.cmp(b)),
			// Allow different numeric types to be compared without explicit casting.
			(Value::Int(a), Value::UInt(b)) => Some(
				a.to_owned()
					.try_into()
					.map(|a: u64| a.cmp(b))
					// If the i64 doesn't fit into a u64 it must be less than 0.
					.unwrap_or(Ordering::Less),
			),
			(Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
			(Value::UInt(a), Value::Int(b)) => Some(
				a.to_owned()
					.try_into()
					.map(|a: i64| a.cmp(b))
					// If the u64 doesn't fit into a i64 it must be greater than i64::MAX.
					.unwrap_or(Ordering::Greater),
			),
			(Value::UInt(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
			(Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)),
			(Value::Float(a), Value::UInt(b)) => a.partial_cmp(&(*b as f64)),
			_ => None,
		}
	}
}

impl Debug for Value<'_> {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		match self {
			Value::List(l) => {
				write!(f, "List([")?;
				let mut iter = l.iter();
				if let Some(first) = iter.next() {
					write!(f, "{:?}", first)?;
					for item in iter {
						write!(f, ", {:?}", item)?;
					}
				}
				write!(f, "])")
			},
			Value::Map(m) => write!(f, "Map({:?})", m),
			Value::Int(i) => write!(f, "Int({:?})", i),
			Value::UInt(u) => write!(f, "UInt({:?})", u),
			Value::Float(d) => write!(f, "Float({:?})", d),
			Value::String(s) => write!(f, "String({:?})", s.as_ref()),
			Value::Bytes(b) => write!(f, "Bytes({:?})", b.as_ref()),
			Value::Bool(b) => write!(f, "Bool({:?})", b),

			Value::Duration(d) => write!(f, "Duration({:?})", d),

			Value::Timestamp(t) => write!(f, "Timestamp({:?})", t),
			Value::Object(obj) => write!(f, "Object<{}>({:?})", obj.type_name(), obj),
			Value::Dynamic(obj) => write!(f, "Dynamic({:?})", obj),
			Value::Null => write!(f, "Null"),
			Value::Type(t) => write!(f, "Type({})", t.name()),
		}
	}
}

impl From<CelVal> for Value<'static> {
	fn from(val: CelVal) -> Self {
		match val {
			CelVal::String(s) => Value::String(StringValue::Owned(Arc::from(s.as_ref()))),
			CelVal::Boolean(b) => Value::Bool(b),
			CelVal::Int(i) => Value::Int(i),
			CelVal::UInt(u) => Value::UInt(u),
			CelVal::Double(d) => Value::Float(d),
			CelVal::Bytes(bytes) => Value::Bytes(BytesValue::Owned(bytes.into())),
			CelVal::Null => Value::Null,
			v => unimplemented!("{v:?}"),
		}
	}
}

#[derive(Clone, Copy, Debug)]
pub enum ValueType {
	List,
	Map,
	Function,
	Int,
	UInt,
	Float,
	String,
	Bytes,
	Bool,
	Duration,
	Timestamp,
	Object,
	Null,
	Type,
}

impl ValueType {
	pub fn as_str(&self) -> &'static str {
		match self {
			ValueType::List => "list",
			ValueType::Map => "map",
			ValueType::Function => "function",
			ValueType::Int => "int",
			ValueType::UInt => "uint",
			ValueType::Float => "float",
			ValueType::String => "string",
			ValueType::Bytes => "bytes",
			ValueType::Bool => "bool",
			ValueType::Object => "object",
			ValueType::Duration => "duration",
			ValueType::Timestamp => "timestamp",
			ValueType::Null => "null",
			ValueType::Type => "type",
		}
	}
}
impl Display for ValueType {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}

impl<'a> Value<'a> {
	pub fn type_of(&self) -> ValueType {
		match self {
			Value::List(_) => ValueType::List,
			Value::Map(_) => ValueType::Map,
			Value::Int(_) => ValueType::Int,
			Value::UInt(_) => ValueType::UInt,
			Value::Float(_) => ValueType::Float,
			Value::String(_) => ValueType::String,
			Value::Bytes(_) => ValueType::Bytes,
			Value::Bool(_) => ValueType::Bool,
			Value::Object(_) => ValueType::Object,
			Value::Dynamic(_) => ValueType::Object,

			Value::Duration(_) => ValueType::Duration,

			Value::Timestamp(_) => ValueType::Timestamp,
			Value::Null => ValueType::Null,
			Value::Type(_) => ValueType::Type,
		}
	}

	pub fn is_zero(&self) -> bool {
		match self {
			Value::List(v) => v.is_empty(),
			Value::Map(v) => v.is_empty(),
			Value::Int(0) => true,
			Value::UInt(0) => true,
			Value::Float(f) => *f == 0.0,
			Value::String(v) => v.is_empty(),
			Value::Bytes(v) => v.as_ref().is_empty(),
			Value::Bool(false) => true,

			Value::Duration(v) => v.is_zero(),
			Value::Null => true,
			_ => false,
		}
	}

	pub fn error_expected_type(&self, expected: ValueType) -> ExecutionError {
		ExecutionError::UnexpectedType {
			got: self.type_of().as_str(),
			want: expected.as_str(),
		}
	}
}

// Convert Vec<T> to Value
impl<T: Into<Value<'static>>> From<Vec<T>> for Value<'static> {
	fn from(v: Vec<T>) -> Self {
		Value::List(ListValue::Owned(v.into_iter().map(|v| v.into()).collect()))
	}
}

// Convert Vec<u8> to Value
impl From<Vec<u8>> for Value<'static> {
	fn from(v: Vec<u8>) -> Self {
		Value::Bytes(BytesValue::Owned(v.into()))
	}
}

// Convert Bytes to Value
impl From<::bytes::Bytes> for Value<'static> {
	fn from(v: ::bytes::Bytes) -> Self {
		Value::Bytes(BytesValue::Bytes(v))
	}
}

// Convert &Bytes to Value
impl From<&::bytes::Bytes> for Value<'static> {
	fn from(v: &::bytes::Bytes) -> Self {
		Value::Bytes(BytesValue::Bytes(v.clone()))
	}
}

// Convert String to Value
impl From<Arc<str>> for Value<'static> {
	fn from(v: Arc<str>) -> Self {
		Value::String(StringValue::Owned(v))
	}
}

impl From<String> for Value<'static> {
	fn from(v: String) -> Self {
		Value::String(StringValue::Owned(Arc::from(v.as_ref())))
	}
}

impl<'a> From<&'a str> for Value<'a> {
	fn from(v: &'a str) -> Self {
		Value::String(StringValue::Borrowed(v))
	}
}

impl<'a> From<&'a String> for Value<'a> {
	fn from(v: &'a String) -> Self {
		Value::String(StringValue::Borrowed(v))
	}
}

// Convert Option<T> to Value
impl<T: Into<Value<'static>>> From<Option<T>> for Value<'static> {
	fn from(v: Option<T>) -> Self {
		match v {
			Some(v) => v.into(),
			None => Value::Null,
		}
	}
}

impl From<ExecutionError> for ResolveResult<'static> {
	fn from(value: ExecutionError) -> Self {
		Err(value)
	}
}

pub type ResolveResult<'a> = Result<Value<'a>, ExecutionError>;

impl<'a> From<Value<'a>> for ResolveResult<'a> {
	fn from(value: Value<'a>) -> Self {
		Ok(value)
	}
}

impl<'a> Value<'a> {
	pub fn as_static(&self) -> Value<'static> {
		match self {
			Value::List(l) => match l {
				ListValue::Borrowed(items) => Value::List(ListValue::Owned(
					items.iter().map(|v| v.as_static()).collect(),
				)),
				ListValue::PartiallyOwned(items) => Value::List(ListValue::Owned(
					items.iter().map(|v| v.as_static()).collect(),
				)),
				ListValue::Shared(items) => Value::List(ListValue::Owned(Arc::clone(items))),
				ListValue::Owned(items) => Value::List(ListValue::Owned(items.clone())),
			},
			Value::Map(m) => match m {
				MapValue::Shared(map) => Value::Map(MapValue::Owned(Arc::clone(map))),
				MapValue::Owned(map) => Value::Map(MapValue::Owned(map.clone())),
				MapValue::Borrow(_) => Value::Map(MapValue::Owned(Arc::new(m.iter_owned().collect()))),
			},
			Value::Int(i) => Value::Int(*i),
			Value::UInt(u) => Value::UInt(*u),
			Value::Float(f) => Value::Float(*f),
			Value::Bool(b) => Value::Bool(*b),
			Value::Object(obj) => Value::Object(obj.as_static()),
			Value::Dynamic(d) => d.materialize().as_static(),

			Value::Duration(d) => Value::Duration(*d),

			Value::Timestamp(t) => Value::Timestamp(*t),
			Value::Type(t) => Value::Type(t.clone()),
			Value::String(s) => match s {
				StringValue::Borrowed(str_ref) => Value::String(StringValue::Owned(Arc::from(*str_ref))),
				StringValue::Shared(owned) => Value::String(StringValue::Owned(Arc::clone(owned))),
				StringValue::Owned(owned) => Value::String(StringValue::Owned(owned.clone())),
			},
			Value::Bytes(b) => match b {
				BytesValue::Borrowed(bytes) => Value::Bytes(BytesValue::Owned(Arc::from(*bytes))),
				BytesValue::Owned(vec) => Value::Bytes(BytesValue::Owned(vec.clone())),
				BytesValue::Bytes(bytes) => Value::Bytes(BytesValue::Bytes(bytes.clone())),
			},
			Value::Null => Value::Null,
		}
	}

	/// Returns `value` without cloning what it points to. Threads that evaluate the same expression
	/// share its constants, and would contend on their reference counts.
	pub fn shared(value: &'a Value<'static>) -> Value<'a> {
		match value {
			Value::String(StringValue::Owned(s)) => Value::String(StringValue::Shared(s)),
			Value::List(ListValue::Owned(l)) => Value::List(ListValue::Shared(l)),
			Value::Map(MapValue::Owned(m)) => Value::Map(MapValue::Shared(m)),
			Value::Object(o) => Value::Object(o.shared()),
			Value::Bytes(BytesValue::Owned(b)) => Value::Bytes(BytesValue::Borrowed(b)),
			v => v.clone(),
		}
	}

	pub fn resolve_materialized<'vars: 'a, 'rf>(
		expr: &'vars Expression,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		Self::resolve(expr, ctx, resolver).map(|v| v.always_materialize_owned())
	}

	pub fn resolve<'vars: 'a, 'rf>(
		expr: &'vars Expression,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		let resolve = |e| Value::resolve(e, ctx, resolver);
		match &expr.expr {
			Expr::Optimized {
				optimized,
				original,
			} => match resolver.resolve_direct(optimized) {
				Some(Some(v)) => Ok(v),
				Some(None) => match optimized {
					OptimizedExpr::HeaderLookup { missing_key, .. } => {
						Err(ExecutionError::NoSuchKey(missing_key.clone()))
					},
				},
				None => resolve(original),
			},
			Expr::Literal(val) => Ok(val.clone().into()),
			Expr::Inline(val) => Ok(Value::shared(val)),
			Expr::Call(call) => Self::resolve_call(call, ctx, resolver),
			Expr::Ident(name) => {
				if let Some(v) = resolver.resolve(name) {
					return Ok(v);
				}
				if let Some(t) = standard_type(name) {
					return Ok(Value::Type(t));
				}
				Err(ExecutionError::UndeclaredReference(name.to_string().into()))
			},
			Expr::Select(select) => {
				let left_op = select.operand.deref();
				if !select.test {
					if let Expr::Ident(name) = &left_op.expr {
						if let Some(v) = resolver.resolve_member(name, &select.field) {
							return v.ok_or_else(|| ExecutionError::NoSuchKey(select.field.clone()));
						}
					}
				}
				let left: Value<'a> = resolve(left_op)?;
				if select.test {
					if let Value::Dynamic(d) = &left {
						return Ok(Value::Bool(d.field(&select.field).is_some()));
					}
					match left.always_materialize().as_ref() {
						Value::Map(map) => {
							let b = map.contains_key(&KeyRef::String(select.field.as_ref().into()));
							Ok(Value::Bool(b))
						},
						_ => Ok(Value::Bool(false)),
					}
				} else {
					left.member(&select.field)
				}
			},
			Expr::List(list_expr) => Self::resolve_list(list_expr, ctx, resolver),
			Expr::Map(map_expr) => Self::resolve_map(map_expr, ctx, resolver),
			Expr::Comprehension(comprehension) => {
				Self::resolve_comprehension(comprehension, ctx, resolver)
			},
			Expr::Struct(_) => Err(ExecutionError::UnsupportedStruct),
			Expr::Unspecified => panic!("Can't evaluate Unspecified Expr"),
		}
	}

	#[inline(never)]
	fn resolve_call<'vars: 'a, 'rf>(
		call: &'vars CallExpr,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		let resolve = |e| Value::resolve(e, ctx, resolver);
		let resolve_materialized = |e| Value::resolve_materialized(e, ctx, resolver);
		// For operands that are only read: constants are used in place.
		let resolve_operand =
			|e: &'vars Expression| -> Result<Cow<'vars, Value<'vars>>, ExecutionError> {
				match &e.expr {
					Expr::Inline(v) => Ok(Cow::Borrowed(v)),
					_ => Ok(Cow::Owned(resolve_materialized(e)?)),
				}
			};
		if call.args.len() == 3 && call.func_name == operators::CONDITIONAL {
			let cond = resolve(&call.args[0])?;
			return if cond.to_bool()? {
				resolve(&call.args[1])
			} else {
				resolve(&call.args[2])
			};
		}
		if call.args.len() == 2 {
			match call.func_name.as_str() {
				op @ (operators::ADD
				| operators::SUBSTRACT
				| operators::DIVIDE
				| operators::MULTIPLY
				| operators::MODULO) => {
					// Parser builds `a op b op c op ...` as a left-recursive tree; walk the
					// left spine iteratively so deep chains don't recurse (and overflow).
					let mut rhs_rev = Vec::new();
					let mut leftmost = &call.args[0];
					while let Expr::Call(inner) = &leftmost.expr
						&& inner.args.len() == 2
						&& inner.func_name == op
					{
						rhs_rev.push(&inner.args[1]);
						leftmost = &inner.args[0];
					}
					let rest = rhs_rev.into_iter().rev().chain([&call.args[1]]);
					let mut acc = resolve_materialized(leftmost)?;
					if op == operators::ADD
						&& let Value::String(first) = &acc
					{
						// Only a string can be added to a string, so the rest of the chain is appended to it.
						let mut text = String::with_capacity(first.len() + 64);
						text.push_str(first);
						for rhs in rest {
							match resolve_materialized(rhs)? {
								Value::String(r) => text.push_str(&r),
								// This addition always fails. It reports the text so far and `r` in the error.
								r => return Value::from(text) + r,
							}
						}
						return Ok(text.into());
					}
					for rhs in rest {
						let r = resolve(rhs)?;
						acc = match op {
							operators::ADD => (acc + r)?,
							operators::SUBSTRACT => (acc - r)?,
							operators::DIVIDE => (acc / r)?,
							operators::MULTIPLY => (acc * r)?,
							operators::MODULO => (acc % r)?,
							_ => unreachable!(),
						};
					}
					return Ok(acc);
				},
				operators::EQUALS => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return Value::Bool(left.eq(&right)).into();
				},
				operators::NOT_EQUALS => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return Value::Bool(left.ne(&right)).into();
				},
				operators::LESS => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return compare(&left, &right, |o| o == Ordering::Less);
				},
				operators::LESS_EQUALS => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return compare(&left, &right, |o| o != Ordering::Greater);
				},
				operators::GREATER => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return compare(&left, &right, |o| o == Ordering::Greater);
				},
				operators::GREATER_EQUALS => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve_operand(&call.args[1])?;
					return compare(&left, &right, |o| o != Ordering::Less);
				},
				operators::IN => {
					let left = resolve_operand(&call.args[0])?;
					let right = resolve(&call.args[1])?;
					if let Value::Dynamic(d) = &right
						&& let Value::String(k) = left.as_ref()
						&& d.field(k.as_ref()).is_some()
					{
						// Optimistically attempt to lookup without materializing.
						// This will fail for lists, string vs string, etc and fallback to slow path.
						return Value::Bool(true).into();
					}
					match (left.as_ref(), right.always_materialize_owned()) {
						(Value::String(l), Value::String(r)) => {
							return Value::Bool(r.as_ref().contains(l.as_ref())).into();
						},
						(any, Value::List(v)) => {
							return Value::Bool(v.as_ref().contains(any)).into();
						},
						(any, Value::Map(m)) => match KeyRef::try_from(any) {
							Ok(key) => return Value::Bool(m.get(&key).is_some()).into(),
							Err(_) => return Value::Bool(false).into(),
						},
						(left, right) => Err(ExecutionError::ValuesNotComparable(
							left.as_static(),
							right.as_static(),
						))?,
					}
				},
				operators::LOGICAL_OR => {
					let left = try_bool(resolve(&call.args[0]));
					return if matches!(left, Ok(true)) {
						Ok(true.into())
					} else {
						let right = if let Value::Bool(b) = resolve_materialized(&call.args[1])? {
							Some(b)
						} else {
							None
						};
						match (&left, right) {
							(Ok(false), Some(right)) => Ok(right.into()),
							(Err(_), Some(true)) => Ok(true.into()),
							(_, _) => Err(left.err().unwrap_or(ExecutionError::NoSuchOverload)),
						}
					};
				},
				operators::LOGICAL_AND => {
					let left = try_bool(resolve(&call.args[0]));
					return if matches!(left, Ok(false)) {
						Ok(false.into())
					} else {
						let right = if let Value::Bool(b) = resolve_materialized(&call.args[1])? {
							Some(b)
						} else {
							None
						};
						match (&left, right) {
							(Ok(true), Some(right)) => Ok(right.into()),
							(Err(_), Some(false)) => Ok(false.into()),
							(_, _) => Err(left.err().unwrap_or(ExecutionError::NoSuchOverload)),
						}
					};
				},
				operators::INDEX | operators::OPT_INDEX => {
					let mut value: Value<'a> = resolve(&call.args[0])?;
					let idx = resolve_operand(&call.args[1])?;
					let mut is_optional = call.func_name == operators::OPT_INDEX;

					if let Value::Object(obj) = &value
						&& let Some(opt_val) = obj.downcast_ref::<OptionalValue>()
					{
						is_optional = true;
						value = match opt_val.value() {
							Some(inner) => inner.clone(),
							None => {
								return Ok(OpaqueValue::new(OptionalValue::none()).into());
							},
						};
					}
					if let Value::Dynamic(d) = &value
						&& let Value::String(k) = idx.as_ref()
					{
						// TODO: in the future, if required, we could allow lookup of int for a list
						let result = d
							.field(k.as_ref())
							.ok_or_else(|| ExecutionError::NoSuchKey(k.as_owned()));
						return Self::maybe_optional(is_optional, result);
					};

					// Since we already established we cannot use dynamic, materialize
					let result = match (value.always_materialize_owned(), idx.as_ref()) {
						(Value::List(items), &Value::Int(idx)) => {
							if idx >= 0 && (idx as usize) < items.len() {
								let x: Value<'a> = items.as_ref()[idx as usize].clone();
								x.into()
							} else {
								Err(ExecutionError::IndexOutOfBounds(idx.into()))
							}
						},
						(Value::List(items), &Value::UInt(idx)) => {
							if (idx as usize) < items.len() {
								items.as_ref()[idx as usize].clone().into()
							} else {
								Err(ExecutionError::IndexOutOfBounds(idx.into()))
							}
						},
						(Value::List(items), &Value::Float(idx)) => {
							// Whole-number doubles index like an int.
							if idx.fract() == 0.0 && idx >= 0.0 && idx < items.len() as f64 {
								items.as_ref()[idx as usize].clone().into()
							} else if idx.fract() == 0.0 {
								Err(ExecutionError::IndexOutOfBounds(idx.into()))
							} else {
								Err(ExecutionError::UnsupportedListIndex(idx.into()))
							}
						},
						(Value::String(_), &Value::Int(idx)) => {
							Err(ExecutionError::NoSuchKey(idx.to_string().into()))
						},
						(Value::Map(map), Value::String(property)) => map
							.get(&KeyRef::String(StringValue::Borrowed(property)))
							.cloned()
							.ok_or_else(|| ExecutionError::NoSuchKey(property.as_owned())),
						(Value::Map(map), &Value::Bool(property)) => map
							.get(&KeyRef::Bool(property))
							.cloned()
							.ok_or_else(|| ExecutionError::NoSuchKey(property.to_string().into())),
						(Value::Map(map), &Value::Int(property)) => map
							.get(&KeyRef::Int(property))
							.cloned()
							.ok_or_else(|| ExecutionError::NoSuchKey(property.to_string().into())),
						(Value::Map(map), &Value::UInt(property)) => map
							.get(&KeyRef::Uint(property))
							.cloned()
							.ok_or_else(|| ExecutionError::NoSuchKey(property.to_string().into())),
						(Value::Map(map), &Value::Float(property)) => {
							let idx = Value::Float(property);
							match KeyRef::try_from(&idx) {
								Ok(key) => map.get(&key).cloned(),
								Err(_) => None,
							}
							.ok_or_else(|| ExecutionError::NoSuchKey(property.to_string().into()))
						},
						(Value::Map(_), index) => Err(ExecutionError::UnsupportedMapIndex(index.as_static())),
						(Value::List(_), index) => Err(ExecutionError::UnsupportedListIndex(index.as_static())),
						(value, index) => Err(ExecutionError::UnsupportedIndex(
							value.as_static(),
							index.as_static(),
						))?,
					};

					return Self::maybe_optional(is_optional, result);
				},
				operators::OPT_SELECT => {
					let operand = resolve(&call.args[0])?;
					let field_literal = resolve_materialized(&call.args[1])?;
					let field = match field_literal {
						Value::String(s) => s.as_owned(),
						_ => {
							return Err(ExecutionError::function_error(
								"_?._",
								"field must be string",
							));
						},
					};
					if let Ok(opt_val) = <&OptionalValue>::try_from(&operand) {
						return match opt_val.value() {
							Some(inner) => {
								Ok(OpaqueValue::new(OptionalValue::of(inner.clone().member(&field)?)).into())
							},
							None => Ok(operand),
						};
					}
					return Ok(
						OpaqueValue::new(OptionalValue::of(operand.member(&field)?.as_static())).into(),
					);
				},
				_ => (),
			}
		}
		if call.args.len() == 1 {
			match call.func_name.as_str() {
				operators::LOGICAL_NOT => {
					let expr = resolve(&call.args[0])?;
					return Ok(Value::Bool(!expr.to_bool()?));
				},
				operators::NEGATE => {
					return match resolve_materialized(&call.args[0])? {
						Value::Int(i) => i
							.checked_neg()
							.map(Value::Int)
							.ok_or_else(|| ExecutionError::Overflow("negate", Value::Int(i), Value::Null)),
						Value::Float(f) => Ok(Value::Float(-f)),
						value => Err(ExecutionError::UnsupportedUnaryOperator(
							"minus",
							value.as_static(),
						)),
					};
				},
				operators::NOT_STRICTLY_FALSE => {
					return match resolve(&call.args[0])? {
						Value::Bool(b) => Ok(Value::Bool(b)),
						_ => Ok(Value::Bool(true)),
					};
				},
				_ => (),
			}
		}

		match &call.target {
			None => {
				let Some(func) = ctx.get_function(call.func_name.as_str()) else {
					return Err(ExecutionError::UndeclaredReference(
						call.func_name.clone().into(),
					));
				};
				let mut ctx = FunctionContext::new(&call.func_name, None, ctx, &call.args, resolver);
				(func)(&mut ctx)
			},
			Some(target) => {
				let qualified_func = if let Expr::Ident(prefix) = &target.expr {
					ctx.get_qualified_function(prefix, call.func_name.as_str())
				} else {
					None
				};
				if let Some(func) = qualified_func {
					let mut fctx = FunctionContext::new(&call.func_name, None, ctx, &call.args, resolver);
					return (func)(&mut fctx);
				}
				let tgt = Some(resolve(target)?);

				// Try call_function first for opaque and dynamic objects.
				if let Some(Value::Object(ob)) = &tgt {
					let mut fctx = FunctionContext::new(&call.func_name, None, ctx, &call.args, resolver);
					if let Some(result) = ob.call_function(call.func_name.as_str(), &mut fctx) {
						return result;
					}
				}
				if let Some(Value::Dynamic(dynamic)) = &tgt {
					let mut fctx = FunctionContext::new(&call.func_name, None, ctx, &call.args, resolver);
					if let Some(result) = dynamic.call_function(call.func_name.as_str(), &mut fctx) {
						return result;
					}
				}

				// Fall back to qualified_func or ctx.get_function
				let Some(func) = qualified_func.or_else(|| ctx.get_function(call.func_name.as_str()))
				else {
					return Err(ExecutionError::UndeclaredReference(
						call.func_name.clone().into(),
					));
				};
				let mut fctx = FunctionContext::new(&call.func_name, tgt, ctx, &call.args, resolver);
				(func)(&mut fctx)
			},
		}
	}

	#[inline(never)]
	fn resolve_list<'vars: 'a, 'rf>(
		list_expr: &'vars crate::common::ast::ListExpr,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		let list = list_expr
			.elements
			.iter()
			.enumerate()
			.map(|(idx, element)| {
				Value::resolve(element, ctx, resolver).map(|value| {
					if list_expr.optional_indices.contains(&idx) {
						if let Ok(opt_val) = <&OptionalValue>::try_from(&value) {
							opt_val.value().cloned().map(|v| v.as_static())
						} else {
							Some(value)
						}
					} else {
						Some(value)
					}
				})
			})
			.filter_map(|r| r.transpose())
			.collect::<Result<Arc<_>, _>>()?;
		Value::List(ListValue::PartiallyOwned(list)).into()
	}

	#[inline(never)]
	fn resolve_map<'vars: 'a, 'rf>(
		map_expr: &'vars crate::common::ast::MapExpr,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		let mut map = crate::types::map::IndexMap::with_capacity_and_hasher(
			map_expr.entries.len(),
			Default::default(),
		);
		for entry in map_expr.entries.iter() {
			let (k, v, is_optional) = match &entry.expr {
				EntryExpr::StructField(_) => panic!("WAT?"),
				EntryExpr::MapEntry(e) => (&e.key, &e.value, e.optional),
			};
			let key = Value::resolve_materialized(k, ctx, resolver)?
				.try_into()
				.map_err(ExecutionError::UnsupportedKeyType)?;
			let value = Value::resolve(v, ctx, resolver)?.as_static();

			if is_optional {
				if let Ok(opt_val) = <&OptionalValue>::try_from(&value) {
					if let Some(inner) = opt_val.value() {
						map.insert(key, inner.clone());
					}
				} else {
					map.insert(key, value);
				}
			} else {
				map.insert(key, value);
			}
		}
		Ok(Value::Map(MapValue::Owned(Arc::from(map))))
	}

	#[inline(never)]
	fn resolve_comprehension<'vars: 'a, 'rf>(
		comprehension: &'vars crate::common::ast::ComprehensionExpr,
		ctx: &'vars Context,
		resolver: &'rf dyn VariableResolver<'vars>,
	) -> ResolveResult<'a> {
		let accu_init = Value::resolve(&comprehension.accu_init, ctx, resolver)?;
		let iter = Value::resolve_materialized(&comprehension.iter_range, ctx, resolver)?;
		let mut accu = accu_init;
		if let Some((cond, elems)) = append_step(comprehension)
			&& let Value::List(init) = &accu
		{
			let mut out = init.as_ref().to_vec();
			let mut step = |item: Value<'vars>| -> Result<(), ExecutionError> {
				let with_iter = SingleVarResolver::new(resolver, &comprehension.iter_var, item);
				if let Some(cond) = cond
					&& !Value::resolve(cond, ctx, &with_iter)?.to_bool()?
				{
					return Ok(());
				}
				match &elems.expr {
					Expr::List(l) => {
						for e in &l.elements {
							out.push(Value::resolve(e, ctx, &with_iter)?);
						}
					},
					_ => match Value::resolve(elems, ctx, &with_iter)? {
						Value::List(l) => out.extend(l.as_ref().iter().cloned()),
						_ => return Err(ExecutionError::NoSuchOverload),
					},
				}
				Ok(())
			};
			match iter {
				Value::List(items) => items.as_ref().iter().try_for_each(|i| step(i.clone()))?,
				Value::Map(map) => map.iter_keys().try_for_each(|k| step(Value::from(k)))?,
				_ => return Err(crate::ExecutionError::NoSuchOverload),
			}
			let comp_resolver = SingleVarResolver::new(
				resolver,
				&comprehension.accu_var,
				Value::List(ListValue::PartiallyOwned(out.into())),
			);
			return Value::resolve(&comprehension.result, ctx, &comp_resolver);
		}
		if let Some((deciding, predicate)) = quantifier(comprehension) {
			let with_accu =
				SingleVarResolver::new(resolver, &comprehension.accu_var, Value::Bool(!deciding));
			// As in cel-go, an error only surfaces if no element decides the result.
			let mut pending = None;
			let mut decides = |item: Value<'vars>| {
				let with_iter = SingleVarResolver::new(&with_accu, &comprehension.iter_var, item);
				match Value::resolve_materialized(predicate, ctx, &with_iter) {
					Ok(Value::Bool(b)) => return b == deciding,
					Ok(_) => pending = Some(ExecutionError::NoSuchOverload),
					Err(err) => pending = Some(err),
				}
				false
			};
			let decided = match iter {
				Value::List(items) => items.as_ref().iter().any(|i| decides(i.clone())),
				Value::Map(map) => map.iter_keys().any(|k| decides(Value::from(k))),
				_ => return Err(crate::ExecutionError::NoSuchOverload),
			};
			return match pending {
				Some(err) if !decided => Err(err),
				_ => Ok(Value::Bool(decided == deciding)),
			};
		}
		match iter {
			Value::List(items) => {
				for item in items.as_ref() {
					let comp_resolver =
						SingleVarResolver::new(resolver, &comprehension.accu_var, accu.clone());
					if !Value::resolve(&comprehension.loop_cond, ctx, &comp_resolver)?.to_bool()? {
						break;
					}
					let with_iter =
						SingleVarResolver::new(&comp_resolver, &comprehension.iter_var, item.clone());
					accu = Value::resolve(&comprehension.loop_step, ctx, &with_iter)?;
				}
			},
			Value::Map(map) => {
				for key in map.iter_keys() {
					let comp_resolver =
						SingleVarResolver::new(resolver, &comprehension.accu_var, accu.clone());
					if !Value::resolve(&comprehension.loop_cond, ctx, &comp_resolver)?.to_bool()? {
						break;
					}
					let kv = Value::from(key);
					let with_iter = SingleVarResolver::new(&comp_resolver, &comprehension.iter_var, kv);
					accu = Value::resolve(&comprehension.loop_step, ctx, &with_iter)?;
				}
			},
			_ => return Err(crate::ExecutionError::NoSuchOverload),
		}
		let comp_resolver = SingleVarResolver::new(resolver, &comprehension.accu_var, accu);
		Value::resolve(&comprehension.result, ctx, &comp_resolver)
	}

	fn maybe_optional(is_optional: bool, result: Result<Value, ExecutionError>) -> ResolveResult {
		if is_optional {
			Ok(match result {
				Ok(val) => OpaqueValue::new(OptionalValue::of(val.as_static())).into(),
				Err(_) => OpaqueValue::new(OptionalValue::none()).into(),
			})
		} else {
			result
		}
	}

	fn member(self, name: &Arc<str>) -> ResolveResult<'a> {
		// This will always either be because we're trying to access
		// a property on self, or a method on self.
		let child = match self {
			Value::Map(m) => m.get(&KeyRef::String(StringValue::Borrowed(name))).cloned(),
			Value::Dynamic(d) => d.field(name),
			_ => None,
		};

		// If the property is both an attribute and a method, then we
		// give priority to the property. Maybe we can implement lookahead
		// to see if the next token is a function call?
		if let Some(child) = child {
			child.into()
		} else {
			ExecutionError::NoSuchKey(name.clone()).into()
		}
	}

	#[inline(always)]
	fn to_bool(&self) -> Result<bool, ExecutionError> {
		let v = self.always_materialize();
		match v.as_ref() {
			Value::Bool(v) => Ok(*v),
			_ => Err(ExecutionError::NoSuchOverload),
		}
	}
}

pub fn standard_type(name: &str) -> Option<Type<'static>> {
	match name {
		"bool" => Some(types::BOOL_TYPE),
		"bytes" => Some(types::BYTES_TYPE),
		"double" | "float" => Some(types::DOUBLE_TYPE),
		"duration" | "google.protobuf.Duration" => Some(types::DURATION_TYPE),
		"dyn" => Some(types::DYN_TYPE),
		"int" => Some(types::INT_TYPE),
		"list" => Some(types::LIST_TYPE),
		"map" => Some(types::MAP_TYPE),
		"null_type" => Some(types::NULL_TYPE),
		"string" => Some(types::STRING_TYPE),
		"timestamp" | "google.protobuf.Timestamp" => Some(types::TIMESTAMP_TYPE),
		"type" => Some(types::TYPE_TYPE),
		"uint" => Some(types::UINT_TYPE),
		_ => None,
	}
}

pub fn type_of_value(value: &Value<'_>) -> Type<'static> {
	match value.always_materialize().as_ref() {
		Value::List(_) => types::LIST_TYPE,
		Value::Map(_) => types::MAP_TYPE,
		Value::Int(_) => types::INT_TYPE,
		Value::UInt(_) => types::UINT_TYPE,
		Value::Float(_) => types::DOUBLE_TYPE,
		Value::String(_) => types::STRING_TYPE,
		Value::Bytes(_) => types::BYTES_TYPE,
		Value::Bool(_) => types::BOOL_TYPE,
		Value::Object(obj) => Type::new_opaque_type(obj.type_name()),
		Value::Dynamic(d) => type_of_value(&d.materialize()),
		Value::Duration(_) => types::DURATION_TYPE,
		Value::Timestamp(_) => types::TIMESTAMP_TYPE,
		Value::Null => types::NULL_TYPE,
		Value::Type(_) => types::TYPE_TYPE,
	}
}

impl<'a> ops::Add<Value<'a>> for Value<'a> {
	type Output = ResolveResult<'a>;

	#[inline(always)]
	fn add(self, rhs: Value<'a>) -> Self::Output {
		match (
			self.always_materialize_owned(),
			rhs.always_materialize_owned(),
		) {
			(Value::Int(l), Value::Int(r)) => l
				.checked_add(r)
				.ok_or_else(|| ExecutionError::Overflow("add", l.into(), r.into()))
				.map(Value::Int),

			(Value::UInt(l), Value::UInt(r)) => l
				.checked_add(r)
				.ok_or_else(|| ExecutionError::Overflow("add", l.into(), r.into()))
				.map(Value::UInt),

			(Value::Float(l), Value::Float(r)) => Value::Float(l + r).into(),

			(Value::List(l), Value::List(r)) => {
				let mut res = Vec::with_capacity(l.as_ref().len() + r.as_ref().len());
				res.extend_from_slice(l.as_ref());
				res.extend_from_slice(r.as_ref());
				Ok(Value::List(ListValue::PartiallyOwned(res.into())))
			},
			(Value::String(l), Value::String(r)) => {
				let mut res = String::with_capacity(l.as_ref().len() + r.as_ref().len());
				res.push_str(l.as_ref());
				res.push_str(r.as_ref());
				Ok(Value::String(res.into()))
			},
			(Value::Bytes(l), Value::Bytes(r)) => {
				let mut res = Vec::with_capacity(l.as_ref().len() + r.as_ref().len());
				res.extend_from_slice(l.as_ref());
				res.extend_from_slice(r.as_ref());
				Ok(Value::Bytes(BytesValue::Owned(res.into())))
			},

			(Value::Duration(l), Value::Duration(r)) => l
				.checked_add(&r)
				.ok_or_else(|| ExecutionError::Overflow("add", l.into(), r.into()))
				.map(Value::Duration),

			(Value::Timestamp(l), Value::Duration(r)) => checked_op(TsOp::Add, &l, &r),

			(Value::Duration(l), Value::Timestamp(r)) => checked_op(TsOp::Add, &r, &l),
			(left, right) => Err(ExecutionError::UnsupportedBinaryOperator(
				"add",
				left.as_static(),
				right.as_static(),
			)),
		}
	}
}

impl<'a> ops::Sub<Value<'a>> for Value<'a> {
	type Output = ResolveResult<'a>;

	#[inline(always)]
	fn sub(self, rhs: Value) -> Self::Output {
		match (
			self.always_materialize_owned(),
			rhs.always_materialize_owned(),
		) {
			(Value::Int(l), Value::Int(r)) => l
				.checked_sub(r)
				.ok_or_else(|| ExecutionError::Overflow("sub", l.into(), r.into()))
				.map(Value::Int),

			(Value::UInt(l), Value::UInt(r)) => l
				.checked_sub(r)
				.ok_or_else(|| ExecutionError::Overflow("sub", l.into(), r.into()))
				.map(Value::UInt),

			(Value::Float(l), Value::Float(r)) => Value::Float(l - r).into(),

			(Value::Duration(l), Value::Duration(r)) => l
				.checked_sub(&r)
				.ok_or_else(|| ExecutionError::Overflow("sub", l.into(), r.into()))
				.map(Value::Duration),

			(Value::Timestamp(l), Value::Duration(r)) => checked_op(TsOp::Sub, &l, &r),

			(Value::Timestamp(l), Value::Timestamp(r)) => {
				Value::Duration(l.signed_duration_since(r)).into()
			},
			(left, right) => Err(ExecutionError::UnsupportedBinaryOperator(
				"sub",
				left.as_static(),
				right.as_static(),
			)),
		}
	}
}

impl<'a> ops::Div<Value<'a>> for Value<'a> {
	type Output = ResolveResult<'a>;

	#[inline(always)]
	fn div(self, rhs: Value) -> Self::Output {
		match (
			self.always_materialize_owned(),
			rhs.always_materialize_owned(),
		) {
			(Value::Int(l), Value::Int(r)) => {
				if r == 0 {
					Err(ExecutionError::DivisionByZero(l.into()))
				} else {
					l.checked_div(r)
						.ok_or_else(|| ExecutionError::Overflow("div", l.into(), r.into()))
						.map(Value::Int)
				}
			},

			(Value::UInt(l), Value::UInt(r)) => l
				.checked_div(r)
				.ok_or_else(|| ExecutionError::DivisionByZero(l.into()))
				.map(Value::UInt),

			(Value::Float(l), Value::Float(r)) => Value::Float(l / r).into(),

			(left, right) => Err(ExecutionError::UnsupportedBinaryOperator(
				"div",
				left.as_static(),
				right.as_static(),
			)),
		}
	}
}

impl<'a> ops::Mul<Value<'a>> for Value<'a> {
	type Output = ResolveResult<'a>;

	#[inline(always)]
	fn mul(self, rhs: Value) -> Self::Output {
		match (
			self.always_materialize_owned(),
			rhs.always_materialize_owned(),
		) {
			(Value::Int(l), Value::Int(r)) => l
				.checked_mul(r)
				.ok_or_else(|| ExecutionError::Overflow("mul", l.into(), r.into()))
				.map(Value::Int),

			(Value::UInt(l), Value::UInt(r)) => l
				.checked_mul(r)
				.ok_or_else(|| ExecutionError::Overflow("mul", l.into(), r.into()))
				.map(Value::UInt),

			(Value::Float(l), Value::Float(r)) => Value::Float(l * r).into(),

			(left, right) => Err(ExecutionError::UnsupportedBinaryOperator(
				"mul",
				left.as_static(),
				right.as_static(),
			)),
		}
	}
}

impl<'a> ops::Rem<Value<'a>> for Value<'a> {
	type Output = ResolveResult<'a>;

	#[inline(always)]
	fn rem(self, rhs: Value) -> Self::Output {
		match (
			self.always_materialize_owned(),
			rhs.always_materialize_owned(),
		) {
			(Value::Int(l), Value::Int(r)) => {
				if r == 0 {
					Err(ExecutionError::RemainderByZero(l.into()))
				} else {
					l.checked_rem(r)
						.ok_or_else(|| ExecutionError::Overflow("rem", l.into(), r.into()))
						.map(Value::Int)
				}
			},

			(Value::UInt(l), Value::UInt(r)) => l
				.checked_rem(r)
				.ok_or_else(|| ExecutionError::RemainderByZero(l.into()))
				.map(Value::UInt),

			(left, right) => Err(ExecutionError::UnsupportedBinaryOperator(
				"rem",
				left.as_static(),
				right.as_static(),
			)),
		}
	}
}

fn try_bool(val: ResolveResult) -> Result<bool, ExecutionError> {
	match val {
		Ok(Value::Bool(b)) => Ok(b),
		Ok(_) => Err(ExecutionError::NoSuchOverload),
		Err(err) => Result::Err(err),
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;

	use crate::context::{MapResolver, SingleVarResolver};
	use crate::objects::{Key, ListValue, Value};
	use crate::parser::Expression;
	use crate::{Context, ExecutionError, Program};

	#[test]
	fn test_indexed_map_access() {
		let mut headers = HashMap::new();
		headers.insert("Content-Type", "application/json".to_string());
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("headers", headers);

		let program = Program::compile("headers[\"Content-Type\"]").unwrap();
		let ctx = Context::default();
		let value = program.execute_with(&ctx, &vars).unwrap();
		assert_eq!(value, "application/json".into());
	}

	#[test]
	fn test_numeric_map_access() {
		let mut numbers = HashMap::new();
		numbers.insert(Key::Uint(1), "one".to_string());
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("numbers", numbers);

		let ctx = Context::default();
		for expr in [
			"numbers[1]",
			"numbers[1.0]",
			"{1: 'one'}[1u]",
			"{1: 'one'}[1.0]",
		] {
			let program = Program::compile(expr).unwrap();
			let value = program.execute_with(&ctx, &vars).unwrap();
			assert_eq!(value, "one".into(), "{expr}");
		}
		for expr in [
			"1 in numbers",
			"1.0 in numbers",
			"1u in {1: 'one'}",
			"!(1.5 in {1: 'one'})",
			"{1: 'one'}.contains(1u)",
		] {
			let program = Program::compile(expr).unwrap();
			let value = program.execute_with(&ctx, &vars).unwrap();
			assert_eq!(value, true.into(), "{expr}");
		}
	}

	#[test]
	fn test_heterogeneous_compare() {
		let context = Context::default();

		let program = Program::compile("1 < uint(2)").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, true.into());

		let program = Program::compile("1 < 1.1").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, true.into());

		let program = Program::compile("uint(0) > -10").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(
			value,
			true.into(),
			"negative signed ints should be less than uints"
		);
	}

	#[test]
	fn test_float_compare() {
		let context = Context::default();

		let program = Program::compile("1.0 > 0.0").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, true.into());

		let program = Program::compile("double('NaN') == double('NaN')").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, false.into(), "NaN should not equal itself");

		for expr in [
			"1.0 > double('NaN')",
			"double('NaN') <= 1",
			"double('NaN') >= double('NaN')",
		] {
			let program = Program::compile(expr).unwrap();
			let value = program.execute(&context).unwrap();
			assert_eq!(value, false.into(), "{expr}");
		}
	}

	#[test]
	fn test_bytes_compare() {
		let program =
			Program::compile(r#"b"a" < b"b" && b"a" <= b"a" && b"b" > b"a" && b"b" >= b"b""#).unwrap();
		let context = Context::default();
		assert_eq!(program.execute(&context).unwrap(), true.into());
	}

	#[test]
	fn test_invalid_compare() {
		let context = Context::default();

		let program = Program::compile("{} == []").unwrap();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, false.into());
	}

	#[test]
	fn test_size_fn_var() {
		let program = Program::compile("size(requests) + size == 5").unwrap();
		let requests = vec![Value::Int(42), Value::Int(42)];
		let mut vars = MapResolver::new();
		vars.add_variable_from_value(
			"requests",
			Value::List(ListValue::PartiallyOwned(requests.into())),
		);
		vars.add_variable_from_value("size", Value::Int(3));
		let ctx = Context::default();
		assert_eq!(
			program.execute_with(&ctx, &vars).unwrap(),
			Value::Bool(true)
		);
	}

	fn test_execution_error(program: &str, expected: ExecutionError) {
		let program = Program::compile(program).unwrap();
		let ctx = Context::default();
		let result = program.execute(&ctx);
		assert_eq!(result.unwrap_err(), expected);
	}

	#[test]
	fn test_invalid_sub() {
		test_execution_error(
			"'foo' - 10",
			ExecutionError::UnsupportedBinaryOperator("sub", "foo".into(), Value::Int(10)),
		);
	}

	#[test]
	fn test_invalid_add() {
		test_execution_error(
			"'foo' + 10",
			ExecutionError::UnsupportedBinaryOperator("add", "foo".into(), Value::Int(10)),
		);
		test_execution_error(
			"'foo' + 'bar' + 'baz' + 10",
			ExecutionError::UnsupportedBinaryOperator("add", "foobarbaz".into(), Value::Int(10)),
		);
	}

	#[test]
	fn test_add_bytes() {
		let program = Program::compile(r#"b"a" + b"b""#).unwrap();
		let context = Context::default();
		let value = program.execute(&context).unwrap();
		assert_eq!(value, Value::from(b"ab".to_vec()));
	}

	#[test]
	fn test_invalid_div() {
		test_execution_error(
			"'foo' / 10",
			ExecutionError::UnsupportedBinaryOperator("div", "foo".into(), Value::Int(10)),
		);
	}

	#[test]
	fn test_invalid_rem() {
		test_execution_error(
			"'foo' % 10",
			ExecutionError::UnsupportedBinaryOperator("rem", "foo".into(), Value::Int(10)),
		);
	}

	#[test]
	fn out_of_bound_list_access() {
		let program = Program::compile("list[10]").unwrap();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("list", Value::List(ListValue::Owned(vec![].into())));
		let ctx = Context::default();
		let result = program.execute_with(&ctx, &vars);
		assert_eq!(
			result,
			Err(ExecutionError::IndexOutOfBounds(Value::Int(10)))
		);
	}

	#[test]
	fn out_of_bound_list_access_negative() {
		let program = Program::compile("list[-1]").unwrap();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("list", Value::List(ListValue::Owned(vec![].into())));
		let ctx = Context::default();
		let result = program.execute_with(&ctx, &vars);
		assert_eq!(
			result,
			Err(ExecutionError::IndexOutOfBounds(Value::Int(-1)))
		);
	}

	#[test]
	fn list_access_uint() {
		let program = Program::compile("list[1u]").unwrap();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value(
			"list",
			Value::List(ListValue::Owned(vec![1.into(), 2.into()].into())),
		);
		let ctx = Context::default();
		let result = program.execute_with(&ctx, &vars);
		assert_eq!(result, Ok(Value::Int(2.into())));

		let program = Program::compile("list[1.0]").unwrap();
		assert_eq!(program.execute_with(&ctx, &vars), Ok(Value::Int(2)));
		let program = Program::compile("list[0.5]").unwrap();
		assert_eq!(
			program.execute_with(&ctx, &vars),
			Err(ExecutionError::UnsupportedListIndex(Value::Float(0.5)))
		);
	}

	#[test]
	fn test_map_and_filter() {
		let big: Vec<Value> = (0..100_000).map(Value::Int).collect();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("big", Value::List(ListValue::PartiallyOwned(big.into())));
		let ctx = Context::default();
		for expr in [
			"[1, 2, 3].map(x, x * 2) == [2, 4, 6]",
			"[1, 2, 3].map(x, x > 1, x) == [2, 3]",
			"[1, 2, 3].filter(x, x != 2) == [1, 3]",
			"[1, 2].map(x, 0) == [0, 0]",
			"{'a': 1, 'b': 2}.map(k, k) == ['a', 'b']",
			"[[1], [2]].map(x, x.map(y, y + 1)) == [[2], [3]]",
			// Quadratic in the list's length if each step copies the list built so far.
			"big.map(x, x).size() == 100000 && big.filter(x, true).size() == 100000",
		] {
			let program = Program::compile(expr).unwrap();
			assert_eq!(program.execute_with(&ctx, &vars), Ok(true.into()), "{expr}");
		}
	}

	#[test]
	fn test_all_and_exists_absorb_element_errors() {
		let context = Context::default();
		let eval = |expr: &str| {
			Program::compile(expr)
				.unwrap()
				.execute(&context)
				.map(|v| v.as_static())
		};
		assert_eq!(eval("[1, 2, 3].all(e, 6 / (2 - e) == 6)"), Ok(false.into()));
		assert_eq!(eval("[2, 0].exists(e, 6 / (2 - e) == 3)"), Ok(true.into()));
		assert_eq!(
			eval("[1, 'admin'].exists(g, g.startsWith('adm'))"),
			Ok(true.into())
		);
		assert!(matches!(
			eval("[2, 1].all(e, 6 / (2 - e) == 6)"),
			Err(ExecutionError::DivisionByZero(_))
		));
	}

	#[test]
	fn test_short_circuit_and() {
		let data: HashMap<String, String> = HashMap::new();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("data", data);

		let program = Program::compile("has(data.x) && data.x.startsWith(\"foo\")").unwrap();
		let ctx = Context::default();
		let value = program.execute_with(&ctx, &vars);
		println!("{value:?}");
		assert!(
			value.is_ok(),
			"The AND expression should support short-circuit evaluation."
		);
	}

	#[test]
	fn test_or_ignores_err_when_short_circuiting() {
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("foo", 42);
		vars.add_variable_from_value("bar", 42);
		vars.add_variable_from_value("list", Value::List(ListValue::Owned(vec![].into())));
		let context = Context::default();
		let program = Program::compile("foo || bar > 0").unwrap();
		let value = program.execute_with(&context, &vars);
		assert_eq!(value, Ok(true.into()));

		let program = Program::compile("foo || bar < 0").unwrap();
		let value = program.execute_with(&context, &vars);
		assert!(value.is_err());
	}

	#[test]
	fn test_and_ignores_err_when_short_circuiting() {
		let context = Context::default();
		let mut vars = MapResolver::new();
		vars.add_variable_from_value("foo", 42);
		vars.add_variable_from_value("bar", 42);
		let program = Program::compile("foo && bar < 0").unwrap();
		let value = program.execute_with(&context, &vars);
		assert_eq!(value, Ok(false.into()));

		let program = Program::compile("foo && bar > 0").unwrap();
		let value = program.execute_with(&context, &vars);
		assert!(value.is_err());
	}
	#[test]
	fn invalid_int_math() {
		use ExecutionError::*;

		let cases = [
			("1 / 0", DivisionByZero(1.into())),
			("1 % 0", RemainderByZero(1.into())),
			(
				&format!("{} + 1", i64::MAX),
				Overflow("add", i64::MAX.into(), 1.into()),
			),
			(
				&format!("{} - 1", i64::MIN),
				Overflow("sub", i64::MIN.into(), 1.into()),
			),
			(
				&format!("{} * 2", i64::MAX),
				Overflow("mul", i64::MAX.into(), 2.into()),
			),
			(
				&format!("{} / -1", i64::MIN),
				Overflow("div", i64::MIN.into(), (-1).into()),
			),
			(
				&format!("{} % -1", i64::MIN),
				Overflow("rem", i64::MIN.into(), (-1).into()),
			),
			(
				&format!("-({})", i64::MIN),
				Overflow("negate", i64::MIN.into(), Value::Null),
			),
		];

		for (expr, err) in cases {
			test_execution_error(expr, err);
		}
	}

	#[test]
	fn invalid_uint_math() {
		use ExecutionError::*;

		let cases = [
			("1u / 0u", DivisionByZero(1u64.into())),
			("1u % 0u", RemainderByZero(1u64.into())),
			(
				&format!("{}u + 1u", u64::MAX),
				Overflow("add", u64::MAX.into(), 1u64.into()),
			),
			("0u - 1u", Overflow("sub", 0u64.into(), 1u64.into())),
			(
				&format!("{}u * 2u", u64::MAX),
				Overflow("mul", u64::MAX.into(), 2u64.into()),
			),
		];

		for (expr, err) in cases {
			test_execution_error(expr, err);
		}
	}

	#[test]
	fn test_function_identifier() {
		fn with<'a, 'rf, 'b>(ftx: &'b mut crate::FunctionContext<'a, 'rf>) -> crate::ResolveResult<'a> {
			let this = ftx.this.as_ref().unwrap();
			let ident = ftx.ident(0)?;
			let expr: &'a Expression = ftx.expr(1)?;
			let resolver = SingleVarResolver::new(ftx.variables, ident, this.clone());
			let v = Value::resolve(expr, ftx.ptx, &resolver)?;
			Ok(v)
		}
		let mut context = Context::default();
		context.add_function("with", with);

		let program = Program::compile("[1,2].with(a, a + a)").unwrap();
		let value = program.execute(&context);
		assert_eq!(
			value,
			Ok(Value::List(ListValue::Owned(
				vec![Value::Int(1), Value::Int(2), Value::Int(1), Value::Int(2)].into()
			)))
		);
	}

	#[test]
	fn test_index_missing_map_key() {
		let ctx = Context::default();
		let mut map = HashMap::new();
		let mut vars = MapResolver::new();
		map.insert("a".to_string(), Value::Int(1));
		vars.add_variable_from_value("mymap", map);

		let p = Program::compile(r#"mymap["missing"]"#).expect("Must compile");
		let result = p.execute_with(&ctx, &vars);

		assert!(result.is_err(), "Should error on missing map key");
	}

	mod dynamic {
		use std::sync::Arc;

		use crate::context::MapResolver;
		use crate::objects::StringValue;
		use crate::types::dynamic::{DynamicType, DynamicValue};
		use crate::{Context, ExecutionError, FunctionContext, Program, Value};

		#[derive(Debug)]
		struct MyDynamic {
			field: &'static str,
		}

		impl DynamicType for MyDynamic {
			fn materialize(&self) -> Value<'_> {
				let mut map = vector_map::VecMap::with_capacity(1);
				map.insert(
					crate::objects::KeyRef::from("field"),
					Value::from(self.field),
				);
				Value::Map(crate::objects::MapValue::Borrow(map))
			}

			fn field(&self, field: &str) -> Option<Value<'_>> {
				match field {
					"field" => Some(Value::from(self.field)),
					_ => None,
				}
			}

			fn call_function<'a, 'rf>(
				&self,
				name: &str,
				ftx: &mut FunctionContext<'a, 'rf>,
			) -> Option<crate::ResolveResult<'a>>
			where
				Self: 'a,
			{
				match name {
					"next" => Some(if ftx.args.is_empty() {
						Ok(Value::Dynamic(DynamicValue::new_owned(MyDynamic {
							field: "next",
						})))
					} else {
						Err(ExecutionError::invalid_argument_count(0, ftx.args.len()))
					}),
					_ => None,
				}
			}
		}

		/// Reports whether `materialize()` was called, so a test can assert that
		/// an operation stayed on the lazy `field()` path.
		#[derive(Debug, Default)]
		struct CountingDynamic {
			materialized: std::sync::atomic::AtomicUsize,
		}

		impl DynamicType for CountingDynamic {
			fn materialize(&self) -> Value<'_> {
				self
					.materialized
					.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
				let mut map = vector_map::VecMap::with_capacity(1);
				map.insert(crate::objects::KeyRef::from("field"), Value::from("value"));
				Value::Map(crate::objects::MapValue::Borrow(map))
			}

			fn field(&self, field: &str) -> Option<Value<'_>> {
				match field {
					"field" => Some(Value::from("value")),
					_ => None,
				}
			}
		}

		#[test]
		fn test_has_over_dynamic_does_not_materialize() {
			let value = CountingDynamic::default();

			let mut vars = MapResolver::new();
			vars.add_variable_from_value("mine", Value::Dynamic(DynamicValue::new(&value)));
			let ctx = Context::default();
			for (src, want) in [("has(mine.field)", true), ("has(mine.missing)", false)] {
				let prog = Program::compile(src).unwrap();
				assert_eq!(
					Ok(Value::Bool(want)),
					prog.execute_with(&ctx, &vars),
					"{src}"
				);
			}
			assert_eq!(
				0,
				value
					.materialized
					.load(std::sync::atomic::Ordering::Relaxed),
				"has() should answer from field(), not by materializing the value"
			);
		}

		#[test]
		fn test_dynamic_fn() {
			let value = MyDynamic { field: "value" };

			let mut vars = MapResolver::new();
			vars.add_variable_from_value("mine", Value::Dynamic(DynamicValue::new(&value)));
			let ctx = Context::default();
			let prog = Program::compile("mine.next().field").unwrap();
			assert_eq!(
				Ok(Value::String(StringValue::Owned(Arc::from("next")))),
				prog.execute_with(&ctx, &vars)
			);
		}
	}

	mod opaque {
		use std::collections::HashMap;
		use std::fmt::Debug;
		use std::sync::Arc;

		use serde::Serialize;

		use crate::context::MapResolver;
		use crate::objects::{ListValue, MapValue, Opaque, OpaqueValue, OptionalValue, StringValue};
		use crate::parser::Parser;
		use crate::{Context, ExecutionError, FunctionContext, Program, Value};

		#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
		struct MyStruct {
			field: String,
		}

		impl Opaque for MyStruct {
			fn type_name(&self) -> &'static str {
				"my_struct"
			}
		}

		// #[derive(Debug, Eq, PartialEq, Serialize)]
		// struct Reference<'a> {
		//     field: &'a str,
		// }
		//
		// impl<'a> Opaque for Reference<'a> {
		//     fn runtime_type_name(&self) -> &str {
		//         "reference"
		//     }
		//
		//
		//     fn json(&self) -> Option<serde_json::Value> {
		//         Some(serde_json::to_value(self).unwrap())
		//     }
		// }

		#[test]
		fn test_opaque_fn() {
			pub fn my_fn<'a>(ftx: &mut FunctionContext<'a, '_>) -> Result<Value<'a>, ExecutionError> {
				if let Some(Value::Object(obj)) = &ftx.this {
					if obj.type_name() == "my_struct" {
						Ok(obj.downcast_ref::<MyStruct>().unwrap().field.clone().into())
					} else {
						Err(ExecutionError::UnexpectedType {
							got: obj.type_name(),
							want: "my_struct",
						})
					}
				} else {
					Err(ExecutionError::UnexpectedType {
						got: if let Some(t) = &ftx.this {
							t.type_of().as_str()
						} else {
							"None"
						},
						want: "Value::Object",
					})
				}
			}

			let value = MyStruct {
				field: String::from("value"),
			};

			let mut vars = MapResolver::new();
			vars.add_variable_from_value("mine", Value::Object(OpaqueValue::new(value)));
			let mut ctx = Context::default();
			ctx.add_function("myFn", my_fn);
			let prog = Program::compile("mine.myFn()").unwrap();
			assert_eq!(
				Ok(Value::String(StringValue::Owned(Arc::from("value")))),
				prog.execute_with(&ctx, &vars)
			);
		}

		#[test]
		fn opaque_eq() {
			let value_1 = MyStruct {
				field: String::from("1"),
			};
			let value_2 = MyStruct {
				field: String::from("2"),
			};

			let mut vars = MapResolver::new();
			vars.add_variable_from_value("v1", Value::Object(OpaqueValue::new(value_1.clone())));
			vars.add_variable_from_value("v1b", Value::Object(OpaqueValue::new(value_1)));
			vars.add_variable_from_value("v2", Value::Object(OpaqueValue::new(value_2)));
			let ctx = Context::default();
			assert_eq!(
				Program::compile("v2 == v1")
					.unwrap()
					.execute_with(&ctx, &vars),
				Ok(false.into())
			);
			assert_eq!(
				Program::compile("v1 == v1b")
					.unwrap()
					.execute_with(&ctx, &vars),
				Ok(true.into())
			);
			assert_eq!(
				Program::compile("v2 == v2")
					.unwrap()
					.execute_with(&ctx, &vars),
				Ok(true.into())
			);
		}

		#[test]
		fn test_value_holder_dbg() {
			let opaque = MyStruct {
				field: "not so opaque".to_string(),
			};
			let opaque = Value::Object(OpaqueValue::new(opaque));
			assert_eq!(
				"Object<my_struct>(MyStruct { field: \"not so opaque\" })",
				format!("{:?}", opaque)
			);
		}

		#[test]

		fn test_json() {
			let value = MyStruct {
				field: String::from("value"),
			};
			let cel_value = Value::Object(OpaqueValue::new(value));
			let mut map = serde_json::Map::new();
			map.insert(
				"field".to_string(),
				serde_json::Value::String("value".to_string()),
			);
			assert_eq!(
				cel_value.json().expect("Must convert"),
				serde_json::Value::Object(map)
			);
		}

		#[test]
		fn test_optional() {
			let ctx = Context::default();
			let empty_vars = MapResolver::new();
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none()")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::none())))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(1)")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::Int(1)
				))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.ofNonZeroValue(0)")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::none())))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.ofNonZeroValue(1)")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::Int(1)
				))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(1).value()")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(1)));
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().value()")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Err(ExecutionError::FunctionError {
					function: "value".to_string(),
					message: "optional.none() dereference".to_string()
				})
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(1).hasValue()")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Bool(true))
			);
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().hasValue()")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Bool(false))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(1).or(optional.of(2))")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::Int(1)
				))))
			);
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().or(optional.of(2))")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::Int(2)
				))))
			);
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().or(optional.none())")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::none())))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(1).orValue(5)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(1)));
			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().orValue(5)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(5)));

			let mut msg_vars = MapResolver::new();
			msg_vars.add_variable_from_value("msg", HashMap::from([("field", "value")]));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("msg.?field")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &msg_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::String(StringValue::Owned(Arc::from("value")))
				))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(msg).?field")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &msg_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::of(
					Value::String(StringValue::Owned(Arc::from("value")))
				))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().?field")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &msg_vars),
				Ok(Value::Object(OpaqueValue::new(OptionalValue::none())))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of(msg).?field.orValue('default')")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &msg_vars),
				Ok(Value::String(StringValue::Owned(Arc::from("value"))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none().?field.orValue('default')")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &msg_vars),
				Ok(Value::String(StringValue::Owned(Arc::from("default"))))
			);

			let mut map_vars = MapResolver::new();
			let mut map = HashMap::new();
			map.insert("a".to_string(), Value::Int(1));
			map_vars.add_variable_from_value("mymap", map);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"mymap[?"missing"].orValue(99)"#)
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &map_vars), Ok(Value::Int(99)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"mymap[?"missing"].hasValue()"#)
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::Bool(false))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"mymap[?"a"].orValue(99)"#)
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &map_vars), Ok(Value::Int(1)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"mymap[?"a"].hasValue()"#)
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::Bool(true))
			);

			let mut list_vars = MapResolver::new();
			list_vars
				.add_variable_from_value("mylist", vec![Value::Int(1), Value::Int(2), Value::Int(3)]);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("mylist[?10].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &list_vars), Ok(Value::Int(99)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("mylist[?1].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &list_vars), Ok(Value::Int(2)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of([1, 2, 3])[1].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(2)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of([1, 2, 3])[4].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(99)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.none()[1].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(99)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("optional.of([1, 2, 3])[?1].orValue(99)")
				.expect("Must parse");
			assert_eq!(Value::resolve(&expr, &ctx, &empty_vars), Ok(Value::Int(2)));

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("[1, 2, ?optional.of(3), 4]")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::List(ListValue::Owned(
					vec![Value::Int(1), Value::Int(2), Value::Int(3), Value::Int(4)].into(),
				)))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("[1, 2, ?optional.none(), 4]")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::List(ListValue::Owned(
					vec![Value::Int(1), Value::Int(2), Value::Int(4)].into(),
				)))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("[?optional.of(1), ?optional.none(), ?optional.of(3)]")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::List(ListValue::Owned(
					vec![Value::Int(1), Value::Int(3)].into(),
				)))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"[1, ?mymap[?"missing"], 3]"#)
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::List(ListValue::Owned(
					vec![Value::Int(1), Value::Int(3)].into(),
				)))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"[1, ?mymap[?"a"], 3]"#)
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::List(ListValue::Owned(
					vec![Value::Int(1), Value::Int(1), Value::Int(3)].into(),
				)))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse("[?optional.none(), ?optional.none()]")
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::List(ListValue::Owned(vec![].into())))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{"a": 1, "b": 2, ?"c": optional.of(3)}"#)
				.expect("Must parse");
			let mut expected_map = crate::types::map::IndexMap::default();
			expected_map.insert("a".into(), Value::Int(1));
			expected_map.insert("b".into(), Value::Int(2));
			expected_map.insert("c".into(), Value::Int(3));
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(expected_map))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{"a": 1, "b": 2, ?"c": optional.none()}"#)
				.expect("Must parse");
			let mut expected_map = crate::types::map::IndexMap::default();
			expected_map.insert("a".into(), Value::Int(1));
			expected_map.insert("b".into(), Value::Int(2));
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(expected_map))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{"a": 1, ?"b": optional.none(), ?"c": optional.of(3)}"#)
				.expect("Must parse");
			let mut expected_map = crate::types::map::IndexMap::default();
			expected_map.insert("a".into(), Value::Int(1));
			expected_map.insert("c".into(), Value::Int(3));
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(expected_map))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{"a": 1, ?"b": mymap[?"missing"]}"#)
				.expect("Must parse");
			let mut expected_map = crate::types::map::IndexMap::default();
			expected_map.insert("a".into(), Value::Int(1));
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(expected_map))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{"x": 10, ?"y": mymap[?"a"]}"#)
				.expect("Must parse");
			let mut expected_map = crate::types::map::IndexMap::default();
			expected_map.insert("x".into(), Value::Int(10));
			expected_map.insert("y".into(), Value::Int(1));
			assert_eq!(
				Value::resolve(&expr, &ctx, &map_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(expected_map))))
			);

			let expr = Parser::default()
				.enable_optional_syntax(true)
				.parse(r#"{?"a": optional.none(), ?"b": optional.none()}"#)
				.expect("Must parse");
			assert_eq!(
				Value::resolve(&expr, &ctx, &empty_vars),
				Ok(Value::Map(MapValue::Owned(Arc::from(
					crate::types::map::IndexMap::default()
				)))),
			);
		}
	}
}
