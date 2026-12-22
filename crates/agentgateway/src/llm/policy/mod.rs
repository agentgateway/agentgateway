use ::http::HeaderMap;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::BodyExt as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cel::GuardDetail;
use crate::http::filters::{BackendRequestTimeout, HeaderModifier};
use crate::http::jwt::Claims;
use crate::http::{HeaderOrPseudo, Response, StatusCode};
use crate::llm::policy::webhook::{MaskActionBody, RequestAction, ResponseAction};
use crate::llm::{AIError, ContentScope, RequestType, ResponseType};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::log::{GuardrailLog, RequestLog};
use crate::telemetry::metrics::{GuardrailAction, GuardrailPhase};
use crate::types::agent::{HeaderMatch, RetryableBackend};
use crate::*;

fn prepare_guardrail_request<B>(
	client: &PolicyClient,
	mut req: ::http::Request<B>,
) -> ::http::Request<B> {
	client.copy_parent_buffer_limit(&mut req);
	req
		.extensions_mut()
		.insert(BackendRequestTimeout(Duration::from_secs(10)));
	req
}

fn guardrail_phase(phase: GuardrailPhase) -> Strng {
	match phase {
		GuardrailPhase::Request => strng::literal!("request"),
		GuardrailPhase::Response => strng::literal!("response"),
	}
}

fn record_guardrail(
	log: Option<&GuardrailLog>,
	phase: GuardrailPhase,
	guard: &'static str,
	action: GuardrailAction,
	detail: Option<GuardDetail>,
) {
	let Some(log) = log else { return };
	log.mutate_or_default(|entries| {
		entries.push(cel::GuardrailInfo {
			phase: guardrail_phase(phase),
			guard: strng::new(guard),
			action,
			detail: detail.unwrap_or_default(),
		});
	});
}

/// Merge `new` into a log shared across many evaluations, such as a realtime connection.
/// Keeps one entry per phase and guard with the most severe action seen, so a client that keeps
/// tripping a guard cannot grow the log, and a reject stays visible in the access log.
fn merge_most_severe_guardrails(log: &GuardrailLog, new: GuardrailLog) {
	let Some(new) = new.take() else { return };
	log.mutate_or_default(|entries| {
		for e in new {
			match entries
				.iter_mut()
				.find(|x| x.phase == e.phase && x.guard == e.guard)
			{
				Some(x) if e.action > x.action => *x = e,
				Some(_) => {},
				None => entries.push(e),
			}
		}
	});
}

fn reject_or_audit<M>(audit: bool, rejection: &RequestRejection) -> GuardrailOutcome<M> {
	if audit {
		GuardrailOutcome::Audit
	} else {
		GuardrailOutcome::Rejected(rejection.as_response())
	}
}

pub mod webhook;

mod azure_content_safety;
mod bedrock_guardrails;
mod google_model_armor;
mod moderation;
mod pii;
pub mod streaming_guardrails;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

/// Routes stored in a deterministic order: **longest key to shortest key**, with `"*"` always last.
///
/// This lets us iterate and match more-specific suffixes first.
#[derive(Debug, Clone, Default)]
pub struct SortedRoutes {
	inner: IndexMap<Strng, crate::llm::RouteType>,
}

impl SortedRoutes {
	pub fn is_empty(&self) -> bool {
		self.inner.is_empty()
	}

	pub fn insert(&mut self, k: Strng, v: crate::llm::RouteType) -> Option<crate::llm::RouteType> {
		let prev = self.inner.insert(k, v);
		self.sort();
		prev
	}

	fn sort(&mut self) {
		// Sort by:
		// - wildcard last
		// - longer keys first
		// - stable tie-breaker (lexicographic) for deterministic output
		let mut entries: Vec<(Strng, crate::llm::RouteType)> =
			std::mem::take(&mut self.inner).into_iter().collect();
		entries.sort_by(|(a, _), (b, _)| {
			let a = a.as_str();
			let b = b.as_str();
			(a == "*", std::cmp::Reverse(a.len()), a).cmp(&(b == "*", std::cmp::Reverse(b.len()), b))
		});
		self.inner = entries.into_iter().collect();
	}
}

impl std::ops::Deref for SortedRoutes {
	type Target = IndexMap<Strng, crate::llm::RouteType>;

	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl<'a> IntoIterator for &'a SortedRoutes {
	type Item = (&'a Strng, &'a crate::llm::RouteType);
	type IntoIter = indexmap::map::Iter<'a, Strng, crate::llm::RouteType>;

	fn into_iter(self) -> Self::IntoIter {
		self.inner.iter()
	}
}

impl FromIterator<(Strng, crate::llm::RouteType)> for SortedRoutes {
	fn from_iter<T: IntoIterator<Item = (Strng, crate::llm::RouteType)>>(iter: T) -> Self {
		let mut routes = Self {
			inner: iter.into_iter().collect(),
		};
		routes.sort();
		routes
	}
}

impl Serialize for SortedRoutes {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		self.inner.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for SortedRoutes {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let mut routes = Self {
			inner: IndexMap::<Strng, crate::llm::RouteType>::deserialize(deserializer)?,
		};
		routes.sort();
		Ok(routes)
	}
}

#[apply(schema!)]
#[derive(Default)]
pub struct Policy {
	/// Prompt and response guardrails to apply to LLM traffic.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub prompt_guard: Option<PromptGuard>,
	/// Default request body values added only when the client did not provide them.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub defaults: Option<HashMap<String, serde_json::Value>>,
	/// Request body values that replace client-provided values.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub overrides: Option<HashMap<String, serde_json::Value>>,
	/// Request body values computed from CEL expressions.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub transformations: Option<HashMap<String, Arc<cel::Expression>>>,
	/// Request body values computed from CEL expressions.
	/// These are applied after conversion to the provider's request format.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub final_transformations: Option<HashMap<String, Arc<cel::Expression>>>,
	/// Messages to add before or after the client prompt.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub prompts: Option<PromptEnrichment>,
	/// Model name aliases that rewrite requested model names.
	#[serde(
		rename = "modelAliases",
		default,
		skip_serializing_if = "HashMap::is_empty"
	)]
	pub model_aliases: HashMap<Strng, Strng>,
	/// Compiled wildcard patterns, sorted by specificity (longer patterns first).
	/// Not serialized - computed from model_aliases during policy creation.
	/// Wrapped in Arc to avoid cloning compiled regex during policy merging.
	#[serde(skip)]
	pub wildcard_patterns: Arc<Vec<(ModelAliasPattern, Strng)>>,
	/// Prompt caching settings for providers that support cache markers.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub prompt_caching: Option<PromptCachingConfig>,
	/// Route type overrides selected by request path suffix.
	#[serde(default, skip_serializing_if = "SortedRoutes::is_empty")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, crate::llm::RouteType>")
	)]
	pub routes: SortedRoutes,
}

fn webhook_header_expressions(g: &PromptGuard) -> impl Iterator<Item = &cel::Expression> {
	let request = g.request.iter().filter_map(|g| match &g.kind {
		RequestGuardKind::Webhook(wh) => Some(&wh.headers),
		_ => None,
	});
	let response = g.response.iter().filter_map(|g| match &g.kind {
		ResponseGuardKind::Webhook(wh) => Some(&wh.headers),
		_ => None,
	});
	request
		.chain(response)
		.flatten()
		.map(|(_, expr)| expr.as_ref())
}

impl crate::store::HasExpressions for Policy {
	fn expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self
			.transformations
			.iter()
			.flatten()
			.map(|(_, expr)| expr.as_ref())
			.chain(
				self
					.final_transformations
					.iter()
					.flatten()
					.map(|(_, expr)| expr.as_ref()),
			)
			.chain(
				self
					.prompt_guard
					.iter()
					.flat_map(webhook_header_expressions),
			)
	}
}

/// Wildcard pattern converted to regex for model name matching.
/// Stores the compiled regex and original pattern length for specificity sorting.
#[apply(schema!)]
pub struct ModelAliasPattern {
	#[serde(with = "serde_regex")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	regex: regex::Regex,
	pattern_len: usize,
}

impl ModelAliasPattern {
	pub fn from_wildcard(pattern: &str) -> Result<Self, String> {
		if !pattern.contains('*') {
			return Err(format!("Pattern '{}' contains no wildcards", pattern));
		}

		// Convert wildcard to regex: escape all chars, then replace \* with (.*)
		let escaped = regex::escape(pattern);
		let regex_pattern = escaped.replace(r"\*", "(.*)");

		let regex = regex::Regex::new(&format!("^{}$", regex_pattern))
			.map_err(|e| format!("Invalid wildcard pattern '{}': {}", pattern, e))?;

		Ok(ModelAliasPattern {
			regex,
			pattern_len: pattern.len(),
		})
	}

	pub fn matches(&self, model: &str) -> bool {
		self.regex.is_match(model)
	}

	pub fn specificity(&self) -> usize {
		self.pattern_len
	}
}

pub use agent_llm::PromptCachingConfig;

#[apply(schema!)]
pub struct PromptEnrichment {
	/// Messages appended to the end of each chat request.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub append: Vec<crate::llm::SimpleChatCompletionMessage>,
	/// Messages prepended to the beginning of each chat request.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub prepend: Vec<crate::llm::SimpleChatCompletionMessage>,
}

#[apply(schema!)]
pub struct PromptGuard {
	/// Apply prompt guards to streaming responses and realtime websocket messages.
	#[serde(default, skip_serializing_if = "PromptGuardStreamingMode::is_disabled")]
	pub streaming: PromptGuardStreamingMode,
	/// Guards applied to client requests before they reach the LLM.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub request: Vec<RequestGuard>,
	/// Guards applied to LLM responses before they reach the client.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub response: Vec<ResponseGuard>,
}

impl PromptGuard {
	pub(crate) fn validate(&self) -> Result<(), String> {
		for guard in &self.request {
			guard.validate_scope()?;
			guard.kind.validate()?;
		}
		for guard in &self.response {
			guard.validate_scope()?;
			guard.kind.validate()?;
			if self.streaming.is_enabled()
				&& guard
					.scope
					.iter()
					.any(|scope| *scope != ContentScope::Messages)
			{
				return Err("streaming response guards only support the messages scope".into());
			}
		}
		Ok(())
	}
}

#[apply(schema!)]
#[derive(Default, Copy, PartialEq, Eq)]
pub enum PromptGuardStreamingMode {
	/// Do not apply prompt guards to streaming responses or realtime websocket messages.
	#[default]
	#[serde(rename = "Disabled")]
	Disabled,
	/// Apply prompt guards to streaming responses and realtime websocket messages.
	#[serde(rename = "Enabled")]
	Enabled,
}

impl PromptGuardStreamingMode {
	pub(crate) fn is_disabled(&self) -> bool {
		*self == Self::Disabled
	}

	pub(crate) fn is_enabled(&self) -> bool {
		*self == Self::Enabled
	}
}

enum GuardrailOutcome<Mask> {
	None,
	Masked(Mask),
	Rejected(Response),
	Audit,
	/// Guard service was unreachable and `failure_mode = FailOpen`; request is allowed
	/// through but must be recorded as `FailOpen`, not `Allow`.
	FailOpen,
}

impl<Mask> From<&GuardrailOutcome<Mask>> for GuardrailAction {
	fn from(outcome: &GuardrailOutcome<Mask>) -> Self {
		match outcome {
			GuardrailOutcome::None => GuardrailAction::Allow,
			GuardrailOutcome::Masked(_) => GuardrailAction::Mask,
			GuardrailOutcome::Rejected(_) => GuardrailAction::Reject,
			GuardrailOutcome::Audit => GuardrailAction::Audit,
			GuardrailOutcome::FailOpen => GuardrailAction::FailOpen,
		}
	}
}

impl<Mask> GuardrailOutcome<Mask> {
	fn map_mask<M2>(self, f: impl FnOnce(Mask) -> M2) -> GuardrailOutcome<M2> {
		match self {
			GuardrailOutcome::None => GuardrailOutcome::None,
			GuardrailOutcome::Masked(mask) => GuardrailOutcome::Masked(f(mask)),
			GuardrailOutcome::Rejected(resp) => GuardrailOutcome::Rejected(resp),
			GuardrailOutcome::Audit => GuardrailOutcome::Audit,
			GuardrailOutcome::FailOpen => GuardrailOutcome::FailOpen,
		}
	}
}

#[derive(Debug)]
struct TextReplacements(Vec<Option<String>>);

