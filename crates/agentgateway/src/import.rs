//! Import external gateway configuration into standalone agentgateway configuration.
//!
//! Importers normalize source-specific configuration into [`ImportPlan`]. The shared
//! emitter then produces and validates agentgateway configuration, keeping source
//! adapters independent from the target configuration format.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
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
	/// Backend authentication emitted as the provider's `defaults.auth`.
	pub auth: Option<Value>,
}

#[derive(Debug)]
pub enum ImportedModelProvider {
	Inline(String),
	Reference(String),
}

#[derive(Debug)]
pub struct ImportedModel {
	/// Stable identity of the source deployment, emitted as the model `id`.
	pub id: Option<String>,
	pub name: String,
	pub provider: ImportedModelProvider,
	pub params: Map<String, Value>,
	pub defaults: Map<String, Value>,
	pub request_headers: IndexMap<String, String>,
	pub request_headers_override_defaults: bool,
	/// Backend authentication emitted as the model's `auth`. When unset, the provider default applies.
	pub auth: Option<Value>,
	pub request_headers_remove: Vec<String>,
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

/// Azure takes a key in `api-key` or a bearer token in `Authorization`. agentgateway leaves the
/// caller's value of the other header in place, which LiteLLM never forwards, so it is removed
/// unless the source sets it.
fn request_headers(set: &IndexMap<String, String>, auth: Option<&Value>, azure: bool) -> Value {
	let mut headers = json!({"set": set});
	let unused = if auth.is_some_and(|auth| auth["key"]["location"]["header"].is_object()) {
		"authorization"
	} else {
		"api-key"
	};
	if azure && !set.keys().any(|name| name.eq_ignore_ascii_case(unused)) {
		headers["remove"] = json!([unused]);
	}
	headers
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
			if let Some(id) = &model.id {
				value.insert("id".to_string(), json!(id));
			}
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
			let provider = providers.iter().find(|provider| {
				matches!(&model.provider, ImportedModelProvider::Reference(name) if name == &provider.name)
			});
			let azure = provider.map_or(
				matches!(&model.provider, ImportedModelProvider::Inline(provider) if provider == "azure"),
				|provider| provider.provider == "azure",
			);
			let defaults = provider
				.map(|provider| request_headers(&provider.request_headers, provider.auth.as_ref(), azure));
			let mut headers = request_headers(
				match provider {
					Some(provider) if !model.request_headers_override_defaults => &provider.request_headers,
					_ => &model.request_headers,
				},
				model
					.auth
					.as_ref()
					.or(provider.and_then(|provider| provider.auth.as_ref())),
				azure,
			);
			if !model.request_headers_remove.is_empty() {
				headers["remove"] = json!(model.request_headers_remove);
			}
			if model.request_headers_override_defaults
				|| !model.request_headers.is_empty()
				|| (headers.get("remove").is_some() && defaults.as_ref() != Some(&headers))
			{
				value.insert("requestHeaders".to_string(), headers);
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
				let headers = request_headers(
					&provider.request_headers,
					provider.auth.as_ref(),
					provider.provider == "azure",
				);
				if !provider.request_headers.is_empty() || headers.get("remove").is_some() {
					value.insert("defaults".to_string(), json!({"requestHeaders": headers}));
				}
				if let Some(auth) = provider.auth {
					value.entry("defaults").or_insert_with(|| json!({}))["auth"] = auth;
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
	let yaml = crate::yaml::to_string(&config)?;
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
	/// `model_info.id` is `.inf` or `.nan`, which `model_info` holds as null.
	#[serde(skip)]
	non_finite_id: bool,
	#[serde(flatten)]
	other: Map<String, Value>,
}

#[derive(Debug)]
struct LiteLlmCredential {
	name: String,
	source_path: String,
	provider_hint: Option<String>,
	params: Map<String, Value>,
	base_key: &'static str,
	azure_auth: Map<String, Value>,
	upstream_headers: LiteLlmUpstreamHeaders,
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
	has_secret_reference_names: bool,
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
		let mut config: LiteLlmConfig =
			crate::yaml::from_str(input).context("invalid LiteLLM configuration")?;
		let mut plan = ImportPlan::default();
		if config.model_list.is_empty() {
			plan.findings.push(ImportFinding {
				source_path: "model_list".to_string(),
				status: ImportStatus::Manual,
				message: "LiteLLM configuration has no model_list entries, so no models were emitted; add models that LiteLLM loads from its database or defines elsewhere to llm.models manually".to_string(),
			});
		}
		let credential_names = |set: &dyn Fn(&Value) -> bool| {
			config
				.credential_list
				.iter()
				.filter(|entry| entry.get("credential_values").is_some_and(set))
				.filter_map(|entry| Some(entry.get("credential_name")?.as_str()?.to_string()))
				.collect::<HashSet<_>>()
		};
		let bedrock = LiteLlmBedrockSources {
			// A shared STS endpoint does not change the identity; LiteLLM treats null as unset.
			aws_credentials: credential_names(&|values| {
				LITELLM_AWS_AUTH_PARAMS.iter().any(|(key, _)| {
					*key != "aws_sts_endpoint" && values.get(key).is_some_and(|value| !value.is_null())
				})
			}),
			bearer_credentials: credential_names(&|values| {
				values
					.get("api_key")
					.and_then(Value::as_str)
					.is_some_and(|key| !key.is_empty())
			}),
			// LiteLLM exports null as the string "None", so it counts as set.
			environment: config.environment_variables.keys().cloned().collect(),
		};
		let secret_manager = litellm_secret_manager(&config.general_settings);
		let mut credentials_removed = HashMap::<String, Vec<String>>::new();
		for (index, credential) in config.credential_list.iter_mut().enumerate() {
			let name = credential
				.get("credential_name")
				.and_then(Value::as_str)
				.map(str::to_string);
			if let Some(Value::Object(values)) = credential.get_mut("credential_values") {
				let removed = review_litellm_secret_references(
					values,
					&format!("credential_list[{index}].credential_values"),
					secret_manager.as_ref(),
					&mut plan.findings,
				);
				// LiteLLM applies the first credential with a name.
				if let Some(name) = name {
					credentials_removed.entry(name).or_insert(removed);
				}
			}
		}
		let mut credentials = LiteLlmCredentials::parse(config.credential_list, &mut plan.findings);
		let use_rpm_weights = match config.router_settings.get("routing_strategy") {
			None => true,
			Some(Value::String(strategy)) => strategy == "simple-shuffle",
			Some(_) => false,
		};
		let azure_refresh =
			config.litellm_settings.get("enable_azure_ad_token_refresh") == Some(&json!(true));
		// LiteLLM falls back to these before it reads Entra ID parameters.
		let azure_environment_key =
			["AZURE_OPENAI_API_KEY", "AZURE_API_KEY"]
				.into_iter()
				.find(|name| {
					(config.environment_variables.get(*name)).is_some_and(|value| !is_litellm_unset(value))
				});
		// JSON values hold `.inf` and `.nan` as null, so non-finite ids are read from the YAML.
		let source = crate::yaml::from_str::<serde_norway::Value>(input).unwrap_or_default();
		let mut deployments = Vec::new();
		// A literal value in the file replaces the process environment, so only that one is known here.
		// An included file or a secret manager can replace it in turn.
		let environment = config
			.environment_variables
			.get("LITELLM_ENVIRONMENT")
			.filter(|environment| {
				!matches!(environment, Value::String(reference) if reference.starts_with("os.environ/"))
					&& !config.other.contains_key("include")
					&& !litellm_secret_manager_reads_environment(&config.general_settings)
			});
		// A router default key replaces every deployment's key; the litellm_settings keys only fill in
		// for OpenAI deployments without one.
		let router_key = is_set(
			config
				.router_settings
				.get("default_litellm_params")
				.and_then(|params| params.get("api_key")),
		)
		.then_some("router_settings.default_litellm_params.api_key");
		let global_openai_key = is_set(config.litellm_settings.get("api_key"))
			.then_some("litellm_settings.api_key")
			.or_else(|| {
				is_set(config.litellm_settings.get("openai_key")).then_some("litellm_settings.openai_key")
			});
		let global_api_base =
			is_set(config.litellm_settings.get("api_base")).then_some("litellm_settings.api_base");
		// OpenAI deployments without an api_base fall back to these, in this order.
		let openai_api_base = global_api_base
			.or_else(|| {
				is_set(config.environment_variables.get("OPENAI_BASE_URL"))
					.then_some("environment_variables.OPENAI_BASE_URL")
			})
			.or_else(|| {
				is_set(config.environment_variables.get("OPENAI_API_BASE"))
					.then_some("environment_variables.OPENAI_API_BASE")
			});
		// LiteLLM reads workload identity from all three variables when a deployment sets none of it.
		let environment_workload_identity = [
			"OPENAI_IDENTITY_PROVIDER_ID",
			"OPENAI_SERVICE_ACCOUNT_ID",
			"OPENAI_IDENTITY_TOKEN_FILE",
		]
		.iter()
		.all(|name| is_set(config.environment_variables.get(*name)));
		let native_gemini = config.model_list.iter().any(|model| {
			let model_id = model
				.litellm_params
				.get("model")
				.and_then(Value::as_str)
				.unwrap_or(&model.model_name);
			map_provider(split_provider(model_id).0).is_some_and(serves_native_gemini)
		});
		let router_params = config.router_settings.get("default_litellm_params");
		let global_drop_params = drops_litellm_params(&config.litellm_settings)
			|| router_params
				.and_then(Value::as_object)
				.is_some_and(drops_litellm_params);
		let mut router_defaults = litellm_router_defaults(
			router_params,
			native_gemini,
			global_drop_params
				|| config
					.model_list
					.iter()
					.any(|model| drops_litellm_params(&model.litellm_params)),
			&mut plan.findings,
		);
		// Deployments read LiteLLM-wide drop_params from the router defaults.
		if global_drop_params {
			router_defaults.insert("drop_params".to_string(), Value::Bool(true));
		}
		// LiteLLM prefers these over the provider's environment variable for some or all providers.
		let global_api_key = router_key.or_else(|| {
			is_set(config.litellm_settings.get("api_key")).then_some("litellm_settings.api_key")
		});
		let has_prefix = |model: &LiteLlmModel| match model.litellm_params.get("model") {
			_ if is_set(model.litellm_params.get("custom_llm_provider")) => true,
			Some(Value::String(id)) => id.contains('/'),
			Some(_) => true,
			None => model.model_name.contains('/'),
		};
		// A deployment LiteLLM does not load neither serves a name nor shields one from a wildcard.
		let loads = |model: &&LiteLlmModel| {
			import_litellm_model_info(&model.model_info, false, "", environment, &mut Vec::new())
		};
		let prefixed: HashSet<&str> = config
			.model_list
			.iter()
			.filter(loads)
			.filter(|model| has_prefix(model))
			.map(|model| model.model_name.as_str())
			.collect();
		// LiteLLM ignores unprefixed wildcard deployments, so only concrete names are served by them.
		let unprefixed_names: Vec<String> = config
			.model_list
			.iter()
			.filter(loads)
			.filter(|model| !has_prefix(model) && !model.model_name.contains('*'))
			.filter(|model| !prefixed.contains(model.model_name.as_str()))
			.map(|model| model.model_name.clone())
			.collect();
		// An internal name equal to a public model or alias name would route to that public name instead.
		let public_names = config
			.model_list
			.iter()
			.map(|model| model.model_name.clone())
			.chain(
				config
					.router_settings
					.get("model_group_alias")
					.and_then(Value::as_object)
					.into_iter()
					.flat_map(|aliases| aliases.keys().cloned()),
			)
			.collect::<HashSet<_>>();
		let mut counts = HashMap::<String, usize>::new();
		for (index, mut model) in config.model_list.into_iter().enumerate() {
			let source_path = format!("model_list[{index}]");
			let removed = review_litellm_secret_references(
				&mut model.litellm_params,
				&format!("{source_path}.litellm_params"),
				secret_manager.as_ref(),
				&mut plan.findings,
			);
			let source_keys = model.litellm_params.keys().cloned().collect::<Vec<_>>();
			let model_id = model
				.litellm_params
				.get("model")
				.and_then(Value::as_str)
				.unwrap_or_default()
				.to_string();
			// custom_llm_provider selects the provider as a prefix would, keeping the whole model name.
			let model_id = match model
				.litellm_params
				.get("custom_llm_provider")
				.and_then(Value::as_str)
			{
				Some(provider)
					if !provider.is_empty() && !model_id.starts_with(&format!("{provider}/")) =>
				{
					format!("{provider}/{model_id}")
				},
				_ => model_id,
			};
			let base_key = azure_base_key(&model.litellm_params);
			let credential = model
				.litellm_params
				.get("litellm_credential_name")
				.and_then(Value::as_str)
				.and_then(|name| credentials.entries.get(name));
			model.non_finite_id = source["model_list"][index]["model_info"]["id"]
				.as_f64()
				.is_some_and(|id| !id.is_finite());
			// Keyed by sanitized name so `a/b` and `a-b` do not share an internal name.
			let deployment = counts.entry(sanitize_name(&model.model_name)).or_default();
			let internal_name = loop {
				*deployment += 1;
				let name = imported_model_name(self.source(), &model.model_name, *deployment);
				if !public_names.contains(&name) {
					break name;
				}
			};
			let model_findings = plan.findings.len();
			let id = model.model_info.get("id").and_then(litellm_model_id);
			let id_finding = plan.findings.len();
			let workload_identity = environment_workload_identity
				|| [
					"openai_identity_provider_id",
					"openai_service_account_id",
					"openai_identity_token_file",
				]
				.iter()
				.any(|key| model.litellm_params.contains_key(*key));
			let params = &model.litellm_params;
			let credential_name = params
				.get("litellm_credential_name")
				.and_then(Value::as_str);
			let credential_path = format!("{source_path}.litellm_params.litellm_credential_name");
			// A credential's value applies wherever the deployment leaves the key unset or null.
			let unemitted = |key: &str| {
				removed.iter().any(|removed| removed == key)
					|| (params.get(key).is_none_or(Value::is_null)
						&& credential_name
							.and_then(|name| credentials_removed.get(name))
							.is_some_and(|removed| removed.iter().any(|removed| removed == key)))
			};
			// The provider's default endpoint would receive the requests, and any retained API key.
			let omitted = if unemitted("api_base") || unemitted("base_url") {
				Some((
					source_path.clone(),
					"LiteLLM model endpoint was not emitted, so the model was not emitted".to_string(),
				))
			} else if unemitted("api_key") {
				// Without it agentgateway would send a different key, or none, where LiteLLM sends the secret.
				Some((
					source_path.clone(),
					"LiteLLM API key was not emitted, so the model was not emitted".to_string(),
				))
			} else if let Some(key) = LITELLM_AZURE_AUTH_PARAMS
				.into_iter()
				.chain(LITELLM_AWS_AUTH_PARAMS.map(|(key, _)| key))
				.find(|key| unemitted(key))
			{
				// agentgateway would authenticate with its own Azure or AWS identity instead.
				Some((
					source_path.clone(),
					format!("LiteLLM {key} was not emitted, so the model was not emitted"),
				))
			} else if let Some(name) = credential_name.filter(|name| name.starts_with("os.environ/")) {
				Some((
					credential_path,
					format!(
						"LiteLLM resolves credential name {name:?} before matching it against credential_list; the model was not emitted"
					),
				))
			} else {
				credential_name
					.filter(|name| credentials.has_secret_reference_names && !credentials.is_defined(name))
					.map(|name| {
						(
							credential_path,
							format!(
								"LiteLLM credential {name:?} is not defined, but LiteLLM can resolve a credential_list name that is a secret reference to it; the model was not emitted"
							),
						)
					})
			};
			if let Some((finding_path, message)) = omitted {
				plan.findings.push(ImportFinding {
					source_path: finding_path,
					status: ImportStatus::Manual,
					message,
				});
				report_unemitted_deployment(
					&mut plan.findings,
					model_findings,
					&source_path,
					&source_keys,
					id.is_some(),
				);
				let (mode, _) = report_litellm_deployment_metadata(
					&mut model.model_info,
					&mut model.other,
					model.non_finite_id,
					&source_path,
					environment,
					&mut plan.findings,
				);
				report_litellm_mode(&mut plan.findings, &source_path, mode, None);
				continue;
			}
			let Some((public_name, mut imported, credential_name, model_upstream_headers)) =
				import_litellm_model(
					internal_name.clone(),
					model,
					&source_path,
					use_rpm_weights,
					credential,
					azure_refresh,
					environment,
					&bedrock,
					&router_defaults,
					&unprefixed_names,
					&mut plan.findings,
				)
			else {
				if id.is_some() {
					plan.findings.insert(
						id_finding,
						ImportFinding {
							source_path: format!("{source_path}.model_info.id"),
							status: ImportStatus::Manual,
							message:
								"LiteLLM deployment id was not emitted because its deployment was not emitted"
									.to_string(),
						},
					);
				}
				continue;
			};
			let credential = credential_name
				.as_ref()
				.and_then(|name| credentials.entries.get(name));
			let azure = matches!(&imported.provider, ImportedModelProvider::Inline(provider) if provider == "azure");
			// LiteLLM reads a credential's base_url in preference to the model's api_base.
			let shadowed = azure
				&& base_key == "api_base"
				&& credential.is_some_and(|credential| {
					credential.base_key == "base_url" && credential.params.contains_key("baseUrl")
				})
				&& imported.params.remove("baseUrl").is_some();
			let field_source = |key: &str| match credential {
				Some(credential)
					if !imported.params.contains_key(key) && credential.params.contains_key(key) =>
				{
					(
						format!("{}.credential_values", credential.source_path),
						credential.base_key,
					)
				},
				_ => (format!("{source_path}.litellm_params"), base_key),
			};
			let (endpoint_path, base_key) = field_source("baseUrl");
			let (version_path, _) = field_source("azureApiVersion");
			let (key_path, _) = field_source("apiKey");
			if azure {
				// Checked against the credential's own values, before it is applied, so a deployment
				// cannot pass on another deployment's mapping or leave an unused provider behind.
				let mut params = credential.map_or_else(Map::new, |credential| credential.params.clone());
				params.extend(imported.params.clone());
				params.remove("model");
				let shared = credential
					.filter(|credential| credential.params == params)
					.and_then(|credential| {
						let key = (credential.name.clone(), "azure".to_string());
						credentials.emitted.get(&key)
					})
					.and_then(|name| {
						plan
							.providers
							.iter()
							.find(|provider| &provider.name == name)
					});
				let mapped = map_azure_endpoint(
					&mut params,
					&model_id,
					&endpoint_path,
					base_key,
					&version_path,
					&mut Vec::new(),
				);
				map_azure_api_key(&mut params, &mut None, &key_path, &mut Vec::new());
				// LiteLLM's dated client refuses a static token next to another credential.
				let rejected = mapped
					&& is_azure_dated(&params)
					&& plan.findings[model_findings..]
						.iter()
						.any(|finding| finding.message.ends_with(LITELLM_AZURE_TOKEN_UNUSED));
				let environment_key = azure_environment_key.filter(|_| mapped && imported.auth.is_some());
				if rejected || environment_key.is_some() || !mapped {
					for finding in &mut plan.findings[model_findings..] {
						if finding.message.starts_with(LITELLM_AZURE_AUTH_MAPPED) {
							finding.status = ImportStatus::Manual;
							finding.message.push_str(", but the model was not emitted");
						}
					}
					report_unemitted_deployment(
						&mut plan.findings,
						model_findings,
						&source_path,
						&source_keys,
						id.is_some(),
					);
					let (source_path, message) = if rejected {
						let message = "LiteLLM's dated Azure client rejects more than one of api_key, azure_ad_token and a token provider built from a service principal or a username and password; the model was not emitted";
						(source_path, message.to_string())
					} else if let Some(name) = environment_key {
						let message = format!(
							"LiteLLM authenticates with environment_variables.{name} in preference to the Entra ID values; the model was not emitted"
						);
						(source_path, message)
					} else {
						(
							format!("{endpoint_path}.{base_key}"),
							format!(
								"LiteLLM endpoint for {model_id:?} cannot be derived from {base_key} as an agentgateway Azure resource; the model was not emitted"
							),
						)
					};
					plan.findings.push(ImportFinding {
						source_path,
						status: ImportStatus::Manual,
						message,
					});
					continue;
				}
				// A deployment that reads the shared credential differently gets a provider of its own.
				if shared.is_some_and(|provider| provider.params != params)
					&& let Some(credential) = credential
				{
					let key = (credential.name.clone(), "azure".to_string());
					credentials.emitted.remove(&key);
				}
			}
			let provider = match &imported.provider {
				ImportedModelProvider::Inline(provider) | ImportedModelProvider::Reference(provider) => {
					provider.clone()
				},
			};
			// A deployment's own value, even an empty one, overrides its credential's; null does not.
			let effective_is_set = |param: &str| match imported.params.get(param) {
				Some(Value::Null) | None => credential_name
					.as_ref()
					.and_then(|name| credentials.entries.get(name))
					.is_some_and(|credential| is_set(credential.params.get(param))),
				value => is_set(value),
			};
			// litellm_settings.api_base replaces any Ollama endpoint; OpenAI falls back only without its own.
			let fallback_base = match provider.as_str() {
				"ollama" => global_api_base,
				"openAI" if !effective_is_set("baseUrl") => openai_api_base,
				_ => None,
			};
			if let Some(fallback_base) = fallback_base {
				plan.findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.api_base"),
					status: ImportStatus::Manual,
					message: format!(
						"LiteLLM sends this deployment to {fallback_base}, which is not mapped; the model was not emitted"
					),
				});
				report_unemitted_deployment(
					&mut plan.findings,
					model_findings,
					&source_path,
					&source_keys,
					id.is_some(),
				);
				continue;
			}
			// LiteLLM sends the router key to Azure and Bedrock even when the deployment sets other credentials.
			if let Some(router_key) = router_key
				&& (effective_is_set("apiKey") || matches!(provider.as_str(), "azure" | "bedrock"))
			{
				let (path, message) = if effective_is_set("apiKey") {
					(
						format!("{source_path}.litellm_params.api_key"),
						format!(
							"LiteLLM replaces this deployment's key with {router_key}, which is not mapped; the model was not emitted"
						),
					)
				} else {
					(
						source_path.clone(),
						format!(
							"LiteLLM authenticates this deployment with {router_key} as its API key, which is not mapped; the model was not emitted"
						),
					)
				};
				plan.findings.push(ImportFinding {
					source_path: path,
					status: ImportStatus::Manual,
					message,
				});
				report_unemitted_deployment(
					&mut plan.findings,
					model_findings,
					&source_path,
					&source_keys,
					id.is_some(),
				);
				continue;
			}
			if let ImportedModelProvider::Inline(provider) = &imported.provider
				&& let Some((param, field, fallback)) = required_provider_param(provider)
			{
				// Checked before the credential is applied, so a dropped model leaves no provider behind.
				let credential = credential_name
					.as_ref()
					.filter(|name| !credentials.ambiguous.contains(*name))
					.and_then(|name| credentials.entries.get(name));
				let value = imported
					.params
					.get(param)
					.or_else(|| credential.and_then(|credential| credential.params.get(param)));
				if !value
					.and_then(Value::as_str)
					.is_some_and(|value| !value.trim().is_empty())
				{
					let message = if value.is_none_or(|value| value.is_null() || value == "") {
						format!(
							"LiteLLM deployment sets no {field}, which agentgateway requires for {provider} models; LiteLLM falls back to {fallback}. Set {field} on the deployment or its credential; the model was not emitted"
						)
					} else {
						format!(
							"LiteLLM {field} must be a non-empty string, which agentgateway requires for {provider} models; the model was not emitted"
						)
					};
					if credential.is_none()
						&& let Some(credential_name) = credential_name
					{
						// Only reports why the credential reference cannot be resolved.
						credentials.apply(
							self.source(),
							&source_path,
							&credential_name,
							&model_upstream_headers,
							&mut imported,
							&mut plan,
						);
					}
					report_unemitted_deployment(
						&mut plan.findings,
						model_findings,
						&source_path,
						&source_keys,
						id.is_some(),
					);
					plan.findings.push(ImportFinding {
						source_path,
						status: ImportStatus::Manual,
						message,
					});
					continue;
				}
			}
			plan.findings.push(ImportFinding {
				source_path: source_path.clone(),
				status: ImportStatus::Exact,
				message: format!("Imported model deployment for {public_name}"),
			});
			if shadowed {
				plan.findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.api_base"),
					status: ImportStatus::Exact,
					message:
						"LiteLLM uses the credential's base_url instead of this api_base, so it was not emitted"
							.to_string(),
				});
			}
			// LiteLLM drops a null api_key before it applies the named credential.
			if imported.params.get("apiKey") == Some(&Value::Null) {
				imported.params.remove("apiKey");
			}
			let own_params = imported.params.keys().cloned().collect::<Vec<_>>();
			// LiteLLM ignores api_version on OpenAI endpoints, so it must not count as a credential override.
			if provider == "openAI" {
				imported.params.remove("azureApiVersion");
			}
			imported.id = id;
			if let Some(credential_name) = &credential_name {
				credentials.apply(
					self.source(),
					&source_path,
					credential_name,
					&model_upstream_headers,
					&mut imported,
					&mut plan,
				);
			}
			let mut azure = match &imported.provider {
				ImportedModelProvider::Inline(provider) => {
					(provider == "azure").then_some((&mut imported.params, &mut imported.auth))
				},
				ImportedModelProvider::Reference(reference) => plan
					.providers
					.iter_mut()
					.find(|provider| &provider.name == reference && provider.provider == "azure")
					.map(|provider| (&mut provider.params, &mut provider.auth)),
			};
			if let Some((params, _)) = &mut azure
				&& !params.contains_key("azureResourceName")
			{
				map_azure_endpoint(
					params,
					&model_id,
					&endpoint_path,
					base_key,
					&version_path,
					&mut plan.findings,
				);
			}
			if let Some((params, auth)) = azure {
				map_azure_api_key(params, auth, &key_path, &mut plan.findings);
			}
			let key_source = router_key.or(if provider == "openAI" {
				global_openai_key
					.or(workload_identity.then_some("OPENAI_API_KEY or OpenAI workload identity"))
			} else {
				None
			});
			apply_litellm_endpoint_params(
				&source_path,
				key_source,
				&own_params,
				credential_name
					.as_ref()
					.and_then(|name| credentials.entries.get(name)),
				&mut imported,
				&mut plan,
			);
			apply_litellm_environment_key(
				&source_path,
				credential_name
					.and_then(|name| credentials.entries.get(&name))
					.map(|credential| credential.source_path.as_str()),
				global_api_key,
				&mut imported,
				&mut plan,
			);
			deployments.push((id_finding, source_path, public_name.clone()));
			plan
				.routes
				.entry(public_name)
				.or_default()
				.targets
				.push(internal_name);
			plan.models.push(imported);
		}
		// agentgateway keys a model by its id, else its name, and a backend by `<id>` or `<name>:<index>`.
		let conflicts = plan
			.models
			.iter()
			.enumerate()
			.map(|(index, model)| {
				model.id.as_ref().is_some_and(|id| {
					let name = id
						.rsplit_once(':')
						.filter(|(_, index)| index.parse::<usize>().is_ok())
						.map_or(id.as_str(), |(name, _)| name);
					plan.models.iter().zip(&deployments).enumerate().any(
						|(other, (other_model, (_, _, public_name)))| {
							other != index
								&& (other_model.id.as_ref() == Some(id)
									|| [other_model.name.as_str(), public_name.as_str()]
										.iter()
										.any(|other_name| *other_name == id || *other_name == name))
						},
					)
				})
			})
			.collect::<Vec<_>>();
		for ((model, conflict), (id_finding, source_path, _)) in
			plan.models.iter_mut().zip(conflicts).zip(deployments).rev()
		{
			let Some(id) = &model.id else {
				continue;
			};
			let (status, message) = if conflict {
				(
					ImportStatus::Manual,
					format!(
						"LiteLLM deployment id {id:?} conflicts with the id or name of another imported model and was not emitted"
					),
				)
			} else {
				(
					ImportStatus::Approximate,
					"LiteLLM deployment id maps to the agentgateway model id; requests addressed to the deployment id and the x-litellm-model-id response header are not preserved"
						.to_string(),
				)
			};
			if conflict {
				model.id = None;
			}
			plan.findings.insert(
				id_finding,
				ImportFinding {
					source_path: format!("{source_path}.model_info.id"),
					status,
					message,
				},
			);
		}
		for key in LITELLM_REQUEST_DEFAULTS {
			if router_defaults
				.get(key)
				.is_some_and(|value| !value.is_null())
				&& !plan
					.models
					.iter()
					.any(|model| model.defaults.contains_key(key))
			{
				let source_path = format!("router_settings.default_litellm_params.{key}");
				if let Some(finding) = plan
					.findings
					.iter_mut()
					.find(|finding| finding.source_path == source_path)
				{
					finding.status = ImportStatus::Manual;
					finding.message =
						"No imported model receives this default, so it was not emitted".to_string();
				}
			}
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
				| "default_litellm_params"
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
			for (setting, value) in values {
				if setting == "database_url"
					|| (section == "environment_variables" && setting == "DATABASE_URL")
				{
					report_litellm_database(&mut plan.findings, &format!("{section}.{setting}"));
					continue;
				}
				if section == "general_settings"
					&& matches!(
						setting.as_str(),
						"key_management_system" | "use_azure_key_vault" | "use_google_kms"
					) {
					plan.findings.push(ImportFinding {
						source_path: format!("{section}.{setting}"),
						status: ImportStatus::Unsupported,
						message: "agentgateway has no secret manager integration; os.environ/ references are emitted as process environment references"
							.to_string(),
					});
					continue;
				}
				if section == "general_settings"
					&& setting == "key_management_settings"
					&& let Some(Value::Object(settings)) = values.get(setting)
					&& !settings.is_empty()
				{
					report_unmapped_fields(
						&mut plan.findings,
						&format!("{section}.{setting}"),
						settings,
						ImportStatus::Unsupported,
						"LiteLLM secret manager setting has no agentgateway equivalent and was not emitted",
					);
					continue;
				}
				if let Some((status, message)) = litellm_observability_guidance(section, setting) {
					let source_path = format!("{section}.{setting}");
					report_litellm_cache_value(&mut plan.findings, &source_path, value, status, message);
					continue;
				}
				if let Some((status, message)) = litellm_operational_guidance(section, setting) {
					plan.findings.push(ImportFinding {
						source_path: format!("{section}.{setting}"),
						status,
						message,
					});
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
			if setting == "custom_prompt_dict" {
				report_litellm_cache_value(
					&mut plan.findings,
					"litellm_settings.custom_prompt_dict",
					value,
					ImportStatus::Unsupported,
					PROMPT_TEMPLATE_GUIDANCE,
				);
				continue;
			}
			if setting == "disable_hf_tokenizer_download" {
				plan.findings.push(ImportFinding {
					source_path: format!("litellm_settings.{setting}"),
					status: ImportStatus::Manual,
					message: "LiteLLM tokenizer download setting was not emitted; agentgateway estimates input tokens with a built-in tokenizer and does not download Hugging Face tokenizers. Review anything that depends on LiteLLM token counts".to_string(),
				});
				continue;
			}
			let source_path = format!("litellm_settings.{setting}");
			if matches!(
				setting.as_str(),
				"callbacks" | "success_callback" | "failure_callback" | "service_callback"
			) {
				report_litellm_callbacks(&mut plan.findings, &source_path, value);
				continue;
			}
			if setting == "callback_settings" {
				report_litellm_callback_settings(&mut plan.findings, &source_path, value);
				continue;
			}
			if let Some((status, message)) = litellm_observability_guidance("litellm_settings", setting) {
				report_litellm_cache_value(&mut plan.findings, &source_path, value, status, message);
				continue;
			}
			if setting == "enable_azure_ad_token_refresh" && value == &json!(true) {
				plan.findings.push(ImportFinding {
					source_path: format!("litellm_settings.{setting}"),
					status: ImportStatus::Approximate,
					message: "Azure models without a configured credential use agentgateway's implicit Azure credential chain, which can select a different identity than LiteLLM's default Azure credential"
						.to_string(),
				});
				continue;
			}
			let (status, message) = match setting.as_str() {
				"drop_params" => (ImportStatus::Manual, LITELLM_DROP_PARAMS_GUIDANCE),
				"modify_params" => (
					ImportStatus::Manual,
					"LiteLLM modify_params lets LiteLLM rewrite requests to satisfy provider constraints; agentgateway has no equivalent setting and it was not emitted",
				),
				_ => (
					ImportStatus::Unsupported,
					"No automatic mapping is available",
				),
			};
			plan.findings.push(ImportFinding {
				source_path: format!("litellm_settings.{setting}"),
				status,
				message: message.to_string(),
			});
		}
		let mut other = config.other;
		if let Some(value) = other.shift_remove("callback_settings") {
			report_litellm_callback_settings(&mut plan.findings, "callback_settings", &value);
		}
		report_unmapped_fields(
			&mut plan.findings,
			"",
			&other,
			ImportStatus::Unsupported,
			"Unrecognized LiteLLM top-level field was not emitted",
		);
		drop_shadowed_litellm_params(&mut plan.findings);
		Ok(plan)
	}
}

