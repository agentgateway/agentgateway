use bytes::Bytes;
use http::Method;
use serde_json::json;

use super::*;
use crate::http::Body;

#[tokio::test]
async fn policy_snapshots_ignore_recording_but_logs_use_completed_output() {
	use http_body_util::BodyExt;
	let mut req = ::http::Request::new(Body::from_stream(futures_util::stream::iter([Ok::<
		_,
		std::io::Error,
	>(
		Bytes::from_static(b"hello"),
	)])));
	let _ = req.body_mut().inspect(2).await.unwrap();
	req.body_mut().record(100);
	let snapshot = snapshot_request(&mut req, false);
	while req.body_mut().frame().await.is_some() {}
	let policy = Executor::new_request_snapshot(Some(&snapshot));
	assert!(policy.request.as_ref().unwrap().body.bytes().is_none());
	assert_eq!(
		policy
			.request
			.as_ref()
			.unwrap()
			.body_prefix
			.0
			.prefix_bytes()
			.unwrap(),
		"he"
	);
	let logger = Executor::new_logger(Some(&snapshot), None, None, None, None, None, None);
	assert_eq!(
		logger.request.as_ref().unwrap().body.bytes().unwrap(),
		"hello"
	);
	assert_eq!(
		logger
			.request
			.as_ref()
			.unwrap()
			.body_prefix
			.0
			.prefix_bytes()
			.unwrap(),
		"hello"
	);
}