impl TextReplacements {
	/// Replace every visited text, one replacement per text in visit order
	fn replace_all(texts: Vec<String>) -> Self {
		Self(texts.into_iter().map(Some).collect())
	}

	fn scatter(self, in_scope: &[bool]) -> Self {
		let mut replacements = self.0.into_iter();
		Self(
			in_scope
				.iter()
				.map(|&keep| {
					if keep {
						replacements.next().flatten()
					} else {
						None
					}
				})
				.collect(),
		)
	}

	fn apply<K: Copy>(
		self,
		visit_text: impl FnOnce(&mut dyn FnMut(K, &mut String)),
		can_mask: impl Fn(K) -> bool,
	) -> bool {
		let mut replacements = self.0.into_iter();
		let mut refused = false;
		visit_text(&mut |kind, text| {
			if let Some(Some(replacement)) = replacements.next()
				&& replacement != *text
			{
				if can_mask(kind) {
					*text = replacement;
				} else {
					refused = true;
				}
			}
		});
		debug_assert!(replacements.next().is_none());
		refused
	}
}

enum RequestGuardMutation {
	Texts(TextReplacements),
	Messages(Vec<crate::llm::SimpleChatCompletionMessage>),
}

enum ResponseGuardMutation {
	Texts(TextReplacements),
	Choices(Vec<webhook::ResponseChoice>),
}

/// A streaming guardrail evaluator. Each guard kind gets one stateless implementation
/// that evaluates a text window and reports whether it should be blocked.
///
/// Batching and overlap are owned by the driver (`GuardedSseBody` for SSE,
/// `guarded_realtime_proxy` for WebSockets): the driver accumulates text until an
/// evaluation threshold is reached, prepends an overlap tail from previously
/// evaluated text (so patterns spanning a batch boundary are still seen
/// contiguously), and calls `evaluate` with the combined window.
///
/// The trait is object-safe and `Send` so it can be boxed and driven from the
/// `GuardedSseBody` future.
pub trait StreamingEvaluator: Send {
	/// Evaluate a text window. Returns `Some(Blocked)` if the content should be blocked.
	// One lifetime avoids async_trait outlives bounds that make rustc repeat expensive Send proofs.
	// https://github.com/rust-lang/rust/issues/157595
	fn evaluate<'a>(
		&'a mut self,
		window: &'a str,
	) -> BoxFuture<'a, anyhow::Result<Option<StreamingGuardrailOutcome>>>;

	/// Returns the failure mode to apply when `evaluate` returns an error.
	/// Guard types without an explicit `failure_mode` field default to `FailClosed`.
	fn failure_mode(&self) -> FailureMode {
		FailureMode::FailClosed
	}
}

/// Outcome returned by a `StreamingEvaluator`.
pub enum StreamingGuardrailOutcome {
	/// Content was blocked; include the rejection body to encode for the stream.
	Blocked(Bytes),
}

struct TextResponse {
	content: String,
}

impl crate::llm::ResponseType for TextResponse {
	fn to_llm_response(&self, log_content: crate::llm::LogContentFields) -> crate::llm::LLMResponse {
		crate::llm::LLMResponse {
			completion: log_content.completion.then(|| vec![self.content.clone()]),
			..Default::default()
		}
	}

	fn to_webhook_choices(&self) -> Vec<webhook::ResponseChoice> {
		vec![webhook::ResponseChoice {
			message: crate::llm::SimpleChatCompletionMessage {
				role: "assistant".into(),
				content: self.content.clone().into(),
			},
		}]
	}

	fn set_webhook_choices(&mut self, resp: Vec<webhook::ResponseChoice>) -> anyhow::Result<()> {
		if let Some(choice) = resp.into_iter().next() {
			self.content = choice.message.content.to_string();
		}
		Ok(())
	}

	fn serialize(&self) -> serde_json::Result<Vec<u8>> {
		serde_json::to_vec(&self.to_webhook_choices())
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::llm::ResponseText, &mut String)) {
		f(ContentScope::Messages.into(), &mut self.content);
	}
}

/// Adapter that wraps plain text extracted from a realtime WebSocket event as a `RequestType`.
///
/// The OpenAI Realtime API uses structured events (`conversation.item.create`, etc.) with typed
/// content. The proxy extracts text from those events before calling request guards, so by the
/// time guards run there is a plain `&str` rather than a full request object. This adapter wraps
/// that string to satisfy the `&mut dyn RequestType` interface that all guard implementations
/// expect.
struct TextRequest {
	content: String,
}

impl crate::llm::RequestType for TextRequest {
	fn input_format() -> crate::llm::InputFormat {
		crate::llm::InputFormat::Realtime
	}

	// No request body is ever rendered from this.
	fn body_is_json(&self) -> bool {
		false
	}

	fn supports_model(&self) -> bool {
		false
	}

	fn to_value(&self) -> serde_json::Result<serde_json::Value> {
		Ok(serde_json::json!({
			"messages": self.get_messages(),
		}))
	}

	fn model(&mut self) -> &mut Option<String> {
		unimplemented!("TextRequest does not support model")
	}

	fn prepend_prompts(&mut self, _: Vec<crate::llm::SimpleChatCompletionMessage>) {}
	fn append_prompts(&mut self, _: Vec<crate::llm::SimpleChatCompletionMessage>) {}

	fn to_llm_request(
		&self,
		_: agent_core::prelude::Strng,
		_: bool,
	) -> Result<crate::llm::LLMRequest, crate::llm::AIError> {
		unimplemented!("TextRequest does not support to_llm_request")
	}

	fn get_messages(&self) -> Vec<crate::llm::SimpleChatCompletionMessage> {
		vec![crate::llm::SimpleChatCompletionMessage {
			role: "user".into(),
			content: self.content.clone().into(),
		}]
	}

	fn set_messages(&mut self, msgs: Vec<crate::llm::SimpleChatCompletionMessage>) {
		if let Some(m) = msgs.into_iter().next() {
			self.content = m.content.to_string();
		}
	}

	fn visit_text_mut(&mut self, f: &mut dyn FnMut(crate::llm::RequestText, &mut String)) {
		f(
			crate::llm::RequestText {
				scope: ContentScope::Messages,
				get_messages_idx: Some(0),
			},
			&mut self.content,
		);
	}
}

impl PromptGuard {
	/// Apply request guards to a plain-text string extracted from a realtime WebSocket frame.
	///
	/// Returns the rejection body if the content should be blocked. Masking outcomes are
	/// treated as pass because the realtime path cannot rewrite WebSocket frames in place.
	pub async fn apply_realtime_request_guards(
		&self,
		text: &str,
		client: &crate::proxy::httpproxy::PolicyClient,
		original: Option<&cel::RequestSnapshot>,
		guardrail_log: Option<&GuardrailLog>,
	) -> Option<Bytes> {
		let headers = ::http::HeaderMap::new();
		let claims = original.and_then(|s| s.jwt.clone());
		let mut req = TextRequest {
			content: text.to_string(),
		};
		// The connection log outlives every event; record this event separately and merge it in.
		let event_log = GuardrailLog::default();
		let mut blocked = None;
		for g in &self.request {
			match Policy::apply_single_request_guard(
				g,
				&mut req,
				&headers,
				client,
				claims.clone(),
				original,
				guardrail_log.map(|_| &event_log),
			)
			.await
			{
				Ok((action, rejection)) => {
					Policy::record_guardrail_trip(client, GuardrailPhase::Request, action);
					if let Some(rejected) = rejection {
						let body = rejected
							.into_body()
							.collect()
							.await
							.map(|b| b.to_bytes())
							.unwrap_or_else(|_| g.rejection.body.clone());
						blocked = Some(body);
						break;
					}
					// The realtime path cannot rewrite the original WebSocket frame.
				},
				Err(e) => match g.failure_mode() {
					FailureMode::FailClosed => {
						tracing::warn!("request guard error in realtime path, failing closed: {e}");
						Policy::record_guardrail_trip(client, GuardrailPhase::Request, GuardrailAction::Reject);
						blocked = Some(g.rejection.body.clone());
						break;
					},
					FailureMode::FailOpen => {
						tracing::warn!("request guard error in realtime path, failing open: {e}");
						Policy::record_guardrail_trip(
							client,
							GuardrailPhase::Request,
							GuardrailAction::FailOpen,
						);
					},
				},
			}
		}
		if let Some(log) = guardrail_log {
			merge_most_severe_guardrails(log, event_log);
		}
		blocked
	}

	/// Returns `true` if there is at least one response guard configured.
	pub fn has_response_guards(&self) -> bool {
		!self.response.is_empty()
	}

	/// Build one `StreamingEvaluator` per configured response guard.
	///
	/// Each evaluator tracks logged outcomes for one guard; the caller drives windowed batching.
	pub fn begin_streaming_response_guard(
		&self,
		client: &crate::proxy::httpproxy::PolicyClient,
		http_headers: &HeaderMap,
		original: Option<Arc<cel::RequestSnapshot>>,
		llm: Option<Arc<cel::LLMContext>>,
		guardrail_log: GuardrailLog,
	) -> Vec<Box<dyn StreamingEvaluator>> {
		self
			.response
			.iter()
			.map(|g| {
				streaming_guardrails::make_evaluator(
					g,
					client.clone(),
					http_headers.clone(),
					original.clone(),
					llm.clone(),
					guardrail_log.clone(),
				)
			})
			.collect()
	}

	#[allow(clippy::too_many_arguments)]
	pub async fn evaluate_streaming_response_window(
		guard: &ResponseGuard,
		window: &str,
		client: &crate::proxy::httpproxy::PolicyClient,
		http_headers: &HeaderMap,
		original: Option<&cel::RequestSnapshot>,
		llm: Option<&cel::LLMContext>,
		guardrail_log: Option<&GuardrailLog>,
	) -> anyhow::Result<(Option<StreamingGuardrailOutcome>, GuardrailAction)> {
		if window.is_empty() {
			return Ok((None, GuardrailAction::Allow));
		}
		let mut resp = TextResponse {
			content: window.to_string(),
		};
		let (action, rejection) = Policy::apply_single_response_guard(
			guard,
			&mut resp,
			http_headers,
			client,
			webhook::EvaluationContext::response(original, llm),
			guardrail_log,
			true,
		)
		.await?;
		let streaming = match rejection {
			Some(rejected) => {
				let body = rejected.into_body().collect().await?.to_bytes();
				Some(StreamingGuardrailOutcome::Blocked(body))
			},
			None => None,
		};
		Ok((streaming, action))
	}
}

impl Policy {
	/// Returns `true` if any prompt guard has response guards that require streaming evaluation.
	pub fn has_streaming_response_guards(&self) -> bool {
		self
			.prompt_guard
			.as_ref()
			.map(|g| g.streaming.is_enabled() && g.has_response_guards())
			.unwrap_or(false)
	}
}

impl Policy {
	pub fn compile_model_alias_patterns(&mut self) {
		let mut patterns = Vec::new();

		for (key, value) in &self.model_aliases {
			if key.contains('*') {
				match ModelAliasPattern::from_wildcard(key.as_str()) {
					Ok(pattern) => {
						patterns.push((pattern, value.clone()));
					},
					Err(e) => {
						// Log warning but continue - don't fail entire policy
						tracing::warn!(
							pattern = %key,
							error = %e,
							"Invalid model alias wildcard pattern, skipping"
						);
					},
				}
			}
		}

		// Sort by specificity: longer patterns first (more specific matches)
		patterns.sort_by_key(|(pattern, _)| std::cmp::Reverse(pattern.specificity()));

		self.wildcard_patterns = Arc::new(patterns);

		tracing::debug!(
			exact_aliases = self.model_aliases.len(),
			wildcard_patterns = self.wildcard_patterns.len(),
			"Compiled model alias patterns"
		);
	}

	pub fn resolve_model_alias(&self, model: &str) -> Option<&Strng> {
		// Fast path: exact match in HashMap (O(1))
		if let Some(target) = self.model_aliases.get(model) {
			return Some(target);
		}

		// Slow path: pattern matching (sorted by specificity, checks longer patterns first)
		for (pattern, target) in self.wildcard_patterns.iter() {
			if pattern.matches(model) {
				tracing::debug!(
					model = %model,
					target = %target,
					pattern_specificity = pattern.specificity(),
					"Model alias pattern match"
				);
				return Some(target);
			}
		}

		None
	}

	pub fn apply_prompt_enrichment(&self, chat: &mut dyn RequestType) {
		if let Some(prompts) = &self.prompts {
			if !prompts.prepend.is_empty() {
				chat.prepend_prompts(prompts.prepend.clone());
			}
			if !prompts.append.is_empty() {
				chat.append_prompts(prompts.append.clone());
			}
		}
	}

