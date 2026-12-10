// Originally derived from https://github.com/istio/ztunnel (Apache 2.0 licensed)

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::drain::DrainWatcher;
use agent_core::version::BuildInfo;
use agent_core::{signal, telemetry};
use agent_http::{Body, RawBody};
use axum::Router;
use axum::extract::State as AxumState;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{AUTHORIZATION, CONTENT_LENGTH};
use http::{HeaderName, Method};
use hyper::header::{CONTENT_TYPE, HeaderValue};
use tokio::runtime::Handle;
use tokio::time;
use tower::ServiceExt;
use tower_http::cors::CorsLayer;
use tracing::{info, warn};
use tracing_subscriber::filter;

use super::hyper_helpers::Server;
use crate::Config;
type Request = ::http::Request<RawBody>;
type Response = ::http::Response<RawBody>;

fn plaintext_response(code: hyper::StatusCode, body: String) -> Response {
	super::hyper_helpers::plaintext_response(code, body).map(Body::into_boxed)
}
#[cfg(test)]
#[path = "admin_tests.rs"]
mod tests;

// Constants for pprof profiling
#[cfg(target_os = "linux")]
const PPROF_DEFAULT_SECONDS: u64 = 10;
#[cfg(target_os = "linux")]
const PPROF_MIN_SECONDS: u64 = 1;
#[cfg(target_os = "linux")]
const PPROF_MAX_SECONDS: u64 = 300;
const TRACE_FOLLOW_DEFAULT_DURATION: Duration = Duration::from_secs(5);
const TRACE_FOLLOW_MAX_DURATION: Duration = Duration::from_secs(60 * 60);
// Default matches Go's CPU profiler. Higher rates severely under-report on a
// multi-core-busy process: SIGPROF is non-queuing, so expirations coalesce, and
// pprof-rs's handler serializes all threads through one lock and drops samples
// that arrive while it is held.
#[cfg(target_os = "linux")]
const PPROF_DEFAULT_FREQUENCY: i32 = 100;
#[cfg(target_os = "linux")]
const PPROF_MIN_FREQUENCY: i32 = 1;
#[cfg(target_os = "linux")]
const PPROF_MAX_FREQUENCY: i32 = 1000;

struct AdminError(anyhow::Error);

impl IntoResponse for AdminError {
	fn into_response(self) -> axum::response::Response {
		plaintext_response(hyper::StatusCode::INTERNAL_SERVER_ERROR, self.0.to_string()).into_response()
	}
}

impl<E> From<E> for AdminError
where
	E: Into<anyhow::Error>,
{
	fn from(error: E) -> Self {
		Self(error.into())
	}
}

#[derive(Clone)]
struct AdminState {
	stores: crate::store::Stores,
	resource_manager: crate::resource_manager::ResourceManager,
	config: Arc<Config>,
	model_catalog: Arc<crate::llm::catalog::ModelCatalog>,
	config_resource_store: Option<crate::config_store::ConfigResourceStore>,
	shutdown_trigger: signal::ShutdownTrigger,
	#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
	dataplane_handle: Handle,
}

pub struct Service {
	s: Server<AdminService>,
	service: AdminService,
}

#[derive(Clone)]
pub struct AdminService {
	router: Router,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDump {
	#[serde(flatten)]
	stores: crate::store::Stores,
	version: BuildInfo,
	config: Arc<Config>,
}

#[derive(serde::Serialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct CertDump {
	// Not available via Envoy, but still useful.
	pem: String,
	serial_number: String,
	valid_from: String,
	expiration_time: String,
}

impl Service {
	#[allow(clippy::too_many_arguments)]
	pub async fn new(
		config: Arc<Config>,
		model_catalog: Arc<crate::llm::catalog::ModelCatalog>,
		config_resource_store: Option<crate::config_store::ConfigResourceStore>,
		stores: crate::store::Stores,
		resource_manager: crate::resource_manager::ResourceManager,
		shutdown_trigger: signal::ShutdownTrigger,
		drain_rx: DrainWatcher,
		dataplane_handle: Handle,
		ui_assets: &'static include_dir::Dir<'static>,
	) -> anyhow::Result<Self> {
		let state = Arc::new(AdminState {
			config,
			model_catalog,
			config_resource_store,
			stores,
			resource_manager,
			shutdown_trigger,
			dataplane_handle,
		});
		let service = AdminService {
			router: admin_router(state.clone(), ui_assets),
		};
		Server::<AdminService>::bind(
			"admin",
			state.config.admin_addr.clone(),
			drain_rx,
			service.clone(),
		)
		.await
		.map(|s| Service { s, service })
	}

