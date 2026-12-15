use std::mem::DropGuard;

/// The fields and parts one translation left out, kept only while `recording`.
#[derive(Debug)]
pub struct Drops {
	recording: bool,
	pub(super) list: Vec<Dropped>,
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
	pub(super) path: String,
	pub(super) reason: DropReason,
}

/// Why a field or part did not reach the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
	/// The source adapter does not model this field or part.
	Unread,
	/// The model holds it, but the destination cannot express it.
	Unsupported,
}
