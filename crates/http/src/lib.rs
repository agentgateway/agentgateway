mod body;
mod buflist;
mod idle_timeout;
mod peekbody;
mod recordbody;

pub use body::{Body, BodyContent, BodyExtension, BodyObserver, BodyTimeoutError, ReplayBodyState};
pub use buflist::BufList;
pub use recordbody::{RecordedBody, RecordedBodyHandle};

pub type Error = axum_core::Error;
pub type RawBody = axum_core::body::Body;
pub type Request = http::Request<Body>;
pub type Response = http::Response<Body>;
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};

pub trait ResponseBodyExt {
	/// Replace content and discard the old length.
	fn replace_body_bytes(&mut self, bytes: bytes::Bytes);

	fn try_modify_body<F, Fut, E>(&mut self, f: F) -> impl Future<Output = Result<(), E>>
	where
		F: FnOnce(Body) -> Fut,
		Fut: Future<Output = Result<BodyContent, E>>;
}

impl ResponseBodyExt for Response {
	fn replace_body_bytes(&mut self, bytes: bytes::Bytes) {
		self.body_mut().replace_bytes(bytes);
		self.headers_mut().remove(http::header::CONTENT_LENGTH);
	}

	async fn try_modify_body<F, Fut, E>(&mut self, f: F) -> Result<(), E>
	where
		F: FnOnce(Body) -> Fut,
		Fut: Future<Output = Result<BodyContent, E>>,
	{
		self.body_mut().try_modify(f).await?;
		self.headers_mut().remove(http::header::CONTENT_LENGTH);
		Ok(())
	}
}

pub trait RequestBodyExt {
	/// Replace content and discard the old length.
	fn replace_body_bytes(&mut self, bytes: bytes::Bytes);
}

impl RequestBodyExt for Request {
	fn replace_body_bytes(&mut self, bytes: bytes::Bytes) {
		self.body_mut().replace_bytes(bytes);
		self.headers_mut().remove(http::header::CONTENT_LENGTH);
	}
}

pub const DEFAULT_BUFFER_LIMIT: usize = 2_097_152;

#[derive(Debug, Clone)]
pub struct BufferLimit(pub usize);

/// A bounded snapshot made available without consuming the body from the
/// downstream caller's perspective.
///
/// Inspection may poll and buffer the body so a policy can examine it before
/// forwarding. It belongs to the specific body content and is invalidated when
/// that content changes. In contrast, [`RecordedBodyHandle`] passively observes
/// bytes only as downstream consumes them, primarily for logging, and can remain
/// attached across a content replacement.
#[derive(Clone, Debug)]
#[must_use]
pub enum BodyInspection {
	/// The complete body fit within the configured limit.
	Complete(bytes::Bytes),
	/// The body exceeded the limit. Contains the first `limit` bytes.
	Partial(bytes::Bytes),
}

impl BufferLimit {
	pub fn new(limit: usize) -> Self {
		BufferLimit(limit)
	}
}

pub fn buffer_limit(req: &Request) -> usize {
	req
		.extensions()
		.get::<BufferLimit>()
		.map(|b| b.0)
		.unwrap_or(DEFAULT_BUFFER_LIMIT)
}

pub fn response_buffer_limit(resp: &Response) -> usize {
	resp
		.extensions()
		.get::<BufferLimit>()
		.map(|b| b.0)
		.unwrap_or(DEFAULT_BUFFER_LIMIT)
}

/// Read with a size limit and the remaining [`Body::deadline`] budget.
pub async fn read_body_with_limit(body: Body, limit: usize) -> Result<bytes::Bytes, Error> {
	body.into_bytes(limit).await
}

pub fn is_length_limit_error(err: &Error) -> bool {
	use std::error::Error as _;

	err
		.source()
		.is_some_and(|source| source.is::<http_body_util::LengthLimitError>())
}

#[derive(Debug, Default)]
#[must_use]
pub struct PolicyResponse {
	pub response_headers: Option<HeaderMap>,
}

impl PolicyResponse {
	/// Merges the policy's response headers into `hm`.
	pub fn apply(self, hm: &mut HeaderMap) {
		merge_in_headers(self.response_headers, hm);
	}
}

/// A Response that can be held in a Sync error. The body is never buffered; it is only
/// reachable by value, which is what makes the wrapper Sync.
pub struct SyncResponse {
	head: http::response::Parts,
	body: sync_wrapper::SyncWrapper<Body>,
}

impl std::fmt::Debug for SyncResponse {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SyncResponse")
			.field("status", &self.head.status)
			.finish()
	}
}

impl SyncResponse {
	pub fn new(response: Response) -> Self {
		let (head, body) = response.into_parts();
		SyncResponse {
			head,
			body: sync_wrapper::SyncWrapper::new(body),
		}
	}

