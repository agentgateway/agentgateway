use std::env;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::sync::OnceCell;

const API_KEY_VARS: &[&str] = &[
	"ANTHROPIC_API_KEY",
	"AZURE_OPENAI_API_KEY",
	"COHERE_API_KEY",
	"DATABRICKS_TOKEN",
	"DEEPSEEK_API_KEY",
	"FIREWORKS_API_KEY",
	"GEMINI_API_KEY",
	"GOOGLE_API_KEY",
	"GOOGLE_CLOUD_API_KEY",
	"GROQ_API_KEY",
	"HF_TOKEN",
	"MISTRAL_API_KEY",
	"OPENAI_API_KEY",
	"OPENCODE_API_KEY",
	"OPENROUTER_API_KEY",
	"PERPLEXITY_API_KEY",
	"TOGETHER_API_KEY",
	"XAI_API_KEY",
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelHints {
	api_key_env_vars: Vec<&'static str>,
	clouds: Clouds,
}

/// Passive signals only. A missing hint can still mean metadata-based auth.
#[derive(Serialize)]
struct Clouds {
	aws: AwsHints,
	gcp: GcpHints,
	azure: AzureHints,
}

#[derive(Serialize)]
struct AwsHints {
	credentials: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	region: Option<String>,
}

#[derive(Serialize)]
struct GcpHints {
	credentials: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	project: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	location: Option<String>,
}

#[derive(Serialize)]
struct AzureHints {
	credentials: bool,
}

pub(super) async fn get() -> &'static ModelHints {
	static HINTS: OnceCell<ModelHints> = OnceCell::const_new();
	HINTS.get_or_init(detect).await
}

async fn detect() -> ModelHints {
	let present = |name: &str| env::var_os(name).is_some_and(|v| !v.is_empty());
	let api_key_env_vars = API_KEY_VARS
		.iter()
		.copied()
		.filter(|name| present(name))
		.collect();

	let gcp = match crate::http::auth::gcp::adc::adc_path() {
		Some(path) => tokio::fs::try_exists(path).await.unwrap_or(false),
		None => false,
	};
	let azure = (present("AZURE_TENANT_ID")
		&& present("AZURE_CLIENT_ID")
		&& (present("AZURE_CLIENT_SECRET") || present("AZURE_FEDERATED_TOKEN_FILE")))
		|| present("IDENTITY_ENDPOINT")
		|| present("MSI_ENDPOINT");

	let aws_config = env::var_os("AWS_CONFIG_FILE")
		.map(PathBuf::from)
		.or_else(|| env::home_dir().map(|home| home.join(".aws/config")));
	let profile = match env::var("AWS_PROFILE").as_deref() {
		Ok(name) if !name.is_empty() && name != "default" => format!("profile {name}"),
		_ => "default".to_owned(),
	};
	let (aws_config, gcloud) = tokio::join!(read_config(aws_config.as_deref()), gcloud_config());

	let credentials_path = env::var_os("AWS_SHARED_CREDENTIALS_FILE")
		.map(PathBuf::from)
		.or_else(|| env::home_dir().map(|home| home.join(".aws/credentials")));
	let configured =
		|key| setting(aws_config.as_deref(), &profile, key).is_some_and(|v| !v.is_empty());
	let aws = (present("AWS_ACCESS_KEY_ID") && present("AWS_SECRET_ACCESS_KEY"))
		|| (present("AWS_WEB_IDENTITY_TOKEN_FILE") && present("AWS_ROLE_ARN"))
		|| present("AWS_CONTAINER_CREDENTIALS_FULL_URI")
		|| present("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
		|| (configured("aws_access_key_id") && configured("aws_secret_access_key"))
		|| configured("credential_process")
		|| configured("sso_session")
		|| configured("sso_start_url")
		|| (configured("role_arn") && configured("web_identity_token_file"))
		|| match credentials_path {
			Some(path) => tokio::fs::metadata(path)
				.await
				.is_ok_and(|m| m.is_file() && m.len() > 0),
			None => false,
		};

	// Only expose values shaped like the expected cloud identifiers.
	let first_valid = |names: &[&str], fallback: Option<&str>, pattern: &str| {
		let pattern = Regex::new(pattern).unwrap();
		names
			.iter()
			.filter_map(|name| env::var(name).ok())
			.chain(fallback.map(str::to_owned))
			.find(|value| pattern.is_match(value))
	};
	ModelHints {
		api_key_env_vars,
		clouds: Clouds {
			aws: AwsHints {
				credentials: aws,
				region: first_valid(
					&["AWS_REGION", "AWS_DEFAULT_REGION"],
					setting(aws_config.as_deref(), &profile, "region"),
					r"^[a-z]{2}(-[a-z]{2,10}){1,3}-[0-9]{1,2}$",
				),
			},
			gcp: GcpHints {
				credentials: gcp,
				project: first_valid(
					&[
						"GOOGLE_CLOUD_PROJECT",
						"GCLOUD_PROJECT",
						"CLOUDSDK_CORE_PROJECT",
					],
					setting(gcloud.as_deref(), "core", "project"),
					r"^[a-z][a-z0-9-]{4,28}[a-z0-9]$",
				),
				location: first_valid(
					&["GOOGLE_CLOUD_LOCATION", "CLOUDSDK_COMPUTE_REGION"],
					setting(gcloud.as_deref(), "compute", "region"),
					r"^(global|us|eu|[a-z]{2,12}-[a-z]{3,10}[0-9]{1,2})$",
				),
			},
			azure: AzureHints { credentials: azure },
		},
	}
}

async fn gcloud_config() -> Option<String> {
	let dir = env::var_os("CLOUDSDK_CONFIG")
		.map(PathBuf::from)
		.or_else(|| env::home_dir().map(|home| home.join(".config/gcloud")))?;
	let active = match env::var("CLOUDSDK_ACTIVE_CONFIG_NAME") {
		Ok(name) => name,
		Err(_) => read_config(Some(&dir.join("active_config")))
			.await
			.unwrap_or_else(|| "default".to_owned()),
	};
	let name = active.trim();
	if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
		return None;
	}
	read_config(Some(
		&dir.join("configurations").join(format!("config_{name}")),
	))
	.await
}

async fn read_config(path: Option<&Path>) -> Option<String> {
	const LIMIT: u64 = 256 * 1024;
	let path = path?;
	let metadata = tokio::fs::metadata(path).await.ok()?;
	if !metadata.is_file() || metadata.len() > LIMIT {
		return None;
	}
	let mut contents = String::new();
	let file = tokio::fs::File::open(path).await.ok()?;
	let size = file
		.take(LIMIT + 1)
		.read_to_string(&mut contents)
		.await
		.ok()?;
	(size as u64 <= LIMIT).then_some(contents)
}

fn setting<'a>(config: Option<&'a str>, section: &str, key: &str) -> Option<&'a str> {
	let mut active = false;
	for line in config?.lines() {
		let line = line.split(['#', ';']).next()?.trim();
		if line.starts_with('[') {
			active = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) == Some(section);
		} else if active
			&& let Some((name, value)) = line.split_once('=')
			&& name.trim_end() == key
		{
			return Some(value.trim());
		}
	}
	None
}
