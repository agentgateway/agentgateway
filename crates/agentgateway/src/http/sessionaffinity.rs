use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use dashmap::DashMap;

use crate::cel::{Executor, Expression};
use crate::database::DatabasePool;
use crate::types::loadbalancer::hash_affinity_key;
use crate::{serde_dur_option, *};

const PRUNE_INTERVAL: Duration = Duration::from_secs(300);
const DB_OP_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_LOCAL_BINDINGS: usize = 100_000;

const SQLITE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS session_affinity_bindings (
    backend_key TEXT NOT NULL,
    affinity_key BIGINT NOT NULL,
    provider_name TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (backend_key, affinity_key)
);
CREATE INDEX IF NOT EXISTS idx_session_affinity_expires_at
    ON session_affinity_bindings (expires_at);
"#;

const POSTGRES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS session_affinity_bindings (
    backend_key TEXT NOT NULL,
    affinity_key BIGINT NOT NULL,
    provider_name TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (backend_key, affinity_key)
);
CREATE INDEX IF NOT EXISTS idx_session_affinity_expires_at
    ON session_affinity_bindings (expires_at);
"#;

/// Configures session affinity using an existing request attribute.
///
/// The source CEL expression selects the affinity value. When `ttl` is omitted, requests with the
/// same value are consistently load balanced via stateless rendezvous hashing. When `ttl` is set,
/// the chosen AI provider is recorded for `(backend, affinity_key)` so the session stays on that
/// provider across recoveries and topology changes, and moves permanently to the new healthy
/// provider on failover.
#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "SessionAffinityPolicy"))]
pub struct Policy {
	/// CEL expression evaluated against request state. It must return a string or bytes value.
	/// Examples: `request.headers["x-session-id"]` or `string(source.address)`.
	pub source: Arc<Expression>,
	/// Optional sliding TTL for stateful provider pinning. When omitted, stateless rendezvous
	/// hashing is used.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub ttl: Option<Duration>,
}

impl Policy {
	/// Returns a stable, non-secret affinity key suitable for endpoint selection.
	/// Evaluation errors, non-string/bytes values, and empty values disable affinity for that
	/// request (it falls back to normal load balancing). Each miss is logged at trace level so a
	/// misconfigured expression or a missing header can be diagnosed without failing the request.
	pub fn affinity_key(&self, req: &http::Request) -> Option<u64> {
		let executor = Executor::new_request(req);
		let value = match executor.eval(&self.source) {
			Ok(value) => value,
			Err(err) => {
				trace!(
					expression = %self.source.original_expression,
					error = %err,
					"session affinity: expression evaluation failed; falling back to load balancing"
				);
				return None;
			},
		};
		let value = value.always_materialize();
		let bytes = match value.as_bytes_pre_materialized() {
			Ok(bytes) => bytes,
			Err(_) => {
				trace!(
					expression = %self.source.original_expression,
					value_type = value.type_of().as_str(),
					"session affinity: expression did not return a string or bytes value; falling back to load balancing"
				);
				return None;
			},
		};
		if bytes.is_empty() {
			trace!(
				expression = %self.source.original_expression,
				"session affinity: expression returned an empty value; falling back to load balancing"
			);
			return None;
		}

		Some(hash_affinity_key(bytes))
	}

	pub fn register_expressions(&self, ctx: &mut crate::cel::ContextBuilder) {
		ctx.register_expression(self.source.as_ref());
	}
}

#[derive(Debug, Clone)]
struct Binding {
	provider: Strng,
	expires_at_ms: i64,
}

/// Process-wide store for stateful session affinity bindings.
///
/// Uses an in-memory map by default; when initialized with a shared database pool (SQLite or
/// Postgres), bindings are persisted and shared across replicas and restarts, failing open to the
/// local cache if the database is temporarily unavailable.
#[derive(Debug, Default)]
pub struct Store {
	bindings: DashMap<(String, u64), Binding>,
	database: Arc<OnceLock<DatabasePool>>,
}

