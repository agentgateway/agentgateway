use std::sync::LazyLock;

use agent_core::strng;
use agent_core::strng::Strng;
use serde_json::{Map, Value};

use crate::{AIError, RouteType, apply};

const ANTHROPIC_VERSION: &str = "vertex-2023-10-16";

// Betas Vertex accepts for Anthropic models; it rejects the request if any other value is sent.
// AGENTGATEWAY_VERTEX_ANTHROPIC_BETA_HEADERS replaces this list,
// and `default` in it expands to this list.
const DEFAULT_ALLOWED_BETA_HEADERS: &[&str] = &[
	"afk-mode-2026-01-31",
	"auto-mode-classifier-2026-07-16",
	"claude-code-20250219",
	"compact-2026-01-12",
	"compact-2026-09-04",
	"computer-use-2024-10-22",
	"computer-use-2025-01-24",
	"computer-use-2025-11-24",
	"context-1m-2025-08-07",
	"context-management-2025-06-27",
	"dangerous-tool-use-2026-09-03",
	"effort-2025-11-24",
	"fallback-credit-2026-06-01",
	"fallback-credit-2026-07-01",
	"fine-grained-tool-streaming-2025-05-14",
	"inline-tools-2026-09-15",
	"interleaved-thinking-2025-05-14",
	"mid-conversation-output-config-2026-07-01",
	"mid-conversation-system-2026-04-07",
	"mid-conversation-system-clear-at-2026-08-21",
	"mid-conversation-tool-changes-2026-07-01",
	"model-context-window-exceeded-2025-08-26",
	"oauth-2025-04-20",
	"output-128k-2025-02-19",
	"pdfs-2024-09-25",
	"per-turn-control-2026-07-01",
	"prompt-caching-2024-07-31",
	"server-side-fallback-2026-06-01",
	"structured-outputs-2025-11-13",
	"structured-outputs-2025-12-15",
	"task-budgets-2026-03-13",
	"thinking-binding-controls-2026-08-01",
	"thinking-display-updates-2026-08-18",
	"thinking-token-count-2026-05-13",
	"token-counting-2024-11-01",
	"token-efficient-tools-2025-02-19",
	"tool-examples-2025-10-29",
	"tool-search-tool-2025-10-19",
	"web-search-2025-03-05",
];
const ALLOWED_BETA_HEADERS_ENV: &str = "AGENTGATEWAY_VERTEX_ANTHROPIC_BETA_HEADERS";

static ALLOWED_BETA_HEADERS: LazyLock<Vec<String>> = LazyLock::new(|| {
	let defaults = || DEFAULT_ALLOWED_BETA_HEADERS.iter().map(|f| f.to_string());
	let Ok(env) = std::env::var(ALLOWED_BETA_HEADERS_ENV) else {
		return defaults().collect();
	};
	env
		.split(',')
		.map(str::trim)
		.filter(|feature| !feature.is_empty())
		.flat_map(|feature| match feature {
			"default" => defaults().collect(),
			_ => vec![feature.to_string()],
		})
		.collect()
});

/// Drops `anthropic-beta` values that are not in the allowlist.
pub fn filter_anthropic_beta_header(headers: &mut http::HeaderMap) -> Result<(), AIError> {
	let invalid = || AIError::MissingField("Invalid anthropic-beta header value".into());
	let mut features = Vec::new();
	for value in headers.get_all("anthropic-beta") {
		features.extend(
			value
				.to_str()
				.map_err(|_| invalid())?
				.split(',')
				.map(str::trim)
				.filter(|feature| ALLOWED_BETA_HEADERS.iter().any(|f| f == feature)),
		);
	}
	let joined = features.join(",");
	headers.remove("anthropic-beta");
	if !joined.is_empty() {
		headers.insert(
			"anthropic-beta",
			http::HeaderValue::from_str(&joined).map_err(|_| invalid())?,
		);
	}
	Ok(())
}

/// Host for the Discovery Engine ranking endpoint used by rerank. Distinct from the `aiplatform`
/// host used for chat/embeddings; defined once so the request authority/Host header and the actual
/// TCP/TLS connection target stay in sync.
pub const DISCOVERY_ENGINE_HOST: Strng = strng::literal!("discoveryengine.googleapis.com");

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "VertexProvider"))]
pub struct Provider {
	/// Model ID to send to Vertex AI, overriding the model in the client request.
	#[serde(default, rename = "model", skip_serializing_if = "Option::is_none")]
	pub model_override: Option<Strng>,
	/// Vertex AI region. Special values: `global` uses the global endpoint, while `us` and `eu`
	/// use restricted multi-region endpoints. Other values are treated as regional locations.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub region: Option<Strng>,
	/// Google Cloud project ID for Vertex AI.
	pub project_id: Strng,
}

