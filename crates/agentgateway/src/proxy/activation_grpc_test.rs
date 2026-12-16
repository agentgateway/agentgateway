//! Real HTTP/2 gRPC (`application/grpc`) scale-from-zero activation tests covering cold unary
//! RPCs, cold server-streaming RPCs (with `requests_active` lifetime verification), and gRPC error
//! status mapping on cold failures.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use ::http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use ::http::{HeaderMap, Response, StatusCode, Version};
use bytes::{BufMut, Bytes, BytesMut};
use http_body::{Body as HttpBody, Frame};
use http_body_util::BodyExt;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::proxy::request_builder::RequestBuilder;
use crate::types::discovery::AppProtocol;

/// Encodes a single uncompressed gRPC length-prefixed frame (`0x00 || u32be(len) || payload`).
fn encode_grpc_frame(payload: &[u8]) -> Bytes {
	let mut buf = BytesMut::with_capacity(5 + payload.len());
	buf.put_u8(0);
	buf.put_u32(payload.len() as u32);
	buf.put_slice(payload);
	buf.freeze()
}

/// Decodes concatenated uncompressed gRPC length-prefixed frames into their payloads.
fn decode_grpc_frames(mut bytes: &[u8]) -> Vec<Vec<u8>> {
	let mut out = Vec::new();
	while !bytes.is_empty() {
		assert!(
			bytes.len() >= 5,
			"truncated gRPC frame header: {} trailing bytes",
			bytes.len()
		);
		let compressed = bytes[0];
		assert_eq!(compressed, 0, "unexpected gRPC compressed flag");
		let len = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
		bytes = &bytes[5..];
		assert!(
			bytes.len() >= len,
			"truncated gRPC frame body: expected {len}, got {}",
			bytes.len()
		);
		out.push(bytes[..len].to_vec());
		bytes = &bytes[len..];
	}
	out
}

/// Channel-backed HTTP body capable of streaming data frames and trailing headers over HTTP/2.
struct GrpcChannelBody {
	rx: mpsc::UnboundedReceiver<Frame<Bytes>>,
}

impl HttpBody for GrpcChannelBody {
	type Data = Bytes;
	type Error = Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
		self.rx.poll_recv(cx).map(|opt| opt.map(Ok))
	}
}

/// Real HTTP/2 gRPC server supporting:
/// - `/test.Echo/Unary`: echoes the raw request body byte-for-byte with trailing `grpc-status: 0`
///   and `x-custom-trailer: ok`.
/// - `/test.Echo/ServerStream`: sends 3 gRPC frames gated on `stream_gate` (releasing frame 1
///   immediately, then parking before frames 2, 3, and trailers so the test can inspect
///   `pending == 0 && active == 1` mid-stream) and finishes with trailing `grpc-status: 0` and
///   `x-custom-trailer: ok`.
struct GrpcTestServer {
	addr: SocketAddr,
	calls: Arc<AtomicUsize>,
	stream_frame1_sent: mpsc::UnboundedReceiver<()>,
	stream_continue: Arc<tokio::sync::Semaphore>,
	task: tokio::task::JoinHandle<()>,
}

