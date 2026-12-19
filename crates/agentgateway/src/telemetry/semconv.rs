//! OpenTelemetry semantic conventions. Conventions owned by another project belong with the
//! policy that emits them, not here; see `http/substrate/ateattr.rs`.

use agent_core::telemetry::ValueBag;
use http::Version;
use opentelemetry::{KeyValue, Value};

use crate::{apply, schema_enum};

pub(crate) mod attribute {
	pub const CLIENT_ADDRESS: &str = "client.address";
	pub const HTTP_REQUEST_METHOD: &str = "http.request.method";
	pub const HTTP_REQUEST_RESEND_COUNT: &str = "http.request.resend_count";
	pub const HTTP_RESPONSE_STATUS_CODE: &str = "http.response.status_code";
	pub const NETWORK_PROTOCOL_VERSION: &str = "network.protocol.version";
	pub const RPC_STATUS_CODE: &str = "rpc.status_code";
	pub const RPC_SYSTEM_NAME: &str = "rpc.system.name";
	pub const SERVER_ADDRESS: &str = "server.address";
	pub const SERVER_PORT: &str = "server.port";
	pub const URL_PATH: &str = "url.path";
	pub const URL_QUERY: &str = "url.query";
	pub const URL_SCHEME: &str = "url.scheme";

	pub const AGW_TRACE_ID: &str = "agw.trace.id";
	pub const AGW_SPAN_ID: &str = "agw.span.id";
	pub const AGW_DURATION: &str = "agw.duration";
	pub const AGW_ERROR: &str = "agw.error";
}

/// Attribute names for request spans, OTLP access logs and the `otel` stdout access log preset.
#[apply(schema_enum!)]
#[derive(Default)]
pub enum OtelAttributeNames {
	/// Unprefixed agentgateway names, such as `route`, `grpc.status` and `trace.id`.
	#[default]
	Legacy,
	/// Both the legacy and the latest names.
	Duplicate,
	/// agentgateway attributes under `agw.`, and OpenTelemetry semantic convention names where
	/// one exists, such as `rpc.status_code`. Request spans omit `agw.trace.id`, `agw.span.id`,
	/// `agw.duration` and `agw.error`, which the span itself carries. `agw.duration` is in seconds.
	/// Also applies to child spans, such as outbound calls.
	Latest,
}

pub(crate) fn http_attribute(key: &str) -> &str {
	match key {
		"src.addr" => attribute::CLIENT_ADDRESS,
		"http.method" => attribute::HTTP_REQUEST_METHOD,
		"http.host" => attribute::SERVER_ADDRESS,
		"http.path" => attribute::URL_PATH,
		"http.version" => attribute::NETWORK_PROTOCOL_VERSION,
		"http.status" => attribute::HTTP_RESPONSE_STATUS_CODE,
		key => key,
	}
}

macro_rules! renames {
	($($legacy:literal => $latest:literal,)*) => {
		pub(crate) fn latest_attribute(key: &str) -> Option<&'static str> {
			match key {
				"tls.sni" => Some(attribute::SERVER_ADDRESS),
				$($legacy => Some($latest),)*
				_ => None,
			}
		}

		#[cfg(any(test, feature = "schema"))]
		pub(crate) fn legacy_attributes(key: &str) -> Vec<&'static str> {
			[$(($legacy, $latest),)*]
				.into_iter()
				.filter(|(_, latest)| *latest == key)
				.map(|(legacy, _)| legacy)
				.collect()
		}
	};
}

renames! {
	"grpc.status" => "rpc.status_code",
	"retry.attempt" => "agw.retry.attempt",
	"gen_ai.usage.cache_creation.input_tokens" => "gen_ai.usage.cache_write.input_tokens",
	"gen_ai.usage.reasoning_tokens" => "gen_ai.usage.reasoning.output_tokens",
	"gen_ai.usage.output_image_tokens" => "gen_ai.usage.image.output_tokens",
	"gen_ai.usage.input_audio_tokens" => "gen_ai.usage.audio.input_tokens",
	"gen_ai.usage.output_audio_tokens" => "gen_ai.usage.audio.output_tokens",
	"gen_ai.usage.audio_seconds" => "agw.ai.usage.audio_seconds",
	"trace.id" => "agw.trace.id",
	"span.id" => "agw.span.id",
	"duration" => "agw.duration",
	"error" => "agw.error",
	"connection.id" => "agw.connection.id",
	"request.id" => "agw.request.id",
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
	"mcp.error.code" => "rpc.status_code",
	"mcp.error.message" => "agw.mcp.error.message",
	"a2a.method" => "a2a.method.name",
	"a2a.context.id" => "gen_ai.conversation.id",
	"a2a.response.outcome" => "agw.a2a.response.outcome",
	"a2a.response.error_code" => "agw.a2a.response.error_code",
	"a2a.result.kind" => "agw.a2a.result.kind",
}

