use serde_json::json;

use super::from_completions::translate_request;

#[test]
fn preserves_shared_fields_and_defaults_store_to_false() {
	let request = serde_json::from_value(json!({
		"model": "gpt-5",
		"messages": [{"role": "user", "content": "hi"}],
		"response_format": {"type": "json_object"},
		"verbosity": "low",
		"user": "u1",
		"safety_identifier": "s1",
		"prompt_cache_key": "k1",
		"metadata": {"team": "a"},
	}))
	.unwrap();
	let request = serde_json::to_value(translate_request(request).unwrap()).unwrap();
	for (field, value) in [
		(
			"/text",
			json!({"format": {"type": "json_object"}, "verbosity": "low"}),
		),
		("/store", json!(false)),
		("/user", json!("u1")),
		("/safety_identifier", json!("s1")),
		("/prompt_cache_key", json!("k1")),
		("/metadata", json!({"team": "a"})),
	] {
		assert_eq!(request.pointer(field), Some(&value), "{field}");
	}
}

#[test]
fn sends_custom_tool_history_as_custom_items() {
	let request = serde_json::from_value(json!({
		"model": "gpt-5",
		"messages": [
			{"role": "user", "content": "run it"},
			{"role": "assistant", "tool_calls": [{"type": "custom", "id": "call_1",
				"custom": {"name": "python", "input": "print(1)"}}]},
			{"role": "tool", "tool_call_id": "call_1", "content": "1"},
		],
	}))
	.unwrap();
	let request = serde_json::to_value(translate_request(request).unwrap()).unwrap();
	assert_eq!(
		request["input"][1],
		json!({"type": "custom_tool_call", "call_id": "call_1", "name": "python",
			"input": "print(1)"})
	);
	assert_eq!(
		request["input"][2],
		json!({"type": "custom_tool_call_output", "call_id": "call_1", "output": "1"})
	);
}
