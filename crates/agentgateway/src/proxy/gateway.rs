use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error as StdError;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_core::drain::{DrainUpgrader, DrainWatcher};
use agent_core::prelude::AssertSize;
use agent_core::{drain, strng, telemetry};
use agent_hbone::server::H2Request;
use anyhow::anyhow;
use bytes::Bytes;
use futures::pin_mut;
use futures_util::FutureExt;
use futures_util::future::{self, Either};
use http::{HeaderValue, StatusCode, Version, header};
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto;
use rand::RngExt;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};
use tokio_stream::StreamExt;
use tracing::{Instrument, debug, error, event, info, info_span, warn};

use crate::http::substrate::{self, ActorIdentity, EgressTlsMode};
use crate::management::metrics_server::MetricsService;
use crate::proxy::{ProxyError, WaypointService, dtrace};
use crate::store::{BindEvent, BindListeners, FrontendPolices};
use crate::telemetry::metrics::{AdmissionLabels, TCPLabels};
use crate::transport::BufferLimit;
use crate::transport::linger::{LingeringClose, TrackBodyEof};
use crate::transport::stream::{
	ConnectAuthority, ConnectHeaders, Extension, LoggingMode, Socket, TCPConnectionInfo,
	TLSConnectionInfo,
};
use crate::types::agent::{
	BindKey, BindProtocol, Listener, ListenerProtocol, TransportProtocol, TunnelProtocol,
};
use crate::types::discovery::Service;
use crate::types::frontend;
use crate::{ProxyInputs, Stores, client};

// Each downstream connection retains the task and, for HTTP, a separate proxy future.
const CONNECTION_TASK_SIZE: usize = 4 * 1024;
const HTTP_CONNECTION_FUTURE_SIZE: usize = 4 * 1024;
// Hyper HTTP/1 reserves the service future even when idle. Only active requests pay for the box.
const HTTP_SERVICE_FUTURE_SIZE: usize = 128;
const PROXY_REQUEST_FUTURE_SIZE: usize = 16 * 1024;

#[cfg(test)]
#[path = "gateway_test.rs"]
mod tests;

#[cfg(test)]
#[path = "locality_test.rs"]
mod locality_tests;

#[derive(Debug, Clone, PartialEq)]
pub enum HboneAddress {
	SocketAddr(SocketAddr),
	SvcHostname(Arc<str>, u16),
}

#[allow(dead_code)]
impl HboneAddress {
	pub fn port(&self) -> u16 {
		match self {
			HboneAddress::SocketAddr(s) => s.port(),
			HboneAddress::SvcHostname(_, p) => *p,
		}
	}

	pub fn ip(&self) -> Option<IpAddr> {
		match self {
			HboneAddress::SocketAddr(s) => Some(s.ip()),
			HboneAddress::SvcHostname(_, _) => None,
		}
	}

	pub fn svc_hostname(&self) -> Option<Arc<str>> {
		match self {
			HboneAddress::SocketAddr(_) => None,
			HboneAddress::SvcHostname(s, _) => Some(s.clone()),
		}
	}

	pub fn gateway_socket_addr(
		&self,
		stores: &crate::store::DiscoveryStore,
		ext: &Extension,
	) -> anyhow::Result<SocketAddr> {
		match self {
			HboneAddress::SocketAddr(addr) => Ok(*addr),
			HboneAddress::SvcHostname(hostname, port) => {
				let Some(svc) = find_service_by_hostname(stores, hostname) else {
					anyhow::bail!("no service found for hostname {hostname}");
				};
				let Some(target_port) = svc.ports.get(port).copied().filter(|p| *p != 0) else {
					anyhow::bail!("service {hostname} has no numeric target port for port {port}");
				};
				let Some(tcp) = ext.get::<TCPConnectionInfo>() else {
					anyhow::bail!("no local address for connection to {hostname}");
				};
				Ok(SocketAddr::new(tcp.local_addr.ip(), target_port))
			},
		}
	}
}

impl std::fmt::Display for HboneAddress {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			HboneAddress::SocketAddr(addr) => write!(f, "{addr}"),
			HboneAddress::SvcHostname(host, port) => write!(f, "{host}:{port}"),
		}
	}
}

impl From<SocketAddr> for HboneAddress {
	fn from(socket_addr: SocketAddr) -> Self {
		HboneAddress::SocketAddr(socket_addr)
	}
}

impl From<(Arc<str>, u16)> for HboneAddress {
	fn from(svc_hostname: (Arc<str>, u16)) -> Self {
		HboneAddress::SvcHostname(svc_hostname.0, svc_hostname.1)
	}
}

impl TryFrom<&http::Uri> for HboneAddress {
	type Error = anyhow::Error;

	fn try_from(value: &http::Uri) -> Result<Self, Self::Error> {
		match value.to_string().parse::<SocketAddr>() {
			Ok(addr) => Ok(HboneAddress::SocketAddr(addr)),
			Err(_) => {
				let host = value
					.host()
					.ok_or_else(|| anyhow::anyhow!("No valid authority"))?;
				let port = value
					.port_u16()
					.ok_or_else(|| anyhow::anyhow!("No valid authority"))?;
				Ok(HboneAddress::SvcHostname(host.into(), port))
			},
		}
	}
}

pub struct Gateway {
	pi: Arc<ProxyInputs>,
	drain: drain::DrainWatcher,
}

enum ActiveBind {
	Task(AbortHandle, watch::Sender<Arc<crate::types::agent::Bind>>),
	PerCore(
		watch::Sender<()>,
		watch::Sender<Arc<crate::types::agent::Bind>>,
	),
}

impl ActiveBind {
	fn stop(self) {
		match self {
			Self::Task(handle, _) => handle.abort(),
			Self::PerCore(stop, _) => {
				let _ = stop.send(());
			},
		}
	}

	fn update(&self, bind: crate::types::agent::Bind) {
		let config = match self {
			Self::Task(_, config) | Self::PerCore(_, config) => config,
		};
		config.send_replace(Arc::new(bind));
	}
}

impl Gateway {
	pub fn new(pi: Arc<ProxyInputs>, drain: DrainWatcher) -> Gateway {
		Gateway { drain, pi }
	}

	pub async fn run(self) {
		let drain = self.drain.clone();
		let subdrain = self.drain.clone();
		let mut js = JoinSet::new();
		let mut binds = {
			let mut binds = self.pi.stores.binds.write();
			binds.subscribe()
		};
		let mut active: HashMap<BindKey, ActiveBind> = HashMap::new();
		let mut handle_bind = |js: &mut JoinSet<anyhow::Result<()>>, b: BindEvent| {
			let (bind_key, bind, listeners) = match b {
				BindEvent::Add(bind, listeners) => (bind.key.clone(), bind, listeners),
				BindEvent::Update(bind) => {
					if let Some(active) = active.get(&bind.key) {
						active.update(bind);
					}
					return;
				},
				BindEvent::Remove(bind_key) => {
					if let Some(h) = active.remove(&bind_key) {
						h.stop();
					}
					return;
				},
			};
			if let Some(h) = active.remove(&bind_key) {
				h.stop();
			}
			let (config, config_rx) = watch::channel(Arc::new(bind));

			debug!("add bind {}", config.borrow().address);
			match listeners {
				BindListeners::Single(listener) => {
					let task = js.spawn(
						Self::run_bind(self.pi.clone(), subdrain.clone(), config_rx, listener)
							.in_current_span(),
					);
					active.insert(bind_key, ActiveBind::Task(task, config));
				},
				BindListeners::Udp(sockets) => {
					let task = js.spawn(
						super::udpproxy::run_bind(self.pi.clone(), subdrain.clone(), bind_key.clone(), sockets)
							.in_current_span(),
					);
					active.insert(bind_key, ActiveBind::Task(task, config));
				},
				BindListeners::PerCore(listeners) => {
					let (stop, stop_rx) = watch::channel(());
					for (core_id, listener) in listeners {
						let subdrain = subdrain.clone();
						let pi = self.pi.clone();
						let config_rx = config_rx.clone();
						let mut stop_rx = stop_rx.clone();
						std::thread::spawn(move || {
							let res = core_affinity::set_for_current(core_id);
							if !res {
								panic!("failed to set current CPU")
							}
							tokio::runtime::Builder::new_current_thread()
								.enable_all()
								.build()
								.unwrap()
								.block_on(async {
									tokio::select! {
										_ = stop_rx.changed() => {},
										_ = Self::run_bind(pi, subdrain, config_rx, listener)
											.in_current_span() => {},
									}
								})
						});
					}
					active.insert(bind_key, ActiveBind::PerCore(stop, config));
				},
			}
		};
		let wait = drain.wait_for_drain();
		tokio::pin!(wait);
		loop {
			tokio::select! {
				Some(res) = binds.next() => {
					handle_bind(&mut js, res);
				}
				Some(res) = js.join_next() => {
					warn!("bind complete {res:?}");
				}
				_ = &mut wait => {
					info!("stop listening for binds; drain started");
					while let Some(res) = js.join_next().await  {
						info!("bind complete {res:?}");
					}
					info!("binds drained");
					return
				}
			}
		}
	}

