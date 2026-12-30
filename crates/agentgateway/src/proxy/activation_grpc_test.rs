use std::convert::Infallible;

use ::http::header::CONTENT_TYPE;
use ::http::{HeaderMap, Version};
use bytes::Bytes;
use futures::{StreamExt, stream};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use serde_json::json;

use super::*;
use crate::proxy::request_builder::RequestBuilder;
use crate::types::discovery::AppProtocol;

const LONG: Duration = Duration::from_secs(30);

const MESSAGE: &[u8] = b"\0\0\0\0\x05hello";

async fn grpc_upstream() -> (SocketAddr, Gate) {
	let (gate, handle) = Gate::new();
	let router = axum::Router::new().fallback(|req: axum::extract::Request| async move {
		assert_eq!(req.version(), Version::HTTP_2);
		let echo = req.into_body().collect().await.unwrap().to_bytes();
		let trailers = stream::once(async move {
			handle.park().await;
			let status = ("grpc-status".parse().unwrap(), "0".parse().unwrap());
			Frame::trailers(HeaderMap::from_iter([status]))
		});
		let frames = stream::iter([Frame::data(echo)]).chain(trailers);
		let body = StreamBody::new(frames.map(Ok::<_, Infallible>));
		let content_type = [(CONTENT_TYPE, "application/grpc")];
		(content_type, axum::body::Body::new(body))
	});
	(serve_upstream(router).await, gate)
}

fn grpc_service() -> Service {
	Service {
		app_protocols: HashMap::from([(PORT, AppProtocol::Grpc)]),
		..service()
	}
}

fn grpc_harness(policy: Policy, upstream: SocketAddr) -> Harness {
	let mut h = Harness::with_upstream(vec![activation_policy(policy)], upstream);
	h.sync_service(grpc_service(), false);
	h
}

fn spawn_rpc(
	client: &Client<MemoryConnector, Body>,
) -> tokio::task::JoinHandle<crate::http::Response> {
	let request = RequestBuilder::new(Method::POST, "http://checkout/test.Echo/Echo")
		.version(Version::HTTP_2)
		.header(CONTENT_TYPE, "application/grpc")
		.header(::http::header::TE, "trailers")
		.body(Body::from(Bytes::from_static(MESSAGE)))
		.send(client.clone());
	tokio::spawn(async move { request.await.unwrap() })
}

async fn assert_unavailable(rpc: tokio::task::JoinHandle<crate::http::Response>) {
	let resp = tokio::time::timeout(Duration::from_secs(5), rpc)
		.await
		.expect("the RPC must fail before maxWait")
		.unwrap();
	assert_eq!(resp.status(), StatusCode::OK);
	assert_eq!(resp.headers()[CONTENT_TYPE], "application/grpc");
	assert_eq!(resp.headers()["grpc-status"], "14");
	let body = resp.into_body().collect().await.unwrap().to_bytes();
	assert!(body.is_empty());
}

#[tokio::test]
async fn cold_stream_counts_as_active_until_trailers() {
	let (upstream, mut gate) = grpc_upstream().await;
	let mut h = grpc_harness(policy(LONG, 4), upstream);
	let rpc = spawn_rpc(&h.t.serve_http2(BIND_KEY));
	h.wait_for_pending(1).await;
	h.sync_service(grpc_service(), true);

	let mut body = rpc.await.unwrap().into_body();
	let message = body.frame().await.unwrap().unwrap().into_data().unwrap();
	assert_eq!(message, MESSAGE);
	gate.wait_reached("trailers").await;
	assert_eq!((h.pending(), h.active()), (0, 1));

	gate.release_one();
	let rest = body.collect().await.unwrap();
	assert_eq!(rest.trailers().unwrap()["grpc-status"], "0");
	h.wait_for("active release", |h| h.active() == 0).await;
	assert_eq!(h.pending(), 0);
	h.assert_only_outcome(ActivationOutcome::Dispatched, 1);
}

#[rstest::rstest]
#[case::max_wait(Duration::from_millis(50), "30s", ActivationOutcome::MaxWait)]
#[case::route_deadline(LONG, "50ms", ActivationOutcome::RequestDeadline)]
#[case::drain(LONG, "30s", ActivationOutcome::Draining)]
#[tokio::test]
async fn failed_hold_maps_to_unavailable(
	#[case] max_wait: Duration,
	#[case] request_timeout: &str,
	#[case] want: ActivationOutcome,
) {
	let (upstream, mut gate) = grpc_upstream().await;
	let mut h = grpc_harness(policy(max_wait, 4), upstream);
	h.t
		.attach_route_policy(json!({"timeout": {"requestTimeout": request_timeout}}))
		.await;
	let rpc = spawn_rpc(&h.t.serve_http2(BIND_KEY));
	if want == ActivationOutcome::Draining {
		h.wait_for_pending(1).await;
		h.inputs().activation.start_drain();
	}
	assert_unavailable(rpc).await;
	h.assert_only_outcome(want, 1);
	assert_eq!((h.pending(), h.active()), (0, 0));
	assert!(gate.received_nothing());
}

#[tokio::test]
async fn overload_maps_to_unavailable_and_is_not_retried() {
	let (upstream, _gate) = grpc_upstream().await;
	let mut h = grpc_harness(policy(LONG, 1), upstream);
	h.t
		.attach_route_policy(json!({"retry": {"attempts": 2, "codes": [503]}}))
		.await;
	let client = h.t.serve_http2(BIND_KEY);
	let _held = spawn_rpc(&client);
	h.wait_for_pending(1).await;
	assert_unavailable(spawn_rpc(&client)).await;
	h.assert_only_outcome(ActivationOutcome::Overloaded, 1);
	assert_eq!(h.pending(), 1);
}
