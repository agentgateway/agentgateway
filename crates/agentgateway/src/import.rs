//! Import external gateway configuration into standalone agentgateway configuration.
//!
//! Importers normalize source-specific configuration into [`ImportPlan`]. The shared
//! emitter then produces and validates agentgateway configuration, keeping source
//! adapters independent from the target configuration format.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// LiteLLM's `ROUTER_MAX_FALLBACKS`, the recursion depth cap for fallback attempts.
const DEFAULT_MAX_FALLBACKS: usize = 5;

/// A source-specific configuration adapter.
pub trait ConfigImporter: Send + Sync {
	fn source(&self) -> &'static str;
	fn import(&self, input: &str) -> anyhow::Result<ImportPlan>;
}

/// Source-neutral representation consumed by the agentgateway configuration emitter.
#[derive(Debug, Default)]
pub struct ImportPlan {
	pub providers: Vec<ImportedProvider>,
	pub models: Vec<ImportedModel>,
	pub routes: IndexMap<String, ImportedRoute>,
	pub aliases: IndexMap<String, String>,
	pub findings: Vec<ImportFinding>,
	/// Outlier-detection policy applied to emitted model backends that do not override it. Populated from
	/// source-wide health settings (for example LiteLLM `router_settings.cooldown_time`).
	pub model_health: Option<Value>,
}

#[derive(Debug)]
pub struct ImportedProvider {
	pub name: String,
	pub provider: String,
	pub params: Map<String, Value>,
	pub request_headers: IndexMap<String, String>,
}

#[derive(Debug)]
pub enum ImportedModelProvider {
	Inline(String),
	Reference(String),
}

#[derive(Debug)]
pub struct ImportedModel {
	pub name: String,
	pub provider: ImportedModelProvider,
	pub params: Map<String, Value>,
	pub defaults: Map<String, Value>,
	pub request_headers: IndexMap<String, String>,
	pub request_headers_override_defaults: bool,
	/// Backend authentication emitted as the model's `auth`. When unset, the provider default applies.
	pub auth: Option<Value>,
	pub weight: usize,
	/// False when the deployment overrides source-wide health settings, so
	/// [`ImportPlan::model_health`] is not applied to it.
	pub inherits_model_health: bool,
}

#[derive(Debug, Default)]
pub struct ImportedRoute {
	pub targets: Vec<String>,
	pub fallback_groups: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportStatus {
	Exact,
	Approximate,
	Manual,
	Unsupported,
}

impl ImportStatus {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Exact => "exact",
			Self::Approximate => "approximate",
			Self::Manual => "manual",
			Self::Unsupported => "unsupported",
		}
	}
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportFinding {
	pub source_path: String,
	pub status: ImportStatus,
	pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
	pub source: String,
	pub config: Value,
	pub findings: Vec<ImportFinding>,
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
	pub database_url: String,
}

impl Default for ImportOptions {
	fn default() -> Self {
		Self {
			database_url: "sqlite://data.db".to_string(),
		}
	}
}

pub fn available_sources() -> Vec<&'static str> {
	importers()
		.iter()
		.map(|importer| importer.source())
		.collect()
}

pub fn import_config(source: &str, input: &str) -> anyhow::Result<ImportResult> {
	import_config_with_options(source, input, &ImportOptions::default())
}

pub fn import_config_with_options(
	source: &str,
	input: &str,
	options: &ImportOptions,
) -> anyhow::Result<ImportResult> {
	let importer = importers()
		.into_iter()
		.find(|importer| importer.source().eq_ignore_ascii_case(source))
		.ok_or_else(|| {
			anyhow::anyhow!(
				"unsupported import source {source:?}; supported sources: {}",
				available_sources().join(", ")
			)
		})?;
	let plan = importer.import(input)?;
	emit(importer.source(), plan, options)
}

fn importers() -> Vec<Box<dyn ConfigImporter>> {
	vec![Box::new(LiteLlmImporter)]
}

fn emit(source: &str, plan: ImportPlan, options: &ImportOptions) -> anyhow::Result<ImportResult> {
	let ImportPlan {
		providers,
		models,
		routes,
		aliases,
		findings,
		model_health,
	} = plan;
	let model_by_name: HashMap<_, _> = models
		.iter()
		.map(|model| (model.name.as_str(), model))
		.collect();
	let internal_names = models
		.iter()
		.map(|model| model.name.as_str())
		.collect::<HashSet<_>>();
	let direct_model_names = routes
		.iter()
		.filter_map(|(public_name, route)| {
			let [target] = route.targets.as_slice() else {
				return None;
			};
			if !route.fallback_groups.is_empty()
				|| (internal_names.contains(public_name.as_str()) && public_name != target)
			{
				return None;
			}
			Some((target.clone(), public_name.clone()))
		})
		.collect::<HashMap<_, _>>();
	let emitted_models = models
		.iter()
		.map(|model| {
			let direct_name = direct_model_names.get(&model.name);
			let mut value = Map::new();
			value.insert(
				"name".to_string(),
				json!(direct_name.unwrap_or(&model.name)),
			);
			if direct_name.is_none() {
				value.insert("visibility".to_string(), json!("internal"));
			}
			let provider = match &model.provider {
				ImportedModelProvider::Inline(provider) => json!(provider),
				ImportedModelProvider::Reference(reference) => {
					json!({"reference": reference})
				},
			};
			value.insert("provider".to_string(), provider);
			value.insert("params".to_string(), Value::Object(model.params.clone()));
			if !model.defaults.is_empty() {
				value.insert(
					"defaults".to_string(),
					Value::Object(model.defaults.clone()),
				);
			}
			if model.request_headers_override_defaults || !model.request_headers.is_empty() {
				value.insert(
					"requestHeaders".to_string(),
					json!({"set": model.request_headers}),
				);
			}
			if let Some(auth) = &model.auth {
				value.insert("auth".to_string(), auth.clone());
			}
			if model.inherits_model_health
				&& let Some(health) = &model_health
			{
				value.insert("health".to_string(), health.clone());
			}
			Value::Object(value)
		})
		.collect::<Vec<_>>();

	let mut virtual_models = Vec::new();
	for (name, route) in &routes {
		if route.targets.is_empty() {
			continue;
		}
		if let [target] = route.targets.as_slice()
			&& direct_model_names.get(target) == Some(name)
		{
			continue;
		}
		let routing = route_routing(route, &model_by_name, &direct_model_names);
		virtual_models.push(json!({"name": name, "routing": routing}));
	}
	for (alias, target) in aliases {
		let Some(route) = routes.get(&target) else {
			continue;
		};
		if route.targets.is_empty() {
			continue;
		}
		let routing = route_routing(route, &model_by_name, &direct_model_names);
		virtual_models.push(json!({"name": alias, "routing": routing}));
	}

	let mut config = crate::types::local::default_standalone_config(&options.database_url);
	let mut llm = Map::from_iter([
		("gateways".to_string(), json!("default")),
		("models".to_string(), Value::Array(emitted_models)),
	]);
	if !providers.is_empty() {
		let providers = providers
			.into_iter()
			.map(|provider| {
				let mut value = Map::from_iter([
					("name".to_string(), json!(provider.name)),
					("provider".to_string(), json!(provider.provider)),
					("params".to_string(), Value::Object(provider.params)),
				]);
				if !provider.request_headers.is_empty() {
					value.insert(
						"defaults".to_string(),
						json!({
							"requestHeaders": {"set": provider.request_headers}
						}),
					);
				}
				Value::Object(value)
			})
			.collect();
		llm.insert("providers".to_string(), Value::Array(providers));
	}
	if !virtual_models.is_empty() {
		llm.insert("virtualModels".to_string(), Value::Array(virtual_models));
	}
	config
		.as_object_mut()
		.expect("default standalone config must be an object")
		.insert("llm".to_string(), Value::Object(llm));
	let mut validated = config.clone();
	// GCP credential files are read when the gateway loads the configuration, not where it is imported.
	if let Some(models) = validated
		.pointer_mut("/llm/models")
		.and_then(Value::as_array_mut)
	{
		for model in models {
			if let Some(gcp) = model
				.pointer_mut("/auth/gcp")
				.and_then(Value::as_object_mut)
			{
				gcp.remove("credential");
			}
		}
	}
	let yaml = crate::yaml::to_string(&validated)?;
	let _: crate::types::local::LocalConfig =
		crate::yaml::from_str(&yaml).context("generated agentgateway configuration is invalid")?;
	Ok(ImportResult {
		source: source.to_string(),
		config,
		findings,
	})
}

fn route_routing(
	route: &ImportedRoute,
	model_by_name: &HashMap<&str, &ImportedModel>,
	direct_model_names: &HashMap<String, String>,
) -> Value {
	if route.fallback_groups.is_empty() {
		let targets = route
			.targets
			.iter()
			.map(|target| {
				let weight = model_by_name.get(target.as_str()).map_or(1, |m| m.weight);
				let target = direct_model_names.get(target).unwrap_or(target);
				json!({"model": target, "weight": weight})
			})
			.collect::<Vec<_>>();
		json!({"weighted": {"targets": targets}})
	} else {
		let mut targets = route
			.targets
			.iter()
			.map(|target| {
				let target = direct_model_names.get(target).unwrap_or(target);
				json!({"model": target, "priority": 0})
			})
			.collect::<Vec<_>>();
		for (priority, fallback_group) in route.fallback_groups.iter().enumerate() {
			for fallback in fallback_group {
				let fallback = direct_model_names.get(fallback).unwrap_or(fallback);
				targets.push(json!({"model": fallback, "priority": priority + 1}));
			}
		}
		json!({"failover": {"targets": targets}})
	}
}

struct LiteLlmImporter;

#[derive(Debug, Deserialize)]
struct LiteLlmConfig {
	#[serde(default)]
	model_list: Vec<LiteLlmModel>,
	#[serde(default)]
	credential_list: Vec<Value>,
	#[serde(default)]
	router_settings: Map<String, Value>,
	#[serde(default)]
	litellm_settings: Map<String, Value>,
	#[serde(default)]
	general_settings: Map<String, Value>,
	#[serde(default)]
	environment_variables: Map<String, Value>,
	#[serde(flatten)]
	other: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct LiteLlmModel {
	model_name: String,
	#[serde(default)]
	litellm_params: Map<String, Value>,
	#[serde(default)]
	model_info: Map<String, Value>,
	#[serde(flatten)]
	other: Map<String, Value>,
}

#[derive(Debug)]
struct LiteLlmCredential {
	name: String,
	source_path: String,
	provider_hint: Option<String>,
	params: Map<String, Value>,
	upstream_headers: LiteLlmUpstreamHeaders,
	vertex_credentials: LiteLlmVertexCredentials,
	vertex_ai_credentials: Option<LiteLlmVertexAlias>,
}

/// A `vertex_ai_credentials` value set next to `vertex_credentials`. LiteLLM reads it only for a
/// model whose empty `vertex_credentials` keeps the credential's own out.
#[derive(Debug)]
struct LiteLlmVertexAlias {
	credentials: LiteLlmVertexCredentials,
	/// Describes the alias once a model reads it; until then it is reported as ignored.
	finding: ImportFinding,
}

/// The Google identity a LiteLLM Vertex AI deployment authenticates with.
#[derive(Debug, Clone)]
enum LiteLlmVertexCredentials {
	/// No credentials are configured, so the process's application default credentials apply.
	Unset,
	/// A credential file path, from `field`.
	File { path: String, field: &'static str },
	/// Credentials from `field` that cannot be emitted without copying secrets or changing identity.
	Rejected { field: &'static str },
	/// The credentials the referenced credential supplies are unknown for `reason`; `field` is the
	/// field it is known to set.
	Unresolved {
		reason: &'static str,
		field: Option<&'static str>,
	},
}

impl LiteLlmVertexCredentials {
	fn field(&self) -> Option<&'static str> {
		match self {
			Self::Unset => None,
			Self::Unresolved { field, .. } => *field,
			Self::File { field, .. } | Self::Rejected { field } => Some(field),
		}
	}
}

#[derive(Debug, Default)]
struct LiteLlmUpstreamHeaders {
	organization: LiteLlmOrganization,
	extra_headers: LiteLlmExtraHeaders,
}

impl LiteLlmUpstreamHeaders {
	fn any_present(&self) -> bool {
		self.organization.present || self.extra_headers.present
	}
}

#[derive(Debug, Default)]
struct LiteLlmOrganization {
	present: bool,
	value: Option<String>,
}

#[derive(Debug, Default)]
struct LiteLlmExtraHeaders {
	present: bool,
	values: IndexMap<String, String>,
	exact_findings: Vec<ImportFinding>,
}

#[derive(Debug)]
struct LiteLlmCredentials {
	entries: IndexMap<String, LiteLlmCredential>,
	ambiguous: HashSet<String>,
	/// Duplicated names with a definition that sets `vertex_credentials`.
	ambiguous_vertex_credentials: HashSet<String>,
	used: HashSet<String>,
	emitted: HashMap<(String, String), String>,
	reported_request_headers: HashSet<String>,
	reported_organization_providers: HashSet<(String, String)>,
}

impl ConfigImporter for LiteLlmImporter {
	fn source(&self) -> &'static str {
		"litellm"
	}

