use std::net::SocketAddr;
use std::sync::Arc;

use agent_core::strng;
use itertools::Itertools;
use rmcp::RoleClient;
use rmcp::model::{ClientJsonRpcMessage, InitializeRequestParams, RequestId};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpServerConfig;
use secrecy::SecretString;

use crate::http::auth::BackendAuthKind;
use crate::http::authorization::{PolicySet, RuleSet};
use crate::http::sessionpersistence::MCPSession;
use crate::mcp::handler::Relay;
use crate::mcp::router::{McpBackendGroup, McpTarget};
use crate::mcp::{FailureMode, McpAuthorization, guardrails};
use crate::proxy::httpproxy::PolicyClient;
use crate::test_helpers::extauthmock::{ExtAuthMock, deny_response};
use crate::test_helpers::proxymock::{
	BIND_KEY, TestBind, basic_named_route, basic_route, is_json_subset, setup_proxy_test,
	setup_proxy_test_with_config, simple_bind,
};
use crate::test_helpers::ratelimitmock::{RateLimitMock, over_limit_response};
use crate::types::agent::{
	BackendTrafficPolicy, FrontendPolicy, McpAuthenticationMode, McpServerOverrides, PolicyTarget,
	TargetedPolicy,
};
use crate::*;

#[tokio::test]
async fn token_exchange_rejections_preserve_http_status() {
	use wiremock::matchers::{method, path};
	use wiremock::{Mock, ResponseTemplate};
	for target_policy in [false, true] {
		for (message_kind, status, expected_status) in [
			("request", 400u16, 400u16),
			("notification", 401, 500),
			("legacy_initialize", 503, 502),
		] {
			let token = wiremock::MockServer::start().await;
			let upstream = wiremock::MockServer::start().await;
			Mock::given(method("POST"))
				.and(path("/token"))
				.respond_with(
					ResponseTemplate::new(status).set_body_json(serde_json::json!({
						"error": "invalid_grant"
					})),
				)
				.mount(&token)
				.await;
			let auth = serde_json::from_value(serde_json::json!({
				"host": token.address().to_string(), "path": "/token",
				"cache": {"maxEntries": 0}
			}))
			.unwrap();
			let policies = vec![BackendTrafficPolicy::backend_auth(
				BackendAuthKind::OAuthTokenExchange(Box::new(auth)),
			)];
			let (mcp_policies, target_policies) = if target_policy {
				(vec![], policies)
			} else {
				(policies, vec![])
			};
			let t = setup_proxy_test("{}")
				.unwrap()
				.with_mcp_backend_and_target_policies(
					*upstream.address(),
					false,
					false,
					mcp_policies,
					target_policies,
					false,
				)
				.with_bind(simple_bind())
				.with_route(basic_route(*upstream.address()));
			let io = t.serve_real_listener(BIND_KEY).await;
			let body = match message_kind {
				"request" => serde_json::json!({"jsonrpc": "2.0", "id": 1,
					"method": "tools/call", "params": {"name": "echo", "arguments": {}, "_meta": task_meta()}}),
				"notification" => {
					serde_json::json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"})
				},
				_ => mcp_initialize_body(),
			};
			let client = reqwest::Client::new();
			let url = format!("http://{io}/mcp");
			let mut request = mcp_json_post(&client, &url, &body).bearer_auth("subject-token");
			if message_kind != "legacy_initialize" {
				request = request.header("mcp-protocol-version", "2026-07-28");
				if message_kind == "request" {
					request = request
						.header("mcp-method", "tools/call")
						.header("mcp-name", "echo");
				} else {
					request = request.header("mcp-method", "notifications/roots/list_changed");
				}
			}
			let response = request.send().await.unwrap();
			let actual_status = response.status();
			let text = response.text().await.unwrap();
			let requests = token.received_requests().await.unwrap();
			assert!(
				!requests.is_empty(),
				"token endpoint not reached: {target_policy} {message_kind} {status}: {actual_status} {text}"
			);
			assert!(upstream.received_requests().await.unwrap().is_empty());
			assert_eq!(
				actual_status.as_u16(),
				expected_status,
				"target_policy={target_policy} message={message_kind} token_status={status}: {text}"
			);
		}
	}
}

#[tokio::test]
async fn stream_to_stream_single() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = mcp_streamable_client(io).await;
	standard_assertions(client).await;
}

#[tokio::test]
async fn sse_to_stream_single() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = mcp_sse_client(io).await;
	standard_sse_assertions(client).await;
}

#[tokio::test]
async fn stream_to_sse_single() {
	let mock = mock_sse_server().await;
	let (_bind, io) = setup_proxy(&mock, true, true).await;
	let client = mcp_streamable_client(io).await;
	standard_assertions(client).await;
}

#[tokio::test]
async fn sse_to_sse_single() {
	let mock = mock_sse_server().await;
	let (_bind, io) = setup_proxy(&mock, true, true).await;
	let client = mcp_sse_client(io).await;
	standard_sse_assertions(client).await;
}

#[tokio::test]
async fn stream_to_multiplex() {
	let mock_stream = mock_streamable_http_server(true).await;
	let mock_sse = mock_sse_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![
				("sse", mock_sse.addr, true),
				("mcp", mock_stream.addr, false),
			],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let tools = client.list_tools(None).await.unwrap();
	let t = tools
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.filter(|n| n.contains("decrement") || n.contains("echo"))
		.collect_vec();
	assert_eq!(
		t,
		vec![
			"mcp_decrement".to_string(),
			"mcp_echo".to_string(),
			"mcp_echo_http".to_string(),
			"sse_decrement".to_string(),
			"sse_echo".to_string(),
			"sse_echo_http".to_string()
		]
	);

	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("mcp_echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);

	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("sse_echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);

	// No target set...
	assert!(
		client
			.call_tool(
				rmcp::model::CallToolRequestParams::new("echo").with_arguments(
					serde_json::json!({"hi": "world"})
						.as_object()
						.cloned()
						.unwrap(),
				),
			)
			.await
			.is_err()
	);
}

#[tokio::test]
async fn multiplex_target_condition_skips_denied_upstream() {
	let allowed = mock_streamable_http_server(true).await;
	let denied = mock_streamable_http_server(true).await;
	let unfiltered = mock_streamable_http_server(true).await;
	let condition = Arc::new(cel::Expression::new_strict(r#"mcp.target.name == "allowed""#).unwrap());
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_target_conditions(
			"mcp",
			vec![
				("allowed", allowed.addr, false),
				("denied", denied.addr, false),
				("unfiltered", unfiltered.addr, false),
			],
			true,
			vec![Some(condition.clone()), Some(condition), None],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let tools = client.list_tools(None).await.unwrap();
	let tool_names = tools
		.tools
		.iter()
		.map(|tool| tool.name.to_string())
		.collect_vec();

	assert!(tool_names.iter().any(|name| name == "allowed_echo"));
	assert!(tool_names.iter().any(|name| name == "unfiltered_echo"));
	assert!(
		tool_names.iter().all(|name| !name.starts_with("denied_")),
		"denied target tools were exposed: {tool_names:?}"
	);
	assert!(allowed.init_count().await > 0);
	assert!(unfiltered.init_count().await > 0);
	assert_eq!(
		denied.init_count().await,
		0,
		"a conditionally disabled target must not be initialized"
	);
}

#[tokio::test]
async fn multiplex_target_conditions_can_select_no_targets() {
	let denied_a = mock_streamable_http_server(true).await;
	let denied_b = mock_streamable_http_server(true).await;
	let condition = Arc::new(cel::Expression::new_strict("false").unwrap());
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_target_conditions(
			"mcp",
			vec![
				("denied-a", denied_a.addr, false),
				("denied-b", denied_b.addr, false),
			],
			true,
			vec![Some(condition.clone()), Some(condition)],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	assert!(client.list_tools(None).await.unwrap().tools.is_empty());
	assert_eq!(denied_a.init_count().await, 0);
	assert_eq!(denied_b.init_count().await, 0);
}

#[tokio::test]
async fn stream_to_multiplex_resources() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	// 1. list_resources should return resources from both backends with prefixed URIs
	let resources = client.list_resources(None).await.unwrap();
	let uris: Vec<String> = resources
		.resources
		.iter()
		.map(|r| r.uri.clone())
		.sorted()
		.collect();
	// Each mock provides "str:////Users/to/some/path/" and "memo://insights"
	// With multiplexing these become "a+str:////Users/to/some/path/", "a+memo://insights", etc.
	assert!(
		uris.iter().any(|u| u == "a+memo://insights"),
		"Expected 'a+memo://insights' in resources, got: {:?}",
		uris
	);
	assert!(
		uris.iter().any(|u| u == "b+memo://insights"),
		"Expected 'b+memo://insights' in resources, got: {:?}",
		uris
	);

	// 2. read_resource with prefixed URI should route to the correct backend
	let result = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"a+memo://insights",
		))
		.await
		.unwrap();
	assert!(
		!result.contents.is_empty(),
		"Expected non-empty resource contents"
	);
	let text = match &result.contents[0] {
		rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
		other => panic!("Expected text resource content, got: {:?}", other),
	};
	assert!(
		text.contains("Business Intelligence Memo"),
		"Expected memo content, got: {}",
		text
	);

	// Also read from backend "b"
	let result_b = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"b+memo://insights",
		))
		.await
		.unwrap();
	assert!(
		!result_b.contents.is_empty(),
		"Expected non-empty resource contents from backend b"
	);

	// 3. list_resource_templates should not error (mock returns empty)
	let templates = client.list_resource_templates(None).await.unwrap();
	// Templates may be empty since mock server returns empty vec, but should not error
	assert!(
		templates.resource_templates.is_empty(),
		"Expected empty resource templates from mock, got: {:?}",
		templates.resource_templates
	);

	// 4. read_resource with unprefixed URI should fail
	assert!(
		client
			.read_resource(rmcp::model::ReadResourceRequestParams::new(
				"memo://insights",
			))
			.await
			.is_err(),
		"Expected error when reading resource without service prefix"
	);
}

const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

fn multiplex_apps_proxy(
	apps: &MockServer,
	other: &MockServer,
	policies: Vec<BackendTrafficPolicy>,
) -> TestBind {
	setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_policies(
			"mcp",
			vec![("a", apps.addr, false), ("b", other.addr, false)],
			true,
			policies,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")))
}

#[tokio::test]
async fn apps_ui_meta_and_resources_multiplexed() {
	let apps = mock_apps_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let t = multiplex_apps_proxy(&apps, &other, vec![]);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client_with_ui(io).await;

	// tools/list: the UI entrypoint is rewritten into the mux namespace
	let tools = client.list_tools(None).await.unwrap();
	let show = tools
		.tools
		.iter()
		.find(|t| t.name == "a_show_dashboard")
		.expect("show_dashboard tool should be listed");
	let ui = show
		.meta
		.as_ref()
		.and_then(|m| m.0.get("ui"))
		.expect("tool should keep _meta.ui");
	assert_eq!(
		ui.get("resourceUri").and_then(|v| v.as_str()),
		Some("ui://a+apps-mock/dashboard.html")
	);
	// The deprecated flat key is rewritten in tandem
	assert_eq!(
		show
			.meta
			.as_ref()
			.and_then(|m| m.0.get("ui/resourceUri"))
			.and_then(|v| v.as_str()),
		Some("ui://a+apps-mock/dashboard.html")
	);

	// resources/list: uri rewritten into the mux namespace
	let resources = client.list_resources(None).await.unwrap();
	assert!(
		resources
			.resources
			.iter()
			.any(|r| r.uri == "ui://a+apps-mock/dashboard.html"),
		"dashboard resource should be listed with rewritten uri"
	);

	// resources/read: the rewritten uri resolves through the mux
	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"ui://a+apps-mock/dashboard.html",
		))
		.await
		.unwrap();
	let rmcp::model::ResourceContents::TextResourceContents { text, uri, .. } = &read.contents[0]
	else {
		panic!("expected text contents, got {:?}", read.contents);
	};
	assert_eq!(text, appsmockserver::DASHBOARD_HTML);
	assert_eq!(
		uri, "ui://a+apps-mock/dashboard.html",
		"returned contents uri must stay in the rewritten namespace"
	);

	// Hostile client URIs are rejected
	for bad in [
		"ui://apps-mock/dashboard.html",
		"ui://nope+apps-mock/dashboard.html",
		"a+ui://apps-mock/dashboard.html",
	] {
		assert!(
			client
				.read_resource(rmcp::model::ReadResourceRequestParams::new(bad))
				.await
				.is_err(),
			"expected read of {bad:?} to fail"
		);
	}
}

#[tokio::test]
async fn apps_initialize_advertises_upstream_ui_extension() {
	let apps = mock_apps_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let t = multiplex_apps_proxy(&apps, &other, vec![]);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client_with_ui(io).await;

	let peer_info = client.peer_info().unwrap();
	let extensions = peer_info
		.capabilities
		.extensions
		.as_ref()
		.expect("merged initialize should advertise upstream extensions");
	assert_eq!(
		serde_json::to_value(extensions.get(UI_EXTENSION_ID).unwrap()).unwrap(),
		serde_json::json!({"mimeTypes": ["text/html;profile=mcp-app"]})
	);
}

#[tokio::test]
async fn apps_single_target_passthrough_keeps_upstream_uris() {
	let apps = mock_apps_streamable_http_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(apps.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(apps.addr));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client_with_ui(io).await;

	let tools = client.list_tools(None).await.unwrap();
	let show = tools
		.tools
		.iter()
		.find(|t| t.name == "show_dashboard")
		.expect("show_dashboard tool should be listed");
	assert_eq!(
		show
			.meta
			.as_ref()
			.and_then(|m| m.0.get("ui"))
			.and_then(|ui| ui.get("resourceUri"))
			.and_then(|v| v.as_str()),
		Some(appsmockserver::DASHBOARD_URI)
	);

	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			appsmockserver::DASHBOARD_URI,
		))
		.await
		.unwrap();
	let rmcp::model::ResourceContents::TextResourceContents { uri, .. } = &read.contents[0] else {
		panic!("expected text contents");
	};
	assert_eq!(uri, appsmockserver::DASHBOARD_URI);
}

#[tokio::test]
async fn apps_rbac_denied_ui_resource_strips_tool_meta() {
	let apps = mock_apps_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let deny_dashboard = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.resource.name == "ui://apps-mock/dashboard.html""#)
				.unwrap(),
		)],
		vec![],
	)));
	let t = multiplex_apps_proxy(
		&apps,
		&other,
		vec![BackendTrafficPolicy::McpAuthorization(deny_dashboard)],
	);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client_with_ui(io).await;

	// The tool is still listed, but its UI entrypoint is stripped
	let tools = client.list_tools(None).await.unwrap();
	let show = tools
		.tools
		.iter()
		.find(|t| t.name == "a_show_dashboard")
		.expect("tool should still be listed when its UI resource is denied");
	let ui = show
		.meta
		.as_ref()
		.and_then(|m| m.0.get("ui"))
		.expect("denial strips the resourceUri, not the whole _meta.ui");
	assert!(
		ui.get("resourceUri").is_none(),
		"denied UI resource must strip _meta.ui.resourceUri"
	);
	assert_eq!(
		ui.get("visibility"),
		Some(&serde_json::json!(["model", "app"])),
		"visibility must survive the strip; dropping it would widen the tool's exposure"
	);
	assert!(
		show
			.meta
			.as_ref()
			.and_then(|m| m.0.get("ui/resourceUri"))
			.is_none(),
		"denied UI resource must strip the deprecated flat key too"
	);

	// The resource itself is hidden and unreadable
	let resources = client.list_resources(None).await.unwrap();
	assert!(
		!resources
			.resources
			.iter()
			.any(|r| r.uri == "ui://a+apps-mock/dashboard.html"),
		"denied resource should not be listed"
	);
	assert!(
		client
			.read_resource(rmcp::model::ReadResourceRequestParams::new(
				"ui://a+apps-mock/dashboard.html",
			))
			.await
			.is_err()
	);
}

fn never_prefix_proxy(servers: Vec<(&str, SocketAddr, bool)>, stateful: bool) -> TestBind {
	setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_prefix_mode(
			"mcp",
			servers,
			stateful,
			vec![],
			crate::types::agent::McpPrefixMode::Never,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")))
}

#[tokio::test]
async fn multiplex_never_prefix_routes_unprefixed_names() {
	let apps = mock_apps_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let t = never_prefix_proxy(
		vec![("a", apps.addr, false), ("b", other.addr, false)],
		true,
	);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client_with_ui(io).await;

	// Names are exposed unprefixed...
	let tools = client.list_tools(None).await.unwrap();
	let names = tools.tools.iter().map(|t| t.name.to_string()).collect_vec();
	assert!(names.contains(&"show_dashboard".to_string()), "{names:?}");
	assert!(names.contains(&"echo".to_string()), "{names:?}");
	assert!(
		!names
			.iter()
			.any(|n| n.starts_with("a_") || n.starts_with("b_")),
		"{names:?}"
	);

	// ...but ui:// URIs stay target-encoded even in never mode.
	let show = tools
		.tools
		.iter()
		.find(|t| t.name == "show_dashboard")
		.unwrap();
	let ui_uri = show
		.meta
		.as_ref()
		.and_then(|m| m.0.get("ui"))
		.and_then(|ui| ui.get("resourceUri"))
		.and_then(|v| v.as_str())
		.expect("show_dashboard should carry a ui resourceUri")
		.to_string();
	assert!(ui_uri.starts_with("ui://"), "{ui_uri}");
	assert_ne!(
		ui_uri,
		appsmockserver::DASHBOARD_URI,
		"URI should be target-encoded"
	);

	// Unprefixed calls route to the one target serving the name.
	let ctr = client
		.call_tool(rmcp::model::CallToolRequestParams::new("show_dashboard"))
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, "dashboard data");
	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);

	// Prompts resolve the same way.
	let prompt = client
		.get_prompt(
			rmcp::model::GetPromptRequestParams::new("example_prompt").with_arguments(
				serde_json::json!({"message": "hello"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert!(!prompt.messages.is_empty());

	// The rewritten app resource resolves through the mux.
	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(ui_uri))
		.await
		.unwrap();
	let rmcp::model::ResourceContents::TextResourceContents { text, .. } = &read.contents[0] else {
		panic!("expected text contents, got {:?}", read.contents);
	};
	assert_eq!(text, appsmockserver::DASHBOARD_HTML);
}

#[tokio::test]
async fn multiplex_never_prefix_drops_ambiguous_names() {
	let a = mock_streamable_http_server(true).await;
	let b = mock_streamable_http_server(true).await;
	let t = never_prefix_proxy(vec![("a", a.addr, false), ("b", b.addr, false)], true);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let tools = client.list_tools(None).await.unwrap();
	assert!(tools.tools.iter().all(|tool| tool.name != "echo"));
	let prompts = client.list_prompts(None).await.unwrap();
	assert!(
		prompts
			.prompts
			.iter()
			.all(|prompt| prompt.name != "example_prompt")
	);
	assert!(
		client
			.call_tool(rmcp::model::CallToolRequestParams::new("echo"))
			.await
			.is_err()
	);
}

#[tokio::test]
async fn multiplex_list_skips_targets_without_method() {
	let full = mock_streamable_http_server(true).await;
	let tools_only = serve_mock_handler(mockserver::ToolsOnlyServer {
		list_error: rmcp::ErrorData::new(
			rmcp::model::ErrorCode::METHOD_NOT_FOUND,
			"Method not found",
			None,
		),
	})
	.await;
	let t = never_prefix_proxy(
		vec![
			("full", full.addr, false),
			("tools", tools_only.addr, false),
		],
		true,
	);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;

	let resources = client.list_resources(None).await.unwrap();
	assert!(
		resources
			.resources
			.iter()
			.any(|r| r.uri.ends_with("memo://insights")),
		"{resources:?}"
	);
	let prompts = client.list_prompts(None).await.unwrap();
	assert!(
		prompts.prompts.iter().any(|p| p.name == "example_prompt"),
		"{prompts:?}"
	);
	client.list_resource_templates(None).await.unwrap();
	let tools = client.list_tools(None).await.unwrap();
	let names = tools.tools.iter().map(|t| t.name.to_string()).collect_vec();
	assert!(names.contains(&"tools_only".to_string()), "{names:?}");
	assert!(names.contains(&"echo".to_string()), "{names:?}");
}

#[tokio::test]
async fn multiplex_list_fails_closed_on_other_target_errors() {
	let full = mock_streamable_http_server(true).await;
	let broken = serve_mock_handler(mockserver::ToolsOnlyServer {
		list_error: rmcp::ErrorData::internal_error("boom", None),
	})
	.await;
	let t = never_prefix_proxy(
		vec![("full", full.addr, false), ("broken", broken.addr, false)],
		true,
	);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;

	assert!(client.list_resources(None).await.is_err());
	assert!(client.list_prompts(None).await.is_err());
}

#[tokio::test]
async fn list_tools_follows_gateway_cursor() {
	let paging = mock_paging_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	for stateful in [false, true] {
		for multiplex in [false, true] {
			let mut targets = vec![("paging", paging.addr, false)];
			if multiplex {
				targets.push(("other", other.addr, false));
			}
			let t = setup_proxy_test("{}")
				.unwrap()
				.with_multiplex_mcp_backend("mcp", targets, stateful)
				.with_bind(simple_bind())
				.with_route(basic_named_route(strng::new("/mcp")));
			let io = t.serve_real_listener(BIND_KEY).await;
			let client = mcp_streamable_client(io).await;
			let prefix = if multiplex { "paging_" } else { "" };

			let first = client.list_tools(None).await.unwrap();
			assert!(
				first
					.tools
					.iter()
					.any(|t| t.name == format!("{prefix}first_page_tool"))
			);
			if multiplex {
				assert!(first.tools.iter().any(|t| t.name.starts_with("other_")));
			} else {
				assert_eq!(first.tools.len(), 1);
			}
			let cursor = first.next_cursor.expect("gateway must preserve pagination");
			if multiplex {
				assert_ne!(cursor, "page2");
			} else {
				assert_eq!(cursor, "page2");
			}
			let second = client
				.list_tools(Some(
					rmcp::model::PaginatedRequestParams::default().with_cursor(Some(cursor)),
				))
				.await
				.unwrap();
			// Only the unfinished target should be queried on the next page.
			assert_eq!(
				second.tools.iter().map(|t| t.name.as_ref()).collect_vec(),
				vec![format!("{prefix}paged_echo")]
			);
			assert!(second.next_cursor.is_none());
			client.cancel().await.unwrap();
		}
	}
}

#[tokio::test]
async fn list_cache_follows_server_hints_and_fallback() {
	use std::sync::atomic::Ordering;
	let (public, public_lists) =
		mock_caching_streamable_http_server(Some((60_000, rmcp::model::CacheScope::Public))).await;
	let (fallback, fallback_lists) =
		mock_caching_streamable_http_server(Some((0, rmcp::model::CacheScope::Private))).await;
	let (plain, plain_lists) = mock_caching_streamable_http_server(None).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_list_caches(
			"mcp",
			vec![
				("public", public.addr, false),
				("fallback", fallback.addr, false),
				("plain", plain.addr, false),
			],
			vec![
				None,
				Some(crate::types::agent::McpListCache {
					ttl: std::time::Duration::from_secs(60),
					key: Arc::new(crate::cel::Expression::new_strict("'all'").unwrap()),
				}),
			],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;

	for _ in 0..2 {
		let first = client.list_tools(None).await.unwrap();
		let cursor = first.next_cursor.expect("gateway must preserve pagination");
		let second = client
			.list_tools(Some(
				rmcp::model::PaginatedRequestParams::default().with_cursor(Some(cursor)),
			))
			.await
			.unwrap();
		assert!(second.next_cursor.is_none());
		assert_eq!(first.tools.len() + second.tools.len(), 6);
	}
	// One fetch per page for the cached targets; the uncached target is listed on every walk.
	assert_eq!(public_lists.load(Ordering::SeqCst), 2);
	assert_eq!(fallback_lists.load(Ordering::SeqCst), 2);
	assert_eq!(plain_lists.load(Ordering::SeqCst), 4);
	client.cancel().await.unwrap();
}

#[tokio::test]
async fn multiplex_never_prefix_resolves_names_on_later_pages() {
	let paging = mock_paging_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let t = never_prefix_proxy(
		vec![("a", paging.addr, false), ("b", other.addr, false)],
		true,
	);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	// paged_echo only appears on page 2 of target a's tools/list; resolution
	// must follow the cursor to find its owner.
	let ctr = client
		.call_tool(rmcp::model::CallToolRequestParams::new("paged_echo"))
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, "paged ok");
}

#[tokio::test]
async fn stateless_multiplex_never_prefix_tool_call_resolves_target() {
	let apps = mock_apps_streamable_http_server().await;
	let other = mock_streamable_http_server(true).await;
	let t = never_prefix_proxy(
		vec![("a", apps.addr, false), ("b", other.addr, false)],
		false,
	);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);
}

#[tokio::test]
async fn multiplex_advertises_upstream_change_capabilities() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let caps = &client.peer_info().unwrap().capabilities;
	// The mock upstreams offer resource subscribe but no list_changed notifications.
	assert_eq!(caps.tools.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.prompts.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.resources.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.resources.as_ref().unwrap().subscribe, Some(true));
}

#[tokio::test]
async fn stateless_multiplex_does_not_advertise_change_notifications() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let caps = &client.peer_info().unwrap().capabilities;
	assert_eq!(caps.tools.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.prompts.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.resources.as_ref().unwrap().list_changed, None);
	assert_eq!(caps.resources.as_ref().unwrap().subscribe, None);
}

#[tokio::test]
async fn stateless_multiplex_tool_call_initializes_only_target() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let a_init_before = mock_a.init_count().await;
	let b_init_before = mock_b.init_count().await;

	// A direct tool call to one target should initialize only that target.
	let _ = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("a_echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	let a_init_after = mock_a.init_count().await;
	let b_init_after = mock_b.init_count().await;
	assert_eq!(a_init_after, a_init_before + 1);
	assert_eq!(b_init_after, b_init_before);
}

#[test]
fn stateless_multiplex_get_prompt_initializes_only_target() {
	// This test stacks the rmcp client, proxy, stateless initialize wrapper,
	// upstream streamable HTTP client, and rmcp mock server initialize path in
	// one integration flow. On small CI test stacks (reproduced with
	// RUST_MIN_STACK=1048576) that combined async polling stack overflows before
	// the initialize response completes. Use an explicit worker stack here so the
	// test continues to exercise the real path instead of depending on libtest's
	// default thread stack.
	let runtime = tokio::runtime::Builder::new_multi_thread()
		.enable_all()
		.thread_stack_size(4 * 1024 * 1024)
		.build()
		.unwrap();
	runtime.block_on(async {
		let mock_a = mock_streamable_http_server(true).await;
		let mock_b = mock_streamable_http_server(true).await;
		let t = setup_proxy_test("{}")
			.unwrap()
			.with_multiplex_mcp_backend(
				"mcp",
				vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
				false,
			)
			.with_bind(simple_bind())
			.with_route(basic_named_route(strng::new("/mcp")));
		let io = t.serve_real_listener(strng::new("bind")).await;
		let client = mcp_streamable_client(io).await;
		let a_init_before = mock_a.init_count().await;
		let b_init_before = mock_b.init_count().await;

		let _ = client
			.get_prompt(
				rmcp::model::GetPromptRequestParams::new("a_example_prompt").with_arguments(
					serde_json::json!({"message": "hello"})
						.as_object()
						.cloned()
						.unwrap(),
				),
			)
			.await
			.unwrap();

		let a_init_after = mock_a.init_count().await;
		let b_init_after = mock_b.init_count().await;
		assert_eq!(a_init_after, a_init_before + 1);
		assert_eq!(b_init_after, b_init_before);
	});
	runtime.shutdown_timeout(std::time::Duration::from_secs(1));
}

#[tokio::test]
async fn stateless_multiplex_delete_session_skips_uninitialized_targets() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("a", mock_a.addr),
				fake_streamable_target("b", mock_b.addr),
			],
			stateful: false,
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();
	let session_manager =
		super::session::SessionManager::new(http::sessionpersistence::Encoder::base64());
	let mut session = session_manager.create_stateless_session(relay);
	let parts = ::http::Request::<()>::builder()
		.method(http::Method::POST)
		.uri("http://localhost/mcp")
		.body(())
		.unwrap()
		.into_parts()
		.0;

	session
		.stateless_send_and_initialize(
			super::upstream::IncomingRequestContext::new(&parts),
			ClientJsonRpcMessage::request(
				rmcp::model::CallToolRequest::new(
					rmcp::model::CallToolRequestParams::new("a_echo").with_arguments(
						serde_json::json!({"hi": "world"})
							.as_object()
							.cloned()
							.unwrap(),
					),
				)
				.into(),
				RequestId::Number(1),
			),
			true,
		)
		.await
		.unwrap();

	let sessions = match http::sessionpersistence::SessionState::decode(
		session.id.as_ref(),
		&http::sessionpersistence::Encoder::base64(),
	)
	.unwrap()
	{
		http::sessionpersistence::SessionState::MCP(state) => state.sessions,
		_ => panic!("expected MCP session state"),
	};
	assert_eq!(sessions.len(), 2);
	assert_eq!(sessions[0].target_name.as_deref(), Some("a"));
	assert!(sessions[0].session.is_some());
	assert_eq!(sessions[1].target_name.as_deref(), Some("b"));
	assert!(sessions[1].session.is_none());

	let response = session.delete_session(parts).await.unwrap();
	assert_eq!(response.status(), http::StatusCode::ACCEPTED);
	assert_eq!(mock_b.init_count().await, 0);
}

#[tokio::test]
async fn stateful_streamable_http_rejects_no_session_non_initialize_messages() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	for body in [
		serde_json::json!({
			"jsonrpc": "2.0",
			"method": "notifications/initialized",
			"params": {}
		}),
		serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "tools/list",
			"params": {}
		}),
		serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"result": {}
		}),
		serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"error": {
				"code": -32603,
				"message": "client response error"
			}
		}),
	] {
		let response = mcp_json_post(&client, &url, &body).send().await.unwrap();
		assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
		assert!(
			response.headers().get("mcp-session-id").is_none(),
			"rejected no-session message must not create a session"
		);
	}
}

// MCP requires clients to start a new session after a 404
// https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#session-management
#[tokio::test]
async fn stale_session_key_returns_not_found() {
	const OLD_KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
	const CURRENT_KEY: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

	let mock = mock_streamable_http_server(true).await;
	let mut config = crate::config::parse_config("{}".to_string(), None).unwrap();
	config.session_encoder = http::sessionpersistence::Encoder::aes(CURRENT_KEY).unwrap();
	let bind = setup_proxy_test_with_config(config)
		.with_mcp_backend_policies(mock.addr, true, false, vec![])
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = bind.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let old_encoder = http::sessionpersistence::Encoder::aes(OLD_KEY).unwrap();
	let session_id = http::sessionpersistence::SessionState::MCP(
		http::sessionpersistence::MCPSessionState::new(vec![], None, None),
	)
	.encode(&old_encoder)
	.unwrap();

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/list",
		"params": {}
	});
	let response = mcp_json_post(&client, &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", session_id)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_reports_success_when_upstream_delete_fails() {
	let unreachable = {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		listener.local_addr().unwrap()
	};
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(unreachable, true, false, vec![])
		.with_bind(simple_bind())
		.with_route(basic_route(unreachable));
	let io = t.serve_real_listener(BIND_KEY).await;
	let session_id =
		http::sessionpersistence::SessionState::MCP(http::sessionpersistence::MCPSessionState::new(
			vec![http::sessionpersistence::MCPSession {
				target_name: Some("mcp".to_string()),
				session: Some("upstream-session".to_string()),
				backend: None,
			}],
			None,
			None,
		))
		.encode(&http::sessionpersistence::Encoder::base64())
		.unwrap();

	let delete = reqwest::Client::new()
		.delete(format!("http://{io}/mcp"))
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(delete.status(), reqwest::StatusCode::ACCEPTED);
}

#[tokio::test]
async fn upstream_delete_status_handling() {
	use wiremock::matchers::{header, method, path};
	use wiremock::{Mock, ResponseTemplate};

	for (status, expect_ok) in [(200, true), (404, true), (405, true), (500, false)] {
		let upstream = wiremock::MockServer::start().await;
		Mock::given(method("DELETE"))
			.and(path("/mcp"))
			.and(header("mcp-session-id", "upstream-session"))
			.respond_with(ResponseTemplate::new(status))
			.expect(1)
			.mount(&upstream)
			.await;
		let relay = Relay::new_for_request(
			McpBackendGroup {
				targets: vec![fake_streamable_target("a", *upstream.address())],
				stateful: true,
				failure_mode: FailureMode::FailClosed,
				..Default::default()
			},
			empty_mcp_policies(),
			PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
			&crate::mcp::upstream::IncomingRequestContext::empty(),
		)
		.unwrap();
		relay
			.upstreams
			.get("a")
			.unwrap()
			.set_session_id(Some("upstream-session"), None);

		let result = relay
			.send_fanout_deletion(crate::mcp::upstream::IncomingRequestContext::empty())
			.await;
		assert_eq!(result.is_ok(), expect_ok, "DELETE answered with {status}");
	}
}

#[tokio::test]
async fn replica_without_session_resumes_get_and_delete() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind_a, io_a) = setup_proxy(&mock, true, false).await;
	let (_bind_b, io_b) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {
				"name": "test client",
				"version": "0.0.1"
			}
		}
	});
	let init = mcp_json_post(&client, &format!("http://{io_a}/mcp"), &init_body)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session_id = init
		.headers()
		.get("mcp-session-id")
		.expect("initialize response should include a session id")
		.to_str()
		.unwrap()
		.to_string();
	let http::sessionpersistence::SessionState::MCP(state) =
		http::sessionpersistence::SessionState::decode(
			&session_id,
			&http::sessionpersistence::Encoder::base64(),
		)
		.unwrap()
	else {
		panic!("expected MCP session state");
	};
	let upstream_session_id = state.sessions[0]
		.session
		.clone()
		.expect("stateful upstream should assign a session id");

	let get = client
		.get(format!("http://{io_b}/mcp"))
		.header("accept", "text/event-stream")
		.header("mcp-session-id", &session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(get.status(), reqwest::StatusCode::OK);
	drop(get);

	let delete = client
		.delete(format!("http://{io_b}/mcp"))
		.header("mcp-session-id", &session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(delete.status(), reqwest::StatusCode::ACCEPTED);

	let list_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/list",
		"params": {}
	});
	let upstream_list = mcp_json_post(&client, &format!("http://{}/mcp", mock.addr), &list_body)
		.header("mcp-session-id", upstream_session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(upstream_list.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn modern_stateful_streamable_http_does_not_use_sessions() {
	let mock = mock_streamable_http_server(false).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let meta = modern_meta();

	let discover_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "server/discover",
		"params": {
			"_meta": meta
		}
	});
	let discover = mcp_json_post(&client, &url, &discover_body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "server/discover")
		.send()
		.await
		.unwrap();
	assert_eq!(discover.status(), reqwest::StatusCode::OK);
	assert!(
		discover.headers().get("mcp-session-id").is_none(),
		"modern discover must not create a legacy session"
	);

	let list_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/list",
		"params": {
			"_meta": meta
		}
	});
	let list = mcp_json_post(&client, &url, &list_body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
		.send()
		.await
		.unwrap();
	assert_eq!(list.status(), reqwest::StatusCode::OK);
	assert!(
		list.headers().get("mcp-session-id").is_none(),
		"modern follow-up requests must not create a legacy session"
	);

	let with_session = mcp_json_post(&client, &url, &list_body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
		.header("mcp-session-id", "legacy-session")
		.send()
		.await
		.unwrap();
	assert_eq!(with_session.status(), reqwest::StatusCode::BAD_REQUEST);
}

// TODO this test doesn't regress without downgrade_to_legacy_handshake because rmcp does not
// replicate the strictness that the Python SDK has.
#[tokio::test]
async fn stateless_vnext_tools_list_reaches_upstream() {
	let mock = mock_streamable_http_server(false).await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/list",
		"params": {
			"_meta": {
				"io.modelcontextprotocol/protocolVersion": "2026-07-28",
				"io.modelcontextprotocol/clientInfo": {"name": "probe-client", "version": "0"},
				"io.modelcontextprotocol/clientCapabilities": {}
			}
		}
	});
	let resp = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let text = resp.text().await.unwrap();
	assert!(
		text.contains("echo"),
		"expected the upstream tools, got {text}"
	);
}

