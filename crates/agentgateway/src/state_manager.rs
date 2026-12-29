use std::path::Path;
use std::time::Duration;

use agent_core::prelude::*;
use agent_core::readiness;

use crate::client::Client;
use crate::store::Stores;
use crate::types::agent::ListenerTarget;
use crate::types::discovery::SelfIdentitySource;
use crate::types::proto::agent::Resource as ADPResource;
use crate::types::proto::workload::Address as XdsAddress;
use crate::{ConfigSource, ConfigStoreMode, client, config_store, control, store};

#[derive(serde::Serialize)]
pub struct StateManager {
	#[serde(flatten)]
	stores: Stores,

	#[serde(skip_serializing)]
	xds_client: Option<agent_xds::AdsClient>,

	#[serde(skip_serializing)]
	resource_manager: crate::resource_manager::ResourceManager,
}

pub const ADDRESS_TYPE: Strng = strng::literal!("type.googleapis.com/istio.workload.Address");
pub const AUTHORIZATION_TYPE: Strng =
	strng::literal!("type.googleapis.com/istio.security.Authorization");
pub const ADP_TYPE: Strng =
	strng::literal!("type.googleapis.com/agentgateway.dev.resource.Resource");

impl StateManager {
	pub async fn new(
		config: Arc<crate::Config>,
		client: client::Client,
		config_metrics: Arc<agent_xds::Metrics>,
		awaiting_ready: tokio::sync::watch::Sender<()>,
		config_resource_store: Option<config_store::ConfigResourceStore>,
		model_catalog: Arc<crate::llm::catalog::ModelCatalog>,
	) -> anyhow::Result<Self> {
		let xds = &config.xds;
		let stores = Stores::from_config(&config);
		let resource_manager = crate::resource_manager::ResourceManager::new(client.clone())?;
		let xds_client = if let Some(addr) = &xds.address {
			let headers = xds
				.headers
				.iter()
				.map(|(name, value)| {
					Ok((
						name.parse::<::http::header::HeaderName>()?,
						value.parse::<::http::HeaderValue>()?,
					))
				})
				.collect::<anyhow::Result<Vec<_>>>()?;
			let connector = control::grpc_connector(
				client.clone(),
				addr.clone(),
				xds.auth.clone(),
				xds.ca_cert.clone(),
				headers,
			)
			.await?;
			Some(
				agent_xds::Config::new(
					agent_xds::GrpcClient::new(connector),
					xds.gateway.clone(),
					xds.namespace.clone(),
				)
				.with_watched_handler::<XdsAddress>(ADDRESS_TYPE, stores.clone().discovery.clone())
				.with_watched_handler::<ADPResource>(ADP_TYPE, stores.clone().binds.clone())
				// .with_watched_handler::<XdsAuthorization>(AUTHORIZATION_TYPE, state)
				.build(config_metrics.clone(), awaiting_ready),
			)
		} else {
			None
		};
		if let Some(cfg) = &xds.local_config {
			let local_client = LocalClient {
				config: config.clone(),
				stores: stores.clone(),
				cfg: cfg.clone(),
				config_resource_store: config_resource_store.clone(),
				model_catalog,
				client,
				resource_manager: resource_manager.clone(),
				gateway: ListenerTarget {
					gateway_name: xds.gateway.clone(),
					gateway_namespace: xds.namespace.clone(),
					listener_name: None,
					port: None,
				},
				metrics: config_metrics,
			};
			Box::pin(local_client.run()).await?;
		}
		Ok(Self {
			stores,
			xds_client,
			resource_manager,
		})
	}

	pub fn stores(&self) -> Stores {
		self.stores.clone()
	}

	pub fn resource_manager(&self) -> crate::resource_manager::ResourceManager {
		self.resource_manager.clone()
	}

	pub async fn run(self) -> anyhow::Result<()> {
		match self.xds_client {
			Some(xds) => xds.run().await.map_err(|e| anyhow::anyhow!(e)),
			None => Ok(()),
		}
	}
}