const PROMPT_TEMPLATE_KEYS: [&str; 5] = [
	"initial_prompt_value",
	"roles",
	"final_prompt_value",
	"bos_token",
	"eos_token",
];

const PROMPT_TEMPLATE_GUIDANCE: &str = "LiteLLM custom prompt templates are not supported and this setting was not emitted; agentgateway forwards chat messages without rendering them into a prompt string. Configure the chat template on the upstream model server for any model that relied on it";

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
				// Model names such as `llama3.1` would otherwise read as extra path segments, and
				// control characters would split the one-line CLI finding.
				let path = if key.contains(|c: char| matches!(c, '.' | '[' | ']') || c.is_control()) {
					format!("{source_path}[{key:?}]")
				} else {
					format!("{source_path}.{key}")
				};
				report_litellm_cache_value(findings, &path, value, status, message);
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

const OTEL_GUIDANCE: &str = "LiteLLM OpenTelemetry export was not emitted; configure frontendPolicies.tracing with the collector host, protocol, and path, put exporter credentials in its policies, and set randomSampling because unsampled requests are not traced. Span names and attributes differ from LiteLLM's";

const PROMETHEUS_GUIDANCE: &str = "LiteLLM Prometheus settings were not emitted; agentgateway serves its own metrics without authentication at /metrics on config.statsAddr (port 15020 on all interfaces by default), so restrict who can reach that listener. Metric names and labels differ, so update scrape targets, dashboards, and alert rules manually";

const METRICS_AUTH_GUIDANCE: &str = "LiteLLM require_auth_for_metrics_endpoint was not emitted; agentgateway serves /metrics on config.statsAddr (all interfaces by default) without authentication, so bind statsAddr to a private address; an authenticated proxy in front of it does not block direct connections to the listener";

const OTEL_LOGS_GUIDANCE: &str = "LiteLLM OpenTelemetry log export was not emitted; agentgateway writes access logs to stdout, and frontendPolicies.accessLog.otlp exports them to a collector with its host, protocol, and path. Log records differ from LiteLLM's";

const OTEL_METRICS_GUIDANCE: &str = "LiteLLM OpenTelemetry metrics export was not emitted; agentgateway does not push OTLP metrics, so scrape /metrics on config.statsAddr instead. Metric names and labels differ from LiteLLM's";

const CALLBACK_GUIDANCE: &str = "agentgateway does not run LiteLLM callbacks and this one was not emitted. For a logging destination, export OTLP traces with frontendPolicies.tracing or access logs with frontendPolicies.accessLog.otlp to a collector that forwards to it";

const CALLBACK_SETTINGS_GUIDANCE: &str = "LiteLLM per-callback settings were not emitted; apply the equivalent option where the replacement export is configured";

const MESSAGE_LOGGING_GUIDANCE: &str = "LiteLLM message content logging was not emitted; agentgateway captures prompt and completion content when a logging or tracing CEL expression (including a filter) reads it, and stores captured content in the database payload table unless frontendPolicies.accessLog.database.llm is metadata. To keep content out, set it to metadata and keep content fields such as llm.prompt, llm.completion, llm.toolCalls, request.body, and response.body out of every logging, tracing, and database expression";

const JSON_LOGS_GUIDANCE: &str =
	"LiteLLM json_logs was not emitted; set config.logging.format to json or text manually";

const ALERTING_GUIDANCE: &str = "agentgateway has no built-in alerting and LiteLLM alerting was not emitted; alert on agentgateway metrics or exported logs with an external alerting system";

fn litellm_observability_guidance(
	section: &str,
	setting: &str,
) -> Option<(ImportStatus, &'static str)> {
	Some(match (section, setting) {
		("litellm_settings", "turn_off_message_logging") => {
			(ImportStatus::Manual, MESSAGE_LOGGING_GUIDANCE)
		},
		("environment_variables", "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT") => {
			(ImportStatus::Manual, MESSAGE_LOGGING_GUIDANCE)
		},
		("litellm_settings", "require_auth_for_metrics_endpoint") => {
			(ImportStatus::Manual, METRICS_AUTH_GUIDANCE)
		},
		("litellm_settings", "json_logs") | ("environment_variables", "JSON_LOGS") => {
			(ImportStatus::Manual, JSON_LOGS_GUIDANCE)
		},
		(
			"general_settings",
			"alerting" | "alerting_threshold" | "alert_types" | "alert_to_webhook_url" | "alerting_args",
		)
		| ("environment_variables", "SLACK_WEBHOOK_URL" | "ALERTING_WEBHOOK_URL") => {
			(ImportStatus::Unsupported, ALERTING_GUIDANCE)
		},
		("litellm_settings", name)
			if name.starts_with("prometheus_")
				|| name.starts_with("custom_prometheus_")
				|| name == "enable_end_user_cost_tracking_prometheus_only" =>
		{
			(ImportStatus::Manual, PROMETHEUS_GUIDANCE)
		},
		("environment_variables", name) if name.starts_with("PROMETHEUS_") => {
			(ImportStatus::Manual, PROMETHEUS_GUIDANCE)
		},
		("environment_variables", "LITELLM_OTEL_INTEGRATION_ENABLE_EVENTS") => {
			(ImportStatus::Manual, OTEL_LOGS_GUIDANCE)
		},
		("environment_variables", "LITELLM_OTEL_INTEGRATION_ENABLE_METRICS") => {
			(ImportStatus::Manual, OTEL_METRICS_GUIDANCE)
		},
		("environment_variables", name) if name.starts_with("OTEL_") && name.contains("_LOGS_") => {
			(ImportStatus::Manual, OTEL_LOGS_GUIDANCE)
		},
		("environment_variables", name) if name.starts_with("OTEL_") => {
			(ImportStatus::Manual, OTEL_GUIDANCE)
		},
		("environment_variables", name)
			if ["LANGFUSE_", "LANGSMITH_", "DD_", "LITELLM_DD_"]
				.iter()
				.any(|prefix| name.starts_with(prefix)) =>
		{
			(ImportStatus::Unsupported, CALLBACK_GUIDANCE)
		},
		_ => return None,
	})
}

fn report_litellm_callback_settings(
	findings: &mut Vec<ImportFinding>,
	source_path: &str,
	value: &Value,
) {
	let start = findings.len();
	report_litellm_cache_value(
		findings,
		source_path,
		value,
		ImportStatus::Manual,
		CALLBACK_SETTINGS_GUIDANCE,
	);
	for finding in &mut findings[start..] {
		let path = &finding.source_path[source_path.len()..];
		// LiteLLM drops message content from a callback whose `message_logging` is false.
		if path.ends_with(".message_logging") && path.matches('.').count() == 2 {
			finding.message = MESSAGE_LOGGING_GUIDANCE.to_string();
		}
	}
}

