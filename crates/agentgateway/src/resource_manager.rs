use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::future::pending;
use std::path::{Path, PathBuf, absolute};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow};
use bytes::Bytes;
use headers::{CacheControl, HeaderMapExt};
use http::header::EXPIRES;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use tracing::{trace, warn};

use crate::client::Client;
use crate::{apply, schema};

const JWKS_TTL: Duration = Duration::from_mins(15);
const OPENAPI_TTL: Duration = Duration::from_hours(24);
const GENERIC_TTL: Duration = Duration::from_mins(15);
const FAILED_HTTP_REFRESH: Duration = Duration::from_secs(15);
const MIN_HTTP_REFRESH: Duration = Duration::from_secs(60);
const MAX_AGE_REFRESH_MARGIN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ResourceKind {
	Generic,
	Jwks,
	OpenApi,
	OidcDiscovery,
}

impl ResourceKind {
	fn default_ttl(self) -> Duration {
		match self {
			ResourceKind::OpenApi => OPENAPI_TTL,
			ResourceKind::Jwks => JWKS_TTL,
			ResourceKind::Generic | ResourceKind::OidcDiscovery => GENERIC_TTL,
		}
	}
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum ResourceRef {
	File(PathBuf),
	Http {
		url: http::Uri,
		kind: ResourceKind,
		/// Refetch before content reaches this age, for consumers that stop trusting older content.
		max_age: Option<Duration>,
	},
}

/// Restricts which resource files configuration API validation and xDS backend TLS may use.
///
/// The longest matching prefix wins. A tie goes to `deny`.
#[apply(schema!)]
#[derive(Default)]
pub struct FileAccess {
	/// Absolute path prefixes to allow. An empty list allows any path that passes the deny rules.
	#[serde(default)]
	pub allow: Vec<PathBuf>,
	/// Absolute path prefixes to deny alongside the default prefixes `/dev`, `/proc`, and `/sys`.
	#[serde(default)]
	pub deny: Vec<PathBuf>,
}

impl FileAccess {
	const BUILTIN_DENY: [&str; 3] = ["/dev", "/proc", "/sys"];

	/// Checks the requested path and its resolved target against the prefix rules,
	/// and that the target is a regular file.
	pub fn check(&self, path: &Path) -> anyhow::Result<()> {
		let resolved = fs_err::canonicalize(path)?;
		let allowed = self.allowed(path, |prefix| prefix.to_path_buf())
			&& self.allowed(&resolved, |prefix| {
				fs_err::canonicalize(prefix).unwrap_or_else(|_| prefix.to_path_buf())
			});
		if !allowed {
			anyhow::bail!(
				"file {} is not allowed by config.fileAccess",
				path.display()
			);
		}
		if !fs_err::metadata(&resolved)?.is_file() {
			anyhow::bail!("file {} is not a regular file", path.display());
		}
		Ok(())
	}

	fn allowed(&self, path: &Path, prefix: impl Fn(&Path) -> PathBuf) -> bool {
		let longest = |prefixes: &mut dyn Iterator<Item = &Path>| {
			prefixes
				.map(&prefix)
				.filter(|p| path.starts_with(p))
				.map(|p| p.components().count())
				.max()
		};
		let deny = longest(
			&mut Self::BUILTIN_DENY
				.iter()
				.map(Path::new)
				.chain(self.deny.iter().map(PathBuf::as_path)),
		);
		match (longest(&mut self.allow.iter().map(PathBuf::as_path)), deny) {
			(Some(allow), Some(deny)) => allow > deny,
			(Some(_), None) => true,
			(None, Some(_)) => false,
			(None, None) => self.allow.is_empty(),
		}
	}
}

#[derive(Clone, Debug, Default)]
pub struct ResourceChange {
	pub version: u64,
	pub resource: String,
}

#[derive(Clone)]
pub struct ResourceManager {
	inner: Arc<Inner>,
}

impl std::fmt::Debug for ResourceManager {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("ResourceManager").finish_non_exhaustive()
	}
}

#[derive(Clone, Debug)]
pub struct ResourceFetcher {
	mode: ResourceFetcherMode,
	// Populated only while a ResourceFetchScope is active for managed fetchers.
	// It records the resources the successful config should retain.
	tracking: Arc<std::sync::Mutex<Option<HashSet<ResourceRef>>>>,
}

/// Freshness of one exact version of a remotely fetched resource.
/// Clones share successful refreshes only while the resource bytes are unchanged.
#[derive(Clone, Debug)]
pub(crate) struct ResourceFreshness(Arc<Mutex<Instant>>);

impl ResourceFreshness {
	pub(crate) fn now() -> Self {
		Self(Arc::new(Mutex::new(Instant::now())))
	}

	fn refresh(&self) {
		*self.0.lock().expect("resource freshness mutex poisoned") = Instant::now();
	}

	pub(crate) fn is_expired(&self, maximum_age: Duration) -> bool {
		self
			.0
			.lock()
			.expect("resource freshness mutex poisoned")
			.elapsed()
			>= maximum_age
	}
}

pub struct ResourceFetchScope<'a> {
	fetcher: &'a ResourceFetcher,
	active: bool,
}

#[derive(Clone, Debug)]
enum ResourceFetcherMode {
	Managed(ResourceManager),
	CachedOrDirect(ResourceManager, FileAccess),
	Direct(Box<Client>),
	FilesOnly,
}

