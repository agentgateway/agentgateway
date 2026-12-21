use std::time::{Duration, SystemTime};

use anyhow::Context;
use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
	SignableBody, SignableRequest, SignatureLocation, SigningSettings, sign,
};
use aws_sigv4::sign::v4::SigningParams;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{PgPool, SqlitePool};

use crate::http::auth::AwsAuth;
use crate::http::auth::aws::load_credentials_and_region;
use crate::{apply, client, schema};

/// Connection settings for a database.
#[apply(schema!)]
#[derive(Eq, PartialEq)]
pub struct DatabaseConfig {
	/// Connection URL for the database. A postgres:// or postgresql:// URL uses Postgres; any other value is treated as a SQLite database.
	#[serde(serialize_with = "crate::serdes::ser_redact")]
	#[cfg_attr(feature = "schema", schemars(pattern(r"\S")))]
	pub url: String,
	/// Maximum number of connections to open in this database's connection pool. Defaults to 5.
	/// When the request log and config stores have matching database settings, they share one pool
	/// with this limit.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(range(min = 1)))]
	pub max_connections: Option<u32>,
	/// Authentication to use instead of a password in the URL.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub auth: Option<DatabaseAuth>,
}

#[apply(schema!)]
#[derive(Eq, PartialEq)]
pub enum DatabaseAuth {
	/// Log in to Postgres with an AWS IAM authentication token, for example for Amazon RDS or an
	/// RDS Proxy.
	#[serde(rename = "aws")]
	Aws(AwsAuth),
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

/// IAM authentication tokens are valid for 15 minutes.
const AWS_TOKEN_LIFETIME: Duration = Duration::from_secs(15 * 60);
const AWS_TOKEN_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const AWS_TOKEN_RETRY_INTERVAL: Duration = Duration::from_secs(30);
const AWS_TOKEN_EXPIRY_MARGIN: Duration = Duration::from_secs(60);

impl DatabasePool {
	pub async fn connect(url: &str) -> anyhow::Result<Self> {
		Self::connect_with_max_connections(url, None).await
	}

	pub async fn connect_with_max_connections(
		url: &str,
		max_connections: Option<u32>,
	) -> anyhow::Result<Self> {
		Self::connect_with_aws_auth(url, max_connections, None).await
	}

	/// `client` sends the AWS credential requests for `cfg.auth`.
	pub async fn connect_with_config(
		cfg: &DatabaseConfig,
		client: &client::Client,
	) -> anyhow::Result<Self> {
		let aws = cfg
			.auth
			.as_ref()
			.map(|DatabaseAuth::Aws(aws)| (aws.clone(), client.clone()));
		Self::connect_with_aws_auth(&cfg.url, cfg.max_connections, aws).await
	}

