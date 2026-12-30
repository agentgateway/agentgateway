use super::*;
use crate::types::agent::TargetedPolicy;

const SERVICE: &str =
	"backend: { service: { namespace: apps, hostname: checkout.apps.svc.cluster.local, port: 80 } }";

async fn normalize(target: &str, activation: &str) -> anyhow::Result<TargetedPolicy> {
	let yaml = format!(
		"
policies:
- name: {{ name: wake-checkout, namespace: apps }}
  target: {{ {target} }}
  policy: {{ activation: {activation} }}
"
	);
	let config = normalize_test_yaml(&yaml).await?;
	let mut policies = config.policies.into_iter();
	Ok(
		policies
			.find(|p| p.name.as_ref().is_some_and(|n| n.name == "wake-checkout"))
			.expect("activation policy"),
	)
}

#[tokio::test]
async fn test_activation_policy_targets() {
	let valid = "{ maxWait: 30s, maxPendingRequests: 64 }";
	for target in [
		SERVICE,
		"route: { name: checkout, namespace: apps }",
		"route: { name: checkout, namespace: apps, kind: HTTPRoute }",
		"route: { name: checkout, namespace: apps, kind: GRPCRoute, ruleName: rule-0 }",
	] {
		let policy = normalize(target, valid).await.unwrap();
		let PolicyType::Backend(BackendTrafficPolicy::Activation(policy)) = policy.policy else {
			panic!("expected an activation policy for {target}");
		};
		assert_eq!(policy.max_wait, std::time::Duration::from_secs(30));
		assert_eq!(policy.max_pending_requests.get(), 64);
	}
	for target in [
		"backend: { backend: { name: upstream-1, namespace: apps } }",
		"gateway: { gatewayName: gw, gatewayNamespace: apps }",
		"listenerSet: { name: ls, namespace: apps }",
		"route: { name: checkout, namespace: apps, kind: TCPRoute }",
		"route: { name: checkout, namespace: apps, kind: TLSRoute }",
	] {
		let err = normalize(target, valid).await.expect_err(target);
		assert!(err.to_string().contains("may only target"), "{err:#}");
	}
}

#[tokio::test]
async fn test_activation_policy_rejects_invalid_values() {
	for (activation, want) in [
		("{ maxWait: 0s, maxPendingRequests: 1 }", "maxWait must be"),
		(
			"{ maxWait: 121s, maxPendingRequests: 1 }",
			"maxWait must be",
		),
		(
			"{ maxWait: 1s, maxPendingRequests: 1025 }",
			"maxPendingRequests must be",
		),
		("{ maxWait: 1s, maxPendingRequests: 0 }", "nonzero"),
		("{ maxWait: 1s }", "maxPendingRequests"),
	] {
		let err = normalize(SERVICE, activation).await.expect_err(activation);
		assert!(format!("{err:#}").contains(want), "{activation}: {err:#}");
	}
}

#[tokio::test]
async fn test_activation_policy_inline_on_route() {
	let config = normalize_test_yaml(
		r#"
binds:
- port: 3000
  listeners:
  - routes:
    - policies:
        activation: { maxWait: 30s, maxPendingRequests: 8 }
      backends:
      - host: 127.0.0.1:8000
"#,
	)
	.await
	.unwrap();
	let backend = &config.listener_routes[0].1[0].backends[0];
	let is_activation = |p: &BackendTrafficPolicy| matches!(p, BackendTrafficPolicy::Activation(_));
	assert!(backend.inline_policies.iter().any(is_activation));
}

#[tokio::test]
async fn test_activation_policy_rejected_in_mcp_policies() {
	let policies = "policies: { activation: { maxWait: 30s, maxPendingRequests: 8 } }";
	let targets = "targets: [{ name: time, stdio: { cmd: uvx } }]";
	for mcp in [
		format!("{{ port: 3000, {targets}, {policies} }}"),
		format!("{{ gateways: [public], endpoints: [{{ path: /eng/mcp, {targets}, {policies} }}] }}"),
	] {
		let yaml = format!("gateways: {{ public: {{ port: 3001 }} }}\nmcp: {mcp}");
		let err = normalize_test_yaml(&yaml).await.expect_err(&yaml);
		let want = "activation is not supported in mcp policies";
		assert!(format!("{err:#}").contains(want), "{yaml}: {err:#}");
	}
}
