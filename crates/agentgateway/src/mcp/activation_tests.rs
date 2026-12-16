use super::*;
use crate::proxy::activation::tests::{
	outcome_count, pending_count, sync_service_endpoints, sync_single_service, test_service,
};
use crate::proxy::activation::{ActivationOutcome, Policy};
use crate::types::agent::PolicyType;

/// An MCP backend whose only target is a Kubernetes Service. The activation policy targets the
/// Service without a port, the shape the controller emits for an MCP backend that selects a
/// Service, so MCP targets must take activation from the Service itself.
struct McpActivation {
	t: TestBind,
	prev: crate::store::DiscoveryPreviousState,
}

impl McpActivation {
	const NAMESPACE: &str = "apps";
	const HOSTNAME: &str = "mcp.apps.svc.cluster.local";
	const BACKEND: &str = "mcp.apps.svc.cluster.local:80";
	const PORT: u16 = 80;

	fn key() -> crate::types::discovery::NamespacedHostname {
		crate::types::discovery::NamespacedHostname {
			namespace: Self::NAMESPACE.into(),
			hostname: Self::HOSTNAME.into(),
		}
	}

	/// Starts with the Service and no endpoints.
	fn new() -> Self {
		Self::with_list_cache(false, None)
	}

	fn with_targets(
		backend_name: &str,
		targets: Vec<crate::types::agent::McpTarget>,
		stateful: bool,
	) -> Self {
		use crate::types::agent::{Backend, BackendWithPolicies, McpBackend, ResourceName};
		let t = setup_proxy_test("{}")
			.unwrap()
			.with_bind(simple_bind())
			.with_route(basic_named_route(format!("/{backend_name}").into()));
		let backend = Backend::MCP(
			ResourceName::new(backend_name.into(), "".into()),
			McpBackend {
				targets: targets.into_iter().map(Arc::new).collect(),
				stateful,
				prefix_mode: Default::default(),
				failure_mode: FailureMode::FailClosed,
				session_idle_ttl: crate::mcp::DEFAULT_SESSION_IDLE_TTL,
				sse_keep_alive: None,
				dns_rebinding_protection: false,
				server: None,
			},
		);
		t.pi.stores.binds.write().insert_backend(
			backend.name(),
			BackendWithPolicies {
				backend,
				inline_policies: vec![],
			},
		);
		Self {
			t,
			prev: Default::default(),
		}
	}

	fn with_list_cache(
		stateful: bool,
		list_cache: Option<crate::types::agent::McpListCache>,
	) -> Self {
		let mut m = Self::with_targets(
			"mcp-svc",
			vec![streamable_target(
				"mcp",
				crate::types::agent::SimpleBackendReference::Service {
					name: Self::key(),
					port: Self::PORT,
				},
				list_cache,
			)],
			stateful,
		);
		m.policy(
			"activation",
			Self::service_target(),
			BackendTrafficPolicy::Activation(policy(std::time::Duration::from_secs(30))),
		);
		m.sync(None);
		m
	}

	/// Syncs the Service, with one endpoint at `upstream` when it is set.
	fn sync(&mut self, upstream: Option<SocketAddr>) {
		let service = test_service("mcp", Self::NAMESPACE, Self::HOSTNAME, Self::PORT);
		sync_single_service(&self.t.pi, &mut self.prev, service, upstream);
	}

	/// Syncs the Service with an arbitrary list of endpoints (e.g. multi-replica pods).
	fn sync_endpoints(&mut self, endpoints: &[SocketAddr]) {
		let service = test_service("mcp", Self::NAMESPACE, Self::HOSTNAME, Self::PORT);
		sync_service_endpoints(&self.t.pi, &mut self.prev, service, endpoints);
	}

	fn sync_workload(
		&mut self,
		service: crate::types::discovery::Service,
		workload: crate::types::discovery::Workload,
		ports: std::collections::HashMap<u16, u16>,
	) {
		let wl = crate::store::LocalWorkload {
			workload,
			services: std::collections::HashMap::from([(
				format!("{}/{}", Self::NAMESPACE, Self::HOSTNAME),
				ports,
			)]),
		};
		let old = std::mem::take(&mut self.prev);
		self.prev = self
			.t
			.pi
			.stores
			.discovery
			.sync_local(vec![service], vec![wl], old)
			.unwrap();
	}