	pub(crate) async fn run_bind(
		pi: Arc<ProxyInputs>,
		drain: DrainWatcher,
		bind_config: watch::Receiver<Arc<crate::types::agent::Bind>>,
		listener: std::net::TcpListener,
	) -> anyhow::Result<()> {
		let min_deadline = pi.cfg.termination_min_deadline;
		let max_deadline = pi.cfg.termination_max_deadline;
		let name = bind_config.borrow().key.clone();
		let pi = if pi.cfg.threading_mode == crate::ThreadingMode::ThreadPerCore {
			let mut pi = Arc::unwrap_or_clone(pi);
			let client = client::Client::new_with_h2_config(
				&pi.cfg.dns,
				None,
				Arc::new(pi.cfg.hbone.h2.clone()),
				pi.cfg.backend.clone(),
				Some(pi.metrics.clone()),
			);
			pi.upstream = client;
			Arc::new(pi)
		} else {
			pi
		};
		let listener = tokio::net::TcpListener::from_std(listener)?;
		info!(bind = name.as_str(), "started bind");
		let component = format!("bind {name}");
		let drain_observer = drain.observer();

		// Desired drain semantics:
		// A drain will start when SIGTERM is sent.
		// On drain start, we will want to immediately start suggesting to clients to go away. This is done
		//  by sending a GOAWAY for HTTP2 and setting `connection: close` for HTTP1.
		// However, this is race-y. Clients will not know immediately to stop connecting, so we need to continue
		//  to serve new clients.
		// Therefor, we should have a minimum drain time and a maximum drain time.
		// No matter what, we will continue accepting connections for <min time>. Any new connections will
		// be "discouraged" via disabling keepalive.
		// After that, we close the listener and stop accepting new connections. A refused connection can be
		// retried transparently; a request cut mid-flight cannot.
		// Existing connections keep serving until they close or the maximum drain time passes, whichever
		// comes first. This handles gracefully serving any long-running requests.
		let accept = |drain: DrainWatcher, force_shutdown: watch::Receiver<()>| async move {
			// We will need to be able to watch for drains, so take a copy
			let drain_watch = drain.clone();
			// Subtle but important: we need to be able to create drain-blockers for each accepted connection.
			// However, we don't want to block from our listen() loop, or we would never finish.
			// Having a weak reference allows us to listen() forever without blocking, but create blockers for accepted connections.
			let (mut upgrader, weak) = drain.into_weak();
			let admission = pi.admission.bind(&name);
			let connection_shed = pi
				.metrics
				.downstream_connections_shed
				.get_or_create(&AdmissionLabels {
					bind: Some(&name).into(),
				})
				.clone();
			let handle_stream = |stream: TcpStream, upgrader: &DrainUpgrader| {
				let Ok(mut stream) = Socket::from_tcp(stream) else {
					// Can fail if they immediately disconnected; not much we can do.
					return;
				};
				stream.ext_mut().insert(drain_observer.clone());
				stream.with_logging(LoggingMode::Downstream);
				let pi = pi.clone();
				// We got the connection; make a strong drain blocker.
				let drain = upgrader.upgrade(weak.clone());
				let start = Instant::now();
				let mut force_shutdown = force_shutdown.clone();
				let name = name.clone();
				let bind_config = bind_config.clone();
				let policies = Self::frontend_policies_for_bind(&name, &pi);
				let max_connections = policies.tcp.and_then(|tcp| tcp.max_connections);
				let Some(connection_permit) = admission.connections.try_acquire(max_connections) else {
					connection_shed.inc();
					debug!(bind = ?name, src.addr = %stream.tcp().peer_addr, "downstream connection rejected: connection limit");
					return;
				};
				let connection = telemetry::connection_scope(async move {
					let bind = bind_config.borrow().clone();
					debug!(bind=?name, "connection started");
					tokio::select! {
						// We took too long; shutdown now.
						_ = force_shutdown.changed() => {
							info!(bind=?name, "connection forcefully terminated");
						}
						_ = Self::handle_tunnel(name.clone(), bind.protocol, bind.tunnel_protocol, stream, pi, drain) => {}
					}
					drop(connection_permit);
					debug!(bind=?name, dur=?start.elapsed(), "connection completed");
				});
				tokio::spawn(connection.assert_size::<CONNECTION_TASK_SIZE>());
			};
			let wait = drain_watch.wait_for_drain();
			tokio::pin!(wait);
			const BACKOFF_INITIAL: Duration = Duration::from_millis(5);
			const BACKOFF_MAX: Duration = Duration::from_millis(100);
			let mut backoff = BACKOFF_INITIAL;
			// First, accept new connections until a drain is triggered
			// NOTE: Do not use `Ok(...) = listener.accept()` as a select! pattern.
			// If accept() returns Err, select! permanently disables that branch,
			// hanging the loop. Match on the full Result instead.
			let drain_mode = loop {
				tokio::select! {
					res = listener.accept() => match res {
						Ok((stream, _peer)) => {
							backoff = BACKOFF_INITIAL;
							handle_stream(stream, &upgrader);
						}
						Err(e) => {
							if is_accept_error_permanent(&e) {
								error!(bind=?name, "fatal accept error, stopping listener: {e}");
								return;
							}
							if is_accept_error_per_connection(&e) {
								debug!(bind=?name, "per-connection accept error: {e}");
								continue;
							}
							warn!(bind=?name, "accept error: {e}");
							let jittered = Duration::from_millis(
								rand::rng().random_range(0..=backoff.as_millis() as u64)
							);
							tokio::select! {
								_ = tokio::time::sleep(jittered) => {},
								res = &mut wait => { break res; }
							}
							backoff = (backoff * 2).min(BACKOFF_MAX);
							continue;
						}
					},
					res = &mut wait => {
						break res;
					}
				}
			};
			drop(listener);
			upgrader.disable();
			drop(drain_mode);
			// Returning here would force-close every spawned connection. Park instead, so run_with_drain
			// decides when to stop: once every tracked connection has finished or the deadline passes.
			std::future::pending::<()>().await;
		};

		drain::run_with_drain(component, drain, max_deadline, min_deadline, accept).await;
		Ok(())
	}

	pub async fn proxy_bind(
		bind_name: BindKey,
		bind_protocol: BindProtocol,
		raw_stream: Socket,
		inputs: Arc<ProxyInputs>,
		drain: DrainWatcher,
	) {
		let policies = Self::frontend_policies_for_bind(&bind_name, &inputs);

		let peer_addr = raw_stream.tcp().peer_addr;
		event!(
			target: "downstream connection",
			parent: None,
			tracing::Level::DEBUG,

			src.addr = %peer_addr,
			protocol = ?bind_protocol,

			"opened",
		);
		let Some(handler) = Box::pin(Self::connection_handler(
			&bind_name,
			bind_protocol,
			raw_stream,
			&inputs,
			&policies,
			peer_addr,
		))
		.await
		else {
			return;
		};
		match handler {
			ConnectionHandler::Http {
				listener,
				listener_change,
				stream,
				warn_on_error,
			} => {
				let proxy = Self::proxy(
					bind_name,
					inputs,
					listener,
					listener_change,
					stream,
					Arc::new(policies),
					drain,
				);
				let result = Box::pin(proxy.assert_size::<HTTP_CONNECTION_FUTURE_SIZE>()).await;
				if let Err(e) = result
					&& warn_on_error
				{
					warn!(src.addr = %peer_addr, "proxy error: {e}");
				}
			},
			ConnectionHandler::Tcp { listener, stream } => {
				Box::pin(Self::proxy_tcp(bind_name, inputs, listener, stream, drain)).await
			},
		}
	}

