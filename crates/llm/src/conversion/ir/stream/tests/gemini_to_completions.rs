//! Native Gemini provider replies, served to Chat Completions clients.

use agent_core::strng;

use super::*;

#[rstest]
#[case::at_limit(1024)]
#[case::over_limit(1025)]
fn bounds_chunk_ids_and_models(#[case] len: usize) {
	let id = "r".repeat(len);
	let model = "m".repeat(len);
	let chunk = json!({
		"responseId": id,
		"modelVersion": model,
		"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}}]
	});
	let output = run(vec![event(&chunk), event(&chunk)]);
	let chunks = chunks(&output);
	assert_eq!(chunks.len(), 2);
	assert_eq!(chunks[0]["id"], chunks[1]["id"]);
	assert_eq!(chunks[0]["model"], chunks[1]["model"]);
	for (field, value) in [("id", id), ("model", model)] {
		let label = chunks[0][field].as_str().unwrap();
		assert!(label.len() <= 1024);
		if len == 1024 {
			assert_eq!(label, value);
		}
	}
}

#[test]
fn bounds_batch_size_and_preserves_part_order() {
	let parts: Vec<_> = (0..1000).map(|i| json!({"text": i.to_string()})).collect();
	let output = run(vec![together(vec![
		content(&json!(parts), None),
		finish("last"),
	])]);
	assert!(
		output
			.frame_sizes
			.iter()
			.all(|&size| size < MAX_BATCH_BYTES + 1024),
		"{:?}",
		output.frame_sizes
	);
	let sent = &output.after[0];
	assert_eq!(sent.len(), 1001);
	for (i, chunk) in sent[..1000].iter().enumerate() {
		assert_eq!(chunk["choices"][0]["delta"]["content"], i.to_string());
	}
	assert_eq!(sent[1000]["choices"][0]["delta"]["content"], "last");
	assert_eq!(output.at_end[0]["choices"][0]["finish_reason"], "stop");
	assert_eq!(gaps(&output.telemetry), 1000);
}

#[rstest]
#[case::at_limit(4096)]
#[case::over_limit(4097)]
fn bounds_logged_provider_fields(#[case] len: usize) {
	let value = "a".repeat(len);
	let output = run(vec![event(&json!({
		"responseId": value, "modelVersion": value,
		"usageMetadata": {"serviceTier": value},
		"candidates": [{"finishReason": value}]
	}))]);
	let log = output.telemetry;
	for field in [
		log.response_id.unwrap(),
		log.provider_model.unwrap(),
		log.service_tier.unwrap(),
		log.finish_reasons.unwrap().remove(0),
	] {
		if len == 4096 {
			assert_eq!(field.as_str(), value);
		} else {
			assert!(field.len() <= 4096, "logged {} bytes", field.len());
		}
	}
}

#[test]
fn streams_thoughts_text_and_signed_calls_in_order() {
	let output = run(vec![event(&json!({
		"responseId": "r1",
		"modelVersion": "gemini-2.5-flash",
		"candidates": [{"content": {"role": "model", "parts": [
			{"text": "a", "thought": true},
			{"text": "b"},
			{"text": "c", "thought": true},
			{"text": "d", "thoughtSignature": "text-sig"},
			{"functionCall": {"name": "get_weather", "args": {"city": "Lima"}}, "thoughtSignature": "sig0"},
			{"functionCall": {"id": "fc_2", "name": "get_time", "args": {}}, "thoughtSignature": "sig1"},
			{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}
		]}, "finishReason": "STOP"}],
		"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7,
			"trafficType": "ON_DEMAND"}
	}))]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![
				r#"role, reasoning_content "a""#,
				r#"content "b""#,
				r#"reasoning_content "c""#,
				r#"content "d""#,
				r#"call 0 id=call_r1_0__thought__sig0 name=get_weather arguments={"city":"Lima"}"#,
				"call 1 id=fc_2__thought__sig1 name=get_time arguments={}",
			],
			vec!["finish tool_calls, usage 5+2=7", DONE],
		]
	);
	let first = output.sent()[0];
	assert_eq!(first["id"], "r1");
	assert_eq!(first["model"], "gemini-2.5-flash");
	assert_eq!(first["service_tier"], "default");
	assert_eq!(output.error, None);
	assert_eq!(
		json!(output.dropped),
		json!({"unread": [
			"candidates[0].content.parts[3].thoughtSignature",
			"candidates[0].content.parts[6]",
		]})
	);
}

