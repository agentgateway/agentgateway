use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use jsonwebtoken::jwk::JwkSet;
use secrecy::SecretString;

use super::{
	ClientConfig, CookieSecureMode, Error, OidcPolicy, PolicyId, Provider, ProviderEndpoint,
	RedirectUri, SameSiteMode, SessionConfig, dedupe_scopes, session,
};
use crate::http::auth::oauth::{OAuthClientAuthMethod, PrivateKeyJwt};
use crate::http::oauth::{
	TokenEndpointAuth, openid_configuration_metadata_url, parse_token_endpoint_auth_methods,
};
use crate::serdes::FileInlineOrRemote;
use crate::{apply, schema, schema_de};

#[derive(Debug, serde::Deserialize)]
struct OidcDiscoveryDocument {
	issuer: String,
	authorization_endpoint: String,
	token_endpoint: String,
	jwks_uri: String,
	#[serde(default)]
	token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// Provider metadata with every remote source already loaded.
pub(crate) struct PreparedOidcProvider {
	pub issuer: String,
	pub authorization_endpoint: ProviderEndpoint,
	pub token_endpoint: ProviderEndpoint,
	pub id_token_jwks: JwkSet,
}

/// An OIDC policy with every remote source already loaded and its endpoints validated.
pub(crate) struct PreparedOidcPolicy {
	pub provider: PreparedOidcProvider,
	pub client: ClientConfig,
	pub redirect_uri: RedirectUri,
	pub scopes: Vec<String>,
	pub authorization_params: BTreeMap<String, String>,
	pub session_ttl: Option<Duration>,
	pub login: Option<OidcLogin>,
	pub logout: Option<OidcLogout>,
	pub credentials: OidcCredentials,
	pub bearer_audiences: Option<Vec<String>>,
}

/// Credentials an OIDC policy accepts.
#[apply(schema!)]
#[derive(Copy, Default, PartialEq, Eq)]
pub enum OidcCredentials {
	/// Only browser sessions established through the policy's login flow.
	#[default]
	Session,
	/// Browser sessions, or a JWT sent as `Authorization: Bearer <token>`.
	/// This lets non-browser clients authenticate with a token obtained from the provider directly.
	/// Bearer tokens must be signed by the issuer and have an `aud` matching one of
	/// `bearer.audiences` (default: `clientId`). To restrict claims, use `authorization`, for example
	/// `!has(jwt.azp) || jwt.azp == "<client-id>"`.
	SessionOrBearer,
	/// Like `sessionOrBearer`, but lets unauthenticated non-navigation requests continue to later
	/// policies with their credentials intact. Browser navigations retain the normal login behavior.
	///
	/// **Warning:** Pair this mode with `authorization` or another enforcement point.
	Permissive,
	/// Identify requests from a browser session or bearer JWT when present, but never reject or
	/// redirect them. Login starts only at the configured `login.path`.
	///
	/// Use this on a gateway, with features choosing accepted credentials through
	/// `requireAuthentication`.
	Passive,
}

/// Optional browser login entry point and unauthenticated redirect destination.
#[apply(schema!)]
pub struct OidcLogin {
	/// Local endpoint that starts OAuth, for example `/auth/login`. Point your sign-in
	/// link here, optionally with `?returnTo=/app` to choose the destination after login.
	/// `returnTo` must be a safe local path and defaults to `/`.
	/// This endpoint is handled by the policy, not forwarded to your application.
	pub path: String,
	/// Local page to redirect unauthenticated browser navigations to, for example
	/// `/login`. This happens BEFORE authentication; it is not the OAuth callback or
	/// the destination after successful login. The gateway appends `returnTo` so your
	/// page can preserve it in its sign-in link to `login.path`.
	/// Serve this page and its assets on routes that bypass authentication, using a
	/// conditional policy or separate routes. This setting does not make them public.
	/// Fetch requests receive 401 with this destination in the Location header.
	/// If omitted, unauthenticated navigations start OAuth directly.
	#[serde(default)]
	pub redirect: Option<String>,
}

/// Optional local-session logout endpoint and destination.
#[apply(schema!)]
pub struct OidcLogout {
	/// Local endpoint that clears this policy's session and login transaction cookies,
	/// for example `/auth/logout`. Submit a POST from the callback URI's origin;
	/// requests without a matching Origin header are rejected. The policy handles
	/// this endpoint even when there is no valid session. This does not log out of
	/// the identity provider or revoke tokens.
	pub path: String,
	/// Local destination for the 303 redirect AFTER logout, for example `/signed-out`.
	/// Defaults to `login.redirect` if configured, otherwise `/`. Make the destination
	/// public through routing or a conditional policy; a protected destination can
	/// immediately start another OAuth login using the existing identity-provider session.
	#[serde(default)]
	pub redirect: Option<String>,
}

/// Validation settings for JWTs sent in the Authorization header.
#[apply(schema_de!)]
pub struct OidcBearer {
	/// Accepted bearer token audiences.
	#[cfg_attr(feature = "schema", schemars(length(min = 1), inner(length(min = 1))))]
	pub audiences: Vec<String>,
}

/// Browser-based OIDC authentication policy.
///
/// Explicit mode is still OIDC: it supplies provider metadata manually instead of using discovery.
/// Unauthenticated document navigations redirect to the provider login flow. Browser requests
/// positively identified as non-navigation requests return 401 so the caller can initiate a
/// document navigation.
///
/// Concurrent session refreshes are coalesced per gateway replica, with results reused for
/// 30 seconds; temporary failures are cached for one second. With multiple replicas, configure
/// the provider's refresh-token reuse grace period (for example, Okta's rotation grace period)
/// to accommodate concurrent refreshes. A late rejection from another replica can otherwise
/// clear a newly rotated refresh cookie.
///
/// Session refresh requires the provider to return a new `id_token` in each refresh response.
/// Providers that omit it require the user to sign in again when the stored ID token expires.
#[apply(schema_de!)]
pub struct LocalOidcConfig {
	/// Issuer used for discovery and ID token validation.
	pub issuer: String,

