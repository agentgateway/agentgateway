use agentgateway::llm::{AIProvider, copilot, custom, gemini, openai};
use agentgateway::test_helpers::ratelimitmock;
use agentgateway::types::agent::TrafficPolicy;
use tokio::sync::mpsc;
use url::Position;

use crate::common::prelude::*;

macro_rules! llm_body {
	($path:literal) => {
		include_bytes!(concat!("../../../llm/src/tests/", $path))
	};
}

#[tokio::test]
async fn llm_openai() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (_mock, _bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
		"{}",
	);

	let want = json!({
		"gen_ai.operation.name": "chat",
		"gen_ai.provider.name": "openai",
		"gen_ai.request.model": "replaceme",
		"gen_ai.response.model": "gpt-3.5-turbo-0125",
		"gen_ai.usage.input_tokens": 17,
		"gen_ai.usage.output_tokens": 23
	});
	assert_llm(io, llm_body!("requests/completions/basic.json"), want).await;
}

#[rstest::rstest]
#[case::configured_key("configured-token")]
#[case::empty_key("")]
#[tokio::test]
async fn llm_copilot_explicit_auth(#[case] credential: &str) {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let mut provider = llm_named_provider(
		&mock,
		AIProvider::Copilot(copilot::Provider {
			model_override: None,
		}),
		false,
	);
	provider.policies =
		Some(serde_json::from_value(json!({"backendAuth": {"key": credential}})).unwrap());
	let (mock, _bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	let response = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/chat/completions",
		llm_body!("requests/completions/basic.json"),
	)
	.await;
	assert_eq!(response.status(), StatusCode::OK);
	read_body_raw(response.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		request.headers[header::AUTHORIZATION].to_str().unwrap(),
		format!("Bearer {credential}").trim_end()
	);
	assert_eq!(request.headers[header::CONTENT_TYPE], "application/json");
	assert_eq!(
		request.headers["editor-version"],
		concat!("agentgateway/", env!("CARGO_PKG_VERSION"))
	);
	assert_eq!(request.headers["openai-intent"], "conversation-agent");
	assert_eq!(request.headers["x-github-api-version"], "2025-10-01");
	assert_eq!(request.headers["x-initiator"], "agent");
	assert_eq!(request.headers["x-interaction-type"], "conversation-agent");
}

#[tokio::test]
async fn llm_streaming_response_transformation_sees_llm_context() {
	let mock = wiremock::MockServer::start().await;
	wiremock::Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(wiremock::ResponseTemplate::new(200).set_body_raw(
			llm_body!("response/completions/stream-content_filter.json").to_vec(),
			"text/event-stream",
		))
		.mount(&mock)
		.await;
	let (_mock, mut bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
		"{}",
	);
	bind
		.attach_route_policy(json!({
			"transformations": {
				"response": {
					"set": {
						"x-llm-provider": "llm.provider",
						"x-llm-request-model": "llm.requestModel",
						"x-llm-streaming": "string(llm.streaming)"
					}
				}
			}
		}))
		.await;

	let mut body: Value =
		serde_json::from_slice(llm_body!("requests/completions/basic.json")).unwrap();
	body["stream"] = json!(true);
	let res = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(serde_json::to_vec(&body).unwrap()))
		.send(io)
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let header = |name: &str| {
		res
			.headers()
			.get(name)
			.map(|v| v.to_str().unwrap().to_string())
	};
	assert_eq!(header("x-llm-provider").as_deref(), Some("openai"));
	assert_eq!(header("x-llm-request-model").as_deref(), Some("replaceme"));
	assert_eq!(header("x-llm-streaming").as_deref(), Some("true"));
	let text = String::from_utf8(read_body_raw(res.into_body()).await.to_vec()).unwrap();
	assert!(text.contains("data: "), "expected SSE body, got: {text}");
}

#[tokio::test]
async fn llm_openai_tokenize() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (_mock, _bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		true,
		"{}",
	);

	let want = json!({
		"gen_ai.operation.name": "chat",
		"gen_ai.provider.name": "openai",
		"gen_ai.request.model": "replaceme",
		"gen_ai.response.model": "gpt-3.5-turbo-0125",
		"gen_ai.usage.input_tokens": 17,
		"gen_ai.usage.output_tokens": 23
	});
	assert_llm(io, llm_body!("requests/completions/basic.json"), want).await;
}

const GEMINI_SIGNATURE: &str = "opaque-thought-signature";
const GEMINI_SIGNATURE_CARRIER_PREFIX: &str = "agentgateway.gemini.thought-signature.v1:";

fn gemini_signature_carrier() -> String {
	format!(
		"{GEMINI_SIGNATURE_CARRIER_PREFIX}{}",
		json!({"call_id": "call_1", "signature": GEMINI_SIGNATURE})
	)
}

// A client replays the assistant turn it received from a Gemini-backed route. Only Gemini
// understands the signature, so every other provider must get a request without it.
fn gemini_signature_replay(api: &str, model: &str) -> (&'static str, Value) {
	let carrier = gemini_signature_carrier();
	match api {
		"messages" => (
			"/v1/messages",
			json!({
				"model": model,
				"max_tokens": 64,
				"messages": [
					{"role": "user", "content": "What is the weather?"},
					{"role": "assistant", "content": [
						{"type": "thinking", "thinking": "", "signature": carrier},
						{"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {"city": "Paris"}}
					]},
					{"role": "user", "content": [
						{"type": "tool_result", "tool_use_id": "call_1", "content": "sunny"}
					]}
				]
			}),
		),
		"responses" => (
			"/v1/responses",
			json!({
				"model": model,
				"input": [
					{"role": "user", "content": "What is the weather?"},
					{"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": carrier},
					{"type": "function_call", "call_id": "call_1", "name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
					{"type": "function_call_output", "call_id": "call_1", "output": "sunny"}
				]
			}),
		),
		_ => unreachable!("unknown client API {api}"),
	}
}

#[rstest::rstest]
#[case::messages_to_openai("messages", false)]
#[case::responses_to_gemini("responses", true)]
#[tokio::test]
async fn llm_gemini_thought_signature_follows_provider(#[case] api: &str, #[case] is_gemini: bool) {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let provider = if is_gemini {
		AIProvider::Gemini(gemini::Provider {
			model_override: None,
		})
	} else {
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		})
	};
	let (mock, mut bind, io) = setup_llm_mock(mock, provider, false, "{}");
	bind
		.attach_route_policy(json!({
			"ai": {
				"routes": {
					"/v1/messages": "messages",
					"/v1/responses": "responses"
				}
			}
		}))
		.await;
	let model = if is_gemini {
		"gemini-3.8-flash"
	} else {
		"gpt-4o"
	};
	let (path, body) = gemini_signature_replay(api, model);

	let res = send_request_body(
		io,
		Method::POST,
		&format!("http://lo{path}"),
		body.to_string().as_bytes(),
	)
	.await;
	// The canned upstream response may not match the format the request was translated to;
	// only the upstream request matters here.
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	let upstream = serde_json::from_slice::<Value>(&request.body).unwrap();
	let upstream_text = upstream.to_string();
	assert!(
		!upstream_text.contains(GEMINI_SIGNATURE_CARRIER_PREFIX),
		"carrier leaked upstream: {upstream_text}"
	);
	if is_gemini {
		let tool_call = upstream["messages"]
			.as_array()
			.unwrap()
			.iter()
			.find_map(|message| message["tool_calls"].get(0))
			.unwrap_or_else(|| panic!("no replayed tool call: {upstream_text}"));
		assert_eq!(
			tool_call["extra_content"]["google"]["thought_signature"],
			GEMINI_SIGNATURE
		);
	} else {
		assert!(
			!upstream_text.contains(GEMINI_SIGNATURE) && !upstream_text.contains("extra_content"),
			"signature leaked upstream: {upstream_text}"
		);
	}
}

