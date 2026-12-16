use agent_xds::{Handler, XdsResource};

use super::*;
use crate::types::discovery::{
	HealthStatus, LoadBalancer, LoadBalancerHealthPolicy, LoadBalancerMode,
};
use crate::types::proto::workload::Port;

const NS: &str = "ns";

fn key(host: &str) -> NamespacedHostname {
	NamespacedHostname {
		namespace: NS.into(),
		hostname: host.into(),
	}
}

fn new_updater() -> StoreUpdater {
	StoreUpdater::new(Arc::new(RwLock::new(Store::new())))
}

fn xds_service(host: &str) -> XdsUpdate<XdsAddress> {
	XdsUpdate::Update(XdsResource {
		name: strng::format!("{NS}/{host}"),
		resource: XdsAddress {
			r#type: Some(XdsType::Service(XdsService {
				name: host.into(),
				namespace: NS.into(),
				hostname: host.into(),
				ports: vec![Port {
					service_port: 80,
					target_port: 8080,
					app_protocol: 0,
				}],
				..Default::default()
			})),
		},
	})
}

fn xds_workload(uid: &str, host: &str) -> XdsUpdate<XdsAddress> {
	XdsUpdate::Update(XdsResource {
		name: uid.into(),
		resource: XdsAddress {
			r#type: Some(XdsType::Workload(XdsWorkload {
				uid: uid.into(),
				name: uid.into(),
				namespace: NS.into(),
				services: HashMap::from([(
					format!("{NS}/{host}"),
					crate::types::discovery::port_list_from_ports(HashMap::from([(80, 8080)])),
				)]),
				..Default::default()
			})),
		},
	})
}

fn apply(updater: &StoreUpdater, updates: Vec<XdsUpdate<XdsAddress>>) {
	let mut updates = updates.into_iter();
	updater
		.handle(Box::new(&mut updates))
		.expect("updates accepted");
}

/// `None` when the service does not exist.
fn endpoints_empty(updater: &StoreUpdater, host: &str) -> Option<bool> {
	updater
		.read()
		.services
		.get_by_namespaced_host(&key(host))
		.map(|svc| svc.endpoints.is_empty())
}

fn local_service(host: &str, load_balancer: Option<LoadBalancer>) -> Service {
	Service {
		name: host.into(),
		namespace: NS.into(),
		hostname: host.into(),
		ports: HashMap::from([(80, 8080)]),
		load_balancer,
		..Default::default()
	}
}

fn local_workload(uid: &str, host: &str, status: HealthStatus) -> LocalWorkload {
	LocalWorkload {
		workload: Workload {
			uid: uid.into(),
			name: uid.into(),
			namespace: NS.into(),
			status,
			..Default::default()
		},
		services: HashMap::from([(format!("{NS}/{host}"), HashMap::from([(80, 8080)]))]),
	}
}

impl StoreUpdater {
	/// Runs `sync_local`, calling `stall` while the write lock is held, so other tests can hold
	/// readers behind an update as it commits.
	pub(crate) fn sync_local_stalled(
		&self,
		services: Vec<Service>,
		workloads: Vec<LocalWorkload>,
		prev: PreviousState,
		stall: impl FnOnce(),
	) -> anyhow::Result<PreviousState> {
		self.write_and_notify(|s| {
			stall();
			Self::sync_local_locked(s, services, workloads, prev)
		})
	}
}

/// Whether `rx` saw a change since it last marked the value seen, marking it seen.
fn take_change(rx: &mut tokio::sync::watch::Receiver<()>) -> bool {
	rx.borrow_and_update().has_changed()
}

#[test]
fn subscribe_before_check_sees_first_endpoint() {
	let updater = new_updater();
	apply(&updater, vec![xds_service("svc")]);

	// Subscribed before the store read, so the endpoint added after the read is still seen.
	let mut changes = updater.subscribe_changes();
	assert!(!take_change(&mut changes));
	assert_eq!(endpoints_empty(&updater, "svc"), Some(true));

	apply(&updater, vec![xds_workload("w1", "svc")]);
	assert_eq!(endpoints_empty(&updater, "svc"), Some(false));
	assert!(take_change(&mut changes));
	assert!(!take_change(&mut changes));
}