	/// Syncs the Service with a single hostname-backed workload (`workload_ips: []`).
	fn sync_hostname_endpoint(&mut self, uid: &str, hostname: &str, target_port: u16) {
		let service = test_service("mcp", Self::NAMESPACE, Self::HOSTNAME, Self::PORT);
		let workload = crate::types::discovery::Workload {
			uid: uid.into(),
			name: uid.into(),
			namespace: Self::NAMESPACE.into(),
			workload_ips: vec![],
			hostname: hostname.into(),
			..Default::default()
		};
		self.sync_workload(
			service,
			workload,
			std::collections::HashMap::from([(Self::PORT, target_port)]),
		);
	}

	fn policy(&mut self, key: &str, target: PolicyTarget, policy: BackendTrafficPolicy) {
		self.t.with_policy(TargetedPolicy {
			key: key.into(),
			name: None,
			creation_timestamp: 0,
			target,
			inheritance: Default::default(),
			policy: PolicyType::Backend(policy),
		});
	}

	fn service_target() -> PolicyTarget {
		PolicyTarget::Backend(crate::types::agent::BackendTarget::Service {
			hostname: Self::HOSTNAME.into(),
			namespace: Self::NAMESPACE.into(),
			port: None,
		})
	}

	fn pending(&self) -> i64 {
		pending_count(&self.t.pi, Self::BACKEND)
	}

	fn outcomes(&self, outcome: ActivationOutcome) -> u64 {
		outcome_count(&self.t.pi, Self::BACKEND, outcome)
	}

	async fn wait_for_pending(&self) {
		tokio::time::timeout(std::time::Duration::from_secs(5), async {
			while self.pending() != 1 {
				tokio::time::sleep(std::time::Duration::from_millis(5)).await;
			}
		})
		.await
		.unwrap_or_else(|_| panic!("pending gauge never reached 1"));
	}
}

fn streamable_target(
	name: &str,
	backend: crate::types::agent::SimpleBackendReference,
	list_cache: Option<crate::types::agent::McpListCache>,
) -> crate::types::agent::McpTarget {
	crate::types::agent::McpTarget {
		name: name.into(),
		condition: None,
		spec: crate::types::agent::McpTargetSpec::Mcp(crate::types::agent::StreamableHTTPTargetSpec {
			backend,
			path: "/mcp".to_string(),
		}),
		list_cache,
		list_responses: Default::default(),
	}
}

fn policy(max_wait: std::time::Duration) -> Policy {
	Policy {
		max_wait,
		max_pending_requests: std::num::NonZeroU32::new(4).unwrap(),
	}
}

fn mcp_initialize_request(client: &reqwest::Client, io: SocketAddr) -> reqwest::RequestBuilder {
	mcp_json_post(client, &format!("http://{io}/mcp"), &mcp_initialize_body())
		.header("mcp-protocol-version", "2025-06-18")
}

async fn mcp_tools_list(
	client: &reqwest::Client,
	io: SocketAddr,
	session_id: &str,
) -> reqwest::Response {
	let body = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
	mcp_json_post(client, &format!("http://{io}/mcp"), &body)
		.header("mcp-protocol-version", "2025-06-18")
		.header("mcp-session-id", session_id)
		.send()
		.await
		.unwrap()
}

/// Asserts that `tools/list` succeeded and returned the mock server's tools.
async fn assert_tools_listed(response: reqwest::Response) {
	assert_eq!(response.status(), reqwest::StatusCode::OK);
	let message = read_response_message(response).await;
	let tools = message["result"]["tools"]
		.as_array()
		.unwrap_or_else(|| panic!("tools/list result has no tools: {message}"));
	assert!(
		tools.iter().any(|tool| tool["name"]
			.as_str()
			.is_some_and(|n| n.ends_with("increment"))),
		"{message}"
	);
}

fn mcp_session_id(response: &reqwest::Response) -> &str {
	response
		.headers()
		.get("mcp-session-id")
		.expect("initialize response should include a session id")
		.to_str()
		.unwrap()
}

