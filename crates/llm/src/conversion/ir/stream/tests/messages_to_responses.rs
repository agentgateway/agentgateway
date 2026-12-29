//! Anthropic Messages provider replies, served to OpenAI Responses clients.

use super::messages_events::*;
use super::*;
use crate::conversion::namespace_tools::NamespaceToolMap;

#[test]
fn streams_text_and_tool_arguments_as_they_arrive() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hel"),
		text(0, "lo"),
		stop(0),
		tool_block(1, "toolu_1", "get_weather"),
		arguments(1, r#"{"city":"#),
		arguments(1, r#""Lima"}"#),
		stop(1),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		events_by_piece(&output, describe),
		vec![
			vec!["created", "in_progress"],
			vec![],
			vec![
				"output_item.added message",
				"content_part.added",
				"output_text.delta Hel",
			],
			vec!["output_text.delta lo"],
			vec!["output_text.done Hello", "content_part.done"],
			vec![
				"output_item.done message",
				"output_item.added function_call get_weather",
			],
			vec![r#"function_call_arguments.delta {"city":"#],
			vec![r#"function_call_arguments.delta "Lima"}"#],
			vec![],
			vec![],
			vec![
				r#"function_call_arguments.done get_weather {"city":"Lima"}"#,
				"output_item.done function_call get_weather",
				"completed",
			],
			vec![],
		]
	);
	let reply = &output.terminal()["response"];
	assert_eq!(reply["model"], "claude");
	assert_eq!(reply["output"][0]["content"][0]["text"], "Hello");
	assert_eq!(reply["output"][1]["arguments"], r#"{"city":"Lima"}"#);
}

#[test]
fn adjacent_text_blocks_are_parts_of_one_message() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "One"),
		stop(0),
		text_block(1),
		text(1, "Two"),
		stop(1),
		end_turn(),
		message_stop(),
	]);
	let part_events: Vec<_> = output
		.sent()
		.into_iter()
		.filter(|event| event.get("content_index").is_some())
		.map(|event| format!("{} {}", event["content_index"], describe(event)))
		.collect();
	assert_eq!(
		part_events,
		[
			"0 content_part.added",
			"0 output_text.delta One",
			"0 output_text.done One",
			"0 content_part.done",
			"1 content_part.added",
			"1 output_text.delta Two",
			"1 output_text.done Two",
			"1 content_part.done",
		]
	);
	assert_eq!(output.of_type("response.output_item.done").len(), 1);
}

#[test]
fn text_split_by_other_blocks_keeps_its_order() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "One"),
		stop(0),
		thinking_block(1),
		thinking(1, "more"),
		signature(1, "sig-1"),
		stop(1),
		text_block(2),
		text(2, "Two"),
		stop(2),
		tool_block(3, "toolu_1", "lookup"),
		arguments(3, "{}"),
		stop(3),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		output.after[5].iter().map(describe).collect::<Vec<_>>(),
		[
			"output_item.done message",
			"output_item.added reasoning",
			"reasoning_text.delta more",
		],
		"a message finishes before the next item starts"
	);
	assert_eq!(
		output
			.of_type("response.output_item.done")
			.iter()
			.map(|event| event["output_index"].as_u64().unwrap())
			.collect::<Vec<_>>(),
		[0, 1, 2, 3]
	);
	let replayed: Vec<Value> = replay_assistant_turn(reply_output(&output))
		.into_iter()
		.map(|block| match block["type"].as_str().unwrap() {
			"text" => block["text"].clone(),
			kind => json!(kind),
		})
		.collect();
	assert_eq!(replayed, ["One", "thinking", "Two", "tool_use"]);
}

#[test]
fn tool_without_arguments_gets_an_empty_object() {
	let output = run(vec![
		start(),
		tool_block(0, "toolu_1", "now"),
		stop(0),
		end("tool_use", &json!({"output_tokens": 3})),
		message_stop(),
	]);
	assert_eq!(
		output.terminal()["response"]["output"][0]["arguments"],
		"{}"
	);
}

