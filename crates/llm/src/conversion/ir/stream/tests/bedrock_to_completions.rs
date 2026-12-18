//! Bedrock Converse replies, served to Chat Completions clients.

use aws_smithy_types::event_stream::{Header, HeaderValue, Message};

use super::*;
use crate::conversion::bedrock::BedrockToolNameMap;
use crate::conversion::ir::bedrock::StreamReader;
use crate::conversion::ir::completions::StreamWriter;
use crate::conversion::ir::stream::{Telemetry, Translation};

#[test]
fn streams_reasoning_text_and_calls_in_order() {
	let output = run(vec![
		start(),
		reasoning(0, "a"),
		signature(0, "sig"),
		stop(0),
		text(1, "b"),
		stop(1),
		tool_start(2, "tooluse_1", "lookup"),
		tool_input(2, r#"{"q""#),
		tool_input(2, ":1}"),
		stop(2),
		message_stop("tool_use"),
		metadata(5, 2, 7),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"role, reasoning_content "a""#],
			vec![r#"reasoning_signature "sig""#],
			vec![],
			vec![r#"content "b""#],
			vec![],
			vec!["call 0 id=tooluse_1 name=lookup"],
			vec![r#"call 0 arguments={"q""#],
			vec!["call 0 arguments=:1}"],
			vec![],
			vec![],
			vec!["finish tool_calls, usage 5+2=7", DONE],
			vec![],
		]
	);
	let first = output.sent()[0];
	assert_eq!(first["id"], "request-id");
	assert_eq!(first["model"], "input-model");
	assert_eq!(output.error, None);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn sends_empty_object_for_tool_without_arguments() {
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "now"),
		tool_input(0, ""),
		stop(0),
		message_stop("tool_use"),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		output
			.sent()
			.iter()
			.map(|event| describe(event))
			.collect::<Vec<_>>(),
		[
			"role, call 0 id=tooluse_1 name=now",
			"call 0 arguments={}",
			"finish tool_calls, usage 1+1=2",
			DONE,
		]
	);
}

#[rstest]
#[case::null_input(json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": null}}}).to_string())]
#[case::missing_input(json!({"contentBlockIndex": 0, "delta": {"toolUse": {}}}).to_string())]
#[case::object_input(json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": {"q": 1}}}}).to_string())]
#[case::missing_index(json!({"delta": {"toolUse": {"input": "{}"}}}).to_string())]
#[case::invalid_json("{".to_string())]
fn fails_the_reply_when_tool_input_is_unreadable(#[case] delta: String) {
	let delta = Message::new(delta.into_bytes()).add_header(Header::new(
		":event-type",
		HeaderValue::String("contentBlockDelta".into()),
	));
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "f"),
		encode(&delta),
		stop(0),
		message_stop("tool_use"),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		events_by_piece(&output, describe)[2..].concat(),
		[r#"error "server_error": "Bedrock sent tool input that cannot be read""#]
	);
	assert_eq!(output.telemetry.input_tokens, Some(1));
	assert!(output.telemetry.output_messages.is_none());
}

#[test]
fn logs_completed_calls_before_unreadable_tool_input() {
	let output = run(vec![
		start(),
		tool_start(0, "a", "first"),
		stop(0),
		tool_start(1, "b", "second"),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 1, "delta": {"toolUse": {}}}),
		),
		stop(1),
		message_stop("tool_use"),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		telemetry(&output)["output_messages"][0]["content"],
		json!([{"type": "tool_call", "id": "a", "name": "first", "arguments": {}}])
	);
}

#[test]
fn drops_unreadable_events_that_carry_no_tool_input() {
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "f"),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 0, "delta": {"somethingNew": {}}}),
		),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 1, "delta": {"toolUse": {"input": null}}}),
		),
		tool_input(0, "{}"),
		stop(0),
		message_stop("tool_use"),
	]);
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		["finish tool_calls", DONE]
	);
}