#[tokio::test]
async fn llm_token_budget_persists_and_blocks_requests() {
	let pool =
		agentgateway::database::DatabasePool::connect_with_max_connections("sqlite::memory:", Some(1))
			.await
			.unwrap();
	let policy = json!({
		"apiKey": {
			"keys": [
				{
					"key": "sk-budget",
					"metadata": {"name": "budgeted-key"},
					"budgets": [{
						"name": "tokens",
						"limit": {"unit": "Tokens", "amount": 40},
						"window": {"rolling": "1h"},
						"onBudgetExceeded": "Block"
					}]
				},
				{
					"key": "sk-other-budget",
					"metadata": {"name": "budgeted-key"},
					"budgets": [{
						"name": "tokens",
						"limit": {"unit": "Tokens", "amount": 40},
						"window": {"rolling": "1h"},
						"onBudgetExceeded": "Block"
					}]
				}
			],
			"mode": "strict"
		}
	});

	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let provider = llm_named_provider(
		&mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
	);
	let config = agentgateway::config::parse_config("{}".to_string(), None).unwrap();
	config.budget_policy.initialize(pool.clone()).await.unwrap();
	let budget_policy = config.budget_policy.clone();
	let (_mock, mut bind, io) = setup_llm_named_provider_mock_with_config(mock, provider, config);
	bind.attach_route_policy(policy.clone()).await;

	let response = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions")
		.header("authorization", "Bearer sk-budget")
		.body(Body::from(
			include_bytes!("../../../llm/src/tests/requests/completions/basic.json").to_vec(),
		))
		.send(io.clone())
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	response.into_body().collect().await.unwrap();

	// Display names are not identities: another key with the same metadata name and budget name
	// has an independent counter.
	let response = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions")
		.header("authorization", "Bearer sk-other-budget")
		.body(Body::from(
			include_bytes!("../../../llm/src/tests/requests/completions/basic.json").to_vec(),
		))
		.send(io)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	response.into_body().collect().await.unwrap();
	budget_policy.flush().await.unwrap();

	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let provider = llm_named_provider(
		&mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
	);
	let config = agentgateway::config::parse_config("{}".to_string(), None).unwrap();
	config.budget_policy.initialize(pool).await.unwrap();
	let (mock, mut bind, io) = setup_llm_named_provider_mock_with_config(mock, provider, config);
	bind.attach_route_policy(policy).await;

	let response = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions")
		.header("authorization", "Bearer sk-budget")
		.body(Body::from(
			include_bytes!("../../../llm/src/tests/requests/completions/basic.json").to_vec(),
		))
		.send(io)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
	assert!(
		response
			.headers()
			.get(::http::header::RETRY_AFTER)
			.and_then(|value| value.to_str().ok())
			.and_then(|value| value.parse::<u64>().ok())
			.is_some_and(|seconds| seconds > 0)
	);
	assert_eq!(mock.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn llm_detect_mode_passthrough_without_rewrite() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		name: "default".into(),
		provider: AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		host_override: Some(Target::Address(*mock.address())),
		path_override: None,
		path_prefix: None,
		tokenize: false,
		policies: serde_json::from_value(json!({
			"ai": {
				"routes": {
					"/v1/chat/completions": "detect"
				}
			}
		}))
		.unwrap(),
	};
	let (mock, _bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	let body = llm_body!("requests/completions/basic.json");

	let res = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions?trace=repro")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(body.to_vec()))
		.send(io.clone())
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterQuery],
		"/v1/chat/completions?trace=repro"
	);
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	let original_body: Value = serde_json::from_slice(body).expect("original request should be JSON");
	assert_eq!(upstream_body, original_body);

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", "/v1/chat/completions?trace=repro"),
	])
	.await
	.unwrap();
	let want = json!({
		"gen_ai.operation.name": "chat",
		"gen_ai.provider.name": "openai",
		"gen_ai.request.model": "replaceme",
		"gen_ai.response.model": "gpt-3.5-turbo-0125",
		"gen_ai.usage.input_tokens": 17,
		"gen_ai.usage.output_tokens": 23
	});
	assert!(is_json_subset(&want, &log), "want={want:#?} got={log:#?}");
}

#[tokio::test]
async fn llm_detect_mode_sends_provider_model() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		name: "default".into(),
		provider: AIProvider::OpenAI(openai::Provider {
			model_override: Some(strng::new("upstream-model")),
			moderation: None,
		}),
		host_override: Some(Target::Address(*mock.address())),
		path_override: None,
		path_prefix: None,
		tokenize: false,
		policies: serde_json::from_value(json!({
			"ai": {
				"routes": {
					"/v1/responses/compact": "detect"
				}
			}
		}))
		.unwrap(),
	};
	let (mock, _bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");

	let res = RequestBuilder::new(Method::POST, "http://lo/v1/responses/compact")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			json!({"model": "public-alias", "input": "hello"}).to_string(),
		))
		.send(io)
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(
		upstream_body,
		json!({"model": "upstream-model", "input": "hello"})
	);
}

#[tokio::test]
async fn llm_detect_mode_respects_model_rewrite() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		name: "default".into(),
		provider: AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		host_override: Some(Target::Address(*mock.address())),
		path_override: None,
		path_prefix: None,
		tokenize: false,
		policies: serde_json::from_value(json!({
			"ai": {
				"routes": {
					"/v1/chat/completions": "detect"
				},
				"overrides": {
					"model": "replaceme-overwrite"
				}
			}
		}))
		.unwrap(),
	};
	let (mock, _bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	let body = llm_body!("requests/completions/basic.json");

	let res = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions?trace=rewrite")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(body.to_vec()))
		.send(io.clone())
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterQuery],
		"/v1/chat/completions?trace=rewrite"
	);
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(upstream_body["model"], "replaceme-overwrite");

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", "/v1/chat/completions?trace=rewrite"),
	])
	.await
	.unwrap();
	let want = json!({
		"gen_ai.operation.name": "chat",
		"gen_ai.provider.name": "openai",
		"gen_ai.request.model": "replaceme-overwrite",
		"gen_ai.response.model": "gpt-3.5-turbo-0125",
		"gen_ai.usage.input_tokens": 17,
		"gen_ai.usage.output_tokens": 23
	});
	assert!(is_json_subset(&want, &log), "want={want:#?} got={log:#?}");
}

async fn setup_local_llm_config(yaml: &str) -> TestBind {
	let t = setup_proxy_test("{}").unwrap();
	let resources = agentgateway::resource_manager::ResourceFetcher::direct(t.pi.upstream.clone());
	let normalized = agentgateway::types::local::NormalizedLocalConfig::from(
		t.pi.cfg.as_ref(),
		&resources,
		t.pi.cfg.gateway(),
		yaml,
	)
	.await
	.expect("local config normalizes");
	t.pi
		.stores
		.binds
		.sync_local(
			normalized.binds,
			normalized.listener_routes,
			normalized.listener_tcp_routes,
			normalized.policies,
			normalized.backends,
			normalized.route_groups,
			Default::default(),
		)
		.expect("sync local binds");
	t
}

