//! Activation policy conversion from xDS.

use super::*;

fn activation_spec(
	max_wait: Option<prost_types::Duration>,
	max_pending_requests: u32,
) -> proto::agent::BackendPolicySpec {
	use crate::types::proto::agent::backend_policy_spec as bps;
	proto::agent::BackendPolicySpec {
		kind: Some(bps::Kind::Activation(bps::Activation {
			max_wait,
			max_pending_requests,
		})),
	}
}

fn activation_wait(seconds: i64, nanos: i32) -> Option<prost_types::Duration> {
	Some(prost_types::Duration { seconds, nanos })
}

fn activation_service(port: Option<u32>) -> proto::agent::policy_target::Kind {
	proto::agent::policy_target::Kind::Service(proto::agent::policy_target::ServiceTarget {
		namespace: "apps".to_string(),
		hostname: "checkout.apps.svc.cluster.local".to_string(),
		port,
	})
}

fn activation_targeted(
	kind: proto::agent::policy_target::Kind,
	spec: proto::agent::BackendPolicySpec,
) -> Result<TargetedPolicy, ProtoError> {
	let policy = proto::agent::Policy {
		key: "activation".to_string(),
		name: None,
		target: Some(proto::agent::PolicyTarget { kind: Some(kind) }),
		creation_timestamp: 0,
		inheritance: proto::agent::policy::Inheritance::Default as i32,
		kind: Some(proto::agent::policy::Kind::Backend(spec)),
	};
	targeted_policy_from_proto(&policy, None, &mut Diagnostics::default())
}

#[test]
fn activation_policy_from_proto_validates_fields() {
	let policy = activation_targeted(
		activation_service(None),
		activation_spec(activation_wait(30, 0), 64),
	)
	.expect("valid activation");
	let PolicyType::Backend(BackendTrafficPolicy::Activation(policy)) = policy.policy else {
		panic!("expected an activation policy");
	};
	assert_eq!(policy.max_wait, Duration::from_secs(30));
	assert_eq!(policy.max_pending_requests.get(), 64);

	// Bounds match the CRD: 1ms..=2m and 1..=1024.
	for valid in [
		activation_spec(activation_wait(0, 1_000_000), 1),
		activation_spec(activation_wait(120, 0), 1024),
	] {
		activation_targeted(activation_service(None), valid.clone())
			.unwrap_or_else(|e| panic!("{valid:?} should be valid: {e}"));
	}
	for invalid in [
		activation_spec(None, 1),
		activation_spec(activation_wait(0, 0), 1),
		activation_spec(activation_wait(-1, 0), 1),
		// Mixed signs must be rejected rather than clamped to 500ms.
		activation_spec(activation_wait(-5, 500_000_000), 1),
		// Mixed signs with a positive total, and out-of-range nanos, are not normalized.
		activation_spec(activation_wait(1, -500_000_000), 1),
		activation_spec(activation_wait(1, 1_000_000_000), 1),
		activation_spec(activation_wait(0, 999_999), 1),
		activation_spec(activation_wait(120, 1), 1),
		activation_spec(activation_wait(1, 0), 0),
		activation_spec(activation_wait(1, 0), 1025),
	] {
		assert!(
			activation_targeted(activation_service(None), invalid.clone()).is_err(),
			"{invalid:?}"
		);
	}
}

/// Inline backend, AI provider, callout, and route backend policy lists cannot carry
/// activation, because it must name the Service or route it holds traffic for.
#[test]
fn activation_policy_from_proto_rejects_inline() {
	let inline_err = "activation is only supported as a policy targeting a service or route";
	let spec = || activation_spec(activation_wait(30, 0), 64);
	let err = backend_policy_from_proto(&spec(), &mut Diagnostics::default()).unwrap_err();
	assert!(err.to_string().contains(inline_err), "{err}");
	let err = backend_policies_from_proto(&[spec()], &mut Diagnostics::default()).unwrap_err();
	assert!(err.to_string().contains(inline_err), "{err}");
	let inline_backend = proto::agent::Backend {
		key: "apps/static".to_string(),
		name: Some(proto::agent::ResourceName {
			name: "static".to_string(),
			namespace: "apps".to_string(),
			kind: None,
		}),
		kind: Some(proto::agent::backend::Kind::Static(
			proto::agent::StaticBackend {
				host: "127.0.0.1".to_string(),
				port: 8080,
				..Default::default()
			},
		)),
		inline_policies: vec![spec()],
	};
	let err =
		backend_with_policies_from_proto(&inline_backend, &mut Diagnostics::default()).unwrap_err();
	assert!(err.to_string().contains(inline_err), "{err}");
	let route_backend = proto::agent::RouteBackend {
		backend_policies: vec![spec()],
		..Default::default()
	};
	let err =
		route_backend_reference_from_proto(&route_backend, &mut Diagnostics::default()).unwrap_err();
	assert!(err.to_string().contains(inline_err), "{err}");
}

#[test]
fn activation_policy_from_proto_validates_targets() {
	use crate::types::proto::agent::policy_target as tgt;

	let targeted = |kind| activation_targeted(kind, activation_spec(activation_wait(30, 0), 64));
	let route = |route_rule: Option<&str>, kind: &str| {
		tgt::Kind::Route(tgt::RouteTarget {
			name: "checkout".to_string(),
			namespace: "apps".to_string(),
			route_rule: route_rule.map(str::to_string),
			kind: kind.to_string(),
		})
	};
	for valid in [
		activation_service(Some(8080)),
		activation_service(None),
		route(None, "HTTPRoute"),
		route(Some("rule-0"), "GRPCRoute"),
	] {
		targeted(valid.clone())
			.unwrap_or_else(|e| panic!("{valid:?} should be a valid activation target: {e}"));
	}

	// A Service port beyond u16 is rejected rather than truncated to another port.
	let err = targeted(activation_service(Some(65616))).unwrap_err();
	assert!(
		err.to_string().contains("invalid service port: 65616"),
		"{err}"
	);

	for invalid in [
		tgt::Kind::Backend(tgt::BackendTarget {
			name: "checkout".to_string(),
			namespace: "apps".to_string(),
			section: None,
			kind: None,
		}),
		tgt::Kind::Gateway(tgt::GatewayTarget {
			name: "gw".to_string(),
			namespace: "apps".to_string(),
			listener: None,
			port: None,
		}),
		tgt::Kind::Gateway(tgt::GatewayTarget {
			name: "gw".to_string(),
			namespace: "apps".to_string(),
			listener: Some("http".to_string()),
			port: None,
		}),
		tgt::Kind::ListenerSet(tgt::ListenerSetTarget {
			name: "ls".to_string(),
			namespace: "apps".to_string(),
			section: None,
		}),
		route(None, "TCPRoute"),
		route(None, "TLSRoute"),
	] {
		let err = targeted(invalid).unwrap_err();
		assert!(
			err
				.to_string()
				.contains("activation policy may only target a service, HTTPRoute, or GRPCRoute"),
			"{err}"
		);
	}
}