impl Store {
	pub async fn initialize(self: &Arc<Self>, pool: DatabasePool) -> anyhow::Result<()> {
		let now_ms = chrono::Utc::now().timestamp_millis();
		match &pool {
			DatabasePool::Sqlite(pool) => {
				sqlx::raw_sql(SQLITE_SCHEMA)
					.execute(pool)
					.await
					.context("failed to initialize session affinity database")?;
				sqlx::query("DELETE FROM session_affinity_bindings WHERE expires_at <= ?")
					.bind(now_ms)
					.execute(pool)
					.await
					.context("failed to prune expired session affinity bindings")?;
			},
			DatabasePool::Postgres(pool) => {
				sqlx::raw_sql(POSTGRES_SCHEMA)
					.execute(pool)
					.await
					.context("failed to initialize session affinity database")?;
				sqlx::query("DELETE FROM session_affinity_bindings WHERE expires_at <= $1")
					.bind(now_ms)
					.execute(pool)
					.await
					.context("failed to prune expired session affinity bindings")?;
			},
		}
		if self.database.set(pool).is_err() {
			return Ok(());
		}

		let store = Arc::downgrade(self);
		tokio::spawn(async move {
			let mut interval = tokio::time::interval(PRUNE_INTERVAL);
			interval.tick().await;
			loop {
				interval.tick().await;
				let Some(store) = store.upgrade() else {
					return;
				};
				store.prune(chrono::Utc::now().timestamp_millis()).await;
			}
		});
		Ok(())
	}

	pub async fn get(&self, backend_key: &str, affinity_key: u64, now_ms: i64) -> Option<Strng> {
		if let Some(pool) = self.database.get() {
			match tokio::time::timeout(
				DB_OP_TIMEOUT,
				db_get(pool, backend_key, affinity_key as i64, now_ms),
			)
			.await
			{
				Ok(Ok(Some((provider, expires_at_ms)))) => {
					let provider = strng::new(&provider);
					self.insert_local(
						backend_key,
						affinity_key,
						provider.clone(),
						expires_at_ms,
						now_ms,
					);
					return Some(provider);
				},
				Ok(Ok(None)) => {
					self
						.bindings
						.remove(&(backend_key.to_owned(), affinity_key));
					return None;
				},
				Ok(Err(err)) => {
					warn!(
						?err,
						"session affinity: database lookup failed; falling back to local cache"
					);
				},
				Err(_) => {
					warn!("session affinity: database lookup timed out; falling back to local cache");
				},
			}
		}
		self
			.get_local(backend_key, affinity_key, now_ms)
			.map(|b| b.provider)
	}

	/// Atomically binds `(backend_key, affinity_key)` if no unexpired binding exists and returns
	/// the winning provider name.
	pub async fn bind_if_absent(
		&self,
		backend_key: &str,
		affinity_key: u64,
		provider: &Strng,
		ttl: Duration,
		now_ms: i64,
	) -> Strng {
		let expires_at_ms = expires_at(now_ms, ttl);
		if let Some(pool) = self.database.get() {
			match tokio::time::timeout(
				DB_OP_TIMEOUT,
				db_bind_if_absent(
					pool,
					backend_key,
					affinity_key as i64,
					provider.as_str(),
					expires_at_ms,
					now_ms,
				),
			)
			.await
			{
				Ok(Ok(winner)) => {
					let winner = strng::new(&winner);
					self.insert_local(
						backend_key,
						affinity_key,
						winner.clone(),
						expires_at_ms,
						now_ms,
					);
					return winner;
				},
				Ok(Err(err)) => {
					warn!(
						?err,
						"session affinity: database bind failed; keeping local binding"
					);
				},
				Err(_) => {
					warn!("session affinity: database bind timed out; keeping local binding");
				},
			}
		}

		self.maybe_prune_local(now_ms);
		let key = (backend_key.to_owned(), affinity_key);
		match self.bindings.entry(key) {
			dashmap::mapref::entry::Entry::Occupied(mut entry) => {
				if entry.get().expires_at_ms <= now_ms {
					entry.insert(Binding {
						provider: provider.clone(),
						expires_at_ms,
					});
					provider.clone()
				} else {
					entry.get_mut().expires_at_ms = expires_at_ms;
					entry.get().provider.clone()
				}
			},
			dashmap::mapref::entry::Entry::Vacant(entry) => {
				entry.insert(Binding {
					provider: provider.clone(),
					expires_at_ms,
				});
				provider.clone()
			},
		}
	}

