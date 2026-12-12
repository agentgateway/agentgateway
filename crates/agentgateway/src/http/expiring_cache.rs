use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use quick_cache::sync::{Cache, EntryAction, EntryResult};

// Caps TTLs so `Instant` arithmetic cannot overflow; effectively "never expires".
const MAX_TTL: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// Bounded cache of remotely fetched values, each with its own TTL.
/// Shortly before an entry expires, a single caller is elected to refresh it while
/// everyone else keeps getting the cached value.
pub struct ExpiringCache<K, V>(Arc<Cache<K, Entry<V>>>);

#[derive(Clone)]
struct Entry<V> {
	value: V,
	refresh_at: Instant,
	expires_at: Instant,
	refreshing: Arc<AtomicBool>,
}

#[derive(Debug)]
pub enum Lookup<V> {
	Hit(V),
	/// The entry is near expiry and this caller was elected to refresh it.
	Refresh,
	Expired,
	Vacant,
}

/// How long a fetched value is cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ttl {
	/// Refreshed by one elected caller shortly before expiry.
	Refreshable(Duration),
	/// Served until expiry, then fetched cold.
	Fixed(Duration),
}

/// Why [`ExpiringCache::get_or_fetch`] is calling its fetch closure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
	/// Nothing usable is cached.
	Cold,
	/// The cached value is still served, but this caller was elected to replace it.
	Refresh,
}

impl<V: Clone> Entry<V> {
	fn lookup(&self, now: Instant) -> Lookup<V> {
		if self.expires_at <= now {
			Lookup::Expired
		} else if now < self.refresh_at || self.refreshing.swap(true, Ordering::AcqRel) {
			Lookup::Hit(self.value.clone())
		} else {
			Lookup::Refresh
		}
	}
}

impl<K: Eq + Hash + Clone, V: Clone> ExpiringCache<K, V> {
	pub fn new(capacity: usize) -> Self {
		Self(Arc::new(Cache::new(capacity)))
	}

	pub fn capacity(&self) -> u64 {
		self.0.capacity()
	}

	pub fn lookup(&self, key: &K) -> Lookup<V> {
		let Some(entry) = self.0.get(key) else {
			return Lookup::Vacant;
		};
		let now = Instant::now();
		let lookup = entry.lookup(now);
		if matches!(lookup, Lookup::Expired) {
			self.0.remove_if(key, |entry| entry.expires_at <= now);
		}
		lookup
	}

	pub fn remove(&self, key: &K) {
		self.0.remove(key);
	}

	/// Removes every entry for which `f` returns false.
	pub fn retain(&self, f: impl Fn(&K, &V) -> bool) {
		self.0.retain(|key, entry| f(key, &entry.value));
	}

	pub fn insert(&self, key: K, value: V, ttl: Duration) {
		self.0.insert(key, new_entry(value, Ttl::Refreshable(ttl)));
	}

	/// Returns the cached value, or fetches it. Concurrent misses for the same key share
	/// one fetch. Each entry gets one refresh attempt: if it fails or is cancelled, the
	/// cached value is served until it expires, but never past that.
	/// `fetch` returns the value and how long to cache it, or `None` to not cache it.
	pub async fn get_or_fetch<F, Fut, E>(&self, key: K, fetch: F) -> Result<V, E>
	where
		F: FnOnce(Fetch) -> Fut,
		Fut: Future<Output = Result<(V, Option<Ttl>), E>>,
		E: fmt::Display,
	{
		// quick_cache may run the callback after waiting for another fetch, so read the
		// clock inside it.
		let guard = match self
			.0
			.entry_async(&key, |_, entry| match entry.lookup(Instant::now()) {
				Lookup::Hit(value) => EntryAction::Retain(Ok(value)),
				Lookup::Refresh => EntryAction::Retain(Err(entry.clone())),
				Lookup::Expired | Lookup::Vacant => EntryAction::ReplaceWithGuard,
			})
			.await
		{
			EntryResult::Retained(Ok(value)) => return Ok(value),
			EntryResult::Retained(Err(elected)) => return self.refresh(key, elected, fetch).await,
			EntryResult::Vacant(guard) | EntryResult::Replaced(guard, _) => guard,
			EntryResult::Removed(_, _) | EntryResult::Timeout => unreachable!(),
		};
		let (value, ttl) = fetch(Fetch::Cold).await?;
		if let Some(ttl) = ttl {
			let _ = guard.insert(new_entry(value.clone(), ttl));
		}
		Ok(value)
	}