fn report_litellm_callbacks(findings: &mut Vec<ImportFinding>, source_path: &str, value: &Value) {
	let callbacks = match value {
		Value::Array(callbacks) if callbacks.is_empty() => {
			return findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Exact,
				message: "Callback list is empty; no callbacks configured".to_string(),
			});
		},
		Value::Array(callbacks) => callbacks,
		// LiteLLM loads a string in `callbacks` as one custom callback; the other keys need a list.
		Value::String(_) if source_path == "litellm_settings.callbacks" => {
			return findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Unsupported,
				message: CALLBACK_GUIDANCE.to_string(),
			});
		},
		_ => {
			return findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: "Expected a list of callback names; the value was not resolved or emitted"
					.to_string(),
			});
		},
	};
	for (index, callback) in callbacks.iter().enumerate() {
		let (status, message) = match callback.as_str() {
			Some("otel") => (ImportStatus::Manual, OTEL_GUIDANCE),
			Some("prometheus" | "prometheus_system") => (ImportStatus::Manual, PROMETHEUS_GUIDANCE),
			Some(_) => (ImportStatus::Unsupported, CALLBACK_GUIDANCE),
			None => (
				ImportStatus::Manual,
				"Expected a callback name; the entry was not resolved or emitted",
			),
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}[{index}]"),
			status,
			message: message.to_string(),
		});
	}
}

/// Classifies LiteLLM operational settings. None has a standalone equivalent that behaves the same,
/// so nothing is emitted for them.
fn litellm_operational_guidance(section: &str, setting: &str) -> Option<(ImportStatus, String)> {
	let (status, message) = match (section, setting) {
		("general_settings", "database_connection_pool_limit") => (
			ImportStatus::Manual,
			"LiteLLM database pool size was not reused because agentgateway uses its own database; review config.database.maxConnections",
		),
		(
			"general_settings",
			"database_connection_timeout"
			| "database_connection_pool_timeout"
			| "database_connect_timeout"
			| "database_socket_timeout"
			| "database_max_idle_connection_lifetime",
		) => (
			ImportStatus::Unsupported,
			"LiteLLM database connection tuning was not emitted; agentgateway's config.database accepts only url and maxConnections",
		),
		("general_settings", "database_disable_prepared_statements") => (
			ImportStatus::Manual,
			"LiteLLM prepared-statement setting was not reused; if it is enabled and agentgateway uses PostgreSQL, add statement-cache-capacity=0 to config.database.url so the driver uses unnamed statements instead of named prepared statements, and check that your connection pooler supports this",
		),
		("general_settings", "database_extra_connection_params") => (
			ImportStatus::Manual,
			"LiteLLM extra database connection parameters were not reused; if agentgateway uses PostgreSQL, carry over parameters its driver accepts, such as sslmode, in config.database.url. Prisma-only parameters such as pgbouncer are ignored there",
		),
		(
			"general_settings",
			"max_in_flight_requests_per_worker"
			| "max_queued_requests_per_worker"
			| "admission_queue_timeout_seconds",
		) => (
			ImportStatus::Manual,
			"LiteLLM per-worker admission control was not emitted; review llm.policies.concurrencyLimit or frontendPolicies.http.maxConcurrentRequests, which reject requests over the limit instead of queueing them",
		),
		("general_settings", "ui_access_mode") => (
			ImportStatus::Manual,
			"LiteLLM admin UI access mode was not preserved; the generated config attaches the agentgateway UI to the default gateway without an access policy. Add ui.policies that require authentication and allow only the users this mode allows, such as administrators for admin_only, or remove ui",
		),
		("general_settings", "store_model_in_db") => (
			ImportStatus::Manual,
			"LiteLLM database-stored configuration settings were not emitted; models and other objects LiteLLM loads from its database when store_model_in_db is enabled are not in this file and were not imported",
		),
		("general_settings", "supported_db_objects") => (
			ImportStatus::Manual,
			"LiteLLM database object filter was not emitted; it selects which object types LiteLLM loads from its database, including MCP servers and search tools when store_model_in_db is false. agentgateway does not read LiteLLM's database, so migrate those objects separately",
		),
		("general_settings", "proxy_config_reload_interval_seconds") => (
			ImportStatus::Manual,
			"LiteLLM database reload interval was not emitted; LiteLLM reloads database-stored MCP servers and search tools on this interval even when store_model_in_db is false, and database-stored models when it is enabled, limited to the types in supported_db_objects when that is set. agentgateway does not read LiteLLM's database, so migrate those objects separately",
		),
		("environment_variables", "HOST" | "PORT" | "SSL_KEYFILE_PATH" | "SSL_CERTFILE_PATH") => (
			ImportStatus::Manual,
			"it was not emitted. Set gateways.default.port, gateways.default.bindAddress, and gateways.default.tls to match how LiteLLM is started",
		),
		("environment_variables", "NUM_WORKERS") => (
			ImportStatus::Manual,
			"agentgateway runs as one process. Review config.workerThreads",
		),
		("environment_variables", "KEEPALIVE_TIMEOUT") => (
			ImportStatus::Manual,
			"review frontendPolicies.http.http1IdleTimeout, which also limits how long a client may take to send request headers, where LiteLLM's keep-alive timeout applies only between requests",
		),
		("environment_variables", "LIMIT_CONCURRENCY") => (
			ImportStatus::Manual,
			"review frontendPolicies.http.maxConcurrentRequests, which counts in-flight requests, and frontendPolicies.tcp.maxConnections, which closes connections over its limit; LiteLLM answers 503 once either accepted connections or in-flight requests reach its limit",
		),
		("environment_variables", "MAX_REQUEST_HEADER_SIZE") => (
			ImportStatus::Unsupported,
			"standalone agentgateway has no setting for this limit, which caps the bytes LiteLLM buffers for an incomplete HTTP/1 request header block when uvicorn uses h11 and is ignored with httptools; frontendPolicies.http.http1MaxHeaders limits the header count and http2MaxHeaderSize applies to HTTP/2 only",
		),
		(
			"environment_variables",
			"MAX_REQUESTS_BEFORE_RESTART"
			| "MAX_REQUESTS_BEFORE_RESTART_JITTER"
			| "TIMEOUT_WORKER_HEALTHCHECK",
		) => (
			ImportStatus::Unsupported,
			"agentgateway has no worker processes to recycle or health check",
		),
		_ => return None,
	};
	if section == "environment_variables" {
		return Some((
			status,
			format!(
				"LiteLLM takes this server start-up option from the command line or process environment before it applies environment_variables, so this entry does not configure the LiteLLM server; {message}"
			),
		));
	}
	Some((status, message.to_string()))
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
		let mut has_secret_reference_names = false;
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
				Some(Value::String(name)) if name.starts_with("os.environ/") => {
					findings.push(ImportFinding {
						source_path: format!("{source_path}.credential_name"),
						status: ImportStatus::Manual,
						message: format!(
							"LiteLLM resolves credential name {name:?} before models are matched to it; the credential was not emitted"
						),
					});
					has_secret_reference_names = true;
					continue;
				},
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
			let base_key = azure_base_key(&credential_values);
			move_litellm_provider_params(&mut credential_values, &mut params);
			let azure_auth = LITELLM_AZURE_AUTH_PARAMS
				.into_iter()
				.filter_map(|key| Some((key.to_string(), credential_values.remove(key)?)))
				.collect();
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
				base_key,
				azure_auth,
				upstream_headers: LiteLlmUpstreamHeaders {
					organization,
					extra_headers,
				},
			});
		}

		let ambiguous = counts
			.iter()
			.filter(|(_, count)| **count > 1)
			.map(|(name, _)| name.clone())
			.collect::<HashSet<_>>();
		let mut credentials = IndexMap::new();
		for credential in parsed {
			if ambiguous.contains(&credential.name) {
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
			has_secret_reference_names,
			used: HashSet::new(),
			emitted: HashMap::new(),
			reported_request_headers: HashSet::new(),
			reported_organization_providers: HashSet::new(),
		}
	}

	fn is_defined(&self, name: &str) -> bool {
		self.entries.contains_key(name) || self.ambiguous.contains(name)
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
		if credential.params.is_empty() && credential_request_headers.is_empty() {
			let (status, message) = if provider == "azure" && !credential.azure_auth.is_empty() {
				(
					ImportStatus::Exact,
					"holds only Entra ID values, each reported at its own path",
				)
			} else {
				(
					ImportStatus::Manual,
					"contains no supported provider values and was not applied",
				)
			};
			plan.findings.push(ImportFinding {
				source_path: reference_path,
				status,
				message: format!("LiteLLM credential {credential_name:?} {message}"),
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
					auth: None,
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

#[allow(clippy::too_many_arguments)]
fn import_litellm_model(
	name: String,
	model: LiteLlmModel,
	source_path: &str,
	use_rpm_weights: bool,
	credential: Option<&LiteLlmCredential>,
	azure_refresh: bool,
	environment: Option<&Value>,
	bedrock: &LiteLlmBedrockSources,
	router_defaults: &Map<String, Value>,
	unprefixed_names: &[String],
	findings: &mut Vec<ImportFinding>,
) -> Option<(
	String,
	ImportedModel,
	Option<String>,
	LiteLlmUpstreamHeaders,
)> {
	let LiteLlmModel {
		model_name: public_name,
		litellm_params: mut params,
		mut model_info,
		non_finite_id,
		mut other,
	} = model;
	let (mode, loaded) = report_litellm_deployment_metadata(
		&mut model_info,
		&mut other,
		non_finite_id,
		source_path,
		environment,
		findings,
	);
	let source_keys = params.keys().cloned().collect::<Vec<_>>();
	for key in PROMPT_TEMPLATE_KEYS {
		if let Some(value) = params.remove(key) {
			report_litellm_cache_value(
				findings,
				&format!("{source_path}.litellm_params.{key}"),
				&value,
				ImportStatus::Unsupported,
				PROMPT_TEMPLATE_GUIDANCE,
			);
		}
	}
	if !loaded {
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
		return None;
	}
	let model_id = match params.remove("model") {
		// Cannot become `$NAME` like other parameters: the resolved value also selects the provider.
		Some(Value::String(model)) if model.starts_with("os.environ/") => {
			let (status, message) = if model == "os.environ/" {
				(
					ImportStatus::Unsupported,
					"LiteLLM model reference names no environment variable and LiteLLM fails to start with it, so the deployment was not emitted".to_string(),
				)
			} else {
				(
					ImportStatus::Manual,
					format!(
						"LiteLLM resolves {model:?} to the model and provider at startup, so the deployment was not emitted; replace the reference with its value and import again"
					),
				)
			};
			findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.model"),
				status,
				message,
			});
			report_unmapped_fields(
				findings,
				&format!("{source_path}.litellm_params"),
				&params,
				ImportStatus::Manual,
				"LiteLLM parameter was not emitted because its deployment was not imported",
			);
			report_rejected_litellm_fields(findings, source_path, &source_keys);
			report_litellm_mode(findings, source_path, mode, None);
			return None;
		},
		Some(Value::String(model)) => model,
		Some(_) => {
			findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.model"),
				status: ImportStatus::Unsupported,
				message: "LiteLLM model must be a string and was not emitted".to_string(),
			});
			report_rejected_litellm_fields(findings, source_path, &source_keys);
			report_litellm_mode(findings, source_path, mode, None);
			return None;
		},
		None => public_name.clone(),
	};
	let custom_provider = params
		.get("custom_llm_provider")
		.and_then(Value::as_str)
		.filter(|provider| !provider.is_empty())
		.map(str::to_string);
	// LiteLLM infers an unprefixed provider from its model cost map, per requested model for "*".
	let omitted = if custom_provider.is_none() && !model_id.contains('/') {
		let message = if model_id == "*" {
			"LiteLLM model \"*\" has no provider prefix; LiteLLM infers the provider for each requested model from its model cost map, which one agentgateway model cannot represent, so the model was not emitted. Add a prefixed wildcard per provider instead, such as model_name gpt-* with model openai/gpt-*".to_string()
		} else {
			format!(
				"LiteLLM model {model_id:?} has no provider prefix; LiteLLM infers the provider from its model cost map and rejects unlisted names, so the model was not emitted. Add the intended provider prefix, such as openai/ or anthropic/"
			)
		};
		Some((format!("{source_path}.litellm_params.model"), message))
	} else if public_name.contains('*')
		&& let Some(name) = unprefixed_names
			.iter()
			.find(|name| crate::llm::model_router::model_name_matches(&public_name, name))
	{
		// The unprefixed deployment was not emitted, so this wildcard would serve its name instead.
		params.insert("model".to_string(), Value::String(model_id.clone()));
		Some((
			format!("{source_path}.model_name"),
			format!(
				"LiteLLM wildcard model {public_name:?} was not emitted because agentgateway would also route {name:?} to it, while LiteLLM serves that name from a deployment without a provider prefix; add the provider prefix to that deployment and import again"
			),
		))
	} else {
		None
	};
	if let Some((path, message)) = omitted {
		findings.push(ImportFinding {
			source_path: path,
			status: ImportStatus::Manual,
			message,
		});
		report_unmapped_fields(
			findings,
			&format!("{source_path}.litellm_params"),
			&params,
			ImportStatus::Manual,
			"LiteLLM parameter was not emitted because its deployment was not imported",
		);
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
		return None;
	}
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
	let (provider_prefix, upstream_model) = match &custom_provider {
		// LiteLLM keeps the whole model name unless it starts with the named provider, and keeps
		// OpenRouter's own IDs such as openrouter/auto.
		Some(provider) => (
			provider.as_str(),
			match model_id
				.strip_prefix(provider.as_str())
				.and_then(|model| model.strip_prefix('/'))
			{
				Some(model) if provider != "openrouter" || model.contains('/') => model,
				_ => &model_id,
			},
		),
		None => split_provider(&model_id),
	};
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
			report_rejected_litellm_fields(findings, source_path, &source_keys);
			report_litellm_mode(findings, source_path, mode, None);
			return None;
		}
	}
	let Some(provider) = map_provider(provider_prefix) else {
		let field = if custom_provider.is_some() {
			"custom_llm_provider"
		} else {
			"model"
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.{field}"),
			status: ImportStatus::Unsupported,
			message: format!("LiteLLM provider {provider_prefix:?} is not supported by this importer"),
		});
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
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
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
		return None;
	}
	// A credential fills in whichever alias the deployment leaves unset; Azure prefers its base_url.
	let credential_alias = credential
		.filter(|_| provider != "azure")
		.and_then(|credential| {
			let other = match credential.base_key {
				"base_url" => "api_base",
				_ => "base_url",
			};
			params
				.get(other)
				.filter(|value| !value.is_null())
				.zip(credential.params.get("baseUrl"))
		});
	if params
		.get("api_base")
		.zip(params.get("base_url"))
		.or(credential_alias)
		.is_some_and(|(api_base, base_url)| api_base != base_url)
	{
		let field = if params.get("base_url").is_some_and(|value| !value.is_null()) {
			"base_url"
		} else {
			"api_base"
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.{field}"),
			status: ImportStatus::Manual,
			message: "LiteLLM sends chat completions to base_url but embeddings and responses to api_base, and agentgateway has one base URL per model, so the model was not emitted".to_string(),
		});
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
		return None;
	}
	if provider == "azure" && params.get("api_key").is_some_and(is_litellm_unset) {
		params.remove("api_key");
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.api_key"),
			status: ImportStatus::Exact,
			message: LITELLM_UNSET.to_string(),
		});
	}
	let has_api_key = params.contains_key("api_key")
		|| credential.is_some_and(|credential| {
			credential
				.params
				.get("apiKey")
				.is_some_and(|api_key| !is_litellm_unset(api_key))
		});
	if provider != "azure"
		&& let Some(credential) = credential
	{
		report_unmapped_fields(
			findings,
			&format!("{}.credential_values", credential.source_path),
			&credential.azure_auth,
			ImportStatus::Manual,
			"LiteLLM credential value requires manual review and was not emitted",
		);
	}
	let auth = (|| {
		Some(match provider {
			"azure" => take_litellm_azure_auth(
				&mut params,
				credential,
				has_api_key,
				azure_refresh,
				provider_prefix.eq_ignore_ascii_case("azure_ai"),
				source_path,
				findings,
			)
			.ok()?,
			"bedrock" => {
				let uses_credential = |names: &HashSet<String>| {
					credential_name
						.as_ref()
						.is_some_and(|name| names.contains(name))
				};
				// LiteLLM sends a bearer api_key instead of signing, taking the credential's only if the model has none.
				let bearer = match params.get("api_key") {
					Some(key) => key.as_str().is_some_and(|key| !key.is_empty()),
					None => uses_credential(&bedrock.bearer_credentials),
				};
				// The credential's AWS values are not mapped, so the model would sign with the ambient identity.
				if !bearer && uses_credential(&bedrock.aws_credentials) {
					findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.litellm_credential_name"),
				status: ImportStatus::Manual,
				message: "AWS credential values in LiteLLM credential_list are not mapped; the model was not emitted".to_string(),
			});
					return None;
				}
				let fallbacks = if bearer {
					Vec::new()
				} else {
					bedrock.environment_fallbacks(&params)
				};
				if !fallbacks.is_empty() {
					findings.push(ImportFinding {
				source_path: source_path.to_string(),
				status: ImportStatus::Manual,
				message: format!(
					"LiteLLM environment_variables {} set AWS credentials this deployment uses, which are not mapped; the model was not emitted",
					fallbacks.join(", ")
				),
			});
					return None;
				}
				take_litellm_bedrock_auth(&mut params, source_path, bearer, findings).ok()?
			},
			_ => None,
		})
	})();
	let Some(auth) = auth else {
		report_rejected_litellm_fields(findings, source_path, &source_keys);
		report_litellm_mode(findings, source_path, mode, None);
		return None;
	};
	report_litellm_mode(findings, source_path, mode, Some(provider_prefix));
	findings.push(mapped_litellm_field(
		format!("{source_path}.model_name"),
		&public_name,
		"Mapped to the public agentgateway model name",
	));
	if source_keys.iter().any(|key| key == "model") {
		findings.push(mapped_litellm_field(
			format!("{source_path}.litellm_params.model"),
			&model_id,
			&format!("Mapped to agentgateway provider {provider:?}"),
		));
	}

	let mut output_params = Map::new();
	if !upstream_model.contains('*') {
		output_params.insert("model".to_string(), json!(upstream_model));
	}
	let unmoved_params = params.clone();
	move_litellm_provider_params(&mut params, &mut output_params);
	for (key, value) in unmoved_params
		.iter()
		.filter(|(key, _)| !params.contains_key(*key))
	{
		findings.push(mapped_litellm_field(
			format!("{source_path}.litellm_params.{key}"),
			value.as_str().unwrap_or_default(),
			LITELLM_MAPPED_PARAM,
		));
	}
	if custom_provider.is_some() {
		params.remove("custom_llm_provider");
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.custom_llm_provider"),
			status: ImportStatus::Exact,
			message: format!("Used custom_llm_provider to select the {provider} provider"),
		});
	}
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
	// A router list replaces the deployment's own list.
	let drop_list = router_defaults
		.get("additional_drop_params")
		.or_else(|| params.get("additional_drop_params"))
		.and_then(Value::as_array)
		.cloned()
		.unwrap_or_default();
	let drop_params = drops_litellm_params(&params) || drops_litellm_params(router_defaults);
	for key in LITELLM_REQUEST_DEFAULTS {
		let param_path = format!("{source_path}.litellm_params.{key}");
		let router_default = router_defaults.get(key);
		let deployment_default = params.remove(key);
		// LiteLLM removes listed parameters after it applies defaults.
		if let Some(index) = drop_list.iter().position(|item| item.as_str() == Some(key)) {
			if router_default.is_some() {
				findings.push(ImportFinding {
					source_path: format!("{source_path}.litellm_params.additional_drop_params[{index}]"),
					status: ImportStatus::Manual,
					message: format!(
						"LiteLLM removes router_settings.default_litellm_params.{key} from this deployment's requests, so it was not emitted for this model"
					),
				});
			}
			if deployment_default.is_some() {
				findings.push(ImportFinding {
					source_path: param_path,
					status: ImportStatus::Manual,
					message: LITELLM_DROPPED_DEFAULT.to_string(),
				});
			}
			continue;
		}
		let value = match (router_default, deployment_default) {
			(Some(router_default), deployment_default) => {
				if deployment_default.is_some() {
					findings.push(ImportFinding {
						source_path: param_path,
						status: ImportStatus::Manual,
						message: format!(
							"Shadowed by router_settings.default_litellm_params.{key}, which LiteLLM applies ahead of deployment values; the deployment value was not emitted"
						),
					});
				}
				Some(router_default.clone()).filter(|value| !value.is_null())
			},
			(None, Some(value)) => {
				let (status, message, value) =
					litellm_request_default(key, value, serves_native_gemini(provider), drop_params);
				findings.push(ImportFinding {
					source_path: param_path,
					status,
					message: message.to_string(),
				});
				value
			},
			(None, None) => None,
		};
		if let Some(value) = value {
			defaults.insert(key.to_string(), value);
		}
	}
	for key in ["drop_params", "additional_drop_params"] {
		if params.remove(key).is_some() {
			findings.push(ImportFinding {
				source_path: format!("{source_path}.litellm_params.{key}"),
				status: ImportStatus::Manual,
				message: LITELLM_DROP_PARAMS_GUIDANCE.to_string(),
			});
		}
	}
	report_unmapped_fields(
		findings,
		&format!("{source_path}.litellm_params"),
		&params,
		ImportStatus::Manual,
		"LiteLLM parameter requires manual review and was not emitted",
	);
	Some((
		public_name,
		ImportedModel {
			id: None,
			name,
			provider: ImportedModelProvider::Inline(provider.to_string()),
			params: output_params,
			defaults,
			request_headers,
			request_headers_override_defaults: false,
			auth,
			request_headers_remove: Vec::new(),
			weight,
			inherits_model_health: !health_override,
		},
		credential_name,
		model_upstream_headers,
	))
}

