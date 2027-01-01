//! Chat Completions provider replies, served to Anthropic Messages clients.

use agent_core::strng;

use super::*;
use crate::conversion::ir::ToolCallSignatureCarrier;

const REPLY: [&str; 6] = [
	"message_start",
	"content_block_start 0 text",
	"content_block_delta 0 text_delta",
	"content_block_stop 0",
	"message_delta",
	"message_stop",
];

#[rstest]
#[case::blank_line("data: [DONE]\n\n")]
#[case::no_blank_line("data: [DONE]")]
fn done_without_usage(#[case] done: &str) {
	let output = run(vec![text("Hi"), finish("length"), raw(done)]);
	assert_eq!(shapes(&output), REPLY);
	let delta = output.sent()[4];
	assert_eq!(delta["delta"]["stop_reason"], "max_tokens");
	assert_eq!(delta["usage"]["output_tokens"], 0);
	assert_eq!(output.error, None);
}

#[rstest]
#[case::text(text("Hi"), "text", "text_delta", "end_turn")]
#[case::refusal(refusal("No."), "text", "text_delta", "refusal")]
#[case::call(tool(0, "a", "f", "{}"), "tool_use", "input_json_delta", "tool_use")]
fn done_without_finish_reason_reflects_the_content(
	#[case] content: Piece,
	#[case] block: &str,
	#[case] delta: &str,
	#[case] stop_reason: &str,
) {
	let output = run(vec![content, done()]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			&format!("content_block_start 0 {block}"),
			&format!("content_block_delta 0 {delta}"),
			"content_block_stop 0",
			"message_delta",
			"message_stop",
		]
	);
	assert_eq!(output.sent()[4]["delta"]["stop_reason"], stop_reason);
}

#[test]
fn content_after_finish_reason_before_usage() {
	let output = run(vec![finish("stop"), text("late"), usage(3, 2, 5), done()]);
	assert_eq!(shapes(&output), REPLY);
	assert_eq!(output.sent()[2]["delta"]["text"], "late");
}

#[rstest]
#[case::finish_reason_first(finish("stop"), usage(3, 2, 5))]
#[case::usage_first(usage(3, 2, 5), finish("stop"))]
fn ends_after_finish_reason_and_usage(#[case] first: Piece, #[case] second: Piece) {
	let output = run(vec![text("Hi"), first, second, text("late"), done()]);
	assert_eq!(
		events_by_piece(&output, shape),
		vec![
			vec![
				"message_start",
				"content_block_start 0 text",
				"content_block_delta 0 text_delta"
			],
			vec![],
			vec!["content_block_stop 0", "message_delta", "message_stop"],
			vec![],
			vec![],
			vec![],
		]
	);
}

#[test]
fn early_eof_omits_message_stop() {
	let output = run(vec![text("Hi"), finish("stop")]);
	assert_eq!(shapes(&output), &REPLY[..3]);
	assert_eq!(output.error, None);
}

#[test]
fn unreadable_chunks_are_skipped() {
	let output = run(vec![
		raw("data: {not json\n\n"),
		text("Hi"),
		finish("stop"),
		usage(3, 2, 5),
		done(),
	]);
	assert_eq!(shapes(&output), REPLY);
	assert_eq!(output.error, None);
	assert_eq!(json!(output.dropped), json!({"unread": ["chunk"]}));
}

#[test]
fn maps_rate_limit_error() {
	let output = run(vec![
		text("Hi"),
		event(&json!({"error": {
			"message": "slow down", "type": "requests", "code": "rate_limit_exceeded"
		}})),
		finish("stop"),
		usage(3, 2, 5),
		done(),
	]);
	assert_eq!(shapes(&output), [&REPLY[..3], &["error"]].concat());
	assert_eq!(
		output.sent()[3]["error"],
		json!({"type": "rate_limit_error", "message": "slow down"})
	);
	assert_eq!(output.error, None);
}

#[rstest]
#[case::usage(vec![usage(3, 2, 5)], Some(5))]
#[case::done(vec![done()], None)]
#[case::close(vec![], None)]
fn copilot_error_finish_reason(#[case] tail: Vec<Piece>, #[case] total_tokens: Option<u64>) {
	let mut pieces = vec![
		text("Hi"),
		chunk(&json!({"index": 0, "delta": {"content": " there"}, "finish_reason": "error"})),
	];
	pieces.extend(tail);
	let output = run(pieces);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 text",
			"content_block_delta 0 text_delta",
			"content_block_delta 0 text_delta",
			"error"
		]
	);
	assert_eq!(output.sent()[3]["delta"]["text"], " there");
	assert_eq!(
		output.sent()[4]["error"],
		json!({"type": "api_error",
			"message": "Upstream chat completion ended with finish_reason: error"})
	);
	assert_eq!(output.error, None);
	assert_eq!(
		output.telemetry.finish_reasons,
		Some(vec![strng::literal!("error")])
	);
	assert_eq!(output.telemetry.total_tokens, total_tokens);
}

