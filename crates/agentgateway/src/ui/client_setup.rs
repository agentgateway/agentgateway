//! Public defaults for playgrounds and client configuration snippets.

use anyhow::ensure;
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub(crate) struct ClientSetup {
	/// LLM client and playground defaults.
	#[serde(skip_serializing_if = "Option::is_none")]
	llm: Option<LlmClientSetup>,
	/// MCP client and playground defaults.
	#[serde(skip_serializing_if = "Option::is_none")]
	mcp: Option<McpClientSetup>,
}

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct LlmClientSetup {
	/// External LLM gateway URL, including any proxy prefix but excluding the API path (/v1).
	#[serde(skip_serializing_if = "Option::is_none")]
	base_url: Option<String>,
	/// Public OAuth client settings for generated snippets.
	#[serde(skip_serializing_if = "Option::is_none")]
	oauth: Option<ClientOAuth>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct McpClientSetup {
	/// External MCP gateway URL, excluding the configured MCP endpoint path.
	#[serde(skip_serializing_if = "Option::is_none")]
	base_url: Option<String>,
}

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct ClientOAuth {
	/// Public client ID registered for native clients.
	#[serde(skip_serializing_if = "Option::is_none")]
	client_id: Option<String>,
	/// OAuth issuer.
	#[serde(skip_serializing_if = "Option::is_none")]
	issuer: Option<String>,
	/// Scopes requested by the client.
	#[serde(skip_serializing_if = "Option::is_none")]
	scopes: Option<Vec<String>>,
	/// Explicit authorization endpoint for clients that require it.
	#[serde(skip_serializing_if = "Option::is_none")]
	authorization_url: Option<String>,
	/// Explicit token endpoint for clients that require it.
	#[serde(skip_serializing_if = "Option::is_none")]
	token_url: Option<String>,
}

fn validate_url(raw: &str) -> anyhow::Result<()> {
	ensure!(
		!raw.chars().any(|c| c.is_whitespace() || c.is_control()),
		"remove spaces or control characters from the URL"
	);
	ensure!(
		!raw.contains(['\\', '$', '"', '\'', '`']),
		"remove backslashes, dollar signs, quotes or backticks from the URL"
	);
	ensure!(
		raw.split_once("://").is_some_and(
			|(scheme, _)| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
		),
		"start the URL with http:// or https://"
	);
	let url = Url::parse(raw)?;
	ensure!(url.has_host(), "enter a hostname");
	ensure!(
		url.username().is_empty() && url.password().is_none(),
		"remove credentials from the URL"
	);
	ensure!(
		url.query().is_none(),
		"remove the query string from the URL"
	);
	ensure!(url.fragment().is_none(), "remove the fragment from the URL");
	Ok(())
}

impl ClientSetup {
	/// Reuse metadata from validated gateway policies without fetching user-supplied URLs.
	pub(crate) fn fill_oidc_endpoints<'a>(
		&mut self,
		policies: impl Iterator<Item = &'a crate::types::agent::TrafficPolicy>,
	) {
		use crate::http::oidc::OidcAuthentication;
		use crate::types::agent::TrafficPolicy;
		let Some(oauth) = self.llm.as_mut().and_then(|l| l.oauth.as_mut()) else {
			return;
		};
		let Some(issuer) = oauth.issuer.as_deref().map(|i| i.trim_end_matches('/')) else {
			return;
		};
		let mut endpoints = policies
			.filter_map(|policy| match policy {
				TrafficPolicy::Oidc(oidc) => Some(oidc),
				_ => None,
			})
			.flat_map(|oidc| oidc.iter())
			.filter_map(|entry| {
				let OidcAuthentication::Valid(policy) = entry.pol.as_ref() else {
					return None;
				};
				let provider = &policy.provider;
				(provider.issuer.trim_end_matches('/') == issuer).then(|| {
					(
						provider.authorization_endpoint.as_str(),
						provider.token_endpoint.as_str(),
					)
				})
			});
		let Some(pair) = endpoints.next() else { return };
		if endpoints.any(|other| other != pair) {
			return;
		}
		for (field, url) in [
			(&mut oauth.authorization_url, pair.0),
			(&mut oauth.token_url, pair.1),
		] {
			if field.is_none() && validate_url(url).is_ok() {
				*field = Some(url.to_owned());
			}
		}
	}

	pub(crate) fn validate(&self) -> anyhow::Result<()> {
		let llm = self.llm.as_ref();
		let oauth = llm.and_then(|l| l.oauth.as_ref());
		for (key, value) in [
			("llm.baseUrl", llm.and_then(|l| l.base_url.as_ref())),
			(
				"mcp.baseUrl",
				self.mcp.as_ref().and_then(|m| m.base_url.as_ref()),
			),
			("llm.oauth.issuer", oauth.and_then(|o| o.issuer.as_ref())),
			(
				"llm.oauth.authorizationUrl",
				oauth.and_then(|o| o.authorization_url.as_ref()),
			),
			(
				"llm.oauth.tokenUrl",
				oauth.and_then(|o| o.token_url.as_ref()),
			),
		] {
			if let Some(value) = value {
				validate_url(value).map_err(|e| anyhow::anyhow!("invalid ui.clientSetup.{key}: {e}"))?;
			}
		}
		if let Some(oauth) = oauth {
			if let Some(id) = &oauth.client_id {
				ensure!(
					!id.trim().is_empty() && !id.chars().any(char::is_control),
					"invalid ui.clientSetup.llm.oauth.clientId"
				);
			}
			if let Some(scopes) = &oauth.scopes {
				ensure!(
					scopes.iter().all(|s| !s.is_empty()
						&& s
							.bytes()
							.all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))),
					"invalid ui.clientSetup.llm.oauth.scopes"
				);
			}
		}
		Ok(())
	}
}