	pub fn resolve_route(&self, path: &str) -> crate::llm::RouteType {
		let mut wildcard: Option<crate::llm::RouteType> = None;

		// `self.routes` is stored longest->shortest, with "*" last, so the first match wins.
		for (path_suffix, rt) in self.routes.iter() {
			if path_suffix.as_str() == "*" {
				wildcard = Some(*rt);
				continue;
			}
			if path.ends_with(path_suffix.as_str()) {
				return *rt;
			}
		}

		wildcard.unwrap_or(crate::llm::RouteType::Completions)
	}

	pub fn has_request_body_mutations(&self) -> bool {
		self.defaults.is_some() || self.overrides.is_some() || self.transformations.is_some()
	}

	pub fn unmarshal_request<T: RequestType + DeserializeOwned>(
		&self,
		bytes: &Bytes,
		log: &mut Option<&mut RequestLog>,
	) -> Result<T, AIError> {
		if !self.has_request_body_mutations() {
			// Fast path: directly bytes to typed
			return serde_json::from_slice(bytes.as_ref())
				.map_err(|err| AIError::RequestParsing(T::input_format(), err));
		}
		// Slow path: bytes --> json (transform) --> typed
		let v: serde_json::Value = serde_json::from_slice(bytes.as_ref())
			.map_err(|err| AIError::RequestParsing(T::input_format(), err))?;
		self.unmarshal_request_value(v, log)
	}

	pub fn unmarshal_request_value<T: RequestType + DeserializeOwned>(
		&self,
		v: serde_json::Value,
		log: &mut Option<&mut RequestLog>,
	) -> Result<T, AIError> {
		let v = self.apply_request_body_mutations(v, log)?;
		serde_json::from_value(v).map_err(|err| AIError::RequestParsing(T::input_format(), err))
	}

	pub fn apply_request_body_mutations(
		&self,
		v: serde_json::Value,
		log: &mut Option<&mut RequestLog>,
	) -> Result<serde_json::Value, AIError> {
		if !self.has_request_body_mutations() {
			return Ok(v);
		}
		let exec = cel::Executor::new_llm(log.as_ref().and_then(|x| x.request_snapshot.as_deref()), &v);
		let to_set: Vec<_> = self
			.transformations
			.iter()
			.flatten()
			.map(|(k, expr)| (k, Self::eval_transformation_expression(expr, &exec)))
			.collect();

		let serde_json::Value::Object(mut map) = v else {
			return Err(AIError::MissingField("request must be an object".into()));
		};
		for (k, v) in self.overrides.iter().flatten() {
			map.insert(k.clone(), v.clone());
		}
		for (k, v) in to_set.into_iter() {
			match v {
				Some(v) => {
					map.insert(k.clone(), v);
				},
				None => {
					map.remove(k);
				},
			}
		}
		for (k, v) in self.defaults.iter().flatten() {
			map.entry(k.clone()).or_insert_with(|| v.clone());
		}
		Ok(serde_json::Value::Object(map))
	}

	pub fn has_final_transformations(&self) -> bool {
		self.final_transformations.is_some()
	}

	pub fn apply_final_transformations(
		&self,
		body: Vec<u8>,
		log: &mut Option<&mut RequestLog>,
	) -> Result<Vec<u8>, AIError> {
		if !self.has_final_transformations() {
			// Fast path: avoid the parse/serialize round-trip entirely.
			return Ok(body);
		}
		let v: serde_json::Value =
			serde_json::from_slice(body.as_slice()).map_err(AIError::RequestMarshal)?;
		let exec = cel::Executor::new_llm(log.as_ref().and_then(|x| x.request_snapshot.as_deref()), &v);
		let to_set: Vec<_> = self
			.final_transformations
			.iter()
			.flatten()
			.map(|(k, expr)| (k, Self::eval_transformation_expression(expr, &exec)))
			.collect();

		let serde_json::Value::Object(mut map) = v else {
			return Err(AIError::MissingField(
				"converted request must be an object".into(),
			));
		};
		for (k, v) in to_set.into_iter() {
			match v {
				Some(v) => {
					map.insert(k.clone(), v);
				},
				None => {
					map.remove(k);
				},
			}
		}
		serde_json::to_vec(&serde_json::Value::Object(map)).map_err(AIError::RequestMarshal)
	}

	fn eval_transformation_expression(
		expression: &cel::Expression,
		exec: &cel::Executor<'_>,
	) -> Option<serde_json::Value> {
		exec.eval(expression).ok()?.json().ok()
	}

	fn apply_guardrail_outcome<Mask>(
		outcome: GuardrailOutcome<Mask>,
		apply_mask: impl FnOnce(Mask) -> anyhow::Result<Option<Response>>,
	) -> anyhow::Result<(GuardrailAction, Option<Response>)> {
		let action = (&outcome).into();
		let rejection = match outcome {
			GuardrailOutcome::None | GuardrailOutcome::Audit | GuardrailOutcome::FailOpen => None,
			GuardrailOutcome::Masked(mutation) => match apply_mask(mutation)? {
				Some(rejection) => return Ok((GuardrailAction::Reject, Some(rejection))),
				None => None,
			},
			GuardrailOutcome::Rejected(response) => Some(response),
		};
		Ok((action, rejection))
	}

	fn apply_request_guard_outcome(
		outcome: GuardrailOutcome<RequestGuardMutation>,
		req: &mut dyn RequestType,
	) -> anyhow::Result<(GuardrailAction, Option<Response>)> {
		Self::apply_guardrail_outcome(outcome, |mutation| {
			match mutation {
				RequestGuardMutation::Texts(replacements) => {
					replacements.apply(|visitor| req.visit_text_mut(visitor), |_| true);
				},
				RequestGuardMutation::Messages(messages) => req.set_messages(messages),
			}
			Ok(None)
		})
	}

	fn apply_response_guard_outcome(
		outcome: GuardrailOutcome<ResponseGuardMutation>,
		rejection: &RequestRejection,
		resp: &mut dyn ResponseType,
	) -> anyhow::Result<(GuardrailAction, Option<Response>)> {
		Self::apply_guardrail_outcome(outcome, |mutation| {
			match mutation {
				ResponseGuardMutation::Texts(replacements) => {
					let refused =
						replacements.apply(|visitor| resp.visit_text_mut(visitor), |kind| !kind.signed);
					if refused {
						// text was masked on a field we cannot mutate so we reject instead
						return Ok(Some(rejection.as_response()));
					}
				},
				ResponseGuardMutation::Choices(choices) => resp.set_webhook_choices(choices)?,
			}
			Ok(None)
		})
	}

	#[allow(clippy::too_many_arguments)]
	pub async fn apply_prompt_guard(
		&self,
		client: &PolicyClient,
		req: &mut dyn RequestType,
		http_headers: &HeaderMap,
		claims: Option<Claims>,
		original: Option<&cel::RequestSnapshot>,
		guardrail_log: Option<&GuardrailLog>,
	) -> anyhow::Result<Option<(Response, &'static str)>> {
		if let Some(log) = guardrail_log {
			log.non_atomic_mutate(|entries| entries.retain(|e| e.phase != "request"));
		}
		for g in self
			.prompt_guard
			.as_ref()
			.iter()
			.flat_map(|g| g.request.iter())
		{
			let (action, rejection) = Self::apply_single_request_guard(
				g,
				req,
				http_headers,
				client,
				claims.clone(),
				original,
				guardrail_log,
			)
			.await?;
			Self::record_guardrail_trip(client, GuardrailPhase::Request, action);
			if let Some(res) = rejection {
				return Ok(Some((res, g.kind.name())));
			}
		}
		Ok(None)
	}

	/// Evaluate and enforce one request guard. Provider-specific code only
	/// produces an evaluation; common code below applies its decision.
	async fn apply_single_request_guard(
		guard: &RequestGuard,
		req: &mut dyn RequestType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		claims: Option<Claims>,
		original: Option<&cel::RequestSnapshot>,
		guardrail_log: Option<&GuardrailLog>,
	) -> anyhow::Result<(GuardrailAction, Option<Response>)> {
		let (outcome, detail) =
			match Self::evaluate_single_request_guard(guard, req, http_headers, client, claims, original)
				.await
			{
				Err(e) if guard.failure_mode() == FailureMode::FailOpen => {
					tracing::warn!("request guard error, failing open: {e}");
					(GuardrailOutcome::FailOpen, None)
				},
				result => result?,
			};
		let (action, rejection) = Self::apply_request_guard_outcome(outcome, req)?;
		record_guardrail(
			guardrail_log,
			GuardrailPhase::Request,
			guard.kind.name(),
			action,
			detail,
		);
		Ok((action, rejection))
	}