#[test]
fn numbers_calls_apart_from_blocks() {
	let output = run(vec![
		start(),
		text(0, "a"),
		stop(0),
		tool_start(1, "tooluse_1", "f"),
		stop(1),
		tool_start(2, "tooluse_2", "g"),
		tool_input(2, "{}"),
		stop(2),
		message_stop("tool_use"),
	]);
	let calls: Vec<String> = output
		.sent()
		.into_iter()
		.filter_map(|event| {
			let call = event["choices"][0]["delta"]["tool_calls"].get(0)?;
			Some(format!("{} {}", call["index"], call["function"]))
		})
		.collect();
	assert_eq!(
		calls,
		[
			r#"0 {"name":"f"}"#,
			r#"0 {"arguments":"{}"}"#,
			r#"1 {"name":"g"}"#,
			r#"1 {"arguments":"{}"}"#,
		]
	);
}

#[test]
fn restores_client_tool_names() {
	let mut names = BedrockToolNameMap::default();
	let sent = names.register("my.tool");
	assert_ne!(sent, "my.tool");
	let output = drive(
		|body, log| {
			crate::conversion::bedrock::from_completions::translate_stream(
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
	assert_eq!(
		output.sent()[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
		"my.tool"
	);
	let logged = telemetry(&output);
	assert_eq!(
		logged["output_messages"][0]["content"][0]["name"],
		"my.tool"
	);
}

#[test]
fn waits_for_usage_after_message_stop() {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop("end_turn"),
		metadata(3, 1, 4),
		text(1, "ignored"),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"role, content "a""#],
			vec![],
			vec!["finish stop, usage 3+1=4", DONE],
			vec![],
			vec![],
		]
	);
}

#[test]
fn finishes_without_usage_when_metadata_never_arrives() {
	let output = run(vec![start(), text(0, "a"), message_stop("end_turn")]);
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		["finish stop", DONE]
	);
	assert_eq!(output.error, None);
}

#[rstest]
#[case::end_turn("end_turn", "finish stop")]
#[case::stop_sequence("stop_sequence", "finish stop")]
#[case::max_tokens("max_tokens", "finish length")]
#[case::context_window("model_context_window_exceeded", "finish length")]
#[case::guardrail("guardrail_intervened", "finish content_filter")]
#[case::content_filtered("content_filtered", "finish content_filter")]
#[case::unknown("something_new", "")]
fn maps_stop_reason(#[case] reason: &str, #[case] expected: &str) {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop(reason),
		metadata(1, 1, 2),
	]);
	let usage = "usage 1+1=2";
	let expected = if expected.is_empty() {
		usage.to_string()
	} else {
		format!("{expected}, {usage}")
	};
	assert_eq!(
		output.after[3].iter().map(describe).collect::<Vec<_>>(),
		[expected.as_str(), DONE]
	);
	assert_eq!(
		output.telemetry.finish_reasons,
		Some(vec![strng::new(reason)])
	);
}

#[rstest]
fn fails_the_reply_when_the_model_output_is_malformed(
	#[values("malformed_model_output", "malformed_tool_use")] reason: &str,
) {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop(reason),
		metadata(1, 1, 2),
	]);
	assert_eq!(
		output.after[3].iter().map(describe).collect::<Vec<_>>(),
		[format!(
			r#"error "server_error": "Bedrock ended the reply with {reason}""#
		)]
	);
	assert_eq!(output.at_end, Vec::<Value>::new());
	assert_eq!(
		output.telemetry.finish_reasons,
		Some(vec![strng::new(reason)])
	);
	assert_eq!(output.telemetry.input_tokens, Some(1));
}

#[rstest]
#[case::at_limit(1024)]
#[case::over_limit(1025)]
fn bounds_logged_stop_reason(#[case] len: usize) {
	let reason = "r".repeat(len);
	let output = run(vec![start(), message_stop(&reason)]);
	let logged = output.telemetry.finish_reasons.unwrap().remove(0);
	if len == 1024 {
		assert_eq!(logged.as_str(), reason);
	} else {
		assert!(logged.len() <= 1024, "logged {} bytes", logged.len());
	}
}