	/// Atomically rebinds `(backend_key, affinity_key)` to `provider` if the stored binding still
	/// matches `expected_previous` (or is absent/expired), returning the authoritative winner.
	pub async fn rebind(
		&self,
		backend_key: &str,
		affinity_key: u64,
		expected_previous: &Strng,
		provider: &Strng,
		ttl: Duration,
		now_ms: i64,
	) -> Strng {
		let expires_at_ms = expires_at(now_ms, ttl);
		if let Some(pool) = self.database.get() {
			match tokio::time::timeout(
				DB_OP_TIMEOUT,
				db_rebind(
					pool,
					backend_key,
					affinity_key as i64,
					expected_previous.as_str(),
					provider.as_str(),
					expires_at_ms,
					now_ms,
				),
			)
			.await
			{
				Ok(Ok(winner)) => {
					let winner = strng::new(&winner);
					self.insert_local(
						backend_key,
						affinity_key,
						winner.clone(),
						expires_at_ms,
						now_ms,
					);
					return winner;
				},
				Ok(Err(err)) => {
					warn!(
						?err,
						"session affinity: database rebind failed; updating local binding"
					);
				},
				Err(_) => {
					warn!("session affinity: database rebind timed out; updating local binding");
				},
			}
		}

		self.maybe_prune_local(now_ms);
		let key = (backend_key.to_owned(), affinity_key);
		match self.bindings.entry(key) {
			dashmap::mapref::entry::Entry::Occupied(mut entry) => {
				if entry.get().provider == *expected_previous || entry.get().expires_at_ms <= now_ms {
					entry.insert(Binding {
						provider: provider.clone(),
						expires_at_ms,
					});
					provider.clone()
				} else {
					entry.get_mut().expires_at_ms = expires_at_ms;
					entry.get().provider.clone()
				}
			},
			dashmap::mapref::entry::Entry::Vacant(entry) => {
				entry.insert(Binding {
					provider: provider.clone(),
					expires_at_ms,
				});
				provider.clone()
			},
		}
	}

	/// Extends the sliding TTL when at least half of it has elapsed, avoiding a DB write per turn.
	pub async fn touch(&self, backend_key: &str, affinity_key: u64, ttl: Duration, now_ms: i64) {
		let ttl_ms = ttl.as_millis().min(i64::MAX as u128) as i64;
		let new_expires_at = now_ms.saturating_add(ttl_ms);
		let should_write = {
			let key = (backend_key.to_owned(), affinity_key);
			if let Some(mut entry) = self.bindings.get_mut(&key) {
				let remaining = entry.expires_at_ms.saturating_sub(now_ms);
				if remaining <= ttl_ms / 2 {
					entry.expires_at_ms = new_expires_at;
					true
				} else {
					false
				}
			} else {
				false
			}
		};
		if !should_write {
			return;
		}
		if let Some(pool) = self.database.get() {
			let res = tokio::time::timeout(
				DB_OP_TIMEOUT,
				db_touch(
					pool,
					backend_key,
					affinity_key as i64,
					new_expires_at,
					now_ms,
				),
			)
			.await;
			if let Ok(Err(err)) = res {
				warn!(?err, "session affinity: database touch failed");
			}
		}
	}

	pub async fn prune(&self, now_ms: i64) {
		self.bindings.retain(|_, b| b.expires_at_ms > now_ms);
		if let Some(pool) = self.database.get() {
			let res = match pool {
				DatabasePool::Sqlite(pool) => {
					sqlx::query("DELETE FROM session_affinity_bindings WHERE expires_at <= ?")
						.bind(now_ms)
						.execute(pool)
						.await
						.map(|_| ())
				},
				DatabasePool::Postgres(pool) => {
					sqlx::query("DELETE FROM session_affinity_bindings WHERE expires_at <= $1")
						.bind(now_ms)
						.execute(pool)
						.await
						.map(|_| ())
				},
			};
			if let Err(err) = res {
				warn!(
					?err,
					"session affinity: failed to prune expired database bindings"
				);
			}
		}
	}

	fn get_local(&self, backend_key: &str, affinity_key: u64, now_ms: i64) -> Option<Binding> {
		let key = (backend_key.to_owned(), affinity_key);
		if let Some(entry) = self.bindings.get(&key) {
			if entry.expires_at_ms > now_ms {
				return Some(entry.clone());
			}
		} else {
			return None;
		}
		self.bindings.remove(&key);
		None
	}