impl ResourceFetcher {
	/// Load bytes and the freshness of those same bytes without resetting cache age.
	pub(crate) async fn fetch_with_freshness(
		&self,
		resource: ResourceRef,
	) -> anyhow::Result<(Bytes, ResourceFreshness)> {
		let resource = normalize_resource(resource)?;
		if let ResourceFetcherMode::CachedOrDirect(_, file_access) = &self.mode
			&& let ResourceRef::File(path) = &resource
		{
			file_access.check(path)?;
		}
		if let ResourceFetcherMode::Managed(manager) | ResourceFetcherMode::CachedOrDirect(manager, _) =
			&self.mode
		{
			let cached = {
				let entries = manager
					.inner
					.entries
					.lock()
					.expect("resource cache mutex poisoned");
				entries
					.get(&resource)
					.map(|entry| (entry.content.clone(), entry.freshness.clone()))
			};
			if let Some(cached) = cached {
				if matches!(&self.mode, ResourceFetcherMode::Managed(_)) {
					self.track_resource(resource);
				}
				return Ok(cached);
			}
		}
		let content = self.fetch(resource.clone()).await?;
		let freshness = match &self.mode {
			ResourceFetcherMode::Managed(manager) | ResourceFetcherMode::CachedOrDirect(manager, _) => {
				let entries = manager
					.inner
					.entries
					.lock()
					.expect("resource cache mutex poisoned");
				match entries.get(&resource) {
					Some(entry) if entry.content == content => entry.freshness.clone(),
					Some(_) => anyhow::bail!("resource changed during configuration loading"),
					None if matches!(&self.mode, ResourceFetcherMode::CachedOrDirect(..)) => {
						ResourceFreshness::now()
					},
					None => anyhow::bail!("resource removed during configuration loading"),
				}
			},
			ResourceFetcherMode::Direct(_) | ResourceFetcherMode::FilesOnly => ResourceFreshness::now(),
		};
		Ok((content, freshness))
	}
	/// Uses the manager cache and starts refresh/watch behavior for runtime config dependencies.
	pub fn managed(manager: ResourceManager) -> Self {
		Self {
			mode: ResourceFetcherMode::Managed(manager),
			tracking: Default::default(),
		}
	}

	/// Reads from the manager cache when present, otherwise fetches once without retaining or watching.
	/// Files must pass `file_access`, cached or not.
	pub fn cached_or_direct(manager: ResourceManager, file_access: FileAccess) -> Self {
		Self {
			mode: ResourceFetcherMode::CachedOrDirect(manager, file_access),
			tracking: Default::default(),
		}
	}

	/// Fetches resources directly with the client and does not use the manager cache.
	pub fn direct(client: Client) -> Self {
		Self {
			mode: ResourceFetcherMode::Direct(Box::new(client)),
			tracking: Default::default(),
		}
	}

	/// Reads local files directly and rejects HTTP resources.
	pub fn files_only() -> Self {
		Self {
			mode: ResourceFetcherMode::FilesOnly,
			tracking: Default::default(),
		}
	}

	/// Loads a normalized resource according to this fetcher's mode.
	pub async fn fetch(&self, resource: ResourceRef) -> anyhow::Result<Bytes> {
		let normalized = normalize_resource(resource)?;
		match &self.mode {
			ResourceFetcherMode::Managed(manager) => {
				self.track_resource(normalized.clone());
				manager.fetch_and_wait_normalized(normalized).await
			},
			ResourceFetcherMode::CachedOrDirect(manager, file_access) => {
				manager
					.fetch_cached_or_direct_normalized(normalized, file_access)
					.await
			},
			ResourceFetcherMode::Direct(client) => fetch_direct(client.as_ref(), &normalized)
				.await
				.map(|r| r.content),
			ResourceFetcherMode::FilesOnly => match normalized {
				ResourceRef::File(path) => {
					// CLI commands like `import` and `migrate` parse config without a runtime.
					let content = if tokio::runtime::Handle::try_current().is_ok() {
						fs_err::tokio::read(&path).await
					} else {
						fs_err::read(&path)
					};
					content
						.with_context(|| format!("read resource file {}", path.display()))
						.map(Bytes::from)
				},
				ResourceRef::Http { url, .. } => {
					Err(anyhow!("resource fetcher cannot fetch HTTP resource {url}"))
				},
			},
		}
	}

	/// Records managed resource lookups during a full config computation.
	/// The returned guard commits fetched resources on success, or restores the
	/// last committed set on failure so failed reloads do not leave stale state.
	pub fn scope_full_computation(&self) -> ResourceFetchScope<'_> {
		if !matches!(self.mode, ResourceFetcherMode::Managed(_)) {
			return ResourceFetchScope {
				fetcher: self,
				active: false,
			};
		}

		let mut tracking = self
			.tracking
			.lock()
			.expect("resource fetcher tracking mutex poisoned");
		*tracking = Some(HashSet::new());
		ResourceFetchScope {
			fetcher: self,
			active: true,
		}
	}

	fn take_tracked_resources(&self) -> Option<HashSet<ResourceRef>> {
		let mut tracking = self
			.tracking
			.lock()
			.expect("resource fetcher tracking mutex poisoned");
		tracking.take()
	}

	fn track_resource(&self, resource: ResourceRef) {
		if let Some(tracking) = self
			.tracking
			.lock()
			.expect("resource fetcher tracking mutex poisoned")
			.as_mut()
		{
			tracking.insert(resource);
		}
	}
}

thread_local! {
	static PARSE_FETCHER: RefCell<Option<ResourceFetcher>> = const { RefCell::new(None) };
}

/// Runs a synchronous config parse with `fetcher` available to serde hooks
/// through [`parse_fetcher`].
pub fn with_parse_fetcher<T>(fetcher: &ResourceFetcher, parse: impl FnOnce() -> T) -> T {
	struct Clear;
	impl Drop for Clear {
		fn drop(&mut self) {
			PARSE_FETCHER.with(|f| f.take());
		}
	}
	PARSE_FETCHER.with(|f| f.replace(Some(fetcher.clone())));
	let _clear = Clear;
	parse()
}

