use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use ::http::request::Parts;
use ::http::uri::{Authority, PathAndQuery};
use ::http::{HeaderMap, HeaderName, HeaderValue, header};
use agent_core::prelude::Strng;
use agent_core::strng;
pub use agent_llm::tokenizer::{num_tokens, preload_tokenizers};
pub use agent_llm::{
	AIError, CacheTokenConvention, ChatFormat, ContentScope, DetectedOperation, InputFormat, LLMInfo,
	LLMRequest, LLMRequestParams, LLMResponse, LogContentFields, PromptCachingConfig, Provider,
	ProviderState, RequestText, RequestType, ResponseText, ResponseType, RouteType,
	SimpleChatCompletionMessage, TokenGapSummary, anthropic, conversion, copilot, custom, databricks,
	gemini, logged_response_parsing, openai, types,
};
use axum_extra::headers::authorization::Bearer;
use headers::{ContentEncoding, HeaderMapExt};
pub use policy::Policy;
use serde::de::DeserializeOwned;

use crate::http::auth::{
	AppliedBackendAuthLocation, AwsAuth, AzureAuth, BackendAuth, BackendAuthKind, GcpAuth,
};
use crate::http::jwt::Claims;
use crate::http::{Body, Request, Response};
use crate::proxy::httpproxy::PolicyClient;
use crate::store::{BackendPolicies, LLMResponsePolicies};
use crate::telemetry::log::{AsyncLog, GuardrailLog, RequestLog};
use crate::types::agent::{BackendTrafficPolicy, SimpleBackendReference, Target};
use crate::types::loadbalancer::ActiveHandle;
use crate::*;
pub mod model_list;
pub mod model_router;
pub mod model_transform;
pub mod router_callout;
pub use agent_llm::{azure, bedrock, vertex};

/// Default body buffer limit once a request enters LLM processing.
pub const DEFAULT_BUFFER_LIMIT: usize = 32 * 1024 * 1024;

pub mod catalog;
pub mod discovery;
pub mod policy;

use policy::streaming_guardrails::GuardedSseBody;
pub use types::{OutputMessage, OutputMessagePart, ToolCall};

use crate::cel::{Executor, LLMContext, RequestSnapshot};
use crate::proxy::dtrace;
use crate::store;

pub const LOCAL_LISTENER_NAME: &str = "llm";
pub const LOCAL_ROUTE_NAME: &str = "llm:request";

fn normalize_sse_response_headers(mut resp: Response) -> Response {
	resp.headers_mut().insert(
		header::CONTENT_TYPE,
		HeaderValue::from_static("text/event-stream"),
	);
	resp.headers_mut().remove(header::CONTENT_LENGTH);
	resp
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AIBackend {
	#[serde(skip_serializing)]
	pub default_health: Option<http::health::Policy>,
	pub providers: crate::types::loadbalancer::EndpointSet<NamedAIProvider>,
}

impl AIBackend {
	pub fn new(providers: crate::types::loadbalancer::EndpointSet<NamedAIProvider>) -> Self {
		// Multiple priority groups explicitly opt into failover.
		let default_health = (providers.num_buckets() > 1).then(|| http::health::Policy {
			eviction: Some(http::health::Eviction::default()),
			..Default::default()
		});
		Self {
			default_health,
			providers,
		}
	}

	/// Selects a provider the same way service endpoints are selected. `availability` scales a
	/// provider's score; providers it returns `None` for are used only when no other provider is
	/// available.
	pub fn select_provider(
		&self,
		affinity_key: Option<u64>,
		availability: impl Fn(&NamedAIProvider) -> Option<f64>,
	) -> Option<(Arc<NamedAIProvider>, ActiveHandle)> {
		let (provider, info, ()) = self.providers.select(affinity_key, |e, last_resort| {
			let availability = availability(&e.endpoint).or(last_resort.then_some(1.0))?;
			Some((e.info.score() * availability, ()))
		})?;
		let handle = self.providers.start_request(provider.name.clone(), &info);
		Some((provider, handle))
	}
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedAIProvider {
	pub name: Strng,
	pub provider: AIProvider,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub provider_backend: Option<SimpleBackendReference>,
	pub host_override: Option<Target>,
	pub path_override: Option<Strng>,
	pub path_prefix: Option<Strng>,
	/// Whether to tokenize on the request flow. This enables us to do more accurate rate limits,
	/// since we know (part of) the cost of the request upfront.
	/// This comes with the cost of an expensive operation.
	#[serde(default)]
	pub tokenize: bool,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub inline_policies: Vec<BackendTrafficPolicy>,
}

#[apply(schema!)]
pub enum AIProvider {
	OpenAI(openai::Provider),
	Gemini(gemini::Provider),
	Vertex(vertex::Provider),
	Anthropic(anthropic::Provider),
	Bedrock(BedrockProvider),
	Azure(AzureProvider),
	Copilot(copilot::Provider),
	Databricks(databricks::Provider),
	Custom(custom::Provider),
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BedrockProvider {
	#[serde(flatten)]
	pub provider: bedrock::Provider,
	#[serde(skip)]
	pub source_credentials_cache: crate::http::auth::aws::AwsCredentialsCache,
	#[serde(skip)]
	pub assume_role_cache: crate::http::auth::aws::AwsAssumeRoleCache,
}

impl BedrockProvider {
	pub fn new(provider: bedrock::Provider) -> Self {
		Self {
			provider,
			source_credentials_cache: Default::default(),
			assume_role_cache: Default::default(),
		}
	}
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for BedrockProvider {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		std::borrow::Cow::Borrowed("BedrockProvider")
	}

	fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
		<bedrock::Provider as schemars::JsonSchema>::json_schema(generator)
	}
}

impl std::ops::Deref for BedrockProvider {
	type Target = bedrock::Provider;

	fn deref(&self) -> &Self::Target {
		&self.provider
	}
}

impl std::ops::DerefMut for BedrockProvider {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.provider
	}
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureProvider {
	#[serde(flatten)]
	pub provider: azure::Provider,
	#[serde(skip)]
	pub cached_cred: crate::http::auth::azure::AzureCredentialCache,
}

impl AzureProvider {
	pub fn new(provider: azure::Provider) -> Self {
		Self {
			provider,
			cached_cred: Default::default(),
		}
	}
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for AzureProvider {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		std::borrow::Cow::Borrowed("AzureProvider")
	}

	fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
		<azure::Provider as schemars::JsonSchema>::json_schema(generator)
	}
}

impl std::ops::Deref for AzureProvider {
	type Target = azure::Provider;

	fn deref(&self) -> &Self::Target {
		&self.provider
	}
}

impl std::ops::DerefMut for AzureProvider {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.provider
	}
}

impl AIProvider {
	pub fn bedrock(provider: bedrock::Provider) -> Self {
		Self::Bedrock(BedrockProvider::new(provider))
	}

	pub fn azure(provider: azure::Provider) -> Self {
		Self::Azure(AzureProvider::new(provider))
	}
}

/// Classify how the upstream reports cached tokens, from the source wire format the
/// gateway is about to parse — not the provider name, which can carry another
/// provider's native semantics (e.g. Vertex serving Anthropic models).
///
/// For chat, `chat_output` decides: `provider_format` echoes the client format for Bedrock
/// Converse, so it can't distinguish Converse from Mantle's OpenAI APIs.
fn cache_convention_for(
	provider: &AIProvider,
	provider_format: Option<custom::ProviderFormat>,
	chat_output: Option<ChatFormat>,
	request_model: &str,
	path: &str,
) -> CacheTokenConvention {
	use CacheTokenConvention::*;
	use custom::ProviderFormat::{AnthropicTokenCount, Messages};
	if let Some(output) = chat_output {
		return match output {
			ChatFormat::AnthropicMessages | ChatFormat::BedrockConverse => InputExcludesCache,
			ChatFormat::OpenAICompletions
			| ChatFormat::OpenAIResponses
			| ChatFormat::GeminiGenerateContent
			| ChatFormat::GeminiInteractions => InputIncludesCache,
		};
	}
	match provider {
		// Detect passthrough to Mantle's OpenAI APIs.
		AIProvider::Bedrock(_)
			if path.ends_with("/chat/completions") || path.ends_with("/responses") =>
		{
			InputIncludesCache
		},
		AIProvider::Anthropic(_) | AIProvider::Bedrock(_) => InputExcludesCache,
		AIProvider::Copilot(_) if copilot::Provider::is_anthropic_model(request_model) => {
			InputExcludesCache
		},
		AIProvider::Vertex(p) if p.is_anthropic_model(request_model) => InputExcludesCache,
		AIProvider::Databricks(_) if databricks::Provider::is_anthropic_model(request_model) => {
			match provider_format {
				Some(Messages | AnthropicTokenCount) => InputExcludesCache,
				None if path.contains("/anthropic/") => InputExcludesCache,
				_ => InputIncludesCache,
			}
		},
		AIProvider::Azure(p)
			if matches!(p.resource_type, azure::AzureResourceType::Foundry)
				&& p.is_anthropic_model(request_model) =>
		{
			InputExcludesCache
		},
		AIProvider::Custom(_) => match provider_format {
			Some(Messages | AnthropicTokenCount) => InputExcludesCache,
			_ => InputIncludesCache,
		},
		_ => InputIncludesCache, // openai, azure non-anthropic, gemini, copilot/vertex non-anthropic
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatErrorFormat {
	OpenAI,
	Google,
	Anthropic,
	Bedrock,
}

struct ChatTranslation {
	/// Client-facing chat request/response shape.
	input: InputFormat,
	/// Upstream chat wire format used for request, response, stream, and error translation.
	output: ChatFormat,
	/// Whether streamed replies translate back; a streamed request skips an entry that cannot.
	streams: bool,
}

/// Result of translating a chat request before it is sent upstream.
///
/// `body` is the upstream request payload. `provider_state` carries any
/// conversion state needed to translate the later response/stream back to the
/// original `InputFormat`; most providers do not need it.
struct RenderedChatRequest {
	body: Vec<u8>,
	provider_state: Option<ProviderState>,
	/// Adds `FAST_MODE_BETA`; `setup_request` drops it where the destination does not allow it.
	needs_fast_mode_beta: bool,
}

// Context provider to each request translation
struct ChatRequestContext<'a> {
	provider: &'a AIProvider,
	headers: &'a HeaderMap,
	prompt_caching: Option<&'a policy::PromptCachingConfig>,
	catalog: agent_llm::model_catalog::Catalog<'a>,
}

// Context provider to each response translation
struct ChatResponseContext<'a> {
	model: &'a str,
	tool_name_map: Option<&'a conversion::bedrock::BedrockToolNameMap>,
	namespaces: Option<&'a conversion::namespace_tools::NamespaceToolMap>,
	/// Calls an Interactions request already answered.
	answered_calls: Option<&'a std::collections::HashSet<String>>,
}

/// Log handles and content-capture flags threaded through response processing.
#[derive(Default, Clone)]
pub struct LLMLogging {
	pub response: AsyncLog<LLMInfo>,
	pub guardrails: GuardrailLog,
	pub content: LogContentFields,
}

// Context provider to each response translation (streaming)
struct ChatStreamContext {
	buffer_limit: usize,
	logger: agent_llm::StreamingUsageGuard,
	model: String,
	log_content: LogContentFields,
	tool_name_map: Option<conversion::bedrock::BedrockToolNameMap>,
	namespaces: Option<Arc<conversion::namespace_tools::NamespaceToolMap>>,
}

/// Ordered chat conversion table.
///
/// For a client `InputFormat`, pick the first entry whose `ChatFormat` is
/// supported by the selected provider/model. Put cheaper or more native
/// translations before broader fallbacks.
static CHAT_TRANSLATIONS: LazyLock<Vec<ChatTranslation>> = LazyLock::new(|| {
	const fn chat(input: InputFormat, output: ChatFormat) -> ChatTranslation {
		ChatTranslation {
			input,
			output,
			streams: true,
		}
	}
	const fn buffered(input: InputFormat, output: ChatFormat) -> ChatTranslation {
		ChatTranslation {
			input,
			output,
			streams: false,
		}
	}
	vec![
		// Direct passthrough
		chat(InputFormat::Responses, ChatFormat::OpenAIResponses),
		chat(
			InputFormat::GenerateContent,
			ChatFormat::GeminiGenerateContent,
		),
		// Only offered when a Gemini provider opts in, ahead of its other chat translations.
		chat(InputFormat::Completions, ChatFormat::GeminiInteractions),
		chat(InputFormat::Messages, ChatFormat::GeminiInteractions),
		chat(InputFormat::Responses, ChatFormat::GeminiInteractions),
		// Quirk: normally we prefer direct passthrough. However, our conversion does a better job
		// than Google's OpenAI compatible endpoint, so any provider that speaks native Gemini
		// (Vertex or the Gemini API with a Gemini model, custom providers advertising
		// generateContent) takes it in preference to the compat shim.
		chat(InputFormat::Completions, ChatFormat::GeminiGenerateContent),
		chat(InputFormat::Completions, ChatFormat::OpenAICompletions),
		chat(InputFormat::Messages, ChatFormat::AnthropicMessages),
		// Streamed replies still go through the compat shim below.
		buffered(InputFormat::Messages, ChatFormat::GeminiGenerateContent),
		buffered(InputFormat::Responses, ChatFormat::GeminiGenerateContent),
		// Missing: Bedrock --> Bedrock
		//
		// Completions
		chat(InputFormat::Completions, ChatFormat::AnthropicMessages),
		chat(InputFormat::Completions, ChatFormat::BedrockConverse),
		// Messages
		chat(InputFormat::Messages, ChatFormat::OpenAIResponses),
		chat(InputFormat::Messages, ChatFormat::OpenAICompletions),
		chat(InputFormat::Messages, ChatFormat::BedrockConverse),
		// Responses
		chat(InputFormat::Responses, ChatFormat::OpenAICompletions),
		chat(InputFormat::Responses, ChatFormat::BedrockConverse),
		buffered(InputFormat::Responses, ChatFormat::AnthropicMessages),
	]
});

fn render_openai_completions(
	req: types::ChatRequest,
	ctx: &ChatRequestContext<'_>,
) -> Result<RenderedChatRequest, AIError> {
	let mut provider_state = None;
	let body = match req {
		types::ChatRequest::Completions(mut req) => {
			apply_openai_moderation(&mut req.moderation, ctx)?;
			serde_json::to_vec(&req).map_err(AIError::RequestMarshal)
		},
		types::ChatRequest::Messages(req) => {
			let mut translated = conversion::completions::from_messages::translate_request(&req)?;
			if !preserves_gemini_signatures(ctx.provider, req.model.as_deref()) {
				translated.strip_tool_call_extra_content();
			}
			apply_openai_moderation(&mut translated.moderation, ctx)?;
			serde_json::to_vec(&translated).map_err(AIError::RequestMarshal)
		},
		types::ChatRequest::Responses(req) => {
			let conversion::openai_compat::from_responses::TranslatedRequest {
				mut request,
				namespaces,
			} = conversion::openai_compat::from_responses::translate_request(&req)?;
			if !namespaces.is_empty() {
				provider_state = Some(ProviderState::OpenAICompletions {
					namespaces: Arc::new(namespaces),
				});
			}
			if !preserves_gemini_signatures(ctx.provider, req.model.as_deref()) {
				request.strip_tool_call_extra_content();
			}
			// Google's OpenAI-compatible endpoints have no `file` part but read documents from `image_url`
			// data URLs. Vertex maps `detail` to Gemini media resolution, which has no `original`.
			// https://docs.cloud.google.com/vertex-ai/generative-ai/docs/migrate/openai/overview
			match ctx.provider {
				AIProvider::Gemini(_) => request.send_files_as_image_urls()?,
				AIProvider::Vertex(_) => {
					request.send_files_as_image_urls()?;
					request.replace_original_image_detail_with_high();
				},
				_ => {},
			}
			apply_openai_moderation(&mut request.moderation, ctx)?;
			serde_json::to_vec(&request).map_err(AIError::RequestMarshal)
		},
		// Missing: Gemini --> Completions (cross-provider translation is out of scope)
		types::ChatRequest::GenerateContent(_) => Err(AIError::UnsupportedConversion(strng::literal!(
			"gemini to completions"
		))),
	}?;
	Ok(RenderedChatRequest {
		body,
		provider_state,
		needs_fast_mode_beta: false,
	})
}

fn preserves_gemini_signatures(provider: &AIProvider, request_model: Option<&str>) -> bool {
	match provider {
		AIProvider::Gemini(_) => true,
		AIProvider::Vertex(provider) => provider.is_gemini_model(
			provider
				.model_override
				.as_ref()
				.map(|model| model.as_str())
				.or(request_model)
				.unwrap_or_default(),
		),
		_ => false,
	}
}

fn render_openai_responses(
	req: types::ChatRequest,
	ctx: &ChatRequestContext<'_>,
) -> Result<Vec<u8>, AIError> {
	match req {
		types::ChatRequest::Responses(mut req) => {
			apply_openai_moderation(&mut req.moderation, ctx)?;
			serde_json::to_vec(&req).map_err(AIError::RequestMarshal)
		},
		types::ChatRequest::Messages(req) => {
			let mut translated = conversion::responses::from_messages::translate_request(&req)?;
			apply_openai_moderation(&mut translated.moderation, ctx)?;
			serde_json::to_vec(&translated).map_err(AIError::RequestMarshal)
		},
		_ => Err(AIError::UnsupportedConversion(strng::literal!(
			"expected responses request"
		))),
	}
}

