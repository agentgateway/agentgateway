//! OpenTelemetry semantic conventions. Conventions owned by another project belong with the
//! policy that emits them, not here; see `http/substrate/ateattr.rs`.

use agent_core::telemetry::ValueBag;
use http::Version;

pub(crate) mod attribute {
	pub const CLIENT_ADDRESS: &str = "client.address";
	pub const GEN_AI_USAGE_CACHE_WRITE_INPUT_TOKENS: &str = "gen_ai.usage.cache_write.input_tokens";
	pub const HTTP_REQUEST_METHOD: &str = "http.request.method";
	pub const HTTP_REQUEST_RESEND_COUNT: &str = "http.request.resend_count";
	pub const HTTP_RESPONSE_STATUS_CODE: &str = "http.response.status_code";
	pub const NETWORK_PROTOCOL_VERSION: &str = "network.protocol.version";
	pub const RPC_STATUS_CODE: &str = "rpc.status_code";
	pub const SERVER_ADDRESS: &str = "server.address";
	pub const SERVER_PORT: &str = "server.port";
	pub const URL_PATH: &str = "url.path";
	pub const URL_QUERY: &str = "url.query";
	pub const URL_SCHEME: &str = "url.scheme";

	pub const AGW_TRACE_ID: &str = "agw.trace.id";
	pub const AGW_SPAN_ID: &str = "agw.span.id";
	pub const AGW_DURATION: &str = "agw.duration";
}

/// Maps an access log attribute name to the name used in OTel outputs (spans, OTLP logs and the
/// `Otel` stdout preset). See https://github.com/agentgateway/agentgateway/issues/3980.
pub(crate) fn otel_attribute(key: &str) -> &str {
	use attribute::*;
	match key {
		"src.addr" => CLIENT_ADDRESS,
		"http.method" => HTTP_REQUEST_METHOD,
		"http.host" | "tls.sni" => SERVER_ADDRESS,
		"http.path" => URL_PATH,
		"http.version" => NETWORK_PROTOCOL_VERSION,
		"http.status" => HTTP_RESPONSE_STATUS_CODE,
		"grpc.status" => RPC_STATUS_CODE,
		"retry.attempt" => HTTP_REQUEST_RESEND_COUNT,
		"gen_ai.usage.cache_creation.input_tokens" => GEN_AI_USAGE_CACHE_WRITE_INPUT_TOKENS,
		"trace.id" => AGW_TRACE_ID,
		"span.id" => AGW_SPAN_ID,
		"duration" => AGW_DURATION,
		"gateway" => "agw.gateway",
		"listener" => "agw.listener",
		"route" => "agw.route",
		"route_rule" => "agw.route_rule",
		"endpoint" => "agw.endpoint",
		"protocol" => "agw.protocol",
		"reason" => "agw.reason",
		"jwt.sub" => "agw.jwt.sub",
		"src.identity" => "agw.src.identity",
		"inferencepool.selected_endpoint" => "agw.inferencepool.selected_endpoint",
		"mcp.target" => "agw.mcp.target",
		"mcp.resource.type" => "agw.mcp.resource.type",
		"mcp.error.code" => "agw.mcp.error.code",
		"mcp.error.message" => "agw.mcp.error.message",
		"a2a.method" => "agw.a2a.method",
		"a2a.context.id" => "agw.a2a.context.id",
		"a2a.response.outcome" => "agw.a2a.response.outcome",
		"a2a.response.error_code" => "agw.a2a.response.error_code",
		"a2a.result.kind" => "agw.a2a.result.kind",
		key => key,
	}
}

pub(crate) fn apply_otel_attributes<'a>(attributes: &mut [(&'a str, Option<ValueBag<'a>>)]) {
	for (key, value) in attributes {
		if *key == "grpc.status" {
			*value = value
				.as_ref()
				.and_then(ValueBag::to_i64)
				.and_then(|code| i32::try_from(code).ok())
				.map(|code| grpc_status_code(tonic::Code::from_i32(code)).into());
		}
		*key = otel_attribute(key);
	}
}

