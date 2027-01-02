use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, anyhow};
use google_cloud_auth::credentials::{self, AccessTokenCredentials};
use google_cloud_auth::errors::CredentialsError;
use headers::HeaderMapExt;
use http::HeaderMap;
use once_cell::sync::Lazy;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::Value;
use tracing::trace;

use super::BackendAuthError;
use crate::serdes::{FileOrInline, schema};
use crate::types::agent::Target;
use crate::util::ErrorContext;
use crate::{apply, const_string, ser_redact};

const_string!(IdToken = "idToken");
const_string!(AccessToken = "accessToken");

// google-cloud-auth's TokenCache tracks token expiry with tokio::time::Instant
// (CLOCK_MONOTONIC on Linux), which does not advance while the host is suspended.
// When wall-clock time moves ahead of monotonic time by at least this threshold,
// we bump the epoch and rebuild cached credential handles so the next request
// fetches a fresh token instead of sending an expired one.
const CLOCK_DRIFT_THRESHOLD: Duration = Duration::from_secs(5);

struct ClockEpoch {
	wall: SystemTime,
	mono: Instant,
	epoch: u64,
}

impl ClockEpoch {
	fn new(wall: SystemTime, mono: Instant) -> Self {
		Self {
			wall,
			mono,
			epoch: 0,
		}
	}

	fn current(&mut self, wall: SystemTime, mono: Instant) -> u64 {
		let mono_elapsed = mono.saturating_duration_since(self.mono);
		match wall.duration_since(self.wall) {
			Ok(wall_elapsed) if wall_elapsed.saturating_sub(mono_elapsed) >= CLOCK_DRIFT_THRESHOLD => {
				self.epoch = self.epoch.wrapping_add(1);
				self.wall = wall;
				self.mono = mono;
			},
			Ok(wall_elapsed) if wall_elapsed >= mono_elapsed => {},
			_ => {
				self.wall = wall;
				self.mono = mono;
			},
		}
		self.epoch
	}
}

static CLOCK_EPOCH: Lazy<Mutex<ClockEpoch>> =
	Lazy::new(|| Mutex::new(ClockEpoch::new(SystemTime::now(), Instant::now())));

fn current_clock_epoch() -> u64 {
	CLOCK_EPOCH
		.lock()
		.unwrap_or_else(|e| e.into_inner())
		.current(SystemTime::now(), Instant::now())
}

struct EpochCache<T>(Mutex<Option<(u64, Arc<T>)>>);

impl<T> EpochCache<T> {
	const fn new() -> Self {
		Self(Mutex::new(None))
	}

	fn with_value(epoch: u64, value: T) -> Self {
		Self(Mutex::new(Some((epoch, Arc::new(value)))))
	}

	fn get_or_try_init(
		&self,
		epoch: u64,
		init: impl FnOnce() -> anyhow::Result<T>,
	) -> anyhow::Result<Arc<T>> {
		let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
		if let Some((cached_epoch, value)) = guard.as_ref()
			&& *cached_epoch == epoch
		{
			return Ok(value.clone());
		}
		let value = Arc::new(init()?);
		*guard = Some((epoch, value.clone()));
		Ok(value)
	}
}

struct EpochMap<V>(Mutex<(u64, HashMap<String, Arc<V>>)>);

impl<V> EpochMap<V> {
	fn new(epoch: u64) -> Self {
		Self(Mutex::new((epoch, HashMap::new())))
	}

	fn get_or_try_insert(
		&self,
		epoch: u64,
		key: &str,
		init: impl FnOnce() -> anyhow::Result<V>,
	) -> anyhow::Result<Arc<V>> {
		let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
		if guard.0 != epoch {
			guard.1.clear();
			guard.0 = epoch;
		}
		if let Some(value) = guard.1.get(key) {
			return Ok(value.clone());
		}
		let value = Arc::new(init()?);
		guard.1.insert(key.to_string(), value.clone());
		Ok(value)
	}
}

