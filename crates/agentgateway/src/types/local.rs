use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(any(not(test), target_family = "unix"))]
use std::sync::OnceLock;
use std::time::Duration;
#[cfg(not(test))]
use std::time::{SystemTime, UNIX_EPOCH};

use ::http::Uri;
use agent_core::prelude::Strng;
use anyhow::{Context, Error, anyhow, bail};
use indexmap::IndexMap;
use itertools::Itertools;
use secrecy::SecretString;

use crate::http::auth::jwt_sign::LocalJwtSignAuth;
use crate::http::auth::{BackendAuth, BackendAuthKind};
use crate::http::backendtls::{LocalBackendTLS, ResolvedBackendTLS};
use crate::http::require_authentication::{AuthCredential, RequireAuthentication};
use crate::http::transformation_cel::{Transformation, TransformerConfig};
use crate::http::{filters, health, retry, timeout};
use crate::llm::policy::{PromptCachingConfig, PromptGuard};
use crate::llm::router_callout::VirtualModelCalloutFailureMode;
use crate::llm::{AIBackend, AIProvider, NamedAIProvider, anthropic, copilot, custom, openai};
use crate::mcp::{FailureMode, McpAuthorization};
use crate::store::{LocalWorkload, RequestPolicy};
use crate::types::agent::{
	A2aPolicy, Authorization, Backend, BackendKey, BackendReference, BackendTrafficPolicy,
	BackendWithPolicies, Bind, BindMode, BindProtocol, BindSnapshot, FrontendPolicy, HeaderMatch,
	JwtAuthentication, Listener, ListenerKey, ListenerName, ListenerProtocol, ListenerSet,
	ListenerTarget, LocalMcpAuthentication, McpAuthentication, McpBackend, McpListCache,
	McpPrefixMode, McpServerOverrides, McpTarget, McpTargetName, McpTargetSpec, OpenAPITarget,
	PathMatch, PolicyPhase, PolicyTarget, PolicyType, ResourceName, RetryableBackend, Route,
	RouteBackendReference, RouteBackendTarget, RouteGroupKey, RouteMatch, RouteName, ServerTLSConfig,
	SimpleBackend, SimpleBackendReference, SimpleBackendWithPolicies, SseTargetSpec,
	StreamableHTTPTargetSpec, TCPRoute, TCPRouteBackendReference, Target, TargetedPolicy,
	TracingConfig, TrafficPolicy, TunnelProtocol, TypedResourceName, UDPRoute,
	validate_mcp_target_name,
};
use crate::types::discovery::{NamespacedHostname, Service};
use crate::types::{backend, frontend};
use crate::ui::client_setup;
use crate::{agentcore, apply, *};
mod runtime;
pub(crate) use runtime::RuntimeConfigInfo;

type LocalExtAuthzPolicy = LocalExplicitOrConditional<crate::http::ext_authz::ExtAuthz>;
type LocalDirectResponsePolicy = LocalExplicitOrConditional<filters::DirectResponse>;
type LocalExtProcPolicy = LocalExplicitOrConditional<crate::http::ext_proc::ExtProc>;
type LocalRemoteRateLimitPolicy =
	LocalExplicitOrConditional<crate::http::remoteratelimit::RemoteRateLimit>;
type LocalTransformationPolicy = LocalExplicitOrConditional<Transformation>;
type LocalMcpGuardrails = crate::mcp::guardrails::McpGuardrails;
const DEFAULT_LLM_PORT: u16 = 4000;
const DEFAULT_MCP_PORT: u16 = 3000;

/// Build the base configuration used by a standalone agentgateway instance.
pub fn default_standalone_config(database_url: &str) -> serde_json::Value {
	serde_json::json!({
		"config": {
			"database": {
				"url": database_url,
			},
		},
		"gateways": {
			"default": {
				"port": DEFAULT_LLM_PORT,
			},
		},
		"ui": {
			"gateways": "default",
		},
	})
}

// Windows has different output, for now easier to just not deal with it
#[cfg(all(test, target_family = "unix"))]
#[path = "local_tests.rs"]
mod tests;

fn is_block_scalar_header(code: &str) -> bool {
	let trimmed = code.trim();
	if trimmed.is_empty() {
		return false;
	}
	let after_dash = trimmed
		.strip_prefix('-')
		.and_then(|rest| {
			rest
				.strip_prefix([' ', '\t'])
				.or_else(|| rest.is_empty().then_some(""))
		})
		.unwrap_or(trimmed)
		.trim_start();

	let value = match after_dash.rsplit_once(':') {
		Some((_, rest)) if rest.is_empty() || rest.starts_with([' ', '\t']) => rest.trim(),
		_ => after_dash,
	};

	let Some(rest) = value.strip_prefix(['|', '>']) else {
		return false;
	};
	let mut seen_chomp = false;
	let mut seen_digit = false;
	for ch in rest.chars() {
		match ch {
			'-' | '+' if !seen_chomp => seen_chomp = true,
			'1'..='9' if !seen_digit => seen_digit = true,
			_ => return false,
		}
	}
	true
}

fn block_scalar_parent_indent(line: &str, indent: usize) -> usize {
	let trimmed = &line[indent..];
	if let Some(after_dash) = trimmed.strip_prefix('-') {
		let extra_spaces = after_dash.bytes().take_while(|&b| b == b' ').count();
		if extra_spaces > 0 {
			let after_ws = &after_dash[extra_spaces..];
			if !after_ws.starts_with(['|', '>']) {
				return indent + 1 + extra_spaces;
			}
		}
	}
	indent
}

fn strip_yaml_comments(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	let mut in_single = false;
	let mut in_double = false;
	let mut block_parent_indent: Option<usize> = None;

	for raw_line in input.split_inclusive('\n') {
		let (line, newline) = if let Some(stripped) = raw_line.strip_suffix("\r\n") {
			(stripped, "\r\n")
		} else if let Some(stripped) = raw_line.strip_suffix('\n') {
			(stripped, "\n")
		} else {
			(raw_line, "")
		};

		let indent = line.bytes().take_while(|&b| b == b' ').count();

		if let Some(parent_indent) = block_parent_indent {
			if line.trim().is_empty() || indent > parent_indent {
				out.push_str(line);
				out.push_str(newline);
				continue;
			}
			block_parent_indent = None;
		}

		let mut comment_start = None;
		let mut escaped = false;
		let mut prev_is_ws = true;
		let mut prev_can_open_quote = true;
		let mut chars = line.char_indices().peekable();

		while let Some((idx, ch)) = chars.next() {
			if in_double {
				if escaped {
					escaped = false;
				} else if ch == '\\' {
					escaped = true;
				} else if ch == '"' {
					in_double = false;
				}
			} else if in_single {
				if ch == '\'' {
					if matches!(chars.peek(), Some(&(_, '\''))) {
						chars.next();
					} else {
						in_single = false;
					}
				}
			} else {
				match ch {
					'"' if prev_can_open_quote => in_double = true,
					'\'' if prev_can_open_quote => in_single = true,
					'#' if prev_is_ws => {
						comment_start = Some(idx);
						break;
					},
					_ => {},
				}
			}
			prev_is_ws = ch == ' ' || ch == '\t';
			prev_can_open_quote = prev_is_ws || matches!(ch, '[' | '{' | ',' | ':');
		}

		let code = match comment_start {
			Some(idx) => &line[..idx],
			None => line,
		};

		if !in_single && !in_double && is_block_scalar_header(code) {
			block_parent_indent = Some(block_scalar_parent_indent(line, indent));
		}

		out.push_str(code);
		out.push_str(newline);
	}

	out
}

pub fn expand_env(s: &str) -> anyhow::Result<String> {
	let stripped = strip_yaml_comments(s);
	Ok(shellexpand::full(&stripped)?.into_owned())
}

impl NormalizedLocalConfig {
	pub async fn from(
		config: &crate::Config,
		resources: &crate::resource_manager::ResourceFetcher,
		gateway_name: ListenerTarget,
		s: &str,
	) -> anyhow::Result<NormalizedLocalConfig> {
		Self::from_expanded(config, resources, gateway_name, expand_env(s)?).await
	}

	/// Like `from`, for config that already had environment variables expanded.
	pub async fn from_expanded(
		config: &crate::Config,
		resources: &crate::resource_manager::ResourceFetcher,
		gateway_name: ListenerTarget,
		s: String,
	) -> anyhow::Result<NormalizedLocalConfig> {
		let mut registration_config = config.clone();
		let registration_policy = Arc::new(config.budget_policy.registration_policy());
		registration_config.budget_policy = registration_policy.clone();
		let scope = resources.scope_full_computation();
		let result = Box::pin(async {
			let local_config: LocalConfig =
				crate::resource_manager::with_parse_fetcher(resources, || serdes::yaml::from_str(&s))?;
			convert(resources, gateway_name, &registration_config, local_config).await
		})
		.await;
		scope.finish(result.is_ok());
		let mut t = result?;
		t.budget_registration = registration_policy.registration();
		Ok(t)
	}
}

pub fn migrate_deprecated_local_config(s: &str) -> anyhow::Result<String> {
	let mut document = yaml_serde_edit::YamlObject::<serde_json::Value>::parse(s)?;
	let cfg = migrate_deprecated_frontend_policies(document.get().clone())?;
	document.set(cfg)?;
	Ok(document.get_string().to_owned())
}

fn migrate_deprecated_frontend_policies(
	mut cfg: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
	let Some(root) = cfg.as_object_mut() else {
		return Ok(cfg);
	};

	let Some(config) = root.get("config").and_then(serde_json::Value::as_object) else {
		return Ok(cfg);
	};

	let deprecated_logging = config.get("logging").cloned();
	let deprecated_tracing = config.get("tracing").cloned();
	if deprecated_logging.is_none() && deprecated_tracing.is_none() {
		return Ok(cfg);
	}

	let mut deprecated_config = serde_json::Map::new();
	if let Some(logging) = deprecated_logging {
		deprecated_config.insert("logging".to_string(), logging);
	}
	if let Some(tracing) = deprecated_tracing {
		deprecated_config.insert("tracing".to_string(), tracing);
	}
	let mut deprecated_root = serde_json::Map::new();
	deprecated_root.insert(
		"config".to_string(),
		serde_json::Value::Object(deprecated_config),
	);
	let deprecated_cfg_yaml = serdes::yaml::to_string(&serde_json::Value::Object(deprecated_root))?;
	let deprecated_cfg = crate::config::parse_config(deprecated_cfg_yaml, None)?;

	let mut frontend_policies: LocalFrontendPolicies = serde_json::from_value(
		root
			.get("frontendPolicies")
			.cloned()
			.unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
	)?;
	merge_deprecated_frontend_policies(&deprecated_cfg, &mut frontend_policies)?;

	let has_deprecated_log = has_deprecated_frontend_log_fields(&deprecated_cfg.logging);
	let has_deprecated_tracing = deprecated_cfg.tracing.is_some();

	let frontend_policies_map = root
		.entry("frontendPolicies")
		.or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
	let Some(frontend_policies_map) = frontend_policies_map.as_object_mut() else {
		anyhow::bail!("frontendPolicies must be an object");
	};
	if has_deprecated_log {
		let Some(access_log) = frontend_policies.access_log else {
			anyhow::bail!("internal error: migrated accessLog was not generated");
		};
		frontend_policies_map.insert("accessLog".to_string(), serde_json::to_value(access_log)?);
		frontend_policies_map.remove("logging");
	}
	if has_deprecated_tracing && let Some(tracing) = frontend_policies.tracing {
		frontend_policies_map.insert("tracing".to_string(), serde_json::to_value(tracing)?);
	}

	let Some(config) = root
		.get_mut("config")
		.and_then(serde_json::Value::as_object_mut)
	else {
		return Ok(cfg);
	};
	if has_deprecated_log {
		match config.get_mut("logging") {
			Some(serde_json::Value::Object(logging)) => {
				logging.remove("filter");
				logging.remove("fields");
				if logging.is_empty() {
					config.remove("logging");
				}
			},
			Some(_) => {
				config.remove("logging");
			},
			None => {},
		}
	}
	if has_deprecated_tracing {
		config.remove("tracing");
	}
	Ok(cfg)
}

fn has_deprecated_frontend_log_fields(log: &crate::telemetry::log::Config) -> bool {
	!log.fields.add.is_empty() || !log.fields.remove.is_empty() || log.filter.is_some()
}

fn merge_deprecated_frontend_policies(
	deprecated: &crate::Config,
	frontend_policies: &mut LocalFrontendPolicies,
) -> anyhow::Result<()> {
	let log = &deprecated.logging;
	let has_deprecated_log = has_deprecated_frontend_log_fields(log);
	if has_deprecated_log {
		for _ in 0..5 {
			tracing::warn!(
				"config.logging.filter and config.logging.fields are deprecated; migrate to frontendPolicies.accessLog"
			);
		}
		if frontend_policies.access_log.is_some() {
			anyhow::bail!(
				"cannot use deprecated config.logging together with frontendPolicies.accessLog"
			);
		}
		frontend_policies.access_log = Some(frontend::LoggingPolicy {
			preset: None,
			filter: log.filter.clone(),
			add: log.fields.add.clone(),
			remove: log.fields.remove.clone(),
			otlp: None,
			database: None,
			access_log_policy: None,
		});
	}
	if let Some(tracing) = deprecated.tracing.clone() {
		for _ in 0..5 {
			tracing::warn!("config.tracing is deprecated; migrate to frontendPolicies.tracing");
		}
		if frontend_policies.tracing.is_some() {
			anyhow::bail!("cannot use deprecated config.tracing together with frontendPolicies.tracing");
		}
		let trc::DeprecatedConfig {
			endpoint,
			headers,
			protocol,
			fields,
			random_sampling,
			client_sampling,
			path,
		} = tracing;

		let mut policies = if !headers.is_empty() {
			let backend_xfm = Transformation {
				request: Some(Arc::new(TransformerConfig {
					set: headers
						.into_iter()
						.map(|(k, v)| {
							Ok((
								http::HeaderOrPseudo::try_from(k.as_str())?,
								cel::Expression::new_strict(&v)?,
							))
						})
						.collect::<anyhow::Result<_>>()?,
					..Default::default()
				})),
				..Default::default()
			};
			vec![BackendTrafficPolicy::Transformation(Arc::new(backend_xfm))]
		} else {
			Vec::new()
		};
		if let Some(ep) = endpoint {
			let (backend, use_tls) = parse_deprecated_tracing_endpoint(&ep)
				.with_context(|| format!("failed parsing tracing endpoint: {}", ep))?;
			if use_tls {
				policies.push(BackendTrafficPolicy::BackendTLS(
					ResolvedBackendTLS::default().try_into()?,
				));
			}
			frontend_policies.tracing = Some(TracingConfig {
				target: RetryableBackend {
					target: Arc::new(SimpleBackendReference::InlineBackend(backend)),
					policies: policies.into(),
				},
				export: None,
				attributes: Arc::unwrap_or_clone(fields.add),
				resources: Default::default(), // Not supported in the old config
				filter: None,                  // Not supported in the old config
				remove: Arc::unwrap_or_clone(fields.remove).into_iter().collect(),
				random_sampling,
				client_sampling,
				parent_not_sampled: None,
				path,
				protocol: match protocol {
					Protocol::Grpc => crate::types::agent::TracingProtocol::Grpc,
					Protocol::Http => crate::types::agent::TracingProtocol::Http,
				},
			});
		}
	}
	Ok(())
}

fn parse_deprecated_tracing_endpoint(endpoint: &str) -> anyhow::Result<(Target, bool)> {
	if !endpoint.contains("://") {
		return Ok((Target::try_from(endpoint)?, false));
	}

	let uri = Uri::try_from(endpoint)?;
	let Some(scheme) = uri.scheme_str() else {
		return Ok((Target::try_from(endpoint)?, false));
	};
	if !matches!(scheme, "http" | "https" | "grpc") {
		anyhow::bail!("unsupported tracing endpoint scheme: {scheme}");
	}
	let host = uri
		.host()
		.with_context(|| format!("tracing endpoint {endpoint} must include a host"))?;
	let port = uri.port_u16().or_else(|| match scheme {
		"http" => Some(80),
		"https" => Some(443),
		"grpc" => Some(4317),
		_ => unreachable!("unsupported tracing endpoint scheme checked above"),
	});
	let Some(port) = port else {
		anyhow::bail!("unsupported tracing endpoint scheme: {scheme}");
	};
	Ok((Target::from((host, port)), scheme == "https"))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct NormalizedLocalConfig {
	#[serde(skip)]
	pub(crate) runtime_config: RuntimeConfigInfo,
	#[serde(skip)]
	pub(crate) standard_attributes: Arc<crate::telemetry::log::LoggingFields>,
	#[serde(skip)]
	pub(crate) session_attribute: Option<Arc<crate::cel::Expression>>,
	#[serde(skip)]
	pub(crate) budget_registration: crate::http::budget::BudgetRegistration,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub model_catalog: Option<Vec<crate::ModelCatalogSource>>,
	pub binds: Vec<BindSnapshot>,
	pub listener_routes: Vec<(ListenerKey, Vec<Route>)>,
	pub listener_tcp_routes: Vec<(ListenerKey, Vec<TCPRoute>)>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub listener_udp_routes: Vec<(ListenerKey, Vec<UDPRoute>)>,
	pub policies: Vec<TargetedPolicy>,
	pub backends: Vec<BackendWithPolicies>,
	pub route_groups: Vec<(RouteGroupKey, Vec<Route>)>,
	// Note: here we use LocalWorkload since it conveys useful info, we could maybe change but not a problem
	// for now
	pub workloads: Vec<LocalWorkload>,
	pub services: Vec<Service>,
}

#[apply(schema_de!)]
pub struct LocalConfig {
	/// config defines top-level settings for DNS, admin, networking, observability, and session
	/// management. Unlike other sections, these are applied only at startup, except modelCatalog and
	/// standardAttributes, which are dynamically reloaded.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<RawConfig>"))]
	#[allow(unused)]
	config: Arc<Option<serde_json::Value>>,
	/// binds defines the low-level API for configuring the proxy.
	/// Each bind represents a single port the proxy listens on, as well as the full set of configuration
	/// (listeners, routes, backends) for that port.
	/// Deprecated; usage of `gateways` and `routes` is recommended instead.
	#[serde(default)]
	binds: Vec<LocalBind>,
	/// frontendPolicies defines top level policies applying to all traffic.
	#[serde(default)]
	frontend_policies: LocalFrontendPolicies,
	/// policies defines additional policies that can be attached to various other configurations.
	/// This is an advanced feature; users should typically use the inline `policies` field under route/gateway.
	#[serde(default)]
	policies: Vec<LocalPolicy>,
	/// workloads defines the set of workloads that the proxy can serve. These are selected by `services`.
	/// This is an advanced feature that is mostly for testing; usage of inline `backends` on routes and
	/// policies is typically preferred.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Vec<std::collections::HashMap<String, serde_json::Value>>")
	)]
	workloads: Vec<LocalWorkload>,
	/// services defines the set of services that the proxy can route to. These consist of `workloads`.
	/// This is an advanced feature that is mostly for testing; usage of inline `backends` on routes and
	/// policies is typically preferred.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Vec<std::collections::HashMap<String, serde_json::Value>>")
	)]
	services: Vec<Service>,
	/// backends defines explicit backends that can be referenced by routes and policies.
	/// Typically, inline backends are used on the routes/policies, but this allows re-using the same backend
	/// across different configurations.
	#[serde(default)]
	backends: Vec<FullLocalBackend>,
	/// routeGroups provides a set of route groups used for route delegation. This is an advanced feature
	/// primarily used for testing.
	#[serde(default, rename = "routeGroups")]
	route_groups: Vec<LocalRouteGroup>,
	/// gateways defines the entrypoint to the proxy, setting up ports and listeners that features (LLM, MCP, and UI) and routes can attach to.
	/// Each gateway defines a port that proxy will listen on, and optionally TLS settings for that port.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "std::collections::HashMap<String, LocalGateway>")
	)]
	gateways: Option<IndexMap<Strng, LocalGateway>>,
	/// routes defines HTTP routes attached to one or more named gateways.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<LocalAttachedRoute>"))]
	routes: Option<Vec<LocalAttachedRoute>>,
	/// tcpRoutes defines TCP routes attached to one or more named TCP/TLS gateways.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<LocalAttachedTCPRoute>"))]
	tcp_routes: Option<Vec<LocalAttachedTCPRoute>>,
	/// llm defines a set of LLM models to be exposed by the proxy. When configured, LLM models will be
	/// served under the attached `gateways` using the standard serving paths (`/v1/models`, `/v1/chat/completions`, etc).
	#[serde(default)]
	llm: Option<LocalLLMConfig>,
	/// mcp defines a set of MCP servers exposed by the proxy. When configured, the MCP servers will be
	/// served under the attached `gateways` at /mcp and /sse.
	/// All MCP servers listed will be served as a single virtual MCP server.
	#[serde(default)]
	mcp: Option<LocalSimpleMcpConfig>,
	/// apiKeys are accepted by every `apiKey` policy, in addition to the keys the policy lists.
	/// Defining keys alone does not enable authentication.
	/// Each key must be distinct from the keys listed in individual policies.
	/// When `ui.policies.apiKey` is enabled, these keys also authenticate to the UI and its config API.
	/// Use `ui.policies.authorization` to restrict access.
	#[serde(default)]
	api_keys: Vec<crate::http::apikey::LocalAPIKey>,
	/// ui defines settings for how the UI and UI backend is exposed by attaching to `gateways`
	/// and optionally applying policies to UI traffic.
	/// It is strongly recommended to utilize authentication (typically OIDC) when exposing the UI externally.
	#[serde(default)]
	ui: Option<LocalUIConfig>,
}

#[apply(schema_de!)]
pub struct LocalLLMConfig {
	/// discovery controls wildcard expansion in the models endpoint. Defaults to the local catalog.
	#[serde(default)]
	discovery: llm::discovery::Discovery,
	/// pathPrefix mounts the standard LLM endpoints under this path, for example /foo/v1/messages.
	/// Defaults to the root. A non-empty prefix must start with `/`. Trailing slashes are ignored.
	/// The prefix is removed before model routing.
	#[serde(default)]
	path_prefix: String,
	/// gateways attaches the LLM routes to named gateways. This can take the form of `<gateway-name>` or `<gateway-name>/<listener-name>` to attach to a specific listener within a gateway.
	/// When omitted and a gateway named `default` exists, the LLM API routes attach to it unless `port` is set.
	#[serde(default, deserialize_with = "de_gateway_refs")]
	#[cfg_attr(feature = "schema", schemars(with = "LocalGatewayRefs"))]
	gateways: Vec<Strng>,
	/// port defines the port to serve the LLM routes under. Deprecated; use `gateways` instead.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	port: Option<u16>,
	/// tls defines the TLS settings to serve the LLM routes under when using `port`. Deprecated; use `gateways` instead.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	tls: Option<LocalTLSServerConfig>,
	/// providers defines reusable LLM provider defaults that models may reference.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	providers: Vec<LocalLLMProvider>,
	/// models defines the set of models that can be served by this gateway. The model name refers to the
	/// model in the users request that is matched; the model sent to the actual LLM can be overridden
	/// on a per-model basis.
	#[serde(default)]
	models: Vec<LocalLLMModels>,
	/// virtualModels defines a set of models that can be served from the gateway. The model name refers to the
	/// model in the users request that is matched. However, unlike the `models` field, virtual models will
	/// dynamically route to a specific model (configured in `models`) based on the configured logic.
	#[serde(
		default,
		rename = "virtualModels",
		skip_serializing_if = "Vec::is_empty"
	)]
	virtual_models: Vec<LocalLLMVirtualModel>,
	/// policies defines policies for handling incoming requests, before a model is selected
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<LocalLLMPolicy>,
}

#[apply(schema_de!)]
pub struct LocalLLMProvider {
	/// name is referenced from llm.models[].provider.reference.
	name: Strng,
	/// params customizes parameters for outgoing requests that use this provider.
	#[serde(default)]
	params: LocalLLMParams,
	/// provider of the LLM we are connecting to.
	provider: LocalModelAIProvider,
	/// defaults defines provider-level policy defaults. Model-level policy fields override these.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	defaults: Option<LocalLLMProviderDefaults>,
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalLLMProviderDefaults {
	/// Request payload fields to set when not already present in the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	defaults: Option<HashMap<String, serde_json::Value>>,
	/// Request payload fields to set, overriding any existing values in the request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	overrides: Option<HashMap<String, serde_json::Value>>,
	/// CEL expressions that compute request payload fields, overriding existing values.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	transformation: Option<HashMap<String, Arc<cel::Expression>>>,
	/// CEL expressions that modify the HTTP request (headers, metadata, etc) to the LLM provider.
	/// Unlike `transformation`, which sets fields in the LLM request payload, this operates on the HTTP request itself.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	request_transformation: Option<Arc<crate::http::transformation_cel::TransformerConfig>>,
	/// Headers to add, set, or remove on requests to the LLM provider.
	#[serde(default)]
	request_headers: Option<filters::HeaderModifier>,
	/// Headers to add, set, or remove on responses from the LLM provider.
	#[serde(default)]
	response_headers: Option<filters::HeaderModifier>,
	/// TLS configuration for connecting to the LLM provider.
	#[serde(rename = "tls", alias = "backendTLS", default)]
	backend_tls: Option<http::backendtls::LocalBackendTLS>,
	/// Authentication configuration for connecting to the LLM provider.
	#[serde(default, deserialize_with = "de_backend_auth")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<BackendAuthCompat>"))]
	auth: Option<LocalBackendAuth>,
	/// Outlier detection and health checking for this provider backend.
	#[serde(default)]
	health: Option<health::LocalHealthPolicy>,
	/// Tunneling configuration for connecting to the LLM provider.
	#[serde(default)]
	backend_tunnel: Option<backend::Tunnel>,
	/// Cache-point insertion for LLM providers that support prompt caching.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	prompt_caching: Option<PromptCachingConfig>,
}

#[apply(schema_de!)]
pub struct LocalLLMVirtualModel {
	/// name is the public model name clients request.
	name: String,
	/// metadata holds arbitrary JSON fields returned by /v1/models.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	metadata: Option<serde_json::Map<String, serde_json::Value>>,
	/// routing selects an existing LLM model backend for each request.
	routing: LocalLLMVirtualModelRouting,
}

#[apply(schema_de!)]
pub struct LocalLLMVirtualModelRouting {
	/// weighted enables weight-based selection of the target model.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	weighted: Option<LocalLLMWeightedRouting>,
	/// failover enables priority-based selection of the target model.
	/// Within a priority level, the best provider is selected by a composite score factoring in health
	/// and latency.
	/// If all models within a priority level are degraded, requests will move onto the next priority group.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	failover: Option<LocalLLMFailoverRouting>,
	/// Conditional enables condition-based selection of the target model. Each condition is evaluated
	/// in order until the best match is found.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	conditional: Option<LocalLLMConditionalRouting>,
	/// callout selects the target model by calling an external HTTP service.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	callout: Option<llm::router_callout::VirtualModelCallout>,
}

#[apply(schema_de!)]
pub struct LocalLLMWeightedRouting {
	/// targets are existing model names or names matched by wildcard model entries.
	targets: Vec<LocalLLMWeightedTarget>,
}

#[apply(schema_de!)]
pub struct LocalLLMWeightedTarget {
	/// model is resolved against llm.models using the same wildcard matching as client requests.
	model: String,
	/// Relative proportion of traffic sent to this target model. Defaults to 1.
	#[serde(default = "default_weight")]
	weight: usize,
}

#[apply(schema_de!)]
pub struct LocalLLMFailoverRouting {
	/// targets are grouped by priority. Lower priority values are tried first.
	targets: Vec<LocalLLMFailoverTarget>,
}

#[apply(schema_de!)]
pub struct LocalLLMFailoverTarget {
	/// model is resolved against llm.models using the same wildcard matching as client requests.
	model: String,
	/// priority groups targets for failover. Lower values are preferred.
	priority: usize,
}

#[apply(schema_de!)]
pub struct LocalLLMConditionalRouting {
	/// targets are evaluated in order. The first matching condition selects the model.
	targets: Vec<LocalLLMConditionalTarget>,
}

#[apply(schema_de!)]
pub struct LocalLLMConditionalTarget {
	/// when must evaluate to true for this target to be selected. Omit only on the final fallback target.
	#[serde(default)]
	when: Option<Arc<cel::Expression>>,
	/// model is resolved against llm.models using the same wildcard matching as client requests.
	model: String,
}

#[apply(schema_de!)]
pub struct LocalSimpleMcpConfig {
	/// gateways attaches the MCP routes to named gateways. This can take the form of `<gateway-name>` or `<gateway-name>/<listener-name>` to attach to a specific listener within a gateway.
	/// When omitted and a gateway named `default` exists, the MCP routes attach to it unless port is set.
	#[serde(default, deserialize_with = "de_gateway_refs")]
	#[cfg_attr(feature = "schema", schemars(with = "LocalGatewayRefs"))]
	gateways: Vec<Strng>,
	/// port defines the port to serve the LLM routes under. Deprecated; use `gateways` instead.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	port: Option<u16>,
	#[serde(flatten)]
	backend: LocalMcpBackend,
	/// Policies applied to MCP requests.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<FilterOrPolicy>,
	/// endpoints serves MCP servers under their own paths. Endpoints inherit the top-level settings and
	/// `policies`; a policy set on an endpoint replaces the top-level policy of the same type, except
	/// `authorization` and `mcpAuthorization`, whose rules from both apply. The top-level
	/// `targets` are the targets of the `/mcp` endpoint, which also serves `/sse`; list an endpoint with
	/// path `/mcp` to give it its own settings or policies. Requires `gateways`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	endpoints: Vec<LocalMcpEndpoint>,
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalMcpEndpoint {
	/// path the endpoint is served under, for example `/eng/mcp`. Clients connect with Streamable HTTP.
	path: Strng,
	/// MCP server targets to multiplex together.
	#[serde(default)]
	targets: Vec<Arc<LocalMcpTarget>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	stateful_mode: Option<McpStatefulMode>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	prefix_mode: Option<McpPrefixMode>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	failure_mode: Option<FailureMode>,
	#[serde(
		default,
		with = "crate::serdes::serde_dur_option",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	sse_keep_alive: Option<Duration>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	dns_rebinding_protection: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	server: Option<McpServerOverrides>,
	/// Policies applied to MCP requests for this endpoint, on top of the top-level `policies`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<FilterOrPolicy>,
}

#[apply(schema_de!)]
pub struct LocalUIConfig {
	/// Public defaults for Client Setup and the playgrounds, exposed through /api/runtime.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	client_setup: Option<client_setup::ClientSetup>,
	/// gateways attaches the UI and UI backend routes to named gateways. This can take the form of `<gateway-name>` or `<gateway-name>/<listener-name>` to attach to a specific listener within a gateway.
	/// When omitted and a gateway named `default` exists, the UI routes attach to it.
	#[serde(default, deserialize_with = "de_gateway_refs")]
	#[cfg_attr(feature = "schema", schemars(with = "LocalGatewayRefs"))]
	gateways: Vec<Strng>,
	/// policies defines route-level policies for the UI and required UI API routes.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<LocalUIPolicy>,
	/// basePath is the prefix a reverse proxy in front of the gateway strips before forwarding (e.g. `/agentgateway`).
	/// It is added to UI links, assets and login redirects.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	base_path: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "LocalConditionalPolicy_{T}"))]
struct LocalConditionalPolicy<T> {
	/// condition must evaluate to true for this policy to execute. If unset, the policy is the fallback.
	#[serde(default)]
	condition: Option<Arc<crate::cel::Expression>>,
	/// Policy settings for this conditional entry.
	#[serde(flatten)]
	policy: T,
}

#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(rename = "LocalConditionalPolicies_{T}"))]
struct LocalConditionalPolicies<T> {
	/// conditional policy entries. An entry without a condition must be the final fallback.
	conditional: Vec<LocalConditionalPolicy<T>>,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(
		untagged,
		deny_unknown_fields,
		rename = "LocalExplicitOrConditional_{T}"
	)
)]
enum LocalExplicitOrConditional<T> {
	Conditional(LocalConditionalPolicies<T>),
	Explicit(T),
}

// Custom impl to avoid terrible 'not match any variant of untagged' errors.
impl<'de, T> Deserialize<'de> for LocalExplicitOrConditional<T>
where
	T: serde::de::DeserializeOwned,
{
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		serde_untagged::UntaggedEnumVisitor::new()
			.map(|map| {
				let v: serde_json::Value = map.deserialize()?;

				if let serde_json::Value::Object(m) = &v
					&& m.contains_key("conditional")
				{
					Ok(LocalExplicitOrConditional::Conditional(
						serde_json::from_value(v).map_err(serde::de::Error::custom)?,
					))
				} else {
					Ok(LocalExplicitOrConditional::Explicit(
						serde_json::from_value(v).map_err(serde::de::Error::custom)?,
					))
				}
			})
			.deserialize(deserializer)
	}
}

impl<T> LocalExplicitOrConditional<T> {
	fn into_policy(self) -> anyhow::Result<RequestPolicy<T>> {
		match self {
			LocalExplicitOrConditional::Explicit(policy) => Ok(RequestPolicy::single(policy)),
			LocalExplicitOrConditional::Conditional(policies) => {
				validate_local_conditional_policies(&policies)?;
				Ok(RequestPolicy::from_policies(
					policies
						.conditional
						.into_iter()
						.map(|entry| (entry.policy, entry.condition)),
				))
			},
		}
	}
}

fn configure_ext_authz_cache_store(
	policy: LocalExtAuthzPolicy,
) -> anyhow::Result<LocalExtAuthzPolicy> {
	Ok(match policy {
		LocalExplicitOrConditional::Explicit(policy) => {
			policy.validate()?;
			LocalExplicitOrConditional::Explicit(policy.with_configured_cache_store())
		},
		LocalExplicitOrConditional::Conditional(mut policies) => {
			policies.conditional = policies
				.conditional
				.into_iter()
				.map(|entry| {
					entry.policy.validate()?;
					Ok(LocalConditionalPolicy {
						condition: entry.condition,
						policy: entry.policy.with_configured_cache_store(),
					})
				})
				.collect::<anyhow::Result<_>>()?;
			LocalExplicitOrConditional::Conditional(policies)
		},
	})
}

fn validate_local_conditional_policies<T>(
	policies: &LocalConditionalPolicies<T>,
) -> anyhow::Result<()> {
	if policies.conditional.is_empty() {
		bail!("conditional policies must have at least one entry");
	}
	if policies.conditional.len() > 64 {
		bail!("conditional policies may have at most 64 entries");
	}
	if let Some(unconditional_idx) = policies
		.conditional
		.iter()
		.position(|entry| entry.condition.is_none())
		&& unconditional_idx + 1 != policies.conditional.len()
	{
		bail!("conditional policy entries without condition must be last");
	}
	Ok(())
}

impl LocalExplicitOrConditional<Transformation> {
	fn into_transformation_policy(self) -> anyhow::Result<RequestPolicy<Transformation>> {
		match self {
			LocalExplicitOrConditional::Explicit(policy) => Ok(RequestPolicy::single(policy)),
			LocalExplicitOrConditional::Conditional(policies) => {
				validate_local_conditional_policies(&policies)?;
				Ok(RequestPolicy::from_policies(
					policies
						.conditional
						.into_iter()
						.map(|entry| (entry.policy, entry.condition))
						.collect::<Vec<_>>(),
				))
			},
		}
	}
}

/// A list of rules, given either as the list itself or as conditional entries that each carry
/// one rule.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
	feature = "schema",
	schemars(untagged, deny_unknown_fields, rename = "LocalPolicyList_{T}")
)]
enum LocalPolicyList<T> {
	Conditional(LocalConditionalPolicies<T>),
	Explicit(Vec<T>),
}

