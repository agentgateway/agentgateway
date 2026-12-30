//! Native Gemini provider replies, served to Responses clients.

use super::gemini_events::{assert_replays_reply, calls, many_calls_then_usage, reply};
use super::*;

fn run(pieces: Vec<Piece>) -> Output {
	run_with_limit(pieces, LIMIT)
}

fn run_with_limit(pieces: Vec<Piece>, limit: usize) -> Output {
	drive(
		|body, log| {
			crate::conversion::generate_content::to_responses::translate_stream(
				body,
				limit,
				"input-model",
				log,
				LOG_ALL,
				None,
			)
		},
		pieces,
		true,
	)
}

#[test]
fn replayed_reply_returns_each_call_with_its_signature() {
	let output = run(reply());
	let items = output.terminal()["response"]["output"].as_array().unwrap();
	let results = items
		.iter()
		.filter(|item| item["type"] == "function_call")
		.map(
			|call| json!({"type": "function_call_output", "call_id": call["call_id"], "output": "ok"}),
		);
	let input: Vec<Value> = std::iter::once(json!({"role": "user", "content": "hi"}))
		.chain(items.iter().cloned())
		.chain(results)
		.collect();
	let request = serde_json::from_value(json!({"model": "gemini-3-flash", "input": input})).unwrap();
	let (sent, _) = crate::conversion::generate_content::from_responses::translate(&request).unwrap();
	assert_replays_reply(&sent);
}

#[test]
fn reports_geminis_own_token_total() {
	let output = run(reply());
	assert_eq!(output.terminal()["response"]["usage"]["total_tokens"], 12);
}

#[test]
fn an_initial_error_names_the_requested_model() {
	let output = run(vec![event(
		&json!({"error": {"code": 429, "message": "slow down", "status": "RESOURCE_EXHAUSTED"}}),
	)]);
	assert_eq!(output.terminal()["type"], "response.failed");
	for event in output.sent() {
		assert_eq!(event["response"]["model"], "input-model");
	}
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
		.of_type("response.output_item.added")
		.iter()
		.filter_map(|event| event["item"]["call_id"].as_str())
		.collect();
	assert_eq!(ids, expected);
	let logged = telemetry(&output)["output_messages"][0]["content"].clone();
	assert_eq!([&logged[0]["id"], &logged[1]["id"]], ids[..]);

	let buffered = crate::conversion::generate_content::to_responses::translate_response(
		&Bytes::from(calls(provider).to_string()),
		None,
	)
	.unwrap();
	let buffered: Value = serde_json::from_slice(&buffered.serialize().unwrap()).unwrap();
	let ids: Vec<&str> = buffered["output"]
		.as_array()
		.unwrap()
		.iter()
		.filter_map(|part| {
			part["call_id"]
				.as_str()
				.filter(|_| part["type"] == "function_call")
		})
		.collect();
	assert_eq!(ids, expected);
}

#[test]
fn calls_without_args_get_an_empty_object() {
	let reply = json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": [
		{"functionCall": {"name": "now"}}
	]}, "finishReason": "STOP"}]});
	let output = run(vec![event(&reply)]);
	let delta = &output.of_type("response.function_call_arguments.delta")[0]["delta"];
	assert_eq!(delta, "{}");
	assert_eq!(
		output.terminal()["response"]["output"][0]["arguments"],
		"{}"
	);

	let buffered = crate::conversion::generate_content::to_responses::translate_response(
		&Bytes::from(reply.to_string()),
		None,
	)
	.unwrap();
	let buffered: Value = serde_json::from_slice(&buffered.serialize().unwrap()).unwrap();
	assert_eq!(buffered["output"][0]["arguments"], "{}");
}

#[rstest]
#[case::missing(None)]
#[case::empty(Some(""))]
fn replies_without_an_id_do_not_share_call_ids(#[case] response_id: Option<&str>) {
	let call_id = || {
		let output = run(vec![event(
			&json!({"responseId": response_id, "candidates": [{"content": {"role": "model", "parts": [
			{"functionCall": {"name": "f", "args": {}}}
		]}, "finishReason": "STOP"}]}),
		)]);
		output.terminal()["response"]["output"][0]["call_id"].clone()
	};
	assert_ne!(call_id(), call_id());
}

#[rstest]
#[case::unsigned(None, 2)]
#[case::signed(Some("sig"), 0)]
fn buffer_limit_stops_sending_and_logging_later_calls(
	#[case] signature: Option<&str>,
	#[case] expected: usize,
) {
	let output = run_with_limit(many_calls_then_usage(signature), 1024);
	let sent = output
		.of_type("response.output_item.added")
		.into_iter()
		.filter(|event| event["item"]["type"] == "function_call")
		.count();
	assert_eq!(sent, expected);
	assert_eq!(output.sent().last().unwrap()["type"], "response.failed");
	let logged = telemetry(&output);
	let calls = logged["output_messages"][0]["content"].as_array();
	assert_eq!(calls.map_or(0, Vec::len), sent, "{calls:?}");
	assert_eq!(logged["input_tokens"], 5);
}
