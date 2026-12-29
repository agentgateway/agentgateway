use base64::Engine;
use htpasswd_verify_fork::Htpasswd;

use crate::http::Request;
use crate::http::auth::AuthorizationLocation;
use crate::proxy::ProxyError;
use crate::proxy::dtrace::{self};
use crate::{apply, *};

#[cfg(test)]
#[path = "basicauth_tests.rs"]
mod tests;

#[derive(thiserror::Error, Debug, Clone)]
pub enum Error {
	#[error("no basic authentication credentials found")]
	Missing { realm: String, proxy: bool },

	#[error("invalid credentials")]
	InvalidCredentials { realm: String, proxy: bool },
}

impl Error {
	pub fn realm(&self) -> &str {
		match self {
			Error::Missing { realm, .. } => realm,
			Error::InvalidCredentials { realm, .. } => realm,
		}
	}

	/// Whether the credentials were addressed to the gateway acting as a forward proxy, which
	/// requires a `407` + `Proxy-Authenticate` challenge instead of `401` + `WWW-Authenticate`.
	pub fn is_proxy(&self) -> bool {
		match self {
			Error::Missing { proxy, .. } => *proxy,
			Error::InvalidCredentials { proxy, .. } => *proxy,
		}
	}
}

/// Validation mode for Basic Auth.
#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "BasicAuthMode"))]
#[derive(Copy, PartialEq, Eq, Default)]
pub enum Mode {
	/// Require a valid username and password.
	/// This is the default option.
	#[default]
	Strict,
	/// Validate credentials when present.
	/// Warning: this allows requests without Basic Auth credentials.
	Optional,
}

#[apply(schema!)]
#[derive(::cel::DynamicType)]
pub struct Claims {
	pub username: Strng,
}

#[serde_with::serde_as]
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "LocalBasicAuth"))]
pub struct BasicAuthentication {
	/// Path to .htpasswd file containing user credentials
	#[serde(serialize_with = "ser_redact")]
	pub htpasswd: Arc<Htpasswd<'static>>,

	/// Realm name for the WWW-Authenticate header
	pub realm: Option<String>,

	/// Validation mode for basic authentication
	pub mode: Mode,

	#[serde(default = "default_authorization_location")]
	pub authorization_location: AuthorizationLocation,
}

fn default_realm() -> String {
	"Restricted".to_string()
}

const TRACE_POLICY_KIND: &str = "basic_auth";

impl BasicAuthentication {
	/// Create a new BasicAuthentication from htpasswd contents
	pub fn new(
		htpasswd: &str,
		realm: Option<String>,
		mode: Mode,
		authorization_location: AuthorizationLocation,
	) -> Self {
		let htpasswd = Htpasswd::new(htpasswd);

		Self {
			htpasswd: Arc::new(htpasswd),
			realm,
			mode,
			authorization_location,
		}
	}

	async fn verify(&self, req: &mut Request) -> Result<Option<Claims>, ProxyError> {
		let proxy = self.authorization_location.is_proxy_header();
		let Some(encoded_credentials) = self.authorization_location.extract(req) else {
			let missing = Error::Missing {
				realm: self.realm.clone().unwrap_or_else(default_realm),
				proxy,
			};
			if self.mode == Mode::Strict {
				dtrace::pol_result!(
					dtrace::Error,
					Apply,
					"rejected request because basic auth credentials are required but missing"
				);
				return Err(ProxyError::BasicAuthenticationFailure(missing));
			}
			// Preserve the challenge in case a later route requires Basic auth.
			req.extensions_mut().insert(missing);
			dtrace::pol_result!(
				dtrace::Info,
				Skip,
				"request has no basic auth credentials and auth mode is optional"
			);
			return Ok(None);
		};

		let invalid_credentials = || {
			ProxyError::BasicAuthenticationFailure(Error::InvalidCredentials {
				realm: self.realm.clone().unwrap_or_else(default_realm),
				proxy,
			})
		};
		let (username, password) = base64::engine::general_purpose::STANDARD
			.decode(encoded_credentials.as_ref())
			.ok()
			.and_then(|decoded| String::from_utf8(decoded).ok())
			.and_then(|decoded| {
				decoded
					.split_once(':')
					.map(|(username, password)| (username.to_owned(), password.to_owned()))
			})
			.ok_or_else(invalid_credentials)?;

		// Password hashing is CPU-bound and can take hundreds of milliseconds, so it runs on the
		// blocking pool to keep it off the async workers.
		let htpasswd = self.htpasswd.clone();
		let (username, valid) = tokio::task::spawn_blocking(move || {
			let valid = htpasswd.check(&username, &password);
			(username, valid)
		})
		.await
		.map_err(|_| invalid_credentials())?;

		if valid {
			// Authentication successful
			dtrace::pol_result!(
				dtrace::Info,
				Apply,
				"authenticated request as basic auth user {username}"
			);
			Ok(Some(Claims {
				username: username.into(),
			}))
		} else {
			dtrace::pol_result!(
				dtrace::Error,
				Apply,
				"rejected request because basic auth credentials are invalid"
			);
			Err(invalid_credentials())
		}
	}
}

impl crate::store::RequestPolicyTrait for BasicAuthentication {
	async fn apply(
		&self,
		_client: &crate::proxy::httpproxy::PolicyClient,
		_log: &mut crate::telemetry::log::RequestLog,
		req: &mut Request,
	) -> Result<crate::http::PolicyResponse, ProxyError> {
		let res = self.verify(req).await?;
		if let Some(claims) = res {
			self.authorization_location.remove(req)?;
			// Insert the claims into extensions so we can reference it later
			req.extensions_mut().insert(claims);
		}
		Ok(crate::http::PolicyResponse::default())
	}

	fn expressions(&self) -> impl Iterator<Item = &crate::cel::Expression> {
		self.authorization_location.expression().into_iter()
	}
}

impl std::fmt::Debug for BasicAuthentication {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("BasicAuthentication")
			.field("htpasswd", &"<redacted>")
			.field("realm", &self.realm)
			.field("mode", &self.mode)
			.field("authorization_location", &self.authorization_location)
			.finish()
	}
}
#[apply(schema_de!)]
pub struct LocalBasicAuth {
	/// User database in htpasswd format. Can be inline or loaded from a file.
	pub htpasswd: FileOrInline,

	/// Realm shown in the `WWW-Authenticate` response header when credentials are missing or invalid.
	#[serde(default)]
	pub realm: Option<String>,

	/// Controls whether requests must include valid Basic Auth credentials. Defaults to `strict`.
	#[serde(default)]
	pub mode: Mode,

	/// Where to read the Basic Auth credentials from in incoming requests.
	#[serde(default = "default_authorization_location")]
	pub authorization_location: AuthorizationLocation,
}

impl LocalBasicAuth {
	pub async fn try_into(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<BasicAuthentication> {
		Ok(BasicAuthentication::new(
			&crate::serdes::load_file_or_inline(&self.htpasswd, resources).await?,
			self.realm,
			self.mode,
			self.authorization_location,
		))
	}
}

fn default_authorization_location() -> AuthorizationLocation {
	AuthorizationLocation::basic_header()
}