impl super::Provider for Provider {
	const NAME: Strng = strng::literal!("gcp.vertex_ai");
}

pub fn prepare_anthropic_message_body(body: Vec<u8>) -> Result<Vec<u8>, AIError> {
	prepare_anthropic_body(body, |b| {
		b.remove("model");
	})
}

impl Provider {
	pub fn is_anthropic_model(&self, request_model: &str) -> bool {
		Self::anthropic_model(request_model).is_some()
	}

	/// Canonical id for any model alias accepted by Vertex routing, as keyed in the model catalog.
	pub fn canonical_model(request_model: &str) -> Strng {
		Self::anthropic_model(request_model)
			.unwrap_or_else(|| strng::new(strip_google_model_prefix(request_model)))
	}

	pub fn is_gemini_model(&self, request_model: &str) -> bool {
		self.gemini_model(request_model).is_some()
	}

	pub fn prepare_anthropic_message_body(&self, body: Vec<u8>) -> Result<Vec<u8>, AIError> {
		prepare_anthropic_message_body(body)
	}

	pub fn prepare_anthropic_count_tokens_body(&self, body: Vec<u8>) -> Result<Vec<u8>, AIError> {
		prepare_anthropic_body(body, |_| {})
	}
}

/// Shared pipeline for Vertex Anthropic requests: parse, inject version,
/// apply caller-specific model handling, strip unsupported fields, serialize.
fn prepare_anthropic_body(
	body: Vec<u8>,
	apply: impl FnOnce(&mut Map<String, Value>),
) -> Result<Vec<u8>, AIError> {
	let mut body: Map<String, Value> =
		serde_json::from_slice(&body).map_err(AIError::RequestMarshal)?;
	body.insert(
		"anthropic_version".to_string(),
		Value::String(ANTHROPIC_VERSION.to_string()),
	);
	apply(&mut body);
	remove_unsupported_vertex_fields(&mut body);
	move_cache_prefix_last(&mut body);
	serde_json::to_vec(&body).map_err(AIError::RequestMarshal)
}

/// Vertex misses the prompt cache at random when `messages` comes before `system` or `tools` in
/// the body, so the three go last, in the order the cache prefix is built.
fn move_cache_prefix_last(body: &mut Map<String, Value>) {
	for key in ["tools", "system", "messages"] {
		if let Some(value) = body.shift_remove(key) {
			body.insert(key.to_string(), value);
		}
	}
}

impl Provider {
	pub fn get_path_for_model(
		&self,
		route: RouteType,
		request_model: &str,
		streaming: bool,
		native_gemini: bool,
	) -> Strng {
		let location = self
			.region
			.clone()
			.unwrap_or_else(|| strng::literal!("global"));

		match (
			route,
			Self::anthropic_model(request_model),
			self.gemini_model(request_model),
		) {
			(RouteType::AnthropicTokenCount, _, _) => {
				strng::format!(
					"/v1/projects/{}/locations/{}/publishers/anthropic/models/count-tokens:rawPredict",
					self.project_id,
					location
				)
			},
			(RouteType::Rerank, _, _) => {
				strng::format!(
					"/v1/projects/{}/locations/{}/rankingConfigs/default_ranking_config:rank",
					self.project_id,
					location
				)
			},
			(RouteType::Embeddings, _, _) => self.embeddings_path(request_model, false),
			(_, Some(model), _) => {
				strng::format!(
					"/v1/projects/{}/locations/{}/publishers/anthropic/models/{}:{}",
					self.project_id,
					location,
					crate::model_path::encode_segment(&model),
					if streaming {
						"streamRawPredict"
					} else {
						"rawPredict"
					}
				)
			},

			// Native countTokens has no upstream provider format to translate through, so it keeps
			// its client-facing route type all the way here.
			(RouteType::GeminiCountTokens, _, Some(model)) => {
				strng::format!(
					"/v1/projects/{}/locations/{}/publishers/google/models/{}:countTokens",
					self.project_id,
					location,
					model
				)
			},

			// `?alt=sse` is required on the streaming endpoint; without it Vertex returns a
			// JSON array rather than an SSE stream. Native Gemini inbound arrives here as
			// RouteType::Completions (its upstream provider format); GenerateContent is
			// matched for completeness.
			(RouteType::Completions | RouteType::GenerateContent, None, Some(model)) if native_gemini => {
				let method = if streaming {
					"streamGenerateContent?alt=sse"
				} else {
					"generateContent"
				};
				strng::format!(
					"/v1/projects/{}/locations/{}/publishers/google/models/{}:{}",
					self.project_id,
					location,
					model,
					method
				)
			},
			_ => {
				strng::format!(
					"/v1/projects/{}/locations/{}/endpoints/openapi/chat/completions",
					self.project_id,
					location
				)
			},
		}
	}

