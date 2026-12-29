use super::*;
use crate::conversion::namespace_tools::NamespaceToolMap;

#[test]
fn opens_response_on_first_chunk() {
	let output = run(vec![text("Hi"), finish("stop"), usage(3, 1, 4)]);
	assert_eq!(
		output.after[0][..2]
			.iter()
			.map(|e| &e["type"])
			.collect::<Vec<_>>(),
		["response.created", "response.in_progress"]
	);
	let created = &output.after[0][0]["response"];
	assert_eq!(created["status"], "in_progress");
	assert_eq!(created["model"], "gpt-x");
	let id = created["id"].as_str().unwrap();
	assert_eq!(id, "chatcmpl-1");
	assert_eq!(output.after[0][1]["response"]["id"], id);
	assert_eq!(output.terminal()["response"]["id"], id);
	assert_eq!(output.terminal()["response"]["model"], "gpt-x");
	let names: Vec<&str> = output
		.text
		.lines()
		.filter_map(|line| line.strip_prefix("event: "))
		.collect();
	assert_eq!(names, vec!["event"; output.sent().len()]);
}

#[test]
fn streams_text_into_one_message() {
	let output = run(vec![
		text("Hel"),
		text("lo"),
		finish("stop"),
		usage(3, 2, 5),
	]);
	let message_id = output.after[0][2]["item"]["id"]
		.as_str()
		.unwrap()
		.to_string();
	assert!(message_id.starts_with("msg_"), "{message_id}");
	assert_eq!(
		output.after[0][2..],
		[
			json!({"type": "response.output_item.added", "sequence_number": 3, "output_index": 0,
			"item": {"type": "message", "content": [], "id": message_id, "role": "assistant", "status": "in_progress"}}),
			json!({"type": "response.content_part.added", "sequence_number": 4, "item_id": message_id,
			"output_index": 0, "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": [], "logprobs": null}}),
			json!({"type": "response.output_text.delta", "sequence_number": 5, "item_id": message_id,
			"output_index": 0, "content_index": 0, "delta": "Hel"}),
		]
	);
	assert_eq!(
		output.after[1],
		[
			json!({"type": "response.output_text.delta", "sequence_number": 6, "item_id": message_id,
			"output_index": 0, "content_index": 0, "delta": "lo"}),
		]
	);
	assert_eq!(output.after[2], Vec::<Value>::new());
	let message = json!({"type": "message", "id": message_id, "role": "assistant", "status": "completed",
		"content": [{"type": "output_text", "text": "Hello", "annotations": [], "logprobs": null}]});
	assert_eq!(
		output.after[3][..3],
		[
			json!({"type": "response.output_text.done", "sequence_number": 7, "item_id": message_id,
			"output_index": 0, "content_index": 0, "text": "Hello", "logprobs": null}),
			json!({"type": "response.content_part.done", "sequence_number": 8, "item_id": message_id,
			"output_index": 0, "content_index": 0, "part": {"type": "output_text", "text": "Hello", "annotations": [], "logprobs": null}}),
			json!({"type": "response.output_item.done", "sequence_number": 9, "output_index": 0, "item": message}),
		]
	);
	let terminal = &output.after[3][3];
	assert_eq!(terminal["type"], "response.completed");
	assert_eq!(terminal["response"]["status"], "completed");
	assert_eq!(terminal["response"]["output"], json!([message]));
	assert_eq!(output.at_end, Vec::<Value>::new());
}

#[test]
fn reasoning_takes_first_index_and_finishes_first() {
	let output = run(vec![
		reasoning("Think"),
		reasoning("ing"),
		text("Hi"),
		finish("stop"),
		usage(3, 2, 5),
	]);
	let added = &output.after[0][2];
	assert_eq!(added["type"], "response.output_item.added");
	assert_eq!(added["output_index"], 0);
	let reasoning_id = added["item"]["id"].as_str().unwrap().to_string();
	assert!(reasoning_id.starts_with("rs_"), "{reasoning_id}");
	assert_eq!(
		added["item"],
		json!({"type": "reasoning", "id": reasoning_id, "summary": [], "status": "in_progress"})
	);
	assert_eq!(
		output.after[0][3],
		json!({"type": "response.reasoning_text.delta", "sequence_number": 4,
		"item_id": reasoning_id, "output_index": 0, "content_index": 0, "delta": "Think"})
	);
	assert_eq!(output.after[1].len(), 1);
	assert_eq!(
		output.after[2]
			.iter()
			.map(|event| (event["type"].as_str().unwrap(), &event["output_index"]))
			.collect::<Vec<_>>(),
		[
			("response.reasoning_text.done", &json!(0)),
			("response.output_item.done", &json!(0)),
			("response.output_item.added", &json!(1)),
			("response.content_part.added", &json!(1)),
			("response.output_text.delta", &json!(1)),
		],
		"the reasoning finishes before the message starts"
	);
	let reasoning = json!({"type": "reasoning", "id": reasoning_id, "summary": [], "status": "completed",
		"content": [{"type": "reasoning_text", "text": "Thinking"}]});
	assert_eq!(
		output.of_type("response.reasoning_text.done")[0]["text"],
		"Thinking"
	);
	assert_eq!(
		output.of_type("response.output_item.done")[0]["item"],
		reasoning
	);
	let final_output = &output.terminal()["response"]["output"];
	assert_eq!(final_output[0], reasoning);
	assert_eq!(final_output[1]["content"][0]["text"], "Hi");
}