/// The fetcher of the enclosing [`with_parse_fetcher`], or a files-only fetcher
/// outside one.
pub fn parse_fetcher() -> ResourceFetcher {
	PARSE_FETCHER.with(|f| {
		f.borrow()
			.clone()
			.unwrap_or_else(ResourceFetcher::files_only)
	})
}

impl ResourceFetchScope<'_> {
	pub fn finish(mut self, success: bool) {
		if !self.active {
			return;
		}
		self.active = false;
		let fetched = self.fetcher.take_tracked_resources();
		if let (Some(fetched), ResourceFetcherMode::Managed(manager)) = (fetched, &self.fetcher.mode) {
			if success {
				manager.retain_resources(fetched);
			} else {
				manager.retain_active_resources();
			}
		}
	}
}

impl Drop for ResourceFetchScope<'_> {
	fn drop(&mut self) {
		if self.active {
			self.fetcher.take_tracked_resources();
			if let ResourceFetcherMode::Managed(manager) = &self.fetcher.mode {
				manager.retain_active_resources();
			}
		}
	}
}

struct Inner {
	client: Client,
	entries: Mutex<HashMap<ResourceRef, Entry>>,
	// Resources referenced by the last successfully normalized local config.
	// Background refreshes check this before publishing changes.
	active_resources: Mutex<HashSet<ResourceRef>>,
	watched_files: FileWatchRegistry,
	scheduler_tx: mpsc::UnboundedSender<ScheduledRefresh>,
	change_tx: watch::Sender<ResourceChange>,
	change_counter: AtomicU64,
}

struct Entry {
	content: Bytes,
	next_refresh: Option<Instant>,
	freshness: ResourceFreshness,
}

impl Entry {
	fn refreshed(content: Bytes, next_refresh: Option<Instant>, previous: Option<&Entry>) -> Self {
		let freshness = match previous {
			Some(entry) if entry.content == content => {
				entry.freshness.refresh();
				entry.freshness.clone()
			},
			_ => ResourceFreshness::now(),
		};
		Self {
			content,
			next_refresh,
			freshness,
		}
	}
}

struct FileWatch {
	id: u64,
	task: JoinHandle<()>,
}

#[derive(Default)]
struct FileWatchRegistry {
	watches: std::sync::Mutex<HashMap<PathBuf, FileWatch>>,
	counter: AtomicU64,
}

impl FileWatchRegistry {
	// Watch tasks can outlive their map entry. IDs keep old tasks from removing
	// a newer watch registered for the same path after Vim-style file replacement.
	fn next_id(&self) -> u64 {
		self.counter.fetch_add(1, AtomicOrdering::Relaxed) + 1
	}

	fn contains(&self, path: &Path) -> bool {
		self
			.watches
			.lock()
			.expect("resource file watcher mutex poisoned")
			.contains_key(path)
	}

	fn insert_or_abort(&self, path: PathBuf, watch: FileWatch) {
		let mut watches = self
			.watches
			.lock()
			.expect("resource file watcher mutex poisoned");
		if watches.contains_key(&path) {
			watch.task.abort();
			return;
		}
		watches.insert(path, watch);
	}

	fn remove_if_current(&self, path: &Path, id: u64) {
		let mut watches = self
			.watches
			.lock()
			.expect("resource file watcher mutex poisoned");
		if watches.get(path).is_some_and(|watch| watch.id == id) {
			watches.remove(path);
		}
	}

	fn retain_paths(&self, retained: &HashSet<PathBuf>) {
		let mut watches = self
			.watches
			.lock()
			.expect("resource file watcher mutex poisoned");
		watches.retain(|path, watch| {
			let retain = retained.contains(path);
			if !retain {
				watch.task.abort();
			}
			retain
		});
	}

	#[cfg(test)]
	fn len(&self) -> usize {
		self
			.watches
			.lock()
			.expect("resource file watcher mutex poisoned")
			.len()
	}
}

#[derive(Debug)]
struct ScheduledRefresh {
	at: Instant,
	resource: ResourceRef,
}

#[derive(Debug, PartialEq, Eq)]
struct TimerEntry {
	at: Instant,
	resource: ResourceRef,
}

impl PartialOrd for TimerEntry {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl Ord for TimerEntry {
	fn cmp(&self, other: &Self) -> Ordering {
		other
			.at
			.cmp(&self.at)
			.then_with(|| resource_key(&self.resource).cmp(&resource_key(&other.resource)))
	}
}

impl ResourceManager {
	pub fn new(client: Client) -> anyhow::Result<Self> {
		let (scheduler_tx, scheduler_rx) = mpsc::unbounded_channel();
		let (change_tx, _) = watch::channel(ResourceChange::default());
		let manager = Self {
			inner: Arc::new(Inner {
				client,
				entries: Default::default(),
				active_resources: Default::default(),
				watched_files: Default::default(),
				scheduler_tx,
				change_tx,
				change_counter: AtomicU64::new(0),
			}),
		};
		manager.start_http_scheduler(scheduler_rx);
		Ok(manager)
	}

	pub fn subscribe_changes(&self) -> watch::Receiver<ResourceChange> {
		self.inner.change_tx.subscribe()
	}

	async fn fetch_and_wait_normalized(&self, resource: ResourceRef) -> anyhow::Result<Bytes> {
		if let ResourceRef::File(path) = &resource {
			self.watch_file(path)?;
		}
		if let Some(content) = self.cached(&resource) {
			return Ok(content);
		}
		let FetchResult { content, next } = self.fetch(&resource).await?;
		self.store(resource, content.clone(), next);
		Ok(content)
	}

