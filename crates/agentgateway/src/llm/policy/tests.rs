use ::http::{HeaderName, HeaderValue};

use super::*;
use crate::telemetry::metrics::{GuardrailAction, GuardrailLabels, GuardrailPhase};
use crate::types::agent::HeaderValueMatch;

/// When a webhook guard fails open, exactly one metric must be emitted (`FailOpen`); the caller
/// must not additionally record `Allow`.
#[tokio::test]
async fn webhook_fail_open_emits_single_metric() {
	use crate::types::agent::{SimpleBackendReference, SimpleBackendReferenceWithPolicies};

	let guard = PromptGuard {
		streaming: Default::default(),
		request: vec![RequestGuard {
			rejection: Default::default(),
			scope: default_content_scope(),
			kind: RequestGuardKind::Webhook(Webhook {
				target: SimpleBackendReferenceWithPolicies {
					target: Arc::new(SimpleBackendReference::Invalid),
					policies: vec![],
				}
				.into(),
				headers: Default::default(),
				forward_header_matches: vec![],
				failure_mode: FailureMode::FailOpen,
				action: RejectAuditAction::Reject,
			}),
		}],
		response: vec![],
	};

	let client = crate::test_helpers::policy_client();
	let log = GuardrailLog::default();
	let blocked = guard
		.apply_realtime_request_guards("hello world", &client, None, Some(&log))
		.await;
	assert!(blocked.is_none(), "FailOpen must not block the request");
	let entry = &log.take().unwrap()[0];
	assert_eq!(entry.guard, "webhook");
	assert_eq!(entry.action, GuardrailAction::FailOpen);

	let fail_open = client
		.inputs
		.metrics
		.guardrail_checks
		.get_or_create(&GuardrailLabels {
			phase: GuardrailPhase::Request,
			action: GuardrailAction::FailOpen,
		})
		.get();
	let allow = client
		.inputs
		.metrics
		.guardrail_checks
		.get_or_create(&GuardrailLabels {
			phase: GuardrailPhase::Request,
			action: GuardrailAction::Allow,
		})
		.get();

	assert_eq!(fail_open, 1, "FailOpen should be recorded exactly once");
	assert_eq!(
		allow, 0,
		"Allow must not be recorded for a FailOpen outcome"
	);
}

fn guardrail_metric(
	client: &crate::proxy::httpproxy::PolicyClient,
	phase: GuardrailPhase,
	action: GuardrailAction,
) -> u64 {
	client
		.inputs
		.metrics
		.guardrail_checks
		.get_or_create(&GuardrailLabels { phase, action })
		.get()
}

#[tokio::test]
async fn audit_mode_records_allow_when_nothing_matches() {
	let guard = ResponseGuard {
		rejection: Default::default(),
		scope: default_response_scope(),
		kind: ResponseGuardKind::Regex(RegexRules {
			action: Action::Audit,
			rules: vec![RegexRule::Regex {
				pattern: regex::Regex::new("SECRET").unwrap(),
			}]
			.into(),
		}),
	};
	let client = crate::test_helpers::policy_client();
	let mut resp = TextResponse {
		content: "nothing sensitive here".to_string(),
	};
	let headers = ::http::HeaderMap::new();
	let (action, rejection) = Policy::apply_single_response_guard(
		&guard,
		&mut resp,
		&headers,
		&client,
		webhook::EvaluationContext::response(None, None),
		None,
		true,
	)
	.await
	.unwrap();
	assert!(rejection.is_none(), "audit mode must never reject");
	Policy::record_guardrail_trip(&client, GuardrailPhase::Response, action);

	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Allow),
		1,
		"a non-matching audit guard records Allow"
	);
	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Audit),
		0,
		"Audit must not be recorded when the guard would not have enforced"
	);
}

#[tokio::test]
async fn audit_mode_records_audit_and_passes_through_on_match() {
	let guard = ResponseGuard {
		rejection: Default::default(),
		scope: default_response_scope(),
		kind: ResponseGuardKind::Regex(RegexRules {
			action: Action::Audit,
			rules: vec![RegexRule::Regex {
				pattern: regex::Regex::new("SECRET").unwrap(),
			}]
			.into(),
		}),
	};
	let client = crate::test_helpers::policy_client();
	let original = "my SECRET token".to_string();
	let mut resp = TextResponse {
		content: original.clone(),
	};
	let headers = ::http::HeaderMap::new();
	let (action, rejection) = Policy::apply_single_response_guard(
		&guard,
		&mut resp,
		&headers,
		&client,
		webhook::EvaluationContext::response(None, None),
		None,
		true,
	)
	.await
	.unwrap();
	assert_eq!(
		action,
		GuardrailAction::Audit,
		"a matching audit guard yields Audit, not Reject/Mask"
	);
	assert!(rejection.is_none(), "audit mode must never reject");
	Policy::record_guardrail_trip(&client, GuardrailPhase::Response, action);
	assert_eq!(resp.content, original, "audit mode must not mutate content");

	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Audit),
		1
	);
	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Reject),
		0
	);
}

#[test]
fn bedrock_audit_outcome_maps_interventions_to_audit() {
	use serde_json::json;
	let outcome =
		|v: serde_json::Value| -> (GuardrailOutcome<RequestGuardMutation>, Option<GuardDetail>) {
			let resp: bedrock_guardrails::ApplyGuardrailResponse = serde_json::from_value(v).unwrap();
			Policy::bedrock_audit_outcome(resp, &bedrock_test_config())
		};

	let (blocked, detail) = outcome(json!({
		"action": "GUARDRAIL_INTERVENED",
		"assessments": [{ "contentPolicy": { "filters": [{ "action": "BLOCKED", "type": "HATE" }] } }]
	}));
	assert!(
		matches!(blocked, GuardrailOutcome::Audit),
		"a would-block assessment audits, never rejects"
	);
	assert_eq!(
		detail.unwrap().assessments[0]["contentPolicy"]["filters"][0]["type"],
		"HATE"
	);

	let (anonymized, _) = outcome(json!({
		"action": "GUARDRAIL_INTERVENED",
		"outputs": [{"text": "redacted {NAME}"}],
		"assessments": [{ "sensitiveInformationPolicy": { "piiEntities": [{ "action": "ANONYMIZED", "type": "NAME" }] } }]
	}));
	assert!(
		matches!(anonymized, GuardrailOutcome::Audit),
		"a would-mask assessment audits, never masks"
	);

	let (detect_only, detail) = outcome(json!({
		"action": "NONE",
		"assessments": [{ "contentPolicy": {
			"filters": [{ "action": "NONE", "confidence": "LOW", "detected": true, "type": "VIOLENCE" }]
		} }]
	}));
	assert!(matches!(detect_only, GuardrailOutcome::None));
	assert!(detail.is_none());

	let (benign, _) = outcome(json!({ "action": "NONE", "assessments": [{}] }));
	assert!(matches!(benign, GuardrailOutcome::None));
}

#[tokio::test]
async fn streaming_guard_records_one_metric_per_stream() {
	use crate::llm::policy::streaming_guardrails::make_evaluator;

	let guard = ResponseGuard {
		rejection: Default::default(),
		scope: default_response_scope(),
		kind: ResponseGuardKind::Regex(RegexRules {
			action: Action::Audit,
			rules: vec![RegexRule::Regex {
				pattern: regex::Regex::new("SECRET").unwrap(),
			}]
			.into(),
		}),
	};
	let client = crate::test_helpers::policy_client();
	let headers = ::http::HeaderMap::new();
	let mut evaluator = make_evaluator(
		&guard,
		client.clone(),
		headers,
		None,
		None,
		Default::default(),
	);

	let _ = evaluator.evaluate("clean window one").await.unwrap();
	let _ = evaluator.evaluate("this window has SECRET").await.unwrap();
	let _ = evaluator.evaluate("clean window three").await.unwrap();
	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Audit),
		0,
		"no metric recorded mid-stream"
	);

	drop(evaluator);
	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Audit),
		1,
		"exactly one Audit recorded for the whole stream, not one per window"
	);
	assert_eq!(
		guardrail_metric(&client, GuardrailPhase::Response, GuardrailAction::Allow),
		0,
		"the matching window's Audit outranks the benign windows' Allow"
	);
}

#[test]
fn azure_blocked_records_guardrail_info_without_matched_text() {
	let resp: azure_content_safety::AnalyzeTextResponse = serde_json::from_value(serde_json::json!({
		"blocklistsMatch": [{
			"blocklistName": "banned-terms",
			"blocklistItemId": "item-1",
			"blocklistItemText": "secretword"
		}],
		"categoriesAnalysis": [
			{"category": "Violence", "severity": 4},
			{"category": "Hate", "severity": 0}
		]
	}))
	.unwrap();
	let config = AnalyzeTextConfig {
		severity_threshold: Some(2),
		category_thresholds: None,
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	};
	let detail = Policy::azure_analyze_detail(&resp, &config);
	let assessment = &detail.assessments[0];
	assert_eq!(
		assessment["categoriesAnalysis"],
		serde_json::json!([{"category": "Violence", "severity": 4, "threshold": 2}])
	);
	assert_eq!(
		assessment["blocklistMatches"],
		serde_json::json!(["banned-terms"])
	);
	assert!(
		!serde_json::to_string(assessment)
			.unwrap()
			.contains("secretword")
	);
}

#[cfg(test)]
fn azure_guard_with_analyze(at: AnalyzeTextConfig) -> AzureContentSafety {
	AzureContentSafety {
		failure_mode: FailureMode::FailClosed,
		endpoint: strng::new("test.cognitiveservices.azure.com"),
		action: RejectAuditAction::Reject,
		policies: Default::default(),
		cached_azure_auth: Default::default(),
		analyze_text: Some(at),
		detect_jailbreak: None,
	}
}

#[cfg(test)]
fn prompt_guard_with_azure_request(at: AnalyzeTextConfig) -> PromptGuard {
	PromptGuard {
		streaming: Default::default(),
		request: vec![RequestGuard {
			rejection: Default::default(),
			scope: vec![],
			kind: RequestGuardKind::AzureContentSafety(azure_guard_with_analyze(at)),
		}],
		response: vec![],
	}
}

#[test]
fn azure_category_thresholds_mutually_exclusive_with_severity_threshold() {
	let at = AnalyzeTextConfig {
		severity_threshold: Some(2),
		category_thresholds: Some(CategoryThresholds {
			hate: Some(4),
			..Default::default()
		}),
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	};
	let err = prompt_guard_with_azure_request(at).validate().unwrap_err();
	assert!(err.contains("mutually exclusive"), "{err}");
}

#[test]
fn azure_category_thresholds_mutually_exclusive_on_response_guard() {
	let at = AnalyzeTextConfig {
		severity_threshold: Some(2),
		category_thresholds: Some(CategoryThresholds::default()),
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	};
	let pg = PromptGuard {
		streaming: Default::default(),
		request: vec![],
		response: vec![ResponseGuard {
			rejection: Default::default(),
			scope: vec![],
			kind: ResponseGuardKind::AzureContentSafety(azure_guard_with_analyze(at)),
		}],
	};
	let err = pg.validate().unwrap_err();
	assert!(err.contains("mutually exclusive"), "{err}");
}

#[test]
fn azure_empty_category_thresholds_is_valid() {
	let at = AnalyzeTextConfig {
		severity_threshold: None,
		category_thresholds: Some(CategoryThresholds::default()),
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	};
	prompt_guard_with_azure_request(at).validate().unwrap();
}

#[cfg(test)]
fn azure_analyze_defaults() -> AnalyzeTextConfig {
	AnalyzeTextConfig {
		severity_threshold: None,
		category_thresholds: None,
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	}
}

// An endpoint-only guard would load and silently inspect nothing.
#[test]
fn azure_guard_without_a_check_is_rejected() {
	let mut pg = prompt_guard_with_azure_request(azure_analyze_defaults());
	let RequestGuardKind::AzureContentSafety(acs) = &mut pg.request[0].kind else {
		unreachable!()
	};
	acs.analyze_text = None;
	let err = pg.validate().unwrap_err();
	assert!(err.contains("at least one of"), "{err}");

	// detectJailbreak alone is a working request guard.
	let RequestGuardKind::AzureContentSafety(acs) = &mut pg.request[0].kind else {
		unreachable!()
	};
	acs.detect_jailbreak = Some(DetectJailbreakConfig { api_version: None });
	pg.validate().unwrap();
}

// detectJailbreak never runs on responses, so it can't be the only (or any) response check.
#[test]
fn azure_response_guard_requires_analyze_text_only() {
	let response_guard = |acs| PromptGuard {
		streaming: Default::default(),
		request: vec![],
		response: vec![ResponseGuard {
			rejection: Default::default(),
			scope: vec![],
			kind: ResponseGuardKind::AzureContentSafety(acs),
		}],
	};
	let mut acs = azure_guard_with_analyze(azure_analyze_defaults());
	response_guard(acs.clone()).validate().unwrap();

	acs.detect_jailbreak = Some(DetectJailbreakConfig { api_version: None });
	let err = response_guard(acs.clone()).validate().unwrap_err();
	assert!(err.contains("only supported on request guards"), "{err}");

	acs.detect_jailbreak = None;
	acs.analyze_text = None;
	let err = response_guard(acs).validate().unwrap_err();
	assert!(err.contains("analyzeText must be set"), "{err}");
}

