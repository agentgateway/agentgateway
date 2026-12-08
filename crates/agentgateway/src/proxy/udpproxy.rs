use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agent_core::drain::DrainWatcher;
use bytes::Bytes;
use prometheus_client::metrics::counter::Counter;
use rand::prelude::IndexedRandom;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::admission::Permit;
use super::tcpproxy::{TCPProxy, get_backend_policies};
use crate::proxy::{ProxyError, httpproxy};
use crate::store::RoutePath;
use crate::telemetry::log::{self, DropOnLog, RequestLog};
use crate::telemetry::metrics::{AdmissionLabels, TCPLabels};
use crate::transport::stream::{TCPConnectionInfo, to_canonical};
use crate::types::agent::{Backend, BindKey, Listener, ListenerProtocol, TransportProtocol};
use crate::*;

const MAX_DATAGRAM_SIZE: usize = 65535;
const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Applies until the backend first replies, so sessions from spoofed or one-off sources are
/// reclaimed quickly.
const UNREPLIED_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_QUEUE_SIZE: usize = 128;
/// Bytes a session may buffer while its upstream socket is being connected.
const SESSION_QUEUE_BYTES: usize = 64 * 1024;
/// Each session holds an upstream socket, and so an ephemeral port and a file descriptor.
const MAX_SESSIONS_PER_BIND: NonZeroU32 = NonZeroU32::new(8192).unwrap();

thread_local! {
	// Sessions receive into a per-thread buffer rather than holding their own while idle.
	static RECV_BUF: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; MAX_DATAGRAM_SIZE]);
}

/// Serves a UDP bind with one receive loop per socket. Each downstream peer address gets a session
/// with its own connected upstream socket; a session ends after it has been idle for
/// SESSION_IDLE_TIMEOUT, or UNREPLIED_SESSION_IDLE_TIMEOUT if the backend has never replied.
pub async fn run_bind(
	pi: Arc<ProxyInputs>,
	drain: DrainWatcher,
	bind_name: BindKey,
	sockets: Vec<std::net::UdpSocket>,
) -> anyhow::Result<()> {
	info!(
		bind = bind_name.as_str(),
		sockets = sockets.len(),
		"started udp bind"
	);
	let mut loops = JoinSet::new();
	for socket in sockets {
		loops.spawn(run_socket(
			pi.clone(),
			drain.clone(),
			bind_name.clone(),
			socket,
		));
	}
	while let Some(res) = loops.join_next().await {
		res??;
	}
	info!(bind=%bind_name, "udp bind drained");
	Ok(())
}

async fn run_socket(
	pi: Arc<ProxyInputs>,
	drain: DrainWatcher,
	bind_name: BindKey,
	socket: std::net::UdpSocket,
) -> anyhow::Result<()> {
	let socket = Arc::new(UdpSocket::from_std(socket)?);
	let local_addr = socket.local_addr()?;
	let admission = pi.admission.bind(&bind_name);
	let session_shed = pi
		.metrics
		.downstream_connections_shed
		.get_or_create(&AdmissionLabels {
			bind: Some(&bind_name).into(),
		})
		.clone();
	let mut sessions: HashMap<SocketAddr, SessionHandle> = HashMap::new();
	let mut tasks: JoinSet<SocketAddr> = JoinSet::new();
	let mut buf = vec![0u8; MAX_DATAGRAM_SIZE];
	let wait = drain.wait_for_drain();
	tokio::pin!(wait);
	loop {
		tokio::select! {
			res = socket.recv_from(&mut buf) => {
				let (n, peer) = match res {
					Ok(r) => r,
					Err(e) => {
						debug!(bind=%bind_name, "udp receive error: {e}");
						continue;
					},
				};
				let session = match sessions.get(&peer) {
					Some(session) if !session.tx.is_closed() => session,
					_ => {
						let Some(permit) = admission.connections.try_acquire(Some(MAX_SESSIONS_PER_BIND)) else {
							session_shed.inc();
							debug!(bind=%bind_name, src.addr=%peer, "udp session rejected: session limit");
							continue;
						};
						let (tx, rx) = mpsc::channel(SESSION_QUEUE_SIZE);
						let shared = Arc::new(SessionShared::default());
						let session = Session {
							pi: pi.clone(),
							bind_name: bind_name.clone(),
							downstream: socket.clone(),
							peer,
							local_addr,
							shared: shared.clone(),
						};
						tasks.spawn(session.run(rx, permit));
						sessions.insert(peer, SessionHandle { tx, shared });
						&sessions[&peer]
					},
				};
				let datagram = &buf[..n];
				// Once the session is connected, forward directly rather than through the session task.
				if let Some(upstream) = session.shared.upstream.get() {
					session.shared.touch();
					upstream.rx_bytes.inc_by(n as u64);
					if let Err(e) = upstream.socket.try_send(datagram) {
						debug!(bind=%bind_name, src.addr=%peer, "udp upstream send error: {e}");
					}
				} else if session.shared.queued_bytes.fetch_add(n, Ordering::Relaxed) + n > SESSION_QUEUE_BYTES
					|| session.tx.try_send(Bytes::copy_from_slice(datagram)).is_err()
				{
					session.shared.queued_bytes.fetch_sub(n, Ordering::Relaxed);
					debug!(bind=%bind_name, src.addr=%peer, "udp session queue full; dropping datagram");
				}
			}
			Some(res) = tasks.join_next() => match res {
				Ok(peer) => {
					if sessions.get(&peer).is_some_and(|session| session.tx.is_closed()) {
						sessions.remove(&peer);
					}
				},
				// The peer is unknown for a failed task, so drop every ended session.
				Err(_) => sessions.retain(|_, session| !session.tx.is_closed()),
			},
			_ = &mut wait => {
				// Waiting for the aborted sessions ensures each writes its access log.
				tasks.shutdown().await;
				return Ok(());
			}
		}
	}
}

