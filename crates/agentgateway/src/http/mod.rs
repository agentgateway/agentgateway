pub mod filters;
pub mod health;
pub mod timeout;

pub mod budget;
pub mod buffer;
pub mod bufferbody;
pub mod concurrencylimit;
pub mod delay;
pub mod jwt;
pub mod localratelimit;
pub mod retry;
pub mod route;

pub mod apikey;
pub mod auth;
pub mod authorization;
pub mod backendtls;
pub mod basicauth;
pub mod compression;
pub mod csrf;
pub mod envoy_proto_common;
pub mod expiring_cache;
pub mod ext_authz;
pub mod ext_proc;
#[cfg(any(test, feature = "internal_benches"))]
#[path = "normalize_tests.rs"]
mod normalize_tests;
pub(crate) mod oauth;
pub mod oidc;
pub mod outlierdetection;
pub mod remoteratelimit;
pub mod require_authentication;
pub mod session;
pub mod sessionaffinity;
pub mod sessionpersistence;
pub mod substrate;
pub mod tests_common;
pub mod transformation_cel;

pub use agent_http::{
	Body, BodyContent, BodyInspection, BufferLimit, Error, PolicyResponse, RawBody, RecordedBody,
	RecordedBodyHandle, Request, RequestBodyExt, Response, ResponseBodyExt, SyncResponse,
	buffer_limit, merge_in_headers, read_body_with_limit, response_buffer_limit, x_headers,
};
pub use agent_policy_cors as cors;

pub(crate) fn mark_sensitive_headers(req: &mut Request, configured: &[HeaderName]) {
	for (name, value) in req.headers_mut() {
		if name == header::AUTHORIZATION
			|| name == header::PROXY_AUTHORIZATION
			|| configured.contains(name)
		{
			value.set_sensitive(true)
		}
	}
}

struct RequestCookie<'a> {
	raw: &'a [u8],
	name: &'a [u8],
	value: Option<&'a [u8]>,
}

fn iter_request_cookies(req: &Request) -> impl Iterator<Item = RequestCookie<'_>> {
	req
		.headers()
		.get_all(header::COOKIE)
		.into_iter()
		.flat_map(|value| value.as_bytes().split(|b| *b == b';'))
		.map(|raw| raw.trim_ascii())
		.filter(|raw| !raw.is_empty())
		.map(|raw| {
			let mut parts = raw.splitn(2, |b| *b == b'=');
			RequestCookie {
				raw,
				name: parts.next().unwrap().trim_ascii_end(),
				value: parts.next().map(<[u8]>::trim_ascii_start),
			}
		})
}

pub(crate) fn read_request_cookie<'a>(req: &'a Request, name: &str) -> Option<Cow<'a, str>> {
	iter_request_cookies(req)
		.filter(|cookie| cookie.name == name.as_bytes())
		.find_map(|cookie| std::str::from_utf8(cookie.value?).ok().map(Cow::Borrowed))
}

fn rewrite_request_cookies(
	req: &mut Request,
	remove: impl Fn(&[u8]) -> bool,
	replacement: Option<&str>,
) -> Result<(), header::InvalidHeaderValue> {
	let mut changed = replacement.is_some();
	let mut preserved = Vec::new();
	for cookie in iter_request_cookies(req) {
		if remove(cookie.name) {
			changed = true;
		} else {
			preserved.push(cookie.raw);
		}
	}
	if !changed {
		return Ok(());
	}
	if let Some(value) = replacement {
		preserved.push(value.as_bytes());
	}
	if preserved.is_empty() {
		req.headers_mut().remove(header::COOKIE);
	} else {
		let mut value = HeaderValue::from_bytes(&preserved.join(b"; ".as_slice()))?;
		value.set_sensitive(true);
		req.headers_mut().insert(header::COOKIE, value);
	}
	Ok(())
}

pub(crate) fn strip_reserved_request_cookies(req: &mut Request) {
	const PREFIX: &[u8] = oidc::RESERVED_COOKIE_PREFIX.as_bytes();
	static FINDER: LazyLock<memchr::memmem::Finder<'static>> =
		LazyLock::new(|| memchr::memmem::Finder::new(PREFIX));

	if req
		.headers()
		.get_all(header::COOKIE)
		.iter()
		.any(|v| FINDER.find(v.as_bytes()).is_some())
	{
		rewrite_request_cookies(req, |name| name.starts_with(PREFIX), None)
			.expect("re-joined cookie header is valid");
	}
}

pub fn version_str(v: &http::Version) -> &'static str {
	match *v {
		http::Version::HTTP_09 => "HTTP/0.9",
		http::Version::HTTP_10 => "HTTP/1.0",
		http::Version::HTTP_11 => "HTTP/1.1",
		http::Version::HTTP_2 => "HTTP/2",
		http::Version::HTTP_3 => "HTTP/3",
		_ => "unknown",
	}
}

/// A mutable handle that can represent either a request or a response
#[derive(Debug)]
pub enum RequestOrResponse<'a> {
	Request(&'a mut Request),
	Response(&'a mut Response),
}

impl<'a> From<&'a mut Request> for RequestOrResponse<'a> {
	fn from(req: &'a mut Request) -> Self {
		RequestOrResponse::Request(req)
	}
}

impl<'a> From<&'a mut Response> for RequestOrResponse<'a> {
	fn from(req: &'a mut Response) -> RequestOrResponse<'a> {
		RequestOrResponse::Response(req)
	}
}