async fn get_mcp_metadata(io: SocketAddr) -> reqwest::Response {
	reqwest::Client::new()
		.get(format!(
			"http://{io}/.well-known/oauth-protected-resource/mcp"
		))
		.send()
		.await
		.unwrap()
}

#[tokio::test]
async fn mcp_service_activation_session_recovery() {
	let mock = mock_streamable_http_server(true).await;
	let mut m = McpActivation::with_list_cache(true, constant_list_cache());
	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	// A cold initialize waits for the Service-targeted policy to see an endpoint.
	let init = tokio::spawn(mcp_initialize_request(&client, io).send());
	m.wait_for_pending().await;
	assert!(!init.is_finished());
	m.sync(Some(mock.addr));
	let init = init.await.unwrap().unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::OK);
	let session = mcp_session_id(&init);
	assert_eq!(mock.init_count().await, 1);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 1);

	// Warm calls on the session go straight to the pinned endpoint even with a list cache
	// configured on the target.
	assert_tools_listed(mcp_tools_list(&client, io, session).await).await;
	assert_tools_listed(mcp_tools_list(&client, io, session).await).await;

	// After scaling to zero the pinned endpoint is gone. The stale session must fail fast with 404
	// (never a cached 200), so the client starts a new session, and it does not wake the Service.
	m.sync(None);
	let stale = tokio::time::timeout(
		std::time::Duration::from_secs(5),
		mcp_tools_list(&client, io, session),
	)
	.await
	.expect("a stale session must fail fast, well before maxWait");
	assert_eq!(stale.status(), reqwest::StatusCode::NOT_FOUND);
	assert_eq!(m.pending(), 0);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 1);
	assert_eq!(m.outcomes(ActivationOutcome::Cancelled), 0);
	assert_eq!(m.outcomes(ActivationOutcome::MaxWait), 0);

	// A fresh initialize without the old session wakes the Service again.
	let new_init = tokio::spawn(mcp_initialize_request(&client, io).send());
	m.wait_for_pending().await;
	m.sync(Some(mock.addr));
	let new_init = new_init.await.unwrap().unwrap();
	assert_eq!(new_init.status(), reqwest::StatusCode::OK);
	let new_session = mcp_session_id(&new_init);
	assert_ne!(new_session, session);
	assert_eq!(mock.init_count().await, 2);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 2);
	assert_tools_listed(mcp_tools_list(&client, io, new_session).await).await;
	assert_eq!(m.pending(), 0);
}

#[tokio::test]
async fn mcp_passthrough_service_activation_holds() {
	let mock = mock_streamable_http_server(false).await;
	let mut m = McpActivation::new();
	let io = m.t.serve_real_listener(BIND_KEY).await;

	// Well-known OAuth metadata requests to a single target bypass the MCP router.
	let held = tokio::spawn(async move { get_mcp_metadata(io).await.status() });
	m.wait_for_pending().await;
	assert!(!held.is_finished());
	m.sync(Some(mock.addr));
	// The mock MCP server has no metadata route, so the upstream answers 404 rather than the
	// proxy answering 503.
	assert_eq!(held.await.unwrap(), reqwest::StatusCode::NOT_FOUND);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 1);
	assert_eq!(m.pending(), 0);
}

/// The metadata passthrough takes only activation from the Service. Other Service policies keep
/// their existing scope and do not reach it.
#[tokio::test]
async fn mcp_passthrough_ignores_other_service_policies() {
	let mock = mock_streamable_http_server(false).await;
	let mut m = McpActivation::new();
	m.policy(
		"service-headers",
		McpActivation::service_target(),
		BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(crate::http::filters::HeaderModifier {
			add: vec![(
				::http::HeaderName::from_static("x-service-policy"),
				::http::HeaderValue::from_static("applied"),
			)],
			..Default::default()
		})),
	);
	m.sync(Some(mock.addr));
	let io = m.t.serve_real_listener(BIND_KEY).await;

	let res = get_mcp_metadata(io).await;
	assert_eq!(res.status(), reqwest::StatusCode::NOT_FOUND);
	assert!(
		res.headers().get("x-service-policy").is_none(),
		"a Service policy other than activation must not apply to the passthrough"
	);
}

