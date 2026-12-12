use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use secrecy::{ExposeSecret, SecretString};

use super::transport::{TokenEndpointResponse, TokenRequestSpec};
use super::{TokenGrantInput, TokenRequestInput, TypedToken};
use crate::http::auth::token_cache::{
	CachedRejection, CachedToken, TokenCache, TokenCacheKey, TokenCacheKeyDigest,
};
use crate::http::expiring_cache::Fetch;
use crate::telemetry::metrics::{
	Metrics, OAuthGrant, OAuthTokenCacheLookup, OAuthTokenCacheLookupLabels,
	OAuthTokenCacheSkipLabels, OAuthTokenCacheSkipReason,
};

pub(super) const DEFAULT_CACHE_CAPACITY: usize = 8192;
pub(super) const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);

/// Longest time an endpoint-issued token is reused, however long the endpoint says it lasts.
const MAX_ENDPOINT_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// Tokens stop being reused this long before they expire. Short-lived tokens use half their
/// lifetime instead, so they are still reused.
const ENDPOINT_SAFETY_MARGIN: Duration = Duration::from_secs(15);
/// Issued tokens stop being reused this long before the incoming credential expires.
const SUBJECT_SAFETY_MARGIN: Duration = Duration::from_secs(15);

/// Token cache for one policy or client. `N` is the kind of endpoint rejection it may
/// store; the default stores none.
#[derive(Clone)]
pub(super) struct InMemoryTokenCache<N = Infallible> {
	tokens: TokenCache<N>,
	default_ttl: Duration,
}

impl InMemoryTokenCache {
	pub(super) fn new(max_entries: usize, default_ttl: Duration) -> Self {
		Self::with_rejections(max_entries, default_ttl, None)
	}
}

impl<N: Clone> InMemoryTokenCache<N> {
	/// A zero or missing `rejection_ttl` stores no rejections.
	pub(super) fn with_rejections(
		max_entries: usize,
		default_ttl: Duration,
		rejection_ttl: Option<Duration>,
	) -> Self {
		Self {
			tokens: TokenCache::new(max_entries, rejection_ttl),
			default_ttl,
		}
	}

	/// Looks up a token in a cache owned by one policy, whose configuration fixes the
	/// request shape.
	pub(super) async fn get_or_insert_with<F, Fut, E>(
		&self,
		input: &TokenRequestInput,
		metrics: &Metrics,
		fetch: F,
	) -> Result<SecretString, E>
	where
		F: FnOnce() -> Fut,
		Fut: Future<Output = Result<TokenEndpointResponse, E>>,
		E: fmt::Display,
		N: CachedRejection<E>,
	{
		self
			.get_or_insert_keyed(policy_key(input), input, metrics, fetch)
			.await
	}

	/// Looks up a token in a cache shared across request shapes, so the spec is part of
	/// the key.
	pub(super) async fn get_or_insert_with_spec<F, Fut, E>(
		&self,
		input: &TokenRequestInput,
		spec: &TokenRequestSpec<'_>,
		metrics: &Metrics,
		fetch: F,
	) -> Result<SecretString, E>
	where
		F: FnOnce() -> Fut,
		Fut: Future<Output = Result<TokenEndpointResponse, E>>,
		E: fmt::Display,
		N: CachedRejection<E>,
	{
		self
			.get_or_insert_keyed(shared_key(input, spec), input, metrics, fetch)
			.await
	}