fn apply_openai_moderation(
	request_moderation: &mut Option<serde_json::Value>,
	ctx: &ChatRequestContext<'_>,
) -> Result<(), AIError> {
	let Some(moderation) = (match ctx.provider {
		AIProvider::OpenAI(provider) => provider.moderation.as_ref(),
		_ => None,
	}) else {
		return Ok(());
	};
	*request_moderation = Some(serde_json::to_value(moderation).map_err(AIError::RequestMarshal)?);
	Ok(())
}

fn render_anthropic_messages(
	req: types::ChatRequest,
	ctx: &ChatRequestContext<'_>,
) -> Result<RenderedChatRequest, AIError> {
	let mut provider_state = None;
	let (body, fast) = match req {
		types::ChatRequest::Completions(req) => {
			let xlated =
				conversion::messages::from_completions::translate(&req, ctx.prompt_caching, ctx.catalog)?;
			let fast = xlated.speed == Some(types::messages::typed::Speed::Fast);
			(
				serde_json::to_vec(&xlated).map_err(AIError::RequestMarshal)?,
				fast,
			)
		},
		types::ChatRequest::Messages(mut req) => {
			let fast = req.rest.get("speed").and_then(serde_json::Value::as_str) == Some("fast");
			if let Some(caching) = ctx.prompt_caching {
				conversion::messages::apply_prompt_caching(&mut req, caching);
			}
			(
				serde_json::to_vec(&req).map_err(AIError::RequestMarshal)?,
				fast,
			)
		},
		types::ChatRequest::Responses(req) => {
			let conversion::messages::from_responses::TranslatedRequest {
				request,
				namespaces,
			} = conversion::messages::from_responses::translate(&req, ctx.prompt_caching, ctx.catalog)?;
			if !namespaces.is_empty() {
				provider_state = Some(ProviderState::AnthropicMessages {
					namespaces: Arc::new(namespaces),
				});
			}
			let fast = request.speed == Some(types::messages::typed::Speed::Fast);
			(
				serde_json::to_vec(&request).map_err(AIError::RequestMarshal)?,
				fast,
			)
		},
		types::ChatRequest::GenerateContent(_) => {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"gemini to messages"
			)));
		},
	};
	// Fast mode rides on a beta header; make sure it is requested even when the
	// client format had no place to carry it (#4076).
	Ok(RenderedChatRequest {
		body,
		provider_state,
		needs_fast_mode_beta: fast,
	})
}

fn render_gemini_generate_content(req: types::ChatRequest) -> Result<RenderedChatRequest, AIError> {
	let mut namespaces = conversion::namespace_tools::NamespaceToolMap::default();
	let body = match req {
		// Native Gemini inbound is a passthrough, so unlike the conversions it does not depend on
		// Vertex specifics; the Gemini API provider renders through here too.
		types::ChatRequest::GenerateContent(req) => {
			serde_json::to_vec(&req).map_err(AIError::RequestMarshal)?
		},
		types::ChatRequest::Completions(req) => {
			conversion::generate_content::from_completions::translate(&req)?
		},
		types::ChatRequest::Messages(req) => {
			conversion::generate_content::from_messages::translate(&req)?
		},
		types::ChatRequest::Responses(req) => {
			let (body, map) = conversion::generate_content::from_responses::translate(&req)?;
			namespaces = map;
			body
		},
	};
	Ok(RenderedChatRequest {
		body,
		provider_state: Some(ProviderState::GeminiGenerateContent {
			namespaces: Arc::new(namespaces),
		}),
		needs_fast_mode_beta: false,
	})
}

fn render_gemini_interactions(req: types::ChatRequest) -> Result<RenderedChatRequest, AIError> {
	let rendered = match req {
		types::ChatRequest::Completions(req) => conversion::interactions::from_completions(&req)?,
		types::ChatRequest::Messages(req) => conversion::interactions::from_messages(&req)?,
		types::ChatRequest::Responses(req) => conversion::interactions::from_responses(&req)?,
		types::ChatRequest::GenerateContent(_) => {
			return Err(AIError::UnsupportedConversion(strng::literal!(
				"gemini to gemini interactions"
			)));
		},
	};
	Ok(RenderedChatRequest {
		body: rendered.body,
		provider_state: Some(ProviderState::GeminiInteractions {
			namespaces: Arc::new(rendered.namespaces),
			answered_calls: Arc::new(rendered.answered_calls),
		}),
		needs_fast_mode_beta: false,
	})
}

fn render_bedrock_converse(
	req: types::ChatRequest,
	ctx: &ChatRequestContext<'_>,
) -> Result<RenderedChatRequest, AIError> {
	let AIProvider::Bedrock(provider) = ctx.provider else {
		return Err(AIError::UnsupportedConversion(strng::literal!(
			"expected bedrock provider"
		)));
	};
	let bedrock = match req {
		types::ChatRequest::Completions(req) => conversion::bedrock::from_completions::translate(
			&req,
			provider,
			Some(ctx.headers),
			ctx.prompt_caching,
			ctx.catalog,
		),
		types::ChatRequest::Messages(req) => conversion::bedrock::from_messages::translate(
			&req,
			provider,
			Some(ctx.headers),
			ctx.prompt_caching,
			ctx.catalog,
		),
		types::ChatRequest::Responses(req) => conversion::bedrock::from_responses::translate(
			&req,
			provider,
			Some(ctx.headers),
			ctx.prompt_caching,
			ctx.catalog,
		),
		types::ChatRequest::GenerateContent(_) => Err(AIError::UnsupportedConversion(strng::literal!(
			"gemini to bedrock converse"
		))),
	}?;
	Ok(RenderedChatRequest {
		body: bedrock.body,
		provider_state: Some(ProviderState::Bedrock {
			tool_names: Arc::new(bedrock.tool_name_map),
			namespaces: Arc::new(bedrock.namespaces),
		}),
		needs_fast_mode_beta: false,
	})
}

impl ChatTranslation {
	fn provider_format(&self) -> custom::ProviderFormat {
		match self.output {
			ChatFormat::OpenAICompletions => custom::ProviderFormat::Completions,
			ChatFormat::OpenAIResponses => custom::ProviderFormat::Responses,
			ChatFormat::AnthropicMessages => custom::ProviderFormat::Messages,
			ChatFormat::BedrockConverse => match self.input {
				// Bedrock chat always renders to Converse. This format is only used for
				// shared bookkeeping (route type, custom-style labels);
				// Bedrock path setup ignores these chat distinctions for Converse.
				InputFormat::Completions => custom::ProviderFormat::Completions,
				InputFormat::Messages => custom::ProviderFormat::Messages,
				InputFormat::Responses => custom::ProviderFormat::Responses,
				_ => unreachable!("chat translation selected for non-chat input"),
			},
			ChatFormat::GeminiGenerateContent => custom::ProviderFormat::GenerateContent,
			// No route type names the Interactions API; this one selects native Gemini auth.
			ChatFormat::GeminiInteractions => custom::ProviderFormat::GenerateContent,
		}
	}

	fn render_request(
		&self,
		req: types::ChatRequest,
		ctx: &ChatRequestContext<'_>,
	) -> Result<RenderedChatRequest, AIError> {
		let mut req = req;
		if let AIProvider::Bedrock(p) = ctx.provider {
			p.sanitize_runtime_request(&mut req, ctx.catalog);
			if matches!(self.output, ChatFormat::AnthropicMessages)
				&& let types::ChatRequest::Messages(r) = &mut req
			{
				bedrock::rewrite_native_thinking(r, ctx.catalog);
			}
		}
		let body = match self.output {
			ChatFormat::OpenAICompletions => return render_openai_completions(req, ctx),
			ChatFormat::OpenAIResponses => {
				render_openai_responses(req, ctx).map(|body| RenderedChatRequest {
					body,
					provider_state: None,
					needs_fast_mode_beta: false,
				})
			},
			ChatFormat::AnthropicMessages if matches!(ctx.provider, AIProvider::Vertex(_)) => {
				let rendered = render_anthropic_messages(req, ctx)?;
				vertex::prepare_anthropic_message_body(rendered.body).map(|body| RenderedChatRequest {
					body,
					provider_state: rendered.provider_state,
					needs_fast_mode_beta: rendered.needs_fast_mode_beta,
				})
			},
			ChatFormat::AnthropicMessages => render_anthropic_messages(req, ctx),
			ChatFormat::BedrockConverse => return render_bedrock_converse(req, ctx),
			ChatFormat::GeminiInteractions => return render_gemini_interactions(req),
			ChatFormat::GeminiGenerateContent => return render_gemini_generate_content(req),
		}?;
		Ok(body)
	}

	fn render_response(
		&self,
		bytes: &Bytes,
		ctx: &ChatResponseContext<'_>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		match self.output {
			ChatFormat::OpenAICompletions => match self.input {
				InputFormat::Completions => {
					let mut resp = serde_json::from_slice::<types::completions::Response>(bytes)
						.map_err(logged_response_parsing(bytes))?;
					if resp.model.is_empty() {
						resp.model = ctx.model.to_string();
					}
					Ok(Box::new(resp))
				},
				InputFormat::Messages => {
					conversion::completions::from_messages::translate_response(bytes, ctx.model)
				},
				InputFormat::Responses => conversion::openai_compat::to_responses::translate_response(
					bytes,
					ctx.model,
					ctx.namespaces,
				),
				_ => Err(AIError::UnsupportedConversion(strng::format!(
					"from {:?} to {:?}",
					self.output,
					self.input
				))),
			},
			ChatFormat::OpenAIResponses => match self.input {
				InputFormat::Responses => AIProvider::parse_response::<types::responses::Response>(bytes),
				InputFormat::Messages => conversion::responses::from_messages::translate_response(bytes),
				_ => Err(AIError::UnsupportedConversion(strng::format!(
					"from {:?} to {:?}",
					self.output,
					self.input
				))),
			},
			ChatFormat::AnthropicMessages => match self.input {
				InputFormat::Messages => AIProvider::parse_response::<types::messages::Response>(bytes),
				InputFormat::Completions => {
					conversion::messages::from_completions::translate_response(bytes)
				},
				InputFormat::Responses => {
					conversion::messages::from_responses::translate_response(bytes, ctx.namespaces)
				},
				_ => Err(AIError::UnsupportedConversion(strng::format!(
					"from {:?} to {:?}",
					self.output,
					self.input
				))),
			},
			ChatFormat::BedrockConverse => match self.input {
				InputFormat::Completions => conversion::bedrock::from_completions::translate_response(
					bytes,
					ctx.model,
					ctx.tool_name_map,
				),
				InputFormat::Messages => conversion::bedrock::from_messages::translate_response(
					bytes,
					ctx.model,
					ctx.tool_name_map,
				),
				InputFormat::Responses => conversion::bedrock::from_responses::translate_response(
					bytes,
					ctx.model,
					ctx.tool_name_map,
					ctx.namespaces,
				),
				_ => Err(AIError::UnsupportedConversion(strng::format!(
					"from {:?} to {:?}",
					self.output,
					self.input
				))),
			},
			ChatFormat::GeminiGenerateContent => match self.input {
				InputFormat::GenerateContent => {
					AIProvider::parse_response::<types::generate_content::Response>(bytes)
				},
				InputFormat::Completions => {
					conversion::generate_content::to_completions::translate_response(bytes)
				},
				InputFormat::Messages => {
					conversion::generate_content::to_messages::translate_response(bytes)
				},
				InputFormat::Responses => {
					conversion::generate_content::to_responses::translate_response(bytes, ctx.namespaces)
				},
				_ => Err(AIError::UnsupportedConversion(strng::format!(
					"from {:?} to {:?}",
					self.output,
					self.input
				))),
			},
			ChatFormat::GeminiInteractions => {
				let answered_calls = ctx
					.answered_calls
					.expect("an Interactions request records the calls it answered");
				match self.input {
					InputFormat::Completions => {
						conversion::interactions::to_completions(bytes, answered_calls)
					},
					InputFormat::Messages => conversion::interactions::to_messages(bytes, answered_calls),
					InputFormat::Responses => {
						conversion::interactions::to_responses(bytes, answered_calls, ctx.namespaces)
					},
					_ => Err(AIError::UnsupportedConversion(strng::format!(
						"from {:?} to {:?}",
						self.output,
						self.input
					))),
				}
			},
		}
	}

	fn stream(&self, resp: Response, ctx: ChatStreamContext) -> Response {
		match self.output {
			ChatFormat::OpenAICompletions => match self.input {
				InputFormat::Completions => {
					conversion::completions::passthrough_stream(ctx.logger, ctx.log_content, resp)
				},
				InputFormat::Messages => resp.map(|b| {
					conversion::completions::from_messages::translate_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
					)
				}),
				InputFormat::Responses => resp.map(|b| {
					conversion::openai_compat::to_responses::translate_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
						ctx.namespaces,
					)
				}),
				_ => resp,
			},

			ChatFormat::OpenAIResponses => match self.input {
				InputFormat::Responses => resp.map(|b| {
					conversion::responses::passthrough_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
					)
				}),
				InputFormat::Messages => resp.map(|b| {
					conversion::responses::from_messages::translate_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
					)
				}),
				_ => resp,
			},

			ChatFormat::AnthropicMessages => match self.input {
				InputFormat::Messages => resp.map(|b| {
					conversion::messages::passthrough_stream(b, ctx.buffer_limit, ctx.logger, ctx.log_content)
				}),
				InputFormat::Completions => resp.map(|b| {
					conversion::messages::from_completions::translate_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
					)
				}),
				_ => resp,
			},

			ChatFormat::BedrockConverse => match self.input {
				InputFormat::Completions => {
					let msg = conversion::bedrock::message_id(&resp);
					let tool_name_map = ctx.tool_name_map.clone();
					resp.map(move |b| {
						conversion::bedrock::from_completions::translate_stream(
							b,
							ctx.buffer_limit,
							ctx.logger,
							&ctx.model,
							&msg,
							ctx.log_content,
							tool_name_map,
						)
					})
				},
				InputFormat::Messages => {
					let msg = conversion::bedrock::message_id(&resp);
					let tool_name_map = ctx.tool_name_map.clone();
					resp.map(move |b| {
						conversion::bedrock::from_messages::translate_stream(
							b,
							ctx.buffer_limit,
							ctx.logger,
							&ctx.model,
							&msg,
							ctx.log_content,
							tool_name_map,
						)
					})
				},
				InputFormat::Responses => {
					let msg = conversion::bedrock::message_id(&resp);
					let tool_name_map = ctx.tool_name_map.clone();
					resp.map(move |b| {
						conversion::bedrock::from_responses::translate_stream(
							b,
							ctx.buffer_limit,
							ctx.logger,
							&ctx.model,
							&msg,
							ctx.log_content,
							tool_name_map,
							ctx.namespaces,
						)
					})
				},
				_ => resp,
			},

			ChatFormat::GeminiGenerateContent => match self.input {
				InputFormat::GenerateContent => resp.map(|b| {
					conversion::generate_content::passthrough_stream(
						b,
						ctx.buffer_limit,
						ctx.logger,
						ctx.log_content,
					)
				}),
				InputFormat::Completions => resp.map(|b| {
					conversion::generate_content::to_completions::translate_stream(
						b,
						ctx.buffer_limit,
						strng::new(&ctx.model),
						ctx.logger,
						ctx.log_content,
					)
				}),
				_ => resp,
			},

			// Streamed requests are refused before they are sent.
			ChatFormat::GeminiInteractions => resp,
		}
	}

	fn error(
		&self,
		bytes: &Bytes,
		status: ::http::StatusCode,
		format: ChatErrorFormat,
	) -> Result<Bytes, AIError> {
		let unsupported = || {
			Err(AIError::UnsupportedConversion(strng::format!(
				"from {:?} error to {:?}",
				format,
				self.input
			)))
		};
		match self.output {
			ChatFormat::OpenAICompletions => match format {
				ChatErrorFormat::OpenAI => match self.input {
					InputFormat::Completions => Ok(bytes.clone()),
					InputFormat::Messages => {
						conversion::completions::from_messages::translate_error(bytes, status)
					},
					InputFormat::Responses => Ok(bytes.clone()),
					_ => unsupported(),
				},
				ChatErrorFormat::Google => match self.input {
					InputFormat::Messages => conversion::messages::translate_google_error(bytes),
					InputFormat::Responses => conversion::gemini::from_responses::translate_error(bytes),
					_ => conversion::completions::translate_google_error(bytes),
				},
				ChatErrorFormat::Anthropic => match self.input {
					InputFormat::Messages => {
						conversion::completions::from_messages::translate_error(bytes, status)
					},
					_ => unsupported(),
				},
				ChatErrorFormat::Bedrock => unsupported(),
			},

			ChatFormat::OpenAIResponses => match format {
				ChatErrorFormat::OpenAI => match self.input {
					InputFormat::Responses => Ok(bytes.clone()),
					InputFormat::Messages => {
						conversion::responses::from_messages::translate_error(bytes, status)
					},
					_ => unsupported(),
				},
				_ => unsupported(),
			},

			ChatFormat::AnthropicMessages => match format {
				ChatErrorFormat::Anthropic => match self.input {
					InputFormat::Messages => conversion::messages::translate_anthropic_error(bytes, status),
					InputFormat::Completions => {
						conversion::messages::from_completions::translate_error(bytes)
					},
					InputFormat::Responses => conversion::messages::from_responses::translate_error(bytes),
					_ => unsupported(),
				},
				ChatErrorFormat::OpenAI => match self.input {
					InputFormat::Messages => Ok(bytes.clone()),
					_ => unsupported(),
				},
				_ => unsupported(),
			},

			ChatFormat::BedrockConverse => match format {
				ChatErrorFormat::Bedrock => match self.input {
					InputFormat::Completions => conversion::bedrock::from_completions::translate_error(bytes),
					InputFormat::Messages => conversion::bedrock::from_messages::translate_error(bytes),
					InputFormat::Responses => conversion::bedrock::from_responses::translate_error(bytes),
					_ => unsupported(),
				},
				ChatErrorFormat::OpenAI => match self.input {
					InputFormat::Messages => Ok(bytes.clone()),
					_ => unsupported(),
				},
				_ => unsupported(),
			},

			ChatFormat::GeminiGenerateContent => match format {
				ChatErrorFormat::Google => match self.input {
					// Native Gemini clients expect the Google error shape; pass it through unchanged.
					InputFormat::GenerateContent => Ok(bytes.clone()),
					InputFormat::Completions => conversion::completions::translate_google_error(bytes),
					InputFormat::Messages => conversion::messages::translate_google_error(bytes),
					InputFormat::Responses => conversion::gemini::from_responses::translate_error(bytes),
					_ => unsupported(),
				},
				_ => unsupported(),
			},

			ChatFormat::GeminiInteractions => match format {
				ChatErrorFormat::Google => match self.input {
					InputFormat::Completions => conversion::completions::translate_google_error(bytes),
					InputFormat::Messages => conversion::messages::translate_google_error(bytes),
					InputFormat::Responses => conversion::gemini::from_responses::translate_error(bytes),
					_ => unsupported(),
				},
				_ => unsupported(),
			},
		}
	}
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum RequestResult {
	Success {
		request: Request,
		llm_request: LLMRequest,
		upstream_route_type: RouteType,
	},
	/// A response computed locally instead of calling the provider.
	DirectResponse(Response),
	Rejected(Response),
	GuardrailRejected {
		response: Response,
		guardrail: &'static str,
	},
}

