use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ::http::header::CONTENT_TYPE;
use ::http::{HeaderMap, HeaderValue, Method};
use anyhow::{Context, bail};
use bytes::Bytes;
use itertools::Itertools;
use serde_json::Value as JsonValue;

use crate::cel::{Expression, Value};
use crate::http::expiring_cache::{ExpiringCache, Lookup};
use crate::http::ext_authz::{CacheConfig, CacheKey, effective_cache_entries};
use crate::http::filters::BackendRequestTimeout;
use crate::http::{HeaderOrPseudo, HeaderOrPseudoValue, Request, RequestOrResponse};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::SimpleBackendReferenceWithPoliciesAndPath;
use crate::*;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Selects a virtual model's target by calling an external HTTP service.
#[apply(schema!)]
pub struct VirtualModelCallout {
	/// Service that selects the model, and the backend policies used when connecting to it.
	/// A `host` URL may include the request path, such as `https://router.example.com/v1/route`.
	#[serde(flatten)]
	pub target: SimpleBackendReferenceWithPoliciesAndPath,
	/// Headers to set on the callout request, computed from CEL expressions.
	/// Keys may be header names or the `:path`, `:method`, and `:authority` pseudo-headers.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[serde_as(as = "serde_with::Map<_, _>")]
	pub headers: Vec<(HeaderOrPseudo, Arc<Expression>)>,
	/// CEL expression that computes the callout request body.
	/// Strings and bytes are used directly; other values are JSON-encoded.
	/// If unset, the original request body is forwarded.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<Arc<Expression>>,
	/// CEL expressions that compute request payload fields from the callout response, overriding existing values.
	/// `callout.headers` holds the response headers and `callout.body` the decoded JSON response body.
	/// `model` is required and selects the target from `llm.models`.
	pub transformation: HashMap<String, Arc<Expression>>,
	/// Behavior when the callout fails, returns a non-2xx or non-JSON response, or selects an unknown model.
	/// Defaults to `failClosed`.
	#[serde(default)]
	pub failure_mode: VirtualModelCalloutFailureMode,
	/// Reuse callout responses using CEL expressions as the cache key.
	/// On a cache hit, `transformation` is evaluated against the cached response.
	/// Keying on a session identifier makes routing sticky for that session.
	/// The TTL is evaluated with `callout` available, before `transformation` is applied.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cache: Option<CacheConfig>,
	/// XDS-only: the concrete route the fallback model resolves to.
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub(crate) fallback_route: Option<agent_core::strng::Strng>,
	#[serde(skip)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	pub(crate) cache_store: Option<ExpiringCache<CacheKey, Arc<JsonValue>>>,
}

#[apply(schema!)]
#[derive(Default)]
pub enum VirtualModelCalloutFailureMode {
	/// Reject the request.
	#[default]
	FailClosed,
	/// Route to this model, which is resolved against llm.models, without applying `transformation`.
	Fallback(String),
}

#[derive(Debug)]
pub struct CalloutSelection {
	pub model: String,
	/// Request payload fields to set. `None` removes the field.
	pub fields: Vec<(String, Option<JsonValue>)>,
}

impl VirtualModelCallout {
	pub(super) fn expressions(&self) -> impl Iterator<Item = &Expression> {
		self
			.headers
			.iter()
			.map(|(_, expression)| expression.as_ref())
			.chain(self.body.as_deref())
			.chain(self.transformation.values().map(AsRef::as_ref))
			.chain(self.cache.iter().flat_map(|cache| {
				cache
					.key
					.iter()
					.map(AsRef::as_ref)
					.chain([cache.ttl.as_ref()])
			}))
	}

	pub fn with_configured_cache_store(mut self) -> Self {
		self.cache_store = self
			.cache
			.as_ref()
			.map(|cache| ExpiringCache::new(effective_cache_entries(cache.max_entries)));
		self
	}

	pub async fn select(
		&self,
		client: &PolicyClient,
		req: &mut Request,
	) -> anyhow::Result<CalloutSelection> {
		let cache_key = self.cache_key(req);
		let response = match cache_key.as_ref().and_then(|key| self.cached(key)) {
			Some(response) => response,
			None => {
				// Without a parsed JSON body (path or multipart requests), forward the raw body.
				let parsed_body = req.body().extension::<crate::json::ParsedJson>().is_some();
				let raw_body = match (&self.body, parsed_body) {
					(None, false) => match http::inspect_body(req).await? {
						http::BodyInspection::Complete(body) => Some(body),
						http::BodyInspection::Partial(_) => bail!("request body exceeds the buffer limit"),
					},
					_ => None,
				};
				let callout_req = self.build_request(req, raw_body)?;
				let response = Arc::new(self.call(client, callout_req).await?);
				if let Some(key) = cache_key {
					self.insert_cache(key, req, &response);
				}
				response
			},
		};
		self.transform(req, &response)
	}

