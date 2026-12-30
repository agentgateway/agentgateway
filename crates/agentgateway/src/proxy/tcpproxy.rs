use std::net::SocketAddr;
use std::sync::Arc;

use futures::pin_mut;
use rand::prelude::IndexedRandom;

use crate::cel::SourceContext;
use crate::proxy::httpproxy::BackendCall;
use crate::proxy::{ProxyError, WaypointService, httpproxy};
use crate::store::{BackendPolicies, FrontendPolices, RoutePath};
use crate::telemetry::log;
use crate::telemetry::log::{DropOnLog, RequestLog};
use crate::telemetry::metrics::TCPLabels;
use crate::transport::stream::{Socket, TCPConnectionInfo, TLSConnectionInfo, WaypointTLSInfo};
use crate::types::agent::{
	Backend, BackendReference, BackendTrafficPolicy, BackendWithPolicies, BindKey, Listener,
	ListenerProtocol, TCPRoute, TCPRouteBackend, TCPRouteBackendReference, Target, TransportProtocol,
};
use crate::types::discovery::{NetworkAddress, WaypointIdentity};
use crate::types::{agent, frontend};
use crate::{ProxyInputs, Stores, *};

#[derive(Clone)]
pub struct TCPProxy {
	pub(super) bind_name: BindKey,
	pub(super) inputs: Arc<ProxyInputs>,
	pub(super) selected_listener: Arc<Listener>,
	#[allow(unused)]
	pub(super) target_address: SocketAddr,
}

impl TCPProxy {
	pub async fn proxy(&self, connection: Socket) {
		let start = agent_core::Timestamp::now();

		let tcp = connection
			.ext::<TCPConnectionInfo>()
			.expect("tcp connection must be set");
		let src = connection
			.ext::<SourceContext>()
			.expect("source context must be set by the gateway")
			.clone();
		let mut log: DropOnLog = RequestLog::new(
			log::CelLogging::new(
				self.inputs.cfg.logging.clone(),
				self.inputs.cfg.metrics.clone(),
			),
			self.inputs.metrics.clone(),
			self.inputs.model_catalog.clone(),
			start,
			tcp.clone(),
		)
		.into();
		// Set TCP-specific logging context before any operation that can fail.
		log.with(|l| {
			l.source_context = Some(src);
			l.backend_protocol = Some(cel::BackendProtocol::tcp);
		});
		let ret = self.proxy_internal(connection, log.as_mut().unwrap()).await;
		if let Err(e) = ret {
			log.with(|l| {
				// Once the backend connection is established, a later failure may come from either side.
				l.backend_connect_failed = !matches!(e, ProxyError::UpstreamTCPProxy(_));
				l.error = Some(e.to_string());
			});
		}
	}

