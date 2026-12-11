use std::collections::HashMap;

use agent_core::strng;
use http_body_util::BodyExt;
use serde_json::Value;

use crate::http::Body;
use crate::llm::policy::Policy;
use crate::llm::{
	AIError, AIProvider, CacheTokenConvention, InputFormat, LLMRequest, ProviderState, RequestResult,
	RouteType, anthropic, bedrock, gemini, openai, vertex,
};
use crate::types::agent::Target;

// ── fixtures ────────────────────────────────────────────────────────────────

fn vertex_provider(region: Option<&str>, model: Option<&str>) -> AIProvider {
	AIProvider::Vertex(vertex::Provider {
		project_id: strng::new("test-project"),
		model_override: model.map(strng::new),
		region: region.map(strng::new),
	})
}

fn gemini_provider(model: Option<&str>) -> AIProvider {
	AIProvider::Gemini(gemini::Provider {
		model_override: model.map(strng::new),
		api: Default::default(),
	})
}

/// What `process_gemini_request` hands to `setup_request` for a chat route: the upstream route
/// type is `GenerateContent` (the provider format the native translation renders into) and the
/// native render is signalled by `ProviderState::GeminiGenerateContent`.
fn native_chat_request(model: &str, streaming: bool) -> LLMRequest {
	LLMRequest {
		input_format: InputFormat::GenerateContent,
		cache_convention: CacheTokenConvention::pending(),
		request_model: model.into(),
		streaming,
		provider_state: Some(ProviderState::GeminiGenerateContent {
			namespaces: Default::default(),
		}),
		..Default::default()
	}
}

/// countTokens has no chat translation, so it never carries `provider_state`; its client-facing
/// route type is what reaches `setup_request`.
fn count_tokens_request(model: &str) -> LLMRequest {
	LLMRequest {
		input_format: InputFormat::GeminiCountTokens,
		provider_state: None,
		..native_chat_request(model, false)
	}
}

fn backend_info(host: &str) -> crate::http::auth::BackendInfo {
	use crate::test_helpers::proxymock::setup_proxy_test;
	use crate::types::agent::BackendTarget;
	crate::http::auth::BackendInfo {
		target: BackendTarget::Invalid,
		call_target: Target::from((host, 443)),
		inputs: setup_proxy_test("{}").unwrap().pi,
	}
}

fn gemini_request(uri: &str, body: &str) -> crate::http::Request {
	::http::Request::builder()
		.uri(uri)
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(body.as_bytes().to_vec()))
		.unwrap()
}

#[rstest::rstest]
#[case("gemini-decision-1")]
#[case("models/gemini-decision-1")]
#[case("future-decision-model")]
fn gemini_decisions_is_a_provider_capability(#[case] model: &str) {
	let provider = gemini_provider(None);
	assert_eq!(
		provider.non_chat_provider_format_for(InputFormat::Decisions, model),
		Some(crate::llm::custom::ProviderFormat::Decisions)
	);
	assert_eq!(
		provider.non_chat_provider_format_for(InputFormat::SystemOne, model),
		Some(crate::llm::custom::ProviderFormat::Decisions)
	);
}

#[tokio::test]
async fn gemini_decisions_leaves_model_validation_to_the_provider() {
	let provider = gemini_provider(None);
	let request = gemini_request(
		"https://example.com/v1/decisions",
		r#"{"model":"gemini-2.5-flash","input":"test","questions":[{"type":"predicate","instructions":"test?"}]}"#,
	);
	let RequestResult::Success {
		request,
		llm_request,
		upstream_route_type,
	} = provider
		.process_decisions_request(
			&backend_info("generativelanguage.googleapis.com"),
			None,
			request,
			false,
			&mut None,
		)
		.await
		.unwrap()
	else {
		panic!("expected forwarded request");
	};
	assert_eq!(upstream_route_type, RouteType::Decisions);
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::GeminiDecisions(_))
	));
	let body: Value =
		serde_json::from_slice(&request.into_body().collect().await.unwrap().to_bytes()).unwrap();
	assert_eq!(body["model"], "gemini-2.5-flash");
}

fn generate_content_body(uri: &str) -> crate::http::Request {
	gemini_request(
		uri,
		r#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
	)
}

// ── set_required_fields ─────────────────────────────────────────────────────

#[test]
fn set_required_fields_leaves_oauth_bearer_tokens_untouched() {
	// OAuth access tokens (GCP backend-auth, workload identity, ...) stay in
	// `Authorization: Bearer`; only API keys are relocated (see the test below).
	for provider in [
		gemini_provider(None),
		vertex_provider(Some("us-central1"), None),
	] {
		for route_type in [
			RouteType::GenerateContent,
			RouteType::GeminiCountTokens,
			RouteType::Completions,
		] {
			let mut req = crate::http::tests_common::request(
				"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
				::http::Method::POST,
				&[
					("authorization", "Bearer ya29.token"),
					("x-goog-user-project", "p"),
				],
			);
			let before = req.headers().clone();

			provider
				.set_required_fields(
					&mut req,
					route_type,
					Some(&native_chat_request("gemini-2.5-flash", false)),
					None,
				)
				.unwrap();

			assert_eq!(req.headers(), &before, "{provider:?} / {route_type:?}");
			assert!(!req.headers().contains_key("anthropic-version"));
		}
	}
}

