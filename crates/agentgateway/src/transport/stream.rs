use std::fmt::Display;
use std::io;
use std::io::{Error, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use agent_hbone::RWStream;
use hyper::upgrade::Upgraded;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio_rustls::TlsStream;
use tracing::event;

use crate::telemetry::metrics::DownstreamMetrics;
use crate::transport::rewind;
use crate::transport::rewind::RewindSocket;
use crate::types::frontend::TCP;

#[derive(Debug, Clone)]
pub struct TCPConnectionInfo {
	pub peer_addr: SocketAddr,
	pub local_addr: SocketAddr,
	pub start: Instant,
	/// Original TCP peer address before PROXY protocol parsing.
	/// For PROXY protocol connections, this is ztunnel's address (useful for debugging).
	/// For regular connections, this is None.
	pub raw_peer_addr: Option<SocketAddr>,
}

#[derive(Debug, Clone, Eq, PartialEq, Copy)]
pub enum Alpn {
	Http11,
	H2,
	Other,
}

impl From<&[u8]> for Alpn {
	fn from(value: &[u8]) -> Self {
		if value == b"h2" {
			Alpn::H2
		} else if value == b"http/1.1" {
			Alpn::Http11
		} else {
			Alpn::Other
		}
	}
}

#[derive(Default, Debug, Clone)]
pub struct TLSConnectionInfo {
	pub src_identity: Option<super::tls::TlsInfo>,
	pub server_name: Option<String>,
	pub negotiated_alpn: Option<Alpn>,
	pub handshake: Option<Arc<super::tls::TlsHandshakeInfo>>,
}

#[derive(Debug, Clone)]
pub struct HBONEConnectionInfo {
	pub hbone_address: SocketAddr,
}

/// WaypointTLSInfo indicates if TLS sniffing should be performed
/// for waypoint traffic based on the service port's appProtocol.
#[derive(Debug, Clone)]
pub struct WaypointTLSInfo {
	pub should_sniff_tls: bool,
}

#[derive(Debug, Default)]
pub struct Metrics {
	counter: Option<BytesCounter>,
	logging: LoggingMode,
	ctx: Option<DownstreamMetrics>,
}

impl Metrics {
	fn with_counter() -> Metrics {
		Self {
			counter: Some(Default::default()),
			logging: LoggingMode::default(),
			ctx: None,
		}
	}
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub enum LoggingMode {
	#[default]
	None,
	Downstream,
	Upstream,
}

impl Display for LoggingMode {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			LoggingMode::None => f.write_str("none"),
			LoggingMode::Downstream => f.write_str("downstream"),
			LoggingMode::Upstream => f.write_str("upstream"),
		}
	}
}

pub struct Socket {
	ext: Extension,
	inner: SocketType,
	metrics: Metrics,
}

impl Connection for Socket {
	fn connected(&self) -> Connected {
		Connected::new()
	}
}

// Signal we are HttpProxying
#[derive(Debug, Clone, Default)]
pub struct HttpProxy;

/// Deadline after which the connection pool will not reuse this connection for new requests.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionDeadline(pub Instant);

impl agent_pool::connect::Connection for Socket {
	fn connected(&self) -> agent_pool::connect::Connected {
		let mut con = agent_pool::connect::Connected::new();
		if self.ext.get::<HttpProxy>().is_some() {
			con = con.proxy(true);
		}
		match self
			.ext
			.get::<TLSConnectionInfo>()
			.and_then(|c| c.negotiated_alpn)
		{
			Some(Alpn::H2) => con = con.negotiated_h2(),
			Some(Alpn::Http11) => con = con.negotiated_h1(),
			_ => {},
		}
		if let Some(ConnectionDeadline(deadline)) = self.ext.get::<ConnectionDeadline>() {
			con = con.valid_until(*deadline);
		}
		con
	}
}

impl Socket {
	pub fn new_rewind(st: SocketType) -> RewindSocket {
		RewindSocket::new(st)
	}
	pub fn into_parts(self) -> (Extension, Metrics, SocketType) {
		(self.ext, self.metrics, self.inner)
	}

	pub fn from_rewind(ext: Extension, metrics: Metrics, socket: RewindSocket) -> Socket {
		Self {
			ext,
			inner: SocketType::Rewind(Box::new(socket)),
			metrics,
		}
	}

