use http::{HeaderValue, Method};
use http_body_util::BodyExt;
use serde_json::json;

use super::*;
use crate::http::Body;
use crate::mcp::MCPView;

fn eval(expr: &str) -> Result<serde_json::Value, Error> {
	let exec_serde = full_example_executor();
	let exec = exec_serde.as_executor();
	let exp = Expression::new_strict(expr)?;
	exec
		.eval(&exp)?
		.json()
		.map_err(|e| Error::Variable(format!("{e}")))
}

fn eval_request(expr: &str, req: crate::http::Request) -> Result<Value, Error> {
	let mut cb = ContextBuilder::new();
	let exp = Expression::new_strict(expr)?;
	cb.register_expression(&exp);
	let exec = crate::cel::Executor::new_request(&req);
	Ok(exec.eval(&exp)?.as_static())
}

#[test]
fn custom_functions_eval_and_register_from_config() {
	let config = crate::config::parse_config(
		r#"
config:
  customFunctions: |
    agwCustomHi() { "hi" }
    agwCustomAdd(a, b) { a + b }
    this.agwCustomMix(a, rest...) { this + a + rest[0] + rest[1] }
    agwCustomIsGet() { request.method == "GET" }
    agwCustomNestedIsGet() { agwCustomIsGet() }
    agwCustomFromConfig(name) { "hello " + name }
"#
		.to_string(),
		None,
	);
	if let Err(err) = config {
		assert!(
			err
				.to_string()
				.contains("custom CEL functions must be registered before CEL is used"),
			"unexpected custom function registration error: {err}"
		);
		return;
	}

	assert_eq!(eval("agwCustomHi()").unwrap(), json!("hi"));
	assert_eq!(eval("agwCustomAdd(2, 3)").unwrap(), json!(5));
	assert_eq!(
		eval(r#""a".agwCustomMix("b", "c", "d")"#).unwrap(),
		json!("abcd")
	);

	let exp = Expression::new_strict("agwCustomNestedIsGet()").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::GET)
		.body(Body::empty())
		.unwrap();
	assert!(cb.maybe_snapshot_request(&mut req, false).is_some());

	let exec = Executor::new_request(&req);
	assert_eq!(exec.eval(&exp).unwrap().json().unwrap(), json!(true));

	assert_eq!(
		eval(r#"agwCustomFromConfig("world")"#).unwrap(),
		json!("hello world")
	);

	let err = register_custom_functions("agwCustomTooLate() { true }").unwrap_err();
	assert!(
		err
			.to_string()
			.contains("custom CEL functions must be registered before CEL is used")
	);
}

#[test]
fn test_permissive() {
	let exec_serde = full_example_executor();
	let exec = exec_serde.as_executor();
	let assert_compile_failure = |expr: Expression| {
		assert!(
			exec
				.eval(&expr)
				.expect_err("must be an error")
				.to_string()
				.contains("could not be compiled")
		);
	};
	let (valid, err) = Expression::new_permissive("1 + 1");
	assert!(err.is_none());
	assert_eq!(2, exec.eval(&valid).unwrap().json().unwrap());

	assert_compile_failure(Expression::new_permissive("1 +").0);

	assert_compile_failure(Expression::new_permissive("'").0);

	assert_compile_failure(Expression::new_permissive("\"h").0);

	assert_compile_failure(Expression::new_permissive(r#"" || true || "#).0);
}
#[test]
fn test_eval() {
	let req = crate::http::Request::builder()
		.method(Method::GET)
		.header("x-example", "value")
		.body(Body::empty())
		.unwrap();
	eval_request("request.method", req).unwrap();
}

#[test]
fn expression() {
	let expr = r#"request.method == "GET" && request.headers["x-example"] == "value""#;
	let req = crate::http::Request::builder()
		.method(Method::GET)
		.uri("http://example.com")
		.header("x-example", "value")
		.body(Body::empty())
		.unwrap();
	assert_eq!(Value::Bool(true), eval_request(expr, req).unwrap());
}

#[tokio::test]
async fn log_only_request_body_records_without_buffering() {
	let exp = Expression::new_strict("request.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_log_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com")
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("hello")])))
		.unwrap();
	req.ctx.buffer_limit = Some(crate::http::BufferLimit::new(5));

	cb.maybe_buffer_request_body(&mut req).await.unwrap();

	assert!(req.body().inspection().is_none());
	assert!(req.body().recorded().is_some());

	let snapshot = cb.maybe_snapshot_request(&mut req, false).unwrap();
	let mut body = std::mem::replace(req.body_mut(), Body::empty());
	// Content-Length consumers can stop after the data frame without polling EOF.
	let sent = body.frame().await.unwrap().unwrap().into_data().unwrap();
	assert!(!body.recorded().unwrap().is_complete());
	assert_eq!(sent, bytes::Bytes::from_static(b"hello"));

	let exec = Executor::new_logger(Some(&snapshot), None, None, None, None, None, None);
	assert_eq!(
		helpers::value_as_byte_or_json(exec.eval(&exp).unwrap()).unwrap(),
		bytes::Bytes::from_static(b"hello")
	);
}

