use std::borrow::Cow;
use std::sync::Arc;

use agent_core::{metrics, strng};
use hickory_resolver::config::{ResolverConfig, ResolverOpts};
use openapiv3::OpenAPI;
use prometheus_client::registry::Registry;
use rmcp::model::Tool;
use rstest::rstest;
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::client::Client;
use crate::proxy::httpproxy::PolicyClient;
use crate::serdes::FileInlineOrRemote;
use crate::store::{BackendPolicies, Stores};
use crate::types::agent::{Backend, ResourceName, SimpleBackend, Target};
use crate::types::local::{
	LocalBackend, LocalMcpBackend, LocalMcpTarget, LocalMcpTargetSpec, McpBackendHost,
	McpStatefulMode,
};
use crate::{BackendConfig, ProxyInputs, client, mcp};

// Helper to create a handler and mock server for tests.
// Use prefix "" for no path prefix, or e.g. "/v2" for a path prefix.
async fn setup_with_prefix(prefix: &str) -> (MockServer, Handler) {
	setup_with_policies(prefix, BackendPolicies::default()).await
}

async fn setup_with_policies(prefix: &str, policies: BackendPolicies) -> (MockServer, Handler) {
	let server = MockServer::start().await;
	let host = server.uri();
	let parsed = reqwest::Url::parse(&host).unwrap();
	let config = crate::config::parse_config("{}".to_string(), None).unwrap();
	let encoder = config.session_encoder.clone();
	let stores = Stores::with_ipv6_enabled(config.ipv6_enabled);
	let client = Client::new(
		&client::Config {
			resolver_cfg: ResolverConfig::default(),
			resolver_opts: ResolverOpts::default(),
			max_ttl: None,
		},
		None,
		BackendConfig::default(),
		None,
	);
	let pi = Arc::new(ProxyInputs {
		cfg: Arc::new(config),
		stores: stores.clone(),
		metrics: Arc::new(crate::metrics::Metrics::new(
			metrics::sub_registry(&mut Registry::default()),
			Default::default(),
			Default::default(),
		)),
		model_catalog: crate::llm::catalog::ModelCatalog::empty(),
		admin: None,
		stats: None,
		upstream: client.clone(),
		ca: None,
		spiffe: None,

		mcp_state: mcp::router::App::new(stores.clone(), encoder),
		admission: Default::default(),
	});

	let client = PolicyClient::new(pi.clone());
	let test_tool_get = Tool::new(
		Cow::Borrowed("get_user"),
		Cow::Borrowed("Get user details"),
		Arc::new(
			json!({
				"type": "object",
				"properties": {
					"path": {
						"type": "object",
						"properties": {
							"user_id": {"type": "string"}
						},
						"required": ["user_id"]
					},
					"query": {
						"type": "object",
						"properties": {
							"verbose": {"type": "string"}
						}
					},
					"header": {
						"type": "object",
						"properties": {
							"X-Request-ID": {"type": "string"}
						}
					}
				},
				"required": ["path"]
			})
			.as_object()
			.unwrap()
			.clone(),
		),
	);
	let upstream_call_get = UpstreamOpenAPICall {
		method: "GET".to_string(),
		path: "/users/{user_id}".to_string(),
		allowed_headers: HashSet::from(["X-Request-ID".to_string()]),
		content_type: None,
	};
	let test_tool_doc = Tool::new(
		Cow::Borrowed("get_doc"),
		Cow::Borrowed("Get an internal document"),
		Arc::new(
			json!({
				"type": "object",
				"properties": {
					"path": {
						"type": "object",
						"properties": {
							"tenant": {"type": "string"},
							"kind": {"type": "string"},
							"id": {"type": "string"}
						},
						"required": ["tenant", "kind", "id"]
					}
				},
				"required": ["path"]
			})
			.as_object()
			.unwrap()
			.clone(),
		),
	);
	let upstream_call_doc = UpstreamOpenAPICall {
		method: "GET".to_string(),
		path: "/v1/{tenant}/{kind}/{id}".to_string(),
		allowed_headers: HashSet::new(),
		content_type: None,
	};

	let test_tool_post = Tool::new(
		Cow::Borrowed("create_user"),
		Cow::Borrowed("Create a new user"),
		Arc::new(
			json!({
				"type": "object",
				"properties": {
					"body": {
						"type": "object",
						"properties": {
							"name": {"type": "string"},
							"email": {"type": "string"}
						},
						"required": ["name", "email"]
					},
					"query": {
						"type": "object",
						"properties": {
							"source": {"type": "string"}
						}
					},
					"header": {
						"type": "object",
						"properties": {
							"X-API-Key": {"type": "string"}
						}
					}
				},
				"required": ["body"]
			})
			.as_object()
			.unwrap()
			.clone(),
		),
	);
	let upstream_call_post = UpstreamOpenAPICall {
		method: "POST".to_string(),
		path: "/users".to_string(),
		allowed_headers: HashSet::from(["X-API-Key".to_string()]),
		content_type: None,
	};

	let backend = SimpleBackend::Opaque(
		ResourceName::new(strng::literal!("dummy"), "".into()),
		Target::Hostname(
			parsed.host().unwrap().to_string().into(),
			parsed.port().unwrap_or(8080),
		),
	);
	let upstream_client =
		super::super::McpHttpClient::new(client, backend, policies, false, "test-target".to_string());
	let handler = Handler::new(
		upstream_client,
		vec![
			(test_tool_get, upstream_call_get),
			(test_tool_doc, upstream_call_doc),
			(test_tool_post, upstream_call_post),
		]
		.into(),
		prefix.to_string(),
	);

	(server, handler)
}

async fn setup() -> (MockServer, Handler) {
	setup_with_prefix("").await
}

#[tokio::test]
async fn listen_emits_empty_ack_and_keeps_the_stream_open() {
	use futures_util::StreamExt;
	use rmcp::model::*;

	let (_, handler) = setup().await;
	let request = JsonRpcRequest {
		jsonrpc: JsonRpcVersion2_0,
		id: RequestId::Number(7),
		request: ClientRequest::SubscriptionsListenRequest(SubscriptionsListenRequest::new(
			SubscriptionsListenRequestParams::new(SubscriptionFilter::new()),
		)),
	};
	let mut stream = handler
		.send_message(request, &IncomingRequestContext::empty())
		.await
		.unwrap();
	let first = stream.next().await.unwrap().unwrap();
	assert_eq!(
		serde_json::to_value(first).unwrap(),
		json!({
			"jsonrpc": "2.0",
			"method": "notifications/subscriptions/acknowledged",
			"params": {"notifications": {}}
		})
	);
	assert!(
		tokio::time::timeout(std::time::Duration::from_millis(10), stream.next())
			.await
			.is_err()
	);
}

