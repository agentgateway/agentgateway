use std::time::{Duration, SystemTime};

use anyhow::Context;
use aws_config::BehaviorVersion;
use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_sigv4::http_request::{
	SignableBody, SignableRequest, SignatureLocation, SigningSettings, sign,
};
use aws_sigv4::sign::v4::SigningParams;
use aws_types::region::Region;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{PgPool, SqlitePool};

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
	/// RDS Proxy. Credentials come from the ambient AWS configuration.
	#[serde(rename = "aws")]
	Aws(DatabaseAwsAuth),
}

#[apply(schema!)]
#[derive(Eq, PartialEq)]
pub struct DatabaseAwsAuth {
	/// AWS region of the database. Defaults to the ambient AWS region.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub region: Option<String>,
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
const AWS_CREDENTIALS_TIMEOUT: Duration = Duration::from_secs(30);

impl DatabasePool {
	pub async fn connect(url: &str) -> anyhow::Result<Self> {
		Self::connect_with_max_connections(url, None).await
	}

	pub async fn connect_with_max_connections(
		url: &str,
		max_connections: Option<u32>,
	) -> anyhow::Result<Self> {
		Self::connect_with_signer(url, max_connections, None).await
	}

	/// `client` sends the AWS credential requests for `cfg.auth`.
	pub async fn connect_with_config(
		cfg: &DatabaseConfig,
		client: &client::Client,
	) -> anyhow::Result<Self> {
		let signer = match &cfg.auth {
			Some(DatabaseAuth::Aws(aws)) => Some(AwsTokenSigner::new(aws, client).await?),
			None => None,
		};
		Self::connect_with_signer(&cfg.url, cfg.max_connections, signer).await
	}

	async fn connect_with_signer(
		url: &str,
		max_connections: Option<u32>,
		signer: Option<AwsTokenSigner>,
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
			let refresh = match signer {
				Some(mut signer) => {
					let (token, expiry) = signer.sign(&options).await?;
					options = options.password(&token);
					Some((signer, expiry))
				},
				None => None,
			};
			let pool = PgPoolOptions::new()
				.max_connections(max_connections)
				.connect_with(options)
				.await
				.context("failed to connect postgres database")?;
			if let Some((signer, expiry)) = refresh {
				tokio::spawn(refresh_aws_token(pool.clone(), signer, expiry));
			}
			return Ok(Self::Postgres(pool));
		}
		anyhow::ensure!(
			signer.is_none(),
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

/// Signs IAM authentication tokens, reusing AWS credentials while they outlive the token.
struct AwsTokenSigner {
	provider: SharedCredentialsProvider,
	region: String,
	credentials: Option<Credentials>,
}

impl AwsTokenSigner {
	async fn new(aws: &DatabaseAwsAuth, client: &client::Client) -> anyhow::Result<Self> {
		let loader =
			|| aws_config::defaults(BehaviorVersion::v2026_11_17()).http_client(client.clone());
		let mut sdk = loader().load().await;
		if sdk.region().is_none()
			&& let Some(region) = &aws.region
		{
			// Without an ambient region, credential providers such as web identity need one too.
			sdk = loader().region(Region::new(region.clone())).load().await;
		}
		Ok(Self {
			region: match &aws.region {
				Some(region) => region.clone(),
				None => sdk
					.region()
					.context("no AWS region configured for database authentication")?
					.to_string(),
			},
			provider: sdk
				.credentials_provider()
				.context("no AWS credentials provider found")?,
			credentials: None,
		})
	}

	/// Signs a new token for `options` and returns it with its expiry.
	async fn sign(&mut self, options: &PgConnectOptions) -> anyhow::Result<(String, SystemTime)> {
		let now = SystemTime::now();
		let expiry = now + AWS_TOKEN_LIFETIME;
		let credentials = match &mut self.credentials {
			Some(credentials) if credentials.expiry().is_none_or(|e| e >= expiry) => credentials,
			cached => cached.insert(
				tokio::time::timeout(AWS_CREDENTIALS_TIMEOUT, self.provider.provide_credentials())
					.await
					.context("timed out loading AWS credentials")??,
			),
		};
		let token = rds_auth_token(
			credentials,
			&self.region,
			options.get_host(),
			options.get_port(),
			options.get_username(),
			now,
		)?;
		let expiry = credentials.expiry().map_or(expiry, |e| e.min(expiry));
		Ok((token, expiry))
	}
}

/// Replaces the token for new connections until the pool is closed.
async fn refresh_aws_token(pool: PgPool, mut signer: AwsTokenSigner, expiry: SystemTime) {
	let mut delay = refresh_delay(expiry);
	while !pool.is_closed() {
		tokio::time::sleep(delay).await;
		let options = pool.connect_options();
		delay = match signer.sign(&options).await {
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
		.min(remaining)
		.max(AWS_TOKEN_RETRY_INTERVAL)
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
		assert_eq!(
			cfg.auth,
			Some(DatabaseAuth::Aws(DatabaseAwsAuth {
				region: Some("us-east-1".to_string()),
			}))
		);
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

	#[tokio::test]
	async fn signer_reuses_credentials_that_outlive_the_token() {
		let expiring = |id: &str, secs| {
			let expiry = SystemTime::now() + Duration::from_secs(secs);
			Credentials::new(id, "secret", None, Some(expiry), "test")
		};
		let options = PgConnectOptions::new()
			.host("db.example.com")
			.username("app");
		let mut signer = AwsTokenSigner {
			provider: SharedCredentialsProvider::new(expiring("fetched", 120)),
			region: "us-east-1".to_string(),
			credentials: Some(expiring("cached", 3600)),
		};
		let (token, expiry) = signer.sign(&options).await.unwrap();
		assert!(token.contains("X-Amz-Credential=cached%2F"), "{token}");
		assert_eq!(refresh_delay(expiry), AWS_TOKEN_REFRESH_INTERVAL);

		signer.credentials = Some(expiring("cached", 600));
		let (token, expiry) = signer.sign(&options).await.unwrap();
		assert!(token.contains("X-Amz-Credential=fetched%2F"), "{token}");
		assert!(refresh_delay(expiry) <= Duration::from_secs(120));
		assert_eq!(refresh_delay(SystemTime::now()), AWS_TOKEN_RETRY_INTERVAL);
	}
}