#[tokio::test]
async fn request_body_expression_buffers_before_log() {
	let exp = Expression::new_strict("request.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com")
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("hello")])))
		.unwrap();
	req.ctx.buffer_limit = Some(crate::http::BufferLimit::new(5));

	cb.maybe_buffer_request_body(&mut req).await.unwrap();

	assert!(req.body().known_bytes().is_some());
	assert!(req.body().recorded().is_none());
	let exec = Executor::new_request(&req);
	assert_eq!(
		helpers::value_as_byte_or_json(exec.eval(&exp).unwrap()).unwrap(),
		bytes::Bytes::from_static(b"hello")
	);
}

#[tokio::test]
async fn request_body_expression_fails_when_body_exceeds_buffer_limit() {
	let exp = Expression::new_strict("request.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com")
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("hello")])))
		.unwrap();
	req.ctx.buffer_limit = Some(crate::http::BufferLimit::new(4));

	cb.maybe_buffer_request_body(&mut req).await.unwrap();

	assert!(matches!(
		req.body().inspection(),
		Some(crate::http::BodyInspection::Partial(_))
	));
	assert!(Executor::new_request(&req).eval(&exp).is_err());
	let sent = req.into_body().collect().await.unwrap().to_bytes();
	assert_eq!(sent, bytes::Bytes::from_static(b"hello"));
}

#[tokio::test]
async fn request_body_expression_fails_when_body_read_fails() {
	let exp = Expression::new_strict("request.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com")
		.body(Body::from_stream(tokio_stream::iter([
			Ok("hel"),
			Err(std::io::Error::other("body stream broke")),
		])))
		.unwrap();

	let err = cb.maybe_buffer_request_body(&mut req).await.unwrap_err();

	assert!(
		matches!(err, crate::proxy::ProxyError::RequestBodyReadFailed(_)),
		"expected RequestBodyReadFailed, got {err:?}"
	);
	assert_eq!(
		err.as_reason(),
		crate::proxy::ProxyResponseReason::RequestBodyReadFailed
	);
}

#[tokio::test]
async fn request_body_prefix_is_available_when_body_exceeds_buffer_limit() {
	let exp = Expression::new_strict("request.bodyPrefix").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_expression(&exp);
	let mut req = crate::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com")
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("hello")])))
		.unwrap();
	req.ctx.buffer_limit = Some(crate::http::BufferLimit::new(4));

	cb.maybe_buffer_request_body(&mut req).await.unwrap();

	assert_eq!(
		helpers::value_as_byte_or_json(Executor::new_request(&req).eval(&exp).unwrap()).unwrap(),
		bytes::Bytes::from_static(b"hell")
	);
	let sent = req.into_body().collect().await.unwrap().to_bytes();
	assert_eq!(sent, bytes::Bytes::from_static(b"hello"));
}

#[tokio::test]
async fn log_only_response_body_records_without_buffering() {
	let exp = Expression::new_strict("response.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_log_expression(&exp);
	let mut resp = ::http::Response::builder()
		.status(200)
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("world")])))
		.unwrap();

	cb.maybe_buffer_response_body(&mut resp).await;

	assert!(resp.body().inspection().is_none());
	assert!(resp.body().recorded().is_some());

	let snapshot = cb.maybe_snapshot_response(&mut resp).unwrap();
	let body = std::mem::replace(resp.body_mut(), Body::empty());
	let sent = body.collect().await.unwrap().to_bytes();
	assert_eq!(sent, bytes::Bytes::from_static(b"world"));

	let exec = Executor::new_logger(None, Some(&snapshot), None, None, None, None, None);
	assert_eq!(
		helpers::value_as_byte_or_json(exec.eval(&exp).unwrap()).unwrap(),
		bytes::Bytes::from_static(b"world")
	);
}

