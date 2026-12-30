use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;

use ::http::header::{HeaderName, HeaderValue};
use agent_core::version::BuildInfo;
use base64::Engine;
use headers::HeaderMapExt;
use http::Method;
use http::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, HOST, TRANSFER_ENCODING};
use once_cell::sync::Lazy;
use openapiv3::{OpenAPI, Parameter, ReferenceOr, RequestBody};
use percent_encoding::{AsciiSet, utf8_percent_encode};
use regex::Regex;
use rmcp::model::{
	CallToolResult, ClientRequest, ContentBlock, JsonObject, JsonRpcRequest, ResourceContents, Tool,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::client::ResolvedDestination;
use crate::http::sessionpersistence;
use crate::mcp::mergestream;
use crate::mcp::mergestream::Messages;
use crate::mcp::upstream::{IncomingRequestContext, UpstreamError};

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct UpstreamOpenAPICall {
	pub method: String, /* TODO: Switch to Method, but will require getting rid of Serialize/Deserialize */
	pub path: String,
	pub allowed_headers: HashSet<String>,
	#[serde(default)]
	pub content_type: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
	#[error("missing components")]
	MissingComponents,
	#[error("missing reference")]
	MissingReference(String),
	#[error("unsupported reference: {0}")]
	UnsupportedReference(String),
	#[error("information required: {0}")]
	InformationRequired(String),
	#[error("serde error: {0}")]
	SerdeError(#[from] serde_json::Error),
	#[error("io error: {0}")]
	IoError(#[from] std::io::Error),
	#[error("Invalid URL: {0}")]
	InvalidUrl(#[from] url::ParseError),
}

#[derive(Debug, thiserror::Error)]
enum PathParamError {
	#[error("path parameter '{0}' is missing")]
	Missing(String),
	#[error("path parameter '{0}' must be a string or number")]
	UnsupportedType(String),
	#[error("path parameter '{0}' must not be empty or contain a dot segment")]
	UnsafeSegment(String),
}

pub(crate) fn get_server_prefix(server: &OpenAPI) -> Result<String, ParseError> {
	match server.servers.len() {
		0 => Ok("".to_string()),
		1 => {
			let raw = &server.servers[0].url;

			let extract_path = |after_scheme: &str| -> String {
				if let Some(path_idx) = after_scheme.find('/') {
					let path = &after_scheme[path_idx..];
					let path = path.split('?').next().unwrap_or(path);
					let path = path.split('#').next().unwrap_or(path);
					let path = path.trim_end_matches('/');
					if path.is_empty() || path == "/" {
						"".to_string()
					} else {
						path.to_string()
					}
				} else {
					"".to_string()
				}
			};

			if let Some(idx) = raw.find("://") {
				Ok(extract_path(&raw[idx + 3..]))
			} else if let Some(stripped) = raw.strip_prefix("//") {
				Ok(extract_path(stripped))
			} else {
				// Not an absolute URL -- treat as a relative path prefix (existing behavior)
				if let Ok(parsed) = url::Url::parse(raw) {
					let path = parsed.path().trim_end_matches('/').to_string();
					if path.is_empty() || path == "/" {
						Ok("".to_string())
					} else {
						Ok(path)
					}
				} else {
					Ok(raw.clone())
				}
			}
		},
		_ => Err(ParseError::UnsupportedReference(format!(
			"multiple servers are not supported: {:?}",
			server.servers
		))),
	}
}

const COMPONENT_SCHEMA_PREFIX: &str = "#/components/schemas/";
const JSON_SCHEMA_DEFS_PREFIX: &str = "#/$defs/";

fn visit_component_schema_refs(
	value: &mut Value,
	refs: &mut BTreeSet<String>,
) -> Result<(), ParseError> {
	match value {
		Value::Object(object) => {
			if let Some(Value::String(reference)) = object.get_mut("$ref") {
				if let Some(name) = reference.strip_prefix(COMPONENT_SCHEMA_PREFIX) {
					refs.insert(name.to_string());
					*reference = format!("{JSON_SCHEMA_DEFS_PREFIX}{name}");
				} else if reference.starts_with("#/components/") {
					return Err(ParseError::UnsupportedReference(reference.clone()));
				}
			}
			for value in object.values_mut() {
				visit_component_schema_refs(value, refs)?;
			}
		},
		Value::Array(array) => {
			for value in array {
				visit_component_schema_refs(value, refs)?;
			}
		},
		_ => {},
	}
	Ok(())
}

fn bundle_component_schema_refs(value: &mut Value, doc: &OpenAPI) -> Result<(), ParseError> {
	let mut referenced = BTreeSet::new();
	visit_component_schema_refs(value, &mut referenced)?;
	if referenced.is_empty() {
		return Ok(());
	}

	let components = doc
		.components
		.as_ref()
		.ok_or(ParseError::MissingComponents)?;
	let mut pending: VecDeque<_> = referenced.into_iter().collect();
	let mut defs = JsonObject::new();

	while let Some(name) = pending.pop_front() {
		if defs.contains_key(&name) {
			continue;
		}
		let schema = components
			.schemas
			.get(&name)
			.ok_or_else(|| ParseError::MissingReference(name.clone()))?;
		let mut schema = serde_json::to_value(schema).map_err(ParseError::SerdeError)?;
		let mut referenced = BTreeSet::new();
		visit_component_schema_refs(&mut schema, &mut referenced)?;
		pending.extend(referenced);
		defs.insert(name, schema);
	}

	value
		.as_object_mut()
		.ok_or_else(|| ParseError::UnsupportedReference("final schema is not an object".to_string()))?
		.insert("$defs".to_string(), Value::Object(defs));
	Ok(())
}

fn resolve_parameter<'a>(
	reference: &'a ReferenceOr<Parameter>,
	doc: &'a OpenAPI,
) -> Result<&'a Parameter, ParseError> {
	match reference {
		ReferenceOr::Reference { reference } => {
			let reference = reference
				.strip_prefix("#/components/parameters/")
				.ok_or(ParseError::MissingReference(reference.to_string()))?;
			let components: &openapiv3::Components = doc
				.components
				.as_ref()
				.ok_or(ParseError::MissingComponents)?;
			let parameter = components
				.parameters
				.get(reference)
				.ok_or(ParseError::MissingReference(reference.to_string()))?;
			resolve_parameter(parameter, doc)
		},
		ReferenceOr::Item(parameter) => Ok(parameter),
	}
}

fn resolve_request_body<'a>(
	reference: &'a ReferenceOr<RequestBody>,
	doc: &'a OpenAPI,
) -> Result<&'a RequestBody, ParseError> {
	match reference {
		ReferenceOr::Reference { reference } => {
			let reference = reference
				.strip_prefix("#/components/requestBodies/")
				.ok_or(ParseError::MissingReference(reference.to_string()))?;
			let components: &openapiv3::Components = doc
				.components
				.as_ref()
				.ok_or(ParseError::MissingComponents)?;
			let request_body = components
				.request_bodies
				.get(reference)
				.ok_or(ParseError::MissingReference(reference.to_string()))?;
			resolve_request_body(request_body, doc)
		},
		ReferenceOr::Item(request_body) => Ok(request_body),
	}
}

