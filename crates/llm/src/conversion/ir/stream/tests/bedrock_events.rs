//! Bedrock Converse provider events, built for route tests.

use aws_smithy_types::event_stream::{Header, HeaderValue, Message};

use super::*;

pub(super) fn aws(event_type: &str, payload: &Value) -> Piece {
	let message = Message::new(serde_json::to_vec(payload).unwrap())
		.add_header(Header::new(
			":event-type",
			HeaderValue::String(event_type.to_string().into()),
		))
		.add_header(Header::new(
			":message-type",
			HeaderValue::String("event".into()),
		));
	encode(&message)
}

pub(super) fn exception(kind: &str, message: &str) -> Piece {
	let message = Message::new(serde_json::to_vec(&json!({"message": message})).unwrap())
		.add_header(Header::new(
			":exception-type",
			HeaderValue::String(kind.to_string().into()),
		))
		.add_header(Header::new(
			":message-type",
			HeaderValue::String("exception".into()),
		));
	encode(&message)
}

pub(super) fn encode(message: &Message) -> Piece {
	let mut encoded = Vec::new();
	aws_smithy_eventstream::frame::write_message_to(message, &mut encoded).unwrap();
	Piece::Data(encoded)
}

pub(super) fn start() -> Piece {
	aws("messageStart", &json!({"role": "assistant"}))
}

pub(super) fn text(index: i32, text: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"text": text}}),
	)
}

pub(super) fn reasoning(index: i32, text: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"reasoningContent": {"text": text}}}),
	)
}

pub(super) fn signature(index: i32, signature: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"reasoningContent": {"signature": signature}}}),
	)
}

pub(super) fn redacted(index: i32, data: impl serde::Serialize) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"reasoningContent": {"redactedContent": data}}}),
	)
}

pub(super) fn tool_start(index: i32, id: &str, name: &str) -> Piece {
	aws(
		"contentBlockStart",
		&json!({"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": id, "name": name}}}),
	)
}

pub(super) fn tool_input(index: i32, input: &str) -> Piece {
	aws(
		"contentBlockDelta",
		&json!({"contentBlockIndex": index, "delta": {"toolUse": {"input": input}}}),
	)
}

pub(super) fn stop(index: i32) -> Piece {
	aws("contentBlockStop", &json!({"contentBlockIndex": index}))
}

pub(super) fn message_stop(reason: &str) -> Piece {
	aws("messageStop", &json!({"stopReason": reason}))
}

pub(super) fn metadata(input: u64, output: u64, total: u64) -> Piece {
	aws(
		"metadata",
		&json!({"usage": {"inputTokens": input, "outputTokens": output, "totalTokens": total}}),
	)
}