	async fn connection_handler(
		bind_name: &BindKey,
		bind_protocol: BindProtocol,
		raw_stream: Socket,
		inputs: &Arc<ProxyInputs>,
		policies: &FrontendPolices,
		peer_addr: SocketAddr,
	) -> Option<ConnectionHandler> {
		match bind_protocol {
			BindProtocol::http => Some(ConnectionHandler::Http {
				listener: None,
				listener_change: None,
				stream: raw_stream,
				warn_on_error: true,
			}),
			BindProtocol::tcp => Some(ConnectionHandler::Tcp {
				listener: None,
				stream: raw_stream,
			}),
			BindProtocol::udp => {
				warn!(bind=%bind_name, "stream connection cannot be served by a UDP bind");
				None
			},
			BindProtocol::tls => {
				Self::terminated_tls_handler(
					inputs,
					raw_stream,
					policies,
					bind_name,
					bind_protocol,
					peer_addr,
				)
				.await
			},
			BindProtocol::auto => {
				// Auto-detect: peek at the first bytes to distinguish TLS, plaintext
				// HTTP, or raw TCP. A TLS ClientHello is identified by its record type
				// (the first byte, 0x16) alone; telling HTTP apart from an arbitrary
				// TCP protocol needs a few more bytes -- enough to see a full method
				// token -- but it's still a bounded, cheap peek, and the socket is
				// rewound before dispatch either way, so nothing is consumed from
				// whichever path ends up handling the connection.
				const AUTO_PROTOCOL_PEEK_LEN: usize = 8;
				let def = frontend::TLS::default();
				let to = policies.tls.as_ref().unwrap_or(&def).handshake_timeout;
				let (ext, metrics, inner) = raw_stream.into_parts();
				let mut rewind = Socket::new_rewind(inner);
				let mut buf = [0u8; AUTO_PROTOCOL_PEEK_LEN];
				match tokio::time::timeout(to, peek_auto_protocol(&mut rewind, &mut buf)).await {
					Err(_) => {
						debug!(bind=%bind_name, "auto protocol detection timed out");
						None
					},
					Ok(Ok(0)) => {
						debug!(bind=%bind_name, "auto protocol detection: connection closed before any bytes");
						None
					},
					Ok(Ok(n)) => {
						rewind.rewind();
						let stream = Socket::from_rewind(ext, metrics, rewind);
						let peeked = &buf[..n];
						if peeked[0] == 0x16 {
							// TLS ClientHello — dispatch as TLS
							Self::terminated_tls_handler(
								inputs,
								stream,
								policies,
								bind_name,
								bind_protocol,
								peer_addr,
							)
							.await
						} else if looks_like_http(peeked) {
							Some(ConnectionHandler::Http {
								listener: None,
								listener_change: None,
								stream,
								warn_on_error: true,
							})
						} else {
							// Neither a TLS ClientHello nor a recognizable HTTP request
							// line -- treat as opaque TCP rather than force-feeding it to
							// the HTTP server, where it would just fail to parse.
							Some(ConnectionHandler::Tcp {
								listener: None,
								stream,
							})
						}
					},
					Ok(Err(e)) => {
						debug!(bind=%bind_name, "auto protocol detection failed: {e}");
						None
					},
				}
			},
		}
	}

	async fn terminated_tls_handler(
		inputs: &Arc<ProxyInputs>,
		stream: Socket,
		policies: &FrontendPolices,
		bind_name: &BindKey,
		bind_protocol: BindProtocol,
		peer_addr: SocketAddr,
	) -> Option<ConnectionHandler> {
		let (listener, stream) =
			match Self::maybe_terminate_tls(inputs.clone(), stream, policies, bind_name.clone(), false)
				.await
			{
				Ok(terminated) => terminated,
				Err(e) => {
					log_tls_termination_error(peer_addr, &bind_protocol, &e);
					return None;
				},
			};
		match &listener.protocol {
			ListenerProtocol::HTTPS(_) => Some(ConnectionHandler::Http {
				listener_change: Some(inputs.stores.read_binds().subscribe_listener_changes()),
				listener: Some(listener),
				stream,
				warn_on_error: false,
			}),
			ListenerProtocol::TLS(_) => Some(ConnectionHandler::Tcp {
				listener: Some(listener),
				stream,
			}),
			_ => {
				error!(
					"invalid: TLS listener protocol is neither HTTPS nor TLS: {:?}",
					listener.protocol
				);
				None
			},
		}
	}

	fn frontend_policies_for_bind(bind_name: &BindKey, inputs: &Arc<ProxyInputs>) -> FrontendPolices {
		{
			let binds = inputs.stores.read_binds();
			let gateway = binds
				.bind(bind_name)
				.map(|bind| inputs.cfg.gateway_port_ref(bind.address.port()))
				.unwrap_or_else(|| inputs.cfg.gateway_ref());
			binds.frontend_policies(gateway)
		}
	}

	pub async fn handle_tunnel(
		bind_name: BindKey,
		bind_protocol: BindProtocol,
		tunnel_protocol: TunnelProtocol,
		mut raw_stream: Socket,
		inputs: Arc<ProxyInputs>,
		drain: DrainWatcher,
	) {
		let policies = Self::frontend_policies_for_bind(&bind_name, &inputs);
		if let Some(tcp) = policies.tcp.as_ref() {
			raw_stream.apply_tcp_settings(tcp)
		}
		// Tunnel protocol can come from the bind or policies; policies override.
		let tunnel_protocol = if policies
			.connect
			.as_ref()
			.is_some_and(|p| p.mode == frontend::ConnectMode::Tunnel)
		{
			TunnelProtocol::Connect
		} else if policies.proxy.is_some() {
			TunnelProtocol::Proxy
		} else {
			tunnel_protocol
		};
		let peer_addr = raw_stream.tcp().peer_addr;
		event!(
			target: "downstream connection",
			parent: None,
			tracing::Level::TRACE,

			src.addr = %peer_addr,
			tunnel_protocol = ?tunnel_protocol,

			"opened tunnel",
		);
		match tunnel_protocol {
			TunnelProtocol::Direct => {
				// No tunnel
				Self::proxy_bind(bind_name, bind_protocol, raw_stream, inputs, drain).await
			},
			// Keep the larger HBONE and CONNECT futures out of ordinary HTTP connection tasks.
			TunnelProtocol::HboneWaypoint => {
				let err = Box::pin(Self::terminate_waypoint_hbone(
					bind_name, inputs, raw_stream, policies, drain,
				))
				.await;
				if let Err(e) = err {
					warn!(src.addr = %peer_addr, "hbone error: {e}");
				}
			},
			TunnelProtocol::HboneGateway => {
				let err = Box::pin(Self::terminate_gateway_hbone(
					inputs, raw_stream, policies, drain,
				))
				.await;
				if let Err(e) = err {
					warn!(src.addr = %peer_addr, "hbone error: {e}");
				}
			},
			TunnelProtocol::Connect => {
				// Terminate the OUTER TLS (when the bind is TLS) BEFORE serving CONNECT,
				// so the CONNECT request and its headers are encrypted on the wire.
				// Without this, a `tunnelProtocol: Connect` bind would ignore its listener
				// TLS config and serve CONNECT in plaintext on the raw socket. Any inner
				// TLS is terminated separately when the tunnel re-enters the destination
				// bind (maybe_terminate_tls in proxy_bind).
				let stream = if matches!(bind_protocol, BindProtocol::tls) {
					match Box::pin(Self::maybe_terminate_tls(
						inputs.clone(),
						raw_stream,
						&policies,
						bind_name.clone(),
						true,
					))
					.await
					{
						Ok((listener, tls_stream)) => {
							// A TLS-passthrough listener (`ListenerProtocol::TLS(None)`) does not
							// terminate TLS, so `tls_stream` is still encrypted. Serving CONNECT
							// would parse HTTP from ciphertext and fail opaquely. CONNECT requires
							// plaintext to read the request, so passthrough is incompatible; reject
							// with an actionable error instead.
							if matches!(listener.protocol, ListenerProtocol::TLS(None)) {
								warn!(
									src.addr = %peer_addr,
									"cannot serve CONNECT tunnel: listener {} is TLS passthrough (no termination); \
									 configure TLS termination on this listener to use tunnelProtocol: Connect",
									listener.name.listener_name,
								);
								return;
							}
							tls_stream
						},
						Err(e) => {
							warn!(src.addr = %peer_addr, "connect tunnel TLS termination error: {e}");
							return;
						},
					}
				} else {
					raw_stream
				};
				let err = Box::pin(Self::terminate_connect_tunnel(
					bind_name, inputs, stream, policies, drain,
				))
				.await;
				if let Err(e) = err {
					warn!(src.addr = %peer_addr, "connect tunnel error: {e}");
				}
			},
			TunnelProtocol::Proxy => {
				let proxy_policy = policies.proxy.clone().unwrap_or_default();
				let err = Self::terminate_proxy_protocol(
					bind_name,
					bind_protocol,
					inputs,
					raw_stream,
					proxy_policy,
					drain,
				)
				.await;
				if let Err(e) = err {
					warn!(src.addr = %peer_addr, "proxy protocol error: {e}");
				}
			},
		}
	}

