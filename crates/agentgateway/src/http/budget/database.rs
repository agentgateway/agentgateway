use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use super::{
	BudgetCounter, BudgetLimitUnit, BudgetPolicy, NANODOLLARS_PER_USD, PendingBudgetUsage,
	PersistedBudgetUsage, UNBOUNDED_WINDOW, UnixDate, WindowSchedule,
};

const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
const SQLITE_SCHEMA: &str = include_str!("sqlite_schema.sql");
const SQLITE_UPSERT: &str = include_str!("sqlite_upsert.sql");
const POSTGRES_UPSERT: &str = include_str!("postgres_upsert.sql");
/// Keeps budget migrations independent from other SQLx-managed schemas that may share the database.
pub(super) const POSTGRES_MIGRATIONS_TABLE: &str = "_agentgateway_budget_migrations";
/// Bounds how long schema setup waits on the migration lock or table locks before failing.
const POSTGRES_SCHEMA_LOCK_TIMEOUT: &str = "10s";

impl BudgetPolicy {
	/// Initializes and migrates the budget tables, prunes expired rows, preloads every persisted
	/// counter into memory, and starts the periodic flush task.
	pub async fn initialize(
		self: &Arc<Self>,
		pool: crate::database::DatabasePool,
	) -> anyhow::Result<()> {
		let now = Utc::now();
		match &pool {
			crate::database::DatabasePool::Sqlite(pool) => {
				sqlx::raw_sql(SQLITE_SCHEMA)
					.execute(pool)
					.await
					.context("failed to initialize budget database")?;
				let has_unit = sqlx::query_scalar::<_, i64>(
					"SELECT COUNT(*) FROM pragma_table_info('budget_usage') WHERE name = 'unit'",
				)
				.fetch_one(pool)
				.await
				.context("failed to inspect budget database schema")?;
				if has_unit == 0 {
					sqlx::query("ALTER TABLE budget_usage ADD COLUMN unit TEXT")
						.execute(pool)
						.await
						.context("failed to migrate budget database schema")?;
				}
				sqlx::query("DELETE FROM budget_usage WHERE window_end <= ?")
					.bind(now.timestamp_millis())
					.execute(pool)
					.await
					.context("failed to prune expired budget usage")?;
			},
			crate::database::DatabasePool::Postgres(pool) => {
				migrate_postgres(pool).await?;
				// Pruning is idempotent and safe to run concurrently in postgres, so it runs after the
				// migration lock is released to keep that critical section short for other starting proxies.
				sqlx::query("DELETE FROM budget_usage WHERE window_end <= $1")
					.bind(now.timestamp_millis())
					.execute(pool)
					.await
					.context("failed to prune expired budget usage")?;
			},
		};
		let persisted = Self::read_persisted(&pool)
			.await
			.context("failed to preload budget usage")?;
		if self.database.set(pool).is_err() {
			return Ok(());
		}
		self.reconcile(persisted, now);

		let policy = Arc::downgrade(self);
		tokio::spawn(async move {
			let mut interval = tokio::time::interval(FLUSH_INTERVAL);
			interval.tick().await;
			loop {
				interval.tick().await;
				let Some(policy) = policy.upgrade() else {
					return;
				};
				if let Err(err) = policy.flush().await {
					tracing::warn!(target: "budget", ?err, "failed to flush budget usage");
				}
			}
		});
		Ok(())
	}

	async fn read_persisted(
		pool: &crate::database::DatabasePool,
	) -> anyhow::Result<HashMap<String, PersistedBudgetUsage>> {
		let rows = match pool {
			crate::database::DatabasePool::Sqlite(pool) => {
				sqlx::query_as::<_, (String, i64, i64, Option<String>, i64, i64)>(
					"SELECT budget_id, window_start, window_end, unit, used_amount, updated_at FROM budget_usage",
				)
				.fetch_all(pool)
				.await?
			},
			crate::database::DatabasePool::Postgres(pool) => {
				sqlx::query_as::<_, (String, i64, i64, Option<String>, i64, i64)>(
					"SELECT budget_id, window_start, window_end, unit, used_amount, updated_at FROM budget_usage",
				)
				.fetch_all(pool)
				.await?
			},
		};
		rows
			.into_iter()
			.map(
				|(budget_id, window_start, window_end, unit, used_amount, updated_at)| {
					Ok((
						budget_id,
						PersistedBudgetUsage {
							window_start: UnixDate::from_timestamp_millis(window_start)
								.context("budget window start is out of range")?,
							window_end: UnixDate::from_timestamp_millis(window_end)
								.context("budget window end is out of range")?,
							unit: unit.as_deref().and_then(BudgetLimitUnit::from_database),
							used_amount,
							updated_at: UnixDate::from_timestamp_millis(updated_at)
								.context("budget update timestamp is out of range")?,
						},
					))
				},
			)
			.collect()
	}

