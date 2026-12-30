//! Google Cloud Model Armor integration for request/response content filtering.
//!
//! This module provides integration with Google Cloud Model Armor, allowing per-request
//! content filtering similar to OpenAI's moderation endpoint. It uses GCP authentication
//! via the backend policies.

use agent_core::strng;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::http::auth::{BackendAuthKind, GcpAuth};
use crate::http::jwt::Claims;
use crate::json;
use crate::llm::policy::{GoogleModelArmor, prepare_guardrail_request};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{Backend, BackendTrafficPolicy, ResourceName, RetryableBackendPolicies};

/// User prompt data for sanitization
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct UserPromptData {
	pub text: String,
}

/// Model response data for sanitization
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ModelResponseData {
	pub text: String,
}

/// Request body for sanitizeUserPrompt API
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct SanitizeUserPromptRequest {
	pub user_prompt_data: UserPromptData,
}

/// Request body for sanitizeModelResponse API
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct SanitizeModelResponseRequest {
	pub model_response_data: ModelResponseData,
}

/// Match state indicating whether a filter found a match
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MatchState {
	MatchFound,
	NoMatchFound,
	#[serde(other)]
	Unknown,
}

/// Whether all configured filters ran successfully
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InvocationResult {
	Success,
	Partial,
	Failure,
	#[serde(other)]
	Unknown,
}

// note: model armor responses are all camelCase

/// RAI (Responsible AI) filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RaiFilterResult {
	pub match_state: Option<MatchState>,
}

/// Prompt Injection and Jailbreak filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PiAndJailbreakFilterResult {
	pub match_state: Option<MatchState>,
}

/// Malicious URI filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MaliciousUriFilterResult {
	pub match_state: Option<MatchState>,
}

/// CSAM (Child Safety) filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CsamFilterResult {
	pub match_state: Option<MatchState>,
}

/// Virus scan filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VirusScanFilterResult {
	pub match_state: Option<MatchState>,
}

/// Inspect result within SDP filter
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct InspectResult {
	pub match_state: Option<MatchState>,
}

/// Deidentify result within SDP filter
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DeidentifyResult {
	pub match_state: Option<MatchState>,
}

/// Sensitive Data Protection filter result
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SdpFilterResult {
	pub inspect_result: Option<InspectResult>,
	pub deidentify_result: Option<DeidentifyResult>,
}

/// Individual Google Model Armor filter results
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FilterResultEntry {
	pub rai_filter_result: Option<RaiFilterResult>,
	pub pi_and_jailbreak_filter_result: Option<PiAndJailbreakFilterResult>,
	pub malicious_uri_filter_result: Option<MaliciousUriFilterResult>,
	// The REST API uses "csamFilterFilterResult" (doubled "Filter").
	#[serde(alias = "csamFilterFilterResult")]
	pub csam_filter_result: Option<CsamFilterResult>,
	pub virus_scan_filter_result: Option<VirusScanFilterResult>,
	pub sdp_filter_result: Option<SdpFilterResult>,
}

// TODO: check if this is true for all versions?
/// Google Model Armor filter results can be either a map or a list, need to handle both
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case", untagged)]
pub enum FilterResults {
	Map(std::collections::HashMap<String, FilterResultEntry>),
	List(Vec<FilterResultEntry>),
}

impl Default for FilterResults {
	fn default() -> Self {
		FilterResults::List(Vec::new())
	}
}

impl FilterResults {
	pub fn entries(&self) -> Vec<&FilterResultEntry> {
		match self {
			FilterResults::Map(map) => map.values().collect(),
			FilterResults::List(list) => list.iter().collect(),
		}
	}
}

/// Sanitization result from Model Armor
#[derive(Debug, Clone, Deserialize, Default)]
// model armor response is camelCase
#[serde(rename_all = "camelCase", default)]
pub struct SanitizationResult {
	pub filter_results: FilterResults,
	pub filter_match_state: Option<MatchState>,
	pub invocation_result: Option<InvocationResult>,
}