	fn import(&self, input: &str) -> anyhow::Result<ImportPlan> {
		let config: LiteLlmConfig =
			crate::yaml::from_str(input).context("invalid LiteLLM configuration")?;
		if config.model_list.is_empty() {
			bail!("LiteLLM configuration does not contain any model_list entries");
		}

		let mut plan = ImportPlan::default();
		let mut credentials = LiteLlmCredentials::parse(config.credential_list, &mut plan.findings);
		let use_rpm_weights = match config.router_settings.get("routing_strategy") {
			None => true,
			Some(Value::String(strategy)) => strategy == "simple-shuffle",
			Some(_) => false,
		};
		let mut counts = HashMap::<String, usize>::new();
		for (index, model) in config.model_list.into_iter().enumerate() {
			let source_path = format!("model_list[{index}]");
			let deployment = counts.entry(model.model_name.clone()).or_default();
			*deployment += 1;
			let internal_name = imported_model_name(self.source(), &model.model_name, *deployment);
			let Some(LiteLlmImportedModel {
				public_name,
				model: mut imported,
				credential_name,
				upstream_headers: model_upstream_headers,
				vertex_credentials,
				empty_vertex_credentials,
				empty_vertex_ai_credentials,
			}) = import_litellm_model(
				internal_name.clone(),
				model,
				&source_path,
				use_rpm_weights,
				&mut plan.findings,
			)
			else {
				continue;
			};
			let is_vertex = matches!(&imported.provider, ImportedModelProvider::Inline(provider) if provider == "vertex");
			let model_field = vertex_credentials.field();
			let vertex_credentials = match &credential_name {
				Some(credential_name) if is_vertex => {
					let shared = credentials.vertex_credentials(credential_name);
					let shared_alias = credentials.vertex_ai_credentials(credential_name);
					let keeps_out_shared =
						empty_vertex_credentials && shared.field() == Some("vertex_credentials");
					let resolved = resolve_litellm_vertex_credentials(
						vertex_credentials,
						empty_vertex_credentials,
						empty_vertex_ai_credentials,
						shared,
						shared_alias,
					);
					if keeps_out_shared && resolved.field().is_some() {
						let consequence = match shared_alias {
							// With no alias of its own the model reads the credential's, which is
							// then no longer ignored.
							Some(alias) if model_field.is_none() => {
								if let Some(finding) = plan
									.findings
									.iter_mut()
									.find(|finding| finding.source_path == alias.finding.source_path)
								{
									*finding = alias.finding.clone();
								}
								", so this model uses vertex_ai_credentials from that credential"
							},
							_ => "; that value was not used for this model",
						};
						plan.findings.push(ImportFinding {
							source_path: format!("{source_path}.litellm_params.vertex_credentials"),
							status: ImportStatus::Manual,
							message: format!(
								"LiteLLM keeps this empty value instead of vertex_credentials from credential {credential_name:?}{consequence}"
							),
						});
					}
					if let Some(model_field) = model_field
						&& resolved.field() != Some(model_field)
					{
						let ignored = format!("{source_path}.litellm_params.{model_field}");
						if let Some(finding) = plan
							.findings
							.iter_mut()
							.find(|finding| finding.source_path == ignored)
						{
							finding.status = ImportStatus::Manual;
							finding.message = if matches!(resolved, LiteLlmVertexCredentials::Unresolved { .. }) {
								format!(
									"Duplicated credential {credential_name:?} sets vertex_credentials, which LiteLLM reads before this value; this value was not mapped"
								)
							} else {
								format!(
									"LiteLLM uses vertex_credentials from credential {credential_name:?} over this value; this value was ignored"
								)
							};
						}
					}
					resolved
				},
				_ => vertex_credentials,
			};
			if let LiteLlmVertexCredentials::Rejected { field } = vertex_credentials {
				// A rejected model-level value is already reported on its own field.
				if model_field != Some(field) {
					plan.findings.push(ImportFinding {
						source_path: format!("{source_path}.litellm_params.litellm_credential_name"),
						status: ImportStatus::Manual,
						message: "The referenced LiteLLM credential holds Vertex AI credentials that cannot be mapped safely; the model was not emitted".to_string(),
					});
				}
				continue;
			}
			if let (LiteLlmVertexCredentials::Unresolved { reason, .. }, Some(credential_name)) =
				(&vertex_credentials, &credential_name)
			{
				plan.findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.litellm_credential_name"),
					status: ImportStatus::Unsupported,
					message: format!(
						"LiteLLM credential {credential_name:?} is {reason}, so the Vertex AI credentials for this model are unknown; the model was not emitted"
					),
				});
				continue;
			}
			// The native loader requires `vertexProject`. A model gets it from its own parameters or,
			// for the ones it leaves out, from the credential it references. LiteLLM treats a null
			// `vertex_project` as left out and an empty string as set, but neither as a project.
			if is_vertex {
				imported
					.params
					.retain(|param, value| param != "vertexProject" || !value.is_null());
			}
			let vertex_project = imported
				.params
				.get("vertexProject")
				.or_else(|| credentials.param(credential_name.as_deref()?, "vertexProject"));
			if is_vertex
				&& vertex_project.is_none_or(|project| project.is_null() || project.as_str() == Some(""))
			{
				// The model's own credential file is reported as mapped, which no longer holds.
				if let Some(model_field) = model_field
					&& vertex_credentials.field() == Some(model_field)
				{
					let mapped = format!("{source_path}.litellm_params.{model_field}");
					if let Some(finding) = plan
						.findings
						.iter_mut()
						.find(|finding| finding.source_path == mapped)
					{
						finding.status = ImportStatus::Manual;
						finding.message =
							"Vertex AI credential file was not mapped because the model was not emitted"
								.to_string();
					}
				}
				plan.findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.vertex_project"),
					status: ImportStatus::Manual,
					message: "agentgateway requires vertexProject and, unlike LiteLLM, does not read it from a credential file or the environment. Set it by adding vertex_project to the model or its credential and importing again. The model was not emitted".to_string(),
				});
				continue;
			}
			plan.findings.push(ImportFinding {
				source_path: source_path.clone(),
				status: ImportStatus::Exact,
				message: format!("Imported model deployment for {public_name}"),
			});
			if let Some(credential_name) = credential_name {
				credentials.apply(
					self.source(),
					&source_path,
					&credential_name,
					&model_upstream_headers,
					&mut imported,
					&mut plan,
				);
			}
			match vertex_credentials {
				LiteLlmVertexCredentials::File { path, .. } => {
					imported.auth = Some(json!({"gcp": {"credential": {"file": path}}}));
				},
				LiteLlmVertexCredentials::Unset if is_vertex => plan.findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.vertex_credentials"),
					status: ImportStatus::Approximate,
					message: "No Vertex AI credentials are configured, so agentgateway uses its application default credentials; LiteLLM would first use VERTEXAI_CREDENTIALS from its environment".to_string(),
				}),
				_ => {},
			}
			plan
				.routes
				.entry(public_name)
				.or_default()
				.targets
				.push(internal_name);
			plan.models.push(imported);
		}
		credentials.report_unused(&mut plan.findings);

		let fallbacks = config
			.router_settings
			.get("fallbacks")
			.map(|fallbacks| ("router_settings.fallbacks", fallbacks))
			.or_else(|| {
				config
					.litellm_settings
					.get("fallbacks")
					.map(|fallbacks| ("litellm_settings.fallbacks", fallbacks))
			});
		if let Some((source_path, fallbacks)) = fallbacks {
			apply_fallbacks(fallbacks, source_path, &mut plan);
		}
		if let Some(aliases) = config.router_settings.get("model_group_alias") {
			apply_model_group_aliases(aliases, &mut plan);
		}

		let router_default_fallbacks = config.router_settings.get("default_fallbacks");
		let litellm_default_fallbacks = config.litellm_settings.get("default_fallbacks");
		if router_default_fallbacks.is_some() && litellm_default_fallbacks.is_some() {
			plan.findings.push(ImportFinding {
				source_path: "litellm_settings.default_fallbacks".to_string(),
				status: ImportStatus::Manual,
				message:
					"litellm_settings.default_fallbacks is shadowed by router_settings.default_fallbacks; the router_settings value was applied"
						.to_string(),
			});
		}
		let default_fallbacks = router_default_fallbacks
			.map(|default_fallbacks| ("router_settings.default_fallbacks", default_fallbacks))
			.or_else(|| {
				litellm_default_fallbacks
					.map(|default_fallbacks| ("litellm_settings.default_fallbacks", default_fallbacks))
			});
		let max_fallbacks = config
			.router_settings
			.get("max_fallbacks")
			.and_then(Value::as_u64)
			.map(|max_fallbacks| max_fallbacks as usize)
			.unwrap_or(DEFAULT_MAX_FALLBACKS);
		let mut removed_fallback_targets = false;
		if max_fallbacks == 0 {
			// LiteLLM raises before attempting any fallback group, so no failover survives, not even
			// the explicitly configured groups applied above.
			for route in plan.routes.values_mut() {
				if !route.fallback_groups.is_empty() {
					route.fallback_groups = Vec::new();
					removed_fallback_targets = true;
				}
			}
		}
		if let Some((source_path, default_fallbacks)) = default_fallbacks {
			apply_default_fallbacks(
				default_fallbacks,
				source_path,
				fallbacks.map(|(_, fallbacks)| fallbacks),
				max_fallbacks,
				&mut plan,
			);
		}

		if let Some(strategy) = config.router_settings.get("routing_strategy") {
			let (status, message) = match strategy.as_str() {
				Some("simple-shuffle") => (
					ImportStatus::Approximate,
					"Approximated LiteLLM simple-shuffle with generated agentgateway routing; RPM is used only by weighted routes"
						.to_string(),
				),
				Some(strategy) => (
					ImportStatus::Unsupported,
					format!(
						"LiteLLM routing strategy {strategy:?} is not preserved; generated routes use equal weights or priority failover"
					),
				),
				None => (
					ImportStatus::Manual,
					"Routing strategy must be a string and was not preserved".to_string(),
				),
			};
			plan.findings.push(ImportFinding {
				source_path: "router_settings.routing_strategy".to_string(),
				status,
				message,
			});
		}
		apply_litellm_health(&config.router_settings, &mut plan);
		for (setting, value) in &config.router_settings {
			let source_path = format!("router_settings.{setting}");
			if setting == "cache_responses" {
				report_litellm_response_cache(&mut plan.findings, &source_path, value);
				continue;
			}
			let cache_message = match setting.as_str() {
				"redis_url" | "redis_host" | "redis_port" | "redis_password" | "redis_db"
				| "cache_kwargs" => Some(
					"LiteLLM router Redis coordination settings were not emitted; review shared routing, cooldown, and usage state separately from response caching. These settings can also configure the backend when router response caching is enabled",
				),
				"caching_groups" => Some(
					"LiteLLM response-cache sharing across model groups was not preserved; review cache-key isolation when configuring response caching manually",
				),
				_ => None,
			};
			if let Some(message) = cache_message {
				report_litellm_cache_value(
					&mut plan.findings,
					&source_path,
					value,
					ImportStatus::Manual,
					message,
				);
				continue;
			}
			match setting.as_str() {
				"fallbacks"
				| "routing_strategy"
				| "model_group_alias"
				| "default_fallbacks"
				| "allowed_fails"
				| "allowed_fails_policy"
				| "cooldown_time"
				| "disable_cooldowns" => continue,
				"max_fallbacks" => {
					let (status, message) = match config.router_settings.get(setting).and_then(Value::as_u64)
					{
						None => (
							ImportStatus::Manual,
							"max_fallbacks must be a non-negative integer; the LiteLLM default of 5 was assumed"
								.to_string(),
						),
						Some(0) if removed_fallback_targets => (
							ImportStatus::Exact,
							"max_fallbacks: 0 disables LiteLLM fallbacks; emitted failover targets were removed"
								.to_string(),
						),
						Some(0) => (
							ImportStatus::Exact,
							"max_fallbacks: 0 disables LiteLLM fallbacks".to_string(),
						),
						Some(_) if default_fallbacks.is_none() => (
							ImportStatus::Manual,
							"No automatic mapping is available; review this router setting".to_string(),
						),
						Some(_) => (
							ImportStatus::Exact,
							"max_fallbacks bounds the flattened failover chain length".to_string(),
						),
					};
					plan.findings.push(ImportFinding {
						source_path: format!("router_settings.{setting}"),
						status,
						message,
					});
				},
				"context_window_fallbacks" | "content_policy_fallbacks" => {
					plan.findings.push(ImportFinding {
						source_path: format!("router_settings.{setting}"),
						status: ImportStatus::Manual,
						message: format!(
							"LiteLLM {setting} is conditional on specific error types and cannot be represented by agentgateway's unconditional priority failover; configure equivalent behavior manually"
						),
					});
				},
				_ => {
					plan.findings.push(ImportFinding {
						source_path: format!("router_settings.{setting}"),
						status: ImportStatus::Manual,
						message: "No automatic mapping is available; review this router setting".to_string(),
					});
				},
			}
		}
		for (section, values) in [
			("general_settings", &config.general_settings),
			("environment_variables", &config.environment_variables),
		] {
			for setting in values.keys() {
				if setting == "database_url"
					|| (section == "environment_variables" && setting == "DATABASE_URL")
				{
					report_litellm_database(&mut plan.findings, &format!("{section}.{setting}"));
					continue;
				}
				plan.findings.push(ImportFinding {
					source_path: format!("{section}.{setting}"),
					status: ImportStatus::Manual,
					message: "Requires manual review and was not emitted".to_string(),
				});
			}
		}
		for (setting, value) in &config.litellm_settings {
			if matches!(setting.as_str(), "fallbacks" | "default_fallbacks") {
				continue;
			}
			if setting == "cache" {
				report_litellm_response_cache(&mut plan.findings, "litellm_settings.cache", value);
				continue;
			}
			if setting == "cache_params" {
				report_litellm_cache_params(&mut plan.findings, value);
				continue;
			}
			if setting == "database_url" {
				report_litellm_database(&mut plan.findings, &format!("litellm_settings.{setting}"));
				continue;
			}
			plan.findings.push(ImportFinding {
				source_path: format!("litellm_settings.{setting}"),
				status: ImportStatus::Unsupported,
				message: "No automatic mapping is available".to_string(),
			});
		}
		report_unmapped_fields(
			&mut plan.findings,
			"",
			&config.other,
			ImportStatus::Unsupported,
			"Unrecognized LiteLLM top-level field was not emitted",
		);
		Ok(plan)
	}
}

fn report_litellm_response_cache(
	findings: &mut Vec<ImportFinding>,
	source_path: &str,
	value: &Value,
) {
	let message = match value.as_bool() {
		Some(true) => {
			"LiteLLM response caching was requested but was not preserved; configure a response-cache solution manually before relying on cached responses. Provider promptCaching is not equivalent to caching complete responses"
		},
		Some(false) => {
			"This LiteLLM response-cache flag is false and was not emitted; review other response-cache settings independently"
		},
		None => {
			"Expected a boolean response-cache flag; its value was not resolved or emitted. Review response caching manually"
		},
	};
	report_litellm_cache_value(findings, source_path, value, ImportStatus::Manual, message);
}

const CACHE_BACKEND_GUIDANCE: &str = "LiteLLM response-cache backend selection was not emitted; choose a response-cache solution manually. Provider promptCaching does not cache complete responses";

const CACHE_CONNECTION_GUIDANCE: &str = "LiteLLM response-cache connection or authentication settings were not emitted; configure connectivity and secret references in the chosen cache solution manually";

const CACHE_EXPIRATION_GUIDANCE: &str = "LiteLLM response-cache expiration was not preserved; review TTL units and backend defaults when configuring cache lifetime manually";

const CACHE_NAMESPACE_GUIDANCE: &str = "LiteLLM response-cache namespace was not preserved; configure cache-key isolation manually before sharing a cache backend";

const CACHE_OPERATION_GUIDANCE: &str = "LiteLLM response-cache operation selection was not preserved; review which API operations may reuse cached responses";

const CACHE_MODE_GUIDANCE: &str = "LiteLLM response-cache opt-in or opt-out behavior was not preserved; review which requests may read from or write to the cache";

fn cache_parameter_guidance(key: &str) -> Option<&'static str> {
	match key {
		"type" => Some(CACHE_BACKEND_GUIDANCE),
		"host" | "port" | "url" | "password" => Some(CACHE_CONNECTION_GUIDANCE),
		"ttl" | "default_in_memory_ttl" | "default_in_redis_ttl" => Some(CACHE_EXPIRATION_GUIDANCE),
		"namespace" => Some(CACHE_NAMESPACE_GUIDANCE),
		"supported_call_types" => Some(CACHE_OPERATION_GUIDANCE),
		"mode" => Some(CACHE_MODE_GUIDANCE),
		_ => None,
	}
}

fn report_litellm_cache_params(findings: &mut Vec<ImportFinding>, value: &Value) {
	let source_path = "litellm_settings.cache_params";
	let Some(params) = value.as_object() else {
		report_litellm_cache_value(
			findings,
			source_path,
			value,
			ImportStatus::Manual,
			"Expected a response-cache parameter mapping; it was not resolved or emitted. Review response caching manually",
		);
		return;
	};
	if params.is_empty() {
		report_litellm_cache_value(
			findings,
			source_path,
			value,
			ImportStatus::Manual,
			"Empty LiteLLM response-cache parameters were not emitted; review the source cache defaults before configuring response caching manually",
		);
	}
	for (key, value) in params {
		let message = cache_parameter_guidance(key);
		let (status, message) = match message {
			Some(message) => (ImportStatus::Manual, message),
			None => (
				ImportStatus::Unsupported,
				"No migration guidance is available for this response-cache parameter; it was not emitted. Review it in the chosen cache solution",
			),
		};
		report_litellm_cache_value(
			findings,
			&format!("{source_path}.{key}"),
			value,
			status,
			message,
		);
	}
}

fn report_litellm_cache_value(
	findings: &mut Vec<ImportFinding>,
	source_path: &str,
	value: &Value,
	status: ImportStatus,
	message: &str,
) {
	findings.push(ImportFinding {
		source_path: source_path.to_string(),
		status,
		message: message.to_string(),
	});
	match value {
		Value::Object(values) => {
			for (key, value) in values {
				report_litellm_cache_value(
					findings,
					&format!("{source_path}.{key}"),
					value,
					status,
					message,
				);
			}
		},
		Value::Array(values) => {
			for (index, value) in values.iter().enumerate() {
				report_litellm_cache_value(
					findings,
					&format!("{source_path}[{index}]"),
					value,
					status,
					message,
				);
			}
		},
		_ => {},
	}
}

fn report_litellm_database(findings: &mut Vec<ImportFinding>, source_path: &str) {
	findings.push(ImportFinding {
		source_path: source_path.to_string(),
		status: ImportStatus::Manual,
		message: "LiteLLM database configuration was not reused; generated config uses a new agentgateway SQLite database. Configure PostgreSQL manually if desired"
			.to_string(),
	});
}

/// Maps LiteLLM router-level cooldown settings onto an agentgateway health eviction policy.
///
/// LiteLLM cools a deployment down globally, whereas agentgateway attaches outlier detection to
/// each model backend, so the resolved policy is applied to every emitted model via
/// [`ImportPlan::model_health`]. Deployments with their own `cooldown_time` and exception-specific
/// `allowed_fails_policy` thresholds are left for manual migration.
fn apply_litellm_health(router_settings: &Map<String, Value>, plan: &mut ImportPlan) {
	if router_settings.contains_key("allowed_fails_policy") {
		plan.findings.push(ImportFinding {
			source_path: "router_settings.allowed_fails_policy".to_string(),
			status: ImportStatus::Manual,
			message: "LiteLLM exception-specific allowed_fails_policy thresholds conflict with the single model health eviction threshold and were not mapped"
				.to_string(),
		});
	}

	if let Some(disabled) = router_settings.get("disable_cooldowns") {
		match disabled.as_bool() {
			Some(true) => {
				// Priority failover enables eviction by default when no health policy is set, so
				// omitting `health` only matches LiteLLM when no fallbacks were imported.
				let has_failover = plan
					.routes
					.values()
					.any(|route| !route.fallback_groups.is_empty());
				let (status, message) = if has_failover {
					(
						ImportStatus::Manual,
						"LiteLLM cooldowns are disabled, but agentgateway enables eviction by default for priority failover routes; disable eviction on the generated fallback routes manually",
					)
				} else {
					(
						ImportStatus::Exact,
						"LiteLLM cooldowns are disabled; no model health eviction policy was emitted",
					)
				};
				plan.findings.push(ImportFinding {
					source_path: "router_settings.disable_cooldowns".to_string(),
					status,
					message: message.to_string(),
				});
				report_unmapped_litellm_health(
					router_settings,
					status,
					"LiteLLM cooldowns are disabled",
					&mut plan.findings,
				);
				return;
			},
			Some(false) => plan.findings.push(ImportFinding {
				source_path: "router_settings.disable_cooldowns".to_string(),
				status: ImportStatus::Exact,
				message: "LiteLLM cooldowns remain enabled".to_string(),
			}),
			None => {
				plan.findings.push(ImportFinding {
					source_path: "router_settings.disable_cooldowns".to_string(),
					status: ImportStatus::Manual,
					message:
						"LiteLLM disable_cooldowns must be a boolean; model health settings were not mapped"
							.to_string(),
				});
				report_unmapped_litellm_health(
					router_settings,
					ImportStatus::Manual,
					"disable_cooldowns is not a boolean",
					&mut plan.findings,
				);
				return;
			},
		}
	}

	if router_settings.contains_key("allowed_fails_policy") {
		report_unmapped_litellm_health(
			router_settings,
			ImportStatus::Manual,
			"allowed_fails_policy requires manual migration",
			&mut plan.findings,
		);
		return;
	}

	let allowed_fails = router_settings.get("allowed_fails");
	let cooldown_time = router_settings.get("cooldown_time");
	let (Some(allowed_fails), Some(cooldown_time)) = (allowed_fails, cooldown_time) else {
		if allowed_fails.is_some() {
			plan.findings.push(ImportFinding {
				source_path: "router_settings.allowed_fails".to_string(),
				status: ImportStatus::Manual,
				message: "LiteLLM allowed_fails requires cooldown_time before a model health eviction policy can be mapped"
					.to_string(),
			});
		}
		if cooldown_time.is_some() {
			plan.findings.push(ImportFinding {
				source_path: "router_settings.cooldown_time".to_string(),
				status: ImportStatus::Manual,
				message: "LiteLLM cooldown_time requires allowed_fails before a model health eviction policy can be mapped"
					.to_string(),
			});
		}
		return;
	};

	let consecutive_failures = allowed_fails
		.as_i64()
		.and_then(|value| i32::try_from(value).ok())
		.filter(|count| *count >= 0)
		.and_then(|count| count.checked_add(1));
	let cooldown_seconds = cooldown_time.as_i64().filter(|seconds| *seconds > 0);
	if consecutive_failures.is_none() || cooldown_seconds.is_none() {
		plan.findings.push(ImportFinding {
			source_path: "router_settings.allowed_fails".to_string(),
			status: ImportStatus::Manual,
			message: if consecutive_failures.is_none() {
				"LiteLLM allowed_fails must be a non-negative integer whose value plus one fits the agentgateway threshold and was not mapped"
					.to_string()
			} else {
				"LiteLLM allowed_fails was not mapped because cooldown_time is invalid".to_string()
			},
		});
		plan.findings.push(ImportFinding {
			source_path: "router_settings.cooldown_time".to_string(),
			status: ImportStatus::Manual,
			message: if cooldown_seconds.is_none() {
				"LiteLLM cooldown_time must be a positive integer number of seconds and was not mapped"
					.to_string()
			} else {
				"LiteLLM cooldown_time was not mapped because allowed_fails is invalid".to_string()
			},
		});
		return;
	}

	let consecutive_failures = consecutive_failures.expect("validated above");
	let cooldown_seconds = cooldown_seconds.expect("validated above");
	plan.model_health = Some(json!({
		"eviction": {
			"consecutiveFailures": consecutive_failures,
			"duration": format!("{cooldown_seconds}s"),
		}
	}));
	plan.findings.push(ImportFinding {
		source_path: "router_settings.allowed_fails".to_string(),
		status: ImportStatus::Approximate,
		message: "Mapped LiteLLM allowed_fails + 1 to the model health eviction consecutiveFailures threshold; agentgateway counts consecutive failures rather than failures within a window"
			.to_string(),
	});
	plan.findings.push(ImportFinding {
		source_path: "router_settings.cooldown_time".to_string(),
		status: ImportStatus::Approximate,
		message: "Mapped LiteLLM cooldown_time to the model health eviction duration".to_string(),
	});
}

