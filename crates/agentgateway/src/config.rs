use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use std::{cmp, env};

use agent_core::durfmt;
use agent_core::env::ENV;
use agent_core::prelude::*;
use ipnet::IpNet;
use secrecy::ExposeSecret;

use crate::control::caclient;
use crate::telemetry::log::{LoggingFields, MetricFields, OrderedStringMap};
use crate::telemetry::trc;
use crate::types::discovery::{Identity, WaypointIdentity};
use crate::util::ErrorContext;
use crate::{
	Address, Config, ConfigSource, ConfigStoreMode, DnsLookupFamily, NestedRawConfig,
	RawLoggingDatabase, RawLoggingFields, RawLoggingLevel, StorageConfig, StringOrInt, ThreadingMode,
	XDSConfig, cel, client, serdes, telemetry, types,
};

const DEFAULT_UI_USER_ATTRIBUTE: &str = r#"coalesce(coalesce(jwt.email_verified, true) in [false, "false"] ? null : jwt.email, jwt.sub, apiKey["agentgateway.dev/owner"], apiKey.user, apiKey.owner, basicAuth.username, source.identity.namespace + "/" + source.identity.serviceAccount, source.subjectCn, null)"#;
const DEFAULT_UI_GROUP_ATTRIBUTE: &str = r#"coalesce(apiKey.group, jwt.groups[0], null)"#;
const DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV: &str = "AGENTGATEWAY_DYNAMIC_BACKEND_BLOCKED_CIDRS";

#[derive(Default)]
struct TracingEnvOverrides {
	endpoint: Option<String>,
	headers: Option<std::collections::HashMap<String, String>>,
	protocol: Option<trc::Protocol>,
}

/// Reads a database setting inline or from its file, and trims surrounding whitespace.
fn read_database_setting(field: &str, value: serdes::FileOrInline) -> anyhow::Result<String> {
	let (value, source) = match value {
		serdes::FileOrInline::Inline(value) => (value, String::new()),
		serdes::FileOrInline::File { file } => {
			let source = format!(" (from file {})", file.display());
			let value =
				fs_err::read_to_string(&file).with_context(|| format!("failed to read {field}{source}"))?;
			(value, source)
		},
	};
	let value = value.trim();
	if value.is_empty() {
		anyhow::bail!("{field} must not be empty{source}");
	}
	Ok(value.to_string())
}

/// Combines the url and credentials into one url and validates the settings.
fn normalize_database_config(
	field: &str,
	database: crate::database::RawDatabaseConfig,
) -> anyhow::Result<crate::database::DatabaseConfig> {
	let mut url = read_database_setting(&format!("{field}.url"), database.url)?;
	let username = database
		.username
		.map(|username| read_database_setting(&format!("{field}.username"), username))
		.transpose()?;
	let password = database
		.password
		.map(|password| read_database_setting(&format!("{field}.password"), password))
		.transpose()?;
	if let Some(username) = username {
		let mut parsed =
			url::Url::parse(&url).with_context(|| format!("{field}.url is not a valid URL"))?;
		if !parsed.username().is_empty()
			|| parsed.password().is_some()
			|| parsed
				.query_pairs()
				.any(|(key, _)| key == "user" || key == "password")
		{
			anyhow::bail!(
				"{field}.username cannot be set when {field}.url contains a username or password"
			);
		}
		// Not `Url::set_username`, which does not escape `%` and fails for urls without a host (Unix
		// sockets).
		parsed
			.query_pairs_mut()
			.append_pair("user", &username)
			.extend_pairs(password.map(|password| ("password", password)));
		url = parsed.into();
	} else if password.is_some() {
		anyhow::bail!("{field}.password requires {field}.username");
	}
	if database.max_connections == Some(0) {
		anyhow::bail!("{field}.maxConnections must be greater than zero");
	}
	Ok(crate::database::DatabaseConfig {
		url,
		max_connections: database.max_connections,
	})
}

/// Resolves the request log database from `config.logging.database`, falling back to the primary
/// `config.database` when no url is set.
fn resolve_logging_database(
	logging: Option<&RawLoggingDatabase>,
	primary: Option<&crate::database::DatabaseConfig>,
) -> anyhow::Result<Option<crate::database::DatabaseConfig>> {
	const FIELD: &str = "config.logging.database";
	let Some(logging) = logging else {
		return Ok(primary.cloned());
	};
	if logging.enabled == Some(false) {
		// A disabled store is never started, so its other settings are not validated.
		return Ok(None);
	}
	let Some(explicit) = logging.connection() else {
		for (name, is_set) in [
			("username", logging.username.is_some()),
			("password", logging.password.is_some()),
			("maxConnections", logging.max_connections.is_some()),
		] {
			if is_set {
				anyhow::bail!("{FIELD}.{name} requires {FIELD}.url");
			}
		}
		if logging.enabled == Some(true) && primary.is_none() {
			anyhow::bail!("{FIELD}.enabled=true requires {FIELD}.url or config.database.url");
		}
		return Ok(primary.cloned());
	};
	normalize_database_config(FIELD, explicit).map(Some)
}

