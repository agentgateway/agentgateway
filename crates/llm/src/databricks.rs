use agent_core::strng;
use agent_core::strng::Strng;

use crate::{RouteType, apply, gemini};

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "DatabricksProvider"))]
pub struct Provider {
	/// Model ID to send to Databricks, overriding the model in the client request.
	/// Models are addressed by their Unity Catalog name, such as `system.ai.claude-sonnet-4-5`.
	#[serde(default, rename = "model", skip_serializing_if = "Option::is_none")]
	pub model_override: Option<Strng>,
	/// The Databricks workspace host, such as `my-workspace.cloud.databricks.com`.
	pub workspace: Strng,
}

impl super::Provider for Provider {
	const NAME: Strng = strng::literal!("databricks");
}

/// The model family behind a Unity Catalog model name, which selects the provider-native APIs
/// Databricks serves for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelFamily {
	Anthropic,
	Gemini,
	OpenAI,
	Other,
}

/// The vendor model ID behind a Databricks model name, such as `claude-sonnet-4-5` for
/// `system.ai.claude-sonnet-4-5` or `databricks-claude-sonnet-4-5`.
pub(crate) fn vendor_model_id(model: &str) -> &str {
	let name = model.rsplit('.').next().unwrap_or(model);
	name.strip_prefix("databricks-").unwrap_or(name)
}

fn model_family(model: &str) -> ModelFamily {
	// `system.ai.claude-sonnet-4-5` and `system.ai.databricks-gemini-4-argon` name the family in
	// the last segment; user-created `<catalog>.<schema>.<service>` names usually do not.
	let name = vendor_model_id(model).to_ascii_lowercase();
	if name.starts_with("claude") {
		ModelFamily::Anthropic
	} else if name.starts_with("gemini") {
		ModelFamily::Gemini
	} else if name.starts_with("gpt-") && !name.starts_with("gpt-oss") {
		ModelFamily::OpenAI
	} else {
		ModelFamily::Other
	}
}

impl Provider {
	pub fn is_anthropic_model(model: &str) -> bool {
		model_family(model) == ModelFamily::Anthropic
	}

	pub fn is_gemini_model(model: &str) -> bool {
		model_family(model) == ModelFamily::Gemini
	}

	/// Accepts a bare host or a workspace URL, as copied from the browser.
	pub fn host(&self) -> &str {
		let host = self.workspace.as_str();
		let host = host
			.strip_prefix("https://")
			.or_else(|| host.strip_prefix("http://"))
			.unwrap_or(host);
		host.trim_end_matches('/')
	}

	pub fn path_for_route(&self, route: RouteType, model: &str, streaming: bool) -> Strng {
		match route {
			RouteType::Messages => strng::literal!("/ai-gateway/anthropic/v1/messages"),
			RouteType::GenerateContent => strng::format!(
				"/ai-gateway/gemini{}",
				gemini::native_gemini_path(route, model, streaming)
			),
			RouteType::Responses if model_family(model) == ModelFamily::OpenAI => {
				strng::literal!("/ai-gateway/openai/v1/responses")
			},
			RouteType::Responses => strng::literal!("/ai-gateway/mlflow/v1/responses"),
			RouteType::Embeddings => strng::literal!("/ai-gateway/mlflow/v1/embeddings"),
			_ => strng::literal!("/ai-gateway/mlflow/v1/chat/completions"),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn paths_by_model_family() {
		let p = Provider {
			model_override: None,
			workspace: strng::new("https://ws.cloud.databricks.com/"),
		};
		assert_eq!(p.host(), "ws.cloud.databricks.com");
		let cases = [
			(
				RouteType::Completions,
				"system.ai.claude-sonnet-4-5",
				false,
				"/ai-gateway/mlflow/v1/chat/completions",
			),
			(
				RouteType::Messages,
				"system.ai.claude-sonnet-4-5",
				false,
				"/ai-gateway/anthropic/v1/messages",
			),
			(
				RouteType::Responses,
				"system.ai.gpt-5-5",
				false,
				"/ai-gateway/openai/v1/responses",
			),
			(
				RouteType::Responses,
				"system.ai.gpt-oss-120b",
				false,
				"/ai-gateway/mlflow/v1/responses",
			),
			(
				RouteType::GenerateContent,
				"system.ai.gemini-3-1-pro",
				true,
				"/ai-gateway/gemini/v1beta/models/system.ai.gemini-3-1-pro:streamGenerateContent?alt=sse",
			),
			(
				RouteType::Embeddings,
				"system.ai.gte-large-en",
				false,
				"/ai-gateway/mlflow/v1/embeddings",
			),
		];
		for (route, model, streaming, want) in cases {
			assert_eq!(
				p.path_for_route(route, model, streaming),
				want,
				"{route:?} {model}"
			);
		}
		assert!(Provider::is_gemini_model(
			"system.ai.databricks-gemini-4-argon"
		));
	}

	#[test]
	fn thinking_capabilities_use_vendor_model_id() {
		use crate::model_catalog::{TestCatalog, anthropic_thinking_capabilities, tags};
		let cat = TestCatalog::new([("claude-opus-4-7", &[tags::ADAPTIVE_THINKING][..])]);
		for model in ["system.ai.claude-opus-4-7", "databricks-claude-opus-4-7"] {
			assert!(
				anthropic_thinking_capabilities(model, Some(&cat)).adaptive,
				"{model}"
			);
		}
	}
}