	async fn fetch_cached_or_direct_normalized(
		&self,
		resource: ResourceRef,
		file_access: &FileAccess,
	) -> anyhow::Result<Bytes> {
		if let ResourceRef::File(path) = &resource {
			file_access.check(path)?;
		}
		if let Some(content) = self.cached(&resource) {
			return Ok(content);
		}
		fetch_direct(&self.inner.client, &resource)
			.await
			.map(|r| r.content)
	}

	pub fn retain_resources(&self, retained: HashSet<ResourceRef>) {
		let previous = std::mem::replace(
			&mut *self
				.inner
				.active_resources
				.lock()
				.expect("resource active set mutex poisoned"),
			retained.clone(),
		);
		self.retain_cached_and_watched_resources(&retained);
		// refresh_file ignores watch events for files that are not active yet, so a
		// change between a new file's first read and this commit would be lost.
		for resource in retained.difference(&previous) {
			if let ResourceRef::File(path) = resource {
				let manager = self.clone();
				let path = path.clone();
				tokio::spawn(async move { manager.refresh_file(path).await });
			}
		}
	}

	fn retain_active_resources(&self) {
		// Failed reloads may have fetched temporary resources before erroring.
		// Prune back to the last successful dependency set.
		let retained = self
			.inner
			.active_resources
			.lock()
			.expect("resource active set mutex poisoned")
			.clone();
		self.retain_cached_and_watched_resources(&retained);
	}

	fn retain_cached_and_watched_resources(&self, retained: &HashSet<ResourceRef>) {
		self
			.inner
			.entries
			.lock()
			.expect("resource cache mutex poisoned")
			.retain(|resource, _| retained.contains(resource));

		let retained_files = retained
			.iter()
			.filter_map(|resource| match resource {
				ResourceRef::File(path) => Some(path.clone()),
				ResourceRef::Http { .. } => None,
			})
			.collect::<HashSet<_>>();
		self.inner.watched_files.retain_paths(&retained_files);
	}

	fn cached(&self, resource: &ResourceRef) -> Option<Bytes> {
		self
			.inner
			.entries
			.lock()
			.expect("resource cache mutex poisoned")
			.get(resource)
			.map(|e| e.content.clone())
	}

	fn store(&self, resource: ResourceRef, content: Bytes, next: Option<Instant>) {
		{
			let mut entries = self
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned");
			let entry = Entry::refreshed(content, next, entries.get(&resource));
			entries.insert(resource.clone(), entry);
		}
		if let Some(at) = next {
			tracing::debug!(
				resource = %resource_key(&resource),
				refresh_in = ?at.saturating_duration_since(Instant::now()),
				"scheduled resource refresh"
			);
			let _ = self
				.inner
				.scheduler_tx
				.send(ScheduledRefresh { at, resource });
		}
	}

	async fn refetch_and_notify_if_changed(&self, resource: ResourceRef) {
		// A resource can be forgotten while an HTTP refresh is queued or in flight.
		// Check before and after I/O so stale refreshes cannot resurrect it.
		if !self.is_active(&resource) {
			return;
		}
		let result = self.fetch(&resource).await;
		let FetchResult { content, next } = match result {
			Ok(result) => result,
			Err(e) => {
				warn!(resource = %resource_key(&resource), "failed to refresh resource: {e:#}");
				if !self.is_active(&resource) {
					return;
				}
				let next = Instant::now() + FAILED_HTTP_REFRESH;
				// Keep the cached entry's `next_refresh` in sync with the retry being
				// scheduled below. `should_refresh` gates the scheduler's eventual
				// retry on this timestamp matching exactly; leaving it at the last
				// success's (now past-due) value makes that retry silently no-op
				// when it fires, and since only a `should_refresh`-approved refresh
				// schedules the next one, this resource would never be refreshed
				// again until the process restarts.
				if let Some(entry) = self
					.inner
					.entries
					.lock()
					.expect("resource cache mutex poisoned")
					.get_mut(&resource)
				{
					entry.next_refresh = Some(next);
				}
				let _ = self
					.inner
					.scheduler_tx
					.send(ScheduledRefresh { at: next, resource });
				return;
			},
		};
		if !self.is_active(&resource) {
			return;
		}

		let changed = {
			let mut entries = self
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned");
			let changed = entries
				.get(&resource)
				.is_none_or(|entry| entry.content != content);
			let entry = Entry::refreshed(content, next, entries.get(&resource));
			entries.insert(resource.clone(), entry);
			changed
		};
		if let Some(at) = next {
			tracing::debug!(
				resource = %resource_key(&resource),
				refresh_in = ?at.saturating_duration_since(Instant::now()),
				"scheduled resource refresh"
			);
			let _ = self.inner.scheduler_tx.send(ScheduledRefresh {
				at,
				resource: resource.clone(),
			});
		}
		if changed {
			self.notify_changed(&resource);
		}
	}

	async fn fetch(&self, resource: &ResourceRef) -> anyhow::Result<FetchResult> {
		fetch_direct(&self.inner.client, resource).await
	}

	fn is_active(&self, resource: &ResourceRef) -> bool {
		self
			.inner
			.active_resources
			.lock()
			.expect("resource active set mutex poisoned")
			.contains(resource)
	}