impl RequestOrResponse<'_> {
	pub fn replace_body_bytes(&mut self, bytes: Bytes) {
		match self {
			Self::Request(req) => req.replace_body_bytes(bytes),
			Self::Response(resp) => resp.replace_body_bytes(bytes),
		}
	}

	pub fn headers(&mut self) -> &mut http::HeaderMap {
		match self {
			RequestOrResponse::Request(r) => r.headers_mut(),
			RequestOrResponse::Response(r) => r.headers_mut(),
		}
	}
	pub fn body(&mut self) -> &mut Body {
		match self {
			RequestOrResponse::Request(r) => r.body_mut(),
			RequestOrResponse::Response(r) => r.body_mut(),
		}
	}

	pub fn apply_header(
		&mut self,
		k: &HeaderOrPseudo,
		v: Option<HeaderOrPseudoValue>,
		action: HeaderMutationAction,
	) {
		match (k, v) {
			(HeaderOrPseudo::Header(k), Some(HeaderOrPseudoValue::Header(v))) => {
				// Normalize modification of host header to authority header.
				if k == header::HOST && matches!(self, RequestOrResponse::Request(_)) {
					let Some(value) = HeaderOrPseudoValue::from_raw(&HeaderOrPseudo::Authority, v.as_bytes())
					else {
						return;
					};
					self.headers().remove(header::HOST);
					self.apply_header(&HeaderOrPseudo::Authority, Some(value), action);
					return;
				}

				let exists = self.headers().contains_key(k);
				if !action.should_apply(exists) {
					return;
				}
				if action.should_append() {
					self.headers().append(k.clone(), v);
				} else {
					self.headers().insert(k.clone(), v);
				}
			},
			(HeaderOrPseudo::Header(k), None) => {
				// Need to sanitize it, so a failed execution cannot mean the user can set arbitrary headers.
				self.headers().remove(k);
			},
			(_, Some(HeaderOrPseudoValue::Method(v))) => {
				if let RequestOrResponse::Request(r) = self {
					*r.method_mut() = v;
				}
			},
			(_, Some(HeaderOrPseudoValue::Scheme(v))) => {
				if let RequestOrResponse::Request(r) = self {
					let _ = modify_req_uri(r, |uri| {
						uri.scheme = Some(v);
						Ok(())
					});
				}
			},
			(_, Some(HeaderOrPseudoValue::Authority(v))) => {
				if let RequestOrResponse::Request(r) = self {
					let _ = modify_req_uri(r, |uri| {
						uri.authority = Some(v);
						// http::Uri::from_parts requires scheme+authority+path together,
						// or authority alone with neither scheme nor path (the CONNECT
						// request-target shape). Only synthesize a scheme when a path is
						// also present -- i.e. when we're promoting an origin-form URI to
						// absolute-form. Unconditionally adding a scheme here used to make
						// Uri::from_parts reject any CONNECT (schemeless, pathless)
						// request's authority mutation with PathAndQueryMissing, silently
						// discarded by the `let _ =` above, so the mutation was a no-op.
						if uri.scheme.is_none() && uri.path_and_query.is_some() {
							// When authority is set, scheme must also be set
							// TODO: do the same for HeaderOrPseudo::Scheme
							uri.scheme = Some(Scheme::HTTP);
						}
						Ok(())
					});
				}
			},
			(_, Some(HeaderOrPseudoValue::Path(v))) => {
				if let RequestOrResponse::Request(r) = self {
					let _ = modify_req_uri(r, |uri| {
						uri.path_and_query = Some(v);
						Ok(())
					});
				}
			},
			(_, Some(HeaderOrPseudoValue::Status(v))) => {
				if let RequestOrResponse::Response(r) = self {
					*r.status_mut() = v;
				}
			},
			(_, None) => {
				// Invalid, do nothing
			},
			(_, _) => {
				unreachable!("invalid k/v pair")
			},
		}
	}
}

use std::borrow::Cow;
use std::fmt::{Debug, Formatter};
use std::str::FromStr;
use std::sync::LazyLock;

pub use ::http::uri::{Authority, Scheme};
pub use ::http::{
	HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header, status, uri,
};
use bytes::Bytes;
use cel::Value;
use http::uri::PathAndQuery;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tower_serve_static::private::mime;
use url::{Url, form_urlencoded};

use crate::cel::{BackendContext, DestinationContext, LLMContext, RequestTime, SourceContext};
use crate::client::PoolKey;
use crate::proxy::ProxyError;
use crate::transport::stream::TCPConnectionInfo;
use crate::types::agent::{HeaderValueMatch, PathMatch};
use crate::types::frontend::PathNormalization;

/// Represents either an HTTP header or an HTTP/2 pseudo-header
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HeaderOrPseudo {
	Header(HeaderName),
	Method,
	Scheme,
	Authority,
	Path,
	Status,
}

