use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

#[derive(Clone, Debug, Ord, PartialOrd)]
pub enum StringValue<'a> {
	Borrowed(&'a str),
	/// Borrows the pointer rather than the string, so that making it owned does not copy the string.
	Shared(&'a Arc<str>),
	Owned(Arc<str>),
}

impl<'a> StringValue<'a> {
	pub fn as_owned(&self) -> Arc<str> {
		match self {
			StringValue::Borrowed(v) => Arc::from(*v),
			StringValue::Shared(o) => Arc::clone(o),
			StringValue::Owned(o) => Arc::clone(o),
		}
	}

	/// Returns the part of this string that `f` selects, copying it only if this string is not
	/// borrowed.
	pub fn part(&self, f: impl for<'s> FnOnce(&'s str) -> &'s str) -> StringValue<'a> {
		match self {
			StringValue::Borrowed(v) => StringValue::Borrowed(f(v)),
			StringValue::Shared(v) => StringValue::Borrowed(f(v)),
			StringValue::Owned(o) => {
				let part = f(o);
				if part.len() == o.len() {
					StringValue::Owned(Arc::clone(o))
				} else {
					StringValue::Owned(Arc::from(part))
				}
			},
		}
	}
}

impl<'a> Deref for StringValue<'a> {
	type Target = str;
	fn deref(&self) -> &str {
		self.as_ref()
	}
}
impl AsRef<str> for StringValue<'_> {
	fn as_ref(&self) -> &str {
		match self {
			StringValue::Borrowed(s) => s,
			StringValue::Shared(s) => s,
			StringValue::Owned(s) => s.as_ref(),
		}
	}
}

impl Eq for StringValue<'_> {}
impl PartialEq for StringValue<'_> {
	fn eq(&self, other: &Self) -> bool {
		self.as_ref() == other.as_ref()
	}
}
impl Hash for StringValue<'_> {
	fn hash<H: Hasher>(&self, state: &mut H) {
		// Hash only the string content, ignoring Borrowed vs Owned
		self.as_ref().hash(state);
	}
}

impl From<String> for StringValue<'static> {
	fn from(v: String) -> Self {
		StringValue::Owned(v.into())
	}
}

impl<'a> From<&'a str> for StringValue<'a> {
	fn from(v: &'a str) -> Self {
		StringValue::Borrowed(v)
	}
}

impl From<Arc<str>> for StringValue<'static> {
	fn from(v: Arc<str>) -> Self {
		StringValue::Owned(v)
	}
}
