use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::marker::PhantomData;
use std::net::TcpListener as StdTcpListener;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

use ::http::HeaderValue;
use agent_xds::{RejectedConfig, XdsUpdate};
use anyhow::Context;
use arc_swap::ArcSwap;
use futures_core::Stream;
use hashbrown::{Equivalent, HashMap as HbHashMap};
use itertools::Itertools;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tracing::{Level, instrument, warn};

use crate::cel::ContextBuilder;
use crate::http::auth::BackendAuth;
use crate::http::authorization::{HTTPAuthorizationSet, NetworkAuthorizationSet};
use crate::http::backendtls::BackendTLS;
use crate::http::ext_proc::InferenceRouting;
use crate::http::{
	ext_authz, ext_proc, filters, health, oidc, remoteratelimit, retry, substrate, timeout,
};
use crate::llm::policy::ResponseGuard;
use crate::mcp::McpAuthorizationSet;
use crate::proxy::dtrace;
use crate::proxy::httpproxy::PolicyClient;
use crate::store::{BackendPolicy, HasExpressions, PolicyExpressions, RequestPolicy};
use crate::types::agent::{
	A2aPolicy, Backend, BackendKey, BackendTargetRef, BackendTrafficPolicy, BackendWithPolicies,
	Bind, BindKey, BindProtocol, BindSnapshot, FrontendPolicy, JwtAuthentication, Listener,
	ListenerKey, ListenerName, ListenerSet, McpAuthentication, PolicyInheritance, PolicyKey,
	PolicyTarget, Route, RouteBackendReference, RouteGroupKey, RouteKey, RouteName, RouteSet,
	TCPRoute, TCPRouteSet, TargetedPolicy, TrafficPolicy, UDPRoute,
};
use crate::types::agent_xds::Diagnostics;
use crate::types::discovery::NamespacedHostname;
use crate::types::proto::agent::resource::Kind as XdsKind;
use crate::types::proto::agent::{
	Backend as XdsBackend, Bind as XdsBind, Listener as XdsListener, ModelRoute as XdsModelRoute,
	Policy as XdsPolicy, Resource as ADPResource, Route as XdsRoute, TcpRoute as XdsTcpRoute,
};
use crate::types::{agent, frontend};
use crate::*;

#[derive(Debug, Clone)]
enum ResourceKind {
	Policy(PolicyKey),
	Bind(BindKey),
	Route(RouteKey),
	TcpRoute(RouteKey),
	UdpRoute(RouteKey),
	ModelRoute(RouteKey),
	ModelRouter(RouteKey),
	Listener(ListenerKey),
	Backend(ListenerKey),
}

fn xds_resource_kind(resource: &ADPResource) -> &'static str {
	match resource.kind.as_ref() {
		Some(XdsKind::Bind(_)) => "bind",
		Some(XdsKind::Listener(_)) => "listener",
		Some(XdsKind::Route(_)) => "route",
		Some(XdsKind::TcpRoute(_)) => "tcp_route",
		Some(XdsKind::UdpRoute(_)) => "udp_route",
		Some(XdsKind::ModelRoute(_)) => "model_route",
		Some(XdsKind::Backend(_)) => "backend",
		Some(XdsKind::Policy(_)) => "policy",
		Some(XdsKind::Workload(_)) => "workload",
		Some(XdsKind::Service(_)) => "service",
		Some(XdsKind::RouteGroup(_)) => "route_group",
		None => "unknown",
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RouteTarget {
	Listener(ListenerKey),
	Service(NamespacedHostname),
	RouteGroup(RouteGroupKey),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RouteTargetRef<'a> {
	Listener(&'a str),
	Service {
		namespace: &'a str,
		hostname: &'a str,
	},
	RouteGroup(&'a str),
}

impl Equivalent<RouteTarget> for RouteTargetRef<'_> {
	fn equivalent(&self, key: &RouteTarget) -> bool {
		self == &RouteTargetRef::from(key)
	}
}

impl<'a> From<&'a RouteTarget> for RouteTargetRef<'a> {
	fn from(value: &'a RouteTarget) -> Self {
		match value {
			RouteTarget::Listener(listener) => RouteTargetRef::Listener(listener.as_str()),
			RouteTarget::Service(service) => RouteTargetRef::Service {
				namespace: service.namespace.as_str(),
				hostname: service.hostname.as_str(),
			},
			RouteTarget::RouteGroup(route_group) => RouteTargetRef::RouteGroup(route_group.as_str()),
		}
	}
}

#[derive(Debug, Clone)]
pub struct Store {
	ipv6_enabled: bool,
	core_ids: Option<Vec<core_affinity::CoreId>>,
	dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
	oidc_cookie_encoder: Option<crate::http::sessionpersistence::Encoder>,
	binds: HashMap<BindKey, Arc<Bind>>,
	resources: HashMap<Strng, ResourceKind>,

	policies_by_key: HashMap<PolicyKey, Arc<TargetedPolicy>>,
	/// Policies attached to each target, oldest first.
	policies_by_target: hashbrown::HashMap<PolicyTarget, Vec<Arc<TargetedPolicy>>>,

	backends: HashMap<BackendKey, Arc<BackendWithPolicies>>,
	model_routes: HashMap<RouteKey, (ListenerKey, agent::ModelRoute)>,
	model_routers: HashMap<RouteKey, BackendKey>,

	listeners: HashMap<BindKey, Arc<ListenerSet>>,
	http_routes: HbHashMap<RouteTarget, Arc<RouteSet>>,
	tcp_routes: HbHashMap<RouteTarget, Arc<TCPRouteSet>>,
	// Ordered by key, so the first route is the oldest.
	udp_routes: HashMap<ListenerKey, BTreeMap<RouteKey, Arc<UDPRoute>>>,
	listener_change_tx: watch::Sender<u64>,
	listener_change_rx: watch::Receiver<u64>,

	pending: PendingEvents,
}

/// Events for changes that are not published yet. They belong to the store that was changed, so a
/// clone starts without any.
#[derive(Debug, Default)]
struct PendingEvents {
	binds: Vec<BindEvent>,
	listener_changed: bool,
}

impl Clone for PendingEvents {
	fn clone(&self) -> Self {
		Self::default()
	}
}

#[derive(Debug)]
pub enum BindEvent {
	Add(Bind, BindListeners),
	Update(Bind),
	Remove(BindKey),
}

#[derive(Debug)]
pub enum BindListeners {
	Single(StdTcpListener),
	PerCore(HashMap<core_affinity::CoreId, StdTcpListener>),
	Udp(Vec<std::net::UdpSocket>),
}

impl BindListeners {
	fn local_port(&self) -> Option<u16> {
		match self {
			Self::Single(l) => l.local_addr().ok().map(|a| a.port()),
			Self::Udp(s) => s
				.first()
				.and_then(|s| s.local_addr().ok())
				.map(|a| a.port()),
			Self::PerCore(m) => m
				.values()
				.next()
				.and_then(|l| l.local_addr().ok())
				.map(|a| a.port()),
		}
	}
}

#[serde_with::skip_serializing_none]
#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct FrontendPolices {
	pub http: Option<frontend::HTTP>,
	pub tls: Option<frontend::TLS>,
	pub tcp: Option<frontend::TCP>,
	pub network_authorization: Option<NetworkAuthorizationSet>,
	pub network_ext_authz: Option<Arc<ext_authz::ExtAuthz>>,
	pub substrate_egress_actor_resolution: Option<substrate::EgressActorResolution>,
	pub proxy: Option<frontend::Proxy>,
	pub connect: Option<frontend::Connect>,
	pub access_log: Option<frontend::LoggingPolicy>,
	pub tracing: Option<Arc<crate::types::agent::TracingPolicy>>,
	pub access_log_otlp: Option<Arc<crate::types::agent::AccessLogPolicy>>,
	pub metrics_fields: Option<frontend::MetricsFieldsPolicy>,
}