/// Represents a value for an HTTP header or an HTTP/2 pseudo-header
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HeaderOrPseudoValue {
	Header(HeaderValue),
	Method(Method),
	Scheme(Scheme),
	Authority(Authority),
	Path(PathAndQuery),
	Status(StatusCode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeaderMutationAction {
	AppendIfExistsOrAdd,
	AddIfAbsent,
	OverwriteIfExistsOrAdd,
	OverwriteIfExists,
}

impl HeaderMutationAction {
	pub fn should_apply(self, exists: bool) -> bool {
		match self {
			HeaderMutationAction::AppendIfExistsOrAdd | HeaderMutationAction::OverwriteIfExistsOrAdd => {
				true
			},
			HeaderMutationAction::AddIfAbsent => !exists,
			HeaderMutationAction::OverwriteIfExists => exists,
		}
	}

	pub fn should_append(self) -> bool {
		matches!(self, HeaderMutationAction::AppendIfExistsOrAdd)
	}
}

impl HeaderOrPseudoValue {
	pub fn from_raw(k: &HeaderOrPseudo, raw: &[u8]) -> Option<HeaderOrPseudoValue> {
		match k {
			HeaderOrPseudo::Header(_) => HeaderValue::from_bytes(raw)
				.ok()
				.map(HeaderOrPseudoValue::Header),
			HeaderOrPseudo::Status => std::str::from_utf8(raw)
				.ok()
				.and_then(|s| s.parse::<u16>().ok())
				.and_then(|s| StatusCode::from_u16(s).ok())
				.map(HeaderOrPseudoValue::Status),
			HeaderOrPseudo::Method => ::http::Method::from_bytes(raw)
				.ok()
				.map(HeaderOrPseudoValue::Method),
			HeaderOrPseudo::Scheme => ::http::uri::Scheme::try_from(raw)
				.ok()
				.map(HeaderOrPseudoValue::Scheme),
			HeaderOrPseudo::Authority => ::http::uri::Authority::try_from(raw)
				.ok()
				.map(HeaderOrPseudoValue::Authority),
			HeaderOrPseudo::Path => ::http::uri::PathAndQuery::try_from(raw)
				.ok()
				.map(HeaderOrPseudoValue::Path),
		}
	}

	pub fn from_cel_result(k: &HeaderOrPseudo, res: Option<Value>) -> Option<HeaderOrPseudoValue> {
		match (res?.always_materialize_owned(), k) {
			(v, HeaderOrPseudo::Header(_)) => v
				.as_bytes_pre_materialized()
				.ok()
				.and_then(|b| HeaderValue::from_bytes(b).ok())
				.map(HeaderOrPseudoValue::Header),
			(v, HeaderOrPseudo::Status) => v
				.as_unsigned()
				.ok()
				.and_then(|v| u16::try_from(v).ok())
				.and_then(|v| StatusCode::from_u16(v).ok())
				.map(HeaderOrPseudoValue::Status),
			(v, HeaderOrPseudo::Method) => v
				.as_bytes_pre_materialized()
				.ok()
				.and_then(|b| ::http::Method::from_bytes(b).ok())
				.map(HeaderOrPseudoValue::Method),
			(v, HeaderOrPseudo::Scheme) => v
				.as_bytes_pre_materialized()
				.ok()
				.and_then(|b| ::http::uri::Scheme::try_from(b).ok())
				.map(HeaderOrPseudoValue::Scheme),
			(v, HeaderOrPseudo::Authority) => v
				.as_bytes_pre_materialized()
				.ok()
				.and_then(|b| ::http::uri::Authority::try_from(b).ok())
				.map(HeaderOrPseudoValue::Authority),
			(v, HeaderOrPseudo::Path) => v
				.as_bytes_pre_materialized()
				.ok()
				.and_then(|b| ::http::uri::PathAndQuery::try_from(b).ok())
				.map(HeaderOrPseudoValue::Path),
		}
	}
}

impl TryFrom<&str> for HeaderOrPseudo {
	type Error = ::http::header::InvalidHeaderName;

	fn try_from(value: &str) -> Result<Self, Self::Error> {
		match value {
			":method" => Ok(HeaderOrPseudo::Method),
			":scheme" => Ok(HeaderOrPseudo::Scheme),
			":authority" => Ok(HeaderOrPseudo::Authority),
			":path" => Ok(HeaderOrPseudo::Path),
			":status" => Ok(HeaderOrPseudo::Status),
			_ => HeaderName::try_from(value).map(HeaderOrPseudo::Header),
		}
	}
}

impl FromStr for HeaderOrPseudo {
	type Err = ::http::header::InvalidHeaderName;

	fn from_str(value: &str) -> Result<Self, Self::Err> {
		Self::try_from(value)
	}
}

impl Serialize for HeaderOrPseudo {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		match self {
			HeaderOrPseudo::Header(h) => h.as_str().serialize(serializer),
			HeaderOrPseudo::Method => ":method".serialize(serializer),
			HeaderOrPseudo::Scheme => ":scheme".serialize(serializer),
			HeaderOrPseudo::Authority => ":authority".serialize(serializer),
			HeaderOrPseudo::Path => ":path".serialize(serializer),
			HeaderOrPseudo::Status => ":status".serialize(serializer),
		}
	}
}

impl<'de> Deserialize<'de> for HeaderOrPseudo {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let s = String::deserialize(deserializer)?;

		match s.as_str() {
			":method" => Ok(HeaderOrPseudo::Method),
			":scheme" => Ok(HeaderOrPseudo::Scheme),
			":authority" => Ok(HeaderOrPseudo::Authority),
			":path" => Ok(HeaderOrPseudo::Path),
			":status" => Ok(HeaderOrPseudo::Status),
			_ => Ok(HeaderOrPseudo::Header(
				HeaderName::from_str(&s).map_err(serde::de::Error::custom)?,
			)),
		}
	}
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for HeaderOrPseudo {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"HeaderOrPseudo".into()
	}

	fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
		schemars::json_schema!({ "type": "string" })
	}
}

impl std::fmt::Display for HeaderOrPseudo {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			HeaderOrPseudo::Header(h) => write!(f, "{}", h.as_str()),
			HeaderOrPseudo::Method => write!(f, ":method"),
			HeaderOrPseudo::Scheme => write!(f, ":scheme"),
			HeaderOrPseudo::Authority => write!(f, ":authority"),
			HeaderOrPseudo::Path => write!(f, ":path"),
			HeaderOrPseudo::Status => write!(f, ":status"),
		}
	}
}

