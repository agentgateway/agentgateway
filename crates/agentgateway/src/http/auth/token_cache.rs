use std::fmt;
use std::future::Future;
use std::time::SystemTime;

use secrecy::SecretString;

use crate::crypto::digest::Sha256;
use crate::http::expiring_cache::{ExpiringCache, Fetch};

/// Bounded in-memory store of issued tokens. Each producer decides how long its tokens may
/// be reused; the store only enforces that deadline.
#[derive(Clone)]
pub(super) struct TokenCache {
	entries: ExpiringCache<TokenCacheKey, SecretString>,
}

/// A freshly issued token and the last time it may be served from the cache. `None` returns
/// the token without storing it.
pub(super) struct CachedToken {
	pub(super) token: SecretString,
	pub(super) reuse_until: Option<SystemTime>,
}

impl TokenCache {
	pub(super) fn new(max_entries: usize) -> Self {
		Self {
			entries: ExpiringCache::new(max_entries),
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
	{
		self
			.entries
			.get_or_fetch(key, |kind| async move {
				let CachedToken { token, reuse_until } = fetch(kind).await?;
				let ttl = reuse_until
					.and_then(|reuse_until| reuse_until.duration_since(SystemTime::now()).ok())
					.filter(|ttl| !ttl.is_zero());
				Ok((token, ttl))
			})
			.await
	}
}

impl fmt::Debug for TokenCache {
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