	async fn terminate_connect_tunnel(
		bind_name: BindKey,
		inputs: Arc<ProxyInputs>,
		raw_stream: Socket,
		policies: FrontendPolices,
		drain: DrainWatcher,
	) -> anyhow::Result<()> {
		let policies = Arc::new(policies);
		let connection = Arc::new(raw_stream.get_ext());
		let buffer = policies.http.as_ref().and_then(|h| h.max_buffer_size);
		let server = auto_server(policies.http.as_ref());

		let serve = server.serve_connection_with_upgrades(
			TokioIo::new(raw_stream),
			hyper::service::service_fn(move |req: ::http::Request<hyper::body::Incoming>| {
				let inputs = inputs.clone();
				let connection = connection.clone();
				let drain = drain.clone();
				let substrate_egress_actor_resolution =
					Self::frontend_policies_for_bind(&bind_name, &inputs).substrate_egress_actor_resolution;
				async move {
					let mut req = req.map(crate::http::Body::new);
					if let Some(buffer) = buffer {
						req.extensions_mut().insert(BufferLimit::new(buffer));
					}
					if req.method() != ::http::Method::CONNECT {
						return Ok::<_, Infallible>(
							ProxyError::MethodNotAllowed.into_response_with_grpc(false),
						);
					}
					let Some(upgrade) = req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
						return Ok(ProxyError::InvalidRequest.into_response_with_grpc(false));
					};
					// Snapshot the CONNECT request headers so they can be surfaced to CEL
					// policies on the tunneled request via `source.connectHeaders`. Mark
					// configured and well-known sensitive headers so their values are redacted in debug logs
					// (SourceContext derives Debug and is printed via DebugExtensions) and by
					// the CEL `source.connectHeaders.redacted()` accessor.
					crate::http::mark_sensitive_headers(&mut req, &inputs.cfg.sensitive_headers);
					let connect_headers = req.headers().clone();
					let authority = match req.uri().authority() {
						Some(authority) => authority.clone(),
						None => return Ok(ProxyError::InvalidRequest.into_response_with_grpc(false)),
					};
					let (target_address, bind) = {
						let binds = inputs.stores.read_binds();
						if let Ok(addr) = authority.as_str().parse::<SocketAddr>() {
							// CONNECT re-entry must not expose a bind scoped to a concrete address
							// (for example, a loopback-only listener). Match only an unspecified-address
							// bind for this port; otherwise fall back to the explicit internal wildcard
							// bind, preserving the requested address as the tunnel target.
							let Some(bind) = binds
								.find_bind_by_port(addr.port())
								.or_else(|| binds.find_wildcard_bind())
							else {
								return Ok(ProxyError::BindNotFound.into_response_with_grpc(false));
							};
							(addr, bind)
						} else {
							let Some(port) = req.uri().port_u16() else {
								return Ok(ProxyError::InvalidRequest.into_response_with_grpc(false));
							};
							// Match a bind by the requested port; otherwise fall back to the internal
							// wildcard bind, which serves any destination port via a dynamic backend.
							let Some(bind) = binds
								.find_bind_by_port(port)
								.or_else(|| binds.find_wildcard_bind())
							else {
								return Ok(ProxyError::BindNotFound.into_response_with_grpc(false));
							};
							let target_ip = if bind.address.ip().is_unspecified() {
								connection
									.get::<TCPConnectionInfo>()
									.map(|tcp| tcp.local_addr.ip())
									.unwrap_or_else(|| bind.address.ip())
							} else {
								bind.address.ip()
							};
							(SocketAddr::new(target_ip, port), bind)
						}
					};
					let actor_identity = if let Some(policy) = substrate_egress_actor_resolution.as_ref() {
						match policy
							.authorize_connect(&inputs, connection.as_ref(), &mut req)
							.await
						{
							Ok(identity) => Some(identity),
							Err(error) => return Ok(error.into_response_with_grpc(false)),
						}
					} else {
						None
					};
					let tcp_target = if let (Some(policy), Some(identity)) = (
						substrate_egress_actor_resolution.as_ref(),
						actor_identity.as_ref(),
					) {
						match substrate::authorize_tcp(
							&super::httpproxy::PolicyClient::new(inputs.clone()),
							policy,
							identity,
							&authority,
						)
						.await
						{
							Ok(target) => target,
							Err(error) => return Ok(error.into_response_with_grpc(false)),
						}
					} else {
						None
					};
					if let Some(identity) = actor_identity.as_ref() {
						debug!(
							bind = %bind.key,
							target = %target_address,
							actor_name = %identity.actor_name,
							actor_uid = identity.actor_uid.as_deref(),
							atespace = %identity.atespace,
							"CONNECT tunnel terminated"
						);
					} else {
						debug!(bind = %bind.key, target = %target_address, "CONNECT tunnel terminated");
					}

					tokio::task::spawn(async move {
						let downstream = match upgrade.await {
							Ok(u) => u,
							Err(e) => {
								error!("CONNECT upgrade error: {e}");
								return;
							},
						};
						let mut downstream = Socket::from_upgraded(connection, target_address, downstream);
						if let Some(identity) = actor_identity {
							downstream.ext_mut().insert(identity);
						}
						if let Some(policy) = substrate_egress_actor_resolution {
							downstream.ext_mut().insert(policy);
						}
						let protocol = if let Some(target) = tcp_target {
							downstream
								.ext_mut()
								.insert(super::httpproxy::DynamicBackendOverride(target));
							BindProtocol::tcp
						} else {
							bind.protocol
						};
						downstream.ext_mut().insert(ConnectHeaders(connect_headers));
						downstream.ext_mut().insert(ConnectAuthority(authority));
						if let Some(buffer) = buffer {
							downstream.ext_mut().insert(BufferLimit::new(buffer));
						}
						Self::proxy_bind(bind.key.clone(), protocol, downstream, inputs, drain).await;
					});

					Ok(
						::http::Response::builder()
							.status(StatusCode::OK)
							.body(crate::http::Body::empty())
							.expect("builder with known status code should not fail"),
					)
				}
			}),
		);
		serve.await.map_err(|e| anyhow!("{e}"))?;
		Ok(())
	}

	async fn proxy(
		bind_name: BindKey,
		inputs: Arc<ProxyInputs>,
		selected_listener: Option<Arc<Listener>>,
		listener_change: Option<watch::Receiver<u64>>,
		mut stream: Socket,
		policies: Arc<FrontendPolices>,
		drain: DrainWatcher,
	) -> anyhow::Result<()> {
		let target_address = stream.target_address();
		let server = auto_server(policies.http.as_ref());

		// Precompute transport labels and metrics before moving `selected_listener` and `inputs`
		let tcp = stream
			.ext::<TCPConnectionInfo>()
			.expect("tcp info must be set");
		let tls = stream.ext::<TLSConnectionInfo>();
		let transport_protocol = if selected_listener
			.as_ref()
			.is_some_and(|l| l.protocol.is_https())
		{
			TransportProtocol::https
		} else {
			TransportProtocol::http
		};

		let transport_labels = TCPLabels {
			bind: Some(&bind_name).into(),
			gateway: selected_listener
				.as_ref()
				.map(|l| l.name.as_gateway_name())
				.into(),
			listener: selected_listener
				.as_ref()
				.map(|l| l.name.listener_name.clone())
				.into(),
			protocol: transport_protocol,
		};

		let transport_metrics = inputs
			.metrics
			.track_downstream_connection(&transport_labels);

		let unverified_workload = crate::cel::WorkloadContext::from_stores(
			&inputs.stores,
			&inputs.cfg.network,
			tcp.peer_addr.ip(),
		);
		let mut src = crate::cel::SourceContext::from_tcp_connection(
			tcp,
			tls.and_then(|t| t.src_identity.clone()),
			unverified_workload,
		);
		if let Some(identity) = stream.ext::<ActorIdentity>() {
			src.substrate = Some(Arc::new(crate::cel::SubstrateSourceContext {
				actor: crate::cel::SubstrateActorContext {
					uid: identity.actor_uid.as_deref().map(Into::into),
					name: identity.actor_name.as_str().into(),
					atespace: identity.atespace.as_str().into(),
				},
			}));
		}
		src.tls_handshake = tls.and_then(|t| t.handshake.clone());
		let mut dst = crate::cel::DestinationContext::from_tcp_connection(tcp);
		dst.hostname = tls.and_then(|t| t.server_name.as_deref()).map(strng::new);
		// Surface CONNECT tunnel headers (captured in `terminate_connect_tunnel`) on
		// the source context so request policies can reference `source.connectHeaders`.
		// Move the map out of the stream extension (it has no other consumer) to avoid
		// cloning the header map.
		if let Some(ch) = stream.ext_mut().remove::<ConnectHeaders>() {
			src.connect_headers = ch.0;
		}
		if let Some(network_authorization) = policies.network_authorization.as_ref()
			&& let Err(e) = network_authorization.apply(&crate::cel::Executor::new_tcp(Some(&src), &dst))
		{
			anyhow::bail!("network authorization denied: {e}");
		}
		if let Some(authz) = policies.network_ext_authz.as_ref() {
			authz
				.check_network(
					super::httpproxy::PolicyClient::new(inputs.clone()),
					src.clone(),
					dst.clone(),
				)
				.await
				.map_err(|e| anyhow::anyhow!("network external authorization denied: {e}"))?;
		}
		stream.ext_mut().insert(src);
		stream.ext_mut().insert(dst);

		let proxy = super::httpproxy::HTTPProxy {
			bind_name,
			inputs,
			selected_listener: selected_listener.clone(),
			target_address,
		};
		let connection = Arc::new(stream.get_ext());
		// export rx/tx bytes on drop
		let mut stream = stream;
		stream.set_transport_metrics(transport_metrics);

		let tunneled_buffer = stream.ext::<BufferLimit>().map(|b| b.0);
		let buffer = policies
			.http
			.as_ref()
			.and_then(|h| h.max_buffer_size)
			.or(tunneled_buffer);

		let max_connection_duration = policies
			.http
			.as_ref()
			.and_then(|h| h.max_connection_duration)
			.map(crate::client::jittered);
		let max_requests = policies
			.http
			.as_ref()
			.and_then(|h| h.max_concurrent_requests);
		let request_admission = proxy.inputs.admission.bind(&proxy.bind_name);
		let request_shed = proxy
			.inputs
			.metrics
			.requests_shed
			.get_or_create(&AdmissionLabels {
				bind: Some(&proxy.bind_name).into(),
			})
			.clone();
		let drain_proxy = proxy.clone();
		let drain_observer = stream.ext::<drain::DrainObserver>().cloned();
		// Set once max_connection_duration is reached, asking HTTP/1 clients to close.
		let close_connection = Arc::new(AtomicBool::new(false));
		let service_close_connection = close_connection.clone();
		// Set while an HTTP/1 request body has not been read to completion.
		let body_pending = Arc::new(AtomicBool::new(false));
		let service_body_pending = body_pending.clone();

		let serve = server.serve_connection_with_upgrades(
			TokioIo::new(LingeringClose::new(stream, body_pending)),
			hyper::service::service_fn(move |mut req| {
				let proxy = proxy.clone();
				let connection = connection.clone();
				let drain_observer = drain_observer.clone();
				let close_connection = service_close_connection.clone();
				let is_http1 = matches!(req.version(), Version::HTTP_10 | Version::HTTP_11);
				let pending = is_http1 && !hyper::body::Body::is_end_stream(req.body());
				service_body_pending.store(pending, Ordering::Relaxed);

				// Ensure we have capacity before we allocate the large proxy future.
				let Some(request_permit) = request_admission.requests.try_acquire(max_requests) else {
					request_shed.inc();
					let is_grpc = crate::http::is_grpc_request(&req);
					debug!(bind = %proxy.bind_name, "request rejected: request limit");
					let mut response = ProxyError::RequestLimitExceeded.into_response_with_grpc(is_grpc);
					close_if_draining(
						is_http1,
						drain_observer.as_ref(),
						&close_connection,
						&mut response,
					);
					return Either::Left(future::ready(Ok::<_, Infallible>(response)));
				};

				if let Some(buffer) = buffer {
					req.extensions_mut().insert(BufferLimit::new(buffer));
				}
				let req = if pending {
					let body_pending = service_body_pending.clone();
					req.map(|b| crate::http::Body::new(TrackBodyEof::new(b, body_pending)))
				} else {
					req.map(crate::http::Body::new)
				};

				let request = async move {
					let mut response =
						telemetry::request_scope(dtrace::DebugTracer::maybe_scope(req, |req| async move {
							proxy.proxy(connection, req).map(Ok::<_, Infallible>).await
						}))
						.await?;
					close_if_draining(
						is_http1,
						drain_observer.as_ref(),
						&close_connection,
						&mut response,
					);
					Ok(response.map(|body| body.with_drop_guard(request_permit)))
				};
				Either::Right(Box::pin(request.assert_size::<PROXY_REQUEST_FUTURE_SIZE>()))
					.assert_size::<HTTP_SERVICE_FUTURE_SIZE>()
			}),
		);

		let (connection_drain_tx, connection_drain_rx) = drain::new();
		let parent_drain = drain.clone();
		let listener_drain = selected_listener.clone().zip(listener_change);
		let connection_id = telemetry::current_connection_id();
		let watch_connection_drain = async move {
			let max_connection_duration = async {
				match max_connection_duration {
					Some(d) => {
						tokio::time::sleep(d).await;
						debug!("max connection duration reached, closing connection after next response");
						close_connection.store(true, Ordering::Relaxed);
						tokio::time::sleep(MAX_CONNECTION_DURATION_GRACE).await;
					},
					None => std::future::pending::<()>().await,
				}
			};
			tokio::pin!(max_connection_duration);
			let mode = if let Some((serving_listener, listener_change)) = listener_drain {
				let stores = drain_proxy.inputs.stores.clone();
				let bind_name = drain_proxy.bind_name.clone();
				let listener_key = serving_listener.key.clone();
				tokio::select! {
					drain = parent_drain.wait_for_drain() => drain.mode(),
					_ = Self::wait_for_listener_change(
						stores,
						bind_name.clone(),
						serving_listener.clone(),
						listener_change,
					) => {
						info!(bind=%bind_name, listener=%listener_key, "listener changed, draining downstream TLS connection");
						drain::DrainMode::Graceful
					},
					_ = &mut max_connection_duration => {
						debug!("connection closed: max connection duration reached");
						drain::DrainMode::Graceful
					},
				}
			} else {
				tokio::select! {
					drain = parent_drain.wait_for_drain() => drain.mode(),
					_ = &mut max_connection_duration => {
						debug!("connection closed: max connection duration reached");
						drain::DrainMode::Graceful
					},
				}
			};
			connection_drain_tx.start_drain_and_wait(mode).await;
		};
		let watch_task = if let Some(connection_id) = connection_id {
			tokio::spawn(telemetry::connection_scope_with(
				connection_id,
				watch_connection_drain,
			))
		} else {
			tokio::spawn(watch_connection_drain)
		};
		let res = connection_drain_rx.wrap_connection(serve).await;
		watch_task.abort();
		match res {
			Ok(_) => Ok(()),
			Err(e) => {
				if should_ignore_downstream_connection_error(e.as_ref()) {
					// Expected for idle keepalive expiry and clients tearing down long-lived
					// streams such as SSE before the server finishes the response.
					return Ok(());
				}
				anyhow::bail!("{e}");
			},
		}
	}

	async fn proxy_tcp(
		bind_name: BindKey,
		inputs: Arc<ProxyInputs>,
		selected_listener: Option<Arc<Listener>>,
		mut stream: Socket,
		_drain: DrainWatcher,
	) {
		if stream.ext::<ActorIdentity>().is_some()
			&& stream.ext::<EgressTlsMode>() != Some(&EgressTlsMode::Passthrough)
			&& stream
				.ext::<super::httpproxy::DynamicBackendOverride>()
				.is_none()
		{
			debug!(bind=%bind_name, "actor egress denied unsupported protocol");
			return;
		}
		let selected_listener = match selected_listener {
			Some(l) => l,
			None => {
				let Some(bind) = inputs.stores.read_binds().bind(&bind_name) else {
					error!("no bind found for {bind_name}");
					return;
				};
				let tcp_listeners = bind
					.listeners
					.iter()
					.filter(|listener| matches!(listener.protocol, ListenerProtocol::TCP));
				let mut tcp_listeners = tcp_listeners.peekable();
				match (tcp_listeners.next(), tcp_listeners.next()) {
					(Some(selected_listener), None) => Arc::new(selected_listener.clone()),
					(Some(_), Some(_)) => {
						error!(bind = %bind_name, "multiple TCP listeners configured for bind");
						return;
					},
					(None, _) if bind.protocol == BindProtocol::auto => {
						error!(bind = %bind_name, "no TCP listener configured for raw stream on AUTO bind");
						return;
					},
					(None, _) => {
						let Ok(selected_listener) = bind.listeners.get_exactly_one() else {
							error!(bind = %bind_name, "no TCP listener configured for bind");
							return;
						};
						selected_listener
					},
				}
			},
		};
		let tcp = stream.tcp();
		let tls = stream.ext::<TLSConnectionInfo>();
		let unverified_workload = crate::cel::WorkloadContext::from_stores(
			&inputs.stores,
			&inputs.cfg.network,
			tcp.peer_addr.ip(),
		);
		let mut source = crate::cel::SourceContext::from_tcp_connection(
			tcp,
			tls.and_then(|tls| tls.src_identity.clone()),
			unverified_workload,
		);
		if let Some(identity) = stream.ext::<ActorIdentity>() {
			source.substrate = Some(Arc::new(crate::cel::SubstrateSourceContext {
				actor: crate::cel::SubstrateActorContext {
					uid: identity.actor_uid.as_deref().map(Into::into),
					name: identity.actor_name.as_str().into(),
					atespace: identity.atespace.as_str().into(),
				},
			}));
		}
		source.tls_handshake = tls.and_then(|tls| tls.handshake.clone());
		if let Some(headers) = stream.ext_mut().remove::<ConnectHeaders>() {
			source.connect_headers = headers.0;
		} else if let Some(existing) = stream.ext::<crate::cel::SourceContext>() {
			source.connect_headers = existing.connect_headers.clone();
		}
		stream.ext_mut().insert(source);
		let target_address = stream.target_address();
		let proxy = super::tcpproxy::TCPProxy {
			bind_name,
			inputs,
			selected_listener,
			target_address,
		};
		proxy.proxy(stream).await
	}

	async fn wait_for_listener_change(
		stores: Stores,
		bind_name: BindKey,
		listener_snapshot: Arc<Listener>,
		mut listener_change_rx: watch::Receiver<u64>,
	) {
		if Self::listener_snapshot_changed(&stores, &bind_name, &listener_snapshot) {
			return;
		}
		loop {
			if listener_change_rx.changed().await.is_err() {
				return;
			}
			if Self::listener_snapshot_changed(&stores, &bind_name, &listener_snapshot) {
				return;
			}
		}
	}

	fn listener_snapshot_changed(
		stores: &Stores,
		bind_name: &BindKey,
		serving_listener: &Listener,
	) -> bool {
		match stores
			.read_binds()
			.get_bind_listener(bind_name, &serving_listener.key)
		{
			Some(current) => !current.serving_eq(serving_listener),
			None => true,
		}
	}

	// maybe_terminate_tls will observe the TLS handshake, and once the client hello has been received, select
	// a listener (based on SNI).
	// Based on the listener, it will passthrough the TLS or terminate it with the appropriate configuration.
	async fn maybe_terminate_tls(
		inp: Arc<ProxyInputs>,
		raw_stream: Socket,
		policies: &FrontendPolices,
		bind_key: BindKey,
		is_https: bool,
	) -> anyhow::Result<(Arc<Listener>, Socket)> {
		let def = frontend::TLS::default();
		let tls_pol = policies.tls.as_ref();
		let to = tls_pol.unwrap_or(&def).handshake_timeout;
		let handshake = async move {
			let Some(bind) = inp.stores.read_binds().bind(&bind_key) else {
				return Err(ProxyError::BindNotFound.into());
			};
			let listeners = &bind.listeners;
			let (mut ext, counter, inner) = raw_stream.into_parts();
			let inner = Socket::new_rewind(inner);
			let acceptor =
				tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), inner);
			pin_mut!(acceptor);
			let tls_start = std::time::Instant::now();
			let mut start = match acceptor.as_mut().await {
				Ok(start) => start,
				Err(e) => {
					if is_https
						&& let Some(io) = acceptor.take_io()
						&& let Some(data) = io.buffered()
						&& looks_like_http(&data)
					{
						anyhow::bail!("client sent an HTTP request to an HTTPS listener: {e}");
						// TODO(https://github.com/rustls/tokio-rustls/pull/147): write
						// let _ = io.write_all(b"HTTP/1.0 400 Bad Request\r\n\r\nclient sent an HTTP request to an HTTPS listener\n").await;
						// let _ = io.shutdown().await;
					}
					anyhow::bail!(e);
				},
			};
			let ch = start.client_hello();
			let sni = ch.server_name().unwrap_or_default();
			let egress_mode = substrate::authorize_tls(
				&super::httpproxy::PolicyClient::new(inp.clone()),
				&mut ext,
				sni,
			)
			.await?;
			let best = listeners
				.best_match_filtered(sni, |protocol| match egress_mode {
					Some(EgressTlsMode::Intercept) => {
						matches!(protocol, ListenerProtocol::HTTPS(_))
					},
					Some(EgressTlsMode::Passthrough) => matches!(protocol, ListenerProtocol::TLS(None)),
					None => matches!(
						protocol,
						ListenerProtocol::HTTPS(_) | ListenerProtocol::TLS(_)
					),
				})
				.ok_or(anyhow!("no TLS listener match for {sni}"))?;
			if let Some(mode) = egress_mode {
				ext.insert(mode);
			}
			match best
				.protocol
				.tls(tls_pol, inp.ca.as_ref(), inp.spiffe.as_ref())
				.await
			{
				Some(Err(e)) => {
					// There is a TLS config for this listener, but its invalid. Reject the connection
					Err(e)
				},
				Some(Ok(cfg)) => {
					let ch = start.client_hello();
					let mut handshake = crate::transport::tls::TlsHandshakeInfo::offered(&ch);
					let sni = ch.server_name().unwrap_or_default().to_owned();
					let tokio_rustls::StartHandshake { accepted, io, .. } = start;
					let start = tokio_rustls::StartHandshake::from_parts(accepted, Box::new(io.discard()));
					let tls = match start.into_stream(cfg).await {
						Ok(tls) => tls,
						Err(e) => {
							// Keep the io::Error as the source: is_tls_unexpected_eof looks for it.
							let msg = format!(
								"TLS handshake failed: {e}; server name {sni:?}, {}",
								handshake.offer_summary()
							);
							return Err(anyhow::Error::new(e).context(msg));
						},
					};
					let tls_dur = tls_start.elapsed();
					// TLS handshake duration
					let protocol = if matches!(best.protocol, ListenerProtocol::HTTPS(_)) {
						TransportProtocol::https
					} else {
						TransportProtocol::tls
					};
					inp
						.metrics
						.tls_handshake_duration
						.get_or_create(&TCPLabels {
							bind: Some(&bind_key).into(),
							gateway: Some(best.name.as_gateway_name()).into(),
							listener: best.name.listener_name.clone().into(),
							protocol,
						})
						.observe(tls_dur.as_secs_f64());
					let (_, ssl) = tls.get_ref();
					handshake.set_negotiated(ssl);
					// Rustls doesn't give us a way to say "The client certificate was present, but not verifier,
					// but should be allowed, but should not be used"
					// which is the behavior we want for insecure fallback.
					// So we check again...
					let include_src_identity = best.protocol.include_src_identity_for_connection(ssl);
					Ok((
						best,
						Socket::from_tls_with_identity(
							ext,
							counter,
							tls.into(),
							include_src_identity,
							Some(Arc::new(handshake)),
						)?,
					))
				},
				None => {
					let sni = sni.to_string();
					// Passthrough
					start.io.rewind();
					// Preserve an identity authenticated by an outer layer, such as the Istio
					// mTLS connection carrying HBONE. Inserting a fresh TLSConnectionInfo here
					// would otherwise shadow it in the wrapped extension, leaving
					// `source.identity` empty for authorization policies.
					let src_identity = ext
						.get::<TLSConnectionInfo>()
						.and_then(|tls| tls.src_identity.clone());
					ext.insert(TLSConnectionInfo {
						server_name: Some(sni),
						src_identity,
						..Default::default()
					});
					Ok((best, Socket::from_rewind(ext, counter, start.io)))
				},
			}
		};
		tokio::time::timeout(to, handshake).await?
	}

	fn apply_proxy_protocol_info(
		raw_stream: &mut Socket,
		pp_info: super::proxy_protocol::ProxyProtocolInfo,
	) {
		if let (Some(src_addr), Some(dst_addr)) = (pp_info.src_addr, pp_info.dst_addr) {
			// Capture the original TCP peer before we overwrite it with the client address
			// from the PROXY header.
			let raw_peer_addr = raw_stream.tcp().peer_addr;

			// Update TCPConnectionInfo with real source/dest from PROXY header
			raw_stream.ext_mut().insert(TCPConnectionInfo {
				peer_addr: src_addr,
				local_addr: dst_addr,
				start: Instant::now(),
				raw_peer_addr: Some(raw_peer_addr),
			});
		}
	}

	/// Handle incoming connection with a PROXY protocol header.
	async fn terminate_proxy_protocol(
		bind_name: BindKey,
		bind_protocol: BindProtocol,
		inp: Arc<ProxyInputs>,
		raw_stream: Socket,
		policy: frontend::Proxy,
		drain: DrainWatcher,
	) -> anyhow::Result<()> {
		// PROXY protocol header is small (~232 bytes max), should arrive quickly.
		// Use a relatively short timeout to detect misbehaving or slow clients.
		const PROXY_PROTOCOL_TIMEOUT: Duration = Duration::from_secs(5);

		let (ext, metrics, inner) = raw_stream.into_parts();
		let mut rewind = Socket::new_rewind(inner);
		let pp_info = tokio::time::timeout(
			PROXY_PROTOCOL_TIMEOUT,
			crate::proxy::proxy_protocol::detect_proxy_protocol(&mut rewind, policy.version),
		)
		.await??;

		let raw_stream = match pp_info {
			Some(pp_info) => {
				let mut raw_stream =
					Socket::from_rewind(ext, metrics, rewind.keep_after(pp_info.consumed_len));
				Self::apply_proxy_protocol_info(&mut raw_stream, pp_info.info);
				raw_stream
			},
			None => {
				if policy.mode == frontend::ProxyMode::Strict {
					anyhow::bail!("PROXY protocol header missing");
				}
				rewind.rewind();
				Socket::from_rewind(ext, metrics, rewind)
			},
		};

		// Continue with normal protocol handling.
		Self::proxy_bind(bind_name, bind_protocol, raw_stream, inp, drain).await;
		Ok(())
	}

	async fn terminate_waypoint_hbone(
		bind_name: BindKey,
		inp: Arc<ProxyInputs>,
		raw_stream: Socket,
		policies: FrontendPolices,
		drain: DrainWatcher,
	) -> anyhow::Result<()> {
		let Some(ca) = inp.ca.as_ref() else {
			anyhow::bail!("CA is required for waypoint");
		};

		let def = frontend::TLS::default();
		let to = policies.tls.as_ref().unwrap_or(&def).handshake_timeout;

		let cert = ca.get_identity().await?;
		let sc = Arc::new(cert.hbone_termination()?);
		let tls = tokio::time::timeout(to, crate::transport::tls::accept(raw_stream, sc)).await??;

		debug!("accepted connection");
		let cfg = inp.cfg.clone();
		let request_handler = move |req, ext, graceful| {
			Self::serve_waypoint_connect(bind_name.clone(), inp.clone(), req, ext, graceful)
				.instrument(info_span!("inbound"))
		};

		let (_, force_shutdown) = watch::channel(());
		let ext = Arc::new(tls.get_ext());
		let serve_conn = agent_hbone::server::serve_connection(
			cfg.hbone.clone(),
			tls,
			ext,
			drain,
			force_shutdown,
			request_handler,
		);
		serve_conn.await
	}

	async fn terminate_gateway_hbone(
		inp: Arc<ProxyInputs>,
		raw_stream: Socket,
		policies: FrontendPolices,
		drain: DrainWatcher,
	) -> anyhow::Result<()> {
		let Some(ca) = inp.ca.as_ref() else {
			anyhow::bail!("CA is required for waypoint");
		};

		let def = frontend::TLS::default();
		let to = policies.tls.as_ref().unwrap_or(&def).handshake_timeout;

		let cert = ca.get_identity().await?;
		let sc = Arc::new(cert.hbone_termination()?);
		let tls = tokio::time::timeout(to, crate::transport::tls::accept(raw_stream, sc)).await??;

		debug!("accepted connection");
		let cfg = inp.cfg.clone();
		let request_handler = move |req, ext, graceful| {
			Self::serve_gateway_connect(inp.clone(), req, ext, graceful).instrument(info_span!("inbound"))
		};

		let (_, force_shutdown) = watch::channel(());
		let ext = Arc::new(tls.get_ext());
		let serve_conn = agent_hbone::server::serve_connection(
			cfg.hbone.clone(),
			tls,
			ext,
			drain,
			force_shutdown,
			request_handler,
		);
		serve_conn.await
	}

	/// serve_waypoint_connect handles a single connection from a client.
	#[allow(clippy::too_many_arguments)]
	async fn serve_waypoint_connect(
		bind_name: BindKey,
		pi: Arc<ProxyInputs>,
		req: agent_hbone::server::H2Request,
		ext: Arc<Extension>,
		drain: DrainWatcher,
	) {
		let (socket_addr, svc) = match Self::setup_hbone_info(&pi, &req).await {
			Ok(i) => i,
			Err(e) => {
				warn!("hbone failed: {e}");
				let _ = req
					.send_response(build_response(StatusCode::BAD_REQUEST))
					.await;
				return;
			},
		};

		// Determine protocol from service discovery. Default to HTTP since the vast
		// majority of waypoint traffic is HTTP; only use TCP when there is a positive
		// signal via explicit AppProtocol::Tcp/Tls (from istio/istio#59259).
		let is_http = !svc.port_is_tcp(socket_addr.port());

		let Ok(resp) = req.send_response(build_response(StatusCode::OK)).await else {
			warn!("failed to send response");
			return;
		};
		let con = agent_hbone::RWStream {
			stream: resp,
			buf: Bytes::new(),
			drain_tx: None,
		};

		let socket = Socket::from_hbone(ext, socket_addr, con);
		Self::handle_waypoint(bind_name, pi, svc, socket, is_http, drain).await;
	}

	/// Resolve the HBONE listener and dispatch to the HTTP or TCP proxy.
	pub(crate) async fn handle_waypoint(
		bind_name: BindKey,
		pi: Arc<ProxyInputs>,
		svc: Arc<crate::types::discovery::Service>,
		mut socket: Socket,
		is_http: bool,
		drain: DrainWatcher,
	) {
		// Find HBONE listener, or fall back to a synthetic one using gateway
		// config names so gateway/listener-targeted policies still match.
		let listener = pi
			.stores
			.read_binds()
			.bind(&bind_name)
			.and_then(|b| {
				b.listeners
					.inner
					.values()
					.find(|l| matches!(l.protocol, ListenerProtocol::HBONE))
					.cloned()
			})
			.unwrap_or_else(|| {
				// Synthetic fallback so route selection works via VIP lookup.
				// We may eventually elide the need to generate an HBONE listener at all.
				Arc::new(Listener {
					key: Default::default(),
					name: crate::types::agent::ListenerName {
						gateway_name: pi.cfg.xds.gateway.clone(),
						gateway_namespace: pi.cfg.xds.namespace.clone(),
						listener_name: strng::EMPTY,
						listener_set: None,
					},
					hostname: Default::default(),
					protocol: ListenerProtocol::HBONE,
					..Default::default()
				})
			});

		let should_sniff_tls = svc.port_is_tls(socket.target_address().port());
		let wps = WaypointService(svc);
		// Ensure we load policies per-stream so we don't cache stale policies on long-lived HBONE connections.
		let policies = pi.stores.read_binds().listener_frontend_policies(
			&listener.name,
			None,
			Some(wps.as_policy_ref()),
		);
		socket.ext_mut().insert(wps);
		if is_http {
			let _ = Self::proxy(
				bind_name,
				pi,
				Some(listener),
				None,
				socket,
				Arc::new(policies),
				drain,
			)
			.await;
		} else {
			// For waypoint TCP traffic, only sniff TLS if the service port's appProtocol is TLS
			socket
				.ext_mut()
				.insert(crate::transport::stream::WaypointTLSInfo { should_sniff_tls });

			Self::proxy_tcp(bind_name, pi, Some(listener), socket, drain).await;
		}
	}

	async fn setup_hbone_info(
		pi: &Arc<ProxyInputs>,
		req: &H2Request,
	) -> anyhow::Result<(SocketAddr, Arc<Service>)> {
		let uri = req.uri();
		let parsed_addr = match HboneAddress::try_from(uri) {
			Ok(addr) => addr,
			Err(err) => {
				anyhow::bail!("invalid URI format: {uri} {err}");
			},
		};

		// Resolve the HBONE address to a socket address and detect the service protocol
		// in a single discovery store lookup to avoid redundant read locks.
		let discovery = pi.stores.read_discovery();
		let network = &pi.cfg.network;

		let (addr, svc) = match parsed_addr {
			HboneAddress::SocketAddr(addr) => {
				let Some(svc) = discovery
					.services
					.get_by_vip(&crate::types::discovery::NetworkAddress {
						network: network.clone(),
						address: addr.ip(),
					})
				else {
					anyhow::bail!("no service found for address {addr}");
				};
				(addr, svc)
			},
			HboneAddress::SvcHostname(hostname, port) => {
				let hostname_str = hostname.to_string();
				let Some(svc) = find_service_by_hostname(&discovery, &hostname_str) else {
					anyhow::bail!("no service found for hostname {hostname_str}");
				};

				let Some(vip) = svc
					.vips
					.iter()
					.find(|vip| vip.network == *network)
					.or_else(|| svc.vips.first())
					.map(|v| v.address)
				else {
					anyhow::bail!("serve_waypoint_connect: no VIP found for service {hostname_str}");
				};
				(SocketAddr::from((vip, port)), svc)
			},
		};

		// Make sure the service is actually bound to us
		if !svc.has_fronting_waypoint() {
			anyhow::bail!(
				"service {}.{} is not bound to a waypoint",
				svc.hostname,
				svc.namespace
			);
		}
		let Some(self_id) = pi.cfg.self_addr.as_ref() else {
			anyhow::bail!("self_id required for waypoint");
		};
		let is_ours = self_id.fronts_service(&svc, |a| {
			discovery
				.services
				.get_by_vip(a)
				.map(|s| (s.name.clone(), s.namespace.clone()))
		});
		if !is_ours {
			anyhow::bail!(
				"service {} is not fronted by waypoint {}.{}; its waypoints are {:?}",
				svc.hostname,
				self_id.gateway,
				self_id.namespace,
				svc.fronting_waypoint_destinations(),
			);
		}

		Ok((addr, svc))
	}

	/// serve_gateway_connect handles a single connection from a client.
	#[allow(clippy::too_many_arguments)]
	async fn serve_gateway_connect(
		pi: Arc<ProxyInputs>,
		req: agent_hbone::server::H2Request,
		ext: Arc<Extension>,
		drain: DrainWatcher,
	) {
		debug!(?req, "received request");

		let uri = req.uri();
		let address = HboneAddress::try_from(uri)
			.map_err(|_| InboundError(anyhow::anyhow!("bad request"), StatusCode::BAD_REQUEST))
			.and_then(|hbone_addr| {
				let socket_addr = hbone_addr
					.gateway_socket_addr(&pi.stores.read_discovery(), &ext)
					.map_err(|e| InboundError(e, StatusCode::BAD_REQUEST))?;
				Ok((hbone_addr, socket_addr))
			});
		let (hbone_addr, socket_addr) = match address {
			Ok(address) => address,
			Err(InboundError(error, status)) => {
				warn!("hbone failed: {error}");
				let _ = req.send_error(build_response(status));
				return;
			},
		};
		// HBONE re-entry bypasses the listening socket, so it must not expose binds
		// scoped to a concrete address (for example, a loopback-only listener).
		let Some(bind) = pi.stores.read_binds().find_bind_by_port(socket_addr.port()) else {
			if let Some(stats) = Self::stats_for_port(&pi, socket_addr.port()) {
				return Self::serve_stats(stats, req).await;
			}
			warn!("no bind for {hbone_addr}");
			let Ok(_) = req
				.send_response(build_response(StatusCode::NOT_FOUND))
				.await
			else {
				warn!("failed to send response");
				return;
			};
			return;
		};
		let Ok(resp) = req.send_response(build_response(StatusCode::OK)).await else {
			warn!("failed to send response");
			return;
		};
		let con = agent_hbone::RWStream {
			stream: resp,
			buf: Bytes::new(),
			drain_tx: None,
		};

		Self::proxy_bind(
			bind.key.clone(),
			bind.protocol,
			Socket::from_hbone(ext, socket_addr, con),
			pi,
			drain,
		)
		.await
	}

	fn stats_for_port(pi: &ProxyInputs, port: u16) -> Option<MetricsService> {
		pi.stats
			.clone()
			.filter(|_| pi.cfg.stats_addr.wildcard_port() == Some(port))
	}

	/// Serves the metrics endpoint over an HBONE tunnel addressed to the stats port, as ztunnel
	/// exposes a captured pod's own ports to the mesh. No bind, so no routes or policies apply.
	async fn serve_stats(stats: MetricsService, req: H2Request) {
		let Ok(resp) = req.send_response(build_response(StatusCode::OK)).await else {
			warn!("failed to send response");
			return;
		};
		let con = agent_hbone::RWStream {
			stream: resp,
			buf: Bytes::new(),
			drain_tx: None,
		};
		if let Err(e) = stats.serve_connection(con).await {
			debug!("hbone stats connection closed: {e}");
		}
	}
}

