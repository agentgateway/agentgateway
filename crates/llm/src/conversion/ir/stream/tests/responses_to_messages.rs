//! OpenAI Responses provider replies, served to Anthropic Messages clients.

use super::*;

#[test]
fn done_uses_tool_stop_reason() {
	let output = run(vec![
		created(),
		call_added(),
		call_done("{}"),
		raw(&format!("data: {DONE}\n\n")),
	]);
	let sent = output.sent();
	let delta = sent
		.iter()
		.find(|event| event["type"] == "message_delta")
		.expect("the reply ends");
	assert_eq!(delta["delta"]["stop_reason"], "tool_use");
	assert_eq!(sent.last().unwrap()["type"], "message_stop");
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["completion"], json!([""]));
	assert_eq!(telemetry["output_messages"][0]["finish_reason"], "tool_use");
	assert_eq!(telemetry.get("finish_reasons"), None);
}

#[test]
fn logs_failed_calls_without_stop_reason() {
	let mut failed = response("resp_1", "failed");
	failed["error"] = json!({"code": "rate_limit_exceeded", "message": "slow down"});
	let output = run(vec![
		created(),
		call_added(),
		call_done("{\"a\":1}"),
		wire(json!({"type": "response.failed", "response": failed})),
		wire(json!({"type": "response.completed", "response": response("resp_2", "completed")})),
	]);
	assert_eq!(
		sent_types(&output),
		[
			"message_start",
			"content_block_start",
			"content_block_delta",
			"content_block_stop",
			"error"
		]
	);
	assert_eq!(
		output.sent().last().unwrap()["error"]["type"],
		"rate_limit_error"
	);
	let telemetry = telemetry(&output);
	let calls = &telemetry["output_messages"][0];
	assert_eq!(calls["content"][0]["arguments"], json!({"a": 1}));
	assert_eq!(calls.get("finish_reason"), None, "{calls}");
	assert_eq!(telemetry["finish_reasons"], json!(["error"]));
	assert_eq!(telemetry["response_id"], "resp_1");
}

#[test]
fn deduplicates_final_arguments() {
	let output = run(vec![
		created(),
		call_added(),
		wire(
			json!({"type": "response.function_call_arguments.done", "output_index": 0,
			"item_id": "fc_1", "name": "f", "arguments": "{\"a\":1}"}),
		),
		call_done("{\"a\":1}"),
		wire(json!({"type": "response.completed", "response": response("resp_1", "completed")})),
	]);
	let arguments: Vec<_> = output
		.sent()
		.iter()
		.filter(|event| event["delta"]["type"] == "input_json_delta")
		.map(|event| event["delta"]["partial_json"].clone())
		.collect();
	assert_eq!(arguments, [json!("{\"a\":1}")]);
	assert_eq!(gaps(&output.telemetry), 0);
}

#[test]
fn completion_without_created_starts_reply() {
	let output = run(vec![completed()]);
	let [delta, stop] = message_end("end_turn", 5, 3);
	assert_eq!(output.after, [vec![message_start("resp_1"), delta, stop]]);
	assert_eq!(output.at_end, Vec::<Value>::new());
	let logged = telemetry(&output);
	assert_eq!(logged["response_id"], "resp_1");
	assert_eq!(logged["input_tokens"], 5);
}

#[test]
fn incomplete_without_created_starts_reply() {
	let mut incomplete = response("resp_1", "incomplete");
	incomplete["incomplete_details"] = json!({"reason": "max_output_tokens"});
	let output = run(vec![wire(
		json!({"type": "response.incomplete", "response": incomplete}),
	)]);
	let [delta, stop] = message_end("max_tokens", 0, 0);
	assert_eq!(output.after, [vec![message_start("resp_1"), delta, stop]]);
}

#[test]
fn unknown_incomplete_reason_does_not_ask_to_run_the_call() {
	let mut incomplete = response("resp_1", "incomplete");
	incomplete["incomplete_details"] = json!({"reason": "something_new"});
	let output = run(vec![
		created(),
		call_added(),
		call_done("{}"),
		wire(json!({"type": "response.incomplete", "response": incomplete})),
	]);
	assert_eq!(
		output.of_type("message_delta")[0]["delta"]["stop_reason"],
		"end_turn"
	);
}

