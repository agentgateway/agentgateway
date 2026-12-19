//! Bedrock Converse replies, served to OpenAI Responses clients.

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
		events_by_piece(&output, describe),
		vec![
			vec!["created", "in_progress"],
			vec!["output_item.added reasoning", "reasoning_text.delta a"],
			vec!["reasoning_text.done a", "output_item.done reasoning"],
			vec![],
			vec![],
			vec![],
			vec!["output_item.added reasoning", "output_item.done reasoning"],
			vec![
				"output_item.added message",
				"content_part.added",
				"output_text.delta b",
			],
			vec!["output_text.done b", "content_part.done"],
			vec![
				"output_item.done message",
				"output_item.added function_call lookup",
			],
			vec![r#"function_call_arguments.delta {"q":1}"#],
			vec![],
			vec!["output_item.added function_call now"],
			vec!["function_call_arguments.delta {}"],
			vec![],
			vec![
				r#"function_call_arguments.done lookup {"q":1}"#,
				"output_item.done function_call lookup",
				"function_call_arguments.done now {}",
				"output_item.done function_call now",
				"completed",
			],
			vec![],
		]
	);
	let reply = &output.terminal()["response"];
	assert!(reply["id"].as_str().unwrap().starts_with("resp_"));
	assert_eq!(reply["model"], "input-model");
	assert_eq!(
		reply["output"][0]["encrypted_content"],
		r#"[{"type":"thinking","thinking":"a","signature":"sig"}]"#
	);
	assert_eq!(
		reply["output"][1]["encrypted_content"],
		r#"[{"type":"redacted_thinking","data":"AAABAg=="}]"#
	);
	assert_eq!(
		reply["usage"],
		json!({"input_tokens": 5, "input_tokens_details": {"cached_tokens": 0},
			"output_tokens": 2, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 7})
	);
	assert_eq!(output.error, None);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn keeps_only_intact_redacted_blocks() {
	let output = run(vec![
		start(),
		redacted(0, "AAA="),
		redacted(0, Value::Null),
		redacted(0, "AQI="),
		stop(0),
		redacted(1, "AwQ="),
		stop(1),
		message_stop("end_turn"),
	]);
	assert_eq!(output.of_type("response.output_item.added").len(), 1);
	let items = output.terminal()["response"]["output"].as_array().unwrap();
	assert_eq!(items.len(), 1);
	assert_eq!(
		items[0]["encrypted_content"],
		r#"[{"type":"redacted_thinking","data":"AwQ="}]"#
	);
}

#[test]
fn keeps_a_signature_only_block_apart_from_unsigned_reasoning() {
	let output = run(vec![
		start(),
		reasoning(0, "a"),
		stop(0),
		signature(1, "sig1"),
		stop(1),
		message_stop("end_turn"),
	]);
	let items = &output.terminal()["response"]["output"];
	assert_eq!(items[0]["encrypted_content"], Value::Null, "{items}");
	assert_eq!(
		items[1]["encrypted_content"],
		r#"[{"type":"thinking","thinking":"","signature":"sig1"}]"#
	);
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
	let items = &output.terminal()["response"]["output"];
	assert_eq!(items[0]["content"][0]["text"], "a", "{items}");
	assert_eq!(items[1]["content"][0]["text"], "b", "{items}");
}

#[rstest]
#[case::unsigned(None)]
#[case::empty_signature(Some(signature(1, "")))]
fn marks_reasoning_cut_off_at_max_tokens_incomplete(#[case] signature: Option<Piece>) {
	let mut pieces = vec![start(), reasoning(0, "a"), stop(0), reasoning(1, "b")];
	pieces.extend(signature);
	pieces.extend([stop(1), message_stop("max_tokens")]);
	let output = run(pieces);
	let statuses: Vec<&Value> = output
		.of_type("response.output_item.done")
		.into_iter()
		.filter(|event| event["item"]["type"] == "reasoning")
		.map(|event| &event["item"]["status"])
		.collect();
	assert_eq!(statuses, ["completed", "incomplete"]);
	assert_eq!(
		output.terminal()["response"]["output"][1]["status"],
		"incomplete"
	);
}

