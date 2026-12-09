use std::fmt::Display;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf, absolute};
use std::time::Duration;

use anyhow::{anyhow, bail};
use notify::{EventKind, EventKindMask, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::RecommendedCache;
use tokio::sync::mpsc;
use tracing::warn;

pub trait ErrorContext<T> {
	fn ctx(self, msg: impl Display) -> anyhow::Result<T>;
}

impl<T, E: Display> ErrorContext<T> for Result<T, E> {
	fn ctx(self, msg: impl Display) -> anyhow::Result<T> {
		self.map_err(|err| anyhow!("{msg}: {err}"))
	}
}

impl<T> ErrorContext<T> for Option<T> {
	fn ctx(self, msg: impl Display) -> anyhow::Result<T> {
		self.ok_or_else(|| anyhow!("{msg}"))
	}
}

pub struct WatchedFiles {
	paths: Vec<PathBuf>,
	options: WatchFilesOptions,
	changes: mpsc::Receiver<FileWatchChange>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WatchFilesOptions {
	reload_on_disappearance: bool,
	close_on_removal: bool,
}

impl WatchFilesOptions {
	pub fn reload_on_disappearance(mut self, reload: bool) -> Self {
		self.reload_on_disappearance = reload;
		self
	}

	pub fn close_on_removal(mut self, close: bool) -> Self {
		self.close_on_removal = close;
		self
	}
}

struct FileWatchChange {
	invalidated: bool,
}

impl WatchedFiles {
	pub fn paths(&self) -> &[PathBuf] {
		&self.paths
	}
	pub async fn changed(&mut self) -> bool {
		self.changes.recv().await.is_some()
	}

	/// Waits for the next reload-worthy change and reports whether the underlying
	/// watch was invalidated by file removal/replacement.
	pub async fn changed_invalidated(&mut self) -> Option<bool> {
		self.changes.recv().await.map(|change| change.invalidated)
	}

	/// Waits for the next reload-worthy change, re-registering the watch *before*
	/// returning when it was invalidated by a file removal/replacement.
	///
	/// Callers that reload on each change should prefer this over
	/// [`WatchedFiles::changed_invalidated`]: an invalidated watch is closed by the
	/// watch task, so re-registering only after the reload leaves the file unwatched
	/// for the whole reload. A writer replacing the file atomically during that window
	/// produces no event at all, and its version is never loaded. Re-registering first
	/// means the fresh watch is already in place when the caller starts reading, so any
	/// later replacement queues another change.
	///
	/// Returns `false` once no further changes will arrive, at which point the caller
	/// should stop watching. When re-registering fails, the current change is still
	/// reported and the next call returns `false`, so the caller gets to act on it.
	pub async fn changed_rearmed(&mut self) -> bool {
		let Some(change) = self.changes.recv().await else {
			return false;
		};
		if change.invalidated {
			match watch_files_with_options(self.paths.clone(), self.options) {
				Ok(rearmed) => *self = rearmed,
				Err(e) => warn!(
					"failed to re-watch files [{}]: {e}",
					self
						.paths
						.iter()
						.map(|p| p.display().to_string())
						.collect::<Vec<_>>()
						.join(", ")
				),
			}
		}
		true
	}
}

pub fn watch_files(paths: Vec<PathBuf>) -> anyhow::Result<WatchedFiles> {
	watch_files_with_options(paths, WatchFilesOptions::default())
}

pub fn watch_files_with_options(
	paths: Vec<PathBuf>,
	options: WatchFilesOptions,
) -> anyhow::Result<WatchedFiles> {
	let (raw_tx, mut raw_rx) = mpsc::channel(1);

	let notify_config =
		notify::Config::default().with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE);
	let debounce_config = notify_debouncer_full::Config::default()
		.with_timeout(Duration::from_millis(250))
		.with_notify_config(notify_config);
	let mut watcher = notify_debouncer_full::new_debouncer_opt::<_, RecommendedWatcher, _>(
		debounce_config,
		move |res| {
			futures::executor::block_on(async {
				let _ = raw_tx.send(res).await;
			})
		},
		RecommendedCache::new(),
	)
	.map_err(|e| anyhow!("failed to create file watcher: {e}"))?;

	let paths = paths
		.iter()
		.map(|path| normalize_watch_path(path))
		.collect::<std::io::Result<Vec<_>>>()?;
	if paths.is_empty() {
		bail!("no files supplied to watch");
	}

	let mut watched_targets: Vec<PathBuf> = Vec::new();
	let mut watch_errors = Vec::new();
	let mut unwatched_paths = Vec::new();
	for p in &paths {
		let mut path_watched = false;
		for target in watch_targets_for_path(p)? {
			if watched_targets.iter().any(|p| p == &target) {
				path_watched = true;
				continue;
			}
			match watcher.watch(&target, RecursiveMode::NonRecursive) {
				Ok(()) => {
					watched_targets.push(target.clone());
					path_watched = true;
				},
				Err(e) => {
					let reason = notify_error_reason(&e);
					watch_errors.push(format!("{}: {}", target.display(), reason));
					warn!("failed to watch path {}: {}", target.display(), reason);
				},
			}
		}
		if !path_watched {
			unwatched_paths.push(p.display().to_string());
		}
	}
	if !unwatched_paths.is_empty() {
		return Err(anyhow::anyhow!(
			"failed to watch configured file paths: {}; watch errors: {}",
			unwatched_paths.join(", "),
			watch_errors.join(", ")
		));
	}

	let (change_tx, change_rx) = mpsc::channel(1);
	let watched_paths = paths.clone();
	let mut targets = resolve_targets(&paths);
	tokio::task::spawn(async move {
		// Also stop when the `WatchedFiles` is dropped, rather than waiting for the next event.
		while let Some(events) = tokio::select! {
			events = raw_rx.recv() => events,
			_ = change_tx.closed() => None,
		} {
			match events {
				Ok(events) => {
					let current = resolve_targets(&paths);
					let invalidated = options.close_on_removal
						&& batch_invalidates_watch(events.iter().map(|e| &**e), &paths, &targets);
					let triggered = batch_triggers_reload(
						events.iter().map(|e| &**e),
						&paths,
						&targets,
						&current,
						options,
					);
					targets = current;
					if (triggered || invalidated)
						&& change_tx
							.send(FileWatchChange { invalidated })
							.await
							.is_err()
					{
						break;
					}
					if invalidated {
						break;
					}
				},
				Err(errors) => warn!("file watch error: {errors:?}"),
			}
		}
		drop(watcher);
	});

	Ok(WatchedFiles {
		paths: watched_paths,
		options,
		changes: change_rx,
	})
}

fn watch_targets_for_path(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
	let mut targets = vec![path.to_path_buf()];
	if should_watch_parent(path)? {
		let parent = path.parent().ok_or_else(|| {
			anyhow!(
				"failed to get the parent of watched file {}",
				path.display()
			)
		})?;
		targets.push(parent.to_path_buf());
	}
	Ok(targets)
}

fn should_watch_parent(path: &Path) -> anyhow::Result<bool> {
	let meta = match fs_err::symlink_metadata(path) {
		Ok(meta) => meta,
		Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
		Err(e) => return Err(e.into()),
	};
	Ok(meta.file_type().is_symlink() && is_kubernetes_projected_volume_symlink(path))
}

fn is_kubernetes_projected_volume_symlink(path: &Path) -> bool {
	let Some(parent) = path.parent() else {
		return false;
	};
	let Ok(link) = fs_err::read_link(path) else {
		return false;
	};
	if has_kubernetes_projection_component(&link) {
		return true;
	}
	let target = if link.is_absolute() {
		link
	} else {
		parent.join(link)
	};
	let Ok(target) = fs_err::canonicalize(target) else {
		return false;
	};
	target
		.strip_prefix(parent)
		.is_ok_and(has_kubernetes_projection_component)
}

fn has_kubernetes_projection_component(path: &Path) -> bool {
	path.components().any(|component| {
		let Component::Normal(component) = component else {
			return false;
		};
		component
			.to_str()
			.is_some_and(|name| name == "..data" || name.starts_with("..20"))
	})
}

fn normalize_watch_path(path: &Path) -> std::io::Result<PathBuf> {
	match fs_err::symlink_metadata(path) {
		Ok(meta) if meta.file_type().is_symlink() => absolute(path),
		Ok(_) => fs_err::canonicalize(path),
		Err(e) if e.kind() == ErrorKind::NotFound => {
			let absolute_path = absolute(path)?;
			let Some(parent) = absolute_path.parent() else {
				return Ok(absolute_path);
			};
			let Some(file_name) = absolute_path.file_name() else {
				return Ok(absolute_path);
			};
			match fs_err::canonicalize(parent) {
				Ok(parent) => Ok(parent.join(file_name)),
				Err(_) => Ok(absolute_path),
			}
		},
		Err(e) => Err(e),
	}
}

fn notify_error_reason(e: &notify::Error) -> String {
	match &e.kind {
		notify::ErrorKind::Generic(err) => err.clone(),
		notify::ErrorKind::Io(err) => err.to_string(),
		notify::ErrorKind::PathNotFound => "No path was found.".to_string(),
		notify::ErrorKind::WatchNotFound => "No watch was found.".to_string(),
		notify::ErrorKind::InvalidConfig(config) => format!("Invalid configuration: {config:?}"),
		notify::ErrorKind::MaxFilesWatch => "OS file watch limit reached.".to_string(),
		notify::ErrorKind::WatchStartFailed => "Failed to start watching.".to_string(),
		kind => format!("{kind:?}"),
	}
}

fn resolve_targets(paths: &[PathBuf]) -> Vec<Option<PathBuf>> {
	paths
		.iter()
		.map(|p| match fs_err::symlink_metadata(p) {
			Ok(meta) if meta.file_type().is_symlink() => fs_err::canonicalize(p).ok(),
			Ok(_) => Some(p.clone()),
			Err(_) => None,
		})
		.collect()
}

fn batch_triggers_reload<'a>(
	events: impl IntoIterator<Item = &'a notify::Event>,
	abspaths: &[PathBuf],
	previous_targets: &[Option<PathBuf>],
	current_targets: &[Option<PathBuf>],
	options: WatchFilesOptions,
) -> bool {
	// A target appearing or changing means a valid new version is available.
	// Disappearance is opt-in because some callers should keep last-good state.
	let target_rotated =
		previous_targets
			.iter()
			.zip(current_targets.iter())
			.any(|(previous, current)| match (previous, current) {
				(None, Some(_)) => true,
				(Some(previous), Some(current)) => previous != current,
				(Some(_), None) => options.reload_on_disappearance,
				_ => false,
			});
	target_rotated
		|| events
			.into_iter()
			.any(|event| should_reload(event, abspaths, previous_targets, current_targets))
}