#[test]
fn logs_usage_text_calls_and_provider_stop_reason() {
	let output = run(vec![
		start(),
		text(0, "hi"),
		stop(0),
		tool_start(1, "tooluse_1", "lookup"),
		tool_input(1, r#"{"q":1}"#),
		stop(1),
		message_stop("tool_use"),
		aws(
			"metadata",
			&json!({"usage": {"inputTokens": 5, "outputTokens": 2, "totalTokens": 17,
				"cacheReadInputTokens": 4, "cacheWriteInputTokens": 6,
				"cacheDetails": [{"ttl": "1h", "inputTokens": 6}]},
				"metrics": {"latencyMs": 10}}),
		),
	]);
	let logged = telemetry(&output);
	assert_eq!(logged["input_tokens"], 5);
	assert_eq!(logged["output_tokens"], 2);
	assert_eq!(logged["total_tokens"], 17);
	assert_eq!(logged["cached_input_tokens"], 4);
	assert_eq!(logged["cache_creation_input_tokens"], 6);
	assert_eq!(logged["cache_creation_1h_input_tokens"], 6);
	assert_eq!(logged["finish_reasons"], json!(["tool_use"]));
	assert_eq!(logged["completion"], json!(["hi"]));
	let calls = &logged["output_messages"][0];
	assert_eq!(
		calls["content"],
		json!([{"type": "tool_call", "id": "tooluse_1", "name": "lookup", "arguments": {"q": 1}}])
	);
	assert_eq!(calls["finish_reason"], "tool_calls");
	let finish = output.sent()[output.sent().len() - 2];
	let usage = &finish["usage"];
	assert_eq!(usage["prompt_tokens"], 15);
	assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 4);
}

#[test]
fn logs_partial_text_and_calls_on_disconnect() {
	let output = run_with(
		vec![
			start(),
			text(0, "a"),
			stop(0),
			tool_start(1, "tooluse_1", "lookup"),
			tool_input(1, r#"{"q""#),
		],
		LIMIT,
		LOG_ALL,
		false,
	);
	let logged = telemetry(&output);
	assert_eq!(logged["completion"], json!(["a"]));
	assert_eq!(logged["output_messages"][0]["content"][0]["name"], "lookup");
}

#[test]
fn omits_text_and_calls_when_logging_is_disabled() {
	let output = run_with(
		vec![
			start(),
			text(0, "a"),
			tool_start(1, "tooluse_1", "lookup"),
			stop(1),
			message_stop("tool_use"),
		],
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
		start(),
		text(0, "a"),
		stop(0),
		tool_start(1, "tooluse_1", "f"),
		tool_input(1, "{}"),
		message_stop("tool_use"),
	]);
	assert!(output.telemetry.first_token.is_some());
	assert_eq!(gaps(&output.telemetry), 2);
}

#[test]
fn drops_what_it_cannot_read() {
	let output = run(vec![
		start(),
		aws("somethingNew", &json!({})),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 0, "delta": {"citation": {"title": "t"}}}),
		),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 1, "delta": {"reasoningContent": {"redactedContent": "AAAA"}}}),
		),
		tool_input(2, "{}"),
		aws(
			"messageStop",
			&json!({"stopReason": "end_turn", "additionalModelResponseFields": {"x": 1}}),
		),
	]);
	assert_eq!(
		json!(output.dropped),
		json!({
			"unread": [
				"event somethingNew",
				"event contentBlockDelta",
				"contentBlockDelta[1].reasoningContent.redactedContent",
				"contentBlockDelta[2].toolUse",
				"additionalModelResponseFields",
			],
		})
	);
}

#[rstest]
#[case::eof(vec![], None)]
#[case::metadata(vec![stop(0), metadata(3, 1, 4)], Some(3))]
#[case::unreadable_message_stop(
	vec![stop(0), aws("messageStop", &json!({})), metadata(3, 1, 4)],
	Some(3)
)]
fn rejects_reply_without_message_stop(#[case] rest: Vec<Piece>, #[case] input_tokens: Option<u64>) {
	let mut pieces = vec![start(), text(0, "a")];
	pieces.extend(rest);
	let output = run(pieces);
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		[r#"error "server_error": "Stream ended before the reply finished""#]
	);
	assert_eq!(output.error, None);
	assert_eq!(output.telemetry.input_tokens, input_tokens);
}

#[test]
fn sends_done_after_initial_throttling_exception() {
	let output = run(vec![exception("throttlingException", "slow down")]);
	assert_eq!(
		output.after[0],
		[
			json!({"error": {"message": "slow down", "type": "rate_limit_error", "param": null,
				"code": "rate_limit_exceeded"}}),
			json!(DONE)
		]
	);
	assert_eq!(output.at_end, Vec::<Value>::new());
}

