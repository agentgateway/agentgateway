use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use rstest::rstest;

use super::super::{OAuthTokenType, unverified_jwt_expiry};
use super::*;
use crate::telemetry::metrics::OAuthTokenCacheSkipReason::{subject_near_expiry, token_expired};

struct CacheFetch {
	req: TokenRequestInput,
	access_token: &'static str,
	expires_in: Option<u64>,
}

struct CacheScenario {
	cache: InMemoryTokenCache,
	fetches: Vec<CacheFetch>,
	expected_tokens: Vec<&'static str>,
	expected_calls: usize,
}

fn jwt_with_exp(exp: impl std::fmt::Display) -> String {
	let header = BASE64_URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
	let body = BASE64_URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#).as_bytes());
	format!("{header}.{body}.sig")
}

const NOW_SECS: u64 = 1_700_000_000;

fn at(offset_millis: i64) -> SystemTime {
	let now = UNIX_EPOCH + Duration::from_secs(NOW_SECS);
	let offset = Duration::from_millis(offset_millis.unsigned_abs());
	if offset_millis < 0 {
		now - offset
	} else {
		now + offset
	}
}

#[rstest]
#[case::zero_lifetime(Some(0), None, Err(token_expired))]
#[case::ten_seconds(Some(10), None, Ok(5_000))]
#[case::fifteen_seconds(Some(15), None, Ok(7_500))]
#[case::sixteen_seconds(Some(16), None, Ok(8_000))]
#[case::thirty_seconds(Some(30), None, Ok(15_000))]
#[case::one_hour(Some(3600), None, Ok(3_585_000))]
#[case::missing_uses_default(None, None, Ok(285_000))]
#[case::oversized_is_capped(Some(u64::MAX), None, Ok(86_385_000))]
#[case::subject_expires_first(Some(3600), Some(90_000), Ok(75_000))]
#[case::fractional_subject(Some(3600), Some(30_500), Ok(15_500))]
#[case::subject_at_margin(Some(3600), Some(15_000), Err(subject_near_expiry))]
#[case::subject_expired(Some(3600), Some(-10_000), Err(subject_near_expiry))]
#[case::subject_margin_independent_of_endpoint(Some(20), Some(25_000), Ok(10_000))]
fn reuse_until_cases(
	#[case] expires_in: Option<u64>,
	#[case] not_after_millis: Option<i64>,
	#[case] expected: Result<i64, OAuthTokenCacheSkipReason>,
) {
	assert_eq!(
		reuse_until(
			expires_in,
			not_after_millis.map(at),
			DEFAULT_CACHE_TTL,
			at(0)
		),
		expected.map(at)
	);
}

#[rstest]
#[case::single_param(
	&[("first", "one")],
	&[],
	&[],
	&[("first", "one")],
)]
#[case::multiple_params(
	&[("first", "one")],
	&[("second", "two")],
	&[("first", "one"), ("second", "two")],
	&[],
)]
fn cache_key_separates_exchange_and_chained_params(
	#[case] left_extra: &[(&str, &str)],
	#[case] left_chained: &[(&str, &str)],
	#[case] right_extra: &[(&str, &str)],
	#[case] right_chained: &[(&str, &str)],
) {
	let left = exchange_req_with_params(left_extra, left_chained);
	let right = exchange_req_with_params(right_extra, right_chained);

	assert_ne!(policy_key(&left), policy_key(&right));
}

#[test]
fn cache_key_keeps_duplicate_params() {
	let once = exchange_req_with_params(&[("options", "one")], &[]);
	let twice = exchange_req_with_params(&[("options", "one"), ("options", "one")], &[]);

	assert_ne!(policy_key(&once), policy_key(&twice));
}

#[test]
fn cache_key_separates_grants() {
	let exchange = exchange_req("subj", "urn:ietf:params:oauth:token-type:access_token");
	let jwt_bearer = TokenRequestInput {
		grant: TokenGrantInput::JwtBearer {
			assertion: "subj".to_string().into(),
		},
		extra_params: vec![],
		not_after: None,
	};
	let client_credentials = TokenRequestInput {
		grant: TokenGrantInput::ClientCredentials,
		extra_params: vec![],
		not_after: None,
	};

	assert_ne!(policy_key(&exchange), policy_key(&jwt_bearer));
	assert_ne!(policy_key(&jwt_bearer), policy_key(&client_credentials));
}

struct SpecFields {
	uri: &'static str,
	audiences: Vec<String>,
	scopes: Vec<String>,
	resources: Vec<String>,
	requested_token_type: Option<OAuthTokenType>,
}