	fn reconcile(&self, persisted: HashMap<String, PersistedBudgetUsage>, now: UnixDate) {
		for (budget_id, row) in &persisted {
			match self.counters.entry(budget_id.clone()) {
				dashmap::mapref::entry::Entry::Occupied(mut entry) => {
					entry.get_mut().reconcile(Some(row), now);
				},
				dashmap::mapref::entry::Entry::Vacant(entry) => {
					entry.insert(BudgetCounter::from_persisted(row));
				},
			}
		}
		for mut counter in self.counters.iter_mut() {
			if !persisted.contains_key(counter.key()) {
				counter.reconcile(None, now);
			}
		}
	}

	/// Snapshots nonzero per-counter deltas, atomically increments them in the database, subtracts
	/// only the successful snapshot, then reconciles totals written by concurrent workers.
	pub async fn flush(&self) -> anyhow::Result<()> {
		let Some(pool) = self.database.get() else {
			return Ok(());
		};
		let _flush = self.flush_lock.lock().await;
		if !self
			.counters
			.iter()
			.any(|counter| counter.definition.is_some() || !counter.pending.is_zero())
		{
			return Ok(());
		}
		let updated_at = Utc::now();
		let mut pending = Vec::new();
		for mut counter in self.counters.iter_mut() {
			if counter.definition.is_some() {
				counter.refresh(updated_at);
			}
			if counter.pending.is_zero() {
				continue;
			}
			let unit = counter
				.unit
				.context("configured budget counter has no unit")?;
			let scaled = match unit {
				BudgetLimitUnit::Usd => counter.pending * Decimal::from(NANODOLLARS_PER_USD),
				BudgetLimitUnit::Tokens => counter.pending,
			};
			let used_amount = scaled
				.trunc()
				.to_i64()
				.context("budget usage exceeds database integer range")?;
			if used_amount == 0 {
				continue;
			}
			pending.push(PendingBudgetUsage {
				budget_id: counter.key().clone(),
				window_start: counter.window_start,
				window_end: counter.window_end,
				unit,
				used_amount,
				flushed: match unit {
					BudgetLimitUnit::Usd => Decimal::new(used_amount, 9),
					BudgetLimitUnit::Tokens => Decimal::from(used_amount),
				},
			});
		}
		pending.sort_by(|a, b| {
			(&a.budget_id, a.window_start, a.window_end).cmp(&(
				&b.budget_id,
				b.window_start,
				b.window_end,
			))
		});

		if !pending.is_empty() {
			match pool {
				crate::database::DatabasePool::Sqlite(pool) => {
					let mut transaction = pool.begin().await?;
					for counter in &pending {
						sqlx::query(SQLITE_UPSERT)
							.bind(&counter.budget_id)
							.bind(counter.window_start.timestamp_millis())
							.bind(counter.window_end.timestamp_millis())
							.bind(counter.unit.as_str())
							.bind(counter.used_amount)
							.bind(updated_at.timestamp_millis())
							.execute(&mut *transaction)
							.await?;
					}
					transaction.commit().await?;
				},
				crate::database::DatabasePool::Postgres(pool) => {
					let mut transaction = pool.begin().await?;
					for counter in &pending {
						sqlx::query(POSTGRES_UPSERT)
							.bind(&counter.budget_id)
							.bind(counter.window_start.timestamp_millis())
							.bind(counter.window_end.timestamp_millis())
							.bind(counter.unit.as_str())
							.bind(counter.used_amount)
							.bind(updated_at.timestamp_millis())
							.execute(&mut *transaction)
							.await?;
					}
					transaction.commit().await?;
				},
			}
		}
		for flushed in pending {
			let Some(mut counter) = self.counters.get_mut(&flushed.budget_id) else {
				continue;
			};
			if counter.window_start == flushed.window_start
				&& counter.window_end == flushed.window_end
				&& counter.unit == Some(flushed.unit)
			{
				counter.pending -= flushed.flushed;
			}
		}
		let persisted = Self::read_persisted(pool).await?;
		self.reconcile(persisted, updated_at);
		Ok(())
	}