#[test]
fn restores_tool_namespace_and_name() {
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "claude", "input": "hi", "tools": [{"type": "namespace", "name": "kernel",
			"description": "", "tools": [{"type": "function", "name": "js", "parameters": {"type": "object"}}]}]}))
	.unwrap();
	let translated =
		crate::conversion::messages::from_responses::translate(&request, None, None).unwrap();
	let alias = serde_json::to_value(&translated.request).unwrap()["tools"][0]["name"]
		.as_str()
		.unwrap()
		.to_string();
	let output = run_with(
		vec![
			start(),
			tool_block(0, "toolu_1", &alias),
			arguments(0, "{}"),
			stop(0),
			end("tool_use", &json!({"output_tokens": 3})),
			message_stop(),
		],
		LIMIT,
		LOG_ALL,
		Some(translated.namespaces),
	);
	let namespace_and_name = |item: &Value| (item["namespace"].clone(), item["name"].clone());
	let restored = (json!("kernel"), json!("js"));
	assert_eq!(
		namespace_and_name(&output.of_type("response.output_item.added")[0]["item"]),
		restored
	);
	assert_eq!(
		output.of_type("response.function_call_arguments.done")[0]["name"],
		"js"
	);
	assert_eq!(
		namespace_and_name(&output.of_type("response.output_item.done")[0]["item"]),
		restored
	);
	assert_eq!(
		namespace_and_name(&output.terminal()["response"]["output"][0]),
		restored
	);
	assert!(
		!output.text.contains(&alias),
		"the client never sees the upstream alias"
	);
}

#[test]
fn failure_leaves_only_the_interrupted_call_incomplete() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "plan"),
		signature(0, "sig-1"),
		stop(0),
		text_block(1),
		text(1, "Looking"),
		stop(1),
		tool_block(2, "toolu_1", "lookup"),
		arguments(2, r#"{"q": "Llanberis"}"#),
		stop(2),
		tool_block(3, "toolu_2", "lookup"),
		arguments(3, r#"{"q": "Llanfair"#),
		overloaded(),
	]);
	let expected = [
		"reasoning completed",
		"message completed",
		"function_call completed",
		"function_call incomplete",
	];
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(
		reply_output(&output)
			.iter()
			.map(item_status)
			.collect::<Vec<_>>(),
		expected
	);
	assert_eq!(
		output
			.of_type("response.output_item.done")
			.iter()
			.map(|event| item_status(&event["item"]))
			.collect::<Vec<_>>(),
		expected
	);
}

#[test]
fn completes_with_final_usage() {
	let output = run(vec![
		event(&json!({"type": "message_start", "message": {
			"id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
			"content": [], "stop_reason": null, "stop_sequence": null,
			"usage": {"input_tokens": 10, "cache_read_input_tokens": 4,
				"cache_creation_input_tokens": 2, "output_tokens": 1}}})),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		end("end_turn", &json!({"output_tokens": 7})),
		message_stop(),
	]);
	let terminal = output.terminal();
	assert_eq!(terminal["type"], "response.completed");
	assert_eq!(
		terminal["response"]["usage"],
		json!({
			"input_tokens": 16,
			"input_tokens_details": {"cached_tokens": 4, "cache_write_tokens": 2},
			"output_tokens": 7,
			"output_tokens_details": {"reasoning_tokens": 0},
			"total_tokens": 23,
		})
	);
	assert_eq!(output.telemetry.output_tokens, Some(7));
	assert_eq!(output.telemetry.cached_input_tokens, Some(4));
}

#[rstest]
#[case::max_tokens("max_tokens", "response.incomplete")]
#[case::refusal("refusal", "response.incomplete")]
#[case::schema_enforcement_failed("schema_enforcement_failed", "response.failed")]
#[case::stop_sequence("stop_sequence", "response.completed")]
#[case::unknown_reason("a_new_reason", "response.completed")]
fn maps_stop_reason_to_terminal_event(#[case] reason: &str, #[case] terminal: &str) {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		end(reason, &json!({"output_tokens": 2})),
		message_stop(),
	]);
	assert_eq!(output.terminal()["type"], terminal);
}