	fn watch_file(&self, path: &Path) -> anyhow::Result<()> {
		let abspath = absolute(path)?;
		trace!("adding file watch for {}", path.display());
		let watch_id = self.inner.watched_files.next_id();
		if self.inner.watched_files.contains(&abspath) {
			return Ok(());
		}
		let mut watched = crate::util::watch_files_with_options(
			vec![abspath.clone()],
			crate::util::WatchFilesOptions::default()
				// Managed dependencies should reload when a referenced file disappears.
				.reload_on_disappearance(true)
				// Vim-style replace writes invalidate the inode watch; close it so
				// the resource manager can register a fresh watch for the new file.
				.close_on_removal(true),
		)?;

		let manager = self.clone();
		let path = abspath.clone();
		let task = tokio::spawn(async move {
			while let Some(invalidated) = watched.changed_invalidated().await {
				if invalidated {
					// Linux file watches are tied to the replaced inode. Remove this
					// task's entry and register a fresh watch for the new file.
					manager
						.inner
						.watched_files
						.remove_if_current(&path, watch_id);
					if let Err(e) = manager.watch_file(&path) {
						warn!("failed to re-watch resource file {}: {e}", path.display());
					}
				}
				manager.refresh_file(path.clone()).await;
				if invalidated {
					break;
				}
			}
			manager
				.inner
				.watched_files
				.remove_if_current(&path, watch_id);
		});
		self
			.inner
			.watched_files
			.insert_or_abort(abspath, FileWatch { id: watch_id, task });

		Ok(())
	}

	async fn refresh_file(&self, path: PathBuf) {
		let resource = ResourceRef::File(path.clone());
		// The file watch event may race with dependency cleanup.
		if !self.is_active(&resource) {
			return;
		}
		let content = match fs_err::tokio::read(&path).await {
			Ok(content) => Bytes::from(content),
			Err(e) => {
				warn!("failed to refresh resource file {}: {e}", path.display());
				if !self.is_active(&resource) {
					return;
				}
				let removed = self
					.inner
					.entries
					.lock()
					.expect("resource cache mutex poisoned")
					.remove(&resource)
					.is_some();
				if removed {
					self.notify_changed(&resource);
				}
				return;
			},
		};
		if !self.is_active(&resource) {
			return;
		}
		let changed = {
			let mut entries = self
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned");
			let changed = entries
				.get(&resource)
				.is_none_or(|entry| entry.content != content);
			let entry = Entry::refreshed(content, None, entries.get(&resource));
			entries.insert(resource.clone(), entry);
			changed
		};
		if changed {
			self.notify_changed(&resource);
		}
	}

	fn start_http_scheduler(&self, mut scheduler_rx: mpsc::UnboundedReceiver<ScheduledRefresh>) {
		let manager = self.clone();
		tokio::spawn(async move {
			let mut heap = BinaryHeap::<TimerEntry>::new();
			loop {
				let next = heap.peek().map(|entry| entry.at);
				tokio::select! {
					_ = maybe_sleep_until(next) => {
						let Some(entry) = heap.pop() else {
							continue;
						};
						if manager.should_refresh(&entry.resource, entry.at) {
							manager.refetch_and_notify_if_changed(entry.resource).await;
						}
					}
					scheduled = scheduler_rx.recv() => {
						let Some(scheduled) = scheduled else {
							return;
						};
						heap.push(TimerEntry {
							at: scheduled.at,
							resource: scheduled.resource,
						});
					}
				}
			}
		});
	}

	fn should_refresh(&self, resource: &ResourceRef, at: Instant) -> bool {
		if !self.is_active(resource) {
			return false;
		}
		self
			.inner
			.entries
			.lock()
			.expect("resource cache mutex poisoned")
			.get(resource)
			.and_then(|entry| entry.next_refresh)
			.is_some_and(|current| current == at)
	}

	fn notify_changed(&self, resource: &ResourceRef) {
		let next = self
			.inner
			.change_counter
			.fetch_add(1, AtomicOrdering::Relaxed)
			+ 1;
		let _ = self.inner.change_tx.send(ResourceChange {
			version: next,
			resource: resource_key(resource),
		});
	}
}

struct FetchResult {
	content: Bytes,
	next: Option<Instant>,
}

async fn fetch_direct(client: &Client, resource: &ResourceRef) -> anyhow::Result<FetchResult> {
	match resource {
		ResourceRef::File(path) => {
			let content = fs_err::tokio::read(path)
				.await
				.with_context(|| format!("read resource file {}", path.display()))?;
			Ok(FetchResult {
				content: content.into(),
				next: None,
			})
		},
		ResourceRef::Http { url, kind, max_age } => {
			let resp = client
				.simple_call(
					::http::Request::builder()
						.uri(url)
						.body(crate::http::Body::empty())
						.expect("builder should succeed"),
				)
				.await
				.with_context(|| format!("fetch {url}"))?;
			if matches!(kind, ResourceKind::Jwks) && !resp.status().is_success() {
				anyhow::bail!("JWKS fetch returned HTTP {}", resp.status());
			}
			let ttl = ttl_from_headers(resp.headers(), kind.default_ttl());
			let body = crate::http::read_resp_body(resp).await?;
			Ok(FetchResult {
				content: body,
				next: Some(Instant::now() + http_refresh_interval(ttl, *max_age)),
			})
		},
	}
}

/// A maximum age moves the refresh ahead of expiry by 10% of that age, at most 30s, so a
/// healthy source renews trust in time. The minimum refresh interval still applies.
fn http_refresh_interval(ttl: Duration, max_age: Option<Duration>) -> Duration {
	let ttl = match max_age {
		Some(max_age) => ttl.min(max_age - (max_age / 10).min(MAX_AGE_REFRESH_MARGIN)),
		None => ttl,
	};
	ttl.max(MIN_HTTP_REFRESH)
}

fn ttl_from_headers(headers: &http::HeaderMap, default: Duration) -> Duration {
	if let Some(ttl) = cache_control_max_age(headers) {
		return ttl;
	}
	if let Some(expires) = headers.get(EXPIRES).and_then(|value| value.to_str().ok())
		&& let Ok(expires) = httpdate::parse_http_date(expires)
		&& let Ok(ttl) = expires.duration_since(std::time::SystemTime::now())
	{
		return ttl;
	}
	default
}

fn cache_control_max_age(headers: &http::HeaderMap) -> Option<Duration> {
	let cache_control = headers.typed_get::<CacheControl>()?;
	if cache_control.no_cache() || cache_control.no_store() {
		return None;
	}
	cache_control.max_age()
}

fn resource_key(resource: &ResourceRef) -> String {
	match resource {
		ResourceRef::File(path) => format!("file:{}", path.display()),
		ResourceRef::Http {
			url,
			kind,
			max_age: None,
		} => format!("http:{kind:?}:{url}"),
		ResourceRef::Http {
			url,
			kind,
			max_age: Some(max_age),
		} => format!("http:{kind:?}:{url}:max-age={max_age:?}"),
	}
}

fn normalize_resource(resource: ResourceRef) -> anyhow::Result<ResourceRef> {
	Ok(match resource {
		ResourceRef::File(path) => ResourceRef::File(absolute(path)?),
		http @ ResourceRef::Http { .. } => http,
	})
}

async fn maybe_sleep_until(till: Option<Instant>) {
	if let Some(till) = till {
		sleep_until(till).await;
	} else {
		pending::<()>().await;
	}
}

#[cfg(test)]
mod tests {
	use http::header::CACHE_CONTROL;