#[test]
fn restores_client_tool_names() {
	let mut names = BedrockToolNameMap::default();
	let sent = names.register("my.tool");
	let output = drive(
		|body, log| {
			crate::conversion::bedrock::from_responses::translate_stream(
				body,
				LIMIT,
				log,
				"input-model",
				"request-id",
				LOG_ALL,
				Some(names),
				None,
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
		output.of_type("response.output_item.added")[0]["item"]["name"],
		"my.tool"
	);
}

#[rstest]
#[case::end_turn("end_turn", "response.completed", Value::Null, Value::Null)]
#[case::stop_sequence("stop_sequence", "response.completed", Value::Null, Value::Null)]
#[case::max_tokens(
	"max_tokens",
	"response.incomplete",
	json!({"reason": "max_output_tokens"}),
	Value::Null
)]
#[case::context_window(
	"model_context_window_exceeded",
	"response.incomplete",
	json!({"reason": "max_output_tokens"}),
	Value::Null
)]
#[case::guardrail(
	"guardrail_intervened",
	"response.incomplete",
	json!({"reason": "content_filter"}),
	Value::Null
)]
#[case::content_filtered(
	"content_filtered",
	"response.incomplete",
	json!({"reason": "content_filter"}),
	Value::Null
)]
#[case::unknown("something_new", "response.completed", Value::Null, Value::Null)]
fn maps_stop_reason_to_terminal_event(
	#[case] reason: &str,
	#[case] terminal: &str,
	#[case] incomplete_details: Value,
	#[case] error: Value,
) {
	let output = run(vec![
		start(),
		text(0, "a"),
		message_stop(reason),
		metadata(1, 1, 2),
	]);
	let reply = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], terminal);
	assert_eq!(reply["incomplete_details"], incomplete_details);
	assert_eq!(reply["error"], error);
	assert_eq!(reply["usage"]["output_tokens"], 1);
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
	let reply = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(
		reply["error"]["message"],
		format!("Bedrock ended the reply with {reason}")
	);
	assert_eq!(reply["output"][0]["status"], "incomplete");
	assert_eq!(reply["usage"]["output_tokens"], 1);
}

#[rstest]
#[case::before_any_arguments("")]
#[case::after_partial_arguments(r#"{"q""#)]
fn fails_the_response_when_tool_input_is_unreadable(#[case] arguments: &str) {
	let output = run(vec![
		start(),
		tool_start(0, "tooluse_1", "lookup"),
		tool_input(0, arguments),
		aws(
			"contentBlockDelta",
			&json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": null}}}),
		),
		stop(0),
		message_stop("tool_use"),
		metadata(1, 1, 2),
	]);
	assert_eq!(output.terminal()["type"], "response.failed");
	let reply = &output.terminal()["response"];
	assert_eq!(
		reply["error"]["message"],
		"Bedrock sent tool input that cannot be read"
	);
	assert_eq!(reply["output"][0]["arguments"], arguments);
	assert_eq!(reply["output"][0]["status"], "incomplete");
	assert!(output.telemetry.output_messages.is_none());
}

#[test]
fn completes_without_usage_when_metadata_never_arrives() {
	let output = run(vec![start(), text(0, "a"), message_stop("end_turn")]);
	assert_eq!(output.terminal()["type"], "response.completed");
	assert_eq!(output.terminal()["response"]["usage"], Value::Null);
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
	assert_eq!(output.terminal()["response"]["usage"]["total_tokens"], 9);
	assert_eq!(telemetry(&output)["total_tokens"], 9);
}

#[test]
fn fails_the_response_on_throttling_exception() {
	let output = run(vec![exception("throttlingException", "slow down")]);
	assert_eq!(
		output.sent().into_iter().map(describe).collect::<Vec<_>>(),
		["created", "in_progress", "failed"]
	);
	for event in output.sent() {
		assert_eq!(event["response"]["model"], "input-model");
	}
	assert_eq!(
		output.terminal()["response"]["error"]["code"],
		"rate_limit_exceeded"
	);
	assert_eq!(
		output.terminal()["response"]["error"]["message"],
		"slow down"
	);
}

#[test]
fn fails_the_response_on_midstream_exception() {
	let output = run(vec![
		start(),
		text(0, "a"),
		exception("modelStreamErrorException", "boom"),
		text(0, "b"),
	]);
	let reply = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(reply["error"]["message"], "boom");
	assert_eq!(reply["output"][0]["content"][0]["text"], "a");
	assert_eq!(output.of_type("response.output_text.delta").len(), 1);
}

#[test]
fn rejects_eof_without_message_stop() {
	let output = run(vec![start(), text(0, "a")]);
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(
		output.terminal()["response"]["error"]["message"],
		"Stream ended before the reply finished"
	);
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
	drive(
		|body, log| {
			crate::conversion::bedrock::from_responses::translate_stream(
				body,
				LIMIT,
				log,
				"input-model",
				"request-id",
				LOG_ALL,
				None,
				None,
			)
		},
		pieces,
		true,
	)
}

/// The event type without its `response.` prefix, then the item type and any name, delta or text.
fn describe(event: &Value) -> String {
	let kind = event["type"].as_str().unwrap();
	let mut parts = vec![kind.strip_prefix("response.").unwrap_or(kind).to_string()];
	let item = &event["item"];
	for value in [
		&item["type"],
		&event["name"],
		&item["name"],
		&event["delta"],
		&event["text"],
		&event["arguments"],
	] {
		if let Some(value) = value.as_str() {
			parts.push(value.to_string());
		}
	}
	parts.join(" ")
}