/// Records `allowed_fails` and `cooldown_time` when they are consumed without emitting a policy.
fn report_unmapped_litellm_health(
	router_settings: &Map<String, Value>,
	status: ImportStatus,
	reason: &str,
	findings: &mut Vec<ImportFinding>,
) {
	for setting in ["allowed_fails", "cooldown_time"] {
		if router_settings.contains_key(setting) {
			findings.push(ImportFinding {
				source_path: format!("router_settings.{setting}"),
				status,
				message: format!("LiteLLM {setting} was not mapped because {reason}"),
			});
		}
	}
}

impl LiteLlmCredentials {
	fn parse(entries: Vec<Value>, findings: &mut Vec<ImportFinding>) -> Self {
		let mut parsed = Vec::new();
		let mut counts = HashMap::<String, usize>::new();
		for (index, entry) in entries.into_iter().enumerate() {
			let source_path = format!("credential_list[{index}]");
			let Value::Object(mut entry) = entry else {
				findings.push(ImportFinding {
					source_path,
					status: ImportStatus::Unsupported,
					message: "LiteLLM credential entry must be an object and was not emitted".to_string(),
				});
				continue;
			};
			let name = match entry.remove("credential_name") {
				Some(Value::String(name)) if !name.is_empty() => name,
				_ => {
					findings.push(ImportFinding {
						source_path: format!("{source_path}.credential_name"),
						status: ImportStatus::Unsupported,
						message: "LiteLLM credential_name must be a non-empty string and was not emitted"
							.to_string(),
					});
					continue;
				},
			};
			let mut credential_values = match entry.remove("credential_values") {
				Some(Value::Object(values)) => values,
				_ => {
					findings.push(ImportFinding {
						source_path: format!("{source_path}.credential_values"),
						status: ImportStatus::Unsupported,
						message: "LiteLLM credential_values must be an object and was not emitted".to_string(),
					});
					continue;
				},
			};
			let mut credential_info = match entry.remove("credential_info") {
				None => Map::new(),
				Some(Value::Object(info)) => info,
				Some(_) => {
					findings.push(ImportFinding {
						source_path: format!("{source_path}.credential_info"),
						status: ImportStatus::Manual,
						message: "LiteLLM credential_info must be an object and was not used".to_string(),
					});
					Map::new()
				},
			};
			let provider_hint = match credential_info.remove("provider") {
				None => None,
				Some(Value::String(provider)) => Some(provider),
				Some(_) => {
					findings.push(ImportFinding {
						source_path: format!("{source_path}.credential_info.provider"),
						status: ImportStatus::Manual,
						message: "LiteLLM credential provider metadata must be a string and was not used"
							.to_string(),
					});
					None
				},
			};
			report_unmapped_fields(
				findings,
				&format!("{source_path}.credential_info"),
				&credential_info,
				ImportStatus::Manual,
				"LiteLLM credential metadata requires manual review and was not emitted",
			);
			report_unmapped_fields(
				findings,
				&source_path,
				&entry,
				ImportStatus::Unsupported,
				"Unrecognized LiteLLM credential field was not emitted",
			);

			let mut params = Map::new();
			move_litellm_provider_params(&mut credential_values, &mut params);
			let (vertex_credentials, vertex_ai_credentials) = take_litellm_vertex_credentials(
				&mut credential_values,
				&format!("{source_path}.credential_values"),
				"Vertex AI models that reference this credential were not emitted",
				findings,
			);
			let extra_headers = take_litellm_extra_headers(
				&mut credential_values,
				&format!("{source_path}.credential_values"),
				findings,
			);
			let organization = take_litellm_organization(
				&mut credential_values,
				&format!("{source_path}.credential_values.organization"),
				findings,
			);
			report_unmapped_fields(
				findings,
				&format!("{source_path}.credential_values"),
				&credential_values,
				ImportStatus::Manual,
				"LiteLLM credential value requires manual review and was not emitted",
			);
			*counts.entry(name.clone()).or_default() += 1;
			parsed.push(LiteLlmCredential {
				name,
				source_path,
				provider_hint,
				params,
				upstream_headers: LiteLlmUpstreamHeaders {
					organization,
					extra_headers,
				},
				vertex_credentials,
				vertex_ai_credentials,
			});
		}

		let ambiguous = counts
			.iter()
			.filter(|(_, count)| **count > 1)
			.map(|(name, _)| name.clone())
			.collect::<HashSet<_>>();
		let mut ambiguous_vertex_credentials = HashSet::new();
		let mut credentials = IndexMap::new();
		for credential in parsed {
			if ambiguous.contains(&credential.name) {
				if credential.vertex_credentials.field() == Some("vertex_credentials") {
					ambiguous_vertex_credentials.insert(credential.name.clone());
				}
				findings.push(ImportFinding {
					source_path: format!("{}.credential_name", credential.source_path),
					status: ImportStatus::Unsupported,
					message: format!(
						"LiteLLM credential name {:?} is duplicated and cannot be resolved safely",
						credential.name
					),
				});
			} else {
				credentials.insert(credential.name.clone(), credential);
			}
		}
		Self {
			entries: credentials,
			ambiguous,
			ambiguous_vertex_credentials,
			used: HashSet::new(),
			emitted: HashMap::new(),
			reported_request_headers: HashSet::new(),
			reported_organization_providers: HashSet::new(),
		}
	}

	fn vertex_credentials(&self, credential_name: &str) -> LiteLlmVertexCredentials {
		if self.ambiguous.contains(credential_name) {
			return LiteLlmVertexCredentials::Unresolved {
				reason: "duplicated",
				field: self
					.ambiguous_vertex_credentials
					.contains(credential_name)
					.then_some("vertex_credentials"),
			};
		}
		self.entries.get(credential_name).map_or(
			LiteLlmVertexCredentials::Unresolved {
				reason: "not defined",
				field: None,
			},
			|credential| credential.vertex_credentials.clone(),
		)
	}

	fn vertex_ai_credentials(&self, credential_name: &str) -> Option<&LiteLlmVertexAlias> {
		self
			.entries
			.get(credential_name)?
			.vertex_ai_credentials
			.as_ref()
	}

	/// The value `apply` gives a model that references `credential_name` and does not set `param`.
	fn param(&self, credential_name: &str, param: &str) -> Option<&Value> {
		self.entries.get(credential_name)?.params.get(param)
	}

	fn report_unused(&self, findings: &mut Vec<ImportFinding>) {
		for credential in self.entries.values() {
			if !self.used.contains(&credential.name) {
				findings.push(ImportFinding {
					source_path: credential.source_path.clone(),
					status: ImportStatus::Manual,
					message: format!(
						"LiteLLM credential {:?} is not referenced by an imported model and was not emitted",
						credential.name
					),
				});
			}
		}
	}

	fn apply(
		&mut self,
		source: &str,
		model_source_path: &str,
		credential_name: &str,
		model_upstream_headers: &LiteLlmUpstreamHeaders,
		model: &mut ImportedModel,
		plan: &mut ImportPlan,
	) {
		let reference_path = format!("{model_source_path}.litellm_params.litellm_credential_name");
		if self.ambiguous.contains(credential_name) {
			plan.findings.push(ImportFinding {
				source_path: reference_path,
				status: ImportStatus::Unsupported,
				message: format!(
					"LiteLLM credential {credential_name:?} is duplicated and was not applied"
				),
			});
			return;
		}
		let Some(credential) = self.entries.get(credential_name) else {
			plan.findings.push(ImportFinding {
				source_path: reference_path,
				status: ImportStatus::Unsupported,
				message: format!(
					"LiteLLM credential {credential_name:?} is not defined and was not applied"
				),
			});
			return;
		};
		let first_use = self.used.insert(credential.name.clone());

		let ImportedModelProvider::Inline(provider) = &model.provider else {
			return;
		};
		let provider = provider.clone();
		if let Some(provider_hint) = &credential.provider_hint {
			match map_provider(provider_hint) {
			Some(mapped) if mapped == provider => {},
			Some(mapped) => plan.findings.push(ImportFinding {
				source_path: format!("{}.credential_info.provider", credential.source_path),
				status: ImportStatus::Manual,
				message: format!(
					"Credential provider metadata maps to {mapped:?}, but the referencing model uses {provider:?}; the model provider was retained"
				),
			}),
			None => plan.findings.push(ImportFinding {
				source_path: format!("{}.credential_info.provider", credential.source_path),
				status: ImportStatus::Manual,
				message: format!(
					"Credential provider metadata {provider_hint:?} is not recognized; the referencing model provider was retained"
				),
			}),
		}
		}

		let can_reference = model
			.params
			.iter()
			.filter(|(key, _)| key.as_str() != "model")
			.all(|(key, value)| credential.params.get(key) == Some(value));
		let mut organization_findings = Vec::new();
		let credential_request_headers = request_headers_for_provider(
			&provider,
			credential.upstream_headers.organization.value.as_deref(),
			&credential.upstream_headers.extra_headers.values,
			&format!("{}.credential_values.organization", credential.source_path),
			&mut organization_findings,
		);
		let credential_organization_emitted =
			can_reference || !model_upstream_headers.organization.present;
		if credential_organization_emitted
			&& credential.upstream_headers.organization.value.is_some()
			&& self
				.reported_organization_providers
				.insert((credential.name.clone(), provider.clone()))
		{
			plan.findings.extend(organization_findings);
		}
		let credential_extra_headers_emitted =
			can_reference || !model_upstream_headers.extra_headers.present;
		if credential_extra_headers_emitted
			&& self
				.reported_request_headers
				.insert(credential.name.clone())
		{
			plan.findings.extend(
				credential
					.upstream_headers
					.extra_headers
					.exact_findings
					.iter()
					.cloned(),
			);
		}
		let applies_vertex_credentials = provider == "vertex"
			&& !matches!(
				credential.vertex_credentials,
				LiteLlmVertexCredentials::Unset
			);
		if credential.params.is_empty()
			&& credential_request_headers.is_empty()
			&& !applies_vertex_credentials
		{
			plan.findings.push(ImportFinding {
				source_path: reference_path,
				status: ImportStatus::Manual,
				message: format!(
					"LiteLLM credential {credential_name:?} contains no supported provider values and was not applied"
				),
			});
			return;
		}

		let organization = if model_upstream_headers.organization.present {
			model_upstream_headers.organization.value.as_deref()
		} else {
			credential.upstream_headers.organization.value.as_deref()
		};
		let extra_headers = if model_upstream_headers.extra_headers.present {
			&model_upstream_headers.extra_headers.values
		} else {
			&credential.upstream_headers.extra_headers.values
		};
		model.request_headers = build_request_headers(&provider, organization, extra_headers);
		model.request_headers_override_defaults = model_upstream_headers.any_present();
		if first_use {
			plan.findings.push(ImportFinding {
				source_path: credential.source_path.clone(),
				status: ImportStatus::Exact,
				message: format!("Imported supported values from LiteLLM credential {credential_name:?}"),
			});
		}

		if can_reference {
			model
				.params
				.retain(|key, _| key == "model" || !credential.params.contains_key(key));
			if !model.request_headers_override_defaults {
				model.request_headers.clear();
			}
			let key = (credential.name.clone(), provider.clone());
			let provider_name = if let Some(provider_name) = self.emitted.get(&key) {
				provider_name.clone()
			} else {
				let provider_name =
					unique_imported_provider_name(source, &credential.name, &plan.providers);
				plan.providers.push(ImportedProvider {
					name: provider_name.clone(),
					provider,
					params: credential.params.clone(),
					request_headers: credential_request_headers,
				});
				self.emitted.insert(key, provider_name.clone());
				provider_name
			};
			model.provider = ImportedModelProvider::Reference(provider_name.clone());
			plan.findings.push(ImportFinding {
			source_path: reference_path,
			status: ImportStatus::Exact,
			message: format!(
				"Mapped LiteLLM credential {credential_name:?} to reusable agentgateway provider {provider_name:?}"
			),
		});
		} else {
			let model_params = std::mem::take(&mut model.params);
			model.params = credential.params.clone();
			model.params.extend(model_params);
			plan.findings.push(ImportFinding {
			source_path: reference_path,
			status: ImportStatus::Approximate,
			message: format!(
				"Applied LiteLLM credential {credential_name:?} inline because model-level provider parameters override the shared credential"
			),
		});
		}
	}
}