#[tokio::test]
async fn log_only_response_body_captures_stream_replacing_buffered_body() {
	let exp = Expression::new_strict("response.body").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_log_expression(&exp);
	let mut resp = ::http::Response::new(Body::from("original"));
	cb.maybe_buffer_response_body(&mut resp).await;

	// ext_proc replaces the buffered response with a stream before the log snapshot.
	resp
		.body_mut()
		.replace_content(Body::from("processed").into_boxed().into());
	let snapshot = cb.maybe_snapshot_response(&mut resp).unwrap();
	let sent = resp.into_body().collect().await.unwrap().to_bytes();
	assert_eq!(sent, "processed");

	let exec = Executor::new_logger(None, Some(&snapshot), None, None, None, None, None);
	assert_eq!(
		helpers::value_as_byte_or_json(exec.eval(&exp).unwrap()).unwrap(),
		sent
	);
}

#[tokio::test]
async fn log_only_response_body_prefix_records_up_to_buffer_limit() {
	let exp = Expression::new_strict("response.bodyPrefix").unwrap();
	let mut cb = ContextBuilder::new();
	cb.register_log_expression(&exp);
	let mut resp = ::http::Response::builder()
		.status(200)
		.body(Body::from_stream(tokio_stream::iter([Ok::<
			_,
			std::convert::Infallible,
		>("world")])))
		.unwrap();
	resp
		.extensions_mut()
		.insert(crate::http::BufferLimit::new(4));

	cb.maybe_buffer_response_body(&mut resp).await;

	assert!(resp.body().inspection().is_none());
	let snapshot = cb.maybe_snapshot_response(&mut resp).unwrap();
	let body = std::mem::replace(resp.body_mut(), Body::empty());
	let sent = body.collect().await.unwrap().to_bytes();
	assert_eq!(sent, bytes::Bytes::from_static(b"world"));

	let exec = Executor::new_logger(None, Some(&snapshot), None, None, None, None, None);
	assert_eq!(
		helpers::value_as_byte_or_json(exec.eval(&exp).unwrap()).unwrap(),
		bytes::Bytes::from_static(b"worl")
	);
	assert!(
		exec
			.eval(&Expression::new_strict("response.body").unwrap())
			.is_err()
	);
}

#[test]
fn list_in() {
	let expr = "'san' in source.subjectAltNames";
	assert_eq!(json!(true), eval(expr).unwrap());
	let expr = "'not-san' in source.subjectAltNames";
	assert_eq!(json!(false), eval(expr).unwrap());
}

fn request_with_header_modes() -> crate::http::Request {
	let mut req = crate::http::Request::builder()
		.method(Method::GET)
		.uri("http://example.com")
		.header("single", "z")
		.header("multi", "a,b")
		.body(Body::empty())
		.unwrap();
	req.headers_mut().append("multi", "c".parse().unwrap());
	let mut authorization = HeaderValue::from_static("Bearer token");
	authorization.set_sensitive(true);
	req.headers_mut().insert("authorization", authorization);
	req
}

mod headers {
	use cel::Value;

	use crate::cel::tests::{eval_request, request_with_header_modes};

	#[test]
	fn lookup_default() {
		assert_eq!(
			Value::Bool(true),
			eval_request(
				r#"request.headers.multi == ['a,b', 'c']"#,
				request_with_header_modes()
			)
			.unwrap()
		);
		assert_eq!(
			Value::Bool(true),
			eval_request(
				r#"request.headers.single == 'z'"#,
				request_with_header_modes()
			)
			.unwrap()
		);
	}

	#[test]
	fn redacted() {
		assert_eq!(
			"Bearer token",
			eval_request(
				r#"request.headers.authorization"#,
				request_with_header_modes()
			)
			.unwrap()
			.as_str()
			.unwrap()
			.as_ref()
		);
		assert_eq!(
			"<redacted>",
			eval_request(
				r#"request.headers.redacted().authorization"#,
				request_with_header_modes()
			)
			.unwrap()
			.as_str()
			.unwrap()
			.as_ref()
		);
	}