	async fn proxy_internal(
		&self,
		connection: Socket,
		log: &mut RequestLog,
	) -> Result<(), ProxyError> {
		let frontend_policies = {
			let binds = self.inputs.stores.read_binds();
			let bind_port = binds.bind(&self.bind_name).map(|bind| bind.address.port());
			binds.listener_frontend_policies(
				&self.selected_listener.name,
				bind_port,
				connection
					.ext::<WaypointService>()
					.map(WaypointService::as_policy_ref),
			)
		};

		// Apply frontend policies for access logging (skip tracing for TCP)
		frontend_policies.register_cel_expressions(log.cel.ctx());
		if let Some(lp) = &frontend_policies.access_log {
			httpproxy::apply_logging_policy_to_log(log, lp);
		}

		// Only sniff TLS if: From waypoint AND service port's appProtocol is TLS
		let should_sniff = connection
			.ext::<WaypointTLSInfo>()
			.map(|info| info.should_sniff_tls)
			.unwrap_or(false);

		let connection = if should_sniff {
			Self::sniff_tls_sni(connection, &frontend_policies)
				.await
				.map_err(ProxyError::Processing)?
		} else {
			connection
		};
		log.tls_info = connection.ext::<TLSConnectionInfo>().cloned();
		if let Some(actor) = connection.ext::<http::substrate::ActorIdentity>() {
			log.ate_actor_name = Some(actor.actor_name.clone());
			log.ate_actor_uid = actor.actor_uid.clone();
			log.ate_atespace = Some(actor.atespace.clone());
		}
		let sni = log
			.tls_info
			.as_ref()
			.and_then(|tls| tls.server_name.as_deref())
			.map(|s| s.to_string());
		let backend_override = connection
			.ext::<httpproxy::DynamicBackendOverride>()
			.map(|target| &target.0);
		let override_hostname = match backend_override {
			Some(Target::Hostname(hostname, _)) => Some(hostname.clone()),
			_ => None,
		};
		let destination = crate::cel::DestinationContext {
			address: self.target_address.ip(),
			port: self.target_address.port(),
			hostname: override_hostname
				.clone()
				.or_else(|| sni.as_deref().map(strng::new)),
		};
		if let Some(authz) = frontend_policies.network_authorization.as_ref() {
			authz.apply(&cel::Executor::new_tcp(
				log.source_context.as_ref(),
				&destination,
			))?;
		}
		if let Some(authz) = frontend_policies.network_ext_authz.as_ref() {
			authz
				.check_network(
					httpproxy::PolicyClient::new(self.inputs.clone()),
					log
						.source_context
						.as_ref()
						.expect("expected source context")
						.clone(),
					crate::cel::DestinationContext {
						hostname: override_hostname,
						..crate::cel::DestinationContext::from_tcp_connection(connection.tcp())
					},
				)
				.await?;
		}
		let tcp_labels = TCPLabels {
			bind: Some(&self.bind_name).into(),
			gateway: Some(&self.selected_listener.name.as_gateway_name()).into(),
			listener: self.selected_listener.name.listener_name.clone().into(),
			protocol: if log.tls_info.is_some() {
				TransportProtocol::tls
			} else {
				TransportProtocol::tcp
			},
		};
		let transport_metrics = self.inputs.metrics.track_downstream_connection(&tcp_labels);

		let selected_listener = self.selected_listener.clone();
		let inputs = self.inputs.clone();
		let bind_name = self.bind_name.clone();
		debug!(bind=%bind_name, "route for bind");
		log.bind_name = Some(bind_name.clone());
		log.listener_name = Some(selected_listener.name.clone());
		debug!(bind=%bind_name, listener=%selected_listener.key, "selected listener");

		let selected_route = select_best_route(
			sni.as_deref(),
			selected_listener.clone(),
			&self.inputs.stores,
			&self.inputs.cfg.network,
			self.target_address,
			self.inputs.cfg.self_addr.as_ref(),
		)
		.ok_or(ProxyError::RouteNotFound)?;
		log.route_name = Some(selected_route.name.clone());

		let route_path = RoutePath {
			routes: vec![&selected_route.name],
			service: selected_route.service_key.as_ref(),
			listener: &selected_listener.name,
			route_inlines: vec![&[]],
		};

		debug!(bind=%bind_name, listener=%selected_listener.key, route=%selected_route.key, "selected route");
		let selected_backend =
			select_tcp_backend(selected_route.as_ref()).ok_or(ProxyError::NoValidBackends)?;
		let selected_backend = resolve_backend(selected_backend, self.inputs.as_ref())?;
		let backend_policies = get_backend_policies(
			&self.inputs,
			&selected_backend.backend,
			&selected_backend.inline_policies,
			Some(route_path),
		);

		let hbone_source = connection
			.ext::<WaypointService>()
			.map(|_| crate::client::HboneSourceRole::Waypoint)
			.or(Some(crate::client::HboneSourceRole::Gateway));
		let mut backend_call = if let Some(target) = backend_override {
			if !matches!(selected_backend.backend.backend, Backend::Dynamic(_, _)) {
				return Err(ProxyError::SubstrateEgressDenied(
					"substrate egress requires a dynamic TCP route backend".to_owned(),
				));
			}
			BackendCall::new(target.clone(), backend_policies)
		} else {
			Self::build_backend_call(
				&mut Some(log),
				Some(&destination),
				&inputs,
				&selected_backend.backend.backend,
				backend_policies,
				hbone_source,
			)?
		};
		if let Some(tunnel) = backend_call.backend_policies.tunnel.clone() {
			let proxy =
				resolve_tunnel_backend_call(&mut Some(log), Some(&destination), &inputs, &tunnel)?;
			let token = match &proxy.backend_policies.backend_auth {
				Some(auth) => {
					// There is no HTTP request here, so only auth that does not depend on one can succeed.
					let mut req = http::Request::new(http::Body::empty());
					Box::pin(http::auth::tunnel_auth_header(&inputs, auth, &mut req)).await?
				},
				None => None,
			};
			backend_call.tunnel = Some(Box::new(httpproxy::TunnelCall {
				proxy,
				mode: tunnel.mode,
				token,
				headers: vec![],
			}));
		}

		let bi = selected_backend.backend.backend.backend_info();
		log.endpoint = Some(backend_call.target.clone());
		log.backend_info = Some(bi);

		let transport = crate::proxy::httpproxy::build_transport(
			&inputs,
			&backend_call,
			hbone_source,
			backend_call.backend_policies.backend_tls.clone(),
			// TODO: for TCP we should actually probably do something here: telling it to not use ALPN at all?
			None,
		)
		.await?;

		// export rx/tx bytes on drop
		let mut connection = connection;
		connection.set_transport_metrics(transport_metrics);

		inputs
			.upstream
			.call_tcp(client::TCPCall {
				source: connection,
				target: backend_call.target,
				connection: client::ConnectionConfig {
					transport,
					tcp: backend_call.backend_policies.tcp.clone(),
					max_connection_duration: None,
					backend: Some(selected_backend.backend.backend.name()),
				},
				dynamic_backend: matches!(selected_backend.backend.backend, Backend::Dynamic(_, _)),
			})
			.await?;
		Ok(())
	}