/// Extract the value for a pseudo header or header from the request.
/// Repeated header fields are combined into one value, separated by ", " ("; " for cookie).
pub fn get_pseudo_or_header_value<'a>(
	pseudo: &HeaderOrPseudo,
	req: &'a Request,
) -> Option<Cow<'a, HeaderValue>> {
	match pseudo {
		HeaderOrPseudo::Header(name) => {
			let mut values = req.headers().get_all(name).iter().peekable();
			let first = values.next()?;
			if values.peek().is_none() {
				return Some(Cow::Borrowed(first));
			}
			let separator: &[u8] = if name == header::COOKIE { b"; " } else { b", " };
			let mut joined = first.as_bytes().to_vec();
			for v in values {
				joined.extend_from_slice(separator);
				joined.extend_from_slice(v.as_bytes());
			}
			HeaderValue::from_bytes(&joined).ok().map(Cow::Owned)
		},
		_ => get_pseudo_header_value(pseudo, req)
			.and_then(|v| HeaderValue::try_from(&v).ok().map(Cow::Owned)),
	}
}

/// Match repeated header fields independently without splitting commas within a field value.
pub(crate) fn request_header_matches(
	name: &HeaderOrPseudo,
	value: &HeaderValueMatch,
	req: &Request,
) -> bool {
	match name {
		HeaderOrPseudo::Header(name) => req
			.headers()
			.get_all(name)
			.iter()
			.any(|have| value.matches(have)),
		_ => get_pseudo_or_header_value(name, req).is_some_and(|have| value.matches(have.as_ref())),
	}
}

/// Extract the value for a pseudo header from the request
pub fn get_pseudo_header_value<B>(
	pseudo: &HeaderOrPseudo,
	req: &::http::Request<B>,
) -> Option<String> {
	match pseudo {
		HeaderOrPseudo::Method => Some(req.method().to_string()),
		HeaderOrPseudo::Scheme => req.uri().scheme().map(|s| s.to_string()),
		HeaderOrPseudo::Authority => req.uri().authority().map(|a| a.to_string()).or_else(|| {
			req
				.headers()
				.get("host")
				.and_then(|h| h.to_str().ok().map(|s| s.to_string()))
		}),
		HeaderOrPseudo::Path => req
			.uri()
			.path_and_query()
			.map(|pq| pq.to_string())
			.or_else(|| Some(req.uri().path().to_string())),
		HeaderOrPseudo::Status => None,    // no status for requests
		HeaderOrPseudo::Header(_) => None, // skip regular headers
	}
}

/// Return all present request pseudo headers without introducing defaults
pub fn get_request_pseudo_headers<B>(req: &::http::Request<B>) -> Vec<(HeaderOrPseudo, String)> {
	let mut out = Vec::with_capacity(4);
	if let Some(v) = get_pseudo_header_value(&HeaderOrPseudo::Method, req) {
		out.push((HeaderOrPseudo::Method, v));
	}
	if let Some(v) = get_pseudo_header_value(&HeaderOrPseudo::Scheme, req) {
		out.push((HeaderOrPseudo::Scheme, v));
	}
	if let Some(v) = get_pseudo_header_value(&HeaderOrPseudo::Authority, req) {
		out.push((HeaderOrPseudo::Authority, v));
	}
	if let Some(v) = get_pseudo_header_value(&HeaderOrPseudo::Path, req) {
		out.push((HeaderOrPseudo::Path, v));
	}
	out
}

pub fn modify_req(
	req: &mut Request,
	f: impl FnOnce(&mut ::http::request::Parts) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
	let nreq = std::mem::take(req);
	let (mut head, body) = nreq.into_parts();
	f(&mut head)?;
	*req = Request::from_parts(head, body);
	Ok(())
}

pub fn modify_req_uri(
	req: &mut Request,
	f: impl FnOnce(&mut uri::Parts) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
	let mut parts = req.uri().clone().into_parts();
	f(&mut parts)?;
	let uri = Uri::from_parts(parts)?;
	*req.uri_mut() = uri;
	Ok(())
}

pub fn normalize_path_for_proxy(
	req: &mut Request,
	normalize: &[PathNormalization],
) -> Result<(), ProxyError> {
	if normalize.is_empty() {
		return Ok(());
	}

	let Some(orig) = req.uri().path_and_query() else {
		return Ok(());
	};

	let path = normalize_path(orig.path(), normalize).map_err(|e| {
		tracing::debug!(path = orig.path(), "rejecting request path: {e}");
		ProxyError::InvalidRequest
	})?;
	let Some(path) = path else {
		return Ok(());
	};

	modify_req_uri(req, |uri| set_path_keep_query(uri, path)).map_err(ProxyError::Processing)
}

/// Replaces the path of `uri`, keeping its query.
pub fn set_path_keep_query(uri: &mut uri::Parts, mut path: String) -> anyhow::Result<()> {
	if let Some(query) = uri.path_and_query.as_ref().and_then(|pq| pq.query()) {
		path.push('?');
		path.push_str(query);
	}
	uri.path_and_query = Some(PathAndQuery::from_maybe_shared(path)?);
	Ok(())
}

/// Renders `uri` with `path` in place of its path and query. `path` must be empty or start with `/`.
pub(crate) fn uri_with_path(uri: &Uri, path: &str) -> String {
	match (uri.scheme(), uri.authority()) {
		(Some(scheme), Some(authority)) => format!("{scheme}://{authority}{path}"),
		_ => path.to_string(),
	}
}

