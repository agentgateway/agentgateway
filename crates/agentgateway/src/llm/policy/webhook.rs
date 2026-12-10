use ::http::header::CONTENT_TYPE;
use ::http::{HeaderMap, HeaderValue, header};
pub use agent_llm::webhook::{Message, ResponseChoice};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::cel::RequestSnapshot;
use crate::http::{HeaderOrPseudoValue, RequestOrResponse};
use crate::llm::policy::{Webhook, prepare_guardrail_request};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::*;

const REQUEST_PATH: &str = "request";
const RESPONSE_PATH: &str = "response";

#[derive(Clone, Copy)]
pub(super) struct EvaluationContext<'a> {
	request: Option<&'a RequestSnapshot>,
	llm_request: Option<&'a serde_json::Value>,
	llm: Option<&'a cel::LLMContext>,
}

impl<'a> EvaluationContext<'a> {
	pub(super) fn new(
		request: Option<&'a RequestSnapshot>,
		llm_request: Option<&'a serde_json::Value>,
	) -> Self {
		Self {
			request,
			llm_request,
			llm: None,
		}
	}

	pub(super) fn response(
		request: Option<&'a RequestSnapshot>,
		llm: Option<&'a cel::LLMContext>,
	) -> Self {
		Self {
			request,
			llm_request: None,
			llm,
		}
	}

	fn executor(self) -> cel::Executor<'a> {
		let mut executor = match self.llm_request {
			Some(llm_request) => cel::Executor::new_llm(self.request, llm_request),
			None => cel::Executor::new_request_snapshot(self.request),
		};
		if let Some(llm) = self.llm {
			executor.llm = cel::LLMView::Context(llm);
		}
		executor
	}
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GuardrailsPromptRequest {
	/// body contains the object which is a list of the Message JSON objects from the prompts in the request
	pub body: PromptMessages,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GuardrailsPromptResponse {
	/// action is the action to be taken based on the request.
	/// The following actions are available on the response:
	/// - PassAction: No action is required.
	/// - MaskAction: Mask the response body.
	/// - RejectAction: Reject the request.
	pub action: RequestAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GuardrailsResponseRequest {
	/// body contains the object with a list of Choice that contains the response content from the LLM.
	pub body: ResponseChoices,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GuardrailsResponseResponse {
	/// action is the action to be taken based on the request.
	/// The following actions are available on the response:
	/// - PassAction: No action is required.
	/// - MaskAction: Mask the response body.
	/// - RejectAction: Reject the response.
	pub action: ResponseAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PromptMessages {
	/// List of prompt messages including role and content.
	pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ResponseChoices {
	/// list of possible independent responses from the LLM
	pub choices: Vec<ResponseChoice>,
}

// deny_unknown_fields keeps a malformed Mask or Reject action from falling through the
// untagged action enums and being treated as a pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct PassAction {
	/// reason is a human readable string that explains the reason for the action.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MaskAction {
	/// body contains the modified messages that masked out some of the original contents.
	/// When used in a GuardrailPromptResponse, this should be PromptMessages.
	/// When used in GuardrailResponseResponse, this should be ResponseChoices
	pub body: MaskActionBody,
	/// reason is a human readable string that explains the reason for the action.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RejectAction {
	/// body is the rejection message that will be used for HTTP error response body.
	pub body: String,
	/// status_code is the HTTP status code to be returned in the HTTP error response.
	pub status_code: u16,
	/// reason is a human readable string that explains the reason for the action.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
}

/// Enum for actions available in prompt responses
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, rename_all = "snake_case")]
pub enum RequestAction {
	Mask(MaskAction),
	Reject(RejectAction),
	Pass(PassAction),
}

/// Enum for actions available in response responses
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, rename_all = "snake_case")]
pub enum ResponseAction {
	Mask(MaskAction),
	Reject(RejectAction),
	Pass(PassAction),
}

/// Enum for MaskAction body that can be either PromptMessages or ResponseChoices
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaskActionBody {
	PromptMessages(PromptMessages),
	ResponseChoices(ResponseChoices),
}