fn import_litellm_model(
	name: String,
	model: LiteLlmModel,
	source_path: &str,
	use_rpm_weights: bool,
	findings: &mut Vec<ImportFinding>,
) -> Option<LiteLlmImportedModel> {
	let LiteLlmModel {
		model_name: public_name,
		litellm_params: mut params,
		model_info,
		other,
	} = model;
	report_unmapped_fields(
		findings,
		&format!("{source_path}.model_info"),
		&model_info,
		ImportStatus::Manual,
		"LiteLLM model metadata requires manual review and was not emitted",
	);
	report_unmapped_fields(
		findings,
		source_path,
		&other,
		ImportStatus::Unsupported,
		"Unrecognized LiteLLM model field was not emitted",
	);
	let model_id = match params.remove("model") {
		Some(Value::String(model)) => model,
		Some(_) => {
			findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.model"),
				status: ImportStatus::Unsupported,
				message: "LiteLLM model must be a string and was not emitted".to_string(),
			});
			return None;
		},
		None => public_name.clone(),
	};
	let credential_name = match params.remove("litellm_credential_name") {
		None => None,
		Some(Value::String(name)) if !name.is_empty() => Some(name),
		Some(_) => {
			findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.litellm_credential_name"),
				status: ImportStatus::Unsupported,
				message: "LiteLLM credential reference must be a non-empty string and was not applied"
					.to_string(),
			});
			None
		},
	};
	let (provider_prefix, upstream_model) = split_provider(&model_id);
	for (path, pattern, configured_pattern) in [
		(
			format!("{source_path}.model_name"),
			public_name.as_str(),
			public_name.as_str(),
		),
		(
			format!("{source_path}.litellm_params.model"),
			upstream_model,
			model_id.as_str(),
		),
	] {
		if !is_supported_model_pattern(pattern) {
			findings.push(ImportFinding {
				source_path: path,
				status: ImportStatus::Unsupported,
				message: format!(
					"LiteLLM model wildcard pattern {configured_pattern:?} must contain at most one wildcard, at the beginning or end; the model was not emitted"
				),
			});
			return None;
		}
	}
	let Some(provider) = map_provider(provider_prefix) else {
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.model"),
			status: ImportStatus::Unsupported,
			message: format!("LiteLLM provider {provider_prefix:?} is not supported by this importer"),
		});
		return None;
	};
	if upstream_model.contains('*') && upstream_model != "*" && upstream_model != public_name.as_str()
	{
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.model"),
			status: ImportStatus::Unsupported,
			message: format!(
				"LiteLLM upstream wildcard rewrite from public model pattern {public_name:?} to upstream model pattern {model_id:?} cannot be represented safely and the model was not emitted"
			),
		});
		return None;
	}
	// LiteLLM reads `vertex_credentials` from the referenced credential before a model-level
	// `vertex_ai_credentials`, so that credential decides whether a rejected alias is used. It does
	// not fill a `vertex_credentials` the model sets to an empty string, and it refuses to load an
	// alias that is neither a string nor a mapping.
	let credential_may_supersede_alias = credential_name.is_some()
		&& params.get("vertex_credentials").is_none_or(Value::is_null)
		&& matches!(
			params.get("vertex_ai_credentials"),
			Some(Value::String(_) | Value::Object(_))
		);
	let empty_vertex_credentials =
		params.get("vertex_credentials").and_then(Value::as_str) == Some("");
	let empty_vertex_ai_credentials =
		params.get("vertex_ai_credentials").and_then(Value::as_str) == Some("");
	let vertex_credentials = if provider == "vertex" {
		// A model's own `vertex_credentials` always wins over its alias.
		take_litellm_vertex_credentials(
			&mut params,
			&format!("{source_path}.litellm_params"),
			"The model was not emitted",
			findings,
		)
		.0
	} else {
		LiteLlmVertexCredentials::Unset
	};
	if matches!(
		vertex_credentials,
		LiteLlmVertexCredentials::Rejected { .. }
	) && !credential_may_supersede_alias
	{
		return None;
	}

	let mut output_params = Map::new();
	if !upstream_model.contains('*') {
		output_params.insert("model".to_string(), json!(upstream_model));
	}
	move_litellm_provider_params(&mut params, &mut output_params);
	let organization = take_litellm_organization(
		&mut params,
		&format!("{source_path}.litellm_params.organization"),
		findings,
	);
	let extra_headers = take_litellm_extra_headers(
		&mut params,
		&format!("{source_path}.litellm_params"),
		findings,
	);
	findings.extend(extra_headers.exact_findings.iter().cloned());
	let model_upstream_headers = LiteLlmUpstreamHeaders {
		organization,
		extra_headers,
	};
	let request_headers = request_headers_for_provider(
		provider,
		model_upstream_headers.organization.value.as_deref(),
		&model_upstream_headers.extra_headers.values,
		&format!("{source_path}.litellm_params.organization"),
		findings,
	);

	let params_cooldown_override = params.remove("cooldown_time").is_some();
	let health_override = params_cooldown_override
		|| ["cooldown_time", "allowed_fails", "allowed_fails_policy"]
			.iter()
			.any(|key| model_info.contains_key(*key));
	if params_cooldown_override {
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.cooldown_time"),
			status: ImportStatus::Manual,
			message: "Per-deployment LiteLLM cooldown_time was not mapped; router-level model health is not applied to this deployment"
				.to_string(),
		});
	}

	let rpm = params.remove("rpm");
	let tpm = params.remove("tpm");
	if tpm.is_some() {
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.tpm"),
			status: ImportStatus::Manual,
			message: "TPM capacity is not mapped automatically".to_string(),
		});
	}
	let parsed_rpm = rpm
		.as_ref()
		.and_then(Value::as_u64)
		.and_then(|value| usize::try_from(value).ok())
		.filter(|value| *value > 0);
	let weight = if use_rpm_weights && tpm.is_none() {
		parsed_rpm.unwrap_or(1)
	} else {
		1
	};
	if rpm.is_some() {
		let (status, message) = if parsed_rpm.is_none() {
			(
				ImportStatus::Manual,
				"RPM must be a positive integer and was not mapped".to_string(),
			)
		} else if !use_rpm_weights {
			(
				ImportStatus::Manual,
				"RPM capacity was not converted because the routing strategy is not simple-shuffle"
					.to_string(),
			)
		} else if tpm.is_some() {
			(
				ImportStatus::Manual,
				"RPM was not converted because the deployment also specifies unmapped TPM capacity"
					.to_string(),
			)
		} else {
			(
				ImportStatus::Approximate,
				"Used RPM as the relative weight for generated weighted routes".to_string(),
			)
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.rpm"),
			status,
			message,
		});
	}
	let mut defaults = Map::new();
	for key in [
		"temperature",
		"max_tokens",
		"max_completion_tokens",
		"top_p",
		"frequency_penalty",
		"presence_penalty",
		"seed",
		"stop",
	] {
		if let Some(value) = params.remove(key) {
			defaults.insert(key.to_string(), normalize_environment_references(value));
		}
	}
	report_unmapped_fields(
		findings,
		&format!("{source_path}.litellm_params"),
		&params,
		ImportStatus::Manual,
		"LiteLLM parameter requires manual review and was not emitted",
	);
	Some(LiteLlmImportedModel {
		public_name,
		model: ImportedModel {
			name,
			provider: ImportedModelProvider::Inline(provider.to_string()),
			params: output_params,
			defaults,
			request_headers,
			request_headers_override_defaults: false,
			auth: None,
			weight,
			inherits_model_health: !health_override,
		},
		credential_name,
		upstream_headers: model_upstream_headers,
		vertex_credentials,
		empty_vertex_credentials,
		empty_vertex_ai_credentials,
	})
}

struct LiteLlmImportedModel {
	public_name: String,
	model: ImportedModel,
	credential_name: Option<String>,
	upstream_headers: LiteLlmUpstreamHeaders,
	vertex_credentials: LiteLlmVertexCredentials,
	/// The model sets `vertex_credentials` to an empty string rather than leaving it unset.
	empty_vertex_credentials: bool,
	/// The model sets `vertex_ai_credentials` to an empty string rather than leaving it unset.
	empty_vertex_ai_credentials: bool,
}

/// Reads `vertex_credentials`, or its `vertex_ai_credentials` alias, the way LiteLLM selects them.
/// An alias set next to `vertex_credentials` is reported as ignored and returned as well.
/// `rejected_consequence` completes findings for credentials that are not emitted.
fn take_litellm_vertex_credentials(
	source: &mut Map<String, Value>,
	prefix: &str,
	rejected_consequence: &str,
	findings: &mut Vec<ImportFinding>,
) -> (LiteLlmVertexCredentials, Option<LiteLlmVertexAlias>) {
	let mut selected = None;
	let mut alias = None;
	for field in ["vertex_credentials", "vertex_ai_credentials"] {
		let Some(value) = source.remove(field) else {
			continue;
		};
		// LiteLLM skips empty values and falls through to the next source.
		if value.is_null() || value.as_str() == Some("") {
			continue;
		}
		let source_path = format!("{prefix}.{field}");
		let is_inline = match &value {
			Value::Object(_) => true,
			Value::String(value) => value
				.trim_start_matches([' ', '\t', '\r', '\n', '\u{feff}', '"', '\''])
				.starts_with('{'),
			_ => false,
		};
		let (status, message, credentials) = match value {
			_ if is_inline => (
				ImportStatus::Manual,
				format!(
					"Inline Vertex AI credential JSON is not copied into generated configuration; store it in a file and reference the path. {rejected_consequence}"
				),
				LiteLlmVertexCredentials::Rejected { field },
			),
			Value::String(value) if value.starts_with("os.environ/") => (
				ImportStatus::Manual,
				format!(
					"Vertex AI credentials from an environment variable may be credential JSON or a file path and cannot be mapped safely. {rejected_consequence}"
				),
				LiteLlmVertexCredentials::Rejected { field },
			),
			Value::String(path) if std::path::Path::new(&path).is_absolute() => (
				ImportStatus::Exact,
				"Mapped Vertex AI credential file to auth.gcp.credential".to_string(),
				LiteLlmVertexCredentials::File { path, field },
			),
			Value::String(path) => (
				ImportStatus::Approximate,
				"Mapped relative Vertex AI credential file to auth.gcp.credential; agentgateway resolves it against its own working directory".to_string(),
				LiteLlmVertexCredentials::File { path, field },
			),
			_ => (
				ImportStatus::Unsupported,
				format!(
					"Vertex AI credentials must be a file path or credential JSON. {rejected_consequence}"
				),
				LiteLlmVertexCredentials::Rejected { field },
			),
		};
		let finding = ImportFinding {
			source_path,
			status,
			message,
		};
		if selected.is_some() {
			findings.push(ImportFinding {
				source_path: finding.source_path.clone(),
				status: ImportStatus::Manual,
				message: "LiteLLM uses vertex_credentials when both are set; this value was ignored"
					.to_string(),
			});
			alias = Some(LiteLlmVertexAlias {
				credentials,
				finding,
			});
		} else {
			findings.push(finding);
			selected = Some(credentials);
		}
	}
	(selected.unwrap_or(LiteLlmVertexCredentials::Unset), alias)
}

/// LiteLLM fills credential-list values only for keys the deployment does not set, then reads
/// `vertex_credentials` before `vertex_ai_credentials`. An empty value for either key on the
/// deployment counts as set, so the credential's value for that key is never read. `shared_alias`
/// is the credential's `vertex_ai_credentials` when `shared` is its `vertex_credentials`.
fn resolve_litellm_vertex_credentials(
	model: LiteLlmVertexCredentials,
	model_vertex_credentials_is_empty: bool,
	model_vertex_ai_credentials_is_empty: bool,
	shared: LiteLlmVertexCredentials,
	shared_alias: Option<&LiteLlmVertexAlias>,
) -> LiteLlmVertexCredentials {
	match (model.field(), shared.field()) {
		// LiteLLM then uses the credential's `vertex_ai_credentials`, unless the model keeps that
		// out as well, or its ambient identity.
		(None, Some("vertex_credentials")) if model_vertex_credentials_is_empty => match shared_alias {
			Some(alias) if !model_vertex_ai_credentials_is_empty => alias.credentials.clone(),
			_ => LiteLlmVertexCredentials::Unresolved {
				reason: "not read for vertex_credentials because the model sets an empty value",
				field: None,
			},
		},
		// LiteLLM then uses its ambient identity.
		(None, Some("vertex_ai_credentials")) if model_vertex_ai_credentials_is_empty => {
			LiteLlmVertexCredentials::Unresolved {
				reason: "not read for vertex_ai_credentials because the model sets an empty value",
				field: None,
			}
		},
		(None, _) => shared,
		(Some("vertex_ai_credentials"), Some("vertex_credentials"))
			if !model_vertex_credentials_is_empty =>
		{
			shared
		},
		_ => model,
	}
}

fn split_provider(model: &str) -> (&str, &str) {
	match model.split_once('/') {
		Some((provider, model)) => (provider, model),
		None => ("openai", model),
	}
}

fn is_supported_model_pattern(pattern: &str) -> bool {
	let wildcard_count = pattern
		.chars()
		.filter(|character| *character == '*')
		.count();
	wildcard_count == 0
		|| (wildcard_count == 1
			&& (pattern == "*" || pattern.starts_with('*') || pattern.ends_with('*')))
}

fn map_provider(provider: &str) -> Option<&'static str> {
	match provider.to_ascii_lowercase().as_str() {
		"openai" | "text-completion-openai" => Some("openAI"),
		"azure" | "azure_ai" => Some("azure"),
		"anthropic" => Some("anthropic"),
		"bedrock" => Some("bedrock"),
		"gemini" => Some("gemini"),
		"vertex_ai" | "vertex_ai_beta" | "vertex" => Some("vertex"),
		"ollama" => Some("ollama"),
		"cohere" => Some("cohere"),
		"huggingface" => Some("huggingface"),
		"groq" => Some("groq"),
		"mistral" => Some("mistral"),
		"openrouter" => Some("openrouter"),
		"together_ai" | "togetherai" => Some("togetherai"),
		"xai" => Some("xai"),
		"deepinfra" => Some("deepinfra"),
		"deepseek" => Some("deepseek"),
		"fireworks_ai" | "fireworks" => Some("fireworks"),
		"perplexity" => Some("perplexity"),
		"nebius" => Some("nebius"),
		"wandb" | "coreweave" => Some("coreweave"),
		_ => None,
	}
}

fn move_litellm_provider_params(source: &mut Map<String, Value>, target: &mut Map<String, Value>) {
	move_string(source, "api_base", target, "baseUrl");
	move_string(source, "base_url", target, "baseUrl");
	move_string(source, "api_version", target, "azureApiVersion");
	move_string(source, "aws_region_name", target, "awsRegion");
	move_string(source, "vertex_project", target, "vertexProject");
	move_string(source, "vertex_location", target, "vertexRegion");
	if let Some(api_key) = source.remove("api_key") {
		target.insert(
			"apiKey".to_string(),
			normalize_environment_references(api_key),
		);
	}
}

fn take_litellm_extra_headers(
	source: &mut Map<String, Value>,
	source_prefix: &str,
	findings: &mut Vec<ImportFinding>,
) -> LiteLlmExtraHeaders {
	let Some(value) = source.remove("extra_headers") else {
		return LiteLlmExtraHeaders::default();
	};
	let Value::Object(headers) = value else {
		findings.push(ImportFinding {
			source_path: format!("{source_prefix}.extra_headers"),
			status: ImportStatus::Manual,
			message: "LiteLLM extra_headers must be an object of fixed string values and was not emitted"
				.to_string(),
		});
		return LiteLlmExtraHeaders {
			present: true,
			..Default::default()
		};
	};
	if headers.is_empty() {
		return LiteLlmExtraHeaders {
			present: true,
			values: IndexMap::new(),
			exact_findings: vec![ImportFinding {
				source_path: format!("{source_prefix}.extra_headers"),
				status: ImportStatus::Exact,
				message: "Consumed empty LiteLLM extra_headers".to_string(),
			}],
		};
	}

	let mut parsed = Vec::new();
	let mut names = IndexMap::<String, Vec<usize>>::new();
	for (name, value) in headers {
		let source_path = format!("{source_prefix}.extra_headers.{name}");
		let Ok(header_name) = ::http::HeaderName::from_bytes(name.as_bytes()) else {
			findings.push(ImportFinding {
				source_path,
				status: ImportStatus::Manual,
				message: "LiteLLM extra header name is not a valid HTTP header name and was not emitted"
					.to_string(),
			});
			continue;
		};
		let Value::String(value) = normalize_environment_references(value) else {
			findings.push(ImportFinding {
				source_path,
				status: ImportStatus::Manual,
				message: "LiteLLM extra header value must be a string and was not emitted".to_string(),
			});
			continue;
		};
		if value.parse::<::http::HeaderValue>().is_err() {
			findings.push(ImportFinding {
				source_path,
				status: ImportStatus::Manual,
				message: "LiteLLM extra header value is not a valid HTTP header value and was not emitted"
					.to_string(),
			});
			continue;
		}
		let normalized_name = header_name.as_str().to_string();
		let index = parsed.len();
		names
			.entry(normalized_name.clone())
			.or_default()
			.push(index);
		parsed.push((source_path, normalized_name, value));
	}

	let mut result = IndexMap::new();
	let mut exact_findings = Vec::new();
	for indexes in names.values() {
		let first_value = &parsed[indexes[0]].2;
		let conflicting = indexes
			.iter()
			.skip(1)
			.any(|index| parsed[*index].2 != *first_value);
		for index in indexes {
			let (source_path, name, value) = &parsed[*index];
			if conflicting {
				findings.push(ImportFinding {
					source_path: source_path.clone(),
					status: ImportStatus::Manual,
					message: format!(
						"Conflicting case-insensitive values for LiteLLM header {name:?} were not emitted"
					),
				});
			} else {
				result.insert(name.clone(), value.clone());
				exact_findings.push(ImportFinding {
					source_path: source_path.clone(),
					status: ImportStatus::Exact,
					message: format!("Mapped fixed upstream header {name:?}"),
				});
			}
		}
	}
	LiteLlmExtraHeaders {
		present: true,
		values: result,
		exact_findings,
	}
}

fn take_litellm_organization(
	source: &mut Map<String, Value>,
	source_path: &str,
	findings: &mut Vec<ImportFinding>,
) -> LiteLlmOrganization {
	let Some(value) = source.remove("organization") else {
		return LiteLlmOrganization::default();
	};
	let Value::String(value) = normalize_environment_references(value) else {
		findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Manual,
			message: "LiteLLM organization must be a string and was not emitted".to_string(),
		});
		return LiteLlmOrganization {
			present: true,
			value: None,
		};
	};
	if value.is_empty() {
		findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Manual,
			message:
				"Empty LiteLLM organization may resolve from process-level defaults and was not emitted"
					.to_string(),
		});
		return LiteLlmOrganization {
			present: true,
			value: None,
		};
	};
	if value.parse::<::http::HeaderValue>().is_err() {
		findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Manual,
			message: "LiteLLM organization is not a valid HTTP header value and was not emitted"
				.to_string(),
		});
		return LiteLlmOrganization {
			present: true,
			value: None,
		};
	}
	LiteLlmOrganization {
		present: true,
		value: Some(value),
	}
}

fn request_headers_for_provider(
	provider: &str,
	organization: Option<&str>,
	extra_headers: &IndexMap<String, String>,
	source_path: &str,
	findings: &mut Vec<ImportFinding>,
) -> IndexMap<String, String> {
	if organization.is_some() {
		if provider == "openAI" {
			findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Exact,
				message: "Mapped OpenAI organization to the upstream OpenAI-Organization header"
					.to_string(),
			});
		} else {
			findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: format!(
					"LiteLLM organization was not emitted because provider {provider:?} is not OpenAI"
				),
			});
		}
	}
	build_request_headers(provider, organization, extra_headers)
}

fn build_request_headers(
	provider: &str,
	organization: Option<&str>,
	extra_headers: &IndexMap<String, String>,
) -> IndexMap<String, String> {
	let mut headers = IndexMap::new();
	if provider == "openAI"
		&& let Some(organization) = organization
	{
		headers.insert("openai-organization".to_string(), organization.to_string());
	}
	// OpenAI applies per-request extra headers after its organization default, so a
	// fixed OpenAI-Organization entry in extra_headers intentionally wins here.
	for (name, value) in extra_headers {
		headers.insert(name.clone(), value.clone());
	}
	headers
}

fn move_string(
	source: &mut Map<String, Value>,
	from: &str,
	target: &mut Map<String, Value>,
	to: &str,
) {
	if let Some(value) = source.remove(from) {
		target.insert(to.to_string(), normalize_environment_references(value));
	}
}