const METHODS: &[&[u8]] = &[
	b"GET ",
	b"HEAD ",
	b"POST ",
	b"PUT ",
	b"DELETE ",
	b"CONNECT ",
	b"OPTIONS ",
	b"TRACE ",
	b"PATCH ",
];

/// How proxy_bind serves an accepted connection once its protocol is known.
enum ConnectionHandler {
	Http {
		listener: Option<Arc<Listener>>,
		listener_change: Option<watch::Receiver<u64>>,
		stream: Socket,
		warn_on_error: bool,
	},
	Tcp {
		listener: Option<Arc<Listener>>,
		stream: Socket,
	},
}

/// Recognizes the start of a plaintext HTTP/1.x request line (an uppercase
/// method token followed by a space -- RFC 7230's `method SP request-target`)
/// or the HTTP/2 prior-knowledge preface ("PRI * HTTP/2.0"). CONNECT and
/// OPTIONS's request-target isn't origin-form ("/"), so this checks the
/// trailing space rather than assuming a path follows.
///
/// Used both to give a clearer error when a client sends plaintext HTTP to an
/// HTTPS-only listener, and by `BindProtocol::auto` to decide whether non-TLS
/// bytes should be treated as HTTP or fall through to opaque TCP.
fn looks_like_http(d: &[u8]) -> bool {
	METHODS.iter().any(|m| d.starts_with(m)) || d.starts_with(b"PRI *")
}