#[test]
fn parallel_calls_keep_their_order_and_ids() {
	let output = run(vec![
		call(0, Some("provider_a"), Some("get_weather"), Some("")),
		call(1, Some("provider_b"), Some("get_time"), Some("{\"tz\"")),
		call(0, None, None, Some("{\"city\":")),
		call(1, None, None, Some(":\"UTC\"}")),
		call(0, None, None, Some("\"Lima\"}")),
		finish("tool_calls"),
		usage(3, 2, 5),
	]);
	let first = &output.after[0][2];
	assert_eq!(first["output_index"], 0);
	let a = first["item"]["id"].as_str().unwrap().to_string();
	assert!(a.starts_with("fc_"), "{a}");
	assert_eq!(
		first["item"],
		json!({"type": "function_call", "arguments": "", "call_id": "provider_a",
		"name": "get_weather", "id": a, "status": "in_progress"})
	);
	assert_eq!(
		output.after[0].len(),
		3,
		"an empty argument delta is not sent"
	);
	let b = output.after[1][0]["item"]["id"]
		.as_str()
		.unwrap()
		.to_string();
	assert_ne!(a, b);
	assert_eq!(output.after[1][0]["output_index"], 1);
	assert_eq!(
		output.after[1][1],
		json!({"type": "response.function_call_arguments.delta",
		"sequence_number": 5, "item_id": b, "output_index": 1, "delta": "{\"tz\""})
	);
	assert_eq!(
		output.after[2],
		[json!({"type": "response.function_call_arguments.delta",
		"sequence_number": 6, "item_id": a, "output_index": 0, "delta": "{\"city\":"})]
	);
	let call_a = json!({"type": "function_call", "arguments": "{\"city\":\"Lima\"}", "call_id": "provider_a",
		"name": "get_weather", "id": a, "status": "completed"});
	let call_b = json!({"type": "function_call", "arguments": "{\"tz\":\"UTC\"}", "call_id": "provider_b",
		"name": "get_time", "id": b, "status": "completed"});
	assert_eq!(
		output.after[6][..4],
		[
			json!({"type": "response.function_call_arguments.done", "name": "get_weather", "sequence_number": 9,
			"item_id": a, "output_index": 0, "arguments": "{\"city\":\"Lima\"}"}),
			json!({"type": "response.output_item.done", "sequence_number": 10, "output_index": 0, "item": call_a}),
			json!({"type": "response.function_call_arguments.done", "name": "get_time", "sequence_number": 11,
			"item_id": b, "output_index": 1, "arguments": "{\"tz\":\"UTC\"}"}),
			json!({"type": "response.output_item.done", "sequence_number": 12, "output_index": 1, "item": call_b}),
		]
	);
	assert_eq!(output.terminal()["response"]["status"], "completed");
	assert_eq!(
		output.terminal()["response"]["output"],
		json!([call_a, call_b])
	);
}

#[test]
fn text_after_a_call_follows_it() {
	let output = run(vec![
		call(0, Some("p"), Some("f"), Some("{}")),
		text("Done"),
		finish("stop"),
		usage(3, 2, 5),
	]);
	assert_eq!(output.after[1][0]["type"], "response.output_item.added");
	assert_eq!(output.after[1][0]["output_index"], 1);
	let final_output = &output.terminal()["response"]["output"];
	assert_eq!(final_output[0]["type"], "function_call");
	assert_eq!(final_output[1]["content"][0]["text"], "Done");
}

#[test]
fn text_finishes_before_a_refusal_in_the_same_chunk_starts() {
	let output = run(vec![
		delta(&json!({"content": "Well, ", "refusal": "no."})),
		finish("stop"),
		usage(3, 2, 5),
	]);
	let parts: Vec<(&str, &Value)> = output
		.sent()
		.into_iter()
		.filter(|event| event["content_index"].is_u64())
		.map(|event| (event["type"].as_str().unwrap(), &event["content_index"]))
		.collect();
	assert_eq!(
		parts,
		[
			("response.content_part.added", &json!(0)),
			("response.output_text.delta", &json!(0)),
			("response.output_text.done", &json!(0)),
			("response.content_part.done", &json!(0)),
			("response.content_part.added", &json!(1)),
			("response.output_text.delta", &json!(1)),
			("response.output_text.done", &json!(1)),
			("response.content_part.done", &json!(1)),
		]
	);
	let numbers: Vec<u64> = output
		.sent()
		.iter()
		.map(|event| event["sequence_number"].as_u64().unwrap())
		.collect();
	assert!(
		numbers.iter().copied().eq(1..=numbers.len() as u64),
		"{numbers:?}"
	);
}

#[test]
fn repeated_call_id_keeps_one_call_with_latest_name() {
	let output = run(vec![
		call(0, Some("p"), Some("first"), None),
		call(0, Some("p"), Some("second"), None),
		done(),
	]);
	assert_eq!(output.of_type("response.output_item.added").len(), 1);
	assert_eq!(
		output.of_type("response.function_call_arguments.delta"),
		Vec::<&Value>::new()
	);
	let arguments_done = &output.of_type("response.function_call_arguments.done")[0];
	assert_eq!(arguments_done["name"], "second");
	assert_eq!(arguments_done["arguments"], "");
	assert_eq!(output.terminal()["response"]["output"][0]["name"], "second");
}

#[test]
fn arguments_before_name_open_unnamed_call() {
	let output = run(vec![
		call(0, None, None, Some("{\"a\"")),
		call(0, Some("p"), Some("f"), Some(":1}")),
		done(),
	]);
	assert_eq!(output.after[0][2]["item"]["name"], "");
	assert_eq!(output.after[0][3]["delta"], "{\"a\"");
	assert_eq!(output.after[1].len(), 1);
	assert_eq!(output.after[1][0]["delta"], ":1}");
	let call = &output.terminal()["response"]["output"][0];
	assert_eq!(call["name"], "f");
	assert_eq!(call["arguments"], "{\"a\":1}");
}

#[rstest]
#[case::missing(None)]
#[case::empty(Some(""))]
#[case::repeated(Some("p"))]
fn call_without_its_own_id_gets_one(#[case] id: Option<&str>) {
	let output = run(vec![
		call(0, Some("p"), Some("f"), Some("{}")),
		call(1, id, Some("g"), Some("{")),
		call(1, Some("late"), None, Some("}")),
		done(),
	]);
	let calls = &output.terminal()["response"]["output"];
	assert_eq!(calls[0]["call_id"], "p");
	let made_up = calls[1]["call_id"].as_str().unwrap();
	assert!(made_up.starts_with("call_"), "{made_up}");
	assert_eq!(
		output.of_type("response.output_item.added")[1]["item"]["call_id"],
		made_up
	);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": ["late tool call id"]})
	);
}