#[tokio::test]
async fn test_call_tool_full_url_server_prefix() {
	// When OpenAPI spec has servers: [{ url: "https://api.example.com/" }],
	// get_server_prefix returns "" so the request goes to /users/{id} (no double host).
	let prefix = super::get_server_prefix(&openapi_with_servers(
		json!([{ "url": "https://api.example.com/" }]),
	))
	.expect("should parse");
	assert_eq!(
		prefix, "",
		"full URL with root path should yield empty prefix"
	);

	let (server, handler) = setup_with_prefix(&prefix).await;
	let user_id = "123";
	let expected_response = json!({ "id": user_id, "name": "Test User" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(
		result.is_ok(),
		"full-URL server prefix should not cause invalid authority"
	);
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_path_prefix_server() {
	// When OpenAPI spec has servers: [{ url: "https://api.example.com/v2" }],
	// get_server_prefix returns "/v2" and requests go to /v2/users/{id}.
	let prefix = super::get_server_prefix(&openapi_with_servers(
		json!([{ "url": "https://api.example.com/v2" }]),
	))
	.expect("should parse");
	assert_eq!(prefix, "/v2", "full URL with path should yield path prefix");

	let (server, handler) = setup_with_prefix(&prefix).await;
	let user_id = "456";
	let expected_response = json!({ "id": user_id, "name": "Versioned User" });

	Mock::given(method("GET"))
		.and(path(format!("/v2/users/{user_id}")))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_get_simple_success() {
	let (server, handler) = setup().await;

	let user_id = "123";
	let expected_response = json!({ "id": user_id, "name": "Test User" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[rstest]
#[case::replace("/api")]
#[case::trailing_slash("/api/")]
#[tokio::test]
async fn test_call_tool_configured_path_prefix(#[case] prefix: &str) {
	let (server, handler) = setup_with_prefix(prefix).await;
	let expected_response = json!({ "id": "123", "name": "Test User" });
	Mock::given(method("GET"))
		.and(path("/api/users/123"))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.expect(1)
		.mount(&server)
		.await;

	let result = handler
		.call_tool(
			"get_user",
			Some(
				json!({ "path": { "user_id": "123" } })
					.as_object()
					.unwrap()
					.clone(),
			),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();
	assert_eq!(result.structured_content.unwrap(), expected_response);
}

#[tokio::test]
async fn test_call_tool_get_with_query() {
	let (server, handler) = setup().await;

	let user_id = "456";
	let verbose_flag = "true";
	let expected_response =
		json!({ "id": user_id, "name": "Test User", "details": "Verbose details" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.and(query_param("verbose", verbose_flag))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id }, "query": { "verbose": verbose_flag } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_get_with_header() {
	let (server, handler) = setup().await;

	let user_id = "789";
	let request_id = "req-abc";
	let expected_response = json!({ "id": user_id, "name": "Another User" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.and(header("X-Request-ID", request_id))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id }, "header": { "X-Request-ID": request_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_omits_null_query_values() {
	let (server, handler) = setup().await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "123" })))
		.mount(&server)
		.await;
	let args = json!({
		"path": { "user_id": "123" },
		"query": { "verbose": null, "enabled": false, "limit": 0, "q": "", "tags": [null, "ready"] }
	});
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();
	assert!(!result.is_error.unwrap_or(false));
	let requests = server.received_requests().await.unwrap();
	let query: HashMap<_, _> = requests[0].url.query_pairs().into_owned().collect();
	assert_eq!(
		query,
		HashMap::from([
			("enabled".to_string(), "false".to_string()),
			("limit".to_string(), "0".to_string()),
			("q".to_string(), "".to_string()),
			("tags".to_string(), "ready".to_string()),
		])
	);
}

#[rstest]
#[case(200, false)]
#[case(400, true)]
#[case(401, true)]
#[case(404, true)]
#[case(429, true)]
#[tokio::test]
async fn test_call_tool_preserves_http_error_status(
	#[case] status: u16,
	#[case] failed: bool,
	#[values(true, false)] json_body: bool,
) {
	let (server, handler) = setup().await;
	let body = json!({ "code": 400, "message": "Invalid filter" });
	let response = if json_body {
		ResponseTemplate::new(status).set_body_json(&body)
	} else {
		ResponseTemplate::new(status).set_body_string("Invalid filter")
	};
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(response)
		.mount(&server)
		.await;
	let args = json!({ "path": { "user_id": "123" } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();
	assert_eq!(result.is_error.unwrap_or(false), failed);
	let rmcp::model::ContentBlock::Text(text) = &result.content[0] else {
		panic!("expected text content");
	};
	if json_body {
		assert_eq!(result.structured_content, Some(body.clone()));
		assert_eq!(serde_json::from_str::<Value>(&text.text).unwrap(), body);
	} else {
		assert!(result.structured_content.is_none());
		assert_eq!(text.text, "Invalid filter");
	}
}

#[rstest]
#[case(200, false)]
#[case(400, true)]
#[tokio::test]
async fn test_call_tool_empty_and_binary_error_status(
	#[case] status: u16,
	#[case] failed: bool,
	#[values("", "audio/wav", "application/octet-stream")] mime: &str,
) {
	let (server, handler) = setup().await;
	let response = if mime.is_empty() {
		ResponseTemplate::new(status)
	} else {
		ResponseTemplate::new(status)
			.insert_header("content-type", mime)
			.set_body_bytes(vec![0xff, 0xfe, 0x80])
	};
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(response)
		.mount(&server)
		.await;
	let args = json!({ "path": { "user_id": "123" } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();
	assert_eq!(result.is_error.unwrap_or(false), failed);
	assert_eq!(result.content.len(), usize::from(!mime.is_empty()));
	assert!(result.structured_content.is_none());
}

fn transformation_policies(config: Value) -> BackendPolicies {
	BackendPolicies {
		transformation: crate::store::BackendPolicy::from_arc(Arc::new(
			serde_json::from_value(config).unwrap(),
		)),
		..Default::default()
	}
}

async fn try_call_get_user(
	handler: &Handler,
	user_id: &str,
) -> Result<CallToolResult, UpstreamError> {
	let args = json!({"path": {"user_id": user_id}});
	handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
}

#[rstest]
#[case(200, false)]
#[case(403, true)]
#[tokio::test]
async fn test_call_tool_backend_response_transformation(#[case] status: u16, #[case] failed: bool) {
	let policies = transformation_policies(json!({
		"request": {"set": {"x-probe": "'applied'"}},
		"response": {"body": r#"{"marker": request.headers["x-probe"], "value": json(response.body).value}"#}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.and(header("x-probe", "applied"))
		.respond_with(ResponseTemplate::new(status).set_body_json(json!({"value": 7})))
		.expect(1)
		.mount(&server)
		.await;
	let result = call_get_user(&handler, "123").await;
	assert_eq!(result.is_error.unwrap_or(false), failed);
	assert_eq!(
		result.structured_content,
		Some(json!({"marker": "applied", "value": 7}))
	);
}

#[rstest]
#[case(200, 409, true)]
#[case(403, 201, false)]
#[case(503, 202, false)]
#[tokio::test]
async fn test_call_tool_backend_response_status_transformation(
	#[case] upstream_status: u16,
	#[case] transformed_status: u16,
	#[case] failed: bool,
) {
	let policies = transformation_policies(json!({
		"response": {
			"set": {":status": transformed_status.to_string()},
			"body": r#"{"status": response.code}"#
		}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(ResponseTemplate::new(upstream_status).set_body_string("raw"))
		.mount(&server)
		.await;
	let result = call_get_user(&handler, "123").await;
	assert_eq!(result.is_error, Some(failed));
	assert_eq!(
		result.structured_content,
		Some(json!({"status": transformed_status}))
	);
}

fn response_policy_test_schema() -> String {
	json!({
		"openapi": "3.0.3",
		"info": {"title": "Response policy", "version": "1"},
		"paths": {"/item": {"get": {
			"operationId": "read_item",
			"responses": {"200": {"description": "OK"}}
		}}}
	})
	.to_string()
}

#[tokio::test]
async fn test_gateway_openapi_response_policy_scope_and_header_order() {
	use crate::proxy::request_builder::RequestBuilder;
	use crate::test_helpers::proxymock::{BIND_KEY, setup_proxy_test, simple_bind};

	let server = MockServer::start().await;
	Mock::given(method("GET"))
		.and(path("/item"))
		.respond_with(ResponseTemplate::new(200).insert_header("x-stage", "upstream"))
		.expect(3)
		.mount(&server)
		.await;
	let schema = response_policy_test_schema();
	let host = server.address().to_string();
	let mut gateway = setup_proxy_test("{}").unwrap().with_bind(simple_bind());
	gateway.attach_backend(json!({
		"name": "named-api", "host": host,
		"policies": {
			"responseHeaderModifier": {"add": {"x-stage": "backend"}},
			"transformations": {"response": {"body": r#"{"stage": response.headers["x-stage"], "scope": "named"}"#}}
		}
	})).await;
	gateway.attach_route(json!({
		"backends": [{
			"mcp": {"statefulMode": "stateless", "targets": [
				{"name": "inherited", "openapi": {"host": host, "schema": schema}},
				{"name": "target", "openapi": {"host": host, "schema": schema}, "policies": {
					"transformations": {"response": {"body": r#"{"stage": response.headers["x-stage"], "scope": "target"}"#}}
				}},
				{"name": "named", "openapi": {"backend": "named-api", "schema": schema}}
			]},
			"policies": {
				"responseHeaderModifier": {"set": {"x-stage": "group"}},
				"transformations": {"response": {"body": r#"{"stage": response.headers["x-stage"], "scope": "inherited"}"#}}
			}
		}]
	})).await;
	let client = gateway.serve_http(BIND_KEY);
	for (scope, stage) in [
		("inherited", json!("group")),
		("target", json!("group")),
		("named", json!(["upstream", "backend"])),
	] {
		let response = RequestBuilder::new(::http::Method::POST, "http://example.com/mcp")
			.header("accept", "application/json, text/event-stream")
			.header("mcp-protocol-version", "2025-11-25")
			.json(&json!({
				"jsonrpc": "2.0", "id": 1, "method": "tools/call",
				"params": {"name": format!("{scope}_read_item"), "arguments": {}}
			}))
			.send(client.clone())
			.await
			.unwrap();
		assert_eq!(response.status(), ::http::StatusCode::OK);
		let body = crate::http::read_resp_body(response).await.unwrap();
		let text = std::str::from_utf8(&body).unwrap();
		let message = text
			.lines()
			.find_map(|line| line.strip_prefix("data:"))
			.unwrap_or(text);
		let message: Value = serde_json::from_str(message).unwrap();
		assert_eq!(
			message["result"]["structuredContent"],
			json!({"scope": scope, "stage": stage}),
			"{message}"
		);
	}
}

#[rstest]
#[case::read_and_keep(
	r#"int(json(response.body).n) == 7 && response.headers["content-encoding"] == "gzip" ? null : {}"#,
	json!({"n": 7})
)]
#[case::keep_without_reading("null", json!({"n": 7}))]
#[case::replace(r#"{"answer": int(json(response.body).n) + 1}"#, json!({"answer": 8}))]
#[tokio::test]
async fn test_gateway_openapi_named_backend_gzip_response(
	#[case] expression: &str,
	#[case] expected: Value,
) {
	use crate::proxy::request_builder::RequestBuilder;
	use crate::test_helpers::proxymock::{BIND_KEY, setup_proxy_test, simple_bind};

	let server = MockServer::start().await;
	let compressed = crate::http::compression::encode_body(br#"{"n":7}"#, "gzip")
		.await
		.unwrap();
	Mock::given(method("GET"))
		.and(path("/item"))
		.respond_with(
			ResponseTemplate::new(200)
				.insert_header("content-type", "application/json")
				.insert_header("content-encoding", "gzip")
				.set_body_bytes(compressed),
		)
		.expect(1)
		.mount(&server)
		.await;

	let mut gateway = setup_proxy_test("{}").unwrap().with_bind(simple_bind());
	gateway
		.attach_backend(json!({
			"name": "named-api", "host": server.address().to_string(),
			"policies": {
				"responseHeaderModifier": {"set": {"content-encoding": "gzip"}},
				"transformations": {"response": {"body": expression}}
			}
		}))
		.await;
	gateway
		.attach_route(json!({
			"backends": [{"mcp": {"statefulMode": "stateless", "targets": [{
				"name": "named",
				"openapi": {"backend": "named-api", "schema": response_policy_test_schema()}
			}]}}]
		}))
		.await;
	let response = RequestBuilder::new(::http::Method::POST, "http://example.com/mcp")
		.header("accept", "application/json, text/event-stream")
		.header("mcp-protocol-version", "2025-11-25")
		.json(&json!({
			"jsonrpc": "2.0", "id": 1, "method": "tools/call",
			"params": {"name": "read_item", "arguments": {}}
		}))
		.send(gateway.serve_http(BIND_KEY))
		.await
		.unwrap();
	let status = response.status();
	let body = crate::http::read_resp_body(response).await.unwrap();
	let text = std::str::from_utf8(&body).unwrap();
	assert_eq!(status, ::http::StatusCode::OK, "{text}");
	let message = text
		.lines()
		.find_map(|line| line.strip_prefix("data:"))
		.unwrap_or(text);
	let message: Value = serde_json::from_str(message).unwrap();
	assert_eq!(message["result"]["isError"], false, "{message}");
	assert_eq!(
		message["result"]["structuredContent"], expected,
		"{message}"
	);
	server.verify().await;
}

#[tokio::test]
async fn test_gateway_openapi_target_body_policy_keeps_legacy_sse_open() {
	use std::time::Duration;

	use http_body_util::BodyExt;

	use crate::test_helpers::proxymock::{
		BIND_KEY, send_request_headers, setup_proxy_test, simple_bind,
	};

	let mut gateway = setup_proxy_test("{}").unwrap().with_bind(simple_bind());
	gateway
		.attach_route(json!({"backends": [{"mcp": {"targets": [{
			"name": "target",
			"openapi": {"host": "127.0.0.1:1", "schema": response_policy_test_schema()},
			"policies": {"transformations": {"response": {"body": "response.body"}}}
		}]}}]}))
		.await;
	let first = tokio::time::timeout(Duration::from_secs(3), async {
		let mut response = send_request_headers(
			gateway.serve_http(BIND_KEY),
			::http::Method::GET,
			"http://example.com/sse",
			&[("accept", "text/event-stream")],
		)
		.await;
		assert_eq!(response.status(), ::http::StatusCode::OK);
		assert_eq!(response.headers()["content-type"], "text/event-stream");
		response
			.body_mut()
			.frame()
			.await
			.unwrap()
			.unwrap()
			.into_data()
			.unwrap()
	})
	.await
	.expect("receive the endpoint event while the SSE stream remains open");
	assert!(
		std::str::from_utf8(&first)
			.unwrap()
			.starts_with("event: endpoint\ndata: ")
	);
}

#[tokio::test]
async fn test_call_tool_backend_response_transformation_request_body() {
	let mut policies = transformation_policies(json!({
		"request": {"body": r#"{"name": "rewritten " + json(request.body).name}"#},
		"response": {"body": r#"{"name": json(request.body).name, "header": request.headers["x-final"]}"#}
	}));
	policies.request_header_modifier = Some(crate::http::filters::HeaderModifier {
		set: vec![(
			"x-final".parse().unwrap(),
			"after-transform".parse().unwrap(),
		)],
		..Default::default()
	});
	let (server, handler) = setup_with_policies("", policies).await;
	let request_body = json!({"name": "probe", "email": "probe@example.com"});
	Mock::given(method("POST"))
		.and(path("/users"))
		.and(body_json(json!({"name": "rewritten probe"})))
		.and(header("x-final", "after-transform"))
		.respond_with(ResponseTemplate::new(201).set_body_json(json!({"marker": "raw"})))
		.expect(1)
		.mount(&server)
		.await;
	let args = json!({"body": request_body});
	let result = handler
		.call_tool(
			"create_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();
	assert_eq!(result.is_error, Some(false));
	assert_eq!(
		result.structured_content,
		Some(json!({"name": "rewritten probe", "header": "after-transform"}))
	);
}

#[rstest]
#[case(200, 403, true)]
#[case(403, 200, false)]
#[tokio::test]
async fn test_call_tool_backend_response_transformation_null(
	#[case] upstream_status: u16,
	#[case] transformed_status: u16,
	#[case] failed: bool,
) {
	let policies = transformation_policies(json!({
		"response": {"set": {":status": transformed_status.to_string()}, "body": "null"}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(ResponseTemplate::new(upstream_status).set_body_json(json!({"marker": "raw"})))
		.mount(&server)
		.await;
	let result = call_get_user(&handler, "123").await;
	assert_eq!(result.is_error, Some(failed));
	assert_eq!(result.structured_content, Some(json!({"marker": "raw"})));
}

#[rstest]
#[case("json(response.body).value == 7 ? null : {}", json!({"value": 7}))]
#[case(r#"{"parsed": json(response.body).value}"#, json!({"parsed": 7}))]
#[case("null", json!({"value": 7}))]
#[tokio::test]
async fn test_call_tool_backend_response_transformation_gzip(
	#[case] expression: &str,
	#[case] expected: Value,
) {
	let policies = transformation_policies(json!({
		"response": {"set": {":status": "409"}, "body": expression}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	let compressed = crate::http::compression::encode_body(br#"{"value":7}"#, "gzip")
		.await
		.unwrap();
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(
			ResponseTemplate::new(200)
				.insert_header("content-type", "application/json")
				.insert_header("content-encoding", "gzip")
				.set_body_bytes(compressed),
		)
		.mount(&server)
		.await;

	let result = call_get_user(&handler, "123").await;
	assert_eq!(result.is_error, Some(true));
	assert_eq!(result.structured_content, Some(expected));
}

#[tokio::test]
async fn test_openapi_response_transformation_clears_compressed_body_framing() {
	let policies = transformation_policies(json!({
		"response": {"body": "'replacement'"}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	let compressed = crate::http::compression::encode_body(b"upstream", "gzip")
		.await
		.unwrap();
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(
			ResponseTemplate::new(200)
				.insert_header("content-encoding", "gzip")
				.insert_header("content-length", compressed.len().to_string())
				.set_body_bytes(compressed),
		)
		.mount(&server)
		.await;

	let req = ::http::Request::builder()
		.uri(format!("{}/users/123", server.uri()))
		.extension(crate::proxy::httpproxy::OpenApiResponseTransformation)
		.body(crate::http::Body::empty())
		.unwrap();
	let resp = handler.http_client.call(req).await.unwrap();
	assert!(
		!resp
			.headers()
			.contains_key(::http::header::CONTENT_ENCODING)
	);
	assert!(!resp.headers().contains_key(::http::header::CONTENT_LENGTH));
	assert_eq!(
		crate::http::read_resp_body(resp).await.unwrap().as_ref(),
		b"replacement"
	);
}

#[rstest]
#[case("")]
#[case("backend unavailable")]
#[tokio::test]
async fn test_call_tool_backend_response_transformation_preserves_server_error(#[case] body: &str) {
	let policies = transformation_policies(json!({"response": {"body": "null"}}));
	let (server, handler) = setup_with_policies("", policies).await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(ResponseTemplate::new(503).set_body_string(body))
		.mount(&server)
		.await;

	let err = try_call_get_user(&handler, "123").await.unwrap_err();
	let UpstreamError::OpenAPIError(err) = err else {
		panic!("expected an OpenAPI error, got {err:?}");
	};
	assert_eq!(
		err.to_string(),
		format!(
			"Upstream API call for tool 'get_user' failed with status 503 Service Unavailable: {body}"
		)
	);
}

#[rstest]
#[case::status_only(json!({"set": {":status": "503"}}), "backend unavailable")]
#[case::read_and_keep(json!({"set": {":status": "503"}, "body": "size(response.body) > 0 ? null : 'missing'"}), "backend unavailable")]
#[case::replace(json!({"set": {":status": "503"}, "body": "'replacement'"}), "replacement")]
#[tokio::test]
async fn test_call_tool_backend_response_gzip_to_server_error(
	#[case] transformation: Value,
	#[case] expected: &str,
) {
	let policies = transformation_policies(json!({"response": transformation}));
	let (server, handler) = setup_with_policies("", policies).await;
	let body = crate::http::compression::encode_body(b"backend unavailable", "gzip")
		.await
		.unwrap();
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(
			ResponseTemplate::new(200)
				.insert_header("content-encoding", "gzip")
				.set_body_bytes(body),
		)
		.expect(1)
		.mount(&server)
		.await;

	let err = try_call_get_user(&handler, "123").await.unwrap_err();
	assert_eq!(
		err.to_string(),
		format!(
			"openapi upstream error: Upstream API call for tool 'get_user' failed with status 503 Service Unavailable: {expected}"
		)
	);
}

#[rstest]
#[case::identity(None, false)]
#[case::gzip(Some("gzip"), false)]
#[case::br(Some("br"), false)]
#[case::gzip_status_transform(Some("gzip"), true)]
#[tokio::test]
async fn test_tool_result_preserves_server_error_diagnostic(
	#[case] encoding: Option<&str>,
	#[case] remap_status: bool,
) {
	let diagnostic = "temporarily unavailable";
	let mut response = ::http::Response::builder().status(if remap_status { 200 } else { 503 });
	let body = if let Some(encoding) = encoding {
		response = response.header("content-encoding", encoding);
		crate::http::compression::encode_body(diagnostic.as_bytes(), encoding)
			.await
			.unwrap()
			.into()
	} else {
		crate::http::Body::from(diagnostic)
	};
	let mut response = response.body(body).unwrap();
	if remap_status {
		let policy = transformation_policies(json!({"response": {"set": {":status": "503"}}}));
		let replaced = policy
			.transformation
			.as_ref()
			.unwrap()
			.apply_response(&mut response, None)
			.unwrap();
		assert!(!replaced);
	}
	let err = Handler::tool_result("get_user", response)
		.await
		.unwrap_err();
	let UpstreamError::OpenAPIError(err) = err else {
		panic!("expected an OpenAPI error, got {err:?}");
	};
	assert_eq!(
		err.to_string(),
		format!(
			"Upstream API call for tool 'get_user' failed with status 503 Service Unavailable: {diagnostic}"
		)
	);
}

#[rstest]
#[case::success(200, false)]
#[case::client_error(409, true)]
#[tokio::test]
async fn test_tool_result_keeps_gzip_json_status_mapping(
	#[case] status: u16,
	#[case] is_error: bool,
) {
	let encoded = crate::http::compression::encode_body(br#"{"value":7}"#, "gzip")
		.await
		.unwrap();
	let response = ::http::Response::builder()
		.status(status)
		.header("content-encoding", "gzip")
		.header("content-type", "application/json")
		.body(encoded.into())
		.unwrap();
	let result = Handler::tool_result("get_user", response).await.unwrap();
	assert_eq!(result.is_error, Some(is_error));
	assert_eq!(result.structured_content, Some(json!({"value": 7})));
}

#[tokio::test]
async fn test_tool_result_limits_decoded_server_error() {
	use crate::http::compression::{Error, encode_body};

	let diagnostic = "temporarily unavailable ".repeat(64);
	let encoded = encode_body(diagnostic.as_bytes(), "gzip").await.unwrap();
	let limit = encoded.len();
	assert!(limit < diagnostic.len());
	let response = ::http::Response::builder()
		.status(503)
		.header("content-encoding", "gzip")
		.extension(crate::http::BufferLimit::new(limit))
		.body(encoded.into())
		.unwrap();
	let Err(UpstreamError::OpenAPIError(err)) = Handler::tool_result("get_user", response).await
	else {
		panic!("expected a decoded body limit error");
	};
	assert!(matches!(
		err.downcast_ref::<Error>(),
		Some(Error::LimitExceeded)
	));
}

#[tokio::test(start_paused = true)]
async fn test_tool_result_respects_compressed_server_error_body_deadline() {
	use std::convert::Infallible;
	use std::time::Duration;

	use bytes::Bytes;
	use tokio::time::Instant;

	let mut body =
		crate::http::Body::from_stream(futures::stream::pending::<Result<Bytes, Infallible>>());
	let deadline = Instant::now() + Duration::from_secs(2);
	body.set_deadline(deadline);
	let response = ::http::Response::builder()
		.status(503)
		.header("content-encoding", "gzip")
		.body(body)
		.unwrap();
	let err = tokio::time::timeout_at(
		deadline + Duration::from_secs(1),
		Handler::tool_result("get_user", response),
	)
	.await
	.expect("honor the attached body deadline")
	.unwrap_err();
	assert!(matches!(err, UpstreamError::OpenAPIError(_)));
	assert_eq!(Instant::now(), deadline);
}

#[rstest]
#[case::malformed_gzip("gzip")]
#[case::unsupported("unknown")]
#[tokio::test]
async fn test_tool_result_rejects_invalid_server_error_encoding(#[case] encoding: &str) {
	let response = ::http::Response::builder()
		.status(503)
		.header("content-encoding", encoding)
		.body(crate::http::Body::from("unencoded diagnostic"))
		.unwrap();
	let Err(UpstreamError::OpenAPIError(err)) = Handler::tool_result("get_user", response).await
	else {
		panic!("expected a decoding error");
	};
	assert!(
		err
			.downcast_ref::<crate::http::compression::Error>()
			.is_some()
	);
}

#[tokio::test]
async fn test_call_tool_backend_response_transformation_expression_error() {
	let policies = transformation_policies(json!({
		"response": {"body": "json(response.body)"}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.respond_with(ResponseTemplate::new(200).set_body_string("not JSON"))
		.expect(1)
		.mount(&server)
		.await;

	let err = try_call_get_user(&handler, "123").await.unwrap_err();
	let UpstreamError::Proxy(crate::proxy::ProxyError::Processing(err)) = err else {
		panic!("expected a transformation processing error, got {err:?}");
	};
	assert!(
		err
			.to_string()
			.contains("transformation body expression failed")
	);
}

#[tokio::test]
async fn test_call_tool_backend_request_only_transformation() {
	let policies = transformation_policies(json!({
		"request": {"set": {"x-probe": "'applied'"}}
	}));
	let (server, handler) = setup_with_policies("", policies).await;
	let body = json!({"marker": "upstream"});
	Mock::given(method("GET"))
		.and(path("/users/123"))
		.and(header("x-probe", "applied"))
		.respond_with(ResponseTemplate::new(403).set_body_json(&body))
		.expect(1)
		.mount(&server)
		.await;

	let result = call_get_user(&handler, "123").await;
	assert_eq!(result.is_error, Some(true));
	assert_eq!(result.structured_content, Some(body));
}

#[rstest]
#[case::sse(true)]
#[case::streamable_http(false)]
#[tokio::test]
async fn test_openapi_response_transformation_leaves_mcp_event_streams_open(
	#[case] legacy_sse: bool,
) {
	use std::convert::Infallible;
	use std::time::Duration;

	use bytes::Bytes;
	use futures::StreamExt as _;
	use tokio::sync::Notify;

	use crate::mcp::upstream::{Upstream, sse, streamablehttp};

	let send_event = Arc::new(Notify::new());
	let mock = crate::test_helpers::spawn_service(tower::service_fn({
		let send_event = send_event.clone();
		move |req: ::http::Request<tonic::body::Body>| {
			let send_event = send_event.clone();
			async move {
				assert_eq!(req.headers()["x-probe"], "applied");
				let initial = if legacy_sse {
					"event: endpoint\ndata: /messages\n\n"
				} else {
					": keepalive\n\n"
				};
				let event = async move {
					send_event.notified().await;
					Ok(Bytes::from_static(
						b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
					))
				};
				let body =
					futures::stream::iter([Ok::<_, Infallible>(Bytes::from_static(initial.as_bytes()))])
						.chain(futures::stream::once(event))
						.chain(futures::stream::pending());
				Ok::<_, Infallible>(
					::http::Response::builder()
						.header("content-type", "text/event-stream")
						.body(tonic::body::Body::new(axum::body::Body::from_stream(body)))
						.unwrap(),
				)
			}
		}
	}))
	.await;

	let mut policies = transformation_policies(json!({
		"request": {"set": {"x-probe": "'applied'"}},
		"response": {"body": "response.body"}
	}));
	policies.http = Some(crate::types::backend::HTTP {
		version: Some(::http::Version::HTTP_2),
		..Default::default()
	});
	let backend = SimpleBackend::Opaque(
		ResourceName::new(strng::literal!("test-target"), "".into()),
		Target::Address(mock.address),
	);
	let client = super::super::McpHttpClient::new(
		crate::test_helpers::policy_client(),
		backend,
		policies,
		false,
		"test-target".to_string(),
	);
	let upstream = if legacy_sse {
		Upstream::McpSSE(sse::Client::new(client, "/events".into()).unwrap())
	} else {
		Upstream::McpStreamable(streamablehttp::Client::new(client, "/events".into()).unwrap())
	};
	let notification = tokio::time::timeout(Duration::from_secs(5), async {
		let mut messages = upstream
			.get_event_stream("test-target", &IncomingRequestContext::empty())
			.await
			.unwrap();
		send_event.notify_one();
		messages.next().await.unwrap().unwrap()
	})
	.await
	.expect("receive an event while the upstream body is still open");
	assert_eq!(
		serde_json::to_value(notification).unwrap()["method"],
		"notifications/tools/list_changed"
	);
}

#[tokio::test]
async fn test_call_tool_post_with_body() {
	let (server, handler) = setup().await;

	let request_body = json!({ "name": "New User", "email": "new@example.com" });
	let expected_response = json!({ "id": "xyz", "name": "New User", "email": "new@example.com" });

	Mock::given(method("POST"))
		.and(path("/users"))
		.and(body_json(&request_body))
		.respond_with(ResponseTemplate::new(201).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "body": request_body });
	let result = handler
		.call_tool(
			"create_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_post_all_params() {
	let (server, handler) = setup().await;

	let request_body = json!({ "name": "Complete User", "email": "complete@example.com" });
	let api_key = "secret-key";
	let source = "test-suite";
	let expected_response = json!({ "id": "comp-123", "name": "Complete User" });

	Mock::given(method("POST"))
		.and(path("/users"))
		.and(query_param("source", source))
		.and(header("X-API-Key", api_key))
		.and(body_json(&request_body))
		.respond_with(ResponseTemplate::new(201).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({
			"body": request_body,
			"query": { "source": source },
			"header": { "X-API-Key": api_key }
	});
	let result = handler
		.call_tool(
			"create_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_tool_not_found() {
	let (_server, handler) = setup().await; // Mock server not needed

	let args = json!({});
	let result = handler
		.call_tool(
			"nonexistent_tool",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_err());
	assert!(
		result
			.unwrap_err()
			.to_string()
			.contains("tool nonexistent_tool not found")
	);
}

#[tokio::test]
async fn test_call_tool_upstream_error() {
	let (server, handler) = setup().await;

	let user_id = "error-user";
	let error_response = json!({ "error": "User not found" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(404).set_body_json(&error_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(result.unwrap().structured_content.unwrap(), error_response);
}

#[tokio::test]
async fn test_call_tool_upstream_internal_error() {
	let (server, handler) = setup().await;

	let user_id = "error-user";
	let error_response = json!({ "error": "Something went wrong accessing Github :unicorn:" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(500).set_body_json(&error_response))
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_err());
	let err = result.unwrap_err();
	assert!(
		err
			.to_string()
			.contains("failed with status 500 Internal Server Error"),
		"error was {}",
		err
	);
	assert!(err.to_string().contains(&error_response.to_string()));
}

#[tokio::test]
async fn test_call_tool_invalid_header_value() {
	let (server, handler) = setup().await;

	let user_id = "header-issue";
	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": user_id })))
		.mount(&server)
		.await;

	// Intentionally provide a non-string header value
	let args = json!({
			"path": { "user_id": user_id },
			"header": { "X-Request-ID": 12345 }
	});

	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;
	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		json!({ "id": user_id })
	);
}

#[tokio::test]
async fn test_call_tool_invalid_query_param_value() {
	let (server, handler) = setup().await;

	let user_id = "query-issue";
	// Mock is set up but won't be hit with the invalid query param
	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		// IMPORTANT: We don't .and(query_param(...)) here because the invalid param is skipped
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": user_id })))
		.mount(&server)
		.await;

	// Intentionally provide a non-string query value
	let args = json!({
			"path": { "user_id": user_id },
			"query": { "verbose": true } // Invalid query value (not a string)
	});

	// We expect the call to succeed, but the invalid query param should be skipped (and logged)
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;
	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		json!({ "id": user_id })
	);
}

#[tokio::test]
async fn test_call_tool_invalid_path_param_value() {
	let (server, handler) = setup().await;
	let args = json!({
		"path": { "user_id": true }
	});

	let error = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap_err();

	assert!(matches!(error, UpstreamError::InvalidRequest(_)));
	assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn test_call_tool_with_compressed_response() {
	let (server, handler) = setup().await;

	let user_id = "compressed-user";
	let expected_response = json!({ "id": user_id, "name": "Compressed User", "data": "This is a longer response that benefits from compression" });

	// Encode the response body with gzip
	let response_json = serde_json::to_vec(&expected_response).unwrap();
	let compressed_body = crate::http::compression::encode_body(&response_json, "gzip")
		.await
		.unwrap();

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(
			ResponseTemplate::new(200)
				.insert_header("Content-Encoding", "gzip")
				.set_body_bytes(compressed_body),
		)
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_response_wrapping() {
	let (server, handler) = setup().await;

	// (wrapped, raw_body_bytes, expected_parsed_value)
	let test_cases: &[(bool, &[u8], Value)] = &[
		(false, b"null", Value::Null),
		(
			false,
			br#"{"id":"123","name":"Test User","email":"test@example.com"}"#,
			json!({ "id": "123", "name": "Test User", "email": "test@example.com" }),
		),
		(
			true,
			br#"[{"id":1,"name":"1"},{"id":2,"name":"2"},{"id":3,"name":"3"}]"#,
			json!([ { "id": 1, "name": "1" }, { "id": 2, "name": "2" }, { "id": 3, "name": "3" }]),
		),
		(true, b"42", json!(42)),
		(true, b"true", json!(true)),
	];

	for (i, (wrapped, body, response)) in test_cases.iter().enumerate() {
		let user_id = format!("{}", i);
		Mock::given(method("GET"))
			.and(path(format!("/users/{}", user_id)))
			.respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
			.expect(1)
			.mount(&server)
			.await;

		let args = json!({ "path": { "user_id": user_id } });
		let result = handler
			.call_tool(
				"get_user",
				Some(args.as_object().unwrap().clone()),
				&IncomingRequestContext::empty(),
			)
			.await;

		assert!(result.is_ok(), "result {:?}", result);

		// Spec requires an object https://modelcontextprotocol.io/specification/2025-06-18/schema#calltoolresult
		let expected = if *wrapped {
			json!({ "data": response })
		} else {
			response.clone()
		};
		assert_eq!(result.unwrap().structured_content.unwrap(), expected);
	}
}

#[rstest]
#[case(200, false)]
#[case(400, true)]
#[tokio::test]
async fn test_call_tool_image_response(#[case] status: u16, #[case] failed: bool) {
	let (server, handler) = setup().await;

	// PNG signature followed by bytes that are not valid UTF-8
	let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe";

	Mock::given(method("GET"))
		.and(path("/users/img"))
		.respond_with(
			ResponseTemplate::new(status)
				.insert_header("content-type", "image/png; charset=binary")
				.set_body_bytes(png.to_vec()),
		)
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": "img" } });
	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap();

	assert_eq!(result.is_error.unwrap_or(false), failed);
	assert!(result.structured_content.is_none());
	assert_eq!(result.content.len(), 1);
	let rmcp::model::ContentBlock::Image(image) = &result.content[0] else {
		panic!("expected image content, got {:?}", result.content[0]);
	};
	use base64::Engine;
	assert_eq!(image.mime_type, "image/png");
	assert_eq!(
		image.data,
		base64::engine::general_purpose::STANDARD.encode(png)
	);
}

async fn mount_body(server: &MockServer, user_id: &str, content_type: Option<&str>, body: &[u8]) {
	let mut resp = ResponseTemplate::new(200).set_body_bytes(body.to_vec());
	if let Some(ct) = content_type {
		resp = resp.insert_header("content-type", ct);
	}
	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(resp)
		.mount(server)
		.await;
}

async fn call_get_user(handler: &Handler, user_id: &str) -> CallToolResult {
	try_call_get_user(handler, user_id).await.unwrap()
}

#[tokio::test]
async fn test_call_tool_non_json_text_returns_text_block() {
	let (server, handler) = setup().await;
	let body = "<html><body>not json</body></html>";

	for (id, content_type) in [
		("html", Some("text/html; charset=utf-8")),
		("xhtml", Some("application/xhtml+xml")),
		("svg", Some("image/svg+xml")),
		("js", Some("application/javascript")),
		("form", Some("application/x-www-form-urlencoded")),
		("sql", Some("application/sql")),
		("eml", Some("message/rfc822")),
		("none", None),
	] {
		mount_body(&server, id, content_type, body.as_bytes()).await;
		let result = call_get_user(&handler, id).await;

		assert!(result.structured_content.is_none(), "{id}");
		assert_eq!(result.content.len(), 1, "{id}");
		let rmcp::model::ContentBlock::Text(text) = &result.content[0] else {
			panic!(
				"expected text content for {id}, got {:?}",
				result.content[0]
			);
		};
		assert_eq!(text.text, body, "{id}");
	}
}

#[tokio::test]
async fn test_call_tool_json_in_text_content_type_is_parsed() {
	let (server, handler) = setup().await;
	mount_body(&server, "mislabelled", Some("text/plain"), br#"{"id":"x"}"#).await;

	let result = call_get_user(&handler, "mislabelled").await;

	assert_eq!(result.structured_content, Some(json!({ "id": "x" })));
	let rmcp::model::ContentBlock::Text(text) = &result.content[0] else {
		panic!("expected text content, got {:?}", result.content[0]);
	};
	assert_eq!(
		serde_json::from_str::<Value>(&text.text).unwrap(),
		json!({ "id": "x" })
	);
}

#[tokio::test]
async fn test_call_tool_audio_response() {
	let (server, handler) = setup().await;
	let mp3: &[u8] = b"ID3\x04\x00\x00\x00\x00\x00\x00\xff\xfb";
	mount_body(&server, "audio", Some("audio/mpeg"), mp3).await;

	let result = call_get_user(&handler, "audio").await;

	assert!(result.structured_content.is_none());
	assert_eq!(result.content.len(), 1);
	let rmcp::model::ContentBlock::Audio(audio) = &result.content[0] else {
		panic!("expected audio content, got {:?}", result.content[0]);
	};
	use base64::Engine;
	assert_eq!(audio.mime_type, "audio/mpeg");
	assert_eq!(
		audio.data,
		base64::engine::general_purpose::STANDARD.encode(mp3)
	);
}

#[tokio::test]
async fn test_call_tool_binary_response_is_blob_resource() {
	let (server, handler) = setup().await;
	let bytes: &[u8] = b"%PDF-1.7\n\xff\xfe\x00\x80binary";

	for (id, content_type) in [
		("octet", "application/octet-stream"),
		("pdf", "application/pdf"),
		("multipart", "multipart/form-data"),
		("proto", "application/x-protobuf"),
	] {
		mount_body(&server, id, Some(content_type), bytes).await;
		let result = call_get_user(&handler, id).await;

		assert!(result.structured_content.is_none(), "{id}");
		assert_eq!(result.content.len(), 1, "{id}");
		let rmcp::model::ContentBlock::Resource(res) = &result.content[0] else {
			panic!(
				"expected resource content for {id}, got {:?}",
				result.content[0]
			);
		};
		let ResourceContents::BlobResourceContents {
			uri,
			mime_type,
			blob,
			..
		} = &res.resource
		else {
			panic!("expected blob resource for {id}, got {:?}", res.resource);
		};
		use base64::Engine;
		assert_eq!(uri, "tool://get_user");
		assert_eq!(mime_type.as_deref(), Some(content_type), "{id}");
		assert_eq!(
			*blob,
			base64::engine::general_purpose::STANDARD.encode(bytes),
			"{id}"
		);
	}
}

#[tokio::test]
async fn test_call_tool_octet_stream_ascii_body_is_text() {
	let (server, handler) = setup().await;
	mount_body(
		&server,
		"ascii",
		Some("application/octet-stream"),
		b"id,name\n1,ascii\n",
	)
	.await;

	let result = call_get_user(&handler, "ascii").await;

	let rmcp::model::ContentBlock::Text(text) = &result.content[0] else {
		panic!("expected text content, got {:?}", result.content[0]);
	};
	assert_eq!(text.text, "id,name\n1,ascii\n");
}

#[tokio::test]
async fn test_call_tool_untyped_binary_body_is_blob_resource() {
	let (server, handler) = setup().await;
	let bytes: &[u8] = b"\x89PNG\r\n\x1a\n\xff\xfe";
	mount_body(&server, "untyped", None, bytes).await;

	let result = call_get_user(&handler, "untyped").await;

	assert!(result.structured_content.is_none());
	let rmcp::model::ContentBlock::Resource(res) = &result.content[0] else {
		panic!("expected resource content, got {:?}", result.content[0]);
	};
	let rmcp::model::ResourceContents::BlobResourceContents {
		uri,
		mime_type,
		blob,
		..
	} = &res.resource
	else {
		panic!("expected blob resource, got {:?}", res.resource);
	};
	use base64::Engine;
	assert_eq!(uri, "tool://get_user");
	assert_eq!(mime_type.as_deref(), Some("application/octet-stream"));
	assert_eq!(
		*blob,
		base64::engine::general_purpose::STANDARD.encode(bytes)
	);
}

#[tokio::test]
async fn test_call_tool_empty_body_returns_no_content() {
	let (server, handler) = setup().await;
	mount_body(&server, "empty", Some("image/png"), b"").await;

	let result = call_get_user(&handler, "empty").await;

	assert!(result.content.is_empty());
	assert!(result.structured_content.is_none());
}

#[tokio::test]
async fn test_normalize_url_path_empty_prefix() {
	// Test the fix for double slash issue when prefix is empty (host/port config)
	let result = super::normalize_url_path("", "/mqtt/healthcheck");
	assert_eq!(result, "/mqtt/healthcheck");
}

#[tokio::test]
async fn test_normalize_url_path_with_prefix() {
	// Test with a prefix that has trailing slash
	let result = super::normalize_url_path("/api/v3/", "/pet");
	assert_eq!(result, "/api/v3/pet");
}

#[tokio::test]
async fn test_normalize_url_path_prefix_no_trailing_slash() {
	// Test with a prefix without trailing slash
	let result = super::normalize_url_path("/api/v3", "/pet");
	assert_eq!(result, "/api/v3/pet");
}

#[tokio::test]
async fn test_normalize_url_path_path_without_leading_slash() {
	// Test with path that doesn't start with slash
	let result = super::normalize_url_path("/api/v3", "pet");
	assert_eq!(result, "/api/v3/pet");
}

#[rstest]
#[case::empty_prefix("", "/mqtt/healthcheck", "/mqtt/healthcheck")]
#[case::with_prefix("/api/v3/", "/pet", "/api/v3/pet")]
#[case::prefix_no_trailing_slash("/api/v3", "/pet", "/api/v3/pet")]
#[case::without_leading_slash("/api/v3", "pet", "/api/v3/pet")]
#[case::empty_prefix_path_without_slash("", "pet", "/pet")]
fn test_normalize_url_path(#[case] prefix: &str, #[case] path: &str, #[case] expected: &str) {
	let result = super::normalize_url_path(prefix, path);
	assert_eq!(result, expected);
}

fn openapi_with_servers(servers: serde_json::Value) -> OpenAPI {
	let spec = json!({
		"openapi": "3.0.0",
		"info": { "title": "Test", "version": "1.0.0" },
		"servers": servers,
		"paths": { "/x": { "get": { "operationId": "getX", "responses": { "200": { "description": "ok" } } } } }
	});
	serde_json::from_value(spec).expect("valid OpenAPI spec")
}

#[rstest]
#[case::full_url_root("https://api.example.com/", "")]
#[case::full_url_no_trailing_slash("https://api.example.com", "")]
#[case::full_url_with_path("https://api.example.com/v2", "/v2")]
#[case::full_url_with_path_trailing_slash("https://api.example.com/v2/", "/v2")]
#[case::full_url_with_host_variable("https://{tenant}.example.com/v1", "/v1")]
#[case::full_url_with_host_variable_no_path("https://{tenant}.example.com", "")]
#[case::full_url_with_host_variable_root("https://{tenant}.example.com/", "")]
#[case::full_url_with_path_variable("https://api.example.com/v1/{version}", "/v1/{version}")]
#[case::relative_path("/api/v1", "/api/v1")]
#[case::empty_string("", "")]
fn test_get_server_prefix(#[case] server_url: &str, #[case] expected: &str) {
	let spec = openapi_with_servers(json!([{ "url": server_url }]));
	let result = super::get_server_prefix(&spec).expect("should succeed");
	assert_eq!(result, expected, "server_url={server_url}");
}

#[tokio::test]
async fn test_get_server_prefix_empty_servers() {
	let spec = openapi_with_servers(json!([]));
	let result = super::get_server_prefix(&spec).expect("should succeed");
	assert_eq!(result, "");
}

#[tokio::test]
async fn test_get_server_prefix_multiple_servers_err() {
	let spec = openapi_with_servers(json!([
		{ "url": "https://api.example.com/" },
		{ "url": "https://api2.example.com/" }
	]));
	let result = super::get_server_prefix(&spec);
	assert!(result.is_err(), "multiple servers should yield error");
}

fn tool_schema_for<'a>(
	tools: &'a [(Tool, UpstreamOpenAPICall)],
	tool_name: &str,
) -> &'a serde_json::Map<String, serde_json::Value> {
	tools
		.iter()
		.find(|(tool, _)| tool.name == tool_name)
		.map(|(tool, _)| &*tool.input_schema)
		.expect("tool should exist")
}

fn nested_schema<'a>(
	schema: &'a serde_json::Map<String, serde_json::Value>,
	name: &str,
) -> &'a serde_json::Map<String, serde_json::Value> {
	schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.and_then(|props| props.get(name))
		.and_then(serde_json::Value::as_object)
		.expect("nested schema should exist")
}

#[test]
fn test_parse_openapi_schema_maps_summary_to_tool_title() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Titles", "version": "1.0.0"},
		"paths": {
			"/tags": {
				"get": {
					"operationId": "getTagsForWorkspace",
					"summary": "Get tags in a workspace",
					"description": "Returns the tags in a workspace",
					"responses": {"200": {"description": "ok"}}
				}
			},
			"/users": {
				"get": {
					"operationId": "getUsers",
					"description": "Returns the users",
					"responses": {"200": {"description": "ok"}}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let (with_summary, _) = tools
		.iter()
		.find(|(tool, _)| tool.name == "getTagsForWorkspace")
		.expect("tool should exist");
	assert_eq!(
		with_summary.title.as_deref(),
		Some("Get tags in a workspace")
	);
	assert_eq!(
		with_summary.description.as_deref(),
		Some("Returns the tags in a workspace")
	);

	let (without_summary, _) = tools
		.iter()
		.find(|(tool, _)| tool.name == "getUsers")
		.expect("tool should exist");
	assert_eq!(without_summary.title, None);
}

#[rstest]
#[case::required_true(Some(true))]
#[case::required_omitted(None)]
#[case::required_false(Some(false))]
fn test_parse_openapi_schema_requires_path_item_parameters(#[case] required: Option<bool>) {
	let mut parameter = json!({
		"name": "workspace_gid",
		"in": "path",
		"schema": {"type": "string"}
	});
	if let Some(required) = required {
		parameter
			.as_object_mut()
			.unwrap()
			.insert("required".to_string(), json!(required));
	}
	let open_api: OpenAPI = serde_json::from_value(json!({
		"openapi": "3.0.0",
		"info": {"title": "Path Params", "version": "1.0.0"},
		"paths": {
			"/workspaces/{workspace_gid}/tags": {
				"parameters": [parameter],
				"get": {
					"operationId": "getTagsForWorkspace",
					"summary": "Get tags in a workspace",
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}))
	.expect("parseable OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");
	let (_tool, upstream) = tools
		.iter()
		.find(|(tool, _)| tool.name == "getTagsForWorkspace")
		.expect("tool should exist");

	assert_eq!(upstream.path, "/workspaces/{workspace_gid}/tags");

	let schema = tool_schema_for(&tools, "getTagsForWorkspace");
	let required = schema
		.get("required")
		.and_then(serde_json::Value::as_array)
		.expect("tool schema should include required array");
	assert!(
		required.iter().any(|value| value == "path"),
		"path should be required in the tool schema"
	);
	let path_schema = nested_schema(schema, "path");
	let properties = path_schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("path object should include properties");
	assert!(
		properties.contains_key("workspace_gid"),
		"path-level workspace_gid should be exposed in tool schema"
	);
	let required = path_schema
		.get("required")
		.and_then(serde_json::Value::as_array)
		.expect("path object should include required array");
	assert!(
		required.iter().any(|value| value == "workspace_gid"),
		"workspace_gid should be required in the path schema"
	);
}

#[test]
fn test_parse_openapi_schema_operation_level_parameter_overrides_path_level_parameter() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Path Params", "version": "1.0.0"},
		"paths": {
			"/workspaces/{workspace_gid}/tags/{tag_gid}": {
				"parameters": [
					{
						"name": "workspace_gid",
						"in": "path",
						"required": true,
						"description": "path-level parameter",
						"schema": {"type": "string"}
					},
					{
						"name": "tag_gid",
						"in": "path",
						"required": true,
						"schema": {"type": "string"}
					}
				],
				"get": {
					"operationId": "getWorkspaceTag",
					"parameters": [
						{
							"name": "workspace_gid",
							"in": "path",
							"description": "operation-level parameter",
							"schema": {"type": "string", "pattern": "^ws_"}
						}
					],
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("parseable OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let schema = tool_schema_for(&tools, "getWorkspaceTag");
	let path_schema = nested_schema(schema, "path");
	let path_properties = path_schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("path object should include properties");
	let workspace_gid = path_properties
		.get("workspace_gid")
		.and_then(serde_json::Value::as_object)
		.expect("workspace_gid property should exist");
	assert_eq!(
		workspace_gid.get("description"),
		Some(&json!("operation-level parameter"))
	);
	assert_eq!(workspace_gid.get("pattern"), Some(&json!("^ws_")));

	let required = path_schema
		.get("required")
		.and_then(serde_json::Value::as_array)
		.expect("path object should include required array");
	assert_eq!(required, &vec![json!("workspace_gid"), json!("tag_gid")]);

	assert!(
		path_properties.contains_key("tag_gid"),
		"the unmodified sibling path parameter should keep its slot"
	);
}

#[test]
fn test_parse_openapi_schema_operation_level_header_override_is_case_insensitive() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Header Params", "version": "1.0.0"},
		"paths": {
			"/workspaces": {
				"parameters": [
					{
						"name": "X-Request-Id",
						"in": "header",
						"required": true,
						"description": "path-level header",
						"schema": {"type": "string"}
					}
				],
				"get": {
					"operationId": "listWorkspaces",
					"parameters": [
						{
							"name": "x-request-id",
							"in": "header",
							"required": true,
							"description": "operation-level header",
							"schema": {"type": "string", "pattern": "^req_"}
						}
					],
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");
	let (tool, upstream) = tools
		.iter()
		.find(|(tool, _)| tool.name == "listWorkspaces")
		.expect("tool should exist");

	assert_eq!(
		upstream.allowed_headers,
		HashSet::from(["x-request-id".to_string()])
	);

	let schema = &*tool.input_schema;
	let header_schema = nested_schema(schema, "header");
	let header_properties = header_schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("header object should include properties");
	assert_eq!(header_properties.len(), 1);
	let request_id = header_properties
		.get("x-request-id")
		.and_then(serde_json::Value::as_object)
		.expect("operation-level header should win");
	assert_eq!(
		request_id.get("description"),
		Some(&json!("operation-level header"))
	);
	assert_eq!(request_id.get("pattern"), Some(&json!("^req_")));

	let required = header_schema
		.get("required")
		.and_then(serde_json::Value::as_array)
		.expect("header object should include required array");
	assert_eq!(required, &vec![json!("x-request-id")]);
}

#[test]
fn test_parse_openapi_schema_ignores_path_level_cookie_parameters() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Cookie Params", "version": "1.0.0"},
		"paths": {
			"/workspaces/{workspace_gid}/tags": {
				"parameters": [
					{
						"name": "session",
						"in": "cookie",
						"required": false,
						"schema": {"type": "string"}
					},
					{
						"name": "workspace_gid",
						"in": "path",
						"required": true,
						"schema": {"type": "string"}
					}
				],
				"get": {
					"operationId": "getTagsForWorkspace",
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let schema = tool_schema_for(&tools, "getTagsForWorkspace");
	let properties = schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("root schema should include properties");
	assert!(
		!properties.contains_key("cookie"),
		"path-level cookie parameters should not create a cookie schema"
	);

	let path_schema = nested_schema(schema, "path");
	let path_properties = path_schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("path object should include properties");
	assert!(path_properties.contains_key("workspace_gid"));
}

#[test]
fn test_parse_openapi_schema_bundles_recursive_component_schemas() {
	let raw = r##"{
		"openapi": "3.0.0",
		"info": {"title": "Recursive schemas", "version": "1.0.0"},
		"paths": {
			"/nodes": {
				"post": {
					"operationId": "createNode",
					"parameters": [{
						"name": "root",
						"in": "query",
						"required": true,
						"schema": {"$ref": "#/components/schemas/A"}
					}],
					"requestBody": {
						"required": true,
						"content": {
							"application/json": {
								"schema": {"$ref": "#/components/schemas/Node"}
							}
						}
					},
					"responses": {"200": {"description": "ok"}}
				}
			}
		},
		"components": {
			"schemas": {
				"Node": {
					"type": "object",
					"properties": {
						"children": {
							"type": "array",
							"items": {"$ref": "#/components/schemas/Node"}
						}
					}
				},
				"A": {
					"type": "object",
					"properties": {"b": {"$ref": "#/components/schemas/B"}}
				},
				"B": {
					"type": "object",
					"properties": {"a": {"$ref": "#/components/schemas/A"}}
				},
				"Unused": {"type": "string"}
			}
		}
	}"##;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("recursive schemas should parse");

	assert_eq!(
		Value::Object(tool_schema_for(&tools, "createNode").clone()),
		json!({
			"type": "object",
			"required": ["body", "query"],
			"properties": {
				"body": {"$ref": "#/$defs/Node"},
				"query": {
					"type": "object",
					"required": ["root"],
					"properties": {"root": {"$ref": "#/$defs/A"}}
				}
			},
			"$defs": {
				"Node": {
					"type": "object",
					"properties": {
						"children": {
							"type": "array",
							"items": {"$ref": "#/$defs/Node"}
						}
					}
				},
				"A": {
					"type": "object",
					"properties": {"b": {"$ref": "#/$defs/B"}}
				},
				"B": {
					"type": "object",
					"properties": {"a": {"$ref": "#/$defs/A"}}
				}
			}
		})
	);
}

#[test]
fn test_bundle_component_schema_refs_rejects_other_component_refs() {
	let open_api: OpenAPI = serde_json::from_value(json!({
		"openapi": "3.0.0",
		"info": {"title": "Invalid schema ref", "version": "1.0.0"},
		"paths": {},
		"components": {
			"schemas": {
				"A": {"$ref": "#/components/parameters/not-a-schema"}
			}
		}
	}))
	.expect("valid OpenAPI document");
	let mut schema = json!({"$ref": "#/components/schemas/A"});

	assert!(matches!(
		super::bundle_component_schema_refs(&mut schema, &open_api),
		Err(ParseError::UnsupportedReference(reference))
			if reference == "#/components/parameters/not-a-schema"
	));
}

#[rstest]
#[case::empty_string(json!({"verbose": ""}), vec![("verbose", "")])]
#[case::string_value(json!({"verbose": "true"}), vec![("verbose", "true")])]
#[case::boolean_true(json!({"verbose": true}), vec![("verbose", "true")])]
#[case::boolean_false(json!({"verbose": false}), vec![("verbose", "false")])]
#[case::integer_value(json!({"verbose": "123"}), vec![("verbose", "123")])]
#[case::special_chars(json!({"verbose": "hello world"}), vec![("verbose", "hello world")])]
#[case::array_values(json!({"verbose": ["a", "b", "c"]}), vec![("verbose", "a"), ("verbose", "b"), ("verbose", "c")])]
#[case::ampersand_in_value(json!({"verbose": "foo&admin=true"}), vec![("verbose", "foo&admin=true")])]
#[case::equals_in_value(json!({"verbose": "foo=bar"}), vec![("verbose", "foo=bar")])]
#[case::question_mark_in_value(json!({"verbose": "foo?bar"}), vec![("verbose", "foo?bar")])]
#[case::combined_injection(json!({"verbose": "x&evil=1&admin=true"}), vec![("verbose", "x&evil=1&admin=true")])]
#[tokio::test]
async fn test_query_param_types(
	#[case] query_args: serde_json::Value,
	#[case] expected_params: Vec<(&str, &str)>,
) {
	let (server, handler) = setup().await;

	let user_id = "test-user";

	let mut mock = Mock::given(method("GET")).and(path(format!("/users/{user_id}")));
	for (key, value) in &expected_params {
		mock = mock.and(query_param(*key, *value));
	}
	mock
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": user_id })))
		.expect(1)
		.mount(&server)
		.await;

	let args = json!({
		"path": { "user_id": user_id },
		"query": query_args
	});

	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok(), "Expected success, got: {:?}", result.err());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		json!({ "id": user_id })
	);
}

#[rstest]
#[case::simple_id("123", "/users/123")]
#[case::numeric_id("456", "/users/456")]
#[case::spaces("user name", "/users/user%20name")]
#[case::unicode("user\u{00e9}", "/users/user%C3%A9")]
#[case::dotted_value("v1.2-file..name", "/users/v1.2-file..name")]
#[case::embedded_slashes("user-1/o/er-1001", "/users/user-1%2Fo%2Fer-1001")]
#[case::encoded_project_path("group/project", "/users/group%2Fproject")]
#[case::query_injection("123?admin=true", "/users/123%3Fadmin%3Dtrue")]
#[case::query_with_ampersand("123?a=1&b=2", "/users/123%3Fa%3D1%26b%3D2")]
#[case::hash_fragment("user#section", "/users/user%23section")]
#[case::ampersand_in_path("user&admin=true", "/users/user%26admin%3Dtrue")]
#[tokio::test]
async fn test_path_param_encoding(#[case] user_id: &str, #[case] expected_path: &str) {
	let (server, handler) = setup().await;

	Mock::given(method("GET"))
		.and(path(expected_path))
		.respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": user_id })))
		.expect(1)
		.mount(&server)
		.await;

	let args = json!({ "path": { "user_id": user_id } });

	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok(), "Expected success, got: {:?}", result.err());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		json!({ "id": user_id })
	);
}

#[rstest]
#[case::empty("")]
#[case::dot(".")]
#[case::dot_dot("..")]
#[case::leading_parent("../admin")]
#[case::leading_current("./profile")]
#[case::embedded_parent("user/../admin")]
#[case::repeated_separator("user//../admin")]
#[case::backslash_parent("..\\admin")]
#[case::embedded_backslash_parent("user\\..\\admin")]
fn rejects_unsafe_path_params(#[case] value: &str) {
	let params = json!({ "user_id": value }).as_object().unwrap().clone();
	assert!(substitute_path_params("/users/{user_id}", &params).is_err());
}

#[tokio::test]
async fn rejects_traversal_before_sending() {
	let (server, handler) = setup().await;
	let args = json!({ "path": { "user_id": "../admin" } });

	let error = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap_err();

	assert!(matches!(error, UpstreamError::InvalidRequest(_)));
	assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn rejects_segment_injection_before_sending() {
	let (server, handler) = setup().await;
	let args = json!({ "path": { "user_id": "123/../admin" } });

	let error = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap_err();

	assert!(matches!(error, UpstreamError::InvalidRequest(_)));
	assert!(server.received_requests().await.unwrap().is_empty());
}

#[rstest]
#[case::missing(json!({}), "path parameter 'user_id' is missing")]
#[case::null(json!({"user_id": null}), "path parameter 'user_id' must be a string or number")]
#[case::boolean(json!({"user_id": true}), "path parameter 'user_id' must be a string or number")]
#[case::array(json!({"user_id": []}), "path parameter 'user_id' must be a string or number")]
#[case::object(json!({"user_id": {}}), "path parameter 'user_id' must be a string or number")]
fn rejects_missing_or_unsupported_path_params(#[case] params: Value, #[case] expected_error: &str) {
	let error = substitute_path_params("/users/{user_id}", params.as_object().unwrap()).unwrap_err();
	assert_eq!(error.to_string(), expected_error);
}

#[test]
fn accepts_numeric_path_params() {
	let params = json!({ "user_id": 123 }).as_object().unwrap().clone();
	assert_eq!(
		substitute_path_params("/users/{user_id}", &params).unwrap(),
		"/users/123"
	);
}

#[tokio::test]
async fn rejects_multi_parameter_dot_segment_traversal_before_sending() {
	let (server, handler) = setup().await;
	let args = json!({
		"path": {"tenant": "..", "kind": "..", "id": "internal"}
	});

	let error = handler
		.call_tool(
			"get_doc",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await
		.unwrap_err();

	assert!(matches!(error, UpstreamError::InvalidRequest(_)));
	assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn test_schema_defined_headers_work() {
	let (server, handler) = setup().await;

	let user_id = "custom-header-test";
	let expected_response = json!({ "id": user_id });

	// Only X-Request-ID is defined in the schema for get_user tool
	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.and(header("X-Request-ID", "my-request-123"))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.expect(1)
		.mount(&server)
		.await;

	let args = json!({
		"path": { "user_id": user_id },
		"header": {
			"X-Request-ID": "my-request-123"
		}
	});

	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(
		result.is_ok(),
		"Schema-defined headers should work: {:?}",
		result.err()
	);
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

// Custom matcher to verify a header is NOT present
struct HeaderNotPresent {
	header_name: String,
}

impl HeaderNotPresent {
	fn new(header_name: impl Into<String>) -> Self {
		Self {
			header_name: header_name.into(),
		}
	}
}

impl Match for HeaderNotPresent {
	fn matches(&self, request: &Request) -> bool {
		!request.headers.contains_key(self.header_name.as_str())
	}
}

#[tokio::test]
async fn test_blocked_headers_are_ignored() {
	let (server, handler) = setup().await;

	let request_body = json!({ "name": "Test User", "email": "test@example.com" });
	let expected_response = json!({ "id": "new-user", "name": "Test User" });

	Mock::given(method("POST"))
		.and(path("/users"))
		.and(header("content-length", "47")) // length of request_body
		.and(header("content-type", "application/json"))
		.and(HeaderNotPresent::new("transfer-encoding"))
		.and(body_json(&request_body))
		.respond_with(ResponseTemplate::new(201).set_body_json(&expected_response))
		.expect(1)
		.mount(&server)
		.await;

	let args = json!({
		"body": request_body,
		"header": {
			"content-length": "999999999",
			"content-type": "text/plain",
			"transfer-encoding": "chunked",
			"host": "evil.com"
		}
	});

	let result = handler
		.call_tool(
			"create_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	// The request should succeed with the correct headers (blocked headers ignored)
	assert!(result.is_ok(), "Request should succeed: {:?}", result.err());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_headers_not_in_schema_are_ignored() {
	let (server, handler) = setup().await;

	let user_id = "schema-header-test";
	let expected_response = json!({ "id": user_id });

	// Only expect X-Request-ID (defined in schema), NOT X-Malicious-Header
	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.and(header("X-Request-ID", "valid-request"))
		.and(HeaderNotPresent::new("X-Malicious-Header"))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.expect(1)
		.mount(&server)
		.await;

	let args = json!({
		"path": { "user_id": user_id },
		"header": {
			"X-Request-ID": "valid-request",
			"X-Malicious-Header": "should-be-ignored"
		}
	});

	let result = handler
		.call_tool(
			"get_user",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(
		result.is_ok(),
		"Request should succeed with schema-defined headers: {:?}",
		result.err()
	);
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn test_call_tool_structured_content_fallback() {
	// Test that CallToolResult has both content and structured_content populated
	// This verifies our backwards compatibility fix for langchain-mcp-adapter
	let (server, handler) = setup().await;

	let user_id = "test123";
	let expected_response = json!({ "id": user_id, "name": "Test User", "status": "active" });

	Mock::given(method("GET"))
		.and(path(format!("/users/{user_id}")))
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	// Test the MCP message handling directly
	use rmcp::model::*;

	let request = JsonRpcRequest {
		jsonrpc: JsonRpcVersion2_0,
		id: RequestId::String("test-123".into()),
		request: ClientRequest::CallToolRequest(CallToolRequest::new(
			CallToolRequestParams::new("get_user").with_arguments(
				json!({ "path": { "user_id": user_id } })
					.as_object()
					.unwrap()
					.clone(),
			),
		)),
	};

	let result = handler
		.send_message(request, &IncomingRequestContext::empty())
		.await;
	assert!(result.is_ok(), "send_message should succeed");

	let messages = result.unwrap();

	// Convert Messages to Vec to inspect CallToolResult
	use futures_util::StreamExt;
	let mut message_stream = messages;
	let message_result = message_stream
		.next()
		.await
		.expect("Should receive at least one message");

	// Handle the Result<JsonRpcMessage, ClientError> wrapper
	let server_msg = message_result.expect("Message processing should succeed");

	let JsonRpcMessage::Response(response) = server_msg else {
		panic!("Should receive a Response message, got: {:?}", server_msg);
	};

	let ServerResult::CallToolResult(call_result) = &response.result else {
		panic!(
			"Response should contain CallToolResult, got: {:?}",
			response.result
		);
	};

	// Test 1: content field should NOT be empty (our backwards compatibility fix)
	assert!(
		!call_result.content.is_empty(),
		"content field should not be empty after our fix"
	);
	assert_eq!(
		call_result.content.len(),
		1,
		"content should have exactly one item"
	);

	// Test 2: structured_content should contain the original JSON
	assert!(
		call_result.structured_content.is_some(),
		"structured_content should be populated"
	);
	let structured_content = call_result.structured_content.as_ref().unwrap();
	assert_eq!(
		*structured_content, expected_response,
		"structured_content should contain original API response"
	);

	// Test 3: content[0] should contain serialized JSON as text
	let content_item = call_result
		.content
		.first()
		.expect("content should have at least one item");

	let rmcp::model::ContentBlock::Text(text_content) = content_item else {
		panic!(
			"content[0] should be Text content type, got: {:?}",
			content_item
		);
	};

	let serialized_json = &text_content.text;
	let parsed_from_content: serde_json::Value =
		serde_json::from_str(serialized_json).expect("content should contain valid JSON string");
	assert_eq!(
		parsed_from_content, expected_response,
		"content should contain serialized version of API response"
	);

	// Test 4: Both fields should represent the same data
	assert_eq!(
		parsed_from_content, *structured_content,
		"content and structured_content should represent the same data"
	);
}

#[tokio::test]
async fn test_openapi_from_url() {
	// Test creating LocalMcpTargetSpec::OpenAPI with URL schema and converting to runtime backend
	let server = MockServer::start().await;

	// Mock OpenAPI schema response
	let openapi_json = json!({
		"openapi": "3.0.0",
		"info": {
			"title": "User API",
			"version": "1.0.0"
		},
		"paths": {
			"/users/{user_id}": {
				"get": {
					"summary": "Get user details",
					"operationId": "getUser",
					"parameters": [
						{
							"name": "user_id",
							"in": "path",
							"required": true,
							"schema": {
								"type": "string"
							}
						}
					],
					"responses": {
						"200": {
							"description": "User details",
							"content": {
								"application/json": {
									"schema": {
										"type": "object",
										"properties": {
											"id": {"type": "string"},
											"name": {"type": "string"}
										}
									}
								}
							}
						}
					}
				}
			},
			"/users": {
				"post": {
					"summary": "Create a new user",
					"operationId": "createUser",
					"requestBody": {
						"required": true,
						"content": {
							"application/json": {
								"schema": {
									"type": "object",
									"properties": {
										"name": {"type": "string"},
										"email": {"type": "string"}
									},
									"required": ["name", "email"]
								}
							}
						}
					},
					"responses": {
						"201": {
							"description": "User created",
							"content": {
								"application/json": {
									"schema": {
										"type": "object",
										"properties": {
											"id": {"type": "string"},
											"name": {"type": "string"},
											"email": {"type": "string"}
										}
									}
								}
							}
						}
					}
				}
			}
		}
	});

	Mock::given(method("GET"))
		.and(path("/openapi.json"))
		.respond_with(ResponseTemplate::new(200).set_body_json(&openapi_json))
		.mount(&server)
		.await;

	// Create client
	let client = Client::new(
		&client::Config {
			resolver_cfg: ResolverConfig::default(),
			resolver_opts: ResolverOpts::default(),
			max_ttl: None,
		},
		None,
		BackendConfig::default(),
		None,
	);

	// Create LocalMcpTargetSpec::OpenAPI with remote URL schema
	let schema_url = format!("{}/openapi.json", server.uri());

	// Use serde_json to create McpBackendHost since fields are private
	let backend_json = json!({
		"host": "https://api.users.com"
	});
	let backend: McpBackendHost = serde_json::from_value(backend_json).unwrap();

	let local_target_spec = LocalMcpTargetSpec::OpenAPI {
		backend,
		schema: FileInlineOrRemote::Remote {
			url: schema_url.parse().unwrap(),
		},
	};

	// Create a LocalBackend::MCP to test the full conversion pipeline
	let local_backend = LocalBackend::MCP(LocalMcpBackend {
		targets: vec![Arc::new(LocalMcpTarget {
			name: "users-api".into(),
			condition: None,
			spec: local_target_spec,
			policies: None,
			list_cache: None,
		})],
		stateful_mode: McpStatefulMode::Stateful,
		prefix_mode: None,
		failure_mode: None,
		sse_keep_alive: None,
		dns_rebinding_protection: false,
		server: None,
	});

	// Convert to runtime backends
	let backend_name = ResourceName::new("test-users".into(), "".into());
	let resources = crate::resource_manager::ResourceFetcher::direct(client);
	let result = local_backend
		.as_backends(
			backend_name,
			&resources,
			crate::mcp::DEFAULT_SESSION_IDLE_TTL,
		)
		.await;

	// Verify the conversion succeeded
	assert!(
		result.is_ok(),
		"Should successfully convert LocalBackend::MCP with remote OpenAPI schema"
	);
	let backends = result.unwrap();

	// Should have at least one backend
	assert!(!backends.is_empty(), "Should have at least one backend");

	// Find the MCP backend
	let mcp_backend = backends
		.iter()
		.find(|b| matches!(b.backend, Backend::MCP(_, _)));
	assert!(mcp_backend.is_some(), "Should contain an MCP backend");

	if let Some(backend_with_policies) = mcp_backend
		&& let Backend::MCP(_, mcp_backend) = &backend_with_policies.backend
	{
		assert_eq!(mcp_backend.targets.len(), 1);

		// Verify the target was converted to OpenAPI
		let target = &mcp_backend.targets[0];
		assert_eq!(target.name.as_str(), "users-api");

		// Verify it's an OpenAPI target spec with the fetched schema
		if let crate::types::agent::McpTargetSpec::OpenAPI(openapi_target) = &target.spec {
			let mut tools: Vec<_> = openapi_target
				.tools
				.iter()
				.map(|(t, _)| (t.name.as_ref(), t.title.as_deref()))
				.collect();
			tools.sort();
			assert_eq!(
				tools,
				vec![
					("createUser", Some("Create a new user")),
					("getUser", Some("Get user details")),
				]
			);
		} else {
			panic!("Expected OpenAPI target spec, got {:?}", target.spec);
		}
	}
}

#[test]
fn test_parse_openapi_schema_octet_stream_body() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Binary Upload", "version": "1.0.0"},
		"paths": {
			"/upload": {
				"post": {
					"operationId": "uploadFile",
					"requestBody": {
						"required": true,
						"content": {
							"application/octet-stream": {
								"schema": {"type": "string", "format": "binary"}
							}
						}
					},
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let (tool, upstream) = tools
		.iter()
		.find(|(tool, _)| tool.name == "uploadFile")
		.expect("tool should exist");

	assert_eq!(
		upstream.content_type.as_deref(),
		Some("application/octet-stream")
	);

	let schema = &*tool.input_schema;
	let properties = schema
		.get("properties")
		.and_then(serde_json::Value::as_object)
		.expect("root schema should include properties");
	assert!(
		properties.contains_key("body"),
		"body property should exist"
	);

	let body_schema = properties
		.get("body")
		.and_then(serde_json::Value::as_object)
		.expect("body should be an object");
	assert_eq!(body_schema.get("type"), Some(&json!("string")));
	assert_eq!(body_schema.get("format"), Some(&json!("byte")));

	let required = schema
		.get("required")
		.and_then(serde_json::Value::as_array)
		.expect("root schema should include required array");
	assert!(
		required.iter().any(|v| v == "body"),
		"body should be required"
	);
}

#[test]
fn test_parse_openapi_schema_json_preferred_over_octet_stream() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "Multi Content", "version": "1.0.0"},
		"paths": {
			"/data": {
				"post": {
					"operationId": "postData",
					"requestBody": {
						"required": true,
						"content": {
							"application/json": {
								"schema": {
									"type": "object",
									"properties": {
										"name": {"type": "string"}
									}
								}
							},
							"application/octet-stream": {
								"schema": {"type": "string", "format": "binary"}
							}
						}
					},
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let (_tool, upstream) = tools
		.iter()
		.find(|(tool, _)| tool.name == "postData")
		.expect("tool should exist");

	assert_eq!(
		upstream.content_type, None,
		"JSON path should be taken, no special content_type"
	);
}

#[test]
fn test_parse_openapi_schema_unsupported_content_type_no_body_param() {
	let raw = r#"{
		"openapi": "3.0.0",
		"info": {"title": "XML Only", "version": "1.0.0"},
		"paths": {
			"/xml": {
				"post": {
					"operationId": "postXml",
					"requestBody": {
						"required": true,
						"content": {
							"text/xml": {
								"schema": {"type": "string"}
							}
						}
					},
					"responses": {
						"200": {"description": "ok"}
					}
				}
			}
		}
	}"#;
	let open_api: OpenAPI = serde_json::from_str(raw).expect("valid OpenAPI schema");
	let tools = super::parse_openapi_schema(&open_api).expect("schema should parse");

	let (tool, _upstream) = tools
		.iter()
		.find(|(tool, _)| tool.name == "postXml")
		.expect("tool should exist");

	let schema = &*tool.input_schema;
	let properties = schema
		.get("properties")
		.and_then(serde_json::Value::as_object);
	let has_body = properties.is_some_and(|p| p.contains_key("body"));
	assert!(
		!has_body,
		"unsupported content type should not produce a body parameter"
	);
}

struct BinaryBodyMatcher {
	expected_bytes: Vec<u8>,
}

impl Match for BinaryBodyMatcher {
	fn matches(&self, request: &Request) -> bool {
		request.body == self.expected_bytes
	}
}

#[tokio::test]
async fn test_call_tool_with_binary_body() {
	let server = MockServer::start().await;
	let host = server.uri();
	let parsed = reqwest::Url::parse(&host).unwrap();
	let config = crate::config::parse_config("{}".to_string(), None).unwrap();
	let encoder = config.session_encoder.clone();
	let stores = Stores::with_ipv6_enabled(config.ipv6_enabled);
	let client = Client::new(
		&client::Config {
			resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
			resolver_opts: hickory_resolver::config::ResolverOpts::default(),
			max_ttl: None,
		},
		None,
		BackendConfig::default(),
		None,
	);
	let pi = Arc::new(ProxyInputs {
		cfg: Arc::new(config),
		stores: stores.clone(),
		metrics: Arc::new(crate::metrics::Metrics::new(
			agent_core::metrics::sub_registry(&mut prometheus_client::registry::Registry::default()),
			Default::default(),
			Default::default(),
		)),
		model_catalog: crate::llm::catalog::ModelCatalog::empty(),
		admin: None,
		stats: None,
		upstream: client.clone(),
		ca: None,
		spiffe: None,
		mcp_state: mcp::router::App::new(stores.clone(), encoder),
		admission: Default::default(),
	});

	let client = PolicyClient::new(pi.clone());

	let test_tool_upload = Tool::new(
		Cow::Borrowed("upload_file"),
		Cow::Borrowed("Upload a binary file"),
		Arc::new(
			json!({
				"type": "object",
				"properties": {
					"body": {
						"type": "string",
						"format": "byte",
						"description": "Base64-encoded binary content"
					}
				},
				"required": ["body"]
			})
			.as_object()
			.unwrap()
			.clone(),
		),
	);
	let upstream_call_upload = UpstreamOpenAPICall {
		method: "POST".to_string(),
		path: "/upload".to_string(),
		allowed_headers: HashSet::new(),
		content_type: Some("application/octet-stream".to_string()),
	};

	let backend = SimpleBackend::Opaque(
		ResourceName::new(strng::literal!("dummy"), "".into()),
		Target::Hostname(
			parsed.host().unwrap().to_string().into(),
			parsed.port().unwrap_or(8080),
		),
	);
	let upstream_client = super::super::McpHttpClient::new(
		client,
		backend,
		BackendPolicies::default(),
		false,
		"test-target".to_string(),
	);
	let handler = Handler::new(
		upstream_client,
		vec![(test_tool_upload, upstream_call_upload)].into(),
		"".to_string(),
	);

	let binary_data: Vec<u8> = vec![0x00, 0x01, 0x02, 0xFF, 0xFE, 0xFD];
	use base64::Engine;
	let encoded = base64::engine::general_purpose::STANDARD.encode(&binary_data);
	let expected_response = json!({ "status": "uploaded" });

	Mock::given(method("POST"))
		.and(path("/upload"))
		.and(header("content-type", "application/octet-stream"))
		.and(BinaryBodyMatcher {
			expected_bytes: binary_data,
		})
		.respond_with(ResponseTemplate::new(200).set_body_json(&expected_response))
		.mount(&server)
		.await;

	let args = json!({ "body": encoded });
	let result = handler
		.call_tool(
			"upload_file",
			Some(args.as_object().unwrap().clone()),
			&IncomingRequestContext::empty(),
		)
		.await;

	assert!(result.is_ok(), "Expected success, got: {:?}", result.err());
	assert_eq!(
		result.unwrap().structured_content.unwrap(),
		expected_response
	);
}

#[tokio::test]
async fn initialize_echoes_supported_legacy_protocol_version() {
	use futures_util::StreamExt;
	use rmcp::model::*;

	let (_, handler) = setup().await;
	let request = JsonRpcRequest {
		jsonrpc: JsonRpcVersion2_0,
		id: RequestId::Number(1),
		request: ClientRequest::InitializeRequest(InitializeRequest::new(
			InitializeRequestParams::new(
				ClientCapabilities::default(),
				Implementation::new("repro", "1.0"),
			)
			.with_protocol_version(ProtocolVersion::V_2025_11_25),
		)),
	};
	let mut stream = handler
		.send_message(request, &IncomingRequestContext::empty())
		.await
		.unwrap();
	let first = stream.next().await.unwrap().unwrap();
	let value = serde_json::to_value(first).unwrap();
	assert_eq!(value["result"]["protocolVersion"], json!("2025-11-25"));
}

#[tokio::test]
async fn initialize_falls_back_when_client_requests_modern_only_version() {
	use futures_util::StreamExt;
	use rmcp::model::*;

	let (_, handler) = setup().await;
	let request = JsonRpcRequest {
		jsonrpc: JsonRpcVersion2_0,
		id: RequestId::Number(2),
		request: ClientRequest::InitializeRequest(InitializeRequest::new(
			InitializeRequestParams::new(
				ClientCapabilities::default(),
				Implementation::new("repro", "1.0"),
			)
			.with_protocol_version(ProtocolVersion::V_2026_07_28),
		)),
	};
	let mut stream = handler
		.send_message(request, &IncomingRequestContext::empty())
		.await
		.unwrap();
	let first = stream.next().await.unwrap().unwrap();
	let value = serde_json::to_value(first).unwrap();
	assert_eq!(value["result"]["protocolVersion"], json!("2025-11-25"));
}

#[rstest]
#[case::params("get", "/v1/products/{productId}", "getV1ProductsProductId")]
#[case::root("get", "/", "get")]
#[case::mixed_param_segment("get", "/files/{name}.json", "getFilesName_json")]
#[case::separators_kept("post", "/pet-store/user_profiles", "postPet-storeUser_profiles")]
fn test_derive_tool_name(#[case] verb: &str, #[case] route: &str, #[case] expected: &str) {
	assert_eq!(super::derive_tool_name(verb, route), expected);
}