/// Returns whether `d` can still become a recognizable plaintext HTTP request
/// line after reading more bytes.
fn could_be_http_prefix(d: &[u8]) -> bool {
	METHODS.iter().any(|m| m.starts_with(d)) || b"PRI *".starts_with(d)
}

/// Reads just enough bytes for `BindProtocol::auto` detection. TLS is decided
/// by its first byte; non-TLS traffic is read only while it could still be an
/// HTTP request-line prefix, so opaque TCP does not wait for the peek window.
async fn peek_auto_protocol<R: tokio::io::AsyncRead + Unpin>(
	r: &mut R,
	buf: &mut [u8],
) -> std::io::Result<usize> {
	let mut total = 0;
	while total < buf.len() {
		let n = tokio::io::AsyncReadExt::read(r, &mut buf[total..total + 1]).await?;
		if n == 0 {
			break;
		}
		total += n;
		let peeked = &buf[..total];
		if peeked[0] == 0x16 || looks_like_http(peeked) || !could_be_http_prefix(peeked) {
			break;
		}
	}
	Ok(total)
}

pub fn auto_server(c: Option<&frontend::HTTP>) -> auto::Builder<::hyper_util::rt::TokioExecutor> {
	let mut b = auto::Builder::new(::hyper_util::rt::TokioExecutor::new());
	b.http2().timer(hyper_util::rt::tokio::TokioTimer::new());
	b.http1().timer(hyper_util::rt::tokio::TokioTimer::new());
	let def = frontend::HTTP::default();

	let frontend::HTTP {
		max_buffer_size: _, // Not handled here
		http1_max_headers,
		http1_idle_timeout,
		http1_header_case,
		http2_window_size,
		http2_connection_window_size,
		http2_frame_size,
		http2_max_header_size,
		http2_keepalive_interval,
		http2_keepalive_timeout,
		max_connection_duration: _, // Not handled here
		max_concurrent_requests: _, // Not handled here
		normalize: _,               // Not handled here
	} = c.unwrap_or(&def);

	if let Some(m) = http1_max_headers {
		b.http1().max_headers(*m);
	}
	// See https://github.com/agentgateway/agentgateway/issues/504 for why "idle timeout" is used as "read header timeout"
	b.http1().header_read_timeout(Some(*http1_idle_timeout));
	b.http1().preserve_header_case(matches!(
		http1_header_case,
		frontend::HTTPHeaderCase::Preserve
	));

	if http2_window_size.is_some() || http2_connection_window_size.is_some() {
		if let Some(w) = http2_connection_window_size {
			b.http2().initial_connection_window_size(Some(*w));
		}
		if let Some(w) = http2_window_size {
			b.http2().initial_stream_window_size(Some(*w));
		}
	} else {
		b.http2().adaptive_window(true);
	}
	b.http2().keep_alive_interval(*http2_keepalive_interval);
	if let Some(to) = http2_keepalive_timeout {
		b.http2().keep_alive_timeout(*to);
	}
	if let Some(m) = http2_frame_size {
		b.http2().max_frame_size(*m);
	}
	if let Some(m) = http2_max_header_size {
		b.http2().max_header_list_size(*m);
	}

	b
}

