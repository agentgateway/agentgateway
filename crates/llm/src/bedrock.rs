use agent_core::prelude::Strng;
use agent_core::strng;

use crate::apply;

#[derive(Debug, Clone)]
pub struct AwsRegion {
	pub region: String,
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum BedrockEndpointPreference {
	/// Use Runtime, except for models the catalog lists as available only on Mantle.
	#[default]
	RuntimePreferred,
	/// Use Mantle, except for models the catalog lists as available only on Runtime.
	MantlePreferred,
	/// Always use Mantle for chat; unsupported models fail.
	MantleOnly,
	/// Always use Runtime for chat; unsupported models fail.
	RuntimeOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BedrockEndpoint {
	Runtime,
	Mantle,
}

// Mantle signs SigV4 under this name instead of the default "bedrock".
const MANTLE_SIGNING_SERVICE_NAME: &str = "bedrock-mantle";

// Runtime chat uses the native OpenAI/Anthropic APIs, like Mantle, falling back to Converse where
// they fall short. AGENTGATEWAY_BEDROCK_RUNTIME_CONVERSE=true uses Converse for all Runtime chat.
static RUNTIME_CONVERSE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
	std::env::var("AGENTGATEWAY_BEDROCK_RUNTIME_CONVERSE").is_ok_and(|v| v == "true")
});

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "BedrockProviderConfig"))]
pub struct Provider {
	/// Model ID to send to Bedrock, overriding the model in the client request.
	#[serde(default, rename = "model", skip_serializing_if = "Option::is_none")]
	pub model_override: Option<Strng>, // Optional: model override for Bedrock API path
	/// AWS region for the Bedrock endpoint.
	pub region: Strng, // Required: AWS region
	/// Identifier of the Bedrock guardrail to apply.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub guardrail_identifier: Option<Strng>,
	/// Version of the Bedrock guardrail to apply.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub guardrail_version: Option<Strng>,
	/// Which endpoint to prefer (Runtime vs Mantle).
	#[serde(default)]
	pub endpoint_preference: BedrockEndpointPreference,
}

impl super::Provider for Provider {
	const NAME: Strng = strng::literal!("aws.bedrock");
}

impl Provider {
	pub fn is_anthropic_model(&self, request_model: &str) -> bool {
		request_model
			.to_ascii_lowercase()
			.contains("anthropic.claude")
	}