#[rstest::rstest]
#[case("AIzaTestKey123")]
#[case("AQ.TestKey123")]
fn set_required_fields_moves_api_keys_to_x_goog_api_key_on_native_routes(#[case] api_key: &str) {
	// The native endpoints authenticate API keys via `x-goog-api-key`; a key left in
	// `Authorization: Bearer` (the backend-auth default location) would be rejected as an
	// invalid OAuth token.
	let provider = gemini_provider(None);
	for (uri, route_type, llm_request) in [
		(
			"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
			RouteType::GenerateContent,
			native_chat_request("gemini-2.5-flash", false),
		),
		(
			"https://example.com/v1beta/models/gemini-2.5-flash:countTokens",
			RouteType::GeminiCountTokens,
			count_tokens_request("gemini-2.5-flash"),
		),
		(
			"https://example.com/v1beta/interactions",
			RouteType::Detect,
			LLMRequest {
				input_format: InputFormat::Detect(Some(crate::llm::DetectedOperation::Chat)),
				provider_state: None,
				..native_chat_request("gemini-2.5-flash", false)
			},
		),
	] {
		let mut req = crate::http::tests_common::request(
			uri,
			::http::Method::POST,
			&[("authorization", &format!("Bearer {api_key}"))],
		);

		provider
			.set_required_fields(&mut req, route_type, Some(&llm_request), None)
			.unwrap();

		assert!(
			!req.headers().contains_key(::http::header::AUTHORIZATION),
			"{route_type:?}: the API key must not stay in Authorization"
		);
		assert_eq!(
			req.headers().get("x-goog-api-key").unwrap(),
			api_key,
			"{route_type:?}"
		);
	}
}

#[rstest::rstest]
#[case("AIzaTestKey123")]
#[case("AQ.TestKey123")]
fn set_required_fields_keeps_api_keys_on_the_compat_shim_and_explicit_locations(
	#[case] api_key: &str,
) {
	// The OpenAI-compat shim accepts `Authorization: Bearer <api key>`, so a non-native
	// route keeps the client's header.
	let provider = gemini_provider(None);
	let authorization = format!("Bearer {api_key}");
	let shim_request = LLMRequest {
		input_format: InputFormat::Completions,
		provider_state: None,
		..native_chat_request("gemini-2.5-flash", false)
	};
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1/chat/completions",
		::http::Method::POST,
		&[("authorization", &authorization)],
	);
	provider
		.set_required_fields(&mut req, RouteType::Completions, Some(&shim_request), None)
		.unwrap();
	assert_eq!(
		req.headers().get(::http::header::AUTHORIZATION).unwrap(),
		authorization.as_str()
	);
	assert!(!req.headers().contains_key("x-goog-api-key"));

	// An explicitly configured Authorization location must never be rewritten.
	let mut req = crate::http::tests_common::request(
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		::http::Method::POST,
		&[("authorization", &authorization)],
	);
	req
		.extensions_mut()
		.insert(crate::http::auth::AppliedBackendAuthLocation { explicit: true });
	provider
		.set_required_fields(
			&mut req,
			RouteType::GenerateContent,
			Some(&native_chat_request("gemini-2.5-flash", false)),
			None,
		)
		.unwrap();
	assert_eq!(
		req.headers().get(::http::header::AUTHORIZATION).unwrap(),
		authorization.as_str()
	);
	assert!(!req.headers().contains_key("x-goog-api-key"));
}

// ── upstream path building ──────────────────────────────────────────────────

fn setup(
	provider: &AIProvider,
	uri: &str,
	route_type: RouteType,
	llm_request: &LLMRequest,
) -> crate::http::Request {
	let mut req = crate::http::tests_common::request(uri, ::http::Method::POST, &[]);
	provider
		.setup_request(
			&mut req,
			route_type,
			Some(llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	req
}

#[rstest::rstest]
#[case::global(
	None,
	false,
	"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-flash:generateContent",
	None,
	"aiplatform.googleapis.com"
)]
#[case::global_streaming(
	None,
	true,
	"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-flash:streamGenerateContent",
	Some("alt=sse"),
	"aiplatform.googleapis.com"
)]
#[case::regional(
	Some("us-central1"),
	false,
	"/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
	None,
	"us-central1-aiplatform.googleapis.com"
)]
#[case::regional_streaming(
	Some("us-central1"),
	true,
	"/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:streamGenerateContent",
	Some("alt=sse"),
	"us-central1-aiplatform.googleapis.com"
)]
fn vertex_builds_the_native_publisher_path(
	#[case] region: Option<&str>,
	#[case] streaming: bool,
	#[case] expected_path: &str,
	#[case] expected_query: Option<&str>,
	#[case] expected_authority: &str,
) {
	let provider = vertex_provider(region, None);
	let client_path = if streaming {
		"https://example.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
	} else {
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent"
	};
	let req = setup(
		&provider,
		client_path,
		RouteType::GenerateContent,
		&native_chat_request("gemini-2.5-flash", streaming),
	);

	assert_eq!(req.uri().path(), expected_path);
	assert_eq!(req.uri().query(), expected_query);
	assert_eq!(
		req.uri().authority().map(|a| a.as_str()),
		Some(expected_authority)
	);
}

#[test]
fn vertex_count_tokens_uses_the_publisher_path() {
	let provider = vertex_provider(Some("us-central1"), None);
	let req = setup(
		&provider,
		"https://example.com/v1beta/models/gemini-2.5-flash:countTokens",
		RouteType::GeminiCountTokens,
		&count_tokens_request("gemini-2.5-flash"),
	);

	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:countTokens"
	);
	assert_eq!(req.uri().query(), None);
	assert_eq!(
		req.uri().authority().map(|a| a.as_str()),
		Some("us-central1-aiplatform.googleapis.com")
	);
}

#[test]
fn vertex_native_path_normalizes_resource_style_model_names() {
	// Vertex quickstarts and SDK configs write the model as a resource name; the publisher path
	// supplies its own prefix, so only the bare id may reach it.
	let provider = vertex_provider(None, None);
	for model in [
		"models/gemini-2.5-flash",
		"google/gemini-2.5-flash",
		"publishers/google/models/gemini-2.5-flash",
	] {
		let req = setup(
			&provider,
			"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
			RouteType::GenerateContent,
			&native_chat_request(model, false),
		);
		assert_eq!(
			req.uri().path(),
			"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-flash:generateContent",
			"{model}"
		);
	}
}