fn parameter_type(parameter: &Parameter) -> Result<ParameterType, ParseError> {
	match parameter {
		Parameter::Header { .. } => Ok(ParameterType::Header),
		Parameter::Query { .. } => Ok(ParameterType::Query),
		Parameter::Path { .. } => Ok(ParameterType::Path),
		_ => Err(ParseError::UnsupportedReference(
			"parameter type COOKIE is not supported".to_string(),
		)),
	}
}

fn parameter_merge_name(parameter: &Parameter) -> String {
	let name = &parameter.parameter_data_ref().name;
	match parameter {
		Parameter::Header { .. } => name.to_ascii_lowercase(),
		_ => name.clone(),
	}
}

/// We need to rework this and I don't want to forget.
///
/// We need to be able to handle data which can end up in multiple destinations:
/// 1. Headers
/// 2. Body
/// 3. Query Params
/// 4. Templated Path Params
///
/// To support this we should create a nested JSON schema which has each of them.
/// That way the client code can properly separate the objects passed by the client.
pub(crate) fn parse_openapi_schema(
	open_api: &OpenAPI,
) -> Result<Vec<(Tool, UpstreamOpenAPICall)>, ParseError> {
	let tool_defs: Result<Vec<_>, _> = open_api
		.paths
		.iter()
		.map(
			|(path, path_info)| -> Result<Vec<(Tool, UpstreamOpenAPICall)>, ParseError> {
				let item = path_info
					.as_item()
					.ok_or(ParseError::UnsupportedReference(path.to_string()))?;
				let items: Result<Vec<_>, _> = item
					.iter()
					.map(
						|(method, op)| -> Result<(Tool, UpstreamOpenAPICall), ParseError> {
							let name = op
								.operation_id
								.clone()
								.unwrap_or_else(|| derive_tool_name(method, path));

							// Build the schema
							let mut final_schema = JsonSchema {
								additional_properties: Some(false),
								..Default::default()
							};

							let mut request_content_type: Option<String> = None;
							let body: Option<(String, serde_json::Value, bool)> = match op.request_body.as_ref() {
								Some(body) => {
									let body = resolve_request_body(body, open_api)?;
									if let Some(media_type) = body.content.get("application/json").or_else(|| {
										body.content.iter().find_map(|(k, v)| {
											content_matches_media_type(k, "application/json").then_some(v)
										})
									}) {
										let schema_ref = media_type
											.schema
											.as_ref()
											.ok_or(ParseError::MissingReference("application/json".to_string()))?;
										let body_schema =
											serde_json::to_value(schema_ref).map_err(ParseError::SerdeError)?;
										Some((BODY_NAME.clone(), body_schema, body.required))
									} else if body.content.contains_key("application/octet-stream")
										|| body
											.content
											.keys()
											.any(|k| content_matches_media_type(k, "application/octet-stream"))
									{
										request_content_type = Some("application/octet-stream".to_string());
										let body_schema = json!({
											"type": "string",
											"format": "byte",
											"description": "Base64-encoded binary content"
										});
										Some((BODY_NAME.clone(), body_schema, body.required))
									} else {
										None
									}
								},
								None => None,
							};

							if let Some((name, schema, required)) = body {
								if required {
									final_schema.required.push(name.clone());
								}
								final_schema.properties.insert(name.clone(), schema.clone());
							}

							let mut parameters: Vec<&Parameter> = Vec::new();
							let mut parameter_indexes: HashMap<(String, ParameterType), usize> = HashMap::new();
							for parameter_ref in item.parameters.iter() {
								let parameter = resolve_parameter(parameter_ref, open_api)?;
								let Ok(param_type) = parameter_type(parameter) else {
									continue;
								};
								let key = (parameter_merge_name(parameter), param_type);
								match parameter_indexes.entry(key) {
									Entry::Occupied(e) => parameters[*e.get()] = parameter,
									Entry::Vacant(e) => {
										e.insert(parameters.len());
										parameters.push(parameter);
									},
								}
							}
							for parameter_ref in op.parameters.iter() {
								let parameter = resolve_parameter(parameter_ref, open_api)?;
								let key = (parameter_merge_name(parameter), parameter_type(parameter)?);
								match parameter_indexes.entry(key) {
									Entry::Occupied(e) => parameters[*e.get()] = parameter,
									Entry::Vacant(e) => {
										e.insert(parameters.len());
										parameters.push(parameter);
									},
								}
							}

							let mut param_schemas: HashMap<ParameterType, Vec<(String, JsonObject, bool)>> =
								HashMap::new();
							parameters
								.iter()
								.try_for_each(|parameter| -> Result<(), ParseError> {
									let (name, schema, required) = build_schema_property(parameter)?;
									param_schemas
										.entry(parameter_type(parameter)?)
										.or_insert_with(Vec::new)
										.push((name, schema, required));
									Ok(())
								})?;

							// Extract allowed header names before consuming param_schemas
							let allowed_headers: HashSet<String> = param_schemas
								.get(&ParameterType::Header)
								.map(|headers| headers.iter().map(|(name, _, _)| name.clone()).collect())
								.unwrap_or_default();

							for (param_type, props) in param_schemas {
								let sub_schema = JsonSchema {
									required: props
										.iter()
										.flat_map(|(name, _, req)| if *req { Some(name.clone()) } else { None })
										.collect(),
									properties: props
										.iter()
										.map(|(name, s, _)| (name.clone(), json!(s)))
										.collect(),
									..Default::default()
								};

								if !sub_schema.required.is_empty() {
									final_schema.required.push(param_type.to_string());
								}
								final_schema
									.properties
									.insert(param_type.to_string(), json!(sub_schema));
							}

							let mut final_json =
								serde_json::to_value(final_schema).map_err(ParseError::SerdeError)?;
							bundle_component_schema_refs(&mut final_json, open_api)?;
							let final_json = final_json
								.as_object()
								.ok_or(ParseError::UnsupportedReference(
									"final schema is not an object".to_string(),
								))?
								.clone();
							let mut tool = Tool::new_with_raw(
								Cow::Owned(name.clone()),
								Some(Cow::Owned(
									op.description
										.as_ref()
										.unwrap_or_else(|| op.summary.as_ref().unwrap_or(&name))
										.to_string(),
								)),
								Arc::new(final_json),
							);
							if let Some(summary) = op.summary.as_ref().filter(|s| !s.is_empty()) {
								let end = std::cmp::min(64, summary.len());
								tool = tool.with_title(summary[..summary.floor_char_boundary(end)].to_string());
							}
							let upstream = UpstreamOpenAPICall {
								// method: Method::from_bytes(method.as_ref()).expect("todo"),
								method: method.to_string(),
								path: path.clone(),
								allowed_headers,
								content_type: request_content_type,
							};
							Ok((tool, upstream))
						},
					)
					.collect();
				// Rust has a hard time with this...
				let items = items?;
				Ok(items)
			},
		)
		.collect();

	match tool_defs {
		Ok(tool_defs) => Ok(tool_defs.into_iter().flatten().collect()),
		Err(e) => Err(e),
	}
}