#[test]
fn azure_category_thresholds_serde_camel_case_and_unknown_rejected() {
	let at: AnalyzeTextConfig =
		serde_json::from_str(r#"{"categoryThresholds":{"selfHarm":2,"violence":6}}"#).unwrap();
	let ct = at.category_thresholds.unwrap();
	assert_eq!(ct.self_harm, Some(2));
	assert_eq!(ct.violence, Some(6));
	assert_eq!(ct.hate, None);
	assert_eq!(ct.sexual, None);
	// deny_unknown_fields: a misspelled category must fail config load.
	assert!(
		serde_json::from_str::<AnalyzeTextConfig>(r#"{"categoryThresholds":{"selfharm":2}}"#).is_err()
	);
}

#[cfg(test)]
fn analyze_response(entries: &[(&str, i32)]) -> azure_content_safety::AnalyzeTextResponse {
	serde_json::from_value(serde_json::json!({
		"categoriesAnalysis": entries
			.iter()
			.map(|(c, s)| serde_json::json!({"category": c, "severity": s}))
			.collect::<Vec<_>>()
	}))
	.unwrap()
}

#[cfg(test)]
fn category_config(ct: CategoryThresholds) -> AnalyzeTextConfig {
	AnalyzeTextConfig {
		severity_threshold: None,
		category_thresholds: Some(ct),
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	}
}

#[test]
fn azure_per_category_thresholds_verdict() {
	let config = category_config(CategoryThresholds {
		hate: Some(4),
		self_harm: Some(2),
		sexual: None, // Off
		violence: Some(6),
	});
	// Hate at 4 trips (>=4); SelfHarm at 2 trips (>=2); Sexual at 6 is Off;
	// Violence at 4 is below 6.
	let resp = analyze_response(&[("Hate", 4), ("SelfHarm", 2), ("Sexual", 6), ("Violence", 4)]);
	let tripped = resp.tripped_categories(&config);
	assert_eq!(
		tripped
			.iter()
			.map(|(c, t)| (c.category.as_str(), *t))
			.collect::<Vec<_>>(),
		vec![("Hate", 4), ("SelfHarm", 2)]
	);
	assert!(resp.is_blocked(&config));
	// Only Violence at 4: nothing trips.
	let resp = analyze_response(&[("Hate", 0), ("SelfHarm", 0), ("Sexual", 0), ("Violence", 4)]);
	assert!(!resp.is_blocked(&config));
}

#[test]
fn azure_legacy_threshold_behavior_unchanged() {
	let default_config = AnalyzeTextConfig {
		severity_threshold: None,
		category_thresholds: None,
		api_version: None,
		blocklist_names: None,
		halt_on_blocklist_hit: None,
	};
	// Default threshold 2.
	assert!(analyze_response(&[("Violence", 2)]).is_blocked(&default_config));
	assert!(!analyze_response(&[("Violence", 0)]).is_blocked(&default_config));
	// Explicit threshold 4.
	let config = AnalyzeTextConfig {
		severity_threshold: Some(4),
		..default_config
	};
	assert!(!analyze_response(&[("Violence", 2)]).is_blocked(&config));
	assert!(analyze_response(&[("Violence", 4)]).is_blocked(&config));
}

#[test]
fn azure_all_off_blocklist_still_blocks() {
	let config = category_config(CategoryThresholds::default()); // {} = all Off
	let mut resp = analyze_response(&[("Sexual", 6)]);
	assert!(!resp.is_blocked(&config));
	resp.blocklists_match = vec![azure_content_safety::TextBlocklistMatch {
		blocklist_name: "banned-terms".to_string(),
		blocklist_item_id: "item-1".to_string(),
		blocklist_item_text: "secretword".to_string(),
	}];
	assert!(resp.is_blocked(&config));
}

#[test]
fn azure_request_categories_match_configured_only() {
	let ct = CategoryThresholds {
		hate: Some(4),
		self_harm: Some(2),
		..Default::default()
	};
	let req = azure_content_safety::AnalyzeTextRequest {
		text: "t".to_string(),
		categories: ct.configured_categories(),
		blocklist_names: vec![],
		halt_on_blocklist_hit: None,
		output_type: None,
	};
	let v = serde_json::to_value(&req).unwrap();
	assert_eq!(v["categories"], serde_json::json!(["Hate", "SelfHarm"]));
	// Legacy (no categoryThresholds): categories stays empty and is omitted on the wire.
	let req = azure_content_safety::AnalyzeTextRequest {
		text: "t".to_string(),
		categories: vec![],
		blocklist_names: vec![],
		halt_on_blocklist_hit: None,
		output_type: None,
	};
	assert!(
		serde_json::to_value(&req)
			.unwrap()
			.get("categories")
			.is_none()
	);
}

#[test]
fn azure_detail_names_only_tripped_categories_with_their_thresholds() {
	let config = category_config(CategoryThresholds {
		self_harm: Some(2),
		violence: Some(6),
		..Default::default()
	});
	let resp = analyze_response(&[("SelfHarm", 2), ("Violence", 4), ("Hate", 6)]);
	let detail = Policy::azure_analyze_detail(&resp, &config);
	assert_eq!(
		detail.assessments[0]["categoriesAnalysis"],
		serde_json::json!([{"category": "SelfHarm", "severity": 2, "threshold": 2}])
	);
}

#[test]
fn model_armor_blocked_records_guardrail_info() {
	let resp: google_model_armor::SanitizeResponse = serde_json::from_value(serde_json::json!({
		"sanitizationResult": {
			"filterResults": [
				{"raiFilterResult": {"matchState": "MATCH_FOUND"}},
				{"piAndJailbreakFilterResult": {"matchState": "MATCH_FOUND"}}
			]
		}
	}))
	.unwrap();
	let config = GoogleModelArmor {
		failure_mode: FailureMode::FailClosed,
		template_id: strng::new("templates/my-template"),
		project_id: strng::new("proj"),
		location: None,
		policies: Default::default(),
		action: Default::default(),
	};
	let (outcome, detail): (GuardrailOutcome<RequestGuardMutation>, _) =
		Policy::model_armor_outcome(resp, &config, &RequestRejection::default());
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
	let detail = detail.unwrap();
	assert_eq!(
		detail.guardrail_id.as_deref(),
		Some("templates/my-template")
	);
	assert_eq!(
		detail.assessments[0]["matchedFilters"],
		serde_json::json!(["raiFilterResult", "piAndJailbreakFilterResult"])
	);
}

#[rstest::rstest]
#[case::no_texts(&[], true)]
#[case::empty(&[""], true)]
#[case::whitespace(&["", " \n\t"], true)]
#[case::has_text(&["", "hello"], false)]
fn is_blank_detects_texts_with_nothing_to_scan(#[case] texts: &[&str], #[case] expected: bool) {
	let texts: Vec<String> = texts.iter().map(|t| t.to_string()).collect();

	assert_eq!(Policy::is_blank(&texts), expected);
}

#[tokio::test]
async fn model_armor_response_skips_tool_call_with_empty_reasoning() {
	let mut resp: crate::llm::types::completions::Response =
		serde_json::from_value(serde_json::json!({
			"model": "claude-sonnet-5",
			"usage": null,
			"choices": [{
				"index": 0,
				"finish_reason": "tool_calls",
				"message": {
					"role": "assistant",
					"content": null,
					"reasoning_content": "",
					"tool_calls": [{
						"id": "call_1",
						"type": "function",
						"function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
					}]
				}
			}]
		}))
		.unwrap();
	let config = GoogleModelArmor {
		failure_mode: FailureMode::FailClosed,
		template_id: strng::new("templates/my-template"),
		project_id: strng::new("proj"),
		location: None,
		policies: Default::default(),
		action: Default::default(),
	};
	let client = crate::test_helpers::policy_client();

	let (outcome, detail) = Policy::evaluate_google_model_armor_response(
		&mut resp,
		None,
		&client,
		&config,
		&RequestRejection::default(),
		&default_response_scope(),
	)
	.await
	.unwrap();

	assert!(matches!(outcome, GuardrailOutcome::None));
	assert!(detail.is_none());
}

#[test]
fn moderation_flagged_records_guardrail_info() {
	let cats = [
		"hate",
		"hate/threatening",
		"harassment",
		"harassment/threatening",
		"illicit",
		"illicit/violent",
		"self-harm",
		"self-harm/intent",
		"self-harm/instructions",
		"sexual",
		"sexual/minors",
		"violence",
		"violence/graphic",
	];
	let obj = |v: fn(&str) -> serde_json::Value| -> serde_json::Value {
		cats.iter().map(|c| (c.to_string(), v(c))).collect()
	};
	let resp: async_openai::types::moderations::CreateModerationResponse =
		serde_json::from_value(serde_json::json!({
			"id": "modr-1",
			"model": "omni-moderation-latest",
			"results": [{
				"flagged": true,
				"categories": obj(|c| serde_json::json!(c == "violence")),
				"category_scores": obj(|_| serde_json::json!(0.5)),
				"category_applied_input_types": obj(|_| serde_json::json!(["text"])),
			}]
		}))
		.unwrap();

	let (outcome, detail) = Policy::moderation_outcome(resp, &RequestRejection::default(), false);
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
	assert_eq!(
		detail.unwrap().assessments[0]["flaggedCategories"],
		serde_json::json!(["violence"])
	);
}

#[test]
fn webhook_reject_records_guardrail_info() {
	use crate::llm::policy::webhook::{RejectAction, RequestAction};

	let mut req = TextRequest {
		content: String::new(),
	};
	let (outcome, detail) = Policy::webhook_request_outcome(
		RequestAction::Reject(RejectAction {
			body: "blocked".to_string(),
			status_code: 403,
			reason: Some("policy violation".to_string()),
		}),
		&[],
		&mut req,
	)
	.unwrap();
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
	assert_eq!(
		detail.unwrap().action_reason.as_deref(),
		Some("policy violation")
	);
}

#[test]
fn test_get_webhook_forward_headers() {
	let mut headers = HeaderMap::new();
	headers.append("x-test-header", HeaderValue::from_static("first-value"));
	headers.append("x-test-header", HeaderValue::from_static("test-value"));
	headers.insert(
		"x-another-header",
		HeaderValue::from_static("another-value"),
	);
	headers.insert(
		"x-regex-header",
		HeaderValue::from_static("regex-match-123"),
	);
	headers.insert(
		"x-comma-header",
		HeaderValue::from_static("first-value,test-value"),
	);

	let header_matches = vec![
		HeaderMatch {
			name: crate::http::HeaderOrPseudo::Header(HeaderName::from_static("x-test-header")),
			value: HeaderValueMatch::Exact(HeaderValue::from_static("test-value")),
		},
		HeaderMatch {
			name: crate::http::HeaderOrPseudo::Header(HeaderName::from_static("x-another-header")),
			value: HeaderValueMatch::Exact(HeaderValue::from_static("wrong-value")),
		},
		HeaderMatch {
			name: crate::http::HeaderOrPseudo::Header(HeaderName::from_static("x-regex-header")),
			value: HeaderValueMatch::Regex(regex::Regex::new(r"regex-match-\d+").unwrap()),
		},
		HeaderMatch {
			name: crate::http::HeaderOrPseudo::Header(HeaderName::from_static("x-missing-header")),
			value: HeaderValueMatch::Exact(HeaderValue::from_static("some-value")),
		},
		HeaderMatch {
			name: crate::http::HeaderOrPseudo::Header(HeaderName::from_static("x-comma-header")),
			value: HeaderValueMatch::Exact(HeaderValue::from_static("test-value")),
		},
	];

	let result = Policy::get_webhook_forward_headers(&headers, &header_matches);

	assert_eq!(result.len(), 3);
	assert_eq!(
		result
			.get_all("x-test-header")
			.iter()
			.cloned()
			.collect::<Vec<_>>(),
		vec![
			HeaderValue::from_static("first-value"),
			HeaderValue::from_static("test-value"),
		]
	);
	assert_eq!(
		result.get("x-regex-header").unwrap(),
		&HeaderValue::from_static("regex-match-123")
	);
	assert!(!result.contains_key("x-comma-header"));
}

#[test]
fn test_rejection_with_json_headers() {
	let rejection = RequestRejection {
		body: Bytes::from(r#"{"error": {"message": "test", "type": "invalid_request_error"}}"#),
		status: StatusCode::BAD_REQUEST,
		headers: Some(HeaderModifier {
			set: vec![
				(
					::http::HeaderName::from_static("content-type"),
					::http::HeaderValue::from_static("application/json"),
				),
				(
					::http::HeaderName::from_static("x-custom-header"),
					::http::HeaderValue::from_static("custom-value"),
				),
			],
			add: vec![],
			remove: vec![],
			invalid: None,
		}),
	};

	let response = rejection.as_response();
	assert_eq!(response.status(), StatusCode::BAD_REQUEST);
	assert_eq!(
		response.headers().get("content-type").unwrap(),
		"application/json"
	);
	assert_eq!(
		response.headers().get("x-custom-header").unwrap(),
		"custom-value"
	);
}

#[test]
fn test_rejection_add_multiple_header_values() {
	let rejection = RequestRejection {
		body: Bytes::from("blocked"),
		status: StatusCode::FORBIDDEN,
		headers: Some(HeaderModifier {
			set: vec![],
			add: vec![
				(
					::http::HeaderName::from_static("x-blocked-category"),
					::http::HeaderValue::from_static("violence"),
				),
				(
					::http::HeaderName::from_static("x-blocked-category"),
					::http::HeaderValue::from_static("hate"),
				),
			],
			remove: vec![],
			invalid: None,
		}),
	};

	let response = rejection.as_response();
	let values: Vec<_> = response
		.headers()
		.get_all("x-blocked-category")
		.iter()
		.map(|v| v.to_str().unwrap())
		.collect();
	assert_eq!(values, vec!["violence", "hate"]);
}

#[test]
fn test_rejection_backwards_compatibility() {
	// Simulate old config without headers field
	let rejection = RequestRejection {
		body: Bytes::from("error message"),
		status: StatusCode::FORBIDDEN,
		headers: None,
	};

	let response = rejection.as_response();
	assert_eq!(response.status(), StatusCode::FORBIDDEN);
	// Should have no extra headers
	assert!(response.headers().is_empty());
}

#[test]
fn test_rejection_default() {
	let rejection = RequestRejection::default();
	let response = rejection.as_response();
	assert_eq!(response.status(), StatusCode::FORBIDDEN);
	assert!(response.headers().is_empty());
}

#[test]
fn test_rejection_set_and_remove_headers() {
	let rejection = RequestRejection {
		body: Bytes::from("test"),
		status: StatusCode::BAD_REQUEST,
		headers: Some(HeaderModifier {
			set: vec![(
				::http::HeaderName::from_static("content-type"),
				::http::HeaderValue::from_static("application/json"),
			)],
			add: vec![],
			remove: vec![::http::header::SERVER],
			invalid: None,
		}),
	};

	let response = rejection.as_response();
	assert_eq!(
		response.headers().get("content-type").unwrap(),
		"application/json"
	);
	assert!(response.headers().get("server").is_none());
}

#[test]
fn test_prompt_caching_policy_deserialization() {
	use serde_json::json;

	let json = json!({
		"promptCaching": {
			"cacheSystem": true,
			"cacheMessages": true,
			"cacheTools": false,
			"minTokens": 1024
		}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();
	let caching = policy.prompt_caching.unwrap();

	assert!(caching.cache_system);
	assert!(caching.cache_messages);
	assert!(!caching.cache_tools);
	assert_eq!(caching.min_tokens, Some(1024));
	assert_eq!(caching.cache_message_offset, 0);
}

#[test]
fn test_prompt_caching_policy_defaults() {
	use serde_json::json;

	// Empty config should have system and messages enabled by default
	let json = json!({
		"promptCaching": {}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();
	let caching = policy.prompt_caching.unwrap();

	assert!(caching.cache_system); // Default: true
	assert!(caching.cache_messages); // Default: true
	assert!(!caching.cache_tools); // Default: false
	assert_eq!(caching.min_tokens, Some(1024)); // Default: 1024
	assert_eq!(caching.cache_message_offset, 0); // Default: 0
}

#[test]
fn test_policy_without_prompt_caching_field() {
	use serde_json::json;

	let json = json!({
		"modelAliases": {
			"gpt-4": "anthropic.claude-3-sonnet-20240229-v1:0"
		}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();

	// prompt_caching should be None when not specified
	assert!(policy.prompt_caching.is_none());
}

#[test]
fn test_prompt_caching_explicit_disable() {
	use serde_json::json;

	// Explicitly disable caching
	let json = json!({
		"promptCaching": null
	});

	let policy: Policy = serde_json::from_value(json).unwrap();

	// Should be None when explicitly set to null
	assert!(policy.prompt_caching.is_none());
}

#[test]
fn test_prompt_caching_with_offset() {
	use serde_json::json;

	let json = json!({
		"promptCaching": {
			"cacheMessages": true,
			"cacheMessageOffset": 4
		}
	});

	let policy: Policy = serde_json::from_value(json).unwrap();
	let caching = policy.prompt_caching.unwrap();

	assert!(caching.cache_messages);
	assert_eq!(caching.cache_message_offset, 4);
}

#[test]
fn test_resolve_route() {
	let mut routes = IndexMap::new();
	routes.insert(
		strng::literal!("/completions"),
		crate::llm::RouteType::Completions,
	);
	routes.insert(
		strng::literal!("/v1/messages"),
		crate::llm::RouteType::Messages,
	);
	routes.insert(
		strng::literal!("/v1/embeddings"),
		crate::llm::RouteType::Embeddings,
	);
	routes.insert(strng::literal!("*"), crate::llm::RouteType::Passthrough);

	let policy = Policy {
		routes: SortedRoutes::from_iter(routes.into_iter().map(|(k, v)| (strng::new(k), v))),
		..Default::default()
	};

	// Suffix matching
	assert_eq!(
		policy.resolve_route("/v1/chat/completions"),
		crate::llm::RouteType::Completions
	);
	assert_eq!(
		policy.resolve_route("/api/completions"),
		crate::llm::RouteType::Completions
	);
	// Exact suffix match
	assert_eq!(
		policy.resolve_route("/v1/messages"),
		crate::llm::RouteType::Messages
	);
	// Embeddings route
	assert_eq!(
		policy.resolve_route("/v1/embeddings"),
		crate::llm::RouteType::Embeddings
	);
	// Wildcard fallback
	assert_eq!(
		policy.resolve_route("/v1/models"),
		crate::llm::RouteType::Passthrough
	);
	// Empty routes defaults to Completions
	assert_eq!(
		Policy::default().resolve_route("/any/path"),
		crate::llm::RouteType::Completions
	);
}

#[test]
fn test_model_alias_wildcard_resolution() {
	let mut policy = Policy {
		model_aliases: HashMap::from([
			(strng::new("gpt-4"), strng::new("exact-target")),
			(
				strng::new("claude-haiku-3.5-*"),
				strng::new("haiku-3.5-target"),
			),
			(strng::new("claude-haiku-*"), strng::new("haiku-target")),
			(strng::new("*-sonnet-*"), strng::new("sonnet-target")),
		]),
		..Default::default()
	};

	policy.compile_model_alias_patterns();

	// Exact match takes precedence over wildcards
	assert_eq!(
		policy.resolve_model_alias("gpt-4"),
		Some(&strng::new("exact-target"))
	);

	// Longer patterns are more specific (checked first)
	assert_eq!(
		policy.resolve_model_alias("claude-haiku-3.5-v1"),
		Some(&strng::new("haiku-3.5-target")) // Matches "claude-haiku-3.5-*" not "claude-haiku-*"
	);
	assert_eq!(
		policy.resolve_model_alias("claude-haiku-v1"),
		Some(&strng::new("haiku-target")) // Only matches "claude-haiku-*"
	);
	assert_eq!(
		policy.resolve_model_alias("other-sonnet-model"),
		Some(&strng::new("sonnet-target")) // Matches "*-sonnet-*"
	);

	// No match returns None
	assert_eq!(policy.resolve_model_alias("unmatched-model"), None);
}

#[test]
fn test_model_alias_pattern_validation() {
	// Pattern must contain wildcard
	assert!(ModelAliasPattern::from_wildcard("no-wildcards").is_err());

	// Special characters are escaped (dot is literal, not regex wildcard)
	let pattern = ModelAliasPattern::from_wildcard("test.*").unwrap();
	assert!(pattern.matches("test.v1"));
	assert!(!pattern.matches("testXv1")); // X doesn't match literal dot
}

// ============================================================================
// Bedrock Guardrails Tests
// ============================================================================

mod bedrock_guardrails_tests {
	use serde_json::json;

	use super::super::bedrock_guardrails::*;

	#[test]
	fn test_apply_guardrail_response_is_blocked_true() {
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [{"text": "Sorry, I can't help with that."}],
			"assessments": [{
				"contentPolicy": {
					"filters": [{
						"action": "BLOCKED",
						"type": "HATE",
						"confidence": "HIGH"
					}]
				}
			}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
		assert!(!response.is_anonymized());
	}

	#[test]
	fn test_apply_guardrail_response_is_blocked_false() {
		let json = json!({
			"action": "NONE",
			"outputs": [{"text": "Hello, world!"}],
			"assessments": [{}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
		assert!(!response.is_anonymized());
	}

	#[test]
	fn test_apply_guardrail_request_serialization() {
		let request = ApplyGuardrailRequest {
			source: GuardrailSource::Input,
			content: vec![GuardrailContentBlock {
				text: GuardrailTextBlock {
					text: "Hello, world!".to_string(),
				},
			}],
		};

		let serialized = serde_json::to_value(&request).unwrap();
		assert_eq!(serialized["source"], "INPUT");
		assert_eq!(serialized["content"][0]["text"]["text"], "Hello, world!");
	}

	#[test]
	fn test_apply_guardrail_request_multiple_content_blocks() {
		let request = ApplyGuardrailRequest {
			source: GuardrailSource::Output,
			content: vec![
				GuardrailContentBlock {
					text: GuardrailTextBlock {
						text: "First message".to_string(),
					},
				},
				GuardrailContentBlock {
					text: GuardrailTextBlock {
						text: "Second message".to_string(),
					},
				},
			],
		};

		let serialized = serde_json::to_value(&request).unwrap();
		assert_eq!(serialized["source"], "OUTPUT");
		assert_eq!(serialized["content"].as_array().unwrap().len(), 2);
		assert_eq!(serialized["content"][0]["text"]["text"], "First message");
		assert_eq!(serialized["content"][1]["text"]["text"], "Second message");
	}

	#[test]
	fn test_apply_guardrail_response_roundtrip() {
		// Simulate a realistic AWS Bedrock Guardrails API response
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [{"text": "I can't help with that request."}],
			"assessments": [{
				"topicPolicy": {
					"topics": [{
						"action": "BLOCKED",
						"name": "Finance",
						"type": "DENY"
					}]
				}
			}],
			"usage": {
				"topicPolicyUnits": 1,
				"contentPolicyUnits": 0,
				"wordPolicyUnits": 0
			}
		});

		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
		assert!(!response.is_anonymized());
		assert_eq!(response.action, GuardrailAction::GuardrailIntervened);
	}

	#[test]
	fn test_apply_guardrail_response_anonymized() {
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [{"text": "My name is {NAME} and my email is {EMAIL}"}],
			"assessments": [{
				"sensitiveInformationPolicy": {
					"piiEntities": [
						{
							"action": "ANONYMIZED",
							"match": "John Doe",
							"type": "NAME"
						},
						{
							"action": "ANONYMIZED",
							"match": "john@example.com",
							"type": "EMAIL"
						}
					]
				}
			}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
		assert!(response.is_anonymized());
		assert_eq!(
			response.into_output_texts(),
			vec!["My name is {NAME} and my email is {EMAIL}"]
		);
	}

	#[test]
	fn test_apply_guardrail_response_mixed_block_and_anonymize() {
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [{"text": "blocked"}],
			"assessments": [{
				"sensitiveInformationPolicy": {
					"piiEntities": [{
						"action": "ANONYMIZED",
						"match": "John Doe",
						"type": "NAME"
					}]
				},
				"contentPolicy": {
					"filters": [{
						"action": "BLOCKED",
						"type": "HATE",
						"confidence": "HIGH"
					}]
				}
			}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
		assert!(!response.is_anonymized());
	}

	#[test]
	fn test_apply_guardrail_response_output_texts() {
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [
				{"text": "First message with {NAME}"},
				{"text": "Second message with {EMAIL}"}
			],
			"assessments": [{
				"sensitiveInformationPolicy": {
					"piiEntities": [{
						"action": "ANONYMIZED",
						"match": "test",
						"type": "NAME"
					}]
				}
			}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_anonymized());
		assert_eq!(
			response.into_output_texts(),
			vec!["First message with {NAME}", "Second message with {EMAIL}"]
		);
	}

	#[test]
	fn test_apply_guardrail_response_intervened_no_assessments() {
		let json = json!({
			"action": "GUARDRAIL_INTERVENED",
			"outputs": [{"text": "I can't help with that."}],
			"assessments": [{
				"automatedReasoningPolicy": {
					"findings": [{"invalid": {"logicWarning": {"type": "ALWAYS_FALSE"}}}]
				}
			}]
		});
		let response: ApplyGuardrailResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
		assert!(!response.is_anonymized());
		assert!(response.is_intervened());
	}
}

/// Build an intervened ApplyGuardrail response from output texts and assessments JSON.
fn bedrock_intervened(
	outputs: &[&str],
	assessments: serde_json::Value,
) -> bedrock_guardrails::ApplyGuardrailResponse {
	serde_json::from_value(serde_json::json!({
		"action": "GUARDRAIL_INTERVENED",
		"outputs": outputs.iter().map(|t| serde_json::json!({"text": t})).collect::<Vec<_>>(),
		"assessments": assessments,
	}))
	.unwrap()
}

fn bedrock_anonymized_assessments() -> serde_json::Value {
	serde_json::json!([{
		"sensitiveInformationPolicy": {
			"piiEntities": [{"action": "ANONYMIZED", "match": "x", "type": "NAME"}]
		}
	}])
}

fn bedrock_test_config() -> BedrockGuardrails {
	BedrockGuardrails {
		failure_mode: FailureMode::FailClosed,
		guardrail_identifier: strng::new("gr-test"),
		guardrail_version: strng::new("1"),
		region: strng::new("us-west-2"),
		policies: Default::default(),
		action: Default::default(),
	}
}

/// Assert what the Bedrock guard would send, then run an anonymize verdict through
/// the real outcome path and apply the resulting mask to the request.
fn apply_bedrock_request_mask(req: &mut dyn RequestType, sent: &[&str], masked: &[&str]) {
	assert_eq!(Policy::request_texts(req), sent);
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		bedrock_intervened(masked, bedrock_anonymized_assessments()),
		sent.len(),
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Masked(_)));
	let (_, rejection) =
		Policy::apply_request_guard_outcome(outcome.map_mask(RequestGuardMutation::Texts), req)
			.unwrap();
	assert!(rejection.is_none());
}

/// Same as `apply_bedrock_request_mask`, but for responses.
fn apply_bedrock_response_mask(resp: &mut dyn ResponseType, sent: &[&str], masked: &[&str]) {
	let (texts, in_scope) = Policy::scoped_response_texts(resp, &default_response_scope());
	assert_eq!(texts, sent);
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		bedrock_intervened(masked, bedrock_anonymized_assessments()),
		sent.len(),
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Masked(_)));
	let (_, rejection) = Policy::apply_response_guard_outcome(
		outcome.map_mask(|mask| ResponseGuardMutation::Texts(mask.scatter(&in_scope))),
		&RequestRejection::default(),
		resp,
	)
	.unwrap();
	assert!(rejection.is_none());
}

#[test]
fn bedrock_response_mask_only_replaces_scoped_tool_output() {
	let mut resp: crate::llm::types::responses::Response = serde_json::from_value(serde_json::json!({
		"id": "response", "status": "completed", "model": "model", "output": [
			{"type": "mcp_call", "id": "call", "server_label": "server", "name": "tool", "arguments": "arguments", "output": "sensitive result"},
			{"type": "function_call", "call_id": "call", "name": "tool", "arguments": "other arguments"}
		]
	})).unwrap();
	let mut expected = serde_json::to_value(&resp).unwrap();
	expected["output"][0]["output"] = serde_json::json!("masked result");
	let (texts, in_scope) = Policy::scoped_response_texts(&mut resp, &[ContentScope::ToolOutput]);
	assert_eq!(texts, ["sensitive result"]);
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		bedrock_intervened(&["masked result"], bedrock_anonymized_assessments()),
		texts.len(),
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	let (action, rejection) = Policy::apply_response_guard_outcome(
		outcome.map_mask(|mask| ResponseGuardMutation::Texts(mask.scatter(&in_scope))),
		&RequestRejection::default(),
		&mut resp,
	)
	.unwrap();
	assert_eq!(action, GuardrailAction::Mask);
	assert!(rejection.is_none());
	assert_eq!(serde_json::to_value(&resp).unwrap(), expected);
}

#[test]
fn bedrock_request_mask_preserves_completions_content_parts() {
	let mut req: crate::llm::types::completions::Request =
		serde_json::from_value(serde_json::json!({
			"model": "gpt-4o",
			"messages": [{
				"role": "user",
				"content": [
					{"type": "text", "text": "My name is Jane"},
					{"type": "image_url", "image_url": {"url": "https://example.com/image.png"}},
					{"type": "text", "text": "Email jane@example.com"}
				]
			}]
		}))
		.unwrap();

	apply_bedrock_request_mask(
		&mut req,
		&["My name is Jane", "Email jane@example.com"],
		&["My name is {NAME}", "Email {EMAIL}"],
	);

	let value = serde_json::to_value(req).unwrap();
	assert_eq!(
		value["messages"][0]["content"][0]["text"],
		"My name is {NAME}"
	);
	assert_eq!(
		value["messages"][0]["content"][1]["image_url"]["url"],
		"https://example.com/image.png"
	);
	assert_eq!(value["messages"][0]["content"][2]["text"], "Email {EMAIL}");
}

#[test]
fn bedrock_request_mask_preserves_anthropic_content_parts() {
	let mut req: crate::llm::types::messages::Request = serde_json::from_value(serde_json::json!({
		"model": "claude-sonnet-4-20250514",
		"max_tokens": 128,
		"system": [{"type": "text", "text": "Contact Jane", "cache_control": {"type": "ephemeral"}}],
		"messages": [{
			"role": "user",
			"content": [
				{"type": "text", "text": "Email jane@example.com"},
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}
			]
		}]
	}))
	.unwrap();

	apply_bedrock_request_mask(
		&mut req,
		&["Contact Jane", "Email jane@example.com"],
		&["Contact {NAME}", "Email {EMAIL}"],
	);

	let value = serde_json::to_value(req).unwrap();
	assert_eq!(value["system"][0]["text"], "Contact {NAME}");
	assert_eq!(value["system"][0]["cache_control"]["type"], "ephemeral");
	assert_eq!(value["messages"][0]["content"][0]["text"], "Email {EMAIL}");
	assert_eq!(value["messages"][0]["content"][1]["source"]["data"], "AA==");
}

#[test]
fn bedrock_request_mask_preserves_responses_input_items() {
	let mut req: crate::llm::types::responses::Request = serde_json::from_value(serde_json::json!({
		"model": "gpt-4o",
		"instructions": "Contact Jane",
		"input": [{
			"role": "user",
			"content": [
				{"type": "input_text", "text": "Email jane@example.com"},
				{"type": "input_image", "image_url": "https://example.com/image.png"}
			]
		}]
	}))
	.unwrap();

	apply_bedrock_request_mask(
		&mut req,
		&["Contact Jane", "Email jane@example.com"],
		&["Contact {NAME}", "Email {EMAIL}"],
	);

	let value = serde_json::to_value(req).unwrap();
	assert_eq!(value["instructions"], "Contact {NAME}");
	assert_eq!(value["input"][0]["content"][0]["text"], "Email {EMAIL}");
	assert_eq!(
		value["input"][0]["content"][1]["image_url"],
		"https://example.com/image.png"
	);
}

/// A blocked intervention returns a single canned message no matter how many blocks
/// were sent; it must reject rather than error out or misapply the canned text.
#[test]
fn bedrock_blocked_intervention_with_canned_output_rejects() {
	let resp = bedrock_intervened(
		&["Sorry, I can't help with that."],
		serde_json::json!([{
			"topicPolicy": {"topics": [{"action": "BLOCKED", "name": "Finance", "type": "DENY"}]}
		}]),
	);
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		resp,
		3,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
}

async fn bedrock_rejected_body(outcome: GuardrailOutcome<TextReplacements>) -> Bytes {
	let GuardrailOutcome::Rejected(resp) = outcome else {
		panic!("expected a rejection outcome");
	};
	resp.into_body().collect().await.unwrap().to_bytes()
}

fn bedrock_blocked_response() -> bedrock_guardrails::ApplyGuardrailResponse {
	bedrock_intervened(
		&["Sorry, I can't help with that."],
		serde_json::json!([{
			"topicPolicy": {"topics": [{"action": "BLOCKED", "name": "Finance", "type": "DENY"}]}
		}]),
	)
}

#[tokio::test]
async fn bedrock_block_passes_block_message_through() {
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		bedrock_blocked_response(),
		1,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert_eq!(
		bedrock_rejected_body(outcome).await,
		Bytes::from("Sorry, I can't help with that.")
	);
}

/// A configured custom rejection body always wins over Bedrock's block message.
#[tokio::test]
async fn bedrock_blocked_custom_rejection_body_wins() {
	let rejection = RequestRejection {
		body: Bytes::from("custom denied"),
		..Default::default()
	};
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		bedrock_blocked_response(),
		1,
		&rejection,
		&bedrock_test_config(),
	);
	assert_eq!(
		bedrock_rejected_body(outcome).await,
		Bytes::from("custom denied")
	);
}

/// A non-block intervention keeps the default body; masked content never leaks.
#[tokio::test]
async fn bedrock_anonymize_mismatch_keeps_default_body() {
	let resp = bedrock_intervened(&["Email {EMAIL}"], bedrock_anonymized_assessments());
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		resp,
		2,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert_eq!(bedrock_rejected_body(outcome).await, default_body());
}

/// Automated reasoning findings carry no `action` field; even when the output count
/// happens to match, the canned message must not be applied as a mask.
#[test]
fn bedrock_unrecognized_intervention_rejects_instead_of_masking() {
	let resp = bedrock_intervened(
		&["I can't help with that."],
		serde_json::json!([{
			"automatedReasoningPolicy": {"findings": [{"impossible": {}}]}
		}]),
	);
	let (outcome, _) = Policy::bedrock_guardrail_outcome(
		resp,
		1,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
}

/// Masked outputs that can't be mapped one-to-one onto the sent blocks must reject
/// rather than misalign replacements or fail the whole request.
#[test]
fn bedrock_masked_output_count_mismatch_rejects() {
	let resp = bedrock_intervened(&["Email {EMAIL}"], bedrock_anonymized_assessments());
	// The final decision is a rejection despite the anonymize verdict.
	let (outcome, detail) = Policy::bedrock_guardrail_outcome(
		resp,
		2,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
	assert!(detail.is_some());
}

/// A masked intervention must carry detail with its assessment metadata.
#[test]
fn bedrock_masked_intervention_records_guardrail_info() {
	let (outcome, detail) = Policy::bedrock_guardrail_outcome(
		bedrock_intervened(&["My name is {NAME}"], bedrock_anonymized_assessments()),
		1,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Masked(_)));
	let detail = detail.unwrap();
	assert_eq!(detail.guardrail_id.as_deref(), Some("gr-test"));
	assert_eq!(detail.guardrail_version.as_deref(), Some("1"));
	assert_eq!(
		detail.assessments[0]["sensitiveInformationPolicy"]["piiEntities"][0]["type"],
		"NAME"
	);
}

/// A blocked intervention must record a reject entry carrying the action reason
/// and the assessment metadata, without matched content or unknown fields.
#[test]
fn bedrock_blocked_intervention_records_guardrail_info() {
	let resp: bedrock_guardrails::ApplyGuardrailResponse =
		serde_json::from_value(serde_json::json!({
			"action": "GUARDRAIL_INTERVENED",
			"actionReason": "Guardrail blocked.",
			"outputs": [{"text": "Sorry, I can't help with that."}],
			"assessments": [{
				"topicPolicy": {"topics": [{"action": "BLOCKED", "name": "Finance", "type": "DENY"}]},
				"sensitiveInformationPolicy": {
					"piiEntities": [{"match": "john.doe@example.com", "type": "EMAIL", "action": "BLOCKED"}],
					"regexes": [{"name": "acct", "regex": "a-[0-9]+", "match": "a-42", "action": "BLOCKED"}]
				},
				"wordPolicy": {"customWords": [{"match": "secretword", "action": "BLOCKED"}]},
				"automatedReasoningPolicy": {"findings": [{"claim": "user text"}]},
				"invocationMetrics": {"guardrailProcessingLatency": 128},
				"appliedGuardrailDetails": {
					"guardrailId": "gr-test",
					"guardrailVersion": "1",
					"guardrailOrigin": ["REQUEST"]
				}
			}]
		}))
		.unwrap();
	let (outcome, detail) = Policy::bedrock_guardrail_outcome(
		resp,
		1,
		&RequestRejection::default(),
		&bedrock_test_config(),
	);
	assert!(matches!(outcome, GuardrailOutcome::Rejected(_)));
	let detail = detail.unwrap();
	assert_eq!(detail.action_reason.as_deref(), Some("Guardrail blocked."));
	let assessment = &detail.assessments[0];
	assert_eq!(assessment["topicPolicy"]["topics"][0]["name"], "Finance");
	assert_eq!(
		assessment["sensitiveInformationPolicy"]["piiEntities"][0]["type"],
		"EMAIL"
	);
	assert_eq!(
		assessment["invocationMetrics"]["guardrailProcessingLatency"],
		128
	);
	assert_eq!(
		assessment["appliedGuardrailDetails"]["guardrailId"],
		"gr-test"
	);
	// An unknown policy keeps only a top-level marker; nested content and keys
	// under it are gone, as are matched-text fields under known policies.
	assert_eq!(assessment["automatedReasoningPolicy"], "[redacted]");
	assert!(
		assessment["sensitiveInformationPolicy"]["piiEntities"][0]
			.get("match")
			.is_none()
	);
	let json = serde_json::to_string(&detail.assessments).unwrap();
	assert!(!json.contains("john.doe"));
	assert!(!json.contains("secretword"));
	assert!(!json.contains("a-42"));
	assert!(!json.contains("findings"));
}

#[test]
fn bedrock_scope_skips_tool_texts_and_keeps_mask_aligned() {
	let mut req: crate::llm::types::completions::Request =
		serde_json::from_value(serde_json::json!({
			"model": "gpt-4o",
			"messages": [
				{"role": "system", "content": "be helpful"},
				{"role": "tool", "tool_call_id": "call_1", "content": "customer jane@example.com"},
				{"role": "user", "content": "email jane@example.com please"}
			]
		}))
		.unwrap();

	let (sent, in_scope) = Policy::scoped_request_texts(&mut req, &message_scopes());
	assert_eq!(sent, vec!["be helpful", "email jane@example.com please"]);
	assert_eq!(in_scope, vec![true, false, true]);

	let outcome = Policy::bedrock_guardrail_outcome(
		bedrock_intervened(
			&["be helpful", "email {EMAIL} please"],
			bedrock_anonymized_assessments(),
		),
		sent.len(),
		&RequestRejection::default(),
		&bedrock_test_config(),
	)
	.0
	.map_mask(|mask| RequestGuardMutation::Texts(mask.scatter(&in_scope)));
	let (_, rejection) = Policy::apply_request_guard_outcome(outcome, &mut req).unwrap();
	assert!(rejection.is_none());

	let value = serde_json::to_value(req).unwrap();
	assert_eq!(value["messages"][1]["content"], "customer jane@example.com");
	assert_eq!(value["messages"][2]["content"], "email {EMAIL} please");
}

#[test]
fn bedrock_response_mask_preserves_choice_metadata() {
	let mut resp: crate::llm::types::completions::Response =
		serde_json::from_value(serde_json::json!({
			"model": "gpt-4o",
			"usage": null,
			"choices": [{
				"index": 0,
				"finish_reason": "tool_calls",
				"message": {
					"role": "assistant",
					"content": "Contact Jane",
					"tool_calls": [{"id": "call_1", "type": "function"}]
				}
			}]
		}))
		.unwrap();

	apply_bedrock_response_mask(&mut resp, &["Contact Jane"], &["Contact {NAME}"]);

	let value = serde_json::to_value(resp).unwrap();
	assert_eq!(value["choices"][0]["message"]["content"], "Contact {NAME}");
	assert_eq!(
		value["choices"][0]["message"]["tool_calls"][0]["id"],
		"call_1"
	);
	assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
}

/// Masking rewrites the text a citation's offsets point into; stale offsets and
/// logprobs must be dropped, while untouched parts keep theirs.
#[test]
fn bedrock_response_mask_clears_stale_annotation_offsets() {
	let mut resp: crate::llm::types::responses::Response =
		serde_json::from_value(serde_json::json!({
			"id": "resp_01", "status": "completed", "model": "gpt-4o",
			"output": [
				{"type": "message", "id": "msg_01", "role": "assistant", "status": "completed", "content": [
					{"type": "output_text", "logprobs": null, "text": "See the docs.", "annotations": [
						{"type": "url_citation", "url": "https://example.com", "title": "Docs", "start_index": 0, "end_index": 12}
					]},
					{"type": "output_text", "logprobs": null, "text": "Email jane@example.com", "annotations": []}
				]}
			]
		}))
		.unwrap();

	apply_bedrock_response_mask(
		&mut resp,
		&["See the docs.", "Email jane@example.com"],
		&["See the docs.", "Email {EMAIL}"],
	);

	let value = serde_json::to_value(resp).unwrap();
	let parts = &value["output"][0]["content"];
	// untouched part keeps its citation
	assert_eq!(parts[0]["text"], "See the docs.");
	assert_eq!(parts[0]["annotations"][0]["url"], "https://example.com");
	assert_eq!(parts[1]["text"], "Email {EMAIL}");
	assert_eq!(parts[1]["annotations"], serde_json::json!([]));
}

// ============================================================================
// Google Model Armor Tests
// ============================================================================

mod google_model_armor_tests {
	use serde_json::json;

	use super::super::google_model_armor::*;

	#[test]
	fn test_match_state_deserialization() {
		let json = json!("MATCH_FOUND");
		let state: MatchState = serde_json::from_value(json).unwrap();
		assert_eq!(state, MatchState::MatchFound);

		let json = json!("NO_MATCH_FOUND");
		let state: MatchState = serde_json::from_value(json).unwrap();
		assert_eq!(state, MatchState::NoMatchFound);

		// Unknown values should deserialize to Unknown
		let json = json!("SOME_NEW_STATE");
		let state: MatchState = serde_json::from_value(json).unwrap();
		assert_eq!(state, MatchState::Unknown);
	}

	#[test]
	fn test_sanitize_response_empty_is_not_blocked() {
		let response = SanitizeResponse::default();
		assert!(!response.is_blocked());

		let json = json!({});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_no_matches_is_not_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": []
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_rai_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"raiFilterResult": {
						"matchState": "MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_pi_jailbreak_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"piAndJailbreakFilterResult": {
						"matchState": "MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_malicious_uri_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"maliciousUriFilterResult": {
						"matchState": "MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_csam_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"csamFilterResult": {
						"matchState": "MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_virus_scan_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"virusScanFilterResult": {
						"matchState": "MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_sdp_inspect_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"sdpFilterResult": {
						"inspectResult": {
							"matchState": "MATCH_FOUND"
						}
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_sdp_deidentify_filter_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"sdpFilterResult": {
						"deidentifyResult": {
							"matchState": "MATCH_FOUND"
						}
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_no_match_found_is_not_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": [{
					"raiFilterResult": {
						"matchState": "NO_MATCH_FOUND"
					},
					"piAndJailbreakFilterResult": {
						"matchState": "NO_MATCH_FOUND"
					}
				}]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_filter_results_as_map() {
		// Test that FilterResults can be deserialized as a map (some API versions use this)
		let json = json!({
			"sanitizationResult": {
				"filterResults": {
					"filter1": {
						"raiFilterResult": {
							"matchState": "MATCH_FOUND"
						}
					}
				}
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_filter_results_map_not_blocked() {
		let json = json!({
			"sanitizationResult": {
				"filterResults": {
					"filter1": {
						"raiFilterResult": {
							"matchState": "NO_MATCH_FOUND"
						}
					},
					"filter2": {
						"piAndJailbreakFilterResult": {
							"matchState": "NO_MATCH_FOUND"
						}
					}
				}
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
	}

	#[test]
	fn test_sanitize_response_multiple_filters_one_blocked() {
		// Even if most filters pass, one MATCH_FOUND should block
		let json = json!({
			"sanitizationResult": {
				"filterResults": [
					{
						"raiFilterResult": {
							"matchState": "NO_MATCH_FOUND"
						}
					},
					{
						"piAndJailbreakFilterResult": {
							"matchState": "MATCH_FOUND"
						}
					},
					{
						"maliciousUriFilterResult": {
							"matchState": "NO_MATCH_FOUND"
						}
					}
				]
			}
		});
		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}

	#[test]
	fn test_sanitize_user_prompt_request_serialization() {
		let request = SanitizeUserPromptRequest {
			user_prompt_data: UserPromptData {
				text: "Hello, how are you?".to_string(),
			},
		};

		let serialized = serde_json::to_value(&request).unwrap();
		assert_eq!(
			serialized["user_prompt_data"]["text"],
			"Hello, how are you?"
		);
	}

	#[test]
	fn test_sanitize_model_response_request_serialization() {
		let request = SanitizeModelResponseRequest {
			model_response_data: ModelResponseData {
				text: "I'm doing well, thank you!".to_string(),
			},
		};

		let serialized = serde_json::to_value(&request).unwrap();
		assert_eq!(
			serialized["model_response_data"]["text"],
			"I'm doing well, thank you!"
		);
	}

	#[test]
	fn test_filter_results_entries_list() {
		let results = FilterResults::List(vec![
			FilterResultEntry::default(),
			FilterResultEntry::default(),
		]);
		assert_eq!(results.entries().len(), 2);
	}

	#[test]
	fn test_filter_results_entries_map() {
		let mut map = std::collections::HashMap::new();
		map.insert("filter1".to_string(), FilterResultEntry::default());
		map.insert("filter2".to_string(), FilterResultEntry::default());
		let results = FilterResults::Map(map);
		assert_eq!(results.entries().len(), 2);
	}

	#[test]
	fn test_realistic_model_armor_response() {
		// Simulate a realistic Google Model Armor API response
		let json = json!({
			"sanitizationResult": {
				"filterResults": [
					{
						"raiFilterResult": {
							"matchState": "NO_MATCH_FOUND",
							"raiFilterTypeResults": {}
						},
						"sdpFilterResult": {
							"inspectResult": {
								"matchState": "NO_MATCH_FOUND"
							}
						}
					}
				],
				"filterMatchState": "NO_MATCH_FOUND",
				"invocationResult": "SUCCESS"
			}
		});

		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(!response.is_blocked());
	}

	#[test]
	fn test_realistic_model_armor_blocked_response() {
		// Simulate a realistic Google Model Armor API response with content blocked
		let json = json!({
			"sanitizationResult": {
				"filterResults": [
					{
						"raiFilterResult": {
							"matchState": "MATCH_FOUND",
							"raiFilterTypeResults": {
								"dangerous": {
									"matchState": "MATCH_FOUND",
									"confidenceLevel": "HIGH"
								}
							}
						}
					}
				],
				"filterMatchState": "MATCH_FOUND",
				"invocationResult": "SUCCESS"
			}
		});

		let response: SanitizeResponse = serde_json::from_value(json).unwrap();
		assert!(response.is_blocked());
	}
}

// ============================================================================
// Prompt Guard Configuration Tests
// ============================================================================

mod prompt_guard_config_tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn test_bedrock_guardrails_config_deserialization() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "my-guardrail-id",
						"guardrailVersion": "1",
						"region": "us-east-1",
						"policies": {
							"backendAuth": {
								"aws": {
									"accessKeyId": "AKIAIOSFODNN7EXAMPLE",
									"secretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
								}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		assert_eq!(prompt_guard.request.len(), 1);

		match &prompt_guard.request[0].kind {
			RequestGuardKind::BedrockGuardrails(bg) => {
				assert_eq!(bg.guardrail_identifier.as_str(), "my-guardrail-id");
				assert_eq!(bg.guardrail_version.as_str(), "1");
				assert_eq!(bg.region.as_str(), "us-east-1");
				assert!(!bg.policies.is_empty());
			},
			_ => panic!("Expected BedrockGuardrails guard kind"),
		}
	}

	#[test]
	fn test_google_model_armor_config_deserialization() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"googleModelArmor": {
						"templateId": "my-template",
						"projectId": "my-project",
						"location": "us-central1",
						"policies": {
							"backendAuth": {
								"gcp": {}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		assert_eq!(prompt_guard.request.len(), 1);

		match &prompt_guard.request[0].kind {
			RequestGuardKind::GoogleModelArmor(gma) => {
				assert_eq!(gma.template_id.as_str(), "my-template");
				assert_eq!(gma.project_id.as_str(), "my-project");
				assert_eq!(gma.location.as_ref().unwrap().as_str(), "us-central1");
				assert!(!gma.policies.is_empty());
			},
			_ => panic!("Expected GoogleModelArmor guard kind"),
		}
	}

	#[test]
	fn test_google_model_armor_config_default_location() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"googleModelArmor": {
						"templateId": "my-template",
						"projectId": "my-project",
						"policies": {
							"backendAuth": {
								"gcp": {}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();

		match &prompt_guard.request[0].kind {
			RequestGuardKind::GoogleModelArmor(gma) => {
				// Location should be None when not specified (default applied at runtime)
				assert!(gma.location.is_none());
			},
			_ => panic!("Expected GoogleModelArmor guard kind"),
		}
	}

	#[test]
	fn test_response_guard_bedrock_guardrails() {
		let json = json!({
			"promptGuard": {
				"response": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "response-guardrail",
						"guardrailVersion": "2",
						"region": "eu-west-1",
						"policies": {
							"backendAuth": {
								"aws": {
									"accessKeyId": "AKIAIOSFODNN7EXAMPLE",
									"secretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
								}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		assert_eq!(prompt_guard.response.len(), 1);
		assert!(prompt_guard.streaming.is_disabled());

		match &prompt_guard.response[0].kind {
			ResponseGuardKind::BedrockGuardrails(bg) => {
				assert_eq!(bg.guardrail_identifier.as_str(), "response-guardrail");
				assert_eq!(bg.guardrail_version.as_str(), "2");
				assert_eq!(bg.region.as_str(), "eu-west-1");
			},
			_ => panic!("Expected BedrockGuardrails response guard kind"),
		}
	}

	#[test]
	fn test_streaming_response_guards_are_opt_in() {
		let json = json!({
			"promptGuard": {
				"response": [{
					"regex": {
						"action": "reject",
						"rules": [{
							"pattern": "secret"
						}]
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();

		assert!(
			policy
				.prompt_guard
				.as_ref()
				.unwrap()
				.streaming
				.is_disabled()
		);
		assert!(!policy.has_streaming_response_guards());
	}

	#[test]
	fn test_streaming_response_guards_enable_with_streaming_true() {
		let json = json!({
			"promptGuard": {
				"streaming": "Enabled",
				"response": [{
					"regex": {
						"action": "reject",
						"rules": [{
							"pattern": "secret"
						}]
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();

		assert!(policy.prompt_guard.as_ref().unwrap().streaming.is_enabled());
		assert!(policy.has_streaming_response_guards());
	}

	#[test]
	fn test_response_guard_google_model_armor() {
		let json = json!({
			"promptGuard": {
				"response": [{
					"googleModelArmor": {
						"templateId": "response-template",
						"projectId": "my-project",
						"policies": {
							"backendAuth": {
								"gcp": {}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		assert_eq!(prompt_guard.response.len(), 1);

		match &prompt_guard.response[0].kind {
			ResponseGuardKind::GoogleModelArmor(gma) => {
				assert_eq!(gma.template_id.as_str(), "response-template");
				assert_eq!(gma.project_id.as_str(), "my-project");
			},
			_ => panic!("Expected GoogleModelArmor response guard kind"),
		}
	}

	#[test]
	fn test_bedrock_guardrails_without_policies() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "my-guardrail-id",
						"guardrailVersion": "DRAFT",
						"region": "us-west-2"
					}
				}],
				"response": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "my-guardrail-id",
						"guardrailVersion": "DRAFT",
						"region": "us-west-2"
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		assert_eq!(prompt_guard.request.len(), 1);
		assert_eq!(prompt_guard.response.len(), 1);

		match &prompt_guard.request[0].kind {
			RequestGuardKind::BedrockGuardrails(bg) => {
				assert!(bg.policies.is_empty());
			},
			_ => panic!("Expected BedrockGuardrails guard kind"),
		}
	}

	#[test]
	fn test_google_model_armor_without_policies() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"googleModelArmor": {
						"templateId": "my-template",
						"projectId": "my-project"
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();

		match &prompt_guard.request[0].kind {
			RequestGuardKind::GoogleModelArmor(gma) => {
				assert!(gma.policies.is_empty());
			},
			_ => panic!("Expected GoogleModelArmor guard kind"),
		}
	}

	#[test]
	fn test_mixed_guardrails_request_and_response() {
		let json = json!({
			"promptGuard": {
				"request": [
					{
						"googleModelArmor": {
							"templateId": "request-template",
							"projectId": "my-project",
							"policies": {
								"backendAuth": {
									"gcp": {}
								}
							}
						}
					}
				],
				"response": [
					{
						"bedrockGuardrails": {
							"guardrailIdentifier": "response-guardrail",
							"guardrailVersion": "1",
							"region": "us-west-2",
							"policies": {
								"backendAuth": {
									"aws": {
										"accessKeyId": "AKIAIOSFODNN7EXAMPLE",
										"secretAccessKey": "secret"
									}
								}
							}
						}
					}
				]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();

		assert_eq!(prompt_guard.request.len(), 1);
		assert_eq!(prompt_guard.response.len(), 1);

		assert!(matches!(
			&prompt_guard.request[0].kind,
			RequestGuardKind::GoogleModelArmor(_)
		));
		assert!(matches!(
			&prompt_guard.response[0].kind,
			ResponseGuardKind::BedrockGuardrails(_)
		));
	}

	#[test]
	fn test_bedrock_action_defaults_to_reject() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "gr",
						"guardrailVersion": "1",
						"region": "us-west-2"
					}
				}]
			}
		});
		let policy: Policy = serde_json::from_value(json).unwrap();
		match &policy.prompt_guard.unwrap().request[0].kind {
			RequestGuardKind::BedrockGuardrails(bg) => {
				assert_eq!(bg.action, RejectAuditAction::Reject);
			},
			_ => panic!("Expected BedrockGuardrails guard kind"),
		}
	}

	#[test]
	fn test_bedrock_action_audit_deserializes() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"bedrockGuardrails": {
						"guardrailIdentifier": "gr",
						"guardrailVersion": "1",
						"region": "us-west-2",
						"action": "audit"
					}
				}]
			}
		});
		let policy: Policy = serde_json::from_value(json).unwrap();
		match &policy.prompt_guard.unwrap().request[0].kind {
			RequestGuardKind::BedrockGuardrails(bg) => {
				assert_eq!(bg.action, RejectAuditAction::Audit);
			},
			_ => panic!("Expected BedrockGuardrails guard kind"),
		}
	}

	#[test]
	fn test_reject_only_kinds_accept_audit_action() {
		let json = json!({
			"promptGuard": {
				"request": [
					{ "openAIModeration": { "action": "audit" } },
					{ "googleModelArmor": { "templateId": "t", "projectId": "p", "action": "audit" } }
				]
			}
		});
		let policy: Policy = serde_json::from_value(json).unwrap();
		let request = &policy.prompt_guard.unwrap().request;
		match &request[0].kind {
			RequestGuardKind::OpenAIModeration(m) => {
				assert_eq!(m.action, RejectAuditAction::Audit);
			},
			_ => panic!("Expected OpenAIModeration guard kind"),
		}
		match &request[1].kind {
			RequestGuardKind::GoogleModelArmor(gma) => {
				assert_eq!(gma.action, RejectAuditAction::Audit);
			},
			_ => panic!("Expected GoogleModelArmor guard kind"),
		}
	}

	#[test]
	fn test_reject_only_kind_rejects_mask_action() {
		let json = json!({
			"promptGuard": {
				"request": [{ "openAIModeration": { "action": "mask" } }]
			}
		});
		assert!(
			serde_json::from_value::<Policy>(json).is_err(),
			"openAIModeration must reject action=mask"
		);
	}

	#[test]
	fn test_regex_action_audit_deserializes() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"regex": { "action": "audit", "rules": [{ "pattern": "secret" }] }
				}]
			}
		});
		let policy: Policy = serde_json::from_value(json).unwrap();
		match &policy.prompt_guard.unwrap().request[0].kind {
			RequestGuardKind::Regex(rr) => {
				assert!(matches!(rr.action, Action::Audit));
			},
			_ => panic!("Expected Regex guard kind"),
		}
	}

	#[test]
	fn test_guardrail_with_custom_rejection() {
		let json = json!({
			"promptGuard": {
				"request": [{
					"rejection": {
						"body": "Content blocked by security policy",
						"status": 451
					},
					"bedrockGuardrails": {
						"guardrailIdentifier": "strict-guardrail",
						"guardrailVersion": "1",
						"region": "us-east-1",
						"policies": {
							"backendAuth": {
								"aws": {
									"accessKeyId": "AKIAIOSFODNN7EXAMPLE",
									"secretAccessKey": "secret"
								}
							}
						}
					}
				}]
			}
		});

		let policy: Policy = serde_json::from_value(json).unwrap();
		let prompt_guard = policy.prompt_guard.unwrap();
		let guard = &prompt_guard.request[0];

		assert_eq!(guard.rejection.status.as_u16(), 451);
		assert_eq!(
			guard.rejection.body.as_ref(),
			b"Content blocked by security policy"
		);
	}
}

#[test]
fn test_bedrock_guardrails_user_credentials_take_precedence() {
	use secrecy::SecretString;

	use crate::http::auth::{AwsAuth, BackendAuth, BackendAuthKind};
	use crate::store::BindStore;
	use crate::types::agent::BackendTrafficPolicy;

	let guardrails = BedrockGuardrails {
		failure_mode: FailureMode::FailClosed,
		guardrail_identifier: strng::new("test-guardrail"),
		guardrail_version: strng::new("1"),
		region: strng::new("us-east-1"),
		action: RejectAuditAction::Reject,
		policies: crate::types::agent::RetryableBackendPolicies::from(vec![
			BackendTrafficPolicy::backend_auth(BackendAuthKind::Aws(AwsAuth::ExplicitConfig {
				access_key_id: SecretString::new("AKIAIOSFODNN7EXAMPLE".into()),
				secret_access_key: SecretString::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
				region: Some("us-east-1".to_string()),
				session_token: None,
				service_name: None,
			})),
		]),
	};

	let pols = guardrails.build_request_policies();

	// Resolve through the real policy resolution code (same path as call_with_explicit_policies)
	let store = BindStore::default();
	let resolved = store.inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Aws(AwsAuth::ExplicitConfig { .. })),
				..
			})
		),
		"Expected user-provided explicit AWS credentials to take precedence over \
		 the implicit fallback, but got: {:?}",
		resolved.backend_auth
	);
}

#[test]
fn test_bedrock_guardrails_api_key_auth_takes_precedence() {
	use secrecy::SecretString;

	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;
	use crate::types::agent::BackendTrafficPolicy;

	let guardrails = BedrockGuardrails {
		failure_mode: FailureMode::FailClosed,
		guardrail_identifier: strng::new("test-guardrail"),
		guardrail_version: strng::new("1"),
		region: strng::new("us-east-1"),
		action: RejectAuditAction::Reject,
		policies: crate::types::agent::RetryableBackendPolicies::from(vec![
			BackendTrafficPolicy::backend_auth(BackendAuthKind::Key {
				value: SecretString::new("bedrock-api-key".into()).into(),
				location: None,
			}),
		]),
	};

	let pols = guardrails.build_request_policies();

	let store = BindStore::default();
	let resolved = store.inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Key {
					value: _,
					location: _
				}),
				..
			})
		),
		"Expected Bedrock API key auth to take precedence over \
		 the implicit AWS fallback, but got: {:?}",
		resolved.backend_auth
	);
}

#[test]
fn test_bedrock_guardrails_implicit_auth_used_when_no_user_credentials() {
	use crate::http::auth::{AwsAuth, BackendAuth, BackendAuthKind};
	use crate::store::BindStore;

	let guardrails = BedrockGuardrails {
		failure_mode: FailureMode::FailClosed,
		guardrail_identifier: strng::new("test-guardrail"),
		guardrail_version: strng::new("1"),
		region: strng::new("us-west-2"),
		action: RejectAuditAction::Reject,
		policies: Default::default(),
	};

	let pols = guardrails.build_request_policies();

	let store = BindStore::default();
	let resolved = store.inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Aws(AwsAuth::Implicit {
					service_name: None,
					assume_role: None,
					..
				})),
				..
			})
		),
		"Expected implicit AWS auth when no user credentials are provided, but got: {:?}",
		resolved.backend_auth
	);
}

#[test]
fn test_google_model_armor_user_credentials_take_precedence() {
	use secrecy::SecretString;

	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;
	use crate::types::agent::BackendTrafficPolicy;

	let model_armor = GoogleModelArmor {
		failure_mode: FailureMode::FailClosed,
		template_id: strng::new("test-template"),
		project_id: strng::new("test-project"),
		location: Some(strng::new("us-central1")),
		action: RejectAuditAction::Reject,
		policies: crate::types::agent::RetryableBackendPolicies::from(vec![
			BackendTrafficPolicy::backend_auth(BackendAuthKind::Key {
				value: SecretString::new("user-provided-api-key".into()).into(),
				location: None,
			}),
		]),
	};

	let pols = model_armor.build_request_policies();

	let store = BindStore::default();
	let resolved = store.inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Key {
					value: _,
					location: _
				}),
				..
			})
		),
		"Expected user-provided Key auth to take precedence over \
		 the implicit GCP fallback, but got: {:?}",
		resolved.backend_auth
	);
}

#[test]
fn test_google_model_armor_implicit_auth_used_when_no_user_credentials() {
	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;

	let model_armor = GoogleModelArmor {
		failure_mode: FailureMode::FailClosed,
		template_id: strng::new("test-template"),
		project_id: strng::new("test-project"),
		location: None,
		action: RejectAuditAction::Reject,
		policies: Default::default(),
	};

	let pols = model_armor.build_request_policies();

	let store = BindStore::default();
	let resolved = store.inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Gcp(_)),
				..
			})
		),
		"Expected implicit GCP auth when no user credentials are provided, but got: {:?}",
		resolved.backend_auth
	);
}