	use super::*;

	#[test]
	fn file_access_longest_prefix_wins() {
		let allowed = |fa: &FileAccess, path: &str| fa.allowed(Path::new(path), |p| p.to_path_buf());

		let default = FileAccess::default();
		assert!(allowed(&default, "/etc/certs/tls.crt"));
		assert!(!allowed(&default, "/dev/fd/2"));
		assert!(!allowed(&default, "/proc/self/environ"));
		assert!(allowed(&default, "/developer/key"));

		let restricted = FileAccess {
			allow: vec!["/etc/certs".into(), "/dev/shm/certs".into()],
			deny: vec!["/etc/certs/private".into()],
		};
		assert!(allowed(&restricted, "/etc/certs/tls.crt"));
		assert!(allowed(&restricted, "/dev/shm/certs/tls.crt"));
		assert!(!allowed(&restricted, "/dev/shm/other"));
		assert!(!allowed(&restricted, "/etc/certs/private/tls.key"));
		assert!(!allowed(&restricted, "/etc/passwd"));
	}

	#[tokio::test(start_paused = true)]
	async fn unchanged_refresh_renews_only_the_same_resource_version() {
		let first = Entry::refreshed(Bytes::from_static(b"first"), None, None);
		let retained = first.freshness.clone();
		tokio::time::advance(Duration::from_secs(9)).await;
		let renewed = Entry::refreshed(Bytes::from_static(b"first"), None, Some(&first));
		tokio::time::advance(Duration::from_secs(2)).await;
		assert!(!retained.is_expired(Duration::from_secs(10)));
		let replacement = Entry::refreshed(Bytes::from_static(b"different"), None, Some(&renewed));
		tokio::time::advance(Duration::from_secs(8)).await;
		assert!(retained.is_expired(Duration::from_secs(10)));
		assert!(!replacement.freshness.is_expired(Duration::from_secs(10)));
	}

	#[tokio::test(start_paused = true)]
	async fn cached_configuration_load_does_not_extend_resource_trust() {
		let manager = ResourceManager::new(test_client()).unwrap();
		let resource = ResourceRef::Http {
			url: "http://unused.invalid/jwks".parse().unwrap(),
			kind: ResourceKind::Jwks,
			max_age: None,
		};
		manager.store(resource.clone(), Bytes::from_static(b"cached"), None);
		let fetcher = ResourceFetcher::managed(manager);
		let (_, original) = fetcher
			.fetch_with_freshness(resource.clone())
			.await
			.unwrap();
		tokio::time::advance(Duration::from_secs(9)).await;
		let (_, reloaded) = fetcher.fetch_with_freshness(resource).await.unwrap();
		tokio::time::advance(Duration::from_secs(1)).await;
		assert!(original.is_expired(Duration::from_secs(10)));
		assert!(reloaded.is_expired(Duration::from_secs(10)));
	}

	/// Answers one HTTP request with `response` and returns the server's address.
	async fn serve_once(
		response: &'static [u8],
	) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
		use tokio::io::{AsyncReadExt, AsyncWriteExt};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let server = tokio::spawn(async move {
			let (mut socket, _) = listener.accept().await.unwrap();
			let mut request = [0; 4096];
			let mut length = 0;
			while !request[..length].ends_with(b"\r\n\r\n") {
				assert!(length < request.len());
				socket
					.read_exact(&mut request[length..length + 1])
					.await
					.unwrap();
				length += 1;
			}
			socket.write_all(response).await.unwrap();
		});
		(address, server)
	}

	#[tokio::test]
	async fn jwks_http_error_is_not_a_successful_key_refresh() {
		let (address, server) = serve_once(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"keys\":[]}").await;
		let resource = ResourceRef::Http {
			url: format!("http://{address}/jwks").parse().unwrap(),
			kind: ResourceKind::Jwks,
			max_age: None,
		};
		let Err(error) = fetch_direct(&test_client(), &resource).await else {
			panic!("HTTP 503 must not count as a successful key fetch");
		};
		assert!(error.to_string().contains("503"));
		server.await.unwrap();
	}