/// Applies the configured rules in a fixed order, see [`PathNormalization`]
fn normalize_path(path: &str, normalize: &[PathNormalization]) -> anyhow::Result<Option<String>> {
	let decode_unreserved = normalize.contains(&PathNormalization::DecodeUnreserved);
	let reject_escaped_slash = normalize.contains(&PathNormalization::RejectEscapedSlash);
	let unescape_slash = normalize.contains(&PathNormalization::UnescapeSlash);
	let apply_merge_slash = normalize.contains(&PathNormalization::MergeSlash);
	let apply_dot_segment = normalize.contains(&PathNormalization::DotSegment);

	let mut path = Cow::Borrowed(path);
	if (decode_unreserved || apply_dot_segment || reject_escaped_slash || unescape_slash)
		&& let Some(normalized) = decode_percent(
			path.as_ref(),
			decode_unreserved,
			apply_dot_segment,
			reject_escaped_slash,
			unescape_slash,
		)? {
		path = Cow::Owned(normalized);
	}
	// Many backends (IIS, Windows, some Java and Node servers) treat `\` as a separator.
	if (apply_merge_slash || apply_dot_segment) && path.contains('\\') {
		path = Cow::Owned(path.replace('\\', "/"));
	}
	if apply_merge_slash && let Some(normalized) = merge_adjacent_slashes(path.as_ref()) {
		path = Cow::Owned(normalized);
	}
	if apply_dot_segment {
		if let Some(normalized) = strip_dot_segment_params(path.as_ref()) {
			path = Cow::Owned(normalized);
		}
		if let Some(normalized) = remove_dot_segments(path.as_ref()) {
			path = Cow::Owned(normalized);
		}
	}
	Ok(match path {
		Cow::Borrowed(_) => None,
		Cow::Owned(path) => Some(path),
	})
}

/// Rewrites percent-encoded octets in `path`.
///
/// With `decode_unreserved`, unreserved characters (RFC 3986 section 2.3) are decoded. With
/// `decode_dot`, only `%2E` is decoded, so dot segments cannot hide behind encoding.
///
/// Escaped slashes (`%2F`, `%5C`) are rejected with `reject_escaped_slash`, or decoded to `/` with
/// `unescape_slash`.
///
/// Every other octet is kept encoded with uppercase hex digits. Malformed escapes and `%00` are
/// rejected, as backends disagree on how to interpret them.
fn decode_percent(
	path: &str,
	decode_unreserved: bool,
	decode_dot: bool,
	reject_escaped_slash: bool,
	unescape_slash: bool,
) -> anyhow::Result<Option<String>> {
	const HEX: &[u8; 16] = b"0123456789ABCDEF";

	let Some(first) = path.find('%') else {
		return Ok(None);
	};
	let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
	let bytes = path.as_bytes();
	let mut out = String::with_capacity(path.len());
	out.push_str(&path[..first]);
	let mut i = first;
	while i < bytes.len() {
		if bytes[i] != b'%' {
			let next = path[i..].find('%').map_or(bytes.len(), |n| i + n);
			out.push_str(&path[i..next]);
			i = next;
			continue;
		}
		let (Some(hi), Some(lo)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) else {
			anyhow::bail!("invalid percent-encoding in path");
		};
		let b = (hi << 4 | lo) as u8;
		match b {
			0 => anyhow::bail!("escaped NUL in path"),
			b'.' if decode_dot => out.push('.'),
			b'/' | b'\\' if reject_escaped_slash => {
				anyhow::bail!("escaped slash in path")
			},
			b'/' | b'\\' if unescape_slash => out.push('/'),
			b if decode_unreserved
				&& (b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')) =>
			{
				out.push(b as char)
			},
			b => {
				out.push('%');
				out.push(HEX[usize::from(b >> 4)] as char);
				out.push(HEX[usize::from(b & 0xF)] as char);
			},
		}
		i += 3;
	}
	Ok((out != path).then_some(out))
}

fn merge_adjacent_slashes(path: &str) -> Option<String> {
	let first_double_slash = path.as_bytes().windows(2).position(|w| w == b"//")?;
	let mut out = String::with_capacity(path.len());
	out.push_str(&path[..first_double_slash + 1]);
	let mut prev_was_slash = true;

	for ch in path[first_double_slash + 1..].chars() {
		if ch == '/' {
			if !prev_was_slash {
				out.push(ch);
			}
			prev_was_slash = true;
		} else {
			out.push(ch);
			prev_was_slash = false;
		}
	}

	Some(out)
}

/// Drops parameters from `.` and `..` segments, as servlet containers do: `/a/..;x/b` is `/a/../b`.
fn strip_dot_segment_params(path: &str) -> Option<String> {
	if !path.contains(".;") {
		return None;
	}
	let stripped = path
		.split('/')
		.map(|segment| match segment.split_once(';') {
			Some((dots @ ("." | ".."), _)) => dots,
			_ => segment,
		})
		.collect::<Vec<_>>()
		.join("/");
	(stripped != path).then_some(stripped)
}

fn remove_dot_segments(path: &str) -> Option<String> {
	if !needs_dot_segment_normalization(path) {
		return None;
	}

	let mut input = path;
	let mut output = String::with_capacity(path.len());

	while !input.is_empty() {
		if let Some(rest) = input.strip_prefix("../") {
			input = rest;
		} else if let Some(rest) = input.strip_prefix("./") {
			input = rest;
		} else if input.starts_with("/./") {
			input = &input[2..];
		} else if input == "/." {
			input = "/";
		} else if input.starts_with("/../") {
			input = &input[3..];
			pop_last_segment(&mut output);
		} else if input == "/.." {
			input = "/";
			pop_last_segment(&mut output);
		} else if input == "." || input == ".." {
			input = "";
		} else {
			let segment_end = if let Some(rest) = input.strip_prefix('/') {
				rest.find('/').map(|idx| idx + 1).unwrap_or(input.len())
			} else {
				input.find('/').unwrap_or(input.len())
			};
			output.push_str(&input[..segment_end]);
			input = &input[segment_end..];
		}
	}

	Some(output)
}

fn pop_last_segment(output: &mut String) {
	if let Some(last_slash) = output.rfind('/') {
		output.truncate(last_slash);
	} else {
		output.clear();
	}
}

fn needs_dot_segment_normalization(path: &str) -> bool {
	path == "."
		|| path == ".."
		|| path == "/."
		|| path == "/.."
		|| path.starts_with("./")
		|| path.starts_with("../")
		|| path.contains("/./")
		|| path.contains("/../")
		|| path.ends_with("/.")
		|| path.ends_with("/..")
}

pub fn modify_uri(
	head: &mut http::request::Parts,
	f: impl FnOnce(&mut uri::Parts) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
	let nreq = std::mem::take(&mut head.uri);

	let mut parts = nreq.into_parts();
	f(&mut parts)?;
	head.uri = Uri::from_parts(parts)?;
	Ok(())
}

pub fn as_url(uri: &Uri) -> anyhow::Result<Url> {
	Ok(Url::parse(&uri.to_string())?)
}

pub fn modify_url(
	uri: &mut Uri,
	f: impl FnOnce(&mut Url) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
	fn url_to_uri(url: &Url) -> anyhow::Result<Uri> {
		if !url.has_authority() {
			anyhow::bail!("no authority");
		}
		if !url.has_host() {
			anyhow::bail!("no host");
		}

		let scheme = url.scheme();
		let authority = url.authority();

		let authority_end = scheme.len() + "://".len() + authority.len();
		let path_and_query = &url.as_str()[authority_end..];

		Ok(
			Uri::builder()
				.scheme(scheme)
				.authority(authority)
				.path_and_query(path_and_query)
				.build()?,
		)
	}
	fn uri_to_url(uri: &Uri) -> anyhow::Result<Url> {
		Ok(Url::parse(&uri.to_string())?)
	}
	let mut url = uri_to_url(uri)?;
	f(&mut url)?;
	*uri = url_to_uri(&url)?;
	Ok(())
}

pub(crate) fn query_parameter<'a>(uri: &'a Uri, name: &str) -> Option<Cow<'a, str>> {
	for (key, value) in form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
		if key == name {
			return Some(value);
		}
	}
	None
}

