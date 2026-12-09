use agentgateway::test_helpers::extauthmock;
use agentgateway::test_helpers::extprocmock::{ExtProcMock, ReplaceRequestBody};

use crate::common::prelude::*;

#[tokio::test]
async fn request_redirect_without_backend() {
	let mut bind = setup_proxy_test("{}").unwrap().with_bind(simple_bind());
	bind
		.attach_route(json!({
			"matches": [{"path": {"pathPrefix": "/redirect"}}],
			"policies": {
				"requestRedirect": {
					"scheme": "https",
					"status": 301,
				},
			},
		}))
		.await;

	let io = bind.serve_http(BIND_KEY);
	let res = send_request(io, Method::GET, "http://lo/redirect").await;
	assert_eq!(res.status(), StatusCode::MOVED_PERMANENTLY);
	assert_eq!(res.hdr("location"), "https://lo/redirect");
}

#[tokio::test]
async fn response_policy_short_circuit() {
	let (_mock, mut bind, io) = basic_setup().await;
	bind
		.attach_route(json!({
			"policies": {
				"extAuthz": {
					// Dummy host that should fail
					"host": "127.0.0.1:1",
				},
				"responseHeaderModifier": {
					"add": {
						"x-filter": "x-filter-val"
					},
				},
				"transformations": {
					"response": {
						"add": {
							"x-xfm": "'x-xfm-val'",
						},
					},
				},
			},
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), 403);
	// Each type of response modifier should NOT run since the ext_authz short-circuits the req
	assert_eq!(res.hdr("x-filter"), "");
	assert_eq!(res.hdr("x-xfm"), "");
	assert_eq!(read_body!(res).as_ref(), b"authorization failed");
}

#[tokio::test]
async fn header_manipulation() {
	let (mock, mut bind, _io) = basic_setup().await;
	bind
		.attach_route(json!({
			"policies": {
				"requestHeaderModifier": {
					"add": {
						"x-route-req": "route-req",
					},
				},
				"responseHeaderModifier": {
					"add": {
						"x-route-resp": "route-resp",
					},
				},
			},
			"backends": [{
				"host": mock.address().to_string(),
				"policies": {
					"requestHeaderModifier": {
						"add": {
							"x-backend-req": "backend-req",
						},
					},
					"responseHeaderModifier": {
						"add": {
							"x-backend-resp": "backend-resp",
						},
					},
					"transformations": {
						"request": {
							"set": {
								"x-backend-xfm-req": "'backend-xfm-req'",
							},
						},
						"response": {
							"add": {
								"x-backend-xfm-resp": "'backend-xfm-resp'",
							},
						},
					},
				},
			}],
		}))
		.await;
	let io = bind.serve_http(BIND_KEY);

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), 200);
	assert_eq!(res.hdr("x-route-resp"), "route-resp");
	assert_eq!(res.hdr("x-backend-resp"), "backend-resp");
	assert_eq!(res.hdr("x-backend-xfm-resp"), "backend-xfm-resp");
	let body = read_body(res.into_body()).await;
	assert_eq!(
		body.headers.get("x-route-req").unwrap().as_bytes(),
		b"route-req"
	);
	assert_eq!(
		body.headers.get("x-backend-req").unwrap().as_bytes(),
		b"backend-req"
	);
	assert_eq!(
		body.headers.get("x-backend-xfm-req").unwrap().as_bytes(),
		b"backend-xfm-req"
	);
}