/// Helper to build a test request with various fields populated
fn build_test_request() -> crate::http::Request {
	let mut req = ::http::Request::builder()
		.method(Method::POST)
		.uri("http://example.com/api/test")
		.header("x-custom-header", "test-value")
		.header("content-type", "application/json")
		.body(Body::from(r#"{"key": "value"}"#))
		.unwrap();

	// Add JWT claims
	let claims = jwt::Claims {
		inner: serde_json::Map::from_iter(vec![
			("sub".to_string(), json!("user123")),
			("iss".to_string(), json!("agentgateway.dev")),
			("exp".to_string(), json!(1900650294)),
		]),
		jwt: secrecy::SecretString::new("fake.jwt.token".into()),
	};
	req.extensions_mut().insert(claims);

	// Add source context
	let source = SourceContext {
		address: "127.0.0.1".parse().unwrap(),
		port: 54321,
		raw_address: "127.0.0.1".parse().unwrap(),
		raw_port: 54321,
		tls_info: None,
		tls_handshake: None,
		unverified_workload: None,
		connect_headers: http::HeaderMap::new(),
	};
	req.extensions_mut().insert(source);

	// Add backend context
	let backend = BackendContext {
		name: "test-backend".into(),
		endpoint: Some("example.com:443".into()),
		backend_type: BackendType::Service,
		protocol: BackendProtocol::http,
	};
	req.extensions_mut().insert(backend);
	req.extensions_mut().insert(ProxyContext {
		error: None,
		bind: Some("bind".into()),
		gateway: Some(ProxyGatewayContext {
			namespace: "default".into(),
			name: "gateway".into(),
		}),
		listener: Some(ProxyListenerContext {
			name: "http".into(),
		}),
		route: Some(ProxyRouteContext {
			namespace: "default".into(),
			name: "route".into(),
			kind: Some("HTTPRoute".into()),
			rule: Some("rule".into()),
		}),
		request_processing_duration: None,
		upstream_duration: None,
		response_processing_duration: None,
	});
	req.extensions_mut().insert(RequestTime(
		chrono::DateTime::parse_from_rfc3339("2000-01-01T12:00:00Z").unwrap(),
	));

	// Add LLM context
	let llm = LLMContext {
		streaming: false,
		request_model: "gpt-4".into(),
		original_model: "gpt-4".into(),
		response_model: Some("gpt-4-turbo".into()),
		response_id: Some("chatcmpl-123".into()),
		finish_reasons: Some(vec!["stop".into()]),
		provider: "openai".into(),
		input_tokens: Some(100),
		provider_input_tokens: Some(100),
		input_image_tokens: None,
		input_text_tokens: None,
		input_audio_tokens: None,
		audio_seconds: None,
		output_tokens: Some(50),
		output_image_tokens: None,
		output_text_tokens: None,
		output_audio_tokens: None,
		total_tokens: Some(150),
		provider_total_tokens: Some(150),
		service_tier: None,
		first_token: None,
		inter_chunk_latencies: crate::llm::TokenGapSummary::default(),
		time_to_first_token: Some(chrono::Duration::milliseconds(123).into()),
		time_per_output_token: Some(chrono::Duration::milliseconds(7).into()),
		count_tokens: None,
		reasoning_tokens: None,
		cache_creation_input_tokens: None,
		cached_input_tokens: None,
		prompt: None,
		completion: Some(vec!["Hello world".to_string()]),
		tool_calls: None,
		params: llm::LLMRequestParams::default(),
		cost: None,
		cost_rates: None,
		cost_status: None,
		model: None,
	};
	req.extensions_mut().insert(llm);

	req
}

fn llm_context_with_usage(
	cache_convention: llm::CacheTokenConvention,
	request_input_tokens: Option<u64>,
	response: llm::LLMResponse,
) -> LLMContext {
	let request = llm::LLMRequest {
		input_tokens: request_input_tokens,
		input_format: llm::InputFormat::Completions,
		cache_convention,
		request_model: "model".into(),
		provider: "provider".into(),
		..Default::default()
	};
	LLMContext::from_llm_info(llm::LLMInfo::new(request, response), None)
}

#[test]
fn test_snapshot_matches_ref() {
	let mut req = build_test_request();
	let snapshot = snapshot_request(&mut req, true);
	let req = build_test_request();
	let snapshot_exec = Executor::new_logger(
		Some(&snapshot),
		None,
		snapshot.llm.as_ref(),
		None,
		None,
		None,
		None,
	);
	let ref_executor = Executor::new_request(&req);

	assert_eq!(exec_to_json(&ref_executor), exec_to_json(&snapshot_exec));
}

#[test]
fn token_counts_normalize_provider_cache_conventions() {
	let response = llm::LLMResponse {
		input_tokens: Some(100),
		output_tokens: Some(20),
		total_tokens: Some(120),
		cached_input_tokens: Some(40),
		cache_creation_input_tokens: Some(10),
		..Default::default()
	};
	let inclusive = llm_context_with_usage(
		llm::CacheTokenConvention::InputIncludesCache,
		None,
		response,
	);
	assert_eq!(inclusive.input_tokens, Some(100));
	assert_eq!(inclusive.provider_input_tokens, Some(100));
	assert_eq!(inclusive.cached_input_tokens, Some(40));
	assert_eq!(inclusive.cache_creation_input_tokens, Some(10));
	assert_eq!(inclusive.total_tokens, Some(120));
	assert_eq!(inclusive.provider_total_tokens, Some(120));

	let response = llm::LLMResponse {
		input_tokens: Some(50),
		output_tokens: Some(20),
		total_tokens: Some(70),
		cached_input_tokens: Some(40),
		cache_creation_input_tokens: Some(10),
		..Default::default()
	};
	let exclusive = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		None,
		response,
	);
	assert_eq!(exclusive.input_tokens, Some(100));
	assert_eq!(exclusive.provider_input_tokens, Some(50));
	assert_eq!(exclusive.cached_input_tokens, Some(40));
	assert_eq!(exclusive.cache_creation_input_tokens, Some(10));
	assert_eq!(exclusive.total_tokens, Some(120));
	assert_eq!(exclusive.provider_total_tokens, Some(70));
}

#[test]
fn token_counts_handle_missing_usage_and_overflow() {
	let no_cache_counts = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		None,
		llm::LLMResponse {
			input_tokens: Some(50),
			output_tokens: Some(20),
			..Default::default()
		},
	);
	assert_eq!(no_cache_counts.input_tokens, Some(50));
	assert_eq!(no_cache_counts.total_tokens, Some(70));

	// The request-side tokenizer count already covers the complete prompt. Do not add response
	// cache details when the provider did not report its own input count.
	let request_fallback = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		Some(100),
		llm::LLMResponse {
			output_tokens: Some(20),
			cached_input_tokens: Some(40),
			cache_creation_input_tokens: Some(10),
			..Default::default()
		},
	);
	assert_eq!(request_fallback.input_tokens, Some(100));
	assert_eq!(request_fallback.provider_input_tokens, None);
	assert_eq!(request_fallback.total_tokens, Some(120));
	assert_eq!(request_fallback.provider_total_tokens, None);

	let missing_input = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		None,
		llm::LLMResponse {
			cached_input_tokens: Some(40),
			cache_creation_input_tokens: Some(10),
			..Default::default()
		},
	);
	assert_eq!(missing_input.input_tokens, None);
	assert_eq!(missing_input.total_tokens, None);

	// A provider total is still useful when the individual input/output counts are missing.
	let provider_total_fallback = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		None,
		llm::LLMResponse {
			total_tokens: Some(70),
			cached_input_tokens: Some(40),
			cache_creation_input_tokens: Some(10),
			..Default::default()
		},
	);
	assert_eq!(provider_total_fallback.total_tokens, Some(120));
	assert_eq!(provider_total_fallback.provider_total_tokens, Some(70));

	let saturated = llm_context_with_usage(
		llm::CacheTokenConvention::InputExcludesCache,
		None,
		llm::LLMResponse {
			input_tokens: Some(u64::MAX - 5),
			output_tokens: Some(10),
			cached_input_tokens: Some(10),
			cache_creation_input_tokens: Some(10),
			..Default::default()
		},
	);
	assert_eq!(saturated.input_tokens, Some(u64::MAX));
	assert_eq!(saturated.total_tokens, Some(u64::MAX));
}