#[test]
fn gemini_api_native_paths_cover_all_three_methods() {
	let provider = gemini_provider(None);
	let cases = [
		(
			RouteType::GenerateContent,
			native_chat_request("gemini-2.5-flash", false),
			"/v1beta/models/gemini-2.5-flash:generateContent",
			None,
		),
		(
			RouteType::GenerateContent,
			native_chat_request("gemini-2.5-flash", true),
			"/v1beta/models/gemini-2.5-flash:streamGenerateContent",
			Some("alt=sse"),
		),
		(
			RouteType::GeminiCountTokens,
			count_tokens_request("gemini-2.5-flash"),
			"/v1beta/models/gemini-2.5-flash:countTokens",
			None,
		),
	];
	for (route_type, llm_request, expected_path, expected_query) in cases {
		let req = setup(
			&provider,
			"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
			route_type,
			&llm_request,
		);
		assert_eq!(req.uri().path(), expected_path);
		assert_eq!(req.uri().query(), expected_query);
		assert_eq!(
			req.uri().authority().map(|a| a.as_str()),
			Some(gemini::DEFAULT_HOST_STR)
		);
	}
}

// ── end-to-end: model resolution rewrites the upstream path ─────────────────

async fn process_and_setup(
	provider: &AIProvider,
	policy: Option<&Policy>,
	uri: &str,
	host: &str,
) -> (LLMRequest, crate::http::Request) {
	let RequestResult::Success {
		request: mut req,
		llm_request,
		upstream_route_type,
		..
	} = provider
		.process_gemini_request(
			&backend_info(host),
			policy,
			generate_content_body(uri),
			false,
			&mut None,
			None,
		)
		.await
		.expect("generateContent request should process")
	else {
		panic!("expected a forwarded request");
	};
	provider
		.setup_request(
			&mut req,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	(llm_request, req)
}

#[tokio::test]
async fn generate_content_keeps_its_route_type_upstream() {
	// The native render's provider format is GenerateContent, so the client-facing
	// route type survives all the way to upstream path building.
	for (provider, host) in [
		(vertex_provider(None, None), "aiplatform.googleapis.com"),
		(gemini_provider(None), gemini::DEFAULT_HOST_STR),
	] {
		let RequestResult::Success {
			llm_request,
			upstream_route_type,
			..
		} = provider
			.process_gemini_request(
				&backend_info(host),
				None,
				generate_content_body("https://example.com/v1beta/models/gemini-2.5-flash:generateContent"),
				false,
				&mut None,
				None,
			)
			.await
			.expect("generateContent request should process")
		else {
			panic!("expected a forwarded request");
		};
		assert_eq!(upstream_route_type, RouteType::GenerateContent);
		assert_eq!(llm_request.input_format, InputFormat::GenerateContent);
		assert!(matches!(
			llm_request.provider_state,
			Some(ProviderState::GeminiGenerateContent { .. })
		));
	}
}

#[tokio::test]
async fn completions_inbound_to_the_gemini_provider_renders_native() {
	// The Gemini provider advertises the native chat format unconditionally, so
	// OpenAI-compat clients get the gateway's own Completions -> Gemini conversion
	// instead of Google's compat shim, matching Vertex with a Gemini model.
	let provider = gemini_provider(None);
	let req = gemini_request(
		"https://example.com/v1/chat/completions",
		r#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hello"}]}"#,
	);

	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = provider
		.process_completions_request(
			&backend_info(gemini::DEFAULT_HOST_STR),
			None,
			req,
			false,
			&mut None,
			None,
		)
		.await
		.expect("completions request should process")
	else {
		panic!("expected a forwarded request");
	};

	assert_eq!(upstream_route_type, RouteType::GenerateContent);
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::GeminiGenerateContent { .. })
	));

	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(
		forwarded.uri().path(),
		"/v1beta/models/gemini-2.5-flash:generateContent"
	);

	let body = forwarded.into_body().collect().await.unwrap().to_bytes();
	let json: Value = serde_json::from_slice(&body).expect("forwarded body should be JSON");
	assert!(
		json.get("contents").is_some(),
		"native body carries contents: {json}"
	);
	assert!(
		json.get("messages").is_none(),
		"OpenAI messages field must not survive the conversion: {json}"
	);
}

#[test]
fn gemini_input_formats_gate_the_policy_stack() {
	assert!(InputFormat::GenerateContent.is_chat());
	assert!(InputFormat::GenerateContent.supports_prompt_guard());
	// countTokens generates no tokens and has no prompt to rewrite, matching the Anthropic
	// token-count route.
	assert!(!InputFormat::GeminiCountTokens.is_chat());
	assert!(!InputFormat::GeminiCountTokens.supports_prompt_guard());
}

#[tokio::test]
async fn backend_model_pinning_rewrites_the_path_model() {
	// The plan's open question: with `ai.provider.vertexai.model` set, the model also rides the
	// client's path, so the override has to reach the upstream path, not just the log.
	let provider = vertex_provider(None, Some("gemini-2.5-pro"));
	let (llm_request, req) = process_and_setup(
		&provider,
		None,
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		"aiplatform.googleapis.com",
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-pro");
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-pro:generateContent"
	);
}

#[tokio::test]
async fn model_alias_rewrites_the_path_model() {
	let provider = vertex_provider(None, None);
	let policy = Policy {
		model_aliases: HashMap::from([(strng::new("fast"), strng::new("gemini-2.5-flash"))]),
		..Default::default()
	};
	let (llm_request, req) = process_and_setup(
		&provider,
		Some(&policy),
		"https://example.com/v1beta/models/fast:streamGenerateContent?alt=sse",
		"aiplatform.googleapis.com",
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert!(llm_request.streaming);
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-flash:streamGenerateContent"
	);
	assert_eq!(req.uri().query(), Some("alt=sse"));
}