	async fn evaluate_single_request_guard(
		guard: &RequestGuard,
		req: &mut dyn RequestType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		claims: Option<Claims>,
		original: Option<&cel::RequestSnapshot>,
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		match &guard.kind {
			RequestGuardKind::Regex(rg) => Ok((
				Self::evaluate_regex_request(req, rg, &guard.rejection, &guard.scope),
				None,
			)),
			RequestGuardKind::Webhook(wh) => {
				Self::evaluate_webhook_request(req, http_headers, client, wh, original).await
			},
			RequestGuardKind::OpenAIModeration(m) => {
				Self::evaluate_moderation(req, claims, client, m, &guard.rejection, &guard.scope).await
			},
			RequestGuardKind::BedrockGuardrails(bg) => {
				Self::evaluate_bedrock_guardrails_request(
					req,
					claims,
					client,
					bg,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
			RequestGuardKind::GoogleModelArmor(gma) => {
				Self::evaluate_google_model_armor_request(
					req,
					claims,
					client,
					gma,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
			RequestGuardKind::AzureContentSafety(acs) => {
				Self::evaluate_azure_content_safety_request(
					req,
					claims,
					client,
					acs,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
		}
	}

	async fn evaluate_moderation(
		req: &mut dyn RequestType,
		claims: Option<Claims>,
		client: &PolicyClient,
		moderation: &Moderation,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		let (content, _) = Self::scoped_request_texts(req, guard_scope);
		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}
		let resp = moderation::send_request(content, claims, client, moderation).await?;
		Ok(Self::moderation_outcome(
			resp,
			rejection,
			moderation.action == RejectAuditAction::Audit,
		))
	}

	fn moderation_outcome(
		resp: async_openai::types::moderations::CreateModerationResponse,
		rejection: &RequestRejection,
		audit: bool,
	) -> (GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>) {
		if !resp.results.iter().any(|r| r.flagged) {
			return (GuardrailOutcome::None, None);
		}
		// One entry per flagged result listing the flagged category names; input text
		// is never included.
		let assessments = resp
			.results
			.iter()
			.filter(|r| r.flagged)
			.map(|r| {
				let flagged: Vec<String> = serde_json::to_value(&r.categories)
					.ok()
					.and_then(|v| match v {
						serde_json::Value::Object(m) => Some(
							m.into_iter()
								.filter(|(_, v)| v.as_bool() == Some(true))
								.map(|(k, _)| k)
								.collect(),
						),
						_ => None,
					})
					.unwrap_or_default();
				serde_json::json!({ "flaggedCategories": flagged })
			})
			.collect();
		(
			reject_or_audit(audit, rejection),
			Some(GuardDetail {
				assessments,
				..Default::default()
			}),
		)
	}

	#[allow(clippy::too_many_arguments)]
	async fn evaluate_bedrock_guardrails_request(
		req: &mut dyn RequestType,
		claims: Option<Claims>,
		client: &PolicyClient,
		guardrails: &BedrockGuardrails,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		let (content, in_scope) = Self::scoped_request_texts(req, guard_scope);
		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}
		let sent_count = content.len();
		let resp = bedrock_guardrails::send(
			bedrock_guardrails::GuardrailSource::Input,
			content,
			claims,
			client,
			guardrails,
		)
		.await?;
		if guardrails.action == RejectAuditAction::Audit {
			return Ok(Self::bedrock_audit_outcome(resp, guardrails));
		}
		let (outcome, detail) =
			Self::bedrock_guardrail_outcome(resp, sent_count, rejection, guardrails);
		Ok((
			outcome.map_mask(|mask| RequestGuardMutation::Texts(mask.scatter(&in_scope))),
			detail,
		))
	}

	async fn evaluate_bedrock_guardrails_response(
		resp: &mut dyn ResponseType,
		claims: Option<Claims>,
		client: &PolicyClient,
		guardrails: &BedrockGuardrails,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		let (content, in_scope) = Self::scoped_response_texts(resp, guard_scope);

		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}
		let sent_count = content.len();

		let guardrail_resp = bedrock_guardrails::send(
			bedrock_guardrails::GuardrailSource::Output,
			content,
			claims,
			client,
			guardrails,
		)
		.await?;
		if guardrails.action == RejectAuditAction::Audit {
			return Ok(Self::bedrock_audit_outcome(guardrail_resp, guardrails));
		}
		let (outcome, detail) =
			Self::bedrock_guardrail_outcome(guardrail_resp, sent_count, rejection, guardrails);
		Ok((
			outcome.map_mask(|mask| ResponseGuardMutation::Texts(mask.scatter(&in_scope))),
			detail,
		))
	}

	/// Mask only when anonymized with one output per block sent; any other
	/// intervention rejects (its outputs are a canned message, not masks).
	fn bedrock_guardrail_outcome(
		mut resp: bedrock_guardrails::ApplyGuardrailResponse,
		sent_count: usize,
		rejection: &RequestRejection,
		guardrails: &BedrockGuardrails,
	) -> (GuardrailOutcome<TextReplacements>, Option<GuardDetail>) {
		if !resp.is_intervened() {
			return (GuardrailOutcome::None, None);
		}
		let anonymized = resp.is_anonymized();
		let masked = anonymized && resp.outputs.len() == sent_count;
		if anonymized && !masked {
			tracing::warn!(
				expected = sent_count,
				got = resp.outputs.len(),
				"Bedrock guardrail masked output count mismatch; rejecting content"
			);
		}
		let blocked = resp.is_blocked();
		let detail = resp.build_detail(guardrails);
		let outcome = if masked {
			GuardrailOutcome::Masked(TextReplacements::replace_all(resp.into_output_texts()))
		} else {
			GuardrailOutcome::Rejected(Self::bedrock_reject_response(rejection, blocked, &resp))
		};
		(outcome, Some(detail))
	}
	fn bedrock_reject_response(
		rejection: &RequestRejection,
		blocked: bool,
		resp: &bedrock_guardrails::ApplyGuardrailResponse,
	) -> Response {
		if rejection.body != default_body() || !blocked {
			return rejection.as_response();
		}
		let Some(body) = resp
			.outputs
			.iter()
			.map(|o| o.text.as_str())
			.find(|t| !t.trim().is_empty())
		else {
			return rejection.as_response();
		};
		let mut response = rejection.as_response();
		*response.body_mut() = http::Body::from(Bytes::from(body.to_owned()));
		response
	}

	async fn evaluate_google_model_armor_request(
		req: &mut dyn RequestType,
		claims: Option<Claims>,
		client: &PolicyClient,
		model_armor: &GoogleModelArmor,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		let (content, _) = Self::scoped_request_texts(req, guard_scope);
		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}
		let resp = google_model_armor::send_request(content, claims, client, model_armor).await?;
		Ok(Self::model_armor_outcome(resp, model_armor, rejection))
	}

	fn model_armor_outcome<M>(
		resp: google_model_armor::SanitizeResponse,
		model_armor: &GoogleModelArmor,
		rejection: &RequestRejection,
	) -> (GuardrailOutcome<M>, Option<GuardDetail>) {
		let matched = resp.matched_filters();
		if matched.is_empty() {
			return (GuardrailOutcome::None, None);
		}
		(
			reject_or_audit(model_armor.action == RejectAuditAction::Audit, rejection),
			Some(GuardDetail {
				guardrail_id: Some(model_armor.template_id.clone()),
				assessments: vec![serde_json::json!({ "matchedFilters": matched })],
				..Default::default()
			}),
		)
	}

	async fn evaluate_azure_content_safety_request(
		req: &mut dyn RequestType,
		claims: Option<Claims>,
		client: &PolicyClient,
		config: &AzureContentSafety,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		let (content, _) = Self::scoped_request_texts(req, guard_scope);
		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}
		let content = content.join("\n");
		let audit = config.action == RejectAuditAction::Audit;
		if let Some(ref analyze_text) = config.analyze_text {
			let resp = azure_content_safety::send_analyze_text(
				client,
				claims.clone(),
				config,
				analyze_text,
				&content,
			)
			.await?;
			if resp.is_blocked(analyze_text) {
				return Ok((
					reject_or_audit(audit, rejection),
					Some(Self::azure_analyze_detail(&resp, analyze_text)),
				));
			}
		}
		if let Some(ref detect_jailbreak) = config.detect_jailbreak {
			let resp = azure_content_safety::send_detect_jailbreak(
				client,
				claims.clone(),
				config,
				detect_jailbreak,
				&content,
			)
			.await?;
			if resp.jailbreak_detected() {
				return Ok((
					reject_or_audit(audit, rejection),
					Some(GuardDetail {
						assessments: vec![serde_json::json!({"jailbreakDetected": true})],
						..Default::default()
					}),
				));
			}
		}
		Ok((GuardrailOutcome::None, None))
	}

	/// Severities and blocklist names only; matched text is never included.
	fn azure_analyze_detail(
		resp: &azure_content_safety::AnalyzeTextResponse,
		config: &AnalyzeTextConfig,
	) -> GuardDetail {
		let categories: Vec<_> = resp
			.tripped_categories(config)
			.into_iter()
			.map(|(c, threshold)| {
				serde_json::json!({
					"category": c.category,
					"severity": c.severity,
					"threshold": threshold,
				})
			})
			.collect();
		let blocklists: Vec<_> = resp
			.blocklists_match
			.iter()
			.map(|b| b.blocklist_name.clone())
			.collect();
		GuardDetail {
			assessments: vec![serde_json::json!({
				"categoriesAnalysis": categories,
				"blocklistMatches": blocklists,
			})],
			..Default::default()
		}
	}

	async fn evaluate_google_model_armor_response(
		resp: &mut dyn ResponseType,
		claims: Option<Claims>,
		client: &PolicyClient,
		model_armor: &GoogleModelArmor,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		let (content, _) = Self::scoped_response_texts(resp, guard_scope);

		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}

		let guardrail_resp =
			google_model_armor::send_response(content, claims, client, model_armor).await?;
		Ok(Self::model_armor_outcome(
			guardrail_resp,
			model_armor,
			rejection,
		))
	}

	async fn evaluate_azure_content_safety_response(
		resp: &mut dyn ResponseType,
		claims: Option<Claims>,
		client: &PolicyClient,
		config: &AzureContentSafety,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		let (content, _) = Self::scoped_response_texts(resp, guard_scope);

		if Self::is_blank(&content) {
			return Ok((GuardrailOutcome::None, None));
		}

		if let Some(ref analyze_text) = config.analyze_text {
			let guardrail_resp = azure_content_safety::send_analyze_text(
				client,
				claims,
				config,
				analyze_text,
				&content.join("\n"),
			)
			.await?;
			if guardrail_resp.is_blocked(analyze_text) {
				return Ok((
					reject_or_audit(config.action == RejectAuditAction::Audit, rejection),
					Some(Self::azure_analyze_detail(&guardrail_resp, analyze_text)),
				));
			}
		}
		// Note: detect_jailbreak is request-only, not applied to responses.
		Ok((GuardrailOutcome::None, None))
	}

	fn bedrock_audit_outcome<Mask>(
		mut resp: bedrock_guardrails::ApplyGuardrailResponse,
		guardrails: &BedrockGuardrails,
	) -> (GuardrailOutcome<Mask>, Option<GuardDetail>) {
		if !resp.is_blocked() && !resp.is_anonymized() {
			return (GuardrailOutcome::None, None);
		}
		let detail = resp.build_detail(guardrails);
		(GuardrailOutcome::Audit, Some(detail))
	}

	#[cfg(test)]
	fn collect_texts(visit: impl FnOnce(&mut dyn FnMut(&mut String))) -> Vec<String> {
		let mut texts = Vec::new();
		visit(&mut |text| texts.push(text.clone()));
		texts
	}

	#[cfg(test)]
	fn request_texts(req: &mut dyn RequestType) -> Vec<String> {
		Self::collect_texts(|f| req.visit_text_mut(&mut |_, text| f(text)))
	}

	fn scoped_request_texts(
		req: &mut dyn RequestType,
		guard_scope: &[ContentScope],
	) -> (Vec<String>, Vec<bool>) {
		let mut texts = Vec::new();
		let mut in_scope = Vec::new();
		req.visit_text_mut(&mut |content, text| {
			let keep = guard_scope.contains(&content.scope);
			in_scope.push(keep);
			if keep {
				texts.push(text.clone());
			}
		});
		(texts, in_scope)
	}

	fn scoped_response_texts(
		resp: &mut dyn ResponseType,
		guard_scope: &[ContentScope],
	) -> (Vec<String>, Vec<bool>) {
		let mut texts = Vec::new();
		let mut in_scope = Vec::new();
		resp.visit_text_mut(&mut |content, text| {
			let keep = guard_scope.contains(&content.scope);
			in_scope.push(keep);
			if keep {
				texts.push(text.clone());
			}
		});
		(texts, in_scope)
	}

	fn is_blank(texts: &[String]) -> bool {
		texts.iter().all(|t| t.trim().is_empty())
	}

