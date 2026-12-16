use super::*;

fn activation_policy_yaml(target: &str, policy: &str) -> String {
	format!(
		r#"
policies:
- name:
    name: wake-checkout
    namespace: apps
  target:
{target}
  policy:
{policy}
"#
	)
}

const ACTIVATION_POLICY: &str = "    activation:\n      maxWait: 30s\n      maxPendingRequests: 64";

#[tokio::test]
async fn test_activation_policy_targets_services_and_routes() {
	use crate::types::agent::{BackendTarget, RouteName};
	let service = |port| {
		PolicyTarget::Backend(BackendTarget::Service {
			hostname: "checkout.apps.svc.cluster.local".into(),
			namespace: "apps".into(),
			port,
		})
	};
	let route = |rule_name: Option<&str>, kind: Option<&str>| {
		PolicyTarget::Route(RouteName {
			name: "checkout".into(),
			namespace: "apps".into(),
			rule_name: rule_name.map(Into::into),
			kind: kind.map(Into::into),
		})
	};
	for (target, want) in [
		(
			"    backend:\n      service:\n        namespace: apps\n        hostname: checkout.apps.svc.cluster.local\n        port: 8080",
			service(Some(8080)),
		),
		(
			"    backend:\n      service:\n        namespace: apps\n        hostname: checkout.apps.svc.cluster.local",
			service(None),
		),
		(
			"    route:\n      name: checkout\n      namespace: apps",
			route(None, None),
		),
		(
			"    route:\n      name: checkout\n      namespace: apps\n      kind: HTTPRoute",
			route(None, Some("HTTPRoute")),
		),
		(
			"    route:\n      name: checkout\n      namespace: apps\n      kind: GRPCRoute\n      ruleName: rule-0",
			route(Some("rule-0"), Some("GRPCRoute")),
		),
	] {
		let normalized = normalize_test_yaml(&activation_policy_yaml(target, ACTIVATION_POLICY))
			.await
			.unwrap_or_else(|e| panic!("target {target:?} should normalize: {e:#}"));
		let policy = normalized
			.policies
			.iter()
			.find(|p| p.name.as_ref().is_some_and(|n| n.name == "wake-checkout"))
			.expect("activation policy");
		assert_eq!(policy.target, want);
		let PolicyType::Backend(BackendTrafficPolicy::Activation(activation)) = &policy.policy else {
			panic!(
				"expected activation backend policy, got {:?}",
				policy.policy
			);
		};
		assert_eq!(
			*activation,
			crate::proxy::activation::Policy {
				max_wait: std::time::Duration::from_secs(30),
				max_pending_requests: std::num::NonZeroU32::new(64).unwrap(),
			}
		);
	}
}

#[tokio::test]
async fn test_activation_policy_rejects_invalid_targets() {
	for target in [
		// AgentgatewayBackend.
		"    backend:\n      backend:\n        name: upstream-1\n        namespace: apps",
		// Gateway.
		"    gateway:\n      gatewayName: gw\n      gatewayNamespace: apps",
		// Listener.
		"    gateway:\n      gatewayName: gw\n      gatewayNamespace: apps\n      listenerName: http",
		// ListenerSet.
		"    listenerSet:\n      name: ls\n      namespace: apps",
		"    listenerSet:\n      name: ls\n      namespace: apps\n      section: http",
		// Routes that never hold.
		"    route:\n      name: checkout\n      namespace: apps\n      kind: TCPRoute",
		"    route:\n      name: checkout\n      namespace: apps\n      kind: TLSRoute",
	] {
		let err = normalize_test_yaml(&activation_policy_yaml(target, ACTIVATION_POLICY))
			.await
			.expect_err("activation must only target a service, HTTPRoute, or GRPCRoute");
		assert!(
			err
				.to_string()
				.contains("activation policy may only target a service, HTTPRoute, or GRPCRoute"),
			"target {target:?}: {err}"
		);
	}
}

#[tokio::test]
async fn test_activation_policy_rejects_invalid_values() {
	let target = "    backend:\n      service:\n        namespace: apps\n        hostname: checkout.apps.svc.cluster.local\n        port: 8080";
	for (policy, want) in [
		(
			"    activation:\n      maxWait: 0s\n      maxPendingRequests: 1",
			"maxWait must be between 1ms and 2m",
		),
		(
			"    activation:\n      maxWait: 121s\n      maxPendingRequests: 1",
			"maxWait must be between 1ms and 2m",
		),
		(
			"    activation:\n      maxWait: 1s\n      maxPendingRequests: 1025",
			"maxPendingRequests must be between 1 and 1024",
		),
		(
			"    activation:\n      maxWait: 1s\n      maxPendingRequests: 0",
			"nonzero",
		),
		("    activation:\n      maxWait: 1s", "maxPendingRequests"),
	] {
		let err = normalize_test_yaml(&activation_policy_yaml(target, policy))
			.await
			.expect_err("invalid activation values must be rejected");
		assert!(
			format!("{err:#}").contains(want),
			"policy {policy:?}: {err:#}"
		);
	}
}

fn inline_route_activation_yaml(activation_value: &str) -> String {
	format!(
		r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        activation: {activation_value}
      backends:
      - host: 127.0.0.1:8000
"#
	)
}