type LocalRateLimitPolicy = LocalPolicyList<crate::http::localratelimit::RateLimit>;
type LocalConcurrencyLimitPolicy = LocalPolicyList<crate::http::concurrencylimit::ConcurrencyLimit>;

impl<T> LocalPolicyList<T> {
	fn is_empty(&self) -> bool {
		match self {
			LocalPolicyList::Conditional(policies) => policies.conditional.is_empty(),
			LocalPolicyList::Explicit(policies) => policies.is_empty(),
		}
	}

	/// The rules as a request policy, each set of them turned into the policy type by `wrap`.
	fn into_request_policy<P>(self, wrap: impl Fn(Vec<T>) -> P) -> anyhow::Result<RequestPolicy<P>> {
		match self {
			LocalPolicyList::Explicit(policies) => Ok(RequestPolicy::single(wrap(policies))),
			LocalPolicyList::Conditional(policies) => {
				validate_local_conditional_policies(&policies)?;
				Ok(RequestPolicy::from_policies(
					policies
						.conditional
						.into_iter()
						.map(|entry| (wrap(vec![entry.policy]), entry.condition)),
				))
			},
		}
	}
}

#[apply(schema_de!)]
pub struct LocalLLMModels {
	/// id is a stable identity for this model config entry. The name field remains the model match pattern.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	id: Option<String>,
	/// name is the name of the model we are matching from a users request. If params.model is set, that
	/// will be used in the request to the LLM provider. If not, the incoming model is used.
	name: String,
	/// metadata holds arbitrary JSON fields returned by /v1/models.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	metadata: Option<serde_json::Map<String, serde_json::Value>>,
	/// displayName is an optional label shown in the UI in place of name. It does not affect matching.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[allow(dead_code)]
	display_name: Option<String>,
	/// visibility controls whether clients can request this model directly (rather than only via a `virtualModel`).
	#[serde(
		default,
		skip_serializing_if = "llm::model_router::ModelVisibility::is_public"
	)]
	visibility: llm::model_router::ModelVisibility,
	/// params customizes parameters for the outgoing request
	#[serde(default)]
	params: LocalLLMParams,
	/// provider of the LLM we are connecting too
	provider: LocalModelAIProvider,
	/// passthrough controls how requests are handled.
	/// By default, requests will be parsed and translated as needed.
	/// With passthrough, they will be unmodified and optionally inspected (with `detect`).
	/// In this mode, requests must be sent in the native format of the provider.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	passthrough: Option<LocalLLMPassthrough>,
	/// authorization configures HTTP authorization rules for requests to this model.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	authorization: Option<Authorization>,

	// Policies
	/// defaults allows setting default values for the request. If these are not present in the request body, they will be set.
	/// To override even when set, use `overrides`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	defaults: Option<HashMap<String, serde_json::Value>>,
	/// overrides allows setting values for the request, overriding any existing values
	#[serde(default, skip_serializing_if = "Option::is_none")]
	overrides: Option<HashMap<String, serde_json::Value>>,
	/// transformation allows setting values from CEL expressions for the request, overriding any existing values.
	/// This operates on fields of the LLM request payload; to modify the HTTP request (headers, metadata, etc), use `requestTransformation`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	transformation: Option<HashMap<String, Arc<cel::Expression>>>,
	/// final_transformation allows setting values from CEL expressions for the request, overriding any existing values.
	/// Occurs after conversion of the request to the provider format, allowing for provider-specific transformations.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	final_transformation: Option<HashMap<String, Arc<cel::Expression>>>,
	/// requestTransformation modifies the HTTP request to the LLM provider (headers, metadata, etc) using CEL expressions.
	/// Unlike `transformation`, which sets fields in the LLM request payload, this operates on the HTTP request itself.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	request_transformation: Option<Arc<crate::http::transformation_cel::TransformerConfig>>,
	/// requestHeaders modifies headers in requests to the LLM provider.
	#[serde(default)]
	request_headers: Option<filters::HeaderModifier>,
	/// responseHeaders modifies headers in responses from the LLM provider.
	#[serde(default)]
	response_headers: Option<filters::HeaderModifier>,
	/// tls configures TLS when connecting to the LLM provider.
	#[serde(rename = "tls", alias = "backendTLS", default)]
	backend_tls: Option<http::backendtls::LocalBackendTLS>,
	/// auth configures authentication when connecting to the LLM provider.
	#[serde(default, deserialize_with = "de_backend_auth")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<BackendAuthCompat>"))]
	auth: Option<LocalBackendAuth>,
	/// health configures outlier detection for this model backend.
	#[serde(default)]
	health: Option<health::LocalHealthPolicy>,
	/// backendTunnel configures tunneling when connecting to the LLM provider.
	#[serde(default)]
	backend_tunnel: Option<backend::Tunnel>,
	/// guardrails to apply to the request or response
	#[serde(default, skip_serializing_if = "Option::is_none")]
	guardrails: Option<PromptGuard>,
	/// promptCaching configures cache point insertion for supported LLM providers.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	prompt_caching: Option<PromptCachingConfig>,

	/// matches specifies the conditions under which this model should be used in addition to matching the model name.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	matches: Vec<LLMRouteMatch>,
}

#[apply(schema_de!)]
pub enum LocalLLMPassthrough {
	/// Pass through the request while extracting LLM telemetry and rate-limit inputs when possible.
	Detect,
	/// Pass through the request without interpreting it as LLM traffic.
	Opaque,
}

impl LocalLLMPassthrough {
	fn route_type(&self) -> crate::llm::RouteType {
		match self {
			LocalLLMPassthrough::Detect => crate::llm::RouteType::Detect,
			LocalLLMPassthrough::Opaque => crate::llm::RouteType::Passthrough,
		}
	}
}

#[apply(schema_de!)]
pub struct LLMRouteMatch {
	/// Request headers to match for conditional model routing.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub headers: Vec<HeaderMatch>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LocalModelAIProvider {
	Builtin(LocalBuiltinModelAIProvider),
	Preset(custom::ProviderPreset),
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LocalBuiltinModelAIProvider {
	#[serde(rename = "reference")]
	Reference(Strng),
	#[serde(rename = "openai", alias = "openAI")]
	OpenAI,
	Gemini,
	Vertex,
	Anthropic,
	Bedrock,
	Azure,
	Copilot,
	Databricks,
	Custom(custom::Provider),
}

#[apply(schema_de!)]
pub struct SecretFromFile(
	#[cfg_attr(feature = "schema", schemars(with = "FileOrInline"))]
	#[serde(
		serialize_with = "ser_redact",
		deserialize_with = "deser_watched_secret"
	)]
	SecretString,
);

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalLLMParams {
	/// The model to send to the provider.
	/// If unset, the same model will be used from the request.
	#[serde(default)]
	model: Option<Strng>,
	/// An API key to attach to the request.
	/// If unset this will be automatically detected from the environment.
	#[serde(default)]
	api_key: Option<SecretFromFile>,
	/// AWS region to use for the Bedrock provider.
	aws_region: Option<Strng>,
	/// Which Bedrock endpoint to prefer (Runtime vs Mantle).
	#[serde(default)]
	bedrock_endpoint_preference: crate::llm::bedrock::BedrockEndpointPreference,
	/// Google Cloud region to use for the Vertex AI provider.
	vertex_region: Option<Strng>,
	/// Google Cloud project ID to use for the Vertex AI provider.
	vertex_project: Option<Strng>,
	/// For Azure: the resource name of the deployment
	azure_resource_name: Option<Strng>,
	/// For Azure: the type of Azure endpoint (openAI or foundry)
	azure_resource_type: Option<crate::llm::azure::AzureResourceType>,
	/// For Azure: the API version to use
	azure_api_version: Option<Strng>,
	/// For Azure: the Foundry project name (required for foundry resource type)
	azure_project_name: Option<Strng>,
	/// For Databricks: the workspace host, such as `my-workspace.cloud.databricks.com`.
	databricks_workspace: Option<Strng>,
	/// Base URL for the upstream provider. Expands to hostOverride, pathPrefix, and tls for https URLs.
	/// The URL path is the upstream base path and defaults to / when omitted.
	/// Provider-specific endpoint paths are appended to this base path.
	/// For example, `https://api.openai.com/v1` sends completions to `/v1/chat/completions`,
	/// while `https://api.openai.com` sends them to `/chat/completions`.
	#[serde(default)]
	base_url: Option<Strng>,
	/// Override the upstream host for this provider.
	#[serde(default)]
	#[deprecated(note = "use baseUrl instead")]
	host_override: Option<Target>,
	/// Override the upstream path for this provider.
	#[serde(default)]
	#[deprecated(note = "use baseUrl instead")]
	path_override: Option<Strng>,
	/// Override the default base path prefix for this provider.
	#[serde(default)]
	#[deprecated(note = "use baseUrl instead")]
	path_prefix: Option<Strng>,
	/// Whether to tokenize the request before forwarding it upstream.
	#[serde(default)]
	tokenize: bool,
}

impl LocalLLMModels {
	#[allow(deprecated)]
	fn apply_provider_reference(&mut self, provider: &LocalLLMProvider) -> anyhow::Result<()> {
		let LocalLLMParams {
			model: model_override,
			api_key: None,
			aws_region: None,
			bedrock_endpoint_preference: crate::llm::bedrock::BedrockEndpointPreference::RuntimePreferred,
			vertex_region: None,
			vertex_project: None,
			azure_resource_name: None,
			azure_resource_type: None,
			azure_api_version: None,
			azure_project_name: None,
			databricks_workspace: None,
			base_url: None,
			host_override: None,
			path_override: None,
			path_prefix: None,
			tokenize: false,
		} = std::mem::take(&mut self.params)
		else {
			bail!(
				"model {} references provider {} and can only set params.model",
				self.name,
				provider.name
			);
		};
		if matches!(
			&provider.provider,
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Reference(_))
		) {
			bail!(
				"llm.providers.{} cannot reference another provider",
				provider.name
			);
		}
		self.params = provider.params.clone();
		if let Some(model_override) = model_override {
			self.params.model = Some(model_override);
		}
		self.provider = provider.provider.clone();
		if let LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Custom(custom)) =
			&mut self.provider
		{
			custom
				.provider_override
				.get_or_insert_with(|| provider.name.clone());
		}
		if let Some(defaults) = provider.defaults.clone() {
			self.defaults = merge_optional_maps(defaults.defaults, self.defaults.take());
			self.overrides = merge_optional_maps(defaults.overrides, self.overrides.take());
			self.transformation =
				merge_optional_maps(defaults.transformation, self.transformation.take());
			self.request_transformation = self
				.request_transformation
				.take()
				.or(defaults.request_transformation);
			self.request_headers = self.request_headers.take().or(defaults.request_headers);
			self.response_headers = self.response_headers.take().or(defaults.response_headers);
			self.backend_tls = self.backend_tls.take().or(defaults.backend_tls);
			self.auth = self.auth.take().or(defaults.auth);
			self.health = self.health.take().or(defaults.health);
			self.backend_tunnel = self.backend_tunnel.take().or(defaults.backend_tunnel);
			self.prompt_caching = self.prompt_caching.take().or(defaults.prompt_caching);
		}
		Ok(())
	}

	#[allow(deprecated)]
	fn apply_provider_defaults(&mut self) {
		if self.params.base_url.is_some()
			|| self.params.host_override.is_some()
			|| self.params.path_override.is_some()
		{
			return;
		}
		if let LocalModelAIProvider::Preset(preset) = &self.provider {
			self.params.base_url = Some(strng::new(preset.base_url()));
		}
	}

	#[allow(deprecated)]
	fn apply_base_url(&mut self) -> anyhow::Result<()> {
		let Some(base_url) = self.params.base_url.as_deref() else {
			return Ok(());
		};
		let url = url::Url::parse(base_url)
			.with_context(|| format!("invalid params.baseUrl for model {}", self.name))?;
		if !url.username().is_empty()
			|| url.password().is_some()
			|| url.query().is_some()
			|| url.fragment().is_some()
		{
			bail!(
				"params.baseUrl for model {} cannot include user info, query parameters, or a fragment",
				self.name
			);
		}
		let port = url.port_or_known_default().with_context(|| {
			format!(
				"params.baseUrl for model {} must use http or https, or include an explicit port",
				self.name
			)
		})?;
		let host = url
			.host_str()
			.with_context(|| format!("params.baseUrl for model {} must include a host", self.name))?;
		self
			.params
			.host_override
			.get_or_insert_with(|| (host, port).into());
		let path = url.path().trim_end_matches('/');
		if self.params.path_override.is_none() {
			self
				.params
				.path_prefix
				.get_or_insert_with(|| strng::new(if path.is_empty() { "/" } else { path }));
		}
		if url.scheme() == "https" && self.backend_tls.is_none() {
			self.backend_tls = Some(http::backendtls::LocalBackendTLS::default());
		}
		Ok(())
	}
}

fn merge_optional_maps<T>(
	base: Option<HashMap<String, T>>,
	overrides: Option<HashMap<String, T>>,
) -> Option<HashMap<String, T>> {
	match (base, overrides) {
		(None, None) => None,
		(Some(base), None) => Some(base),
		(None, Some(overrides)) => Some(overrides),
		(Some(mut base), Some(overrides)) => {
			base.extend(overrides);
			Some(base)
		},
	}
}

#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum LocalGatewayRefs {
	One(Strng),
	Many(Vec<Strng>),
}

fn de_gateway_refs<'de, D>(deserializer: D) -> Result<Vec<Strng>, D::Error>
where
	D: Deserializer<'de>,
{
	Option::<LocalGatewayRefs>::deserialize(deserializer).map(|refs| match refs {
		None => Vec::new(),
		Some(LocalGatewayRefs::One(reference)) => vec![reference],
		Some(LocalGatewayRefs::Many(references)) => references,
	})
}

#[apply(schema_de!)]
struct LocalGateway {
	/// port is the port to listen on for this gateway.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	port: Option<u16>,
	/// bindAddress is the IPv4 or IPv6 address to listen on. Use `127.0.0.1` or `::1` for loopback.
	/// When omitted, listens on all interfaces (`::` on Unix with IPv6 enabled, otherwise `0.0.0.0`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	bind_address: Option<IpAddr>,
	/// protocol controls whether this gateway accepts HTTP/HTTPS routes or TCP/TLS routes. When omitted, gateways
	/// default to HTTP, or HTTPS when tls is set.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	protocol: Option<LocalGatewayProtocol>,
	/// listeners defines multiple named listeners under this gateway. When set, only `port` and `bindAddress` may be configured on the top level gateway.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	listeners: Vec<LocalGatewayListener>,

