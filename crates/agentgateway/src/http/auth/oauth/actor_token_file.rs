use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use secrecy::SecretString;
use tokio::sync::watch;
use tracing::warn;

use crate::resource_manager::FileAccess;

pub(super) const ACTOR_TOKEN_FILE_MAX_AGE: Duration = Duration::from_secs(5);
pub(super) const ACTOR_TOKEN_FILE_READ_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const ACTOR_TOKEN_FILE_MAX_BYTES: u64 = 64 * 1024;
/// A read still running after this many read timeouts is treated as stuck (for
/// example on a hung filesystem), and the next request may start one fresh read.
const ACTOR_TOKEN_FILE_STUCK_READ_TIMEOUTS: u32 = 10;
/// Most blocking reads of one file at any time: the stuck read and one fresh
/// read. While both are blocked no further read starts, so a hung filesystem
/// holds at most two blocking threads per file.
const ACTOR_TOKEN_FILE_MAX_READS_IN_FLIGHT: u32 = 2;

/// Production readers by normalized path. Every policy that names a file, in this
/// configuration or a later one, shares that file's reader, so the read cap holds
/// per file. Entries are weak: a reader lives while a policy or a running read
/// holds it, so a read still blocked after a reload keeps counting against the cap.
static SHARED_READERS: LazyLock<Mutex<HashMap<PathBuf, Weak<Reader>>>> =
	LazyLock::new(Default::default);

type ReadToken = dyn Fn(&Path) -> anyhow::Result<SecretString> + Send + Sync;

#[derive(Clone, serde::Serialize)]
pub struct ActorTokenFile {
	file: PathBuf,
	#[serde(skip)]
	reader: Arc<Reader>,
}

struct Reader {
	max_age: Duration,
	read_timeout: Duration,
	read: Box<ReadToken>,
	state: Mutex<State>,
	refreshed: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
	snapshot: Option<Snapshot>,
	/// Id of the successful read that produced the token in `snapshot`; an older
	/// read finishing late never replaces it, and a failed read never does.
	snapshot_read: u64,
	refreshing: Option<Refresh>,
	last_read: u64,
	/// Blocking reads started and not yet finished.
	reads_in_flight: u32,
}

struct Refresh {
	read: u64,
	started: Instant,
}

struct Snapshot {
	token: Option<SecretString>,
	checked_at: Instant,
}

impl fmt::Debug for ActorTokenFile {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ActorTokenFile")
			.field("file", &self.file)
			.finish_non_exhaustive()
	}
}

impl ActorTokenFile {
	pub(super) fn new(file: PathBuf) -> Self {
		let reader = shared_reader(&file, || {
			Reader::new(
				ACTOR_TOKEN_FILE_MAX_AGE,
				ACTOR_TOKEN_FILE_READ_TIMEOUT,
				production_read,
			)
		});
		Self { file, reader }
	}

	/// Like `new`, through the shared registry, with a test read function. The
	/// settings and read function are used only if no reader for the path is live.
	#[cfg(test)]
	pub(super) fn shared_with_reader(
		file: PathBuf,
		max_age: Duration,
		read_timeout: Duration,
		read: impl Fn(&Path) -> anyhow::Result<SecretString> + Send + Sync + 'static,
	) -> Self {
		let reader = shared_reader(&file, || Reader::new(max_age, read_timeout, read));
		Self { file, reader }
	}