#[tokio::test]
async fn test_activation_policy_inline_on_route() {
	// An inline route policy is route-scoped, so it applies to the route's Service backends.
	let normalized = normalize_test_yaml(&inline_route_activation_yaml(
		"{ maxWait: 30s, maxPendingRequests: 8 }",
	))
	.await
	.expect("inline route activation is valid");
	let route = &normalized.listener_routes[0].1[0];
	let activation = route.backends[0]
		.inline_policies
		.iter()
		.find_map(|p| match p {
			BackendTrafficPolicy::Activation(a) => Some(a),
			_ => None,
		})
		.expect("activation on the route backends");
	assert_eq!(activation.max_wait, std::time::Duration::from_secs(30));
	assert_eq!(activation.max_pending_requests.get(), 8);

	let err = normalize_test_yaml(&inline_route_activation_yaml(
		"{ maxWait: 3m, maxPendingRequests: 8 }",
	))
	.await
	.expect_err("inline route activation is validated");
	assert!(
		format!("{err:#}").contains("maxWait must be between 1ms and 2m"),
		"{err:#}"
	);
}

#[tokio::test]
async fn test_activation_policy_rejected_in_mcp_policies() {
	let targets = serde_json::json!([{ "name": "time", "stdio": { "cmd": "uvx" } }]);
	let gateways = serde_json::json!({ "public": { "port": 3000 } });
	// Rejects both an explicit activation object and `activation: null`.
	for activation in [
		serde_json::json!({ "maxWait": "30s", "maxPendingRequests": 8 }),
		serde_json::Value::Null,
	] {
		let policies = serde_json::json!({ "activation": activation });
		for doc in [
			// Standalone MCP listener.
			serde_json::json!({
				"mcp": { "port": 3000, "targets": &targets, "policies": &policies }
			}),
			// MCP attached to a gateway.
			serde_json::json!({
				"gateways": &gateways,
				"mcp": { "gateways": ["public"], "targets": &targets, "policies": &policies }
			}),
			// Shared policies with endpoints.
			serde_json::json!({
				"gateways": &gateways,
				"mcp": {
					"gateways": ["public"],
					"policies": &policies,
					"endpoints": [{ "path": "/eng/mcp", "targets": &targets }]
				}
			}),
			// Endpoint policies.
			serde_json::json!({
				"gateways": &gateways,
				"mcp": {
					"gateways": ["public"],
					"endpoints": [{ "path": "/eng/mcp", "targets": &targets, "policies": &policies }]
				}
			}),
		] {
			let yaml = doc.to_string();
			let err = normalize_test_yaml(&yaml)
				.await
				.expect_err("activation in mcp policies must be rejected");
			assert!(
				format!("{err:#}").contains("activation is not supported in mcp policies"),
				"{yaml}: {err:#}"
			);
		}
	}

	// Non-MCP route policies still accept `activation: null` as unset.
	let route_null = normalize_test_yaml(&inline_route_activation_yaml("null"))
		.await
		.expect("non-MCP route policy with activation: null should remain accepted");
	let route = &route_null.listener_routes[0].1[0];
	assert!(
		!route.backends[0]
			.inline_policies
			.iter()
			.any(|p| matches!(p, BackendTrafficPolicy::Activation(_))),
		"null activation must not produce an activation policy"
	);
}

#[cfg(feature = "schema")]
#[test]
fn test_activation_schema_allowed_on_routes_disallowed_on_mcp() {
	let root = schemars::schema_for!(crate::types::local::LocalConfig);
	let defs = root.as_object().expect("root object")["$defs"]
		.as_object()
		.expect("$defs object");

	for (owner, field_desc, expected_ref) in [
		("LocalRoute", "route.policies", "#/$defs/FilterOrPolicy"),
		(
			"LocalSimpleMcpConfig",
			"mcp.policies",
			"#/$defs/McpFilterOrPolicy",
		),
		(
			"LocalMcpEndpoint",
			"mcp.endpoints[].policies",
			"#/$defs/McpFilterOrPolicy",
		),
	] {
		let policy_ref = defs[owner]["properties"]["policies"]["anyOf"]
			.as_array()
			.unwrap_or_else(|| panic!("{field_desc} has no anyOf"))
			.iter()
			.find_map(|branch| branch.get("$ref").and_then(|v| v.as_str()))
			.unwrap_or_else(|| panic!("{field_desc} has no $ref"));
		assert_eq!(policy_ref, expected_ref, "{field_desc}");
	}
	assert!(
		defs["FilterOrPolicy"]["properties"]
			.as_object()
			.expect("FilterOrPolicy.properties")
			.contains_key("activation"),
		"route policies schema must include activation"
	);
	assert_eq!(
		defs["FilterOrPolicy"]["additionalProperties"],
		serde_json::Value::Bool(false)
	);
	let mcp_def = &defs["McpFilterOrPolicy"];
	let mcp_props = mcp_def["properties"]
		.as_object()
		.expect("McpFilterOrPolicy.properties");
	assert!(
		!mcp_props.contains_key("activation"),
		"McpFilterOrPolicy must omit activation"
	);
	assert_eq!(
		mcp_def["additionalProperties"],
		serde_json::Value::Bool(false),
		"McpFilterOrPolicy must reject unknown properties including activation"
	);
}