#[test]
fn unnamed_call_keeps_arguments_and_reports_gap() {
	let output = run(vec![
		text("a"),
		call(0, Some("p"), None, Some("{}")),
		call(0, None, None, None),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	let [_, _, _, added, arguments] = &output.after[1][..] else {
		panic!("{:?}", output.after[1]);
	};
	assert_eq!(added["item"]["name"], "");
	assert_eq!(arguments["delta"], "{}");
	assert_eq!(output.after[2], Vec::<Value>::new());
	let call = &output.terminal()["response"]["output"][1];
	assert_eq!(
		(&call["name"], &call["arguments"]),
		(&json!(""), &json!("{}"))
	);
	assert_eq!(gaps(&output.telemetry), 1);
}

#[test]
fn call_stays_open_across_text_and_reasoning() {
	let output = run(vec![
		call(0, Some("p"), Some("f"), Some("{")),
		text("a"),
		reasoning("r"),
		call(0, None, None, Some("}")),
		finish("tool_calls"),
		usage(1, 1, 2),
	]);
	let shape = |events: &Vec<Value>| -> Vec<String> {
		events
			.iter()
			.map(|e| format!("{} {}", e["type"].as_str().unwrap(), e["output_index"]))
			.collect()
	};
	assert_eq!(
		shape(&output.after[1]),
		[
			"response.output_item.added 1",
			"response.content_part.added 1",
			"response.output_text.delta 1"
		]
	);
	assert_eq!(
		shape(&output.after[2]),
		[
			"response.output_text.done 1",
			"response.content_part.done 1",
			"response.output_item.done 1",
			"response.output_item.added 2",
			"response.reasoning_text.delta 2"
		]
	);
	assert_eq!(
		shape(&output.after[3]),
		["response.function_call_arguments.delta 0"]
	);
	assert_eq!(
		shape(&output.after[5])[..4],
		[
			"response.function_call_arguments.done 0",
			"response.output_item.done 0",
			"response.reasoning_text.done 2",
			"response.output_item.done 2",
		]
	);
	assert_eq!(
		output.terminal()["response"]["output"][0]["arguments"],
		"{}"
	);
}

#[test]
fn round_trips_thought_signature_on_the_matching_call() {
	let signed = |index: u32, signature: &str| {
		delta(
			&json!({"tool_calls": [{"index": index, "id": format!("p{index}"), "type": "function",
			"function": {"name": "get_weather", "arguments": "{}"},
			"extra_content": {"google": {"thought_signature": signature}}}]}),
		)
	};
	let late_signature = delta(
		&json!({"tool_calls": [{"index": 1, "function": {"arguments": ""},
		"extra_content": {"google": {"thought_signature": "ignored"}}}]}),
	);
	let output = run(vec![
		call(1, Some("p1"), Some("get_time"), Some("{}")),
		late_signature,
		signed(0, "sig-0"),
		finish("tool_calls"),
		usage(3, 2, 5),
	]);
	assert_eq!(output.after[1], Vec::<Value>::new());
	let [reasoning_added, reasoning_done, call_added, _arguments] = &output.after[2][..] else {
		panic!("{:?}", output.after[2]);
	};
	let call_id = call_added["item"]["call_id"].as_str().unwrap();
	let reasoning = json!({"type": "reasoning", "id": reasoning_added["item"]["id"], "summary": [],
		"encrypted_content": crate::conversion::ir::ToolCallSignatureCarrier::encode(call_id, "sig-0"), "status": "completed"});
	assert_eq!(reasoning_added["output_index"], 1);
	assert_eq!(reasoning_added["item"]["status"], "in_progress");
	assert_eq!(reasoning_done["type"], "response.output_item.done");
	assert_eq!(reasoning_done["output_index"], 1);
	assert_eq!(reasoning_done["item"], reasoning);
	assert_eq!(call_added["output_index"], 2);
	let final_output = output.terminal()["response"]["output"]
		.as_array()
		.unwrap()
		.clone();
	let types: Vec<&Value> = final_output.iter().map(|item| &item["type"]).collect();
	assert_eq!(types, ["function_call", "reasoning", "function_call"]);
	assert_eq!(final_output[1], reasoning);
	assert_eq!(output.of_type("response.output_item.done").len(), 3);

	let mut input: Vec<Value> = final_output.clone();
	for item in &final_output {
		if item["type"] == "function_call" {
			input
				.push(json!({"type": "function_call_output", "call_id": item["call_id"], "output": "ok"}));
		}
	}
	let request: crate::types::responses::Request =
		serde_json::from_value(json!({"model": "gemini-3.8-flash", "input": input})).unwrap();
	let translated =
		crate::conversion::openai_compat::from_responses::translate_request(&request).unwrap();
	let next: Value = serde_json::to_value(&translated.request).unwrap();
	let calls = next["messages"][0]["tool_calls"].as_array().unwrap();
	assert_eq!(calls[0]["id"], final_output[0]["call_id"]);
	assert!(calls[0].get("extra_content").is_none());
	assert_eq!(calls[1]["id"], call_id);
	assert_eq!(
		calls[1]["extra_content"]["google"]["thought_signature"],
		"sig-0"
	);
}

#[rstest]
#[case::done(vec![done()])]
#[case::finish_and_usage(vec![finish("tool_calls"), usage(1, 1, 2)])]
fn restores_call_namespace(#[case] ending: Vec<Piece>) {
	let request: crate::types::responses::Request = serde_json::from_value(json!({
		"model": "m", "input": "hi", "tools": [{"type": "namespace", "name": "kernel", "description": "",
			"tools": [{"type": "function", "name": "js", "parameters": {"type": "object"}}]}]}))
	.unwrap();
	let namespaces = crate::conversion::openai_compat::from_responses::translate_request(&request)
		.unwrap()
		.namespaces;
	let mut pieces = vec![call(0, Some("p"), Some("kernel__js"), Some("{}"))];
	pieces.extend(ending);
	let output = run_with(pieces, LIMIT, LOG_ALL, Some(namespaces), true);
	let added = &output.of_type("response.output_item.added")[0]["item"];
	assert_eq!(
		(&added["namespace"], &added["name"]),
		(&json!("kernel"), &json!("js"))
	);
	assert_eq!(
		output.of_type("response.function_call_arguments.done")[0]["name"],
		"js"
	);
	let done = &output.of_type("response.output_item.done")[0]["item"];
	assert_eq!(
		(&done["namespace"], &done["name"]),
		(&json!("kernel"), &json!("js"))
	);
	let call = &output.terminal()["response"]["output"][0];
	assert_eq!(
		(&call["namespace"], &call["name"]),
		(&json!("kernel"), &json!("js"))
	);
}

#[rstest]
#[case::same_chunk(
	vec![
		event(&json!({"id": "chatcmpl-1", "model": "gpt-x",
			"usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
			"choices": [{"index": 0, "delta": {"content": "Hi"}, "finish_reason": "stop"}]})),
		text("after"),
	],
	0,
	Some(2),
)]
#[case::usage_first(vec![text("Hi"), usage(1, 1, 2), finish("stop")], 2, Some(2))]
#[case::done_without_usage(vec![text("Hi"), finish("stop"), done()], 2, None)]
#[case::done_without_finish_reason(vec![text("Hi"), done()], 1, None)]
fn ends_on_finish_reason_and_usage_or_done(
	#[case] pieces: Vec<Piece>,
	#[case] ending_piece: usize,
	#[case] total_tokens: Option<u64>,
) {
	let output = run(pieces);
	for events in output.after.iter().take(ending_piece).skip(1) {
		assert_eq!(events, &Vec::<Value>::new());
	}
	assert_eq!(
		output.after[ending_piece].last().unwrap()["type"],
		"response.completed"
	);
	assert_eq!(
		output.terminal()["response"]
			.get("usage")
			.map(|usage| usage["total_tokens"].clone()),
		total_tokens.map(Value::from)
	);
}