fn latest_value<'a>(legacy: &str, value: Option<ValueBag<'a>>) -> Option<ValueBag<'a>> {
	match legacy {
		"grpc.status" => value
			.as_ref()
			.and_then(ValueBag::to_i64)
			.and_then(|code| i32::try_from(code).ok())
			.map(|code| grpc_status_code(tonic::Code::from_i32(code)).into()),
		"a2a.method" => value.map(|method| match a2a_method_name(&method.to_string()) {
			Some(name) => name.into(),
			None => method,
		}),
		_ => value,
	}
}

/// Sets the MCP JSON-RPC error code that `mcp.error.code` became, as text.
/// https://github.com/open-telemetry/semantic-conventions-genai/blob/v0.1.0/model/mcp/common.yaml
pub(crate) fn apply_mcp_status_code<'a>(
	attributes: &mut [(&'a str, Option<ValueBag<'a>>)],
	code: Option<&'a str>,
) {
	for (key, value) in attributes {
		if *key == attribute::RPC_STATUS_CODE && value.as_ref().is_some_and(|v| v.to_str().is_none()) {
			*value = code.map(Into::into);
		}
	}
}

pub(crate) fn apply_otel_attributes<'a>(
	names: OtelAttributeNames,
	attributes: &mut Vec<(&'a str, Option<ValueBag<'a>>)>,
) {
	match names {
		OtelAttributeNames::Legacy => {},
		OtelAttributeNames::Duplicate => {
			for i in 0..attributes.len() {
				let (key, value) = attributes[i].clone();
				if let Some(latest) = latest_attribute(key)
					&& value.is_some()
				{
					attributes.push((latest, latest_value(key, value)));
					if key == "grpc.status" {
						attributes.push((attribute::RPC_SYSTEM_NAME, Some("grpc".into())));
					}
				}
			}
		},
		OtelAttributeNames::Latest => {
			let mut grpc = false;
			for (key, value) in attributes.iter_mut() {
				if let Some(latest) = latest_attribute(key) {
					grpc |= *key == "grpc.status" && value.is_some();
					*value = latest_value(key, value.take());
					*key = latest;
				}
			}
			if grpc {
				attributes.push((attribute::RPC_SYSTEM_NAME, Some("grpc".into())));
			}
		},
	}
}

fn span_latest_attribute(key: &str) -> Option<&'static str> {
	match key {
		"http.method" => Some(attribute::HTTP_REQUEST_METHOD),
		"http.host" => Some(attribute::SERVER_ADDRESS),
		"http.path" => Some(attribute::URL_PATH),
		"http.status" => Some(attribute::HTTP_RESPONSE_STATUS_CODE),
		key => latest_attribute(key),
	}
}

pub(crate) fn apply_span_attributes(names: OtelAttributeNames, attributes: &mut Vec<KeyValue>) {
	if names == OtelAttributeNames::Legacy {
		return;
	}
	let mut latest = Vec::new();
	for KeyValue { key, value, .. } in attributes.iter() {
		let Some(name) = span_latest_attribute(key.as_str()) else {
			continue;
		};
		match (key.as_str(), value) {
			("http.path", Value::String(path)) => {
				let (path, query) = path_and_query(path.as_str());
				latest.push(KeyValue::new(attribute::URL_PATH, path.to_owned()));
				if let Some(query) = query {
					latest.push(KeyValue::new(attribute::URL_QUERY, query.to_owned()));
				}
			},
			("grpc.status", Value::I64(code)) => {
				let code = i32::try_from(*code).map_or(tonic::Code::Unknown, tonic::Code::from_i32);
				latest.push(KeyValue::new(name, grpc_status_code(code)));
				latest.push(KeyValue::new(attribute::RPC_SYSTEM_NAME, "grpc"));
			},
			_ => latest.push(KeyValue::new(name, value.clone())),
		}
	}
	if names == OtelAttributeNames::Latest {
		attributes.retain(|kv| span_latest_attribute(kv.key.as_str()).is_none());
	}
	attributes.extend(latest);
}