struct SessionHandle {
	/// Carries datagrams that arrive before the upstream socket is connected.
	tx: mpsc::Sender<Bytes>,
	shared: Arc<SessionShared>,
}

/// Session state shared between the bind's receive loop and the session task.
struct SessionShared {
	upstream: OnceLock<Arc<Upstream>>,
	queued_bytes: AtomicUsize,
	start: Instant,
	last_active_ms: AtomicU64,
}

impl Default for SessionShared {
	fn default() -> Self {
		Self {
			upstream: OnceLock::new(),
			queued_bytes: AtomicUsize::new(0),
			start: Instant::now(),
			last_active_ms: AtomicU64::new(0),
		}
	}
}

impl SessionShared {
	fn touch(&self) {
		self
			.last_active_ms
			.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
	}

	fn last_active(&self) -> Instant {
		self.start + Duration::from_millis(self.last_active_ms.load(Ordering::Relaxed))
	}
}

struct Session {
	pi: Arc<ProxyInputs>,
	bind_name: BindKey,
	downstream: Arc<UdpSocket>,
	peer: SocketAddr,
	local_addr: SocketAddr,
	shared: Arc<SessionShared>,
}

struct Upstream {
	socket: UdpSocket,
	rx_bytes: Counter,
	tx_bytes: Counter,
}

impl Session {
	/// Runs the session until it goes idle. The access log is written when it ends.
	async fn run(self, rx: mpsc::Receiver<Bytes>, _permit: Permit) -> SocketAddr {
		let pi = &self.pi;
		let tcp_info = TCPConnectionInfo {
			peer_addr: to_canonical(self.peer),
			local_addr: to_canonical(self.local_addr),
			start: std::time::Instant::now(),
			raw_peer_addr: None,
		};
		let workload =
			cel::WorkloadContext::from_stores(&pi.stores, &pi.cfg.network, tcp_info.peer_addr.ip());
		let source = cel::SourceContext::from_tcp_connection(&tcp_info, None, workload);
		let mut log: DropOnLog = RequestLog::new(
			log::CelLogging::new(pi.cfg.logging.clone(), pi.cfg.metrics.clone()),
			pi.metrics.clone(),
			pi.model_catalog.clone(),
			agent_core::Timestamp::now(),
			tcp_info,
		)
		.into();
		log.with(|l| {
			l.source_context = Some(source);
			l.backend_protocol = Some(cel::BackendProtocol::udp);
			l.bind_name = Some(self.bind_name.clone());
		});
		let connect = tokio::time::timeout(
			SESSION_CONNECT_TIMEOUT,
			self.connect_upstream(log.as_mut().unwrap()),
		);
		match connect
			.await
			.unwrap_or(Err(ProxyError::UpstreamCallTimeout))
		{
			Ok(upstream) => self.forward(upstream, rx).await,
			Err(e) => {
				debug!(bind=%self.bind_name, src.addr=%self.peer, "udp session failed: {e}");
				log.with(|l| {
					l.backend_connect_failed = l.endpoint.is_some();
					l.error = Some(e.to_string());
				});
			},
		}
		self.peer
	}

	async fn connect_upstream(&self, log: &mut RequestLog) -> Result<Upstream, ProxyError> {
		let pi = &self.pi;
		let listener = self.select_listener()?;
		log.listener_name = Some(listener.name.clone());
		let frontend_policies = pi.stores.read_binds().listener_frontend_policies(
			&listener.name,
			Some(self.local_addr.port()),
			None,
		);
		frontend_policies.register_cel_expressions(log.cel.ctx());
		if let Some(lp) = &frontend_policies.access_log {
			httpproxy::apply_logging_policy_to_log(log, lp);
		}
		let destination = cel::DestinationContext {
			address: to_canonical(self.local_addr).ip(),
			port: self.local_addr.port(),
			hostname: None,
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
					httpproxy::PolicyClient::new(pi.clone()),
					log
						.source_context
						.clone()
						.expect("source context is set when the session starts"),
					destination.clone(),
				)
				.await?;
		}

		let labels = TCPLabels {
			bind: Some(&self.bind_name).into(),
			gateway: Some(&listener.name.as_gateway_name()).into(),
			listener: listener.name.listener_name.clone().into(),
			protocol: TransportProtocol::udp,
		};
		pi.metrics
			.downstream_connection
			.get_or_create(&labels)
			.inc();