	/// tls enables HTTPS for this gateway. Maybe not be set with `listeners`
	#[serde(default, skip_serializing_if = "Option::is_none")]
	tls: Option<LocalTLSServerConfig>,
	/// frontendPolicies overrides the top-level `frontendPolicies` for connections to the port of
	/// this gateway. A policy that is not set here is taken from the top level.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	frontend_policies: Option<LocalFrontendPolicies>,
	#[serde(flatten)]
	policies: LocalGatewayPolicy,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct LocalAttachedRoute {
	/// gateways attaches this route to named gateways or gateway listeners.
	/// This can take the form of `<gateway-name>` or `<gateway-name>/<listener-name>` to attach to a specific listener within a gateway.
	/// If unset, the 'default' gateway will be used.
	#[serde(default, deserialize_with = "de_gateway_refs")]
	#[cfg_attr(feature = "schema", schemars(with = "LocalGatewayRefs"))]
	gateways: Vec<Strng>,
	#[serde(flatten)]
	route: LocalRoute,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct LocalAttachedTCPRoute {
	/// gateways attaches this route to named TCP/TLS gateways or gateway listeners.
	/// This can take the form of `<gateway-name>` or `<gateway-name>/<listener-name>` to attach to a specific listener within a gateway.
	/// If unset, the 'default' gateway will be used.
	#[serde(default, deserialize_with = "de_gateway_refs")]
	#[cfg_attr(feature = "schema", schemars(with = "LocalGatewayRefs"))]
	gateways: Vec<Strng>,
	#[serde(flatten)]
	route: LocalTCPRoute,
}

#[apply(schema_de!)]
struct LocalGatewayListener {
	/// name identifies this listener for gateway references like `gateways: gateway-name/listener-name`.
	#[serde(default)]
	name: Option<Strng>,
	/// Hostname defines what hostnames are served under this listener. Can be a wildcard.
	/// This allows serving multiple domains with different TLS configurations.
	/// If unset, all domains will be served (implicit wildcard).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	hostname: Option<Strng>,
	/// protocol controls whether this listener accepts HTTP/HTTPS routes or TCP/TLS routes. When omitted, listeners
	/// default to HTTP, or HTTPS when tls is set.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	protocol: Option<LocalGatewayProtocol>,
	/// tls enables HTTPS for this listener.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	tls: Option<LocalTLSServerConfig>,
	#[serde(flatten)]
	policies: LocalGatewayPolicy,
}

impl LocalGatewayListener {
	fn reference(&self, gateway: &str, index: usize) -> Strng {
		match &self.name {
			Some(name) => strng::format!("{gateway}/{name}"),
			None => strng::format!("{gateway}/listener{index}"),
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[allow(clippy::upper_case_acronyms)]
enum LocalGatewayProtocol {
	HTTP,
	HTTPS,
	TCP,
	TLS,
}

#[apply(schema_de!)]
struct LocalBind {
	/// Port to bind on. Omit it for an internal wildcard bind (which serves any destination port
	/// via in-process routing). A numeric port is required unless `mode` is `internal`.
	#[serde(default)]
	port: Option<u16>,
	/// Protocol handling for the entire bind. When omitted, it is inferred from the listeners.
	#[serde(default)]
	protocol: Option<LocalBindProtocol>,
	/// Named listeners bound on this port, which may use different protocols and TLS.
	listeners: Vec<LocalListener>,
	/// Protocol used to tunnel backend connections, such as Direct or HBONE.
	#[serde(default)]
	tunnel_protocol: TunnelProtocol,
	/// Whether the bind opens an OS listener socket. Defaults to `standard` (binds the port).
	/// Set to `internal` to create a routing-only bind that does not bind a socket.
	#[serde(default)]
	mode: BindMode,
}

impl LocalBind {
	/// UDP binds open a UDP socket, so they may share a port number with a TCP bind.
	fn is_udp(&self) -> bool {
		matches!(self.protocol, Some(LocalBindProtocol::UDP))
			|| self
				.listeners
				.iter()
				.any(|l| matches!(l.protocol, LocalListenerProtocol::UDP))
	}

	fn key_and_port(&self) -> anyhow::Result<(Strng, u16)> {
		// A standard bind requires a numeric port; an internal bind may omit the port to act as
		// the wildcard fallback that serves any destination port via in-process routing.
		if self.port.is_none() && self.mode != BindMode::Internal {
			bail!("a bind without a port must set mode: internal");
		}
		// The runtime treats an internal bind with port 0 as the wildcard, whether the port was
		// omitted or explicitly set to 0. Keep both representations on the single `bind/wildcard`
		// key (and address port 0) so they are indistinguishable downstream.
		let bind_port = self.port.unwrap_or(0);
		let is_wildcard = self.mode == BindMode::Internal && bind_port == 0;
		let bind_name = if is_wildcard {
			strng::literal!("bind/wildcard")
		} else if self.is_udp() {
			strng::format!("bind/{bind_port}/udp")
		} else {
			strng::format!("bind/{bind_port}")
		};
		Ok((bind_name, bind_port))
	}
}

fn default_bind_ip(config: &crate::Config) -> IpAddr {
	if cfg!(target_family = "unix") && config.ipv6_enabled {
		IpAddr::V6(Ipv6Addr::UNSPECIFIED)
	} else {
		IpAddr::V4(Ipv4Addr::UNSPECIFIED)
	}
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE", deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[allow(clippy::upper_case_acronyms)]
enum LocalBindProtocol {
	HTTP,
	TLS,
	TCP,
	UDP,
	/// EXPERIMENTAL: Detects TLS, plaintext HTTP, or opaque TCP from the first bytes of each
	/// connection and chooses the appropriate listener. Use an explicit protocol whenever
	/// possible. AUTO requires client-first opaque protocols that look like a TLS or HTTP request.
	AUTO,
}

impl From<LocalBindProtocol> for BindProtocol {
	fn from(protocol: LocalBindProtocol) -> Self {
		match protocol {
			LocalBindProtocol::HTTP => BindProtocol::http,
			LocalBindProtocol::TLS => BindProtocol::tls,
			LocalBindProtocol::TCP => BindProtocol::tcp,
			LocalBindProtocol::UDP => BindProtocol::udp,
			LocalBindProtocol::AUTO => BindProtocol::auto,
		}
	}
}

#[apply(schema_de!)]
pub struct LocalListenerName {
	// User facing name
	/// Name identifying this listener, referenced by `gateways: gateway-name/listener-name`.
	#[serde(default)]
	pub name: Option<Strng>,
	/// Namespace scoping this listener.
	#[serde(default)]
	pub namespace: Option<Strng>,
}

#[apply(schema_de!)]
struct LocalListener {
	#[serde(flatten)]
	name: LocalListenerName,
	/// Can be a wildcard
	hostname: Option<Strng>,
	/// Protocol this listener accepts: HTTP, HTTPS, TCP, TLS, UDP, or HBONE.
	#[serde(default)]
	protocol: LocalListenerProtocol,
	/// TLS configuration, used with the HTTPS and TLS protocols.
	tls: Option<LocalTLSServerConfig>,
	/// HTTP routes attached directly to this listener.
	routes: Option<Vec<LocalRoute>>,
	/// TCP routes attached directly to this listener.
	tcp_routes: Option<Vec<LocalTCPRoute>>,
	/// UDP routes attached directly to this listener.
	udp_routes: Option<Vec<LocalUDPRoute>>,
	/// Gateway-level policies applied to all traffic on this listener.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<LocalGatewayPolicy>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE", deny_unknown_fields)]
#[allow(clippy::upper_case_acronyms)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
enum LocalListenerProtocol {
	#[default]
	HTTP,
	HTTPS,
	TLS,
	TCP,
	UDP,
	HBONE,
}

#[derive(Default)]
#[apply(schema_de!)]
pub struct LocalTLSServerConfig {
	/// Certificate source mode. Static mode uses cert/key as the leaf certificate; dynamic CA
	/// mode uses cert/key as a CA for on-demand SNI leaf certificate issuance.
	/// Unused when `spiffe` is set.
	#[serde(default)]
	pub mode: LocalTLSServerMode,
	/// Path to the TLS certificate file (leaf certificate, or CA certificate in dynamic CA mode).
	/// Required unless `spiffe` is set.
	pub cert: Option<PathBuf>,
	/// Path to the TLS private key file.
	pub key: Option<PathBuf>,
	/// Path to a root CA certificate file used to validate client certificates (mTLS).
	/// Omit for one-way server TLS. Not used when `spiffe` is set.
	pub root: Option<PathBuf>,
	/// Source the serving identity from the SPIFFE Workload API.
	/// Mutually exclusive with `cert`/`key`/`root`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spiffe: Option<LocalSpiffeConfig>,
	/// Optional cipher suite allowlist (order is preserved).
	#[cfg_attr(feature = "schema", schemars(with = "Option<Vec<String>>"))]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cipher_suites: Option<Vec<crate::transport::tls::CipherSuite>>,
	/// Minimum supported TLS version (only TLS 1.2 and 1.3 are supported).
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		rename = "minTLSVersion",
		alias = "minTlsVersion"
	)]
	pub min_tls_version: Option<frontend::TLSVersion>,
	/// Maximum supported TLS version (only TLS 1.2 and 1.3 are supported).
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		rename = "maxTLSVersion",
		alias = "maxTlsVersion"
	)]
	pub max_tls_version: Option<frontend::TLSVersion>,
	/// Key exchange groups allowed for negotiating TLS.
	#[cfg_attr(feature = "schema", schemars(with = "Option<Vec<String>>"))]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key_exchange_groups: Option<Vec<crate::transport::tls::KeyExchangeGroup>>,
}

#[apply(schema_enum!)]
#[derive(Default)]
pub enum LocalTLSServerMode {
	#[default]
	Static,
	DynamicCa,
}

#[apply(schema_de!)]
pub struct LocalSpiffeConfig {
	/// Federated trust domains (beyond the gateway's own) whose inbound client SVIDs are accepted;
	/// the local trust domain is always implicit.
	#[serde(default)]
	pub additional_trust_domains: Vec<String>,
}

#[apply(schema_de!)]
pub struct LocalRouteName {
	/// Name identifying this route.
	#[serde(default)]
	pub name: Option<Strng>,
	/// Namespace scoping this route.
	#[serde(default)]
	pub namespace: Option<Strng>,
	/// Specific rule within this route.
	#[serde(default)]
	pub rule_name: Option<Strng>,
}

#[apply(schema_de!)]
pub struct LocalRouteGroup {
	/// Identifier for this route group, referenced by delegating routes.
	name: RouteGroupKey,
	/// HTTP routes grouped together for delegation and reuse.
	routes: Vec<LocalRoute>,
}

#[apply(schema_de!)]
pub struct LocalRoute {
	#[serde(flatten)]
	name: LocalRouteName,
	/// Can be a wildcard
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	hostnames: Vec<Strng>,
	/// Conditions (path, method, headers, query) that select this route.
	#[serde(default = "default_matches")]
	matches: Vec<RouteMatch>,
	/// Route-level policies applied before backend selection.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<FilterOrPolicy>,
	/// Weighted backends this route forwards traffic to.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	backends: Vec<LocalRouteBackend>,
}

#[apply(schema_de!)]
pub struct LocalRouteBackend {
	/// Relative weight for load balancing across backends. Defaults to 1.
	#[serde(default = "default_weight")]
	pub weight: usize,
	#[serde(flatten)]
	pub backend: LocalBackend,
	/// Backend-level policies such as TLS, authentication, and transformations.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub policies: Option<LocalBackendPolicies>,
}

fn default_weight() -> usize {
	1
}

#[apply(schema_de!)]
pub struct FullLocalBackend {
	/// Identifier for this backend, referenced by routes.
	pub name: BackendKey,
	#[serde(flatten)]
	pub spec: FullLocalBackendSpec,
	/// Backend-level policies such as TLS, authentication, transformations, and health checks.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub policies: Option<LocalBackendPolicies>,
}

#[apply(schema_de!)]
#[allow(clippy::large_enum_variant)]
pub enum FullLocalBackendSpec {
	/// Hostname or IP address of the upstream to route to.
	#[serde(rename = "host")]
	Opaque(Target),
	/// Resolve the dial target from request metadata using a CEL expression.
	Dynamic {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		target: Option<Arc<crate::cel::Expression>>,
	},
	/// Route to the in-process admin service instead of a network upstream.
	#[serde(rename = "internal")]
	Internal(InternalBackend),
	#[serde(rename = "mcp")]
	MCP(LocalMcpBackend),
	#[serde(rename = "ai")]
	AI(LocalAIBackend),
	#[serde(rename = "aws")]
	Aws(LocalAwsBackend),
}

impl From<FullLocalBackendSpec> for LocalBackend {
	fn from(spec: FullLocalBackendSpec) -> Self {
		match spec {
			FullLocalBackendSpec::Opaque(t) => LocalBackend::Opaque(t),
			FullLocalBackendSpec::Dynamic { target } => LocalBackend::Dynamic { target },
			FullLocalBackendSpec::Internal(t) => LocalBackend::Internal(t),
			FullLocalBackendSpec::MCP(m) => LocalBackend::MCP(m),
			FullLocalBackendSpec::AI(a) => LocalBackend::AI(a),
			FullLocalBackendSpec::Aws(a) => LocalBackend::Aws(a),
		}
	}
}

#[apply(schema_de!)]
pub struct LocalAwsBackend {
	#[serde(flatten)]
	pub service: LocalAwsService,
}

#[apply(schema_de!)]
pub enum LocalAwsService {
	#[serde(rename = "agentCore")]
	AgentCore(LocalAgentCoreBackend),
}

#[apply(schema_de!)]
pub struct LocalAgentCoreBackend {
	/// ARN of the Bedrock AgentCore runtime (arn:aws:bedrock-agentcore:REGION:ACCOUNT:runtime/ID).
	pub agent_runtime_arn: String,
	/// Endpoint qualifier (version or alias) for the AgentCore runtime invocation.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub qualifier: Option<String>,
}

#[apply(schema!)]
/// Selects how an internal backend maps proxy requests to the admin API.
pub enum InternalBackend {
	/// Forward the request to the admin API using the request's current path and query.
	#[serde(rename = "forward")]
	Forward,
	/// Forward to the built-in UI, which is served under `base_path`. Set from `ui.basePath`.
	#[serde(skip_deserializing, rename_all = "camelCase")]
	#[cfg_attr(feature = "schema", schemars(skip))]
	Ui { base_path: Strng },
	/// Rewrite all requests to this admin API path, preserving the original query string.
	#[serde(untagged)]
	Path(Strng),
}

#[apply(schema_de!)]
#[allow(clippy::large_enum_variant)] // Size is not sensitive for local config
pub enum LocalBackend {
	// This one is a reference
	/// Route to a Service defined in the top-level `services` list.
	Service {
		/// Name of the target Service, as defined in the top-level `services` list.
		name: NamespacedHostname,
		/// Port on the target Service to route to.
		port: u16,
	},
	Backend(BackendKey),
	// Rest are inlined
	/// Hostname or IP address of the upstream to route to.
	#[serde(rename = "host")]
	Opaque(Target),
	/// Route to the in-process admin service instead of a network upstream.
	Internal(InternalBackend),
	Dynamic {
		/// CEL expression evaluated against the request to compute the dial
		/// target (e.g. `extproc.workerPodIp + ":" + string(extproc.workerPodPort)`
		/// to read dynamic metadata an extProc policy already set). Must
		/// evaluate to a `host:port` string. The expression and any policy that
		/// supplies its dynamic metadata are trusted to select the dial target.
		/// If unset, the target is read from the request's own :authority/URI, as
		/// today.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		target: Option<Arc<crate::cel::Expression>>,
	},
	#[serde(rename = "mcp")]
	MCP(LocalMcpBackend),
	#[serde(rename = "ai")]
	AI(LocalAIBackend),
	#[serde(rename = "aws")]
	Aws(LocalAwsBackend),
	#[serde(rename = "routeGroup")]
	RouteGroup(RouteGroupKey),
	Invalid,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(untagged, deny_unknown_fields))]
#[allow(clippy::large_enum_variant)] // Size is not sensitive for local config
/// LLM backend. This backend is discouraged. Use `llm.models` for new configurations. Clients can then select a model by name on shared LLM endpoints.
pub enum LocalAIBackend {
	Provider(LocalNamedAIProvider),
	Groups { groups: Vec<LocalAIProviders> },
}

// Custom impl to avoid terrible 'not match any variant of untagged' errors.
impl<'de> Deserialize<'de> for LocalAIBackend {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		serde_untagged::UntaggedEnumVisitor::new()
			.map(|map| {
				let v: serde_json::Value = map.deserialize()?;

				if let serde_json::Value::Object(m) = &v
					&& m.len() == 1
					&& let Some(g) = m.get("groups")
				{
					Ok(LocalAIBackend::Groups {
						groups: Vec::<LocalAIProviders>::deserialize(g).map_err(serde::de::Error::custom)?,
					})
				} else {
					Ok(LocalAIBackend::Provider(
						LocalNamedAIProvider::deserialize(&v).map_err(serde::de::Error::custom)?,
					))
				}
			})
			.deserialize(deserializer)
	}
}

#[apply(schema_de!)]
pub struct LocalAIProviders {
	/// LLM providers in this group, load balanced together.
	providers: Vec<LocalNamedAIProvider>,
}

#[apply(schema_de!)]
pub struct LocalNamedAIProvider {
	/// Name identifying this provider, referenced by `llm.models[].provider`.
	pub name: Strng,
	/// The upstream LLM provider type and its configuration.
	pub provider: AIProvider,
	/// Override the upstream host for this provider.
	pub host_override: Option<Target>,
	/// Override the upstream path for this provider.
	pub path_override: Option<Strng>,
	/// Override the default base path prefix for this provider.
	pub path_prefix: Option<Strng>,
	/// Whether to tokenize on the request flow. This enables us to do more accurate rate limits,
	/// since we know (part of) the cost of the request upfront.
	/// This comes with the cost of an expensive operation.
	#[serde(default)]
	pub tokenize: bool,
	/// Backend policies applied to traffic to this provider.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub policies: Option<LocalBackendPolicies>,
}

impl LocalAIBackend {
	pub async fn translate(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<AIBackend> {
		let providers = match self {
			LocalAIBackend::Provider(p) => {
				vec![vec![p]]
			},
			LocalAIBackend::Groups { groups } => groups.into_iter().map(|g| g.providers).collect_vec(),
		};
		let mut ep_groups = vec![];
		for g in providers {
			let mut group = vec![];
			for p in g {
				if let AIProvider::Bedrock(bedrock) = &p.provider
					&& (bedrock.guardrail_identifier.is_some() || bedrock.guardrail_version.is_some())
					&& matches!(
						bedrock.endpoint_preference,
						crate::llm::bedrock::BedrockEndpointPreference::MantlePreferred
							| crate::llm::bedrock::BedrockEndpointPreference::MantleOnly
					) {
					bail!("Bedrock guardrails cannot be used with MantlePreferred or MantleOnly");
				}
				validate_inference_routing_scope(
					p.policies.as_ref(),
					InferenceRoutingScope::AIProviderPolicies,
				)?;
				let policies = match p.policies {
					Some(p) => p.translate(resources).await?,
					None => Vec::new(),
				};
				group.push((
					p.name.clone(),
					NamedAIProvider {
						name: p.name,
						provider: p.provider,
						provider_backend: None,
						host_override: p.host_override,
						path_override: p.path_override,
						path_prefix: p.path_prefix,
						tokenize: p.tokenize,
						inline_policies: policies,
					},
				));
			}
			ep_groups.push(group);
		}
		let es = types::loadbalancer::EndpointSet::new(ep_groups);
		Ok(AIBackend::new(es))
	}
}

impl LocalBackend {
	async fn make_mcp_backend(
		b: Backend,
		policies: Option<SimpleLocalBackendPolicies>,
		tls: bool,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> Result<BackendWithPolicies, anyhow::Error> {
		let mut inline_policies = match policies {
			Some(p) => {
				LocalBackendPolicies {
					simple: p,
					mcp_authorization: None,
					mcp_guardrails: None,
					a2a: None,
					inference_routing: None,
					session_affinity: None,
					ai: None,
					response_header_modifier: None,
					request_redirect: None,
					health: None,
					ext_authz: None,
					authorization: None,
				}
				.translate(resources)
				.await?
			},
			None => Vec::new(),
		};
		if tls {
			inline_policies.push(BackendTrafficPolicy::BackendTLS(
				LocalBackendTLS::default().try_into(resources).await?,
			));
		}
		Ok(BackendWithPolicies {
			backend: b,
			inline_policies,
		})
	}

	async fn process_mcp_backend(
		name: ResourceName,
		backend: McpBackendHost,
		policies: Option<SimpleLocalBackendPolicies>,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<(
		SimpleBackendReference,
		Option<String>,
		Option<BackendWithPolicies>,
	)> {
		Ok(match backend.process()? {
			ProcessedMcpBackendHost::Inline { backend, path, tls } => {
				let (bref, be) = mcp_to_simple_backend_and_ref(name, backend);
				let be = match be {
					Some(b) => Some(Self::make_mcp_backend(b, policies, tls, resources).await?),
					None => None,
				};
				(bref, Some(path), be)
			},
			ProcessedMcpBackendHost::Reference { .. } if policies.is_some() => {
				anyhow::bail!("cannot use backend reference when policies are defined for an MCP target");
			},
			ProcessedMcpBackendHost::Reference { backend, path } => (backend, path, None),
		})
	}

	pub async fn as_backends(
		&self,
		name: ResourceName,
		resources: &crate::resource_manager::ResourceFetcher,
		mcp_session_ttl: Duration,
	) -> anyhow::Result<Vec<BackendWithPolicies>> {
		Ok(match self {
			LocalBackend::Service { .. } => vec![], // These stay as references
			LocalBackend::Backend(_) => vec![],     // These stay as references
			LocalBackend::Opaque(tgt) => vec![Backend::Opaque(name, tgt.clone()).into()],
			LocalBackend::Internal(tgt) => vec![Backend::Internal(name, tgt.clone()).into()],
			LocalBackend::Dynamic { target } => vec![Backend::Dynamic(name, target.clone()).into()],
			LocalBackend::MCP(tgt) => {
				if tgt.targets.len() <= 1 && tgt.targets.iter().any(|target| target.condition.is_some()) {
					bail!("mcp target condition requires at least two configured targets");
				}
				if let Some(dup) = tgt
					.targets
					.iter()
					.map(|t| t.name.as_str())
					.duplicates()
					.next()
				{
					bail!("duplicate mcp target name {dup:?}");
				}
				let mut targets = vec![];
				let mut backends = vec![];
				for (idx, t) in tgt.targets.iter().enumerate() {
					validate_mcp_target_name(t.name.as_str()).map_err(Error::msg)?;
					let name = strng::format!("mcp/{}/{}", name.clone(), idx);
					let spec = match t.spec.clone() {
						LocalMcpTargetSpec::Sse { backend } => {
							let (bref, path, be) = Self::process_mcp_backend(
								local_name(name.clone()),
								backend,
								t.policies.clone(),
								resources,
							)
							.await?;
							if let Some(be) = be {
								backends.push(be);
							}
							McpTargetSpec::Sse(SseTargetSpec {
								backend: bref,
								path: path.ok_or_else(|| anyhow!("path is required when backend is set"))?,
							})
						},
						LocalMcpTargetSpec::Mcp { backend } => {
							let (bref, path, be) = Self::process_mcp_backend(
								local_name(name.clone()),
								backend,
								t.policies.clone(),
								resources,
							)
							.await?;
							if let Some(be) = be {
								backends.push(be);
							}
							McpTargetSpec::Mcp(StreamableHTTPTargetSpec {
								backend: bref,
								path: path.ok_or_else(|| anyhow!("path is required when backend is set"))?,
							})
						},
						LocalMcpTargetSpec::Stdio {
							cmd,
							args,
							env,
							clear_env,
						} => {
							if t.policies.is_some() {
								anyhow::bail!(
									"stdio MCP target '{}': policies are not supported (stdio has no backend connection)",
									t.name,
								);
							}
							McpTargetSpec::Stdio {
								cmd,
								args,
								env,
								clear_env,
							}
						},
						LocalMcpTargetSpec::OpenAPI { backend, schema } => {
							let (bref, path, be) = Self::process_mcp_backend(
								local_name(name.clone()),
								backend,
								t.policies.clone(),
								resources,
							)
							.await?;
							if let Some(be) = be {
								backends.push(be);
							}

							let openapi_schema = schema.load_openapi_schema(resources).await?;
							// A root path is indistinguishable from an absent one in host URIs, so both use the schema.
							let prefix = match path.as_deref().filter(|p| !p.is_empty() && *p != "/") {
								Some(p) => validate_openapi_prefix(p)
									.map_err(|e| anyhow!("openapi MCP target '{}': {e}", t.name))?,
								None => crate::mcp::openapi_server_prefix(&openapi_schema)
									.map_err(|e| anyhow!("openapi MCP target '{}': {e}", t.name))?,
							};
							let tools = crate::mcp::parse_openapi_schema(&openapi_schema)
								.map_err(|e| anyhow!("openapi MCP target '{}': {e}", t.name))?;
							McpTargetSpec::OpenAPI(OpenAPITarget {
								backend: bref,
								tools: tools.into(),
								prefix,
							})
						},
					};
					if t.list_cache.as_ref().is_some_and(|lc| lc.ttl.is_zero()) {
						anyhow::bail!("MCP target '{}': listCache ttl must be positive", t.name);
					}
					let t = McpTarget {
						name: t.name.clone(),
						condition: t.condition.clone(),
						spec,
						list_cache: t.list_cache.clone(),
						list_responses: Default::default(),
					};
					targets.push(Arc::new(t));
				}
				let stateful = match &tgt.stateful_mode {
					McpStatefulMode::Stateless => false,
					McpStatefulMode::Stateful => true,
				};
				if let Some(server) = &tgt.server {
					server.validate().map_err(Error::msg)?;
				}
				let m = McpBackend {
					targets,
					stateful,
					prefix_mode: tgt.prefix_mode.unwrap_or_default(),
					failure_mode: tgt.failure_mode.unwrap_or_default(),
					session_idle_ttl: mcp_session_ttl,
					sse_keep_alive: tgt.sse_keep_alive,
					dns_rebinding_protection: tgt.dns_rebinding_protection,
					server: tgt.server.clone(),
				};
				backends.push(Backend::MCP(name, m).into());
				backends
			},
			LocalBackend::AI(tgt) => {
				let be = tgt.clone().translate(resources).await?;
				vec![Backend::AI(name, be).into()]
			},
			LocalBackend::Aws(aws_backend) => {
				let config = match &aws_backend.service {
					LocalAwsService::AgentCore(ac) => {
						let agentcore_config =
							agentcore::AgentCoreConfig::new(ac.agent_runtime_arn.clone(), ac.qualifier.clone())?;
						crate::aws::AwsBackendConfig {
							service: crate::aws::AwsService::AgentCore(agentcore_config),
						}
					},
				};
				vec![Backend::Aws(name, config).into()]
			},
			LocalBackend::RouteGroup(_) => vec![], // Route groups stay as references
			LocalBackend::Invalid => vec![Backend::Invalid.into()],
		})
	}
}

impl SimpleLocalBackend {
	pub fn as_backends(
		&self,
		name: ResourceName,
		policies: Vec<BackendTrafficPolicy>,
	) -> Option<SimpleBackendWithPolicies> {
		match self {
			SimpleLocalBackend::Service { .. } => None, // These stay as references
			SimpleLocalBackend::Opaque(tgt) => Some(SimpleBackendWithPolicies {
				backend: SimpleBackend::Opaque(name, tgt.clone()),
				inline_policies: policies,
			}),
			SimpleLocalBackend::Backend(_) => None,
			SimpleLocalBackend::Invalid => Some(SimpleBackend::Invalid.into()),
		}
	}
}

/// Whether to keep a persistent session across requests (Stateful) or create one per request (Stateless).
#[apply(schema_de!)]
#[derive(Default)]
pub enum McpStatefulMode {
	Stateless,
	#[default]
	Stateful,
}

#[apply(schema_de!)]
pub struct LocalMcpBackend {
	/// MCP server targets to multiplex together.
	#[serde(default)]
	pub targets: Vec<Arc<LocalMcpTarget>>,
	#[serde(default)]
	pub stateful_mode: McpStatefulMode,
	/// How to namespace tool names when multiplexing: `always` prefix with the target name, or only prefix when needed (`conditional`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub prefix_mode: Option<McpPrefixMode>,
	/// Behavior when one or more MCP targets fail to initialize or fail during fanout.
	/// Defaults to `failClosed`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub failure_mode: Option<FailureMode>,
	/// Interval at which SSE keep-alive comments are sent on long-lived MCP streams.
	/// Disabled when unset. Set this when a load balancer or API gateway sits in front
	/// of agentgateway and reaps connections that carry no traffic.
	#[serde(
		default,
		with = "crate::serdes::serde_dur_option",
		skip_serializing_if = "Option::is_none"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub sse_keep_alive: Option<Duration>,
	/// Opt-in MCP DNS rebinding protection (Host/Origin must be localhost).
	/// Off by default; see https://github.com/agentgateway/agentgateway/issues/1855.
	#[serde(default, skip_serializing_if = "crate::serdes::is_default")]
	pub dns_rebinding_protection: bool,
	/// Overrides for the MCP `serverInfo` and gateway instructions reported to clients on
	/// `initialize`/`server/discover` when multiplexing multiple targets. Unset fields fall
	/// back to the normal defaults.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub server: Option<McpServerOverrides>,
}

#[apply(schema_de!)]
pub struct LocalMcpTarget {
	/// Name identifying this MCP target, used to prefix tool and resource names when multiplexing.
	pub name: McpTargetName,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub condition: Option<Arc<cel::Expression>>,
	#[serde(flatten)]
	pub spec: LocalMcpTargetSpec,
	/// Transport policies for connecting to this target's backend. Not supported
	/// on stdio targets. MCP policies (mcpAuthorization, mcpGuardrails) apply to
	/// the full target set and belong on the route or `mcp.policies`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub policies: Option<SimpleLocalBackendPolicies>,
	/// Caching for list responses that the server does not mark as cacheable for everyone.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub list_cache: Option<McpListCache>,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "McpBackendHostSerde"))]
pub enum McpBackendHost {
	Host {
		host: String,
		port: Option<u16>,
		path: Option<String>,
	},
	Backend {
		backend: BackendKey,
		path: Option<String>,
	},
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
#[allow(dead_code)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
enum McpBackendHostSerde {
	HostUri {
		/// Hostname or URI of the MCP server, for example `https://example.com` or `example.com:443`.
		host: String,
	},
	HostParts {
		/// Hostname or IP address of the MCP server.
		host: String,
		/// Port on the MCP server to connect to.
		port: u16,
		/// Request path on the MCP server.
		path: String,
	},
	Backend {
		backend: BackendKey,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		path: Option<String>,
	},
}

#[apply(schema_de!)]
struct McpBackendHostInput {
	host: Option<String>,
	port: Option<u16>,
	path: Option<String>,
	backend: Option<BackendKey>,
}

pub enum ProcessedMcpBackendHost {
	Inline {
		backend: Target,
		path: String,
		tls: bool,
	},
	Reference {
		backend: SimpleBackendReference,
		path: Option<String>,
	},
}

impl<'de> serde::Deserialize<'de> for McpBackendHost {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		let raw = McpBackendHostInput::deserialize(deserializer)?;
		match (raw.host, raw.port, raw.path, raw.backend) {
			(Some(host), port, path, None) => Ok(Self::Host { host, port, path }),
			(None, None, path, Some(backend)) => Ok(Self::Backend { backend, path }),
			(None, Some(_), _, Some(_)) | (Some(_), _, _, Some(_)) => Err(serde::de::Error::custom(
				"cannot mix host/port with backend for MCP target backend configuration",
			)),
			(None, Some(_), _, None) => Err(serde::de::Error::custom(
				"host is required when port is set for MCP target backend configuration",
			)),
			(None, None, Some(_), None) => Err(serde::de::Error::custom(
				"host or backend is required when path is set for MCP target backend configuration",
			)),
			(None, None, None, None) => Err(serde::de::Error::custom(
				"host or backend is required for MCP target backend configuration",
			)),
		}
	}
}

// The prefix is formatted directly after the authority, so anything but a plain path could
// rewrite the upstream URL.
fn validate_openapi_prefix(prefix: &str) -> anyhow::Result<String> {
	if !prefix.starts_with('/')
		|| prefix.starts_with("//")
		|| prefix.contains(['?', '#', '\\'])
		|| prefix.parse::<::http::uri::PathAndQuery>().is_err()
	{
		anyhow::bail!(
			"path must start with a single '/' and must not contain a query, fragment, or backslash"
		);
	}
	Ok(prefix.to_string())
}

impl McpBackendHost {
	pub fn process(&self) -> anyhow::Result<ProcessedMcpBackendHost> {
		Ok(match self {
			McpBackendHost::Backend { backend, path } => ProcessedMcpBackendHost::Reference {
				backend: SimpleBackendReference::Backend(local_backend_reference(backend)),
				path: path.clone(),
			},
			McpBackendHost::Host { host, port, path } => match (host, port, path) {
				(host, Some(port), Some(path)) => {
					if host.parse::<IpAddr>().is_err() {
						let authority =
							::http::uri::Authority::try_from(host.as_str()).context("invalid MCP host")?;
						if authority.host() != host {
							anyhow::bail!("invalid MCP host: expected only a hostname or IP address");
						}
					}
					let b = Target::from((host.as_str(), *port));
					ProcessedMcpBackendHost::Inline {
						backend: b,
						path: path.clone(),
						tls: false,
					}
				},
				(host, None, None) => {
					let uri = Uri::try_from(host.as_str())?;
					let Some(host) = uri.host() else {
						anyhow::bail!("no host")
					};
					let scheme = uri.scheme().unwrap_or(&http::Scheme::HTTP);
					let port = uri.port_u16();
					let path = uri.path();
					let port = match (scheme, port) {
						(s, p) if s == &http::Scheme::HTTP => p.unwrap_or(80),
						(s, p) if s == &http::Scheme::HTTPS => p.unwrap_or(443),
						(_, _) => {
							anyhow::bail!("invalid scheme: {:?}", scheme);
						},
					};

					let b = Target::from((host, port));
					ProcessedMcpBackendHost::Inline {
						backend: b,
						path: path.to_string(),
						tls: scheme == &http::Scheme::HTTPS,
					}
				},
				_ => {
					anyhow::bail!("if port or path is set, both must be set; otherwise, use only host")
				},
			},
		})
	}
}

#[apply(schema_de!)]
pub enum LocalMcpTargetSpec {
	/// Connect to a remote MCP server over HTTP with Server-Sent Events (SSE) streaming.
	#[serde(rename = "sse")]
	Sse {
		#[serde(flatten)]
		backend: McpBackendHost,
	},
	#[serde(rename = "mcp")]
	Mcp {
		#[serde(flatten)]
		backend: McpBackendHost,
	},
	#[serde(rename = "stdio")]
	Stdio {
		cmd: String,
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		args: Vec<String>,
		#[serde(default, skip_serializing_if = "HashMap::is_empty")]
		env: HashMap<String, String>,
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		clear_env: bool,
	},
	/// Expose the operations in an OpenAPI schema as MCP tools.
	/// A non-root path in `host` or `path` replaces the schema's server path.
	#[serde(rename = "openapi")]
	OpenAPI {
		#[serde(flatten)]
		backend: McpBackendHost,
		schema: serdes::FileInlineOrRemote,
	},
}

fn default_matches() -> Vec<RouteMatch> {
	vec![RouteMatch {
		headers: vec![],
		path: PathMatch::PathPrefix("/".into()),
		method: None,
		query: vec![],
	}]
}

fn mcp_matches() -> Vec<RouteMatch> {
	vec![
		RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix("/mcp".into()),
			method: None,
			query: vec![],
		},
		RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix("/sse".into()),
			method: None,
			query: vec![],
		},
		RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix("/.well-known".into()),
			method: None,
			query: vec![],
		},
	]
}

fn ui_matches(oidc_redirect_path: Option<Strng>) -> Vec<RouteMatch> {
	let mut paths = vec![
		PathMatch::Exact("/".into()),
		PathMatch::PathPrefix("/api/auth".into()),
		PathMatch::PathPrefix("/ui".into()),
		PathMatch::PathPrefix("/api/runtime".into()),
		PathMatch::PathPrefix("/api/config".into()),
		PathMatch::PathPrefix("/api/cel".into()),
		PathMatch::PathPrefix("/api/logs".into()),
		PathMatch::PathPrefix("/api/costs".into()),
		PathMatch::PathPrefix("/api/budgets".into()),
	];
	if let Some(path) = oidc_redirect_path
		&& !paths.iter().any(|existing| match existing {
			PathMatch::Exact(existing) | PathMatch::PathPrefix(existing) => existing == &path,
			_ => unreachable!(),
		}) {
		paths.push(PathMatch::Exact(path));
	}
	paths
		.into_iter()
		.map(|path| RouteMatch {
			headers: vec![],
			path,
			method: None,
			query: vec![],
		})
		.collect()
}

#[apply(schema_de!)]
struct LocalTCPRoute {
	#[serde(flatten)]
	name: LocalRouteName,
	/// Can be a wildcard
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	hostnames: Vec<Strng>,
	/// TCP-level policies applied to traffic on this route.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	policies: Option<TCPFilterOrPolicy>,
	/// Weighted backends this TCP route forwards traffic to.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	backends: Vec<LocalTCPRouteBackend>,
}

#[apply(schema_de!)]
struct LocalUDPRoute {
	#[serde(flatten)]
	name: LocalRouteName,
	/// Weighted backends this UDP route forwards traffic to.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	backends: Vec<LocalUDPRouteBackend>,
}

#[apply(schema_de!)]
struct LocalUDPRouteBackend {
	/// Relative weight for load balancing across UDP backends. Defaults to 1.
	#[serde(default = "default_weight")]
	weight: usize,
	#[serde(flatten)]
	backend: LocalTCPBackend,
}

#[apply(schema_de!)]
pub struct LocalTCPRouteBackend {
	/// Relative weight for load balancing across TCP backends. Defaults to 1.
	#[serde(default = "default_weight")]
	pub weight: usize,
	#[serde(flatten)]
	pub backend: LocalTCPBackend,
	/// Backend-level policies for TCP backends, such as TLS, authentication, and tunneling.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub policies: Option<LocalTCPBackendPolicies>,
}

#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(with = "SimpleLocalBackendSerde"))]
pub enum SimpleLocalBackendWithSchema {
	/// Service reference. Service must be defined in the top level services list.
	Service { name: NamespacedHostname, port: u16 },
	/// Hostname and port, with an optional scheme. Examples: `https://example.com`, `example.com:80`.
	#[serde(rename = "host")]
	Opaque(
		/// Hostname and port, with an optional scheme. Examples: `https://example.com`, `example.com:80`.
		TargetOrUri,
	),
	Backend(
		/// Explicit backend reference. Backend must be defined in the top level backends list
		BackendKey,
	),
	#[cfg_attr(feature = "schema", schemars(skip))]
	Invalid,
}

#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(with = "String"))]
#[serde(untagged)]
pub enum TargetOrUri {
	Target(Target),
	Uri(#[serde(with = "http_serde::uri")] Uri),
}

#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(with = "SimpleLocalBackendSerde"))]
pub enum SimpleLocalBackend {
	/// Service reference. Service must be defined in the top level services list.
	Service { name: NamespacedHostname, port: u16 },
	/// Hostname or IP address
	#[serde(rename = "host")]
	Opaque(
		/// Hostname or IP address
		Target,
	),
	Backend(
		/// Explicit backend reference. Backend must be defined in the top level backends list
		BackendKey,
	),
	#[serde(skip_deserializing)] // No need to deserialize an intentionally invalid entry
	#[cfg_attr(feature = "schema", schemars(skip))]
	Invalid,
}

#[allow(dead_code)]
#[apply(schema_de!)]
enum SimpleLocalBackendSerde {
	/// Service reference. Service must be defined in the top level services list.
	Service {
		/// Name of the target Service, as defined in the top-level `services` list.
		name: NamespacedHostname,
		/// Port on the target Service to route to.
		port: u16,
	},
	/// Hostname or IP address
	#[serde(rename = "host")]
	Opaque(
		/// Hostname or IP address
		Target,
	),
	Backend(
		/// Explicit backend reference. Backend must be defined in the top level backends list
		BackendKey,
	),
}

impl SimpleLocalBackend {
	pub fn as_backend(&self, name: ResourceName) -> Option<Backend> {
		match self {
			SimpleLocalBackend::Service { .. } => None, // These stay as references
			SimpleLocalBackend::Backend(_) => None,     // These stay as references
			SimpleLocalBackend::Opaque(tgt) => Some(Backend::Opaque(name, tgt.clone())),
			SimpleLocalBackend::Invalid => Some(Backend::Invalid),
		}
	}
}

#[apply(schema_de!)]
pub enum LocalTCPBackend {
	/// Service reference. Service must be defined in the top level services list.
	Service {
		/// Name of the target Service, as defined in the top-level `services` list.
		name: NamespacedHostname,
		/// Port on the target Service to route to.
		port: u16,
	},
	/// Hostname or IP address
	#[serde(rename = "host")]
	Opaque(Target),
	/// Resolve the dial target from downstream TLS SNI and the original destination port.
	Dynamic {
		/// CEL expression evaluated against TCP connection context to compute a
		/// `host:port` dial target. Available fields include `source.*` and
		/// `destination.*`; for TLS, `destination.hostname` is the sniffed SNI.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		target: Option<Arc<crate::cel::Expression>>,
	},
	Backend(
		/// Explicit backend reference. Backend must be defined in the top level backends list
		BackendKey,
	),
	#[serde(skip_deserializing)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	Invalid,
}

impl LocalTCPBackend {
	fn as_backend(
		&self,
		name: ResourceName,
		policies: Vec<BackendTrafficPolicy>,
	) -> Option<BackendWithPolicies> {
		let backend = match self {
			LocalTCPBackend::Service { .. } | LocalTCPBackend::Backend(_) => return None,
			LocalTCPBackend::Opaque(target) => Backend::Opaque(name, target.clone()),
			LocalTCPBackend::Dynamic { target } => Backend::Dynamic(name, target.clone()),
			LocalTCPBackend::Invalid => Backend::Invalid,
		};
		Some(BackendWithPolicies {
			backend,
			inline_policies: policies,
		})
	}
}

#[apply(schema_de!)]
struct LocalPolicy {
	/// Policy name used when attaching this policy to a target.
	pub name: ResourceName,
	/// Gateway, listener, route, or backend that this policy attaches to.
	pub target: PolicyTarget,