#[test]
fn normalized_and_provider_token_counts_are_exposed_to_cel() {
	let req = build_test_request();
	let executor = Executor::new_request(&req);
	let expr = Expression::new_strict(
		"llm.inputTokens == uint(100) && \
		 llm.providerInputTokens == uint(100) && \
		 llm.totalTokens == uint(150) && \
		 llm.providerTotalTokens == uint(150)",
	)
	.unwrap();

	assert!(executor.eval_bool(&expr));
}

#[test]
fn test_request_start_time_is_native_timestamp() {
	let req = build_test_request();
	let executor = Executor::new_request(&req);
	let expr = Expression::new_strict("request.startTime.getFullYear() == 2000").unwrap();

	assert!(executor.eval_bool(&expr));
}

#[test]
fn llm_cost_is_exposed_to_cel_as_floats() {
	use std::str::FromStr;
	let dec = |s: &str| rust_decimal::Decimal::from_str(s).unwrap();

	let mut req = build_test_request();
	// The exact Decimal breakdown is projected to f64 lazily, per field, on CEL access.
	req.extensions_mut().get_mut::<LLMContext>().unwrap().cost = Some(llm::catalog::Breakdown {
		input: dec("0.5"),
		output: dec("0.025"),
		cache_read: dec("0"),
		cache_write: dec("0"),
		cache_write_1h: dec("0"),
		cache_write_12h: dec("0.01"),
		reasoning: dec("0"),
		input_audio: dec("0"),
		output_audio: dec("0"),
		pages: dec("0.02"),
		audio_duration: dec("0"),
	});
	// Cost per page
	req
		.extensions_mut()
		.get_mut::<LLMContext>()
		.unwrap()
		.cost_rates = Some(llm::catalog::CostRates {
		input: Some(3.0),
		per_page: Some(0.005),
		cache_write_details: llm::catalog::CacheWriteRates {
			ttl_12h: Some(2.5),
			..Default::default()
		},
		..Default::default()
	});
	let executor = Executor::new_request(&req);

	assert!(executor.eval_bool(&Expression::new_strict("llm.cost.total == 0.555").unwrap()));
	assert!(executor.eval_bool(&Expression::new_strict("llm.cost.input == 0.5").unwrap()));
	assert!(executor.eval_bool(&Expression::new_strict("llm.cost.pages == 0.02").unwrap()));
	assert!(executor.eval_bool(&Expression::new_strict("llm.cost.cacheRead == 0.0").unwrap()));
	assert!(
		executor
			.eval_bool(&Expression::new_strict("llm.cost.cacheWriteDetails['12h'] == 0.01").unwrap())
	);
	assert!(
		executor
			.eval_bool(&Expression::new_strict("llm.costRates.cacheWriteDetails['12h'] == 2.5").unwrap())
	);
	assert!(executor.eval_bool(&Expression::new_strict("llm.costRates.input == 3.0").unwrap()));
	assert!(executor.eval_bool(&Expression::new_strict("llm.costRates.perPage == 0.005").unwrap()));
}

