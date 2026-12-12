use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::Arc;

use agent_xds::XdsUpdate;
use hashbrown::HashMap as HbHashMap;
use itertools::Itertools;
use tokio::sync::watch::Sender;
use tracing::{Level, instrument};
use types::discovery::{NamespacedHostname, NetworkAddress};
use types::proto::workload::address::Type as XdsType;
use types::proto::workload::{
	Address as XdsAddress, PortList, Service as XdsService, Workload as XdsWorkload,
};

use crate::store::SelfWorkload;
use crate::types::discovery::{Endpoint, InboundProtocol, NetworkMode, Service, Workload};
use crate::types::loadbalancer::{EndpointSet, LocalityRanker};
use crate::*;

#[derive(Debug)]
pub struct Store {
	pub workloads: WorkloadStore,

	pub services: ServiceStore,

	pub self_workload: SelfWorkload,
}

impl Store {}

impl Default for Store {
	fn default() -> Self {
		Self::new()
	}
}

impl Store {
	pub fn new() -> Store {
		Store {
			workloads: WorkloadStore {
				insert_notifier: Sender::new(()),
				by_addr: Default::default(),
				by_uid: Default::default(),
				by_service: Default::default(),
			},
			services: Default::default(),
			self_workload: SelfWorkload::new(),
		}
	}

	/// Recompute every endpoint's bucket against the current locality information.
	/// Called when self-identity resolves (static or WDS).
	pub fn rebucket_all(&self) {
		let Some(source) = self.self_workload.get() else {
			return;
		};
		for services in self.services.by_host.values() {
			for svc in services {
				let ranker = LocalityRanker::new(svc.load_balancer.as_ref(), Some(source));

				// bucket count should only change on service updates
				// if this assertion fails that means:
				// - ranker has more buckets can lead to endpoints being dropped
				// - ranker has fewer buckets can lead to stale endpoints in higher buckets
				debug_assert_eq!(
					ranker.priority_levels(),
					svc.endpoints.num_buckets(),
					"bucket count changed unexpectedly",
				);

				svc.endpoints.rebucket(|ep: &Endpoint| {
					let wl = &self.workloads.find_uid(&ep.workload_uid)?;
					ranker.bucket_for(wl)
				});
			}
		}
	}