#[rstest]
#[case::at_the_end(vec![])]
#[case::before_a_call(vec![call(0, Some("p"), Some("f"), Some("{}"))])]
#[case::before_reasoning_and_text(vec![reasoning("r"), text("more")])]
fn splits_large_closing_events_across_frames(#[case] after_text: Vec<Piece>) {
	let long = "x".repeat(128 * 1024);
	let mut pieces = vec![text(&long)];
	pieces.extend(after_text);
	pieces.extend([finish("stop"), usage(1, 1, 2)]);
	let output = run(pieces);
	assert_eq!(
		output.terminal()["response"]["output"][0]["content"][0]["text"],
		long.as_str()
	);
	let largest = output.frame_sizes.iter().max().unwrap();
	assert!(*largest < 2 * long.len(), "{:?}", output.frame_sizes);
}

#[test]
fn buffer_limit_stops_sending_and_logging_later_calls() {
	let calls: Vec<Value> = (0..3)
		.map(|index| {
			json!({"index": index, "id": format!("p{index}"), "type": "function",
				"function": {"name": "f", "arguments": ""}})
		})
		.collect();
	let output = run_with(
		vec![delta(&json!({"tool_calls": calls}))],
		1024,
		LOG_ALL,
		None,
		true,
	);
	let opened = output
		.of_type("response.output_item.added")
		.into_iter()
		.filter(|event| event["item"]["type"] == "function_call")
		.count();
	assert_eq!(opened, 2);
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(
		output.terminal()["response"]["error"]["message"],
		crate::AIError::ResponseTooLarge.to_string()
	);
	let logged = &output.telemetry()["output_messages"][0]["content"];
	assert_eq!(logged.as_array().unwrap().len(), 2, "{logged}");
}

#[rstest]
#[case::call_ids(vec![
	call(0, Some(&"a".repeat(1024)), Some("f"), Some("{}")),
	call(1, Some(&"b".repeat(1024)), Some("f"), Some("{}")),
])]
#[case::call_signatures((0..2).map(|index| delta(&json!({"tool_calls": [{"index": index,
	"id": format!("p{index}"), "function": {"name": "f", "arguments": "{}"},
	"extra_content": {"google": {"thought_signature": "s".repeat(1024)}}}]}))).collect())]
fn buffer_limit_counts_retained_call_ids_and_signatures(#[case] calls: Vec<Piece>) {
	let output = run_with(calls, 4 * 1024, LOG_ALL, None, true);
	assert_eq!(
		output.after[0].last().unwrap()["type"],
		"response.function_call_arguments.delta"
	);
	assert_eq!(output.after[1].last().unwrap()["type"], "response.failed");
	assert_eq!(output.terminal()["response"]["output"], json!([]));
}

#[test]
fn disconnect_while_closing_logs_no_ending() {
	let (info, log) = log();
	let upstream = Upstream::default();
	let mut body = crate::conversion::openai_compat::to_responses::translate_stream(
		upstream.body(),
		LIMIT,
		log,
		LOG_ALL,
		None,
	);
	let reply_text = "x".repeat(128 * 1024);
	let Piece::Data(reply) = together(vec![
		text(&reply_text),
		call(0, Some("p"), Some("f"), Some("{}")),
		finish("tool_calls"),
		usage(1, 1, 2),
	]) else {
		unreachable!("pieces share one chunk");
	};
	upstream.push(Ok(Bytes::from(reply)));
	upstream.close();
	let mut cx = Context::from_waker(Waker::noop());
	let mut sent = String::new();
	for _ in 0..2 {
		let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut body).poll_frame(&mut cx) else {
			panic!("the reply is buffered");
		};
		sent.push_str(std::str::from_utf8(&frame.into_data().unwrap()).unwrap());
	}
	assert!(sent.contains("response.output_text.done"), "mid-closing");
	assert!(!sent.contains("response.completed"));
	drop(body);
	let telemetry = serde_json::to_value(&info.lock().unwrap().response).unwrap();
	assert_eq!(telemetry["output_messages"][0]["content"][0]["name"], "f");
	assert_eq!(telemetry["output_messages"][0].get("finish_reason"), None);
}

