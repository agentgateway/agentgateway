//! Anthropic Messages provider replies, served to Chat Completions clients.

use super::*;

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
			crate::conversion::messages::from_completions::translate_stream(body, limit, log, log_content)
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
	let choice = &event["choices"][0];
	let delta = &choice["delta"];
	let mut parts = Vec::new();
	if delta["role"].is_string() {
		parts.push("role".to_string());
	}
	for key in ["reasoning_content", "reasoning_signature", "content"] {
		if let Some(text) = delta[key].as_str() {
			parts.push(format!("{key} {text:?}"));
		}
	}
	for call in delta["tool_calls"].as_array().into_iter().flatten() {
		let mut part = format!("call {}", call["index"]);
		for (label, value) in [
			("id", &call["id"]),
			("name", &call["function"]["name"]),
			("arguments", &call["function"]["arguments"]),
		] {
			if let Some(value) = value.as_str() {
				write!(part, " {label}={value}").unwrap();
			}
		}
		parts.push(part);
	}
	if let Some(reason) = choice["finish_reason"].as_str() {
		parts.push(format!("finish {reason}"));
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

fn start() -> Piece {
	event(&json!({"type": "message_start", "message": {
		"id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
		"content": [], "stop_reason": null, "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 1}}}))
}

fn block(index: u32, block: &Value) -> Piece {
	event(&json!({"type": "content_block_start", "index": index, "content_block": block}))
}

fn text_block(index: u32) -> Piece {
	block(index, &json!({"type": "text", "text": ""}))
}

fn tool_block(index: u32, id: &str, name: &str) -> Piece {
	block(
		index,
		&json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
	)
}

fn delta(index: u32, delta: &Value) -> Piece {
	event(&json!({"type": "content_block_delta", "index": index, "delta": delta}))
}

fn text(index: u32, text: &str) -> Piece {
	delta(index, &json!({"type": "text_delta", "text": text}))
}

fn arguments(index: u32, arguments: &str) -> Piece {
	delta(
		index,
		&json!({"type": "input_json_delta", "partial_json": arguments}),
	)
}

fn stop(index: u32) -> Piece {
	event(&json!({"type": "content_block_stop", "index": index}))
}

fn end(reason: &str, usage: &Value) -> Piece {
	event(&json!({"type": "message_delta",
		"delta": {"stop_reason": reason, "stop_sequence": null}, "usage": usage}))
}

fn message_stop() -> Piece {
	event(&json!({"type": "message_stop"}))
}

fn overloaded() -> Piece {
	event(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}))
}

fn text_reply() -> Vec<Piece> {
	vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		text(0, " there"),
		stop(0),
		end("end_turn", &json!({"output_tokens": 2})),
		message_stop(),
	]
}

#[test]
fn text_is_sent_as_provider_events_arrive() {
	let output = run(text_reply());
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![],
			vec![r#"role, content "Hi""#],
			vec![r#"content " there""#],
			vec![],
			vec![],
			vec!["finish stop, usage 10+2=12", DONE],
			vec![],
		]
	);
	let first = output.sent()[0];
	assert_eq!(first["id"], "msg_1");
	assert_eq!(first["model"], "claude");
	assert_eq!(first["object"], "chat.completion.chunk");
	assert_eq!(output.error, None);
}

#[test]
fn tool_call_start_and_argument_fragments_stream_separately() {
	let output = run(vec![
		start(),
		tool_block(0, "t1", "f"),
		arguments(0, r#"{"a":"#),
		arguments(0, ""),
		arguments(0, "1}"),
		stop(0),
		tool_block(1, "t2", "g"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec!["role, call 0 id=t1 name=f"],
			vec![r#"call 0 arguments={"a":"#],
			vec![],
			vec!["call 0 arguments=1}"],
			vec![],
			vec!["call 1 id=t2 name=g"],
			vec!["call 1 arguments={}"],
			vec![],
			vec!["finish tool_calls, usage 10+2=12", DONE],
			vec![],
		]
	);
	let calls = &telemetry(&output)["output_messages"][0];
	assert_eq!(calls["finish_reason"], "tool_use");
	assert_eq!(
		calls["content"],
		json!([
			{"type": "tool_call", "id": "t1", "name": "f", "arguments": {"a": 1}},
			{"type": "tool_call", "id": "t2", "name": "g", "arguments": {}},
		])
	);
}

#[test]
fn server_tool_calls_are_logged_but_omitted_from_client_output() {
	let output = run(vec![
		start(),
		block(
			0,
			&json!({"type": "server_tool_use", "id": "srvtoolu_a", "name": "web_search", "input": {}}),
		),
		arguments(0, r#"{"query":"Paris"}"#),
		stop(0),
		tool_block(1, "toolu_b", "now"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 20})),
		message_stop(),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![],
			vec![],
			vec![],
			vec!["role, call 0 id=toolu_b name=now"],
			vec!["call 0 arguments={}"],
			vec![],
			vec!["finish tool_calls, usage 10+20=30", DONE],
			vec![],
		]
	);
	let calls = &telemetry(&output)["output_messages"][0]["content"];
	assert_eq!(calls[0]["id"], "srvtoolu_a");
	assert_eq!(calls[0]["arguments"], json!({"query": "Paris"}));
	assert_eq!(calls[1]["id"], "toolu_b");
}

#[test]
fn server_tool_only_reply_finishes_with_stop() {
	let output = run(vec![
		start(),
		block(
			0,
			&json!({"type": "server_tool_use", "id": "srvtoolu_a", "name": "web_search", "input": {}}),
		),
		stop(0),
		end("pause_turn", &json!({"output_tokens": 20})),
		message_stop(),
	]);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(sent, ["role, finish stop, usage 10+20=30", DONE]);
}

#[rstest]
#[case::end_turn("end_turn", "stop")]
#[case::stop_sequence("stop_sequence", "stop")]
#[case::max_tokens("max_tokens", "length")]
#[case::context_window("model_context_window_exceeded", "length")]
#[case::refusal("refusal", "content_filter")]
#[case::pause_turn("pause_turn", "stop")]
fn maps_finish_reason_to_client_and_logs_provider_stop_reason(
	#[case] stop_reason: &str,
	#[case] expected: &str,
) {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		end(stop_reason, &json!({"output_tokens": 2})),
		message_stop(),
	]);
	let sent = output.sent();
	let finish = sent
		.iter()
		.find_map(|event| event["choices"][0]["finish_reason"].as_str());
	assert_eq!(finish, Some(expected));
	assert_eq!(telemetry(&output)["finish_reasons"], json!([stop_reason]));
}

#[rstest]
#[case::call_then_end_turn(true, "end_turn", "tool_calls")]
#[case::call_then_tool_use(true, "tool_use", "tool_calls")]
#[case::tool_use_without_a_call(false, "tool_use", "stop")]
fn finish_reason_for_client_tool_calls(
	#[case] calls_tool: bool,
	#[case] stop_reason: &str,
	#[case] expected: &str,
) {
	let mut pieces = vec![start(), text_block(0), text(0, "Hi"), stop(0)];
	if calls_tool {
		pieces.extend([tool_block(1, "t1", "f"), stop(1)]);
	}
	pieces.extend([
		end(stop_reason, &json!({"output_tokens": 2})),
		message_stop(),
	]);
	let output = run(pieces);
	let finish = output.sent().iter().find_map(|event| {
		event["choices"][0]["finish_reason"]
			.as_str()
			.map(str::to_string)
	});
	assert_eq!(finish.as_deref(), Some(expected));
}

#[rstest]
#[case::absent(json!({"output_tokens": 7}), "usage 10+7=17")]
#[case::zero(json!({"input_tokens": 0, "output_tokens": 0}), "usage 0+0=0")]
fn usage_delta_preserves_omitted_counts_and_applies_zeroes(
	#[case] usage: Value,
	#[case] expected: &str,
) {
	let output = run(vec![start(), end("end_turn", &usage), message_stop()]);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(
		sent,
		[format!("role, finish stop, {expected}"), DONE.to_string()]
	);
}

#[test]
fn telemetry_records_text_reply_metadata_and_usage() {
	let output = run(text_reply());
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["completion"], json!(["Hi there"]));
	assert_eq!(telemetry["provider_model"], "claude");
	assert_eq!(telemetry["response_id"], "msg_1");
	assert_eq!(telemetry["input_tokens"], 10);
	assert_eq!(telemetry["output_tokens"], 2);
	assert_eq!(telemetry["total_tokens"], 12);
	assert_eq!(telemetry["finish_reasons"], json!(["end_turn"]));
	assert!(output.telemetry.first_token.is_some());
}

#[test]
fn token_timing_counts_only_emitted_model_output() {
	let output = run(vec![
		start(),
		block(
			0,
			&json!({"type": "thinking", "thinking": "", "signature": ""}),
		),
		delta(0, &json!({"type": "thinking_delta", "thinking": "r"})),
		delta(0, &json!({"type": "signature_delta", "signature": "s"})),
		stop(0),
		block(1, &json!({"type": "text", "text": "ignored"})),
		text(1, "a"),
		delta(
			1,
			&json!({"type": "citations_delta", "citation": {"type": "char_location"}}),
		),
		stop(1),
		tool_block(2, "t1", "f"),
		arguments(2, r#"{"a""#),
		arguments(2, ""),
		arguments(2, ":1}"),
		stop(2),
		tool_block(3, "t2", "g"),
		stop(3),
		end("tool_use", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	assert!(output.telemetry.first_token.is_some());
	assert_eq!(gaps(&output.telemetry), 7);
	let content: String = output
		.sent()
		.iter()
		.filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
		.collect();
	assert_eq!(content, "a");
}

#[test]
fn per_pass_output_tokens_sum_to_logged_total() {
	let output = run(vec![raw(include_str!(
		"../../../../tests/response/anthropic/stream_iterations.json"
	))]);
	let lines = telemetry(&output)["usage_lines"].clone();
	let lines = lines.as_array().unwrap();
	assert!(lines.len() > 1, "{lines:?}");
	let output_tokens: u64 = lines
		.iter()
		.map(|line| line["output_tokens"].as_u64().unwrap())
		.sum();
	assert_eq!(output.telemetry.output_tokens, Some(output_tokens));
}

#[test]
fn provider_error_after_output_omits_done_and_keeps_logging_usage() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		overloaded(),
		end("end_turn", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![],
			vec![r#"role, content "Hi""#],
			vec![r#"error "server_error": "Overloaded""#],
			vec![],
			vec![],
			vec![],
		]
	);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["input_tokens"], 10);
	assert_eq!(telemetry["output_tokens"], 9);
	assert_eq!(telemetry["completion"], json!(["Hi"]));
}

#[test]
fn provider_error_before_output_is_followed_by_done() {
	let output = run(vec![start(), overloaded()]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"error "server_error": "Overloaded""#, DONE],
			vec![],
		]
	);
	assert_eq!(telemetry(&output)["input_tokens"], 10);
}

#[test]
fn eof_before_the_reply_ends_sends_error_without_done() {
	let output = run(vec![start(), text_block(0), text(0, "Hi")]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![],
			vec![r#"role, content "Hi""#],
			vec![r#"error "server_error": "Stream ended before the reply finished""#],
		]
	);
	assert_eq!(output.error, None);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry.get("finish_reasons"), None);
	assert_eq!(telemetry["completion"], json!(["Hi"]));
}

#[rstest]
#[case::truncated_event(vec![raw(r#"data: {"type":"content"#)], LIMIT, "Stream ended inside an event")]
#[case::oversized_event(
	vec![text(0, &"x".repeat(300)), end("end_turn", &json!({"output_tokens": 2})), message_stop()],
	300,
	"SSE event exceeds the size limit"
)]
fn invalid_sse_after_output_sends_error_without_done(
	#[case] tail: Vec<Piece>,
	#[case] limit: usize,
	#[case] error: &str,
) {
	let mut pieces = vec![start(), text_block(0), text(0, "Hi")];
	pieces.extend(tail);
	let output = run_with(pieces, limit, LOG_ALL, true);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	let error = format!(r#"error "server_error": "{error}""#);
	assert_eq!(sent, [r#"role, content "Hi""#, &error], "{}", output.text);
	assert!(!output.text.contains(DONE), "{}", output.text);
	assert_eq!(output.error, None);
}

#[rstest]
#[case::before_output(vec![start()], &[])]
#[case::after_output(
	vec![start(), text_block(0), text(0, "Hi")],
	&[r#"role, content "Hi""#, r#"error "server_error": "Upstream stream failed""#]
)]
fn upstream_failure_before_finish_fails_client_body(
	#[case] mut pieces: Vec<Piece>,
	#[case] expected: &[&str],
) {
	pieces.push(Piece::Fail);
	let output = run(pieces);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(sent, expected);
	assert_eq!(output.error.as_deref(), Some("upstream failed"));
}

#[test]
fn upstream_failure_after_finish_keeps_completed_reply() {
	let mut pieces = text_reply();
	pieces.push(Piece::Fail);
	let output = run(pieces);
	assert_eq!(
		events_without_timestamps(&output),
		events_without_timestamps(&run(text_reply()))
	);
	assert_eq!(output.error, None);
}

#[test]
fn dropping_client_body_flushes_reply_telemetry() {
	let output = run_with(
		vec![
			start(),
			text_block(0),
			text(0, "Hi"),
			end("end_turn", &json!({"output_tokens": 2})),
		],
		LIMIT,
		LOG_ALL,
		false,
	);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["completion"], json!(["Hi"]));
	assert_eq!(telemetry["provider_model"], "claude");
	assert_eq!(telemetry["input_tokens"], 10);
	assert_eq!(telemetry["output_tokens"], 2);
	assert_eq!(telemetry["finish_reasons"], json!(["end_turn"]));
}

#[test]
fn chunk_boundaries_preserve_client_events_and_telemetry() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			start(),
			block(
				0,
				&json!({"type": "thinking", "thinking": "", "signature": ""}),
			),
			delta(0, &json!({"type": "thinking_delta", "thinking": "r"})),
			stop(0),
			text_block(1),
			text(1, "Hi"),
			stop(1),
			tool_block(2, "t1", "f"),
			arguments(2, r#"{"a":1}"#),
			stop(2),
			end("tool_use", &json!({"output_tokens": 2})),
			message_stop(),
		]
	});
	assert_eq!(logged["completion"], json!(["Hi"]));
	assert_eq!(logged["output_messages"][0]["content"][0]["id"], "t1");
}