	#[cfg(test)]
	fn apply_regex(
		req: &mut dyn RequestType,
		rgx: &RegexRules,
		rej: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<GuardrailAction> {
		let outcome = Self::evaluate_regex_request(req, rgx, rej, guard_scope);
		let (action, _) = Self::apply_request_guard_outcome(outcome, req)?;
		Ok(action)
	}

	fn evaluate_regex_request(
		req: &mut dyn RequestType,
		rgx: &RegexRules,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> GuardrailOutcome<RequestGuardMutation> {
		let mut replacements = Vec::new();
		let mut rejected = false;
		let mut audited = false;
		req.visit_text_mut(&mut |content, text| {
			if rejected || audited {
				return;
			}
			// out-of-scope texts still occupy a slot so the mask replay stays aligned
			if !guard_scope.contains(&content.scope) {
				replacements.push(None);
				return;
			}
			match Self::apply_prompt_guard_regex(text, rgx, GuardrailPhase::Request) {
				Some(RegexResult::Audit) => {
					audited = true;
				},
				Some(RegexResult::Reject) => {
					rejected = true;
				},
				Some(RegexResult::Mask(masked)) => {
					replacements.push(Some(masked));
				},
				None => replacements.push(None),
			}
		});
		if audited {
			return GuardrailOutcome::Audit;
		}
		if rejected {
			return GuardrailOutcome::Rejected(rejection.as_response());
		}
		if replacements.iter().all(Option::is_none) {
			GuardrailOutcome::None
		} else {
			GuardrailOutcome::Masked(RequestGuardMutation::Texts(TextReplacements(replacements)))
		}
	}

	#[cfg(test)]
	fn apply_regex_response(
		resp: &mut dyn ResponseType,
		rgx: &RegexRules,
		rej: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> anyhow::Result<GuardrailAction> {
		let outcome = Self::evaluate_regex_response(resp, rgx, rej, guard_scope);
		let (action, _) = Self::apply_response_guard_outcome(outcome, rej, resp)?;
		Ok(action)
	}

	fn evaluate_regex_response(
		resp: &mut dyn ResponseType,
		rgx: &RegexRules,
		rejection: &RequestRejection,
		guard_scope: &[ContentScope],
	) -> GuardrailOutcome<ResponseGuardMutation> {
		let mut replacements = Vec::new();
		let mut rejected = false;
		let mut audited = false;
		resp.visit_text_mut(&mut |content, text| {
			if rejected || audited {
				return;
			}
			// out-of-scope texts still occupy a slot so the mask replay stays aligned
			if !guard_scope.contains(&content.scope) {
				replacements.push(None);
				return;
			}
			match Self::apply_prompt_guard_regex(text, rgx, GuardrailPhase::Response) {
				Some(RegexResult::Audit) => {
					audited = true;
				},
				Some(RegexResult::Reject) => {
					rejected = true;
				},
				Some(RegexResult::Mask(masked)) => {
					replacements.push(Some(masked));
				},
				None => replacements.push(None),
			}
		});
		if audited {
			return GuardrailOutcome::Audit;
		}
		if rejected {
			return GuardrailOutcome::Rejected(rejection.as_response());
		}
		if replacements.iter().all(Option::is_none) {
			GuardrailOutcome::None
		} else {
			GuardrailOutcome::Masked(ResponseGuardMutation::Texts(TextReplacements(replacements)))
		}
	}

	async fn evaluate_webhook_request(
		req: &mut dyn RequestType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		webhook: &Webhook,
		original: Option<&cel::RequestSnapshot>,
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		let llm_request = webhook
			.headers
			.iter()
			.any(|(_, expression)| expression.needs_llm_request())
			.then(|| req.to_value())
			.transpose()?;
		let context = webhook::EvaluationContext::new(original, llm_request.as_ref());
		let sent = req.get_messages();
		let headers = Self::get_webhook_forward_headers(http_headers, &webhook.forward_header_matches);
		let whr = webhook::send_request(client, webhook, context, &headers, sent.clone()).await?;
		if webhook.action == RejectAuditAction::Audit {
			let (would_action, reason) = match whr.action {
				RequestAction::Mask(m) => ("mask", m.reason),
				RequestAction::Reject(r) => ("reject", r.reason),
				RequestAction::Pass(_) => return Ok((GuardrailOutcome::None, None)),
			};
			return Ok((
				GuardrailOutcome::Audit,
				Some(GuardDetail {
					action_reason: reason,
					assessments: vec![serde_json::json!({ "wouldAction": would_action })],
					..Default::default()
				}),
			));
		}
		Self::webhook_request_outcome(whr.action, &sent, req)
	}

	/// Apply a same-shape Mask as text patches so request structure survives. The reply is one
	/// string per message, so it goes in the message's last text slot and the others are cleared.
	/// Any other shape keeps the v1 meaning of "here is the new conversation".
	fn webhook_mask_mutation(
		sent: &[crate::llm::SimpleChatCompletionMessage],
		reply: Vec<crate::llm::SimpleChatCompletionMessage>,
		req: &mut dyn RequestType,
	) -> RequestGuardMutation {
		let same_shape =
			reply.len() == sent.len() && reply.iter().zip(sent).all(|(r, s)| r.role == s.role);
		if !same_shape {
			debug!("webhook mask changed the message count or roles; rebuilding the request");
			return RequestGuardMutation::Messages(reply);
		}

		let changed: Vec<bool> = reply.iter().zip(sent).map(|(r, s)| r != s).collect();
		let mut slots: Vec<Vec<(usize, String)>> = vec![Vec::new(); sent.len()];
		let mut replacements = Vec::new();
		req.visit_text_mut(&mut |content, text| {
			if let Some(message) = content.get_messages_idx
				&& changed.get(message).copied().unwrap_or_default()
			{
				slots[message].push((replacements.len(), text.clone()));
			}
			replacements.push(None);
		});

		// signed text isn't visited, so patching around it would forward what the webhook masked
		let all_editable = (0..sent.len()).filter(|&i| changed[i]).all(|i| {
			slots[i]
				.iter()
				.flat_map(|(_, text)| text.split_whitespace())
				.eq(sent[i].content.split_whitespace())
		});
		if !all_editable {
			debug!("webhook masked text that cannot be patched; rebuilding the request");
			return RequestGuardMutation::Messages(reply);
		}

		for (masked, slots) in reply.iter().zip(&slots) {
			let Some(((last, _), others)) = slots.split_last() else {
				continue;
			};
			for (position, _) in others {
				replacements[*position] = Some(String::new());
			}
			replacements[*last] = Some(masked.content.to_string());
		}
		RequestGuardMutation::Texts(TextReplacements(replacements))
	}

	fn webhook_request_outcome(
		action: RequestAction,
		sent: &[crate::llm::SimpleChatCompletionMessage],
		req: &mut dyn RequestType,
	) -> anyhow::Result<(GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>)> {
		match action {
			RequestAction::Mask(mask) => {
				debug!(
					"webhook masked request: {}",
					mask.reason.as_deref().unwrap_or("no reason specified")
				);
				let MaskActionBody::PromptMessages(body) = mask.body else {
					anyhow::bail!("invalid webhook response");
				};
				Ok((
					GuardrailOutcome::Masked(Self::webhook_mask_mutation(sent, body.messages, req)),
					Some(GuardDetail {
						action_reason: mask.reason,
						..Default::default()
					}),
				))
			},
			RequestAction::Reject(rej) => {
				debug!(
					"webhook rejected request: {}",
					rej.reason.as_deref().unwrap_or("no reason specified")
				);
				Ok((
					GuardrailOutcome::Rejected(
						::http::response::Builder::new()
							.status(rej.status_code)
							.body(http::Body::from(rej.body))?,
					),
					Some(GuardDetail {
						action_reason: rej.reason,
						..Default::default()
					}),
				))
			},
			RequestAction::Pass(pass) => {
				debug!(
					"webhook passed request: {}",
					pass
						.reason
						.unwrap_or_else(|| "no reason specified".to_string())
				);
				Ok((GuardrailOutcome::None, None))
			},
		}
	}

	async fn evaluate_webhook_response(
		resp: &mut dyn ResponseType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		webhook: &Webhook,
		context: webhook::EvaluationContext<'_>,
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		let messages = resp.to_webhook_choices();
		let headers = Self::get_webhook_forward_headers(http_headers, &webhook.forward_header_matches);
		let whr = webhook::send_response(client, webhook, context, &headers, messages).await?;
		if webhook.action == RejectAuditAction::Audit {
			let (would_action, reason) = match whr.action {
				ResponseAction::Mask(m) => ("mask", m.reason),
				ResponseAction::Reject(r) => ("reject", r.reason),
				ResponseAction::Pass(_) => return Ok((GuardrailOutcome::None, None)),
			};
			return Ok((
				GuardrailOutcome::Audit,
				Some(GuardDetail {
					action_reason: reason,
					assessments: vec![serde_json::json!({ "wouldAction": would_action })],
					..Default::default()
				}),
			));
		}
		Self::webhook_response_outcome(whr.action)
	}

	fn webhook_response_outcome(
		action: ResponseAction,
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		match action {
			ResponseAction::Mask(mask) => {
				debug!(
					"webhook masked response: {}",
					mask.reason.as_deref().unwrap_or("no reason specified")
				);
				let MaskActionBody::ResponseChoices(body) = mask.body else {
					anyhow::bail!("invalid webhook response");
				};
				Ok((
					GuardrailOutcome::Masked(ResponseGuardMutation::Choices(body.choices)),
					Some(GuardDetail {
						action_reason: mask.reason,
						..Default::default()
					}),
				))
			},
			ResponseAction::Reject(rej) => {
				debug!(
					"webhook rejected response: {}",
					rej.reason.as_deref().unwrap_or("no reason specified")
				);
				Ok((
					GuardrailOutcome::Rejected(
						::http::response::Builder::new()
							.status(rej.status_code)
							.body(http::Body::from(rej.body))?,
					),
					Some(GuardDetail {
						action_reason: rej.reason,
						..Default::default()
					}),
				))
			},
			ResponseAction::Pass(pass) => {
				debug!(
					"webhook passed response: {}",
					pass
						.reason
						.unwrap_or_else(|| "no reason specified".to_string())
				);
				Ok((GuardrailOutcome::None, None))
			},
		}
	}

	fn get_webhook_forward_headers(
		http_headers: &HeaderMap,
		header_matches: &[HeaderMatch],
	) -> HeaderMap {
		let mut headers = HeaderMap::new();
		for HeaderMatch { name, value } in header_matches {
			// Only handle regular headers (HeaderMap doesn't contain pseudo headers)
			let header_name = match name {
				crate::http::HeaderOrPseudo::Header(h) => h,
				_ => continue, // Skip pseudo headers
			};
			let values = http_headers.get_all(header_name.as_str());
			if !values.iter().any(|have| value.matches(have)) {
				continue;
			}
			for have in values {
				headers.append(header_name.clone(), have.clone());
			}
		}
		headers
	}

	pub(crate) fn record_guardrail_trip(
		client: &PolicyClient,
		phase: GuardrailPhase,
		action: GuardrailAction,
	) {
		client
			.inputs
			.metrics
			.guardrail_checks
			.get_or_create(&crate::telemetry::metrics::GuardrailLabels { phase, action })
			.inc();
	}

	// fn convert_message(r: Message) -> ChatCompletionRequestMessage {
	// 	match r.role.as_str() {
	// 		"system" => universal::RequestMessage::from(universal::RequestSystemMessage::from(r.content)),
	// 		"assistant" => {
	// 			universal::RequestMessage::from(universal::RequestAssistantMessage::from(r.content))
	// 		},
	// 		// TODO: the webhook API cannot express functions or tools...
	// 		"function" => universal::RequestMessage::from(universal::RequestFunctionMessage {
	// 			content: Some(r.content),
	// 			name: "".to_string(),
	// 		}),
	// 		"tool" => universal::RequestMessage::from(universal::RequestToolMessage {
	// 			content: universal::RequestToolMessageContent::from(r.content),
	// 			tool_call_id: "".to_string(),
	// 		}),
	// 		_ => universal::RequestMessage::from(universal::RequestUserMessage::from(r.content)),
	// 	}
	// }

	fn apply_prompt_guard_regex(
		original_content: &str,
		rgx: &RegexRules,
		phase: GuardrailPhase,
	) -> Option<RegexResult> {
		let direction = match phase {
			GuardrailPhase::Request => "request",
			GuardrailPhase::Response => "response",
		};
		// Rules match the original text so one cannot break up another's match.
		let mut matches: Vec<MaskMatch> = Vec::new();
		let mut replacements: Vec<String> = Vec::new();

		for r in rgx.rules.iter() {
			match r {
				RegexRule::Builtin { builtin } => {
					let rec = match builtin {
						Builtin::Ssn => &*pii::SSN,
						Builtin::CreditCard => &*pii::CC,
						Builtin::PhoneNumber => &*pii::PHONE,
						Builtin::Email => &*pii::EMAIL,
						Builtin::CaSin => &*pii::CA_SIN,
						Builtin::Url => &*pii::URL,
					};
					let results = pii::recognizer(rec, original_content);
					if results.is_empty() {
						continue;
					}
					debug!(
						pattern = ?builtin,
						action = ?rgx.action,
						direction,
						"prompt guard pattern matched"
					);
					match &rgx.action {
						Action::Audit => return Some(RegexResult::Audit),
						Action::Reject => return Some(RegexResult::Reject),
						Action::Mask => {
							let rule = replacements.len();
							replacements.push(format!("<{}>", results[0].entity_type));
							matches.extend(results.into_iter().map(|r| MaskMatch {
								range: r.start..r.end,
								rule,
							}));
						},
					}
				},
				RegexRule::Regex { pattern } => {
					if matches!(rgx.action, Action::Reject | Action::Audit) {
						if pattern.is_match(original_content) {
							debug!(
								pattern = pattern.as_str(),
								action = ?rgx.action,
								direction,
								"prompt guard pattern matched"
							);
							return Some(if matches!(rgx.action, Action::Audit) {
								RegexResult::Audit
							} else {
								RegexResult::Reject
							});
						}
						continue;
					}
					// zero-width matches (e.g. `a*`) mask nothing; replacing them inserts placeholders
					let ranges: Vec<std::ops::Range<usize>> = pattern
						.find_iter(original_content)
						.map(|m| m.range())
						.filter(|r| !r.is_empty())
						.collect();
					if ranges.is_empty() {
						continue;
					}
					debug!(
						pattern = pattern.as_str(),
						action = ?rgx.action,
						direction,
						"prompt guard pattern matched"
					);
					let rule = replacements.len();
					replacements.push("<masked>".to_string());
					matches.extend(ranges.into_iter().map(|range| MaskMatch { range, rule }));
				},
			}
		}
		if matches.is_empty() {
			return None;
		}
		Some(RegexResult::Mask(mask_matches(
			original_content,
			matches,
			&replacements,
		)))
	}

	pub async fn apply_response_prompt_guard(
		client: &PolicyClient,
		resp: &mut dyn ResponseType,
		http_headers: &HeaderMap,
		guards: &Vec<ResponseGuard>,
		original: Option<&cel::RequestSnapshot>,
		llm: &cel::LLMContext,
		guardrail_log: Option<&GuardrailLog>,
	) -> anyhow::Result<Option<Response>> {
		let context = webhook::EvaluationContext::response(original, Some(llm));
		// Provider arguments can include values this guard masks or calls the client never sees.
		if guards
			.iter()
			.any(|guard| guard.scope.contains(&ContentScope::ToolInput))
		{
			resp.log_client_tool_calls();
		}
		for g in guards {
			let (action, rejection) = Self::apply_single_response_guard(
				g,
				resp,
				http_headers,
				client,
				context,
				guardrail_log,
				false,
			)
			.await?;
			Self::record_guardrail_trip(client, GuardrailPhase::Response, action);
			if let Some(res) = rejection {
				return Ok(Some(res));
			}
		}
		Ok(None)
	}

	#[allow(clippy::too_many_arguments)]
	async fn apply_single_response_guard(
		guard: &ResponseGuard,
		resp: &mut dyn ResponseType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		context: webhook::EvaluationContext<'_>,
		guardrail_log: Option<&GuardrailLog>,
		streaming: bool,
	) -> anyhow::Result<(GuardrailAction, Option<Response>)> {
		let (outcome, detail) = match Self::evaluate_single_response_guard(
			guard,
			resp,
			http_headers,
			client,
			context,
		)
		.await
		{
			Err(e) if !streaming && guard.failure_mode() == FailureMode::FailOpen => {
				tracing::warn!("response guard error, failing open: {e}");
				(GuardrailOutcome::FailOpen, None)
			},
			result => result?,
		};

		if streaming && matches!(outcome, GuardrailOutcome::Masked(_)) {
			// Streaming cannot apply masking; do not report this as a passed check.
			return Ok((GuardrailAction::Allow, None));
		}

		let (action, rejection) = Self::apply_response_guard_outcome(outcome, &guard.rejection, resp)?;
		record_guardrail(
			guardrail_log,
			GuardrailPhase::Response,
			guard.kind.name(),
			action,
			detail,
		);
		Ok((action, rejection))
	}

	async fn evaluate_single_response_guard(
		guard: &ResponseGuard,
		resp: &mut dyn ResponseType,
		http_headers: &HeaderMap,
		client: &PolicyClient,
		context: webhook::EvaluationContext<'_>,
	) -> anyhow::Result<(GuardrailOutcome<ResponseGuardMutation>, Option<GuardDetail>)> {
		match &guard.kind {
			ResponseGuardKind::Regex(rg) => Ok((
				Self::evaluate_regex_response(resp, rg, &guard.rejection, &guard.scope),
				None,
			)),
			ResponseGuardKind::Webhook(wh) => {
				Self::evaluate_webhook_response(resp, http_headers, client, wh, context).await
			},
			ResponseGuardKind::BedrockGuardrails(bg) => {
				Self::evaluate_bedrock_guardrails_response(
					resp,
					None,
					client,
					bg,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
			ResponseGuardKind::GoogleModelArmor(gma) => {
				Self::evaluate_google_model_armor_response(
					resp,
					None,
					client,
					gma,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
			ResponseGuardKind::AzureContentSafety(acs) => {
				Self::evaluate_azure_content_safety_response(
					resp,
					None,
					client,
					acs,
					&guard.rejection,
					&guard.scope,
				)
				.await
			},
		}
	}
}

enum RegexResult {
	Mask(String),
	Reject,
	Audit,
}

struct MaskMatch {
	range: std::ops::Range<usize>,
	rule: usize,
}

/// Overlapping matches become one placeholder named after the longest, so nothing matched leaks.
fn mask_matches(content: &str, mut matches: Vec<MaskMatch>, replacements: &[String]) -> String {
	matches.sort_unstable_by_key(|m| (m.range.start, m.rule));
	let mut masked = String::with_capacity(content.len());
	let mut copied = 0;
	let mut matches = matches.into_iter().peekable();
	while let Some(mut longest) = matches.next() {
		let start = longest.range.start;
		let mut end = longest.range.end;
		while let Some(next) = matches.next_if(|next| next.range.start < end) {
			end = end.max(next.range.end);
			if next.range.len() > longest.range.len() {
				longest = next;
			}
		}
		masked.push_str(&content[copied..start]);
		masked.push_str(&replacements[longest.rule]);
		copied = end;
	}
	masked.push_str(&content[copied..]);
	masked
}

#[apply(schema!)]
pub struct RequestGuard {
	/// Response returned when the request is rejected.
	#[serde(default)]
	pub rejection: RequestRejection,
	/// Which parts of the request this guard inspects.
	#[serde(
		default = "default_content_scope",
		deserialize_with = "de_content_scope"
	)]
	#[cfg_attr(feature = "schema", schemars(length(min = 1)))]
	pub scope: Vec<ContentScope>,
	/// Guardrail provider or rule set to apply.
	#[serde(flatten)]
	pub kind: RequestGuardKind,
}

pub fn default_content_scope() -> Vec<ContentScope> {
	vec![
		ContentScope::SystemPrompt,
		ContentScope::Messages,
		ContentScope::ToolOutput,
	]
}

// disallow explicitly empty scope (effectively disables the guard)
fn de_content_scope<'de, D: serde::Deserializer<'de>>(
	deserializer: D,
) -> Result<Vec<ContentScope>, D::Error> {
	let scope = <Vec<ContentScope> as serde::Deserialize>::deserialize(deserializer)?;
	if scope.is_empty() {
		return Err(serde::de::Error::custom(
			"scope must not be empty; omit it to use the default (systemPrompt + messages + toolOutput)",
		));
	}
	Ok(scope)
}

impl RequestGuard {
	/// Webhooks always inspect systemPrompt + messages; reject any other explicit scope rather than
	/// silently ignore it. The (omitted) default scope is accepted as well.
	pub(crate) fn validate_scope(&self) -> Result<(), String> {
		if !matches!(self.kind, RequestGuardKind::Webhook(_)) {
			return Ok(());
		}
		let is = |want: &[ContentScope]| {
			self.scope.len() == want.len() && want.iter().all(|s| self.scope.contains(s))
		};
		if is(&default_content_scope()) || is(&[ContentScope::SystemPrompt, ContentScope::Messages]) {
			return Ok(());
		}
		Err(
			"scope: webhook guards do not support scope; they always inspect systemPrompt + messages"
				.into(),
		)
	}

	/// Returns the configured failure mode, defaulting to `FailClosed`.
	fn failure_mode(&self) -> FailureMode {
		match &self.kind {
			RequestGuardKind::Webhook(wh) => wh.failure_mode,
			RequestGuardKind::OpenAIModeration(m) => m.failure_mode,
			RequestGuardKind::BedrockGuardrails(bg) => bg.failure_mode,
			RequestGuardKind::GoogleModelArmor(gma) => gma.failure_mode,
			RequestGuardKind::AzureContentSafety(acs) => acs.failure_mode,
			_ => FailureMode::FailClosed,
		}
	}
}

#[apply(schema!)]
pub enum RequestGuardKind {
	/// Apply regex-based masking or rejection rules.
	Regex(RegexRules),
	/// Call a webhook to evaluate the prompt.
	Webhook(Webhook),
	/// Use OpenAI moderation to evaluate the prompt.
	OpenAIModeration(Moderation),
	/// Use AWS Bedrock Guardrails to evaluate the prompt.
	BedrockGuardrails(BedrockGuardrails),
	/// Use Google Model Armor to evaluate the prompt.
	GoogleModelArmor(GoogleModelArmor),
	/// Use Azure Content Safety to evaluate the prompt.
	AzureContentSafety(AzureContentSafety),
}

impl RequestGuardKind {
	fn name(&self) -> &'static str {
		match self {
			RequestGuardKind::Regex(_) => "regex",
			RequestGuardKind::Webhook(_) => "webhook",
			RequestGuardKind::OpenAIModeration(_) => "openAIModeration",
			RequestGuardKind::BedrockGuardrails(_) => "bedrockGuardrails",
			RequestGuardKind::GoogleModelArmor(_) => "googleModelArmor",
			RequestGuardKind::AzureContentSafety(_) => "azureContentSafety",
		}
	}

	fn validate(&self) -> Result<(), String> {
		if let RequestGuardKind::AzureContentSafety(acs) = self {
			if acs.analyze_text.is_none() && acs.detect_jailbreak.is_none() {
				return Err(
					"azureContentSafety: at least one of analyzeText or detectJailbreak must be set".into(),
				);
			}
			if let Some(at) = &acs.analyze_text {
				at.validate()?;
			}
		}
		Ok(())
	}
}

#[apply(schema!)]
pub struct RegexRules {
	/// Action to take when a regex rule matches.
	#[serde(default)]
	pub action: Action,
	/// Regex or built-in patterns to evaluate.
	pub rules: Arc<Vec<RegexRule>>,
}

#[apply(schema!)]
#[serde(untagged)]
pub enum RegexRule {
	/// Use a built-in sensitive data pattern.
	Builtin {
		/// Built-in pattern name.
		builtin: Builtin,
	},
	/// Use a custom regular expression.
	Regex {
		/// Regular expression pattern to evaluate.
		#[serde(with = "serde_regex")]
		#[cfg_attr(feature = "schema", schemars(with = "String"))]
		pattern: regex::Regex,
	},
}

impl RequestRejection {
	pub fn as_response(&self) -> Response {
		let mut response = ::http::response::Builder::new()
			.status(self.status)
			.body(http::Body::from(self.body.clone()))
			.expect("static request should succeed");

		// Apply header modifications if present
		if let Some(ref headers) = self.headers
			&& let Err(e) = headers.apply(response.headers_mut())
		{
			warn!("Failed to apply rejection response headers: {}", e);
		}

		response
	}
}

#[apply(schema!)]
pub enum Builtin {
	/// U.S. Social Security number pattern.
	#[serde(rename = "ssn")]
	Ssn,
	/// Credit card number pattern.
	CreditCard,
	/// Phone number pattern.
	PhoneNumber,
	/// Email address pattern.
	Email,
	/// Canadian Social Insurance Number pattern.
	CaSin,
	/// URL pattern, with a scheme or a www prefix.
	Url,
}

#[apply(schema!)]
pub struct Rule<T> {
	action: Action,
	rule: T,
}

/// Defines how the proxy behaves when a guardrail provider is unreachable or
/// returns an error.
///
/// Defaults to `failClosed`. When failing closed, the error is propagated and
/// the LLM request is rejected. When failing open, the request is allowed
/// through despite the provider failure.
#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "WebhookFailureMode"))]
#[derive(Default, Copy, PartialEq, Eq)]
pub enum FailureMode {
	/// Reject the request when the guardrail provider is unavailable (default).
	#[default]
	#[serde(rename = "failClosed")]
	FailClosed,
	/// Allow the request through when the guardrail provider is unavailable.
	#[serde(rename = "failOpen")]
	FailOpen,
}

#[apply(schema!)]
pub struct Webhook {
	/// Backend that receives guardrail webhook requests, and the backend policies
	/// (such as `backendTLS`) used when connecting to it. A `host` with an
	/// `https://` scheme enables TLS with system roots automatically.
	pub target: RetryableBackend,
	/// Headers to set on the webhook request, computed from CEL expressions.
	/// Keys may be header names or the `:path`, `:method`, and `:authority` pseudo-headers;
	/// setting `:path` replaces the default `/request` / `/response` path.
	/// Expressions are evaluated against the original incoming request (like the
	/// `transformation` policy), so `request.*` and `jwt.*` refer to the client's request.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[serde_as(as = "serde_with::Map<_, _>")]
	pub headers: Vec<(HeaderOrPseudo, Arc<cel::Expression>)>,
	/// Incoming request headers to forward to the webhook.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub forward_header_matches: Vec<HeaderMatch>,
	/// Behavior when the webhook is unreachable or returns an error.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub failure_mode: FailureMode,
	/// Whether to enforce the webhook's verdict or only observe it.
	/// Defaults to `reject` (enforce).
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub action: RejectAuditAction,
}

#[apply(schema!)]
pub struct Moderation {
	/// Behavior when the provider is unreachable or returns an error.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub failure_mode: FailureMode,
	/// Moderation model to use. Defaults to `omni-moderation-latest`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub model: Option<Strng>,
	/// Whether to reject flagged content or only observe it.
	/// Defaults to `reject` (enforce).
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub action: RejectAuditAction,
	/// Backend policies used when calling the moderation provider.
	#[serde(
		default,
		skip_serializing_if = "crate::types::agent::RetryableBackendPolicies::is_empty"
	)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::CalloutLocalBackendPolicies>")
	)]
	pub policies: crate::types::agent::RetryableBackendPolicies,
}

/// Configuration for AWS Bedrock Guardrails integration.
#[apply(schema!)]
pub struct BedrockGuardrails {
	/// Behavior when the provider is unreachable or returns an error.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub failure_mode: FailureMode,
	/// The unique identifier of the guardrail
	pub guardrail_identifier: Strng,
	/// The version of the guardrail
	pub guardrail_version: Strng,
	/// AWS region where the guardrail is deployed
	pub region: Strng,
	/// Whether to enforce the guardrail's verdict or only observe it.
	///
	/// `reject` (the default) enforces the guardrail: a `BLOCKED` assessment
	/// rejects the request/response and an `ANONYMIZED` assessment masks the
	/// matched content, exactly as before.
	///
	/// `audit` records successful assessments without enforcing their verdict.
	/// `audit` guarantees non-enforcement gateway-side even when the AWS resource
	/// is configured to `BLOCK`/`ANONYMIZE`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub action: RejectAuditAction,
	/// Backend policies for AWS authentication (optional, defaults to implicit AWS auth)
	#[serde(
		default,
		skip_serializing_if = "crate::types::agent::RetryableBackendPolicies::is_empty"
	)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::CalloutLocalBackendPolicies>")
	)]
	pub policies: crate::types::agent::RetryableBackendPolicies,
}