enum PreparedRequest {
	Ready(LLMRequest),
	GuardrailRejected {
		response: Response,
		guardrail: &'static str,
	},
}

struct BufferedResponse {
	parts: ::http::response::Parts,
	bytes: Bytes,
	// Original body owner with its content extracted into `bytes` (and decoded).
	// Retains body metadata while we translate the response which we install the content back into.
	managed_body: Body,
}

// The upstream chose this representation encoding. Keep it out of the headers while the decoded
// response is translated and passed through generic response-body policies; otherwise a policy can
// replace the body with plaintext while accidentally retaining (for example) `Content-Encoding: br`.
#[derive(Clone, Copy)]
struct DeferredResponseEncoding(&'static str);

// Called once, after all response policies. Encoding here guarantees that the header describes the
// body that will actually be sent, including any transformation or ext-proc replacement. A policy
// that returns a new direct response naturally drops the extension and is therefore not encoded.
pub(crate) fn encode_deferred_response(resp: &mut Response) {
	let Some(DeferredResponseEncoding(encoding)) =
		resp.extensions_mut().remove::<DeferredResponseEncoding>()
	else {
		return;
	};
	let body = std::mem::replace(resp.body_mut(), Body::empty());
	*resp.body_mut() = body.transform_stream(|body| {
		http::compression::encode_body_stream(body, encoding)
			.expect("deferred response encoding was validated while decoding the upstream response")
	});
	resp
		.headers_mut()
		.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
	resp.headers_mut().remove(header::CONTENT_LENGTH);
	resp.headers_mut().remove(header::TRANSFER_ENCODING);
}

impl AIProvider {
	pub fn provider(&self) -> Strng {
		match self {
			AIProvider::OpenAI(_p) => openai::Provider::NAME,
			AIProvider::Anthropic(_p) => anthropic::Provider::NAME,
			AIProvider::Gemini(_p) => gemini::Provider::NAME,
			AIProvider::Vertex(_p) => vertex::Provider::NAME,
			AIProvider::Bedrock(_p) => bedrock::Provider::NAME,
			AIProvider::Azure(_p) => azure::Provider::NAME,
			AIProvider::Copilot(_p) => copilot::Provider::NAME,
			AIProvider::Databricks(_p) => databricks::Provider::NAME,
			AIProvider::Custom(p) => p
				.provider_override
				.clone()
				.unwrap_or(custom::Provider::NAME),
		}
	}
	fn default_base_path(&self) -> Option<&'static str> {
		match self {
			AIProvider::OpenAI(_) | AIProvider::Copilot(_) => Some(openai::DEFAULT_BASE_PATH),
			AIProvider::Anthropic(_) => Some(anthropic::DEFAULT_BASE_PATH),
			_ => None,
		}
	}

	/// Configuration override, applied before request transformations and model aliases.
	pub fn override_model(&self) -> Option<Strng> {
		match self {
			AIProvider::OpenAI(p) => p.model_override.clone(),
			AIProvider::Anthropic(p) => p.model_override.clone(),
			AIProvider::Gemini(p) => p.model_override.clone(),
			AIProvider::Vertex(p) => p.model_override.clone(),
			AIProvider::Bedrock(p) => p.model_override.clone(),
			AIProvider::Azure(p) => p.model_override.clone(),
			AIProvider::Copilot(p) => p.model_override.clone(),
			AIProvider::Databricks(p) => p.model_override.clone(),
			AIProvider::Custom(p) => p.model_override.clone(),
		}
	}

	pub fn supported_formats(&self, request_model: &str) -> Vec<custom::ProviderFormat> {
		use custom::ProviderFormat::*;
		match self {
			AIProvider::OpenAI(_) => vec![
				Completions,
				Responses,
				Embeddings,
				Realtime,
				Rerank,
				Decisions,
			],
			AIProvider::Copilot(_) => {
				if copilot::Provider::is_anthropic_model(request_model) {
					vec![Messages]
				} else {
					vec![Completions, Embeddings, Rerank, Responses, SystemOne]
				}
			},
			AIProvider::Azure(p) => {
				let mut formats = vec![Completions, Embeddings, Rerank, Responses];
				if matches!(p.resource_type, azure::AzureResourceType::Foundry) {
					formats.push(SystemOne);
					if p.is_anthropic_model(request_model) {
						formats.extend([AnthropicTokenCount, Messages]);
					}
				} else {
					formats.push(Decisions);
				}
				formats
			},
			// Claude omits Completions so it is translated to native Messages; see supported_chat_formats.
			AIProvider::Databricks(_) if databricks::Provider::is_anthropic_model(request_model) => {
				vec![Messages, Responses, Embeddings]
			},
			AIProvider::Databricks(_) => {
				let mut formats = vec![Completions, Responses, Embeddings];
				if databricks::Provider::is_gemini_model(request_model) {
					formats.push(GenerateContent);
				}
				formats
			},
			AIProvider::Gemini(_) => vec![Completions, Embeddings, GeminiCountTokens, Decisions],
			AIProvider::Anthropic(_) => vec![Messages, AnthropicTokenCount],
			AIProvider::Bedrock(p) => {
				let mut formats = vec![Completions, Messages, Responses, Embeddings, Rerank];
				if p.is_anthropic_model(request_model) {
					formats.push(AnthropicTokenCount);
				}
				formats
			},
			AIProvider::Vertex(p) => {
				let mut formats = if p.is_anthropic_model(request_model) {
					vec![Messages, AnthropicTokenCount]
				} else {
					vec![Completions]
				};
				if p.is_gemini_model(request_model) {
					formats.push(GeminiCountTokens);
				}
				formats.extend([Embeddings, Rerank]);
				formats
			},
			AIProvider::Custom(p) => p.formats.iter().map(|f| f.format).collect(),
		}
	}

	fn supported_chat_formats(
		&self,
		request_model: &str,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Vec<ChatFormat> {
		match self {
			AIProvider::OpenAI(_) => {
				vec![ChatFormat::OpenAIResponses, ChatFormat::OpenAICompletions]
			},

			AIProvider::Copilot(_) => {
				copilot::Provider::supported_formats_for_model(request_model, catalog)
			},

			AIProvider::Azure(p)
				if matches!(p.resource_type, azure::AzureResourceType::Foundry)
					&& p.is_anthropic_model(request_model) =>
			{
				// Foundry Claude models require the Anthropic-native endpoint; the
				// OpenAI-compatible chat/responses endpoints return api_not_supported.
				vec![ChatFormat::AnthropicMessages]
			},
			AIProvider::Azure(_) => vec![ChatFormat::OpenAIResponses, ChatFormat::OpenAICompletions],

			// Native Messages preserves Claude prompt caching, thinking and cache-token usage.
			// Keep Responses passthrough for streaming, which the Messages converter rejects.
			AIProvider::Databricks(_) if databricks::Provider::is_anthropic_model(request_model) => {
				vec![ChatFormat::AnthropicMessages, ChatFormat::OpenAIResponses]
			},
			AIProvider::Databricks(_) if databricks::Provider::is_gemini_model(request_model) => vec![
				ChatFormat::GeminiGenerateContent,
				ChatFormat::OpenAIResponses,
				ChatFormat::OpenAICompletions,
			],
			AIProvider::Databricks(_) => {
				vec![ChatFormat::OpenAIResponses, ChatFormat::OpenAICompletions]
			},

			// Native generateContent requests still pass through on an Interactions provider.
			AIProvider::Gemini(p) if p.api == gemini::GeminiApi::Interactions => {
				vec![
					ChatFormat::GeminiInteractions,
					ChatFormat::GeminiGenerateContent,
				]
			},
			AIProvider::Gemini(_) => vec![
				ChatFormat::GeminiGenerateContent,
				ChatFormat::OpenAICompletions,
			],
			AIProvider::Anthropic(_) => vec![ChatFormat::AnthropicMessages],
			AIProvider::Bedrock(p) => p.supported_chat_formats(request_model, catalog),

			AIProvider::Vertex(p) if p.is_anthropic_model(request_model) => {
				vec![ChatFormat::AnthropicMessages]
			},
			AIProvider::Vertex(p) if p.is_gemini_model(request_model) => {
				vec![
					ChatFormat::GeminiGenerateContent,
					ChatFormat::OpenAICompletions,
				]
			},
			AIProvider::Vertex(_) => vec![ChatFormat::OpenAICompletions],

			AIProvider::Custom(p) => p
				.formats
				.iter()
				.filter_map(|f| match f.format {
					custom::ProviderFormat::Completions => Some(ChatFormat::OpenAICompletions),
					custom::ProviderFormat::Messages => Some(ChatFormat::AnthropicMessages),
					custom::ProviderFormat::Responses => Some(ChatFormat::OpenAIResponses),
					custom::ProviderFormat::GenerateContent => Some(ChatFormat::GeminiGenerateContent),
					_ => None,
				})
				.collect(),
		}
	}

	fn chat_error_format(
		&self,
		translation: &ChatTranslation,
		request_model: &str,
	) -> ChatErrorFormat {
		match (self, translation.output) {
			(AIProvider::Gemini(_), ChatFormat::OpenAICompletions) => ChatErrorFormat::Google,
			(AIProvider::Vertex(p), ChatFormat::OpenAICompletions)
				if !p.is_anthropic_model(request_model) =>
			{
				ChatErrorFormat::Google
			},
			(_, ChatFormat::BedrockConverse) => ChatErrorFormat::Bedrock,
			(_, ChatFormat::AnthropicMessages) => ChatErrorFormat::Anthropic,
			(_, ChatFormat::OpenAICompletions | ChatFormat::OpenAIResponses) => ChatErrorFormat::OpenAI,
			(_, ChatFormat::GeminiGenerateContent | ChatFormat::GeminiInteractions) => {
				ChatErrorFormat::Google
			},
		}
	}

	fn chat_translation(
		&self,
		input_format: InputFormat,
		request_model: &str,
		streaming: bool,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<&'static ChatTranslation, AIError> {
		let supported = self.supported_chat_formats(request_model, catalog);
		let mut candidates = CHAT_TRANSLATIONS
			.iter()
			.filter(|translation| {
				translation.input == input_format && supported.contains(&translation.output)
			})
			.peekable();
		let buffered_only = candidates.peek().is_some();
		candidates
			.find(|translation| translation.streams || !streaming)
			.ok_or_else(|| {
				let provider = self.provider();
				AIError::UnsupportedConversion(if buffered_only {
					strng::format!("streaming {input_format:?} to provider {provider}")
				} else {
					strng::format!("from {input_format:?} to provider {provider} (supported: {supported:?})")
				})
			})
	}

	pub fn supports_format(&self, format: custom::ProviderFormat, request_model: &str) -> bool {
		self.supported_formats(request_model).contains(&format)
	}

	fn non_chat_provider_format_for(
		&self,
		input_format: InputFormat,
		request_model: &str,
	) -> Option<custom::ProviderFormat> {
		use custom::ProviderFormat::*;
		let format = match input_format {
			InputFormat::Embeddings => Embeddings,
			InputFormat::Realtime => Realtime,
			InputFormat::CountTokens => AnthropicTokenCount,
			InputFormat::GeminiCountTokens => GeminiCountTokens,
			InputFormat::Rerank => Rerank,
			InputFormat::Decisions => {
				return [Decisions, SystemOne]
					.into_iter()
					.find(|f| self.supports_format(*f, request_model));
			},
			InputFormat::SystemOne => {
				return [SystemOne, Decisions]
					.into_iter()
					.find(|f| self.supports_format(*f, request_model));
			},
			InputFormat::Detect(_)
			| InputFormat::Completions
			| InputFormat::Messages
			| InputFormat::Responses
			| InputFormat::GenerateContent => return None,
		};
		self
			.supports_format(format, request_model)
			.then_some(format)
	}

	/// Default backend policies (TLS + auth) for connecting to the provider. Split from
	/// [`Self::default_connector_target`] so callers can compute effective policies, resolve the LLM
	/// route from them, and only then pick the connection target. Returns `None` for custom providers,
	/// which require an explicit host override or provider backend.
	pub fn default_connector_policies(&self) -> Option<BackendPolicies> {
		let btls = BackendPolicies {
			backend_tls: Some(http::backendtls::SYSTEM_TRUST.clone()),
			// We will use original request for now
			..Default::default()
		};
		Some(match self {
			AIProvider::OpenAI(_)
			| AIProvider::Gemini(_)
			| AIProvider::Anthropic(_)
			| AIProvider::Databricks(_) => btls,
			AIProvider::Copilot(_) => BackendPolicies {
				backend_auth: Some(BackendAuth::new(BackendAuthKind::Copilot)),
				..btls
			},
			AIProvider::Vertex(_) => BackendPolicies {
				backend_auth: Some(BackendAuth::new(BackendAuthKind::Gcp(GcpAuth::default()))),
				..btls
			},
			AIProvider::Bedrock(p) => BackendPolicies {
				backend_auth: Some(BackendAuth::new(BackendAuthKind::Aws(AwsAuth::Implicit {
					service_name: None,
					region: None,
					assume_role: None,
					source_credentials_cache: p.source_credentials_cache.clone(),
					assume_role_cache: p.assume_role_cache.clone(),
				}))),
				..btls
			},
			AIProvider::Azure(p) => BackendPolicies {
				backend_auth: Some(BackendAuth::new(BackendAuthKind::Azure(AzureAuth {
					kind: crate::http::auth::azure::AzureAuthKind::Implicit {
						cached_cred: p.cached_cred.clone(),
					},
					scopes: Vec::new(),
				}))),
				..btls
			},
			AIProvider::Custom(_) => return None,
		})
	}

	/// Default connection target for the provider, for the given LLM route. Route-aware because some
	/// providers serve routes from different hosts (Bedrock rerank uses `bedrock-agent-runtime` and
	/// Vertex rerank uses `discoveryengine`, distinct from the chat/embeddings host). Returns `None`
	/// for custom providers, which require an explicit host override or provider backend.
	pub fn default_connector_target(&self, route_type: RouteType) -> Option<Target> {
		Some(match self {
			AIProvider::OpenAI(_) => Target::Hostname(openai::DEFAULT_HOST, 443),
			AIProvider::Copilot(_) => Target::Hostname(copilot::DEFAULT_HOST, 443),
			AIProvider::Gemini(_) => Target::Hostname(gemini::DEFAULT_HOST, 443),
			AIProvider::Anthropic(_) => Target::Hostname(anthropic::DEFAULT_HOST, 443),
			AIProvider::Vertex(p) => Target::Hostname(p.get_host(route_type), 443),
			AIProvider::Bedrock(p) => {
				// endpoint depends on model so gets reresolved here
				let endpoint = p.resolve_endpoint(route_type, None, None);
				Target::Hostname(p.get_host(route_type, endpoint), 443)
			},
			AIProvider::Azure(p) => Target::Hostname(p.get_host(route_type), 443),
			AIProvider::Databricks(p) => Target::Hostname(strng::new(p.host()), 443),
			AIProvider::Custom(_) => return None,
		})
	}

	#[allow(clippy::too_many_arguments)]
	pub fn setup_request(
		&self,
		req: &mut Request,
		route_type: RouteType,
		llm_request: Option<&LLMRequest>,
		path_override: Option<&str>,
		path_prefix: Option<&str>,
		has_host_override: bool,
		connection_target: Option<&mut Target>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> anyhow::Result<()> {
		let bedrock_endpoint = match self {
			AIProvider::Bedrock(p) => Some(p.resolve_endpoint(
				route_type,
				llm_request.map(|l| l.request_model.as_str()),
				catalog,
			)),
			_ => None,
		};
		if let Some(path_override) = path_override {
			http::modify_req_uri(req, |uri| {
				uri.path_and_query = Some(PathAndQuery::from_str(path_override)?);
				Ok(())
			})?;
		} else {
			self.set_default_path(
				req,
				route_type,
				llm_request,
				path_prefix,
				has_host_override,
				bedrock_endpoint,
			)?;
		}
		if !has_host_override {
			self.set_default_authority(req, route_type, connection_target, bedrock_endpoint)?;
		}
		self.set_required_fields(req, route_type, llm_request, bedrock_endpoint)?;
		Ok(())
	}

	fn set_path_and_query(uri: &mut http::uri::Parts, path: &str) -> anyhow::Result<()> {
		let query = uri.path_and_query.as_ref().and_then(|p| p.query());
		if let Some(query) = query {
			let separator = if path.contains('?') { "&" } else { "?" };
			uri.path_and_query = Some(PathAndQuery::from_maybe_shared(format!(
				"{}{}{}",
				path, separator, query
			))?);
		} else {
			uri.path_and_query = Some(PathAndQuery::try_from(path)?);
		};
		Ok(())
	}

	fn with_path_prefix(path: &str, path_prefix: Option<&str>) -> String {
		match path_prefix {
			Some(prefix) => format!("{}{}", prefix.trim_end_matches('/'), path),
			None => path.to_string(),
		}
	}

	pub fn set_default_path(
		&self,
		req: &mut Request,
		route_type: RouteType,
		llm_request: Option<&LLMRequest>,
		path_prefix: Option<&str>,
		has_host_override: bool,
		bedrock_endpoint: Option<bedrock::BedrockEndpoint>,
	) -> anyhow::Result<()> {
		if matches!(route_type, RouteType::Passthrough | RouteType::Detect) {
			if route_type == RouteType::Detect
				&& let AIProvider::Custom(provider) = self
				&& let Some(path) = provider.formats.iter().find_map(|f| {
					let path = f.path.as_deref()?;
					req
						.uri()
						.path()
						.ends_with(f.format.detect_path()?)
						.then_some(path)
				}) {
				return http::modify_req_uri(req, |uri| Self::set_path_and_query(uri, path));
			}
			if let Some(prefix) = path_prefix {
				http::modify_req(req, |req| {
					http::modify_uri(req, |uri| {
						let current = uri
							.path_and_query
							.as_ref()
							.map(|pq| pq.path())
							.unwrap_or("/");
						let prefix = prefix.trim_end_matches('/');
						let default_base_path = match self {
							// Clients call custom providers with the gateway's OpenAI-style `/v1` paths,
							// which a base URL path (e.g. Groq's /openai/v1) replaces, as on other routes.
							AIProvider::Custom(_) if !prefix.is_empty() => Some(openai::DEFAULT_BASE_PATH),
							_ => self.default_base_path(),
						};
						let new_path = match default_base_path {
							// For providers with a default base path (e.g. /v1), strip it so
							// that pathPrefix replaces it — consistent with non-passthrough routes.
							// If the path doesn't start with the default base, still apply
							// pathPrefix so it is never silently dropped.
							Some(base) => {
								let rest = current
									.strip_prefix(base)
									.filter(|rest| rest.is_empty() || rest.starts_with('/'))
									.unwrap_or(current);
								format!("{prefix}{rest}")
							},
							// For other providers, pathPrefix is prepended to the full path,
							// consistent with with_path_prefix used in their non-passthrough code.
							None => format!("{prefix}{current}"),
						};
						Self::set_path_and_query(uri, &new_path)?;
						Ok(())
					})
				})?;
			}
			return Ok(());
		}

		let translated = llm_request
			.is_some_and(|request| request_was_translated(self, route_type, request, bedrock_endpoint));
		if has_host_override && path_prefix.is_none() && !matches!(self, AIProvider::Custom(_)) {
			if translated {
				strip_translated_query(self, req)?;
			}
			return Ok(());
		}

		// The client's query belongs to the inbound API format (e.g. Anthropic's `?beta=true`), so
		// do not reinterpret or forward it after translation. Preserve only a Gemini query API key
		// when it remains the request's credential. Bedrock Converse is always a translation, even
		// though its route type mirrors the input format.
		if translated {
			strip_translated_query(self, req)?;
		}

		// Native Gemini paths carry their own `?alt=sse` (see `native_gemini_path`) while the
		// client's query is preserved alongside, so a client-sent `alt` would arrive upstream
		// duplicated. countTokens is unary and never sets one, but Google honours `alt=sse` there
		// too and answers with SSE framing that `CountTokensResponse` cannot parse — so drop the
		// client's `alt` on native generation and count-token routes. Stripping it here
		// rather than at parse time keeps `alt` intact on the paths above.
		if route_type == RouteType::GeminiCountTokens
			|| llm_request.is_some_and(|l| {
				matches!(
					l.provider_state,
					Some(ProviderState::GeminiGenerateContent { .. })
				)
			}) {
			strip_alt_query(req);
		}

		match self {
			AIProvider::OpenAI(_) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					let path = format!(
						"{}{}",
						path_prefix.map_or(openai::DEFAULT_BASE_PATH, |prefix| {
							prefix.trim_end_matches('/')
						}),
						openai::path_suffix(route_type)
					);
					Self::set_path_and_query(uri, &path)?;
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Copilot(_) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					let path = format!(
						"{}{}",
						path_prefix.map_or("", |prefix| prefix.trim_end_matches('/')),
						copilot::path_suffix(route_type)
					);
					Self::set_path_and_query(uri, &path)?;
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Anthropic(_) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					let path = format!(
						"{}{}",
						path_prefix.map_or(anthropic::DEFAULT_BASE_PATH, |prefix| {
							prefix.trim_end_matches('/')
						}),
						anthropic::path_suffix(route_type),
					);
					Self::set_path_and_query(uri, &path)?;
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Gemini(_) => {
				// Gemini renders use native generateContent, Interactions, countTokens, and Decisions
				// endpoints. Other formats use the OpenAI-compatible endpoints.
				let native = llm_request.and_then(|l| match l.provider_state {
					Some(ProviderState::GeminiInteractions { .. }) => {
						Some(strng::literal!(gemini::INTERACTIONS_PATH))
					},
					Some(ProviderState::GeminiGenerateContent { .. }) => Some(gemini::native_gemini_path(
						route_type,
						l.request_model.as_str(),
						l.streaming,
					)),
					_ if route_type == RouteType::GeminiCountTokens => Some(gemini::native_gemini_path(
						route_type,
						l.request_model.as_str(),
						l.streaming,
					)),
					_ => None,
				});
				http::modify_req(req, |req| {
					http::modify_uri(req, |uri| {
						let path = native.as_deref().unwrap_or(gemini::path(route_type));
						let path = Self::with_path_prefix(path, path_prefix);
						Self::set_path_and_query(uri, &path)?;
						Ok(())
					})?;
					Ok(())
				})
			},
			AIProvider::Vertex(provider) => {
				let Some(llm_request) = llm_request else {
					return Ok(());
				};
				let request_model = llm_request.request_model.as_str();
				let streaming = llm_request.streaming;
				let native_gemini = llm_request
					.provider_state
					.as_ref()
					.is_some_and(|s| matches!(s, ProviderState::GeminiGenerateContent { .. }));
				http::modify_req(req, |req| {
					http::modify_uri(req, |uri| {
						let path = if matches!(
							llm_request.provider_state,
							Some(ProviderState::VertexBatchEmbedContents)
						) {
							provider.embeddings_path(request_model, true)
						} else {
							provider.get_path_for_model(route_type, request_model, streaming, native_gemini)
						};
						let path = Self::with_path_prefix(&path, path_prefix);
						Self::set_path_and_query(uri, &path)?;
						Ok(())
					})?;
					Ok(())
				})
			},
			AIProvider::Bedrock(provider) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					if let Some(l) = llm_request {
						let endpoint = bedrock_endpoint.expect("setup_request resolves the Bedrock endpoint");
						let path = provider.get_path_for_route(
							route_type,
							l.streaming,
							l.request_model.as_str(),
							endpoint,
							bedrock_native_chat(provider, endpoint, Some(l)),
						);
						let path = Self::with_path_prefix(&path, path_prefix);
						Self::set_path_and_query(uri, &path)?;
					}
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Azure(provider) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					if let Some(l) = llm_request {
						let path = provider.get_path_for_model(route_type, l.request_model.as_str());
						let path = Self::with_path_prefix(&path, path_prefix);
						Self::set_path_and_query(uri, &path)?;
					}
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Databricks(provider) => http::modify_req(req, |req| {
				http::modify_uri(req, |uri| {
					if let Some(l) = llm_request {
						let path = provider.path_for_route(route_type, l.request_model.as_str(), l.streaming);
						let path = Self::with_path_prefix(&path, path_prefix);
						Self::set_path_and_query(uri, &path)?;
					}
					Ok(())
				})?;
				Ok(())
			}),
			AIProvider::Custom(provider) => {
				// The native Gemini formats embed the model in the path and pick the method by
				// streaming, which a static configured path cannot express, so their default is
				// the canonical Gemini API shape. A configured path still wins verbatim below,
				// which only suits single-model unary shims.
				let native = llm_request
					.filter(|_| {
						matches!(
							route_type,
							RouteType::GenerateContent | RouteType::GeminiCountTokens
						)
					})
					.map(|l| gemini::native_gemini_path(route_type, l.request_model.as_str(), l.streaming));
				http::modify_req(req, |req| {
					http::modify_uri(req, |uri| {
						if let Some(path) = provider.path_for_route(route_type) {
							Self::set_path_and_query(uri, path)?;
							return Ok(());
						}
						if let Some(native) = native.as_deref() {
							let path = Self::with_path_prefix(native, path_prefix);
							Self::set_path_and_query(uri, &path)?;
							return Ok(());
						}
						let path = match route_type {
							RouteType::Messages | RouteType::AnthropicTokenCount => format!(
								"{}{}",
								path_prefix.map_or(anthropic::DEFAULT_BASE_PATH, |prefix| {
									prefix.trim_end_matches('/')
								}),
								anthropic::path_suffix(route_type)
							),
							_ => format!(
								"{}{}",
								path_prefix.map_or(openai::DEFAULT_BASE_PATH, |prefix| {
									prefix.trim_end_matches('/')
								}),
								openai::path_suffix(route_type)
							),
						};
						Self::set_path_and_query(uri, &path)?;
						Ok(())
					})?;
					Ok(())
				})
			},
		}
	}

	pub fn set_default_authority(
		&self,
		req: &mut Request,
		route_type: RouteType,
		connection_target: Option<&mut Target>,
		bedrock_endpoint: Option<bedrock::BedrockEndpoint>,
	) -> anyhow::Result<()> {
		let authority = match self {
			AIProvider::OpenAI(_) => Authority::from_static(openai::DEFAULT_HOST_STR),
			AIProvider::Copilot(_) => Authority::from_static(copilot::DEFAULT_HOST_STR),
			AIProvider::Anthropic(_) => Authority::from_static(anthropic::DEFAULT_HOST_STR),
			AIProvider::Gemini(_) => Authority::from_static(gemini::DEFAULT_HOST_STR),
			AIProvider::Vertex(provider) => Authority::from_str(&provider.get_host(route_type))?,
			AIProvider::Azure(provider) => Authority::from_str(&provider.get_host(route_type))?,
			AIProvider::Databricks(provider) => Authority::from_str(provider.host())?,
			AIProvider::Custom(_) => return Ok(()),
			AIProvider::Bedrock(provider) => {
				let endpoint = bedrock_endpoint.expect("setup_request resolves the Bedrock endpoint");
				let host = provider.get_host(route_type, endpoint);
				// Bedrock's Mantle-vs-Runtime host is model-dependent, so align the connection target with it.
				if let Some(Target::Hostname(target_host, _)) = connection_target {
					*target_host = host.clone();
				}
				return http::modify_req(req, |req| {
					http::modify_uri(req, |uri| {
						uri.authority = Some(Authority::from_str(&host)?);
						Ok(())
					})?;
					Ok(())
				});
			},
		};
		http::modify_req(req, |req| {
			http::modify_uri(req, |uri| {
				uri.authority = Some(authority);
				Ok(())
			})?;
			Ok(())
		})
	}

	pub fn set_required_fields(
		&self,
		req: &mut Request,
		route_type: RouteType,
		llm_request: Option<&LLMRequest>,
		bedrock_endpoint: Option<bedrock::BedrockEndpoint>,
	) -> anyhow::Result<()> {
		match self {
			AIProvider::Copilot(_) => {
				copilot::Provider::set_required_headers(req.headers_mut());
				Ok(())
			},
			AIProvider::Anthropic(_) => {
				http::modify_req(req, |req| {
					if let Some(authz) = req.headers.typed_get::<headers::Authorization<Bearer>>() {
						// Check whether the backend auth location was explicitly configured by the user.
						// When explicit, we must not rewrite it
						// (e.g. Databricks Anthropic Messages API requires Authorization: Bearer <jwt>).
						let explicit_authorization = req
							.extensions
							.get::<AppliedBackendAuthLocation>()
							.is_some_and(|auth| auth.explicit);

						if authz.token().starts_with(anthropic::OAUTH_TOKEN_PREFIX) || explicit_authorization {
							// OAuth tokens ("sk-ant-oat*") keep Authorization: Bearer; drop any x-api-key.
							// Explicitly configured Authorization auth also keeps the header as-is.
							req.headers.remove("x-api-key");
						} else {
							// All other tokens are moved to x-api-key (standard API key auth).
							req.headers.remove(http::header::AUTHORIZATION);
							let mut api_key = HeaderValue::from_str(authz.token())?;
							api_key.set_sensitive(true);
							req.headers.insert("x-api-key", api_key);
						}
					}
					// https://docs.anthropic.com/en/api/versioning
					anthropic::set_version_header(&mut req.headers);
					Ok(())
				})
			},
			AIProvider::Azure(p) => {
				// Foundry's Anthropic-native endpoint requires the anthropic-version header,
				// but only for Claude models — GPT models use the OpenAI-compatible path.
				if matches!(p.resource_type, azure::AzureResourceType::Foundry)
					&& llm_request.is_some_and(|r| p.is_anthropic_model(&r.request_model))
					&& matches!(
						route_type,
						RouteType::Messages | RouteType::AnthropicTokenCount
					) {
					http::modify_req(req, |req| {
						anthropic::set_version_header(&mut req.headers);
						Ok(())
					})
				} else {
					Ok(())
				}
			},
			AIProvider::Gemini(_)
				if matches!(
					route_type,
					RouteType::GenerateContent | RouteType::GeminiCountTokens | RouteType::Decisions
				) || (matches!(route_type, RouteType::Detect | RouteType::Passthrough)
					&& !req.uri().path().contains("/openai/"))
					|| llm_request.is_some_and(|l| {
						matches!(
							l.provider_state,
							Some(
								ProviderState::GeminiGenerateContent { .. }
									| ProviderState::GeminiInteractions { .. }
							)
						)
					}) =>
			{
				http::modify_req(req, |req| {
					if let Some(authz) = req.headers.typed_get::<headers::Authorization<Bearer>>() {
						// Native Gemini prefers query API keys over the bound Bearer credential.
						// Removing parameters from an already-valid URI cannot fail.
						let _ = http::modify_query_parameters(
							&mut req.uri,
							std::iter::empty::<(&str, &str)>(),
							["key", "$key"],
						);
						let explicit_authorization = req
							.extensions
							.get::<AppliedBackendAuthLocation>()
							.is_some_and(|auth| auth.explicit);

						// The native endpoints authenticate API keys via x-goog-api-key;
						// `Authorization: Bearer` is reserved for OAuth access tokens there.
						// Google API keys use "AIza" or "AQ." prefixes, so relocate exactly
						// those, keeping OAuth tokens (ya29., JWTs, ...) and explicitly
						// configured Authorization intact.
						if !explicit_authorization
							&& gemini::API_KEY_PREFIXES
								.iter()
								.any(|prefix| authz.token().starts_with(prefix))
						{
							req.headers.remove(http::header::AUTHORIZATION);
							let mut api_key = HeaderValue::from_str(authz.token())?;
							api_key.set_sensitive(true);
							req.headers.insert("x-goog-api-key", api_key);
						}
					}
					Ok(())
				})
			},
			AIProvider::Bedrock(provider) => http::modify_req(req, |req| {
				// AWS signing needs the region on every Bedrock request, host override or not.
				req.extensions.insert(bedrock::AwsRegion {
					region: provider.region.as_str().to_string(),
				});
				// Mantle signs under a different service name; set it here so it survives a host override.
				if let Some(service) =
					bedrock_endpoint.and_then(|endpoint| provider.signing_service_name(endpoint))
				{
					req
						.extensions
						.insert(crate::http::auth::aws::DefaultAwsServiceName(
							service.to_string(),
						));
				}
				// Native chat serves Messages via the Anthropic-native API; Mantle also serves count-tokens.
				let anthropic_native = match (route_type, bedrock_endpoint) {
					(RouteType::Messages, Some(endpoint)) => {
						bedrock_native_chat(provider, endpoint, llm_request)
					},
					(RouteType::AnthropicTokenCount, endpoint) => {
						endpoint == Some(bedrock::BedrockEndpoint::Mantle)
					},
					_ => false,
				};
				if anthropic_native {
					anthropic::set_version_header(&mut req.headers);
					conversion::bedrock::filter_native_beta_header(&mut req.headers)?;
				}
				// Converse carries the guardrail in the body; the native APIs take it as headers.
				if matches!(
					route_type,
					RouteType::Messages | RouteType::Responses | RouteType::Completions
				) && bedrock_endpoint == Some(bedrock::BedrockEndpoint::Runtime)
					&& bedrock_native_chat(provider, bedrock::BedrockEndpoint::Runtime, llm_request)
					&& let (Some(identifier), Some(version)) =
						(&provider.guardrail_identifier, &provider.guardrail_version)
				{
					req.headers.insert(
						"x-amzn-bedrock-guardrailidentifier",
						HeaderValue::from_str(identifier)?,
					);
					req.headers.insert(
						"x-amzn-bedrock-guardrailversion",
						HeaderValue::from_str(version)?,
					);
				}
				Ok(())
			}),
			AIProvider::Vertex(_)
				if matches!(
					route_type,
					RouteType::Messages | RouteType::AnthropicTokenCount
				) =>
			{
				http::modify_req(req, |req| {
					vertex::filter_anthropic_beta_header(&mut req.headers)?;
					Ok(())
				})
			},
			_ => Ok(()),
		}
	}

	// Anthropic does not like CORS requests, but we are not really directly CORS since we are proxying requests.
	// Securing the requests and management of CORS is handled by the proxy so we just directly send.
	pub fn strip_browser_cors_headers(&self, req: &mut Request) {
		if !matches!(self, AIProvider::Anthropic(_)) {
			return;
		}

		let headers = req.headers_mut();
		headers.remove("origin");
		headers.remove("access-control-request-method");
		headers.remove("access-control-request-headers");

		let sec_fetch_headers: Vec<HeaderName> = headers
			.keys()
			.filter(|name| name.as_str().starts_with("sec-fetch-"))
			.cloned()
			.collect();
		for name in sec_fetch_headers {
			headers.remove(name);
		}
	}

	pub async fn process_completions_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::completions::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		// If a user doesn't request usage (or explicitly disables it), we will not get token information which we need
		// We always set it.
		// TODO?: this may impact the user, if they make assumptions about the stream NOT including usage.
		// Notably, this adds a final SSE event.
		// We could actually go remove that on the response, but it would mean we cannot do passthrough-parsing,
		// so unless we have a compelling use case for it, for now we keep it.
		if req.stream.unwrap_or_default() {
			req
				.stream_options
				.get_or_insert_with(|| types::completions::StreamOptions {
					include_usage: true,
					rest: Default::default(),
				})
				.include_usage = true;
		}
		if matches!(
			self,
			AIProvider::OpenAI(_)
				| AIProvider::Copilot(_)
				| AIProvider::Azure(_)
				| AIProvider::Bedrock(_)
		) {
			req.normalize_openai_token_limit();
		}
		self
			.process_chat_request(
				backend_info,
				policies,
				InputFormat::Completions,
				req.stream.unwrap_or_default(),
				req,
				parts,
				managed_body,
				tokenize,
				log,
				catalog,
				types::ChatRequest::Completions,
			)
			.await
	}

	pub async fn process_messages_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::messages::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_chat_request(
				backend_info,
				policies,
				InputFormat::Messages,
				req.stream.unwrap_or_default(),
				req,
				parts,
				managed_body,
				tokenize,
				log,
				catalog,
				types::ChatRequest::Messages,
			)
			.await
	}

	pub async fn process_gemini_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<RequestResult, AIError> {
		// The Gemini wire body carries neither model nor a stream flag; both come from the
		// URI: models/{model}:generateContent vs models/{model}:streamGenerateContent.
		let streaming = req.uri().path().ends_with(":streamGenerateContent");
		let json_stream = streaming && !query_requests_sse(req.uri());
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::generate_content::Request>(policies, req, log)
			.await?;
		req.streaming = streaming;
		req.json_stream = json_stream;
		self.apply_model_alias(policies, &mut req);

		self
			.process_chat_request(
				backend_info,
				policies,
				InputFormat::GenerateContent,
				streaming,
				req,
				parts,
				managed_body,
				tokenize,
				log,
				catalog,
				|req| types::ChatRequest::GenerateContent(req.inner),
			)
			.await
	}

	pub async fn process_embeddings_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::embeddings::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::Embeddings,
				req,
				parts,
				managed_body,
				tokenize,
				log,
				|provider, req, _, llm| provider.render_embeddings_request(req, llm),
			)
			.await
	}

	pub async fn process_rerank_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::rerank::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::Rerank,
				req,
				parts,
				managed_body,
				tokenize,
				log,
				|provider, req, _, _| provider.render_rerank_request(req),
			)
			.await
	}

	pub async fn process_decisions_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::decisions::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::Decisions,
				req,
				parts,
				managed_body,
				tokenize,
				log,
				|provider, req, _, llm| match provider
					.non_chat_provider_format_for(InputFormat::Decisions, &llm.request_model)
				{
					Some(custom::ProviderFormat::Decisions) if matches!(provider, AIProvider::Gemini(_)) => {
						let (body, state) = conversion::gemini::from_decisions::translate(req)?;
						llm.provider_state = Some(ProviderState::GeminiDecisions(Arc::new(state)));
						Ok(body)
					},
					Some(custom::ProviderFormat::SystemOne) => {
						let (body, state) = conversion::systemone::from_decisions::translate(req)?;
						llm.provider_state = Some(ProviderState::SystemOneDecisions(Arc::new(state)));
						Ok(body)
					},
					_ => serde_json::to_vec(req).map_err(AIError::RequestMarshal),
				},
			)
			.await
	}

	pub async fn process_systemone_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::systemone::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::SystemOne,
				req,
				parts,
				managed_body,
				tokenize,
				log,
				|provider, req, _, llm| match provider
					.non_chat_provider_format_for(InputFormat::SystemOne, &llm.request_model)
				{
					Some(custom::ProviderFormat::Decisions) if matches!(provider, AIProvider::Gemini(_)) => {
						let (body, state) = conversion::gemini::from_systemone::translate(req)?;
						llm.provider_state = Some(ProviderState::GeminiSystemOne(Arc::new(state)));
						Ok(body)
					},
					Some(custom::ProviderFormat::Decisions) => {
						let (body, state) = conversion::systemone::from_systemone::translate(req)?;
						llm.provider_state = Some(ProviderState::DecisionsSystemOne(Arc::new(state)));
						Ok(body)
					},
					_ => serde_json::to_vec(req).map_err(AIError::RequestMarshal),
				},
			)
			.await
	}

	pub async fn process_responses_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<RequestResult, AIError> {
		let (mut parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::responses::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		// Strip client-specific headers that cause AWS signature mismatches for Bedrock
		if matches!(self, AIProvider::Bedrock(_)) {
			parts.headers.remove("conversation_id");
			parts.headers.remove("session_id");
		}

		self
			.process_chat_request(
				backend_info,
				policies,
				InputFormat::Responses,
				req.stream.unwrap_or_default(),
				req,
				parts,
				managed_body,
				tokenize,
				log,
				catalog,
				types::ChatRequest::Responses,
			)
			.await
	}

	pub async fn process_count_tokens_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		req: Request,
		policies: Option<&Policy>,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<RequestResult, AIError> {
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::count_tokens::Request>(policies, req, log)
			.await?;
		self.apply_model_alias(policies, &mut req);

		// Some Anthropic-compatible clients (e.g. Claude Code) always call
		// `/v1/messages/count_tokens`. For providers/models without a native
		// count-tokens endpoint, we must still answer this route, so we fall
		// back to local token estimation using the normalized messages payload.
		// Bedrock Runtime's CountTokens API only covers Claude 4.6 and older, so Runtime always
		// counts locally; Mantle serves Anthropic's native count_tokens for current models.
		let model = req
			.model
			.as_deref()
			.ok_or_else(|| AIError::MissingField("model not specified".into()))?;
		let use_local = !self.supports_format(custom::ProviderFormat::AnthropicTokenCount, model)
			|| matches!(self, AIProvider::Bedrock(p)
				if p.resolve_endpoint(RouteType::AnthropicTokenCount, Some(model), catalog)
					== bedrock::BedrockEndpoint::Runtime);
		if use_local {
			let count = local_token_count(&req);
			let body = serde_json::to_vec(&types::count_tokens::Response {
				input_tokens: count,
			})
			.map_err(AIError::ResponseMarshal)?;
			let resp = ::http::Response::builder()
				.status(::http::StatusCode::OK)
				.header(::http::header::CONTENT_TYPE, "application/json")
				.body(Body::from(body))
				.expect("failed to build count_tokens response");
			return Ok(RequestResult::DirectResponse(resp));
		}

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::CountTokens,
				req,
				parts,
				managed_body,
				false,
				log,
				move |provider, req, _parts, llm| {
					provider.render_count_tokens_request(req, &llm.request_model)
				},
			)
			.await
	}

	pub async fn process_gemini_count_tokens_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		req: Request,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		// Like generateContent, the model comes from the URI, not the body — except that Vertex
		// countTokens does accept a body-level one, which stands in when the URI has none (an
		// `endpoints/{id}:countTokens` path, say).
		let (parts, managed_body, mut req) = self
			.read_body_and_default_model::<types::generate_content::CountTokensRequest>(
				policies, req, log,
			)
			.await?;
		self.apply_model_alias(policies, &mut req);

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::GeminiCountTokens,
				req,
				parts,
				managed_body,
				false,
				log,
				|provider, req, _, llm| {
					provider.render_gemini_count_tokens_request(req, &llm.request_model)
				},
			)
			.await
	}

	/// A model in the path (Bedrock, Vertex, Gemini) is mutated like a multipart `model`: against a
	/// stand-in object holding only `model`, with the result written back to the path.
	/// Returns whether the request has a model in the path.
	fn mutate_path_model(
		policies: Option<&Policy>,
		parts: &mut Parts,
		log: &mut Option<&mut RequestLog>,
	) -> Result<bool, AIError> {
		let Some(original) = types::detect::extract_model_from_path(parts.uri.path()) else {
			return Ok(false);
		};
		let Some(policies) = policies else {
			return Ok(true);
		};
		let mutated = policies
			.apply_request_body_mutations(serde_json::json!({ "model": original.as_str() }), log)?;
		let model = mutated
			.get("model")
			.and_then(serde_json::Value::as_str)
			.ok_or_else(|| AIError::MissingField("model not specified".into()))?;
		let model = policies
			.resolve_model_alias(model)
			.map_or(model, |m| m.as_str());
		if model == original.as_str() {
			return Ok(true);
		}
		model_router::OriginalModel::record(&mut parts.extensions, original.to_string());
		if !agent_llm::model_path::is_safe_resource_name(model) {
			return Err(AIError::UnsupportedModel);
		}
		if let Some(path) = model_router::rewrite_path_model(parts.uri.path(), model) {
			let mut uri = parts.uri.clone().into_parts();
			Self::set_path_and_query(&mut uri, &path).map_err(|_| AIError::UnsupportedModel)?;
			parts.uri = ::http::Uri::from_parts(uri).map_err(|_| AIError::UnsupportedModel)?;
		}
		Ok(true)
	}

	pub async fn process_detect_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		hreq: Request,
		log: &mut Option<&mut RequestLog>,
	) -> Result<RequestResult, AIError> {
		// We don't use read_body_and_default_model here because we need a lot of special logic
		// Unfortunately we buffer just due to how our interface works. Ideally we could not when
		// it is not even JSON
		let buffer = http::buffer_limit(&hreq);
		let is_json = hreq
			.headers()
			.typed_get::<headers::ContentType>()
			.map(|v| v == headers::ContentType::json())
			.unwrap_or_default();
		let multipart_boundary = model_router::multipart_boundary(&hreq);
		let operation = model_router::classify_operation(hreq.uri().path());
		let (mut parts, mut managed_body) = hreq.into_parts();
		let cached = managed_body.remove_extension::<json::ParsedJson>();
		let Ok(bytes) = http::read_body_with_limit(managed_body.take_content(), buffer).await else {
			return Err(AIError::RequestTooLarge);
		};

		let path_model = Self::mutate_path_model(policies, &mut parts, log)?;

		let mut req = if is_json {
			match cached {
				Some(json::ParsedJson(value)) => Ok(value),
				None => serde_json::from_slice(bytes.as_ref())
					.map_err(|err| AIError::RequestParsing(InputFormat::Detect(None), err)),
			}
			.and_then(|mut value| {
				// The provider model and body mutations may rewrite the model, so record the client's
				// first. A path model takes precedence over the body's and was recorded by
				// mutate_path_model.
				if !path_model && let Some(model) = value.get("model").and_then(serde_json::Value::as_str) {
					model_router::OriginalModel::record(&mut parts.extensions, model.to_string());
				}
				// Replace only a model the client sent, and before body mutations so they still win.
				if let Some(provider_model) = self.override_model()
					&& let Some(model) = value.get_mut("model")
				{
					*model = provider_model.as_str().into();
				}
				match policies {
					Some(p) => p.apply_request_body_mutations(value, log),
					None => Ok(value),
				}
			})
			.map(types::detect::Request::Json)
			.unwrap_or_else(|_| types::detect::Request::new_raw(bytes))
		} else if let Some(boundary) = multipart_boundary {
			// Multipart bodies (e.g. audio transcriptions, image edits) are forwarded as-is, but we still
			// read `model` so it can be logged and transformed like a JSON request's.
			let mut body = bytes;
			let mut model = model_router::multipart_model(&body, &boundary).await.ok();
			// Body mutations (`transformation`, `overrides`, `defaults`) are defined over a JSON object,
			// such as `model: llmRequest.model.stripPrefix("openai/")`. To reuse them, we evaluate them
			// against a stand-in object holding only the form's `model`. Of the result we only take
			// `model` back: other form fields are opaque, so mutations to them cannot apply here.
			if let Some(p) = policies
				&& p.has_request_body_mutations()
				&& let Some(original) = &model
			{
				if !path_model {
					model_router::OriginalModel::record(&mut parts.extensions, original.clone());
				}
				let mutated =
					p.apply_request_body_mutations(serde_json::json!({ "model": original }), log)?;
				// Rewrite only the `model` form field, leaving the rest (such as the uploaded file)
				// byte-for-byte intact. A body we cannot parse is forwarded unchanged, as Detect does
				// with malformed JSON.
				if let Some(target) = mutated.get("model").and_then(serde_json::Value::as_str)
					&& target != original
					&& let Ok(Some((rewritten, _))) =
						model_router::rewrite_multipart_body_model(&body, &boundary, target).await
				{
					body = rewritten;
					model = Some(target.to_string());
				}
			}
			types::detect::Request::Multipart { body, model }
		} else {
			types::detect::Request::new_raw(bytes)
		};
		// The model lives in the path, so body mutations must not add it to the body.
		if path_model
			&& let types::detect::Request::Json(body) = &mut req
			&& let Some(body) = body.as_object_mut()
		{
			body.remove("model");
		}

		self
			.process_non_chat_request(
				backend_info,
				policies,
				InputFormat::Detect(operation),
				req,
				parts,
				managed_body,
				false,
				log,
				|_, req, _, _| match req {
					types::detect::Request::Raw(bytes)
					| types::detect::Request::Multipart { body: bytes, .. } => Ok(bytes.to_vec()),
					types::detect::Request::Json(value) => {
						serde_json::to_vec(value).map_err(AIError::RequestMarshal)
					},
				},
			)
			.await
	}

	fn render_count_tokens_request(
		&self,
		req: &types::count_tokens::Request,
		request_model: &str,
	) -> Result<Vec<u8>, AIError> {
		match self {
			// Bedrock reaches here only for Mantle, which serves Anthropic's native count_tokens.
			AIProvider::Anthropic(_) | AIProvider::Custom(_) | AIProvider::Bedrock(_) => {
				serde_json::to_vec(req).map_err(AIError::RequestMarshal)
			},
			AIProvider::Vertex(provider) => {
				let body = serde_json::to_vec(req).map_err(AIError::RequestMarshal)?;
				provider.prepare_anthropic_count_tokens_body(body)
			},
			AIProvider::Azure(p)
				if matches!(p.resource_type, azure::AzureResourceType::Foundry)
					&& p.is_anthropic_model(request_model) =>
			{
				serde_json::to_vec(req).map_err(AIError::RequestMarshal)
			},
			_ => Err(AIError::UnsupportedConversion(strng::literal!(
				"count_tokens not supported for this provider"
			))),
		}
	}

	/// Native Gemini countTokens is passthrough, so the upstream must speak it natively; there is
	/// no conversion from other providers' count-tokens endpoints.
	fn render_gemini_count_tokens_request(
		&self,
		req: &types::generate_content::CountTokensRequest,
		request_model: &str,
	) -> Result<Vec<u8>, AIError> {
		match self {
			AIProvider::Gemini(_) => serde_json::to_vec(req).map_err(AIError::RequestMarshal),
			AIProvider::Vertex(p) if p.is_gemini_model(request_model) => {
				serde_json::to_vec(req).map_err(AIError::RequestMarshal)
			},
			AIProvider::Custom(p) if p.supports(custom::ProviderFormat::GeminiCountTokens) => {
				serde_json::to_vec(req).map_err(AIError::RequestMarshal)
			},
			_ => Err(AIError::UnsupportedConversion(strng::format!(
				"from GeminiCountTokens to provider {}",
				self.provider()
			))),
		}
	}

	fn render_embeddings_request(
		&self,
		req: &types::embeddings::Request,
		llm: &mut LLMRequest,
	) -> Result<Vec<u8>, AIError> {
		match self {
			AIProvider::Custom(_)
			| AIProvider::OpenAI(_)
			| AIProvider::Azure(_)
			| AIProvider::Databricks(_)
			| AIProvider::Gemini(_)
			| AIProvider::Anthropic(_) => serde_json::to_vec(req).map_err(AIError::RequestMarshal),
			AIProvider::Copilot(_) => conversion::copilot::from_embeddings::translate(req),
			AIProvider::Vertex(p) => {
				let (body, state) = conversion::vertex::from_embeddings::translate(req, p)?;
				llm.provider_state = state;
				Ok(body)
			},
			AIProvider::Bedrock(_) => conversion::bedrock::from_embeddings::translate(req),
		}
	}

	fn render_rerank_request(&self, req: &types::rerank::Request) -> Result<Vec<u8>, AIError> {
		match self {
			AIProvider::Custom(_)
			| AIProvider::OpenAI(_)
			| AIProvider::Copilot(_)
			| AIProvider::Azure(_)
			| AIProvider::Databricks(_)
			| AIProvider::Gemini(_)
			| AIProvider::Anthropic(_) => serde_json::to_vec(req).map_err(AIError::RequestMarshal),
			AIProvider::Vertex(p) => conversion::vertex::from_rerank::translate(req, p),
			AIProvider::Bedrock(p) => conversion::bedrock::from_rerank::translate(req, p),
		}
	}

	fn apply_model_alias(&self, policies: Option<&Policy>, req: &mut impl RequestType) {
		if let Some(p) = policies {
			// Apply model alias resolution
			if req.supports_model()
				&& let Some(model) = req.model()
				&& let Some(aliased) = p.resolve_model_alias(model.as_str())
			{
				*model = aliased.to_string();
			}
		}
	}

	#[allow(clippy::too_many_arguments)]
	async fn prepare_request(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		original_format: InputFormat,
		req: &mut impl RequestType,
		parts: &mut Parts,
		provider_format: Option<custom::ProviderFormat>,
		chat_output: Option<ChatFormat>,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
	) -> Result<PreparedRequest, AIError> {
		let mut guardrail_rejection = None;
		if let Some(p) = policies {
			p.apply_prompt_enrichment(req);

			if original_format.supports_prompt_guard() {
				let client =
					PolicyClient::new(backend_info.inputs.clone()).with_parent_extensions(&parts.extensions);
				let http_headers = &parts.headers;
				let claims = parts.extensions.get::<Claims>().cloned();
				let original = log.as_ref().and_then(|l| l.request_snapshot.clone());
				let guardrail_log = log.as_ref().map(|l| l.guardrails.clone());
				if let Some((response, guardrail)) = p
					.apply_prompt_guard(
						&client,
						req,
						http_headers,
						claims,
						original.as_deref(),
						guardrail_log.as_ref(),
					)
					.await
					.map_err(|e| {
						warn!("failed to call prompt guard webhook: {e}");
						AIError::PromptWebhookError
					})? {
					guardrail_rejection = Some((response, guardrail));
				}
			}
		}

		let mut llm_info =
			req.to_llm_request(self.provider(), tokenize && guardrail_rejection.is_none())?;
		llm_info.original_model = parts
			.extensions
			.get::<model_router::OriginalModel>()
			.map(|m| strng::new(&m.0))
			.filter(|m| *m != llm_info.request_model);
		if let Some(log) = log
			&& log.original_model.is_none()
		{
			log.original_model = llm_info.original_model.as_ref().map(|m| m.to_string());
		}
		if matches!(original_format, InputFormat::Detect(_)) {
			llm_info.input_format = original_format;
			types::detect::amend_request_info(&mut llm_info, parts.uri.path());
		}
		llm_info.cache_convention = cache_convention_for(
			self,
			provider_format,
			chat_output,
			&llm_info.request_model,
			parts.uri.path(),
		);
		if let Some(log) = log
			&& original_format.supports_prompt_guard()
		{
			if log.database_llm == Some(crate::types::frontend::DatabaseLlmMode::Full) {
				log.input_messages = Some(req.get_messages_v2().into());
			}
			if log.cel.cel_context.needs_llm_prompt() {
				llm_info.prompt = Some(req.get_messages().into());
			}
		}

		if let Some((response, guardrail)) = guardrail_rejection {
			// Rejections skip the success path that normally attaches LLM metadata.
			if let Some(log) = log {
				log.llm_request = Some(llm_info);
			}
			return Ok(PreparedRequest::GuardrailRejected {
				response,
				guardrail,
			});
		}

		Ok(PreparedRequest::Ready(llm_info))
	}

	#[allow(clippy::too_many_arguments)]
	async fn process_chat_request<T, F>(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		original_format: InputFormat,
		streaming: bool,
		mut req: T,
		mut parts: Parts,
		mut managed_body: Body,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		catalog: agent_llm::model_catalog::Catalog<'_>,
		chat_request: F,
	) -> Result<RequestResult, AIError>
	where
		T: RequestType,
		F: FnOnce(T) -> types::ChatRequest,
	{
		let request_model = req
			.model()
			.as_deref()
			.ok_or_else(|| AIError::MissingField("model not specified".into()))?;
		let chat_translation =
			self.chat_translation(original_format, request_model, streaming, catalog)?;
		let provider_format = chat_translation.provider_format();
		let prepared = self
			.prepare_request(
				backend_info,
				policies,
				original_format,
				&mut req,
				&mut parts,
				Some(provider_format),
				Some(chat_translation.output),
				tokenize,
				log,
			)
			.await?;
		let mut llm_info = match prepared {
			PreparedRequest::Ready(llm_info) => llm_info,
			PreparedRequest::GuardrailRejected {
				response,
				guardrail,
			} => {
				return Ok(RequestResult::GuardrailRejected {
					response,
					guardrail,
				});
			},
		};
		let rendered = chat_translation.render_request(
			chat_request(req),
			&ChatRequestContext {
				provider: self,
				headers: &parts.headers,
				prompt_caching: policies.and_then(|p| p.prompt_caching.as_ref()),
				catalog,
			},
		)?;
		llm_info.provider_state = rendered.provider_state;
		// Couldn't find a better place to apply it, needs to be after rendered. but before generating the request.
		let body = match policies {
			Some(p) => p.apply_final_transformations(rendered.body, log)?,
			None => rendered.body,
		};
		if rendered.needs_fast_mode_beta {
			anthropic::append_beta_header(&mut parts.headers, anthropic::FAST_MODE_BETA);
		}
		parts.headers.remove(header::CONTENT_LENGTH);
		managed_body.replace_bytes(body.into());
		parts.headers.remove(header::TRANSFER_ENCODING);
		let req = Request::from_parts(parts, managed_body);
		Ok(RequestResult::Success {
			request: req,
			llm_request: llm_info,
			upstream_route_type: provider_format.route_type(),
		})
	}

	#[allow(clippy::too_many_arguments)]
	async fn process_non_chat_request<T, F>(
		&self,
		backend_info: &crate::http::auth::BackendInfo,
		policies: Option<&Policy>,
		original_format: InputFormat,
		mut req: T,
		mut parts: Parts,
		mut managed_body: Body,
		tokenize: bool,
		log: &mut Option<&mut RequestLog>,
		render: F,
	) -> Result<RequestResult, AIError>
	where
		T: RequestType,
		F: FnOnce(&AIProvider, &T, &Parts, &mut LLMRequest) -> Result<Vec<u8>, AIError>,
	{
		// Detect is raw passthrough and keeps its client-facing route type upstream.
		let provider_format = match original_format {
			InputFormat::Detect(_) => None,
			_ => Some(
				self
					.non_chat_provider_format_for(
						original_format,
						req
							.model()
							.as_deref()
							.ok_or_else(|| AIError::MissingField("model not specified".into()))?,
					)
					.ok_or_else(|| {
						AIError::UnsupportedConversion(strng::format!(
							"from {original_format:?} to provider {}",
							self.provider()
						))
					})?,
			),
		};
		let prepared = self
			.prepare_request(
				backend_info,
				policies,
				original_format,
				&mut req,
				&mut parts,
				provider_format,
				None,
				tokenize,
				log,
			)
			.await?;
		let mut llm_info = match prepared {
			PreparedRequest::Ready(llm_info) => llm_info,
			PreparedRequest::GuardrailRejected {
				response,
				guardrail,
			} => {
				return Ok(RequestResult::GuardrailRejected {
					response,
					guardrail,
				});
			},
		};
		let body = render(self, &req, &parts, &mut llm_info)?;
		// Couldn't find a better place to apply it, needs to be after rendered. but before generating the request.
		let body = match policies {
			Some(p) if req.body_is_json() => p.apply_final_transformations(body, log)?,
			Some(p) if p.has_final_transformations() => {
				warn!("skipping final transformations: request body is not json");
				body
			},
			_ => body,
		};
		parts.headers.remove(header::CONTENT_LENGTH);
		managed_body.replace_bytes(body.into());
		parts.headers.remove(header::TRANSFER_ENCODING);
		let req = Request::from_parts(parts, managed_body);
		Ok(RequestResult::Success {
			request: req,
			llm_request: llm_info,
			upstream_route_type: match provider_format {
				Some(format) => format.route_type(),
				None => RouteType::Detect,
			},
		})
	}

	#[allow(clippy::too_many_arguments)]
	pub async fn process_response(
		&self,
		client: PolicyClient,
		mut req: LLMRequest,
		rate_limit: LLMResponsePolicies,
		req_snapshot: Option<Arc<RequestSnapshot>>,
		logging: LLMLogging,
		model_catalog: Option<&Arc<catalog::ModelCatalog>>,
		resp: Response,
	) -> Result<Response, AIError> {
		// Detect requests are opaque, so the response decides how it is handled: event streams are
		// inspected as they pass, JSON is buffered, and anything else (e.g. audio) has no usage to read.
		if matches!(req.input_format, InputFormat::Detect(_))
			&& !req.streaming
			&& resp.status().is_success()
			&& resp.headers().contains_key(header::CONTENT_TYPE)
		{
			match http::classify_content_type(resp.headers()) {
				http::WellKnownContentTypes::Sse => req.streaming = true,
				http::WellKnownContentTypes::Json => {},
				http::WellKnownContentTypes::Unknown => {
					let (mut parts, body) = resp.into_parts();
					let llm_info = LLMInfo::new(req, LLMResponse::default());
					parts
						.extensions
						.insert(crate::cel::LLMContext::from_llm_info(
							llm_info.clone(),
							model_catalog.map(Arc::as_ref),
						));
					let resp = Response::from_parts(parts, body);
					// There is no usage to read, but remote rate limits with a `cost` expression still charge.
					if !rate_limit.local_rate_limit.is_empty() || rate_limit.remote_rate_limit.is_some() {
						let exec = cel::Executor::new_response(req_snapshot.as_deref(), &resp);
						amend_tokens(rate_limit, &llm_info, exec);
					}
					logging.response.store(Some(llm_info));
					return Ok(resp);
				},
			}
		}
		// Non-success responses are plain JSON, not event-stream data.
		// Only enter the streaming path for successful responses; errors
		// fall through to the buffered path where process_error translates them.
		if req.streaming && resp.status().is_success() {
			return self.process_streaming(
				client,
				req,
				rate_limit,
				req_snapshot,
				logging,
				model_catalog.cloned(),
				resp,
			);
		}
		let model_catalog = model_catalog.map(Arc::as_ref);

		let buffered = Self::buffer_response(resp).await?;

		match req.input_format {
			InputFormat::CountTokens => {
				self.process_count_tokens_response(req, buffered, model_catalog, &logging.response)
			},
			InputFormat::GeminiCountTokens => {
				self.process_gemini_count_tokens_response(req, buffered, model_catalog, &logging.response)
			},
			InputFormat::Embeddings => self.process_non_chat_buffered_response(
				req,
				rate_limit,
				req_snapshot.as_deref(),
				buffered,
				model_catalog,
				&logging.response,
				|req, headers, bytes| self.process_embeddings_response(req, headers, bytes),
			),
			InputFormat::Rerank => self.process_non_chat_buffered_response(
				req,
				rate_limit,
				req_snapshot.as_deref(),
				buffered,
				model_catalog,
				&logging.response,
				|_, _, bytes| self.process_rerank_response(bytes),
			),
			InputFormat::Decisions => self.process_non_chat_buffered_response(
				req,
				rate_limit,
				req_snapshot.as_deref(),
				buffered,
				model_catalog,
				&logging.response,
				|req, _, bytes| self.process_decisions_response(req, bytes),
			),
			InputFormat::SystemOne => self.process_non_chat_buffered_response(
				req,
				rate_limit,
				req_snapshot.as_deref(),
				buffered,
				model_catalog,
				&logging.response,
				|req, _, bytes| self.process_systemone_response(req, bytes),
			),
			_ => {
				self
					.process_chat_or_detect_buffered_response(
						client,
						req,
						rate_limit,
						req_snapshot,
						logging,
						model_catalog,
						buffered,
					)
					.await
			},
		}
	}

	#[allow(clippy::too_many_arguments)]
	async fn process_chat_or_detect_buffered_response(
		&self,
		client: PolicyClient,
		req: LLMRequest,
		rate_limit: LLMResponsePolicies,
		req_snapshot: Option<Arc<RequestSnapshot>>,
		logging: LLMLogging,
		model_catalog: Option<&catalog::ModelCatalog>,
		buffered: BufferedResponse,
	) -> Result<Response, AIError> {
		let LLMLogging {
			response: log,
			guardrails: guardrail_log,
			content: log_content,
		} = logging;
		let BufferedResponse {
			mut parts,
			bytes,
			mut managed_body,
		} = buffered;

		let (llm_resp, body) = if !parts.status.is_success() {
			let body = self.process_error(
				&req,
				parts.status,
				&bytes,
				model_catalog.map(|c| c.as_handle()),
			)?;
			(LLMResponse::default(), body)
		} else {
			let mut resp = self.translate_chat_or_detect_response(
				&req,
				&bytes,
				model_catalog.map(|c| c.as_handle()),
			)?;
			let prompt_guard_headers =
				response_prompt_guard_headers(&parts.headers, rate_limit.request_traceparent.as_ref());

			// Apply response prompt guard
			if req.input_format.supports_prompt_guard() && !rate_limit.prompt_guard.is_empty() {
				let llm = Box::new(LLMContext::from_llm_info(
					LLMInfo::new(
						req.clone(),
						resp.to_llm_response(LogContentFields::default()),
					),
					model_catalog,
				));
				if let Some(dr) = Policy::apply_response_prompt_guard(
					&client,
					resp.as_mut(),
					&prompt_guard_headers,
					&rate_limit.prompt_guard,
					req_snapshot.as_deref(),
					&llm,
					Some(&guardrail_log),
				)
				.await
				.map_err(|e| {
					warn!("failed to apply response prompt guard: {e}");
					AIError::PromptWebhookError
				})? {
					return Ok(dr.map(|replacement| {
						managed_body.replace_content(replacement.into_boxed().into());
						managed_body
					}));
				}
			}

			let mut llm_resp = resp.to_llm_response(log_content);
			if matches!(self, AIProvider::Bedrock(_))
				&& let Some(tier) = parts
					.headers
					.get("x-amzn-bedrock-service-tier")
					.and_then(|value| value.to_str().ok())
			{
				llm_resp.service_tier = Some(strng::new(tier));
			}
			if matches!(self, AIProvider::Azure(_))
				&& let Some(model) = parts
					.headers
					.get("x-ms-served-model")
					.and_then(|value| value.to_str().ok())
			{
				llm_resp.served_model = Some(strng::new(model));
			}
			let body = resp.serialize().map_err(AIError::ResponseParsing)?;
			(llm_resp, Bytes::copy_from_slice(&body))
		};

		parts.headers.remove(header::CONTENT_LENGTH);
		let llm_info = LLMInfo::new(req, llm_resp);
		parts
			.extensions
			.insert(crate::cel::LLMContext::from_llm_info(
				llm_info.clone(),
				model_catalog,
			));
		managed_body.replace_bytes(body);
		let resp = Response::from_parts(parts, managed_body);

		if !rate_limit.local_rate_limit.is_empty() || rate_limit.remote_rate_limit.is_some() {
			let exec = cel::Executor::new_response(req_snapshot.as_deref(), &resp);
			// In the initial request, we subtracted the approximate request tokens.
			// Now we should have the real request tokens and the response tokens
			amend_tokens(rate_limit, &llm_info, exec);
		}
		log.store(Some(llm_info));
		Ok(resp)
	}

	async fn buffer_response(resp: Response) -> Result<BufferedResponse, AIError> {
		let buffer_limit = http::response_buffer_limit(&resp);
		let (mut parts, body) = resp.into_parts();
		let mut managed_body = dtrace::TracingBody::maybe_wrap("llm raw response", body, buffer_limit);
		let ce = parts.headers.typed_get::<ContentEncoding>();
		let (encoding, bytes) = http::compression::to_bytes_with_decompression(
			managed_body.take_content(),
			ce.as_ref(),
			buffer_limit,
		)
		.await
		.map_err(|e| map_response_compression_error(e, &parts.headers))?;

		// From here until the final proxy response boundary, the body is plaintext and may be
		// translated or replaced. Remove all headers that describe the upstream wire representation
		// and carry only the validated encoding choice in an internal extension.
		parts.headers.remove(header::CONTENT_ENCODING);
		parts.headers.remove(header::CONTENT_LENGTH);
		parts.headers.remove(header::TRANSFER_ENCODING);
		if let Some(encoding) = encoding {
			parts.extensions.insert(DeferredResponseEncoding(encoding));
		}

		Ok(BufferedResponse {
			parts,
			bytes,
			managed_body,
		})
	}

	fn finalize_response(
		mut parts: ::http::response::Parts,
		bytes: Bytes,
		mut managed_body: Body,
		req: LLMRequest,
		llm_resp: LLMResponse,
		model_catalog: Option<&catalog::ModelCatalog>,
		log: &AsyncLog<llm::LLMInfo>,
	) -> Response {
		let llm_info = LLMInfo::new(req, llm_resp);
		parts
			.extensions
			.insert(crate::cel::LLMContext::from_llm_info(
				llm_info.clone(),
				model_catalog,
			));
		log.store(Some(llm_info));
		managed_body.replace_bytes(bytes);
		Response::from_parts(parts, managed_body)
	}

	fn process_count_tokens_response(
		&self,
		req: LLMRequest,
		buffered: BufferedResponse,
		model_catalog: Option<&catalog::ModelCatalog>,
		log: &AsyncLog<llm::LLMInfo>,
	) -> Result<Response, AIError> {
		let BufferedResponse {
			mut parts,
			bytes,
			managed_body,
		} = buffered;
		parts.headers.remove(header::CONTENT_LENGTH);
		if !parts.status.is_success() {
			let body = self.process_error(
				&req,
				parts.status,
				&bytes,
				model_catalog.map(|c| c.as_handle()),
			)?;
			return Ok(Self::finalize_response(
				parts,
				body,
				managed_body,
				req,
				LLMResponse::default(),
				model_catalog,
				log,
			));
		}
		let (bytes, count) = match self {
			AIProvider::Anthropic(_) | AIProvider::Vertex(_) => {
				types::count_tokens::Response::translate_response(bytes)?
			},
			AIProvider::Bedrock(_) => {
				// Bedrock answers `{"inputTokens": N}`; clients expect the Anthropic shape.
				let (_, count) = types::count_tokens::Response::translate_response(bytes)?;
				let body = serde_json::to_vec(&types::count_tokens::Response {
					input_tokens: count,
				})
				.map_err(AIError::ResponseMarshal)?;
				(Bytes::from(body), count)
			},
			AIProvider::Azure(p)
				if matches!(p.resource_type, azure::AzureResourceType::Foundry)
					&& p.is_anthropic_model(&req.request_model) =>
			{
				// Foundry returns the Anthropic-native count_tokens shape for Claude models.
				types::count_tokens::Response::translate_response(bytes)?
			},
			AIProvider::Custom(p) if p.supports(custom::ProviderFormat::AnthropicTokenCount) => {
				types::count_tokens::Response::translate_response(bytes)?
			},
			_ => {
				return Err(AIError::UnsupportedConversion(strng::literal!(
					"count_tokens response not supported for this provider"
				)));
			},
		};

		Ok(Self::finalize_response(
			parts,
			bytes,
			managed_body,
			req,
			LLMResponse {
				count_tokens: Some(count),
				..Default::default()
			},
			model_catalog,
			log,
		))
	}

	fn process_gemini_count_tokens_response(
		&self,
		req: LLMRequest,
		buffered: BufferedResponse,
		model_catalog: Option<&catalog::ModelCatalog>,
		log: &AsyncLog<llm::LLMInfo>,
	) -> Result<Response, AIError> {
		let BufferedResponse {
			mut parts,
			bytes,
			managed_body,
		} = buffered;
		parts.headers.remove(header::CONTENT_LENGTH);
		if !parts.status.is_success() {
			let body = self.process_error(
				&req,
				parts.status,
				&bytes,
				model_catalog.map(|c| c.as_handle()),
			)?;
			return Ok(Self::finalize_response(
				parts,
				body,
				managed_body,
				req,
				LLMResponse::default(),
				model_catalog,
				log,
			));
		}
		let (bytes, count) = types::generate_content::CountTokensResponse::translate_response(bytes)?;
		Ok(Self::finalize_response(
			parts,
			bytes,
			managed_body,
			req,
			LLMResponse {
				count_tokens: Some(count),
				..Default::default()
			},
			model_catalog,
			log,
		))
	}

	#[allow(clippy::too_many_arguments)]
	fn process_non_chat_buffered_response(
		&self,
		req: LLMRequest,
		rate_limit: LLMResponsePolicies,
		req_snapshot: Option<&RequestSnapshot>,
		buffered: BufferedResponse,
		model_catalog: Option<&catalog::ModelCatalog>,
		log: &AsyncLog<llm::LLMInfo>,
		process: impl FnOnce(
			&LLMRequest,
			&::http::HeaderMap,
			Bytes,
		) -> Result<(LLMResponse, Bytes), AIError>,
	) -> Result<Response, AIError> {
		let BufferedResponse {
			mut parts,
			bytes,
			managed_body,
		} = buffered;
		parts.headers.remove(header::CONTENT_LENGTH);
		let (llm_resp, bytes) = if !parts.status.is_success() {
			let body = self.process_error(
				&req,
				parts.status,
				&bytes,
				model_catalog.map(|c| c.as_handle()),
			)?;
			(LLMResponse::default(), body)
		} else {
			process(&req, &parts.headers, bytes)?
		};
		let resp = Self::finalize_response(
			parts,
			bytes,
			managed_body,
			req,
			llm_resp,
			model_catalog,
			log,
		);
		if (!rate_limit.local_rate_limit.is_empty() || rate_limit.remote_rate_limit.is_some())
			&& let Some(llm_info) = log.load_clone()
		{
			let exec = cel::Executor::new_response(req_snapshot, &resp);
			amend_tokens(rate_limit, &llm_info, exec);
		}
		Ok(resp)
	}

	fn process_embeddings_response(
		&self,
		req: &LLMRequest,
		headers: &::http::HeaderMap,
		bytes: Bytes,
	) -> Result<(LLMResponse, Bytes), AIError> {
		match self {
			AIProvider::Bedrock(_) => {
				let translated = conversion::bedrock::from_embeddings::translate_response(
					&bytes,
					headers,
					&req.request_model,
				)?;
				let llm_resp = translated.to_llm_response(LogContentFields::default());
				let body = translated.serialize().map_err(AIError::ResponseParsing)?;
				Ok((llm_resp, Bytes::from(body)))
			},
			AIProvider::Copilot(_) => {
				let translated =
					conversion::copilot::from_embeddings::translate_response(&bytes, &req.request_model)?;
				let llm_resp = translated.to_llm_response(LogContentFields::default());
				let body = translated.serialize().map_err(AIError::ResponseParsing)?;
				Ok((llm_resp, Bytes::from(body)))
			},
			AIProvider::Vertex(p) if !p.is_anthropic_model(&req.request_model) => {
				let translated =
					conversion::vertex::from_embeddings::translate_response(&bytes, p, &req.request_model)?;
				let llm_resp = translated.to_llm_response(LogContentFields::default());
				let body = translated.serialize().map_err(AIError::ResponseParsing)?;
				Ok((llm_resp, Bytes::from(body)))
			},
			_ => {
				let resp: types::embeddings::Response =
					serde_json::from_slice(&bytes).map_err(logged_response_parsing(&bytes))?;
				Ok((resp.to_llm_response(LogContentFields::default()), bytes))
			},
		}
	}

	fn process_rerank_response(&self, bytes: Bytes) -> Result<(LLMResponse, Bytes), AIError> {
		match self {
			AIProvider::Bedrock(_) => {
				let translated = conversion::bedrock::from_rerank::translate_response(&bytes)?;
				let llm_resp = translated.to_llm_response(LogContentFields::default());
				let body = translated.serialize().map_err(AIError::ResponseParsing)?;
				Ok((llm_resp, Bytes::from(body)))
			},
			AIProvider::Vertex(_) => {
				let translated = conversion::vertex::from_rerank::translate_response(&bytes)?;
				let llm_resp = translated.to_llm_response(LogContentFields::default());
				let body = translated.serialize().map_err(AIError::ResponseParsing)?;
				Ok((llm_resp, Bytes::from(body)))
			},
			_ => {
				let resp =
					types::rerank::parse_response_lenient(&bytes).map_err(logged_response_parsing(&bytes))?;
				Ok((resp.to_llm_response(LogContentFields::default()), bytes))
			},
		}
	}

	fn process_decisions_response(
		&self,
		req: &LLMRequest,
		bytes: Bytes,
	) -> Result<(LLMResponse, Bytes), AIError> {
		let bytes = match &req.provider_state {
			Some(ProviderState::GeminiDecisions(state)) => Bytes::from(
				conversion::gemini::from_decisions::translate_response(&bytes, state)?,
			),
			Some(ProviderState::SystemOneDecisions(state)) => Bytes::from(
				conversion::systemone::from_decisions::translate_response(&bytes, state)?,
			),
			_ => bytes,
		};
		let resp: types::decisions::Response =
			serde_json::from_slice(&bytes).map_err(logged_response_parsing(&bytes))?;
		Ok((resp.to_llm_response(LogContentFields::default()), bytes))
	}

	fn process_systemone_response(
		&self,
		req: &LLMRequest,
		bytes: Bytes,
	) -> Result<(LLMResponse, Bytes), AIError> {
		let bytes = match &req.provider_state {
			Some(ProviderState::GeminiSystemOne(state)) => Bytes::from(
				conversion::gemini::from_systemone::translate_response(&bytes, state)?,
			),
			Some(ProviderState::DecisionsSystemOne(state)) => Bytes::from(
				conversion::systemone::from_systemone::translate_response(&bytes, state)?,
			),
			_ => bytes,
		};
		let resp: types::systemone::Response =
			serde_json::from_slice(&bytes).map_err(logged_response_parsing(&bytes))?;
		Ok((resp.to_llm_response(LogContentFields::default()), bytes))
	}

	fn parse_response<T>(bytes: &Bytes) -> Result<Box<dyn ResponseType>, AIError>
	where
		T: ResponseType + DeserializeOwned + 'static,
	{
		Ok(Box::new(
			serde_json::from_slice::<T>(bytes).map_err(logged_response_parsing(bytes))?,
		))
	}

	fn translate_chat_or_detect_response(
		&self,
		req: &LLMRequest,
		bytes: &Bytes,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<Box<dyn ResponseType>, AIError> {
		if matches!(req.input_format, InputFormat::Detect(_)) {
			return Ok(Box::new(
				serde_json::from_slice::<types::detect::Response>(bytes)
					.unwrap_or_else(|_| types::detect::Response::new_raw(bytes.clone())),
			));
		}

		let translation =
			self.chat_translation(req.input_format, &req.request_model, req.streaming, catalog)?;
		translation.render_response(
			bytes,
			&ChatResponseContext {
				model: &req.request_model,
				tool_name_map: bedrock_tool_name_map(req),
				namespaces: namespace_tool_map(req).map(Arc::as_ref),
				answered_calls: answered_calls(req),
			},
		)
	}

	#[allow(clippy::too_many_arguments)]
	pub fn process_streaming(
		&self,
		client: PolicyClient,
		req: LLMRequest,
		response_policies: LLMResponsePolicies,
		req_snapshot: Option<Arc<RequestSnapshot>>,
		logging: LLMLogging,
		model_catalog: Option<Arc<catalog::ModelCatalog>>,
		resp: Response,
	) -> Result<Response, AIError> {
		let LLMLogging {
			response: log,
			guardrails: guardrail_log,
			content: log_content,
		} = logging;
		let model = req.request_model.clone();
		let input_format = req.input_format;
		let gemini_json_stream = req.gemini_json_stream;
		let streaming = req.streaming;
		let bedrock_tool_name_map = bedrock_tool_name_map(&req).cloned();
		let namespaces = namespace_tool_map(&req).cloned();
		let chat_translation = if input_format.is_chat() {
			Some(self.chat_translation(
				input_format,
				&model,
				streaming,
				model_catalog.as_deref().map(|c| c.as_handle()),
			)?)
		} else {
			None
		};
		// Store an empty response, as we stream in info we will parse into it
		let mut llmresp = llm::LLMInfo {
			request: req,
			response: LLMResponse::default(),
		};
		if matches!(self, AIProvider::Bedrock(_))
			&& let Some(tier) = resp
				.headers()
				.get("x-amzn-bedrock-service-tier")
				.and_then(|value| value.to_str().ok())
		{
			llmresp.response.service_tier = Some(strng::new(tier));
		}
		if matches!(self, AIProvider::Azure(_))
			&& let Some(model) = resp
				.headers()
				.get("x-ms-served-model")
				.and_then(|value| value.to_str().ok())
		{
			llmresp.response.served_model = Some(strng::new(model));
		}
		let buffer = http::response_buffer_limit(&resp);

		// Decompress before the SSE parser, which expects plaintext chunks.
		let (mut parts, body) = resp.into_parts();
		// Request-side context for response CEL; response fields are not known yet.
		parts
			.extensions
			.insert(crate::cel::LLMContext::from_llm_info(llmresp.clone(), None));
		log.store(Some(llmresp));
		let body = dtrace::TracingBody::maybe_wrap("llm raw response", body, buffer);
		let ce = parts.headers.typed_get::<ContentEncoding>();
		let (body, decompressed_encoding) = http::compression::decompress_body(body, ce.as_ref())
			.map_err(|e| map_response_compression_error(e, &parts.headers))?;

		// Strip encoding headers after successful decompression
		if decompressed_encoding.is_some() {
			parts.headers.remove(header::CONTENT_ENCODING);
			parts.headers.remove(header::CONTENT_LENGTH);
			parts.headers.remove(header::TRANSFER_ENCODING);
		}

		// Build headers for guardrail evaluation (same as buffered path).
		let prompt_guard_headers = response_prompt_guard_headers(
			&parts.headers,
			response_policies.request_traceparent.as_ref(),
		);

		let resp = Response::from_parts(parts, body);
		let resp = if matches!(input_format, InputFormat::Detect(_)) {
			resp
		} else {
			normalize_sse_response_headers(resp)
		};

		// Build evaluators before format translation so guardrails run against translated
		// SSE output, not raw upstream bytes. Applying them before translation silently
		// breaks Bedrock (AWS Event Stream is binary, not SSE) and any provider whose
		// wire format differs from SSE. Detect paths are raw pass-throughs; skip them.
		let evaluators = if response_policies.streaming_prompt_guard_enabled
			&& !response_policies.prompt_guard.is_empty()
			&& !matches!(input_format, InputFormat::Detect(_))
		{
			use policy::PromptGuard;
			let temp_guard = PromptGuard {
				streaming: policy::PromptGuardStreamingMode::Enabled,
				request: vec![],
				response: response_policies.prompt_guard.clone(),
			};
			temp_guard.begin_streaming_response_guard(
				&client,
				&prompt_guard_headers,
				req_snapshot.clone(),
				resp.extensions().get::<LLMContext>().cloned().map(Arc::new),
				guardrail_log,
			)
		} else {
			vec![]
		};

		let logger = AmendOnDrop::new(log, response_policies, req_snapshot, model_catalog).into_llm();
		let stream_format = match self {
			AIProvider::Bedrock(_) => "awsEventStream",
			_ => "sseJson",
		};
		crate::proxy::dtrace::trace(|trace| {
			trace.llm_streaming_translation(
				self.provider().to_string(),
				format!("{input_format:?}"),
				chat_translation
					.map(|translation| format!("{:?}", translation.provider_format().route_type())),
				stream_format.to_string(),
			)
		});
		let translated = if input_format.is_chat() {
			let translation = chat_translation.expect("chat translation was selected for chat input");
			translation.stream(
				resp,
				ChatStreamContext {
					buffer_limit: buffer,
					logger,
					model: model.to_string(),
					log_content,
					tool_name_map: bedrock_tool_name_map,
					namespaces,
				},
			)
		} else {
			match (self, input_format) {
				(AIProvider::Bedrock(_), InputFormat::Detect(_)) => {
					types::detect::passthrough_aws_stream(logger, resp)
				},
				(_, InputFormat::Detect(_)) => types::detect::passthrough_stream(logger, resp),
				(_, InputFormat::Realtime) => {
					return Err(AIError::UnsupportedConversion(strng::literal!(
						"realtime does not use streaming codepath"
					)));
				},
				(_, _) => {
					return Err(AIError::UnsupportedConversion(strng::format!(
						"{input_format:?} does not use streaming response translation"
					)));
				},
			}
		};

		let mut resp = if evaluators.is_empty() {
			translated
		} else {
			// `logger` is owned by the translated body; pass None to avoid double-logging.
			translated.map(|b| b.transform_stream(|b| GuardedSseBody::new(b, evaluators, buffer, None)))
		};
		if gemini_json_stream {
			resp.headers_mut().insert(
				header::CONTENT_TYPE,
				HeaderValue::from_static("application/json; charset=UTF-8"),
			);
			resp = resp.map(|b| agent_llm::parse::sse::to_json_array(b, buffer));
		}
		Ok(resp)
	}

	/// When the URI carries the model (Vertex `:rawPredict`, native Gemini routes), the path (or a
	/// backend pin) outranks anything a client puts in the body: the model router authorizes and
	/// rewrites the path model, so a body `model` would otherwise defeat `allowedModels`, per-model
	/// authorization and virtual-model rewrites. The resolved model is still injected into the
	/// body JSON before the operator's body mutations run, so a `transformations`/`overrides` entry
	/// for `model` applies here exactly as it does on `/v1/chat/completions`; the Gemini request
	/// types keep it off the wire.
	async fn read_body_and_default_model<T: RequestType + DeserializeOwned>(
		&self,
		policies: Option<&Policy>,
		hreq: Request,
		log: &mut Option<&mut RequestLog>,
	) -> Result<(Parts, Body, T), AIError> {
		let buffer = http::buffer_limit(&hreq);
		let (mut parts, mut managed_body) = hreq.into_parts();
		let cached = managed_body.remove_extension::<json::ParsedJson>();
		// Decode Content-Encoding (gzip/deflate/br/zstd) before parsing the body as
		// JSON. Clients such as the Claude Code harness gzip-compress request bodies
		// above a size threshold; without decoding, the reader would hand the
		// compressed bytes straight to serde_json and fail with a misleading
		// "LLM request body must be valid JSON" 400, even for tiny payloads. This
		// mirrors the response path, which already decompresses via the same helper.
		let ce = parts.headers.typed_get::<ContentEncoding>();
		let (encoding, bytes) = match http::compression::to_bytes_with_decompression(
			managed_body.take_content(),
			ce.as_ref(),
			buffer,
		)
		.await
		{
			Ok(v) => v,
			Err(http::compression::Error::LimitExceeded) => return Err(AIError::RequestTooLarge),
			Err(e) => return Err(map_request_compression_error(e, &parts.headers)),
		};
		// Strip encoding headers now that the body is plaintext so downstream
		// translation/marshalling and upstream forwarding see a consistent body.
		if encoding.is_some() {
			parts.headers.remove(header::CONTENT_ENCODING);
			parts.headers.remove(header::TRANSFER_ENCODING);
		}

		if self.override_model().is_none()
			&& types::detect::extract_model_from_path(parts.uri.path()).is_none()
			&& !policies.is_some_and(Policy::has_request_body_mutations)
		{
			let mut req: T = match cached {
				Some(json::ParsedJson(value)) => serde_json::from_value(value),
				None => serde_json::from_slice(&bytes),
			}
			.map_err(|err| AIError::RequestParsing(T::input_format(), err))?;
			let Some(model) = req.model() else {
				return Err(AIError::MissingField("model not specified".into()));
			};
			model_router::OriginalModel::record(&mut parts.extensions, model.clone());
			return Ok((parts, managed_body, req));
		}

		let mut request = match cached {
			Some(json::ParsedJson(value)) => value,
			None => serde_json::from_slice(&bytes)
				.map_err(|err| AIError::RequestParsing(T::input_format(), err))?,
		};
		self.set_provider_request_model(&mut parts, &mut request)?;
		let mut request = if let Some(p) = policies {
			p.apply_request_body_mutations(request, log)?
		} else {
			request
		};
		self.finalize_request_model(&mut request)?;
		let req: T = serde_json::from_value(request)
			.map_err(|err| AIError::RequestParsing(T::input_format(), err))?;

		Ok((parts, managed_body, req))
	}

	fn set_provider_request_model(
		&self,
		parts: &mut Parts,
		req: &mut serde_json::Value,
	) -> Result<(), AIError> {
		let Some(obj) = req.as_object_mut() else {
			return Err(AIError::MissingField("request must be an object".into()));
		};
		let path_model = types::detect::extract_model_from_path(parts.uri.path());
		let body_model = obj.get("model").and_then(serde_json::Value::as_str);
		if let Some(client_model) = path_model.as_deref().or(body_model) {
			model_router::OriginalModel::record(&mut parts.extensions, client_model.to_string());
		}
		if let Some(provider_model) = &self.override_model() {
			obj.insert(
				"model".to_string(),
				serde_json::Value::String(provider_model.to_string()),
			);
		} else if let Some(path_model) = path_model {
			obj.insert(
				"model".to_string(),
				serde_json::Value::String(path_model.to_string()),
			);
		}
		Ok(())
	}

	fn finalize_request_model(&self, req: &mut serde_json::Value) -> Result<(), AIError> {
		let Some(obj) = req.as_object_mut() else {
			return Err(AIError::MissingField("request must be an object".into()));
		};
		if obj
			.get("model")
			.and_then(serde_json::Value::as_str)
			.is_none()
		{
			return Err(AIError::MissingField("model not specified".into()));
		}
		Ok(())
	}

	fn process_error(
		&self,
		req: &LLMRequest,
		status: ::http::StatusCode,
		bytes: &Bytes,
		catalog: agent_llm::model_catalog::Catalog<'_>,
	) -> Result<Bytes, AIError> {
		if req.input_format.is_chat() {
			let translation =
				self.chat_translation(req.input_format, &req.request_model, req.streaming, catalog)?;
			return translation.error(
				bytes,
				status,
				self.chat_error_format(translation, &req.request_model),
			);
		}
		match (self, req.input_format) {
			(AIProvider::Custom(_), InputFormat::Embeddings) => Ok(bytes.clone()),
			(
				AIProvider::OpenAI(_)
				| AIProvider::Copilot(_)
				| AIProvider::Azure(_)
				| AIProvider::Databricks(_),
				InputFormat::Embeddings,
			) => {
				// Passthrough; nothing needed
				Ok(bytes.clone())
			},
			(AIProvider::Gemini(_), InputFormat::Embeddings) => {
				// Passthrough; Gemini embeddings endpoint already returns OpenAI-compatible errors.
				Ok(bytes.clone())
			},
			(AIProvider::Vertex(_), InputFormat::Embeddings) => {
				// Passthrough; Vertex embeddings endpoint already returns OpenAI-compatible errors.
				Ok(bytes.clone())
			},
			(AIProvider::Gemini(_), InputFormat::Decisions) => {
				conversion::gemini::translate_error_to_decisions(bytes, status)
			},
			(AIProvider::Gemini(_), InputFormat::SystemOne) => {
				conversion::gemini::translate_error_to_systemone(bytes)
			},
			(_, InputFormat::Detect(_) | InputFormat::Decisions | InputFormat::SystemOne) => {
				// Passthrough; nothing needed
				Ok(bytes.clone())
			},
			(_, InputFormat::GeminiCountTokens) => {
				// Passthrough; only Google upstreams serve this route, so the error is already
				// the Google shape the client expects.
				Ok(bytes.clone())
			},
			(_, InputFormat::CountTokens) => Ok(bytes.clone()),
			(AIProvider::Bedrock(_), InputFormat::Embeddings) => {
				conversion::bedrock::from_embeddings::translate_error(bytes)
			},
			(AIProvider::Custom(_), InputFormat::Rerank) => Ok(bytes.clone()),
			(
				AIProvider::OpenAI(_) | AIProvider::Copilot(_) | AIProvider::Azure(_),
				InputFormat::Rerank,
			) => Ok(bytes.clone()),
			(AIProvider::Bedrock(_), InputFormat::Rerank) => {
				conversion::bedrock::from_rerank::translate_error(bytes)
			},
			(AIProvider::Vertex(_), InputFormat::Rerank) => {
				conversion::vertex::from_rerank::translate_error(bytes)
			},
			(_, InputFormat::Realtime) => Err(AIError::UnsupportedConversion(strng::literal!(
				"realtime does not use this codepath"
			))),
			(_, _) => Err(AIError::UnsupportedConversion(strng::literal!(
				"this provider and format is not supported"
			))),
		}
	}
}

