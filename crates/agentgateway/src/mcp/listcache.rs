use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rmcp::model::{
	CacheScope, ClientRequest, ConstString, JsonRpcRequest, ListPromptsRequestMethod,
	ListResourceTemplatesRequestMethod, ListResourcesRequestMethod, ListToolsRequestMethod,
	ResultType, ServerJsonRpcMessage, ServerNotification, ServerResult,
};
use tracing::debug;

use crate::http::expiring_cache::{ExpiringCache, Lookup};
use crate::mcp::handler::list_params_mut;
use crate::mcp::mergestream::Messages;
use crate::mcp::upstream::{IncomingRequestContext, Upstream, UpstreamError};
use crate::store::BackendPolicies;
use crate::types::agent::McpListCache;

const CAPACITY: usize = 1024;

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct ListCacheKey {
	method: String,
	cursor: Option<String>,
	/// The `listCache.key` value for pages only shared between matching requests; `None` for
	/// pages the server marked `public`.
	partition: Option<String>,
}

/// Upstream list pages for one target, stored before any gateway policy is applied.
/// Allocated on first insert.
#[derive(Debug, Clone, Default)]
pub struct ListResponses(Arc<OnceLock<ExpiringCache<ListCacheKey, ServerResult>>>);

impl ListResponses {
	fn lookup(&self, key: &ListCacheKey) -> Lookup<ServerResult> {
		match self.0.get() {
			Some(cache) => cache.lookup(key),
			None => Lookup::Vacant,
		}
	}

	fn remove(&self, key: &ListCacheKey) {
		if let Some(cache) = self.0.get() {
			cache.remove(key);
		}
	}

	fn insert(&self, key: ListCacheKey, value: ServerResult, ttl: Duration) {
		self
			.0
			.get_or_init(|| ExpiringCache::new(CAPACITY))
			.insert(key, value, ttl);
	}
}

#[derive(Debug, Clone, Default)]
pub struct ListCache {
	/// Gates reads and writes. Notifications always invalidate pages shared with other routes.
	pub enabled: bool,
	pub fallback: Option<McpListCache>,
	pub responses: ListResponses,
}

impl ListCache {
	/// Whether a target with `policies` may serve list pages from the cache. A cache hit skips the
	/// upstream call, so policies that decide per request whether that call is allowed must see
	/// every list request.
	pub(crate) fn allowed_by(policies: &BackendPolicies) -> bool {
		let BackendPolicies {
			authorization,
			ext_authz,
			backend_tls: _,
			backend_auth: _,
			a2a: _,
			llm_provider: _,
			llm: _,
			inference_routing: _,
			// Applied by the gateway to every list response, cached or not; pages are cached before
			// filtering.
			mcp_authorization: _,
			mcp_authentication: _,
			// Run on every list response, cached or not; pages are cached before guardrails.
			mcp_guardrails: _,
			http: _,
			tcp: _,
			tunnel: _,
			request_header_modifier: _,
			response_header_modifier: _,
			request_redirect: _,
			url_rewrite: _,
			request_mirror: _,
			transformation: _,
			session_affinity: _,
			health: _,
			activation,
			override_dest: _,
		} = policies;
		// Activation-enabled targets must reach the upstream / pinned-endpoint check on every list
		// request so stale sessions after scale-to-zero return 404 instead of a cached 200 and
		// active list traffic registers demand.
		authorization.as_ref().is_none()
			&& ext_authz.as_ref().is_none()
			&& activation.as_ref().is_none()
	}

	/// Drops the cached pages that a `list_changed` notification from the target invalidates.
	pub(crate) fn observe(&self, message: &ServerJsonRpcMessage) {
		let ServerJsonRpcMessage::Notification(n) = message else {
			return;
		};
		let methods: &[&str] = match &n.notification {
			ServerNotification::ToolListChangedNotification(_) => &[ListToolsRequestMethod::VALUE],
			ServerNotification::PromptListChangedNotification(_) => &[ListPromptsRequestMethod::VALUE],
			ServerNotification::ResourceListChangedNotification(_) => &[
				ListResourcesRequestMethod::VALUE,
				ListResourceTemplatesRequestMethod::VALUE,
			],
			_ => return,
		};
		if let Some(cache) = self.responses.0.get() {
			cache.retain(|key, _| !methods.contains(&key.method.as_str()));
		}
	}

