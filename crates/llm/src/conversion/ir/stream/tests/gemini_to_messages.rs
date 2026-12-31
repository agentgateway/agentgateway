//! Native Gemini provider replies, served to Messages clients.

use super::gemini_events::{assert_replays_reply, calls, many_calls_then_usage, reply};
use super::*;

fn run(pieces: Vec<Piece>) -> Output {
	run_with_limit(pieces, LIMIT)
}

fn run_with_limit(pieces: Vec<Piece>, limit: usize) -> Output {
	drive(
		|body, log| {
			crate::conversion::generate_content::to_messages::translate_stream(
				body,
				limit,
				"input-model",
				log,
				LOG_ALL,
			)
		},
		pieces,
		true,
	)
}

#[test]
fn replayed_reply_returns_each_call_with_its_signature() {
	let output = run(reply());
	let mut content: Vec<Value> = Vec::new();
	for event in output.sent() {
		match event["type"].as_str().unwrap() {
			"content_block_start" => content.push(event["content_block"].clone()),
			"content_block_delta" => {
				let block = content.last_mut().unwrap();
				let delta = &event["delta"];
				for field in ["text", "thinking", "signature"] {
					if let Some(added) = delta[field].as_str() {
						block[field] = json!(format!("{}{added}", block[field].as_str().unwrap()));
					}
				}
				if let Some(input) = delta["partial_json"].as_str() {
					block["input"] = serde_json::from_str(input).unwrap();
				}
			},
			_ => {},
		}
	}
	let results: Vec<Value> = content
		.iter()
		.filter(|block| block["type"] == "tool_use")
		.map(|call| json!({"type": "tool_result", "tool_use_id": call["id"], "content": "ok"}))
		.collect();
	let request = serde_json::from_value(json!({
		"model": "gemini-3-flash", "max_tokens": 64,
		"messages": [
			{"role": "user", "content": "hi"},
			{"role": "assistant", "content": content},
			{"role": "user", "content": results}
		]
	}))
	.unwrap();
	let sent = crate::conversion::generate_content::from_messages::translate(&request).unwrap();
	assert_replays_reply(&sent);
}

#[test]
fn chunk_boundaries_do_not_change_the_reply() {
	assert_chunk_boundaries_preserve_reply(run, reply);
}

#[test]
fn logs_the_call_ids_the_client_gets() {
	let logged = telemetry(&run(reply()))["output_messages"].to_string();
	assert!(logged.contains("call_r1_0"), "{logged}");
	assert!(!logged.contains("sig0"), "{logged}");
}

#[rstest]
#[case::repeated(["same", "same"], ["same", "call_r1_1"])]
#[case::repeats_a_generated_id(["call_r1_1", "call_r1_1"], ["call_r1_1", "call_r1_1_1"])]
#[case::empty(["", ""], ["call_r1_0", "call_r1_1"])]
fn call_ids_are_distinct_for_the_client_and_the_log(
	#[case] provider: [&str; 2],
	#[case] expected: [&str; 2],
) {
	let output = run(vec![event(&calls(provider))]);
	let ids: Vec<&str> = output
		.of_type("content_block_start")
		.iter()
		.filter_map(|event| event["content_block"]["id"].as_str())
		.collect();
	assert_eq!(ids, expected);
	let logged = telemetry(&output)["output_messages"][0]["content"].clone();
	assert_eq!([&logged[0]["id"], &logged[1]["id"]], ids[..]);

	let buffered = crate::conversion::generate_content::to_messages::translate_response(
		&Bytes::from(calls(provider).to_string()),
	)
	.unwrap();
	let buffered: Value = serde_json::from_slice(&buffered.serialize().unwrap()).unwrap();
	let ids: Vec<&str> = buffered["content"]
		.as_array()
		.unwrap()
		.iter()
		.filter_map(|part| part["id"].as_str().filter(|_| part["type"] == "tool_use"))
		.collect();
	assert_eq!(ids, expected);
}

#[rstest]
#[case::unsigned(None, 7)]
#[case::signed(Some("sig"), 7)]
fn buffer_limit_stops_sending_and_logging_later_calls(
	#[case] signature: Option<&str>,
	#[case] expected: usize,
) {
	let output = run_with_limit(many_calls_then_usage(signature), 1024);
	let sent = output
		.of_type("content_block_start")
		.into_iter()
		.filter(|event| event["content_block"]["type"] == "tool_use")
		.count();
	assert_eq!(sent, expected);
	assert_eq!(output.sent().last().unwrap()["type"], "error");
	let logged = telemetry(&output);
	let calls = logged["output_messages"][0]["content"].as_array();
	assert_eq!(calls.map_or(0, Vec::len), sent, "{calls:?}");
	assert_eq!(logged["input_tokens"], 5);
}
