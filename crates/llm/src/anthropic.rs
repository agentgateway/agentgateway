use agent_core::prelude::Strng;
use agent_core::strng;
use http::{HeaderMap, HeaderValue};
use itertools::Itertools;

use crate::{RouteType, apply};

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "AnthropicProvider"))]
pub struct Provider {
	/// Model ID to send to Anthropic, overriding the model in the client request.
	#[serde(default, rename = "model", skip_serializing_if = "Option::is_none")]
	pub model_override: Option<Strng>,
}

impl super::Provider for Provider {
	const NAME: Strng = strng::literal!("anthropic");
}
pub const DEFAULT_HOST_STR: &str = "api.anthropic.com";
pub const DEFAULT_HOST: Strng = strng::literal!(DEFAULT_HOST_STR);

pub const OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat";

/// Default anthropic-version when the client sends none.
// TODO should this be configurable?
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub const DEFAULT_BASE_PATH: &str = "/v1";

/// `anthropic-beta` feature a request with `speed: "fast"` needs.
pub const FAST_MODE_BETA: &str = "fast-mode-2026-02-01";

pub fn path_suffix(route: RouteType) -> &'static str {
	match route {
		RouteType::AnthropicTokenCount => "/messages/count_tokens",
		_ => "/messages",
	}
}

/// Set `anthropic-version` to [`ANTHROPIC_VERSION`] unless the client already sent one.
pub fn set_version_header(headers: &mut HeaderMap) {
	headers
		.entry("anthropic-version")
		.or_insert(HeaderValue::from_static(ANTHROPIC_VERSION));
}

/// Merges `beta` into the client's `anthropic-beta` features as one header. A value that is not
/// text is dropped, since no beta name could be in it.
pub fn append_beta_header(headers: &mut HeaderMap, beta: &'static str) {
	let features = headers
		.get_all("anthropic-beta")
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|value| value.split(','))
		.map(str::trim)
		.filter(|feature| !feature.is_empty())
		.chain([beta])
		.unique()
		.join(",");
	let value = HeaderValue::from_str(&features).expect("anthropic-beta features are visible ASCII");
	headers.insert("anthropic-beta", value);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn append_beta_keeps_every_client_header() {
		let mut headers = HeaderMap::new();
		headers.append("anthropic-beta", HeaderValue::from_static("a, b"));
		headers.append("anthropic-beta", HeaderValue::from_static("b,c"));
		append_beta_header(&mut headers, FAST_MODE_BETA);
		append_beta_header(&mut headers, FAST_MODE_BETA);
		let values: Vec<_> = headers.get_all("anthropic-beta").iter().collect();
		assert_eq!(values, ["a,b,c,fast-mode-2026-02-01"]);
	}
}