	pub fn insert_address(&mut self, a: XdsAddress) -> anyhow::Result<()> {
		match a.r#type {
			Some(XdsType::Workload(w)) => self.insert_workload(w),
			Some(XdsType::Service(s)) => self.insert_service(s),
			_ => Err(anyhow::anyhow!("unknown address type")),
		}
	}
	#[instrument(
		level = Level::TRACE,
		name="insert_workload",
		skip_all,
		fields(uid=%w.uid),
	)]
	pub fn insert_workload(&mut self, w: XdsWorkload) -> anyhow::Result<()> {
		debug!(uid=%w.uid, "handling insert");

		// Clone services, so we can pass full ownership of the rest of XdsWorkload to build our Workload
		// object, which doesn't include Services.
		// In theory, I think we could avoid this if Workload::try_from returning the services.
		// let services = w.services.clone();
		// Convert the workload.
		let (workload, services) = Workload::try_from_xds_with_services(w)?;
		let workload = Arc::new(workload);

		// First, remove the entry entirely to make sure things are cleaned up properly.
		self.remove_workload_for_insert(&workload.uid);

		// Lock and upstate the stores.
		self.workloads.insert(workload.clone());
		self
			.services
			.insert_endpoint_for_services(&workload, &services, self.self_workload.get())?;

		Ok(())
	}

	#[instrument(
        level = Level::TRACE,
        name="insert_service",
        skip_all,
        fields(name=%service.name),
	)]
	pub fn insert_service(&mut self, service: XdsService) -> anyhow::Result<()> {
		debug!("handling insert");
		let service = Service::try_from(&service)?;
		self.insert_service_internal(service);
		Ok(())
	}
	pub fn insert_service_internal(&mut self, mut service: Service) {
		let key = service.namespaced_hostname();
		let prev = self.services.get_by_namespaced_host(&key);

		// endpoints that came in before the service
		let had_staged = self.services.staged_services.remove(&key).is_some();

		// we don't need to rebuild endpoints when LB strategy hasn't changed
		// but if it did, we need to rebuild from WorkloadStore because the Service's
		// own list of endpoints may exclude things due to STRICT or health policy
		//
		// just to be safe, check staged endpoints before using the fastpath,
		// but we shouldn't have an existing service and staged at the same time
		if let Some(prev) = &prev
			&& prev.load_balancer == service.load_balancer
			&& !had_staged
		{
			service.endpoints = prev.endpoints.clone();
			self.services.insert(service);
			return;
		}

		let ranker = LocalityRanker::new(service.load_balancer.as_ref(), self.self_workload.get());
		service.endpoints = EndpointSet::new_empty(ranker.priority_levels());

		for wl in self.workloads.iter_by_service(&key) {
			let Some(ports) = wl.services.get(&key) else {
				continue;
			};
			if !service.should_include_endpoint(wl.status) {
				continue;
			}
			let ep = Endpoint {
				workload_uid: wl.uid.clone(),
				port: ports.clone(),
				status: wl.status,
			};
			service.endpoints.insert(ep, wl, &ranker);
		}

		self.services.insert(service);
	}

	fn remove(&mut self, xds_name: &Strng) {
		self.remove_internal(xds_name, false);
	}

	fn remove_workload_for_insert(&mut self, xds_name: &Strng) {
		self.remove_internal(xds_name, true);
	}
	#[instrument(
        level = Level::TRACE,
        name="remove",
        skip_all,
        fields(name=%xds_name, for_workload_insert=%for_workload_insert),
	)]
	fn remove_internal(&mut self, xds_name: &Strng, for_workload_insert: bool) {
		// remove workload by UID; if xds_name is a service then this will no-op
		if let Some(prev) = self.workloads.remove(&strng::new(xds_name)) {
			// Also remove service endpoints for the workload.
			self.services.remove_endpoint(&prev);

			// We removed a workload, no reason to attempt to remove a service with the same name
			return;
		}
		if for_workload_insert {
			// This is a workload, don't attempt to remove as a service
			return;
		}

		let Ok(name) = NamespacedHostname::from_str(xds_name) else {
			// we don't have namespace/hostname xds primary key for service
			warn!("tried to remove service but it did not have the expected namespace/hostname format");
			return;
		};

		if name.hostname.contains('/') {
			// avoid trying to delete obvious workload UIDs as a service,
			// which can result in noisy logs when new workloads are added
			// (we remove then add workloads on initial update)
			//
			// we can make this assumption because namespaces and hostnames cannot have `/` in them
			trace!("not a service, not attempting to delete as such",);
			return;
		}
		if !self.services.remove(&name) {
			warn!("tried to remove service, but it was not found");
		}
	}
}

/// A WorkloadStore encapsulates all information about workloads in the mesh
#[derive(Debug)]
pub struct WorkloadStore {
	// TODO this could be expanded to Sender<Workload> + a full subscriber/streaming
	// model, but for now just notifying watchers to wake when _any_ insert happens
	// is simpler (and only requires a channelsize of 1)
	insert_notifier: Sender<()>,

	/// by_service maps a service key to the workload UIDs that are a part of it
	by_service: HashMap<NamespacedHostname, HashSet<Strng>>,
	/// by_addr maps workload network addresses to workloads
	by_addr: HashMap<NetworkAddress, WorkloadByAddr>,
	/// by_uid maps workload UIDs to workloads
	pub(super) by_uid: HbHashMap<Strng, Arc<Workload>>,
}