/// Route activation takes precedence over Service activation, as in normal Service routing, for
/// both the passthrough and requests the MCP router handles.
#[tokio::test]
async fn mcp_route_activation_overrides_service() {
	let mut m = McpActivation::new();
	m.policy(
		"route-activation",
		PolicyTarget::Route(basic_named_route("/mcp-svc".into()).name),
		BackendTrafficPolicy::Activation(policy(std::time::Duration::from_millis(50))),
	);
	let io = m.t.serve_real_listener(BIND_KEY).await;

	// The Service policy waits 30s, so only the route's 50ms maxWait answers in time.
	let res = tokio::time::timeout(std::time::Duration::from_secs(5), get_mcp_metadata(io))
		.await
		.expect("route activation must take precedence");
	assert_eq!(res.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(m.outcomes(ActivationOutcome::MaxWait), 1);
	assert_eq!(m.pending(), 0);

	let init = tokio::time::timeout(
		std::time::Duration::from_secs(5),
		mcp_initialize_request(&reqwest::Client::new(), io).send(),
	)
	.await
	.expect("route activation must take precedence for routed MCP requests")
	.unwrap();
	assert_eq!(init.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(m.outcomes(ActivationOutcome::MaxWait), 2);
	assert_eq!(m.pending(), 0);
}

/// MCP activation failures propagate their true HTTP 503/504 status codes instead of collapsing
/// into MCP SendError (HTTP 500): maxWait -> 503, overloaded -> 503, and a route requestTimeout
/// shorter than maxWait -> 504 with `outcome="request_deadline"` (not `outcome="cancelled"`).
#[tokio::test]
async fn mcp_activation_errors_propagate_http_status_and_request_deadline() {
	let mut m = McpActivation::new();
	m.policy(
		"activation",
		McpActivation::service_target(),
		BackendTrafficPolicy::Activation(Policy {
			max_wait: std::time::Duration::from_secs(5),
			max_pending_requests: std::num::NonZeroU32::new(1).unwrap(),
		}),
	);
	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	// 1. Overloaded (maxPendingRequests = 1): second concurrent initialize fails fast with 503.
	let held = tokio::spawn(mcp_initialize_request(&client, io).send());
	m.wait_for_pending().await;
	let overflow = tokio::time::timeout(
		std::time::Duration::from_secs(5),
		mcp_initialize_request(&client, io).send(),
	)
	.await
	.expect("overloaded MCP request must fail fast")
	.unwrap();
	assert_eq!(overflow.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(m.outcomes(ActivationOutcome::Overloaded), 1);

	// Release the first held request by waking the Service.
	let mock = mock_streamable_http_server(true).await;
	m.sync(Some(mock.addr));
	let first = tokio::time::timeout(std::time::Duration::from_secs(5), held)
		.await
		.expect("first held MCP request should wake")
		.unwrap()
		.unwrap();
	assert_eq!(first.status(), reqwest::StatusCode::OK);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 1);
	assert_eq!(m.pending(), 0);

	// 2. Scale back to 0 and attach a route requestTimeout (50ms) shorter than maxWait (5s):
	//    MCP child PolicyClient inherits RequestDeadline, returns HTTP 504, and records
	//    outcome="request_deadline" == 1 with outcome="cancelled" == 0.
	m.sync(None);
	m.t.with_policy(TargetedPolicy {
		key: "route-timeout".into(),
		name: None,
		creation_timestamp: 0,
		target: PolicyTarget::Route(basic_named_route("/mcp-svc".into()).name),
		inheritance: Default::default(),
		policy: PolicyType::Traffic(crate::types::agent::PhasedTrafficPolicy {
			phase: crate::types::agent::PolicyPhase::Route,
			policy: crate::types::agent::TrafficPolicy::Timeout(crate::http::timeout::Policy {
				request_timeout: Some(std::time::Duration::from_millis(50)),
				backend_request_timeout: None,
				response_idle_timeout: None,
			}),
		}),
	});

	let timed_out = tokio::time::timeout(
		std::time::Duration::from_secs(5),
		mcp_initialize_request(&client, io).send(),
	)
	.await
	.expect("route requestTimeout must bound cold MCP hold")
	.unwrap();
	assert_eq!(timed_out.status(), reqwest::StatusCode::GATEWAY_TIMEOUT);
	assert_eq!(m.outcomes(ActivationOutcome::RequestDeadline), 1);
	assert_eq!(m.outcomes(ActivationOutcome::Cancelled), 0);
	assert_eq!(m.outcomes(ActivationOutcome::MaxWait), 0);
	assert_eq!(m.pending(), 0);
}

/// Stateless gateway routing (`stateful: false`) against multi-replica stateful upstream MCP
/// pods: cold 0 -> 1 wake works, scale-to-0 -> same-client cold re-wake works, and with 2 ready
/// pods (each rejecting the other pod's `mcp-session-id` with 404), consecutive stateless
/// `tools/list` requests all succeed 200 OK because `initialize -> notifications/initialized ->
/// tools/list -> DELETE` stick to the same pod within each request.
#[tokio::test]
async fn mcp_stateless_multi_replica_stateful_upstream_pins_per_request() {
	let pod_a = mock_streamable_http_server(true).await;
	let pod_b = mock_streamable_http_server(true).await;
	let mut m = McpActivation::with_list_cache(false, None);
	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	let stateless_tools_list = || {
		let body = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
		mcp_json_post(&client, &format!("http://{io}/mcp"), &body)
			.header("mcp-protocol-version", "2025-06-18")
	};

	// 1. Cold 0 -> 1 wake in stateless mode.
	let wake = tokio::spawn(stateless_tools_list().send());
	m.wait_for_pending().await;
	assert!(!wake.is_finished());
	m.sync_endpoints(&[pod_a.addr]);
	let wake_resp = tokio::time::timeout(std::time::Duration::from_secs(5), wake)
		.await
		.expect("cold stateless MCP request must wake on 0 -> 1")
		.unwrap()
		.unwrap();
	assert!(
		wake_resp.headers().get("mcp-session-id").is_none(),
		"stateless mode must not emit client-facing mcp-session-id"
	);
	assert_tools_listed(wake_resp).await;
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 1);

	// 2. Scale to 0 and verify same client cleanly re-wakes cold 0 -> 1.
	m.sync_endpoints(&[]);
	let rewake = tokio::spawn(stateless_tools_list().send());
	m.wait_for_pending().await;
	assert!(!rewake.is_finished());
	m.sync_endpoints(&[pod_b.addr]);
	let rewake_resp = tokio::time::timeout(std::time::Duration::from_secs(5), rewake)
		.await
		.expect("stateless MCP request must cleanly re-wake after scale-to-0")
		.unwrap()
		.unwrap();
	assert!(rewake_resp.headers().get("mcp-session-id").is_none());
	assert_tools_listed(rewake_resp).await;
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 2);

	// 3. Scale out to 2 stateful pods behind the same Service. Each pod maintains its own
	//    session map and rejects the other pod's session ID with 404. 10 consecutive stateless
	//    tools/list calls must all succeed 200 OK.
	m.sync_endpoints(&[pod_a.addr, pod_b.addr]);
	for i in 0..10 {
		let resp = tokio::time::timeout(
			std::time::Duration::from_secs(5),
			stateless_tools_list().send(),
		)
		.await
		.unwrap_or_else(|_| panic!("stateless request {i} timed out"))
		.unwrap();
		assert_eq!(
			resp.status(),
			reqwest::StatusCode::OK,
			"stateless request {i} failed across 2 stateful replicas"
		);
		assert!(resp.headers().get("mcp-session-id").is_none());
		assert_tools_listed(resp).await;
	}
	assert_eq!(m.pending(), 0);
	assert_eq!(m.outcomes(ActivationOutcome::Dispatched), 2);
}