	/// Optional discovery document override. If omitted, discovery uses
	/// `${issuer}/.well-known/openid-configuration`.
	#[serde(default)]
	pub discovery: Option<FileInlineOrRemote>,

	/// Authorization endpoint used to start the browser login flow.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub authorization_endpoint: Option<ProviderEndpoint>,

	/// Token endpoint used to exchange the authorization code.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub token_endpoint: Option<ProviderEndpoint>,

	/// Token endpoint client authentication method for explicit provider configuration.
	///
	/// Discovery mode derives this from provider metadata. Explicit mode defaults to
	/// `clientSecretBasic` when omitted.
	#[serde(default)]
	pub token_endpoint_auth: Option<TokenEndpointAuth>,

	/// JWKS source used to validate ID tokens and bearer JWTs.
	#[serde(default)]
	pub jwks: Option<FileInlineOrRemote>,

	/// OAuth2 client identifier used for authorization and token exchange.
	pub client_id: String,

	/// OAuth2 client secret used for token exchange.
	/// Mutually exclusive with `privateKeyJwt`.
	#[serde(
		default,
		serialize_with = "crate::serdes::ser_redact",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub client_secret: Option<SecretString>,

	/// RFC 7523 `private_key_jwt` client authentication for token exchange.
	/// Mutually exclusive with `clientSecret`.
	#[serde(default)]
	pub private_key_jwt: Option<PrivateKeyJwt>,

	/// Absolute callback URI handled by the gateway.
	/// Unauthenticated document navigations are redirected back through this login flow.
	#[serde(rename = "redirectURI")]
	pub redirect_uri: String,

	/// Additional OAuth2 scopes to request. `openid` is always included. Add `offline_access` when
	/// the provider requires it to issue a refresh token; returned refresh tokens are used
	/// automatically.
	#[serde(default)]
	pub scopes: Vec<String>,

	/// Additional query parameters for the authorization request, for example
	/// `{access_type: offline, prompt: consent}` to get a refresh token from Google. Parameters the
	/// gateway sets itself, such as `scope`, `state`, or `redirect_uri`, cannot be overridden.
	#[serde(default)]
	pub authorization_params: BTreeMap<String, String>,