pub fn modify_query_parameters<S, R, KSet, VSet, KRemove>(
	uri: &mut Uri,
	query_parameters_to_set: S,
	query_parameters_to_remove: R,
) -> anyhow::Result<()>
where
	S: IntoIterator<Item = (KSet, VSet)>,
	R: IntoIterator<Item = KRemove>,
	KSet: AsRef<str>,
	VSet: AsRef<str>,
	KRemove: AsRef<str>,
{
	let query_parameters_to_set = query_parameters_to_set
		.into_iter()
		.map(|(key, value)| (key.as_ref().to_owned(), value.as_ref().to_owned()))
		.collect::<Vec<_>>();
	let query_parameters_to_remove = query_parameters_to_remove
		.into_iter()
		.map(|key| key.as_ref().to_owned())
		.collect::<Vec<_>>();

	if query_parameters_to_set.is_empty() && query_parameters_to_remove.is_empty() {
		return Ok(());
	}

	let mut parts = std::mem::take(uri).into_parts();
	let path = parts
		.path_and_query
		.as_ref()
		.map(|pq| pq.path())
		.filter(|path| !path.is_empty())
		.unwrap_or("/");
	let query = parts
		.path_and_query
		.as_ref()
		.and_then(|pq| pq.query())
		.unwrap_or_default();
	let mut pairs = form_urlencoded::parse(query.as_bytes())
		.map(|(key, value)| (key.into_owned(), value.into_owned()))
		.collect::<Vec<_>>();

	for (key, value) in query_parameters_to_set {
		pairs.retain(|(current_key, _)| current_key != &key);
		pairs.push((key, value));
	}

	if !query_parameters_to_remove.is_empty() {
		pairs.retain(|(key, _)| {
			!query_parameters_to_remove
				.iter()
				.any(|remove| remove == key)
		});
	}

	let mut updated = form_urlencoded::Serializer::new(String::new());
	for (key, value) in pairs {
		updated.append_pair(&key, &value);
	}

	let updated = updated.finish();
	let new_path: Result<PathAndQuery, _> = if updated.is_empty() {
		path.to_string()
	} else {
		format!("{path}?{updated}")
	}
	.parse();
	match new_path {
		Ok(p) => {
			parts.path_and_query = Some(p);
			*uri = Uri::from_parts(parts)?;
			Ok(())
		},
		Err(e) => {
			// Just a backup, in the event that somehow our new param was invalid we still set the URI
			// so its not wiped out
			*uri = Uri::from_parts(parts)?;
			Err(e.into())
		},
	}
}

#[derive(Debug)]
pub enum WellKnownContentTypes {
	Json,
	Sse,
	Unknown,
}

pub fn classify_content_type(h: &HeaderMap) -> WellKnownContentTypes {
	if let Some(content_type) = h.get(header::CONTENT_TYPE)
		&& let Ok(content_type_str) = content_type.to_str()
		&& let Ok(mime) = content_type_str.parse::<mime::Mime>()
	{
		match (mime.type_(), mime.subtype()) {
			(mime::APPLICATION, mime::JSON) => return WellKnownContentTypes::Json,
			(mime::TEXT, mime::EVENT_STREAM) => {
				return WellKnownContentTypes::Sse;
			},
			_ => {},
		}
	}
	WellKnownContentTypes::Unknown
}