	pub fn build_backend_call(
		log: &mut Option<&mut RequestLog>,
		destination: Option<&crate::cel::DestinationContext>,
		inputs: &ProxyInputs,
		selected_backend: &Backend,
		backend_policies: BackendPolicies,
		hbone_source: Option<crate::client::HboneSourceRole>,
	) -> Result<BackendCall, ProxyError> {
		let backend_call = match &selected_backend {
			Backend::Service(svc, port) => httpproxy::build_service_call(
				inputs,
				backend_policies.into(),
				log,
				httpproxy::ServiceCallOverride::default(),
				svc,
				port,
				destination.and_then(|destination| destination.hostname.as_deref()),
				hbone_source,
			)?,
			Backend::Opaque(_, target) => BackendCall::new(target.clone(), backend_policies),
			Backend::Dynamic(_, target) => {
				let destination = destination.ok_or_else(|| {
					ProxyError::ProcessingString(
						"dynamic TCP backend requires destination context".to_string(),
					)
				})?;
				let source = log.as_deref().and_then(|log| log.source_context.as_ref());
				let executor = crate::cel::Executor::new_tcp(source, destination);
				let target = httpproxy::resolve_dynamic_backend_target(None, &executor, target, || {
					let hostname = destination.hostname.as_ref().ok_or_else(|| {
						ProxyError::ProcessingString(
							"dynamic TCP backend requires a TLS SNI hostname".to_string(),
						)
					})?;
					Ok(Target::from((hostname.as_str(), destination.port)))
				})?;
				BackendCall::new(target, backend_policies)
			},
			Backend::Aws(_, config) => {
				let default_policies = BackendPolicies {
					backend_tls: Some(http::backendtls::SYSTEM_TRUST.clone()),
					backend_auth: Some(http::auth::BackendAuth::new(
						http::auth::BackendAuthKind::Aws(http::auth::AwsAuth::Implicit {
							service_name: None,
							region: None,
							assume_role: None,
							source_credentials_cache: Default::default(),
							assume_role_cache: Default::default(),
						}),
					)),
					..Default::default()
				};
				BackendCall::new(
					Target::Hostname(config.get_host().into(), 443),
					default_policies.merge(backend_policies),
				)
			},
			Backend::Invalid => return Err(ProxyError::BackendDoesNotExist),
			Backend::MCP(_, _)
			| Backend::AI(_, _)
			| Backend::LLMRouter(_, _)
			| Backend::Internal(_, _) => return Err(ProxyError::InvalidBackendType),
		};
		Ok(backend_call)
	}

	async fn sniff_tls_sni(raw_stream: Socket, policies: &FrontendPolices) -> anyhow::Result<Socket> {
		let def = frontend::TLS::default();
		let tls_pol = policies.tls.as_ref();
		let to = tls_pol.unwrap_or(&def).handshake_timeout;
		let handshake = async move {
			let (mut ext, counter, inner) = raw_stream.into_parts();
			let inner = Socket::new_rewind(inner);
			let acceptor =
				tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), inner);
			pin_mut!(acceptor);
			let mut start = acceptor.as_mut().await?;
			let ch = start.client_hello();
			let sni = ch.server_name().unwrap_or_default().to_string();
			start.io.rewind();
			set_sniffed_tls_server_name(&mut ext, sni);
			Ok(Socket::from_rewind(ext, counter, start.io))
		};
		tokio::time::timeout(to, handshake).await?
	}
}

fn resolve_tunnel_backend_call(
	log: &mut Option<&mut RequestLog>,
	destination: Option<&crate::cel::DestinationContext>,
	inputs: &ProxyInputs,
	tunnel: &crate::types::backend::Tunnel,
) -> Result<BackendCall, ProxyError> {
	let backend = super::resolve_tunnel_backend(&tunnel.proxy, inputs)?;
	let policies = get_backend_policies(inputs, &backend, &tunnel.policies, None);
	let mut call =
		TCPProxy::build_backend_call(log, destination, inputs, &backend.backend, policies, None)?;
	call.dynamic_backend = matches!(backend.backend, Backend::Dynamic(_, _));
	Ok(call)
}