/// Tool name for an operation without an `operationId`: the method followed by
/// each path segment with its first letter uppercased, e.g.
/// `GET /v1/products/{productId}` becomes `getV1ProductsProductId`.
fn derive_tool_name(method: &str, path: &str) -> String {
	let mut name = method.to_ascii_lowercase();
	for seg in path.split('/') {
		let mut chars = seg.chars().filter(|c| !matches!(c, '{' | '}'));
		if let Some(first) = chars.next() {
			name.extend(first.to_uppercase());
			name.extend(chars);
		}
	}
	name
		.chars()
		.map(|c| match c {
			'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
			_ => '_',
		})
		.take(128)
		.collect()
}

// Used to index the parameter types for the schema
lazy_static::lazy_static! {
	pub static ref BODY_NAME: String = "body".to_string();
	pub static ref HEADER_NAME: String = "header".to_string();
	pub static ref QUERY_NAME: String = "query".to_string();
	pub static ref PATH_NAME: String = "path".to_string();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ParameterType {
	Header,
	Query,
	Path,
}

impl std::fmt::Display for ParameterType {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"{}",
			match self {
				ParameterType::Header => "header",
				ParameterType::Query => "query",
				ParameterType::Path => "path",
			}
		)
	}
}

fn build_schema_property(item: &Parameter) -> Result<(String, JsonObject, bool), ParseError> {
	let p = item.parameter_data_ref();
	let mut schema = match &p.format {
		openapiv3::ParameterSchemaOrContent::Schema(reference) => serde_json::to_value(reference)
			.map_err(ParseError::SerdeError)?
			.as_object()
			.ok_or(ParseError::UnsupportedReference(format!(
				"parameter {} is not an object",
				p.name
			)))?
			.clone(),
		openapiv3::ParameterSchemaOrContent::Content(content) => {
			return Err(ParseError::UnsupportedReference(format!(
				"content is not supported for parameters: {content:?}"
			)));
		},
	};

	if let Some(desc) = &p.description {
		schema.insert("description".to_string(), json!(desc));
	}

	// OpenAPI requires path parameters to set `required: true`; openapiv3 tolerates the field
	// being omitted and defaults it to false, so enforce the specification here
	let required = matches!(item, Parameter::Path { .. }) || p.required;
	Ok((p.name.clone(), schema, required))
}