	pub fn embeddings_path(&self, request_model: &str, batch_embed_contents: bool) -> Strng {
		let model = crate::model_path::encode_segment(strip_google_model_prefix(request_model));
		let location = self.region.as_deref().unwrap_or("global");
		let method = if batch_embed_contents {
			"batchEmbedContents"
		} else if self.uses_embed_content(request_model) {
			"embedContent"
		} else {
			"predict"
		};
		strng::format!(
			"/v1/projects/{}/locations/{location}/publishers/google/models/{model}:{method}",
			self.project_id
		)
	}

	pub fn get_host(&self, route_type: RouteType) -> Strng {
		// Rerank is served by the Discovery Engine ranking endpoint, not the aiplatform host. Deciding
		// it here keeps the request authority (Host header) and the TCP/TLS connection target in sync.
		if route_type == RouteType::Rerank {
			return DISCOVERY_ENGINE_HOST;
		}
		match &self.region {
			None => strng::literal!("aiplatform.googleapis.com"),
			Some(region) if region == "global" => strng::literal!("aiplatform.googleapis.com"),
			Some(region) if region == "us" || region == "eu" => {
				strng::format!("aiplatform.{region}.rep.googleapis.com")
			},
			Some(region) => strng::format!("{region}-aiplatform.googleapis.com"),
		}
	}

	/// `gemini-embedding-2` and later use the native embed content methods.
	pub fn uses_embed_content(&self, request_model: &str) -> bool {
		let model = strip_google_model_prefix(request_model);
		model.starts_with("gemini-embedding-") && !model.starts_with("gemini-embedding-001")
	}

	fn gemini_model(&self, request_model: &str) -> Option<Strng> {
		let model = request_model;
		let stripped = strip_google_model_prefix(model);

		// The publisher path supplies its own `.../models/` prefix, so what is left has to be a
		// single segment; a `/` still in it would be choosing the upstream path, not a model.
		if !crate::model_path::is_safe_segment(stripped) {
			return None;
		}

		// Embedding models can share the gemini- prefix (e.g. gemini-embedding-001) but
		// route via the Embeddings arm, not :generateContent.
		const EMBEDDING_PREFIXES: &[&str] = &[
			"text-embedding-",
			"gemini-embedding-",
			"text-multilingual-embedding-",
			"textembedding-",
			"multimodalembedding",
		];
		if EMBEDDING_PREFIXES.iter().any(|p| stripped.starts_with(p)) {
			return None;
		}

		if stripped.starts_with("gemini-") || stripped.starts_with("gemini@") {
			Some(strng::new(stripped))
		} else {
			None
		}
	}

	fn anthropic_model(request_model: &str) -> Option<Strng> {
		let model = request_model;

		let model: &str = strip_publisher_prefix(model, "anthropic")
			.or_else(|| model.strip_prefix("anthropic/"))
			.or_else(|| {
				if model.starts_with("claude-") {
					Some(model)
				} else {
					None
				}
			})?;

		// Replace -YYYYMMDD with @YYYYMMDD
		if model.len() > 8 && model.as_bytes()[model.len() - 9] == b'-' {
			let (base, date) = model.split_at(model.len() - 8);
			if date.chars().all(|c| c.is_ascii_digit()) {
				Some(strng::new(format!("{}@{}", &base[..base.len() - 1], date)))
			} else {
				Some(strng::new(model))
			}
		} else {
			Some(strng::new(model))
		}
	}
}

/// The model id in `publishers/{publisher}/models/{id}`, which may be qualified with
/// `projects/{project}/locations/{location}/`.
fn strip_publisher_prefix<'a>(model: &'a str, publisher: &str) -> Option<&'a str> {
	let mut resource = model;
	if let Some(rest) = model.strip_prefix("projects/")
		&& let Some((_project, rest)) = rest.split_once("/locations/")
		&& let Some((_location, rest)) = rest.split_once('/')
	{
		resource = rest;
	}
	resource
		.strip_prefix("publishers/")?
		.strip_prefix(publisher)?
		.strip_prefix("/models/")
}