impl FrontendPolices {
	pub fn set_if_empty(&mut self, rule: &FrontendPolicy) {
		match rule {
			FrontendPolicy::HTTP(p) => {
				self.http.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::TLS(p) => {
				self.tls.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::TCP(p) => {
				self.tcp.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::NetworkAuthorization(p) => {
				if let Some(existing) = self.network_authorization.as_mut() {
					existing.merge_rule_set(p.0.clone());
				} else {
					self.network_authorization = Some(NetworkAuthorizationSet::new(vec![p.0.clone()].into()));
				}
			},
			FrontendPolicy::NetworkExtAuthz(p) => {
				self.network_ext_authz.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::SubstrateEgressActorResolution(p) => {
				self
					.substrate_egress_actor_resolution
					.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::Proxy(p) => {
				self.proxy.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::Connect(p) => {
				self.connect.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::AccessLog(p) => {
				if self.access_log.is_none() {
					self.access_log = Some(p.clone());
					self.access_log_otlp = p.access_log_policy.clone();
				}
			},
			FrontendPolicy::Tracing(p) => {
				self.tracing.get_or_insert_with(|| p.clone());
			},
			FrontendPolicy::Metrics(p) => {
				self.metrics_fields.get_or_insert_with(|| p.clone());
			},
		}
	}
	pub fn register_cel_expressions(&self, ctx: &mut ContextBuilder) {
		if let Some(frontend::LoggingPolicy {
			preset: _,
			filter,
			add: fields_add,
			remove: _,
			otlp,
			database,
			access_log_policy: _,
		}) = &self.access_log
		{
			if let Some(f) = filter {
				ctx.register_log_expression(f)
			}
			for (_, v) in fields_add.iter() {
				ctx.register_log_expression(v)
			}
			if let Some(database) = database {
				for (_, v) in database.add.iter() {
					ctx.register_log_expression(v)
				}
			}
			if let Some(otlp) = otlp {
				if let Some(f) = &otlp.filter {
					ctx.register_log_expression(f)
				}
				if let Some(fields) = &otlp.fields {
					for (_, v) in fields.add.iter() {
						ctx.register_log_expression(v)
					}
				}
			}
		}
		if let Some(mf) = &self.metrics_fields {
			for (_, v) in mf.add.iter() {
				ctx.register_log_expression(v)
			}
		}
	}
}

#[serde_with::skip_serializing_none]
#[derive(Default, Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendPolicies {
	pub backend_tls: Option<BackendTLS>,
	pub backend_auth: Option<BackendAuth>,
	pub a2a: Option<A2aPolicy>,
	pub llm_provider: Option<Arc<llm::NamedAIProvider>>,
	pub llm: Option<Arc<llm::Policy>>,
	pub inference_routing: Option<InferenceRouting>,
	pub authorization: BackendPolicy<HTTPAuthorizationSet>,
	pub ext_authz: BackendPolicy<ext_authz::ExtAuthz>,

	pub mcp_authorization: Option<McpAuthorizationSet>,
	pub mcp_authentication: Option<McpAuthentication>,
	pub mcp_guardrails: Option<Arc<crate::mcp::guardrails::McpGuardrails>>,

	pub http: Option<types::backend::HTTP>,
	pub tcp: Option<types::backend::TCP>,
	pub tunnel: Option<types::backend::Tunnel>,

	pub request_header_modifier: Option<filters::HeaderModifier>,
	pub response_header_modifier: BackendPolicy<filters::HeaderModifier>,
	pub request_redirect: Option<filters::RequestRedirect>,
	pub url_rewrite: Option<filters::UrlRewrite>,
	pub request_mirror: Vec<filters::RequestMirror>,
	pub transformation: BackendPolicy<http::transformation_cel::Transformation>,

	pub session_affinity: Option<http::sessionaffinity::Policy>,

	pub health: Option<health::Policy>,

	/// Internal-only override for destination endpoint selection.
	/// Used for stateful MCP routing (session affinity).
	/// Not exposed through config - set programmatically only.
	pub override_dest: Option<std::net::SocketAddr>,
}

impl BackendPolicies {
	// Merges self and other. Other has precedence
	pub fn merge(self, other: BackendPolicies) -> BackendPolicies {
		Self {
			backend_tls: other.backend_tls.or(self.backend_tls),
			backend_auth: other.backend_auth.or(self.backend_auth),
			a2a: other.a2a.or(self.a2a),
			llm_provider: other.llm_provider.or(self.llm_provider),
			llm: match (self.llm, other.llm) {
				(Some(base), Some(more)) => Some(LLMRequestPolicies::merge_llm_policies(&more, &base)),
				(base, more) => more.or(base),
			},
			// Authorization composes to avoid erasing a broader deny
			authorization: match (
				self.authorization.into_arc(),
				other.authorization.into_arc(),
			) {
				(Some(left), Some(right)) => BackendPolicy::from_arc(Arc::new(
					Arc::unwrap_or_clone(left).merge(Arc::unwrap_or_clone(right)),
				)),
				(Some(left), None) => BackendPolicy::from_arc(left),
				(None, Some(right)) => BackendPolicy::from_arc(right),
				(None, None) => BackendPolicy::default(),
			},
			mcp_authorization: match (self.mcp_authorization, other.mcp_authorization) {
				(Some(base), Some(more)) => Some(base.merge(more)),
				(base, more) => more.or(base),
			},
			mcp_authentication: other.mcp_authentication.or(self.mcp_authentication),
			mcp_guardrails: other.mcp_guardrails.or(self.mcp_guardrails),
			inference_routing: other.inference_routing.or(self.inference_routing),
			ext_authz: other.ext_authz.or(self.ext_authz),
			http: other.http.or(self.http),
			tcp: other.tcp.or(self.tcp),
			tunnel: other.tunnel.or(self.tunnel),
			request_header_modifier: other
				.request_header_modifier
				.or(self.request_header_modifier),
			response_header_modifier: other
				.response_header_modifier
				.or(self.response_header_modifier),
			request_redirect: other.request_redirect.or(self.request_redirect),
			url_rewrite: other.url_rewrite.or(self.url_rewrite),
			request_mirror: if other.request_mirror.is_empty() {
				self.request_mirror
			} else {
				other.request_mirror
			},
			transformation: other.transformation.or(self.transformation),
			session_affinity: other.session_affinity.or(self.session_affinity),
			health: other.health.or(self.health),
			override_dest: other.override_dest.or(self.override_dest),
		}
	}
	pub fn build_inference(
		&self,
		client: PolicyClient,
	) -> Option<Box<ext_proc::InferencePoolRouter>> {
		self
			.inference_routing
			.as_ref()
			.map(|inference| Box::new(inference.build(client)))
	}

	pub fn register_cel_expressions(&self, ctx: &mut ContextBuilder) {
		self.authorization.register_expressions(ctx);
		self.ext_authz.register_expressions(ctx);
		self.transformation.register_expressions(ctx);
		if let Some(backend_auth) = self.backend_auth.as_ref() {
			for expr in backend_auth.cel_expressions() {
				ctx.register_expression(expr);
			}
		}
		if let Some(llm) = self.llm.as_ref() {
			for expr in llm.expressions() {
				ctx.register_expression(expr);
			}
		}
		if let Some(health) = self.health.as_ref() {
			health.register_expressions(ctx);
		}
		if let Some(session_affinity) = self.session_affinity.as_ref() {
			session_affinity.register_expressions(ctx);
		}
		if let Some(guardrails) = self.mcp_guardrails.as_ref() {
			for expr in guardrails.expressions() {
				ctx.register_expression(expr);
			}
		}
	}
}

#[serde_with::skip_serializing_none]
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePolicies {
	pub local_rate_limit: RequestPolicy<http::localratelimit::RateLimits>,
	pub concurrency_limit: RequestPolicy<http::concurrencylimit::ConcurrencyLimits>,
	pub remote_rate_limit: RequestPolicy<remoteratelimit::RemoteRateLimit>,
	pub authorization: RequestPolicy<HTTPAuthorizationSet>,
	pub require_authentication: RequestPolicy<http::require_authentication::RequireAuthentication>,
	pub jwt: RequestPolicy<JwtAuthentication>,
	pub oidc: RequestPolicy<oidc::OidcAuthentication>,
	pub basic_auth: RequestPolicy<http::basicauth::BasicAuthentication>,
	pub api_key: RequestPolicy<http::apikey::APIKeyAuthentication>,
	pub ext_authz: RequestPolicy<ext_authz::ExtAuthz>,
	pub substrate_egress: RequestPolicy<substrate::SubstrateEgress>,
	pub substrate_ingress: RequestPolicy<substrate::SubstrateIngress>,
	pub ext_proc: RequestPolicy<ext_proc::ExtProc>,
	pub transformation: RequestPolicy<http::transformation_cel::Transformation>,
	pub csrf: RequestPolicy<http::csrf::Csrf>,
	pub direct_response: RequestPolicy<filters::DirectResponse>,

	pub llm: RequestPolicy<llm::Policy>,
	pub timeout: RequestPolicy<timeout::Policy>,
	pub retry: RequestPolicy<retry::Policy>,
	pub delay: RequestPolicy<http::delay::Policy>,

	pub request_header_modifier: RequestPolicy<filters::HeaderModifier>,
	pub response_header_modifier: RequestPolicy<filters::HeaderModifier>,
	pub request_redirect: RequestPolicy<filters::RequestRedirect>,
	pub url_rewrite: RequestPolicy<filters::UrlRewrite>,
	pub hostname_rewrite: RequestPolicy<agent::HostRedirectOverride>,
	pub request_mirror: RequestPolicy<Vec<filters::RequestMirror>>,
	pub cors: RequestPolicy<http::cors::Cors>,
	pub buffer: RequestPolicy<http::buffer::Buffer>,
	pub compression: RequestPolicy<http::compression::Compression>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPolicies {
	pub cors: RequestPolicy<http::cors::Cors>,
	pub ext_proc: RequestPolicy<ext_proc::ExtProc>,
	pub oidc: RequestPolicy<oidc::OidcAuthentication>,
	pub jwt: RequestPolicy<JwtAuthentication>,
	pub authorization: RequestPolicy<HTTPAuthorizationSet>,
	pub require_authentication: RequestPolicy<http::require_authentication::RequireAuthentication>,
	pub ext_authz: RequestPolicy<ext_authz::ExtAuthz>,
	pub transformation: RequestPolicy<http::transformation_cel::Transformation>,
	pub basic_auth: RequestPolicy<http::basicauth::BasicAuthentication>,
	pub api_key: RequestPolicy<http::apikey::APIKeyAuthentication>,
	pub buffer: RequestPolicy<http::buffer::Buffer>,
}

enum AuthOverlap {
	ApiKey,
	BasicAuth,
	Jwt,
}

impl AuthOverlap {
	fn warning(self, listener: &str, route: &RouteName) -> String {
		let policy = match self {
			Self::ApiKey => "apiKey",
			Self::BasicAuth => "basicAuth",
			Self::Jwt => "jwtAuth",
		};
		let advice = match self {
			Self::Jwt => {
				"Set preserveToken: true on the gateway jwtAuth policy for independent validation."
					.to_owned()
			},
			Self::ApiKey | Self::BasicAuth => format!(
				"Use separate credential locations for independent checks. If gateway validation alone is sufficient, set requireAuthentication: [{policy}] before removing the route policy."
			),
		};
		let name = match route.namespace.as_str() {
			"" | "default" | "internal" => route.name.to_string(),
			ns => format!("{ns}/{}", route.name),
		};
		format!(
			"listener '{listener}' removes verified credentials before route '{name}' can read them for {policy}. A strict policy may reject these requests. {advice}"
		)
	}
}

impl GatewayPolicies {
	fn auth_overlaps(&self, route: &RoutePolicies) -> Vec<AuthOverlap> {
		let mut overlaps = Vec::new();
		if self.api_key.iter().any(|g| {
			route
				.api_key
				.iter()
				.any(|r| g.pol.location.overlaps_removal(&r.pol.location))
		}) {
			overlaps.push(AuthOverlap::ApiKey);
		}
		if self.basic_auth.iter().any(|g| {
			route.basic_auth.iter().any(|r| {
				g.pol
					.authorization_location
					.overlaps_removal(&r.pol.authorization_location)
			})
		}) {
			overlaps.push(AuthOverlap::BasicAuth);
		}
		if route.jwt.iter().any(|r| {
			r.pol.mcp.is_none()
				&& self
					.jwt
					.iter()
					.any(|g| g.pol.jwt.removes_token_read_by(&r.pol.jwt))
		}) {
			overlaps.push(AuthOverlap::Jwt);
		}
		overlaps
	}

	pub fn iter(&self) -> impl Iterator<Item = &dyn PolicyExpressions> {
		[
			&self.cors as &dyn PolicyExpressions,
			&self.ext_proc as &dyn PolicyExpressions,
			&self.oidc as &dyn PolicyExpressions,
			&self.jwt as &dyn PolicyExpressions,
			&self.authorization as &dyn PolicyExpressions,
			&self.require_authentication as &dyn PolicyExpressions,
			&self.ext_authz as &dyn PolicyExpressions,
			&self.transformation as &dyn PolicyExpressions,
			&self.basic_auth as &dyn PolicyExpressions,
			&self.api_key as &dyn PolicyExpressions,
		]
		.into_iter()
	}

	pub fn register_cel_expressions(&self, ctx: &mut ContextBuilder) {
		for policy in self.iter() {
			policy.register_expressions(ctx);
		}
	}
}

impl RoutePolicies {
	pub fn iter(&self) -> impl Iterator<Item = &dyn PolicyExpressions> {
		[
			&self.local_rate_limit as &dyn PolicyExpressions,
			&self.concurrency_limit as &dyn PolicyExpressions,
			&self.remote_rate_limit as &dyn PolicyExpressions,
			&self.authorization as &dyn PolicyExpressions,
			&self.require_authentication as &dyn PolicyExpressions,
			&self.jwt as &dyn PolicyExpressions,
			&self.oidc as &dyn PolicyExpressions,
			&self.basic_auth as &dyn PolicyExpressions,
			&self.api_key as &dyn PolicyExpressions,
			&self.ext_authz as &dyn PolicyExpressions,
			&self.substrate_egress as &dyn PolicyExpressions,
			&self.substrate_ingress as &dyn PolicyExpressions,
			&self.ext_proc as &dyn PolicyExpressions,
			&self.transformation as &dyn PolicyExpressions,
			&self.csrf as &dyn PolicyExpressions,
			&self.direct_response as &dyn PolicyExpressions,
			&self.llm as &dyn PolicyExpressions,
			&self.request_header_modifier as &dyn PolicyExpressions,
			&self.response_header_modifier as &dyn PolicyExpressions,
			&self.retry as &dyn PolicyExpressions,
			&self.delay as &dyn PolicyExpressions,
			&self.request_redirect as &dyn PolicyExpressions,
			&self.url_rewrite as &dyn PolicyExpressions,
			&self.cors as &dyn PolicyExpressions,
			&self.buffer as &dyn PolicyExpressions,
			&self.compression as &dyn PolicyExpressions,
		]
		.into_iter()
	}

	pub fn register_cel_expressions(&self, ctx: &mut ContextBuilder) {
		for policy in self.iter() {
			policy.register_expressions(ctx);
		}
	}
}

#[derive(Debug, Default, Clone)]
pub struct LLMRequestPolicies {
	pub local_rate_limit: Option<Arc<http::localratelimit::RateLimits>>,
	pub remote_rate_limit: Option<Arc<http::remoteratelimit::RemoteRateLimit>>,
	pub llm: Option<Arc<llm::Policy>>,
}

impl LLMRequestPolicies {
	pub fn merge_backend_policies(
		self: Arc<Self>,
		be: Option<Arc<llm::Policy>>,
	) -> Arc<LLMRequestPolicies> {
		let Some(be) = be else { return self };
		let mut route_policies = Arc::unwrap_or_clone(self);
		let Some(re) = route_policies.llm.take() else {
			route_policies.llm = Some(be);
			return Arc::new(route_policies);
		};

		route_policies.llm = Some(Self::merge_llm_policies(&be, &re));
		Arc::new(route_policies)
	}

	fn merge_llm_policies(
		preferred: &Arc<llm::Policy>,
		fallback: &Arc<llm::Policy>,
	) -> Arc<llm::Policy> {
		// Preferred aliases replace fallback aliases entirely (consistent with defaults/overrides).
		let (merged_aliases, merged_wildcard_patterns) = if preferred.model_aliases.is_empty() {
			(
				fallback.model_aliases.clone(),
				Arc::clone(&fallback.wildcard_patterns),
			)
		} else {
			(
				preferred.model_aliases.clone(),
				Arc::clone(&preferred.wildcard_patterns),
			)
		};

		Arc::new(llm::Policy {
			prompt_guard: preferred
				.prompt_guard
				.clone()
				.or_else(|| fallback.prompt_guard.clone()),
			defaults: preferred
				.defaults
				.clone()
				.or_else(|| fallback.defaults.clone()),
			overrides: preferred
				.overrides
				.clone()
				.or_else(|| fallback.overrides.clone()),
			transformations: preferred
				.transformations
				.clone()
				.or_else(|| fallback.transformations.clone()),
			final_transformations: preferred
				.final_transformations
				.clone()
				.or_else(|| fallback.final_transformations.clone()),
			prompts: preferred
				.prompts
				.clone()
				.or_else(|| fallback.prompts.clone()),
			model_aliases: merged_aliases,
			wildcard_patterns: merged_wildcard_patterns,
			prompt_caching: preferred
				.prompt_caching
				.clone()
				.or_else(|| fallback.prompt_caching.clone()),
			routes: if preferred.routes.is_empty() {
				fallback.routes.clone()
			} else {
				preferred.routes.clone()
			},
		})
	}
}

#[derive(Debug, Default)]
pub struct LLMResponsePolicies {
	pub local_rate_limit: Vec<http::localratelimit::ChargedBucket>,
	pub remote_rate_limit: Option<http::remoteratelimit::LLMResponseAmend>,
	pub request_traceparent: Option<HeaderValue>,
	pub prompt_guard: Vec<ResponseGuard>,
	pub streaming_prompt_guard_enabled: bool,
}

impl Default for Store {
	fn default() -> Self {
		Self::with_ipv6_enabled(true)
	}
}

// RoutePath describes the objects traversed to reach the given route.
#[derive(Debug, Clone)]
pub struct RoutePath<'a> {
	pub listener: &'a ListenerName,
	// the originally intended service, pre-routing
	pub service: Option<&'a NamespacedHostname>,
	pub routes: Vec<&'a RouteName>,
	pub route_inlines: Vec<&'a [TrafficPolicy]>,
}

impl Store {
	fn bind_listener_single(address: std::net::SocketAddr) -> anyhow::Result<StdTcpListener> {
		let listener =
			StdTcpListener::bind(address).with_context(|| format!("bind listener for {address}"))?;
		listener
			.set_nonblocking(true)
			.with_context(|| format!("set nonblocking on {address}"))?;
		Ok(listener)
	}

	fn bind_listener_per_core(
		core_ids: &[core_affinity::CoreId],
		address: std::net::SocketAddr,
	) -> anyhow::Result<HashMap<core_affinity::CoreId, StdTcpListener>> {
		let domain = if address.is_ipv4() {
			socket2::Domain::IPV4
		} else {
			socket2::Domain::IPV6
		};
		let mut listeners = HashMap::with_capacity(core_ids.len());
		for &core_id in core_ids {
			let socket = socket2::Socket::new(domain, socket2::Type::STREAM, None)
				.with_context(|| format!("create listener for {address} on core {}", core_id.id))?;
			#[cfg(target_family = "unix")]
			socket.set_reuse_port(true)?;
			socket
				.bind(&address.into())
				.with_context(|| format!("bind listener for {address} on core {}", core_id.id))?;
			socket
				.listen(1024)
				.with_context(|| format!("listen on {address} on core {}", core_id.id))?;
			let listener: StdTcpListener = socket.into();
			listener
				.set_nonblocking(true)
				.with_context(|| format!("set nonblocking on {address} on core {}", core_id.id))?;
			listeners.insert(core_id, listener);
		}
		Ok(listeners)
	}

	/// Opens one UDP socket per CPU on the same port. The kernel hashes each client address to
	/// one socket, so all of a session's datagrams arrive on the same receive loop.
	fn bind_udp_sockets(
		mut address: std::net::SocketAddr,
	) -> anyhow::Result<Vec<std::net::UdpSocket>> {
		let count = if cfg!(target_family = "unix") {
			std::thread::available_parallelism().map_or(1, |n| n.get())
		} else {
			1
		};
		let mut sockets = Vec::with_capacity(count);
		for _ in 0..count {
			let socket = socket2::Socket::new(
				socket2::Domain::for_address(address),
				socket2::Type::DGRAM,
				None,
			)
			.with_context(|| format!("create udp socket for {address}"))?;
			#[cfg(target_family = "unix")]
			socket.set_reuse_port(true)?;
			socket
				.bind(&address.into())
				.with_context(|| format!("bind udp socket for {address}"))?;
			socket
				.set_nonblocking(true)
				.with_context(|| format!("set nonblocking on {address}"))?;
			let socket: std::net::UdpSocket = socket.into();
			// With port 0, the remaining sockets must join the port the first one was given.
			address.set_port(socket.local_addr()?.port());
			sockets.push(socket);
		}
		Ok(sockets)
	}

	fn bind_listeners(
		&self,
		address: std::net::SocketAddr,
		protocol: BindProtocol,
	) -> anyhow::Result<BindListeners> {
		if protocol == BindProtocol::udp {
			return Ok(BindListeners::Udp(Self::bind_udp_sockets(address)?));
		}
		match self.core_ids.as_deref() {
			Some(core_ids) => Ok(BindListeners::PerCore(Self::bind_listener_per_core(
				core_ids, address,
			)?)),
			None => Ok(BindListeners::Single(Self::bind_listener_single(address)?)),
		}
	}

	pub fn with_ipv6_enabled(ipv6_enabled: bool) -> Self {
		Self::new(
			ipv6_enabled,
			crate::ThreadingMode::Multithreaded,
			Default::default(),
			None,
		)
	}

	pub fn new(
		ipv6_enabled: bool,
		threading_mode: crate::ThreadingMode,
		dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
		oidc_cookie_encoder: Option<crate::http::sessionpersistence::Encoder>,
	) -> Self {
		let (listener_change_tx, listener_change_rx) = watch::channel(0);
		Self {
			ipv6_enabled,
			dynamic_ca_cert_cache,
			oidc_cookie_encoder,
			core_ids: match threading_mode {
				crate::ThreadingMode::Multithreaded => None,
				crate::ThreadingMode::ThreadPerCore => {
					Some(core_affinity::get_core_ids().unwrap_or_default())
				},
			},
			binds: Default::default(),
			resources: Default::default(),
			policies_by_key: Default::default(),
			policies_by_target: Default::default(),
			backends: Default::default(),
			model_routes: Default::default(),
			model_routers: Default::default(),
			listeners: Default::default(),
			http_routes: Default::default(),
			tcp_routes: Default::default(),
			udp_routes: Default::default(),
			listener_change_tx,
			listener_change_rx,
			pending: Default::default(),
		}
	}

	fn listener_target_ref(listener: &ListenerKey) -> RouteTargetRef<'_> {
		RouteTargetRef::Listener(listener.as_str())
	}

	fn service_target_ref(service: &NamespacedHostname) -> RouteTargetRef<'_> {
		RouteTargetRef::Service {
			namespace: service.namespace.as_str(),
			hostname: service.hostname.as_str(),
		}
	}

	fn route_group_target_ref(route_group: &RouteGroupKey) -> RouteTargetRef<'_> {
		RouteTargetRef::RouteGroup(route_group.as_str())
	}

	pub fn get_listener_routes(&self, listener: &ListenerKey) -> Option<Arc<RouteSet>> {
		self
			.http_routes
			.get(&Self::listener_target_ref(listener))
			.cloned()
	}

	pub fn get_listener_tcp_routes(&self, listener: &ListenerKey) -> Option<Arc<TCPRouteSet>> {
		self
			.tcp_routes
			.get(&Self::listener_target_ref(listener))
			.cloned()
	}

	pub fn get_listener_udp_route(&self, listener: &ListenerKey) -> Option<Arc<UDPRoute>> {
		self
			.udp_routes
			.get(listener)
			.and_then(|routes| routes.values().next())
			.cloned()
	}

	pub fn subscribe_listener_changes(&self) -> watch::Receiver<u64> {
		self.listener_change_rx.clone()
	}

	pub fn get_bind_listener(&self, bind: &BindKey, listener: &ListenerKey) -> Option<Arc<Listener>> {
		self
			.listeners
			.get(bind)
			.and_then(|listeners| listeners.inner.get(listener).cloned())
	}

	fn serving_listener_changed(old: &ListenerSet, new: &ListenerSet) -> bool {
		new.iter().any(|listener| {
			old
				.get(&listener.key)
				.is_some_and(|old_listener| !old_listener.serving_eq(listener))
		}) || old.iter().any(|listener| !new.contains(&listener.key))
	}

	fn insert_http_route_target(&mut self, target: RouteTarget, route: Route) {
		let routes = self
			.http_routes
			.entry(target)
			.or_insert_with(|| Arc::new(RouteSet::default()));
		Arc::make_mut(routes).insert(route);
	}

	fn model_router_backend_name(listener: &ListenerKey) -> Strng {
		strng::format!("llm:router:{listener}")
	}

	fn model_router_backend_key(listener: &ListenerKey) -> BackendKey {
		strng::format!("/{}", Self::model_router_backend_name(listener))
	}

	fn model_router_route_key(listener: &ListenerKey) -> RouteKey {
		strng::format!("llm:request:{listener}")
	}

	fn rebuild_model_router(&mut self, listener: &ListenerKey, router_key: &str) {
		let implicit_route = router_key.is_empty();
		let (backend_name, backend_key) = if implicit_route {
			(
				Self::model_router_backend_name(listener),
				Self::model_router_backend_key(listener),
			)
		} else {
			(
				strng::new(router_key.trim_start_matches('/')),
				strng::new(router_key),
			)
		};
		if implicit_route {
			self.remove_http_route(&Self::model_router_route_key(listener));
		}
		self.remove_backend(backend_key.clone());
		if !implicit_route
			&& !self
				.model_routers
				.values()
				.any(|declared_key| declared_key == router_key)
		{
			return;
		}

		let mut models = Vec::new();
		let mut virtual_models = Vec::new();
		for (_, model_route) in self
			.model_routes
			.values()
			.filter(|(model_listener, model_route)| {
				model_route.router_key == router_key && (!implicit_route || model_listener == listener)
			})
			.sorted_by_key(|(_, model_route)| model_route.key.clone())
		{
			match &model_route.kind {
				agent::ModelRouteKind::Concrete(model) => models.push(model.clone()),
				agent::ModelRouteKind::Virtual(model) => virtual_models.push(model.clone()),
			}
		}

		// Most specific patterns first, so a wildcard does not shadow exact or prefix matches.
		models.sort_by_key(|model| {
			std::cmp::Reverse(crate::llm::model_router::model_match_specificity(
				&model.name,
			))
		});

		if implicit_route && models.is_empty() && virtual_models.is_empty() {
			return;
		}

		self.insert_backend(
			backend_key.clone(),
			BackendWithPolicies {
				backend: Backend::LLMRouter(
					agent::ResourceName::new(backend_name, strng::EMPTY),
					Arc::new(crate::llm::model_router::ModelRouter::new(
						models,
						virtual_models,
					)),
				),
				inline_policies: vec![],
			},
		);
		if !implicit_route {
			return;
		}
		self.insert_http_route_target(
			RouteTarget::Listener(listener.clone()),
			Route {
				key: Self::model_router_route_key(listener),
				service_key: None,
				service_port: 0,
				name: RouteName {
					name: strng::new("llm:request"),
					namespace: strng::new("internal"),
					rule_name: None,
					kind: None,
				},
				hostnames: vec![],
				matches: crate::llm::model_router::serving_route_matches(),
				backends: vec![RouteBackendReference {
					weight: 1,
					target: agent::BackendReference::Backend(backend_key).into(),
					inline_policies: vec![],
				}],
				llm_router: None,
				inline_policies: vec![],
			},
		);
	}

	fn insert_tcp_route_target(&mut self, target: RouteTarget, route: TCPRoute) {
		let routes = self
			.tcp_routes
			.entry(target)
			.or_insert_with(|| Arc::new(TCPRouteSet::default()));
		Arc::make_mut(routes).insert(route);
	}

	fn upsert_bind(&mut self, key: BindKey, mut bind: Bind) -> anyhow::Result<()> {
		debug!(bind=%bind.key, "insert bind");
		let old_bind = self.binds.get(&key).cloned();

		// Capture (rather than swallow) any OS bind failure so callers can decide whether it
		// is fatal. The bind is still recorded below so routing lookups (find_bind, etc.)
		// remain consistent regardless of the caller's error handling.
		let mut bind_error = None;
		let was_internal = old_bind
			.as_deref()
			.is_some_and(|old| old.mode == agent::BindMode::Internal);
		let transitioning_to_internal = old_bind
			.as_deref()
			.is_some_and(|old| old.mode != agent::BindMode::Internal)
			&& bind.mode == agent::BindMode::Internal;
		// UDP binds use a different socket type, so moving to or from UDP replaces the socket.
		let address_changed = old_bind.as_deref().is_some_and(|old| {
			old.address != bind.address
				|| (old.protocol == BindProtocol::udp) != (bind.protocol == BindProtocol::udp)
		});
		let active_config_changed = old_bind.as_deref().is_some_and(|old| {
			old.mode == agent::BindMode::Standard
				&& bind.mode == agent::BindMode::Standard
				&& !address_changed
				&& old != &bind
		});

		// A bind's key is stable across mode changes. Explicitly stop the accept loop when
		// an existing bind becomes internal; merely replacing the stored Bind leaves the
		// Gateway's listener task running. Address changes with a stable key likewise need
		// to replace the old socket.
		if transitioning_to_internal || (address_changed && !was_internal) {
			self.pending.binds.push(BindEvent::Remove(key.clone()));
		}

		let listeners = if bind.mode == agent::BindMode::Internal {
			// Internal binds are routing-only; they never open an OS socket and thus never
			// emit a BindEvent::Add (which is what spawns the accept loop). They are still
			// inserted into `self.binds` below so find_bind/find_bind_by_port and in-process
			// re-entry via proxy_bind can reach them.
			debug!(bind=%key, "internal bind; not opening a listener socket");
			None
		} else if old_bind.is_some() && !was_internal && !address_changed {
			None
		} else {
			match self.bind_listeners(bind.address, bind.protocol) {
				Ok(listeners) => {
					// When port 0 is used, update the address with the actual bound port.
					if bind.address.port() == 0
						&& let Some(actual_port) = listeners.local_port()
					{
						bind.address.set_port(actual_port);
					}
					Some(listeners)
				},
				Err(err) => {
					bind_error = Some(err);
					None
				},
			}
		};
		self.binds.insert(key.clone(), Arc::new(bind.clone()));
		if let Some(listeners) = listeners {
			self.pending.binds.push(BindEvent::Add(bind, listeners));
		} else if active_config_changed {
			self.pending.binds.push(BindEvent::Update(bind));
		}
		if let Some(err) = bind_error {
			return Err(err.context(format!("bind {key}")));
		}
		Ok(())
	}

	/// Returns policies oldest first for consumers where the first policy wins.
	fn policies_for_target_oldest_first<Q>(
		&self,
		target: &Q,
	) -> impl DoubleEndedIterator<Item = &Arc<TargetedPolicy>> + use<'_, Q>
	where
		Q: Hash + Equivalent<PolicyTarget> + ?Sized,
	{
		self.policies_by_target.get(target).into_iter().flatten()
	}

	/// Returns policies newest first for route merging, where later policies overwrite earlier ones.
	fn policies_for_target_newest_first<Q>(
		&self,
		target: &Q,
	) -> impl DoubleEndedIterator<Item = &Arc<TargetedPolicy>> + use<'_, Q>
	where
		Q: Hash + Equivalent<PolicyTarget> + ?Sized,
	{
		self.policies_for_target_oldest_first(target).rev()
	}

	/// Returns policies attached to a listener and its parents, most specific level first
	/// (listener, ListenerSet listener, ListenerSet, Gateway port, Gateway) and oldest first
	/// within each level.
	fn listener_policies_oldest_first<'a>(
		&'a self,
		name: &'a ListenerName,
		port: Option<u16>,
	) -> impl DoubleEndedIterator<Item = &'a Arc<TargetedPolicy>> {
		[
			Some(name.as_listener_target_ref()),
			name.as_listenerset_listener_target_ref(),
			name.as_listenerset_target_ref(),
			port.map(|port| PolicyTargetRef::Gateway {
				gateway_name: name.gateway_name.as_ref(),
				gateway_namespace: name.gateway_namespace.as_ref(),
				listener_name: None,
				port: Some(port),
			}),
			Some(name.as_gateway_target_ref()),
		]
		.into_iter()
		.flatten()
		.flat_map(move |target| self.policies_for_target_oldest_first(&target))
	}

	pub fn route_policies(&self, path: &RoutePath<'_>) -> RoutePolicies {
		let listener_name = &path.listener;

		// Route policy fields are merged with last-writer-wins semantics. Visit policies at
		// each attachment level newest first so the oldest policy is applied last and wins.
		let mut route_rules = Vec::new();
		for (idx, route) in path.routes.iter().enumerate() {
			route_rules.extend(
				self
					.policies_for_target_newest_first(&route.as_route_target_ref())
					.filter_map(|p| {
						p.policy
							.as_traffic_route_phase()
							.map(|inner| (p.inheritance, inner))
					}),
			);
			route_rules.extend(
				self
					.policies_for_target_newest_first(&route.as_route_rule_target_ref())
					.filter_map(|p| {
						p.policy
							.as_traffic_route_phase()
							.map(|inner| (p.inheritance, inner))
					}),
			);
			if let Some(inline) = path.route_inlines.get(idx) {
				route_rules.extend(inline.iter().map(|p| (PolicyInheritance::Default, p)));
			}
		}

		let shared_rules =
			self
				.listener_policies_oldest_first(listener_name, None)
				.rev()
				.chain(path.service.into_iter().flat_map(|service| {
					self.policies_for_target_newest_first(&service.as_policy_target_ref())
				}))
				.filter_map(|p| {
					p.policy
						.as_traffic_route_phase()
						.map(|inner| (p.inheritance, inner))
				});

		let rules = shared_rules.chain(route_rules);

		let mut authz = Vec::new();
		let mut authz_locked = false;
		let mut pol = RoutePolicies::default();
		for (inheritance, rule) in rules {
			let lock_inheritance = inheritance == PolicyInheritance::Override;
			match rule {
				TrafficPolicy::LocalRateLimit(p) => {
					pol
						.local_rate_limit
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::ConcurrencyLimit(p) => {
					pol
						.concurrency_limit
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::ExtAuthz(p) => {
					pol.ext_authz.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::ExtProc(p) => {
					pol.ext_proc.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::RemoteRateLimit(p) => {
					pol
						.remote_rate_limit
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::JwtAuth(p) => {
					pol.jwt.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Oidc(p) => {
					pol.oidc.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::BasicAuth(p) => {
					pol.basic_auth.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::APIKey(p) => {
					pol.api_key.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Transformation(p) => {
					pol
						.transformation
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Authorization(p) => {
					if !authz_locked {
						authz.push(p.clone().0);
						authz_locked = lock_inheritance;
					}
				},
				TrafficPolicy::AI(p) => {
					pol
						.llm
						.merge_with_inheritance(&RequestPolicy::single_arc(p.clone()), lock_inheritance);
				},
				TrafficPolicy::Csrf(p) => {
					pol.csrf.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::RequireAuthentication(p) => {
					pol
						.require_authentication
						.merge_with_inheritance(p, lock_inheritance);
				},

				TrafficPolicy::Timeout(p) => {
					pol
						.timeout
						.merge_with_inheritance(&RequestPolicy::single(p.clone()), lock_inheritance);
				},
				TrafficPolicy::Retry(p) => {
					pol
						.retry
						.merge_with_inheritance(&RequestPolicy::single(p.clone()), lock_inheritance);
				},
				TrafficPolicy::Delay(p) => {
					pol
						.delay
						.merge_with_inheritance(&RequestPolicy::single(p.clone()), lock_inheritance);
				},
				TrafficPolicy::RequestHeaderModifier(p) => {
					pol
						.request_header_modifier
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::ResponseHeaderModifier(p) => {
					pol
						.response_header_modifier
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::RequestRedirect(p) => {
					pol
						.request_redirect
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::UrlRewrite(p) => {
					pol.url_rewrite.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::HostRewrite(p) => {
					pol
						.hostname_rewrite
						.merge_with_inheritance(&RequestPolicy::single(*p), lock_inheritance);
				},
				TrafficPolicy::RequestMirror(p) => {
					pol
						.request_mirror
						.merge_with_inheritance(&RequestPolicy::single(p.clone()), lock_inheritance);
				},
				TrafficPolicy::DirectResponse(p) => {
					pol
						.direct_response
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::CORS(p) => {
					pol.cors.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Buffer(p) => {
					pol.buffer.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Compression(p) => {
					pol.compression.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::SubstrateIngress(p) => {
					pol
						.substrate_ingress
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::SubstrateEgress(p) => {
					pol
						.substrate_egress
						.merge_with_inheritance(p, lock_inheritance);
				},
			}
		}
		if !authz.is_empty() {
			pol.authorization = RequestPolicy::single(HTTPAuthorizationSet::new(
				crate::http::authorization::RuleSets::from_arcs(authz),
			));
		}
		dtrace::trace(|t| {
			let s = serde_json::to_value(&pol).unwrap_or_default();
			t.selected_policies("route", s)
		});

		pol
	}

	pub fn gateway_policies(&self, bind: &BindKey, listener: &Listener) -> GatewayPolicies {
		let name = &listener.name;
		// The serving listener may be a snapshot from connection setup; use the current inline policies.
		let current = self.get_bind_listener(bind, &listener.key);
		let inline = current
			.as_deref()
			.map_or(&listener.inline_policies, |l| &l.inline_policies);
		// Gateway policy fields are merged with last-writer-wins semantics, walking from the least
		// specific attachment level to the most specific one, and newest first within each level so
		// the oldest policy wins. Listener inline policies are applied last.
		let attached = self
			.listener_policies_oldest_first(name, None)
			.rev()
			.filter_map(|p| {
				p.policy
					.as_traffic_gateway_phase()
					.map(|inner| (p.inheritance, inner))
			});
		let rules = attached.chain(inline.iter().map(|p| (PolicyInheritance::Default, p)));

		let mut authz = Vec::new();
		let mut authz_locked = false;
		let mut pol = GatewayPolicies::default();
		for (inheritance, rule) in rules {
			let lock_inheritance = inheritance == PolicyInheritance::Override;
			match rule {
				TrafficPolicy::CORS(p) => {
					pol.cors.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Oidc(p) => {
					pol.oidc.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::JwtAuth(p) => {
					pol.jwt.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::BasicAuth(p) => {
					pol.basic_auth.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::APIKey(p) => {
					pol.api_key.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::RequireAuthentication(p) => {
					pol
						.require_authentication
						.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Authorization(p) => {
					if !authz_locked {
						authz.push(p.clone().0);
						authz_locked = lock_inheritance;
					}
				},
				TrafficPolicy::ExtAuthz(p) => {
					pol.ext_authz.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::ExtProc(p) => {
					pol.ext_proc.merge_with_inheritance(p, lock_inheritance);
				},
				TrafficPolicy::Transformation(p) => {
					pol
						.transformation
						.merge_with_inheritance(p, lock_inheritance);
				},
				other => {
					warn!("unexpected gateway policy: {:?}", other);
				},
			}
		}
		if !authz.is_empty() {
			pol.authorization = RequestPolicy::single(HTTPAuthorizationSet::new(
				crate::http::authorization::RuleSets::from_arcs(authz),
			));
		}
		dtrace::trace(|t| {
			let s = serde_json::to_value(&pol).unwrap_or_default();
			t.selected_policies("gateway", s)
		});

		pol
	}

	pub(crate) fn auth_policy_overlap_warnings(&self, binds: &HashSet<BindKey>) -> Vec<String> {
		let mut warnings = Vec::new();
		for key in binds {
			let Some(listeners) = self.listeners.get(key) else {
				continue;
			};
			for listener in listeners.iter() {
				let Some(routes) = self.get_listener_routes(&listener.key) else {
					continue;
				};
				let gateway = self.gateway_policies(key, listener);
				if gateway.api_key.is_empty() && gateway.basic_auth.is_empty() && gateway.jwt.is_empty() {
					continue;
				}
				for route in routes.iter() {
					let mut backends = route.backends.iter().filter(|b| b.weight > 0).peekable();
					if backends.peek().is_some()
						&& backends.all(|b| matches!(b.target, agent::RouteBackendTarget::RouteGroup(_)))
					{
						continue;
					}
					let policies = self.route_policies(&RoutePath {
						listener: &listener.name,
						service: route.service_key.as_ref(),
						routes: vec![&route.name],
						route_inlines: vec![&route.inline_policies],
					});
					for overlap in gateway.auth_overlaps(&policies) {
						warnings.push(overlap.warning(&listener.name.listener_name, &route.name));
					}
				}
			}
		}
		warnings.sort();
		warnings.dedup();
		warnings
	}

	// sub_backend_policies looks up the sub-backends policies. Generally, these will be queried separately
	// from the primary backend policies and then merged, just due to the lifecycle of when the sub-backend
	// is selected.
	pub fn sub_backend_policies(
		&self,
		sub_backend: BackendTargetRef,
		inline_policies: Option<&[BackendTrafficPolicy]>,
	) -> BackendPolicies {
		self.internal_backend_policies(
			"subBackend",
			None,
			Some(sub_backend),
			if let Some(s) = &inline_policies {
				std::slice::from_ref(s)
			} else {
				&[]
			},
			None,
			&[],
		)
	}

	// inline_backend_policies flattens out a list of inline policies,
	pub fn inline_backend_policies(
		&self,
		inline_policies: &[BackendTrafficPolicy],
	) -> BackendPolicies {
		self.internal_backend_policies(
			"inlineBackend",
			None,
			None,
			std::slice::from_ref(&inline_policies),
			None,
			&[],
		)
	}

	pub fn backend_policies(
		&self,
		backend: BackendTargetRef,
		inline_policies: &[&[BackendTrafficPolicy]],
		path: Option<RoutePath>,
	) -> BackendPolicies {
		let phase = match backend {
			BackendTargetRef::Backend {
				section: Some(_), ..
			}
			| BackendTargetRef::Service { port: Some(_), .. } => "subBackend",
			_ => "backend",
		};
		self.internal_backend_policies(
			phase,
			Some(backend.strip_section()),
			Some(backend.clone()),
			inline_policies,
			path.as_ref().map(|p| p.listener),
			path.as_ref().map(|p| p.routes.as_slice()).unwrap_or(&[]),
		)
	}

	#[allow(clippy::too_many_arguments)]
	fn internal_backend_policies(
		&self,
		phase: &str,
		// backend with section stripped, always
		backend: Option<BackendTargetRef>,
		// backend with section retained.
		// Note this differs from other types, where just one is passed in and we strip them
		sub_backend: Option<BackendTargetRef>,
		inline_policies: &[&[BackendTrafficPolicy]],
		gateway: Option<&ListenerName>,
		routes: &[&RouteName],
	) -> BackendPolicies {
		// Collect route policies across the full delegation chain, child (most specific) first.
		// For each route: rule-level before route-level, matching route_policies() ordering.
		let mut route_based_policies = Vec::new();
		for route in routes.iter().rev() {
			route_based_policies
				.extend(self.policies_for_target_oldest_first(&route.as_route_rule_target_ref()));
			route_based_policies
				.extend(self.policies_for_target_oldest_first(&route.as_route_target_ref()));
		}

		// Route chain (child->parent) > SubBackend > Backend/Service > Listener and its parents
		let rules = route_based_policies
			.into_iter()
			.chain(sub_backend.into_iter().flat_map(|target| {
				self.policies_for_target_oldest_first(&PolicyTargetRef::Backend(target))
			}))
			.chain(backend.into_iter().flat_map(|target| {
				self.policies_for_target_oldest_first(&PolicyTargetRef::Backend(target))
			}))
			.chain(
				gateway
					.into_iter()
					.flat_map(|name| self.listener_policies_oldest_first(name, None)),
			)
			.unique_by(|policy| Arc::as_ptr(policy))
			.filter_map(|p| p.policy.as_backend());
		let rules = inline_policies
			.iter()
			.rev()
			.flat_map(|p| p.iter())
			.chain(rules);

		let mut authz = Vec::new();
		let mut mcp_authz = Vec::new();
		let mut pol = BackendPolicies::default();
		for rule in rules {
			match &rule {
				BackendTrafficPolicy::Authorization(p) => {
					authz.push(p.clone().0);
				},
				BackendTrafficPolicy::A2a(p) => {
					pol.a2a.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::BackendTLS(p) => {
					pol.backend_tls.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::BackendAuth(auth) => {
					pol.backend_auth.get_or_insert_with(|| auth.clone());
				},
				BackendTrafficPolicy::InferenceRouting(p) => {
					pol.inference_routing.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::ExtAuthz(p) => {
					pol.ext_authz.set_if_unset(p);
				},
				BackendTrafficPolicy::AI(p) => {
					pol.llm = Some(match pol.llm.take() {
						Some(existing) => LLMRequestPolicies::merge_llm_policies(&existing, p),
						None => p.clone(),
					});
				},

				BackendTrafficPolicy::HTTP(p) => {
					pol.http.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::TCP(p) => {
					pol.tcp.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::Tunnel(p) => {
					pol.tunnel.get_or_insert_with(|| p.clone());
				},

				BackendTrafficPolicy::RequestHeaderModifier(p) => {
					pol.request_header_modifier.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::ResponseHeaderModifier(p) => {
					pol.response_header_modifier.set_if_unset(p);
				},
				BackendTrafficPolicy::RequestRedirect(p) => {
					pol.request_redirect.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::UrlRewrite(p) => {
					pol.url_rewrite.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::Transformation(p) => {
					pol.transformation.set_if_unset(p);
				},
				BackendTrafficPolicy::SessionAffinity(p) => {
					pol.session_affinity.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::Health(p) => {
					pol.health.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::RequestMirror(p) => {
					if pol.request_mirror.is_empty() {
						pol.request_mirror = p.clone();
					}
				},
				BackendTrafficPolicy::McpAuthorization(p) => {
					// Authorization composes to avoid erasing a broader deny
					mcp_authz.push(p.clone().into_inner());
				},
				BackendTrafficPolicy::McpAuthentication(p) => {
					pol.mcp_authentication.get_or_insert_with(|| p.clone());
				},
				BackendTrafficPolicy::McpGuardrails(p) => {
					pol.mcp_guardrails.get_or_insert_with(|| p.clone());
				},
			}
		}
		if !authz.is_empty() {
			pol.authorization = BackendPolicy::from_arc(Arc::new(HTTPAuthorizationSet::new(
				crate::http::authorization::RuleSets::from_arcs(authz),
			)));
		}
		if !mcp_authz.is_empty() {
			pol.mcp_authorization = Some(McpAuthorizationSet::new(mcp_authz.into()));
		}
		dtrace::trace(|t| {
			let s = serde_json::to_value(&pol).unwrap_or_default();
			t.selected_policies(phase, s)
		});
		pol
	}

	pub fn all_shutdown_policies(&self) -> Vec<Box<dyn FnOnce() + Send + Sync + 'static>> {
		type ShutdownPolicy = Box<dyn FnOnce() + Send + Sync + 'static>;

		self
			.policies_by_key
			.values()
			.filter_map(|v| v.policy.as_frontend())
			.filter_map(|v| match v {
				FrontendPolicy::Tracing(t) => {
					let tracer_policy = Arc::clone(t);
					Some(Box::new(move || {
						if let Some(t) = tracer_policy.tracer.get() {
							t.shutdown()
						}
					}) as ShutdownPolicy)
				},
				FrontendPolicy::AccessLog(t) => {
					let access_log_policy = t.access_log_policy.clone();
					Some(Box::new(move || {
						if let Some(t) = access_log_policy.as_ref().and_then(|l| l.logger.get()) {
							t.shutdown()
						}
					}) as ShutdownPolicy)
				},
				_ => None,
			})
			.collect_vec()
	}

	pub fn frontend_policies(&self, gateway: PolicyTargetRef) -> FrontendPolices {
		let parent_gateway = match gateway {
			PolicyTargetRef::Gateway {
				gateway_name,
				gateway_namespace,
				listener_name: None,
				port: Some(_),
			} => Some(PolicyTargetRef::Gateway {
				gateway_name,
				gateway_namespace,
				listener_name: None,
				port: None,
			}),
			_ => None,
		};
		let rules = self
			.policies_for_target_oldest_first(&gateway)
			.chain(
				parent_gateway
					.into_iter()
					.flat_map(|target| self.policies_for_target_oldest_first(&target)),
			)
			.filter_map(|p| p.policy.as_frontend());

		let mut pol = FrontendPolices::default();
		rules.for_each(|r| pol.set_if_empty(r));
		dtrace::trace(|t| {
			let s = serde_json::to_value(&pol).unwrap_or_default();
			t.selected_policies("frontend", s)
		});
		pol
	}

	pub fn listener_frontend_policies(
		&self,
		name: &ListenerName,
		port: Option<u16>,
		service: Option<PolicyTargetRef>,
	) -> FrontendPolices {
		let rules = service
			.into_iter()
			.flat_map(|target| self.policies_for_target_oldest_first(&target))
			.chain(self.listener_policies_oldest_first(name, port))
			.filter_map(|p| p.policy.as_frontend());
		let mut pol = FrontendPolices::default();
		rules.for_each(|r| pol.set_if_empty(r));
		dtrace::trace(|t| {
			let s = serde_json::to_value(&pol).unwrap_or_default();
			t.selected_policies("listenerFrontend", s)
		});
		pol
	}

	fn bind_snapshot(&self, bind: Arc<Bind>) -> BindSnapshot {
		let listeners = self.listeners.get(&bind.key).cloned().unwrap_or_default();
		BindSnapshot { bind, listeners }
	}

	pub fn bind(&self, bind: &BindKey) -> Option<BindSnapshot> {
		self
			.binds
			.get(bind)
			.cloned()
			.map(|bind| self.bind_snapshot(bind))
	}

	pub fn bind_address(&self, key: &str) -> Option<std::net::SocketAddr> {
		self.binds.get(key).map(|b| b.address)
	}

	/// find_bind looks up a bind by address. Typically, this is done by the kernel for us, but in some cases
	/// we do userspace routing to a bind.
	pub fn find_bind(&self, want: SocketAddr) -> Option<BindSnapshot> {
		self
			.binds
			.values()
			.filter(|b| b.protocol != BindProtocol::udp)
			.find(|b| {
				let have = b.address;
				if have.ip().is_unspecified() {
					have.port() == want.port()
				} else {
					have == want
				}
			})
			.cloned()
			.map(|bind| self.bind_snapshot(bind))
	}

	/// Finds a wildcard-address bind by port.
	///
	/// This is used when a CONNECT authority contains a hostname rather than an IP address. Since
	/// the hostname is not resolved here, it must not be allowed to select a bind scoped to a
	/// concrete address (for example, a loopback-only listener) merely because the ports match.
	pub fn find_bind_by_port(&self, port: u16) -> Option<BindSnapshot> {
		self
			.binds
			.values()
			.filter(|b| b.protocol != BindProtocol::udp)
			.find(|b| b.address.ip().is_unspecified() && b.address.port() == port)
			.cloned()
			.map(|bind| self.bind_snapshot(bind))
	}

	/// find_wildcard_bind returns the internal wildcard bind, if one is configured. This is the
	/// catch-all used for CONNECT re-entry when no other bind matches the destination port, so a
	/// single internal listener (with a dynamic backend) can serve any destination port.
	///
	/// Local config enforces at most one wildcard bind, but other sources (e.g. XDS) could supply
	/// several. Select the lowest key so the choice is deterministic rather than dependent on
	/// HashMap iteration order.
	pub fn find_wildcard_bind(&self) -> Option<BindSnapshot> {
		self
			.binds
			.values()
			.filter(|b| b.is_wildcard())
			.min_by(|a, b| a.key.cmp(&b.key))
			.cloned()
			.map(|bind| self.bind_snapshot(bind))
	}

	pub fn all_policies(&self) -> Vec<Arc<TargetedPolicy>> {
		self.policies_by_key.values().cloned().collect()
	}

	pub fn backend(&self, r: &BackendKey) -> Option<Arc<BackendWithPolicies>> {
		self.backends.get(r).cloned()
	}

	#[instrument(
        level = Level::INFO,
        name="remove_bind",
        skip_all,
        fields(bind),
    )]
	pub fn remove_bind(&mut self, bind: BindKey) {
		self.binds.remove(&bind);
		self.pending.binds.push(BindEvent::Remove(bind));
	}
	#[instrument(
        level = Level::INFO,
        name="remove_policy",
        skip_all,
        fields(bind),
    )]
	pub fn remove_policy(&mut self, pol: PolicyKey) {
		if let Some(old) = self.policies_by_key.remove(&pol) {
			self.detach_policy(&old);
		}
	}

	fn detach_policy(&mut self, pol: &TargetedPolicy) {
		if let Some(attached) = self.policies_by_target.get_mut(&pol.target) {
			attached.retain(|p| p.key != pol.key);
			if attached.is_empty() {
				self.policies_by_target.remove(&pol.target);
			}
		}
	}
	#[instrument(
        level = Level::INFO,
        name="remove_backend",
        skip_all,
        fields(bind),
    )]
	pub fn remove_backend(&mut self, backend: BackendKey) {
		self.backends.remove(&backend);
	}

	#[instrument(
        level = Level::INFO,
        name="remove_listener",
        skip_all,
        fields(listener),
    )]
	pub fn remove_listener(&mut self, listener: ListenerKey) {
		let binds = &self.binds;
		let mut serving_listener_changed = false;
		self.listeners.retain(|bind_key, listeners| {
			if Arc::make_mut(listeners).remove(&listener).is_some() && binds.contains_key(bind_key) {
				serving_listener_changed = true;
			}
			!listeners.inner.is_empty()
		});
		if serving_listener_changed {
			self.pending.listener_changed = true;
		}
	}

	pub fn remove_route_group(&mut self, rg: RouteGroupKey) {
		self.http_routes.remove(&Self::route_group_target_ref(&rg));
	}

	pub fn lookup_route_group(&self, route: &RouteGroupKey) -> Option<Arc<RouteSet>> {
		self
			.http_routes
			.get(&Self::route_group_target_ref(route))
			.cloned()
	}

	fn remove_http_route(&mut self, route_key: &RouteKey) -> bool {
		let mut found = false;
		self.http_routes.retain(|_target, route_set| {
			if route_set.contains(route_key) {
				Arc::make_mut(route_set).remove(route_key);
				found = true;
			}
			!route_set.is_empty()
		});
		found
	}

	fn remove_tcp_route_from_targets(&mut self, route_key: &RouteKey) -> bool {
		let mut found = false;
		self.tcp_routes.retain(|_target, route_set| {
			if route_set.contains(route_key) {
				Arc::make_mut(route_set).remove(route_key);
				found = true;
			}
			!route_set.is_empty()
		});
		found
	}

	#[instrument(
        level = Level::INFO,
        name="remove_route",
        skip_all,
        fields(route),
    )]
	pub fn remove_route(&mut self, route: RouteKey) {
		self.remove_http_route(&route);
	}

	#[instrument(
        level = Level::INFO,
        name="remove_tcp_route",
        skip_all,
        fields(tcp_route),
    )]
	pub fn remove_tcp_route(&mut self, tcp_route: RouteKey) {
		self.remove_tcp_route_from_targets(&tcp_route);
	}

	pub fn remove_udp_route(&mut self, udp_route: RouteKey) {
		self.udp_routes.retain(|_, routes| {
			routes.remove(&udp_route);
			!routes.is_empty()
		});
	}

	#[instrument(
        level = Level::INFO,
        name="remove_model_route",
        skip_all,
        fields(model_route),
    )]
	pub fn remove_model_route(&mut self, model_route: RouteKey) {
		let Some((listener, route)) = self.model_routes.remove(&model_route) else {
			return;
		};
		self.rebuild_model_router(&listener, &route.router_key);
	}

	pub fn remove_model_router(&mut self, model_router: RouteKey) {
		let Some(router_key) = self.model_routers.remove(&model_router) else {
			return;
		};
		self.rebuild_model_router(&strng::EMPTY, &router_key);
	}

	#[instrument(
        level = Level::INFO,
        name="insert_bind",
        skip_all,
        fields(bind=%bind.key),
    )]
	pub fn insert_bind(&mut self, bind: Bind) {
		let key = bind.key.clone();
		self.listeners.entry(key.clone()).or_default();
		// XDS-delivered binds must not crash the proxy on a bind failure: a bad dynamic config
		// should be rejected/logged, not fatal. Static local config uses `sync_local`, which
		// surfaces the error so startup can exit(1) (see issue #87).
		if let Err(err) = self.upsert_bind(key.clone(), bind) {
			warn!(bind=%key, error=%err, "failed to start bind listener");
		}
	}

	pub fn insert_backend(&mut self, key: BackendKey, b: BackendWithPolicies) {
		if let Backend::AI(_, t) = &b.backend
			&& t.providers.any(|p| p.tokenize)
		{
			preload_tokenizers()
		}
		let arc = Arc::new(b);
		self.backends.insert(key, arc);
	}

	pub fn insert_policy(&mut self, pol: TargetedPolicy) {
		let pol = Arc::new(pol);
		if let Some(old) = self.policies_by_key.insert(pol.key.clone(), pol.clone()) {
			self.detach_policy(&old);
		}
		let attached = self
			.policies_by_target
			.entry(pol.target.clone())
			.or_default();
		let idx = attached
			.partition_point(|p| (p.creation_timestamp, &p.key) < (pol.creation_timestamp, &pol.key));
		attached.insert(idx, pol);
	}

	pub fn insert_listener(&mut self, lis: Listener, bind_name: BindKey) {
		debug!(listener=%lis.key,bind=%bind_name, "insert listener");
		let listener_key = lis.key.clone();
		let binds = &self.binds;
		let mut serving_listener_changed = false;
		self.listeners.retain(|key, listeners| {
			if *key != bind_name
				&& Arc::make_mut(listeners).remove(&listener_key).is_some()
				&& binds.contains_key(key)
			{
				serving_listener_changed = true;
			}
			!listeners.inner.is_empty()
		});
		let listeners = self.listeners.entry(bind_name.clone()).or_default();
		if listeners
			.get(&listener_key)
			.is_some_and(|current| !current.serving_eq(&lis))
			&& self.binds.contains_key(&bind_name)
		{
			serving_listener_changed = true;
		}
		Arc::make_mut(listeners).insert(lis);
		if serving_listener_changed {
			self.pending.listener_changed = true;
		}
	}

	pub fn insert_route_into_group(&mut self, r: Route, ln: RouteGroupKey) {
		debug!(group=%ln, route=%r.key, "insert route");
		self.insert_http_route_target(RouteTarget::RouteGroup(ln), r);
	}

	pub fn insert_route(&mut self, r: Route, ln: ListenerKey) {
		debug!(listener=%ln, route=%r.key, "insert route");
		self.insert_http_route_target(RouteTarget::Listener(ln), r);
	}

	pub fn insert_model_route(&mut self, r: agent::ModelRoute, ln: ListenerKey) {
		debug!(listener=%ln, model_route=%r.key, "insert model route");
		let router_key = r.router_key.clone();
		let old_scope = self
			.model_routes
			.insert(r.key.clone(), (ln.clone(), r))
			.map(|(old_listener, old_route)| (old_listener, old_route.router_key));
		if let Some((old_listener, old_router_key)) = old_scope
			&& (old_listener != ln || old_router_key != router_key)
		{
			self.rebuild_model_router(&old_listener, &old_router_key);
		}
		self.rebuild_model_router(&ln, &router_key);
	}

	pub fn insert_model_router(&mut self, key: RouteKey, router_key: BackendKey) {
		let old = self.model_routers.insert(key, router_key.clone());
		if let Some(old_router_key) = old
			&& old_router_key != router_key
		{
			self.rebuild_model_router(&strng::EMPTY, &old_router_key);
		}
		self.rebuild_model_router(&strng::EMPTY, &router_key);
	}

	pub fn insert_tcp_route(&mut self, r: TCPRoute, ln: ListenerKey) {
		debug!(listener=%ln,route=%r.key, "insert tcp route");
		self.insert_tcp_route_target(RouteTarget::Listener(ln), r);
	}

	pub fn insert_udp_route(&mut self, r: UDPRoute, ln: ListenerKey) {
		debug!(listener=%ln,route=%r.key, "insert udp route");
		self.remove_udp_route(r.key.clone());
		self
			.udp_routes
			.entry(ln)
			.or_default()
			.insert(r.key.clone(), Arc::new(r));
	}

	pub fn insert_service_route(&mut self, r: Route, service_key: NamespacedHostname) {
		debug!(service=%service_key, route=%r.key, "insert service route");
		self.insert_http_route_target(RouteTarget::Service(service_key), r);
	}

	pub fn insert_service_tcp_route(&mut self, r: TCPRoute, service_key: NamespacedHostname) {
		debug!(service=%service_key, route=%r.key, "insert service tcp route");
		self.insert_tcp_route_target(RouteTarget::Service(service_key), r);
	}

	pub fn get_service_routes(&self, key: &NamespacedHostname) -> Option<Arc<RouteSet>> {
		self
			.http_routes
			.get(&Self::service_target_ref(key))
			.cloned()
	}

	pub fn get_service_tcp_routes(&self, key: &NamespacedHostname) -> Option<Arc<TCPRouteSet>> {
		self.tcp_routes.get(&Self::service_target_ref(key)).cloned()
	}

	fn remove_resource(&mut self, res: &Strng) {
		trace!("removing res {res}...");
		let Some(old) = self.resources.remove(res) else {
			debug!("unknown resource name {res}");
			return;
		};
		match old {
			ResourceKind::Policy(n) => self.remove_policy(n),
			ResourceKind::Bind(n) => self.remove_bind(n),
			ResourceKind::Route(n) => self.remove_route(n),
			ResourceKind::TcpRoute(n) => self.remove_tcp_route(n),
			ResourceKind::UdpRoute(n) => self.remove_udp_route(n),
			ResourceKind::ModelRoute(n) => self.remove_model_route(n),
			ResourceKind::ModelRouter(n) => self.remove_model_router(n),
			ResourceKind::Listener(n) => self.remove_listener(n),
			ResourceKind::Backend(n) => self.remove_backend(n),
		}
	}

	fn insert_xds(
		&mut self,
		name: Strng,
		res: ADPResource,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		trace!(%name, kind = %xds_resource_kind(&res), "insert resource");
		match res.kind {
			Some(XdsKind::Bind(w)) => {
				self
					.resources
					.insert(name, ResourceKind::Bind(strng::new(&w.key)));
				self.insert_xds_bind(w, diagnostics)
			},
			Some(XdsKind::Listener(w)) => {
				self
					.resources
					.insert(name, ResourceKind::Listener(strng::new(&w.key)));
				self.insert_xds_listener(w, diagnostics)
			},
			Some(XdsKind::Route(w)) => {
				self
					.resources
					.insert(name, ResourceKind::Route(strng::new(&w.key)));
				self.insert_xds_route(w, diagnostics)
			},
			Some(XdsKind::TcpRoute(w)) => {
				self
					.resources
					.insert(name, ResourceKind::TcpRoute(strng::new(&w.key)));
				self.insert_xds_tcp_route(w, diagnostics)
			},
			Some(XdsKind::UdpRoute(w)) => {
				self
					.resources
					.insert(name, ResourceKind::UdpRoute(strng::new(&w.key)));
				let (route, listener) = UDPRoute::from_xds(&w)?;
				self.insert_udp_route(route, listener);
				Ok(())
			},
			Some(XdsKind::ModelRoute(w)) => {
				self
					.resources
					.insert(name, ResourceKind::ModelRoute(strng::new(&w.key)));
				self.insert_xds_model_route(w, diagnostics)
			},
			// ModelRouter backends are declarations. The store materializes their
			// LLM router from the declaration and the ModelRoutes that select it,
			// so they must not go through generic Backend decoding.
			Some(XdsKind::Backend(w)) => match w.kind.as_ref() {
				Some(crate::types::proto::agent::backend::Kind::ModelRouter(_)) => {
					self
						.resources
						.insert(name, ResourceKind::ModelRouter(strng::new(&w.key)));
					self.insert_xds_model_router(w)
				},
				_ => {
					self
						.resources
						.insert(name, ResourceKind::Backend(strng::new(&w.key)));
					self.insert_xds_backend(w, diagnostics)
				},
			},
			Some(XdsKind::Policy(w)) => {
				self
					.resources
					.insert(name, ResourceKind::Policy(strng::new(&w.key)));
				self.insert_xds_policy(w, diagnostics)
			},
			_ => Err(anyhow::anyhow!("unknown resource type")),
		}
	}

	fn insert_xds_bind(&mut self, raw: XdsBind, diagnostics: &mut Diagnostics) -> anyhow::Result<()> {
		let bind = Bind::from_xds(&raw, self.ipv6_enabled, diagnostics)?;
		self.insert_bind(bind);
		Ok(())
	}
	fn insert_xds_listener(
		&mut self,
		raw: XdsListener,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let (lis, bind_name) = Listener::from_xds(
			&raw,
			diagnostics,
			self.dynamic_ca_cert_cache.clone(),
			self.oidc_cookie_encoder.as_ref(),
		)?;
		self.insert_listener(lis, bind_name);
		Ok(())
	}
	fn insert_xds_route(
		&mut self,
		raw: XdsRoute,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let (route, listener_name, rgk) =
			Route::from_xds(&raw, self.oidc_cookie_encoder.as_ref(), diagnostics)?;
		if let Some(rgk) = rgk {
			// use group over service key here, the leaf route has a service key for policy
			self.insert_route_into_group(route, rgk);
		} else if let Some(sk) = route.service_key.clone() {
			self.insert_service_route(route, sk);
		} else {
			self.insert_route(route, listener_name);
		}
		Ok(())
	}
	fn insert_xds_tcp_route(
		&mut self,
		raw: XdsTcpRoute,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let (route, listener_name) = TCPRoute::from_xds(&raw, diagnostics)?;
		if let Some(sk) = route.service_key.clone() {
			self.insert_service_tcp_route(route, sk);
			Ok(())
		} else {
			self.insert_tcp_route(route, listener_name);
			Ok(())
		}
	}
	fn insert_xds_model_route(
		&mut self,
		raw: XdsModelRoute,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let (route, listener_name) = agent::ModelRoute::from_xds(&raw, diagnostics)?;
		self.insert_model_route(route, listener_name);
		Ok(())
	}
	fn insert_xds_model_router(&mut self, raw: XdsBackend) -> anyhow::Result<()> {
		let Some(crate::types::proto::agent::backend::Kind::ModelRouter(model_router)) =
			raw.kind.as_ref()
		else {
			return Err(anyhow::anyhow!(
				"model router backend requires model_router kind"
			));
		};
		if raw.key.is_empty() || model_router.router_key.is_empty() {
			return Err(anyhow::anyhow!(
				"model router backend requires key and model_router.router_key"
			));
		}
		if !raw.inline_policies.is_empty() {
			return Err(anyhow::anyhow!(
				"model router backend cannot have inline policies"
			));
		}
		self.insert_model_router(strng::new(&raw.key), strng::new(&model_router.router_key));
		Ok(())
	}
	fn insert_xds_backend(
		&mut self,
		raw: XdsBackend,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let key = strng::new(&raw.key);
		let backend = crate::types::agent_xds::backend_with_policies_from_proto(&raw, diagnostics)?;
		self.insert_backend(key, backend);
		Ok(())
	}
	fn insert_xds_policy(
		&mut self,
		raw: XdsPolicy,
		diagnostics: &mut Diagnostics,
	) -> anyhow::Result<()> {
		let policy = crate::types::agent_xds::targeted_policy_from_proto(
			&raw,
			self.oidc_cookie_encoder.as_ref(),
			diagnostics,
		)?;
		self.insert_policy(policy);
		Ok(())
	}
}

/// Reads take the current version of the store without locking. Writes change a copy, which replaces
/// the current version once the [`WriteGuard`] is dropped.
#[derive(Clone, Debug)]
pub struct StoreUpdater {
	state: Arc<VersionedStore>,
}

#[derive(Debug)]
struct VersionedStore {
	current: ArcSwap<Snapshot>,
	writer: Mutex<()>,
	bind_events_tx: mpsc::UnboundedSender<BindEvent>,
	bind_events_rx: Mutex<Option<mpsc::UnboundedReceiver<BindEvent>>>,
}

/// The last reader can release a snapshot long after the writer has published its successor.
/// Keep destruction of the store's maps on the admin runtime in either case.
#[derive(Clone, Debug)]
struct Snapshot {
	store: Option<Store>,
	admin: Option<Handle>,
}

impl Deref for Snapshot {
	type Target = Store;
	fn deref(&self) -> &Store {
		self.store.as_ref().expect("store is present until drop")
	}
}

impl DerefMut for Snapshot {
	fn deref_mut(&mut self) -> &mut Store {
		self.store.as_mut().expect("store is present until drop")
	}
}

impl Drop for Snapshot {
	fn drop(&mut self) {
		let Some(admin) = &self.admin else {
			return;
		};
		// The writer normally releases the last reference on the admin runtime itself.
		if Handle::try_current().is_ok_and(|current| current.id() == admin.id()) {
			return;
		}
		let store = self.store.take();
		admin.spawn(async move { drop(store) });
	}
}

/// The version of the store at the time of the read. It is not `Send`, so that it cannot be held
/// across an await and keep an old version alive.
pub struct ReadGuard {
	store: arc_swap::Guard<Arc<Snapshot>>,
	_not_send: PhantomData<*const ()>,
}

impl Deref for ReadGuard {
	type Target = Store;
	fn deref(&self) -> &Store {
		&self.store
	}
}

/// Exclusive write access. Readers see all changes at once when this is dropped, and events are sent
/// after that. A panic discards the changes.
pub struct WriteGuard<'a> {
	state: &'a VersionedStore,
	_writer: MutexGuard<'a, ()>,
	/// The current version, until the first mutable access copies it.
	store: Arc<Snapshot>,
}

impl Deref for WriteGuard<'_> {
	type Target = Store;
	fn deref(&self) -> &Store {
		&self.store
	}
}

impl DerefMut for WriteGuard<'_> {
	fn deref_mut(&mut self) -> &mut Store {
		Arc::make_mut(&mut self.store).deref_mut()
	}
}

impl Drop for WriteGuard<'_> {
	fn drop(&mut self) {
		if std::thread::panicking() {
			return;
		}
		// Only a copy is uniquely owned.
		let Some(store) = Arc::get_mut(&mut self.store) else {
			return;
		};
		let pending = std::mem::take(&mut store.pending);
		let replaced = self.state.current.swap(self.store.clone());
		for event in pending.binds {
			let _ = self.state.bind_events_tx.send(event);
		}
		if pending.listener_changed {
			self
				.store
				.listener_change_tx
				.send_modify(|epoch| *epoch = epoch.saturating_add(1));
		}
		drop(replaced);
	}
}
#[apply(schema_ser_schema!)]
pub struct RoutesDump {
	pub http_mesh: HashMap<NamespacedHostname, RouteSet>,
	pub tcp_mesh: HashMap<NamespacedHostname, TCPRouteSet>,
	pub route_groups: HashMap<RouteGroupKey, RouteSet>,
}

#[apply(schema_ser_schema!)]
pub struct DumpListener {
	#[serde(flatten)]
	pub listener: Listener,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub routes: Option<Arc<RouteSet>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tcp_routes: Option<Arc<TCPRouteSet>>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub udp_routes: Vec<Arc<UDPRoute>>,
}

#[apply(schema_ser_schema!)]
pub struct DumpBind {
	#[serde(flatten)]
	pub bind: Arc<Bind>,
	pub listeners: BTreeMap<ListenerKey, DumpListener>,
}

#[apply(schema_ser_schema!)]
pub struct DumpModel {
	pub listener_key: ListenerKey,
	#[serde(flatten)]
	pub model: agent::ModelRoute,
}

#[apply(schema_ser_schema!)]
pub struct Dump {
	pub binds: Vec<DumpBind>,
	pub routes: RoutesDump,
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub policies: Vec<Arc<TargetedPolicy>>,
	#[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
	pub backends: Vec<Arc<BackendWithPolicies>>,
	pub models: Vec<DumpModel>,
}

impl StoreUpdater {
	pub fn new(store: Store) -> StoreUpdater {
		Self::with_admin_runtime(store, None)
	}

	pub(super) fn with_admin_runtime(store: Store, admin: Option<Handle>) -> StoreUpdater {
		let (tx, rx) = mpsc::unbounded_channel();
		Self {
			state: Arc::new(VersionedStore {
				current: ArcSwap::from_pointee(Snapshot {
					store: Some(store),
					admin,
				}),
				writer: Mutex::new(()),
				bind_events_tx: tx,
				bind_events_rx: Mutex::new(Some(rx)),
			}),
		}
	}
	pub fn read(&self) -> ReadGuard {
		ReadGuard {
			store: self.state.current.load(),
			_not_send: PhantomData,
		}
	}
	pub fn write(&self) -> WriteGuard<'_> {
		let writer = self.state.writer.lock().expect("mutex acquired");
		WriteGuard {
			state: &self.state,
			_writer: writer,
			store: self.state.current.load_full(),
		}
	}
	pub fn subscribe(&self) -> impl Stream<Item = BindEvent> + use<> {
		let sub = self
			.state
			.bind_events_rx
			.lock()
			.expect("mutex acquired")
			.take()
			.expect("bind subscriber already taken");
		tokio_stream::wrappers::UnboundedReceiverStream::new(sub)
	}
	pub fn dump(&self) -> Dump {
		let store = self.read();

		// Services all have hostname, so use that as the key
		let binds: Vec<_> = store
			.binds
			.iter()
			.sorted_by_key(|k| k.0)
			.map(|(bind_key, bind)| DumpBind {
				bind: bind.clone(),
				listeners: store
					.listeners
					.get(bind_key)
					.into_iter()
					.flat_map(|listeners| listeners.iter())
					.map(|listener| {
						(
							listener.key.clone(),
							DumpListener {
								listener: listener.clone(),
								routes: store.get_listener_routes(&listener.key),
								tcp_routes: store.get_listener_tcp_routes(&listener.key),
								udp_routes: store
									.udp_routes
									.get(&listener.key)
									.map(|routes| routes.values().cloned().collect())
									.unwrap_or_default(),
							},
						)
					})
					.collect(),
			})
			.collect();
		let policies: Vec<_> = store
			.policies_by_key
			.iter()
			.sorted_by_key(|k| k.0)
			.map(|k| k.1.clone())
			.collect();
		let backends: Vec<_> = store
			.backends
			.iter()
			.sorted_by_key(|k| k.0)
			.map(|k| k.1.clone())
			.collect();
		let models = store
			.model_routes
			.iter()
			.sorted_by_key(|entry| entry.0)
			.map(|(_, (listener_key, model))| DumpModel {
				listener_key: listener_key.clone(),
				model: model.clone(),
			})
			.collect();
		Dump {
			binds,
			policies,
			backends,
			models,
			routes: RoutesDump {
				http_mesh: store
					.http_routes
					.iter()
					.filter_map(|(target, routes)| match target {
						RouteTarget::Service(service) => Some((service.clone(), routes.as_ref().clone())),
						_ => None,
					})
					.collect(),
				tcp_mesh: store
					.tcp_routes
					.iter()
					.filter_map(|(target, routes)| match target {
						RouteTarget::Service(service) => Some((service.clone(), routes.as_ref().clone())),
						_ => None,
					})
					.collect(),
				route_groups: store
					.http_routes
					.iter()
					.filter_map(|(target, routes)| match target {
						RouteTarget::RouteGroup(route_group) => {
							Some((route_group.clone(), routes.as_ref().clone()))
						},
						_ => None,
					})
					.collect(),
			},
		}
	}
	#[allow(clippy::too_many_arguments)]
	pub fn sync_local(
		&self,
		binds: Vec<BindSnapshot>,
		listener_routes: Vec<(ListenerKey, Vec<Route>)>,
		listener_tcp_routes: Vec<(ListenerKey, Vec<TCPRoute>)>,
		listener_udp_routes: Vec<(ListenerKey, Vec<UDPRoute>)>,
		policies: Vec<TargetedPolicy>,
		backends: Vec<BackendWithPolicies>,
		route_groups: Vec<(RouteGroupKey, Vec<Route>)>,
		prev: PreviousState,
	) -> anyhow::Result<PreviousState> {
		let mut s = self.write();
		let prev_bind_keys = prev.binds.clone();
		let mut old_binds = prev.binds;
		let mut old_routes = prev.routes;
		let mut old_tcp_routes = prev.tcp_routes;
		let mut old_udp_routes = prev.udp_routes;
		let mut old_pols = prev.policies;
		let mut old_backends = prev.backends;
		let mut old_route_groups = prev.route_groups;
		let mut next_state = PreviousState {
			binds: Default::default(),
			routes: Default::default(),
			tcp_routes: Default::default(),
			udp_routes: Default::default(),
			policies: Default::default(),
			backends: Default::default(),
			route_groups: Default::default(),
		};
		// Unlike XDS (which must tolerate a bad dynamic config), a static local config that
		// cannot open a newly added listener is a fatal misconfiguration. Only treat bind
		// failures for binds introduced after the previous sync as errors: existing binds are
		// not re-opened, and a reload that adds a new port after startup must not silently
		// serve nothing on that bind (issue #87).
		let mut bind_errors = Vec::new();
		for snapshot in binds {
			let BindSnapshot { bind, listeners } = snapshot;
			let mut b = Arc::unwrap_or_clone(bind);
			// The key keeps the configured port (e.g. bind/0), so reloads can find the assigned port.
			if b.address.port() == 0
				&& let Some(old) = s.binds.get(&b.key)
				&& old.address.ip() == b.address.ip()
			{
				b.address.set_port(old.address.port());
			}
			let is_new_bind = !prev_bind_keys.contains(&b.key);
			old_binds.remove(&b.key);
			next_state.binds.insert(b.key.clone());
			let key = b.key.clone();
			let listener_changed = s
				.listeners
				.get(&key)
				.is_some_and(|old| Store::serving_listener_changed(old, &listeners));
			s.listeners.insert(key.clone(), listeners);
			if listener_changed && s.binds.contains_key(&key) {
				s.pending.listener_changed = true;
			}
			if let Err(err) = s.upsert_bind(key, b)
				&& is_new_bind
			{
				bind_errors.push(format!("{err:#}"));
			}
		}
		for b in backends {
			// Here we use the 'name' as the key. This is appropriate for local case only
			old_backends.remove(&b.backend.name());
			next_state.backends.insert(b.backend.name());
			s.insert_backend(b.backend.name(), b);
		}
		for (listener_key, routes) in listener_routes {
			for route in routes {
				old_routes.remove(&route.key);
				next_state.routes.insert(route.key.clone());
				s.insert_route(route, listener_key.clone());
			}
		}
		for (listener_key, routes) in listener_tcp_routes {
			for route in routes {
				old_tcp_routes.remove(&route.key);
				next_state.tcp_routes.insert(route.key.clone());
				s.insert_tcp_route(route, listener_key.clone());
			}
		}
		for (listener_key, routes) in listener_udp_routes {
			for route in routes {
				old_udp_routes.remove(&route.key);
				next_state.udp_routes.insert(route.key.clone());
				s.insert_udp_route(route, listener_key.clone());
			}
		}
		for p in policies {
			old_pols.remove(&p.key);
			next_state.policies.insert(p.key.clone());
			s.insert_policy(p);
		}
		for (rg_key, routes) in route_groups {
			old_route_groups.remove(&rg_key);
			next_state.route_groups.insert(rg_key.clone());
			for r in routes {
				s.insert_route_into_group(r, rg_key.clone());
			}
		}
		for remaining_bind in old_binds {
			s.listeners.remove(&remaining_bind);
			s.remove_bind(remaining_bind);
		}
		for remaining_route in old_routes {
			s.remove_route(remaining_route);
		}
		for remaining_route in old_tcp_routes {
			s.remove_tcp_route(remaining_route);
		}
		for remaining_route in old_udp_routes {
			s.remove_udp_route(remaining_route);
		}
		for remaining_policy in old_pols {
			s.remove_policy(remaining_policy);
		}
		for remaining_backend in old_backends {
			s.remove_backend(remaining_backend);
		}
		for remaining_rg in old_route_groups {
			s.remove_route_group(remaining_rg);
		}
		if !bind_errors.is_empty() {
			anyhow::bail!(
				"failed to start bind listener(s): {}",
				bind_errors.join("; ")
			);
		}
		Ok(next_state)
	}
}

#[derive(Clone, Debug, Default)]
pub struct PreviousState {
	pub binds: HashSet<BindKey>,
	pub routes: HashSet<RouteKey>,
	pub tcp_routes: HashSet<RouteKey>,
	pub udp_routes: HashSet<RouteKey>,
	pub policies: HashSet<PolicyKey>,
	pub backends: HashSet<BackendKey>,
	pub route_groups: HashSet<RouteGroupKey>,
}

impl agent_xds::Handler<ADPResource> for StoreUpdater {
	fn handle(
		&self,
		mut updates: Box<&mut dyn Iterator<Item = XdsUpdate<ADPResource>>>,
	) -> Result<(), Vec<RejectedConfig>> {
		let mut state = self.write();
		let mut rejects = Vec::new();

		for res in updates.as_mut() {
			let name = res.name();
			match res {
				XdsUpdate::Update(w) => {
					let mut diagnostics = Diagnostics::default();
					match state.insert_xds(w.name, w.resource, &mut diagnostics) {
						Ok(()) => {
							rejects.extend(
								diagnostics
									.into_warnings()
									.into_iter()
									.map(|warning| RejectedConfig::warning(name.clone(), warning)),
							);
						},
						Err(err) => rejects.push(RejectedConfig::error(name, err)),
					}
				},
				XdsUpdate::Remove(name) => {
					debug!("handling delete {}", name);
					state.remove_resource(&name);
				},
			}
		}

		// Reclaim excess capacity after the batch, leaving headroom for future updates.
		macro_rules! shrink {
			($($field:ident),+ $(,)?) => {
				$(
					let map = &mut state.$field;
					if map.capacity() > 1024 && map.len() < map.capacity() / 4 {
						map.shrink_to(map.len() * 2);
					}
				)+
			};
		}
		shrink!(
			binds,
			resources,
			policies_by_key,
			policies_by_target,
			backends,
			model_routes,
			model_routers,
			listeners,
			http_routes,
			tcp_routes,
			udp_routes,
		);

		if rejects.is_empty() {
			Ok(())
		} else {
			Err(rejects)
		}
	}
}

fn preload_tokenizers() {
	static INIT_TOKENIZERS: std::sync::Once = std::sync::Once::new();

	tokio::task::spawn_blocking(|| {
		INIT_TOKENIZERS.call_once(|| {
			let t0 = std::time::Instant::now();
			crate::llm::preload_tokenizers();
			info!("tokenizers loaded in {}ms", t0.elapsed().as_millis());
		});
	});
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use frozen_collections::FzHashSet;
	use tokio_stream::StreamExt;

	use super::*;
	use crate::telemetry::log::OrderedStringMap;
	use crate::types::agent::{
		BackendTarget, BindProtocol, ListenerProtocol, ListenerSet, ListenerSetTarget, PolicyType,
		ResourceName, Target, TunnelProtocol,
	};
	use crate::types::frontend::LoggingPolicy;

	fn listener() -> ListenerName {
		ListenerName {
			gateway_name: strng::literal!("gw"),
			gateway_namespace: strng::literal!("ns"),
			listener_name: strng::literal!("listener"),
			listener_set: None,
		}
	}

	#[test]
	fn xds_insert_trace_logs_identity_without_api_key() {
		use agent_xds::{Handler, XdsResource};

		const SENTINEL: &str = "trace-must-not-contain-subscription-key";

		#[derive(Clone)]
		struct LogWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

		impl std::io::Write for LogWriter {
			fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
				self.0.lock().unwrap().extend_from_slice(buf);
				Ok(buf.len())
			}

			fn flush(&mut self) -> std::io::Result<()> {
				Ok(())
			}
		}

		let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
		let writer = LogWriter(logs.clone());
		let subscriber = tracing_subscriber::fmt()
			.with_ansi(false)
			.without_time()
			.with_max_level(tracing::Level::TRACE)
			.with_writer(move || writer.clone())
			.finish();

		tracing::subscriber::with_default(subscriber, || {
			let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
			let policy = XdsPolicy {
				key: "gateways/default/policies/subscriptions".to_string(),
				target: Some(crate::types::proto::agent::PolicyTarget {
					kind: Some(crate::types::proto::agent::policy_target::Kind::Gateway(
						crate::types::proto::agent::policy_target::GatewayTarget {
							name: "default".to_string(),
							namespace: "default".to_string(),
							listener: Some("default".to_string()),
							port: None,
						},
					)),
				}),
				kind: Some(crate::types::proto::agent::policy::Kind::Traffic(
					crate::types::proto::agent::TrafficPolicySpec {
						kind: Some(
							crate::types::proto::agent::traffic_policy_spec::Kind::ApiKeyAuth(
								crate::types::proto::agent::traffic_policy_spec::ApiKey {
									api_keys: vec![
										crate::types::proto::agent::traffic_policy_spec::api_key::User {
											key: SENTINEL.to_string(),
											..Default::default()
										},
									],
									mode: crate::types::proto::agent::traffic_policy_spec::api_key::Mode::Strict
										as i32,
									authorization_location: Some(crate::types::proto::agent::AuthorizationLocation {
										kind: Some(
											crate::types::proto::agent::authorization_location::Kind::Header(
												crate::types::proto::agent::authorization_location::Header {
													name: "api-key".to_string(),
													prefix: None,
												},
											),
										),
									}),
								},
							),
						),
						..Default::default()
					},
				)),
				..Default::default()
			};
			let mut updates = vec![XdsUpdate::Update(XdsResource {
				name: strng::literal!("policy/subscriptions"),
				resource: ADPResource {
					kind: Some(XdsKind::Policy(policy)),
				},
			})]
			.into_iter();

			updater
				.handle(Box::new(&mut updates))
				.expect("subscription policy accepted");
		});

		let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
		assert!(logs.contains("name=policy/subscriptions"), "{logs}");
		assert!(logs.contains("kind=policy"), "{logs}");
		assert!(!logs.contains(SENTINEL), "{logs}");
	}

	#[test]
	fn xds_invalid_gcp_credential_warns_without_blocking_other_backends() {
		use agent_xds::{Handler, XdsResource};

		use crate::types::proto::agent::{
			BackendAuthPolicy, BackendPolicySpec, Gcp, ResourceName, StaticBackend, backend,
			backend_auth_policy, backend_policy_spec,
		};

		fn backend(key: &str, credential: Option<&str>) -> XdsBackend {
			XdsBackend {
				key: key.to_string(),
				name: Some(ResourceName {
					name: key.rsplit_once('/').expect("key has name").1.to_string(),
					namespace: key
						.split_once('/')
						.expect("key has namespace")
						.0
						.to_string(),
					kind: None,
				}),
				kind: Some(backend::Kind::Static(StaticBackend {
					host: "backend.example.com".to_string(),
					port: 80,
					unix_path: String::new(),
				})),
				inline_policies: credential
					.map(|credential| BackendPolicySpec {
						kind: Some(backend_policy_spec::Kind::Auth(BackendAuthPolicy {
							kind: Some(backend_auth_policy::Kind::Gcp(Gcp {
								credential: Some(credential.to_string()),
								token_type: None,
							})),
							credentials: vec![],
						})),
					})
					.into_iter()
					.collect(),
			}
		}

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let mut updates = vec![
			XdsUpdate::Update(XdsResource {
				name: strng::literal!("backend/default/bad-gcp"),
				resource: ADPResource {
					kind: Some(XdsKind::Backend(backend(
						"default/bad-gcp",
						Some(
							r#"{"type":"service_account","project_id":"project","private_key_id":"key-id","private_key":"PRIVATE_KEY"}"#,
						),
					))),
				},
			}),
			XdsUpdate::Update(XdsResource {
				name: strng::literal!("backend/default/healthy"),
				resource: ADPResource {
					kind: Some(XdsKind::Backend(backend("default/healthy", None))),
				},
			}),
		]
		.into_iter();

		let rejects = updater
			.handle(Box::new(&mut updates))
			.expect_err("the invalid GCP credential should produce a warning");
		let rejects = RejectedConfig::format_json(&rejects);
		assert!(rejects.contains("\"warn\":"));
		assert!(!rejects.contains("\"error\":"));
		assert!(!rejects.contains("PRIVATE_KEY"));

		let store = updater.read();
		assert!(store.backend(&strng::literal!("default/bad-gcp")).is_some());
		assert!(store.backend(&strng::literal!("default/healthy")).is_some());
	}

	#[tokio::test]
	async fn bind_mode_changes_reconcile_listener_events() {
		let probe = StdTcpListener::bind("127.0.0.1:0").expect("reserve an available port");
		let address = probe.local_addr().expect("probe has an address");
		drop(probe);

		let store = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let mut events = store.subscribe();
		let mut bind = Bind {
			key: strng::literal!("bind/test"),
			address,
			protocol: BindProtocol::http,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: agent::BindMode::Standard,
		};

		store.write().insert_bind(bind.clone());
		assert!(
			matches!(events.next().await, Some(BindEvent::Add(_, _))),
			"a new standard bind should open a listener"
		);

		bind.mode = agent::BindMode::Internal;
		store.write().insert_bind(bind.clone());
		assert!(
			matches!(events.next().await, Some(BindEvent::Remove(key)) if key == bind.key),
			"changing a standard bind to internal should stop its listener"
		);

		bind.mode = agent::BindMode::Standard;
		store.write().insert_bind(bind.clone());
		assert!(
			matches!(events.next().await, Some(BindEvent::Add(_, _))),
			"changing an internal bind to standard should open a listener"
		);

		let probe = StdTcpListener::bind("127.0.0.1:0").expect("reserve another available port");
		bind.address = probe.local_addr().expect("probe has an address");
		drop(probe);
		store.write().insert_bind(bind.clone());
		assert!(
			matches!(events.next().await, Some(BindEvent::Remove(key)) if key == bind.key),
			"changing a standard bind's address should stop its old listener"
		);
		assert!(
			matches!(events.next().await, Some(BindEvent::Add(updated, _)) if updated.address == bind.address),
			"changing a standard bind's address should open its new listener"
		);
	}

	#[test]
	fn listener_inline_policies_take_precedence_and_track_store() {
		fn cors(origin: &str) -> TrafficPolicy {
			TrafficPolicy::CORS(RequestPolicy::single(
				http::cors::Cors::try_from(http::cors::CorsSerde {
					allow_credentials: false,
					allow_headers: vec![],
					allow_methods: vec![],
					allow_origins: vec![origin.to_string()],
					expose_headers: vec![],
					max_age: None,
				})
				.unwrap(),
			))
		}
		let selected_origin =
			|pol: &GatewayPolicies| serde_json::to_value(&pol.cors).unwrap()["allowOrigins"][0].clone();

		let bind = strng::literal!("8080/ns/gw");
		let name = listener();
		let mut store = Store::with_ipv6_enabled(true);
		let target = PolicyTarget::Gateway(ListenerTarget {
			gateway_name: name.gateway_name.clone(),
			gateway_namespace: name.gateway_namespace.clone(),
			listener_name: Some(name.listener_name.clone()),
			port: None,
		});
		store.insert_policy(TargetedPolicy {
			key: strng::literal!("attached"),
			name: None,
			target,
			creation_timestamp: 0,
			inheritance: Default::default(),
			policy: (
				cors("https://attached.example.com"),
				agent::PolicyPhase::Gateway,
			)
				.into(),
		});
		let snapshot = Listener {
			key: strng::literal!("gw.listener"),
			name,
			inline_policies: vec![cors("https://inline.example.com")],
			..Default::default()
		};
		store.insert_listener(snapshot.clone(), bind.clone());
		assert_eq!(
			selected_origin(&store.gateway_policies(&bind, &snapshot)),
			"https://inline.example.com"
		);

		// A connection may hold an older snapshot; the current listener's inline policies apply.
		let mut updated = snapshot.clone();
		updated.inline_policies = vec![];
		store.insert_listener(updated, bind.clone());
		assert_eq!(
			selected_origin(&store.gateway_policies(&bind, &snapshot)),
			"https://attached.example.com"
		);
	}

	#[test]
	fn moving_listener_before_binds_arrive_keeps_only_latest_assignment() {
		let listener_key = strng::literal!("gw.http");
		let listener = Listener {
			key: listener_key.clone(),
			name: ListenerName {
				gateway_name: strng::literal!("gw"),
				gateway_namespace: strng::literal!("ns"),
				listener_name: strng::literal!("http"),
				listener_set: None,
			},
			hostname: strng::EMPTY,
			protocol: ListenerProtocol::HTTP,
			..Default::default()
		};
		let old_bind = strng::literal!("8080/ns/gw");
		let new_bind = strng::literal!("8443/ns/gw");
		let mut store = Store::with_ipv6_enabled(true);

		store.insert_listener(listener.clone(), old_bind.clone());
		store.insert_listener(listener, new_bind.clone());
		store.insert_bind(Bind {
			key: old_bind.clone(),
			address: "[::]:8080".parse().unwrap(),
			protocol: BindProtocol::http,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: agent::BindMode::Internal,
		});
		store.insert_bind(Bind {
			key: new_bind.clone(),
			address: "[::]:8443".parse().unwrap(),
			protocol: BindProtocol::http,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: agent::BindMode::Internal,
		});

		assert!(
			!store
				.bind(&old_bind)
				.unwrap()
				.listeners
				.contains(&listener_key)
		);
		assert!(
			store
				.bind(&new_bind)
				.unwrap()
				.listeners
				.contains(&listener_key)
		);
	}

	#[tokio::test]
	async fn swapping_listener_ports_updates_bind_protocols_and_assignments() {
		let first_probe = StdTcpListener::bind("127.0.0.1:0").expect("reserve an available port");
		let first_address = first_probe.local_addr().expect("probe has an address");
		let second_probe = StdTcpListener::bind("127.0.0.1:0").expect("reserve an available port");
		let second_address = second_probe.local_addr().expect("probe has an address");
		drop((first_probe, second_probe));

		let http_key = strng::literal!("gw.http");
		let tls_key = strng::literal!("gw.https-public");
		let http_listener = Listener {
			key: http_key.clone(),
			name: ListenerName {
				gateway_name: strng::literal!("gw"),
				gateway_namespace: strng::literal!("ns"),
				listener_name: strng::literal!("http"),
				listener_set: None,
			},
			hostname: strng::EMPTY,
			protocol: ListenerProtocol::HTTP,
			..Default::default()
		};
		let tls_listener = Listener {
			key: tls_key.clone(),
			name: ListenerName {
				gateway_name: strng::literal!("gw"),
				gateway_namespace: strng::literal!("ns"),
				listener_name: strng::literal!("https-public"),
				listener_set: None,
			},
			hostname: strng::EMPTY,
			protocol: ListenerProtocol::TLS(None),
			..Default::default()
		};
		let bind_8080 = strng::literal!("8080/ns/gw");
		let bind_8443 = strng::literal!("8443/ns/gw");
		let store = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let mut events = store.subscribe();

		let mut first_bind = Bind {
			key: bind_8080.clone(),
			address: first_address,
			protocol: BindProtocol::http,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: agent::BindMode::Standard,
		};
		let mut second_bind = Bind {
			key: bind_8443.clone(),
			address: second_address,
			protocol: BindProtocol::tls,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: agent::BindMode::Standard,
		};

		store.write().insert_bind(first_bind.clone());
		assert!(matches!(events.next().await, Some(BindEvent::Add(_, _))));
		store.write().insert_bind(second_bind.clone());
		assert!(matches!(events.next().await, Some(BindEvent::Add(_, _))));
		store
			.write()
			.insert_listener(http_listener.clone(), bind_8080.clone());
		store
			.write()
			.insert_listener(tls_listener.clone(), bind_8443.clone());

		// Both bind resources still exist during a port swap, so xDS updates the
		// protocols and listeners in place rather than deleting either old bind first.
		first_bind.protocol = BindProtocol::tls;
		store.write().insert_bind(first_bind);
		assert!(
			matches!(events.next().await, Some(BindEvent::Update(updated)) if updated.key == bind_8080 && updated.protocol == BindProtocol::tls),
			"the existing accept loop must receive the new TLS protocol"
		);
		second_bind.protocol = BindProtocol::http;
		store.write().insert_bind(second_bind);
		assert!(
			matches!(events.next().await, Some(BindEvent::Update(updated)) if updated.key == bind_8443 && updated.protocol == BindProtocol::http),
			"the existing accept loop must receive the new HTTP protocol"
		);
		store
			.write()
			.insert_listener(http_listener, bind_8443.clone());
		store
			.write()
			.insert_listener(tls_listener, bind_8080.clone());

		let bind_8080 = store.read().bind(&bind_8080).unwrap();
		assert_eq!(
			bind_8080.listeners.inner.len(),
			1,
			"the old HTTP listener must be removed when it moves to another bind"
		);
		assert!(bind_8080.listeners.contains(&tls_key));

		let bind_8443 = store.read().bind(&bind_8443).unwrap();
		assert_eq!(
			bind_8443.listeners.inner.len(),
			1,
			"the old TLS listener must be removed when it moves to another bind"
		);
		assert!(bind_8443.listeners.contains(&http_key));
	}

	fn route(name: &'static str, namespace: &'static str, kind: Option<&'static str>) -> RouteName {
		RouteName {
			name: strng::new(name),
			namespace: strng::new(namespace),
			rule_name: None,
			kind: kind.map(strng::new),
		}
	}

	fn request_for_policy_selection() -> crate::http::Request {
		::http::Request::builder()
			.uri("http://example.com/")
			.body(crate::http::Body::empty())
			.expect("request should build")
	}

	fn insert_route_timeout_policy(
		store: &mut Store,
		key: &str,
		route_target: RouteName,
		request_timeout_secs: u64,
	) -> timeout::Policy {
		let pol = timeout::Policy {
			request_timeout: Some(Duration::from_secs(request_timeout_secs)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};
		insert_traffic_policy(
			store,
			key,
			0,
			PolicyTarget::Route(route_target),
			Default::default(),
			TrafficPolicy::Timeout(pol.clone()),
		);
		pol
	}

	fn insert_traffic_policy(
		store: &mut Store,
		key: &str,
		creation_timestamp: i64,
		target: PolicyTarget,
		inheritance: PolicyInheritance,
		policy: TrafficPolicy,
	) {
		let policy_key: PolicyKey = strng::new(key);
		let targeted = TargetedPolicy {
			key: policy_key.clone(),
			name: None,
			target: target.clone(),
			creation_timestamp,
			inheritance,
			policy: policy.into(),
		};

		store.insert_policy(targeted);
	}

	fn create_access_log_policy(remove_item: &str) -> FrontendPolicy {
		FrontendPolicy::AccessLog(LoggingPolicy {
			preset: None,
			filter: None,
			add: Arc::new(OrderedStringMap::default()),
			remove: Arc::new(FzHashSet::new(vec![remove_item.into()])),
			otlp: None,
			database: None,
			access_log_policy: None,
		})
	}

	fn create_network_authorization_policy(cidr: &str) -> FrontendPolicy {
		FrontendPolicy::NetworkAuthorization(crate::types::frontend::NetworkAuthorization(
			crate::http::authorization::RuleSet::new(crate::http::authorization::PolicySet::new(
				vec![Arc::new(
					cel::Expression::new_strict(format!(r#"cidr("{cidr}").containsIP(source.address)"#))
						.unwrap(),
				)],
				vec![],
				vec![],
			)),
		))
	}

	#[test]
	fn declared_model_router_exists_without_models() {
		let mut store = Store::with_ipv6_enabled(true);
		let listener = strng::literal!("default/gw.http");
		let router_key = strng::literal!("/llm:router:httproute:default:tenant1:models");
		let declaration_key = strng::literal!("default/tenant1.00.http");

		store.insert_model_router(declaration_key.clone(), router_key.clone());
		let backend = store
			.backends
			.get(&router_key)
			.expect("declaration should create an empty router backend");
		assert!(matches!(&backend.backend, Backend::LLMRouter(_, _)));
		assert!(store.get_listener_routes(&listener).is_none());

		store.remove_model_router(declaration_key);
		assert!(!store.backends.contains_key(&router_key));
	}

	#[test]
	fn xds_model_route_builds_listener_llm_router() {
		use agent_xds::{Handler, XdsResource};

		use crate::types::proto::agent::backend_reference;
		use crate::types::proto::agent::model_route::concrete_model::ModelVisibility;
		use crate::types::proto::agent::model_route::{ConcreteModel, Kind};

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let listener_key = strng::literal!("default/gw.http");
		let model_route = crate::types::proto::agent::ModelRoute {
			key: "default/gpt-5-mini".to_string(),
			listener_key: listener_key.to_string(),
			router_key: String::new(),
			created: 0,
			r#match: Some(crate::types::proto::agent::model_route::Match {
				model: "gpt-5-mini".to_string(),
			}),
			kind: Some(Kind::ConcreteModel(ConcreteModel {
				model_visibility: ModelVisibility::Public as i32,
				backend: Some(crate::types::proto::agent::BackendReference {
					port: 0,
					kind: Some(backend_reference::Kind::Backend(
						"default/openai".to_string(),
					)),
				}),
				backend_policies: vec![],
				..Default::default()
			})),
			ai_policy: None,
			authorization: None,
		};

		let mut updates = vec![XdsUpdate::Update(XdsResource {
			name: strng::literal!("model/default/gpt-5-mini"),
			resource: ADPResource {
				kind: Some(XdsKind::ModelRoute(model_route.clone())),
			},
		})]
		.into_iter();
		updater
			.handle(Box::new(&mut updates))
			.expect("model route accepted");

		let store = updater.read();
		let route_key = Store::model_router_route_key(&listener_key);
		let backend_key = Store::model_router_backend_key(&listener_key);
		let routes = store
			.get_listener_routes(&listener_key)
			.expect("listener should have model router route");
		assert!(routes.contains(&route_key));
		let route = routes.iter().find(|route| route.key == route_key).unwrap();
		let matches_path = |path: &str| {
			let request = ::http::Request::builder()
				.uri(path)
				.body(crate::http::Body::empty())
				.unwrap();
			crate::http::route::best_match_for_route(route, &request).is_some()
		};
		for path in [
			"/v1/messages",
			"/v1/models",
			"/v1/audio/transcriptions",
			"/v1/ocr",
			"/model/claude/converse",
			"/model/claude/converse-stream",
			"/model/claude/invoke",
			"/model/claude/invoke-with-response-stream",
			"/v1beta/models/gemini:generateContent",
			"/v1beta/models/gemini:streamGenerateContent?alt=sse",
			"/v1beta/models/gemini:countTokens",
			"/v1/projects/p/locations/global/publishers/google/models/gemini:generateContent",
			"/v1/projects/p/locations/global/publishers/google/models/gemini:streamGenerateContent",
			"/v1/projects/p/locations/global/publishers/google/models/gemini:countTokens",
			"/v1/projects/p/locations/us/publishers/anthropic/models/claude:rawPredict",
			"/v1/projects/p/locations/us/publishers/anthropic/models/claude:streamRawPredict",
		] {
			assert!(matches_path(path), "{path}");
		}
		for path in [
			"/",
			"/custom",
			"/other/v1/messages",
			"/v1/messages/extra",
			"/foo/v1/models",
			"/other/model/claude/converse",
			"/model/claude/converse/extra",
			"/other/v1beta/models/gemini:generateContent",
			"/v1beta/models/gemini:generateContent/extra",
			"/v1beta/models/gemini:unsupported",
			"/other/v1/projects/p/locations/us/publishers/anthropic/models/claude:rawPredict",
			"/v1/projects/p/locations/us/publishers/anthropic/models/claude:rawPredict/extra",
		] {
			assert!(!matches_path(path), "{path}");
		}

		let backend = store
			.backends
			.get(&backend_key)
			.expect("model route should synthesize router backend");
		let Backend::LLMRouter(_, _) = &backend.backend else {
			panic!("expected model route to synthesize router backend");
		};
		drop(store);
		let dump = serde_json::to_value(updater.dump()).expect("config dump serializes");
		assert_eq!(
			dump
				.pointer("/models/0/key")
				.and_then(|value| value.as_str()),
			Some("default/gpt-5-mini")
		);
		assert_eq!(
			dump
				.pointer("/models/0/listenerKey")
				.and_then(|value| value.as_str()),
			Some("default/gw.http")
		);

		let second_model_route = crate::types::proto::agent::ModelRoute {
			key: "default/claude-haiku".to_string(),
			listener_key: listener_key.to_string(),
			router_key: String::new(),
			created: 0,
			r#match: Some(crate::types::proto::agent::model_route::Match {
				model: "claude-haiku".to_string(),
			}),
			kind: Some(Kind::ConcreteModel(ConcreteModel {
				model_visibility: ModelVisibility::Public as i32,
				backend: Some(crate::types::proto::agent::BackendReference {
					port: 0,
					kind: Some(backend_reference::Kind::Backend(
						"default/anthropic".to_string(),
					)),
				}),
				backend_policies: vec![],
				..Default::default()
			})),
			ai_policy: None,
			authorization: None,
		};
		let mut second_update = vec![XdsUpdate::Update(XdsResource {
			name: strng::literal!("model/default/claude-haiku"),
			resource: ADPResource {
				kind: Some(XdsKind::ModelRoute(second_model_route)),
			},
		})]
		.into_iter();
		updater
			.handle(Box::new(&mut second_update))
			.expect("second model route accepted");
		let store = updater.read();
		let backend = store
			.backends
			.get(&backend_key)
			.expect("model route should keep synthetic router backend");
		let Backend::LLMRouter(_, _) = &backend.backend else {
			panic!("expected model route to keep synthetic router backend");
		};
		drop(store);

		let mut removals = vec![
			XdsUpdate::<ADPResource>::Remove(strng::literal!("model/default/gpt-5-mini")),
			XdsUpdate::<ADPResource>::Remove(strng::literal!("model/default/claude-haiku")),
		]
		.into_iter();
		updater
			.handle(Box::new(&mut removals))
			.expect("model route removal accepted");
		let store = updater.read();
		assert!(
			store.get_listener_routes(&listener_key).is_none(),
			"last model route removal should remove synthetic route"
		);
		assert!(
			!store.backends.contains_key(&backend_key),
			"last model route removal should remove synthetic backend"
		);
		drop(store);

		let scoped_backend_key = strng::literal!("/llm:router:httproute:default:tenant1:models");
		let mut scoped_model_route = model_route;
		scoped_model_route.key = "default/gpt-5-mini.scoped".to_string();
		scoped_model_route.router_key = scoped_backend_key.to_string();
		let mut scoped_update = vec![XdsUpdate::Update(XdsResource {
			name: strng::literal!("model/default/gpt-5-mini.scoped"),
			resource: ADPResource {
				kind: Some(XdsKind::ModelRoute(scoped_model_route)),
			},
		})]
		.into_iter();
		updater
			.handle(Box::new(&mut scoped_update))
			.expect("scoped model route accepted");

		let store = updater.read();
		assert!(
			!store.backends.contains_key(&scoped_backend_key),
			"a model must not create an undeclared scoped router"
		);
		assert!(store.get_listener_routes(&listener_key).is_none());
		drop(store);

		let mut declaration = vec![XdsUpdate::Update(XdsResource {
			name: strng::literal!("model-router/default/tenant1.models"),
			resource: ADPResource {
				kind: Some(XdsKind::Backend(XdsBackend {
					key: "default/tenant1.00.http".to_string(),
					name: None,
					kind: Some(crate::types::proto::agent::backend::Kind::ModelRouter(
						crate::types::proto::agent::ModelRouterBackend {
							router_key: scoped_backend_key.to_string(),
						},
					)),
					inline_policies: vec![],
				})),
			},
		})]
		.into_iter();
		updater
			.handle(Box::new(&mut declaration))
			.expect("model router declaration accepted");

		let store = updater.read();
		let backend = store
			.backends
			.get(&scoped_backend_key)
			.expect("scoped model route should populate its HTTPRoute backend");
		assert!(matches!(&backend.backend, Backend::LLMRouter(_, _)));
		assert!(
			store.get_listener_routes(&listener_key).is_none(),
			"scoped model route should not synthesize an HTTP route"
		);
		drop(store);

		let mut scoped_removal = vec![XdsUpdate::<ADPResource>::Remove(strng::literal!(
			"model-router/default/tenant1.models"
		))]
		.into_iter();
		updater
			.handle(Box::new(&mut scoped_removal))
			.expect("model router declaration removal accepted");
		assert!(!updater.read().backends.contains_key(&scoped_backend_key));
	}

	#[test]
	fn xds_model_route_rebuilds_listener_scoped_routers() {
		use agent_xds::{Handler, XdsResource};

		use crate::types::proto::agent::backend_reference;
		use crate::types::proto::agent::model_route::concrete_model::ModelVisibility;
		use crate::types::proto::agent::model_route::{ConcreteModel, Kind};

		fn model_route(
			key: &str,
			listener_key: &str,
			name: &str,
		) -> crate::types::proto::agent::ModelRoute {
			crate::types::proto::agent::ModelRoute {
				key: key.to_string(),
				listener_key: listener_key.to_string(),
				router_key: String::new(),
				created: 0,
				r#match: Some(crate::types::proto::agent::model_route::Match {
					model: name.to_string(),
				}),
				kind: Some(Kind::ConcreteModel(ConcreteModel {
					model_visibility: ModelVisibility::Public as i32,
					backend: Some(crate::types::proto::agent::BackendReference {
						port: 0,
						kind: Some(backend_reference::Kind::Backend(format!("/default/{name}"))),
					}),
					backend_policies: vec![],
					..Default::default()
				})),
				ai_policy: None,
				authorization: None,
			}
		}

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let listener_a = strng::literal!("default/gw.a");
		let listener_b = strng::literal!("default/gw.b");

		let mut updates = vec![
			XdsUpdate::Update(XdsResource {
				name: strng::literal!("model/default/a"),
				resource: ADPResource {
					kind: Some(XdsKind::ModelRoute(model_route(
						"default/a",
						&listener_a,
						"a",
					))),
				},
			}),
			XdsUpdate::Update(XdsResource {
				name: strng::literal!("model/default/b"),
				resource: ADPResource {
					kind: Some(XdsKind::ModelRoute(model_route(
						"default/b",
						&listener_b,
						"b",
					))),
				},
			}),
			XdsUpdate::Update(XdsResource {
				name: strng::literal!("model/default/c"),
				resource: ADPResource {
					kind: Some(XdsKind::ModelRoute(model_route(
						"default/c",
						&listener_a,
						"c",
					))),
				},
			}),
		]
		.into_iter();
		updater
			.handle(Box::new(&mut updates))
			.expect("model routes accepted");

		let store = updater.read();
		let route_a = Store::model_router_route_key(&listener_a);
		let route_b = Store::model_router_route_key(&listener_b);
		let backend_a = Store::model_router_backend_key(&listener_a);
		let backend_b = Store::model_router_backend_key(&listener_b);
		assert!(
			store
				.get_listener_routes(&listener_a)
				.expect("listener A should have router route")
				.contains(&route_a)
		);
		assert!(
			store
				.get_listener_routes(&listener_b)
				.expect("listener B should have router route")
				.contains(&route_b)
		);
		let route = store
			.get_listener_routes(&listener_a)
			.expect("listener A route set exists")
			.get_by_name(&RouteName {
				name: strng::new("llm:request"),
				namespace: strng::new("internal"),
				rule_name: None,
				kind: None,
			})
			.expect("listener A route exists");
		assert_eq!(route.key, route_a);
		assert!(
			matches!(&route.backends[0].target, agent::RouteBackendTarget::Backend(key) if *key == backend_a),
			"synthetic route should point at listener-scoped router backend"
		);
		assert!(store.backends.contains_key(&backend_a));
		assert!(store.backends.contains_key(&backend_b));
		drop(store);

		let mut removals = vec![XdsUpdate::<ADPResource>::Remove(strng::literal!(
			"model/default/a"
		))]
		.into_iter();
		updater
			.handle(Box::new(&mut removals))
			.expect("model route removal accepted");
		let store = updater.read();
		assert!(
			store.get_listener_routes(&listener_a).is_some(),
			"listener A router should remain while another model route is attached"
		);
		assert!(store.backends.contains_key(&backend_a));
		assert!(store.backends.contains_key(&backend_b));
		drop(store);

		let mut removals = vec![XdsUpdate::<ADPResource>::Remove(strng::literal!(
			"model/default/c"
		))]
		.into_iter();
		updater
			.handle(Box::new(&mut removals))
			.expect("last listener A model route removal accepted");
		let store = updater.read();
		assert!(
			store.get_listener_routes(&listener_a).is_none(),
			"listener A router should be removed after last model route"
		);
		assert!(
			!store.backends.contains_key(&backend_a),
			"listener A backend should be removed after last model route"
		);
		assert!(
			store.get_listener_routes(&listener_b).is_some(),
			"listener B router should be unaffected"
		);
		assert!(
			store.backends.contains_key(&backend_b),
			"listener B backend should be unaffected"
		);
	}

	#[test]
	fn dump_includes_listener_routes() {
		let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let bind = BindSnapshot {
			bind: Arc::new(Bind {
				key: strng::literal!("bind"),
				address: "127.0.0.1:0".parse().unwrap(),
				protocol: BindProtocol::http,
				tunnel_protocol: TunnelProtocol::Direct,
				mode: agent::BindMode::Standard,
			}),
			listeners: Arc::new(ListenerSet::from_list([Listener {
				key: strng::literal!("listener"),
				name: ListenerName {
					gateway_name: strng::literal!("gw"),
					gateway_namespace: strng::literal!("ns"),
					listener_name: strng::literal!("listener"),
					listener_set: None,
				},
				hostname: strng::literal!("example.com"),
				protocol: ListenerProtocol::HTTP,
				..Default::default()
			}])),
		};
		let route = Route {
			key: strng::literal!("route"),
			service_key: None,
			service_port: 0,
			name: RouteName {
				name: strng::literal!("route"),
				namespace: strng::literal!("ns"),
				rule_name: None,
				kind: None,
			},
			hostnames: vec![],
			matches: vec![],
			llm_router: None,
			inline_policies: vec![],
			backends: vec![],
		};

		{
			let mut store = updater.write();
			store.insert_bind(Arc::unwrap_or_clone(bind.bind));
			for listener in bind.listeners.iter() {
				store.insert_listener(listener.clone(), strng::literal!("bind"));
			}
			store.insert_route(route, strng::literal!("listener"));
		}

		let dump = updater.dump();
		assert_eq!(dump.binds.len(), 1);
		let listener = dump.binds[0]
			.listeners
			.get(&strng::literal!("listener"))
			.expect("listener dump entry");
		assert!(
			listener
				.routes
				.as_ref()
				.is_some_and(|routes| routes.contains(&strng::literal!("route")))
		);
	}

	fn standard_bind(address: std::net::SocketAddr) -> BindSnapshot {
		BindSnapshot {
			bind: Arc::new(Bind {
				key: strng::literal!("bind"),
				address,
				protocol: BindProtocol::http,
				tunnel_protocol: TunnelProtocol::Direct,
				mode: agent::BindMode::Standard,
			}),
			listeners: Arc::new(ListenerSet::from_list([Listener {
				key: strng::literal!("listener"),
				name: ListenerName {
					gateway_name: strng::literal!("gw"),
					gateway_namespace: strng::literal!("ns"),
					listener_name: strng::literal!("listener"),
					listener_set: None,
				},
				hostname: strng::literal!("example.com"),
				protocol: ListenerProtocol::HTTP,
				..Default::default()
			}])),
		}
	}

	#[tokio::test]
	async fn last_reader_releases_old_store_on_admin_runtime_without_another_write() {
		let updater = StoreUpdater::with_admin_runtime(Store::default(), Some(Handle::current()));
		let mut bind = Arc::unwrap_or_clone(standard_bind("127.0.0.1:8080".parse().unwrap()).bind);
		bind.mode = agent::BindMode::Internal;
		let key = bind.key.clone();
		updater.write().insert_bind(bind);
		let old = Arc::downgrade(&updater.read().binds[&key]);

		let barrier = std::sync::Barrier::new(2);
		std::thread::scope(|scope| {
			scope.spawn(|| {
				let reader = updater.read();
				barrier.wait();
				barrier.wait();
				assert!(reader.binds.contains_key(&key));
			});
			barrier.wait();
			updater.write().remove_bind(key.clone());
			barrier.wait();
		});

		// The worker has exited, but this single-threaded admin runtime hasn't yielded yet.
		assert!(!updater.read().binds.contains_key(&key));
		assert!(old.upgrade().is_some(), "worker freed the old store");
		tokio::time::timeout(Duration::from_secs(1), async {
			while old.upgrade().is_some() {
				tokio::task::yield_now().await;
			}
		})
		.await
		.expect("admin runtime should free the old store without another update");
	}

	// Regression for issue #87: a static local config that cannot open its listener socket
	// must fail loudly (so startup can exit(1)) rather than silently binding nothing.
	#[test]
	fn sync_local_bind_failure_is_fatal() {
		// Hold an active listener so the same address cannot be bound again.
		let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
		let addr = occupied.local_addr().expect("probe addr");

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(false));
		let err = updater
			.sync_local(
				vec![standard_bind(addr)],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				Default::default(),
			)
			.expect_err("bind on an occupied port must fail");
		assert!(
			err.to_string().contains("failed to start bind listener"),
			"unexpected error: {err:#}"
		);
	}

	#[test]
	fn sync_local_preserves_ephemeral_listener_on_reload() {
		let updater = StoreUpdater::new(Store::with_ipv6_enabled(false));
		let mut events = updater.state.bind_events_rx.lock().unwrap().take().unwrap();
		let sync = |prev| {
			updater
				.sync_local(
					vec![standard_bind("127.0.0.1:0".parse().unwrap())],
					vec![],
					vec![],
					vec![],
					vec![],
					vec![],
					vec![],
					prev,
				)
				.unwrap()
		};
		let prev = sync(Default::default());
		let address = updater.read().binds["bind"].address;
		assert_ne!(address.port(), 0);
		let BindEvent::Add(_, _listeners) = events.try_recv().unwrap() else {
			panic!("expected a new listener");
		};

		let prev = sync(prev);
		assert_eq!(updater.read().binds["bind"].address, address);
		assert!(events.is_empty(), "reload should keep the same listener");

		updater
			.sync_local(vec![], vec![], vec![], vec![], vec![], vec![], vec![], prev)
			.expect("removing the bind should succeed");
		assert!(
			updater.read().listeners.is_empty(),
			"local bind removal must also remove its listeners"
		);
	}

	#[test]
	fn sync_local_new_bind_on_reload_failure_is_fatal() {
		let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
		let occupied_addr = occupied.local_addr().expect("probe addr");

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(false));
		let prev = updater
			.sync_local(
				vec![standard_bind("127.0.0.1:0".parse().unwrap())],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				Default::default(),
			)
			.expect("initial bind should succeed");

		let mut new_bind = standard_bind(occupied_addr);
		new_bind.key = strng::literal!("bind2");
		let err = updater
			.sync_local(
				vec![standard_bind("127.0.0.1:0".parse().unwrap()), new_bind],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![],
				prev,
			)
			.expect_err("adding a new bind on an occupied port after startup must fail");
		assert!(
			err.to_string().contains("failed to start bind listener"),
			"unexpected error: {err:#}"
		);
	}

	#[test]
	fn sync_local_bind_failure_still_applies_config() {
		let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
		let addr = occupied.local_addr().expect("probe addr");

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(false));
		let backend_key: BackendKey = strng::literal!("ns/backend");
		let backend = BackendWithPolicies {
			backend: Backend::Opaque(
				ResourceName::new(strng::literal!("backend"), strng::literal!("ns")),
				Target::Address("127.0.0.1:8080".parse().unwrap()),
			),
			inline_policies: vec![],
		};
		let _err = updater
			.sync_local(
				vec![standard_bind(addr)],
				vec![],
				vec![],
				vec![],
				vec![],
				vec![backend],
				vec![],
				Default::default(),
			)
			.expect_err("bind on an occupied port must fail");

		assert!(
			updater.read().backend(&backend_key).is_some(),
			"bind failure must not prevent the rest of sync_local from applying"
		);
	}

	#[test]
	fn delegated_child_dispatches_to_group_and_inherits_service_policies() {
		use crate::types::proto::agent::RouteName as XdsRouteName;
		use crate::types::proto::workload::NamespacedHostname as XdsNamespacedHostname;

		let updater = StoreUpdater::new(Store::with_ipv6_enabled(true));
		let listener = listener();
		let svc = NamespacedHostname {
			namespace: strng::literal!("ns"),
			hostname: strng::literal!("svc-a.ns.svc.cluster.local"),
		};
		let rgk: RouteGroupKey = strng::literal!("ns/svc-a-children");

		// Service-targeted timeout policy on svc-a. Service targets are stored
		// as Backend(Service { ... }) — the same view NamespacedHostname uses
		// in as_policy_target_ref().
		let svc_policy_key: PolicyKey = strng::literal!("svc-a-timeout");
		let svc_policy_target = PolicyTarget::Backend(BackendTarget::Service {
			hostname: svc.hostname.clone(),
			namespace: svc.namespace.clone(),
			port: None,
		});
		let svc_timeout = timeout::Policy {
			request_timeout: Some(Duration::from_secs(7)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};

		let xds_route = XdsRoute {
			key: "child-route".to_string(),
			listener_key: String::new(),
			service_key: Some(XdsNamespacedHostname {
				namespace: svc.namespace.to_string(),
				hostname: svc.hostname.to_string(),
			}),
			service_port: 0,
			route_group_key: Some(rgk.to_string()),
			name: Some(XdsRouteName {
				kind: "HTTPRoute".to_string(),
				name: "child".to_string(),
				namespace: "ns".to_string(),
				rule_name: None,
			}),
			hostnames: vec![],
			matches: vec![],
			backends: vec![],
			traffic_policies: vec![],
		};

		{
			let mut store = updater.write();
			store.insert_policy(TargetedPolicy {
				key: svc_policy_key.clone(),
				name: None,
				target: svc_policy_target.clone(),
				creation_timestamp: 0,
				inheritance: Default::default(),
				policy: TrafficPolicy::Timeout(svc_timeout.clone()).into(),
			});
			store
				.insert_xds_route(xds_route, &mut Diagnostics::default())
				.expect("insert_xds_route should succeed");
		}

		let store = updater.read();

		let group = store
			.lookup_route_group(&rgk)
			.expect("route should be in the route group");
		let in_group = group
			.iter()
			.find(|r| r.key == strng::literal!("child-route"))
			.expect("delegated child should be in the group");
		assert!(
			store.get_service_routes(&svc).is_none(),
			"route with route_group_key must not also live in service-keyed routes",
		);

		let pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: in_group.service_key.as_ref(),
			routes: vec![&in_group.name],
			route_inlines: vec![&[]],
		});
		assert_eq!(
			pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(svc_timeout),
			"Service-targeted policy on svc-a must apply when traffic reaches the delegated child",
		);
	}

	fn insert_policy_at_level(
		store: &mut Store,
		listener: &ListenerName,
		policy_name: &str,
		for_listener: bool,
		policy: FrontendPolicy,
		port: Option<u16>,
	) {
		insert_policy_at_level_with_timestamp(
			store,
			listener,
			policy_name,
			for_listener,
			0,
			policy,
			port,
		);
	}

	fn insert_policy_at_level_with_timestamp(
		store: &mut Store,
		listener: &ListenerName,
		policy_name: &str,
		for_listener: bool,
		creation_timestamp: i64,
		policy: FrontendPolicy,
		port: Option<u16>,
	) {
		let policy_key = strng::new(policy_name);
		let listener_name = if for_listener {
			Some(listener.listener_name.clone())
		} else {
			None
		};
		let target = PolicyTarget::Gateway(ListenerTarget {
			gateway_name: listener.gateway_name.clone(),
			gateway_namespace: listener.gateway_namespace.clone(),
			listener_name,
			port,
		});
		let policy = TargetedPolicy {
			key: policy_key.clone(),
			name: None,
			target: target.clone(),
			creation_timestamp,
			inheritance: Default::default(),
			policy: agent::PolicyType::Frontend(policy),
		};

		store.insert_policy(policy);
	}

	fn insert_gateway_level_frontend_policy(
		store: &mut Store,
		listener: &ListenerName,
		remove_item: &str,
	) {
		insert_policy_at_level(
			store,
			listener,
			"gw_frontend_policy",
			false,
			create_access_log_policy(remove_item),
			None,
		);
	}

	fn insert_listener_level_frontend_policy(
		store: &mut Store,
		listener: &ListenerName,
		remove_item: &str,
	) {
		insert_policy_at_level(
			store,
			listener,
			"listener_frontend_policy",
			true,
			create_access_log_policy(remove_item),
			None,
		);
	}

	fn insert_gateway_level_network_authorization_policy(
		store: &mut Store,
		listener: &ListenerName,
		policy_name: &str,
		cidr: &str,
	) {
		insert_policy_at_level(
			store,
			listener,
			policy_name,
			false,
			create_network_authorization_policy(cidr),
			None,
		);
	}

	fn insert_port_level_frontend_policy(
		store: &mut Store,
		listener: &ListenerName,
		port: u16,
		remove_item: &str,
	) {
		insert_policy_at_level(
			store,
			listener,
			"port_frontend_policy",
			false,
			create_access_log_policy(remove_item),
			Some(port),
		);
	}

	fn logging_policy(json: serde_json::Value) -> FrontendPolicy {
		let mut pol: LoggingPolicy =
			serde_json::from_value(json).expect("logging policy should deserialize");
		pol.init_access_log_policy();
		FrontendPolicy::AccessLog(pol)
	}

	/// Stdout-only access log policy: a filter plus one added attribute.
	fn stdout_access_log_policy() -> FrontendPolicy {
		logging_policy(serde_json::json!({
			"filter": "response.code == 503",
			"add": {"request_body": "request.body"},
		}))
	}

	/// OTLP-exporting access log policy with its own added attribute.
	fn otlp_access_log_policy() -> FrontendPolicy {
		logging_policy(serde_json::json!({
			"add": {"probe.const": "\"canary-const\""},
			"otlp": {
				"host": "otlp.example.com:4317",
				"fields": {"add": {"probe.const": "\"canary-const\""}},
			},
		}))
	}

	fn insert_gateway_frontend_policy(
		store: &mut Store,
		listener: &ListenerName,
		name: &str,
		creation_timestamp: i64,
		policy: FrontendPolicy,
	) {
		insert_policy_at_level_with_timestamp(
			store,
			listener,
			name,
			false,
			creation_timestamp,
			policy,
			None,
		);
	}

	fn resolve_two_gateway_access_log_policies(order_swapped: bool) -> FrontendPolices {
		let listener = listener();
		let mut store = Store::default();
		let (first, second) = if order_swapped {
			("policy-b", "policy-a")
		} else {
			("policy-a", "policy-b")
		};
		let (first_pol, first_created, second_pol, second_created) = if order_swapped {
			(otlp_access_log_policy(), 10, stdout_access_log_policy(), 20)
		} else {
			(stdout_access_log_policy(), 20, otlp_access_log_policy(), 10)
		};
		insert_gateway_frontend_policy(&mut store, &listener, first, first_created, first_pol);
		insert_gateway_frontend_policy(&mut store, &listener, second, second_created, second_pol);
		store.listener_frontend_policies(&listener, None, None)
	}

	fn assert_access_log_policy_is_self_consistent(pol: &FrontendPolices) {
		let access_log = pol
			.access_log
			.as_ref()
			.expect("an access log policy should be selected");
		match (&access_log.access_log_policy, &pol.access_log_otlp) {
			(None, None) => {},
			(Some(selected), Some(exporter)) => assert!(
				Arc::ptr_eq(selected, exporter),
				"the OTLP exporter must come from the selected access log policy",
			),
			(None, Some(_)) => panic!("an OTLP exporter was taken from a different policy"),
			(Some(_), None) => panic!("the selected policy's OTLP exporter was dropped"),
		}
	}

	/// Selecting one access log policy must select its exporter as part of the same unit.
	#[test]
	fn frontend_access_log_selection_does_not_split_across_policies() {
		let stdout = stdout_access_log_policy();
		let otlp = otlp_access_log_policy();

		let mut stdout_selected = FrontendPolices::default();
		stdout_selected.set_if_empty(&stdout);
		stdout_selected.set_if_empty(&otlp);
		assert_access_log_policy_is_self_consistent(&stdout_selected);
		assert!(
			stdout_selected
				.access_log
				.as_ref()
				.unwrap()
				.filter
				.is_some()
		);

		let mut otlp_selected = FrontendPolices::default();
		otlp_selected.set_if_empty(&otlp);
		otlp_selected.set_if_empty(&stdout);
		assert_access_log_policy_is_self_consistent(&otlp_selected);
		assert!(
			otlp_selected
				.access_log
				.as_ref()
				.unwrap()
				.add
				.contains_key("probe.const")
		);
	}

	/// Conflicting policies at the same attachment level select the oldest policy as one unit,
	/// regardless of key or insertion order.
	#[test]
	fn frontend_access_log_selection_prefers_oldest() {
		for order_swapped in [false, true] {
			let pol = resolve_two_gateway_access_log_policies(order_swapped);
			let access_log = pol
				.access_log
				.as_ref()
				.expect("an access log policy should be selected");
			assert!(access_log.filter.is_none());
			assert!(access_log.add.contains_key("probe.const"));
		}
	}

	#[test]
	fn route_policies_are_kind_scoped() {
		let mut store = Store::default();
		let listener = listener();

		let http_route = route("r", "ns", Some("HTTPRoute"));
		let grpc_route = route("r", "ns", Some("GRPCRoute"));

		let http_timeout = insert_route_timeout_policy(&mut store, "p-http", http_route.clone(), 1);
		let grpc_timeout = insert_route_timeout_policy(&mut store, "p-grpc", grpc_route.clone(), 2);

		let http_pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: None,
			routes: vec![&http_route],
			route_inlines: vec![&[]],
		});
		assert_eq!(
			http_pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(http_timeout)
		);

		let grpc_pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: None,
			routes: vec![&grpc_route],
			route_inlines: vec![&[]],
		});
		assert_eq!(
			grpc_pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(grpc_timeout)
		);
	}

	#[test]
	fn same_level_route_policy_selects_oldest() {
		let mut store = Store::default();
		let listener = listener();
		let route = route("r", "ns", Some("HTTPRoute"));
		let newer = timeout::Policy {
			request_timeout: Some(Duration::from_secs(1)),
			..Default::default()
		};
		let older = timeout::Policy {
			request_timeout: Some(Duration::from_secs(2)),
			..Default::default()
		};
		insert_traffic_policy(
			&mut store,
			"a-newer",
			20,
			PolicyTarget::Route(route.clone()),
			PolicyInheritance::Default,
			TrafficPolicy::Timeout(newer),
		);
		insert_traffic_policy(
			&mut store,
			"z-older",
			10,
			PolicyTarget::Route(route.clone()),
			PolicyInheritance::Default,
			TrafficPolicy::Timeout(older.clone()),
		);

		let selected = store
			.route_policies(&RoutePath {
				listener: &listener,
				service: None,
				routes: vec![&route],
				route_inlines: vec![&[]],
			})
			.timeout
			.select("timeout", &request_for_policy_selection())
			.as_deref()
			.cloned();
		assert_eq!(selected, Some(older));
	}

	#[test]
	fn route_policies_include_listenerset_targets() {
		let mut store = Store::default();
		let listener_set = ResourceName::new(strng::new("my-ls"), strng::new("default"));
		let listener_a = ListenerName {
			listener_name: strng::new("listener-a"),
			listener_set: Some(listener_set.clone()),
			..listener()
		};
		let listener_b = ListenerName {
			listener_name: strng::new("listener-b"),
			listener_set: Some(listener_set),
			..listener()
		};
		let set_timeout = timeout::Policy {
			request_timeout: Some(Duration::from_secs(1)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};
		let section_timeout = timeout::Policy {
			request_timeout: Some(Duration::from_secs(2)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};
		insert_traffic_policy(
			&mut store,
			"listenerset-timeout",
			0,
			PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: None,
			}),
			PolicyInheritance::Default,
			TrafficPolicy::Timeout(set_timeout.clone()),
		);
		insert_traffic_policy(
			&mut store,
			"listenerset-section-timeout",
			0,
			PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: Some(strng::new("listener-a")),
			}),
			PolicyInheritance::Default,
			TrafficPolicy::Timeout(section_timeout.clone()),
		);

		let selected_timeout = |listener| {
			store
				.route_policies(&RoutePath {
					listener,
					service: None,
					routes: vec![],
					route_inlines: vec![],
				})
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned()
		};

		assert_eq!(selected_timeout(&listener_a), Some(section_timeout));
		assert_eq!(selected_timeout(&listener_b), Some(set_timeout));
	}

	#[test]
	fn backend_policies_include_listenerset_targets() {
		let mut store = Store::default();
		store.insert_policy(TargetedPolicy {
			key: strng::new("listenerset-authz"),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(BackendTrafficPolicy::Authorization(
				crate::types::agent::Authorization(Arc::new(crate::http::authorization::RuleSet::new(
					crate::http::authorization::PolicySet::new(
						vec![Arc::new(cel::Expression::new_strict("true").unwrap())],
						vec![],
						vec![],
					),
				))),
			)),
		});
		let in_set = ListenerName {
			listener_set: Some(ResourceName::new(
				strng::new("my-ls"),
				strng::new("default"),
			)),
			..listener()
		};
		let authorization = |listener| {
			store
				.backend_policies(
					BackendTargetRef::Backend {
						name: "test-backend",
						namespace: "test-ns",
						section: None,
						kind: None,
					},
					&[],
					Some(RoutePath {
						listener,
						service: None,
						routes: vec![],
						route_inlines: vec![],
					}),
				)
				.authorization
				.as_ref()
				.is_some()
		};

		assert!(authorization(&in_set));
		assert!(!authorization(&listener()));
	}

	#[test]
	fn gateway_policies_honor_override_inheritance() {
		let mut store = Store::default();
		let name = ListenerName {
			listener_set: Some(ResourceName::new(
				strng::new("my-ls"),
				strng::new("default"),
			)),
			..listener()
		};
		let mut insert = |key: &str, target, inheritance, mode| {
			store.insert_policy(TargetedPolicy {
				key: strng::new(key),
				name: None,
				creation_timestamp: 0,
				target,
				inheritance,
				policy: (
					TrafficPolicy::APIKey(RequestPolicy::single(http::apikey::APIKeyAuthentication {
						users: Default::default(),
						globals: Default::default(),
						mode,
						location: Default::default(),
					})),
					agent::PolicyPhase::Gateway,
				)
					.into(),
			});
		};
		insert(
			"gateway",
			PolicyTarget::Gateway(ListenerTarget {
				gateway_name: name.gateway_name.clone(),
				gateway_namespace: name.gateway_namespace.clone(),
				listener_name: None,
				port: None,
			}),
			PolicyInheritance::Override,
			http::apikey::Mode::Strict,
		);
		insert(
			"listenerset",
			PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: None,
			}),
			PolicyInheritance::Default,
			http::apikey::Mode::Optional,
		);

		let pol = store.gateway_policies(
			&strng::literal!("8080/ns/gw"),
			&Listener {
				name,
				..Default::default()
			},
		);
		let selected = pol
			.api_key
			.select("apiKey", &request_for_policy_selection())
			.unwrap();
		assert!(selected.mode == http::apikey::Mode::Strict);
	}