fn spec_fields() -> SpecFields {
	SpecFields {
		uri: "https://auth.example/token",
		audiences: vec!["audience".into()],
		scopes: vec!["read".into()],
		resources: vec!["https://resource.example".into()],
		requested_token_type: Some(OAuthTokenType::AccessToken),
	}
}

fn spec_key(fields: &SpecFields) -> TokenCacheKey {
	let input = exchange_req("subj", "urn:ietf:params:oauth:token-type:jwt");
	let spec = TokenRequestSpec::at_uri(
		fields.uri,
		&fields.audiences,
		&fields.scopes,
		&fields.resources,
		fields.requested_token_type.clone(),
	);
	shared_key(&input, &spec)
}

#[rstest]
#[case::uri(SpecFields { uri: "https://other.example/token", ..spec_fields() })]
#[case::audiences(SpecFields { audiences: vec!["other".into()], ..spec_fields() })]
#[case::scopes(SpecFields { scopes: vec!["read".into(), "write".into()], ..spec_fields() })]
#[case::resources(SpecFields { resources: vec![], ..spec_fields() })]
#[case::requested_token_type(SpecFields { requested_token_type: None, ..spec_fields() })]
#[case::list_boundary(SpecFields {
	audiences: vec!["audience".into(), "read".into()],
	scopes: vec![],
	..spec_fields()
})]
fn shared_cache_key_covers_each_spec_field(#[case] changed: SpecFields) {
	assert_eq!(spec_key(&spec_fields()), spec_key(&spec_fields()));
	assert_ne!(spec_key(&spec_fields()), spec_key(&changed));
}

fn exchange_req_with_params(
	extra_params: &[(&str, &str)],
	chained_extra_params: &[(&str, &str)],
) -> TokenRequestInput {
	let params = |params: &[(&str, &str)]| {
		params
			.iter()
			.map(|(key, value)| ((*key).to_string(), (*value).to_string()))
			.collect()
	};
	TokenRequestInput {
		grant: TokenGrantInput::TokenExchange {
			subject: TypedToken {
				token: "subj".to_string().into(),
				token_type: OAuthTokenType::AccessToken,
			},
			actor: None,
			chained_extra_params: params(chained_extra_params),
		},
		extra_params: params(extra_params),
		not_after: None,
	}
}

fn exchange_req(subject: &str, token_type: &str) -> TokenRequestInput {
	TokenRequestInput {
		grant: TokenGrantInput::TokenExchange {
			subject: TypedToken {
				token: subject.to_string().into(),
				token_type: OAuthTokenType::from_urn(token_type).unwrap(),
			},
			actor: None,
			chained_extra_params: vec![],
		},
		extra_params: vec![],
		not_after: unverified_jwt_expiry(subject),
	}
}

#[rstest]
#[case::same_request_cached(same_request_cached_case())]
#[case::per_subject_token_type(caches_per_subject_token_type_case())]
#[case::missing_expires_in(missing_expires_in_falls_back_to_default_ttl_case())]
#[case::expired_subject(expired_subject_not_cached_case())]
#[case::fractional_subject_near_expiry(fractional_subject_near_expiry_not_cached_case())]
#[tokio::test]
async fn cache_fetch_cases(#[case] scenario: CacheScenario) {
	let metrics = test_metrics();
	let calls = Arc::new(AtomicUsize::new(0));
	let cache = scenario.cache;
	let mut tokens = Vec::with_capacity(scenario.fetches.len());

	for fetch in scenario.fetches {
		tokens.push(
			fetch_cached(
				&cache,
				&metrics,
				&fetch.req,
				fetch.access_token,
				fetch.expires_in,
				&calls,
			)
			.await
			.expose_secret()
			.to_string(),
		);
	}

	assert_eq!(tokens, scenario.expected_tokens);
	assert_eq!(calls.load(Ordering::Relaxed), scenario.expected_calls);
}

#[tokio::test]
async fn records_lookups_and_skips() {
	let metrics = test_metrics();
	let cache = InMemoryTokenCache::default();
	let calls = Arc::new(AtomicUsize::new(0));
	let access = "urn:ietf:params:oauth:token-type:access_token";
	let cached = exchange_req("subj", access);
	let expiring_subject = jwt_with_exp(
		SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_secs()
			+ 10,
	);
	let fetches = [
		(&cached, Some(3600)),
		(&cached, Some(3600)),
		(&exchange_req("expired-token", access), Some(0)),
		(&exchange_req(&expiring_subject, access), Some(3600)),
	];
	for (req, expires_in) in fetches {
		fetch_cached(&cache, &metrics, req, "token", expires_in, &calls).await;
	}

	let lookups = |result| {
		metrics
			.oauth_token_cache_lookups
			.get_or_create(&OAuthTokenCacheLookupLabels {
				grant: OAuthGrant::token_exchange,
				result,
			})
			.get()
	};
	assert_eq!(lookups(OAuthTokenCacheLookup::hit), 1);
	assert_eq!(lookups(OAuthTokenCacheLookup::miss), 3);
	let skips = |reason| {
		metrics
			.oauth_token_cache_skips
			.get_or_create(&OAuthTokenCacheSkipLabels {
				grant: OAuthGrant::token_exchange,
				reason,
			})
			.get()
	};
	assert_eq!(skips(token_expired), 1);
	assert_eq!(skips(subject_near_expiry), 1);
}