/// Stateless MCP ends each upstream session with a detached DELETE after the response. That
/// cleanup is not demand: against a Service that has since scaled to zero it neither waits nor
/// adds pending demand.
#[tokio::test]
async fn mcp_upstream_session_cleanup_does_not_hold() {
	use crate::types::agent::SimpleBackendReference;
	let m = McpActivation::new();
	let svc = m
		.t
		.pi
		.stores
		.read_discovery()
		.services
		.get_by_namespaced_host(&McpActivation::key())
		.unwrap();
	let relay = Relay::new_for_request(
		McpBackendGroup {
			targets: vec![Arc::new(McpTarget {
				name: "mcp".into(),
				condition: None,
				spec: streamable_target(
					"mcp",
					SimpleBackendReference::Service {
						name: McpActivation::key(),
						port: McpActivation::PORT,
					},
					None,
				)
				.spec,
				backend_policies: crate::store::BackendPolicies {
					activation: Some(policy(std::time::Duration::from_secs(30))),
					..Default::default()
				},
				list_cache: Default::default(),
				backend: Some(crate::types::agent::SimpleBackend::Service(
					svc,
					McpActivation::PORT,
				)),
			})],
			stateful: false,
			failure_mode: FailureMode::FailClosed,
			..Default::default()
		},
		empty_mcp_policies(),
		PolicyClient::new(m.t.pi.clone()),
		&crate::mcp::upstream::IncomingRequestContext::empty(),
	)
	.unwrap();
	relay
		.upstreams
		.get("mcp")
		.unwrap()
		.set_session_id(Some("upstream-session"), None);

	let res = tokio::time::timeout(
		std::time::Duration::from_secs(5),
		relay.send_fanout_deletion(crate::mcp::upstream::IncomingRequestContext::empty()),
	)
	.await
	.expect("session cleanup must not wait for activation");
	assert!(
		res.is_err(),
		"the Service has no endpoint to receive the DELETE"
	);
	assert_eq!(m.pending(), 0);
	for outcome in [
		ActivationOutcome::Dispatched,
		ActivationOutcome::MaxWait,
		ActivationOutcome::Cancelled,
		ActivationOutcome::Overloaded,
	] {
		assert_eq!(m.outcomes(outcome), 0, "{}", outcome.as_str());
	}
}