fn litellm_model_id(id: &Value) -> Option<String> {
	match id {
		// LiteLLM resolves `os.environ/` references and agentgateway expands `$` in its config.
		Value::String(id)
			if !id.is_empty()
				&& !id.starts_with("os.environ/")
				&& !id.contains('$')
				&& !yaml_1_1_reads_differently(id) =>
		{
			Some(id.clone())
		},
		// LiteLLM converts integer and boolean ids to strings.
		Value::Number(id) if !id.is_f64() => Some(id.to_string()),
		Value::Bool(id) => Some(if *id { "True" } else { "False" }.to_string()),
		_ => None,
	}
}

/// Whether `id`, unquoted, is this string to agentgateway's YAML loader but a boolean, number or
/// date to PyYAML (YAML 1.1), which LiteLLM loads its config with. Quoting is not visible here.
fn yaml_1_1_reads_differently(id: &str) -> bool {
	let unsigned = id.strip_prefix(['-', '+']).unwrap_or(id);
	let word = ["yes", "no", "on", "off", ".inf", ".nan"].contains(&&*unsigned.to_ascii_lowercase());
	let number = unsigned.starts_with(|c: char| c.is_ascii_digit())
		&& unsigned
			.chars()
			.all(|c| c.is_ascii_digit() || "_:.".contains(c));
	let date = id.get(..5).is_some_and(|date| date.ends_with('-'))
		&& id.as_bytes()[..4].iter().all(u8::is_ascii_digit);
	(word || number || date)
		&& crate::yaml::from_str::<Value>(id).is_ok_and(|value| value.as_str() == Some(id))
}

/// Whether LiteLLM may read `LITELLM_ENVIRONMENT` from the configured secret manager. It does not
/// with `write_only` access or for names outside `hosted_keys`, except that Azure Key Vault is
/// asked for every name.
fn litellm_secret_manager_reads_environment(general_settings: &Map<String, Value>) -> bool {
	let setting = |key| {
		general_settings
			.get("key_management_settings")
			.and_then(|settings| settings.get(key))
	};
	let hosted = |key: &Value| {
		key
			.as_str()
			.is_some_and(|key| key == "LITELLM_ENVIRONMENT" || key.starts_with("os.environ/"))
	};
	match general_settings.get("key_management_system") {
		None | Some(Value::Null) => false,
		_ if setting("access_mode").and_then(Value::as_str) == Some("write_only") => false,
		Some(Value::String(system))
			if system != "azure_key_vault" && !system.starts_with("os.environ/") =>
		{
			setting("hosted_keys")
				.and_then(Value::as_array)
				.is_none_or(|keys| keys.iter().any(hosted))
		},
		_ => true,
	}
}

/// Reports a deployment's `model_info` and unrecognized fields. Returns its mode, and `false` when
/// those fields rule out the deployment.
fn report_litellm_deployment_metadata(
	model_info: &mut Map<String, Value>,
	other: &mut Map<String, Value>,
	non_finite_id: bool,
	source_path: &str,
	environment: Option<&Value>,
	findings: &mut Vec<ImportFinding>,
) -> (Option<Value>, bool) {
	let mode = model_info.remove("mode");
	let tokenizer = model_info.remove("custom_tokenizer");
	if let Some(tokenizer) = &tokenizer {
		report_litellm_cache_value(
			findings,
			&format!("{source_path}.model_info.custom_tokenizer"),
			tokenizer,
			ImportStatus::Unsupported,
			"LiteLLM custom tokenizers are not supported and this setting was not emitted; agentgateway estimates input tokens with a built-in tokenizer and does not load Hugging Face tokenizers. Review anything that depends on LiteLLM token counts for this model",
		);
	}
	let loaded = import_litellm_model_info(
		model_info,
		non_finite_id,
		source_path,
		environment,
		findings,
	);
	// A merge key on the deployment can bring in a whole model_info, gate included.
	let inherits_model_info = model_info.is_empty()
		&& mode.is_none()
		&& tokenizer.is_none()
		&& other.get("<<").is_some_and(|merge| {
			merge
				.as_array()
				.map_or(std::slice::from_ref(merge), Vec::as_slice)
				.iter()
				.any(|merged| merged.get("model_info").is_some() || merged.get("<<").is_some())
		});
	if inherits_model_info {
		other.remove("<<");
		findings.push(ImportFinding {
			source_path: format!("{source_path}.<<"),
			status: ImportStatus::Manual,
			message: "YAML merge keys are not expanded, so the model_info this deployment inherits, such as supported_environments, is unknown; the deployment was not emitted".to_string(),
		});
	}
	report_unmapped_fields(
		findings,
		source_path,
		other,
		ImportStatus::Unsupported,
		"Unrecognized LiteLLM model field was not emitted",
	);
	(mode, loaded && !inherits_model_info)
}

/// Returns the `supported_environments` list, or `None` when LiteLLM rejects it.
fn litellm_supported_environments(value: &Value) -> Option<&Vec<Value>> {
	value.as_array().filter(|supported| {
		supported.iter().all(|entry| {
			matches!(
				entry.as_str(),
				Some("development" | "staging" | "production")
			)
		})
	})
}

/// Reports every `model_info` field except a usable id, which the caller reports once it knows
/// which deployments are emitted. Returns `false` when the id or the environments rule out the
/// deployment.
fn import_litellm_model_info(
	model_info: &Map<String, Value>,
	non_finite_id: bool,
	source_path: &str,
	environment: Option<&Value>,
	findings: &mut Vec<ImportFinding>,
) -> bool {
	let mut loaded = true;
	for (key, value) in model_info {
		let (status, message) = match key.as_str() {
			"id" => match litellm_model_id(value) {
				Some(_) => continue,
				None if value.is_f64() || non_finite_id => {
					loaded = false;
					(
						ImportStatus::Unsupported,
						"LiteLLM deployment id reads as a float and this deployment was not emitted; LiteLLM rejects float ids but loads forms such as 1e3 as strings"
							.to_string(),
					)
				},
				None if value.is_array() || value.is_object() => {
					loaded = false;
					(
						ImportStatus::Unsupported,
						"LiteLLM deployment id must be a string or an integer; LiteLLM does not load this deployment and it was not emitted"
							.to_string(),
					)
				},
				None => (
					ImportStatus::Manual,
					"LiteLLM deployment id cannot be used as an agentgateway model id and was not emitted"
						.to_string(),
				),
			},
			"access_groups" => (
				ImportStatus::Manual,
				"LiteLLM model access groups were not converted; no authorization was emitted, so access to this model is not limited to those groups"
					.to_string(),
			),
			// LiteLLM expands YAML merge keys; the importer does not, so an inherited gate is unknown.
			"<<" if model_info.contains_key("supported_environments") => (
				ImportStatus::Manual,
				"YAML merge keys are not expanded, so the model_info fields this deployment inherits were not imported; its own supported_environments replaces an inherited one"
					.to_string(),
			),
			"<<" => {
				loaded = false;
				(
					ImportStatus::Manual,
					"YAML merge keys are not expanded, so the model_info this deployment inherits, such as supported_environments, is unknown; the deployment was not emitted"
						.to_string(),
				)
			},
			"supported_environments" if value.is_null() => (
				ImportStatus::Exact,
				"LiteLLM supported_environments is null, which does not restrict the deployment"
					.to_string(),
			),
			"supported_environments"
				if value
					.as_str()
					.is_some_and(|reference| reference.starts_with("os.environ/")) =>
			{
				(
					ImportStatus::Manual,
					"LiteLLM resolves this reference at startup; it loads the deployment unrestricted when the variable is unset and does not load it otherwise; agentgateway does not gate the deployment by environment"
						.to_string(),
				)
			},
			"supported_environments" => {
				match (litellm_supported_environments(value), environment) {
					(None, _) => {
						loaded = false;
						(
							ImportStatus::Unsupported,
							"LiteLLM supported_environments is not a list of development, staging or production; LiteLLM does not load this deployment and it was not emitted"
								.to_string(),
						)
					},
					(Some(supported), _) if supported.is_empty() => {
						loaded = false;
						(
							ImportStatus::Exact,
							"LiteLLM supported_environments is empty; LiteLLM does not load this deployment in any environment and it was not emitted"
								.to_string(),
						)
					},
					(Some(_), None) => (
						ImportStatus::Manual,
						format!(
							"LiteLLM loads this deployment only when LITELLM_ENVIRONMENT is one of {value}; this file alone does not fix its value, so agentgateway does not gate the deployment by environment"
						),
					),
					(Some(supported), Some(environment)) if supported.contains(environment) => (
						ImportStatus::Exact,
						format!(
							"LITELLM_ENVIRONMENT is {environment} in this file and the deployment supports it"
						),
					),
					(Some(_), Some(environment)) => {
						loaded = false;
						(
							ImportStatus::Exact,
							format!(
								"LITELLM_ENVIRONMENT is {environment} in this file, which is not one of the deployment's supported environments; LiteLLM does not load this deployment and it was not emitted"
							),
						)
					},
				}
			},
			_ => (
				ImportStatus::Manual,
				"LiteLLM model metadata requires manual review and was not emitted".to_string(),
			),
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}.model_info.{key}"),
			status,
			message,
		});
	}
	loaded
}

/// Reports a deployment dropped after `import_litellm_model` accepted it: findings that claim its
/// fields are mapped or its mode is served become manual, its other fields and its id not emitted.
fn report_unemitted_deployment(
	findings: &mut Vec<ImportFinding>,
	first_finding: usize,
	source_path: &str,
	source_keys: &[String],
	has_id: bool,
) {
	let model_name = format!("{source_path}.model_name");
	let params = format!("{source_path}.litellm_params.");
	let mode = format!("{source_path}.model_info.mode");
	for finding in &mut findings[first_finding..] {
		let field = finding.source_path == model_name || finding.source_path.starts_with(&params);
		if (field
			&& matches!(
				finding.status,
				ImportStatus::Exact | ImportStatus::Approximate
			))
			|| (finding.source_path == mode && finding.status != ImportStatus::Unsupported)
		{
			finding.status = ImportStatus::Manual;
			finding.message.push_str(", but the model was not emitted");
		}
	}
	report_rejected_litellm_fields(findings, source_path, source_keys);
	if has_id {
		findings.insert(
			first_finding,
			ImportFinding {
				source_path: format!("{source_path}.model_info.id"),
				status: ImportStatus::Manual,
				message: "LiteLLM deployment id was not emitted because its deployment was not emitted"
					.to_string(),
			},
		);
	}
}

/// Reports whether agentgateway serves the operation named by LiteLLM `model_info.mode` for the
/// deployment's provider. LiteLLM does not restrict endpoints by mode, so the model is emitted either way.
fn report_litellm_mode(
	findings: &mut Vec<ImportFinding>,
	source_path: &str,
	mode: Option<Value>,
	provider_prefix: Option<&str>,
) {
	let Some(mode) = mode else {
		return;
	};
	let provider = provider_prefix.and_then(map_provider);
	let (status, message) = match (mode.as_str(), provider) {
		(None, _) => (
			ImportStatus::Unsupported,
			"LiteLLM mode must be a string and was not evaluated".to_string(),
		),
		(Some(mode), None) => (
			ImportStatus::Manual,
			format!("LiteLLM mode {mode:?} was not evaluated because the deployment was not emitted"),
		),
		(Some("chat"), Some("perplexity")) => (
			ImportStatus::Unsupported,
			"agentgateway serves provider perplexity only on /v1/responses; LiteLLM chat mode requests to /v1/chat/completions will fail"
				.to_string(),
		),
		(Some("chat"), Some(_))
			if provider_prefix.is_some_and(|prefix| prefix.eq_ignore_ascii_case("text-completion-openai")) =>
		{
			(
				ImportStatus::Manual,
				"LiteLLM sends chat requests for text-completion-openai models to the upstream /v1/completions API; agentgateway sends them to /v1/chat/completions"
					.to_string(),
			)
		},
		(Some("chat"), Some(provider @ ("openAI" | "azure" | "xai" | "vertex"))) => (
			ImportStatus::Approximate,
			format!(
				"LiteLLM sends chat requests for provider {provider} to the upstream Responses API for Responses-only models, such as o3-pro, and for some tool or reasoning requests; agentgateway sends them to the provider's chat API"
			),
		),
		(Some("chat"), Some(_)) => (
			ImportStatus::Exact,
			"LiteLLM chat mode needs no agentgateway setting".to_string(),
		),
		(Some("responses"), Some("anthropic")) => (
			ImportStatus::Unsupported,
			"agentgateway cannot translate /v1/responses requests for provider anthropic; LiteLLM responses mode translates them to the Messages API"
				.to_string(),
		),
		(
			Some("responses"),
			Some(
				provider @ ("openAI" | "ollama" | "deepseek" | "groq" | "huggingface" | "openrouter" | "xai"
				| "fireworks" | "perplexity"),
			),
		) => (
			ImportStatus::Manual,
			format!(
				"LiteLLM responses mode routes chat requests through the Responses API; agentgateway does not pin this per model, so clients must call /v1/responses, which it sends to the upstream Responses API for provider {provider}"
			),
		),
		(Some("responses"), Some(provider)) => (
			ImportStatus::Manual,
			format!(
				"LiteLLM responses mode routes chat requests through the Responses API; agentgateway does not pin this per model, and for provider {provider} it forwards /v1/responses requests to the upstream Responses API, translates them to another upstream API, or rejects them, depending on the model"
			),
		),
		(Some(mode @ ("embedding" | "rerank" | "decisions" | "evaluation")), Some(provider)) => {
			let path = match mode {
				"embedding" => "/v1/embeddings",
				"rerank" => "/v1/rerank",
				_ => "/v1/decisions",
			};
			// Exact only where a LiteLLM proxy and agentgateway were observed sending the same upstream request.
			match (mode, provider) {
				("embedding", "openAI" | "mistral" | "openrouter" | "togetherai" | "fireworks" | "nebius") => (
					ImportStatus::Exact,
					format!("agentgateway serves LiteLLM {mode} mode for provider {provider} on {path}"),
				),
				// LiteLLM picks Cohere's v1 rerank API for some api_base values and request parameters,
				// and rewrites Fireworks' and Together's rerank responses; agentgateway always uses v2 and passes the response through.
				("embedding", "azure" | "gemini" | "bedrock" | "vertex" | "cohere" | "ollama" | "deepinfra")
				| (
					"rerank",
					"openAI" | "bedrock" | "vertex" | "openrouter" | "cohere" | "fireworks" | "togetherai",
				)
				| ("decisions" | "evaluation", "openAI" | "gemini" | "azure") => (
					ImportStatus::Approximate,
					format!(
						"agentgateway serves LiteLLM {mode} mode for provider {provider} on {path}; the upstream request or the response can differ from LiteLLM's"
					),
				),
				_ => (
					ImportStatus::Unsupported,
					format!(
						"agentgateway does not serve {path} for provider {provider}; LiteLLM {mode} mode requests to this model will fail"
					),
				),
			}
		},
		(
			Some(
				mode @ ("completion"
				| "image_generation"
				| "image_edit"
				| "audio_transcription"
				| "audio_speech"
				| "ocr"),
			),
			Some(_),
		) => (
			ImportStatus::Manual,
			format!(
				"agentgateway forwards LiteLLM {mode} mode requests in OpenAI format without translation or guardrails, rewriting only the model name and applying request defaults to JSON bodies; confirm the provider accepts them"
			),
		),
		(Some(mode), Some(_)) => (
			ImportStatus::Unsupported,
			format!("LiteLLM mode {mode:?} has no agentgateway model-serving endpoint"),
		),
	};
	findings.push(ImportFinding {
		source_path: format!("{source_path}.model_info.mode"),
		status,
		message,
	});
}

/// Aligns endpoint parameters with what LiteLLM sends upstream, once credentials are applied.
/// LiteLLM never forwards the caller's key, while agentgateway forwards the client's
/// Authorization header when a model has no `apiKey`.
fn apply_litellm_endpoint_params(
	source_path: &str,
	key_source: Option<&str>,
	own_params: &[String],
	credential: Option<&LiteLlmCredential>,
	model: &mut ImportedModel,
	plan: &mut ImportPlan,
) {
	let model_path = |field: &str| format!("{source_path}.litellm_params.{field}");
	let shared = matches!(model.provider, ImportedModelProvider::Reference(_));
	let (provider, params, provider_headers) = match &model.provider {
		ImportedModelProvider::Inline(provider) => (provider.clone(), &mut model.params, None),
		ImportedModelProvider::Reference(name) => {
			let Some(provider) = plan.providers.iter_mut().find(|p| p.name == *name) else {
				return;
			};
			(
				provider.provider.clone(),
				&mut provider.params,
				Some(provider.request_headers.clone()),
			)
		},
	};
	// A value the deployment did not set itself is reported on the credential it came from.
	let path = |field: &str, param: &str| match credential {
		Some(credential)
			if shared
				|| (!own_params.iter().any(|key| key == param)
					&& credential.params.contains_key(param)) =>
		{
			format!("{}.credential_values.{field}", credential.source_path)
		},
		_ => model_path(field),
	};
	let mut findings = Vec::new();
	if provider == "openAI" {
		let message = "LiteLLM does not send api_version to OpenAI endpoints and it was not emitted";
		if own_params.iter().any(|key| key == "azureApiVersion") {
			findings.push((
				model_path("api_version"),
				ImportStatus::Exact,
				message.to_string(),
			));
		}
		if params.remove("azureApiVersion").is_some() {
			findings.push((
				path("api_version", "azureApiVersion"),
				ImportStatus::Exact,
				message.to_string(),
			));
		}
	}
	if provider == "ollama" {
		if !is_set(params.get("baseUrl")) {
			params.remove("baseUrl");
			findings.push((
				path("api_base", "baseUrl"),
				ImportStatus::Manual,
				"No api_base is set, so LiteLLM uses OLLAMA_API_BASE or http://localhost:11434; agentgateway uses http://localhost:11434/v1, so set params.baseUrl if OLLAMA_API_BASE is set".to_string(),
			));
		} else if let Some(Value::String(base_url)) = params.get_mut("baseUrl") {
			let trimmed = base_url.trim_end_matches('/');
			// LiteLLM also accepts the full native endpoint as api_base.
			let base = trimmed.strip_suffix("/api/generate").unwrap_or(trimmed);
			let rewritten = if base.ends_with("/v1") {
				base.to_string()
			} else {
				format!("{base}/v1")
			};
			if base.starts_with('$') {
				findings.push((
					path("api_base", "baseUrl"),
					ImportStatus::Manual,
					"LiteLLM calls Ollama's native API under api_base, but agentgateway uses Ollama's OpenAI-compatible API; make sure the referenced URL ends in /v1".to_string(),
				));
			} else if rewritten != trimmed {
				*base_url = rewritten;
				findings.push((
					path("api_base", "baseUrl"),
					ImportStatus::Approximate,
					"LiteLLM calls Ollama's native API under api_base, but agentgateway uses Ollama's OpenAI-compatible API, so baseUrl was rewritten to end in /v1".to_string(),
				));
			}
		}
	}
	// LiteLLM treats an empty or null api_key as unset.
	let keyless = !is_set(params.get("apiKey")) && matches!(provider.as_str(), "openAI" | "ollama");
	if keyless {
		let api_key = path("api_key", "apiKey");
		params.remove("apiKey");
		findings.push(match (provider.as_str(), key_source) {
			(_, Some(source)) => (
				api_key,
				ImportStatus::Manual,
				format!(
					"No api_key is set, so LiteLLM uses {source}; set params.apiKey manually; until then the client's Authorization header is removed and requests go upstream without one"
				),
			),
			("ollama", None) => (
				api_key,
				ImportStatus::Approximate,
				"No api_key is set, so LiteLLM sends no Authorization header unless OLLAMA_API_KEY is set; the client's Authorization header is removed from upstream requests".to_string(),
			),
			(_, None) => {
				params.insert("apiKey".to_string(), json!("$OPENAI_API_KEY"));
				(
					api_key,
					ImportStatus::Approximate,
					"No api_key is set, so LiteLLM uses the OPENAI_API_KEY environment variable; apiKey was set to $OPENAI_API_KEY, which must be set and not empty when agentgateway starts".to_string(),
				)
			},
		});
		if !params.contains_key("apiKey") {
			remove_client_authorization(model, provider_headers);
		}
	}
	for (source_path, status, message) in findings {
		let finding = ImportFinding {
			source_path,
			status,
			message,
		};
		// Models that share a credential would otherwise repeat its findings.
		if !plan.findings.contains(&finding) {
			plan.findings.push(finding);
		}
	}
}