#[test]
fn copilot_error_ignores_later_deltas() {
	let output = run(vec![
		text("Hi"),
		finish("error"),
		text("late"),
		tool(0, "call_1", "f", "{}"),
		finish("stop"),
		usage(3, 2, 5),
		done(),
	]);
	assert_eq!(shapes(&output), [&REPLY[..3], &["error"]].concat());
	assert_eq!(output.telemetry.total_tokens, Some(5));
	assert_eq!(
		output.telemetry.finish_reasons,
		Some(vec![strng::literal!("error")])
	);
}

#[rstest]
#[case::truncated(vec![raw("data: {\"id\":\"c\"")], LIMIT)]
#[case::oversized(vec![text(&"x".repeat(200)), finish("stop"), usage(3, 2, 5)], 150)]
fn invalid_sse_emits_error(#[case] tail: Vec<Piece>, #[case] limit: usize) {
	let mut pieces = vec![text("Hi")];
	pieces.extend(tail);
	let output = run_with(pieces, limit, LogContentFields::default(), true);
	assert_eq!(shapes(&output), [&REPLY[..3], &["error"]].concat());
	assert_eq!(output.sent()[3]["error"]["type"], "api_error");
	assert_eq!(output.error, None);
}

#[rstest]
#[case::before_end(vec![], [&REPLY[..3], &["error"]].concat(), true)]
#[case::after_end(vec![finish("stop"), usage(3, 2, 5)], REPLY.to_vec(), false)]
#[case::after_done(vec![finish("stop"), usage(3, 2, 5), done()], REPLY.to_vec(), false)]
fn upstream_error_only_fails_open_reply(
	#[case] tail: Vec<Piece>,
	#[case] sent: Vec<&str>,
	#[case] fails: bool,
) {
	let mut pieces = vec![text("Hi")];
	pieces.extend(tail);
	pieces.push(Piece::Fail);
	let output = run(pieces);
	assert_eq!(output.error.is_some(), fails);
	assert_eq!(shapes(&output), sent);
}

#[rstest]
#[case::tool_calls_without_call(text("Hi"), "tool_calls", "end_turn")]
#[case::function_call_without_call(text("Hi"), "function_call", "end_turn")]
#[case::tool_calls_after_unnamed_call(unnamed_call(), "tool_calls", "end_turn")]
#[case::tool_calls_after_refusal(refusal("No."), "tool_calls", "refusal")]
#[case::tool_calls_after_call(tool(0, "call_1", "get", "{}"), "tool_calls", "tool_use")]
#[case::stop_after_call(tool(0, "call_1", "get", "{}"), "stop", "tool_use")]
#[case::stop_after_closed_call(together(vec![tool(0, "call_1", "get", "{}"), text("Hi")]), "stop", "tool_use")]
#[case::stop_after_cut_call(tool(0, "call_1", "get", "{"), "stop", "end_turn")]
#[case::tool_calls_after_cut_call(
	tool(0, "call_1", "get", "{\"a\":\"}\\\""),
	"tool_calls",
	"end_turn"
)]
#[case::cut_call_after_refusal(together(vec![refusal("No."), tool(0, "call_1", "get", "{")]), "stop", "refusal")]
#[case::whole_call_beside_cut_call(
	together(vec![tool(0, "call_1", "get", "{}"), tool(1, "call_2", "get", "{")]), "stop", "tool_use",
)]
#[case::call_closed_across_deltas(
	together(vec![
		tool(0, "call_1", "get", "{\"a\":\"\\"),
		calls(&json!([{"index": 0, "function": {"arguments": "\"{\"}"}}])),
	]), "stop", "tool_use",
)]
#[case::call_with_array_arguments(tool(0, "call_1", "get", "[]"), "stop", "end_turn")]
#[case::call_with_cut_null(tool(0, "call_1", "get", "nu"), "stop", "end_turn")]
#[case::call_with_missing_value(tool(0, "call_1", "get", "{\"a\":}"), "stop", "end_turn")]
#[case::call_with_raw_text(tool(0, "call_1", "get", "Paris"), "stop", "end_turn")]
#[case::call_without_arguments(tool(0, "call_1", "get", ""), "stop", "tool_use")]
#[case::call_with_null_arguments(tool(0, "call_1", "get", "null"), "stop", "tool_use")]
#[case::unknown_after_call(tool(0, "call_1", "get", "{}"), "eos", "tool_use")]
#[case::length_after_call(tool(0, "call_1", "get", "{}"), "length", "max_tokens")]
#[case::content_filter_after_call(tool(0, "call_1", "get", "{}"), "content_filter", "refusal")]
#[case::content_filter(text("Hi"), "content_filter", "refusal")]
fn maps_finish_reason(#[case] content: Piece, #[case] reason: &str, #[case] stop_reason: &str) {
	let output = run(vec![content, finish(reason), usage(3, 2, 5), done()]);
	let delta = output
		.sent()
		.into_iter()
		.find(|event| event["type"] == "message_delta")
		.unwrap();
	assert_eq!(delta["delta"]["stop_reason"], stop_reason);
}