fn batch_invalidates_watch<'a>(
	events: impl IntoIterator<Item = &'a notify::Event>,
	abspaths: &[PathBuf],
	previous_targets: &[Option<PathBuf>],
) -> bool {
	// File removal or rename can invalidate an OS file watch even if the replacement
	// exists by debounce time. Callers can use this to close and re-register the watch.
	events.into_iter().any(|event| {
		matches!(
			event.kind,
			EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
		) && event.paths.iter().any(|path| {
			abspaths
				.iter()
				.zip(previous_targets.iter())
				.any(|(abspath, previous)| abspath == path || previous.as_deref() == Some(path.as_path()))
		})
	})
}

fn should_reload(
	event: &notify::Event,
	abspaths: &[PathBuf],
	previous_targets: &[Option<PathBuf>],
	current_targets: &[Option<PathBuf>],
) -> bool {
	if matches!(
		event.kind,
		EventKind::Modify(_)
			| EventKind::Create(_)
			| EventKind::Access(notify::event::AccessKind::Close(
				notify::event::AccessMode::Write
			))
	) {
		return event.paths.iter().any(|path| {
			abspaths.iter().any(|abspath| abspath == path)
				|| current_targets
					.iter()
					.any(|t| t.as_deref() == Some(path.as_path()))
		});
	}
	if matches!(event.kind, EventKind::Remove(_)) {
		return event.paths.iter().any(|path| {
			abspaths
				.iter()
				.zip(previous_targets.iter())
				.zip(current_targets.iter())
				.any(|((abspath, previous), current)| {
					current.is_some() && (abspath == path || previous.as_deref() == Some(path.as_path()))
				})
		});
	}
	false
}