#[rstest]
#[case::ping(event(&json!({"type": "ping"})))]
#[case::unknown_event(event(&json!({"type": "a_new_event", "index": 0})))]
#[case::unknown_delta(delta(0, &json!({"type": "a_new_delta", "value": 1})))]
#[case::invalid_json(raw("event: message_start\ndata: not json\n\n"))]
fn ignored_provider_event_preserves_client_reply(#[case] ignored: Piece) {
	let mut pieces = text_reply();
	pieces.insert(3, ignored);
	let output = run(pieces);
	assert_eq!(
		events_without_timestamps(&output),
		events_without_timestamps(&run(text_reply()))
	);
	assert_eq!(output.error, None);
}

#[test]
fn events_after_message_stop_do_not_reach_the_client() {
	let mut pieces = text_reply();
	pieces.extend([
		text(0, "late"),
		end("max_tokens", &json!({"output_tokens": 3})),
		overloaded(),
	]);
	let output = run(pieces);
	assert_eq!(
		events_without_timestamps(&output),
		events_without_timestamps(&run(text_reply()))
	);
	assert_eq!(output.error, None);
}

#[test]
fn usage_updates_produce_one_final_chunk() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		event(&json!({"type": "message_delta",
			"delta": {"stop_reason": null, "stop_sequence": null},
			"usage": {"output_tokens": 2}})),
		text_block(1),
		text(1, " there"),
		stop(1),
		end("end_turn", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(
		sent,
		[
			r#"role, content "Hi""#,
			r#"content " there""#,
			"finish stop, usage 10+9=19",
			DONE,
		]
	);
	assert_eq!(telemetry(&output)["output_tokens"], 9);
}