#[derive(Debug, Serialize, Deserialize)]
struct JsonSchema {
	required: Vec<String>,
	properties: JsonObject,
	r#type: String,
	#[serde(
		rename = "additionalProperties",
		skip_serializing_if = "Option::is_none"
	)]
	additional_properties: Option<bool>,
}

impl Default for JsonSchema {
	fn default() -> Self {
		Self {
			required: vec![],
			properties: JsonObject::new(),
			r#type: "object".to_string(),
			additional_properties: None,
		}
	}
}

fn content_matches_media_type(content_type: &str, expected: &str) -> bool {
	content_type
		.split(';')
		.next()
		.is_some_and(|essence| essence.trim().eq_ignore_ascii_case(expected))
}

fn tool_input_error(message: impl Into<String>) -> CallToolResult {
	CallToolResult::error(vec![ContentBlock::text(message.into())])
}

fn validate_tool_arguments(
	tool_name: &str,
	input_schema: &JsonObject,
	args: &JsonObject,
) -> Result<(), String> {
	let allowed_properties = input_schema.get("properties").and_then(Value::as_object);

	let mut unexpected: Vec<&str> = allowed_properties
		.map(|props| {
			args
				.keys()
				.filter(|key| !props.contains_key(key.as_str()))
				.map(String::as_str)
				.collect()
		})
		.unwrap_or_default();
	unexpected.sort_unstable();

	let body_required = input_schema
		.get("required")
		.and_then(Value::as_array)
		.is_some_and(|required| {
			required
				.iter()
				.any(|v| v.as_str() == Some(BODY_NAME.as_str()))
		});

	if body_required && !args.contains_key(BODY_NAME.as_str()) {
		if unexpected.is_empty() {
			return Err(format!(
				"missing required argument '{}' for tool '{tool_name}'",
				*BODY_NAME
			));
		}
		return Err(format!(
			"missing required argument '{}' for tool '{tool_name}'; unexpected top-level {}: {} (pass request body fields under '{}')",
			*BODY_NAME,
			if unexpected.len() == 1 {
				"argument"
			} else {
				"arguments"
			},
			unexpected.join(", "),
			*BODY_NAME,
		));
	}

	if !unexpected.is_empty() {
		let mut allowed: Vec<&str> = allowed_properties
			.map(|props| props.keys().map(String::as_str).collect())
			.unwrap_or_default();
		allowed.sort_unstable();
		let detail = if allowed.is_empty() {
			"tool accepts no arguments".to_string()
		} else {
			format!("expected top-level arguments under: {}", allowed.join(", "))
		};
		return Err(format!(
			"unexpected top-level {} for tool '{tool_name}': {} ({detail})",
			if unexpected.len() == 1 {
				"argument"
			} else {
				"arguments"
			},
			unexpected.join(", "),
		));
	}

	Ok(())
}