#[rstest]
#[case::provider_error_without_a_start(vec![overloaded()], "Overloaded", None)]
#[case::provider_error_before_output(vec![start(), overloaded()], "Overloaded", None)]
#[case::provider_error_after_output(
	vec![start(), text_block(0), text(0, "a"), overloaded()],
	"Overloaded",
	None,
)]
#[case::provider_error_after_the_stop_reason(
	vec![start(), text_block(0), text(0, "a"), stop(0),
		end("end_turn", &json!({"output_tokens": 2})), overloaded()],
	"Overloaded",
	None,
)]
#[case::eof_before_the_reply_ends(
	vec![start(), text_block(0), text(0, "a")],
	"Stream ended before the reply finished",
	None,
)]
#[case::eof_after_a_usage_update(
	vec![start(), text_block(0), text(0, "a"),
		event(&json!({"type": "message_delta", "delta": {"stop_reason": null}, "usage": {"output_tokens": 2}}))],
	"Stream ended before the reply finished",
	None,
)]
#[case::eof_inside_an_event(
	vec![start(), text_block(0), text(0, "a"), raw(r#"data: {"type":"content"#)],
	"Stream ended inside an event",
	None,
)]
#[case::event_over_the_limit(
	vec![start(), text_block(0), text(0, "a"), raw(&format!("data: {}\n\n", "x".repeat(LIMIT)))],
	"SSE event exceeds the size limit",
	None,
)]
#[case::upstream_failure(
	vec![start(), text_block(0), text(0, "a"), Piece::Fail],
	"Upstream stream failed",
	Some("upstream failed"),
)]
fn ends_with_failure(
	#[case] pieces: Vec<Piece>,
	#[case] message: &str,
	#[case] body_error: Option<&str>,
) {
	let output = run(pieces);
	let terminal = output.terminal();
	assert_eq!(terminal["type"], "response.failed");
	assert_eq!(terminal["response"]["status"], "failed");
	assert_eq!(terminal["response"]["error"]["message"], message);
	assert_eq!(
		output.types().last(),
		Some(&"response.failed"),
		"nothing follows the failure"
	);
	assert_eq!(output.error.as_deref(), body_error);
}

// Anthropic sends `content_block_stop` even for a truncated block.
#[rstest]
#[case::call_after_reasoning(vec![
	thinking_block(0), thinking(0, "plan"), signature(0, "sig-1"), stop(0),
	tool_block(1, "toolu_1", "lookup"), arguments(1, r#"{"q": "Llanfair"#), stop(1),
], &["reasoning completed", "function_call incomplete"])]
#[case::text_after_call(vec![
	tool_block(0, "toolu_1", "lookup"), arguments(0, r#"{"q": "x"}"#), stop(0),
	text_block(1), text(1, "Looking"), stop(1),
], &["function_call completed", "message incomplete"])]
#[case::call_between_text(vec![
	text_block(0), text(0, "One"), stop(0),
	tool_block(1, "toolu_1", "lookup"), arguments(1, r#"{"q": "x"}"#), stop(1),
	text_block(2), text(2, "Two"), stop(2),
], &["message completed", "function_call completed", "message incomplete"])]
#[case::reasoning_after_call(vec![
	tool_block(0, "toolu_1", "lookup"), arguments(0, r#"{"q": "x"}"#), stop(0),
	thinking_block(1), thinking(1, "more"), stop(1),
], &["function_call completed", "reasoning incomplete"])]
#[case::nothing_written(vec![], &[])]
#[case::signed_reasoning_last(vec![
	text_block(0), text(0, "One"), stop(0),
	thinking_block(1), thinking(1, "more"), signature(1, "sig-1"), stop(1),
], &["message completed", "reasoning completed"])]
#[case::signature_only_reasoning_last(vec![
	text_block(0), text(0, "One"), stop(0),
	thinking_block(1), signature(1, "sig-1"), stop(1),
], &["message completed", "reasoning completed"])]
#[case::redacted_reasoning_last(vec![
	text_block(0), text(0, "One"), stop(0),
	block(1, &json!({"type": "redacted_thinking", "data": "opaque"})), stop(1),
], &["message completed", "reasoning completed"])]
fn max_tokens_marks_the_last_written_item_incomplete(
	#[case] blocks: Vec<Piece>,
	#[case] expected: &[&str],
) {
	let mut pieces = vec![start()];
	pieces.extend(blocks);
	pieces.extend([
		end("max_tokens", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	let output = run(pieces);
	let reply = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], "response.incomplete");
	assert_eq!(
		reply["incomplete_details"],
		json!({"reason": "max_output_tokens"})
	);
	assert_eq!(
		reply["output"]
			.as_array()
			.unwrap()
			.iter()
			.map(item_status)
			.collect::<Vec<_>>(),
		expected
	);
	let mut done = output.of_type("response.output_item.done");
	done.sort_by_key(|event| event["output_index"].as_u64());
	assert_eq!(
		done
			.iter()
			.map(|event| item_status(&event["item"]))
			.collect::<Vec<_>>(),
		expected,
		"item.done events agree with the final response"
	);
}

#[rstest]
#[case::no_start(vec![text_block(0), text(0, "Hi"), stop(0), end_turn(), message_stop()])]
#[case::unreadable_start(vec![
	raw("data: {\"type\": \"message_start\", \"message\": 1}\n\n"),
	text_block(0), text(0, "Hi"), stop(0), end_turn(), message_stop(),
])]
#[case::only_an_ending(vec![end_turn(), message_stop()])]
#[case::content_before_start(vec![
	text_block(0), text(0, "Hi"), start(), stop(0), end_turn(), message_stop(),
])]
#[case::repeated_start(vec![
	start(), text_block(0), text(0, "Hi"), start(), stop(0), end_turn(), message_stop(),
])]
#[case::stop_without_message_delta(vec![start(), text_block(0), text(0, "Hi"), stop(0), message_stop()])]
#[case::unreadable_event_before_stop(vec![
	start(), text_block(0), text(0, "Hi"), stop(0), end_turn(), raw("data: {not json\n\n"), message_stop(),
])]
fn opens_and_completes_once_despite_malformed_events(#[case] pieces: Vec<Piece>) {
	let output = run(pieces);
	let types = output.types();
	assert_eq!(types.first(), Some(&"response.created"), "{types:?}");
	assert_eq!(output.of_type("response.created").len(), 1);
	assert_eq!(output.terminal()["type"], "response.completed");
	assert_eq!(types.last(), Some(&"response.completed"));
	assert_eq!(output.error, None);
}