#[test]
fn sends_latest_usage_once_at_eof() {
	let output = run(vec![
		event(
			&json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}}],
			"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 1, "totalTokenCount": 6}}),
		),
		content(&json!([{"text": "!"}]), Some("STOP")),
		event(
			&json!({"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2,
			"thoughtsTokenCount": 1, "cachedContentTokenCount": 3, "totalTokenCount": 9}}),
		),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, content "hi""#],
			vec![r#"content "!""#],
			vec![],
			vec!["finish stop, usage 5+3=9", DONE],
		]
	);
	let last = output.at_end[0].clone();
	assert_eq!(
		last["usage"],
		json!({"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 9,
			"completion_tokens_details": {"reasoning_tokens": 1},
			"prompt_tokens_details": {"cached_tokens": 3}, "cache_read_input_tokens": 3})
	);

	let telemetry = &output.telemetry;
	assert_eq!(telemetry.input_tokens, Some(5));
	assert_eq!(telemetry.output_tokens, Some(3));
	assert_eq!(telemetry.total_tokens, Some(9));
	assert_eq!(telemetry.reasoning_tokens, Some(1));
	assert_eq!(telemetry.cached_input_tokens, Some(3));
}

#[test]
fn skips_empty_and_metadata_only_chunks() {
	let output = run(vec![
		finish("a"),
		event(&json!({"candidates": [{"content": {"role": "model", "parts": []}}]})),
		event(&json!({"candidates": [{"content": {"role": "model", "parts": [{"text": ""}]}}]})),
		event(&json!({"candidates": [{"content": {"role": "model",
			"parts": [{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}]}}]})),
		event(&json!({"modelVersion": "gemini-2.5-pro", "responseId": "r9"})),
		usage(1, 1, 2),
	]);
	assert!(output.after[1..].iter().all(Vec::is_empty));
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		["finish stop, usage 1+1=2", DONE]
	);
}

#[test]
fn uses_first_response_id_and_logs_latest() {
	let output = run(vec![
		text("a"),
		event(
			&json!({"responseId": "r2", "candidates": [{"content": {"role": "model",
			"parts": [{"functionCall": {"name": "f", "args": {}}}]}}]}),
		),
	]);
	for chunk in chunks(&output) {
		assert_eq!(chunk["id"], "r1");
	}
	assert_eq!(
		output.after[1][0]["choices"][0]["delta"]["tool_calls"][0]["id"],
		"call_r1_0"
	);
	assert_eq!(output.telemetry.response_id.as_deref(), Some("r2"));
}

#[test]
fn keeps_fallback_id_when_response_id_arrives_late() {
	let output = run(vec![
		event(&json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}}]})),
		event(
			&json!({"responseId": "r2", "candidates": [{"content": {"role": "model",
			"parts": [{"functionCall": {"name": "f", "args": {}}}]}}]}),
		),
	]);
	let first = output.after[0][0].clone();
	let id = format!("vertex-gemini-{}", first["created"]);
	for chunk in chunks(&output) {
		assert_eq!(chunk["id"], id.as_str());
	}
	assert_eq!(
		output.after[1][0]["choices"][0]["delta"]["tool_calls"][0]["id"],
		format!("call_{id}_0").as_str()
	);
}

