package plugins

import (
	"errors"
	"fmt"
	"log/slog"

	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
)

func processRequestGuard(ctx PolicyCtx, namespace string, reqs []agentgateway.PromptguardRequest) ([]*api.BackendPolicySpec_Ai_RequestGuard, error) {
	var res []*api.BackendPolicySpec_Ai_RequestGuard
	var errs []error
	for _, req := range reqs {
		pgReq := &api.BackendPolicySpec_Ai_RequestGuard{}
		if req.Webhook != nil {
			wh, err := processWebhook(ctx, namespace, req.Webhook, req.Policies)
			if err != nil {
				errs = append(errs, err)
			}
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_Webhook{
				Webhook: wh,
			}
		} else if req.Regex != nil {
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_Regex{
				Regex: processRegex(req.Regex),
			}
		} else if req.OpenAIModeration != nil {
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_OpenaiModeration{
				OpenaiModeration: processModeration(ctx, namespace, req.OpenAIModeration, req.Policies),
			}
		} else if req.BedrockGuardrails != nil {
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_BedrockGuardrails{
				BedrockGuardrails: processBedrockGuardrails(ctx, namespace, req.BedrockGuardrails, req.Policies),
			}
		} else if req.GoogleModelArmor != nil {
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_GoogleModelArmor{
				GoogleModelArmor: processGoogleModelArmor(ctx, namespace, req.GoogleModelArmor, req.Policies),
			}
		} else if req.AzureContentSafety != nil {
			pgReq.Kind = &api.BackendPolicySpec_Ai_RequestGuard_AzureContentSafety{
				AzureContentSafety: processAzureContentSafety(ctx, namespace, req.AzureContentSafety, req.Policies),
			}
		}

		if req.CustomResponse != nil {
			rejection, err := processRejection(req.CustomResponse)
			if err != nil {
				errs = append(errs, err)
			}
			pgReq.Rejection = rejection
		}
		for _, scope := range req.Scope {
			pgReq.Scope = append(pgReq.Scope, processContentScope(scope))
		}
		res = append(res, pgReq)
	}

	return res, errors.Join(errs...)
}

func processContentScope(scope agentgateway.ContentScope) api.BackendPolicySpec_Ai_ContentScope {
	switch scope {
	case agentgateway.ContentScopeSystemPrompt:
		return api.BackendPolicySpec_Ai_CONTENT_SCOPE_SYSTEM_PROMPT
	case agentgateway.ContentScopeMessages:
		return api.BackendPolicySpec_Ai_CONTENT_SCOPE_MESSAGES
	case agentgateway.ContentScopeToolOutput:
		return api.BackendPolicySpec_Ai_CONTENT_SCOPE_TOOL_OUTPUT
	case agentgateway.ContentScopeToolInput:
		return api.BackendPolicySpec_Ai_CONTENT_SCOPE_TOOL_INPUT
	default:
		return api.BackendPolicySpec_Ai_CONTENT_SCOPE_UNSPECIFIED
	}
}