/// Configuration for Google Cloud Model Armor integration.
#[apply(schema!)]
pub struct GoogleModelArmor {
	/// Behavior when the provider is unreachable or returns an error.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub failure_mode: FailureMode,
	/// The template ID for the Model Armor configuration
	pub template_id: Strng,
	/// The GCP project ID
	pub project_id: Strng,
	/// The GCP region (default: us-central1)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub location: Option<Strng>,
	/// Whether to reject flagged content or only observe it.
	/// Defaults to `reject` (enforce).
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub action: RejectAuditAction,
	/// Backend policies for GCP authentication (optional, defaults to implicit GCP auth)
	#[serde(
		default,
		skip_serializing_if = "crate::types::agent::RetryableBackendPolicies::is_empty"
	)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::CalloutLocalBackendPolicies>")
	)]
	pub policies: crate::types::agent::RetryableBackendPolicies,
}

/// Configuration for Azure Content Safety integration.
///
/// Uses the Azure AI Content Safety APIs to detect harmful content
/// and jailbreak attempts. The endpoint and authentication are shared
/// across all enabled features.
#[apply(schema!)]
pub struct AzureContentSafety {
	/// Behavior when the provider is unreachable or returns an error.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub failure_mode: FailureMode,
	/// The Azure Content Safety endpoint hostname (e.g., "<resource-name>.cognitiveservices.azure.com")
	pub endpoint: Strng,
	/// Whether to reject flagged content or only observe it.
	/// Defaults to `reject` (enforce).
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub action: RejectAuditAction,
	/// Backend policies for Azure authentication (optional, defaults to implicit Azure auth).
	/// Key auth without a location uses the `Ocp-Apim-Subscription-Key` header.
	#[serde(
		default,
		skip_serializing_if = "crate::types::agent::RetryableBackendPolicies::is_empty"
	)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<crate::types::local::CalloutLocalBackendPolicies>")
	)]
	pub policies: crate::types::agent::RetryableBackendPolicies,
	/// Cached implicit Azure auth credential, shared across requests.
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub cached_azure_auth: crate::http::auth::AzureAuth,
	/// Analyze Text configuration for detecting harmful content categories
	/// (Hate, SelfHarm, Sexual, Violence) and blocklist matches.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub analyze_text: Option<AnalyzeTextConfig>,
	/// Detect Text Jailbreak configuration for detecting jailbreak attempts.
	/// Only applicable to request guards.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub detect_jailbreak: Option<DetectJailbreakConfig>,
}