fn normalize_environment_references(value: Value) -> Value {
	match value {
		Value::String(value) => match value.strip_prefix("os.environ/") {
			Some(environment) => json!(format!("${environment}")),
			None => json!(value),
		},
		Value::Array(values) => Value::Array(
			values
				.into_iter()
				.map(normalize_environment_references)
				.collect(),
		),
		Value::Object(values) => Value::Object(
			values
				.into_iter()
				.map(|(key, value)| (key, normalize_environment_references(value)))
				.collect(),
		),
		value => value,
	}
}

fn report_unmapped_fields(
	findings: &mut Vec<ImportFinding>,
	prefix: &str,
	values: &Map<String, Value>,
	status: ImportStatus,
	message: &str,
) {
	for key in values.keys() {
		let separator = if prefix.is_empty() { "" } else { "." };
		findings.push(ImportFinding {
			source_path: format!("{prefix}{separator}{key}"),
			status,
			message: message.to_string(),
		});
	}
}

fn apply_fallbacks(value: &Value, source_path: &str, plan: &mut ImportPlan) {
	let Some(entries) = value.as_array() else {
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Unsupported,
			message: "Fallbacks must be a list of model mappings".to_string(),
		});
		return;
	};
	for (index, entry) in entries.iter().enumerate() {
		let Some(entry) = entry.as_object() else {
			plan.findings.push(ImportFinding {
				source_path: format!("{source_path}[{index}]"),
				status: ImportStatus::Unsupported,
				message: "Fallback entry must be a model mapping and was not emitted".to_string(),
			});
			continue;
		};
		for (source, fallback_names) in entry {
			if !plan.routes.contains_key(source) {
				plan.findings.push(ImportFinding {
					source_path: source_path.to_string(),
					status: ImportStatus::Manual,
					message: format!("Fallback source model {source:?} was not imported"),
				});
				continue;
			}
			let Some(fallback_names) = fallback_names.as_array() else {
				plan.findings.push(ImportFinding {
					source_path: format!("{source_path}[{index}].{source}"),
					status: ImportStatus::Unsupported,
					message: "Fallback targets must be a list and were not emitted".to_string(),
				});
				continue;
			};
			let mut seen = HashSet::new();
			let mut resolved_groups = Vec::new();
			for fallback_name in fallback_names.iter().filter_map(Value::as_str) {
				if !seen.insert(fallback_name) {
					continue;
				}
				if let Some(fallback) = plan.routes.get(fallback_name) {
					resolved_groups.push(fallback.targets.clone());
				} else {
					plan.findings.push(ImportFinding {
						source_path: source_path.to_string(),
						status: ImportStatus::Manual,
						message: format!("Fallback target model {fallback_name:?} was not imported"),
					});
				}
			}
			plan
				.routes
				.get_mut(source)
				.expect("source route checked above")
				.fallback_groups
				.extend(resolved_groups);
		}
	}
	plan.findings.push(ImportFinding {
		source_path: source_path.to_string(),
		status: ImportStatus::Approximate,
		message: "Mapped ordinary LiteLLM fallbacks to agentgateway priority-based failover"
			.to_string(),
	});
}

fn apply_default_fallbacks(
	value: &Value,
	source_path: &str,
	explicit_fallbacks: Option<&Value>,
	max_fallbacks: usize,
	plan: &mut ImportPlan,
) {
	let Some(entries) = value.as_array() else {
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Unsupported,
			message: "Default fallbacks must be a list of model names".to_string(),
		});
		return;
	};
	if entries.is_empty() {
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Exact,
			message: "default_fallbacks is empty; no routes changed".to_string(),
		});
		return;
	}

	let mut seen = HashSet::new();
	let mut defaults: Vec<String> = Vec::new();
	let mut default_names: Vec<&str> = Vec::new();
	for entry in entries {
		let Some(name) = entry.as_str() else {
			plan.findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: "Default fallback entry must be a string and was not emitted".to_string(),
			});
			continue;
		};
		if !seen.insert(name) {
			continue;
		}
		default_names.push(name);
		if plan.routes.contains_key(name) {
			defaults.push(name.to_string());
		} else {
			plan.findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: format!("Default fallback target model {name:?} was not imported"),
			});
		}
	}

	if max_fallbacks == 0 {
		// Fallbacks are already disabled at the call site; only the unknown-model re-assign survives,
		// because LiteLLM resolves that during deployment lookup rather than in run_async_fallback.
		if let Some(first) = defaults.first()
			&& !plan.routes.contains_key("*")
		{
			plan.findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: format!(
					"LiteLLM serves unknown model names via the first default fallback {first:?}; agentgateway returns 404 for unmatched model names because wildcard matching applies only to concrete llm.models entries; add a \"*\" model manually if unknown names must be served"
				),
			});
		}
		return;
	}

	let mut explicit: IndexMap<&str, Vec<&str>> = IndexMap::new();
	for entry in explicit_fallbacks
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(Value::as_object)
	{
		for (source, targets) in entry {
			let Some(targets) = targets.as_array() else {
				continue;
			};
			explicit
				.entry(source.as_str())
				.or_insert_with(|| targets.iter().filter_map(Value::as_str).collect());
		}
	}

	let mut wildcard_routes: Vec<String> = Vec::new();
	let mut updates: Vec<(String, Vec<Vec<String>>)> = Vec::new();
	for (route_name, route) in &plan.routes {
		if route_name.contains('*') {
			if !defaults.is_empty() {
				wildcard_routes.push(route_name.clone());
			}
			continue;
		}
		let mut chain: Vec<&str> = Vec::new();
		let mut visited: HashSet<&str> = HashSet::from([route_name.as_str()]);
		extend_fallback_chain(
			route_name,
			0,
			&explicit,
			&default_names,
			&plan.routes,
			max_fallbacks,
			&mut visited,
			&mut chain,
		);
		let mut reached: HashSet<&str> = route.targets.iter().map(String::as_str).collect();
		let mut groups: Vec<Vec<String>> = Vec::new();
		for hop in chain {
			let group: Vec<String> = plan.routes[hop]
				.targets
				.iter()
				.filter(|target| reached.insert(target.as_str()))
				.cloned()
				.collect();
			if !group.is_empty() {
				groups.push(group);
			}
		}
		if groups != route.fallback_groups {
			updates.push((route_name.clone(), groups));
		}
	}

	let changed = !updates.is_empty();
	for (route_name, groups) in updates {
		plan
			.routes
			.get_mut(&route_name)
			.expect("route name taken from plan.routes")
			.fallback_groups = groups;
	}

	for route_name in wildcard_routes {
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Manual,
			message: format!(
				"Default fallbacks cannot be attached to wildcard model {route_name:?}: failover requires a virtual model and virtual model names match exactly; configure failover for requests served by this wildcard manually"
			),
		});
	}
	plan.findings.push(if changed {
		ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Approximate,
			message:
				"Flattened LiteLLM fallback recursion (per-hop explicit fallbacks, default_fallbacks at hops without one, attempted models skipped) into static priority-ordered failover targets"
					.to_string(),
		}
	} else {
		ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Exact,
			message:
				"default_fallbacks changed no routes; every chain already matches the explicit fallbacks or self-exclusion removed every candidate"
					.to_string(),
		}
	});
	if let Some(first) = defaults.first()
		&& !plan.routes.contains_key("*")
	{
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Manual,
			message: format!(
				"LiteLLM serves unknown model names via the first default fallback {first:?}; agentgateway returns 404 for unmatched model names because wildcard matching applies only to concrete llm.models entries; add a \"*\" model manually if unknown names must be served"
			),
		});
	}
}

/// Walks the LiteLLM fallback graph depth-first in attempt order, appending every model group that
/// would be tried after `node` fails.
///
/// Mirrors `run_async_fallback`: the budget check happens once per frame on entry, and `depth`
/// increments per attempted sibling within a frame and is inherited by that sibling's own frame, so
/// earlier siblings' attempts consume the descent budget of later siblings rather than capping the
/// sibling list itself. Children that were never imported consume a depth slot and visitation like
/// any attempted sibling, because LiteLLM attempts and fails them, but they are not emitted and
/// their own fallback entries are not walked.
#[allow(clippy::too_many_arguments)]
fn extend_fallback_chain<'a>(
	node: &'a str,
	depth: usize,
	explicit: &IndexMap<&'a str, Vec<&'a str>>,
	defaults: &[&'a str],
	routes: &'a IndexMap<String, ImportedRoute>,
	max_fallbacks: usize,
	visited: &mut HashSet<&'a str>,
	chain: &mut Vec<&'a str>,
) {
	if depth >= max_fallbacks {
		return;
	}
	let mut depth = depth;
	let children = explicit.get(node).map(Vec::as_slice).unwrap_or(defaults);
	for child in children.iter().copied() {
		if !visited.insert(child) {
			continue;
		}
		depth += 1;
		if !routes.contains_key(child) {
			continue;
		}
		chain.push(child);
		extend_fallback_chain(
			child,
			depth,
			explicit,
			defaults,
			routes,
			max_fallbacks,
			visited,
			chain,
		);
	}
}

fn apply_model_group_aliases(value: &Value, plan: &mut ImportPlan) {
	let source_path = "router_settings.model_group_alias";
	let Some(entries) = value.as_object() else {
		plan.findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status: ImportStatus::Unsupported,
			message: "Model group aliases must be a mapping".to_string(),
		});
		return;
	};
	let mut aliases = IndexMap::new();
	let mut hidden = HashSet::new();
	for (alias, value) in entries {
		let alias_path = format!("{source_path}.{alias}");
		match value {
			Value::String(target) if !target.is_empty() => {
				aliases.insert(alias.clone(), target.clone());
			},
			Value::String(_) => plan.findings.push(ImportFinding {
				source_path: alias_path,
				status: ImportStatus::Unsupported,
				message: "Model group alias target must be a non-empty string and was not emitted"
					.to_string(),
			}),
			Value::Object(fields) => {
				for field in fields.keys() {
					if matches!(field.as_str(), "model" | "hidden") {
						continue;
					}
					plan.findings.push(ImportFinding {
						source_path: format!("{alias_path}.{field}"),
						status: ImportStatus::Manual,
						message: "Unrecognized LiteLLM model group alias field was not emitted".to_string(),
					});
				}
				let target = match fields.get("model") {
					Some(Value::String(target)) if !target.is_empty() => Some(target.clone()),
					_ => {
						plan.findings.push(ImportFinding {
							source_path: format!("{alias_path}.model"),
							status: ImportStatus::Unsupported,
							message: "Model group alias model must be a non-empty string and was not emitted"
								.to_string(),
						});
						None
					},
				};
				let skip = match fields.get("hidden") {
					None | Some(Value::Bool(false)) => false,
					Some(Value::Bool(true)) => {
						plan.findings.push(ImportFinding {
							source_path: format!("{alias_path}.hidden"),
							status: ImportStatus::Manual,
							message: "Hidden LiteLLM model group alias requires manual handling until virtual models can be omitted from discovery"
								.to_string(),
						});
						true
					},
					Some(_) => {
						plan.findings.push(ImportFinding {
							source_path: format!("{alias_path}.hidden"),
							status: ImportStatus::Manual,
							message: "Model group alias hidden must be a boolean and the alias was not emitted"
								.to_string(),
						});
						true
					},
				};
				if let Some(target) = target {
					aliases.insert(alias.clone(), target);
					if skip {
						hidden.insert(alias.clone());
					}
				}
			},
			_ => plan.findings.push(ImportFinding {
				source_path: alias_path,
				status: ImportStatus::Unsupported,
				message: "Model group alias must be a string or object and was not emitted".to_string(),
			}),
		}
	}

	for (alias, target) in &aliases {
		if hidden.contains(alias) {
			continue;
		}
		let alias_path = format!("{source_path}.{alias}");
		if !plan.routes.contains_key(target) {
			let (status, message) = if aliases.contains_key(target) {
				(
					ImportStatus::Unsupported,
					"Model group alias chains are not supported and the alias was not emitted".to_string(),
				)
			} else {
				(
					ImportStatus::Manual,
					format!("Model group alias target {target:?} was not imported"),
				)
			};
			plan.findings.push(ImportFinding {
				source_path: alias_path,
				status,
				message,
			});
			continue;
		}
		if plan.routes.contains_key(alias) {
			if alias == target {
				plan.findings.push(ImportFinding {
					source_path: alias_path,
					status: ImportStatus::Exact,
					message: format!(
						"Model group alias {alias:?} already names this model group and was not duplicated"
					),
				});
			} else {
				plan.findings.push(ImportFinding {
					source_path: alias_path,
					status: ImportStatus::Unsupported,
					message: format!(
						"Model group alias {alias:?} conflicts with an imported model group and was not emitted"
					),
				});
			}
			continue;
		}
		plan.aliases.insert(alias.clone(), target.clone());
		plan.findings.push(ImportFinding {
			source_path: alias_path,
			status: ImportStatus::Exact,
			message: format!("Mapped LiteLLM model group alias to imported model group {target:?}"),
		});
	}
}

fn sanitize_name(name: &str) -> String {
	let sanitized = name
		.chars()
		.map(|character| {
			if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
				character
			} else {
				'-'
			}
		})
		.collect::<String>();
	if sanitized.is_empty() {
		"model".to_string()
	} else {
		sanitized
	}
}

fn imported_model_name(source: &str, public_name: &str, deployment: usize) -> String {
	format!(
		"imported/{}/{}/{}",
		sanitize_name(source),
		sanitize_name(public_name),
		deployment
	)
}

fn unique_imported_provider_name(
	source: &str,
	credential: &str,
	providers: &[ImportedProvider],
) -> String {
	let base = format!(
		"imported/{}/{}",
		sanitize_name(source),
		sanitize_name(credential)
	);
	if !providers.iter().any(|candidate| candidate.name == base) {
		return base;
	}
	for suffix in 2.. {
		let candidate = format!("{base}/{suffix}");
		if !providers.iter().any(|provider| provider.name == candidate) {
			return candidate;
		}
	}
	unreachable!()
}

#[cfg(test)]
#[path = "tests/import/cache.rs"]
mod cache_tests;

#[cfg(test)]
mod tests {
	use std::fs;
	use std::path::{Path, PathBuf};

	use super::*;

	fn fixture_path(name: &str) -> PathBuf {
		Path::new("src/tests/import/litellm").join(format!("{name}.yaml"))
	}

	fn assert_litellm_golden(name: &str) {
		let input_path = fixture_path(name);
		let input = fs::read_to_string(&input_path)
			.unwrap_or_else(|error| panic!("{}: {error}", input_path.display()));
		let result = import_config("litellm", &input)
			.unwrap_or_else(|error| panic!("{}: {error}", input_path.display()));

		insta::with_settings!({
			description => input_path.to_string_lossy().to_string(),
			omit_expression => true,
			prepend_module_to_snapshot => false,
			snapshot_path => "tests/import/litellm",
		}, {
			insta::assert_yaml_snapshot!(name, result);
		});
	}

	#[test]
	fn imports_litellm_models_load_balancing_and_fallbacks() {
		assert_litellm_golden("load-balancing-fallbacks");
	}

	#[test]
	fn imports_litellm_model_group_aliases() {
		assert_litellm_golden("model-group-alias");
	}

	#[test]
	fn reports_unsupported_provider_without_emitting_invalid_route() {
		assert_litellm_golden("unsupported-provider");
	}

	#[test]
	fn reports_unmapped_top_level_and_model_fields() {
		assert_litellm_golden("unmapped-fields");
	}

	#[test]
	fn normalizes_environment_references_in_all_mapped_values() {
		assert_litellm_golden("environment-references");
	}

	#[test]
	fn does_not_apply_capacity_weights_to_incompatible_routing() {
		assert_litellm_golden("incompatible-routing");
	}

	#[test]
	fn imports_safe_wildcard_models_and_reports_unsupported_patterns() {
		assert_litellm_golden("wildcard-model");
	}

	#[test]
	fn reports_litellm_database_settings_without_reusing_them() {
		assert_litellm_golden("database-settings");
	}

	#[test]
	fn reports_litellm_cache_settings_without_reusing_them() {
		assert_litellm_golden("cache-settings");
	}

	#[test]
	fn imports_reusable_litellm_credentials() {
		assert_litellm_golden("centralized-credentials");
	}

	#[test]
	fn imports_openai_organizations_and_fixed_upstream_headers() {
		assert_litellm_golden("openai-compatible-headers");
	}

	#[test]
	fn reports_invalid_or_ambiguous_upstream_headers() {
		assert_litellm_golden("invalid-upstream-headers");
	}

	#[test]
	fn reports_credential_conflicts_without_dropping_model_overrides() {
		assert_litellm_golden("credential-conflicts");
	}

	#[test]
	fn keeps_routing_for_a_single_model_with_fallbacks() {
		assert_litellm_golden("single-model-fallback");
	}

	#[test]
	fn maps_litellm_cooldown_settings_to_model_health_eviction() {
		assert_litellm_golden("cooldown-eviction");
	}

	#[test]
	fn does_not_emit_litellm_health_for_partial_or_invalid_pairs() {
		let mut partial = ImportPlan::default();
		apply_litellm_health(
			json!({ "allowed_fails": 3 })
				.as_object()
				.expect("router settings object"),
			&mut partial,
		);
		assert!(partial.model_health.is_none());
		assert_eq!(partial.findings.len(), 1);
		assert_eq!(partial.findings[0].status, ImportStatus::Manual);

		let mut invalid = ImportPlan::default();
		apply_litellm_health(
			json!({ "allowed_fails": i32::MAX, "cooldown_time": 60 })
				.as_object()
				.expect("router settings object"),
			&mut invalid,
		);
		assert!(invalid.model_health.is_none());
		assert_eq!(
			invalid
				.findings
				.iter()
				.map(|finding| finding.status)
				.collect::<Vec<_>>(),
			vec![ImportStatus::Manual, ImportStatus::Manual]
		);
	}

