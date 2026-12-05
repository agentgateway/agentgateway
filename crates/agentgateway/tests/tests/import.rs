//! End-to-end tests for `agentgateway import`.
//!
//! Each case under `src/tests/import/litellm/e2e` is a LiteLLM config (`<case>.yaml`) and the
//! behaviour it must produce (`<case>.expect.yaml`). The config is imported, the result is run as a
//! gateway against mock upstreams, and the expectations are checked. Adding a case needs no code.
//!
//! When `AGW_TEST_LITELLM` names a `litellm` executable, the same requests and expectations also
//! run against a LiteLLM proxy started from the source config. That half is skipped when the
//! variable is unset, unless `AGW_TEST_REQUIRE_LITELLM` is set. To run it locally:
//!
//! ```sh
//! pip install 'litellm[proxy]'
//! AGW_TEST_LITELLM=$(which litellm) cargo test -p agentgateway --test integration import
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use agentgateway::import::{ImportOptions, import_config_with_options};
use agentgateway::yaml;
use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use wiremock::matchers::{method, path};

use crate::common::gateway::AgentGateway;
use crate::common::prelude::*;

// LiteLLM refuses to start without a master key, so every request carries this one.
const CLIENT_KEY: &str = "e2e-0123456789abcdef0123456789abcdef";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Case {
	/// Mock upstreams by name. `primary` is exported to the config as `UPSTREAM_PRIMARY`.
	upstreams: BTreeMap<String, Upstream>,
	requests: Vec<CaseRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upstream {
	#[serde(default = "ok_status")]
	status: u16,
}

fn ok_status() -> u16 {
	StatusCode::OK.as_u16()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CaseRequest {
	body: Value,
	expect: Expect,
	/// Replaces `expect` for one gateway, where the imported behaviour is known to differ.
	agentgateway: Option<Expect>,
	litellm: Option<Expect>,
}

#[derive(Clone, Copy)]
enum Gateway {
	AgentGateway,
	LiteLlm,
}

impl CaseRequest {
	fn expect(&self, gateway: Gateway) -> &Expect {
		match gateway {
			Gateway::AgentGateway => self.agentgateway.as_ref(),
			Gateway::LiteLlm => self.litellm.as_ref(),
		}
		.unwrap_or(&self.expect)
	}
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Expect {
	status: u16,
	/// Must be a subset of the response body.
	body: Option<Value>,
	/// The upstream that must receive the request, once; the checks below apply to what it
	/// received. Without one, no upstream may receive the request.
	upstream: Option<String>,
	/// Upstreams that must also receive it, such as a failing primary. No other upstream may.
	#[serde(default)]
	tried: Vec<String>,
	upstream_body: Option<Value>,
	#[serde(default)]
	upstream_headers: BTreeMap<String, String>,
	/// Waits this long before sending, for state a gateway updates after it has responded, such
	/// as evicting a failed upstream.
	#[serde(default, with = "agent_core::serdes::serde_dur")]
	wait: Duration,
}

struct Upstreams {
	mocks: BTreeMap<String, MockServer>,
}

impl Upstreams {
	async fn start(case: &Case) -> Self {
		let mut mocks = BTreeMap::new();
		for (name, upstream) in &case.upstreams {
			let mock = MockServer::start().await;
			Mock::given(method("POST"))
				.and(path("/v1/chat/completions"))
				.respond_with(ResponseTemplate::new(upstream.status).set_body_raw(
					include_bytes!("../../../llm/src/tests/response/completions/basic.json").as_slice(),
					"application/json",
				))
				.mount(&mock)
				.await;
			mocks.insert(name.clone(), mock);
		}
		Self { mocks }
	}

	fn env(&self) -> impl Iterator<Item = (String, String)> {
		self.mocks.iter().map(|(name, mock)| {
			(
				format!("UPSTREAM_{}", name.to_uppercase()),
				format!("{}/v1", mock.uri()),
			)
		})
	}

	/// The completion requests each upstream has received. LiteLLM also lists models at startup.
	async fn received(&self) -> BTreeMap<&str, Vec<wiremock::Request>> {
		let mut received = BTreeMap::new();
		for (name, mock) in &self.mocks {
			let mut requests = mock
				.received_requests()
				.await
				.expect("request recording should be enabled");
			requests.retain(|request| request.method == Method::POST);
			received.insert(name.as_str(), requests);
		}
		received
	}

	/// Checks which upstreams received a request beyond the `seen` earlier ones, then the request
	/// `expect.upstream` received.
	async fn check(&self, expect: &Expect, seen: &BTreeMap<&str, usize>) -> anyhow::Result<()> {
		for name in expect.upstream.iter().chain(&expect.tried) {
			ensure!(self.mocks.contains_key(name), "unknown upstream {name}");
		}
		let mut received = self.received().await;
		for (other, requests) in &received {
			let new = requests.len() - seen[other];
			if expect.upstream.as_deref() == Some(*other) {
				ensure!(new == 1, "upstream {other} received {new} requests, want 1");
			} else if expect.tried.iter().any(|tried| tried == other) {
				ensure!(new > 0, "upstream {other} received no request");
			} else {
				ensure!(
					new == 0,
					"upstream {other} received {new} unexpected requests"
				);
			}
		}
		let Some(name) = &expect.upstream else {
			return Ok(());
		};
		let request = received.remove(name.as_str()).unwrap().pop().unwrap();
		if let Some(want) = &expect.upstream_body {
			let got: Value = serde_json::from_slice(&request.body)?;
			ensure!(
				is_json_subset(want, &got),
				"upstream {name} body: want={want} got={got}"
			);
		}
		for (header, want) in &expect.upstream_headers {
			let got = request
				.headers
				.get(header)
				.and_then(|value| value.to_str().ok());
			ensure!(
				got == Some(want),
				"upstream {name} header {header}: want={want:?} got={got:?}"
			);
		}
		Ok(())
	}
}

async fn run_requests(
	case: &Case,
	gateway: Gateway,
	upstreams: &Upstreams,
	port: u16,
) -> anyhow::Result<()> {
	let client = reqwest::Client::builder()
		.timeout(Duration::from_secs(60))
		.no_proxy()
		.build()?;
	for (index, request) in case.requests.iter().enumerate() {
		let expect = request.expect(gateway);
		tokio::time::sleep(expect.wait).await;
		run_request(&client, port, &request.body, expect, upstreams)
			.await
			.with_context(|| format!("requests[{index}]"))?;
	}
	Ok(())
}

async fn run_request(
	client: &reqwest::Client,
	port: u16,
	body: &Value,
	expect: &Expect,
	upstreams: &Upstreams,
) -> anyhow::Result<()> {
	let seen = upstreams
		.received()
		.await
		.into_iter()
		.map(|(name, requests)| (name, requests.len()))
		.collect();
	let response = client
		.post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
		.bearer_auth(CLIENT_KEY)
		.header(header::CONTENT_TYPE, "application/json")
		.body(serde_json::to_vec(body)?)
		.send()
		.await?;
	let status = response.status();
	// The gateway records the upstream outcome when the body ends; later requests may rely on it.
	let response_body = response.bytes().await?;
	ensure!(
		status.as_u16() == expect.status,
		"status: want={} got={status}",
		expect.status
	);
	if let Some(want) = &expect.body {
		let got: Value = serde_json::from_slice(&response_body)?;
		ensure!(is_json_subset(want, &got), "body: want={want} got={got}");
	}
	upstreams.check(expect, &seen).await
}

async fn run_agentgateway(case: &Case, source: &str) -> anyhow::Result<()> {
	let upstreams = Upstreams::start(case).await;
	let dir = tempfile::tempdir()?;
	let options = ImportOptions {
		database_url: format!("sqlite://{}", dir.path().join("data.db").display()),
	};
	let mut imported = import_config_with_options("litellm", source, &options)?.config;
	imported["gateways"]["default"]["port"] = json!("$PORT");
	imported["gateways"]["default"]["bindAddress"] = json!("127.0.0.1");
	let mut config = yaml::to_string(&imported)?;
	let mut env = upstreams.env().collect::<Vec<_>>();
	// Longest first, so a name that is a prefix of another cannot corrupt the longer one.
	env.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
	for (name, value) in env {
		config = config.replace(&format!("${name}"), &value);
	}
	let gateway = AgentGateway::new(config).await?;
	let result = run_requests(case, Gateway::AgentGateway, &upstreams, gateway.port()).await;
	gateway.shutdown().await;
	result
}

async fn run_litellm(case: &Case, bin: &str, source: &Path) -> anyhow::Result<()> {
	let upstreams = Upstreams::start(case).await;
	let port = std::net::TcpListener::bind("127.0.0.1:0")?
		.local_addr()?
		.port();
	let mut proxy = tokio::process::Command::new(bin)
		.arg("--config")
		.arg(source)
		.args(["--host", "127.0.0.1", "--port", &port.to_string()])
		// Keep the caller's environment and .env files out: LiteLLM migrates the database
		// DATABASE_URL names.
		.env_clear()
		.envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
		.env("LITELLM_MODE", "PRODUCTION")
		.env("PYTHON_DOTENV_DISABLED", "1")
		.envs(upstreams.env())
		.env("LITELLM_MASTER_KEY", CLIENT_KEY)
		.stdout(Stdio::null())
		.kill_on_drop(true)
		.spawn()
		.with_context(|| format!("failed to start {bin}"))?;
	let client = reqwest::Client::builder()
		.timeout(Duration::from_secs(5))
		.no_proxy()
		.build()?;
	let ready = format!("http://127.0.0.1:{port}/health/liveliness");
	let start = std::time::Instant::now();
	while !client
		.get(&ready)
		.send()
		.await
		.is_ok_and(|response| response.status().is_success())
	{
		if let Some(status) = proxy.try_wait()? {
			bail!("litellm exited before becoming ready: {status}");
		}
		ensure!(
			start.elapsed() < Duration::from_secs(120),
			"timeout waiting for litellm"
		);
		tokio::time::sleep(Duration::from_millis(200)).await;
	}
	run_requests(case, Gateway::LiteLlm, &upstreams, port).await
}

/// Returns the `litellm` executable `AGW_TEST_LITELLM` names, or `None` to skip the LiteLLM half
/// when it is unset and `AGW_TEST_REQUIRE_LITELLM` is not.
fn litellm_bin() -> Option<String> {
	let env_var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
	let Some(bin) = env_var("AGW_TEST_LITELLM") else {
		assert!(
			env_var("AGW_TEST_REQUIRE_LITELLM").is_none(),
			"AGW_TEST_REQUIRE_LITELLM is set, but AGW_TEST_LITELLM is not"
		);
		eprintln!("skipping LiteLLM comparison because AGW_TEST_LITELLM is unset");
		return None;
	};
	Some(bin)
}

fn litellm_cases() -> Vec<PathBuf> {
	let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/import/litellm/e2e");
	let (mut cases, sources): (Vec<_>, Vec<_>) = std::fs::read_dir(&dir)
		.unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display()))
		.map(|entry| entry.expect("directory entry").path())
		.filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "yaml"))
		.partition(|path| path.to_string_lossy().ends_with(".expect.yaml"));
	for source in sources {
		let expect = source.with_extension("expect.yaml");
		assert!(cases.contains(&expect), "{} is missing", expect.display());
	}
	cases.sort();
	cases
}

#[tokio::test]
async fn imported_litellm_configs_behave_as_expected() {
	let litellm = litellm_bin();
	let cases = litellm_cases();
	assert!(!cases.is_empty(), "no import e2e cases found");

	let mut failures = Vec::new();
	for expect_path in cases {
		let source_path = PathBuf::from(
			expect_path
				.to_string_lossy()
				.replace(".expect.yaml", ".yaml"),
		);
		let name = source_path.file_stem().unwrap().to_string_lossy();
		let read = |path: &Path| {
			std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
		};
		let source = read(&source_path);
		let case: Case = yaml::from_str(&read(&expect_path))
			.unwrap_or_else(|e| panic!("{}: {e}", expect_path.display()));

		if let Err(e) = run_agentgateway(&case, &source).await {
			failures.push(format!("{name} (agentgateway): {e:#}"));
		}
		if let Some(bin) = &litellm
			&& let Err(e) = run_litellm(&case, bin, &source_path).await
		{
			failures.push(format!("{name} (litellm): {e:#}"));
		}
	}
	assert!(failures.is_empty(), "{}", failures.join("\n"));
}