/// The listening socket itself is broken; retrying won't help.
/// EBADF/ENOTSOCK: fd is dead on all platforms.
/// EINVAL: permanent on Linux (socket not listening), transient on macOS (can recover).
fn is_accept_error_permanent(e: &std::io::Error) -> bool {
	match e.raw_os_error() {
		Some(libc::EBADF | libc::ENOTSOCK) => true,
		#[cfg(target_os = "linux")]
		Some(libc::EINVAL) => true,
		_ => false,
	}
}

/// Per-connection failure (client gone during handshake); harmless, no backoff needed.
fn is_accept_error_per_connection(e: &std::io::Error) -> bool {
	matches!(
		e.raw_os_error(),
		Some(libc::ECONNABORTED | libc::ECONNRESET | libc::EPERM)
	)
}

/// How long an HTTP/1 connection past max_connection_duration may serve a final
/// `Connection: close` response before it is closed.
const MAX_CONNECTION_DURATION_GRACE: Duration = Duration::from_secs(10);

/// During drain, or once max_connection_duration is reached, ask HTTP/1 clients to close
/// the connection after this response.
/// An existing Connection header (such as `upgrade` on a 101) is left untouched.
fn close_if_draining<B>(
	is_http1: bool,
	drain: Option<&drain::DrainObserver>,
	close_connection: &AtomicBool,
	response: &mut ::http::Response<B>,
) {
	if is_http1
		&& (close_connection.load(Ordering::Relaxed) || drain.is_some_and(|d| d.is_draining()))
	{
		response
			.headers_mut()
			.entry(header::CONNECTION)
			.or_insert(HeaderValue::from_static("close"));
	}
}

