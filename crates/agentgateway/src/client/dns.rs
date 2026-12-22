use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use arc_swap::ArcSwapOption;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{ResolverConfig, ResolverOpts};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::{DnsError, NetError};
use hickory_resolver::proto::op::Message;
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::proto::rr::{Name, RecordType};

use crate::*;

const MINIMUM_TTL: Duration = Duration::from_secs(5);
const ERROR_BACKOFF_MAX: Duration = Duration::from_secs(5);
const ERROR_BACKOFF_BASE: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct CircularBuffer<T> {
	data: Box<[T]>,
	index: AtomicUsize,
}

impl<T> CircularBuffer<T> {
	fn new(items: Box<[T]>) -> Self {
		Self {
			data: items,
			index: AtomicUsize::new(0),
		}
	}
}

impl<T: Copy> CircularBuffer<T> {
	fn get_and_advance(&self) -> Option<T> {
		if self.data.is_empty() {
			return None;
		}
		let current = self.index.fetch_add(1, Ordering::Relaxed);
		Some(self.data[current % self.data.len()])
	}
}

#[derive(Debug, Clone)]
pub struct CachedResolver {
	dns: Arc<Resolver>,
	entries: Arc<Mutex<HashMap<Strng, Arc<CacheEntry>>>>,
	max_ttl: Option<Duration>,
}

#[derive(Debug)]
pub struct CacheEntry {
	// active keeps track of whether we have fetched this since the last fetch
	active: AtomicBool,
	entries: ArcSwapOption<CircularBuffer<IpAddr>>,
	// Most recent lookup failure, reported to callers when no IPs are available.
	last_error: ArcSwapOption<NetError>,
	notify: tokio::sync::Notify,
	background_task: ArcSwapOption<tokio::task::JoinHandle<()>>,
}

impl CacheEntry {
	async fn background(
		&self,
		name: Strng,
		resolver: Arc<Resolver>,
		cache: Arc<Mutex<HashMap<Strng, Arc<CacheEntry>>>>,
		max_ttl: Option<Duration>,
	) {
		self.active.store(true, Ordering::Relaxed);

		let mut backoff = ERROR_BACKOFF_BASE;

		loop {
			// Mark this is inactive, so we can see if there are any request before the next refresh timer.
			let was_active = self.active.swap(false, Ordering::Relaxed);
			if !was_active {
				// We are done; no one requested this.
				// Remove the cache entry if there is one.
				if let Ok(mut cache) = cache.lock() {
					cache.remove(&name);
				}
				return;
			}
			let next_refresh = match resolver.resolve(name.as_str()).await {
				Ok((ips, expiry)) => {
					let cb = CircularBuffer::new(ips);
					self.entries.store(Some(Arc::new(cb)));
					self.last_error.store(None);
					// reset backoff on success
					backoff = ERROR_BACKOFF_BASE;
					let now = Instant::now();
					let expiry = expiry.max(now + MINIMUM_TTL);
					max_ttl.map_or(expiry, |m| expiry.min(now + m))
				},
				Err(e) => {
					self.last_error.store(Some(Arc::new(e.clone())));
					if self.entries.load().is_none() {
						let cb = CircularBuffer::new(Default::default());
						self.entries.store(Some(Arc::new(cb)));
					}
					// If we got an error, retain the last successful state when one exists.
					debug!("resolution failed: {e:?}");

					backoff = std::cmp::min(backoff * 2, ERROR_BACKOFF_MAX);
					Instant::now() + backoff
				},
			};
			// NB: this will run even on error, so the first fetch for a failed response will hit this and
			// not block
			self.notify.notify_waiters();
			tokio::time::sleep_until(next_refresh.into()).await;
		}
	}