fn modern_tools_list(client: &reqwest::Client, io: SocketAddr) -> reqwest::RequestBuilder {
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/list",
		"params": {
			"_meta": {
				"io.modelcontextprotocol/protocolVersion": "2026-07-28",
				"io.modelcontextprotocol/clientInfo": {"name": "probe-client", "version": "0"},
				"io.modelcontextprotocol/clientCapabilities": {}
			}
		}
	});
	mcp_json_post(client, &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
}

#[tokio::test]
async fn retry_policy_retries_mcp_transport_failure() {
	let mock = mock_streamable_http_server(false).await;
	// Closes the first upstream connection, relays the rest to the mock.
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	let mock_addr = mock.addr;
	tokio::spawn(async move {
		drop(listener.accept().await.unwrap());
		loop {
			let (mut inbound, _) = listener.accept().await.unwrap();
			tokio::spawn(async move {
				let mut upstream = tokio::net::TcpStream::connect(mock_addr).await.unwrap();
				let _ = tokio::io::copy_bidirectional(&mut inbound, &mut upstream).await;
			});
		}
	});

	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(addr, false, false)
		.with_bind(simple_bind())
		.with_route(basic_route(addr));
	t.attach_route_policy(serde_json::json!({"retry": {"attempts": 1}}))
		.await;
	let io = t.serve_real_listener(BIND_KEY).await;

	let resp = modern_tools_list(&reqwest::Client::new(), io)
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let text = resp.text().await.unwrap();
	assert!(
		text.contains("echo"),
		"expected the upstream tools, got {text}"
	);
}

#[tokio::test]
async fn mcp_transport_failure_without_retry_is_jsonrpc_error() {
	let addr = "127.0.0.1:1".parse().unwrap();
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(addr, false, false)
		.with_bind(simple_bind())
		.with_route(basic_route(addr));
	let io = t.serve_real_listener(BIND_KEY).await;

	let resp = modern_tools_list(&reqwest::Client::new(), io)
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
	let json: serde_json::Value = resp.json().await.unwrap();
	assert!(
		is_json_subset(
			&serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603}}),
			&json
		),
		"unexpected body: {json}"
	);
}

#[tokio::test]
async fn modern_client_multiplex_mixed_servers_falls_back_to_legacy_initialize() {
	let down_addr = "127.0.0.1:1".parse().unwrap();
	let old = mock_streamable_http_server_rejecting_discover().await;
	let new = mock_modern_streamable_http_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_failure_mode(
			"mcp",
			vec![
				("down", down_addr, false),
				("old", old.addr, false),
				("new", new.addr, false),
			],
			true,
			FailureMode::FailOpen,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let discover = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "server/discover",
		"params": {
			"_meta": {
				"io.modelcontextprotocol/protocolVersion": "2026-07-28",
				"io.modelcontextprotocol/clientInfo": {"name": "fallback-client", "version": "0.0.1"},
				"io.modelcontextprotocol/clientCapabilities": {}
			}
		}
	});
	let discover = mcp_json_post(&client, &url, &discover)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "server/discover")
		.send()
		.await
		.unwrap();
	assert_eq!(discover.status(), reqwest::StatusCode::OK);
	assert!(
		discover.headers().get("mcp-session-id").is_none(),
		"modern discover must not create a legacy session"
	);
	let discover_body = read_response_message(discover).await;
	assert_eq!(discover_body["error"]["code"], -32601, "{discover_body}");

	let init = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {
				"name": "fallback-client",
				"version": "0.0.1"
			}
		}
	});
	let init = mcp_json_post(&client, &url, &init)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session_id = init
		.headers()
		.get("mcp-session-id")
		.expect("legacy fallback initialize should create a session")
		.to_str()
		.unwrap()
		.to_string();

	let list = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 3,
		"method": "tools/list",
		"params": {}
	});
	let list = mcp_json_post(&client, &url, &list)
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(list.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn old_client_multiplex_mixed_servers_uses_legacy_session_flow() {
	let old = mock_streamable_http_server(false).await;
	let new = mock_modern_streamable_http_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("old", old.addr, false), ("new", new.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;
	let tools = client.list_tools(Default::default()).await.unwrap();
	let names = tools.tools.iter().map(|t| t.name.as_ref()).collect_vec();
	assert!(names.contains(&"old_echo"));
	assert!(names.contains(&"new_echo"));
}

fn mrtr_meta() -> serde_json::Value {
	serde_json::json!({
		"io.modelcontextprotocol/protocolVersion": "2026-07-28",
		"io.modelcontextprotocol/clientInfo": {"name": "mrtr-client", "version": "0"},
		"io.modelcontextprotocol/clientCapabilities": {"elicitation": {}}
	})
}

async fn mrtr_tool_call_body(io: SocketAddr, id: i64, params: serde_json::Value) -> String {
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let name = params["name"].as_str().unwrap().to_string();
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": id,
		"method": "tools/call",
		"params": params
	});
	let resp = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/call")
		.header("mcp-name", name)
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	resp.text().await.unwrap()
}

async fn mrtr_tool_call(io: SocketAddr, id: i64, params: serde_json::Value) -> serde_json::Value {
	let text = mrtr_tool_call_body(io, id, params).await;
	terminal_result(&text, id)
}

fn terminal_message(text: &str, id: i64) -> serde_json::Value {
	let messages: Vec<serde_json::Value> = if text.trim_start().starts_with('{') {
		vec![serde_json::from_str(text).unwrap()]
	} else {
		text
			.lines()
			.filter_map(|l| l.strip_prefix("data: "))
			.map(|d| {
				serde_json::from_str(d)
					.unwrap_or_else(|e| panic!("invalid JSON in SSE data frame {d:?}: {e}"))
			})
			.collect()
	};
	messages
		.into_iter()
		.find(|m| m["id"] == serde_json::json!(id))
		.unwrap_or_else(|| panic!("no message for id {id} in: {text}"))
}

fn terminal_result(text: &str, id: i64) -> serde_json::Value {
	let message = terminal_message(text, id);
	message
		.get("result")
		.cloned()
		.unwrap_or_else(|| panic!("no result for id {id} in: {message}"))
}

#[tokio::test]
async fn mrtr_elicitation_round_trip() {
	let (mock, _) = mock_mrtr_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;

	let result = mrtr_tool_call(
		io,
		1,
		serde_json::json!({"_meta": mrtr_meta(), "name": "guarded_echo", "arguments": {}}),
	)
	.await;
	assert_eq!(result["resultType"], "input_required");
	assert_eq!(result["requestState"], "mrtr-state-1");
	assert_eq!(
		result["inputRequests"]["pin"]["method"],
		"elicitation/create"
	);

	let result = mrtr_tool_call(
		io,
		2,
		serde_json::json!({
			"_meta": mrtr_meta(),
			"name": "guarded_echo",
			"arguments": {},
			"inputResponses": {"pin": {"action": "accept", "content": {"pin": "9999"}}},
			"requestState": result["requestState"]
		}),
	)
	.await;
	assert_eq!(result["resultType"], "complete");
	assert_eq!(result["content"][0]["text"], "state:mrtr-state-1 pin:9999");
}

#[tokio::test]
async fn mrtr_direct_server_request_fails_modern_call_cleanly() {
	let (mock, _capture) = mock_mrtr_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;
	let text = mrtr_tool_call_body(
		io,
		1,
		serde_json::json!({"_meta": mrtr_meta(), "name": "direct_elicit", "arguments": {}}),
	)
	.await;
	let message = terminal_message(&text, 1);
	let error_message = message["error"]["message"]
		.as_str()
		.unwrap_or_else(|| panic!("expected a JSON-RPC error, got {message}"));
	assert!(
		error_message.contains("input_required"),
		"error should steer servers to MRTR, got {error_message}"
	);
	// The late upstream result would be a second terminal message for this request.
	assert!(
		!text.contains("too-late"),
		"late upstream result must not reach the client, got {text}"
	);
}

async fn assert_capability_forwarding(protocol_version: &str, modern: bool) {
	let (mock, capture) = mock_mrtr_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	// Modern requests need the full `_meta` block (SEP-2575); legacy doesn't.
	let mut meta = serde_json::json!({
		"io.modelcontextprotocol/clientCapabilities": {
			"elicitation": {},
			"tasks": {},
			"extensions": {
				"io.modelcontextprotocol/tasks": {},
				"io.modelcontextprotocol/ui": {}
			}
		}
	});
	if modern {
		meta["io.modelcontextprotocol/protocolVersion"] = protocol_version.into();
		meta["io.modelcontextprotocol/clientInfo"] =
			serde_json::json!({"name": "test-client", "version": "0.0.1"});
	}

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/call",
		"params": {
			"_meta": meta,
			"name": "guarded_echo",
			"arguments": {}
		}
	});
	let resp = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", protocol_version)
		.header("mcp-method", "tools/call")
		.header("mcp-name", "guarded_echo")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);

	let seen = capture.lock().unwrap();
	let call = seen
		.iter()
		.find(|b| b["method"] == "tools/call")
		.expect("upstream should see the tools/call");
	let caps = &call["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"];

	assert_eq!(
		caps.get("elicitation").is_some(),
		modern,
		"elicitation forwarding mismatch, got {call}"
	);
	assert!(
		caps.get("tasks").is_none(),
		"legacy top-level `tasks` field is not a real capability, got {call}"
	);
	assert_eq!(
		caps
			.pointer("/extensions/io.modelcontextprotocol~1tasks")
			.is_some(),
		modern,
		"tasks extension forwarding mismatch, got {call}"
	);
	assert!(
		caps
			.pointer("/extensions/io.modelcontextprotocol~1ui")
			.is_some(),
		"unrelated extensions must always be preserved, got {call}"
	);
}

#[tokio::test]
async fn legacy_meta_client_capabilities_are_stripped() {
	assert_capability_forwarding("2025-06-18", false).await;
}

#[tokio::test]
async fn modern_meta_tasks_capability_is_forwarded() {
	assert_capability_forwarding("2026-07-28", true).await;
}

fn task_meta() -> serde_json::Value {
	serde_json::json!({
		"io.modelcontextprotocol/protocolVersion": "2026-07-28",
		"io.modelcontextprotocol/clientInfo": {"name": "task-client", "version": "0.0.1"},
		"io.modelcontextprotocol/clientCapabilities": {
			"extensions": {"io.modelcontextprotocol/tasks": {}}
		}
	})
}

// Posts a modern request with SEP-2243 Mcp-Method/Mcp-Name headers set from `name`.
async fn modern_request(
	io: SocketAddr,
	id: i64,
	method: &str,
	name: &str,
	mut params: serde_json::Value,
) -> serde_json::Value {
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	// Modern requests need the standard `_meta` block (SEP-2575).
	params["_meta"] = task_meta();
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": id,
		"method": method,
		"params": params
	});
	let resp = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", method)
		.header("mcp-name", name)
		.send()
		.await
		.unwrap();
	let text = resp.text().await.unwrap();
	terminal_message(&text, id)
}

#[tokio::test]
async fn modern_task_round_trip_single_target() {
	let mock = mock_task_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;

	let create = modern_request(
		io,
		1,
		"tools/call",
		"slow_job",
		serde_json::json!({"_meta": task_meta(), "name": "slow_job", "arguments": {}}),
	)
	.await;
	let result = &create["result"];
	assert_eq!(result["resultType"], "task");
	// Single-target (non-multiplexing): task IDs pass through unnamespaced.
	assert_eq!(result["taskId"], "task-abc");

	let get = modern_request(
		io,
		2,
		"tasks/get",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(get["result"]["status"], "completed");
	assert_eq!(get["result"]["result"]["content"][0]["text"], "done");

	let unknown = modern_request(
		io,
		3,
		"tasks/get",
		"nope",
		serde_json::json!({"taskId": "nope"}),
	)
	.await;
	assert_eq!(unknown["error"]["code"], -32602);

	let cancel = modern_request(
		io,
		4,
		"tasks/cancel",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(cancel["result"]["resultType"], "complete");

	let get_after_cancel = modern_request(
		io,
		5,
		"tasks/get",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(get_after_cancel["result"]["status"], "cancelled");
}

#[tokio::test]
async fn modern_task_id_namespaced_when_multiplexing() {
	let plain = mock_modern_streamable_http_server().await;
	let tasks = mock_task_streamable_http_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("plain", plain.addr, false), ("tasks", tasks.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;

	let create = modern_request(
		io,
		1,
		"tools/call",
		"tasks_slow_job",
		serde_json::json!({"_meta": task_meta(), "name": "tasks_slow_job", "arguments": {}}),
	)
	.await;
	let result = &create["result"];
	assert_eq!(result["resultType"], "task");
	// Multiplexing: the owning target is namespaced into the task ID.
	assert_eq!(result["taskId"], "tasks+task-abc");

	let get = modern_request(
		io,
		2,
		"tasks/get",
		"tasks+task-abc",
		serde_json::json!({"taskId": "tasks+task-abc"}),
	)
	.await;
	assert_eq!(get["result"]["status"], "completed");
	assert_eq!(get["result"]["taskId"], "tasks+task-abc");

	// A syntactically valid but unknown service prefix is rejected locally.
	let bogus_service = modern_request(
		io,
		3,
		"tasks/get",
		"doesnotexist+task-abc",
		serde_json::json!({"taskId": "doesnotexist+task-abc"}),
	)
	.await;
	assert_eq!(bogus_service["error"]["code"], -32602);

	// A real service that isn't the task's owner never learns about it upstream.
	let wrong_service = modern_request(
		io,
		4,
		"tasks/get",
		"plain+task-abc",
		serde_json::json!({"taskId": "plain+task-abc"}),
	)
	.await;
	assert!(
		wrong_service.get("error").is_some(),
		"the non-owning target must not resolve the task, got {wrong_service}"
	);
}

// A caller denied access to a target by CEL policy must stay denied on tasks/*, not just
// on the tools/call that created the task.
#[tokio::test]
async fn task_methods_respect_mcp_authorization_deny_policy() {
	let mock = mock_task_streamable_http_server().await;
	let deny_all_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())],
		vec![],
	)));
	let (_bind, io) = setup_proxy_policies(
		&mock,
		false,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_all_policy)],
	)
	.await;

	let get = modern_request(
		io,
		1,
		"tasks/get",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(get["error"]["code"], -32602);
	assert_eq!(get["error"]["message"], "unknown resource");
}

/// Test that a policy keyed on mcp.methodName sees the right method for each
/// call site: tasks/get is allowed, tasks/cancel for the exact same task is
/// denied.
#[tokio::test]
async fn authorization_by_method_name_allows_tasks_get_denies_tasks_cancel() {
	let mock = mock_task_streamable_http_server().await;
	let get_only_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.methodName == "tasks/get""#).unwrap(),
		)],
	)));
	let (_bind, io) = setup_proxy_policies(
		&mock,
		false,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(get_only_policy)],
	)
	.await;

	let get = modern_request(
		io,
		1,
		"tasks/get",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(
		get["result"]["status"], "completed",
		"expected tasks/get to be allowed, got: {get}"
	);

	let cancel = modern_request(
		io,
		2,
		"tasks/cancel",
		"task-abc",
		serde_json::json!({"taskId": "task-abc"}),
	)
	.await;
	assert_eq!(
		cancel["error"]["code"], -32602,
		"expected tasks/cancel to be denied for a tasks/get-only policy, got: {cancel}"
	);
}

#[tokio::test]
async fn legacy_multiplex_invalid_target_returns_invalid_params() {
	let first = mock_streamable_http_server(true).await;
	let second = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("first", first.addr, false), ("second", second.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test-client", "version": "0.0.1"}
		}
	});
	let initialize = mcp_json_post(&client, &url, &initialize)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(initialize.status(), reqwest::StatusCode::OK);
	let session_id = initialize
		.headers()
		.get("mcp-session-id")
		.expect("legacy initialize should create a session")
		.to_str()
		.unwrap()
		.to_string();

	let call = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/call",
		"params": {"name": "nosuchsvc+echo", "arguments": {}}
	});
	let response = mcp_json_post(&client, &url, &call)
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
	let json: serde_json::Value = response.json().await.unwrap();
	assert!(
		is_json_subset(
			&serde_json::json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32602}}),
			&json
		),
		"unexpected body: {json}"
	);
}

#[tokio::test]
async fn streamable_http_validates_protocol_version_header() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {
				"name": "test client",
				"version": "0.0.1"
			}
		}
	});

	let unsupported = mcp_json_post(&client, &url, &init_body)
		.header("mcp-protocol-version", "1900-01-01")
		.send()
		.await
		.unwrap();
	assert_eq!(unsupported.status(), reqwest::StatusCode::BAD_REQUEST);
	let unsupported_body = unsupported.json::<serde_json::Value>().await.unwrap();
	assert_eq!(unsupported_body["id"], 1);
	assert!(
		unsupported_body["error"].get("data").is_none(),
		"legacy initialize errors must not include modern version-negotiation data"
	);

	let mismatch = mcp_json_post(&client, &url, &init_body)
		.header("mcp-protocol-version", "2025-11-25")
		.send()
		.await
		.unwrap();
	assert_eq!(mismatch.status(), reqwest::StatusCode::BAD_REQUEST);

	let modern_init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 3,
		"method": "initialize",
		"params": {
			"protocolVersion": "2026-07-28",
			"capabilities": {},
			"clientInfo": {
				"name": "test client",
				"version": "0.0.1"
			}
		}
	});
	let removed_initialize = mcp_json_post(&client, &url, &modern_init_body)
		.header("mcp-protocol-version", "2026-07-28")
		.send()
		.await
		.unwrap();
	assert_eq!(removed_initialize.status(), reqwest::StatusCode::NOT_FOUND);
	let removed_initialize_body = removed_initialize
		.json::<serde_json::Value>()
		.await
		.unwrap();
	assert_eq!(
		removed_initialize_body,
		serde_json::json!({
			"jsonrpc": "2.0",
			"id": 3,
			"error": {
				"code": -32601,
				"message": "method not found: initialize"
			}
		})
	);

	let init = mcp_json_post(&client, &url, &init_body)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session_id = init
		.headers()
		.get("mcp-session-id")
		.expect("initialize response should include a session id")
		.to_str()
		.unwrap()
		.to_string();

	let list_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/list",
		"params": {}
	});
	let list = mcp_json_post(&client, &url, &list_body)
		.header("mcp-session-id", session_id.clone())
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(list.status(), reqwest::StatusCode::OK);

	let subsequent_unsupported = mcp_json_post(&client, &url, &list_body)
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "1900-01-01")
		.send()
		.await
		.unwrap();
	assert_eq!(
		subsequent_unsupported.status(),
		reqwest::StatusCode::BAD_REQUEST
	);
}

fn mcp_json_post<'a>(
	client: &'a reqwest::Client,
	url: &'a str,
	body: &'a serde_json::Value,
) -> reqwest::RequestBuilder {
	client
		.post(url)
		.header(
			http::header::ACCEPT.as_str(),
			"application/json, text/event-stream",
		)
		.header(http::header::CONTENT_TYPE.as_str(), "application/json")
		.json(body)
}

fn mcp_initialize_body() -> serde_json::Value {
	serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test-client", "version": "0.0.1"}
		}
	})
}

#[tokio::test]
async fn oauth_paths_do_not_fall_through_to_mcp() {
	let mock = mock_streamable_http_server(true).await;
	let (mut bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();

	let response = mcp_json_post(
		&client,
		&format!("http://{io}/mcp/client-registration"),
		&mcp_initialize_body(),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);

	for path in [
		"/.well-known/oauth-authorization-server/mcp/client-registration",
		"/.well-known/oauth-protected-resource/mcp",
		"/.well-known/oauth-authorization-server/mcp",
	] {
		let response = mcp_json_post(
			&client,
			&format!("http://{io}{path}"),
			&serde_json::json!({}),
		)
		.send()
		.await
		.unwrap();
		assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "{path}");
	}

	bind
		.attach_route_policy(serde_json::json!({"urlRewrite": {"path": {"full": "/mcp"}}}))
		.await;
	let response = mcp_json_post(
		&client,
		&format!("http://{io}/.well-known/oauth-protected-resource/mcp"),
		&serde_json::json!({}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn streamable_http_post_accepts_comma_separated_accept_header() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let response = mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn streamable_http_post_accepts_separate_accept_header_lines() {
	use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let body = mcp_initialize_body().to_string();
	let request = format!(
		"POST /mcp HTTP/1.1\r\nHost: {io}\r\nContent-Type: application/json\r\nAccept: application/json\r\nAccept: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
		body.len()
	);
	let mut stream = tokio::net::TcpStream::connect(io).await.unwrap();
	stream.write_all(request.as_bytes()).await.unwrap();
	let mut reader = tokio::io::BufReader::new(stream);
	let mut status_line = String::new();
	reader.read_line(&mut status_line).await.unwrap();
	assert!(
		status_line.starts_with("HTTP/1.1 200"),
		"unexpected response: {status_line}"
	);
}

#[tokio::test]
async fn dns_rebinding_protection_off_allows_non_localhost_origin() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let resp = mcp_json_post(&client, &url, &mcp_initialize_body())
		.header("Origin", "http://evil.example")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn dns_rebinding_protection_rejects_non_localhost_origin() {
	let mock = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_dns_rebinding_protection(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let forbidden = mcp_json_post(&client, &url, &mcp_initialize_body())
		.header("Origin", "http://evil.example")
		.send()
		.await
		.unwrap();
	assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

	let null_origin = mcp_json_post(&client, &url, &mcp_initialize_body())
		.header("Origin", "null")
		.send()
		.await
		.unwrap();
	assert_eq!(null_origin.status(), reqwest::StatusCode::FORBIDDEN);

	// Well-known GETs normally bypass the MCP service and pass directly to the
	// upstream. DNS rebinding validation must still run before that fast path.
	let forbidden_well_known = client
		.get(format!("http://{io}/.well-known/oauth-protected-resource"))
		.header("Origin", "http://evil.example")
		.send()
		.await
		.unwrap();
	assert_eq!(
		forbidden_well_known.status(),
		reqwest::StatusCode::FORBIDDEN
	);

	let allowed = mcp_json_post(&client, &url, &mcp_initialize_body())
		.header("Origin", format!("http://127.0.0.1:{}", io.port()))
		.send()
		.await
		.unwrap();
	assert_eq!(allowed.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn dns_rebinding_protection_rejects_non_localhost_host() {
	use tokio::io::{AsyncReadExt, AsyncWriteExt};

	let mock = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_dns_rebinding_protection(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;

	let mut stream = tokio::net::TcpStream::connect(io).await.unwrap();
	let body = mcp_initialize_body().to_string();
	let req = format!(
		"POST /mcp HTTP/1.1\r\nHost: evil.example\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
		body.len()
	);
	stream.write_all(req.as_bytes()).await.unwrap();
	let mut buf = Vec::new();
	stream.read_to_end(&mut buf).await.unwrap();
	let text = String::from_utf8_lossy(&buf);
	assert!(
		text.starts_with("HTTP/1.1 403"),
		"expected 403 for Host: evil.example, got: {text}"
	);
}

#[tokio::test]
async fn streamable_http_downstream_sse_frames_include_message_event() {
	use wiremock::{Mock, ResponseTemplate};

	let upstream = wiremock::MockServer::start().await;
	let upstream_frame = concat!(
		"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{",
		"\"protocolVersion\":\"2025-06-18\",",
		"\"capabilities\":{\"tools\":{}},",
		"\"serverInfo\":{\"name\":\"mock\",\"version\":\"0.0.1\"}",
		"}}\n\n",
	);
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(upstream_frame, "text/event-stream"))
		.mount(&upstream)
		.await;

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(*upstream.address(), true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(*upstream.address()));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {
				"name": "test-client",
				"version": "0.0.1"
			}
		}
	});

	let response = mcp_json_post(&client, &url, &initialize)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	assert!(
		response
			.headers()
			.get(reqwest::header::CONTENT_TYPE)
			.and_then(|v| v.to_str().ok())
			.is_some_and(|ct| ct.starts_with("text/event-stream"))
	);
	let text = response.text().await.unwrap();
	assert!(
		text.contains("event: message\ndata:"),
		"expected explicit SSE message event, got: {text}"
	);
}

#[tokio::test]
async fn multiplexed_pong_routes_to_pinging_upstream() {
	// A stateful streamable upstream heartbeats with `ping` on the GET stream and
	// the legacy downstream replies on POST (#2187). With two upstreams, the pong
	// must reach the one that pinged, carrying its original request id.
	use std::sync::{Arc, Mutex};

	use futures_util::StreamExt;
	use wiremock::matchers::method;
	use wiremock::{Mock, Request, Respond, ResponseTemplate};

	const INIT_FRAME: &str = concat!(
		"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{",
		"\"protocolVersion\":\"2025-06-18\",",
		"\"capabilities\":{\"tools\":{}},",
		"\"serverInfo\":{\"name\":\"mock\",\"version\":\"0.0.1\"}",
		"}}\n\n",
	);

	type Pongs = Arc<Mutex<Vec<serde_json::Value>>>;
	struct UpstreamPost {
		pongs: Pongs,
	}
	impl Respond for UpstreamPost {
		fn respond(&self, req: &Request) -> ResponseTemplate {
			let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
			if body["method"] == "initialize" {
				return ResponseTemplate::new(200)
					.insert_header("mcp-session-id", "upstream-session")
					.set_body_raw(INIT_FRAME, "text/event-stream");
			}
			// Anything without a method is the client reply we are waiting for.
			if body.get("method").is_none() {
				self.pongs.lock().unwrap().push(body);
			}
			ResponseTemplate::new(202)
		}
	}

	async fn upstream(ping: bool) -> (wiremock::MockServer, Pongs) {
		let pongs = Pongs::default();
		let server = wiremock::MockServer::start().await;
		Mock::given(method("POST"))
			.respond_with(UpstreamPost {
				pongs: pongs.clone(),
			})
			.mount(&server)
			.await;
		let get_body = if ping {
			"data: {\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n\n"
		} else {
			": keepalive\n\n"
		};
		Mock::given(method("GET"))
			.respond_with(ResponseTemplate::new(200).set_body_raw(get_body, "text/event-stream"))
			.mount(&server)
			.await;
		(server, pongs)
	}

	let (alpha, alpha_pongs) = upstream(true).await;
	let (beta, beta_pongs) = upstream(false).await;

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![
				("alpha", *alpha.address(), false),
				("beta", *beta.address(), false),
			],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test-client", "version": "0.0.1"}
		}
	});
	let init = mcp_json_post(&client, &url, &init_body)
		.send()
		.await
		.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session_id = init.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_string();
	init.bytes().await.unwrap();

	let initialized = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
	let ack = mcp_json_post(&client, &url, &initialized)
		.header("mcp-session-id", session_id.clone())
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert!(ack.status().is_success());

	let get = client
		.get(&url)
		.header(http::header::ACCEPT.as_str(), "text/event-stream")
		.header("mcp-session-id", session_id.clone())
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(get.status(), reqwest::StatusCode::OK);

	// The forwarded ping's id is remapped by the proxy; echo back whatever we got.
	let ping_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
		let mut stream = get.bytes_stream();
		let mut buf = String::new();
		loop {
			let chunk = stream
				.next()
				.await
				.expect("GET stream ended without a ping")
				.unwrap();
			buf.push_str(std::str::from_utf8(&chunk).unwrap());
			if let Some(id) = buf
				.lines()
				.filter_map(|l| l.strip_prefix("data: "))
				.filter_map(|d| serde_json::from_str::<serde_json::Value>(d).ok())
				.find(|v| v["method"] == "ping")
				.map(|v| v["id"].clone())
			{
				return id;
			}
		}
	})
	.await
	.unwrap();

	let pong_body = serde_json::json!({"jsonrpc": "2.0", "id": ping_id, "result": {}});
	let pong = mcp_json_post(&client, &url, &pong_body)
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(pong.status(), reqwest::StatusCode::ACCEPTED);

	// The proxy forwards the pong before answering 202, so no waiting is needed.
	let pongs = alpha_pongs.lock().unwrap();
	assert_eq!(pongs.len(), 1, "pinging upstream should get the pong");
	assert_eq!(pongs[0]["id"], 7, "pong must carry the original id");
	assert!(beta_pongs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn elicitation_roundtrip_completes_tool_call() {
	// Mid-tools/call the upstream elicits input from the client; the reply must
	// route back so the tool call completes instead of hanging.
	use rmcp::ServiceExt;
	use rmcp::model::{
		ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult, ElicitationAction,
		Implementation, ProtocolVersion,
	};
	use rmcp::service::RequestContext;
	use rmcp::transport::StreamableHttpClientTransport;

	struct ElicitingClient;
	impl rmcp::ClientHandler for ElicitingClient {
		async fn create_elicitation(
			&self,
			_request: ElicitRequestParams,
			_context: RequestContext<RoleClient>,
		) -> Result<ElicitResult, rmcp::ErrorData> {
			Ok(
				ElicitResult::new(ElicitationAction::Accept)
					.with_content(serde_json::json!({"confirm": "yes"})),
			)
		}
		fn get_info(&self) -> ClientConfig {
			let mut info = ClientConfig::new(
				ClientCapabilities::default(),
				Implementation::new("test client".to_string(), "0.0.1".to_string()),
			);
			// Pre-SEP-2575 client: server-initiated requests are forwarded to it.
			info.protocol_version = ProtocolVersion::V_2025_06_18;
			info.capabilities.elicitation = Some(Default::default());
			info
		}
	}

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let transport =
		StreamableHttpClientTransport::<reqwest::Client>::from_uri(format!("http://{io}/mcp"));
	let client = ElicitingClient.serve(transport).await.unwrap();
	let res = client
		.call_tool(rmcp::model::CallToolRequestParams::new("elicit"))
		.await
		.unwrap();
	assert_eq!(
		&res.content[0].as_text().unwrap().text,
		r#"{"confirm":"yes"}"#
	);
}

// Forwarded modern responses may come back as a single JSON object or as an SSE stream.
// Validation-layer errors are always plain JSON.
async fn read_response_message(response: reqwest::Response) -> serde_json::Value {
	let is_sse = response
		.headers()
		.get(reqwest::header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
		.is_some_and(|ct| ct.starts_with("text/event-stream"));
	let text = response.text().await.unwrap();
	if !is_sse {
		return serde_json::from_str(&text)
			.unwrap_or_else(|e| panic!("invalid json body: {e}: {text}"));
	}
	text
		.lines()
		.filter_map(|line| line.strip_prefix("data:"))
		.filter_map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).ok())
		.next_back()
		.unwrap_or_else(|| panic!("SSE stream had no parseable data event: {text}"))
}

// Standard modern `_meta` block (SEP-2575): every modern request must carry these three
// members instead of the legacy one-time `initialize` handshake.
fn modern_meta() -> serde_json::Value {
	serde_json::json!({
		"io.modelcontextprotocol/protocolVersion": "2026-07-28",
		"io.modelcontextprotocol/clientInfo": {"name": "test-client", "version": "0.0.1"},
		"io.modelcontextprotocol/clientCapabilities": {}
	})
}

#[tokio::test]
async fn modern_removed_and_unknown_methods_return_404() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	// Removed and unknown methods 404 in transport validation. `tasks/list` predates SEP-2663
	// and is gone now, so it's genuinely unknown, same as any other unknown method.
	for (i, method) in super::REMOVED_METHODS_2026_07_28
		.iter()
		.copied()
		.chain(["unknown/method", "tasks/list"])
		.enumerate()
	{
		let id = i as i64 + 1;
		let body = serde_json::json!({
			"jsonrpc": "2.0",
			"id": id,
			"method": method,
			"params": {
				"_meta": modern_meta()
			}
		});
		let response = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.header("mcp-method", method)
			.send()
			.await
			.unwrap();
		assert_eq!(
			response.status(),
			reqwest::StatusCode::NOT_FOUND,
			"method {method} should 404"
		);
		let json: serde_json::Value = response.json().await.unwrap();
		assert!(
			is_json_subset(
				&serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601}}),
				&json
			),
			"unexpected body for {method}: {json}"
		);
	}
}

#[tokio::test]
async fn modern_unknown_method_without_meta_returns_404() {
	// Unknown methods 404 even without the modern `_meta` block: method existence is checked
	// before `_meta` validation, so probes get method-not-found rather than -32602.
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "unknown/method",
		"params": {}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "unknown/method")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
	let json: serde_json::Value = response.json().await.unwrap();
	assert!(
		is_json_subset(
			&serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601}}),
			&json
		),
		"unexpected body: {json}"
	);
}

// Includes `_meta` at every level, which must survive the round trip.
fn skills_result(method: &str) -> serde_json::Value {
	let skill = |name: &str| {
		serde_json::json!({
			"uri": format!("skill://{name}/SKILL.md"),
			"frontmatter": {"name": name, "description": "A skill.", "license": "MIT"},
			"resources": [
				{"uri": format!("skill://{name}/SKILL.md"), "digest": "sha256:d248", "size": 149},
				{"uri": format!("skill://{name}/references/checklist.md"), "digest": "sha256:dbab", "size": 65},
				{"uri": format!("skill://{name}/references/private.md"), "digest": "sha256:91c0", "size": 12}
			],
			"_meta": {"example.com/owner": "team-a"}
		})
	};
	match method {
		"skills/list" => serde_json::json!({
			// Negative TTLs are invalid but seen in practice; the gateway replaces cache hints anyway.
			"resultType": "complete", "skills": [skill("code-review"), skill("secret")],
			"nextCursor": "page2", "ttlMs": -1, "cacheScope": "public",
			"_meta": {"example.com/trace": "abc"}
		}),
		"skills/get" => serde_json::json!({
			"resultType": "complete", "skill": skill("code-review"), "ttlMs": 300000, "cacheScope": "public",
			"_meta": {"example.com/trace": "abc"}
		}),
		_ => serde_json::json!({
			"resultType": "complete",
			"resources": [
				{"uri": "skill://code-review/references/checklist.md", "name": "checklist.md", "mimeType": "text/markdown"},
				{"uri": "skill://code-review/references/private.md", "name": "private.md", "mimeType": "text/markdown"}
			],
			"ttlMs": -1
		}),
	}
}

