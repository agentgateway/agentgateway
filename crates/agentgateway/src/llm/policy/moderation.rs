use agent_core::strng;
use bytes::Bytes;

use crate::http::jwt::Claims;
use crate::json;
use crate::llm::policy::{Moderation, prepare_guardrail_request};
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{Backend, BackendTrafficPolicy, ResourceName};

pub async fn send_request(
	content: Vec<String>,
	claims: Option<Claims>,
	client: &PolicyClient,
	moderation: &Moderation,
) -> anyhow::Result<async_openai::types::moderations::CreateModerationResponse> {
	let model = moderation
		.model
		.clone()
		.unwrap_or(strng::literal!("omni-moderation-latest"));
	let pols = moderation.policies.map_policies(|user| {
		std::iter::once(BackendTrafficPolicy::BackendTLS(
			crate::http::backendtls::SYSTEM_TRUST.clone(),
		))
		.chain(user)
		.collect()
	});
	// let auth = BackendAuth::from(moderation.auth.clone());
	let mut rb = ::http::Request::builder()
		.uri("https://api.openai.com/v1/moderations")
		.method(::http::Method::POST)
		.header(::http::header::CONTENT_TYPE, "application/json");
	if let Some(claims) = claims {
		rb = rb.extension(claims);
	}
	let req = rb.body(Bytes::from(serde_json::to_vec(&serde_json::json!({
		"input": content,
		"model": model,
	}))?))?;
	let mock_be = Backend::Dynamic(
		ResourceName::new(strng::literal!("_openai-moderation"), strng::literal!("")),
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
		anyhow::bail!("OpenAI moderation API error: status={}", resp.status());
	}
	let resp: async_openai::types::moderations::CreateModerationResponse =
		json::from_response_body(resp).await?;
	Ok(resp)
}