fn query_requests_sse(uri: &::http::Uri) -> bool {
	uri.query().is_some_and(|q| {
		url::form_urlencoded::parse(q.as_bytes()).any(|(k, v)| k == "alt" && v == "sse")
	})
}

fn strip_translated_query(provider: &AIProvider, req: &mut Request) -> anyhow::Result<()> {
	let keep_query_key = matches!(provider, AIProvider::Gemini(_))
		&& !req.headers().contains_key(::http::header::AUTHORIZATION)
		&& !req.headers().contains_key("x-goog-api-key");
	http::modify_req_uri(req, |uri| {
		let Some(path_and_query) = uri.path_and_query.as_ref() else {
			return Ok(());
		};
		let path = path_and_query.path().to_string();
		let mut query = url::form_urlencoded::Serializer::new(String::new());
		if keep_query_key && let Some(source) = path_and_query.query() {
			for (key, value) in url::form_urlencoded::parse(source.as_bytes()) {
				if matches!(key.as_ref(), "key" | "$key") {
					query.append_pair(&key, &value);
				}
			}
		}
		let query = query.finish();
		uri.path_and_query = Some(if query.is_empty() {
			PathAndQuery::try_from(path)?
		} else {
			PathAndQuery::from_maybe_shared(format!("{path}?{query}"))?
		});
		Ok(())
	})
}

