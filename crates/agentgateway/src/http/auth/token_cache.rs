use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use secrecy::SecretString;

use crate::crypto::digest::Sha256;
use crate::http::expiring_cache::{ExpiringCache, Fetch, Ttl};

/// Bounded in-memory store of issued tokens. Each producer decides how long its tokens may
/// be reused; the store only enforces that deadline. With a rejection TTL, rejections that
/// `N` classifies are also stored, so a burst of requests makes one endpoint call.
#[derive(Clone)]
pub(super) struct TokenCache<N = Infallible> {
	entries: ExpiringCache<TokenCacheKey, Result<SecretString, N>>,
	rejection_ttl: Option<Duration>,
}

/// A token endpoint rejection that may be served from the cache.
pub(super) trait CachedRejection<E>: Clone {
	/// The cacheable form of `error`, or `None` to return it without caching.
	fn classify(error: &E) -> Option<Self>;
	/// The error returned to callers that find the rejection in the cache.
	fn into_error(self) -> E;
}

impl<E> CachedRejection<E> for Infallible {
	fn classify(_: &E) -> Option<Self> {
		None
	}

	fn into_error(self) -> E {
		match self {}
	}
}

/// A freshly issued token and the last time it may be served from the cache. `None` returns
/// the token without storing it.
pub(super) struct CachedToken {
	pub(super) token: SecretString,
	pub(super) reuse_until: Option<SystemTime>,
}

impl<N: Clone> TokenCache<N> {
	/// A zero or missing `rejection_ttl` stores no rejections.
	pub(super) fn new(max_entries: usize, rejection_ttl: Option<Duration>) -> Self {
		Self {
			entries: ExpiringCache::new(max_entries),
			rejection_ttl: rejection_ttl.filter(|ttl| !ttl.is_zero()),
		}
	}

	pub(super) async fn get_or_insert_with<F, Fut, E>(
		&self,
		key: TokenCacheKey,
		fetch: F,
	) -> Result<SecretString, E>
	where
		F: FnOnce(Fetch) -> Fut,
		Fut: Future<Output = Result<CachedToken, E>>,
		E: fmt::Display,
		N: CachedRejection<E>,
	{
		// The caller that made the rejected call gets the endpoint's own error; callers that
		// find the stored rejection get `N::into_error`.
		let mut rejected = None;
		let cached = self
			.entries
			.get_or_fetch(key, |kind| {
				let rejected = &mut rejected;
				async move {
					let error = match fetch(kind).await {
						Ok(CachedToken { token, reuse_until }) => {
							let ttl = reuse_until
								.and_then(|reuse_until| reuse_until.duration_since(SystemTime::now()).ok())
								.filter(|ttl| !ttl.is_zero());
							return Ok((Ok(token), ttl.map(Ttl::Refreshable)));
						},
						Err(error) => error,
					};
					// A failed refresh keeps serving the cached token, so only a cold fetch
					// stores a rejection.
					match (kind, self.rejection_ttl, N::classify(&error)) {
						(Fetch::Cold, Some(ttl), Some(rejection)) => {
							*rejected = Some(error);
							Ok((Err(rejection), Some(Ttl::Fixed(ttl))))
						},
						_ => Err(error),
					}
				}
			})
			.await?;
		cached.map_err(|rejection| rejected.unwrap_or_else(|| rejection.into_error()))
	}
}

impl<N> fmt::Debug for TokenCache<N> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("TokenCache")
	}
}

/// SHA-256 digest of everything that selects a token. Keyed by digest so raw credentials are
/// never retained as cache keys.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct TokenCacheKey([u8; 32]);

/// Builds a [`TokenCacheKey`]. Every value is length-prefixed and every list and optional
/// value is marked, so different inputs cannot produce the same byte stream.
pub(super) struct TokenCacheKeyDigest(Sha256);

impl TokenCacheKeyDigest {
	pub(super) fn new() -> Self {
		Self(Sha256::new())
	}

	pub(super) fn field(&mut self, bytes: impl AsRef<[u8]>) {
		let bytes = bytes.as_ref();
		self.0.update((bytes.len() as u64).to_le_bytes());
		self.0.update(bytes);
	}

	pub(super) fn fields(&mut self, fields: &[String]) {
		self.0.update((fields.len() as u64).to_le_bytes());
		for field in fields {
			self.field(field);
		}
	}

	pub(super) fn params(&mut self, params: &[(String, String)]) {
		self.0.update((params.len() as u64).to_le_bytes());
		for (key, value) in params {
			self.field(key);
			self.field(value);
		}
	}

	pub(super) fn optional<T>(&mut self, value: Option<T>, write: impl FnOnce(&mut Self, T)) {
		match value {
			None => self.0.update([0]),
			Some(value) => {
				self.0.update([1]);
				write(self, value);
			},
		}
	}

	pub(super) fn finish(self) -> TokenCacheKey {
		TokenCacheKey(self.0.finalize())
	}
}

/// Tokens stop being reused this long before they expire.
const REUSE_MARGIN: Duration = Duration::from_secs(15);

/// How long before expiry a token with `lifetime` stops being reused. Short-lived tokens use
/// half their lifetime, so they are still reused.
pub(super) fn reuse_margin(lifetime: Duration) -> Duration {
	REUSE_MARGIN.min(lifetime / 2)
}
