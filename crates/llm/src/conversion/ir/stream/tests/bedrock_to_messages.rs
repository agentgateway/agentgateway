//! Bedrock Converse replies, served to Anthropic Messages clients.

use super::bedrock_events::*;
use super::*;
use crate::conversion::bedrock::BedrockToolNameMap;

#[test]
fn streams_each_block_as_it_arrives() {
	let output = run(vec![
		start(),
		reasoning(0, "a"),
		signature(0, "sig"),
		stop(0),
		redacted(1, "AAA="),
		redacted(1, "AQI="),
		stop(1),
		text(2, "b"),
		stop(2),
		tool_start(3, "tooluse_1", "lookup"),
		tool_input(3, r#"{"q":1}"#),
		stop(3),
		tool_start(4, "tooluse_2", "now"),
		stop(4),
		message_stop("tool_use"),
		metadata(5, 2, 7),
	]);
	assert_eq!(
		events_by_piece(&output, shape),
		vec![
			vec!["message_start"],
			vec![
				"content_block_start 0 thinking",
				"content_block_delta 0 thinking_delta"
			],
			vec![
				"content_block_delta 0 signature_delta",
				"content_block_stop 0"
			],
			vec![],
			vec![],
			vec![],
			vec![
				"content_block_start 1 redacted_thinking",
				"content_block_stop 1"
			],
			vec![
				"content_block_start 2 text",
				"content_block_delta 2 text_delta"
			],
			vec!["content_block_stop 2"],
			vec!["content_block_start 3 tool_use"],
			vec!["content_block_delta 3 input_json_delta"],
			vec!["content_block_stop 3"],
			vec!["content_block_start 4 tool_use"],
			vec![
				"content_block_delta 4 input_json_delta",
				"content_block_stop 4"
			],
			vec![],
			vec!["message_delta", "message_stop"],
			vec![],
		]
	);
	let sent = output.sent();
	let message = &sent[0]["message"];
	assert!(message["id"].as_str().unwrap().starts_with("msg_"));
	assert_eq!(message["model"], "input-model");
	assert_eq!(sent[3]["delta"]["signature"], "sig");
	assert_eq!(sent[5]["content_block"]["data"], "AAABAg==");
	assert_eq!(
		sent[10]["content_block"],
		json!({"type": "tool_use", "id": "tooluse_1", "name": "lookup", "input": {}})
	);
	assert_eq!(sent[14]["delta"]["partial_json"], "{}");
	assert_eq!(
		*sent[16],
		json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null},
			"usage": {"input_tokens": 5, "output_tokens": 2}})
	);
	assert_eq!(output.error, None);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn keeps_each_signed_reasoning_block_apart() {
	let output = run(vec![
		start(),
		reasoning(0, "a"),
		signature(0, "sig0"),
		stop(0),
		reasoning(1, "b"),
		signature(1, "sig1"),
		stop(1),
		message_stop("end_turn"),
	]);
	let deltas: Vec<String> = output
		.sent()
		.into_iter()
		.filter(|event| event["type"] == "content_block_delta")
		.map(|event| format!("{} {}", event["index"], event["delta"]))
		.collect();
	assert_eq!(
		deltas,
		[
			r#"0 {"type":"thinking_delta","thinking":"a"}"#,
			r#"0 {"type":"signature_delta","signature":"sig0"}"#,
			r#"1 {"type":"thinking_delta","thinking":"b"}"#,
			r#"1 {"type":"signature_delta","signature":"sig1"}"#,
		]
	);
}