#[test]
fn message_stop_without_message_delta_completes_with_start_usage() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		message_stop(),
	]);
	let reply = &output.terminal()["response"];
	assert_eq!(reply["status"], "completed");
	assert_eq!(reply["output"][0]["content"][0]["text"], "Hi");
	assert_eq!(reply["usage"]["total_tokens"], 11);
}

#[test]
fn signature_closes_reasoning_and_preserves_it_for_replay() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "Let me"),
		thinking(0, " check"),
		signature(0, "sig-1"),
		stop(0),
		tool_block(1, "toolu_1", "lookup"),
		arguments(1, "{}"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		output.after[2..5]
			.iter()
			.map(|events| events.iter().map(describe).collect::<Vec<_>>())
			.collect::<Vec<_>>(),
		vec![
			vec![
				"output_item.added reasoning".to_string(),
				"reasoning_text.delta Let me".to_string()
			],
			vec!["reasoning_text.delta  check".to_string()],
			vec![
				"reasoning_text.done Let me check".to_string(),
				"output_item.done reasoning".to_string()
			],
		],
		"the signature finishes the reasoning item"
	);
	let reasoning = &output.terminal()["response"]["output"][0];
	assert_eq!(reasoning["type"], "reasoning");
	assert_eq!(reasoning["content"][0]["text"], "Let me check");
	assert_eq!(
		output.of_type("response.output_item.done")[0]["item"],
		*reasoning
	);

	let replayed = replay_assistant_turn(reply_output(&output));
	assert_eq!(
		replayed[0],
		json!({"type": "thinking", "thinking": "Let me check", "signature": "sig-1"})
	);
	assert_eq!(replayed[1]["type"], "tool_use");
	assert_eq!(replayed[1]["name"], "lookup");
}

#[test]
fn replays_signed_blocks_separately() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "first"),
		signature(0, "sig-1"),
		stop(0),
		thinking_block(1),
		signature(1, "sig-2"),
		stop(1),
		tool_block(2, "toolu_1", "lookup"),
		arguments(2, "{}"),
		stop(2),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		output.of_type("response.reasoning_text.done").len(),
		1,
		"the signature-only block emits no reasoning_text.done"
	);
	let replayed = replay_assistant_turn(reply_output(&output));
	assert_eq!(
		replayed[..2],
		[
			json!({"type": "thinking", "thinking": "first", "signature": "sig-1"}),
			json!({"type": "thinking", "thinking": "", "signature": "sig-2"}),
		]
	);
}