func processResponseGuard(ctx PolicyCtx, namespace string, resps []agentgateway.PromptguardResponse) ([]*api.BackendPolicySpec_Ai_ResponseGuard, error) {
	var res []*api.BackendPolicySpec_Ai_ResponseGuard
	var errs []error
	for _, resp := range resps {
		pgResp := &api.BackendPolicySpec_Ai_ResponseGuard{}
		if resp.Webhook != nil {
			wh, err := processWebhook(ctx, namespace, resp.Webhook, resp.Policies)
			if err != nil {
				errs = append(errs, err)
			}
			pgResp.Kind = &api.BackendPolicySpec_Ai_ResponseGuard_Webhook{
				Webhook: wh,
			}
		} else if resp.Regex != nil {
			pgResp.Kind = &api.BackendPolicySpec_Ai_ResponseGuard_Regex{
				Regex: processRegex(resp.Regex),
			}
		} else if resp.BedrockGuardrails != nil {
			pgResp.Kind = &api.BackendPolicySpec_Ai_ResponseGuard_BedrockGuardrails{
				BedrockGuardrails: processBedrockGuardrails(ctx, namespace, resp.BedrockGuardrails, resp.Policies),
			}
		} else if resp.GoogleModelArmor != nil {
			pgResp.Kind = &api.BackendPolicySpec_Ai_ResponseGuard_GoogleModelArmor{
				GoogleModelArmor: processGoogleModelArmor(ctx, namespace, resp.GoogleModelArmor, resp.Policies),
			}
		} else if resp.AzureContentSafety != nil {
			pgResp.Kind = &api.BackendPolicySpec_Ai_ResponseGuard_AzureContentSafety{
				AzureContentSafety: processAzureContentSafety(ctx, namespace, resp.AzureContentSafety, resp.Policies),
			}
		}

		if resp.CustomResponse != nil {
			rejection, err := processRejection(resp.CustomResponse)
			if err != nil {
				errs = append(errs, err)
			}
			pgResp.Rejection = rejection
		}
		for _, scope := range resp.Scope {
			pgResp.Scope = append(pgResp.Scope, processContentScope(scope))
		}
		res = append(res, pgResp)
	}

	return res, errors.Join(errs...)
}

func processRejection(response *agentgateway.CustomResponse) (*api.BackendPolicySpec_Ai_RequestRejection, error) {
	rejection := &api.BackendPolicySpec_Ai_RequestRejection{
		Status:  uint32(ptr.NonEmptyOrDefault(response.StatusCode, 403)), // nolint:gosec // G115: kubebuilder validation ensures safe for uint32
		Headers: processRejectionHeaders(response.Headers),
	}
	if response.BodyExpression == nil {
		rejection.Body = []byte(ptr.OrDefault(response.Message, "The request was rejected due to inappropriate content"))
		return rejection, nil
	}
	rejection.BodyExpression = string(*response.BodyExpression)
	if response.Message != nil {
		return rejection, errors.New("guardrail response message and bodyExpression may not both be set")
	}
	if !isCEL(*response.BodyExpression) {
		return rejection, fmt.Errorf("guardrail response bodyExpression is not a valid CEL expression: %s", *response.BodyExpression)
	}
	return rejection, nil
}

func processRejectionHeaders(headers []gwv1.HTTPHeader) *api.HeaderModifier {
	if len(headers) == 0 {
		return nil
	}
	return &api.HeaderModifier{
		// A rejection response starts with no headers. Use Add to preserve
		// multiple values configured for the same header name.
		Add: headerListToAgw(headers),
	}
}

func processPromptEnrichment(enrichment *agentgateway.AIPromptEnrichment) *api.BackendPolicySpec_Ai_PromptEnrichment {
	pgPromptEnrichment := &api.BackendPolicySpec_Ai_PromptEnrichment{}

	// Add prepend messages
	for _, msg := range enrichment.Prepend {
		pgPromptEnrichment.Prepend = append(pgPromptEnrichment.Prepend, &api.BackendPolicySpec_Ai_Message{
			Role:    msg.Role,
			Content: msg.Content,
		})
	}

	// Add append messages
	for _, msg := range enrichment.Append {
		pgPromptEnrichment.Append = append(pgPromptEnrichment.Append, &api.BackendPolicySpec_Ai_Message{
			Role:    msg.Role,
			Content: msg.Content,
		})
	}

	return pgPromptEnrichment
}