#[test]
fn generates_short_distinct_call_ids() {
	let reply_id = "r".repeat(65);
	let output = run(vec![event(&json!({
		"responseId": reply_id,
		"candidates": [{"content": {"role": "model", "parts": [call("a"), call("a")]}}]
	}))]);
	let ids: Vec<&str> = chunks(&output)
		.into_iter()
		.filter_map(|chunk| chunk["choices"][0]["delta"]["tool_calls"][0]["id"].as_str())
		.collect();
	assert_eq!(ids.len(), 2);
	assert_ne!(ids[0], ids[1]);
	for id in ids {
		assert!(id.len() < reply_id.len(), "{id}");
	}
}

#[test]
fn keeps_requested_model_and_logs_first_provider_model() {
	let text_event = |model: Option<&str>| {
		let mut value =
			json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}}]});
		if let Some(model) = model {
			value["modelVersion"] = model.into();
		}
		event(&value)
	};
	let output = run(vec![
		text_event(None),
		text_event(Some("gemini-a")),
		text_event(Some("gemini-b")),
	]);
	let models: Vec<&Value> = chunks(&output)
		.iter()
		.map(|chunk| &chunk["model"])
		.collect();
	assert_eq!(models, ["input-model"; 3]);
	assert_eq!(output.telemetry.provider_model.as_deref(), Some("gemini-a"));
}

#[test]
fn numbers_calls_across_events_and_maps_stop_to_tool_calls() {
	let output = run(vec![
		content(&json!([call("a")]), None),
		content(&json!([call("b"), call("c")]), None),
		event(&json!({"candidates": [{"finishReason": "STOP"}],
			"usageMetadata": {"promptTokenCount": 2, "candidatesTokenCount": 3, "totalTokenCount": 5}})),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, call 0 id=call_r1_0 name=a arguments={"n":"a"}"#],
			vec![
				r#"call 1 id=call_r1_1 name=b arguments={"n":"b"}"#,
				r#"call 2 id=call_r1_2 name=c arguments={"n":"c"}"#,
			],
			vec![],
			vec!["finish tool_calls, usage 2+3=5", DONE],
		]
	);

	let telemetry = telemetry(&output);
	assert_eq!(telemetry["finish_reasons"], json!(["STOP"]));
	assert_eq!(
		telemetry["output_messages"],
		json!([{"role": "assistant", "finish_reason": "tool_calls", "content": [
			{"type": "tool_call", "id": "call_r1_0", "name": "a", "arguments": {"n": "a"}},
			{"type": "tool_call", "id": "call_r1_1", "name": "b", "arguments": {"n": "b"}},
			{"type": "tool_call", "id": "call_r1_2", "name": "c", "arguments": {"n": "c"}},
		]}])
	);
}

#[rstest]
#[case::max_tokens("MAX_TOKENS", "length")]
#[case::safety("SAFETY", "content_filter")]
#[case::malformed_call("MALFORMED_FUNCTION_CALL", "tool_calls")]
#[case::unknown("SOMETHING_NEW", "tool_calls")]
fn maps_finish_reason_after_tool_call(#[case] reason: &str, #[case] expected: &str) {
	let output = run(vec![content(&json!([call("a")]), Some(reason))]);
	assert_eq!(output.at_end[0]["choices"][0]["finish_reason"], expected);
}

#[test]
fn malformed_call_without_tool_output_stops() {
	let output = run(vec![content(&json!([]), Some("MALFORMED_FUNCTION_CALL"))]);
	assert_eq!(output.at_end[0]["choices"][0]["finish_reason"], "stop");
}

#[test]
fn maps_blocked_prompt_to_content_filter() {
	let output = run(vec![event(&json!({
		"promptFeedback": {"blockReason": "SAFETY"},
		"usageMetadata": {"promptTokenCount": 4, "totalTokenCount": 4}
	}))]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec!["role, finish content_filter, usage 4+0=4", DONE]
		]
	);
	assert_eq!(output.telemetry.finish_reasons, None);
}