#[rstest]
#[case::done(raw(&format!("data: {DONE}\n\n")))]
#[case::completed(completed())]
fn cut_call_does_not_ask_to_run_it(#[case] ending: Piece) {
	let output = run(vec![created(), call_added(), call_done("{"), ending]);
	assert_eq!(
		output.of_type("message_delta")[0]["delta"]["stop_reason"],
		"end_turn"
	);
}

#[test]
fn tool_call_without_created_starts_reply() {
	let output = run(vec![call_done("{\"a\":1}"), completed()]);
	let [start, rest @ ..] = &output.after[0][..] else {
		panic!("the call goes out: {:?}", output.after);
	};
	assert_eq!(start["type"], "message_start");
	assert_eq!(start["message"]["model"], "");
	assert_eq!(
		rest,
		[
			block_start(
				0,
				&json!({"type": "tool_use", "id": "call_1", "name": "f", "input": {}})
			),
			block_delta(
				0,
				&json!({"type": "input_json_delta", "partial_json": "{\"a\":1}"})
			),
			block_stop(0),
		]
	);
	let [delta, stop] = message_end("tool_use", 5, 3);
	assert_eq!(output.after[1], [delta, stop]);
	let telemetry = telemetry(&output);
	let calls = &telemetry["output_messages"][0];
	assert_eq!(calls["content"][0]["arguments"], json!({"a": 1}));
	assert_eq!(calls["finish_reason"], "tool_use");
}

#[test]
fn content_parts_get_separate_blocks() {
	let output = run(vec![
		created(),
		part_added(0, 0, "output_text"),
		output_text(0, 0, "a"),
		wire(
			json!({"type": "response.output_text.done", "item_id": "msg_1",
			"output_index": 0, "content_index": 0, "text": "a"}),
		),
		part_done(0, 0, "output_text", "a"),
		part_added(0, 1, "output_text"),
		output_text(0, 1, "b"),
		part_done(0, 1, "output_text", "b"),
		wire(
			json!({"type": "response.output_item.done", "output_index": 0,
			"item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
			"content": [part("output_text", "a"), part("output_text", "b")]}}),
		),
		part_added(1, 0, "refusal"),
		wire(
			json!({"type": "response.refusal.delta", "item_id": "msg_2", "output_index": 1,
			"content_index": 0, "delta": "no"}),
		),
		wire(
			json!({"type": "response.refusal.done", "item_id": "msg_2", "output_index": 1,
			"content_index": 0, "refusal": "no"}),
		),
		part_done(1, 0, "refusal", "no"),
		output_text(2, 0, "c"),
		completed(),
	]);
	let [delta, stop] = message_end("refusal", 5, 3);
	assert_eq!(
		output.after,
		[
			vec![message_start("resp_1")],
			vec![text_block(0)],
			vec![text_delta(0, "a")],
			vec![block_stop(0)],
			vec![],
			vec![text_block(1)],
			vec![text_delta(1, "b")],
			vec![block_stop(1)],
			vec![],
			vec![text_block(2)],
			vec![text_delta(2, "no")],
			vec![block_stop(2)],
			vec![],
			vec![text_block(3), text_delta(3, "c")],
			vec![block_stop(3), delta, stop],
		]
	);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["completion"], json!(["abnoc"]));
	assert_eq!(gaps(&output.telemetry), 3);
}

#[test]
fn interleaved_parts_switch_blocks() {
	let output = run(vec![
		created(),
		output_text(0, 0, "a"),
		output_text(1, 0, "b"),
		output_text(0, 0, "c"),
		part_done(1, 0, "output_text", "b"),
		part_done(0, 0, "output_text", "ac"),
		completed(),
	]);
	let [delta, stop] = message_end("end_turn", 5, 3);
	assert_eq!(
		output.after,
		[
			vec![message_start("resp_1")],
			vec![text_block(0), text_delta(0, "a")],
			vec![block_stop(0), text_block(1), text_delta(1, "b")],
			vec![block_stop(1), text_block(2), text_delta(2, "c")],
			vec![],
			vec![block_stop(2)],
			vec![delta, stop],
		]
	);
}

