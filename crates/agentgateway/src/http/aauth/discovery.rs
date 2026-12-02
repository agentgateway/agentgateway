//! Signing-key discovery: `{id}/.well-known/{dwk}` → `jwks_uri` → JWKS.
//!
//! The identifiers driving discovery come from the request, so every URL is checked before it
//! is fetched: https only (http only to loopback under `allowInsecureHttpIssuer`), no
//! private/link-local IP literals, and the JWKS must be same-origin with the identifier.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, FutureExt, Shared};
use jsonwebtoken::jwk::Jwk;
use quick_cache::sync::{Cache, EntryAction, EntryResult};
use serde::Deserialize;
use serde_json::Value;

use crate::http::Body;
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};

const JWKS_TTL: Duration = Duration::from_secs(300);
/// Failed fetches are cached briefly so a broken issuer is not refetched on every request.
const JWKS_ERROR_TTL: Duration = Duration::from_secs(5);
/// An unknown `kid` refetches the JWKS to pick up rotated keys, at most this often per entry.
const JWKS_MIN_REFRESH: Duration = Duration::from_secs(30);
const JWKS_CACHE_CAPACITY: usize = 1024;

type Keys = HashMap<String, Jwk>;
type SharedFetch = Shared<BoxFuture<'static, CachedJwks>>;

#[derive(Clone)]
struct CachedJwks {
	keys: Result<Arc<Keys>, Arc<str>>,
	fetched_at: Instant,
}

impl CachedJwks {
	fn should_refetch(&self, kid: &str, now: Instant) -> bool {
		let age = now.saturating_duration_since(self.fetched_at);
		match &self.keys {
			Ok(keys) => age >= JWKS_TTL || (!keys.contains_key(kid) && age >= JWKS_MIN_REFRESH),
			Err(_) => age >= JWKS_ERROR_TTL,
		}
	}
}

/// JWKS documents keyed by `(id, dwk)`: one issuer can publish several discovery documents
/// (e.g. `aauth-agent.json` and `aauth-issuer.json`) pointing at different key sets. Concurrent
/// misses on the same entry share one fetch.
#[derive(Clone)]
pub struct JwksCache(Arc<Cache<(String, String), SharedFetch>>);

impl Default for JwksCache {
	fn default() -> Self {
		Self(Arc::new(Cache::new(JWKS_CACHE_CAPACITY)))
	}
}

impl std::fmt::Debug for JwksCache {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("JwksCache")
	}
}

impl JwksCache {
	/// The key `kid` from the JWKS that `{id}/.well-known/{dwk}` points to. `id` and `dwk` must
	/// already have passed [`validate_discovery_id`] and [`validate_dwk`].
	pub async fn get(
		&self,
		client: &PolicyClient,
		id: &str,
		dwk: &str,
		kid: &str,
		allow_insecure_http: bool,
	) -> Result<Jwk, String> {
		let key = (id.to_owned(), dwk.to_owned());
		let now = Instant::now();
		let fetch = match self
			.0
			.entry_async(&key, |_, fetch| match fetch.peek() {
				Some(cached) if cached.should_refetch(kid, now) => EntryAction::ReplaceWithGuard,
				_ => EntryAction::Retain(fetch.clone()),
			})
			.await
		{
			EntryResult::Retained(fetch) => fetch,
			EntryResult::Vacant(guard) | EntryResult::Replaced(guard, _) => {
				let fetch = fetch_jwks(client.clone(), key.0, key.1, allow_insecure_http)
					.boxed()
					.shared();
				let _ = guard.insert(fetch.clone());
				fetch
			},
			EntryResult::Removed(..) | EntryResult::Timeout => {
				unreachable!("neither removal nor a timeout was requested")
			},
		};
		let keys = fetch.await.keys.map_err(|e| e.to_string())?;
		keys.get(kid).cloned().ok_or_else(|| {
			tracing::info!(
				agent_id = id,
				requested_kid = kid,
				available_kids = ?keys.keys().collect::<Vec<_>>(),
				"AAuth: kid not present in fetched JWKS"
			);
			format!("key {kid} not found in JWKS")
		})
	}

	/// Seed an entry as if it had just been fetched.
	#[cfg(test)]
	pub fn insert(&self, id: &str, dwk: &str, keys: Vec<Jwk>) {
		let cached = CachedJwks {
			keys: Ok(Arc::new(index_by_kid(keys))),
			fetched_at: Instant::now(),
		};
		self.0.insert(
			(id.to_owned(), dwk.to_owned()),
			futures::future::ready(cached).boxed().shared(),
		);
	}
}