impl WorkloadStore {
	pub fn insert(&mut self, w: Arc<Workload>) {
		// First, remove the entry entirely to make sure things are cleaned up properly.
		self.remove(&w.uid);

		if w.network_mode != NetworkMode::HostNetwork {
			for ip in &w.workload_ips {
				let k = network_addr(w.network.clone(), *ip);
				self
					.by_addr
					.entry(k)
					.and_modify(|ws| ws.insert(w.clone()))
					.or_insert_with(|| WorkloadByAddr::Single(w.clone()));
			}
		}
		for svc in w.services.keys() {
			self
				.by_service
				.entry(svc.clone())
				.or_default()
				.insert(w.uid.clone());
		}
		self.by_uid.insert(w.uid.clone(), w.clone());

		// We have stored a newly inserted workload, notify watchers
		// (if any) to wake.
		self.insert_notifier.send_replace(());
	}

	fn remove(&mut self, uid: &Strng) -> Option<Workload> {
		match self.by_uid.remove(uid) {
			None => {
				trace!("tried to remove workload but it was not found");
				None
			},
			Some(prev) => {
				if prev.network_mode != NetworkMode::HostNetwork {
					for wip in prev.workload_ips.iter() {
						if let Entry::Occupied(mut o) =
							self.by_addr.entry(network_addr(prev.network.clone(), *wip))
							&& o.get_mut().remove_uid(prev.uid.clone())
						{
							o.remove();
						}
					}
				}
				for svc in prev.services.keys() {
					if let Some(set) = self.by_service.get_mut(svc) {
						set.remove(&prev.uid);
						if set.is_empty() {
							self.by_service.remove(svc);
						}
					}
				}

				Some(prev.deref().clone())
			},
		}
	}
}

impl WorkloadStore {
	pub fn find_uid_ref(&self, uid: &Strng) -> Option<&Arc<Workload>> {
		self.by_uid.get(uid)
	}

	pub fn find_uid(&self, uid: &Strng) -> Option<Arc<Workload>> {
		self.find_uid_ref(uid).cloned()
	}

	/// Finds the workload by address, as an arc.
	pub fn find_address(&self, addr: &NetworkAddress) -> Option<Arc<Workload>> {
		self.by_addr.get(addr).map(WorkloadByAddr::get)
	}

	pub fn iter_by_service<'a>(
		&'a self,
		svc: &NamespacedHostname,
	) -> impl Iterator<Item = &'a Arc<Workload>> + 'a {
		self
			.by_service
			.get(svc)
			.into_iter()
			.flat_map(|uids| uids.iter().filter_map(|uid| self.by_uid.get(uid)))
	}

	/// Finds a workload by name and namespace.
	/// Currently O(n) as we only use it in one place at startup.
	/// Add an index if we use it on a more hot path.
	pub fn find_by_name<'a>(
		&'a self,
		name: &'a Strng,
		namespace: &'a Strng,
	) -> impl Iterator<Item = &'a Arc<Workload>> + 'a {
		self
			.by_uid
			.values()
			.filter(move |w| w.name == *name && w.namespace == *namespace)
	}

	/// Subscribe to "any workload inserted" events. The receiver's `changed()` wakes on each insert.
	pub fn subscribe_inserts(&self) -> tokio::sync::watch::Receiver<()> {
		self.insert_notifier.subscribe()
	}
}

/// Data store for service information.
#[derive(Default, Debug)]
pub struct ServiceStore {
	/// Maintains a mapping of service key -> (endpoint UID -> workload endpoint)
	/// this is used to handle ordering issues if workloads are received before services.
	pub(super) staged_services: HashMap<NamespacedHostname, HashMap<Strng, Endpoint>>,

	/// Allows for lookup of services by network address, the service's xds secondary key.
	pub(super) by_vip: HashMap<NetworkAddress, Arc<Service>>,

	/// Allows for lookup of services by hostname, and then by namespace. XDS uses a combination
	/// of hostname and namespace as the primary key. In most cases, there will be a single
	/// service for a given hostname. However, `ServiceEntry` allows hostnames to be overridden
	/// on a per-namespace basis.
	pub(super) by_host: HashMap<Strng, Vec<Arc<Service>>>,
}