#[cfg(test)]
mod tests {
	use notify::event::{AccessKind, AccessMode, CreateKind, DataChange, ModifyKind, RenameMode};

	use super::*;

	#[tokio::test]
	async fn dropping_watched_files_stops_the_watch_task() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("watched");
		std::fs::write(&file, b"x").unwrap();
		let metrics = tokio::runtime::Handle::current().metrics();
		let before = metrics.num_alive_tasks();

		let watched = watch_files(vec![file]).unwrap();
		assert!(metrics.num_alive_tasks() > before);
		drop(watched);

		// No file event arrives, so the task must notice the drop on its own.
		for _ in 0..50 {
			if metrics.num_alive_tasks() == before {
				return;
			}
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
		panic!("watch task was not stopped after WatchedFiles was dropped");
	}

	fn modify(path: &str) -> notify::Event {
		notify::Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any)))
			.add_path(PathBuf::from(path))
	}

	fn open(path: &str) -> notify::Event {
		notify::Event::new(EventKind::Access(AccessKind::Open(AccessMode::Any)))
			.add_path(PathBuf::from(path))
	}

	fn close_write(path: &str) -> notify::Event {
		notify::Event::new(EventKind::Access(AccessKind::Close(AccessMode::Write)))
			.add_path(PathBuf::from(path))
	}

	#[test]
	fn notify_error_reason_omits_notify_paths() {
		let err = notify::Error::path_not_found().add_path(PathBuf::from("/cfg/override.json"));
		assert_eq!(notify_error_reason(&err), "No path was found.");
	}

	#[test]
	fn regular_file_watches_only_the_file() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("config.yaml");
		fs_err::write(&file, "{}").unwrap();
		assert_eq!(watch_targets_for_path(&file).unwrap(), vec![file]);
	}

	#[test]
	fn missing_file_watches_parent_for_appearance() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("catalog.json");
		assert_eq!(
			watch_targets_for_path(&file).unwrap(),
			vec![file.clone(), dir.path().to_path_buf()]
		);
	}

	#[cfg(target_family = "unix")]
	#[test]
	fn kubernetes_projected_symlink_watches_file_and_parent() {
		use std::os::unix::fs::symlink;

		let dir = tempfile::tempdir().unwrap();
		let version = dir.path().join("..2024_01_01_00_00_00.000000000");
		fs_err::create_dir(&version).unwrap();
		fs_err::write(version.join("config.yaml"), "{}").unwrap();
		symlink("..2024_01_01_00_00_00.000000000", dir.path().join("..data")).unwrap();
		let file = dir.path().join("config.yaml");
		symlink("..data/config.yaml", &file).unwrap();

		assert_eq!(
			watch_targets_for_path(&file).unwrap(),
			vec![file.clone(), dir.path().to_path_buf()]
		);
	}

	#[cfg(target_family = "unix")]
	#[test]
	fn ordinary_symlink_watches_only_the_file() {
		use std::os::unix::fs::symlink;

		let dir = tempfile::tempdir().unwrap();
		let real = dir.path().join("real");
		fs_err::create_dir(&real).unwrap();
		fs_err::write(real.join("config.yaml"), "{}").unwrap();
		let file = dir.path().join("config.yaml");
		symlink("real/config.yaml", &file).unwrap();

		assert_eq!(watch_targets_for_path(&file).unwrap(), vec![file]);
	}

	#[test]
	fn reloads_on_modify_of_watched_file() {
		let file = PathBuf::from("/cfg/price.json");
		let target = file.clone();
		let event = modify("/cfg/price.json");
		assert!(should_reload(
			&event,
			std::slice::from_ref(&file),
			&[Some(target.clone())],
			&[Some(target)]
		));
	}

	#[test]
	fn reloads_on_modify_of_resolved_symlink_target() {
		let file = PathBuf::from("/cfg/price.json");
		let target = PathBuf::from("/cfg/..data/price.json");
		let event = modify("/cfg/..data/price.json");
		assert!(should_reload(
			&event,
			&[file],
			&[Some(target.clone())],
			&[Some(target)]
		));
	}

	#[test]
	fn reloads_on_access_close_write_events() {
		let file = PathBuf::from("/cfg/price.json");
		let target = file.clone();
		let event = close_write("/cfg/price.json");
		assert!(should_reload(
			&event,
			std::slice::from_ref(&file),
			&[Some(target.clone())],
			&[Some(target)]
		));
	}

	#[test]
	fn ignores_access_open_events() {
		// Guards the self-trigger loop: re-reading the file emits OPEN events.
		let file = PathBuf::from("/cfg/price.json");
		let target = file.clone();
		let event = open("/cfg/price.json");
		assert!(!should_reload(
			&event,
			std::slice::from_ref(&file),
			&[Some(target.clone())],
			&[Some(target)]
		));
	}

	#[test]
	fn ignores_unrelated_sibling_writes() {
		let file = PathBuf::from("/cfg/price.json");
		let target = file.clone();
		let event = modify("/cfg/runc-process35026236");
		assert!(!should_reload(
			&event,
			std::slice::from_ref(&file),
			&[Some(target.clone())],
			&[Some(target)]
		));
	}

	#[test]
	fn reloads_when_vim_replaces_watched_file_before_debounce() {
		let file = PathBuf::from("/cfg/price.json");
		let event =
			notify::Event::new(EventKind::Remove(notify::event::RemoveKind::File)).add_path(file.clone());
		assert!(batch_triggers_reload(
			[&event],
			std::slice::from_ref(&file),
			&[Some(file.clone())],
			&[Some(file.clone())],
			WatchFilesOptions::default()
		));
	}

	#[test]
	fn rename_of_watched_file_invalidates_watch() {
		let file = PathBuf::from("/cfg/price.json");
		let event = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Any)))
			.add_path(file.clone());
		assert!(batch_invalidates_watch(
			[&event],
			std::slice::from_ref(&file),
			&[Some(file.clone())]
		));
	}

	#[test]
	fn reloads_on_symlink_target_change_without_matching_event_path() {
		let file = PathBuf::from("/cfg/price.json");
		let old = vec![Some(PathBuf::from("/cfg/..2024/price.json"))];
		let new = vec![Some(PathBuf::from("/cfg/..2025/price.json"))];
		// Create event on the parent only — no path matches the watched file.
		let event =
			notify::Event::new(EventKind::Create(CreateKind::Any)).add_path(PathBuf::from("/cfg/..data"));
		assert!(batch_triggers_reload(
			[&event],
			&[file],
			&old,
			&new,
			WatchFilesOptions::default()
		));
	}

	#[test]
	fn no_reload_when_file_disappears() {
		// A delete resolves the target to None; keep the last good catalog rather
		// than reloading against a missing file.
		let file = PathBuf::from("/cfg/price.json");
		let old = vec![Some(PathBuf::from("/cfg/price.json"))];
		let new = vec![None];
		let event = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::File))
			.add_path(PathBuf::from("/cfg/price.json"));
		assert!(!batch_triggers_reload(
			[&event],
			&[file],
			&old,
			&new,
			WatchFilesOptions::default()
		));
	}

	#[test]
	fn reloads_when_disappearance_is_enabled() {
		let files = vec![
			PathBuf::from("/cfg/price.json"),
			PathBuf::from("/cfg/override.json"),
		];
		let old = vec![
			Some(PathBuf::from("/cfg/price.json")),
			Some(PathBuf::from("/cfg/override.json")),
		];
		let new = vec![None, Some(PathBuf::from("/cfg/override.json"))];
		let event = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::File))
			.add_path(PathBuf::from("/cfg/price.json"));
		assert!(batch_triggers_reload(
			[&event],
			&files,
			&old,
			&new,
			WatchFilesOptions::default().reload_on_disappearance(true)
		));
	}

	#[test]
	fn reloads_when_missing_file_appears_without_matching_event_path() {
		let file = PathBuf::from("/cfg/price.json");
		let old = vec![None];
		let new = vec![Some(PathBuf::from("/cfg/price.json"))];
		let event =
			notify::Event::new(EventKind::Create(CreateKind::Any)).add_path(PathBuf::from("/cfg"));
		assert!(batch_triggers_reload(
			[&event],
			&[file],
			&old,
			&new,
			WatchFilesOptions::default()
		));
	}

	#[test]
	fn no_reload_when_only_opens_and_nothing_changed() {
		let file = PathBuf::from("/cfg/price.json");
		let targets = vec![Some(PathBuf::from("/cfg/price.json"))];
		let event = open("/cfg/price.json");
		assert!(!batch_triggers_reload(
			[&event],
			&[file],
			&targets,
			&targets,
			WatchFilesOptions::default()
		));
	}

	/// Replaces `path` the way config writers do: write a sibling temporary file,
	/// then rename it over the target.
	fn replace_atomically(path: &Path, contents: &str) {
		let tmp = path.with_extension("tmp");
		fs_err::write(&tmp, contents).unwrap();
		fs_err::rename(&tmp, path).unwrap();
	}

	#[tokio::test]
	async fn live_watcher_reports_replacement_landing_during_a_reload() {
		// Regression: the watch task closes an invalidated watch, so re-registering it
		// only after the reload left the file unwatched for the length of the reload,
		// and a replacement landing in that window was never loaded.
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("config.yaml");
		fs_err::write(&file, "version: 1").unwrap();

		let mut watched = watch_files_with_options(
			vec![file.clone()],
			WatchFilesOptions::default().close_on_removal(true),
		)
		.unwrap();

		replace_atomically(&file, "version: 2");
		assert!(
			tokio::time::timeout(Duration::from_secs(10), watched.changed_rearmed())
				.await
				.expect("watcher should report the first replacement"),
			"watch should stay open after an atomic replacement"
		);

		// Stand in for a slow reload: the caller is busy and not asking for changes
		// while the next replacement lands.
		tokio::time::sleep(Duration::from_millis(100)).await;
		replace_atomically(&file, "version: 3");
		tokio::time::sleep(Duration::from_millis(750)).await;

		assert!(
			tokio::time::timeout(Duration::from_secs(10), watched.changed_rearmed())
				.await
				.expect("watcher should report a replacement that landed during the reload"),
			"watch should stay open after an atomic replacement"
		);
		assert_eq!(fs_err::read_to_string(&file).unwrap(), "version: 3");
	}

	#[cfg(target_family = "unix")]
	#[tokio::test]
	async fn live_watcher_reports_symlink_rotation() {
		use std::os::unix::fs::symlink;

		let dir = tempfile::tempdir().unwrap();
		let v1 = dir.path().join("..2024");
		let v2 = dir.path().join("..2025");
		fs_err::tokio::create_dir(&v1).await.unwrap();
		fs_err::tokio::write(v1.join("price.json"), "{}")
			.await
			.unwrap();
		symlink("..2024", dir.path().join("..data")).unwrap();
		symlink("..data/price.json", dir.path().join("price.json")).unwrap();

		let mut watched = watch_files(vec![dir.path().join("price.json")]).unwrap();

		fs_err::tokio::create_dir(&v2).await.unwrap();
		fs_err::tokio::write(v2.join("price.json"), "{\"version\":2}")
			.await
			.unwrap();
		fs_err::remove_file(dir.path().join("..data")).unwrap();
		symlink("..2025", dir.path().join("..data")).unwrap();

		tokio::time::timeout(Duration::from_secs(5), watched.changed())
			.await
			.expect("watcher should report a symlink rotation")
			.then_some(())
			.expect("watcher channel should remain open");
	}
}