fn request_was_translated(
	provider: &AIProvider,
	route_type: RouteType,
	request: &LLMRequest,
	bedrock_endpoint: Option<bedrock::BedrockEndpoint>,
) -> bool {
	match request.provider_state {
		Some(
			ProviderState::SystemOneDecisions(_)
			| ProviderState::DecisionsSystemOne(_)
			| ProviderState::GeminiSystemOne(_)
			| ProviderState::GeminiDecisions(_),
		) => return true,
		Some(ProviderState::GeminiGenerateContent { .. }) => {
			return request.input_format != InputFormat::GenerateContent;
		},
		Some(ProviderState::GeminiInteractions { .. }) => return true,
		_ => {},
	}
	if let (AIProvider::Bedrock(provider), Some(endpoint)) = (provider, bedrock_endpoint)
		&& !bedrock_native_chat(provider, endpoint, Some(request))
	{
		return true;
	}
	let same_format = match request.input_format {
		InputFormat::Completions => RouteType::Completions,
		InputFormat::Messages => RouteType::Messages,
		InputFormat::Responses => RouteType::Responses,
		InputFormat::GenerateContent => RouteType::GenerateContent,
		_ => return false,
	};
	route_type != same_format
}

/// Remove `alt` and its system-parameter spelling `$alt` from the request query, keeping any
/// other parameters (e.g. `key`). `$alt` takes precedence over `alt` upstream, and
/// `$alt=json;enum-encoding=int` selects a JSON body with numeric enums.
fn strip_alt_query(req: &mut Request) {
	// Removing a parameter from an already-valid URI cannot fail.
	let _ = http::modify_query_parameters(
		req.uri_mut(),
		std::iter::empty::<(&str, &str)>(),
		["alt", "$alt"],
	);
}