/// LocalClient serves as a local file reader alternative for XDS. This is intended for testing.
#[derive(Debug, Clone)]
pub struct LocalClient {
	config: Arc<crate::Config>,
	pub cfg: ConfigSource,
	pub config_resource_store: Option<config_store::ConfigResourceStore>,
	pub model_catalog: Arc<crate::llm::catalog::ModelCatalog>,
	pub stores: Stores,
	pub client: Client,
	pub resource_manager: crate::resource_manager::ResourceManager,
	pub gateway: ListenerTarget,
	pub metrics: Arc<agent_xds::Metrics>,
}

impl LocalClient {
	pub async fn run(self) -> Result<(), anyhow::Error> {
		self
			.run_with_watch_options(crate::util::WatchFilesOptions::default())
			.await
	}

	async fn run_with_watch_options(
		self,
		watch_options: crate::util::WatchFilesOptions,
	) -> anyhow::Result<()> {
		if let ConfigSource::File(path) = &self.cfg {
			self.watch_config_file(path, watch_options).await?;
		} else {
			let next_state = self.reload_config(PreviousState::default()).await?;
			self.watch_resource_changes(next_state);
		}

		Ok(())
	}

	async fn watch_config_file(
		&self,
		path: &Path,
		watch_options: crate::util::WatchFilesOptions,
	) -> anyhow::Result<()> {
		let watch_options = watch_options.close_on_removal(true);
		let mut watched =
			crate::util::watch_files_with_options(vec![path.to_path_buf()], watch_options)?;
		// Load after the watch is armed, so a write that lands meanwhile still triggers a reload.
		let mut next_state = self.reload_config(PreviousState::default()).await?;
		info!("Watching config file: {}", path.display());

		let lc: LocalClient = self.to_owned();
		let path = path.to_path_buf();
		let mut resource_changes = lc.resource_manager.subscribe_changes();
		let mut config_store_changes = lc
			.config_resource_store
			.as_ref()
			.map(config_store::ConfigResourceStore::subscribe_changes);
		tokio::task::spawn(async move {
			let mut retry_at = None;
			loop {
				tokio::select! {
					changed = watched.changed_invalidated() => {
						let Some(invalidated) = changed else {
							break;
						};
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
						if invalidated {
							match crate::util::watch_files_with_options(vec![path.clone()], watch_options) {
								Ok(new_watched) => watched = new_watched,
								Err(e) => {
									warn!("failed to re-watch config file {}: {e}", path.display());
									break;
								},
							}
						}
					}
					changed = resource_changes.changed() => {
						if changed.is_err() {
							break;
						}
						let resource = resource_changes.borrow().resource.clone();
						info!(resource, "resource changed, reloading");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
					changed = async {
						match &mut config_store_changes {
							Some(changes) => changes.changed().await,
							None => std::future::pending().await,
						}
					} => {
						if changed.is_err() {
							break;
						}
						info!("config resource changed, reloading");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
					_ = tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)), if retry_at.is_some() => {
						warn!("retrying config reload after a config store error");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
				}
			}
		});

		Ok(())
	}

	fn watch_resource_changes(&self, mut next_state: PreviousState) {
		let lc = self.clone();
		let mut resource_changes = self.resource_manager.subscribe_changes();
		let mut config_store_changes = self
			.config_resource_store
			.as_ref()
			.map(config_store::ConfigResourceStore::subscribe_changes);
		tokio::task::spawn(async move {
			let mut retry_at = None;
			loop {
				tokio::select! {
					changed = resource_changes.changed() => {
						if changed.is_err() {
							break;
						}
						let resource = resource_changes.borrow().resource.clone();
						info!(resource, "resource changed, reloading");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
					changed = async {
						match &mut config_store_changes {
							Some(changes) => changes.changed().await,
							None => std::future::pending().await,
						}
					} => {
						if changed.is_err() {
							break;
						}
						info!("config resource changed, reloading");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
					_ = tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)), if retry_at.is_some() => {
						warn!("retrying config reload after a config store error");
						next_state = lc.reload_config_after_change(next_state, &mut retry_at).await;
					}
				}
			}
		});
	}

	async fn reload_config(&self, prev: PreviousState) -> anyhow::Result<PreviousState> {
		let config_content = self.config_content().await?;
		let resources =
			crate::resource_manager::ResourceFetcher::managed(self.resource_manager.clone());
		let config = crate::types::local::NormalizedLocalConfig::from_expanded(
			&self.config,
			&resources,
			self.gateway.clone(),
			config_content,
		)
		.await?;
		let model_catalog = config
			.model_catalog
			.unwrap_or_else(|| self.config.model_catalog.sources.clone());
		self.model_catalog.replace_sources(model_catalog).await?;
		self
			.config
			.logging
			.standard_attributes
			.store(config.standard_attributes);
		self.config.logging.session.store(config.session_attribute);
		info!("loaded config from {:?}", self.cfg);

		// Sync binds first, but always run discovery sync even when a new bind cannot open.
		// Propagating bind errors before discovery sync would skip workload/service state.
		let bind_result = self.stores.binds.sync_local_with_tool_lists(
			config.binds,
			config.listener_routes,
			config.listener_tcp_routes,
			config.listener_udp_routes,
			config.policies,
			config.backends,
			config.route_groups,
			config.mcp_route_policies,
			prev.binds,
		);
		let next_discovery =
			self
				.stores
				.discovery
				.sync_local(config.services, config.workloads, prev.discovery)?;
		let next_binds = bind_result?;
		self
			.config
			.budget_policy
			.apply_registration(config.budget_registration)?;
		self
			.config
			.config_reload_status
			.record_success(config.runtime_config);
		self.stores.binds.write().mcp_tool_lists.reload_succeeded();

		Ok(PreviousState {
			binds: next_binds,
			discovery: next_discovery,
		})
	}

	async fn config_content(&self) -> anyhow::Result<String> {
		if self.config.storage.mode == ConfigStoreMode::Hybrid
			&& let Some(store) = &self.config_resource_store
		{
			return config_store::materialize_hybrid_config(&self.cfg, store).await;
		}
		crate::types::local::expand_env(&self.cfg.read_to_string().await?)
	}

	/// Reloads the config. A reload that fails on a config store error sets `retry_at`, since
	/// the store may recover without sending another change.
	async fn reload_config_after_change(
		&self,
		prev: PreviousState,
		retry_at: &mut Option<tokio::time::Instant>,
	) -> PreviousState {
		debug!("Config dependency changed, reloading...");
		// Only acknowledge writes that completed before we start reading the config.
		let status = &self.config.config_reload_status;
		let waiters = std::mem::take(&mut *status.waiters.lock().await);
		let result = self.reload_config(prev.clone()).await;
		*retry_at = match &result {
			Err(e) if e.chain().any(|c| c.is::<sqlx::Error>()) => {
				Some(tokio::time::Instant::now() + CONFIG_STORE_RETRY_DELAY)
			},
			_ => None,
		};
		let outcome = result.as_ref().map(|_| ()).map_err(ToString::to_string);
		let next = match result {
			Ok(nxt) => {
				self.metrics.config_synchronized.set(1);
				debug!("Config reloaded successfully");
				nxt
			},
			Err(e) => {
				self.metrics.config_synchronized.set(0);
				status.record_failure(e.to_string());
				error!("Failed to reload config: {}", e);
				prev
			},
		};
		for waiter in waiters {
			let _ = waiter.send(outcome.clone());
		}
		next
	}
}

const CONFIG_STORE_RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct PreviousState {
	pub binds: store::BindPreviousState,
	pub discovery: store::DiscoveryPreviousState,
}

const SELF_WORKLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Populates the discovery store's self_workload according to `config.self_identity`.
///
/// For `Static`, sets the cached workload synchronously and rebuckets.
/// For `Wds`, blocks readiness until WDS delivers the workload or timeout expires.
pub fn start_self_workload_resolution(
	config: &crate::Config,
	stores: Stores,
	ready: &readiness::Ready,
) {
	match &config.self_identity {
		Some(SelfIdentitySource::Static(w)) => {
			let store = stores.discovery.read();
			store.self_workload.set((**w).clone());
			store.rebucket_all();
		},
		Some(SelfIdentitySource::Wds {
			name,
			namespace,
			cluster_id,
		}) => {
			let task = ready.register_task("self workload");
			let name = name.clone();
			let namespace = namespace.clone();
			let cluster_id = cluster_id.clone();
			let has_xds = config.xds.address.is_some();
			tokio::spawn(async move {
				watch_self_workload(stores, name, namespace, cluster_id, Some(task), has_xds).await;
			});
		},
		None => {},
	}
}

async fn watch_self_workload(
	stores: Stores,
	name: Strng,
	namespace: Strng,
	cluster_id: Strng,
	mut ready_task: Option<readiness::BlockReady>,
	has_xds: bool,
) {
	let mut inserts = stores.discovery.read().workloads.subscribe_inserts();

	// allow a cluster id mismatch as a very common misconfiguration is that the control plane and
	// dataplane mismatch on this but if we do hit a conflict (should be rare) we use the cluster_id
	// as a tiebreaker
	let lookup = |store: &crate::store::DiscoveryStore| {
		store
			.workloads
			.find_by_name(&name, &namespace)
			.max_by_key(|w| w.cluster_id == cluster_id)
			.cloned()
	};

	{
		let store = stores.discovery.read();
		if let Some(w) = lookup(&store) {
			store.self_workload.set((*w).clone());
			store.rebucket_all();
			return;
		}
	}

	// Without XDS nothing will ever insert workloads; drop the task and stop.
	if !has_xds {
		return;
	}

	// wait for any change before starting our timeout if the control plane is down, or xDS is
	// otherwise slow we don't want to bail early without locality info
	if inserts.changed().await.is_err() {
		return;
	}

	let deadline = tokio::time::sleep(SELF_WORKLOAD_TIMEOUT);
	tokio::pin!(deadline);
	loop {
		{
			let store = stores.discovery.read();
			if let Some(w) = lookup(&store) {
				store.self_workload.set((*w).clone());
				store.rebucket_all();
				return;
			}
		}
		tokio::select! {
			_ = &mut deadline, if ready_task.is_some() => {
				warn!(
					%namespace, %name,
					"timed out waiting for own workload in WDS after {:?}; unblocking readiness, still watching",
					SELF_WORKLOAD_TIMEOUT
				);
				// drop the task, but keep looping so we can still populate the self_workload if it shows up later
				ready_task = None;
			}
			r = inserts.changed() => {
				if r.is_err() {
					return;
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use agent_core::readiness::Ready;

	use super::*;
	use crate::ConfigSource;
	use crate::store::{DiscoveryPreviousState, LocalWorkload, Stores};
	use crate::types::discovery::Workload;

	const TASK_NAME: &str = "self workload";

	fn test_config() -> crate::Config {
		crate::config::parse_config("{}".to_string(), None).expect("parse default config")
	}

	fn test_stores() -> Stores {
		Stores::new(false, crate::ThreadingMode::Multithreaded)
	}

	fn test_client() -> Client {
		Client::new(
			&client::Config {
				resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
				resolver_opts: hickory_resolver::config::ResolverOpts::default(),
				max_ttl: None,
			},
			None,
			crate::BackendConfig::default(),
			None,
		)
	}

	fn local_config(remove_field: &str) -> String {
		format!(
			r#"
config:
  standardAttributes:
    user: '"{remove_field}"'
  modelCatalog:
  - inline:
      providers:
        custom:
          models:
            {remove_field}:
              rates:
                input: "1"
frontendPolicies:
  accessLog:
    remove:
    - {remove_field}
"#
		)
	}

	fn wds_identity(name: &str, ns: &str, cluster: &str) -> SelfIdentitySource {
		SelfIdentitySource::Wds {
			name: name.into(),
			namespace: ns.into(),
			cluster_id: cluster.into(),
		}
	}

	async fn wait_task_dropped(ready: &Ready) {
		while ready.pending().contains(TASK_NAME) {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	}

	async fn replace_config(path: &Path, remove_field: &str) {
		let replacement = path.with_extension(format!("{remove_field}.tmp"));
		fs_err::tokio::write(&replacement, local_config(remove_field))
			.await
			.unwrap();
		fs_err::rename(&replacement, path).unwrap();
	}

	async fn wait_for_access_log_remove(config: &crate::Config, stores: &Stores, remove_field: &str) {
		tokio::time::timeout(Duration::from_secs(5), async {
			loop {
				let frontend = stores.binds.read().frontend_policies(config.gateway_ref());
				if frontend
					.access_log
					.as_ref()
					.is_some_and(|access_log| access_log.remove.contains(remove_field))
				{
					return;
				}
				tokio::time::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.unwrap_or_else(|_| panic!("timed out waiting for access log remove {remove_field}"));
	}

	async fn wait_for_catalog_model(catalog: &crate::llm::catalog::ModelCatalog, model: &str) {
		tokio::time::timeout(Duration::from_secs(5), async {
			loop {
				if catalog
					.list_models()
					.providers
					.iter()
					.any(|provider| provider.models.iter().any(|candidate| candidate == model))
				{
					return;
				}
				tokio::time::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.unwrap_or_else(|_| panic!("timed out waiting for catalog model {model}"));
	}

	#[tokio::test]
	async fn wds_without_xds_must_not_block_readiness_forever() {
		let mut config = test_config();
		assert!(
			config.xds.address.is_none(),
			"precondition violated — XDS_ADDRESS leaked from env"
		);
		config.self_identity = Some(wds_identity("gw", "ns", "c"));

		let stores = test_stores();
		let ready = Ready::new();
		start_self_workload_resolution(&config, stores, &ready);

		assert!(ready.pending().contains(TASK_NAME));

		tokio::time::timeout(Duration::from_secs(5), wait_task_dropped(&ready))
			.await
			.expect("'self workload' readiness task blocked forever without XDS");
	}

	#[tokio::test]
	async fn wds_populates_self_workload_when_matching_workload_is_inserted() {
		let mut config = test_config();
		config.xds.address = Some("http://example.invalid:15010".to_string());
		config.self_identity = Some(wds_identity("gw", "ns", "c"));

		let stores = test_stores();
		let ready = Ready::new();
		start_self_workload_resolution(&config, stores.clone(), &ready);

		let workload = Workload {
			uid: "uid-1".into(),
			name: "gw".into(),
			namespace: "ns".into(),
			cluster_id: "c".into(),
			..Default::default()
		};
		stores
			.discovery
			.sync_local(
				vec![],
				vec![LocalWorkload {
					workload,
					services: Default::default(),
				}],
				DiscoveryPreviousState::default(),
			)
			.expect("sync_local");

		tokio::time::timeout(Duration::from_secs(5), wait_task_dropped(&ready))
			.await
			.expect("task should clear once matching workload is inserted");
		assert!(stores.discovery.read().self_workload.get().is_some());
	}

	#[tokio::test]
	async fn file_config_reloads_after_repeated_rename_replacement() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::tokio::write(&path, local_config("first"))
			.await
			.unwrap();

		let mut config = test_config();
		config.xds.local_config = Some(ConfigSource::File(path.clone()));
		let config = Arc::new(config);
		let stores = test_stores();
		let mut registry = prometheus_client::registry::Registry::default();
		let metrics = Arc::new(agent_xds::Metrics::new(&mut registry));
		let client = test_client();
		let resource_manager = crate::resource_manager::ResourceManager::new(client.clone()).unwrap();
		let model_catalog = crate::llm::catalog::ModelCatalog::empty();
		let local_client = LocalClient {
			config: config.clone(),
			cfg: ConfigSource::File(path.clone()),
			config_resource_store: None,
			model_catalog: model_catalog.clone(),
			stores: stores.clone(),
			client,
			resource_manager,
			gateway: config.gateway(),
			metrics,
		};

		local_client
			.clone()
			.run_with_watch_options(
				crate::util::WatchFilesOptions::default().debounce(Duration::from_millis(10)),
			)
			.await
			.unwrap();
		wait_for_access_log_remove(&config, &stores, "first").await;
		wait_for_catalog_model(&model_catalog, "first").await;
		let first_attributes = config.logging.standard_attributes.load_full();

		fs_err::tokio::write(&path, local_config("ready"))
			.await
			.unwrap();
		wait_for_access_log_remove(&config, &stores, "ready").await;
		wait_for_catalog_model(&model_catalog, "ready").await;

		replace_config(&path, "second").await;
		wait_for_access_log_remove(&config, &stores, "second").await;
		wait_for_catalog_model(&model_catalog, "second").await;

		fs_err::tokio::write(&path, local_config("ready-again"))
			.await
			.unwrap();
		wait_for_access_log_remove(&config, &stores, "ready-again").await;
		wait_for_catalog_model(&model_catalog, "ready-again").await;

		replace_config(&path, "third").await;
		wait_for_access_log_remove(&config, &stores, "third").await;
		wait_for_catalog_model(&model_catalog, "third").await;
		let current_attributes = config.logging.standard_attributes.load_full();
		let request = crate::http::Request::new(crate::http::Body::empty());
		let exec = crate::cel::Executor::new_request(&request);
		for (snapshot, expected) in [(&first_attributes, "first"), (&current_attributes, "third")] {
			let expression = snapshot
				.add
				.iter()
				.find(|(name, _)| name.as_ref() == "agentgateway.user")
				.unwrap()
				.1;
			assert_eq!(
				exec.eval(expression).unwrap().as_string().unwrap(),
				expected
			);
		}

		// Reject invalid expressions without publishing a partial attribute update.
		let invalid = local_config("invalid").replace("'\"invalid\"'", "'('");
		fs_err::tokio::write(&path, invalid).await.unwrap();
		assert!(
			local_client
				.reload_config(PreviousState::default())
				.await
				.is_err()
		);
		let retained = config.logging.standard_attributes.load_full();
		let expression = retained
			.add
			.iter()
			.find(|(name, _)| name.as_ref() == "agentgateway.user")
			.unwrap()
			.1;
		assert_eq!(exec.eval(expression).unwrap().as_string().unwrap(), "third");
	}

	fn file_client(path: &Path) -> LocalClient {
		let mut config = test_config();
		config.xds.local_config = Some(ConfigSource::File(path.to_owned()));
		let config = Arc::new(config);
		let stores = test_stores();
		let mut registry = prometheus_client::registry::Registry::default();
		let metrics = Arc::new(agent_xds::Metrics::new(&mut registry));
		let client = test_client();
		let resource_manager = crate::resource_manager::ResourceManager::new(client.clone()).unwrap();
		LocalClient {
			config: config.clone(),
			cfg: ConfigSource::File(path.to_owned()),
			config_resource_store: None,
			model_catalog: crate::llm::catalog::ModelCatalog::empty(),
			stores,
			client,
			resource_manager,
			gateway: config.gateway(),
			metrics,
		}
	}

	fn write_tool_route(path: &Path, routes: &[(&str, &str)], occupied_port: Option<u16>) {
		use serde_json::json;
		let mut gateways = json!({"default": {"port": 0, "bindAddress": "127.0.0.1"}});
		if let Some(port) = occupied_port {
			gateways["occupied"] = json!({"port": port, "bindAddress": "127.0.0.1"});
		}
		let routes: Vec<_> = routes.iter().map(|(name, tool)| json!({
			"name": name, "gateways": ["default"],
			"notifyOnMcpAuthorizationChange": true,
			"policies": {"mcpAuthorization": {"rules": [format!("mcp.tool.name == '{tool}'")]}},
			"backends": [{"mcp": {"targets": [{"name": "fixture", "mcp": {"host": "http://127.0.0.1:1/mcp"}}]}}]
		})).collect();
		fs_err::write(
			path,
			json!({"gateways": gateways, "routes": routes}).to_string(),
		)
		.unwrap();
	}

	#[tokio::test]
	async fn mcp_tool_list_partial_reload_invalidates_on_recovery_to_original_rules() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.json");
		let local = file_client(&path);
		let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		write_tool_route(&path, &[("tools", "lookup")], None);
		let prev = local.reload_config(PreviousState::default()).await.unwrap();
		let mut changes = {
			let mut store = local.stores.binds.write();
			let matched = store
				.mcp_tool_lists
				.applied
				.matched(&"gateway/default/default/tools".into())
				.unwrap();
			store.mcp_tool_lists.subscribe(&matched)
		};

		write_tool_route(
			&path,
			&[("tools", "export")],
			Some(occupied.local_addr().unwrap().port()),
		);
		let error = local.reload_config(prev.clone()).await.unwrap_err();
		assert!(error.to_string().contains("failed to start bind listener"));
		assert!(!changes.has_changed().unwrap());

		write_tool_route(&path, &[("tools", "lookup")], None);
		let recovered = local.reload_config(prev).await.unwrap();
		assert!(changes.has_changed().unwrap());
		changes.borrow_and_update();
		local.reload_config(recovered).await.unwrap();
		assert!(!changes.has_changed().unwrap());
	}

	#[tokio::test]
	async fn mcp_tool_list_route_accepts_subscribers_during_partial_reload() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.json");
		let local = file_client(&path);
		let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		write_tool_route(&path, &[], None);
		let prev = local.reload_config(PreviousState::default()).await.unwrap();

		write_tool_route(
			&path,
			&[("new", "lookup")],
			Some(occupied.local_addr().unwrap().port()),
		);
		let error = local.reload_config(prev.clone()).await.unwrap_err();
		assert!(error.to_string().contains("failed to start bind listener"));
		let key = "gateway/default/default/new".into();
		let early = {
			let mut store = local.stores.binds.write();
			assert!(
				store
					.get_listener_routes(&"gateway/default".into())
					.unwrap()
					.contains(&key)
			);
			let matched = store
				.mcp_tool_lists
				.applied
				.matched(&key)
				.expect("a live route must already accept watches");
			store.mcp_tool_lists.subscribe(&matched)
		};

		write_tool_route(&path, &[("new", "lookup")], None);
		let recovered = local.reload_config(prev).await.unwrap();
		let fresh = {
			let mut store = local.stores.binds.write();
			let matched = store.mcp_tool_lists.applied.matched(&key).unwrap();
			store.mcp_tool_lists.subscribe(&matched)
		};
		write_tool_route(&path, &[("new", "export")], None);
		local.reload_config(recovered).await.unwrap();
		assert!(early.has_changed().unwrap() && fresh.has_changed().unwrap());
	}

	#[tokio::test]
	async fn rejected_reload_records_error_and_recovery_clears_it() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::tokio::write(&path, local_config("first"))
			.await
			.unwrap();

		let local_client = file_client(&path);
		let config = local_client.config.clone();

		let router = crate::ui::router(
			config.clone(),
			local_client.model_catalog.clone(),
			None,
			local_client.resource_manager.clone(),
			&crate::ui::EMPTY_ASSETS_DIR,
		);
		local_client.run().await.unwrap();
		assert!(config.config_reload_status.last_error().is_none());

		let invalid = local_config("invalid").replace("'\"invalid\"'", "'('");
		fs_err::tokio::write(&path, invalid).await.unwrap();
		tokio::time::timeout(Duration::from_secs(5), async {
			while config.config_reload_status.last_error().is_none() {
				tokio::time::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.unwrap();

		// A successful response must wait until the watcher clears the error.
		use tower::ServiceExt;
		let request = axum::extract::Request::post("/api/config/raw?waitForReload=true")
			.header("content-type", "application/yaml")
			.body(axum::body::Body::from(format!(
				"{}routes: []\n",
				local_config("second")
			)))
			.unwrap();
		let response = tokio::time::timeout(Duration::from_secs(5), router.clone().oneshot(request))
			.await
			.unwrap()
			.unwrap();
		assert_eq!(response.status(), axum::http::StatusCode::OK);
		let request = axum::extract::Request::get("/api/runtime")
			.body(axum::body::Body::empty())
			.unwrap();
		let response = router.oneshot(request).await.unwrap();
		let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
			.await
			.unwrap();
		let runtime: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
		assert_eq!(runtime["configReload"]["synchronized"], true);
		assert_eq!(runtime["config"]["traffic"], true);
	}
}