	pub async fn next(&self) -> Option<IpAddr> {
		// Mark as active
		self.active.store(true, Ordering::Relaxed);
		// Is there an entry right now? If so return it.
		let notify = self.notify.notified();
		if let Some(entry) = self.entries.load().as_ref() {
			return entry.get_and_advance();
		}
		// Wait until a change happens
		notify.await;
		// Now attempt to load or return None if there is nothing available
		self
			.entries
			.load()
			.as_ref()
			.and_then(|cb| cb.get_and_advance())
	}
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum Resolver {
	Real(TokioResolver),
	#[cfg(test)]
	Mock(Arc<tests::Mock>),
}

impl Resolver {
	async fn resolve(&self, host: &str) -> Result<(Box<[IpAddr]>, Instant), NetError> {
		match self {
			Resolver::Real(resolver) => resolver.lookup_ip(host).await.map(|lookup| {
				let expiry = lookup.valid_until();
				let ips = lookup.iter().collect::<Box<_>>();
				(ips, expiry)
			}),
			#[cfg(test)]
			Resolver::Mock(resolver) => resolver.resolve(host).await,
		}
	}
}

impl CachedResolver {
	pub fn new(config: ResolverConfig, mut opts: ResolverOpts, max_ttl: Option<Duration>) -> Self {
		// CachedResolver handles caching and refreshes, including retry backoff for failed lookups.
		opts.cache_size = 0;
		// always consult the system's /etc/hosts file when resolving hostnames
		opts.use_hosts_file = hickory_resolver::config::ResolveHosts::Always;
		let mut rb =
			hickory_resolver::Resolver::builder_with_config(config, TokioRuntimeProvider::default());
		*rb.options_mut() = opts;
		let dns_resolver = rb.build().expect("dns resolver config should be valid");
		CachedResolver {
			entries: Arc::new(Mutex::new(HashMap::new())),
			dns: Arc::new(Resolver::Real(dns_resolver)),
			max_ttl,
		}
	}

	pub async fn resolve(&self, name: Strng) -> anyhow::Result<IpAddr> {
		if self.max_ttl == Some(Duration::ZERO) {
			let (ips, _) = self
				.dns
				.resolve(name.as_str())
				.await
				.map_err(|e| describe_error(&e))?;
			return ips.first().copied().ok_or_else(|| anyhow!("no ip"));
		}
		// Check if we already have an entry
		let entry = {
			let mut cache = self.entries.lock().unwrap();
			let existing_entry = cache.get(&name).cloned();
			if let Some(entry) = existing_entry {
				// Mark as active and return next IP
				entry.active.store(true, Ordering::Relaxed);
				entry
			} else {
				let entry = Arc::new(CacheEntry {
					active: AtomicBool::new(false),
					entries: Default::default(),
					last_error: Default::default(),
					notify: Default::default(),
					background_task: Default::default(),
				});

				cache.insert(name.clone(), entry.clone());
				// Start background task
				let bg_entry = entry.clone();
				let dns = self.dns.clone();
				let cache = self.entries.clone();
				let max_ttl = self.max_ttl;
				let handle = tokio::task::spawn(async move {
					bg_entry.background(name, dns, cache, max_ttl).await;
				});
				entry.background_task.store(Some(Arc::new(handle)));

				entry
			}
		};

		// Return next IP
		entry
			.next()
			.await
			.ok_or_else(|| match entry.last_error.load_full() {
				Some(e) => describe_error(&e),
				None => anyhow!("no ip"),
			})
	}

	pub async fn lookup(&self, name: Name, record_type: RecordType) -> Result<Message, NetError> {
		match self.dns.as_ref() {
			Resolver::Real(resolver) => resolver.lookup(name, record_type).await.map(Into::into),
			#[cfg(test)]
			Resolver::Mock(_) => Err(NetError::from(std::io::Error::new(
				std::io::ErrorKind::Unsupported,
				"raw DNS lookup is unavailable for this resolver",
			))),
		}
	}
}

/// NXDOMAIN otherwise prints as a debug dump of the last search-domain query.
fn describe_error(e: &NetError) -> anyhow::Error {
	match e {
		NetError::Dns(DnsError::NoRecordsFound(no_records))
			if no_records.response_code == ResponseCode::NXDomain =>
		{
			anyhow!("no such host")
		},
		e => anyhow::Error::new(e.clone()),
	}
}

#[cfg(test)]
#[path = "dns_tests.rs"]
mod tests;