/// Whether a Bedrock chat request uses the native APIs on `endpoint`, rather than Converse. Runtime
/// falls back to Converse for translations the native APIs lack.
fn bedrock_native_chat(
	provider: &bedrock::Provider,
	endpoint: bedrock::BedrockEndpoint,
	llm_request: Option<&LLMRequest>,
) -> bool {
	provider.native_chat(endpoint)
		&& !llm_request.is_some_and(|l| matches!(l.provider_state, Some(ProviderState::Bedrock { .. })))
}

fn bedrock_tool_name_map(req: &LLMRequest) -> Option<&conversion::bedrock::BedrockToolNameMap> {
	match &req.provider_state {
		Some(ProviderState::Bedrock { tool_names, .. }) => Some(tool_names.as_ref()),
		_ => None,
	}
}

fn namespace_tool_map(
	req: &LLMRequest,
) -> Option<&Arc<conversion::namespace_tools::NamespaceToolMap>> {
	match &req.provider_state {
		Some(
			ProviderState::Bedrock { namespaces, .. }
			| ProviderState::OpenAICompletions { namespaces }
			| ProviderState::AnthropicMessages { namespaces }
			| ProviderState::GeminiGenerateContent { namespaces }
			| ProviderState::GeminiInteractions { namespaces, .. },
		) => Some(namespaces),
		_ => None,
	}
}