	pub fn from_parts(ext: Extension, metrics: Metrics, socket: SocketType) -> Socket {
		Self {
			ext,
			inner: socket,
			metrics,
		}
	}

	pub fn set_transport_metrics(&mut self, metrics: DownstreamMetrics) {
		self.metrics.ctx = Some(metrics);
	}

	pub fn from_memory(stream: DuplexStream, info: TCPConnectionInfo) -> Self {
		let mut ext = Extension::new();
		ext.insert(info);
		Socket {
			ext,
			inner: SocketType::Memory(stream),
			metrics: Metrics::with_counter(),
		}
	}

	pub fn from_tcp(stream: TcpStream) -> io::Result<Self> {
		let mut ext = Extension::new();
		stream.set_nodelay(true)?;
		ext.insert(TCPConnectionInfo {
			peer_addr: to_canonical(stream.peer_addr()?),
			local_addr: to_canonical(stream.local_addr()?),
			start: Instant::now(),
			raw_peer_addr: None,
		});
		Ok(Socket {
			ext,
			inner: SocketType::Tcp(stream),
			metrics: Metrics::with_counter(),
		})
	}

	pub fn from_tls(
		ext: Extension,
		metrics: Metrics,
		tls: TlsStream<Box<SocketType>>,
	) -> anyhow::Result<Self> {
		Self::from_tls_with_identity(
			ext,
			metrics,
			tls,
			Some(crate::transport::tls::PeerIdentityMode::Istio),
			None,
		)
	}

	pub fn from_tls_with_identity(
		mut ext: Extension,
		metrics: Metrics,
		tls: TlsStream<Box<SocketType>>,
		peer_identity: Option<crate::transport::tls::PeerIdentityMode>,
		handshake: Option<Arc<crate::transport::tls::TlsHandshakeInfo>>,
	) -> anyhow::Result<Self> {
		// Nested TLS termination must not replace an identity authenticated by an
		// outer layer, such as the Istio mTLS connection carrying HBONE.
		let existing_src_identity = ext
			.get::<TLSConnectionInfo>()
			.and_then(|tls| tls.src_identity.clone());
		let info = {
			let server_name = match &tls {
				TlsStream::Server(s) => {
					let (_, ssl) = s.get_ref();
					ssl.server_name().map(|s| s.to_string())
				},
				_ => None,
			};
			let (_, ssl) = tls.get_ref();
			TLSConnectionInfo {
				src_identity: existing_src_identity.or_else(|| {
					peer_identity.and_then(|mode| crate::transport::tls::identity_from_connection(ssl, mode))
				}),
				negotiated_alpn: ssl.alpn_protocol().map(Alpn::from),
				server_name,
				handshake,
			}
		};
		ext.insert(info);
		Ok(Socket {
			ext,
			inner: SocketType::Tls(Box::new(tls)),
			metrics,
		})
	}

	pub fn from_hbone(ext: Arc<Extension>, hbone_address: SocketAddr, hbone: RWStream) -> Self {
		let mut ext = Extension::wrap(ext);
		ext.insert(HBONEConnectionInfo { hbone_address });
		// Update TCPConnectionInfo.local_addr with the original destination from the HBONE
		// CONNECT :authority header. Without this, downstream consumers (ext_authz, CEL policy
		// evaluation, telemetry) would see the HBONE listener port (15008) instead of the
		// original service port.
		// Note: peer_addr is the original client IP (ztunnel preserves the source address).
		// Client identity comes from mTLS (TLSConnectionInfo).
		if let Some(tcp) = ext.get::<TCPConnectionInfo>().cloned() {
			ext.insert(TCPConnectionInfo {
				local_addr: hbone_address,
				..tcp
			});
		}

		Socket {
			ext,
			inner: SocketType::Hbone(hbone),
			metrics: Metrics::with_counter(),
		}
	}