#[test]
fn llm_cost_status_is_exposed_to_cel() {
	let mut req = build_test_request();
	assert!(
		Executor::new_request(&req).eval_bool(&Expression::new_strict("!has(llm.costStatus)").unwrap())
	);
	req
		.extensions_mut()
		.get_mut::<LLMContext>()
		.unwrap()
		.cost_status = Some(llm::catalog::CostLookupStatus::NoCatalog);
	let executor = Executor::new_request(&req);

	assert!(executor.eval_bool(&Expression::new_strict("llm.costStatus == \"noCatalog\"").unwrap()));
}

#[test]
fn test_route_metadata_context() {
	let req = build_test_request();
	let executor = Executor::new_request(&req);
	let expr = Expression::new_strict(
		"proxy.bind == 'bind' && \
		 proxy.gateway.namespace == 'default' && \
		 proxy.gateway.name == 'gateway' && \
		 proxy.listener.name == 'http' && \
		 proxy.route.namespace == 'default' && \
		 proxy.route.name == 'route' && \
		 proxy.route.kind == 'HTTPRoute' && \
		 proxy.route.rule == 'rule'",
	)
	.unwrap();

	assert!(executor.eval_bool(&expr));
}

#[test]
fn test_proxy_timing_is_native_duration() {
	let proxy = ProxyContext {
		error: None,
		bind: None,
		gateway: None,
		listener: None,
		route: None,
		request_processing_duration: Some(chrono::Duration::milliseconds(12).into()),
		upstream_duration: Some(chrono::Duration::milliseconds(675).into()),
		response_processing_duration: Some(chrono::Duration::milliseconds(6).into()),
	};
	let executor = Executor::new_logger(None, None, None, None, None, None, Some(&proxy));
	let expr = Expression::new_strict(
		"proxy.requestProcessingDuration == duration('12ms') && \
		 proxy.upstreamDuration == duration('675ms') && \
		 proxy.responseProcessingDuration == duration('6ms')",
	)
	.unwrap();

	assert!(executor.eval_bool(&expr));
}

#[test]
fn test_executor_snapshot_round_trip() {
	let mut req = build_test_request();
	let req_snapshot = snapshot_request(&mut req, true);

	// Create executor from snapshot
	let executor1 = Executor::new_logger(Some(&req_snapshot), None, None, None, None, None, None);

	// Serialize to JSON
	let json = exec_to_json(&executor1);

	// Deserialize into ExecutorSerde
	let exec_snapshot: ExecutorSerde =
		serde_json::from_value(json.clone()).expect("failed to deserialize ExecutorSerde");

	// Build executor from ExecutorSerde
	let executor2 = exec_snapshot.as_executor();

	// Serialize again
	let json2 = exec_to_json(&executor2);

	// They should be identical
	assert_eq!(json, json2, "Round-trip serialization mismatch");
}

#[test]
fn test_executor_round_trip() {
	let exec = full_example_executor();
	let executor1 = exec.as_executor();

	// Serialize to JSON
	let json = exec_to_json(&executor1);
	assert_json_field_coverage(
		&serde_json::to_value(&exec).expect("failed to serialize ExecutorSerde"),
		&json,
		"$",
	);

	// Deserialize into ExecutorSerde
	let exec_snapshot: ExecutorSerde =
		serde_json::from_value(json.clone()).expect("failed to deserialize ExecutorSerde");

	// Build executor from ExecutorSerde
	let executor2 = exec_snapshot.as_executor();

	// Serialize again
	let json2 = exec_to_json(&executor2);

	// They should be identical
	assert_eq!(json, json2, "Round-trip serialization mismatch");
}