		let route = pi
			.stores
			.read_binds()
			.get_listener_udp_route(&listener.key)
			.ok_or(ProxyError::RouteNotFound)?;
		log.route_name = Some(route.name.clone());
		let backend = route
			.backends
			.choose_weighted(&mut rand::rng(), |b| b.weight)
			.ok()
			.cloned()
			.ok_or(ProxyError::NoValidBackends)?;
		let backend = super::tcpproxy::resolve_backend(backend, pi)?;
		let route_path = RoutePath {
			listener: &listener.name,
			service: None,
			routes: vec![&route.name],
			route_inlines: vec![&[]],
		};
		let policies = get_backend_policies(
			pi,
			&backend.backend,
			&backend.inline_policies,
			Some(route_path),
		);
		let call = TCPProxy::build_backend_call(
			&mut Some(&mut *log),
			Some(&destination),
			pi,
			&backend.backend.backend,
			policies,
			None,
		)?;
		log.endpoint = Some(call.target.clone());
		log.backend_info = Some(backend.backend.backend.backend_info());

		let dynamic_backend = matches!(backend.backend.backend, Backend::Dynamic(..));
		let target = pi.upstream.resolve(&call.target, dynamic_backend).await?;
		let bind_addr: SocketAddr = if target.is_ipv4() {
			(Ipv4Addr::UNSPECIFIED, 0).into()
		} else {
			(Ipv6Addr::UNSPECIFIED, 0).into()
		};
		let socket = UdpSocket::bind(bind_addr)
			.await
			.map_err(ProxyError::UpstreamUDPSocket)?;
		socket
			.connect(target)
			.await
			.map_err(ProxyError::UpstreamUDPSocket)?;
		Ok(Upstream {
			socket,
			rx_bytes: pi
				.metrics
				.tcp_downstream_rx_bytes
				.get_or_create(&labels)
				.clone(),
			tx_bytes: pi
				.metrics
				.tcp_downstream_tx_bytes
				.get_or_create(&labels)
				.clone(),
		})
	}

	async fn forward(&self, upstream: Upstream, mut rx: mpsc::Receiver<Bytes>) {
		debug!(bind=%self.bind_name, src.addr=%self.peer, dst.addr=?upstream.socket.peer_addr().ok(), "udp session started");
		let upstream = Arc::new(upstream);
		self.shared.touch();
		// From here on the bind's receive loop forwards client datagrams itself; the queue only
		// holds datagrams that arrived while connecting.
		let _ = self.shared.upstream.set(upstream.clone());
		let mut idle_timeout = UNREPLIED_SESSION_IDLE_TIMEOUT;
		let idle = tokio::time::sleep(idle_timeout);
		tokio::pin!(idle);
		loop {
			tokio::select! {
				datagram = rx.recv() => {
					let Some(datagram) = datagram else { break };
					self.shared.queued_bytes.fetch_sub(datagram.len(), Ordering::Relaxed);
					self.shared.touch();
					upstream.rx_bytes.inc_by(datagram.len() as u64);
					if let Err(e) = upstream.socket.send(&datagram).await {
						debug!(bind=%self.bind_name, src.addr=%self.peer, "udp upstream send error: {e}");
					}
				}
				res = upstream.socket.readable() => {
					if let Err(e) = res {
						debug!(bind=%self.bind_name, src.addr=%self.peer, "udp upstream error: {e}");
						break;
					}
					let datagram = RECV_BUF.with_borrow_mut(|buf| {
						upstream
							.socket
							.try_recv(buf)
							.map(|n| Bytes::copy_from_slice(&buf[..n]))
					});
					match datagram {
						Ok(datagram) => {
							idle_timeout = SESSION_IDLE_TIMEOUT;
							self.shared.touch();
							match self.downstream.send_to(&datagram, self.peer).await {
								Ok(n) => {
									upstream.tx_bytes.inc_by(n as u64);
								},
								Err(e) => debug!(bind=%self.bind_name, src.addr=%self.peer, "udp downstream send error: {e}"),
							}
						},
						Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {},
						// Includes ICMP port unreachable reported on the connected socket; the backend may
						// come back, so this does not end the session.
						Err(e) => debug!(bind=%self.bind_name, src.addr=%self.peer, "udp upstream receive error: {e}"),
					}
				},
				_ = &mut idle => {
					let deadline = self.shared.last_active() + idle_timeout;
					if Instant::now() >= deadline {
						break;
					}
					idle.as_mut().reset(deadline);
				}
			}
		}
		debug!(bind=%self.bind_name, src.addr=%self.peer, "udp session completed");
	}

	fn select_listener(&self) -> Result<Arc<Listener>, ProxyError> {
		let binds = self.pi.stores.read_binds();
		let bind = binds
			.bind(&self.bind_name)
			.ok_or(ProxyError::BindNotFound)?;
		let mut listeners = bind
			.listeners
			.iter()
			.filter(|l| matches!(l.protocol, ListenerProtocol::UDP));
		match (listeners.next(), listeners.next()) {
			(Some(l), None) => Ok(Arc::new(l.clone())),
			_ => Err(ProxyError::ListenerNotFound),
		}
	}
}