#[tokio::test]
async fn vertex_publisher_shaped_client_path_is_accepted() {
	// LangChain's ChatVertexAI points at the full Vertex resource path rather than the bare
	// Gemini-API one; the model still has to be read out of it.
	let provider = vertex_provider(Some("us-central1"), None);
	let (llm_request, req) = process_and_setup(
		&provider,
		None,
		"https://example.com/v1/projects/other/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
		"us-central1-aiplatform.googleapis.com",
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"
	);
}

// ── the model segment cannot choose the upstream path ───────────────────────

/// Both spellings of the same attack. `%2F` is the dangerous one: it is not a `/`, so it passes
/// the `[^/]+` route regexes in `binds.rs`, and `Uri::path()` hands it over undecoded — the
/// traversal only exists after `extract_model_from_path` percent-decodes.
const TRAVERSAL_MODELS: &[&str] = &[
	"gemini-2.5-flash/../../../../locations/global/endpoints/openapi/chat/completions",
	"gemini-2.5-flash%2F..%2F..%2F..%2F..%2Flocations%2Fglobal%2Fendpoints%2Fopenapi%2Fchat%2Fcompletions",
];

#[tokio::test]
async fn a_traversal_model_in_the_client_path_is_rejected_before_a_path_is_built() {
	let vertex = vertex_provider(None, None);
	let gemini = gemini_provider(None);
	for model in TRAVERSAL_MODELS {
		let cases = [
			(
				&vertex,
				"aiplatform.googleapis.com",
				format!(
					"https://example.com/v1/projects/other/locations/global/publishers/google/models/{model}:generateContent"
				),
			),
			(
				&gemini,
				gemini::DEFAULT_HOST_STR,
				format!("https://example.com/v1beta/models/{model}:generateContent"),
			),
		];
		for (provider, host, uri) in cases {
			let request = generate_content_body(&uri);
			assert_eq!(
				request.uri().path().contains("%2F"),
				model.contains("%2F"),
				"the client's percent-encoding reaches model extraction undecoded"
			);
			let err = provider
				.process_gemini_request(&backend_info(host), None, request, false, &mut None, None)
				.await
				.expect_err("a traversal model must not resolve to an upstream request");
			// The model is dropped at extraction and the Gemini body carries none, so the request
			// dies here rather than reaching a path builder.
			assert!(matches!(err, AIError::MissingField(_)), "{uri}: {err:?}");
		}
	}
}

#[tokio::test]
async fn a_configured_traversal_model_is_escaped_rather_than_interpolated() {
	// The model can also come from config (`ai.provider.model`, a model alias), which never went
	// through path extraction, so the path builders have to hold the line themselves.
	let (_, req) = process_and_setup(
		&gemini_provider(Some(TRAVERSAL_MODELS[0])),
		None,
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		gemini::DEFAULT_HOST_STR,
	)
	.await;
	assert_eq!(
		req.uri().path(),
		"/v1beta/models/gemini-2.5-flash%2F..%2F..%2F..%2F..%2Flocations%2Fglobal%2Fendpoints%2Fopenapi%2Fchat%2Fcompletions:generateContent"
	);

	// Vertex has a fixed fallback path to land on, so it uses that rather than escaping.
	let req = setup(
		&vertex_provider(None, None),
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		RouteType::GenerateContent,
		&native_chat_request(TRAVERSAL_MODELS[0], false),
	);
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/global/endpoints/openapi/chat/completions"
	);
}

#[tokio::test]
async fn tuned_model_resource_names_round_trip_to_their_own_collection() {
	// `rewrite_path_model` percent-encodes a virtual-model target's `/` so it stays one segment;
	// decoding it back gives a resource name, and the Gemini API serves those under
	// `/v1beta/tunedModels/{id}`, not under `/v1beta/models/`.
	let provider = gemini_provider(None);
	let uri = "https://example.com/v1beta/models/tunedModels%2Fabc:generateContent";
	let request = generate_content_body(uri);
	assert!(
		request.uri().path().contains("%2F"),
		"the client's percent-encoding must still be intact when the model is extracted"
	);

	let (llm_request, req) = process_and_setup(&provider, None, uri, gemini::DEFAULT_HOST_STR).await;
	assert_eq!(llm_request.request_model, "tunedModels/abc");
	assert_eq!(req.uri().path(), "/v1beta/tunedModels/abc:generateContent");
}

#[tokio::test]
async fn native_request_body_reaches_the_upstream_unchanged() {
	let provider = vertex_provider(None, None);
	let (_, req) = process_and_setup(
		&provider,
		None,
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		"aiplatform.googleapis.com",
	)
	.await;

	let body: Value = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
	);
}

// ── who owns the model ──────────────────────────────────────────────────────

fn model_transformation(expression: &str) -> Policy {
	Policy {
		transformations: Some(HashMap::from([(
			"model".to_string(),
			std::sync::Arc::new(crate::cel::Expression::new_strict(expression).unwrap()),
		)])),
		..Default::default()
	}
}