	/// Lifetime of the browser session cookie. Defaults to 7 days.
	/// The effective expiry is capped at the ID token's `exp`.
	#[serde(default, with = "crate::serdes::serde_dur_option")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub session_ttl: Option<Duration>,

	/// Optional explicit login endpoint and pre-login redirect. Omit for automatic OAuth login.
	#[serde(default)]
	pub login: Option<OidcLogin>,

	/// Optional logout endpoint. Independent of login; omit to disable the logout endpoint.
	#[serde(default)]
	pub logout: Option<OidcLogout>,

	/// Credentials accepted for authentication. Defaults to `session`, or `sessionOrBearer`
	/// for `ui.policies.oidc`.
	#[serde(default)]
	pub credentials: Option<OidcCredentials>,

	/// Bearer token validation for `sessionOrBearer`, `permissive`, and `passive`.
	/// When omitted, bearer tokens must include `clientId` in their audience.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub bearer: Option<OidcBearer>,
}

struct DiscoveredProviderMetadata {
	authorization_endpoint: ProviderEndpoint,
	token_endpoint: ProviderEndpoint,
	token_endpoint_auth_methods_supported: Option<Vec<String>>,
	jwks: FileInlineOrRemote,
}

enum ClientAuthInput {
	ClientSecret(SecretString),
	PrivateKeyJwt(PrivateKeyJwt),
}

impl LocalOidcConfig {
	pub(crate) async fn compile(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
		policy_id: PolicyId,
		oidc_cookie_encoder: &crate::http::sessionpersistence::Encoder,
	) -> Result<OidcPolicy, Error> {
		self
			.resolve(resources)
			.await?
			.compile(policy_id, oidc_cookie_encoder, Default::default())
	}