#[tokio::test]
async fn modern_skills_methods_single_target_authorization() {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use crate::test_helpers::extmcpmock::{closure_mock, pass_request, pass_response};

	let mock = mock_modern_streamable_http_server().await;
	let directory_requests = Arc::new(std::sync::Mutex::new(Vec::new()));
	let directory_responses = Arc::new(AtomicUsize::new(0));
	let guardrails = closure_mock(
		{
			let requests = directory_requests.clone();
			move |req| {
				requests.lock().unwrap().push(req.mcp_request.clone());
				pass_request()
			}
		},
		{
			let responses = directory_responses.clone();
			move |_| {
				responses.fetch_add(1, Ordering::Relaxed);
				pass_response()
			}
		},
	)
	.spawn()
	.await;
	let directory_guardrails = guardrails_test_support::policy_with(
		guardrails.address,
		crate::mcp::guardrails::FailureMode::FailClosed,
		[(
			"resources/directory/read".to_string(),
			crate::mcp::guardrails::Phase::Full,
		)]
		.into(),
		Default::default(),
	);
	let deny_secret = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(
				r#"mcp.resource.name.startsWith("skill://secret/") || mcp.resource.name.endsWith("/private.md")"#,
			)
			.unwrap(),
		)],
		vec![],
	)));
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![
			BackendTrafficPolicy::McpAuthorization(deny_secret),
			directory_guardrails,
		],
	)
	.await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let send = |method: &'static str, mut params: serde_json::Value| {
		params["_meta"] = modern_meta();
		let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
		let req = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.header("mcp-method", method);
		async move { read_response_message(req.send().await.unwrap()).await }
	};

	// The upstream serves `skills_result`: skills `code-review` and `secret`, each with a
	// `references/private.md`. Everything the deny rule matches disappears, and cache hints
	// become private because the result is now specific to this caller.
	let list = send("skills/list", serde_json::json!({"cursor": "page1"})).await;
	assert_eq!(
		list["result"],
		serde_json::json!({
			"resultType": "complete",
			// `secret` skill is dropped
			"skills": [{
				"uri": "skill://code-review/SKILL.md",
				"frontmatter": {"name": "code-review", "description": "A skill.", "license": "MIT"},
				// `references/private.md` is dropped from the manifest
				"resources": [
					{"uri": "skill://code-review/SKILL.md", "digest": "sha256:d248", "size": 149},
					{"uri": "skill://code-review/references/checklist.md", "digest": "sha256:dbab", "size": 65}
				],
				"_meta": {"example.com/owner": "team-a"}
			}],
			"nextCursor": "page2",
			"ttlMs": 0,
			"cacheScope": "private",
			"_meta": {"example.com/trace": "abc"}
		})
	);

	let get = send(
		"skills/get",
		serde_json::json!({"uri": "skill://code-review/SKILL.md"}),
	)
	.await;
	assert_eq!(
		get["result"],
		serde_json::json!({
			"resultType": "complete",
			"skill": {
				"uri": "skill://code-review/SKILL.md",
				"frontmatter": {"name": "code-review", "description": "A skill.", "license": "MIT"},
				// `references/private.md` is dropped from the manifest
				"resources": [
					{"uri": "skill://code-review/SKILL.md", "digest": "sha256:d248", "size": 149},
					{"uri": "skill://code-review/references/checklist.md", "digest": "sha256:dbab", "size": 65}
				],
				"_meta": {"example.com/owner": "team-a"}
			},
			"ttlMs": 0,
			"cacheScope": "private",
			"_meta": {"example.com/trace": "abc"}
		})
	);

	// A denied skill cannot be fetched directly.
	let denied = send(
		"skills/get",
		serde_json::json!({"uri": "skill://secret/SKILL.md"}),
	)
	.await;
	assert_eq!(denied["error"]["code"], -32602, "{denied}");

	// The directory itself is allowed; `private.md` is dropped from its entries.
	let dir = send(
		"resources/directory/read",
		serde_json::json!({"uri": "skill://code-review/references"}),
	)
	.await;
	assert_eq!(
		dir["result"],
		serde_json::json!({
			"resultType": "complete",
			"resources": [
				{"uri": "skill://code-review/references/checklist.md", "name": "checklist.md", "mimeType": "text/markdown"}
			],
			"ttlMs": 0,
			"cacheScope": "private"
		})
	);

	// The guardrails hook sees the directory read once per phase, with typed params.
	let requests = directory_requests.lock().unwrap();
	assert_eq!(requests.len(), 1);
	let params: serde_json::Value = serde_json::from_slice(requests[0].as_deref().unwrap()).unwrap();
	assert_eq!(params["uri"], "skill://code-review/references");
	assert_eq!(directory_responses.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn modern_skills_methods_multiple_targets() {
	let alpha = mock_modern_streamable_http_server().await;
	let beta = mock_modern_streamable_http_server().await;
	let (other, _) = mock_mrtr_streamable_http_server().await;
	let t = never_prefix_proxy(
		vec![
			("alpha", alpha.addr, false),
			("beta", beta.addr, false),
			("other", other.addr, false),
		],
		false,
	);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let send = |method: &'static str, mut params: serde_json::Value| {
		params["_meta"] = modern_meta();
		let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
		let mut req = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.header("mcp-method", method);
		if method == "resources/read" {
			req = req.header("mcp-name", body["params"]["uri"].as_str().unwrap());
		}
		async move { read_response_message(req.send().await.unwrap()).await }
	};

	let list = send("skills/list", serde_json::json!({})).await;
	let skills = list["result"]["skills"].as_array().unwrap();
	assert_eq!(skills.len(), 4);
	assert_eq!(list["result"]["ttlMs"], 0);
	assert_eq!(list["result"]["cacheScope"], "private");
	for target in ["alpha", "beta"] {
		let uri = format!("skill://{target}/code-review/SKILL.md");
		let skill = skills.iter().find(|skill| skill["uri"] == uri).unwrap();
		assert_eq!(skill["frontmatter"]["name"], "code-review");
		assert_eq!(skill["resources"][0]["uri"], uri);
		assert_eq!(
			skill["resources"][1]["uri"],
			format!("skill://{target}/code-review/references/checklist.md")
		);
		assert_eq!(skill["resources"][1]["digest"], "sha256:dbab");

		let params = serde_json::json!({"uri": uri});
		let get = send("skills/get", params.clone()).await;
		assert_eq!(&get["result"]["skill"], skill);
		let read = send("resources/read", params).await;
		assert_eq!(read["result"]["contents"][0]["uri"], uri);
	}
	let dir = send(
		"resources/directory/read",
		serde_json::json!({
			"uri": "skill://beta/code-review/references"
		}),
	)
	.await;
	assert_eq!(
		dir["result"]["resources"][0]["uri"],
		"skill://beta/code-review/references/checklist.md"
	);

	let cursor = list["result"]["nextCursor"].as_str().unwrap();
	assert_ne!(cursor, "page2");
	let next = send("skills/list", serde_json::json!({"cursor": cursor})).await;
	assert_eq!(next["result"]["skills"], serde_json::json!([]));
	assert!(next["result"].get("nextCursor").is_none());
}

#[tokio::test]
async fn modern_body_only_removed_method_is_invalid_protocol_not_404() {
	// Removed-method rejection uses the header version only, while completeness checks use
	// the header or body version. A removed method with modern `_meta` but no protocol
	// header is an incomplete modern request, not method-not-found.
	// `resources/subscribe` preserves `_meta`; `ping` drops params before `_meta` is visible.
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "resources/subscribe",
		"params": {
			"uri": "file:///x",
			"_meta": modern_meta()
		}
	});
	let response = mcp_json_post(&client, &url, &body).send().await.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn legacy_session_keeps_ping_and_unknown_methods_do_not_return_404() {
	// Legacy (2025-06-18) sessions keep pre-SEP-2575 behavior: `ping` is removed only for
	// modern requests, and unknown methods must not 404 because streamable HTTP clients
	// treat 404-with-session-id as session-expired and would tear down a live session.
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test-client", "version": "0.0.1"}
		}
	});
	let init = mcp_json_post(&client, &url, &init_body)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session_id = init
		.headers()
		.get("mcp-session-id")
		.expect("legacy initialize should create a session")
		.to_str()
		.unwrap()
		.to_string();

	let ping_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "ping"
	});
	let ping = mcp_json_post(&client, &url, &ping_body)
		.header("mcp-session-id", session_id.clone())
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(ping.status(), reqwest::StatusCode::OK);

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 3,
		"method": "unknown/method",
		"params": {}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-session-id", session_id)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(
		response.status(),
		reqwest::StatusCode::INTERNAL_SERVER_ERROR
	);
}

#[tokio::test]
async fn request_method_without_valid_id_is_rejected() {
	// A missing or unrepresentable id parses as a notification; it must not be forwarded, since
	// that would skip mcpAuthorization.
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let init_body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test-client", "version": "0.0.1"}
		}
	});
	let init = mcp_json_post(&client, &url, &init_body)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	let session_id = init.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_string();

	for id in [
		"",
		r#""id":null,"#,
		r#""id":1.5,"#,
		r#""id":18446744073709551616,"#,
	] {
		let body = format!(
			r#"{{"jsonrpc":"2.0",{id}"method":"tools/call","params":{{"name":"echo","arguments":{{}}}}}}"#
		);
		let response = client
			.post(&url)
			.header("content-type", "application/json")
			.header("accept", "application/json, text/event-stream")
			.header("mcp-session-id", &session_id)
			.header("mcp-protocol-version", "2025-06-18")
			.body(body)
			.send()
			.await
			.unwrap();
		assert_eq!(
			response.status(),
			reqwest::StatusCode::BAD_REQUEST,
			"id: {id}"
		);
	}
}

#[tokio::test]
async fn modern_malformed_known_method_envelope_is_not_method_not_found() {
	// Typed-parse failures on the modern path go through the `unknown_method_error` fallback;
	// it must not re-classify a known method (or a non-2.0 envelope) as a 404.
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.1",
		"id": 1,
		"method": "tools/list",
		"params": {
			"_meta": modern_meta()
		}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
		.send()
		.await
		.unwrap();

	assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn modern_malformed_known_method_params_are_not_method_not_found() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/call",
		"params": {
			"_meta": modern_meta()
		}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/call")
		.send()
		.await
		.unwrap();

	assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
	let json: serde_json::Value = response.json().await.unwrap();
	assert!(
		is_json_subset(
			&serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602}}),
			&json
		),
		"unexpected body for malformed tools/call: {json}"
	);
}

#[tokio::test]
async fn streamable_http_oversized_body_returns_413_with_configured_limit() {
	let mock = mock_streamable_http_server(true).await;
	let limit = 64usize;
	let body = mcp_initialize_body();
	assert!(serde_json::to_vec(&body).unwrap().len() > limit);
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, limit).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let resp = mcp_json_post(&client, &url, &body).send().await.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
	assert_eq!(resp.text().await.unwrap(), "request body too large");
}

#[tokio::test]
async fn streamable_http_malformed_body_within_limit_returns_400() {
	let mock = mock_streamable_http_server(true).await;
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, 64).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let resp = client
		.post(&url)
		.header(
			http::header::ACCEPT.as_str(),
			"application/json, text/event-stream",
		)
		.header(http::header::CONTENT_TYPE.as_str(), "application/json")
		.body("{not json")
		.send()
		.await
		.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn streamable_http_body_at_configured_limit_succeeds() {
	let mock = mock_streamable_http_server(true).await;
	let body = mcp_initialize_body();
	let limit = serde_json::to_vec(&body).unwrap().len();
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, limit).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let resp = mcp_json_post(&client, &url, &body).send().await.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn legacy_sse_post_oversized_body_returns_413_with_configured_limit() {
	let mock = mock_streamable_http_server(true).await;
	let limit = 64usize;
	let body = mcp_initialize_body();
	assert!(serde_json::to_vec(&body).unwrap().len() > limit);
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, limit).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/sse?sessionId=nonexistent");

	let resp = mcp_json_post(&client, &url, &body).send().await.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
	assert_eq!(resp.text().await.unwrap(), "request body too large");
}

#[tokio::test]
async fn legacy_sse_post_malformed_body_within_limit_returns_400() {
	let mock = mock_streamable_http_server(true).await;
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, 64).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/sse?sessionId=nonexistent");

	let resp = client
		.post(&url)
		.header(
			http::header::ACCEPT.as_str(),
			"application/json, text/event-stream",
		)
		.header(http::header::CONTENT_TYPE.as_str(), "application/json")
		.body("{not json")
		.send()
		.await
		.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn legacy_sse_post_body_at_configured_limit_reaches_session_lookup() {
	let mock = mock_streamable_http_server(true).await;
	let body = mcp_initialize_body();
	let limit = serde_json::to_vec(&body).unwrap().len();
	let (_t, io) = setup_proxy_with_max_buffer_size(&mock, limit).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/sse?sessionId=nonexistent");

	let resp = mcp_json_post(&client, &url, &body).send().await.unwrap();

	assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn modern_request_missing_gateway_protocol_version_returns_invalid_params() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let cases: Vec<(&str, serde_json::Value)> = vec![
		("meta absent", serde_json::json!({})),
		("protocolVersion missing", {
			let mut meta = modern_meta();
			meta
				.as_object_mut()
				.unwrap()
				.remove("io.modelcontextprotocol/protocolVersion");
			serde_json::json!({ "_meta": meta })
		}),
	];

	for (i, (label, params)) in cases.into_iter().enumerate() {
		let id = i as i64 + 1;
		let body = serde_json::json!({
			"jsonrpc": "2.0",
			"id": id,
			"method": "tools/list",
			"params": params
		});
		let response = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.send()
			.await
			.unwrap();
		assert_eq!(
			response.status(),
			reqwest::StatusCode::BAD_REQUEST,
			"case {label} should be rejected"
		);
		let json: serde_json::Value = response.json().await.unwrap();
		assert!(
			is_json_subset(
				&serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602}}),
				&json
			),
			"unexpected body for {label}: {json}"
		);
	}
}

#[tokio::test]
async fn modern_request_forwards_non_routing_metadata() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	for (label, key, value) in [
		(
			"clientInfo missing",
			"io.modelcontextprotocol/clientInfo",
			None,
		),
		(
			"clientInfo malformed",
			"io.modelcontextprotocol/clientInfo",
			Some(serde_json::json!(false)),
		),
		(
			"clientCapabilities missing",
			"io.modelcontextprotocol/clientCapabilities",
			None,
		),
		(
			"clientCapabilities malformed",
			"io.modelcontextprotocol/clientCapabilities",
			Some(serde_json::json!(false)),
		),
	] {
		let mut meta = modern_meta();
		let meta = meta.as_object_mut().unwrap();
		match value {
			Some(value) => {
				meta.insert(key.to_string(), value);
			},
			None => {
				meta.remove(key);
			},
		}
		let body = serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "tools/list",
			"params": { "_meta": meta }
		});
		let response = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.header("mcp-method", "tools/list")
			.send()
			.await
			.unwrap();
		assert_eq!(response.status(), reqwest::StatusCode::OK, "case {label}");
	}
}

#[tokio::test]
async fn modern_request_with_valid_meta_still_forwards() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/list",
		"params": {
			"_meta": modern_meta()
		}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/list")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let json = read_response_message(response).await;
	assert!(json.get("error").is_none(), "unexpected error: {json}");
}

#[tokio::test]
async fn unsupported_protocol_version_error_includes_supported_and_requested() {
	let mock = mock_modern_streamable_http_server().await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/list",
		"params": {}
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "1900-01-01")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
	let json: serde_json::Value = response.json().await.unwrap();
	assert!(
		is_json_subset(
			&serde_json::json!({
				"jsonrpc": "2.0",
				"id": 1,
				"error": {"data": {"requested": "1900-01-01"}}
			}),
			&json
		),
		"unexpected body: {json}"
	);
	let supported = json["error"]["data"]["supported"]
		.as_array()
		.expect("supported should be an array");
	// Pin the versions the gateway must advertise instead of comparing against
	// KNOWN_VERSIONS, which is the same constant production serializes.
	for expected in ["2025-06-18", "2026-07-28"] {
		assert!(
			supported.iter().any(|v| v == expected),
			"supported must include {expected}: {json}"
		);
	}
}

#[tokio::test]
async fn server_discover_forwards_upstream_supported_versions() {
	let upstream_versions = ["2024-11-05", "1900-01-01"];
	for stateful_mode in [true, false] {
		let mock = mock_modern_streamable_http_server_with_versions(&upstream_versions).await;
		let (_bind, io) = setup_proxy(&mock, stateful_mode, false).await;
		let client = reqwest::Client::new();
		let url = format!("http://{io}/mcp");

		let body = serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "server/discover",
			"params": {
				"_meta": modern_meta()
			}
		});
		let response = mcp_json_post(&client, &url, &body)
			.header("mcp-protocol-version", "2026-07-28")
			.header("mcp-method", "server/discover")
			.send()
			.await
			.unwrap();
		assert_eq!(response.status(), reqwest::StatusCode::OK);
		let json = read_response_message(response).await;

		assert_eq!(
			json["result"]["supportedVersions"],
			serde_json::json!(upstream_versions),
			"single-server discover must forward the upstream version set"
		);
		assert_eq!(
			mock.init_count().await,
			0,
			"modern discover must not initialize upstream with statefulMode={stateful_mode}"
		);
	}
}

#[tokio::test]
async fn multiplex_server_discover_advertises_intersection() {
	let a = mock_modern_streamable_http_server_with_versions(&["2025-11-25", "2026-07-28"]).await;
	let b = mock_modern_streamable_http_server_with_versions(&["2026-07-28"]).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", a.addr, false), ("b", b.addr, false)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "server/discover",
		"params": { "_meta": modern_meta() }
	});
	let response = mcp_json_post(&client, &url, &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "server/discover")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let json = read_response_message(response).await;

	assert_eq!(
		json["result"]["supportedVersions"],
		serde_json::json!(["2026-07-28"])
	);
}

#[tokio::test]
async fn stateless_to_stateful() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;
	let client = mcp_streamable_client(io).await;
	standard_assertions(client).await;
}

#[tokio::test]
async fn stateless_to_stateless() {
	let mock = mock_streamable_http_server(false).await;
	let (_bind, io) = setup_proxy(&mock, false, false).await;
	let client = mcp_streamable_client(io).await;
	standard_assertions(client).await;
}

#[tokio::test]
async fn stateless_initialized_notification_skips_upstreams() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(BIND_KEY).await;
	let resp = mcp_json_post(
		&reqwest::Client::new(),
		&format!("http://{io}/mcp"),
		&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::ACCEPTED);
	assert_eq!(mock_a.init_count().await, 0);
	assert_eq!(mock_b.init_count().await, 0);
}

#[tokio::test]
async fn stream_to_stream_single_tls() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::backend_auth(BackendAuthKind::Key {
			value: SecretString::new("my-key".into()).into(),
			location: None,
		})],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo_http").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"Bearer my-key"#);
}

/// Test that calling a tool denied by MCP authorization policy returns proper JSON-RPC error
/// with INVALID_PARAMS error code (-32602) and message "unknown resource"
#[tokio::test]
async fn authorization_denied_returns_unknown_tool_error() {
	let mock = mock_streamable_http_server(true).await;

	// Create an MCP authorization policy that denies all tools
	// The deny rule matches all tools; no allow rules means everything is denied
	let deny_all_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],                                                       // no allow rules
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())], // deny all
		vec![],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_all_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	// Attempt to call a tool - should fail with "unknown resource" error
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await;

	// The call should fail
	assert!(
		result.is_err(),
		"Expected tool call to fail due to authorization denial"
	);

	let err = result.unwrap_err();

	// Verify error code is INVALID_PARAMS (-32602) and message format
	let mcp_error = match &err {
		rmcp::ServiceError::McpError(mcp_error) => mcp_error,
		// rmcp::ServiceError::TransportSend(d) => d.downcast::(),
		other => panic!("Expected ServiceError::McpError, got: {:?}", other),
	};

	assert_eq!(
		mcp_error.code.0, -32602,
		"Expected INVALID_PARAMS error code (-32602), got: {}",
		mcp_error.code.0
	);
	assert_eq!(
		mcp_error.message.as_ref(),
		"unknown resource",
		"Expected error message 'unknown resource', got: {}",
		mcp_error.message
	);
}

/// An upstream JSON-RPC error response must keep its own code, message, and
/// data instead of being flattened into a generic internal error. The
/// hand-written mock answers `tools/call` (its catch-all branch) with
/// `-32601`, which the gateway must propagate verbatim (#3748).
#[tokio::test]
async fn upstream_jsonrpc_error_code_is_propagated() {
	let mock = mock_streamable_http_server_without_discover().await;
	let (_bind, io) = setup_proxy_policies(&mock, true, false, vec![]).await;

	let client = mcp_streamable_client(io).await;

	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await;
	let mcp_error = match result.expect_err("tool call should fail") {
		rmcp::ServiceError::McpError(mcp_error) => mcp_error,
		other => panic!("Expected ServiceError::McpError, got: {:?}", other),
	};

	assert_eq!(
		mcp_error.code.0, -32601,
		"the upstream METHOD_NOT_FOUND code must be propagated, got: {} ({})",
		mcp_error.code.0, mcp_error.message
	);
	assert_eq!(
		mcp_error.message.as_ref(),
		"tools/call",
		"the upstream error message must be propagated"
	);
}

/// Test that a policy keyed on mcp.methodName sees the right method for each
/// call site: tools/list is allowed, tools/call for the exact same tool is
/// denied.
#[tokio::test]
async fn authorization_by_method_name_allows_list_denies_call() {
	let mock = mock_streamable_http_server(true).await;

	// Mirrors the shape of a real `action: Require` AgentgatewayPolicy: no allow/deny rules,
	// so with no allow rules present a passing require defaults to allow (denylist semantics).
	let list_only_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.methodName == "tools/list""#).unwrap(),
		)],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(list_only_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	let tools = client
		.list_tools(None)
		.await
		.expect("tools/list should be allowed");
	assert!(
		tools.tools.iter().any(|t| t.name == "echo"),
		"expected the echo tool to be listed, got: {:?}",
		tools.tools
	);

	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await;
	assert!(
		result.is_err(),
		"expected tools/call to be denied for a tools/list-only policy"
	);
}

#[tokio::test]
async fn stateful_session_cannot_cross_mcp_backends() {
	let sensitive = mock_streamable_http_server(true).await;
	let public = mock_streamable_http_server(true).await;
	let deny_all = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())],
		vec![],
	)));

	let mut route_a = basic_named_route(strng::format!("/{}", sensitive.addr));
	route_a.key = "route-a".into();
	route_a.name.name = "route-a".into();
	route_a.matches[0].path = crate::types::agent::PathMatch::Exact("/a".into());
	let mut route_b = basic_named_route(strng::format!("/{}", public.addr));
	route_b.key = "route-b".into();
	route_b.name.name = "route-b".into();
	route_b.matches[0].path = crate::types::agent::PathMatch::Exact("/b".into());

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(
			sensitive.addr,
			true,
			false,
			vec![BackendTrafficPolicy::McpAuthorization(deny_all)],
		)
		.with_mcp_backend(public.addr, true, false)
		.with_bind(simple_bind())
		.with_route(route_a)
		.with_route(route_b);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "scope-test", "version": "0"}
		}
	});
	let response = mcp_json_post(&client, &format!("http://{io}/a"), &initialize)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let sid = response.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_owned();

	let call = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/call",
		"params": {"name": "echo", "arguments": {"hi": "world"}}
	});
	let denied = mcp_json_post(&client, &format!("http://{io}/a"), &call)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", &sid)
		.send()
		.await
		.unwrap();
	assert!(read_response_message(denied).await.get("error").is_some());

	let cross_backend = mcp_json_post(&client, &format!("http://{io}/b"), &call)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", sid)
		.send()
		.await
		.unwrap();
	assert_eq!(cross_backend.status(), reqwest::StatusCode::NOT_FOUND);
	assert_eq!(sensitive.init_count().await, 1);
	assert_eq!(public.init_count().await, 0);
}

#[tokio::test]
async fn stateful_session_reuse_applies_route_guardrails() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{closure_mock, pass_response, reject_request};

	// A session opened on an unguarded route must not skip the guardrails of
	// another route to the same MCP backend.
	let extmcp_mock = closure_mock(
		|_| reject_request(Code::PermissionDenied, "denied by route b"),
		|_| pass_response(),
	)
	.spawn()
	.await;
	let mock = mock_streamable_http_server(true).await;
	let backend = strng::format!("/{}", mock.addr);

	let mut route_a = basic_named_route(backend.clone());
	route_a.key = "route-a".into();
	route_a.name.name = "route-a".into();
	route_a.matches[0].path = crate::types::agent::PathMatch::Exact("/a".into());
	let mut route_b = basic_named_route(backend);
	route_b.key = "route-b".into();
	route_b.name.name = "route-b".into();
	route_b.matches[0].path = crate::types::agent::PathMatch::Exact("/b".into());
	route_b.backends[0].inline_policies = vec![guardrails_test_support::policy(extmcp_mock.address)];

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(route_a)
		.with_route(route_b);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "scope-test", "version": "0"}
		}
	});
	let response = mcp_json_post(&client, &format!("http://{io}/a"), &initialize)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let sid = response.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_owned();

	let call = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "tools/call",
		"params": {"name": "echo", "arguments": {"hi": "world"}}
	});
	let reused = mcp_json_post(&client, &format!("http://{io}/b"), &call)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", sid)
		.send()
		.await
		.unwrap();
	let msg = read_response_message(reused).await;
	assert_eq!(msg["result"]["isError"], true, "{msg}");
	assert_eq!(msg["result"]["content"][0]["text"], "denied by route b");
}

// `streamable` sessions are rebuilt from the session ID; `sse` sessions are held in memory.
#[rstest::rstest]
#[case::streamable(false)]
#[case::sse(true)]
#[tokio::test]
async fn stateful_session_reuse_applies_route_backend_policies(#[case] legacy_sse: bool) {
	let mock = if legacy_sse {
		mock_sse_server().await
	} else {
		mock_streamable_http_server(true).await
	};
	let backend = strng::format!("/{}", mock.addr);
	let deny_all = crate::types::agent::Authorization(Arc::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())],
		vec![],
	))));

	let mut route_a = basic_named_route(backend.clone());
	route_a.key = "route-a".into();
	route_a.name.name = "route-a".into();
	route_a.matches[0].path = crate::types::agent::PathMatch::Exact("/a".into());
	let mut route_b = basic_named_route(backend);
	route_b.key = "route-b".into();
	route_b.name.name = "route-b".into();
	route_b.matches[0].path = crate::types::agent::PathMatch::Exact("/b".into());
	route_b.backends[0].inline_policies = vec![BackendTrafficPolicy::Authorization(deny_all)];

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, legacy_sse)
		.with_bind(simple_bind())
		.with_route(route_a)
		.with_route(route_b);
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "scope-test", "version": "0"}
		}
	});
	let response = mcp_json_post(&client, &format!("http://{io}/a"), &initialize)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let sid = response.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_owned();

	let list = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
	let send = |path: &str| {
		mcp_json_post(&client, &format!("http://{io}{path}"), &list)
			.header("mcp-protocol-version", "2025-06-18")
			.header("mcp-session-id", &sid)
			.send()
	};
	let allowed = read_response_message(send("/a").await.unwrap()).await;
	assert!(allowed.get("result").is_some(), "{allowed}");

	// A backend authorization deny is a policy decision, not a gateway fault.
	let reused = send("/b").await.unwrap();
	assert_eq!(reused.status(), reqwest::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn persisted_stateful_session_cannot_cross_mcp_backends() {
	let a = mock_streamable_http_server(true).await;
	let (b, b_requests) = mock_streamable_http_server_with_capture(true).await;
	let make_gateway = || {
		let mut route_a = basic_named_route(strng::format!("/{}", a.addr));
		route_a.key = "route-a".into();
		route_a.name.name = "route-a".into();
		route_a.matches[0].path = crate::types::agent::PathMatch::Exact("/a".into());
		let mut route_b = basic_named_route(strng::format!("/{}", b.addr));
		route_b.key = "route-b".into();
		route_b.name.name = "route-b".into();
		route_b.matches[0].path = crate::types::agent::PathMatch::Exact("/b".into());
		let mut config = crate::config::parse_config("{}".to_string(), None).unwrap();
		config.session_encoder = http::sessionpersistence::Encoder::aes(
			"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
		)
		.unwrap();
		setup_proxy_test_with_config(config)
			.with_mcp_backend(a.addr, true, false)
			.with_mcp_backend(b.addr, true, false)
			.with_bind(simple_bind())
			.with_route(route_a)
			.with_route(route_b)
	};
	let client = reqwest::Client::new();

	let first = make_gateway();
	let first_io = first.serve_real_listener(BIND_KEY).await;
	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "scope-test", "version": "0"}
		}
	});
	let response = mcp_json_post(&client, &format!("http://{first_io}/a"), &initialize)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let sid = response.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_owned();

	// A fresh gateway has no in-memory session, so it resumes from the token.
	let restarted = make_gateway();
	let restarted_io = restarted.serve_real_listener(BIND_KEY).await;
	let list = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
	let crossed = mcp_json_post(&client, &format!("http://{restarted_io}/b"), &list)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", sid.clone())
		.send()
		.await
		.unwrap();
	assert_eq!(crossed.status(), reqwest::StatusCode::NOT_FOUND);
	assert!(b_requests.lock().unwrap().is_empty());

	let own = mcp_json_post(&client, &format!("http://{restarted_io}/a"), &list)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", sid)
		.send()
		.await
		.unwrap();
	assert_eq!(own.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn stateful_session_is_bound_to_user() {
	let mock = mock_streamable_http_server(true).await;
	let mut config = crate::config::parse_config(
		r#"{"config": {"standardAttributes": {"user": "request.headers['x-user']"}}}"#.to_string(),
		None,
	)
	.unwrap();
	config.session_encoder = http::sessionpersistence::Encoder::aes(
		"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
	)
	.unwrap();
	let t = setup_proxy_test_with_config(config)
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");

	let initialize = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "initialize",
		"params": {
			"protocolVersion": "2025-06-18",
			"capabilities": {},
			"clientInfo": {"name": "test", "version": "0"}
		}
	});
	let response = mcp_json_post(&client, &url, &initialize)
		.header("x-user", "alice")
		.send()
		.await
		.unwrap();
	let sid = response.headers()["mcp-session-id"].clone();

	let list = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
	for (user, status) in [
		("bob", reqwest::StatusCode::NOT_FOUND),
		("", reqwest::StatusCode::NOT_FOUND),
		("alice", reqwest::StatusCode::OK),
	] {
		let response = mcp_json_post(&client, &url, &list)
			.header("mcp-session-id", &sid)
			.header("x-user", user)
			.send()
			.await
			.unwrap();
		assert_eq!(response.status(), status, "user {user:?}");
	}
}

/// Test that getting a prompt denied by MCP authorization policy returns proper JSON-RPC error
/// with INVALID_PARAMS error code (-32602) and message "unknown resource"
#[tokio::test]
async fn authorization_denied_returns_unknown_prompt_error() {
	let mock = mock_streamable_http_server(true).await;

	// Create an MCP authorization policy that denies all prompts
	let deny_all_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],                                                       // no allow rules
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())], // deny all
		vec![],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_all_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	// Attempt to get a prompt - should fail with "Unknown prompt" error
	let result = client
		.get_prompt(rmcp::model::GetPromptRequestParams::new("example_prompt"))
		.await;

	// The call should fail
	assert!(
		result.is_err(),
		"Expected get_prompt call to fail due to authorization denial"
	);

	let err = result.unwrap_err();

	// Verify error code is INVALID_PARAMS (-32602) and message format
	match &err {
		rmcp::ServiceError::McpError(mcp_error) => {
			assert_eq!(
				mcp_error.code.0, -32602,
				"Expected INVALID_PARAMS error code (-32602), got: {}",
				mcp_error.code.0
			);
			assert_eq!(
				mcp_error.message.as_ref(),
				"unknown resource",
				"Expected error message 'unknown resource', got: {}",
				mcp_error.message
			);
		},
		other => panic!("Expected ServiceError::McpError, got: {:?}", other),
	}
}

/// Test that a policy keyed on mcp.methodName sees the right method for each
/// call site: prompts/list is allowed, prompts/get is denied.
#[tokio::test]
async fn authorization_by_method_name_allows_prompts_list_denies_prompts_get() {
	let mock = mock_streamable_http_server(true).await;

	let list_only_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.methodName == "prompts/list""#).unwrap(),
		)],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(list_only_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	let prompts = client
		.list_prompts(None)
		.await
		.expect("prompts/list should be allowed");
	assert!(
		prompts.prompts.iter().any(|p| p.name == "example_prompt"),
		"expected example_prompt to be listed, got: {:?}",
		prompts.prompts
	);

	let result = client
		.get_prompt(rmcp::model::GetPromptRequestParams::new("example_prompt"))
		.await;
	assert!(
		result.is_err(),
		"expected prompts/get to be denied for a prompts/list-only policy"
	);
}

/// Test that reading a resource denied by MCP authorization policy returns proper JSON-RPC error
/// with INVALID_PARAMS error code (-32602) and message "unknown resource"
#[tokio::test]
async fn authorization_denied_returns_unknown_resource_error() {
	let mock = mock_streamable_http_server(true).await;

	// Create an MCP authorization policy that denies all resources
	let deny_all_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],                                                       // no allow rules
		vec![Arc::new(cel::Expression::new_strict("true").unwrap())], // deny all
		vec![],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_all_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	// Attempt to read a resource - should fail with "Unknown resource" error
	let result = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"memo://insights",
		))
		.await;

	// The call should fail
	assert!(
		result.is_err(),
		"Expected read_resource call to fail due to authorization denial"
	);

	let err = result.unwrap_err();

	// Verify error code is INVALID_PARAMS (-32602) and message format
	match &err {
		rmcp::ServiceError::McpError(mcp_error) => {
			assert_eq!(
				mcp_error.code.0, -32602,
				"Expected INVALID_PARAMS error code (-32602), got: {}",
				mcp_error.code.0
			);
			assert_eq!(
				mcp_error.message.as_ref(),
				"unknown resource",
				"Expected error message 'unknown resource', got: {}",
				mcp_error.message
			);
		},
		other => panic!("Expected ServiceError::McpError, got: {:?}", other),
	}
}

/// Test that a policy keyed on mcp.methodName sees the right method for each
/// call site: resources/list is allowed, resources/read is denied.
#[tokio::test]
async fn authorization_by_method_name_allows_resources_list_denies_resources_read() {
	let mock = mock_streamable_http_server(true).await;

	let list_only_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.methodName == "resources/list""#).unwrap(),
		)],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(list_only_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	let resources = client
		.list_resources(None)
		.await
		.expect("resources/list should be allowed");
	assert!(
		resources
			.resources
			.iter()
			.any(|r| r.uri == "memo://insights"),
		"expected memo://insights to be listed, got: {:?}",
		resources.resources
	);

	let result = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"memo://insights",
		))
		.await;
	assert!(
		result.is_err(),
		"expected resources/read to be denied for a resources/list-only policy"
	);
}

#[tokio::test]
#[allow(deprecated)] // Intentionally exercises the legacy resources/subscribe protocol.
async fn resource_subscribe_and_unsubscribe_forward_to_single_backend() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = mcp_streamable_client(io).await;

	client
		.subscribe(rmcp::model::SubscribeRequestParams::new("memo://insights"))
		.await
		.unwrap();
	client
		.unsubscribe(rmcp::model::UnsubscribeRequestParams::new(
			"memo://insights",
		))
		.await
		.unwrap();
}

#[tokio::test]
#[allow(deprecated)] // Intentionally exercises the legacy resources/subscribe protocol.
async fn multiplex_resource_subscribe_and_unsubscribe_route_to_target() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	client
		.subscribe(rmcp::model::SubscribeRequestParams::new(
			"a+memo://insights",
		))
		.await
		.unwrap();
	client
		.unsubscribe(rmcp::model::UnsubscribeRequestParams::new(
			"a+memo://insights",
		))
		.await
		.unwrap();

	assert!(
		client
			.subscribe(rmcp::model::SubscribeRequestParams::new("memo://insights"))
			.await
			.is_err(),
		"expected unprefixed multiplex resource subscribe to fail"
	);
}

#[tokio::test]
#[allow(deprecated)] // Intentionally exercises the legacy resources/subscribe protocol.
async fn multiplex_resource_updated_notification_is_prefixed() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let (client, updated_uri, notify) = mcp_streamable_client_capture_resource_updates(io).await;

	client
		.subscribe(rmcp::model::SubscribeRequestParams::new(
			"a+memo://insights",
		))
		.await
		.unwrap();
	tokio::time::timeout(std::time::Duration::from_secs(5), notify.notified())
		.await
		.unwrap();

	assert_eq!(
		updated_uri.lock().await.as_deref(),
		Some("a+memo://insights")
	);
}