/// Reduce a Google publisher model to its bare id, so callers can match on the model
/// family regardless of how fully qualified the configured value is.
fn strip_google_model_prefix(model: &str) -> &str {
	strip_publisher_prefix(model, "google")
		.or_else(|| model.strip_prefix("models/"))
		.or_else(|| model.strip_prefix("google/"))
		.unwrap_or(model)
}

fn remove_unsupported_vertex_fields(body: &mut Map<String, Value>) {
	// output_format is the deprecated predecessor of output_config.format; strip it.
	// output_config is intentionally preserved: Vertex supports it for structured outputs
	// (format.json_schema) and for adaptive thinking depth control (effort).
	body.remove("output_format");
	remove_cache_control_scope(body);
}

/// Vertex supports cache_control but not the "scope" child from the prompt-caching-scope beta.
/// Only fields where the API accepts cache_control are walked, so tool data is left as is.
fn remove_cache_control_scope(body: &mut Map<String, Value>) {
	if let Some(Value::Object(cache_control)) = body.get_mut("cache_control") {
		cache_control.remove("scope");
	}
	for field in ["system", "tools", "messages"] {
		if let Some(value) = body.get_mut(field) {
			remove_nested_cache_control_scope(value);
		}
	}
}

fn remove_nested_cache_control_scope(value: &mut Value) {
	match value {
		Value::Array(blocks) => blocks
			.iter_mut()
			.for_each(remove_nested_cache_control_scope),
		Value::Object(block) => {
			if let Some(Value::Object(cache_control)) = block.get_mut("cache_control") {
				cache_control.remove("scope");
			}
			for field in crate::types::messages::cache_control_children(block) {
				if let Some(value) = block.get_mut(*field) {
					remove_nested_cache_control_scope(value);
				}
			}
		},
		_ => {},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[rstest::rstest]
	#[case::strip_publishers_prefix(
		None,
		"publishers/anthropic/models/claude-sonnet-4-5-20251001",
		Some("claude-sonnet-4-5@20251001")
	)]
	#[case::strip_qualified_publishers_prefix(
		None,
		"projects/p/locations/global/publishers/anthropic/models/claude-opus-4-6",
		Some("claude-opus-4-6")
	)]
	#[case::strip_anthropic_prefix(
		None,
		"anthropic/claude-haiku-4-5-20251001",
		Some("claude-haiku-4-5@20251001")
	)]
	#[case::raw_claude_prefix(None, "claude-opus-3-20240229", Some("claude-opus-3@20240229"))]
	#[case::no_date_suffix(None, "claude-opus-4-6", Some("claude-opus-4-6"))]
	#[case::legacy_model(None, "claude-3-5-sonnet-20241022", Some("claude-3-5-sonnet@20241022"))]
	#[case::non_digit_date_suffix(
		None,
		"claude-haiku-4-5-2025abcd",
		Some("claude-haiku-4-5-2025abcd")
	)]
	#[case::non_anthropic_model(None, "text-embedding-004", None)]
	#[case::resolved_model_wins(
		Some("anthropic/claude-haiku-4-5-20251001"),
		"anthropic/claude-sonnet-4-5-20251001",
		Some("claude-sonnet-4-5@20251001")
	)]
	fn test_anthropic_model_normalization(
		#[case] _provider: Option<&str>,
		#[case] req: &str,
		#[case] expected: Option<&str>,
	) {
		let actual = Provider::anthropic_model(req).map(|m| m.to_string());
		assert_eq!(actual.as_deref(), expected);
	}

	#[rstest::rstest]
	#[case::raw_flash(None, "gemini-2.5-flash", Some("gemini-2.5-flash"))]
	#[case::raw_pro(None, "gemini-3-pro", Some("gemini-3-pro"))]
	#[case::at_separator(None, "gemini@001", Some("gemini@001"))]
	#[case::strip_publishers_prefix(
		None,
		"publishers/google/models/gemini-2.5-pro",
		Some("gemini-2.5-pro")
	)]
	#[case::strip_qualified_publishers_prefix(
		None,
		"projects/p/locations/global/publishers/google/models/gemini-2.5-pro",
		Some("gemini-2.5-pro")
	)]
	#[case::strip_models_prefix(None, "models/gemini-2.5-flash", Some("gemini-2.5-flash"))]
	#[case::strip_google_prefix(None, "google/gemini-2.5-flash", Some("gemini-2.5-flash"))]
	#[case::claude_rejected(None, "claude-sonnet-4-5", None)]
	#[case::gpt_rejected(None, "gpt-4o", None)]
	#[case::text_embedding_excluded(None, "text-embedding-005", None)]
	#[case::gemini_embedding_excluded(None, "gemini-embedding-001", None)]
	#[case::multilingual_embedding_excluded(None, "text-multilingual-embedding-002", None)]
	#[case::textembedding_legacy_excluded(None, "textembedding-gecko@003", None)]
	#[case::multimodal_embedding_excluded(None, "multimodalembedding@001", None)]
	#[case::embedding_under_models_prefix(None, "models/gemini-embedding-001", None)]
	#[case::embedding_under_publishers_prefix(
		None,
		"publishers/google/models/text-embedding-005",
		None
	)]
	#[case::resolved_model_wins(Some("gemini-2.5-flash"), "claude-sonnet-4-5", None)]
	fn test_gemini_model_normalization(
		#[case] provider: Option<&str>,
		#[case] req: &str,
		#[case] expected: Option<&str>,
	) {
		let p = Provider {
			project_id: strng::new("test-project"),
			model_override: provider.map(strng::new),
			region: None,
		};
		let actual = p.gemini_model(req).map(|m| m.to_string());
		assert_eq!(actual.as_deref(), expected);
	}

	#[rstest::rstest]
	#[case::traversal(
		"gemini-2.5-flash/../../../../locations/global/endpoints/openapi/chat/completions"
	)]
	#[case::extra_segment("gemini-2.5-flash/foo")]
	#[case::embedded_resource_name("gemini-2.5-flash/publishers/google/models/gemini-2.5-pro")]
	#[case::traversal_under_resource_name("publishers/google/models/gemini-2.5-flash/../../other")]
	#[case::encoded_traversal("gemini-2.5-flash%2F..%2F..")]
	#[case::backslash("gemini-2.5-flash\\..\\..")]
	#[case::dot_dot("..")]
	fn test_gemini_model_rejects_unsafe_segments(#[case] model: &str) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: None,
		};
		assert_eq!(p.gemini_model(model), None, "{model}");
		// And so the publisher path can never be chosen by the model: it falls to the fixed
		// OpenAI-compat endpoint instead.
		let path = p.get_path_for_model(RouteType::Completions, model, false, true);
		assert_eq!(
			path.as_str(),
			"/v1/projects/p/locations/global/endpoints/openapi/chat/completions",
			"{model}"
		);
	}

	#[test]
	fn test_is_gemini_model() {
		let p = Provider {
			project_id: strng::new("test-project"),
			model_override: None,
			region: None,
		};
		assert!(p.is_gemini_model("gemini-2.5-flash"));
		assert!(!p.is_gemini_model("claude-sonnet-4-5"));
		assert!(!p.is_gemini_model("gemini-embedding-001"));
	}

	#[test]
	fn test_anthropic_body_ends_with_cache_prefix() {
		let body = serde_json::json!({
			"messages": [{"role": "user", "content": "hi"}],
			"model": "claude-haiku-4-5",
			"system": "be brief",
			"max_tokens": 16,
			"tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
		});
		let out = prepare_anthropic_message_body(serde_json::to_vec(&body).unwrap()).unwrap();
		let out: Map<String, Value> = serde_json::from_slice(&out).unwrap();
		let keys: Vec<&str> = out.keys().map(String::as_str).collect();
		assert_eq!(keys[keys.len() - 3..], ["tools", "system", "messages"]);
		assert_eq!(out["messages"], body["messages"]);
		assert_eq!(out["tools"], body["tools"]);
	}

	#[test]
	fn test_gemini_and_anthropic_heuristics_are_disjoint() {
		let p = Provider {
			project_id: strng::new("test-project"),
			model_override: None,
			region: None,
		};
		for m in [
			"gemini-2.5-flash",
			"gemini-3-pro",
			"gemini@001",
			"claude-sonnet-4-5",
			"claude-haiku-4-5-20251001",
		] {
			let g = p.is_gemini_model(m);
			let a = p.is_anthropic_model(m);
			assert!(
				!(g && a),
				"{m} matched both Gemini and Anthropic heuristics"
			);
		}
	}

	#[rstest::rstest]
	#[case::flash(
		None,
		"gemini-2.5-flash",
		false,
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:generateContent"
	)]
	#[case::flash_streaming(
		None,
		"gemini-2.5-flash",
		true,
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
	)]
	#[case::pro_regional(
		Some("us-central1"),
		"gemini-3-pro",
		false,
		"/v1/projects/p/locations/us-central1/publishers/google/models/gemini-3-pro:generateContent"
	)]
	#[case::path_prefix_normalized(
		None,
		"publishers/google/models/gemini-2.5-flash",
		false,
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:generateContent"
	)]
	#[case::models_prefix_normalized(
		None,
		"models/gemini-2.5-flash",
		false,
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:generateContent"
	)]
	fn test_get_path_for_gemini_native(
		#[case] region: Option<&str>,
		#[case] req_model: &str,
		#[case] streaming: bool,
		#[case] expected: &str,
	) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: region.map(strng::new),
		};
		let got = p.get_path_for_model(RouteType::Completions, req_model, streaming, true);
		assert_eq!(got.as_str(), expected);
		// The native arm also matches the client-facing route type.
		let got = p.get_path_for_model(RouteType::GenerateContent, req_model, streaming, true);
		assert_eq!(got.as_str(), expected);
	}

	#[rstest::rstest]
	#[case::global(
		None,
		"gemini-2.5-flash",
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:countTokens"
	)]
	#[case::regional(
		Some("us-central1"),
		"gemini-3-pro",
		"/v1/projects/p/locations/us-central1/publishers/google/models/gemini-3-pro:countTokens"
	)]
	#[case::models_prefix_normalized(
		None,
		"models/gemini-2.5-flash",
		"/v1/projects/p/locations/global/publishers/google/models/gemini-2.5-flash:countTokens"
	)]
	fn test_get_path_for_gemini_count_tokens(
		#[case] region: Option<&str>,
		#[case] req_model: &str,
		#[case] expected: &str,
	) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: region.map(strng::new),
		};
		// countTokens never streams and carries no native_gemini provider state.
		let got = p.get_path_for_model(RouteType::GeminiCountTokens, req_model, false, false);
		assert_eq!(got.as_str(), expected);
	}

	#[rstest::rstest]
	#[case::non_streaming(false)]
	#[case::streaming(true)]
	fn test_gemini_compat_translation_uses_compat_shim(#[case] streaming: bool) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: None,
		};
		let got = p.get_path_for_model(RouteType::Completions, "gemini-2.5-flash", streaming, false);
		assert_eq!(
			got.as_str(),
			"/v1/projects/p/locations/global/endpoints/openapi/chat/completions",
			"non-native Gemini translations use the compat shim"
		);
	}

	#[rstest::rstest]
	#[case::claude_still_routes_anthropic(
		"claude-sonnet-4-5",
		false,
		"/v1/projects/p/locations/global/publishers/anthropic/models/claude-sonnet-4-5:rawPredict"
	)]
	#[case::claude_streaming_anthropic(
		"claude-sonnet-4-5",
		true,
		"/v1/projects/p/locations/global/publishers/anthropic/models/claude-sonnet-4-5:streamRawPredict"
	)]
	#[case::claude_stays_in_one_segment(
		"claude-haiku-4-5/../../x?y#",
		false,
		"/v1/projects/p/locations/global/publishers/anthropic/models/claude-haiku-4-5%2F..%2F..%2Fx%3Fy%23:rawPredict"
	)]
	#[case::claude_embedded_resource_name(
		"claude-haiku-4-5/publishers/anthropic/models/claude-opus-4",
		false,
		"/v1/projects/p/locations/global/publishers/anthropic/models/claude-haiku-4-5%2Fpublishers%2Fanthropic%2Fmodels%2Fclaude-opus-4:rawPredict"
	)]
	#[case::non_gemini_falls_to_compat(
		"gpt-4o",
		false,
		"/v1/projects/p/locations/global/endpoints/openapi/chat/completions"
	)]
	fn test_get_path_non_gemini_unchanged(
		#[case] req_model: &str,
		#[case] streaming: bool,
		#[case] expected: &str,
	) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: None,
		};
		let got = p.get_path_for_model(RouteType::Completions, req_model, streaming, false);
		assert_eq!(got.as_str(), expected);
	}

	#[test]
	fn test_embedding_route_takes_precedence_over_gemini_arm() {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: None,
		};
		let path = p.get_path_for_model(RouteType::Embeddings, "gemini-embedding-001", false, false);
		assert!(
			path.as_str().ends_with(":predict"),
			"expected :predict, got {path}"
		);
		assert!(
			!path.as_str().contains(":generateContent"),
			"embedding route must not produce :generateContent, got {path}"
		);
	}

	#[rstest::rstest]
	#[case::gemini_embedding_2(
		"gemini-embedding-2",
		"/v1/projects/p/locations/global/publishers/google/models/gemini-embedding-2:embedContent"
	)]
	#[case::gemini_embedding_1_keeps_predict(
		"gemini-embedding-001",
		"/v1/projects/p/locations/global/publishers/google/models/gemini-embedding-001:predict"
	)]
	#[case::text_embedding_keeps_predict(
		"text-embedding-005",
		"/v1/projects/p/locations/global/publishers/google/models/text-embedding-005:predict"
	)]
	#[case::publishers_prefix_normalized(
		"publishers/google/models/gemini-embedding-2",
		"/v1/projects/p/locations/global/publishers/google/models/gemini-embedding-2:embedContent"
	)]
	#[case::models_prefix_normalized(
		"models/text-embedding-005",
		"/v1/projects/p/locations/global/publishers/google/models/text-embedding-005:predict"
	)]
	#[case::stays_in_one_segment(
		"text-embedding-005/../x#",
		"/v1/projects/p/locations/global/publishers/google/models/text-embedding-005%2F..%2Fx%23:predict"
	)]
	fn test_get_path_for_embeddings(#[case] req_model: &str, #[case] expected: &str) {
		let p = Provider {
			project_id: strng::new("p"),
			model_override: None,
			region: None,
		};
		let got = p.get_path_for_model(RouteType::Embeddings, req_model, false, false);
		assert_eq!(got.as_str(), expected);
	}

	#[rstest::rstest]
	#[case::no_region(None, "aiplatform.googleapis.com")]
	#[case::global_region(Some("global"), "aiplatform.googleapis.com")]
	#[case::multi_region(Some("us"), "aiplatform.us.rep.googleapis.com")]
	#[case::regional(Some("us-central1"), "us-central1-aiplatform.googleapis.com")]
	fn test_get_host(#[case] region: Option<&str>, #[case] expected: &str) {
		let p = Provider {
			project_id: strng::new("test-project"),
			model_override: None,
			region: region.map(strng::new),
		};
		assert_eq!(p.get_host(RouteType::Completions).as_str(), expected);
	}

	#[test]
	fn test_output_format_removed_output_config_preserved() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"model": "claude-sonnet-4-5-20251001",
			"output_config": {
				"format": {
					"type": "json_schema",
					"schema": {
						"type": "object",
						"properties": {"answer": {"type": "integer"}},
						"required": ["answer"],
						"additionalProperties": false
					}
				}
			},
			"output_format": "markdown",
			"messages": [{"role": "user", "content": "hello"}]
		}))
		.unwrap();
		remove_unsupported_vertex_fields(&mut body);
		assert!(body.contains_key("output_config"));
		assert!(!body.contains_key("output_format"));
		assert!(body.contains_key("model"));
		assert!(body.contains_key("messages"));
	}

	#[test]
	fn test_output_fields_preserved_when_nested() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"messages": [{
				"role": "user",
				"content": "hello",
				"output_config": {"format": "json"},
				"output_format": "markdown"
			}]
		}))
		.unwrap();
		remove_unsupported_vertex_fields(&mut body);
		let msg = body["messages"][0].as_object().unwrap();
		assert!(msg.contains_key("output_config"));
		assert!(msg.contains_key("output_format"));
	}

	#[test]
	fn test_cache_control_scope_removed() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"system": [{
				"type": "text",
				"text": "You are helpful.",
				"cache_control": {"type": "ephemeral", "scope": "turn"}
			}],
			"messages": [{
				"role": "user",
				"content": [{
					"type": "text",
					"text": "hello",
					"cache_control": {"type": "ephemeral", "scope": "session"}
				}, {
					"type": "tool_result",
					"tool_use_id": "t1",
					"content": [{
						"type": "text",
						"text": "done",
						"cache_control": {"type": "ephemeral", "scope": "turn"}
					}]
				}, {
					"type": "tool_use",
					"id": "t2",
					"name": "set",
					"input": {"cache_control": {"scope": "user data"}}
				}, {
					"type": "search_result",
					"source": "https://example.com",
					"title": "Example",
					"content": [{
						"type": "text",
						"text": "result",
						"cache_control": {"type": "ephemeral", "scope": "turn"}
					}]
				}, {
					"type": "document",
					"source": {
						"type": "content",
						"content": [{
							"type": "text",
							"text": "doc",
							"cache_control": {"type": "ephemeral", "scope": "turn"}
						}]
					}
				}]
			}]
		}))
		.unwrap();
		remove_unsupported_vertex_fields(&mut body);
		let sys_cc = body["system"][0]["cache_control"].as_object().unwrap();
		assert_eq!(sys_cc.get("type").unwrap(), "ephemeral");
		assert!(!sys_cc.contains_key("scope"));
		let content = &body["messages"][0]["content"];
		let msg_cc = content[0]["cache_control"].as_object().unwrap();
		assert_eq!(msg_cc.get("type").unwrap(), "ephemeral");
		assert!(!msg_cc.contains_key("scope"));
		assert!(
			content[1]["content"][0]["cache_control"]
				.get("scope")
				.is_none()
		);
		assert_eq!(content[2]["input"]["cache_control"]["scope"], "user data");
		assert!(
			content[3]["content"][0]["cache_control"]
				.get("scope")
				.is_none()
		);
		assert!(
			content[4]["source"]["content"][0]["cache_control"]
				.get("scope")
				.is_none()
		);
	}

	#[test]
	fn test_cache_control_without_scope_untouched() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"messages": [{
				"role": "user",
				"content": [{
					"type": "text",
					"text": "hello",
					"cache_control": {"type": "ephemeral"}
				}]
			}]
		}))
		.unwrap();
		let expected = body.clone();
		remove_unsupported_vertex_fields(&mut body);
		assert_eq!(body, expected);
	}

	#[test]
	fn test_cache_control_non_object_untouched() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"messages": [{
				"role": "user",
				"content": [{
					"type": "text",
					"text": "hello",
					"cache_control": "enabled"
				}]
			}]
		}))
		.unwrap();
		let expected = body.clone();
		remove_unsupported_vertex_fields(&mut body);
		assert_eq!(body, expected);
	}

	#[test]
	fn test_realistic_anthropic_messages_body() {
		let mut body: Map<String, Value> = serde_json::from_value(serde_json::json!({
			"model": "claude-sonnet-4-5-20251001",
			"max_tokens": 1024,
			"output_config": {"format": "json"},
			"output_format": "markdown",
			"system": [{
				"type": "text",
				"text": "You are a helpful assistant.",
				"cache_control": {"type": "ephemeral", "scope": "turn"}
			}],
			"messages": [
				{
					"role": "user",
					"content": [
						{
							"type": "text",
							"text": "What is 2+2?",
							"cache_control": {"type": "ephemeral", "scope": "session"}
						},
						{
							"type": "image",
							"source": {"type": "base64", "data": "abc"},
							"cache_control": {"type": "ephemeral"}
						}
					]
				},
				{
					"role": "assistant",
					"content": [{"type": "text", "text": "4"}]
				}
			]
		}))
		.unwrap();
		remove_unsupported_vertex_fields(&mut body);

		// output_format removed; output_config preserved for structured outputs.
		assert!(body.contains_key("output_config"));
		assert!(!body.contains_key("output_format"));
		// Preserved fields
		assert_eq!(body["max_tokens"], 1024);
		assert_eq!(body["model"], "claude-sonnet-4-5-20251001");

		// System cache_control: scope removed, type kept
		let sys_cc = body["system"][0]["cache_control"].as_object().unwrap();
		assert_eq!(sys_cc.len(), 1);
		assert_eq!(sys_cc["type"], "ephemeral");

		// First user content block: scope removed
		let user_cc = body["messages"][0]["content"][0]["cache_control"]
			.as_object()
			.unwrap();
		assert_eq!(user_cc.len(), 1);
		assert_eq!(user_cc["type"], "ephemeral");

		// Second user content block: no scope, so unchanged (still has type)
		let img_cc = body["messages"][0]["content"][1]["cache_control"]
			.as_object()
			.unwrap();
		assert_eq!(img_cc.len(), 1);
		assert_eq!(img_cc["type"], "ephemeral");

		// Assistant content untouched (no cache_control)
		assert!(
			body["messages"][1]["content"][0]
				.get("cache_control")
				.is_none()
		);
	}
}