func processWebhook(ctx PolicyCtx, namespace string, webhook *agentgateway.Webhook, policies *agentgateway.PromptGuardPolicy) (*api.BackendPolicySpec_Ai_Webhook, error) {
	if webhook == nil {
		return nil, nil
	}

	var errs []error
	be, err := BuildBackendRef(ctx, webhook.BackendRef, namespace)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to build webhook: %v", err))
		// A nil backend translates to an invalid target, preserving failureMode.
		be = nil
	}

	w := &api.BackendPolicySpec_Ai_Webhook{
		Backend:     be,
		FailureMode: guardrailFailureMode(webhook.FailureMode),
		Action:      mapRejectAuditAction(webhook.Action),
	}

	pols, err := translateGuardPolicies(ctx, namespace, policies, nil)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to translate webhook policies: %v", err))
	} else {
		w.InlinePolicies = pols
	}

	w.Headers = castCELMap(webhook.Headers, func(key string, expr agentgateway.CELExpression) {
		errs = append(errs, fmt.Errorf("webhook header %q is not a valid CEL expression: %s", key, expr))
	})

	if len(webhook.ForwardHeaderMatches) > 0 {
		headers := make([]*api.HeaderMatch, 0, len(webhook.ForwardHeaderMatches))
		for _, match := range webhook.ForwardHeaderMatches {
			switch ptr.OrDefault(match.Type, gwv1.HeaderMatchExact) {
			case gwv1.HeaderMatchExact:
				headers = append(headers, &api.HeaderMatch{
					Name:  string(match.Name),
					Value: &api.HeaderMatch_Exact{Exact: match.Value},
				})

			case gwv1.HeaderMatchRegularExpression:
				headers = append(headers, &api.HeaderMatch{
					Name:  string(match.Name),
					Value: &api.HeaderMatch_Regex{Regex: match.Value},
				})
			}
		}
		w.ForwardHeaderMatches = headers
	}

	return w, errors.Join(errs...)
}

func guardrailFailureMode(mode agentgateway.FailureMode) api.BackendPolicySpec_Ai_Webhook_FailureMode {
	if mode == agentgateway.FailOpen {
		return api.BackendPolicySpec_Ai_Webhook_FAIL_OPEN
	}
	return api.BackendPolicySpec_Ai_Webhook_FAIL_CLOSED
}

func processBuiltinRegexRule(builtin agentgateway.BuiltIn, logger *slog.Logger) *api.BackendPolicySpec_Ai_RegexRule {
	v := api.BackendPolicySpec_Ai_BUILTIN_UNSPECIFIED
	switch builtin {
	case agentgateway.SSN:
		v = api.BackendPolicySpec_Ai_SSN

	case agentgateway.CREDIT_CARD:
		v = api.BackendPolicySpec_Ai_CREDIT_CARD

	case agentgateway.PHONE_NUMBER:
		v = api.BackendPolicySpec_Ai_PHONE_NUMBER

	case agentgateway.EMAIL:
		v = api.BackendPolicySpec_Ai_EMAIL

	case agentgateway.CA_SIN:
		v = api.BackendPolicySpec_Ai_CA_SIN

	default:
		logger.Warn("unknown builtin regex rule", "builtin", builtin)
	}
	return &api.BackendPolicySpec_Ai_RegexRule{
		Kind: &api.BackendPolicySpec_Ai_RegexRule_Builtin{
			Builtin: v,
		},
	}
}

func processRegexRule(pattern string) *api.BackendPolicySpec_Ai_RegexRule {
	return &api.BackendPolicySpec_Ai_RegexRule{
		Kind: &api.BackendPolicySpec_Ai_RegexRule_Regex{
			Regex: pattern,
		},
	}
}

func mapRejectAuditAction(action *agentgateway.RejectAuditAction) api.BackendPolicySpec_Ai_RejectAuditAction {
	if action != nil && *action == agentgateway.RejectAuditAudit {
		return api.BackendPolicySpec_Ai_REJECT_AUDIT_ACTION_AUDIT
	}
	return api.BackendPolicySpec_Ai_REJECT_AUDIT_ACTION_REJECT
}