#[rstest]
#[case::stream_error("modelStreamErrorException", r#""server_error": "boom""#)]
#[case::unavailable("serviceUnavailableException", r#""server_error": "boom""#)]
#[case::validation("validationException", r#""invalid_request_error": "boom""#)]
#[case::unknown("somethingNewException", r#""api_error": "boom""#)]
fn omits_done_after_midstream_exception(#[case] kind: &str, #[case] expected: &str) {
	let output = run(vec![
		start(),
		text(0, "a"),
		exception(kind, "boom"),
		text(0, "b"),
	]);
	let expected = format!("error {expected}");
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"role, content "a""#],
			vec![expected.as_str()],
			vec![],
			vec![],
		]
	);
	assert_eq!(output.error, None);
}

#[test]
fn reads_error_messages() {
	let message = Message::new(Vec::new())
		.add_header(Header::new(
			":message-type",
			HeaderValue::String("error".into()),
		))
		.add_header(Header::new(
			":error-code",
			HeaderValue::String("InternalFailure".into()),
		))
		.add_header(Header::new(
			":error-message",
			HeaderValue::String("broke".into()),
		));
	let output = run(vec![start(), encode(&message)]);
	assert_eq!(
		output.after[1].iter().map(describe).collect::<Vec<_>>(),
		[r#"error "api_error": "broke""#, DONE]
	);
}

#[test]
fn rejects_oversized_message_and_still_logs_usage() {
	let output = run_with(
		vec![
			start(),
			text(0, "a"),
			text(0, &"x".repeat(512)),
			message_stop("end_turn"),
			metadata(3, 1, 4),
		],
		256,
		LOG_ALL,
		true,
	);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"role, content "a""#],
			vec![r#"error "server_error": "EventStream message exceeds the size limit""#],
			vec![],
			vec![],
			vec![],
		]
	);
	assert_eq!(output.telemetry.input_tokens, Some(3));
	assert_eq!(output.error, None);
}

#[test]
fn keeps_the_total_bedrock_reports() {
	let output = run(vec![
		start(),
		text(0, "a"),
		stop(0),
		message_stop("end_turn"),
		metadata(3, 1, 9),
	]);
	assert_eq!(output.after[4][0]["usage"]["total_tokens"], 9);
	assert_eq!(telemetry(&output)["total_tokens"], 9);
}

#[test]
fn stops_buffering_after_a_framing_error() {
	let mut translation = Translation::new(
		LIMIT,
		StreamReader::new("id".into(), "m".into(), None, false),
		StreamWriter::new(0),
	);
	let mut telemetry = Telemetry::new(log().1, false);
	let Piece::Data(valid) = text(0, "a") else {
		unreachable!("an event is data");
	};
	// A message cannot be shorter than its own prelude.
	let mut broken = valid[..12].to_vec();
	broken[..4].copy_from_slice(&4u32.to_be_bytes());
	translation.push(&broken);
	translation.read_buffered(&mut telemetry);
	let sent = String::from_utf8(translation.take_output().to_vec()).unwrap();
	assert!(sent.contains("server_error"), "{sent}");
	for _ in 0..3 {
		translation.push(&valid);
		translation.read_buffered(&mut telemetry);
		assert_eq!(translation.input.len(), 0);
	}
	translation.finish(&mut telemetry);
	assert!(translation.take_output().is_empty());
}

#[test]
fn rejects_truncated_message_at_eof() {
	let Piece::Data(last) = text(1, "b") else {
		unreachable!("an event is data");
	};
	let output = run(vec![
		start(),
		text(0, "a"),
		Piece::Data(last[..last.len() - 1].to_vec()),
	]);
	assert_eq!(
		output.at_end.iter().map(describe).collect::<Vec<_>>(),
		[r#"error "server_error": "Stream ended inside an event""#]
	);
	assert_eq!(output.error, None);
}

#[test]
fn fails_once_too_many_blocks_are_open() {
	let mut pieces = vec![start()];
	pieces.extend((0..=256).map(|index| tool_start(index, &format!("tooluse_{index}"), "f")));
	let output = run(pieces);
	let errors: Vec<String> = output
		.sent()
		.into_iter()
		.filter(|event| event.get("error").is_some())
		.map(describe)
		.collect();
	assert_eq!(
		errors,
		[r#"error "server_error": "More than 256 content blocks are open""#]
	);
}

#[test]
fn chunk_boundaries_preserve_reply() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			start(),
			reasoning(0, "a"),
			signature(0, "sig"),
			stop(0),
			text(1, "b"),
			stop(1),
			tool_start(2, "tooluse_1", "lookup"),
			tool_input(2, r#"{"q":1}"#),
			stop(2),
			message_stop("tool_use"),
			metadata(5, 2, 7),
		]
	});
	assert_eq!(logged["total_tokens"], 7);
}