fn answered_calls(req: &LLMRequest) -> Option<&std::collections::HashSet<String>> {
	match &req.provider_state {
		Some(ProviderState::GeminiInteractions { answered_calls, .. }) => Some(answered_calls),
		_ => None,
	}
}

fn local_token_count(req: &types::count_tokens::Request) -> u64 {
	num_tokens(
		req.model.as_deref().unwrap_or_default(),
		&req.get_messages_v2(),
		req
			.rest
			.get("tools")
			.and_then(serde_json::Value::as_array)
			.into_iter()
			.flatten(),
	)
}

fn unsupported_encoding(headers: &::http::HeaderMap) -> AIError {
	AIError::UnsupportedEncoding(strng::new(
		headers
			.get(header::CONTENT_ENCODING)
			.and_then(|v| v.to_str().ok())
			.unwrap_or("unknown"),
	))
}

fn map_request_compression_error(
	e: http::compression::Error,
	headers: &::http::HeaderMap,
) -> AIError {
	match e {
		http::compression::Error::UnsupportedEncoding => unsupported_encoding(headers),
		http::compression::Error::LimitExceeded => AIError::ResponseTooLarge,
		http::compression::Error::Io(e) => AIError::Encoding(axum_core::Error::new(e)),
		http::compression::Error::Body(e) => AIError::Encoding(e),
	}
}

