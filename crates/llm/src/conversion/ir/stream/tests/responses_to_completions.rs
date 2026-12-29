use super::*;

#[rstest]
#[case::named_at_the_end(json!("auto"), json!("default"), [json!(null), json!("default")])]
#[case::absent_at_the_start(json!(null), json!("flex"), [json!(null), json!("flex")])]
#[case::same_throughout(json!("flex"), json!("flex"), [json!("flex"), json!("flex")])]
#[case::downgraded(json!("priority"), json!("default"), [json!("priority"), json!("default")])]
#[case::absent_at_the_end(json!("flex"), json!(null), [json!("flex"), json!("flex")])]
fn sends_service_tier_once_known(
	#[case] at_start: Value,
	#[case] at_end: Value,
	#[case] sent: [Value; 2],
	#[values("completed", "incomplete")] ending: &str,
) {
	let output = run(vec![
		lifecycle("created", "in_progress", &at_start),
		event(
			&json!({"type": "response.output_text.delta", "sequence_number": 0, "item_id": "msg_1",
			"output_index": 0, "content_index": 0, "delta": "Hi"}),
		),
		lifecycle(ending, ending, &at_end),
	]);
	let tiers: Vec<&Value> = output
		.sent()
		.into_iter()
		.filter(|chunk| *chunk != DONE)
		.map(|chunk| &chunk["service_tier"])
		.collect();
	assert_eq!(tiers, sent.iter().collect::<Vec<_>>());
	assert_eq!(json!(output.dropped), json!({}));
}

fn run(pieces: Vec<Piece>) -> Output {
	drive(
		|body, log| {
			crate::conversion::responses::from_completions::translate_stream(body, LIMIT, log, LOG_ALL)
		},
		pieces,
		true,
	)
}

fn lifecycle(kind: &str, status: &str, service_tier: &Value) -> Piece {
	event(
		&json!({"type": format!("response.{kind}"), "sequence_number": 0,
		"response": {"id": "resp_1", "object": "response", "created_at": 123, "model": "gpt-x",
			"output": [], "status": status, "service_tier": service_tier}}),
	)
}