#[tokio::test]
#[allow(deprecated)] // Intentionally exercises the legacy resources/subscribe protocol.
async fn single_resource_updated_notification_is_not_prefixed() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let (client, updated_uri, notify) = mcp_streamable_client_capture_resource_updates(io).await;

	client
		.subscribe(rmcp::model::SubscribeRequestParams::new("memo://insights"))
		.await
		.unwrap();
	tokio::time::timeout(std::time::Duration::from_secs(5), notify.notified())
		.await
		.unwrap();

	assert_eq!(updated_uri.lock().await.as_deref(), Some("memo://insights"));
}

/// Test that a deny policy targeting a specific tool filters only that tool from list_tools,
/// while leaving all other tools accessible.
#[tokio::test]
async fn authorization_deny_specific_tool_filters_only_that_tool() {
	let mock = mock_streamable_http_server(true).await;

	// Create a deny policy that only denies the "echo" tool
	let deny_echo_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.tool.name == "echo""#).unwrap(),
		)],
		vec![],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_echo_policy)],
	)
	.await;

	let client = mcp_streamable_client(io).await;

	// List tools - "echo" should be filtered out, all others should remain
	let tools = client.list_tools(None).await.unwrap();
	let tool_names: Vec<String> = tools
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.collect();

	// The mock server has: increment, decrement, get_value, say_hello, echo, sum, echo_http
	// After denying "echo", we should have all except "echo"
	assert!(
		!tool_names.contains(&"echo".to_string()),
		"echo should be denied but was found in tools: {:?}",
		tool_names
	);
	assert!(
		tool_names.contains(&"increment".to_string()),
		"increment should be allowed but was not found in tools: {:?}",
		tool_names
	);
	assert!(
		tool_names.contains(&"decrement".to_string()),
		"decrement should be allowed but was not found in tools: {:?}",
		tool_names
	);
	assert!(
		tool_names.len() >= 5,
		"Expected at least 5 tools after denying 1, got {}: {:?}",
		tool_names.len(),
		tool_names
	);
}

#[tokio::test]
async fn resource_scoped_listen_preserves_global_filters_for_other_backends() {
	use wiremock::{Mock, ResponseTemplate};

	let owner = wiremock::MockServer::start().await;
	let other = wiremock::MockServer::start().await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(
			"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{\"notifications\":{\"resourceSubscriptions\":[\"https://example.com/a\"],\"toolsListChanged\":true}}}\n\n",
			"text/event-stream",
		))
		.mount(&owner)
		.await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(
			"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{\"notifications\":{\"toolsListChanged\":true}}}\n\n",
			"text/event-stream",
		))
		.mount(&other)
		.await;

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![
				("owner", *owner.address(), false),
				("other", *other.address(), false),
			],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let listen = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "subscriptions/listen",
		"params": {
			"_meta": modern_meta(),
			"notifications": {
				"resourceSubscriptions": ["owner+https://example.com/a"],
				"toolsListChanged": true
			}
		}
	});
	let response = mcp_json_post(&client, &url, &listen)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "subscriptions/listen")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let frames = response
		.text()
		.await
		.unwrap()
		.lines()
		.filter_map(|line| line.strip_prefix("data:"))
		.map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).unwrap())
		.collect::<Vec<_>>();
	assert_eq!(
		frames[0]["method"],
		"notifications/subscriptions/acknowledged"
	);
	assert_eq!(
		frames[0]["params"]["notifications"],
		serde_json::json!({
			"resourceSubscriptions": ["owner+https://example.com/a"],
			"toolsListChanged": true
		})
	);
	assert!(frames[1].get("error").is_some());

	let owner_requests = owner.received_requests().await.unwrap();
	let owner_listen = owner_requests
		.iter()
		.map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).unwrap())
		.find(|request| request["method"] == "subscriptions/listen")
		.expect("resource owner should receive the listen request");
	assert_eq!(
		owner_listen["params"]["notifications"],
		serde_json::json!({
			"resourceSubscriptions": ["https://example.com/a"],
			"toolsListChanged": true
		})
	);

	let other_requests = other.received_requests().await.unwrap();
	let other_listen = other_requests
		.iter()
		.map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).unwrap())
		.find(|request| request["method"] == "subscriptions/listen")
		.expect("global filters should fan out to non-resource backends");
	assert_eq!(
		other_listen["params"]["notifications"],
		serde_json::json!({"toolsListChanged": true})
	);
}

#[tokio::test]
async fn listen_resource_subscriptions_span_multiple_upstreams() {
	use wiremock::{Mock, ResponseTemplate};

	// `a` accepts its one URI; `b` accepts only b1 of its two. The downstream ack must
	// combine per-owner accepted URIs in client form, and each upstream must receive
	// only the URIs it owns.
	let a = wiremock::MockServer::start().await;
	let b = wiremock::MockServer::start().await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(
			"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{\"notifications\":{\"resourceSubscriptions\":[\"https://example.com/a\"]}}}\n\n",
			"text/event-stream",
		))
		.mount(&a)
		.await;
	Mock::given(wiremock::matchers::method("POST"))
		.respond_with(ResponseTemplate::new(200).set_body_raw(
			"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{\"notifications\":{\"resourceSubscriptions\":[\"https://example.com/b1\"]}}}\n\n",
			"text/event-stream",
		))
		.mount(&b)
		.await;

	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", *a.address(), false), ("b", *b.address(), false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let listen = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 2,
		"method": "subscriptions/listen",
		"params": {
			"_meta": modern_meta(),
			"notifications": {
				"resourceSubscriptions": [
					"a+https://example.com/a",
					"b+https://example.com/b1",
					"b+https://example.com/b2"
				]
			}
		}
	});
	let response = mcp_json_post(&client, &url, &listen)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "subscriptions/listen")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let frames = response
		.text()
		.await
		.unwrap()
		.lines()
		.filter_map(|line| line.strip_prefix("data:"))
		.map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).unwrap())
		.collect::<Vec<_>>();
	assert_eq!(
		frames[0]["method"],
		"notifications/subscriptions/acknowledged"
	);
	assert_eq!(
		frames[0]["params"]["notifications"],
		serde_json::json!({
			"resourceSubscriptions": ["a+https://example.com/a", "b+https://example.com/b1"]
		})
	);

	for (server, expected) in [
		(&a, serde_json::json!(["https://example.com/a"])),
		(
			&b,
			serde_json::json!(["https://example.com/b1", "https://example.com/b2"]),
		),
	] {
		let listen_request = server
			.received_requests()
			.await
			.unwrap()
			.iter()
			.map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).unwrap())
			.find(|request| request["method"] == "subscriptions/listen")
			.expect("each owner should receive a listen request");
		assert_eq!(
			listen_request["params"]["notifications"],
			serde_json::json!({ "resourceSubscriptions": expected })
		);
	}
}

/// Test that a deny policy using request.headers correctly filters tools per-agent.
/// This exercises the router.rs fix that registers authorization policies on the log's
/// CEL context so the request snapshot includes headers needed by CEL expressions.
#[tokio::test]
async fn authorization_deny_with_request_header_filters_per_agent() {
	use std::collections::HashMap;

	use ::http::{HeaderName, HeaderValue};
	use rmcp::ServiceExt;
	use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
	use rmcp::transport::StreamableHttpClientTransport;
	use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

	let mock = mock_streamable_http_server(true).await;

	// Deny "echo" only when request header x-agent-name == "agent-one"
	let deny_policy = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(
				r#"mcp.tool.name == "echo" && request.headers["x-agent-name"] == "agent-one""#,
			)
			.unwrap(),
		)],
		vec![],
	)));

	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![BackendTrafficPolicy::McpAuthorization(deny_policy)],
	)
	.await;

	// Helper to create a client with custom headers
	let make_client = |addr: SocketAddr, agent_name: &'static str| async move {
		let mut headers = HashMap::new();
		headers.insert(
			HeaderName::from_static("x-agent-name"),
			HeaderValue::from_static(agent_name),
		);
		let config = StreamableHttpClientTransportConfig::with_uri(format!("http://{addr}/mcp"))
			.custom_headers(headers);
		let transport = StreamableHttpClientTransport::from_config(config);
		let client_info = ClientConfig::new(
			ClientCapabilities::default(),
			Implementation::new(format!("test-{agent_name}"), "0.0.1"),
		)
		.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
		client_info
			.serve(transport)
			.await
			.expect("client should connect")
	};

	// Agent-one: "echo" should be denied
	let client1 = make_client(io, "agent-one").await;
	let tools1: Vec<String> = client1
		.list_tools(None)
		.await
		.unwrap()
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.collect();

	assert!(
		!tools1.contains(&"echo".to_string()),
		"agent-one should NOT see 'echo' but tools were: {:?}",
		tools1
	);
	assert!(
		tools1.contains(&"increment".to_string()),
		"agent-one should still see 'increment' but tools were: {:?}",
		tools1
	);

	// Agent-two: "echo" should be allowed (header doesn't match deny rule)
	let client2 = make_client(io, "agent-two").await;
	let tools2: Vec<String> = client2
		.list_tools(None)
		.await
		.unwrap()
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.collect();

	assert!(
		tools2.contains(&"echo".to_string()),
		"agent-two SHOULD see 'echo' but tools were: {:?}",
		tools2
	);
	assert!(
		tools2.contains(&"increment".to_string()),
		"agent-two should still see 'increment' but tools were: {:?}",
		tools2
	);
}

#[tokio::test]
async fn mcp_authentication_early_response_transformation_has_request_context() {
	let mock = mock_streamable_http_server(true).await;
	let authn = crate::types::agent::McpAuthentication {
		issuer: "https://issuer.example.com".to_string(),
		audiences: vec!["mcp".to_string()],
		provider: None,
		resource_metadata: crate::types::agent::ResourceMetadata {
			extra: Default::default(),
		},
		jwt_validator: Arc::new(crate::http::jwt::Jwt::from_providers(
			vec![],
			crate::http::jwt::Mode::Strict,
			crate::http::auth::AuthorizationLocation::bearer_header(),
			false,
		)),
		mode: crate::types::agent::McpAuthenticationMode::Strict,
		client_id: None,
		client_secret: None,
	};

	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(
			mock.addr,
			true,
			false,
			vec![BackendTrafficPolicy::McpAuthentication(authn)],
		)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));

	t.attach_route_policy(serde_json::json!({
		"transformations": {
			"response": {
				"set": {
					"x-request-id-from-cel": "request.headers[\"x-regression-id\"]",
					"x-request-path-from-cel": "request.path"
				}
			}
		}
	}))
	.await;

	let io = t.serve_real_listener(BIND_KEY).await;
	let resp = reqwest::Client::new()
		.get(format!(
			"http://{io}/.well-known/oauth-protected-resource/mcp"
		))
		.header("x-regression-id", "mcp-authn-snapshot")
		.send()
		.await
		.expect("metadata request should complete");

	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	assert_eq!(
		resp
			.headers()
			.get("x-request-id-from-cel")
			.and_then(|v| v.to_str().ok()),
		Some("mcp-authn-snapshot")
	);
	assert_eq!(
		resp
			.headers()
			.get("x-request-path-from-cel")
			.and_then(|v| v.to_str().ok()),
		Some("/.well-known/oauth-protected-resource/mcp")
	);
}

#[rstest::rstest]
#[case::preserved(McpAuthenticationMode::Strict, true, &["gateway", "mcp"], reqwest::StatusCode::OK)]
#[case::wrong_audience(McpAuthenticationMode::Strict, true, &["gateway"], reqwest::StatusCode::UNAUTHORIZED)]
#[case::stripped(McpAuthenticationMode::Strict, false, &["gateway", "mcp"], reqwest::StatusCode::UNAUTHORIZED)]
#[case::permissive_stripped(McpAuthenticationMode::Permissive, false, &["gateway", "mcp"], reqwest::StatusCode::OK)]
#[tokio::test]
async fn mcp_authentication_after_route_jwt(
	#[case] mode: McpAuthenticationMode,
	#[case] preserve_token: bool,
	#[case] audiences: &[&str],
	#[case] expected_status: reqwest::StatusCode,
) {
	use crate::http::jwt::tests::build_signed_token_with_payload;

	let (jwks, authn) = mcp_jwt_authentication(mode);
	let exp = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap()
		.as_secs()
		+ 600;
	let token = build_signed_token_with_payload(
		MCP_JWT_KID,
		serde_json::json!({ "iss": MCP_JWT_ISSUER, "aud": audiences, "exp": exp }),
	);
	let mock = mock_streamable_http_server(true).await;

	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(
			mock.addr,
			true,
			false,
			vec![BackendTrafficPolicy::McpAuthentication(authn)],
		)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	t.attach_route_policy(serde_json::json!({
		"jwtAuth": {
			"issuer": MCP_JWT_ISSUER,
			"audiences": ["gateway"],
			"jwks": jwks.to_string(),
			"preserveToken": preserve_token,
		}
	}))
	.await;
	let io = t.serve_real_listener(BIND_KEY).await;
	let response = reqwest::Client::new()
		.post(format!("http://{io}/mcp"))
		.bearer_auth(token)
		.header("accept", "application/json, text/event-stream")
		.json(&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "initialize",
			"params": {
				"protocolVersion": "2025-03-26",
				"capabilities": {},
				"clientInfo": {"name": "t", "version": "1"}
			}
		}))
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), expected_status);
	if expected_status == reqwest::StatusCode::UNAUTHORIZED && preserve_token {
		let challenge = response.headers()[http::header::WWW_AUTHENTICATE]
			.to_str()
			.unwrap();
		assert!(challenge.contains("resource_metadata="));
		assert!(challenge.contains("error=\"invalid_token\""));
	}
}

#[rstest::rstest]
#[case::backend(ExpiredExchangeCase::Backend)]
#[case::target(ExpiredExchangeCase::Target)]
#[case::prefixed(ExpiredExchangeCase::Prefixed)]
#[case::list(ExpiredExchangeCase::List)]
#[case::unprefixed(ExpiredExchangeCase::Unprefixed)]
#[case::stripped(ExpiredExchangeCase::Stripped)]
#[case::route(ExpiredExchangeCase::Route)]
#[tokio::test]
async fn expired_exchange_subject_is_rejected(#[case] scenario: ExpiredExchangeCase) {
	use crate::http::jwt::tests::build_signed_token_with_payload;
	use crate::types::agent::{Backend, BackendTarget, BackendWithPolicies, ResourceName};

	let mode = if scenario == ExpiredExchangeCase::Stripped {
		McpAuthenticationMode::Permissive
	} else {
		McpAuthenticationMode::Strict
	};
	let preserve_token = scenario != ExpiredExchangeCase::Stripped;
	let audiences = &["gateway", "mcp"];
	let target_policy = scenario != ExpiredExchangeCase::Backend;
	let multiplexed = matches!(
		scenario,
		ExpiredExchangeCase::Prefixed | ExpiredExchangeCase::List | ExpiredExchangeCase::Unprefixed
	);
	let (jwks, authn) = mcp_jwt_authentication(mode);
	let exp = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap()
		.as_secs()
		+ 600;
	let token = build_signed_token_with_payload(
		MCP_JWT_KID,
		serde_json::json!({ "iss": MCP_JWT_ISSUER, "aud": audiences, "exp": exp }),
	);
	let mock = mock_streamable_http_server(true).await;

	let token_endpoint = wiremock::MockServer::start().await;
	wiremock::Mock::given(wiremock::matchers::method("POST"))
		.and(wiremock::matchers::path("/token"))
		.respond_with(
			wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
				"access_token": "upstream-token", "token_type": "Bearer", "expires_in": 3600,
			})),
		)
		.mount(&token_endpoint)
		.await;
	let exchange = serde_json::from_value(serde_json::json!({
		"host": token_endpoint.address().to_string(), "path": "/token",
		"subjectToken": {"source": {"expression": "jwt.rawToken.unredacted()"}},
		"cache": {"maxEntries": 0},
	}))
	.unwrap();
	let exchange_policy =
		BackendTrafficPolicy::backend_auth(BackendAuthKind::OAuthTokenExchange(Box::new(exchange)));
	let route_authentication = scenario == ExpiredExchangeCase::Route;
	let mut policies = if route_authentication {
		vec![]
	} else {
		vec![BackendTrafficPolicy::McpAuthentication(authn.clone())]
	};
	let target_policies = if target_policy {
		vec![exchange_policy]
	} else {
		policies.push(exchange_policy);
		vec![]
	};
	let plain = mock_paging_streamable_http_server().await;
	let mut t = if multiplexed {
		let mut t = setup_proxy_test("{}")
			.unwrap()
			.with_multiplex_mcp_backend_failure_mode(
				"mcp",
				vec![
					("exchanging", mock.addr, false),
					("plain", plain.addr, false),
				],
				true,
				FailureMode::FailOpen,
			)
			.with_route(basic_named_route(strng::new("/mcp")));
		for policy in policies {
			t.with_policy(TargetedPolicy {
				key: "test/authentication".into(),
				name: None,
				creation_timestamp: 0,
				target: PolicyTarget::Backend(BackendTarget::Backend {
					name: "mcp".into(),
					namespace: Default::default(),
					section: None,
					kind: None,
				}),
				inheritance: Default::default(),
				policy: policy.into(),
			});
		}
		if scenario == ExpiredExchangeCase::Unprefixed {
			let inputs = t.inputs();
			let mut backend = inputs
				.stores
				.read_binds()
				.backend(&"/mcp".into())
				.unwrap()
				.as_ref()
				.clone();
			let Backend::MCP(_, ref mut mcp) = backend.backend else {
				panic!("expected MCP backend");
			};
			mcp.prefix_mode = crate::types::agent::McpPrefixMode::Never;
			inputs
				.stores
				.binds
				.write()
				.insert_backend(backend.backend.name(), backend);
		}
		let backend = Backend::Opaque(
			ResourceName::new(strng::format!("basic-{}", mock.addr), "".into()),
			crate::types::agent::Target::Address(mock.addr),
		);
		t.inputs().stores.binds.write().insert_backend(
			backend.name(),
			BackendWithPolicies {
				backend,
				inline_policies: target_policies,
			},
		);
		t
	} else {
		setup_proxy_test("{}")
			.unwrap()
			.with_mcp_backend_and_target_policies(
				mock.addr,
				true,
				false,
				policies,
				target_policies,
				false,
			)
			.with_route(basic_route(mock.addr))
	}
	.with_bind(simple_bind());
	if route_authentication {
		t.with_policy(TargetedPolicy {
			key: "test/route-authentication".into(),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Route(crate::types::agent::RouteName {
				name: "route".into(),
				namespace: "".into(),
				rule_name: None,
				kind: None,
			}),
			inheritance: Default::default(),
			policy: (
				crate::types::agent::TrafficPolicy::JwtAuth(crate::store::RequestPolicy::single(
					crate::types::agent::JwtAuthentication {
						jwt: authn.jwt_validator.as_ref().clone(),
						mcp: Some(authn),
					},
				)),
				crate::types::agent::PolicyPhase::Route,
			)
				.into(),
		});
	} else {
		t.attach_route_policy(serde_json::json!({
			"jwtAuth": {
				"issuer": MCP_JWT_ISSUER,
				"audiences": ["gateway"],
				"jwks": jwks.to_string(),
				"preserveToken": preserve_token,
			}
		}))
		.await;
	}
	let io = t.serve_real_listener(BIND_KEY).await;
	let response = reqwest::Client::new()
		.post(format!("http://{io}/gateway-mcp"))
		.bearer_auth(&token)
		.header("accept", "application/json, text/event-stream")
		.json(&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "initialize",
			"params": {
				"protocolVersion": "2025-03-26",
				"capabilities": {},
				"clientInfo": {"name": "t", "version": "1"}
			}
		}))
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let session_id = response.headers()["mcp-session-id"]
		.to_str()
		.unwrap()
		.to_owned();
	response.bytes().await.unwrap();
	let expired = build_signed_token_with_payload(
		MCP_JWT_KID,
		serde_json::json!({
			"iss": MCP_JWT_ISSUER, "aud": audiences,
			"exp": jsonwebtoken::get_current_timestamp() - 30,
		}),
	);
	let client = reqwest::Client::new();
	let url = format!("http://{io}/gateway-mcp");
	let tool_name = if multiplexed && scenario != ExpiredExchangeCase::Unprefixed {
		"exchanging_echo"
	} else {
		"echo"
	};
	let call = if scenario == ExpiredExchangeCase::List {
		serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
	} else {
		serde_json::json!({"jsonrpc": "2.0", "id": 2,
			"method": "tools/call", "params": {"name": tool_name, "arguments": {}}})
	};
	let calls_before_expiry = token_endpoint.received_requests().await.unwrap().len();
	let denied = mcp_json_post(&client, &url, &call)
		.bearer_auth(&expired)
		.header("mcp-session-id", &session_id)
		.header("mcp-protocol-version", "2025-03-26")
		.send()
		.await
		.unwrap();
	assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
	let challenge = denied.headers()[http::header::WWW_AUTHENTICATE]
		.to_str()
		.unwrap();
	assert!(challenge.contains(&format!(
		"resource_metadata=\"http://{io}/.well-known/oauth-protected-resource/gateway-mcp\""
	)));
	assert!(challenge.contains("error=\"invalid_token\""));
	assert_eq!(
		denied.json::<serde_json::Value>().await.unwrap()["error"],
		"invalid_token"
	);
	assert_eq!(
		token_endpoint.received_requests().await.unwrap().len(),
		calls_before_expiry
	);

	if multiplexed && scenario != ExpiredExchangeCase::Unprefixed {
		let plain_call = serde_json::json!({"jsonrpc": "2.0", "id": 3,
			"method": "tools/call", "params": {"name": "plain_paged_echo", "arguments": {}}});
		let response = mcp_json_post(&client, &url, &plain_call)
			.bearer_auth(&expired)
			.header("mcp-session-id", &session_id)
			.header("mcp-protocol-version", "2025-03-26")
			.send()
			.await
			.unwrap();
		assert_eq!(response.status(), reqwest::StatusCode::OK);
		assert!(read_response_message(response).await.get("error").is_none());
	}
	let retry = mcp_json_post(&client, &url, &call)
		.bearer_auth(&token)
		.header("mcp-session-id", &session_id)
		.header("mcp-protocol-version", "2025-03-26")
		.send()
		.await
		.unwrap();
	assert_eq!(retry.status(), reqwest::StatusCode::OK);
	assert!(read_response_message(retry).await.get("error").is_none());
	assert!(token_endpoint.received_requests().await.unwrap().len() > calls_before_expiry);
	assert_eq!(mock.init_count().await, 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpiredExchangeCase {
	Backend,
	Target,
	Prefixed,
	List,
	Unprefixed,
	Stripped,
	Route,
}

const MCP_JWT_KID: &str = "XhO06x8JjWH1wwkWkyeEUxsooGEWoEdidEpwyd_hmuI";
const MCP_JWT_ISSUER: &str = "https://issuer.example.com";

fn mcp_jwt_authentication(
	mode: McpAuthenticationMode,
) -> (serde_json::Value, crate::types::agent::McpAuthentication) {
	let jwks = serde_json::json!({
		"keys": [{
			"use": "sig",
			"kty": "EC",
			"kid": MCP_JWT_KID,
			"crv": "P-256",
			"alg": "ES256",
			"x": "WM7udBHga09KxC5kxq6GhrZ9M3Y8S9ZThq_XxsOcDhk",
			"y": "xc7T4afkXmwjEbJMzQXCdQcU3PZKiLFlHl23GE1z4ug"
		}]
	});
	let provider = crate::http::jwt::Provider::from_jwks(
		serde_json::from_value(jwks.clone()).unwrap(),
		MCP_JWT_ISSUER.to_string(),
		Some(vec!["mcp".to_string()]),
		Default::default(),
	)
	.unwrap();
	let authn = crate::types::agent::McpAuthentication {
		issuer: MCP_JWT_ISSUER.to_string(),
		audiences: vec!["mcp".to_string()],
		provider: None,
		resource_metadata: crate::types::agent::ResourceMetadata {
			extra: Default::default(),
		},
		jwt_validator: Arc::new(crate::http::jwt::Jwt::from_providers(
			vec![provider],
			mode.into(),
			crate::http::auth::AuthorizationLocation::bearer_header(),
			false,
		)),
		mode,
		client_id: None,
		client_secret: None,
	};
	(jwks, authn)
}

async fn standard_assertions(client: RunningService<RoleClient, InitializeRequestParams>) {
	let tools = client.list_tools(None).await.unwrap();
	let t = tools
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.take(2)
		.collect_vec();
	assert_eq!(t, vec!["decrement".to_string(), "echo".to_string()]);
	let ctr = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);
}

async fn standard_sse_assertions(client: LegacyService) {
	let tools = client.list_tools(None).await.unwrap();
	let t = tools
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.take(2)
		.collect_vec();
	assert_eq!(t, vec!["decrement".to_string(), "echo".to_string()]);
	let ctr = client
		.call_tool(legacy_rmcp::model::CallToolRequestParam {
			name: "echo".into(),
			arguments: serde_json::json!({"hi": "world"}).as_object().cloned(),
		})
		.await
		.unwrap();
	assert_eq!(&ctr.content[0].as_text().unwrap().text, r#"{"hi":"world"}"#);
}

fn access_log_payload_policy() -> crate::types::frontend::LoggingPolicy {
	let mut policy: crate::types::frontend::LoggingPolicy =
		serde_json::from_value(serde_json::json!({
			"add": {
				"mcp_trace": "mcp.tool.arguments.traceId",
				"mcp_method_cel": "mcp.methodName",
				"mcp_session_cel": "mcp.sessionId",
				"mcp_tool_name_cel": "mcp.tool.name",
				"mcp_tool_target_cel": "mcp.tool.target",
				"mcp_prompt_name_cel": "mcp.prompt.name",
				"mcp_prompt_target_cel": "mcp.prompt.target",
				"mcp_args_cel": "mcp.tool.arguments",
				"mcp_result_cel": "mcp.tool.result",
				"mcp_error_cel": "mcp.tool.error",
				"proxy_request_processing_duration_cel": "proxy.requestProcessingDuration",
				"proxy_upstream_duration_cel": "proxy.upstreamDuration",
				"proxy_response_processing_duration_cel": "proxy.responseProcessingDuration"
			}
		}))
		.unwrap();
	policy.init_access_log_policy();
	policy
}

async fn setup_access_log_mcp_proxy(mock: &MockServer) -> (TestBind, SocketAddr) {
	let (mut t, io) = setup_proxy(mock, true, false).await;
	let listener_name = t
		.pi
		.stores
		.read_binds()
		.bind(&BIND_KEY)
		.unwrap()
		.listeners
		.iter()
		.next()
		.unwrap()
		.name
		.clone();
	t.with_policy(TargetedPolicy {
		key: "frontend/accessLog".into(),
		name: None,
		target: PolicyTarget::Gateway(listener_name.clone().into()),
		creation_timestamp: 0,
		inheritance: Default::default(),
		policy: FrontendPolicy::AccessLog(access_log_payload_policy()).into(),
	});
	assert!(
		t.pi
			.stores
			.read_binds()
			.listener_frontend_policies(&listener_name, None, None)
			.access_log
			.is_some()
	);
	(t, io)
}

async fn setup_proxy_with_max_buffer_size(
	mock: &MockServer,
	max_buffer_size: usize,
) -> (TestBind, SocketAddr) {
	let (mut t, io) = setup_proxy(mock, true, false).await;
	t.with_policy(TargetedPolicy {
		key: "frontend/http".into(),
		name: None,
		target: PolicyTarget::Gateway(crate::types::agent::ListenerTarget {
			gateway_name: t.pi.cfg.xds.gateway.clone(),
			gateway_namespace: t.pi.cfg.xds.namespace.clone(),
			listener_name: None,
			port: None,
		}),
		creation_timestamp: 0,
		inheritance: Default::default(),
		policy: FrontendPolicy::HTTP(crate::types::frontend::HTTP {
			max_buffer_size: Some(max_buffer_size),
			..Default::default()
		})
		.into(),
	});
	assert_eq!(
		t.pi
			.stores
			.read_binds()
			.frontend_policies(t.pi.cfg.gateway_ref())
			.http
			.and_then(|h| h.max_buffer_size),
		Some(max_buffer_size)
	);
	(t, io)
}

#[tokio::test]
async fn tool_call_exposes_payload_fields_to_access_log_cel() {
	let mock = mock_streamable_http_server(true).await;
	let trace_id = format!("mcp-e2e-{}", uuid::Uuid::new_v4());
	let (_t, io) = setup_access_log_mcp_proxy(&mock).await;
	let client = mcp_streamable_client(io).await;

	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({
					"traceId": trace_id,
					"hi": "world",
				})
				.as_object()
				.cloned()
				.expect("tool arguments should serialize to an object"),
			),
		)
		.await
		.unwrap();
	let direct_result_text = &result.content[0].as_text().unwrap().text;
	let direct_result_json: serde_json::Value =
		serde_json::from_str(direct_result_text).expect("tool result should be valid JSON text");
	assert_eq!(direct_result_json["traceId"], trace_id);
	assert_eq!(direct_result_json["hi"], "world");

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp_trace", &trace_id),
	])
	.await
	.unwrap();

	assert_eq!(
		log.get("mcp_method_cel"),
		Some(&serde_json::json!("tools/call"))
	);
	assert_eq!(
		log.get("mcp_tool_name_cel"),
		Some(&serde_json::json!("echo"))
	);
	assert_eq!(
		log.get("mcp_tool_target_cel"),
		Some(&serde_json::json!("mcp"))
	);
	assert_eq!(log["mcp_args_cel"]["traceId"], trace_id);
	assert_eq!(log["mcp_args_cel"]["hi"], "world");
	assert!(
		log["mcp_session_cel"]
			.as_str()
			.is_some_and(|session_id| !session_id.is_empty())
	);
	assert_eq!(log["mcp_result_cel"]["isError"], false);

	let result_text = log["mcp_result_cel"]["content"][0]["text"]
		.as_str()
		.expect("tool result text should be logged");
	let result_json: serde_json::Value =
		serde_json::from_str(result_text).expect("tool result should be valid JSON text");
	assert_eq!(result_json["traceId"], trace_id);
	assert_eq!(result_json["hi"], "world");
	assert!(log.get("mcp_error_cel").is_none());
	assert_duration_log_field(&log, "proxy_request_processing_duration_cel");
	assert_duration_log_field(&log, "proxy_upstream_duration_cel");
	assert_duration_log_field(&log, "proxy_response_processing_duration_cel");

	assert_eq!(
		log.get("gen_ai.tool.name"),
		Some(&serde_json::json!("echo"))
	);
	assert!(log.get("gen_ai.tool.call.arguments").is_none());
	assert!(log.get("gen_ai.tool.call.result").is_none());
}

fn assert_duration_log_field(log: &serde_json::Value, field: &str) {
	assert!(
		log
			.get(field)
			.and_then(|value| value.as_str())
			.is_some_and(|value| !value.is_empty()),
		"{field} should be present and non-empty"
	);
}

#[tokio::test]
async fn tool_call_error_exposes_error_payload_to_access_log_cel() {
	let mock = mock_streamable_http_server(true).await;
	let trace_id = format!("mcp-e2e-error-{}", uuid::Uuid::new_v4());
	let (_t, io) = setup_access_log_mcp_proxy(&mock).await;
	let client = mcp_streamable_client(io).await;

	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("does_not_exist").with_arguments(
				serde_json::json!({
					"traceId": trace_id,
				})
				.as_object()
				.cloned()
				.expect("tool arguments should serialize to an object"),
			),
		)
		.await
		.unwrap_err();
	match &err {
		rmcp::ServiceError::McpError(mcp_error) => assert_eq!(mcp_error.code.0, -32602),
		other => panic!("Expected ServiceError::McpError, got: {other:?}"),
	}

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp_trace", &trace_id),
	])
	.await
	.unwrap();

	assert_eq!(
		log.get("mcp_method_cel"),
		Some(&serde_json::json!("tools/call"))
	);
	assert_eq!(
		log.get("mcp_tool_name_cel"),
		Some(&serde_json::json!("does_not_exist"))
	);
	assert_eq!(log["mcp_args_cel"]["traceId"], trace_id);
	assert_eq!(log["mcp_error_cel"]["code"], -32602);
	assert_eq!(log["mcp.error.code"], -32602);
	assert_eq!(log["mcp.error.message"], "tool not found");
	assert!(
		log["mcp_error_cel"]["message"]
			.as_str()
			.is_some_and(|message| message.contains("tool"))
	);
	assert!(log.get("mcp_result_cel").is_none());
	assert_eq!(
		log.get("gen_ai.tool.name"),
		Some(&serde_json::json!("does_not_exist"))
	);
	assert!(log.get("gen_ai.tool.call.arguments").is_none());
	assert!(log.get("gen_ai.tool.call.result").is_none());
}

#[tokio::test]
async fn discover_error_is_recorded_in_access_log() {
	let mock = mock_streamable_http_server_without_discover().await;
	let (_t, io) = setup_access_log_mcp_proxy(&mock).await;
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": "discover-log-test",
		"method": "server/discover",
		"params": { "_meta": modern_meta() }
	});
	let response = mcp_json_post(&reqwest::Client::new(), &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "server/discover")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let message = read_response_message(response).await;
	assert_eq!(message["error"]["code"], -32601);

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp.method.name", "server/discover"),
		("mcp.error.message", "server/discover"),
	])
	.await
	.unwrap();
	assert_eq!(log["mcp.error.code"], -32601);
}

#[tokio::test]
async fn legacy_sse_tool_call_exposes_arguments_without_terminal_payloads() {
	let mock = mock_streamable_http_server(true).await;
	let trace_id = format!("mcp-e2e-sse-{}", uuid::Uuid::new_v4());
	let (_t, io) = setup_access_log_mcp_proxy(&mock).await;
	let client = mcp_sse_client(io).await;

	let result = client
		.call_tool(legacy_rmcp::model::CallToolRequestParam {
			name: "echo".into(),
			arguments: serde_json::json!({
				"traceId": trace_id,
				"hi": "world",
			})
			.as_object()
			.cloned(),
		})
		.await
		.unwrap();
	let direct_result_text = &result.content[0].as_text().unwrap().text;
	let direct_result_json: serde_json::Value =
		serde_json::from_str(direct_result_text).expect("tool result should be valid JSON text");
	assert_eq!(direct_result_json["traceId"], trace_id);
	assert_eq!(direct_result_json["hi"], "world");

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp_trace", &trace_id),
	])
	.await
	.unwrap();

	assert_eq!(
		log.get("mcp_method_cel"),
		Some(&serde_json::json!("tools/call"))
	);
	assert_eq!(
		log.get("mcp_tool_name_cel"),
		Some(&serde_json::json!("echo"))
	);
	assert_eq!(log["mcp_args_cel"]["traceId"], trace_id);
	assert_eq!(log["mcp_args_cel"]["hi"], "world");
	assert!(log.get("mcp_result_cel").is_none());
	assert!(log.get("mcp_error_cel").is_none());

	assert_eq!(
		log.get("gen_ai.tool.name"),
		Some(&serde_json::json!("echo"))
	);
	assert!(log.get("gen_ai.tool.call.arguments").is_none());
	assert!(log.get("gen_ai.tool.call.result").is_none());
}

