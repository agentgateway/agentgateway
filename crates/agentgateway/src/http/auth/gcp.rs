use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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
		access_token: Option<AccessTokenCredentials>,
		raw: SecretString,
		credential_type: GcpCredentialType,
		id_tokens: Arc<Mutex<HashMap<String, Arc<credentials::idtoken::IDTokenCredentials>>>>,
		gdch_tokens: Arc<Mutex<HashMap<String, Arc<credentials::AccessTokenCredentials>>>>,
	},
	Invalid {
		reason: String,
	},
}

impl GcpCredential {
	pub(crate) fn new(raw: SecretString) -> anyhow::Result<Self> {
		let json = parse_credential_json(&raw)?;
		let credential_type = GcpCredentialType::from_json(&json)?;
		let access_token = match credential_type {
			GcpCredentialType::GdchServiceAccount => None,
			GcpCredentialType::Other => Some(build_access_token_credentials(json)?),
		};
		Ok(Self {
			state: GcpCredentialState::Valid {
				access_token,
				raw,
				credential_type,
				id_tokens: Default::default(),
				gdch_tokens: Default::default(),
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

static CREDS: Lazy<anyhow::Result<credentials::AccessTokenCredentials>> = Lazy::new(|| {
	credentials::Builder::default()
		.build_access_token_credentials()
		.map_err(Into::into)
});

fn creds() -> anyhow::Result<&'static credentials::AccessTokenCredentials> {
	match CREDS.as_ref() {
		Ok(creds) => Ok(creds),
		Err(e) => {
			let msg = format!("Failed to initialize credentials: {}", e);
			Err(anyhow::anyhow!(msg))
		},
	}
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

async fn explicit_access_token(credential: &GcpCredential) -> anyhow::Result<String> {
	let GcpCredentialState::Valid { access_token, .. } = &credential.state else {
		anyhow::bail!("GCP credential configuration is invalid");
	};
	let access_token = access_token.as_ref().ok_or_else(|| {
		anyhow!("GCP gdch_service_account credentials require idToken auth with an audience")
	})?;
	let token = access_token.access_token().await?;
	Ok(token.token)
}

enum IdTokenBuilder {
	UserAccount(credentials::idtoken::IDTokenCredentials),
	GdchServiceAccount(Value),
	Other,
}

static ID_TOKEN_BUILDER: Lazy<anyhow::Result<IdTokenBuilder>> =
	Lazy::new(|| match adc::adc_credential_type()? {
		adc::AdcCredentialType::AuthorizedUser(adc) => Ok(IdTokenBuilder::UserAccount(
			credentials::idtoken::user_account::Builder::new(adc).build()?,
		)),
		adc::AdcCredentialType::GdchServiceAccount(adc) => Ok(IdTokenBuilder::GdchServiceAccount(adc)),
		adc::AdcCredentialType::Other => Ok(IdTokenBuilder::Other),
	});

#[allow(clippy::type_complexity)]
static ID_TOKEN_CACHE: Lazy<
	Arc<Mutex<HashMap<String, Arc<credentials::idtoken::IDTokenCredentials>>>>,
> = Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));

#[allow(clippy::type_complexity)]
static GDCH_TOKEN_CACHE: Lazy<
	Arc<Mutex<HashMap<String, Arc<credentials::AccessTokenCredentials>>>>,
> = Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));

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

async fn explicit_id_token(aud: &str, credential: &GcpCredential) -> anyhow::Result<String> {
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
		return explicit_gdch_token(aud, credential).await;
	}

	let id_token_creds = {
		let mut cache_guard = id_tokens.lock().unwrap();
		if let Some(creds) = cache_guard.get(aud) {
			creds.clone()
		} else {
			let creds = Arc::new(build_id_token_credentials(aud, raw)?);
			cache_guard.insert(aud.to_string(), creds.clone());
			creds
		}
	};
	Ok(id_token_creds.id_token().await?)
}

async fn explicit_gdch_token(aud: &str, credential: &GcpCredential) -> anyhow::Result<String> {
	let GcpCredentialState::Valid {
		raw, gdch_tokens, ..
	} = &credential.state
	else {
		anyhow::bail!("GCP credential configuration is invalid");
	};
	let access_token_creds = {
		let mut cache_guard = gdch_tokens.lock().unwrap();
		if let Some(creds) = cache_guard.get(aud) {
			creds.clone()
		} else {
			let creds = Arc::new(build_gdch_access_token_credentials(aud, raw)?);
			cache_guard.insert(aud.to_string(), creds.clone());
			creds
		}
	};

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

async fn fetch_id_token(aud: &str) -> anyhow::Result<String> {
	match ID_TOKEN_BUILDER.as_ref() {
		Ok(creds) => match creds {
			IdTokenBuilder::UserAccount(c) => Ok(c.id_token().await?),
			IdTokenBuilder::GdchServiceAccount(adc) => {
				let cache = GDCH_TOKEN_CACHE.clone();
				let access_token_creds = {
					let mut cache_guard = cache.lock().unwrap();
					if !cache_guard.contains_key(aud) {
						let access_token_creds =
							credentials::gdch::Builder::new(aud, adc.clone()).build_access_token_credentials()?;
						let v = Arc::new(access_token_creds);
						cache_guard.insert(aud.to_string(), v.clone());
						v
					} else {
						cache_guard.get(aud).unwrap().clone()
					}
				};

				let token = access_token_creds.access_token().await?;
				Ok(token.token)
			},
			IdTokenBuilder::Other => {
				// Check cache first, get or create the IDTokenCredentials for this audience
				let cache = ID_TOKEN_CACHE.clone();
				let id_token_creds = {
					let mut cache_guard = cache.lock().unwrap();
					// Get or create the IDTokenCredentials for this audience
					if !cache_guard.contains_key(aud) {
						let id_token_creds = credentials::idtoken::Builder::new(aud)
							.with_include_email()
							.build()?;
						let v = Arc::new(id_token_creds);
						cache_guard.insert(aud.to_string(), v.clone());
						v
					} else {
						// Clone the Arc so we can drop the lock before awaiting
						cache_guard.get(aud).unwrap().clone()
					}
				};

				// IDTokenCredentials handles caching internally, so just call id_token()
				// Lock is dropped, so we can safely await
				Ok(id_token_creds.id_token().await?)
			},
		},
		Err(e) => {
			let msg = format!("Failed to initialize credentials: {}", e);
			Err(anyhow::anyhow!(msg))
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
					explicit_id_token(aud.as_ref(), credential),
				)
				.await
				.ctx("GCP ID token fetch timed out after 5s")
				.map_err(BackendAuthError::credential_provider)?
				.map_err(classify_gcp_credential_error)?,
				None => tokio::time::timeout(super::CLOUD_AUTH_TIMEOUT, fetch_id_token(aud.as_ref()))
					.await
					.ctx("GCP ID token fetch timed out after 5s")
					.map_err(BackendAuthError::credential_provider)?
					.map_err(classify_gcp_credential_error)?,
			}
		},
		GcpAuth::AccessToken { credential, .. } => match credential {
			Some(credential) => {
				tokio::time::timeout(super::CLOUD_AUTH_TIMEOUT, explicit_access_token(credential))
					.await
					.ctx("GCP access token fetch timed out after 5s")
					.map_err(BackendAuthError::credential_provider)?
					.map_err(classify_gcp_credential_error)?
			},
			None => {
				let credentials = creds().map_err(BackendAuthError::local)?;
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