/// A route-level activation policy applies only to Service MCP targets; non-Service targets (such
/// as static opaque HTTP targets) must keep their MCP `ListCache` active, while Service targets on
/// the same route still bypass the cache.
#[tokio::test]
async fn route_activation_keeps_list_cache_for_non_service_targets() {
	use std::sync::atomic::Ordering;

	use crate::types::agent::{SimpleBackendReference, Target};

	let (opaque_server, opaque_lists) = mock_caching_streamable_http_server(None).await;
	let (svc_server, svc_lists) = mock_caching_streamable_http_server(None).await;
	let mut m = McpActivation::with_targets(
		"mcp-mixed",
		vec![
			streamable_target(
				"static",
				SimpleBackendReference::InlineBackend(Target::Address(opaque_server.addr)),
				constant_list_cache(),
			),
			streamable_target(
				"service",
				SimpleBackendReference::Service {
					name: McpActivation::key(),
					port: McpActivation::PORT,
				},
				constant_list_cache(),
			),
		],
		false,
	);
	m.policy(
		"route-activation",
		PolicyTarget::Route(basic_named_route("/mcp-mixed".into()).name),
		BackendTrafficPolicy::Activation(policy(std::time::Duration::from_secs(30))),
	);
	m.sync(Some(svc_server.addr));

	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = mcp_streamable_client(io).await;
	for _ in 0..2 {
		walk_two_tool_pages(&client).await;
	}
	// CachingServer serves 2 pages per full walk: the static target is cached after the first walk
	// (2 upstream calls), while the Service target bypasses the cache on every walk (4 calls).
	assert_eq!(opaque_lists.load(Ordering::SeqCst), 2);
	assert_eq!(svc_lists.load(Ordering::SeqCst), 4);
	client.cancel().await.unwrap();
}

