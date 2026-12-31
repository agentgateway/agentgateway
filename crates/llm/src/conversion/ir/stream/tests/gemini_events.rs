//! Native Gemini provider replies and the history they come back as, for route tests.

use super::*;

/// Thoughts, text and two calls, of which Gemini signs the first.
pub(super) fn reply() -> Vec<Piece> {
	vec![
		event(
			&json!({"responseId": "r1", "modelVersion": "gemini-3-flash", "candidates": [{"content":
			{"role": "model", "parts": [{"text": "plan", "thought": true}]}}]}),
		),
		event(
			&json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Checking."}]}}]}),
		),
		event(
			&json!({"candidates": [{"content": {"role": "model", "parts": [
			{"functionCall": {"name": "get_weather", "args": {"city": "Lima"}}, "thoughtSignature": "sig0"},
			{"functionCall": {"name": "get_time", "args": {}}}
		]}, "finishReason": "STOP"}],
			"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2, "thoughtsTokenCount": 3,
			"totalTokenCount": 12}}),
		),
	]
}

/// Checks the parts Gemini gets for the turn after `reply`.
pub(super) fn assert_replays_reply(request: &[u8]) {
	let request: Value = serde_json::from_slice(request).unwrap();
	assert_eq!(
		json!([
			request["contents"][1]["parts"],
			request["contents"][2]["parts"]
		]),
		json!([
			[
				{"text": "Checking."},
				{"functionCall": {"name": "get_weather", "args": {"city": "Lima"}}, "thoughtSignature": "sig0"},
				{"functionCall": {"name": "get_time", "args": {}}}
			],
			[
				{"functionResponse": {"name": "get_weather", "response": {"content": "ok"}}},
				{"functionResponse": {"name": "get_time", "response": {"content": "ok"}}}
			]
		])
	);
}

/// Two calls with the given IDs, of which Gemini signs the first.
pub(super) fn calls(ids: [&str; 2]) -> Value {
	json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": [
		{"functionCall": {"id": ids[0], "name": "f", "args": {}}, "thoughtSignature": "sig0"},
		{"functionCall": {"id": ids[1], "name": "g", "args": {}}}
	]}, "finishReason": "STOP"}]})
}

/// Ten calls with the given signature in one event, then usage in the next.
pub(super) fn many_calls_then_usage(signature: Option<&str>) -> Vec<Piece> {
	let call = json!({"functionCall": {"name": "f", "args": {}}, "thoughtSignature": signature});
	vec![
		event(
			&json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": vec![call; 10]}}]}),
		),
		event(&json!({"candidates": [{"finishReason": "STOP"}],
			"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7}})),
	]
}