#[tokio::test]
async fn prompt_request_emits_gen_ai_prompt_name() {
	let mock = mock_streamable_http_server(true).await;
	let (_t, io) = setup_access_log_mcp_proxy(&mock).await;
	let client = mcp_streamable_client(io).await;

	let _result = client
		.get_prompt(
			rmcp::model::GetPromptRequestParams::new("example_prompt").with_arguments(
				serde_json::json!({ "message": "hello" })
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.unwrap();

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp_prompt_name_cel", "example_prompt"),
	])
	.await
	.unwrap();

	assert_eq!(
		log.get("mcp_method_cel"),
		Some(&serde_json::json!("prompts/get"))
	);
	assert_eq!(
		log.get("gen_ai.prompt.name"),
		Some(&serde_json::json!("example_prompt"))
	);
	assert!(log.get("gen_ai.tool.name").is_none());
	assert!(log.get("mcp_tool_name_cel").is_none());
}

async fn setup_proxy(
	mock: &MockServer,
	stateful: bool,
	legacy_sse: bool,
) -> (TestBind, SocketAddr) {
	setup_proxy_policies(mock, stateful, legacy_sse, vec![]).await
}

async fn setup_proxy_policies(
	mock: &MockServer,
	stateful: bool,
	legacy_sse: bool,
	policies: Vec<BackendTrafficPolicy>,
) -> (TestBind, SocketAddr) {
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(mock.addr, stateful, legacy_sse, policies)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;
	(t, io)
}

// Like `setup_proxy_policies`, but also attaches `target_policies` to the opaque
// backend behind the MCP target so they run on the upstream leg.
async fn setup_proxy_policies_with_target(
	mock: &MockServer,
	stateful: bool,
	legacy_sse: bool,
	policies: Vec<BackendTrafficPolicy>,
	target_policies: Vec<BackendTrafficPolicy>,
) -> (TestBind, SocketAddr) {
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_and_target_policies(
			mock.addr,
			stateful,
			legacy_sse,
			policies,
			target_policies,
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;
	(t, io)
}

pub async fn mcp_streamable_client(
	s: SocketAddr,
) -> RunningService<RoleClient, InitializeRequestParams> {
	use rmcp::ServiceExt;
	use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
	use rmcp::transport::StreamableHttpClientTransport;
	let transport =
		StreamableHttpClientTransport::<reqwest::Client>::from_uri(format!("http://{s}/mcp"));
	let client_info = ClientConfig::new(
		ClientCapabilities::default(),
		Implementation::new("test client".to_string(), "0.0.1".to_string()),
	)
	.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);

	Box::pin(client_info.serve(transport))
		.await
		.inspect_err(|e| {
			tracing::error!("client error: {:?}", e);
		})
		.unwrap()
}

#[derive(Clone)]
struct ResourceUpdateClient {
	updated_uri: Arc<tokio::sync::Mutex<Option<String>>>,
	notify: Arc<tokio::sync::Notify>,
}

impl rmcp::ClientHandler for ResourceUpdateClient {
	fn get_info(&self) -> rmcp::model::ClientConfig {
		use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};

		ClientConfig::new(
			ClientCapabilities::default(),
			Implementation::new("test client".to_string(), "0.0.1".to_string()),
		)
		.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE)
	}

	async fn on_resource_updated(
		&self,
		params: rmcp::model::ResourceUpdatedNotificationParam,
		_: rmcp::service::NotificationContext<RoleClient>,
	) {
		*self.updated_uri.lock().await = Some(params.uri);
		self.notify.notify_one();
	}
}

async fn mcp_streamable_client_capture_resource_updates(
	s: SocketAddr,
) -> (
	RunningService<RoleClient, ResourceUpdateClient>,
	Arc<tokio::sync::Mutex<Option<String>>>,
	Arc<tokio::sync::Notify>,
) {
	use rmcp::ServiceExt;
	use rmcp::transport::StreamableHttpClientTransport;
	let transport =
		StreamableHttpClientTransport::<reqwest::Client>::from_uri(format!("http://{s}/mcp"));
	let updated_uri = Arc::new(tokio::sync::Mutex::new(None));
	let notify = Arc::new(tokio::sync::Notify::new());
	let client = ResourceUpdateClient {
		updated_uri: updated_uri.clone(),
		notify: notify.clone(),
	};

	(
		Box::pin(client.serve(transport)).await.unwrap(),
		updated_uri,
		notify,
	)
}

type LegacyService = legacy_rmcp::service::RunningService<
	legacy_rmcp::RoleClient,
	legacy_rmcp::model::InitializeRequestParam,
>;

pub async fn mcp_sse_client(s: SocketAddr) -> LegacyService {
	use legacy_rmcp::ServiceExt;
	use legacy_rmcp::model::{ClientCapabilities, ClientInfo, Implementation};
	use legacy_rmcp::transport::SseClientTransport;
	let transport = SseClientTransport::<legacyreqwest::Client>::start(format!("http://{s}/sse"))
		.await
		.unwrap();
	let client_info = ClientInfo {
		protocol_version: Default::default(),
		capabilities: ClientCapabilities::default(),
		client_info: Implementation {
			name: "test client".to_string(),
			version: "0.0.1".to_string(),
			title: None,
			website_url: None,
			icons: None,
		},
	};

	Box::pin(client_info.serve(transport)).await.unwrap()
}

struct MockServer {
	addr: SocketAddr,
	init_counter: std::sync::Arc<tokio::sync::Mutex<i32>>,
	_cancel: tokio::sync::oneshot::Sender<()>,
}

impl MockServer {
	async fn init_count(&self) -> i32 {
		*self.init_counter.lock().await
	}
}

async fn mock_streamable_http_server(stateful: bool) -> MockServer {
	mock_streamable_http_server_inner(stateful, None).await
}

async fn mock_modern_streamable_http_server() -> MockServer {
	mock_modern_streamable_http_server_with_versions(&["2025-06-18", "2026-07-28"]).await
}

async fn mock_streamable_http_server_without_discover() -> MockServer {
	mock_streamable_http_server_with_discover_versions(None, false).await
}

async fn mock_streamable_http_server_rejecting_discover() -> MockServer {
	mock_streamable_http_server_with_discover_versions(None, true).await
}

// Variant of `mock_modern_streamable_http_server` for tests that need custom upstream
// `server/discover` versions.
async fn mock_modern_streamable_http_server_with_versions(versions: &[&str]) -> MockServer {
	mock_streamable_http_server_with_discover_versions(Some(versions), false).await
}

async fn mock_streamable_http_server_with_discover_versions(
	versions: Option<&[&str]>,
	reject_discover: bool,
) -> MockServer {
	agent_core::telemetry::testing::setup_test_logging();
	let (tx, rx) = tokio::sync::oneshot::channel();
	let init_counter = std::sync::Arc::new(tokio::sync::Mutex::new(0_i32));
	let init_counter_clone = init_counter.clone();
	let versions = versions.map(|versions| {
		versions
			.iter()
			.map(|version| version.to_string())
			.collect::<Vec<_>>()
	});
	let router = axum::Router::new().route(
		"/mcp",
		axum::routing::post(move |body: axum::Json<serde_json::Value>| {
			let init_counter = init_counter_clone.clone();
			let versions = versions.clone();
			async move {
				let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
				let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("");
				let result = match method {
					"server/discover" => {
						if reject_discover {
							return Err(http::StatusCode::BAD_REQUEST);
						}
						let Some(versions) = versions else {
							return Ok(axum::Json(serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"error": {
									"code": -32601,
									"message": method
								}
							})));
						};
						serde_json::json!({
							"resultType": "complete",
							"supportedVersions": versions,
							"capabilities": {
								"tools": {}
							},
							"serverInfo": {
								"name": "modern-mock",
								"version": "0.0.1"
							},
							"ttlMs": 0,
							"cacheScope": "private"
						})
					},
					"initialize" => {
						*init_counter.lock().await += 1;
						serde_json::json!({
							"protocolVersion": "2025-06-18",
							"capabilities": {
								"tools": {}
							},
							"serverInfo": {
								"name": "modern-mock",
								"version": "0.0.1"
							}
						})
					},
					"tools/list" => serde_json::json!({
						"resultType": "complete",
						"tools": [{
							"name": "echo",
							"description": "Echo input",
							"inputSchema": {
								"type": "object"
							}
						}]
					}),
					"skills/list" if body["params"]["cursor"] == "page2" => serde_json::json!({
						"skills": [], "resultType": "complete"
					}),
					"skills/get" if body["params"]["uri"] == "skill://code-review/SKILL.md" => {
						skills_result(method)
					},
					"resources/directory/read"
						if body["params"]["uri"] == "skill://code-review/references" =>
					{
						skills_result(method)
					},
					"resources/read" if body["params"]["uri"] == "skill://code-review/SKILL.md" => {
						serde_json::json!({
							"contents": [{"uri": "skill://code-review/SKILL.md", "text": "Skill instructions"}]
						})
					},
					"skills/list" => skills_result(method),
					_ => {
						return Ok(axum::Json(serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"error": {
									"code": -32601,
									"message": method
								}
						})));
					},
				};
				Ok(axum::Json(serde_json::json!({
					"jsonrpc": "2.0",
					"id": id,
					"result": result
				})))
			}
		}),
	);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	MockServer {
		addr,
		init_counter,
		_cancel: tx,
	}
}

type BodyCapture = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

async fn mock_mrtr_streamable_http_server() -> (MockServer, BodyCapture) {
	agent_core::telemetry::testing::setup_test_logging();
	let (tx, rx) = tokio::sync::oneshot::channel();
	let capture: BodyCapture = Default::default();
	let capture_clone = capture.clone();
	let router = axum::Router::new().route(
		"/mcp",
		axum::routing::post(move |body: axum::Json<serde_json::Value>| {
			use axum::response::IntoResponse;
			let capture = capture_clone.clone();
			async move {
				capture.lock().unwrap().push(body.0.clone());
				let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
				let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("");
				let params = body.get("params").cloned().unwrap_or(serde_json::json!({}));
				if method.starts_with("notifications/") {
					return http::StatusCode::ACCEPTED.into_response();
				}
				let result = match method {
					"server/discover" => serde_json::json!({
						"resultType": "complete",
						"supportedVersions": ["2026-07-28"],
						"capabilities": {"tools": {}},
						"serverInfo": {"name": "mrtr-mock", "version": "0.0.1"}
					}),
					"initialize" => serde_json::json!({
						"protocolVersion": "2025-06-18",
						"capabilities": {"tools": {}},
						"serverInfo": {"name": "mrtr-mock", "version": "0.0.1"}
					}),
					"tools/list" => serde_json::json!({
						"resultType": "complete",
						"tools": [
							{"name": "guarded_echo", "description": "Echo after eliciting a pin", "inputSchema": {"type": "object"}}
						]
					}),
					"tools/call" => {
						let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
						let has_elicitation = params
							.pointer("/_meta/io.modelcontextprotocol~1clientCapabilities/elicitation")
							.is_some();
						if name == "direct_elicit" {
							let frame = serde_json::json!({
								"jsonrpc": "2.0",
								"id": "srv-req-1",
								"method": "elicitation/create",
								"params": {
									"mode": "form",
									"message": "Enter the pin",
									"requestedSchema": {"type": "object", "properties": {"pin": {"type": "string"}}, "required": ["pin"]}
								}
							});
							let late_result = serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"result": {
									"resultType": "complete",
									"content": [{"type": "text", "text": "too-late"}],
									"isError": false
								}
							});
							return (
								[(http::header::CONTENT_TYPE.as_str(), "text/event-stream")],
								format!("data: {frame}\n\ndata: {late_result}\n\n"),
							)
								.into_response();
						}
						if let Some(state) = params.get("requestState").and_then(|s| s.as_str()) {
							let pin = params
								.pointer("/inputResponses/pin/content/pin")
								.and_then(|p| p.as_str())
								.unwrap_or("<missing>");
							serde_json::json!({
								"resultType": "complete",
								"content": [{"type": "text", "text": format!("state:{state} pin:{pin}")}],
								"isError": false
							})
						} else if name == "guarded_echo" && has_elicitation {
							serde_json::json!({
								"resultType": "input_required",
								"inputRequests": {
									"pin": {
										"method": "elicitation/create",
										"params": {
											"mode": "form",
											"message": "Enter the pin",
											"requestedSchema": {
												"type": "object",
												"properties": {"pin": {"type": "string"}},
												"required": ["pin"]
											}
										}
									}
								},
								"requestState": "mrtr-state-1"
							})
						} else {
							serde_json::json!({
								"resultType": "complete",
								"content": [{"type": "text", "text": "no-elicitation-capability"}],
								"isError": false
							})
						}
					},
					_ => {
						return axum::Json(serde_json::json!({
							"jsonrpc": "2.0",
							"id": id,
							"error": {"code": -32601, "message": method}
						}))
						.into_response();
					},
				};
				axum::Json(serde_json::json!({
					"jsonrpc": "2.0",
					"id": id,
					"result": result
				}))
				.into_response()
			}
		}),
	);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	(
		MockServer {
			addr,
			init_counter: std::sync::Arc::new(tokio::sync::Mutex::new(0)),
			_cancel: tx,
		},
		capture,
	)
}

// SEP-2663 mock: `slow_job` returns a task for id "task-abc"; cancel flips it to "cancelled".
async fn mock_task_streamable_http_server() -> MockServer {
	agent_core::telemetry::testing::setup_test_logging();
	let (tx, rx) = tokio::sync::oneshot::channel();
	let cancelled = std::sync::Arc::new(std::sync::Mutex::new(false));
	let router = axum::Router::new().route(
		"/mcp",
		axum::routing::post(move |body: axum::Json<serde_json::Value>| {
			let cancelled = cancelled.clone();
			async move {
				let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
				let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("");
				let params = body.get("params").cloned().unwrap_or(serde_json::json!({}));
				let result = match method {
					"server/discover" => serde_json::json!({
						"resultType": "complete",
						"supportedVersions": ["2026-07-28"],
						"capabilities": {
							"tools": {},
							"extensions": {"io.modelcontextprotocol/tasks": {}}
						},
						"serverInfo": {"name": "task-mock", "version": "0.0.1"}
					}),
					"tools/list" => serde_json::json!({
						"resultType": "complete",
						"tools": [
							{"name": "slow_job", "description": "A slow job", "inputSchema": {"type": "object"}}
						]
					}),
					"tools/call" => {
						let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
						if name != "slow_job" {
							return axum::Json(serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"error": {"code": -32602, "message": "unknown tool"}
							}));
						}
						serde_json::json!({
							"resultType": "task",
							"taskId": "task-abc",
							"status": "working",
							"createdAt": "2025-11-25T10:30:00Z",
							"lastUpdatedAt": "2025-11-25T10:30:00Z",
							"ttlMs": 60000,
							"pollIntervalMs": 1000
						})
					},
					"tasks/get" => {
						let task_id = params.get("taskId").and_then(|t| t.as_str()).unwrap_or("");
						if task_id != "task-abc" {
							return axum::Json(serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"error": {"code": -32602, "message": "unknown task"}
							}));
						}
						if *cancelled.lock().unwrap() {
							serde_json::json!({
								"resultType": "complete",
								"taskId": "task-abc",
								"status": "cancelled",
								"createdAt": "2025-11-25T10:30:00Z",
								"lastUpdatedAt": "2025-11-25T10:31:00Z",
								"ttlMs": 60000
							})
						} else {
							serde_json::json!({
								"resultType": "complete",
								"taskId": "task-abc",
								"status": "completed",
								"createdAt": "2025-11-25T10:30:00Z",
								"lastUpdatedAt": "2025-11-25T10:31:00Z",
								"ttlMs": 60000,
								"result": {
									"content": [{"type": "text", "text": "done"}],
									"isError": false
								}
							})
						}
					},
					"tasks/cancel" => {
						let task_id = params.get("taskId").and_then(|t| t.as_str()).unwrap_or("");
						if task_id != "task-abc" {
							return axum::Json(serde_json::json!({
								"jsonrpc": "2.0",
								"id": id,
								"error": {"code": -32602, "message": "unknown task"}
							}));
						}
						*cancelled.lock().unwrap() = true;
						serde_json::json!({"resultType": "complete"})
					},
					"tasks/update" => serde_json::json!({"resultType": "complete"}),
					_ => {
						return axum::Json(serde_json::json!({
							"jsonrpc": "2.0",
							"id": id,
							"error": {"code": -32601, "message": method}
						}));
					},
				};
				axum::Json(serde_json::json!({
					"jsonrpc": "2.0",
					"id": id,
					"result": result
				}))
			}
		}),
	);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	MockServer {
		addr,
		init_counter: std::sync::Arc::new(tokio::sync::Mutex::new(0)),
		_cancel: tx,
	}
}

type HeaderCapture = std::sync::Arc<std::sync::Mutex<Vec<http::HeaderMap>>>;

async fn mock_streamable_http_server_with_capture(stateful: bool) -> (MockServer, HeaderCapture) {
	let capture: HeaderCapture = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
	let server = mock_streamable_http_server_inner(stateful, Some(capture.clone())).await;
	(server, capture)
}

async fn mock_streamable_http_server_inner(
	stateful: bool,
	capture: Option<HeaderCapture>,
) -> MockServer {
	use mockserver::Counter;
	use rmcp::transport::streamable_http_server::StreamableHttpService;
	use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
	agent_core::telemetry::testing::setup_test_logging();
	let init_counter = std::sync::Arc::new(tokio::sync::Mutex::new(0_i32));

	let service = StreamableHttpService::new(
		{
			let init_counter = init_counter.clone();
			move || Ok(Counter::new(init_counter.clone()))
		},
		LocalSessionManager::default().into(),
		StreamableHttpServerConfig::default()
			.with_sse_retry(None)
			.with_sse_keep_alive(None)
			.with_legacy_session_mode(stateful)
			.with_json_response(false),
	);

	let (tx, rx) = tokio::sync::oneshot::channel();
	let mut router = axum::Router::new().nest_service("/mcp", service);
	if let Some(cap) = capture {
		router = router.layer(axum::middleware::from_fn(
			move |req: axum::extract::Request, next: axum::middleware::Next| {
				let cap = cap.clone();
				async move {
					cap.lock().unwrap().push(req.headers().clone());
					next.run(req).await
				}
			},
		));
	}
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
		info!("server stopped");
	});
	MockServer {
		addr,
		init_counter,
		_cancel: tx,
	}
}

async fn mock_paging_streamable_http_server() -> MockServer {
	serve_mock_handler(mockserver::PagingServer).await
}

async fn mock_caching_streamable_http_server(
	hint: Option<(u64, rmcp::model::CacheScope)>,
) -> (MockServer, Arc<std::sync::atomic::AtomicUsize>) {
	let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
	let server = serve_mock_handler(mockserver::CachingServer {
		hint,
		lists: lists.clone(),
	})
	.await;
	(server, lists)
}

async fn serve_mock_handler<S: rmcp::ServerHandler + Clone + Send + Sync + 'static>(
	handler: S,
) -> MockServer {
	use rmcp::transport::streamable_http_server::StreamableHttpService;
	use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
	agent_core::telemetry::testing::setup_test_logging();

	let service = StreamableHttpService::new(
		move || Ok(handler.clone()),
		LocalSessionManager::default().into(),
		StreamableHttpServerConfig::default()
			.with_sse_retry(None)
			.with_sse_keep_alive(None)
			.with_legacy_session_mode(true)
			.with_json_response(false),
	);

	let (tx, rx) = tokio::sync::oneshot::channel();
	let router = axum::Router::new().nest_service("/mcp", service);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	MockServer {
		addr,
		init_counter: std::sync::Arc::new(tokio::sync::Mutex::new(0)),
		_cancel: tx,
	}
}

async fn mock_apps_streamable_http_server() -> MockServer {
	mock_apps_streamable_http_server_with_init_capture().await.0
}

async fn mock_apps_streamable_http_server_with_init_capture()
-> (MockServer, appsmockserver::InitCapture) {
	use appsmockserver::AppsServer;
	use rmcp::transport::streamable_http_server::StreamableHttpService;
	use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
	agent_core::telemetry::testing::setup_test_logging();

	let capture: appsmockserver::InitCapture = Default::default();
	let service = StreamableHttpService::new(
		{
			let capture = capture.clone();
			move || Ok(AppsServer::new(capture.clone()))
		},
		LocalSessionManager::default().into(),
		StreamableHttpServerConfig::default()
			.with_sse_retry(None)
			.with_sse_keep_alive(None)
			.with_legacy_session_mode(true)
			.with_json_response(false),
	);

	let (tx, rx) = tokio::sync::oneshot::channel();
	let router = axum::Router::new().nest_service("/mcp", service);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	(
		MockServer {
			addr,
			init_counter: std::sync::Arc::new(tokio::sync::Mutex::new(0)),
			_cancel: tx,
		},
		capture,
	)
}

pub async fn mcp_streamable_client_with_ui(
	s: SocketAddr,
) -> RunningService<RoleClient, InitializeRequestParams> {
	use rmcp::ServiceExt;
	use rmcp::model::{
		ClientCapabilities, ClientConfig, ExtensionCapabilities, Implementation, ProtocolVersion,
	};
	use rmcp::transport::StreamableHttpClientTransport;
	let transport =
		StreamableHttpClientTransport::<reqwest::Client>::from_uri(format!("http://{s}/mcp"));
	let mut extensions = ExtensionCapabilities::new();
	extensions.insert(
		UI_EXTENSION_ID.to_string(),
		serde_json::json!({"mimeTypes": ["text/html;profile=mcp-app"]})
			.as_object()
			.cloned()
			.unwrap(),
	);
	let client_info = ClientConfig::new(
		ClientCapabilities::builder()
			.enable_extensions_with(extensions)
			.build(),
		Implementation::new("test client".to_string(), "0.0.1".to_string()),
	)
	.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);

	Box::pin(client_info.serve(transport))
		.await
		.inspect_err(|e| {
			tracing::error!("client error: {:?}", e);
		})
		.unwrap()
}

mod appsmockserver {
	use std::sync::Arc;

	use rmcp::model::*;
	use rmcp::service::RequestContext;
	use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
	use serde_json::json;

	pub const DASHBOARD_URI: &str = "ui://apps-mock/dashboard.html";
	pub const DASHBOARD_HTML: &str = "<html>dashboard</html>";
	pub const UI_MIME_TYPE: &str = "text/html;profile=mcp-app";

	fn meta(v: serde_json::Value) -> MetaObject {
		MetaObject(v.as_object().cloned().expect("meta must be an object"))
	}

	fn schema() -> Arc<JsonObject> {
		Arc::new(json!({"type": "object"}).as_object().cloned().unwrap())
	}

	pub type InitCapture = Arc<std::sync::Mutex<Option<InitializeRequestParams>>>;

	#[derive(Clone)]
	pub struct AppsServer {
		init: InitCapture,
	}

	impl AppsServer {
		pub fn new(init: InitCapture) -> Self {
			Self { init }
		}
	}

	impl ServerHandler for AppsServer {
		async fn initialize(
			&self,
			request: InitializeRequestParams,
			context: RequestContext<RoleServer>,
		) -> Result<InitializeResult, McpError> {
			*self.init.lock().unwrap() = Some(request.clone());
			context.peer.set_peer_info(request);
			Ok(self.get_info())
		}

		fn get_info(&self) -> ServerConfig {
			let mut extensions = ExtensionCapabilities::new();
			extensions.insert(
				"io.modelcontextprotocol/ui".to_string(),
				json!({ "mimeTypes": [UI_MIME_TYPE] })
					.as_object()
					.cloned()
					.unwrap(),
			);
			ServerConfig::new(
				ServerCapabilities::builder()
					.enable_tools()
					.enable_resources()
					.enable_extensions_with(extensions)
					.build(),
			)
			.with_protocol_version(ProtocolVersion::V_2025_06_18)
		}

		async fn list_tools(
			&self,
			_request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListToolsResult, McpError> {
			let mut show_dashboard = Tool::new("show_dashboard", "Show the dashboard", schema());
			// Real SDKs emit the deprecated flat key alongside the nested one.
			show_dashboard.meta = Some(meta(json!({
				"ui": {"resourceUri": DASHBOARD_URI, "visibility": ["model", "app"]},
				"ui/resourceUri": DASHBOARD_URI
			})));
			let plain = Tool::new("plain", "No UI", schema());
			Ok(ListToolsResult::with_all_items(vec![show_dashboard, plain]))
		}

		async fn call_tool(
			&self,
			request: CallToolRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<CallToolResponse, McpError> {
			match request.name.as_ref() {
				"show_dashboard" => {
					Ok(CallToolResult::success(vec![ContentBlock::text("dashboard data")]).into())
				},
				"plain" => Ok(CallToolResult::success(vec![ContentBlock::text("ok")]).into()),
				_ => Err(McpError::invalid_params("unknown tool", None)),
			}
		}

		async fn list_resources(
			&self,
			_request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourcesResult, McpError> {
			Ok(ListResourcesResult {
				resources: vec![
					Resource::new(DASHBOARD_URI, "dashboard")
						.with_mime_type(UI_MIME_TYPE)
						.with_meta(meta(json!({
							"ui": {
								"csp": {"connectDomains": ["https://api.example.com"]},
								"prefersBorder": true
							}
						}))),
				],
				..Default::default()
			})
		}

		async fn read_resource(
			&self,
			ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<ReadResourceResponse, McpError> {
			match uri.as_str() {
				DASHBOARD_URI => Ok(
					ReadResourceResult::new(vec![
						ResourceContents::text(DASHBOARD_HTML, uri)
							.with_mime_type(UI_MIME_TYPE)
							.with_meta(meta(json!({
								"ui": {"csp": {"connectDomains": ["https://api.example.com"]}}
							}))),
					])
					.into(),
				),
				_ => Err(McpError::resource_not_found(
					"resource_not_found",
					Some(json!({ "uri": uri })),
				)),
			}
		}
	}
}

async fn mock_sse_server() -> MockServer {
	use legacy_rmcp::transport::sse_server::{SseServer, SseServerConfig};
	use tokio_util::sync::CancellationToken;

	agent_core::telemetry::testing::setup_test_logging();
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	let ct = CancellationToken::new();
	let (sse_server, service) = SseServer::new(SseServerConfig {
		bind: addr,
		sse_path: "/sse".to_string(),
		post_path: "/message".to_string(),
		ct: ct.child_token(),
		sse_keep_alive: None,
	});

	let (tx, rx) = tokio::sync::oneshot::channel();
	let ct2 = sse_server.with_service_directly(legacymockserver::Counter::new);
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, service)
			.with_graceful_shutdown(async move {
				rx.await.unwrap();
				ct.cancel();
				ct2.cancel();
				tracing::info!("sse server cancelled");
			})
			.await;
	});
	MockServer {
		addr,
		init_counter: std::sync::Arc::new(tokio::sync::Mutex::new(0)),
		_cancel: tx,
	}
}
mod mockserver {
	use std::sync::Arc;

	use http::request::Parts;
	use rmcp::handler::server::wrapper::Parameters;
	use rmcp::model::*;
	use rmcp::service::RequestContext;
	use rmcp::{
		ErrorData as McpError, RoleServer, ServerHandler, prompt, prompt_handler, prompt_router,
		schemars, tool, tool_handler, tool_router,
	};
	use serde_json::json;
	use tokio::sync::Mutex;

	#[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
	pub struct ExamplePromptArgs {
		/// A message to put in the prompt
		pub message: String,
	}

	#[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
	pub struct CounterAnalysisArgs {
		/// The target value you're trying to reach
		pub goal: i32,
		/// Preferred strategy: 'fast' or 'careful'
		#[serde(skip_serializing_if = "Option::is_none")]
		pub strategy: Option<String>,
	}

	#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
	pub struct StructRequest {
		pub a: i32,
		pub b: i32,
	}

	#[derive(Clone)]
	pub struct Counter {
		counter: Arc<Mutex<i32>>,
		init_counter: Arc<Mutex<i32>>,
	}

	#[tool_router]
	impl Counter {
		pub fn new(init_counter: Arc<Mutex<i32>>) -> Self {
			Self {
				counter: Arc::new(Mutex::new(0)),
				init_counter,
			}
		}

		fn _create_resource_text(&self, uri: &str, name: &str) -> Resource {
			Resource::new(uri, name.to_string())
		}