	async fn resolve(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> Result<PreparedOidcPolicy, Error> {
		let LocalOidcConfig {
			issuer,
			discovery,
			authorization_endpoint,
			token_endpoint,
			token_endpoint_auth,
			jwks,
			client_id,
			client_secret,
			private_key_jwt,
			redirect_uri,
			scopes,
			authorization_params,
			session_ttl,
			login,
			logout,
			credentials,
			bearer,
		} = self;
		let bearer_audiences = bearer.map(|b| b.audiences);
		if let Some(audiences) = &bearer_audiences
			&& (audiences.is_empty() || audiences.iter().any(|aud| aud.trim().is_empty()))
		{
			return Err(Error::Config(
				"bearer.audiences must contain at least one audience and no blank entries".into(),
			));
		}
		let client_auth = match (client_secret, private_key_jwt) {
			(Some(secret), None) => ClientAuthInput::ClientSecret(secret),
			(None, Some(private_key_jwt)) => {
				if token_endpoint_auth.is_some() {
					return Err(Error::Config(
						"tokenEndpointAuth must be omitted when privateKeyJwt is configured".into(),
					));
				}
				ClientAuthInput::PrivateKeyJwt(private_key_jwt)
			},
			(Some(_), Some(_)) => {
				return Err(Error::Config(
					"clientSecret and privateKeyJwt are mutually exclusive".into(),
				));
			},
			(None, None) => {
				return Err(Error::Config(
					"either clientSecret or privateKeyJwt must be set".into(),
				));
			},
		};
		let redirect_uri = validate_endpoints(redirect_uri, login.as_ref(), logout.as_ref())?;
		let explicit_field_count = usize::from(authorization_endpoint.is_some())
			+ usize::from(token_endpoint.is_some())
			+ usize::from(jwks.is_some());
		if token_endpoint_auth.is_some() && explicit_field_count != 3 {
			return Err(Error::Config(
				"tokenEndpointAuth must be omitted unless authorizationEndpoint, tokenEndpoint, and jwks are configured explicitly".into(),
			));
		}
		let (provider, token_endpoint_auth_methods_supported) = match explicit_field_count {
			0 => {
				let discovery = match discovery {
					Some(discovery) => discovery,
					None => FileInlineOrRemote::Remote {
						url: default_discovery_url(&issuer)?,
					},
				};
				let discovered = discover_provider_metadata(resources, &issuer, discovery).await?;
				let id_token_jwks = load_jwks(resources, discovered.jwks, "discovered jwks source").await?;

				(
					PreparedOidcProvider {
						issuer,
						authorization_endpoint: discovered.authorization_endpoint,
						token_endpoint: discovered.token_endpoint,
						id_token_jwks,
					},
					discovered.token_endpoint_auth_methods_supported,
				)
			},
			3 => {
				if discovery.is_some() {
					return Err(Error::Config(
						"oidc discovery must be omitted when authorizationEndpoint, tokenEndpoint, and jwks are configured explicitly".into(),
					));
				}
				let provider = resolve_explicit_provider(
					resources,
					issuer,
					authorization_endpoint.expect("checked above"),
					token_endpoint.expect("checked above"),
					jwks.expect("checked above"),
				)
				.await?;
				(provider, None)
			},
			_ => {
				return Err(Error::Config(
					"authorizationEndpoint, tokenEndpoint, and jwks must either all be set or all be omitted"
						.into(),
				));
			},
		};

		let method = resolve_client_auth_method(
			client_auth,
			token_endpoint_auth,
			token_endpoint_auth_methods_supported,
			provider.token_endpoint.as_str(),
		)?;

		Ok(PreparedOidcPolicy {
			provider,
			client: ClientConfig { client_id, method },
			redirect_uri,
			scopes,
			authorization_params,
			session_ttl,
			login,
			logout,
			credentials: credentials.unwrap_or_default(),
			bearer_audiences,
		})
	}
}

/// Parses the redirect URI and checks that the login, logout, and callback paths are distinct
/// local paths.
pub(crate) fn validate_endpoints(
	redirect_uri: String,
	login: Option<&OidcLogin>,
	logout: Option<&OidcLogout>,
) -> Result<RedirectUri, Error> {
	let redirect_uri = RedirectUri::parse(redirect_uri)?;
	let mut endpoints = vec![redirect_uri.callback_path.as_str()];
	let mut login_destination = None;
	for (name, endpoint, destination) in [
		(
			"login",
			login.map(|v| &v.path),
			login.and_then(|v| v.redirect.as_ref()),
		),
		(
			"logout",
			logout.map(|v| &v.path),
			logout.and_then(|v| v.redirect.as_ref()),
		),
	] {
		if let Some(endpoint) = endpoint {
			let parsed = endpoint.parse::<http::uri::PathAndQuery>().ok();
			if session::normalize_original_uri(parsed.as_ref()) != *endpoint
				|| parsed.as_ref().is_none_or(|v| v.query().is_some())
				|| endpoint.contains('#')
				|| endpoints.contains(&endpoint.as_str())
			{
				return Err(Error::Config(format!(
					"{name}.path must be a distinct local path without a query"
				)));
			}
			endpoints.push(endpoint);
		}
		if let Some(destination) = destination {
			let parsed = destination.parse::<http::uri::PathAndQuery>().ok();
			if session::normalize_original_uri(parsed.as_ref()) != *destination
				|| destination.contains('#')
			{
				return Err(Error::Config(format!(
					"{name}.redirect must be a safe local path"
				)));
			}
			if name == "login" {
				login_destination = parsed;
			}
		}
	}
	// All endpoints are now known, including logout, which is validated after login.
	if let Some(path) = login_destination
		&& endpoints.contains(&path.path())
	{
		return Err(Error::Config(
			"login.redirect must differ from the login, logout, and callback paths".into(),
		));
	}
	Ok(redirect_uri)
}

async fn discover_provider_metadata(
	resources: &crate::resource_manager::ResourceFetcher,
	issuer: &str,
	discovery: FileInlineOrRemote,
) -> Result<DiscoveredProviderMetadata, Error> {
	let document = discovery
		.load::<OidcDiscoveryDocument>(
			resources,
			crate::resource_manager::ResourceKind::OidcDiscovery,
		)
		.await
		.map_err(|e| {
			Error::Config(format!(
				"failed to decode oidc discovery response from {}: {e}",
				describe_file_inline_or_remote(&discovery)
			))
		})?;
	if document.issuer != issuer {
		return Err(Error::Config(format!(
			"oidc discovery issuer mismatch: expected {issuer}, got {}",
			document.issuer
		)));
	}

	let jwks = FileInlineOrRemote::Remote {
		url: document
			.jwks_uri
			.parse()
			.map_err(|e| Error::Config(format!("invalid jwks uri: {e}")))?,
	};
	Ok(DiscoveredProviderMetadata {
		authorization_endpoint: document
			.authorization_endpoint
			.parse()
			.map_err(|e| Error::Config(format!("invalid authorization endpoint: {e}")))?,
		token_endpoint: document
			.token_endpoint
			.parse()
			.map_err(|e| Error::Config(format!("invalid token endpoint: {e}")))?,
		token_endpoint_auth_methods_supported: document.token_endpoint_auth_methods_supported,
		jwks,
	})
}

async fn resolve_explicit_provider(
	resources: &crate::resource_manager::ResourceFetcher,
	issuer: String,
	authorization_endpoint: ProviderEndpoint,
	token_endpoint: ProviderEndpoint,
	jwks: FileInlineOrRemote,
) -> Result<PreparedOidcProvider, Error> {
	let id_token_jwks = load_jwks(resources, jwks, "explicit jwks source").await?;

	Ok(PreparedOidcProvider {
		issuer,
		authorization_endpoint,
		token_endpoint,
		id_token_jwks,
	})
}

/// Picks the token endpoint client authentication. An explicit `tokenEndpointAuth` wins;
/// otherwise the provider's advertised methods decide, defaulting to `client_secret_basic`
/// when none are advertised (OIDC Discovery 1.0 section 3). An empty list counts as not
/// advertised, matching the Kubernetes controller.
fn resolve_client_auth_method(
	client_auth: ClientAuthInput,
	token_endpoint_auth: Option<TokenEndpointAuth>,
	supported: Option<Vec<String>>,
	token_endpoint: &str,
) -> Result<OAuthClientAuthMethod, Error> {
	let supported = supported.filter(|methods| !methods.is_empty());
	match client_auth {
		ClientAuthInput::PrivateKeyJwt(mut private_key_jwt) => {
			if let Some(methods) = supported
				&& !methods.iter().any(|method| method == "private_key_jwt")
			{
				return Err(Error::Config(
					"oidc discovery token_endpoint_auth_methods_supported does not include private_key_jwt"
						.into(),
				));
			}
			private_key_jwt.default_assertion_audience(token_endpoint.to_string());
			Ok(OAuthClientAuthMethod::PrivateKeyJwt(private_key_jwt))
		},
		ClientAuthInput::ClientSecret(client_secret) => {
			let token_endpoint_auth = match token_endpoint_auth {
				Some(token_endpoint_auth) => token_endpoint_auth,
				None => parse_token_endpoint_auth_methods(supported).map_err(Error::Config)?,
			};
			Ok(client_secret_method(client_secret, token_endpoint_auth))
		},
	}
}

/// Client secret authentication sent the way `token_endpoint_auth` selects.
pub(crate) fn client_secret_method(
	client_secret: SecretString,
	token_endpoint_auth: TokenEndpointAuth,
) -> OAuthClientAuthMethod {
	match token_endpoint_auth {
		TokenEndpointAuth::ClientSecretBasic => {
			OAuthClientAuthMethod::ClientSecretBasic { client_secret }
		},
		TokenEndpointAuth::ClientSecretPost => OAuthClientAuthMethod::ClientSecretPost {
			client_secret: Some(client_secret),
		},
	}
}

fn default_discovery_url(issuer: &str) -> Result<http::Uri, Error> {
	openid_configuration_metadata_url(issuer)
		.parse()
		.map_err(|e| {
			Error::Config(format!(
				"invalid discovery uri derived from issuer '{issuer}': {e}"
			))
		})
}

async fn load_jwks(
	resources: &crate::resource_manager::ResourceFetcher,
	jwks: FileInlineOrRemote,
	source: &'static str,
) -> Result<JwkSet, Error> {
	let jwks = jwks
		.load::<JwkSet>(resources, crate::resource_manager::ResourceKind::Jwks)
		.await
		.map_err(|e| {
			Error::Config(format!(
				"failed to load oidc jwks from {} {}: {e}",
				source,
				describe_file_inline_or_remote(&jwks)
			))
		})?;
	Ok(jwks)
}

impl PreparedOidcProvider {
	fn compile(
		self,
		client_id: String,
		bearer_audiences: Option<Vec<String>>,
	) -> Result<Provider, Error> {
		let validator = |jwks, audiences, kind: &str| -> Result<_, Error> {
			let provider = crate::http::jwt::Provider::from_jwks(
				jwks,
				self.issuer.clone(),
				Some(audiences),
				crate::http::jwt::JWTValidationOptions::default(),
			)
			.map_err(|e| Error::Config(format!("failed to create {kind} token validator: {e}")))?;
			Ok(crate::http::jwt::Jwt::from_providers(
				vec![provider],
				crate::http::jwt::Mode::Strict,
				crate::http::auth::AuthorizationLocation::bearer_header(),
				false,
			))
		};
		let bearer_validator = bearer_audiences
			.map(|audiences| validator(self.id_token_jwks.clone(), audiences, "bearer"))
			.transpose()?;
		let id_token_validator = validator(self.id_token_jwks, vec![client_id], "id")?;

		Ok(Provider {
			issuer: self.issuer,
			authorization_endpoint: self.authorization_endpoint,
			token_endpoint: self.token_endpoint,
			id_token_validator,
			bearer_validator,
		})
	}
}

impl PreparedOidcPolicy {
	pub(crate) fn compile(
		self,
		policy_id: PolicyId,
		oidc_cookie_encoder: &crate::http::sessionpersistence::Encoder,
		refresh_cache: super::RefreshCache,
	) -> Result<OidcPolicy, Error> {
		let (cookie_name, refresh_cookie_name, transaction_cookie_prefix) =
			session::derive_cookie_names(&policy_id);
		let PreparedOidcPolicy {
			provider,
			client,
			redirect_uri,
			scopes,
			authorization_params,
			session_ttl,
			login,
			logout,
			credentials,
			bearer_audiences,
		} = self;
		if let Some(param) = authorization_params.keys().find(|k| {
			RESERVED_AUTHORIZATION_PARAMS
				.iter()
				.any(|reserved| k.eq_ignore_ascii_case(reserved))
		}) {
			return Err(Error::Config(format!(
				"authorizationParams may not set {param}, which the gateway sets itself"
			)));
		}
		let scopes = dedupe_scopes(scopes);
		let provider = Arc::new(provider.compile(client.client_id.clone(), bearer_audiences)?);

		Ok(OidcPolicy {
			refresh_cache,
			policy_id,
			provider,
			client,
			redirect_uri,
			session: SessionConfig {
				cookie_name,
				refresh_cookie_name,
				transaction_cookie_prefix,
				same_site: SameSiteMode::Lax,
				secure: CookieSecureMode::Auto,
				ttl: session_ttl.unwrap_or_else(session::default_session_ttl),
				transaction_ttl: session::default_transaction_ttl(),
				encoder: oidc_cookie_encoder.clone(),
			},
			scopes,
			authorization_params,
			login,
			logout,
			credentials,
		})
	}
}

const RESERVED_AUTHORIZATION_PARAMS: &[&str] = &[
	"response_type",
	"client_id",
	"redirect_uri",
	"scope",
	"state",
	"nonce",
	"code_challenge",
	"code_challenge_method",
];

fn describe_file_inline_or_remote(source: &FileInlineOrRemote) -> String {
	match source {
		FileInlineOrRemote::File { file } => format!("file '{}'", file.display()),
		FileInlineOrRemote::Inline(_) => "inline configuration".into(),
		FileInlineOrRemote::Remote { url } => format!("uri '{url}'"),
	}
}