#[rstest]
#[case::one_chunk(vec![json!({"content": "Well, ", "refusal": "no."})], &["Well, ", "no."])]
#[case::split_with_empty_deltas(
	vec![
		json!({"content": "Well", "refusal": ""}),
		json!({"content": ", ", "refusal": null}),
		json!({"content": "", "refusal": "n"}),
		json!({"content": "", "refusal": "o."}),
	],
	&["Well, ", "no."],
)]
#[case::refusal_only(vec![json!({"refusal": "n"}), json!({"refusal": "o."})], &["no."])]
#[case::text_after_refusal(
	vec![json!({"refusal": "No"}), json!({"content": " way", "refusal": "."})],
	&["No", " way", "."],
)]
fn sends_refusal_in_its_own_block(#[case] deltas: Vec<Value>, #[case] blocks: &[&str]) {
	let pieces = || {
		let mut pieces: Vec<Piece> = deltas
			.iter()
			.map(|delta| chunk(&json!({"index": 0, "delta": delta})))
			.collect();
		pieces.extend([finish("stop"), usage(3, 2, 5), done()]);
		pieces
	};
	let logged = assert_chunk_boundaries_preserve_reply(run, pieces);
	assert_eq!(logged["completion"], json!([blocks.concat()]));

	let output = run(pieces());
	let mut sent = vec![String::new(); output.of_type("content_block_start").len()];
	for event in output.of_type("content_block_delta") {
		let index = usize::try_from(event["index"].as_u64().unwrap()).unwrap();
		sent[index].push_str(event["delta"]["text"].as_str().unwrap());
	}
	assert_eq!(sent, blocks);
	let endings = output.of_type("message_delta");
	assert_eq!(endings.len(), 1);
	assert_eq!(endings[0]["delta"]["stop_reason"], "refusal");
	assert_eq!(json!(output.dropped), json!({}));

	let unlogged = run_with(pieces(), LIMIT, LogContentFields::default(), true);
	assert_eq!(unlogged.text, output.text);
	assert_eq!(unlogged.telemetry.completion, None);
}

#[test]
fn refusal_deltas_count_toward_token_timing() {
	let output = run(vec![
		refusal("n"),
		refusal("o."),
		finish("stop"),
		usage(3, 2, 5),
	]);
	assert_eq!(gaps(&output.telemetry), 1);
}

#[test]
fn logs_reported_token_counts() {
	let output = run(vec![
		text("Hi"),
		finish("stop"),
		usage(100, 20, 115),
		done(),
	]);
	let telemetry = &output.telemetry;
	assert_eq!(telemetry.input_tokens, Some(100));
	assert_eq!(telemetry.output_tokens, Some(20));
	assert_eq!(telemetry.total_tokens, Some(115));
	assert!(telemetry.output_messages.is_none());
}