	#[test]
	fn maps_zero_litellm_allowed_fails_to_single_failure_threshold() {
		let mut plan = ImportPlan::default();
		apply_litellm_health(
			json!({ "allowed_fails": 0, "cooldown_time": 60 })
				.as_object()
				.expect("router settings object"),
			&mut plan,
		);
		assert_eq!(
			plan.model_health,
			Some(json!({
				"eviction": {
					"consecutiveFailures": 1,
					"duration": "60s",
				}
			}))
		);
		assert_eq!(
			plan
				.findings
				.iter()
				.map(|finding| finding.status)
				.collect::<Vec<_>>(),
			vec![ImportStatus::Approximate, ImportStatus::Approximate]
		);

		let mut negative = ImportPlan::default();
		apply_litellm_health(
			json!({ "allowed_fails": -1, "cooldown_time": 60 })
				.as_object()
				.expect("router settings object"),
			&mut negative,
		);
		assert!(negative.model_health.is_none());
	}

	#[test]
	fn does_not_emit_litellm_health_for_cooldown_only_input() {
		let mut plan = ImportPlan::default();
		apply_litellm_health(
			json!({ "cooldown_time": 60 })
				.as_object()
				.expect("router settings object"),
			&mut plan,
		);
		assert!(plan.model_health.is_none());
		assert_eq!(plan.findings.len(), 1);
		assert_eq!(
			plan.findings[0].source_path,
			"router_settings.cooldown_time"
		);
		assert_eq!(plan.findings[0].status, ImportStatus::Manual);
	}

	#[test]
	fn does_not_emit_litellm_health_for_valid_threshold_with_invalid_duration() {
		for cooldown_time in [json!(0), json!(-5), json!("60s")] {
			let mut plan = ImportPlan::default();
			apply_litellm_health(
				json!({ "allowed_fails": 3, "cooldown_time": cooldown_time })
					.as_object()
					.expect("router settings object"),
				&mut plan,
			);
			assert!(
				plan.model_health.is_none(),
				"cooldown_time {cooldown_time} should not be mapped"
			);
			assert_eq!(
				plan
					.findings
					.iter()
					.map(|finding| (finding.source_path.as_str(), finding.status))
					.collect::<Vec<_>>(),
				vec![
					("router_settings.allowed_fails", ImportStatus::Manual),
					("router_settings.cooldown_time", ImportStatus::Manual),
				]
			);
			assert_eq!(
				plan.findings[0].message,
				"LiteLLM allowed_fails was not mapped because cooldown_time is invalid"
			);
		}
	}

	#[test]
	fn disable_cooldowns_suppresses_litellm_health() {
		let mut plan = ImportPlan::default();
		apply_litellm_health(
			json!({
				"allowed_fails": 3,
				"cooldown_time": 60,
				"disable_cooldowns": true,
			})
			.as_object()
			.expect("router settings object"),
			&mut plan,
		);
		assert!(plan.model_health.is_none());
		assert_eq!(
			plan
				.findings
				.iter()
				.map(|finding| (finding.source_path.as_str(), finding.status))
				.collect::<Vec<_>>(),
			vec![
				("router_settings.disable_cooldowns", ImportStatus::Exact),
				("router_settings.allowed_fails", ImportStatus::Exact),
				("router_settings.cooldown_time", ImportStatus::Exact),
			]
		);
	}

	#[test]
	fn keeps_litellm_health_findings_for_invalid_disable_cooldowns() {
		let mut plan = ImportPlan::default();
		apply_litellm_health(
			json!({
				"allowed_fails": 3,
				"cooldown_time": 60,
				"disable_cooldowns": "yes",
			})
			.as_object()
			.expect("router settings object"),
			&mut plan,
		);
		assert!(plan.model_health.is_none());
		assert_eq!(
			plan
				.findings
				.iter()
				.map(|finding| (finding.source_path.as_str(), finding.status))
				.collect::<Vec<_>>(),
			vec![
				("router_settings.disable_cooldowns", ImportStatus::Manual),
				("router_settings.allowed_fails", ImportStatus::Manual),
				("router_settings.cooldown_time", ImportStatus::Manual),
			]
		);
	}

	fn find_status(result: &ImportResult, source_path: &str) -> ImportStatus {
		result
			.findings
			.iter()
			.find(|finding| finding.source_path == source_path)
			.unwrap_or_else(|| panic!("missing finding for {source_path}"))
			.status
	}

	fn imported_models(result: &ImportResult) -> &Vec<Value> {
		result.config["llm"]["models"]
			.as_array()
			.expect("generated models")
	}

	#[test]
	fn disable_cooldowns_with_fallbacks_requires_manual_migration() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: primary
  litellm_params:
    model: openai/gpt-4o
- model_name: backup
  litellm_params:
    model: openai/gpt-4o-mini
router_settings:
  fallbacks:
  - primary: [backup]
  allowed_fails: 3
  cooldown_time: 60
  disable_cooldowns: true
"#,
		)
		.expect("import litellm config");

		assert!(
			imported_models(&result)
				.iter()
				.all(|model| model.get("health").is_none())
		);
		for source_path in [
			"router_settings.disable_cooldowns",
			"router_settings.allowed_fails",
			"router_settings.cooldown_time",
		] {
			assert_eq!(find_status(&result, source_path), ImportStatus::Manual);
		}
	}

	#[test]
	fn leaves_litellm_cooldown_overrides_for_manual_migration() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: primary
  litellm_params:
    model: openai/gpt-4o
    cooldown_time: 5
- model_name: backup
  litellm_params:
    model: openai/gpt-4o-mini
router_settings:
  allowed_fails: 3
  cooldown_time: 60
"#,
		)
		.expect("import litellm config");

		let health_by_model = imported_models(&result)
			.iter()
			.map(|model| {
				(
					model["params"]["model"].as_str().expect("upstream model"),
					model.get("health").cloned(),
				)
			})
			.collect::<HashMap<_, _>>();
		assert_eq!(health_by_model["gpt-4o"], None);
		assert_eq!(
			health_by_model["gpt-4o-mini"],
			Some(json!({
				"eviction": {
					"consecutiveFailures": 4,
					"duration": "60s",
				}
			}))
		);
		assert_eq!(
			find_status(&result, "model_list[0].litellm_params.cooldown_time"),
			ImportStatus::Manual
		);
		assert_eq!(
			find_status(&result, "router_settings.allowed_fails"),
			ImportStatus::Approximate
		);
	}

	#[test]
	fn exception_specific_thresholds_suppress_generic_litellm_health() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: primary
  litellm_params:
    model: openai/gpt-4o
router_settings:
  allowed_fails: 3
  cooldown_time: 60
  allowed_fails_policy:
    RateLimitErrorAllowedFails: 10