	/// Sends `request` to the target, serving list pages from the cache when possible and caching
	/// them as the server's hint or the `fallback` config allows.
	pub(crate) async fn stream(
		&self,
		target_name: &str,
		con: &Upstream,
		mut request: JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
	) -> Result<Messages, UpstreamError> {
		let Some(params) = list_params_mut(&mut request.request) else {
			return con.generic_stream(target_name, request, ctx).await;
		};
		let cursor = params.as_ref().and_then(|p| p.cursor.clone());
		let partition = self.fallback.as_ref().and_then(|f| {
			let ctx = ctx.clone().with_mcp_target(target_name);
			let exec = ctx.executor();
			let value = exec.eval(&f.key);
			let key = value.as_ref().ok().and_then(|v| v.as_str().ok());
			if key.is_none() {
				debug!("no list cache key for this request");
			}
			key.map(|k| k.into_owned())
		});
		let public = ListCacheKey {
			method: request.request.method().to_string(),
			cursor,
			partition: None,
		};
		let private = partition.map(|p| ListCacheKey {
			partition: Some(p),
			..public.clone()
		});

		let id = request.id.clone();
		let cached = match self.responses.lookup(&public) {
			Lookup::Hit(result) => Some(result),
			// This request was elected to refresh the public entry.
			Lookup::Refresh => None,
			Lookup::Expired | Lookup::Vacant => {
				match private.as_ref().map(|k| self.responses.lookup(k)) {
					Some(Lookup::Hit(result)) => Some(result),
					_ => None,
				}
			},
		};
		if let Some(result) = cached {
			debug!(mcp_target = target_name, method = %public.method, "serving list page from cache");
			return Ok(Messages::from_result(id, result));
		}

		let stream = con.generic_stream(target_name, request, ctx).await?;
		let responses = self.responses.clone();
		let fallback_ttl = self.fallback.as_ref().map(|f| f.ttl);
		let mut keys = Some((public, private));
		Ok(stream.map_server_messages(move |msg| {
			if let ServerJsonRpcMessage::Response(resp) = &msg
				&& resp.id == id
				&& let Some((public, private)) = keys.take()
			{
				match cache_ttl(&resp.result, fallback_ttl) {
					Some((ttl, Scope::Public)) => responses.insert(public, resp.result.clone(), ttl),
					cacheable => {
						// Only a page the server currently marks public may be served to everyone.
						responses.remove(&public);
						if let (Some((ttl, Scope::Partitioned)), Some(private)) = (cacheable, private) {
							responses.insert(private, resp.result.clone(), ttl);
						}
					},
				}
			}
			msg
		}))
	}
}

enum Scope {
	Public,
	Partitioned,
}

/// How long to cache a list page, and who may be served it. The server's hint applies when its
/// `ttlMs` is positive; otherwise, or when it is `private`, the `fallback_ttl` does.
fn cache_ttl(result: &ServerResult, fallback_ttl: Option<Duration>) -> Option<(Duration, Scope)> {
	let (result_type, ttl_ms, scope) = match result {
		ServerResult::ListToolsResult(r) => (&r.result_type, r.ttl_ms, r.cache_scope),
		ServerResult::ListPromptsResult(r) => (&r.result_type, r.ttl_ms, r.cache_scope),
		ServerResult::ListResourcesResult(r) => (&r.result_type, r.ttl_ms, r.cache_scope),
		ServerResult::ListResourceTemplatesResult(r) => (&r.result_type, r.ttl_ms, r.cache_scope),
		ServerResult::ListSkillsResult(r) => (&r.result_type, r.ttl_ms, r.cache_scope),
		_ => return None,
	};
	if result_type.as_ref() == Some(&ResultType::INPUT_REQUIRED) {
		return None;
	}
	let server_ttl = ttl_ms.filter(|t| *t > 0).map(Duration::from_millis);
	let (ttl, scope) = match (server_ttl, scope) {
		(Some(ttl), None | Some(CacheScope::Public)) => (ttl, Scope::Public),
		(server_ttl, _) => {
			let ttl = fallback_ttl?;
			(server_ttl.map_or(ttl, |s| s.min(ttl)), Scope::Partitioned)
		},
	};
	(!ttl.is_zero()).then_some((ttl, scope))
}