	pub fn address(&self) -> Option<SocketAddr> {
		self.s.address()
	}

	pub fn service(&self) -> AdminService {
		self.service.clone()
	}

	pub fn spawn(self) {
		self.s.spawn(move |service, req| async move {
			let mut req = req.map(agent_http::Body::new);
			req.extensions_mut().insert(crate::ui::AdminListener);
			Ok(service.handle(req).await)
		})
	}
}

impl fmt::Debug for AdminService {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("AdminService").finish_non_exhaustive()
	}
}

impl AdminService {
	pub async fn handle(&self, req: agent_http::Request) -> agent_http::Response {
		self
			.router
			.clone()
			.oneshot(req.map(Body::into_boxed))
			.await
			.unwrap_or_else(|never| match never {})
			.map(Body::new)
	}
}

fn admin_router(state: Arc<AdminState>, ui_assets: &'static include_dir::Dir<'static>) -> Router {
	let router = Router::new();
	#[cfg(target_os = "linux")]
	let router = router.route("/debug/pprof/profile", get(handle_pprof));
	let router = router
		.route("/debug/pprof/heap", get(handle_heap_pprof))
		.route("/memory", get(handle_memory))
		.route("/quitquitquit", post(handle_server_shutdown))
		.route("/debug/tasks", get(handle_tokio_tasks))
		.route("/debug/trace", post(handle_debug_trace))
		.route("/config_dump", get(handle_config_dump))
		.route("/logging", post(handle_logging))
		.with_state(state.clone());

	let router = router.merge(crate::ui::router(
		state.config.clone(),
		state.model_catalog.clone(),
		state.config_resource_store.clone(),
		state.resource_manager.clone(),
		ui_assets,
	));

	router.layer(add_cors_layer())
}

fn add_cors_layer() -> CorsLayer {
	CorsLayer::new()
		.allow_origin(
			[
				"http://0.0.0.0:3000",
				"http://localhost:3000",
				"http://127.0.0.1:3000",
				"http://0.0.0.0:19000",
				"http://127.0.0.1:19000",
				"http://localhost:19000",
			]
			.map(|origin| origin.parse::<HeaderValue>().unwrap()),
		)
		.allow_headers([
			CONTENT_TYPE,
			AUTHORIZATION,
			HeaderName::from_static("x-requested-with"),
			http::header::IF_MATCH,
			http::header::IF_NONE_MATCH,
		])
		.allow_methods([
			Method::GET,
			Method::POST,
			Method::PUT,
			Method::DELETE,
			Method::OPTIONS,
		])
		.allow_credentials(true)
		.expose_headers([CONTENT_TYPE, CONTENT_LENGTH])
		.max_age(Duration::from_secs(3600))
}

pub(crate) async fn handle_dashboard(_req: Request) -> Response {
	dashboard("")
}