pub fn is_grpc_request<B>(req: &::http::Request<B>) -> bool {
	!req.uri().path().is_empty() && is_grpc_content_type(req.headers())
}

pub fn is_grpc_content_type(headers: &HeaderMap) -> bool {
	let Some(content_type) = headers.get(header::CONTENT_TYPE) else {
		return false;
	};
	let Ok(content_type) = content_type.to_str() else {
		return false;
	};
	let content_type = content_type.split(';').next().unwrap_or_default().trim();
	content_type.eq_ignore_ascii_case("application/grpc")
		|| content_type
			.get(..17)
			.is_some_and(|prefix| prefix.eq_ignore_ascii_case("application/grpc+"))
}

pub fn get_path_and_query(req: &Uri) -> &str {
	req
		.path_and_query()
		.map(|pq| pq.as_str())
		.unwrap_or_else(|| req.path())
}

pub fn get_host(req: &Request) -> Result<&str, ProxyError> {
	// We expect a normalized request, so this will always be in the URI
	// TODO: handle absolute HTTP/1.1 form
	let host = req.uri().host().ok_or(ProxyError::InvalidRequest)?;
	Ok(host)
}

/// Read with the request's size limit and remaining body deadline.
pub async fn read_req_body(req: Request) -> Result<Bytes, axum_core::Error> {
	let lim = buffer_limit(&req);
	read_body_with_limit(req.into_body(), lim).await
}

/// Read with the response's size limit and remaining body deadline.
pub async fn read_resp_body(resp: Response) -> Result<Bytes, axum_core::Error> {
	let lim = response_buffer_limit(&resp);
	read_body_with_limit(resp.into_body(), lim).await
}

/// Read with the response's size limit and remaining body deadline, retaining its headers.
pub async fn read_response_body(
	resp: Response,
) -> Result<(::http::response::Parts, Bytes), axum_core::Error> {
	let lim = response_buffer_limit(&resp);
	let (h, b) = resp.into_parts();
	read_body_with_limit(b, lim).await.map(|b| (h, b))
}

/// Inspect within the remaining body deadline.
pub async fn inspect_body(req: &mut Request) -> anyhow::Result<BodyInspection> {
	let lim = buffer_limit(req);
	req.body_mut().inspect(lim).await
}

/// Inspect within the remaining body deadline.
pub async fn inspect_response_body(resp: &mut Response) -> anyhow::Result<BodyInspection> {
	let lim = response_buffer_limit(resp);
	resp.body_mut().inspect(lim).await
}

// DebugExtensions is a wrapper that logs a requests known-extensions in the Debug implementation.
// Note: there is no compile time guarantees we did not miss a given extension.
pub struct DebugExtensions<'a>(pub &'a Request);