/// Response from Model Armor sanitize APIs
#[derive(Debug, Clone, Deserialize, Default)]
// model armor response is camelCase
#[serde(rename_all = "camelCase", default)]
pub struct SanitizeResponse {
	pub sanitization_result: Option<SanitizationResult>,
}

impl SanitizeResponse {
	/// Errors unless the scan is complete and clean, or a filter definitely matched.
	/// The caller's failureMode then decides whether an incomplete scan passes.
	pub fn ensure_complete_scan(&self) -> anyhow::Result<()> {
		if self.is_blocked() {
			return Ok(());
		}
		if let Some(result) = &self.sanitization_result
			&& result.invocation_result == Some(InvocationResult::Success)
			&& result.filter_match_state == Some(MatchState::NoMatchFound)
		{
			return Ok(());
		}
		let result = self.sanitization_result.as_ref();
		anyhow::bail!(
			"Model Armor scan incomplete: invocationResult={:?}, filterMatchState={:?}",
			result.and_then(|r| r.invocation_result.as_ref()),
			result.and_then(|r| r.filter_match_state.as_ref()),
		)
	}

	/// Returns true if any filter found a match indicating content should be blocked
	pub fn is_blocked(&self) -> bool {
		!self.matched_filters().is_empty()
	}

	/// Names (API field names) of the filters that found a match.
	pub fn matched_filters(&self) -> Vec<&'static str> {
		let Some(result) = &self.sanitization_result else {
			return Vec::new();
		};
		let mut matched = Vec::new();
		for entry in result.filter_results.entries() {
			let mut found = |state: Option<&MatchState>, name: &'static str| {
				if state == Some(&MatchState::MatchFound) && !matched.contains(&name) {
					matched.push(name);
				}
			};
			found(
				entry
					.rai_filter_result
					.as_ref()
					.and_then(|f| f.match_state.as_ref()),
				"raiFilterResult",
			);
			found(
				entry
					.pi_and_jailbreak_filter_result
					.as_ref()
					.and_then(|f| f.match_state.as_ref()),
				"piAndJailbreakFilterResult",
			);
			found(
				entry
					.malicious_uri_filter_result
					.as_ref()
					.and_then(|f| f.match_state.as_ref()),
				"maliciousUriFilterResult",
			);
			found(
				entry
					.csam_filter_result
					.as_ref()
					.and_then(|f| f.match_state.as_ref()),
				"csamFilterFilterResult",
			);
			found(
				entry
					.virus_scan_filter_result
					.as_ref()
					.and_then(|f| f.match_state.as_ref()),
				"virusScanFilterResult",
			);
			if let Some(sdp) = &entry.sdp_filter_result {
				found(
					sdp
						.inspect_result
						.as_ref()
						.and_then(|f| f.match_state.as_ref()),
					"sdpFilterResult",
				);
				found(
					sdp
						.deidentify_result
						.as_ref()
						.and_then(|f| f.match_state.as_ref()),
					"sdpFilterResult",
				);
			}
		}
		// Block on the overall state even when the matching filter key is unknown to us.
		if result.filter_match_state == Some(MatchState::MatchFound) && matched.is_empty() {
			matched.push("filterMatchState");
		}
		matched
	}
}

/// Use Model Armor sanitizeUserPrompt API for request content
pub async fn send_request(
	content: Vec<String>,
	claims: Option<Claims>,
	client: &PolicyClient,
	model_armor: &GoogleModelArmor,
) -> anyhow::Result<SanitizeResponse> {
	let request_body = SanitizeUserPromptRequest {
		user_prompt_data: UserPromptData {
			text: content.join("\n"),
		},
	};

	let response = send_model_armor_request(
		client,
		claims.clone(),
		model_armor,
		"sanitizeUserPrompt",
		&request_body,
	)
	.await?;

	debug!(
		template_id = %model_armor.template_id,
		is_blocked = response.is_blocked(),
		response = ?response,
		"[Model Armor] <<< Received REQUEST response from Model Armor"
	);

	if response.is_blocked() {
		warn!(
			template_id = %model_armor.template_id,
			"[Model Armor] REQUEST BLOCKED by Google Model Armor"
		);
	} else {
		debug!(
			template_id = %model_armor.template_id,
			"[Model Armor] Request passed Google Model Armor checks"
		);
	}

	Ok(response)
}