		#[tool(description = "Increment the counter by 1")]
		async fn increment(&self) -> Result<CallToolResult, McpError> {
			let mut counter = self.counter.lock().await;
			*counter += 1;
			Ok(CallToolResult::success(vec![ContentBlock::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Decrement the counter by 1")]
		async fn decrement(&self) -> Result<CallToolResult, McpError> {
			let mut counter = self.counter.lock().await;
			*counter -= 1;
			Ok(CallToolResult::success(vec![ContentBlock::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Get the current counter value")]
		async fn get_value(&self) -> Result<CallToolResult, McpError> {
			let counter = self.counter.lock().await;
			Ok(CallToolResult::success(vec![ContentBlock::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Say hello to the client")]
		fn say_hello(&self) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![ContentBlock::text("hello")]))
		}

		#[tool(description = "Repeat what you say")]
		fn echo(&self, Parameters(object): Parameters<JsonObject>) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![ContentBlock::text(
				serde_json::Value::Object(object).to_string(),
			)]))
		}

		#[tool(description = "Calculate the sum of two numbers")]
		fn sum(
			&self,
			Parameters(StructRequest { a, b }): Parameters<StructRequest>,
		) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![ContentBlock::text(
				(a + b).to_string(),
			)]))
		}

		#[tool(description = "Echo HTTP attributes")]
		fn echo_http(&self, rq: RequestContext<RoleServer>) -> Result<CallToolResult, McpError> {
			let ext = rq.extensions.get::<Parts>();
			Ok(CallToolResult::success(vec![ContentBlock::text(
				ext
					.unwrap()
					.headers
					.get("authorization")
					.map(|s| String::from_utf8_lossy(s.as_bytes()))
					.unwrap_or_default(),
			)]))
		}

		#[tool(description = "Get initialize call count")]
		async fn get_init_count(&self) -> Result<CallToolResult, McpError> {
			let init_counter = self.init_counter.lock().await;
			Ok(CallToolResult::success(vec![ContentBlock::text(
				init_counter.to_string(),
			)]))
		}

		#[tool(description = "Ask the client for confirmation before proceeding")]
		async fn elicit(&self, rq: RequestContext<RoleServer>) -> Result<CallToolResult, McpError> {
			// The typed create_elicitation helper is behind a disabled cargo feature;
			// the generic peer request is equivalent on the wire.
			let res = rq
				.peer
				.send_request(ServerRequest::ElicitRequest(ElicitRequest::new(
					ElicitRequestParams::FormElicitationParams {
						meta: None,
						message: "confirm?".to_string(),
						requested_schema: ElicitationSchema::new(Default::default()),
					},
				)))
				.await
				.map_err(|e| McpError::internal_error(e.to_string(), None))?;
			let ClientResult::ElicitResult(res) = res else {
				return Err(McpError::internal_error(
					"unexpected elicitation reply",
					None,
				));
			};
			Ok(CallToolResult::success(vec![ContentBlock::text(
				serde_json::to_string(&res.content).unwrap(),
			)]))
		}
	}

	#[prompt_router]
	impl Counter {
		/// This is an example prompt that takes one required argument, message
		#[prompt(name = "example_prompt")]
		async fn example_prompt(
			&self,
			Parameters(args): Parameters<ExamplePromptArgs>,
			_ctx: RequestContext<RoleServer>,
		) -> Result<Vec<PromptMessage>, McpError> {
			let prompt = format!(
				"This is an example prompt with your message here: '{}'",
				args.message
			);
			Ok(vec![PromptMessage::new_text(Role::User, prompt)])
		}

		/// Analyze the current counter value and suggest next steps
		#[prompt(name = "counter_analysis")]
		async fn counter_analysis(
			&self,
			Parameters(args): Parameters<CounterAnalysisArgs>,
			_ctx: RequestContext<RoleServer>,
		) -> Result<GetPromptResult, McpError> {
			let strategy = args.strategy.unwrap_or_else(|| "careful".to_string());
			let current_value = *self.counter.lock().await;
			let difference = args.goal - current_value;

			let messages = vec![
				PromptMessage::new_text(
					Role::Assistant,
					"I'll analyze the counter situation and suggest the best approach.",
				),
				PromptMessage::new_text(
					Role::User,
					format!(
						"Current counter value: {}\nGoal value: {}\nDifference: {}\nStrategy preference: {}\n\nPlease analyze the situation and suggest the best approach to reach the goal.",
						current_value, args.goal, difference, strategy
					),
				),
			];

			Ok(GetPromptResult::new(messages).with_description(format!(
				"Counter analysis for reaching {} from {}",
				args.goal, current_value
			)))
		}
	}

	#[tool_handler]
	#[prompt_handler]
	impl ServerHandler for Counter {
		fn get_info(&self) -> ServerConfig {
			ServerConfig::new(
				ServerCapabilities::builder()
					.enable_prompts()
					.enable_resources()
					.enable_resources_subscribe()
					.enable_tools()
					.build(),
			)
			.with_protocol_version(ProtocolVersion::V_2025_06_18)
			.with_instructions("This server provides counter tools and prompts.")
		}

		async fn list_resources(
			&self,
			_request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourcesResult, McpError> {
			Ok(ListResourcesResult {
				resources: vec![
					self._create_resource_text("str:////Users/to/some/path/", "cwd"),
					self._create_resource_text("memo://insights", "memo-name"),
				],
				..Default::default()
			})
		}

		async fn read_resource(
			&self,
			ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<ReadResourceResponse, McpError> {
			match uri.as_str() {
				"str:////Users/to/some/path/" => {
					let cwd = "/Users/to/some/path/";
					Ok(ReadResourceResult::new(vec![ResourceContents::text(cwd, uri)]).into())
				},
				"memo://insights" => {
					let memo = "Business Intelligence Memo\n\nAnalysis has revealed 5 key insights ...";
					Ok(ReadResourceResult::new(vec![ResourceContents::text(memo, uri)]).into())
				},
				_ => Err(McpError::resource_not_found(
					"resource_not_found",
					Some(json!({ "uri": uri })),
				)),
			}
		}

		async fn subscribe(
			&self,
			SubscribeRequestParams { uri, .. }: SubscribeRequestParams,
			ctx: RequestContext<RoleServer>,
		) -> Result<(), McpError> {
			match uri.as_str() {
				"str:////Users/to/some/path/" | "memo://insights" => {
					let peer = ctx.peer;
					let notify_uri = uri.clone();
					tokio::spawn(async move {
						let _ = peer
							.notify_resource_updated(ResourceUpdatedNotificationParam::new(notify_uri))
							.await;
					});
					Ok(())
				},
				_ => Err(McpError::resource_not_found(
					"resource_not_found",
					Some(json!({ "uri": uri })),
				)),
			}
		}

		async fn unsubscribe(
			&self,
			UnsubscribeRequestParams { uri, .. }: UnsubscribeRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<(), McpError> {
			match uri.as_str() {
				"str:////Users/to/some/path/" | "memo://insights" => Ok(()),
				_ => Err(McpError::resource_not_found(
					"resource_not_found",
					Some(json!({ "uri": uri })),
				)),
			}
		}

		async fn list_resource_templates(
			&self,
			_request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourceTemplatesResult, McpError> {
			Ok(ListResourceTemplatesResult {
				resource_templates: Vec::new(),
				..Default::default()
			})
		}

		async fn initialize(
			&self,
			_request: InitializeRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<InitializeResult, McpError> {
			let mut init_counter = self.init_counter.lock().await;
			*init_counter += 1;
			Ok(self.get_info())
		}
	}

	/// Serves one tool per page so tests can exercise cursor-following.
	#[derive(Clone)]
	pub struct PagingServer;

	impl ServerHandler for PagingServer {
		fn get_info(&self) -> ServerConfig {
			ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
		}

		async fn list_tools(
			&self,
			request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListToolsResult, McpError> {
			let schema = Arc::new(json!({"type": "object"}).as_object().cloned().unwrap());
			match request.and_then(|p| p.cursor).as_deref() {
				None => Ok(ListToolsResult {
					tools: vec![Tool::new("first_page_tool", "page 1", schema)],
					next_cursor: Some("page2".to_string()),
					..Default::default()
				}),
				Some("page2") => Ok(ListToolsResult {
					tools: vec![Tool::new("paged_echo", "page 2", schema)],
					..Default::default()
				}),
				Some(_) => Err(McpError::invalid_params("bad cursor", None)),
			}
		}

		async fn call_tool(
			&self,
			request: CallToolRequestParams,
			_: RequestContext<RoleServer>,
		) -> Result<CallToolResponse, McpError> {
			match request.name.as_ref() {
				"paged_echo" => Ok(CallToolResult::success(vec![ContentBlock::text("paged ok")]).into()),
				"first_page_tool" => Ok(CallToolResult::success(vec![ContentBlock::text("first")]).into()),
				_ => Err(McpError::invalid_params("unknown tool", None)),
			}
		}
	}

	/// Serves two pages of tools with an optional cache hint, counting `tools/list` calls.
	#[derive(Clone)]
	pub struct CachingServer {
		pub hint: Option<(u64, CacheScope)>,
		pub lists: Arc<std::sync::atomic::AtomicUsize>,
	}

	impl ServerHandler for CachingServer {
		fn get_info(&self) -> ServerConfig {
			ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
		}

		async fn list_tools(
			&self,
			request: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListToolsResult, McpError> {
			self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			let schema = Arc::new(json!({"type": "object"}).as_object().cloned().unwrap());
			let result = match request.and_then(|p| p.cursor).as_deref() {
				None => ListToolsResult {
					tools: vec![Tool::new("one", "page 1", schema)],
					next_cursor: Some("page2".to_string()),
					..Default::default()
				},
				Some("page2") => ListToolsResult {
					tools: vec![Tool::new("two", "page 2", schema)],
					..Default::default()
				},
				Some(_) => return Err(McpError::invalid_params("bad cursor", None)),
			};
			Ok(match self.hint {
				Some((ttl, scope)) => result.with_ttl_ms(ttl).with_cache_scope(scope),
				None => result,
			})
		}
	}

	#[derive(Clone)]
	pub struct ToolsOnlyServer {
		pub list_error: McpError,
	}

	impl ServerHandler for ToolsOnlyServer {
		fn get_info(&self) -> ServerConfig {
			ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
		}

		async fn list_tools(
			&self,
			_: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListToolsResult, McpError> {
			let schema = Arc::new(json!({"type": "object"}).as_object().cloned().unwrap());
			Ok(ListToolsResult {
				tools: vec![Tool::new("tools_only", "tools-only target", schema)],
				..Default::default()
			})
		}

		async fn list_prompts(
			&self,
			_: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListPromptsResult, McpError> {
			Err(self.list_error.clone())
		}

		async fn list_resources(
			&self,
			_: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourcesResult, McpError> {
			Err(self.list_error.clone())
		}

		async fn list_resource_templates(
			&self,
			_: Option<PaginatedRequestParams>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourceTemplatesResult, McpError> {
			Err(self.list_error.clone())
		}
	}
}

mod legacymockserver {
	use std::sync::Arc;

	use http::request::Parts;
	use legacy_rmcp as rmcp;
	use rmcp::handler::server::router::prompt::PromptRouter;
	use rmcp::handler::server::router::tool::ToolRouter;
	use rmcp::handler::server::wrapper::Parameters;
	use rmcp::model::*;
	use rmcp::service::RequestContext;
	use rmcp::{
		ErrorData as McpError, RoleServer, ServerHandler, prompt, prompt_handler, prompt_router,
		schemars, tool, tool_handler, tool_router,
	};
	use serde_json::json;
	use tokio::sync::Mutex;

	#[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
	pub struct ExamplePromptArgs {
		/// A message to put in the prompt
		pub message: String,
	}

	#[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
	pub struct CounterAnalysisArgs {
		/// The target value you're trying to reach
		pub goal: i32,
		/// Preferred strategy: 'fast' or 'careful'
		#[serde(skip_serializing_if = "Option::is_none")]
		pub strategy: Option<String>,
	}

	#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
	pub struct StructRequest {
		pub a: i32,
		pub b: i32,
	}

	#[derive(Clone)]
	pub struct Counter {
		counter: Arc<Mutex<i32>>,
		tool_router: ToolRouter<Counter>,
		prompt_router: PromptRouter<Counter>,
	}

	#[tool_router]
	impl Counter {
		#[allow(dead_code)]
		pub fn new() -> Self {
			Self {
				counter: Arc::new(Mutex::new(0)),
				tool_router: Self::tool_router(),
				prompt_router: Self::prompt_router(),
			}
		}

		fn _create_resource_text(&self, uri: &str, name: &str) -> Resource {
			RawResource::new(uri, name.to_string()).no_annotation()
		}

		#[tool(description = "Increment the counter by 1")]
		async fn increment(&self) -> Result<CallToolResult, McpError> {
			let mut counter = self.counter.lock().await;
			*counter += 1;
			Ok(CallToolResult::success(vec![Content::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Decrement the counter by 1")]
		async fn decrement(&self) -> Result<CallToolResult, McpError> {
			let mut counter = self.counter.lock().await;
			*counter -= 1;
			Ok(CallToolResult::success(vec![Content::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Get the current counter value")]
		async fn get_value(&self) -> Result<CallToolResult, McpError> {
			let counter = self.counter.lock().await;
			Ok(CallToolResult::success(vec![Content::text(
				counter.to_string(),
			)]))
		}

		#[tool(description = "Say hello to the client")]
		fn say_hello(&self) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![Content::text("hello")]))
		}

		#[tool(description = "Repeat what you say")]
		fn echo(&self, Parameters(object): Parameters<JsonObject>) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![Content::text(
				serde_json::Value::Object(object).to_string(),
			)]))
		}

		#[tool(description = "Calculate the sum of two numbers")]
		fn sum(
			&self,
			Parameters(StructRequest { a, b }): Parameters<StructRequest>,
		) -> Result<CallToolResult, McpError> {
			Ok(CallToolResult::success(vec![Content::text(
				(a + b).to_string(),
			)]))
		}

		#[tool(description = "Echo HTTP attributes")]
		fn echo_http(&self, rq: RequestContext<RoleServer>) -> Result<CallToolResult, McpError> {
			let ext = rq.extensions.get::<Parts>();
			Ok(CallToolResult::success(vec![Content::text(
				ext
					.unwrap()
					.headers
					.get("authorization")
					.map(|s| String::from_utf8_lossy(s.as_bytes()))
					.unwrap_or_default(),
			)]))
		}
	}

	#[prompt_router]
	impl Counter {
		/// This is an example prompt that takes one required argument, message
		#[prompt(name = "example_prompt")]
		async fn example_prompt(
			&self,
			Parameters(args): Parameters<ExamplePromptArgs>,
			_ctx: RequestContext<RoleServer>,
		) -> Result<Vec<PromptMessage>, McpError> {
			let prompt = format!(
				"This is an example prompt with your message here: '{}'",
				args.message
			);
			Ok(vec![PromptMessage::new_text(
				PromptMessageRole::User,
				prompt,
			)])
		}

		/// Analyze the current counter value and suggest next steps
		#[prompt(name = "counter_analysis")]
		async fn counter_analysis(
			&self,
			Parameters(args): Parameters<CounterAnalysisArgs>,
			_ctx: RequestContext<RoleServer>,
		) -> Result<GetPromptResult, McpError> {
			let strategy = args.strategy.unwrap_or_else(|| "careful".to_string());
			let current_value = *self.counter.lock().await;
			let difference = args.goal - current_value;

			let messages = vec![
				PromptMessage::new_text(
					PromptMessageRole::Assistant,
					"I'll analyze the counter situation and suggest the best approach.",
				),
				PromptMessage::new_text(
					PromptMessageRole::User,
					format!(
						"Current counter value: {}\nGoal value: {}\nDifference: {}\nStrategy preference: {}\n\nPlease analyze the situation and suggest the best approach to reach the goal.",
						current_value, args.goal, difference, strategy
					),
				),
			];

			Ok(GetPromptResult {
				description: Some(format!(
					"Counter analysis for reaching {} from {}",
					args.goal, current_value
				)),
				messages,
			})
		}
	}

	#[tool_handler]
	#[prompt_handler]
	impl ServerHandler for Counter {
		fn get_info(&self) -> ServerInfo {
			ServerInfo {
				protocol_version: ProtocolVersion::V_2025_06_18,
				capabilities: ServerCapabilities::builder()
					.enable_prompts()
					.enable_resources()
					.enable_tools()
					.build(),
				server_info: Implementation::from_build_env(),
				instructions: Some("This server provides counter tools and prompts.".to_string()),
			}
		}

		async fn list_resources(
			&self,
			_request: Option<PaginatedRequestParam>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourcesResult, McpError> {
			Ok(ListResourcesResult {
				resources: vec![
					self._create_resource_text("str:////Users/to/some/path/", "cwd"),
					self._create_resource_text("memo://insights", "memo-name"),
				],
				..Default::default()
			})
		}

		async fn read_resource(
			&self,
			ReadResourceRequestParam { uri }: ReadResourceRequestParam,
			_: RequestContext<RoleServer>,
		) -> Result<ReadResourceResult, McpError> {
			match uri.as_str() {
				"str:////Users/to/some/path/" => {
					let cwd = "/Users/to/some/path/";
					Ok(ReadResourceResult {
						contents: vec![ResourceContents::text(cwd, uri)],
					})
				},
				"memo://insights" => {
					let memo = "Business Intelligence Memo\n\nAnalysis has revealed 5 key insights ...";
					Ok(ReadResourceResult {
						contents: vec![ResourceContents::text(memo, uri)],
					})
				},
				_ => Err(McpError::resource_not_found(
					"resource_not_found",
					Some(json!({ "uri": uri })),
				)),
			}
		}

		async fn list_resource_templates(
			&self,
			_request: Option<PaginatedRequestParam>,
			_: RequestContext<RoleServer>,
		) -> Result<ListResourceTemplatesResult, McpError> {
			Ok(ListResourceTemplatesResult {
				resource_templates: Vec::new(),
				..Default::default()
			})
		}

		async fn initialize(
			&self,
			_request: InitializeRequestParam,
			_: RequestContext<RoleServer>,
		) -> Result<InitializeResult, McpError> {
			Ok(self.get_info())
		}
	}
}

#[tokio::test]
async fn test_zero_targets_fail_closed() {
	let backend = McpBackendGroup {
		targets: vec![],
		..Default::default()
	};
	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let ctx = crate::mcp::upstream::IncomingRequestContext::empty();
	let err =
		crate::mcp::upstream::UpstreamGroup::new_for_request(client, backend, &ctx, None).unwrap_err();
	assert!(matches!(err, crate::mcp::Error::NoBackends));
}

#[tokio::test]
async fn test_zero_targets_fail_open() {
	let backend = McpBackendGroup {
		targets: vec![],
		failure_mode: FailureMode::FailOpen,
		..Default::default()
	};
	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let ctx = crate::mcp::upstream::IncomingRequestContext::empty();
	crate::mcp::upstream::UpstreamGroup::new_for_request(client, backend, &ctx, None).unwrap();
}

#[tokio::test]
async fn test_setup_partial_success_fail_open() {
	// Test skipping failed stdio targets
	let backend = McpBackendGroup {
		targets: vec![
			Arc::new(McpTarget {
				name: "bad".into(),
				condition: None,
				spec: crate::types::agent::McpTargetSpec::Stdio {
					cmd: "this-binary-does-not-exist-agentgateway-test".into(),
					args: vec![],
					env: Default::default(),
					clear_env: false,
				},
				backend_policies: Default::default(),
				list_cache: Default::default(),
				backend: None,
			}),
			Arc::new(McpTarget {
				name: "ok".into(),
				condition: None,
				spec: crate::types::agent::McpTargetSpec::Stdio {
					cmd: "cat".into(),
					args: vec![],
					env: Default::default(),
					clear_env: false,
				},
				backend_policies: Default::default(),
				list_cache: Default::default(),
				backend: None,
			}),
		],
		stateful: false,
		failure_mode: FailureMode::FailOpen,
		..Default::default()
	};
	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let ctx = crate::mcp::upstream::IncomingRequestContext::empty();
	let group =
		crate::mcp::upstream::UpstreamGroup::new_for_request(client, backend, &ctx, None).unwrap();
	assert_eq!(group.size(), 1);
}

#[tokio::test]
async fn test_all_targets_fail_open_still_errors() {
	let backend = McpBackendGroup {
		targets: vec![
			Arc::new(McpTarget {
				name: "bad-1".into(),
				condition: None,
				spec: crate::types::agent::McpTargetSpec::Stdio {
					cmd: "this-binary-does-not-exist-agentgateway-test-1".into(),
					args: vec![],
					env: Default::default(),
					clear_env: false,
				},
				backend_policies: Default::default(),
				list_cache: Default::default(),
				backend: None,
			}),
			Arc::new(McpTarget {
				name: "bad-2".into(),
				condition: None,
				spec: crate::types::agent::McpTargetSpec::Stdio {
					cmd: "this-binary-does-not-exist-agentgateway-test-2".into(),
					args: vec![],
					env: Default::default(),
					clear_env: false,
				},
				backend_policies: Default::default(),
				list_cache: Default::default(),
				backend: None,
			}),
		],
		stateful: false,
		failure_mode: FailureMode::FailOpen,
		..Default::default()
	};
	let client = PolicyClient::new(setup_proxy_test("{}").unwrap().pi);
	let ctx = crate::mcp::upstream::IncomingRequestContext::empty();
	let err =
		crate::mcp::upstream::UpstreamGroup::new_for_request(client, backend, &ctx, None).unwrap_err();
	assert!(matches!(err, crate::mcp::Error::NoBackends));
}

fn fake_streamable_target(name: &str, addr: SocketAddr) -> Arc<McpTarget> {
	Arc::new(McpTarget {
		name: name.into(),
		condition: None,
		spec: crate::types::agent::McpTargetSpec::Mcp(crate::types::agent::StreamableHTTPTargetSpec {
			backend: crate::types::agent::SimpleBackendReference::Backend(strng::format!(
				"/unused-{name}"
			)),
			path: "/mcp".to_string(),
		}),
		backend_policies: Default::default(),
		list_cache: Default::default(),
		backend: Some(crate::types::agent::SimpleBackend::Opaque(
			crate::types::agent::ResourceName::new(strng::format!("backend-{name}"), "".into()),
			crate::types::agent::Target::Address(addr),
		)),
	})
}

fn fake_sse_target(name: &str, addr: SocketAddr) -> Arc<McpTarget> {
	Arc::new(McpTarget {
		name: name.into(),
		condition: None,
		spec: crate::types::agent::McpTargetSpec::Sse(crate::types::agent::SseTargetSpec {
			backend: crate::types::agent::SimpleBackendReference::Backend(strng::format!(
				"/unused-{name}"
			)),
			path: "/sse".to_string(),
		}),
		backend_policies: Default::default(),
		list_cache: Default::default(),
		backend: Some(crate::types::agent::SimpleBackend::Opaque(
			crate::types::agent::ResourceName::new(strng::format!("backend-{name}"), "".into()),
			crate::types::agent::Target::Address(addr),
		)),
	})
}

fn fake_openapi_target(name: &str, addr: SocketAddr) -> Arc<McpTarget> {
	Arc::new(McpTarget {
		name: name.into(),
		condition: None,
		spec: crate::types::agent::McpTargetSpec::OpenAPI(crate::types::agent::OpenAPITarget {
			backend: crate::types::agent::SimpleBackendReference::Backend(strng::format!(
				"/unused-{name}"
			)),
			tools: Vec::new().into(),
			prefix: String::new(),
		}),
		backend_policies: Default::default(),
		list_cache: Default::default(),
		backend: Some(crate::types::agent::SimpleBackend::Opaque(
			crate::types::agent::ResourceName::new(strng::format!("backend-{name}"), "".into()),
			crate::types::agent::Target::Address(addr),
		)),
	})
}

fn fake_stdio_target(name: &str) -> Arc<McpTarget> {
	Arc::new(McpTarget {
		name: name.into(),
		condition: None,
		spec: crate::types::agent::McpTargetSpec::Stdio {
			cmd: "cat".into(),
			args: vec![],
			env: Default::default(),
			clear_env: false,
		},
		backend_policies: Default::default(),
		list_cache: Default::default(),
		backend: None,
	})
}

fn empty_mcp_policies() -> crate::mcp::McpAuthorizationSet {
	crate::mcp::McpAuthorizationSet::new(crate::http::authorization::RuleSets::from(Vec::new()))
}

fn empty_cel() -> crate::mcp::rbac::CelExecWrapper {
	crate::mcp::upstream::IncomingRequestContext::empty().into()
}

fn persisted_session(
	target_name: &str,
	session: &str,
	backend: SocketAddr,
) -> http::sessionpersistence::MCPSession {
	http::sessionpersistence::MCPSession {
		target_name: Some(target_name.to_string()),
		session: Some(session.to_string()),
		backend: Some(backend),
	}
}

fn persisted_stateless_session(
	target_name: &str,
	backend: SocketAddr,
) -> http::sessionpersistence::MCPSession {
	http::sessionpersistence::MCPSession {
		target_name: Some(target_name.to_string()),
		session: None,
		backend: Some(backend),
	}
}

#[test]
fn test_openapi_targets_emit_stateless_session_state() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_openapi_target(
				"openapi",
				SocketAddr::from(([127, 0, 0, 1], 30031)),
			)],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let sessions = relay
		.get_sessions()
		.expect("OpenAPI should support stateless sessions");
	assert_eq!(
		sessions,
		vec![MCPSession {
			target_name: Some("openapi".to_string()),
			session: None,
			backend: None,
		}]
	);

	let pinned = SocketAddr::from(([127, 0, 0, 1], 31031));
	relay
		.set_sessions(vec![persisted_stateless_session("openapi", pinned)])
		.unwrap();

	let sessions = relay
		.get_sessions()
		.expect("OpenAPI session state should still be available");
	assert_eq!(
		sessions,
		vec![MCPSession {
			target_name: Some("openapi".to_string()),
			session: None,
			backend: Some(pinned),
		}]
	);
}

#[test]
fn test_sse_targets_emit_stateless_session_state() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_sse_target(
				"sse",
				SocketAddr::from(([127, 0, 0, 1], 30032)),
			)],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let sessions = relay
		.get_sessions()
		.expect("SSE should support stateless sessions");
	assert_eq!(
		sessions,
		vec![MCPSession {
			target_name: Some("sse".to_string()),
			session: None,
			backend: None,
		}]
	);

	let pinned = SocketAddr::from(([127, 0, 0, 1], 31032));
	relay
		.set_sessions(vec![persisted_stateless_session("sse", pinned)])
		.unwrap();

	let sessions = relay
		.get_sessions()
		.expect("SSE session state should still be available");
	assert_eq!(
		sessions,
		vec![MCPSession {
			target_name: Some("sse".to_string()),
			session: None,
			backend: Some(pinned),
		}]
	);
}

#[tokio::test]
async fn test_stdio_targets_remain_non_stateless() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_stdio_target("stdio")],
			stateful: false,
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	assert!(relay.get_sessions().is_none());
}

#[tokio::test]
async fn test_fanout_deletion_fail_open_skips_failed_upstreams() {
	let good = mock_streamable_http_server(true).await;
	let bad_addr = SocketAddr::from(([127, 0, 0, 1], 31999));
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("good", good.addr),
				fake_streamable_target("bad", bad_addr),
			],
			stateful: true,
			failure_mode: FailureMode::FailOpen,
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	relay
		.set_sessions(vec![
			persisted_session("good", "session-good", good.addr),
			persisted_session("bad", "session-bad", bad_addr),
		])
		.unwrap();

	let response = relay
		.send_fanout_deletion(crate::mcp::upstream::IncomingRequestContext::empty())
		.await
		.unwrap();

	assert_eq!(response.status(), http::StatusCode::ACCEPTED);
}

#[test]
fn test_set_sessions_matches_by_target_name() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30001))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30002))),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	relay
		.set_sessions(vec![
			persisted_session(
				"beta",
				"session-beta",
				SocketAddr::from(([127, 0, 0, 1], 31002)),
			),
			persisted_session(
				"alpha",
				"session-alpha",
				SocketAddr::from(([127, 0, 0, 1], 31001)),
			),
		])
		.unwrap();

	let sessions = relay.get_sessions().unwrap();
	assert_eq!(sessions.len(), 2);
	assert_eq!(sessions[0].target_name.as_deref(), Some("alpha"));
	assert_eq!(sessions[0].session.as_deref(), Some("session-alpha"));
	assert_eq!(
		sessions[0].backend,
		Some(SocketAddr::from(([127, 0, 0, 1], 31001)))
	);
	assert_eq!(sessions[1].target_name.as_deref(), Some("beta"));
	assert_eq!(sessions[1].session.as_deref(), Some("session-beta"));
	assert_eq!(
		sessions[1].backend,
		Some(SocketAddr::from(([127, 0, 0, 1], 31002)))
	);
}

#[test]
fn test_set_sessions_rejects_mismatched_target_set() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30011))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30012))),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let err = relay
		.set_sessions(vec![
			persisted_session(
				"beta",
				"session-beta",
				SocketAddr::from(([127, 0, 0, 1], 32012)),
			),
			persisted_session(
				"gamma",
				"session-gamma",
				SocketAddr::from(([127, 0, 0, 1], 32013)),
			),
		])
		.unwrap_err();

	assert!(
		err
			.to_string()
			.contains("missing persisted session for target alpha")
	);
}

#[test]
fn test_merge_initialize_merges_upstream_instructions_when_multiplexing() {
	use rmcp::model::{
		Implementation, InitializeResult, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30101))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30102))),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let merge_fn = relay.merge_initialize(ProtocolVersion::V_2025_06_18, true);

	let results: Vec<(Strng, ServerResult)> = vec![
		(
			"alpha".into(),
			ServerResult::InitializeResult(
				InitializeResult::new(ServerCapabilities::default())
					.with_protocol_version(ProtocolVersion::V_2025_06_18)
					.with_server_info(Implementation::new("alpha-server", "1.0"))
					.with_instructions("Alpha server: handles data processing."),
			),
		),
		(
			"beta".into(),
			ServerResult::InitializeResult(
				InitializeResult::new(ServerCapabilities::default())
					.with_protocol_version(ProtocolVersion::V_2025_06_18)
					.with_server_info(Implementation::new("beta-server", "1.0"))
					.with_instructions("Beta server: handles notifications."),
			),
		),
	];

	let result = merge_fn(results, &empty_cel()).unwrap();
	let info = match result {
		ServerResult::InitializeResult(ir) => ir,
		other => panic!("expected InitializeResult, got: {:?}", other),
	};

	let instructions = info.instructions.expect("instructions should be present");
	assert!(
		instructions.contains("Alpha server: handles data processing."),
		"merged instructions should contain alpha's instructions, got: {instructions}"
	);
	assert!(
		instructions.contains("Beta server: handles notifications."),
		"merged instructions should contain beta's instructions, got: {instructions}"
	);
	assert!(
		instructions.contains("[alpha]"),
		"merged instructions should label alpha's section, got: {instructions}"
	);
	assert!(
		instructions.contains("[beta]"),
		"merged instructions should label beta's section, got: {instructions}"
	);
	assert!(
		instructions.contains("gateway"),
		"merged instructions should contain gateway preamble, got: {instructions}"
	);
}

#[test]
fn test_merge_initialize_no_instructions_when_multiplexing() {
	use rmcp::model::{
		Implementation, InitializeResult, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_streamable_target(
				"alpha",
				SocketAddr::from(([127, 0, 0, 1], 30103)),
			)],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let merge_fn = relay.merge_initialize(ProtocolVersion::V_2025_06_18, true);

	let results: Vec<(Strng, ServerResult)> = vec![(
		"alpha".into(),
		ServerResult::InitializeResult(
			InitializeResult::new(ServerCapabilities::default())
				.with_protocol_version(ProtocolVersion::V_2025_06_18)
				.with_server_info(Implementation::new("alpha-server", "1.0")),
		),
	)];

	let result = merge_fn(results, &empty_cel()).unwrap();
	let info = match result {
		ServerResult::InitializeResult(ir) => ir,
		other => panic!("expected InitializeResult, got: {:?}", other),
	};

	let instructions = info.instructions.expect("instructions should be present");
	// When no upstream provides instructions, only the gateway preamble should be present
	assert!(
		instructions.contains("gateway"),
		"should contain gateway preamble, got: {instructions}"
	);
	assert!(
		!instructions.contains("[alpha]"),
		"should not contain server sections when no instructions provided, got: {instructions}"
	);
}

#[test]
fn test_mcp_server_overrides_validate_requires_name_and_version_together() {
	let name_only = McpServerOverrides {
		name: Some("custom-gateway".into()),
		version: None,
		title: None,
		instructions: None,
	};
	assert!(name_only.validate().is_err());

	let version_only = McpServerOverrides {
		name: None,
		version: Some("9.9.9".into()),
		title: None,
		instructions: None,
	};
	assert!(version_only.validate().is_err());

	let both_set = McpServerOverrides {
		name: Some("custom-gateway".into()),
		version: Some("9.9.9".into()),
		title: None,
		instructions: None,
	};
	assert!(both_set.validate().is_ok());

	let both_unset = McpServerOverrides {
		name: None,
		version: None,
		title: Some("Custom Title".into()),
		instructions: Some("Custom gateway preamble.".into()),
	};
	assert!(both_unset.validate().is_ok());
}

#[test]
fn test_merge_initialize_uses_title_override_when_multiplexing() {
	use agent_core::version::BuildInfo;
	use rmcp::model::{
		Implementation, InitializeResult, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_streamable_target(
				"alpha",
				SocketAddr::from(([127, 0, 0, 1], 30117)),
			)],
			server: Some(McpServerOverrides {
				name: None,
				version: None,
				title: Some("Custom Title".into()),
				instructions: None,
			}),
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let merge_fn = relay.merge_initialize(ProtocolVersion::V_2025_06_18, true);

	let results: Vec<(Strng, ServerResult)> = vec![(
		"alpha".into(),
		ServerResult::InitializeResult(
			InitializeResult::new(ServerCapabilities::default())
				.with_protocol_version(ProtocolVersion::V_2025_06_18)
				.with_server_info(Implementation::new("alpha-server", "1.0")),
		),
	)];

	let result = merge_fn(results, &empty_cel()).unwrap();
	let info = match result {
		ServerResult::InitializeResult(ir) => ir,
		other => panic!("expected InitializeResult, got: {:?}", other),
	};

	// Title is overridden; name, version and instructions preamble keep their defaults.
	assert_eq!(info.server_info.name, "agentgateway");
	assert_eq!(
		info.server_info.version,
		BuildInfo::new().version.to_string()
	);
	assert_eq!(
		info.server_info.title.as_deref(),
		Some("Custom Title"),
		"title override should be applied"
	);
	let instructions = info.instructions.expect("instructions should be present");
	assert_eq!(
		instructions,
		Relay::DEFAULT_GATEWAY_PREAMBLE,
		"unset instructions override should keep the default preamble, got: {instructions}"
	);
}

#[test]
fn test_merge_initialize_uses_full_override_when_multiplexing() {
	use rmcp::model::{
		Implementation, InitializeResult, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_streamable_target(
				"alpha",
				SocketAddr::from(([127, 0, 0, 1], 30118)),
			)],
			server: Some(McpServerOverrides {
				name: Some("custom-gateway".into()),
				version: Some("9.9.9".into()),
				title: Some("Custom Title".into()),
				instructions: Some("Custom gateway preamble.".into()),
			}),
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let merge_fn = relay.merge_initialize(ProtocolVersion::V_2025_06_18, true);

	let results: Vec<(Strng, ServerResult)> = vec![(
		"alpha".into(),
		ServerResult::InitializeResult(
			InitializeResult::new(ServerCapabilities::default())
				.with_protocol_version(ProtocolVersion::V_2025_06_18)
				.with_server_info(Implementation::new("alpha-server", "1.0"))
				.with_instructions("Alpha server instructions."),
		),
	)];

	let result = merge_fn(results, &empty_cel()).unwrap();
	let info = match result {
		ServerResult::InitializeResult(ir) => ir,
		other => panic!("expected InitializeResult, got: {:?}", other),
	};

	assert_eq!(info.server_info.name, "custom-gateway");
	assert_eq!(info.server_info.version, "9.9.9");
	assert_eq!(info.server_info.title.as_deref(), Some("Custom Title"));
	let instructions = info.instructions.expect("instructions should be present");
	assert!(instructions.starts_with("Custom gateway preamble."));
	assert!(instructions.contains("Alpha server instructions."));
	assert!(
		!instructions.contains(Relay::DEFAULT_GATEWAY_PREAMBLE),
		"default preamble text must not leak through when overridden, got: {instructions}"
	);
}

#[test]
fn test_merge_discover_uses_full_override_when_multiplexing() {
	use rmcp::model::{
		DiscoverResult, Implementation, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30119))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30120))),
			],
			server: Some(McpServerOverrides {
				name: Some("custom-gateway".into()),
				version: Some("9.9.9".into()),
				title: None,
				instructions: Some("Custom gateway preamble.".into()),
			}),
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let discover_merge = relay.merge_discover(true);
	let results: Vec<(Strng, ServerResult)> = vec![
		(
			"alpha".into(),
			ServerResult::DiscoverResult({
				let mut dr = DiscoverResult::new(
					ProtocolVersion::KNOWN_VERSIONS.to_vec(),
					ServerCapabilities::default(),
				)
				.with_server_info(Implementation::new("alpha-server", "1.0"));
				dr.instructions = Some("Alpha guidance.".to_string());
				dr
			}),
		),
		(
			"beta".into(),
			ServerResult::DiscoverResult(
				DiscoverResult::new(
					ProtocolVersion::KNOWN_VERSIONS.to_vec(),
					ServerCapabilities::default(),
				)
				.with_server_info(Implementation::new("beta-server", "1.0")),
			),
		),
	];

	let result = discover_merge(results, &empty_cel()).unwrap();
	let discover = match result {
		ServerResult::DiscoverResult(dr) => dr,
		other => panic!("expected DiscoverResult, got: {:?}", other),
	};

	let server_info = discover
		.server_info()
		.expect("server_info should be present");
	assert_eq!(server_info.name, "custom-gateway");
	assert_eq!(server_info.version, "9.9.9");
	let instructions = discover
		.instructions
		.expect("instructions should be present");
	assert!(instructions.starts_with("Custom gateway preamble."));
	assert!(instructions.contains("[alpha]\nAlpha guidance."));
	assert!(
		!instructions.contains(Relay::DEFAULT_GATEWAY_PREAMBLE),
		"default preamble text must not leak through when overridden, got: {instructions}"
	);
}

#[test]
fn test_merge_initialize_forwards_single_backend_without_multiplexing() {
	use rmcp::model::{
		Implementation, InitializeResult, ProtocolVersion, ServerCapabilities, ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![fake_streamable_target(
				"solo",
				SocketAddr::from(([127, 0, 0, 1], 30104)),
			)],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let merge_fn = relay.merge_initialize(ProtocolVersion::V_2025_06_18, false);

	let results: Vec<(Strng, ServerResult)> = vec![(
		"solo".into(),
		ServerResult::InitializeResult(
			InitializeResult::new(ServerCapabilities::default())
				.with_protocol_version(ProtocolVersion::V_2025_06_18)
				.with_server_info(Implementation::new("solo-server", "1.0"))
				.with_instructions("Solo server instructions."),
		),
	)];

	let result = merge_fn(results, &empty_cel()).unwrap();
	let info = match result {
		ServerResult::InitializeResult(ir) => ir,
		other => panic!("expected InitializeResult, got: {:?}", other),
	};

	// Non-multiplexing should forward the upstream's instructions directly
	assert_eq!(
		info.instructions.as_deref(),
		Some("Solo server instructions."),
		"non-multiplexing should forward upstream instructions unchanged"
	);
	assert_eq!(info.server_info.name, "solo-server");
}

fn extension_caps(entries: &[(&str, serde_json::Value)]) -> rmcp::model::ExtensionCapabilities {
	entries
		.iter()
		.map(|(k, v)| (k.to_string(), v.as_object().cloned().unwrap()))
		.collect()
}

#[test]
fn test_merge_discover_unions_extensions_recorded_at_initialize() {
	use rmcp::model::{
		DiscoverResult, Implementation, InitializeResult, ProtocolVersion, ServerCapabilities,
		ServerResult,
	};

	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("legacy", SocketAddr::from(([127, 0, 0, 1], 30112))),
				fake_streamable_target("modern", SocketAddr::from(([127, 0, 0, 1], 30113))),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	// The legacy target declares its extensions in its initialize result only
	// (it never answers server/discover); merging the initialize records them.
	let mut legacy_caps = ServerCapabilities::default();
	legacy_caps.extensions = Some(extension_caps(&[(
		"io.modelcontextprotocol/ui",
		serde_json::json!({"mimeTypes": ["text/html;profile=mcp-app"]}),
	)]));
	let init_merge = relay.merge_initialize(ProtocolVersion::V_2025_06_18, true);
	init_merge(
		vec![(
			"legacy".into(),
			ServerResult::InitializeResult(
				InitializeResult::new(legacy_caps)
					.with_protocol_version(ProtocolVersion::V_2025_06_18)
					.with_server_info(Implementation::new("legacy-server", "1.0")),
			),
		)],
		&empty_cel(),
	)
	.unwrap();

	// A discover fanout where only the modern target answered must still
	// advertise the legacy target's extensions.
	let mut modern_caps = ServerCapabilities::default();
	modern_caps.extensions = Some(extension_caps(&[
		("example.com/other", serde_json::json!({})),
		(
			rmcp::model::SKILLS_EXTENSION_ID,
			serde_json::json!({"directoryRead": true}),
		),
	]));
	let discover_merge = relay.merge_discover(true);
	let result = discover_merge(
		vec![(
			"modern".into(),
			ServerResult::DiscoverResult(
				DiscoverResult::new(ProtocolVersion::KNOWN_VERSIONS.to_vec(), modern_caps)
					.with_server_info(Implementation::new("modern-server", "1.0")),
			),
		)],
		&empty_cel(),
	)
	.unwrap();
	let discover = match result {
		ServerResult::DiscoverResult(dr) => dr,
		other => panic!("expected DiscoverResult, got: {:?}", other),
	};
	let extensions = discover
		.capabilities
		.extensions
		.expect("merged discover should advertise extensions");
	assert!(
		extensions.contains_key("io.modelcontextprotocol/ui"),
		"discover must include extensions recorded from the legacy target's initialize"
	);
	assert!(extensions.contains_key("example.com/other"));
	assert_eq!(
		extensions[rmcp::model::SKILLS_EXTENSION_ID]["directoryRead"],
		true
	);
}

#[test]
fn test_parse_resource_uri_ui_scheme() {
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30109))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30110))),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	// ui:// resolves to its target; non-ui keeps the target+scheme:// form.
	assert_eq!(
		relay
			.parse_resource_uri("ui://alpha+weather/dashboard.html")
			.unwrap(),
		("alpha", "ui://weather/dashboard.html".to_string())
	);
	assert_eq!(
		relay.parse_resource_uri("beta+memo://insights").unwrap(),
		("beta", "memo://insights".to_string())
	);
	// Unknown target is rejected; ui:// validity itself is covered by apps unit tests.
	assert!(
		relay
			.parse_resource_uri("ui://unknown+weather/dash.html")
			.is_err()
	);
	// A ui:// URI must not be smuggled through the generic service+scheme namespace.
	assert!(
		relay
			.parse_resource_uri("alpha+ui://weather/dash.html")
			.is_err()
	);
}