#[apply(schema!)]
#[serde(untagged)]
pub enum GcpAuth {
	/// Fetch an ID token, for services that verify the caller's identity, such as Cloud Run and IAP.
	#[serde(rename_all = "camelCase")]
	IdToken {
		r#type: IdToken,
		/// Audience for the token. If not set, the destination host will be used.
		audience: Option<String>,
		/// ADC-compatible Google credential JSON. If not set, Application Default Credentials are used.
		#[serde(
			default,
			serialize_with = "ser_redact",
			deserialize_with = "deser_optional_credential",
			skip_serializing_if = "Option::is_none"
		)]
		#[cfg_attr(feature = "schema", schemars(with = "Option<FileOrInline>"))]
		credential: Option<GcpCredential>,
	},
	/// Fetch an OAuth access token, for Google Cloud APIs.
	AccessToken {
		#[serde(default)]
		r#type: Option<AccessToken>,
		/// ADC-compatible Google credential JSON. If not set, Application Default Credentials are used.
		#[serde(
			default,
			serialize_with = "ser_redact",
			deserialize_with = "deser_optional_credential",
			skip_serializing_if = "Option::is_none"
		)]
		#[cfg_attr(feature = "schema", schemars(with = "Option<FileOrInline>"))]
		credential: Option<GcpCredential>,
	},
}

impl Default for GcpAuth {
	fn default() -> Self {
		Self::AccessToken {
			r#type: Default::default(),
			credential: Default::default(),
		}
	}
}

fn deser_optional_credential<'de, D>(deserializer: D) -> Result<Option<GcpCredential>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	Option::<FileOrInline>::deserialize(deserializer)?
		.map(|input| {
			crate::serdes::load_file_or_inline_during_parse(&input)
				.map(|s| SecretString::from(s.trim().to_string()))
				.map_err(|e| serde::de::Error::custom(e.to_string()))
				.and_then(|credential| {
					GcpCredential::new(credential).map_err(|e| serde::de::Error::custom(e.to_string()))
				})
		})
		.transpose()
}

#[derive(Clone)]
pub struct GcpCredential {
	state: GcpCredentialState,
}

#[derive(Clone)]
enum GcpCredentialState {
	Valid {
		access_token: Option<Arc<EpochCache<AccessTokenCredentials>>>,
		raw: SecretString,
		credential_type: GcpCredentialType,
		id_tokens: Arc<EpochMap<credentials::idtoken::IDTokenCredentials>>,
		gdch_tokens: Arc<EpochMap<credentials::AccessTokenCredentials>>,
	},
	Invalid {
		reason: String,
	},
}

impl GcpCredential {
	pub(crate) fn new(raw: SecretString) -> anyhow::Result<Self> {
		let json = parse_credential_json(&raw)?;
		let credential_type = GcpCredentialType::from_json(&json)?;
		let epoch = current_clock_epoch();
		let access_token = match credential_type {
			GcpCredentialType::GdchServiceAccount => None,
			GcpCredentialType::Other => Some(Arc::new(EpochCache::with_value(
				epoch,
				build_access_token_credentials(json)?,
			))),
		};
		Ok(Self {
			state: GcpCredentialState::Valid {
				access_token,
				raw,
				credential_type,
				id_tokens: Arc::new(EpochMap::new(epoch)),
				gdch_tokens: Arc::new(EpochMap::new(epoch)),
			},
		})
	}

	pub(crate) fn new_invalid(reason: String) -> Self {
		Self {
			state: GcpCredentialState::Invalid { reason },
		}
	}

	pub(crate) fn invalid_reason(&self) -> Option<&str> {
		match &self.state {
			GcpCredentialState::Invalid { reason } => Some(reason),
			GcpCredentialState::Valid { .. } => None,
		}
	}
}

