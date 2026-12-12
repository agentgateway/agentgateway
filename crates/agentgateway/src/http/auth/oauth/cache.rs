use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use secrecy::{ExposeSecret, SecretString};

use super::transport::TokenEndpointResponse;
use super::{TokenGrantInput, TokenRequestInput, TypedToken};
use crate::crypto::digest::Sha256;
use crate::http::expiring_cache::ExpiringCache;

pub(super) const DEFAULT_CACHE_CAPACITY: usize = 8192;
pub(super) const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);

// Avoid caching tokens near expiry
const CACHE_SAFETY_MARGIN: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(super) struct InMemoryTokenCache {
	entries: ExpiringCache<TokenCacheKey, SecretString>,
	default_ttl: Duration,
}

impl InMemoryTokenCache {
	pub(super) fn new(max_entries: usize, default_ttl: Duration) -> Self {
		Self {
			entries: ExpiringCache::new(max_entries),
			default_ttl,
		}
	}

	/// `cache_context` holds request shape that varies within this cache; policy caches,
	/// which have one fixed shape, pass none.
	pub(super) async fn get_or_insert_with<F, Fut, E>(
		&self,
		input: &TokenRequestInput,
		cache_context: &[String],
		fetch: F,
	) -> Result<SecretString, E>
	where
		F: FnOnce() -> Fut,
		Fut: Future<Output = Result<TokenEndpointResponse, E>>,
		E: fmt::Display,
	{
		self
			.entries
			.get_or_fetch(TokenCacheKey::new(input, cache_context), || async {
				let TokenEndpointResponse {
					access_token,
					expires_in,
				} = fetch().await?;
				let ttl = cache_expiry(expires_in, input.not_after, self.default_ttl)
					.and_then(|expires_at| expires_at.duration_since(SystemTime::now()).ok())
					.and_then(|ttl| ttl.checked_sub(CACHE_SAFETY_MARGIN));
				Ok::<_, E>((access_token, ttl))
			})
			.await
	}
}

impl Default for InMemoryTokenCache {
	fn default() -> Self {
		Self::new(DEFAULT_CACHE_CAPACITY, DEFAULT_CACHE_TTL)
	}
}

impl fmt::Debug for InMemoryTokenCache {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("InMemoryTokenCache")
	}
}

/// SHA-256 digest of the per-request exchange inputs. Keyed by digest so the raw
/// bearer credential is never retained as a cache key.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct TokenCacheKey([u8; 32]);

impl TokenCacheKey {
	#[deny(unused_variables)]
	fn new(input: &TokenRequestInput, cache_context: &[String]) -> Self {
		let mut digest = CacheKeyDigest::new();

		// `not_after` is derived from the credential, which is already part of the key.
		let TokenRequestInput {
			grant,
			extra_params,
			not_after: _,
		} = input;

		match grant {
			TokenGrantInput::ClientCredentials => digest.field("client_credentials"),
			TokenGrantInput::TokenExchange {
				subject,
				actor,
				chained_extra_params,
			} => {
				digest.field("token_exchange");
				digest.token(subject);
				digest.optional(actor.as_ref(), CacheKeyDigest::token);
				digest.params(chained_extra_params);
			},
			TokenGrantInput::JwtBearer { assertion } => {
				digest.field("jwt_bearer");
				digest.field(assertion.expose_secret());
			},
		}
		digest.params(extra_params);
		digest.fields(cache_context);

		digest.finish()
	}
}

struct CacheKeyDigest(Sha256);

impl CacheKeyDigest {
	fn new() -> Self {
		Self(Sha256::new())
	}

	fn field(&mut self, bytes: impl AsRef<[u8]>) {
		let bytes = bytes.as_ref();
		self.0.update((bytes.len() as u64).to_le_bytes());
		self.0.update(bytes);
	}

	#[deny(unused_variables)]
	fn token(&mut self, token: &TypedToken) {
		let TypedToken { token, token_type } = token;
		self.field(token.expose_secret());
		self.field(token_type.as_str());
	}

	fn params(&mut self, params: &[(String, String)]) {
		self.0.update((params.len() as u64).to_le_bytes());
		for (key, value) in params {
			self.field(key);
			self.field(value);
		}
	}

	fn fields(&mut self, fields: &[String]) {
		self.0.update((fields.len() as u64).to_le_bytes());
		for field in fields {
			self.field(field);
		}
	}

	fn optional<T>(&mut self, value: Option<T>, write: impl FnOnce(&mut Self, T)) {
		match value {
			None => self.0.update([0]),
			Some(value) => {
				self.0.update([1]);
				write(self, value);
			},
		}
	}

	fn finish(self) -> TokenCacheKey {
		TokenCacheKey(self.0.finalize())
	}
}

fn cache_expiry(
	expires_in: Option<u64>,
	not_after: Option<SystemTime>,
	default_ttl: Duration,
) -> Option<SystemTime> {
	let now = SystemTime::now();
	let mut expires_at = now.checked_add(expires_in.map_or(default_ttl, Duration::from_secs))?;
	if let Some(not_after) = not_after {
		expires_at = expires_at.min(not_after);
	}
	is_fresh(expires_at, now).then_some(expires_at)
}

fn is_fresh(expires_at: SystemTime, now: SystemTime) -> bool {
	expires_at
		.duration_since(now)
		.is_ok_and(|remaining| remaining > CACHE_SAFETY_MARGIN)
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