	async fn refresh<F, Fut, E>(&self, key: K, elected: Entry<V>, fetch: F) -> Result<V, E>
	where
		F: FnOnce(Fetch) -> Fut,
		Fut: Future<Output = Result<(V, Option<Ttl>), E>>,
		E: fmt::Display,
	{
		match fetch(Fetch::Refresh).await {
			Ok((value, ttl)) => {
				if let Some(ttl) = ttl {
					self.replace_elected(&key, &elected, new_entry(value.clone(), ttl));
				}
				Ok(value)
			},
			Err(e) if Instant::now() < elected.expires_at => {
				tracing::debug!("refresh failed, serving cached value: {e}");
				Ok(elected.value)
			},
			Err(e) => Err(e),
		}
	}

	/// Stores a refreshed entry unless the entry that elected the refresh has since been
	/// replaced. A zero timeout skips, rather than waits for, a concurrent cold fetch.
	fn replace_elected(&self, key: &K, elected: &Entry<V>, refreshed: Entry<V>) {
		let mut refreshed = Some(refreshed);
		let result = self.0.entry(key, Some(Duration::ZERO), |_, current| {
			if Arc::ptr_eq(&current.refreshing, &elected.refreshing) {
				*current = refreshed.take().expect("callback runs at most once");
			}
			EntryAction::Retain(())
		});
		match result {
			EntryResult::Vacant(guard) => {
				let refreshed = refreshed.expect("callback does not run for a vacant key");
				let _ = guard.insert(refreshed);
			},
			EntryResult::Retained(()) | EntryResult::Timeout => {},
			EntryResult::Replaced(_, _) | EntryResult::Removed(_, _) => unreachable!(),
		}
	}
}

fn new_entry<V>(value: V, ttl: Ttl) -> Entry<V> {
	let (ttl, refresh_window) = match ttl {
		Ttl::Refreshable(ttl) => {
			let ttl = ttl.min(MAX_TTL);
			(ttl, refresh_window(ttl))
		},
		Ttl::Fixed(ttl) => (ttl.min(MAX_TTL), Duration::ZERO),
	};
	let now = Instant::now();
	Entry {
		value,
		refresh_at: now + ttl - refresh_window,
		expires_at: now + ttl,
		refreshing: Arc::new(AtomicBool::new(false)),
	}
}

fn refresh_window(ttl: Duration) -> Duration {
	std::cmp::min(ttl / 10, Duration::from_secs(5))
}

impl<K, V> Clone for ExpiringCache<K, V> {
	fn clone(&self) -> Self {
		Self(self.0.clone())
	}
}