	pub fn from_upgraded(
		ext: Arc<Extension>,
		target_address: SocketAddr,
		upgraded: Upgraded,
	) -> Self {
		let mut ext = Extension::wrap(ext);
		if let Some(tcp) = ext.get::<TCPConnectionInfo>().cloned() {
			ext.insert(TCPConnectionInfo {
				local_addr: target_address,
				..tcp
			});
		}
		// Preserve any client identity authenticated by an outer TLS connection
		// (e.g. an mTLS CONNECT listener), while clearing the outer TLS handshake,
		// SNI, and ALPN so they do not leak onto a plaintext or raw-TCP inner stream.
		// If the inner bind subsequently terminates TLS, `from_tls_with_identity`
		// preserves `src_identity` and populates the inner handshake metadata.
		if let Some(tls) = ext.get::<TLSConnectionInfo>() {
			if let Some(src_identity) = tls.src_identity.clone() {
				ext.insert(TLSConnectionInfo {
					src_identity: Some(src_identity),
					..Default::default()
				});
			} else {
				ext.remove::<TLSConnectionInfo>();
			}
		}

		Socket {
			ext,
			inner: SocketType::Upgraded(TokioIo::new(upgraded)),
			metrics: Metrics::with_counter(),
		}
	}

	pub fn with_logging(&mut self, l: LoggingMode) {
		self.metrics.logging = l;
	}

	pub fn get_ext(&self) -> Extension {
		self.ext.clone()
	}

	pub fn ext<T: Send + Sync + 'static>(&self) -> Option<&T> {
		self.ext.get::<T>()
	}

	pub fn ext_mut(&mut self) -> &mut Extension {
		&mut self.ext
	}

	pub fn tcp(&self) -> &TCPConnectionInfo {
		self.ext.get::<TCPConnectionInfo>().unwrap()
	}
	/// target_address returns the HBONE destination or the L4 destination
	pub fn target_address(&self) -> SocketAddr {
		if let Some(hci) = self.ext.get::<HBONEConnectionInfo>() {
			hci.hbone_address
		} else {
			self.tcp().local_addr
		}
	}

	pub async fn dial(target: SocketAddr, cfg: &crate::BackendConfig) -> io::Result<Socket> {
		let res = TcpStream::connect(target).await?;
		if cfg.keepalives.enabled {
			let ka = socket2::TcpKeepalive::new()
				.with_time(cfg.keepalives.time)
				.with_retries(cfg.keepalives.retries)
				.with_interval(cfg.keepalives.interval);
			let res = socket2::SockRef::from(&res).set_tcp_keepalive(&ka);
			tracing::trace!("set keepalive: {:?}", res);
		}
		Socket::from_tcp(res)
	}

	/// Create a Socket from a Unix domain socket stream
	#[cfg(unix)]
	pub fn from_unix(stream: UnixStream) -> io::Result<Self> {
		let ext = Extension::new();
		Ok(Socket {
			ext,
			inner: SocketType::Unix(stream),
			metrics: Metrics::with_counter(),
		})
	}

	/// Dial a Unix domain socket
	#[cfg(unix)]
	pub async fn dial_unix(path: &std::path::Path) -> io::Result<Socket> {
		Socket::from_unix(UnixStream::connect(path).await?)
	}
	#[cfg(not(unix))]
	pub async fn dial_unix(_path: &std::path::Path) -> io::Result<Socket> {
		Err(io::Error::new(
			io::ErrorKind::Unsupported,
			"UDS is not supported on windows",
		))
	}

	pub fn apply_tcp_settings(&mut self, settings: &TCP) {
		if let SocketType::Tcp(tcp) = &self.inner
			&& let Some(keepalives) = &settings.keepalives
			&& keepalives.enabled
		{
			let ka = socket2::TcpKeepalive::new()
				.with_time(keepalives.time)
				.with_retries(keepalives.retries)
				.with_interval(keepalives.interval);
			let res = socket2::SockRef::from(tcp).set_tcp_keepalive(&ka);
			tracing::trace!("set keepalive: {:?}", res);
		}
	}
}

pub enum SocketType {
	Tcp(TcpStream),
	#[cfg(unix)]
	Unix(UnixStream),
	Rewind(Box<rewind::RewindSocket>),
	Tls(Box<TlsStream<Box<SocketType>>>),
	Hbone(RWStream),
	Upgraded(TokioIo<Upgraded>),
	Memory(DuplexStream),
	Boxed(Box<SocketType>),
}