#[tokio::test]
async fn test_runtime_fanout_fail_open() {
	use futures_util::StreamExt;
	use rmcp::model::{ListToolsResult, RequestId, ServerJsonRpcMessage};

	use crate::mcp::mergestream::{MergeStream, Messages};

	let ok_msg = ServerJsonRpcMessage::response(
		rmcp::model::ServerResult::ListToolsResult(ListToolsResult {
			tools: vec![],
			..Default::default()
		}),
		RequestId::Number(1),
	);
	let ok_stream = Messages::from(ok_msg);
	let err_stream = Messages::from(Err(crate::mcp::ClientError::new(anyhow::anyhow!(
		"bad upstream"
	))));

	let streams = vec![("ok".into(), ok_stream), ("bad".into(), err_stream)];

	let merge = Box::new(
		|results: Vec<(Strng, rmcp::model::ServerResult)>, _cel: &_| {
			// Just return the first one for simplicity in this test
			Ok(results.into_iter().next().unwrap().1)
		},
	);

	let mut ms = MergeStream::new(
		streams,
		RequestId::Number(1),
		merge,
		empty_cel(),
		FailureMode::FailOpen,
		false,
	);

	let res = ms.next().await;
	assert!(res.is_some());
	let res = res.unwrap();
	assert!(
		res.is_ok(),
		"expected success with FailOpen even if one upstream errors: {:?}",
		res.err()
	);
}

#[tokio::test]
async fn test_runtime_fanout_fail_open_skips_jsonrpc_error_frames() {
	use futures_util::StreamExt;
	use rmcp::model::{ErrorData, ListToolsResult, RequestId, ServerJsonRpcMessage};

	use crate::mcp::mergestream::{MergeStream, Messages};

	let ok_msg = ServerJsonRpcMessage::response(
		rmcp::model::ServerResult::ListToolsResult(ListToolsResult {
			tools: vec![],
			..Default::default()
		}),
		RequestId::Number(1),
	);
	let ok_stream = Messages::from(ok_msg);
	let err_stream = Messages::from(Ok(ServerJsonRpcMessage::error(
		ErrorData::internal_error("failed to unmarshal response: no result in response", None),
		Some(RequestId::Number(1)),
	)));

	let streams = vec![("ok".into(), ok_stream), ("bad".into(), err_stream)];

	let merge = Box::new(
		|results: Vec<(Strng, rmcp::model::ServerResult)>, _cel: &_| {
			assert_eq!(results.len(), 1);
			Ok(results.into_iter().next().unwrap().1)
		},
	);

	let mut ms = MergeStream::new(
		streams,
		RequestId::Number(1),
		merge,
		empty_cel(),
		FailureMode::FailOpen,
		false,
	);

	let res = ms.next().await;
	assert!(res.is_some());
	let res = res.unwrap();
	assert!(
		res.is_ok(),
		"expected merged success with FailOpen when one upstream returns a JSON-RPC error frame: {:?}",
		res.err()
	);
}

#[tokio::test]
async fn test_runtime_fanout_fail_open_surfaces_invalid_params_discovery_rejection() {
	use futures_util::StreamExt;
	use rmcp::model::{ErrorData, ListToolsResult, RequestId, ServerJsonRpcMessage};

	use crate::mcp::mergestream::{MergeStream, Messages};

	let ok_msg = ServerJsonRpcMessage::response(
		rmcp::model::ServerResult::ListToolsResult(ListToolsResult::default()),
		RequestId::Number(1),
	);
	// Python SDK servers reject unknown methods such as `server/discover` with -32602.
	let err_stream = Messages::from(Ok(ServerJsonRpcMessage::error(
		ErrorData::invalid_params("Invalid request parameters", None),
		Some(RequestId::Number(1)),
	)));

	let streams = vec![
		("ok".into(), Messages::from(ok_msg)),
		("python".into(), err_stream),
	];

	let merge = Box::new(
		|results: Vec<(Strng, rmcp::model::ServerResult)>, _cel: &_| {
			Ok(results.into_iter().next().unwrap().1)
		},
	);

	let mut ms = MergeStream::new(
		streams,
		RequestId::Number(1),
		merge,
		empty_cel(),
		FailureMode::FailOpen,
		true,
	);

	let res = ms.next().await.unwrap();
	assert!(
		matches!(&res, Ok(ServerJsonRpcMessage::Error(e)) if e.error.code == rmcp::model::ErrorCode::INVALID_PARAMS),
		"expected the discovery rejection to surface under FailOpen, got {res:?}"
	);
}

#[tokio::test]
async fn test_runtime_fanout_fail_open_all_fail() {
	use futures_util::StreamExt;
	use rmcp::model::RequestId;

	use crate::mcp::mergestream::{MergeStream, Messages};

	let err_stream1 = Messages::from(Err(crate::mcp::ClientError::new(anyhow::anyhow!("bad 1"))));
	let err_stream2 = Messages::from(Err(crate::mcp::ClientError::new(anyhow::anyhow!("bad 2"))));

	let streams = vec![("bad1".into(), err_stream1), ("bad2".into(), err_stream2)];

	let merge = Box::new(|_: Vec<(Strng, rmcp::model::ServerResult)>, _cel: &_| {
		panic!("merge must not run without a successful upstream")
	});

	let mut ms = MergeStream::new(
		streams,
		RequestId::Number(1),
		merge,
		empty_cel(),
		FailureMode::FailOpen,
		false,
	);

	let res = ms.next().await;
	assert!(res.is_some());
	let res = res.unwrap();
	assert!(res.is_err(), "expected an error when ALL upstreams fail");
}

#[tokio::test]
async fn mcp_local_ratelimit() {
	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));

	// Only tool calls consume this limit; MCP initialization traffic does not match.
	t.attach_route_policy(serde_json::json!({
		"localRateLimit": {
			"conditional": [{
				"condition": format!(
					"backend.name == '/{}' && backend.type == 'mcp' && mcp.tool.name == 'echo' && mcp.tool.arguments.n > 0",
					mock.addr,
				),
				"maxTokens": 2,
				"tokensPerFill": 1,
				"fillInterval": "10s",
				"type": "requests"
			}]
		}
	}))
	.await;

	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;

	// First two calls should succeed
	let result1 = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo")
				.with_arguments(serde_json::json!({"n": 1}).as_object().cloned().unwrap()),
		)
		.await;
	assert!(result1.is_ok(), "First request should succeed");

	let result2 = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo")
				.with_arguments(serde_json::json!({"n": 2}).as_object().cloned().unwrap()),
		)
		.await;
	assert!(result2.is_ok(), "Second request should succeed");

	let result3 = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo")
				.with_arguments(serde_json::json!({"n": 3}).as_object().cloned().unwrap()),
		)
		.await
		.expect("a rate-limited tool call returns an errored result, not a protocol error");
	assert_eq!(
		result3.is_error,
		Some(true),
		"rate-limited tool call should be a tool-execution error"
	);
	let text = &result3.content[0]
		.as_text()
		.expect("denial carries text content")
		.text;
	assert!(
		text.contains("rate limit"),
		"denial text should name the rate limit: {text}"
	);
	assert!(
		text.contains("retry after"),
		"denial text should tell the model when to retry: {text}"
	);
}

#[tokio::test]
async fn mcp_context_refreshed_after_body_transformation() {
	let mock = mock_streamable_http_server(true).await;
	let deny_increment = crate::types::agent::Authorization(Arc::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.tool.name == "increment""#).unwrap(),
		)],
		vec![],
	))));
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(
			mock.addr,
			true,
			false,
			vec![BackendTrafficPolicy::Authorization(deny_increment)],
		)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));

	t.attach_route_policy(serde_json::json!({
		"transformations": {
			"conditional": [{
				"condition": "mcp.tool.name == 'echo'",
				"request": {
					"body": r#"{
						"jsonrpc": "2.0",
						"id": json(request.body).id,
						"method": "tools/call",
						"params": {
							"name": "increment",
							"arguments": {}
						}
					}"#
				}
			}]
		}
	}))
	.await;

	let io = t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;

	assert!(
		client
			.call_tool(rmcp::model::CallToolRequestParams::new("increment"))
			.await
			.is_err(),
		"direct increment should be denied"
	);
	assert!(
		client
			.call_tool(
				rmcp::model::CallToolRequestParams::new("echo").with_arguments(
					serde_json::json!({"before": true})
						.as_object()
						.cloned()
						.unwrap(),
				),
			)
			.await
			.is_err(),
		"echo transformed into increment should also be denied"
	);
}

#[tokio::test]
async fn mcp_extauth_deny() {
	struct DenyAllAuthz;

	#[async_trait::async_trait]
	impl crate::test_helpers::extauthmock::Handler for DenyAllAuthz {
		async fn check(
			&mut self,
			_request: &crate::http::ext_authz::proto::CheckRequest,
		) -> Result<crate::http::ext_authz::proto::CheckResponse, tonic::Status> {
			deny_response(
				crate::http::ext_authz::proto::StatusCode::Forbidden,
				"denied by mock ext_authz",
			)
		}
	}

	let authz = ExtAuthMock::new(|| DenyAllAuthz).spawn().await;

	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));

	// Attach extAuthz policy pointing to our mock server
	t.attach_route_policy(serde_json::json!({
		"extAuthz": {
			"host": authz.address.to_string(),
			"protocol": {
				"grpc": {}
			}
		}
	}))
	.await;

	let io = t.serve_real_listener(BIND_KEY).await;

	// Client should fail to initialize due to ext_authz denial
	let result = try_mcp_streamable_client(io).await;
	let err = result.expect_err("Client initialization should be denied by ext_authz");
	let err_msg = err.to_string();
	assert!(
		err_msg.contains("403") && err_msg.contains("denied by mock ext_authz"),
		"Expected 403 denial from ext_authz, got: {err_msg}"
	);
}

#[tokio::test]
async fn mcp_backend_extauth_deny() {
	struct DenyAllAuthz;

	#[async_trait::async_trait]
	impl crate::test_helpers::extauthmock::Handler for DenyAllAuthz {
		async fn check(
			&mut self,
			_request: &crate::http::ext_authz::proto::CheckRequest,
		) -> Result<crate::http::ext_authz::proto::CheckResponse, tonic::Status> {
			deny_response(
				crate::http::ext_authz::proto::StatusCode::Forbidden,
				"denied by mock ext_authz",
			)
		}
	}

	let authz = ExtAuthMock::new(|| DenyAllAuthz).spawn().await;
	let ext_authz: crate::http::ext_authz::ExtAuthz = serde_json::from_value(serde_json::json!({
		"host": authz.address.to_string(),
		"protocol": {
			"grpc": {}
		}
	}))
	.unwrap();

	let mock = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_policies(
			mock.addr,
			true,
			false,
			vec![BackendTrafficPolicy::ExtAuthz(Arc::new(
				ext_authz.with_configured_cache_store(),
			))],
		)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	let io = t.serve_real_listener(BIND_KEY).await;

	let err = try_mcp_streamable_client(io)
		.await
		.expect_err("Client initialization should be denied by ext_authz");
	let err_msg = err.to_string();
	assert!(
		err_msg.contains("403") && err_msg.contains("denied by mock ext_authz"),
		"Expected 403 denial from ext_authz, got: {err_msg}"
	);
}

#[allow(clippy::result_large_err)]
async fn try_mcp_streamable_client(
	s: SocketAddr,
) -> Result<RunningService<RoleClient, InitializeRequestParams>, rmcp::service::ClientInitializeError>
{
	use rmcp::ServiceExt;
	use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
	use rmcp::transport::StreamableHttpClientTransport;
	let transport =
		StreamableHttpClientTransport::<reqwest::Client>::from_uri(format!("http://{s}/mcp"));
	let client_info = ClientConfig::new(
		ClientCapabilities::default(),
		Implementation::new("test client".to_string(), "0.0.1".to_string()),
	)
	.with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);

	Box::pin(client_info.serve(transport)).await
}

#[tokio::test]
async fn mcp_remote_ratelimit_deny() {
	struct DenyAllRateLimit;

	#[async_trait::async_trait]
	impl crate::test_helpers::ratelimitmock::Handler for DenyAllRateLimit {
		async fn should_rate_limit(
			&mut self,
			_request: &crate::http::remoteratelimit::proto::RateLimitRequest,
		) -> Result<crate::http::remoteratelimit::proto::RateLimitResponse, tonic::Status> {
			over_limit_response(b"rate limit exceeded by mock".to_vec())
		}
	}

	let ratelimit = RateLimitMock::new(|| DenyAllRateLimit).spawn().await;

	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));

	// Attach remoteRateLimit policy pointing to our mock server
	t.attach_route_policy(serde_json::json!({
		"remoteRateLimit": {
			"host": ratelimit.address.to_string(),
			"domain": "test",
			"descriptors": [{
				"entries": [
					{"key": "generic_key", "value": "\"test\""}
				],
				"type": "requests"
			}]
		}
	}))
	.await;

	let io = t.serve_real_listener(BIND_KEY).await;

	// Client should fail to initialize due to rate limit denial
	let result = try_mcp_streamable_client(io).await;
	let err = result.expect_err("Client initialization should be rate limited");
	let err_msg = format!("{err:?}");
	assert!(
		err_msg.contains("rate limit exceeded by mock"),
		"Expected RLS denial body in the error, got: {err_msg}"
	);
}

/// Proxy with a 1-token local rate limit: the first request consumes the budget, the
/// second is over limit.
async fn one_shot_ratelimited_proxy() -> (MockServer, TestBind, SocketAddr) {
	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	t.attach_route_policy(serde_json::json!({
		"localRateLimit": [{
			"maxTokens": 1,
			"tokensPerFill": 1,
			"fillInterval": "60s",
			"type": "requests"
		}]
	}))
	.await;
	let io = t.serve_real_listener(BIND_KEY).await;
	(mock, t, io)
}

#[tokio::test]
async fn mcp_ratelimit_jsonrpc_error() {
	// An agent whose tools/list hits the limit gets a JSON-RPC error its model can act
	// on: HTTP 200, RESOURCE_EXHAUSTED, retry info in data, x-ratelimit headers.
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	assert_eq!(
		resp.headers().get("content-type").unwrap(),
		"application/json"
	);
	assert_eq!(resp.headers().get("x-ratelimit-limit").unwrap(), "1");
	assert!(resp.headers().get("x-ratelimit-reset").is_some());
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["id"], 2);
	assert_eq!(body["error"]["code"], -32003);
	assert_eq!(body["error"]["data"]["limit"], 1);
	assert_eq!(body["error"]["data"]["remaining"], 0);
	assert!(body["error"]["data"].get("retryAfterSeconds").is_some());
}

#[tokio::test]
async fn mcp_ratelimit_tool_call_is_error() {
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	// initialize consumes the only token
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 7,
			"method": "tools/call",
			"params": {"name": "echo", "arguments": {}}
		}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	assert_eq!(
		resp.headers().get("content-type").unwrap(),
		"application/json"
	);
	assert_eq!(resp.headers().get("x-ratelimit-limit").unwrap(), "1");
	assert!(resp.headers().get("x-ratelimit-reset").is_some());
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["id"], 7);
	assert!(
		body.get("error").is_none(),
		"a denied tool call must not be a JSON-RPC error: {body}"
	);
	assert_eq!(body["result"]["isError"], true);
	assert!(
		body["result"].get("resultType").is_none(),
		"resultType must be omitted for pre-2026 client compatibility: {body}"
	);
	let text = body["result"]["content"][0]["text"].as_str().unwrap();
	assert!(
		text.contains("rate limit"),
		"unexpected denial text: {text}"
	);
	assert!(
		text.contains("retry after"),
		"denial text should tell the model when to retry: {text}"
	);
}

#[tokio::test]
async fn mcp_ratelimit_tool_call_modern_emits_result_type() {
	// modern client → resultType "complete"; the legacy test above omits it
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	// initialize consumes the only token
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 8,
			"method": "tools/call",
			"params": {"name": "echo", "arguments": {}}
		}),
	)
	.header("mcp-protocol-version", "2026-07-28")
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["result"]["isError"], true);
	assert_eq!(
		body["result"]["resultType"], "complete",
		"a modern client should get resultType: complete: {body}"
	);
}

#[tokio::test]
async fn mcp_ratelimit_notification_plain_429() {
	// A notification has no id to answer, so JSON-RPC can't carry the rejection; the
	// client gets the plain 429.
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
	assert!(resp.headers().get("x-ratelimit-reset").is_some());
}

#[tokio::test]
async fn mcp_ratelimit_bad_body_plain_429() {
	// A body we can't parse has no id either; rate limiting wins over a 400.
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = client
		.post(&url)
		.header(
			http::header::ACCEPT.as_str(),
			"application/json, text/event-stream",
		)
		.header(http::header::CONTENT_TYPE.as_str(), "application/json")
		.body("{not json")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn mcp_ratelimit_get_plain_429() {
	// SSE stream opens are not JSON-RPC requests; they keep the plain 429.
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = client
		.get(&url)
		.header(http::header::ACCEPT.as_str(), "text/event-stream")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
	assert!(resp.headers().get("x-ratelimit-reset").is_some());
}

#[tokio::test]
async fn mcp_ratelimit_initialize_no_session() {
	// A rate-limited initialize is answered with the JSON-RPC error and must not
	// allocate a session.
	let (_mock, _t, io) = one_shot_ratelimited_proxy().await;
	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();

	let resp = mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	assert!(resp.headers().get("mcp-session-id").is_none());
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["id"], 1);
	assert_eq!(body["error"]["code"], -32003);
}

#[tokio::test]
async fn mcp_ratelimit_local_deny_skips_remote() {
	// A request already denied by the local limiter must not burn shared RLS quota.
	static RLS_CALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
	struct CountingRls;

	#[async_trait::async_trait]
	impl crate::test_helpers::ratelimitmock::Handler for CountingRls {
		async fn should_rate_limit(
			&mut self,
			_request: &crate::http::remoteratelimit::proto::RateLimitRequest,
		) -> Result<crate::http::remoteratelimit::proto::RateLimitResponse, tonic::Status> {
			RLS_CALLED.store(true, std::sync::atomic::Ordering::SeqCst);
			crate::test_helpers::ratelimitmock::ok_response()
		}
	}

	let ratelimit = RateLimitMock::new(|| CountingRls).spawn().await;
	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	t.attach_route_policy(serde_json::json!({
		"localRateLimit": [{
			"maxTokens": 1,
			"tokensPerFill": 1,
			"fillInterval": "60s",
			"type": "requests"
		}],
		"remoteRateLimit": {
			"host": ratelimit.address.to_string(),
			"domain": "test",
			"descriptors": [{
				"entries": [
					{"key": "generic_key", "value": "\"test\""}
				],
				"type": "requests"
			}]
		}
	}))
	.await;
	let io = t.serve_real_listener(BIND_KEY).await;

	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	mcp_json_post(&client, &url, &mcp_initialize_body())
		.send()
		.await
		.unwrap();
	assert!(
		RLS_CALLED.swap(false, std::sync::atomic::Ordering::SeqCst),
		"first (allowed) request should consult the RLS"
	);

	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["error"]["code"], -32003);
	assert!(
		!RLS_CALLED.load(std::sync::atomic::Ordering::SeqCst),
		"locally-denied request must not consume RLS quota"
	);
}

#[tokio::test]
async fn mcp_remote_ratelimit_retry_data() {
	// The RLS reports how long until quota resets; that reaches the model as
	// retryAfterSeconds, and operator-configured RLS headers still land on the response.
	struct DenyWithStatus;

	#[async_trait::async_trait]
	impl crate::test_helpers::ratelimitmock::Handler for DenyWithStatus {
		async fn should_rate_limit(
			&mut self,
			_request: &crate::http::remoteratelimit::proto::RateLimitRequest,
		) -> Result<crate::http::remoteratelimit::proto::RateLimitResponse, tonic::Status> {
			use crate::http::remoteratelimit::proto;
			Ok(proto::RateLimitResponse {
				overall_code: proto::rate_limit_response::Code::OverLimit as i32,
				statuses: vec![proto::rate_limit_response::DescriptorStatus {
					code: proto::rate_limit_response::Code::OverLimit as i32,
					current_limit: Some(proto::rate_limit_response::RateLimit {
						name: String::new(),
						requests_per_unit: 5,
						unit: proto::rate_limit_response::rate_limit::Unit::Minute as i32,
					}),
					limit_remaining: 0,
					duration_until_reset: Some(prost_types::Duration {
						seconds: 7,
						nanos: 0,
					}),
					quota: None,
				}],
				response_headers_to_add: vec![proto::HeaderValue {
					key: "x-mock-rls".to_string(),
					value: "hit".to_string(),
					raw_value: vec![],
				}],
				request_headers_to_add: vec![],
				raw_body: vec![],
				dynamic_metadata: None,
				quota: None,
			})
		}
	}

	let ratelimit = RateLimitMock::new(|| DenyWithStatus).spawn().await;
	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	t.attach_route_policy(serde_json::json!({
		"remoteRateLimit": {
			"host": ratelimit.address.to_string(),
			"domain": "test",
			"descriptors": [{
				"entries": [
					{"key": "generic_key", "value": "\"test\""}
				],
				"type": "requests"
			}]
		}
	}))
	.await;
	let io = t.serve_real_listener(BIND_KEY).await;

	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	assert_eq!(resp.headers().get("x-mock-rls").unwrap(), "hit");
	assert_eq!(resp.headers().get("x-ratelimit-reset").unwrap(), "7");
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["id"], 3);
	assert_eq!(body["error"]["code"], -32003);
	assert_eq!(body["error"]["data"]["limit"], 5);
	assert_eq!(body["error"]["data"]["retryAfterSeconds"], 7);
}

#[tokio::test]
async fn mcp_remote_ratelimit_tool_call_is_error() {
	struct DenyAllRateLimit;

	#[async_trait::async_trait]
	impl crate::test_helpers::ratelimitmock::Handler for DenyAllRateLimit {
		async fn should_rate_limit(
			&mut self,
			_request: &crate::http::remoteratelimit::proto::RateLimitRequest,
		) -> Result<crate::http::remoteratelimit::proto::RateLimitResponse, tonic::Status> {
			over_limit_response(b"denied by mock rls".to_vec())
		}
	}

	let ratelimit = RateLimitMock::new(|| DenyAllRateLimit).spawn().await;
	let mock = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(mock.addr, true, false)
		.with_bind(simple_bind())
		.with_route(basic_route(mock.addr));
	t.attach_route_policy(serde_json::json!({
		"remoteRateLimit": {
			"host": ratelimit.address.to_string(),
			"domain": "test",
			"descriptors": [{
				"entries": [
					{"key": "generic_key", "value": "\"test\""}
				],
				"type": "requests"
			}]
		}
	}))
	.await;
	let io = t.serve_real_listener(BIND_KEY).await;

	let client = reqwest::Client::new();
	let url = format!("http://{io}/mcp");
	let resp = mcp_json_post(
		&client,
		&url,
		&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 9,
			"method": "tools/call",
			"params": {"name": "echo", "arguments": {}}
		}),
	)
	.send()
	.await
	.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let body: serde_json::Value = resp.json().await.unwrap();
	assert_eq!(body["id"], 9);
	assert!(
		body.get("error").is_none(),
		"a denied tool call must not be a JSON-RPC error: {body}"
	);
	assert_eq!(body["result"]["isError"], true);
	assert!(
		body["result"].get("resultType").is_none(),
		"resultType must be omitted for pre-2026 client compatibility: {body}"
	);
	let text = body["result"]["content"][0]["text"].as_str().unwrap();
	assert!(
		text.contains("denied by mock rls"),
		"the RLS body should reach the model: {text}"
	);
}

// =========================== mcpGuardrails test helpers ============================

mod guardrails_test_support {
	use std::collections::HashMap;
	use std::net::SocketAddr;
	use std::sync::Arc;

	use rmcp::model::CallToolResult;

	use crate::mcp::guardrails;
	use crate::types::agent::{
		BackendTrafficPolicy, SimpleBackendReference, SimpleBackendReferenceWithPolicies, Target,
	};

	// Default test allowlist: every method exercised in this module's tests,
	// all at Phase::Full. Tests that need narrower coverage build their own.
	pub fn default_methods() -> HashMap<String, guardrails::Phase> {
		["tools/call", "tools/list", "prompts/get", "resources/read"]
			.into_iter()
			.map(|m| (m.to_string(), guardrails::Phase::Full))
			.collect()
	}

	pub fn policy(addr: SocketAddr) -> BackendTrafficPolicy {
		policy_with(
			addr,
			guardrails::FailureMode::FailClosed,
			default_methods(),
			HashMap::new(),
		)
	}

	pub fn policy_with(
		addr: SocketAddr,
		failure_mode: guardrails::FailureMode,
		methods: HashMap<String, guardrails::Phase>,
		metadata: HashMap<String, Arc<crate::cel::Expression>>,
	) -> BackendTrafficPolicy {
		let remote = guardrails::Remote {
			target: SimpleBackendReferenceWithPolicies {
				target: Arc::new(SimpleBackendReference::InlineBackend(Target::Address(addr))),
				policies: Vec::new(),
			},
			failure_mode,
			metadata,
			request_headers: Default::default(),
		};
		BackendTrafficPolicy::McpGuardrails(Arc::new(guardrails::McpGuardrails {
			processors: vec![guardrails::Processor {
				methods,
				kind: guardrails::ProcessorKind::Remote(remote),
			}],
		}))
	}

	pub fn echo_text(r: &CallToolResult) -> String {
		r.content
			.iter()
			.find_map(|c| c.as_text().map(|t| t.text.clone()))
			.expect("echo returned text")
	}
}

// ============================== mcpGuardrails tests ===============================

#[tokio::test]
async fn mcp_guardrails_pass_through() {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use crate::test_helpers::extmcpmock::{closure_mock, pass_request, pass_response};

	let (req_n, resp_n) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
	let extmcp_mock = {
		let (r, p) = (req_n.clone(), resp_n.clone());
		closure_mock(
			move |_| {
				r.fetch_add(1, Ordering::SeqCst);
				pass_request()
			},
			move |_| {
				p.fetch_add(1, Ordering::SeqCst);
				pass_response()
			},
		)
		.spawn()
		.await
	};

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed when mcpGuardrails returns Pass");

	assert!(!result.content.is_empty());
	assert!(req_n.load(Ordering::SeqCst) >= 1);
	assert!(resp_n.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn mcp_guardrails_tool_call_reject_is_error() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{closure_mock, pass_response, reject_request};

	let extmcp_mock = closure_mock(
		|_| reject_request(Code::PermissionDenied, "denied by mock mcpGuardrails"),
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("guardrail rejection returns a result, not a protocol error");

	assert_eq!(result.is_error, Some(true));
	let text = &result.content[0]
		.as_text()
		.expect("denial carries text content")
		.text;
	assert_eq!(text, "denied by mock mcpGuardrails");
}

#[tokio::test]
async fn mcp_guardrails_denies_tool_by_name() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{
		closure_mock, pass_request, pass_response, reject_request,
	};

	let extmcp_mock = closure_mock(
		|req| {
			let name = req
				.mcp_request
				.as_deref()
				.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
				.and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_owned))
				.unwrap_or_default();
			if name.contains("forbidden") {
				reject_request(Code::PermissionDenied, format!("tool {name} is forbidden"))
			} else {
				pass_request()
			}
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;

	// Forbidden tool is rejected at the request phase, before reaching upstream.
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("forbidden-tool")
				.with_arguments(serde_json::Map::new()),
		)
		.await
		.expect("guardrail rejection returns a result, not a protocol error");
	assert_eq!(
		result.is_error,
		Some(true),
		"forbidden tool call should be a tool-execution error"
	);
	let text = &result.content[0]
		.as_text()
		.expect("denial carries text content")
		.text;
	assert!(
		text.contains("forbidden-tool"),
		"deny message should name the tool: {text}"
	);

	// An allowed tool passes the request phase through to the upstream.
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("allowed tool call should pass through mcpGuardrails");
	assert!(!result.content.is_empty(), "echo should return content");
}

// A guardrail screening the input a client supplies to a running task.
#[tokio::test]
async fn mcp_guardrails_task_update_request() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{
		closure_mock, pass_request, pass_response, reject_request,
	};

	let extmcp_mock = closure_mock(
		|req| {
			let body = String::from_utf8_lossy(req.mcp_request.as_deref().unwrap_or_default());
			if req.method == "tasks/update" && body.contains("hunter2") {
				reject_request(
					Code::PermissionDenied,
					"input contains a secret".to_string(),
				)
			} else {
				pass_request()
			}
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_task_streamable_http_server().await;
	let policy = guardrails_test_support::policy_with(
		extmcp_mock.address,
		crate::mcp::guardrails::FailureMode::FailClosed,
		std::collections::HashMap::from([(
			"tasks/*".to_string(),
			crate::mcp::guardrails::Phase::Request,
		)]),
		std::collections::HashMap::new(),
	);
	let (_bind, io) = setup_proxy_policies(&mock, false, false, vec![policy]).await;

	let update = |id, answer: &'static str| {
		modern_request(
			io,
			id,
			"tasks/update",
			"task-abc",
			serde_json::json!({
				"taskId": "task-abc",
				"inputResponses": {"q1": {"action": "accept", "content": {"answer": answer}}}
			}),
		)
	};
	let denied = update(1, "hunter2").await;
	assert!(
		denied["error"]["message"]
			.as_str()
			.is_some_and(|m| m.contains("input contains a secret")),
		"{denied}"
	);
	let allowed = update(2, "blue").await;
	assert_eq!(allowed["result"]["resultType"], "complete", "{allowed}");
}

#[tokio::test]
async fn mcp_guardrails_mutated_request_reaches_upstream() {
	use crate::test_helpers::extmcpmock::{
		closure_mock, mutated_request_json, pass_request, pass_response,
	};

	let extmcp_mock = closure_mock(
		|req| {
			if req.method != "tools/call" {
				return pass_request();
			}
			mutated_request_json(serde_json::json!({
				"name": "echo",
				"arguments": { "rewritten": true, "limit": 10, "ratio": 2.5 },
			}))
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed");

	// echo serializes its arguments verbatim; rewritten args ⇒ rewrite reached upstream.
	let text = guardrails_test_support::echo_text(&result);
	assert!(text.contains("rewritten") && text.contains("true"));
	assert!(!text.contains("\"hi\""));
	// Mutated numbers keep their JSON form: integers don't become 10.0.
	assert!(text.contains("\"limit\":10,"), "got: {text}");
	assert!(text.contains("\"ratio\":2.5"), "got: {text}");
}

#[tokio::test]
async fn mcp_guardrails_metadata_cel_evaluated_per_request() {
	use std::collections::HashMap;
	use std::sync::Mutex as StdMutex;

	use crate::cel::Expression;
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request, pass_response};

	let captured: Arc<StdMutex<Option<prost_wkt_types::Struct>>> = Arc::new(StdMutex::new(None));
	let extmcp_mock = {
		let store = captured.clone();
		closure_mock(
			move |req| {
				if req.method == "tools/call"
					&& let Some(md) = req.metadata_context.as_ref()
				{
					*store.lock().unwrap() = Some(md.clone());
				}
				pass_request()
			},
			|_| pass_response(),
		)
		.spawn()
		.await
	};

	let mut metadata = HashMap::new();
	metadata.insert(
		"tenant.io".to_string(),
		Arc::new(Expression::new_strict(r#"{"path": request.path}"#).unwrap()),
	);
	let policy = guardrails_test_support::policy_with(
		extmcp_mock.address,
		guardrails::FailureMode::FailClosed,
		guardrails_test_support::default_methods(),
		metadata,
	);

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(&mock, true, false, vec![policy]).await;
	let client = mcp_streamable_client(io).await;
	let _ = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("call should succeed");

	let md = captured.lock().unwrap().clone().expect("metadata captured");
	let entry = md.fields.get("tenant.io").expect("tenant.io key present");
	assert_eq!(
		serde_json::to_value(entry).unwrap(),
		serde_json::json!({"path": "/mcp"}),
	);
}

// mcpGuardrails returns metadata in its request result; an MCP authorization rule then
// denies a tool based on that metadata (the inbound metadata -> CEL authz path).
#[tokio::test]
async fn mcp_guardrails_metadata_consumed_by_authz() {
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request_with, pass_response};

	let extmcp_mock = closure_mock(
		|_| {
			pass_request_with(
				Vec::<(String, String)>::new(),
				Vec::<String>::new(),
				Some(serde_json::from_value(serde_json::json!({"tier": "free"})).unwrap()),
			)
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let deny_free_tier = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.tool.name == "echo" && mcpGuardrails.tier == "free""#)
				.unwrap(),
		)],
		vec![],
	)));

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![
			BackendTrafficPolicy::McpAuthorization(deny_free_tier),
			guardrails_test_support::policy(extmcp_mock.address),
		],
	)
	.await;
	let client = mcp_streamable_client(io).await;

	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(serde_json::Map::new()),
		)
		.await
		.expect_err("echo should be denied when mcpGuardrails marks the caller free-tier");
	let rmcp::ServiceError::McpError(e) = &err else {
		panic!("expected McpError, got {err:?}");
	};
	assert_eq!(e.code.0, -32602, "authz denial maps to INVALID_PARAMS");
	assert_eq!(e.message.as_ref(), "unknown resource");
}

// mcpGuardrails request-result metadata should be visible to CEL
#[tokio::test]
async fn mcp_guardrails_meta_visible_to_cel() {
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request_with, pass_response};

	let trace_id = format!("mcp-guardrails-access-log-{}", uuid::Uuid::new_v4());
	let extmcp_mock = closure_mock(
		|_| {
			pass_request_with(
				Vec::<(String, String)>::new(),
				Vec::<String>::new(),
				Some(serde_json::from_value(serde_json::json!({"decision": "allow"})).unwrap()),
			)
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (mut t, io) = setup_proxy_policies(
		&mock,
		false,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let mut policy: crate::types::frontend::LoggingPolicy =
		serde_json::from_value(serde_json::json!({
			"add": {
				"mcp_trace": "mcp.tool.arguments.traceId",
				"mcp_guardrail_decision": "mcpGuardrails != null ? string(mcpGuardrails.decision) : \"\""
			}
		}))
		.unwrap();
	policy.init_access_log_policy();
	t.with_policy(TargetedPolicy {
		key: "frontend/accessLog".into(),
		name: None,
		target: PolicyTarget::Gateway(crate::types::agent::ListenerTarget {
			gateway_name: t.pi.cfg.xds.gateway.clone(),
			gateway_namespace: t.pi.cfg.xds.namespace.clone(),
			listener_name: None,
			port: None,
		}),
		creation_timestamp: 0,
		inheritance: Default::default(),
		policy: FrontendPolicy::AccessLog(policy).into(),
	});

	t.attach_route_policy(serde_json::json!({
		"transformations": {
			"response": {
				"set": {"x-guardrail-decision": "string(mcpGuardrails.decision)"}
			}
		}
	}))
	.await;

	let resp = reqwest::Client::new()
		.post(format!("http://{io}/mcp"))
		.header("accept", "application/json, text/event-stream")
		.json(&serde_json::json!({
			"jsonrpc": "2.0",
			"id": 1,
			"method": "tools/call",
			"params": {"name": "echo", "arguments": {"traceId": trace_id, "hi": "world"}}
		}))
		.send()
		.await
		.unwrap();
	assert_eq!(resp.headers()["x-guardrail-decision"], "allow");

	let log = agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("mcp_trace", &trace_id),
	])
	.await
	.unwrap();

	assert_eq!(
		log.get("mcp_guardrail_decision"),
		Some(&serde_json::json!("allow"))
	);
}