/// Stateless MCP against a hostname-backed discovery Service (`workload_ips: []`) must not pin
/// the DNS-resolved IP: `EndpointSet::select_override` validates against `workload_ips`, so
/// pinning a DNS-resolved IP would make the follow-up `notifications/initialized` / `tools/list`
/// call fail with 503 even when activation is disabled.
#[tokio::test]
async fn mcp_stateless_hostname_backed_service_does_not_pin_dns_ip() {
	use crate::types::agent::SimpleBackendReference;

	let mock = mock_streamable_http_server(true).await;
	let mut m = McpActivation::with_targets(
		"mcp-hostname",
		vec![streamable_target(
			"mcp",
			SimpleBackendReference::Service {
				name: McpActivation::key(),
				port: McpActivation::PORT,
			},
			None,
		)],
		false,
	);

	// Sync a discovery Service whose workload is hostname-backed (`workload_ips` empty,
	// `hostname: "localhost"`). No activation policy is attached.
	m.sync_hostname_endpoint("mcp-hostname-0", "localhost", mock.addr.port());

	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();

	// Stateless tools/list runs `initialize -> notifications/initialized -> tools/list -> DELETE`
	// through a single `McpHttpClient` instance. All calls must succeed without 503.
	for i in 0..3 {
		let body = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
		let resp = mcp_json_post(&client, &format!("http://{io}/mcp"), &body)
			.header("mcp-protocol-version", "2025-06-18")
			.send()
			.await
			.unwrap();
		assert_eq!(
			resp.status(),
			reqwest::StatusCode::OK,
			"stateless call {i} against hostname-backed Service failed"
		);
		assert_tools_listed(resp).await;
	}
}

/// Stateless MCP over a deferred-resolution transport (such as an HTTP tunnel, ingress waypoint,
/// or double HBONE) must never capture `0.0.0.0:0` as a pinned destination; follow-up calls in
/// the synthetic MCP handshake must succeed without failing `select_override`.
#[tokio::test]
async fn mcp_stateless_deferred_transport_does_not_pin_unspecified_placeholder() {
	use crate::mcp::upstream::McpHttpClient;
	use crate::store::BackendPolicies;
	use crate::types::agent::{SimpleBackend, SimpleBackendReference};
	use crate::types::backend::{Tunnel, TunnelMode};

	let mock = wiremock::MockServer::start().await;
	wiremock::Mock::given(wiremock::matchers::any())
		.respond_with(wiremock::ResponseTemplate::new(200).set_body_string("ok"))
		.mount(&mock)
		.await;

	let mut m = McpActivation::with_targets("mcp-deferred", vec![], false);
	// Hostname-backed workload routed via `Transport::Tunnel` triggers `Target::Hostname` +
	// `skip_dns_resolution() == true` -> `TargetResolution::Deferred` (`0.0.0.0:0`).
	m.sync_hostname_endpoint("mcp-deferred-0", "mcp-deferred.example.internal", 8080);

	let svc = m
		.t
		.pi
		.stores
		.read_discovery()
		.services
		.get_by_namespaced_host(&McpActivation::key())
		.unwrap();
	let policies = BackendPolicies {
		tunnel: Some(Tunnel {
			proxy: Arc::new(SimpleBackendReference::InlineBackend(
				crate::types::agent::Target::Address(*mock.address()),
			)),
			policies: vec![],
			mode: TunnelMode::Auto,
		}),
		..Default::default()
	};
	let mcp_client = McpHttpClient::new(
		PolicyClient::new(m.t.pi.clone()),
		SimpleBackend::Service(svc, McpActivation::PORT),
		policies,
		false,
		"mcp".to_string(),
	);

	// First call completes over the deferred tunnel transport and must not pin 0.0.0.0:0.
	let req1 = ::http::Request::builder()
		.uri("http://mcp.apps.svc.cluster.local/mcp")
		.body(crate::http::Body::empty())
		.unwrap();
	let resp1 = mcp_client
		.call(req1)
		.await
		.expect("first call must succeed");
	assert_eq!(resp1.status(), ::http::StatusCode::OK);
	assert_eq!(
		mcp_client.pinned_backend(),
		None,
		"deferred transport must not pin 0.0.0.0:0 or any placeholder address"
	);

	// Second call on the same McpHttpClient instance (modeling notifications/initialized or
	// tools/list after initialize) must also succeed without 503.
	let req2 = ::http::Request::builder()
		.uri("http://mcp.apps.svc.cluster.local/mcp")
		.body(crate::http::Body::empty())
		.unwrap();
	let resp2 = mcp_client
		.call(req2)
		.await
		.expect("follow-up call on same McpHttpClient must not 503");
	assert_eq!(resp2.status(), ::http::StatusCode::OK);
	assert_eq!(mcp_client.pinned_backend(), None);
}