#[test]
fn keeps_initial_wire_tier_and_logs_latest_tier() {
	let output = run(vec![
		tiered(Some(("trafficType", "ON_DEMAND_PRIORITY"))),
		tiered(Some(("trafficType", "ON_DEMAND_PRIORITY"))),
		tiered(Some(("serviceTier", "standard"))),
		tiered(Some(("serviceTier", "flex"))),
	]);
	for chunk in chunks(&output) {
		assert_eq!(chunk["service_tier"], "priority");
	}
	assert_eq!(
		json!(output.dropped),
		json!({"unread": ["usageMetadata.serviceTier"]})
	);
	assert_eq!(output.telemetry.service_tier.as_deref(), Some("flex"));
}

#[rstest]
#[case::flex("serviceTier", "flex", json!("flex"))]
#[case::on_demand_flex("trafficType", "ON_DEMAND_FLEX", json!("flex"))]
#[case::provisioned("trafficType", "PROVISIONED_THROUGHPUT", json!("scale"))]
#[case::batch("serviceTier", "batch", Value::Null)]
fn maps_initial_service_tier(#[case] key: &str, #[case] tier: &str, #[case] expected: Value) {
	let output = run(vec![tiered(Some((key, tier)))]);
	assert_eq!(output.after[0][0]["service_tier"], expected);
}

#[test]
fn clears_logged_tier_when_latest_usage_omits_it() {
	let output = run(vec![
		tiered(Some(("serviceTier", "priority"))),
		tiered(None),
	]);
	assert_eq!(output.telemetry.service_tier, None);
}

#[test]
fn streams_first_candidate_and_logs_all_finish_reasons() {
	let output = run(vec![event(&json!({"responseId": "r1", "candidates": [
		{"content": {"role": "model", "parts": [{"text": "first"}]}, "finishReason": "STOP"},
		{"content": {"role": "model", "parts": [{"text": "second"}]}, "finishReason": "MAX_TOKENS",
			"index": 1}
	]}))]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![vec![r#"role, content "first""#], vec!["finish stop", DONE]]
	);
	assert_eq!(
		output.telemetry.finish_reasons,
		Some(vec![strng::literal!("STOP"), strng::literal!("MAX_TOKENS")])
	);
	assert_eq!(json!(output.dropped), json!({"unread": ["candidates[1]"]}));
}

#[test]
fn logs_text_after_finish_reason() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![text("a"), text("b"), finish("c"), text("d")]
	});
	assert_eq!(logged["completion"], json!(["abcd"]));
}

#[test]
fn logs_calls_and_usage_after_finish_reason() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			content(&json!([{"text": "a"}, call("f")]), Some("STOP")),
			content(&json!([call("g")]), None),
			usage(1, 2, 3),
		]
	});
	let calls = &logged["output_messages"][0];
	assert_eq!(calls["content"].as_array().unwrap().len(), 2);
	assert_eq!(calls["finish_reason"], "tool_calls");
	assert_eq!(logged["total_tokens"], 3);
}

#[test]
fn logs_partial_text_on_disconnect() {
	let output = run_with(vec![text("a")], LIMIT, LOG_ALL, false);
	assert_eq!(output.telemetry.completion, Some(vec!["a".to_string()]));
}

#[test]
fn omits_text_and_calls_when_logging_is_disabled() {
	let output = run_with(
		vec![content(&json!([{"text": "a"}, call("f")]), Some("STOP"))],
		LIMIT,
		LogContentFields::default(),
		true,
	);
	assert_eq!(output.telemetry.completion, None);
	assert!(output.telemetry.output_messages.is_none());
}

#[test]
fn times_only_chunks_with_model_output() {
	let output = run(vec![
		usage(1, 0, 1),
		text("a"),
		raw("data: {not json\n\n"),
		content(&json!([{"text": "b"}, call("f")]), None),
	]);
	assert!(output.telemetry.first_token.is_some());
	assert_eq!(gaps(&output.telemetry), 2);
	assert_eq!(json!(output.dropped), json!({"unread": ["event"]}));
}