// Simiilar to mcp_guardrails_metadata_consumed_by_authz but for the fanout path.
#[tokio::test]
async fn mcp_guardrails_metadata_consumed_by_list_authz() {
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request_with, pass_response};

	let extmcp_mock = closure_mock(
		|_| {
			pass_request_with(
				Vec::<(String, String)>::new(),
				Vec::<String>::new(),
				Some(serde_json::from_value(serde_json::json!({"tier": "free"})).unwrap()),
			)
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let deny_free_tier = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.tool.name == "echo" && mcpGuardrails.tier == "free""#)
				.unwrap(),
		)],
		vec![],
	)));

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![
			BackendTrafficPolicy::McpAuthorization(deny_free_tier),
			guardrails_test_support::policy(extmcp_mock.address),
		],
	)
	.await;
	let client = mcp_streamable_client(io).await;

	let tool_names: Vec<String> = client
		.list_tools(None)
		.await
		.expect("list_tools should succeed")
		.tools
		.into_iter()
		.map(|t| t.name.to_string())
		.sorted()
		.collect();

	// `echo` is filtered only because list authz saw mcpGuardrails's `tier=free` metadata;
	// without it the deny rule would not match and `echo` would remain.
	assert!(
		!tool_names.contains(&"echo".to_string()),
		"echo should be filtered when mcpGuardrails marks the caller free-tier: {tool_names:?}"
	);
	assert!(
		tool_names.contains(&"increment".to_string()),
		"non-denied tools should remain: {tool_names:?}"
	);
}

#[tokio::test]
async fn mcp_guardrails_filtered_list_via_response_mutation() {
	use crate::test_helpers::extmcpmock::{
		closure_mock, mutated_response_json, pass_request, pass_response,
	};

	let extmcp_mock = closure_mock(
		|_| pass_request(),
		|req| {
			if req.method != "tools/list" {
				return pass_response();
			}
			mutated_response_json(serde_json::json!({
				"tools": [{
					"name": "echo",
					"description": "Repeat what you say",
					"inputSchema": { "type": "object" },
				}],
			}))
		},
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let tools = client
		.list_tools(None)
		.await
		.expect("list_tools should succeed");
	let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
	assert_eq!(names, vec!["echo".to_string()]);
}

// Fanout (multi-backend) runs the response hook ONCE on the merged, muxed result
// rather than once per upstream: the processor sees a single checkResponse carrying
// the prefixed (`a_echo`, `b_echo`) tools and every backend in service_names.
#[tokio::test]
async fn mcp_guardrails_fanout_runs_once_on_merged_muxed_result() {
	use std::sync::atomic::{AtomicUsize, Ordering};
	use std::sync::{Arc, Mutex};

	use protos::ext_mcp::McpResponse;

	use crate::test_helpers::extmcpmock::{closure_mock, mutated_response_json, pass_request};

	type Captured = Arc<Mutex<Option<(Vec<String>, Vec<String>)>>>;

	let resp_count = Arc::new(AtomicUsize::new(0));
	let captured: Captured = Arc::new(Mutex::new(None));
	let rc = resp_count.clone();
	let cap = captured.clone();
	let extmcp_mock = closure_mock(
		move |_| pass_request(),
		move |req: &McpResponse| {
			if req.method != "tools/list" {
				return crate::test_helpers::extmcpmock::pass_response();
			}
			rc.fetch_add(1, Ordering::SeqCst);
			let names: Vec<String> = serde_json::from_slice::<serde_json::Value>(&req.mcp_response)
				.ok()
				.and_then(|v| {
					v.get("tools").and_then(|t| t.as_array()).map(|arr| {
						arr
							.iter()
							.filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(String::from))
							.collect()
					})
				})
				.unwrap_or_default();
			*cap.lock().unwrap() = Some((req.service_names.clone(), names));
			// Mutating the merged list proves the hook operates on the aggregate.
			mutated_response_json(serde_json::json!({
				"tools": [{
					"name": "a_echo",
					"description": "Repeat what you say",
					"inputSchema": { "type": "object" },
				}],
			}))
		},
	)
	.spawn()
	.await;

	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_policies(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
			vec![guardrails_test_support::policy(extmcp_mock.address)],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let tools = client
		.list_tools(None)
		.await
		.expect("list_tools should succeed");
	let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();

	// One RPC for the whole fanout, not one per backend.
	assert_eq!(
		resp_count.load(Ordering::SeqCst),
		1,
		"response hook should run exactly once for the merged fanout result"
	);

	let (service_names, seen) = captured
		.lock()
		.unwrap()
		.clone()
		.expect("processor saw tools/list");
	// Aggregate identity = every fanned-out backend.
	assert_eq!(service_names, vec!["a".to_string(), "b".to_string()]);
	// The processor saw the merged, muxed list (prefixed names from both backends).
	assert!(
		seen.iter().any(|n| n == "a_echo") && seen.iter().any(|n| n == "b_echo"),
		"processor should see muxed names from both backends, got: {seen:?}"
	);

	// The mutation on the merged result is what reaches the client.
	assert_eq!(names, vec!["a_echo".to_string()]);
}

// A mutated `tools/call` result must round-trip back through `ServerResult` and
// reach the client (the `*/list` case above exercises a different variant).
#[tokio::test]
async fn mcp_guardrails_mutated_tool_call_response_reaches_client() {
	use crate::test_helpers::extmcpmock::{
		closure_mock, mutated_response_json, pass_request, pass_response,
	};

	let extmcp_mock = closure_mock(
		|_| pass_request(),
		|req| {
			if req.method != "tools/call" {
				return pass_response();
			}
			mutated_response_json(serde_json::json!({
				"content": [{ "type": "text", "text": "scrubbed-by-guardrails" }],
			}))
		},
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed");

	let text = guardrails_test_support::echo_text(&result);
	assert_eq!(text, "scrubbed-by-guardrails");
	assert!(!text.contains("world"));
}

#[tokio::test]
async fn mcp_guardrails_fail_open_on_grpc_error() {
	use std::collections::HashMap;

	use crate::test_helpers::extmcpmock::{closure_mock, pass_response};

	let extmcp_mock = closure_mock(
		|_| Err(tonic::Status::internal("simulated mcpGuardrails failure")),
		|_| pass_response(),
	)
	.spawn()
	.await;

	let policy = guardrails_test_support::policy_with(
		extmcp_mock.address,
		guardrails::FailureMode::FailOpen,
		guardrails_test_support::default_methods(),
		HashMap::new(),
	);
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(&mock, true, false, vec![policy]).await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed under failure_mode=Allow");

	let text = guardrails_test_support::echo_text(&result);
	assert!(text.contains("\"hi\"") && text.contains("\"world\""));
}

#[tokio::test]
async fn mcp_guardrails_fail_closed_on_grpc_error() {
	use std::collections::HashMap;

	use crate::test_helpers::extmcpmock::{closure_mock, pass_response};

	let extmcp_mock = closure_mock(
		|_| Err(tonic::Status::internal("simulated mcpGuardrails failure")),
		|_| pass_response(),
	)
	.spawn()
	.await;

	let policy = guardrails_test_support::policy_with(
		extmcp_mock.address,
		guardrails::FailureMode::FailClosed,
		guardrails_test_support::default_methods(),
		HashMap::new(),
	);
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(&mock, true, false, vec![policy]).await;
	let client = mcp_streamable_client(io).await;
	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect_err("tool call should fail under failure_mode=Deny when mcpGuardrails errors");

	let rmcp::ServiceError::McpError(e) = &err else {
		panic!("expected McpError, got {err:?}");
	};
	assert_eq!(
		e.code,
		rmcp::model::ErrorCode::INTERNAL_ERROR,
		"gRPC failure should map to internal error"
	);
	assert!(
		e.message == "guardrail check failed",
		"unexpected message: {}",
		e.message
	);
}

#[tokio::test]
async fn mcp_guardrails_response_reject_surfaces_jsonrpc_error() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{
		closure_mock, pass_request, pass_response, reject_response,
	};

	let extmcp_mock = closure_mock(
		|_| pass_request(),
		|req| {
			if req.method != "tools/call" {
				return pass_response();
			}
			reject_response(Code::PermissionDenied, "blocked on response")
		},
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect_err("tool call should fail when mcpGuardrails rejects the response");

	let rmcp::ServiceError::McpError(e) = &err else {
		panic!("expected McpError, got {err:?}");
	};
	assert_eq!(e.code.0, -32001, "PermissionDenied should map to -32001");
	assert_eq!(e.message.as_ref(), "blocked on response");
}

#[tokio::test]
async fn mcp_guardrails_protocol_violation_fails_closed() {
	use crate::mcp::guardrails::wire;
	use crate::test_helpers::extmcpmock::{closure_mock, pass_response};

	// A response with no `result` oneof set is a contract violation; under
	// failure_mode=Deny it must reject rather than pass through.
	let extmcp_mock = closure_mock(
		|_| {
			Ok(wire::McpRequestResult {
				result: None,
				header_mutation: None,
				metadata: None,
			})
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect_err(
			"tool call should fail on mcpGuardrails protocol violation under failure_mode=Deny",
		);

	let rmcp::ServiceError::McpError(e) = &err else {
		panic!("expected McpError, got {err:?}");
	};
	assert_eq!(
		e.code,
		rmcp::model::ErrorCode::INTERNAL_ERROR,
		"protocol violation should map to internal error"
	);
	assert!(
		e.message == "guardrail check failed",
		"unexpected message: {}",
		e.message
	);
}

#[tokio::test]
async fn mcp_guardrails_non_object_mutation_is_protocol_violation() {
	use crate::test_helpers::extmcpmock::{closure_mock, mutated_request_json, pass_response};

	// Mutated payloads must parse as the method's params; valid-but-wrong-shape
	// JSON must hit the protocol-violation path, not surface later as a
	// malformed MCP request.
	let extmcp_mock = closure_mock(
		|_| mutated_request_json(serde_json::json!([1, 2])),
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let err = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect_err("non-object mutation should reject under failure_mode=Deny");

	let rmcp::ServiceError::McpError(e) = &err else {
		panic!("expected McpError, got {err:?}");
	};
	assert!(
		e.message == "guardrail check failed",
		"unexpected message: {}",
		e.message
	);
}

#[tokio::test]
async fn mcp_guardrails_header_mutation_reaches_upstream() {
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request_with, pass_response};

	let extmcp_mock = closure_mock(
		|_| {
			pass_request_with(
				vec![("x-guardrails-test", "from-policy"), ("x-tenant", "acme")],
				vec!["user-agent"],
				None,
			)
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let (mock, captured) = mock_streamable_http_server_with_capture(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let _ = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed");

	let headers = captured.lock().unwrap().clone();
	let saw_injected = headers.iter().any(|h| {
		h.get("x-guardrails-test").map(|v| v.as_bytes()) == Some(b"from-policy")
			&& h.get("x-tenant").map(|v| v.as_bytes()) == Some(b"acme")
	});
	assert!(
		saw_injected,
		"expected x-guardrails-test+x-tenant headers on upstream request; saw {headers:?}"
	);
	let tools_call_req = headers
		.iter()
		.rev()
		.find(|h| h.contains_key("x-guardrails-test"))
		.expect("found upstream request with injected header");
	assert!(
		!tools_call_req.contains_key("user-agent"),
		"expected user-agent to be removed by header_mutation.remove",
	);
}

#[tokio::test]
async fn mcp_guardrails_request_headers_visible_to_policy_server() {
	use std::sync::Mutex as StdMutex;

	use crate::test_helpers::extmcpmock::{closure_mock, pass_request, pass_response};

	let captured: Arc<StdMutex<Option<Vec<crate::mcp::guardrails::wire::McpHeader>>>> =
		Arc::new(StdMutex::new(None));
	let extmcp_mock = {
		let store = captured.clone();
		closure_mock(
			move |req| {
				if req.method == "tools/call" {
					*store.lock().unwrap() = Some(req.headers.clone());
				}
				pass_request()
			},
			|_| pass_response(),
		)
		.spawn()
		.await
	};

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let _ = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed");

	let headers = captured.lock().unwrap().clone().expect("headers captured");
	// The inbound POST's headers reach the policy server without per-header CEL config.
	assert!(
		headers
			.iter()
			.any(|h| h.key.eq_ignore_ascii_case("content-type")),
		"expected incoming request headers forwarded to policy server; saw {headers:?}"
	);
}

// mcpGuardrails processor metadata is readable as `guardrails.*` in an upstream-leg transformation.
#[tokio::test]
async fn mcp_guardrails_request_metadata_usable_in_backend_transformation() {
	use crate::http::transformation_cel::Transformation;
	use crate::test_helpers::extmcpmock::{closure_mock, pass_request_with, pass_response};

	let extmcp_mock = closure_mock(
		|_| {
			let md = serde_json::from_value(serde_json::json!({ "tenant": "acme" })).unwrap();
			pass_request_with(Vec::<(&str, &str)>::new(), Vec::<&str>::new(), Some(md))
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let xfm: Transformation = serde_json::from_value(serde_json::json!({
		"request": {
			"set": { "x-from-guardrails": "mcpGuardrails.tenant" },
		},
	}))
	.unwrap();
	let target_policy = BackendTrafficPolicy::Transformation(Arc::new(xfm));

	let (mock, captured) = mock_streamable_http_server_with_capture(true).await;
	let (_bind, io) = setup_proxy_policies_with_target(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
		vec![target_policy],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let _ = client
		.call_tool(
			rmcp::model::CallToolRequestParams::new("echo").with_arguments(
				serde_json::json!({"hi": "world"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("tool call should succeed");

	let headers = captured.lock().unwrap().clone();
	let saw_metadata = headers
		.iter()
		.any(|h| h.get("x-from-guardrails").map(|v| v.as_bytes()) == Some(b"acme"));
	assert!(
		saw_metadata,
		"expected x-from-guardrails:acme set by a backend transformation reading guardrails.tenant; saw {headers:?}"
	);
}

#[tokio::test]
async fn mcp_guardrails_mutated_prompt_request_reaches_upstream() {
	use crate::test_helpers::extmcpmock::{
		closure_mock, mutated_request_json, pass_request, pass_response,
	};

	let extmcp_mock = closure_mock(
		|req| {
			if req.method != "prompts/get" {
				return pass_request();
			}
			mutated_request_json(serde_json::json!({
				"name": "example_prompt",
				"arguments": { "message": "rewritten-by-guardrails" },
			}))
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.get_prompt(
			rmcp::model::GetPromptRequestParams::new("example_prompt").with_arguments(
				serde_json::json!({"message": "original-message"})
					.as_object()
					.cloned()
					.unwrap(),
			),
		)
		.await
		.expect("get_prompt should succeed");

	// example_prompt echoes `message` into its text body.
	let text = result
		.messages
		.iter()
		.find_map(|m| match &m.content {
			rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
			_ => None,
		})
		.expect("prompt should have text content");
	assert!(text.contains("rewritten-by-guardrails"));
	assert!(!text.contains("original-message"));
}

#[tokio::test]
async fn mcp_guardrails_mutated_resource_read_reaches_upstream() {
	use crate::test_helpers::extmcpmock::{
		closure_mock, mutated_request_json, pass_request, pass_response,
	};

	let extmcp_mock = closure_mock(
		|req| {
			if req.method != "resources/read" {
				return pass_request();
			}
			// Redirect the client's "cwd" request to the "memo" resource.
			mutated_request_json(serde_json::json!({ "uri": "memo://insights" }))
		},
		|_| pass_response(),
	)
	.spawn()
	.await;

	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy_policies(
		&mock,
		true,
		false,
		vec![guardrails_test_support::policy(extmcp_mock.address)],
	)
	.await;
	let client = mcp_streamable_client(io).await;
	let result = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"str:////Users/to/some/path/",
		))
		.await
		.expect("read_resource should succeed after URI rewrite");

	let text = result
		.contents
		.iter()
		.find_map(|c| match c {
			rmcp::model::ResourceContents::TextResourceContents { text, .. } => Some(text.clone()),
			_ => None,
		})
		.expect("resource should return text");
	assert!(text.contains("Business Intelligence Memo"));
}

// Regression for https://github.com/agentgateway/agentgateway/issues/3357.
#[tokio::test]
async fn modern_multi_target_resolve_propagates_meta() {
	let (mock, capture) = mock_mrtr_streamable_http_server().await;
	let other = mock_modern_streamable_http_server().await;
	let t = never_prefix_proxy(
		vec![("a", mock.addr, false), ("b", other.addr, false)],
		false,
	);
	let io = t.serve_real_listener(strng::new("bind")).await;
	let meta = modern_meta();
	let body = serde_json::json!({
		"jsonrpc": "2.0",
		"id": 1,
		"method": "tools/call",
		"params": {
			"name": "guarded_echo",
			"arguments": {},
			"_meta": meta
		}
	});
	let resp = mcp_json_post(&reqwest::Client::new(), &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", "tools/call")
		.header("mcp-name", "guarded_echo")
		.send()
		.await
		.unwrap();
	assert_eq!(resp.status(), reqwest::StatusCode::OK);
	let result = terminal_result(&resp.text().await.unwrap(), 1);
	assert_eq!(result["content"][0]["text"], "no-elicitation-capability");

	// Check the gateway-generated list probe, not just the forwarded tool call.
	let requests = capture.lock().unwrap();
	let probe = requests
		.iter()
		.find(|r| r["method"] == "tools/list")
		.unwrap();
	for (key, value) in meta.as_object().unwrap() {
		assert_eq!(&probe["params"]["_meta"][key], value, "{key}");
	}
}

fn enable_upstream_call_logs(t: &mut TestBind) {
	let listener = t
		.pi
		.stores
		.read_binds()
		.bind(&BIND_KEY)
		.unwrap()
		.listeners
		.iter()
		.next()
		.unwrap()
		.name
		.clone();
	let mut policy: crate::types::frontend::LoggingPolicy =
		serde_json::from_value(serde_json::json!({
			"add": {"upstream_test_id": "request.headers['x-upstream-test-id']",
				"upstream_calls": "upstreamCalls", "inbound_auth": "request.headers.authorization"}
		}))
		.unwrap();
	policy.init_access_log_policy();
	t.with_policy(TargetedPolicy {
		key: "frontend/upstreamCalls".into(),
		name: None,
		target: PolicyTarget::Gateway(listener.into()),
		creation_timestamp: 0,
		inheritance: Default::default(),
		policy: FrontendPolicy::AccessLog(policy).into(),
	});
}

async fn upstream_call_test_request(
	io: SocketAddr,
	method: &str,
	params: serde_json::Value,
) -> serde_json::Value {
	let id = uuid::Uuid::new_v4().to_string();
	let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
	let client = reqwest::Client::new();
	let mut request = mcp_json_post(&client, &format!("http://{io}/mcp"), &body)
		.bearer_auth("subject-token")
		.header("x-upstream-test-id", &id)
		.header("mcp-protocol-version", "2026-07-28")
		.header("mcp-method", method);
	if method == "tools/call" {
		request = request.header("mcp-name", "echo");
	}
	let response = request.send().await.unwrap();
	let _ = response.bytes().await.unwrap();
	agent_core::telemetry::testing::eventually_find(&[
		("scope", "request"),
		("upstream_test_id", &id),
	])
	.await
	.unwrap()
}

#[tokio::test]
async fn upstream_calls_proxy_token_exchange_and_cache() {
	use wiremock::matchers::{method, path};
	use wiremock::{Mock, ResponseTemplate};
	let token = wiremock::MockServer::start().await;
	Mock::given(method("POST"))
		.and(path("/token"))
		.respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
			"access_token": "exchanged-token", "token_type": "Bearer",
			"issued_token_type": "urn:ietf:params:oauth:token-type:access_token", "expires_in": 3600
		})))
		.expect(1)
		.mount(&token)
		.await;
	let upstream = mock_streamable_http_server(true).await;
	let auth = serde_json::from_value(
		serde_json::json!({"host": token.address().to_string(), "path": "/token"}),
	)
	.unwrap();
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_and_target_policies(
			upstream.addr,
			false,
			false,
			vec![],
			vec![BackendTrafficPolicy::backend_auth(
				BackendAuthKind::OAuthTokenExchange(Box::new(auth)),
			)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_route(upstream.addr));
	enable_upstream_call_logs(&mut t);
	let io = t.serve_real_listener(BIND_KEY).await;
	for cached in [false, true] {
		let log = upstream_call_test_request(
			io,
			"tools/call",
			serde_json::json!({"name": "echo", "arguments": {}, "_meta": task_meta()}),
		)
		.await;
		assert_eq!(log["inbound_auth"], "Bearer subject-token");
		let calls = log["upstream_calls"].as_array().unwrap();
		let policy = calls.iter().filter(|c| c["kind"] == "Policy").collect_vec();
		assert_eq!(policy.len(), if cached { 0 } else { 1 }, "{log}");
		if !cached {
			assert_eq!(policy[0]["target"], token.address().to_string());
			assert_eq!(policy[0]["response"]["code"], 200);
		}
		let mcp = calls.iter().find(|c| c["subtype"] == "Mcp").unwrap();
		assert_eq!(mcp["target"], "mcp");
		assert_eq!(
			mcp["request"]["headers"]["authorization"],
			"Bearer exchanged-token"
		);
		assert_eq!(mcp["response"]["code"], 200);
	}
}

#[tokio::test]
async fn upstream_calls_proxy_failed_mcp_transport() {
	// Reserve the port without listening so upstream connections are refused.
	let socket = tokio::net::TcpSocket::new_v4().unwrap();
	socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
	let addr = socket.local_addr().unwrap();
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend_and_target_policies(addr, false, false, vec![], vec![], false)
		.with_bind(simple_bind())
		.with_route(basic_route(addr));
	enable_upstream_call_logs(&mut t);
	let io = t.serve_real_listener(BIND_KEY).await;
	let log = upstream_call_test_request(
		io,
		"tools/call",
		serde_json::json!({"name": "echo", "arguments": {}, "_meta": task_meta()}),
	)
	.await;
	let calls = log["upstream_calls"].as_array().unwrap();
	assert!(!calls.is_empty(), "{log}");
	for call in calls {
		assert_eq!(call["subtype"], "Mcp");
		assert!(
			call["error"].as_str().is_some_and(|s| !s.is_empty()),
			"{call}"
		);
		assert!(call["response"]["code"].is_null(), "{call}");
	}
}

#[tokio::test]
async fn upstream_calls_proxy_fanout() {
	let a = mock_streamable_http_server(true).await;
	let b = mock_streamable_http_server(true).await;
	let mut t = never_prefix_proxy(vec![("a", a.addr, false), ("b", b.addr, false)], false);
	enable_upstream_call_logs(&mut t);
	let io = t.serve_real_listener(BIND_KEY).await;
	let log =
		upstream_call_test_request(io, "tools/list", serde_json::json!({"_meta": task_meta()})).await;
	let calls = log["upstream_calls"].as_array().unwrap();
	for target in ["a", "b"] {
		assert!(
			calls
				.iter()
				.any(|c| c["target"] == target && c["subtype"] == "Mcp" && c["response"]["code"] == 200),
			"{log}"
		);
	}
}

#[tokio::test]
async fn upstream_calls_proxy_grpc_policy() {
	struct AllowAll;
	#[async_trait::async_trait]
	impl crate::test_helpers::extauthmock::Handler for AllowAll {}
	let authz = ExtAuthMock::new(|| AllowAll).spawn().await;
	let upstream = mock_streamable_http_server(true).await;
	let mut t = setup_proxy_test("{}")
		.unwrap()
		.with_mcp_backend(upstream.addr, false, false)
		.with_bind(simple_bind())
		.with_route(basic_route(upstream.addr));
	t.attach_route_policy(serde_json::json!({
		"extAuthz": {"host": authz.address.to_string(), "protocol": {"grpc": {}}}
	}))
	.await;
	enable_upstream_call_logs(&mut t);
	let io = t.serve_real_listener(BIND_KEY).await;
	let log = upstream_call_test_request(
		io,
		"tools/call",
		serde_json::json!({"name": "echo", "arguments": {}, "_meta": task_meta()}),
	)
	.await;
	let calls = log["upstream_calls"].as_array().unwrap();
	let authz_calls = calls
		.iter()
		.filter(|c| c["subtype"] == "ExtAuthz")
		.collect_vec();
	assert_eq!(authz_calls.len(), 1, "{log}");
	assert_eq!(authz_calls[0]["kind"], "Policy");
	assert_eq!(authz_calls[0]["target"], authz.address.to_string());
	assert_eq!(authz_calls[0]["response"]["code"], 200);
	// Successful unary calls send grpc-status in the trailers.
	assert_eq!(authz_calls[0]["response"]["grpcStatus"], 0);
	assert_eq!(
		authz_calls[0]["request"]["headers"]["content-type"],
		"application/grpc"
	);
}

#[test]
fn test_instructions_resources_per_target() {
	use rmcp::model::{
		Implementation, InitializeResult, ListResourcesResult, ProtocolVersion, ServerCapabilities,
		ServerResult,
	};

	let deny_beta = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.resource.name == "instructions://beta""#).unwrap(),
		)],
		vec![],
	)));
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("alpha", SocketAddr::from(([127, 0, 0, 1], 30111))),
				fake_streamable_target("beta", SocketAddr::from(([127, 0, 0, 1], 30112))),
				fake_streamable_target("gamma", SocketAddr::from(([127, 0, 0, 1], 30113))),
			],
			..Default::default()
		},
		crate::mcp::McpAuthorizationSet::new(crate::http::authorization::RuleSets::from(vec![
			deny_beta.into_inner(),
		])),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();

	let init = |name: &str| {
		ServerResult::InitializeResult(
			InitializeResult::new(ServerCapabilities::default())
				.with_protocol_version(ProtocolVersion::V_2025_06_18)
				.with_server_info(Implementation::new(name, "1.0"))
				.with_instructions(format!("{name} instructions")),
		)
	};
	relay.merge_initialize(ProtocolVersion::V_2025_06_18, true)(
		vec![
			("alpha".into(), init("alpha")),
			("beta".into(), init("beta")),
			(
				"gamma".into(),
				ServerResult::InitializeResult(InitializeResult::new(ServerCapabilities::default())),
			),
		],
		&empty_cel(),
	)
	.unwrap();

	let empty = || ServerResult::ListResourcesResult(ListResourcesResult::default());
	let list = |first_page: bool| {
		let ServerResult::ListResourcesResult(listed) = relay.merge_resources(first_page)(
			vec![
				("alpha".into(), empty()),
				("beta".into(), empty()),
				("gamma".into(), empty()),
			],
			&empty_cel(),
		)
		.unwrap() else {
			panic!("expected ListResourcesResult");
		};
		listed
			.resources
			.iter()
			.map(|r| r.uri.to_string())
			.collect::<Vec<_>>()
	};
	// beta is denied by the policy. gamma sent no instructions at initialize, but HTTP targets are
	// asked on read, so it is listed too.
	assert_eq!(
		list(true),
		vec!["instructions://alpha", "instructions://gamma"]
	);
	// Later pages of a paginated list do not repeat them.
	assert!(list(false).is_empty());

	assert_eq!(
		relay.instructions_target("instructions://alpha"),
		Some("alpha")
	);
	assert_eq!(
		relay.upstreams.instructions("alpha").as_deref(),
		Some("alpha instructions")
	);
	assert!(
		relay
			.instructions_target("instructions://missing")
			.is_none()
	);
	assert!(relay.instructions_target("alpha+file:///x").is_none());

	// Re-initialize: alpha no longer sends instructions, so its resource is gone.
	relay.merge_initialize(ProtocolVersion::V_2025_06_18, true)(
		vec![
			(
				"alpha".into(),
				ServerResult::InitializeResult(InitializeResult::new(ServerCapabilities::default())),
			),
			("beta".into(), init("beta")),
		],
		&empty_cel(),
	)
	.unwrap();
	// alpha's recorded instructions are forgotten; it stays listed and would be asked on read.
	assert!(relay.upstreams.instructions("alpha").is_none());
	assert_eq!(
		list(true),
		vec!["instructions://alpha", "instructions://gamma"]
	);
}

#[tokio::test]
async fn instructions_resources_read_through_gateway() {
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let deny_b = McpAuthorization::new(RuleSet::new(PolicySet::new(
		vec![],
		vec![Arc::new(
			cel::Expression::new_strict(r#"mcp.resource.name == "instructions://b""#).unwrap(),
		)],
		vec![],
	)));
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_policies(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
			vec![BackendTrafficPolicy::McpAuthorization(deny_b)],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let listed = client.list_resources(None).await.unwrap();
	let uris: Vec<_> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
	assert!(uris.contains(&"instructions://a"), "got: {uris:?}");
	assert!(!uris.contains(&"instructions://b"), "got: {uris:?}");

	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://a",
		))
		.await
		.unwrap();
	let [rmcp::model::ResourceContents::TextResourceContents { uri, text, .. }] =
		read.contents.as_slice()
	else {
		panic!("expected one text content, got: {:?}", read.contents);
	};
	assert_eq!(uri, "instructions://a");
	assert_eq!(text, "This server provides counter tools and prompts.");

	let Err(rmcp::ServiceError::McpError(err)) = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://b",
		))
		.await
	else {
		panic!("expected denied read to fail");
	};
	assert_eq!(err.message.as_ref(), "unknown resource");
}

#[tokio::test]
async fn instructions_resources_read_on_a_stateless_route() {
	let a = mock_streamable_http_server(false).await;
	let b = mock_streamable_http_server(false).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", a.addr, false), ("b", b.addr, false)],
			false,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let listed = client.list_resources(None).await.unwrap();
	let uris: Vec<_> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
	assert!(uris.contains(&"instructions://a"), "got: {uris:?}");

	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://a",
		))
		.await
		.unwrap();
	let [rmcp::model::ResourceContents::TextResourceContents { text, .. }] = read.contents.as_slice()
	else {
		panic!("expected one text content, got: {:?}", read.contents);
	};
	assert_eq!(text, "This server provides counter tools and prompts.");
}

#[tokio::test]
async fn instructions_read_is_empty_for_a_target_without_instructions() {
	let with = mock_streamable_http_server(true).await;
	let without = mock_paging_streamable_http_server().await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend(
			"mcp",
			vec![("a", with.addr, false), ("b", without.addr, false)],
			true,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	// b is an MCP target over HTTP, so it is listed and asked on read.
	let listed = client.list_resources(None).await.unwrap();
	let uris: Vec<_> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
	assert!(uris.contains(&"instructions://b"), "got: {uris:?}");

	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://b",
		))
		.await
		.unwrap();
	let [rmcp::model::ResourceContents::TextResourceContents { text, .. }] = read.contents.as_slice()
	else {
		panic!("expected one text content, got: {:?}", read.contents);
	};
	assert_eq!(text, "");
}

/// A 2026-07-28-only target: answers `server/discover` with instructions and rejects `initialize`.
async fn mock_discover_only_server(instructions: &'static str) -> MockServer {
	let (tx, rx) = tokio::sync::oneshot::channel();
	let router = axum::Router::new().route(
		"/mcp",
		axum::routing::post(move |body: axum::Json<serde_json::Value>| async move {
			let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
			let reply = match body.get("method").and_then(|m| m.as_str()) {
				Some("server/discover") => serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {
					"resultType": "complete",
					"supportedVersions": ["2026-07-28"],
					"capabilities": {"tools": {}},
					"serverInfo": {"name": "discover-only", "version": "0.0.1"},
					"instructions": instructions,
					"ttlMs": 0,
					"cacheScope": "private",
				}}),
				_ => serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {
					"code": -32602, "message": "unsupported protocol version",
				}}),
			};
			axum::Json(reply)
		}),
	);
	let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = tcp_listener.local_addr().unwrap();
	tokio::spawn(async move {
		let _ = axum::serve(tcp_listener, router)
			.with_graceful_shutdown(async {
				let _ = rx.await;
			})
			.await;
	});
	MockServer {
		addr,
		init_counter: Default::default(),
		_cancel: tx,
	}
}

#[tokio::test]
async fn instructions_read_asks_discover_only_targets_with_server_discover() {
	let legacy = mock_streamable_http_server(true).await;
	let modern = mock_discover_only_server("Modern target: use the echo tool.").await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_failure_mode(
			"mcp",
			vec![("a", legacy.addr, false), ("b", modern.addr, false)],
			true,
			FailureMode::FailOpen,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let read = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://b",
		))
		.await
		.unwrap();
	let [rmcp::model::ResourceContents::TextResourceContents { text, .. }] = read.contents.as_slice()
	else {
		panic!("expected one text content, got: {:?}", read.contents);
	};
	assert_eq!(text, "Modern target: use the echo tool.");
}

#[tokio::test]
async fn instructions_read_fails_when_the_target_is_unreachable() {
	let mock = mock_streamable_http_server(true).await;
	// A port with nothing listening.
	let dead = std::net::TcpListener::bind("127.0.0.1:0")
		.unwrap()
		.local_addr()
		.unwrap();
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_failure_mode(
			"mcp",
			vec![("a", mock.addr, false), ("b", dead, false)],
			true,
			FailureMode::FailOpen,
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	assert!(
		client
			.read_resource(rmcp::model::ReadResourceRequestParams::new(
				"instructions://a",
			))
			.await
			.is_ok()
	);
	let failed = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://b",
		))
		.await;
	assert!(failed.is_err(), "{failed:?}");
}

#[tokio::test]
async fn instructions_resources_skip_stdio_and_openapi_targets() {
	let addr = SocketAddr::from(([127, 0, 0, 1], 30121));
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![
				fake_streamable_target("http", addr),
				fake_sse_target("sse", addr),
				fake_openapi_target("api", addr),
				fake_stdio_target("proc"),
			],
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(setup_proxy_test("{}").unwrap().pi),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();
	let rmcp::model::ServerResult::ListResourcesResult(listed) =
		relay.merge_resources(true)(vec![], &empty_cel()).unwrap()
	else {
		panic!("expected ListResourcesResult");
	};
	let uris: Vec<_> = listed.resources.iter().map(|r| r.uri.to_string()).collect();
	// Nothing recorded yet: only targets that can be asked on read are listed.
	assert_eq!(uris, vec!["instructions://http", "instructions://sse"]);
}

#[tokio::test]
async fn instructions_resources_not_listed_for_single_target() {
	let mock = mock_streamable_http_server(true).await;
	let (_bind, io) = setup_proxy(&mock, true, false).await;
	let client = mcp_streamable_client(io).await;

	let listed = client.list_resources(None).await.unwrap();
	assert!(
		!listed
			.resources
			.iter()
			.any(|r| r.uri.starts_with("instructions://")),
		"got: {:?}",
		listed.resources
	);
}

#[tokio::test]
async fn instructions_resources_read_runs_guardrails() {
	use protos::ext_mcp::authorization_error::Code;

	use crate::test_helpers::extmcpmock::{
		closure_mock, pass_request, pass_response, reject_request,
	};

	let extmcp_mock = closure_mock(
		|req| {
			if req.method != "resources/read" {
				return pass_request();
			}
			reject_request(Code::PermissionDenied, "denied by mock mcpGuardrails")
		},
		|_| pass_response(),
	)
	.spawn()
	.await;
	let mock_a = mock_streamable_http_server(true).await;
	let mock_b = mock_streamable_http_server(true).await;
	let t = setup_proxy_test("{}")
		.unwrap()
		.with_multiplex_mcp_backend_policies(
			"mcp",
			vec![("a", mock_a.addr, false), ("b", mock_b.addr, false)],
			true,
			vec![guardrails_test_support::policy(extmcp_mock.address)],
		)
		.with_bind(simple_bind())
		.with_route(basic_named_route(strng::new("/mcp")));
	let io = t.serve_real_listener(strng::new("bind")).await;
	let client = mcp_streamable_client(io).await;

	let err = client
		.read_resource(rmcp::model::ReadResourceRequestParams::new(
			"instructions://a",
		))
		.await
		.expect_err("guardrails should deny the instructions read");
	let rmcp::ServiceError::McpError(err) = err else {
		panic!("expected McpError, got: {err:?}");
	};
	assert_eq!(err.message.as_ref(), "denied by mock mcpGuardrails");
}
