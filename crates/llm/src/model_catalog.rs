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
	/// The value is older than the name and catalog data matches on it.
	pub const GEMINI_GENERATE_CONTENT: &str = "vertex_gemini";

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
	let tags = catalog.and_then(|catalog| {
		catalog
			.get_model_tags(model)
			.or_else(|| catalog.get_model_tags(crate::databricks::vendor_model_id(model)))
	});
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
	fn model_has_tag(&self, model_id: &str, tag: &str) -> bool;
	fn get_model_tags(&self, model_id: &str) -> Option<Arc<BTreeSet<String>>>;
	fn model_supports_cache_ttl(&self, model_id: &str, ttl: &str) -> bool;
}

/// Borrowed catalog handle threaded through the request path; `None` when no catalog is loaded.
pub type Catalog<'a> = Option<&'a dyn ModelCatalogHandle>;

pub(crate) fn resolve_cache_ttl<'a>(
	caching: &'a crate::PromptCachingConfig,
	model: &str,
	catalog: Catalog<'_>,
) -> Option<&'a str> {
	let ttl = caching.ttl.as_deref()?;
	catalog
		.is_some_and(|c| c.model_supports_cache_ttl(model, ttl))
		.then_some(ttl)
}

/// Test double answering from a fixed `model -> tags` map.
#[cfg(test)]
pub(crate) struct TestCatalog {
	models: std::collections::HashMap<String, BTreeSet<String>>,
	cache_ttls: std::collections::HashMap<String, BTreeSet<String>>,
}

#[cfg(test)]
impl TestCatalog {
	pub(crate) fn new<'a, M: IntoIterator<Item = (&'a str, &'a [&'a str])>>(models: M) -> Self {
		Self {
			models: models
				.into_iter()
				.map(|(m, tags)| (m.to_string(), tags.iter().map(|s| s.to_string()).collect()))
				.collect(),
			cache_ttls: std::collections::HashMap::new(),
		}
	}

	pub(crate) fn with_cache_ttls<'a, M: IntoIterator<Item = (&'a str, &'a [&'a str])>>(
		mut self,
		models: M,
	) -> Self {
		self.cache_ttls = models
			.into_iter()
			.map(|(m, ttls)| (m.to_string(), ttls.iter().map(|s| s.to_string()).collect()))
			.collect();
		self
	}
}

#[cfg(test)]
impl ModelCatalogHandle for TestCatalog {
	fn model_has_tag(&self, model_id: &str, tag: &str) -> bool {
		self.models.get(model_id).is_some_and(|t| t.contains(tag))
	}

	fn get_model_tags(&self, model_id: &str) -> Option<Arc<BTreeSet<String>>> {
		self.models.get(model_id).map(|t| Arc::new(t.clone()))
	}

	fn model_supports_cache_ttl(&self, model_id: &str, ttl: &str) -> bool {
		self
			.cache_ttls
			.get(model_id)
			.is_some_and(|ttls| ttls.contains(ttl))
	}
}