#[derive(Deserialize)]
struct AgentMetadata {
	jwks_uri: String,
}

/// A JWKS whose keys are parsed one by one, so one key the JWK parser rejects (an unknown
/// `alg`, say) does not discard the rest of the set.
#[derive(Deserialize)]
struct RawJwks {
	keys: Vec<Value>,
}

fn index_by_kid(keys: impl IntoIterator<Item = Jwk>) -> Keys {
	keys
		.into_iter()
		.filter_map(|jwk| Some((jwk.common.key_id.clone()?, jwk)))
		.collect()
}

async fn fetch_jwks(
	client: PolicyClient,
	id: String,
	dwk: String,
	allow_insecure_http: bool,
) -> CachedJwks {
	let keys = async {
		let metadata_url = format!("{}/.well-known/{dwk}", id.trim_end_matches('/'));
		let metadata: AgentMetadata = fetch_json(&client, &metadata_url)
			.await
			.map_err(|e| format!("fetch metadata: {e}"))?;
		validate_jwks_uri(&metadata.jwks_uri, &id, allow_insecure_http)?;
		let jwks: RawJwks = fetch_json(&client, &metadata.jwks_uri)
			.await
			.map_err(|e| format!("fetch jwks: {e}"))?;
		let keys = jwks
			.keys
			.into_iter()
			.filter_map(|key| serde_json::from_value(key).ok());
		Ok(Arc::new(index_by_kid(keys)))
	}
	.await
	.map_err(|e: String| Arc::from(e));
	CachedJwks {
		keys,
		fetched_at: Instant::now(),
	}
}

async fn fetch_json<T: serde::de::DeserializeOwned>(
	client: &PolicyClient,
	url: &str,
) -> Result<T, ProxyError> {
	let req = ::http::Request::builder()
		.uri(url)
		.body(Body::empty())
		.map_err(|e| ProxyError::ProcessingString(format!("failed to build request: {e}")))?;
	let resp = client
		.with_outbound(
			OutboundCallKind::Policy,
			OutboundCallSubtype::Custom("AAuth"),
		)
		.simple_call(req)
		.await?;
	if !resp.status().is_success() {
		return Err(ProxyError::ProcessingString(format!(
			"{url} returned status {}",
			resp.status()
		)));
	}
	crate::json::from_response_body::<T>(resp)
		.await
		.map_err(|e| ProxyError::ProcessingString(format!("failed to decode JSON from {url}: {e}")))
}

/// A discovery identifier (`jwks_uri` scheme `id`, or a JWT `iss`): an admissible origin with no
/// userinfo, path, query, or fragment.
pub fn validate_discovery_id(id: &str, allow_insecure_http: bool) -> Result<(), String> {
	let parsed = url::Url::parse(id).map_err(|e| format!("invalid discovery id {id:?}: {e}"))?;
	check_fetch_url(&parsed, allow_insecure_http, "discovery id")?;
	if !parsed.username().is_empty() || parsed.password().is_some() {
		return Err("discovery id must not contain userinfo".to_string());
	}
	if parsed.query().is_some() || parsed.fragment().is_some() {
		return Err("discovery id must not contain query or fragment".to_string());
	}
	if !matches!(parsed.path(), "" | "/") {
		return Err("discovery id must not contain a path".to_string());
	}
	Ok(())
}

/// An AAuth server identifier (a JWT `iss`): a discovery id that is also lowercase and, over
/// https, carries no port.
pub fn validate_issuer(iss: &str, allow_insecure_http: bool) -> Result<(), String> {
	// `url` normalizes the host, so check the raw string.
	if iss.chars().any(|c| c.is_ascii_uppercase()) {
		return Err(format!("issuer must be lowercase: {iss}"));
	}
	validate_discovery_id(iss, allow_insecure_http)?;
	let parsed = url::Url::parse(iss).map_err(|e| e.to_string())?;
	if parsed.scheme() == "https" && parsed.port().is_some() {
		return Err(format!("https issuer must not carry a port: {iss}"));
	}
	Ok(())
}

/// A `dwk` names a single `.well-known` document.
pub fn validate_dwk(dwk: &str) -> Result<(), String> {
	let bad = dwk.is_empty() || dwk == "." || dwk == ".." || dwk.contains(['/', '\\', '?', '#', '%']);
	if bad {
		return Err("dwk must be a single .well-known document name".to_string());
	}
	Ok(())
}