#[tokio::test]
async fn gateway_ext_authz_response_headers_are_preserved() {
	struct AddResponseHeader;

	#[async_trait::async_trait]
	impl extauthmock::Handler for AddResponseHeader {
		async fn check(
			&mut self,
			_request: &agentgateway::http::ext_authz::proto::CheckRequest,
		) -> Result<agentgateway::http::ext_authz::proto::CheckResponse, tonic::Status> {
			use agentgateway::http::ext_authz::proto::check_response::HttpResponse;
			use agentgateway::http::ext_authz::proto::{HeaderValue, HeaderValueOption, OkHttpResponse};

			extauthmock::allow_response(Some(HttpResponse::OkResponse(OkHttpResponse {
				headers: vec![],
				headers_to_remove: vec![],
				response_headers_to_add: vec![HeaderValueOption {
					header: Some(HeaderValue {
						key: "x-gateway-authz-response".to_string(),
						value: "allowed".to_string(),
						raw_value: vec![],
					}),
					append: Some(false),
					append_action: 0,
				}],
				query_parameters_to_set: vec![],
				query_parameters_to_remove: vec![],
				..Default::default()
			})))
		}
	}

	let (mock, mut bind, io) = basic_setup().await;
	let authz = extauthmock::ExtAuthMock::new(|| AddResponseHeader)
		.spawn()
		.await;
	bind
		.attach_gateway_policy(json!({
			"extAuthz": {
				"host": authz.address,
			},
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), 200);
	assert_eq!(res.hdr("x-gateway-authz-response"), "allowed");
	assert_eq!(read_body(res.into_body()).await.method, Method::GET);
	drop(mock);
}

#[tokio::test]
async fn gateway_http_ext_authz_caches_unauthorized_response() {
	let (_mock, mut bind, io) = basic_setup().await;
	let authz = MockServer::start().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let calls_clone = calls.clone();
	Mock::given(wiremock::matchers::any())
		.respond_with(move |_req: &wiremock::Request| {
			let call = calls_clone.fetch_add(1, Ordering::SeqCst) + 1;
			ResponseTemplate::new(StatusCode::UNAUTHORIZED.as_u16())
				.set_body_string(format!("authz-denied-{call}"))
		})
		.mount(&authz)
		.await;

	bind
		.attach_gateway_policy(json!({
			"extAuthz": {
				"host": authz.address().to_string(),
				"protocol": {"http": {}},
				"cache": {
					"key": ["request.path"],
					"ttl": "60s",
				},
			},
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(
		read_body_raw(res.into_body()).await.as_ref(),
		b"authz-denied-1"
	);

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(
		read_body_raw(res.into_body()).await.as_ref(),
		b"authz-denied-1"
	);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn gateway_http_ext_authz_does_not_cache_server_error_response() {
	let (_mock, mut bind, io) = basic_setup().await;
	let authz = MockServer::start().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let calls_clone = calls.clone();
	Mock::given(wiremock::matchers::any())
		.respond_with(move |_req: &wiremock::Request| {
			let call = calls_clone.fetch_add(1, Ordering::SeqCst) + 1;
			ResponseTemplate::new(StatusCode::INTERNAL_SERVER_ERROR.as_u16())
				.set_body_string(format!("authz-error-{call}"))
		})
		.mount(&authz)
		.await;

	bind
		.attach_gateway_policy(json!({
			"extAuthz": {
				"host": authz.address().to_string(),
				"protocol": {"http": {}},
				"cache": {
					"key": ["request.path"],
					"ttl": "60s",
				},
			},
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
	assert_eq!(
		read_body_raw(res.into_body()).await.as_ref(),
		b"authz-error-1"
	);

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
	assert_eq!(
		read_body_raw(res.into_body()).await.as_ref(),
		b"authz-error-2"
	);
	assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn gateway_http_ext_authz_body_expression_sets_auth_request_body() {
	let (_mock, mut bind, io) = basic_setup().await;
	let authz = MockServer::start().await;
	Mock::given(wiremock::matchers::any())
		.respond_with(move |req: &wiremock::Request| {
			ResponseTemplate::new(StatusCode::OK.as_u16()).insert_header(
				"x-authz-body",
				String::from_utf8(req.body.clone()).expect("authz request body is utf8"),
			)
		})
		.mount(&authz)
		.await;

	bind
		.attach_gateway_policy(json!({
			"extAuthz": {
				"host": authz.address().to_string(),
				"protocol": {
					"http": {
						"body": r#"{"path": request.path, "method": request.method}"#,
						"includeResponseHeaders": ["x-authz-body"],
					},
				},
			},
		}))
		.await;

	let res = send_request_body(io.clone(), Method::POST, "http://lo/p", b"original").await;
	assert_eq!(res.status(), StatusCode::OK);
	let body = read_body(res.into_body()).await;
	let authz_body: serde_json::Value =
		serde_json::from_slice(body.headers.get("x-authz-body").unwrap().as_bytes()).unwrap();
	assert_eq!(
		authz_body,
		json!({
			"path": "/p",
			"method": "POST",
		})
	);
	assert_eq!(body.body.as_ref(), b"original");
}

#[tokio::test]
async fn gateway_transformation_response_headers_are_applied() {
	let (_mock, mut bind, io) = basic_setup().await;
	bind
		.attach_gateway_policy(json!({
			"transformations": {
				"request": {
					"set": {
						"x-gateway-xfm-req": "'gateway-request'",
					},
				},
				"response": {
					"add": {
						"x-gateway-xfm-resp": "'gateway-response'",
					},
				},
			},
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), 200);
	assert_eq!(res.hdr("x-gateway-xfm-resp"), "gateway-response");
	let body = read_body(res.into_body()).await;
	assert_eq!(
		body.headers.get("x-gateway-xfm-req").unwrap().as_bytes(),
		b"gateway-request"
	);
}

#[tokio::test]
async fn request_body_transformations_observe_latest_body() {
	let (mock, mut bind, _io) = basic_setup().await;
	bind
		.attach_gateway_policy(json!({
			"transformations": {
				"request": {
					// Register and populate the buffered request body at the earliest phase.
					"body": "json(request.body)",
				},
			},
		}))
		.await;
	bind
		.attach_route(json!({
			"policies": {
				"transformations": {
					"request": {
						"body": r#"{"value": "middle"}"#,
					},
				},
			},
			"backends": [{
				"host": mock.address().to_string(),
				"policies": {
					"transformations": {
						"request": {
							"set": {"x-observed-value": "json(request.body).value"},
						},
					},
				},
			}],
		}))
		.await;

	let io = bind.serve_http(BIND_KEY);
	let res = send_request_body(io, Method::POST, "http://lo/p", br#"{"value":"early"}"#).await;
	assert_eq!(res.status(), StatusCode::OK);
	let body = read_body(res.into_body()).await;
	assert_eq!(body.headers.get("x-observed-value").unwrap(), "middle");
	assert_eq!(body.body.as_ref(), br#"{"value":"middle"}"#);
}

#[tokio::test]
async fn ext_proc_body_replacement_refreshes_buffered_body() {
	let (mock, mut bind, _io) = basic_setup().await;
	let ext_proc = ExtProcMock::new(|| ReplaceRequestBody(bytes::Bytes::from_static(b"middle")))
		.spawn()
		.await;
	bind
		.attach_gateway_policy(json!({
			"transformations": {"request": {"body": "request.body"}},
		}))
		.await;
	bind
		.attach_route(json!({
			"policies": {
				"extProc": {
					"host": ext_proc.address,
					"processingOptions": {
						"requestBodyMode": "buffered",
						"responseBodyMode": "none",
					},
				},
			},
			"backends": [{
				"host": mock.address().to_string(),
				"policies": {"transformations": {"request": {
					"set": {"x-observed-body": "string(request.body)"},
				}}},
			}],
		}))
		.await;

	let res = send_request_body(
		bind.serve_http(BIND_KEY),
		Method::POST,
		"http://lo/p",
		b"early",
	)
	.await;
	let body = read_body(res.into_body()).await;
	assert_eq!(body.headers.get("x-observed-body").unwrap(), "middle");
	assert_eq!(body.body.as_ref(), b"middle");
}

#[tokio::test]
async fn body_transformations_preserve_logging_at_every_level() {
	for level in ["gateway", "route", "backend"] {
		for direction in ["request", "response"] {
			let mock = simple_mock().await;
			let mut bind = setup_proxy_test(
				r#"{"config":{"logging":{"fields":{"add":{"request_body":"string(request.body)","response_body":"string(response.body)"}}}}}"#,
			)
			.unwrap()
			.with_bind(simple_bind());
			let transformed = format!("{level}-{direction}");
			let policy = json!({
				"transformations": {(direction): {"body": format!("'{transformed}'")}},
			});
			match level {
				"gateway" => {
					bind.attach_gateway_policy(policy).await;
					bind
						.attach_route(json!({
							"backends": [{"host": mock.address().to_string()}],
						}))
						.await;
				},
				"route" => {
					bind
						.attach_route(json!({
							"policies": policy,
							"backends": [{"host": mock.address().to_string()}],
						}))
						.await
				},
				"backend" => {
					bind
						.attach_route(json!({
							"backends": [{
								"host": mock.address().to_string(),
								"policies": policy,
							}],
						}))
						.await
				},
				_ => unreachable!(),
			}

			let path = format!("/body-transform-{level}-{direction}");
			let url = format!("http://lo{path}");
			let response =
				send_request_body(bind.serve_http(BIND_KEY), Method::POST, &url, b"original").await;
			if direction == "request" {
				assert_eq!(
					read_body(response.into_body()).await.body.as_ref(),
					transformed.as_bytes()
				);
			} else {
				assert_eq!(
					read_body_raw(response.into_body()).await.as_ref(),
					transformed.as_bytes()
				);
			}
			let log = agent_core::telemetry::testing::eventually_find(&[
				("scope", "request"),
				("http.path", &path),
			])
			.await
			.unwrap();
			let log_field = format!("{direction}_body");
			assert!(
				log
					.get(&log_field)
					.is_some_and(serde_json::Value::is_string)
			);
		}
	}
}

#[tokio::test]
async fn response_transformation_can_read_gateway_error() {
	let (_mock, mut bind, _io) = basic_setup().await;
	bind
		.attach_route(json!({
			"policies": {
				"transformations": {
					"response": {
						"set": {
							"x-error-reason": "proxy.error.reason",
							"x-error-message": "proxy.error.message",
						},
					},
				},
			},
			"backends": [{"host": "127.0.0.1:1"}],
		}))
		.await;
	let io = bind.serve_http(BIND_KEY);

	let res = send_request(io, Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(res.hdr("x-error-reason"), "UpstreamFailure");
	assert!(
		res
			.hdr("x-error-message")
			.starts_with("upstream call failed:")
	);
	// Operators can explicitly expose diagnostics through CEL, but the default body stays safe.
	assert_eq!(read_body!(res).as_ref(), b"connection refused");
}

#[tokio::test]
async fn inline_backend_policies() {
	let (mock, mut bind, io) = basic_setup().await;
	bind
		.attach_backend(json!({
			"name": "backend1",
			"host": mock.address(),
			"policies": {
				"requestHeaderModifier": {
					"add": {
						"x-backend-req": "backend-req",
					}
				},
				"responseHeaderModifier": {
					"add": {
						"x-backend-resp": "backend-resp",
					}
				}
			}
		}))
		.await;
	bind
		.attach_route(json!({
			"policies": {
				"requestHeaderModifier": {
					"add": {
						"x-route-req": "route-req",
					},
				},
				"responseHeaderModifier": {
					"add": {
						"x-route-resp": "route-resp",
					},
				},
			},
			"backends": [{
				"backend": "/backend1",
				"policies": {
					"requestHeaderModifier": {
						"add": {
							"x-backend-route-req": "backend-route-req",
						},
					},
					"responseHeaderModifier": {
						"add": {
							"x-backend-route-resp": "backend-route-resp",
						},
					},
				},
			}],
		}))
		.await;

	let res = send_request(io.clone(), Method::GET, "http://lo/p").await;
	assert_eq!(res.status(), 200);
	// We should get the route rule, and the inline backend rule. The Backend rule takes precedence
	// over the HTTPRoute.backendRef.filters though, so that one is ignored (no deep merging, either).
	assert_eq!(res.hdr("x-route-resp"), "route-resp");
	assert_eq!(res.hdr("x-backend-route-resp"), "backend-route-resp");
	assert_eq!(res.hdr("x-backend-resp"), "");
	let body = read_body(res.into_body()).await;
	assert_eq!(
		body.headers.get("x-route-req").unwrap().as_bytes(),
		b"route-req"
	);
	assert!(body.headers.get("x-backend-req").is_none(),);
	assert_eq!(
		body.headers.get("x-backend-route-req").unwrap().as_bytes(),
		b"backend-route-req"
	);
}

#[tokio::test]
async fn request_body_routing_reports_client_abort_as_downstream_disconnect() {
	let mock = simple_mock().await;
	let (gw, stats_port) = body_routing_gateway(&mock).await;

	let res = gw
		.send_request_json("http://localhost/", json!({"model": "model-a"}))
		.await;
	assert_eq!(res.status(), StatusCode::OK);

	let mut client = TcpStream::connect(("127.0.0.1", gw.port())).await.unwrap();
	client
		.write_all(
			b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{\"model\":\"mo",
		)
		.await
		.unwrap();
	drop(client);

	assert_downstream_disconnect_recorded(stats_port).await;
	assert_eq!(mock.received_requests().await.unwrap().len(), 1);

	gw.shutdown().await;
}

#[tokio::test]
async fn request_body_routing_reports_h2_stream_reset_as_downstream_disconnect() {
	let mock = simple_mock().await;
	let (gw, stats_port) = body_routing_gateway(&mock).await;
	let mut client = h2_client(gw.port()).await;

	let (_res, mut aborted) = client.send_request(h2_post(), false).unwrap();
	aborted
		.send_data(bytes::Bytes::from_static(b"{\"model\":\"mo"), false)
		.unwrap();
	aborted.send_reset(h2::Reason::CANCEL);
	assert_downstream_disconnect_recorded(stats_port).await;
	assert!(mock.received_requests().await.unwrap().is_empty());

	// Aborting one stream leaves the connection usable for others.
	let mut client = client.ready().await.unwrap();
	let (res, mut send) = client.send_request(h2_post(), false).unwrap();
	send
		.send_data(bytes::Bytes::from_static(MODEL_A_BODY), true)
		.unwrap();
	assert_eq!(res.await.unwrap().status(), StatusCode::OK);
	assert_eq!(mock.received_requests().await.unwrap().len(), 1);

	gw.shutdown().await;
}

#[tokio::test]
async fn request_body_routing_routes_h2_body_ended_cleanly() {
	let mock = simple_mock().await;
	let (gw, stats_port) = body_routing_gateway(&mock).await;
	let mut client = h2_client(gw.port()).await;

	// END_STREAM on the last data frame.
	let (res, mut send) = client.send_request(h2_post(), false).unwrap();
	send
		.send_data(bytes::Bytes::from_static(MODEL_A_BODY), true)
		.unwrap();
	assert_eq!(res.await.unwrap().status(), StatusCode::OK);

	// END_STREAM on a separate empty data frame.
	let mut client = client.ready().await.unwrap();
	let (res, mut send) = client.send_request(h2_post(), false).unwrap();
	send
		.send_data(bytes::Bytes::from_static(MODEL_A_BODY), false)
		.unwrap();
	send.send_data(bytes::Bytes::new(), true).unwrap();
	assert_eq!(res.await.unwrap().status(), StatusCode::OK);

	assert_eq!(mock.received_requests().await.unwrap().len(), 2);
	let metrics = scrape_metrics(stats_port).await;
	assert!(
		!metrics.contains("reason=\"DownstreamDisconnect\""),
		"cleanly ended request was recorded as a downstream disconnect:\n{metrics}"
	);

	gw.shutdown().await;
}

const MODEL_A_BODY: &[u8] = b"{\"model\":\"model-a\"}";

// Routes on a header that a listener transformation sets from the request body.
async fn body_routing_gateway(mock: &MockServer) -> (crate::common::gateway::AgentGateway, u16) {
	let stats_port = TcpListener::bind("127.0.0.1:0")
		.await
		.unwrap()
		.local_addr()
		.unwrap()
		.port();
	let config = format!(
		r#"config:
  statsAddr: 127.0.0.1:{stats_port}
binds:
- port: $PORT
  listeners:
  - name: default
    protocol: HTTP
    policies:
      transformations:
        request:
          set:
            x-model: 'json(request.body).model'
    routes:
    - name: model-a
      matches:
      - headers:
        - name: x-model
          value:
            exact: model-a
      backends:
      - host: {}
"#,
		mock.address()
	);
	let gw = crate::common::gateway::AgentGateway::new(config)
		.await
		.unwrap();
	(gw, stats_port)
}

async fn h2_client(port: u16) -> h2::client::SendRequest<bytes::Bytes> {
	let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
	let (client, conn) = h2::client::handshake(tcp).await.unwrap();
	tokio::spawn(conn);
	client.ready().await.unwrap()
}

fn h2_post() -> http::Request<()> {
	http::Request::post("http://localhost/")
		.header(header::CONTENT_TYPE, "application/json")
		.body(())
		.unwrap()
}

async fn assert_downstream_disconnect_recorded(stats_port: u16) {
	let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
	let metrics = loop {
		let metrics = scrape_metrics(stats_port).await;
		if metrics
			.lines()
			.any(|l| l.contains("status=\"400\"") && l.contains("reason=\"DownstreamDisconnect\""))
		{
			break metrics;
		}
		assert!(
			tokio::time::Instant::now() < deadline,
			"aborted request was not recorded as a 400 downstream disconnect:\n{metrics}"
		);
		tokio::time::sleep(Duration::from_millis(50)).await;
	};
	assert!(
		!metrics.contains("reason=\"NotFound\""),
		"aborted request was recorded as route not found:\n{metrics}"
	);
}

async fn scrape_metrics(port: u16) -> String {
	let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
	stream
		.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut body = String::new();
	stream.read_to_string(&mut body).await.unwrap();
	body
}