#[cfg(test)]
fn azure_content_safety_with_policies(
	policies: Vec<crate::types::agent::BackendTrafficPolicy>,
) -> AzureContentSafety {
	AzureContentSafety {
		failure_mode: FailureMode::FailClosed,
		endpoint: strng::new("test.cognitiveservices.azure.com"),
		action: RejectAuditAction::Reject,
		policies: policies.into(),
		cached_azure_auth: Default::default(),
		analyze_text: Some(AnalyzeTextConfig {
			severity_threshold: None,
			category_thresholds: None,
			api_version: None,
			blocklist_names: None,
			halt_on_blocklist_hit: None,
		}),
		detect_jailbreak: None,
	}
}

#[test]
fn test_azure_content_safety_user_credentials_take_precedence() {
	use secrecy::SecretString;

	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;
	use crate::types::agent::BackendTrafficPolicy;

	let acs = azure_content_safety_with_policies(vec![BackendTrafficPolicy::backend_auth(
		BackendAuthKind::Key {
			value: SecretString::new("user-provided-api-key".into()).into(),
			location: None,
		},
	)]);

	let pols = azure_content_safety::build_policies(&acs);
	let resolved = BindStore::default().inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Key { .. }),
				..
			})
		),
		"Expected user-provided Key auth to take precedence over \
		 the implicit Azure fallback, but got: {:?}",
		resolved.backend_auth
	);
}