/// The admin index page, with `notice` HTML above the endpoint list.
pub(crate) fn dashboard(notice: &str) -> Response {
	let mut apis = vec![
		(
			"memory",
			"Shows memory use for agentgateway and its allocator.",
		),
		("quitquitquit", "Send a POST to shut down agentgateway."),
		(
			"config_dump",
			"Shows the config agentgateway is running, as JSON.",
		),
		(
			"logging",
			"Send a POST to list log levels. Add <code>?level=debug</code> to change them.",
		),
	];
	// The CPU profile route only exists on Linux; elsewhere it's listed as unavailable.
	let profile = (
		"debug/pprof/profile",
		"Records a CPU profile. Set the length with <code>?seconds=N</code> (1-300, default 10) \
		and the sample rate with <code>?frequency=N</code> (1-1000 Hz, default 100).",
	);
	let mut unavailable = Vec::new();
	if cfg!(target_os = "linux") {
		apis.insert(0, profile);
	} else {
		unavailable.push((
			profile.0,
			"Records a CPU profile. Only available when agentgateway runs on Linux.",
		));
	}
	// Heap profiling matches the allocator setup in agentgateway-app: Linux, except musl on aarch64.
	let heap = (
		"debug/pprof/heap",
		"Downloads a heap profile you can open with pprof.",
	);
	if cfg!(all(
		target_os = "linux",
		not(all(target_env = "musl", target_arch = "aarch64"))
	)) {
		apis.insert(1, heap);
	} else {
		unavailable.push((
			heap.0,
			"Downloads a heap profile. Not available in this build of agentgateway.",
		));
	}

	let mut api_rows = String::new();

	for (path, description) in apis {
		// POST-only routes get no link, since a GET returns 405.
		let endpoint = if matches!(path, "quitquitquit" | "logging") {
			format!("/{path}")
		} else {
			format!("<a href=\"/{path}\">/{path}</a>")
		};
		api_rows.push_str(&format!(
			"<tr><td class=\"home-data\">{endpoint}</td><td class=\"home-data\">{description}</td></tr>\n"
		));
	}
	let unavailable = if unavailable.is_empty() {
		String::new()
	} else {
		let rows: String = unavailable
			.into_iter()
			.map(|(path, description)| {
				format!(
					"<tr><td class=\"home-data\">/{path}</td><td class=\"home-data\">{description}</td></tr>"
				)
			})
			.collect();
		format!(
			"<h3>Not available in this agentgateway build</h3><table class=\"home-table\"><thead><tr>\
			<th class=\"home-data\">Endpoint</th><th class=\"home-data\">Why</th></tr></thead><tbody>{rows}</tbody></table>"
		)
	};

	let html_str = include_str!("../assets/dashboard.html");
	let html_str = html_str
		.replace("<!--NOTICE_PLACEHOLDER-->", notice)
		.replace("<!--API_ROWS_PLACEHOLDER-->", &api_rows)
		.replace("<!--UNAVAILABLE_PLACEHOLDER-->", &unavailable);

	let mut response = plaintext_response(hyper::StatusCode::OK, html_str);
	response.headers_mut().insert(
		CONTENT_TYPE,
		HeaderValue::from_static("text/html; charset=utf-8"),
	);
	// The page has buttons that change config, so no other site may frame it.
	response
		.headers_mut()
		.insert("x-frame-options", HeaderValue::from_static("DENY"));
	response.headers_mut().insert(
		"content-security-policy",
		HeaderValue::from_static("frame-ancestors 'none'"),
	);

	response
}

#[cfg(target_os = "linux")]
async fn handle_pprof(req: Request) -> Result<Response, AdminError> {
	use pprof::protos::Message;

	// Parse query parameters to extract optional "seconds" and "frequency" parameters
	let qp: HashMap<String, String> = req
		.uri()
		.query()
		.map(|v| {
			url::form_urlencoded::parse(v.as_bytes())
				.into_owned()
				.collect()
		})
		.unwrap_or_default();

	// Extract seconds parameter with validation
	let seconds = if let Some(seconds_str) = qp.get("seconds") {
		match seconds_str.parse::<u64>() {
			Ok(s) if (PPROF_MIN_SECONDS..=PPROF_MAX_SECONDS).contains(&s) => s,
			_ => PPROF_DEFAULT_SECONDS, // Default if invalid or out of range
		}
	} else {
		PPROF_DEFAULT_SECONDS // Default if not provided
	};

	// Extract frequency parameter with validation
	let frequency = if let Some(frequency_str) = qp.get("frequency") {
		match frequency_str.parse::<i32>() {
			Ok(f) if (PPROF_MIN_FREQUENCY..=PPROF_MAX_FREQUENCY).contains(&f) => f,
			_ => PPROF_DEFAULT_FREQUENCY, // Default if invalid or out of range
		}
	} else {
		PPROF_DEFAULT_FREQUENCY // Default if not provided
	};

	let guard = pprof::ProfilerGuardBuilder::default()
		.frequency(frequency)
		// .blocklist(&["libc", "libgcc", "pthread", "vdso"])
		.build()?;

	tokio::time::sleep(Duration::from_secs(seconds)).await;
	let report = guard.report().build()?;
	let profile = report.pprof()?;

	let body = profile.write_to_bytes()?;

	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::OK)
			.body(body.into())
			.expect("builder with known status code should not fail"),
	)
}

async fn handle_server_shutdown(AxumState(state): AxumState<Arc<AdminState>>) -> Response {
	match time::timeout(
		state.config.termination_min_deadline,
		state.shutdown_trigger.clone().shutdown_now(),
	)
	.await
	{
		Ok(()) => info!("Shutdown completed gracefully"),
		Err(_) => warn!(
			"Graceful shutdown did not complete in {:?}, terminating now",
			state.config.termination_min_deadline
		),
	}
	plaintext_response(hyper::StatusCode::OK, "shutdown now\n".into())
}