impl ServiceStore {
	fn insert_endpoint_for_services(
		&mut self,
		workload: &Arc<Workload>,
		services: &HashMap<String, PortList>,
		locality_source: Option<&Workload>,
	) -> anyhow::Result<()> {
		for (namespaced_host, ports) in services {
			// Parse the namespaced hostname for the service.
			let namespaced_host = NamespacedHostname::from_str(namespaced_host)?;
			self.insert_endpoint(
				namespaced_host,
				Endpoint {
					workload_uid: workload.uid.clone(),
					port: crate::types::discovery::ports_from_xds(ports),
					status: workload.status,
				},
				workload,
				locality_source,
			)
		}
		Ok(())
	}

	fn insert_endpoint(
		&mut self,
		service_name: NamespacedHostname,
		ep: Endpoint,
		dest_workload: &Workload,
		locality_source: Option<&Workload>,
	) {
		let ep_uid = ep.workload_uid.clone();
		if let Some(svc) = self.get_by_namespaced_host(&service_name) {
			if !svc.should_include_endpoint(ep.status) {
				trace!(
					"service doesn't accept pod with status {:?}, skip",
					ep.status
				);
				return;
			}
			let ranker = LocalityRanker::new(svc.load_balancer.as_ref(), locality_source);
			svc.endpoints.insert(ep, dest_workload, &ranker);
		} else {
			// We received workload endpoints, but don't have the Service yet.
			// This can happen due to ordering issues.
			trace!("pod has service {}, but service not found", service_name);

			// Add a staged entry. This will be added to the service once we receive it.
			self
				.staged_services
				.entry(service_name.clone())
				.or_default()
				.insert(ep_uid, ep.clone());
		}
	}

	/// Removes entries for the given endpoint address.
	fn remove_endpoint(&mut self, prev_workload: &Workload) {
		let mut services_to_update = HashSet::new();
		let workload_uid = &prev_workload.uid;
		for svc in prev_workload.services.keys() {
			// Remove the endpoint from the staged services.
			self
				.staged_services
				.entry(svc.clone())
				.or_default()
				.remove(workload_uid);
			if self.staged_services[svc].is_empty() {
				self.staged_services.remove(svc);
			}

			services_to_update.insert(svc.clone());
		}

		// Now remove the endpoint from all Services.
		for svc in &services_to_update {
			if let Some(svc) = self.get_by_namespaced_host(svc) {
				svc.endpoints.remove(workload_uid.clone());
			}
		}
	}

	/// Removes the service for the given host and namespace, and returns whether something was removed
	fn remove(&mut self, namespaced_host: &NamespacedHostname) -> bool {
		match self.by_host.get_mut(&namespaced_host.hostname) {
			None => false,
			Some(services) => {
				// Remove the previous service from the by_host map.
				let Some(prev) = ({
					let mut prev = None;
					for i in 0..services.len() {
						if services[i].namespace == namespaced_host.namespace {
							// Remove this service from the list.
							prev = Some(services.remove(i));

							// If the the services list is empty, remove the entire entry.
							if services.is_empty() {
								self.by_host.remove(&namespaced_host.hostname);
							}
							break;
						}
					}
					prev
				}) else {
					// Not found.
					return false;
				};

				// Remove the entries for the previous service VIPs.
				prev.vips.iter().for_each(|addr| {
					self.by_vip.remove(addr);
				});

				// Remove the staged service.
				// TODO(nmittler): no endpoints for this service should be staged at this point.
				self.staged_services.remove(namespaced_host);

				// Remove successful.
				true
			},
		}
	}