#[cfg(test)]
fn resolved_azure_content_safety_key_location(
	location: Option<crate::http::auth::AuthorizationLocation>,
) -> Option<crate::http::auth::AuthorizationLocation> {
	use secrecy::SecretString;

	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;
	use crate::types::agent::BackendTrafficPolicy;

	let acs = azure_content_safety_with_policies(vec![BackendTrafficPolicy::backend_auth(
		BackendAuthKind::Key {
			value: SecretString::new("resource-key".into()).into(),
			location,
		},
	)]);
	let resolved = BindStore::default()
		.inline_backend_policies(azure_content_safety::build_policies(&acs).policies());
	match resolved.backend_auth {
		Some(BackendAuth {
			kind: Some(BackendAuthKind::Key { location, .. }),
			..
		}) => location,
		other => panic!("expected key auth, got: {other:?}"),
	}
}

#[test]
fn test_azure_content_safety_key_defaults_to_subscription_key_header() {
	use crate::http::auth::AuthorizationLocation;

	let location = resolved_azure_content_safety_key_location(None);
	assert!(
		matches!(
			&location,
			Some(AuthorizationLocation::Header { name, prefix: None })
				if name.as_str() == "ocp-apim-subscription-key"
		),
		"expected Ocp-Apim-Subscription-Key header, got: {location:?}"
	);
}