func processRegex(regex *agentgateway.Regex) *api.BackendPolicySpec_Ai_RegexRules {
	if regex == nil {
		return nil
	}

	rules := &api.BackendPolicySpec_Ai_RegexRules{Action: api.BackendPolicySpec_Ai_MASK}
	if regex.Action != nil {
		switch *regex.Action {
		case agentgateway.MASK:
			rules.Action = api.BackendPolicySpec_Ai_MASK
		case agentgateway.REJECT:
			rules.Action = api.BackendPolicySpec_Ai_REJECT
		case agentgateway.AUDIT:
			rules.Action = api.BackendPolicySpec_Ai_AUDIT
		default:
			logger.Warn("unsupported regex action", "action", *regex.Action)
		}
	}

	for _, match := range regex.Matches {
		rules.Rules = append(rules.Rules, processRegexRule(match))
	}

	for _, builtin := range regex.Builtins {
		rules.Rules = append(rules.Rules, processBuiltinRegexRule(builtin, logger))
	}

	return rules
}

func processModeration(ctx PolicyCtx, namespace string, moderation *agentgateway.OpenAIModeration, policies *agentgateway.PromptGuardPolicy) *api.BackendPolicySpec_Ai_Moderation {
	if moderation == nil {
		return nil
	}

	pgModeration := &api.BackendPolicySpec_Ai_Moderation{}
	pgModeration.Model = moderation.Model
	pgModeration.Action = mapRejectAuditAction(moderation.Action)
	pgModeration.FailureMode = guardrailFailureMode(moderation.FailureMode)

	pols, err := translateGuardPolicies(ctx, namespace, policies, moderation.Policies)
	if err != nil {
		logger.Warn("failed to translate policy", "err", err)
	} else {
		pgModeration.InlinePolicies = pols
	}

	return pgModeration
}

func processBedrockGuardrails(ctx PolicyCtx, namespace string, guardrails *agentgateway.BedrockGuardrails, policies *agentgateway.PromptGuardPolicy) *api.BackendPolicySpec_Ai_BedrockGuardrails {
	if guardrails == nil {
		return nil
	}

	pgGuardrails := &api.BackendPolicySpec_Ai_BedrockGuardrails{
		Identifier:  guardrails.GuardrailIdentifier,
		Version:     guardrails.GuardrailVersion,
		Region:      guardrails.Region,
		Action:      mapRejectAuditAction(guardrails.Action),
		FailureMode: guardrailFailureMode(guardrails.FailureMode),
	}

	pols, err := translateGuardPolicies(ctx, namespace, policies, guardrails.Policies)
	if err != nil {
		logger.Warn("failed to translate policy", "err", err)
	} else {
		pgGuardrails.InlinePolicies = pols
	}

	return pgGuardrails
}

func processGoogleModelArmor(ctx PolicyCtx, namespace string, armor *agentgateway.GoogleModelArmor, policies *agentgateway.PromptGuardPolicy) *api.BackendPolicySpec_Ai_GoogleModelArmor {
	if armor == nil {
		return nil
	}

	pgArmor := &api.BackendPolicySpec_Ai_GoogleModelArmor{
		TemplateId:  armor.TemplateID,
		ProjectId:   armor.ProjectID,
		Action:      mapRejectAuditAction(armor.Action),
		FailureMode: guardrailFailureMode(armor.FailureMode),
	}

	// Set location with default value if not specified
	if armor.Location != nil {
		pgArmor.Location = new(*armor.Location)
	} else {
		pgArmor.Location = new("us-central1")
	}

	pols, err := translateGuardPolicies(ctx, namespace, policies, armor.Policies)
	if err != nil {
		logger.Warn("failed to translate policy", "err", err)
	} else {
		pgArmor.InlinePolicies = pols
	}

	return pgArmor
}