// Preserve TLS metadata authenticated by an outer transport layer while recording
// information observed from the inner TLS ClientHello.
fn set_sniffed_tls_server_name(ext: &mut crate::transport::stream::Extension, server_name: String) {
	let existing = ext.get::<TLSConnectionInfo>().cloned().unwrap_or_default();
	ext.insert(TLSConnectionInfo {
		server_name: Some(server_name),
		..existing
	});
}

#[cfg(test)]
mod sniff_tls_sni_tests {
	use std::sync::Arc;

	use agent_core::strng;

	use crate::transport::stream::{Extension, TLSConnectionInfo};
	use crate::transport::tls::{IstioIdentity, TlsInfo};

	#[test]
	fn preserves_identity_from_wrapped_hbone_extension() {
		let src_identity = TlsInfo {
			identity: Some(IstioIdentity::new(
				strng::literal!("cluster.local"),
				strng::literal!("default"),
				strng::literal!("client"),
			)),
			spiffe_id: Some(strng::literal!(
				"spiffe://cluster.local/ns/default/sa/client"
			)),
			..Default::default()
		};
		let mut hbone = Extension::new();
		hbone.insert(TLSConnectionInfo {
			src_identity: Some(src_identity.clone()),
			..Default::default()
		});
		let mut stream = Extension::wrap(Arc::new(hbone));

		super::set_sniffed_tls_server_name(&mut stream, "backend.example.com".to_string());

		let info = stream
			.get::<TLSConnectionInfo>()
			.expect("sniffed TLS info must be present");
		assert_eq!(info.src_identity.as_ref(), Some(&src_identity));
		assert_eq!(info.server_name.as_deref(), Some("backend.example.com"));
	}
}

fn select_best_route(
	host: Option<&str>,
	listener: Arc<Listener>,
	stores: &Stores,
	network: &Strng,
	dst: SocketAddr,
	self_addr: Option<&WaypointIdentity>,
) -> Option<Arc<TCPRoute>> {
	// TCP matching is much simpler than HTTP.
	// We pick the best matching hostname, else fallback to precedence:
	//
	//  * The oldest Route based on creation timestamp.
	//  * The Route appearing first in alphabetical order by "{namespace}/{name}".

	// Assume matches are ordered already (not true today)

	// Try explicit TCP routes first
	let listener_tcp_routes = {
		let binds = stores.read_binds();
		binds.get_listener_tcp_routes(&listener.key)
	};
	if let Some(listener_tcp_routes) = listener_tcp_routes {
		for hnm in agent::HostnameMatch::all_matches_or_none(host) {
			if let Some(r) = listener_tcp_routes.get_hostname(&hnm) {
				return Some(Arc::new(r.clone()));
			}
		}
	}

	// For HBONE waypoints, check service-keyed routes then fall back to default
	if matches!(listener.protocol, ListenerProtocol::HBONE) {
		let svc = resolve_waypoint_service(stores, network, dst, self_addr)?;

		// When routes are attached to a Service via parentRef, they take priority
		// over listener-attached routes. If service routes exist but none match,
		// the request is rejected (per GAMMA spec).
		let svc_nh = svc.namespaced_hostname();
		let svc_tcp_routes = {
			let binds = stores.read_binds();
			binds.get_service_tcp_routes(&svc_nh)
		};
		if let Some(svc_tcp_routes) = svc_tcp_routes {
			for hnm in agent::HostnameMatch::all_matches(&svc.hostname) {
				// Match port-agnostic routes (service_port == 0) and those scoped to
				// this port; being port-scoped is not itself a precedence tiebreaker.
				if let Some(r) = svc_tcp_routes
					.get_hostname_routes(&hnm)
					.find(|r| r.service_port == 0 || r.service_port == dst.port())
				{
					return Some(Arc::new(r.clone()));
				}
			}
			// GAMMA: service routes exist but none matched -> reject
			return None;
		}

		// No service-keyed routes: generate default passthrough
		return Some(Arc::new(TCPRoute {
			key: strng::literal!("_waypoint-default-tcp"),
			service_key: None,
			service_port: 0,
			name: crate::types::agent::RouteName {
				name: strng::literal!("_waypoint-default-tcp"),
				namespace: svc.namespace.clone(),
				rule_name: None,
				kind: None,
			},
			hostnames: vec![],
			backends: vec![TCPRouteBackendReference {
				weight: 1,
				backend: BackendReference::Service {
					name: svc.namespaced_hostname(),
					port: dst.port(),
				},
				inline_policies: Vec::new(),
			}],
		}));
	}
	None
}