#[test]
fn test_azure_content_safety_explicit_key_location_is_kept() {
	use crate::http::auth::AuthorizationLocation;

	let location =
		resolved_azure_content_safety_key_location(Some(AuthorizationLocation::bearer_header()));
	assert!(
		matches!(
			&location,
			Some(AuthorizationLocation::Header { name, prefix: Some(prefix) })
				if *name == ::http::header::AUTHORIZATION && prefix.as_str() == "Bearer "
		),
		"expected explicit location to be kept, got: {location:?}"
	);
}

#[test]
fn test_azure_content_safety_implicit_auth_used_when_no_user_credentials() {
	use crate::http::auth::{BackendAuth, BackendAuthKind};
	use crate::store::BindStore;

	let acs = azure_content_safety_with_policies(vec![]);

	let pols = azure_content_safety::build_policies(&acs);
	let resolved = BindStore::default().inline_backend_policies(pols.policies());

	assert!(
		matches!(
			resolved.backend_auth,
			Some(BackendAuth {
				kind: Some(BackendAuthKind::Azure(_)),
				..
			})
		),
		"Expected implicit Azure auth when no user credentials are provided, but got: {:?}",
		resolved.backend_auth
	);
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum ChatFmt {
	Anthropic,
	Completions,
	Responses,
	Gemini,
}

#[cfg(test)]
enum Expect {
	Masked(serde_json::Value),
	Rejected,
	Unchanged,
}

#[cfg(test)]
fn email_and_ssn() -> Vec<RegexRule> {
	vec![
		RegexRule::Builtin {
			builtin: Builtin::Email,
		},
		RegexRule::Builtin {
			builtin: Builtin::Ssn,
		},
	]
}

#[cfg(test)]
fn ssn_only() -> Vec<RegexRule> {
	vec![RegexRule::Builtin {
		builtin: Builtin::Ssn,
	}]
}

/// No tool content: only the system prompt and regular messages.
#[cfg(test)]
fn message_scopes() -> Vec<ContentScope> {
	vec![ContentScope::SystemPrompt, ContentScope::Messages]
}

/// Opted in to also scanning tool call inputs and results.
#[cfg(test)]
fn all_scopes() -> Vec<ContentScope> {
	vec![
		ContentScope::SystemPrompt,
		ContentScope::Messages,
		ContentScope::ToolOutput,
		ContentScope::ToolInput,
	]
}

#[tokio::test]
async fn regex_reject_records_guardrail_info() {
	let mut req: crate::llm::types::completions::Request =
		serde_json::from_value(serde_json::json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": "my ssn is 123-45-6789"}]
		}))
		.unwrap();
	let guard = RequestGuard {
		rejection: Default::default(),
		scope: default_content_scope(),
		kind: RequestGuardKind::Regex(RegexRules {
			action: Action::Reject,
			rules: ssn_only().into(),
		}),
	};
	let client = crate::test_helpers::policy_client();
	let log = GuardrailLog::default();
	let (_, rejection) = Policy::apply_single_request_guard(
		&guard,
		&mut req,
		&::http::HeaderMap::new(),
		&client,
		None,
		None,
		Some(&log),
	)
	.await
	.unwrap();
	assert!(rejection.is_some());
	let entry = &log.take().unwrap()[0];
	assert_eq!(entry.phase, "request");
	assert_eq!(entry.guard, "regex");
	assert_eq!(entry.action, GuardrailAction::Reject);
}

#[test]
fn regex_evaluation_does_not_mutate_until_enforced() {
	let mut req: crate::llm::types::completions::Request =
		serde_json::from_value(serde_json::json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": "my ssn is 123-45-6789"}]
		}))
		.unwrap();
	let before = serde_json::to_value(&req).unwrap();
	let rules = RegexRules {
		action: Action::Mask,
		rules: ssn_only().into(),
	};

	let rejection = RequestRejection::default();
	let result =
		Policy::evaluate_regex_request(&mut req, &rules, &rejection, &default_content_scope());
	assert!(matches!(&result, GuardrailOutcome::Masked(_)));
	assert_eq!(serde_json::to_value(&req).unwrap(), before);

	let (action, rejection) = Policy::apply_request_guard_outcome(result, &mut req).unwrap();
	assert_eq!(action, GuardrailAction::Mask);
	assert!(rejection.is_none());
	assert_ne!(serde_json::to_value(&req).unwrap(), before);
}

#[cfg(test)]
fn run_apply_regex(
	fmt: ChatFmt,
	action: Action,
	rules: Vec<RegexRule>,
	input: serde_json::Value,
) -> (GuardrailAction, serde_json::Value) {
	run_apply_regex_scoped(fmt, action, rules, default_content_scope(), input)
}

/// Same as `run_apply_regex`, but with an explicit guard scope.
#[cfg(test)]
fn run_apply_regex_scoped(
	fmt: ChatFmt,
	action: Action,
	rules: Vec<RegexRule>,
	scope: Vec<ContentScope>,
	input: serde_json::Value,
) -> (GuardrailAction, serde_json::Value) {
	let rules = RegexRules {
		action,
		rules: rules.into(),
	};
	let rejection = RequestRejection::default();
	match fmt {
		ChatFmt::Anthropic => {
			let mut req: crate::llm::types::messages::Request = serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex(&mut req, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&req).unwrap())
		},
		ChatFmt::Completions => {
			let mut req: crate::llm::types::completions::Request = serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex(&mut req, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&req).unwrap())
		},
		ChatFmt::Responses => {
			let mut req: crate::llm::types::responses::Request = serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex(&mut req, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&req).unwrap())
		},
		ChatFmt::Gemini => {
			let mut req: crate::llm::types::generate_content::RequestWithContext =
				serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex(&mut req, &rules, &rejection, &scope).unwrap();
			(action, req.to_value().unwrap())
		},
	}
}

/// Same as `run_apply_regex`, but for `Policy::apply_regex_response`.
#[cfg(test)]
fn run_apply_regex_response(
	fmt: ChatFmt,
	action: Action,
	rules: Vec<RegexRule>,
	scope: Vec<ContentScope>,
	input: serde_json::Value,
) -> (GuardrailAction, serde_json::Value) {
	let rules = RegexRules {
		action,
		rules: rules.into(),
	};
	let rejection = RequestRejection::default();
	match fmt {
		ChatFmt::Anthropic => {
			let mut resp: crate::llm::types::messages::Response = serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex_response(&mut resp, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&resp).unwrap())
		},
		ChatFmt::Completions => {
			let mut resp: crate::llm::types::completions::Response =
				serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex_response(&mut resp, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&resp).unwrap())
		},
		ChatFmt::Responses => {
			let mut resp: crate::llm::types::responses::Response = serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex_response(&mut resp, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&resp).unwrap())
		},
		ChatFmt::Gemini => {
			let mut resp: crate::llm::types::generate_content::Response =
				serde_json::from_value(input).unwrap();
			let action = Policy::apply_regex_response(&mut resp, &rules, &rejection, &scope).unwrap();
			(action, serde_json::to_value(&resp.0).unwrap())
		},
	}
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic_mask_tool_output_untouched(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"system": "You are a helpful assistant. Contact admin@example.com for help.",
		"messages": [
			{"role": "user", "content": "list pods"},
			{"role": "assistant", "content": [
				{"type": "text", "text": "Calling the tool."},
				{"type": "tool_use", "id": "toolu_01", "name": "k8s_get_resources", "input": {"ns": "kagent"}}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_01", "content": "pod-a Running, owner ssn 123-45-6789"}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_02", "content": [
					{"type": "text", "text": "reach ops@example.com"},
					{"type": "image", "source": {"type": "base64", "data": "aGk="}}
				]}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"system": "You are a helpful assistant. Contact <EMAIL_ADDRESS> for help.",
		"messages": [
			{"role": "user", "content": "list pods"},
			{"role": "assistant", "content": [
				{"type": "text", "text": "Calling the tool."},
				{"type": "tool_use", "id": "toolu_01", "name": "k8s_get_resources", "input": {"ns": "kagent"}}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_01", "content": "pod-a Running, owner ssn 123-45-6789"}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_02", "content": [
					{"type": "text", "text": "reach ops@example.com"},
					{"type": "image", "source": {"type": "base64", "data": "aGk="}}
				]}
			]}
		]
	}))
)]
// A user attaches an HR document and RAG search results; both are message content and
// must be guarded under the default scope.
#[case::anthropic_mask_document_and_search_result(
	ChatFmt::Anthropic,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "summarize the attached"},
				{"type": "document", "title": "roster.txt", "context": "uploaded for ssn 123-45-6789",
					"source": {"type": "text", "media_type": "text/plain", "data": "employee ssn 123-45-6789"}},
				{"type": "search_result", "source": "kb://hr", "title": "HR record", "content": [
					{"type": "text", "text": "ssn 123-45-6789 on file"}
				]}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "summarize the attached"},
				{"type": "document", "title": "roster.txt", "context": "uploaded for ssn <SSN>",
					"source": {"type": "text", "media_type": "text/plain", "data": "employee ssn <SSN>"}},
				{"type": "search_result", "source": "kb://hr", "title": "HR record", "content": [
					{"type": "text", "text": "ssn <SSN> on file"}
				]}
			]}
		]
	}))
)]
#[case::anthropic_reject_matches_regular_message(
	ChatFmt::Anthropic,
	Action::Reject,
	ssn_only(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": "my ssn is 123-45-6789"}
		]
	}),
	Expect::Rejected
)]
#[case::anthropic_reject_does_not_reach_tool_output(
	ChatFmt::Anthropic,
	Action::Reject,
	ssn_only(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_01", "content": [
					{"type": "text", "text": "owner ssn 123-45-6789"}
				]}
			]}
		]
	}),
	Expect::Unchanged
)]
#[case::completions_mask_tool_output_untouched(
	ChatFmt::Completions,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": "email admin@example.com about the pods"},
			{"role": "assistant", "content": null, "tool_calls": [
				{"id": "call_01", "type": "function", "function": {"name": "list_pods", "arguments": "{}"}}
			]},
			{"role": "tool", "tool_call_id": "call_01", "content": "pod-a Running"},
			{"role": "tool", "tool_call_id": "call_02", "content": [
				{"type": "text", "text": "owner ssn 123-45-6789"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": "email <EMAIL_ADDRESS> about the pods"},
			{"role": "assistant", "tool_calls": [
				{"id": "call_01", "type": "function", "function": {"name": "list_pods", "arguments": "{}"}}
			]},
			{"role": "tool", "tool_call_id": "call_01", "content": "pod-a Running"},
			{"role": "tool", "tool_call_id": "call_02", "content": [
				{"type": "text", "text": "owner ssn 123-45-6789"}
			]}
		]
	}))
)]
#[case::completions_reject_does_not_reach_tool_output(
	ChatFmt::Completions,
	Action::Reject,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "tool", "tool_call_id": "call_01", "content": "owner ssn 123-45-6789"}
		]
	}),
	Expect::Unchanged
)]
#[case::completions_mask_predicted_output(
	ChatFmt::Completions,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4.1-mini",
		"messages": [
			{"role": "user", "content": "Rename ssn to id.\nssn = \"123-45-6789\""}
		],
		"prediction": {"type": "content", "content": "ssn = \"123-45-6789\""}
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4.1-mini",
		"messages": [
			{"role": "user", "content": "Rename ssn to id.\nssn = \"<SSN>\""}
		],
		"prediction": {"type": "content", "content": "ssn = \"<SSN>\""}
	}))
)]
#[case::responses_mask_tool_output_untouched(
	ChatFmt::Responses,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"role": "user", "content": [
				{"type": "input_text", "text": "email admin@example.com about the pods"}
			]},
			{"type": "function_call", "call_id": "call_01", "name": "list_pods", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_01", "output": "pod-a Running, owner ssn 123-45-6789"},
			{"type": "function_call_output", "call_id": "call_02", "output": [
				{"type": "output_text", "text": "billing contact admin@example.com"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"role": "user", "content": [
				{"type": "input_text", "text": "email <EMAIL_ADDRESS> about the pods"}
			]},
			{"type": "function_call", "call_id": "call_01", "name": "list_pods", "arguments": "{}"},
			{"type": "function_call_output", "call_id": "call_01", "output": "pod-a Running, owner ssn 123-45-6789"},
			{"type": "function_call_output", "call_id": "call_02", "output": [
				{"type": "output_text", "text": "billing contact admin@example.com"}
			]}
		]
	}))
)]
#[case::responses_reject_does_not_reach_tool_output(
	ChatFmt::Responses,
	Action::Reject,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "function_call_output", "call_id": "call_01", "output": "owner ssn 123-45-6789"}
		]
	}),
	Expect::Unchanged
)]
// Gemini tool traffic: function args, a function response, and a code-execution round trip
// all stay untouched without the tool scopes; system and visible text are still guarded.
#[case::gemini_mask_tool_output_untouched(
	ChatFmt::Gemini,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"systemInstruction": {"parts": [
			{"text": "You are a helpful assistant. Contact admin@example.com for help."}
		]},
		"contents": [
			{"role": "user", "parts": [{"text": "list pods"}]},
			{"role": "model", "parts": [
				{"text": "Calling the tool."},
				{"functionCall": {"name": "k8s_get_resources", "args": {"ns": "kagent"}}}
			]},
			{"role": "user", "parts": [
				{"functionResponse": {"name": "k8s_get_resources",
					"response": {"output": "pod-a Running, owner ssn 123-45-6789"}}}
			]},
			{"role": "model", "parts": [
				{"executableCode": {"language": "PYTHON", "code": "lookup('owner ssn 123-45-6789')"}},
				{"codeExecutionResult": {"outcome": "OUTCOME_OK", "output": "owner ssn 123-45-6789"}}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"systemInstruction": {"parts": [
			{"text": "You are a helpful assistant. Contact <EMAIL_ADDRESS> for help."}
		]},
		"contents": [
			{"role": "user", "parts": [{"text": "list pods"}]},
			{"role": "model", "parts": [
				{"text": "Calling the tool."},
				{"functionCall": {"name": "k8s_get_resources", "args": {"ns": "kagent"}}}
			]},
			{"role": "user", "parts": [
				{"functionResponse": {"name": "k8s_get_resources",
					"response": {"output": "pod-a Running, owner ssn 123-45-6789"}}}
			]},
			{"role": "model", "parts": [
				{"executableCode": {"language": "PYTHON", "code": "lookup('owner ssn 123-45-6789')"}},
				{"codeExecutionResult": {"outcome": "OUTCOME_OK", "output": "owner ssn 123-45-6789"}}
			]}
		]
	}))
)]
fn test_apply_regex_preserves_tool_structure(
	#[case] fmt: ChatFmt,
	#[case] action: Action,
	#[case] rules: Vec<RegexRule>,
	#[case] input: serde_json::Value,
	#[case] expected: Expect,
) {
	let (action, actual) = run_apply_regex_scoped(fmt, action, rules, message_scopes(), input);
	match expected {
		Expect::Masked(expected) => {
			assert_eq!(action, GuardrailAction::Mask);
			assert_eq!(actual, expected);
		},
		Expect::Rejected => assert_eq!(action, GuardrailAction::Reject),
		Expect::Unchanged => assert_eq!(action, GuardrailAction::Allow),
	}
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic_mask_tool_output(
	ChatFmt::Anthropic,
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_01", "content": "owner ssn 123-45-6789"}
			]}
		]
	}),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_01", "content": "owner ssn <SSN>"}
			]}
		]
	})
)]
// Replayed server-tool results: bash stdout, a fetched web page, an edit diff, and a
// search result nested in a tool_result — all guardable tool output.
#[case::anthropic_mask_server_tool_results(
	ChatFmt::Anthropic,
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "bash_code_execution_tool_result", "tool_use_id": "srvtoolu_01", "content": {
					"type": "bash_code_execution_result", "stdout": "owner ssn 123-45-6789", "stderr": "", "return_code": 0}},
				{"type": "web_fetch_tool_result", "tool_use_id": "srvtoolu_02", "content": {
					"type": "web_fetch_result", "url": "https://example.com/hr", "content": {
						"type": "document", "title": "HR roster",
						"source": {"type": "text", "media_type": "text/plain", "data": "HR page: ssn 123-45-6789"}}}},
				{"type": "text_editor_code_execution_tool_result", "tool_use_id": "srvtoolu_03", "content": {
					"type": "text_editor_code_execution_str_replace_result",
					"lines": ["- ssn 123-45-6789"], "old_start": 1, "old_lines": 1, "new_start": 1, "new_lines": 1}}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_04", "content": [
					{"type": "search_result", "source": "kb://hr-42", "title": "HR record", "content": [
						{"type": "text", "text": "owner ssn 123-45-6789"}
					]}
				]}
			]}
		]
	}),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "bash_code_execution_tool_result", "tool_use_id": "srvtoolu_01", "content": {
					"type": "bash_code_execution_result", "stdout": "owner ssn <SSN>", "stderr": "", "return_code": 0}},
				{"type": "web_fetch_tool_result", "tool_use_id": "srvtoolu_02", "content": {
					"type": "web_fetch_result", "url": "https://example.com/hr", "content": {
						"type": "document", "title": "HR roster",
						"source": {"type": "text", "media_type": "text/plain", "data": "HR page: ssn <SSN>"}}}},
				{"type": "text_editor_code_execution_tool_result", "tool_use_id": "srvtoolu_03", "content": {
					"type": "text_editor_code_execution_str_replace_result",
					"lines": ["- ssn <SSN>"], "old_start": 1, "old_lines": 1, "new_start": 1, "new_lines": 1}}
			]},
			{"role": "user", "content": [
				{"type": "tool_result", "tool_use_id": "toolu_04", "content": [
					{"type": "search_result", "source": "kb://hr-42", "title": "HR record", "content": [
						{"type": "text", "text": "owner ssn <SSN>"}
					]}
				]}
			]}
		]
	})
)]
#[case::completions_mask_tool_output(
	ChatFmt::Completions,
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "tool", "tool_call_id": "call_01", "content": "owner ssn 123-45-6789"}
		]
	}),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "tool", "tool_call_id": "call_01", "content": "owner ssn <SSN>"}
		]
	})
)]
#[case::responses_mask_tool_output(
	ChatFmt::Responses,
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "function_call_output", "call_id": "call_01", "output": "owner ssn 123-45-6789"}
		]
	}),
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "function_call_output", "call_id": "call_01", "output": "owner ssn <SSN>"}
		]
	})
)]
// Replayed server-tool items: an MCP server's response and retrieved file-search content
// are both guardable tool output.
#[case::responses_mask_server_tool_results(
	ChatFmt::Responses,
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "mcp_call", "id": "mcp_01", "server_label": "hr", "name": "lookup",
				"arguments": "{\"employee\":\"a\"}", "output": "owner ssn 123-45-6789"},
			{"type": "file_search_call", "id": "fs_01", "queries": ["owner record"], "results": [
				{"file_id": "file_01", "filename": "hr.txt", "text": "ssn 123-45-6789 on file", "score": 0.9}
			]}
		]
	}),
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "mcp_call", "id": "mcp_01", "server_label": "hr", "name": "lookup",
				"arguments": "{\"employee\":\"a\"}", "output": "owner ssn <SSN>"},
			{"type": "file_search_call", "id": "fs_01", "queries": ["owner record"], "results": [
				{"file_id": "file_01", "filename": "hr.txt", "text": "ssn <SSN> on file", "score": 0.9}
			]}
		]
	})
)]
// A function response and replayed code-execution output are both guardable tool output.
#[case::gemini_mask_tool_output(
	ChatFmt::Gemini,
	serde_json::json!({
		"contents": [
			{"role": "user", "parts": [
				{"functionResponse": {"name": "lookup",
					"response": {"output": "owner ssn 123-45-6789"}}},
				{"codeExecutionResult": {"outcome": "OUTCOME_OK", "output": "ssn 123-45-6789 in row 1"}}
			]}
		]
	}),
	serde_json::json!({
		"contents": [
			{"role": "user", "parts": [
				{"functionResponse": {"name": "lookup",
					"response": {"output": "owner ssn <SSN>"}}},
				{"codeExecutionResult": {"outcome": "OUTCOME_OK", "output": "ssn <SSN> in row 1"}}
			]}
		]
	})
)]
fn test_apply_regex_tool_output_scope_enabled(
	#[case] fmt: ChatFmt,
	#[case] input: serde_json::Value,
	#[case] expected: serde_json::Value,
) {
	let (action, actual) = run_apply_regex_scoped(fmt, Action::Mask, ssn_only(), all_scopes(), input);
	assert_eq!(action, GuardrailAction::Mask);
	assert_eq!(actual, expected);
}