#[rstest]
#[case::done_alone(vec![done()], None)]
#[case::role_only(vec![delta(&json!({"role": "assistant"})), done()], None)]
#[case::empty_content(vec![delta(&json!({"content": ""})), done()], None)]
#[case::empty_tool_calls(vec![delta(&json!({"tool_calls": []})), done()], None)]
#[case::role_only_with_usage(vec![delta(&json!({"role": "assistant"})), usage(1, 1, 2), done()], Some(2))]
fn done_without_output_or_finish_reason_fails_reply(
	#[case] pieces: Vec<Piece>,
	#[case] total_tokens: Option<u64>,
) {
	let output = run(pieces);
	assert_eq!(
		output.types(),
		[
			"response.created",
			"response.in_progress",
			"response.failed"
		]
	);
	let response = &output.terminal()["response"];
	assert_eq!(response["error"], unreadable_reply_error());
	if let Some(total) = total_tokens {
		assert_eq!(response["usage"]["total_tokens"], total);
		assert_eq!(output.telemetry()["total_tokens"], total);
	}
}

#[test]
fn done_after_skipped_chunk_fails_reply() {
	let output = run(vec![
		event(&json!({"id": "c", "model": null,
			"choices": [{"index": 0, "delta": {"content": "Hi"}, "finish_reason": "stop"}]})),
		done(),
	]);
	assert_eq!(output.terminal()["type"], "response.failed");
	assert_eq!(
		output.terminal()["response"]["error"],
		unreadable_reply_error()
	);
	assert_eq!(json!(output.dropped), json!({"unread": ["chunk"]}));
}

#[rstest]
#[case::reasoning_only(vec![reasoning("Think"), done()])]
#[case::signature_only(vec![delta(&json!({"reasoning_signature": "sig-1"})), done()])]
#[case::tool_call_only(vec![call(0, Some("p"), Some("f"), Some("{}")), done()])]
#[case::refusal_only(vec![delta(&json!({"refusal": "No."})), done()])]
#[case::function_call_only(vec![delta(&json!({"function_call": {"name": "f", "arguments": "{}"}})), done()])]
fn done_without_finish_reason_completes_reply_with_output(#[case] pieces: Vec<Piece>) {
	let output = run(pieces);
	assert_eq!(output.terminal()["type"], "response.completed");
}

#[rstest]
#[case::text_only(vec![text("Hi")])]
#[case::finish_without_usage(vec![text("Hi"), finish("stop")])]
#[case::usage_without_finish(vec![text("Hi"), usage(1, 1, 2)])]
fn early_eof_sends_no_ending(#[case] pieces: Vec<Piece>) {
	let output = run(pieces);
	assert_eq!(output.at_end, Vec::<Value>::new());
	assert!(output.sent().iter().all(|event| {
		let kind = event["type"].as_str().unwrap();
		kind.rsplit('.').next() != Some("done") && !RESPONSES_TERMINAL_EVENTS.contains(&kind)
	}));
	assert_eq!(output.error, None);
}

#[test]
fn unknown_finish_reason_completes_reply() {
	let output = run(vec![
		chunk(&json!({"index": 0, "delta": {"content": "Hi"}, "finish_reason": "eos"})),
		usage(1, 1, 2),
	]);
	let response = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], "response.completed");
	assert_eq!(response["output"][0]["content"][0]["text"], "Hi");
	assert_eq!(output.telemetry()["finish_reasons"], json!(["eos"]));
}

#[rstest]
#[case::length("length", "max_output_tokens")]
#[case::content_filter("content_filter", "content_filter")]
fn early_end_leaves_response_incomplete(#[case] finish_reason: &str, #[case] reason: &str) {
	let output = run(vec![text("Hi"), finish(finish_reason), usage(1, 1, 2)]);
	let response = &output.terminal()["response"];
	assert_eq!(output.terminal()["type"], "response.incomplete");
	assert_eq!(response["status"], "incomplete");
	assert_eq!(response["incomplete_details"], json!({"reason": reason}));
	assert_eq!(response.get("error"), None);
	assert_eq!(response["output"][0]["status"], "incomplete");
	assert_eq!(response["output"][0]["content"][0]["text"], "Hi");
	assert_eq!(
		output.of_type("response.output_item.done")[0]["item"],
		response["output"][0]
	);
	assert_eq!(response["usage"]["total_tokens"], 2);
}

#[test]
fn defers_copilot_error_until_usage_arrives() {
	let output = run(vec![text("Hi"), finish("error"), usage(1, 1, 2)]);
	assert_eq!(output.after[1], Vec::<Value>::new());
	let response = &output.terminal()["response"];
	assert_eq!(output.after[2].last().unwrap()["type"], "response.failed");
	assert_eq!(response["error"], copilot_error());
	assert_eq!(response["output"][0]["content"][0]["text"], "Hi");
	assert_eq!(response["usage"]["total_tokens"], 2);
}

#[test]
fn copilot_error_fails_on_close_without_opening_message() {
	let output = run(vec![reasoning("r"), finish("error")]);
	assert_eq!(output.at_end.last().unwrap()["type"], "response.failed");
	let response = &output.terminal()["response"];
	assert_eq!(response["error"], copilot_error());
	assert_eq!(response["output"].as_array().unwrap().len(), 1);
	assert_eq!(response["output"][0]["type"], "reasoning");
}

#[test]
fn ignores_deltas_after_ending() {
	let output = run(vec![
		text("Hi"),
		finish("stop"),
		usage(1, 1, 2),
		text(" again"),
		reasoning("r"),
		call(0, Some("p"), Some("f"), Some("{}")),
		done(),
	]);
	assert!(output.after[3..].iter().all(Vec::is_empty));
	assert_eq!(output.terminal()["type"], "response.completed");
}

#[rstest]
#[case::readable(json!({"index": 1, "delta": {"content": "b"}}))]
#[case::malformed(json!({"index": 1, "delta": "b"}))]
fn reads_only_first_choice(#[case] second: Value) {
	let output = run(vec![
		event(&json!({"id": "chatcmpl-1", "model": "gpt-x", "choices": [
			{"index": 0, "delta": {"content": "a"}}, second, second]})),
		done(),
	]);
	assert_eq!(output.of_type("response.output_text.delta").len(), 1);
	assert_eq!(
		output.terminal()["response"]["output"][0]["content"][0]["text"],
		"a"
	);
	assert_eq!(
		json!(output.dropped),
		json!({"unread": ["choices[1]", "choices[2]"]})
	);
}

