use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use agent_core::version::BuildInfo;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::Event;
use axum::response::{IntoResponse, Redirect, Response, Sse};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::Utc;
use include_dir::Dir;
use serde::{Serialize, Serializer};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower::ServiceExt;
use tower_serve_static::ServeDir;
use tracing::debug;

use crate::cel::{self, ExecutorSerde};
use crate::config_store::{
	ConfigResource, ConfigResourceError, ConfigResourceKind, ConfigResourceStore,
	ConfigResourceUpsertRequest, ConfigResourcesResponse, PreparedResource,
};
use crate::llm::catalog::ModelCatalog;
use crate::{Config, ConfigSource, ConfigStoreMode, yaml};

mod runtime_endpoints;

const BASE_COSTS_FILE: &str = "base-costs.json";
const CONFIG_SCHEMA_HEADER: &str =
	"# yaml-language-server: $schema=https://agentgateway.dev/schema/config\n";

#[derive(Clone, Debug)]
struct App {
	state: Arc<Config>,
	config_resource_store: Option<ConfigResourceStore>,
	resource_manager: crate::resource_manager::ResourceManager,
	model_catalog: Arc<ModelCatalog>,
}

impl App {
	pub fn cfg(&self) -> Result<ConfigSource, ErrorResponse> {
		self
			.state
			.xds
			.local_config
			.clone()
			.ok_or(ErrorResponse::String("local config not setup".to_string()))
	}

	fn ensure_writable(&self) -> Result<(), ErrorResponse> {
		if self.state.storage.mode == ConfigStoreMode::ReadOnly {
			return Err(ErrorResponse::Status(
				StatusCode::FORBIDDEN,
				"UI is configured as read-only".to_string(),
			));
		}
		Ok(())
	}

	fn config_resource_store(&self) -> Result<ConfigResourceStore, ErrorResponse> {
		if self.state.storage.mode != ConfigStoreMode::Hybrid {
			return Err(ErrorResponse::Status(
				StatusCode::FORBIDDEN,
				"config resource APIs require config.storage.mode=hybrid".to_string(),
			));
		}
		self
			.config_resource_store
			.clone()
			.ok_or_else(|| ErrorResponse::String("config resource store was not initialized".to_string()))
	}
}

pub(crate) static EMPTY_ASSETS_DIR: Dir<'static> = Dir::new("", &[]);

pub fn router(
	cfg: Arc<Config>,
	model_catalog: Arc<ModelCatalog>,
	config_resource_store: Option<ConfigResourceStore>,
	resource_manager: crate::resource_manager::ResourceManager,
	assets_dir: &'static Dir<'static>,
) -> Router {
	let app = App {
		state: cfg.clone(),
		config_resource_store,
		resource_manager,
		model_catalog,
	};
	let router = Router::new()
		// OIDC intercepts this path to start login; without OIDC, return to the UI.
		.route(
			"/api/auth/login",
			get(|base_path: Option<Extension<UiBasePath>>| async move {
				Redirect::to(&format!("{}/ui", ui_base_path(base_path.as_deref())))
			}),
		)
		.route("/api/runtime", get(get_runtime))
		.route("/api/config", get(get_config).post(write_config))
		.route(
			"/api/config/raw",
			get(get_raw_config).post(write_raw_config),
		)
		.route("/api/config/effective", get(get_effective_config))
		.route("/api/config/resources", get(list_config_resources))
		.route(
			"/api/config/resources/{kind}",
			get(list_config_resources_by_kind).put(upsert_config_resources_by_kind),
		)
		.route(
			"/api/config/resources/{kind}/{id}",
			put(update_config_resource).delete(delete_config_resource),
		)
		// Legacy path
		.route("/cel", axum::routing::post(handle_cel))
		.route("/api/cel", axum::routing::post(handle_cel))
		.route("/api/logs/search", post(search_logs))
		.route("/api/logs/get", post(get_log))
		.route("/api/logs/tail", post(tail_logs))
		.route("/api/logs/analytics/summary", post(analytics_summary))
		.route("/api/costs/models", get(cost_models))
		.route("/api/costs/refresh-base", post(refresh_base_costs))
		.route("/api/budgets/status", get(budget_status));
	let router = if assets_dir.entries().is_empty() {
		router.route("/", get(crate::management::admin::handle_dashboard))
	} else {
		// Split once so each index request only inserts its <base>.
		let index = assets_dir.get_file("index.html").map(|index| {
			let html = String::from_utf8_lossy(index.contents());
			let (head, rest) = html
				.split_once("<head>")
				.expect("UI index.html must contain <head>");
			Arc::new((format!("{head}<head>"), rest.to_string()))
		});
		let ui_service = tower::service_fn(move |req| serve_ui_asset(req, assets_dir, index.clone()));
		router.nest_service("/ui", ui_service).route(
			"/",
			get(|base_path: Option<Extension<UiBasePath>>| async move {
				Redirect::permanent(&format!("{}/ui/", ui_base_path(base_path.as_deref())))
			}),
		)
	};
	router
		.layer(axum::middleware::from_fn_with_state(
			app.clone(),
			authorize_route,
		))
		.layer(axum::middleware::from_fn_with_state(
			(app.clone(), !assets_dir.entries().is_empty()),
			admin_listener_guard,
		))
		.with_state(app)
}

#[derive(Clone, Default)]
struct AuthorizationContext {
	user: Option<String>,
}

impl AuthorizationContext {
	/// Prepares ownership metadata before a management resource write is persisted.
	fn authorize_write(
		&self,
		prepared: &mut PreparedResource,
		_old_id: &str,
		old: Option<&Value>,
	) -> Result<(), ErrorResponse> {
		if prepared.kind == ConfigResourceKind::LlmApiKey {
			let owner = match old {
				Some(old) => old
					.pointer("/metadata/agentgateway.dev~1owner")
					.and_then(Value::as_str)
					.filter(|owner| !owner.is_empty()),
				None => self.user.as_deref(),
			};
			if let Some(owner) = owner {
				if !prepared.value["metadata"].is_object() {
					prepared.value["metadata"] = serde_json::json!({});
				}
				prepared.value["metadata"]["agentgateway.dev/owner"] = owner.into();
			}
		}
		Ok(())
	}
}

/// Attaches the management caller context using the live `standardAttributes.user`
/// CEL mapping and the request's authentication context.
async fn authorize_route(
	State(app): State<App>,
	request: axum::extract::Request,
	next: axum::middleware::Next,
) -> Result<Response, ErrorResponse> {
	let request = request.map(crate::http::Body::new);
	let attributes = app.state.logging.standard_attributes.load();
	let executor = cel::Executor::new_request(&request);
	let user = attributes
		.add
		.iter()
		.find(|(name, _)| name.as_ref() == "agentgateway.user")
		.and_then(|(_, expression)| executor.eval(expression).ok())
		.and_then(|value| match value {
			cel::Value::String(value) if !value.is_empty() => Some(value.to_string()),
			_ => None,
		});
	let (mut parts, body) = request.into_parts();
	parts.extensions.insert(AuthorizationContext { user });
	Ok(
		next
			.run(axum::extract::Request::from_parts(
				parts,
				axum::body::Body::new(body),
			))
			.await,
	)
}

/// Unless ADMIN_UI_ENABLED is set, the admin listener serves no UI: pages point to the gateway UI
/// and the API is not found.
async fn admin_listener_guard(
	State((app, has_ui)): State<(App, bool)>,
	request: axum::extract::Request,
	next: axum::middleware::Next,
) -> Response {
	if request.extensions().get::<AdminListener>().is_none() || app.state.admin_ui_enabled {
		return next.run(request).await;
	}
	let path = request.uri().path();
	let page = path == "/" || path == "/ui" || path.starts_with("/ui/");
	if !page {
		if path == "/cel" || path.starts_with("/api/") {
			return (
				StatusCode::NOT_FOUND,
				"The UI API is served on the gateway, not the admin port.\n",
			)
				.into_response();
		}
		return StatusCode::NOT_FOUND.into_response();
	}
	// A build without the UI has nothing to point to: keep the plain admin index.
	if !has_ui {
		return next.run(request).await;
	}
	if request.method() == http::Method::POST && matches!(path, "/ui/enable" | "/ui/disable") {
		let enable = path == "/ui/enable";
		return match toggle_ui(&app, request.headers(), enable).await {
			Ok(status) => status.into_response(),
			Err(e) => e.into_response(),
		};
	}
	// Stale asset and route requests get a plain 404 without reading the config.
	if !matches!(path, "/" | "/ui" | "/ui/") {
		return StatusCode::NOT_FOUND.into_response();
	}
	if !matches!(*request.method(), http::Method::GET | http::Method::HEAD) {
		return StatusCode::METHOD_NOT_ALLOWED.into_response();
	}
	// The Host header becomes part of the link, so only plain hostname characters pass.
	let host = request
		.headers()
		.get(http::header::HOST)
		.and_then(|host| host.to_str().ok())
		.and_then(|host| host.parse::<http::uri::Authority>().ok())
		.map(|authority| authority.host().to_owned())
		.filter(|host| is_plain_host(host))
		.unwrap_or_else(|| "localhost".to_owned());
	let xds = app.state.xds.address.is_some();
	let (file, config) = if xds {
		(None, None)
	} else {
		(
			read_file_config(&app)
				.await
				.inspect_err(|e| tracing::warn!("admin page: reading the config file: {e}"))
				.ok(),
			loaded_config(&app.state, app.config_resource_store.as_ref())
				.await
				.inspect_err(|e| tracing::warn!("admin page: loading the config: {e}"))
				.ok(),
		)
	};
	// Buttons and the config preview only render for a local Host (loopback or the admin address),
	// the same rule the button routes enforce.
	let local = request
		.headers()
		.get(http::header::HOST)
		.and_then(|host| host.to_str().ok())
		.is_some_and(|host| is_local_host(&app, host));
	let read_only = app.state.storage.mode == ConfigStoreMode::ReadOnly;
	let toggle = match file.as_ref().zip(config.as_ref()) {
		Some((file, config)) if local => ui_toggle(&app, file, config).await,
		_ => None,
	};
	let base_path = config
		.as_ref()
		.and_then(|config| config["ui"]["basePath"].as_str())
		.filter(|path| !path.is_empty())
		.map(html_escape);
	// Where the UI would be served once `ui: {}` is added.
	let enable_url = config.as_ref().and_then(|config| {
		let mut config = config.clone();
		config["ui"] = serde_json::json!({});
		runtime_endpoints::ui_listener(&config).map(|(port, scheme, hostname)| {
			format!("{scheme}://{}:{port}/ui/", link_host(hostname, &host))
		})
	});
	let enable_hint = format!(
		"Enable UI adds <code>ui: {{}}</code> to the config file. \
		The UI is then served by the <code>default</code> gateway at {}.",
		enable_url.as_ref().map_or_else(
			|| "<code>/ui/</code>".to_owned(),
			|url| format!("<a href=\"{url}\">{url}</a>")
		)
	);
	// Each state is a status line and a few labelled rows, plus an optional button with a note on what it changes.
	let status = |on: bool, badge: &str, text: &str| {
		let class = if on { "ui-status ui-on" } else { "ui-status" };
		format!("<span class=\"{class}\">{badge}</span><span class=\"ui-status-text\">{text}</span>")
	};
	let (rows, button): (Vec<(&str, String)>, _) = if xds {
		(
			vec![(
				"Status",
				status(
					false,
					"Not available",
					"This gateway gets its config over XDS. Set <code>ADMIN_UI_ENABLED=true</code> to serve the UI on this port.",
				),
			)],
			None,
		)
	} else if config.is_none() {
		(
			vec![(
				"Status",
				status(
					false,
					"Unknown",
					"Couldn't load the config. See the agentgateway logs for why.",
				),
			)],
			None,
		)
	} else if let Some((port, scheme, hostname)) =
		config.as_ref().and_then(runtime_endpoints::ui_listener)
	{
		let (open, url) = match base_path {
			Some(base_path) => (
				format!("<code>{base_path}/ui/</code> through your reverse proxy"),
				format!("{base_path}/ui/"),
			),
			None => {
				let url = format!("{scheme}://{}:{port}/ui/", link_host(hostname, &host));
				(format!("<a href=\"{url}\">{url}</a>"), url)
			},
		};
		let mut rows = vec![(
			"Status",
			status(true, "Enabled", &format!("The UI is served at {open}.")),
		)];
		let button = (toggle == Some(UiToggle::Disable)).then(|| {
			(
				"disable",
				"Disable UI",
				format!(
					"Remove the ui section from your config file? The gateway stops serving the UI at {url}."
				),
				"Disable UI removes the <code>ui</code> section from the config file. The UI then stops being served.".to_owned(),
			)
		});
		if button.is_none() {
			rows.push((
				"Turn it off",
				"Remove the <code>ui</code> section from your config file.".to_owned(),
			));
		}
		(rows, button)
	} else if config
		.as_ref()
		.is_some_and(|config| !config["ui"].is_null())
	{
		(
			vec![
				(
					"Status",
					status(
						false,
						"Disabled",
						"Your <code>ui</code> section doesn't match an HTTP gateway in your config file.",
					),
				),
				(
					"Fix",
					"List an HTTP gateway in <code>ui.gateways</code>, or add one named <code>default</code>."
						.to_owned(),
				),
			],
			None,
		)
	} else {
		let mut rows = vec![(
			"Status",
			status(
				false,
				"Disabled",
				"The UI isn't served. The config file has no <code>ui</code> section.",
			),
		)];
		let button = (toggle == Some(UiToggle::Enable)).then(|| {
			(
				"enable",
				"Enable UI",
				format!(
					"Add the ui section to your config file? The gateway starts serving the UI at {}.",
					enable_url.as_deref().unwrap_or("/ui/")
				),
				enable_hint.clone(),
			)
		});
		if button.is_none() {
			rows.push((
				"Turn it on",
				if enable_url.is_some() {
					"Add <code>ui: {}</code> to your config file."
				} else {
					"Add an HTTP gateway named <code>default</code>, then add <code>ui: {}</code> to your config file."
				}
				.to_owned(),
			));
		}
		(rows, button)
	};
	let rows: String = rows
		.into_iter()
		.map(|(label, value)| format!("<dt>{label}</dt><dd>{value}</dd>"))
		.collect();
	let ui_docs = "<a href=\"https://agentgateway.dev/docs/standalone/latest/documentation/setup/ui/\">UI docs</a>";
	let help = format!(
		"<div class=\"info ui-help\"><span class=\"info-icon\" aria-hidden=\"true\">i</span><div><p>With <code>ui: {{}}</code>, the UI is served by the gateway named <code>default</code>.</p>\
		<p>These properties are optional:</p><ul>\
		<li><code>gateways</code>: the gateways that serve the UI. The gateway named <code>default</code> is used when it's not set.</li>\
		<li><code>basePath</code>: the path prefix a reverse proxy strips, such as <code>/agentgateway</code>.</li>\
		<li><code>policies</code>: access rules for the UI, such as OIDC, JWT or API keys.</li>\
		</ul><p>See the {ui_docs} for more information.</p></div></div>"
	);
	// The file's `ui` section now, and after the button's change, in a collapsed panel.
	let ui_yaml = |ui: &Value| {
		if ui.is_null() {
			"# No ui section".to_owned()
		} else {
			yaml::to_string(&serde_json::json!({ "ui": ui })).map_or_else(
				|_| "# Couldn't show the ui section".to_owned(),
				|text| html_escape(text.trim_end()),
			)
		}
	};
	let now = file
		.as_ref()
		.filter(|_| local)
		.map(|file| format!("<div><h4>Now</h4><pre>{}</pre></div>", ui_yaml(&file["ui"])));
	// The custom header makes a cross-origin request preflight, which the admin CORS policy rejects.
	let button = match button {
		Some((action, label, confirm, hint)) => {
			let (summary, after) = if action == "enable" {
				("What enabling the UI does", ui_yaml(&serde_json::json!({})))
			} else {
				("What disabling the UI does", ui_yaml(&Value::Null))
			};
			let now = now.unwrap_or_default();
			format!(
				"<details class=\"preview\"><summary>{summary}</summary><p class=\"ui-note\">{hint}</p>\
				<div class=\"diff\">{now}<div><h4>After {label}</h4><pre>{after}</pre></div></div>{help}</details>\
				<div class=\"ui-action\"><button type=\"button\" class=\"ui-toggle\" data-action=\"{action}\" \
				data-confirm=\"{confirm}\">{label}</button></div>\
				<script>document.querySelector('.ui-toggle').addEventListener('click', async (event) => {{\
				const button = event.currentTarget;\
				if (button.disabled || !confirm(button.dataset.confirm)) return;\
				button.disabled = true;\
				try {{\
				const res = await fetch('/ui/' + button.dataset.action, {{ method: 'POST', headers: {{ 'X-Agentgateway-Admin': '1' }} }});\
				if (res.ok) return location.reload();\
				alert(await res.text());\
				}} catch {{\
				alert('Couldn\\'t reach agentgateway.');\
				}}\
				button.disabled = false;\
				}});</script>"
			)
		},
		None => now.map_or_else(String::new, |now| {
			format!(
				"<details class=\"preview\"><summary>Your config file's <code>ui</code> section</summary>\
				<div class=\"diff\">{now}</div>{help}</details>"
			)
		}),
	};
	let info = if xds {
		format!("<p>See the {ui_docs}.</p>")
	} else if read_only && config.is_some() {
		format!(
			"<div class=\"info\" role=\"status\"><span class=\"info-icon\" aria-hidden=\"true\">i</span>\
			<div><p>{READ_ONLY_NOTE}</p></div></div>"
		)
	} else {
		String::new()
	};
	crate::management::admin::dashboard(&format!(
		"<section class=\"panel\"><h2>agentgateway UI</h2><dl class=\"ui-info\">{rows}</dl>{info}\
		{button}</section>"
	))
	.map(axum::body::Body::new)
}