fn assert_json_field_coverage(
	expected: &serde_json::Value,
	actual: &serde_json::Value,
	path: &str,
) {
	let (Some(expected), Some(actual)) = (expected.as_object(), actual.as_object()) else {
		return;
	};
	for (key, expected_value) in expected {
		let child_path = format!("{path}.{key}");
		let actual_value = actual
			.get(key)
			.unwrap_or_else(|| panic!("variables() missing populated field {child_path}"));
		assert_json_field_coverage(expected_value, actual_value, &child_path);
	}
}

#[test]
fn test_executor_serde_complete() {
	let exec = full_example_executor();
	let json1 = serde_json::to_value(&exec).expect("failed to serialize executor2");

	// Build executor from ExecutorSerde
	let executor2 = exec.as_executor();

	let json3 = exec_to_json(&executor2);
	assert_eq!(json1, json3, "Round-trip serialization mismatch");
}

#[test]
fn test_env() {
	let exec = full_example_executor();
	let executor = exec.as_executor();
	let expr = Expression::new_strict(
		"env.podName == 'pod-1' && env.namespace == 'ns-1' && env.gateway == 'gw-1'",
	)
	.unwrap();

	assert!(executor.eval_bool(&expr));
}

fn exec_to_json(exec: &Executor) -> serde_json::Value {
	let expr = Expression::new_strict("variables()").expect("failed to compile");
	let cel_value = exec.eval(&expr).expect("failed to evaluate");
	cel_value.json().expect("failed to convert to JSON")
}

#[test]
fn test_executor_snapshot_json_to_cel() {
	// Create a JSON representation manually
	let json = json!({
		"request": {
			"method": "GET",
			"uri": "http://example.com/test",
			"path": "/test",
			"host": "example.com",
			"scheme": "http",
			"version": "HTTP/1.1",
			"headers": {
				"x-test": "value"
			}
		},
		"source": {
			"address": "10.0.0.1",
			"port": 12345
		},
		"backend": {
			"name": "my-backend",
			"endpoint": "example.com:443",
			"type": "service",
			"protocol": "http"
		},
		"proxy": {
			"bind": "bind",
			"gateway": {
				"namespace": "default",
				"name": "gateway"
			},
			"listener": {
				"name": "http"
			},
			"route": {
				"namespace": "default",
				"name": "route",
				"kind": "HTTPRoute",
				"rule": "rule"
			},
			"requestProcessingDuration": "12ms",
			"upstreamDuration": "675ms",
			"responseProcessingDuration": "6ms"
		},
		"jwt": {
			"sub": "test-user",
			"role": "admin"
		},
	});

	// Deserialize into ExecutorSerde
	let snapshot: ExecutorSerde =
		serde_json::from_value(json.clone()).expect("failed to deserialize");

	// Build executor
	let executor = snapshot.as_executor();

	// Evaluate variables()
	let expr = Expression::new_strict("variables()").expect("failed to compile");
	let cel_value = executor.eval(&expr).expect("failed to evaluate");
	let cel_json = cel_value.json().expect("failed to convert to JSON");

	// Verify key fields match
	assert_eq!(cel_json["request"]["method"], "GET");
	assert_eq!(cel_json["request"]["path"], "/test");
	assert_eq!(cel_json["source"]["address"], "10.0.0.1");
	assert_eq!(cel_json["backend"]["name"], "my-backend");
	assert_eq!(cel_json["backend"]["endpoint"], "example.com:443");
	assert_eq!(cel_json["proxy"]["listener"]["name"], "http");
	assert_eq!(cel_json["proxy"]["route"]["rule"], "rule");
	assert_eq!(cel_json["jwt"]["sub"], "test-user");
	assert_eq!(cel_json["proxy"]["requestProcessingDuration"], "0.012s");
	assert_eq!(cel_json["proxy"]["upstreamDuration"], "0.675s");
	assert_eq!(cel_json["proxy"]["responseProcessingDuration"], "0.006s");

	let expr = Expression::new_strict(
		"proxy.requestProcessingDuration == duration('12ms') && \
		 proxy.upstreamDuration == duration('675ms') && \
		 proxy.responseProcessingDuration == duration('6ms')",
	)
	.expect("failed to compile");
	assert!(executor.eval_bool(&expr));
}