#[test]
fn forwards_output_after_finish_reason_until_eof() {
	let output = run(vec![text("a"), finish("b"), text("c"), usage(1, 2, 3)]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, content "a""#],
			vec![r#"content "b""#],
			vec![r#"content "c""#],
			vec![],
			vec!["finish stop, usage 1+2=3", DONE],
		]
	);
}

#[test]
fn rejects_eof_without_finish_reason() {
	let output = run(vec![text("a")]);
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		[r#"error "server_error": "Stream ended before the reply finished""#]
	);
	assert_eq!(output.error, None);
}

#[test]
fn ignores_done_before_finish() {
	let output = run(vec![text("a"), raw("data: [DONE]\n\n"), finish("b")]);
	assert_eq!(output.after[1], Vec::<Value>::new());
	assert_eq!(output.after[2][0]["choices"][0]["delta"]["content"], "b");
	assert_eq!(output.at_end.last(), Some(&json!(DONE)));
}

#[test]
fn accepts_unterminated_done_after_finish() {
	let output = run(vec![finish("a"), raw("data: [DONE]")]);
	assert_eq!(output.at_end.last(), Some(&json!(DONE)));
	assert_eq!(output.error, None);
}

#[test]
fn sends_done_after_initial_rate_limit_error() {
	let output = run(vec![rate_limit_error()]);
	assert_eq!(
		output.after[0],
		[
			json!({"error": {"message": "slow down", "type": "rate_limit_error", "param": null,
				"code": "rate_limit_exceeded"}}),
			json!(DONE)
		]
	);
	assert_eq!(output.at_end, Vec::<Value>::new());
	assert_eq!(output.error, None);
}

#[test]
fn omits_done_after_midstream_error() {
	let output = run(vec![text("a"), rate_limit_error(), text("b")]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, content "a""#],
			vec![r#"error "rate_limit_error": "slow down""#],
			vec![],
			vec![],
		]
	);
	assert_eq!(output.error, None);
}

#[test]
fn rejects_oversized_event() {
	let output = run_with(vec![text("a"), text(&"x".repeat(512))], 256, LOG_ALL, true);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, content "a""#],
			vec![r#"error "server_error": "SSE event exceeds the size limit""#],
			vec![],
		]
	);
	assert_eq!(output.error, None);
}

#[rstest]
#[case::partial_json(text("a"), r#"data: {"candidates""#)]
#[case::missing_blank_line(
	text("a"),
	r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"b"}]}}]}"#
)]
#[case::after_finish(finish("a"), r#"data: {"candidates""#)]
fn rejects_truncated_event_at_eof(#[case] first: Piece, #[case] last: &str) {
	let output = run(vec![first, raw(last)]);
	assert_eq!(
		output.at_end,
		[
			json!({"error": {"message": "Stream ended inside an event", "type": "server_error",
				"param": null, "code": null}})
		],
		"{last}"
	);
	assert_eq!(output.error, None);
}

#[test]
fn propagates_body_failure_before_output() {
	let output = run(vec![Piece::Fail]);
	assert_eq!(output.sent(), Vec::<&Value>::new());
	assert!(output.error.is_some());
}