	#[cfg(test)]
	pub(super) fn shares_reader_with(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.reader, &other.reader)
	}

	#[cfg(test)]
	pub(super) fn with_max_age(file: PathBuf, max_age: Duration) -> Self {
		Self::with_reader(
			file,
			max_age,
			ACTOR_TOKEN_FILE_READ_TIMEOUT,
			production_read,
		)
	}

	#[cfg(test)]
	pub(super) fn with_reader(
		file: PathBuf,
		max_age: Duration,
		read_timeout: Duration,
		read: impl Fn(&Path) -> anyhow::Result<SecretString> + Send + Sync + 'static,
	) -> Self {
		Self {
			file,
			reader: Arc::new(Reader::new(max_age, read_timeout, read)),
		}
	}

	#[cfg(test)]
	pub(super) fn path(&self) -> &Path {
		&self.file
	}

	pub(super) async fn token(&self) -> anyhow::Result<SecretString> {
		let mut refreshed = self.reader.refreshed.subscribe();
		let (last, read) = {
			let mut state = self.reader.state();
			let last = match state.snapshot.as_ref() {
				Some(snapshot) if snapshot.checked_at.elapsed() < self.reader.max_age => {
					return snapshot.token.clone().ok_or_else(|| self.unavailable());
				},
				Some(snapshot) => snapshot.token.clone(),
				None => None,
			};
			let stuck_after = self
				.reader
				.read_timeout
				.saturating_mul(ACTOR_TOKEN_FILE_STUCK_READ_TIMEOUTS);
			let room = state.reads_in_flight < ACTOR_TOKEN_FILE_MAX_READS_IN_FLIGHT;
			let started = match &state.refreshing {
				None => room,
				Some(refresh) if refresh.started.elapsed() >= stuck_after && room => {
					warn!(
						file = %self.file.display(),
						"oauth actor token file read is still blocked; starting a new read"
					);
					true
				},
				Some(_) => false,
			};
			let read = started.then(|| {
				state.reads_in_flight += 1;
				state.last_read += 1;
				state.refreshing = Some(Refresh {
					read: state.last_read,
					started: Instant::now(),
				});
				state.last_read
			});
			(last, read)
		};
		let started = read.is_some();
		if let Some(read) = read {
			let reader = self.reader.clone();
			let file = self.file.clone();
			tokio::task::spawn_blocking(move || reader.refresh(&file, read));
		}
		if let Some(last) = &last
			&& !started
		{
			return Ok(last.clone());
		}
		if tokio::time::timeout(self.reader.read_timeout, refreshed.changed())
			.await
			.is_err()
		{
			if started {
				warn!(
					file = %self.file.display(),
					timeout = ?self.reader.read_timeout,
					"oauth actor token file read did not finish in time"
				);
			}
			return last.ok_or_else(|| self.unavailable());
		}
		self
			.reader
			.state()
			.snapshot
			.as_ref()
			.and_then(|snapshot| snapshot.token.clone())
			.ok_or_else(|| self.unavailable())
	}

	fn unavailable(&self) -> anyhow::Error {
		anyhow!(
			"no oauth actor token available from file {}",
			self.file.display()
		)
	}
}

fn production_read(path: &Path) -> anyhow::Result<SecretString> {
	read_token(path, &crate::http::backendtls::file_access())
}

/// The registry key: the absolute path with `.` components and repeated
/// separators removed. `..` is kept, since it can follow a symlink, so two keys
/// are equal only when the paths name the same file.
fn normalized_path(file: &Path) -> PathBuf {
	std::path::absolute(file)
		.unwrap_or_else(|_| file.to_path_buf())
		.components()
		.collect()
}

fn shared_reader(file: &Path, make: impl FnOnce() -> Reader) -> Arc<Reader> {
	let key = normalized_path(file);
	let mut readers = SHARED_READERS
		.lock()
		.expect("actor token file registry lock poisoned");
	if let Some(reader) = readers.get(&key).and_then(Weak::upgrade) {
		return reader;
	}
	readers.retain(|_, reader| reader.strong_count() > 0);
	let reader = Arc::new(make());
	readers.insert(key, Arc::downgrade(&reader));
	reader
}

impl Reader {
	fn new(
		max_age: Duration,
		read_timeout: Duration,
		read: impl Fn(&Path) -> anyhow::Result<SecretString> + Send + Sync + 'static,
	) -> Self {
		Self {
			max_age,
			read_timeout,
			read: Box::new(read),
			state: Mutex::new(State::default()),
			refreshed: watch::Sender::new(0),
		}
	}

	fn state(&self) -> MutexGuard<'_, State> {
		self
			.state
			.lock()
			.expect("actor token file state lock poisoned")
	}

	fn refresh(&self, file: &Path, read: u64) {
		let result = (self.read)(file);
		{
			let mut state = self.state();
			state.reads_in_flight -= 1;
			match result {
				// Only a successful read publishes a token, and only if no later read has.
				Ok(token) if read > state.snapshot_read => {
					state.snapshot = Some(Snapshot {
						token: Some(token),
						checked_at: Instant::now(),
					});
					state.snapshot_read = read;
				},
				Ok(_) => {},
				// A failed read keeps whatever token is current when it finishes, which
				// may be newer than the one current when it started, and waits max_age
				// before the next read.
				Err(error) => {
					let current = state.snapshot.take().and_then(|snapshot| snapshot.token);
					if current.is_some() {
						warn!(
							file = %file.display(),
							error = format!("{error:#}"),
							"failed to refresh oauth actor token file; keeping the last token read"
						);
					} else {
						warn!(
							file = %file.display(),
							error = format!("{error:#}"),
							"failed to read oauth actor token file"
						);
					}
					state.snapshot = Some(Snapshot {
						token: current,
						checked_at: Instant::now(),
					});
				},
			}
			if state
				.refreshing
				.as_ref()
				.is_some_and(|refresh| refresh.read == read)
			{
				state.refreshing = None;
			}
		}
		self.refreshed.send_modify(|version| *version += 1);
	}
}