#[test]
fn test_executor_minimal_json() {
	// Create a JSON representation manually
	let json = json!({
		"request": {
		},
		"response": {
		},
		"source": {
		},
		"backend": {
		},
		"jwt": {
		}
	});

	// Deserialize into ExecutorSerde
	let _: ExecutorSerde = serde_json::from_value(json.clone()).expect("failed to deserialize");
}
#[test]
fn test_buffered_body_serialization() {
	let body_data = b"Hello, World!";
	let buffered_body = BufferedBody::complete(Bytes::from_static(body_data));

	// Serialize
	let json = serde_json::to_value(&buffered_body).expect("failed to serialize");

	// Should be base64 encoded
	assert!(json.is_string());
	let _encoded = json.as_str().unwrap();

	// Deserialize
	let deserialized: BufferedBody = serde_json::from_value(json).expect("failed to deserialize");

	// Should match original
	assert_eq!(buffered_body.bytes(), deserialized.bytes());
}

#[test]
fn test_extension_or_direct_serialization() {
	// Test Direct with Some
	let value = SourceContext {
		address: "192.168.1.1".parse().unwrap(),
		port: 8080,
		raw_address: "192.168.1.1".parse().unwrap(),
		raw_port: 8080,
		tls_info: None,
		tls_handshake: None,
		unverified_workload: None,
		connect_headers: http::HeaderMap::new(),
	};
	let ext_or_direct: ExtensionOrDirect<SourceContext> = ExtensionOrDirect::Direct(Some(&value));
	let json = serde_json::to_value(&ext_or_direct).expect("failed to serialize");
	assert_eq!(json["address"], "192.168.1.1");
	assert_eq!(json["port"], 8080);
	assert_eq!(json["rawAddress"], "192.168.1.1");
	assert_eq!(json["rawPort"], 8080);

	// Test Direct with None
	let ext_or_direct_none: ExtensionOrDirect<SourceContext> = ExtensionOrDirect::Direct(None);
	let json_none = serde_json::to_value(&ext_or_direct_none).expect("failed to serialize");
	assert!(json_none.is_null());
}

