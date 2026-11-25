//! In-flight request limits, counted per key on this proxy instance.
//!
//! A rate limit asks how many requests started in a window. This asks how many are running right
//! now: a slot is taken when the request is admitted and given back once its response body has
//! been sent, or when the client goes away. Keys are computed with CEL, so a limit can be per
//! caller, per model, or both. Counters are local to one proxy instance.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use agent_core::strng::{self, Strng};
use dashmap::DashMap;
use dashmap::mapref::entry::Entry;

use crate::cel::{Executor, Expression};
use crate::proxy::ProxyError;
use crate::*;

#[derive(Debug, Default)]
struct Counters {
	/// Requests without a key: every request of a rule without a key, and requests whose key is
	/// empty or cannot be evaluated.
	shared: AtomicU32,
	/// One counter per key value. A key is removed once nothing is in flight for it, so the map
	/// never holds more keys than there are requests in flight. Created on the first keyed request,
	/// so a rule without a key never allocates its shards.
	keyed: OnceLock<DashMap<Strng, u32>>,
}

impl Counters {
	fn keyed(&self) -> &DashMap<Strng, u32> {
		self.keyed.get_or_init(DashMap::new)
	}
}

/// The counter a permit holds a slot in.
#[derive(Debug)]
enum Slot {
	Shared,
	Keyed(Strng),
}

/// A slot taken from a counter. The slot is returned when the permit is dropped.
#[derive(Debug)]
pub struct Permit {
	counters: Arc<Counters>,
	slot: Slot,
}

impl Drop for Permit {
	fn drop(&mut self) {
		match &self.slot {
			Slot::Shared => {
				self.counters.shared.fetch_sub(1, Ordering::Relaxed);
			},
			Slot::Keyed(key) => {
				// Decrement and remove under the same shard lock, so a concurrent take cannot see a
				// removed key with a stale count.
				if let Entry::Occupied(mut in_flight) = self.counters.keyed().entry(key.clone()) {
					if *in_flight.get() <= 1 {
						in_flight.remove();
					} else {
						*in_flight.get_mut() -= 1;
					}
				}
			},
		}
	}
}

/// Limits how many requests may be in flight at once for a key.
#[apply(schema!)]
pub struct ConcurrencyLimit {
	/// Maximum number of in-flight requests allowed per key. Requests over the limit are rejected
	/// with a 429.
	pub limit: u32,
	/// CEL expression selecting the counter, for example `jwt.sub` or
	/// `jwt.sub + "/" + llm.requestModel`. Each distinct value gets its own counter. Requests
	/// without a key, or whose key is empty or cannot be evaluated, share one counter.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key: Option<Arc<Expression>>,
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	counters: Arc<Counters>,
}

impl ConcurrencyLimit {
	pub fn new(limit: u32, key: Option<Arc<Expression>>) -> Self {
		Self {
			limit,
			key,
			counters: Default::default(),
		}
	}

	pub fn expressions(&self) -> impl Iterator<Item = &Expression> {
		self.key.iter().map(|e| e.as_ref())
	}

	/// The key this request counts against, or `None` for the shared counter: when there is no
	/// key, or it is empty, or it does not evaluate to a string.
	fn evaluate_key(&self, exec: &Executor<'_>) -> Option<Strng> {
		let expr = self.key.as_ref()?;
		let value = exec.eval(expr);
		let key = value.as_ref().ok().and_then(|v| v.as_str().ok());
		let Some(key) = key.as_deref().filter(|k| !k.is_empty()) else {
			debug!(expression = %expr.original_expression, "no concurrency key for this request; using the shared counter");
			return None;
		};
		Some(strng::new(key))
	}

	/// Take a slot for this request, or reject it.
	pub fn take(&self, exec: &Executor<'_>) -> Result<Permit, ProxyError> {
		let limit = self.limit;
		let exceeded = |in_flight| ProxyError::ConcurrencyLimitExceeded { limit, in_flight };
		let slot = match self.evaluate_key(exec) {
			None => {
				self
					.counters
					.shared
					.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
						(n < limit).then_some(n + 1)
					})
					.map_err(exceeded)?;
				Slot::Shared
			},
			Some(key) => {
				match self.counters.keyed().entry(key.clone()) {
					Entry::Occupied(mut in_flight) => {
						let n = in_flight.get_mut();
						if *n >= limit {
							return Err(exceeded(*n));
						}
						*n += 1;
					},
					Entry::Vacant(_) if limit == 0 => return Err(exceeded(0)),
					Entry::Vacant(entry) => {
						entry.insert(1);
					},
				}
				Slot::Keyed(key)
			},
		};
		Ok(Permit {
			counters: self.counters.clone(),
			slot,
		})
	}

	#[cfg(test)]
	pub fn in_flight(&self, key: Option<&str>) -> u32 {
		match key {
			None => self.counters.shared.load(Ordering::Relaxed),
			Some(key) => self.counters.keyed().get(key).map(|n| *n).unwrap_or(0),
		}
	}
}