	#[test]
	fn join() {
		let req = request_with_header_modes();
		assert_eq!(
			Value::Bool(true),
			eval_request(r#"request.headers.join().multi == "a,b,c""#, req).unwrap()
		);
	}

	#[test]
	fn raw() {
		let req = request_with_header_modes();
		assert_eq!(
			Value::Bool(true),
			eval_request(r#"request.headers.raw().multi == ['a,b','c']"#, req,).unwrap()
		);
	}

	#[test]
	fn split() {
		let req = request_with_header_modes();
		assert_eq!(
			Value::Bool(true),
			eval_request(r#"request.headers.split().multi == ['a','b','c']"#, req,).unwrap()
		);
	}

	#[test]
	fn chained() {
		let req = request_with_header_modes();
		assert_eq!(
				Value::Bool(true),
				eval_request(
					r#"size(request.headers.redacted().raw()["authorization"]) == 1 && request.headers.redacted().raw()["authorization"][0] == "<redacted>""#,
					req,
				)
				.unwrap()
			);
	}

	#[test]
	fn extension_functions() {
		let req = request_with_header_modes();
		assert_eq!(
			serde_json::json!({"single": "z"}),
			eval_request(r#"request.headers.filterKeys(k, k == "single")"#, req,)
				.unwrap()
				.json()
				.unwrap()
		);
	}

	#[test]
	fn last_mode_wins() {
		let req = request_with_header_modes();
		assert_eq!(
				Value::Bool(true),
				eval_request(
					r#"request.headers.raw().join().multi == "a,b,c" && request.headers.join().split().multi == ['a','b','c']"#,
					req,
				)
				.unwrap()
			);
	}

	#[test]
	fn cookie() {
		let req = || {
			crate::http::Request::builder()
				.method(http::Method::GET)
				.uri("http://example.com")
				.header("cookie", "session=abc; theme=light")
				.header("cookie", "session=def")
				.body(crate::http::Body::empty())
				.unwrap()
		};
		assert_eq!(
			"abc",
			eval_request(r#"request.headers.cookie("session")"#, req())
				.unwrap()
				.as_str()
				.unwrap()
				.as_ref()
		);
		assert_eq!(
			"light",
			eval_request(r#"request.headers.cookie("theme")"#, req())
				.unwrap()
				.as_str()
				.unwrap()
				.as_ref()
		);
	}

	#[test]
	fn optimized_lookup_matches_unoptimized() {
		let req = || {
			let mut req = request_with_header_modes();
			let h = req.headers_mut();
			h.insert(
				"utf8",
				http::HeaderValue::from_bytes("café".as_bytes()).unwrap(),
			);
			h.insert("invalid", http::HeaderValue::from_bytes(b"\xff").unwrap());
			h.append("mixed", http::HeaderValue::from_static("ok"));
			h.append("mixed", http::HeaderValue::from_bytes(b"\xff").unwrap());
			h.insert("empty", http::HeaderValue::from_static(""));
			req
		};
		for name in [
			"single",
			"SINGLE",
			"multi",
			"authorization",
			"utf8",
			"invalid",
			"mixed",
			"empty",
			"missing",
		] {
			let expr = format!(r#"request.headers["{name}"]"#);
			let optimized = crate::cel::Expression::new_strict(&expr).unwrap();
			assert!(
				matches!(
					optimized.ast().expr,
					cel::common::ast::Expr::Optimized { .. }
				),
				"{expr} was not optimized"
			);
			let unoptimized = crate::cel::Expression::new_unoptimized(&expr).unwrap();
			let r1 = req();
			let r2 = req();
			let a = crate::cel::Executor::new_request(&r1)
				.eval(&optimized)
				.map(|v| v.as_static());
			let b = crate::cel::Executor::new_request(&r2)
				.eval(&unoptimized)
				.map(|v| v.as_static());
			assert_eq!(a.ok(), b.ok(), "optimizations changed behavior ({expr})");
		}
	}

	#[test]
	fn non_utf8_values() {
		let req = || {
			let mut req = crate::http::Request::new(crate::http::Body::empty());
			for (name, value) in [
				("bad", b"\xff".as_slice()),
				("bad-last", b"1"),
				("bad-last", b"\xff"),
				("bad-first", b"\xff"),
				("bad-first", b"1"),
				("cookie", b"=x; junk; a=\xff; session=abc"),
				("cookie", b"theme=light"),
			] {
				req.headers_mut().append(
					http::HeaderName::from_static(name),
					http::HeaderValue::from_bytes(value).unwrap(),
				);
			}
			req
		};
		for expr in [
			r#""bad" in request.headers"#,
			r#""bad-last" in request.headers"#,
			r#""bad-first" in request.headers"#,
			"request.headers.bad == '\u{fffd}'",
			"request.headers['bad-last'] == ['1', '\u{fffd}']",
			"request.headers['bad-first'] == ['\u{fffd}', '1']",
			"request.headers.join()['bad-last'] == '1,\u{fffd}'",
			"request.headers.raw().bad == ['\u{fffd}']",
			"request.headers.split()['bad-first'] == ['\u{fffd}', '1']",
			r#"!request.headers.all(k, k != "bad")"#,
			"request.headers.filterKeys(k, k != 'cookie') == {'bad': '\u{fffd}', 'bad-last': ['1', '\u{fffd}'], 'bad-first': ['\u{fffd}', '1']}",
			"request.headers.cookie('a') == '\u{fffd}'",
			r#"request.headers.cookie("session") == "abc""#,
			r#"request.headers.cookie("theme") == "light""#,
		] {
			assert_eq!(
				Value::Bool(true),
				eval_request(expr, req()).unwrap(),
				"{expr}"
			);
		}
		let err = eval_request(r#"request.headers.cookie("junk")"#, req()).unwrap_err();
		assert!(err.to_string().contains("No such key: junk"));
	}

	#[test]
	fn cookie_missing() {
		let req = crate::http::Request::builder()
			.method(http::Method::GET)
			.uri("http://example.com")
			.header("cookie", "session=abc")
			.body(crate::http::Body::empty())
			.unwrap();
		let err = eval_request(r#"request.headers.cookie("theme")"#, req).unwrap_err();
		assert!(err.to_string().contains("No such key: theme"));
	}
}

#[test]
fn api_key_secret_is_redacted_by_default() {
	assert_eq!(json!("<redacted>"), eval("apiKey.key").unwrap());
	assert_eq!(
		json!("test-api-key-id"),
		eval("apiKey.key.unredacted()").unwrap()
	);
}

#[test]
fn jwt_token_is_redacted_by_default() {
	assert_eq!(json!("<redacted>"), eval("jwt.rawToken").unwrap());
	assert_eq!(
		json!("fake.jwt.token"),
		eval("jwt.rawToken.unredacted()").unwrap()
	);
}

#[test]
fn recurse_jwt_claims() {
	let mut req = crate::http::Request::builder()
		.method(Method::GET)
		.uri("http://example.com")
		.body(Body::empty())
		.unwrap();
	let claims = json!({"sub": "user", "act": {"sub": "agent-a", "act": {"sub": "agent-b"}}});
	req.ctx.jwt = Some(Box::new(crate::http::jwt::Claims {
		inner: claims.as_object().unwrap().clone(),
		jwt: secrecy::SecretString::new("fake.jwt.token".into()),
	}));
	assert_eq!(
		json!(["user", "agent-a", "agent-b"]),
		eval_request(r#"jwt.recurse("act").map(a, a.sub)"#, req)
			.unwrap()
			.json()
			.unwrap()
	);
}

mod query_accessors {
	use cel::Value;
	use http::Method;

	use crate::cel::tests::eval_request;
	use crate::http::Body;

	fn request() -> crate::http::Request {
		crate::http::Request::builder()
			.method(Method::GET)
			.uri("http://example.com/api/test?foo=bar&foo=baz&zap=zip")
			.body(Body::empty())
			.unwrap()
	}

	#[test]
	fn path_stays_string_compatible() {
		assert_eq!(
			Value::Bool(true),
			eval_request(r#"request.path == "/api/test""#, request()).unwrap()
		);
	}

	#[test]
	fn query_reads_from_path_and_uri() {
		assert_eq!(
			Value::Bool(true),
			eval_request(
				r#"request.pathAndQuery.query("foo") == ["bar", "baz"] && request.uri.query("zap") == ["zip"]"#,
				request()
			)
			.unwrap()
		);
	}

	#[test]
	fn missing_query_is_no_such_key() {
		let err = eval_request(r#"request.pathAndQuery.query("missing")"#, request()).unwrap_err();
		assert!(err.to_string().contains("No such key: missing"), "{err}");
	}

	#[test]
	fn add_and_set_query_return_new_values() {
		assert_eq!(
			Value::Bool(true),
			eval_request(
				r#"request.pathAndQuery == "/api/test?foo=bar&foo=baz&zap=zip" &&
request.pathAndQuery.addQuery("foo", "qux") == "/api/test?foo=bar&foo=baz&zap=zip&foo=qux" &&
request.pathAndQuery.setQuery("foo", "qux") == "/api/test?zap=zip&foo=qux" &&
request.uri.setQuery("foo", "qux") == "http://example.com/api/test?zap=zip&foo=qux""#,
				request()
			)
			.unwrap()
		);
	}
}

#[test]
fn map() {
	let expr = r#"request.headers.map(v, v)"#;
	let v = eval(expr).unwrap();
	let v = v.as_array().unwrap();
	assert!(v.contains(&json!("user-agent")), "{v:?}");
}

#[test]
fn test_struct() {
	let expr = r#"foo{}"#;
	eval(expr).expect_err("expected an error");
}

#[test]
fn map_filter_dynamic_bool() {
	let expr = r#"[1, 2].map(x, llm.streaming, x + 1)"#;
	assert_eq!(json!([]), eval(expr).unwrap());
}

#[test]
fn dynamic_bool_in_logical_ops() {
	assert_eq!(json!(false), eval(r#"false || llm.streaming"#).unwrap());
	assert_eq!(json!(false), eval(r#"true && llm.streaming"#).unwrap());
}

#[test]
fn dynamic_index_key() {
	let expr = r#"{"bar": 1}[request.headers["foo"]]"#;
	assert_eq!(json!(1), eval(expr).unwrap());
}

#[test]
fn has_on_dynamic_map() {
	assert_eq!(json!(true), eval(r#"has(request.headers.foo)"#).unwrap());
}

#[test]
fn unset_values() {
	let req = || {
		crate::http::Request::builder()
			.method(Method::GET)
			.uri("http://example.com")
			.header("x-example", "value")
			.body(Body::empty())
			.unwrap()
	};
	assert_eq!(Value::Null, eval_request("jwt", req()).unwrap());
	assert_eq!(
		Value::Bool(true),
		eval_request("jwt == null", req()).unwrap()
	);
	// This is just invalid syntax
	assert!(eval_request("has(jwt)", req()).is_err());
	assert_eq!(
		Value::Bool(false),
		eval_request("has(jwt.sub)", req()).unwrap()
	);
}

#[test]
fn log_guardrails_binding() {
	let entries = vec![crate::cel::GuardrailInfo {
		phase: "request".into(),
		guard: "bedrockGuardrails".into(),
		action: crate::telemetry::metrics::GuardrailAction::Reject,
		detail: crate::cel::GuardDetail {
			guardrail_id: Some("gr-1".into()),
			guardrail_version: Some("3".into()),
			action_reason: Some("Guardrail blocked.".into()),
			assessments: vec![serde_json::json!({
				"sensitiveInformationPolicy": {
					"piiEntities": [{"type": "EMAIL", "action": "BLOCKED", "detected": true}]
				}
			})],
		},
	}];
	let exec = Executor::new_logger(None, None, None, None, Some(&entries), None, None);

	let exp = Expression::new_strict(
		r#"guardrails.size() == 1
			&& guardrails[0].action == "reject"
			&& guardrails[0].guardrailId == "gr-1"
			&& guardrails[0].assessments[0].sensitiveInformationPolicy.piiEntities[0].type == "EMAIL""#,
	)
	.unwrap();
	assert!(exec.eval_bool(&exp));
}

#[test]
fn mcp_view() {
	let exec_serde = full_example_executor();
	let info = exec_serde.mcp.as_ref().unwrap();
	assert_eq!(
		MCPView::new(info).materialize().json().unwrap(),
		info.materialize().json().unwrap()
	);

	let payload = json!({"name": "get_weather", "arguments": {"city": "SF"}});
	let mut exec = exec_serde.as_executor();
	exec.mcp = Some(MCPView {
		info,
		params: Some(&payload),
		result: None,
	});
	let mut expected = info.materialize().json().unwrap();
	expected["params"] = payload.clone();
	assert_eq!(
		exec.mcp.as_ref().unwrap().materialize().json().unwrap(),
		expected
	);
	let exp = Expression::new_strict(r#"[mcp.tool.name, mcp.params.arguments.city]"#).unwrap();
	assert_eq!(
		exec.eval(&exp).unwrap().json().unwrap(),
		json!(["get_weather", "SF"])
	);
}