#[test]
fn test_source_connect_headers() {
	// Populated map: `source.connectHeaders["x-custom-header"]` resolves to the value,
	// and multi-value headers are preserved (HeaderMap fidelity).
	let mut headers = http::HeaderMap::new();
	headers.insert(
		http::HeaderName::from_static("x-custom-header"),
		http::HeaderValue::from_static("custom-value"),
	);
	headers.append(
		http::HeaderName::from_static("x-multi"),
		http::HeaderValue::from_static("a"),
	);
	headers.append(
		http::HeaderName::from_static("x-multi"),
		http::HeaderValue::from_static("b"),
	);
	let src = SourceContext {
		address: "10.0.0.1".parse().unwrap(),
		port: 12345,
		raw_address: "10.0.0.1".parse().unwrap(),
		raw_port: 12345,
		tls_info: None,
		tls_handshake: None,
		unverified_workload: None,
		connect_headers: headers,
	};
	let exec = ExecutorSerde {
		source: Some(src),
		..Default::default()
	};
	let executor = exec.as_executor();
	let expr = Expression::new_strict(
		r#"source.connectHeaders["x-custom-header"] == "custom-value" && source.connectHeaders.raw()["x-multi"] == ["a", "b"]"#,
	)
	.expect("failed to compile");
	assert!(executor.eval_bool(&expr));

	// Empty map when unset: indexing a missing key yields a no-such-key error.
	let src_empty = SourceContext {
		address: "10.0.0.1".parse().unwrap(),
		port: 12345,
		raw_address: "10.0.0.1".parse().unwrap(),
		raw_port: 12345,
		tls_info: None,
		tls_handshake: None,
		unverified_workload: None,
		connect_headers: http::HeaderMap::new(),
	};
	let exec_empty = ExecutorSerde {
		source: Some(src_empty),
		..Default::default()
	};
	let executor_empty = exec_empty.as_executor();
	let missing = Expression::new_strict(r#"source.connectHeaders["x-custom-header"]"#)
		.expect("failed to compile");
	assert!(
		executor_empty.eval(&missing).is_err(),
		"indexing an empty connectHeaders map should error"
	);
}

#[test]
fn test_source_connect_headers_sensitive_redacted_in_debug() {
	// Sensitive-marked connect headers (as done at capture for authorization/cookie
	// etc.) must not leak their value via SourceContext's Debug, which is what
	// `DebugExtensions` prints into debug logs.
	let mut headers = http::HeaderMap::new();
	let mut secret = http::HeaderValue::from_static("Bearer super-secret-token");
	secret.set_sensitive(true);
	headers.insert(http::header::AUTHORIZATION, secret);
	headers.insert(
		http::HeaderName::from_static("x-custom-header"),
		http::HeaderValue::from_static("custom-value"),
	);
	let src = SourceContext {
		address: "10.0.0.1".parse().unwrap(),
		port: 12345,
		raw_address: "10.0.0.1".parse().unwrap(),
		raw_port: 12345,
		tls_info: None,
		tls_handshake: None,
		unverified_workload: None,
		connect_headers: headers,
	};
	let debug = format!("{src:?}");
	assert!(
		!debug.contains("super-secret-token"),
		"sensitive header value leaked in Debug: {debug}"
	);
	assert!(
		debug.contains("custom-value"),
		"non-sensitive header should still be visible in Debug: {debug}"
	);
}

#[derive(Clone, Default)]
struct CapturedCelLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedCelLogs {
	fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
		self.0.lock().unwrap().extend_from_slice(buf);
		Ok(buf.len())
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}

/// Evaluates failing expressions against a request carrying a secret header and
/// returns everything logged at TRACE.
fn cel_error_logs(untraced: bool) -> String {
	const SECRET: &str = "cel-secret-that-must-not-be-logged";
	let mut req = ::http::Request::builder()
		.uri("http://example.com/token")
		.header("x-secret", SECRET)
		.body(Body::empty())
		.unwrap();
	if untraced {
		req
			.extensions_mut()
			.insert(crate::proxy::dtrace::UntracedRequest);
	}
	let logs = CapturedCelLogs::default();
	let writer = logs.clone();
	let subscriber = tracing_subscriber::fmt()
		.with_ansi(false)
		.without_time()
		.with_max_level(tracing::Level::TRACE)
		.with_writer(move || writer.clone())
		.finish();
	tracing::subscriber::with_default(subscriber, || {
		// Other tests run in parallel with other subscribers. Recompute the callsite
		// interest cache so the "cel" TRACE events are enabled for this subscriber.
		tracing::callsite::rebuild_interest_cache();
		let exec = Executor::new_request(&req);
		// eval error path: the error names the evaluated operand.
		let failing = Expression::new_strict(r#"request.headers["x-secret"] + 1"#).unwrap();
		assert!(exec.eval(&failing).is_err());
		// eval_bool conversion path: the non-bool value is in the message.
		let not_bool = Expression::new_strict(r#"request.headers["x-secret"]"#).unwrap();
		assert!(!exec.eval_bool(&not_bool));
	});
	let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
	if untraced {
		assert!(!text.contains(SECRET), "{text}");
	}
	text
}

#[test]
fn untraced_eval_errors_do_not_log_values() {
	// Traced requests keep the TRACE error logs (proves the expressions log values).
	// Tests running in parallel can lower tracing's global max level while this
	// thread's subscriber is installed, which drops the events. Retry the positive
	// control a few times; the untraced assertions below never retry.
	let mut traced = cel_error_logs(false);
	for _ in 0..20 {
		if traced.contains("failed to evaluate expression")
			&& traced.contains("failed to convert expression result to bool")
		{
			break;
		}
		std::thread::sleep(std::time::Duration::from_millis(10));
		traced = cel_error_logs(false);
	}
	assert!(traced.contains("failed to evaluate expression"), "{traced}");
	assert!(
		traced.contains("failed to convert expression result to bool"),
		"{traced}"
	);
	// Untraced requests (credential calls) log nothing from these paths.
	let untraced = cel_error_logs(true);
	assert!(
		!untraced.contains("failed to evaluate expression"),
		"{untraced}"
	);
	assert!(
		!untraced.contains("failed to convert expression result to bool"),
		"{untraced}"
	);
}