impl Drop for GrpcTestServer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl GrpcTestServer {
	async fn start() -> Self {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let calls = Arc::new(AtomicUsize::new(0));
		let (frame1_tx, stream_frame1_sent) = mpsc::unbounded_channel();
		let stream_continue = Arc::new(tokio::sync::Semaphore::new(0));

		let calls_srv = calls.clone();
		let continue_srv = stream_continue.clone();
		let task = tokio::spawn(async move {
			while let Ok((socket, _)) = listener.accept().await {
				let calls = calls_srv.clone();
				let frame1_tx = frame1_tx.clone();
				let stream_continue = continue_srv.clone();
				tokio::spawn(async move {
					let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
						let calls = calls.clone();
						let frame1_tx = frame1_tx.clone();
						let stream_continue = stream_continue.clone();
						async move {
							calls.fetch_add(1, Ordering::SeqCst);
							assert_eq!(req.version(), Version::HTTP_2);
							let ct = req
								.headers()
								.get(CONTENT_TYPE)
								.and_then(|v| v.to_str().ok())
								.unwrap_or_default();
							assert!(
								ct.starts_with("application/grpc"),
								"upstream must receive application/grpc content-type, got {ct:?}"
							);
							let path = req.uri().path().to_string();
							let req_bytes = req.into_body().collect().await.unwrap().to_bytes();

							let (tx, rx) = mpsc::unbounded_channel();
							match path.as_str() {
								"/test.Echo/Unary" => {
									let _ = tx.send(Frame::data(req_bytes));
									let mut trailers = HeaderMap::new();
									trailers.insert(
										HeaderName::from_static("grpc-status"),
										HeaderValue::from_static("0"),
									);
									trailers.insert(
										HeaderName::from_static("x-custom-trailer"),
										HeaderValue::from_static("ok"),
									);
									let _ = tx.send(Frame::trailers(trailers));
								},
								"/test.Echo/ServerStream" => {
									tokio::spawn(async move {
										let _ = tx.send(Frame::data(encode_grpc_frame(b"frame-1")));
										let _ = frame1_tx.send(());

										// Pause between frames until the test verifies active == 1 mid-stream.
										stream_continue.acquire().await.unwrap().forget();
										let _ = tx.send(Frame::data(encode_grpc_frame(b"frame-2")));
										tokio::time::sleep(Duration::from_millis(20)).await;
										let _ = tx.send(Frame::data(encode_grpc_frame(b"frame-3")));

										let mut trailers = HeaderMap::new();
										trailers.insert(
											HeaderName::from_static("grpc-status"),
											HeaderValue::from_static("0"),
										);
										trailers.insert(
											HeaderName::from_static("x-custom-trailer"),
											HeaderValue::from_static("ok"),
										);
										let _ = tx.send(Frame::trailers(trailers));
									});
								},
								other => panic!("unexpected gRPC path: {other}"),
							}

							let resp = Response::builder()
								.status(StatusCode::OK)
								.header(CONTENT_TYPE, "application/grpc")
								.body(GrpcChannelBody { rx })
								.unwrap();
							Ok::<_, Infallible>(resp)
						}
					});
					let _ = http2::Builder::new(TokioExecutor::new())
						.serve_connection(TokioIo::new(socket), svc)
						.await;
				});
			}
		});

		Self {
			addr,
			calls,
			stream_frame1_sent,
			stream_continue,
			task,
		}
	}
}

fn grpc_service() -> Service {
	Service {
		app_protocols: HashMap::from([(PORT, AppProtocol::Grpc)]),
		..service()
	}
}

fn grpc_harness(policies: Vec<TargetedPolicy>, upstream: SocketAddr) -> Harness {
	let mut h = Harness::with_upstream(policies, upstream);
	h.sync_service(grpc_service(), false);
	h
}

async fn send_grpc_request(
	client: Client<MemoryConnector, Body>,
	path: &str,
	payload: Bytes,
) -> crate::http::Response {
	RequestBuilder::new(Method::POST, &format!("http://checkout{path}"))
		.version(Version::HTTP_2)
		.header(CONTENT_TYPE, "application/grpc")
		.header(HeaderName::from_static("te"), "trailers")
		.body(Body::from(payload))
		.send(client)
		.await
		.unwrap()
}

/// Collects response headers, concatenated body bytes, and optional trailing headers.
async fn collect_grpc_response(
	resp: crate::http::Response,
) -> (StatusCode, HeaderMap, Bytes, Option<HeaderMap>) {
	let status = resp.status();
	let headers = resp.headers().clone();
	let collected = resp.into_body().collect().await.unwrap();
	let trailers = collected.trailers().cloned();
	let data = collected.to_bytes();
	(status, headers, data, trailers)
}

/// Extracts `grpc-status` from either trailers (normal gRPC) or initial headers (trailers-only
/// error response) along with its location for diagnostics.
fn extract_grpc_status(
	headers: &HeaderMap,
	trailers: Option<&HeaderMap>,
) -> Option<(String, &'static str)> {
	if let Some(v) = trailers
		.and_then(|t| t.get("grpc-status"))
		.and_then(|v| v.to_str().ok())
	{
		return Some((v.to_string(), "trailers"));
	}
	headers
		.get("grpc-status")
		.and_then(|v| v.to_str().ok())
		.map(|v| (v.to_string(), "headers"))
}