/// Stops agentgateway forwarding the client's Authorization header to a model without an `apiKey`.
fn remove_client_authorization(
	model: &mut ImportedModel,
	provider_headers: Option<IndexMap<String, String>>,
) {
	// Model-level requestHeaders replace the provider's defaults, so carry those over.
	if let Some(headers) = provider_headers
		&& !model.request_headers_override_defaults
	{
		model.request_headers = headers;
	}
	// A fixed upstream Authorization header already replaces the client's.
	if !model.request_headers.contains_key("authorization") {
		model.request_headers_remove = vec!["authorization".to_string()];
	}
}

// LiteLLM treats null and empty settings as unset.
fn is_set(value: Option<&Value>) -> bool {
	value.is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
}

/// LiteLLM request parameters emitted as `llm.models[].defaults`. Both gateways apply them only
/// when the client request omits the field.
const LITELLM_REQUEST_DEFAULTS: [&str; 8] = [
	"temperature",
	"max_tokens",
	"max_completion_tokens",
	"top_p",
	"frequency_penalty",
	"presence_penalty",
	"seed",
	"stop",
];

const LITELLM_DROPPED_DEFAULT: &str =
	"Listed in additional_drop_params, so LiteLLM removes it from requests; it was not emitted";

const LITELLM_DROP_PARAMS_GUIDANCE: &str = "LiteLLM parameter dropping has no agentgateway equivalent and was not emitted; agentgateway does not check request parameters, including emitted defaults, against what the upstream model supports";

/// Classifies one LiteLLM request default and returns the value to emit, if any.
fn litellm_request_default(
	key: &str,
	value: Value,
	native_gemini: bool,
	drop_params: bool,
) -> (ImportStatus, &'static str, Option<Value>) {
	let env_name = value
		.as_str()
		.and_then(|value| value.strip_prefix("os.environ/"));
	// agentgateway ends `$NAME` at the first character that is not alphanumeric or `_`.
	let is_env = env_name.is_some_and(|name| {
		!name.is_empty()
			&& name
				.chars()
				.all(|character| character.is_alphanumeric() || character == '_')
	});
	let valid = if env_name.is_some() {
		// A substituted stop takes its YAML type in agentgateway (`###` becomes a comment).
		is_env && key != "stop"
	} else {
		match key {
			"max_tokens" | "max_completion_tokens" => value
				.as_u64()
				.is_some_and(|value| u32::try_from(value).is_ok()),
			"seed" => value.as_i64().is_some(),
			// LiteLLM resolves os.environ/ only in a scalar value and sends list items as written.
			"stop" => {
				value.is_string()
					|| value
						.as_array()
						.is_some_and(|list| list.iter().all(Value::is_string))
			},
			// agentgateway reads these fields as f32 and sends that value upstream.
			_ => value.as_f64().is_some_and(|number| {
				(number as f32)
					.to_string()
					.parse::<f64>()
					.is_ok_and(|parsed| parsed == number)
			}),
		}
	};
	let (status, message, emit) = if value.is_null() {
		(
			ImportStatus::Exact,
			"A null LiteLLM request default sets nothing and was not emitted",
			false,
		)
	} else if !valid {
		(
			ImportStatus::Manual,
			"agentgateway would reject or alter this request default, so it was not emitted",
			false,
		)
	} else if is_env {
		(
			ImportStatus::Approximate,
			"Mapped to a request default; LiteLLM sends the environment value as a string, while agentgateway substitutes it into the configuration where it takes its YAML type",
			true,
		)
	} else if matches!(key, "temperature" | "top_p") && native_gemini {
		(
			ImportStatus::Approximate,
			"Mapped to a request default; agentgateway also adds it as a top-level field to native Gemini generateContent requests, where LiteLLM leaves it out",
			true,
		)
	} else if matches!(key, "temperature" | "top_p") && drop_params {
		(
			ImportStatus::Approximate,
			"Mapped to a request default; with drop_params set, LiteLLM removes it for models that do not support it, such as OpenAI o1, while agentgateway always sends it",
			true,
		)
	} else if matches!(key, "temperature" | "top_p") {
		(ImportStatus::Exact, "Mapped to a request default", true)
	} else {
		(
			ImportStatus::Approximate,
			"Mapped to a request default; agentgateway also adds it to request bodies on endpoints where LiteLLM leaves it out, such as /v1/responses",
			true,
		)
	};
	let value = emit.then(|| {
		if is_env {
			normalize_environment_references(value)
		} else {
			escape_dollars(value)
		}
	});
	(status, message, value)
}

/// agentgateway also accepts native Gemini generateContent requests for these providers.
fn serves_native_gemini(provider: &str) -> bool {
	matches!(provider, "gemini" | "vertex")
}

/// Whether LiteLLM removes parameters the model does not support.
fn drops_litellm_params(params: &Map<String, Value>) -> bool {
	params.get("drop_params") == Some(&Value::Bool(true))
}

/// Resolves `router_settings.default_litellm_params`, which LiteLLM (observed on 1.112.2) applies to
/// every deployment ahead of the deployment's own value. A key maps to null when it shadows without
/// being emitted. The map also carries the router's `additional_drop_params`, which replaces each
/// deployment's own list.
fn litellm_router_defaults(
	value: Option<&Value>,
	native_gemini: bool,
	drop_params: bool,
	findings: &mut Vec<ImportFinding>,
) -> Map<String, Value> {
	let source_path = "router_settings.default_litellm_params";
	let mut defaults = Map::new();
	let Some(value) = value else {
		return defaults;
	};
	let Some(params) = value.as_object().filter(|params| !params.is_empty()) else {
		let (status, message) = if value.is_null() || value.is_object() {
			(
				ImportStatus::Exact,
				"An empty default_litellm_params sets nothing",
			)
		} else {
			(
				ImportStatus::Manual,
				"default_litellm_params must be a mapping and was not applied",
			)
		};
		findings.push(ImportFinding {
			source_path: source_path.to_string(),
			status,
			message: message.to_string(),
		});
		return defaults;
	};
	let drop_list = params
		.get("additional_drop_params")
		.and_then(Value::as_array);
	if let Some(drop_list) = drop_list {
		defaults.insert(
			"additional_drop_params".to_string(),
			Value::Array(drop_list.clone()),
		);
	}
	for (key, value) in params {
		let (status, message) = if drop_list.is_some_and(|list| list.contains(&json!(key))) {
			(ImportStatus::Manual, LITELLM_DROPPED_DEFAULT)
		} else if LITELLM_REQUEST_DEFAULTS.contains(&key.as_str()) {
			let (status, message, emitted) =
				litellm_request_default(key, value.clone(), native_gemini, drop_params);
			// A null router value sets nothing, so the deployment's own value still applies.
			if !value.is_null() {
				defaults.insert(key.clone(), emitted.unwrap_or(Value::Null));
			}
			(status, message)
		} else if matches!(key.as_str(), "drop_params" | "additional_drop_params") {
			(ImportStatus::Manual, LITELLM_DROP_PARAMS_GUIDANCE)
		} else if PROMPT_TEMPLATE_KEYS.contains(&key.as_str()) {
			report_litellm_cache_value(
				findings,
				&format!("{source_path}.{key}"),
				value,
				ImportStatus::Unsupported,
				PROMPT_TEMPLATE_GUIDANCE,
			);
			continue;
		} else {
			(
				ImportStatus::Manual,
				"LiteLLM parameter requires manual review and was not emitted",
			)
		};
		findings.push(ImportFinding {
			source_path: format!("{source_path}.{key}"),
			status,
			message: message.to_string(),
		});
	}
	defaults
}

/// LiteLLM reads a missing api_key from the provider's environment and never forwards the caller's
/// key, while agentgateway forwards the client's Authorization header when a model has no `apiKey`.
fn apply_litellm_environment_key(
	model_path: &str,
	credential_path: Option<&str>,
	global_api_key: Option<&str>,
	model: &mut ImportedModel,
	plan: &mut ImportPlan,
) {
	let (provider, params, source_path, provider_headers) = match &model.provider {
		ImportedModelProvider::Inline(provider) => (
			provider.as_str(),
			&mut model.params,
			format!("{model_path}.litellm_params.api_key"),
			None,
		),
		ImportedModelProvider::Reference(name) => {
			let Some(provider) = plan.providers.iter_mut().find(|p| p.name == *name) else {
				return;
			};
			(
				provider.provider.as_str(),
				&mut provider.params,
				format!(
					"{}.credential_values.api_key",
					credential_path.unwrap_or(model_path)
				),
				Some(provider.request_headers.clone()),
			)
		},
	};
	let Some(env_keys) = litellm_environment_keys(provider) else {
		return;
	};
	let lookup = env_keys.join(", then ");
	let (status, message) = match global_api_key {
		_ if is_set(params.get("apiKey")) => return,
		Some(global_api_key) => (
			ImportStatus::Manual,
			format!(
				"No api_key is set, so LiteLLM uses {global_api_key} or reads {lookup}, depending on the provider; set params.apiKey to the key LiteLLM uses; until then the client's Authorization header is removed and requests go upstream without one"
			),
		),
		None => {
			// LiteLLM checks MISTRAL_AZURE_API_KEY first, but only Azure-hosted Mistral sets it.
			let env_key = match provider {
				"mistral" => "$MISTRAL_API_KEY".to_string(),
				_ => format!("${}", env_keys[0]),
			};
			params.insert("apiKey".to_string(), json!(env_key));
			(
				ImportStatus::Approximate,
				format!(
					"No api_key is set, so LiteLLM reads {lookup}; apiKey was set to {env_key}, which must be set when agentgateway starts"
				),
			)
		},
	};
	if status == ImportStatus::Manual {
		remove_client_authorization(model, provider_headers);
	}
	let finding = ImportFinding {
		source_path,
		status,
		message,
	};
	// Models that share a credential would otherwise repeat its finding.
	if !plan.findings.contains(&finding) {
		plan.findings.push(finding);
	}
}

/// Environment variables LiteLLM 1.112 reads, in order, for a deployment without an api_key.
fn litellm_environment_keys(provider: &str) -> Option<&'static [&'static str]> {
	let keys: &'static [&'static str] = match provider {
		"anthropic" => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
		"gemini" => &["GOOGLE_API_KEY", "GEMINI_API_KEY", "PALM_API_KEY"],
		"cohere" => &["COHERE_API_KEY", "CO_API_KEY"],
		"huggingface" => &["HF_TOKEN", "HUGGINGFACE_API_KEY"],
		"groq" => &["GROQ_API_KEY"],
		"mistral" => &["MISTRAL_AZURE_API_KEY", "MISTRAL_API_KEY"],
		"openrouter" => &["OPENROUTER_API_KEY", "OR_API_KEY"],
		"togetherai" => &[
			"TOGETHER_API_KEY",
			"TOGETHER_AI_API_KEY",
			"TOGETHERAI_API_KEY",
		],
		"xai" => &["XAI_API_KEY"],
		"deepinfra" => &["DEEPINFRA_API_KEY"],
		"deepseek" => &["DEEPSEEK_API_KEY"],
		"fireworks" => &[
			"FIREWORKS_API_KEY",
			"FIREWORKS_AI_API_KEY",
			"FIREWORKSAI_API_KEY",
			"FIREWORKS_AI_TOKEN",
		],
		"perplexity" => &["PERPLEXITYAI_API_KEY", "PERPLEXITY_API_KEY"],
		"nebius" => &["NEBIUS_API_KEY"],
		"coreweave" => &["WANDB_API_KEY"],
		_ => return None,
	};
	Some(keys)
}

/// Reports a LiteLLM field whose value is emitted as written.
fn mapped_litellm_field(source_path: String, value: &str, message: &str) -> ImportFinding {
	let (status, message) = if value.contains('$') {
		(ImportStatus::Manual, LITELLM_DOLLAR_VALUE)
	} else {
		(ImportStatus::Exact, message)
	};
	ImportFinding {
		source_path,
		status,
		message: message.to_string(),
	}
}

const LITELLM_MAPPED_PARAM: &str = "Mapped to agentgateway model params";
const LITELLM_DOLLAR_VALUE: &str = "LiteLLM uses this value as written, but agentgateway expands `$` in it as an environment reference when loading the config; review the emitted value";

/// Removes the generic finding on a moved provider parameter that another finding reports in detail.
fn drop_shadowed_litellm_params(findings: &mut Vec<ImportFinding>) {
	let generic = |finding: &ImportFinding| {
		finding
			.message
			.strip_prefix(LITELLM_MAPPED_PARAM)
			.is_some_and(|rest| rest.is_empty() || rest == ", but the model was not emitted")
	};
	let detailed = findings
		.iter()
		.filter(|finding| !generic(finding))
		.map(|finding| finding.source_path.clone())
		.collect::<HashSet<_>>();
	findings.retain(|finding| !generic(finding) || !detailed.contains(&finding.source_path));
	// The value is not there to review once another finding says it was not emitted.
	let unemitted = findings
		.iter()
		.filter(|finding| finding.message.contains("was not emitted"))
		.map(|finding| finding.source_path.clone())
		.collect::<HashSet<_>>();
	findings.retain(|finding| {
		finding.message != LITELLM_DOLLAR_VALUE || !unemitted.contains(&finding.source_path)
	});
}