fn build_request_for_request(
	webhook: &Webhook,
	context: EvaluationContext<'_>,
	http_headers: &HeaderMap,
	messages: Vec<Message>,
) -> anyhow::Result<::http::Request<Bytes>> {
	let body = GuardrailsPromptRequest {
		body: PromptMessages { messages },
	};
	build_request(&body, REQUEST_PATH, webhook, context, http_headers)
}

fn build_request_for_response(
	webhook: &Webhook,
	context: EvaluationContext<'_>,
	http_headers: &HeaderMap,
	choices: Vec<ResponseChoice>,
) -> anyhow::Result<::http::Request<Bytes>> {
	let body = GuardrailsResponseRequest {
		body: ResponseChoices { choices },
	};
	build_request(&body, RESPONSE_PATH, webhook, context, http_headers)
}

fn build_request<T: serde::Serialize>(
	body: &T,
	path: &str,
	webhook: &Webhook,
	context: EvaluationContext<'_>,
	http_headers: &HeaderMap,
) -> anyhow::Result<::http::Request<Bytes>> {
	let body_bytes = serde_json::to_vec(body)?;
	let mut rb = ::http::Request::builder()
		.uri(format!("/{path}"))
		.method(http::Method::POST);
	for (k, v) in http_headers {
		// TODO: this is configurable by users
		if k == header::CONTENT_LENGTH {
			// TODO: probably others
			continue;
		}
		rb = rb.header(k.clone(), v.clone());
	}
	let mut req = rb
		.header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
		.body(crate::http::Body::empty())?;
	apply_header_expressions(&mut req, webhook, context);
	Ok(req.map(|_| Bytes::from(body_bytes)))
}

/// Apply the configured CEL header expressions to the outgoing webhook request.
/// Setting the `:path` pseudo-header replaces the default `/request` / `/response` path.
///
/// Expressions are evaluated against the original incoming request (like the
/// `transformation` and `extAuthz` policies), so `request.*`, `jwt.*`, etc. refer to
/// the client's request, not the webhook request being built.
fn apply_header_expressions(
	req: &mut crate::http::Request,
	webhook: &Webhook,
	context: EvaluationContext<'_>,
) {
	if webhook.headers.is_empty() {
		return;
	}
	let exec = context.executor();
	for (k, expr) in &webhook.headers {
		if matches!(
			k,
			crate::http::HeaderOrPseudo::Scheme | crate::http::HeaderOrPseudo::Status
		) {
			debug!("unsupported webhook pseudo-header {k}; skipping");
			continue;
		}
		let v = match exec.eval(expr) {
			Ok(v) => Some(v),
			Err(e) => {
				debug!("webhook header expression for {k} failed: {e}");
				None
			},
		};
		let val = HeaderOrPseudoValue::from_cel_result(k, v);
		if val.is_none() {
			debug!("webhook header expression for {k} did not produce a value");
		}
		RequestOrResponse::Request(req).apply_header(
			k,
			val,
			http::HeaderMutationAction::OverwriteIfExistsOrAdd,
		);
	}
}

pub(super) async fn send_request(
	client: &PolicyClient,
	webhook: &Webhook,
	context: EvaluationContext<'_>,
	http_headers: &HeaderMap,
	messages: Vec<Message>,
) -> anyhow::Result<GuardrailsPromptResponse> {
	let whr = prepare_guardrail_request(
		client,
		build_request_for_request(webhook, context, http_headers, messages)?,
	);
	let client = client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Guardrail);
	let res = webhook.target.call(&client, whr).await?;
	if !res.status().is_success() {
		anyhow::bail!("webhook guardrail error: status={}", res.status());
	}
	let parsed = json::from_response_body(res).await?;
	Ok(parsed)
}

