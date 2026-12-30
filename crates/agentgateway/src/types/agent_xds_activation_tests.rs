use proto::agent::{backend_policy_spec as bps, policy_target as tgt};

use super::*;

fn activation(seconds: i64, nanos: i32, max_pending_requests: u32) -> bps::Activation {
	bps::Activation {
		max_wait: Some(prost_types::Duration { seconds, nanos }),
		max_pending_requests,
	}
}

fn spec(activation: bps::Activation) -> proto::agent::BackendPolicySpec {
	proto::agent::BackendPolicySpec {
		kind: Some(bps::Kind::Activation(activation)),
	}
}

fn service_target() -> tgt::Kind {
	tgt::Kind::Service(tgt::ServiceTarget {
		namespace: "apps".to_string(),
		hostname: "checkout.apps.svc.cluster.local".to_string(),
		port: None,
	})
}

fn policy(kind: tgt::Kind, activation: bps::Activation) -> proto::agent::Policy {
	proto::agent::Policy {
		key: "activation".to_string(),
		target: Some(proto::agent::PolicyTarget { kind: Some(kind) }),
		kind: Some(proto::agent::policy::Kind::Backend(spec(activation))),
		..Default::default()
	}
}

fn convert(kind: tgt::Kind, activation: bps::Activation) -> Result<TargetedPolicy, ProtoError> {
	targeted_policy_from_proto(&policy(kind, activation), None, &mut Diagnostics::default())
}

#[test]
fn validates_fields() {
	for (seconds, nanos, limit) in [(0, 1_000_000, 1), (120, 0, 1024)] {
		let policy = convert(service_target(), activation(seconds, nanos, limit)).unwrap();
		let PolicyType::Backend(BackendTrafficPolicy::Activation(policy)) = policy.policy else {
			panic!("expected an activation policy");
		};
		assert_eq!(policy.max_wait, Duration::new(seconds as u64, nanos as u32));
		assert_eq!(policy.max_pending_requests.get(), limit);
	}
	for invalid in [
		bps::Activation {
			max_wait: None,
			max_pending_requests: 1,
		},
		activation(-1, 0, 1),
		activation(0, 999_999, 1),
		activation(120, 1, 1),
		activation(1, 0, 0),
		activation(1, 0, 1025),
	] {
		convert(service_target(), invalid).expect_err(&format!("{invalid:?}"));
	}
}

#[test]
fn validates_targets() {
	let route = |kind: &str| {
		tgt::Kind::Route(tgt::RouteTarget {
			name: "checkout".to_string(),
			namespace: "apps".to_string(),
			route_rule: None,
			kind: kind.to_string(),
		})
	};
	for valid in [service_target(), route("HTTPRoute"), route("GRPCRoute")] {
		convert(valid, activation(30, 0, 64)).unwrap();
	}
	for invalid in [
		tgt::Kind::Backend(Default::default()),
		tgt::Kind::Gateway(Default::default()),
		tgt::Kind::ListenerSet(Default::default()),
		route("TCPRoute"),
		route("TLSRoute"),
	] {
		let err = convert(invalid, activation(30, 0, 64)).unwrap_err();
		assert!(err.to_string().contains("may only target"), "{err}");
	}
	let err = backend_policy_from_proto(&spec(activation(30, 0, 64)), &mut Diagnostics::default());
	assert!(err.unwrap_err().to_string().contains("only supported"));
}

#[test]
fn store_rejects_invalid_policy_and_keeps_previous() {
	use agent_xds::{Handler, XdsResource, XdsUpdate};
	use proto::agent::{Resource, resource};

	let stores = crate::store::Stores::default();
	let apply = |activation| {
		let update = XdsUpdate::Update(XdsResource {
			name: "activation".into(),
			resource: Resource {
				kind: Some(resource::Kind::Policy(policy(service_target(), activation))),
			},
		});
		stores.binds.handle(Box::new(&mut std::iter::once(update)))
	};
	let applied = || {
		let target = BackendTargetRef::Service {
			hostname: "checkout.apps.svc.cluster.local",
			namespace: "apps",
			port: None,
		};
		let policies = stores.read_binds().backend_policies(target, &[], None);
		policies.activation.map(|p| p.max_pending_requests.get())
	};

	apply(activation(30, 0, 64)).unwrap();
	assert_eq!(applied(), Some(64));
	let rejects = apply(activation(30, 0, 0)).unwrap_err();
	assert_eq!(rejects.len(), 1);
	let reject = rejects[0].to_string();
	assert!(reject.starts_with("activation [error]:"), "{reject}");
	assert_eq!(applied(), Some(64));
}