	pub fn status(&self) -> StatusCode {
		self.head.status
	}

	pub fn into_response(self) -> Response {
		Response::from_parts(self.head, self.body.into_inner())
	}
}

pub fn merge_in_headers(additional_headers: Option<HeaderMap>, dest: &mut HeaderMap) {
	if let Some(rh) = additional_headers {
		// HeaderMap::into_iter reports the name only for the first value in a repeated field.
		let mut previous_name = None;
		for (k, v) in rh.into_iter() {
			if let Some(k) = k {
				previous_name = Some(k.clone());
				// Most response mutations replace an existing header. Set-Cookie is not list-valued,
				// so each policy and upstream cookie must remain a separate appended field.
				if k == header::SET_COOKIE {
					dest.append(k, v);
				} else {
					dest.insert(k, v);
				}
			// Preserve subsequent Set-Cookie values whose repeated field name was omitted above.
			} else if previous_name.as_ref() == Some(&header::SET_COOKIE) {
				dest.append(header::SET_COOKIE, v);
			}
		}
	}
}

pub mod x_headers {
	use http::uri::Scheme;
	use http::{HeaderMap, HeaderName, HeaderValue, Uri};

	pub const TRACEPARENT: HeaderName = HeaderName::from_static("traceparent");

	pub const X_RATELIMIT_LIMIT: HeaderName = HeaderName::from_static("x-ratelimit-limit");
	pub const X_RATELIMIT_REMAINING: HeaderName = HeaderName::from_static("x-ratelimit-remaining");
	pub const X_RATELIMIT_RESET: HeaderName = HeaderName::from_static("x-ratelimit-reset");
	pub const X_RATELIMIT_DENIED_BY: HeaderName = HeaderName::from_static("x-ratelimit-denied-by");
	pub const X_AMZN_REQUESTID: HeaderName = HeaderName::from_static("x-amzn-requestid");
	pub const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

	pub const RETRY_AFTER_MS: HeaderName = HeaderName::from_static("retry-after-ms");

	pub const X_RATELIMIT_RESET_REQUESTS: HeaderName =
		HeaderName::from_static("x-ratelimit-reset-requests");
	pub const X_RATELIMIT_RESET_TOKENS: HeaderName =
		HeaderName::from_static("x-ratelimit-reset-tokens");
	pub const X_RATELIMIT_RESET_REQUESTS_DAY: HeaderName =
		HeaderName::from_static("x-ratelimit-reset-requests-day");
	pub const X_RATELIMIT_RESET_TOKENS_MINUTE: HeaderName =
		HeaderName::from_static("x-ratelimit-reset-tokens-minute");

	pub fn forwarded_proto(headers: &HeaderMap<HeaderValue>) -> Option<String> {
		headers
			.get_all(&X_FORWARDED_PROTO)
			.iter()
			.filter_map(|value| value.to_str().ok())
			.flat_map(|value| value.split(','))
			.map(str::trim)
			.find(|value| !value.is_empty())
			.map(|value| value.to_ascii_lowercase())
	}

	pub fn forwarded_scheme(headers: &HeaderMap<HeaderValue>) -> Option<Scheme> {
		forwarded_proto(headers).and_then(|proto| proto.parse().ok())
	}

	pub fn apply_forwarded_scheme(uri: Uri, headers: &HeaderMap<HeaderValue>) -> Uri {
		let Some(scheme) = forwarded_scheme(headers) else {
			return uri;
		};
		if uri.authority().is_none() {
			return uri;
		}

		let original = uri.clone();
		let mut parts = uri.into_parts();
		parts.scheme = Some(scheme);
		Uri::from_parts(parts).unwrap_or(original)
	}

	/// Sets `x-ratelimit-limit`/`-remaining`/`-reset` for the most-constrained limit. No-op if any
	/// is already present (e.g. from an upstream rate limit service) to avoid mixing header sets.
	pub fn set_ratelimit_headers(
		hm: &mut HeaderMap<HeaderValue>,
		limit: u64,
		remaining: u64,
		reset_seconds: u64,
	) {
		if hm.contains_key(&X_RATELIMIT_LIMIT)
			|| hm.contains_key(&X_RATELIMIT_REMAINING)
			|| hm.contains_key(&X_RATELIMIT_RESET)
		{
			return;
		}
		insert_header(hm, X_RATELIMIT_LIMIT, limit);
		insert_header(hm, X_RATELIMIT_REMAINING, remaining);
		insert_header(hm, X_RATELIMIT_RESET, reset_seconds);
	}

	fn insert_header(hm: &mut HeaderMap<HeaderValue>, name: HeaderName, value: u64) {
		hm.insert(name, HeaderValue::from(value));
	}
}