#[rstest]
#[case::after_text(text("a"))]
#[case::after_finish(finish("a"))]
fn sends_error_before_propagating_body_failure(#[case] first: Piece) {
	let output = run(vec![first, Piece::Fail]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![r#"role, content "a""#],
			vec![r#"error "server_error": "Upstream stream failed""#],
			vec![],
		]
	);
	assert!(output.error.is_some());
}

#[test]
fn logs_usage_and_text_on_disconnect() {
	let output = run_with(
		vec![event(&json!({
			"responseId": "r1",
			"modelVersion": "gemini-2.5-flash",
			"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}}],
			"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 1, "totalTokenCount": 6}
		}))],
		LIMIT,
		LOG_ALL,
		false,
	);
	assert_eq!(chunks(&output).len(), 1);
	let telemetry = &output.telemetry;
	assert_eq!(telemetry.input_tokens, Some(5));
	assert_eq!(telemetry.output_tokens, Some(1));
	assert_eq!(telemetry.total_tokens, Some(6));
	assert_eq!(
		telemetry.provider_model.as_deref(),
		Some("gemini-2.5-flash")
	);
	assert_eq!(telemetry.response_id.as_deref(), Some("r1"));
	assert_eq!(telemetry.completion, Some(vec!["a".to_string()]));
}

fn run(pieces: Vec<Piece>) -> Output {
	run_with(pieces, LIMIT, LOG_ALL, true)
}

fn run_with(
	pieces: Vec<Piece>,
	limit: usize,
	log_content: LogContentFields,
	close: bool,
) -> Output {
	drive(
		|body, log| {
			crate::conversion::generate_content::to_completions::translate_stream(
				body,
				limit,
				"input-model",
				log,
				log_content,
			)
		},
		pieces,
		close,
	)
}

fn describe(event: &Value) -> String {
	if event == DONE {
		return DONE.to_string();
	}
	if let Some(error) = event.get("error") {
		return format!("error {}: {}", error["type"], error["message"]);
	}
	let mut parts = Vec::new();
	if let Some(choice) = event["choices"].get(0) {
		let delta = &choice["delta"];
		if delta["role"].is_string() {
			parts.push("role".to_string());
		}
		for key in ["reasoning_content", "content"] {
			if let Some(text) = delta[key].as_str() {
				parts.push(format!("{key} {text:?}"));
			}
		}
		for call in delta["tool_calls"].as_array().into_iter().flatten() {
			parts.push(format!(
				"call {} id={} name={} arguments={}",
				call["index"],
				call["id"].as_str().unwrap(),
				call["function"]["name"].as_str().unwrap(),
				call["function"]["arguments"].as_str().unwrap(),
			));
		}
		if let Some(reason) = choice["finish_reason"].as_str() {
			parts.push(format!("finish {reason}"));
		}
	}
	let usage = &event["usage"];
	if usage.is_object() {
		parts.push(format!(
			"usage {}+{}={}",
			usage["prompt_tokens"], usage["completion_tokens"], usage["total_tokens"]
		));
	}
	parts.join(", ")
}

fn chunks(output: &Output) -> Vec<&Value> {
	output
		.sent()
		.into_iter()
		.filter(|event| event.get("choices").is_some())
		.collect()
}

fn content(parts: &Value, finish: Option<&str>) -> Piece {
	let mut candidate = json!({"content": {"role": "model", "parts": parts}});
	if let Some(finish) = finish {
		candidate["finishReason"] = json!(finish);
	}
	event(&json!({"responseId": "r1", "modelVersion": "gemini-x", "candidates": [candidate]}))
}

fn text(text: &str) -> Piece {
	content(&json!([{"text": text}]), None)
}

fn call(name: &str) -> Value {
	json!({"functionCall": {"name": name, "args": {"n": name}}})
}

fn finish(text: &str) -> Piece {
	content(&json!([{"text": text}]), Some("STOP"))
}

fn usage(prompt: u64, candidates: u64, total: u64) -> Piece {
	event(&json!({"usageMetadata": {"promptTokenCount": prompt,
		"candidatesTokenCount": candidates, "totalTokenCount": total}}))
}

fn tiered(tier: Option<(&str, &str)>) -> Piece {
	let mut usage = json!({"promptTokenCount": 1, "totalTokenCount": 1});
	if let Some((key, value)) = tier {
		usage[key] = value.into();
	}
	event(
		&json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "a"}]}}],
			"usageMetadata": usage}),
	)
}

fn rate_limit_error() -> Piece {
	event(&json!({"error": {"code": 429, "message": "slow down", "status": "RESOURCE_EXHAUSTED"}}))
}