	fn insert_local(
		&self,
		backend_key: &str,
		affinity_key: u64,
		provider: Strng,
		expires_at_ms: i64,
		now_ms: i64,
	) {
		self.maybe_prune_local(now_ms);
		if self.bindings.len() < MAX_LOCAL_BINDINGS {
			self.bindings.insert(
				(backend_key.to_owned(), affinity_key),
				Binding {
					provider,
					expires_at_ms,
				},
			);
		}
	}

	fn maybe_prune_local(&self, now_ms: i64) {
		if self.bindings.len() >= MAX_LOCAL_BINDINGS {
			self.bindings.retain(|_, b| b.expires_at_ms > now_ms);
		}
	}
}

fn expires_at(now_ms: i64, ttl: Duration) -> i64 {
	let ttl_ms = ttl.as_millis().min(i64::MAX as u128) as i64;
	now_ms.saturating_add(ttl_ms)
}

async fn db_get(
	pool: &DatabasePool,
	backend_key: &str,
	affinity_key: i64,
	now_ms: i64,
) -> sqlx::Result<Option<(String, i64)>> {
	match pool {
		DatabasePool::Sqlite(pool) => {
			sqlx::query_as::<_, (String, i64)>(
				"SELECT provider_name, expires_at FROM session_affinity_bindings WHERE backend_key = ? AND affinity_key = ? AND expires_at > ?",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(now_ms)
			.fetch_optional(pool)
			.await
		},
		DatabasePool::Postgres(pool) => {
			sqlx::query_as::<_, (String, i64)>(
				"SELECT provider_name, expires_at FROM session_affinity_bindings WHERE backend_key = $1 AND affinity_key = $2 AND expires_at > $3",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(now_ms)
			.fetch_optional(pool)
			.await
		},
	}
}

async fn db_bind_if_absent(
	pool: &DatabasePool,
	backend_key: &str,
	affinity_key: i64,
	provider: &str,
	expires_at_ms: i64,
	now_ms: i64,
) -> sqlx::Result<String> {
	match pool {
		DatabasePool::Sqlite(pool) => {
			sqlx::query_scalar::<_, String>(
				"INSERT INTO session_affinity_bindings (backend_key, affinity_key, provider_name, expires_at, updated_at)
				 VALUES (?, ?, ?, ?, ?)
				 ON CONFLICT (backend_key, affinity_key) DO UPDATE
				   SET provider_name = CASE WHEN session_affinity_bindings.expires_at <= ? THEN excluded.provider_name ELSE session_affinity_bindings.provider_name END,
				       expires_at = excluded.expires_at,
				       updated_at = excluded.updated_at
				 RETURNING provider_name",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(provider)
			.bind(expires_at_ms)
			.bind(now_ms)
			.bind(now_ms)
			.fetch_one(pool)
			.await
		},
		DatabasePool::Postgres(pool) => {
			sqlx::query_scalar::<_, String>(
				"INSERT INTO session_affinity_bindings (backend_key, affinity_key, provider_name, expires_at, updated_at)
				 VALUES ($1, $2, $3, $4, $5)
				 ON CONFLICT (backend_key, affinity_key) DO UPDATE
				   SET provider_name = CASE WHEN session_affinity_bindings.expires_at <= $5 THEN EXCLUDED.provider_name ELSE session_affinity_bindings.provider_name END,
				       expires_at = EXCLUDED.expires_at,
				       updated_at = EXCLUDED.updated_at
				 RETURNING provider_name",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(provider)
			.bind(expires_at_ms)
			.bind(now_ms)
			.fetch_one(pool)
			.await
		},
	}
}

async fn db_rebind(
	pool: &DatabasePool,
	backend_key: &str,
	affinity_key: i64,
	expected_previous: &str,
	provider: &str,
	expires_at_ms: i64,
	now_ms: i64,
) -> sqlx::Result<String> {
	match pool {
		DatabasePool::Sqlite(pool) => {
			sqlx::query_scalar::<_, String>(
				"INSERT INTO session_affinity_bindings (backend_key, affinity_key, provider_name, expires_at, updated_at)
				 VALUES (?, ?, ?, ?, ?)
				 ON CONFLICT (backend_key, affinity_key) DO UPDATE
				   SET provider_name = CASE
				         WHEN session_affinity_bindings.provider_name = ?
				           OR session_affinity_bindings.expires_at <= ?
				         THEN excluded.provider_name
				         ELSE session_affinity_bindings.provider_name
				       END,
				       expires_at = excluded.expires_at,
				       updated_at = excluded.updated_at
				 RETURNING provider_name",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(provider)
			.bind(expires_at_ms)
			.bind(now_ms)
			.bind(expected_previous)
			.bind(now_ms)
			.fetch_one(pool)
			.await
		},
		DatabasePool::Postgres(pool) => {
			sqlx::query_scalar::<_, String>(
				"INSERT INTO session_affinity_bindings (backend_key, affinity_key, provider_name, expires_at, updated_at)
				 VALUES ($1, $2, $3, $4, $5)
				 ON CONFLICT (backend_key, affinity_key) DO UPDATE
				   SET provider_name = CASE
				         WHEN session_affinity_bindings.provider_name = $6
				           OR session_affinity_bindings.expires_at <= $5
				         THEN EXCLUDED.provider_name
				         ELSE session_affinity_bindings.provider_name
				       END,
				       expires_at = EXCLUDED.expires_at,
				       updated_at = EXCLUDED.updated_at
				 RETURNING provider_name",
			)
			.bind(backend_key)
			.bind(affinity_key)
			.bind(provider)
			.bind(expires_at_ms)
			.bind(now_ms)
			.bind(expected_previous)
			.fetch_one(pool)
			.await
		},
	}
}

async fn db_touch(
	pool: &DatabasePool,
	backend_key: &str,
	affinity_key: i64,
	expires_at_ms: i64,
	now_ms: i64,
) -> sqlx::Result<()> {
	match pool {
		DatabasePool::Sqlite(pool) => {
			sqlx::query(
				"UPDATE session_affinity_bindings SET expires_at = ?, updated_at = ? WHERE backend_key = ? AND affinity_key = ?",
			)
			.bind(expires_at_ms)
			.bind(now_ms)
			.bind(backend_key)
			.bind(affinity_key)
			.execute(pool)
			.await
			.map(|_| ())
		},
		DatabasePool::Postgres(pool) => {
			sqlx::query(
				"UPDATE session_affinity_bindings SET expires_at = $1, updated_at = $2 WHERE backend_key = $3 AND affinity_key = $4",
			)
			.bind(expires_at_ms)
			.bind(now_ms)
			.bind(backend_key)
			.bind(affinity_key)
			.execute(pool)
			.await
			.map(|_| ())
		},
	}
}

#[cfg(test)]
mod tests {
	use std::net::{IpAddr, Ipv4Addr, SocketAddr};

	use super::*;
	use crate::cel::SourceContext;
	use crate::transport::stream::TCPConnectionInfo;

	fn policy(source: &str) -> Policy {
		Policy {
			source: Arc::new(Expression::new_strict(source).unwrap()),
			ttl: None,
		}
	}

	#[test]
	fn header_affinity_uses_configured_header_value() {
		let policy = policy(r#"request.headers["x-session-id"]"#);
		let request = |value: &'static str| {
			let mut request = http::Request::new(http::Body::empty());
			request
				.headers_mut()
				.insert("x-session-id", http::HeaderValue::from_static(value));
			request
		};
		let first = request("session-a");
		let second = request("session-a");
		let different = request("session-b");

		assert_eq!(policy.affinity_key(&first), policy.affinity_key(&second));
		assert_ne!(policy.affinity_key(&first), policy.affinity_key(&different));
	}

	#[test]
	fn policy_deserializes_cel_source_and_optional_ttl() {
		let stateless: Policy = serde_norway::from_str(
			r#"
source: request.headers["x-session-id"]
"#,
		)
		.unwrap();
		assert_eq!(
			stateless.source.original_expression,
			r#"request.headers["x-session-id"]"#
		);
		assert_eq!(stateless.ttl, None);

		let stateful: Policy = serde_norway::from_str(
			r#"
source: request.headers["x-session-id"]
ttl: 24h
"#,
		)
		.unwrap();
		assert_eq!(stateful.ttl, Some(Duration::from_secs(24 * 3600)));
	}

	#[test]
	fn missing_header_falls_back_to_normal_load_balancing() {
		let policy = policy(r#"request.headers["x-session-id"]"#);
		let request = http::Request::new(http::Body::empty());
		assert_eq!(policy.affinity_key(&request), None);
	}

	#[test]
	fn empty_header_value_falls_back_to_normal_load_balancing() {
		let policy = policy(r#"request.headers["x-session-id"]"#);
		let mut request = http::Request::new(http::Body::empty());
		request
			.headers_mut()
			.insert("x-session-id", http::HeaderValue::from_static(""));
		assert_eq!(policy.affinity_key(&request), None);
	}

	#[test]
	fn client_ip_affinity_ignores_source_port() {
		fn request(port: u16) -> http::Request {
			let mut request = http::Request::new(http::Body::empty());
			let tcp = TCPConnectionInfo {
				peer_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), port),
				local_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80),
				start: Instant::now(),
				raw_peer_addr: None,
			};
			request
				.extensions_mut()
				.insert(SourceContext::from_tcp_connection(&tcp, None, None));
			request
		}

		let policy = policy("string(source.address)");
		let first = policy
			.affinity_key(&request(10000))
			.expect("source context should produce an affinity key");
		let second = policy
			.affinity_key(&request(20000))
			.expect("source context should produce an affinity key");
		assert_eq!(first, second);
	}

	#[tokio::test]
	async fn store_shares_and_rebinds_across_replicas_in_sqlite() {
		let pool = DatabasePool::connect_with_max_connections("sqlite::memory:", Some(1))
			.await
			.expect("sqlite memory pool");
		let replica_a = Arc::new(Store::default());
		let replica_b = Arc::new(Store::default());
		replica_a.initialize(pool.clone()).await.unwrap();
		replica_b.initialize(pool.clone()).await.unwrap();

		let ttl = Duration::from_secs(60);
		let t0 = 1_000_000;
		let key = hash_affinity_key(b"sess-1");

		let w1 = replica_a
			.bind_if_absent(
				"llm:virtual-model:gemini-4-neon",
				key,
				&strng::new("eden"),
				ttl,
				t0,
			)
			.await;
		assert_eq!(w1, "eden");

		// Replica B racing on bind_if_absent sees Replica A's winner.
		let w2 = replica_b
			.bind_if_absent(
				"llm:virtual-model:gemini-4-neon",
				key,
				&strng::new("requesty"),
				ttl,
				t0 + 100,
			)
			.await;
		assert_eq!(w2, "eden");
		assert_eq!(
			replica_b
				.get("llm:virtual-model:gemini-4-neon", key, t0 + 200)
				.await
				.as_deref(),
			Some("eden")
		);

		// Replica A fails over from eden -> requesty; Replica B observes the new pin immediately.
		let r1 = replica_a
			.rebind(
				"llm:virtual-model:gemini-4-neon",
				key,
				&strng::new("eden"),
				&strng::new("requesty"),
				ttl,
				t0 + 500,
			)
			.await;
		assert_eq!(r1, "requesty");
		assert_eq!(
			replica_b
				.get("llm:virtual-model:gemini-4-neon", key, t0 + 600)
				.await
				.as_deref(),
			Some("requesty")
		);

		// A stale concurrent writer still expecting "eden" must NOT overwrite "requesty".
		let stale = replica_b
			.rebind(
				"llm:virtual-model:gemini-4-neon",
				key,
				&strng::new("eden"),
				&strng::new("provider-c"),
				ttl,
				t0 + 700,
			)
			.await;
		assert_eq!(stale, "requesty");
		assert_eq!(
			replica_a
				.get("llm:virtual-model:gemini-4-neon", key, t0 + 800)
				.await
				.as_deref(),
			Some("requesty")
		);

		// Expired binding returns None and allows a fresh bind or rebind.
		assert_eq!(
			replica_b
				.get("llm:virtual-model:gemini-4-neon", key, t0 + 70_000)
				.await,
			None
		);
		let w3 = replica_b
			.bind_if_absent(
				"llm:virtual-model:gemini-4-neon",
				key,
				&strng::new("eden"),
				ttl,
				t0 + 70_000,
			)
			.await;
		assert_eq!(w3, "eden");
	}
}
