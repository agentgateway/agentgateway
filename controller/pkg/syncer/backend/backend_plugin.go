package agentgatewaybackend

import (
	"errors"
	"fmt"
	"strings"

	"google.golang.org/protobuf/types/known/durationpb"
	"istio.io/istio/pilot/pkg/model/kstatus"
	"istio.io/istio/pkg/config"
	"istio.io/istio/pkg/kube/controllers"
	"istio.io/istio/pkg/kube/krt"
	"istio.io/istio/pkg/ptr"
	"istio.io/istio/pkg/slices"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwxv1a1 "sigs.k8s.io/gateway-api/apisx/v1alpha1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	agwir "github.com/agentgateway/agentgateway/controller/pkg/agentgateway/ir"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/jwks"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/translator"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/logging"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

var logger = logging.New("agentgateway/backend")

// NewBackendPlugin creates a new plugin for AgentgatewayBackends
func NewBackendPlugin(agw *plugins.AgwCollections, resolver remotehttp.Resolver, jwksLookup jwks.Lookup, credentialResolver kubeutils.CredentialResolver) plugins.AgwPlugin {
	backends := map[schema.GroupKind]plugins.BackendPlugin{
		wellknown.AgentgatewayBackendGVK.GroupKind(): {
			BuildReferences: func(input plugins.PolicyPluginInput) krt.Collection[*plugins.PolicyAttachment] {
				return krt.NewManyCollection(agw.Backends, func(ctx krt.HandlerContext, backend *agentgateway.AgentgatewayBackend) []*plugins.PolicyAttachment {
					pc := plugins.PolicyCtx{
						Krt:         ctx,
						Collections: agw,
						Grants:      input.Grants,
						SourceGVK:   wellknown.AgentgatewayBackendGVK,
					}
					return BuildAgwBackendReferences(pc, backend)
				}, agw.KrtOpts.ToOptions("references/AgentgatewayBackendPolicyAttachments")...)
			},
			Build: func(input plugins.PolicyPluginInput) (krt.StatusCollection[controllers.Object, any], krt.Collection[agwir.AgwResource]) {
				status, col := krt.NewStatusManyCollection(agw.Backends, func(ctx krt.HandlerContext, backend *agentgateway.AgentgatewayBackend) (
					*agentgateway.AgentgatewayBackendStatus,
					[]agwir.AgwResource,
				) {
					pc := plugins.PolicyCtx{
						Krt:                ctx,
						Collections:        agw,
						References:         input.References,
						Grants:             input.Grants,
						SourceGVK:          wellknown.AgentgatewayBackendGVK,
						Resolver:           resolver,
						JWKSLookup:         jwksLookup,
						CredentialResolver: credentialResolver,
					}
					return TranslateAgwBackend(pc, backend, input.References)
				}, agw.KrtOpts.ToOptions("backends/Agentgateway")...)
				return plugins.ConvertStatusCollection(status, agw.KrtOpts.ToOptions, "backends/Agentgateway"), col
			},
		},
	}
	if agw.Settings.EnableXBackend {
		backends[wellknown.XBackendGVK.GroupKind()] = plugins.BackendPlugin{
			Build: func(input plugins.PolicyPluginInput) (krt.StatusCollection[controllers.Object, any], krt.Collection[agwir.AgwResource]) {
				status, col := krt.NewStatusManyCollection(agw.XBackends, func(ctx krt.HandlerContext, backend *gwxv1a1.XBackend) (
					*gwxv1a1.BackendStatus,
					[]agwir.AgwResource,
				) {
					return TranslateXBackend(ctx, agw, backend, input.References, input.Grants)
				}, agw.KrtOpts.ToOptions("backends/XBackend")...)
				return plugins.ConvertStatusCollection(status, agw.KrtOpts.ToOptions, "backends/XBackend"), col
			},
		}
	}
	return plugins.AgwPlugin{ContributesBackends: backends}
}

func BuildAgwBackendReferences(
	pc plugins.PolicyCtx,
	backend *agentgateway.AgentgatewayBackend,
) []*plugins.PolicyAttachment {
	var attachments []plugins.PolicyAttachment
	self := utils.TypedNamespacedName{
		Namespace: backend.Namespace, Name: backend.Name,
		Kind: wellknown.AgentgatewayBackendGVK.Kind,
	}
	add := func(backendRef utils.TypedNamespacedName) {
		attachments = append(attachments, plugins.PolicyAttachment{Target: self, Backend: backendRef, Source: self})
	}
	app := func(ref gwv1.BackendObjectReference) {
		gk := schema.GroupKind{Group: string(ptr.OrDefault(ref.Group, "")), Kind: string(ptr.OrDefault(ref.Kind, wellknown.ServiceKind))}
		if plugins.CheckBackendRefGrant(pc, ref, backend.Namespace, gk) != nil {
			return
		}
		add(utils.TypedNamespacedName{
			Namespace: plugins.DefaultString(ref.Namespace, backend.Namespace), Name: string(ref.Name),
			Kind: plugins.DefaultString(ref.Kind, wellknown.ServiceKind),
		})
	}
	if backend.Spec.Policies != nil {
		plugins.BackendReferencesFromBackendPolicy(backend.Spec.Policies, app)
	}
	if ai := backend.Spec.AI; ai != nil {
		appendLLMProviderBackendReferences(ai.LLM, app)
		for _, r := range ai.PriorityGroups {
			for _, p := range r.Providers {
				appendLLMProviderBackendReferences(&p.LLMProvider, app)
				if p.Policies != nil {
					plugins.BackendReferencesFromBackendPolicy(&agentgateway.BackendFull{
						BackendSimple:  p.Policies.BackendSimple,
						AI:             p.Policies.AI,
						MCP:            nil,
						Transformation: p.Policies.Transformation,
						Health:         p.Policies.Health,
					}, app)
				}
			}
		}
	}
	if mcp := backend.Spec.MCP; mcp != nil {
		for _, r := range mcp.Targets {
			if r.Static != nil && r.Static.BackendRef != nil {
				// Spec-driven like other refs, so the edge exists before the Service does. Same namespace, no grant.
				add(utils.TypedNamespacedName{
					Namespace: backend.Namespace, Name: r.Static.BackendRef.Name,
					Kind: wellknown.ServiceKind,
				})
			}
			if r.Static != nil && r.Static.Policies != nil {
				plugins.BackendReferencesFromBackendPolicy(&agentgateway.BackendFull{
					BackendSimple: *r.Static.Policies,
				}, app)
			}
		}
		addMCPSelectedServices(pc, backend.Namespace, mcp.Targets, add)
	}
	// krt requires unique keys, and MCP targets can share a Service.
	return slices.Reference(slices.FilterDuplicates(attachments))
}

// addMCPSelectedServices adds the selector-matched Services that TranslateMCPBackends keeps.
// Ungranted Services and target-name collision losers are excluded, as is every match when the
// backend has an error that stops TranslateMCPBackends from emitting it.
func addMCPSelectedServices(
	pc plugins.PolicyCtx,
	namespace string,
	targets []agentgateway.McpTargetSelector,
	add func(utils.TypedNamespacedName),
) {
	var mcpTargets []*api.MCPTarget
	services := map[*api.MCPTarget]*corev1.Service{}
	for _, target := range targets {
		if target.Static != nil {
			if ref := target.Static.BackendRef; ref != nil {
				if _, err := ResolveMCPBackendRefHost(pc, namespace, ref); err != nil {
					// TranslateMCPBackends reports this error on the backend status.
					return
				}
			}
			// Static targets always win name collisions, so only their names matter here.
			mcpTargets = append(mcpTargets, &api.MCPTarget{Name: string(target.Name)})
		} else if target.Selector != nil {
			selected, err := TranslateMCPSelectorTargets(pc, namespace, target.Selector)
			if err != nil {
				// TranslateMCPBackends reports this error on the backend status.
				return
			}
			for _, t := range selected {
				services[t.target] = t.service
				mcpTargets = append(mcpTargets, t.target)
			}
		}
	}
	winners, _ := dedupeMCPTargets(namespace, mcpTargets, services)
	for _, t := range winners {
		if svc := services[t]; svc != nil {
			add(utils.TypedNamespacedName{NamespacedName: config.NamespacedName(svc), Kind: wellknown.ServiceKind})
		}
	}
}

func appendLLMProviderBackendReferences(llm *agentgateway.LLMProvider, app func(ref gwv1.BackendObjectReference)) {
	if llm == nil || llm.Custom == nil || llm.Custom.BackendRef == nil {
		return
	}
	var group *gwv1.Group
	if llm.Custom.BackendRef.Group != nil {
		group = new(gwv1.Group(*llm.Custom.BackendRef.Group))
	}
	var kind *gwv1.Kind
	if llm.Custom.BackendRef.Kind != nil {
		kind = new(gwv1.Kind(*llm.Custom.BackendRef.Kind))
	}
	var port *gwv1.PortNumber
	if llm.Custom.BackendRef.Port != nil {
		port = new(*llm.Custom.BackendRef.Port)
	}
	app(gwv1.BackendObjectReference{Group: group, Kind: kind, Name: gwv1.ObjectName(llm.Custom.BackendRef.Name), Port: port})
}

// BuildAgwBackend translates a Backend to an AgwBackend
func BuildAgwBackend(
	ctx plugins.PolicyCtx,
	backend *agentgateway.AgentgatewayBackend,
) ([]*api.Backend, error) {
	errs := []error{}
	if owners := jwks.OwnersFromBackend(backend); len(owners) > 0 {
		ctx.JWKSOwner = &owners[0]
	}
	pols, err := TranslateBackendPolicies(ctx, backend.Namespace, backend.Spec.Policies)
	if err != nil {
		errs = append(errs, err)
	}

	if b := backend.Spec.Static; b != nil {
		sb := &api.StaticBackend{}
		switch {
		case b.UnixPath != nil:
			sb.UnixPath = *b.UnixPath
		default:
			sb.Host = b.Host
			sb.Port = b.Port
		}
		return []*api.Backend{{
			Key:  backend.Namespace + "/" + backend.Name,
			Name: plugins.ResourceName(backend),
			Kind: &api.Backend_Static{
				Static: sb,
			},
			InlinePolicies: pols,
		}}, errors.Join(errs...)
	}
	if b := backend.Spec.A2A; b != nil {
		sb := &api.StaticBackend{}
		sb.Host = b.Host
		sb.Port = b.Port
		a2aPolicy := &api.BackendPolicySpec{
			Kind: &api.BackendPolicySpec_A2A_{
				A2A: &api.BackendPolicySpec_A2A{},
			},
		}
		return []*api.Backend{{
			Key:  backend.Namespace + "/" + backend.Name,
			Name: plugins.ResourceName(backend),
			Kind: &api.Backend_Static{
				Static: sb,
			},
			InlinePolicies: append([]*api.BackendPolicySpec{a2aPolicy}, pols...),
		}}, errors.Join(errs...)
	}
	if b := backend.Spec.DynamicForwardProxy; b != nil {
		return []*api.Backend{{
			Key:  backend.Namespace + "/" + backend.Name,
			Name: plugins.ResourceName(backend),
			Kind: &api.Backend_Dynamic{
				Dynamic: &api.DynamicForwardProxy{},
			},
			InlinePolicies: pols,
		}}, errors.Join(errs...)
	}
	if b := backend.Spec.MCP; b != nil {
		be, err := TranslateMCPBackends(ctx, backend, pols)
		return be, errors.Join(append(errs, err)...)
	}
	if b := backend.Spec.AI; b != nil {
		be, err := translateAIBackends(ctx, backend, pols)
		if err != nil {
			return nil, errors.Join(append(errs, err)...)
		}
		return []*api.Backend{be}, errors.Join(errs...)
	}
	if b := backend.Spec.Aws; b != nil {
		be, err := translateAwsBackends(backend, pols)
		if err != nil {
			return nil, errors.Join(append(errs, err)...)
		}
		return be, errors.Join(errs...)
	}
	return nil, errors.Join(append(errs, errors.New("unknown backend"))...)
}

// backendDeprecations describes each deprecated field set on the backend, including on its LLM providers.
func backendDeprecations(backend *agentgateway.AgentgatewayBackend) []string {
	deprecations := plugins.BackendPolicyDeprecations(backend.Spec.Policies, "spec.policies")
	if backend.Spec.AI == nil {
		return deprecations
	}
	for i, group := range backend.Spec.AI.PriorityGroups {
		for j, provider := range group.Providers {
			if provider.Policies == nil || provider.Policies.AI == nil {
				continue
			}
			path := fmt.Sprintf("spec.ai.groups[%d].providers[%d].policies.ai.promptGuard", i, j)
			deprecations = append(deprecations, plugins.PromptGuardDeprecations(provider.Policies.AI.PromptGuard, path)...)
		}
	}
	return deprecations
}

func TranslateAgwBackend(
	ctx plugins.PolicyCtx,
	backend *agentgateway.AgentgatewayBackend,
	references plugins.ReferenceIndex,
) (*agentgateway.AgentgatewayBackendStatus, []agwir.AgwResource) {
	var results []agwir.AgwResource
	backends, err := BuildAgwBackend(ctx, backend)
	condition := metav1.Condition{
		Type:               "Accepted",
		Status:             metav1.ConditionTrue,
		Reason:             "Accepted",
		Message:            "Backend successfully accepted",
		ObservedGeneration: backend.Generation,
		LastTransitionTime: metav1.Now(),
	}
	if err != nil {
		logger.Error("failed to translate backend", "backend", backend.Name, "namespace", backend.Namespace, "err", err)
		condition.Message = reports.BoundConditionMessage(fmt.Sprintf("failed to translate backend: %v", err))
		condition.Reason = "PartiallyValid"
		// Policy translation can return usable output alongside diagnostics. Preserve
		// that output, including policies that enforce failure in the data plane.
		if len(backends) == 0 {
			condition.Status = metav1.ConditionFalse
			condition.Reason = "TranslationError"
		}
	}

	conditions := kstatus.UpdateConditionIfChanged(backend.Status.Conditions, condition)
	status := &agentgateway.AgentgatewayBackendStatus{
		Conditions: plugins.UpdateDeprecatedCondition(conditions, backend.Generation, backendDeprecations(backend)),
	}
	if len(backends) == 0 {
		return status, results
	}

	gtws := references.LookupGatewaysForBackend(ctx.Krt, utils.TypedNamespacedName{
		NamespacedName: config.NamespacedName(backend),
		Kind:           wellknown.AgentgatewayBackendGVK.Kind,
	})
	// handle all backends created as an MCPBackend backend may create multiple backends
	for gateway := range gtws {
		for _, backend := range backends {
			logger.Debug("creating backend", "backend", backend.Name)
			resourceWrapper := translator.ToResourceForGateway(gateway, &api.Resource{
				Kind: &api.Resource_Backend{
					Backend: backend,
				},
			})
			results = append(results, resourceWrapper)
		}
	}

	return status, results
}

func applyMCPTargetSettings(targets []*api.MCPTarget, target agentgateway.McpTargetSelector) error {
	for _, t := range targets {
		if target.Condition != nil {
			t.Condition = new(string(*target.Condition))
		}
		if lc := target.ListCache; lc != nil {
			t.ListCache = &api.MCPListCache{
				Ttl: durationpb.New(lc.TTL.Duration),
				Key: string(lc.Key),
			}
		}
	}
	if target.Condition != nil && !plugins.IsValidCELExpression(*target.Condition) {
		return fmt.Errorf("MCP target condition is not a valid CEL expression: %s", *target.Condition)
	}
	if lc := target.ListCache; lc != nil && !plugins.IsValidCELExpression(lc.Key) {
		return fmt.Errorf("MCP target listCache key is not a valid CEL expression: %s", lc.Key)
	}
	return nil
}

func TranslateMCPBackends(ctx plugins.PolicyCtx, be *agentgateway.AgentgatewayBackend, inlinePolicies []*api.BackendPolicySpec) ([]*api.Backend, error) {
	mcp := be.Spec.MCP
	var mcpTargets []*api.MCPTarget
	var backends []*api.Backend
	var errs []error
	serviceTargets := map[*api.MCPTarget]*corev1.Service{}
	for _, target := range mcp.Targets {
		start := len(mcpTargets)
		if s := target.Static; s != nil {
			if s.BackendRef != nil {
				serviceHostname, err := ResolveMCPBackendRefHost(ctx, be.Namespace, s.BackendRef)
				if err != nil {
					return nil, err
				}
				mcpTarget := &api.MCPTarget{
					Name: string(target.Name),
					Backend: &api.BackendReference{
						Kind: &api.BackendReference_Service_{
							Service: &api.BackendReference_Service{
								Hostname:  serviceHostname,
								Namespace: be.Namespace,
							},
						},
						Port: uint32(s.Port), //nolint:gosec // G115: validated by the CRD schema
					},
					Path: ptr.OrEmpty(s.Path),
				}

				switch ptr.OrEmpty(s.Protocol) {
				case agentgateway.MCPProtocolSSE:
					mcpTarget.Protocol = api.MCPTarget_SSE
				case agentgateway.MCPProtocolStreamableHTTP:
					mcpTarget.Protocol = api.MCPTarget_STREAMABLE_HTTP
				}

				mcpTargets = append(mcpTargets, mcpTarget)
				if err := applyMCPTargetSettings(mcpTargets[start:], target); err != nil {
					errs = append(errs, err)
				}
				continue
			}

			staticBackendRef := utils.InternalMCPStaticBackendName(be.Namespace, be.Name, string(target.Name))

			staticBackend := &api.Backend{
				Key:  staticBackendRef,
				Name: plugins.ResourceName(be),
				Kind: &api.Backend_Static{
					Static: &api.StaticBackend{
						Host: ptr.OrEmpty(s.Host),
						Port: s.Port,
					},
				},
			}

			if s.Policies != nil {
				polt, err := TranslateBackendPolicies(ctx, be.Namespace, &agentgateway.BackendFull{
					BackendSimple: *s.Policies,
				})
				if err != nil {
					logger.Error("failed to translate static MCP backend policies", "err", err)
					errs = append(errs, err)
				}
				staticBackend.InlinePolicies = polt
			}
			backends = append(backends, staticBackend)

			mcpTarget := &api.MCPTarget{
				Name: string(target.Name),
				Backend: &api.BackendReference{
					Kind: &api.BackendReference_Backend{
						Backend: staticBackendRef,
					},
				},
				Path: ptr.OrEmpty(s.Path),
			}

			switch ptr.OrEmpty(s.Protocol) {
			case agentgateway.MCPProtocolSSE:
				mcpTarget.Protocol = api.MCPTarget_SSE
			case agentgateway.MCPProtocolStreamableHTTP:
				mcpTarget.Protocol = api.MCPTarget_STREAMABLE_HTTP
			}

			mcpTargets = append(mcpTargets, mcpTarget)
		} else if s := target.Selector; s != nil {
			targets, err := TranslateMCPSelectorTargets(ctx, be.Namespace, target.Selector)
			if err != nil {
				return nil, err
			}
			for _, t := range targets {
				serviceTargets[t.target] = t.service
				mcpTargets = append(mcpTargets, t.target)
			}
		}
		if err := applyMCPTargetSettings(mcpTargets[start:], target); err != nil {
			errs = append(errs, err)
		}
	}
	mcpTargets, dedupeErrs := dedupeMCPTargets(be.Namespace, mcpTargets, serviceTargets)
	errs = append(errs, dedupeErrs...)
	// defaults to stateful session routing
	sessionRouting := api.MCPBackend_STATEFUL
	if mcp.SessionRouting == agentgateway.Stateless {
		sessionRouting = api.MCPBackend_STATELESS
	}
	failureMode := api.MCPBackend_FAIL_CLOSED
	if mcp.FailureMode == agentgateway.FailOpen {
		failureMode = api.MCPBackend_FAIL_OPEN
	}
	prefixMode := api.MCPBackend_CONDITIONAL
	switch mcp.PrefixMode {
	case agentgateway.PrefixAlways:
		prefixMode = api.MCPBackend_ALWAYS
	case agentgateway.PrefixNever:
		prefixMode = api.MCPBackend_NEVER
	}
	mcpBackend := &api.Backend{
		Key:  be.Namespace + "/" + be.Name,
		Name: plugins.ResourceName(be),
		Kind: &api.Backend_Mcp{
			Mcp: &api.MCPBackend{
				Targets:      mcpTargets,
				StatefulMode: sessionRouting,
				FailureMode:  failureMode,
				PrefixMode:   prefixMode,
			},
		},
		InlinePolicies: inlinePolicies,
	}
	backends = append(backends, mcpBackend)
	return backends, errors.Join(errs...)
}

func translateAIBackends(ctx plugins.PolicyCtx, be *agentgateway.AgentgatewayBackend, inlinePolicies []*api.BackendPolicySpec) (*api.Backend, error) {
	ai := be.Spec.AI
	var errs []error

	aiBackend := &api.AIBackend{}
	if llm := ai.LLM; llm != nil {
		provider, err := translateLLMProvider(ctx, be.Namespace, llm, utils.SingularLLMProviderSubBackendName)
		if err != nil {
			return nil, fmt.Errorf("failed to translate LLM provider: %w", err)
		}

		aiBackend.ProviderGroups = []*api.AIBackend_ProviderGroup{{
			Providers: []*api.AIBackend_Provider{provider},
		}}
	} else {
		for _, group := range ai.PriorityGroups {
			providerGroup := &api.AIBackend_ProviderGroup{}

			for _, provider := range group.Providers {
				tp, err := translateLLMProvider(ctx, be.Namespace, &provider.LLMProvider, string(provider.Name))
				if err != nil {
					return nil, fmt.Errorf("failed to translate LLM provider: %w", err)
				}
				pol, err := translateAIBackendPolicies(ctx, be.Namespace, provider.Policies)
				if err != nil {
					// TODO: bubble this up to a status message without blocking the entire Backend
					logger.Warn("failed to translate AI backend policies", "err", err)
				}
				tp.InlinePolicies = pol

				providerGroup.Providers = append(providerGroup.Providers, tp)
			}
			if len(providerGroup.Providers) > 0 {
				aiBackend.ProviderGroups = append(aiBackend.ProviderGroups, providerGroup)
			}
		}
	}

	backendName := utils.InternalBackendKey(be.Namespace, be.Name, "")
	backend := &api.Backend{
		Key:  backendName,
		Name: plugins.ResourceName(be),
		Kind: &api.Backend_Ai{
			Ai: aiBackend,
		},
		InlinePolicies: inlinePolicies,
	}

	return backend, errors.Join(errs...)
}

func TranslateBackendPolicies(
	ctx plugins.PolicyCtx,
	namespace string,
	policies *agentgateway.BackendFull,
) ([]*api.BackendPolicySpec, error) {
	if policies == nil {
		return nil, nil
	}
	return plugins.TranslateInlineBackendPolicy(ctx, namespace, policies)
}

func translateAIBackendPolicies(
	ctx plugins.PolicyCtx,
	namespace string, policies *agentgateway.BackendWithAI,
) ([]*api.BackendPolicySpec, error) {
	if policies == nil {
		return nil, nil
	}
	return TranslateBackendPolicies(ctx, namespace, &agentgateway.BackendFull{
		BackendSimple:  policies.BackendSimple,
		Authorization:  policies.Authorization,
		AI:             policies.AI,
		Transformation: policies.Transformation,
		Health:         policies.Health,
	})
}

func translateLLMProvider(ctx plugins.PolicyCtx, namespace string, llm *agentgateway.LLMProvider, providerName string) (*api.AIBackend_Provider, error) {
	provider := &api.AIBackend_Provider{
		Name: providerName,
	}

	if llm.Host != "" {
		provider.HostOverride = &api.AIBackend_HostOverride{
			Host: llm.Host,
			Port: ptr.NonEmptyOrDefault(llm.Port, 443), // Port is required when Host is set (CEL validated)
		}
	}

	if llm.Path != "" {
		provider.PathOverride = &llm.Path
	}

	if llm.PathPrefix != "" {
		provider.PathPrefix = &llm.PathPrefix
	}

	// Extract auth token and model based on provider
	if llm.OpenAI != nil {
		moderation, err := translateOpenAIInlineModeration(llm.OpenAI.Moderation)
		if err != nil {
			return nil, err
		}
		provider.Provider = &api.AIBackend_Provider_Openai{
			Openai: &api.AIBackend_OpenAI{
				Model:      llm.OpenAI.Model,
				Moderation: moderation,
			},
		}
	} else if llm.Copilot != nil {
		provider.Provider = &api.AIBackend_Provider_Copilot{
			Copilot: &api.AIBackend_Copilot{Model: llm.Copilot.Model},
		}
	} else if llm.AzureOpenAI != nil {
		resourceName, resourceType := parseAzureEndpoint(llm.AzureOpenAI.Endpoint)
		provider.Provider = &api.AIBackend_Provider_Azure{
			Azure: &api.AIBackend_Azure{
				ResourceName: resourceName,
				ResourceType: resourceType,
				Model:        llm.AzureOpenAI.DeploymentName,
				ApiVersion:   llm.AzureOpenAI.ApiVersion,
			},
		}
	} else if llm.Azure != nil {
		resourceType := api.AIBackend_OPEN_AI
		if llm.Azure.ResourceType == agentgateway.AzureResourceTypeFoundry {
			resourceType = api.AIBackend_FOUNDRY
		}
		provider.Provider = &api.AIBackend_Provider_Azure{
			Azure: &api.AIBackend_Azure{
				ResourceName: llm.Azure.ResourceName,
				ResourceType: resourceType,
				Model:        llm.Azure.Model,
				ApiVersion:   llm.Azure.ApiVersion,
				ProjectName:  llm.Azure.ProjectName,
			},
		}
	} else if llm.Databricks != nil {
		provider.Provider = &api.AIBackend_Provider_Databricks{
			Databricks: &api.AIBackend_Databricks{
				Workspace: llm.Databricks.Workspace,
				Model:     llm.Databricks.Model,
			},
		}
	} else if llm.Anthropic != nil {
		provider.Provider = &api.AIBackend_Provider_Anthropic{
			Anthropic: &api.AIBackend_Anthropic{
				Model: llm.Anthropic.Model,
			},
		}
	} else if llm.Gemini != nil {
		provider.Provider = &api.AIBackend_Provider_Gemini{
			Gemini: &api.AIBackend_Gemini{
				Model: llm.Gemini.Model,
			},
		}
	} else if llm.VertexAI != nil {
		// TODO: publisher?
		provider.Provider = &api.AIBackend_Provider_Vertex{
			Vertex: &api.AIBackend_Vertex{
				Region:    ptr.NonEmptyOrDefault(llm.VertexAI.Region, "global"),
				Model:     llm.VertexAI.Model,
				ProjectId: llm.VertexAI.ProjectId,
			},
		}
	} else if llm.Bedrock != nil {
		region := ptr.NonEmptyOrDefault(llm.Bedrock.Region, "us-east-1")
		var guardrailIdentifier, guardrailVersion *string
		if llm.Bedrock.Guardrail != nil {
			guardrailIdentifier = &llm.Bedrock.Guardrail.GuardrailIdentifier
			guardrailVersion = &llm.Bedrock.Guardrail.GuardrailVersion
		}

		provider.Provider = &api.AIBackend_Provider_Bedrock{
			Bedrock: &api.AIBackend_Bedrock{
				Model:               llm.Bedrock.Model,
				Region:              region,
				GuardrailIdentifier: guardrailIdentifier,
				GuardrailVersion:    guardrailVersion,
				EndpointPreference:  translator.TranslateBedrockEndpointPreference(llm.Bedrock.EndpointPreference),
			},
		}
	} else if llm.Custom != nil {
		formats, err := plugins.TranslateCustomProviderFormats(llm.Custom.Formats)
		if err != nil {
			return nil, err
		}
		provider.Provider = &api.AIBackend_Provider_Custom{
			Custom: &api.AIBackend_Custom{
				Formats:          formats,
				Model:            llm.Custom.Model,
				ProviderOverride: llm.Custom.ProviderOverride,
			},
		}
		if llm.Custom.BackendRef != nil {
			providerBackend, err := plugins.TranslateCustomProviderBackendRef(ctx.Krt, ctx.References.RouteBackend, namespace, *llm.Custom.BackendRef)
			if err != nil {
				return nil, err
			}
			provider.ProviderBackend = providerBackend
		}
	} else {
		return nil, fmt.Errorf("no supported LLM provider configured")
	}

	return provider, nil
}

const defaultOpenAIInlineModerationModel = "omni-moderation-latest"

func translateOpenAIInlineModeration(m *agentgateway.OpenAIInlineModeration) (*api.AIBackend_OpenAI_Moderation, error) {
	if m == nil {
		return nil, nil
	}
	policy, err := translateOpenAIInlineModerationPolicy(m.Policy)
	if err != nil {
		return nil, err
	}
	model := m.Model
	if model == "" {
		model = defaultOpenAIInlineModerationModel
	}
	return &api.AIBackend_OpenAI_Moderation{
		Model:  model,
		Policy: policy,
	}, nil
}

func translateOpenAIInlineModerationPolicy(p *agentgateway.OpenAIInlineModerationPolicy) (*api.AIBackend_OpenAI_ModerationPolicy, error) {
	if p == nil {
		return nil, nil
	}
	input, err := translateOpenAIInlineModerationConfig(p.Input)
	if err != nil {
		return nil, err
	}
	output, err := translateOpenAIInlineModerationConfig(p.Output)
	if err != nil {
		return nil, err
	}
	return &api.AIBackend_OpenAI_ModerationPolicy{
		Input:  input,
		Output: output,
	}, nil
}

func translateOpenAIInlineModerationConfig(c *agentgateway.OpenAIInlineModerationConfig) (*api.AIBackend_OpenAI_ModerationConfig, error) {
	if c == nil {
		return nil, nil
	}
	var mode api.AIBackend_OpenAI_ModerationMode
	switch c.Mode {
	case agentgateway.OpenAIInlineModerationModeScore:
		mode = api.AIBackend_OpenAI_MODERATION_MODE_SCORE
	case agentgateway.OpenAIInlineModerationModeBlock:
		mode = api.AIBackend_OpenAI_MODERATION_MODE_BLOCK
	default:
		return nil, fmt.Errorf("unknown OpenAI inline moderation mode %q", c.Mode)
	}
	return &api.AIBackend_OpenAI_ModerationConfig{
		Mode: mode,
	}, nil
}

func translateAwsBackends(
	be *agentgateway.AgentgatewayBackend,
	inlinePolicies []*api.BackendPolicySpec,
) ([]*api.Backend, error) {
	aws := be.Spec.Aws
	if aws == nil || aws.AgentCore == nil {
		return nil, errors.New("AwsBackend: agentCore is required")
	}
	ac := aws.AgentCore
	awsBackend := &api.AwsBackend{
		Service: &api.AwsBackend_AgentCore{
			AgentCore: &api.AwsAgentCoreBackend{
				AgentRuntimeArn: ac.AgentRuntimeArn,
				Qualifier:       ac.Qualifier,
			},
		},
	}
	return []*api.Backend{{
		Key:  be.Namespace + "/" + be.Name,
		Name: plugins.ResourceName(be),
		Kind: &api.Backend_Aws{
			Aws: awsBackend,
		},
		InlinePolicies: inlinePolicies,
	}}, nil
}

func toMCPProtocol(appProtocol string) api.MCPTarget_Protocol {
	switch appProtocol {
	case mcpProtocol, mcpProtocolLegacy:
		return api.MCPTarget_STREAMABLE_HTTP

	case mcpProtocolSSE, mcpProtocolSSELegacy:
		return api.MCPTarget_SSE

	default:
		// should never happen since this function is only invoked for valid MCPBackend protocols
		return api.MCPTarget_UNDEFINED
	}
}

// parseAzureEndpoint extracts the resource name and resource type from a full
// Azure endpoint host string (e.g. "my-resource.openai.azure.com").
//
// For Foundry endpoints the host is "{resourceName}.services.ai.azure.com".
// The Azure portal's legacy template generates resource names that end in
// "-resource" (e.g. "myproject-resource"), which is part of the user's
// resource name — NOT part of the hostname suffix. This parser must not
// strip "-resource", or round-trip parsing would lose the suffix the user
// configured.
func parseAzureEndpoint(endpoint string) (string, api.AIBackend_AzureResourceType) {
	if name, ok := strings.CutSuffix(endpoint, ".openai.azure.com"); ok {
		return name, api.AIBackend_OPEN_AI
	}
	if name, ok := strings.CutSuffix(endpoint, ".services.ai.azure.com"); ok {
		return name, api.AIBackend_FOUNDRY
	}
	// Fallback: treat the whole endpoint as the resource name with OpenAI type.
	return endpoint, api.AIBackend_OPEN_AI
}