/// The listener's hostname when it's a plain name, otherwise `fallback`.
fn link_host(hostname: Option<String>, fallback: &str) -> String {
	hostname
		.filter(|host| is_plain_host(host))
		.map(|host| {
			if host.contains(':') && !host.starts_with('[') {
				format!("[{host}]")
			} else {
				host
			}
		})
		.unwrap_or_else(|| fallback.to_owned())
}

fn is_plain_host(host: &str) -> bool {
	!host.is_empty()
		&& host
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

const READ_ONLY_NOTE: &str =
	"agentgateway is running in read-only mode, so this page can't change the config.";

fn html_escape(text: &str) -> String {
	text
		.replace('&', "&amp;")
		.replace('<', "&lt;")
		.replace('>', "&gt;")
		.replace('"', "&quot;")
}

#[derive(Clone, Copy, PartialEq)]
enum UiToggle {
	Enable,
	Disable,
}

/// The change the admin page offers: only for a standalone, writable config file whose edit validates.
async fn ui_toggle(app: &App, file: &Value, config: &Value) -> Option<UiToggle> {
	let toggle = toggle_state(app, file, config).ok()?;
	let content = file_config_content(app, &toggled(file, toggle)?)
		.await
		.ok()?;
	validate_file_text(app, &content).await.ok()?;
	Some(toggle)
}

/// Which button applies, before the edit is validated. The error says why neither does.
fn toggle_state(app: &App, file: &Value, config: &Value) -> Result<UiToggle, &'static str> {
	if app.state.xds.address.is_some()
		|| app.state.storage.mode == ConfigStoreMode::ReadOnly
		|| !matches!(app.cfg(), Ok(ConfigSource::File(_)))
	{
		return Err("the config isn't a writable config file");
	}
	// Only the file holds the `ui` section the buttons edit; gateways may also come from the database.
	if !file["ui"].is_null() {
		return runtime_endpoints::ui_listener(config)
			.map(|_| UiToggle::Disable)
			.ok_or("the ui section isn't attached to an HTTP gateway");
	}
	let mut attached = config.clone();
	attached["ui"] = Value::Object(Default::default());
	if !config["ui"].is_null() {
		Err("the loaded config already has a ui section")
	} else if runtime_endpoints::ui_listener(&attached).is_some() {
		Ok(UiToggle::Enable)
	} else {
		Err("there's no HTTP gateway named default to serve the UI")
	}
}

/// The config file with `ui: {}` added, or `ui` removed.
fn toggled(file: &Value, toggle: UiToggle) -> Option<Value> {
	let mut file = if file.is_null() {
		Value::Object(Default::default())
	} else {
		file.clone()
	};
	let map = file.as_object_mut()?;
	match toggle {
		UiToggle::Enable => map.insert("ui".to_owned(), Value::Object(Default::default())),
		UiToggle::Disable => map.remove("ui"),
	};
	Some(file)
}

/// Whether a Host is this machine: a loopback name or address, or the admin listener's own IP.
fn is_local_host(app: &App, host: &str) -> bool {
	let Ok(authority) = host.parse::<http::uri::Authority>() else {
		return false;
	};
	let host = authority.host();
	if host.eq_ignore_ascii_case("localhost") {
		return true;
	}
	let Ok(ip) = host
		.trim_start_matches('[')
		.trim_end_matches(']')
		.parse::<std::net::IpAddr>()
	else {
		return false;
	};
	ip.is_loopback()
		|| matches!(app.state.admin_addr, crate::Address::SocketAddr(addr) if addr.ip() == ip)
}

/// Adds `ui: {}` to, or removes `ui` from, the config file for the admin page's buttons.
async fn toggle_ui(
	app: &App,
	headers: &HeaderMap,
	enable: bool,
) -> Result<StatusCode, (StatusCode, String)> {
	// Any site can POST to localhost, so require a header that forces a preflight and a same-origin
	// Origin. A loopback Host stops DNS rebinding from making a foreign name same-origin.
	let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
	let host = header(http::header::HOST).filter(|host| is_local_host(app, host));
	let same_origin = host
		.zip(header(http::header::ORIGIN))
		.is_some_and(|(host, origin)| {
			origin
				.strip_prefix("http://")
				.or_else(|| origin.strip_prefix("https://"))
				== Some(host)
		});
	if header(http::HeaderName::from_static("x-agentgateway-admin")) != Some("1") || !same_origin {
		return Err((
			StatusCode::FORBIDDEN,
			"Send this request from the admin page.".to_owned(),
		));
	}
	let plain = |e: ErrorResponse| {
		let message = e.to_string();
		(e.into_response().status(), message)
	};
	let conflict = || {
		let action = if enable { "enable" } else { "disable" };
		(
			StatusCode::CONFLICT,
			format!("This config can't {action} the UI. See the agentgateway logs for why."),
		)
	};
	let wanted = if enable {
		UiToggle::Enable
	} else {
		UiToggle::Disable
	};
	let file = read_file_config(app).await.map_err(plain)?;
	let config = loaded_config(&app.state, app.config_resource_store.as_ref())
		.await
		.map_err(|e| {
			// The error can quote env-expanded values, so it stays in the log.
			tracing::warn!("admin UI toggle: loading config: {e}");
			(
				StatusCode::INTERNAL_SERVER_ERROR,
				"Couldn't read the config.".to_string(),
			)
		})?;
	match toggle_state(app, &file, &config) {
		Ok(toggle) if toggle == wanted => {},
		Ok(_) => {
			let state = if enable { "on" } else { "off" };
			tracing::warn!("admin UI toggle: the UI is already {state}");
			return Err(conflict());
		},
		Err(reason) => {
			tracing::warn!("admin UI toggle: {reason}");
			return Err(conflict());
		},
	}
	let next = toggled(&file, wanted).ok_or_else(conflict)?;
	let content = file_config_content(app, &next).await.map_err(plain)?;
	validate_file_text(app, &content).await.map_err(|e| {
		tracing::warn!("admin UI toggle: validating config: {e}");
		conflict()
	})?;
	fs_err::tokio::write(config_file_path(app).map_err(plain)?, content)
		.await
		.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
	Ok(StatusCode::NO_CONTENT)
}

/// Validates config file text as the gateway loads it, with database resources merged in hybrid mode.
async fn validate_file_text(app: &App, content: &str) -> anyhow::Result<()> {
	let expanded = match &app.config_resource_store {
		Some(store) if app.state.storage.mode == ConfigStoreMode::Hybrid => {
			crate::config_store::materialize_runtime_config(content, store.list(None).await?)?
		},
		_ => crate::types::local::expand_env(content)?,
	};
	validate_config_in_task(app, expanded).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeInfo {
	user: Option<RuntimeUser>,
	build: RuntimeBuildInfo,
	ui: RuntimeUiInfo,
	/// Absent when there is no local config or it cannot be read.
	#[serde(skip_serializing_if = "Option::is_none")]
	config: Option<RuntimeConfigInfo>,
	config_reload: RuntimeConfigReloadInfo,
}

/// Which sections the effective config sets.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeConfigInfo {
	llm: bool,
	mcp: bool,
	/// Whether the config has a `ui` section.
	ui: bool,
	traffic: bool,
	binds: bool,
	/// Whether `config.database` is set.
	database: bool,
	endpoints: runtime_endpoints::RuntimeEndpoints,
}

/// Standalone config reload outcome, mirroring the `config_synchronized` metric.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeConfigReloadInfo {
	synchronized: bool,
	last_error: Option<String>,
}