/// Reports the fields of a LiteLLM deployment that was not imported and that have no finding yet.
fn report_rejected_litellm_fields(
	findings: &mut Vec<ImportFinding>,
	source_path: &str,
	litellm_params: &[String],
) {
	let paths = std::iter::once(format!("{source_path}.model_name")).chain(
		litellm_params
			.iter()
			.map(|key| format!("{source_path}.litellm_params.{key}")),
	);
	for path in paths {
		if !findings.iter().any(|finding| finding.source_path == path) {
			findings.push(ImportFinding {
				source_path: path,
				status: ImportStatus::Manual,
				message: "LiteLLM field was not emitted because its deployment was not imported"
					.to_string(),
			});
		}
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

/// The parameter agentgateway requires for `provider`, the LiteLLM field it is imported from, and
/// where LiteLLM looks when that field is unset.
fn required_provider_param(provider: &str) -> Option<(&'static str, &'static str, &'static str)> {
	match provider {
		"vertex" => Some((
			"vertexProject",
			"vertex_project",
			"litellm_settings.vertex_project, VERTEXAI_PROJECT or the project of its Google credentials",
		)),
		"bedrock" => Some((
			"awsRegion",
			"aws_region_name",
			"the region in a model ARN, AWS_REGION_NAME, AWS_REGION, the AWS profile or us-west-2",
		)),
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

const LITELLM_UNSET: &str = "LiteLLM reads a null or empty value as unset; it was not emitted";

/// LiteLLM reads a null or empty credential parameter as unset.
fn is_litellm_unset(value: &Value) -> bool {
	value.is_null() || value == ""
}

/// LiteLLM sends all of these to the Azure v1 API, reading "none" in any case.
fn is_azure_v1_version(version: &str) -> bool {
	matches!(version, "v1" | "preview" | "latest") || version.eq_ignore_ascii_case("none")
}

/// LiteLLM reads `base_url` in preference to `api_base`.
fn azure_base_key(params: &Map<String, Value>) -> &'static str {
	if params.contains_key("base_url") {
		"base_url"
	} else {
		"api_base"
	}
}

/// A literal `baseUrl` that the native loader accepts.
fn azure_base_url(params: &Map<String, Value>) -> Option<url::Url> {
	params
		.get("baseUrl")
		.and_then(Value::as_str)
		.and_then(|base_url| url::Url::parse(base_url).ok())
		.filter(|url| {
			url.username().is_empty()
				&& url.password().is_none()
				&& url.query().is_none()
				&& url.fragment().is_none()
		})
}

/// Sets the resource parameters agentgateway requires for an Azure model.
/// Returns false when LiteLLM's upstream URL for the deployment cannot be reproduced.
fn map_azure_endpoint(
	params: &mut Map<String, Value>,
	model_id: &str,
	source_prefix: &str,
	base_key: &str,
	version_prefix: &str,
	findings: &mut Vec<ImportFinding>,
) -> bool {
	let version = params
		.get("azureApiVersion")
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_string();
	if !map_azure_resource(params, model_id, source_prefix, base_key, findings) {
		let url = azure_base_url(params);
		let path = url
			.as_ref()
			.map_or("", |url| url.path().trim_end_matches('/'));
		let v1_root = path.strip_suffix("/openai/v1");
		// LiteLLM defaults to the v1 API on a base ending in /openai/v1.
		let v1 = is_azure_v1_version(&version) || (version.is_empty() && v1_root.is_some());
		// Both gateways append the same path to the base URL: the dated deployments path to any
		// base, the v1 path to a bare host or to the base before /openai/v1.
		let appendable = match params.get("baseUrl").and_then(Value::as_str) {
			Some(base_url) if base_url.starts_with('$') => !v1,
			_ => url.as_ref().is_some_and(|url| {
				// LiteLLM sends Cloudflare AI Gateway requests to a path without /openai/deployments.
				url.host_str() != Some("gateway.ai.cloudflare.com")
					&& if v1 {
						path.is_empty() || v1_root.is_some()
					} else {
						!path.contains("/openai/deployments")
					}
			}),
		};
		if (version.is_empty() && !v1)
			|| !appendable
			|| split_provider(model_id).0.eq_ignore_ascii_case("azure_ai")
		{
			return false;
		}
		if v1 {
			if let (Some(mut url), Some(root)) = (url.clone(), v1_root) {
				url.set_path(root);
				let base_url = url.as_str().trim_end_matches('/').to_string();
				params.insert("baseUrl".to_string(), json!(base_url));
			}
			params.insert("azureApiVersion".to_string(), json!("v1"));
		}
		params.insert("azureResourceName".to_string(), json!("unused"));
		params.insert("azureResourceType".to_string(), json!("openAI"));
		findings.push(ImportFinding {
			source_path: format!("{source_prefix}.{base_key}"),
			status: ImportStatus::Approximate,
			message: format!(
				"Kept {base_key} as baseUrl with a placeholder azureResourceName, which agentgateway ignores while baseUrl is set; the upstream URL matches LiteLLM only when {base_key} is an Azure OpenAI endpoint without a deployment path"
			),
		});
	}
	if version.starts_with('$') {
		findings.push(ImportFinding {
			source_path: format!("{version_prefix}.api_version"),
			status: ImportStatus::Manual,
			message: "LiteLLM api_version is an environment reference; the upstream URL matches LiteLLM only when it resolves to a dated version, because LiteLLM sends v1, preview, latest and none to the v1 API; set azureApiVersion to v1 for those"
				.to_string(),
		});
	}
	true
}

/// Whether LiteLLM calls the deployment with its dated Azure OpenAI client.
fn is_azure_dated(params: &Map<String, Value>) -> bool {
	let version = params.get("azureApiVersion").and_then(Value::as_str);
	!version.is_some_and(is_azure_v1_version)
		&& params.get("azureResourceType") == Some(&json!("openAI"))
}

/// LiteLLM sends an Azure API key as `api-key`, except to the v1 API and Foundry projects, where
/// it is a bearer token like agentgateway's `apiKey`.
fn map_azure_api_key(
	params: &mut Map<String, Value>,
	auth: &mut Option<Value>,
	source_prefix: &str,
	findings: &mut Vec<ImportFinding>,
) {
	if params.get("apiKey").is_some_and(is_litellm_unset) {
		params.shift_remove("apiKey");
	}
	let version = params.get("azureApiVersion").and_then(Value::as_str);
	if !is_azure_dated(params) {
		return;
	}
	// An environment reference may resolve to a v1 version, where LiteLLM sends a bearer token.
	let (status, caveat) = match version {
		None => (
			ImportStatus::Manual,
			"; api_version is not set, so agentgateway calls the v1 API, not LiteLLM's default dated version, until azureApiVersion is set",
		),
		Some(version) if version.starts_with('$') => (ImportStatus::Approximate, ""),
		_ => (ImportStatus::Exact, ""),
	};
	let Some(key) = params.shift_remove("apiKey") else {
		return;
	};
	*auth = Some(json!({"key": {"value": key, "location": {"header": {"name": "api-key"}}}}));
	findings.push(ImportFinding {
		source_path: format!("{source_prefix}.api_key"),
		status,
		message: format!(
			"Mapped api_key to backend auth in the api-key header, where LiteLLM sends it for dated Azure API versions; the caller's Authorization header is removed, as LiteLLM does not forward it{caveat}"
		),
	});
}

const LITELLM_AZURE_SERVICE_PRINCIPAL_PARAMS: [&str; 3] =
	["tenant_id", "client_id", "client_secret"];
const LITELLM_AZURE_AUTH_PARAMS: [&str; 7] = [
	"azure_ad_token",
	"tenant_id",
	"client_id",
	"client_secret",
	"azure_scope",
	"azure_username",
	"azure_password",
];
const LITELLM_AZURE_AUTH_MAPPED: &str = "Mapped to the model's backend auth";
const LITELLM_AZURE_TOKEN_UNUSED: &str =
	", and rejects the pair on dated API versions; it was not emitted";

/// Maps LiteLLM Entra ID parameters to the model's `auth`, in LiteLLM's order of precedence:
/// `api_key`, a service principal, then a static token. LiteLLM fills parameters the model does
/// not set from its credential. Returns `Err` when the deployment authenticates with an identity
/// agentgateway cannot represent, so it must not be emitted.
fn take_litellm_azure_auth(
	source: &mut Map<String, Value>,
	credential: Option<&LiteLlmCredential>,
	has_api_key: bool,
	refresh: bool,
	foundry: bool,
	source_path: &str,
	findings: &mut Vec<ImportFinding>,
) -> Result<Option<Value>, ()> {
	let mut report = |path: &str, status, message: String| {
		findings.push(ImportFinding {
			source_path: path.to_string(),
			status,
			message,
		});
	};
	let values = LITELLM_AZURE_AUTH_PARAMS
		.into_iter()
		.filter_map(|key| {
			let model =
				(source.remove(key)).map(|value| (value, format!("{source_path}.litellm_params")));
			let credential = credential.and_then(|credential| {
				let path = format!("{}.credential_values", credential.source_path);
				Some((credential.azure_auth.get(key)?.clone(), path))
			});
			// LiteLLM requests an empty azure_scope as it is written, except for a Foundry project.
			let (set, unset) = model
				.into_iter()
				.chain(credential)
				.map(|(value, path)| (value, format!("{path}.{key}")))
				.partition::<Vec<_>, _>(|(value, _)| {
					!is_litellm_unset(value) || (key == "azure_scope" && value == "" && !foundry)
				});
			for (_, path) in unset {
				report(&path, ImportStatus::Exact, LITELLM_UNSET.to_string());
			}
			let (value, path) = set.into_iter().next()?;
			Some((key, (normalize_environment_references(value), path)))
		})
		.collect::<IndexMap<_, _>>();
	let text = |key: &str| values.get(key).and_then(|(value, _)| value.as_str());
	let has = |keys: &[&str]| keys.iter().any(|key| values.contains_key(*key));
	// LiteLLM builds a password token provider even next to api_key.
	let password = ["client_id", "azure_username", "azure_password"];
	let key_and_password = has_api_key && password.iter().all(|key| text(key).is_some());
	let outcome = if has_api_key {
		Ok((None, &[][..], "with api_key"))
	} else if values.values().any(|(value, _)| !value.is_string()) {
		Err((
			ImportStatus::Manual,
			"LiteLLM Azure credential parameters must be strings",
		))
	} else if let [Some(tenant_id), Some(client_id), Some(client_secret)] =
		LITELLM_AZURE_SERVICE_PRINCIPAL_PARAMS.map(text)
	{
		let mut azure = json!({"explicitConfig": {"clientSecret": {
			"tenant_id": tenant_id,
			"client_id": client_id,
			"client_secret": client_secret,
		}}});
		if let Some(scope) = text("azure_scope") {
			azure["scopes"] = json!([scope]);
		}
		Ok((
			Some(json!({"azure": azure})),
			&["tenant_id", "client_id", "client_secret", "azure_scope"][..],
			"with the service principal",
		))
	} else if text("azure_username").is_some() && text("azure_password").is_some() {
		Err((
			ImportStatus::Unsupported,
			"agentgateway has no username and password Azure credential",
		))
	} else if text("azure_ad_token").is_some_and(|token| token.starts_with("oidc/")) {
		Err((
			ImportStatus::Manual,
			"agentgateway cannot exchange a configured OIDC token for an Entra ID token",
		))
	} else if has(&LITELLM_AZURE_SERVICE_PRINCIPAL_PARAMS) {
		Err((
			ImportStatus::Manual,
			"LiteLLM completes a partial service principal from AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET, which agentgateway cannot combine with configured values",
		))
	} else if refresh && has(&["azure_ad_token", "azure_scope"]) {
		Err((
			ImportStatus::Manual,
			"With enable_azure_ad_token_refresh LiteLLM authenticates with its default Azure credential, requesting azure_scope and not sending azure_ad_token, which the importer does not map",
		))
	} else if let Some(token) = text("azure_ad_token") {
		Ok((
			Some(json!({"key": {"value": token}})),
			&["azure_ad_token"][..],
			"with azure_ad_token",
		))
	} else {
		Ok((None, &[][..], "without an Entra ID token request"))
	};
	match outcome {
		Ok((auth, mapped, credential)) => {
			for (key, (_, path)) in &values {
				let (status, message) = if *key == "azure_ad_token" && mapped.contains(key) {
					let message = format!(
						"{LITELLM_AZURE_AUTH_MAPPED}; LiteLLM authenticates with AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET instead when its environment sets all three"
					);
					(ImportStatus::Approximate, message)
				} else if mapped.contains(key) {
					(ImportStatus::Exact, LITELLM_AZURE_AUTH_MAPPED.to_string())
				} else {
					let unused = match *key {
						"azure_ad_token" => LITELLM_AZURE_TOKEN_UNUSED,
						key if key_and_password && password.contains(&key) => LITELLM_AZURE_TOKEN_UNUSED,
						_ => "; it was not emitted",
					};
					let message = format!(
						"LiteLLM does not use this parameter when it authenticates {credential}{unused}"
					);
					(ImportStatus::Manual, message)
				};
				report(path, status, message);
			}
			Ok(auth)
		},
		Err((status, reason)) => {
			for (_, path) in values.values() {
				report(path, status, format!("{reason}; the model was not emitted"));
			}
			let reference = format!("{source_path}.litellm_params.");
			if values
				.values()
				.all(|(_, path)| !path.starts_with(&reference))
			{
				let path = format!("{reference}litellm_credential_name");
				report(
					&path,
					status,
					format!("{reason}; the model was not emitted"),
				);
			}
			Err(())
		},
	}
}

/// Replaces a literal Azure `baseUrl` with the resource it names.
fn map_azure_resource(
	params: &mut Map<String, Value>,
	model_id: &str,
	source_prefix: &str,
	base_key: &str,
	findings: &mut Vec<ImportFinding>,
) -> bool {
	let Some(url) =
		azure_base_url(params).filter(|url| url.scheme() == "https" && url.port().is_none())
	else {
		return false;
	};
	let host = url.host_str().unwrap_or_default();
	let path = url.path().trim_end_matches('/');
	let (provider, model) = split_provider(model_id);
	let version = params.get("azureApiVersion").and_then(Value::as_str);
	let has_version = version.is_some();
	let v1_version = version.is_some_and(is_azure_v1_version);
	let (name, resource_type, project, v1) = if provider.eq_ignore_ascii_case("azure_ai") {
		let model = model.to_ascii_lowercase();
		// LiteLLM serves these models from routes other than the project's OpenAI v1 API,
		// and a wildcard can match them.
		if ["claude", "agents/", "model_router", "model-router", "*"]
			.iter()
			.any(|route| model.contains(route))
		{
			return false;
		}
		let project = path
			.strip_suffix("/openai/v1")
			.unwrap_or(path)
			.strip_prefix("/api/projects/");
		let (Some(name), Some(project)) = (host.strip_suffix(".services.ai.azure.com"), project) else {
			return false;
		};
		(name, "foundry", Some(project), false)
	} else {
		let Some(name) = host.strip_suffix(".openai.azure.com") else {
			return false;
		};
		let v1 = match path {
			"" => v1_version,
			"/openai/v1" if v1_version || !has_version => true,
			_ => return false,
		};
		(name, "openAI", None, v1)
	};
	if name.is_empty()
		|| name.contains('.')
		|| project.is_some_and(|project| project.is_empty() || project.contains('/'))
	{
		return false;
	}
	params.remove("baseUrl");
	params.insert("azureResourceName".to_string(), json!(name));
	params.insert("azureResourceType".to_string(), json!(resource_type));
	if v1 {
		params.insert("azureApiVersion".to_string(), json!("v1"));
	} else if project.is_none() && !has_version {
		findings.push(ImportFinding {
			source_path: format!("{source_prefix}.api_version"),
			status: ImportStatus::Manual,
			message: "LiteLLM api_version is not set, so LiteLLM calls its default dated Azure API while agentgateway calls the v1 API; set azureApiVersion to keep the dated API"
				.to_string(),
		});
	}
	if let Some(project) = project {
		params.insert("azureProjectName".to_string(), json!(project));
	}
	findings.push(ImportFinding {
		source_path: format!("{source_prefix}.{base_key}"),
		status: ImportStatus::Exact,
		message: format!("Mapped Azure endpoint to azureResourceName {name:?}"),
	});
	true
}

/// LiteLLM Bedrock credential parameters and the AWS `auth` field each maps to; empty when
/// agentgateway has no equivalent.
const LITELLM_AWS_AUTH_PARAMS: [(&str, &str); 10] = [
	("aws_access_key_id", "accessKeyId"),
	("aws_secret_access_key", "secretAccessKey"),
	("aws_session_token", "sessionToken"),
	("aws_role_name", "roleArn"),
	("aws_session_name", "sessionName"),
	("aws_external_id", "externalId"),
	("aws_profile_name", ""),
	("aws_web_identity_token", ""),
	("aws_sts_endpoint", ""),
	("aws_session_tags", ""),
];

/// What LiteLLM `credential_list` entries and `environment_variables` contribute to Bedrock auth.
struct LiteLlmBedrockSources {
	/// Credentials whose values set the AWS identity.
	aws_credentials: HashSet<String>,
	/// Credentials whose values set a non-empty `api_key`.
	bearer_credentials: HashSet<String>,
	/// Names set in `environment_variables`.
	environment: HashSet<String>,
}

impl LiteLlmBedrockSources {
	/// The `environment_variables` LiteLLM reads for this deployment's AWS identity: each `AWS_*`
	/// variable stands in for its parameter when the deployment leaves that unset.
	fn environment_fallbacks(&self, params: &Map<String, Value>) -> Vec<String> {
		let set = |key: &str| params.get(key).is_some_and(|value| !value.is_null());
		let role = set("aws_role_name") || self.environment.contains("AWS_ROLE_NAME");
		LITELLM_AWS_AUTH_PARAMS
			.iter()
			.map(|(key, _)| *key)
			.filter(|key| {
				!set(key)
					&& match *key {
						"aws_role_name" => true,
						"aws_session_token" => set("aws_access_key_id") && set("aws_secret_access_key"),
						"aws_profile_name" => !role,
						"aws_session_name"
						| "aws_external_id"
						| "aws_sts_endpoint"
						| "aws_web_identity_token" => role,
						// agentgateway's default credential chain reads the standard key variables too, and
						// LiteLLM never reads AWS_SESSION_TAGS.
						_ => false,
					}
			})
			.map(str::to_ascii_uppercase)
			.chain(["AWS_BEARER_TOKEN_BEDROCK".to_string()])
			.filter(|key| self.environment.contains(key))
			.collect()
	}
}

/// Maps LiteLLM Bedrock credential parameters to the model's AWS `auth`. Returns `Err` when the
/// deployment signs with an identity agentgateway cannot represent, so it must not be emitted.
fn take_litellm_bedrock_auth(
	source: &mut Map<String, Value>,
	source_path: &str,
	bearer: bool,
	findings: &mut Vec<ImportFinding>,
) -> Result<Option<Value>, ()> {
	let mut report = |key: &str, status, message: &str| {
		findings.push(ImportFinding {
			source_path: format!("{source_path}.litellm_params.{key}"),
			status,
			message: message.to_string(),
		});
	};
	let values = LITELLM_AWS_AUTH_PARAMS
		.into_iter()
		.filter_map(|(key, target)| {
			// LiteLLM treats null as unset; it stays in `source` and is reported as unmapped.
			source.get(key).filter(|value| !value.is_null())?;
			let value = normalize_environment_references(source.remove(key)?);
			Some((key, (target, value)))
		})
		.collect::<IndexMap<_, _>>();
	if bearer {
		for key in values.keys() {
			report(
				key,
				ImportStatus::Manual,
				"LiteLLM authenticates with api_key and ignores this AWS parameter; it was not emitted",
			);
		}
		return Ok(None);
	}
	let has = |key: &str| values.contains_key(key);
	let role = has("aws_role_name");
	let session_token = has("aws_session_token");
	let static_keys = has("aws_access_key_id") && has("aws_secret_access_key");
	let any_static = LITELLM_AWS_AUTH_PARAMS[..3].iter().any(|(key, _)| has(key));
	let external_id = values
		.get("aws_external_id")
		.and_then(|(_, id)| id.as_str());
	// LiteLLM sends no tags for an empty list.
	let session_tags = values
		.get("aws_session_tags")
		.is_some_and(|(_, tags)| tags.as_array().is_none_or(|tags| !tags.is_empty()));
	let non_string = |(target, value): &(&str, Value)| !target.is_empty() && !value.is_string();
	let reason = if values.values().any(non_string) {
		Some("LiteLLM AWS credential parameters must be strings")
	} else if has("aws_profile_name") && !role {
		Some("agentgateway cannot select a named AWS profile for a model")
	} else if has("aws_web_identity_token") {
		Some("agentgateway cannot exchange a configured web identity token")
	} else if role && any_static {
		Some("agentgateway cannot assume a role from explicit AWS credentials")
	} else if role && session_tags {
		Some(
			"AWS session tags are not mapped automatically; add the role and its tags to assumeRole by hand",
		)
	} else if any_static && !static_keys {
		Some("LiteLLM AWS credentials are incomplete and may resolve from the process environment")
	} else if role && external_id.is_some_and(|id| id.starts_with('$')) {
		Some(
			"LiteLLM AWS external ID is an environment reference, which cannot be validated at import time",
		)
	} else if role
		&& external_id.is_some_and(|id| crate::http::auth::aws::validate_external_id(id).is_err())
	{
		Some("LiteLLM AWS external ID is not a value agentgateway accepts")
	} else {
		None
	};
	if let Some(reason) = reason {
		let message = format!("{reason}; the model was not emitted");
		for key in values.keys() {
			report(key, ImportStatus::Manual, &message);
		}
		return Err(());
	}

	let mut auth = Map::new();
	for (key, (target, value)) in values {
		if target.is_empty() || (!role && matches!(key, "aws_session_name" | "aws_external_id")) {
			let message = match key {
				"aws_profile_name" => {
					"LiteLLM ignores the AWS profile when a role is set; it was not emitted"
				},
				_ => {
					"agentgateway has no equivalent for this LiteLLM AWS parameter here; it was not emitted"
				},
			};
			report(key, ImportStatus::Manual, message);
			continue;
		}
		let (status, note) = match key {
			"aws_role_name" => (
				ImportStatus::Approximate,
				"; LiteLLM skips AssumeRole when it already runs as this role",
			),
			"aws_access_key_id" | "aws_secret_access_key" if !session_token => (
				ImportStatus::Approximate,
				"; LiteLLM also sends AWS_SESSION_TOKEN from its environment when it is set",
			),
			_ => (ImportStatus::Exact, ""),
		};
		report(
			key,
			status,
			&format!("Mapped to AWS backend auth {target}{note}"),
		);
		auth.insert(target.to_string(), value);
	}
	if role {
		auth = Map::from_iter([("assumeRole".to_string(), Value::Object(auth))]);
	}
	Ok((!auth.is_empty()).then(|| json!({"aws": auth})))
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

/// Writes `$` as `$$`, which agentgateway's configuration expansion turns back into `$`.
fn escape_dollars(value: Value) -> Value {
	match value {
		Value::String(value) => json!(value.replace('$', "$$")),
		Value::Array(values) => Value::Array(values.into_iter().map(escape_dollars).collect()),
		value => value,
	}
}

fn normalize_environment_references(value: Value) -> Value {
	match value {
		Value::String(value) => match value.strip_prefix("os.environ/") {
			Some(environment) => json!(format!("${environment}")),
			None => json!(value),
		},
		// LiteLLM resolves references in mappings that are items of a list, but not in other items.
		Value::Array(values) => Value::Array(
			values
				.into_iter()
				.map(|value| match value {
					Value::Object(_) => normalize_environment_references(value),
					value => value,
				})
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

/// The LiteLLM secret manager that serves `os.environ/` references ahead of the process environment.
struct LiteLlmSecretManager {
	system: String,
	hosted_keys: Option<Vec<String>>,
	/// LiteLLM reads from the manager only if this `os.environ/` access mode is not write_only.
	access_mode_reference: Option<String>,
}

fn litellm_secret_manager(general_settings: &Map<String, Value>) -> Option<LiteLlmSecretManager> {
	// LiteLLM resolves the references in this file before it initializes a manager that only the
	// deprecated use_azure_key_vault or use_google_kms flag selects.
	let Some(Value::String(system)) = general_settings.get("key_management_system") else {
		return None;
	};
	let settings = general_settings.get("key_management_settings");
	let setting = |key: &str| settings.and_then(|settings| settings.get(key));
	let access_mode = setting("access_mode").and_then(Value::as_str);
	if access_mode == Some("write_only") {
		return None;
	}
	// LiteLLM picks the Azure Key Vault and Google KMS handlers by client type, so hosted_keys does
	// not limit them. A manager named by an environment variable can be either.
	let hosted_keys = setting("hosted_keys")
		.and_then(Value::as_array)
		.filter(|_| !matches!(system.as_str(), "azure_key_vault" | "google_kms"))
		.filter(|_| !system.starts_with("os.environ/"))
		.map(|keys| {
			keys
				.iter()
				.filter_map(Value::as_str)
				.map(str::to_string)
				.collect()
		});
	Some(LiteLlmSecretManager {
		system: system.clone(),
		hosted_keys,
		access_mode_reference: access_mode
			.filter(|mode| mode.starts_with("os.environ/"))
			.map(str::to_string),
	})
}

/// Reports `os.environ/` references that a `$NAME` environment reference does not reproduce, and
/// removes those agentgateway cannot reference, returning the removed keys. Secret values are never
/// resolved.
fn review_litellm_secret_references(
	values: &mut Map<String, Value>,
	prefix: &str,
	secret_manager: Option<&LiteLlmSecretManager>,
	findings: &mut Vec<ImportFinding>,
) -> Vec<String> {
	let mut removed = Vec::new();
	values.retain(|key, value| {
		let source_path = format!("{prefix}.{key}");
		let reference = match value {
			Value::Object(nested) => {
				review_litellm_secret_references(nested, &source_path, secret_manager, findings);
				return true;
			},
			// LiteLLM resolves references in mappings that are items of a list, not in other items.
			Value::Array(items) => {
				for (index, item) in items.iter_mut().enumerate() {
					if let Value::Object(nested) = item {
						let source_path = format!("{source_path}[{index}]");
						review_litellm_secret_references(nested, &source_path, secret_manager, findings);
					}
				}
				return true;
			},
			// A credential name or model reference is reported where its model is imported.
			Value::String(reference) if key != "litellm_credential_name" && key != "model" => reference,
			_ => return true,
		};
		let Some(name) = reference.strip_prefix("os.environ/") else {
			return true;
		};
		// The names shellexpand expands when agentgateway loads its config.
		let is_variable =
			|name: &str| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
		// LiteLLM reads oidc/env/NAME from the process environment without asking a secret manager.
		if let Some(variable) = name.strip_prefix("oidc/env/")
			&& is_variable(variable)
		{
			*reference = format!("os.environ/{variable}");
			return true;
		}
		let secret_manager = secret_manager.filter(|secret_manager| {
			secret_manager
				.hosted_keys
				.as_ref()
				.is_none_or(|keys| keys.iter().any(|key| key == name))
		});
		let emitted = is_variable(name);
		let condition = secret_manager
			.and_then(|secret_manager| secret_manager.access_mode_reference.as_ref())
			.map(|access_mode| format!(" unless access_mode {access_mode:?} resolves to write_only"))
			.unwrap_or_default();
		let message = match secret_manager {
			_ if name.starts_with("oidc/") => format!(
				"LiteLLM OIDC token reference {name:?} has no agentgateway equivalent and was not emitted"
			),
			None if emitted => return true,
			None => format!(
				"LiteLLM secret reference {name:?} is not an environment variable name agentgateway can reference and was not emitted"
			),
			Some(secret_manager) if !emitted => format!(
				"LiteLLM secret reference {name:?} is not an environment variable name agentgateway can reference and was not emitted; LiteLLM looks it up with secret manager {:?}{condition}",
				secret_manager.system
			),
			Some(secret_manager) if secret_manager.system.starts_with("os.environ/") => format!(
				"LiteLLM resolves {name:?} with the secret manager that {:?} names{condition}, which can read it from a vault or decrypt its environment value; where this field is emitted, agentgateway uses ${name} from its process environment as written",
				secret_manager.system
			),
			Some(secret_manager)
				if matches!(secret_manager.system.as_str(), "google_kms" | "aws_kms") =>
			{
				format!(
					"LiteLLM decrypts environment variable {name:?} with {:?}{condition}; where this field is emitted, agentgateway uses ${name} as written, so it would need the plaintext secret",
					secret_manager.system
				)
			},
			Some(secret_manager) => format!(
				"LiteLLM can read {name:?} from secret manager {:?}{condition} before the process environment; where this field is emitted, agentgateway resolves ${name} from its process environment only",
				secret_manager.system
			),
		};
		findings.push(ImportFinding {
			source_path,
			status: ImportStatus::Manual,
			message,
		});
		if !emitted {
			removed.push(key.clone());
		}
		emitted
	});
	removed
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
	fn keeps_models_separate_when_public_names_sanitize_alike() {
		assert_litellm_golden("name-collision");
	}

	#[test]
	fn keeps_internal_names_off_public_model_and_alias_names() {
		assert_litellm_golden("name-collision-reserved");
	}

	#[test]
	fn reports_litellm_model_modes_against_served_endpoints() {
		assert_litellm_golden("model-modes");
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
	fn reports_environment_model_reference_without_emitting_deployment() {
		// The importer must not resolve the reference from its own environment.
		let _env = crate::config::lock_env_for_tests();
		unsafe { std::env::set_var("CHAT_MODEL", "openai/gpt-4o") };
		assert_litellm_golden("environment-model");
		unsafe { std::env::remove_var("CHAT_MODEL") };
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
	fn imports_bedrock_static_and_assumed_role_credentials() {
		assert_litellm_golden("bedrock-credentials");
	}

	#[test]
	fn does_not_emit_bedrock_models_with_unrepresentable_credentials() {
		assert_litellm_golden("bedrock-unrepresentable-credentials");
	}

	#[test]
	fn does_not_emit_bedrock_models_with_environment_credential_fallbacks() {
		assert_litellm_golden("bedrock-environment-credentials");
	}

	#[test]
	fn imports_bedrock_models_that_ignore_environment_credential_fallbacks() {
		assert_litellm_golden("bedrock-environment-fallbacks");
	}

	#[test]
	fn does_not_emit_bedrock_keys_when_environment_selects_a_profile() {
		assert_litellm_golden("bedrock-environment-profile");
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
	fn maps_azure_endpoints_to_resource_parameters() {
		assert_litellm_golden("azure-endpoints");
	}

	#[test]
	fn maps_azure_authentication() {
		assert_litellm_golden("azure-auth");
	}

	#[test]
	fn sends_azure_api_keys_as_litellm_does_and_drops_unrepresentable_identities() {
		let input = fs::read_to_string(fixture_path("azure-auth")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		let model = |name: &str| {
			imported_models(&result)
				.iter()
				.find(|model| model["name"] == name)
		};
		let dated = model("key-dated").expect("key-dated emitted");
		assert_eq!(
			dated["auth"],
			json!({"key": {"value": "$AZURE_EAST_KEY", "location": {"header": {"name": "api-key"}}}})
		);
		assert!(dated["params"].get("apiKey").is_none());
		// LiteLLM does not forward the caller's Authorization header.
		assert_eq!(dated["requestHeaders"]["remove"], json!(["authorization"]));
		let providers = result.config["llm"]["providers"]
			.as_array()
			.expect("generated providers");
		assert_eq!(
			providers[0]["defaults"]["requestHeaders"]["remove"],
			json!(["authorization"])
		);
		let kept = model("key-dated-authorization").expect("key-dated-authorization emitted");
		assert!(kept["requestHeaders"].get("remove").is_none());
		// Nor the caller's api-key header next to a bearer token.
		for name in ["key-v1", "sp-dated"] {
			let bearer = model(name).unwrap_or_else(|| panic!("{name} emitted"));
			assert_eq!(
				bearer["requestHeaders"]["remove"],
				json!(["api-key"]),
				"{name}"
			);
		}
		assert_eq!(
			model("key-v1").expect("key-v1 emitted")["params"]["apiKey"],
			"$AZURE_EAST_KEY"
		);
		assert_eq!(
			model("sp-dated").expect("sp-dated emitted")["auth"]["azure"]["explicitConfig"]["clientSecret"],
			json!({
				"tenant_id": "11111111-1111-1111-1111-111111111111",
				"client_id": "sp-dated-client",
				"client_secret": "$AZURE_CLIENT_SECRET",
			})
		);
		for name in [
			"sp-partial",
			"oidc-dated",
			"userpass-dated",
			"non-string",
			"sp-missing-base",
			"token-credential-missing-base",
			"partial-credential",
			"token-key-dated",
			"sp-token-dated",
			"token-credential-key",
			"partial-token-v1",
			"key-password-dated",
		] {
			assert!(model(name).is_none(), "{name} must not be emitted");
		}
		assert_eq!(
			model("key-password-v1").expect("key-password-v1 emitted")["params"]["apiKey"],
			"$AZURE_EAST_KEY"
		);
		// LiteLLM calls its default dated API version, agentgateway the v1 API.
		assert_eq!(
			find_status(&result, "model_list[37].litellm_params.api_key"),
			ImportStatus::Manual
		);
		assert_eq!(
			find_status(
				&result,
				"model_list[26].litellm_params.litellm_credential_name"
			),
			ImportStatus::Manual
		);
		// A service principal in LiteLLM's environment replaces a static token.
		assert_eq!(
			find_status(&result, "model_list[5].litellm_params.azure_ad_token"),
			ImportStatus::Approximate
		);
		// LiteLLM reads a null or empty value as unset.
		let null_key = model("null-key-sp").expect("null-key-sp emitted");
		assert!(null_key["params"].get("apiKey").is_none());
		assert_eq!(
			null_key["auth"]["azure"]["explicitConfig"]["clientSecret"]["client_id"],
			"null-key-client"
		);
		assert_eq!(
			model("empty-key-token-v1").expect("empty-key-token-v1 emitted")["auth"],
			json!({"key": {"value": "$AZURE_AD_TOKEN"}})
		);
		assert_eq!(
			model("null-key-credential").expect("null-key-credential emitted")["provider"],
			json!({"reference": "imported/litellm/azure-key"})
		);
		for name in ["sp-null-scope", "sp-empty-scope-foundry"] {
			let unset_scope = model(name).unwrap_or_else(|| panic!("{name} emitted"));
			assert!(
				unset_scope["auth"]["azure"].get("scopes").is_none(),
				"{name}"
			);
		}
		// LiteLLM fills what a model leaves unset from its credential.
		for (name, client_id) in [
			("sp-credential", "credential-client"),
			("sp-credential-client", "model-client"),
			("partial-credential-secret", "partial-client"),
		] {
			assert_eq!(
				model(name).expect(name)["auth"]["azure"]["explicitConfig"]["clientSecret"]["client_id"],
				client_id
			);
		}
		assert_eq!(
			model("token-credential").expect("token-credential emitted")["auth"],
			json!({"key": {"value": "$AZURE_AD_TOKEN"}})
		);
		assert_eq!(
			model("sp-credential-key").expect("sp-credential-key emitted")["auth"]["key"]["value"],
			"$AZURE_WEST_KEY"
		);
	}

	#[test]
	fn drops_azure_models_litellm_serves_with_its_default_credential() {
		assert_litellm_golden("azure-auth-refresh");
		let input = fs::read_to_string(fixture_path("azure-auth-refresh")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		let emitted = imported_models(&result)
			.iter()
			.map(|model| model["name"].as_str().expect("name"))
			.collect::<Vec<_>>();
		assert_eq!(
			emitted,
			["key-v1", "sp-dated", "token-key-v1", "none-dated"]
		);
	}

	#[test]
	fn drops_azure_entra_models_litellm_serves_with_an_environment_key() {
		assert_litellm_golden("azure-auth-environment-key");
		let input = fs::read_to_string(fixture_path("azure-auth-environment-key")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		let emitted = imported_models(&result)
			.iter()
			.map(|model| model["name"].as_str().expect("name"))
			.collect::<Vec<_>>();
		assert_eq!(emitted, ["key-dated"]);
	}

	#[tokio::test]
	async fn imported_azure_models_pass_native_normalization() {
		for name in ["azure-endpoints", "azure-auth", "azure-auth-refresh"] {
			let input = fs::read_to_string(fixture_path(name)).expect("fixture");
			let result = import_config("litellm", &input).expect("import");
			crate::types::local::NormalizedLocalConfig::from_expanded(
				&crate::config::parse_config("{}".to_string(), None).expect("config"),
				&crate::resource_manager::ResourceFetcher::files_only(),
				crate::types::agent::ListenerTarget {
					gateway_name: "name".into(),
					gateway_namespace: "ns".into(),
					listener_name: None,
					port: None,
				},
				crate::yaml::to_string(&result.config).expect("yaml"),
			)
			.await
			.unwrap_or_else(|error| panic!("generated {name} models must load: {error}"));
		}
	}

	#[test]
	fn emits_only_azure_endpoints_litellm_reaches_the_same_way() {
		let input = fs::read_to_string(fixture_path("azure-endpoints")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		let model = |name: &str| {
			imported_models(&result)
				.iter()
				.find(|model| model["name"] == name)
				.cloned()
				.unwrap_or_default()
		};
		for name in [
			"shared-foundry-agent",
			"agent-first",
			"user-info",
			"fragment",
			"cloudflare",
			"azure_ai/*",
			"shared-missing",
		] {
			assert!(model(name).is_null(), "{name} must not be emitted");
		}
		for name in [
			"shared-foundry",
			"chat-second",
			"custom-host-v1",
			"mixed-foundry",
			"mixed-azure",
			"reversed-azure",
			"reversed-foundry",
		] {
			assert!(model(name).is_object(), "{name} must be emitted");
		}
		for (name, base_url) in [
			("none-version", None),
			("none-upper", None),
			("custom-v1-path", Some("https://azure.gateway.example")),
			(
				"custom-prefix-v1-path",
				Some("https://azure.gateway.example/prefix"),
			),
		] {
			let params = &model(name)["params"];
			assert_eq!(params["azureApiVersion"], "v1", "{name}");
			assert_eq!(params["baseUrl"].as_str(), base_url, "{name}");
		}
		assert_eq!(
			model("shadowed-api-base")["provider"],
			model("shared-base-url")["provider"],
			"LiteLLM sends shadowed-api-base to the credential's base_url"
		);
		let providers = result.config["llm"]["providers"]
			.as_array()
			.expect("generated providers");
		assert!(
			providers
				.iter()
				.all(|provider| provider["params"].get("azureResourceName").is_some()),
			"a provider was left behind by a model that was not emitted"
		);
		for source_path in [
			"model_list[23].litellm_params.base_url",
			"credential_list[4].credential_values.base_url",
		] {
			assert_eq!(find_status(&result, source_path), ImportStatus::Exact);
		}
	}

	#[test]
	fn reports_azure_api_keys_with_environment_versions_as_approximate() {
		let input = fs::read_to_string(fixture_path("environment-references")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		for source_path in [
			"model_list[0].litellm_params.api_key",
			"credential_list[0].credential_values.api_key",
		] {
			assert_eq!(find_status(&result, source_path), ImportStatus::Approximate);
		}
		for source_path in [
			"model_list[3].litellm_params.api_key",
			"model_list[4].litellm_params.api_key",
		] {
			assert!(
				result.findings.iter().all(
					|finding| finding.source_path != source_path || finding.message == LITELLM_MAPPED_PARAM
				),
				"LiteLLM sends {source_path} as a bearer token"
			);
		}
	}

	#[test]
	fn reports_azure_api_version_environment_references_as_manual() {
		let input = fs::read_to_string(fixture_path("environment-references")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		for source_path in [
			"model_list[0].litellm_params.api_version",
			"model_list[1].litellm_params.api_version",
			"credential_list[1].credential_values.api_version",
		] {
			assert_eq!(find_status(&result, source_path), ImportStatus::Manual);
		}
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
	fn imports_litellm_deployment_ids_and_reports_access_groups() {
		assert_litellm_golden("model-info");
	}

	#[test]
	fn skips_litellm_deployments_inactive_for_the_configured_environment() {
		assert_litellm_golden("model-info-environments");
	}

	#[test]
	fn imports_litellm_supported_environments_without_a_fixed_environment() {
		assert_litellm_golden("model-info-environments-unpinned");
	}

	#[test]
	fn keeps_litellm_deployment_ids_shared_only_with_inactive_deployments() {
		assert_litellm_golden("model-info-environments-shared-id");
	}

	#[test]
	fn supported_environments_follow_only_a_fixed_litellm_environment() {
		for (environment_variables, status, models) in [
			("", ImportStatus::Manual, 2),
			(
				"environment_variables: { LITELLM_ENVIRONMENT: prod }",
				ImportStatus::Exact,
				1,
			),
			(
				"environment_variables: { LITELLM_ENVIRONMENT: true }",
				ImportStatus::Exact,
				1,
			),
			(
				"include: [other.yaml]\nenvironment_variables: { LITELLM_ENVIRONMENT: staging }",
				ImportStatus::Manual,
				2,
			),
			(
				"general_settings: { key_management_system: aws_secret_manager }\nenvironment_variables: { LITELLM_ENVIRONMENT: staging }",
				ImportStatus::Manual,
				2,
			),
			(
				"general_settings: { key_management_system: custom, key_management_settings: { access_mode: write_only } }\nenvironment_variables: { LITELLM_ENVIRONMENT: staging }",
				ImportStatus::Exact,
				1,
			),
			(
				"general_settings: { key_management_system: custom, key_management_settings: { hosted_keys: [OTHER] } }\nenvironment_variables: { LITELLM_ENVIRONMENT: staging }",
				ImportStatus::Exact,
				1,
			),
			(
				"general_settings: { key_management_system: azure_key_vault, key_management_settings: { hosted_keys: [OTHER] } }\nenvironment_variables: { LITELLM_ENVIRONMENT: staging }",
				ImportStatus::Manual,
				2,
			),
		] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: gated
  litellm_params:
    model: openai/gpt-4o
  model_info:
    supported_environments: [production]
- model_name: open
  litellm_params:
    model: openai/gpt-4o-mini
{environment_variables}
"#
				),
			)
			.expect("import litellm config");

			assert_eq!(
				find_status(&result, "model_list[0].model_info.supported_environments"),
				status
			);
			assert_eq!(imported_models(&result).len(), models);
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
	fn reports_secret_manager_references_without_resolving_them() {
		assert_litellm_golden("secret-manager-references");
	}

	#[test]
	fn limits_secret_manager_findings_to_hosted_keys() {
		assert_litellm_golden("secret-manager-hosted-keys");
	}

	#[test]
	fn keeps_environment_references_for_write_only_secret_manager() {
		assert_litellm_golden("secret-manager-write-only");
	}

	#[test]
	fn reports_secret_manager_references_in_mappings_nested_in_lists() {
		assert_litellm_golden("secret-manager-list-mappings");
	}

	#[test]
	fn keeps_environment_references_for_deprecated_secret_manager_flags() {
		assert_litellm_golden("secret-manager-legacy-flags");
	}

	#[test]
	fn omits_secret_references_that_are_not_environment_variable_names() {
		assert_litellm_golden("secret-manager-unreferenceable-names");
	}

	#[test]
	fn reports_kms_references_outside_hosted_keys() {
		assert_litellm_golden("secret-manager-hosted-keys-kms");
	}

	#[test]
	fn reports_references_for_environment_selected_secret_manager() {
		assert_litellm_golden("secret-manager-environment-selected");
	}

	#[test]
	fn maps_oidc_environment_references_and_omits_other_oidc_references() {
		assert_litellm_golden("secret-manager-oidc-references");
	}

	#[test]
	fn reports_litellm_observability_settings_with_migration_guidance() {
		assert_litellm_golden("observability-settings");
	}

	#[test]
	fn reports_each_litellm_callback_by_integration() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
litellm_settings:
  callbacks: [otel, prometheus, custom_callbacks.handler, 7]
  success_callback: langfuse
  failure_callback: []
"#,
		)
		.unwrap();
		for (source_path, status, guidance) in [
			(
				"litellm_settings.callbacks[0]",
				ImportStatus::Manual,
				"frontendPolicies.tracing",
			),
			(
				"litellm_settings.callbacks[1]",
				ImportStatus::Manual,
				"/metrics",
			),
			(
				"litellm_settings.callbacks[2]",
				ImportStatus::Unsupported,
				"does not run LiteLLM callbacks",
			),
			(
				"litellm_settings.callbacks[3]",
				ImportStatus::Manual,
				"callback name",
			),
			(
				"litellm_settings.success_callback",
				ImportStatus::Manual,
				"list of callback names",
			),
			(
				"litellm_settings.failure_callback",
				ImportStatus::Exact,
				"no callbacks configured",
			),
		] {
			assert_eq!(find_status(&result, source_path), status, "{source_path}");
			assert!(
				result
					.findings
					.iter()
					.any(|finding| finding.source_path == source_path && finding.message.contains(guidance)),
				"{source_path} does not mention {guidance:?}"
			);
		}
	}

	#[test]
	fn reports_a_string_litellm_callbacks_value_as_a_custom_callback() {
		let result = import_config(
			"litellm",
			"model_list:\n- model_name: chat\n  litellm_params:\n    model: openai/gpt-4o\nlitellm_settings:\n  callbacks: custom_callbacks.handler\n",
		)
		.unwrap();
		assert_eq!(
			find_status(&result, "litellm_settings.callbacks"),
			ImportStatus::Unsupported
		);
	}

	#[test]
	fn reports_litellm_per_callback_message_logging_as_content_guidance() {
		let result = import_config(
			"litellm",
			"model_list:\n- model_name: chat\n  litellm_params:\n    model: openai/gpt-4o\nlitellm_settings:\n  callback_settings:\n    otel:\n      message_logging: false\ncallback_settings:\n  otel:\n    message_logging: false\n    service_name: litellm\n",
		)
		.unwrap();
		for (source_path, guidance) in [
			(
				"callback_settings.otel.message_logging",
				"To keep content out",
			),
			(
				"litellm_settings.callback_settings.otel.message_logging",
				"To keep content out",
			),
			(
				"callback_settings.otel.service_name",
				"per-callback settings",
			),
		] {
			assert_eq!(
				find_status(&result, source_path),
				ImportStatus::Manual,
				"{source_path}"
			);
			assert!(
				result
					.findings
					.iter()
					.any(|finding| finding.source_path == source_path && finding.message.contains(guidance)),
				"{source_path} does not mention {guidance:?}"
			);
		}
	}

	#[test]
	fn omits_models_whose_credential_names_are_secret_references() {
		assert_litellm_golden("secret-manager-credential-names");
	}

	#[test]
	fn omits_models_whose_endpoint_reference_was_not_emitted() {
		assert_litellm_golden("secret-manager-endpoint-references");
	}

	#[test]
	fn omits_models_whose_effective_credential_values_were_not_emitted() {
		assert_litellm_golden("secret-manager-effective-values");
	}

	#[test]
	fn keeps_unicode_environment_variable_names() {
		assert_litellm_golden("secret-manager-unicode-names");
	}

	#[test]
	fn reports_secret_manager_findings_as_conditional_on_access_mode_reference() {
		assert_litellm_golden("secret-manager-access-mode-reference");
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
	fn reports_model_without_provider_prefix_instead_of_assuming_openai() {
		assert_litellm_golden("bare-model-id");
	}

	#[test]
	fn omits_wildcard_that_would_serve_model_without_provider_prefix() {
		assert_litellm_golden("bare-model-id-wildcard");
	}

	#[test]
	fn checks_wildcards_against_deployments_litellm_loads() {
		assert_litellm_golden("bare-model-id-wildcard-environments");
	}

	#[test]
	fn reports_invalid_max_fallbacks() {
		assert_litellm_golden("default-fallbacks-max-invalid");
	}

	#[test]
	fn classifies_litellm_operational_settings() {
		assert_litellm_golden("operational-settings");
	}

	#[test]
	fn reports_litellm_prompt_templates_and_tokenizers_without_emitting_them() {
		assert_litellm_golden("prompt-templates");
	}

	#[test]
	fn classifies_every_litellm_operational_setting_in_its_own_section() {
		let general = [
			"database_connection_pool_limit",
			"database_connection_timeout",
			"database_connection_pool_timeout",
			"database_connect_timeout",
			"database_socket_timeout",
			"database_max_idle_connection_lifetime",
			"database_extra_connection_params",
			"database_disable_prepared_statements",
			"max_in_flight_requests_per_worker",
			"max_queued_requests_per_worker",
			"admission_queue_timeout_seconds",
			"ui_access_mode",
			"store_model_in_db",
			"supported_db_objects",
			"proxy_config_reload_interval_seconds",
		];
		let environment = [
			"HOST",
			"PORT",
			"SSL_KEYFILE_PATH",
			"SSL_CERTFILE_PATH",
			"NUM_WORKERS",
			"KEEPALIVE_TIMEOUT",
			"LIMIT_CONCURRENCY",
			"MAX_REQUEST_HEADER_SIZE",
			"MAX_REQUESTS_BEFORE_RESTART",
			"MAX_REQUESTS_BEFORE_RESTART_JITTER",
			"TIMEOUT_WORKER_HEALTHCHECK",
		];
		for setting in general {
			assert!(litellm_operational_guidance("general_settings", setting).is_some());
			assert!(litellm_operational_guidance("environment_variables", setting).is_none());
		}
		for setting in environment {
			assert!(litellm_operational_guidance("environment_variables", setting).is_some());
			assert!(litellm_operational_guidance("general_settings", setting).is_none());
		}
	}

	#[test]
	fn reports_every_field_of_imported_and_rejected_deployments() {
		assert_litellm_golden("deployment-fields");
	}

	#[test]
	fn reports_settings_when_model_list_is_empty() {
		assert_litellm_golden("empty-model-list");
	}

	#[test]
	fn disables_explicit_fallbacks_when_max_fallbacks_is_zero_without_defaults() {
		assert_litellm_golden("max-fallbacks-zero-without-defaults");
	}

	#[test]
	fn reports_vertex_and_bedrock_models_missing_required_params() {
		assert_litellm_golden("required-provider-params");
	}

	#[tokio::test]
	async fn imported_vertex_and_bedrock_models_pass_native_normalization() {
		let input = fs::read_to_string(fixture_path("required-provider-params")).expect("fixture");
		let result = import_config("litellm", &input).expect("import");
		let yaml = crate::yaml::to_string(&result.config).expect("yaml");
		crate::types::local::NormalizedLocalConfig::from(
			&crate::config::parse_config("{}".to_string(), None).expect("config"),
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
		.expect("generated Vertex and Bedrock models must load");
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
	fn imports_unauthenticated_openai_compatible_endpoints() {
		assert_litellm_golden("openai-unauthenticated");
	}

	#[test]
	fn does_not_assume_environment_key_when_litellm_sets_a_global_openai_key() {
		assert_litellm_golden("openai-global-key");
	}

	#[test]
	fn resolves_missing_openai_api_key_from_environment() {
		for api_key in ["", "    api_key: \"\"\n", "    api_key: null\n"] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: local
  litellm_params:
    model: openai/local
    api_base: http://127.0.0.1:8000/v1
{api_key}"#
				),
			)
			.expect("import litellm config");

			assert_eq!(
				imported_models(&result)[0]["params"]["apiKey"],
				json!("$OPENAI_API_KEY"),
				"api_key {api_key:?}"
			);
			assert_eq!(
				find_status(&result, "model_list[0].litellm_params.api_key"),
				ImportStatus::Approximate
			);
		}
	}

	#[test]
	fn ignored_openai_api_version_does_not_override_credential() {
		let result = import_config(
			"litellm",
			r#"
credential_list:
- credential_name: shared
  credential_values:
    api_key: os.environ/OPENAI_API_KEY
    api_base: http://127.0.0.1:8000/v1
model_list:
- model_name: local
  litellm_params:
    model: openai/local
    litellm_credential_name: shared
    api_version: "2024-02-01"
"#,
		)
		.expect("import litellm config");

		assert_eq!(
			imported_models(&result)[0]["provider"]["reference"],
			json!("imported/litellm/shared")
		);
		assert_eq!(
			find_status(
				&result,
				"model_list[0].litellm_params.litellm_credential_name"
			),
			ImportStatus::Exact
		);
		assert_eq!(
			find_status(&result, "model_list[0].litellm_params.api_version"),
			ImportStatus::Exact
		);
	}

	#[test]
	fn does_not_assume_environment_key_when_litellm_sets_a_router_default_key() {
		assert_litellm_golden("openai-router-default-key");
	}

	#[test]
	fn omits_deployments_that_inherit_the_global_litellm_api_base() {
		assert_litellm_golden("openai-global-api-base");
	}

	#[test]
	fn removes_client_authorization_when_no_upstream_key_is_emitted() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
- model_name: local
  litellm_params:
    model: ollama/llama3
    api_base: http://127.0.0.1:11434
- model_name: local-with-key
  litellm_params:
    model: ollama/llama3
    api_base: http://127.0.0.1:11434
    api_key: os.environ/OLLAMA_API_KEY
litellm_settings:
  api_key: os.environ/SHARED_KEY
"#,
		)
		.expect("import litellm config");

		let models = imported_models(&result);
		for (index, status) in [(0, ImportStatus::Manual), (1, ImportStatus::Approximate)] {
			assert_eq!(models[index]["params"].get("apiKey"), None);
			assert_eq!(
				models[index]["requestHeaders"]["remove"],
				json!(["authorization"])
			);
			assert_eq!(
				find_status(
					&result,
					&format!("model_list[{index}].litellm_params.api_key")
				),
				status
			);
		}
		assert_eq!(models[2].get("requestHeaders"), None);
	}

	#[test]
	fn does_not_emit_a_deployment_that_inherits_litellm_settings_api_base() {
		let result = import_config(
			"litellm",
			r#"
credential_list:
- credential_name: keyed
  credential_values:
    api_key: os.environ/VLLM_API_KEY
    api_base: http://127.0.0.1:8000/v1
model_list:
- model_name: inherited
  litellm_params:
    model: openai/local
- model_name: own
  litellm_params:
    model: openai/local
    api_base: http://127.0.0.1:8000/v1
    api_key: os.environ/VLLM_API_KEY
- model_name: empty-over-credential
  litellm_params:
    model: openai/local
    litellm_credential_name: keyed
    api_base: ""
litellm_settings:
  api_base: http://127.0.0.1:9000/v1
"#,
		)
		.expect("import litellm config");

		let models = imported_models(&result);
		assert_eq!(models.len(), 1);
		assert_eq!(models[0]["name"], json!("own"));
		assert_eq!(
			find_status(&result, "model_list[0].litellm_params.api_base"),
			ImportStatus::Manual
		);
		assert_eq!(
			find_status(&result, "model_list[2].litellm_params.api_base"),
			ImportStatus::Manual
		);
		assert!(
			result
				.findings
				.iter()
				.all(|finding| finding.source_path != "model_list[0]")
		);
	}

	#[test]
	fn follows_litellm_endpoint_resolution_for_openai_compatible_deployments() {
		let result = import_config(
			"litellm",
			r#"
credential_list:
- credential_name: keyed
  credential_values:
    api_key: os.environ/VLLM_API_KEY
    api_base: http://127.0.0.1:8000/v1
model_list:
- model_name: null-key
  litellm_params:
    model: openai/local
    litellm_credential_name: keyed
    api_key: null
- model_name: generate
  litellm_params:
    model: ollama/llama3
    api_base: http://127.0.0.1:11434/team/api/generate
- model_name: empty-base
  litellm_params:
    model: ollama/llama3
    api_base: ""
- model_name: router
  litellm_params:
    model: openrouter/auto
    custom_llm_provider: openrouter
    api_key: os.environ/OPENROUTER_API_KEY
- model_name: identity
  litellm_params:
    model: openai/gpt-4o
    openai_identity_provider_id: idp_123
    openai_service_account_id: sa_123
    openai_identity_token_file: /var/run/secrets/openai/token
- model_name: router-nested
  litellm_params:
    model: openrouter/anthropic/claude-3.5-sonnet
    custom_llm_provider: openrouter
    api_key: os.environ/OPENROUTER_API_KEY
- model_name: generate-under-v1
  litellm_params:
    model: ollama/llama3
    api_base: http://127.0.0.1:11434/v1/api/generate
"#,
		)
		.expect("import litellm config");

		let models = imported_models(&result);
		assert_eq!(
			models[0]["provider"]["reference"],
			json!("imported/litellm/keyed")
		);
		assert_eq!(
			models[1]["params"]["baseUrl"],
			json!("http://127.0.0.1:11434/team/v1")
		);
		assert_eq!(models[2]["params"].get("baseUrl"), None);
		assert_eq!(
			find_status(&result, "model_list[2].litellm_params.api_base"),
			ImportStatus::Manual
		);
		assert_eq!(models[3]["params"]["model"], json!("openrouter/auto"));
		assert_eq!(models[4]["params"].get("apiKey"), None);
		assert_eq!(
			find_status(&result, "model_list[4].litellm_params.api_key"),
			ImportStatus::Manual
		);
		assert_eq!(
			models[5]["params"]["model"],
			json!("anthropic/claude-3.5-sonnet")
		);
		assert_eq!(
			models[6]["params"]["baseUrl"],
			json!("http://127.0.0.1:11434/v1")
		);
	}

	#[test]
	fn does_not_emit_deployments_whose_key_litellm_replaces_with_the_router_default() {
		let result = import_config(
			"litellm",
			r#"
credential_list:
- credential_name: keyed
  credential_values:
    api_key: os.environ/VLLM_API_KEY
    api_base: http://127.0.0.1:8000/v1
model_list:
- model_name: own-key
  litellm_params:
    model: openai/local
    api_base: http://127.0.0.1:8000/v1
    api_key: os.environ/VLLM_API_KEY
- model_name: credential-key
  litellm_params:
    model: openai/local
    litellm_credential_name: keyed
- model_name: claude
  litellm_params:
    model: anthropic/claude-sonnet-4-5
    api_key: os.environ/ANTHROPIC_API_KEY
- model_name: no-key
  litellm_params:
    model: openai/gpt-4o
router_settings:
  default_litellm_params:
    api_key: os.environ/ROUTER_DEFAULT_KEY
"#,
		)
		.expect("import litellm config");

		let models = imported_models(&result);
		assert_eq!(models.len(), 1);
		assert_eq!(models[0]["name"], json!("no-key"));
		for index in 0..3 {
			assert_eq!(
				find_status(
					&result,
					&format!("model_list[{index}].litellm_params.api_key")
				),
				ImportStatus::Manual
			);
		}
	}

	#[test]
	fn does_not_emit_openai_deployments_that_inherit_an_environment_variables_base() {
		for variable in ["OPENAI_BASE_URL", "OPENAI_API_BASE"] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: inherited
  litellm_params:
    model: openai/local
    api_key: os.environ/VLLM_API_KEY
- model_name: own
  litellm_params:
    model: openai/local
    api_base: http://127.0.0.1:8000/v1
    api_key: os.environ/VLLM_API_KEY
environment_variables:
  {variable}: http://127.0.0.1:9000/v1
"#
				),
			)
			.expect("import litellm config");

			let models = imported_models(&result);
			assert_eq!(models.len(), 1, "{variable}");
			assert_eq!(models[0]["name"], json!("own"));
			assert_eq!(
				find_status(&result, "model_list[0].litellm_params.api_base"),
				ImportStatus::Manual
			);
		}
	}

	#[test]
	fn does_not_assume_environment_key_when_litellm_sets_workload_identity_variables() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: identity
  litellm_params:
    model: openai/gpt-4o
environment_variables:
  OPENAI_IDENTITY_PROVIDER_ID: idp_123
  OPENAI_SERVICE_ACCOUNT_ID: sa_123
  OPENAI_IDENTITY_TOKEN_FILE: /var/run/secrets/openai/token
"#,
		)
		.expect("import litellm config");

		let models = imported_models(&result);
		assert_eq!(models[0]["params"].get("apiKey"), None);
		assert_eq!(
			models[0]["requestHeaders"]["remove"],
			json!(["authorization"])
		);
		assert_eq!(
			find_status(&result, "model_list[0].litellm_params.api_key"),
			ImportStatus::Manual
		);
	}

	#[test]
	fn reports_litellm_request_defaults() {
		assert_litellm_golden("request-defaults");
	}

	#[test]
	fn applies_litellm_router_default_params_ahead_of_deployment_values() {
		assert_litellm_golden("router-default-params");
	}

	#[test]
	fn treats_empty_litellm_router_default_params_as_no_op() {
		assert_litellm_golden("router-default-params-empty");

		for (value, status) in [
			("null", ImportStatus::Exact),
			("abc", ImportStatus::Manual),
			("[]", ImportStatus::Manual),
		] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
    temperature: 0.2
router_settings:
  default_litellm_params: {value}
"#
				),
			)
			.expect("import litellm config");

			assert_eq!(
				imported_models(&result)[0]["defaults"],
				json!({"temperature": 0.2})
			);
			assert_eq!(
				find_status(&result, "router_settings.default_litellm_params"),
				status,
				"{value}"
			);
		}
	}

	#[test]
	fn withholds_request_defaults_agentgateway_would_reject() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
    temperature: 0.2
    max_tokens: "50"
    stop: [END]
router_settings:
  default_litellm_params:
    temperature: 0.4
"#,
		)
		.expect("import litellm config");

		assert_eq!(
			imported_models(&result)[0]["defaults"],
			json!({"temperature": 0.4, "stop": ["END"]})
		);
		for (source_path, status) in [
			(
				"model_list[0].litellm_params.temperature",
				ImportStatus::Manual,
			),
			(
				"model_list[0].litellm_params.max_tokens",
				ImportStatus::Manual,
			),
			(
				"model_list[0].litellm_params.stop",
				ImportStatus::Approximate,
			),
			(
				"router_settings.default_litellm_params.temperature",
				ImportStatus::Exact,
			),
		] {
			assert_eq!(find_status(&result, source_path), status, "{source_path}");
		}
	}

	#[test]
	fn keeps_dollar_signs_in_litellm_stop_defaults() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
    api_key: sk-test
    stop: ["$", "a$$b", "$HOME"]
- model_name: scalar
  litellm_params:
    model: openai/gpt-4o
    api_key: sk-test
    stop: "$HOME"
"#,
		)
		.expect("import litellm config");
		let yaml = crate::yaml::to_string(&result.config).expect("serialize config");
		let config: Value =
			crate::yaml::from_str(&crate::types::local::expand_env(&yaml).expect("expand config"))
				.expect("parse config");

		assert_eq!(
			config["llm"]["models"][0]["defaults"]["stop"],
			json!(["$", "a$$b", "$HOME"])
		);
		assert_eq!(config["llm"]["models"][1]["defaults"]["stop"], "$HOME");
	}

	#[test]
	fn applies_litellm_router_drop_list_ahead_of_deployment_lists() {
		assert_litellm_golden("router-drop-params");
	}

	#[test]
	fn reports_router_default_every_deployment_drops() {
		let result = import_config(
			"litellm",
			r#"
model_list:
- model_name: chat
  litellm_params:
    model: openai/gpt-4o
    additional_drop_params: [temperature]
router_settings:
  default_litellm_params:
    temperature: 0.4
"#,
		)
		.expect("import litellm config");

		assert_eq!(imported_models(&result)[0]["defaults"], Value::Null);
		assert_eq!(
			find_status(
				&result,
				"router_settings.default_litellm_params.temperature"
			),
			ImportStatus::Manual
		);
	}

	#[test]
	fn labels_sampling_defaults_approximate_when_litellm_drops_params() {
		for (settings, status) in [
			("    drop_params: false", ImportStatus::Exact),
			("    drop_params: true", ImportStatus::Approximate),
			(
				"router_settings:\n  default_litellm_params:\n    drop_params: true",
				ImportStatus::Approximate,
			),
		] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: reasoning
  litellm_params:
    model: openai/o1
    temperature: 0.2
{settings}
"#
				),
			)
			.expect("import litellm config");

			assert_eq!(
				find_status(&result, "model_list[0].litellm_params.temperature"),
				status,
				"{settings}"
			);
		}
	}

	#[test]
	fn imports_keyless_provider_deployments_with_environment_keys() {
		assert_litellm_golden("keyless-providers");
	}

	#[test]
	fn does_not_assume_environment_key_when_litellm_sets_a_global_key() {
		assert_litellm_golden("keyless-providers-global-key");
	}

	#[test]
	fn reports_explicit_provider_keys_overridden_by_router_default_key() {
		assert_litellm_golden("keyless-providers-router-key");
	}

	#[test]
	fn resolves_missing_provider_api_key_from_environment() {
		for (model, env_key) in [
			("mistral/mistral-small-latest", "$MISTRAL_API_KEY"),
			("gemini/gemini-2.0-flash", "$GOOGLE_API_KEY"),
		] {
			let result = import_config(
				"litellm",
				&format!(
					r#"
model_list:
- model_name: keyless
  litellm_params:
    model: {model}
"#
				),
			)
			.expect("import litellm config");

			assert_eq!(
				imported_models(&result)[0]["params"]["apiKey"],
				json!(env_key),
				"{model}"
			);
			assert_eq!(
				find_status(&result, "model_list[0].litellm_params.api_key"),
				ImportStatus::Approximate
			);
		}
	}

	#[test]
	fn lists_registered_sources_in_stable_order() {
		assert_eq!(available_sources(), vec!["litellm"]);
	}
}