	#[test]
	fn route_policies_give_precedence_to_later_routes_in_path() {
		let mut store = Store::default();
		let listener = listener();
		let parent_route = route("parent", "ns", Some("HTTPRoute"));
		let child_route = route("child", "ns", Some("HTTPRoute"));

		let parent_timeout =
			insert_route_timeout_policy(&mut store, "p-parent", parent_route.clone(), 1);
		let child_timeout = insert_route_timeout_policy(&mut store, "p-child", child_route.clone(), 2);

		let pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: None,
			routes: vec![&parent_route, &child_route],
			route_inlines: vec![&[], &[]],
		});

		assert_ne!(parent_timeout, child_timeout);
		assert_eq!(
			pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(child_timeout)
		);
	}

	#[test]
	fn route_policies_preserve_inline_policy_route_specificity() {
		let mut store = Store::default();
		let listener = listener();
		let parent_route = route("parent", "ns", Some("HTTPRoute"));
		let child_route = route("child", "ns", Some("HTTPRoute"));

		let parent_timeout = timeout::Policy {
			request_timeout: Some(Duration::from_secs(1)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};
		let child_timeout = insert_route_timeout_policy(&mut store, "p-child", child_route.clone(), 2);
		let parent_inline = [TrafficPolicy::Timeout(parent_timeout.clone())];

		let pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: None,
			routes: vec![&parent_route, &child_route],
			route_inlines: vec![&parent_inline, &[]],
		});

		assert_ne!(parent_timeout, child_timeout);
		assert_eq!(
			pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(child_timeout)
		);
	}

	#[test]
	fn route_policy_override_stops_more_specific_policy_type_inheritance() {
		let mut store = Store::default();
		let listener = listener();
		let route = route("route", "ns", Some("HTTPRoute"));
		let gateway_timeout = timeout::Policy {
			request_timeout: Some(Duration::from_secs(1)),
			backend_request_timeout: None,
			response_idle_timeout: None,
		};
		insert_traffic_policy(
			&mut store,
			"gateway-timeout",
			0,
			PolicyTarget::Gateway(agent::ListenerTarget {
				gateway_name: listener.gateway_name.clone(),
				gateway_namespace: listener.gateway_namespace.clone(),
				listener_name: None,
				port: None,
			}),
			PolicyInheritance::Default,
			TrafficPolicy::Timeout(gateway_timeout.clone()),
		);
		insert_traffic_policy(
			&mut store,
			"listener-override",
			0,
			PolicyTarget::Gateway(agent::ListenerTarget {
				gateway_name: listener.gateway_name.clone(),
				gateway_namespace: listener.gateway_namespace.clone(),
				listener_name: Some(listener.listener_name.clone()),
				port: None,
			}),
			PolicyInheritance::Override,
			TrafficPolicy::HostRewrite(agent::HostRedirectOverride::None),
		);
		let route_timeout = insert_route_timeout_policy(&mut store, "route-timeout", route.clone(), 3);
		insert_traffic_policy(
			&mut store,
			"route-host-rewrite",
			0,
			PolicyTarget::Route(route.clone()),
			PolicyInheritance::Default,
			TrafficPolicy::HostRewrite(agent::HostRedirectOverride::Auto),
		);

		let pols = store.route_policies(&RoutePath {
			listener: &listener,
			service: None,
			routes: vec![&route],
			route_inlines: vec![&[]],
		});

		assert_ne!(gateway_timeout, route_timeout);
		assert_eq!(
			pols
				.timeout
				.select("timeout", &request_for_policy_selection())
				.as_deref()
				.cloned(),
			Some(route_timeout)
		);
		assert_eq!(
			pols
				.hostname_rewrite
				.select("hostname rewrite", &request_for_policy_selection())
				.as_deref()
				.copied(),
			Some(agent::HostRedirectOverride::None)
		);
	}

	/// Tests that frontend policies at listener level take precedence over gateway level policies
	#[test]
	fn frontend_policy_listener_precedence() {
		let mut store = Store::default();
		let listener = listener();

		// Insert both gateway and listener level frontend policies
		insert_gateway_level_frontend_policy(&mut store, &listener, "gw_remove");
		insert_listener_level_frontend_policy(&mut store, &listener, "listener_remove");

		let merged_pols = store.listener_frontend_policies(&listener, None, None);
		// Verify that listener policy takes precedence over gateway policy
		assert!(
			merged_pols.access_log.is_some(),
			"Expected access log policy to be present"
		);

		let access_log = merged_pols.access_log.as_ref().unwrap();
		assert!(
			access_log.remove.contains("listener_remove"),
			"Expected listener policy to take precedence for remove field"
		);
		assert!(
			!access_log.remove.contains("gw_remove"),
			"Gateway policy should not override listener policy"
		);
	}

	#[test]
	fn frontend_policy_gateway_port_inherits_gateway_level() {
		let mut store = Store::default();
		let listener = listener();

		insert_gateway_level_frontend_policy(&mut store, &listener, "gw_remove");

		let access_log = store
			.frontend_policies(PolicyTargetRef::Gateway {
				gateway_name: listener.gateway_name.as_ref(),
				gateway_namespace: listener.gateway_namespace.as_ref(),
				listener_name: None,
				port: Some(15008),
			})
			.access_log
			.expect("expected gateway policy to apply");

		assert!(access_log.remove.contains("gw_remove"));
	}

	#[test]
	fn frontend_network_authorization_policies_merge() {
		let mut store = Store::default();
		let listener = listener();
		insert_gateway_level_network_authorization_policy(
			&mut store,
			&listener,
			"gw-frontend-network-authz-1",
			"10.0.0.0/8",
		);
		insert_gateway_level_network_authorization_policy(
			&mut store,
			&listener,
			"gw-frontend-network-authz-2",
			"192.168.0.0/16",
		);

		let merged_pols = store.frontend_policies(listener.as_gateway_target_ref());
		let network_authz = merged_pols
			.network_authorization
			.as_ref()
			.expect("expected merged network authorization");

		assert!(
			network_authz
				.apply(&crate::cel::Executor::new_source(
					&crate::cel::SourceContext {
						address: "10.1.2.3".parse().unwrap(),
						port: 12345,
						raw_address: "10.1.2.3".parse().unwrap(),
						raw_port: 12345,
						tls_info: None,
						tls_handshake: None,
						unverified_workload: None,
						connect_headers: http::HeaderMap::new(),
					}
				))
				.is_ok()
		);
		assert!(
			network_authz
				.apply(&crate::cel::Executor::new_source(
					&crate::cel::SourceContext {
						address: "192.168.1.2".parse().unwrap(),
						port: 12345,
						raw_address: "192.168.1.2".parse().unwrap(),
						raw_port: 12345,
						tls_info: None,
						tls_handshake: None,
						unverified_workload: None,
						connect_headers: http::HeaderMap::new(),
					}
				))
				.is_ok()
		);
		assert!(
			network_authz
				.apply(&crate::cel::Executor::new_source(
					&crate::cel::SourceContext {
						address: "172.16.0.1".parse().unwrap(),
						port: 12345,
						raw_address: "172.16.0.1".parse().unwrap(),
						raw_port: 12345,
						tls_info: None,
						tls_handshake: None,
						unverified_workload: None,
						connect_headers: http::HeaderMap::new(),
					}
				))
				.is_err()
		);
	}

	#[test]
	fn frontend_policy_port_precedence() {
		let mut store = Store::default();
		let listener = listener();

		insert_gateway_level_frontend_policy(&mut store, &listener, "gw_remove");
		insert_port_level_frontend_policy(&mut store, &listener, 15008, "port_remove");
		insert_listener_level_frontend_policy(&mut store, &listener, "listener_remove");

		let merged_pols = store.listener_frontend_policies(&listener, Some(15008), None);
		let access_log = merged_pols.access_log.as_ref().unwrap();
		assert!(access_log.remove.contains("listener_remove"));
		assert!(!access_log.remove.contains("port_remove"));
		assert!(!access_log.remove.contains("gw_remove"));

		let merged_pols = store.listener_frontend_policies(&listener, Some(15009), None);
		let access_log = merged_pols.access_log.as_ref().unwrap();
		assert!(access_log.remove.contains("listener_remove"));

		let listener_without_listener_policy = ListenerName {
			gateway_name: listener.gateway_name.clone(),
			gateway_namespace: listener.gateway_namespace.clone(),
			listener_name: strng::literal!("other"),
			listener_set: None,
		};
		let merged_pols =
			store.listener_frontend_policies(&listener_without_listener_policy, Some(15008), None);
		let access_log = merged_pols.access_log.as_ref().unwrap();
		assert!(access_log.remove.contains("port_remove"));
		assert!(!access_log.remove.contains("gw_remove"));
	}

	#[test]
	fn gateway_target_cannot_mix_listener_and_port() {
		let target = ListenerTarget {
			gateway_name: strng::literal!("gw"),
			gateway_namespace: strng::literal!("ns"),
			listener_name: Some(strng::literal!("listener")),
			port: Some(15008),
		};

		assert!(target.validate().is_err());
	}

	#[test]
	fn xds_bind_uses_ipv4_when_ipv6_disabled() {
		use std::net::{IpAddr, Ipv4Addr};

		let xds_bind = XdsBind {
			key: "test-bind".to_string(),
			port: 8080,
			protocol: 0,        // HTTP
			tunnel_protocol: 0, // Direct
			mode: 0,            // Standard
		};

		let bind = Bind::from_xds(&xds_bind, false, &mut Diagnostics::default()).unwrap();
		assert_eq!(bind.address.port(), 8080);
		assert_eq!(bind.address.ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));
	}

	#[cfg(target_family = "unix")]
	#[test]
	fn xds_bind_uses_ipv6_when_ipv6_enabled_on_unix() {
		use std::net::{IpAddr, Ipv6Addr};

		let xds_bind = XdsBind {
			key: "test-bind".to_string(),
			port: 9090,
			protocol: 0,        // HTTP
			tunnel_protocol: 0, // Direct
			mode: 0,            // Standard
		};

		let bind = Bind::from_xds(&xds_bind, true, &mut Diagnostics::default()).unwrap();
		assert_eq!(bind.address.port(), 9090);
		assert_eq!(bind.address.ip(), IpAddr::V6(Ipv6Addr::UNSPECIFIED));
	}

	/// Tests backend policy merging precedence:
	/// Inline policies > Attached policies (with SubBackend > Backend among attached)
	#[test]
	fn backend_policy_merging_precedence() {
		use crate::http::filters::HeaderModifier;

		let mut store = Store::default();

		// Create backend-attached policy - sets x-foo=bar
		let backend_attached_policy_key: PolicyKey = strng::new("backend-attached-policy");
		let backend_attached_policy = TargetedPolicy {
			key: backend_attached_policy_key.clone(),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Backend(BackendTarget::Backend {
				name: strng::new("test-backend"),
				namespace: strng::new("test-ns"),
				section: None,
				kind: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(BackendTrafficPolicy::RequestHeaderModifier(
				HeaderModifier {
					add: vec![],
					set: vec![(
						::http::HeaderName::from_static("x-foo"),
						::http::HeaderValue::from_static("bar"),
					)],
					remove: vec![],
					invalid: None,
				},
			)),
		};
		store.insert_policy(backend_attached_policy);

		// Create section-level attached policy - sets x-foo=bar3
		let section_policy_key: PolicyKey = strng::new("section-policy");
		let section_policy = TargetedPolicy {
			key: section_policy_key.clone(),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Backend(BackendTarget::Backend {
				name: strng::new("test-backend"),
				namespace: strng::new("test-ns"),
				section: Some(strng::new("target")),
				kind: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(BackendTrafficPolicy::RequestHeaderModifier(
				HeaderModifier {
					add: vec![],
					set: vec![(
						::http::HeaderName::from_static("x-foo"),
						::http::HeaderValue::from_static("bar3"),
					)],
					remove: vec![],
					invalid: None,
				},
			)),
		};
		store.insert_policy(section_policy);

		// Create inline policies - sets x-foo=bar2
		let backend_inline_policies = vec![BackendTrafficPolicy::RequestHeaderModifier(
			HeaderModifier {
				add: vec![],
				set: vec![(
					::http::HeaderName::from_static("x-foo"),
					::http::HeaderValue::from_static("bar2"),
				)],
				remove: vec![],
				invalid: None,
			},
		)];

		// Test case 1: Inline policy beats backend attached policy
		let policies_no_section = store.backend_policies(
			BackendTargetRef::Backend {
				name: "test-backend",
				namespace: "test-ns",
				section: None,
				kind: None,
			},
			&[&backend_inline_policies],
			None,
		);

		assert!(
			policies_no_section.request_header_modifier.is_some(),
			"Expected request header modifier to be present"
		);
		let modifier = policies_no_section
			.request_header_modifier
			.as_ref()
			.unwrap();
		assert_eq!(
			modifier.set.len(),
			1,
			"Expected exactly one header to be set"
		);
		assert_eq!(
			modifier.set[0],
			(
				::http::HeaderName::from_static("x-foo"),
				::http::HeaderValue::from_static("bar2")
			),
			"Inline policy (bar2) should win over backend attached policy (bar)"
		);

		// Test case 2: Inline policy beats section attached policy
		let policies_with_section = store.backend_policies(
			BackendTargetRef::Backend {
				name: "test-backend",
				namespace: "test-ns",
				section: Some("target"),
				kind: None,
			},
			&[&backend_inline_policies],
			None,
		);

		assert!(
			policies_with_section.request_header_modifier.is_some(),
			"Expected request header modifier to be present"
		);
		let modifier = policies_with_section
			.request_header_modifier
			.as_ref()
			.unwrap();
		assert_eq!(
			modifier.set.len(),
			1,
			"Expected exactly one header to be set"
		);
		assert_eq!(
			modifier.set[0],
			(
				::http::HeaderName::from_static("x-foo"),
				::http::HeaderValue::from_static("bar2")
			),
			"Inline policy (bar2) should win over section attached policy (bar3)"
		);

		// Test case 3: Without inline policies, backend attached policy is used
		let policies_no_inline = store.backend_policies(
			BackendTargetRef::Backend {
				name: "test-backend",
				namespace: "test-ns",
				section: None,
				kind: None,
			},
			&[],
			None,
		);

		assert!(
			policies_no_inline.request_header_modifier.is_some(),
			"Expected request header modifier to be present"
		);
		let modifier = policies_no_inline.request_header_modifier.as_ref().unwrap();
		assert_eq!(
			modifier.set.len(),
			1,
			"Expected exactly one header to be set"
		);
		assert_eq!(
			modifier.set[0],
			(
				::http::HeaderName::from_static("x-foo"),
				::http::HeaderValue::from_static("bar")
			),
			"Backend attached policy (bar) should be used when no inline policies exist"
		);

		// Test case 4: Without inline policies, section attached policy beats backend attached
		let policies_section_no_inline = store.backend_policies(
			BackendTargetRef::Backend {
				name: "test-backend",
				namespace: "test-ns",
				section: Some("target"),
				kind: None,
			},
			&[],
			None,
		);

		assert!(
			policies_section_no_inline.request_header_modifier.is_some(),
			"Expected request header modifier to be present"
		);
		let modifier = policies_section_no_inline
			.request_header_modifier
			.as_ref()
			.unwrap();
		assert_eq!(
			modifier.set.len(),
			1,
			"Expected exactly one header to be set"
		);
		assert_eq!(
			modifier.set[0],
			(
				::http::HeaderName::from_static("x-foo"),
				::http::HeaderValue::from_static("bar3")
			),
			"Section attached policy (bar3) should win over backend attached policy (bar)"
		);
	}

	#[test]
	fn backend_ai_policy_merge_preserves_routes_and_prompt_guard() {
		use crate::llm::policy::{
			PromptGuard, RegexRule, RegexRules, RequestGuard, RequestGuardKind, SortedRoutes,
			default_content_scope,
		};
		use crate::llm::{self, RouteType};

		let mut routes = SortedRoutes::default();
		routes.insert(strng::new("/v1/messages"), RouteType::Messages);
		routes.insert(strng::new("*"), RouteType::Passthrough);

		let routes_policy = BackendTrafficPolicy::AI(Arc::new(llm::Policy {
			routes,
			..Default::default()
		}));
		let rules: Arc<Vec<RegexRule>> = vec![RegexRule::Regex {
			pattern: regex::Regex::new("secret").unwrap(),
		}]
		.into();
		let prompt_guard_policy = BackendTrafficPolicy::AI(Arc::new(llm::Policy {
			prompt_guard: Some(PromptGuard {
				streaming: Default::default(),
				request: vec![RequestGuard {
					rejection: Default::default(),
					scope: default_content_scope(),
					kind: RequestGuardKind::Regex(RegexRules {
						action: Default::default(),
						rules: rules.clone(),
					}),
				}],
				response: vec![],
			}),
			..Default::default()
		}));

		let inline_policies = vec![prompt_guard_policy, routes_policy];
		let policies = Store::default().backend_policies(
			BackendTargetRef::Backend {
				name: "test-backend",
				namespace: "test-ns",
				section: None,
				kind: None,
			},
			&[&inline_policies],
			None,
		);
		let policy = policies.llm.expect("expected merged AI policy");

		assert!(
			policy.prompt_guard.is_some(),
			"prompt guard config should be preserved"
		);
		let RequestGuardKind::Regex(merged) = &policy.prompt_guard.as_ref().unwrap().request[0].kind
		else {
			panic!("expected a regex guard");
		};
		assert!(Arc::ptr_eq(&merged.rules, &rules));
		assert_eq!(policy.resolve_route("/v1/messages"), RouteType::Messages);
		assert_eq!(policy.resolve_route("/v1/models"), RouteType::Passthrough);
	}

	#[test]
	fn llm_config_merges() {
		use crate::llm::policy::{
			PromptEnrichment, PromptGuard, RegexRule, RegexRules, RequestGuard, RequestGuardKind,
			SortedRoutes, default_content_scope,
		};
		use crate::llm::{self, RouteType, SimpleChatCompletionMessage};

		// attached policy (e.g. AgentgatewayPolicy.ai) with prompt guard and enrichment
		let attached = BackendPolicies {
			llm: Some(Arc::new(llm::Policy {
				prompt_guard: Some(PromptGuard {
					streaming: Default::default(),
					request: vec![RequestGuard {
						rejection: Default::default(),
						scope: default_content_scope(),
						kind: RequestGuardKind::Regex(RegexRules {
							action: Default::default(),
							rules: vec![RegexRule::Regex {
								pattern: regex::Regex::new("blocked-word").unwrap(),
							}]
							.into(),
						}),
					}],
					response: vec![],
				}),
				prompts: Some(PromptEnrichment {
					prepend: vec![SimpleChatCompletionMessage {
						role: strng::new("system"),
						content: strng::new("You are a helpful assistant."),
					}],
					append: vec![],
				}),
				..Default::default()
			})),
			..Default::default()
		};

		// provider level policy (e.g. AgentgatewayBackend.ai.groups.providers.policies)
		let mut routes = SortedRoutes::default();
		routes.insert(strng::new("/v1/messages"), RouteType::Messages);
		let provider = BackendPolicies {
			llm: Some(Arc::new(llm::Policy {
				model_aliases: std::collections::HashMap::from([(
					strng::new("fast"),
					strng::new("gpt-4.1-nano"),
				)]),
				routes,
				..Default::default()
			})),
			..Default::default()
		};

		let effective = attached.merge(provider).llm.expect("expected AI policy");
		assert!(
			effective.prompt_guard.is_some(),
			"provider-level AI config must not disable the attached prompt guard"
		);
		assert!(
			effective.prompts.is_some(),
			"provider-level AI config must not disable the attached prompt enrichment"
		);
		assert_eq!(
			effective.model_aliases.get(&strng::new("fast")),
			Some(&strng::new("gpt-4.1-nano"))
		);
		assert_eq!(effective.resolve_route("/v1/messages"), RouteType::Messages);
	}

	#[test]
	fn listenerset_targeted_policy_is_found_via_listener_frontend_policies() {
		let mut store = Store::default();

		// Insert a policy targeting a ListenerSet
		let policy_key: PolicyKey = strng::new("ls-policy");
		let targeted = TargetedPolicy {
			key: policy_key.clone(),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: None,
			}),
			inheritance: Default::default(),
			policy: agent::PolicyType::Frontend(create_access_log_policy("ls_remove")),
		};
		store.insert_policy(targeted);

		// Create a ListenerName that belongs to the ListenerSet
		let listener = ListenerName {
			gateway_name: strng::new("gw"),
			gateway_namespace: strng::new("ns"),
			listener_name: strng::new("listener"),
			listener_set: Some(ResourceName::new(
				strng::new("my-ls"),
				strng::new("default"),
			)),
		};

		let pols = store.listener_frontend_policies(&listener, None, None);
		let access_log = pols
			.access_log
			.as_ref()
			.expect("expected access log policy from ListenerSet target");
		assert!(
			access_log.remove.contains("ls_remove"),
			"ListenerSet-targeted policy should be found via listener_frontend_policies"
		);
	}

	#[test]
	fn listenerset_section_targeted_policy_applies_only_to_named_listener() {
		let mut store = Store::default();

		let policy_key: PolicyKey = strng::new("ls-section-policy");
		// Policy targets ListenerSet/my-ls with sectionName: listener-a
		let targeted = TargetedPolicy {
			key: policy_key.clone(),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::ListenerSet(ListenerSetTarget {
				name: strng::new("my-ls"),
				namespace: strng::new("default"),
				section: Some(strng::new("listener-a")),
			}),
			inheritance: Default::default(),
			policy: agent::PolicyType::Frontend(create_access_log_policy("section_remove")),
		};
		store.insert_policy(targeted);

		// listener-a: should match
		let listener_a = ListenerName {
			gateway_name: strng::new("gw"),
			gateway_namespace: strng::new("ns"),
			listener_name: strng::new("listener-a"),
			listener_set: Some(ResourceName::new(
				strng::new("my-ls"),
				strng::new("default"),
			)),
		};
		let pols_a = store.listener_frontend_policies(&listener_a, None, None);
		assert!(
			pols_a
				.access_log
				.as_ref()
				.is_some_and(|p| p.remove.contains("section_remove")),
			"section-targeted policy should apply to the named listener"
		);

		// listener-b: should NOT match
		let listener_b = ListenerName {
			gateway_name: strng::new("gw"),
			gateway_namespace: strng::new("ns"),
			listener_name: strng::new("listener-b"),
			listener_set: Some(ResourceName::new(
				strng::new("my-ls"),
				strng::new("default"),
			)),
		};
		let pols_b = store.listener_frontend_policies(&listener_b, None, None);
		assert!(
			pols_b.access_log.is_none(),
			"section-targeted policy should NOT apply to a different listener in the same set"
		);
	}

	#[test]
	fn sub_backend_inline_ext_authz_precedence() {
		use crate::types::agent::{RetryableBackend, SimpleBackendReference};

		let make_ext_authz = |backend_key: &str| {
			BackendTrafficPolicy::ExtAuthz(Arc::new(ext_authz::ExtAuthz {
				target: RetryableBackend {
					target: Arc::new(SimpleBackendReference::Backend(strng::new(backend_key))),
					policies: Default::default(),
				},
				protocol: ext_authz::Protocol::default(),
				failure_mode: ext_authz::FailureMode::default(),
				include_request_headers: vec![],
				include_request_body: None,
				cache: None,
				cache_store: ext_authz::default_cache_store(),
			}))
		};
		let target_key = |pols: &BackendPolicies| -> Option<Strng> {
			pols
				.ext_authz
				.as_ref()
				.and_then(|ea| match ea.target.target.as_ref() {
					SimpleBackendReference::Backend(k) => Some(k.clone()),
					_ => None,
				})
		};

		let mut store = Store::default();
		let listener = ListenerName {
			gateway_name: strng::new("gw"),
			gateway_namespace: strng::new("default"),
			listener_name: strng::new("llm"),
			listener_set: None,
		};

		// Gateway-level backend extAuth
		store.insert_policy(TargetedPolicy {
			key: strng::new("gw-extauth-policy"),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Gateway(ListenerTarget {
				gateway_name: strng::new("gw"),
				gateway_namespace: strng::new("default"),
				listener_name: None,
				port: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(make_ext_authz("default/gw-auth")),
		});
		// Backend-level extAuth
		store.insert_policy(TargetedPolicy {
			key: strng::new("backend-extauth-policy"),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Backend(BackendTarget::Backend {
				name: strng::new("model-backend"),
				namespace: strng::new("default"),
				section: None,
				kind: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(make_ext_authz("default/backend-auth")),
		});
		// Sub-backend (section) extAuth
		store.insert_policy(TargetedPolicy {
			key: strng::new("section-extauth-policy"),
			name: None,
			creation_timestamp: 0,
			target: PolicyTarget::Backend(BackendTarget::Backend {
				name: strng::new("model-backend"),
				namespace: strng::new("default"),
				section: Some(strng::new("provider")),
				kind: None,
			}),
			inheritance: Default::default(),
			policy: PolicyType::Backend(make_ext_authz("default/section-auth")),
		});

		let backend_pols = store.backend_policies(
			BackendTargetRef::Backend {
				name: "model-backend",
				namespace: "default",
				section: None,
				kind: None,
			},
			&[],
			Some(RoutePath {
				listener: &listener,
				service: None,
				routes: vec![],
				route_inlines: vec![],
			}),
		);
		let sub_target = BackendTargetRef::Backend {
			name: "model-backend",
			namespace: "default",
			section: Some("provider"),
			kind: None,
		};

		// Inline model extAuth wins over section, backend, and gateway backend-level extAuth.
		let inline = vec![make_ext_authz("default/model-inline-auth")];
		let sub_with_inline = store.sub_backend_policies(sub_target.clone(), Some(&inline));
		let merged_with_inline = backend_pols.clone().merge(sub_with_inline);
		assert_eq!(
			target_key(&merged_with_inline).as_deref(),
			Some("default/model-inline-auth"),
		);

		// Without inline extAuth, section policy wins over backend and gateway.
		let sub_without_inline = store.sub_backend_policies(sub_target, None);
		let merged_without_inline = backend_pols.merge(sub_without_inline);
		assert_eq!(
			target_key(&merged_without_inline).as_deref(),
			Some("default/section-auth"),
		);
	}
}