fn extract_object_section<'a>(
	tool_name: &str,
	args: &'a JsonObject,
	section: &str,
) -> Result<Option<&'a JsonObject>, String> {
	match args.get(section) {
		None => Ok(None),
		Some(Value::Object(map)) => Ok(Some(map)),
		Some(_) => Err(format!(
			"argument '{section}' for tool '{tool_name}' must be an object"
		)),
	}
}

/// Regex to match path template parameters like `{param_name}`.
static PATH_PARAM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\{[^}]+\}").unwrap());

/// Characters that are safe in path segments (RFC 3986 unreserved characters).
/// All other characters will be percent-encoded to prevent path traversal/injection.
const PATH_SEGMENT_SAFE: &AsciiSet = &percent_encoding::NON_ALPHANUMERIC
	.remove(b'-')
	.remove(b'.')
	.remove(b'_')
	.remove(b'~');

fn substitute_path_params(
	template: &str,
	params: &serde_json::Map<String, Value>,
) -> Result<String, PathParamError> {
	let mut path = String::with_capacity(template.len());
	let mut last_end = 0;
	for placeholder in PATH_PARAM_RE.find_iter(template) {
		path.push_str(&template[last_end..placeholder.start()]);
		let matched = placeholder.as_str();
		// The regex guarantees ASCII braces at both ends
		let param = &matched[1..matched.len() - 1];
		match params.get(param) {
			Some(Value::Number(value)) => path.push_str(&value.to_string()),
			// `.` is unreserved so percent-encoding leaves dot segments intact; reject them per
			// decoded segment so upstreams that resolve `%2F` before the path still cannot traverse
			Some(Value::String(value))
				if value
					.split(['/', '\\'])
					.any(|segment| matches!(segment, "" | "." | "..")) =>
			{
				return Err(PathParamError::UnsafeSegment(param.to_string()));
			},
			Some(Value::String(value)) => path.extend(utf8_percent_encode(value, PATH_SEGMENT_SAFE)),
			Some(_) => return Err(PathParamError::UnsupportedType(param.to_string())),
			None => return Err(PathParamError::Missing(param.to_string())),
		}
		last_end = placeholder.end();
	}
	path.push_str(&template[last_end..]);

	Ok(path)
}

/// Normalizes URL path construction to avoid double slashes
/// Ensures exactly one slash between prefix and path components
fn normalize_url_path(prefix: &str, path: &str) -> String {
	let prefix = prefix.trim_end_matches('/');
	let path = if path.starts_with('/') {
		path
	} else {
		// If path doesn't start with '/', add one
		&format!("/{path}")
	};

	if prefix.is_empty() {
		path.to_string()
	} else {
		format!("{prefix}{path}")
	}
}

fn encode_query_value(value: &str) -> Cow<'_, str> {
	Cow::from(utf8_percent_encode(
		value,
		percent_encoding::NON_ALPHANUMERIC,
	))
}

#[derive(Debug)]
pub struct Handler {
	pub prefix: String,
	pub http_client: super::McpHttpClient,
	pub tools: OpenAPITools,
}

pub(crate) type OpenAPITools = Arc<[(Tool, UpstreamOpenAPICall)]>;

/// Media types whose body may be JSON or human-readable text and should be parsed as such.
fn is_text_like(m: &headers::Mime) -> bool {
	// The suffix carries the format for types like application/ld+json, otherwise the subtype does.
	let format = m.suffix().unwrap_or(m.subtype());
	m.type_() == "text"
		|| matches!(format.as_str(), "json" | "xml" | "yaml")
		|| matches!(
			m.subtype().as_str(),
			"javascript" | "x-www-form-urlencoded" | "x-ndjson"
		)
}

/// Bytes that can be shown to a model without loss: valid UTF-8 and no NUL, which text formats never contain.
fn looks_like_text(b: &[u8]) -> bool {
	!b.contains(&0) && std::str::from_utf8(b).is_ok()
}

