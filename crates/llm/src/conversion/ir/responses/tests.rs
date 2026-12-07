use serde_json::json;

use crate::conversion::ir::tests::{refusal, user_content};

#[test]
fn refuses_max_tokens_over_u32() {
	let mut request = user_content(&json!({"type": "text", "text": "hello"}));
	request["max_tokens"] = json!(u64::from(u32::MAX) + 1);
	assert_eq!(
		refusal(request),
		"max output tokens exceed responses max_output_tokens range"
	);
}