pub async fn handle_debug_trace(req: Request) -> Response {
	let query: HashMap<String, String> = req
		.uri()
		.query()
		.map(|query| {
			url::form_urlencoded::parse(query.as_bytes())
				.into_owned()
				.collect()
		})
		.unwrap_or_default();
	let expression = query.get("expression").cloned();
	let max_duration = match parse_trace_follow_duration(query.get("follow").map(String::as_str)) {
		Ok(duration) => duration,
		Err(message) => {
			return plaintext_response(hyper::StatusCode::BAD_REQUEST, message.into());
		},
	};
	let expression = match expression {
		Some(expression) => match crate::cel::Expression::new_strict(&expression) {
			Ok(expression) => Some(expression),
			Err(err) => {
				return plaintext_response(
					hyper::StatusCode::BAD_REQUEST,
					format!("invalid expression: {err}\n"),
				);
			},
		},
		None => None,
	};
	let rx = if max_duration.is_some() {
		crate::proxy::dtrace::track_expression_follow(expression)
	} else {
		crate::proxy::dtrace::track_expression(expression)
	};
	let sse_stream = trace_sse_stream(rx);
	let body = match max_duration {
		Some(max_duration) => RawBody::from_stream(sse_stream.take_until(time::sleep(max_duration))),
		None => RawBody::from_stream(sse_stream),
	};
	::http::Response::builder()
		.status(hyper::StatusCode::OK)
		.header("Content-Type", "text/event-stream")
		.header("Cache-Control", "no-cache")
		.body(body)
		.expect("builder with known status code should not fail")
}

fn parse_trace_follow_duration(value: Option<&str>) -> Result<Option<Duration>, &'static str> {
	match value {
		None | Some("false") => Ok(None),
		Some("") | Some("true") => Ok(Some(TRACE_FOLLOW_DEFAULT_DURATION)),
		Some(value) => {
			let duration = agent_core::durfmt::parse(value)
				.map_err(|_| "follow must be empty, true, false, or a valid duration\n")?;
			if duration < Duration::from_millis(1) {
				return Err("follow duration must be at least 1ms\n");
			}
			if duration > TRACE_FOLLOW_MAX_DURATION {
				return Err("follow duration must not exceed 1h\n");
			}
			Ok(Some(duration))
		},
	}
}

fn trace_sse_stream(
	rx: crate::proxy::dtrace::TraceReceiver,
) -> impl futures_util::Stream<Item = Result<Bytes, Infallible>> {
	let keepalive = time::interval_at(
		time::Instant::now() + Duration::from_secs(1),
		Duration::from_secs(1),
	);
	let events =
		futures_util::stream::unfold((rx, keepalive), |(mut rx, mut keepalive)| async move {
			tokio::select! {
				msg = rx.next() => {
					let msg = msg?;
					let payload = serde_json::to_string(&msg).unwrap_or_else(|e| {
						serde_json::json!({
							"type": "serialization_error",
							"error": e.to_string(),
						})
						.to_string()
					});
					Some((Ok(Bytes::from(format!("data: {payload}\n\n"))), (rx, keepalive)))
				},
				_ = keepalive.tick() => {
					Some((Ok(Bytes::from_static(b": keepalive\n\n")), (rx, keepalive)))
				},
			}
		});
	let events = events.fuse();
	futures_util::stream::once(async { Ok(Bytes::from_static(b": ready\n\n")) }).chain(events)
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize)]
struct TaskDump {
	admin: Vec<String>,
	workload: Vec<String>,
}

#[cfg(target_os = "linux")]
async fn handle_tokio_tasks(
	AxumState(state): AxumState<Arc<AdminState>>,
	_req: Request,
) -> Result<Response, AdminError> {
	let mut task_dump = TaskDump {
		admin: Vec::new(),
		workload: Vec::new(),
	};

	let handle = tokio::runtime::Handle::current();
	if let Ok(dump) = tokio::time::timeout(Duration::from_secs(5), handle.dump()).await {
		for task in dump.tasks().iter() {
			let trace = task.trace();
			task_dump.admin.push(trace.to_string());
		}
	} else {
		task_dump
			.admin
			.push("failed to dump admin workload tasks".to_string());
	}

	if let Ok(dump) =
		tokio::time::timeout(Duration::from_secs(10), state.dataplane_handle.dump()).await
	{
		for task in dump.tasks().iter() {
			let trace = task.trace();
			task_dump.workload.push(trace.to_string());
		}
	} else {
		task_dump
			.workload
			.push("failed to dump workload tasks".to_string());
	}

	let json_body = serde_json::to_string(&task_dump)?;

	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::OK)
			.header("Content-Type", "application/json")
			.body(json_body.into())
			.expect("builder with known status code should not fail"),
	)
}