#[tokio::test]
async fn llm_api_key_allowed_models_filters_discovery_and_requests() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  discovery: disabled
  policies:
    apiKey:
      keys:
      - key: sk-restricted
        metadata:
          name: restricted
        allowedModels:
        - openai/gpt-*
        - direct-model
      mode: strict
  models:
  - name: openai/*
    provider: openAI
    params:
      baseUrl: http://{}/v1
  - name: direct-model
    provider: openAI
    params:
      baseUrl: http://{}/v1
"#,
		mock.address(),
		mock.address(),
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));
	let authorization = [("authorization", "Bearer sk-restricted")];

	let mut models = list_models(io.clone(), &authorization).await;
	models.sort();
	assert_eq!(models, vec!["direct-model", "openai/*"]);

	let response = send_completions_with_model(io.clone(), "openai/gpt-4o", &authorization).await;
	assert_eq!(response.status(), StatusCode::OK);
	let _ = read_body_raw(response.into_body()).await;

	let response = send_completions_with_model(io, "openai/claude", &authorization).await;
	assert_eq!(response.status(), StatusCode::FORBIDDEN);
	let body: Value = serde_json::from_slice(&read_body_raw(response.into_body()).await).unwrap();
	assert_eq!(body["error"]["code"], "model_not_allowed");
	assert_eq!(mock.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn llm_attached_rejection_is_stored_in_log_database() {
	let _guard = agentgateway::telemetry::log_store::setup(&agentgateway::database::DatabaseConfig {
		url: "sqlite::memory:".to_string(),
		max_connections: Some(1),
	})
	.await
	.unwrap();
	let t = setup_local_llm_config(
		r#"
gateways:
  default:
    port: 0
llm:
  gateways: default
  policies:
    apiKey:
      keys:
      - key: sk-test
      mode: strict
  models:
  - name: gpt-4o
    provider: openAI
"#,
	)
	.await;
	// No API key: rejected before the LLM handler runs, on a listener not named "llm".
	let response =
		send_completions_with_model(t.serve_http(strng::literal!("bind/0")), "gpt-4o", &[]).await;
	assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	let _ = read_body_raw(response.into_body()).await;

	let request: agentgateway::telemetry::log_store::SearchRequest =
		serde_json::from_value(json!({"filters": {"httpStatus": [401]}})).unwrap();
	tokio::time::timeout(Duration::from_secs(10), async {
		while agentgateway::telemetry::log_store::search(request.clone())
			.await
			.unwrap()
			.logs
			.is_empty()
		{
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	})
	.await
	.expect("rejected request stored in log database");
}

#[tokio::test]
async fn llm_catalog_discovery() {
	let mut results = serde_json::Map::new();
	for (name, setting) in [
		("default", ""),
		("catalog", "discovery: catalog"),
		("disabled", "discovery: disabled"),
	] {
		let config = format!(
			r#"
llm:
  port: 0
  {setting}
  policies:
    apiKey:
      mode: strict
      keys:
      - key: unrestricted
        metadata:
          name: unrestricted
      - key: restricted
        metadata:
          name: restricted
        allowedModels: ["public/discovery-a", "discovery-*", "alias"]
  providers:
  - name: openai
    provider: openAI
    defaults:
      transformation:
        model: llmRequest.model.stripPrefix("public/")
  models:
  - name: public/discovery-*
    provider:
      reference: openai
  - name: public/discovery-a
    provider:
      reference: openai
  - name: discovery-*
    provider: openAI
  - name: hidden/*
    visibility: internal
    provider: openAI
  - name: unsafe/*
    provider: openAI
    transformation:
      model: request.headers["x-model"]
  - name: unknown/*
    provider:
      custom:
        formats:
        - type: completions
    params:
      baseUrl: http://localhost:9999/v1
  virtualModels:
  - name: alias
    routing:
      weighted:
        targets:
        - model: discovery-a
"#
		);
		let mut t = setup_local_llm_config(&config).await;
		Arc::get_mut(&mut t.pi).unwrap().model_catalog = agentgateway::llm::catalog::ModelCatalog::new(vec![
			agentgateway::ModelCatalogSource::Inline {
				inline: r#"{"providers":{"openai":{"models":{"discovery-a":{},"discovery-b":{}}},"anthropic":{"models":{"discovery-other":{}}}}}"#.to_string(),
			},
		]).await.unwrap();
		let io = t.serve_http(strng::literal!("bind/0"));
		for key in ["unrestricted", "restricted"] {
			let authorization = format!("Bearer {key}");
			let models = list_models(io.clone(), &[("authorization", &authorization)]).await;
			results.insert(format!("{name}/{key}"), serde_json::json!(models));
		}
	}
	insta::assert_json_snapshot!(results);
}

#[tokio::test]
async fn llm_model_list_metadata() {
	let config = r#"
llm:
  port: 0
  models:
  - name: gpt-5.5
    provider: openAI
  - name: fast
    provider: openAI
    params:
      model: gpt-5-mini
  - name: openai/*
    provider: openAI
    transformation:
      model: llmRequest.model.stripPrefix("openai/")
  - name: local-model
    provider: openAI
  virtualModels:
  - name: blend
    routing:
      weighted:
        targets:
        - model: gpt-5.5
          weight: 1
        - model: fast
          weight: 1
  - name: resilient
    routing:
      failover:
        targets:
        - model: gpt-5.5
          priority: 0
        - model: fast
          priority: 1
"#;
	let mut t = setup_local_llm_config(config).await;
	Arc::get_mut(&mut t.pi).unwrap().model_catalog = agentgateway::llm::catalog::ModelCatalog::new(vec![
		agentgateway::ModelCatalogSource::Inline {
			inline: r#"{"metadata":{"generatedAt":"2099-01-01T00:00:00Z"},"providers":{"openai":{"models":{
				"gpt-5.5":{"name":"GPT-5.5","released":"2026-04-23","limits":{"context":1050000,"input":922000,"output":128000},"modalities":{"input":["text","image","pdf"],"output":["text"]},"capabilities":{"reasoning":true,"structuredOutput":true,"toolCall":true,"temperature":false},"reasoning":{"effort":["low","high"]}},
				"gpt-5-mini":{"name":"GPT-5 mini","released":"2025-08","limits":{"context":400000,"output":64000},"modalities":{"input":["text","image"],"output":["text"]},"capabilities":{"reasoning":true,"toolCall":true,"temperature":true},"reasoning":{"effort":["low","medium"]}}
			}}}}"#.to_string(),
		},
	]).await.unwrap();
	let io = t.serve_http(strng::literal!("bind/0"));
	let res = send_request(io.clone(), Method::GET, "http://lo/v1/models").await;
	assert_eq!(res.status(), StatusCode::OK);
	let mut models: Value = serde_json::from_slice(&read_body_raw(res.into_body()).await).unwrap();

	let res = send_request(io.clone(), Method::GET, "http://lo/v1/models?limit=1").await;
	let limited: Value = serde_json::from_slice(&read_body_raw(res.into_body()).await).unwrap();
	assert_eq!(limited["data"].as_array().unwrap().len(), 1);

	let res = send_request(
		io.clone(),
		Method::GET,
		"http://lo/v1/models/openai/gpt-5.5",
	)
	.await;
	assert_eq!(res.status(), StatusCode::OK);
	let model: Value = serde_json::from_slice(&read_body_raw(res.into_body()).await).unwrap();
	assert_eq!(model["id"], "openai/gpt-5.5");
	assert_eq!(model["max_tokens"], 128000);

	let res = send_request(io, Method::GET, "http://lo/v1/models/missing").await;
	assert_eq!(res.status(), StatusCode::NOT_FOUND);
	// Entries without catalog metadata carry the config load time.
	for model in models["data"].as_array_mut().unwrap() {
		if ["local-model", "blend", "resilient"].contains(&model["id"].as_str().unwrap()) {
			model["created"] = json!(0);
		}
	}
	let listed = models["data"].as_array().unwrap();
	let described = |id: &str| {
		let mut model = listed.iter().find(|m| m["id"] == id).unwrap().clone();
		model.as_object_mut().unwrap().remove("id");
		model
	};
	assert_eq!(described("resilient")["max_tokens"], 64000);
	assert_eq!(described("resilient"), described("blend"));
	insta::assert_json_snapshot!(models);
}

#[tokio::test]
async fn llm_model_list_preferred_endpoints() {
	let config = r#"
llm:
  port: 0
  models:
  - name: gpt-5.5
    provider: openAI
  - name: text-embedding-3-small
    provider: openAI
  - name: gpt-decision
    provider: openAI
  - name: gpt-image-2
    provider: openAI
  - name: claude-sonnet-4-5
    provider: anthropic
  - name: gemini-2.5-flash
    provider: gemini
  - name: gemini-2.5-flash-image
    provider: gemini
  - name: gemini-decision-1
    provider: gemini
  - name: vertex/claude-sonnet-4-5
    provider: vertex
    params:
      model: claude-sonnet-4-5
      vertexProject: p
  - name: vertex/gemini-embedding-001
    provider: vertex
    params:
      model: gemini-embedding-001
      vertexProject: p
  - name: bedrock/claude-sonnet-4-5
    provider: bedrock
    params:
      model: anthropic.claude-sonnet-4-5
      awsRegion: us-east-1
  - name: bedrock/llama3
    provider: bedrock
    params:
      model: meta.llama3-70b-instruct-v1:0
      awsRegion: us-east-1
  - name: bedrock/titan-embed
    provider: bedrock
    params:
      model: amazon.titan-embed-text-v2:0
      awsRegion: us-east-1
  - name: azure/gpt-5.5
    provider: azure
    params:
      model: gpt-5.5
      azureResourceName: r
      azureResourceType: openAI
  - name: foundry/claude-sonnet-4-5
    provider: azure
    params:
      model: claude-sonnet-4-5
      azureResourceName: r
      azureResourceType: foundry
      azureProjectName: p
  - name: FLUX.1-schnell
    provider: togetherai
  - name: custom-embedder
    provider:
      custom:
        formats:
        - type: embeddings
    params:
      baseUrl: http://localhost:9999/v1
  - name: custom-everything
    provider:
      custom:
        formats:
        - type: completions
        - type: generateContent
        - type: anthropicTokenCount
        - type: geminiCountTokens
        - type: rerank
        - type: decisions
        - type: systemOne
        - type: realtime
    params:
      baseUrl: http://localhost:9999/v1
  virtualModels:
  - name: openai-and-azure
    routing:
      weighted:
        targets:
        - model: gpt-5.5
          weight: 1
        - model: azure/gpt-5.5
          weight: 1
"#;
	let mut t = setup_local_llm_config(config).await;
	Arc::get_mut(&mut t.pi).unwrap().model_catalog = agentgateway::llm::catalog::ModelCatalog::new(vec![
		agentgateway::ModelCatalogSource::Inline {
			inline: r#"{"metadata":{"generatedAt":"2099-01-01T00:00:00Z"},"providers":{
				"openai":{"models":{"gpt-5.5":{},"text-embedding-3-small":{"endpoints":["/embeddings"]},"gpt-decision":{"endpoints":["/decisions"]},"gpt-image-2":{"endpoints":["/images/generations","/images/edits"]}}},
				"gcp.gemini":{"models":{"gemini-2.5-flash":{},"gemini-2.5-flash-image":{"endpoints":["/images/generations","/images/edits"]},"gemini-decision-1":{"endpoints":[]}}},
				"gcp.vertex_ai":{"models":{"gemini-embedding-001":{"endpoints":["/embeddings"]}}},
				"aws.bedrock":{"models":{"anthropic.claude-sonnet-4-5":{"modalities":{"input":["text"],"output":["text"]}},"meta.llama3-70b-instruct-v1:0":{"modalities":{"input":["text"],"output":["text"]}},"amazon.titan-embed-text-v2:0":{}}},
				"togetherai":{"models":{"FLUX.1-schnell":{"endpoints":["/images/generations","/images/edits"]}}}
			}}"#.to_string(),
		},
	]).await.unwrap();
	let io = t.serve_http(strng::literal!("bind/0"));
	let res = send_request(io, Method::GET, "http://lo/v1/models").await;
	assert_eq!(res.status(), StatusCode::OK);
	let models: Value = serde_json::from_slice(&read_body_raw(res.into_body()).await).unwrap();
	let endpoints = models["data"]
		.as_array()
		.unwrap()
		.iter()
		.map(|m| {
			(
				m["id"].as_str().unwrap().to_string(),
				m["preferred_endpoints"].clone(),
			)
		})
		.collect::<std::collections::BTreeMap<_, _>>();
	insta::assert_json_snapshot!(endpoints);
}

#[tokio::test]
async fn llm_local_router_authorizes_models_by_cost_status() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: fast
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      model: priced
      baseUrl: http://{0}/v1
  - name: unlisted
    visibility: internal
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      baseUrl: http://{0}/v1
  - name: pre/*
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      baseUrl: http://{0}/v1
    transformation:
      model: llmRequest.model.stripPrefix("pre/")
  - name: mystery
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      baseUrl: http://{0}/v1
  - name: suffixed
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      model: priced
      baseUrl: http://{0}/v1
    transformation:
      model: llmRequest.model + "-v2"
  - name: "*"
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      baseUrl: http://{0}/v1
  virtualModels:
  - name: weighted
    routing:
      weighted:
        targets:
        - model: fast
          weight: 1
  - name: failover-priced
    routing:
      failover:
        targets:
        - model: fast
          priority: 0
  - name: failover-missing
    routing:
      failover:
        targets:
        - model: unlisted
          priority: 0
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	t.pi
		.model_catalog
		.replace_sources(vec![agentgateway::ModelCatalogSource::Inline {
			inline: r#"{"providers":{"openai":{"models":{"priced":{"rates":{"input":"1","output":"2"}},"free":{}}}}}"#
				.to_string(),
		}])
		.await
		.expect("inline catalog loads");
	let io = t.serve_http(strng::literal!("bind/0"));

	let models = list_models(io.clone(), &[]).await;
	for model in ["fast", "free", "priced", "pre/priced"] {
		assert!(models.iter().any(|m| m == model), "{model} listed");
	}
	for model in ["unknown", "unlisted", "mystery", "suffixed"] {
		assert!(!models.iter().any(|m| m == model), "{model} not listed");
	}
	let res = send_request(io.clone(), Method::GET, "http://lo/v1/models/unknown").await;
	assert_eq!(res.status(), StatusCode::NOT_FOUND);

	for (model, status) in [
		("priced", StatusCode::OK),
		("free", StatusCode::OK),
		("fast", StatusCode::OK),
		("unknown", StatusCode::FORBIDDEN),
		("pre/priced", StatusCode::OK),
		("pre/priced-2024-08-06", StatusCode::OK),
		("pre/unknown", StatusCode::FORBIDDEN),
		("mystery", StatusCode::FORBIDDEN),
		("suffixed", StatusCode::FORBIDDEN),
		("weighted", StatusCode::OK),
		("failover-priced", StatusCode::OK),
		("failover-missing", StatusCode::FORBIDDEN),
	] {
		let res = send_completions_with_model(io.clone(), model, &[]).await;
		assert_eq!(res.status(), status, "{model}");
	}
	assert_eq!(mock.received_requests().await.unwrap().len(), 7);
}

#[tokio::test]
async fn llm_local_router_cost_status_uses_overridden_model() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: overridden
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    overrides:
      model: priced
    params:
      baseUrl: http://{0}/v1
  - name: priced
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    overrides:
      model: unknown
    params:
      baseUrl: http://{0}/v1
  - name: both
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    overrides:
      model: priced
    params:
      model: unknown
      baseUrl: http://{0}/v1
  - name: both-unknown
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    overrides:
      model: unknown
    params:
      model: priced
      baseUrl: http://{0}/v1
  - name: transformed/*
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    overrides:
      model: unknown
    params:
      baseUrl: http://{0}/v1
    transformation:
      model: llmRequest.model.stripPrefix("transformed/")
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	t.pi
		.model_catalog
		.replace_sources(vec![agentgateway::ModelCatalogSource::Inline {
			inline:
				r#"{"providers":{"openai":{"models":{"priced":{"rates":{"input":"1","output":"2"}}}}}}"#
					.to_string(),
		}])
		.await
		.expect("inline catalog loads");
	let io = t.serve_http(strng::literal!("bind/0"));

	for (model, status) in [
		("overridden", StatusCode::OK),
		("priced", StatusCode::OK),
		("both", StatusCode::OK),
		("both-unknown", StatusCode::FORBIDDEN),
		("transformed/priced", StatusCode::OK),
	] {
		let res = send_completions_with_model(io.clone(), model, &[]).await;
		assert_eq!(res.status(), status, "{model}");
	}
	let upstream_models: Vec<_> = mock
		.received_requests()
		.await
		.expect("upstream requests")
		.iter()
		.map(|req| {
			serde_json::from_slice::<Value>(&req.body).expect("upstream request JSON")["model"].clone()
		})
		.collect();
	assert_eq!(
		upstream_models,
		vec!["priced", "unknown", "priced", "priced"]
	);
}

#[tokio::test]
async fn llm_local_router_cost_status_falls_back_to_requested_model() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: priced
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      model: my-deployment
      baseUrl: http://{0}/v1
  - name: unpriced
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus != "missing"'
    params:
      model: other-deployment
      baseUrl: http://{0}/v1
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	t.pi
		.model_catalog
		.replace_sources(vec![agentgateway::ModelCatalogSource::Inline {
			inline:
				r#"{"providers":{"openai":{"models":{"priced":{"rates":{"input":"1","output":"2"}}}}}}"#
					.to_string(),
		}])
		.await
		.expect("inline catalog loads");
	let io = t.serve_http(strng::literal!("bind/0"));

	for (model, status) in [
		("priced", StatusCode::OK),
		("unpriced", StatusCode::FORBIDDEN),
	] {
		let res = send_completions_with_model(io.clone(), model, &[]).await;
		assert_eq!(res.status(), status, "{model}");
	}
	let upstream_models: Vec<_> = mock
		.received_requests()
		.await
		.expect("upstream requests")
		.iter()
		.map(|req| {
			serde_json::from_slice::<Value>(&req.body).expect("upstream request JSON")["model"].clone()
		})
		.collect();
	assert_eq!(upstream_models, vec!["my-deployment"]);
}

#[tokio::test]
async fn llm_local_router_cost_status_matches_billing_for_virtual_models() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: weighted-target
    visibility: internal
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus == "exact"'
    params:
      model: missing-deployment
      baseUrl: http://{0}/v1
  - name: failover-target
    visibility: internal
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus == "exact"'
    overrides:
      model: free
    params:
      model: missing-deployment
      baseUrl: http://{0}/v1
  - name: priced-c
    provider: openAI
    authorization:
      rules:
      - 'llm.costStatus == "exact"'
    params:
      model: free
      baseUrl: http://{0}/v1
  virtualModels:
  - name: priced
    routing:
      weighted:
        targets:
        - model: weighted-target
          weight: 1
  - name: priced-b
    routing:
      failover:
        targets:
        - model: failover-target
          priority: 0
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	t.pi
		.model_catalog
		.replace_sources(vec![agentgateway::ModelCatalogSource::Inline {
			inline: r#"{"providers":{"openai":{"models":{"priced":{"rates":{"input":"1","output":"2"}},"priced-b":{"rates":{"input":"1","output":"2"}},"priced-c":{"rates":{"input":"1","output":"2"}},"free":{}}}}}"#
				.to_string(),
		}])
		.await
		.expect("inline catalog loads");
	let io = t.serve_http(strng::literal!("bind/0"));

	for (model, status) in [
		("priced", StatusCode::OK),
		("priced-b", StatusCode::FORBIDDEN),
		("priced-c", StatusCode::FORBIDDEN),
	] {
		let res = send_completions_with_model(io.clone(), model, &[]).await;
		assert_eq!(res.status(), status, "{model}");
	}
	let upstream_models: Vec<_> = mock
		.received_requests()
		.await
		.expect("upstream requests")
		.iter()
		.map(|req| {
			serde_json::from_slice::<Value>(&req.body).expect("upstream request JSON")["model"].clone()
		})
		.collect();
	assert_eq!(upstream_models, vec!["missing-deployment"]);
}

#[tokio::test]
async fn llm_local_router_handles_models_virtual_model_and_missing_model() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: real-model
    visibility: internal
    provider: openAI
    authorization:
      rules:
      - 'request.headers["x-model-auth"] == "yes"'
    params:
      baseUrl: http://{}/v1
    health:
      eviction: {{}}
      unhealthyExpression: 'response.code == 403'
  - name: prefix/*
    visibility: internal
    provider: openai
    params:
      baseUrl: http://{}/v1
    transformation:
      model: llmRequest.model.stripPrefix("prefix/")
  - name: direct-model
    provider: openAI
    authorization:
      rules:
      - 'request.headers["x-model-auth"] == "yes"'
    params:
      baseUrl: http://{}/v1
  virtualModels:
  - name: virtual-model
    routing:
      failover:
        targets:
        - model: real-model
          priority: 0
  - name: failover
    routing:
      failover:
        targets:
        - model: real-model
          priority: 0
        - model: prefix/without-prefix
          priority: 1
"#,
		mock.address(),
		mock.address(),
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	// check model list respects authorization
	{
		let model_ids = list_models(io.clone(), &[]).await;
		assert_eq!(model_ids, vec!["virtual-model", "failover"]);
		let model_ids = list_models(io.clone(), &[("x-model-auth", "yes")]).await;
		assert_eq!(model_ids, vec!["direct-model", "virtual-model", "failover"]);
	}

	// Virtual model
	{
		let res = send_completions_with_model(io.clone(), "virtual-model", &[]).await;
		assert_eq!(res.status(), StatusCode::FORBIDDEN);
		assert_eq!(
			mock
				.received_requests()
				.await
				.expect("upstream requests")
				.len(),
			0
		);

		let res =
			send_completions_with_model(io.clone(), "virtual-model", &[("x-model-auth", "yes")]).await;
		assert_eq!(res.status(), StatusCode::OK);

		let request = single_upstream_request(&mock).await;
		let upstream_body: Value =
			serde_json::from_slice(&request.body).expect("upstream request JSON");
		assert_eq!(upstream_body["model"], "real-model");
	}

	// Direct model
	{
		let res = send_completions_with_model(io.clone(), "direct-model", &[]).await;
		assert_eq!(res.status(), StatusCode::FORBIDDEN);
		assert_eq!(
			mock
				.received_requests()
				.await
				.expect("upstream requests")
				.len(),
			1
		);

		let res =
			send_completions_with_model(io.clone(), "direct-model", &[("x-model-auth", "yes")]).await;
		assert_eq!(res.status(), StatusCode::OK);
		let upstream_requests = mock.received_requests().await.expect("upstream requests");
		assert_eq!(upstream_requests.len(), 2);
		let upstream_body: Value =
			serde_json::from_slice(&upstream_requests[1].body).expect("upstream request JSON");
		assert_eq!(upstream_body["model"], "direct-model");
	}

	// Failover model
	{
		// First attempt: fails
		let res = send_completions_with_model(io.clone(), "failover", &[]).await;
		assert_eq!(res.status(), StatusCode::FORBIDDEN);
		assert_eq!(
			mock
				.received_requests()
				.await
				.expect("upstream requests")
				.len(),
			2
		);

		// Second attempt: failover to model without authz
		let res = send_completions_with_model(io.clone(), "failover", &[]).await;
		assert_eq!(res.status(), StatusCode::OK);
		let upstream_requests = mock.received_requests().await.expect("upstream requests");
		assert_eq!(upstream_requests.len(), 3);
		let upstream_body: Value =
			serde_json::from_slice(&upstream_requests[2].body).expect("upstream request JSON");
		// Model should be explicitly rewritten and have the prefix removed
		assert_eq!(upstream_body["model"], "without-prefix");
	}

	// Missing model
	{
		let res = send_completions_with_model(io, "missing-model", &[]).await;
		assert_eq!(res.status(), StatusCode::NOT_FOUND);
		let missing_body: Value =
			serde_json::from_slice(&read_body_raw(res.into_body()).await).expect("missing model JSON");
		assert_eq!(missing_body["error"]["code"], "model_not_found");
		assert_eq!(
			mock
				.received_requests()
				.await
				.expect("upstream requests")
				.len(),
			3
		);
	}
}

#[tokio::test]
async fn llm_policies_see_request_model() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let set = r#"
            x-request-model: llm.requestModel
            x-messages: string(llmRequest.messages.size())"#;
	// The AI backend reads them from a route policy; the model router from a provider policy,
	// which is only known once the model is resolved.
	let config = format!(
		r#"
gateways:
  default:
    port: 0
routes:
- hostnames: [ai.example]
  policies:
    transformations:
      request:
        set:{set}
  backends:
  - ai:
      name: ai
      hostOverride: {addr}
      provider:
        openAI:
          model: upstream-model
llm:
  models:
  - name: router-model
    provider: openAI
    params:
      model: upstream-model
      baseUrl: http://{addr}/v1
    requestTransformation:
      set:{set}
"#,
		addr = mock.address(),
	);
	let t = setup_local_llm_config(&config).await;

	for (host, model, encoding) in [
		("ai.example", "ai-model", None),
		("ai.example", "identity-model", Some("identity")),
		("lo", "router-model", None),
	] {
		let mut req = RequestBuilder::new(Method::POST, &format!("http://{host}/v1/chat/completions"));
		if let Some(encoding) = encoding {
			req = req.header(header::CONTENT_ENCODING, encoding);
		}
		let res = req
			.body(Body::from(completions_request_body_with_model(model)))
			.send(t.serve_http(strng::literal!("bind/0")))
			.await
			.expect("completions request");
		assert_eq!(res.status(), StatusCode::OK, "{model}");
	}
	let got: Vec<_> = mock
		.received_requests()
		.await
		.expect("request recording should be enabled")
		.iter()
		.map(|req| {
			let body: Value = serde_json::from_slice(&req.body).unwrap();
			(
				req.headers["x-request-model"].to_str().unwrap().to_string(),
				req.headers["x-messages"].to_str().unwrap().to_string(),
				body["model"].as_str().unwrap().to_string(),
			)
		})
		.collect();
	let want = |model: &str| {
		(
			model.to_string(),
			"2".to_string(),
			"upstream-model".to_string(),
		)
	};
	assert_eq!(
		got,
		vec![
			want("ai-model"),
			want("identity-model"),
			want("router-model")
		]
	);
}

#[tokio::test]
async fn llm_conditional_virtual_model_no_match_returns_json_error() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: real-model
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{}/v1
  virtualModels:
  - name: public-model
    routing:
      conditional:
        targets:
        - model: real-model
          when: request.headers["x-use-model"] == "true"
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));
	let res = send_completions_with_model(io, "public-model", &[]).await;

	assert_eq!(res.status(), StatusCode::BAD_REQUEST);
	let body: Value =
		serde_json::from_slice(&read_body_raw(res.into_body()).await).expect("error JSON");
	assert_eq!(body["error"]["code"], "virtual_model_no_matching_target");
	assert_eq!(body["error"]["type"], "invalid_request_error");
	assert_eq!(
		mock
			.received_requests()
			.await
			.expect("upstream requests")
			.len(),
		0
	);
}

#[tokio::test]
async fn llm_nested_virtual_models() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: fast
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{0}/v1
    transformation:
      max_tokens: "256"
  - name: other
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{0}/v1
  virtualModels:
  - name: entry
    routing:
      conditional:
        targets:
        - model: pool
          when: request.headers["x-route"] == "pool"
        - model: other
  - name: pool
    routing:
      weighted:
        targets:
        - model: fast
          weight: 1
  # Shadows the concrete model of the same name.
  - name: fast
    routing:
      weighted:
        targets:
        - model: fast
          weight: 1
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	for (model, headers) in [
		("entry", &[("x-route", "pool")][..]),
		("entry", &[][..]),
		("fast", &[][..]),
	] {
		let res = send_completions_with_model(io.clone(), model, headers).await;
		assert_eq!(res.status(), StatusCode::OK);
	}

	let got = mock
		.received_requests()
		.await
		.expect("upstream requests")
		.iter()
		.map(|request| {
			let body: Value = serde_json::from_slice(&request.body).expect("upstream request JSON");
			(body["model"].clone(), body["max_tokens"].clone())
		})
		.collect::<Vec<_>>();
	assert_eq!(
		got,
		vec![
			(json!("fast"), json!(256)),
			(json!("other"), Value::Null),
			(json!("fast"), json!(256)),
		]
	);
}

#[tokio::test]
async fn llm_model_router_handles_multipart_audio_detect_request() {
	let mock = body_mock(br#"{"text":"Hello world","usage":{"type":"duration","seconds":9}}"#).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: openai/*
    provider: openAI
    transformation:
      model: llmRequest.model.stripPrefix("openai/")
    params:
      baseUrl: http://{}/v1
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));
	let body = multipart_audio_body("openai/audio-model");

	let res = send_multipart_audio(io.clone(), body.clone()).await;
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/v1/audio/transcriptions"
	);
	assert_multipart_audio_body(&request.body, "audio-model").await;

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", "/v1/audio/transcriptions"),
		("gen_ai.request.model", "audio-model"),
	])
	.await
	.unwrap();
	let want = json!({
		"gen_ai.provider.name": "openai",
		"gen_ai.operation.name": "transcription",
		"gen_ai.request.model": "audio-model",
		"gen_ai.usage.audio_seconds": 9.0
	});
	assert!(is_json_subset(&want, &log), "want={want:#?} got={log:#?}");
}

#[tokio::test]
async fn llm_detect_reads_usage_from_unrequested_event_stream() {
	// The client did not set `stream`, so only the response content type marks this as a stream.
	let mock = MockServer::start().await;
	Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(ResponseTemplate::new(StatusCode::OK.as_u16()).set_body_raw(
			concat!(
				"data: {\"type\":\"image_generation.partial_image\",\"b64_json\":\"AAAA\"}\n\n",
				"data: {\"type\":\"image_generation.completed\",\"b64_json\":\"AAAA\",\"usage\":{",
				"\"input_tokens\":14,\"output_tokens\":45,\"total_tokens\":59,",
				"\"input_tokens_details\":{\"text_tokens\":14,\"image_tokens\":0}}}\n\n",
			),
			"text/event-stream",
		))
		.mount(&mock)
		.await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: stream-model
    provider: openAI
    params:
      baseUrl: http://{}/v1
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = RequestBuilder::new(Method::POST, "http://lo/v1/images/generations")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(r#"{"model":"stream-model","prompt":"a cat"}"#))
		.send(io)
		.await
		.expect("image generation request");
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", "/v1/images/generations"),
		("gen_ai.request.model", "stream-model"),
	])
	.await
	.unwrap();
	let want = json!({
		"gen_ai.operation.name": "image_generation",
		"gen_ai.usage.input_tokens": 14,
		"gen_ai.usage.output_tokens": 45
	});
	assert!(is_json_subset(&want, &log), "want={want:#?} got={log:#?}");
}

#[tokio::test]
async fn llm_model_router_prices_mistral_ocr_pages() {
	// Mistral Document AI returns no token usage at all, /v1/ocr must resolve
	// to the detect route so usage extraction and catalog pricing run.
	let ocr_response = br#"{
		"pages": [
			{"index": 0, "markdown": "Title", "images": [], "dimensions": {"dpi": 200}},
			{"index": 1, "markdown": "body", "images": [], "dimensions": {"dpi": 200}}
		],
		"model": "mistral-ocr-latest",
		"usage_info": {"pages_processed": 4, "doc_size_bytes": 145349}
	}"#;
	let mock = body_mock(ocr_response).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: mistral-ocr-latest
    provider: openAI
    params:
      baseUrl: http://{}/v1
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	t.pi
		.model_catalog
		.replace_sources(vec![agentgateway::ModelCatalogSource::Inline {
			inline: r#"{"providers":{"openai":{"models":{"mistral-ocr-latest":{"rates":{"perPage":"0.005"}}}}}}"#
				.to_string(),
		}])
		.await
		.expect("inline catalog loads");
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = RequestBuilder::new(Method::POST, "http://lo/v1/ocr")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(
			br#"{"model":"mistral-ocr-latest","document":{"type":"document_url","document_url":"https://example.com/doc.pdf"}}"#
				.to_vec(),
		))
		.send(io.clone())
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/v1/ocr"
	);

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", "/v1/ocr"),
	])
	.await
	.unwrap();
	// 4 pages at $0.005/page
	let want = json!({
		"gen_ai.provider.name": "openai",
		"gen_ai.response.model": "mistral-ocr-latest",
		"agw.ai.usage.cost.total": "0.020"
	});
	assert!(is_json_subset(&want, &log), "want={want:#?} got={log:#?}");
}

#[tokio::test]
async fn llm_model_router_rewrites_path_model() {
	let mock = body_mock(llm_body!("response/bedrock/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: internal-model
    visibility: internal
    provider: bedrock
    params:
      awsRegion: us-east-1
      hostOverride: "{}"
      pathPrefix: /
    transformation:
      model: '"global.openai.gpt-5.6-luna"'
  virtualModels:
  - name: gpt-5.6-luna
    routing:
      failover:
        targets:
        - model: internal-model
          priority: 0
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));
	let body = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}]});
	let res = RequestBuilder::new(
		Method::POST,
		"http://lo/model/gpt-5.6-luna/converse?trace=true",
	)
	.json(&body)
	.send(io)
	.await
	.unwrap();
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		request.url.path(),
		"/model/global.openai.gpt-5.6-luna/converse"
	);
	assert_eq!(request.url.query(), Some("trace=true"));
	assert_eq!(request.body_json::<Value>().unwrap(), body);
}

#[tokio::test]
async fn llm_model_router_provider_policy_sees_body_of_path_model_request() {
	let mock = body_mock(llm_body!("response/bedrock/basic.json")).await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: path-model
    provider: bedrock
    params:
      awsRegion: us-east-1
      hostOverride: "{}"
      pathPrefix: /
    requestTransformation:
      set:
        x-has-secret: string(string(request.body).contains('secret'))
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let res = RequestBuilder::new(Method::POST, "http://lo/model/path-model/converse")
		.json(&json!({"messages": [{"role": "user", "content": [{"text": "secret"}]}]}))
		.send(t.serve_http(strng::literal!("bind/0")))
		.await
		.unwrap();
	assert_eq!(res.status(), StatusCode::OK);

	let request = single_upstream_request(&mock).await;
	assert_eq!(request.headers["x-has-secret"], "true");
}

#[tokio::test]
async fn llm_model_router_rewrites_multipart_virtual_model() {
	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: real-model
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{}/v1
    passthrough: detect
  virtualModels:
  - name: public-model
    routing:
      weighted:
        targets:
        - model: real-model
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = send_multipart_audio(io, multipart_audio_body("public-model")).await;
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 1);
	assert_multipart_audio_body(&requests[0].body, "real-model").await;
}

#[tokio::test]
async fn llm_model_router_applies_provider_model_to_opaque_multipart() {
	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: public-model
    provider: openAI
    params:
      baseUrl: http://{}/v1
      model: upstream-model
    passthrough: opaque
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = send_multipart_audio(io, multipart_audio_body("public-model")).await;
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 1);
	assert_multipart_audio_body(&requests[0].body, "upstream-model").await;
}

#[tokio::test]
async fn llm_model_router_prefers_provider_model_after_multipart_virtual_routing() {
	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: routed-model
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{}/v1
      model: upstream-model
    passthrough: detect
  virtualModels:
  - name: public-model
    routing:
      weighted:
        targets:
        - model: routed-model
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = send_multipart_audio(io, multipart_audio_body("public-model")).await;
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 1);
	assert_multipart_audio_body(&requests[0].body, "upstream-model").await;
}

#[tokio::test]
async fn llm_model_router_rewrites_failover_virtual_multipart_model() {
	let mock = body_mock(include_bytes!(
		"../../../llm/src/tests/response/completions/basic.json"
	))
	.await;
	let config = format!(
		r#"
llm:
  port: 0
  models:
  - name: real-model
    visibility: internal
    provider: openAI
    params:
      baseUrl: http://{}/v1
    passthrough: opaque
  virtualModels:
  - name: public-model
    routing:
      failover:
        targets:
        - model: real-model
          priority: 0
"#,
		mock.address()
	);
	let t = setup_local_llm_config(&config).await;
	let io = t.serve_http(strng::literal!("bind/0"));

	let res = send_multipart_audio(io, multipart_audio_body("public-model")).await;
	assert_eq!(res.status(), StatusCode::OK);
	let _ = read_body_raw(res.into_body()).await;

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 1);
	assert_multipart_audio_body(&requests[0].body, "real-model").await;
}

#[tokio::test]
async fn llm_custom_rerank() {
	let mock = body_mock(llm_body!("response/cohere/rerank.json")).await;
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		name: "default".into(),
		provider: AIProvider::Custom(custom::Provider {
			model_override: None,
			provider_override: None,
			formats: vec![custom::ProviderFormatConfig {
				format: custom::ProviderFormat::Rerank,
				path: None,
			}],
		}),
		host_override: Some(Target::Address(*mock.address())),
		path_override: None,
		path_prefix: None,
		tokenize: false,
		policies: serde_json::from_value(json!({
			"ai": {"routes": {"/v1/rerank": "rerank"}}
		}))
		.unwrap(),
	};
	let (mock, _bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/rerank",
		llm_body!("requests/rerank/basic.json"),
	)
	.await;
	assert_eq!(res.status(), 200);
	let body: Value = serde_json::from_slice(&read_body_raw(res.into_body()).await).unwrap();
	assert_eq!(body["results"][0]["index"], 2);
	assert_eq!(body["results"][0]["relevance_score"], 0.91);

	let request = single_upstream_request(&mock).await;
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(
		upstream_body["query"],
		"What is the capital of the United States?"
	);
	assert_eq!(upstream_body["documents"].as_array().unwrap().len(), 3);
}

fn setup_custom_llm_provider_backend_mock(
	mock: MockServer,
	supported_formats: Vec<custom::ProviderFormat>,
) -> (MockServer, TestBind, MemoryClient) {
	setup_custom_llm_provider_backend_mock_with_formats(
		mock,
		supported_formats
			.into_iter()
			.map(|format| custom::ProviderFormatConfig { format, path: None })
			.collect(),
	)
}

fn setup_custom_llm_provider_backend_mock_with_formats(
	mock: MockServer,
	formats: Vec<custom::ProviderFormatConfig>,
) -> (MockServer, TestBind, MemoryClient) {
	let backend_name = "custom-ai";
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_bind(simple_bind())
		.with_raw_backend(custom_llm_backend_with_formats(
			backend_name,
			SimpleBackendReference::InlineBackend(Target::Address(*mock.address())),
			formats,
		));
	let mut route = basic_named_route(strng::format!("/{backend_name}"));
	route
		.inline_policies
		.push(TrafficPolicy::AI(Arc::new(agentgateway::llm::Policy {
			routes: [
				(
					strng::new("/v1/messages"),
					agentgateway::llm::RouteType::Messages,
				),
				(
					strng::new("/v1/chat/completions"),
					agentgateway::llm::RouteType::Completions,
				),
			]
			.into_iter()
			.collect(),
			..Default::default()
		})));
	let t = t.with_route(route);
	let io = t.serve_http(BIND_KEY);
	(mock, t, io)
}

#[tokio::test]
async fn llm_custom_provider_routes_to_provider_backend() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Completions]);

	let res = send_completions_with_model(io, "replaceme", &[]).await;
	assert_eq!(res.status(), 200);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/v1/chat/completions"
	);
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(upstream_body["model"], "replaceme");
}

#[tokio::test]
async fn llm_custom_provider_uses_upstream_route_fallback() {
	let mock = body_mock(llm_body!("response/anthropic/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Messages]);

	let res = send_completions_with_model(io, "replaceme", &[]).await;
	assert_eq!(res.status(), 200);
	let response_body: Value =
		serde_json::from_slice(&read_body_raw(res.into_body()).await).expect("response is JSON");
	assert_eq!(response_body["object"], "chat.completion");
	assert_eq!(response_body["usage"]["prompt_tokens"], 40);
	assert_eq!(response_body["usage"]["completion_tokens"], 21);

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/v1/messages"
	);
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(upstream_body["system"], "You are a helpful assistant.");
	assert_eq!(upstream_body["messages"][0]["role"], "user");
}

#[tokio::test]
async fn llm_custom_provider_messages_to_responses_for_responses_only_backend() {
	let mock = body_mock(llm_body!("response/responses/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Responses]);

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/messages",
		llm_body!("requests/messages/basic.json"),
	)
	.await;
	let status = res.status();
	let body = read_body_raw(res.into_body()).await;
	assert_eq!(
		status,
		200,
		"unexpected response body: {}",
		String::from_utf8_lossy(&body)
	);
	let response_body: Value = serde_json::from_slice(&body).expect("response is JSON");
	assert_eq!(response_body["type"], "message");
	assert_eq!(response_body["content"][0]["type"], "text");

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/v1/responses"
	);
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert_eq!(upstream_body["model"], "claude-sonnet-4-20250514");
	assert_eq!(upstream_body["input"][0]["type"], "message");
	assert_eq!(upstream_body["input"][0]["role"], "user");
	assert_eq!(
		upstream_body["input"][0]["content"][0]["type"],
		"input_text"
	);
	assert_eq!(
		upstream_body["input"][0]["content"][0]["text"],
		"Hello, world"
	);
}

#[tokio::test]
async fn llm_custom_provider_messages_to_responses_accepts_cache_control() {
	let mock = body_mock(llm_body!("response/responses/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Responses]);

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/messages",
		llm_body!("requests/messages/cache_control_responses.json"),
	)
	.await;
	let status = res.status();
	let body = read_body_raw(res.into_body()).await;
	assert_eq!(
		status,
		200,
		"unexpected response body: {}",
		String::from_utf8_lossy(&body)
	);
	let response_body: Value = serde_json::from_slice(&body).expect("response is JSON");
	assert_eq!(response_body["type"], "message");

	let request = single_upstream_request(&mock).await;
	let upstream_body: Value =
		serde_json::from_slice(&request.body).expect("upstream request should be JSON");
	assert!(
		upstream_body["input"]
			.as_array()
			.expect("Responses input should be an array")
			.iter()
			.filter_map(|item| item.get("content"))
			.flat_map(|content| content.as_array().into_iter().flatten())
			.any(|part| part.get("prompt_cache_breakpoint").is_some())
	);
}

#[tokio::test]
async fn llm_custom_provider_uses_format_path_override() {
	let mock = body_mock(llm_body!("response/anthropic/basic.json")).await;
	let (mock, _bind, io) = setup_custom_llm_provider_backend_mock_with_formats(
		mock,
		vec![custom::ProviderFormatConfig {
			format: custom::ProviderFormat::Messages,
			path: Some(strng::literal!("/api/messages")),
		}],
	);

	let res = send_completions_with_model(io, "replaceme", &[]).await;
	assert_eq!(res.status(), 200);
	let _ = read_body_raw(res.into_body()).await;

	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterPath],
		"/api/messages"
	);
}

#[tokio::test]
async fn llm_custom_provider_rejects_unsupported_format_before_upstream_call() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Embeddings]);

	let res = send_completions_with_model(io, "replaceme", &[]).await;
	assert_eq!(res.status(), 400);
	let body = read_body_raw(res.into_body()).await;
	assert!(
		String::from_utf8_lossy(&body)
			.contains("unsupported conversion: from Completions to provider custom"),
		"unexpected response body: {}",
		String::from_utf8_lossy(&body)
	);

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 0);
}

#[tokio::test]
async fn llm_rejects_unsupported_request_encoding_as_client_error() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Completions]);

	let res = send_completions_with_model(
		io,
		"replaceme",
		&[(header::CONTENT_ENCODING.as_str(), "snappy")],
	)
	.await;
	assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

	let requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 0);
}

#[tokio::test]
async fn llm_maps_unsupported_upstream_response_encoding_to_bad_gateway() {
	let response_body = llm_body!("response/completions/basic.json");
	let mock = MockServer::start().await;
	Mock::given(wiremock::matchers::path_regex("/.*"))
		.respond_with(
			ResponseTemplate::new(StatusCode::OK.as_u16())
				.insert_header(header::CONTENT_ENCODING.as_str(), "snappy")
				.set_body_raw(response_body, "application/json"),
		)
		.mount(&mock)
		.await;
	let (_mock, _bind, io) =
		setup_custom_llm_provider_backend_mock(mock, vec![custom::ProviderFormat::Completions]);

	let res = send_completions_with_model(io, "replaceme", &[]).await;
	assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
}

async fn recv_rate_limit_request(
	requests: &mut mpsc::UnboundedReceiver<
		agentgateway::http::remoteratelimit::proto::RateLimitRequest,
	>,
) -> agentgateway::http::remoteratelimit::proto::RateLimitRequest {
	tokio::time::timeout(Duration::from_secs(1), requests.recv())
		.await
		.expect("timed out waiting for rate limit request")
		.expect("rate limit request sender should be open")
}

fn completions_request_body(streaming: bool) -> Vec<u8> {
	let mut body: Value = serde_json::from_slice(llm_body!("requests/completions/basic.json"))
		.expect("request fixture should be valid JSON");
	if streaming {
		body["stream"] = json!(true);
	}
	serde_json::to_vec(&body).expect("request fixture should serialize")
}

fn completions_request_body_with_model(model: &str) -> Vec<u8> {
	let mut body: Value = serde_json::from_slice(llm_body!("requests/completions/basic.json"))
		.expect("request fixture should be valid JSON");
	body["model"] = json!(model);
	serde_json::to_vec(&body).expect("request fixture should serialize")
}

fn multipart_audio_body(model: &str) -> Vec<u8> {
	format!(
		concat!(
			"--audio-boundary\r\n",
			"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n",
			"Content-Type: audio/wav\r\n",
			"\r\n",
			"fake-audio-public-model-bytes\r\n",
			"--audio-boundary\r\n",
			"Content-Disposition: form-data; name=\"model\"\r\n",
			"\r\n",
			"{}\r\n",
			"--audio-boundary--\r\n",
		),
		model,
	)
	.into_bytes()
}

async fn assert_multipart_audio_body(body: &[u8], expected_model: &str) {
	let stream = futures_util::stream::once(std::future::ready(Ok::<bytes::Bytes, multer::Error>(
		bytes::Bytes::copy_from_slice(body),
	)));
	let mut multipart = multer::Multipart::new(stream, "audio-boundary");
	let mut saw_file = false;
	let mut saw_model = false;
	while let Some(field) = multipart
		.next_field()
		.await
		.expect("upstream multipart body should parse")
	{
		match field.name() {
			Some("file") => {
				assert_eq!(field.file_name(), Some("audio.wav"));
				assert_eq!(field.content_type().map(|v| v.as_ref()), Some("audio/wav"));
				assert_eq!(
					field
						.bytes()
						.await
						.expect("file field should read")
						.as_ref(),
					b"fake-audio-public-model-bytes"
				);
				saw_file = true;
			},
			Some("model") => {
				assert_eq!(
					field.text().await.expect("model field should read"),
					expected_model
				);
				saw_model = true;
			},
			name => panic!("unexpected multipart field {name:?}"),
		}
	}
	assert!(saw_file, "multipart body should include the file field");
	assert!(saw_model, "multipart body should include the model field");
}

async fn send_multipart_audio(io: MemoryClient, body: Vec<u8>) -> Response {
	RequestBuilder::new(Method::POST, "http://lo/v1/audio/transcriptions")
		.header(
			header::CONTENT_TYPE,
			"multipart/form-data; boundary=audio-boundary",
		)
		.body(Body::from(body))
		.send(io)
		.await
		.expect("multipart audio request")
}

async fn send_completions_with_model(
	io: MemoryClient,
	model: &str,
	headers: &[(&str, &str)],
) -> Response {
	let request_body = completions_request_body_with_model(model);
	let mut request = RequestBuilder::new(Method::POST, "http://lo/v1/chat/completions");
	for (key, value) in headers {
		request = request.header(*key, *value);
	}
	request
		.body(Body::from(request_body))
		.send(io)
		.await
		.expect("completions request")
}

async fn list_models(io: MemoryClient, headers: &[(&str, &str)]) -> Vec<String> {
	let res = if headers.is_empty() {
		send_request(io, Method::GET, "http://lo/v1/models").await
	} else {
		send_request_headers(io, Method::GET, "http://lo/v1/models", headers).await
	};
	assert_eq!(res.status(), StatusCode::OK);
	let models: Value =
		serde_json::from_slice(&read_body_raw(res.into_body()).await).expect("models JSON");
	assert_eq!(models["object"], "list");
	models["data"]
		.as_array()
		.expect("model list")
		.iter()
		.map(|model| model["id"].as_str().expect("model id").to_string())
		.collect()
}

async fn single_upstream_request(mock: &MockServer) -> wiremock::Request {
	let mut requests = mock
		.received_requests()
		.await
		.expect("request recording should be enabled");
	assert_eq!(requests.len(), 1);
	requests.pop().unwrap()
}

#[rstest::rstest]
#[case::retry_after(false)]
#[case::denial_after_allowed_check(true)]
#[tokio::test]
async fn llm_remote_ratelimit_response(#[case] check_requests: bool) {
	use agentgateway::http::remoteratelimit::proto;
	use proto::rate_limit_response::rate_limit::Unit;
	use proto::rate_limit_response::{Code, DescriptorStatus, RateLimit};

	struct RateLimitHeaders;

	#[async_trait::async_trait]
	impl ratelimitmock::Handler for RateLimitHeaders {
		async fn should_rate_limit(
			&mut self,
			request: &proto::RateLimitRequest,
		) -> Result<proto::RateLimitResponse, tonic::Status> {
			let statuses: Vec<_> = request
				.descriptors
				.iter()
				.map(|descriptor| {
					let (code, limit, remaining, reset, unit) = match descriptor.entries[0].key.as_str() {
						"requests" => (Code::Ok, 60, 56, 12, Unit::Minute),
						"tokens" => (Code::OverLimit, 100, 0, 38, Unit::Minute),
						"spend" => (Code::OverLimit, 1000, 0, 2712, Unit::Hour),
						key => panic!("unexpected descriptor: {key}"),
					};
					DescriptorStatus {
						code: code as i32,
						current_limit: Some(RateLimit {
							name: descriptor.entries[0].key.clone(),
							requests_per_unit: limit,
							unit: unit as i32,
						}),
						limit_remaining: remaining,
						duration_until_reset: Some(prost_types::Duration {
							seconds: reset,
							nanos: 0,
						}),
						..Default::default()
					}
				})
				.collect();
			Ok(proto::RateLimitResponse {
				overall_code: if statuses.iter().any(|s| s.code == Code::OverLimit as i32) {
					Code::OverLimit
				} else {
					Code::Ok
				} as i32,
				statuses,
				..Default::default()
			})
		}
	}

	let rate_limit = ratelimitmock::RateLimitMock::new(|| RateLimitHeaders)
		.spawn()
		.await;
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let (mock, mut bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
		"{}",
	);
	let mut descriptors = vec![
		json!({"entries": [{"key": "tokens", "value": "\"model\""}], "type": "tokens"}),
		json!({"entries": [{"key": "spend", "value": "\"user\""}], "type": "tokens"}),
	];
	if check_requests {
		descriptors.insert(
			0,
			json!({
				"entries": [{"key": "requests", "value": "\"user\""}], "type": "requests"
			}),
		);
	}
	bind
		.attach_route_policy(json!({
			"remoteRateLimit": {
				"domain": "llm",
				"host": rate_limit.address.to_string(),
				"descriptors": descriptors,
			}
		}))
		.await;

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo",
		&completions_request_body(false),
	)
	.await;
	assert!(mock.received_requests().await.unwrap().is_empty());
	// Envoy's advisory selection keeps the first descriptor on a remaining-count tie.
	// Retry-After must instead wait for every denied window, and an earlier allowed
	// request check must not overwrite either set of denial headers.
	assert_eq!(
		json!({
			"status": res.status().as_u16(),
			"limit": res.hdr("x-ratelimit-limit"),
			"remaining": res.hdr("x-ratelimit-remaining"),
			"reset": res.hdr("x-ratelimit-reset"),
			"retry-after": res.headers().get(header::RETRY_AFTER).map(|v| v.to_str().unwrap()),
		}),
		json!({
			"status": 429,
			"limit": "100",
			"remaining": "0",
			"reset": "38",
			"retry-after": "2712",
		})
	);
}

async fn assert_llm_remote_rate_limit_cost(
	response_body: &[u8],
	request_body: &[u8],
	expected_cost: u64,
) {
	let (rate_limit_tx, mut rate_limit_rx) = mpsc::unbounded_channel();
	let rate_limit = ratelimitmock::RateLimitMock::new({
		let rate_limit_tx = rate_limit_tx.clone();
		move || RecordingRateLimit {
			requests: rate_limit_tx.clone(),
		}
	})
	.spawn()
	.await;

	let mock = body_mock(response_body).await;
	let (_mock, mut bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
		"{}",
	);
	bind
		.attach_route_policy(json!({
			"remoteRateLimit": {
				"domain": "llm",
				"host": rate_limit.address.to_string(),
				"descriptors": [{
					"entries": [{
						"key": "model",
						"value": "\"model\"",
					}],
					"type": "tokens",
					"cost": "llm.outputTokens * uint(1000) + llm.inputTokens",
				}],
			},
		}))
		.await;

	let res = send_request_body(io, Method::POST, "http://lo", request_body).await;
	assert_eq!(res.status(), 200);
	let _ = read_body_raw(res.into_body()).await;

	let initial_request = recv_rate_limit_request(&mut rate_limit_rx).await;
	let amend_request = recv_rate_limit_request(&mut rate_limit_rx).await;
	assert_eq!(initial_request.domain, "llm");
	assert_eq!(amend_request.domain, "llm");

	let initial = initial_request.descriptors.first().unwrap();
	assert_eq!(initial.entries[0].key, "model");
	assert_eq!(initial.entries[0].value, "model");
	assert_eq!(initial.hits_addend, Some(0));

	let amend = amend_request.descriptors.first().unwrap();
	assert_eq!(amend.entries[0].key, "model");
	assert_eq!(amend.entries[0].value, "model");
	assert_eq!(amend.hits_addend, Some(expected_cost));
}

#[tokio::test]
async fn llm_remote_rate_limit_cost_amends_response_tokens() {
	assert_llm_remote_rate_limit_cost(
		llm_body!("response/completions/basic.json"),
		&completions_request_body(false),
		23017,
	)
	.await;
}

#[tokio::test]
async fn llm_streaming_remote_rate_limit_cost_amends_response_tokens() {
	assert_llm_remote_rate_limit_cost(
		llm_body!("response/completions/stream.json"),
		&completions_request_body(true),
		286018,
	)
	.await;
}

#[rstest::rstest]
#[case::drops_translated_query(None, None, "/v1/messages")]
#[case::path_override(Some("/custom/chat/completions"), None, "/custom/chat/completions")]
#[case::path_prefix(None, Some("/v1/custom/"), "/v1/custom/responses")]
#[tokio::test]
async fn llm_openai_messages_translation_with_host_override_path_behavior(
	#[case] path_override: Option<&str>,
	#[case] path_prefix: Option<&str>,
	#[case] expected_url: &str,
) {
	let mock = body_mock(llm_body!("response/responses/basic.json")).await;
	let provider = agentgateway::test_helpers::proxymock::llm_named_provider(
		&mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
	);
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		path_override: path_override.map(strng::new),
		path_prefix: path_prefix.map(strng::new),
		..provider
	};
	let (mock, mut bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	bind
		.attach_route_policy(json!({
			"ai": {
				"routes": {
					"/v1/chat/completions": "completions",
					"/v1/messages": "messages"
				}
			}
		}))
		.await;

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/messages?trace=repro",
		llm_body!("requests/messages/basic.json"),
	)
	.await;

	assert_eq!(res.status(), 200);
	let upstream = single_upstream_request(&mock).await;
	assert_eq!(
		&upstream.url[Position::BeforePath..Position::AfterQuery],
		expected_url
	);
}

#[tokio::test]
async fn llm_final_transformation_applies_after_messages_translation() {
	let mock = body_mock(llm_body!("response/responses/basic.json")).await;
	let (mock, mut bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
		"{}",
	);
	bind
		.attach_route_policy(json!({
			"ai": {
				"routes": { "/v1/messages": "messages" },
				"finalTransformations": {
					// Drop the converted tools.
					"tools": r#"fail("remove")"#,
					// Observe the converted input list.
					"converted_message_count": "llmRequest.input.size()"
				}
			}
		}))
		.await;

	let res = send_request_body(
		io,
		Method::POST,
		"http://lo/v1/messages",
		br#"{
			"model": "gpt-4o",
			"max_tokens": 64,
			"system": "be brief",
			"messages": [{"role": "user", "content": "hello"}],
			"tools": [{
				"name": "get_weather",
				"description": "Look up the weather",
				"input_schema": {
					"type": "object",
					"properties": {"city": {"type": "string"}},
					"required": ["city"]
				}
			}]
		}"#,
	)
	.await;

	assert_eq!(res.status(), 200);
	let request = single_upstream_request(&mock).await;
	let upstream_body: Value = serde_json::from_slice(&request.body).expect("upstream request JSON");

	// The request really was converted to Responses format.
	assert_eq!(upstream_body["instructions"], json!("be brief"));
	// Indexing yields Null for a missing key, so assert on key presence.
	assert!(
		upstream_body.get("tools").is_none(),
		"tools should be removed, got: {upstream_body}"
	);
	assert_eq!(upstream_body["converted_message_count"], json!(1));
}

#[rstest::rstest]
#[case::preserves_path(None, "/v1/models", "/v1/models")]
#[case::path_prefix(Some("/openai/v1"), "/v1/models", "/openai/v1/models")]
#[case::path_prefix_with_query(
	Some("/openai/v1"),
	"/v1/models?foo=bar",
	"/openai/v1/models?foo=bar"
)]
#[case::path_prefix_non_default_path(Some("/openai/v1"), "/foo", "/openai/v1/foo")]
#[tokio::test]
async fn llm_openai_passthrough_applies_path_prefix(
	#[case] path_prefix: Option<&str>,
	#[case] request_path: &str,
	#[case] expected_url: &str,
) {
	let mock = body_mock(b"{}").await;
	let provider = agentgateway::test_helpers::proxymock::llm_named_provider(
		&mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		false,
	);
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		path_prefix: path_prefix.map(strng::new),
		..provider
	};
	let (mock, mut bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	bind
		.attach_route_policy(json!({
			"ai": {
				"routes": {
					"*": "passthrough"
				}
			}
		}))
		.await;

	let res = send_request(io, Method::GET, &format!("http://lo{request_path}")).await;

	assert_eq!(res.status(), 200);
	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterQuery],
		expected_url
	);
}

// Providers without a DEFAULT_BASE_PATH (e.g. Gemini) prepend pathPrefix to the
// full incoming path rather than replacing /v1.
#[rstest::rstest]
#[case::preserves_path(None, "/some/path", "/some/path")]
#[case::path_prefix(Some("/my/prefix"), "/some/path", "/my/prefix/some/path")]
#[tokio::test]
async fn llm_non_openai_passthrough_prepends_path_prefix(
	#[case] path_prefix: Option<&str>,
	#[case] request_path: &str,
	#[case] expected_url: &str,
) {
	let mock = body_mock(b"{}").await;
	let provider = agentgateway::test_helpers::proxymock::llm_named_provider(
		&mock,
		AIProvider::Gemini(gemini::Provider {
			model_override: None,
		}),
		false,
	);
	let provider = agentgateway::types::local::LocalNamedAIProvider {
		path_prefix: path_prefix.map(strng::new),
		..provider
	};
	let (mock, mut bind, io) = setup_llm_named_provider_mock(mock, provider, "{}");
	bind
		.attach_route_policy(json!({
			"ai": {
				"routes": {
					"/some/path": "passthrough"
				}
			}
		}))
		.await;

	let res = send_request(io, Method::GET, &format!("http://lo{request_path}")).await;

	assert_eq!(res.status(), 200);
	let request = single_upstream_request(&mock).await;
	assert_eq!(
		&request.url[Position::BeforePath..Position::AfterQuery],
		expected_url
	);
}

#[tokio::test]
async fn llm_log_body() {
	let mock = body_mock(llm_body!("response/completions/basic.json")).await;
	let x = serde_json::to_string(&json!({
		"config": {
			"logging": {
				"fields": {
					"add": {
						"prompt": "llm.prompt",
						"completion": "llm.completion"
					}
				}
			}
		}
	}))
	.unwrap();
	let (_mock, _bind, io) = setup_llm_mock(
		mock,
		AIProvider::OpenAI(openai::Provider {
			model_override: None,
			moderation: None,
		}),
		true,
		x.as_str(),
	);

	let want = json!({
		"gen_ai.operation.name": "chat",
		"gen_ai.provider.name": "openai",
		"gen_ai.request.model": "replaceme",
		"gen_ai.response.model": "gpt-3.5-turbo-0125",
		"gen_ai.usage.input_tokens": 17,
		"gen_ai.usage.output_tokens": 23,
		"completion": ["Sorry, I couldn't find the name of the LLM provider. Could you please provide more information or context?"],
		"prompt": [
			{"role":"system","content":"You are a helpful assistant."},
			{"role":"user","content":"What is the name of the LLM provider?"},
		]
	});
	assert_llm(io, llm_body!("requests/completions/basic.json"), want).await;
}

async fn assert_llm(io: MemoryClient, body: &[u8], want: Value) {
	let r = rand::rng().random::<u128>();
	let res = send_request_body(io.clone(), Method::POST, &format!("http://lo/{r}"), body).await;

	// Ensure body finishes
	let _ = read_body_raw(res.into_body()).await;
	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("http.path", &format!("/{r}")),
	])
	.await
	.unwrap();
	let valid = is_json_subset(&want, &log);
	assert!(valid, "want={want:#?} got={log:#?}");
}

#[derive(Clone)]
struct RecordingRateLimit {
	requests: mpsc::UnboundedSender<agentgateway::http::remoteratelimit::proto::RateLimitRequest>,
}

#[async_trait::async_trait]
impl ratelimitmock::Handler for RecordingRateLimit {
	async fn should_rate_limit(
		&mut self,
		request: &agentgateway::http::remoteratelimit::proto::RateLimitRequest,
	) -> Result<agentgateway::http::remoteratelimit::proto::RateLimitResponse, tonic::Status> {
		self
			.requests
			.send(request.clone())
			.expect("rate limit request receiver should be open");
		ratelimitmock::ok_response()
	}
}