#[rstest]
#[case::usage_update(json!(null), &[r#"role, content "Hi""#, r#"error "server_error": "Stream ended before the reply finished""#])]
#[case::unknown_stop_reason(json!("a_new_reason"), &[r#"role, content "Hi""#, "usage 10+2=12", DONE])]
fn eof_after_a_message_delta(#[case] stop_reason: Value, #[case] expected: &[&str]) {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		event(&json!({"type": "message_delta",
			"delta": {"stop_reason": stop_reason, "stop_sequence": null},
			"usage": {"output_tokens": 2}})),
	]);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(sent, expected);
}

#[rstest]
#[case::null_stop_reason(json!({"stop_reason": null, "stop_sequence": null}))]
#[case::absent_stop_reason(json!({}))]
fn message_stop_after_a_usage_update_sends_usage(#[case] delta: Value) {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		event(&json!({"type": "message_delta", "delta": delta, "usage": {"output_tokens": 2}})),
		message_stop(),
	]);
	let sent: Vec<String> = output.sent().into_iter().map(describe).collect();
	assert_eq!(sent, [r#"role, content "Hi""#, "usage 10+2=12", DONE]);
}

#[test]
fn large_upstream_chunks_are_batched() {
	let mut pieces = vec![start(), text_block(0)];
	pieces.extend((0..1000).map(|_| text(0, "Hi")));
	pieces.extend([
		stop(0),
		end("end_turn", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	let output = run(vec![together(pieces)]);
	let sizes = &output.frame_sizes;
	assert!(sizes.len() > 1, "{sizes:?}");
	assert!(
		sizes.iter().all(|&size| size < MAX_BATCH_BYTES + 1024),
		"a frame ends with the first event past the limit: {sizes:?}"
	);
	let text: String = output
		.sent()
		.iter()
		.filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
		.collect();
	assert_eq!(text, "Hi".repeat(1000));
}

#[test]
fn poll_yields_after_the_frame_limit() {
	let upstream = Upstream::default();
	for _ in 0..=MAX_FRAMES_PER_POLL {
		upstream.push(Ok(Bytes::from("data: {\"type\": \"ping\"}\n\n")));
	}
	let (_, log) = log();
	let mut body = crate::conversion::messages::from_completions::translate_stream(
		upstream.body(),
		LIMIT,
		log,
		LOG_ALL,
	);
	let woken = Arc::new(Woken::default());
	let waker = Waker::from(woken.clone());
	let poll = Pin::new(&mut body).poll_frame(&mut Context::from_waker(&waker));
	assert!(poll.is_pending());
	assert!(
		woken.0.load(Ordering::SeqCst),
		"the body wakes itself to read on"
	);
	assert_eq!(upstream.waiting(), 1);
}

#[test]
fn tool_calls_after_failure_are_not_logged() {
	let output = run(vec![
		start(),
		tool_block(0, "t1", "f"),
		arguments(0, "{}"),
		stop(0),
		overloaded(),
		tool_block(1, "t2", "g"),
		arguments(1, "{}"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	let calls = &telemetry(&output)["output_messages"][0]["content"];
	assert_eq!(calls.as_array().map(Vec::len), Some(1), "{calls}");
	assert_eq!(calls[0]["id"], "t1");
}

fn unreadable() -> Piece {
	raw("data: {not json\n\n")
}

#[test]
fn logs_reader_and_writer_drops() {
	let pieces = || {
		vec![
			start(),
			unreadable(),
			text_block(0),
			unreadable(),
			block(1, &json!({"type": "new_block"})),
			unreadable(),
			event(
				&json!({"type": "message_delta", "usage": {"output_tokens": 2},
				"delta": {"stop_reason": "stop_sequence", "stop_sequence": "END"}}),
			),
			message_stop(),
		]
	};
	assert_chunk_boundaries_preserve_reply(run, pieces);
	assert_eq!(
		json!(run(pieces()).dropped),
		json!({
			"unread": ["event", "content[1]"],
			"unsupported": ["stop_sequence"],
			"repeated": {"event": 3},
		})
	);
}

#[rstest]
#[case::provider_error(vec![overloaded()], true)]
#[case::event_over_the_limit(vec![raw(&format!("data: {}\n\n", "x".repeat(LIMIT)))], true)]
#[case::input_cut_inside_an_event(vec![raw("data: {\"type\": \"mess")], true)]
#[case::upstream_failure(vec![Piece::Fail], true)]
#[case::client_goes_away(vec![], false)]
#[case::upstream_ends_without_an_ending(vec![], true)]
fn logs_drops_on_stream_close(#[case] ending: Vec<Piece>, #[case] close: bool) {
	let mut pieces = vec![start(), unreadable()];
	pieces.extend(ending);
	let output = run_with(pieces, LIMIT, LOG_ALL, close);
	assert_eq!(json!(output.dropped), json!({"unread": ["event"]}));
}

#[test]
fn logs_drops_without_content_logging() {
	let nothing = LogContentFields {
		completion: false,
		tool_calls: false,
	};
	let output = run_with(
		vec![
			start(),
			unreadable(),
			end("end_turn", &json!({"output_tokens": 2})),
			message_stop(),
		],
		LIMIT,
		nothing,
		true,
	);
	assert_eq!(json!(output.dropped), json!({"unread": ["event"]}));
}

#[test]
fn server_tool_arguments_count_as_part_of_one_drop() {
	let output = run(vec![
		start(),
		block(
			0,
			&json!({"type": "server_tool_use", "id": "srvtoolu_a", "name": "web_search", "input": {}}),
		),
		arguments(0, r#"{"query":"Paris"}"#),
		stop(0),
		text_block(1),
		text(1, "Hi"),
		end("end_turn", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	assert_eq!(json!(output.dropped), json!({"unread": ["content[0]"]}));
}

#[test]
fn drop_limit_preserves_the_client_reply() {
	let mut pieces = vec![start()];
	for index in 0..40 {
		pieces.push(block(index, &json!({"type": "new_block"})));
		pieces.push(stop(index));
	}
	pieces.extend([
		text_block(40),
		text(40, "Hi"),
		stop(40),
		end("end_turn", &json!({"output_tokens": 2})),
		message_stop(),
	]);
	let output = run(pieces);
	let kept: Vec<String> = (0..32).map(|index| format!("content[{index}]")).collect();
	assert_eq!(json!(output.dropped), json!({"unread": kept, "omitted": 8}));
	assert_eq!(telemetry(&output)["completion"], json!(["Hi"]));
	let sent: Vec<_> = output.sent().into_iter().map(describe).collect();
	assert_eq!(
		sent,
		[r#"role, content "Hi""#, "finish stop, usage 10+2=12", DONE]
	);
	assert_eq!(output.error, None);
}