/// Per-category severity thresholds. Only listed categories are checked;
/// omitted categories are never blocked. Mutually exclusive with `severityThreshold`.
#[apply(schema!)]
#[derive(Default)]
pub struct CategoryThresholds {
	/// Hate category threshold. Content at or above this level is blocked.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub hate: Option<i32>,
	/// SelfHarm category threshold. Content at or above this level is blocked.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub self_harm: Option<i32>,
	/// Sexual category threshold. Content at or above this level is blocked.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sexual: Option<i32>,
	/// Violence category threshold. Content at or above this level is blocked.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub violence: Option<i32>,
}

impl CategoryThresholds {
	/// Threshold for an API category name ("Hate", "SelfHarm", "Sexual", "Violence"); None = off.
	pub fn threshold_for(&self, category: &str) -> Option<i32> {
		match category {
			"Hate" => self.hate,
			"SelfHarm" => self.self_harm,
			"Sexual" => self.sexual,
			"Violence" => self.violence,
			_ => None,
		}
	}

	/// Configured categories, for the analyze request `categories` field.
	pub fn configured_categories(&self) -> Vec<azure_content_safety::TextCategory> {
		let mut categories = Vec::new();
		if self.hate.is_some() {
			categories.push(azure_content_safety::TextCategory::Hate);
		}
		if self.self_harm.is_some() {
			categories.push(azure_content_safety::TextCategory::SelfHarm);
		}
		if self.sexual.is_some() {
			categories.push(azure_content_safety::TextCategory::Sexual);
		}
		if self.violence.is_some() {
			categories.push(azure_content_safety::TextCategory::Violence);
		}
		categories
	}
}

/// Configuration for the Analyze Text API.
#[apply(schema!)]
pub struct AnalyzeTextConfig {
	/// Severity threshold (0-6 for FourSeverityLevels). Content at or above this level is blocked. Default: 2.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub severity_threshold: Option<i32>,
	/// Per-category thresholds; omitted categories are never blocked.
	/// Mutually exclusive with `severityThreshold`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub category_thresholds: Option<CategoryThresholds>,
	/// API version to use (default: "2024-09-01")
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub api_version: Option<Strng>,
	/// Blocklist names to check against
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub blocklist_names: Option<Vec<String>>,
	/// When true, further analysis stops if a blocklist is hit
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub halt_on_blocklist_hit: Option<bool>,
}

impl AnalyzeTextConfig {
	pub(crate) fn validate(&self) -> Result<(), String> {
		if self.severity_threshold.is_some() && self.category_thresholds.is_some() {
			return Err("'severityThreshold' and 'categoryThresholds' are mutually exclusive".into());
		}
		Ok(())
	}
}

/// Configuration for the Detect Jailbreak API.
#[apply(schema!)]
pub struct DetectJailbreakConfig {
	/// API version to use (default: "2024-02-15-preview")
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub api_version: Option<Strng>,
}

#[apply(schema!)]
#[derive(Default)]
pub enum Action {
	/// Replace matching content with masked text.
	#[default]
	Mask,
	/// Reject the request or response when content matches.
	Reject,
	/// Observe mode: record what the guard would have done (metrics + structured
	/// log) but never block or mask — the content always passes through.
	Audit,
}

/// Action for guards that cannot mask (only reject or observe). Bedrock,
/// webhook, OpenAI moderation, Google Model Armor, and Azure Content Safety
/// decide *what* they flag; the gateway only chooses whether to enforce that
/// verdict or merely record it.
#[apply(schema!)]
#[derive(Default, Copy, PartialEq, Eq)]
pub enum RejectAuditAction {
	/// Enforce the guard's native verdict (block, or — for Bedrock — anonymize).
	/// This is the default and preserves the enforcing behavior.
	#[default]
	Reject,
	/// Observe mode: invoke the guard and record its verdict (metrics +
	/// structured log) but never block or mask — the content always passes
	/// through.
	Audit,
}

#[apply(schema!)]
pub struct RequestRejection {
	/// Response body returned when content is rejected.
	#[serde(
		default = "default_body",
		serialize_with = "ser_string_or_bytes",
		deserialize_with = "de_string_or_bytes"
	)]
	pub body: Bytes,
	/// HTTP status code returned when content is rejected.
	#[serde(default = "default_code", with = "http_serde::status_code")]
	#[cfg_attr(feature = "schema", schemars(with = "std::num::NonZeroU16"))]
	pub status: StatusCode,
	/// Headers to add, set, or remove from the rejection response.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub headers: Option<HeaderModifier>,
}

impl Default for RequestRejection {
	fn default() -> Self {
		Self {
			body: default_body(),
			status: default_code(),
			headers: None,
		}
	}
}

#[apply(schema!)]
pub struct ResponseGuard {
	/// Response returned when the LLM response is rejected.
	#[serde(default)]
	pub rejection: RequestRejection,
	/// Which parts of the response this guard inspects.
	#[serde(
		default = "default_response_scope",
		deserialize_with = "de_response_scope"
	)]
	#[cfg_attr(feature = "schema", schemars(length(min = 1)))]
	pub scope: Vec<ContentScope>,
	/// Guardrail provider or rule set to apply.
	#[serde(flatten)]
	pub kind: ResponseGuardKind,
}

pub fn default_response_scope() -> Vec<ContentScope> {
	vec![ContentScope::Messages]
}

// disallow explicitly empty scope (effectively disables the guard)
fn de_response_scope<'de, D: serde::Deserializer<'de>>(
	deserializer: D,
) -> Result<Vec<ContentScope>, D::Error> {
	let scope = <Vec<ContentScope> as serde::Deserialize>::deserialize(deserializer)?;
	if scope.is_empty() {
		return Err(serde::de::Error::custom(
			"scope must not be empty; omit it to use the default (messages)",
		));
	}
	Ok(scope)
}

impl ResponseGuard {
	/// Webhooks always inspect messages; other guards walk scoped response text.
	pub(crate) fn validate_scope(&self) -> Result<(), String> {
		if !matches!(self.kind, ResponseGuardKind::Webhook(_)) || self.scope == default_response_scope()
		{
			return Ok(());
		}
		Err(
			"scope: webhook response guards do not support a non-default scope; they always inspect messages"
				.into(),
		)
	}

	fn failure_mode(&self) -> FailureMode {
		match &self.kind {
			ResponseGuardKind::Webhook(wh) => wh.failure_mode,
			ResponseGuardKind::BedrockGuardrails(bg) => bg.failure_mode,
			ResponseGuardKind::GoogleModelArmor(gma) => gma.failure_mode,
			ResponseGuardKind::AzureContentSafety(acs) => acs.failure_mode,
			_ => FailureMode::FailClosed,
		}
	}
}

#[apply(schema!)]
pub enum ResponseGuardKind {
	/// Apply regex-based masking or rejection rules.
	Regex(RegexRules),
	/// Call a webhook to evaluate the response.
	Webhook(Webhook),
	/// Use AWS Bedrock Guardrails to evaluate the response.
	BedrockGuardrails(BedrockGuardrails),
	/// Use Google Model Armor to evaluate the response.
	GoogleModelArmor(GoogleModelArmor),
	/// Use Azure Content Safety to evaluate the response.
	AzureContentSafety(AzureContentSafety),
}

impl ResponseGuardKind {
	fn name(&self) -> &'static str {
		match self {
			ResponseGuardKind::Regex(_) => "regex",
			ResponseGuardKind::Webhook(_) => "webhook",
			ResponseGuardKind::BedrockGuardrails(_) => "bedrockGuardrails",
			ResponseGuardKind::GoogleModelArmor(_) => "googleModelArmor",
			ResponseGuardKind::AzureContentSafety(_) => "azureContentSafety",
		}
	}

	fn validate(&self) -> Result<(), String> {
		if let ResponseGuardKind::AzureContentSafety(acs) = self {
			// detectJailbreak is request-only, so a response guard needs analyzeText.
			if acs.detect_jailbreak.is_some() {
				return Err(
					"azureContentSafety.detectJailbreak is only supported on request guards".into(),
				);
			}
			let Some(at) = &acs.analyze_text else {
				return Err("azureContentSafety: analyzeText must be set on response guards".into());
			};
			at.validate()?;
		}
		Ok(())
	}
}

fn default_code() -> StatusCode {
	StatusCode::FORBIDDEN
}

fn default_body() -> Bytes {
	Bytes::from_static(b"The request was rejected due to inappropriate content")
}