fn test_metrics() -> Metrics {
	Metrics::new(
		&mut prometheus_client::registry::Registry::default(),
		Default::default(),
		Default::default(),
	)
}

async fn fetch_cached(
	cache: &InMemoryTokenCache,
	metrics: &Metrics,
	req: &TokenRequestInput,
	access_token: &str,
	expires_in: Option<u64>,
	calls: &Arc<AtomicUsize>,
) -> SecretString {
	let access_token = access_token.to_string();
	let calls = Arc::clone(calls);

	cache
		.get_or_insert_with(req, metrics, move || {
			calls.fetch_add(1, Ordering::Relaxed);
			std::future::ready(Ok::<_, Infallible>(TokenEndpointResponse {
				access_token: access_token.into(),
				expires_in,
			}))
		})
		.await
		.unwrap()
}

fn same_request_cached_case() -> CacheScenario {
	let req = exchange_req("subj", "urn:ietf:params:oauth:token-type:access_token");
	CacheScenario {
		cache: InMemoryTokenCache::default(),
		fetches: vec![
			CacheFetch {
				req: req.clone(),
				access_token: "upstream-token",
				expires_in: Some(3600),
			},
			CacheFetch {
				req,
				access_token: "other-token",
				expires_in: Some(3600),
			},
		],
		expected_tokens: vec!["upstream-token", "upstream-token"],
		expected_calls: 1,
	}
}

fn caches_per_subject_token_type_case() -> CacheScenario {
	CacheScenario {
		cache: InMemoryTokenCache::default(),
		fetches: vec![
			CacheFetch {
				req: exchange_req("subj", "urn:ietf:params:oauth:token-type:access_token"),
				access_token: "access-token",
				expires_in: Some(3600),
			},
			CacheFetch {
				req: exchange_req("subj", "urn:ietf:params:oauth:token-type:jwt"),
				access_token: "jwt-token",
				expires_in: Some(3600),
			},
			CacheFetch {
				req: exchange_req("subj", "urn:ietf:params:oauth:token-type:access_token"),
				access_token: "other-token",
				expires_in: Some(3600),
			},
		],
		expected_tokens: vec!["access-token", "jwt-token", "access-token"],
		expected_calls: 2,
	}
}

fn missing_expires_in_falls_back_to_default_ttl_case() -> CacheScenario {
	let req = exchange_req("subj", "urn:ietf:params:oauth:token-type:access_token");
	CacheScenario {
		cache: InMemoryTokenCache::new(DEFAULT_CACHE_CAPACITY, Duration::from_secs(120)),
		fetches: vec![
			CacheFetch {
				req: req.clone(),
				access_token: "upstream-token",
				expires_in: None,
			},
			CacheFetch {
				req,
				access_token: "other-token",
				expires_in: None,
			},
		],
		expected_tokens: vec!["upstream-token", "upstream-token"],
		expected_calls: 1,
	}
}

fn expired_subject_not_cached_case() -> CacheScenario {
	let subject = jwt_with_exp(
		SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_secs()
			.saturating_sub(10),
	);
	let req = exchange_req(&subject, "urn:ietf:params:oauth:token-type:access_token");
	CacheScenario {
		cache: InMemoryTokenCache::default(),
		fetches: vec![
			CacheFetch {
				req: req.clone(),
				access_token: "first-token",
				expires_in: Some(3600),
			},
			CacheFetch {
				req,
				access_token: "second-token",
				expires_in: Some(3600),
			},
		],
		expected_tokens: vec!["first-token", "second-token"],
		expected_calls: 2,
	}
}

fn fractional_subject_near_expiry_not_cached_case() -> CacheScenario {
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_secs_f64();
	let subject = jwt_with_exp(now + 10.5);
	let req = exchange_req(&subject, "urn:ietf:params:oauth:token-type:access_token");
	CacheScenario {
		cache: InMemoryTokenCache::default(),
		fetches: vec![
			CacheFetch {
				req: req.clone(),
				access_token: "first-token",
				expires_in: Some(300),
			},
			CacheFetch {
				req,
				access_token: "second-token",
				expires_in: Some(300),
			},
		],
		expected_tokens: vec!["first-token", "second-token"],
		expected_calls: 2,
	}
}