/// Stateless MCP against a direct-IP discovery Service whose numeric target port comes from
/// `Service.ports` (with an empty per-endpoint `Endpoint.port` map) must pin the resolved
/// endpoint and re-validate it via `select_override` on follow-up calls without returning 503.
#[tokio::test]
async fn mcp_stateless_numeric_service_target_port_fallback_pins_and_succeeds() {
	use crate::mcp::upstream::McpHttpClient;
	use crate::store::BackendPolicies;
	use crate::types::agent::{SimpleBackend, SimpleBackendReference};

	let mock = mock_streamable_http_server(true).await;
	let mut m = McpActivation::with_targets(
		"mcp-numeric-port",
		vec![streamable_target(
			"mcp",
			SimpleBackendReference::Service {
				name: McpActivation::key(),
				port: McpActivation::PORT,
			},
			None,
		)],
		false,
	);
	let mut service = test_service(
		"mcp",
		McpActivation::NAMESPACE,
		McpActivation::HOSTNAME,
		McpActivation::PORT,
	);
	service.ports.insert(McpActivation::PORT, mock.addr.port());
	m.sync_workload(
		service,
		crate::types::discovery::Workload {
			uid: "mcp-numeric-0".into(),
			name: "mcp-numeric-0".into(),
			namespace: McpActivation::NAMESPACE.into(),
			workload_ips: vec![mock.addr.ip()],
			..Default::default()
		},
		std::collections::HashMap::new(),
	);

	// Confirm the synced Service endpoint genuinely has an empty per-endpoint port map.
	let svc = m
		.t
		.pi
		.stores
		.read_discovery()
		.services
		.get_by_namespaced_host(&McpActivation::key())
		.unwrap();
	assert_eq!(svc.ports.get(&McpActivation::PORT), Some(&mock.addr.port()));
	assert!(
		svc.endpoints.any(|ep| ep.port.is_empty()),
		"fixture must produce an endpoint with empty ep.port to exercise Service numeric fallback"
	);

	// Direct McpHttpClient check: first request pins the direct-IP endpoint and follow-up
	// re-validates that pinned SocketAddr through `select_override`.
	let mcp_client = McpHttpClient::new(
		PolicyClient::new(m.t.pi.clone()),
		SimpleBackend::Service(svc, McpActivation::PORT),
		BackendPolicies::default(),
		false,
		"mcp".to_string(),
	);
	let init_body = mcp_initialize_body();
	for call in 0..2 {
		let req = ::http::Request::builder()
			.method(::http::Method::POST)
			.uri(format!("http://{}/mcp", mock.addr))
			.header(::http::header::CONTENT_TYPE, "application/json")
			.header(
				::http::header::ACCEPT,
				"application/json, text/event-stream",
			)
			.body(crate::http::Body::from(init_body.to_string()))
			.unwrap();
		let resp = mcp_client
			.call(req)
			.await
			.unwrap_or_else(|e| panic!("McpHttpClient call {call} failed: {e}"));
		assert_eq!(resp.status(), ::http::StatusCode::OK);
		assert_eq!(
			mcp_client.pinned_backend(),
			Some(mock.addr),
			"direct-IP Service call {call} must pin and retain the resolved backend SocketAddr"
		);
	}

	// End-to-end stateless MCP `tools/list` through the listener exercises the full synthetic
	// handshake (`initialize -> notifications/initialized -> tools/list -> DELETE`).
	let io = m.t.serve_real_listener(BIND_KEY).await;
	let client = reqwest::Client::new();
	let body = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
	let resp = mcp_json_post(&client, &format!("http://{io}/mcp-numeric-port"), &body)
		.header("mcp-protocol-version", "2025-06-18")
		.send()
		.await
		.unwrap();
	assert_tools_listed(resp).await;
}