#[test]
fn azure_prompt_filter_preamble_does_not_open_response() {
	let preamble = event(
		&json!({"choices": [], "created": 0, "id": "", "model": "", "object": "",
		"prompt_filter_results": [{"prompt_index": 0, "content_filter_results": {}}]}),
	);
	let output = run(vec![preamble, text("Hi"), done()]);
	assert_eq!(output.after[0], Vec::<Value>::new());
	assert_eq!(output.after[1][0]["response"]["model"], "gpt-x");
	assert_eq!(output.terminal()["response"]["model"], "gpt-x");
	assert_eq!(output.telemetry()["provider_model"], "gpt-x");
	assert_eq!(output.telemetry()["response_id"], "chatcmpl-1");
}

#[test]
fn usage_only_chunk_opens_response() {
	let output = run(vec![usage(1, 1, 2), text("Hi"), done()]);
	assert_eq!(output.after[0].len(), 2);
	assert_eq!(output.after[0][0]["response"]["model"], "gpt-x");
}

#[test]
fn skips_unreadable_chunk() {
	let output = run(vec![
		text("a"),
		raw("data: {not json\n\n"),
		text("b"),
		done(),
	]);
	assert_eq!(output.after[1], Vec::<Value>::new());
	assert_eq!(
		output.terminal()["response"]["output"][0]["content"][0]["text"],
		"ab"
	);
	assert_eq!(output.error, None);
}

#[test]
fn ignores_malformed_unused_metadata() {
	let chunk = event(
		&json!({"id": "chatcmpl-1", "model": "gpt-x", "created": null,
		"object": null, "system_fingerprint": 7,
		"choices": [{"index": 0, "delta": {"content": "hello"}, "logprobs": "bad"}]}),
	);
	let output = run(vec![chunk, done()]);
	assert_eq!(
		output.terminal()["response"]["output"][0]["content"][0]["text"],
		"hello"
	);
}

#[test]
fn provider_error_fails_response_and_stops() {
	let output = run(vec![
		text("a"),
		event(
			&json!({"error": {"message": "slow down", "type": "requests", "code": "rate_limit_exceeded"}}),
		),
		text("b"),
		done(),
	]);
	let response = &output.terminal()["response"];
	assert_eq!(output.after[1].last().unwrap()["type"], "response.failed");
	assert_eq!(
		response["error"],
		json!({"code": "rate_limit_exceeded", "message": "slow down"})
	);
	assert_eq!(response["output"][0]["content"][0]["text"], "a");
	assert_eq!(output.after[2], Vec::<Value>::new());
	assert_eq!(output.at_end, Vec::<Value>::new());
	assert_eq!(output.error, None);
}

#[rstest]
#[case::both_interrupted(vec![
	call(0, Some("a"), Some("f"), Some("{\"x\":")),
	call(1, Some("b"), Some("g"), Some("{\"y\":")),
], &["a incomplete", "b incomplete"])]
#[case::first_finished(vec![
	call(0, Some("a"), Some("f"), Some("{\"x\":1}")),
	call(1, Some("b"), Some("g"), Some("{\"y\":")),
], &["a completed", "b incomplete"])]
#[case::first_finished_in_turns(vec![
	call(0, Some("a"), Some("f"), Some("{\"x\":")),
	call(1, Some("b"), Some("g"), Some("{\"y\":")),
	call(0, None, None, Some("{}}")),
	call(1, None, None, Some("{")),
], &["a completed", "b incomplete"])]
#[case::first_finished_last(vec![
	call(0, Some("a"), Some("f"), Some("{")),
	call(1, Some("b"), Some("g"), Some("{")),
	call(0, None, None, Some("}")),
], &["a completed", "b incomplete"])]
#[case::both_finished_first_last(vec![
	call(0, Some("a"), Some("f"), Some("{")),
	call(1, Some("b"), Some("g"), Some("{}")),
	call(0, None, None, Some("}")),
], &["a completed", "b incomplete"])]
#[case::first_only_opened(vec![
	call(0, Some("a"), Some("f"), Some("")),
	call(1, Some("b"), Some("g"), Some("{")),
], &["a incomplete", "b incomplete"])]
#[case::closed_nested_object(vec![
	call(0, Some("a"), Some("f"), Some("{\"x\":{}")),
	call(1, Some("b"), Some("g"), Some("{")),
], &["a incomplete", "b incomplete"])]
fn early_end_completes_only_finished_calls(
	#[case] calls: Vec<Piece>,
	#[case] expected: &[&str],
	#[values("length", "content_filter", "failure")] ending: &str,
) {
	let mut pieces = calls;
	match ending {
		"failure" => pieces.push(Piece::Fail),
		reason => pieces.extend([finish(reason), usage(1, 1, 2)]),
	}
	let output = run(pieces);
	let status = |item: &Value| {
		let field = |name: &str| item[name].as_str().unwrap().to_string();
		format!("{} {}", field("call_id"), field("status"))
	};
	let done: Vec<String> = output
		.of_type("response.output_item.done")
		.iter()
		.map(|event| status(&event["item"]))
		.collect();
	let reply = output.terminal()["response"]["output"].as_array().unwrap();
	assert_eq!(reply.iter().map(status).collect::<Vec<_>>(), expected);
	assert_eq!(
		done, expected,
		"item.done events agree with the final response"
	);
}

#[test]
fn oversized_event_fails_response() {
	let output = run(vec![
		text("a"),
		raw(&format!("data: \"{}\"\n\n", "x".repeat(2 * 1024 * 1024))),
	]);
	assert_failure_after_text(&output, "SSE event exceeds the size limit");
	assert_eq!(output.error, None);
}

#[test]
fn truncated_event_fails_response_at_eof() {
	let output = run(vec![text("a"), raw("data: {\"id\":")]);
	assert_eq!(output.at_end.last().unwrap()["type"], "response.failed");
	assert_failure_after_text(&output, "Stream ended inside an event");
	assert_eq!(output.error, None);
}

#[test]
fn upstream_failure_before_start_sends_nothing() {
	let output = run(vec![Piece::Fail]);
	assert_eq!(output.sent(), Vec::<&Value>::new());
	assert!(output.error.is_some());
}