#[test]
fn logs_tool_calls_when_enabled() {
	let pieces = || {
		vec![
			tool(0, "call_1", "get", r#"{"a":"#),
			calls(&json!([{"index": 0, "function": {"arguments": "1}"}}])),
			finish("tool_calls"),
			usage(3, 2, 5),
			done(),
		]
	};
	let quiet = run_with(pieces(), LIMIT, LogContentFields::default(), true);
	assert!(quiet.telemetry.output_messages.is_none());
	let logged = run(pieces());
	assert_eq!(
		telemetry(&logged)["output_messages"],
		json!([{"role": "assistant", "finish_reason": "tool_use", "content": [
			{"type": "tool_call", "id": "call_1", "name": "get", "arguments": {"a": 1}},
		]}])
	);
}

#[test]
fn logs_completion_and_service_tier() {
	let flex = |content: &str| {
		event(&json!({"id": "c", "model": "m", "service_tier": "flex",
			"choices": [{"index": 0, "delta": {"content": content}}]}))
	};
	let output = run_with(
		vec![
			flex("Hel"),
			flex("lo"),
			finish("stop"),
			usage(3, 2, 5),
			done(),
		],
		LIMIT,
		LogContentFields {
			completion: true,
			tool_calls: false,
		},
		true,
	);
	assert_eq!(output.telemetry.completion, Some(vec!["Hello".to_string()]));
	assert_eq!(output.telemetry.service_tier.as_deref(), Some("flex"));
}

#[rstest]
#[case::priority("priority")]
#[case::ultrafast("ultrafast")]
#[case::flex("flex")]
fn logs_late_service_tier(#[case] tier: &str) {
	let output = run(vec![
		text("Hi"),
		event(&json!({"id": "c", "model": "m", "service_tier": tier,
			"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})),
		usage(1, 1, 2),
	]);
	assert_eq!(output.telemetry.service_tier.as_deref(), Some(tier));
}

#[test]
fn drops_late_service_tier_once() {
	let flex = |content: &str| {
		event(&json!({"id": "c", "model": "m", "service_tier": "flex",
			"choices": [{"index": 0, "delta": {"content": content}}]}))
	};
	let output = run(vec![
		text("a"),
		flex("b"),
		flex("c"),
		finish("stop"),
		usage(1, 2, 3),
	]);
	assert_eq!(json!(output.dropped), json!({"unread": ["service_tier"]}));
	assert_eq!(telemetry(&output)["service_tier"], "flex");
}

#[test]
fn flushes_arguments_when_tool_is_named() {
	let output = run(vec![
		calls(&json!([{"index": 0, "function": {"arguments": "{\"a\":"}}])),
		tool(0, "call_1", "f", "1}"),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 tool_use",
			"content_block_delta 0 input_json_delta",
			"content_block_stop 0",
			"message_delta",
			"message_stop",
		]
	);
	let sent = output.sent();
	assert_eq!(sent[1]["content_block"]["id"], "call_1");
	assert_eq!(sent[1]["content_block"]["name"], "f");
	assert_eq!(sent[2]["delta"]["partial_json"], "{\"a\":1}");
}

#[rstest]
#[case::cut(vec![tool(1, "b", "g", "nu")], &["nu"])]
#[case::cut_before_text(vec![tool(1, "b", "g", "nu"), text("Hi")], &["nu"])]
#[case::cut_across_deltas(vec![tool(1, "b", "g", " n"), more_arguments(1, "u")], &[" nu"])]
#[case::finished_after_text(vec![tool(1, "b", "g", "nu"), text("Hi"), more_arguments(1, "ll")], &["nu", "ll"])]
#[case::no_input(vec![tool(1, "b", "g", "nu"), more_arguments(1, "ll")], &[])]
fn cut_null_arguments_do_not_look_like_no_input(
	#[case] second_call: Vec<Piece>,
	#[case] sent: &[&str],
) {
	let mut pieces = vec![tool(0, "a", "f", "{}")];
	pieces.extend(second_call);
	pieces.extend([finish("stop"), usage(1, 1, 2)]);
	let output = run(pieces);
	let arguments: Vec<&Value> = output
		.of_type("content_block_delta")
		.into_iter()
		.filter(|event| event["index"] == 1)
		.map(|event| &event["delta"]["partial_json"])
		.collect();
	assert_eq!(arguments, sent);
	assert_eq!(
		output.of_type("message_delta")[0]["delta"]["stop_reason"],
		"tool_use"
	);
}

#[test]
fn sends_leading_whitespace_with_the_first_argument() {
	let output = run(vec![
		tool(0, "a", "f", " "),
		more_arguments(0, "\t"),
		more_arguments(0, "\n"),
		more_arguments(0, "{}"),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert!(output.after[1..3].iter().all(Vec::is_empty));
	assert_eq!(output.after[3][0]["delta"]["partial_json"], " \t\n{}");
}

#[test]
fn interleaved_calls_keep_separate_blocks() {
	let output = run(vec![
		tool(0, "call_a", "f", "{\"a\":"),
		tool(1, "call_b", "g", "{\"b\":"),
		tool(0, "call_a", "f", "1}"),
		tool(1, "call_b", "g", "2}"),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 tool_use",
			"content_block_delta 0 input_json_delta",
			"content_block_start 1 tool_use",
			"content_block_delta 1 input_json_delta",
			"content_block_delta 0 input_json_delta",
			"content_block_delta 1 input_json_delta",
			"content_block_stop 0",
			"content_block_stop 1",
			"message_delta",
			"message_stop",
		]
	);
	let arguments = |index: u64| {
		output
			.sent()
			.into_iter()
			.filter(|e| e["type"] == "content_block_delta" && e["index"] == index)
			.map(|e| e["delta"]["partial_json"].as_str().unwrap())
			.collect::<String>()
	};
	assert_eq!(arguments(0), "{\"a\":1}");
	assert_eq!(arguments(1), "{\"b\":2}");
}

#[test]
fn keeps_each_signed_reasoning_block_apart() {
	let output = run(vec![
		chunk(&json!({"index": 0, "delta": {"reasoning_content": "a"}})),
		chunk(&json!({"index": 0, "delta": {"reasoning_signature": "sig0"}})),
		chunk(&json!({"index": 0, "delta": {"reasoning_content": "b"}})),
		chunk(&json!({"index": 0, "delta": {"reasoning_signature": "sig1"}})),
		chunk(&json!({"index": 0, "delta": {"reasoning_signature": "sig2"}})),
		finish("stop"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 thinking",
			"content_block_delta 0 thinking_delta",
			"content_block_delta 0 signature_delta",
			"content_block_stop 0",
			"content_block_start 1 thinking",
			"content_block_delta 1 thinking_delta",
			"content_block_delta 1 signature_delta",
			"content_block_stop 1",
			"content_block_start 2 thinking",
			"content_block_delta 2 signature_delta",
			"content_block_stop 2",
			"message_delta",
			"message_stop",
		]
	);
	let deltas: Vec<&Value> = output
		.sent()
		.into_iter()
		.filter(|event| event["type"] == "content_block_delta")
		.map(|event| &event["delta"])
		.collect();
	assert_eq!(
		deltas,
		[
			&json!({"type": "thinking_delta", "thinking": "a"}),
			&json!({"type": "signature_delta", "signature": "sig0"}),
			&json!({"type": "thinking_delta", "thinking": "b"}),
			&json!({"type": "signature_delta", "signature": "sig1"}),
			&json!({"type": "signature_delta", "signature": "sig2"}),
		]
	);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn sends_tool_call_signatures_in_thinking_blocks() {
	let signature = json!({"google": {"thought_signature": "sig"}});
	let output = run(vec![
		calls(&json!([{"index": 0, "id": "call_a", "extra_content": signature}])),
		calls(&json!([{"index": 0, "function": {"name": "f", "arguments": "{}"}}])),
		tool(1, "call_b", "g", "{}"),
		calls(&json!([{"index": 1, "extra_content": signature}])),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 thinking",
			"content_block_delta 0 signature_delta",
			"content_block_stop 0",
			"content_block_start 1 tool_use",
			"content_block_delta 1 input_json_delta",
			"content_block_start 2 tool_use",
			"content_block_delta 2 input_json_delta",
			"content_block_start 3 thinking",
			"content_block_delta 3 signature_delta",
			"content_block_stop 3",
			"content_block_stop 1",
			"content_block_stop 2",
			"message_delta",
			"message_stop",
		]
	);
	let carriers: Vec<_> = output
		.sent()
		.into_iter()
		.filter_map(|e| e["delta"]["signature"].as_str())
		.map(|carrier| {
			let carrier = ToolCallSignatureCarrier::decode(carrier).unwrap();
			(carrier.call_id, carrier.signature)
		})
		.collect();
	assert_eq!(
		carriers,
		[
			("call_a".into(), "sig".into()),
			("call_b".into(), "sig".into())
		]
	);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn reopened_tool_block_keeps_id_and_name() {
	let output = run(vec![
		calls(&json!([{"index": 0, "id": "early"}])),
		calls(&json!([{"index": 0, "id": "latest"}])),
		calls(&json!([{"index": 0, "function": {"name": "f", "arguments": ""}}])),
		calls(&json!([{"index": 1, "function": {"name": "g", "arguments": "{}"}}])),
		calls(&json!([{"index": 0, "id": "late", "function": {"name": "renamed", "arguments": "{}"}}])),
		calls(&json!([{"index": 2, "id": "x", "function": {"arguments": "{}"}}])),
		text("t"),
		calls(&json!([{"index": 0, "function": {}}])),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 tool_use",
			"content_block_start 1 tool_use",
			"content_block_delta 1 input_json_delta",
			"content_block_delta 0 input_json_delta",
			"content_block_stop 0",
			"content_block_stop 1",
			"content_block_start 2 text",
			"content_block_delta 2 text_delta",
			"content_block_stop 2",
			"content_block_start 0 tool_use",
			"content_block_stop 0",
			"message_delta",
			"message_stop",
		]
	);
	let sent = output.sent();
	let block = |event: usize| {
		let block = &sent[event]["content_block"];
		(
			block["id"].as_str().unwrap(),
			block["name"].as_str().unwrap(),
		)
	};
	assert_eq!(block(1), ("latest", "f"));
	assert_eq!(block(2), ("tool_call_1", "g"));
	assert_eq!(block(10), ("latest", "f"));
}

#[test]
fn ignores_calls_after_message_stop() {
	let output = run(vec![
		calls(&json!([{"index": 1, "function": {"arguments": "{\"x\":"}}])),
		tool(0, "a", "f", "{}"),
		finish("tool_calls"),
		usage(1, 1, 2),
		calls(&json!([{"index": 0, "function": {"arguments": "late"}}])),
		tool(0, "b", "g", "{}"),
		tool(1, "c", "h", "1}"),
	]);
	let sent: Vec<String> = output
		.sent()
		.into_iter()
		.map(|event| {
			let block = &event["content_block"];
			let mut out = shape(event);
			if let Some(id) = block["id"].as_str() {
				write!(out, " {id} {}", block["name"].as_str().unwrap()).unwrap();
			}
			if let Some(arguments) = event["delta"]["partial_json"].as_str() {
				write!(out, " {arguments}").unwrap();
			}
			out
		})
		.collect();
	assert_eq!(
		sent,
		[
			"message_start",
			"content_block_start 0 tool_use a f",
			"content_block_delta 0 input_json_delta {}",
			"content_block_stop 0",
			"message_delta",
			"message_stop",
		]
	);
}

#[rstest]
#[case::unnamed(json!({}), &[], &["error"])]
#[case::named(
	json!({"name": "f"}),
	&["content_block_stop 0", "content_block_start 1 tool_use", "content_block_delta 1 input_json_delta"],
	&["content_block_delta 1 input_json_delta", "error"],
)]
fn buffer_limit_counts_tool_arguments(
	#[case] mut function: Value,
	#[case] first: &[&str],
	#[case] crossing: &[&str],
) {
	function["arguments"] = json!("x".repeat(100));
	let more = || calls(&json!([{"index": 0, "function": {"arguments": "x".repeat(100)}}]));
	let pieces = vec![
		text("Hi"),
		calls(&json!([{"index": 0, "id": "call_1", "function": function}])),
		more(),
		more(),
		finish("tool_calls"),
		usage(1, 1, 2),
	];
	let output = run_with(pieces, 300, LOG_ALL, true);
	let events = events_by_piece(&output, shape);
	assert_eq!(events[0], REPLY[..3]);
	assert_eq!(events[1], first);
	assert_eq!(events[2], crossing);
	assert!(events[3..].iter().all(Vec::is_empty));
	assert_eq!(
		output.sent().last().unwrap()["error"],
		json!({"type": "api_error", "message": "response was too large"})
	);
}

#[test]
fn maps_matched_stop_and_cache_usage() {
	let output = run(vec![
		text("Hi"),
		chunk(&json!({"index": 0, "delta": {}, "finish_reason": "stop", "matched_stop": "END"})),
		event(&json!({"id": "c", "model": "m", "choices": [], "usage": {
			"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
			"prompt_tokens_details": {"cached_tokens": 3, "cache_write_tokens": 2}}})),
	]);
	let sent = output.sent();
	let delta = sent.iter().find(|e| e["type"] == "message_delta").unwrap();
	assert_eq!(delta["delta"]["stop_reason"], "stop_sequence");
	assert_eq!(delta["delta"]["stop_sequence"], "END");
	assert_eq!(delta["usage"]["input_tokens"], 5);
	assert_eq!(delta["usage"]["cache_creation_input_tokens"], 2);
	assert_eq!(delta["usage"]["cache_read_input_tokens"], 3);
	assert_eq!(output.telemetry.input_tokens, Some(10));
	assert_eq!(output.telemetry.cache_creation_input_tokens, Some(2));
	assert_eq!(output.telemetry.cached_input_tokens, Some(3));
}

#[test]
fn drops_signature_after_a_call_that_follows_signed_reasoning() {
	let output = run(vec![
		chunk(&json!({"index": 0, "delta": {"reasoning_content": "a", "reasoning_signature": "sig0"}})),
		tool(0, "p", "f", "{}"),
		chunk(&json!({"index": 0, "delta": {"reasoning_signature": "sig1"}})),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 thinking",
			"content_block_delta 0 thinking_delta",
			"content_block_delta 0 signature_delta",
			"content_block_stop 0",
			"content_block_start 1 tool_use",
			"content_block_delta 1 input_json_delta",
			"content_block_stop 1",
			"message_delta",
			"message_stop",
		]
	);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": ["reasoning signature"]})
	);
}

#[test]
fn drops_signature_after_text() {
	let output = run(vec![
		chunk(&json!({"index": 0, "delta": {"reasoning_content": "think"}})),
		text("Hi"),
		chunk(&json!({"index": 0, "delta": {"reasoning_signature": "sig"}})),
		finish("stop"),
		usage(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 thinking",
			"content_block_delta 0 thinking_delta",
			"content_block_stop 0",
			"content_block_start 1 text",
			"content_block_delta 1 text_delta",
			"content_block_stop 1",
			"message_delta",
			"message_stop",
		]
	);
	assert_eq!(gaps(&output.telemetry), 1);
}

#[test]
fn starts_with_metadata_only_chunk() {
	let output = run(vec![
		event(&json!({"id": "first", "model": "m1", "choices": []})),
		event(&json!({"id": "later", "model": "m2",
			"choices": [{"index": 0, "delta": {"content": "Hi"}}]})),
		done(),
	]);
	assert_eq!(output.sent()[0]["message"]["id"], "first");
	assert_eq!(output.sent()[0]["message"]["model"], "m1");
}

#[rstest]
#[case::azure_preamble(vec![
	event(&json!({"id": "", "model": "", "choices": [],
		"prompt_filter_results": [{"prompt_index": 0, "content_filter_results": {}}]})),
	done(),
])]
#[case::done_only(vec![done()])]
fn done_without_reply_metadata(#[case] pieces: Vec<Piece>) {
	let output = run(pieces);
	assert_eq!(shapes(&output), ["message_start", "error"]);
	assert_eq!(
		output.sent()[1]["error"],
		json!({
			"type": "api_error",
			"message": "could not read content or a finish reason from the upstream response",
		})
	);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry.get("provider_model"), None);
	assert_eq!(telemetry.get("response_id"), None);
}

#[rstest]
#[case::named_later(vec![
	calls(&json!([{"index": 0, "id": "p", "function": {"arguments": "{"}}])),
	calls(&json!([{"index": 0, "function": {"name": "f", "arguments": "}"}}])),
], 1)]
#[case::never_named(vec![calls(&json!([{"index": 0, "id": "p", "function": {"arguments": "{}"}}]))], 0)]
fn emitted_arguments_count_toward_token_timing(
	#[case] calls: Vec<Piece>,
	#[case] gaps_after_text: u64,
) {
	let mut pieces = vec![text("a")];
	pieces.extend(calls);
	pieces.extend([finish("tool_calls"), usage(1, 2, 3), done()]);
	let output = run(pieces);
	assert_eq!(gaps(&output.telemetry), gaps_after_text);
}

