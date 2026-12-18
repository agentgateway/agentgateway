use std::path::PathBuf;
use std::sync::Arc;

use agent_core::{strng, telemetry, version};
use agentgateway::app::Bound;
use agentgateway::types::agent::ListenerTarget;
use agentgateway::{BackendConfig, Config, ConfigStoreMode, LoggingFormat, client, serdes};
use anyhow::Context;
use tracing::{error, info};

use crate::{RunArgs, read_config_contents, running_in_kubernetes};

pub(crate) fn execute(args: RunArgs) -> anyhow::Result<()> {
	let RunArgs {
		config,
		validate_only,
		version_short,
		version_long,
		copy_self,
	} = args;

	if version_short {
		println!("{}", version::BuildInfo::new().version);
		return Ok(());
	}
	if version_long {
		println!("{}", build_info());
		return Ok(());
	}
	if let Some(copy_self) = copy_self {
		return copy_binary(copy_self);
	}
	tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.unwrap()
		.block_on(async move {
			let (contents, local_config_source) = read_config_contents(&config)?;
			if validate_only {
				return validate(contents, local_config_source).await;
			}
			let mut config = agentgateway::config::parse_config(contents, local_config_source.clone())?;
			// Capture the admin/runtime handle to ensure some background tasks (e.g., OTLP exporters created from dataplane
			// policy initialization) run on the admin runtime rather than the dataplane runtime.
			config.admin_runtime_handle = Some(tokio::runtime::Handle::current());
			let _log_flush = telemetry::setup_logging(
				&config.logging.level,
				config.logging.format == LoggingFormat::Json,
			);
			if running_in_kubernetes() {
				// These logs are 100s of lines. Handy when not used interactively, but for standalone usage
				// they are just obscuring useful information.
				info!("version: {}", build_info());
				info!("running with config: {}", serdes::yaml::to_string(&config)?);
			} else {
				info!("version: {}", version::BuildInfo::new().version);
			}
			let client = client::Client::new(&config.dns, None, config.backend.clone(), None)
				.with_callouts(&config.callouts)
				.context("invalid callouts config")?;
			let database_pool = match config.database.as_ref() {
				Some(database) => {
					Some(agentgateway::database::DatabasePool::connect_with_config(database, &client).await?)
				},
				None => None,
			};
			if let Some(pool) = database_pool.clone() {
				config.budget_policy.initialize(pool).await?;
			}
			let config_resource_store = if config.storage.mode == ConfigStoreMode::Hybrid {
				Some(
					agentgateway::config_store::ConfigResourceStore::from_pool(
						database_pool
							.clone()
							.expect("hybrid config store requires config.database"),
					)
					.await?,
				)
			} else {
				None
			};
			agentgateway::config::ensure_session_key(
				&mut config,
				local_config_source.as_ref(),
				config_resource_store.as_ref(),
			)
			.await?;
			let request_log_store = match config.logging.database.as_ref() {
				Some(cfg) => {
					let pool = config
						.database
						.as_ref()
						.filter(|database| cfg == *database)
						.and(database_pool.clone());
					match agentgateway::telemetry::log_store::setup_with_pool(cfg, pool, &client).await {
						Ok(store) => Some(store),
						Err(err) => {
							error!(?err, "failed to initialize request log database");
							return Err(err);
						},
					}
				},
				None => None,
			};
			let config = Arc::new(config);
			let result = proxy(config.clone(), config_resource_store).await;
			if let Err(err) = config.budget_policy.flush().await {
				error!(?err, "failed to flush budget usage during shutdown");
			}
			if let Some(request_log_store) = request_log_store {
				request_log_store.shutdown_and_wait().await;
			}
			result
		})
}

fn build_info() -> version::BuildInfo {
	version::BuildInfo::new().with_crypto(
		agentgateway::crypto::CRYPTO_BACKEND,
		agentgateway::crypto::provider().fips(),
	)
}

#[cfg(not(target_env = "musl"))]
fn copy_binary(_copy_self: PathBuf) -> anyhow::Result<()> {
	// This is a pretty sketchy command, only allow it in environments will use it
	anyhow::bail!("--copy-self is not supported in this build");
}

#[cfg(target_env = "musl")]
fn copy_binary(copy_self: PathBuf) -> anyhow::Result<()> {
	let Some(our_binary) = std::env::args().next() else {
		anyhow::bail!("no argv[0] set")
	};

	info!("copying our binary ({our_binary}) to {copy_self:?}");
	if let Some(parent) = copy_self.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::fs::copy(&our_binary, &copy_self)?;
	Ok(())
}

async fn validate(
	contents: String,
	local_config_source: Option<agentgateway::ConfigSource>,
) -> anyhow::Result<()> {
	let config = agentgateway::config::parse_config(contents, local_config_source)?;
	let client = client::Client::new(&config.dns, None, BackendConfig::default(), None);
	if let Some(cfg) = config.xds.local_config.as_ref() {
		let cs = cfg.read_to_string().await?;
		let resources = agentgateway::resource_manager::ResourceFetcher::direct(client);
		agentgateway::types::local::NormalizedLocalConfig::from(
			&config,
			&resources,
			ListenerTarget {
				gateway_name: strng::literal!("default"),
				gateway_namespace: strng::literal!("default"),
				listener_name: None,
				port: None,
			},
			cs.as_str(),
		)
		.await?;
	} else {
		println!("No local configuration");
	}
	println!("Configuration is valid!");
	Ok(())
}

#[cfg(not(unix))]
fn spawn_readiness(_: &Bound) {}

#[cfg(unix)]
fn spawn_readiness(bound: &Bound) {
	use std::os::fd::{FromRawFd, OwnedFd};
	if let Some(ready_fd) = std::env::var("READY_FD")
		.ok()
		.and_then(|v| {
			let fd: i32 = v.parse().ok()?;
			Some(fd)
		})
		.map(|v| unsafe { OwnedFd::from_raw_fd(v) })
	{
		let ready = bound.readiness();
		tokio::spawn(async move {
			let mut ready_rx = ready.subscribe();
			if !*ready_rx.borrow() {
				loop {
					if ready_rx.changed().await.is_err() {
						return;
					}
					if *ready_rx.borrow() {
						break;
					}
				}
			}
			drop(ready_fd);
		});
	}
}

async fn proxy(
	cfg: Arc<Config>,
	config_resource_store: Option<agentgateway::config_store::ConfigResourceStore>,
) -> anyhow::Result<()> {
	let bound =
		agentgateway::app::run_with_ui_assets(cfg, config_resource_store, &crate::UI_ASSETS).await?;
	spawn_readiness(&bound);
	bound.wait_termination().await
}