#[test]
fn signed_thinking_replays_without_its_visible_text() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "Let me check"),
		signature(0, "sig-1"),
		stop(0),
		tool_block(1, "toolu_1", "lookup"),
		arguments(1, "{}"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	let mut items = reply_output(&output);
	items[0].as_object_mut().unwrap().remove("content");
	assert_eq!(
		replay_assistant_turn(items)[0],
		json!({"type": "thinking", "thinking": "Let me check", "signature": "sig-1"})
	);
}

#[test]
fn empty_signature_finishes_reasoning_unsigned() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "first"),
		signature(0, ""),
		stop(0),
		thinking_block(1),
		thinking(1, "second"),
		signature(1, "sig-2"),
		stop(1),
		tool_block(2, "toolu_1", "lookup"),
		arguments(2, "{}"),
		stop(2),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		output.after[3].iter().map(describe).collect::<Vec<_>>(),
		["reasoning_text.done first", "output_item.done reasoning"],
		"the empty signature delta closes the item before content_block_stop"
	);
	let items = reply_output(&output);
	assert_eq!(items[0]["content"][0]["text"], "first");
	assert_eq!(items[0].get("encrypted_content"), None);
	assert_eq!(items[1]["content"][0]["text"], "second");
	let signed: Vec<Value> = replay_assistant_turn(items)
		.into_iter()
		.filter(|block| block["signature"] == "sig-2")
		.collect();
	assert_eq!(
		signed,
		[json!({"type": "thinking", "thinking": "second", "signature": "sig-2"})],
		"the signature covers only its own block"
	);
}

#[test]
fn redacted_thinking_closes_immediately_and_replays_unchanged() {
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, "first"),
		signature(0, "sig-1"),
		stop(0),
		block(1, &json!({"type": "redacted_thinking", "data": "opaque"})),
		stop(1),
		tool_block(2, "toolu_1", "lookup"),
		arguments(2, "{}"),
		stop(2),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	assert_eq!(
		output.after[5].iter().map(describe).collect::<Vec<_>>(),
		["output_item.added reasoning", "output_item.done reasoning"],
		"the redacted block finishes as it arrives"
	);
	let redacted = &reply_output(&output)[1];
	assert_eq!(redacted.get("content"), None);
	assert_eq!(redacted["status"], "completed");
	assert_eq!(
		replay_assistant_turn(reply_output(&output))[..2],
		[
			json!({"type": "thinking", "thinking": "first", "signature": "sig-1"}),
			json!({"type": "redacted_thinking", "data": "opaque"}),
		]
	);
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn large_signed_reasoning_keeps_frames_bounded() {
	let long = "x".repeat(128 * 1024);
	let output = run(vec![
		start(),
		thinking_block(0),
		thinking(0, &long),
		signature(0, "sig-1"),
		stop(0),
		text_block(1),
		text(1, "Hi"),
		stop(1),
		end_turn(),
		message_stop(),
	]);
	let reasoning = &output.terminal()["response"]["output"][0];
	assert_eq!(reasoning["content"][0]["text"], long.as_str());
	assert_eq!(
		output.of_type("response.output_item.done")[0]["item"],
		*reasoning
	);
	// The done event includes both visible reasoning and the copy in encrypted_content.
	let largest = output.frame_sizes.iter().max().unwrap();
	assert!(*largest < 3 * long.len(), "{:?}", output.frame_sizes);
}

#[rstest]
#[case::large_signature(vec![
 thinking_block(0), thinking(0, &"x".repeat(3 * 1024)), signature(0, &"s".repeat(512)),
], 3, &["failed"])]
#[case::accumulated_signed_blocks((0..8)
 .flat_map(|index| [thinking_block(index), thinking(index, "think"), signature(index, "sig"), stop(index)])
 .collect(), 30, &["output_item.added reasoning", "reasoning_text.delta think", "failed"])]
#[case::accumulated_empty_unsigned_blocks((0..64)
 .flat_map(|index| [thinking_block(index), thinking(index, ""), signature(index, ""), stop(index)])
 .collect(), 34, &["output_item.added reasoning", "reasoning_text.delta ", "failed"])]
#[case::accumulated_small_unsigned_blocks((0..64)
 .flat_map(|index| [thinking_block(index), thinking(index, "think"), signature(index, ""), stop(index)])
 .collect(), 30, &["output_item.added reasoning", "reasoning_text.delta think", "failed"])]
#[case::accumulated_text_parts((0..64)
 .flat_map(|index| [text_block(index), text(index, "x"), stop(index)])
 .collect(), 23, &["content_part.added", "output_text.delta x", "failed"])]