fn map_response_compression_error(
	e: http::compression::Error,
	headers: &::http::HeaderMap,
) -> AIError {
	match e {
		http::compression::Error::UnsupportedEncoding => unsupported_encoding(headers),
		http::compression::Error::LimitExceeded => AIError::ResponseTooLarge,
		http::compression::Error::Io(e) => AIError::ResponseDecoding(axum_core::Error::new(e)),
		http::compression::Error::Body(e) => AIError::ResponseDecoding(e),
	}
}

fn response_prompt_guard_headers(
	response_headers: &HeaderMap,
	request_traceparent: Option<&HeaderValue>,
) -> HeaderMap {
	let mut headers = response_headers.clone();
	if let Some(traceparent) = request_traceparent {
		headers.insert(http::x_headers::TRACEPARENT, traceparent.clone());
	}
	headers
}

fn amend_tokens(rate_limit: store::LLMResponsePolicies, llm_resp: &LLMInfo, exec: Executor) {
	let to_i64 = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
	let input_mismatch = match (
		llm_resp.request.input_tokens,
		llm_resp.normalized_input_tokens(),
	) {
		// Already counted 'req'
		(Some(req), Some(resp)) => to_i64(resp).saturating_sub(to_i64(req)),
		// No request or response count... this is probably an issue.
		(_, None) => 0,
		// No request counted, so count the full response
		(_, Some(resp)) => to_i64(resp),
	};
	let response = llm_resp.response.output_tokens.unwrap_or_default();
	let tokens_to_remove = input_mismatch.saturating_add(to_i64(response));

	for lrl in &rate_limit.local_rate_limit {
		lrl.amend_tokens(tokens_to_remove)
	}
	if let Some(rrl) = rate_limit.remote_rate_limit {
		rrl.amend_tokens(tokens_to_remove, &exec)
	}
}

pub struct AmendOnDrop {
	log: AsyncLog<llm::LLMInfo>,
	pol: Option<LLMResponsePolicies>,
	req: Option<Arc<RequestSnapshot>>,
	catalog: Option<Arc<catalog::ModelCatalog>>,
}

impl AmendOnDrop {
	pub fn new(
		log: AsyncLog<llm::LLMInfo>,
		pol: LLMResponsePolicies,
		req: Option<Arc<RequestSnapshot>>,
		catalog: Option<Arc<catalog::ModelCatalog>>,
	) -> Self {
		Self {
			log,
			pol: Some(pol),
			req,
			catalog,
		}
	}
	pub fn non_atomic_mutate(&self, f: impl FnOnce(&mut llm::LLMInfo)) {
		self.log.non_atomic_mutate(f);
	}
	pub fn report_usage(&mut self) {
		if let Some(pol) = self.pol.take()
			&& (!pol.local_rate_limit.is_empty() || pol.remote_rate_limit.is_some())
		{
			self.log.non_atomic_mutate(|r| {
				let ctx = LLMContext::from_llm_info(r.clone(), self.catalog.as_deref());
				let exec = cel::Executor::new_llm_rate_limit_streaming(self.req.as_deref(), &ctx);
				amend_tokens(pol, r, exec)
			});
		}
	}

	pub fn into_llm(self) -> agent_llm::StreamingUsageGuard {
		agent_llm::StreamingUsageGuard::new(Box::new(self))
	}
}

impl agent_llm::StreamingUsageReporter for AmendOnDrop {
	fn update(&self, f: &mut dyn FnMut(&mut llm::LLMInfo)) {
		self.log.non_atomic_mutate(|info| f(info));
	}

	fn report_usage(&mut self) {
		AmendOnDrop::report_usage(self);
	}
}

impl Drop for AmendOnDrop {
	fn drop(&mut self) {
		self.report_usage();
	}
}

#[cfg(test)]
mod anthropic_tests;
#[cfg(test)]
mod gemini_tests;

#[cfg(test)]
mod tests;