#[test]
fn local_sync_signals_change() {
	let updater = new_updater();
	let mut changes = updater.subscribe_changes();
	updater
		.sync_local(
			vec![local_service("svc", None)],
			vec![local_workload("w1", "svc", HealthStatus::Healthy)],
			Default::default(),
		)
		.unwrap();
	assert_eq!(endpoints_empty(&updater, "svc"), Some(false));
	assert!(take_change(&mut changes));
}

#[test]
fn service_deletion_signals_change() {
	let updater = new_updater();
	apply(&updater, vec![xds_service("svc")]);

	let mut changes = updater.subscribe_changes();
	apply(
		&updater,
		vec![XdsUpdate::Remove(strng::format!("{NS}/svc"))],
	);
	assert_eq!(endpoints_empty(&updater, "svc"), None);
	assert!(take_change(&mut changes));
}

#[test]
fn lb_config_rebuild_signals_change_and_replaces_endpoint_set() {
	let updater = new_updater();
	// An unhealthy endpoint is excluded under the default OnlyHealthy policy.
	let workloads = || vec![local_workload("w1", "svc", HealthStatus::Unhealthy)];
	let prev = updater
		.sync_local(
			vec![local_service("svc", None)],
			workloads(),
			Default::default(),
		)
		.unwrap();
	assert_eq!(endpoints_empty(&updater, "svc"), Some(true));

	let mut changes = updater.subscribe_changes();
	let parked = updater
		.read()
		.services
		.get_by_namespaced_host(&key("svc"))
		.unwrap();

	let allow_all = LoadBalancer {
		routing_preferences: vec![],
		mode: LoadBalancerMode::Standard,
		health_policy: LoadBalancerHealthPolicy::AllowAll,
	};
	updater
		.sync_local(
			vec![local_service("svc", Some(allow_all))],
			workloads(),
			prev,
		)
		.unwrap();
	assert!(take_change(&mut changes));

	// The old EndpointSet is stale, so a woken caller must re-fetch.
	assert!(parked.endpoints.is_empty());
	assert_eq!(endpoints_empty(&updater, "svc"), Some(false));
}

#[test]
fn partially_rejected_xds_batch_signals_change() {
	let updater = new_updater();
	apply(&updater, vec![xds_service("svc")]);

	let mut changes = updater.subscribe_changes();
	// The second resource has no address type, so the batch is rejected after the first
	// resource is applied.
	let bad = XdsUpdate::Update(XdsResource {
		name: "bad".into(),
		resource: XdsAddress { r#type: None },
	});
	let mut updates = vec![xds_workload("w1", "svc"), bad].into_iter();
	let rejected = updater
		.handle(Box::new(&mut updates))
		.expect_err("bad resource rejected");
	assert_eq!(rejected.len(), 1);
	assert_eq!(endpoints_empty(&updater, "svc"), Some(false));
	assert!(take_change(&mut changes));
}

#[test]
fn partially_failed_sync_local_signals_change() {
	let updater = new_updater();
	let prev = updater
		.sync_local(vec![local_service("svc", None)], vec![], Default::default())
		.unwrap();

	let mut changes = updater.subscribe_changes();
	// The second workload names a service without a namespace, so sync_local fails after
	// the first workload's endpoint is inserted.
	let mut bad = local_workload("w2", "svc", HealthStatus::Healthy);
	bad.services = HashMap::from([("no-namespace".into(), HashMap::from([(80, 8080)]))]);
	updater
		.sync_local(
			vec![local_service("svc", None)],
			vec![local_workload("w1", "svc", HealthStatus::Healthy), bad],
			prev,
		)
		.expect_err("bad workload rejected");
	assert_eq!(endpoints_empty(&updater, "svc"), Some(false));
	assert!(take_change(&mut changes));
}

#[test]
fn clones_share_the_change_signal() {
	let updater = new_updater();
	let clone = updater.clone();
	apply(&updater, vec![xds_service("svc")]);

	let mut changes = clone.subscribe_changes();
	assert!(!take_change(&mut changes));
	apply(&updater, vec![xds_workload("w1", "svc")]);
	assert!(take_change(&mut changes));
}