/// Resolve the waypoint service from a VIP and verify this proxy owns it.
fn resolve_waypoint_service(
	stores: &Stores,
	network: &Strng,
	dst: SocketAddr,
	self_addr: Option<&WaypointIdentity>,
) -> Option<Arc<crate::types::discovery::Service>> {
	let self_id = self_addr.or_else(|| {
		warn!("waypoint requires self address for TCP routing");
		None
	})?;

	let svc = stores
		.read_discovery()
		.services
		.get_by_vip(&NetworkAddress {
			network: network.clone(),
			address: dst.ip(),
		})?;

	if !svc.has_fronting_waypoint() {
		return None;
	}
	let is_ours = self_id.fronts_service(&svc, |a| {
		stores
			.read_discovery()
			.services
			.get_by_vip(a)
			.map(|s| (s.name.clone(), s.namespace.clone()))
	});
	if !is_ours {
		warn!(
			"service {} is not fronted by waypoint {}.{}; its waypoints are {:?}",
			svc.hostname,
			self_id.gateway,
			self_id.namespace,
			svc.fronting_waypoint_destinations(),
		);
		return None;
	}

	Some(svc)
}

fn select_tcp_backend(route: &TCPRoute) -> Option<TCPRouteBackendReference> {
	route
		.backends
		.choose_weighted(&mut rand::rng(), |b| b.weight)
		.ok()
		.cloned()
}

pub(super) fn resolve_backend(
	b: TCPRouteBackendReference,
	pi: &ProxyInputs,
) -> Result<TCPRouteBackend, ProxyError> {
	let backend = super::resolve_backend(&b.backend, pi)?;
	Ok(TCPRouteBackend {
		weight: b.weight,
		backend,
		inline_policies: b.inline_policies,
	})
}

pub fn get_backend_policies(
	inputs: &ProxyInputs,
	backend: &BackendWithPolicies,
	inline_policies: &[BackendTrafficPolicy],
	route_path: Option<RoutePath>,
) -> BackendPolicies {
	inputs.stores.read_binds().backend_policies(
		backend.backend.target_ref(),
		&[&backend.inline_policies, inline_policies],
		route_path,
	)
}

#[cfg(test)]
mod tests {
	use std::net::{IpAddr, Ipv4Addr, SocketAddr};
	use std::sync::{Arc, RwLock};

	use agent_core::strng;

	use crate::llm::catalog::ModelCatalog;
	use crate::store::{BackendPolicies, Stores};
	use crate::types::agent::{BackendReference, ListenerProtocol, SimpleBackendReference};
	use crate::types::discovery::gatewayaddress::Destination;
	use crate::types::discovery::{
		GatewayAddress, NamespacedHostname, NetworkAddress, Service, WaypointIdentity,
	};

	fn stores_with_services(services: Vec<Service>) -> Stores {
		let mut discovery_store = crate::store::DiscoveryStore::new();
		for svc in services {
			discovery_store.insert_service_internal(svc);
		}
		Stores {
			discovery: crate::store::DiscoveryStoreUpdater::new(Arc::new(RwLock::new(discovery_store))),
			binds: crate::store::BindStoreUpdater::new(Arc::new(RwLock::new(
				crate::store::BindStore::with_ipv6_enabled(true),
			))),
		}
	}

	fn make_service(
		name: &str,
		namespace: &str,
		hostname: &str,
		vip: &str,
		network: &str,
		waypoint: Option<GatewayAddress>,
	) -> Service {
		Service {
			name: strng::new(name),
			namespace: strng::new(namespace),
			hostname: strng::new(hostname),
			vips: vec![NetworkAddress {
				network: strng::new(network),
				address: vip.parse().unwrap(),
			}],
			ports: std::collections::HashMap::from([(3306, 3306)]),
			waypoint,
			..Default::default()
		}
	}

	fn make_self_addr(gateway: &str, namespace: &str) -> WaypointIdentity {
		WaypointIdentity {
			gateway: strng::new(gateway),
			namespace: strng::new(namespace),
		}
	}