#[test]
fn upstream_failure_fails_open_response() {
	let output = run(vec![text("a"), Piece::Fail]);
	assert_failure_after_text(&output, "Upstream stream failed");
	assert!(output.error.is_some());
}

#[test]
fn upstream_failure_after_ending_is_ignored() {
	let output = run(vec![text("a"), finish("stop"), usage(1, 1, 2), Piece::Fail]);
	assert_eq!(output.after[3], Vec::<Value>::new());
	assert_eq!(output.error, None);
}

#[test]
fn keeps_provider_usage_counts() {
	let output = run(vec![
		text("Hi"),
		finish("stop"),
		usage_of(
			&json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 14,
			"prompt_tokens_details": {"cached_tokens": 4, "cache_write_tokens": 3},
			"cache_creation_input_tokens": 7,
			"completion_tokens_details": {"reasoning_tokens": 2}}),
		),
	]);
	assert_eq!(
		output.terminal()["response"]["usage"],
		json!({"input_tokens": 10, "output_tokens": 5,
		"total_tokens": 14, "input_tokens_details": {"cached_tokens": 4, "cache_write_tokens": 3},
		"output_tokens_details": {"reasoning_tokens": 2}})
	);
	let telemetry = output.telemetry();
	assert_eq!(telemetry["input_tokens"], 10);
	assert_eq!(telemetry["output_tokens"], 5);
	assert_eq!(telemetry["total_tokens"], 14);
	assert_eq!(telemetry["cached_input_tokens"], 4);
	assert_eq!(telemetry["cache_creation_input_tokens"], 3);
	assert_eq!(telemetry["reasoning_tokens"], 2);
}

#[test]
fn reads_cache_usage_under_anthropic_names() {
	let output = run(vec![
		text("Hi"),
		finish("stop"),
		usage_of(
			&json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
			"cache_read_input_tokens": 4, "cache_creation_input_tokens": 7}),
		),
	]);
	assert_eq!(
		output.terminal()["response"]["usage"]["input_tokens_details"],
		json!({"cached_tokens": 4, "cache_write_tokens": 7})
	);
	assert_eq!(
		output.terminal()["response"]["usage"]["output_tokens_details"],
		json!({"reasoning_tokens": 0})
	);
	assert_eq!(output.telemetry()["cached_input_tokens"], 4);
	assert_eq!(output.telemetry()["cache_creation_input_tokens"], 7);
}

#[rstest]
#[case::ignores_later_tier(vec![tiered("flex", "a"), tiered("priority", "b")])]
#[case::late_service_tier(vec![text("a"), tiered("flex", "b")])]
fn logs_reply_metadata_and_first_service_tier(#[case] pieces: Vec<Piece>) {
	let output = run_with(pieces, LIMIT, LOG_ALL, None, false);
	let telemetry = output.telemetry();
	assert_eq!(telemetry["provider_model"], "gpt-x");
	assert_eq!(telemetry["response_id"], "chatcmpl-1");
	assert_eq!(telemetry["service_tier"], "flex");
}

#[test]
fn sends_the_service_tier_from_the_start() {
	let output = run(vec![tiered("priority", "a"), done()]);
	assert_eq!(output.after[0][0]["response"]["service_tier"], "priority");
	assert_eq!(output.terminal()["response"]["service_tier"], "priority");
	assert_eq!(json!(output.dropped), json!({}));
}

#[test]
fn logs_reply_on_close() {
	let output = run(vec![
		text("Hi"),
		call(0, Some("provider_a"), Some("f"), Some("{\"a\":1}")),
		finish("tool_calls"),
		usage(1, 1, 2),
		text(" later"),
	]);
	let telemetry = output.telemetry();
	assert_eq!(telemetry["completion"], json!(["Hi"]));
	assert_eq!(telemetry["finish_reasons"], json!(["tool_calls"]));
	assert_eq!(
		telemetry["output_messages"][0]["finish_reason"],
		"completed"
	);
	assert_eq!(
		telemetry["output_messages"][0]["content"],
		json!([
			{"type": "tool_call", "id": "provider_a", "name": "f", "arguments": {"a": 1}}
		])
	);
}

#[test]
fn logs_provider_finish_reason_without_client_ending() {
	let output = run(vec![
		text("Hi"),
		call(0, Some("provider_a"), Some("f"), Some("{}")),
		finish("tool_calls"),
	]);
	let telemetry = output.telemetry();
	assert_eq!(telemetry["completion"], json!(["Hi"]));
	assert_eq!(telemetry["output_messages"][0].get("finish_reason"), None);
	assert_eq!(telemetry["finish_reasons"], json!(["tool_calls"]));
	assert_eq!(telemetry.get("input_tokens"), None);
}

#[test]
fn sends_full_output_without_content_logging() {
	let output = run_with(
		vec![
			reasoning("r"),
			text("Hi"),
			call(0, Some("p"), Some("f"), Some("{}")),
			finish("tool_calls"),
			usage(1, 1, 2),
		],
		LIMIT,
		LogContentFields::default(),
		None,
		true,
	);
	let final_output = &output.terminal()["response"]["output"];
	assert_eq!(final_output[0]["content"][0]["text"], "r");
	assert_eq!(final_output[1]["content"][0]["text"], "Hi");
	assert_eq!(final_output[2]["arguments"], "{}");
	assert_eq!(output.of_type("response.output_text.done")[0]["text"], "Hi");
	let telemetry = output.telemetry();
	assert_eq!(telemetry.get("completion"), None);
	assert_eq!(telemetry.get("output_messages"), None);
	assert_eq!(telemetry["total_tokens"], 2);
}

#[test]
fn times_tokens_on_reasoning_text_and_new_calls() {
	let output = run(vec![
		usage(1, 1, 2),
		reasoning("r"),
		text("a"),
		call(0, Some("p"), Some("f"), Some("{")),
		call(0, None, None, Some("}")),
		finish("tool_calls"),
	]);
	assert!(output.telemetry.first_token.is_some());
	assert_eq!(gaps(&output.telemetry), 2);
}