impl Handler {
	pub fn new(http_client: super::McpHttpClient, tools: OpenAPITools, prefix: String) -> Self {
		Self {
			prefix,
			http_client,
			tools,
		}
	}

	/// Shares `prev`'s pinned endpoint.
	pub fn adopt(&mut self, prev: &Handler) {
		self.http_client.adopt(&prev.http_client);
	}

	pub fn get_session_state(&self) -> sessionpersistence::MCPSession {
		sessionpersistence::MCPSession {
			target_name: Some(self.http_client.target_name().to_string()),
			session: None,
			backend: self.http_client.pinned_backend(),
		}
	}

	pub fn set_session_id(&self, _: Option<&str>, pinned: Option<SocketAddr>) {
		if let Some(pinned) = pinned {
			self.http_client.pin_backend(ResolvedDestination(pinned));
		}
	}

	pub async fn send_message(
		&self,
		request: JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
	) -> Result<mergestream::Messages, UpstreamError> {
		use rmcp::model::*;
		let method = request.request.method();
		let id = request.id;
		let res = match request.request {
			ClientRequest::InitializeRequest(r) => {
				let requested = r.params.protocol_version;
				let negotiated =
					if ProtocolVersion::KNOWN_VERSIONS.contains(&requested) && requested.has_initialize() {
						requested
					} else {
						ProtocolVersion::LATEST_WITH_INITIALIZE
					};
				Messages::from_result(
					id,
					ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
						.with_protocol_version(negotiated),
				)
			},
			ClientRequest::GetPromptRequest(_) => Messages::from_result(id, GetPromptResult::new(vec![])),
			ClientRequest::ListPromptsRequest(_) => Messages::from_result(
				id,
				ListPromptsResult {
					..Default::default()
				},
			),
			ClientRequest::ListResourcesRequest(_) => Messages::from_result(
				id,
				ListResourcesResult {
					..Default::default()
				},
			),
			ClientRequest::ListResourceTemplatesRequest(_) => Messages::from_result(
				id,
				ListResourceTemplatesResult {
					..Default::default()
				},
			),
			ClientRequest::DiscoverRequest(_) => Messages::from_result(
				id,
				DiscoverResult::new(
					ProtocolVersion::KNOWN_VERSIONS.to_vec(),
					ServerCapabilities::builder().enable_tools().build(),
				)
				.with_server_info(Implementation::new(
					"agentgateway",
					BuildInfo::new().version.to_string(),
				)),
			),
			ClientRequest::GetTaskRequest(r) => {
				return Err(UpstreamError::InvalidRequest(format!(
					"unknown task {}",
					r.params.task_id
				)));
			},
			ClientRequest::UpdateTaskRequest(r) => {
				return Err(UpstreamError::InvalidRequest(format!(
					"unknown task {}",
					r.params.task_id
				)));
			},
			ClientRequest::CancelTaskRequest(r) => {
				return Err(UpstreamError::InvalidRequest(format!(
					"unknown task {}",
					r.params.task_id
				)));
			},
			ClientRequest::ReadResourceRequest(_) => {
				Messages::from_result(id, ReadResourceResult::new(vec![]))
			},
			ClientRequest::PingRequest(_) => Messages::from_result(id, ServerResult::empty(())),
			ClientRequest::SubscriptionsListenRequest(_) => {
				Messages::from(ServerJsonRpcMessage::notification(
					ServerNotification::SubscriptionsAcknowledgedNotification(
						SubscriptionsAcknowledgedNotification::new(
							SubscriptionsAcknowledgedNotificationParams::new(SubscriptionFilter::new()),
						),
					),
				))
				.then_pending()
			},
			ClientRequest::CustomRequest(_)
			| ClientRequest::SetLevelRequest(_)
			| ClientRequest::SubscribeRequest(_)
			| ClientRequest::UnsubscribeRequest(_) => Messages::empty(),
			ClientRequest::CompleteRequest(_) => {
				return Err(UpstreamError::InvalidMethod(method.to_string()));
			},
			ClientRequest::CallToolRequest(ctr) => {
				let res = self
					.call_tool(ctr.params.name.as_ref(), ctr.params.arguments, ctx)
					.await?;
				Messages::from_result(id, res)
			},
			ClientRequest::ListToolsRequest(_) => Messages::from_result(
				id,
				ListToolsResult {
					tools: self.tools(),
					..Default::default()
				},
			),
			_ => return Err(UpstreamError::InvalidMethod(method.to_string())),
		};
		Ok(res)
	}