pub fn parse_config(
	contents: String,
	local_config_source: Option<ConfigSource>,
) -> anyhow::Result<Config> {
	// Shellexpend before parsing it
	let contents = contents.replace("# yaml-language-server: $schema", "#");
	let contents = shellexpand::full(&contents)?;
	let nested: NestedRawConfig = serdes::yaml::from_str(&contents).ctx("invalid config")?;
	let mut raw = nested.config.unwrap_or_default();
	raw.backend.dynamic_backend_blocked_cidrs = parse_dynamic_backend_blocked_cidrs()?;
	cel::register_custom_functions(&raw.custom_functions).ctx("invalid config.customFunctions")?;
	let sensitive_headers = raw
		.sensitive_headers
		.iter()
		.map(|name| {
			::http::HeaderName::from_str(name)
				.map_err(|e| anyhow::anyhow!("invalid sensitive header '{name}': {e}"))
		})
		.collect::<anyhow::Result<Vec<_>>>()?;

	let ipv6_enabled = parse::<bool>("IPV6_ENABLED")?
		.or(raw.enable_ipv6)
		.unwrap_or(true);
	let ipv6_localhost_enabled = if ipv6_enabled {
		// IPv6 may be generally enabled, but not on localhost. In that case, we do not want to bind on IPv6.
		crate::ipv6_enabled_on_localhost().unwrap_or_else(|e| {
			warn!(err=?e, "failed to determine if IPv6 was disabled; continuing anyways, but this may fail");
			true
		})
	} else {
		false
	};
	let bind_wildcard = if ipv6_enabled {
		IpAddr::V6(Ipv6Addr::UNSPECIFIED)
	} else {
		IpAddr::V4(Ipv4Addr::UNSPECIFIED)
	};
	let local_config = parse::<PathBuf>("LOCAL_XDS_PATH")?
		.or(raw.local_xds_path)
		.map(ConfigSource::File)
		.or(local_config_source);

	let dns = raw.dns.unwrap_or_default();
	let dns_lookup_family = match env_var("DNS_LOOKUP_FAMILY") {
		Ok(val) => Some(DnsLookupFamily::from_env_str(&val).ctx("invalid DNS_LOOKUP_FAMILY")?),
		Err(_) => None,
	}
	.or(dns.lookup_family)
	.unwrap_or_default();
	let dns_edns0: Option<bool> = parse("DNS_EDNS0")?.or(dns.edns0);
	let (resolver_cfg, resolver_opts) = {
		let (cfg, opts) = hickory_resolver::system_conf::read_system_conf().unwrap_or_else(|e| {
			warn!(err=?e, "failed to read system DNS config, using defaults");
			(
				hickory_resolver::config::ResolverConfig::default(),
				hickory_resolver::config::ResolverOpts::default(),
			)
		});
		resolve_dns_config(cfg, opts, dns_lookup_family, ipv6_enabled, dns_edns0)
	};
	let cluster: String = parse("CLUSTER_ID")?
		.or(raw.cluster_id.clone())
		.unwrap_or("Kubernetes".to_string());
	let xds = {
		let address = validate_uri(empty_to_none(parse("XDS_ADDRESS")?).or(raw.xds_address))
			.ctx("invalid XDS_ADDRESS/config.xdsAddress")?;
		// if local_config.is_none() && address.is_none() {
		// 	anyhow::bail!("file or XDS configuration is required")
		// }
		let (namespace, gateway) = if address.is_some() {
			(
				parse("NAMESPACE")?
					.or(raw.namespace.clone())
					.ctx("NAMESPACE/config.namespace is required when XDS is configured")?,
				parse("GATEWAY")?
					.or(raw.gateway)
					.ctx("GATEWAY/config.gateway is required when XDS is configured")?,
			)
		} else {
			("default".to_string(), "default".to_string())
		};

		let tok = parse("XDS_AUTH_TOKEN")?.or(raw.xds_auth_token);
		let auth = match tok {
			None => {
				// If nothing is set, conditionally use the default if it exists
				if Path::new(&"./var/run/secrets/xds-tokens/xds-token").exists() {
					crate::control::AuthSource::Token(
						PathBuf::from("./var/run/secrets/xds-tokens/xds-token"),
						cluster.clone(),
					)
				} else {
					crate::control::AuthSource::None
				}
			},
			Some(p) if Path::new(&p).exists() => {
				// This is a file
				crate::control::AuthSource::Token(PathBuf::from(p), cluster.clone())
			},
			Some(p) => {
				anyhow::bail!("invalid XDS_AUTH_TOKEN/config.xdsAuthToken: file {p} not found")
			},
		};
		let xds_cert = parse_default(
			"XDS_ROOT_CA",
			"./var/run/secrets/xds/root-cert.pem".to_string(),
		)?;
		let xds_root_cert = if Path::new(&xds_cert).exists() {
			crate::control::RootCert::File(xds_cert.into())
		} else if xds_cert.eq("SYSTEM") {
			// handle SYSTEM special case for ca
			crate::control::RootCert::Default
		} else {
			crate::control::RootCert::Default
		};
		let headers = parse_headers("XDS_HEADER_").ctx("invalid XDS_HEADER_*")?;
		XDSConfig {
			address,
			auth,
			ca_cert: xds_root_cert,
			headers,
			namespace: namespace.into(),
			gateway: gateway.into(),
			local_config,
		}
	};
	let self_addr = if !xds.namespace.is_empty() && !xds.gateway.is_empty() {
		Some(WaypointIdentity {
			gateway: xds.gateway.clone(),
			namespace: xds.namespace.clone(),
		})
	} else {
		None
	};
	let ecc_curve = parse("ECC_CURVE")?.or(raw.ecc_curve).unwrap_or_default();
	let ca_address = validate_uri(empty_to_none(parse("CA_ADDRESS")?).or(raw.ca_address))
		.ctx("invalid CA_ADDRESS/config.caAddress")?;
	let ca = if let Some(addr) = ca_address {
		let td = parse("TRUST_DOMAIN")?
			.or(raw.trust_domain)
			.unwrap_or("cluster.local".to_string());
		let ns = parse("NAMESPACE")?
			.or(raw.namespace)
			.ctx("NAMESPACE/config.namespace is required when CA is configured")?;
		let sa = parse("SERVICE_ACCOUNT")?
			.or(raw.service_account)
			.ctx("SERVICE_ACCOUNT/config.serviceAccount is required when CA is configured")?;
		let tok = parse("CA_AUTH_TOKEN")?.or(raw.ca_auth_token);
		let auth = match tok {
			None => {
				// If nothing is set, conditionally use the default if it exists
				if Path::new(&"./var/run/secrets/tokens/istio-token").exists() {
					crate::control::AuthSource::Token(
						PathBuf::from("./var/run/secrets/tokens/istio-token"),
						cluster.clone(),
					)
				} else {
					crate::control::AuthSource::None
				}
			},
			Some(p) if Path::new(&p).exists() => {
				// This is a file
				crate::control::AuthSource::Token(PathBuf::from(p), cluster.clone())
			},
			Some(p) => {
				anyhow::bail!("invalid CA_AUTH_TOKEN/config.caAuthToken: file {p} not found")
			},
		};
		let ca_headers = parse_headers("CA_HEADER_");
		let ca_cert = parse_default(
			"CA_ROOT_CA",
			"./var/run/secrets/istio/root-cert.pem".to_string(),
		)?;
		let ca_root_cert = if Path::new(&ca_cert).exists() {
			crate::control::RootCert::File(ca_cert.into())
		} else if ca_cert.eq("SYSTEM") {
			// handle SYSTEM special case for ca
			crate::control::RootCert::Default
		} else {
			crate::control::RootCert::Default
		};
		// Build the allowed trust domains list. The local trust domain is always first.
		// ADDITIONAL_TRUST_DOMAINS is a comma-separated list of extra domains to accept.
		let mut allowed_trust_domains: Vec<Strng> = vec![td.clone().into()];
		let additional = parse("ADDITIONAL_TRUST_DOMAINS")?
			.or(raw.additional_trust_domains)
			.unwrap_or_default();
		for domain in additional.split(',') {
			let domain = domain.trim();
			if !domain.is_empty() {
				allowed_trust_domains.push(domain.into());
			}
		}
		let skip_validate_trust_domain = parse::<bool>("SKIP_VALIDATE_TRUST_DOMAIN")?
			.or(raw.skip_validate_trust_domain)
			.unwrap_or(false);
		Some(caclient::Config {
			address: addr,
			secret_ttl: parse_duration("SECRET_TTL")?.unwrap_or(Duration::from_secs(86400)),
			identity: Identity::Spiffe {
				trust_domain: td.into(),
				namespace: ns.into(),
				service_account: sa.into(),
			},
			auth,
			ca_cert: ca_root_cert,
			ca_headers: ca_headers.ctx("invalid CA_HEADER_*")?,
			allowed_trust_domains: allowed_trust_domains.into(),
			skip_validate_trust_domain,
			ecc_curve,
		})
	} else {
		None
	};

	let spiffe = raw.spiffe.and_then(|cfg| {
		cfg
			.endpoint
			.map(|endpoint| crate::control::spiffe::Config { endpoint })
	});

	let network = parse("NETWORK")?.or(raw.network).unwrap_or_default();

	// Self-identity for locality-aware load balancing.
	// Priority:
	//  1. Operator explicitly set LOCALITY -> Static. This is the one field WDS would otherwise
	//     fill in from the node, so it's the only real "override" signal. NETWORK and NODE_NAME
	//     are commonly set by istio-ambient/downward-API in normal k8s deploys and must not
	//     bypass WDS.
	//  2. POD_NAME+NAMESPACE known -> WDS. Standard k8s case: the control plane delivers our
	//     own Workload with locality derived from the node we're scheduled on.
	//  3. No pod identity but some env (NODE_NAME / NETWORK) -> Static with what we have.
	//     Covers non-pod deploys where WDS self-lookup isn't possible.
	let locality_env = parse::<String>("LOCALITY")?;
	let node_env =
		empty_to_none(Some(ENV.node_name.clone())).or_else(|| parse("NODE_NAME").ok().flatten());
	let pod_name =
		empty_to_none(Some(ENV.pod_name.clone())).or_else(|| parse("POD_NAME").ok().flatten());
	let pod_namespace =
		empty_to_none(Some(ENV.pod_namespace.clone())).or_else(|| parse("NAMESPACE").ok().flatten());

	let build_static = || types::discovery::Workload {
		name: pod_name.clone().unwrap_or_default().into(),
		namespace: pod_namespace.clone().unwrap_or_default().into(),
		network: network.clone().into(),
		node: node_env.clone().unwrap_or_default().into(),
		cluster_id: cluster.clone().into(),
		locality: locality_env
			.as_deref()
			.map(types::discovery::Locality::parse)
			.unwrap_or_default(),
		..Default::default()
	};

	let self_identity = if locality_env.is_some() {
		Some(types::discovery::SelfIdentitySource::Static(Arc::new(
			build_static(),
		)))
	} else if let (Some(name), Some(ns)) = (pod_name.clone(), pod_namespace.clone()) {
		Some(types::discovery::SelfIdentitySource::Wds {
			name: name.into(),
			namespace: ns.into(),
			cluster_id: cluster.clone().into(),
		})
	} else if node_env.is_some() || !network.is_empty() {
		Some(types::discovery::SelfIdentitySource::Static(Arc::new(
			build_static(),
		)))
	} else {
		None
	};
	let termination_min_deadline = parse_duration("CONNECTION_MIN_TERMINATION_DEADLINE")?
		.or(raw.connection_min_termination_deadline)
		.unwrap_or_default();
	let termination_max_deadline =
		parse_duration("CONNECTION_TERMINATION_DEADLINE")?.or(raw.connection_termination_deadline);
	let termination_max_deadline = match termination_max_deadline {
		Some(period) => period,
		None => match parse::<u64>("TERMINATION_GRACE_PERIOD_SECONDS")? {
			// We want our drain period to be less than Kubernetes, so we can use the last few seconds
			// to abruptly terminate anything remaining before Kubernetes SIGKILLs us.
			// We could just take the SIGKILL, but it is even more abrupt (TCP RST vs RST_STREAM/TLS close, etc)
			// Note: we do this in code instead of in configuration so that we can use downward API to expose this variable
			// if it is added to Kubernetes (https://github.com/kubernetes/kubernetes/pull/125746).
			Some(secs) => Duration::from_secs(cmp::max(
				if secs > 10 {
					secs - 5
				} else {
					// If the grace period is really low give less buffer
					secs - 1
				},
				1,
			)),
			None => Duration::from_secs(5),
		},
	};
	let termination_min_deadline = if termination_min_deadline > termination_max_deadline {
		warn!(
			"connectionMinTerminationDeadline ({termination_min_deadline:?}) exceeds connectionTerminationDeadline ({termination_max_deadline:?}); using the maximum for both"
		);
		termination_max_deadline
	} else {
		termination_min_deadline
	};
	let tracing_env = resolve_tracing_env_overrides().ctx("invalid tracing environment overrides")?;

	let mut otlp_headers = raw
		.tracing
		.as_ref()
		.map(|t| t.headers.clone())
		.unwrap_or_default();

	if let Some(env_headers) = tracing_env.headers.clone() {
		otlp_headers.extend(env_headers);
	}

	let otlp_protocol = tracing_env
		.protocol
		.or(raw.tracing.as_ref().map(|t| t.otlp_protocol))
		.unwrap_or_default();
	// Parse admin_addr from environment variable or config file
	let admin_addr = parse::<String>("ADMIN_ADDR")?
		.or(raw.admin_addr)
		.map(|addr| Address::new(ipv6_localhost_enabled, &addr))
		.transpose()
		.ctx("invalid ADMIN_ADDR/config.adminAddr")?
		.unwrap_or(Address::Localhost(ipv6_localhost_enabled, 15000));
	let admin_ui_enabled = parse::<bool>("ADMIN_UI_ENABLED")?.unwrap_or(xds.address.is_some());
	// Parse stats_addr from environment variable or config file
	let stats_addr = parse::<String>("STATS_ADDR")?
		.or(raw.stats_addr)
		.map(|addr| Address::new(ipv6_localhost_enabled, &addr))
		.transpose()
		.ctx("invalid STATS_ADDR/config.statsAddr")?
		.unwrap_or(Address::SocketAddr(SocketAddr::new(bind_wildcard, 15020)));
	// Parse readiness_addr from environment variable or config file
	let readiness_addr = parse::<String>("READINESS_ADDR")?
		.or(raw.readiness_addr)
		.map(|addr| Address::new(ipv6_localhost_enabled, &addr))
		.transpose()
		.ctx("invalid READINESS_ADDR/config.readinessAddr")?
		.unwrap_or(Address::SocketAddr(SocketAddr::new(bind_wildcard, 15021)));

	let threading_mode = if parse::<String>("THREADING_MODE")?.as_deref() == Some("thread_per_core") {
		ThreadingMode::ThreadPerCore
	} else {
		ThreadingMode::default()
	};

	let session_key = resolve_key(
		"SESSION_KEY",
		raw.session.as_ref().map(|s| &s.key),
		"config.session.key",
		Path::new(SESSION_KEY_FILE),
	)?;
	let session_key_unset = session_key.is_none();
	let session_encoder = match session_key {
		None => crate::http::sessionpersistence::Encoder::base64(),
		Some((key, _)) if key == "disabled" => crate::http::sessionpersistence::Encoder::base64(),
		Some((key, source)) => crate::http::sessionpersistence::Encoder::aes(&key)
			.with_context(|| format!("invalid session persistence key {source}"))?,
	};
	// Browser OIDC cookie crypto is core gateway runtime config, not per-policy input.
	let oidc_cookie_encoder = resolve_key(
		"OIDC_COOKIE_SECRET",
		raw.oidc.as_ref().map(|o| &o.cookie_secret),
		"config.oidc.cookieSecret",
		Path::new(OIDC_COOKIE_KEY_FILE),
	)?
	.map(|(key, source)| {
		crate::http::sessionpersistence::Encoder::aes(&key)
			.with_context(|| format!("invalid OIDC session cookie key {source}"))
	})
	.transpose()?;
	let dynamic_ca_cert_cache =
		parse_dynamic_ca_cert_cache_config(ecc_curve).ctx("invalid dynamic CA cert cache config")?;

	let model_catalog_sources = raw.model_catalog.unwrap_or_default();
	let database = raw
		.database
		.clone()
		.map(|database| normalize_database_config("config.database", database))
		.transpose()?;
	let logging_database = resolve_logging_database(
		raw.logging.as_ref().and_then(|l| l.database.as_ref()),
		database.as_ref(),
	)?;

	let mut storage_mode = raw.storage.clone().unwrap_or_default().mode;
	if parse::<bool>("UI_READ_ONLY")?.unwrap_or(false) {
		storage_mode = ConfigStoreMode::ReadOnly;
	};
	let storage = StorageConfig { mode: storage_mode };
	if storage.mode == ConfigStoreMode::Hybrid && database.is_none() {
		anyhow::bail!("config.storage.mode=hybrid requires config.database.url");
	}
	if storage.mode == ConfigStoreMode::Hybrid
		&& database.as_ref().is_some_and(|database| {
			crate::database::is_postgres_url(&database.url) && database.max_connections == Some(1)
		}) {
		anyhow::bail!(
			"config.database.maxConnections must be at least 2 for PostgreSQL hybrid storage"
		);
	}

	let hbone_defaults = agent_hbone::Config::default();
	Ok(crate::Config {
		ipv6_enabled,
		network: network.clone().into(),
		self_identity,
		admin_addr,
		admin_ui_enabled,
		stats_addr,
		readiness_addr,
		self_addr,
		xds,
		ca,
		spiffe,
		num_worker_threads: parse_worker_threads(raw.worker_threads)
			.ctx("invalid WORKER_THREADS/config.workerThreads")?,
		termination_min_deadline,
		threading_mode,
		backend: raw.backend,
		callouts: raw.callouts,
		admin_runtime_handle: None,
		budget_policy: Arc::new(crate::http::budget::BudgetPolicy::default()),
		config_reload_status: Arc::new(crate::ConfigReloadStatus::default()),
		termination_max_deadline,
		tracing: raw
			.tracing
			.clone()
			.map(|t| {
					let (otlp_endpoint, otlp_path) = normalize_tracing_endpoint(
						tracing_env.endpoint.clone().or(t.otlp_endpoint.clone()),
						t.path.clone(),
					)
					.ctx("invalid config.tracing.otlpEndpoint/config.tracing.path")?;
					let endpoint = otlp_endpoint.ctx(
						"config.tracing requires otlpEndpoint or one of OTLP_ENDPOINT, OTEL_EXPORTER_OTLP_TRACES_ENDPOINT, or OTEL_EXPORTER_OTLP_ENDPOINT",
					)?;
				Ok::<_, anyhow::Error>(trc::DeprecatedConfig {
					endpoint: Some(endpoint),
					headers: otlp_headers.clone(),
					protocol: otlp_protocol,

					fields: t
						.fields
						.clone()
						.map(|fields| {
							Ok::<_, anyhow::Error>(LoggingFields {
								remove: Arc::new(fields.remove.into_iter().collect()),
								add: Arc::new(
									fields
											.add
											.iter()
											.map(|(k, v)| {
												cel::Expression::new_strict(v)
													.ctx(format!("invalid config.tracing.fields.add.{k}"))
													.map(|v| (k.clone(), Arc::new(v)))
											})
											.collect::<Result<_, _>>()?,
								),
							})
						})
						.transpose()?
						.unwrap_or_default(),
					random_sampling: t
							.random_sampling
							.as_ref()
							.map(|c| c.0.as_str())
							.map(|expression| {
								cel::Expression::new_strict(expression)
									.ctx("invalid config.tracing.randomSampling")
							})
							.transpose()?
							.map(Arc::new),
					client_sampling: t
							.client_sampling
							.as_ref()
							.map(|c| c.0.as_str())
							.map(|expression| {
								cel::Expression::new_strict(expression)
									.ctx("invalid config.tracing.clientSampling")
							})
							.transpose()?
							.map(Arc::new),
					path: otlp_path.unwrap_or_else(|| "/v1/traces".to_string()),
				})
			})
			.transpose()
			.ctx("invalid config.tracing")?,
		metrics: telemetry::log::MetricsConfig {
			label_value_limit: parse_default(
				"METRICS_LABEL_VALUE_LIMIT",
				crate::telemetry::metrics::DEFAULT_LABEL_VALUE_LIMIT,
			)?,
			excluded_metrics: raw
				.metrics
				.as_ref()
				.map(|f| {
					f.remove
						.clone()
						.into_iter()
						.collect::<frozen_collections::FzHashSet<String>>()
				})
				.unwrap_or_default(),
			metric_fields: raw
				.metrics
				.and_then(|f| f.fields)
				.map(|fields| {
					Ok::<_, anyhow::Error>(MetricFields {
						add: Arc::new(
							fields
									.add
									.iter()
									.map(|(k, v)| {
										cel::Expression::new_strict(v)
											.ctx(format!("invalid config.metrics.fields.add.{k}"))
											.map(|v| (k.clone(), Arc::new(v)))
									})
									.collect::<Result<_, _>>()?,
						),
					})
				})
				.transpose()
				.ctx("invalid config.metrics.fields")?
				.unwrap_or_default(),
		},
		histograms: raw.histograms,
		logging: telemetry::log::Config {
			filter: raw
					.logging
					.as_ref()
					.and_then(|l| l.filter.as_ref())
					.map(|expression| {
						cel::Expression::new_strict(expression).ctx("invalid config.logging.filter")
					})
					.transpose()?
					.map(Arc::new),
			level: match raw.logging.as_ref().and_then(|l| l.level.as_ref()) {
				None => "".to_string(),
				Some(RawLoggingLevel::Single(level)) => level.to_string(),
				Some(RawLoggingLevel::List(levels)) => levels.join(","),
			},
			format: raw
				.logging
				.as_ref()
				.and_then(|l| l.format.clone())
				.unwrap_or_default(),
			database: logging_database.clone(),
			otel_attribute_names: raw.otel_attribute_names.unwrap_or_default(),
				fields: logging_fields(raw.logging.as_ref().and_then(|f| f.fields.clone()))
					.ctx("invalid config.logging.fields")?,
				standard_attributes: Arc::new(arc_swap::ArcSwap::from_pointee(
					standard_attributes(raw.standard_attributes.as_ref())
						.ctx("invalid config.standardAttributes")?,
				)),
				session: Arc::new(arc_swap::ArcSwapOption::new(
					session_attribute(raw.standard_attributes.as_ref())
						.ctx("invalid config.standardAttributes.session")?,
				)),
		},
		dns: client::Config {
			resolver_cfg,
			resolver_opts,
			max_ttl: dns.max_ttl,
		},
		proxy_metadata: crate::ProxyMetadata {
			instance_ip: ENV.instance_ip.clone(),
			pod_name: ENV.pod_name.clone(),
			pod_namespace: ENV.pod_namespace.clone(),
			node_name: ENV.node_name.clone(),
			role: ENV.role.clone(),
			node_id: ENV.node_id.clone(),
		},
		mcp: crate::McpConfig {
			session_ttl: raw
				.mcp
				.as_ref()
				.and_then(|m| m.session_ttl)
				.unwrap_or(crate::mcp::DEFAULT_SESSION_IDLE_TTL),
		},
		dynamic_ca_cert_cache,
		model_catalog: crate::ModelCatalogConfig {
			sources: model_catalog_sources,
		},
		database,
		storage,
		file_access: raw.file_access.clone().unwrap_or_default(),
		sensitive_headers,
		session_encoder,
		session_key_unset,
		oidc_cookie_encoder,
			hbone: Arc::new(agent_hbone::Config {
				h2: agent_hbone::H2Config {
					// window size: per-stream limit
					window_size: parse("HTTP2_STREAM_WINDOW_SIZE")
						.ctx("invalid HTTP2_STREAM_WINDOW_SIZE")?
						.or(raw.hbone.as_ref().and_then(|h| h.window_size))
						.unwrap_or(hbone_defaults.h2.window_size),
					// connection window size: per connection.
					// Setting this to the same value as window_size can introduce deadlocks in some applications
					// where clients do not read data on streamA until they receive data on streamB.
					// If streamA consumes the entire connection window, we enter a deadlock.
					// A 4x limit should be appropriate without introducing too much potential buffering.
					connection_window_size: parse("HTTP2_CONNECTION_WINDOW_SIZE")?
						.or(raw.hbone.as_ref().and_then(|h| h.connection_window_size))
						.unwrap_or(hbone_defaults.h2.connection_window_size),
					frame_size: parse("HTTP2_FRAME_SIZE")?
						.or(raw.hbone.as_ref().and_then(|h| h.frame_size))
						.unwrap_or(hbone_defaults.h2.frame_size),
					max_streams_per_conn: parse("POOL_MAX_STREAMS_PER_CONNECTION")?
						.or(raw.hbone.as_ref().and_then(|h| h.pool_max_streams_per_conn))
						.unwrap_or(hbone_defaults.h2.max_streams_per_conn),
				},
				pool_unused_release_timeout: parse_duration("POOL_UNUSED_RELEASE_TIMEOUT")?
					.or(
						raw
							.hbone
						.as_ref()
						.and_then(|h| h.pool_unused_release_timeout),
				)
				.unwrap_or(hbone_defaults.pool_unused_release_timeout),
		}),
	})
}