	/// Register a service in the lookup indexes. The caller must ensure the Service's endpoints have
	/// been properly inserted and bucketed, including endpoints for staged_services.
	fn insert(&mut self, service: Service) {
		let namespaced_hostname = service.namespaced_hostname();
		let _ = self.remove(&namespaced_hostname);

		// Create the Arc.
		let service = Arc::new(service);
		let hostname = &service.hostname;

		// Map the vips to the service.
		for vip in &service.vips {
			self.by_vip.insert(vip.clone(), service.clone());
		}

		// Map the hostname to the service.
		match self.by_host.get_mut(hostname) {
			None => {
				let _ = self.by_host.insert(hostname.clone(), vec![service.clone()]);
			},
			Some(services) => {
				if let Some((cur, _)) = services
					.iter()
					.find_position(|s| s.namespace == service.namespace)
				{
					// Service already exists; replace the slot
					services[cur] = service.clone()
				} else {
					// No service exists yet, append it
					services.push(service.clone());
				}
			},
		}
	}
}

impl ServiceStore {
	/// Returns the [Service] matching the given VIP.
	pub fn get_by_vip(&self, vip: &NetworkAddress) -> Option<Arc<Service>> {
		self.by_vip.get(vip).cloned()
	}
	pub fn get_by_namespaced_host(&self, host: &NamespacedHostname) -> Option<Arc<Service>> {
		// Get the list of services that match the hostname. Typically there will only be one, but
		// ServiceEntry allows configuring arbitrary hostnames on a per-namespace basis.
		match self.by_host.get(&host.hostname) {
			None => None,
			Some(services) => {
				// Return the service that matches the requested namespace.
				for service in services {
					if service.namespace == host.namespace {
						return Some(service.clone());
					}
				}
				None
			},
		}
	}

	/// Returns all services matching the given hostname.
	pub fn get_by_hostname(&self, hostname: &str) -> Option<Vec<Arc<Service>>> {
		self.by_host.get(hostname).map(|v| v.to_vec())
	}
}

#[derive(Debug)]
/// WorkloadByAddr is a small wrapper around a single or multiple Workloads
/// We split these as in the vast majority of cases there is only a single one, so we save vec allocation.
enum WorkloadByAddr {
	Single(Arc<Workload>),
	Many(Vec<Arc<Workload>>),
}

impl WorkloadByAddr {
	// insert adds the workload
	pub fn insert(&mut self, w: Arc<Workload>) {
		match self {
			WorkloadByAddr::Single(workload) => {
				*self = WorkloadByAddr::Many(vec![workload.clone(), w]);
			},
			WorkloadByAddr::Many(v) => {
				v.push(w);
			},
		}
	}
	// remove_uid mutates the address to remove the workload referenced by the UID.
	// If 'true' is returned, there is no workload remaining at all
	pub fn remove_uid(&mut self, uid: Strng) -> bool {
		match self {
			WorkloadByAddr::Single(wl) => {
				// Remove it if the UID matches, else do nothing
				wl.uid == uid
			},
			WorkloadByAddr::Many(ws) => {
				ws.retain(|w| w.uid != uid);
				match ws.as_slice() {
					[] => true,
					[wl] => {
						// We now have one workload, transition to Single
						*self = WorkloadByAddr::Single(wl.clone());
						false
					},
					// We still have many. We removed already so no need to do anything
					_ => false,
				}
			},
		}
	}
	pub fn get(&self) -> Arc<Workload> {
		match self {
			WorkloadByAddr::Single(workload) => workload.clone(),
			WorkloadByAddr::Many(workloads) => workloads
				.iter()
				.max_by_key(|w| {
					// Setup a ranking criteria in the event of a conflict.
					// We prefer pod objects, as they are not (generally) spoof-able and is the most
					// likely to truthfully correspond to what is behind the service.
					let is_pod = w.uid.contains("//Pod/");
					// We fallback to looking for HBONE -- a resource marked as in the mesh is likely
					// to have more useful context than one not in the mesh.
					let is_hbone = w.protocol == InboundProtocol::HBONE;
					match (is_pod, is_hbone) {
						(true, true) => 3,
						(true, false) => 2,
						(false, true) => 1,
						(false, false) => 0,
					}
				})
				.expect("must have at least one workload")
				.clone(),
		}
	}
}