impl Debug for DebugExtensions<'_> {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		let mut d = f.debug_struct("Extensions");
		let ext = self.0.extensions();
		if let Some(e) = ext.get::<jwt::Claims>() {
			d.field("jwt::Claims", e);
		}
		if let Some(e) = ext.get::<apikey::Claims>() {
			d.field("apikey::Claims", e);
		}
		if let Some(e) = ext.get::<basicauth::Claims>() {
			d.field("basicauth::Claims", e);
		}
		if let Some(e) = ext.get::<crate::http::filters::BackendRequestTimeout>() {
			d.field("BackendRequestTimeout", e);
		}
		if let Some(e) = ext.get::<crate::http::filters::OriginalUrl>() {
			d.field("OriginalUrl", e);
		}
		if let Some(e) = ext.get::<crate::http::filters::AutoHostname>() {
			d.field("AutoHostname", e);
		}
		if let Some(e) = ext.get::<crate::llm::bedrock::AwsRegion>() {
			d.field("AwsRegion", e);
		}
		if let Some(e) = ext.get::<crate::client::ResolvedDestination>() {
			d.field("ResolvedDestination", e);
		}
		if let Some(e) = ext.get::<crate::http::ext_authz::ExtAuthzDynamicMetadata>() {
			d.field("ExtAuthzDynamicMetadata", e);
		}
		if let Some(e) = ext.get::<PathMatch>() {
			d.field("PathMatch", e);
		}
		if let Some(e) = ext.get::<crate::telemetry::trc::TraceParent>() {
			d.field("TraceParent", e);
		}
		if let Some(e) = ext.get::<crate::transport::stream::TLSConnectionInfo>() {
			d.field("TLSConnectionInfo", e);
		}
		if let Some(e) = ext.get::<TCPConnectionInfo>() {
			d.field("TCPConnectionInfo", e);
		}
		if let Some(e) = ext.get::<crate::transport::stream::HBONEConnectionInfo>() {
			d.field("HBONEConnectionInfo", e);
		}
		if let Some(e) = ext.get::<BufferLimit>() {
			d.field("BufferLimit", e);
		}
		if let Some(e) = ext.get::<PoolKey>() {
			d.field("PoolKey", e);
		}
		if let Some(e) = ext.get::<LLMContext>() {
			d.field("LLMContext", e);
		}
		if let Some(e) = ext.get::<BackendContext>() {
			d.field("BackendContext", e);
		}
		if let Some(e) = ext.get::<SourceContext>() {
			d.field("SourceContext", e);
		}
		if let Some(e) = ext.get::<DestinationContext>() {
			d.field("DestinationContext", e);
		}
		if let Some(e) = ext.get::<RequestTime>() {
			d.field("RequestTime", e);
		}
		if let Some(e) = ext.get::<transformation_cel::TransformationMetadata>() {
			d.field("TransformationMetadata", e);
		}
		d.finish()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn merge_headers_preserves_set_cookies() {
		let mut dest = HeaderMap::new();
		dest.append(header::SET_COOKIE, "upstream=1".parse().unwrap());
		let mut additional = HeaderMap::new();
		additional.append(header::SET_COOKIE, "oidc=1".parse().unwrap());
		additional.append(header::SET_COOKIE, "transaction=1".parse().unwrap());
		additional.insert(header::LOCATION, "/after-login".parse().unwrap());

		merge_in_headers(Some(additional), &mut dest);

		let cookies: Vec<_> = dest
			.get_all(header::SET_COOKIE)
			.iter()
			.map(|value| value.to_str().unwrap())
			.collect();
		assert_eq!(cookies, ["upstream=1", "oidc=1", "transaction=1"]);
		assert_eq!(dest.get(header::LOCATION).unwrap(), "/after-login");
	}

	fn strip_reserved_cookies(cookies: &[&str]) -> Vec<String> {
		let mut req = ::http::Request::new(Body::empty());
		for cookie in cookies {
			req.headers_mut().append(
				header::COOKIE,
				HeaderValue::from_bytes(cookie.as_bytes()).unwrap(),
			);
		}
		strip_reserved_request_cookies(&mut req);
		req
			.headers()
			.get_all(header::COOKIE)
			.iter()
			.map(|value| String::from_utf8(value.as_bytes().to_vec()).unwrap())
			.collect()
	}

	#[test]
	fn strip_request_cookies_keeps_non_ascii_header_unchanged() {
		let cookie = "session=abc; theme=体验";
		assert_eq!(strip_reserved_cookies(&[cookie]), [cookie]);
	}

	#[test]
	fn strip_request_cookies_removes_only_reserved_from_non_ascii_header() {
		assert_eq!(
			strip_reserved_cookies(&["agw_oidc_s_test=x; session=abc; theme=体验"]),
			["session=abc; theme=体验"]
		);
	}

	#[test]
	fn strip_request_cookies_keeps_reserved_prefix_in_value() {
		let cookie = "a=agw_oidc_x;b=2";
		assert_eq!(strip_reserved_cookies(&[cookie]), [cookie]);
	}

	#[test]
	fn strip_request_cookies_without_cookie_header() {
		assert!(strip_reserved_cookies(&[]).is_empty());
	}

	#[test]
	fn strip_request_cookies_removes_header_with_only_reserved() {
		assert!(strip_reserved_cookies(&["agw_oidc_s_test=x; agw_oidc_t_test=y"]).is_empty());
	}

	#[test]
	fn strip_request_cookies_with_multiple_headers() {
		assert_eq!(
			strip_reserved_cookies(&["a=1; b=2", "c=3"]),
			["a=1; b=2", "c=3"]
		);
		assert_eq!(
			strip_reserved_cookies(&["a=1; agw_oidc_s_test=x", "b=2"]),
			["a=1; b=2"]
		);
	}

	#[test]
	fn test_modify_query_parameters_for_relative_uri() {
		let mut uri = "/resource?keep=1&set=old&set=older&remove=gone"
			.parse()
			.unwrap();

		modify_query_parameters(
			&mut uri,
			[("set", "updated"), ("new", "added value")],
			["remove"],
		)
		.unwrap();

		assert_eq!(
			uri.to_string(),
			"/resource?keep=1&set=updated&new=added+value"
		);
	}

	#[test]
	fn test_modify_query_parameters_for_absolute_uri() {
		let mut uri = "https://example.com/resource?remove=1".parse().unwrap();

		modify_query_parameters(&mut uri, std::iter::empty::<(&str, &str)>(), ["remove"]).unwrap();

		assert_eq!(uri.to_string(), "https://example.com/resource");
	}

	#[tokio::test]
	async fn modify_req_uri_preserves_request_on_invalid_uri() {
		let mut req = ::http::Request::builder()
			.method(::http::Method::POST)
			.uri("/request")
			.header("x-test", "value")
			.body(Body::from("body"))
			.unwrap();

		let result = modify_req_uri(&mut req, |parts| {
			parts.scheme = Some(Scheme::HTTPS);
			Ok(())
		});

		assert!(result.is_err());
		assert_eq!(req.method(), ::http::Method::POST);
		assert_eq!(req.uri(), "/request");
		assert_eq!(req.headers().get("x-test").unwrap(), "value");
		let body = read_body_with_limit(req.into_body(), 100).await.unwrap();
		assert_eq!(body, "body");
	}

	#[tokio::test]
	async fn replace_body_bytes_preserves_buffer_limit() {
		let mut req = ::http::Request::new(Body::empty());
		req.extensions_mut().insert(BufferLimit::new(4));
		req
			.body_mut()
			.replace_bytes(Bytes::from_static(b"too large"));
		assert!(matches!(
			inspect_body(&mut req).await.unwrap(),
			BodyInspection::Partial(_)
		));
	}

	#[test]
	fn detects_grpc_request_content_types() {
		for content_type in [
			"application/grpc",
			"application/grpc+proto",
			"application/grpc; charset=utf-8",
		] {
			let req = ::http::Request::builder()
				.uri("/svc.Method/Call")
				.header(header::CONTENT_TYPE, content_type)
				.body(Body::empty())
				.unwrap();

			assert!(is_grpc_request(&req), "{content_type}");
		}
	}

	#[test]
	fn rejects_non_grpc_request_content_types() {
		for content_type in ["application/json", "application/grpc-web"] {
			let req = ::http::Request::builder()
				.uri("/svc.Method/Call")
				.header(header::CONTENT_TYPE, content_type)
				.body(Body::empty())
				.unwrap();

			assert!(!is_grpc_request(&req), "{content_type}");
		}
	}
}