#[test]
fn logs_partial_reply_on_client_disconnect() {
	let output = run_with(
		vec![text("Hi"), usage(1, 1, 2)],
		LIMIT,
		LOG_ALL,
		None,
		false,
	);
	let telemetry = output.telemetry();
	assert_eq!(telemetry["provider_model"], "gpt-x");
	assert!(output.telemetry.first_token.is_some());
	assert_eq!(telemetry["completion"], json!(["Hi"]));
	assert_eq!(telemetry["input_tokens"], 1);
}

#[test]
fn counts_call_as_token_once_before_ending() {
	let output = run(vec![
		text("a"),
		call(0, Some("p"), Some("f"), Some("{}")),
		finish("tool_calls"),
		usage(1, 2, 3),
		call(0, Some("q"), Some("g"), Some("{}")),
	]);
	assert_eq!(gaps(&output.telemetry), 1);
}

#[test]
fn chunk_boundaries_preserve_reply() {
	let logged = assert_chunk_boundaries_preserve_reply(run, || {
		vec![
			reasoning("r"),
			text("a"),
			call(0, Some("p"), Some("f"), Some("{")),
			call(0, None, None, Some("}")),
			text("b"),
			finish("stop"),
			usage(1, 2, 3),
			text("d"),
		]
	});
	assert_eq!(logged["completion"], json!(["ab"]));
}

#[test]
fn signature_closes_and_encodes_reasoning() {
	let output = run(vec![
		reasoning("Think"),
		delta(&json!({"reasoning_signature": "sig-1"})),
		text("Hi"),
		finish("stop"),
		usage(3, 2, 5),
	]);
	let reasoning = &output.terminal()["response"]["output"][0];
	assert_eq!(
		reasoning["encrypted_content"],
		crate::conversion::ir::responses::ReasoningCarrier::Thinking {
			thinking: "Think",
			signature: "sig-1",
		}
		.encode()
	);
	assert_eq!(
		output.after[1]
			.iter()
			.map(|event| event["type"].as_str().unwrap())
			.collect::<Vec<_>>(),
		["response.reasoning_text.done", "response.output_item.done"],
		"the signature finishes the reasoning"
	);
}

#[test]
fn reports_unsupported_fields_in_drop_order() {
	let output = run(vec![
		event(
			&json!({"id": "chatcmpl-1", "model": "gpt-x", "service_tier": "flex",
			"choices": [{"index": 0, "delta": {"reasoning_content": "r"}}]}),
		),
		delta(&json!({"reasoning_signature": "s"})),
		text("a"),
		call(0, Some("call_1"), Some("f"), Some("{}")),
		delta(&json!({"tool_calls": [{"index": 0,
			"extra_content": {"google": {"thought_signature": "late"}}}]})),
		chunk(&json!({"index": 0, "delta": {}, "finish_reason": "stop", "stop_reason": "END"})),
		event(&json!({"id": "chatcmpl-1", "model": "gpt-x", "choices": [],
			"usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3,
			"completion_tokens_details": {"audio_tokens": 1}}})),
	]);
	assert_eq!(
		json!(output.dropped),
		json!({"unsupported": [
			"tool call signature",
			"stop_sequence",
			"usage audio tokens",
		]})
	);
}

impl Output {
	fn telemetry(&self) -> Value {
		serde_json::to_value(&self.telemetry).unwrap()
	}
}

fn run(pieces: Vec<Piece>) -> Output {
	run_with(pieces, LIMIT, LOG_ALL, None, true)
}

fn run_with(
	pieces: Vec<Piece>,
	limit: usize,
	log_content: LogContentFields,
	namespaces: Option<NamespaceToolMap>,
	close: bool,
) -> Output {
	let output = drive(
		|body, log| {
			crate::conversion::openai_compat::to_responses::translate_stream(
				body,
				limit,
				log,
				log_content,
				namespaces.map(Arc::new),
			)
		},
		pieces,
		close,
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

fn assert_failure_after_text(output: &Output, message: &str) {
	let terminal = output.terminal();
	assert_eq!(terminal["type"], "response.failed");
	assert_eq!(terminal["response"]["output"][0]["content"][0]["text"], "a");
	assert_eq!(terminal["response"]["error"]["message"], message);
}

fn copilot_error() -> Value {
	json!({"code": "server_error",
		"message": "Upstream chat completion ended with finish_reason: error"})
}

fn unreadable_reply_error() -> Value {
	json!({"code": "server_error",
		"message": "could not read content or a finish reason from the upstream response"})
}

fn chunk(choice: &Value) -> Piece {
	event(&json!({"id": "chatcmpl-1", "model": "gpt-x", "choices": [choice]}))
}

fn delta(delta: &Value) -> Piece {
	chunk(&json!({"index": 0, "delta": delta}))
}

fn text(text: &str) -> Piece {
	delta(&json!({"content": text}))
}

fn reasoning(text: &str) -> Piece {
	delta(&json!({"reasoning_content": text}))
}

fn tiered(tier: &str, content: &str) -> Piece {
	event(
		&json!({"id": "chatcmpl-1", "model": "gpt-x", "service_tier": tier,
		"choices": [{"index": 0, "delta": {"content": content}}]}),
	)
}

fn call(index: u32, id: Option<&str>, name: Option<&str>, arguments: Option<&str>) -> Piece {
	let mut function = json!({});
	if let Some(name) = name {
		function["name"] = json!(name);
	}
	if let Some(arguments) = arguments {
		function["arguments"] = json!(arguments);
	}
	let mut call = json!({"index": index, "function": function});
	if let Some(id) = id {
		call["id"] = json!(id);
		call["type"] = json!("function");
	}
	delta(&json!({"tool_calls": [call]}))
}

fn finish(reason: &str) -> Piece {
	chunk(&json!({"index": 0, "delta": {}, "finish_reason": reason}))
}

fn usage(prompt: u32, completion: u32, total: u32) -> Piece {
	usage_of(
		&json!({"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": total}),
	)
}

fn usage_of(usage: &Value) -> Piece {
	event(&json!({"id": "chatcmpl-1", "model": "gpt-x", "choices": [], "usage": usage}))
}

fn done() -> Piece {
	raw("data: [DONE]\n\n")
}
