//! Read handle to the model catalog, passed explicitly so `agent_llm` need not depend on agentgateway.

use std::collections::BTreeSet;
use std::sync::Arc;

/// Well-known catalog tags: AWS Bedrock endpoint tags, plus format tags mirroring [`crate::ChatFormat::tag`].
pub mod tags {
	// AWS Bedrock endpoint tags.

	/// AWS Bedrock model is served on the Runtime (Converse/Invoke) endpoint.
	pub const RUNTIME: &str = "runtime";
	/// AWS Bedrock model is served on the Mantle endpoint.
	pub const MANTLE: &str = "mantle";

	// Request formats.

	/// Accepts Anthropic's native Messages request format.
	pub const ANTHROPIC_MESSAGES: &str = "anthropic_messages";
	/// Accepts Amazon Bedrock's Converse request format.
	pub const BEDROCK_CONVERSE: &str = "bedrock_converse";
	/// Accepts OpenAI's Chat Completions request format.
	pub const OPENAI_COMPLETIONS: &str = "openai_completions";
	/// Accepts OpenAI's Responses request format.
	pub const OPENAI_RESPONSES: &str = "openai_responses";
	/// Accepts Google's native Gemini request format.
	pub const VERTEX_GEMINI: &str = "vertex_gemini";

	// Anthropic thinking capabilities.

	/// Supports Anthropic adaptive thinking with an effort level.
	pub const ADAPTIVE_THINKING: &str = "adaptive_thinking";
	/// Supports Anthropic legacy thinking with an explicit token budget.
	pub const LEGACY_THINKING: &str = "legacy_thinking";
	/// Model always thinks and rejects `thinking.type = "disabled"`.
	pub const ALWAYS_ON_THINKING: &str = "always_on_thinking";
	/// Model turns thinking off with `thinking.type = "between_tools"` and rejects `disabled`.
	pub const BETWEEN_TOOLS_THINKING: &str = "between_tools_thinking";
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AnthropicThinkingCapabilities {
	pub adaptive: bool,
	pub legacy: bool,
	pub always_on: bool,
	pub between_tools: bool,
}

pub(crate) fn anthropic_thinking_capabilities(
	model: &str,
	catalog: Catalog<'_>,
) -> AnthropicThinkingCapabilities {
	// Databricks names Claude models `system.ai.claude-...`; the catalog lists them by vendor ID.
	let tags = catalog
		.get_model_tags(model)
		.or_else(|| catalog.get_model_tags(crate::databricks::vendor_model_id(model)));
	AnthropicThinkingCapabilities {
		adaptive: tags
			.as_ref()
			.is_some_and(|tags| tags.contains(tags::ADAPTIVE_THINKING)),
		legacy: tags
			.as_ref()
			.is_some_and(|tags| tags.contains(tags::LEGACY_THINKING)),
		always_on: tags
			.as_ref()
			.is_some_and(|tags| tags.contains(tags::ALWAYS_ON_THINKING)),
		between_tools: tags
			.as_ref()
			.is_some_and(|tags| tags.contains(tags::BETWEEN_TOOLS_THINKING)),
	}
}

/// Read handle to the model catalog; implemented in agentgateway on the cost `ModelCatalog`.
pub trait ModelCatalogHandle: Send + Sync {
	fn max_output_tokens(&self, provider: &str, model_id: &str) -> Option<u64>;
	fn model_has_tag(&self, model_id: &str, tag: &str) -> bool;
	fn get_model_tags(&self, model_id: &str) -> Option<Arc<BTreeSet<String>>>;
}

/// Borrowed catalog handle threaded through the request path.
pub type Catalog<'a> = &'a dyn ModelCatalogHandle;

pub const EMPTY_CATALOG: Catalog<'static> = &EmptyCatalog;

struct EmptyCatalog;

impl ModelCatalogHandle for EmptyCatalog {
	fn max_output_tokens(&self, _: &str, _: &str) -> Option<u64> {
		None
	}

	fn model_has_tag(&self, _: &str, _: &str) -> bool {
		false
	}

	fn get_model_tags(&self, _: &str) -> Option<Arc<BTreeSet<String>>> {
		None
	}
}

/// Catalog lookups scoped to the provider serving a request.
#[derive(Clone, Copy)]
pub struct ProviderCatalog<'a> {
	pub catalog: Catalog<'a>,
	pub provider: &'a str,
}

impl<'a> ProviderCatalog<'a> {
	pub fn empty(provider: &'a str) -> Self {
		Self {
			catalog: EMPTY_CATALOG,
			provider,
		}
	}

	pub(crate) fn max_output_tokens(self, model: &str) -> Option<usize> {
		let limit = self.catalog.max_output_tokens(self.provider, model)?;
		usize::try_from(limit).ok().filter(|&limit| limit > 0)
	}
}

/// Test double answering from a fixed `model -> tags` map.
#[cfg(test)]
pub(crate) struct TestCatalog {
	models: std::collections::HashMap<String, BTreeSet<String>>,
	pub output_limits: std::collections::HashMap<(String, String), u64>,
}

#[cfg(test)]
impl TestCatalog {
	pub(crate) fn new<'a, M: IntoIterator<Item = (&'a str, &'a [&'a str])>>(models: M) -> Self {
		Self {
			output_limits: Default::default(),
			models: models
				.into_iter()
				.map(|(m, tags)| (m.to_string(), tags.iter().map(|s| s.to_string()).collect()))
				.collect(),
		}
	}
}

#[cfg(test)]
impl ModelCatalogHandle for TestCatalog {
	fn max_output_tokens(&self, provider: &str, model_id: &str) -> Option<u64> {
		self
			.output_limits
			.get(&(provider.into(), model_id.into()))
			.copied()
	}

	fn model_has_tag(&self, model_id: &str, tag: &str) -> bool {
		self.models.get(model_id).is_some_and(|t| t.contains(tag))
	}

	fn get_model_tags(&self, model_id: &str) -> Option<Arc<BTreeSet<String>>> {
		self.models.get(model_id).map(|t| Arc::new(t.clone()))
	}
}
