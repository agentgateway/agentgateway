use super::*;
use crate::types::agent::{RouteBackendTarget, SimpleBackendReference};

#[derive(Serialize)]
struct EffectivePolicies {
	listeners: BTreeMap<ListenerKey, EffectiveListener>,
}

#[derive(Serialize)]
struct EffectiveListener {
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	gateway: TrafficPolicySources,
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	routes: BTreeMap<RouteKey, EffectiveRoute>,
}

#[derive(Serialize)]
struct EffectiveRoute {
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	traffic: TrafficPolicySources,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	backends: Vec<EffectiveBackend>,
}

#[derive(Serialize)]
struct EffectiveBackend {
	#[serde(flatten)]
	target: RouteBackendTarget,
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	policies: BackendPolicySources,
	#[serde(skip_serializing_if = "BTreeMap::is_empty")]
	sections: BTreeMap<Strng, BackendPolicySources>,
}

impl StoreUpdater {
	pub(crate) fn effective_policies(&self) -> impl Serialize + use<> {
		let store = self.read();
		let listeners = store
			.binds
			.keys()
			.filter_map(|key| store.listeners.get(key))
			.flat_map(|set| set.iter())
			.map(|listener| (listener.key.clone(), store.effective_listener(listener)))
			.collect();
		EffectivePolicies { listeners }
	}
}

impl Store {
	fn effective_listener(&self, listener: &Listener) -> EffectiveListener {
		let gateway = self.gateway_policy_sources(&listener.name, &listener.inline_policies);
		let mut routes = BTreeMap::new();
		for route in self
			.get_listener_routes(&listener.key)
			.iter()
			.flat_map(|r| r.iter())
		{
			let path = RoutePath {
				listener: &listener.name,
				service: route.service_key.as_ref(),
				routes: vec![&route.name],
				route_inlines: vec![route.inline_policies.as_slice()],
			};
			let traffic = self.route_policy_sources(&path);
			let backends: Vec<_> = route
				.backends
				.iter()
				.filter_map(|reference| self.effective_backend(reference, &path))
				.collect();
			if !traffic.is_empty() || !backends.is_empty() {
				routes.insert(route.key.clone(), EffectiveRoute { traffic, backends });
			}
		}
		EffectiveListener { gateway, routes }
	}

	fn effective_backend(
		&self,
		reference: &RouteBackendReference,
		path: &RoutePath<'_>,
	) -> Option<EffectiveBackend> {
		let inline_name;
		let mut backend = None;
		let mut inline = &[][..];
		let target = match &reference.target {
			RouteBackendTarget::Backend(key) => {
				let b = self.backends.get(key)?;
				inline = &b.inline_policies;
				backend = Some(&b.backend);
				b.backend.target_ref()
			},
			RouteBackendTarget::Service { name, port } => BackendTargetRef::Service {
				hostname: &name.hostname,
				namespace: &name.namespace,
				port: Some(*port),
			},
			RouteBackendTarget::InlineBackend(t) => {
				inline_name = t.to_string();
				BackendTargetRef::Backend {
					name: &inline_name,
					namespace: "",
					section: None,
					kind: None,
				}
			},
			RouteBackendTarget::RouteGroup(_) | RouteBackendTarget::Invalid => return None,
		};
		let base = self.backend_policies_recorded(
			target,
			&[inline, &reference.inline_policies],
			Some(path.clone()),
		);
		let mut sections = BTreeMap::new();
		let mut section = |name: &agent::ResourceName, key: &Strng, inline: &[BackendTrafficPolicy]| {
			let target = BackendTargetRef::Backend {
				name: &name.name,
				namespace: &name.namespace,
				kind: name.kind.as_deref(),
				section: Some(key),
			};
			let policies = self.sub_backend_policies_recorded(target, Some(inline));
			let sources = base.clone().merge(policies).sources;
			if !sources.is_empty() {
				sections.insert(key.clone(), sources);
			}
		};
		match backend {
			Some(Backend::MCP(name, group)) => {
				for server in &group.targets {
					let inline = match server.spec.backend() {
						Some(SimpleBackendReference::Backend(key)) => {
							let Some(b) = self.backends.get(key) else {
								continue;
							};
							b.inline_policies.as_slice()
						},
						_ => &[],
					};
					section(name, &server.name, inline);
				}
			},
			Some(Backend::AI(name, ai)) => ai
				.providers
				.for_each_endpoint(|p| section(name, &p.name, &p.inline_policies)),
			_ => {},
		}
		if base.sources.is_empty() && sections.is_empty() {
			return None;
		}
		Some(EffectiveBackend {
			target: reference.target.clone(),
			policies: base.sources,
			sections,
		})
	}
}