/// 1. Cold unary gRPC RPC (0 -> 1): parked while cold, woken on endpoint publication, echoes
/// protobuf frame byte-for-byte, preserves `grpc-status: 0` and custom trailer `x-custom-trailer: ok`,
/// and records `outcome="dispatched" == 1`, `pending == 0`, `active == 0`.
#[tokio::test]
async fn grpc_cold_unary_activation_preserves_frame_and_trailers() {
	let srv = GrpcTestServer::start().await;
	let mut h = grpc_harness(
		vec![activation_policy(policy(Duration::from_secs(5), 4))],
		srv.addr,
	);
	let h2 = h.t.serve_http2(BIND_KEY);

	// Real protobuf-style wire payload wrapped in a 5-byte gRPC length-prefixed frame.
	let proto_payload = b"\x0a\x0bhello-grpc!\x10\x2a";
	let frame = encode_grpc_frame(proto_payload);
	let expected_frame = frame.clone();

	let rpc = tokio::spawn(send_grpc_request(h2, "/test.Echo/Unary", frame));
	h.wait_for_pending(1).await;
	assert!(!rpc.is_finished(), "unary gRPC call must park while cold");

	h.sync_service(grpc_service(), true);
	let resp = tokio::time::timeout(Duration::from_secs(5), rpc)
		.await
		.expect("unary gRPC call must complete once endpoint is published")
		.unwrap();

	let (status, headers, body, trailers) = collect_grpc_response(resp).await;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);
	assert_eq!(body, expected_frame, "gRPC frame must echo byte-for-byte");
	assert_eq!(decode_grpc_frames(&body), vec![proto_payload.to_vec()]);

	let trailers = trailers.expect("unary gRPC response must carry HTTP/2 trailers");
	assert_eq!(
		trailers.get("grpc-status").and_then(|v| v.to_str().ok()),
		Some("0")
	);
	assert_eq!(
		trailers
			.get("x-custom-trailer")
			.and_then(|v| v.to_str().ok()),
		Some("ok")
	);

	h.wait_for("active gauge to drop to 0", |h| h.active() == 0)
		.await;
	assert_eq!(h.pending(), 0);
	assert_eq!(h.active(), 0);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	assert_eq!(srv.calls.load(Ordering::SeqCst), 1);
}

/// 2. Cold server-streaming gRPC RPC (0 -> 1): verifies `pending == 1` while parked,
/// `pending == 0 && active == 1` while streaming mid-RPC (before final frame and trailers),
/// all 3 frames + trailing `grpc-status: 0` + `x-custom-trailer: ok` intact, and `active == 0`
/// once the stream completes.
#[tokio::test]
async fn grpc_cold_server_streaming_holds_active_until_stream_end() {
	let mut srv = GrpcTestServer::start().await;
	let mut h = grpc_harness(
		vec![activation_policy(policy(Duration::from_secs(5), 4))],
		srv.addr,
	);
	let h2 = h.t.serve_http2(BIND_KEY);

	let req_frame = encode_grpc_frame(b"start-stream");
	let rpc = tokio::spawn(send_grpc_request(h2, "/test.Echo/ServerStream", req_frame));

	// Parked while cold.
	h.wait_for_pending(1).await;
	assert_eq!(h.active(), 0);
	assert!(!rpc.is_finished());

	// Publish real gRPC backend endpoint while held.
	h.sync_service(grpc_service(), true);

	// Wait until upstream has sent frame 1 and paused before frame 2.
	tokio::time::timeout(Duration::from_secs(5), srv.stream_frame1_sent.recv())
		.await
		.expect("upstream should send first gRPC frame after wake")
		.unwrap();

	let resp = tokio::time::timeout(Duration::from_secs(5), rpc)
		.await
		.expect("response headers should arrive once stream starts")
		.unwrap();
	assert_eq!(resp.status(), StatusCode::OK);
	assert_eq!(
		resp
			.headers()
			.get(CONTENT_TYPE)
			.and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);

	let mut body = resp.into_body();
	// Read the first gRPC data frame while the stream is still open.
	let first_frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
		.await
		.expect("first gRPC frame should arrive promptly")
		.expect("stream should yield frame 1")
		.expect("frame 1 should not error");
	let first_data = first_frame
		.into_data()
		.expect("first HTTP/2 frame must be DATA");
	assert_eq!(decode_grpc_frames(&first_data), vec![b"frame-1".to_vec()]);

	// Mid-stream: pending demand handed off, and long-lived stream holds requests_active == 1.
	assert_eq!(
		(h.pending(), h.active()),
		(0, 1),
		"mid-stream gRPC RPC must hold active == 1 and pending == 0"
	);

	// Release remaining frames (frame-2, pause, frame-3) + trailing grpc-status: 0.
	srv.stream_continue.add_permits(1);

	let mut collected_data = BytesMut::from(first_data.as_ref());
	let mut trailers: Option<HeaderMap> = None;
	while let Some(next) = tokio::time::timeout(Duration::from_secs(5), body.frame())
		.await
		.expect("remaining gRPC stream frames should arrive")
	{
		let frame = next.expect("stream frame should not error");
		if frame.is_data() {
			collected_data.extend_from_slice(&frame.into_data().unwrap());
		} else if frame.is_trailers() {
			trailers = Some(frame.into_trailers().unwrap());
		}
	}
	drop(body);

	let payloads = decode_grpc_frames(&collected_data);
	assert_eq!(
		payloads,
		vec![
			b"frame-1".to_vec(),
			b"frame-2".to_vec(),
			b"frame-3".to_vec()
		]
	);

	let trailers = trailers.expect("server-streaming gRPC response must end with trailers");
	assert_eq!(
		trailers.get("grpc-status").and_then(|v| v.to_str().ok()),
		Some("0")
	);
	assert_eq!(
		trailers
			.get("x-custom-trailer")
			.and_then(|v| v.to_str().ok()),
		Some("ok")
	);

	h.wait_for("active gauge to drop to 0 after stream end", |h| {
		h.active() == 0
	})
	.await;
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
	assert_eq!(srv.calls.load(Ordering::SeqCst), 1);
}