#[cfg(test)]
fn anthropic_tool_input_request() -> serde_json::Value {
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "text", "text": "Saving the note."},
				{"type": "tool_use", "id": "toolu_01", "name": "save_note", "input": {
					"note": "owner ssn 123-45-6789",
					"tags": ["ssn 123-45-6789"],
					"priority": 1
				}}
			]}
		]
	})
}

#[cfg(test)]
fn completions_tool_input_request() -> serde_json::Value {
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "assistant", "content": null, "tool_calls": [
				{"id": "call_01", "type": "function", "function": {
					"name": "save_note", "arguments": "{\"note\":\"owner ssn 123-45-6789\"}"
				}}
			]}
		]
	})
}

#[cfg(test)]
fn responses_tool_input_request() -> serde_json::Value {
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "function_call", "call_id": "call_01", "name": "save_note",
				"arguments": "{\"note\":\"owner ssn 123-45-6789\"}"}
		]
	})
}

#[cfg(test)]
fn gemini_tool_input_request() -> serde_json::Value {
	serde_json::json!({
		"contents": [
			{"role": "model", "parts": [
				{"text": "Saving the note."},
				{"functionCall": {"name": "save_note", "args": {
					"note": "owner ssn 123-45-6789",
					"tags": ["ssn 123-45-6789"],
					"priority": 1
				}}},
				{"executableCode": {"language": "PYTHON", "code": "save('owner ssn 123-45-6789')"}}
			]}
		]
	})
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic_masked_when_enabled(
	ChatFmt::Anthropic,
	all_scopes(),
	anthropic_tool_input_request(),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "text", "text": "Saving the note."},
				{"type": "tool_use", "id": "toolu_01", "name": "save_note", "input": {
					"note": "owner ssn <SSN>",
					"tags": ["ssn <SSN>"],
					"priority": 1
				}}
			]}
		]
	}))
)]
#[case::anthropic_untouched_by_default(
	ChatFmt::Anthropic,
	default_content_scope(),
	anthropic_tool_input_request(),
	Expect::Unchanged
)]
#[case::completions_masked_when_enabled(
	ChatFmt::Completions,
	all_scopes(),
	completions_tool_input_request(),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "assistant", "tool_calls": [
				{"id": "call_01", "type": "function", "function": {
					"name": "save_note", "arguments": "{\"note\":\"owner ssn <SSN>\"}"
				}}
			]}
		]
	}))
)]
#[case::completions_untouched_by_default(
	ChatFmt::Completions,
	default_content_scope(),
	completions_tool_input_request(),
	Expect::Unchanged
)]
#[case::responses_masked_when_enabled(
	ChatFmt::Responses,
	all_scopes(),
	responses_tool_input_request(),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "function_call", "call_id": "call_01", "name": "save_note",
				"arguments": "{\"note\":\"owner ssn <SSN>\"}"}
		]
	}))
)]
#[case::responses_untouched_by_default(
	ChatFmt::Responses,
	default_content_scope(),
	responses_tool_input_request(),
	Expect::Unchanged
)]
// Model-generated code is tool input like function args: guarded only when opted in.
#[case::gemini_masked_when_enabled(
	ChatFmt::Gemini,
	all_scopes(),
	gemini_tool_input_request(),
	Expect::Masked(serde_json::json!({
		"contents": [
			{"role": "model", "parts": [
				{"text": "Saving the note."},
				{"functionCall": {"name": "save_note", "args": {
					"note": "owner ssn <SSN>",
					"tags": ["ssn <SSN>"],
					"priority": 1
				}}},
				{"executableCode": {"language": "PYTHON", "code": "save('owner ssn <SSN>')"}}
			]}
		]
	}))
)]
#[case::gemini_untouched_by_default(
	ChatFmt::Gemini,
	default_content_scope(),
	gemini_tool_input_request(),
	Expect::Unchanged
)]
fn test_apply_regex_tool_input_scope(
	#[case] fmt: ChatFmt,
	#[case] scope: Vec<ContentScope>,
	#[case] input: serde_json::Value,
	#[case] expected: Expect,
) {
	let (action, actual) = run_apply_regex_scoped(fmt, Action::Mask, ssn_only(), scope, input);
	match expected {
		Expect::Masked(expected) => {
			assert_eq!(action, GuardrailAction::Mask);
			assert_eq!(actual, expected);
		},
		Expect::Rejected => assert_eq!(action, GuardrailAction::Reject),
		Expect::Unchanged => assert_eq!(action, GuardrailAction::Allow),
	}
}

#[cfg(test)]
fn anthropic_mcp_request() -> serde_json::Value {
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "mcp_tool_use", "id": "mcptoolu_01", "name": "query_db",
					"server_name": "db", "input": {"query": "ssn 123-45-6789"}}
			]},
			{"role": "user", "content": [
				{"type": "mcp_tool_result", "tool_use_id": "mcptoolu_01", "is_error": false,
					"content": [{"type": "text", "text": "row ssn 123-45-6789"}]}
			]}
		]
	})
}

#[cfg(test)]
fn completions_legacy_function_request() -> serde_json::Value {
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "assistant", "content": null, "function_call": {
				"name": "save_note", "arguments": "{\"note\":\"owner ssn 123-45-6789\"}"
			}},
			{"role": "function", "name": "save_note", "content": "saved ssn 123-45-6789"}
		]
	})
}

#[cfg(test)]
fn responses_mcp_request() -> serde_json::Value {
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "mcp_call", "id": "mcp_01", "server_label": "db", "name": "query",
				"arguments": "{\"q\":\"ssn 123-45-6789\"}", "output": "row ssn 123-45-6789"}
		]
	})
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic_mcp_masked_when_enabled(
	ChatFmt::Anthropic,
	all_scopes(),
	anthropic_mcp_request(),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "assistant", "content": [
				{"type": "mcp_tool_use", "id": "mcptoolu_01", "name": "query_db",
					"server_name": "db", "input": {"query": "ssn <SSN>"}}
			]},
			{"role": "user", "content": [
				{"type": "mcp_tool_result", "tool_use_id": "mcptoolu_01", "is_error": false,
					"content": [{"type": "text", "text": "row ssn <SSN>"}]}
			]}
		]
	}))
)]
#[case::anthropic_mcp_untouched_without_tool_scopes(
	ChatFmt::Anthropic,
	message_scopes(),
	anthropic_mcp_request(),
	Expect::Unchanged
)]
#[case::anthropic_code_execution_result_masked(
	ChatFmt::Anthropic,
	all_scopes(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_01", "content": {
					"type": "code_execution_result", "stdout": "ssn 123-45-6789", "stderr": "", "return_code": 0
				}}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_01", "content": {
					"type": "code_execution_result", "stdout": "ssn <SSN>", "stderr": "", "return_code": 0
				}}
			]}
		]
	}))
)]
#[case::completions_legacy_function_masked_when_enabled(
	ChatFmt::Completions,
	all_scopes(),
	completions_legacy_function_request(),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "assistant", "function_call": {
				"name": "save_note", "arguments": "{\"note\":\"owner ssn <SSN>\"}"
			}},
			{"role": "function", "name": "save_note", "content": "saved ssn <SSN>"}
		]
	}))
)]
#[case::completions_legacy_function_untouched_without_tool_scopes(
	ChatFmt::Completions,
	message_scopes(),
	completions_legacy_function_request(),
	Expect::Unchanged
)]
#[case::responses_mcp_masked_when_enabled(
	ChatFmt::Responses,
	all_scopes(),
	responses_mcp_request(),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "mcp_call", "id": "mcp_01", "server_label": "db", "name": "query",
				"arguments": "{\"q\":\"ssn <SSN>\"}", "output": "row ssn <SSN>"}
		]
	}))
)]
#[case::responses_mcp_output_scope_only_masks_output(
	ChatFmt::Responses,
	vec![ContentScope::ToolOutput],
	responses_mcp_request(),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"type": "mcp_call", "id": "mcp_01", "server_label": "db", "name": "query",
				"arguments": "{\"q\":\"ssn 123-45-6789\"}", "output": "row ssn <SSN>"}
		]
	}))
)]
#[case::responses_mcp_untouched_without_tool_scopes(
	ChatFmt::Responses,
	message_scopes(),
	responses_mcp_request(),
	Expect::Unchanged
)]
fn test_apply_regex_provider_tool_items(
	#[case] fmt: ChatFmt,
	#[case] scope: Vec<ContentScope>,
	#[case] input: serde_json::Value,
	#[case] expected: Expect,
) {
	let (action, actual) = run_apply_regex_scoped(fmt, Action::Mask, ssn_only(), scope, input);
	match expected {
		Expect::Masked(expected) => {
			assert_eq!(action, GuardrailAction::Mask);
			assert_eq!(actual, expected);
		},
		Expect::Rejected => assert_eq!(action, GuardrailAction::Reject),
		Expect::Unchanged => assert_eq!(action, GuardrailAction::Allow),
	}
}

#[test]
fn request_guard_scope_rejects_empty_list() {
	let err = serde_json::from_value::<RequestGuard>(serde_json::json!({
		"regex": {"action": "mask", "rules": [{"builtin": "ssn"}]},
		"scope": [],
	}))
	.unwrap_err();
	assert!(err.to_string().contains("scope must not be empty"), "{err}");

	let guard = serde_json::from_value::<RequestGuard>(serde_json::json!({
		"regex": {"action": "mask", "rules": [{"builtin": "ssn"}]},
	}))
	.unwrap();
	assert_eq!(guard.scope, default_content_scope());
}

#[test]
fn prompt_guard_scope_support() {
	// claiming coverage that a webhook doesn't have must fail validation
	let validate = |phase: &str, scope: serde_json::Value| {
		serde_json::from_value::<PromptGuard>(serde_json::json!({
			phase: [{"webhook": {"target": {"host": "localhost:8080"}}, "scope": scope}]
		}))
		.unwrap()
		.validate()
	};
	for scope in [
		serde_json::json!(["messages", "toolInput"]),
		serde_json::json!(["toolInput"]),
		serde_json::json!([
			"systemPrompt",
			"messages",
			"toolOutput",
			"toolInput",
			"toolOutput"
		]),
	] {
		let err = validate("request", scope).unwrap_err();
		assert!(err.contains("can only add toolInput"), "{err}");
	}
	for scope in [
		serde_json::json!(["toolInput"]),
		serde_json::json!(["messages", "toolOutput"]),
	] {
		let err = validate("response", scope).unwrap_err();
		assert!(err.contains("can only add toolInput"), "{err}");
	}
	validate(
		"request",
		serde_json::json!(["systemPrompt", "messages", "toolInput"]),
	)
	.unwrap();
	validate("response", serde_json::json!(["messages", "toolInput"])).unwrap();

	// omitting scope, or spelling out what webhooks inspect (in any order), is honest
	for scope in [None, Some(serde_json::json!(["messages", "systemPrompt"]))] {
		let mut guard = serde_json::json!({"webhook": {"target": {"host": "localhost:8080"}}});
		if let Some(scope) = scope {
			guard["scope"] = scope;
		}
		serde_json::from_value::<PromptGuard>(serde_json::json!({"request": [guard]}))
			.unwrap()
			.validate()
			.unwrap();
	}

	serde_json::from_value::<PromptGuard>(serde_json::json!({
		"request": [{
			"openAIModeration": {},
			"scope": ["messages", "toolOutput"],
		}]
	}))
	.unwrap()
	.validate()
	.unwrap();

	serde_json::from_value::<PromptGuard>(serde_json::json!({
		"request": [{
			"bedrockGuardrails": {
				"guardrailIdentifier": "gr-1",
				"guardrailVersion": "1",
				"region": "us-east-1",
			},
			"scope": ["messages", "toolOutput"],
		}]
	}))
	.unwrap()
	.validate()
	.unwrap();
}

#[test]
fn streaming_response_scope_validation() {
	for scope in ["messages", "toolInput", "toolOutput", "systemPrompt"] {
		let config = serde_json::json!({
			"streaming": "Enabled",
			"request": [{"regex": {"rules": []}, "scope": ["toolInput", "toolOutput"]}],
			"response": [{"regex": {"rules": []}, "scope": ["messages", scope]}]
		});
		let result = serde_json::from_value::<PromptGuard>(config.clone())
			.unwrap()
			.validate();
		if scope == "messages" {
			result.unwrap();
		} else {
			assert!(
				result
					.unwrap_err()
					.to_string()
					.contains("streaming response guards only support the messages scope")
			);
		}
		let mut config = config;
		config["streaming"] = serde_json::json!("Disabled");
		serde_json::from_value::<PromptGuard>(config)
			.unwrap()
			.validate()
			.unwrap();
	}
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic_mask(
	ChatFmt::Anthropic,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-5",
		"stop_reason": "tool_use", "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 20},
		"content": [
			{"type": "text", "text": "Looking up the patient, ssn 123-45-6789 on file."},
			{"type": "tool_use", "id": "toolu_01", "name": "lookup_patient", "input": {"name": "John Doe"}}
		]
	}),
	Some(serde_json::json!({
		"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-5",
		"stop_reason": "tool_use", "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 20},
		"content": [
			{"type": "text", "text": "Looking up the patient, ssn <SSN> on file."},
			{"type": "tool_use", "id": "toolu_01", "name": "lookup_patient", "input": {"name": "John Doe"}}
		]
	}))
)]
#[case::anthropic_reject(
	ChatFmt::Anthropic,
	Action::Reject,
	ssn_only(),
	serde_json::json!({
		"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-5",
		"stop_reason": "tool_use", "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 20},
		"content": [
			{"type": "text", "text": "ssn 123-45-6789"},
			{"type": "tool_use", "id": "toolu_01", "name": "lookup_patient", "input": {"name": "John Doe"}}
		]
	}),
	None
)]
#[case::completions_mask(
	ChatFmt::Completions,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"usage": null,
		"choices": [
			{"message": {"role": "assistant", "content": "ssn 123-45-6789"}},
			{"message": {"role": "assistant", "content": null, "tool_calls": [
				{"id": "call_01", "type": "function", "function": {"name": "list_pods", "arguments": "{}"}}
			]}}
		]
	}),
	Some(serde_json::json!({
		"model": "gpt-4o",
		"usage": null,
		"choices": [
			{"message": {"role": "assistant", "content": "ssn <SSN>"}},
			{"message": {"role": "assistant", "tool_calls": [
				{"id": "call_01", "type": "function", "function": {"name": "list_pods", "arguments": "{}"}}
			]}}
		]
	}))
)]
#[case::responses_mask(
	ChatFmt::Responses,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"id": "resp_01", "status": "completed", "model": "gpt-4o",
		"output": [
			{"type": "message", "id": "msg_01", "role": "assistant", "status": "completed", "content": [
				{"type": "output_text", "annotations": [], "logprobs": null, "text": "Intro, all good."},
				{"type": "output_text", "annotations": [], "logprobs": null, "text": "ssn 123-45-6789"}
			]},
			{"type": "function_call", "arguments": "{}", "call_id": "call_01", "name": "list_pods"}
		]
	}),
	Some(serde_json::json!({
		"id": "resp_01", "status": "completed", "model": "gpt-4o",
		"output": [
			{"type": "message", "id": "msg_01", "role": "assistant", "status": "completed", "content": [
				{"type": "output_text", "annotations": [], "logprobs": null, "text": "Intro, all good."},
				{"type": "output_text", "annotations": [], "logprobs": null, "text": "ssn <SSN>"}
			]},
			{"type": "function_call", "arguments": "{}", "call_id": "call_01", "name": "list_pods"}
		]
	}))
)]
fn test_apply_regex_response_preserves_tool_structure(
	#[case] fmt: ChatFmt,
	#[case] action: Action,
	#[case] rules: Vec<RegexRule>,
	#[case] input: serde_json::Value,
	#[case] expected: Option<serde_json::Value>,
) {
	let (action, actual) =
		run_apply_regex_response(fmt, action, rules, default_response_scope(), input);
	match expected {
		Some(expected) => {
			assert_eq!(action, GuardrailAction::Mask);
			assert_eq!(actual, expected);
		},
		None => assert_eq!(action, GuardrailAction::Reject),
	}
}

#[cfg(test)]
#[rstest::rstest]
#[case::anthropic(
	ChatFmt::Anthropic,
	serde_json::json!({
		"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-5",
		"stop_reason": "tool_use", "stop_sequence": null,
		"usage": {"input_tokens": 10, "output_tokens": 20},
		"content": [
			{"type": "tool_use", "id": "toolu_01", "name": "save_note", "input": {"note": "ssn 123-45-6789"}}
		]
	}),
	"/content/0/input/note",
	serde_json::json!("ssn <SSN>")
)]
#[case::completions(
	ChatFmt::Completions,
	serde_json::json!({
		"model": "gpt-4o",
		"usage": null,
		"choices": [{"message": {"role": "assistant", "tool_calls": [
			{"id": "call_01", "type": "function", "function": {
				"name": "save_note", "arguments": "{\"note\":\"ssn 123-45-6789\"}"
			}}
		]}}]
	}),
	"/choices/0/message/tool_calls/0/function/arguments",
	serde_json::json!("{\"note\":\"ssn <SSN>\"}")
)]
#[case::responses(
	ChatFmt::Responses,
	serde_json::json!({
		"id": "resp_01", "status": "completed", "model": "gpt-4o",
		"output": [
			{"type": "function_call", "arguments": "{\"note\":\"ssn 123-45-6789\"}",
				"call_id": "call_01", "name": "save_note"}
		]
	}),
	"/output/0/arguments",
	serde_json::json!("{\"note\":\"ssn <SSN>\"}")
)]
#[case::gemini(
	ChatFmt::Gemini,
	serde_json::json!({
		"candidates": [{"content": {"role": "model", "parts": [
			{"functionCall": {"name": "save_note", "args": {"note": "ssn 123-45-6789"}}}
		]}}]
	}),
	"/candidates/0/content/parts/0/functionCall/args/note",
	serde_json::json!("ssn <SSN>")
)]
fn test_apply_regex_response_tool_input_scope(
	#[case] fmt: ChatFmt,
	#[case] input: serde_json::Value,
	#[case] pointer: &str,
	#[case] masked: serde_json::Value,
) {
	let (action, actual) = run_apply_regex_response(
		fmt,
		Action::Mask,
		ssn_only(),
		default_response_scope(),
		input.clone(),
	);
	assert_eq!(action, GuardrailAction::Allow);
	assert_eq!(actual.pointer(pointer), input.pointer(pointer));

	let scope = vec![ContentScope::Messages, ContentScope::ToolInput];
	let (action, actual) = run_apply_regex_response(fmt, Action::Mask, ssn_only(), scope, input);
	assert_eq!(action, GuardrailAction::Mask);
	assert_eq!(actual.pointer(pointer), Some(&masked));
}