pub(super) async fn send_response(
	client: &PolicyClient,
	webhook: &Webhook,
	context: EvaluationContext<'_>,
	http_headers: &HeaderMap,
	choices: Vec<ResponseChoice>,
) -> anyhow::Result<GuardrailsResponseResponse> {
	let whr = prepare_guardrail_request(
		client,
		build_request_for_response(webhook, context, http_headers, choices)?,
	);
	let client = client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Guardrail);
	let res = webhook.target.call(&client, whr).await?;
	if !res.status().is_success() {
		anyhow::bail!("webhook guardrail error: status={}", res.status());
	}
	let parsed = json::from_response_body(res).await?;
	Ok(parsed)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use secrecy::SecretString;

	use super::*;
	use crate::http::HeaderOrPseudo;
	use crate::http::jwt::Claims;
	use crate::llm::policy::{FailureMode, RejectAuditAction};
	use crate::types::agent::{SimpleBackendReference, SimpleBackendReferenceWithPolicies};

	fn webhook(headers: Vec<(HeaderOrPseudo, Arc<cel::Expression>)>) -> Webhook {
		Webhook {
			target: SimpleBackendReferenceWithPolicies {
				target: Arc::new(SimpleBackendReference::Invalid),
				policies: vec![],
			}
			.into(),
			headers,
			forward_header_matches: vec![],
			failure_mode: FailureMode::FailClosed,
			action: RejectAuditAction::Reject,
		}
	}

	fn expr(s: &str) -> Arc<cel::Expression> {
		Arc::new(cel::Expression::new_strict(s).unwrap())
	}

	/// Snapshot of an original client request: POST /v1/chat/completions with an
	/// x-tenant header and (optionally) JWT claims.
	fn original(claims: Option<Claims>) -> RequestSnapshot {
		let mut req = ::http::Request::builder()
			.method(http::Method::POST)
			.uri("http://example.com/v1/chat/completions")
			.header("x-tenant", "acme")
			.body(crate::http::Body::empty())
			.unwrap();
		if let Some(claims) = claims {
			req.extensions_mut().insert(claims);
		}
		cel::snapshot_request(&mut req, false)
	}

	#[test]
	fn response_webhook_headers_prefer_processed_model() {
		let mut req = ::http::Request::builder()
			.uri("http://example.com/v1/chat/completions")
			.body(crate::http::Body::empty())
			.unwrap();
		req.extensions_mut().insert(cel::RequestModel {
			request_model: "general".into(),
			original_model: "general".into(),
			cost_status: None,
		});
		let snap = cel::snapshot_request(&mut req, false);
		let llm = cel::LLMContext::from(agent_llm::LLMRequest {
			request_model: "specialized".into(),
			original_model: Some("general".into()),
			..Default::default()
		});
		let wh = webhook(vec![
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-model")),
				expr("llm.requestModel"),
			),
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-original-model")),
				expr("llm.originalModel"),
			),
		]);
		for (context, model) in [(Some(&llm), "specialized"), (None, "general")] {
			let resp = build_request_for_response(
				&wh,
				EvaluationContext::response(Some(&snap), context),
				&HeaderMap::new(),
				vec![],
			)
			.unwrap();
			assert_eq!(resp.headers().get("x-model").unwrap(), model);
			assert_eq!(resp.headers().get("x-original-model").unwrap(), "general");
		}
	}

	fn claims() -> Claims {
		Claims {
			inner: serde_json::from_value(serde_json::json!({"sub": "user-123"})).unwrap(),
			jwt: SecretString::from("token"),
		}
	}

	#[test]
	fn default_paths_are_preserved() {
		let wh = webhook(vec![]);
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(None, None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert_eq!(req.uri().path(), "/request");
		let resp = build_request_for_response(
			&wh,
			EvaluationContext::new(None, None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert_eq!(resp.uri().path(), "/response");
	}

	#[test]
	fn path_pseudo_header_overrides_default_path() {
		let wh = webhook(Vec::from([(
			HeaderOrPseudo::Path,
			expr(r#""/v3/guardrails/agentgateway/request""#),
		)]));
		let snap = original(None);
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(Some(&snap), None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert_eq!(req.uri().path(), "/v3/guardrails/agentgateway/request");
	}

	#[test]
	fn expressions_see_the_original_request() {
		// request.* refers to the original client request, not the webhook request.
		let wh = webhook(Vec::from([
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-orig-path")),
				expr("request.path"),
			),
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-tenant")),
				expr(r#"request.headers["x-tenant"]"#),
			),
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-model")),
				expr("llmRequest.model"),
			),
		]));
		let snap = original(None);
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(Some(&snap), Some(&serde_json::json!({"model": "llama3.2"}))),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert_eq!(
			req.headers().get("x-orig-path").unwrap(),
			"/v1/chat/completions"
		);
		assert_eq!(req.headers().get("x-tenant").unwrap(), "acme");
		assert_eq!(req.headers().get("x-model").unwrap(), "llama3.2");
		// The webhook path itself is untouched by non-:path expressions.
		assert_eq!(req.uri().path(), "/request");
	}

	#[test]
	fn jwt_claims_available_in_expressions() {
		let wh = webhook(Vec::from([(
			HeaderOrPseudo::Header(::http::HeaderName::from_static("x-user")),
			expr("jwt.sub"),
		)]));
		let snap = original(Some(claims()));
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(Some(&snap), None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert_eq!(req.headers().get("x-user").unwrap(), "user-123");
	}

	#[test]
	fn claims_are_not_attached_to_the_outgoing_request() {
		let wh = webhook(Vec::from([(
			HeaderOrPseudo::Header(::http::HeaderName::from_static("x-user")),
			expr("jwt.sub"),
		)]));
		let snap = original(Some(claims()));
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(Some(&snap), None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		// Claims are only exposed to CEL evaluation; leaking them onto the request
		// would hand the raw JWT to the webhook backend's policy chain (e.g.
		// backendAuth passthrough).
		assert!(req.extensions().get::<Claims>().is_none());
	}

	#[test]
	fn failed_expression_removes_header_and_keeps_path() {
		// An expression referencing missing context must not set the header,
		// and a failed :path expression must leave the default path intact.
		let wh = webhook(Vec::from([
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-missing")),
				expr(r#"request.headers["does-not-exist"]"#),
			),
			(HeaderOrPseudo::Path, expr("jwt.missing_claim")),
		]));
		let snap = original(None);
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(Some(&snap), None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		assert!(req.headers().get("x-missing").is_none());
		assert_eq!(req.uri().path(), "/request");
	}

	#[test]
	fn no_snapshot_degrades_gracefully() {
		// With no original-request snapshot (e.g. context unavailable), expressions
		// fail soft: default path kept, headers unset.
		let wh = webhook(Vec::from([
			(HeaderOrPseudo::Path, expr(r#""/prefixed/request""#)),
			(
				HeaderOrPseudo::Header(::http::HeaderName::from_static("x-user")),
				expr("jwt.sub"),
			),
		]));
		let req = build_request_for_request(
			&wh,
			EvaluationContext::new(None, None),
			&HeaderMap::new(),
			vec![],
		)
		.unwrap();
		// Static expressions still work without a snapshot...
		assert_eq!(req.uri().path(), "/prefixed/request");
		// ...but context-dependent ones are skipped.
		assert!(req.headers().get("x-user").is_none());
	}

	/// `target` accepts the same `policies` slot extAuthz has: explicit
	/// `backendTLS`, or an `https://` host that implies it. The historical
	/// `{host}` form yields no policies, so existing configs are unchanged.
	#[test]
	fn target_policies_deserialize_and_https_scheme_implies_tls() {
		use crate::types::agent::{BackendTrafficPolicy, Target};

		let plain: Webhook = serde_json::from_value(serde_json::json!({
			"target": {"host": "127.0.0.1:8000"}
		}))
		.unwrap();
		assert!(plain.target.policies.is_empty());
		let serialized = serde_json::to_value(&plain).unwrap();
		assert!(serialized["target"].get("policies").is_none());

		let explicit: Webhook = serde_json::from_value(serde_json::json!({
			"target": {"host": "guard.example.com:8443", "policies": {"backendTLS": {}}}
		}))
		.unwrap();
		assert!(matches!(
			explicit.target.policies.policies(),
			[BackendTrafficPolicy::BackendTLS(_)]
		));

		let scheme: Webhook = serde_json::from_value(serde_json::json!({
			"target": {"host": "https://guard.example.com"}
		}))
		.unwrap();
		assert!(matches!(
			scheme.target.target.as_ref(),
			SimpleBackendReference::InlineBackend(Target::Hostname(host, 443))
				if host.as_str() == "guard.example.com"
		));
		assert!(matches!(
			scheme.target.policies.policies(),
			[BackendTrafficPolicy::BackendTLS(_)]
		));
	}

	#[test]
	fn malformed_mask_does_not_parse_as_pass() {
		let mask = serde_json::json!({
			"body": {"messages": [{"role": "user", "content": "<masked>", "name": "alice"}]},
			"reason": "masked"
		});
		assert!(serde_json::from_value::<RequestAction>(mask).is_err());
		let mask = serde_json::json!({
			"body": {"choices": [{"message": {"role": "assistant", "content": "<masked>", "name": "bot"}}]}
		});
		assert!(serde_json::from_value::<ResponseAction>(mask).is_err());

		let pass = serde_json::from_value::<RequestAction>(serde_json::json!({"reason": "ok"}));
		assert!(matches!(pass, Ok(RequestAction::Pass(_))));
		let pass = serde_json::from_value::<ResponseAction>(serde_json::json!({}));
		assert!(matches!(pass, Ok(ResponseAction::Pass(_))));
	}

	#[tokio::test]
	async fn error_status_is_not_a_verdict() {
		use wiremock::matchers::method;
		use wiremock::{Mock, MockServer, ResponseTemplate};

		use crate::types::agent::Target;

		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.respond_with(ResponseTemplate::new(503).set_body_json(serde_json::json!({"action": {}})))
			.mount(&server)
			.await;
		let client = crate::test_helpers::policy_client();
		let mut wh = webhook(vec![]);
		wh.target = SimpleBackendReferenceWithPolicies {
			target: Arc::new(SimpleBackendReference::InlineBackend(Target::Address(
				*server.address(),
			))),
			policies: vec![],
		}
		.into();

		let ctx = || EvaluationContext::new(None, None);
		let req = send_request(&client, &wh, ctx(), &HeaderMap::new(), vec![]).await;
		assert!(req.unwrap_err().to_string().contains("503"));
		let resp = send_response(&client, &wh, ctx(), &HeaderMap::new(), vec![]).await;
		assert!(resp.unwrap_err().to_string().contains("503"));
	}

	/// The policies are honored on the wire: an https webhook is reached with
	/// the target's `backendTLS`, and the same target without it (plaintext to
	/// a TLS listener) fails.
	#[cfg(feature = "crypto-aws-lc")]
	#[tokio::test]
	async fn https_target_is_dialed_with_backend_tls() {
		use wiremock::matchers::{method, path};
		use wiremock::{Mock, MockServer, ResponseTemplate};

		use crate::http::backendtls::{BackendTLS, ResolvedBackendTLS};
		use crate::transport::tls;
		use crate::types::agent::{BackendTrafficPolicy, Target};

		let _ = rustls::crypto::CryptoProvider::install_default(Arc::unwrap_or_clone(tls::provider()));
		let certs = wiremock::tls_certs::MockTlsCertificates::random();
		let server = MockServer::builder()
			.start_https(certs.get_server_config())
			.await;
		Mock::given(method("POST"))
			.and(path("/request"))
			.respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
				"action": {"body": "blocked by guard", "status_code": 403}
			})))
			.mount(&server)
			.await;
		let target = Arc::new(SimpleBackendReference::InlineBackend(Target::Address(
			*server.address(),
		)));
		let tls: BackendTLS = ResolvedBackendTLS {
			root: Some(certs.root_cert.pem().into_bytes()),
			insecure_host: true,
			..Default::default()
		}
		.try_into()
		.unwrap();
		let client = crate::test_helpers::policy_client();

		let mut wh = webhook(vec![]);
		wh.target = SimpleBackendReferenceWithPolicies {
			target: target.clone(),
			policies: vec![BackendTrafficPolicy::BackendTLS(tls)],
		}
		.into();
		let verdict = send_request(
			&client,
			&wh,
			EvaluationContext::new(None, None),
			&HeaderMap::new(),
			vec![],
		)
		.await
		.expect("https webhook reachable with backendTLS");
		assert!(matches!(
			verdict.action,
			RequestAction::Reject(RejectAction { ref body, status_code: 403, .. })
				if body == "blocked by guard"
		));

		wh.target = SimpleBackendReferenceWithPolicies {
			target,
			policies: vec![],
		}
		.into();
		let plaintext = send_request(
			&client,
			&wh,
			EvaluationContext::new(None, None),
			&HeaderMap::new(),
			vec![],
		)
		.await;
		assert!(
			plaintext.is_err(),
			"plaintext dial to a TLS webhook must fail"
		);
	}
}
