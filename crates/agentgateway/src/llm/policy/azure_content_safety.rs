use agent_core::strng;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::http::auth::{AuthorizationLocation, BackendAuth, BackendAuthKind};
use crate::http::jwt::Claims;
use crate::llm::policy::{
	AnalyzeTextConfig, AzureContentSafety, DetectJailbreakConfig, prepare_guardrail_request,
};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{Backend, BackendTrafficPolicy, ResourceName, RetryableBackendPolicies};

// ---------------------------------------------------------------------------
// Analyze Text types
// ---------------------------------------------------------------------------

/// Request body for the Azure Content Safety Analyze Text API
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeTextRequest {
	/// The text to be analyzed (max 10,000 Unicode characters)
	pub text: String,
	/// The categories to analyze. If empty, all categories are analyzed.
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub categories: Vec<TextCategory>,
	/// The names of blocklists to check
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub blocklist_names: Vec<String>,
	/// When true, further analysis stops if a blocklist is hit
	#[serde(skip_serializing_if = "Option::is_none")]
	pub halt_on_blocklist_hit: Option<bool>,
	/// Output type: FourSeverityLevels or EightSeverityLevels
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output_type: Option<AnalyzeTextOutputType>,
}

/// Output severity level granularity
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AnalyzeTextOutputType {
	/// Severity values: 0, 2, 4, 6
	FourSeverityLevels,
	/// Severity values: 0, 1, 2, 3, 4, 5, 6, 7
	EightSeverityLevels,
}

/// Harm categories supported by Azure Content Safety
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TextCategory {
	Hate,
	SelfHarm,
	Sexual,
	Violence,
}

/// Response from the Analyze Text API
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AnalyzeTextResponse {
	/// Blocklist match results
	pub blocklists_match: Vec<TextBlocklistMatch>,
	/// Category analysis results
	pub categories_analysis: Vec<TextCategoriesAnalysis>,
}

/// A blocklist match result
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct TextBlocklistMatch {
	pub blocklist_name: String,
	pub blocklist_item_id: String,
	pub blocklist_item_text: String,
}

/// Category analysis result with severity score
#[derive(Debug, Clone, Deserialize)]
pub struct TextCategoriesAnalysis {
	pub category: String,
	pub severity: i32,
}

impl AnalyzeTextResponse {
	/// Categories whose severity meets their configured threshold, paired with
	/// that threshold. With `category_thresholds`, omitted categories are off;
	/// otherwise `severity_threshold` (default 2) applies to every category.
	pub fn tripped_categories(
		&self,
		config: &AnalyzeTextConfig,
	) -> Vec<(&TextCategoriesAnalysis, i32)> {
		match &config.category_thresholds {
			Some(ct) => self
				.categories_analysis
				.iter()
				.filter_map(|c| {
					ct.threshold_for(&c.category)
						.filter(|&t| c.severity >= t)
						.map(|t| (c, t))
				})
				.collect(),
			None => {
				let threshold = config.severity_threshold.unwrap_or(2);
				self
					.categories_analysis
					.iter()
					.filter(|c| c.severity >= threshold)
					.map(|c| (c, threshold))
					.collect()
			},
		}
	}

	/// Returns true if any category trips its threshold, or a blocklist matched.
	pub fn is_blocked(&self, config: &AnalyzeTextConfig) -> bool {
		!self.blocklists_match.is_empty() || !self.tripped_categories(config).is_empty()
	}
}

// ---------------------------------------------------------------------------
// Detect Jailbreak types
// ---------------------------------------------------------------------------

/// Request body for the Detect Text Jailbreak API
#[derive(Debug, Clone, Serialize)]
pub struct DetectJailbreakRequest {
	/// The text to check for jailbreak attempts (max 1,000 Unicode characters)
	pub text: String,
}

/// Response from the Detect Text Jailbreak API
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DetectJailbreakResponse {
	pub jailbreak_analysis: JailbreakAnalysisResult,
}

/// Jailbreak analysis result
#[derive(Debug, Clone, Deserialize, Default)]
pub struct JailbreakAnalysisResult {
	pub detected: bool,
}