/// A2A v0.3 JSON-RPC methods, by their v1.0 names. v1.0 JSON-RPC methods already are the names.
/// https://a2a-protocol.org/v0.3.0/specification/#356-method-mapping-reference-table
/// https://a2a-protocol.org/latest/specification/#53-method-mapping-reference
fn a2a_method_name(method: &str) -> Option<&'static str> {
	match method {
		"message/send" => Some("SendMessage"),
		"message/stream" => Some("SendStreamingMessage"),
		"tasks/get" => Some("GetTask"),
		"tasks/list" => Some("ListTasks"),
		"tasks/cancel" => Some("CancelTask"),
		"tasks/resubscribe" => Some("SubscribeToTask"),
		"tasks/pushNotificationConfig/set" => Some("CreateTaskPushNotificationConfig"),
		"tasks/pushNotificationConfig/get" => Some("GetTaskPushNotificationConfig"),
		"tasks/pushNotificationConfig/list" => Some("ListTaskPushNotificationConfigs"),
		"tasks/pushNotificationConfig/delete" => Some("DeleteTaskPushNotificationConfig"),
		"agent/getAuthenticatedExtendedCard" => Some("GetExtendedAgentCard"),
		_ => None,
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

/// https://github.com/open-telemetry/semantic-conventions/blob/v1.45.0/docs/rpc/grpc.md#server
pub(crate) fn grpc_server_error(code: tonic::Code) -> bool {
	use tonic::Code;
	matches!(
		code,
		Code::Unknown
			| Code::DeadlineExceeded
			| Code::Unimplemented
			| Code::Internal
			| Code::Unavailable
			| Code::DataLoss
	)
}

/// https://github.com/open-telemetry/semantic-conventions-genai/blob/v0.1.0/model/mcp/common.yaml
/// (`mcp.server.status.attributes`)
pub(crate) fn mcp_server_error(code: i32) -> bool {
	!matches!(code, -32700 | -32600 | -32601 | -32602 | -32002)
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

	fn apply(
		names: OtelAttributeNames,
		attributes: &[(&'static str, Option<ValueBag<'static>>)],
	) -> Vec<(&'static str, Option<String>)> {
		let mut attributes = attributes.to_vec();
		apply_otel_attributes(names, &mut attributes);
		attributes
			.iter()
			.map(|(k, v)| (*k, v.as_ref().map(ToString::to_string)))
			.collect()
	}

	#[test]
	fn converts_http_values() {
		assert_eq!(http_attribute("src.addr"), "client.address");
		assert_eq!(http_attribute("http.method"), "http.request.method");
		assert_eq!(http_attribute("http.host"), "server.address");
		assert_eq!(http_attribute("http.path"), "url.path");
		assert_eq!(http_attribute("http.version"), "network.protocol.version");
		assert_eq!(http_attribute("http.status"), "http.response.status_code");
		assert_eq!(http_attribute("custom"), "custom");

		assert_eq!(protocol_version(&Version::HTTP_09), Some("0.9"));
		assert_eq!(protocol_version(&Version::HTTP_10), Some("1.0"));
		assert_eq!(protocol_version(&Version::HTTP_11), Some("1.1"));
		assert_eq!(protocol_version(&Version::HTTP_2), Some("2"));
		assert_eq!(protocol_version(&Version::HTTP_3), Some("3"));
		assert_eq!(path_and_query("/get?q=otel"), ("/get", Some("q=otel")));
	}

	#[test]
	fn maps_legacy_and_latest_names() {
		assert_eq!(latest_attribute("tls.sni"), Some("server.address"));
		assert_eq!(latest_attribute("grpc.status"), Some("rpc.status_code"));
		assert_eq!(latest_attribute("route_rule"), Some("agw.route_rule"));
		assert_eq!(latest_attribute("retry.attempt"), Some("agw.retry.attempt"));
		assert_eq!(latest_attribute("error"), Some(attribute::AGW_ERROR));
		assert_eq!(latest_attribute("request.id"), Some("agw.request.id"));
		assert_eq!(latest_attribute("trace.id"), Some(attribute::AGW_TRACE_ID));
		assert_eq!(latest_attribute("span.id"), Some(attribute::AGW_SPAN_ID));
		assert_eq!(latest_attribute("duration"), Some(attribute::AGW_DURATION));
		assert_eq!(latest_attribute("http.method"), None);
		assert_eq!(latest_attribute("a2a.task.state"), None);

		assert_eq!(legacy_attributes("agw.jwt.sub"), ["jwt.sub"]);
		assert_eq!(
			legacy_attributes("rpc.status_code"),
			["grpc.status", "mcp.error.code"]
		);
		for (legacy, latest) in [
			(
				"gen_ai.usage.reasoning_tokens",
				"gen_ai.usage.reasoning.output_tokens",
			),
			(
				"gen_ai.usage.output_image_tokens",
				"gen_ai.usage.image.output_tokens",
			),
			(
				"gen_ai.usage.input_audio_tokens",
				"gen_ai.usage.audio.input_tokens",
			),
			(
				"gen_ai.usage.output_audio_tokens",
				"gen_ai.usage.audio.output_tokens",
			),
			("gen_ai.usage.audio_seconds", "agw.ai.usage.audio_seconds"),
			("a2a.method", "a2a.method.name"),
			("a2a.context.id", "gen_ai.conversation.id"),
		] {
			assert_eq!(latest_attribute(legacy), Some(latest));
			assert_eq!(legacy_attributes(latest), [legacy]);
		}
		assert!(legacy_attributes("server.address").is_empty());
		assert!(legacy_attributes("route").is_empty());
	}

	#[test]
	fn applies_attribute_names() {
		let attributes = [
			("src.addr", Some(ValueBag::from("127.0.0.1:1234"))),
			("route", Some(ValueBag::from("default/route"))),
			("grpc.status", Some(ValueBag::from(4_u8))),
			("jwt.sub", None),
		];
		assert_eq!(
			apply(OtelAttributeNames::Legacy, &attributes),
			[
				("src.addr", Some("127.0.0.1:1234".into())),
				("route", Some("default/route".into())),
				("grpc.status", Some("4".into())),
				("jwt.sub", None),
			]
		);
		assert_eq!(
			apply(OtelAttributeNames::Latest, &attributes),
			[
				("src.addr", Some("127.0.0.1:1234".into())),
				("agw.route", Some("default/route".into())),
				("rpc.status_code", Some("DEADLINE_EXCEEDED".into())),
				("agw.jwt.sub", None),
				("rpc.system.name", Some("grpc".into())),
			]
		);
		assert_eq!(
			apply(OtelAttributeNames::Duplicate, &attributes),
			[
				("src.addr", Some("127.0.0.1:1234".into())),
				("route", Some("default/route".into())),
				("grpc.status", Some("4".into())),
				("jwt.sub", None),
				("agw.route", Some("default/route".into())),
				("rpc.status_code", Some("DEADLINE_EXCEEDED".into())),
				("rpc.system.name", Some("grpc".into())),
			]
		);
	}

	#[test]
	fn converts_a2a_method_names() {
		for (v0_3, v1_0) in [
			("message/send", "SendMessage"),
			("message/stream", "SendStreamingMessage"),
			("tasks/get", "GetTask"),
			("tasks/list", "ListTasks"),
			("tasks/cancel", "CancelTask"),
			("tasks/resubscribe", "SubscribeToTask"),
			(
				"tasks/pushNotificationConfig/set",
				"CreateTaskPushNotificationConfig",
			),
			(
				"tasks/pushNotificationConfig/get",
				"GetTaskPushNotificationConfig",
			),
			(
				"tasks/pushNotificationConfig/list",
				"ListTaskPushNotificationConfigs",
			),
			(
				"tasks/pushNotificationConfig/delete",
				"DeleteTaskPushNotificationConfig",
			),
			("agent/getAuthenticatedExtendedCard", "GetExtendedAgentCard"),
		] {
			for method in [v0_3, v1_0] {
				assert_eq!(
					apply(
						OtelAttributeNames::Latest,
						&[("a2a.method", Some(ValueBag::from(method)))]
					),
					[("a2a.method.name", Some(v1_0.to_string()))]
				);
			}
		}
		for custom in ["tasks/send", "unknown"] {
			assert_eq!(
				apply(
					OtelAttributeNames::Latest,
					&[("a2a.method", Some(ValueBag::from(custom)))]
				),
				[("a2a.method.name", Some(custom.to_string()))]
			);
		}
		assert_eq!(
			apply(
				OtelAttributeNames::Duplicate,
				&[("a2a.method", Some(ValueBag::from("message/send")))]
			),
			[
				("a2a.method", Some("message/send".into())),
				("a2a.method.name", Some("SendMessage".into())),
			]
		);
	}

	#[test]
	fn converts_unknown_grpc_status() {
		assert_eq!(
			apply(
				OtelAttributeNames::Latest,
				&[("grpc.status", Some(ValueBag::from(99_u8)))]
			),
			[
				("rpc.status_code", Some("UNKNOWN".into())),
				("rpc.system.name", Some("grpc".into()))
			]
		);
	}
}