	/// We need to use the parse the schema to get the correct args.
	/// They are in the json schema under the "properties" key.
	/// Body is under the "body" key.
	/// Headers are under the "header" key.
	/// Query params are under the "query" key.
	/// Path params are under the "path" key.
	///
	/// Query params need to be added to the url as query params.
	/// Headers need to be added to the request headers.
	/// Body needs to be added to the request body.
	/// Path params need to be added to the template params in the path.
	pub async fn call_tool(
		&self,
		name: &str,
		args: Option<JsonObject>,
		ctx: &IncomingRequestContext,
	) -> Result<CallToolResult, UpstreamError> {
		let (tool, info) = self
			.tools
			.iter()
			.find(|(t, _info)| t.name == name)
			.ok_or_else(|| anyhow::anyhow!("tool {} not found", name))?;

		let args = args.unwrap_or_default();
		if let Err(msg) = validate_tool_arguments(name, &tool.input_schema, &args) {
			return Ok(tool_input_error(msg));
		}

		// --- Parameter Extraction ---
		let empty_object = JsonObject::new();
		let path_params = match extract_object_section(name, &args, &PATH_NAME) {
			Ok(section) => section.unwrap_or(&empty_object),
			Err(msg) => return Ok(tool_input_error(msg)),
		};
		let query_params = match extract_object_section(name, &args, &QUERY_NAME) {
			Ok(section) => section.unwrap_or(&empty_object),
			Err(msg) => return Ok(tool_input_error(msg)),
		};
		let header_params = match extract_object_section(name, &args, &HEADER_NAME) {
			Ok(section) => section.unwrap_or(&empty_object),
			Err(msg) => return Ok(tool_input_error(msg)),
		};
		let body_value = args.get(&*BODY_NAME);

		// --- URL Construction ---
		// Substitute path parameters into the path template in a single pass
		let path = substitute_path_params(&info.path, path_params)
			.map_err(|error| UpstreamError::InvalidRequest(error.to_string()))?;

		// Use normalize_url_path to avoid double slashes
		let normalized_path = normalize_url_path(&self.prefix, &path);
		let base_url = format!(
			"{}://{}{}",
			"http",
			self.http_client.backend().hostport(),
			normalized_path
		);

		// --- Request Building ---
		let method = Method::from_bytes(info.method.to_uppercase().as_bytes()).map_err(|e| {
			anyhow::anyhow!(
				"Invalid HTTP method '{}' for tool '{}': {}",
				info.method,
				name,
				e
			)
		})?;

		// Build query string
		let query_string = if query_params.is_empty() {
			String::new()
		} else {
			let format_pair = |param_name: &str, key: &str, v: &Value| -> Option<String> {
				match v {
					Value::Null => None,
					Value::Bool(b) => Some(format!("{key}={b}")),
					Value::Number(n) => Some(format!("{key}={n}")),
					Value::String(s) => Some(format!("{key}={}", encode_query_value(s))),
					_ => {
						warn!(
							"Query parameter '{}' for tool '{}' unsupported (value: {:?}), skipping",
							param_name, name, v
						);
						None
					},
				}
			};
			query_params
				.iter()
				.flat_map(|(k, v)| {
					let key = encode_query_value(k);
					match v {
						Value::Array(a) => a
							.iter()
							.filter_map(|v| format_pair(k, &key, v))
							.collect::<Vec<_>>(),
						_ => format_pair(k, &key, v).into_iter().collect(),
					}
				})
				.fold(String::new(), |mut acc, pair| {
					acc.push(if acc.is_empty() { '?' } else { '&' });
					acc.push_str(&pair);
					acc
				})
		};

		let uri = format!("{base_url}{query_string}");

		let mut rb = http::Request::builder()
			.method(method)
			.uri(uri)
			.header(ACCEPT, HeaderValue::from_static("application/json"));

		// Build request body
		let body = if let Some(body_val) = body_value {
			match info.content_type.as_deref() {
				Some("application/octet-stream") => {
					rb = rb.header(
						CONTENT_TYPE,
						HeaderValue::from_static("application/octet-stream"),
					);
					let Some(s) = body_val.as_str() else {
						return Ok(tool_input_error(format!(
							"argument '{}' for tool '{name}' must be a base64-encoded string",
							*BODY_NAME
						)));
					};
					match base64::engine::general_purpose::STANDARD.decode(s) {
						Ok(bytes) => bytes,
						Err(e) => {
							return Ok(tool_input_error(format!(
								"argument '{}' for tool '{name}' is not valid base64: {e}",
								*BODY_NAME
							)));
						},
					}
				},
				_ => {
					rb = rb.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
					serde_json::to_vec(body_val).map_err(|e| UpstreamError::OpenAPIError(e.into()))?
				},
			}
		} else {
			Vec::new()
		};

		// Build the final request
		let mut request = rb
			.body(body.into())
			.map_err(|e| anyhow::anyhow!("Failed to build request: {}", e))?;

		ctx.apply(&mut request)?;

		// First header set wins including headers set by ctx.apply or the gateway
		for (key, value) in header_params {
			// Only allow headers defined in the OpenAPI schema
			if !info.allowed_headers.contains(key) {
				debug!(
					"Ignoring header '{}' for tool '{}' not defined in schema",
					key, name
				);
				continue;
			}

			if let Some(s_val) = value.as_str() {
				match (
					HeaderName::from_bytes(key.as_bytes()),
					HeaderValue::from_str(s_val),
				) {
					(Ok(header_name), Ok(header_value)) => {
						// Ingore if header is protected
						if header_name == CONTENT_LENGTH
							|| header_name == CONTENT_TYPE
							|| header_name == TRANSFER_ENCODING
							|| header_name == HOST
						{
							debug!("Ignoring protected header '{}' for tool '{}'", key, name);
							continue;
						}

						// Don't override existing headers
						if request.headers().contains_key(&header_name) {
							debug!("Ingoring header '{}' for tool '{}' already set", key, name);
							continue;
						}

						request.headers_mut().insert(header_name, header_value);
					},
					(Err(_), _) => warn!(
						"Invalid header name '{}' for tool '{}', skipping",
						key, name
					),
					(_, Err(_)) => warn!(
						"Invalid header value '{}' for header '{}' in tool '{}', skipping",
						s_val, key, name
					),
				}
			} else {
				warn!(
					"Header parameter '{}' for tool '{}' is not a string (value: {:?}), skipping",
					key, name, value
				);
			}
		}

		let response = self.http_client.call(request).await?;

		// Read response body
		let status = response.status();

		if !status.is_server_error() {
			let lim = crate::http::response_buffer_limit(&response);
			let content_encoding = response.headers().typed_get::<headers::ContentEncoding>();
			let content_type = response
				.headers()
				.typed_get::<headers::ContentType>()
				.map(headers::Mime::from);
			let body_bytes = crate::http::compression::to_bytes_with_decompression(
				response.into_body(),
				content_encoding.as_ref(),
				lim,
			)
			.await
			.map_err(|e| UpstreamError::OpenAPIError(e.into()))?
			.1;

			if body_bytes.is_empty() {
				let mut result = CallToolResult::success(vec![]);
				result.is_error = Some(status.is_client_error());
				return Ok(result);
			}
			let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
			// The bytes decide for anything not declared text-like so text formats missing from is_text_like still arrive as text.
			if !content_type.as_ref().is_some_and(is_text_like) && !looks_like_text(&body_bytes) {
				let data = encode(&body_bytes);
				let mime = content_type
					.as_ref()
					.map_or("application/octet-stream", |m| m.essence_str());
				let block = match content_type.as_ref().map(|m| m.type_().as_str()) {
					Some("image") => ContentBlock::image(data, mime),
					Some("audio") => ContentBlock::audio(data, mime),
					_ => ContentBlock::resource(
						ResourceContents::blob(data, format!("tool://{name}")).with_mime_type(mime),
					),
				};
				let mut result = CallToolResult::success(vec![block]);
				result.is_error = Some(status.is_client_error());
				return Ok(result);
			}

			// JSON is attempted first even for text types because some upstreams mislabel JSON bodies.
			// Per MCP spec https://modelcontextprotocol.io/specification/2025-06-18/server/tools#structured-content:
			//   "a tool that returns structured content SHOULD also return the serialized JSON in a TextContent block"
			// Note: This part of the spec is in flux, see https://github.com/modelcontextprotocol/modelcontextprotocol/issues/1624
			let mut result = match serde_json::from_slice::<serde_json::Value>(&body_bytes) {
				Ok(val @ (Value::Object(_) | Value::Null)) => CallToolResult::structured(val),
				Ok(data) => CallToolResult::structured(json!({ "data": data })),
				Err(_) => CallToolResult::success(vec![ContentBlock::text(String::from_utf8_lossy(
					&body_bytes,
				))]),
			};
			result.is_error = Some(status.is_client_error());
			Ok(result)
		} else {
			let lim = crate::http::response_buffer_limit(&response);
			let body = String::from_utf8(
				crate::http::read_body_with_limit(response.into_body(), lim)
					.await
					.map_err(|e| UpstreamError::OpenAPIError(e.into()))?
					.to_vec(),
			)
			.map_err(|e| UpstreamError::OpenAPIError(e.into()))?;
			Err(UpstreamError::OpenAPIError(anyhow::anyhow!(
				"Upstream API call for tool '{}' failed with status {}: {}",
				name,
				status,
				body
			)))
		}
	}

	pub fn tools(&self) -> Vec<Tool> {
		self.tools.iter().map(|(t, _)| t.clone()).collect()
	}
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