fn buffer_limit_rejects_held_output(
	#[case] content_events: Vec<Piece>,
	#[case] failure_chunk: usize,
	#[case] crossing_events: &[&str],
	#[values(LOG_ALL, LogContentFields::default())] log_content: LogContentFields,
) {
	let mut pieces = vec![start()];
	pieces.extend(content_events);
	pieces.extend([end_turn(), message_stop()]);
	let output = run_with(pieces, 4 * 1024, log_content, None);
	let events = events_by_piece(&output, describe);
	assert_eq!(events[failure_chunk], crossing_events);
	assert!(
		events[..failure_chunk]
			.iter()
			.flatten()
			.all(|event| event != "failed")
	);
	assert!(events[failure_chunk + 1..].iter().all(Vec::is_empty));
	let terminal = output.terminal();
	assert_eq!(
		terminal["response"]["error"]["message"],
		crate::AIError::ResponseTooLarge.to_string()
	);
	assert_eq!(terminal["response"]["output"], json!([]));
	assert!(*output.frame_sizes.last().unwrap() < 1024);
}

#[test]
fn redacted_thinking_over_the_limit_sends_only_the_failure() {
	let output = run_with(
		vec![
			start(),
			block(
				0,
				&json!({"type": "redacted_thinking", "data": "r".repeat(3 * 1024)}),
			),
			block(
				1,
				&json!({"type": "redacted_thinking", "data": "r".repeat(3 * 1024)}),
			),
			end_turn(),
			message_stop(),
		],
		4 * 1024,
		LOG_ALL,
		None,
	);
	assert_eq!(
		output.after[1].iter().map(describe).collect::<Vec<_>>(),
		["output_item.added reasoning", "output_item.done reasoning"]
	);
	assert_eq!(
		output.after[2].iter().map(describe).collect::<Vec<_>>(),
		["failed"],
		"the block that crossed the limit is never sent"
	);
	assert!(output.after[3..].iter().all(Vec::is_empty));
	assert_eq!(output.at_end, Vec::<Value>::new());
	assert_eq!(output.terminal()["response"]["output"], json!([]));
}

#[test]
fn chunk_boundaries_preserve_reply() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			start(),
			thinking_block(0),
			thinking(0, "hmm"),
			signature(0, "sig-1"),
			stop(0),
			text_block(1),
			text(1, "Hi"),
			stop(1),
			tool_block(2, "toolu_1", "lookup"),
			arguments(2, r#"{"q":1}"#),
			stop(2),
			end("tool_use", &json!({"output_tokens": 9})),
			message_stop(),
		]
	});
	assert_eq!(logged["completion"], json!(["Hi"]));
}

#[test]
fn logs_reply_and_tool_calls() {
	let output = run(vec![
		start(),
		text_block(0),
		text(0, "Hi"),
		stop(0),
		tool_block(1, "toolu_1", "lookup"),
		arguments(1, "{}"),
		stop(1),
		end("tool_use", &json!({"output_tokens": 9})),
		message_stop(),
	]);
	let logged = &output.telemetry;
	assert_eq!(logged.provider_model.as_deref(), Some("claude"));
	assert_eq!(logged.response_id.as_deref(), Some("msg_1"));
	assert_eq!(logged.completion, Some(vec!["Hi".to_string()]));
	assert_eq!(
		logged.finish_reasons.as_deref(),
		Some(&[strng::literal!("tool_use")][..])
	);
	assert_eq!(
		logged.output_messages.as_ref().unwrap()[0]
			.tool_calls()
			.len(),
		1
	);
	assert!(logged.first_token.is_some());
}