impl DetectJailbreakResponse {
	pub fn jailbreak_detected(&self) -> bool {
		self.jailbreak_analysis.detected
	}
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Extract hostname from the root config endpoint.
fn resolve_host(root: &AzureContentSafety) -> agent_core::strng::Strng {
	let endpoint = root.endpoint.as_str().trim_end_matches('/');
	let host_str = endpoint
		.strip_prefix("https://")
		.or_else(|| endpoint.strip_prefix("http://"))
		.unwrap_or(endpoint);
	strng::new(host_str)
}

/// Build the common set of backend policies from the root config.
/// User-provided policies come first so they take precedence during resolution;
/// system TLS and implicit Azure auth are appended as fallbacks.
pub(crate) fn build_policies(root: &AzureContentSafety) -> RetryableBackendPolicies {
	root.policies.map_policies(|user| {
		user
			.into_iter()
			.map(with_default_key_location)
			.chain([
				BackendTrafficPolicy::BackendTLS(crate::http::backendtls::SYSTEM_TRUST.clone()),
				BackendTrafficPolicy::backend_auth(BackendAuthKind::Azure(root.cached_azure_auth.clone())),
			])
			.collect()
	})
}

/// Content Safety reads resource keys from `Ocp-Apim-Subscription-Key`, not
/// `Authorization: Bearer`, so key auth without an explicit location defaults there.
fn with_default_key_location(mut policy: BackendTrafficPolicy) -> BackendTrafficPolicy {
	if let BackendTrafficPolicy::BackendAuth(BackendAuth {
		kind: Some(BackendAuthKind::Key { location, .. }),
		..
	}) = &mut policy
		&& location.is_none()
	{
		*location = Some(AuthorizationLocation::Header {
			name: ::http::HeaderName::from_static("ocp-apim-subscription-key"),
			prefix: None,
		});
	}
	policy
}

/// Send an arbitrary JSON POST to an Azure Content Safety sub-path and
/// return the deserialized response.
async fn send_content_safety_request<Req: Serialize, Resp: serde::de::DeserializeOwned>(
	client: &PolicyClient,
	claims: Option<Claims>,
	root: &AzureContentSafety,
	path: &str,
	api_version: &str,
	body: &Req,
	operation: &str,
) -> anyhow::Result<Resp> {
	let host = resolve_host(root);
	let uri = format!(
		"https://{}/contentsafety/{}?api-version={}",
		host, path, api_version
	);

	debug!(
		uri = %uri,
		">>> Sending {} request", operation
	);

	let pols = build_policies(root);

	let mut rb = ::http::Request::builder()
		.uri(&uri)
		.method(::http::Method::POST)
		.header(::http::header::CONTENT_TYPE, "application/json");

	if let Some(claims) = claims {
		rb = rb.extension(claims);
	}

	let req = rb.body(Bytes::from(serde_json::to_vec(body)?))?;

	let mock_be = Backend::Dynamic(
		ResourceName::new(
			strng::literal!("_azure-content-safety"),
			strng::literal!(""),
		),
		None,
	);

	let resp = pols
		.call(
			&client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Guardrail),
			mock_be,
			prepare_guardrail_request(client, req),
		)
		.await?;

	let status = resp.status();
	let lim = crate::http::response_buffer_limit(&resp);
	let (_, body) = resp.into_parts();
	let bytes = crate::http::read_body_with_limit(body, lim).await?;

	if !status.is_success() {
		let error_body = String::from_utf8_lossy(&bytes);
		warn!(
			status = %status,
			error_body = %error_body,
			endpoint = %root.endpoint,
			"Azure Content Safety API returned error"
		);
		anyhow::bail!(
			"Azure Content Safety API error: status={}, body={}",
			status,
			error_body
		);
	}

	serde_json::from_slice(&bytes).map_err(|e| {
		anyhow::anyhow!(
			"Failed to parse Azure Content Safety {} response: {e}",
			operation
		)
	})
}

// ---------------------------------------------------------------------------
// Analyze Text
// ---------------------------------------------------------------------------

pub async fn send_analyze_text(
	client: &PolicyClient,
	claims: Option<Claims>,
	root: &AzureContentSafety,
	config: &AnalyzeTextConfig,
	text: &str,
) -> anyhow::Result<AnalyzeTextResponse> {
	let request_body = AnalyzeTextRequest {
		text: text.to_string(),
		categories: config
			.category_thresholds
			.as_ref()
			.map(|ct| ct.configured_categories())
			.unwrap_or_default(),
		blocklist_names: config.blocklist_names.as_ref().cloned().unwrap_or_default(),
		halt_on_blocklist_hit: config.halt_on_blocklist_hit,
		output_type: None,
	};

	let api_version = config
		.api_version
		.as_ref()
		.map(|s| s.as_str())
		.unwrap_or("2024-09-01");

	let resp: AnalyzeTextResponse = send_content_safety_request(
		client,
		claims,
		root,
		"text:analyze",
		api_version,
		&request_body,
		"text analysis",
	)
	.await?;

	if resp.is_blocked(config) {
		warn!(
			endpoint = %root.endpoint,
			category_thresholds = ?config.category_thresholds,
			severity_threshold = ?config.severity_threshold,
			categories = ?resp.categories_analysis.iter().map(|c| (&c.category, c.severity)).collect::<Vec<_>>(),
			blocklist_matches = resp.blocklists_match.len(),
			"Content BLOCKED by text analysis"
		);
	} else {
		debug!(
			endpoint = %root.endpoint,
			categories = ?resp.categories_analysis.iter().map(|c| (&c.category, c.severity)).collect::<Vec<_>>(),
			"Content passed safety checks"
		);
	}

	Ok(resp)
}

// ---------------------------------------------------------------------------
// Detect Jailbreak
// ---------------------------------------------------------------------------

pub async fn send_detect_jailbreak(
	client: &PolicyClient,
	claims: Option<Claims>,
	root: &AzureContentSafety,
	config: &DetectJailbreakConfig,
	text: &str,
) -> anyhow::Result<DetectJailbreakResponse> {
	let request_body = DetectJailbreakRequest {
		text: text.to_string(),
	};

	let api_version = config
		.api_version
		.as_ref()
		.map(|s| s.as_str())
		.unwrap_or("2024-02-15-preview");

	let resp: DetectJailbreakResponse = send_content_safety_request(
		client,
		claims,
		root,
		"text:detectJailbreak",
		api_version,
		&request_body,
		"jailbreak detection",
	)
	.await?;

	if resp.jailbreak_detected() {
		warn!(
			endpoint = %root.endpoint,
			"Jailbreak attempt DETECTED"
		);
	} else {
		debug!(
			endpoint = %root.endpoint,
			"No jailbreak detected"
		);
	}

	Ok(resp)
}