async fn process_and_setup_count_tokens(
	provider: &AIProvider,
	policy: Option<&Policy>,
	uri: &str,
	body: &str,
) -> (LLMRequest, crate::http::Request) {
	let RequestResult::Success {
		request: mut req,
		llm_request,
		upstream_route_type,
		..
	} = provider
		.process_gemini_count_tokens_request(
			&backend_info("aiplatform.googleapis.com"),
			policy,
			gemini_request(uri, body),
			&mut None,
		)
		.await
		.expect("countTokens request should process")
	else {
		panic!("expected a forwarded request");
	};
	provider
		.setup_request(
			&mut req,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	(llm_request, req)
}

#[tokio::test]
async fn a_model_transformation_rewrites_the_upstream_path_model() {
	// The virtual-model pattern from the local_tests configs: the client asks for `foo/<model>`,
	// `rewrite_path_model` percent-encodes it into the path, and the operator's transformation
	// strips the prefix before it reaches Google. `provider_model_is_set_before_llm_transformations`
	// pins the same precedence on /v1/chat/completions — the gateway injects its model, then the
	// mutation gets the last word — and the Gemini path is rebuilt from the result.
	let policy = model_transformation(r#"llmRequest.model.stripPrefix("foo/")"#);
	let (llm_request, req) = process_and_setup(
		&vertex_provider(None, None),
		Some(&policy),
		"https://example.com/v1beta/models/foo%2Fgemini-2.5-flash:generateContent",
		"aiplatform.googleapis.com",
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/global/publishers/google/models/gemini-2.5-flash:generateContent"
	);
	// The injected model is gateway bookkeeping; the wire body must not grow a `model` field.
	let body: Value = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
	);
}

#[tokio::test]
async fn a_model_override_rewrites_the_upstream_path_model() {
	let policy = Policy {
		overrides: Some(HashMap::from([(
			"model".to_string(),
			serde_json::json!("gemini-2.5-pro"),
		)])),
		..Default::default()
	};
	let (llm_request, req) = process_and_setup(
		&gemini_provider(None),
		Some(&policy),
		"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
		gemini::DEFAULT_HOST_STR,
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-pro");
	assert_eq!(
		req.uri().path(),
		"/v1beta/models/gemini-2.5-pro:generateContent"
	);
}

#[tokio::test]
async fn a_client_body_model_never_outranks_the_path() {
	// Gemini's wire body has no `model`, so one in the body is not a client-facing knob: honouring
	// it would let a request pick a different model than the URI it was routed and authorized on.
	let provider = vertex_provider(None, None);
	let RequestResult::Success {
		request: req,
		llm_request,
		..
	} = provider
		.process_gemini_request(
			&backend_info("aiplatform.googleapis.com"),
			None,
			gemini_request(
				"https://example.com/v1beta/models/gemini-2.5-flash:generateContent",
				r#"{"model":"gemini-2.5-pro","contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
			),
			false,
			&mut None,
			None,
		)
		.await
		.expect("generateContent request should process")
	else {
		panic!("expected a forwarded request");
	};

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	let body: Value = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
	);
}

#[tokio::test]
async fn a_model_transformation_rewrites_the_count_tokens_path_model() {
	let policy = model_transformation(r#"llmRequest.model.stripPrefix("foo/")"#);
	let (llm_request, req) = process_and_setup_count_tokens(
		&vertex_provider(Some("us-central1"), None),
		Some(&policy),
		"https://example.com/v1beta/models/foo%2Fgemini-2.5-flash:countTokens",
		r#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	assert_eq!(
		req.uri().path(),
		"/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:countTokens"
	);
	let body: Value = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
	);
}

#[tokio::test]
async fn a_count_tokens_body_model_stands_in_when_the_path_has_none() {
	// Unlike generateContent, Vertex countTokens does take a body-level model, and endpoint-shaped
	// paths carry none — so it is the fallback, never an override of the path.
	let (llm_request, req) = process_and_setup_count_tokens(
		&vertex_provider(None, None),
		None,
		"https://example.com/v1/projects/other/locations/global/endpoints/123:countTokens",
		r#"{"model":"gemini-2.5-flash","contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
	)
	.await;

	assert_eq!(llm_request.request_model, "gemini-2.5-flash");
	let body: Value = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes())
		.expect("forwarded body should be JSON");
	assert_eq!(
		body,
		serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
	);
}

// ── query handling ──────────────────────────────────────────────────────────

#[test]
fn a_client_alt_query_is_stripped_from_count_tokens() {
	// countTokens is unary, but Google honours `alt=sse` on it and answers with SSE framing that
	// `CountTokensResponse::translate_response` cannot parse — a Google-valid request would become
	// a gateway error.
	for provider in [vertex_provider(None, None), gemini_provider(None)] {
		let req = setup(
			&provider,
			"https://example.com/v1beta/models/gemini-2.5-flash:countTokens?alt=sse&foo=bar",
			RouteType::GeminiCountTokens,
			&count_tokens_request("gemini-2.5-flash"),
		);
		assert_eq!(req.uri().query(), Some("foo=bar"), "{provider:?}");
	}
}

// ── response path selection ─────────────────────────────────────────────────

fn native_translation() -> &'static crate::llm::ChatTranslation {
	vertex_provider(None, None)
		.chat_translation(
			InputFormat::GenerateContent,
			"gemini-2.5-flash",
			false,
			None,
		)
		.expect("gemini inbound on a gemini upstream")
}

#[test]
fn non_streaming_response_is_forwarded_and_usage_extracted() {
	let body = bytes::Bytes::from_static(
		br#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hi","someNewPartField":1}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":2,"totalTokenCount":10},"modelVersion":"gemini-2.5-flash-001","someNewTopLevelField":true}"#,
	);
	let resp = native_translation()
		.render_response(
			&body,
			&crate::llm::ChatResponseContext {
				model: "gemini-2.5-flash",
				tool_name_map: None,
				namespaces: None,
				answered_calls: None,
			},
		)
		.expect("response should parse");

	let llm = resp.to_llm_response(Default::default());
	assert_eq!(llm.input_tokens, Some(8));
	assert_eq!(llm.total_tokens, Some(10));
	assert_eq!(llm.provider_model.as_deref(), Some("gemini-2.5-flash-001"));

	let out: Value = serde_json::from_slice(&resp.serialize().expect("serialize")).expect("JSON");
	let expected: Value = serde_json::from_slice(&body).expect("JSON");
	assert_eq!(
		out, expected,
		"the response body must reach the client as-is"
	);
}