#[rstest]
#[case::redacted_reasoning(vec![redacted(0, "AAA="), stop(0)], None)]
#[case::text(vec![text(0, "a"), stop(0)], None)]
#[case::unsigned_reasoning(vec![reasoning(0, "a"), stop(0)], None)]
#[case::signed_reasoning(vec![reasoning(0, "a"), signature(0, "sig0"), stop(0)], Some("0 sig0"))]
fn keeps_a_signature_only_block_after(
	#[case] first: Vec<Piece>,
	#[case] first_signature: Option<&str>,
) {
	let mut pieces = vec![start()];
	pieces.extend(first);
	pieces.extend([signature(1, "sig1"), stop(1), message_stop("end_turn")]);
	let output = run(pieces);
	let signatures: Vec<String> = output
		.sent()
		.into_iter()
		.filter_map(|event| {
			let signature = event["delta"]["signature"].as_str()?;
			Some(format!("{} {signature}", event["index"]))
		})
		.collect();
	let expected: Vec<&str> = first_signature.into_iter().chain(["1 sig1"]).collect();
	assert_eq!(signatures, expected);
	assert!(shapes(&output).contains(&"content_block_start 1 thinking".to_string()));
	assert!(shapes(&output).contains(&"content_block_stop 1".to_string()));
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn keeps_unsigned_reasoning_blocks_apart() {
	let output = run(vec![
		start(),
		reasoning(0, "a"),
		stop(0),
		reasoning(1, "b"),
		stop(1),
		message_stop("end_turn"),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 thinking",
			"content_block_delta 0 thinking_delta",
			"content_block_stop 0",
			"content_block_start 1 thinking",
			"content_block_delta 1 thinking_delta",
			"content_block_stop 1",
			"message_delta",
			"message_stop",
		]
	);
}

#[test]
fn starts_a_block_for_each_text_part() {
	let output = run(vec![
		start(),
		text(0, "a"),
		stop(0),
		text(1, "b"),
		stop(1),
		message_stop("end_turn"),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		shapes(&output),
		[
			"message_start",
			"content_block_start 0 text",
			"content_block_delta 0 text_delta",
			"content_block_stop 0",
			"content_block_start 1 text",
			"content_block_delta 1 text_delta",
			"content_block_stop 1",
			"message_delta",
			"message_stop",
		]
	);
}

#[test]
fn restores_client_tool_names() {
	let mut names = BedrockToolNameMap::default();
	let sent = names.register("my.tool");
	let output = drive(
		|body, log| {
			crate::conversion::bedrock::from_messages::translate_stream(
				body,
				LIMIT,
				log,
				"input-model",
				"request-id",
				LOG_ALL,
				Some(names),
			)
		},
		vec![
			start(),
			tool_start(0, "tooluse_1", &sent),
			stop(0),
			message_stop("tool_use"),
		],
		true,
	);
	assert_eq!(output.sent()[1]["content_block"]["name"], "my.tool");
}

#[rstest]
#[case::end_turn("end_turn", json!("end_turn"))]
#[case::stop_sequence("stop_sequence", json!("stop_sequence"))]
#[case::max_tokens("max_tokens", json!("max_tokens"))]
#[case::context_window(
	"model_context_window_exceeded",
	json!("model_context_window_exceeded")
)]
#[case::guardrail("guardrail_intervened", json!("refusal"))]
#[case::content_filtered("content_filtered", json!("refusal"))]
#[case::unknown("something_new", json!("end_turn"))]
fn maps_stop_reason(#[case] reason: &str, #[case] expected: Value) {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop(reason),
		metadata(1, 1, 2),
	]);
	let delta = output.sent()[4];
	assert_eq!(delta["type"], "message_delta");
	assert_eq!(delta["delta"]["stop_reason"], expected);
	assert_eq!(delta["usage"]["output_tokens"], 1);
}

#[rstest]
fn fails_the_reply_when_the_model_output_is_malformed(
	#[values("malformed_model_output", "malformed_tool_use")] reason: &str,
) {
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "lookup"),
		stop(0),
		message_stop(reason),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		output.after[4],
		[json!({"type": "error", "error": {"type": "api_error",
			"message": format!("Bedrock ended the reply with {reason}")}})]
	);
	assert_eq!(output.at_end, Vec::<Value>::new());
}

#[test]
fn fails_the_reply_when_tool_input_is_unreadable() {
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "lookup"),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": null}}}),
		),
		stop(0),
		message_stop("tool_use"),
	]);
	assert_eq!(events_by_piece(&output, shape)[2..].concat(), ["error"]);
	assert!(output.telemetry.output_messages.is_none());
}

#[test]
fn splits_cache_writes_by_how_long_they_last() {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop("end_turn"),
		aws(
			"metadata",
			&json!({"usage": {"inputTokens": 5, "outputTokens": 2, "totalTokens": 13,
				"cacheWriteInputTokens": 6, "cacheDetails": [{"ttl": "1h", "inputTokens": 6}]}}),
		),
	]);
	assert_eq!(
		output.of_type("message_delta")[0]["usage"],
		json!({"input_tokens": 5, "output_tokens": 2, "cache_creation_input_tokens": 6,
			"cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 6}})
	);
}

#[test]
fn ends_with_usage_from_metadata() {
	let output = run(vec![
		start(),
		text(0, "a"),
		stop(0),
		message_stop("end_turn"),
		metadata(3, 1, 4),
	]);
	let sent = events_by_piece(&output, shape);
	assert_eq!(sent[3], Vec::<String>::new());
	assert_eq!(sent[4], ["message_delta", "message_stop"]);
	assert_eq!(output.sent()[4]["usage"]["input_tokens"], 3);
}

#[test]
fn reports_zero_tokens_when_metadata_never_arrives() {
	let output = run(vec![start(), text(0, "a"), message_stop("end_turn")]);
	assert_eq!(
		output.at_end.iter().map(shape).collect::<Vec<_>>(),
		["content_block_stop 0", "message_delta", "message_stop"]
	);
	assert_eq!(
		output.at_end[1]["usage"],
		json!({"input_tokens": 0, "output_tokens": 0})
	);
	assert_eq!(output.telemetry.input_tokens, None);
	assert_eq!(output.telemetry.output_tokens, None);
	assert_eq!(output.error, None);
}

#[test]
fn reports_initial_throttling_exception() {
	let output = run(vec![exception("throttlingException", "slow down")]);
	assert_eq!(
		output.sent(),
		[&json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}})]
	);
	assert_eq!(output.error, None);
}