#[test]
fn empty_delta_preserves_final_arguments() {
	let output = run(vec![
		created(),
		call_added(),
		wire(
			json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1",
			"output_index": 0, "delta": ""}),
		),
		call_done("{\"a\":1}"),
		completed(),
	]);
	let [delta, stop] = message_end("tool_use", 5, 3);
	let tool = json!({"type": "tool_use", "id": "call_1", "name": "f", "input": {}});
	assert_eq!(
		output.after,
		[
			vec![message_start("resp_1")],
			vec![block_start(0, &tool)],
			vec![],
			vec![
				block_delta(
					0,
					&json!({"type": "input_json_delta", "partial_json": "{\"a\":1}"})
				),
				block_stop(0),
			],
			vec![delta, stop],
		]
	);
	let telemetry = telemetry(&output);
	assert_eq!(
		telemetry["output_messages"][0]["content"][0]["arguments"],
		json!({"a": 1})
	);
	assert_eq!(gaps(&output.telemetry), 0);
}

#[test]
fn drops_service_tier_once() {
	let with_tier = |status: &str| {
		let mut response = response("resp_1", status);
		response["service_tier"] = json!("default");
		response
	};
	let output = run(vec![
		wire(json!({"type": "response.created", "response": with_tier("in_progress")})),
		output_text(0, 0, "a"),
		wire(json!({"type": "response.completed", "response": with_tier("completed")})),
	]);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": ["service_tier"]})
	);
}

#[test]
fn drops_text_annotations() {
	let output = run(vec![
		created(),
		output_text(0, 0, "a"),
		wire(
			json!({"type": "response.output_item.done", "output_index": 0,
			"item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
			"content": [{"type": "output_text", "text": "a", "annotations": [{"type": "url_citation",
			"url": "https://example.com", "title": "t", "start_index": 0, "end_index": 1}]}]}}),
		),
		completed(),
	]);
	assert_eq!(
		json!(output.dropped),
		json!({"unread": ["output[0].content[0].annotations"]})
	);
}

#[test]
fn chunk_boundaries_preserve_reply() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			created(),
			output_text(0, 0, "a"),
			part_done(0, 0, "output_text", "a"),
			call_added(),
			call_done("{\"a\":1}"),
			completed(),
		]
	});
	assert_eq!(logged["completion"], json!(["a"]));
	assert_eq!(logged["output_messages"][0]["finish_reason"], "tool_use");
	assert_eq!(logged["input_tokens"], 5);
}

#[rstest]
#[case::upstream_error(Piece::Fail)]
#[case::truncated_event(raw("data: {\"type\""))]
fn stream_error_keeps_logged_text(#[case] last: Piece) {
	let output = run(vec![created(), output_text(0, 0, "a"), last]);
	let sent = output.sent();
	assert_eq!(sent.last().unwrap()["type"], "error");
	assert!(sent.iter().all(|event| event["type"] != "message_stop"));
	assert_eq!(telemetry(&output)["completion"], json!(["a"]));
}

#[test]
fn tool_block_waits_for_call_id() {
	let output = run(vec![
		created(),
		wire(
			json!({"type": "response.function_call_arguments.done", "output_index": 0,
			"item_id": "fc_1", "name": "f", "arguments": "{\"a\":1}"}),
		),
		call_done("{\"a\":1}"),
		completed(),
	]);
	let tool = json!({"type": "tool_use", "id": "call_1", "name": "f", "input": {}});
	let [delta, stop] = message_end("tool_use", 5, 3);
	assert_eq!(
		output.sent(),
		[
			&message_start("resp_1"),
			&block_start(0, &tool),
			&block_delta(
				0,
				&json!({"type": "input_json_delta", "partial_json": "{\"a\":1}"})
			),
			&block_stop(0),
			&delta,
			&stop,
		]
	);
}

#[test]
fn drops_unnamed_call_arguments() {
	let output = run(vec![
		created(),
		wire(
			json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1",
			"output_index": 0, "delta": "{}"}),
		),
		completed(),
	]);
	let [delta, stop] = message_end("end_turn", 5, 3);
	assert_eq!(output.sent(), [&message_start("resp_1"), &delta, &stop]);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": ["tool call 0"]})
	);
}