	fn hbone_listener() -> Arc<crate::types::agent::Listener> {
		Arc::new(crate::types::agent::Listener {
			key: Default::default(),
			name: crate::types::agent::ListenerName {
				gateway_name: strng::EMPTY,
				gateway_namespace: strng::EMPTY,
				listener_name: strng::literal!("test"),
				listener_set: None,
			},
			hostname: Default::default(),
			protocol: ListenerProtocol::HBONE,
			..Default::default()
		})
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_for_known_service() {
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(
			route.is_some(),
			"should generate default TCP route for known service"
		);
		let route = route.unwrap();
		assert_eq!(route.key.as_str(), "_waypoint-default-tcp");
		assert_eq!(route.backends.len(), 1);
		match &route.backends[0].backend {
			BackendReference::Service { name, port } => {
				assert_eq!(name.hostname.as_str(), "mysql-db.default.svc.cluster.local");
				assert_eq!(*port, 3306);
			},
			other => panic!("expected Service backend, got {:?}", other),
		}
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_unknown_vip() {
		let stores = stores_with_services(vec![]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 99)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(route.is_none(), "should return None for unknown VIP");
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_wrong_waypoint() {
		// Service is bound to a different waypoint
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("other-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(
			route.is_none(),
			"should reject service bound to different waypoint"
		);
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_custom_cluster_domain() {
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.custom.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.custom.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(route.is_some());
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_no_waypoint_config() {
		// Service has no waypoint configuration
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			None, // No waypoint
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(
			route.is_none(),
			"should reject service without waypoint config"
		);
	}

	#[tokio::test]
	async fn test_waypoint_default_tcp_route_no_self_addr() {
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);

		let route = super::select_best_route(None, hbone_listener(), &stores, &network, dst, None);
		assert!(
			route.is_none(),
			"should return None when self_addr not configured"
		);
	}

	#[tokio::test]
	async fn test_select_best_route_hbone_generates_default() {
		let svc = make_service(
			"redis",
			"default",
			"redis.default.svc.cluster.local",
			"10.0.0.60",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("default"),
					hostname: strng::new("test-wp.default.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 60)), 6379);
		let self_addr = make_self_addr("test-wp", "default");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(
			route.is_some(),
			"HBONE listener should generate default TCP route"
		);
		assert_eq!(route.unwrap().key.as_str(), "_waypoint-default-tcp");
	}

	#[tokio::test]
	async fn test_select_best_route_non_hbone_no_default() {
		let stores = stores_with_services(vec![]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 60)), 6379);

		let listener = Arc::new(crate::types::agent::Listener {
			key: Default::default(),
			name: crate::types::agent::ListenerName {
				gateway_name: strng::EMPTY,
				gateway_namespace: strng::EMPTY,
				listener_name: strng::literal!("test"),
				listener_set: None,
			},
			hostname: Default::default(),
			protocol: ListenerProtocol::TLS(None), // Not HBONE
			..Default::default()
		});

		let route = super::select_best_route(None, listener, &stores, &network, dst, None);
		assert!(
			route.is_none(),
			"non-HBONE listener should not generate default route"
		);
	}

	#[tokio::test]
	async fn test_service_tcp_route_match() {
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let svc_key = NamespacedHostname {
			namespace: strng::new("default"),
			hostname: strng::new("mysql-db.default.svc.cluster.local"),
		};
		{
			let mut binds = stores.binds.write();
			binds.insert_service_tcp_route(
				crate::types::agent::TCPRoute {
					key: strng::literal!("mysql-tcp-route"),
					service_key: Some(svc_key.clone()),
					service_port: 0,
					name: Default::default(),
					hostnames: vec![],
					backends: vec![],
				},
				svc_key,
			);
		}
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(route.is_some(), "should match service TCP route");
		assert_eq!(route.unwrap().key.as_str(), "mysql-tcp-route");
	}

	#[tokio::test]
	async fn test_service_tcp_route_port_scoping() {
		// Two service TCP routes differ only by service_port. A connection selects
		// the route scoped to its port; a port with no matching route is rejected.
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let svc_key = NamespacedHostname {
			namespace: strng::new("default"),
			hostname: strng::new("mysql-db.default.svc.cluster.local"),
		};
		let route = |key: &'static str, port: u16| crate::types::agent::TCPRoute {
			key: strng::new(key),
			service_key: Some(svc_key.clone()),
			service_port: port,
			name: Default::default(),
			hostnames: vec![],
			backends: vec![],
		};
		{
			let mut binds = stores.binds.write();
			binds.insert_service_tcp_route(route("tcp-3306", 3306), svc_key.clone());
			binds.insert_service_tcp_route(route("tcp-5432", 5432), svc_key.clone());
		}
		let network = strng::literal!("network");
		let self_addr = make_self_addr("my-waypoint", "istio-system");
		let pick = |port: u16| {
			super::select_best_route(
				None,
				hbone_listener(),
				&stores,
				&network,
				SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), port),
				Some(&self_addr),
			)
		};

		assert_eq!(pick(3306).unwrap().key.as_str(), "tcp-3306");
		assert_eq!(pick(5432).unwrap().key.as_str(), "tcp-5432");
		// Routes exist but none match this port -> reject (GAMMA).
		assert!(pick(9999).is_none());
	}

	#[tokio::test]
	async fn test_service_tcp_route_no_routes_falls_to_default() {
		// Service exists but no service-keyed TCP routes -> default passthrough
		let svc = make_service(
			"mysql-db",
			"default",
			"mysql-db.default.svc.cluster.local",
			"10.0.0.50",
			"network",
			Some(GatewayAddress {
				destination: Destination::Hostname(NamespacedHostname {
					namespace: strng::new("istio-system"),
					hostname: strng::new("my-waypoint.istio-system.svc.cluster.local"),
				}),
				hbone_mtls_port: 15008,
			}),
		);
		let stores = stores_with_services(vec![svc]);
		let network = strng::literal!("network");
		let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50)), 3306);
		let self_addr = make_self_addr("my-waypoint", "istio-system");

		let route = super::select_best_route(
			None,
			hbone_listener(),
			&stores,
			&network,
			dst,
			Some(&self_addr),
		);
		assert!(route.is_some(), "should fall through to default");
		assert_eq!(route.unwrap().key.as_str(), "_waypoint-default-tcp");
	}

	fn make_proxy_inputs() -> Arc<crate::ProxyInputs> {
		use agent_core::metrics;
		use hickory_resolver::config::{ResolverConfig, ResolverOpts};
		use prometheus_client::registry::Registry;

		use crate::client::Client;
		use crate::{BackendConfig, client};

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
		Arc::new(crate::ProxyInputs {
			cfg: Arc::new(config),
			stores: stores.clone(),
			metrics: Arc::new(crate::metrics::Metrics::new(
				metrics::sub_registry(&mut Registry::default()),
				Default::default(),
				Default::default(),
			)),
			model_catalog: ModelCatalog::empty(),
			admin: None,
			stats: None,
			upstream: client,
			ca: None,
			spiffe: None,
			mcp_state: crate::mcp::App::new(stores, encoder),
			admission: Default::default(),
		})
	}

	fn make_aws_simple_backend() -> super::Backend {
		use crate::aws::{AwsBackendConfig, AwsService};
		super::Backend::Aws(
			crate::types::agent::ResourceName::new(strng::new("test-aws"), strng::new("ns")),
			AwsBackendConfig {
				service: AwsService::AgentCore(
					crate::agentcore::AgentCoreConfig::new(
						"arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc123".to_string(),
						None,
					)
					.unwrap(),
				),
			},
		)
	}

	#[test]
	fn test_build_backend_call_dynamic_uses_sni_and_destination_port() {
		let inputs = make_proxy_inputs();
		let backend = super::Backend::Dynamic(
			crate::types::agent::ResourceName::new(strng::new("dynamic"), strng::new("ns")),
			None,
		);
		let destination = crate::cel::DestinationContext {
			address: "127.0.0.1".parse().unwrap(),
			port: 443,
			hostname: Some(strng::new("pypi.org")),
		};
		let result = super::TCPProxy::build_backend_call(
			&mut None,
			Some(&destination),
			&inputs,
			&backend,
			BackendPolicies::default(),
			None,
		)
		.unwrap();

		assert!(matches!(
			result.target,
			super::Target::Hostname(host, 443) if host.as_str() == "pypi.org"
		));

		let destination_without_sni = crate::cel::DestinationContext {
			hostname: None,
			..destination
		};
		let error = super::TCPProxy::build_backend_call(
			&mut None,
			Some(&destination_without_sni),
			&inputs,
			&backend,
			BackendPolicies::default(),
			None,
		)
		.err()
		.expect("missing SNI must reject a dynamic TCP backend");
		assert!(error.to_string().contains("requires a TLS SNI hostname"));
	}

	#[test]
	fn test_build_backend_call_dynamic_evaluates_tcp_target_expression() {
		let inputs = make_proxy_inputs();
		let target = crate::cel::Expression::new_strict(
			r#"destination.hostname == "pypi.org" ? "mirror.example.com:8443" : destination.hostname + ":" + string(destination.port)"#,
		)
		.unwrap();
		let backend = super::Backend::Dynamic(
			crate::types::agent::ResourceName::new(strng::new("dynamic"), strng::new("ns")),
			Some(Arc::new(target)),
		);
		let destination = crate::cel::DestinationContext {
			address: "127.0.0.1".parse().unwrap(),
			port: 443,
			hostname: Some(strng::new("pypi.org")),
		};
		let result = super::TCPProxy::build_backend_call(
			&mut None,
			Some(&destination),
			&inputs,
			&backend,
			BackendPolicies::default(),
			None,
		)
		.unwrap();

		assert!(matches!(
			result.target,
			super::Target::Hostname(host, 8443) if host.as_str() == "mirror.example.com"
		));
	}

	#[test]
	fn test_named_dynamic_tunnel_backend_uses_tcp_context_and_rejects_internal() {
		let inputs = make_proxy_inputs();
		let target = crate::cel::Expression::new_strict(
			r#"destination.hostname + ":" + string(destination.port)"#,
		)
		.unwrap();
		let backend = super::Backend::Dynamic(
			crate::types::agent::ResourceName::new(strng::new("proxy"), strng::new("ns")),
			Some(Arc::new(target)),
		);
		let backend_name = backend.name();
		inputs
			.stores
			.binds
			.write()
			.insert_backend(backend_name.clone(), backend.into());
		let mut tunnel = crate::types::backend::Tunnel {
			proxy: Arc::new(SimpleBackendReference::Backend(backend_name)),
			mode: crate::types::backend::TunnelMode::Auto,
			policies: vec![],
		};
		let destination = crate::cel::DestinationContext {
			address: "127.0.0.1".parse().unwrap(),
			port: 443,
			hostname: Some(strng::new("pypi.org")),
		};
		let result =
			super::resolve_tunnel_backend_call(&mut None, Some(&destination), &inputs, &tunnel).unwrap();
		assert!(matches!(
			result.target,
			super::Target::Hostname(host, 443) if host.as_str() == "pypi.org"
		));

		let backend = super::Backend::Internal(
			crate::types::agent::ResourceName::new(strng::new("internal"), strng::new("ns")),
			crate::types::local::InternalBackend::Forward,
		);
		let backend_name = backend.name();
		inputs
			.stores
			.binds
			.write()
			.insert_backend(backend_name.clone(), backend.into());
		tunnel.proxy = Arc::new(SimpleBackendReference::Backend(backend_name));
		let error =
			match super::resolve_tunnel_backend_call(&mut None, Some(&destination), &inputs, &tunnel) {
				Ok(_) => panic!("internal tunnel backend must be rejected"),
				Err(error) => error,
			};
		assert!(matches!(
			error,
			crate::proxy::ProxyError::InvalidBackendType
		));
	}

	#[test]
	fn test_build_backend_call_aws_defaults() {
		let inputs = make_proxy_inputs();
		let backend = make_aws_simple_backend();
		let result = super::TCPProxy::build_backend_call(
			&mut None,
			None,
			&inputs,
			&backend,
			BackendPolicies::default(),
			None,
		)
		.unwrap();

		assert!(
			matches!(
				&result.target,
				super::Target::Hostname(h, 443)
					if h.as_str() == "bedrock-agentcore.us-east-1.amazonaws.com"
			),
			"target should be Hostname with port 443"
		);
		assert!(result.backend_policies.backend_tls.is_some());
		assert!(
			matches!(
				&result.backend_policies.backend_auth,
				Some(crate::http::auth::BackendAuth {
					kind: Some(crate::http::auth::BackendAuthKind::Aws(
						crate::http::auth::AwsAuth::Implicit {
							service_name: None,
							assume_role: None,
							..
						}
					)),
					..
				})
			),
			"should default to AWS implicit auth"
		);
		assert!(result.http_version_override.is_none());
		assert!(result.transport_override.is_none());
		assert!(result.network_gateway().is_none());
	}

	#[test]
	fn test_build_backend_call_aws_user_policies_override() {
		use secrecy::SecretString;

		use crate::http::auth::{AwsAuth, BackendAuth, BackendAuthKind};

		let inputs = make_proxy_inputs();
		let backend = make_aws_simple_backend();

		let user_policies = BackendPolicies {
			backend_auth: Some(BackendAuth::new(BackendAuthKind::Aws(
				AwsAuth::ExplicitConfig {
					access_key_id: SecretString::from("AKID"),
					secret_access_key: SecretString::from("SECRET"),
					region: Some("us-west-2".to_string()),
					session_token: None,
					service_name: None,
				},
			))),
			..Default::default()
		};

		let result =
			super::TCPProxy::build_backend_call(&mut None, None, &inputs, &backend, user_policies, None)
				.unwrap();

		assert!(
			matches!(
				&result.backend_policies.backend_auth,
				Some(BackendAuth {
					kind: Some(BackendAuthKind::Aws(AwsAuth::ExplicitConfig {
						service_name: None,
						..
					})),
					..
				})
			),
			"user-provided auth should override default implicit auth"
		);
		assert!(
			result.backend_policies.backend_tls.is_some(),
			"TLS should still be present from defaults"
		);
	}
}