"#,
		)
		.expect("import litellm config");

		assert!(
			imported_models(&result)
				.iter()
				.all(|model| model.get("health").is_none())
		);
		for source_path in [
			"router_settings.allowed_fails_policy",
			"router_settings.allowed_fails",
			"router_settings.cooldown_time",
		] {
			assert_eq!(find_status(&result, source_path), ImportStatus::Manual);
		}
	}

	#[test]
	fn model_info_health_overrides_suppress_health_only_for_that_deployment() {
		for (key, value) in [
			("cooldown_time", "5"),
			("allowed_fails", "0"),
			("allowed_fails_policy", "{ RateLimitErrorAllowedFails: 1 }"),
		] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: primary
  litellm_params:
    model: openai/gpt-4o
  model_info:
    {key}: {value}
- model_name: backup
  litellm_params:
    model: openai/gpt-4o-mini
router_settings:
  allowed_fails: 3
  cooldown_time: 60
"#
				),
			)
			.expect("import litellm config");

			let health_by_model = imported_models(&result)
				.iter()
				.map(|model| {
					(
						model["params"]["model"].as_str().expect("upstream model"),
						model.get("health").cloned(),
					)
				})
				.collect::<HashMap<_, _>>();
			assert_eq!(health_by_model["gpt-4o"], None);
			assert_eq!(
				health_by_model["gpt-4o-mini"],
				Some(json!({
					"eviction": {
						"consecutiveFailures": 4,
						"duration": "60s",
					}
				}))
			);
			assert_eq!(
				find_status(&result, &format!("model_list[0].model_info.{key}")),
				ImportStatus::Manual
			);
		}
	}

	#[test]
	fn applies_default_fallbacks_to_routes_without_explicit_fallbacks() {
		assert_litellm_golden("default-fallbacks");
	}

	#[test]
	fn reports_shadowed_and_noop_default_fallbacks() {
		assert_litellm_golden("default-fallbacks-shadowed");
	}

	#[test]
	fn reports_wildcard_default_fallback_limitations() {
		assert_litellm_golden("default-fallbacks-wildcard");
	}

	#[test]
	fn flattens_branching_fallbacks_with_depth_budget() {
		assert_litellm_golden("default-fallbacks-branching");
	}

	#[test]
	fn disables_fallbacks_when_max_fallbacks_is_zero() {
		assert_litellm_golden("default-fallbacks-max-zero");
	}

	#[test]
	fn reports_invalid_max_fallbacks() {
		assert_litellm_golden("default-fallbacks-max-invalid");
	}

	#[test]
	fn disables_explicit_fallbacks_when_max_fallbacks_is_zero_without_defaults() {
		assert_litellm_golden("max-fallbacks-zero-without-defaults");
	}

	#[test]
	fn reports_conditional_fallback_settings_as_manual() {
		assert_litellm_golden("conditional-fallbacks");
	}

	#[test]
	fn counts_unimported_fallback_targets_against_depth() {
		assert_litellm_golden("default-fallbacks-unimported-depth");
	}

	#[test]
	fn imports_vertex_credentials_without_identity_fallback() {
		assert_litellm_golden("vertex-credentials");
	}

	#[test]
	fn lists_registered_sources_in_stable_order() {
		assert_eq!(available_sources(), vec!["litellm"]);
	}

	const CREDENTIAL_SENTINEL: &str = "SENTINEL-vertex-secret-7f3a";

	fn find_finding<'a>(result: &'a ImportResult, source_path: &str) -> &'a ImportFinding {
		result
			.findings
			.iter()
			.find(|finding| finding.source_path == source_path)
			.unwrap_or_else(|| panic!("missing finding for {source_path}"))
	}

	fn imported_model<'a>(result: &'a ImportResult, name: &str) -> Option<&'a Value> {
		imported_models(result)
			.iter()
			.find(|model| model["name"] == name)
	}

	#[test]
	fn maps_vertex_credentials_file_to_gcp_auth() {
		let result = import_config(
			"litellm",
			&with_native_vertex_secrets(
				r#"
model_list:
- model_name: absolute
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: /var/run/secrets/vertex/credentials.json
- model_name: alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: europe-west4
    vertex_ai_credentials: /var/run/secrets/vertex/alias.json
- model_name: relative
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: secrets/credentials.json
"#,
			),
		)
		.expect("import litellm config");

		for (name, path, location, field, status) in [
			(
				"absolute",
				vertex_secret("credentials.json"),
				"us-central1",
				"model_list[0].litellm_params.vertex_credentials",
				ImportStatus::Exact,
			),
			(
				"alias",
				vertex_secret("alias.json"),
				"europe-west4",
				"model_list[1].litellm_params.vertex_ai_credentials",
				ImportStatus::Exact,
			),
			(
				"relative",
				"secrets/credentials.json".to_string(),
				"us-central1",
				"model_list[2].litellm_params.vertex_credentials",
				ImportStatus::Approximate,
			),
		] {
			let model = imported_model(&result, name).unwrap_or_else(|| panic!("{name} not emitted"));
			assert_eq!(model["provider"], "vertex");
			assert_eq!(model["params"]["vertexProject"], "example-project");
			assert_eq!(model["params"]["vertexRegion"], location);
			assert_eq!(
				model["auth"],
				json!({"gcp": {"credential": {"file": path}}})
			);
			assert_eq!(find_status(&result, field), status, "{field}");
		}
	}

	/// agentgateway opens the credential file on the host it runs on, so only paths that host treats
	/// as absolute are exact; any other path is resolved against the working directory.
	#[test]
	fn classifies_vertex_credential_paths_like_the_host() {
		let unix = "/var/run/secrets/vertex/credentials.json";
		let drive = r"C:\secrets\vertex\credentials.json";
		let drive_slash = "C:/secrets/vertex/credentials.json";
		let unc = r"\\server\share\vertex\credentials.json";
		let (absolute, relative) = if cfg!(windows) {
			(vec![drive, drive_slash, unc], vec![unix])
		} else {
			(vec![unix], vec![drive, drive_slash, unc])
		};
		for (path, status) in absolute
			.into_iter()
			.map(|path| (path, ImportStatus::Exact))
			.chain(
				["secrets/credentials.json", r"..\credentials.json"]
					.into_iter()
					.chain(relative)
					.map(|path| (path, ImportStatus::Approximate)),
			) {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: vertex
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials: '{path}'
"#
				),
			)
			.expect("import litellm config");
			let model = imported_model(&result, "vertex").unwrap_or_else(|| panic!("{path}"));
			assert_eq!(model["auth"], gcp_credential_file(path), "{path}");
			assert_eq!(
				find_status(&result, "model_list[0].litellm_params.vertex_credentials"),
				status,
				"{path}"
			);
		}
	}

	#[test]
	fn reports_ambient_vertex_credentials() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: ambient
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
"#,
		)
		.expect("import litellm config");

		let model = imported_model(&result, "ambient").expect("ambient model emitted");
		assert!(model.get("auth").is_none());
		assert_eq!(model["params"]["vertexProject"], "example-project");
		assert_eq!(model["params"]["vertexRegion"], "us-central1");
		let finding = find_finding(&result, "model_list[0].litellm_params.vertex_credentials");
		assert_eq!(finding.status, ImportStatus::Approximate);
		assert!(finding.message.contains("VERTEXAI_CREDENTIALS"));
	}

	#[test]
	fn does_not_emit_vertex_models_with_unrepresentable_credentials() {
		let input = format!(
			r#"
model_list:
- model_name: inline-json
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
- model_name: inline-mapping
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials:
      type: service_account
      private_key: {CREDENTIAL_SENTINEL}
- model_name: environment
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials: os.environ/VERTEX_CREDENTIALS_{CREDENTIAL_SENTINEL}
- model_name: malformed
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials: 42
"#
		);
		let result = import_config("litellm", &input).expect("import litellm config");

		for (index, name, status) in [
			(0, "inline-json", ImportStatus::Manual),
			(1, "inline-mapping", ImportStatus::Manual),
			(2, "environment", ImportStatus::Manual),
			(3, "malformed", ImportStatus::Unsupported),
		] {
			assert!(
				imported_model(&result, name).is_none(),
				"{name} must not fall back to ambient credentials"
			);
			let field = format!("model_list[{index}].litellm_params.vertex_credentials");
			let finding = find_finding(&result, &field);
			assert_eq!(finding.status, status, "{field}");
			assert!(finding.message.contains("not emitted"), "{field}");
			assert!(
				!result.findings.iter().any(|finding| finding.source_path
					== format!("model_list[{index}]")
					&& finding.status == ImportStatus::Exact),
				"{name} must not be reported as imported"
			);
		}
		let serialized = serde_json::to_string(&result).expect("serialize result");
		assert!(!serialized.contains(CREDENTIAL_SENTINEL));
	}

	#[test]
	fn resolves_conflicting_vertex_credential_settings_like_litellm() {
		let result = import_config(
			"litellm",
			&with_native_vertex_secrets(
				r#"
credential_list:
- credential_name: shared-vertex
  credential_values:
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: /var/run/secrets/vertex/shared.json
    vertex_ai_credentials: /var/run/secrets/vertex/shared-alias.json
model_list:
- model_name: both-keys
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/primary.json
    vertex_ai_credentials: /var/run/secrets/vertex/ignored.json
- model_name: shared
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
- model_name: model-override
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    litellm_credential_name: shared-vertex
    vertex_credentials: /var/run/secrets/vertex/override.json
- model_name: model-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    litellm_credential_name: shared-vertex
    vertex_ai_credentials: /var/run/secrets/vertex/alias.json
"#,
			),
		)
		.expect("import litellm config");

		let alias = imported_model(&result, "model-alias").expect("model-alias emitted");
		assert_eq!(
			alias["auth"],
			json!({"gcp": {"credential": {"file": vertex_secret("shared.json")}}})
		);
		assert_eq!(
			find_status(
				&result,
				"model_list[3].litellm_params.vertex_ai_credentials"
			),
			ImportStatus::Manual
		);
		assert_eq!(
			find_status(&result, "model_list[2].litellm_params.vertex_credentials"),
			ImportStatus::Exact
		);

		let both = imported_model(&result, "both-keys").expect("both-keys emitted");
		assert_eq!(
			both["auth"],
			json!({"gcp": {"credential": {"file": vertex_secret("primary.json")}}})
		);
		assert_eq!(
			find_status(
				&result,
				"model_list[0].litellm_params.vertex_ai_credentials"
			),
			ImportStatus::Manual
		);

		let shared = imported_model(&result, "shared").expect("shared emitted");
		assert_eq!(
			shared["auth"],
			json!({"gcp": {"credential": {"file": vertex_secret("shared.json")}}})
		);
		assert_eq!(
			find_status(
				&result,
				"credential_list[0].credential_values.vertex_credentials"
			),
			ImportStatus::Exact
		);
		// No model keeps the credential's `vertex_credentials` out, so its alias is never read.
		let finding = find_finding(
			&result,
			"credential_list[0].credential_values.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"LiteLLM uses vertex_credentials when both are set; this value was ignored"
		);

		let overridden = imported_model(&result, "model-override").expect("model-override emitted");
		assert_eq!(
			overridden["auth"],
			json!({"gcp": {"credential": {"file": vertex_secret("override.json")}}})
		);
		let providers = result.config["llm"]["providers"]
			.as_array()
			.expect("generated providers");
		for model in [shared, overridden] {
			let reference = &model["provider"]["reference"];
			let provider = providers
				.iter()
				.find(|provider| &provider["name"] == reference)
				.expect("referenced provider");
			assert_eq!(provider["params"]["vertexProject"], "example-project");
			assert_eq!(provider["params"]["vertexRegion"], "us-central1");
			assert!(provider.get("defaults").is_none());
		}
	}

	#[test]
	fn does_not_emit_vertex_models_referencing_unrepresentable_shared_credentials() {
		let result = import_config(
			"litellm",
			&format!(
				r#"
credential_list:
- credential_name: inline-vertex
  credential_values:
    vertex_project: example-project
    vertex_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
- credential_name: inline-alias
  credential_values:
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/shared.json
    vertex_ai_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
model_list:
- model_name: shared-inline
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: inline-vertex
- model_name: shared-inline-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: inline-alias
    vertex_credentials: ""
"#
			),
		)
		.expect("import litellm config");

		assert!(imported_model(&result, "shared-inline").is_none());
		assert!(result.config["llm"].get("providers").is_none());
		assert_eq!(
			find_status(
				&result,
				"credential_list[0].credential_values.vertex_credentials"
			),
			ImportStatus::Manual
		);

		// An empty model-level `vertex_credentials` makes LiteLLM read the credential's alias.
		assert!(imported_model(&result, "shared-inline-alias").is_none());
		let finding = find_finding(
			&result,
			"credential_list[1].credential_values.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Manual);
		assert!(
			finding
				.message
				.starts_with("Inline Vertex AI credential JSON is not copied"),
			"{}",
			finding.message
		);
		let finding = find_finding(
			&result,
			"model_list[1].litellm_params.litellm_credential_name",
		);
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"The referenced LiteLLM credential holds Vertex AI credentials that cannot be mapped safely; the model was not emitted"
		);
		assert!(
			!result
				.findings
				.iter()
				.any(|finding| finding.source_path == "model_list[1]")
		);
		let serialized = serde_json::to_string(&result).expect("serialize result");
		assert!(!serialized.contains(CREDENTIAL_SENTINEL));
	}

	fn model_names(result: &ImportResult) -> Vec<&str> {
		imported_models(result)
			.iter()
			.map(|model| model["name"].as_str().expect("model name"))
			.collect()
	}

	fn gcp_credential_file(path: &str) -> Value {
		json!({"gcp": {"credential": {"file": path}}})
	}

	/// A credential directory that is absolute on the test host. `Path::is_absolute` needs a drive
	/// or UNC prefix on Windows, so the Unix path alone would be imported as a relative file there.
	const VERTEX_SECRETS_DIR: &str = if cfg!(windows) {
		r"C:\var\run\secrets\vertex\"
	} else {
		"/var/run/secrets/vertex/"
	};

	fn vertex_secret(name: &str) -> String {
		format!("{VERTEX_SECRETS_DIR}{name}")
	}

	/// Points the `/var/run/secrets/vertex/` paths in a fixture at [`VERTEX_SECRETS_DIR`].
	fn with_native_vertex_secrets(config: &str) -> String {
		config.replace("/var/run/secrets/vertex/", VERTEX_SECRETS_DIR)
	}

	#[test]
	fn does_not_emit_vertex_models_with_unresolvable_credential_references() {
		let result = import_config(
			"litellm",
			r#"
credential_list:
- credential_name: duplicated
  credential_values:
    vertex_credentials: /var/run/secrets/vertex/first.json
- credential_name: duplicated
  credential_values:
    vertex_credentials: /var/run/secrets/vertex/second.json
model_list:
- model_name: missing-reference
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: undefined
- model_name: duplicate-reference
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: duplicated
- model_name: pool
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/pool.json
- model_name: pool
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    vertex_project: example-project
    litellm_credential_name: undefined
- model_name: pool
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    vertex_project: example-project
    litellm_credential_name: duplicated
- model_name: own-file
  litellm_params:
    model: vertex_ai/gemini-2.5-pro
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/own.json
    litellm_credential_name: undefined
router_settings:
  fallbacks:
  - pool: [missing-reference, duplicate-reference]
"#,
		)
		.expect("import litellm config");

		// Only deployments with their own credential file remain, so `pool` is a single model
		// instead of a weighted or failover route with ambient targets.
		assert_eq!(model_names(&result), ["pool", "own-file"]);
		assert_eq!(
			imported_model(&result, "pool").expect("pool emitted")["auth"],
			gcp_credential_file("/var/run/secrets/vertex/pool.json")
		);
		assert_eq!(
			imported_model(&result, "own-file").expect("own-file emitted")["auth"],
			gcp_credential_file("/var/run/secrets/vertex/own.json")
		);
		assert!(result.config["llm"].get("virtualModels").is_none());
		assert!(result.config["llm"].get("providers").is_none());

		for (index, reason) in [
			(0, "is not defined"),
			(1, "is duplicated"),
			(3, "is not defined"),
			(4, "is duplicated"),
		] {
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.litellm_credential_name"),
			);
			assert_eq!(finding.status, ImportStatus::Unsupported, "{index}");
			assert!(finding.message.contains(reason), "{}", finding.message);
			assert!(
				finding.message.contains("the model was not emitted"),
				"{}",
				finding.message
			);
			assert!(
				!result
					.findings
					.iter()
					.any(|finding| finding.source_path == format!("model_list[{index}]")),
				"model_list[{index}] must not be reported as imported"
			);
		}
		assert!(
			!result
				.findings
				.iter()
				.any(|finding| finding.message.contains("application default credentials")),
			"no emitted model may rely on ambient credentials"
		);
		for name in ["missing-reference", "duplicate-reference"] {
			assert!(result.findings.iter().any(|finding| {
				finding.source_path == "router_settings.fallbacks"
					&& finding.status == ImportStatus::Manual
					&& finding.message == format!("Fallback target model {name:?} was not imported")
			}));
		}

		// A model-level `vertex_credentials` wins in LiteLLM whatever the reference resolves to.
		assert_eq!(find_status(&result, "model_list[5]"), ImportStatus::Exact);
		let finding = find_finding(
			&result,
			"model_list[5].litellm_params.litellm_credential_name",
		);
		assert_eq!(finding.status, ImportStatus::Unsupported);
		assert!(
			finding
				.message
				.contains("is not defined and was not applied")
		);
	}

	#[test]
	fn uses_shared_vertex_credentials_over_rejected_model_alias() {
		let input = format!(
			r#"
credential_list:
- credential_name: shared-vertex
  credential_values:
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: /var/run/secrets/vertex/shared.json
- credential_name: project-only
  credential_values:
    vertex_project: example-project
model_list:
- model_name: alias-inline-json
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_ai_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
- model_name: alias-inline-mapping
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_ai_credentials:
      type: service_account
      private_key: {CREDENTIAL_SENTINEL}
- model_name: alias-environment
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_ai_credentials: os.environ/VERTEX_CREDENTIALS_{CREDENTIAL_SENTINEL}
- model_name: alias-malformed
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_ai_credentials: 42
- model_name: alias-without-shared-file
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: project-only
    vertex_ai_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
- model_name: alias-after-empty-vertex-credentials
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_credentials: ""
    vertex_ai_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
"#
		);
		let result =
			import_config("litellm", &with_native_vertex_secrets(&input)).expect("import litellm config");

		// LiteLLM reads the credential's `vertex_credentials` before the model's alias.
		let emitted = [
			"alias-inline-json",
			"alias-inline-mapping",
			"alias-environment",
		];
		assert_eq!(model_names(&result), emitted);
		assert!(result.config["llm"].get("virtualModels").is_none());
		for (index, name) in emitted.into_iter().enumerate() {
			let model = imported_model(&result, name).expect("model emitted");
			assert_eq!(
				model["auth"],
				gcp_credential_file(&vertex_secret("shared.json")),
				"{name}"
			);
			assert_eq!(
				model["provider"]["reference"], "imported/litellm/shared-vertex",
				"{name}"
			);
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.vertex_ai_credentials"),
			);
			assert_eq!(finding.status, ImportStatus::Manual, "{name}");
			assert_eq!(
				finding.message,
				"LiteLLM uses vertex_credentials from credential \"shared-vertex\" over this value; this value was ignored",
				"{name}"
			);
			assert_eq!(
				find_status(&result, &format!("model_list[{index}]")),
				ImportStatus::Exact,
				"{name}"
			);
			assert_eq!(
				find_status(
					&result,
					&format!("model_list[{index}].litellm_params.litellm_credential_name")
				),
				ImportStatus::Exact,
				"{name}"
			);
		}
		assert_eq!(
			find_status(
				&result,
				"credential_list[0].credential_values.vertex_credentials"
			),
			ImportStatus::Exact
		);

		// LiteLLM refuses to load a deployment whose alias is neither a string nor a mapping. A
		// credential without `vertex_credentials`, or a model that sets `vertex_credentials` to an
		// empty string, leaves the rejected alias in effect.
		for (index, status) in [
			(3, ImportStatus::Unsupported),
			(4, ImportStatus::Manual),
			(5, ImportStatus::Manual),
		] {
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.vertex_ai_credentials"),
			);
			assert_eq!(finding.status, status, "{index}");
			assert!(
				finding.message.ends_with("The model was not emitted"),
				"{}",
				finding.message
			);
			assert!(
				!result.findings.iter().any(|finding| {
					finding.source_path == format!("model_list[{index}]")
						|| finding.source_path
							== format!("model_list[{index}].litellm_params.litellm_credential_name")
				}),
				"model_list[{index}] must not be reported as imported or blamed on its credential"
			);
		}
		let serialized = serde_json::to_string(&result).expect("serialize result");
		assert!(!serialized.contains(CREDENTIAL_SENTINEL));
	}

	#[test]
	fn does_not_emit_vertex_alias_models_when_duplicated_credentials_set_vertex_credentials() {
		let result = import_config(
			"litellm",
			&with_native_vertex_secrets(
				r#"
credential_list:
- credential_name: duplicated
  credential_values:
    vertex_credentials: /var/run/secrets/vertex/first.json
- credential_name: duplicated
  credential_values:
    vertex_credentials: /var/run/secrets/vertex/second.json
- credential_name: duplicated-project
  credential_values:
    vertex_project: example-project
- credential_name: duplicated-project
  credential_values:
    vertex_location: us-central1
model_list:
- model_name: alias-file
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: duplicated
    vertex_ai_credentials: /var/run/secrets/vertex/alias.json
- model_name: own-file
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: duplicated
    vertex_credentials: /var/run/secrets/vertex/own.json
- model_name: alias-unaffected
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: duplicated-project
    vertex_ai_credentials: /var/run/secrets/vertex/unaffected.json
- model_name: empty-then-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: duplicated
    vertex_credentials: ""
    vertex_ai_credentials: /var/run/secrets/vertex/kept.json
"#,
			),
		)
		.expect("import litellm config");

		// LiteLLM reads a credential's `vertex_credentials` before the model's alias, so only a
		// duplicate that sets it can change the outcome. LiteLLM would load the first duplicate's
		// file for `alias-file`; the importer does not rank duplicates and omits it instead.
		assert_eq!(
			model_names(&result),
			["own-file", "alias-unaffected", "empty-then-alias"]
		);
		assert!(result.config["llm"].get("virtualModels").is_none());
		let finding = find_finding(
			&result,
			"model_list[0].litellm_params.litellm_credential_name",
		);
		assert_eq!(finding.status, ImportStatus::Unsupported);
		assert_eq!(
			finding.message,
			"LiteLLM credential \"duplicated\" is duplicated, so the Vertex AI credentials for this model are unknown; the model was not emitted"
		);
		let finding = find_finding(
			&result,
			"model_list[0].litellm_params.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"Duplicated credential \"duplicated\" sets vertex_credentials, which LiteLLM reads before this value; this value was not mapped"
		);
		assert!(
			!result
				.findings
				.iter()
				.any(|finding| finding.source_path == "model_list[0]")
		);

		for (index, name, field, path) in [
			(
				1,
				"own-file",
				"vertex_credentials",
				vertex_secret("own.json"),
			),
			(
				2,
				"alias-unaffected",
				"vertex_ai_credentials",
				vertex_secret("unaffected.json"),
			),
			(
				3,
				"empty-then-alias",
				"vertex_ai_credentials",
				vertex_secret("kept.json"),
			),
		] {
			assert_eq!(
				imported_model(&result, name).expect("model emitted")["auth"],
				gcp_credential_file(&path),
				"{name}"
			);
			assert_eq!(
				find_status(
					&result,
					&format!("model_list[{index}].litellm_params.{field}")
				),
				ImportStatus::Exact,
				"{name}"
			);
			assert_eq!(
				find_status(&result, &format!("model_list[{index}]")),
				ImportStatus::Exact,
				"{name}"
			);
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.litellm_credential_name"),
			);
			assert_eq!(finding.status, ImportStatus::Unsupported, "{name}");
			assert!(
				finding
					.message
					.ends_with("is duplicated and was not applied"),
				"{}",
				finding.message
			);
		}

		// An empty model-level `vertex_credentials` keeps every duplicate's value out, so the
		// model's alias is used whichever duplicate LiteLLM picks.
		let finding = find_finding(&result, "model_list[3].litellm_params.vertex_credentials");
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"LiteLLM keeps this empty value instead of vertex_credentials from credential \"duplicated\"; that value was not used for this model"
		);
	}

	#[test]
	fn keeps_model_vertex_alias_when_vertex_credentials_is_an_empty_string() {
		let result = import_config(
			"litellm",
			&with_native_vertex_secrets(
				r#"
credential_list:
- credential_name: shared-vertex
  credential_values:
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: /var/run/secrets/vertex/shared.json
- credential_name: alias-only
  credential_values:
    vertex_project: example-project
    vertex_ai_credentials: /var/run/secrets/vertex/credential-alias.json
- credential_name: both-fields
  credential_values:
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/both.json
    vertex_ai_credentials: /var/run/secrets/vertex/both-alias.json
model_list:
- model_name: empty-with-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_credentials: ""
    vertex_ai_credentials: /var/run/secrets/vertex/alias.json
- model_name: null-with-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_credentials: null
    vertex_ai_credentials: /var/run/secrets/vertex/alias.json
- model_name: empty-without-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_credentials: ""
- model_name: empty-credential-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: alias-only
    vertex_credentials: ""
- model_name: empty-credential-both
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: both-fields
    vertex_credentials: ""
- model_name: empty-both-credential-both
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: both-fields
    vertex_credentials: ""
    vertex_ai_credentials: ""
- model_name: empty-alias-credential-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: alias-only
    vertex_ai_credentials: ""
"#,
			),
		)
		.expect("import litellm config");

		// LiteLLM fills each key from the credential only when the model leaves that key unset; an
		// empty string counts as set, null does not. With `vertex_credentials` kept out it reads the
		// credential's alias, which the credential keeps even when it also sets `vertex_credentials`.
		let model = imported_model(&result, "empty-credential-both").expect("model emitted");
		assert_eq!(
			model["auth"]["gcp"]["credential"]["file"],
			vertex_secret("both-alias.json")
		);
		assert_eq!(
			model["provider"]["reference"],
			"imported/litellm/both-fields"
		);
		let finding = find_finding(
			&result,
			"credential_list[2].credential_values.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Exact);
		assert_eq!(
			finding.message,
			"Mapped Vertex AI credential file to auth.gcp.credential"
		);
		let finding = find_finding(&result, "model_list[4].litellm_params.vertex_credentials");
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"LiteLLM keeps this empty value instead of vertex_credentials from credential \"both-fields\", so this model uses vertex_ai_credentials from that credential"
		);
		assert_eq!(find_status(&result, "model_list[4]"), ImportStatus::Exact);
		assert_eq!(
			find_status(
				&result,
				"model_list[4].litellm_params.litellm_credential_name"
			),
			ImportStatus::Exact
		);

		assert_eq!(
			imported_model(&result, "empty-with-alias").expect("model emitted")["auth"],
			gcp_credential_file(&vertex_secret("alias.json"))
		);
		assert_eq!(
			model_names(&result),
			[
				"empty-with-alias",
				"null-with-alias",
				"empty-credential-alias",
				"empty-credential-both"
			]
		);
		assert!(result.config["llm"].get("virtualModels").is_none());
		for name in ["empty-with-alias", "null-with-alias"] {
			assert_eq!(
				imported_model(&result, name).expect("model emitted")["provider"]["reference"],
				"imported/litellm/shared-vertex",
				"{name}"
			);
		}
		let finding = find_finding(
			&result,
			"model_list[0].litellm_params.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Exact);
		assert_eq!(
			finding.message,
			"Mapped Vertex AI credential file to auth.gcp.credential"
		);
		let finding = find_finding(&result, "model_list[0].litellm_params.vertex_credentials");
		assert_eq!(finding.status, ImportStatus::Manual);
		assert_eq!(
			finding.message,
			"LiteLLM keeps this empty value instead of vertex_credentials from credential \"shared-vertex\"; that value was not used for this model"
		);

		assert_eq!(
			imported_model(&result, "null-with-alias").expect("model emitted")["auth"],
			gcp_credential_file(&vertex_secret("shared.json"))
		);
		let finding = find_finding(
			&result,
			"model_list[1].litellm_params.vertex_ai_credentials",
		);
		assert_eq!(finding.status, ImportStatus::Manual);
		assert!(
			finding.message.ends_with("this value was ignored"),
			"{}",
			finding.message
		);

		// Without a model-level alias LiteLLM uses the credential's alias or its ambient identity,
		// never the credential's `vertex_credentials`.
		let model = imported_model(&result, "empty-credential-alias").expect("model emitted");
		assert_eq!(
			model["auth"],
			gcp_credential_file(&vertex_secret("credential-alias.json"))
		);
		assert_eq!(
			model["provider"]["reference"],
			"imported/litellm/alias-only"
		);
		assert_eq!(
			find_status(
				&result,
				"credential_list[1].credential_values.vertex_ai_credentials"
			),
			ImportStatus::Exact
		);
		assert_eq!(find_status(&result, "model_list[3]"), ImportStatus::Exact);

		// Stricter than LiteLLM, which uses its ambient identity once the model's empty values have
		// kept out every file the credential supplies. These are omitted.
		for (index, credential_name, field) in [
			(2, "shared-vertex", "vertex_credentials"),
			(5, "both-fields", "vertex_credentials"),
			(6, "alias-only", "vertex_ai_credentials"),
		] {
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.litellm_credential_name"),
			);
			assert_eq!(finding.status, ImportStatus::Unsupported, "{index}");
			assert_eq!(
				finding.message,
				format!(
					"LiteLLM credential {credential_name:?} is not read for {field} because the model sets an empty value, so the Vertex AI credentials for this model are unknown; the model was not emitted"
				),
				"{index}"
			);
			assert!(
				!result
					.findings
					.iter()
					.any(|finding| finding.source_path == format!("model_list[{index}]")),
				"model_list[{index}] must not be reported as imported"
			);
		}
		assert!(
			!result
				.findings
				.iter()
				.any(|finding| finding.message.contains("application default credentials"))
		);
	}

	#[test]
	fn does_not_use_shared_vertex_alias_when_model_alias_is_an_empty_string() {
		let result = import_config(
			"litellm",
			&with_native_vertex_secrets(
				r#"
credential_list:
- credential_name: alias-only
  credential_values:
    vertex_project: example-project
    vertex_ai_credentials: /var/run/secrets/vertex/credential-alias.json
- credential_name: primary-only
  credential_values:
    vertex_project: example-project
    vertex_credentials: /var/run/secrets/vertex/shared.json
model_list:
- model_name: empty-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: alias-only
    vertex_ai_credentials: ""
- model_name: empty-alias-and-primary
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: alias-only
    vertex_credentials: ""
    vertex_ai_credentials: ""
- model_name: null-alias
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: alias-only
    vertex_ai_credentials: null
- model_name: empty-alias-shared-primary
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: primary-only
    vertex_ai_credentials: ""
- model_name: empty-alias-unreferenced
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_ai_credentials: ""
"#,
			),
		)
		.expect("import litellm config");

		// An empty model-level alias counts as set, so LiteLLM does not read the credential's alias
		// and uses its ambient identity. Stricter than LiteLLM: the model is omitted.
		assert_eq!(
			imported_model(&result, "empty-alias").map(|model| &model["auth"]),
			None
		);
		assert_eq!(
			model_names(&result),
			[
				"null-alias",
				"empty-alias-shared-primary",
				"empty-alias-unreferenced"
			]
		);
		for index in [0, 1] {
			let finding = find_finding(
				&result,
				&format!("model_list[{index}].litellm_params.litellm_credential_name"),
			);
			assert_eq!(finding.status, ImportStatus::Unsupported, "{index}");
			assert_eq!(
				finding.message,
				"LiteLLM credential \"alias-only\" is not read for vertex_ai_credentials because the model sets an empty value, so the Vertex AI credentials for this model are unknown; the model was not emitted",
				"{index}"
			);
			assert!(
				!result
					.findings
					.iter()
					.any(|finding| finding.source_path == format!("model_list[{index}]")),
				"model_list[{index}] must not be reported as imported"
			);
		}

		assert_eq!(
			imported_model(&result, "null-alias").expect("model emitted")["auth"],
			gcp_credential_file(&vertex_secret("credential-alias.json"))
		);
		assert_eq!(
			find_status(
				&result,
				"credential_list[0].credential_values.vertex_ai_credentials"
			),
			ImportStatus::Exact
		);
		assert_eq!(
			imported_model(&result, "empty-alias-shared-primary").expect("model emitted")["auth"],
			gcp_credential_file(&vertex_secret("shared.json"))
		);
		assert_eq!(
			find_status(
				&result,
				"credential_list[1].credential_values.vertex_credentials"
			),
			ImportStatus::Exact
		);
		for index in [2, 3] {
			assert_eq!(
				find_status(&result, &format!("model_list[{index}]")),
				ImportStatus::Exact,
				"{index}"
			);
		}

		let model = imported_model(&result, "empty-alias-unreferenced").expect("model emitted");
		assert!(model.get("auth").is_none());
		let finding = find_finding(&result, "model_list[4].litellm_params.vertex_credentials");
		assert_eq!(finding.status, ImportStatus::Approximate);
		assert!(finding.message.contains("application default credentials"));
	}

	#[test]
	fn leaves_vertex_credentials_on_other_providers_for_manual_review() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
    api_key: os.environ/OPENAI_API_KEY
    vertex_credentials: /var/run/secrets/vertex/credentials.json