/// Display-only identity from standardAttributes.user, with optional JWT profile details.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeUser {
	pub subject: Option<String>,
	pub name: Option<String>,
	pub email: Option<String>,
	pub can_logout: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeBuildInfo {
	version: &'static str,
	git_revision: &'static str,
	rust_version: &'static str,
	build_profile: &'static str,
	build_target: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeUiInfo {
	gateway_mode: GatewayRuntimeMode,
	config_store_mode: ConfigStoreMode,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum GatewayRuntimeMode {
	Standalone,
	Xds,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ConfigResourceSource {
	File,
	Database,
}

/// A configuration resource.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UiConfigResource {
	/// The resource kind.
	kind: ConfigResourceKind,
	/// The resource id, unique within its kind.
	id: String,
	/// The stable UUID for a stored resource. Preserved across updates and renames.
	#[serde(skip_serializing_if = "Option::is_none")]
	uid: Option<String>,
	/// The resource, in the configuration file format of its kind. The value is an object for
	/// non-policy kinds. For policy kinds, it has the policy's configuration shape, which can be an
	/// array or null for some IDs.
	value: Value,
	source: ConfigResourceSource,
	/// The stored revision, incremented on each change. Present only for stored resources.
	#[serde(skip_serializing_if = "Option::is_none")]
	revision: Option<i64>,
	/// When the resource was first stored. Present only for stored resources.
	#[serde(skip_serializing_if = "Option::is_none")]
	created_at: Option<chrono::DateTime<Utc>>,
	/// When the resource was last changed. Present only for stored resources.
	#[serde(skip_serializing_if = "Option::is_none")]
	updated_at: Option<chrono::DateTime<Utc>>,
	/// What the write did. Present only on resources returned by a `PUT` in `hybrid` mode;
	/// `file`-mode `PUT` responses and lists omit it. Rewriting a stored resource with an
	/// unchanged value reports `unchanged` and does not increment its `revision`.
	#[serde(skip_serializing_if = "Option::is_none")]
	result: Option<crate::config_store::WriteResult>,
}

/// A list of configuration resources.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UiConfigResourcesResponse {
	/// The resources.
	resources: Vec<UiConfigResource>,
}

impl From<ConfigResource> for UiConfigResource {
	fn from(resource: ConfigResource) -> Self {
		Self {
			kind: resource.kind,
			id: resource.id,
			uid: resource.uid,
			value: resource.value,
			source: ConfigResourceSource::Database,
			revision: Some(resource.revision),
			created_at: Some(resource.created_at),
			updated_at: Some(resource.updated_at),
			result: resource.result,
		}
	}
}

impl From<PreparedResource> for UiConfigResource {
	fn from(resource: PreparedResource) -> Self {
		Self {
			kind: resource.kind,
			id: resource.id,
			uid: None,
			value: resource.value,
			source: ConfigResourceSource::File,
			revision: None,
			created_at: None,
			updated_at: None,
			result: None,
		}
	}
}

impl From<ConfigResourcesResponse> for UiConfigResourcesResponse {
	fn from(response: ConfigResourcesResponse) -> Self {
		Self {
			resources: response
				.resources
				.into_iter()
				.map(UiConfigResource::from)
				.collect(),
		}
	}
}

async fn get_runtime(State(app): State<App>, req: axum::extract::Request) -> impl IntoResponse {
	let req = req.map(crate::http::Body::new);
	// Use the same compiled, reloadable mapping as request logs, even when log
	// storage is disabled. This is display metadata, not an authentication check.
	let attributes = app.state.logging.standard_attributes.load();
	let executor = cel::Executor::new_request(&req);
	let session = req
		.extensions()
		.get::<crate::http::oidc::AuthenticatedSession>();
	let claims = req.extensions().get::<crate::http::jwt::Claims>();
	let subject = attributes
		.add
		.iter()
		.find(|(name, _)| name.as_ref() == "agentgateway.user")
		.and_then(|(_, expression)| executor.eval(expression).ok())
		.and_then(|value| match value {
			cel::Value::String(value) => Some(value.trim().to_owned()),
			_ => None,
		})
		.filter(|value| !value.is_empty())
		.or_else(|| {
			// A custom display mapping must not hide the account menu and logout
			// for an authenticated OIDC session. Other identities retain that mapping.
			session?;
			claims?
				.inner
				.get("sub")?
				.as_str()
				.map(str::trim)
				.filter(|value| !value.is_empty())
				.map(str::to_owned)
		});
	let user = subject.map(|subject| {
		let [name, email, username] = ["name", "email", "preferred_username"].map(|key| {
			claims
				.and_then(|claims| claims.inner.get(key))
				.and_then(serde_json::Value::as_str)
				.map(str::trim)
				.filter(|v| !v.is_empty())
				.map(str::to_owned)
		});
		RuntimeUser {
			subject: Some(subject),
			name: name.or(username),
			email,
			can_logout: session.is_some_and(|session| session.can_logout),
		}
	});
	let config = effective_config(&app).await.ok().map(|config| {
		let set = |key: &str| config.get(key).is_some_and(|value| !value.is_null());
		let binds = config
			.get("binds")
			.and_then(Value::as_array)
			.is_some_and(|binds| !binds.is_empty());
		RuntimeConfigInfo {
			llm: set("llm"),
			mcp: set("mcp"),
			ui: config.get("ui").is_some(),
			traffic: binds || set("gateways") || set("routes") || set("tcpRoutes"),
			binds,
			database: config
				.pointer("/config/database")
				.is_some_and(|value| !value.is_null()),
			endpoints: runtime_endpoints::endpoints(&config),
		}
	});
	let build = BuildInfo::new();
	(
		[("cache-control", "no-store")],
		Json(RuntimeInfo {
			user,
			build: RuntimeBuildInfo {
				version: build.version,
				git_revision: build.git_revision,
				rust_version: build.rust_version,
				build_profile: build.build_profile,
				build_target: build.build_target,
			},
			ui: RuntimeUiInfo {
				gateway_mode: if app.state.xds.address.is_some() {
					GatewayRuntimeMode::Xds
				} else {
					GatewayRuntimeMode::Standalone
				},
				config_store_mode: app.state.storage.mode,
			},
			config,
			config_reload: {
				let last_error = app.state.config_reload_status.last_error();
				RuntimeConfigReloadInfo {
					synchronized: last_error.is_none(),
					last_error,
				}
			},
		}),
	)
}

async fn serve_ui_asset(
	req: http::Request<axum::body::Body>,
	assets: &'static Dir<'static>,
	index: Option<Arc<(String, String)>>,
) -> Result<Response, std::convert::Infallible> {
	if should_serve_ui_index(req.uri().path()) {
		let Some(index) = index else {
			return Ok(StatusCode::NOT_FOUND.into_response());
		};
		let (head, rest) = &*index;
		// Assets are relative; <base> anchors them and tells the UI where it lives.
		let html = format!(
			"{head}<base href=\"{}/ui/\">{rest}",
			ui_base_path(req.extensions().get())
		);
		return Ok(
			(
				[(http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
				html,
			)
				.into_response(),
		);
	}
	ServeDir::new(assets)
		.oneshot(req)
		.await
		.map(|response| response.map(axum::body::Body::new))
}

/// The config as the gateway loads it, env vars expanded, for the admin page and startup log only.
/// They print ports and an escaped basePath, so expanded secrets never leave this function.
async fn loaded_config(
	config: &Config,
	store: Option<&ConfigResourceStore>,
) -> anyhow::Result<Value> {
	let source = config
		.xds
		.local_config
		.as_ref()
		.ok_or_else(|| anyhow::anyhow!("local config not setup"))?;
	let text = match store {
		Some(store) if config.storage.mode == ConfigStoreMode::Hybrid => {
			crate::config_store::materialize_hybrid_config(source, store).await?
		},
		_ => crate::types::local::expand_env(&source.read_to_string().await?)?,
	};
	yaml::from_str(&text)
}

/// The startup log line for where the UI is served, from the config the gateway loads.
pub(crate) async fn startup_ui_message(
	config: &Config,
	store: Option<&ConfigResourceStore>,
) -> Option<String> {
	let admin = config
		.admin_ui_enabled
		.then(|| format!("serving UI at http://{}/ui/", config.admin_addr));
	if config.xds.address.is_some() {
		return admin;
	}
	let Ok(local) = loaded_config(config, store).await else {
		return admin;
	};
	let base_path = local["ui"]["basePath"]
		.as_str()
		.filter(|path| !path.is_empty());
	let gateway = match (runtime_endpoints::ui_listener(&local), base_path) {
		(Some(_), Some(base_path)) => {
			format!("serving UI through your reverse proxy at {base_path}/ui/")
		},
		(Some((port, scheme, hostname)), None) => format!(
			"serving UI at {scheme}://{}:{port}/ui/",
			link_host(hostname, "localhost")
		),
		_ if admin.is_some() => return admin,
		(None, _) if local["ui"].is_null() => {
			"not serving the UI: add `ui: {}` to the config to serve it on the default gateway".to_owned()
		},
		(None, _) => {
			"not serving the UI: the ui section isn't attached to a gateway. Set ui.gateways, \
			or add a gateway named default"
				.to_owned()
		},
	};
	Some(match admin {
		Some(_) => format!("{gateway}, and at http://{}/ui/", config.admin_addr),
		None => gateway,
	})
}

/// Marks requests that arrived on the admin listener, which serves no UI.
#[derive(Clone)]
pub(crate) struct AdminListener;

/// Set by the gateway route the UI is attached to, from `ui.basePath`.
#[derive(Clone)]
pub(crate) struct UiBasePath(pub agent_core::strng::Strng);

fn ui_base_path(base_path: Option<&UiBasePath>) -> &str {
	base_path.map_or("", |v| v.0.as_str())
}

pub(crate) fn validate_ui_base_path(path: &str) -> anyhow::Result<()> {
	// Goes into HTML and Location headers, so only plain path characters.
	if !path.is_empty()
		&& (!path.starts_with('/')
			|| path.ends_with('/')
			|| path.contains("//")
			|| !path
				.chars()
				.all(|c| c.is_ascii_alphanumeric() || "/-._~%".contains(c)))
	{
		anyhow::bail!(
			"must be a path such as /agentgateway, without a trailing '/', using only letters, digits, '/', '-', '.', '_', '~' and '%'; got {path:?}"
		);
	}
	Ok(())
}

fn should_serve_ui_index(path: &str) -> bool {
	let path = path.trim_start_matches('/');
	path.is_empty() || (!path.starts_with("assets/") && !path.contains('.'))
}

#[derive(Debug, thiserror::Error)]
enum ErrorResponse {
	#[error("{0}")]
	String(String),
	#[error("{1}")]
	Status(StatusCode, String),
	#[error("{0}")]
	Anyhow(#[from] anyhow::Error),
	#[error("{0}")]
	GenerationConflict(String),
}

impl Serialize for ErrorResponse {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.to_string().serialize(serializer)
	}
}

impl IntoResponse for ErrorResponse {
	fn into_response(self) -> Response {
		let status = match &self {
			Self::Status(status, _) => *status,
			Self::GenerationConflict(_) => StatusCode::CONFLICT,
			Self::String(_) | Self::Anyhow(_) => StatusCode::INTERNAL_SERVER_ERROR,
		};
		(status, Json(self)).into_response()
	}
}

/// Parses a resource kind from an API path. `session.key` is internal and never exposed.
fn parse_api_kind(kind: &str) -> Result<ConfigResourceKind, ErrorResponse> {
	match kind.parse::<ConfigResourceKind>() {
		Ok(ConfigResourceKind::SessionKey) => Err(resource_api_error(
			ConfigResourceError::InvalidRequest(format!("unsupported config resource kind: {kind}")),
		)),
		res => res.map_err(resource_api_error),
	}
}

async fn get_config(State(app): State<App>) -> Result<Json<Value>, ErrorResponse> {
	Ok(Json(read_file_config(&app).await?))
}

async fn get_effective_config(State(app): State<App>) -> Result<Json<Value>, ErrorResponse> {
	effective_config(&app).await.map(Json)
}

async fn effective_config(app: &App) -> Result<Value, ErrorResponse> {
	let base = app.cfg()?.read_to_string().await?;
	let config = if app.state.storage.mode == ConfigStoreMode::Hybrid {
		let resources = app
			.config_resource_store()?
			.list(None)
			.await
			.map_err(resource_api_error)?;
		crate::config_store::materialize_config(&base, &resources).map_err(resource_api_error)?
	} else {
		base
	};
	yaml::from_str(&config).map_err(ErrorResponse::Anyhow)
}

async fn write_config(
	State(app): State<App>,
	Json(config_json): Json<Value>,
) -> Result<Json<Value>, ErrorResponse> {
	app.ensure_writable()?;
	persist_file_config(&app, &config_json).await?;
	Ok(Json(
		serde_json::json!({"status": "success", "message": "Configuration written successfully"}),
	))
}

/// Returns the configuration file exactly as it is on disk, comments included.
async fn get_raw_config(State(app): State<App>) -> Result<String, ErrorResponse> {
	Ok(app.cfg()?.read_to_string().await?)
}

/// Writes the request body verbatim as the configuration file after validating it.
///
/// Requiring `application/yaml` prevents cross-origin writes without a CORS preflight.
async fn write_raw_config(
	State(app): State<App>,
	headers: HeaderMap,
	body: String,
) -> Result<Json<Value>, ErrorResponse> {
	ensure_yaml_content_type(&headers)?;
	app.ensure_writable()?;
	let file_path = config_file_path(&app)?;
	write_validated_config(&app, &file_path, body).await?;
	Ok(Json(
		serde_json::json!({"status": "success", "message": "Configuration written successfully"}),
	))
}

async fn persist_file_config(app: &App, config_json: &Value) -> Result<(), ErrorResponse> {
	let yaml_file_content = file_config_content(app, config_json).await?;
	write_validated_config(app, &config_file_path(app)?, yaml_file_content).await
}

/// The config file text with `config_json` applied, keeping comments where possible.
async fn file_config_content(app: &App, config_json: &Value) -> Result<String, ErrorResponse> {
	let current = fs_err::tokio::read_to_string(config_file_path(app)?)
		.await
		.map_err(anyhow::Error::from)?;
	let yaml_file_content = {
		let mut document =
			yaml_serde_edit::YamlObject::<Value>::parse(&current).map_err(anyhow::Error::from)?;
		// Attempt to edit it in place, or fallback to complete replacement
		let content = match document.set(config_json.clone()) {
			Ok(()) => document.get_string().to_owned(),
			Err(yaml_serde_edit::Error::RoundTrip) => yaml::to_string(config_json)?,
			Err(e) => return Err(anyhow::Error::from(e).into()),
		};
		if content
			.lines()
			.any(|line| line.trim_start().starts_with("# yaml-language-server:"))
		{
			content.to_owned()
		} else {
			format!("{CONFIG_SCHEMA_HEADER}{content}")
		}
	};
	Ok(yaml_file_content)
}

const RAW_CONFIG_CONTENT_TYPE: &str = "application/yaml";

fn ensure_yaml_content_type(headers: &HeaderMap) -> Result<(), ErrorResponse> {
	let mime = headers
		.get(http::header::CONTENT_TYPE)
		.and_then(|value| value.to_str().ok())
		.map(|value| value.split(';').next().unwrap_or_default().trim())
		.unwrap_or_default();
	if mime.eq_ignore_ascii_case(RAW_CONFIG_CONTENT_TYPE) {
		return Ok(());
	}
	Err(ErrorResponse::Status(
		StatusCode::UNSUPPORTED_MEDIA_TYPE,
		format!("raw configuration must be sent as {RAW_CONFIG_CONTENT_TYPE}"),
	))
}

fn config_file_path(app: &App) -> Result<std::path::PathBuf, ErrorResponse> {
	match app.cfg()? {
		ConfigSource::File(path) => Ok(path),
		ConfigSource::Static(_) => Err(ErrorResponse::String(
			"Cannot write to static config".to_string(),
		)),
	}
}

/// Validates the full YAML text and writes it to the configuration file only if it loads.
async fn write_validated_config(
	app: &App,
	file_path: &std::path::Path,
	yaml_file_content: String,
) -> Result<(), ErrorResponse> {
	let expanded = crate::types::local::expand_env(&yaml_file_content)?;
	if let Err(e) = validate_config_in_task(app, expanded).await {
		return Err(ErrorResponse::String(e.to_string()));
	}

	fs_err::tokio::write(file_path, yaml_file_content)
		.await
		.map_err(|e| ErrorResponse::Anyhow(e.into()))?;
	Ok(())
}

async fn list_config_resources(
	State(app): State<App>,
) -> Result<Json<UiConfigResourcesResponse>, ErrorResponse> {
	list_resources(&app, None).await.map(Json)
}

async fn list_config_resources_by_kind(
	State(app): State<App>,
	Path(kind): Path<String>,
) -> Result<Json<UiConfigResourcesResponse>, ErrorResponse> {
	let kind = parse_api_kind(&kind)?;
	list_resources(&app, Some(kind)).await.map(Json)
}

async fn list_resources(
	app: &App,
	kind: Option<ConfigResourceKind>,
) -> Result<UiConfigResourcesResponse, ErrorResponse> {
	let mut resources = Vec::new();
	if app.state.xds.local_config.is_some() {
		let config = read_file_config(app).await?;
		resources.extend(
			crate::config_store::file_config_resources(&config, kind)
				.into_iter()
				.map(UiConfigResource::from),
		);
	}
	if app.state.storage.mode == ConfigStoreMode::Hybrid {
		resources.extend(
			app
				.config_resource_store()?
				.list(kind)
				.await
				.map_err(resource_api_error)?
				.into_iter()
				.map(UiConfigResource::from),
		);
	}
	Ok(UiConfigResourcesResponse { resources })
}

async fn read_file_config(app: &App) -> Result<Value, ErrorResponse> {
	let config = app.cfg()?.read_to_string().await?;
	yaml::from_str(&config).map_err(ErrorResponse::Anyhow)
}

async fn upsert_config_resources_by_kind(
	State(app): State<App>,
	Extension(auth): Extension<AuthorizationContext>,
	Path(kind): Path<String>,
	headers: HeaderMap,
	Json(mut request): Json<ConfigResourceUpsertRequest>,
) -> Result<Json<UiConfigResourcesResponse>, ErrorResponse> {
	app.ensure_writable()?;
	let kind = parse_api_kind(&kind)?;
	let create_only = parse_if_none_match(&headers)?;
	let generated = if kind == ConfigResourceKind::LlmApiKey {
		crate::config_store::generate_api_keys(&mut request).map_err(resource_api_error)?
	} else {
		Vec::new()
	};
	let mut response = upsert_config_resources(&app, &auth, kind, request, None, create_only).await?;
	for (resource, key) in response.resources.iter_mut().zip(generated) {
		if let Some(key) = key {
			resource.value["key"] = key.into();
		}
	}
	Ok(Json(response))
}

async fn upsert_config_resources(
	app: &App,
	auth: &AuthorizationContext,
	kind: ConfigResourceKind,
	mut request: ConfigResourceUpsertRequest,
	expected: Option<i64>,
	create_only: bool,
) -> Result<UiConfigResourcesResponse, ErrorResponse> {
	if app.state.storage.mode == ConfigStoreMode::Hybrid && kind.settings_fields().is_some() {
		let file_config = read_file_config(app).await?;
		for resource in &mut request.resources {
			remove_file_owned_settings(kind, &file_config, &mut resource.value)?;
		}
	}
	if app.state.storage.mode == ConfigStoreMode::File {
		let mut prepared =
			crate::config_store::prepare_resources(kind, request).map_err(resource_api_error)?;
		let mut config = read_file_config(app).await?;
		for resource in &mut prepared {
			let old = crate::config_store::file_config_resource(&config, kind, &resource.id);
			let id = resource.id.clone();
			ensure_absent(create_only, kind, &id, old.is_some())?;
			auth.authorize_write(resource, &id, old)?;
			crate::config_store::upsert_file_config_resource(&mut config, resource, None)
				.map_err(resource_api_error)?;
		}
		persist_file_config(app, &config).await?;
		return Ok(UiConfigResourcesResponse {
			resources: prepared.into_iter().map(UiConfigResource::from).collect(),
		});
	}

	let store = app.config_resource_store()?;
	with_generation_retry(expected, || async {
		let mut prepared =
			crate::config_store::prepare_resources(kind, request.clone()).map_err(resource_api_error)?;
		let snapshot = store.snapshot(None).await.map_err(resource_api_error)?;
		ensure_expected_generation(expected, snapshot.generation)?;
		let file_config = if create_only {
			Some(read_file_config(app).await?)
		} else {
			None
		};
		let mut seen = std::collections::HashSet::new();
		for resource in &mut prepared {
			let old = snapshot
				.resources
				.iter()
				.find(|old| old.kind == kind && old.id == resource.id);
			let id = resource.id.clone();
			let in_file = file_config.as_ref().is_some_and(|config| {
				crate::config_store::file_config_resource(config, kind, &id).is_some()
			});
			let repeated = !seen.insert(id.clone());
			ensure_absent(create_only, kind, &id, old.is_some() || in_file || repeated)?;
			auth.authorize_write(resource, &id, old.map(|old| &old.value))?;
		}

		let candidate = crate::config_store::apply_prepared_upsert(snapshot.resources, &prepared)
			.map_err(resource_api_error)?;
		validate_materialized_config(app, &candidate).await?;
		let response = store
			.upsert_prepared(prepared, Some(snapshot.generation))
			.await
			.map_err(resource_api_error)?;
		Ok(response.into())
	})
	.await
}

/// The revision an item write's `If-Match` requires. File resources have no revision, so file
/// mode ignores it.
fn parse_if_match(headers: &HeaderMap) -> Result<Option<i64>, ErrorResponse> {
	let Some(value) = headers.get(axum::http::header::IF_MATCH) else {
		return Ok(None);
	};
	let value = value.to_str().unwrap_or_default().trim();
	if value == "*" {
		return Ok(None);
	}
	let value = value.strip_prefix("W/").unwrap_or(value).trim_matches('"');
	value.parse().map(Some).map_err(|_| {
		ErrorResponse::Status(
			StatusCode::BAD_REQUEST,
			"If-Match must be a revision".into(),
		)
	})
}

/// Whether a collection write must only create resources: `If-None-Match: *`.
fn parse_if_none_match(headers: &HeaderMap) -> Result<bool, ErrorResponse> {
	let Some(value) = headers.get(axum::http::header::IF_NONE_MATCH) else {
		return Ok(false);
	};
	if value.to_str().unwrap_or_default().trim() == "*" {
		return Ok(true);
	}
	Err(ErrorResponse::Status(
		StatusCode::BAD_REQUEST,
		"If-None-Match must be *".into(),
	))
}

fn ensure_absent(
	create_only: bool,
	kind: ConfigResourceKind,
	id: &str,
	exists: bool,
) -> Result<(), ErrorResponse> {
	if create_only && exists {
		return Err(resource_api_error(ConfigResourceError::Conflict(format!(
			"{kind}/{id} already exists"
		))));
	}
	Ok(())
}

/// Rejects a write after a stale read. Writes require the generation of the snapshot `row` came
/// from, so `row` cannot change between this check and the write.
fn ensure_revision(
	if_match: Option<i64>,
	kind: ConfigResourceKind,
	id: &str,
	row: Option<&ConfigResource>,
) -> Result<(), ErrorResponse> {
	let stale = match (if_match, row) {
		(Some(revision), Some(row)) => row.revision != revision, // modified since read
		(Some(_), None) => true,                                 // deleted since read
		(None, _) => false,
	};
	if stale {
		return Err(resource_api_error(ConfigResourceError::StaleRevision(
			format!("{kind}/{id} was modified concurrently"),
		)));
	}
	Ok(())
}

fn ensure_expected_generation(expected: Option<i64>, found: i64) -> Result<(), ErrorResponse> {
	match expected {
		Some(expected) if expected != found => Err(ErrorResponse::GenerationConflict(format!(
			"config store changed since generation {expected} (now {found})"
		))),
		_ => Ok(()),
	}
}

async fn update_config_resource(
	State(app): State<App>,
	Extension(auth): Extension<AuthorizationContext>,
	Path((kind, id)): Path<(String, String)>,
	headers: HeaderMap,
	Json(mut resource): Json<crate::config_store::ConfigResourceUpsert>,
) -> Result<Json<UiConfigResourcesResponse>, ErrorResponse> {
	app.ensure_writable()?;
	let kind = parse_api_kind(&kind)?;
	let if_match = parse_if_match(&headers)?;
	if app.state.storage.mode == ConfigStoreMode::Hybrid && kind.settings_fields().is_some() {
		remove_file_owned_settings(kind, &read_file_config(&app).await?, &mut resource.value)?;
	}
	if app.state.storage.mode == ConfigStoreMode::File {
		return update_file_config_resource(&app, &auth, kind, &id, resource.value)
			.await
			.map(Json);
	}

	let store = app.config_resource_store()?;
	let is_policy = matches!(
		kind,
		ConfigResourceKind::LlmPolicy
			| ConfigResourceKind::McpPolicy
			| ConfigResourceKind::UiPolicy
			| ConfigResourceKind::FrontendPolicy
	);
	with_generation_retry(None, || async {
		let snapshot = store.snapshot(None).await.map_err(resource_api_error)?;
		let old = snapshot
			.resources
			.iter()
			.find(|old| old.kind == kind && old.id == id);
		ensure_revision(if_match, kind, &id, old)?;
		let mut prepared = prepare_stored_update(old, kind, &id, resource.value.clone())?;
		auth.authorize_write(&mut prepared, &id, old.map(|old| &old.value))?;

		if old.is_none() && !is_policy {
			let file_config = read_file_config(&app).await?;
			return Err(resource_api_error(
				if crate::config_store::file_config_resource(&file_config, kind, &id).is_some() {
					ConfigResourceError::Conflict(format!(
						"file-owned config resource cannot be updated in hybrid mode: {kind}/{id}"
					))
				} else {
					ConfigResourceError::NotFound(format!(
						"config resource not found: {kind}/{id}; create it with PUT /api/config/resources/{kind}"
					))
				},
			));
		}
		let renamed = prepared.id != id;
		let candidate = if renamed {
			crate::config_store::apply_delete(snapshot.resources, kind, &id)
		} else {
			snapshot.resources
		};
		let candidate =
			crate::config_store::apply_prepared_upsert(candidate, std::slice::from_ref(&prepared))
				.map_err(resource_api_error)?;
		validate_materialized_config(&app, &candidate).await?;
		let response = if renamed {
			store
				.rename_prepared(kind, &id, prepared, Some(snapshot.generation))
				.await
				.map_err(resource_api_error)?
		} else {
			store
				.upsert_prepared(vec![prepared], Some(snapshot.generation))
				.await
				.map_err(resource_api_error)?
		};
		Ok(response.into())
	})
	.await
	.map(Json)
}

async fn update_file_config_resource(
	app: &App,
	auth: &AuthorizationContext,
	kind: ConfigResourceKind,
	id: &str,
	value: Value,
) -> Result<UiConfigResourcesResponse, ErrorResponse> {
	let mut config = read_file_config(app).await?;
	let mut prepared = match kind {
		ConfigResourceKind::LlmApiKey => crate::config_store::prepare_file_api_key_update(
			id.to_string(),
			value,
			crate::config_store::file_api_key_created_at(&config, id),
			crate::config_store::file_config_resource(&config, kind, id),
		)
		.map_err(resource_api_error)?,
		ConfigResourceKind::LlmPolicy
		| ConfigResourceKind::McpPolicy
		| ConfigResourceKind::UiPolicy
		| ConfigResourceKind::FrontendPolicy => {
			crate::config_store::prepare_policy_upsert(kind, id.to_string(), value)
				.map_err(resource_api_error)?
		},
		_ => crate::config_store::prepare_resource(kind, value).map_err(resource_api_error)?,
	};
	auth.authorize_write(
		&mut prepared,
		id,
		crate::config_store::file_config_resource(&config, kind, id),
	)?;
	crate::config_store::upsert_file_config_resource(&mut config, &prepared, Some(id))
		.map_err(resource_api_error)?;
	persist_file_config(app, &config).await?;
	Ok(UiConfigResourcesResponse {
		resources: vec![UiConfigResource::from(prepared)],
	})
}

fn prepare_stored_update(
	existing: Option<&ConfigResource>,
	kind: ConfigResourceKind,
	id: &str,
	value: Value,
) -> Result<PreparedResource, ErrorResponse> {
	match kind {
		ConfigResourceKind::LlmApiKey => {
			let existing = existing.ok_or_else(|| {
				resource_api_error(ConfigResourceError::NotFound(format!(
					"config resource not found: {kind}/{id}"
				)))
			})?;
			let created_at = crate::config_store::api_key_created_at(&existing.value)
				.or_else(|| Some(existing.created_at.timestamp()));
			crate::config_store::prepare_api_key_update(
				id.to_string(),
				value,
				created_at,
				Some(&existing.value),
			)
			.map_err(resource_api_error)
		},
		ConfigResourceKind::LlmPolicy
		| ConfigResourceKind::McpPolicy
		| ConfigResourceKind::UiPolicy
		| ConfigResourceKind::FrontendPolicy => {
			crate::config_store::prepare_policy_upsert(kind, id.to_string(), value)
				.map_err(resource_api_error)
		},
		_ => crate::config_store::prepare_resource(kind, value).map_err(resource_api_error),
	}
}

fn remove_file_owned_settings(
	kind: ConfigResourceKind,
	file_config: &Value,
	value: &mut Value,
) -> Result<(), ErrorResponse> {
	let value = value.as_object_mut().ok_or_else(|| {
		resource_api_error(ConfigResourceError::InvalidRequest(format!(
			"{kind} resources must be objects"
		)))
	})?;
	let id = match value.get("endpoint").and_then(Value::as_str) {
		Some(endpoint) if kind == ConfigResourceKind::McpSettings => endpoint.to_string(),
		_ => "default".to_string(),
	};
	let (_, fields) = crate::config_store::settings_scope(kind, &id);
	let file_settings = crate::config_store::file_settings(file_config, kind, &id);
	for &field in fields {
		let Some(file_value) = file_settings.and_then(|settings| settings.get(field)) else {
			continue;
		};
		if value.get(field).is_some_and(|value| value != file_value) {
			return Err(resource_api_error(ConfigResourceError::Conflict(format!(
				"file-owned {kind}/{id} field cannot be updated in hybrid mode: {field}"
			))));
		}
		value.remove(field);
	}
	Ok(())
}

async fn delete_config_resource(
	State(app): State<App>,
	Path((kind, id)): Path<(String, String)>,
	headers: HeaderMap,
) -> Result<Json<Value>, ErrorResponse> {
	app.ensure_writable()?;
	let kind = parse_api_kind(&kind)?;
	let if_match = parse_if_match(&headers)?;
	if app.state.storage.mode == ConfigStoreMode::File {
		let mut config = read_file_config(&app).await?;
		if !crate::config_store::delete_file_config_resource(&mut config, kind, &id)
			.map_err(resource_api_error)?
		{
			return Err(resource_api_error(ConfigResourceError::NotFound(format!(
				"config resource not found: {kind}/{id}"
			))));
		}
		persist_file_config(&app, &config).await?;
		return Ok(Json(
			serde_json::json!({"status": "success", "message": "Configuration resource deleted successfully"}),
		));
	}

	let store = app.config_resource_store()?;
	with_generation_retry(None, || async {
		let snapshot = store.snapshot(None).await.map_err(resource_api_error)?;
		let Some(old) = snapshot
			.resources
			.iter()
			.find(|resource| resource.kind == kind && resource.id == id)
		else {
			return Err(resource_api_error(ConfigResourceError::NotFound(format!(
				"config resource not found: {kind}/{id}"
			))));
		};
		ensure_revision(if_match, kind, &id, Some(old))?;
		let candidate = crate::config_store::apply_delete(snapshot.resources, kind, &id);
		validate_materialized_config(&app, &candidate).await?;
		store
			.delete(kind, &id, Some(snapshot.generation))
			.await
			.map_err(resource_api_error)
	})
	.await?;
	Ok(Json(serde_json::json!({
		"status": "success",
		"message": "Configuration resource deleted successfully",
	})))
}

async fn validate_materialized_config(
	app: &App,
	resources: &[crate::config_store::ConfigResource],
) -> Result<(), ErrorResponse> {
	let base = app.cfg()?.read_to_string().await?;
	let config_content =
		crate::config_store::materialize_runtime_config(base.as_str(), resources.to_vec())
			.map_err(resource_api_error)?;
	validate_config_in_task(app, config_content)
		.await
		.map_err(|err| ErrorResponse::Status(StatusCode::UNPROCESSABLE_ENTITY, err.to_string()))?;
	Ok(())
}

async fn validate_config_in_task(app: &App, config: String) -> anyhow::Result<()> {
	let state = app.state.clone();
	let resources = crate::resource_manager::ResourceFetcher::cached_or_direct(
		app.resource_manager.clone(),
		state.file_access.clone(),
	);
	let gateway = state.gateway();

	// Boxing these futures keeps their state on the heap, but each nested `poll` still adds its
	// native stack frame to the gateway and HTTP frames already handling this request. In debug
	// builds the generated config-conversion frames are particularly large, so start a new task to
	// have Tokio poll the conversion from the scheduler root instead.
	tokio::spawn(async move {
		crate::types::local::NormalizedLocalConfig::from_expanded(&state, &resources, gateway, config)
			.await
			.map(|_| ())
	})
	.await??;
	Ok(())
}

fn resource_api_error(err: impl Into<anyhow::Error>) -> ErrorResponse {
	let err = err.into();
	let message = err.to_string();
	let status = match err.downcast_ref::<ConfigResourceError>() {
		Some(ConfigResourceError::InvalidRequest(_)) => StatusCode::BAD_REQUEST,
		Some(ConfigResourceError::Conflict(_)) => StatusCode::CONFLICT,
		Some(ConfigResourceError::NotFound(_)) => StatusCode::NOT_FOUND,
		Some(ConfigResourceError::GenerationConflict { .. }) => {
			return ErrorResponse::GenerationConflict(message);
		},
		Some(ConfigResourceError::StaleRevision(_)) => StatusCode::PRECONDITION_FAILED,
		None => StatusCode::INTERNAL_SERVER_ERROR,
	};
	ErrorResponse::Status(status, message)
}

const MAX_GENERATION_ATTEMPTS: usize = 3;

async fn with_generation_retry<T, F, Fut>(
	expected: Option<i64>,
	mut attempt: F,
) -> Result<T, ErrorResponse>
where
	F: FnMut() -> Fut,
	Fut: Future<Output = Result<T, ErrorResponse>>,
{
	let mut remaining = if expected.is_some() {
		0
	} else {
		MAX_GENERATION_ATTEMPTS - 1
	};
	loop {
		match attempt().await {
			Err(ErrorResponse::GenerationConflict(message)) if remaining > 0 => {
				remaining -= 1;
				debug!("{message}; retrying config write against a fresh snapshot");
			},
			other => return other,
		}
	}
}

async fn refresh_base_costs(
	State(app): State<App>,
	Extension(auth): Extension<AuthorizationContext>,
) -> Result<Json<Value>, ErrorResponse> {
	app.ensure_writable()?;
	let configured_file = app.state.model_catalog.sources.iter().find_map(|source| {
		if let crate::ModelCatalogSource::File { file } = source {
			Some(file)
		} else {
			None
		}
	});
	if configured_file.is_none() && app.state.storage.mode == ConfigStoreMode::Hybrid {
		let refreshed = crate::llm::catalog::refresh::fetch_base_catalog().await?;
		let store = app.config_resource_store()?;
		// Re-read and merge on every retry so concurrent custom-cost edits are preserved.
		with_generation_retry(None, || async {
			let snapshot = store.snapshot(None).await.map_err(resource_api_error)?;
			let mut value = snapshot
				.resources
				.iter()
				.find(|resource| resource.kind == ConfigResourceKind::ModelCatalog)
				.map(|resource| resource.value.clone())
				.unwrap_or_else(|| serde_json::json!({}));
			let object = value.as_object_mut().ok_or_else(|| {
				resource_api_error(anyhow::anyhow!("modelCatalog resource must be an object"))
			})?;
			object.insert(
				"base".to_string(),
				serde_json::to_value(&refreshed.catalog)
					.map_err(|err| ErrorResponse::Anyhow(err.into()))?,
			);
			upsert_config_resources(
				&app,
				&auth,
				ConfigResourceKind::ModelCatalog,
				ConfigResourceUpsertRequest {
					resources: vec![crate::config_store::ConfigResourceUpsert { value }],
				},
				Some(snapshot.generation),
				false,
			)
			.await
			.map(|_| ())
		})
		.await?;
		return serde_json::to_value(refreshed)
			.map(Json)
			.map_err(|err| ErrorResponse::Anyhow(err.into()));
	}
	let base_costs_file = if let Some(file) = configured_file {
		file.clone()
	} else {
		let config_source = app.cfg()?;
		let file_path = match &config_source {
			ConfigSource::File(path) => path,
			ConfigSource::Static(_) => {
				return Err(ErrorResponse::String(
					"Cannot refresh base costs for static config".to_string(),
				));
			},
		};
		let dir = file_path.parent().ok_or_else(|| {
			ErrorResponse::String(format!(
				"config file has no parent: {}",
				file_path.display()
			))
		})?;
		dir.join(BASE_COSTS_FILE)
	};

	let refreshed = crate::llm::catalog::refresh::refresh_base_catalog(
		&base_costs_file,
		configured_file.map(|_| app.model_catalog.as_ref()),
	)
	.await?;

	let mut response =
		serde_json::to_value(refreshed).map_err(|e| ErrorResponse::Anyhow(e.into()))?;
	if configured_file.is_none()
		&& let Value::Object(fields) = &mut response
	{
		fields.insert(
			"file".to_string(),
			Value::String(base_costs_file.to_string_lossy().to_string()),
		);
	}
	Ok(Json(response))
}

async fn cost_models(
	State(app): State<App>,
) -> Result<Json<crate::llm::catalog::ModelCatalogModels>, ErrorResponse> {
	Ok(Json(app.model_catalog.list_models()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BudgetStatusQuery {
	api_key_name: Option<String>,
}

async fn budget_status(
	State(app): State<App>,
	Query(query): Query<BudgetStatusQuery>,
) -> Result<Json<crate::http::budget::BudgetStatusResponse>, ErrorResponse> {
	Ok(Json(
		app
			.state
			.budget_policy
			.status(query.api_key_name.as_deref())?,
	))
}

#[derive(serde::Deserialize)]
struct CelRequest {
	expression: String,
	#[serde(default)]
	data: Option<serde_json::Value>,
}

#[derive(serde::Serialize)]
struct CelResponse {
	result: Option<serde_json::Value>,
	error: Option<String>,
}

async fn handle_cel(Json(request): Json<CelRequest>) -> Response {
	// Compile the expression
	let expression = match cel::Expression::new_strict(&request.expression) {
		Ok(expr) => expr,
		Err(e) => {
			let resp = CelResponse {
				result: None,
				error: Some(format!("Failed to compile expression: {}", e)),
			};
			return (StatusCode::BAD_REQUEST, Json(resp)).into_response();
		},
	};

	// Deserialize the input data or use empty data if not provided
	let executor_serde: ExecutorSerde = match request.data {
		Some(data) => match serde_json::from_value(data) {
			Ok(serde) => serde,
			Err(e) => {
				let resp = CelResponse {
					result: None,
					error: Some(format!("Failed to parse input data: {}", e)),
				};
				return (StatusCode::BAD_REQUEST, Json(resp)).into_response();
			},
		},
		_ => ExecutorSerde::default(),
	};

	// Create the executor and evaluate the expression
	let executor = executor_serde.as_executor();
	let resp = match executor.eval(&expression) {
		Ok(value) => match value.json() {
			Ok(json) => CelResponse {
				result: Some(json),
				error: None,
			},
			Err(e) => CelResponse {
				result: None,
				error: Some(format!("Failed to convert result to JSON: {}", e)),
			},
		},
		Err(e) => CelResponse {
			result: None,
			error: Some(format!("Evaluation error: {}", e)),
		},
	};

	(StatusCode::OK, Json(resp)).into_response()
}

async fn search_logs(
	Json(request): Json<crate::telemetry::log_store::SearchRequest>,
) -> Result<Json<crate::telemetry::log_store::SearchResponse>, ErrorResponse> {
	crate::telemetry::log_store::search(request)
		.await
		.map(Json)
		.map_err(ErrorResponse::Anyhow)
}

async fn get_log(
	Json(request): Json<crate::telemetry::log_store::GetRequest>,
) -> Result<Json<crate::telemetry::log_store::GetResponse>, ErrorResponse> {
	crate::telemetry::log_store::get(request)
		.await
		.map(Json)
		.map_err(ErrorResponse::Anyhow)
}

async fn analytics_summary(
	Json(request): Json<crate::telemetry::log_store::AnalyticsSummaryRequest>,
) -> Result<Json<crate::telemetry::log_store::AnalyticsSummaryResponse>, ErrorResponse> {
	crate::telemetry::log_store::analytics_summary(request)
		.await
		.map(Json)
		.map_err(ErrorResponse::Anyhow)
}

async fn tail_logs(
	Json(mut request): Json<crate::telemetry::log_store::TailRequest>,
) -> Result<Sse<ReceiverStream<Result<Event, std::convert::Infallible>>>, ErrorResponse> {
	if !crate::telemetry::log_store::enabled() {
		return Err(ErrorResponse::String(
			crate::telemetry::log_store::STORE_DISABLED.to_string(),
		));
	}
	let mut cursor = request
		.cursor
		.clone()
		.or_else(|| Some(crate::telemetry::log_store::encode_cursor(Utc::now(), "")));
	request.limit = Some(request.limit.unwrap_or(100).clamp(1, 500));

	let (tx, rx) = mpsc::channel(32);
	tokio::spawn(async move {
		let mut poll = tokio::time::interval(Duration::from_secs(1));
		let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
		loop {
			tokio::select! {
				_ = poll.tick() => {
					let mut batch_request = request.clone();
					batch_request.cursor = cursor.clone();
					match crate::telemetry::log_store::tail(batch_request).await {
						Ok(response) => {
							for log in response.logs {
								let next = crate::telemetry::log_store::encode_cursor(log.completed_at, &log.id);
								cursor = Some(next.clone());
								let event = crate::telemetry::log_store::TailEvent {
									entry: log,
									cursor: next,
								};
								let Ok(data) = serde_json::to_string(&event) else {
									continue;
								};
								if tx.send(Ok(Event::default().event("log").data(data))).await.is_err() {
									return;
								}
							}
							if let Some(next) = response.next_cursor {
								cursor = Some(next);
							}
						},
						Err(err) => {
							let event = Event::default()
								.event("error")
								.data(serde_json::json!({ "message": err.to_string() }).to_string());
							let _ = tx.send(Ok(event)).await;
							return;
						},
					}
				},
				_ = heartbeat.tick() => {
					if tx.send(Ok(Event::default().event("heartbeat").data("{}"))).await.is_err() {
						return;
					}
				},
			}
		}
	});

	Ok(Sse::new(ReceiverStream::new(rx)))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::client::{self, Client};

	fn status_of(err: ErrorResponse) -> StatusCode {
		err.into_response().status()
	}

	#[test]
	fn a_stale_internal_snapshot_is_a_conflict_and_a_current_one_is_not() {
		assert!(ensure_expected_generation(None, 7).is_ok());
		assert!(ensure_expected_generation(Some(7), 7).is_ok());

		let err = ensure_expected_generation(Some(6), 7).expect_err("stale pin");
		assert!(
			matches!(err, ErrorResponse::GenerationConflict(_)),
			"a stale pin must be distinguishable from other conflicts"
		);
		assert_eq!(status_of(err), StatusCode::CONFLICT);
	}

	#[tokio::test]
	async fn an_unpinned_write_retries_a_generation_conflict() {
		let attempts = std::cell::Cell::new(0);
		let result = with_generation_retry(None, || async {
			attempts.set(attempts.get() + 1);
			if attempts.get() < 3 {
				return Err(ErrorResponse::GenerationConflict("stale".to_string()));
			}
			Ok(attempts.get())
		})
		.await;
		assert_eq!(result.expect("eventually succeeds"), 3);
		assert_eq!(attempts.get(), 3);
	}

	#[tokio::test]
	async fn generation_retries_are_bounded() {
		let attempts = std::cell::Cell::new(0);
		let result: Result<(), _> = with_generation_retry(None, || async {
			attempts.set(attempts.get() + 1);
			Err(ErrorResponse::GenerationConflict("stale".to_string()))
		})
		.await;
		assert!(result.is_err());
		assert_eq!(attempts.get(), MAX_GENERATION_ATTEMPTS);
	}

	#[tokio::test]
	async fn an_internal_snapshot_conflict_is_returned_to_the_outer_retry() {
		let attempts = std::cell::Cell::new(0);
		let result: Result<(), _> = with_generation_retry(Some(7), || async {
			attempts.set(attempts.get() + 1);
			Err(ErrorResponse::GenerationConflict("stale".to_string()))
		})
		.await;
		assert!(result.is_err());
		assert_eq!(attempts.get(), 1);
	}

	#[tokio::test]
	async fn other_conflicts_are_not_retried() {
		let attempts = std::cell::Cell::new(0);
		let result: Result<(), _> = with_generation_retry(None, || async {
			attempts.set(attempts.get() + 1);
			Err(ErrorResponse::Status(
				StatusCode::CONFLICT,
				"config resource already exists".to_string(),
			))
		})
		.await;
		assert!(result.is_err());
		assert_eq!(attempts.get(), 1);
	}

	fn test_app(read_only: bool) -> App {
		let mut config =
			crate::config::parse_config("{}".to_string(), None).expect("parse default config");
		if read_only {
			config.storage.mode = ConfigStoreMode::ReadOnly;
		}
		let client = Client::new(
			&client::Config {
				resolver_cfg: hickory_resolver::config::ResolverConfig::default(),
				resolver_opts: hickory_resolver::config::ResolverOpts::default(),
				max_ttl: None,
			},
			None,
			crate::BackendConfig::default(),
			None,
		);
		App {
			state: Arc::new(config),
			config_resource_store: None,
			resource_manager: crate::resource_manager::ResourceManager::new(client)
				.expect("resource manager"),
			model_catalog: Arc::new(crate::llm::catalog::ModelCatalog::default()),
		}
	}

	#[tokio::test]
	async fn config_resource_api_does_not_require_client_generations() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::write(&path, "{}").unwrap();
		let mut app = test_app(false);
		let state = Arc::get_mut(&mut app.state).unwrap();
		state.storage.mode = ConfigStoreMode::Hybrid;
		state.xds.local_config = Some(ConfigSource::File(path));
		app.config_resource_store = Some(
			crate::config_store::setup(&crate::database::DatabaseConfig {
				url: format!("sqlite://{}", dir.path().join("config.db").display()),
				max_connections: None,
			})
			.await
			.unwrap(),
		);
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		let mut uid = None;
		for (method, uri, body) in [
			(
				"PUT",
				"/api/config/resources/modelCatalog",
				r#"{"resources":[{"value":{"custom":{}}}]}"#,
			),
			(
				"PUT",
				"/api/config/resources/modelCatalog/default",
				r#"{"value":{"custom":{}}}"#,
			),
			("GET", "/api/config/resources", ""),
			("GET", "/api/config/resources/modelCatalog", ""),
			("DELETE", "/api/config/resources/modelCatalog/default", ""),
		] {
			let response = router
				.clone()
				.oneshot(
					axum::extract::Request::builder()
						.method(method)
						.uri(uri)
						.header("content-type", "application/json")
						.body(axum::body::Body::from(body))
						.unwrap(),
				)
				.await
				.unwrap();
			let status = response.status();
			let body = axum::body::to_bytes(response.into_body(), usize::MAX)
				.await
				.unwrap();
			assert_eq!(status, StatusCode::OK, "{method} {uri}: {body:?}");
			let value: Value = serde_json::from_slice(&body).unwrap();
			assert!(value.get("generation").is_none(), "{method} {uri}: {value}");
			if method != "DELETE" {
				let returned_uid =
					uuid::Uuid::parse_str(value["resources"][0]["uid"].as_str().unwrap()).unwrap();
				assert_eq!(returned_uid, *uid.get_or_insert(returned_uid));
			}
		}
	}

	// Two admins open the same resource; the second save must not silently overwrite the first.
	#[tokio::test]
	async fn if_match_rejects_stale_item_writes() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::write(&path, "{}").unwrap();
		let mut app = test_app(false);
		let state = Arc::get_mut(&mut app.state).unwrap();
		state.storage.mode = ConfigStoreMode::Hybrid;
		state.xds.local_config = Some(ConfigSource::File(path));
		app.config_resource_store = Some(
			crate::config_store::setup(&crate::database::DatabaseConfig {
				url: format!("sqlite://{}", dir.path().join("config.db").display()),
				max_connections: None,
			})
			.await
			.unwrap(),
		);
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		let send = async |method: &str, uri: &str, if_match: Option<&str>, body: &'static str| {
			let mut request = axum::extract::Request::builder()
				.method(method)
				.uri(uri)
				.header("content-type", "application/json");
			if let Some(if_match) = if_match {
				request = request.header("if-match", if_match);
			}
			router
				.clone()
				.oneshot(request.body(axum::body::Body::from(body)).unwrap())
				.await
				.unwrap()
				.status()
		};
		let item = "/api/config/resources/modelCatalog/default";
		let value = r#"{"value":{"custom":{}}}"#;
		assert_eq!(
			send(
				"PUT",
				"/api/config/resources/modelCatalog",
				None,
				r#"{"resources":[{"value":{"custom":{}}}]}"#
			)
			.await,
			StatusCode::OK
		);
		for (if_match, status) in [
			("2", StatusCode::PRECONDITION_FAILED),
			("1", StatusCode::OK),
			("\"1\"", StatusCode::OK),
			("W/\"1\"", StatusCode::OK),
			("*", StatusCode::OK),
			("nope", StatusCode::BAD_REQUEST),
		] {
			assert_eq!(
				send("PUT", item, Some(if_match), value).await,
				status,
				"PUT with If-Match {if_match}"
			);
		}
		assert_eq!(
			send("DELETE", item, Some("2"), "").await,
			StatusCode::PRECONDITION_FAILED
		);
		assert_eq!(send("DELETE", item, Some("1"), "").await, StatusCode::OK);

		let policy = "/api/config/resources/llm.policy/apiKey";
		let value = r#"{"value":{"mode":"optional"}}"#;
		assert_eq!(send("PUT", policy, None, value).await, StatusCode::OK);
		assert_eq!(send("DELETE", policy, Some("1"), "").await, StatusCode::OK);
		assert_eq!(
			send("PUT", policy, Some("1"), value).await,
			StatusCode::PRECONDITION_FAILED
		);
	}

	#[tokio::test]
	async fn if_none_match_rejects_existing_collection_writes() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::write(&path, "{}").unwrap();
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path));
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		let create = async || {
			let request = axum::extract::Request::builder()
				.method("PUT")
				.uri("/api/config/resources/llm.model")
				.header("content-type", "application/json")
				.header("if-none-match", "*")
				.body(axum::body::Body::from(
					r#"{"resources":[{"value":{"name":"openai/*","provider":"openai"}}]}"#,
				))
				.unwrap();
			router.clone().oneshot(request).await.unwrap().status()
		};
		assert_eq!(create().await, StatusCode::OK);
		assert_eq!(create().await, StatusCode::CONFLICT);
	}

	#[tokio::test]
	async fn cel_playground_sample_context_evaluates() {
		let data: Value =
			serde_json::from_str(include_str!("../../../ui/src/pages/celSampleContext.json")).unwrap();
		let resp = handle_cel(Json(CelRequest {
			expression: "1 + 2".to_string(),
			data: Some(data),
		}))
		.await;
		let status = resp.status();
		let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
			.await
			.unwrap();
		assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
		let body: Value = serde_json::from_slice(&body).unwrap();
		assert_eq!(body, serde_json::json!({"result": 3, "error": null}));
	}

	#[tokio::test]
	async fn session_keys_are_never_exposed() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::write(&path, "{}").unwrap();
		let mut app = test_app(false);
		let state = Arc::get_mut(&mut app.state).unwrap();
		state.storage.mode = ConfigStoreMode::Hybrid;
		state.xds.local_config = Some(ConfigSource::File(path.clone()));
		let store = crate::config_store::setup(&crate::database::DatabaseConfig {
			url: format!("sqlite://{}", dir.path().join("config.db").display()),
			max_connections: None,
		})
		.await
		.unwrap();
		let db_key = store.session_key().await.unwrap();
		app.config_resource_store = Some(store);
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		for (method, uri, body, want) in [
			("GET", "/api/config/resources", "", StatusCode::OK),
			(
				"GET",
				"/api/config/resources/session.key",
				"",
				StatusCode::BAD_REQUEST,
			),
			(
				"PUT",
				"/api/config/resources/session.key/default",
				r#"{"value":{"key":"x"}}"#,
				StatusCode::BAD_REQUEST,
			),
			(
				"DELETE",
				"/api/config/resources/session.key/default",
				"",
				StatusCode::BAD_REQUEST,
			),
		] {
			let response = router
				.clone()
				.oneshot(
					axum::extract::Request::builder()
						.method(method)
						.uri(uri)
						.header("content-type", "application/json")
						.body(axum::body::Body::from(body))
						.unwrap(),
				)
				.await
				.unwrap();
			let status = response.status();
			let body = axum::body::to_bytes(response.into_body(), usize::MAX)
				.await
				.unwrap();
			let body = String::from_utf8_lossy(&body);
			assert_eq!(status, want, "{method} {uri}: {body}");
			assert!(!body.contains(&db_key), "{method} {uri}: {body}");
		}
		assert_eq!(
			app
				.config_resource_store
				.unwrap()
				.session_key()
				.await
				.unwrap(),
			db_key
		);
	}

	#[tokio::test]
	async fn effective_config_reports_the_on_disk_file() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let on_disk = "binds:\n- port: 7070\n  listeners: []\n";
		fs_err::write(&path, on_disk).unwrap();
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path));

		let Json(value) = get_effective_config(State(app)).await.unwrap();
		assert_eq!(value, yaml::from_str::<Value>(on_disk).unwrap());
	}

	#[tokio::test]
	async fn config_writes_preserve_yaml_comments_and_validate_before_writing() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));

		for header in ["", "# yaml-language-server: $schema=./custom-schema.json\n"] {
			let original = format!(
				"{header}# My gateway\nbinds:\n- port: 8080\n  listeners: []\n\n# Keep this section\nconfig: {{}} # global settings\n"
			);
			fs_err::write(&path, &original).unwrap();
			let mut updated: Value = yaml::from_str(&original).unwrap();
			updated["binds"][0]["port"] = serde_json::json!(9090);
			let _ = write_config(State(app.clone()), Json(updated.clone()))
				.await
				.unwrap();
			let written = fs_err::read_to_string(&path).unwrap();
			let expected = original.replace("port: 8080", "port: 9090");
			let expected = if header.is_empty() {
				format!("{CONFIG_SCHEMA_HEADER}{expected}")
			} else {
				expected
			};
			assert_eq!(written, expected);
			assert_eq!(yaml::from_str::<Value>(&written).unwrap(), updated);

			let _ = write_config(State(app.clone()), Json(updated.clone()))
				.await
				.unwrap();
			assert_eq!(fs_err::read_to_string(&path).unwrap(), written);

			updated["binds"][0]["port"] = serde_json::json!("invalid");
			assert!(
				write_config(State(app.clone()), Json(updated))
					.await
					.is_err()
			);
			assert_eq!(fs_err::read_to_string(&path).unwrap(), written);
		}
	}

	#[tokio::test]
	async fn raw_config_round_trips_file_text_and_validates_before_writing() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));

		let original = "# yaml-language-server: $schema=./custom-schema.json\n# My gateway\nbinds:\n- port: 8080 # inline\n  listeners: []\n";
		fs_err::write(&path, original).unwrap();
		assert_eq!(get_raw_config(State(app.clone())).await.unwrap(), original);

		// A comment-only change is written byte for byte.
		let commented = format!("{original}# typed in the raw editor\n");
		let _ = write_raw_config(State(app.clone()), yaml_headers(), commented.clone())
			.await
			.unwrap();
		assert_eq!(fs_err::read_to_string(&path).unwrap(), commented);

		// Line endings are kept as well.
		let crlf = commented.replace('\n', "\r\n");
		let _ = write_raw_config(State(app.clone()), yaml_headers(), crlf.clone())
			.await
			.unwrap();
		assert_eq!(fs_err::read_to_string(&path).unwrap(), crlf);
		assert_eq!(get_raw_config(State(app.clone())).await.unwrap(), crlf);

		// The written text is not rewritten: no schema header is added and formatting is kept.
		let unformatted = "binds:\n-   port: 9090\n    listeners: []\n";
		let _ = write_raw_config(State(app.clone()), yaml_headers(), unformatted.to_string())
			.await
			.unwrap();
		assert_eq!(fs_err::read_to_string(&path).unwrap(), unformatted);

		// Invalid configuration is rejected without touching the file.
		for invalid in ["binds:\n- port: invalid\n", "binds: [\n"] {
			assert!(
				write_raw_config(State(app.clone()), yaml_headers(), invalid.to_string())
					.await
					.is_err()
			);
			assert_eq!(fs_err::read_to_string(&path).unwrap(), unformatted);
		}

		let read_only = test_app(true);
		assert!(
			write_raw_config(State(read_only), yaml_headers(), unformatted.to_string())
				.await
				.is_err()
		);
	}

	#[tokio::test]
	async fn raw_config_write_rejects_cross_origin_simple_request_content_types() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let original = "binds:\n- port: 8080\n  listeners: []\n";
		fs_err::write(&path, original).unwrap();
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		let post = |content_type: Option<&str>, body: &str| {
			let mut request = axum::extract::Request::builder()
				.method("POST")
				.uri("/api/config/raw")
				.header("origin", "https://attacker.example");
			if let Some(content_type) = content_type {
				request = request.header("content-type", content_type);
			}
			router.clone().oneshot(
				request
					.body(axum::body::Body::from(body.to_string()))
					.unwrap(),
			)
		};

		// CORS-safelisted content types must not reach the file.
		let rewritten = "binds:\n- port: 9090\n  listeners: []\n";
		for content_type in [
			None,
			Some("text/plain"),
			Some("text/plain;charset=UTF-8"),
			Some("application/x-www-form-urlencoded"),
			Some("multipart/form-data"),
		] {
			let response = post(content_type, rewritten).await.unwrap();
			assert_eq!(
				response.status(),
				StatusCode::UNSUPPORTED_MEDIA_TYPE,
				"{content_type:?}"
			);
			assert_eq!(fs_err::read_to_string(&path).unwrap(), original);
		}

		for content_type in ["application/yaml", "Application/YAML; charset=utf-8"] {
			fs_err::write(&path, original).unwrap();
			let response = post(Some(content_type), rewritten).await.unwrap();
			assert_eq!(response.status(), StatusCode::OK, "{content_type}");
			assert_eq!(fs_err::read_to_string(&path).unwrap(), rewritten);
		}
	}

	fn yaml_headers() -> HeaderMap {
		let mut headers = HeaderMap::new();
		headers.insert(
			http::header::CONTENT_TYPE,
			RAW_CONFIG_CONTENT_TYPE.parse().unwrap(),
		);
		headers
	}

	#[tokio::test]
	async fn runtime_user_uses_standard_attributes_without_log_storage() {
		let app = test_app(false);
		assert!(app.state.logging.database.is_none());
		for (expression, jwt, expected_subject, can_logout) in [
			(None, true, Some("user@example.com"), false),
			(None, true, Some("user@example.com"), true),
			(None, false, Some("basic-user"), false),
			(
				Some("request.headers['x-display-user']"),
				true,
				Some("custom-user"),
				false,
			),
			(Some("null"), true, None, false),
			(Some("null"), true, Some("jwt-user"), true),
			(
				Some("request.headers['missing']"),
				true,
				Some("jwt-user"),
				true,
			),
			(Some("42"), true, None, false),
			(Some("request.headers['missing']"), true, None, false),
		] {
			// Reuse the app to verify updates replace the mapping used by the handler.
			app.state.logging.standard_attributes.store(Arc::new(
				crate::config::standard_attributes(Some(&crate::RawStandardAttributes {
					user: expression.map(str::to_owned),
					group: None,
					session: None,
				}))
				.unwrap(),
			));
			let mut req = axum::extract::Request::builder()
				.uri("http://localhost/api/runtime")
				.header("x-display-user", "custom-user")
				.body(axum::body::Body::empty())
				.unwrap();
			if jwt {
				req.extensions_mut().insert(crate::http::jwt::Claims {
					inner: serde_json::json!({"sub": "jwt-user", "name": "Display Name", "email": "user@example.com"}).as_object().unwrap().clone(),
					..Default::default()
				});
			} else {
				req.extensions_mut().insert(crate::http::basicauth::Claims {
					username: "basic-user".into(),
				});
			}
			if can_logout {
				req
					.extensions_mut()
					.insert(crate::http::oidc::AuthenticatedSession { can_logout });
			}
			let response = get_runtime(State(app.clone()), req).await.into_response();
			assert_eq!(response.headers()["cache-control"], "no-store");
			let body = axum::body::to_bytes(response.into_body(), usize::MAX)
				.await
				.unwrap();
			let runtime: Value = serde_json::from_slice(&body).unwrap();
			let expected = expected_subject
				.map(|subject| {
					serde_json::json!({
						"subject": subject,
						"canLogout": can_logout,
						"name": if jwt { Some("Display Name") } else { None },
						"email": if jwt { Some("user@example.com") } else { None },
					})
				})
				.unwrap_or(Value::Null);
			assert_eq!(runtime["user"], expected, "expression: {expression:?}");
		}
	}

	#[tokio::test]
	async fn ensure_writable_blocks_when_read_only() {
		let app = test_app(true);
		let response = app
			.ensure_writable()
			.expect_err("should be forbidden")
			.into_response();
		assert_eq!(response.status(), StatusCode::FORBIDDEN);
	}

	#[tokio::test]
	async fn ensure_writable_allows_when_not_read_only() {
		let app = test_app(false);
		assert!(app.ensure_writable().is_ok());
	}

	static TEST_UI_ASSETS: Dir<'static> = Dir::new(
		"",
		&[
			include_dir::DirEntry::File(include_dir::File::new(
				"index.html",
				b"<!doctype html><html><head><script src=\"./assets/index.js\"></script></head></html>",
			)),
			include_dir::DirEntry::Dir(Dir::new(
				"assets",
				&[include_dir::DirEntry::File(include_dir::File::new(
					"assets/index.js",
					b"console.log(1)",
				))],
			)),
		],
	);

	#[tokio::test]
	async fn ui_is_served_under_the_configured_base_path() {
		for base_path in ["", "/team/agentgateway"] {
			let app = test_app(true);
			let router = router(
				app.state.clone(),
				app.model_catalog.clone(),
				None,
				app.resource_manager.clone(),
				&TEST_UI_ASSETS,
			);
			let get = |uri: &'static str| {
				let router = router.clone();
				async move {
					let response = router
						.oneshot(
							axum::extract::Request::builder()
								.uri(uri)
								.extension(UiBasePath(agent_core::strng::new(base_path)))
								.body(axum::body::Body::empty())
								.unwrap(),
						)
						.await
						.unwrap();
					let status = response.status();
					let location = response
						.headers()
						.get(http::header::LOCATION)
						.map(|v| v.to_str().unwrap().to_string());
					let body = axum::body::to_bytes(response.into_body(), usize::MAX)
						.await
						.unwrap();
					(status, location, String::from_utf8(body.to_vec()).unwrap())
				}
			};

			let (status, location, _) = get("/").await;
			assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
			assert_eq!(location, Some(format!("{base_path}/ui/")));
			let (status, location, _) = get("/api/auth/login").await;
			assert_eq!(status, StatusCode::SEE_OTHER);
			assert_eq!(location, Some(format!("{base_path}/ui")));
			for uri in ["/ui", "/ui/", "/ui/llm/models", "/ui/settings/ui?tab=1"] {
				let (status, _, body) = get(uri).await;
				assert_eq!(status, StatusCode::OK, "{uri}");
				assert!(
					body.starts_with(&format!(
						"<!doctype html><html><head><base href=\"{base_path}/ui/\"><script"
					)),
					"{uri}: {body}"
				);
			}
			let (status, _, body) = get("/ui/assets/index.js").await;
			assert_eq!(status, StatusCode::OK);
			assert_eq!(body, "console.log(1)");
		}
	}

	#[tokio::test]
	async fn admin_listener_serves_no_ui() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			None,
			app.resource_manager.clone(),
			&TEST_UI_ASSETS,
		);
		let get = |uri: &'static str, admin: bool| {
			let router = router.clone();
			async move {
				let mut req = axum::extract::Request::builder()
					.uri(uri)
					.header(http::header::HOST, "127.0.0.1:15000")
					.body(axum::body::Body::empty())
					.unwrap();
				if admin {
					req.extensions_mut().insert(AdminListener);
				}
				let response = router.oneshot(req).await.unwrap();
				let status = response.status();
				let body = axum::body::to_bytes(response.into_body(), usize::MAX)
					.await
					.unwrap();
				(status, String::from_utf8(body.to_vec()).unwrap())
			}
		};

		fs_err::write(&path, "gateways:\n  default:\n    port: 4000\nui: {}\n").unwrap();
		for uri in ["/", "/ui", "/ui/"] {
			let (status, body) = get(uri, true).await;
			assert_eq!(status, StatusCode::OK, "{uri}");
			assert!(
				body.contains("<a href=\"http://127.0.0.1:4000/ui/\">"),
				"{uri}: {body}"
			);
			assert!(body.contains("config_dump"), "{uri}: {body}");
		}
		for uri in ["/ui/llm/models", "/ui/assets/index.js"] {
			assert_eq!(
				get(uri, true).await,
				(StatusCode::NOT_FOUND, String::new()),
				"{uri}"
			);
		}
		// Another Host still gets the link but no buttons, and no site may frame the page.
		let response = router
			.clone()
			.oneshot(
				axum::extract::Request::builder()
					.uri("/ui/")
					.header(http::header::HOST, "gw.example:15000")
					.extension(AdminListener)
					.body(axum::body::Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.headers()["x-frame-options"], "DENY");
		assert_eq!(
			response.headers()["content-security-policy"],
			"frame-ancestors 'none'"
		);
		let body = axum::body::to_bytes(response.into_body(), usize::MAX)
			.await
			.unwrap();
		let body = String::from_utf8(body.to_vec()).unwrap();
		assert!(body.contains("http://gw.example:4000/ui/"), "{body}");
		assert!(!body.contains("class=\"ui-toggle\""), "{body}");
		// The config preview can show secrets, so only a local Host sees it.
		assert!(!body.contains("<h4>Now</h4>"), "{body}");
		assert!(get("/ui/", true).await.1.contains("<h4>Now</h4>"));
		let response = router
			.clone()
			.oneshot(
				axum::extract::Request::builder()
					.method(http::Method::POST)
					.uri("/ui/")
					.extension(AdminListener)
					.body(axum::body::Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
		for uri in ["/api/runtime", "/api/config", "/cel"] {
			assert_eq!(get(uri, true).await.0, StatusCode::NOT_FOUND, "{uri}");
		}
		// The gateway reaches the same router in memory, without the marker.
		let (status, body) = get("/api/runtime", false).await;
		assert_eq!(status, StatusCode::OK);
		assert!(body.contains("\"gatewayMode\""), "{body}");

		fs_err::write(&path, "gateways:\n  default:\n    port: 4000\n").unwrap();
		let (status, body) = get("/ui/", true).await;
		assert_eq!(status, StatusCode::OK);
		assert!(
			body.contains("Enable UI adds <code>ui: {}</code>"),
			"{body}"
		);
		assert!(body.contains("https://agentgateway.dev/docs/standalone/latest/"));
		assert!(body.contains("data-action=\"enable\""), "{body}");

		fs_err::write(
			&path,
			"gateways:\n  default:\n    port: ${AGW_TEST_UI_PORT_UNSET:-4100}\nui: {}\n",
		)
		.unwrap();
		let (_, body) = get("/ui/", true).await;
		assert!(
			body.contains("<a href=\"http://127.0.0.1:4100/ui/\">"),
			"{body}"
		);

		fs_err::write(&path, "gateways:\n  web:\n    port: 4000\nui: {}\n").unwrap();
		let (_, body) = get("/ui/", true).await;
		assert!(body.contains("doesn't match an HTTP gateway"), "{body}");
		assert!(!body.contains("class=\"ui-toggle\""), "{body}");

		// A file that doesn't parse isn't reported as having no ui section.
		fs_err::write(&path, "gateways: [\n").unwrap();
		let (_, body) = get("/ui/", true).await;
		assert!(body.contains("Couldn't load the config"), "{body}");
		fs_err::write(
			&path,
			"gateways:\n  default:\n    port: 4000\nui:\n  basePath: /agw\n",
		)
		.unwrap();
		let (_, body) = get("/ui/", true).await;
		assert!(
			body.contains("<code>/agw/ui/</code> through your reverse proxy"),
			"{body}"
		);
		assert!(body.contains("data-action=\"disable\""), "{body}");
		// A default gateway without an HTTP listener cannot serve the UI.
		fs_err::write(
			&path,
			"gateways:\n  default:\n    port: 4000\n    listeners:\n    - protocol: TCP\n",
		)
		.unwrap();
		let (_, body) = get("/ui/", true).await;
		assert!(!body.contains("class=\"ui-toggle\""), "{body}");
		fs_err::write(&path, "gateways:\n  default:\n    port: 4000\n").unwrap();

		let post = |uri: &'static str, header: bool, origin: &'static str| {
			let router = router.clone();
			async move {
				let mut req = axum::extract::Request::builder()
					.method(http::Method::POST)
					.uri(uri)
					.header(http::header::HOST, "localhost:15000")
					.header(http::header::ORIGIN, origin)
					.extension(AdminListener);
				if header {
					req = req.header("x-agentgateway-admin", "1");
				}
				let req = req.body(axum::body::Body::empty()).unwrap();
				router.oneshot(req).await.unwrap().status()
			}
		};
		let ok_origin = "http://localhost:15000";
		assert_eq!(
			post("/ui/enable", false, ok_origin).await,
			StatusCode::FORBIDDEN
		);
		assert_eq!(
			post("/ui/enable", true, "http://evil.example").await,
			StatusCode::FORBIDDEN
		);
		assert_eq!(
			post("/ui/disable", true, ok_origin).await,
			StatusCode::CONFLICT
		);
		assert_eq!(
			post("/ui/enable", true, ok_origin).await,
			StatusCode::NO_CONTENT
		);
		let written: Value = yaml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
		assert_eq!(written["ui"], serde_json::json!({}));
		let (_, body) = get("/ui/", true).await;
		assert!(body.contains("data-action=\"disable\""), "{body}");
		assert_eq!(
			post("/ui/enable", true, ok_origin).await,
			StatusCode::CONFLICT
		);
		assert_eq!(
			post("/ui/disable", true, ok_origin).await,
			StatusCode::NO_CONTENT
		);
		let written: Value = yaml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
		assert!(written.get("ui").is_none(), "{written}");
		let (status, message) = toggle_ui(&app, &HeaderMap::new(), true).await.unwrap_err();
		assert_eq!(status, StatusCode::FORBIDDEN);
		assert_eq!(message, "Send this request from the admin page.");
		// DNS rebinding makes a foreign name same-origin, so its Host is refused.
		let mut headers = HeaderMap::new();
		headers.insert(
			http::header::HOST,
			"attacker.example:15000".parse().unwrap(),
		);
		headers.insert(
			http::header::ORIGIN,
			"http://attacker.example:15000".parse().unwrap(),
		);
		headers.insert("x-agentgateway-admin", "1".parse().unwrap());
		let (status, _) = toggle_ui(&app, &headers, true).await.unwrap_err();
		assert_eq!(status, StatusCode::FORBIDDEN);

		// A build without the UI keeps the plain admin index.
		let no_ui = super::router(
			app.state.clone(),
			app.model_catalog.clone(),
			None,
			app.resource_manager.clone(),
			&EMPTY_ASSETS_DIR,
		);
		for (uri, status) in [
			("/", StatusCode::OK),
			("/ui/", StatusCode::NOT_FOUND),
			("/api/runtime", StatusCode::NOT_FOUND),
		] {
			let response = no_ui
				.clone()
				.oneshot(
					axum::extract::Request::builder()
						.uri(uri)
						.extension(AdminListener)
						.body(axum::body::Body::empty())
						.unwrap(),
				)
				.await
				.unwrap();
			assert_eq!(response.status(), status, "{uri}");
			let body = axum::body::to_bytes(response.into_body(), usize::MAX)
				.await
				.unwrap();
			assert!(
				!String::from_utf8_lossy(&body).contains("agentgateway UI"),
				"{uri}"
			);
		}

		let mut xds = test_app(false);
		Arc::get_mut(&mut xds.state).unwrap().xds.address = Some("http://xds.invalid:15010".into());
		let response = super::router(
			xds.state.clone(),
			xds.model_catalog.clone(),
			None,
			xds.resource_manager.clone(),
			&TEST_UI_ASSETS,
		)
		.oneshot(
			axum::extract::Request::builder()
				.uri("/ui/")
				.extension(AdminListener)
				.body(axum::body::Body::empty())
				.unwrap(),
		)
		.await
		.unwrap();
		let body = axum::body::to_bytes(response.into_body(), usize::MAX)
			.await
			.unwrap();
		let body = String::from_utf8(body.to_vec()).unwrap();
		assert!(body.contains("gets its config over XDS"), "{body}");
		assert!(
			!body.contains("ui: {}") && !body.contains("class=\"ui-toggle\""),
			"{body}"
		);

		// ADMIN_UI_ENABLED serves the full UI and its API on the admin port, in both modes.
		let state = Arc::get_mut(&mut xds.state).unwrap();
		state.admin_ui_enabled = true;
		for address in [Some("http://xds.invalid:15010".into()), None] {
			Arc::get_mut(&mut xds.state).unwrap().xds.address = address;
			let router = super::router(
				xds.state.clone(),
				xds.model_catalog.clone(),
				None,
				xds.resource_manager.clone(),
				&TEST_UI_ASSETS,
			);
			for (uri, text) in [("/ui/", "./assets/index.js"), ("/api/runtime", "")] {
				let response = router
					.clone()
					.oneshot(
						axum::extract::Request::builder()
							.uri(uri)
							.extension(AdminListener)
							.body(axum::body::Body::empty())
							.unwrap(),
					)
					.await
					.unwrap();
				assert_eq!(response.status(), StatusCode::OK, "{uri}");
				let body = axum::body::to_bytes(response.into_body(), usize::MAX)
					.await
					.unwrap();
				assert!(String::from_utf8_lossy(&body).contains(text), "{uri}");
			}
		}
	}

	#[tokio::test]
	async fn admin_toggles_validate_the_hybrid_config() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		fs_err::write(&path, "{}\n").unwrap();
		let mut app = test_app(false);
		let state = Arc::get_mut(&mut app.state).unwrap();
		state.storage.mode = ConfigStoreMode::Hybrid;
		state.xds.local_config = Some(ConfigSource::File(path.clone()));
		app.config_resource_store = Some(
			crate::config_store::setup(&crate::database::DatabaseConfig {
				url: format!("sqlite://{}", dir.path().join("config.db").display()),
				max_connections: None,
			})
			.await
			.unwrap(),
		);
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			app.config_resource_store.clone(),
			app.resource_manager.clone(),
			&TEST_UI_ASSETS,
		);
		let send = |method: &'static str, uri: &'static str, body: &'static str, admin: bool| {
			let router = router.clone();
			async move {
				let mut req = axum::extract::Request::builder()
					.method(method)
					.uri(uri)
					.header(http::header::HOST, "localhost:15000")
					.header(http::header::ORIGIN, "http://localhost:15000")
					.header("x-agentgateway-admin", "1")
					.header("content-type", "application/json")
					.body(axum::body::Body::from(body))
					.unwrap();
				if admin {
					req.extensions_mut().insert(AdminListener);
				}
				let response = router.oneshot(req).await.unwrap();
				let status = response.status();
				let body = axum::body::to_bytes(response.into_body(), usize::MAX)
					.await
					.unwrap();
				(status, String::from_utf8(body.to_vec()).unwrap())
			}
		};

		// The default gateway lives only in the database; the merged config can still attach the UI.
		let (status, body) = send(
			"PUT",
			"/api/config/resources/traffic.gateway",
			r#"{"resources":[{"value":{"name":"default","port":4000}}]}"#,
			false,
		)
		.await;
		assert_eq!(status, StatusCode::OK, "{body}");
		let (_, body) = send("GET", "/ui/", "", true).await;
		assert!(body.contains("data-action=\"enable\""), "{body}");
		let (status, body) = send("POST", "/ui/enable", "", true).await;
		assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

		// Database UI policies need the file's ui section, so it cannot be removed.
		let (status, body) = send(
			"PUT",
			"/api/config/resources/ui.policy/csrf",
			r#"{"value":{}}"#,
			false,
		)
		.await;
		assert_eq!(status, StatusCode::OK, "{body}");
		let (_, body) = send("GET", "/ui/", "", true).await;
		assert!(body.contains("The UI is served at"), "{body}");
		assert!(!body.contains("class=\"ui-toggle\""), "{body}");
		let (status, _) = send("POST", "/ui/disable", "", true).await;
		assert_eq!(status, StatusCode::CONFLICT);
		let written: Value = yaml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
		assert_eq!(written["ui"], serde_json::json!({}));
	}

	#[tokio::test]
	async fn admin_page_explains_read_only_mode() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let mut app = test_app(true);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));
		let router = router(
			app.state.clone(),
			app.model_catalog.clone(),
			None,
			app.resource_manager.clone(),
			&TEST_UI_ASSETS,
		);
		for (config, hint) in [
			(
				"gateways:\n  default:\n    port: 4000\nui: {}\n",
				"Turn it off",
			),
			("gateways:\n  default:\n    port: 4000\n", "Turn it on"),
		] {
			fs_err::write(&path, config).unwrap();
			let response = router
				.clone()
				.oneshot(
					axum::extract::Request::builder()
						.uri("/ui/")
						.header(http::header::HOST, "127.0.0.1:15000")
						.extension(AdminListener)
						.body(axum::body::Body::empty())
						.unwrap(),
				)
				.await
				.unwrap();
			let body = axum::body::to_bytes(response.into_body(), usize::MAX)
				.await
				.unwrap();
			let body = String::from_utf8(body.to_vec()).unwrap();
			assert!(body.contains(READ_ONLY_NOTE), "{body}");
			assert!(body.contains(hint), "{body}");
			assert!(!body.contains("class=\"ui-toggle\""), "{body}");
		}
	}

	#[tokio::test]
	async fn startup_log_names_the_gateway_ui() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.yaml");
		let mut app = test_app(false);
		Arc::get_mut(&mut app.state).unwrap().xds.local_config = Some(ConfigSource::File(path.clone()));
		for (config, expected) in [
			(
				"gateways:\n  default:\n    port: ${AGW_TEST_UI_PORT_UNSET:-4100}\nui: {}\n",
				"serving UI at http://localhost:4100/ui/",
			),
			(
				"gateways:\n  web:\n    port: 4000\nui: {}\n",
				"not serving the UI: the ui section isn't attached to a gateway. Set ui.gateways, or add a gateway named default",
			),
			(
				"gateways:\n  default:\n    port: 4000\nui: {}\n",
				"serving UI at http://localhost:4000/ui/",
			),
			(
				"gateways:\n  default:\n    port: 4000\nui:\n  basePath: /agw\n",
				"serving UI through your reverse proxy at /agw/ui/",
			),
			(
				"gateways:\n  default:\n    port: 4000\n",
				"not serving the UI: add `ui: {}` to the config to serve it on the default gateway",
			),
			(
				"gateways:\n  default:\n    port: 4000\n    listeners:\n    - hostname: agw.example.com\nui: {}\n",
				"serving UI at http://agw.example.com:4000/ui/",
			),
			(
				"gateways:\n  default:\n    port: 4000\n    listeners:\n    - hostname: '*.example.com'\nui: {}\n",
				"serving UI at http://localhost:4000/ui/",
			),
			(
				"gateways:\n  default:\n    port: 4000\n    listeners:\n    - hostname: '::1'\nui: {}\n",
				"serving UI at http://[::1]:4000/ui/",
			),
		] {
			fs_err::write(&path, config).unwrap();
			assert_eq!(
				startup_ui_message(&app.state, None).await.as_deref(),
				Some(expected)
			);
		}

		// ADMIN_UI_ENABLED adds the admin port, or names only it when no gateway serves the UI.
		Arc::get_mut(&mut app.state).unwrap().admin_ui_enabled = true;
		let admin = format!("http://{}/ui/", app.state.admin_addr);
		for (config, expected) in [
			(
				"gateways:\n  default:\n    port: 4000\nui: {}\n",
				format!("serving UI at http://localhost:4000/ui/, and at {admin}"),
			),
			(
				"gateways:\n  default:\n    port: 4000\n",
				format!("serving UI at {admin}"),
			),
		] {
			fs_err::write(&path, config).unwrap();
			assert_eq!(startup_ui_message(&app.state, None).await, Some(expected));
		}
	}

	#[test]
	fn ui_base_path_is_validated() {
		for input in ["", "/agw", "/team/agw"] {
			assert!(validate_ui_base_path(input).is_ok(), "{input}");
		}
		for input in ["/", "/agw/", "agw", "//agw", "/a\"b", "/a?x=1", "/a b"] {
			assert!(validate_ui_base_path(input).is_err(), "{input}");
		}
	}
}