pub(crate) fn sanitize_credential_error(error: &anyhow::Error) -> String {
	let message = error.to_string();
	if message.starts_with("failed to parse GCP credential JSON") {
		return "failed to parse GCP credential JSON".to_string();
	}
	if message.starts_with("unsupported GCP credential type:") {
		return "unsupported GCP credential type".to_string();
	}
	for cause in error.chain() {
		if let Some(json_error) = cause.downcast_ref::<serde_json::Error>()
			&& let Some(field) = json_error
				.to_string()
				.strip_prefix("missing field `")
				.and_then(|field| field.strip_suffix('`'))
			&& matches!(
				field,
				"client_email"
					| "private_key_id"
					| "private_key"
					| "project_id"
					| "client_id"
					| "client_secret"
					| "refresh_token"
					| "audience"
					| "subject_token_type"
					| "service_account_impersonation_url"
					| "source_credentials"
					| "credential_source"
			) {
			return format!("GCP credential is missing required field `{field}`");
		}
	}
	match message.as_str() {
		"GCP credential JSON missing `type` field"
		| "GCP credential JSON `type` field is not a string" => message,
		_ => "GCP credential could not be loaded".to_string(),
	}
}

impl std::fmt::Debug for GcpCredential {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("GcpCredential")
	}
}

static CREDS: EpochCache<credentials::AccessTokenCredentials> = EpochCache::new();

fn creds(epoch: u64) -> anyhow::Result<Arc<credentials::AccessTokenCredentials>> {
	CREDS.get_or_try_init(epoch, || {
		credentials::Builder::default()
			.build_access_token_credentials()
			.map_err(|e| anyhow!("Failed to initialize credentials: {e}"))
	})
}

fn parse_credential_json(credential: &SecretString) -> anyhow::Result<Value> {
	serde_json::from_str(credential.expose_secret()).context("failed to parse GCP credential JSON")
}