fn logging_fields(fields: Option<RawLoggingFields>) -> anyhow::Result<LoggingFields> {
	let fields = fields.unwrap_or(RawLoggingFields {
		remove: Vec::new(),
		add: Default::default(),
	});
	Ok(LoggingFields {
		remove: Arc::new(fields.remove.into_iter().collect()),
		add: Arc::new(
			fields
				.add
				.iter()
				.map(|(k, v)| {
					cel::Expression::new_strict(v)
						.ctx(format!("invalid expression for field {k}"))
						.map(|v| (k.clone(), Arc::new(v)))
				})
				.collect::<Result<_, _>>()?,
		),
	})
}

pub(crate) fn standard_attributes(
	standard_attributes: Option<&crate::RawStandardAttributes>,
) -> anyhow::Result<LoggingFields> {
	let add = [
		(
			"agentgateway.user".to_string(),
			standard_attributes
				.and_then(|attributes| attributes.user.clone())
				.unwrap_or_else(|| DEFAULT_UI_USER_ATTRIBUTE.to_string()),
		),
		(
			"agentgateway.group".to_string(),
			standard_attributes
				.and_then(|attributes| attributes.group.clone())
				.unwrap_or_else(|| DEFAULT_UI_GROUP_ATTRIBUTE.to_string()),
		),
		(
			"agentgateway.session".to_string(),
			"request.agent.session".to_string(),
		),
	];

	Ok(LoggingFields {
		remove: Arc::default(),
		add: Arc::new(
			add
				.iter()
				.map(|(k, v)| {
					cel::Expression::new_strict(v)
						.ctx(format!("invalid expression for field {k}"))
						.map(|v| (k.clone(), Arc::new(v)))
				})
				.collect::<Result<OrderedStringMap<_>, _>>()?,
		),
	})
}
pub(crate) fn session_attribute(
	standard_attributes: Option<&crate::RawStandardAttributes>,
) -> anyhow::Result<Option<Arc<cel::Expression>>> {
	let Some(session) = standard_attributes.and_then(|attributes| attributes.session.as_ref()) else {
		return Ok(None);
	};
	Ok(Some(Arc::new(cel::Expression::new_strict(session)?)))
}