/// https://github.com/open-telemetry/semantic-conventions/blob/v1.45.0/docs/rpc/grpc.md
pub(crate) fn grpc_status_code(code: tonic::Code) -> &'static str {
	use tonic::Code;
	match code {
		Code::Ok => "OK",
		Code::Cancelled => "CANCELLED",
		Code::Unknown => "UNKNOWN",
		Code::InvalidArgument => "INVALID_ARGUMENT",
		Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
		Code::NotFound => "NOT_FOUND",
		Code::AlreadyExists => "ALREADY_EXISTS",
		Code::PermissionDenied => "PERMISSION_DENIED",
		Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
		Code::FailedPrecondition => "FAILED_PRECONDITION",
		Code::Aborted => "ABORTED",
		Code::OutOfRange => "OUT_OF_RANGE",
		Code::Unimplemented => "UNIMPLEMENTED",
		Code::Internal => "INTERNAL",
		Code::Unavailable => "UNAVAILABLE",
		Code::DataLoss => "DATA_LOSS",
		Code::Unauthenticated => "UNAUTHENTICATED",
	}
}

pub(crate) fn protocol_version(version: &Version) -> Option<&'static str> {
	match *version {
		Version::HTTP_09 => Some("0.9"),
		Version::HTTP_10 => Some("1.0"),
		Version::HTTP_11 => Some("1.1"),
		Version::HTTP_2 => Some("2"),
		Version::HTTP_3 => Some("3"),
		_ => None,
	}
}

pub(crate) fn path_and_query(value: &str) -> (&str, Option<&str>) {
	value
		.split_once('?')
		.map_or((value, None), |(path, query)| (path, Some(query)))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn converts_http_values() {
		assert_eq!(otel_attribute("src.addr"), "client.address");
		assert_eq!(otel_attribute("http.method"), "http.request.method");
		assert_eq!(otel_attribute("http.host"), "server.address");
		assert_eq!(otel_attribute("http.path"), "url.path");
		assert_eq!(otel_attribute("http.version"), "network.protocol.version");
		assert_eq!(otel_attribute("http.status"), "http.response.status_code");
		assert_eq!(otel_attribute("custom"), "custom");

		assert_eq!(protocol_version(&Version::HTTP_09), Some("0.9"));
		assert_eq!(protocol_version(&Version::HTTP_10), Some("1.0"));
		assert_eq!(protocol_version(&Version::HTTP_11), Some("1.1"));
		assert_eq!(protocol_version(&Version::HTTP_2), Some("2"));
		assert_eq!(protocol_version(&Version::HTTP_3), Some("3"));
		assert_eq!(path_and_query("/get?q=otel"), ("/get", Some("q=otel")));
	}

	#[test]
	fn renames_attributes() {
		assert_eq!(otel_attribute("tls.sni"), "server.address");
		assert_eq!(otel_attribute("grpc.status"), "rpc.status_code");
		assert_eq!(otel_attribute("retry.attempt"), "http.request.resend_count");
		assert_eq!(
			otel_attribute("gen_ai.usage.cache_creation.input_tokens"),
			"gen_ai.usage.cache_write.input_tokens"
		);
		assert_eq!(otel_attribute("trace.id"), "agw.trace.id");
		assert_eq!(otel_attribute("route_rule"), "agw.route_rule");
		assert_eq!(otel_attribute("mcp.error.code"), "agw.mcp.error.code");
		assert_eq!(otel_attribute("a2a.method"), "agw.a2a.method");
		assert_eq!(otel_attribute("mcp.method.name"), "mcp.method.name");
		assert_eq!(otel_attribute("a2a.task.state"), "a2a.task.state");
		assert_eq!(
			otel_attribute("agw.ai.original_model"),
			"agw.ai.original_model"
		);
	}

	#[test]
	fn converts_grpc_status() {
		let mut attributes = [
			("grpc.status", Some(ValueBag::from(4_u8))),
			("grpc.status", Some(ValueBag::from(99_u8))),
			("grpc.status", None),
		];
		apply_otel_attributes(&mut attributes);
		let values = attributes
			.iter()
			.map(|(k, v)| {
				(
					*k,
					v.as_ref().and_then(|v| v.to_str().map(|s| s.into_owned())),
				)
			})
			.collect::<Vec<_>>();
		assert_eq!(
			values,
			[
				("rpc.status_code", Some("DEADLINE_EXCEEDED".to_string())),
				("rpc.status_code", Some("UNKNOWN".to_string())),
				("rpc.status_code", None),
			]
		);
	}
}