#[test]
fn leaves_the_reply_open_after_midstream_exception() {
	let output = run(vec![
		start(),
		text(0, "a"),
		exception("modelStreamErrorException", "boom"),
		text(0, "b"),
	]);
	assert_eq!(
		events_by_piece(&output, shape),
		vec![
			vec!["message_start"],
			vec![
				"content_block_start 0 text",
				"content_block_delta 0 text_delta"
			],
			vec!["error"],
			vec![],
			vec![],
		]
	);
	assert_eq!(
		output.sent()[3]["error"],
		json!({"type": "api_error", "message": "boom"})
	);
}

#[test]
fn rejects_eof_without_message_stop() {
	let output = run(vec![start(), text(0, "a")]);
	assert_eq!(
		output.at_end.iter().map(shape).collect::<Vec<_>>(),
		["error"]
	);
	assert_eq!(
		output.at_end[0]["error"]["message"],
		"Stream ended before the reply finished"
	);
}

#[rstest]
#[case::first(0, json!("not base64"))]
#[case::between(1, json!("not base64"))]
#[case::last(2, json!("not base64"))]
#[case::null(1, Value::Null)]
#[case::object(0, json!({}))]
fn drops_redacted_reasoning_with_an_unreadable_fragment(
	#[case] position: usize,
	#[case] invalid: Value,
) {
	let mut fragments = vec![redacted(0, "AAA="), redacted(0, "AQI=")];
	fragments.insert(position, redacted(0, invalid));
	let mut pieces = vec![start()];
	pieces.extend(fragments);
	pieces.extend([
		stop(0),
		text(1, "a"),
		stop(1),
		message_stop("end_turn"),
		metadata(3, 1, 4),
	]);
	let output = run(pieces);
	assert_eq!(
		output.sent().into_iter().map(shape).collect::<Vec<_>>(),
		[
			"message_start",
			"content_block_start 0 text",
			"content_block_delta 0 text_delta",
			"content_block_stop 0",
			"message_delta",
			"message_stop",
		]
	);
	assert_eq!(
		json!(output.dropped),
		json!({"unread": ["contentBlockDelta[0].reasoningContent.redactedContent"]})
	);
}

#[test]
fn fails_once_redacted_reasoning_passes_the_buffer_limit() {
	let fragment = "A".repeat(96);
	let mut pieces = vec![start(), text(0, "a"), stop(0)];
	pieces.extend((0..5).map(|_| redacted(1, &fragment)));
	pieces.extend([stop(1), message_stop("end_turn"), metadata(3, 1, 4)]);
	let output = run_with(pieces, 300, LOG_ALL, true);
	let sent = events_by_piece(&output, shape);
	assert_eq!(sent[7], ["error"]);
	assert!(sent[8..].iter().all(Vec::is_empty));
	assert_eq!(
		output.sent().last().unwrap()["error"],
		json!({"type": "api_error", "message": "response was too large"})
	);
	assert_eq!(output.telemetry.input_tokens, Some(3));
}

#[test]
fn logs_text_calls_and_provider_stop_reason() {
	let output = run(vec![
		start(),
		text(0, "hi"),
		stop(0),
		tool_start(1, "tooluse_1", "lookup"),
		tool_input(1, r#"{"q":1}"#),
		stop(1),
		message_stop("tool_use"),
		metadata(5, 2, 7),
	]);
	let logged = telemetry(&output);
	assert_eq!(logged["completion"], json!(["hi"]));
	assert_eq!(logged["finish_reasons"], json!(["tool_use"]));
	assert_eq!(logged["total_tokens"], 7);
	let calls = &logged["output_messages"][0];
	assert_eq!(
		calls["content"],
		json!([{"type": "tool_call", "id": "tooluse_1", "name": "lookup", "arguments": {"q": 1}}])
	);
	assert_eq!(calls["finish_reason"], "tool_use");
}

#[test]
fn chunk_boundaries_preserve_reply() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			start(),
			reasoning(0, "a"),
			signature(0, "sig"),
			stop(0),
			redacted(1, "AAA="),
			stop(1),
			text(2, "b"),
			stop(2),
			tool_start(3, "tooluse_1", "lookup"),
			tool_input(3, r#"{"q":1}"#),
			stop(3),
			message_stop("tool_use"),
			metadata(5, 2, 7),
		]
	});
	assert_eq!(logged["total_tokens"], 7);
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
			crate::conversion::bedrock::from_messages::translate_stream(
				body,
				limit,
				log,
				"input-model",
				"request-id",
				log_content,
				None,
			)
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