#[cfg(test)]
thread_local! {
	static TEST_ENV: std::cell::RefCell<Option<std::collections::HashMap<String, String>>> =
		const { std::cell::RefCell::new(None) };
}

/// Replaces the environment seen by config parsing on the current thread until dropped, so tests
/// can cover env-driven config without mutating the process env other tests read concurrently.
#[cfg(test)]
struct TestEnv;

#[cfg(test)]
impl TestEnv {
	fn set(vars: &[(&str, &str)]) -> Self {
		let vars = vars
			.iter()
			.map(|(k, v)| (k.to_string(), v.to_string()))
			.collect();
		TEST_ENV.set(Some(vars));
		TestEnv
	}
}

#[cfg(test)]
impl Drop for TestEnv {
	fn drop(&mut self) {
		TEST_ENV.set(None);
	}
}

fn env_var(key: &str) -> Result<String, env::VarError> {
	#[cfg(test)]
	if let Some(res) = TEST_ENV.with_borrow(|vars| {
		vars
			.as_ref()
			.map(|vars| vars.get(key).cloned().ok_or(env::VarError::NotPresent))
	}) {
		return res;
	}
	env::var(key)
}

fn env_vars() -> Vec<(String, String)> {
	#[cfg(test)]
	if let Some(vars) = TEST_ENV.with_borrow(|vars| vars.clone()) {
		return vars.into_iter().collect();
	}
	env::vars().collect()
}

fn parse<T: FromStr>(env: &str) -> anyhow::Result<Option<T>>
where
	<T as FromStr>::Err: ToString,
{
	match env_var(env) {
		Ok(val) => val
			.parse()
			.map(|v| Some(v))
			.map_err(|e: <T as FromStr>::Err| {
				anyhow::anyhow!("invalid env var {}={} ({})", env, val, e.to_string())
			}),
		Err(_) => Ok(None),
	}
}

fn parse_default<T: FromStr>(env: &str, default: T) -> anyhow::Result<T>
where
	<T as FromStr>::Err: std::error::Error + Sync + Send,
{
	parse(env).map(|v| v.unwrap_or(default))
}

fn parse_duration(env: &str) -> anyhow::Result<Option<Duration>> {
	parse::<String>(env)?
		.map(|ds| {
			durfmt::parse(&ds).map_err(|e| anyhow::anyhow!("invalid env var {}={} ({})", env, ds, e))
		})
		.transpose()
}

fn parse_dynamic_ca_cert_cache_config(
	ecc_curve: crate::control::caclient::EccCurve,
) -> anyhow::Result<crate::DynamicCaCertCacheConfig> {
	let defaults = crate::DynamicCaCertCacheConfig::default();
	let ttl = parse_duration("DYNAMIC_CA_CERT_CACHE_TTL")?.unwrap_or(defaults.ttl);
	let capacity = parse::<usize>("DYNAMIC_CA_CERT_CACHE_CAPACITY")?.unwrap_or(defaults.capacity);
	if capacity == 0 {
		anyhow::bail!("invalid env var DYNAMIC_CA_CERT_CACHE_CAPACITY=0 (must be greater than 0)");
	}
	Ok(crate::DynamicCaCertCacheConfig {
		ttl,
		capacity,
		ecc_curve,
	})
}

fn parse_dynamic_backend_blocked_cidrs() -> anyhow::Result<Vec<IpNet>> {
	let mut cidrs = crate::defaults::dynamic_backend_blocked_cidrs();
	let Some(value) = parse::<String>(DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV)? else {
		return Ok(cidrs);
	};
	for cidr in value
		.split(',')
		.map(str::trim)
		.filter(|cidr| !cidr.is_empty())
	{
		cidrs.push(cidr.parse().map_err(|error| {
			anyhow::anyhow!(
				"invalid env var {DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV}={value} ({cidr}: {error})"
			)
		})?);
	}
	Ok(cidrs)
}

pub fn empty_to_none<A: AsRef<str>>(inp: Option<A>) -> Option<A> {
	if let Some(inner) = &inp
		&& inner.as_ref().is_empty()
	{
		return None;
	}
	inp
}
// tries to parse the URI so we can fail early
fn validate_uri(uri_str: Option<String>) -> anyhow::Result<Option<String>> {
	let Some(uri_str) = uri_str else {
		return Ok(uri_str);
	};
	let uri = http::Uri::try_from(&uri_str).ctx(format!("invalid URI {uri_str}"))?;
	if uri.scheme().is_none() {
		return Ok(Some("https://".to_owned() + &uri_str));
	}
	Ok(Some(uri_str))
}

/// Parse worker threads configuration, supporting both fixed numbers and percentages
fn parse_worker_threads(cfg: Option<StringOrInt>) -> anyhow::Result<usize> {
	match parse::<String>("WORKER_THREADS")?.or_else(|| cfg.map(|cfg| cfg.0)) {
		Some(value) => {
			if let Some(percent_str) = value.strip_suffix('%') {
				// Parse as percentage
				let percent: f64 = percent_str
					.parse()
					.map_err(|e| anyhow::anyhow!("invalid percentage: {}", e))?;

				if percent <= 0.0 || percent > 100.0 {
					anyhow::bail!("percentage must be between 0 and 100".to_string())
				}

				let cpu_count = get_cpu_count()?;
				// Round up, minimum of 1
				let threads = ((cpu_count as f64 * percent / 100.0).ceil() as usize).max(1);
				Ok(threads)
			} else {
				// Parse as fixed number
				value
					.parse::<usize>()
					.map_err(|e| anyhow::anyhow!("invalid number: {}", e))
			}
		},
		None => Ok(get_cpu_count()?),
	}
}

fn parse_otlp_headers(
	env_key: &str,
) -> anyhow::Result<Option<std::collections::HashMap<String, String>>> {
	match env_var(env_key) {
		Ok(raw) => {
			let s = raw.trim();
			if s.starts_with('{') {
				let map: std::collections::HashMap<String, String> = serde_json::from_str(s)
					.map_err(|e| anyhow::anyhow!("invalid {} JSON: {}", env_key, e))?;
				Ok(Some(map))
			} else {
				let mut headers = std::collections::HashMap::new();
				for pair in s.split(',') {
					let pair = pair.trim();
					if pair.is_empty() {
						continue;
					}

					let (key, value) = pair
						.split_once('=')
						.ok_or_else(|| anyhow::anyhow!("invalid {}: expected key=value format", env_key))?;
					headers.insert(key.trim().to_string(), value.trim().to_string());
				}
				Ok(Some(headers))
			}
		},
		Err(env::VarError::NotPresent) => Ok(None),
		Err(e) => Err(anyhow::anyhow!("error reading {}: {}", env_key, e)),
	}
}

fn parse_otlp_protocol(env_key: &str) -> anyhow::Result<Option<trc::Protocol>> {
	match env_var(env_key) {
		Ok(raw) => {
			let protocol = match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
				"grpc" => trc::Protocol::Grpc,
				"http" | "http/protobuf" => trc::Protocol::Http,
				"http/json" => {
					anyhow::bail!(
						"invalid env var {}={} (http/json is not supported; use grpc or http/protobuf)",
						env_key,
						raw
					)
				},
				_ => {
					anyhow::bail!(
						"invalid env var {}={} (expected grpc or http/protobuf)",
						env_key,
						raw
					)
				},
			};
			Ok(Some(protocol))
		},
		Err(env::VarError::NotPresent) => Ok(None),
		Err(e) => Err(anyhow::anyhow!("error reading {}: {}", env_key, e)),
	}
}

fn resolve_tracing_env_overrides() -> anyhow::Result<TracingEnvOverrides> {
	let endpoint = empty_to_none(parse::<String>("OTLP_ENDPOINT")?)
		.or(empty_to_none(parse::<String>(
			"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
		)?))
		.or(empty_to_none(parse::<String>(
			"OTEL_EXPORTER_OTLP_ENDPOINT",
		)?));
	let headers = parse_otlp_headers("OTLP_HEADERS")?
		.or(parse_otlp_headers("OTEL_EXPORTER_OTLP_TRACES_HEADERS")?)
		.or(parse_otlp_headers("OTEL_EXPORTER_OTLP_HEADERS")?);
	let protocol = parse_otlp_protocol("OTLP_PROTOCOL")?
		.or(parse_otlp_protocol("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")?)
		.or(parse_otlp_protocol("OTEL_EXPORTER_OTLP_PROTOCOL")?);

	Ok(TracingEnvOverrides {
		endpoint,
		headers,
		protocol,
	})
}

fn normalize_tracing_endpoint(
	endpoint: Option<String>,
	path: Option<String>,
) -> anyhow::Result<(Option<String>, Option<String>)> {
	let endpoint = validate_uri(empty_to_none(endpoint))?;
	let Some(endpoint) = endpoint else {
		return Ok((None, path));
	};

	let uri: http::Uri = endpoint
		.parse()
		.ctx(format!("invalid tracing endpoint URI {endpoint}"))?;
	let endpoint = match (uri.scheme_str(), uri.authority()) {
		(Some(scheme), Some(authority)) => format!("{scheme}://{authority}"),
		_ => endpoint,
	};
	let path = match uri.path_and_query().map(|pq| pq.as_str()) {
		Some(path_and_query) if !path_and_query.is_empty() && path_and_query != "/" => {
			Some(path_and_query.to_string())
		},
		_ => path,
	};

	Ok((Some(endpoint), path))
}