	/// Moves usage that older releases stored under the key hash to the key id budget. Each row is
	/// deleted and, when it matches the configured unit and window length, written again through the
	/// regular upsert, so it follows the same window rules as any other write.
	///
	/// TODO: temporary migration; remove once releases that keyed budgets by key hash are no longer
	/// supported.
	pub(super) async fn move_legacy_rows(&self) -> anyhow::Result<()> {
		let Some(pool) = self.database.get() else {
			return Ok(());
		};
		{
			let _flush = self.flush_lock.lock().await;
			let mut moves = self
				.counters
				.iter()
				.filter_map(|counter| {
					let legacy_id = counter.definition.as_ref()?.legacy_id.clone()?;
					Some((
						legacy_id,
						counter.key().clone(),
						counter.unit?,
						counter.schedule,
					))
				})
				.collect::<Vec<_>>();
			// Only rows that were loaded. A configured budget under the key hash belongs to a key without
			// an id, so it is not legacy.
			moves.retain(|(legacy_id, ..)| {
				self
					.counters
					.get(legacy_id)
					.is_some_and(|counter| counter.definition.is_none())
			});
			if moves.is_empty() {
				return Ok(());
			}
			// Proxies moving the same rows concurrently lock them in the same order.
			moves.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
			match pool {
				crate::database::DatabasePool::Sqlite(pool) => {
					let mut transaction = pool.begin().await?;
					for (legacy_id, budget_id, unit, schedule) in &moves {
						let row = sqlx::query_as::<_, (i64, i64, Option<String>, i64, i64)>(
							"DELETE FROM budget_usage WHERE budget_id = ? \
							RETURNING window_start, window_end, unit, used_amount, updated_at",
						)
						.bind(legacy_id)
						.fetch_optional(&mut *transaction)
						.await?;
						let Some((window_start, window_end, row_unit, used_amount, updated_at)) = row else {
							continue;
						};
						let same_window = UnixDate::from_timestamp_millis(window_start)
							.zip(UnixDate::from_timestamp_millis(window_end))
							.is_some_and(|(start, end)| schedule.matches(start, end));
						if row_unit.as_deref() != Some(unit.as_str()) || !same_window {
							continue;
						}
						sqlx::query(SQLITE_UPSERT)
							.bind(budget_id)
							.bind(window_start)
							.bind(window_end)
							.bind(unit.as_str())
							.bind(used_amount)
							.bind(updated_at)
							.execute(&mut *transaction)
							.await?;
					}
					transaction.commit().await?;
				},
				crate::database::DatabasePool::Postgres(pool) => {
					let mut transaction = pool.begin().await?;
					for (legacy_id, budget_id, unit, schedule) in &moves {
						let row = sqlx::query_as::<_, (i64, i64, Option<String>, i64, i64)>(
							"DELETE FROM budget_usage WHERE budget_id = $1 \
							RETURNING window_start, window_end, unit, used_amount, updated_at",
						)
						.bind(legacy_id)
						.fetch_optional(&mut *transaction)
						.await?;
						let Some((window_start, window_end, row_unit, used_amount, updated_at)) = row else {
							continue;
						};
						let same_window = UnixDate::from_timestamp_millis(window_start)
							.zip(UnixDate::from_timestamp_millis(window_end))
							.is_some_and(|(start, end)| schedule.matches(start, end));
						if row_unit.as_deref() != Some(unit.as_str()) || !same_window {
							continue;
						}
						sqlx::query(POSTGRES_UPSERT)
							.bind(budget_id)
							.bind(window_start)
							.bind(window_end)
							.bind(unit.as_str())
							.bind(used_amount)
							.bind(updated_at)
							.execute(&mut *transaction)
							.await?;
					}
					transaction.commit().await?;
				},
			}
			// Drop the loaded copies of the moved rows; the flush loads the merged totals.
			for (legacy_id, ..) in &moves {
				self.counters.remove_if(legacy_id, |_, counter| {
					counter.definition.is_none() && counter.pending.is_zero()
				});
			}
		}
		self.flush().await
	}
}