impl<K, V> fmt::Debug for ExpiringCache<K, V> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("ExpiringCache")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	// Inserts an entry already inside its refresh window.
	fn refreshable(cache: &ExpiringCache<&'static str, i32>, value: i32) {
		let now = Instant::now();
		cache.0.insert(
			"k",
			Entry {
				value,
				refresh_at: now,
				expires_at: now + Duration::from_secs(60),
				refreshing: Arc::new(AtomicBool::new(false)),
			},
		);
	}

	#[test]
	fn lookup_elects_one_refresher() {
		let cache = ExpiringCache::new(8);
		refreshable(&cache, 1);
		assert!(matches!(cache.lookup(&"k"), Lookup::Refresh));
		assert!(matches!(cache.lookup(&"k"), Lookup::Hit(1)));

		cache.insert("k", 2, Duration::ZERO);
		assert!(matches!(cache.lookup(&"k"), Lookup::Expired));
		assert!(matches!(cache.lookup(&"k"), Lookup::Vacant));
	}

	#[test]
	fn fixed_entry_is_never_refreshed() {
		let refreshable = new_entry(1, Ttl::Refreshable(Duration::from_secs(60)));
		let fixed = new_entry(1, Ttl::Fixed(Duration::from_secs(60)));
		let near_expiry = fixed.expires_at - Duration::from_millis(1);
		assert!(matches!(refreshable.lookup(near_expiry), Lookup::Refresh));
		assert!(matches!(fixed.lookup(near_expiry), Lookup::Hit(1)));
		assert!(matches!(fixed.lookup(fixed.expires_at), Lookup::Expired));
	}

	#[tokio::test]
	async fn fetch_reports_cold_and_refresh() {
		let cache = ExpiringCache::new(8);
		let mut seen = vec![];
		cache
			.get_or_fetch("k", |fetch| {
				seen.push(fetch);
				async { Ok::<_, &str>((1, None)) }
			})
			.await
			.unwrap();
		refreshable(&cache, 1);
		cache
			.get_or_fetch("k", |fetch| {
				seen.push(fetch);
				async { Ok::<_, &str>((2, None)) }
			})
			.await
			.unwrap();
		assert_eq!(seen, [Fetch::Cold, Fetch::Refresh]);
	}

	#[tokio::test]
	async fn failed_refresh_serves_cached_value() {
		let cache = ExpiringCache::new(8);
		refreshable(&cache, 1);
		let v = cache
			.get_or_fetch("k", |_| async { Err::<(i32, _), _>("down") })
			.await;
		assert_eq!(v, Ok(1));
		// The election stays taken, so no further refresh is attempted before expiry.
		let v = cache
			.get_or_fetch("k", |_| async { panic!("unexpected refresh") })
			.await;
		assert_eq!(v, Ok::<_, &str>(1));
	}

	#[tokio::test]
	async fn failed_refresh_after_expiry_returns_error() {
		let cache = ExpiringCache::new(8);
		let now = Instant::now();
		cache.0.insert(
			"k",
			Entry {
				value: 1,
				refresh_at: now,
				expires_at: now + Duration::from_millis(20),
				refreshing: Arc::new(AtomicBool::new(false)),
			},
		);
		let v = cache
			.get_or_fetch("k", |_| async {
				tokio::time::sleep(Duration::from_millis(50)).await;
				Err::<(i32, _), _>("down")
			})
			.await;
		assert_eq!(v, Err("down"));
	}

	#[tokio::test]
	async fn cancelled_refresh_serves_cached_value() {
		let cache = ExpiringCache::new(8);
		refreshable(&cache, 1);
		let cancelled = tokio::time::timeout(
			Duration::from_millis(10),
			cache.get_or_fetch("k", |_| std::future::pending::<Result<(i32, _), &str>>()),
		)
		.await;
		assert!(cancelled.is_err());
		let v = cache
			.get_or_fetch("k", |_| async { panic!("unexpected refresh") })
			.await;
		assert_eq!(v, Ok::<_, &str>(1));
	}

	#[tokio::test]
	async fn late_refresh_keeps_newer_entry() {
		let cache = ExpiringCache::new(8);
		refreshable(&cache, 1);
		let (release, released) = tokio::sync::oneshot::channel::<()>();
		let refresh = cache.get_or_fetch("k", |_| async {
			released.await.unwrap();
			Ok::<_, &str>((2, Some(Ttl::Refreshable(Duration::from_secs(60)))))
		});
		let newer = async {
			cache.insert("k", 3, Duration::from_secs(60));
			release.send(()).unwrap();
		};
		let (v, ()) = tokio::join!(refresh, newer);
		assert_eq!(v, Ok(2));
		assert!(matches!(cache.lookup(&"k"), Lookup::Hit(3)));
	}

	#[tokio::test]
	async fn late_refresh_fills_vacant_slot() {
		let cache = ExpiringCache::new(8);
		refreshable(&cache, 1);
		let (release, released) = tokio::sync::oneshot::channel::<()>();
		let refresh = cache.get_or_fetch("k", |_| async {
			released.await.unwrap();
			Ok::<_, &str>((2, Some(Ttl::Refreshable(Duration::from_secs(60)))))
		});
		let evict = async {
			cache.remove(&"k");
			release.send(()).unwrap();
		};
		let (v, ()) = tokio::join!(refresh, evict);
		assert_eq!(v, Ok(2));
		assert!(matches!(cache.lookup(&"k"), Lookup::Hit(2)));
	}

	#[tokio::test]
	async fn waiter_checks_expiry_after_waiting() {
		let cache = ExpiringCache::new(8);
		let first = cache.get_or_fetch("k", |_| async {
			tokio::time::sleep(Duration::from_millis(50)).await;
			Ok::<_, &str>((1, Some(Ttl::Refreshable(Duration::ZERO))))
		});
		let waiter = async {
			tokio::time::sleep(Duration::from_millis(10)).await;
			cache
				.get_or_fetch("k", |_| async { Ok::<_, &str>((2, None)) })
				.await
		};
		let (first, waiter) = tokio::join!(first, waiter);
		assert_eq!(first, Ok(1));
		assert_eq!(waiter, Ok(2));
	}
}