	#[tokio::test]
	async fn max_age_schedules_refresh_before_trust_expires() {
		// The IdP allows caching for an hour, longer than the configured maximum age.
		let (address, server) = serve_once(b"HTTP/1.1 200 OK\r\nCache-Control: max-age=3600\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"keys\":[]}").await;
		let max_age = Duration::from_secs(600);
		let resource = ResourceRef::Http {
			url: format!("http://{address}/jwks").parse().unwrap(),
			kind: ResourceKind::Jwks,
			max_age: Some(max_age),
		};
		let fetched_by = Instant::now();
		let next = fetch_direct(&test_client(), &resource)
			.await
			.unwrap()
			.next
			.expect("HTTP resources are refreshed");
		let fetched = Instant::now();
		server.await.unwrap();
		// Trust in this fetch lapses `max_age` after it completes, so the refresh must come first,
		// with the configured margin rather than the IdP's hour.
		assert!(
			next > fetched_by && next + MAX_AGE_REFRESH_MARGIN <= fetched + max_age,
			"refresh in {:?} does not precede expiry in {max_age:?}",
			next - fetched_by
		);
	}

	#[test]
	fn max_age_refresh_interval_keeps_a_margin_and_the_minimum() {
		let hour = Duration::from_secs(3600);
		assert_eq!(http_refresh_interval(hour, None), hour);
		// 10% of the maximum age, capped at 30s.
		assert_eq!(
			http_refresh_interval(hour, Some(Duration::from_secs(200))),
			Duration::from_secs(180)
		);
		assert_eq!(
			http_refresh_interval(hour, Some(Duration::from_secs(1800))),
			Duration::from_secs(1770)
		);
		// A shorter header TTL still wins.
		assert_eq!(
			http_refresh_interval(Duration::from_secs(120), Some(Duration::from_secs(1800))),
			Duration::from_secs(120)
		);
		// The minimum refresh interval wins over a very small maximum age.
		assert_eq!(
			http_refresh_interval(hour, Some(Duration::from_secs(30))),
			MIN_HTTP_REFRESH
		);
	}

	fn test_client() -> Client {
		Client::new(
			&crate::client::Config {
				resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
				resolver_opts: hickory_resolver::config::ResolverOpts::default(),
				max_ttl: None,
			},
			None,
			crate::BackendConfig::default(),
			None,
		)
	}

	async fn scoped<T>(
		resources: &ResourceFetcher,
		f: impl AsyncFnOnce() -> anyhow::Result<T>,
	) -> anyhow::Result<T> {
		let scope = resources.scope_full_computation();
		let result = f().await;
		scope.finish(result.is_ok());
		result
	}

	#[test]
	fn default_ttls_are_per_resource_kind() {
		assert_eq!(
			ResourceKind::Jwks.default_ttl(),
			Duration::from_secs(15 * 60)
		);
		assert_eq!(
			ResourceKind::OpenApi.default_ttl(),
			Duration::from_secs(24 * 60 * 60)
		);
	}

	#[test]
	fn cache_control_max_age_overrides_default_ttl() {
		let mut headers = http::HeaderMap::new();
		headers.insert(CACHE_CONTROL, "public, max-age=42".parse().unwrap());

		assert_eq!(
			ttl_from_headers(&headers, Duration::from_secs(5)),
			Duration::from_secs(42)
		);
	}

	#[test]
	fn cache_control_no_cache_falls_back_to_default_ttl() {
		let mut headers = http::HeaderMap::new();
		headers.insert(CACHE_CONTROL, "no-cache".parse().unwrap());

		assert_eq!(
			ttl_from_headers(&headers, Duration::from_secs(5)),
			Duration::from_secs(5)
		);
	}