	async fn connect_with_aws_auth(
		url: &str,
		max_connections: Option<u32>,
		aws: Option<(AwsAuth, client::Client)>,
	) -> anyhow::Result<Self> {
		let max_connections = max_connections.unwrap_or(DEFAULT_MAX_CONNECTIONS);
		anyhow::ensure!(
			max_connections > 0,
			"database maxConnections must be greater than zero"
		);
		if is_postgres_url(url) {
			let mut options = url
				.parse::<PgConnectOptions>()
				.context("failed to parse postgres database URL")?;
			let refresh = match aws {
				Some((auth, client)) => {
					let (token, expiry) = aws_token(&auth, &client, &options).await?;
					options = options.password(&token);
					Some((auth, client, expiry))
				},
				None => None,
			};
			let pool = PgPoolOptions::new()
				.max_connections(max_connections)
				.connect_with(options)
				.await
				.context("failed to connect postgres database")?;
			if let Some((auth, client, expiry)) = refresh {
				tokio::spawn(refresh_aws_token(pool.clone(), auth, client, expiry));
			}
			return Ok(Self::Postgres(pool));
		}
		anyhow::ensure!(
			aws.is_none(),
			"database authentication requires a postgres url"
		);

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

/// Signs a token for `options` and returns it with its expiry.
async fn aws_token(
	auth: &AwsAuth,
	client: &client::Client,
	options: &PgConnectOptions,
) -> anyhow::Result<(String, SystemTime)> {
	let (credentials, region) = load_credentials_and_region(client, auth).await?;
	let now = SystemTime::now();
	let token = rds_auth_token(
		&credentials,
		&region,
		options.get_host(),
		options.get_port(),
		options.get_username(),
		now,
	)?;
	let expiry = now + AWS_TOKEN_LIFETIME;
	Ok((
		token,
		credentials.expiry().map_or(expiry, |e| e.min(expiry)),
	))
}

/// Replaces the token for new connections until the pool is closed.
async fn refresh_aws_token(
	pool: PgPool,
	auth: AwsAuth,
	client: client::Client,
	expiry: SystemTime,
) {
	let mut delay = refresh_delay(expiry);
	while !pool.is_closed() {
		tokio::time::sleep(delay).await;
		let options = pool.connect_options();
		delay = match aws_token(&auth, &client, &options).await {
			Ok((token, expiry)) => {
				pool.set_connect_options(PgConnectOptions::clone(&options).password(&token));
				refresh_delay(expiry)
			},
			Err(e) => {
				tracing::warn!("failed to refresh database IAM token: {e:#}");
				AWS_TOKEN_RETRY_INTERVAL
			},
		};
	}
}

fn refresh_delay(expiry: SystemTime) -> Duration {
	let remaining = expiry.duration_since(SystemTime::now()).unwrap_or_default();
	AWS_TOKEN_REFRESH_INTERVAL
		.min(remaining.saturating_sub(AWS_TOKEN_EXPIRY_MARGIN))
		.max(Duration::from_secs(1))
}

/// Builds an IAM authentication token: a presigned `rds-db:connect` URL without the scheme.
fn rds_auth_token(
	creds: &Credentials,
	region: &str,
	host: &str,
	port: u16,
	user: &str,
	time: SystemTime,
) -> anyhow::Result<String> {
	let identity = creds.clone().into();
	let mut settings = SigningSettings::default();
	settings.signature_location = SignatureLocation::QueryParams;
	settings.expires_in = Some(AWS_TOKEN_LIFETIME);
	let params = SigningParams::builder()
		.identity(&identity)
		.region(region)
		.name("rds-db")
		.time(time)
		.settings(settings)
		.build()?
		.into();
	let user: String = url::form_urlencoded::byte_serialize(user.as_bytes()).collect();
	let url = format!("https://{host}:{port}/?Action=connect&DBUser={user}");
	let request = SignableRequest::new("GET", &url, std::iter::empty(), SignableBody::Bytes(&[]))?;
	let (instructions, _) = sign(request, &params)?.into_parts();
	let mut request = ::http::Request::get(&url).body(())?;
	instructions.apply_to_request_http1x(&mut request);
	Ok(
		request
			.uri()
			.to_string()
			.trim_start_matches("https://")
			.to_string(),
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_aws_auth() {
		let cfg: DatabaseConfig = serde_json::from_value(serde_json::json!({
			"url": "postgres://app@db.example.com/app",
			"auth": {"aws": {"region": "us-east-1"}},
		}))
		.unwrap();
		let Some(DatabaseAuth::Aws(AwsAuth::Implicit { region, .. })) = &cfg.auth else {
			panic!("unexpected auth: {:?}", cfg.auth);
		};
		assert_eq!(region.as_deref(), Some("us-east-1"));

		let cfg: DatabaseConfig = serde_json::from_value(serde_json::json!({
			"url": "postgres://app@db.example.com/app",
			"auth": {"aws": {"accessKeyId": "akid", "secretAccessKey": "secret"}},
		}))
		.unwrap();
		assert!(
			matches!(
				cfg.auth,
				Some(DatabaseAuth::Aws(AwsAuth::ExplicitConfig { .. }))
			),
			"{:?}",
			cfg.auth
		);
		assert_eq!(cfg.auth, cfg.auth.clone());
		let other: DatabaseAuth = serde_json::from_value(
			serde_json::json!({"aws": {"accessKeyId": "akid", "secretAccessKey": "other"}}),
		)
		.unwrap();
		assert_ne!(cfg.auth, Some(other));
	}

	#[test]
	fn rds_auth_token_matches_aws_sdk() {
		// Test vectors from the AWS SDK for Rust (aws-sdk-rds, src/auth_token.rs).
		let creds = Credentials::new("akid", "secret", None, None, "test");
		let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_724_709_600);
		let host = "prod-instance.us-east-1.rds.amazonaws.com";
		let token = rds_auth_token(&creds, "us-east-1", host, 3306, "peccy", time).unwrap();
		assert_eq!(
			token,
			"prod-instance.us-east-1.rds.amazonaws.com:3306/?Action=connect&DBUser=peccy&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=akid%2F20240826%2Fus-east-1%2Frds-db%2Faws4_request&X-Amz-Date=20240826T220000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=dd0cba843009474347af724090233265628ace491ea17ce3eb3da098b983ad89"
		);

		// The SDK leaves `~` unencoded. Both encodings sign the same user name.
		let token = rds_auth_token(
			&creds,
			"us-east-1",
			host,
			3306,
			"jane.doe~1@example.com",
			time,
		)
		.unwrap();
		assert!(
			token.contains("DBUser=jane.doe%7E1%40example.com&"),
			"{token}"
		);
		assert!(
			token.ends_with(
				"X-Amz-Signature=3e2137be167fc67421bd390ea91e3a3b78d87ce065570df861f06f79dea66ed0"
			),
			"{token}"
		);
		let token = rds_auth_token(&creds, "us-east-1", host, 3306, "app+ro", time).unwrap();
		assert!(token.contains("DBUser=app%2Bro&"), "{token}");

		let creds = Credentials::new("akid", "secret", Some("session+token".into()), None, "test");
		let token = rds_auth_token(&creds, "us-east-1", host, 3306, "peccy", time).unwrap();
		assert!(
			token.contains("X-Amz-Security-Token=session%2Btoken"),
			"{token}"
		);
	}

	#[test]
	fn refreshes_before_expiry() {
		for (remaining, delay) in [(900, 300), (180, 120), (90, 30), (61, 1), (10, 1)] {
			let expiry = SystemTime::now() + Duration::from_secs(remaining);
			assert_eq!(
				refresh_delay(expiry).as_secs_f64().round() as u64,
				delay,
				"{remaining}s left"
			);
		}
	}
}