/// The metadata document decides where keys come from, so its `jwks_uri` gets the same
/// admission check as the identifier and must be same-origin with it. Otherwise a compromised
/// metadata document could point at `http://attacker/jwks.json`.
fn validate_jwks_uri(jwks_uri: &str, id: &str, allow_insecure_http: bool) -> Result<(), String> {
	let jwks =
		url::Url::parse(jwks_uri).map_err(|e| format!("invalid jwks_uri {jwks_uri:?}: {e}"))?;
	check_fetch_url(&jwks, allow_insecure_http, "jwks_uri")?;
	let origin = url::Url::parse(id).map_err(|e| format!("invalid discovery id {id:?}: {e}"))?;
	if jwks.origin() != origin.origin() {
		return Err("cross-origin jwks_uri is not allowed".to_string());
	}
	Ok(())
}

/// https to a public host, or (under `allow_insecure_http`) http to loopback.
fn check_fetch_url(
	parsed: &url::Url,
	allow_insecure_http: bool,
	field: &str,
) -> Result<(), String> {
	let host = parsed
		.host()
		.ok_or_else(|| format!("{field} must include a host"))?;
	match parsed.scheme() {
		"https" if is_special_ip(&host) => Err(format!(
			"{field} host must not be private, loopback, link-local, multicast, or unspecified"
		)),
		"https" => Ok(()),
		"http" if allow_insecure_http && is_loopback(&host) => Ok(()),
		"http" if allow_insecure_http => Err(format!(
			"{field} http:// is only allowed for loopback hosts under allowInsecureHttpIssuer; got {host}"
		)),
		other => Err(format!(
			"{field} must use https (or http loopback when allowInsecureHttpIssuer=true); got {other}"
		)),
	}
}

fn is_loopback(host: &url::Host<&str>) -> bool {
	match host {
		url::Host::Domain(d) => *d == "localhost",
		url::Host::Ipv4(addr) => addr.is_loopback(),
		url::Host::Ipv6(addr) => addr.is_loopback(),
	}
}

