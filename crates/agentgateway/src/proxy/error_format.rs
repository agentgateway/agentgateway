//! OpenAI-style JSON error bodies for responses the gateway generates on LLM (AI) routes.

use ::http::StatusCode;

/// How gateway-generated error bodies are rendered. `PlainText` is the long-standing behavior and
/// remains the default; `OpenAI` is selected per request once the backend is known to be an LLM backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ErrorFormat {
	#[default]
	PlainText,
	OpenAI,
}

/// Wording provenance: `invalid_request_error` (400) and `rate_limit_error` (429) are named in
/// OpenAI's error-code guide; 401 mirrors the `invalid_request_error`/`invalid_api_key` pair seen in
/// real OpenAI 401 payloads. The other `code` values and the 403/504 `type` values are not documented
/// by OpenAI, so they are gateway-chosen. Clients key off the HTTP status, not these strings.
///
/// Builds the `{"error": {...}}` body for the statuses the gateway formats: 400, 401, 403, 429, 504.
/// Returns `None` for any other status so the caller keeps its existing body.
pub(crate) fn openai_error_body(status: StatusCode, message: &str) -> Option<String> {
	let (kind, code) = match status {
		StatusCode::BAD_REQUEST => ("invalid_request_error", "invalid_request"),
		StatusCode::UNAUTHORIZED => ("invalid_request_error", "invalid_api_key"),
		StatusCode::FORBIDDEN => ("permission_error", "authorization_failed"),
		StatusCode::TOO_MANY_REQUESTS => ("rate_limit_error", "rate_limit_exceeded"),
		StatusCode::GATEWAY_TIMEOUT => ("timeout_error", "request_timeout"),
		_ => return None,
	};
	Some(
		serde_json::json!({
			"error": {
				"message": message,
				"type": kind,
				"param": null,
				"code": code,
			}
		})
		.to_string(),
	)
}