	/// When the policy runs. Gateway policies run before route selection, while route policies run after route selection.
	/// Use route policies by default unless the policy needs to affect route selection.
	#[serde(default)]
	pub phase: PolicyPhase,
	/// Policy settings to apply to the selected target.
	pub policy: FilterOrPolicy,
}

pub fn de_backend_auth<'de, D>(deserializer: D) -> Result<Option<LocalBackendAuth>, D::Error>
where
	D: Deserializer<'de>,
{
	fn validate_auth<E: serde::de::Error>(
		auth: LocalBackendAuthKind,
	) -> Result<LocalBackendAuthKind, E> {
		match auth {
			LocalBackendAuthKind::OAuthTokenExchange(auth) => {
				// OAuth has a few cross-field checks serde won't catch on its own.
				// Keep them here so untagged compat parsing still returns the real error.
				auth.validate_load().map_err(serde::de::Error::custom)?;
				Ok(LocalBackendAuthKind::OAuthTokenExchange(auth))
			},
			LocalBackendAuthKind::OAuthClientCredentials(auth) => {
				auth.validate_load().map_err(serde::de::Error::custom)?;
				Ok(LocalBackendAuthKind::OAuthClientCredentials(auth))
			},
			LocalBackendAuthKind::CrossAppAccess(auth) => {
				// The derived exchange is built on deserialize; validate here so untagged
				// compat parsing still returns the real cross-field error.
				auth.validate_load().map_err(serde::de::Error::custom)?;
				Ok(LocalBackendAuthKind::CrossAppAccess(auth))
			},
			LocalBackendAuthKind::WorkloadAuthorizationGrant(auth) => {
				auth.validate_load().map_err(serde::de::Error::custom)?;
				Ok(LocalBackendAuthKind::WorkloadAuthorizationGrant(auth))
			},
			auth => Ok(auth),
		}
	}

	Option::<BackendAuthCompat>::deserialize(deserializer)?
		.map(|auth| match auth {
			BackendAuthCompat::PlainKey { key, credentials } => Ok(LocalBackendAuth {
				kind: Some(LocalBackendAuthKind::Key {
					value: Some(key),
					expression: None,
					location: None,
				}),
				credentials,
			}),
			BackendAuthCompat::FullWithCredentials { auth, credentials } => Ok(LocalBackendAuth {
				kind: Some(validate_auth::<D::Error>(auth)?),
				credentials,
			}),
			BackendAuthCompat::CredentialsOnly { credentials } => Ok(LocalBackendAuth {
				kind: None,
				credentials,
			}),
			BackendAuthCompat::Full(auth) => Ok(LocalBackendAuth {
				kind: Some(validate_auth::<D::Error>(auth)?),
				credentials: Vec::new(),
			}),
		})
		.transpose()
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
enum BackendAuthCompat {
	PlainKey {
		#[cfg_attr(feature = "schema", schemars(with = "FileOrInline"))]
		key: FileOrInline,
		#[serde(default)]
		credentials: Vec<LocalBackendAuthCredential>,
	},
	FullWithCredentials {
		#[serde(flatten)]
		auth: LocalBackendAuthKind,
		credentials: Vec<LocalBackendAuthCredential>,
	},
	CredentialsOnly {
		credentials: Vec<LocalBackendAuthCredential>,
	},
	Full(LocalBackendAuthKind),
}

#[derive(Debug, Clone)]
pub struct LocalBackendAuth {
	kind: Option<LocalBackendAuthKind>,
	credentials: Vec<LocalBackendAuthCredential>,
}

// Mirrors BackendAuthCredential but holds the credential unresolved, so a
// file-backed value is loaded through the resource manager rather than at
// deserialization time.
/// An additional credential to inject on the backend request.
#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(rename = "BackendAuthCredential"))]
pub struct LocalBackendAuthCredential {
	/// Where the credential is inserted on the backend request.
	pub location: crate::http::auth::AuthorizationLocation,
	/// Credential value. Exactly one of `key`, `expression`, or `gcp` must be set.
	#[serde(default)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<FileOrInline>"))]
	pub key: Option<FileOrInline>,
	/// CEL expression evaluated against the request to produce the credential value.
	/// If it fails or does not return a string, the credential location is cleared instead.
	#[serde(default)]
	pub expression: Option<Arc<crate::cel::Expression>>,
	/// Fetch a Google Cloud access or ID token.
	#[serde(default)]
	pub gcp: Option<crate::http::auth::GcpAuth>,
}

impl LocalBackendAuth {
	async fn try_into(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<BackendAuth> {
		let kind = match self.kind {
			Some(LocalBackendAuthKind::Passthrough { location }) => {
				Some(BackendAuthKind::Passthrough { location })
			},
			Some(LocalBackendAuthKind::Key {
				value,
				expression,
				location,
			}) => Some(BackendAuthKind::Key {
				value: load_backend_auth_value(value, expression, "value", resources).await?,
				location,
			}),
			Some(LocalBackendAuthKind::Gcp(auth)) => Some(BackendAuthKind::Gcp(auth)),
			Some(LocalBackendAuthKind::Aws(auth)) => Some(BackendAuthKind::Aws(auth)),
			Some(LocalBackendAuthKind::Azure(auth)) => Some(BackendAuthKind::Azure(auth)),
			Some(LocalBackendAuthKind::Copilot) => Some(BackendAuthKind::Copilot),
			Some(LocalBackendAuthKind::JwtSign(auth)) => Some(BackendAuthKind::JwtSign(Box::new(
				(*auth).try_into(resources).await?,
			))),
			Some(LocalBackendAuthKind::OAuthTokenExchange(auth)) => {
				Some(BackendAuthKind::OAuthTokenExchange(auth))
			},
			Some(LocalBackendAuthKind::OAuthClientCredentials(auth)) => {
				Some(BackendAuthKind::OAuthClientCredentials(auth))
			},
			Some(LocalBackendAuthKind::CrossAppAccess(auth)) => {
				Some(BackendAuthKind::CrossAppAccess(auth))
			},
			Some(LocalBackendAuthKind::WorkloadAuthorizationGrant(auth)) => {
				Some(BackendAuthKind::WorkloadAuthorizationGrant(auth))
			},
			None => None,
		};
		let mut credentials = Vec::with_capacity(self.credentials.len());
		for credential in self.credentials {
			let sources = [
				credential.key.is_some(),
				credential.expression.is_some(),
				credential.gcp.is_some(),
			];
			if sources.into_iter().filter(|set| *set).count() != 1 {
				anyhow::bail!("backendAuth: exactly one of 'key', 'expression', or 'gcp' must be set");
			}
			let source = match credential.gcp {
				Some(gcp) => crate::http::auth::BackendAuthCredentialSource::Gcp(gcp),
				None => crate::http::auth::BackendAuthCredentialSource::Key(
					load_backend_auth_value(credential.key, credential.expression, "key", resources).await?,
				),
			};
			credentials.push(crate::http::auth::BackendAuthCredential {
				location: credential.location,
				source,
			});
		}
		Ok(BackendAuth { kind, credentials })
	}
}

async fn load_backend_auth_value(
	value: Option<FileOrInline>,
	expression: Option<Arc<crate::cel::Expression>>,
	value_field: &str,
	resources: &crate::resource_manager::ResourceFetcher,
) -> anyhow::Result<crate::http::auth::BackendAuthValue> {
	match (value, expression) {
		(Some(value), None) => Ok(load_secret(&value, resources).await?.into()),
		(None, Some(expression)) => Ok(crate::http::auth::BackendAuthValue::Expression { expression }),
		_ => anyhow::bail!("backendAuth: exactly one of '{value_field}' or 'expression' must be set"),
	}
}

/// Loads a secret through the resource manager, so a file-backed one is watched
/// and a change to it triggers a config reload rather than being read once at
/// parse time. Values are trimmed, matching the previous deserialize-time
/// behaviour: a file written by `echo` or a Kubernetes Secret commonly carries a
/// trailing newline.
async fn load_secret(
	value: &FileOrInline,
	resources: &crate::resource_manager::ResourceFetcher,
) -> anyhow::Result<SecretString> {
	let loaded = crate::serdes::load_file_or_inline(value, resources).await?;
	Ok(SecretString::from(loaded.trim().to_string()))
}

#[apply(schema_de!)]
#[cfg_attr(feature = "schema", schemars(rename = "BackendAuth"))]
enum LocalBackendAuthKind {
	/// Forward the validated incoming JWT to the backend.
	Passthrough {
		/// Where to place the forwarded credential in the backend request.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		location: Option<crate::http::auth::AuthorizationLocation>,
	},
	/// Send a configured secret value, or a value computed from the request, to the backend.
	/// Exactly one of `value` or `expression` must be set.
	Key {
		/// Secret value to send to the backend. File references are watched, so
		/// rotating the file reloads it without a restart.
		#[serde(default)]
		#[cfg_attr(feature = "schema", schemars(with = "Option<FileOrInline>"))]
		value: Option<FileOrInline>,
		/// CEL expression evaluated against the request to produce the value to send.
		/// If it fails or does not return a string, the target location is cleared instead.
		#[serde(default)]
		expression: Option<Arc<crate::cel::Expression>>,
		/// Where to place the secret in the backend request.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		location: Option<crate::http::auth::AuthorizationLocation>,
	},
	/// Authenticate to Google Cloud services.
	#[serde(rename = "gcp")]
	Gcp(crate::http::auth::GcpAuth),
	/// Sign backend requests with AWS credentials.
	#[serde(rename = "aws")]
	Aws(crate::http::auth::AwsAuth),
	/// Authenticate to Azure services.
	#[serde(rename = "azure")]
	Azure(crate::http::auth::AzureAuth),
	/// Authenticate to GitHub Copilot.
	#[serde(rename = "copilot")]
	Copilot,
	/// Sign a short-lived JWT with a private key on each request.
	#[serde(rename = "jwtSign")]
	JwtSign(Box<LocalJwtSignAuth>),
	/// Use OAuth token exchange flows to obtain a backend access token.
	#[serde(rename = "oauthTokenExchange")]
	OAuthTokenExchange(Box<crate::http::auth::OAuthTokenExchangeAuth>),
	/// Use OAuth client credentials grant (RFC 6749 §4.4) to obtain a backend access token.
	#[serde(rename = "oauthClientCredentials")]
	OAuthClientCredentials(Box<crate::http::auth::OAuthClientCredentialsAuth>),
	/// Use Cross App Access (Identity Assertion / ID-JAG) to obtain a backend access token.
	#[serde(rename = "crossAppAccess")]
	CrossAppAccess(Box<crate::http::auth::CrossAppAccessAuth>),
	/// Use a Workload Authorization Grant (WAG) to obtain a backend access token for the
	/// calling workload.
	#[serde(rename = "workloadAuthorizationGrant")]
	WorkloadAuthorizationGrant(Box<crate::http::auth::WorkloadAuthorizationGrantAuth>),
}

#[apply(schema_de!)]
#[derive(Default)]
struct LocalLLMPolicy {
	#[serde(flatten)]
	gateway: LocalGatewayPolicy,
	/// Guardrails to apply to every configured model.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	guardrails: Option<PromptGuard>,
	/// Local rate limits for incoming requests. Each gateway instance enforces its own limit. For a shared limit across instances, configure a remote rate limit service.
	#[serde(default)]
	local_rate_limit: Vec<crate::http::localratelimit::RateLimit>,
	/// Limits on in-flight requests, counted per key on this proxy instance.
	#[serde(default)]
	concurrency_limit: Vec<crate::http::concurrencylimit::ConcurrencyLimit>,
	/// Remote rate limit checks for incoming requests.
	#[serde(default)]
	remote_rate_limit: Option<crate::http::remoteratelimit::RemoteRateLimit>,
	/// Set request timeout limits.
	#[serde(default)]
	timeout: Option<timeout::Policy>,
	/// Retry matching failed upstream requests.
	#[serde(default)]
	retry: Option<retry::Policy>,
	/// Credentials the LLM routes accept; at least one must be present. An empty list allows
	/// unauthenticated requests.
	#[serde(default)]
	require_authentication: Option<Vec<AuthCredential>>,
}

#[apply(schema_de!)]
#[derive(Default)]
struct LocalGatewayPolicy {
	/// Authenticate browser requests with OIDC authorization code flow.
	#[serde(default)]
	oidc: Option<crate::http::oidc::LocalOidcConfig>,
	/// Authenticate incoming requests with JWT bearer tokens.
	#[serde(default)]
	jwt_auth: Option<crate::http::jwt::LocalJwtConfig>,
	/// Authorization rules for incoming HTTP requests.
	#[serde(default)]
	authorization: Option<Authorization>,
	/// Authorize incoming requests by calling an external authorization service.
	#[serde(default)]
	ext_authz: Option<LocalExtAuthzPolicy>,
	/// Send request and response data to an external processing service.
	#[serde(default)]
	ext_proc: Option<LocalExtProcPolicy>,
	/// Handle CORS preflight requests and append configured CORS headers to applicable requests.
	#[serde(default)]
	cors: Option<http::cors::Cors>,
	/// Modify request and response headers, bodies, or metadata.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<LocalTransformationPolicy>")
	)]
	transformations: Option<LocalTransformationPolicy>,
	/// Authenticate incoming requests with Basic Auth credentials from an htpasswd user database.
	#[serde(default)]
	basic_auth: Option<crate::http::basicauth::LocalBasicAuth>,
	/// Authenticate incoming requests with API keys.
	#[serde(default)]
	api_key: Option<crate::http::apikey::LocalAPIKeys>,
}

impl From<LocalGatewayPolicy> for FilterOrPolicy {
	fn from(val: LocalGatewayPolicy) -> Self {
		let LocalGatewayPolicy {
			oidc,
			jwt_auth,
			authorization,
			ext_authz,
			ext_proc,
			cors,
			transformations,
			basic_auth,
			api_key,
		} = val;
		FilterOrPolicy {
			oidc,
			jwt_auth,
			authorization,
			ext_authz,
			ext_proc,
			cors,
			transformations,
			basic_auth,
			api_key,
			..Default::default()
		}
	}
}

impl LocalGatewayPolicy {
	fn is_empty(&self) -> bool {
		self.oidc.is_none()
			&& self.jwt_auth.is_none()
			&& self.authorization.is_none()
			&& self.ext_authz.is_none()
			&& self.ext_proc.is_none()
			&& self.cors.is_none()
			&& self.transformations.is_none()
			&& self.basic_auth.is_none()
			&& self.api_key.is_none()
	}
}

#[apply(schema_de!)]
#[derive(Default)]
struct LocalUIPolicy {
	/// Handle CORS preflight requests and append configured CORS headers to applicable requests.
	#[serde(default)]
	cors: Option<http::cors::Cors>,
	/// Authenticate browser requests with OIDC authorization code flow.
	#[serde(default)]
	oidc: Option<crate::http::oidc::LocalOidcConfig>,
	/// Authenticate incoming requests with JWT bearer tokens.
	#[serde(default)]
	jwt_auth: Option<crate::http::jwt::LocalJwtConfig>,
	/// Authorization rules for incoming HTTP requests.
	#[serde(default)]
	authorization: Option<Authorization>,
	/// Authorize incoming requests by calling an external authorization service.
	#[serde(default)]
	ext_authz: Option<LocalExtAuthzPolicy>,
	/// Authenticate incoming requests with Basic Auth credentials from an htpasswd user database.
	#[serde(default)]
	basic_auth: Option<crate::http::basicauth::LocalBasicAuth>,
	/// Authenticate incoming requests with API keys.
	#[serde(default)]
	api_key: Option<crate::http::apikey::LocalAPIKeys>,
	/// Handle CSRF protection by validating request origins against configured allowed origins.
	#[serde(default)]
	csrf: Option<http::csrf::Csrf>,
	/// Credentials the UI accepts; at least one must be present. Unauthenticated browsers are sent to
	/// the UI login page. With `oidc`, the gateway's OIDC policy serves the UI login and logout
	/// endpoints.
	#[serde(default)]
	require_authentication: Option<Vec<AuthCredential>>,
}

impl From<LocalUIPolicy> for FilterOrPolicy {
	fn from(val: LocalUIPolicy) -> Self {
		let LocalUIPolicy {
			cors,
			oidc,
			jwt_auth,
			authorization,
			ext_authz,
			basic_auth,
			api_key,
			csrf,
			require_authentication,
		} = val;
		FilterOrPolicy {
			cors,
			oidc,
			jwt_auth,
			authorization,
			require_authentication,
			ext_authz,
			basic_auth,
			api_key,
			csrf,
			..Default::default()
		}
	}
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct SimpleLocalBackendPolicies {
	// Filters. Keep in sync with RouteFilter
	/// Modify request headers before forwarding to this backend.
	#[serde(default)]
	pub request_header_modifier: Option<filters::HeaderModifier>,

	/// Modify request and response data for this backend.
	#[serde(default)]
	pub transformations: Option<crate::http::transformation_cel::Transformation>,

	/// TLS settings used when connecting to this backend.
	#[serde(rename = "backendTLS", default)]
	pub backend_tls: Option<http::backendtls::LocalBackendTLS>,
	/// Authentication credentials sent to this backend.
	#[serde(default, deserialize_with = "de_backend_auth")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<BackendAuthCompat>"))]
	pub backend_auth: Option<LocalBackendAuth>,

	/// HTTP protocol settings for this backend.
	#[serde(default)]
	pub http: Option<backend::HTTP>,
	/// TCP protocol settings for this backend.
	#[serde(default)]
	pub tcp: Option<backend::TCP>,

	/// Tunnel settings used when connecting to this backend.
	#[serde(default)]
	pub backend_tunnel: Option<backend::Tunnel>,
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalBackendPolicies {
	#[serde(flatten)]
	simple: SimpleLocalBackendPolicies,

	/// Modify response headers returned from this backend.
	#[serde(default)]
	pub response_header_modifier: Option<filters::HeaderModifier>,

	/// Return a redirect response instead of forwarding to this backend.
	#[serde(default)]
	pub request_redirect: Option<filters::RequestRedirect>,

	/// Detect unhealthy backend responses and temporarily remove unhealthy endpoints.
	#[serde(default)]
	pub health: Option<health::LocalHealthPolicy>,

	/// Authorize incoming requests by calling an external authorization service after this backend is selected.
	#[serde(default)]
	pub ext_authz: Option<crate::http::ext_authz::ExtAuthz>,
	/// Authorize incoming requests after this backend is selected.
	/// Runs before backend authentication and before backend request modifications,
	/// such as URL rewrites, header modifiers, and transformations.
	#[serde(default)]
	pub authorization: Option<Authorization>,

	/// Authorization rules for MCP requests.
	#[serde(default)]
	pub mcp_authorization: Option<McpAuthorization>,
	/// Remote and in-process CEL policy processors for MCP requests and responses.
	#[serde(default)]
	pub mcp_guardrails: Option<LocalMcpGuardrails>,
	/// Mark this traffic as A2A to enable A2A processing and telemetry.
	#[serde(default)]
	pub a2a: Option<A2aPolicy>,
	/// Route requests through an endpoint picker before forwarding to this backend.
	#[serde(default)]
	pub inference_routing: Option<crate::http::ext_proc::InferenceRouting>,
	/// Apply best-effort session affinity using a request value selected by a CEL expression.
	/// Requests with the same value are consistently load balanced to the same healthy service
	/// endpoint or AI provider, but may be remapped when the available backends change.
	#[serde(default)]
	pub session_affinity: Option<http::sessionaffinity::Policy>,
	/// Mark this as LLM traffic to enable LLM processing.
	#[serde(default)]
	pub ai: Option<llm::Policy>,
}

#[derive(Clone, Copy)]
enum InferenceRoutingScope {
	ServiceRouteBackend,
	NonServiceRouteBackend,
	NamedBackend,
	AIProviderPolicies,
}

fn validate_inference_routing_scope(
	policies: Option<&LocalBackendPolicies>,
	scope: InferenceRoutingScope,
) -> anyhow::Result<()> {
	let Some(policies) = policies else {
		return Ok(());
	};
	if policies.inference_routing.is_some() {
		let name = "inferenceRouting";
		match scope {
			InferenceRoutingScope::ServiceRouteBackend => {},
			InferenceRoutingScope::NonServiceRouteBackend => {
				bail!("{name} is only supported on service route backends")
			},
			InferenceRoutingScope::NamedBackend => {
				bail!("{name} is only supported on service route backends, not named backends")
			},
			InferenceRoutingScope::AIProviderPolicies => {
				bail!("{name} is only supported on service route backends, not AI provider policies")
			},
		}
	}
	Ok(())
}

fn validate_route_backend_policy_scope(
	backend: &LocalBackend,
	policies: Option<&LocalBackendPolicies>,
) -> anyhow::Result<()> {
	let is_service = matches!(backend, LocalBackend::Service { .. });
	validate_inference_routing_scope(
		policies,
		if is_service {
			InferenceRoutingScope::ServiceRouteBackend
		} else {
			InferenceRoutingScope::NonServiceRouteBackend
		},
	)
}

impl LocalBackendPolicies {
	pub async fn translate(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<Vec<BackendTrafficPolicy>> {
		let LocalBackendPolicies {
			simple:
				SimpleLocalBackendPolicies {
					request_header_modifier,
					transformations,
					backend_tls,
					backend_auth,
					http,
					tcp,
					backend_tunnel,
				},
			mcp_authorization,
			mcp_guardrails,
			a2a,
			inference_routing,
			session_affinity,
			ai,
			response_header_modifier,
			request_redirect,
			health,
			ext_authz,
			authorization,
		} = self;
		let mut pols = vec![];
		if let Some(p) = tcp {
			pols.push(BackendTrafficPolicy::TCP(p));
		}
		if let Some(p) = backend_tunnel {
			pols.push(BackendTrafficPolicy::Tunnel(p));
		}
		if let Some(p) = http {
			pols.push(BackendTrafficPolicy::HTTP(p));
		}
		if let Some(p) = request_header_modifier {
			pols.push(BackendTrafficPolicy::RequestHeaderModifier(p));
		}
		if let Some(p) = response_header_modifier {
			pols.push(BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(p)));
		}
		if let Some(p) = request_redirect {
			pols.push(BackendTrafficPolicy::RequestRedirect(p));
		}
		if let Some(p) = transformations {
			pols.push(BackendTrafficPolicy::Transformation(Arc::new(p)));
		}
		if let Some(p) = mcp_authorization {
			pols.push(BackendTrafficPolicy::McpAuthorization(p))
		}
		if let Some(p) = mcp_guardrails {
			for w in p.load_warnings() {
				tracing::warn!("{w}");
			}
			pols.push(BackendTrafficPolicy::McpGuardrails(Arc::new(p)))
		}
		if let Some(p) = a2a {
			pols.push(BackendTrafficPolicy::A2a(p))
		}
		if let Some(p) = inference_routing {
			pols.push(BackendTrafficPolicy::InferenceRouting(p))
		}
		if let Some(p) = session_affinity {
			pols.push(BackendTrafficPolicy::SessionAffinity(p))
		}
		if let Some(p) = backend_tls {
			pols.push(BackendTrafficPolicy::BackendTLS(
				p.try_into(resources).await?,
			))
		}
		if let Some(p) = backend_auth {
			pols.push(BackendTrafficPolicy::BackendAuth(
				p.try_into(resources).await?,
			))
		}
		if let Some(p) = ext_authz {
			p.validate()?;
			pols.push(BackendTrafficPolicy::ExtAuthz(Arc::new(
				p.with_configured_cache_store(),
			)))
		}
		if let Some(p) = authorization {
			pols.push(BackendTrafficPolicy::Authorization(p))
		}
		if let Some(mut p) = ai {
			if let Some(guard) = &p.prompt_guard {
				guard.validate().map_err(anyhow::Error::msg)?;
			}
			p.compile_model_alias_patterns();
			pols.push(BackendTrafficPolicy::AI(Arc::new(p)))
		}
		if let Some(p) = health {
			pols.push(BackendTrafficPolicy::Health(p.try_into().map_err(
				|e: crate::cel::Error| anyhow::anyhow!("health.unhealthyExpression: {}", e),
			)?));
		}
		Ok(pols)
	}
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct LocalTCPBackendPolicies {
	/// TLS settings used when connecting to this backend.
	#[serde(rename = "backendTLS", default)]
	pub backend_tls: Option<http::backendtls::LocalBackendTLS>,
	/// Tunnel settings used when connecting to this backend.
	#[serde(default)]
	pub backend_tunnel: Option<backend::Tunnel>,
}

impl LocalTCPBackendPolicies {
	pub async fn translate(
		self,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<Vec<BackendTrafficPolicy>> {
		let LocalTCPBackendPolicies {
			backend_tls,
			backend_tunnel,
		} = self;
		let mut pols = vec![];
		if let Some(p) = backend_tls {
			pols.push(BackendTrafficPolicy::BackendTLS(
				p.try_into(resources).await?,
			))
		}
		if let Some(p) = backend_tunnel {
			pols.push(BackendTrafficPolicy::Tunnel(p))
		}
		Ok(pols)
	}
}

#[apply(schema_de!)]
#[derive(Default)]
struct LocalFrontendPolicies {
	/// Settings for handling incoming HTTP requests.
	#[serde(default)]
	pub http: Option<frontend::HTTP>,
	/// Settings for handling incoming TLS connections.
	#[serde(default)]
	pub tls: Option<frontend::TLS>,
	/// Settings for handling incoming TCP connections.
	#[serde(default)]
	pub tcp: Option<frontend::TCP>,
	/// CEL authorization for downstream network connections.
	#[serde(default)]
	pub network_authorization: Option<frontend::NetworkAuthorization>,
	/// HTTP external authorization performed once for each downstream network connection.
	#[serde(default)]
	pub network_ext_authz: Option<crate::http::ext_authz::ExtAuthz>,
	/// Validate the originating actor before accepting a CONNECT tunnel.
	#[serde(default)]
	pub substrate_egress_actor_resolution: Option<crate::http::substrate::EgressActorResolution>,
	/// Enable downstream PROXY protocol handling on this gateway or port, including
	/// version matching and whether PROXY headers are required or optional.
	#[serde(default, rename = "proxyProtocol", alias = "proxy")]
	pub proxy_protocol: Option<frontend::Proxy>,
	/// Enable or disable downstream HTTP CONNECT handling.
	#[serde(default)]
	pub connect: Option<frontend::Connect>,
	/// Settings for request access logs.
	#[serde(default, alias = "logging")]
	pub access_log: Option<frontend::LoggingPolicy>,
	/// Settings for exporting request traces.
	#[serde(default)]
	pub tracing: Option<TracingConfig>,
}

fn auth_policy(auth: Vec<AuthCredential>, login_page: Option<::http::Uri>) -> TrafficPolicy {
	TrafficPolicy::RequireAuthentication(RequestPolicy::single(RequireAuthentication {
		accepts: auth,
		login_page,
	}))
}

#[apply(schema_de!)]
#[derive(Default)]
pub struct FilterOrPolicy {
	// Filters. Keep in sync with RouteFilter
	/// Modify request headers before forwarding.
	#[serde(default)]
	request_header_modifier: Option<filters::HeaderModifier>,

	/// Modify response headers before returning to the client.
	#[serde(default)]
	response_header_modifier: Option<filters::HeaderModifier>,

	/// Return a redirect response instead of forwarding the request.
	#[serde(default)]
	request_redirect: Option<filters::RequestRedirect>,

	/// Rewrite the request path or authority before forwarding.
	#[serde(default)]
	url_rewrite: Option<filters::UrlRewrite>,

	/// Send a copy of matching requests to another backend.
	#[serde(default)]
	request_mirror: Option<filters::RequestMirror>,

	/// Return a configured response instead of forwarding the request.
	#[serde(default)]
	direct_response: Option<LocalDirectResponsePolicy>,

	/// Handle CORS preflight requests and append configured CORS headers to applicable requests.
	#[serde(default)]
	cors: Option<http::cors::Cors>,

	// Policy
	/// Authorization rules for MCP requests.
	#[serde(default)]
	mcp_authorization: Option<McpAuthorization>,
	/// Remote and in-process CEL policy processors for MCP requests and responses.
	#[serde(default)]
	mcp_guardrails: Option<LocalMcpGuardrails>,
	/// Authorization rules for incoming HTTP requests.
	#[serde(default)]
	authorization: Option<Authorization>,
	/// Credentials this traffic accepts, as established by authentication policies on the gateway or
	/// route; at least one must be present, or the request is rejected with 401. An empty list allows
	/// unauthenticated requests.
	#[serde(default)]
	require_authentication: Option<Vec<AuthCredential>>,
	/// Authenticate MCP clients.
	#[serde(default)]
	mcp_authentication: Option<LocalMcpAuthentication>,
	/// Mark this traffic as A2A to enable A2A processing and telemetry.
	#[serde(default)]
	a2a: Option<A2aPolicy>,
	/// Mark this as LLM traffic to enable LLM processing.
	#[serde(default)]
	ai: Option<llm::Policy>,
	/// TLS settings used when connecting to the backend.
	#[serde(rename = "backendTLS", default)]
	backend_tls: Option<http::backendtls::LocalBackendTLS>,
	/// Tunnel settings used when connecting to the backend.
	#[serde(rename = "backendTunnel", default)]
	backend_tunnel: Option<backend::Tunnel>,
	/// Authentication credentials sent to the backend.
	#[serde(default, deserialize_with = "de_backend_auth")]
	#[cfg_attr(feature = "schema", schemars(with = "Option<BackendAuthCompat>"))]
	backend_auth: Option<LocalBackendAuth>,
	/// Local rate limits for incoming requests. Each gateway instance enforces its own limit. For a shared limit across instances, configure a remote rate limit service.
	#[serde(default)]
	local_rate_limit: Option<LocalRateLimitPolicy>,
	/// Limits on in-flight requests, counted per key on this proxy instance.
	#[serde(default)]
	concurrency_limit: Option<LocalConcurrencyLimitPolicy>,
	/// Remote rate limit checks for incoming requests.
	#[serde(default)]
	remote_rate_limit: Option<LocalRemoteRateLimitPolicy>,
	/// Authenticate incoming requests with JWT bearer tokens.
	#[serde(default)]
	jwt_auth: Option<crate::http::jwt::LocalJwtConfig>,
	/// Authenticate browser requests with OIDC authorization code flow.
	#[serde(default)]
	oidc: Option<crate::http::oidc::LocalOidcConfig>,
	/// Authenticate incoming requests with Basic Auth credentials from an htpasswd user database.
	#[serde(default)]
	basic_auth: Option<crate::http::basicauth::LocalBasicAuth>,
	/// Authenticate incoming requests with API keys.
	#[serde(default)]
	api_key: Option<crate::http::apikey::LocalAPIKeys>,
	/// Authorize incoming requests by calling an external authorization service.
	#[serde(default)]
	ext_authz: Option<LocalExtAuthzPolicy>,
	/// Send request and response data to an external processing service.
	#[serde(default)]
	ext_proc: Option<LocalExtProcPolicy>,
	/// Resolve Substrate actor hostnames for dynamic route backends on ingress.
	#[serde(default)]
	substrate_ingress: Option<crate::http::substrate::SubstrateIngress>,
	/// Enforce the CONNECT-pinned effective Substrate egress policy.
	#[serde(default)]
	substrate_egress: Option<crate::http::substrate::SubstrateEgress>,
	/// Modify request and response headers, bodies, or metadata.
	#[serde(default)]
	#[cfg_attr(
		feature = "schema",
		schemars(with = "Option<LocalTransformationPolicy>")
	)]
	transformations: Option<LocalTransformationPolicy>,

	/// Handle CSRF protection by validating request origins against configured allowed origins.
	#[serde(default)]
	csrf: Option<http::csrf::Csrf>,

	// TrafficPolicy
	/// Buffer request and response bodies.
	#[serde(default)]
	buffer: Option<http::buffer::Buffer>,
	/// Compress responses and decompress request bodies.
	#[serde(default)]
	compression: Option<http::compression::Compression>,
	/// Set request timeout limits.
	#[serde(default)]
	timeout: Option<timeout::Policy>,
	/// Retry matching failed upstream requests.
	#[serde(default)]
	retry: Option<retry::Policy>,
	/// Inject artificial latency before forwarding requests.
	#[serde(default)]
	delay: Option<crate::http::delay::Policy>,
}

#[apply(schema_de!)]
struct TCPFilterOrPolicy {
	/// TLS configuration for connections to the TCP route's backend.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[serde(rename = "backendTLS")]
	backend_tls: Option<LocalBackendTLS>,
}

async fn convert(
	resources: &crate::resource_manager::ResourceFetcher,
	gateway: ListenerTarget,
	config: &crate::Config,
	mut i: LocalConfig,
) -> anyhow::Result<NormalizedLocalConfig> {
	let client_setup = i.ui.as_mut().and_then(|ui| ui.client_setup.take());
	if let Some(setup) = &client_setup {
		setup.validate()?;
	}
	apply_implicit_default_gateway(&mut i);
	apply_ui_gateway_login(&mut i)?;
	validate_local_listener_ports(&i)?;
	let LocalConfig {
		config: local_runtime_config,
		mut frontend_policies,
		binds,
		policies,
		workloads,
		services,
		backends,
		route_groups,
		gateways,
		routes,
		tcp_routes,
		llm,
		mcp,
		ui,
		api_keys,
	} = i;
	let global_api_keys =
		http::apikey::CompiledAPIKeys::compile(api_keys, None).context("invalid global apiKeys")?;
	config
		.budget_policy
		.register(&global_api_keys.users, config.database.is_some())?;
	let ctx = ConversionContext {
		config,
		global_api_keys: &global_api_keys,
	};
	let model_catalog = local_runtime_config
		.as_ref()
		.as_ref()
		.and_then(|config| config.get("modelCatalog"))
		.cloned()
		.map(serde_json::from_value)
		.transpose()?;
	let raw_attributes = local_runtime_config
		.as_ref()
		.as_ref()
		.and_then(|config| config.get("standardAttributes"))
		.filter(|value| !value.is_null())
		.cloned()
		.map(serde_json::from_value::<crate::RawStandardAttributes>)
		.transpose()?;
	let standard_attributes = Arc::new(
		crate::config::standard_attributes(raw_attributes.as_ref())
			.context("invalid config.standardAttributes")?,
	);
	let session_attribute = crate::config::session_attribute(raw_attributes.as_ref())
		.context("invalid config.standardAttributes.session")?;
	merge_deprecated_frontend_policies(config, &mut frontend_policies)?;
	let mut all_policies = vec![];
	let mut all_backends = vec![];
	let mut all_binds = vec![];
	let mut all_listener_routes = vec![];
	let mut all_listener_tcp_routes = vec![];
	let mut all_listener_udp_routes = vec![];
	let has_binds = !binds.is_empty();
	let has_traffic = has_binds || gateways.is_some() || routes.is_some() || tcp_routes.is_some();
	let mut gateway_refs = Box::pin(convert_gateways(
		resources,
		ctx,
		gateway.clone(),
		gateways.unwrap_or_default(),
		&mut all_binds,
		&mut all_listener_routes,
		&mut all_listener_tcp_routes,
		&mut all_policies,
	))
	.await?;
	let mut runtime_config = RuntimeConfigInfo::from_converted(
		has_binds,
		has_traffic,
		config.database.is_some(),
		llm.as_ref(),
		mcp.as_ref(),
		ui.as_ref(),
		&gateway_refs,
	);
	runtime_config.client_setup = client_setup;
	for b in binds {
		let (bind_name, bind_port) = b.key_and_port()?;
		let is_udp = b.is_udp();
		let mut ls = ListenerSet::default();
		for (idx, l) in b.listeners.into_iter().enumerate() {
			let reference = l.name.name.clone();
			let (l, routes, tcp_routes, udp_routes, pol, backends) = Box::pin(convert_listener(
				resources,
				ctx,
				idx,
				l,
				bind_name.clone(),
				gateway.clone(),
			))
			.await?;
			// A named listener can be referenced by `gateways`, like a gateway.
			if let Some(reference) = reference {
				let gateway_ref = LocalGatewayReference {
					listener: l.key.clone(),
					kind: gateway_listener_route_kind(&l.protocol),
					port: bind_port,
					tls: matches!(l.protocol, ListenerProtocol::HTTPS(_)),
				};
				if gateway_refs
					.insert(reference.clone(), vec![gateway_ref])
					.is_some()
				{
					bail!("listener name {reference} is also the name of a gateway or of another listener");
				}
			}
			all_listener_routes.push((l.key.clone(), routes));
			all_listener_tcp_routes.push((l.key.clone(), tcp_routes));
			if !udp_routes.is_empty() {
				all_listener_udp_routes.push((l.key.clone(), udp_routes));
			}
			all_policies.extend_from_slice(&pol);
			all_backends.extend_from_slice(&backends);
			if ls.contains(&l.key) {
				bail!("duplicate listener name '{}'", l.name.listener_name);
			}
			ls.insert(l)
		}
		if is_udp
			&& (!matches!(b.protocol, None | Some(LocalBindProtocol::UDP))
				|| ls.iter().count() != 1
				|| !ls
					.iter()
					.all(|l| matches!(l.protocol, ListenerProtocol::UDP)))
		{
			bail!("{bind_name}: a UDP bind must have exactly one listener, with protocol UDP");
		}
		let b = BindSnapshot {
			bind: Arc::new(Bind {
				key: bind_name,
				address: SocketAddr::new(default_bind_ip(config), bind_port),
				protocol: b
					.protocol
					.map(BindProtocol::from)
					.unwrap_or_else(|| detect_bind_protocol(&ls)),
				tunnel_protocol: b.tunnel_protocol,
				mode: b.mode,
			}),
			listeners: Arc::new(ls),
		};
		all_binds.push(b)
	}

	for p in policies {
		p.target.validate()?;
		let policy_key = p.name.to_string();
		let backend_target = matches!(p.target, PolicyTarget::Backend(_));
		let res = split_policies_for_target(
			resources,
			p.policy,
			ctx.as_policy_context(&policy_key),
			backend_target,
		)
		.await?;
		if (res.route_policies.len() + res.backend_policies.len()) != 1 {
			bail!("'policies' must contain exactly 1 policy");
		}
		let tp = if let Some(route_policy) = res.route_policies.into_iter().next() {
			PolicyType::from((route_policy, p.phase))
		} else {
			res.backend_policies.into_iter().next().unwrap().into()
		};
		let tgt_policy = TargetedPolicy {
			name: Some(TypedResourceName {
				kind: strng::literal!("Local"),
				name: p.name.name.clone(),
				namespace: p.name.namespace.clone(),
			}),
			key: p.name.to_string().into(),
			target: p.target,
			creation_timestamp: 0,
			inheritance: Default::default(),
			policy: tp,
		};
		all_policies.push(tgt_policy);
	}

	for b in backends {
		validate_inference_routing_scope(b.policies.as_ref(), InferenceRoutingScope::NamedBackend)?;
		let policies = b.policies.map(|p| async { p.translate(resources).await });
		let policies = match policies {
			Some(policies) => policies.await?,
			None => Vec::new(),
		};
		let name = local_name(b.name);
		let lb: LocalBackend = b.spec.into();
		let mut bws = lb
			.as_backends(name.clone(), resources, config.mcp.session_ttl)
			.await?;

		// as_backends may expand a single LocalBackend into multiple Backends (e.g. MCP)
		// attach the policies to the "main" one
		// do not use `Backend::name` as it may create a computed name, not based
		if let Some(primary_bw) = bws.iter_mut().find(|bw| match &bw.backend {
			Backend::Opaque(n, _)
			| Backend::MCP(n, _)
			| Backend::AI(n, _)
			| Backend::LLMRouter(n, _)
			| Backend::Aws(n, _)
			| Backend::Dynamic(n, _)
			| Backend::Internal(n, _) => n == &name,
			Backend::Service(_, _) | Backend::Invalid => false,
		}) {
			primary_bw.inline_policies.extend_from_slice(&policies);
		} else {
			anyhow::bail!("as_backends did not return a backend with the expected name: {name}");
		}

		all_backends.extend(bws);
	}

	for route in routes.unwrap_or_default() {
		if route.gateways.is_empty() {
			bail!(
				"routes.{} must set gateways",
				route.route.name.name.as_deref().unwrap_or("<unnamed>")
			);
		}
		let listeners =
			resolve_gateway_references(&gateway_refs, &route.gateways, GatewayRouteKind::Http)?;
		for listener_key in listeners {
			let idx = listener_route_count(&all_listener_routes, &listener_key);
			let (route, backends) = Box::pin(convert_route(
				resources,
				ctx,
				route.route.clone(),
				idx,
				listener_key.clone(),
			))
			.await?;
			push_listener_routes(&mut all_listener_routes, listener_key, vec![route]);
			all_backends.extend_from_slice(&backends);
		}
	}

	for route in tcp_routes.unwrap_or_default() {
		if route.gateways.is_empty() {
			bail!(
				"tcpRoutes.{} must set gateways",
				route.route.name.name.as_deref().unwrap_or("<unnamed>")
			);
		}
		let listeners =
			resolve_gateway_references(&gateway_refs, &route.gateways, GatewayRouteKind::Tcp)?;
		for listener_key in listeners {
			let idx = listener_tcp_route_count(&all_listener_tcp_routes, &listener_key);
			let (route, policies, backends) = Box::pin(convert_tcp_route(
				route.route.clone(),
				idx,
				listener_key.clone(),
				resources,
			))
			.await?;
			push_listener_tcp_routes(&mut all_listener_tcp_routes, listener_key, vec![route]);
			all_policies.extend_from_slice(&policies);
			all_backends.extend_from_slice(&backends);
		}
	}

	// Built-in paths on the same listeners as the MCP endpoints, which an endpoint must not overlap.
	let mut mcp_reserved_paths = vec![
		(strng::literal!("/.well-known"), "built-in"),
		(strng::literal!("/sse"), "built-in"),
	];
	if let Some(mcp) = &mcp
		&& !mcp.endpoints.is_empty()
	{
		let mcp_listeners =
			resolve_gateway_references(&gateway_refs, &mcp.gateways, GatewayRouteKind::Http)?;
		let shares_listener = |gateways: &[Strng]| -> anyhow::Result<bool> {
			Ok(
				resolve_gateway_references(&gateway_refs, gateways, GatewayRouteKind::Http)?
					.iter()
					.any(|listener| mcp_listeners.contains(listener)),
			)
		};
		if let Some(llm) = &llm
			&& !llm.gateways.is_empty()
			&& !llm.path_prefix.trim_end_matches('/').is_empty()
			&& shares_listener(&llm.gateways)?
		{
			mcp_reserved_paths.push((strng::new(llm.path_prefix.trim_end_matches('/')), "LLM"));
		}
		if let Some(ui) = &ui
			&& shares_listener(&ui.gateways)?
		{
			for m in ui_matches(None) {
				if let PathMatch::PathPrefix(path) = m.path {
					mcp_reserved_paths.push((path, "UI"));
				}
			}
		}
	}

	if let Some(llm_config) = llm {
		if llm_config.gateways.is_empty() {
			let (llm_bind, llm_routes, llm_policies, llm_backends) = Box::pin(convert_llm_config(
				resources,
				ctx,
				gateway.clone(),
				llm_config,
				false,
			))
			.await?;
			all_listener_routes.push((strng::new(llm::LOCAL_LISTENER_NAME), llm_routes));
			all_listener_tcp_routes.push((strng::new(llm::LOCAL_LISTENER_NAME), Vec::new()));
			all_binds.push(llm_bind);
			all_policies.extend_from_slice(&llm_policies);
			all_backends.extend_from_slice(&llm_backends);
		} else {
			Box::pin(convert_attached_llm(
				resources,
				ctx,
				gateway.clone(),
				llm_config,
				&gateway_refs,
				&mut all_listener_routes,
				&mut all_policies,
				&mut all_backends,
			))
			.await?;
		}
	}
	if let Some(mcp_config) = mcp {
		if mcp_config.gateways.is_empty() {
			let (mcp_bind, mcp_routes, mcp_policies, mcp_backends) = Box::pin(convert_mcp_config(
				resources,
				ctx,
				gateway.clone(),
				mcp_config,
				false,
			))
			.await?;
			all_listener_routes.push((strng::new("mcp"), mcp_routes));
			all_listener_tcp_routes.push((strng::new("mcp"), Vec::new()));
			all_binds.push(mcp_bind);
			all_policies.extend_from_slice(&mcp_policies);
			all_backends.extend_from_slice(&mcp_backends);
		} else {
			let mcp_backends = Box::pin(convert_attached_mcp(
				resources,
				ctx,
				gateway.clone(),
				mcp_config,
				&gateway_refs,
				&mcp_reserved_paths,
				&mut all_listener_routes,
			))
			.await?;
			all_backends.extend(mcp_backends);
		}
	}
	if let Some(ui_config) = ui {
		Box::pin(convert_attached_ui(
			resources,
			ctx,
			ui_config,
			&gateway_refs,
			&mut all_listener_routes,
			&mut all_backends,
		))
		.await?;
	}

	// Convert route groups
	let mut all_route_groups = vec![];
	for rg in route_groups {
		let rg_key = rg.name.clone();
		let mut routes = vec![];
		for (idx, lr) in rg.routes.into_iter().enumerate() {
			let route_group_listener_key: ListenerKey = strng::format!("routegroup/{rg_key}");
			let (route, backends) = Box::pin(convert_route(
				resources,
				ctx,
				lr,
				idx,
				route_group_listener_key,
			))
			.await?;
			all_backends.extend_from_slice(&backends);
			routes.push(route);
		}
		all_route_groups.push((rg_key, routes));
	}

	let mut listener_names = HashSet::new();
	for l in all_binds.iter().flat_map(|b| b.listeners.iter()) {
		if !listener_names.insert(&l.name) {
			bail!("duplicate listener name '{}'", l.name.listener_name);
		}
	}

	// Add frontend policies targeted to this listener
	all_policies
		.extend_from_slice(&split_frontend_policies("frontend", gateway, frontend_policies).await?);
	if let Some(setup) = &mut runtime_config.client_setup {
		let targeted = all_policies.iter().filter_map(|p| match &p.policy {
			PolicyType::Traffic(t) => Some(&t.policy),
			_ => None,
		});
		let inline = all_listener_routes
			.iter()
			.flat_map(|(_, routes)| routes)
			.flat_map(|route| &route.inline_policies);
		setup.fill_oidc_endpoints(targeted.chain(inline));
	}
	let normalized = NormalizedLocalConfig {
		runtime_config,
		standard_attributes,
		session_attribute,
		budget_registration: Default::default(),
		model_catalog,
		binds: all_binds,
		listener_routes: all_listener_routes,
		listener_tcp_routes: all_listener_tcp_routes,
		listener_udp_routes: all_listener_udp_routes,
		policies: all_policies,
		backends: all_backends.into_iter().collect(),
		route_groups: all_route_groups,
		workloads,
		services,
	};
	Ok(normalized)
}

/// When the UI accepts the gateway's OIDC session, that gateway's OIDC policy serves the UI login
/// and logout endpoints.
fn apply_ui_gateway_login(config: &mut LocalConfig) -> anyhow::Result<()> {
	let Some(ui) = &config.ui else {
		return Ok(());
	};
	let accepts = ui
		.policies
		.as_ref()
		.and_then(|p| p.require_authentication.as_deref())
		.unwrap_or_default();
	// Without oidc the UI has no login page, and requests without credentials get a 401.
	if !accepts.contains(&AuthCredential::Oidc) {
		return Ok(());
	}
	if ui.base_path.is_some() {
		bail!("ui.basePath is not supported with ui.policies.requireAuthentication: [oidc]");
	}
	let configure = |reference: &str, policies: &mut LocalGatewayPolicy| -> anyhow::Result<()> {
		let Some(oidc) = policies.oidc.as_mut() else {
			bail!(
				"ui.policies.requireAuthentication includes oidc, but gateways.{reference} has no oidc policy"
			);
		};
		if oidc.login.is_some() || oidc.logout.is_some() {
			bail!(
				"gateways.{reference}.oidc.login and logout are managed by the built-in UI and must be omitted"
			);
		}
		oidc.login = Some(crate::http::oidc::OidcLogin {
			path: "/api/auth/login".into(),
			redirect: Some("/ui/login".into()),
		});
		oidc.logout = Some(crate::http::oidc::OidcLogout {
			path: "/api/auth/logout".into(),
			redirect: Some("/ui/login".into()),
		});
		Ok(())
	};
	for (name, gateway) in config.gateways.iter_mut().flatten() {
		let whole_gateway = ui.gateways.contains(name);
		if gateway.listeners.is_empty() {
			if whole_gateway {
				configure(name, &mut gateway.policies)?;
			}
			continue;
		}
		for (idx, listener) in gateway.listeners.iter_mut().enumerate() {
			let reference = listener.reference(name, idx);
			if !whole_gateway && !ui.gateways.contains(&reference) {
				continue;
			}
			let protocol = effective_gateway_protocol(listener.protocol, listener.tls.is_some())?;
			if gateway_route_kind(protocol) == GatewayRouteKind::Http {
				configure(&reference, &mut listener.policies)?;
			}
		}
	}
	Ok(())
}

fn apply_implicit_default_gateway(config: &mut LocalConfig) {
	let default_gateway = strng::literal!("default");
	let Some(gateway) = config
		.gateways
		.as_ref()
		.and_then(|g| g.get(&default_gateway))
	else {
		return;
	};
	let default_has_http = gateway_config_has_route_kind(gateway, GatewayRouteKind::Http);
	let default_has_tcp = gateway_config_has_route_kind(gateway, GatewayRouteKind::Tcp);

	for route in config.routes.iter_mut().flatten() {
		if default_has_http && route.gateways.is_empty() {
			route.gateways.push(default_gateway.clone());
		}
	}
	for route in config.tcp_routes.iter_mut().flatten() {
		if default_has_tcp && route.gateways.is_empty() {
			route.gateways.push(default_gateway.clone());
		}
	}

	if let Some(ui) = &mut config.ui
		&& default_has_http
		&& ui.gateways.is_empty()
	{
		ui.gateways.push(default_gateway.clone());
	}

	if let Some(llm) = &mut config.llm
		&& default_has_http
		&& llm.gateways.is_empty()
		&& llm.port.is_none()
		&& llm.tls.is_none()
	{
		llm.gateways.push(default_gateway.clone());
	}

	if let Some(mcp) = &mut config.mcp
		&& default_has_http
		&& mcp.gateways.is_empty()
		&& mcp.port.is_none()
	{
		mcp.gateways.push(default_gateway);
	}
}

fn gateway_config_has_route_kind(gateway: &LocalGateway, kind: GatewayRouteKind) -> bool {
	if gateway.listeners.is_empty() {
		return effective_gateway_protocol(gateway.protocol, gateway.tls.is_some())
			.map(|protocol| gateway_route_kind(protocol) == kind)
			.unwrap_or(false);
	}
	gateway.listeners.iter().any(|listener| {
		effective_gateway_protocol(listener.protocol, listener.tls.is_some())
			.map(|protocol| gateway_route_kind(protocol) == kind)
			.unwrap_or(false)
	})
}

fn validate_local_listener_ports(config: &LocalConfig) -> anyhow::Result<()> {
	let mut ports = HashMap::new();

	let mut insert_local_listener_port = |port: u16, label: String| {
		if let Some(existing) = ports.insert(port, label.clone()) {
			bail!(
				"port {port} is configured by both {existing} and {label}; binds, llm, and mcp must use unique ports"
			);
		}
		Ok(())
	};
	let mut udp_ports = HashMap::new();
	let mut wildcard_binds = Vec::new();
	for (idx, bind) in config.binds.iter().enumerate() {
		if bind.is_udp() {
			if let Some(port) = bind.port
				&& let Some(existing) = udp_ports.insert(port, idx)
			{
				bail!("port {port} is configured by both binds[{existing}] and binds[{idx}] as UDP");
			}
			continue;
		}
		// An internal bind whose effective port is 0 (port omitted or explicitly `0`) is the
		// wildcard fallback, which opens no socket (so there is no port to deconflict). There can be
		// at most one, since lookups would otherwise resolve the wildcard ambiguously. Everything
		// else with a numeric port participates in uniqueness checks.
		if bind.mode == BindMode::Internal && bind.port.unwrap_or(0) == 0 {
			wildcard_binds.push(idx);
		} else if let Some(port) = bind.port {
			insert_local_listener_port(port, format!("binds[{idx}]"))?;
		}
	}
	let mut gateway_ports = HashMap::<u16, String>::new();
	for (gateway_name, gateway_config) in config.gateways.iter().flatten() {
		let Some(port) = gateway_config.port else {
			bail!("gateways.{gateway_name}.port is required");
		};
		let label = format!("gateways.{gateway_name}");
		if let Some(existing) = gateway_ports.insert(port, label.clone()) {
			bail!(
				"port {port} is configured by both {existing} and {label}; binds, llm, and mcp must use unique ports"
			);
		}
		if !gateway_config.listeners.is_empty()
			&& (gateway_config.protocol.is_some()
				|| gateway_config.tls.is_some()
				|| !gateway_config.policies.is_empty())
		{
			bail!(
				"gateways.{gateway_name} cannot set protocol, tls, or policy fields when listeners are configured"
			);
		}
		if !gateway_config.listeners.is_empty() {
			let mut listener_tls = None;
			let mut listener_kind = None;
			for (idx, listener) in gateway_config.listeners.iter().enumerate() {
				let protocol = effective_gateway_protocol(listener.protocol, listener.tls.is_some())
					.with_context(|| format!("gateways.{gateway_name}.listeners[{idx}]"))?;
				let kind = gateway_route_kind(protocol);
				let tls = matches!(
					protocol,
					LocalGatewayProtocol::HTTPS | LocalGatewayProtocol::TLS
				);
				if let Some(existing_kind) = listener_kind
					&& existing_kind != kind
					&& !tls
				{
					bail!("gateway listeners on port {port} cannot mix HTTP and TCP protocols");
				}
				listener_kind = Some(kind);
				if let Some(existing_tls) = listener_tls
					&& existing_tls != tls
				{
					bail!("gateway listeners on port {port} cannot mix TLS and plaintext");
				}
				listener_tls = Some(tls);
			}
		} else {
			effective_gateway_protocol(gateway_config.protocol, gateway_config.tls.is_some())
				.with_context(|| format!("gateways.{gateway_name}"))?;
		}
	}
	for (port, label) in gateway_ports {
		insert_local_listener_port(port, label)?;
	}
	if let Some(llm) = &config.llm
		&& !llm.gateways.is_empty()
		&& (llm.port.is_some() || llm.tls.is_some())
	{
		bail!("llm.gateways cannot be used with llm.port or llm.tls");
	}
	if let Some(mcp) = &config.mcp
		&& !mcp.gateways.is_empty()
		&& mcp.port.is_some()
	{
		bail!("mcp.gateways cannot be used with mcp.port");
	}
	if let Some(mcp) = &config.mcp
		&& mcp.gateways.is_empty()
		&& !mcp.endpoints.is_empty()
	{
		bail!("mcp.endpoints requires mcp.gateways");
	}
	if let Some(ui) = &config.ui
		&& ui.gateways.is_empty()
	{
		bail!("ui.gateways must be set");
	}
	if wildcard_binds.len() > 1 {
		bail!(
			"at most one wildcard bind (an internal bind without a numeric port) is allowed, but found {}: binds{:?}",
			wildcard_binds.len(),
			wildcard_binds
		);
	}
	if let (Some(llm), Some(mcp)) = (&config.llm, &config.mcp)
		&& llm.gateways.is_empty()
		&& mcp.gateways.is_empty()
		&& llm.port.unwrap_or(DEFAULT_LLM_PORT) == mcp.port.unwrap_or(DEFAULT_MCP_PORT)
	{
		let port = llm.port.unwrap_or(DEFAULT_LLM_PORT);
		bail!(
			"top-level llm and mcp cannot use the same port {port}; attach both to the same gateway instead"
		);
	}
	if let Some(llm) = &config.llm
		&& llm.gateways.is_empty()
	{
		insert_local_listener_port(
			llm.port.unwrap_or(DEFAULT_LLM_PORT),
			if llm.port.is_some() {
				"llm".to_string()
			} else {
				"llm (default)".to_string()
			},
		)?;
	}
	if let Some(mcp) = &config.mcp
		&& mcp.gateways.is_empty()
	{
		insert_local_listener_port(
			mcp.port.unwrap_or(DEFAULT_MCP_PORT),
			if mcp.port.is_some() {
				"mcp".to_string()
			} else {
				"mcp (default)".to_string()
			},
		)?;
	}
	Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GatewayRouteKind {
	Http,
	Tcp,
}

impl GatewayRouteKind {
	fn label(self) -> &'static str {
		match self {
			Self::Http => "HTTP",
			Self::Tcp => "TCP",
		}
	}
}

#[derive(Clone)]
struct LocalGatewayReference {
	listener: ListenerKey,
	kind: GatewayRouteKind,
	port: u16,
	tls: bool,
}

type LocalGatewayReferences = HashMap<Strng, Vec<LocalGatewayReference>>;

#[allow(clippy::too_many_arguments)]
async fn convert_gateways(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	gateways: IndexMap<Strng, LocalGateway>,
	all_binds: &mut Vec<BindSnapshot>,
	all_listener_routes: &mut Vec<(ListenerKey, Vec<Route>)>,
	all_listener_tcp_routes: &mut Vec<(ListenerKey, Vec<TCPRoute>)>,
	all_policies: &mut Vec<TargetedPolicy>,
) -> anyhow::Result<LocalGatewayReferences> {
	let mut refs = LocalGatewayReferences::new();
	for (gateway_name, mut gateway_config) in gateways {
		let port = gateway_config
			.port
			.with_context(|| format!("gateways.{gateway_name}.port is required"))?;
		if let Some(frontend_policies) = gateway_config.frontend_policies.take() {
			let port_target = ListenerTarget {
				port: Some(port),
				..gateway.clone()
			};
			let key_prefix = format!("frontend/gateways/{gateway_name}");
			all_policies
				.extend(split_frontend_policies(&key_prefix, port_target, frontend_policies).await?);
		}
		let mut listeners = ListenerSet::default();
		if gateway_config.listeners.is_empty() {
			let listener = LocalGatewayListener {
				name: Some(gateway_name.clone()),
				hostname: None,
				protocol: gateway_config.protocol,
				tls: gateway_config.tls,
				policies: gateway_config.policies,
			};
			let (listener, policies) = Box::pin(convert_gateway_listener(
				resources,
				ctx,
				gateway.clone(),
				gateway_name.clone(),
				listener,
			))
			.await?;
			refs.insert(
				gateway_name,
				vec![LocalGatewayReference {
					listener: listener.key.clone(),
					kind: gateway_listener_route_kind(&listener.protocol),
					port,
					tls: matches!(listener.protocol, ListenerProtocol::HTTPS(_)),
				}],
			);
			all_listener_routes.push((listener.key.clone(), Vec::new()));
			all_listener_tcp_routes.push((listener.key.clone(), Vec::new()));
			all_policies.extend(policies);
			listeners.insert(listener);
		} else {
			let mut listener_keys = Vec::new();
			for (idx, listener_config) in gateway_config.listeners.into_iter().enumerate() {
				let reference = listener_config.reference(&gateway_name, idx);
				let (listener, policies) = Box::pin(convert_gateway_listener(
					resources,
					ctx,
					gateway.clone(),
					reference.clone(),
					listener_config,
				))
				.await?;
				let gateway_ref = LocalGatewayReference {
					listener: listener.key.clone(),
					kind: gateway_listener_route_kind(&listener.protocol),
					port,
					tls: matches!(listener.protocol, ListenerProtocol::HTTPS(_)),
				};
				refs.insert(reference, vec![gateway_ref.clone()]);
				listener_keys.push(gateway_ref);
				all_listener_routes.push((listener.key.clone(), Vec::new()));
				all_listener_tcp_routes.push((listener.key.clone(), Vec::new()));
				all_policies.extend(policies);
				if listeners.contains(&listener.key) {
					bail!("duplicate listener name '{}'", listener.name.listener_name);
				}
				listeners.insert(listener);
			}
			refs.insert(gateway_name, listener_keys);
		}
		let address = gateway_config
			.bind_address
			.unwrap_or_else(|| default_bind_ip(ctx.config));
		all_binds.push(BindSnapshot {
			bind: Arc::new(Bind {
				key: strng::format!("bind/{port}"),
				address: SocketAddr::new(address, port),
				protocol: detect_bind_protocol(&listeners),
				tunnel_protocol: TunnelProtocol::Direct,
				mode: BindMode::Standard,
			}),
			listeners: Arc::new(listeners),
		});
	}
	Ok(refs)
}

async fn convert_gateway_listener(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	reference: Strng,
	listener: LocalGatewayListener,
) -> anyhow::Result<(Listener, Vec<TargetedPolicy>)> {
	let LocalGatewayListener {
		name: _,
		hostname,
		protocol,
		tls,
		policies,
	} = listener;
	let protocol = match effective_gateway_protocol(protocol, tls.is_some())? {
		LocalGatewayProtocol::HTTP => ListenerProtocol::HTTP,
		LocalGatewayProtocol::HTTPS => ListenerProtocol::HTTPS(
			tls
				.ok_or(anyhow!("HTTPS gateway listener requires 'tls'"))?
				.into_server_tls_config_with_resources(ctx.config.dynamic_ca_cert_cache.clone(), resources)
				.await?,
		),
		LocalGatewayProtocol::TCP => ListenerProtocol::TCP,
		LocalGatewayProtocol::TLS => ListenerProtocol::TLS(match tls {
			Some(tls) => Some(
				tls
					.into_server_tls_config_with_resources(
						ctx.config.dynamic_ca_cert_cache.clone(),
						resources,
					)
					.await?,
			),
			None => None,
		}),
	};
	let name = ListenerName {
		gateway_name: gateway.gateway_name.clone(),
		gateway_namespace: gateway.gateway_namespace.clone(),
		listener_name: reference.clone(),
		listener_set: None,
	};
	let key: ListenerKey = strng::format!("gateway/{reference}");
	let listener = Listener {
		key: key.clone(),
		name: name.clone(),
		hostname: hostname.unwrap_or_else(|| strng::new("*")),
		protocol,
		..Default::default()
	};
	let mut all_policies = Vec::new();
	if !policies.is_empty() {
		let policy_context = strng::format!("gateway/{reference}");
		let pols = split_policies(
			resources,
			policies.into(),
			ctx.as_policy_context(policy_context),
		)
		.await?;
		let target = PolicyTarget::Gateway(name.into());
		for (idx, pol) in pols.route_policies.into_iter().enumerate() {
			all_policies.push(TargetedPolicy {
				key: strng::format!("gateway/{reference}/{idx}"),
				name: None,
				target: target.clone(),
				creation_timestamp: 0,
				inheritance: Default::default(),
				policy: (pol, PolicyPhase::Gateway).into(),
			});
		}
	}
	Ok((listener, all_policies))
}

fn effective_gateway_protocol(
	protocol: Option<LocalGatewayProtocol>,
	tls: bool,
) -> anyhow::Result<LocalGatewayProtocol> {
	let protocol = protocol.unwrap_or(if tls {
		LocalGatewayProtocol::HTTPS
	} else {
		LocalGatewayProtocol::HTTP
	});
	match protocol {
		LocalGatewayProtocol::HTTP if tls => bail!("protocol HTTP cannot set tls"),
		LocalGatewayProtocol::HTTPS if !tls => bail!("protocol HTTPS requires tls"),
		LocalGatewayProtocol::TCP if tls => bail!("protocol TCP cannot set tls"),
		_ => Ok(protocol),
	}
}

fn gateway_route_kind(protocol: LocalGatewayProtocol) -> GatewayRouteKind {
	match protocol {
		LocalGatewayProtocol::HTTP | LocalGatewayProtocol::HTTPS => GatewayRouteKind::Http,
		LocalGatewayProtocol::TCP | LocalGatewayProtocol::TLS => GatewayRouteKind::Tcp,
	}
}

fn gateway_listener_route_kind(protocol: &ListenerProtocol) -> GatewayRouteKind {
	match protocol {
		ListenerProtocol::HTTP | ListenerProtocol::HTTPS(_) => GatewayRouteKind::Http,
		ListenerProtocol::TCP | ListenerProtocol::TLS(_) | ListenerProtocol::UDP => {
			GatewayRouteKind::Tcp
		},
		ListenerProtocol::HBONE => GatewayRouteKind::Tcp,
	}
}

fn resolve_gateway_references(
	gateway_refs: &LocalGatewayReferences,
	references: &[Strng],
	route_kind: GatewayRouteKind,
) -> anyhow::Result<Vec<ListenerKey>> {
	let mut listeners = Vec::new();
	for reference in references {
		let Some(resolved) = gateway_refs.get(reference) else {
			bail!("unknown gateway reference {reference}");
		};
		let mut matched = false;
		for resolved in resolved {
			if resolved.kind != route_kind {
				continue;
			}
			matched = true;
			let listener = &resolved.listener;
			if !listeners.contains(listener) {
				listeners.push(listener.clone());
			}
		}
		if !matched {
			bail!(
				"gateway reference {reference} has no {} listeners",
				route_kind.label()
			);
		}
	}
	Ok(listeners)
}

fn listener_route_count(
	all_listener_routes: &[(ListenerKey, Vec<Route>)],
	listener_key: &ListenerKey,
) -> usize {
	all_listener_routes
		.iter()
		.find(|(key, _)| key == listener_key)
		.map(|(_, routes)| routes.len())
		.unwrap_or_default()
}

fn listener_tcp_route_count(
	all_listener_tcp_routes: &[(ListenerKey, Vec<TCPRoute>)],
	listener_key: &ListenerKey,
) -> usize {
	all_listener_tcp_routes
		.iter()
		.find(|(key, _)| key == listener_key)
		.map(|(_, routes)| routes.len())
		.unwrap_or_default()
}

fn push_listener_routes(
	all_listener_routes: &mut Vec<(ListenerKey, Vec<Route>)>,
	listener_key: ListenerKey,
	routes: Vec<Route>,
) {
	if let Some((_, existing)) = all_listener_routes
		.iter_mut()
		.find(|(key, _)| key == &listener_key)
	{
		existing.extend(routes);
	} else {
		all_listener_routes.push((listener_key, routes));
	}
}

fn push_listener_tcp_routes(
	all_listener_tcp_routes: &mut Vec<(ListenerKey, Vec<TCPRoute>)>,
	listener_key: ListenerKey,
	routes: Vec<TCPRoute>,
) {
	if let Some((_, existing)) = all_listener_tcp_routes
		.iter_mut()
		.find(|(key, _)| key == &listener_key)
	{
		existing.extend(routes);
	} else {
		all_listener_tcp_routes.push((listener_key, routes));
	}
}

fn scoped_routes(listener_key: &ListenerKey, routes: Vec<Route>) -> Vec<Route> {
	routes
		.into_iter()
		.map(|mut route| {
			route.key = strng::format!("{listener_key}/{}", route.key);
			route
		})
		.collect()
}

fn strip_ui_base_path<'a>(path: &'a str, base_path: &str) -> &'a str {
	match path.strip_prefix(base_path) {
		Some(rest) if !base_path.is_empty() && rest.starts_with('/') => rest,
		_ => path,
	}
}

fn ui_oidc_redirect_path(policies: Option<&LocalUIPolicy>) -> anyhow::Result<Option<Strng>> {
	let Some(oidc) = policies.and_then(|pol| pol.oidc.as_ref()) else {
		return Ok(None);
	};
	let uri: Uri = oidc.redirect_uri.parse().with_context(|| {
		format!(
			"invalid ui.policies.oidc.redirectURI: {}",
			oidc.redirect_uri
		)
	})?;
	Ok(Some(strng::new(uri.path())))
}

#[cfg(any(not(test), target_family = "unix"))]
static STARTUP_TIMESTAMP: OnceLock<u64> = OnceLock::new();

fn validate_llm_model_pattern(pattern: &str) -> anyhow::Result<()> {
	let wildcard_count = pattern.chars().filter(|c| *c == '*').count();
	if wildcard_count > 1 {
		bail!("model name wildcard may only appear once: '{pattern}'");
	}
	if wildcard_count == 1 && pattern != "*" && !pattern.starts_with('*') && !pattern.ends_with('*') {
		bail!("model name wildcard must be either at the beginning or the end: '{pattern}'");
	}
	Ok(())
}

fn merge_prompt_guards(
	shared: Option<PromptGuard>,
	model: Option<PromptGuard>,
) -> anyhow::Result<Option<PromptGuard>> {
	let merged = match (shared, model) {
		(None, None) => None,
		(Some(guardrails), None) | (None, Some(guardrails)) => Some(guardrails),
		(Some(mut shared), Some(model)) => {
			if model.streaming.is_enabled() {
				shared.streaming = model.streaming;
			}
			shared.request.extend(model.request);
			shared.response.extend(model.response);
			Some(shared)
		},
	};
	if let Some(guard) = &merged {
		guard.validate().map_err(anyhow::Error::msg)?;
	}
	Ok(merged)
}

#[allow(clippy::too_many_arguments)]
async fn convert_attached_llm(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	llm_config: LocalLLMConfig,
	gateway_refs: &LocalGatewayReferences,
	all_listener_routes: &mut Vec<(ListenerKey, Vec<Route>)>,
	all_policies: &mut Vec<TargetedPolicy>,
	all_backends: &mut Vec<BackendWithPolicies>,
) -> anyhow::Result<()> {
	let listeners =
		resolve_gateway_references(gateway_refs, &llm_config.gateways, GatewayRouteKind::Http)?;
	let (_bind, routes, policies, backends) = Box::pin(convert_llm_config(
		resources, ctx, gateway, llm_config, true,
	))
	.await?;
	for listener_key in listeners {
		push_listener_routes(
			all_listener_routes,
			listener_key.clone(),
			scoped_routes(&listener_key, routes.clone()),
		);
	}
	all_policies.extend_from_slice(&policies);
	all_backends.extend_from_slice(&backends);
	Ok(())
}

async fn convert_attached_mcp(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	mut mcp_config: LocalSimpleMcpConfig,
	gateway_refs: &LocalGatewayReferences,
	reserved_paths: &[(Strng, &str)],
	all_listener_routes: &mut Vec<(ListenerKey, Vec<Route>)>,
) -> anyhow::Result<Vec<BackendWithPolicies>> {
	let listeners =
		resolve_gateway_references(gateway_refs, &mcp_config.gateways, GatewayRouteKind::Http)?;
	let mut endpoints = std::mem::take(&mut mcp_config.endpoints);
	let mut routes = Vec::new();
	let mut mcp_backends = Vec::new();
	// The top-level targets are the targets of the /mcp endpoint.
	if !endpoints.is_empty() && !mcp_config.backend.targets.is_empty() {
		let targets = std::mem::take(&mut mcp_config.backend.targets);
		match endpoints
			.iter_mut()
			.find(|e| e.path.trim_end_matches('/') == "/mcp")
		{
			Some(endpoint) => {
				endpoint.targets.splice(0..0, targets);
			},
			None => endpoints.insert(
				0,
				LocalMcpEndpoint {
					path: strng::literal!("/mcp"),
					targets,
					..Default::default()
				},
			),
		}
	}
	let shared_backend = mcp_config.backend.clone();
	let shared_policies = mcp_config.policies.clone();
	if endpoints.is_empty() {
		let (_bind, default_routes, policies, backends) = Box::pin(convert_mcp_config(
			resources, ctx, gateway, mcp_config, true,
		))
		.await?;
		if !policies.is_empty() {
			bail!("internal error: attached mcp generated targeted policies");
		}
		routes.extend(default_routes);
		mcp_backends.extend(backends);
	}

	// Endpoint paths must not overlap each other or built-in paths; the longer prefix would win.
	let overlaps = |a: &str, b: &str| {
		a == b
			|| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
			|| b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
	};
	let mut seen_paths: Vec<Strng> = Vec::new();
	for endpoint in endpoints {
		let LocalMcpEndpoint {
			path,
			targets,
			stateful_mode,
			prefix_mode,
			failure_mode,
			sse_keep_alive,
			dns_rebinding_protection,
			server,
			policies,
		} = endpoint;
		let path = path.trim_end_matches('/');
		if !path.starts_with('/')
			|| path.contains(['?', '#'])
			|| path.parse::<::http::uri::PathAndQuery>().is_err()
		{
			bail!("mcp endpoint path {path:?} must be a URL path starting with '/' and must not be '/'");
		}
		let path = strng::new(path);
		if seen_paths.contains(&path) {
			bail!("duplicate mcp endpoint path {path:?}");
		}
		if let Some(other) = seen_paths.iter().find(|other| overlaps(&path, other)) {
			bail!("mcp endpoint path {path:?} overlaps the mcp endpoint path {other:?}");
		}
		if let Some((reserved, owner)) = reserved_paths.iter().find(|(p, _)| overlaps(&path, p)) {
			bail!("mcp endpoint path {path:?} overlaps the {owner} path {reserved:?}");
		}
		seen_paths.push(path.clone());
		let route_key = strng::format!("mcp:{path}");
		let backend_name = strng::format!("mcp:{path}");
		// The runtime merges the shared and endpoint policies like policies attached at different levels:
		// the endpoint policy of a type wins, and authorization rules from both apply. Route policies are
		// last-writer-wins, and backend policies first-writer-wins, so the two lists are ordered oppositely.
		let mut resolved_policies = ResolvedPolicies::default();
		for (pol, endpoint_policy) in [(shared_policies.clone(), false), (policies, true)] {
			let Some(pol) = pol else { continue };
			let split = split_policies(resources, pol, ctx.as_policy_context(&route_key)).await?;
			resolved_policies
				.route_policies
				.extend(split.route_policies);
			if endpoint_policy {
				resolved_policies
					.backend_policies
					.splice(0..0, split.backend_policies);
			} else {
				resolved_policies
					.backend_policies
					.extend(split.backend_policies);
			}
		}
		let prefix = |p: String| RouteMatch {
			headers: vec![],
			path: PathMatch::PathPrefix(p.into()),
			method: None,
			query: vec![],
		};
		routes.push(Route {
			key: route_key,
			service_key: None,
			service_port: 0,
			name: RouteName {
				name: path.clone(),
				namespace: strng::new("internal"),
				rule_name: None,
				kind: None,
			},
			hostnames: vec![],
			// Legacy SSE clients reach the /mcp endpoint at /sse.
			matches: [Some(path.as_str()), (path == "/mcp").then_some("/sse")]
				.into_iter()
				.flatten()
				.flat_map(|p| {
					[
						prefix(p.to_string()),
						prefix(format!("/.well-known/oauth-protected-resource{p}")),
						prefix(format!("/.well-known/oauth-authorization-server{p}")),
					]
				})
				.collect(),
			backends: vec![RouteBackendReference {
				weight: 1,
				target: BackendReference::Backend(strng::format!("/{backend_name}")).into(),
				inline_policies: resolved_policies.backend_policies,
			}],
			llm_router: None,
			inline_policies: resolved_policies.route_policies,
		});
		let backend = LocalMcpBackend {
			targets,
			stateful_mode: stateful_mode.unwrap_or_else(|| shared_backend.stateful_mode.clone()),
			prefix_mode: prefix_mode.or(shared_backend.prefix_mode),
			failure_mode: failure_mode.or(shared_backend.failure_mode),
			sse_keep_alive: sse_keep_alive.or(shared_backend.sse_keep_alive),
			dns_rebinding_protection: dns_rebinding_protection
				.unwrap_or(shared_backend.dns_rebinding_protection),
			server: server.or_else(|| shared_backend.server.clone()),
		};
		mcp_backends.extend(
			LocalBackend::MCP(backend)
				.as_backends(
					local_name(backend_name),
					resources,
					ctx.config.mcp.session_ttl,
				)
				.await?,
		);
	}

	for listener_key in listeners {
		push_listener_routes(
			all_listener_routes,
			listener_key.clone(),
			scoped_routes(&listener_key, routes.clone()),
		);
	}
	Ok(mcp_backends)
}

async fn convert_attached_ui(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	ui_config: LocalUIConfig,
	gateway_refs: &LocalGatewayReferences,
	all_listener_routes: &mut Vec<(ListenerKey, Vec<Route>)>,
	all_backends: &mut Vec<BackendWithPolicies>,
) -> anyhow::Result<()> {
	let listeners =
		resolve_gateway_references(gateway_refs, &ui_config.gateways, GatewayRouteKind::Http)?;
	if let Some(oidc) = ui_config
		.policies
		.as_ref()
		.and_then(|policies| policies.oidc.as_ref())
		&& (oidc.login.is_some() || oidc.logout.is_some())
	{
		bail!("ui.policies.oidc.login and logout are managed by the built-in UI and must be omitted");
	}
	let base_path = strng::new(ui_config.base_path.unwrap_or_default());
	crate::ui::validate_ui_base_path(&base_path).context("invalid ui.basePath")?;
	let route_key = strng::new("ui");
	let route_matches = ui_matches(
		ui_oidc_redirect_path(ui_config.policies.as_ref())?
			.map(|path| strng::new(strip_ui_base_path(&path, &base_path))),
	);
	let mut ui_auth = None;
	let mut resolved_policies = if let Some(mut pol) = ui_config.policies {
		ui_auth = pol.require_authentication.take();
		// The UI's API is also used by CLI clients, which authenticate with bearer tokens.
		if let Some(oidc) = pol.oidc.as_mut() {
			oidc
				.credentials
				.get_or_insert(crate::http::oidc::OidcCredentials::SessionOrBearer);
		}
		split_policies(resources, pol.into(), ctx.as_policy_context(&route_key)).await?
	} else {
		ResolvedPolicies::default()
	};
	// The built-in UI has a public login page; regular OIDC routes retain automatic login.
	// Login and logout send the browser here, so add the stripped prefix.
	let login_page = format!("{base_path}/ui/login");
	if let Some(auth) = ui_auth {
		let login = auth
			.contains(&AuthCredential::Oidc)
			.then(|| login_page.parse())
			.transpose()?;
		resolved_policies
			.route_policies
			.push(auth_policy(auth, login));
	}
	for policy in &mut resolved_policies.route_policies {
		if let TrafficPolicy::Oidc(oidc) = policy {
			*oidc = RequestPolicy::from_policy_inners(
				std::mem::take(oidc)
					.into_policy_inners()
					.into_iter()
					.map(|mut entry| {
						let crate::http::oidc::OidcAuthentication::Valid(policy) =
							Arc::make_mut(&mut entry.pol)
						else {
							return entry;
						};
						// The IdP calls the public URL, but the proxy forwards it without the prefix.
						let callback = strip_ui_base_path(policy.redirect_uri.callback_path.path(), &base_path);
						if let Ok(callback) = callback.parse() {
							policy.redirect_uri.callback_path = callback;
						}
						policy.login = Some(crate::http::oidc::OidcLogin {
							path: "/api/auth/login".into(),
							redirect: Some(login_page.clone()),
						});
						policy.logout = Some(crate::http::oidc::OidcLogout {
							path: "/api/auth/logout".into(),
							redirect: Some(login_page.clone()),
						});
						entry
					}),
			);
		}
	}
	if !resolved_policies.backend_policies.is_empty() {
		bail!("ui.policies cannot contain backend policies");
	}
	let backend_key = strng::new("ui");
	let internal = if base_path.is_empty() {
		InternalBackend::Forward
	} else {
		InternalBackend::Ui {
			base_path: base_path.clone(),
		}
	};
	let backends = LocalBackend::Internal(internal)
		.as_backends(
			local_name(backend_key.clone()),
			resources,
			ctx.config.mcp.session_ttl,
		)
		.await?;
	let mut routes = vec![Route {
		key: route_key,
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: strng::new("ui"),
			namespace: strng::new("internal"),
			rule_name: None,
			kind: None,
		},
		hostnames: vec![],
		matches: route_matches,
		backends: vec![RouteBackendReference {
			weight: 1,
			target: BackendReference::Backend(strng::format!("/{backend_key}")).into(),
			inline_policies: vec![],
		}],
		llm_router: None,
		inline_policies: resolved_policies.route_policies,
	}];
	// Login and bundled static assets contain no application data. They must be
	// public so the login page can load without UI authentication or authorization.
	let mut login_route = routes[0].clone();
	login_route.key = strng::new("ui:login");
	login_route.name.name = strng::new("ui-login");
	login_route.matches = [
		PathMatch::Exact("/ui/login".into()),
		PathMatch::PathPrefix("/ui/assets".into()),
		PathMatch::Exact("/ui/favicon.svg".into()),
	]
	.into_iter()
	.map(|path| RouteMatch {
		path,
		headers: vec![],
		method: None,
		query: vec![],
	})
	.collect();
	login_route.inline_policies.clear();
	routes.push(login_route);
	for listener_key in listeners {
		push_listener_routes(
			all_listener_routes,
			listener_key.clone(),
			scoped_routes(&listener_key, routes.clone()),
		);
	}
	all_backends.extend_from_slice(&backends);
	Ok(())
}

#[derive(Clone)]
struct ResolvedLLMModelTarget {
	name: String,
	provider: NamedAIProvider,
	inline_policies: Vec<BackendTrafficPolicy>,
}

struct LocalLLMModelRegistry {
	models: Vec<LocalLLMModels>,
	virtual_models: Vec<LocalLLMVirtualModel>,
}

struct ResolvedLLMModelRegistry {
	models: Vec<ResolvedLLMModelTarget>,
}

enum LocalLLMVirtualRoutingStrategy<'a> {
	Weighted(&'a LocalLLMWeightedRouting),
	Failover(&'a LocalLLMFailoverRouting),
	Conditional(&'a LocalLLMConditionalRouting),
	Callout(&'a llm::router_callout::VirtualModelCallout),
}

fn llm_model_matches(pattern: &str, model: &str) -> anyhow::Result<bool> {
	validate_llm_model_pattern(pattern)?;
	if pattern == "*" {
		return Ok(true);
	}
	if let Some(prefix) = pattern.strip_suffix('*') {
		return Ok(model.starts_with(prefix));
	}
	if let Some(suffix) = pattern.strip_prefix('*') {
		return Ok(model.ends_with(suffix));
	}
	Ok(pattern == model)
}

impl<'a> LocalLLMVirtualRoutingStrategy<'a> {
	fn targets(&self) -> Box<dyn Iterator<Item = &'a str> + 'a> {
		match self {
			Self::Weighted(weighted) => {
				Box::new(weighted.targets.iter().map(|target| target.model.as_str()))
			},
			Self::Failover(failover) => {
				Box::new(failover.targets.iter().map(|target| target.model.as_str()))
			},
			Self::Conditional(conditional) => Box::new(
				conditional
					.targets
					.iter()
					.map(|target| target.model.as_str()),
			),
			Self::Callout(callout) => Box::new(
				match &callout.failure_mode {
					VirtualModelCalloutFailureMode::Fallback(model) => Some(model.as_str()),
					VirtualModelCalloutFailureMode::FailClosed => None,
				}
				.into_iter(),
			),
		}
	}
}

impl LocalLLMVirtualModel {
	fn routing_strategy(&self) -> anyhow::Result<LocalLLMVirtualRoutingStrategy<'_>> {
		let strategy_count = usize::from(self.routing.weighted.is_some())
			+ usize::from(self.routing.failover.is_some())
			+ usize::from(self.routing.conditional.is_some())
			+ usize::from(self.routing.callout.is_some());
		if strategy_count != 1 {
			bail!(
				"virtual model {} must specify exactly one routing strategy",
				self.name
			);
		}
		if let Some(conditional) = self.routing.conditional.as_ref() {
			if conditional.targets.is_empty() {
				bail!(
					"virtual model {} must specify at least one conditional target",
					self.name
				);
			}
			if let Some(unconditional_idx) = conditional
				.targets
				.iter()
				.position(|target| target.when.is_none())
				&& unconditional_idx + 1 != conditional.targets.len()
			{
				bail!(
					"virtual model {} conditional fallback target must be last",
					self.name
				);
			}
			return Ok(LocalLLMVirtualRoutingStrategy::Conditional(conditional));
		}
		if let Some(callout) = self.routing.callout.as_ref() {
			if !callout.transformation.contains_key("model") {
				bail!(
					"virtual model {} callout transformation must set model",
					self.name
				);
			}
			return Ok(LocalLLMVirtualRoutingStrategy::Callout(callout));
		}
		if let Some(weighted) = self.routing.weighted.as_ref() {
			if weighted.targets.is_empty() {
				bail!(
					"virtual model {} must specify at least one weighted target",
					self.name
				);
			}
			return Ok(LocalLLMVirtualRoutingStrategy::Weighted(weighted));
		}
		let failover = self
			.routing
			.failover
			.as_ref()
			.expect("strategy count checked");
		if failover.targets.is_empty() {
			bail!(
				"virtual model {} must specify at least one failover target",
				self.name
			);
		}
		Ok(LocalLLMVirtualRoutingStrategy::Failover(failover))
	}
}

impl LocalLLMModelRegistry {
	fn new(
		models: Vec<LocalLLMModels>,
		virtual_models: Vec<LocalLLMVirtualModel>,
	) -> anyhow::Result<Self> {
		let registry = Self {
			models,
			virtual_models,
		};
		registry.validate_model_patterns()?;
		registry.validate_virtual_models()?;
		Ok(registry)
	}

	fn validate_model_patterns(&self) -> anyhow::Result<()> {
		let mut ids = HashSet::new();
		for model in &self.models {
			validate_llm_model_pattern(&model.name)?;
			if let Some(id) = model.id.as_ref() {
				if id.is_empty() {
					bail!("llm.models model id cannot be empty");
				}
				if !ids.insert(id) {
					bail!("llm.models contains duplicate model id: {id}");
				}
			}
		}
		Ok(())
	}

	fn model_matches(&self, target: &str) -> anyhow::Result<bool> {
		for model in &self.models {
			if llm_model_matches(&model.name, target)? {
				return Ok(true);
			}
		}
		Ok(false)
	}

	fn validate_virtual_models(&self) -> anyhow::Result<()> {
		for virtual_model in &self.virtual_models {
			let strategy = virtual_model.routing_strategy()?;
			// Failover targets are compiled into a single backend, so they must be concrete models.
			let failover = matches!(strategy, LocalLLMVirtualRoutingStrategy::Failover(_));
			for target in strategy.targets() {
				let nested = self.nested_virtual_model(virtual_model, target).is_some();
				if failover && nested && !self.models.iter().any(|model| model.name == target) {
					bail!(
						"virtual model {} failover target {target} is a virtual model; failover targets must be concrete models",
						virtual_model.name
					);
				}
				if (failover || !nested) && !self.model_matches(target)? {
					bail!("virtual model target {target} does not match any llm.models entry");
				}
			}
		}
		let mut done = HashSet::new();
		for virtual_model in &self.virtual_models {
			self.validate_no_cycle(virtual_model, &mut Vec::new(), &mut done)?;
		}
		Ok(())
	}

	/// Returns the virtual model a target refers to. A target with the virtual model's own name refers
	/// to the concrete model it shadows.
	fn nested_virtual_model(
		&self,
		virtual_model: &LocalLLMVirtualModel,
		target: &str,
	) -> Option<&LocalLLMVirtualModel> {
		if target == virtual_model.name {
			return None;
		}
		self
			.virtual_models
			.iter()
			.find(|model| model.name == target)
	}

	fn validate_no_cycle<'a>(
		&'a self,
		virtual_model: &'a LocalLLMVirtualModel,
		path: &mut Vec<&'a str>,
		done: &mut HashSet<&'a str>,
	) -> anyhow::Result<()> {
		let name = virtual_model.name.as_str();
		if done.contains(name) {
			return Ok(());
		}
		if path.contains(&name) {
			bail!("virtual model cycle: {} -> {name}", path.join(" -> "));
		}
		let strategy = virtual_model.routing_strategy()?;
		if !matches!(strategy, LocalLLMVirtualRoutingStrategy::Failover(_)) {
			path.push(name);
			for target in strategy.targets() {
				if let Some(next) = self.nested_virtual_model(virtual_model, target) {
					self.validate_no_cycle(next, path, done)?;
				}
			}
			path.pop();
		}
		done.insert(name);
		Ok(())
	}

	fn ordered_models(&self) -> Vec<(usize, LocalLLMModels)> {
		self
			.models
			.iter()
			.cloned()
			.enumerate()
			.sorted_by_key(|(original_idx, model)| {
				(
					std::cmp::Reverse(llm::model_router::model_match_specificity(&model.name)),
					*original_idx,
				)
			})
			.collect_vec()
	}

	fn into_virtual_models(self) -> Vec<LocalLLMVirtualModel> {
		self.virtual_models
	}
}

impl ResolvedLLMModelRegistry {
	fn new() -> Self {
		Self { models: Vec::new() }
	}

	fn push(&mut self, model: ResolvedLLMModelTarget) {
		self.models.push(model);
	}

	fn resolve(&self, target: &str) -> anyhow::Result<ResolvedLLMModelTarget> {
		for model in &self.models {
			if llm_model_matches(&model.name, target)? {
				return Ok(model.clone());
			}
		}
		bail!("virtual model target {target} does not match any llm.models entry")
	}
}

fn ensure_ai_provider_model(provider: &mut AIProvider, model: &str) {
	let model = || Some(strng::new(model));
	match provider {
		AIProvider::Anthropic(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::OpenAI(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Copilot(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Gemini(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Custom(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Vertex(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Bedrock(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Azure(p) => p.model_override = p.model_override.clone().or_else(model),
		AIProvider::Databricks(p) => p.model_override = p.model_override.clone().or_else(model),
	}
}

#[allow(deprecated)]
async fn convert_llm_config(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	llm_config: LocalLLMConfig,
	attach_policies_to_route: bool,
) -> anyhow::Result<(
	BindSnapshot,
	Vec<Route>,
	Vec<TargetedPolicy>,
	Vec<BackendWithPolicies>,
)> {
	let LocalLLMConfig {
		discovery,
		path_prefix,
		gateways: _,
		port,
		tls,
		providers,
		models,
		virtual_models,
		policies,
	} = llm_config;
	let path_prefix = path_prefix.trim_end_matches('/');
	if !path_prefix.is_empty()
		&& (!path_prefix.starts_with('/')
			|| path_prefix.contains(['?', '#'])
			|| path_prefix.parse::<::http::uri::PathAndQuery>().is_err())
	{
		bail!("llm.pathPrefix must be an absolute URL path without a query or fragment");
	}
	let port = port.unwrap_or(DEFAULT_LLM_PORT);
	let tls = match tls {
		Some(tls) => Some(
			tls
				.into_server_tls_config_with_resources(ctx.config.dynamic_ca_cert_cache.clone(), resources)
				.await?,
		),
		None => None,
	};
	let llm_registry = LocalLLMModelRegistry::new(models, virtual_models)?;

	let mut all_policies = vec![];
	let mut all_backends = vec![];
	let mut routes = Vec::new();
	let mut llm_request_policies = Vec::new();
	let mut shared_prompt_guard = None;
	let (listener_gateway_policies, listener_route_policies) = if let Some(pol) = policies {
		let LocalLLMPolicy {
			gateway,
			guardrails,
			local_rate_limit,
			concurrency_limit,
			remote_rate_limit,
			timeout,
			retry,
			require_authentication,
		} = pol;
		// Guardrail is per-model config, but we let users configure it top level. Pull it out here.
		if let Some(guard) = &guardrails {
			guard.validate().map_err(anyhow::Error::msg)?;
		}
		shared_prompt_guard = guardrails;
		let feature_route_policies = split_policies(
			resources,
			FilterOrPolicy {
				local_rate_limit: (!local_rate_limit.is_empty())
					.then_some(LocalRateLimitPolicy::Explicit(local_rate_limit)),
				concurrency_limit: (!concurrency_limit.is_empty())
					.then_some(LocalConcurrencyLimitPolicy::Explicit(concurrency_limit)),
				remote_rate_limit: remote_rate_limit.map(LocalExplicitOrConditional::Explicit),
				timeout,
				retry,
				require_authentication,
				..Default::default()
			},
			ctx.as_policy_context("listener/llm"),
		)
		.await?;

		let gateway_policies: FilterOrPolicy = gateway.into();
		let gateway_policies = split_policies(
			resources,
			gateway_policies,
			ctx.as_policy_context("listener/llm"),
		)
		.await?;
		if attach_policies_to_route {
			llm_request_policies.extend(gateway_policies.route_policies);
			llm_request_policies.extend(feature_route_policies.route_policies);
			(vec![], vec![])
		} else {
			// Legacy top-level LLM owns its listener, so gateway-style policy fields target that listener.
			(
				gateway_policies.route_policies,
				feature_route_policies.route_policies,
			)
		}
	} else {
		(vec![], vec![])
	};

	// Get static startup unix timestamp
	#[cfg(test)]
	let startup_timestamp = 0;
	#[cfg(not(test))]
	let startup_timestamp = *STARTUP_TIMESTAMP.get_or_init(|| {
		SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_secs()
	});

	let ordered_models = llm_registry.ordered_models();
	let mut resolved_models = ResolvedLLMModelRegistry::new();
	let mut router_models = Vec::new();
	let mut providers_by_name = HashMap::new();
	for provider in providers {
		if providers_by_name
			.insert(provider.name.clone(), provider)
			.is_some()
		{
			bail!("llm.providers contains duplicate provider names");
		}
	}

	// Create routes and backends for each model
	for (idx, (_, model_config)) in ordered_models.into_iter().enumerate() {
		let mut model_config = model_config;
		if let LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Reference(reference)) =
			&model_config.provider
		{
			let provider = providers_by_name.get(reference).with_context(|| {
				format!(
					"model {} references unknown provider {}",
					model_config.name, reference
				)
			})?;
			model_config.apply_provider_reference(provider)?;
		}
		model_config.apply_provider_defaults();
		model_config.apply_base_url()?;
		let model_name = strng::new(&model_config.name);
		// Index is needed when the same model pattern without an ID has different match criteria.
		let backend_key = match &model_config.id {
			Some(id) => strng::format!("llm:model:{id}"),
			None => strng::format!("llm:model:{}:{idx}", model_config.name),
		};
		let p = model_config.params.clone();
		let model = p.model;

		// Use provider from config and set the model name
		let provider = match &model_config.provider {
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Reference(reference)) => {
				bail!(
					"model {} has unresolved provider reference {}",
					model_config.name,
					reference
				)
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Anthropic) => {
				AIProvider::Anthropic(anthropic::Provider {
					model_override: model,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::OpenAI) => {
				AIProvider::OpenAI(openai::Provider {
					model_override: model,
					moderation: None,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Copilot) => {
				AIProvider::Copilot(copilot::Provider {
					model_override: model,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Gemini) => {
				AIProvider::Gemini(crate::llm::gemini::Provider {
					model_override: model,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Custom(custom_provider)) => {
				if p.host_override.is_none() {
					bail!(
						"custom provider for model {} requires params.baseUrl",
						model_config.name
					);
				}
				AIProvider::Custom(crate::llm::custom::Provider {
					model_override: model.or_else(|| custom_provider.model_override.clone()),
					..custom_provider.clone()
				})
			},
			LocalModelAIProvider::Preset(preset) => AIProvider::Custom(preset.provider(model.clone())),
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Vertex) => {
				AIProvider::Vertex(crate::llm::vertex::Provider {
					model_override: model,
					region: p.vertex_region,
					project_id: p.vertex_project.context("vertex requires vertex_project")?,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Bedrock) => {
				AIProvider::bedrock(crate::llm::bedrock::Provider {
					model_override: model,
					region: p.aws_region.context("bedrock requires aws_region")?,
					guardrail_identifier: None,
					guardrail_version: None,
					endpoint_preference: p.bedrock_endpoint_preference,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Azure) => {
				AIProvider::azure(crate::llm::azure::Provider {
					model_override: model,
					resource_name: p
						.azure_resource_name
						.context("azure requires azureResourceName")?,
					resource_type: p
						.azure_resource_type
						.context("azure requires azureResourceType")?,
					api_version: p.azure_api_version,
					project_name: p.azure_project_name,
				})
			},
			LocalModelAIProvider::Builtin(LocalBuiltinModelAIProvider::Databricks) => {
				AIProvider::Databricks(crate::llm::databricks::Provider {
					model_override: model,
					workspace: p
						.databricks_workspace
						.context("databricks requires databricksWorkspace")?,
				})
			},
		};

		// Create backend auth policy
		let mut pols = vec![];
		if let Some(key) = p.api_key.as_ref() {
			let backend_auth = BackendAuthKind::Key {
				value: key.0.clone().into(),
				location: None,
			};
			pols.push(BackendTrafficPolicy::backend_auth(backend_auth));
		}

		let discovery = llm::discovery::ModelDiscovery::new(
			provider.provider(),
			provider.override_model(),
			model_config
				.transformation
				.as_ref()
				.and_then(|p| p.get("model"))
				.map(AsRef::as_ref),
		)
		.map(|d| llm::discovery::ModelDiscovery {
			provider_config: Some(provider.clone()),
			..d
		});

		// Create AI backend
		let named_provider = NamedAIProvider {
			name: model_name.clone(),
			provider,
			provider_backend: None,
			host_override: p.host_override,
			path_override: p.path_override,
			path_prefix: p.path_prefix,
			tokenize: p.tokenize,
			inline_policies: pols,
		};
		let resolved_provider = named_provider.clone();

		let ai_backend = AIBackend::new(crate::types::loadbalancer::EndpointSet::new(vec![vec![(
			model_name.clone(),
			named_provider,
		)]]));

		let mut pols = vec![];
		if let Some(p) = model_config.backend_tls.clone() {
			pols.push(BackendTrafficPolicy::BackendTLS(
				p.try_into(resources).await?,
			));
		}
		if let Some(p) = model_config.auth.clone() {
			pols.push(BackendTrafficPolicy::BackendAuth(
				p.try_into(resources).await?,
			));
		}
		if let Some(p) = model_config.backend_tunnel.clone() {
			pols.push(BackendTrafficPolicy::Tunnel(p));
		}
		if let Some(p) = model_config.request_transformation.clone() {
			pols.push(BackendTrafficPolicy::Transformation(Arc::new(
				crate::http::transformation_cel::Transformation {
					request: Some(p),
					response: None,
				},
			)));
		}
		if let Some(rh) = model_config.request_headers.clone() {
			pols.push(BackendTrafficPolicy::RequestHeaderModifier(rh));
		}
		if let Some(rh) = model_config.response_headers.clone() {
			pols.push(BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(rh)));
		}
		if let Some(p) = model_config.health.clone() {
			pols.push(BackendTrafficPolicy::Health(p.try_into().map_err(
				|e: crate::cel::Error| anyhow::anyhow!("health.unhealthyExpression: {}", e),
			)?));
		}
		if let Some(authorization) = model_config.authorization.clone() {
			pols.push(BackendTrafficPolicy::Authorization(authorization));
		}
		let prompt_guard =
			merge_prompt_guards(shared_prompt_guard.clone(), model_config.guardrails.clone())?;
		pols.push(BackendTrafficPolicy::AI(Arc::new(llm::Policy {
			defaults: model_config.defaults.clone(),
			overrides: model_config.overrides.clone(),
			transformations: model_config.transformation.clone(),
			final_transformations: model_config.final_transformation.clone(),
			prompt_guard,
			prompts: None,
			model_aliases: Default::default(),
			wildcard_patterns: Arc::new(vec![]),
			prompt_caching: model_config.prompt_caching.clone(),
			routes: Default::default(),
		})));
		let resolved_inline_policies = pols.clone();
		let backend_with_policies = BackendWithPolicies {
			backend: Backend::AI(local_name(backend_key.clone()), ai_backend),
			inline_policies: pols,
		};
		all_backends.push(backend_with_policies);
		resolved_models.push(ResolvedLLMModelTarget {
			name: model_config.name.clone(),
			provider: resolved_provider,
			inline_policies: resolved_inline_policies,
		});

		router_models.push(llm::model_router::ModelRoute {
			discovery,
			id: model_config.id.clone(),
			metadata: model_config
				.metadata
				.filter(|m| !m.is_empty())
				.map(Arc::new),
			route_key: None,
			name: model_config.name.clone(),
			created: startup_timestamp,
			visibility: model_config.visibility,
			header_matches: model_config
				.matches
				.iter()
				.map(|m| m.headers.clone())
				.collect(),
			backend: RouteBackendReference {
				weight: 1,
				target: BackendReference::Backend(strng::format!("/{backend_key}")).into(),
				inline_policies: vec![],
			},
			policies: llm::model_router::ModelRoutePolicies {
				llm: Arc::default(),
				passthrough: model_config
					.passthrough
					.as_ref()
					.map(LocalLLMPassthrough::route_type),
				authorization: model_config.authorization.clone(),
			},
			backend_policies: vec![],
		});
	}

	let virtual_models = llm_registry.into_virtual_models();
	let mut router_virtual_models = Vec::new();
	for (idx, virtual_model) in virtual_models.into_iter().enumerate() {
		let llm_policy = Arc::default();
		let routing = match virtual_model.routing_strategy()? {
			LocalLLMVirtualRoutingStrategy::Conditional(conditional) => {
				llm::model_router::VirtualModelRouting::Conditional(
					conditional
						.targets
						.iter()
						.map(|target| llm::model_router::ConditionalTarget {
							model: target.model.clone(),
							when: target.when.clone(),
							invalid: false,
							route: None,
						})
						.collect(),
				)
			},
			LocalLLMVirtualRoutingStrategy::Weighted(weighted) => {
				llm::model_router::VirtualModelRouting::Weighted(
					weighted
						.targets
						.iter()
						.map(|target| llm::model_router::WeightedTarget {
							model: target.model.clone(),
							weight: target.weight,
							invalid: false,
							route: None,
						})
						.collect(),
				)
			},
			LocalLLMVirtualRoutingStrategy::Callout(callout) => {
				llm::model_router::VirtualModelRouting::Callout(Arc::new(
					callout.clone().with_configured_cache_store(),
				))
			},
			LocalLLMVirtualRoutingStrategy::Failover(failover) => {
				let provider_groups = failover
					.targets
					.iter()
					.sorted_by_key(|target| target.priority)
					.chunk_by(|target| target.priority)
					.into_iter()
					.map(|(_, targets)| {
						targets
							.map(|target| {
								let resolved = resolved_models.resolve(&target.model)?;
								let mut provider = resolved.provider.clone();
								provider.name = strng::new(&target.model);
								ensure_ai_provider_model(&mut provider.provider, &target.model);
								provider
									.inline_policies
									.extend(resolved.inline_policies.clone());
								Ok((strng::new(&target.model), provider))
							})
							.collect::<anyhow::Result<Vec<_>>>()
					})
					.collect::<anyhow::Result<Vec<_>>>()?;
				let backend_key = strng::format!("llm:virtual-model:{}:{idx}", virtual_model.name);
				all_backends.push(BackendWithPolicies {
					backend: Backend::AI(
						local_name(backend_key.clone()),
						AIBackend::new(crate::types::loadbalancer::EndpointSet::new(
							provider_groups,
						)),
					),
					inline_policies: vec![],
				});
				llm::model_router::VirtualModelRouting::Failover {
					backend: RouteBackendReference {
						weight: 1,
						target: BackendReference::Backend(strng::format!("/{backend_key}")).into(),
						inline_policies: vec![],
					},
					targets: failover
						.targets
						.iter()
						.sorted_by_key(|target| target.priority)
						.map(|target| strng::new(&target.model))
						.collect(),
				}
			},
		};
		router_virtual_models.push(llm::model_router::VirtualModelRoute {
			name: virtual_model.name,
			metadata: virtual_model
				.metadata
				.filter(|m| !m.is_empty())
				.map(Arc::new),
			created: startup_timestamp,
			llm_policy,
			routing,
		});
	}

	let router = llm::model_router::ModelRouter::new(router_models, router_virtual_models)
		.with_path_prefix(path_prefix.to_string())
		.with_discovery(discovery);
	let router_backend_key = strng::new("llm:router");
	all_backends.push(BackendWithPolicies {
		backend: Backend::LLMRouter(local_name(router_backend_key.clone()), Arc::new(router)),
		inline_policies: vec![],
	});

	routes.push(Route {
		key: strng::new(llm::LOCAL_ROUTE_NAME),
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: strng::new(llm::LOCAL_ROUTE_NAME),
			namespace: strng::new("internal"),
			rule_name: None,
			kind: None,
		},
		hostnames: vec![],
		matches: vec![RouteMatch {
			path: PathMatch::PathPrefix(strng::new(if path_prefix.is_empty() {
				"/"
			} else {
				path_prefix
			})),
			method: None,
			headers: vec![],
			query: vec![],
		}],
		backends: vec![RouteBackendReference {
			weight: 1,
			target: BackendReference::Backend(strng::format!("/{router_backend_key}")).into(),
			inline_policies: vec![],
		}],
		llm_router: None,
		inline_policies: llm_request_policies,
	});

	// Create listener
	let listener_key: ListenerKey = strng::new(llm::LOCAL_LISTENER_NAME);
	let listener_name = ListenerName {
		gateway_name: gateway.gateway_name.clone(),
		gateway_namespace: gateway.gateway_namespace.clone(),
		listener_name: strng::new(llm::LOCAL_LISTENER_NAME),
		listener_set: None,
	};
	let tls_enabled = tls.is_some();
	let listener = Listener {
		key: listener_key.clone(),
		name: listener_name.clone(),
		hostname: strng::new("*"),
		protocol: match tls {
			Some(tls) => ListenerProtocol::HTTPS(tls),
			None => ListenerProtocol::HTTP,
		},
		..Default::default()
	};

	if !listener_gateway_policies.is_empty() || !listener_route_policies.is_empty() {
		let pc = listener_gateway_policies.len();
		let target = PolicyTarget::Gateway(listener_name.clone().into());
		for (idx, pol) in listener_gateway_policies.into_iter().enumerate() {
			let key = strng::format!("listener/{idx}");
			all_policies.push(TargetedPolicy {
				key,
				name: None,
				target: target.clone(),
				creation_timestamp: 0,
				inheritance: Default::default(),
				policy: (pol, PolicyPhase::Gateway).into(),
			});
		}
		for (idx, pol) in listener_route_policies.into_iter().enumerate() {
			let key = strng::format!("listener/{}", pc + idx);
			all_policies.push(TargetedPolicy {
				key,
				name: None,
				target: target.clone(),
				creation_timestamp: 0,
				inheritance: Default::default(),
				policy: (pol, PolicyPhase::Route).into(),
			});
		}
	}

	let mut listener_set = ListenerSet::default();
	listener_set.insert(listener);

	// Create bind
	let bind = BindSnapshot {
		bind: Arc::new(Bind {
			key: strng::format!("bind/{}", port),
			address: SocketAddr::new(default_bind_ip(ctx.config), port),
			protocol: if tls_enabled {
				BindProtocol::tls
			} else {
				BindProtocol::http
			},
			tunnel_protocol: TunnelProtocol::Direct,
			mode: BindMode::Standard,
		}),
		listeners: Arc::new(listener_set),
	};

	Ok((bind, routes, all_policies, all_backends))
}

async fn convert_mcp_config(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	gateway: ListenerTarget,
	mcp_config: LocalSimpleMcpConfig,
	shared_port: bool,
) -> anyhow::Result<(
	BindSnapshot,
	Vec<Route>,
	Vec<TargetedPolicy>,
	Vec<BackendWithPolicies>,
)> {
	let LocalSimpleMcpConfig {
		gateways: _,
		port,
		backend,
		policies,
		endpoints: _,
	} = mcp_config;
	let port = port.unwrap_or(DEFAULT_MCP_PORT);
	let route_key = strng::new("mcp:default");

	let resolved_policies = if let Some(pol) = policies {
		split_policies(resources, pol, ctx.as_policy_context(&route_key)).await?
	} else {
		ResolvedPolicies::default()
	};

	let mut routes = Vec::new();
	let route = Route {
		key: route_key.clone(),
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: strng::new("default"),
			namespace: strng::new("internal"),
			rule_name: None,
			kind: None,
		},
		hostnames: vec![],
		matches: if shared_port {
			mcp_matches()
		} else {
			default_matches()
		},
		backends: vec![RouteBackendReference {
			weight: 1,
			target: BackendReference::Backend(strng::new("/mcp")).into(),
			inline_policies: resolved_policies.backend_policies,
		}],
		llm_router: None,
		inline_policies: resolved_policies.route_policies,
	};
	routes.push(route);

	let listener_key: ListenerKey = strng::new("mcp");
	let listener_name = ListenerName {
		gateway_name: gateway.gateway_name.clone(),
		gateway_namespace: gateway.gateway_namespace.clone(),
		listener_name: strng::new("mcp"),
		listener_set: None,
	};
	let listener = Listener {
		key: listener_key,
		name: listener_name,
		hostname: strng::new("*"),
		protocol: ListenerProtocol::HTTP,
		..Default::default()
	};

	let mut listener_set = ListenerSet::default();
	listener_set.insert(listener);

	let bind = BindSnapshot {
		bind: Arc::new(Bind {
			key: strng::format!("bind/{}", port),
			address: SocketAddr::new(default_bind_ip(ctx.config), port),
			protocol: BindProtocol::http,
			tunnel_protocol: TunnelProtocol::Direct,
			mode: BindMode::Standard,
		}),
		listeners: Arc::new(listener_set),
	};

	let backends = LocalBackend::MCP(backend)
		.as_backends(
			local_name(strng::new("mcp")),
			resources,
			ctx.config.mcp.session_ttl,
		)
		.await?;

	Ok((bind, routes, vec![], backends))
}

fn detect_bind_protocol(listeners: &ListenerSet) -> BindProtocol {
	if listeners
		.iter()
		.any(|l| matches!(l.protocol, ListenerProtocol::UDP))
	{
		return BindProtocol::udp;
	}
	if listeners
		.iter()
		.any(|l| matches!(l.protocol, ListenerProtocol::HTTPS(_)))
	{
		return BindProtocol::tls;
	}
	if listeners
		.iter()
		.any(|l| matches!(l.protocol, ListenerProtocol::TLS(_)))
	{
		return BindProtocol::tls;
	}
	if listeners
		.iter()
		.any(|l| matches!(l.protocol, ListenerProtocol::TCP))
	{
		return BindProtocol::tcp;
	}
	BindProtocol::http
}

async fn convert_listener(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	idx: usize,
	l: LocalListener,
	bind_key: Strng,
	gateway: ListenerTarget,
) -> anyhow::Result<(
	Listener,
	Vec<Route>,
	Vec<TCPRoute>,
	Vec<UDPRoute>,
	Vec<TargetedPolicy>,
	Vec<BackendWithPolicies>,
)> {
	let LocalListener {
		name,
		policies,
		hostname,
		protocol,
		tls,
		routes,
		tcp_routes,
		udp_routes,
	} = l;

	let protocol = match protocol {
		LocalListenerProtocol::HTTP => {
			if routes.is_none() {
				bail!("protocol HTTP requires 'routes'")
			}
			ListenerProtocol::HTTP
		},
		LocalListenerProtocol::HTTPS => {
			if routes.is_none() {
				bail!("protocol HTTPS requires 'routes'")
			}
			ListenerProtocol::HTTPS(
				tls
					.ok_or(anyhow!("HTTPS listener requires 'tls'"))?
					.into_server_tls_config_with_resources(
						ctx.config.dynamic_ca_cert_cache.clone(),
						resources,
					)
					.await?,
			)
		},
		LocalListenerProtocol::TLS => {
			if tcp_routes.is_none() {
				bail!("protocol TLS requires 'tcpRoutes'")
			}
			ListenerProtocol::TLS(match tls {
				Some(tls) => Some(
					tls
						.into_server_tls_config_with_resources(
							ctx.config.dynamic_ca_cert_cache.clone(),
							resources,
						)
						.await?,
				),
				None => None,
			})
		},
		LocalListenerProtocol::TCP => {
			if tcp_routes.is_none() {
				bail!("protocol TCP requires 'tcpRoutes'")
			}
			ListenerProtocol::TCP
		},
		LocalListenerProtocol::UDP => {
			if udp_routes.is_none() {
				bail!("protocol UDP requires 'udpRoutes'")
			}
			ListenerProtocol::UDP
		},
		LocalListenerProtocol::HBONE => ListenerProtocol::HBONE,
	};

	if [routes.is_some(), tcp_routes.is_some(), udp_routes.is_some()]
		.into_iter()
		.filter(|set| *set)
		.count()
		> 1
	{
		bail!("only one of 'routes', 'tcpRoutes', or 'udpRoutes' may be set");
	}

	// Unnamed listeners default to `listener-<port>-<idx>` (`listener-53-udp-0`, `listener-wildcard-0`)
	// so names stay unique across binds within the shared gateway.
	let listener_name = name.name.unwrap_or_else(|| {
		let bind = bind_key
			.strip_prefix("bind/")
			.unwrap_or(&bind_key)
			.replace('/', "-");
		strng::format!("listener-{bind}-{idx}")
	});
	let gateway_name = gateway.gateway_name.clone();
	let gateway_namespace = gateway.gateway_namespace.clone();
	let name = ListenerName {
		gateway_name,
		gateway_namespace,
		listener_name,
		listener_set: None,
	};
	let hostname = hostname.unwrap_or_default();
	let key: ListenerKey = strng::format!(
		"{}/{}/{bind_key}/{}",
		name.gateway_namespace,
		name.gateway_name,
		name.listener_name
	);

	let mut all_policies = vec![];
	let mut all_backends = vec![];

	let mut rs = Vec::new();
	for (idx, l) in routes.into_iter().flatten().enumerate() {
		let (route, backends) = Box::pin(convert_route(resources, ctx, l, idx, key.clone())).await?;
		all_backends.extend_from_slice(&backends);
		rs.push(route)
	}

	let mut trs = Vec::new();
	for (idx, l) in tcp_routes.into_iter().flatten().enumerate() {
		let (route, policies, backends) =
			Box::pin(convert_tcp_route(l, idx, key.clone(), resources)).await?;
		all_policies.extend_from_slice(&policies);
		all_backends.extend_from_slice(&backends);
		trs.push(route)
	}

	let mut urs = Vec::new();
	for (idx, l) in udp_routes.into_iter().flatten().enumerate() {
		let (route, backends) = Box::pin(convert_udp_route(l, idx, key.clone(), resources)).await?;
		all_backends.extend_from_slice(&backends);
		urs.push(route)
	}

	if let Some(pol) = policies {
		let listener_policy_id = strng::format!("listener/{key}");
		let pols = split_policies(
			resources,
			pol.into(),
			ctx.as_policy_context(listener_policy_id),
		)
		.await?;
		let target = PolicyTarget::Gateway(name.clone().into());
		for (idx, pol) in pols.route_policies.into_iter().enumerate() {
			let key = strng::format!("listener/{key}/{idx}");
			all_policies.push(TargetedPolicy {
				key,
				name: None,
				target: target.clone(),
				creation_timestamp: 0,
				inheritance: Default::default(),
				policy: (pol, PolicyPhase::Gateway).into(),
			});
		}
	}

	let l = Listener {
		key,
		name,
		hostname,
		protocol,
		..Default::default()
	};
	Ok((l, rs, trs, urs, all_policies, all_backends))
}

pub async fn convert_route(
	resources: &crate::resource_manager::ResourceFetcher,
	ctx: ConversionContext<'_>,
	lr: LocalRoute,
	idx: usize,
	listener_key: ListenerKey,
) -> anyhow::Result<(Route, Vec<BackendWithPolicies>)> {
	let LocalRoute {
		name,
		hostnames,
		matches,
		policies,
		backends,
	} = lr;

	let route_name = name.name.unwrap_or_else(|| strng::format!("route{}", idx));
	let namespace = name.namespace.unwrap_or_else(|| strng::new("default"));
	let key = strng::format!("{listener_key}/{namespace}/{route_name}");

	let is_prefix = |p: Option<&crate::types::agent::PathRedirect>| {
		matches!(p, Some(crate::types::agent::PathRedirect::Prefix(_)))
	};
	let uses_prefix_rewrite = policies.as_ref().is_some_and(|p| {
		is_prefix(p.url_rewrite.as_ref().and_then(|r| r.path.as_ref()))
			|| is_prefix(p.request_redirect.as_ref().and_then(|r| r.path.as_ref()))
	}) || backends.iter().any(|b| {
		is_prefix(
			b.policies
				.as_ref()
				.and_then(|p| p.request_redirect.as_ref()?.path.as_ref()),
		)
	});
	// Delegated routes apply the filter against the child route's match, which is not known here.
	let delegates = backends
		.iter()
		.any(|b| matches!(b.backend, LocalBackend::RouteGroup(_)));
	if uses_prefix_rewrite
		&& !delegates
		&& let Some(m) = matches
			.iter()
			.find(|m| !matches!(m.path, PathMatch::PathPrefix(_)))
	{
		bail!(
			"route {route_name}: path prefix rewrite requires every match to be a path prefix match, got {:?}",
			m.path
		);
	}

	let mut backend_refs = Vec::new();
	let mut external_backends = Vec::new();
	for (idx, b) in backends.iter().enumerate() {
		validate_route_backend_policy_scope(&b.backend, b.policies.as_ref())?;
		let backend_key = strng::format!("{key}/backend{idx}");
		let policies = b
			.policies
			.clone()
			.map(|p| async { p.translate(resources).await });
		let policies = match policies {
			Some(policies) => policies.await?,
			None => Vec::new(),
		};
		let be_name = local_name(backend_key.clone());
		let target = match &b.backend {
			LocalBackend::RouteGroup(rg) => RouteBackendTarget::RouteGroup(rg.clone()),
			other => {
				let bref = match other {
					LocalBackend::Service { name, port } => BackendReference::Service {
						name: name.clone(),
						port: *port,
					},
					LocalBackend::Backend(n) => BackendReference::Backend(local_backend_reference(n)),
					LocalBackend::Invalid => BackendReference::Invalid,
					_ => BackendReference::Backend(strng::format!("/{}", backend_key)),
				};
				bref.into()
			},
		};
		let backends = b
			.backend
			.as_backends(be_name.clone(), resources, ctx.config.mcp.session_ttl)
			.await?;
		let bref = RouteBackendReference {
			weight: b.weight,
			target,
			inline_policies: policies,
		};
		backend_refs.push(bref);
		external_backends.extend_from_slice(&backends);
	}
	let resolved = if let Some(pol) = policies {
		split_policies(
			resources,
			pol,
			AttachedPolicyContext {
				oidc_policy_id: crate::http::oidc::PolicyId::route(&key),
				ctx,
			},
		)
		.await?
	} else {
		ResolvedPolicies::default()
	};
	for br in backend_refs.iter_mut() {
		br.inline_policies
			.extend_from_slice(&resolved.backend_policies);
	}
	let inline_policies = resolved.route_policies;
	let route = Route {
		key,
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: route_name,
			namespace,
			rule_name: None,
			kind: None,
		},
		hostnames,
		matches,
		backends: backend_refs,
		llm_router: None,
		inline_policies,
	};
	Ok((route, external_backends))
}

#[derive(Default)]
pub(crate) struct ResolvedPolicies {
	pub(crate) backend_policies: Vec<BackendTrafficPolicy>,
	pub(crate) route_policies: Vec<TrafficPolicy>,
}

#[derive(Clone, Copy)]
pub struct ConversionContext<'a> {
	pub config: &'a crate::Config,
	pub global_api_keys: &'a http::apikey::CompiledAPIKeys,
}

impl<'a> ConversionContext<'a> {
	pub(crate) fn as_policy_context(
		self,
		policy_key: impl std::fmt::Display,
	) -> AttachedPolicyContext<'a> {
		AttachedPolicyContext {
			oidc_policy_id: crate::http::oidc::PolicyId::policy(policy_key),
			ctx: self,
		}
	}
}

pub(crate) struct AttachedPolicyContext<'a> {
	oidc_policy_id: crate::http::oidc::PolicyId,
	ctx: ConversionContext<'a>,
}

async fn split_frontend_policies(
	key_prefix: &str,
	gateway: ListenerTarget,
	pol: LocalFrontendPolicies,
) -> Result<Vec<TargetedPolicy>, Error> {
	let mut pols = Vec::new();

	let mut add = |p: FrontendPolicy, name: &str| {
		let key = strng::format!("{key_prefix}/{name}");
		pols.push(TargetedPolicy {
			key: key.clone(),
			name: None,
			target: PolicyTarget::Gateway(gateway.clone()),
			creation_timestamp: 0,
			inheritance: Default::default(),
			policy: p.into(),
		});
	};
	let LocalFrontendPolicies {
		http,
		tls,
		tcp,
		network_authorization,
		network_ext_authz,
		substrate_egress_actor_resolution,
		proxy_protocol,
		connect,
		access_log,
		tracing,
	} = pol;
	if let Some(p) = http {
		p.validate()?;
		add(FrontendPolicy::HTTP(p), "http");
	}
	if let Some(p) = tls {
		add(FrontendPolicy::TLS(p), "tls");
	}
	if let Some(p) = tcp {
		add(FrontendPolicy::TCP(p), "tcp");
	}
	if let Some(p) = network_authorization {
		add(
			FrontendPolicy::NetworkAuthorization(p),
			"networkAuthorization",
		);
	}
	if let Some(p) = network_ext_authz {
		if !matches!(p.protocol, crate::http::ext_authz::Protocol::Http { .. }) {
			bail!("frontendPolicies.networkExtAuthz only supports protocol.http");
		}
		add(
			FrontendPolicy::NetworkExtAuthz(Arc::new(p.with_configured_cache_store())),
			"networkExtAuthz",
		);
	}
	if let Some(p) = substrate_egress_actor_resolution {
		add(
			FrontendPolicy::SubstrateEgressActorResolution(p),
			"substrateEgressActorResolution",
		);
	}
	if let Some(p) = proxy_protocol {
		add(FrontendPolicy::Proxy(p), "proxy");
	}
	if let Some(p) = connect {
		add(FrontendPolicy::Connect(p), "connect");
	}
	if let Some(mut p) = access_log {
		p.init_access_log_policy();
		add(FrontendPolicy::AccessLog(p), "accessLog");
	}
	if let Some(tracing_config) = tracing {
		// Build logging fields from attributes for lazy tracer creation
		let logging_fields = Arc::new(crate::telemetry::log::LoggingFields {
			remove: Arc::new(tracing_config.remove.iter().cloned().collect()),
			add: Arc::new(tracing_config.attributes.clone()),
		});

		add(
			FrontendPolicy::Tracing(Arc::new(crate::types::agent::TracingPolicy {
				config: tracing_config,
				fields: logging_fields,
				tracer: once_cell::sync::OnceCell::new(),
			})),
			"tracing",
		);
	}
	Ok(pols)
}
pub(crate) async fn split_policies(
	resources: &crate::resource_manager::ResourceFetcher,
	pol: FilterOrPolicy,
	attached: AttachedPolicyContext<'_>,
) -> Result<ResolvedPolicies, Error> {
	split_policies_for_target(resources, pol, attached, false).await
}

/// Like [`split_policies`], but when `backend_target` is true dual-role policy
/// types (transformations, header modifiers, etc.) become [`BackendTrafficPolicy`]
/// so top-level `policies` with `target.backend` apply via `as_backend()`.
pub(crate) async fn split_policies_for_target(
	resources: &crate::resource_manager::ResourceFetcher,
	pol: FilterOrPolicy,
	AttachedPolicyContext {
		oidc_policy_id,
		ctx,
	}: AttachedPolicyContext<'_>,
	backend_target: bool,
) -> Result<ResolvedPolicies, Error> {
	let mut resolved = ResolvedPolicies::default();
	let ResolvedPolicies {
		backend_policies,
		route_policies,
	} = &mut resolved;
	let FilterOrPolicy {
		request_header_modifier,
		response_header_modifier,
		request_redirect,
		url_rewrite,
		request_mirror,
		direct_response,
		cors,
		mcp_authorization,
		mcp_guardrails,
		mcp_authentication,
		a2a,
		ai,
		backend_tls,
		backend_tunnel,
		backend_auth,
		authorization,
		require_authentication,
		local_rate_limit,
		concurrency_limit,
		remote_rate_limit,
		jwt_auth,
		oidc: oidc_config,
		basic_auth,
		api_key,
		transformations,
		csrf,
		ext_authz,
		ext_proc,
		substrate_ingress,
		substrate_egress,
		buffer,
		compression,
		timeout,
		retry,
		delay,
	} = pol;
	if let Some(p) = request_header_modifier {
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::RequestHeaderModifier(p));
		} else {
			route_policies.push(TrafficPolicy::RequestHeaderModifier(RequestPolicy::single(
				p,
			)));
		}
	}
	if let Some(p) = response_header_modifier {
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::ResponseHeaderModifier(Arc::new(p)));
		} else {
			route_policies.push(TrafficPolicy::ResponseHeaderModifier(
				RequestPolicy::single(p),
			));
		}
	}
	if let Some(p) = request_redirect {
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::RequestRedirect(p));
		} else {
			route_policies.push(TrafficPolicy::RequestRedirect(RequestPolicy::single(p)));
		}
	}
	if let Some(p) = url_rewrite {
		route_policies.push(TrafficPolicy::UrlRewrite(RequestPolicy::single(p)));
	}
	if let Some(p) = request_mirror {
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::RequestMirror(vec![p]));
		} else {
			route_policies.push(TrafficPolicy::RequestMirror(vec![p]));
		}
	}

	// Filters
	if let Some(p) = direct_response {
		match &p {
			LocalExplicitOrConditional::Explicit(dr) => dr.validate()?,
			LocalExplicitOrConditional::Conditional(c) => {
				c.conditional.iter().try_for_each(|e| e.policy.validate())?
			},
		}
		route_policies.push(TrafficPolicy::DirectResponse(p.into_policy()?));
	}
	if let Some(p) = cors {
		route_policies.push(TrafficPolicy::CORS(RequestPolicy::single(p)));
	}

	// Backend policies
	if let Some(p) = mcp_authorization {
		backend_policies.push(BackendTrafficPolicy::McpAuthorization(p))
	}
	if let Some(p) = mcp_guardrails {
		for w in p.load_warnings() {
			tracing::warn!("{w}");
		}
		backend_policies.push(BackendTrafficPolicy::McpGuardrails(Arc::new(p)))
	}
	if let Some(p) = mcp_authentication {
		let authn: McpAuthentication = p.translate(resources).await?;
		route_policies.push(TrafficPolicy::JwtAuth(RequestPolicy::single(
			JwtAuthentication {
				jwt: authn.jwt_validator.as_ref().clone(),
				mcp: Some(authn),
			},
		)));
	}
	if let Some(p) = a2a {
		backend_policies.push(BackendTrafficPolicy::A2a(p))
	}
	if let Some(p) = backend_tls {
		backend_policies.push(BackendTrafficPolicy::BackendTLS(
			p.try_into(resources).await?,
		))
	}
	if let Some(p) = backend_tunnel {
		backend_policies.push(BackendTrafficPolicy::Tunnel(p))
	}
	if let Some(p) = backend_auth {
		backend_policies.push(BackendTrafficPolicy::BackendAuth(
			p.try_into(resources).await?,
		))
	}

	// Route policies (AI is dual-role when targeting a backend)
	if let Some(mut p) = ai {
		if let Some(guard) = &p.prompt_guard {
			guard.validate().map_err(anyhow::Error::msg)?;
		}
		p.compile_model_alias_patterns();
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::AI(Arc::new(p)));
		} else {
			route_policies.push(TrafficPolicy::AI(Arc::new(p)));
		}
	}
	if let Some(p) = jwt_auth {
		route_policies.push(TrafficPolicy::JwtAuth(RequestPolicy::single(
			JwtAuthentication {
				jwt: p.try_into(resources).await?,
				mcp: None,
			},
		)));
	}
	let api_key = api_key
		.map(|p| p.compile_with_globals(ctx.global_api_keys))
		.transpose()
		.with_context(|| format!("invalid apiKey policy on {}", oidc_policy_id.as_str()))?;
	let compiled_oidc = if let Some(oidc) = oidc_config {
		let Some(oidc_cookie_encoder) = ctx.config.oidc_cookie_encoder.as_ref() else {
			return Err(Error::msg(
				"OIDC_COOKIE_SECRET, config.oidc.cookieSecret or /var/run/secrets/agentgateway/oidc-cookie-key/key is required when oidc is configured",
			));
		};
		Some(TrafficPolicy::Oidc(RequestPolicy::single(
			crate::http::oidc::OidcAuthentication::Valid(Box::new(
				oidc
					.compile(resources, oidc_policy_id, oidc_cookie_encoder)
					.await?,
			)),
		)))
	} else {
		None
	};
	if let Some(p) = basic_auth {
		route_policies.push(TrafficPolicy::BasicAuth(RequestPolicy::single(
			p.try_into(resources).await?,
		)));
	}
	if let Some(api_key) = api_key {
		let budget_policy = &ctx.config.budget_policy;
		budget_policy.register(&api_key.users, ctx.config.database.is_some())?;
		route_policies.push(TrafficPolicy::APIKey(RequestPolicy::single(api_key)));
	}
	if let Some(p) = transformations {
		if backend_target {
			let LocalExplicitOrConditional::Explicit(cfg) = p else {
				bail!("conditional transformations are not supported on backend-targeted policies");
			};
			backend_policies.push(BackendTrafficPolicy::Transformation(Arc::new(cfg)));
		} else {
			route_policies.push(TrafficPolicy::Transformation(
				p.into_transformation_policy()?,
			));
		}
	}
	if let Some(p) = csrf {
		route_policies.push(TrafficPolicy::Csrf(RequestPolicy::single(p)))
	}
	if let Some(p) = authorization {
		if backend_target {
			backend_policies.push(BackendTrafficPolicy::Authorization(p));
		} else {
			route_policies.push(TrafficPolicy::Authorization(p));
		}
	}
	if let Some(auth) = require_authentication {
		if backend_target {
			bail!("requireAuthentication is not supported on backend-targeted policies");
		}
		route_policies.push(auth_policy(auth, None));
	}
	if let Some(p) = ext_authz {
		if backend_target {
			let LocalExplicitOrConditional::Explicit(cfg) = configure_ext_authz_cache_store(p)? else {
				bail!("conditional extAuthz is not supported on backend-targeted policies");
			};
			backend_policies.push(BackendTrafficPolicy::ExtAuthz(Arc::new(cfg)));
		} else {
			route_policies.push(TrafficPolicy::ExtAuthz(
				configure_ext_authz_cache_store(p)?.into_policy()?,
			));
		}
	}
	if let Some(p) = ext_proc {
		route_policies.push(TrafficPolicy::ExtProc(p.into_policy()?))
	}
	if let Some(p) = substrate_ingress {
		route_policies.push(TrafficPolicy::SubstrateIngress(RequestPolicy::single(p)))
	}
	if let Some(p) = substrate_egress {
		route_policies.push(TrafficPolicy::SubstrateEgress(RequestPolicy::single(p)))
	}
	if let Some(p) = local_rate_limit
		&& !p.is_empty()
	{
		route_policies.push(TrafficPolicy::LocalRateLimit(
			p.into_request_policy(crate::http::localratelimit::RateLimits)?,
		))
	}
	if let Some(p) = concurrency_limit
		&& !p.is_empty()
	{
		route_policies.push(TrafficPolicy::ConcurrencyLimit(
			p.into_request_policy(crate::http::concurrencylimit::ConcurrencyLimits)?,
		))
	}
	if let Some(p) = remote_rate_limit {
		route_policies.push(TrafficPolicy::RemoteRateLimit(p.into_policy()?))
	}

	// Traffic policies
	if let Some(p) = buffer {
		route_policies.push(TrafficPolicy::Buffer(RequestPolicy::single(p)));
	}
	if let Some(p) = compression {
		route_policies.push(TrafficPolicy::Compression(RequestPolicy::single(p)));
	}
	if let Some(p) = timeout {
		route_policies.push(TrafficPolicy::Timeout(p));
	}
	if let Some(p) = retry {
		route_policies.push(TrafficPolicy::Retry(p));
	}
	if let Some(p) = delay {
		route_policies.push(TrafficPolicy::Delay(p));
	}
	if let Some(oidc) = compiled_oidc {
		route_policies.push(oidc);
	}
	Ok(resolved)
}

async fn convert_udp_route(
	lr: LocalUDPRoute,
	idx: usize,
	listener_key: ListenerKey,
	resources: &crate::resource_manager::ResourceFetcher,
) -> anyhow::Result<(UDPRoute, Vec<BackendWithPolicies>)> {
	let LocalUDPRoute { mut name, backends } = lr;
	name
		.name
		.get_or_insert_with(|| strng::format!("udproute{idx}"));
	let tcp = LocalTCPRoute {
		name,
		hostnames: vec![],
		policies: None,
		backends: backends
			.into_iter()
			.map(|b| LocalTCPRouteBackend {
				weight: b.weight,
				backend: b.backend,
				policies: None,
			})
			.collect(),
	};
	let (route, _, backends) = convert_tcp_route(tcp, idx, listener_key, resources).await?;
	Ok((
		UDPRoute {
			key: route.key,
			name: route.name,
			backends: route.backends,
		},
		backends,
	))
}

async fn convert_tcp_route(
	lr: LocalTCPRoute,
	idx: usize,
	listener_key: ListenerKey,
	resources: &crate::resource_manager::ResourceFetcher,
) -> anyhow::Result<(TCPRoute, Vec<TargetedPolicy>, Vec<BackendWithPolicies>)> {
	let LocalTCPRoute {
		name,
		hostnames,
		policies,
		backends,
	} = lr;

	let route_name = name
		.name
		.unwrap_or_else(|| strng::format!("tcproute{}", idx));
	let namespace = name.namespace.unwrap_or_else(|| strng::new("default"));
	let key = strng::format!("{listener_key}/{namespace}/{route_name}");

	let external_policies = vec![];

	let mut backend_refs = Vec::new();
	let mut external_backends = Vec::new();
	for (idx, b) in backends.iter().enumerate() {
		let backend_key = strng::format!("{key}/backend{idx}");
		let be_name = local_name(backend_key.clone());
		let policies = b
			.policies
			.clone()
			.map(|p| async { p.translate(resources).await });
		let policies = match policies {
			Some(policies) => policies.await?,
			None => Vec::new(),
		};
		let bref = match &b.backend {
			LocalTCPBackend::Service { name, port } => BackendReference::Service {
				name: name.clone(),
				port: *port,
			},
			LocalTCPBackend::Backend(name) => BackendReference::Backend(local_backend_reference(name)),
			LocalTCPBackend::Invalid => BackendReference::Invalid,
			_ => BackendReference::Backend(strng::format!("/{}", backend_key)),
		};
		let maybe_backend = b.backend.as_backend(be_name.clone(), policies);
		let bref = TCPRouteBackendReference {
			weight: b.weight,
			backend: bref,
			inline_policies: Vec::new(),
		};
		backend_refs.push(bref);
		if let Some(be) = maybe_backend {
			external_backends.push(be);
		}
	}

	if let Some(pol) = policies {
		let TCPFilterOrPolicy { backend_tls } = pol;
		if let Some(p) = backend_tls {
			let backend_tls = BackendTrafficPolicy::BackendTLS(p.try_into(resources).await?);
			for br in backend_refs.iter_mut() {
				br.inline_policies.push(backend_tls.clone());
			}
		}
	}
	let route = TCPRoute {
		key,
		service_key: None,
		service_port: 0,
		name: RouteName {
			name: route_name,
			namespace,
			rule_name: None,
			kind: None,
		},
		hostnames,
		backends: backend_refs,
	};
	Ok((route, external_policies, external_backends))
}

// For most local backends we can just use `InlineBackend`. However, for MCP we allow `https://domain/path`
// which implies adding inline policies + parsing the path. So we need to use references.
fn mcp_to_simple_backend_and_ref(
	name: ResourceName,
	b: Target,
) -> (SimpleBackendReference, Option<Backend>) {
	let bref = SimpleBackendReference::Backend(name.to_string().into());
	let backend = SimpleLocalBackend::Opaque(b).as_backend(name);
	(bref, backend)
}

impl LocalTLSServerConfig {
	async fn into_server_tls_config_with_resources(
		self,
		dynamic_ca_cert_cache: crate::DynamicCaCertCacheConfig,
		resources: &crate::resource_manager::ResourceFetcher,
	) -> anyhow::Result<ServerTLSConfig> {
		// SPIFFE sources its identity from the Workload API, so it carries no cert/key/root files
		// and is selected by the `spiffe` field rather than `mode`.
		if let Some(spiffe) = self.spiffe.as_ref() {
			if self.cert.is_some() || self.key.is_some() || self.root.is_some() {
				anyhow::bail!("'spiffe' is mutually exclusive with 'cert'/'key'/'root'");
			}
			if self.mode != LocalTLSServerMode::Static {
				anyhow::bail!(
					"'spiffe' cannot be combined with tls.mode (SPIFFE sources its own identity)"
				);
			}
			// SPIFFE-sourced TLS uses its own negotiation profile; these knobs are not threaded into
			// the SPIFFE config builders, so reject them rather than silently ignoring them.
			if self.cipher_suites.is_some()
				|| self.min_tls_version.is_some()
				|| self.max_tls_version.is_some()
				|| self.key_exchange_groups.is_some()
			{
				anyhow::bail!(
					"'spiffe' cannot be combined with tls cipherSuites/minTLSVersion/maxTLSVersion/keyExchangeGroups"
				);
			}
			return Ok(ServerTLSConfig::spiffe(
				vec![b"h2".to_vec(), b"http/1.1".to_vec()],
				spiffe.additional_trust_domains.clone(),
			));
		}
		let cert_pem = resources
			.fetch(crate::resource_manager::ResourceRef::File(
				self
					.cert
					.ok_or_else(|| anyhow::anyhow!("tls requires 'cert' (or 'spiffe')"))?,
			))
			.await?
			.to_vec();
		let key_pem = resources
			.fetch(crate::resource_manager::ResourceRef::File(
				self
					.key
					.ok_or_else(|| anyhow::anyhow!("tls requires 'key' (or 'spiffe')"))?,
			))
			.await?
			.to_vec();
		let root_pem = match self.root {
			Some(root) => Some(
				resources
					.fetch(crate::resource_manager::ResourceRef::File(root))
					.await?
					.to_vec(),
			),
			None => None,
		};
		match self.mode {
			LocalTLSServerMode::Static => ServerTLSConfig::from_pem_with_profile(
				cert_pem,
				key_pem,
				root_pem,
				vec![b"h2".to_vec(), b"http/1.1".to_vec()],
				self.min_tls_version.map(Into::into),
				self.max_tls_version.map(Into::into),
				self.cipher_suites,
				self.key_exchange_groups,
				false,
			),
			LocalTLSServerMode::DynamicCa => {
				if root_pem.is_some() {
					anyhow::bail!("tls.root is not supported with tls.mode=dynamicCa")
				}
				super::dynamic_ca_cert::build_dynamic_ca_tls_config_with_profile(
					cert_pem,
					key_pem,
					vec![b"h2".to_vec(), b"http/1.1".to_vec()],
					self.min_tls_version.map(Into::into),
					self.max_tls_version.map(Into::into),
					self.cipher_suites,
					self.key_exchange_groups,
					dynamic_ca_cert_cache,
				)
			},
		}
	}
}

pub fn local_name(name: Strng) -> ResourceName {
	ResourceName::new(name, "".into())
}

/// Local config backend references are written as bare names (`backend: my-backend`),
/// but backend store keys render as `namespace/name` (see `Backend::name`), and
/// top-level backends are registered with an empty namespace, yielding `/my-backend`.
/// Normalize a bare reference to that empty-namespace key; references that already
/// carry a namespace prefix (`namespace/name` or `/name`) pass through unchanged.
fn local_backend_reference(name: &Strng) -> BackendKey {
	if name.as_str().contains('/') {
		name.clone()
	} else {
		strng::format!("/{}", name)
	}
}

pub fn de_from_local_backend_policy<'de: 'a, 'a, D>(
	deserializer: D,
) -> Result<Vec<BackendTrafficPolicy>, D::Error>
where
	D: Deserializer<'de>,
{
	let s = SimpleLocalBackendPolicies::deserialize(deserializer)?;
	translate_simple_backend_policies(s).map_err(serde::de::Error::custom)
}

fn translate_simple_backend_policies(
	simple: SimpleLocalBackendPolicies,
) -> anyhow::Result<Vec<BackendTrafficPolicy>> {
	// Serde hooks cannot take arguments; the fetcher comes from the enclosing parse.
	// Not ideal but greatly simplifies the code
	let resources = crate::resource_manager::parse_fetcher();
	futures::executor::block_on(
		LocalBackendPolicies {
			simple,
			..Default::default()
		}
		.translate(&resources),
	)
}

/// Backend policies for an HTTP callout that supports retries: the simple backend policies
/// plus `retry`.
#[apply(schema_de!)]
#[derive(Default)]
pub struct CalloutLocalBackendPolicies {
	#[serde(flatten)]
	pub simple: SimpleLocalBackendPolicies,
	/// Retry the callout. Each attempt has its own request timeout, so a callout that keeps
	/// timing out can take `(attempts + 1) × timeout` plus backoffs. Retries multiply with route
	/// retries, since each route attempt re-runs its callouts.
	#[serde(default)]
	pub retry: Option<retry::Policy>,
}

impl<'de> Deserialize<'de> for crate::types::agent::RetryableBackendPolicies {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let CalloutLocalBackendPolicies { simple, retry } =
			CalloutLocalBackendPolicies::deserialize(deserializer)?;
		let policies = translate_simple_backend_policies(simple).map_err(serde::de::Error::custom)?;
		Ok(Self::new(policies, retry.map(Arc::new)))
	}
}