/// IP literals that must never be fetched over https from request-supplied identifiers.
fn is_special_ip(host: &url::Host<&str>) -> bool {
	let ip = match host {
		url::Host::Ipv4(addr) => IpAddr::V4(*addr),
		url::Host::Ipv6(addr) => IpAddr::V6(*addr),
		url::Host::Domain(_) => return false,
	};
	ip.is_loopback()
		|| ip.is_unspecified()
		|| ip.is_multicast()
		|| match ip {
			IpAddr::V4(addr) => addr.is_private() || addr.is_link_local(),
			IpAddr::V6(addr) => addr.is_unique_local() || addr.is_unicast_link_local(),
		}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::crypto::ed25519::KeyPair;
	use crate::http::aauth::sig::test_support::ed25519_jwk;

	fn jwk(kid: &str) -> Jwk {
		ed25519_jwk(&KeyPair::generate().public_key(), Some(kid))
	}

	#[tokio::test]
	async fn cache_hit_needs_no_fetch() {
		let cache = JwksCache::default();
		let client = crate::test_helpers::policy_client();
		let (id, dwk) = ("https://agent.example.com", "aauth-agent.json");
		cache.insert(id, dwk, vec![jwk("key-1")]);

		let found = cache.get(&client, id, dwk, "key-1", false).await.unwrap();
		assert_eq!(found.common.key_id.as_deref(), Some("key-1"));
		// A fresh entry answers an unknown kid without refetching.
		let err = cache
			.get(&client, id, dwk, "missing", false)
			.await
			.unwrap_err();
		assert!(err.contains("not found"), "{err}");
	}

	#[tokio::test]
	async fn cache_is_keyed_by_dwk() {
		// One issuer can publish disjoint key sets under different discovery documents.
		let cache = JwksCache::default();
		let client = crate::test_helpers::policy_client();
		let id = "https://example.com";
		cache.insert(id, "aauth-agent.json", vec![jwk("agent-1")]);
		cache.insert(id, "aauth-issuer.json", vec![jwk("auth-1")]);

		assert!(
			cache
				.get(&client, id, "aauth-agent.json", "agent-1", false)
				.await
				.is_ok()
		);
		assert!(
			cache
				.get(&client, id, "aauth-issuer.json", "auth-1", false)
				.await
				.is_ok()
		);
		assert!(
			cache
				.get(&client, id, "aauth-agent.json", "auth-1", false)
				.await
				.is_err()
		);
		assert!(
			cache
				.get(&client, id, "aauth-issuer.json", "agent-1", false)
				.await
				.is_err()
		);
	}

	#[test]
	fn refetch_policy() {
		let now = Instant::now();
		let fresh = CachedJwks {
			keys: Ok(Arc::new(index_by_kid([jwk("key-1")]))),
			fetched_at: now,
		};
		assert!(!fresh.should_refetch("key-1", now));
		assert!(!fresh.should_refetch("rotated", now));
		assert!(fresh.should_refetch("rotated", now + JWKS_MIN_REFRESH));
		assert!(fresh.should_refetch("key-1", now + JWKS_TTL));

		let failed = CachedJwks {
			keys: Err(Arc::from("boom")),
			fetched_at: now,
		};
		assert!(!failed.should_refetch("key-1", now));
		assert!(failed.should_refetch("key-1", now + JWKS_ERROR_TTL));
	}

	#[test]
	fn jwks_uri_admission() {
		assert!(validate_jwks_uri("https://issuer/jwks.json", "https://issuer", false).is_ok());
		assert!(
			validate_jwks_uri(
				"https://issuer:8443/jwks.json",
				"https://issuer:8443",
				false
			)
			.is_ok()
		);
		assert!(
			validate_jwks_uri("http://attacker/jwks.json", "http://attacker", false)
				.unwrap_err()
				.contains("must use https")
		);
		assert!(validate_jwks_uri("not a url", "https://issuer", false).is_err());
		assert!(validate_jwks_uri("ftp://issuer/keys", "https://issuer", true).is_err());
		assert!(
			validate_jwks_uri(
				"https://keys.example/jwks.json",
				"https://issuer.example",
				false
			)
			.unwrap_err()
			.contains("cross-origin")
		);
	}

	#[test]
	fn insecure_http_is_loopback_only() {
		for (uri, id) in [
			("http://localhost:8080/jwks.json", "http://localhost:8080"),
			("http://127.0.0.1/jwks.json", "http://127.0.0.1"),
			("http://127.5.6.7:9099/jwks.json", "http://127.5.6.7:9099"),
			("http://[::1]/jwks.json", "http://[::1]"),
		] {
			assert!(validate_jwks_uri(uri, id, true).is_ok(), "{uri}");
		}
		// The dev flag must not allow fetching keys from any HTTP host.
		for uri in [
			"http://attacker.com/jwks.json",
			"http://192.168.1.5/jwks.json",
			"http://10.0.0.5:8080/jwks.json",
		] {
			let err = validate_jwks_uri(uri, "http://attacker.com", true).unwrap_err();
			assert!(err.contains("loopback"), "{uri}: {err}");
		}
	}

	#[test]
	fn https_rejects_special_ip_literals() {
		for id in [
			"https://10.0.0.1",
			"https://127.0.0.1",
			"https://169.254.169.254",
			"https://[fe80::1]",
		] {
			assert!(validate_discovery_id(id, false).is_err(), "{id}");
		}
	}

	#[test]
	fn discovery_id_and_dwk() {
		assert!(validate_discovery_id("https://issuer.example", false).is_ok());
		assert!(validate_discovery_id("https://issuer.example/path", false).is_err());
		assert!(validate_discovery_id("https://user@issuer.example", false).is_err());
		assert!(validate_discovery_id("http://issuer.example", false).is_err());
		assert!(validate_dwk("aauth-agent.json").is_ok());
		assert!(validate_dwk("../secret").is_err());
		assert!(validate_dwk("nested/config").is_err());
	}

	#[test]
	fn issuer_https() {
		assert!(validate_issuer("https://agent.example.com", false).is_ok());
		assert!(validate_issuer("https://agent.example.com/", false).is_ok());
		for iss in [
			"https://agent.example.com:8443",
			"https://agent.example.com/path",
			"https://agent.example.com/?q",
			"https://Agent.Example.com",
			"http://agent.example.com",
		] {
			assert!(validate_issuer(iss, false).is_err(), "{iss}");
		}
	}

	#[test]
	fn issuer_insecure_http() {
		for iss in [
			"http://localhost",
			"http://localhost:8080",
			"http://127.0.0.1:9099",
			"http://127.5.6.7",
			"http://[::1]:8080",
		] {
			assert!(validate_issuer(iss, true).is_ok(), "{iss}");
		}
		for iss in [
			"http://localhost/issuer-a",
			"http://localhost?x=1",
			"http://localhost#frag",
			"http://attacker.com",
			"http://192.168.1.1",
			"not-a-url",
		] {
			assert!(validate_issuer(iss, true).is_err(), "{iss}");
		}
		assert!(validate_issuer("http://localhost", false).is_err());
	}
}