#[apply(schema_ser_schema!)]
pub struct Dump {
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub workloads: Vec<Arc<Workload>>,
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub services: Vec<Arc<Service>>,
}

thread_local! {
	static DISCOVERY_READ_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug)]
pub struct StoreUpdater {
	state: Arc<RwLock<Store>>,
	/// Signalled after every discovery write, including partially applied ones.
	endpoint_changes: Sender<()>,
}

impl StoreUpdater {
	/// Creates a new updater for the given stores.
	pub fn new(state: Arc<RwLock<Store>>) -> Self {
		Self {
			state,
			endpoint_changes: Sender::new(()),
		}
	}

	/// Returns a receiver that changes after every discovery write. A change is a hint to re-read:
	/// writes coalesce and most do not touch the caller's Service. To avoid lost wakeups, subscribe
	/// (or `borrow_and_update`) before reading the store. After a change, re-fetch the `Service`,
	/// because a load balancer configuration change replaces its `EndpointSet`.
	pub(crate) fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<()> {
		self.endpoint_changes.subscribe()
	}
	#[track_caller]
	pub fn read(&self) -> crate::store::ReadGuard<'_, Store> {
		crate::store::ReadGuard::new(&self.state, &DISCOVERY_READ_DEPTH)
	}
	/// Like `read`, but returns `None` instead of waiting while a writer holds the lock, so async
	/// callers with a deadline can wait for the writer without blocking their thread.
	pub(crate) fn try_read(&self) -> Option<crate::store::ReadGuard<'_, Store>> {
		crate::store::ReadGuard::try_new(&self.state, &DISCOVERY_READ_DEPTH)
	}
	/// Reads the store without blocking the async worker thread while a discovery write holds the
	/// lock. Every write goes through `write_and_notify`, so marking `endpoint_changes` seen before
	/// `try_read` guarantees a wakeup once the contending writer releases the lock, with no polling.
	pub(crate) async fn read_with<R>(&self, mut f: impl FnMut(&Store) -> R) -> R {
		let mut changes = self.subscribe_changes();
		loop {
			changes.borrow_and_update();
			if let Some(guard) = self.try_read() {
				return f(&guard);
			}
			// The sender lives on `self`, so `changed()` only returns `Ok(())`.
			let _ = changes.changed().await;
		}
	}
	/// Applies a write, then notifies `subscribe_changes` receivers once the lock is released, even
	/// when `f` fails or panics: a partially applied write is still a change and readers waiting in
	/// `read_with` must always be woken once the lock drops.
	fn write_and_notify<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R {
		struct NotifyOnDrop<'a>(&'a Sender<()>);
		impl Drop for NotifyOnDrop<'_> {
			fn drop(&mut self) {
				self.0.send_replace(());
			}
		}
		// Local variables drop in reverse declaration order (LIFO), so `s` releases the write lock
		// before `_notify` signals `endpoint_changes`, even if `f` panics.
		let _notify = NotifyOnDrop(&self.endpoint_changes);
		let mut s = self.state.write().expect("mutex acquired");
		f(&mut s)
	}
	pub fn dump(&self) -> Dump {
		let store = self.read();
		// Services all have hostname, so use that as the key
		let services: Vec<_> = store
			.services
			.by_host
			.iter()
			.sorted_by_key(|k| k.0)
			.flat_map(|k| k.1)
			.cloned()
			.collect();
		// Workloads all have a UID, so use that as the key
		let workloads: Vec<_> = store
			.workloads
			.by_uid
			.iter()
			.sorted_by_key(|k| k.0)
			.map(|k| k.1.clone())
			.collect();
		Dump {
			workloads,
			services,
		}
	}
	pub fn sync_local(
		&self,
		services: Vec<Service>,
		workloads: Vec<LocalWorkload>,
		prev: PreviousState,
	) -> anyhow::Result<PreviousState> {
		self.write_and_notify(|s| Self::sync_local_locked(s, services, workloads, prev))
	}

	fn sync_local_locked(
		s: &mut Store,
		services: Vec<Service>,
		workloads: Vec<LocalWorkload>,
		prev: PreviousState,
	) -> anyhow::Result<PreviousState> {
		let mut old_workloads = prev.workloads;
		let mut old_services = prev.services;
		let mut next_state = PreviousState {
			services: Default::default(),
			workloads: Default::default(),
		};
		let source = s.self_workload.get().cloned();
		for wl in workloads {
			trace!("inserting local workload {}", &wl.workload.uid);
			let mut workload = wl.workload;
			// Merge the LocalWorkload's per-service port maps into Workload.services so the
			// workload carries the full membership info. `insert_service_internal` relies on
			// this to rebuild the EndpointSet when a Service's LB config changes.
			for (host, ports) in &wl.services {
				let Some((namespace, hostname)) = host.split_once('/') else {
					continue;
				};
				workload.services.insert(
					NamespacedHostname {
						namespace: namespace.into(),
						hostname: hostname.into(),
					},
					ports.clone(),
				);
			}
			let w = Arc::new(workload);
			// First, remove the entry entirely to make sure things are cleaned up properly.
			s.remove_workload_for_insert(&w.uid);

			// Lock and upstate the stores.
			s.workloads.insert(w.clone());
			let services: HashMap<String, PortList> = wl
				.services
				.into_iter()
				.map(|(k, v)| (k, crate::types::discovery::port_list_from_ports(v)))
				.collect();
			s.services
				.insert_endpoint_for_services(&w, &services, source.as_ref())?;
			old_workloads.remove(&w.uid);
			next_state.workloads.insert(w.uid.clone());
		}
		for svc in services {
			let key = svc.namespaced_hostname();
			s.insert_service_internal(svc);
			old_services.remove(&key);
			next_state.services.insert(key);
		}
		for remaining_service in old_services {
			s.services.remove(&remaining_service);
		}
		for remaining_workload in old_workloads {
			if let Some(prev) = s.workloads.remove(&remaining_workload) {
				// Also remove service endpoints for the workload.
				s.services.remove_endpoint(&prev);
			}
		}
		Ok(next_state)
	}
}