/// Runs the budget migrations. The migrator serializes concurrent proxies with an advisory lock
/// and skips migrations already applied, so restarts do not take table locks.
async fn migrate_postgres(pool: &sqlx::PgPool) -> anyhow::Result<()> {
	let started = std::time::Instant::now();
	tracing::info!(
		target: "budget",
		lock_timeout = POSTGRES_SCHEMA_LOCK_TIMEOUT,
		"initializing budget database schema"
	);

	// Use one connection for all migration work, then close it so the session-scoped
	// lock_timeout and any advisory lock left behind after an error cannot leak into the pool.
	let mut connection = pool
		.acquire()
		.await
		.context("failed to acquire connection for budget database migration")?;
	connection.close_on_drop();
	sqlx::query("SELECT set_config('lock_timeout', $1, false)")
		.bind(POSTGRES_SCHEMA_LOCK_TIMEOUT)
		.execute(&mut *connection)
		.await
		.context("failed to configure budget database migration lock timeout")?;

	let mut migrator = sqlx_macros::migrate!("./src/http/budget/postgres_migrations");
	// Keep budget migrations independent from any other SQLx-managed schema that
	// may share this database.
	migrator.dangerous_set_table_name(POSTGRES_MIGRATIONS_TABLE);
	let result = migrator.run(&mut *connection).await;
	if let Err(err) = connection.close().await {
		tracing::warn!(target: "budget", ?err, "failed to close budget database migration connection");
	}
	match result {
		Ok(()) => {
			tracing::info!(target: "budget", elapsed = ?started.elapsed(), "budget database schema is ready");
			Ok(())
		},
		Err(err) => {
			tracing::error!(target: "budget", ?err, elapsed = ?started.elapsed(), "failed to migrate budget database schema");
			Err(err).context("failed to migrate budget database schema")
		},
	}
}

impl WindowSchedule {
	fn from_persisted(start: UnixDate, end: UnixDate) -> Self {
		match (end - start).to_std().unwrap_or(Duration::ZERO) {
			UNBOUNDED_WINDOW => Self::Unbounded,
			rolling => Self::Rolling(rolling),
		}
	}
}

impl BudgetCounter {
	fn from_persisted(row: &PersistedBudgetUsage) -> Self {
		Self {
			definition: None,
			amount: match row.unit {
				Some(BudgetLimitUnit::Usd) => Decimal::new(row.used_amount, 9),
				Some(BudgetLimitUnit::Tokens) => Decimal::from(row.used_amount),
				None => Decimal::ZERO,
			},
			pending: Decimal::ZERO,
			unit: row.unit,
			schedule: WindowSchedule::from_persisted(row.window_start, row.window_end),
			window_start: row.window_start,
			window_end: row.window_end,
			updated_at: row.updated_at,
		}
	}

	fn reconcile(&mut self, row: Option<&PersistedBudgetUsage>, now: UnixDate) {
		if self.definition.is_none() {
			if let Some(row) = row {
				*self = Self::from_persisted(row);
			}
			return;
		}

		self.refresh(now);
		let row = row.filter(|row| {
			row.window_end > now
				&& self.schedule.matches(row.window_start, row.window_end)
				&& row.unit == self.unit
		});
		let Some(row) = row else {
			self.amount = self.pending;
			return;
		};
		if self.window_start != row.window_start || self.window_end != row.window_end {
			self.pending = Decimal::ZERO;
		}
		self.amount = match row.unit {
			Some(BudgetLimitUnit::Usd) => Decimal::new(row.used_amount, 9),
			Some(BudgetLimitUnit::Tokens) => Decimal::from(row.used_amount),
			None => Decimal::ZERO,
		} + self.pending;
		self.window_start = row.window_start;
		self.window_end = row.window_end;
		self.updated_at = self.updated_at.max(row.updated_at);
	}
}