#[test]
fn reports_unnamed_call_as_dropped() {
	let output = run(vec![unnamed_call(), finish("tool_calls"), usage(1, 1, 2)]);
	assert_eq!(
		shapes(&output),
		["message_start", "message_delta", "message_stop"]
	);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": ["tool call 0"]})
	);
}

#[rstest]
#[case::client_disconnect(vec![], false)]
#[case::upstream_failure(vec![Piece::Fail], true)]
fn logs_partial_reply(#[case] tail: Vec<Piece>, #[case] close: bool) {
	let mut pieces = vec![
		event(&json!({"id": "c", "model": "m", "service_tier": "flex",
			"choices": [{"index": 0, "delta": {"content": "Hi"}}]})),
		finish("stop"),
	];
	pieces.extend(tail);
	let output = run_with(pieces, LIMIT, LOG_ALL, close);
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["completion"], json!(["Hi"]));
	assert_eq!(telemetry["finish_reasons"], json!(["stop"]));
	assert_eq!(telemetry["service_tier"], "flex");
	assert_eq!(telemetry["provider_model"], "m");
	assert_eq!(telemetry.get("input_tokens"), None);
}

#[rstest]
#[case::error_body(failure())]
#[case::error_finish_reason(finish("error"))]
fn logs_failed_calls_without_stop_reason(#[case] failure: Piece) {
	let output = run(vec![tool(0, "p", "f", "{}"), failure, done()]);
	let sent = output.sent();
	assert_eq!(sent.last().unwrap()["type"], "error");
	assert!(sent.iter().all(|event| event["type"] != "message_delta"));
	let telemetry = telemetry(&output);
	let calls = &telemetry["output_messages"][0];
	assert_eq!(calls["content"].as_array().unwrap().len(), 1);
	assert_eq!(calls.get("finish_reason"), None, "{calls}");
}