"#,
		)
		.expect("import litellm config");

		let model = imported_model(&result, "chat").expect("chat emitted");
		assert!(model.get("auth").is_none());
		assert_eq!(model["params"]["apiKey"], "$OPENAI_API_KEY");
		assert_eq!(
			find_status(&result, "model_list[0].litellm_params.vertex_credentials"),
			ImportStatus::Manual
		);
		assert_eq!(find_status(&result, "model_list[0]"), ImportStatus::Exact);
	}

	async fn load_native(
		config: &Value,
	) -> anyhow::Result<crate::types::local::NormalizedLocalConfig> {
		let yaml = crate::yaml::to_string(config)?;
		crate::types::local::NormalizedLocalConfig::from(
			&crate::config::parse_config("{}".to_string(), None)?,
			&crate::resource_manager::ResourceFetcher::files_only(),
			crate::types::agent::ListenerTarget {
				gateway_name: "name".into(),
				gateway_namespace: "ns".into(),
				listener_name: None,
				port: None,
			},
			&yaml,
		)
		.await
	}

	/// Whether each loaded Vertex AI backend authenticates with an explicit GCP credential.
	fn vertex_backends_with_explicit_gcp_credential(
		config: &crate::types::local::NormalizedLocalConfig,
	) -> Vec<bool> {
		use crate::http::auth::{BackendAuth, BackendAuthKind, GcpAuth};
		use crate::types::agent::{Backend, BackendTrafficPolicy};
		config
			.backends
			.iter()
			.filter(|backend| {
				let Backend::AI(_, ai) = &backend.backend else {
					return false;
				};
				ai.providers
					.iter()
					.iter()
					.any(|(provider, _)| matches!(provider.provider, crate::llm::AIProvider::Vertex(_)))
			})
			.map(|backend| {
				backend.inline_policies.iter().any(|policy| {
					matches!(
						policy,
						BackendTrafficPolicy::BackendAuth(BackendAuth {
							kind: Some(BackendAuthKind::Gcp(GcpAuth::AccessToken {
								credential: Some(_),
								..
							})),
							..
						})
					)
				})
			})
			.collect()
	}

	fn has_explicit_vertex_gcp_credential(
		config: &crate::types::local::NormalizedLocalConfig,
	) -> bool {
		vertex_backends_with_explicit_gcp_credential(config).contains(&true)
	}

	/// The project of each loaded Vertex AI backend.
	fn vertex_backend_projects(config: &crate::types::local::NormalizedLocalConfig) -> Vec<String> {
		use crate::types::agent::Backend;
		config
			.backends
			.iter()
			.filter_map(|backend| {
				let Backend::AI(_, ai) = &backend.backend else {
					return None;
				};
				ai.providers
					.iter()
					.iter()
					.find_map(|(provider, _)| match &provider.provider {
						crate::llm::AIProvider::Vertex(vertex) => Some(vertex.project_id.to_string()),
						_ => None,
					})
			})
			.collect()
	}

	fn write_synthetic_external_account(dir: &std::path::Path) -> std::path::PathBuf {
		let credential_path = dir.join("credentials.json");
		let subject_token_path = dir.join("token");
		fs::write(&subject_token_path, "synthetic-subject-token").expect("write token");
		fs::write(
			&credential_path,
			json!({
				"type": "external_account",
				"audience": "//iam.googleapis.com/projects/0/locations/global/workloadIdentityPools/pool/providers/provider",
				"subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
				"token_url": "https://sts.googleapis.com/v1/token",
				"credential_source": {"file": subject_token_path},
			})
			.to_string(),
		)
		.expect("write credential");
		credential_path
	}

	#[tokio::test]
	async fn native_loader_gets_no_ambient_vertex_backend_for_unresolved_or_superseded_credentials() {
		let dir = tempfile::tempdir().expect("tempdir");
		let credential_path = write_synthetic_external_account(dir.path());
		let input = format!(
			r#"
credential_list:
- credential_name: shared-vertex
  credential_values:
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: {path}
- credential_name: duplicated
  credential_values:
    vertex_credentials: {path}
- credential_name: duplicated
  credential_values:
    vertex_credentials: {path}
model_list:
- model_name: alias-inline-json
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: shared-vertex
    vertex_ai_credentials: '{{"type": "service_account", "private_key": "{CREDENTIAL_SENTINEL}"}}'
- model_name: missing-reference
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
    litellm_credential_name: undefined
- model_name: duplicate-reference
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
    litellm_credential_name: duplicated
"#,
			path = credential_path.display()
		);
		let result = import_config("litellm", &input).expect("import litellm config");
		let loaded = load_native(&result.config)
			.await
			.expect("native loader accepts the imported configuration");
		assert_eq!(
			vertex_backends_with_explicit_gcp_credential(&loaded),
			[true],
			"only alias-inline-json loads, with the shared credential file"
		);
	}

	#[tokio::test]
	async fn does_not_emit_vertex_models_without_a_resolved_project() {
		let dir = tempfile::tempdir().expect("tempdir");
		let credential_path = write_synthetic_external_account(dir.path());
		let input = format!(
			r#"
credential_list:
- credential_name: with-project
  credential_values:
    vertex_project: example-project
    vertex_credentials: {path}
- credential_name: without-project
  credential_values:
    vertex_location: us-central1
    vertex_credentials: {path}
model_list:
- model_name: file-without-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_location: us-central1
    vertex_credentials: {path}
- model_name: shared-file-without-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: without-project
- model_name: ambient-without-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
- model_name: project-from-credential
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: with-project
- model_name: project-from-model
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    litellm_credential_name: without-project
- model_name: openai
  litellm_params:
    model: openai/gpt-4o
    api_key: synthetic-openai-key
"#,
			path = credential_path.display()
		);
		let result = import_config("litellm", &input).expect("import litellm config");

		// LiteLLM reads a missing project from the credential file or its environment. agentgateway
		// requires `vertexProject`, so a model without one would stop the gateway from starting.
		assert_eq!(
			model_names(&result),
			["project-from-credential", "project-from-model", "openai"]
		);
		for index in 0..3 {
			let model_path = format!("model_list[{index}]");
			let finding = find_finding(
				&result,
				&format!("{model_path}.litellm_params.vertex_project"),
			);
			assert_eq!(finding.status, ImportStatus::Manual, "{index}");
			assert!(
				finding.message.contains("vertexProject")
					&& finding.message.ends_with("The model was not emitted"),
				"{}",
				finding.message
			);
			assert!(
				!result.findings.iter().any(|finding| {
					finding.status == ImportStatus::Exact
						&& (finding.source_path == model_path
							|| finding.source_path.starts_with(&format!("{model_path}.")))
				}),
				"{model_path} must not be reported as imported"
			);
		}

		// The check follows the credential merge: a project from the referenced credential counts,
		// as does the model's own next to a credential without one.
		let path = credential_path.to_str().expect("utf-8 path");
		let shared = imported_model(&result, "project-from-credential").expect("model emitted");
		assert_eq!(shared["auth"], gcp_credential_file(path));
		assert_eq!(
			shared["provider"]["reference"],
			"imported/litellm/with-project"
		);
		assert_eq!(
			result.config["llm"]["providers"][0]["params"]["vertexProject"],
			"example-project"
		);
		assert_eq!(find_status(&result, "model_list[3]"), ImportStatus::Exact);
		let inline = imported_model(&result, "project-from-model").expect("model emitted");
		assert_eq!(inline["auth"], gcp_credential_file(path));
		assert_eq!(inline["params"]["vertexProject"], "example-project");
		assert_eq!(find_status(&result, "model_list[4]"), ImportStatus::Exact);

		let loaded = load_native(&result.config)
			.await
			.expect("native loader accepts the imported configuration");
		assert_eq!(
			vertex_backends_with_explicit_gcp_credential(&loaded),
			[true, true]
		);
	}

	#[tokio::test]
	async fn inherits_vertex_project_from_credential_when_model_project_is_null() {
		let dir = tempfile::tempdir().expect("tempdir");
		let credential_path = write_synthetic_external_account(dir.path());
		let input = format!(
			r#"
credential_list:
- credential_name: with-project
  credential_values:
    vertex_project: shared-project
    vertex_credentials: {path}
- credential_name: without-project
  credential_values:
    vertex_location: us-central1
    vertex_credentials: {path}
- credential_name: null-project
  credential_values:
    vertex_project: null
    vertex_credentials: {path}
- credential_name: empty-project
  credential_values:
    vertex_project: ""
    vertex_credentials: {path}
model_list:
- model_name: null-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: null
    litellm_credential_name: with-project
- model_name: null-project-own-region
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: null
    vertex_location: europe-west4
    litellm_credential_name: with-project
- model_name: model-project-wins
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: model-project
    litellm_credential_name: with-project
- model_name: null-project-without-shared-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: null
    litellm_credential_name: without-project
- model_name: shared-null-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: null-project
- model_name: empty-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: ""
    litellm_credential_name: with-project
- model_name: shared-empty-project
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    litellm_credential_name: empty-project
- model_name: openai
  litellm_params:
    model: openai/gpt-4o
    api_key: synthetic-openai-key
"#,
			path = credential_path.display()
		);
		let result = import_config("litellm", &input).expect("import litellm config");

		// LiteLLM fills a null `vertex_project` from the referenced credential, like an absent one.
		assert_eq!(
			model_names(&result),
			[
				"null-project",
				"null-project-own-region",
				"model-project-wins",
				"openai"
			]
		);
		let path = credential_path.to_str().expect("utf-8 path");
		let shared = imported_model(&result, "null-project").expect("model emitted");
		assert_eq!(
			shared["provider"]["reference"],
			"imported/litellm/with-project"
		);
		assert_eq!(shared["params"], json!({"model": "gemini-2.5-flash"}));
		assert_eq!(
			result.config["llm"]["providers"][0]["params"]["vertexProject"],
			"shared-project"
		);
		let inline = imported_model(&result, "null-project-own-region").expect("model emitted");
		assert_eq!(inline["params"]["vertexProject"], "shared-project");
		assert_eq!(inline["params"]["vertexRegion"], "europe-west4");
		let explicit = imported_model(&result, "model-project-wins").expect("model emitted");
		assert_eq!(explicit["params"]["vertexProject"], "model-project");
		for (index, model) in [shared, inline, explicit].into_iter().enumerate() {
			let model_path = format!("model_list[{index}]");
			assert_eq!(model["auth"], gcp_credential_file(path), "{index}");
			assert_eq!(find_status(&result, &model_path), ImportStatus::Exact);
			assert!(
				!result.findings.iter().any(|finding| {
					finding.source_path == format!("{model_path}.litellm_params.vertex_project")
				}),
				"{model_path} has a project"
			);
		}

		// A null with no project on the other side is still a missing project. So is an empty
		// string, and LiteLLM does not fill a model's from the credential.
		for index in 3..7 {
			let model_path = format!("model_list[{index}]");
			let finding = find_finding(
				&result,
				&format!("{model_path}.litellm_params.vertex_project"),
			);
			assert_eq!(finding.status, ImportStatus::Manual, "{index}");
			assert!(
				finding.message.contains("vertexProject")
					&& finding.message.ends_with("The model was not emitted"),
				"{}",
				finding.message
			);
			assert!(
				!result.findings.iter().any(|finding| {
					finding.status == ImportStatus::Exact
						&& (finding.source_path == model_path
							|| finding.source_path.starts_with(&format!("{model_path}.")))
				}),
				"{model_path} must not be reported as imported"
			);
		}

		let loaded = load_native(&result.config)
			.await
			.expect("native loader accepts the imported configuration");
		assert_eq!(
			vertex_backends_with_explicit_gcp_credential(&loaded),
			[true, true, true]
		);
		// The loader does not keep backends in `model_list` order.
		let mut projects = vertex_backend_projects(&loaded);
		projects.sort();
		assert_eq!(
			projects,
			["model-project", "shared-project", "shared-project"]
		);
	}

	#[tokio::test]
	async fn native_loader_reads_imported_vertex_credential_file() {
		let dir = tempfile::tempdir().expect("tempdir");
		let credential_path = write_synthetic_external_account(dir.path());
		let input = format!(
			r#"
model_list:
- model_name: vertex
  litellm_params:
    model: vertex_ai/gemini-2.5-flash
    vertex_project: example-project
    vertex_location: us-central1
    vertex_credentials: {}
- model_name: openai
  litellm_params:
    model: openai/gpt-4o
    api_key: synthetic-openai-key
"#,
			credential_path.display()
		);
		let result = import_config("litellm", &input).expect("import litellm config");
		let loaded = load_native(&result.config)
			.await
			.expect("native loader accepts the imported credential file");
		assert!(has_explicit_vertex_gcp_credential(&loaded));

		fs::remove_file(&credential_path).expect("remove credential");
		let error = load_native(&result.config)
			.await
			.expect_err("a missing credential file must fail closed");
		assert!(format!("{error:#}").contains("llm.models[0]"), "{error:#}");

		fs::write(&credential_path, "not json").expect("write invalid credential");
		load_native(&result.config)
			.await
			.expect_err("an invalid credential file must fail closed");
	}
}