/// Use Model Armor sanitizeModelResponse API for response content
pub async fn send_response(
	content: Vec<String>,
	claims: Option<Claims>,
	client: &PolicyClient,
	model_armor: &GoogleModelArmor,
) -> anyhow::Result<SanitizeResponse> {
	let combined_content = content.join("\n");

	let request_body = SanitizeModelResponseRequest {
		model_response_data: ModelResponseData {
			text: combined_content,
		},
	};

	let response = send_model_armor_request(
		client,
		claims.clone(),
		model_armor,
		"sanitizeModelResponse",
		&request_body,
	)
	.await?;

	debug!(
		template_id = %model_armor.template_id,
		is_blocked = response.is_blocked(),
		response = ?response,
		"[Model Armor] <<< Received RESPONSE response from Model Armor"
	);

	if response.is_blocked() {
		warn!(
			template_id = %model_armor.template_id,
			"[Model Armor] RESPONSE BLOCKED by Google Model Armor"
		);
	} else {
		debug!(
			template_id = %model_armor.template_id,
			"[Model Armor] Response passed Google Model Armor checks"
		);
	}

	Ok(response)
}

impl GoogleModelArmor {
	/// User-provided policies come first so they take precedence during resolution
	/// then system TLS and implicit GCP auth are appended as fallbacks.
	pub(crate) fn build_request_policies(&self) -> RetryableBackendPolicies {
		self.policies.map_policies(|mut pols| {
			pols.push(BackendTrafficPolicy::BackendTLS(
				crate::http::backendtls::SYSTEM_TRUST.clone(),
			));
			pols.push(BackendTrafficPolicy::backend_auth(BackendAuthKind::Gcp(
				GcpAuth::default(),
			)));
			pols
		})
	}
}

async fn send_model_armor_request<T: Serialize>(
	client: &PolicyClient,
	claims: Option<Claims>,
	model_armor: &GoogleModelArmor,
	action: &str,
	request_body: &T,
) -> anyhow::Result<SanitizeResponse> {
	// Use default location if not specified
	let location = model_armor
		.location
		.as_ref()
		.map(|s| s.as_str())
		.unwrap_or("us-central1");

	// Build the Model Armor API URL
	let host = strng::format!("modelarmor.{}.rep.googleapis.com", location);
	let path = format!(
		"/v1/projects/{}/locations/{}/templates/{}:{}",
		model_armor.project_id, location, model_armor.template_id, action
	);
	let uri = format!("https://{}{}", host, path);

	let pols = model_armor.build_request_policies();

	let mut rb = ::http::Request::builder()
		.uri(&uri)
		.method(::http::Method::POST)
		.header(::http::header::CONTENT_TYPE, "application/json");

	if let Some(claims) = claims {
		rb = rb.extension(claims);
	}

	let req = rb.body(Bytes::from(serde_json::to_vec(request_body)?))?;

	let mock_be = Backend::Dynamic(
		ResourceName::new(strng::literal!("_google-model-armor"), strng::literal!("")),
		None,
	);

	let resp = pols
		.call(
			&client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Guardrail),
			mock_be,
			prepare_guardrail_request(client, req),
		)
		.await?;

	if !resp.status().is_success() {
		anyhow::bail!("Model Armor API error: status={}", resp.status());
	}
	let resp: SanitizeResponse = json::from_response_body(resp).await?;
	resp.ensure_complete_scan()?;
	Ok(resp)
}
