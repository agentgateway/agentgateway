use std::time::Duration;

use anyhow::Context;
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{PgPool, SqlitePool};

use crate::serdes::FileOrInline;
use crate::{apply, schema_de};

/// Connection settings for a database.
#[apply(schema_de!)]
pub struct RawDatabaseConfig {
	/// Connection URL for the database. A postgres:// or postgresql:// URL uses Postgres; any other value is treated as a SQLite database.
	/// A file is read once at startup.
	#[cfg_attr(feature = "schema", schemars(extend("pattern" = r"\S")))]
	pub url: FileOrInline,
	/// Username for a Postgres `url` that does not contain credentials.
	/// A file is read once at startup.
	pub username: Option<FileOrInline>,
	/// Password for `username`. Surrounding whitespace is trimmed.
	/// A file is read once at startup.
	pub password: Option<FileOrInline>,
	/// Maximum number of connections to open in this database's connection pool. Defaults to 5.
	/// When the request log and config stores have matching database settings, they share one pool
	/// with this limit.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(range(min = 1)))]
	pub max_connections: Option<u32>,
}

/// Resolved connection settings for a database. `url` includes the credentials.
#[derive(Clone, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseConfig {
	#[serde(serialize_with = "crate::serdes::ser_redact")]
	pub url: String,
	pub max_connections: Option<u32>,
}

impl std::fmt::Debug for DatabaseConfig {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("DatabaseConfig")
			.field("url", &"<redacted>")
			.field("max_connections", &self.max_connections)
			.finish()
	}
}

/// Whether `url` selects the Postgres backend; any other url is treated as SQLite.
pub fn is_postgres_url(url: &str) -> bool {
	url.starts_with("postgres://") || url.starts_with("postgresql://")
}

#[derive(Clone, Debug)]
pub enum DatabasePool {
	Sqlite(SqlitePool),
	Postgres(PgPool),
}

/// Default pool size when `maxConnections` is not set in config.
const DEFAULT_MAX_CONNECTIONS: u32 = 5;

impl DatabasePool {
	pub async fn connect(url: &str) -> anyhow::Result<Self> {
		Self::connect_with_max_connections(url, None).await
	}

	pub async fn connect_with_max_connections(
		url: &str,
		max_connections: Option<u32>,
	) -> anyhow::Result<Self> {
		let max_connections = max_connections.unwrap_or(DEFAULT_MAX_CONNECTIONS);
		anyhow::ensure!(
			max_connections > 0,
			"database maxConnections must be greater than zero"
		);
		if is_postgres_url(url) {
			let pool = PgPoolOptions::new()
				.max_connections(max_connections)
				.connect(url)
				.await
				.context("failed to connect postgres database")?;
			return Ok(Self::Postgres(pool));
		}

		let options = url
			.parse::<SqliteConnectOptions>()
			.context("failed to parse sqlite database URL")?
			.create_if_missing(true)
			.journal_mode(SqliteJournalMode::Wal)
			.synchronous(SqliteSynchronous::Normal)
			.busy_timeout(Duration::from_secs(5));
		let pool = SqlitePoolOptions::new()
			.max_connections(max_connections)
			.connect_with(options)
			.await
			.context("failed to connect sqlite database")?;
		Ok(Self::Sqlite(pool))
	}
}