impl AsyncRead for SocketType {
	fn poll_read(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &mut ReadBuf<'_>,
	) -> Poll<std::io::Result<()>> {
		match self.get_mut() {
			SocketType::Tcp(inner) => Pin::new(inner).poll_read(cx, buf),
			#[cfg(unix)]
			SocketType::Unix(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Rewind(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Tls(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Hbone(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Upgraded(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Memory(inner) => Pin::new(inner).poll_read(cx, buf),
			SocketType::Boxed(inner) => Pin::new(inner).poll_read(cx, buf),
		}
	}
}
impl AsyncWrite for SocketType {
	fn poll_write(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &[u8],
	) -> Poll<Result<usize, std::io::Error>> {
		match self.get_mut() {
			SocketType::Tcp(inner) => Pin::new(inner).poll_write(cx, buf),
			#[cfg(unix)]
			SocketType::Unix(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Rewind(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Tls(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Hbone(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Upgraded(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Memory(inner) => Pin::new(inner).poll_write(cx, buf),
			SocketType::Boxed(inner) => Pin::new(inner).poll_write(cx, buf),
		}
	}

	fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
		match self.get_mut() {
			SocketType::Tcp(inner) => Pin::new(inner).poll_flush(cx),
			#[cfg(unix)]
			SocketType::Unix(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Rewind(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Tls(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Hbone(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Upgraded(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Memory(inner) => Pin::new(inner).poll_flush(cx),
			SocketType::Boxed(inner) => Pin::new(inner).poll_flush(cx),
		}
	}

	fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
		match self.get_mut() {
			SocketType::Tcp(inner) => Pin::new(inner).poll_shutdown(cx),
			#[cfg(unix)]
			SocketType::Unix(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Rewind(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Tls(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Hbone(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Upgraded(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Memory(inner) => Pin::new(inner).poll_shutdown(cx),
			SocketType::Boxed(inner) => Pin::new(inner).poll_shutdown(cx),
		}
	}

	fn poll_write_vectored(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		bufs: &[IoSlice<'_>],
	) -> Poll<Result<usize, std::io::Error>> {
		match self.get_mut() {
			SocketType::Tcp(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			#[cfg(unix)]
			SocketType::Unix(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Rewind(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Tls(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Hbone(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Upgraded(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Memory(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
			SocketType::Boxed(inner) => Pin::new(inner).poll_write_vectored(cx, bufs),
		}
	}

	fn is_write_vectored(&self) -> bool {
		match &self {
			SocketType::Tcp(inner) => inner.is_write_vectored(),
			#[cfg(unix)]
			SocketType::Unix(inner) => inner.is_write_vectored(),
			SocketType::Rewind(inner) => inner.is_write_vectored(),
			SocketType::Tls(inner) => inner.is_write_vectored(),
			SocketType::Hbone(inner) => inner.is_write_vectored(),
			SocketType::Upgraded(inner) => inner.is_write_vectored(),
			SocketType::Memory(inner) => inner.is_write_vectored(),
			SocketType::Boxed(inner) => inner.is_write_vectored(),
		}
	}
}

impl AsyncRead for Socket {
	fn poll_read(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &mut ReadBuf<'_>,
	) -> Poll<std::io::Result<()>> {
		let bytes = buf.filled().len();
		let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
		let bytes = buf.filled().len() - bytes;
		if let Some(c) = &mut self.metrics.counter {
			c.recv(bytes);
		}
		poll
	}
}
impl AsyncWrite for Socket {
	fn poll_write(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &[u8],
	) -> Poll<Result<usize, Error>> {
		let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
		if let Some(c) = &mut self.metrics.counter
			&& let Poll::Ready(Ok(bytes)) = poll
		{
			c.sent(bytes);
		};
		poll
	}

	fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
		Pin::new(&mut self.inner).poll_flush(cx)
	}

	fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
		Pin::new(&mut self.inner).poll_shutdown(cx)
	}

	fn poll_write_vectored(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		bufs: &[IoSlice<'_>],
	) -> Poll<Result<usize, Error>> {
		let poll = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
		if let Some(c) = &mut self.metrics.counter
			&& let Poll::Ready(Ok(bytes)) = poll
		{
			c.sent(bytes);
		};
		poll
	}

	fn is_write_vectored(&self) -> bool {
		self.inner.is_write_vectored()
	}
}

#[derive(Debug, Clone)]
pub enum Extension {
	Single(http::Extensions),
	Wrapped(http::Extensions, Arc<Extension>),
}

/// HTTP CONNECT request headers captured when terminating a CONNECT tunnel,
/// carried on the per-stream socket extension so they can be surfaced to CEL
/// policies via `source.connectHeaders`. New type wrapper to avoid colliding
/// with other `HeaderMap`-typed extensions in the type-keyed `Extension` map.
#[derive(Clone, Debug, Default)]
pub struct ConnectHeaders(pub http::HeaderMap);

/// Original CONNECT request target, independent of HTTP version and Host headers.
#[derive(Clone, Debug)]
pub struct ConnectAuthority(pub http::uri::Authority);

impl Default for Extension {
	fn default() -> Self {
		Self::new()
	}
}

struct Masked<T>(std::marker::PhantomData<fn() -> T>);

impl<T> Clone for Masked<T> {
	fn clone(&self) -> Self {
		*self
	}
}

impl<T> Copy for Masked<T> {}

impl Extension {
	pub fn new() -> Self {
		Extension::Single(http::Extensions::new())
	}
	pub(crate) fn wrap(ext: Arc<Extension>) -> Self {
		Extension::Wrapped(http::Extensions::new(), ext)
	}

	pub fn remove<T: Clone + Send + Sync + 'static>(&mut self) -> Option<T> {
		match self {
			Extension::Single(extensions) => extensions.remove(),
			Extension::Wrapped(extensions, inner) => {
				let prev = extensions.remove::<T>().or_else(|| {
					if extensions.get::<Masked<T>>().is_none() {
						inner.get::<T>().cloned()
					} else {
						None
					}
				});
				extensions.insert(Masked::<T>(std::marker::PhantomData));
				prev
			},
		}
	}

	pub fn insert<T: Clone + Send + Sync + 'static>(&mut self, val: T) -> Option<T> {
		match self {
			Extension::Single(extensions) => extensions.insert(val),
			Extension::Wrapped(extensions, _) => {
				extensions.remove::<Masked<T>>();
				extensions.insert(val)
			},
		}
	}

	pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
		match self {
			Extension::Single(extensions) => extensions.get::<T>(),
			Extension::Wrapped(extensions, inner) => {
				if let Some(got) = extensions.get::<T>() {
					Some(got)
				} else if extensions.get::<Masked<T>>().is_some() {
					None
				} else {
					inner.get::<T>()
				}
			},
		}
	}

	pub fn copy<T: Send + Clone + Sync + 'static>(&self, ext: &mut http::Extensions) -> Option<&T> {
		if let Some(got) = self.get::<T>() {
			ext.insert(got.clone());
			Some(got)
		} else {
			None
		}
	}
}

pub(crate) fn to_canonical(addr: SocketAddr) -> SocketAddr {
	// another match has to be used for IPv4 and IPv6 support
	let ip = addr.ip().to_canonical();
	SocketAddr::from((ip, addr.port()))
}

#[derive(Default, Debug)]
pub struct BytesCounter {
	counts: (usize, usize),
}

impl BytesCounter {
	pub fn sent(&mut self, amt: usize) {
		self.counts.0 += amt;
	}
	pub fn recv(&mut self, amt: usize) {
		self.counts.1 += amt
	}
	pub fn load(&self) -> (u64, u64) {
		(self.counts.0 as u64, self.counts.1 as u64)
	}
}

impl Drop for Metrics {
	fn drop(&mut self) {
		if self.logging == LoggingMode::None {
			return;
		}
		// Export counters if a metrics context is present
		let counts = self.counter.take().map(|c| c.load());
		if let Some(ctx) = &self.ctx
			&& let Some((tx, rx)) = counts
		{
			ctx.tx_bytes.inc_by(tx);
			ctx.rx_bytes.inc_by(rx);
		}
		let (sent, recv) = if let Some((a, b)) = counts {
			(Some(a), Some(b))
		} else {
			(None, None)
		};
		match self.logging {
			LoggingMode::None => {},
			LoggingMode::Upstream => {
				event!(
					target: "upstream connection",
					parent: None,
					tracing::Level::DEBUG,

					sent,
					recv,

					"closed"
				);
			},
			LoggingMode::Downstream => {
				event!(
					target: "downstream connection",
					parent: None,
					tracing::Level::DEBUG,

					sent,
					recv,

					"closed"
				);
			},
		}
	}
}
