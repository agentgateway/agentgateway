//! Anthropic Messages provider events, built for route tests.

use super::*;

pub(super) fn start() -> Piece {
	event(&json!({"type": "message_start", "message": {
		"id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
		"content": [], "stop_reason": null, "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 1}}}))
}

pub(super) fn block(index: u32, block: &Value) -> Piece {
	event(&json!({"type": "content_block_start", "index": index, "content_block": block}))
}

pub(super) fn text_block(index: u32) -> Piece {
	block(index, &json!({"type": "text", "text": ""}))
}

pub(super) fn thinking_block(index: u32) -> Piece {
	block(
		index,
		&json!({"type": "thinking", "thinking": "", "signature": ""}),
	)
}

pub(super) fn tool_block(index: u32, id: &str, name: &str) -> Piece {
	block(
		index,
		&json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
	)
}

pub(super) fn delta(index: u32, delta: &Value) -> Piece {
	event(&json!({"type": "content_block_delta", "index": index, "delta": delta}))
}

pub(super) fn text(index: u32, text: &str) -> Piece {
	delta(index, &json!({"type": "text_delta", "text": text}))
}

pub(super) fn thinking(index: u32, thinking: &str) -> Piece {
	delta(
		index,
		&json!({"type": "thinking_delta", "thinking": thinking}),
	)
}

pub(super) fn signature(index: u32, signature: &str) -> Piece {
	delta(
		index,
		&json!({"type": "signature_delta", "signature": signature}),
	)
}

pub(super) fn arguments(index: u32, arguments: &str) -> Piece {
	delta(
		index,
		&json!({"type": "input_json_delta", "partial_json": arguments}),
	)
}

pub(super) fn stop(index: u32) -> Piece {
	event(&json!({"type": "content_block_stop", "index": index}))
}

pub(super) fn end(reason: &str, usage: &Value) -> Piece {
	event(&json!({"type": "message_delta",
		"delta": {"stop_reason": reason, "stop_sequence": null}, "usage": usage}))
}

pub(super) fn message_stop() -> Piece {
	event(&json!({"type": "message_stop"}))
}

pub(super) fn overloaded() -> Piece {
	event(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}))
}