	fn cache_key(&self, req: &Request) -> Option<CacheKey> {
		let cache = self.cache.as_ref()?;
		if cache.key.is_empty() {
			return None;
		}
		CacheKey::evaluate(&cel::Executor::new_request(req), &cache.key)
			.inspect_err(|index| tracing::debug!(index, "callout cache key evaluation failed"))
			.ok()
	}

	fn cached(&self, key: &CacheKey) -> Option<Arc<JsonValue>> {
		match self.cache_store.as_ref()?.lookup(key) {
			Lookup::Hit(response) => Some(response),
			Lookup::Refresh | Lookup::Expired | Lookup::Vacant => None,
		}
	}

	fn insert_cache(&self, key: CacheKey, req: &Request, response: &Arc<JsonValue>) {
		let (Some(cache), Some(store)) = (&self.cache, &self.cache_store) else {
			return;
		};
		let mut exec = cel::Executor::new_request(req);
		exec.callout = Some(response);
		let Some(ttl) = cache.evaluate_ttl(&exec) else {
			tracing::debug!("skip caching callout response; invalid TTL");
			return;
		};
		store.insert(key, response.clone(), ttl);
	}

	async fn call(&self, client: &PolicyClient, callout_req: Request) -> anyhow::Result<JsonValue> {
		let resp = client
			.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Callout)
			.call_reference_with_policies(
				callout_req,
				&self.target.target.target,
				self.target.target.policies.as_slice(),
			)
			.await?;
		if !resp.status().is_success() {
			bail!("callout returned status {}", resp.status());
		}
		let headers = headers_json(resp.headers());
		let body: JsonValue = json::from_response_body(resp).await?;
		Ok(serde_json::json!({ "headers": headers, "body": body }))
	}

	fn build_request(&self, req: &Request, raw_body: Option<Bytes>) -> anyhow::Result<Request> {
		let exec = cel::Executor::new_request(req);
		let json = HeaderValue::from_static("application/json");
		let (body, content_type) = match (&self.body, raw_body) {
			(Some(expr), _) => (cel::value_as_byte_or_json(exec.eval(expr)?)?, json),
			(None, Some(raw_body)) => (
				raw_body,
				req.headers().get(CONTENT_TYPE).cloned().unwrap_or(json),
			),
			(None, None) => (
				exec
					.llm_request
					.map(serde_json::to_vec)
					.transpose()?
					.map(Bytes::from)
					.unwrap_or_default(),
				json,
			),
		};
		let path = self.target.path.as_ref().map_or("/", |path| path.as_str());
		let mut callout_req = crate::http::Request::builder()
			.method(Method::POST)
			.uri(path)
			.header(CONTENT_TYPE, content_type)
			.body(http::Body::from(body))?;
		callout_req.ctx.buffer_limit = Some(http::BufferLimit::new(req.buffer_limit()));
		for (k, expr) in &self.headers {
			let value = HeaderOrPseudoValue::from_cel_result(k, exec.eval(expr).ok());
			RequestOrResponse::Request(&mut callout_req).apply_header(
				k,
				value,
				http::HeaderMutationAction::OverwriteIfExistsOrAdd,
			);
		}
		// Can be overridden by a timeout on the target's backend policies.
		callout_req.ctx.backend_timeout = Some(BackendRequestTimeout(DEFAULT_TIMEOUT));
		Ok(callout_req)
	}

	fn transform(&self, req: &Request, response: &JsonValue) -> anyhow::Result<CalloutSelection> {
		let mut exec = cel::Executor::new_request(req);
		exec.callout = Some(response);
		let mut model = None;
		let mut fields = Vec::with_capacity(self.transformation.len());
		for (k, expr) in &self.transformation {
			if k == "model" {
				let Value::String(selected) = exec.eval(expr)? else {
					bail!("callout model must be a string");
				};
				model = Some(selected.to_string());
			} else {
				fields.push((k.clone(), exec.eval(expr).ok().and_then(|v| v.json().ok())));
			}
		}
		Ok(CalloutSelection {
			model: model.context("callout transformation must set model")?,
			fields,
		})
	}
}

fn headers_json(headers: &HeaderMap) -> JsonValue {
	headers
		.keys()
		.map(|name| {
			let value = headers
				.get_all(name)
				.iter()
				.filter_map(|v| v.to_str().ok())
				.join(",");
			(name.as_str().to_string(), JsonValue::String(value))
		})
		.collect::<serde_json::Map<_, _>>()
		.into()
}