#[cfg(test)]
mod expand_env_tests {
	use super::{expand_env, strip_yaml_comments};

	struct ScopedEnvVar(&'static str);

	impl ScopedEnvVar {
		fn set(key: &'static str, value: &str) -> Self {
			unsafe {
				std::env::set_var(key, value);
			}
			Self(key)
		}

		fn unset(key: &'static str) -> Self {
			unsafe {
				std::env::remove_var(key);
			}
			Self(key)
		}
	}

	impl Drop for ScopedEnvVar {
		fn drop(&mut self) {
			unsafe {
				std::env::remove_var(self.0);
			}
		}
	}

	#[test]
	fn skips_full_line_and_inline_yaml_comments() {
		let yaml = "\
# yaml-language-server: $schema=https://agentgateway.dev/schema/config
# apiKey: \"$AGENTGATEWAY_UNSET_COMMENT_VAR\"
llm:
  port: 3000 # fallback: $AGENTGATEWAY_UNSET_INLINE_VAR
  note: don't break # $AGENTGATEWAY_UNSET_APOSTROPHE_VAR
";
		let expanded = expand_env(yaml).expect("comments with unset vars should not fail");
		assert!(!expanded.contains("AGENTGATEWAY_UNSET"));
		assert!(expanded.contains("port: 3000"));
		assert!(expanded.contains("note: don't break"));
	}

	#[test]
	fn preserves_hash_in_quotes_urls_and_block_scalars() {
		let _guard = crate::config::lock_env_for_tests();
		let _var = ScopedEnvVar::set("AGENTGATEWAY_TEST_SET_VAR", "ok");
		let yaml = "\
a: \"prefix # $AGENTGATEWAY_TEST_SET_VAR \\\"quoted\\\"\" # $AGENTGATEWAY_UNSET_AFTER_DOUBLE
b: 'it''s # $AGENTGATEWAY_TEST_SET_VAR' # $AGENTGATEWAY_UNSET_AFTER_SINGLE
url: http://127.0.0.1:9001/v1#frag
body: | # $AGENTGATEWAY_UNSET_HEADER_COMMENT
  # literal hash inside block scalar: $AGENTGATEWAY_TEST_SET_VAR
items:
  - body: |
      # sequence block scalar: $AGENTGATEWAY_TEST_SET_VAR
    other: 1 # $AGENTGATEWAY_UNSET_SIBLING
next: 1 # $AGENTGATEWAY_UNSET_AFTER_BLOCK
";
		let expanded = expand_env(yaml).expect("valid env expansion should succeed");
		assert!(expanded.contains("a: \"prefix # ok \\\"quoted\\\"\""));
		assert!(expanded.contains("b: 'it''s # ok'"));
		assert!(expanded.contains("url: http://127.0.0.1:9001/v1#frag"));
		assert!(expanded.contains("  # literal hash inside block scalar: ok"));
		assert!(expanded.contains("      # sequence block scalar: ok"));
		assert!(expanded.contains("    other: 1 "));
		assert!(!expanded.contains("AGENTGATEWAY_UNSET"));
	}

	#[test]
	fn errors_on_uncommented_unset_env_var() {
		let _guard = crate::config::lock_env_for_tests();
		let _var = ScopedEnvVar::unset("AGENTGATEWAY_UNSET_REAL_VAR");
		let yaml = "config:\n  network: \"$AGENTGATEWAY_UNSET_REAL_VAR\"\n";
		let err = expand_env(yaml).expect_err("uncommented unset env var should still fail");
		assert!(
			err.to_string().contains("environment variable not found"),
			"unexpected error: {err}"
		);
	}

	#[test]
	fn parse_config_ignores_unset_vars_in_comments() {
		let yaml = "\
# Example: apiKey: \"$AGENTGATEWAY_UNSET_PARSE_CONFIG_VAR\"
config: {}
";
		crate::config::parse_config(yaml.to_string(), None)
			.expect("parse_config should ignore unset env vars inside YAML comments");
	}

	#[test]
	fn preserves_crlf_line_endings() {
		let input = "# $UNSET\r\nport: 3000 # $UNSET2\r\n";
		assert_eq!(strip_yaml_comments(input), "\r\nport: 3000 \r\n");
	}
}