	/// Resolves which Bedrock endpoint (Runtime vs Mantle) serves the given route and model.
	pub fn resolve_endpoint(
		&self,
		route_type: super::RouteType,
		model_id: Option<&str>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> BedrockEndpoint {
		use super::RouteType as RT;
		match route_type {
			RT::Embeddings
			| RT::GeminiCountTokens
			| RT::Rerank
			| RT::Decisions
			| RT::SystemOne
			| RT::Realtime => BedrockEndpoint::Runtime,
			RT::Models => BedrockEndpoint::Mantle,
			RT::Detect | RT::Passthrough | RT::GenerateContent => BedrockEndpoint::Runtime,
			// Chat, and Anthropic count-tokens, follow the model's endpoint: Runtime's Converse API
			// (count-tokens is answered locally), or Mantle's native OpenAI/Anthropic APIs.
			RT::Completions | RT::Messages | RT::Responses | RT::AnthropicTokenCount => {
				self.chat_endpoint(model_id, catalog)
			},
		}
	}

	fn chat_endpoint(
		&self,
		model_id: Option<&str>,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> BedrockEndpoint {
		use BedrockEndpoint::{Mantle, Runtime};
		use BedrockEndpointPreference::*;

		use crate::model_catalog::tags;
		let has = |tag| model_id.is_some_and(|m| catalog.is_some_and(|c| c.model_has_tag(m, tag)));
		match self.endpoint_preference {
			RuntimeOnly => Runtime,
			MantleOnly => Mantle,
			// Inline guardrails require Runtime, even when the model only advertises Mantle.
			RuntimePreferred
				if self.guardrail_identifier.is_some() || self.guardrail_version.is_some() =>
			{
				Runtime
			},
			// Prefer Runtime; use Mantle only for models tagged Mantle but not Runtime.
			RuntimePreferred if has(tags::MANTLE) && !has(tags::RUNTIME) => Mantle,
			RuntimePreferred => Runtime,
			// Prefer Mantle; use Runtime only for models tagged Runtime but not Mantle.
			MantlePreferred if has(tags::RUNTIME) && !has(tags::MANTLE) => Runtime,
			MantlePreferred => Mantle,
		}
	}

	/// Whether chat on the endpoint uses the native OpenAI/Anthropic APIs rather than Converse.
	pub fn native_chat(&self, endpoint: BedrockEndpoint) -> bool {
		match endpoint {
			BedrockEndpoint::Mantle => true,
			BedrockEndpoint::Runtime => !*RUNTIME_CONVERSE,
		}
	}

	/// Adjusts the inbound request for what Runtime's native APIs reject:
	/// * `metadata` values outside the Converse requestMetadata pattern
	///   `[a-zA-Z0-9\s:_@$#=/+,.-]{0,256}`, unlike InvokeModel and Mantle. Claude Code sends JSON as
	///   `metadata.user_id`, which also flows into the metadata of a request translated to Responses,
	///   so strip the disallowed characters. Completions `user` becomes `metadata.user_id` when
	///   translated to Messages, so it gets the same treatment.
	/// * Responses `web_search` tools, which Codex sends by default, and Messages `web_search_*`
	///   server tools, which Claude Code sends. Drop them like other server tools Bedrock cannot
	///   execute.
	pub fn sanitize_runtime_request(
		&self,
		req: &mut crate::types::ChatRequest,
		catalog: crate::model_catalog::Catalog<'_>,
	) {
		use crate::types::ChatRequest;
		let (model, rest) = match req {
			ChatRequest::Messages(r) => (r.model.as_deref(), &mut r.rest),
			ChatRequest::Completions(r) => (r.model.as_deref(), &mut r.rest),
			ChatRequest::Responses(r) => (r.model.as_deref(), &mut r.rest),
			ChatRequest::GenerateContent(_) => return,
		};
		let endpoint = self.resolve_endpoint(super::RouteType::Messages, model, catalog);
		if endpoint != BedrockEndpoint::Runtime || !self.native_chat(endpoint) {
			return;
		}
		let clean = |s: &mut String| {
			s.retain(|c| {
				c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || ":_@$#=/+,.-".contains(c)
			});
			s.truncate(256);
		};
		if let Some(serde_json::Value::Object(metadata)) = rest.get_mut("metadata") {
			for value in metadata.values_mut() {
				if let serde_json::Value::String(s) = value {
					clean(s);
				}
			}
		}
		if let ChatRequest::Completions(r) = req
			&& let Some(user) = r.user.as_mut()
		{
			clean(user);
		}
		let is_web_search = |t: &serde_json::Value| {
			t.get("type")
				.and_then(|t| t.as_str())
				.is_some_and(|t| t.starts_with("web_search"))
		};
		if let ChatRequest::Responses(r) = req
			&& let Some(serde_json::Value::Array(tools)) = r.rest.get_mut("tools")
		{
			tools.retain(|t| !is_web_search(t));
			if tools.is_empty() {
				r.rest.as_object_mut().map(|o| o.remove("tools"));
			}
		}
		if let ChatRequest::Messages(r) = req
			&& let Some(tools) = r.tools.take()
		{
			let mut kept: Vec<crate::types::messages::Tool> = Vec::with_capacity(tools.len());
			for tool in tools {
				if !is_web_search(&tool.rest) {
					kept.push(tool);
					continue;
				}
				// Keep a dropped tool's cache breakpoint on the preceding tool, like Converse does.
				if let Some(prev) = kept.last_mut()
					&& prev.cache_control.is_none()
				{
					prev.cache_control = tool.cache_control;
				}
			}
			r.tools = (!kept.is_empty()).then_some(kept);
		}
	}

	/// SigV4 signing-service override for the endpoint (`Some` for Mantle, else the default `bedrock`).
	pub fn signing_service_name(&self, endpoint: BedrockEndpoint) -> Option<&'static str> {
		match endpoint {
			BedrockEndpoint::Mantle => Some(MANTLE_SIGNING_SERVICE_NAME),
			BedrockEndpoint::Runtime => None,
		}
	}

	pub fn supported_chat_formats(
		&self,
		request_model: &str,
		catalog: crate::model_catalog::Catalog<'_>,
	) -> Vec<super::ChatFormat> {
		use super::ChatFormat;
		// all chat runtime models seem to support converse
		let endpoint = self.chat_endpoint(Some(request_model), catalog);
		if !self.native_chat(endpoint) {
			return vec![ChatFormat::BedrockConverse];
		}
		let mut formats = self.native_chat_formats(request_model, catalog, endpoint);
		// Runtime still serves Converse alongside the native APIs, so it backs translations the native
		// APIs lack (e.g. Responses to Claude).
		if endpoint == BedrockEndpoint::Runtime {
			formats.push(ChatFormat::BedrockConverse);
		}
		formats
	}

	fn native_chat_formats(
		&self,
		request_model: &str,
		catalog: crate::model_catalog::Catalog<'_>,
		endpoint: BedrockEndpoint,
	) -> Vec<super::ChatFormat> {
		use super::ChatFormat;
		const NATIVE: [ChatFormat; 3] = [
			ChatFormat::OpenAICompletions,
			ChatFormat::AnthropicMessages,
			ChatFormat::OpenAIResponses,
		];
		// Short circuit tag checks as we should just use the message endpoint
		if self.is_anthropic_model(request_model) {
			return vec![ChatFormat::AnthropicMessages];
		}
		if let Some(tags) = catalog.and_then(|c| c.get_model_tags(request_model)) {
			let declared: Vec<ChatFormat> = NATIVE
				.into_iter()
				.filter(|f| tags.contains(f.tag()))
				.collect();
			if !declared.is_empty() {
				return declared;
			}
		}
		// fallback for entries that havent gotten into loaded to catalog yet
		let basemodelname = request_model.to_ascii_lowercase();
		if basemodelname.contains("openai") || basemodelname.contains("grok") {
			vec![ChatFormat::OpenAICompletions, ChatFormat::OpenAIResponses]
		} else if endpoint == BedrockEndpoint::Runtime {
			// Most Runtime models (Nova, Llama, Mistral, ...) only serve Converse.
			vec![]
		} else {
			vec![ChatFormat::OpenAICompletions]
		}
	}

	pub fn get_path_for_route(
		&self,
		route_type: super::RouteType,
		streaming: bool,
		model: &str,
		endpoint: BedrockEndpoint,
		native_chat: bool,
	) -> Strng {
		if matches!(endpoint, BedrockEndpoint::Mantle) {
			let openai_prefix = mantle_serves_under_openai_prefix(model);
			return match route_type {
				super::RouteType::Responses if openai_prefix => strng::literal!("/openai/v1/responses"),
				super::RouteType::Responses => strng::literal!("/v1/responses"),
				super::RouteType::Messages => strng::literal!("/anthropic/v1/messages"),
				super::RouteType::AnthropicTokenCount => {
					strng::literal!("/anthropic/v1/messages/count_tokens")
				},
				super::RouteType::Models => strng::literal!("/v1/models"),
				_ if openai_prefix => strng::literal!("/openai/v1/chat/completions"),
				_ => strng::literal!("/v1/chat/completions"),
			};
		}

		if native_chat {
			match route_type {
				super::RouteType::Responses => return strng::literal!("/openai/v1/responses"),
				super::RouteType::Messages => return strng::literal!("/anthropic/v1/messages"),
				super::RouteType::Completions => {
					return strng::literal!("/openai/v1/chat/completions");
				},
				_ => {},
			}
		}

		const MODEL_SEGMENT: &percent_encoding::AsciiSet =
			&percent_encoding::CONTROLS.add(b'/').add(b'%');
		let model = percent_encoding::utf8_percent_encode(model, MODEL_SEGMENT);
		match route_type {
			super::RouteType::Embeddings => strng::format!("/model/{model}/invoke"),
			// Rerank uses the agent-runtime Rerank action (model goes in the body as an ARN).
			super::RouteType::Rerank => strng::literal!("/rerank"),
			_ if streaming => strng::format!("/model/{model}/converse-stream"),
			_ => strng::format!("/model/{model}/converse"),
		}
	}

	pub fn get_host(&self, route_type: super::RouteType, endpoint: BedrockEndpoint) -> Strng {
		// Rerank always uses the agent-runtime host, independent of endpoint choice.
		if matches!(route_type, super::RouteType::Rerank) {
			return strng::format!("bedrock-agent-runtime.{}.amazonaws.com", self.region);
		}
		match endpoint {
			BedrockEndpoint::Mantle => strng::format!("bedrock-mantle.{}.api.aws", self.region),
			BedrockEndpoint::Runtime => {
				strng::format!("bedrock-runtime.{}.amazonaws.com", self.region)
			},
		}
	}
}

/// The native-API side of the thinking rewrites Converse applies in `translate_internal`:
/// adaptive models reject `enabled`, always-on models reject `disabled`, and between-tools models
/// take `between_tools` in place of `disabled`.
pub fn rewrite_native_thinking(
	req: &mut crate::types::messages::Request,
	catalog: crate::model_catalog::Catalog<'_>,
) {
	let Some(model) = req.model.as_deref() else {
		return;
	};
	let capabilities = crate::model_catalog::anthropic_thinking_capabilities(model, catalog);
	let requested = req.rest.get("thinking");
	let kind = requested
		.and_then(|t| t.get("type"))
		.and_then(|t| t.as_str());
	let thinking = match kind {
		Some("enabled") if capabilities.adaptive && !capabilities.legacy => {
			req
				.output_config
				.get_or_insert_with(|| crate::types::messages::RequestOutputConfig {
					effort: None,
					rest: serde_json::json!({}),
				})
				.effort
				.get_or_insert_with(|| "high".to_owned());
			let mut adaptive = serde_json::json!({"type": "adaptive"});
			if let Some(display) = requested.and_then(|t| t.get("display")) {
				adaptive["display"] = display.clone();
			}
			Some(adaptive)
		},
		Some("disabled") if capabilities.always_on => None,
		Some("disabled") if capabilities.between_tools => {
			Some(serde_json::json!({"type": "between_tools"}))
		},
		_ => return,
	};
	let Some(body) = req.rest.as_object_mut() else {
		return;
	};
	match thinking {
		Some(thinking) => body.insert("thinking".into(), thinking),
		None => body.remove("thinking"),
	};
}

// Mantle serves these model families under `/openai/v1` and rejects them on `/v1` with "isn't
// supported on this route"; every other Mantle model (GPT OSS, Gemma 3, DeepSeek, Qwen, ...) is
// served under `/v1`. Source: the Programmatic Access table of each Bedrock model card.
const MANTLE_OPENAI_PREFIX_FAMILIES: &[&str] = &["openai.gpt-", "google.gemma-4", "xai.grok-"];
const MANTLE_V1_EXCEPTIONS: &[&str] = &["openai.gpt-oss-"];

fn mantle_serves_under_openai_prefix(model: &str) -> bool {
	MANTLE_OPENAI_PREFIX_FAMILIES
		.iter()
		.any(|p| model.starts_with(p))
		&& !MANTLE_V1_EXCEPTIONS.iter().any(|p| model.starts_with(p))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{ChatFormat, RouteType};

	#[test]
	fn native_messages_get_the_converse_thinking_rewrites() {
		use crate::model_catalog::{TestCatalog, tags};
		let opus = "anthropic.claude-opus-5-5";
		let sonnet = "anthropic.claude-sonnet-5-5";
		let haiku = "anthropic.claude-haiku-4-5";
		let cat = TestCatalog::new([
			(
				opus,
				&[tags::ADAPTIVE_THINKING, tags::ALWAYS_ON_THINKING][..],
			),
			(
				sonnet,
				&[tags::ADAPTIVE_THINKING, tags::BETWEEN_TOOLS_THINKING][..],
			),
			(haiku, &[tags::LEGACY_THINKING][..]),
		]);
		let run = |model: &str, extra: serde_json::Value| {
			let mut body = serde_json::json!({
				"model": model,
				"max_tokens": 64,
				"messages": [{"role": "user", "content": "hi"}]
			});
			body
				.as_object_mut()
				.unwrap()
				.extend(extra.as_object().unwrap().clone());
			let mut r: crate::types::messages::Request = serde_json::from_value(body).unwrap();
			rewrite_native_thinking(&mut r, Some(&cat));
			(
				r.rest.get("thinking").cloned(),
				r.output_config.map(|c| serde_json::to_value(c).unwrap()),
			)
		};
		let disabled = serde_json::json!({"thinking": {"type": "disabled"}});
		let enabled = serde_json::json!({"thinking": {"type": "enabled", "budget_tokens": 1024}});

		assert_eq!(run(opus, disabled.clone()), (None, None));
		assert_eq!(
			run(sonnet, disabled.clone()).0,
			Some(serde_json::json!({"type": "between_tools"}))
		);
		assert_eq!(
			run(haiku, disabled.clone()).0,
			Some(serde_json::json!({"type": "disabled"}))
		);
		assert_eq!(
			run(sonnet, enabled.clone()),
			(
				Some(serde_json::json!({"type": "adaptive"})),
				Some(serde_json::json!({"effort": "high"}))
			)
		);
		assert_eq!(
			run(
				opus,
				serde_json::json!({
					"thinking": {"type": "enabled", "budget_tokens": 1024, "display": "summarized"},
					"output_config": {"effort": "low"}
				})
			),
			(
				Some(serde_json::json!({"type": "adaptive", "display": "summarized"})),
				Some(serde_json::json!({"effort": "low"}))
			)
		);
		assert_eq!(
			run(haiku, enabled).0,
			Some(serde_json::json!({"type": "enabled", "budget_tokens": 1024}))
		);
	}

	fn provider(pref: BedrockEndpointPreference) -> Provider {
		Provider {
			model_override: None,
			region: strng::new("us-east-1"),
			guardrail_identifier: None,
			guardrail_version: None,
			endpoint_preference: pref,
		}
	}

	#[test]
	fn resolve_endpoint_explicit_preferences_ignore_model_table() {
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		let runtime = provider(BedrockEndpointPreference::RuntimeOnly);
		assert_eq!(
			mantle.resolve_endpoint(RouteType::Messages, Some("any-model"), None),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			runtime.resolve_endpoint(RouteType::Messages, Some("any-model"), None),
			BedrockEndpoint::Runtime
		);
	}

	#[test]
	fn resolve_endpoint_runtime_preferred_routes_non_chat_by_route_type() {
		// These routes resolve by route type alone (no catalog lookup), so this is deterministic.
		let p = provider(BedrockEndpointPreference::RuntimePreferred);
		assert_eq!(
			p.resolve_endpoint(RouteType::Embeddings, None, None),
			BedrockEndpoint::Runtime
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Rerank, None, None),
			BedrockEndpoint::Runtime
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Models, None, None),
			BedrockEndpoint::Mantle
		);
	}

	#[test]
	fn resolve_endpoint_runtime_preferred_uses_catalog_tags() {
		use crate::model_catalog::{TestCatalog, tags};
		let mut p = provider(BedrockEndpointPreference::RuntimePreferred);
		let cat = TestCatalog::new([("openai.gpt-oss-120b", &[tags::MANTLE][..])]);
		let catalog: crate::model_catalog::Catalog = Some(&cat);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("openai.gpt-oss-120b"), catalog),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.resolve_endpoint(
				RouteType::Completions,
				Some("anthropic.claude-3-5-sonnet-20241022-v2:0"),
				catalog
			),
			BedrockEndpoint::Runtime
		);
		p.guardrail_identifier = Some(strng::new("test-guardrail"));
		p.guardrail_version = Some(strng::new("1"));
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("openai.gpt-oss-120b"), catalog),
			BedrockEndpoint::Runtime
		);
	}

	#[test]
	fn resolve_endpoint_mantle_preferred_is_the_mirror_of_runtime_preferred() {
		use crate::model_catalog::{TestCatalog, tags};
		let p = provider(BedrockEndpointPreference::MantlePreferred);
		let cat = TestCatalog::new([
			("only.mantle", &[tags::MANTLE][..]),
			("only.runtime", &[tags::RUNTIME][..]),
			("both.endpoints", &[tags::MANTLE, tags::RUNTIME][..]),
		]);
		let catalog: crate::model_catalog::Catalog = Some(&cat);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("only.runtime"), catalog),
			BedrockEndpoint::Runtime
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("only.mantle"), catalog),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("both.endpoints"), catalog),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("untagged.model"), catalog),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("untagged.model"), None),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.resolve_endpoint(RouteType::Embeddings, Some("only.mantle"), catalog),
			BedrockEndpoint::Runtime
		);
	}

	#[test]
	fn mantle_endpoint_uses_correct_host_path_and_signing() {
		let p = provider(BedrockEndpointPreference::MantleOnly);
		let ep = BedrockEndpoint::Mantle;
		assert_eq!(
			p.get_host(RouteType::Messages, ep).as_str(),
			"bedrock-mantle.us-east-1.api.aws"
		);
		assert_eq!(p.signing_service_name(ep), Some("bedrock-mantle"));
		assert_eq!(
			p.get_path_for_route(RouteType::Messages, false, "m", ep, p.native_chat(ep))
				.as_str(),
			"/anthropic/v1/messages"
		);
		assert_eq!(
			p.get_path_for_route(RouteType::Models, false, "m", ep, p.native_chat(ep))
				.as_str(),
			"/v1/models"
		);
	}

	// One row per Mantle model card family, so a /v1 model can never drift onto /openai/v1.
	#[rstest::rstest]
	#[case::gpt_5_4("openai.gpt-5.4", "/openai/v1")]
	#[case::gpt_5_6_sol("openai.gpt-5.6-sol", "/openai/v1")]
	#[case::gpt_5_6_cyber("openai.gpt-5.6-cyber", "/openai/v1")]
	#[case::daybreak_blue("openai.gpt-daybreak-blue-5.6-sol", "/openai/v1")]
	#[case::gpt_6_astra("openai.gpt-6-astra", "/openai/v1")]
	#[case::gpt_6_1_sol("openai.gpt-6.1-sol", "/openai/v1")]
	#[case::gemma_4_e2b("google.gemma-4-e2b", "/openai/v1")]
	#[case::gemma_4_31b("google.gemma-4-31b", "/openai/v1")]
	#[case::grok_4_3("xai.grok-4.3", "/openai/v1")]
	#[case::grok_4_6("xai.grok-4.6", "/openai/v1")]
	#[case::gpt_oss_120b("openai.gpt-oss-120b", "/v1")]
	#[case::gpt_oss_safeguard_20b("openai.gpt-oss-safeguard-20b", "/v1")]
	#[case::gemma_3_12b("google.gemma-3-12b-it", "/v1")]
	#[case::deepseek("deepseek.v3.2", "/v1")]
	#[case::qwen("qwen.qwen3-32b", "/v1")]
	#[case::mistral("mistral.mistral-large-3", "/v1")]
	#[case::kimi("moonshotai.kimi-k2.5", "/v1")]
	#[case::glm("zai.glm-5", "/v1")]
	fn mantle_openai_paths_follow_the_model_card_prefix(#[case] model: &str, #[case] prefix: &str) {
		let p = provider(BedrockEndpointPreference::MantleOnly);
		let ep = BedrockEndpoint::Mantle;
		let path = |rt| {
			p.get_path_for_route(rt, false, model, ep, p.native_chat(ep))
				.to_string()
		};
		assert_eq!(path(RouteType::Responses), format!("{prefix}/responses"));
		assert_eq!(
			path(RouteType::Completions),
			format!("{prefix}/chat/completions")
		);
	}

	#[test]
	fn runtime_endpoint_uses_correct_host_path_and_signing() {
		let p = provider(BedrockEndpointPreference::RuntimeOnly);
		let ep = BedrockEndpoint::Runtime;
		assert_eq!(
			p.get_host(RouteType::Messages, ep).as_str(),
			"bedrock-runtime.us-east-1.amazonaws.com"
		);
		assert_eq!(p.signing_service_name(ep), None);
		assert_eq!(
			p.get_path_for_route(
				RouteType::Messages,
				false,
				"anthropic.claude-3-5-haiku-20241022-v1:0",
				ep,
				p.native_chat(ep)
			)
			.as_str(),
			"/anthropic/v1/messages"
		);
	}

	#[test]
	fn rerank_always_uses_agent_runtime_host() {
		for ep in [BedrockEndpoint::Mantle, BedrockEndpoint::Runtime] {
			assert_eq!(
				provider(BedrockEndpointPreference::RuntimePreferred)
					.get_host(RouteType::Rerank, ep)
					.as_str(),
				"bedrock-agent-runtime.us-east-1.amazonaws.com"
			);
		}
	}

	#[test]
	fn supported_chat_formats_without_catalog_falls_back_to_model_family() {
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		assert_eq!(
			mantle.supported_chat_formats("deepseek.v3.1", None),
			vec![ChatFormat::OpenAICompletions]
		);
		assert_eq!(
			mantle.supported_chat_formats("openai.gpt-oss-120b", None),
			vec![ChatFormat::OpenAICompletions, ChatFormat::OpenAIResponses]
		);
		assert_eq!(
			mantle.supported_chat_formats("xai.grok-4-6", None),
			vec![ChatFormat::OpenAICompletions, ChatFormat::OpenAIResponses]
		);
		assert_eq!(
			mantle.supported_chat_formats("anthropic.claude-3-sonnet", None),
			vec![ChatFormat::AnthropicMessages]
		);
		let runtime = provider(BedrockEndpointPreference::RuntimeOnly);
		assert_eq!(
			runtime.supported_chat_formats("any", None),
			vec![ChatFormat::BedrockConverse]
		);
	}

	#[test]
	fn supported_chat_formats_prefers_catalog_declared_formats() {
		use crate::model_catalog::{TestCatalog, tags};
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		let cat = TestCatalog::new([(
			"openai.gpt-oss-safeguard-120b",
			&[tags::MANTLE, tags::OPENAI_COMPLETIONS][..],
		)]);
		let catalog: crate::model_catalog::Catalog = Some(&cat);
		assert_eq!(
			mantle.supported_chat_formats("openai.gpt-oss-safeguard-120b", catalog),
			vec![ChatFormat::OpenAICompletions]
		);
		// A Mantle model with no format tags still falls back to the model-family guess
		let untagged = TestCatalog::new([("some.model", &[tags::MANTLE][..])]);
		let untagged: crate::model_catalog::Catalog = Some(&untagged);
		assert_eq!(
			mantle.supported_chat_formats("some.model", untagged),
			vec![ChatFormat::OpenAICompletions]
		);
	}

	#[test]
	fn supported_chat_formats_keeps_claude_on_messages_even_when_mistagged() {
		use crate::model_catalog::{TestCatalog, tags};
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		// Claude only speaks the Messages API on Mantle. Even if the catalog wrongly tags it with the
		// OpenAI formats, we must not advertise them — otherwise a Completions request would be sent to
		// Claude as OpenAI chat completions, which Mantle rejects.
		let cat = TestCatalog::new([(
			"anthropic.claude-sonnet-5",
			&[
				tags::MANTLE,
				tags::ANTHROPIC_MESSAGES,
				tags::OPENAI_COMPLETIONS,
				tags::OPENAI_RESPONSES,
			][..],
		)]);
		let catalog: crate::model_catalog::Catalog = Some(&cat);
		assert_eq!(
			mantle.supported_chat_formats("anthropic.claude-sonnet-5", catalog),
			vec![ChatFormat::AnthropicMessages]
		);
	}

	#[test]
	fn resolved_model_drives_endpoint_and_formats() {
		use crate::model_catalog::{TestCatalog, tags};
		let mut p = provider(BedrockEndpointPreference::RuntimePreferred);
		p.model_override = Some(strng::new("anthropic.claude-sonnet-4-5"));
		let cat = TestCatalog::new([(
			"openai.gpt-oss-120b",
			&[tags::MANTLE, tags::OPENAI_COMPLETIONS][..],
		)]);
		let catalog: crate::model_catalog::Catalog = Some(&cat);
		assert_eq!(
			p.resolve_endpoint(RouteType::Completions, Some("openai.gpt-oss-120b"), catalog),
			BedrockEndpoint::Mantle
		);
		assert_eq!(
			p.supported_chat_formats("openai.gpt-oss-120b", catalog),
			vec![ChatFormat::OpenAICompletions]
		);
	}

	#[test]
	fn resolve_endpoint_maps_every_route_type() {
		use RouteType::*;
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		let all = [
			Completions,
			Messages,
			Responses,
			AnthropicTokenCount,
			Models,
			Embeddings,
			Realtime,
			Rerank,
			Decisions,
			SystemOne,
			GeminiCountTokens,
			GenerateContent,
			Detect,
			Passthrough,
		];
		for rt in all {
			let expected = match rt {
				Completions | Messages | Responses | AnthropicTokenCount | Models => {
					BedrockEndpoint::Mantle
				},
				Embeddings | Realtime | Rerank | Decisions | SystemOne | GeminiCountTokens
				| GenerateContent | Detect | Passthrough => BedrockEndpoint::Runtime,
			};
			assert_eq!(
				mantle.resolve_endpoint(rt, Some("m"), None),
				expected,
				"{rt:?} resolved to the wrong endpoint"
			);
		}
	}

	#[test]
	fn non_chat_routes_stay_on_runtime_even_for_mantle_only() {
		// These routes exist only on Runtime, so MantleOnly must not force them to Mantle.
		let p = provider(BedrockEndpointPreference::MantleOnly);
		for rt in [
			RouteType::Embeddings,
			RouteType::Rerank,
			RouteType::Realtime,
			// Gemini-native routes are not served by Bedrock (Mantle has no generateContent /
			// count-tokens API), so they must not be forced onto Mantle either.
			RouteType::GenerateContent,
			RouteType::GeminiCountTokens,
		] {
			assert_eq!(
				p.resolve_endpoint(rt, Some("m"), None),
				BedrockEndpoint::Runtime,
				"{rt:?} must stay on Runtime under MantleOnly"
			);
		}
		// Host + path for embeddings must be the Runtime invoke path, not a Mantle path.
		let ep = p.resolve_endpoint(RouteType::Embeddings, Some("m"), None);
		assert_eq!(
			p.get_host(RouteType::Embeddings, ep).as_str(),
			"bedrock-runtime.us-east-1.amazonaws.com"
		);
		assert_eq!(
			p.get_path_for_route(RouteType::Embeddings, false, "m", ep, p.native_chat(ep))
				.as_str(),
			"/model/m/invoke"
		);
	}

	#[test]
	fn anthropic_count_tokens_uses_mantle_native_api() {
		// Runtime count_tokens is answered locally; only Mantle forwards upstream.
		let mantle = provider(BedrockEndpointPreference::MantleOnly);
		let mantle_ep = mantle.resolve_endpoint(RouteType::AnthropicTokenCount, Some("m"), None);
		assert_eq!(mantle_ep, BedrockEndpoint::Mantle);
		assert_eq!(
			mantle
				.get_host(RouteType::AnthropicTokenCount, mantle_ep)
				.as_str(),
			"bedrock-mantle.us-east-1.api.aws"
		);
		assert_eq!(
			mantle.signing_service_name(mantle_ep),
			Some("bedrock-mantle")
		);
		assert_eq!(
			mantle
				.get_path_for_route(
					RouteType::AnthropicTokenCount,
					false,
					"m",
					mantle_ep,
					mantle.native_chat(mantle_ep)
				)
				.as_str(),
			"/anthropic/v1/messages/count_tokens"
		);
	}
}