pub fn network_addr(network: Strng, vip: IpAddr) -> NetworkAddress {
	NetworkAddress {
		network,
		address: vip,
	}
}

impl agent_xds::Handler<XdsAddress> for StoreUpdater {
	fn handle(
		&self,
		updates: Box<&mut dyn Iterator<Item = agent_xds::XdsUpdate<XdsAddress>>>,
	) -> Result<(), Vec<agent_xds::RejectedConfig>> {
		// Rejected resources do not roll back accepted ones, so notify regardless of the result.
		self.write_and_notify(|state| {
			let handle = |res: XdsUpdate<XdsAddress>| {
				match res {
					XdsUpdate::Update(w) => state.insert_address(w.resource)?,
					XdsUpdate::Remove(name) => {
						debug!("handling delete {}", name);
						state.remove(&strng::new(name))
					},
				}
				Ok(())
			};
			agent_xds::handle_single_resource(updates, handle)
		})
	}
}

#[derive(Clone, Debug, Default)]
pub struct PreviousState {
	pub workloads: HashSet<Strng>,
	pub services: HashSet<NamespacedHostname>,
}

#[serde_with::serde_as]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalWorkload {
	#[serde(flatten)]
	pub workload: Workload,
	#[serde_as(as = "HashMap<_, HashMap<crate::types::discovery::PortKey, _>>")]
	pub services: HashMap<String, HashMap<u16, u16>>,
}

#[cfg(test)]
#[path = "discovery_test.rs"]
mod tests;