#[test]
fn omits_tool_logs_after_buffer_error() {
	let arguments = |text: &str| {
		wire(
			json!({"type": "response.function_call_arguments.delta", "item_id": "fc_0",
			"output_index": 0, "delta": text}),
		)
	};
	let output = drive(
		|body, log| {
			crate::conversion::responses::from_messages::translate_stream(body, 512, log, LOG_ALL)
		},
		vec![
			created(),
			arguments(&"a".repeat(200)),
			arguments(&"b".repeat(200)),
			arguments(&"c".repeat(200)),
			call_added(),
			call_done("{\"a\":1}"),
			completed(),
		],
		true,
	);
	assert_eq!(output.sent().last().unwrap()["type"], "error");
	let telemetry = telemetry(&output);
	assert_eq!(telemetry.get("output_messages"), None, "{telemetry}");
	assert_eq!(telemetry["input_tokens"], 5);
}

fn run(pieces: Vec<Piece>) -> Output {
	drive(
		|body, log| {
			crate::conversion::responses::from_messages::translate_stream(body, LIMIT, log, LOG_ALL)
		},
		pieces,
		true,
	)
}

fn wire(mut value: Value) -> Piece {
	value["sequence_number"] = json!(0);
	event(&value)
}

fn response(id: &str, status: &str) -> Value {
	json!({"id": id, "object": "response", "created_at": 123, "model": "gpt-x", "output": [],
		"status": status})
}

fn created() -> Piece {
	wire(json!({"type": "response.created", "response": response("resp_1", "in_progress")}))
}

fn call(kind: &str, arguments: &str) -> Value {
	json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "f",
		"arguments": arguments, "status": kind})
}

fn call_added() -> Piece {
	wire(
		json!({"type": "response.output_item.added", "output_index": 0,
		"item": call("in_progress", "")}),
	)
}

fn call_done(arguments: &str) -> Piece {
	wire(
		json!({"type": "response.output_item.done", "output_index": 0,
		"item": call("completed", arguments)}),
	)
}

fn sent_types(output: &Output) -> Vec<String> {
	output
		.sent()
		.iter()
		.map(|event| event["type"].as_str().unwrap().to_string())
		.collect()
}

fn completed() -> Piece {
	let mut completed = response("resp_1", "completed");
	completed["usage"] = json!({"input_tokens": 5, "input_tokens_details": {"cached_tokens": 0},
		"output_tokens": 3, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 8});
	wire(json!({"type": "response.completed", "response": completed}))
}

fn message_start(id: &str) -> Value {
	json!({"type": "message_start", "message": {"id": id, "type": "message", "role": "assistant",
		"content": [], "model": "gpt-x", "stop_reason": null, "stop_sequence": null,
		"usage": {"input_tokens": 0, "output_tokens": 0}}})
}

fn message_end(reason: &str, input_tokens: u64, output_tokens: u64) -> [Value; 2] {
	[
		json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": null},
			"usage": {"input_tokens": input_tokens, "output_tokens": output_tokens}}),
		json!({"type": "message_stop"}),
	]
}

fn block_start(index: u32, block: &Value) -> Value {
	json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn block_delta(index: u32, delta: &Value) -> Value {
	json!({"type": "content_block_delta", "index": index, "delta": delta})
}

fn block_stop(index: u32) -> Value {
	json!({"type": "content_block_stop", "index": index})
}

fn text_block(index: u32) -> Value {
	block_start(index, &json!({"type": "text", "text": ""}))
}

fn text_delta(index: u32, text: &str) -> Value {
	block_delta(index, &json!({"type": "text_delta", "text": text}))
}

fn part(kind: &str, text: &str) -> Value {
	match kind {
		"refusal" => json!({"type": "refusal", "refusal": text}),
		_ => json!({"type": "output_text", "text": text, "annotations": []}),
	}
}

fn part_added(output: u32, content: u32, kind: &str) -> Piece {
	wire(
		json!({"type": "response.content_part.added", "item_id": "msg_1",
		"output_index": output, "content_index": content, "part": part(kind, "")}),
	)
}

fn part_done(output: u32, content: u32, kind: &str, text: &str) -> Piece {
	wire(
		json!({"type": "response.content_part.done", "item_id": "msg_1",
		"output_index": output, "content_index": content, "part": part(kind, text)}),
	)
}

fn output_text(output: u32, content: u32, text: &str) -> Piece {
	wire(
		json!({"type": "response.output_text.delta", "item_id": "msg_1",
		"output_index": output, "content_index": content, "delta": text}),
	)
}