#[test]
fn omits_calls_after_error_from_logs() {
	let output = run(vec![
		tool(0, "p", "f", "{\"a\""),
		failure(),
		calls(&json!([{"index": 0, "function": {"arguments": ":1}"}}])),
		tool(1, "q", "g", "{}"),
		done(),
	]);
	let calls = &telemetry(&output)["output_messages"][0]["content"];
	assert_eq!(
		calls,
		&json!([{"type": "tool_call", "id": "p", "name": "f", "arguments": "{\"a\""}])
	);
}

#[rstest]
#[case::done(vec![done()])]
#[case::eof(vec![])]
fn logs_usage_after_error(#[case] tail: Vec<Piece>) {
	let mut pieces = vec![text("a"), failure(), usage(1, 2, 3)];
	pieces.extend(tail);
	let output = run(pieces);
	assert_eq!(output.sent().last().unwrap()["type"], "error");
	let telemetry = telemetry(&output);
	assert_eq!(telemetry["input_tokens"], 1);
	assert_eq!(telemetry["output_tokens"], 2);
	assert_eq!(telemetry["total_tokens"], 3);
}

#[test]
fn reports_dropped_fields() {
	let pieces = || {
		vec![
			event(
				&json!({"id": "c1", "model": "gpt-x", "service_tier": "flex", "choices": [
					{"index": 0, "delta": {"content": "a"}},
					{"index": 1, "delta": {"content": "b"}},
				]}),
			),
			chunk(&json!({"index": 0, "delta": {"refusal": "no"}})),
			chunk(&json!({"index": 0, "delta": {"function_call": {"name": "f", "arguments": "{}"}}})),
			chunk(&json!({"index": 0, "delta": {"reasoning_signature": "s"}})),
			tool(0, "call_1", "g", "{}"),
			calls(&json!([{"index": 1, "id": "call_2", "function": {"arguments": "{"}}])),
			finish("tool_calls"),
			event(&json!({"id": "c1", "model": "gpt-x", "choices": [],
				"usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3,
				"prompt_tokens_details": {"audio_tokens": 1}}})),
			done(),
		]
	};
	let logged = assert_chunk_boundaries_preserve_reply(run, pieces);
	assert_eq!(logged["completion"], json!(["ano"]));
	let output = run(pieces());
	assert_eq!(
		json!(output.dropped),
		json!({
			"unread": [
				"choices[1]",
				"choices[0].delta.function_call",
			],
			"unsupported": [
				"service_tier",
				"reasoning signature",
				"tool call 1",
				"usage audio tokens",
			],
		})
	);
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
			crate::conversion::completions::from_messages::translate_stream(body, limit, log, log_content)
		},
		pieces,
		close,
	)
}