pub(super) fn read_token(file: &Path, file_access: &FileAccess) -> anyhow::Result<SecretString> {
	file_access.check(file)?;
	let handle = open_checked(file, file_access)?;
	let metadata = handle.metadata()?;
	if metadata.len() > ACTOR_TOKEN_FILE_MAX_BYTES {
		bail!(
			"actor token file {} is larger than {ACTOR_TOKEN_FILE_MAX_BYTES} bytes",
			file.display()
		);
	}
	let mut bytes = Vec::new();
	handle
		.take(ACTOR_TOKEN_FILE_MAX_BYTES + 1)
		.read_to_end(&mut bytes)
		.with_context(|| format!("read actor token file {}", file.display()))?;
	if bytes.len() as u64 > ACTOR_TOKEN_FILE_MAX_BYTES {
		bail!(
			"actor token file {} is larger than {ACTOR_TOKEN_FILE_MAX_BYTES} bytes",
			file.display()
		);
	}
	let contents = String::from_utf8(bytes)
		.ok()
		.with_context(|| format!("actor token file {} is not valid UTF-8", file.display()))?;
	let token = contents.trim();
	if token.is_empty() {
		bail!("actor token file {} is empty", file.display());
	}
	Ok(SecretString::from(token.to_string()))
}

/// Checks that the opened file is a regular file that has not been removed.
fn check_regular(file: &Path, metadata: &std::fs::Metadata) -> anyhow::Result<()> {
	if !metadata.is_file() {
		bail!("actor token file {} is not a regular file", file.display());
	}
	#[cfg(unix)]
	if std::os::unix::fs::MetadataExt::nlink(metadata) == 0 {
		bail!(
			"actor token file {} was removed while it was being opened",
			file.display()
		);
	}
	Ok(())
}

/// Opens the actor token file so that every check applies to the file that is
/// read. On Linux the path is first opened with O_PATH, which refers to the
/// inode without opening it, so a device swapped in after the path check is
/// never opened; the checks run on that reference and the same inode is then
/// opened for reading through /proc/self/fd.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn open_checked(file: &Path, file_access: &FileAccess) -> anyhow::Result<fs_err::File> {
	use std::os::fd::AsRawFd;
	use std::os::unix::fs::MetadataExt;

	use fs_err::os::unix::fs::OpenOptionsExt;

	let reference = fs_err::OpenOptions::new()
		.read(true)
		.custom_flags(libc::O_PATH | libc::O_CLOEXEC)
		.open(file)?;
	let fd_path = format!("/proc/self/fd/{}", reference.file().as_raw_fd());
	let resolved = fs_err::read_link(&fd_path)
		.with_context(|| format!("resolve opened actor token file {}", file.display()))?;
	let checked = reference.metadata()?;
	check_regular(file, &checked)?;
	file_access.check_resolved(file, &resolved)?;
	let handle = fs_err::OpenOptions::new()
		.read(true)
		.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
		.open(&fd_path)?;
	let opened = handle.metadata()?;
	if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
		bail!(
			"actor token file {} changed while it was being opened",
			file.display()
		);
	}
	Ok(handle)
}

/// Other unix systems have no O_PATH: the file is opened non-blocking (a FIFO
/// cannot hang the read), then its device and inode are compared with the
/// resolved path, so the checks apply to the file that was opened.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn open_checked(file: &Path, file_access: &FileAccess) -> anyhow::Result<fs_err::File> {
	use std::os::unix::fs::MetadataExt;

	use fs_err::os::unix::fs::OpenOptionsExt;

	let handle = fs_err::OpenOptions::new()
		.read(true)
		.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
		.open(file)?;
	let resolved = fs_err::canonicalize(file)?;
	let opened = handle.metadata()?;
	let current = fs_err::metadata(&resolved)?;
	if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
		bail!(
			"actor token file {} changed while it was being opened",
			file.display()
		);
	}
	check_regular(file, &opened)?;
	file_access.check_resolved(file, &resolved)?;
	Ok(handle)
}

/// Windows: the open handle is compared with the resolved path by file identity
/// (volume and file index), so the checks apply to the file that was opened.
#[cfg(not(unix))]
fn open_checked(file: &Path, file_access: &FileAccess) -> anyhow::Result<fs_err::File> {
	let handle = fs_err::File::open(file)?;
	let resolved = fs_err::canonicalize(file)?;
	let opened = same_file::Handle::from_file(handle.file().try_clone()?)?;
	if opened != same_file::Handle::from_path(&resolved)? {
		bail!(
			"actor token file {} changed while it was being opened",
			file.display()
		);
	}
	check_regular(file, &handle.metadata()?)?;
	file_access.check_resolved(file, &resolved)?;
	Ok(handle)
}