#[rstest]
#[case::interleaved(&[
	json!({"type": "text", "text": "One"}),
	json!({"type": "thinking", "thinking": "more", "signature": "sig-1"}),
	json!({"type": "text", "text": "Two"}),
	json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": 1}}),
], "tool_use")]
#[case::adjacent_text(&[
	json!({"type": "text", "text": "One"}),
	json!({"type": "text", "text": "Two"}),
	json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": 1}}),
	json!({"type": "text", "text": "Three"}),
	json!({"type": "text", "text": "Four"}),
], "end_turn")]
#[case::refusal(&[json!({"type": "text", "text": "One"})], "refusal")]
#[case::cut_text(&[json!({"type": "text", "text": "One"})], "max_tokens")]
#[case::cut_after_signed_reasoning(&[
	json!({"type": "thinking", "thinking": "more", "signature": "sig-1"}),
], "max_tokens")]
#[case::cut_after_redacted_reasoning(&[
	json!({"type": "redacted_thinking", "data": "opaque"}),
], "max_tokens")]
#[case::cut_before_output(&[], "max_tokens")]
fn streamed_reply_matches_the_buffered_one(#[case] content: &[Value], #[case] reason: &str) {
	let message = |content: &[Value], reason: Option<&str>| {
		json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
			"content": content, "stop_reason": reason, "stop_sequence": null,
			"usage": {"input_tokens": 10, "output_tokens": 2, "speed": "fast"}})
	};
	let mut pieces = vec![event(
		&json!({"type": "message_start", "message": message(&[], None)}),
	)];
	for (index, part) in (0..).zip(content) {
		let string = |field: &str| part[field].as_str().unwrap();
		match string("type") {
			"text" => pieces.extend([text_block(index), text(index, string("text"))]),
			"thinking" => pieces.extend([
				thinking_block(index),
				thinking(index, string("thinking")),
				signature(index, string("signature")),
			]),
			"tool_use" => pieces.extend([
				tool_block(index, string("id"), string("name")),
				arguments(index, &part["input"].to_string()),
			]),
			_ => pieces.push(block(index, part)),
		}
		pieces.push(stop(index));
	}
	pieces.extend([end(reason, &json!({"output_tokens": 2})), message_stop()]);
	let output = run(pieces);

	let body = Bytes::from(message(content, Some(reason)).to_string());
	let buffered =
		crate::conversion::messages::from_responses::translate_response(&body, None).unwrap();
	let buffered: Value = serde_json::from_slice(&buffered.serialize().unwrap()).unwrap();
	// The gateway makes up item IDs, and the two replies are written at different times.
	let comparable = |response: &Value| {
		let mut response = response.clone();
		response.as_object_mut().unwrap().remove("created_at");
		for item in response["output"].as_array_mut().unwrap() {
			item.as_object_mut().unwrap().remove("id");
		}
		response
	};
	assert_eq!(
		comparable(&output.terminal()["response"]),
		comparable(&buffered)
	);
}

fn item_status(item: &Value) -> String {
	format!(
		"{} {}",
		item["type"].as_str().unwrap(),
		item["status"].as_str().unwrap()
	)
}

fn reply_output(output: &Output) -> Vec<Value> {
	output.terminal()["response"]["output"]
		.as_array()
		.unwrap()
		.clone()
}

fn replay_assistant_turn(mut input: Vec<Value>) -> Vec<Value> {
	let call = input
		.iter()
		.find(|item| item["type"] == "function_call")
		.unwrap();
	let call_id = call["call_id"].clone();
	input.push(json!({"type": "function_call_output", "call_id": call_id, "output": "ok"}));
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "claude", "input": input,
		"tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}]}))
	.unwrap();
	let translated =
		crate::conversion::messages::from_responses::translate(&request, None, None).unwrap();
	let messages = serde_json::to_value(&translated.request).unwrap()["messages"].clone();
	let assistant = messages
		.as_array()
		.unwrap()
		.iter()
		.find(|message| message["role"] == "assistant")
		.unwrap();
	assistant["content"].as_array().unwrap().clone()
}

fn run(pieces: Vec<Piece>) -> Output {
	run_with(pieces, LIMIT, LOG_ALL, None)
}

fn run_with(
	pieces: Vec<Piece>,
	limit: usize,
	log_content: LogContentFields,
	namespaces: Option<NamespaceToolMap>,
) -> Output {
	let output = drive(
		|body, log| {
			crate::conversion::messages::from_responses::translate_stream(
				body,
				limit,
				log,
				log_content,
				namespaces.map(Arc::new),
			)
		},
		pieces,
		true,
	);
	let numbers: Vec<u64> = output
		.sent()
		.into_iter()
		.map(|event| event["sequence_number"].as_u64().unwrap())
		.collect();
	let expected: Vec<u64> = (1..=numbers.len() as u64).collect();
	assert_eq!(numbers, expected, "events are numbered in order from one");
	output
}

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

fn end_turn() -> Piece {
	end("end_turn", &json!({"output_tokens": 2}))
}