fn extract_credential_type(json: &Value) -> anyhow::Result<&str> {
	json
		.get("type")
		.ok_or_else(|| anyhow!("GCP credential JSON missing `type` field"))?
		.as_str()
		.ok_or_else(|| anyhow!("GCP credential JSON `type` field is not a string"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GcpCredentialType {
	GdchServiceAccount,
	Other,
}

impl GcpCredentialType {
	fn from_json(json: &Value) -> anyhow::Result<Self> {
		match extract_credential_type(json)? {
			"gdch_service_account" => Ok(Self::GdchServiceAccount),
			_ => Ok(Self::Other),
		}
	}
}

fn build_access_token_credentials(json: Value) -> anyhow::Result<AccessTokenCredentials> {
	match extract_credential_type(&json)? {
		"authorized_user" => {
			Ok(credentials::user_account::Builder::new(json).build_access_token_credentials()?)
		},
		"service_account" => {
			Ok(credentials::service_account::Builder::new(json).build_access_token_credentials()?)
		},
		"impersonated_service_account" => {
			Ok(credentials::impersonated::Builder::new(json).build_access_token_credentials()?)
		},
		"external_account" => {
			Ok(credentials::external_account::Builder::new(json).build_access_token_credentials()?)
		},
		"gdch_service_account" => Err(anyhow!(
			"GCP gdch_service_account credentials require idToken auth with an audience"
		)),
		cred_type => Err(anyhow!("unsupported GCP credential type: {cred_type}")),
	}
}

async fn explicit_access_token(credential: &GcpCredential, epoch: u64) -> anyhow::Result<String> {
	let GcpCredentialState::Valid {
		access_token, raw, ..
	} = &credential.state
	else {
		anyhow::bail!("GCP credential configuration is invalid");
	};
	let access_token_cache = access_token.as_ref().ok_or_else(|| {
		anyhow!("GCP gdch_service_account credentials require idToken auth with an audience")
	})?;
	let creds = access_token_cache.get_or_try_init(epoch, || {
		build_access_token_credentials(parse_credential_json(raw)?)
	})?;
	let token = creds.access_token().await?;
	Ok(token.token)
}

enum IdTokenBuilder {
	UserAccount(credentials::idtoken::IDTokenCredentials),
	GdchServiceAccount(Value),
	Other,
}

static ID_TOKEN_BUILDER: EpochCache<IdTokenBuilder> = EpochCache::new();

fn id_token_builder(epoch: u64) -> anyhow::Result<Arc<IdTokenBuilder>> {
	ID_TOKEN_BUILDER.get_or_try_init(epoch, || match adc::adc_credential_type()? {
		adc::AdcCredentialType::AuthorizedUser(adc) => Ok(IdTokenBuilder::UserAccount(
			credentials::idtoken::user_account::Builder::new(adc).build()?,
		)),
		adc::AdcCredentialType::GdchServiceAccount(adc) => Ok(IdTokenBuilder::GdchServiceAccount(adc)),
		adc::AdcCredentialType::Other => Ok(IdTokenBuilder::Other),
	})
}

static ID_TOKEN_CACHE: Lazy<EpochMap<credentials::idtoken::IDTokenCredentials>> =
	Lazy::new(|| EpochMap::new(0));

static GDCH_TOKEN_CACHE: Lazy<EpochMap<credentials::AccessTokenCredentials>> =
	Lazy::new(|| EpochMap::new(0));

fn build_id_token_credentials(
	aud: &str,
	credential: &SecretString,
) -> anyhow::Result<credentials::idtoken::IDTokenCredentials> {
	let json = parse_credential_json(credential)?;
	match extract_credential_type(&json)? {
		"authorized_user" => Ok(credentials::idtoken::user_account::Builder::new(json).build()?),
		"service_account" => {
			Ok(credentials::idtoken::service_account::Builder::new(aud, json).build()?)
		},
		"impersonated_service_account" => Ok(
			credentials::idtoken::impersonated::Builder::new(aud, json)
				.with_include_email()
				.build()?,
		),
		"external_account" => Err(anyhow!(
			"GCP external_account credentials do not support idToken auth"
		)),
		cred_type => Err(anyhow!("unsupported GCP credential type: {cred_type}")),
	}
}

async fn explicit_id_token(
	aud: &str,
	credential: &GcpCredential,
	epoch: u64,
) -> anyhow::Result<String> {
	let GcpCredentialState::Valid {
		raw,
		credential_type,
		id_tokens,
		..
	} = &credential.state
	else {
		anyhow::bail!("GCP credential configuration is invalid");
	};
	if *credential_type == GcpCredentialType::GdchServiceAccount {
		return explicit_gdch_token(aud, credential, epoch).await;
	}

	let id_token_creds =
		id_tokens.get_or_try_insert(epoch, aud, || build_id_token_credentials(aud, raw))?;
	Ok(id_token_creds.id_token().await?)
}

async fn explicit_gdch_token(
	aud: &str,
	credential: &GcpCredential,
	epoch: u64,
) -> anyhow::Result<String> {
	let GcpCredentialState::Valid {
		raw, gdch_tokens, ..
	} = &credential.state
	else {
		anyhow::bail!("GCP credential configuration is invalid");
	};
	let access_token_creds =
		gdch_tokens.get_or_try_insert(epoch, aud, || build_gdch_access_token_credentials(aud, raw))?;
	let token = access_token_creds.access_token().await?;
	Ok(token.token)
}

fn build_gdch_access_token_credentials(
	aud: &str,
	credential: &SecretString,
) -> anyhow::Result<credentials::AccessTokenCredentials> {
	let json = parse_credential_json(credential)?;
	credentials::gdch::Builder::new(aud, json)
		.build_access_token_credentials()
		.map_err(anyhow::Error::from)
}

async fn fetch_id_token(aud: &str, epoch: u64) -> anyhow::Result<String> {
	let builder =
		id_token_builder(epoch).map_err(|e| anyhow!("Failed to initialize credentials: {e}"))?;
	match builder.as_ref() {
		IdTokenBuilder::UserAccount(c) => Ok(c.id_token().await?),
		IdTokenBuilder::GdchServiceAccount(adc) => {
			let access_token_creds = GDCH_TOKEN_CACHE.get_or_try_insert(epoch, aud, || {
				Ok(credentials::gdch::Builder::new(aud, adc.clone()).build_access_token_credentials()?)
			})?;
			let token = access_token_creds.access_token().await?;
			Ok(token.token)
		},
		IdTokenBuilder::Other => {
			let id_token_creds = ID_TOKEN_CACHE.get_or_try_insert(epoch, aud, || {
				Ok(
					credentials::idtoken::Builder::new(aud)
						.with_include_email()
						.build()?,
				)
			})?;
			Ok(id_token_creds.id_token().await?)
		},
	}
}

pub(super) async fn insert_token(
	g: &GcpAuth,
	call_target: &Target,
	hm: &mut HeaderMap,
) -> Result<(), BackendAuthError> {
	let token = fetch_token(g, call_target).await?;
	insert_provider_token(&token, hm)?;
	trace!("attached GCP token");
	Ok(())
}

pub(super) async fn fetch_token(
	g: &GcpAuth,
	call_target: &Target,
) -> Result<String, BackendAuthError> {
	let credential = match g {
		GcpAuth::IdToken { credential, .. } | GcpAuth::AccessToken { credential, .. } => credential,
	};
	if let Some(reason) = credential
		.as_ref()
		.and_then(|credential| credential.invalid_reason())
	{
		tracing::debug!(error = %reason, "rejecting request: GCP credential configuration is invalid");
		return Err(BackendAuthError::Local(anyhow!(
			"GCP credential configuration is invalid"
		)));
	}
	let epoch = current_clock_epoch();
	let token = match g {
		GcpAuth::IdToken {
			audience,
			credential,
			..
		} => {
			let aud = match (audience, call_target) {
				(Some(aud), _) => Cow::Borrowed(aud.as_str()),
				(None, Target::Hostname(host, _)) => Cow::Owned(format!("https://{host}")),
				_ => {
					return Err(BackendAuthError::Local(anyhow!(
						"idToken auth requires a hostname target or explicit audience"
					)));
				},
			};
			match credential {
				Some(credential) => tokio::time::timeout(
					super::CLOUD_AUTH_TIMEOUT,
					explicit_id_token(aud.as_ref(), credential, epoch),
				)
				.await
				.ctx("GCP ID token fetch timed out after 5s")
				.map_err(BackendAuthError::credential_provider)?
				.map_err(classify_gcp_credential_error)?,
				None => tokio::time::timeout(
					super::CLOUD_AUTH_TIMEOUT,
					fetch_id_token(aud.as_ref(), epoch),
				)
				.await
				.ctx("GCP ID token fetch timed out after 5s")
				.map_err(BackendAuthError::credential_provider)?
				.map_err(classify_gcp_credential_error)?,
			}
		},
		GcpAuth::AccessToken { credential, .. } => match credential {
			Some(credential) => tokio::time::timeout(
				super::CLOUD_AUTH_TIMEOUT,
				explicit_access_token(credential, epoch),
			)
			.await
			.ctx("GCP access token fetch timed out after 5s")
			.map_err(BackendAuthError::credential_provider)?
			.map_err(classify_gcp_credential_error)?,
			None => {
				let credentials = creds(epoch).map_err(BackendAuthError::local)?;
				let token = tokio::time::timeout(super::CLOUD_AUTH_TIMEOUT, credentials.access_token())
					.await
					.ctx("GCP access token fetch timed out after 5s")
					.map_err(BackendAuthError::credential_provider)?
					.map_err(|error| classify_gcp_credential_error(error.into()))?;
				token.token
			},
		},
	};
	Ok(token)
}

fn insert_provider_token(token: &str, headers: &mut HeaderMap) -> Result<(), BackendAuthError> {
	let header =
		headers::Authorization::bearer(token).map_err(BackendAuthError::credential_provider)?;
	headers.typed_insert(header);
	Ok(())
}

fn classify_gcp_credential_error(error: anyhow::Error) -> BackendAuthError {
	if error
		.downcast_ref::<CredentialsError>()
		.is_some_and(CredentialsError::is_transient)
	{
		BackendAuthError::CredentialProvider(error)
	} else {
		BackendAuthError::Local(error)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn classifies_gcp_credential_errors() {
		for (transient, expect_provider) in [(true, true), (false, false)] {
			let error = anyhow::Error::new(CredentialsError::from_msg(transient, "test error"));
			let classified = classify_gcp_credential_error(error);
			assert_eq!(
				matches!(classified, BackendAuthError::CredentialProvider(_)),
				expect_provider
			);
		}
	}

	#[test]
	fn classifies_malformed_gcp_token_as_provider_failure() {
		assert!(matches!(
			insert_provider_token("invalid\ntoken", &mut HeaderMap::new()),
			Err(BackendAuthError::CredentialProvider(_))
		));
	}

	#[tokio::test]
	async fn invalid_explicit_credential_rejects_without_changing_caller_auth() {
		for auth in [
			GcpAuth::AccessToken {
				r#type: Some(AccessToken),
				credential: Some(GcpCredential::new_invalid("invalid credential".to_string())),
			},
			GcpAuth::IdToken {
				r#type: IdToken,
				audience: Some("https://aud.example".to_string()),
				credential: Some(GcpCredential::new_invalid("invalid credential".to_string())),
			},
		] {
			let mut headers = HeaderMap::new();
			headers.insert(
				http::header::AUTHORIZATION,
				http::HeaderValue::from_static("Bearer caller-token"),
			);

			let err = insert_token(&auth, &Target::from(("backend.example", 443)), &mut headers)
				.await
				.expect_err("invalid credentials must reject requests");
			assert!(matches!(err, BackendAuthError::Local(_)));
			assert_eq!(
				headers.get(http::header::AUTHORIZATION).unwrap(),
				"Bearer caller-token"
			);
		}
	}

	#[tokio::test]
	async fn invalid_gdch_credential_fails_before_token_fetch() {
		let credential = GcpCredential::new(SecretString::from(r#"{"type":"gdch_service_account"}"#))
			.expect("GDCH credentials are parsed lazily");
		let auth = GcpAuth::IdToken {
			r#type: IdToken,
			audience: Some("https://aud.example".to_string()),
			credential: Some(credential),
		};
		let mut headers = HeaderMap::new();
		let err = insert_token(&auth, &Target::from(("backend.example", 443)), &mut headers)
			.await
			.expect_err("incomplete GDCH credentials must fail");
		assert!(matches!(err, BackendAuthError::Local(_)));
		assert!(headers.get(http::header::AUTHORIZATION).is_none());
	}

	#[test]
	fn credential_error_sanitization_does_not_echo_json_values() {
		let missing_type = GcpCredential::new(SecretString::from("{}"))
			.expect_err("a credential without type must fail");
		assert_eq!(
			sanitize_credential_error(&missing_type),
			"GCP credential JSON missing `type` field"
		);

		let malformed =
			GcpCredential::new(SecretString::from("{MARKER")).expect_err("malformed JSON must fail");
		assert_eq!(
			sanitize_credential_error(&malformed),
			"failed to parse GCP credential JSON"
		);

		let missing = GcpCredential::new(SecretString::from(r#"{"type":"service_account"}"#))
			.expect_err("incomplete service account must fail");
		assert_eq!(
			sanitize_credential_error(&missing),
			"GCP credential is missing required field `client_email`"
		);

		let unsupported = GcpCredential::new(SecretString::from(r#"{"type":"MARKER"}"#))
			.expect_err("unsupported credential type must fail");
		let sanitized = sanitize_credential_error(&unsupported);
		assert_eq!(sanitized, "unsupported GCP credential type");
		assert!(!sanitized.contains("MARKER"));

		let invalid_type = GcpCredential::new(SecretString::from(
			r#"{"type":"external_account","audience":"a","subject_token_type":"b","token_url":"https://token.example","credential_source":"MARKER"}"#,
		))
		.expect_err("invalid credential_source type must fail");
		let sanitized = sanitize_credential_error(&invalid_type);
		assert_eq!(sanitized, "GCP credential could not be loaded");
		assert!(!sanitized.contains("MARKER"));

		#[derive(Debug, Deserialize)]
		#[allow(dead_code)]
		struct RequiresNonAllowlistedField {
			internal_only: String,
		}
		let non_allowlisted_missing = anyhow::Error::from(
			serde_json::from_value::<RequiresNonAllowlistedField>(serde_json::json!({}))
				.expect_err("the required field must be missing"),
		);
		let sanitized = sanitize_credential_error(&non_allowlisted_missing);
		assert_eq!(sanitized, "GCP credential could not be loaded");
		assert!(!sanitized.contains("internal_only"));
	}

	#[test]
	fn clock_epoch_bumps_when_wall_clock_jumps_past_monotonic_clock() {
		let wall0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
		let mono0 = Instant::now();
		let mut tracker = ClockEpoch::new(wall0, mono0);

		// Normal progress: wall and monotonic advance together.
		assert_eq!(
			tracker.current(
				wall0 + Duration::from_secs(300),
				mono0 + Duration::from_secs(300)
			),
			0
		);

		// Simulated 35-second suspend: wall jumps ahead while monotonic stands still.
		let wall1 = wall0 + Duration::from_secs(300 + 35);
		let mono1 = mono0 + Duration::from_secs(300);
		assert_eq!(tracker.current(wall1, mono1), 1);

		// Normal progress after resume keeps the new epoch.
		assert_eq!(
			tracker.current(
				wall1 + Duration::from_secs(30),
				mono1 + Duration::from_secs(30)
			),
			1
		);
	}

	#[test]
	fn clock_epoch_accumulates_short_suspends_and_reanchors_backward_steps() {
		let wall0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
		let mono0 = Instant::now();
		let mut tracker = ClockEpoch::new(wall0, mono0);

		// Two 3-second drifts stay below threshold individually, then cross 5s together.
		let wall1 = wall0 + Duration::from_secs(3);
		assert_eq!(tracker.current(wall1, mono0), 0);
		let wall2 = wall1 + Duration::from_secs(3);
		assert_eq!(tracker.current(wall2, mono0), 1);

		// Backward wall-clock step re-anchors without bumping, so a subsequent 6s suspend still triggers.
		let wall3 = wall2 - Duration::from_secs(20);
		assert_eq!(tracker.current(wall3, mono0), 1);
		let wall4 = wall3 + Duration::from_secs(6);
		assert_eq!(tracker.current(wall4, mono0), 2);
	}

	#[tokio::test]
	async fn explicit_access_token_rebuilds_credential_on_epoch_change() {
		use std::sync::atomic::{AtomicUsize, Ordering};

		use wiremock::matchers::{method, path};
		use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

		struct CountingTokenResponder(AtomicUsize);
		impl Respond for CountingTokenResponder {
			fn respond(&self, _request: &Request) -> ResponseTemplate {
				let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
				ResponseTemplate::new(200).set_body_json(serde_json::json!({
					"access_token": format!("access-token-{n}"),
					"expires_in": 3600,
					"token_type": "Bearer",
				}))
			}
		}

		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.and(path("/token"))
			.respond_with(CountingTokenResponder(AtomicUsize::new(0)))
			.expect(2)
			.mount(&server)
			.await;

		let raw = serde_json::json!({
			"type": "authorized_user",
			"client_id": "client-id",
			"client_secret": "client-secret",
			"refresh_token": "refresh-token",
			"token_uri": format!("{}/token", server.uri()),
		});
		let cred = GcpCredential::new(SecretString::from(raw.to_string())).expect("valid credential");
		let cloned = cred.clone();
		let epoch = current_clock_epoch();

		assert_eq!(
			explicit_access_token(&cred, epoch).await.unwrap(),
			"access-token-1"
		);
		assert_eq!(
			explicit_access_token(&cloned, epoch).await.unwrap(),
			"access-token-1"
		);
		assert_eq!(
			explicit_access_token(&cloned, epoch + 1).await.unwrap(),
			"access-token-2"
		);
		assert_eq!(
			explicit_access_token(&cred, epoch + 1).await.unwrap(),
			"access-token-2"
		);
	}

	#[tokio::test]
	async fn explicit_id_token_clears_audience_cache_on_epoch_change() {
		use std::sync::atomic::{AtomicUsize, Ordering};

		use wiremock::matchers::{method, path};
		use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

		struct CountingIdTokenResponder(AtomicUsize);
		impl Respond for CountingIdTokenResponder {
			fn respond(&self, _request: &Request) -> ResponseTemplate {
				let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
				ResponseTemplate::new(200).set_body_json(serde_json::json!({
					"access_token": format!("access-token-{n}"),
					"id_token": format!("id-token-{n}"),
					"expires_in": 3600,
					"token_type": "Bearer",
				}))
			}
		}

		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.and(path("/token"))
			.respond_with(CountingIdTokenResponder(AtomicUsize::new(0)))
			.expect(2)
			.mount(&server)
			.await;

		let raw = serde_json::json!({
			"type": "authorized_user",
			"client_id": "client-id",
			"client_secret": "client-secret",
			"refresh_token": "refresh-token",
			"token_uri": format!("{}/token", server.uri()),
		});
		let cred = GcpCredential::new(SecretString::from(raw.to_string())).expect("valid credential");
		let cloned = cred.clone();
		let epoch = current_clock_epoch();

		assert_eq!(
			explicit_id_token("https://aud.example", &cred, epoch)
				.await
				.unwrap(),
			"id-token-1"
		);
		assert_eq!(
			explicit_id_token("https://aud.example", &cloned, epoch)
				.await
				.unwrap(),
			"id-token-1"
		);
		assert_eq!(
			explicit_id_token("https://aud.example", &cloned, epoch + 1)
				.await
				.unwrap(),
			"id-token-2"
		);
		assert_eq!(
			explicit_id_token("https://aud.example", &cred, epoch + 1)
				.await
				.unwrap(),
			"id-token-2"
		);
	}
}

// The SDK doesn't make it easy to use idtokens with user ADC. See https://github.com/googleapis/google-cloud-rust/issues/4215
// To allow this (for development use cases primarily), we copy-paste some of their code.
pub(crate) mod adc {
	use std::io;
	use std::path::PathBuf;

	use anyhow::anyhow;
	use serde_json::Value;

	pub(crate) fn adc_path() -> Option<PathBuf> {
		if let Ok(path) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS") {
			return Some(path.into());
		}
		Some(adc_well_known_path()?.into())
	}

	fn extract_credential_type(json: &Value) -> anyhow::Result<&str> {
		json
			.get("type")
			.ok_or_else(|| anyhow!("no `type` field found."))?
			.as_str()
			.ok_or_else(|| anyhow!("`type` field is not a string."))
	}

	pub enum AdcCredentialType {
		AuthorizedUser(Value),
		GdchServiceAccount(Value),
		Other,
	}

	pub fn adc_credential_type() -> anyhow::Result<AdcCredentialType> {
		let adc = load_adc()?;
		match adc {
			None => Ok(AdcCredentialType::Other),
			Some(d) => {
				let cred = extract_credential_type(&d)?;
				match cred {
					"authorized_user" => Ok(AdcCredentialType::AuthorizedUser(d)),
					"gdch_service_account" => Ok(AdcCredentialType::GdchServiceAccount(d)),
					_ => Ok(AdcCredentialType::Other),
				}
			},
		}
	}

	fn load_adc() -> anyhow::Result<Option<serde_json::Value>> {
		let Some(adc) = match adc_path() {
			None => Ok(None),
			Some(path) => match fs_err::read_to_string(&path) {
				Ok(contents) => Ok(Some(contents)),
				Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
				Err(e) => Err(anyhow::Error::new(e)),
			},
		}?
		else {
			return Ok(None);
		};
		Ok(serde_json::from_str(&adc)?)
	}

	/// The well-known path to ADC on Windows, as specified in [AIP-4113].
	#[cfg(target_os = "windows")]
	fn adc_well_known_path() -> Option<String> {
		std::env::var("APPDATA")
			.ok()
			.map(|root| root + "/gcloud/application_default_credentials.json")
	}

	/// The well-known path to ADC on Linux and Mac, as specified in [AIP-4113].
	#[cfg(not(target_os = "windows"))]
	fn adc_well_known_path() -> Option<String> {
		std::env::var("HOME")
			.ok()
			.map(|root| root + "/.config/gcloud/application_default_credentials.json")
	}
}