	async fn get_or_insert_keyed<F, Fut, E>(
		&self,
		key: TokenCacheKey,
		input: &TokenRequestInput,
		metrics: &Metrics,
		fetch: F,
	) -> Result<SecretString, E>
	where
		F: FnOnce() -> Fut,
		Fut: Future<Output = Result<TokenEndpointResponse, E>>,
		E: fmt::Display,
		N: CachedRejection<E>,
	{
		let grant = input.grant.metric_label();
		let mut lookup = OAuthTokenCacheLookup::hit;
		let token = self
			.tokens
			.get_or_insert_with(key, |kind| {
				lookup = match kind {
					Fetch::Cold => OAuthTokenCacheLookup::miss,
					Fetch::Refresh => OAuthTokenCacheLookup::refresh,
				};
				async move {
					let TokenEndpointResponse {
						access_token,
						expires_in,
					} = fetch().await?;
					let reuse_until = reuse_until(
						expires_in,
						input.not_after,
						self.default_ttl,
						SystemTime::now(),
					)
					.inspect_err(|&reason| {
						metrics
							.oauth_token_cache_skips
							.get_or_create(&OAuthTokenCacheSkipLabels { grant, reason })
							.inc();
					})
					.ok();
					Ok(CachedToken {
						token: access_token,
						reuse_until,
					})
				}
			})
			.await;
		// Only a stored rejection fails without calling the endpoint.
		if lookup == OAuthTokenCacheLookup::hit && token.is_err() {
			lookup = OAuthTokenCacheLookup::negative_hit;
		}
		record_lookup(metrics, grant, lookup);
		token
	}
}

impl<N: Clone> Default for InMemoryTokenCache<N> {
	fn default() -> Self {
		Self::with_rejections(DEFAULT_CACHE_CAPACITY, DEFAULT_CACHE_TTL, None)
	}
}

impl<N> fmt::Debug for InMemoryTokenCache<N> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("InMemoryTokenCache")
	}
}

pub(super) fn record_lookup(metrics: &Metrics, grant: OAuthGrant, result: OAuthTokenCacheLookup) {
	metrics
		.oauth_token_cache_lookups
		.get_or_create(&OAuthTokenCacheLookupLabels { grant, result })
		.inc();
}

fn policy_key(input: &TokenRequestInput) -> TokenCacheKey {
	let mut digest = TokenCacheKeyDigest::new();
	write_input(&mut digest, input);
	digest.finish()
}

fn shared_key(input: &TokenRequestInput, spec: &TokenRequestSpec<'_>) -> TokenCacheKey {
	let mut digest = TokenCacheKeyDigest::new();
	write_input(&mut digest, input);
	spec.write_cache_key(&mut digest);
	digest.finish()
}

#[deny(unused_variables)]
fn write_input(digest: &mut TokenCacheKeyDigest, input: &TokenRequestInput) {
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
			write_token(digest, subject);
			digest.optional(actor.as_ref(), write_token);
			digest.params(chained_extra_params);
		},
		TokenGrantInput::JwtBearer { assertion } => {
			digest.field("jwt_bearer");
			digest.field(assertion.expose_secret());
		},
	}
	digest.params(extra_params);
}

#[deny(unused_variables)]
fn write_token(digest: &mut TokenCacheKeyDigest, token: &TypedToken) {
	let TypedToken { token, token_type } = token;
	digest.field(token.expose_secret());
	digest.field(token_type.as_str());
}

/// The last time an issued token may be reused: before both the token and the incoming
/// credential get close to expiry. An error says why that leaves nothing to reuse.
fn reuse_until(
	expires_in: Option<u64>,
	not_after: Option<SystemTime>,
	default_ttl: Duration,
	now: SystemTime,
) -> Result<SystemTime, OAuthTokenCacheSkipReason> {
	let lifetime = expires_in
		.map_or(default_ttl, Duration::from_secs)
		.min(MAX_ENDPOINT_LIFETIME);
	if lifetime.is_zero() {
		return Err(OAuthTokenCacheSkipReason::token_expired);
	}
	let token_reuse_until = now + (lifetime - ENDPOINT_SAFETY_MARGIN.min(lifetime / 2));
	let Some(not_after) = not_after else {
		return Ok(token_reuse_until);
	};
	match not_after.checked_sub(SUBJECT_SAFETY_MARGIN) {
		Some(subject_reuse_until) if subject_reuse_until > now => {
			Ok(token_reuse_until.min(subject_reuse_until))
		},
		_ => Err(OAuthTokenCacheSkipReason::subject_near_expiry),
	}
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