#[cfg(not(target_os = "linux"))]
async fn handle_tokio_tasks(
	AxumState(_state): AxumState<Arc<AdminState>>,
	_req: Request,
) -> Result<Response, AdminError> {
	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::INTERNAL_SERVER_ERROR)
			.body("task dump is not available".into())
			.expect("builder with known status code should not fail"),
	)
}

async fn handle_config_dump(
	AxumState(state): AxumState<Arc<AdminState>>,
) -> Result<Response, AdminError> {
	let dump = ConfigDump {
		stores: state.stores.clone(),
		version: BuildInfo::new(),
		config: state.config.clone(),
	};
	let serde_json::Value::Object(kv) = serde_json::to_value(&dump)? else {
		return Err(AdminError(anyhow::anyhow!(
			"config dump is not a key-value pair"
		)));
	};

	let body = serde_json::to_string_pretty(&kv)?;
	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::OK)
			.header(hyper::header::CONTENT_TYPE, "application/json")
			.body(body.into())
			.expect("builder with known status code should not fail"),
	)
}

// mirror envoy's behavior: https://www.envoyproxy.io/docs/envoy/latest/operations/admin#post--logging
// NOTE: multiple query parameters is not supported, for example
// curl -X POST http://127.0.0.1:15000/logging?"tap=debug&router=debug"
static HELP_STRING: &str = "
usage: POST /logging\t\t\t\t\t\t(To list current level)
usage: POST /logging?level=<level>\t\t\t\t(To change global levels)
usage: POST /logging?level={mod1}:{level1},{mod2}:{level2}\t(To change specific mods' logging level)

hint: loglevel:\terror|warn|info|debug|trace|off
hint: mod_name:\tthe module name, i.e. ztunnel::agentgateway
";
async fn handle_logging(req: Request) -> Response {
	let qp: HashMap<String, String> = req
		.uri()
		.query()
		.map(|v| {
			url::form_urlencoded::parse(v.as_bytes())
				.into_owned()
				.collect()
		})
		.unwrap_or_default();
	let level = qp.get("level").cloned();
	let reset = qp.get("reset").cloned();
	if level.is_some() || reset.is_some() {
		change_log_level(reset.is_some(), &level.unwrap_or_default())
	} else {
		list_loggers()
	}
}

fn list_loggers() -> Response {
	match telemetry::get_current_loglevel() {
		Ok(loglevel) => plaintext_response(
			hyper::StatusCode::OK,
			format!("current log level is {loglevel}\n"),
		),
		Err(err) => plaintext_response(
			hyper::StatusCode::INTERNAL_SERVER_ERROR,
			format!("failed to get the log level: {err}\n {HELP_STRING}"),
		),
	}
}

fn validate_log_level(level: &str) -> anyhow::Result<()> {
	for clause in level.split(',') {
		// We support 2 forms, compared to the underlying library
		// <level>: supported, sets the default
		// <scope>:<level>: supported, sets a scope's level
		// <scope>: sets the scope to 'trace' level. NOT SUPPORTED.
		match clause {
			"off" | "error" | "warn" | "info" | "debug" | "trace" => continue,
			s if s.contains('=') => {
				filter::Targets::from_str(s)?;
			},
			s => anyhow::bail!("level {s} is invalid"),
		}
	}
	Ok(())
}

fn change_log_level(reset: bool, level: &str) -> Response {
	if !reset && level.is_empty() {
		return list_loggers();
	}
	if !level.is_empty()
		&& let Err(_e) = validate_log_level(level)
	{
		// Invalid level provided
		return plaintext_response(
			hyper::StatusCode::BAD_REQUEST,
			format!("Invalid level provided: {level}\n{HELP_STRING}"),
		);
	};
	match telemetry::set_level(reset, level) {
		Ok(_) => list_loggers(),
		Err(e) => plaintext_response(
			hyper::StatusCode::BAD_REQUEST,
			format!("Failed to set new level: {e}\n{HELP_STRING}"),
		),
	}
}

async fn handle_heap_pprof() -> Result<Response, AdminError> {
	let pprof = pprof_alloc::generate_pprof()?;
	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::OK)
			.body(bytes::Bytes::from(pprof).into())
			.expect("builder with known status code should not fail"),
	)
}

async fn handle_memory() -> Result<Response, AdminError> {
	let snap = pprof_alloc::snapshot();
	let body = serde_json::to_string_pretty(&snap)?;
	Ok(
		::http::Response::builder()
			.status(hyper::StatusCode::OK)
			.header(hyper::header::CONTENT_TYPE, "application/json")
			.body(body.into())
			.expect("builder with known status code should not fail"),
	)
}