/// The concurrency limits of one policy; every one of them must admit the request.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(transparent)]
pub struct ConcurrencyLimits(pub Vec<ConcurrencyLimit>);

impl std::ops::Deref for ConcurrencyLimits {
	type Target = Vec<ConcurrencyLimit>;

	fn deref(&self) -> &Self::Target {
		&self.0
	}
}

impl crate::store::RequestPolicyTrait for ConcurrencyLimits {
	async fn apply(
		&self,
		_client: &crate::proxy::httpproxy::PolicyClient,
		log: &mut crate::telemetry::log::RequestLog,
		req: &mut crate::http::Request,
	) -> Result<crate::http::PolicyResponse, ProxyError> {
		let exec = Executor::new_request(req);
		// Take every slot before keeping any: if one rule rejects, the slots already taken are
		// dropped, and so released, right here.
		let permits = self
			.iter()
			.map(|limit| limit.take(&exec))
			.collect::<Result<Vec<_>, _>>()?;
		// The log lives until the response body is done, and moves into the task that runs an
		// upgraded connection or CONNECT tunnel, so the slots are held for the whole exchange.
		log.concurrency_permits.extend(permits);
		Ok(Default::default())
	}

	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		self.iter().flat_map(|l| l.expressions())
	}
}

#[cfg(test)]
#[path = "concurrencylimit_tests.rs"]
mod proxy_tests;

#[cfg(test)]
mod tests {
	use super::*;

	fn acquire(limit: &ConcurrencyLimit, req: &crate::http::Request) -> Result<Permit, ProxyError> {
		limit.take(&Executor::new_request(req))
	}

	fn request(user: &str) -> crate::http::Request {
		::http::Request::builder()
			.uri("http://localhost/v1/chat/completions")
			.header("x-user", user)
			.body(crate::http::Body::empty())
			.unwrap()
	}

	fn keyed(limit: u32, key: &str) -> ConcurrencyLimit {
		ConcurrencyLimit::new(limit, Some(Arc::new(Expression::new_strict(key).unwrap())))
	}

	#[test]
	fn slots_are_counted_per_key_and_released_on_drop() {
		let limit = keyed(1, r#"request.headers["x-user"]"#);
		let alice = request("alice");
		let bob = request("bob");
		let first = acquire(&limit, &alice).unwrap();
		assert_eq!(limit.in_flight(Some("alice")), 1);
		let err = acquire(&limit, &alice).unwrap_err();
		assert!(matches!(
			err,
			ProxyError::ConcurrencyLimitExceeded {
				limit: 1,
				in_flight: 1
			}
		));
		let other = acquire(&limit, &bob).unwrap();
		assert_eq!(limit.in_flight(Some("bob")), 1);
		drop(first);
		assert_eq!(limit.in_flight(Some("alice")), 0);
		assert!(limit.counters.keyed().get("alice").is_none());
		acquire(&limit, &alice).unwrap();
		drop(other);
		assert!(limit.counters.keyed().is_empty());
	}

	#[test]
	fn a_rule_without_a_key_counts_on_the_shared_counter() {
		let limit = ConcurrencyLimit::new(1, None);
		let held = acquire(&limit, &request("alice")).unwrap();
		assert_eq!(limit.in_flight(None), 1);
		assert!(acquire(&limit, &request("bob")).is_err());
		drop(held);
		assert_eq!(limit.in_flight(None), 0);
		acquire(&limit, &request("bob")).unwrap();
		assert!(limit.counters.keyed.get().is_none());
	}

	#[test]
	fn missing_or_empty_keys_share_one_counter() {
		let limit = keyed(1, r#"request.headers["x-user"]"#);
		let missing = ::http::Request::builder()
			.uri("http://localhost/")
			.body(crate::http::Body::empty())
			.unwrap();
		let _held = acquire(&limit, &missing).unwrap();
		assert_eq!(limit.in_flight(None), 1);
		// An empty key is a missing key, not a key of its own.
		assert!(acquire(&limit, &request("")).is_err());
		assert!(limit.counters.keyed().is_empty());
		// Requests with a key are unaffected.
		acquire(&limit, &request("alice")).unwrap();
	}

	#[test]
	fn a_zero_limit_admits_nothing() {
		let limit = keyed(0, r#"request.headers["x-user"]"#);
		assert!(acquire(&limit, &request("alice")).is_err());
		assert!(limit.counters.keyed().is_empty());
		assert!(acquire(&ConcurrencyLimit::new(0, None), &request("alice")).is_err());
	}

	#[test]
	fn keys_can_read_the_requested_model() {
		let limit = keyed(1, "llm.requestModel");
		let with_model = |model: &str| {
			let mut req = request("alice");
			req.extensions_mut().insert(crate::cel::RequestModel {
				request_model: model.into(),
				original_model: model.into(),
				cost_status: None,
			});
			req
		};
		let qwen = with_model("qwen3");
		let _held = acquire(&limit, &qwen).unwrap();
		assert!(acquire(&limit, &qwen).is_err());
		acquire(&limit, &with_model("llama")).unwrap();
	}
}