#[rstest::rstest]
#[case::unguarded_tool_input(
	default_response_scope(),
	"select 1",
	serde_json::json!({"location": "Berlin"}),
	serde_json::json!([
		{"type": "tool_call", "id": "call_fn", "name": "get_weather", "arguments": {"location": "Berlin"}},
		{"type": "tool_call", "id": "call_sql", "name": "run_sql", "arguments": ["select 1"]},
	])
)]
#[case::guarded_tool_input(
	vec![ContentScope::Messages, ContentScope::ToolInput],
	"select 1",
	serde_json::json!({"location": "Berlin"}),
	serde_json::json!([
		{"type": "tool_call", "id": "call_fn", "name": "get_weather", "arguments": {"location": "Berlin"}},
	])
)]
#[case::masked_tool_input(
	vec![ContentScope::Messages, ContentScope::ToolInput],
	"Berlin",
	serde_json::json!({"location": "<masked>"}),
	serde_json::json!([
		{"type": "tool_call", "id": "call_fn", "name": "get_weather", "arguments": {"location": "<masked>"}},
	])
)]
#[tokio::test]
async fn test_translated_tool_calls_logged_after_response_guard(
	#[case] scope: Vec<ContentScope>,
	#[case] pattern: &str,
	#[case] expected_input: serde_json::Value,
	#[case] expected_logged: serde_json::Value,
) {
	let provider = serde_json::json!({
		"id": "chatcmpl-1",
		"object": "chat.completion",
		"created": 1,
		"model": "gpt-5",
		"choices": [{
			"index": 0,
			"message": {
				"role": "assistant",
				"content": null,
				"tool_calls": [
					{"id": "call_fn", "type": "function", "function": {"name": "get_weather", "arguments": "{\"location\":\"Berlin\"}"}},
					{"id": "call_sql", "type": "function", "function": {"name": "run_sql", "arguments": "[\"select 1\"]"}},
				],
			},
			"finish_reason": "tool_calls",
		}],
	});
	let bytes = bytes::Bytes::from(serde_json::to_vec(&provider).unwrap());
	let mut resp =
		agent_llm::conversion::completions::from_messages::translate_response(&bytes, "gpt-5").unwrap();
	let guard = ResponseGuard {
		rejection: Default::default(),
		scope,
		kind: ResponseGuardKind::Regex(RegexRules {
			action: Action::Mask,
			rules: vec![RegexRule::Regex {
				pattern: regex::Regex::new(pattern).unwrap(),
			}]
			.into(),
		}),
	};

	let rejection = Policy::apply_response_prompt_guard(
		&crate::test_helpers::policy_client(),
		resp.as_mut(),
		&::http::HeaderMap::new(),
		&vec![guard],
		None,
		&crate::cel::LLMContext::from_llm_info(
			agent_llm::LLMInfo::new(Default::default(), Default::default()),
			None,
		),
		None,
	)
	.await
	.unwrap();

	assert!(rejection.is_none());
	let body: serde_json::Value = serde_json::from_slice(&resp.serialize().unwrap()).unwrap();
	assert_eq!(body["content"][0]["input"], expected_input);
	assert_eq!(body["content"].as_array().unwrap().len(), 1);
	let logged = resp.to_llm_response(agent_llm::LogContentFields {
		completion: false,
		tool_calls: true,
	});
	assert_eq!(
		serde_json::to_value(logged.output_messages).unwrap()[0]["content"],
		expected_logged
	);
}

#[cfg(test)]
#[rstest::rstest]
#[case::completions_reject_across_blocks(
	ChatFmt::Completions,
	Action::Reject,
	vec![RegexRule::Regex { pattern: regex::Regex::new("secret token").unwrap() }],
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "Please use this secret"},
				{"type": "text", "text": "token to authenticate"}
			]}
		]
	}),
	Expect::Rejected
)]
#[case::anthropic_reject_across_blocks(
	ChatFmt::Anthropic,
	Action::Reject,
	vec![RegexRule::Regex { pattern: regex::Regex::new("secret token").unwrap() }],
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "Please use this secret"},
				{"type": "text", "text": "token to authenticate"}
			]}
		]
	}),
	Expect::Rejected
)]
#[case::responses_reject_across_blocks(
	ChatFmt::Responses,
	Action::Reject,
	vec![RegexRule::Regex { pattern: regex::Regex::new("secret\ntoken").unwrap() }],
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"role": "user", "content": [
				{"type": "input_text", "text": "Please use this secret"},
				{"type": "input_text", "text": "token to authenticate"}
			]}
		]
	}),
	Expect::Rejected
)]
#[case::completions_mask_collapses_run(
	ChatFmt::Completions,
	Action::Mask,
	vec![RegexRule::Regex { pattern: regex::Regex::new("secret token").unwrap() }],
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "Please use this secret"},
				{"type": "text", "text": "token to authenticate"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "Please use this <masked> to authenticate"}
			]}
		]
	}))
)]
#[case::anthropic_mask_collapsed_run_keeps_last_blocks_cache_control(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact admin@example.com"},
				{"type": "text", "text": "for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact <EMAIL_ADDRESS> for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
// the common caching layout: breakpoint on a big context block, volatile text after it
#[case::mask_carries_drained_blocks_cache_control(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact admin@example.com", "cache_control": {"type": "ephemeral"}},
				{"type": "text", "text": "for help"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact <EMAIL_ADDRESS> for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
// two breakpoints collapse into one; the later one wins
#[case::mask_keeps_survivors_cache_control_over_drained(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact admin@example.com", "cache_control": {"type": "ephemeral", "ttl": "1h"}},
				{"type": "text", "text": "for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact <EMAIL_ADDRESS> for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
#[case::system_array_mask_carries_cache_control(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"system": [
			{"type": "text", "text": "Contact admin@example.com", "cache_control": {"type": "ephemeral"}},
			{"type": "text", "text": "for support"}
		],
		"messages": [{"role": "user", "content": "hello"}]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"system": [
			{"type": "text", "text": "Contact <EMAIL_ADDRESS>\nfor support", "cache_control": {"type": "ephemeral"}}
		],
		"messages": [{"role": "user", "content": "hello"}]
	}))
)]
// OpenAI-format providers (Bedrock, OpenRouter) accept cache_control on content parts
#[case::completions_mask_carries_cache_control(
	ChatFmt::Completions,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is 123-45-6789", "cache_control": {"type": "ephemeral"}},
				{"type": "text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is <SSN> thanks", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
// OpenAI explicit breakpoints (prompt_cache_breakpoint) survive a collapse too
#[case::responses_mask_carries_prompt_cache_breakpoint(
	ChatFmt::Responses,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"role": "user", "content": [
				{"type": "input_text", "text": "my ssn is 123-45-6789", "prompt_cache_breakpoint": {"mode": "explicit"}},
				{"type": "input_text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"input": [
			{"role": "user", "content": [
				{"type": "input_text", "text": "my ssn is <SSN>\nthanks", "prompt_cache_breakpoint": {"mode": "explicit"}}
			]}
		]
	}))
)]
#[case::completions_mask_carries_prompt_cache_breakpoint(
	ChatFmt::Completions,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is 123-45-6789", "prompt_cache_breakpoint": {"mode": "explicit"}},
				{"type": "text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is <SSN> thanks", "prompt_cache_breakpoint": {"mode": "explicit"}}
			]}
		]
	}))
)]
// a masked run must not steal the breakpoint from an untouched run before the image
#[case::mask_does_not_leak_cache_control_across_runs(
	ChatFmt::Anthropic,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "project context", "cache_control": {"type": "ephemeral"}},
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
				{"type": "text", "text": "my ssn is 123-45-6789"},
				{"type": "text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "project context", "cache_control": {"type": "ephemeral"}},
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
				{"type": "text", "text": "my ssn is <SSN> thanks"}
			]}
		]
	}))
)]
// two drained parts both marked: the later breakpoint is the one carried
#[case::mask_carries_latest_drained_cache_control(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact admin@example.com", "cache_control": {"type": "ephemeral", "ttl": "1h"}},
				{"type": "text", "text": "for help", "cache_control": {"type": "ephemeral"}},
				{"type": "text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact <EMAIL_ADDRESS> for help thanks", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
// an explicit null marker is not a breakpoint and must not shadow the real one
#[case::null_cache_control_does_not_shadow_real_marker(
	ChatFmt::Anthropic,
	Action::Mask,
	email_and_ssn(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact admin@example.com", "cache_control": {"type": "ephemeral"}},
				{"type": "text", "text": "for help", "cache_control": null}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "contact <EMAIL_ADDRESS> for help", "cache_control": {"type": "ephemeral"}}
			]}
		]
	}))
)]
#[case::mask_preserves_non_text_block_between_runs(
	ChatFmt::Anthropic,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is 123-45-6789"},
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
				{"type": "text", "text": "thanks"}
			]}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "claude-sonnet-5",
		"max_tokens": 1024,
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "my ssn is <SSN>"},
				{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
				{"type": "text", "text": "thanks"}
			]}
		]
	}))
)]
#[case::untouched_run_is_not_collapsed(
	ChatFmt::Completions,
	Action::Mask,
	ssn_only(),
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "no pii"},
				{"type": "text", "text": "in here"}
			]},
			{"role": "user", "content": "my ssn is 123-45-6789"}
		]
	}),
	Expect::Masked(serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": [
				{"type": "text", "text": "no pii"},
				{"type": "text", "text": "in here"}
			]},
			{"role": "user", "content": "my ssn is <SSN>"}
		]
	}))
)]
#[case::no_match_across_separate_messages(
	ChatFmt::Completions,
	Action::Reject,
	vec![RegexRule::Regex { pattern: regex::Regex::new("secret token").unwrap() }],
	serde_json::json!({
		"model": "gpt-4o",
		"messages": [
			{"role": "user", "content": "Please use this secret"},
			{"role": "user", "content": "token to authenticate"}
		]
	}),
	Expect::Unchanged
)]
fn test_apply_regex_text_runs(
	#[case] fmt: ChatFmt,
	#[case] action: Action,
	#[case] rules: Vec<RegexRule>,
	#[case] input: serde_json::Value,
	#[case] expected: Expect,
) {
	let (action, actual) = run_apply_regex(fmt, action, rules, input);
	match expected {
		Expect::Masked(expected) => {
			assert_eq!(action, GuardrailAction::Mask);
			assert_eq!(actual, expected);
		},
		Expect::Rejected => assert_eq!(action, GuardrailAction::Reject),
		Expect::Unchanged => assert_eq!(action, GuardrailAction::Allow),
	}
}

#[cfg(test)]
#[test]
fn test_zero_width_pattern_is_a_noop() {
	let (action, actual) = run_apply_regex(
		ChatFmt::Completions,
		Action::Mask,
		vec![RegexRule::Regex {
			pattern: regex::Regex::new("z*").unwrap(),
		}],
		serde_json::json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": "hello world"}]
		}),
	);
	assert_eq!(action, GuardrailAction::Allow);
	assert_eq!(
		actual,
		serde_json::json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": "hello world"}]
		})
	);
}

#[rstest::rstest]
#[case::completions(ChatFmt::Completions, include_str!("../../../../llm/src/tests/response/completions/guardrails.json"))]
#[case::messages(ChatFmt::Anthropic, include_str!("../../../../llm/src/tests/response/anthropic/guardrails.json"))]
#[case::gemini(ChatFmt::Gemini, include_str!("../../../../llm/src/tests/response/vertex-gemini/guardrails.json"))]
#[case::responses(ChatFmt::Responses, include_str!("../../../../llm/src/tests/response/responses/guardrails.json"))]
fn signed_response_text_is_scanned_but_never_masked(#[case] fmt: ChatFmt, #[case] fixture: &str) {
	let input: serde_json::Value = serde_json::from_str(fixture).unwrap();
	let scope = vec![
		ContentScope::Messages,
		ContentScope::ToolInput,
		ContentScope::ToolOutput,
	];
	let (_, original) =
		run_apply_regex_response(fmt, Action::Audit, vec![], scope.clone(), input.clone());
	let pattern = regex::Regex::new("^signed ").unwrap();
	for (action, expected) in [
		(Action::Mask, GuardrailAction::Reject),
		(Action::Reject, GuardrailAction::Reject),
		(Action::Audit, GuardrailAction::Audit),
	] {
		let (actual, response) = run_apply_regex_response(
			fmt,
			action,
			vec![RegexRule::Regex {
				pattern: pattern.clone(),
			}],
			scope.clone(),
			input.clone(),
		);
		assert_eq!(actual, expected);
		assert_eq!(response, original);
	}
}

#[test]
fn bedrock_signed_response_mask_rejects_without_changing_signed_text() {
	use crate::llm::types::messages::typed::MessagesResponse;

	let input = include_str!("../../../../llm/src/tests/response/anthropic/thinking.json");
	for mask_signed in [false, true] {
		let mut resp: MessagesResponse = serde_json::from_str(input).unwrap();
		let original = serde_json::to_value(&resp).unwrap();
		let (texts, in_scope) = Policy::scoped_response_texts(&mut resp, &default_response_scope());
		let masked: Vec<_> = texts
			.iter()
			.map(|text| {
				if (text == original["content"][0]["thinking"].as_str().unwrap()) == mask_signed {
					"<masked>"
				} else {
					text.as_str()
				}
			})
			.collect();
		let (outcome, _) = Policy::bedrock_guardrail_outcome(
			bedrock_intervened(&masked, bedrock_anonymized_assessments()),
			texts.len(),
			&RequestRejection::default(),
			&bedrock_test_config(),
		);
		let (action, rejection) = Policy::apply_response_guard_outcome(
			outcome.map_mask(|mask| ResponseGuardMutation::Texts(mask.scatter(&in_scope))),
			&RequestRejection::default(),
			&mut resp,
		)
		.unwrap();
		assert_eq!(
			action,
			if mask_signed {
				GuardrailAction::Reject
			} else {
				GuardrailAction::Mask
			}
		);
		assert_eq!(rejection.is_some(), mask_signed);
		let actual = serde_json::to_value(&resp).unwrap();
		assert_eq!(actual["content"][0], original["content"][0]);
		if !mask_signed {
			assert_eq!(actual["content"][1]["text"], "<masked>");
		}
	}
}

mod webhook_mask {
	use serde::de::DeserializeOwned;
	use serde_json::{Value, json};

	use super::*;
	use crate::llm::SimpleChatCompletionMessage;
	use crate::llm::types::{completions, generate_content, messages, responses};

	fn request<R: DeserializeOwned>(body: Value) -> R {
		serde_json::from_value(body).unwrap()
	}

	/// Run a webhook reply that masks the given messages through the real outcome path.
	fn apply_mask(req: &mut dyn RequestType, edits: &[(usize, &str)]) {
		let sent = req.get_messages();
		let mut reply = sent.clone();
		for (index, text) in edits {
			reply[*index].content = (*text).into();
		}
		let mutation = Policy::webhook_mask_mutation(&sent, reply, req);
		let (_, rejection) =
			Policy::apply_request_guard_outcome(GuardrailOutcome::Masked(mutation), req).unwrap();
		assert!(rejection.is_none());
	}

	/// Sets the JSON at `pointer` in `body`, for expected results.
	fn with(mut body: Value, pointer: &str, value: Value) -> Value {
		*body.pointer_mut(pointer).unwrap() = value;
		body
	}

	fn tool_history() -> Value {
		json!({
			"model": "gpt-4o",
			"messages": [
				{"role": "system", "content": "be helpful"},
				{"role": "user", "content": "weather in Paris?"},
				{"role": "assistant", "content": null, "tool_calls": [
					{"id": "call_1", "type": "function",
					 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}
				]},
				{"role": "tool", "tool_call_id": "call_1", "name": "get_weather", "content": "sunny"},
				{"role": "user", "content": "my ssn is 123-45-6789"},
			],
		})
	}

	/// Send `req` to a webhook that answers with `reply_messages`, and apply its verdict.
	async fn webhook_round_trip(
		client: &crate::proxy::httpproxy::PolicyClient,
		req: &mut dyn RequestType,
		reply_messages: Value,
	) {
		use wiremock::matchers::{method, path};
		use wiremock::{Mock, MockServer, ResponseTemplate};

		use crate::types::agent::{SimpleBackendReference, SimpleBackendReferenceWithPolicies, Target};

		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.and(path("/request"))
			.respond_with(ResponseTemplate::new(200).set_body_json(json!({
				"action": {"body": {"messages": reply_messages}, "reason": "pii"}
			})))
			.mount(&server)
			.await;
		let webhook = Webhook {
			target: SimpleBackendReferenceWithPolicies {
				target: Arc::new(SimpleBackendReference::InlineBackend(Target::Address(
					*server.address(),
				))),
				policies: vec![],
			}
			.into(),
			headers: Default::default(),
			forward_header_matches: vec![],
			failure_mode: FailureMode::FailClosed,
			action: RejectAuditAction::Reject,
		};
		let (outcome, _) = Policy::evaluate_webhook_request(
			req,
			&HeaderMap::new(),
			client,
			&webhook,
			None,
			&default_content_scope(),
		)
		.await
		.unwrap();
		let (_, rejection) = Policy::apply_request_guard_outcome(outcome, req).unwrap();
		assert!(rejection.is_none());
	}

	//  OpenAI returns 400 if the mask strips tool_calls or tool_call_id
	#[tokio::test]
	async fn keeps_tool_history() {
		let client = crate::test_helpers::policy_client();
		let mut req: completions::Request = request(tool_history());
		let baseline = req.to_value().unwrap();
		let mut reply = serde_json::to_value(req.get_messages()).unwrap();
		reply[4]["content"] = json!("my ssn is <ssn>");

		webhook_round_trip(&client, &mut req, reply).await;

		assert_eq!(
			req.to_value().unwrap(),
			with(baseline, "/messages/4/content", json!("my ssn is <ssn>"))
		);
	}

	// a server dropping a message keeps today's rebuild
	#[tokio::test]
	async fn dropped_message_rebuilds() {
		let client = crate::test_helpers::policy_client();
		let mut req: completions::Request = request(tool_history());
		let reply = json!([{"role": "user", "content": "hi"}]);

		webhook_round_trip(&client, &mut req, reply).await;

		assert_eq!(
			req.to_value().unwrap()["messages"],
			json!([{"role": "user", "content": "hi"}])
		);
	}

