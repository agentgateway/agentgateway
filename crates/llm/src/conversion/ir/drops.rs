use std::mem::DropGuard;

/// Counts dropped fields by path and reason. The first `MAX_KEPT` pairs have individual
/// counts. Each occurrence of any other pair increments `omitted`.
#[derive(Debug, Default)]
pub struct Drops {
	recording: bool,
	pub(super) list: Vec<Dropped>,
	omitted: usize,
}

const MAX_KEPT: usize = 32;
const MAX_PATH_BYTES: usize = 128;

impl Drops {
	/// When not `recording`, marks are ignored and their paths are never built.
	pub const fn new(recording: bool) -> Self {
		Self {
			recording,
			list: Vec::new(),
			omitted: 0,
		}
	}

	/// Records only when debug logging is on, or when a test captures the drops.
	pub fn when_logged() -> Self {
		let recording = tracing::enabled!(tracing::Level::DEBUG);
		#[cfg(test)]
		let recording = recording || CAPTURED.try_with(|_| ()).is_ok();
		Self::new(recording)
	}

	/// Logs the drops under `message` when the guard goes out of scope, including when the
	/// translation fails.
	pub fn logged(message: &'static str) -> DropGuard<Self, impl FnOnce(Self)> {
		DropGuard::new(Self::when_logged(), move |mut drops| drops.log(message))
	}

	/// Logs the drops recorded so far under `message`, and forgets them.
	pub fn log(&mut self, message: &'static str) {
		let (list, omitted) = (
			std::mem::take(&mut self.list),
			std::mem::take(&mut self.omitted),
		);
		if list.is_empty() {
			return;
		}
		match omitted {
			0 => tracing::debug!(dropped = ?list, "{message}"),
			omitted => tracing::debug!(dropped = ?list, omitted, "{message}"),
		}

		#[cfg(test)]
		let _ = CAPTURED.try_with(|captured| captured.borrow_mut().add(list, omitted));
	}

	pub fn unsupported(&mut self, path: impl DropPath) {
		self.record(DropReason::Unsupported, path);
	}

	pub fn unread(&mut self, path: impl DropPath) {
		self.record(DropReason::Unread, path);
	}

	pub fn record(&mut self, reason: DropReason, path: impl DropPath) {
		if !self.recording {
			return;
		}
		let mut path = path.build();
		// Paths with the same truncated prefix share a count for each reason.
		if path.len() > MAX_PATH_BYTES {
			path = path[..path.floor_char_boundary(MAX_PATH_BYTES)].to_string();
		}
		if let Some(dropped) = self
			.list
			.iter_mut()
			.find(|dropped| dropped.reason == reason && dropped.path == path)
		{
			dropped.count += 1;
		} else if self.list.len() < MAX_KEPT {
			self.list.push(Dropped {
				path,
				reason,
				count: 1,
			});
		} else {
			self.omitted += 1;
		}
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

/// Records the field path and count without storing the field value.
#[derive(Clone, PartialEq, Eq)]
pub struct Dropped {
	pub(super) path: String,
	pub(super) reason: DropReason,
	pub(super) count: usize,
}

impl std::fmt::Debug for Dropped {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let mut dropped = f.debug_struct("Dropped");
		dropped
			.field("path", &self.path)
			.field("reason", &self.reason);
		if self.count > 1 {
			dropped.field("count", &self.count);
		}
		dropped.finish()
	}
}

/// Why a field or part did not reach the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
	/// The source adapter does not model this field or part.
	Unread,
	/// The model holds it, but the destination cannot express it.
	Unsupported,
}

#[cfg(test)]
tokio::task_local! {
	static CAPTURED: std::cell::RefCell<CapturedDrops>;
}

#[cfg(test)]
pub fn capture_drops<T>(f: impl FnOnce() -> T) -> (T, CapturedDrops) {
	CAPTURED.sync_scope(std::cell::RefCell::default(), || {
		let result = f();
		(result, CAPTURED.with(std::cell::RefCell::take))
	})
}

#[cfg(test)]
#[derive(Debug, Default, serde::Serialize)]
pub struct CapturedDrops {
	#[serde(skip_serializing_if = "Vec::is_empty")]
	unsupported: Vec<String>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	unread: Vec<String>,
	/// How often each path was marked, for those marked more than once.
	#[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
	repeated: std::collections::BTreeMap<String, usize>,
	#[serde(skip_serializing_if = "is_zero")]
	omitted: usize,
}

#[cfg(test)]
impl CapturedDrops {
	pub fn is_empty(&self) -> bool {
		self.unsupported.is_empty() && self.unread.is_empty()
	}

	fn add(&mut self, list: Vec<Dropped>, omitted: usize) {
		for Dropped {
			path,
			reason,
			count,
		} in list
		{
			if count > 1 {
				self.repeated.insert(path.clone(), count);
			}
			match reason {
				DropReason::Unsupported => self.unsupported.push(path),
				DropReason::Unread => self.unread.push(path),
			}
		}
		self.omitted += omitted;
	}
}

#[cfg(test)]
#[expect(
	clippy::trivially_copy_pass_by_ref,
	reason = "serde passes the field by reference"
)]
const fn is_zero(count: &usize) -> bool {
	*count == 0
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn marks_of_one_path_are_kept_once_and_counted() {
		let mut drops = Drops::new(true);
		for _ in 0..3 {
			drops.unread("event");
		}
		drops.unsupported("event");
		assert_eq!(
			drops.list,
			[
				Dropped {
					path: "event".to_string(),
					reason: DropReason::Unread,
					count: 3,
				},
				Dropped {
					path: "event".to_string(),
					reason: DropReason::Unsupported,
					count: 1,
				},
			]
		);
		assert_eq!(
			format!("{:?}", drops.list),
			r#"[Dropped { path: "event", reason: Unread, count: 3 }, Dropped { path: "event", reason: Unsupported }]"#
		);
	}

	#[test]
	fn paths_past_the_limit_are_counted_and_not_kept() {
		let mut drops = Drops::new(true);
		for index in 0..MAX_KEPT + 3 {
			drops.unread(|| format!("content[{index}]"));
		}
		drops.unread("content[0]");
		assert_eq!(drops.list.len(), MAX_KEPT);
		assert_eq!(drops.list[0].count, 2);
		assert_eq!(drops.omitted, 3);

		let ((), captured) = capture_drops(|| drops.log("test"));
		assert_eq!(captured.unread.len(), MAX_KEPT);
		assert_eq!(captured.omitted, 3);
		assert_eq!(drops.list, [], "logging forgets what it logged");
	}

	#[test]
	fn a_long_path_is_cut_on_a_character_boundary() {
		// The limit falls inside the last `é` that would fit.
		let cut = format!("x{}", "é".repeat(MAX_PATH_BYTES / 2 - 1));
		let mut drops = Drops::new(true);
		drops.unread(|| format!("x{}", "é".repeat(MAX_PATH_BYTES)));
		assert_eq!(drops.list[0].path, cut);
		assert_eq!(
			drops.list[0].path.capacity(),
			cut.len(),
			"a cut path keeps none of the longer path's memory"
		);
		drops.unread(|| format!("{cut}é"));
		assert_eq!(
			drops.list[0].count, 2,
			"a cut path counts as the path it was cut to"
		);
	}

	#[test]
	fn a_collector_that_is_not_recording_builds_no_path() {
		let mut drops = Drops::new(false);
		drops.unread(|| -> String { panic!("the path was built") });
		assert_eq!(drops.list, []);
	}
}