func processAzureContentSafety(ctx PolicyCtx, namespace string, acs *agentgateway.AzureContentSafety, policies *agentgateway.PromptGuardPolicy) *api.BackendPolicySpec_Ai_AzureContentSafety {
	if acs == nil {
		return nil
	}

	pgACS := &api.BackendPolicySpec_Ai_AzureContentSafety{
		Endpoint:    acs.Endpoint,
		Action:      mapRejectAuditAction(acs.Action),
		FailureMode: guardrailFailureMode(acs.FailureMode),
	}

	if at := acs.AnalyzeText; at != nil {
		pgACS.AnalyzeText = &api.BackendPolicySpec_Ai_AzureContentSafety_AnalyzeText{
			SeverityThreshold:  at.SeverityThreshold,
			ApiVersion:         at.APIVersion,
			BlocklistNames:     at.BlocklistNames,
			HaltOnBlocklistHit: at.HaltOnBlocklistHit,
		}
		if ct := at.CategoryThresholds; ct != nil {
			pgACS.AnalyzeText.CategoryThresholds = &api.BackendPolicySpec_Ai_AzureContentSafety_AnalyzeText_CategoryThresholds{
				Hate:     ct.Hate,
				SelfHarm: ct.SelfHarm,
				Sexual:   ct.Sexual,
				Violence: ct.Violence,
			}
		}
	}
	if dj := acs.DetectJailbreak; dj != nil {
		pgACS.DetectJailbreak = &api.BackendPolicySpec_Ai_AzureContentSafety_DetectJailbreak{
			ApiVersion: dj.APIVersion,
		}
	}

	pols, err := translateGuardPolicies(ctx, namespace, policies, nil)
	if err != nil {
		logger.Warn("failed to translate policy", "err", err)
	} else {
		pgACS.InlinePolicies = pols
	}

	return pgACS
}

type backendSimplePolicy interface {
	BackendSimple() *agentgateway.BackendSimple
}

// translateGuardPolicies translates the policies for calling a prompt guard provider,
// including retry. An invalid retry is dropped so the other policies still apply.
func translateGuardPolicies(ctx PolicyCtx, namespace string, guardLevel *agentgateway.PromptGuardPolicy, deprecated backendSimplePolicy) ([]*api.BackendPolicySpec, error) {
	pols, err := translateAuxiliaryBackendPolicies(ctx, namespace, guardPolicies(guardLevel, deprecated))
	if err != nil {
		return nil, err
	}
	retry, err := TranslateGuardRetry(guardLevel)
	if err != nil {
		logger.Warn("failed to translate guard retry policy", "err", err)
		return pols, nil
	}
	if retry != nil {
		pols = append(pols, retry)
	}
	return pols, nil
}

// TranslateGuardRetry translates a prompt guard's retry, or returns nil if none is set.
func TranslateGuardRetry(policies *agentgateway.PromptGuardPolicy) (*api.BackendPolicySpec, error) {
	if policies == nil {
		return nil, nil
	}
	return translateBackendRetry(policies.Retry)
}

// translateBackendRetry translates a retry into a backend policy, or returns nil if none is set.
func translateBackendRetry(r *agentgateway.Retry) (*api.BackendPolicySpec, error) {
	if r == nil {
		return nil, nil
	}
	retry, err := translateRetry(r)
	if err != nil {
		return nil, err
	}
	return &api.BackendPolicySpec{
		Kind: &api.BackendPolicySpec_Retry{Retry: retry},
	}, nil
}

// guardPolicies prefers guard-level policies over the deprecated provider-level policies.
func guardPolicies(guardLevel *agentgateway.PromptGuardPolicy, deprecated backendSimplePolicy) backendSimplePolicy {
	if guardLevel != nil {
		return guardLevel
	}
	return deprecated
}

func translateAuxiliaryBackendPolicies(ctx PolicyCtx, namespace string, policies backendSimplePolicy) ([]*api.BackendPolicySpec, error) {
	if policies == nil {
		return nil, nil
	}
	backend := policies.BackendSimple()
	if backend == nil {
		return nil, nil
	}
	pol := &agentgateway.BackendFull{
		BackendSimple: *backend,
	}
	return TranslateInlineBackendPolicy(ctx, namespace, pol)
}