/// If the resolved config has no nameservers, fall back to defaults while
/// preserving the original resolver options. Applies the configured
/// `DnsLookupFamily` as the IP lookup strategy. When `edns0` is `Some`, it
/// overrides the resolver's EDNS0 setting; when `None`, the system-provided
/// (or default) value is preserved.
fn resolve_dns_config(
	cfg: hickory_resolver::config::ResolverConfig,
	mut opts: hickory_resolver::config::ResolverOpts,
	dns_lookup_family: DnsLookupFamily,
	ipv6_enabled: bool,
	edns0: Option<bool>,
) -> (
	hickory_resolver::config::ResolverConfig,
	hickory_resolver::config::ResolverOpts,
) {
	let resolved_cfg = if cfg.name_servers().is_empty() {
		warn!(
			"no DNS nameservers found in system config, using Google Public DNS defaults. /etc/hosts entries will still be resolved"
		);
		hickory_resolver::config::ResolverConfig::udp_and_tcp(&hickory_resolver::config::GOOGLE)
	} else {
		cfg
	};
	let nameservers: Vec<_> = resolved_cfg
		.name_servers()
		.iter()
		.map(|ns| format!("{:?}", ns))
		.collect();

	let ip_strategy = dns_lookup_family.to_lookup_strategy(ipv6_enabled);
	opts.ip_strategy = ip_strategy;
	if let Some(edns0) = edns0 {
		opts.edns0 = edns0;
	}
	info!(
		nameservers = ?nameservers,
		dns_lookup_family = ?dns_lookup_family,
		ip_strategy = ?ip_strategy,
		edns0 = opts.edns0,
		"using DNS nameservers"
	);
	(resolved_cfg, opts)
}

fn get_cpu_count() -> anyhow::Result<usize> {
	// Allow overriding the count with an env var. This can be used to pass the CPU limit on Kubernetes
	// from the downward API.
	// Note the downward API will return the total thread count ("logical cores") if no limit is set,
	// so it is really the same as num_cpus.
	// We allow num_cpus for cases its not set (not on Kubernetes, etc).
	match parse::<usize>("CPU_LIMIT")? {
		Some(limit) => Ok(limit),
		// This is *logical cores*
		None => Ok(num_cpus::get()),
	}
}

fn parse_headers(prefix: &str) -> Result<Vec<(String, String)>, anyhow::Error> {
	let mut headers = Vec::new();

	for (key, value) in env_vars() {
		let stripped_key: Option<&str> = key.strip_prefix(prefix);
		match stripped_key {
			Some(stripped_key) => {
				// Env vars are typically uppercase and often use `_` instead of `-`.
				// Normalize the suffix after `prefix` so values like
				// `CA_HEADER_AUTHORIZATION` and `CA_HEADER_X_CUSTOM_HEADER`
				// map to valid header names such as `authorization` and
				// `x-custom-header`.
				let normalized_key = stripped_key.to_ascii_lowercase().replace('_', "-");
				// attempt to parse the normalized key
				let metadata_key = http::header::HeaderName::from_str(&normalized_key)
					.map_err(|_| anyhow::anyhow!("invalid header key: {}", key))?;
				// attempt to parse the value
				http::HeaderValue::from_str(&value)
					.map_err(|_| anyhow::anyhow!("invalid header value: {}", value))?;
				headers.push((metadata_key.to_string(), value));
			},
			None => continue,
		}
	}

	Ok(headers)
}

// tokio Mutex so async tests can hold the guard across an await without tripping
// clippy::await_holding_lock (denied in CI).
#[cfg(test)]
static ENV_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
	std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

#[cfg(test)]
pub(crate) fn lock_env_for_tests() -> tokio::sync::MutexGuard<'static, ()> {
	ENV_LOCK.blocking_lock()
}

#[cfg(test)]
pub(crate) async fn lock_env_for_tests_async() -> tokio::sync::MutexGuard<'static, ()> {
	ENV_LOCK.lock().await
}

#[cfg(test)]
mod parse_headers_tests {
	use std::env;
	use std::ffi::OsString;
	use std::sync::{LazyLock, Mutex};

	use super::*;

	static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

	struct TempEnvVar {
		key: String,
		previous: Option<OsString>,
	}

	impl TempEnvVar {
		fn set(key: &str, value: &str) -> Self {
			let previous = env::var_os(key);
			unsafe {
				env::set_var(key, value);
			}
			Self {
				key: key.to_string(),
				previous,
			}
		}
	}

	impl Drop for TempEnvVar {
		fn drop(&mut self) {
			match &self.previous {
				Some(value) => unsafe {
					env::set_var(&self.key, value);
				},
				None => unsafe {
					env::remove_var(&self.key);
				},
			}
		}
	}

	#[test]
	fn test_parse_headers_valid_header_and_normalizes_name() {
		let _guard = ENV_LOCK.lock().expect("env mutex poisoned");
		let _header = TempEnvVar::set("TEST_PARSE_HEADERS_X-Test-Header", "header-value");

		let headers = parse_headers("TEST_PARSE_HEADERS_").expect("header parsing should succeed");

		assert!(headers.contains(&("x-test-header".to_string(), "header-value".to_string())));
	}

	#[test]
	fn test_parse_headers_rejects_invalid_header_key() {
		let _guard = ENV_LOCK.lock().expect("env mutex poisoned");
		let _header = TempEnvVar::set("TEST_PARSE_HEADERS_Bad@Header", "header-value");

		let err = parse_headers("TEST_PARSE_HEADERS_").expect_err("invalid header key should fail");

		assert!(
			err
				.to_string()
				.contains("invalid header key: TEST_PARSE_HEADERS_Bad@Header")
		);
	}

	#[test]
	fn test_parse_headers_rejects_invalid_header_value() {
		let _guard = ENV_LOCK.lock().expect("env mutex poisoned");
		let _header = TempEnvVar::set("TEST_PARSE_HEADERS_X-Test-Header", "bad\nvalue");

		let err = parse_headers("TEST_PARSE_HEADERS_").expect_err("invalid header value should fail");

		assert!(err.to_string().contains("invalid header value: bad\nvalue"));
	}
}

/// Where the deployer and standalone charts mount the session key, read when neither
/// `SESSION_KEY` nor `config.session.key` is set.
pub const SESSION_KEY_FILE: &str = "/var/run/secrets/agentgateway/session-key/key";
/// Where the deployer and standalone charts mount the OIDC cookie key, read when neither
/// `OIDC_COOKIE_SECRET` nor `config.oidc.cookieSecret` is set.
pub const OIDC_COOKIE_KEY_FILE: &str = "/var/run/secrets/agentgateway/oidc-cookie-key/key";

/// Returns a key and where it came from: the env var, else the config field, else the
/// well-known file if it exists.
fn resolve_key(
	env: &str,
	config: Option<&secrecy::SecretString>,
	config_field: &str,
	file: &Path,
) -> anyhow::Result<Option<(String, String)>> {
	if let Some(key) = parse::<String>(env)? {
		return Ok(Some((key.trim().to_string(), env.to_string())));
	}
	if let Some(key) = config {
		return Ok(Some((
			key.expose_secret().to_string(),
			config_field.to_string(),
		)));
	}
	match fs_err::read_to_string(file) {
		Ok(key) => Ok(Some((key.trim().to_string(), file.display().to_string()))),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(err) => Err(err.into()),
	}
}

/// Generates and persists a session key when none is configured, so MCP sessions are encrypted
/// by default. In hybrid mode the key is shared through the database; in file mode it is written
/// back to `config.session.key` in the config file.
pub async fn ensure_session_key(
	config: &mut Config,
	config_source: Option<&ConfigSource>,
	store: Option<&crate::config_store::ConfigResourceStore>,
) -> anyhow::Result<()> {
	if !config.session_key_unset {
		return Ok(());
	}
	let key = match (store, config_source) {
		(Some(store), _) => Some(store.session_key().await?),
		(None, Some(ConfigSource::File(path))) if config.storage.mode == ConfigStoreMode::File => {
			match persist_session_key(path).await {
				Ok(key) => Some(key),
				Err(err) => {
					warn!(?err, path = %path.display(), "failed to write generated session key");
					None
				},
			}
		},
		_ => None,
	};
	match key {
		Some(key) => {
			config.session_encoder =
				crate::http::sessionpersistence::Encoder::aes(&key).ctx("invalid generated session key")?;
		},
		None => warn!(
			"no session key configured; MCP session IDs are not encrypted. Set SESSION_KEY or config.session.key"
		),
	}
	Ok(())
}

async fn persist_session_key(path: &Path) -> anyhow::Result<String> {
	let key = crate::config_store::generate_session_key()?;
	let current = fs_err::tokio::read_to_string(path).await?;
	let mut document = yaml_serde_edit::YamlObject::<serde_json::Value>::parse(&current)?;
	let mut cfg = document.get().clone();
	let section = cfg
		.as_object_mut()
		.context("config file must be an object")?
		.entry("config")
		.or_insert(serde_json::Value::Null);
	if section.is_null() {
		*section = serde_json::json!({});
	}
	section
		.as_object_mut()
		.context("config.config must be an object")?
		.insert("session".to_string(), serde_json::json!({ "key": key }));
	let content = match document.set(cfg.clone()) {
		Ok(()) => document.get_string().to_owned(),
		Err(yaml_serde_edit::Error::RoundTrip) => crate::yaml::to_string(&cfg)?,
		Err(e) => return Err(e.into()),
	};
	let content = content
		.lines()
		.map(|line| {
			if line.contains(&key) {
				let indent = &line[..line.len() - line.trim_start().len()];
				format!(
					"{indent}# Auto-generated by agentgateway to encode session IDs. Changing it invalidates existing sessions.\n{line}\n"
				)
			} else {
				format!("{line}\n")
			}
		})
		.collect::<String>();
	fs_err::tokio::write(path, content).await?;
	info!(
		path = %path.display(),
		"generated a session key and wrote it to config.session.key; we recommend setting SESSION_KEY instead"
	);
	Ok(key)
}

#[cfg(test)]
mod tests {
	use std::env;
	use std::ffi::OsString;

	use super::*;

	fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
		lock_env_for_tests()
	}

	struct TempEnvVar {
		key: String,
		previous: Option<OsString>,
	}

	impl TempEnvVar {
		fn set(key: &str, value: &str) -> Self {
			let previous = env::var_os(key);
			unsafe {
				env::set_var(key, value);
			}
			Self {
				key: key.to_string(),
				previous,
			}
		}
	}

	impl Drop for TempEnvVar {
		fn drop(&mut self) {
			match &self.previous {
				Some(value) => unsafe {
					env::set_var(&self.key, value);
				},
				None => unsafe {
					env::remove_var(&self.key);
				},
			}
		}
	}

	#[test]
	fn test_parse_otlp_headers() {
		let _env_lock = lock_env();

		unsafe {
			// Test JSON format
			env::set_var(
				"TEST_OTLP_HEADERS",
				r#"{"content-type": "application/json", "x-api-key": "secret"}"#,
			);
		}
		let json_result = parse_otlp_headers("TEST_OTLP_HEADERS").unwrap().unwrap();
		assert_eq!(
			json_result.get("content-type"),
			Some(&"application/json".to_string())
		);
		assert_eq!(json_result.get("x-api-key"), Some(&"secret".to_string()));

		unsafe {
			// Test comma-delimited format
			env::set_var(
				"TEST_OTLP_HEADERS",
				"authorization=Bearer token,x-trace-id=abc123",
			);
		}
		let comma_result = parse_otlp_headers("TEST_OTLP_HEADERS").unwrap().unwrap();
		assert_eq!(
			comma_result.get("authorization"),
			Some(&"Bearer token".to_string())
		);
		assert_eq!(comma_result.get("x-trace-id"), Some(&"abc123".to_string()));

		unsafe {
			// Test error cases
			env::set_var("TEST_OTLP_HEADERS", "{invalid json");
		}
		assert!(parse_otlp_headers("TEST_OTLP_HEADERS").is_err());

		unsafe {
			env::set_var("TEST_OTLP_HEADERS", "missing_equals");
		}
		assert!(parse_otlp_headers("TEST_OTLP_HEADERS").is_err());

		unsafe {
			env::remove_var("TEST_OTLP_HEADERS");
		}

		// Test missing env var
		assert_eq!(parse_otlp_headers("NONEXISTENT_VAR").unwrap(), None);
	}

	#[test]
	fn tracing_accepts_standard_otlp_env_vars() {
		let _env = TestEnv::set(&[
			(
				"OTEL_EXPORTER_OTLP_ENDPOINT",
				"http://collector.example:4318",
			),
			("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
		]);

		let config = parse_config(
			r#"
config:
  tracing: {}
"#
			.to_string(),
			None,
		)
		.expect("config should parse");

		let tracing = config.tracing.expect("tracing config should exist");
		assert_eq!(
			tracing.endpoint.as_deref(),
			Some("http://collector.example:4318")
		);
		assert_eq!(tracing.protocol, trc::Protocol::Http);
		assert_eq!(tracing.path, "/v1/traces");
	}

	#[test]
	fn tracing_prefers_signal_specific_otlp_env_vars() {
		let _env = TestEnv::set(&[
			(
				"OTEL_EXPORTER_OTLP_ENDPOINT",
				"http://collector.example:4318",
			),
			(
				"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
				"http://traces.example:4318/custom/traces",
			),
			("OTEL_EXPORTER_OTLP_HEADERS", "authorization=general"),
			("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "authorization=traces"),
			("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
			("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "http/protobuf"),
		]);

		let config = parse_config(
			r#"
config:
  tracing: {}
"#
			.to_string(),
			None,
		)
		.expect("config should parse");

		let tracing = config.tracing.expect("tracing config should exist");
		assert_eq!(
			tracing.endpoint.as_deref(),
			Some("http://traces.example:4318")
		);
		assert_eq!(tracing.path, "/custom/traces");
		assert_eq!(
			tracing.headers.get("authorization"),
			Some(&"traces".to_string())
		);
		assert_eq!(tracing.protocol, trc::Protocol::Http);
	}

	#[test]
	fn tracing_prefers_legacy_otlp_env_vars() {
		let _env = TestEnv::set(&[
			("OTLP_ENDPOINT", "http://legacy.example:4317"),
			(
				"OTEL_EXPORTER_OTLP_ENDPOINT",
				"http://collector.example:4318",
			),
			("OTLP_HEADERS", "authorization=legacy"),
			("OTEL_EXPORTER_OTLP_HEADERS", "authorization=standard"),
			("OTLP_PROTOCOL", "grpc"),
			("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
		]);

		let config = parse_config(
			r#"
config:
  tracing: {}
"#
			.to_string(),
			None,
		)
		.expect("config should parse");

		let tracing = config.tracing.expect("tracing config should exist");
		assert_eq!(
			tracing.endpoint.as_deref(),
			Some("http://legacy.example:4317")
		);
		assert_eq!(
			tracing.headers.get("authorization"),
			Some(&"legacy".to_string())
		);
		assert_eq!(tracing.protocol, trc::Protocol::Grpc);
	}

	#[test]
	fn min_termination_deadline_clamps_to_max() {
		let _env_lock = lock_env();

		let config = parse_config(
			r#"
config:
  connectionMinTerminationDeadline: 10s
  connectionTerminationDeadline: 5s
"#
			.to_string(),
			None,
		)
		.unwrap();

		assert_eq!(config.termination_max_deadline, Duration::from_secs(5));
		assert_eq!(config.termination_min_deadline, Duration::from_secs(5));
	}

	#[test]
	fn min_termination_deadline_clamps_to_derived_max() {
		let _env_lock = lock_env();

		let config = parse_config(
			r#"
config:
  connectionMinTerminationDeadline: 10s
"#
			.to_string(),
			None,
		)
		.unwrap();

		assert_eq!(config.termination_max_deadline, Duration::from_secs(5));
		assert_eq!(config.termination_min_deadline, Duration::from_secs(5));
	}

	#[test]
	fn tracing_requires_endpoint_from_config_or_env() {
		let _env_lock = lock_env();

		let err = parse_config(
			r#"
config:
  tracing: {}
"#
			.to_string(),
			None,
		)
		.expect_err("missing tracing endpoint should fail");

		assert!(
			err
				.to_string()
				.contains("config.tracing requires otlpEndpoint"),
			"unexpected error: {err}"
		);
	}

	#[test]
	fn otel_attribute_names_defaults_to_legacy() {
		let _env_lock = lock_env();
		let config = parse_config("{}".to_string(), None).expect("config should parse");
		assert_eq!(
			config.logging.otel_attribute_names,
			crate::telemetry::semconv::OtelAttributeNames::Legacy
		);

		let config = parse_config("config:\n  otelAttributeNames: latest\n".to_string(), None)
			.expect("config should parse");
		assert_eq!(
			config.logging.otel_attribute_names,
			crate::telemetry::semconv::OtelAttributeNames::Latest
		);

		assert!(parse_config("config:\n  otelAttributeNames: Latest\n".to_string(), None).is_err());
	}

	#[test]
	fn storage_defaults_to_file_mode() {
		let _env_lock = lock_env();
		let config = parse_config("{}".to_string(), None).expect("config should parse");

		assert_eq!(config.storage.mode, ConfigStoreMode::File);
		assert!(config.database.is_none());
	}

	#[test]
	fn xds_headers_are_loaded_from_environment() {
		let _env = TestEnv::set(&[
			("XDS_ADDRESS", "http://127.0.0.1:15010"),
			("NAMESPACE", "default"),
			("GATEWAY", "agentgateway"),
			("XDS_HEADER_X_ISTIO_REVISION", "canary"),
			("XDS_HEADER_X_TENANT", "team-a"),
		]);

		let config = parse_config("{}".to_string(), None).expect("config should parse");

		assert!(
			config
				.xds
				.headers
				.contains(&("x-istio-revision".to_string(), "canary".to_string()))
		);
		assert!(
			config
				.xds
				.headers
				.contains(&("x-tenant".to_string(), "team-a".to_string()))
		);
	}

	#[test]
	fn storage_hybrid_uses_shared_database_url() {
		let _env_lock = lock_env();
		let config = parse_config(
			r#"
config:
  database:
    url: "sqlite::memory:"
  storage:
    mode: hybrid
"#
			.to_string(),
			None,
		)
		.expect("hybrid config should parse with primary database");

		assert_eq!(config.storage.mode, ConfigStoreMode::Hybrid);
		assert_eq!(
			config.database.as_ref().map(|db| db.url.as_str()),
			Some("sqlite::memory:")
		);
		assert_eq!(
			config.logging.database.as_ref().map(|db| db.url.as_str()),
			Some("sqlite::memory:")
		);
		assert_eq!(config.database.as_ref(), config.logging.database.as_ref());

		let err = parse_config(
			r#"
config:
  storage:
    mode: hybrid
"#
			.to_string(),
			None,
		)
		.expect_err("hybrid config without database should fail");

		assert!(
			err
				.to_string()
				.contains("config.storage.mode=hybrid requires config.database.url"),
			"unexpected error: {err}"
		);

		let err = parse_config(
			r#"
config:
  logging:
    database:
      url: "sqlite::memory:"
  storage:
    mode: hybrid
"#
			.to_string(),
			None,
		)
		.expect_err("hybrid config should require top-level database");

		assert!(
			err
				.to_string()
				.contains("config.storage.mode=hybrid requires config.database.url"),
			"unexpected error: {err}"
		);
	}

	#[test]
	fn primary_and_logging_databases_can_differ() {
		let _env_lock = lock_env();
		let config = parse_config(
			r#"
config:
  database:
    url: "postgres://config.example/database"
    maxConnections: 7
  logging:
    database:
      url: "postgres://logs.example/database"
      maxConnections: 11
  storage:
    mode: hybrid
"#
			.to_string(),
			None,
		)
		.expect("config should preserve both databases");

		let database = config.database.as_ref().expect("primary database");
		let logging_database = config.logging.database.as_ref().expect("logging database");
		assert_eq!(database.url, "postgres://config.example/database");
		assert_eq!(database.max_connections, Some(7));
		assert_eq!(logging_database.url, "postgres://logs.example/database");
		assert_eq!(logging_database.max_connections, Some(11));
		assert_ne!(database, logging_database);
	}

	#[test]
	fn legacy_logging_database_does_not_become_primary_database() {
		let _env_lock = lock_env();
		let config = parse_config(
			r#"
config:
  logging:
    database:
      url: "sqlite::memory:"
"#
			.to_string(),
			None,
		)
		.expect("legacy logging database should parse");

		assert!(config.database.is_none());
		assert_eq!(
			config.logging.database.as_ref().map(|db| db.url.as_str()),
			Some("sqlite::memory:")
		);
	}

	const PRIMARY: &str = "postgres://config.example/database";
	const LOGS: &str = "postgres://logs.example/database";

	/// How `config.logging.database` resolves; `config` is the `config:` section in YAML flow style.
	/// `expected` is the resulting request log database (url, maxConnections), or None for no store.
	#[rstest::rstest]
	// enabled: false turns the store off, ignoring (and not validating) its other settings.
	#[case::disabled_with_url(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {enabled: false, url: "postgres://logs.example/database", maxConnections: 3}}}"#,
		None
	)]
	#[case::disabled_without_url(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {enabled: false}}}"#,
		None
	)]
	#[case::disabled_ignores_invalid_settings(
		r#"{logging: {database: {enabled: false, url: "", maxConnections: 0}}}"#,
		None
	)]
	// An explicit url is used as is, whether enabled is unset or true.
	#[case::explicit_url(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {url: "postgres://logs.example/database", maxConnections: 3}}}"#,
		Some((LOGS, Some(3)))
	)]
	#[case::explicit_url_enabled(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {enabled: true, url: "postgres://logs.example/database", maxConnections: 3}}}"#,
		Some((LOGS, Some(3)))
	)]
	#[case::explicit_url_without_primary(
		r#"{logging: {database: {url: "sqlite::memory:"}}}"#,
		Some(("sqlite::memory:", None))
	)]
	#[case::explicit_credentials(
		r#"{logging: {database: {url: "postgres://logs.example/database", username: user, password: pw}}}"#,
		Some(("postgres://logs.example/database?user=user&password=pw", None))
	)]
	// Without a url, the store falls back to the primary database, however the block is written.
	#[case::fallback_missing(
		r#"{database: {url: "postgres://config.example/database"}}"#,
		Some((PRIMARY, None))
	)]
	#[case::fallback_bare_key(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: }}"#,
		Some((PRIMARY, None))
	)]
	#[case::fallback_null(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: null}}"#,
		Some((PRIMARY, None))
	)]
	#[case::fallback_empty(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {}}}"#,
		Some((PRIMARY, None))
	)]
	#[case::fallback_enabled(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {enabled: true}}}"#,
		Some((PRIMARY, None))
	)]
	#[case::fallback_null_max_connections(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {maxConnections: null}}}"#,
		Some((PRIMARY, None))
	)]
	// With nothing to fall back to, an unset enabled means no store.
	#[case::no_database_bare_key(r#"{logging: {database: }}"#, None)]
	#[case::no_database_empty(r#"{logging: {database: {}}}"#, None)]
	// Surrounding whitespace is trimmed: a leading space must not defeat postgres:// detection, and
	// a trailing newline (common in file-backed Secrets) keeps working.
	#[case::trims_primary_url(
		r#"{database: {url: " postgres://config.example/database"}}"#,
		Some((PRIMARY, None))
	)]
	#[case::trims_logging_url(
		r#"{logging: {database: {url: "postgres://logs.example/database\n"}}}"#,
		Some((LOGS, None))
	)]
	fn logging_database_resolves(
		#[case] config: &str,
		#[case] expected: Option<(&str, Option<u32>)>,
	) {
		let _env_lock = lock_env();
		let config = parse_config(format!("config: {config}"), None).expect("config should parse");
		let resolved = config
			.logging
			.database
			.as_ref()
			.map(|db| (db.url.as_str(), db.max_connections));
		assert_eq!(resolved, expected);
		// Falling back reuses the primary settings exactly, so run.rs shares its pool.
		if expected.is_some_and(|(url, _)| url == PRIMARY) {
			assert_eq!(config.logging.database, config.database);
		}
	}

	/// Database settings that fail to parse; `config` is the `config:` section in YAML flow style.
	#[rstest::rstest]
	#[case::blank_primary_url(r#"{database: {url: "  "}}"#, "config.database.url must not be empty")]
	#[case::blank_logging_url(
		r#"{logging: {database: {url: ""}}}"#,
		"config.logging.database.url must not be empty"
	)]
	#[case::zero_primary_pool(
		r#"{database: {url: "sqlite::memory:", maxConnections: 0}}"#,
		"config.database.maxConnections must be greater than zero"
	)]
	#[case::zero_logging_pool(
		r#"{logging: {database: {url: "sqlite::memory:", maxConnections: 0}}}"#,
		"config.logging.database.maxConnections must be greater than zero"
	)]
	#[case::postgres_hybrid_pool_too_small(
		r#"{database: {url: "postgres://database.example/database", maxConnections: 1}, storage: {mode: hybrid}}"#,
		"maxConnections must be at least 2 for PostgreSQL hybrid storage"
	)]
	#[case::username_without_url(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {username: secret}}}"#,
		"config.logging.database.username requires config.logging.database.url"
	)]
	#[case::password_without_username(
		r#"{database: {url: "postgres://config.example/database", password: secret}}"#,
		"config.database.password requires config.database.username"
	)]
	#[case::credentials_with_url_username(
		r#"{database: {url: "postgres://secret@config.example/database", username: secret}}"#,
		"config.database.username cannot be set when config.database.url contains a username or password"
	)]
	#[case::credentials_with_url_query_password(
		r#"{logging: {database: {url: "postgres://logs.example/database?sslmode=require&password=secret", username: secret}}}"#,
		"config.logging.database.username cannot be set when config.logging.database.url contains a username or password"
	)]
	// maxConnections without a url would open a second pool to the primary database.
	#[case::max_connections_without_url(
		r#"{database: {url: "postgres://config.example/database"}, logging: {database: {maxConnections: 3}}}"#,
		"config.logging.database.maxConnections requires config.logging.database.url"
	)]
	#[case::enabled_without_any_database(
		r#"{logging: {database: {enabled: true}}}"#,
		"config.logging.database.enabled=true requires config.logging.database.url or config.database.url"
	)]
	// A malformed value is reported as that field's type error, in any key order and even when the
	// store is disabled.
	#[case::malformed_max_connections(
		r#"{logging: {database: {url: "postgres://logs.example/database", maxConnections: many}}}"#,
		"maxConnections: invalid type"
	)]
	#[case::malformed_max_connections_first(
		r#"{logging: {database: {maxConnections: many, url: "postgres://logs.example/database"}}}"#,
		"maxConnections: invalid type"
	)]
	#[case::malformed_max_connections_disabled(
		r#"{logging: {database: {enabled: false, maxConnections: many}}}"#,
		"maxConnections: invalid type"
	)]
	fn database_config_rejected(#[case] config: &str, #[case] expected_err: &str) {
		let _env_lock = lock_env();
		let err = parse_config(format!("config: {config}"), None).expect_err("config should fail");
		let err = format!("{err:#}");
		assert!(err.contains(expected_err), "{err}");
		assert!(!err.contains("secret"), "{err}");
	}

	#[test]
	fn database_settings_from_files() {
		let _env_lock = lock_env();
		let credential = r#"a b+c@d/e#f%g:h?i&j=k%20'"\$[]{}|é"#;
		let dir = tempfile::tempdir().unwrap();
		let url_file = dir.path().join("url");
		let credential_file = dir.path().join("credential");
		fs_err::write(&url_file, " postgres://db.example/database\n").unwrap();
		fs_err::write(&credential_file, format!("{credential}\n")).unwrap();
		let config = parse_config(
			format!(
				"config: {{database: {{url: {{file: {url_file:?}}}, username: {{file: {credential_file:?}}}, password: {{file: {credential_file:?}}}}}, logging: {{database: {{enabled: true}}}}}}"
			),
			None,
		)
		.expect("config should parse");
		// Request logs fall back to the resolved settings.
		assert_eq!(config.logging.database, config.database);

		let options: sqlx::postgres::PgConnectOptions = config.database.unwrap().url.parse().unwrap();
		assert_eq!(options.get_host(), "db.example");
		assert_eq!(options.get_username(), credential);
		// sqlx has no password getter.
		let url = sqlx::ConnectOptions::to_url_lossy(&options);
		let password = percent_encoding::percent_decode_str(url.password().unwrap());
		assert_eq!(password.decode_utf8().unwrap(), credential);
	}

	#[test]
	fn database_username_for_unix_socket() {
		let _env_lock = lock_env();
		let config = parse_config(
			r#"config: {database: {url: "postgres:///database?host=/run/postgresql", username: user}}"#
				.to_string(),
			None,
		)
		.expect("config should parse");
		assert_eq!(
			config.database.unwrap().url,
			"postgres:///database?host=/run/postgresql&user=user"
		);
	}

	#[rstest::rstest]
	#[case::missing(None)]
	#[case::blank(Some(" \n"))]
	fn database_url_file_rejected(#[case] contents: Option<&str>) {
		let _env_lock = lock_env();
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("url");
		if let Some(contents) = contents {
			fs_err::write(&file, contents).unwrap();
		}
		let err = parse_config(
			format!("config: {{database: {{url: {{file: {file:?}}}}}}}"),
			None,
		)
		.expect_err("config should fail")
		.to_string();
		assert!(err.contains("config.database.url"), "{err}");
		assert!(err.contains(&file.display().to_string()), "{err}");
	}

	#[test]
	fn database_credentials_are_redacted() {
		let yaml = r#"config: {database: {url: "postgres://db.example/database", username: secret-user, password: secret-password}}"#;
		let raw: NestedRawConfig = serdes::yaml::from_str(yaml).unwrap();
		let _env_lock = lock_env();
		let config = parse_config(yaml.to_string(), None).expect("config should parse");
		assert!(config.database.as_ref().unwrap().url.contains("secret"));
		for dumped in [
			format!("{raw:?}"),
			format!("{config:?}"),
			serdes::yaml::to_string(&config).unwrap(),
		] {
			assert!(!dumped.contains("secret-"), "{dumped}");
		}
	}

	#[test]
	fn logging_database_url_is_redacted() {
		let _env_lock = lock_env();
		let config = parse_config(
			r#"config: {logging: {database: {url: "postgres://user:secret@logs.example/database"}}}"#
				.to_string(),
			None,
		)
		.expect("config should parse");
		let dumped = serde_json::to_string(&config.logging).expect("logging config serializes");
		assert!(
			!dumped.contains("secret"),
			"url should be redacted: {dumped}"
		);
	}

	#[test]
	fn dynamic_ca_cert_cache_uses_defaults_without_env() {
		let _env_lock = lock_env();
		let defaults = crate::DynamicCaCertCacheConfig::default();

		let config = parse_config("{}".to_string(), None).expect("config should parse");

		assert_eq!(config.dynamic_ca_cert_cache, defaults);
	}

	#[test]
	fn dynamic_ca_cert_cache_uses_config_env_overrides() {
		let _env = TestEnv::set(&[
			("DYNAMIC_CA_CERT_CACHE_TTL", "2m"),
			("DYNAMIC_CA_CERT_CACHE_CAPACITY", "17"),
		]);

		let config = parse_config("{}".to_string(), None).expect("config should parse");

		assert_eq!(config.dynamic_ca_cert_cache.ttl, Duration::from_secs(120));
		assert_eq!(config.dynamic_ca_cert_cache.capacity, 17);
	}

	#[test]
	fn dynamic_ca_cert_cache_rejects_zero_capacity() {
		let _env = TestEnv::set(&[("DYNAMIC_CA_CERT_CACHE_CAPACITY", "0")]);

		let err = parse_config("{}".to_string(), None).expect_err("zero capacity should fail");

		assert!(
			err
				.to_string()
				.contains("invalid env var DYNAMIC_CA_CERT_CACHE_CAPACITY=0 (must be greater than 0)"),
			"unexpected error: {err}"
		);
	}

	#[test]
	fn dynamic_backend_blocked_cidrs_use_defaults_and_env_additions() {
		{
			let _env = TestEnv::set(&[(DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV, "10.0.0.0/8, fd42::/16")]);
			let config = parse_config("{}".to_string(), None).expect("config should parse");
			for ip in ["127.0.0.1", "fd00:ec2::254", "10.1.2.3", "fd42::123"] {
				let ip = ip.parse::<std::net::IpAddr>().unwrap();
				assert!(
					config
						.backend
						.dynamic_backend_blocked_cidrs
						.iter()
						.any(|cidr| cidr.contains(&ip))
				);
			}
		}

		let _env = TestEnv::set(&[(DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV, "not-a-cidr")]);
		let error = parse_config("{}".to_string(), None).expect_err("invalid CIDR should fail");
		assert!(
			error
				.to_string()
				.contains(DYNAMIC_BACKEND_BLOCKED_CIDRS_ENV)
		);
	}

	#[test]
	fn session_key_env_overrides_inline_session_config() {
		let env_key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
		let inline_key = "f1e1d1c1b1a1918171615141312111000f0e0d0c0b0a09080706050403020100";
		let _env = TestEnv::set(&[("SESSION_KEY", env_key)]);

		let config = parse_config(
			format!(
				r#"
config:
  session:
    key: "{inline_key}"
"#
			),
			None,
		)
		.expect("config should parse");

		let state = crate::http::sessionpersistence::SessionState::HTTP(
			crate::http::sessionpersistence::HTTPSessionState {
				backend: "127.0.0.1:8080".parse().expect("socket addr"),
			},
		);
		let encoded = state.encode(&config.session_encoder).expect("encode state");

		let env_encoder =
			crate::http::sessionpersistence::Encoder::aes(env_key).expect("encoder from env");
		let inline_encoder =
			crate::http::sessionpersistence::Encoder::aes(inline_key).expect("inline encoder");

		assert!(crate::http::sessionpersistence::SessionState::decode(&encoded, &env_encoder).is_ok());
		assert!(
			crate::http::sessionpersistence::SessionState::decode(&encoded, &inline_encoder).is_err()
		);
	}

	#[test]
	fn expands_environment_variables_in_config() {
		let _env_lock = lock_env();
		let _network = TempEnvVar::set("TEST_EXPAND_NETWORK", "expanded-network");

		let config = parse_config(
			r#"
config:
  network: "${TEST_EXPAND_NETWORK}"
"#
			.to_string(),
			None,
		)
		.expect("config should parse");

		assert_eq!(config.network.as_str(), "expanded-network");
	}

	#[test]
	fn expands_environment_variables_with_default_values() {
		let _env_lock = lock_env();
		unsafe {
			env::remove_var("TEST_EXPAND_UNSET");
		}

		let config = parse_config(
			r#"
config:
  network: "${TEST_EXPAND_UNSET:-fallback-network}"
"#
			.to_string(),
			None,
		)
		.expect("config should parse");

		assert_eq!(config.network.as_str(), "fallback-network");
	}

	#[test]
	fn does_not_expand_schema_comment() {
		let _env_lock = lock_env();

		// The schema comment contains a `$schema` token that must not be treated as a variable.
		let config = parse_config(
			r#"# yaml-language-server: $schema=https://example.com/schema.json
config:
  network: "static-network"
"#
			.to_string(),
			None,
		)
		.expect("config with schema comment should parse");

		assert_eq!(config.network.as_str(), "static-network");
	}

	#[test]
	fn errors_on_unset_environment_variable() {
		let _env_lock = lock_env();
		unsafe {
			env::remove_var("TEST_EXPAND_MISSING");
		}

		let err = parse_config(
			r#"
config:
  network: "${TEST_EXPAND_MISSING}"
"#
			.to_string(),
			None,
		)
		.expect_err("unset variable should fail expansion");

		assert!(
			err.to_string().contains("environment variable not found"),
			"unexpected error: {err}"
		);
	}

	#[test]
	fn resolve_dns_config_uses_defaults_when_nameservers_empty() {
		let empty_cfg = hickory_resolver::config::ResolverConfig::from_parts(None, vec![], vec![]);
		let mut custom_opts = hickory_resolver::config::ResolverOpts::default();
		custom_opts.ndots = 42;

		let (resolved_cfg, resolved_opts) = resolve_dns_config(
			empty_cfg,
			custom_opts,
			DnsLookupFamily::default(),
			true,
			None,
		);

		assert!(
			!resolved_cfg.name_servers().is_empty(),
			"should fall back to default config with nameservers"
		);
		assert_eq!(resolved_opts.ndots, 42, "should preserve original opts");
	}

	#[test]
	fn resolve_dns_config_keeps_valid_config() {
		let valid_cfg =
			hickory_resolver::config::ResolverConfig::udp_and_tcp(&hickory_resolver::config::GOOGLE);
		let mut custom_opts = hickory_resolver::config::ResolverOpts::default();
		custom_opts.ndots = 7;

		let original_count = valid_cfg.name_servers().len();
		let (resolved_cfg, resolved_opts) = resolve_dns_config(
			valid_cfg,
			custom_opts,
			DnsLookupFamily::default(),
			true,
			None,
		);

		assert_eq!(
			resolved_cfg.name_servers().len(),
			original_count,
			"should keep original nameservers"
		);
		assert_eq!(resolved_opts.ndots, 7, "should preserve original opts");
	}

	#[rstest::rstest]
	#[case(
		DnsLookupFamily::V4Only,
		true,
		hickory_resolver::config::LookupIpStrategy::Ipv4Only
	)]
	#[case(
		DnsLookupFamily::V6Only,
		false,
		hickory_resolver::config::LookupIpStrategy::Ipv6Only
	)]
	#[case(
		DnsLookupFamily::Auto,
		false,
		hickory_resolver::config::LookupIpStrategy::Ipv4Only
	)]
	#[case(
		DnsLookupFamily::Auto,
		true,
		hickory_resolver::config::LookupIpStrategy::Ipv4thenIpv6
	)]
	fn resolve_dns_config_ip_strategy(
		#[case] family: DnsLookupFamily,
		#[case] ipv6_enabled: bool,
		#[case] expected: hickory_resolver::config::LookupIpStrategy,
	) {
		let cfg = hickory_resolver::config::ResolverConfig::default();
		let opts = hickory_resolver::config::ResolverOpts::default();

		let (_, resolved_opts) = resolve_dns_config(cfg, opts, family, ipv6_enabled, None);

		assert_eq!(resolved_opts.ip_strategy, expected);
	}

	#[rstest::rstest]
	#[case(false, None, false)]
	#[case(false, Some(true), true)]
	#[case(true, Some(false), false)]
	fn resolve_dns_config_edns0(
		#[case] initial_edns0: bool,
		#[case] edns0_param: Option<bool>,
		#[case] expected: bool,
	) {
		let cfg = hickory_resolver::config::ResolverConfig::default();
		let mut opts = hickory_resolver::config::ResolverOpts::default();
		opts.edns0 = initial_edns0;

		let (_, resolved_opts) =
			resolve_dns_config(cfg, opts, DnsLookupFamily::default(), true, edns0_param);

		assert_eq!(resolved_opts.edns0, expected);
	}

	#[test]
	fn session_key_env_enables_aes_session_encoder() {
		let session_key = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
		let _env = TestEnv::set(&[("SESSION_KEY", session_key)]);

		let config = parse_config("{}".to_string(), None).expect("config should parse");
		assert!(matches!(
			config.session_encoder,
			crate::http::sessionpersistence::Encoder::Aes(_)
		));
	}

	/// Both charts mount their key Secrets at the paths the proxy reads by default. Check what they
	/// render, so the two cannot drift.
	#[test]
	fn charts_mount_keys_at_well_known_paths() {
		for rendered in [
			include_str!("../../../controller/test/deployer/testdata/agentgateway-out.yaml"),
			include_str!(
				"../../../controller/test/helm/testdata/agentgateway-standalone/session-and-oidc-keys.golden"
			),
		] {
			for file in [SESSION_KEY_FILE, OIDC_COOKIE_KEY_FILE] {
				let (dir, item) = file.rsplit_once('/').unwrap();
				assert!(rendered.contains(&format!("mountPath: {dir}")), "{file}");
				assert!(rendered.contains(&format!("path: {item}")), "{file}");
			}
		}
	}

	#[test]
	fn resolve_key_precedence() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("key");
		let config = secrecy::SecretString::from("from-config");
		let _env = TestEnv::set(&[]);

		assert_eq!(
			resolve_key("TEST_KEY", None, "config.key", &file).unwrap(),
			None
		);
		fs_err::write(&file, "from-file\n").unwrap();
		assert_eq!(
			resolve_key("TEST_KEY", None, "config.key", &file).unwrap(),
			Some(("from-file".to_string(), file.display().to_string()))
		);
		assert_eq!(
			resolve_key("TEST_KEY", Some(&config), "config.key", &file).unwrap(),
			Some(("from-config".to_string(), "config.key".to_string()))
		);
		let _env = TestEnv::set(&[("TEST_KEY", " from-env ")]);
		assert_eq!(
			resolve_key("TEST_KEY", Some(&config), "config.key", &file).unwrap(),
			Some(("from-env".to_string(), "TEST_KEY".to_string()))
		);
	}

	#[test]
	fn spiffe_disabled_without_endpoint() {
		let _env = lock_env();
		let config = parse_config("{}".to_string(), None).expect("config should parse");
		assert!(
			config.spiffe.is_none(),
			"SPIFFE must be disabled when no socket is configured"
		);
	}

	#[test]
	fn spiffe_enabled_from_raw_endpoint_field() {
		let _env = lock_env();
		let config = parse_config(
			"config:\n  spiffe:\n    endpoint: unix:///run/spire/agent.sock\n".to_string(),
			None,
		)
		.expect("config should parse");
		let spiffe = config
			.spiffe
			.expect("spiffe.endpoint should enable the SPIFFE Workload API");
		assert_eq!(spiffe.endpoint, "unix:///run/spire/agent.sock");
	}

	#[rstest::rstest]
	#[case::verified(serde_json::json!({"email_verified": true}), "a@example.com")]
	#[case::unset(serde_json::json!({}), "a@example.com")]
	#[case::unverified(serde_json::json!({"email_verified": false}), "id")]
	#[case::unverified_string(serde_json::json!({"email_verified": "false"}), "id")]
	fn default_user_skips_unverified_email(
		#[case] claims: serde_json::Value,
		#[case] expected: &str,
	) {
		let mut inner = claims.as_object().unwrap().clone();
		inner.insert("sub".into(), "id".into());
		inner.insert("email".into(), "a@example.com".into());
		let mut req = ::http::Request::new(crate::http::Body::empty());
		req.extensions_mut().insert(crate::http::jwt::Claims {
			inner,
			..Default::default()
		});
		let user = cel::Expression::new_strict(DEFAULT_UI_USER_ATTRIBUTE).unwrap();
		let executor = cel::Executor::new_request(&req);
		assert_eq!(executor.eval(&user).unwrap().json().unwrap(), expected);
	}
}