/// 3a. Cold gRPC `maxWait` expiry: HTTP 200, `grpc-status: 14` (`UNAVAILABLE`), `outcome="max_wait"`.
#[tokio::test]
async fn grpc_cold_max_wait_expiry_maps_to_unavailable() {
	let srv = GrpcTestServer::start().await;
	let h = grpc_harness(
		vec![activation_policy(policy(Duration::from_millis(50), 4))],
		srv.addr,
	);
	let h2 = h.t.serve_http2(BIND_KEY);

	let resp = send_grpc_request(h2, "/test.Echo/Unary", encode_grpc_frame(b"ping")).await;
	let (status, headers, body, trailers) = collect_grpc_response(resp).await;
	let grpc_status = extract_grpc_status(&headers, trailers.as_ref());

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);
	assert_eq!(grpc_status.as_ref().map(|(c, _)| c.as_str()), Some("14"));
	assert!(body.is_empty());
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_only_outcome(ActivationOutcome::MaxWait, 1);
	assert_eq!(srv.calls.load(Ordering::SeqCst), 0);
}

/// 3b. Cold gRPC overload (`maxPendingRequests` exceeded): HTTP 200, `grpc-status: 14`
/// (`UNAVAILABLE`), `outcome="overloaded"`, and non-retryable even with a retry policy attached.
#[tokio::test]
async fn grpc_cold_overload_maps_to_unavailable_and_is_non_retryable() {
	let srv = GrpcTestServer::start().await;
	let mut h = grpc_harness(
		vec![activation_policy(policy(Duration::from_secs(5), 1))],
		srv.addr,
	);
	// Attach a route retry policy for 503 to verify overloaded activation is NOT retried.
	h.t
		.attach_route_policy(json!({"retry": {"attempts": 2, "codes": [503]}}))
		.await;
	let h2 = h.t.serve_http2(BIND_KEY);

	let first = tokio::spawn(send_grpc_request(
		h2.clone(),
		"/test.Echo/Unary",
		encode_grpc_frame(b"first"),
	));
	h.wait_for_pending(1).await;

	let overflow = send_grpc_request(h2, "/test.Echo/Unary", encode_grpc_frame(b"second")).await;
	let (status, headers, body, trailers) = collect_grpc_response(overflow).await;
	let grpc_status = extract_grpc_status(&headers, trailers.as_ref());

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);
	assert_eq!(grpc_status.as_ref().map(|(c, _)| c.as_str()), Some("14"));
	assert!(body.is_empty());
	assert!(!ProxyError::ActivationCapacityExhausted.is_retryable());
	// Exactly 1 overloaded outcome proves the route retry policy did not retry it.
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);
	assert_eq!(h.pending(), 1);

	// Wake the first held RPC so the test cleans up cleanly.
	h.sync_service(grpc_service(), true);
	let first_resp = tokio::time::timeout(Duration::from_secs(5), first)
		.await
		.expect("first RPC must finish after wake")
		.unwrap();
	let (first_status, _, _, first_trailers) = collect_grpc_response(first_resp).await;
	assert_eq!(first_status, StatusCode::OK);
	assert_eq!(
		first_trailers
			.as_ref()
			.and_then(|t| t.get("grpc-status"))
			.and_then(|v| v.to_str().ok()),
		Some("0")
	);
	assert_eq!(h.outcomes(ActivationOutcome::Dispatched), 1);
	assert_eq!(h.outcomes(ActivationOutcome::Overloaded), 1);
	assert_eq!(h.pending(), 0);
}