	#[tokio::test]
	async fn tracked_normalization_forgets_only_after_successful_commit() {
		let dir = tempfile::tempdir().unwrap();
		let a = dir.path().join("a.pem");
		let b = dir.path().join("b.pem");
		fs_err::write(&a, "a").unwrap();
		fs_err::write(&b, "b").unwrap();

		let manager = ResourceManager::new(test_client()).unwrap();
		let resources = ResourceFetcher::managed(manager.clone());
		let a_resource = normalize_resource(ResourceRef::File(a.clone())).unwrap();
		let b_resource = normalize_resource(ResourceRef::File(b.clone())).unwrap();

		scoped(&resources, || async {
			resources.fetch(ResourceRef::File(a.clone())).await?;
			resources.fetch(ResourceRef::File(b.clone())).await?;
			Ok(())
		})
		.await
		.unwrap();
		assert!(
			manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&a_resource)
		);
		assert!(
			manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&b_resource)
		);
		assert_eq!(manager.inner.watched_files.len(), 2);

		scoped(&resources, || async {
			resources.fetch(ResourceRef::File(a.clone())).await?;
			Ok(())
		})
		.await
		.unwrap();
		assert!(
			manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&a_resource)
		);
		assert!(
			!manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&b_resource)
		);
		assert_eq!(manager.inner.watched_files.len(), 1);

		let failed: anyhow::Result<()> = scoped(&resources, || async {
			resources.fetch(ResourceRef::File(b.clone())).await?;
			anyhow::bail!("conversion failed")
		})
		.await;
		assert!(failed.is_err());
		assert!(
			manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&a_resource)
		);
		assert!(
			!manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&b_resource)
		);
		assert_eq!(manager.inner.watched_files.len(), 1);
	}

	#[tokio::test]
	async fn file_refresh_failure_evicts_cached_content_and_notifies() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("cert.pem");
		fs_err::write(&file, "cert").unwrap();

		let manager = ResourceManager::new(test_client()).unwrap();
		let resources = ResourceFetcher::managed(manager.clone());
		let resource = normalize_resource(ResourceRef::File(file.clone())).unwrap();
		scoped(&resources, || async {
			resources.fetch(ResourceRef::File(file.clone())).await?;
			Ok(())
		})
		.await
		.unwrap();
		assert!(
			manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&resource)
		);

		let mut changes = manager.subscribe_changes();
		fs_err::remove_file(&file).unwrap();
		manager.refresh_file(file).await;

		assert!(
			!manager
				.inner
				.entries
				.lock()
				.expect("resource cache mutex poisoned")
				.contains_key(&resource)
		);
		tokio::time::timeout(Duration::from_secs(1), changes.changed())
			.await
			.expect("resource deletion should notify")
			.expect("change channel should remain open");
	}

	#[tokio::test]
	async fn failed_http_refresh_reschedules_a_retry_that_will_actually_fire() {
		// A server that drops every connection fails at the transport level
		// (like a real transient network blip), rather than a non-2xx status --
		// `fetch_direct` only treats transport-level failures as errors, not HTTP
		// error statuses. Keeping the listener bound prevents another test from
		// reusing the port.
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			while let Ok((conn, _)) = listener.accept().await {
				drop(conn);
			}
		});

		let manager = ResourceManager::new(test_client()).unwrap();
		let url: http::Uri = format!("http://{addr}/resource").parse().unwrap();
		let resource = normalize_resource(ResourceRef::Http {
			url,
			kind: ResourceKind::Generic,
			max_age: None,
		})
		.unwrap();

		// Simulate steady state after a prior successful fetch: cached content,
		// active, with its next scheduled refresh far in the future.
		let far_future = Instant::now() + Duration::from_secs(9_999);
		manager.retain_resources(HashSet::from([resource.clone()]));
		manager.store(
			resource.clone(),
			Bytes::from_static(b"v1"),
			Some(far_future),
		);
		let freshness = {
			let entries = manager.inner.entries.lock().unwrap();
			entries.get(&resource).unwrap().freshness.clone()
		};
		*freshness.0.lock().unwrap() = Instant::now() - Duration::from_secs(3600);

		// This is the periodic scheduler's refresh attempt firing, exactly as
		// `start_http_scheduler` invokes it -- it hits the closed port above.
		manager
			.refetch_and_notify_if_changed(resource.clone())
			.await;

		let entries = manager
			.inner
			.entries
			.lock()
			.expect("resource cache mutex poisoned");
		let entry = entries.get(&resource).expect("entry should remain cached");
		// A failed refresh must not touch the last-known-good content.
		assert_eq!(entry.content, Bytes::from_static(b"v1"));
		assert!(
			freshness.is_expired(Duration::from_secs(60)),
			"failed refresh must not renew trust"
		);
		// The retry scheduled after the failure must be reflected in the cached
		// entry's `next_refresh`, because `should_refresh` gates the scheduler's
		// eventual retry on that value matching exactly. Before the fix,
		// `next_refresh` here is still `far_future` (untouched by the failure
		// path), so when the scheduler later pops the retry it never matches,
		// the retry is silently dropped, and no refresh is ever scheduled again.
		let scheduled_retry = entry.next_refresh.expect("a retry should be scheduled");
		assert!(
			scheduled_retry < far_future,
			"failed refresh should reschedule sooner than the stale next_refresh from the last success"
		);
	}

	#[tokio::test]
	async fn parse_fetcher_reads_through_the_enclosing_managed_fetcher() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("root.pem");
		fs_err::write(&file, "cert").unwrap();
		let resource = normalize_resource(ResourceRef::File(file.clone())).unwrap();
		let ResourceRef::File(abspath) = resource.clone() else {
			unreachable!()
		};
		let manager = ResourceManager::new(test_client()).unwrap();
		let resources = ResourceFetcher::managed(manager.clone());

		scoped(&resources, || async {
			let content = with_parse_fetcher(&resources, || {
				futures::executor::block_on(parse_fetcher().fetch(ResourceRef::File(file.clone())))
			})?;
			assert_eq!(content, Bytes::from("cert"));
			Ok(())
		})
		.await
		.unwrap();

		assert_eq!(manager.cached(&resource), Some(Bytes::from("cert")));
		assert!(manager.is_active(&resource));
		assert!(manager.inner.watched_files.contains(&abspath));
		PARSE_FETCHER.with(|f| assert!(f.borrow().is_none()));
	}

	#[test]
	fn parse_fetcher_reads_files_without_a_runtime() {
		// `agentgateway migrate` parsing a config with a file-backed secret.
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("secret");
		fs_err::write(&file, "s3cret").unwrap();

		let content =
			futures::executor::block_on(parse_fetcher().fetch(ResourceRef::File(file))).unwrap();
		assert_eq!(content, Bytes::from("s3cret"));
	}

	#[tokio::test]
	async fn a_change_after_the_parse_read_is_published() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("root.pem");
		fs_err::write(&file, "old").unwrap();
		let resource = normalize_resource(ResourceRef::File(file.clone())).unwrap();
		let manager = ResourceManager::new(test_client()).unwrap();
		let resources = ResourceFetcher::managed(manager.clone());
		let mut changes = manager.subscribe_changes();

		scoped(&resources, || async {
			let content = with_parse_fetcher(&resources, || {
				futures::executor::block_on(parse_fetcher().fetch(ResourceRef::File(file.clone())))
			})?;
			assert_eq!(content, Bytes::from("old"));
			// The rest of the computation runs after the parse read.
			fs_err::write(&file, "new").unwrap();
			tokio::time::sleep(Duration::from_millis(500)).await;
			Ok(())
		})
		.await
		.unwrap();

		tokio::time::timeout(Duration::from_secs(10), async {
			loop {
				if manager.cached(&resource) == Some(Bytes::from("new")) {
					return;
				}
				changes.changed().await.unwrap();
			}
		})
		.await
		.expect("a change made after the parse read reaches the cache and is published");
	}
}