#[tokio::test]
async fn streaming_response_is_forwarded_byte_for_byte() {
	let sse = concat!(
		"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
		"data: {\"candidates\":[{\"finishReason\":\"STOP\"}],",
		"\"usageMetadata\":{\"promptTokenCount\":8,\"candidatesTokenCount\":2,\"totalTokenCount\":10}}\n\n",
	);
	let out = native_translation()
		.stream(
			::http::Response::new(Body::from(sse)),
			crate::llm::ChatStreamContext {
				buffer_limit: 1024 * 1024,
				logger: Default::default(),
				model: "gemini-2.5-flash".to_string(),
				log_content: Default::default(),
				tool_name_map: None,
				namespaces: None,
			},
		)
		.into_body()
		.collect()
		.await
		.expect("collect stream")
		.to_bytes();

	assert_eq!(out.as_ref(), sse.as_bytes());
}

#[tokio::test]
async fn count_tokens_errors_pass_through_unchanged() {
	use crate::llm::BufferedResponse;

	let provider = gemini_provider(None);
	let body = bytes::Bytes::from_static(
		br#"{"error":{"code":404,"message":"model not found","status":"NOT_FOUND"}}"#,
	);
	let mut parts = ::http::Response::new(()).into_parts().0;
	parts.status = ::http::StatusCode::NOT_FOUND;
	let buffered = BufferedResponse {
		managed_body: Body::empty(),
		parts,
		bytes: body.clone(),
	};

	let resp = provider
		.process_gemini_count_tokens_response(
			count_tokens_request("gemini-2.5-flash"),
			buffered,
			None,
			&Default::default(),
		)
		.expect("error response should process");
	assert_eq!(resp.status(), ::http::StatusCode::NOT_FOUND);
	// Only Google upstreams serve this route, so the client already speaks the error shape.
	assert_eq!(resp.into_body().collect().await.unwrap().to_bytes(), body);
}

// ── unsupported upstreams ───────────────────────────────────────────────────

#[tokio::test]
async fn gemini_inbound_requires_a_gemini_upstream() {
	let cases = [
		(
			AIProvider::Anthropic(anthropic::Provider {
				model_override: None,
			}),
			"api.anthropic.com",
			"anthropic",
		),
		(
			AIProvider::OpenAI(openai::Provider {
				model_override: None,
				moderation: None,
			}),
			"api.openai.com",
			"openai",
		),
		(
			AIProvider::Bedrock(crate::llm::BedrockProvider::new(bedrock::Provider {
				model_override: None,
				region: strng::new("us-east-1"),
				guardrail_identifier: None,
				guardrail_version: None,
				endpoint_preference: Default::default(),
			})),
			"bedrock-runtime.us-east-1.amazonaws.com",
			"bedrock",
		),
		// Vertex is Gemini-capable, but only for Gemini models.
		(
			vertex_provider(None, Some("claude-sonnet-4-5")),
			"aiplatform.googleapis.com",
			"vertex",
		),
	];
	for (provider, host, expected) in cases {
		let err = provider
			.process_gemini_request(
				&backend_info(host),
				None,
				generate_content_body("https://example.com/v1beta/models/gemini-2.5-flash:generateContent"),
				false,
				&mut None,
				None,
			)
			.await
			.expect_err("Gemini inbound must not reach a non-Gemini upstream");
		assert!(matches!(err, AIError::UnsupportedConversion(_)), "{err}");
		let msg = err.to_string();
		assert!(
			msg.contains("GenerateContent") && msg.contains(expected),
			"{msg}"
		);
	}
}

#[tokio::test]
async fn gemini_count_tokens_requires_a_gemini_upstream() {
	let provider = vertex_provider(None, Some("claude-sonnet-4-5"));
	let req = ::http::Request::builder()
		.uri("https://example.com/v1beta/models/gemini-2.5-flash:countTokens")
		.header(::http::header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#.to_vec(),
		))
		.unwrap();

	let err = provider
		.process_gemini_count_tokens_request(
			&backend_info("aiplatform.googleapis.com"),
			None,
			req,
			&mut None,
		)
		.await
		.expect_err("countTokens must not reach a non-Gemini upstream");
	assert!(matches!(err, AIError::UnsupportedConversion(_)), "{err}");
	assert!(err.to_string().contains("GeminiCountTokens"), "{err}");
}

