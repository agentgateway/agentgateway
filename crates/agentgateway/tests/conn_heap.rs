//! Measures and caps the per downstream connection heap cost.
//! Must run in its own process so the counting allocator only includes this test.
#![cfg(all(target_os = "linux", feature = "jemalloc"))]

use std::alloc::{GlobalAlloc, Layout};
use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use tikv_jemallocator::{Jemalloc, usable_size};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

const CERTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/mcp-tls/certs");
const IDLE_CONNECTIONS: usize = 256;

/// Global counter of heap bytes, excluding threads that set `SKIP_COUNTING`.
static HEAP_BYTES: AtomicIsize = AtomicIsize::new(0);

thread_local! {
	static SKIP_COUNTING: Cell<bool> = const { Cell::new(false) };
}

struct CountingAlloc;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn add_heap_bytes(delta: isize) {
	if !SKIP_COUNTING.with(Cell::get) {
		HEAP_BYTES.fetch_add(delta, Ordering::Relaxed);
	}
}

unsafe impl GlobalAlloc for CountingAlloc {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		let ptr = unsafe { Jemalloc.alloc(layout) };
		add_heap_bytes(unsafe { usable_size(ptr) } as isize);
		ptr
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		add_heap_bytes(-(unsafe { usable_size(ptr) } as isize));
		unsafe { Jemalloc.dealloc(ptr, layout) }
	}

	unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
		let old = unsafe { usable_size(ptr) } as isize;
		let ptr = unsafe { Jemalloc.realloc(ptr, layout, new_size) };
		add_heap_bytes(unsafe { usable_size(ptr) } as isize - old);
		ptr
	}
}

#[derive(Clone, Copy, Debug)]
enum Protocol {
	Http1,
	TlsHttp1,
	TlsHttp2,
}

impl Protocol {
	fn tls(self) -> bool {
		!matches!(self, Protocol::Http1)
	}
}

#[test]
fn idle_connection_heap() {
	// the test is consistent within ~13 bytes, the range is generous to avoid flakes
	let cases = [
		(Protocol::Http1, 28_200..=29_200),
		(Protocol::TlsHttp1, 36_100..=37_100),
		(Protocol::TlsHttp2, 53_600..=54_600),
	];
	let rt = tokio::runtime::Builder::new_multi_thread()
		.enable_all()
		.build()
		.unwrap();
	for (protocol, expected) in cases {
		// We don't use `AgentGateway::new`, to avoid measuring its test-only machinery, like the
		// in-memory log capture buffer.
		let yaml = config(protocol);
		let source = agentgateway::ConfigSource::Static(yaml.clone().into());
		let config = agentgateway::config::parse_config(yaml, Some(source)).unwrap();
		let gw = rt
			.block_on(agentgateway::app::run(Arc::new(config), None))
			.unwrap();
		let port = gw.bind_address("bind/0").unwrap().port();
		// Pay one-time costs (label sets, per-ALPN TLS configs) before taking the baseline.
		drop(IdleConnections::open(port, protocol, 8));
		std::thread::sleep(Duration::from_millis(500));

		let baseline = HEAP_BYTES.load(Ordering::Relaxed);
		let idle = IdleConnections::open(port, protocol, IDLE_CONNECTIONS);
		std::thread::sleep(Duration::from_millis(500));
		let per_connection =
			(HEAP_BYTES.load(Ordering::Relaxed) - baseline) / IDLE_CONNECTIONS as isize;
		drop(idle);
		drop(gw);

		println!("{protocol:?}: {per_connection} bytes per idle connection");
		assert!(
			expected.contains(&per_connection),
			"{protocol:?}: an idle connection retains {per_connection} bytes, expected {expected:?}"
		);
	}
}

fn config(protocol: Protocol) -> String {
	let (listener_protocol, tls) = if protocol.tls() {
		(
			"HTTPS",
			format!("tls:\n      cert: {CERTS_DIR}/cert.pem\n      key: {CERTS_DIR}/key.pem"),
		)
	} else {
		("HTTP", String::new())
	};
	format!(
		r#"config:
  adminAddr: 127.0.0.1:0
  statsAddr: 127.0.0.1:0
  readinessAddr: 127.0.0.1:0
binds:
- port: 0
  listeners:
  - name: default
    protocol: {listener_protocol}
    {tls}
    routes:
    - name: default
      policies:
        directResponse:
          body: hello
          status: 200
"#
	)
}

/// Connections that have each completed one request and are now idle, held open by a
/// client thread until dropped.
struct IdleConnections {
	close: Option<oneshot::Sender<()>>,
	client: Option<std::thread::JoinHandle<()>>,
}

impl IdleConnections {
	fn open(port: u16, protocol: Protocol, n: usize) -> Self {
		let (ready_tx, ready_rx) = mpsc::channel();
		let (close_tx, close_rx) = oneshot::channel::<()>();
		let client = std::thread::spawn(move || {
			SKIP_COUNTING.set(true);
			let rt = tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
				.unwrap();
			rt.block_on(async move {
				let mut held = Vec::new();
				for _ in 0..n {
					held.push(connect(port, protocol).await);
				}
				ready_tx.send(()).unwrap();
				// Keep driving the connections while the test measures.
				let _ = close_rx.await;
				drop(held);
			});
		});
		ready_rx.recv().expect("client connected");
		Self {
			close: Some(close_tx),
			client: Some(client),
		}
	}
}

impl Drop for IdleConnections {
	fn drop(&mut self) {
		drop(self.close.take());
		self.client.take().unwrap().join().unwrap();
	}
}

/// Whatever keeps a client connection open.
type Held = Box<dyn Any>;

async fn connect(port: u16, protocol: Protocol) -> Held {
	let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
	let alpn: &[u8] = match protocol {
		Protocol::Http1 => return request(tcp, false).await,
		Protocol::TlsHttp1 => b"http/1.1",
		Protocol::TlsHttp2 => b"h2",
	};
	let mut roots = rustls::RootCertStore::empty();
	roots
		.add(CertificateDer::from_pem_file(format!("{CERTS_DIR}/ca-cert.pem")).unwrap())
		.unwrap();
	let mut tls =
		rustls::ClientConfig::builder_with_provider(agentgateway::transport::tls::provider())
			.with_protocol_versions(agentgateway::transport::tls::ALL_TLS_VERSIONS)
			.unwrap()
			.with_root_certificates(roots)
			.with_no_client_auth();
	tls.alpn_protocols = vec![alpn.to_vec()];
	let stream = tokio_rustls::TlsConnector::from(Arc::new(tls))
		.connect(ServerName::try_from("localhost").unwrap(), tcp)
		.await
		.unwrap();
	request(stream, matches!(protocol, Protocol::TlsHttp2)).await
}

async fn request<I>(io: I, h2: bool) -> Held
where
	I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
	let req = http::Request::get(if h2 { "https://localhost/" } else { "/" })
		.header(http::header::HOST, "localhost")
		.body(Empty::<Bytes>::new())
		.unwrap();
	let (res, held) = if h2 {
		let (mut send, conn) = http2::handshake(TokioExecutor::new(), TokioIo::new(io))
			.await
			.unwrap();
		tokio::spawn(conn);
		(
			send.send_request(req).await.unwrap(),
			Box::new(send) as Held,
		)
	} else {
		let (mut send, conn) = http1::handshake(TokioIo::new(io)).await.unwrap();
		tokio::spawn(conn);
		(
			send.send_request(req).await.unwrap(),
			Box::new(send) as Held,
		)
	};
	assert_eq!(res.status(), http::StatusCode::OK);
	res.into_body().collect().await.unwrap();
	held
}