#[test]
fn propagates_body_failure_before_output() {
	let output = run(vec![Piece::Fail]);
	assert_eq!(output.sent(), Vec::<&Value>::new());
	assert!(output.error.is_some());
}

#[test]
fn sends_error_before_propagating_body_failure() {
	let output = run(vec![start(), text(0, "a"), Piece::Fail]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec![],
			vec![r#"role, content "a""#],
			vec![r#"error "server_error": "Upstream stream failed""#],
			vec![],
		]
	);
	assert!(output.error.is_some());
}

#[test]
fn completes_after_body_failure_following_metadata() {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop("end_turn"),
		metadata(1, 1, 2),
		Piece::Fail,
	]);
	assert_eq!(output.error, None);
	assert_eq!(output.sent().last(), Some(&&json!(DONE)));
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
			crate::conversion::bedrock::from_completions::translate_stream(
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
		for key in ["reasoning_content", "reasoning_signature", "content"] {
			if let Some(text) = delta[key].as_str() {
				parts.push(format!("{key} {text:?}"));
			}
		}
		for call in delta["tool_calls"].as_array().into_iter().flatten() {
			let mut described = format!("call {}", call["index"]);
			if let Some(id) = call["id"].as_str() {
				write!(described, " id={id}").unwrap();
			}
			if let Some(name) = call["function"]["name"].as_str() {
				write!(described, " name={name}").unwrap();
			}
			if let Some(arguments) = call["function"]["arguments"].as_str() {
				write!(described, " arguments={arguments}").unwrap();
			}
			parts.push(described);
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

fn aws(event_type: &str, payload: &Value) -> Piece {
	let message = Message::new(serde_json::to_vec(&payload).unwrap())
		.add_header(Header::new(
			":event-type",
			HeaderValue::String(event_type.to_string().into()),
		))
		.add_header(Header::new(
			":message-type",
			HeaderValue::String("event".into()),
		));
	encode(&message)
}

fn exception(kind: &str, message: &str) -> Piece {
	let message = Message::new(serde_json::to_vec(&json!({"message": message})).unwrap())
		.add_header(Header::new(
			":exception-type",
			HeaderValue::String(kind.to_string().into()),
		))
		.add_header(Header::new(
			":message-type",
			HeaderValue::String("exception".into()),
		));
	encode(&message)
}

fn encode(message: &Message) -> Piece {
	let mut encoded = Vec::new();
	aws_smithy_eventstream::frame::write_message_to(message, &mut encoded).unwrap();
	Piece::Data(encoded)
}

fn start() -> Piece {
	aws("messageStart", &json!({"role": "assistant"}))
}

fn text(index: i32, text: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"text": text}}),
	)
}

fn reasoning(index: i32, text: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"reasoningContent": {"text": text}}}),
	)
}

fn signature(index: i32, signature: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"reasoningContent": {"signature": signature}}}),
	)
}

fn tool_start(index: i32, id: &str, name: &str) -> Piece {
	aws(
		"contentBlockStart",
		&json!({"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": id, "name": name}}}),
	)
}

fn tool_input(index: i32, input: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"toolUse": {"input": input}}}),
	)
}

fn stop(index: i32) -> Piece {
	aws("contentBlockStop", &json!({"contentBlockIndex": index}))
}

fn message_stop(reason: &str) -> Piece {
	aws("messageStop", &json!({"stopReason": reason}))
}

fn metadata(input: u64, output: u64, total: u64) -> Piece {
	aws(
		"metadata",
		&json!({"usage": {"inputTokens": input, "outputTokens": output, "totalTokens": total}}),
	)
}