#[tokio::test]
async fn gemini_decisions_converts_both_client_formats() {
	let provider = gemini_provider(Some("gemini-decision-1"));
	for (path, body) in [
		(
			"/v1/decisions",
			r#"{"model":"client-alias","input":"broken","questions":[{"type":"predicate","instructions":"damaged?"}]}"#,
		),
		(
			"/v1/systemone",
			r#"{"model":"client-alias","state":{"item":"broken"},"questions":{"damage":{"type":"noul","instructions":"damaged?"}}}"#,
		),
	] {
		let req = gemini_request(
			&format!("https://example.com{path}?alt=sse&key=client-key&foo=bar"),
			body,
		);
		let backend = backend_info("generativelanguage.googleapis.com");
		let result = if path.ends_with("systemone") {
			provider
				.process_systemone_request(&backend, None, req, false, &mut None)
				.await
		} else {
			provider
				.process_decisions_request(&backend, None, req, false, &mut None)
				.await
		};
		let RequestResult::Success {
			mut request,
			llm_request,
			upstream_route_type,
		} = result.unwrap()
		else {
			panic!("expected forwarded request");
		};
		assert_eq!(upstream_route_type, RouteType::Decisions);
		assert!(matches!(
			llm_request.provider_state,
			Some(ProviderState::GeminiDecisions(_) | ProviderState::GeminiSystemOne(_))
		));
		request.headers_mut().insert(
			::http::header::AUTHORIZATION,
			"Bearer AIzaBackendKey".parse().unwrap(),
		);
		provider
			.setup_request(
				&mut request,
				upstream_route_type,
				Some(&llm_request),
				None,
				None,
				false,
				None,
				None,
			)
			.unwrap();
		assert_eq!(request.uri().path(), "/v1beta/decisions");
		assert_eq!(request.uri().query(), None);
		assert_eq!(request.headers()["x-goog-api-key"], "AIzaBackendKey");
		assert!(
			!request
				.headers()
				.contains_key(::http::header::AUTHORIZATION)
		);
		let body: Value =
			serde_json::from_slice(&request.into_body().collect().await.unwrap().to_bytes()).unwrap();
		assert_eq!(body["model"], "gemini-decision-1");
		assert!(body["input"].is_string());
		assert!(body.get("state").is_none());
		assert_eq!(body["questions"]["q_0"]["type"], "noul");

		let bytes = bytes::Bytes::from_static(br#"{"answers":{"q_0":{"type":"noul","noul":0.99,"confidence":0.99}},"usage":{"total_input_tokens":17,"total_output_tokens":0}}"#);
		let (metadata, response) = if path.ends_with("systemone") {
			provider
				.process_systemone_response(&llm_request, bytes)
				.unwrap()
		} else {
			provider
				.process_decisions_response(&llm_request, bytes)
				.unwrap()
		};
		assert_eq!(metadata.input_tokens, Some(17));
		assert_eq!(metadata.output_tokens, Some(0));
		assert_eq!(
			metadata.provider_model.as_deref(),
			Some("gemini-decision-1")
		);
		let response: Value = serde_json::from_slice(&response).unwrap();
		if path.ends_with("systemone") {
			assert_eq!(response["answers"]["damage"]["noul"], 0.99);
		} else {
			assert_eq!(response["answers"][0]["type"], "predicate");
			assert_eq!(response["answers"][0]["name"], Value::Null);
		}
		let error = bytes::Bytes::from_static(br#"{"error":{"code":"safety","message":"blocked"}}"#);
		let error = provider
			.process_error(&llm_request, ::http::StatusCode::BAD_REQUEST, &error, None)
			.unwrap();
		let error: Value = serde_json::from_slice(&error).unwrap();
		if path.ends_with("systemone") {
			assert_eq!(
				error,
				serde_json::json!({"detail": {"code": "safety", "message": "blocked"}})
			);
		} else {
			assert_eq!(
				error,
				serde_json::json!({"error": {
					"type": "invalid_request_error",
					"message": "blocked",
					"code": "safety"
				}})
			);
		}
	}
}

/// Streamed replies have no native translation yet, so streamed requests use the compat shim.
#[rstest::rstest]
#[case::messages(
	InputFormat::Messages,
	false,
	r#"{"model":"gemini-3-flash","max_tokens":64,"messages":[{"role":"user","content":"hello"}]}"#,
	"/v1beta/models/gemini-3-flash:generateContent"
)]
#[case::responses(
	InputFormat::Responses,
	false,
	r#"{"model":"gemini-3-flash","input":"hello"}"#,
	"/v1beta/models/gemini-3-flash:generateContent"
)]
#[case::streamed_messages(
	InputFormat::Messages,
	true,
	r#"{"model":"gemini-3-flash","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hello"}]}"#,
	"/v1beta/openai/chat/completions"
)]
#[case::streamed_responses(
	InputFormat::Responses,
	true,
	r#"{"model":"gemini-3-flash","stream":true,"input":"hello"}"#,
	"/v1beta/openai/chat/completions"
)]
#[tokio::test]
async fn buffered_chat_requests_use_native_gemini(
	#[case] input: InputFormat,
	#[case] streaming: bool,
	#[case] body: &str,
	#[case] path: &str,
) {
	let provider = AIProvider::Gemini(gemini::Provider {
		model_override: None,
		api: Default::default(),
	});
	let backend = backend_info(gemini::DEFAULT_HOST_STR);
	let req = gemini_request("https://example.com/v1/chat", body);
	let result = match input {
		InputFormat::Messages => {
			provider
				.process_messages_request(&backend, None, req, false, &mut None, None)
				.await
		},
		InputFormat::Responses => {
			provider
				.process_responses_request(&backend, None, req, false, &mut None, None)
				.await
		},
		_ => unreachable!("only Messages and Responses are cases"),
	};
	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = result.expect("chat request should process")
	else {
		panic!("expected a forwarded request");
	};
	assert_eq!(
		matches!(
			llm_request.provider_state,
			Some(ProviderState::GeminiGenerateContent { .. })
		),
		!streaming
	);

	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(forwarded.uri().path(), path);
	if !streaming {
		let body = forwarded.into_body().collect().await.unwrap().to_bytes();
		let json: Value = serde_json::from_slice(&body).expect("forwarded body should be JSON");
		assert_eq!(
			json["contents"],
			serde_json::json!([{"role": "user", "parts": [{"text": "hello"}]}])
		);
	}
}

// ── Interactions API ────────────────────────────────────────────────────────

fn interactions_provider() -> AIProvider {
	AIProvider::Gemini(gemini::Provider {
		model_override: None,
		api: gemini::GeminiApi::Interactions,
	})
}