#[test]
fn test_prompt_caching_policy_deserialization() {
	use serde_json::json;

	let json = json!({
		"promptCaching": {
			"cacheSystem": true,
			"cacheMessages": true,
			"cacheTools": false,
			"minTokens": 1024
		}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();
	let caching = policy.prompt_caching.unwrap();

	assert!(caching.cache_system);
	assert!(caching.cache_messages);
	assert!(!caching.cache_tools);
	assert_eq!(caching.min_tokens, Some(1024));
}

#[test]
fn test_prompt_caching_policy_defaults() {
	use serde_json::json;

	// Empty config should have system and messages enabled by default
	let json = json!({
		"promptCaching": {}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();
	let caching = policy.prompt_caching.unwrap();

	assert!(caching.cache_system); // Default: true
	assert!(caching.cache_messages); // Default: true
	assert!(!caching.cache_tools); // Default: false
	assert_eq!(caching.min_tokens, Some(1024)); // Default: 1024
}

#[test]
fn test_policy_without_prompt_caching_field() {
	use serde_json::json;

	let json = json!({
		"modelAliases": {
			"gpt-4": "anthropic.claude-3-sonnet-20240229-v1:0"
		}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();

	// prompt_caching should be None when not specified
	assert!(policy.prompt_caching.is_none());
}

#[test]
fn test_prompt_caching_explicit_disable() {
	use serde_json::json;

	// Explicitly disable caching
	let json = json!({ "promptCaching": null });

	let policy: Policy = serde_json::from_value(json).unwrap();

	// Should be None when explicitly set to null
	assert!(policy.prompt_caching.is_none());
}

#[test]
fn test_resolve_route() {
	let mut routes = SortedRoutes::default();
	routes.insert(
		strng::literal!("/completions"),
		crate::llm::RouteType::Completions,
	);
	routes.insert(
		strng::literal!("/v1/messages"),
		crate::llm::RouteType::Messages,
	);
	routes.insert(strng::literal!("*"), crate::llm::RouteType::Passthrough);

	let policy = Policy {
		routes,
		..Default::default()
	};

	// Suffix matching
	assert_eq!(
		policy.resolve_route("/v1/chat/completions"),
		crate::llm::RouteType::Completions
	);
	assert_eq!(
		policy.resolve_route("/api/completions"),
		crate::llm::RouteType::Completions
	);
	// Exact suffix match
	assert_eq!(
		policy.resolve_route("/v1/messages"),
		crate::llm::RouteType::Messages
	);
	// Wildcard fallback
	assert_eq!(
		policy.resolve_route("/v1/models"),
		crate::llm::RouteType::Passthrough
	);
	// Empty routes defaults to Completions
	assert_eq!(
		Policy::default().resolve_route("/any/path"),
		crate::llm::RouteType::Completions
	);
}

#[test]
fn test_model_alias_wildcard_resolution() {
	let mut policy = Policy {
		model_aliases: HashMap::from([
			(strng::new("gpt-4"), strng::new("exact-target")),
			(
				strng::new("claude-haiku-3.5-*"),
				strng::new("haiku-3.5-target"),
			),
			(strng::new("claude-haiku-*"), strng::new("haiku-target")),
			(strng::new("*-sonnet-*"), strng::new("sonnet-target")),
		]),
		..Default::default()
	};

	policy.compile_model_alias_patterns();

	// Exact match takes precedence over wildcards
	assert_eq!(
		policy.resolve_model_alias("gpt-4"),
		Some(&strng::new("exact-target"))
	);

	// Longer patterns are more specific (checked first)
	assert_eq!(
		policy.resolve_model_alias("claude-haiku-3.5-v1"),
		Some(&strng::new("haiku-3.5-target")) // Matches "claude-haiku-3.5-*" not "claude-haiku-*"
	);
	assert_eq!(
		policy.resolve_model_alias("claude-haiku-v1"),
		Some(&strng::new("haiku-target")) // Only matches "claude-haiku-*"
	);
	assert_eq!(
		policy.resolve_model_alias("other-sonnet-model"),
		Some(&strng::new("sonnet-target")) // Matches "*-sonnet-*"
	);

	// No match returns None
	assert_eq!(policy.resolve_model_alias("unmatched-model"), None);
}

#[test]
fn test_model_alias_pattern_validation() {
	// Pattern must contain wildcard
	assert!(ModelAliasPattern::from_wildcard("no-wildcards").is_err());

	// Special characters are escaped (dot is literal, not regex wildcard)
	let pattern = ModelAliasPattern::from_wildcard("test.*").unwrap();
	assert!(pattern.matches("test.v1"));
	assert!(!pattern.matches("testXv1")); // X doesn't match literal dot
}

#[test]
fn test_unmarshal_request_with_transformation_policy() {
	use serde_json::json;

	let policy = Policy {
		transformations: Some(
			[
				(
					"max_tokens".to_string(),
					Arc::new(cel::Expression::new_strict("min(llmRequest.max_tokens, 50)").unwrap()),
				),
				(
					"model".to_string(),
					Arc::new(
						cel::Expression::new_strict(
							r#"
				llmRequest.model.split("/").with(m,
					m.size() == 2 ? m[1] : m[0]
				)"#,
						)
						.unwrap(),
					),
				),
			]
			.into_iter()
			.collect(),
		),
		..Default::default()
	};

	let input = Bytes::from_static(br#"{"model":"provider/model","max_tokens":999}"#);
	let crate::llm::types::detect::Request::Json(out) = policy
		.unmarshal_request(&input, &mut None)
		.expect("request should unmarshal")
	else {
		panic!("expected json request");
	};

	assert_eq!(out.get("model"), Some(&json!("model")));
	assert_eq!(out.get("max_tokens"), Some(&json!(50)));
}

#[cfg(test)]
#[rstest::rstest]
#[case::single_email(
  vec![RegexRule::Builtin { builtin: Builtin::Email }],
	"contact john.doe@example.com now",
	"contact <EMAIL_ADDRESS> now",
)]
#[case::multiple_emails(
  vec![RegexRule::Builtin { builtin: Builtin::Email }],
	"contact john@example.com or jane@other.com for help",
	"contact <EMAIL_ADDRESS> or <EMAIL_ADDRESS> for help",
)]
#[case::ssn_in_sentence(
  vec![RegexRule::Builtin { builtin: Builtin::Ssn }],
	"My ssn is 123-45-6789 ok",
	"My ssn is <SSN> ok",
)]
#[case::builtin_credit_card_and_regex(
  vec![
    RegexRule::Builtin { builtin: Builtin::CreditCard },
    RegexRule::Regex { pattern: regex::Regex::new(r"\d{2}").unwrap() },
  ],
	"Card number: 4111-1111-1111-1111 or id:12-34",
	"Card number: <CREDIT_CARD> or id:<masked>-<masked>",
)]
#[case::ca_sin_trailing_period(
  vec![RegexRule::Builtin { builtin: Builtin::CaSin }],
	"My SIN is 046 454 286.",
	"My SIN is <CA_SIN>.",
)]
#[case::card_not_phone(
  vec![
    RegexRule::Builtin { builtin: Builtin::PhoneNumber },
    RegexRule::Builtin { builtin: Builtin::CreditCard },
  ],
	"card 4111 1111 1111 1111 ok",
	"card <CREDIT_CARD> ok",
)]
#[case::earlier_rule_inside_later_match(
  vec![
    RegexRule::Builtin { builtin: Builtin::PhoneNumber },
    RegexRule::Builtin { builtin: Builtin::Email },
  ],
	"mail john.4155552671@example.com now",
	"mail <EMAIL_ADDRESS> now",
)]
#[case::earlier_regex_inside_later_match(
  vec![
    RegexRule::Regex { pattern: regex::Regex::new(r"\d{4}").unwrap() },
    RegexRule::Builtin { builtin: Builtin::CreditCard },
  ],
	"card 4111-1111-1111-1111 ok",
	"card <CREDIT_CARD> ok",
)]
#[case::later_regex_does_not_match_placeholder(
  vec![
    RegexRule::Builtin { builtin: Builtin::Email },
    RegexRule::Regex { pattern: regex::Regex::new("ADDRESS").unwrap() },
  ],
	"mail john@example.com now",
	"mail <EMAIL_ADDRESS> now",
)]
#[case::partial_overlap_masked_as_longest(
  vec![
    RegexRule::Regex { pattern: regex::Regex::new(r"example\.com/secret").unwrap() },
    RegexRule::Builtin { builtin: Builtin::Email },
  ],
	"mail john@example.com/secret now",
	"mail <masked> now",
)]
#[case::same_span_first_rule_wins(
  vec![
    RegexRule::Builtin { builtin: Builtin::CaSin },
    RegexRule::Builtin { builtin: Builtin::Ssn },
  ],
	"id 046454286 ok",
	"id <CA_SIN> ok",
)]
#[case::adjacent_matches_stay_separate(
  vec![RegexRule::Regex { pattern: regex::Regex::new(r"\d{2}").unwrap() }],
	"id:1234",
	"id:<masked><masked>",
)]
#[case::multibyte_text(
  vec![
    RegexRule::Builtin { builtin: Builtin::PhoneNumber },
    RegexRule::Builtin { builtin: Builtin::Email },
  ],
	"mail jöhn.4155552671@example.com ñow",
	"mail jö<EMAIL_ADDRESS> ñow",
)]
#[case::chained_overlaps_masked_as_one(
  vec![
    RegexRule::Regex { pattern: regex::Regex::new("abc").unwrap() },
    RegexRule::Regex { pattern: regex::Regex::new("cdef").unwrap() },
    RegexRule::Regex { pattern: regex::Regex::new("fgh").unwrap() },
  ],
	"é abcdefgh é",
	"é <masked> é",
)]
#[case::phone_in_parens(
  vec![RegexRule::Builtin { builtin: Builtin::PhoneNumber }],
	"Call (415-555-2671)",
	"Call (<PHONE_NUMBER>)",
)]
#[case::url_with_query(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"https://example.com?token=abc",
	"<URL>",
)]
#[case::url_with_credentials(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"https://user:pass@example.com/x",
	"<URL>",
)]
#[case::url_localhost(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"http://localhost:8080/admin",
	"<URL>",
)]
#[case::url_in_json(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	r#"{"url": "https://example.com/a"}"#,
	r#"{"url": "<URL>"}"#,
)]
#[case::url_markdown(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"`https://example.com/a` and **https://example.com/b**",
	"`<URL>` and **<URL>**",
)]
#[case::url_trailing_period(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"See https://example.com/docs.",
	"See <URL>.",
)]
#[case::url_in_parens(
  vec![RegexRule::Builtin { builtin: Builtin::Url }],
	"(see https://example.com/a)",
	"(see <URL>)",
)]
#[case::phone_inside_url(
  vec![
    RegexRule::Builtin { builtin: Builtin::PhoneNumber },
    RegexRule::Builtin { builtin: Builtin::Url },
  ],
	"see https://example.com/u/4155552671/profile ok",
	"see <URL> ok",
)]
fn test_apply_prompt_guard_regex_mask(
	#[case] rules: Vec<RegexRule>,
	#[case] input: &str,
	#[case] expected: &str,
) {
	let result = Policy::apply_prompt_guard_regex(
		input,
		&RegexRules {
			action: Action::Mask,
			rules: rules.into(),
		},
		GuardrailPhase::Request,
	);
	match result {
		Some(RegexResult::Mask(masked)) => assert_eq!(masked, expected),
		_ => panic!("expected masked result"),
	}
}

#[cfg(test)]
#[rstest::rstest]
#[case::ssn_decimal(
	vec![RegexRule::Builtin { builtin: Builtin::Ssn }],
	"x 1.536904413",
)]
#[case::ca_sin_decimal(
	vec![RegexRule::Builtin { builtin: Builtin::CaSin }],
	"The coefficient is -0.000088782.",
)]
#[case::ca_sin_decimal_luhn_valid(
	vec![RegexRule::Builtin { builtin: Builtin::CaSin }],
	"value 1.046454286",
)]
#[case::phone_date(
	vec![RegexRule::Builtin { builtin: Builtin::PhoneNumber }],
	"Report due on 2028-05-05.",
)]
#[case::phone_date_in_filename(
	vec![RegexRule::Builtin { builtin: Builtin::PhoneNumber }],
	"backup-2028-05-05-full.tar",
)]
#[case::phone_card_shaped(
	vec![RegexRule::Builtin { builtin: Builtin::PhoneNumber }],
	"ref 4111 1111 1111 1112",
)]
fn test_apply_prompt_guard_regex_no_match(#[case] rules: Vec<RegexRule>, #[case] input: &str) {
	let result = Policy::apply_prompt_guard_regex(
		input,
		&RegexRules {
			action: Action::Mask,
			rules,
		},
		GuardrailPhase::Request,
	);
	assert!(result.is_none());
}

#[cfg(test)]
#[rstest::rstest]
#[case::regex(vec![RegexRule::Regex { pattern: regex::Regex::new(r"\d{2}").unwrap() }], "id:12")]
#[case::builtin(vec![RegexRule::Builtin { builtin: Builtin::Email }], "contact john.doe@example.com")]
fn test_apply_prompt_guard_regex_reject(#[case] rules: Vec<RegexRule>, #[case] input: &str) {
	let result = Policy::apply_prompt_guard_regex(
		input,
		&RegexRules {
			action: Action::Reject,
			rules: rules.into(),
		},
		GuardrailPhase::Request,
	);
	assert!(matches!(result, Some(RegexResult::Reject)));
}