/// 3c. Cold gRPC shorter route deadline (`requestTimeout < maxWait`): observes the exact
/// `grpc-status` code produced by current code (`ProxyError::RequestTimeout` -> HTTP 504 ->
/// `http_status_to_grpc_status(504)` -> `Code::Unavailable` = `14`, NOT `4` `DEADLINE_EXCEEDED`),
/// with `outcome="request_deadline"`.
#[tokio::test]
async fn grpc_cold_shorter_route_deadline_observed_status() {
	let srv = GrpcTestServer::start().await;
	let mut h = grpc_harness(
		vec![activation_policy(policy(Duration::from_secs(5), 4))],
		srv.addr,
	);
	h.t
		.attach_route_policy(json!({"timeout": {"requestTimeout": "50ms"}}))
		.await;
	let h2 = h.t.serve_http2(BIND_KEY);

	let resp = send_grpc_request(h2, "/test.Echo/Unary", encode_grpc_frame(b"deadline")).await;
	let (status, headers, body, trailers) = collect_grpc_response(resp).await;
	let grpc_status = extract_grpc_status(&headers, trailers.as_ref());

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);
	// Current code maps ProxyError::RequestTimeout -> StatusCode::GATEWAY_TIMEOUT (504) ->
	// http_status_to_grpc_status(504) -> tonic::Code::Unavailable (14) per gRPC HTTP fallback table,
	// rather than tonic::Code::DeadlineExceeded (4).
	assert_eq!(
		grpc_status.as_ref().map(|(c, _)| c.as_str()),
		Some("14"),
		"expected current mapping HTTP 504 -> grpc-status 14 (UNAVAILABLE), got {grpc_status:?}"
	);
	assert!(body.is_empty());
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_only_outcome(ActivationOutcome::RequestDeadline, 1);
	assert_eq!(srv.calls.load(Ordering::SeqCst), 0);
}

/// 3d. Cold gRPC gateway drain mid-hold: HTTP 200, `grpc-status: 14` (`UNAVAILABLE`),
/// `outcome="draining"`.
#[tokio::test]
async fn grpc_cold_gateway_drain_maps_to_unavailable() {
	let srv = GrpcTestServer::start().await;
	let h = grpc_harness(
		vec![activation_policy(policy(Duration::from_secs(5), 4))],
		srv.addr,
	);
	let (trigger, watcher) = agent_core::drain::new();
	h.inputs().activation.release_on_drain(watcher);
	let h2 = h.t.serve_http2(BIND_KEY);

	let held = tokio::spawn(send_grpc_request(
		h2,
		"/test.Echo/Unary",
		encode_grpc_frame(b"drain-me"),
	));
	h.wait_for_pending(1).await;

	tokio::time::timeout(
		Duration::from_secs(5),
		trigger.start_drain_and_wait(agent_core::drain::DrainMode::Graceful),
	)
	.await
	.expect("activation drain watcher must release drain");

	let resp = tokio::time::timeout(Duration::from_secs(5), held)
		.await
		.expect("drain must release held gRPC request promptly")
		.unwrap();
	let (status, headers, body, trailers) = collect_grpc_response(resp).await;
	let grpc_status = extract_grpc_status(&headers, trailers.as_ref());

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
		Some("application/grpc")
	);
	assert_eq!(grpc_status.as_ref().map(|(c, _)| c.as_str()), Some("14"));
	assert!(body.is_empty());
	assert_eq!((h.pending(), h.active()), (0, 0));
	h.assert_only_outcome(ActivationOutcome::Draining, 1);
	assert_eq!(srv.calls.load(Ordering::SeqCst), 0);
}