#[rstest::rstest]
#[case::completions(
	InputFormat::Completions,
	r#"{"model":"gemini-3-flash","messages":[{"role":"user","content":"hello"}]}"#
)]
#[case::messages(
	InputFormat::Messages,
	r#"{"model":"gemini-3-flash","max_tokens":64,"messages":[{"role":"user","content":"hello"}]}"#
)]
#[case::responses(
	InputFormat::Responses,
	r#"{"model":"gemini-3-flash","input":"hello"}"#
)]
#[tokio::test]
async fn interactions_api_translates_chat_requests(#[case] input: InputFormat, #[case] body: &str) {
	let provider = interactions_provider();
	let backend = backend_info(gemini::DEFAULT_HOST_STR);
	let req = gemini_request("https://example.com/v1/chat", body);
	let result = match input {
		InputFormat::Completions => {
			provider
				.process_completions_request(&backend, None, req, false, &mut None, None)
				.await
		},
		InputFormat::Messages => {
			provider
				.process_messages_request(&backend, None, req, false, &mut None, None)
				.await
		},
		InputFormat::Responses => {
			provider
				.process_responses_request(&backend, None, req, false, &mut None, None)
				.await
		},
		_ => unreachable!("only chat formats are cases"),
	};
	let RequestResult::Success {
		request: mut forwarded,
		llm_request,
		upstream_route_type,
	} = result.expect("chat request should process")
	else {
		panic!("expected a forwarded request");
	};
	assert!(matches!(
		llm_request.provider_state,
		Some(ProviderState::GeminiInteractions { .. })
	));

	let mut auth = crate::http::tests_common::request(
		"https://example.com/v1/chat",
		::http::Method::POST,
		&[("authorization", "Bearer AIzaTestKey123")],
	);
	provider
		.set_required_fields(&mut auth, upstream_route_type, Some(&llm_request), None)
		.unwrap();
	assert_eq!(
		auth.headers().get("x-goog-api-key").unwrap(),
		"AIzaTestKey123"
	);

	provider
		.setup_request(
			&mut forwarded,
			upstream_route_type,
			Some(&llm_request),
			None,
			None,
			false,
			None,
			None,
		)
		.expect("setup_request should succeed");
	assert_eq!(forwarded.uri().path(), "/v1beta/interactions");
	let body = forwarded.into_body().collect().await.unwrap().to_bytes();
	let json: Value = serde_json::from_slice(&body).expect("forwarded body should be JSON");
	assert_eq!(json["model"], "gemini-3-flash");
	assert_eq!(
		json["input"],
		serde_json::json!([{"type": "user_input", "content": [{"type": "text", "text": "hello"}]}])
	);
	assert_eq!(json["store"], false);
}

#[tokio::test]
async fn interactions_api_refuses_streamed_requests() {
	let req = gemini_request(
		"https://example.com/v1/chat/completions",
		r#"{"model":"gemini-3-flash","stream":true,"messages":[{"role":"user","content":"hello"}]}"#,
	);
	let err = interactions_provider()
		.process_completions_request(
			&backend_info(gemini::DEFAULT_HOST_STR),
			None,
			req,
			false,
			&mut None,
			None,
		)
		.await
		.expect_err("a streamed request is refused");
	assert!(matches!(err, AIError::UnsupportedConversion(_)), "{err:?}");
}

#[test]
fn interactions_api_keeps_native_gemini_passthrough() {
	let translation = interactions_provider()
		.chat_translation(InputFormat::GenerateContent, "gemini-3-flash", false, None)
		.expect("native gemini still passes through");
	assert_eq!(
		translation.output,
		crate::llm::ChatFormat::GeminiGenerateContent
	);
}

#[rstest::rstest]
#[case::completions(
	InputFormat::Completions,
	serde_json::json!({"content": "/choices/0/message/content", "finish": "/choices/0/finish_reason"}),
	"stop"
)]
#[case::messages(
	InputFormat::Messages,
	serde_json::json!({"content": "/content/0/text", "finish": "/stop_reason"}),
	"end_turn"
)]
#[case::responses(
	InputFormat::Responses,
	serde_json::json!({"content": "/output/0/content/0/text", "finish": "/status"}),
	"completed"
)]
fn interactions_api_translates_buffered_replies(
	#[case] input: InputFormat,
	#[case] pointers: Value,
	#[case] finish: &str,
) {
	let body = bytes::Bytes::from_static(
		br#"{"id":"v1_abc","object":"interaction","status":"completed","model":"gemini-3-flash","steps":[{"type":"model_output","content":[{"type":"text","text":"hi"}]}],"usage":{"total_input_tokens":7,"total_output_tokens":23,"total_thought_tokens":49,"total_tokens":79}}"#,
	);
	let translation = interactions_provider()
		.chat_translation(input, "gemini-3-flash", false, None)
		.expect("chat formats translate to interactions");
	assert_eq!(
		translation.output,
		crate::llm::ChatFormat::GeminiInteractions
	);
	let resp = translation
		.render_response(
			&body,
			&crate::llm::ChatResponseContext {
				model: "gemini-3-flash",
				tool_name_map: None,
				namespaces: None,
				answered_calls: Some(&Default::default()),
			},
		)
		.expect("reply should translate");

	let llm = resp.to_llm_response(Default::default());
	assert_eq!(llm.input_tokens, Some(7));
	assert_eq!(llm.output_tokens, Some(72));
	assert_eq!(llm.reasoning_tokens, Some(49));
	assert_eq!(llm.response_id.as_deref(), Some("v1_abc"));
	assert_eq!(llm.finish_reasons, Some(vec![strng::literal!("completed")]));

	let out: Value = serde_json::from_slice(&resp.serialize().expect("serialize")).expect("JSON");
	assert_eq!(
		out.pointer(pointers["content"].as_str().unwrap()),
		Some(&Value::from("hi"))
	);
	assert_eq!(
		out.pointer(pointers["finish"].as_str().unwrap()),
		Some(&Value::from(finish))
	);
}