/// The event type, then the block index and the block or delta type when the event has them.
fn shape(event: &Value) -> String {
	let mut out = event["type"].as_str().unwrap_or_default().to_string();
	if let Some(index) = event["index"].as_u64() {
		write!(out, " {index}").unwrap();
	}
	for key in ["content_block", "delta"] {
		if let Some(kind) = event[key]["type"].as_str() {
			out.push(' ');
			out.push_str(kind);
		}
	}
	out
}

fn shapes(output: &Output) -> Vec<String> {
	output.sent().into_iter().map(shape).collect()
}

fn chunk(choice: &Value) -> Piece {
	event(&json!({"id": "c", "model": "m", "choices": [choice]}))
}

fn usage(prompt: u64, completion: u64, total: u64) -> Piece {
	event(&json!({"id": "c", "model": "m", "choices": [],
		"usage": {"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": total}}))
}

fn text(content: &str) -> Piece {
	chunk(&json!({"index": 0, "delta": {"content": content}}))
}

fn refusal(refusal: &str) -> Piece {
	chunk(&json!({"index": 0, "delta": {"refusal": refusal}}))
}

fn finish(reason: &str) -> Piece {
	chunk(&json!({"index": 0, "delta": {}, "finish_reason": reason}))
}

fn tool(index: u32, id: &str, name: &str, arguments: &str) -> Piece {
	chunk(&json!({"index": 0, "delta": {"tool_calls": [
		{"index": index, "id": id, "type": "function", "function": {"name": name, "arguments": arguments}}
	]}}))
}

fn calls(calls: &Value) -> Piece {
	chunk(&json!({"index": 0, "delta": {"tool_calls": calls}}))
}

fn more_arguments(index: u32, arguments: &str) -> Piece {
	calls(&json!([{"index": index, "function": {"arguments": arguments}}]))
}

fn unnamed_call() -> Piece {
	calls(&json!([{"index": 0, "id": "call_1", "function": {"arguments": "{}"}}]))
}

fn done() -> Piece {
	raw("data: [DONE]\n\n")
}

fn failure() -> Piece {
	event(&json!({"error": {"message": "boom", "type": "server_error"}}))
}