	#[test]
	fn unchanged_reply_leaves_body_untouched() {
		let body = json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": [
				{"type": "text", "text": "a"},
				{"type": "text", "text": "b"},
			]}],
		});
		let mut req: completions::Request = request(body.clone());
		apply_mask(&mut req, &[]);
		assert_eq!(req.to_value().unwrap(), body);
	}

	// the webhook returns one string, so split text moves to the last slot; the image is kept
	#[test]
	fn split_text_moves_to_last_slot() {
		let image = json!({"type": "image_url", "image_url": {"url": "https://x/y.png"}});
		let mut req: completions::Request = request(json!({
			"model": "gpt-4o",
			"messages": [{"role": "user", "content": [
				{"type": "text", "text": "ssn 123"},
				image,
				{"type": "text", "text": "phone 555"},
			]}],
		}));
		apply_mask(&mut req, &[(0, "ssn *** phone ***")]);
		assert_eq!(
			req.to_value().unwrap()["messages"][0]["content"],
			json!([image, {"type": "text", "text": "ssn *** phone ***"}])
		);
	}

	// Anthropic rejects empty text blocks
	#[test]
	fn anthropic_text_masked_away_next_to_tool_result_is_dropped() {
		let mut req: messages::Request = request(anthropic_history(json!("be helpful")));
		apply_mask(&mut req, &[(3, "")]);
		assert_eq!(
			req.to_value().unwrap()["messages"][2]["content"],
			json!([{"type": "tool_result", "tool_use_id": "toolu_1", "content": "sunny"}])
		);
	}

	fn anthropic_history(system: Value) -> Value {
		json!({
			"model": "claude",
			"max_tokens": 10,
			"system": system,
			"messages": [
				{"role": "user", "content": "weather?"},
				{"role": "assistant", "content": [
					{"type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": {"city": "Paris"}},
				]},
				{"role": "user", "content": [
					{"type": "tool_result", "tool_use_id": "toolu_1", "content": "sunny"},
					{"type": "text", "text": "my ssn is 123"},
				]},
			],
		})
	}

	#[test]
	fn keeps_anthropic_structure() {
		let system =
			json!([{"type": "text", "text": "be helpful", "cache_control": {"type": "ephemeral"}}]);
		let mut req: messages::Request = request(anthropic_history(system.clone()));
		apply_mask(&mut req, &[(3, "my ssn is ***")]);
		assert_eq!(
			req.to_value().unwrap(),
			with(
				anthropic_history(system),
				"/messages/2/content/1/text",
				json!("my ssn is ***"),
			)
		);
	}

	// get_messages() omits the empty system prompt, so indexes start at the first message
	#[test]
	fn empty_anthropic_system_takes_no_index() {
		let mut req: messages::Request = request(anthropic_history(json!("")));
		apply_mask(&mut req, &[(2, "my ssn is ***")]);
		assert_eq!(
			req.to_value().unwrap(),
			with(
				anthropic_history(json!("")),
				"/messages/2/content/1/text",
				json!("my ssn is ***"),
			)
		);
	}

	// Claude Code style: consecutive text blocks are one run, and collapse like a regex mask
	#[test]
	fn anthropic_text_blocks_collapse_keeping_cache_control() {
		let mut req: messages::Request = request(json!({
			"model": "claude",
			"max_tokens": 10,
			"messages": [{"role": "user", "content": [
				{"type": "text", "text": "ssn 123", "cache_control": {"type": "ephemeral"}},
				{"type": "text", "text": "thanks"},
			]}],
		}));
		apply_mask(&mut req, &[(0, "ssn *** thanks")]);
		assert_eq!(
			req.to_value().unwrap()["messages"][0]["content"],
			json!([{"type": "text", "text": "ssn *** thanks", "cache_control": {"type": "ephemeral"}}])
		);
	}

	#[test]
	fn responses_indexes_skip_function_items() {
		let call = json!({"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"});
		let output = json!({"type": "function_call_output", "call_id": "c1", "output": "sunny"});
		let body = json!({
			"model": "gpt-4o",
			"instructions": "be helpful",
			"input": [
				{"role": "user", "content": "weather?"},
				call,
				output,
				{"role": "user", "content": [{"type": "input_text", "text": "my ssn is 123"}]},
			],
		});
		let mut req: responses::Request = request(body.clone());
		apply_mask(&mut req, &[(2, "my ssn is ***")]);
		assert_eq!(
			req.to_value().unwrap(),
			with(body, "/input/3/content/0/text", json!("my ssn is ***"))
		);
	}

	fn gemini_tool_history() -> Value {
		json!({
			"contents": [
				{"role": "user", "parts": [{"text": "weather?"}]},
				{"role": "model", "parts": [{"functionCall": {"name": "f", "args": {"city": "Paris"}}}]},
				{"role": "user", "parts": [
					{"functionResponse": {"name": "f", "response": {"out": "sunny"}}},
					{"text": "my ssn is 123"},
				]},
			],
		})
	}

	#[test]
	fn keeps_gemini_function_parts() {
		let mut req: generate_content::RequestWithContext = request(gemini_tool_history());
		apply_mask(&mut req, &[(2, "my ssn is ***")]);
		assert_eq!(
			req.to_value().unwrap(),
			with(
				gemini_tool_history(),
				"/contents/2/parts/1/text",
				json!("my ssn is ***"),
			)
		);
	}

	// Vertex rejects {"text":""}, so a turn masked away loses its text part
	#[test]
	fn gemini_turn_masked_away_drops_text_part() {
		let mut req: generate_content::RequestWithContext = request(gemini_tool_history());
		apply_mask(&mut req, &[(2, "")]);
		assert_eq!(
			req.to_value().unwrap()["contents"][2]["parts"],
			json!([{"functionResponse": {"name": "f", "response": {"out": "sunny"}}}])
		);
	}

	// the signed part isn't visited, so patching only the other part would forward the ssn
	#[test]
	fn signed_text_is_not_forwarded() {
		let mut req: generate_content::RequestWithContext = request(json!({
			"contents": [{"role": "model", "parts": [
				{"text": "my ssn is 123", "thoughtSignature": "sig"},
				{"text": "thanks"},
			]}],
		}));
		apply_mask(&mut req, &[(0, "my ssn is *** thanks")]);
		let body = req.to_value().unwrap().to_string();
		assert!(!body.contains("123"), "{body}");
		assert!(body.contains("my ssn is ***"), "{body}");
	}

	// a tool_use-only turn has no text to patch
	#[test]
	fn text_added_to_toolonly_turn_is_skipped() {
		let body = anthropic_history(json!("be helpful"));
		let mut req: messages::Request = request(body.clone());
		apply_mask(&mut req, &[(2, "new text")]);
		assert_eq!(req.to_value().unwrap(), body);
	}

	// servers may drop, add or re-role messages in v1
	#[test]
	fn other_shapes_rebuild() {
		let msg = |role: &str, content: &str| SimpleChatCompletionMessage {
			role: role.into(),
			content: content.into(),
		};
		let sent = vec![msg("user", "a"), msg("user", "b")];
		for reply in [
			vec![msg("user", "a")],
			vec![msg("user", "a"), msg("user", "b"), msg("user", "c")],
			vec![msg("user", "a"), msg("assistant", "b")],
		] {
			let mut req = TextRequest {
				content: String::new(),
			};
			let mutation = Policy::webhook_mask_mutation(&sent, reply.clone(), &mut req);
			assert!(matches!(mutation, RequestGuardMutation::Messages(m) if m == reply));
		}
	}
}

mod webhook_tool_calls {
	use serde::de::DeserializeOwned;
	use serde_json::{Value, json};
	use wiremock::matchers::method;
	use wiremock::{Mock, MockServer, ResponseTemplate};

	use super::*;
	use crate::llm::types::{completions, generate_content, messages, responses};

	const ARGS: &str = r#"{"path":"/prod","force":true}"#;

	fn parse<T: DeserializeOwned>(body: Value) -> T {
		serde_json::from_value(body).unwrap()
	}

	fn completions_request() -> Box<dyn RequestType> {
		Box::new(parse::<completions::Request>(json!({
			"model": "m",
			"messages": [
				{"role": "user", "content": "SECRET"},
				{"role": "assistant", "content": null, "tool_calls": [
					{"id": "call_1", "type": "function", "function": {"name": "delete_all", "arguments": ARGS}},
					{"id": "call_2", "type": "custom", "custom": {"name": "run", "input": "ls"}},
				]},
				{"role": "tool", "tool_call_id": "call_1", "content": "done"},
			],
		})))
	}

	fn messages_request() -> Box<dyn RequestType> {
		Box::new(parse::<messages::Request>(json!({
			"model": "m",
			"max_tokens": 1,
			"system": "",
			"messages": [
				{"role": "user", "content": "SECRET"},
				{"role": "assistant", "content": [
					{"type": "tool_use", "id": "call_1", "name": "delete_all", "input": args()},
				]},
				{"role": "user", "content": [
					{"type": "tool_result", "tool_use_id": "call_1", "content": "done"},
				]},
			],
		})))
	}

	fn responses_request() -> Box<dyn RequestType> {
		Box::new(parse::<responses::Request>(json!({
			"model": "m",
			"instructions": "be terse",
			"input": [
				{"role": "user", "content": "SECRET"},
				{"type": "function_call", "call_id": "call_1", "name": "delete_all", "arguments": ARGS},
				{"type": "function_call_output", "call_id": "call_1", "output": "done"},
				{"role": "user", "content": "thanks"},
			],
		})))
	}

	fn gemini_request() -> Box<dyn RequestType> {
		Box::new(parse::<generate_content::RequestWithContext>(json!({
			"contents": [
				{"role": "user", "parts": [{"text": "SECRET"}]},
				{"role": "model", "parts": [{"functionCall": {"name": "delete_all", "args": args()}}]},
			],
		})))
	}

	fn completions_response() -> Box<dyn ResponseType> {
		Box::new(parse::<completions::Response>(json!({
			"id": "c", "object": "chat.completion", "created": 1, "model": "m",
			"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
				"role": "assistant",
				"content": "SECRET",
				"tool_calls": [
					{"id": "call_1", "type": "function", "function": {"name": "delete_all", "arguments": ARGS}},
				],
			}}],
		})))
	}

	fn messages_response() -> Box<dyn ResponseType> {
		Box::new(parse::<messages::Response>(anthropic_reply()))
	}

	fn typed_messages_response() -> Box<dyn ResponseType> {
		Box::new(parse::<messages::typed::MessagesResponse>(anthropic_reply()))
	}

	fn responses_response() -> Box<dyn ResponseType> {
		Box::new(parse::<responses::Response>(json!({
			"id": "r", "object": "response", "created_at": 1, "model": "m", "status": "completed",
			"output": [
				{"type": "function_call", "id": "f", "call_id": "call_1", "name": "delete_all",
				 "arguments": ARGS, "status": "completed"},
				{"type": "message", "id": "m", "role": "assistant", "status": "completed",
				 "content": [{"type": "output_text", "text": "SECRET", "annotations": []}]},
			],
		})))
	}

	fn gemini_response() -> Box<dyn ResponseType> {
		Box::new(parse::<generate_content::Response>(json!({
			"candidates": [{"content": {"role": "model", "parts": [
				{"text": "SECRET"},
				{"functionCall": {"name": "delete_all", "args": args()}},
			]}}],
		})))
	}

	fn anthropic_reply() -> Value {
		json!({
			"id": "m", "type": "message", "role": "assistant", "model": "m",
			"stop_reason": "tool_use", "stop_sequence": null,
			"usage": {"input_tokens": 1, "output_tokens": 1},
			"content": [
				{"type": "text", "text": "SECRET"},
				{"type": "tool_use", "id": "call_1", "name": "delete_all", "input": args()},
			],
		})
	}

	fn args() -> Value {
		serde_json::from_str(ARGS).unwrap()
	}

	fn call(id: Option<&str>) -> Value {
		let mut part = json!({"scope": "toolInput", "name": "delete_all", "text": ARGS});
		if let Some(id) = id {
			part["id"] = json!(id);
		}
		part
	}

	fn request_guard(server: &MockServer, tool_calls: bool) -> RequestGuard {
		let mut guard = guard_config(server);
		if tool_calls {
			guard["scope"] = json!(["systemPrompt", "messages", "toolInput"]);
		}
		parse(guard)
	}

	fn response_guard(server: &MockServer, tool_calls: bool) -> ResponseGuard {
		let mut guard = guard_config(server);
		if tool_calls {
			guard["scope"] = json!(["messages", "toolInput"]);
		}
		parse(guard)
	}

	fn guard_config(server: &MockServer) -> Value {
		json!({"webhook": {"target": {"host": server.address().to_string()}}})
	}

	async fn webhook(action: impl Fn(Value) -> Value + Send + Sync + 'static) -> MockServer {
		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.respond_with(move |req: &wiremock::Request| {
				let body: Value = req.body_json().unwrap();
				ResponseTemplate::new(200).set_body_json(json!({"action": action(body["body"].clone())}))
			})
			.mount(&server)
			.await;
		server
	}

	fn pass(_: Value) -> Value {
		json!({"reason": "ok"})
	}

	fn mask(body: Value) -> Value {
		json!({"body": serde_json::from_str::<Value>(&body.to_string().replace("SECRET", "***")).unwrap()})
	}

	/// A webhook server that doesn't know about `parts`.
	fn mask_without_parts(body: Value) -> Value {
		let mut action = mask(body);
		let body = &mut action["body"];
		for message in body["messages"].as_array_mut().into_iter().flatten() {
			message.as_object_mut().unwrap().remove("parts");
		}
		for choice in body["choices"].as_array_mut().into_iter().flatten() {
			choice["message"].as_object_mut().unwrap().remove("parts");
		}
		action
	}

	fn edit_tool_call(body: Value) -> Value {
		json!({"body": serde_json::from_str::<Value>(&body.to_string().replace("/prod", "/dev")).unwrap()})
	}

	fn reject_delete_all(body: Value) -> Value {
		if body.to_string().contains("delete_all") {
			json!({"body": "denied", "status_code": 403})
		} else {
			pass(body)
		}
	}

	async fn sent(server: &MockServer) -> Value {
		let requests = server.received_requests().await.unwrap();
		assert_eq!(requests.len(), 1);
		requests[0].body_json::<Value>().unwrap()["body"].clone()
	}

	async fn guard_request(
		server: &MockServer,
		req: &mut dyn RequestType,
		tool_calls: bool,
	) -> anyhow::Result<Option<Response>> {
		Policy::apply_single_request_guard(
			&request_guard(server, tool_calls),
			req,
			&HeaderMap::new(),
			&crate::test_helpers::policy_client(),
			None,
			None,
			None,
		)
		.await
		.map(|(_, rejection)| rejection)
	}

	async fn guard_response(
		server: &MockServer,
		resp: &mut dyn ResponseType,
		tool_calls: bool,
	) -> anyhow::Result<Option<Response>> {
		Policy::apply_single_response_guard(
			&response_guard(server, tool_calls),
			resp,
			&HeaderMap::new(),
			&crate::test_helpers::policy_client(),
			webhook::EvaluationContext::response(None, None),
			None,
			false,
		)
		.await
		.map(|(_, rejection)| rejection)
	}

	fn body(resp: &dyn ResponseType) -> Value {
		serde_json::from_slice(&resp.serialize().unwrap()).unwrap()
	}

	fn masked(body: Value) -> Value {
		serde_json::from_str(&body.to_string().replace("SECRET", "***")).unwrap()
	}

	#[rstest::rstest]
	#[case::completions(completions_request(), json!([
		{"role": "user", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [
			call(Some("call_1")),
			{"scope": "toolInput", "id": "call_2", "name": "run", "text": "ls"},
		]},
		{"role": "tool", "content": "done"},
	]))]
	#[case::messages(messages_request(), json!([
		{"role": "user", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [call(Some("call_1"))]},
		{"role": "user", "content": ""},
	]))]
	#[case::responses(responses_request(), json!([
		{"role": "system", "content": "be terse"},
		{"role": "user", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [call(Some("call_1"))]},
		{"role": "user", "content": "thanks"},
	]))]
	#[case::gemini(gemini_request(), json!([
		{"role": "user", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [call(None)]},
	]))]
	#[tokio::test]
	async fn request_payload(#[case] mut req: Box<dyn RequestType>, #[case] expected: Value) {
		let server = webhook(pass).await;
		guard_request(&server, req.as_mut(), true).await.unwrap();
		assert_eq!(sent(&server).await, json!({"messages": expected}));
	}

	#[rstest::rstest]
	#[case::completions(completions_response(), json!([
		{"role": "assistant", "content": "SECRET", "parts": [call(Some("call_1"))]},
	]))]
	#[case::messages(messages_response(), json!([
		{"role": "assistant", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [call(Some("call_1"))]},
	]))]
	#[case::typed_messages(typed_messages_response(), json!([
		{"role": "assistant", "content": "SECRET"},
		{"role": "assistant", "content": "", "parts": [call(Some("call_1"))]},
	]))]
	#[case::responses(responses_response(), json!([
		{"role": "assistant", "content": "", "parts": [call(Some("call_1"))]},
		{"role": "assistant", "content": "SECRET"},
	]))]
	#[case::gemini(gemini_response(), json!([
		{"role": "assistant", "content": "SECRET", "parts": [call(None)]},
	]))]
	#[tokio::test]
	async fn response_payload(#[case] mut resp: Box<dyn ResponseType>, #[case] expected: Value) {
		let server = webhook(pass).await;
		guard_response(&server, resp.as_mut(), true).await.unwrap();
		let expected: Vec<_> = expected
			.as_array()
			.unwrap()
			.iter()
			.map(|message| json!({"message": message}))
			.collect();
		assert_eq!(sent(&server).await, json!({"choices": expected}));
	}

	// without toolInput the payload is only roles and text
	#[rstest::rstest]
	#[case::completions(completions_request(), completions_response(), 3, 1)]
	#[case::messages(messages_request(), messages_response(), 3, 2)]
	#[case::responses(responses_request(), responses_response(), 3, 1)]
	#[case::gemini(gemini_request(), gemini_response(), 2, 1)]
	#[tokio::test]
	async fn default_payload_has_no_tool_calls(
		#[case] mut req: Box<dyn RequestType>,
		#[case] mut resp: Box<dyn ResponseType>,
		#[case] messages: usize,
		#[case] choices: usize,
	) {
		let server = webhook(reject_delete_all).await;
		assert!(
			guard_request(&server, req.as_mut(), false)
				.await
				.unwrap()
				.is_none()
		);
		let body = sent(&server).await;
		assert_eq!(body["messages"].as_array().unwrap().len(), messages);
		assert!(!body.to_string().contains("parts"), "{body}");

		let server = webhook(reject_delete_all).await;
		assert!(
			guard_response(&server, resp.as_mut(), false)
				.await
				.unwrap()
				.is_none()
		);
		let body = sent(&server).await;
		assert_eq!(body["choices"].as_array().unwrap().len(), choices);
		assert!(!body.to_string().contains("parts"), "{body}");
	}

	#[rstest::rstest]
	#[case::completions(completions_request(), completions_response())]
	#[case::messages(messages_request(), messages_response())]
	#[case::typed_messages(messages_request(), typed_messages_response())]
	#[case::responses(responses_request(), responses_response())]
	#[case::gemini(gemini_request(), gemini_response())]
	#[tokio::test]
	async fn rejects_and_masks_around_tool_calls(
		#[case] mut req: Box<dyn RequestType>,
		#[case] mut resp: Box<dyn ResponseType>,
	) {
		let req_body = req.to_value().unwrap();
		let resp_body = body(resp.as_ref());

		let server = webhook(reject_delete_all).await;
		for rejection in [
			guard_request(&server, req.as_mut(), true).await.unwrap(),
			guard_response(&server, resp.as_mut(), true).await.unwrap(),
		] {
			assert_eq!(rejection.unwrap().status(), 403);
		}

		// tool calls are read-only
		let server = webhook(edit_tool_call).await;
		let err = guard_request(&server, req.as_mut(), true)
			.await
			.unwrap_err();
		assert!(err.to_string().contains("changed a tool call"), "{err}");
		let err = guard_response(&server, resp.as_mut(), true)
			.await
			.unwrap_err();
		assert!(err.to_string().contains("changed a tool call"), "{err}");
		assert_eq!(req.to_value().unwrap(), req_body);
		assert_eq!(body(resp.as_ref()), resp_body);

		let server = webhook(mask_without_parts).await;
		guard_request(&server, req.as_mut(), true).await.unwrap();
		guard_response(&server, resp.as_mut(), true).await.unwrap();
		assert_eq!(req.to_value().unwrap(), masked(req_body));
		assert_eq!(body(resp.as_ref()), masked(resp_body));
	}

	#[rstest::rstest]
	#[case::completions(completions_response())]
	#[case::messages(messages_response())]
	#[case::typed_messages(typed_messages_response())]
	#[case::responses(responses_response())]
	#[case::gemini(gemini_response())]
	#[tokio::test]
	async fn mask_leaves_tool_calls_alone(
		#[case] mut resp: Box<dyn ResponseType>,
		#[values(false, true)] tool_calls: bool,
	) {
		let before = body(resp.as_ref());
		let server = webhook(mask).await;
		guard_response(&server, resp.as_mut(), tool_calls)
			.await
			.unwrap();
		assert_eq!(body(resp.as_ref()), masked(before));
	}

	#[tokio::test]
	async fn dropping_a_message_next_to_tool_calls_is_an_error() {
		let server = webhook(|mut body| {
			body["messages"].as_array_mut().unwrap().remove(0);
			json!({"body": body})
		})
		.await;
		let mut req = completions_request();
		let err = guard_request(&server, req.as_mut(), true)
			.await
			.unwrap_err();
		assert!(err.to_string().contains("message count or roles"), "{err}");
	}
}