fn should_ignore_downstream_connection_error(err: &(dyn StdError + 'static)) -> bool {
	if let Some(hyper_err) = err.downcast_ref::<hyper::Error>()
		&& (hyper_err.is_timeout() || hyper_err.is_incomplete_message())
	{
		return true;
	}

	false
}

fn log_tls_termination_error(
	peer_addr: SocketAddr,
	bind_protocol: &BindProtocol,
	e: &anyhow::Error,
) {
	if is_tls_unexpected_eof(e.as_ref()) {
		event!(
			target: "downstream connection",
			parent: None,
			tracing::Level::DEBUG,
			src.addr = %peer_addr,
			protocol = ?bind_protocol,
			error = ?e.to_string(),
			"failed to terminate TLS",
		);
	} else {
		event!(
			target: "downstream connection",
			parent: None,
			tracing::Level::WARN,
			src.addr = %peer_addr,
			protocol = ?bind_protocol,
			error = ?e.to_string(),
			"failed to terminate TLS",
		);
	}
}

fn is_tls_unexpected_eof(err: &(dyn StdError + 'static)) -> bool {
	let mut err = Some(err);
	while let Some(e) = err {
		if let Some(io_err) = e.downcast_ref::<std::io::Error>()
			&& io_err.kind() == std::io::ErrorKind::UnexpectedEof
		{
			return true;
		}
		err = e.source();
	}
	false
}

fn build_response(status: StatusCode) -> ::http::Response<()> {
	::http::Response::builder()
		.status(status)
		.body(())
		.expect("builder with known status code should not fail")
}

fn find_service_by_hostname(
	stores: &crate::store::DiscoveryStore,
	hostname: &str,
) -> Option<Arc<crate::types::discovery::Service>> {
	stores
		.services
		.get_by_hostname(hostname)
		.and_then(|services| {
			// If multiple services have the same hostname, pick the first one that has VIPs
			services.into_iter().find(|s| !s.vips.is_empty())
		})
}

/// InboundError represents an error with an associated status code.
#[derive(Debug)]
struct InboundError(anyhow::Error, StatusCode);
