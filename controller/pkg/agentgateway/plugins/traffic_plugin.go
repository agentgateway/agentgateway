package plugins

import (
	"bytes"
	"cmp"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"net"
	"net/url"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/cespare/xxhash/v2"
	"github.com/google/cel-go/cel"
	lru "github.com/hashicorp/golang-lru/v2"
	"google.golang.org/protobuf/types/known/durationpb"
	"google.golang.org/protobuf/types/known/structpb"
	"istio.io/istio/pkg/config"
	"istio.io/istio/pkg/kube/controllers"
	"istio.io/istio/pkg/kube/krt"
	"istio.io/istio/pkg/maps"
	"istio.io/istio/pkg/ptr"
	"istio.io/istio/pkg/slices"
	"istio.io/istio/pkg/util/protomarshal"
	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/jwks"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/logging"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/reporter"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

const (
	extauthPolicySuffix            = ":extauth"
	extprocPolicySuffix            = ":extproc"
	rbacPolicySuffix               = ":rbac"
	localRateLimitPolicySuffix     = ":rl-local"
	concurrencyLimitPolicySuffix   = ":concurrency"
	globalRateLimitPolicySuffix    = ":rl-global"
	transformationPolicySuffix     = ":transformation"
	csrfPolicySuffix               = ":csrf"
	corsPolicySuffix               = ":cors"
	headerModifierPolicySuffix     = ":header-modifier"
	respHeaderModifierPolicySuffix = ":resp-header-modifier"
	hostnameRewritePolicySuffix    = ":hostname-rewrite"
	retryPolicySuffix              = ":retry"
	timeoutPolicySuffix            = ":timeout"
	delayPolicySuffix              = ":delay"
	jwtPolicySuffix                = ":jwt"
	oidcPolicySuffix               = ":oidc"
	basicAuthPolicySuffix          = ":basicauth"
	apiKeyPolicySuffix             = ":apikeyauth" //nolint:gosec
	directResponseSuffix           = ":direct-response"
	bufferSuffix                   = ":buffer"
	compressionSuffix              = ":compression"
)

var logger = logging.New("agentgateway/plugins")

// Shared CEL environment for expression validation
var celEnv *cel.Env

var celValidationCache *lru.Cache[uint64, bool]

func init() {
	var err error
	celValidationCache, err = lru.New[uint64, bool](1024)
	if err != nil {
		panic(err)
	}
	celEnv, err = cel.NewEnv()
	if err != nil {
		logger.Error("failed to create CEL environment", "error", err)
		// Optionally, set celEnv to a default or nil value
		celEnv = nil // or some default configuration
	}
}

// ConvertStatusCollection converts the specific TrafficPolicy status collection
// to the generic controllers.Object status collection expected by the interface
func ConvertStatusCollection[T controllers.Object, S any](
	col krt.Collection[krt.ObjectWithStatus[T, S]],
	toOptions func(string) []krt.CollectionOption,
	originalName string,
) krt.StatusCollection[controllers.Object, any] {
	return krt.MapCollection(col, func(item krt.ObjectWithStatus[T, S]) krt.ObjectWithStatus[controllers.Object, any] {
		return krt.ObjectWithStatus[controllers.Object, any]{
			Obj:    controllers.Object(item.Obj),
			Status: item.Status,
		}
	}, toOptions(originalName+"/mapped")...)
}

// NewAgentPlugin creates a new AgentgatewayPolicy plugin
func NewAgentPlugin(agw *AgwCollections, resolver remotehttp.Resolver, jwksLookup jwks.Lookup, credentialResolver kubeutils.CredentialResolver) AgwPlugin {
	return AgwPlugin{
		ContributesPolicies: map[schema.GroupKind]PolicyPlugin{
			wellknown.AgentgatewayPolicyGVK.GroupKind(): {
				Build: func(input PolicyPluginInput) (krt.StatusCollection[controllers.Object, any], krt.Collection[AgwPolicy]) {
					policyStatusCol, policyCol := krt.NewStatusManyCollection(agw.AgentgatewayPolicies, func(krtctx krt.HandlerContext, policyCR *agentgateway.AgentgatewayPolicy) (
						*gwv1.PolicyStatus,
						[]AgwPolicy,
					) {
						return TranslateAgentgatewayPolicy(krtctx, policyCR, agw, input.References, input.Grants, resolver, jwksLookup, credentialResolver)
					}, agw.KrtOpts.ToOptions("policies/Agentgateway")...)
					return ConvertStatusCollection(policyStatusCol, agw.KrtOpts.ToOptions, "policies/Agentgateway"), policyCol
				},
				BuildReferences: func(input PolicyPluginInput) krt.Collection[*PolicyAttachment] {
					return krt.NewManyCollection(agw.AgentgatewayPolicies, func(ctx krt.HandlerContext, policy *agentgateway.AgentgatewayPolicy) []*PolicyAttachment {
						return BackendReferencesFromPolicy(ctx, policy, input.References, agw, input.Grants)
					}, agw.KrtOpts.ToOptions("references/AgentgatewayPolicyAttachments")...)
				},
			},
		},
	}
}

type PolicyCtx struct {
	Krt         krt.HandlerContext
	Collections *AgwCollections
	References  ReferenceIndex
	Grants      ReferenceGrantChecker
	SourceGVK   schema.GroupVersionKind
	Resolver    remotehttp.Resolver
	JWKSLookup  jwks.Lookup
	// Inline backend policies use the backend's JWKS owner.
	JWKSOwner *jwks.RemoteJwksOwner

	// CredentialResolver resolves credential refs: the built-in Secret resolver
	// in OSS, or an injected resolver (which may itself be a chain). Access it
	// through ResolveCredentialRef, which is nil-safe.
	CredentialResolver kubeutils.CredentialResolver

	// RouteBackend resolves references emitted by route-like resources that
	// inline backend policies without participating in policy attachment.
	RouteBackend RouteBackendResolver
}

// PolicySourceGVK returns the Kubernetes kind that should be used as the
// ReferenceGrant "from" kind for backend refs emitted while translating this
// policy.
func (ctx PolicyCtx) PolicySourceGVK() schema.GroupVersionKind {
	if ctx.SourceGVK == (schema.GroupVersionKind{}) {
		return wellknown.AgentgatewayPolicyGVK
	}
	return ctx.SourceGVK
}

// ResolveCredentialRef applies the context's credential resolver.
func (ctx PolicyCtx) ResolveCredentialRef(ref agentgateway.LocalSecretObjectRef, namespace string) (map[string][]byte, error) {
	if ctx.CredentialResolver == nil {
		return nil, errors.New("secret credential resolver is not configured")
	}
	return ctx.CredentialResolver.ResolveCredentialRef(ctx.Krt, ref, namespace)
}

// ResolveCredentialKeyRef resolves a credential ref and returns the key to read,
// using defaultKey when the ref does not override it.
func (ctx PolicyCtx) ResolveCredentialKeyRef(ref agentgateway.LocalSecretKeyRef, namespace, defaultKey string) (map[string][]byte, string, error) {
	key := defaultKey
	if ref.Key != nil && *ref.Key != "" {
		key = *ref.Key
	}
	data, err := ctx.ResolveCredentialRef(ref.ObjectRef(), namespace)
	return data, key, err
}

type ResolvedTarget struct {
	AgentgatewayTarget *api.PolicyTarget
	GatewayTargets     []types.NamespacedName
	AncestorRefs       []gwv1.ParentReference
	AttachmentError    string
}

// TranslateAgentgatewayPolicy generates policies for a single traffic policy
func TranslateAgentgatewayPolicy(
	ctx krt.HandlerContext,
	policy *agentgateway.AgentgatewayPolicy,
	agw *AgwCollections,
	references ReferenceIndex,
	grants ReferenceGrantChecker,
	resolver remotehttp.Resolver,
	jwksLookup jwks.Lookup,
	credentialResolver kubeutils.CredentialResolver,
) (*gwv1.PolicyStatus, []AgwPolicy) {
	var agwPolicies []AgwPolicy
	existingStatus := policy.Status.DeepCopy()

	pctx := PolicyCtx{
		Krt:                ctx,
		Collections:        agw,
		References:         references,
		Grants:             grants,
		SourceGVK:          wellknown.AgentgatewayPolicyGVK,
		Resolver:           resolver,
		JWKSLookup:         jwksLookup,
		CredentialResolver: credentialResolver,
	}
	var ancestors []gwv1.PolicyAncestorStatus
	var attachmentErrors []string
	// TODO: add selectors
	baseTranslatedPolicies, baseErr := TranslatePolicyToAgw(pctx, policy)
	baseConds := PolicyConditionMap(baseErr, len(baseTranslatedPolicies) > 0)
	controller := gwv1.GatewayController(agw.ControllerName)

	processTarget := func(name gwv1.ObjectName, targetNamespace string, gk schema.GroupKind, policyTargets []*api.PolicyTarget, targetErr error) {
		if len(policyTargets) == 0 {
			logger.Warn("unsupported target kind", "kind", gk.Kind, "policy", policy.Name)
			return
		}

		targetObject := utils.TypedNamespacedName{
			Namespace: targetNamespace, Name: string(name),
			Kind: gk.Kind,
		}

		if gk.Kind == wellknown.GatewayGVK.Kind {
			if attachmentErr := unmanagedGatewayTarget(ctx, agw, targetObject.NamespacedName); attachmentErr != "" {
				attachmentErrors = append(attachmentErrors, attachmentErr)
				return
			}
		}

		for _, policyTarget := range policyTargets {
			// For backend-like targets, skip gateway resolution when the target doesn't resolve.
			// A missing backend could still resolve via PolicyAttachments if another backend
			// chain happens to reference the same name, which would push config for a phantom target.
			// Gateway/route targets use direct lookup (no PolicyAttachments), so they're safe.
			var gatewayTargets []types.NamespacedName
			if !IsBackendLikeTarget(policyTarget) || targetErr == nil {
				gatewayTargets = references.LookupGatewaysForPolicyTarget(ctx, targetObject, policyTarget).UnsortedList()
				translatedPolicies := ClonePoliciesForTarget(baseTranslatedPolicies, policyTarget)
				for _, translatedPolicy := range translatedPolicies {
					for _, gatewayTarget := range gatewayTargets {
						agwPolicies = append(agwPolicies, AgwPolicy{
							Gateway: new(gatewayTarget),
							Policy:  translatedPolicy,
						})
					}
				}
			}

			ancestorRefs, attachmentErr := resolvePolicyAncestorRefs(targetNamespace, targetObject, gatewayTargets, targetErr)
			if attachmentErr != "" {
				attachmentErrors = append(attachmentErrors, attachmentErr)
			}

			for _, ar := range ancestorRefs {
				// A policy should report at most one status per Gateway parent, even if multiple
				// targetRefs/targetSelectors resolve to the same Gateway.
				if slices.IndexFunc(ancestors, func(existing gwv1.PolicyAncestorStatus) bool {
					return existing.ControllerName == controller && ParentRefEquals(existing.AncestorRef, ar)
				}) != -1 {
					continue
				}
				ancestors = append(ancestors, SetAncestorStatus(ar, existingStatus, policy.Generation, baseConds, controller))
			}
		}
	}

	type targetKey struct {
		Group       string
		Kind        string
		Name        string
		Namespace   string
		SectionName string
		Port        int32
	}
	seen := make(map[targetKey]struct{})
	tryProcessTarget := func(gk schema.GroupKind, name gwv1.ObjectName, sectionName *gwv1.SectionName, port *gwv1.PortNumber, targetNamespace string) {
		section := ""
		if sectionName != nil {
			section = string(*sectionName)
		}
		var portNum int32
		if port != nil {
			portNum = *port
		}
		key := targetKey{Group: gk.Group, Kind: gk.Kind, Name: string(name), Namespace: targetNamespace, SectionName: section, Port: portNum}
		if _, ok := seen[key]; ok {
			return
		}
		seen[key] = struct{}{}
		policyTargets, targetErr := references.PolicyTarget(ctx, targetNamespace, name, gk, sectionName, port)
		processTarget(name, targetNamespace, gk, policyTargets, targetErr)
	}

	for _, target := range policy.Spec.TargetRefs {
		gk := schema.GroupKind{Group: string(target.Group), Kind: string(target.Kind)}
		tryProcessTarget(gk, target.Name, target.SectionName, target.Port, policy.Namespace)
	}
	for _, selector := range policy.Spec.TargetSelectors {
		gk := schema.GroupKind{Group: string(selector.Group), Kind: string(selector.Kind)}
		targets := references.PolicyTargetsBySelector(ctx, policy.Namespace, selector)
		if len(targets) == 0 {
			attachmentErrors = append(attachmentErrors, fmt.Sprintf("Policy is not attached: no %s matching selector found in namespace %s", gk.Kind, policy.Namespace))
		}
		for _, target := range targets {
			processTarget(target.Name, target.Namespace, gk, target.PolicyTargets, target.TargetErr)
		}
	}

	if len(attachmentErrors) > 0 {
		logger.Warn("failed to resolve one or more ancestor refs", "errors", attachmentErrors)
		ancestors = append(ancestors, SetAncestorStatus(gwv1.ParentReference{
			Group: new(gwv1.Group(wellknown.AgentgatewayPolicyGVK.Group)),
			Name:  "StatusSummary",
		}, existingStatus, policy.Generation, attachmentErrorConditionMap(baseConds, attachmentErrors), controller))
	}

	deprecations := BackendPolicyDeprecations(policy.Spec.Backend, "spec.backend")
	for i := range ancestors {
		ancestors[i].Conditions = UpdateDeprecatedCondition(ancestors[i].Conditions, policy.Generation, deprecations)
	}

	// Sort only our new entries. MergeAncestors keeps existing entries in place, matching the order the status
	// syncer writes, so a re-sort of the whole list would make desired and live status differ without a change.
	slices.SortStableFunc(ancestors, func(a, b gwv1.PolicyAncestorStatus) int {
		return strings.Compare(reports.ParentString(a.AncestorRef), reports.ParentString(b.AncestorRef))
	})
	status := gwv1.PolicyStatus{
		Ancestors: MergeAncestors(agw.ControllerName, existingStatus.Ancestors, ancestors),
	}

	return &status, agwPolicies
}

func PolicyConditionMap(err error, hasTranslatedPolicies bool) map[string]*Condition {
	conds := map[string]*Condition{}
	if err != nil {
		// An unsupported backendRef kind can never resolve, so reject the policy rather than
		// reporting it as accepted. Other errors may still leave a usable policy (partial validity).
		var backendErr *BackendReferenceError
		invalidKind := errors.As(err, &backendErr) && backendErr.Reason == BackendReferenceErrorReasonInvalidKind
		// If we produced some policies alongside errors, treat as partial validity
		if hasTranslatedPolicies && !invalidKind {
			conds[agentgateway.PolicyConditionAccepted] = &Condition{
				Status:  metav1.ConditionTrue,
				Reason:  agentgateway.PolicyReasonPartiallyValid,
				Message: err.Error(),
			}
			// The translated part is attached and enforced.
			conds[agentgateway.PolicyConditionAttached] = &Condition{
				Status:  metav1.ConditionTrue,
				Reason:  agentgateway.PolicyReasonAttached,
				Message: reporter.PolicyAttachedMsg,
			}
		} else {
			// No policies produced and error present -> invalid
			conds[agentgateway.PolicyConditionAccepted] = &Condition{
				Status:  metav1.ConditionFalse,
				Reason:  agentgateway.PolicyReasonInvalid,
				Message: err.Error(),
			}
			conds[agentgateway.PolicyConditionAttached] = &Condition{
				Status:  metav1.ConditionFalse,
				Reason:  agentgateway.PolicyReasonPending,
				Message: "Policy is not attached due to invalid status",
			}
		}
	} else {
		// Check for partial validity
		// Build success conditions per ancestor
		conds[agentgateway.PolicyConditionAccepted] = &Condition{
			Status:  metav1.ConditionTrue,
			Reason:  agentgateway.PolicyReasonValid,
			Message: reporter.PolicyAcceptedMsg,
		}
		conds[agentgateway.PolicyConditionAttached] = &Condition{
			Status:  metav1.ConditionTrue,
			Reason:  agentgateway.PolicyReasonAttached,
			Message: reporter.PolicyAttachedMsg,
		}
	}
	return conds
}

func attachmentErrorConditionMap(baseConds map[string]*Condition, attachmentErrors []string) map[string]*Condition {
	conds := maps.Clone(baseConds)
	conds[agentgateway.PolicyConditionAttached] = &Condition{
		Status:  metav1.ConditionFalse,
		Reason:  agentgateway.PolicyReasonPending,
		Message: strings.Join(attachmentErrors, "\n"),
	}
	return conds
}

func resolvePolicyAncestorRefs(
	policyNamespace string,
	targetObject utils.TypedNamespacedName,
	gatewayTargets []types.NamespacedName,
	targetErr error,
) ([]gwv1.ParentReference, string) {
	if targetErr != nil {
		return nil, fmt.Sprintf("Policy is not attached: %v", targetErr)
	}

	if len(gatewayTargets) == 0 {
		return nil, fmt.Sprintf("Policy is not attached: %s %s/%s is not attached to any Gateway", targetObject.Kind, policyNamespace, targetObject.Name)
	}

	refs := make([]gwv1.ParentReference, 0, len(gatewayTargets))
	for _, gatewayTarget := range gatewayTargets {
		refs = append(refs, gwv1.ParentReference{
			Name:      gwv1.ObjectName(gatewayTarget.Name),
			Namespace: new(gwv1.Namespace(gatewayTarget.Namespace)),
			Group:     new(gwv1.Group(wellknown.GatewayGVK.Group)),
			Kind:      new(gwv1.Kind(wellknown.GatewayGVK.Kind)),
		})
	}
	slices.SortStableFunc(refs, func(a, b gwv1.ParentReference) int {
		return strings.Compare(reports.ParentString(a), reports.ParentString(b))
	})
	return refs, ""
}

// unmanagedGatewayTarget returns an attachment error when the Gateway is not managed by this controller.
func unmanagedGatewayTarget(ctx krt.HandlerContext, agw *AgwCollections, gateway types.NamespacedName) string {
	gw := krtutil.FetchOneSpec(ctx, agw.Gateways, func(gw *gwv1.Gateway) gwv1.ObjectName {
		return gw.Spec.GatewayClassName
	}, krt.FilterKey(gateway.String()))
	if gw == nil {
		return ""
	}
	gc := ptr.Flatten(krt.FetchOne(ctx, agw.GatewayClasses, krt.FilterKey(string(gw.Spec))))
	if gc == nil {
		return fmt.Sprintf("Policy is not attached: Gateway %s/%s references GatewayClass %q, which was not found", gateway.Namespace, gateway.Name, gw.Spec)
	}
	if string(gc.Spec.ControllerName) != agw.ControllerName {
		return fmt.Sprintf("Policy is not attached: Gateway %s/%s uses GatewayClass %q, which is managed by controller %q", gateway.Namespace, gateway.Name, gc.Name, gc.Spec.ControllerName)
	}
	return ""
}

// TranslatePolicyToAgw converts a TrafficPolicy to agentgateway Policy resources
func TranslatePolicyToAgw(
	ctx PolicyCtx,
	policy *agentgateway.AgentgatewayPolicy,
) ([]*api.Policy, error) {
	agwPolicies := make([]*api.Policy, 0)
	var errs []error

	frontend, err := translateFrontendPolicyToAgw(ctx, policy)
	agwPolicies = append(agwPolicies, frontend...)
	if err != nil {
		errs = append(errs, err)
	}

	traffic, err := translateTrafficPolicyToAgw(ctx, policy)
	agwPolicies = append(agwPolicies, traffic...)
	if err != nil {
		errs = append(errs, err)
	}

	backend, err := translateBackendPolicyToAgw(ctx, policy)
	agwPolicies = append(agwPolicies, backend...)
	if err != nil {
		errs = append(errs, err)
	}
	for _, p := range agwPolicies {
		if p != nil {
			p.CreationTimestamp = max(policy.CreationTimestamp.Unix(), 0)
		}
	}

	return agwPolicies, errors.Join(errs...)
}

func ClonePoliciesForTarget(base []*api.Policy, policyTarget *api.PolicyTarget) []*api.Policy {
	if len(base) == 0 {
		return nil
	}
	out := make([]*api.Policy, 0, len(base))
	for _, p := range base {
		clone := protomarshal.ShallowClone(p)
		clone.Key += attachmentName(policyTarget)
		clone.Target = policyTarget
		out = append(out, clone)
	}
	return out
}

func logPolicyError(name string, err error) {
	if jwks.IsMissingKeyset(err) {
		logger.Info("waiting for JWKS", "policy", name, "error", err)
		return
	}
	logger.Error("error processing policy", "policy", name, "error", err)
}

func translateTrafficPolicyToAgw(
	ctx PolicyCtx,
	policy *agentgateway.AgentgatewayPolicy,
) ([]*api.Policy, error) {
	traffic := policy.Spec.Traffic
	if traffic == nil {
		return nil, nil
	}

	agwPolicies := make([]*api.Policy, 0)
	var errs []error

	// Generate a base policy name from the TrafficPolicy reference
	basePolicyName := getTrafficPolicyName(policy.Namespace, policy.Name)
	policyName := config.NamespacedName(policy)
	inheritance := translatePolicyInheritance(policy.Spec.Strategy)

	appendPolicy := func(kind string) func(*api.Policy, error) {
		return func(p *api.Policy, err error) {
			if err != nil {
				name := fmt.Sprintf("%s %s", kind, policyName)
				logPolicyError(name, err)
				errs = append(errs, err)
			}
			if p != nil {
				p.Inheritance = inheritance
				agwPolicies = append(agwPolicies, p)
			}
		}
	}

	appendPolicies := func(kind string) func([]*api.Policy, error) {
		return func(policies []*api.Policy, err error) {
			if err != nil {
				name := fmt.Sprintf("%s %s", kind, policyName)
				logPolicyError(name, err)
				errs = append(errs, err)
			}
			for _, p := range policies {
				if p != nil {
					p.Inheritance = inheritance
				}
			}
			agwPolicies = append(agwPolicies, policies...)
		}
	}

	// Convert ExtAuth policy if present
	if traffic.ExtAuth != nil {
		appendPolicy("extAuth")(processConditional(
			traffic.ExtAuth,
			processExtAuthPolicy,
			extauthPolicySuffix,
			ctx,
			traffic.Phase,
			basePolicyName,
			policyName,
		))
	}

	// Convert ExtProc policy if present
	if traffic.ExtProc != nil {
		appendPolicy("extProc")(processConditional(
			traffic.ExtProc,
			processExtProcTraffic,
			extprocPolicySuffix,
			ctx,
			traffic.Phase,
			basePolicyName,
			policyName,
		))
	}

	// Convert Authorization policy if present
	if traffic.Authorization != nil {
		appendPolicy("authorization")(processAuthorizationPolicy(traffic.Authorization, traffic.Phase, basePolicyName, policyName))
	}

	// Process RateLimit policies if present
	if traffic.RateLimit != nil {
		appendPolicies("rateLimit")(processRateLimitPolicy(ctx, traffic.RateLimit, traffic.Phase, basePolicyName, policyName))
	}

	// Process transformation policies if present
	if traffic.Transformation != nil {
		appendPolicy("transformation")(processConditional(
			traffic.Transformation,
			processTransformationTraffic,
			transformationPolicySuffix,
			ctx,
			traffic.Phase,
			basePolicyName,
			policyName,
		))
	}

	// Process CSRF policies if present
	if traffic.Csrf != nil {
		appendPolicy("csrf")(processCSRFPolicy(traffic.Csrf, basePolicyName, policyName), nil)
	}

	if traffic.Cors != nil {
		appendPolicy("cors")(processCorsPolicy(traffic.Cors, traffic.Phase, basePolicyName, policyName), nil)
	}

	if traffic.HeaderModifiers != nil {
		appendPolicies("headerModifiers")(processHeaderModifierPolicy(traffic.HeaderModifiers, basePolicyName, policyName), nil)
	}

	if traffic.HostnameRewrite != nil {
		appendPolicy("hostnameRewrite")(processHostnameRewritePolicy(traffic.HostnameRewrite, basePolicyName, policyName), nil)
	}

	if traffic.Timeouts != nil {
		appendPolicy("timeouts")(processTimeoutPolicy(traffic.Timeouts, basePolicyName, policyName), nil)
	}

	if traffic.Retry != nil {
		appendPolicy("retry")(processRetriesPolicy(traffic.Retry, basePolicyName, policyName))
	}

	if traffic.Delay != nil {
		appendPolicy("delay")(processDelayPolicy(traffic.Delay, basePolicyName, policyName))
	}

	if traffic.DirectResponse != nil {
		appendPolicy("directResponse")(processConditional(
			traffic.DirectResponse,
			processDirectResponseTraffic,
			directResponseSuffix,
			ctx,
			traffic.Phase,
			basePolicyName,
			policyName,
		))
	}

	if traffic.Buffer != nil {
		appendPolicy("buffer")(processBufferPolicy(traffic.Buffer, basePolicyName, policyName))
	}

	if traffic.Compression != nil {
		appendPolicy("compression")(processCompressionPolicy(traffic.Compression, basePolicyName, policyName))
	}

	if traffic.JWTAuthentication != nil {
		appendPolicy("jwtAuthentication")(processJWTAuthenticationPolicy(ctx, traffic.JWTAuthentication, traffic.Phase, basePolicyName, policyName))
	}

	if traffic.OIDC != nil {
		appendPolicy("oidc")(processOIDCPolicy(ctx, traffic.OIDC, traffic.Phase, basePolicyName, policyName))
	}

	if traffic.APIKeyAuthentication != nil {
		appendPolicy("apiKeyAuthentication")(processAPIKeyAuthenticationPolicy(ctx, traffic.APIKeyAuthentication, traffic.Phase, basePolicyName, policyName))
	}

	if traffic.BasicAuthentication != nil {
		appendPolicy("basicAuthentication")(processBasicAuthenticationPolicy(ctx, traffic.BasicAuthentication, traffic.Phase, basePolicyName, policyName))
	}
	return agwPolicies, errors.Join(errs...)
}

func bufferBodyFailureMode(mode agentgateway.FailureMode) api.TrafficPolicySpec_Buffer_FailureMode {
	if mode == agentgateway.FailOpen {
		return api.TrafficPolicySpec_Buffer_FAIL_OPEN
	}
	return api.TrafficPolicySpec_Buffer_FAIL_CLOSED
}

func translateBufferBody(b *agentgateway.BufferBody) *api.TrafficPolicySpec_Buffer_BufferBody {
	bBody := &api.TrafficPolicySpec_Buffer_BufferBody{}
	if b != nil {
		if v := b.MaxBytes; v != nil {
			bBody.MaxBytes = quantityUint32(v)
		}
		bBody.FailureMode = bufferBodyFailureMode(b.FailureMode)
		return bBody
	}

	return nil
}

func processBufferPolicy(buffer *agentgateway.Buffer, basePolicyName string, policyName types.NamespacedName) (*api.Policy, error) {
	var errs []error
	translatedBuffer := &api.TrafficPolicySpec_Buffer{}
	translatedBuffer.Request = translateBufferBody(buffer.Request)
	translatedBuffer.Response = translateBufferBody(buffer.Response)

	bufferPolicy := &api.Policy{
		Key:  basePolicyName + bufferSuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policyName),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Buffer_{
					Buffer: translatedBuffer,
				},
			},
		},
	}

	logger.Debug("generated Buffer policy",
		"policy", basePolicyName,
		"agentgateway_policy", bufferPolicy.Name)

	return bufferPolicy, errors.Join(errs...)
}

func translateCompressionAlgorithms(algorithms []agentgateway.CompressionAlgorithm) ([]api.TrafficPolicySpec_Compression_Algorithm, error) {
	if len(algorithms) == 0 {
		return []api.TrafficPolicySpec_Compression_Algorithm{api.TrafficPolicySpec_Compression_GZIP}, nil
	}
	out := make([]api.TrafficPolicySpec_Compression_Algorithm, 0, len(algorithms))
	for _, a := range algorithms {
		switch a {
		case agentgateway.CompressionAlgorithmGzip:
			out = append(out, api.TrafficPolicySpec_Compression_GZIP)
		case agentgateway.CompressionAlgorithmBrotli:
			out = append(out, api.TrafficPolicySpec_Compression_BROTLI)
		case agentgateway.CompressionAlgorithmDeflate:
			out = append(out, api.TrafficPolicySpec_Compression_DEFLATE)
		case agentgateway.CompressionAlgorithmZstd:
			out = append(out, api.TrafficPolicySpec_Compression_ZSTD)
		default:
			return nil, fmt.Errorf("unknown compression algorithm %q", a)
		}
	}
	return out, nil
}

func processCompressionPolicy(compression *agentgateway.Compression, basePolicyName string, policyName types.NamespacedName) (*api.Policy, error) {
	translated := &api.TrafficPolicySpec_Compression{}
	if r := compression.Response; r != nil {
		translated.Response = &api.TrafficPolicySpec_Compression_Response{}
		if c := r.Compress; c != nil {
			algorithms, err := translateCompressionAlgorithms(c.Algorithms)
			if err != nil {
				return nil, err
			}
			translated.Response.Compress = &api.TrafficPolicySpec_Compression_ResponseCompression{Algorithms: algorithms}
		}
	}
	if r := compression.Request; r != nil {
		translated.Request = &api.TrafficPolicySpec_Compression_Request{}
		if d := r.Decompress; d != nil {
			algorithms, err := translateCompressionAlgorithms(d.Algorithms)
			if err != nil {
				return nil, err
			}
			translated.Request.Decompress = &api.TrafficPolicySpec_Compression_RequestDecompression{Algorithms: algorithms}
		}
	}
	return &api.Policy{
		Key:  basePolicyName + compressionSuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policyName),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Compression_{
					Compression: translated,
				},
			},
		},
	}, nil
}

func translatePolicyInheritance(strategy *agentgateway.PolicyStrategy) api.Policy_Inheritance {
	if strategy == nil || strategy.Inheritance == nil {
		return api.Policy_DEFAULT
	}
	if *strategy.Inheritance == agentgateway.PolicyInheritanceOverride {
		return api.Policy_OVERRIDE
	}
	return api.Policy_DEFAULT
}

func processRetriesPolicy(retry *agentgateway.Retry, basePolicyName string, policy types.NamespacedName) (*api.Policy, error) {
	translatedRetry, err := translateRetry(retry)

	retryPolicy := &api.Policy{
		Key:  basePolicyName + retryPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Retry{Retry: translatedRetry},
			},
		},
	}

	logger.Debug("generated Retry policy",
		"policy", basePolicyName,
		"agentgateway_policy", retryPolicy.Name)

	return retryPolicy, err
}

func translateRetry(retry *agentgateway.Retry) (*api.Retry, error) {
	translatedRetry := &api.Retry{}
	var errs []error

	if r := retry.HTTPRouteRetry; r != nil {
		if r.Codes != nil {
			for _, c := range r.Codes {
				translatedRetry.RetryStatusCodes = append(translatedRetry.RetryStatusCodes, int32(c)) //nolint:gosec // G115: HTTP status codes are always positive integers (100-599)
			}
		}

		if r.Backoff != nil {
			// This SHOULD be impossible due to CEL validation
			// In the unlikely event its not, we use no backoff
			d, err := time.ParseDuration(string(*r.Backoff))
			if err != nil {
				errs = append(errs, fmt.Errorf("failed to parse retries backoff: %w", err))
			} else {
				translatedRetry.Backoff = durationpb.New(d)
			}
		}

		if a := r.Attempts; a != nil {
			if *a < 0 {
				errs = append(errs, fmt.Errorf("failed to parse retry attempts should be positive int32 (%d)", *a))
			} else {
				// Agentgateway stores this as a u8 so has a max of 255
				translatedRetry.Attempts = new(int32(min(*r.Attempts, 255))) //nolint:gosec // G115: max 255 so cannot fail
			}
		}
	}

	if retry.Precondition != nil {
		translatedRetry.Precondition = string(*retry.Precondition)
	}

	if retry.Condition != nil {
		translatedRetry.Condition = string(*retry.Condition)
	}

	return translatedRetry, errors.Join(errs...)
}

func processDirectResponseTraffic(_ PolicyCtx, directResponse *agentgateway.DirectResponse, _ types.NamespacedName) (*api.Policy_Traffic, error) {
	if directResponse.StatusCode == nil {
		return nil, fmt.Errorf("failed to build directResponse: status is required")
	}
	var errs []error
	if directResponse.Body != nil && directResponse.BodyExpression != nil {
		errs = append(errs, fmt.Errorf("directResponse body and bodyExpression may not both be set"))
	}
	dr := &api.DirectResponse{
		Status: uint32(*directResponse.StatusCode), // nolint:gosec // G115: kubebuilder validation ensures safe for uint32
	}
	tp := &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_DirectResponse{
			DirectResponse: dr,
		},
	}

	// Add body if specified
	if directResponse.Body != nil {
		dr.Body = []byte(*directResponse.Body)
	}
	if directResponse.BodyExpression != nil {
		if !isCEL(*directResponse.BodyExpression) {
			errs = append(errs, fmt.Errorf("directResponse bodyExpression is not a valid CEL expression: %s", *directResponse.BodyExpression))
		}
		dr.BodyExpression = string(*directResponse.BodyExpression)
	}
	for _, header := range directResponse.Headers {
		if !isCEL(header.Value) {
			errs = append(errs, fmt.Errorf("directResponse header %q is not a valid CEL expression: %s", header.Name, header.Value))
		}
		dr.Headers = append(dr.Headers, &api.ExpressionHeader{
			Name:       string(header.Name),
			Expression: string(header.Value),
		})
	}

	return &api.Policy_Traffic{Traffic: tp}, errors.Join(errs...)
}

// applyOIDCDiscovery fills in the provider endpoints, JWKS, and default client authentication
// method from the provider's persisted discovery document. On error p is left unchanged, so the
// proxy rejects requests for the policy.
func applyOIDCDiscovery(ctx PolicyCtx, p *api.TrafficPolicySpec_Oidc, oidc *agentgateway.OIDC, policy types.NamespacedName) error {
	if ctx.JWKSLookup == nil {
		return errors.New("jwks lookup is not configured")
	}
	issuer := oidc.Provider.Issuer
	raw, err := ctx.JWKSLookup.InlineForOwner(ctx.Krt, jwks.PolicyOIDCDiscoveryLookupOwner(policy.Namespace, policy.Name, issuer))
	if err != nil {
		return fmt.Errorf("oidc discovery document for %q: %w", issuer, err)
	}
	document, err := jwks.ParseOIDCDiscovery([]byte(raw))
	if err != nil {
		return err
	}
	if document.Issuer != issuer {
		return fmt.Errorf("oidc discovery issuer mismatch: expected %q, got %q", issuer, document.Issuer)
	}

	auth := p.TokenEndpointAuth
	methods := document.TokenEndpointAuthMethodsSupported
	if oidc.Client.PrivateKeyJWT != nil {
		if len(methods) > 0 && !slices.Contains(methods, "private_key_jwt") {
			return fmt.Errorf("oidc provider does not support private_key_jwt (supports %v)", methods)
		}
	} else if oidc.Client.Method == nil {
		switch {
		case len(methods) == 0 || slices.Contains(methods, "client_secret_basic"):
		case slices.Contains(methods, "client_secret_post"):
			auth = api.TrafficPolicySpec_Oidc_CLIENT_SECRET_POST
		default:
			return fmt.Errorf("oidc provider supports neither client_secret_basic nor client_secret_post (supports %v)", methods)
		}
	}
	inline, err := ctx.JWKSLookup.InlineForOwner(ctx.Krt, jwks.PolicyOIDCDiscoveredJWKSLookupOwner(policy.Namespace, policy.Name, document.JwksURI))
	if err != nil {
		return err
	}

	p.AuthorizationEndpoint = document.AuthorizationEndpoint
	p.TokenEndpoint = document.TokenEndpoint
	p.TokenEndpointAuth = auth
	p.JwksInline = inline
	return nil
}

// validateInlineJWKS reports inline JWKS problems that make the data plane reject the key set.
func validateInlineJWKS(inline string) []error {
	ks, err := jwks.ParseKeySet([]byte(inline))
	if err != nil {
		return []error{errors.New("invalid inline JWKS")}
	}
	var errs []error
	for _, k := range ks.Keys {
		if k.KeyID == "" {
			errs = append(errs, errors.New("inline JWKS key is missing `kid`"))
		} else if _, symmetric := k.Key.([]byte); symmetric {
			errs = append(errs, fmt.Errorf("inline JWKS key %q is symmetric (oct); only RSA, EC, and Ed25519 keys are supported", k.KeyID))
		}
	}
	return errs
}

func processJWTAuthenticationPolicy(ctx PolicyCtx, jwt *agentgateway.JWTAuthentication, policyPhase *agentgateway.PolicyPhase, basePolicyName string, policy types.NamespacedName) (*api.Policy, error) {
	p := &api.TrafficPolicySpec_JWT{}
	p.AuthorizationLocation = translateAuthorizationExtractionLocation(jwt.Location)
	p.PreserveToken = jwt.PreserveToken

	switch jwt.Mode {
	case agentgateway.JWTAuthenticationModeOptional:
		p.Mode = api.TrafficPolicySpec_JWT_OPTIONAL
	case agentgateway.JWTAuthenticationModeStrict, "":
		p.Mode = api.TrafficPolicySpec_JWT_STRICT
	case agentgateway.JWTAuthenticationModePermissive:
		p.Mode = api.TrafficPolicySpec_JWT_PERMISSIVE
	}

	errs := make([]error, 0)
	if err := validateExtractionAuthorizationLocation(jwt.Location, "jwtAuthentication location"); err != nil {
		errs = append(errs, err)
	}
	for idx, pp := range jwt.Providers {
		jp := &api.TrafficPolicySpec_JWTProvider{
			Issuer:               pp.Issuer,
			Audiences:            pp.Audiences,
			JwtValidationOptions: translateJWTValidationOptions(pp.Validation),
		}
		if i := pp.JWKS.Inline; i != nil {
			for _, err := range validateInlineJWKS(*i) {
				errs = append(errs, fmt.Errorf("provider %d (issuer %q): %w", idx, pp.Issuer, err))
			}
			jp.JwksSource = &api.TrafficPolicySpec_JWTProvider_Inline{Inline: *i}
			p.Providers = append(p.Providers, jp)
			continue
		}
		if r := pp.JWKS.Remote; r != nil {
			owner, ok := jwks.PolicyJWTProviderLookupOwner(policy.Namespace, policy.Name, idx, pp)
			if !ok {
				continue
			}
			inline, err := resolveJWKSInlineForOwner(ctx, owner)
			if err != nil {
				errs = append(errs, err)
			}
			jp.JwksSource = &api.TrafficPolicySpec_JWTProvider_Inline{Inline: inline}
			p.Providers = append(p.Providers, jp)
		}
	}

	if jwt.MCP != nil {
		if len(jwt.Providers) != 1 {
			errs = append(errs, fmt.Errorf("jwtAuthentication.mcp requires exactly one provider, found %d", len(jwt.Providers)))
		} else {
			mcp, err := translateJWTMCPConfig(ctx, jwt.MCP, policy.Namespace)
			if err != nil {
				errs = append(errs, err)
			}
			p.Mcp = mcp
		}
	}

	jwtPolicy := &api.Policy{
		Key:  basePolicyName + jwtPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind:  &api.TrafficPolicySpec_Jwt{Jwt: p},
			},
		},
	}

	logger.Debug("generated jwt policy",
		"policy", basePolicyName,
		"agentgateway_policy", jwtPolicy.Name)

	return jwtPolicy, errors.Join(errs...)
}

func processOIDCPolicy(
	ctx PolicyCtx,
	oidc *agentgateway.OIDC,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	var errs []error
	p := &api.TrafficPolicySpec_Oidc{
		PolicyId:            policy.String(),
		Issuer:              oidc.Provider.Issuer,
		ClientId:            oidc.Client.ID,
		RedirectUri:         oidc.RedirectURI,
		Scopes:              oidc.Scopes,
		AuthorizationParams: oidc.AuthorizationParams,
		SessionTtl:          durationToProto(oidc.SessionTTL),
	}

	provider := oidc.Provider
	switch {
	case provider.AuthorizationEndpoint != nil && provider.TokenEndpoint != nil && provider.JWKS != nil:
		p.AuthorizationEndpoint = *provider.AuthorizationEndpoint
		p.TokenEndpoint = *provider.TokenEndpoint
		switch j := provider.JWKS; {
		case j.Inline != nil:
			for _, err := range validateInlineJWKS(*j.Inline) {
				errs = append(errs, fmt.Errorf("oidc provider: %w", err))
			}
			p.JwksInline = *j.Inline
		case j.Remote != nil:
			// Without keys the proxy rejects every request for this policy.
			if inline, err := resolveJWKSInlineForOwner(ctx, jwks.PolicyOIDCLookupOwner(policy.Namespace, policy.Name, *j.Remote)); err != nil {
				errs = append(errs, err)
			} else {
				p.JwksInline = inline
			}
		}
	case provider.AuthorizationEndpoint == nil && provider.TokenEndpoint == nil && provider.JWKS == nil:
		if err := applyOIDCDiscovery(ctx, p, oidc, policy); err != nil {
			errs = append(errs, err)
		}
	default:
		errs = append(errs, errors.New("oidc provider: authorizationEndpoint, tokenEndpoint, and jwks must either all be set or all be omitted"))
	}

	switch client := oidc.Client; {
	case client.PrivateKeyJWT != nil:
		if client.SecretRef != nil || client.Method != nil {
			errs = append(errs, errors.New("oidc client secretRef and method must be omitted when privateKeyJwt is set"))
		}
		privateKeyJWT, err := buildOAuthPrivateKeyJWT(ctx, client.PrivateKeyJWT, policy.Namespace, &p.TokenEndpoint)
		if err != nil {
			errs = append(errs, err)
		}
		// client_auth replaces client_id, client_secret, and token_endpoint_auth.
		p.ClientId = ""
		p.TokenEndpointAuth = api.TrafficPolicySpec_Oidc_CLIENT_SECRET_BASIC
		p.ClientAuth = &api.OAuthClientAuth{
			ClientId:      client.ID,
			Method:        api.OAuthClientAuth_PRIVATE_KEY_JWT,
			PrivateKeyJwt: privateKeyJWT,
		}
	case client.SecretRef != nil:
		if m := client.Method; m != nil && *m == agentgateway.OIDCClientAuthMethodClientSecretPost {
			p.TokenEndpointAuth = api.TrafficPolicySpec_Oidc_CLIENT_SECRET_POST
		}
		data, key, err := ctx.ResolveCredentialKeyRef(*client.SecretRef, policy.Namespace, "clientSecret")
		if err != nil {
			errs = append(errs, err)
		} else if secret, ok := data[key]; !ok {
			errs = append(errs, fmt.Errorf("oidc client secret %v found, but doesn't contain %q key", client.SecretRef.Name, key))
		} else if !utf8.Valid(secret) {
			errs = append(errs, fmt.Errorf("oidc client secret %v key %q is not valid UTF-8", client.SecretRef.Name, key))
		} else {
			p.ClientSecret = string(secret)
		}
	default:
		errs = append(errs, errors.New("oidc client requires secretRef or privateKeyJwt"))
	}

	if l := oidc.Login; l != nil {
		p.Login = &api.TrafficPolicySpec_Oidc_Endpoint{Path: l.Path, Redirect: l.Redirect}
	}
	if l := oidc.Logout; l != nil {
		p.Logout = &api.TrafficPolicySpec_Oidc_Endpoint{Path: l.Path, Redirect: l.Redirect}
	}
	if c := oidc.Credentials; c != nil {
		switch *c {
		case agentgateway.OIDCCredentialsSessionOrBearer:
			p.Credentials = api.TrafficPolicySpec_Oidc_SESSION_OR_BEARER
		case agentgateway.OIDCCredentialsPermissive:
			p.Credentials = api.TrafficPolicySpec_Oidc_PERMISSIVE
		}
	}

	return &api.Policy{
		Key:  basePolicyName + oidcPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind:  &api.TrafficPolicySpec_Oidc_{Oidc: p},
			},
		},
	}, errors.Join(errs...)
}

func translateJWTValidationOptions(opts *agentgateway.JWTValidationOptions) *api.JWTValidationOptions {
	if opts == nil {
		return nil
	}
	claims := []string{"exp"}
	if opts.RequiredClaims != nil {
		claims = cast(*opts.RequiredClaims)
	}
	return &api.JWTValidationOptions{RequiredClaims: claims}
}

func processBasicAuthenticationPolicy(
	ctx PolicyCtx,
	ba *agentgateway.BasicAuthentication,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	p := &api.TrafficPolicySpec_BasicAuthentication{}
	p.Realm = ba.Realm
	p.AuthorizationLocation = translateAuthorizationExtractionLocation(ba.Location)

	switch ba.Mode {
	case agentgateway.BasicAuthenticationModeOptional:
		p.Mode = api.TrafficPolicySpec_BasicAuthentication_OPTIONAL
	case agentgateway.BasicAuthenticationModeStrict, "":
		p.Mode = api.TrafficPolicySpec_BasicAuthentication_STRICT
	}

	var errs []error
	if err := validateExtractionAuthorizationLocation(ba.Location, "basicAuthentication location"); err != nil {
		errs = append(errs, err)
	}

	if s := ba.SecretRef; s != nil {
		data, key, err := ctx.ResolveCredentialKeyRef(*s, policy.Namespace, ".htaccess")
		if err != nil {
			errs = append(errs, err)
		} else {
			d, ok := data[key]
			if !ok {
				errs = append(errs, fmt.Errorf("basic authentication secret %v found, but doesn't contain %q key", s.Name, key))
			} else if !utf8.Valid(d) {
				errs = append(errs, fmt.Errorf("basic authentication secret %v key %q is not valid UTF-8", s.Name, key))
			} else {
				p.HtpasswdContent = string(d)
			}
		}
	}
	if len(ba.Users) > 0 {
		p.HtpasswdContent = strings.Join(ba.Users, "\n")
	}
	basicAuthPolicy := &api.Policy{
		Key:  basePolicyName + basicAuthPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind:  &api.TrafficPolicySpec_BasicAuth{BasicAuth: p},
			},
		},
	}

	logger.Debug("generated basic auth policy",
		"policy", basePolicyName,
		"agentgateway_policy", basicAuthPolicy.Name)

	return basicAuthPolicy, errors.Join(errs...)
}

type APIKeyEntry struct {
	Key      string          `json:"key"`
	KeyHash  string          `json:"keyHash"`
	Metadata json.RawMessage `json:"metadata"`
}

func validateAPIKeyHash(keyHash string) error {
	const prefix = "sha256:"
	if !strings.HasPrefix(keyHash, prefix) {
		return fmt.Errorf("keyHash must use the %s<hex> format", prefix)
	}
	decoded, err := hex.DecodeString(strings.TrimPrefix(keyHash, prefix))
	if err != nil {
		return fmt.Errorf("keyHash must contain a valid sha256 hex digest: %w", err)
	}
	if len(decoded) != 32 {
		return fmt.Errorf("keyHash sha256 digest must decode to 32 bytes")
	}
	return nil
}

func processAPIKeyAuthenticationPolicy(
	ctx PolicyCtx,
	ak *agentgateway.APIKeyAuthentication,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	p := &api.TrafficPolicySpec_APIKey{}
	p.AuthorizationLocation = translateAuthorizationExtractionLocation(ak.Location)

	switch ak.Mode {
	case agentgateway.APIKeyAuthenticationModeOptional:
		p.Mode = api.TrafficPolicySpec_APIKey_OPTIONAL
	case agentgateway.APIKeyAuthenticationModeStrict, "":
		p.Mode = api.TrafficPolicySpec_APIKey_STRICT
	case agentgateway.APIKeyAuthenticationModePermissive:
		p.Mode = api.TrafficPolicySpec_APIKey_PERMISSIVE
	}

	type apiKeyData struct {
		kind string
		name string
		data map[string][]byte
	}
	var dataSets []apiKeyData
	var errs []error
	if err := validateExtractionAuthorizationLocation(ak.Location, "apiKeyAuthentication location"); err != nil {
		errs = append(errs, err)
	}
	if s := ak.SecretRef; s != nil {
		data, err := ctx.ResolveCredentialRef(*s, policy.Namespace)
		if err != nil {
			errs = append(errs, err)
		} else {
			dataSets = []apiKeyData{{kind: "secret", name: string(s.Name), data: data}}
		}
	}
	if s := ak.SecretSelector; s != nil {
		dataSets = nil
		// Preserve existing precedence: secretSelector replaces secretRef, and
		// remains Secret-only. CredentialRef resolution is handled by secretRef.
		for _, secret := range krt.Fetch(ctx.Krt, ctx.Collections.Secrets, krt.FilterLabel(s.MatchLabels), krt.FilterIndex(ctx.Collections.SecretsByNamespace, policy.Namespace)) {
			dataSets = append(dataSets, apiKeyData{kind: "secret", name: secret.Name, data: secret.Data})
		}
	}
	if s := ak.ConfigMapSelector; s != nil {
		dataSets = nil
		// Note that its intentional that we only allow keyHash as its already dangerous to store in a secret and even more so in configmap
		for _, cm := range krt.Fetch(ctx.Krt, ctx.Collections.ConfigMaps, krt.FilterLabel(s.MatchLabels), krt.FilterIndex(ctx.Collections.ConfigMapsByNamespace, policy.Namespace)) {
			data := make(map[string][]byte, len(cm.Data))
			for k, v := range cm.Data {
				data[k] = []byte(v)
			}
			dataSets = append(dataSets, apiKeyData{kind: "configMap", name: cm.Name, data: data})
		}
	}
	slices.SortBy(dataSets, func(d apiKeyData) string { return d.name })
	for _, s := range dataSets {
		for k, v := range maps.SeqStable(s.data) {
			trimmed := bytes.TrimSpace(v)
			if len(trimmed) == 0 {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: empty value", s.kind, s.name, k))
				continue
			}
			if !utf8.Valid(trimmed) {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: not valid UTF-8", s.kind, s.name, k))
				continue
			}
			var ke APIKeyEntry
			if trimmed[0] != '{' {
				// A raw key entry without metadata
				ke = APIKeyEntry{
					Key:      string(v),
					KeyHash:  "",
					Metadata: nil,
				}
			} else if err := json.Unmarshal(trimmed, &ke); err != nil {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: %w", s.kind, s.name, k, err))
				continue
			}
			if (ke.Key == "") == (ke.KeyHash == "") {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: exactly one of key or keyHash must be set", s.kind, s.name, k))
				continue
			}
			if s.kind == "configMap" && ke.Key != "" {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: keys sourced from a ConfigMap must use keyHash, not a raw key, since ConfigMaps are not confidential", s.kind, s.name, k))
				continue
			}
			if ke.KeyHash != "" {
				if err := validateAPIKeyHash(ke.KeyHash); err != nil {
					errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: %w", s.kind, s.name, k, err))
					continue
				}
			}

			pbs, err := toStruct(ke.Metadata)
			if err != nil {
				errs = append(errs, fmt.Errorf("%s %v contains invalid key %v: %w", s.kind, s.name, k, err))
				continue
			}
			p.ApiKeys = append(p.ApiKeys, &api.TrafficPolicySpec_APIKey_User{
				Key:      ke.Key,
				KeyHash:  ke.KeyHash,
				Metadata: pbs,
			})
		}
	}
	// Ensure deterministic ordering
	slices.SortStableFunc(p.ApiKeys, func(a, b *api.TrafficPolicySpec_APIKey_User) int {
		return cmp.Or(
			cmp.Compare(a.Key, b.Key),
			cmp.Compare(a.KeyHash, b.KeyHash),
		)
	})
	apiKeyPolicy := &api.Policy{
		Key:  basePolicyName + apiKeyPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind:  &api.TrafficPolicySpec_ApiKeyAuth{ApiKeyAuth: p},
			},
		},
	}

	logger.Debug("generated api key auth policy",
		"policy", basePolicyName,
		"agentgateway_policy", apiKeyPolicy.Name)

	return apiKeyPolicy, errors.Join(errs...)
}

func processTimeoutPolicy(timeout *agentgateway.Timeouts, basePolicyName string, policy types.NamespacedName) *api.Policy {
	if timeout.Request == nil && timeout.ResponseIdle == nil {
		return nil
	}
	request := durationToProto(timeout.Request)
	responseIdle := durationToProto(timeout.ResponseIdle)
	timeoutPolicy := &api.Policy{
		Key:  basePolicyName + timeoutPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Timeout{Timeout: &api.Timeout{
					Request:      request,
					ResponseIdle: responseIdle,
				}},
			},
		},
	}

	logger.Debug("generated Timeout policy",
		"policy", basePolicyName,
		"agentgateway_policy", timeoutPolicy.Name)

	return timeoutPolicy
}

func processDelayPolicy(delay *agentgateway.Delay, basePolicyName string, policy types.NamespacedName) (*api.Policy, error) {
	if delay.Duration == "" {
		return nil, fmt.Errorf("failed to build delay: duration is required")
	}
	var errs []error
	duration := castDurationOrCEL(delay.Duration, func(expr agentgateway.CELExpression) {
		errs = append(errs, fmt.Errorf("delay duration is not a valid duration or CEL expression: %s", expr))
	})
	if err := errors.Join(errs...); err != nil {
		return nil, err
	}
	return &api.Policy{
		Key:  basePolicyName + delayPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Delay{Delay: &api.Delay{
					Duration: duration,
				}},
			},
		},
	}, nil
}

// castDurationOrCEL accepts an ergonomic duration string (e.g. "5m") by wrapping it as a CEL
// duration(...) call, otherwise treats the value as a CEL expression.
func castDurationOrCEL(item agentgateway.CELExpression, invalid func(agentgateway.CELExpression)) string {
	raw := string(item)
	if _, err := time.ParseDuration(raw); err == nil {
		return "duration(" + strconv.Quote(raw) + ")"
	}
	return castCEL(item, invalid)
}

func processHostnameRewritePolicy(hnrw *agentgateway.HostnameRewrite, basePolicyName string, policy types.NamespacedName) *api.Policy {
	r := &api.TrafficPolicySpec_HostRewrite{}
	switch hnrw.Mode {
	case agentgateway.HostnameRewriteModeAuto:
		r.Mode = api.TrafficPolicySpec_HostRewrite_AUTO
	case agentgateway.HostnameRewriteModeNone:
		r.Mode = api.TrafficPolicySpec_HostRewrite_NONE
	}

	p := &api.Policy{
		Key:  basePolicyName + hostnameRewritePolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_HostRewrite_{HostRewrite: r},
			},
		},
	}

	logger.Debug("generated HostnameRewrite policy",
		"policy", basePolicyName,
		"agentgateway_policy", p.Name)

	return p
}

func processHeaderModifierPolicy(headerModifier *agentgateway.HeaderModifiers, basePolicyName string, policy types.NamespacedName) []*api.Policy {
	var policies []*api.Policy

	var headerModifierPolicyRequest, headerModifierPolicyResponse *api.Policy
	if headerModifier.Request != nil {
		headerModifierPolicyRequest = &api.Policy{
			Key:  basePolicyName + headerModifierPolicySuffix,
			Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
			Kind: &api.Policy_Traffic{
				Traffic: &api.TrafficPolicySpec{
					Kind: &api.TrafficPolicySpec_RequestHeaderModifier{RequestHeaderModifier: &api.HeaderModifier{
						Add:    headerListToAgw(headerModifier.Request.Add),
						Set:    headerListToAgw(headerModifier.Request.Set),
						Remove: headerModifier.Request.Remove,
					}},
				},
			},
		}
		logger.Debug("generated HeaderModifier policy",
			"policy", basePolicyName,
			"agentgateway_policy", headerModifierPolicyRequest.Name)
		policies = append(policies, headerModifierPolicyRequest)
	}

	if headerModifier.Response != nil {
		headerModifierPolicyResponse = &api.Policy{
			Key:  basePolicyName + respHeaderModifierPolicySuffix,
			Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
			Kind: &api.Policy_Traffic{
				Traffic: &api.TrafficPolicySpec{
					Kind: &api.TrafficPolicySpec_ResponseHeaderModifier{ResponseHeaderModifier: &api.HeaderModifier{
						Add:    headerListToAgw(headerModifier.Response.Add),
						Set:    headerListToAgw(headerModifier.Response.Set),
						Remove: headerModifier.Response.Remove,
					}},
				},
			},
		}
		logger.Debug("generated HeaderModifier policy",
			"policy", basePolicyName,
			"agentgateway_policy", headerModifierPolicyResponse.Name)
		policies = append(policies, headerModifierPolicyResponse)
	}

	return policies
}

func processCorsPolicy(c *agentgateway.CORS, policyPhase *agentgateway.PolicyPhase, basePolicyName string, policy types.NamespacedName) *api.Policy {
	cors := ptr.OrEmpty(c.HTTPCORSFilter)
	corsPolicy := &api.Policy{
		Key:  basePolicyName + corsPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind: &api.TrafficPolicySpec_Cors{Cors: &api.CORS{
					AllowCredentials: ptr.OrEmpty(cors.AllowCredentials),
					AllowHeaders:     slices.Map(cors.AllowHeaders, func(h gwv1.HTTPHeaderName) string { return string(h) }),
					AllowMethods:     slices.Map(cors.AllowMethods, func(m gwv1.HTTPMethodWithWildcard) string { return string(m) }),
					AllowOrigins:     slices.Map(cors.AllowOrigins, func(o gwv1.CORSOrigin) string { return string(o) }),
					ExposeHeaders:    slices.Map(cors.ExposeHeaders, func(h gwv1.HTTPHeaderName) string { return string(h) }),
					MaxAge: &durationpb.Duration{
						Seconds: int64(cors.MaxAge),
					},
				}},
			},
		},
	}

	logger.Debug("generated Cors policy",
		"policy", basePolicyName,
		"agentgateway_policy", corsPolicy.Name)

	return corsPolicy
}

func processConditional[T any](
	condPol agentgateway.ConditionalPolicy[T],
	f func(ctx PolicyCtx, pol *T, polName types.NamespacedName) (*api.Policy_Traffic, error),
	suffix string,
	ctx PolicyCtx,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	concrete, conditional := condPol.ConditionalPolicy()
	if concrete != nil {
		base, err := f(ctx, concrete, policy)
		if base == nil {
			return nil, err
		}
		base.Traffic.Phase = phase(policyPhase)
		extauthPolicy := &api.Policy{
			Key:  basePolicyName + suffix,
			Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
			Kind: base,
		}

		logger.Debug("generated policy",
			"kind", strings.TrimPrefix(suffix, ":"),
			"policy", basePolicyName,
			"agentgateway_policy", extauthPolicy.Name)

		return extauthPolicy, err
	}
	var entries []agentgateway.ConditionalPolicyEntry[T]
	for cond := range conditional {
		entries = append(entries, cond)
	}
	return processConditionalEntries(entries, f, suffix, ctx, policyPhase, basePolicyName, policy)
}

func processConditionalEntries[T any](
	entries []agentgateway.ConditionalPolicyEntry[T],
	f func(ctx PolicyCtx, pol *T, polName types.NamespacedName) (*api.Policy_Traffic, error),
	suffix string,
	ctx PolicyCtx,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	var errs []error
	conditionals := &api.ConditionalPolicies{}
	for _, cond := range entries {
		base, err := f(ctx, &cond.Policy, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if base == nil {
			continue
		}
		base.Traffic.Phase = phase(policyPhase)
		c := &api.ConditionalPolicy{
			Kind: &api.ConditionalPolicy_Traffic{Traffic: base.Traffic},
		}
		if cond.Condition != "" {
			if !isCEL(cond.Condition) {
				errs = append(errs, fmt.Errorf("condition CEL expression is invalid: %s", cond.Condition))
			}
			c.Condition = new(string(cond.Condition))
		}
		conditionals.Policies = append(conditionals.Policies, c)
	}
	pol := &api.Policy{
		Key:  basePolicyName + suffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Conditional{Conditional: conditionals},
	}

	logger.Debug("generated policy",
		"kind", strings.TrimPrefix(suffix, ":"),
		"policy", basePolicyName,
		"agentgateway_policy", pol.Name)

	return pol, errors.Join(errs...)
}

// processExtAuthPolicy processes ExtAuth configuration and creates corresponding agentgateway policies
func processExtAuthPolicy(
	ctx PolicyCtx,
	extAuth *agentgateway.ExtAuth,
	policy types.NamespacedName,
) (*api.Policy_Traffic, error) {
	spec, err := buildExtAuthSpec(ctx, extAuth, policy)
	return &api.Policy_Traffic{
		Traffic: &api.TrafficPolicySpec{
			Kind: &api.TrafficPolicySpec_ExtAuthz{
				ExtAuthz: spec,
			},
		},
	}, err
}

func buildExtAuthSpec(
	ctx PolicyCtx,
	extAuth *agentgateway.ExtAuth,
	policy types.NamespacedName,
) (*api.TrafficPolicySpec_ExternalAuth, error) {
	var errs []error
	be, inlinePolicies, parsedURL, err := buildPolicyBackendEndpoint(ctx, extAuth.PolicyBackendEndpoint, policy.Namespace)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to build extAuth: %w", err))
	}
	urlPath := ""
	if parsedURL != nil {
		urlPath = parsedURL.EscapedPath()
	}
	if urlPath != "" && extAuth.HTTP == nil {
		errs = append(errs, fmt.Errorf("extAuth url path is only valid with http"))
	}

	spec := &api.TrafficPolicySpec_ExternalAuth{
		Target:         be,
		InlinePolicies: inlinePolicies,
		FailureMode:    extAuthFailureMode(extAuth.FailureMode),
	}
	if g := extAuth.GRPC; g != nil {
		metadata := castCELMap(g.RequestMetadata, func(key string, expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth grpc requestMetadata %q is not a valid CEL expression: %s", key, expr))
		})
		p := &api.TrafficPolicySpec_ExternalAuth_GRPCProtocol{
			Context:  g.ContextExtensions,
			Metadata: metadata,
		}
		spec.Protocol = &api.TrafficPolicySpec_ExternalAuth_Grpc{
			Grpc: p,
		}
	} else if h := extAuth.HTTP; h != nil {
		pathExpression := h.Path
		if urlPath != "" {
			if h.Path != nil {
				errs = append(errs, fmt.Errorf("extAuth http.path may not be set when url includes a path"))
			} else {
				expression := agentgateway.CELExpression(strconv.Quote(urlPath))
				pathExpression = &expression
			}
		}
		path := castCELPtr(pathExpression, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth http path is not a valid CEL expression: %s", expr))
		})
		redirect := castCELPtr(h.Redirect, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth http redirect is not a valid CEL expression: %s", expr))
		})
		body := castCELPtr(h.Body, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth http body is not a valid CEL expression: %s", expr))
		})
		addRequestHeaders := castCELMap(h.AddRequestHeaders, func(key string, expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth http addRequestHeaders %q is not a valid CEL expression: %s", key, expr))
		})
		metadata := castCELMap(h.ResponseMetadata, func(key string, expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth http responseMetadata %q is not a valid CEL expression: %s", key, expr))
		})
		p := &api.TrafficPolicySpec_ExternalAuth_HTTPProtocol{
			Path:                   path,
			Redirect:               redirect,
			Body:                   body,
			IncludeResponseHeaders: h.AllowedResponseHeaders,
			AddRequestHeaders:      addRequestHeaders,
			Metadata:               metadata,
		}
		spec.IncludeRequestHeaders = h.AllowedRequestHeaders
		spec.Protocol = &api.TrafficPolicySpec_ExternalAuth_Http{
			Http: p,
		}
	}
	if b := extAuth.ForwardBody; b != nil {
		maxRequestBytes := uint32(8192)
		if v := b.MaxSize.ClampedValue(); v != nil {
			maxRequestBytes = *v
		}
		spec.IncludeRequestBody = &api.TrafficPolicySpec_ExternalAuth_BodyOptions{
			MaxRequestBytes: maxRequestBytes,
			// Currently the default, see https://github.com/kubernetes-sigs/gateway-api/issues/4198
			AllowPartialMessage: true,
			// TODO: should we allow config?
			PackAsBytes: false,
		}
	}
	if cache := extAuth.Cache; cache != nil {
		key := castCELSlice(cache.Key, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth cache key is not a valid CEL expression: %s", expr))
		})
		ttl := castDurationOrCEL(cache.TTL, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("extAuth cache ttl is not a valid CEL expression: %s", expr))
		})
		spec.Cache = &api.TrafficPolicySpec_ExternalAuth_Cache{
			Key:        key,
			Ttl:        ttl,
			MaxEntries: ptr.OrDefault(cache.MaxEntries, 0),
		}
	}

	return spec, errors.Join(errs...)
}

// TranslateModelCallout translates the callout routing of a virtual model, excluding the fallback model.
func TranslateModelCallout(ctx PolicyCtx, namespace string, callout *agentgateway.CalloutModelRouting) (*api.ModelRoute_VirtualModel_Callout, error) {
	var errs []error
	be, inlinePolicies, parsedURL, err := buildPolicyBackendEndpoint(ctx, callout.PolicyBackendEndpoint, namespace)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to build callout: %w", err))
	}
	spec := &api.ModelRoute_VirtualModel_Callout{
		Target:         be,
		InlinePolicies: inlinePolicies,
		Headers: castCELMap(callout.Headers, func(key string, expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("callout headers %q is not a valid CEL expression: %s", key, expr))
		}),
		Body: castCELPtr(callout.Body, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("callout body is not a valid CEL expression: %s", expr))
		}),
		Transformation: castCELMap(callout.Transformation, func(key string, expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("callout transformation %q is not a valid CEL expression: %s", key, expr))
		}),
	}
	if parsedURL != nil && parsedURL.EscapedPath() != "" {
		spec.Path = new(parsedURL.EscapedPath())
	}
	if cache := callout.Cache; cache != nil {
		spec.Cache = &api.TrafficPolicySpec_ExternalAuth_Cache{
			Key: castCELSlice(cache.Key, func(expr agentgateway.CELExpression) {
				errs = append(errs, fmt.Errorf("callout cache key is not a valid CEL expression: %s", expr))
			}),
			Ttl: castDurationOrCEL(cache.TTL, func(expr agentgateway.CELExpression) {
				errs = append(errs, fmt.Errorf("callout cache ttl is not a valid CEL expression: %s", expr))
			}),
			MaxEntries: ptr.OrDefault(cache.MaxEntries, 0),
		}
	}
	return spec, errors.Join(errs...)
}

// processExtProcPolicy processes ExtProc configuration and creates corresponding agentgateway policies
func processExtProcTraffic(
	ctx PolicyCtx,
	extProc *agentgateway.ExtProc,
	policy types.NamespacedName,
) (*api.Policy_Traffic, error) {
	var errs []error
	be, inlinePolicies, _, err := buildPolicyBackendEndpoint(ctx, extProc.PolicyBackendEndpoint, policy.Namespace)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to build extProc: %w", err))
	}

	spec := &api.TrafficPolicySpec_ExtProc{
		Target:         be,
		InlinePolicies: inlinePolicies,
		// Defaults to FAIL_CLOSED to prevent silent data loss when ExtProc is unavailable.
		FailureMode: extProcFailureMode(extProc.FailureMode),
	}
	if extProc.ProcessingOptions != nil {
		spec.ProcessingOptions = &api.TrafficPolicySpec_ExtProc_ProcessingOptions{
			RequestBodyMode:     api.TrafficPolicySpec_ExtProc_FULL_DUPLEX_STREAMED,
			ResponseBodyMode:    api.TrafficPolicySpec_ExtProc_FULL_DUPLEX_STREAMED,
			RequestHeaderMode:   api.TrafficPolicySpec_ExtProc_SEND,
			ResponseHeaderMode:  api.TrafficPolicySpec_ExtProc_SEND,
			RequestTrailerMode:  api.TrafficPolicySpec_ExtProc_SEND,
			ResponseTrailerMode: api.TrafficPolicySpec_ExtProc_SEND,
			AllowModeOverride:   extProc.ProcessingOptions.AllowModeOverride,
		}
		if extProc.ProcessingOptions.RequestBodyMode != nil {
			spec.ProcessingOptions.RequestBodyMode = toBodySendMode(*extProc.ProcessingOptions.RequestBodyMode)
		}
		if extProc.ProcessingOptions.ResponseBodyMode != nil {
			spec.ProcessingOptions.ResponseBodyMode = toBodySendMode(*extProc.ProcessingOptions.ResponseBodyMode)
		}
		if extProc.ProcessingOptions.RequestHeaderMode != nil {
			spec.ProcessingOptions.RequestHeaderMode = toHeaderSendMode(*extProc.ProcessingOptions.RequestHeaderMode)
		}
		if extProc.ProcessingOptions.ResponseHeaderMode != nil {
			spec.ProcessingOptions.ResponseHeaderMode = toHeaderSendMode(*extProc.ProcessingOptions.ResponseHeaderMode)
		}
		if extProc.ProcessingOptions.RequestTrailerMode != nil {
			spec.ProcessingOptions.RequestTrailerMode = toTrailerSendMode(*extProc.ProcessingOptions.RequestTrailerMode)
		}
		if extProc.ProcessingOptions.ResponseTrailerMode != nil {
			spec.ProcessingOptions.ResponseTrailerMode = toTrailerSendMode(*extProc.ProcessingOptions.ResponseTrailerMode)
		}
	}

	spec.RequestAttributes = castCELMap(extProc.RequestAttributes, func(key string, expr agentgateway.CELExpression) {
		errs = append(errs, fmt.Errorf("extProc requestAttributes %q is not a valid CEL expression: %s", key, expr))
	})
	spec.ResponseAttributes = castCELMap(extProc.ResponseAttributes, func(key string, expr agentgateway.CELExpression) {
		errs = append(errs, fmt.Errorf("extProc responseAttributes %q is not a valid CEL expression: %s", key, expr))
	})
	if len(extProc.MetadataContext) > 0 {
		spec.MetadataContext = make(map[string]*api.TrafficPolicySpec_ExtProc_NamespacedMetadataContext, len(extProc.MetadataContext))
		for ns, ctx := range extProc.MetadataContext {
			context := castCELMap(ctx, func(key string, expr agentgateway.CELExpression) {
				errs = append(errs, fmt.Errorf("extProc metadataContext %q/%q is not a valid CEL expression: %s", ns, key, expr))
			})
			spec.MetadataContext[ns] = &api.TrafficPolicySpec_ExtProc_NamespacedMetadataContext{Context: context}
		}
	}

	return &api.Policy_Traffic{
		Traffic: &api.TrafficPolicySpec{
			Kind: &api.TrafficPolicySpec_ExtProc_{
				ExtProc: spec,
			},
		},
	}, errors.Join(errs...)
}

func toBodySendMode(mode agentgateway.BodySendMode) api.TrafficPolicySpec_ExtProc_BodySendMode {
	switch mode {
	case agentgateway.BodySendModeBuffered:
		return api.TrafficPolicySpec_ExtProc_BUFFERED
	case agentgateway.BodySendModeBufferedPartial:
		return api.TrafficPolicySpec_ExtProc_BUFFERED_PARTIAL
	case agentgateway.BodySendModeFullDuplexStreamed:
		return api.TrafficPolicySpec_ExtProc_FULL_DUPLEX_STREAMED
	default:
		return api.TrafficPolicySpec_ExtProc_NONE
	}
}

func toHeaderSendMode(mode agentgateway.HeaderSendMode) api.TrafficPolicySpec_ExtProc_HeaderTrailerSendMode {
	switch mode {
	case agentgateway.HeaderSendModeSkip:
		return api.TrafficPolicySpec_ExtProc_SKIP
	case agentgateway.HeaderSendModeSend:
		return api.TrafficPolicySpec_ExtProc_SEND
	default:
		return api.TrafficPolicySpec_ExtProc_SEND
	}
}

func toTrailerSendMode(mode agentgateway.TrailerSendMode) api.TrafficPolicySpec_ExtProc_HeaderTrailerSendMode {
	switch mode {
	case agentgateway.TrailerSendModeSend:
		return api.TrafficPolicySpec_ExtProc_SEND
	case agentgateway.TrailerSendModeSkip:
		return api.TrafficPolicySpec_ExtProc_SKIP
	default:
		return api.TrafficPolicySpec_ExtProc_SEND
	}
}

func phase(policyPhase *agentgateway.PolicyPhase) api.TrafficPolicySpec_PolicyPhase {
	var phase api.TrafficPolicySpec_PolicyPhase
	if policyPhase != nil {
		switch *policyPhase {
		case agentgateway.PolicyPhasePreRouting:
			phase = api.TrafficPolicySpec_GATEWAY
		case agentgateway.PolicyPhasePostRouting:
			phase = api.TrafficPolicySpec_ROUTE
		}
	}
	return phase
}

func cast[T ~string](items []T) []string {
	return slices.Map(items, func(item T) string {
		return string(item)
	})
}

func castCELSlice(items []agentgateway.CELExpression, invalid func(agentgateway.CELExpression)) []string {
	if items == nil {
		return nil
	}
	res := make([]string, 0, len(items))
	for _, item := range items {
		res = append(res, string(item))
		if !isCEL(item) {
			invalid(item)
		}
	}
	return res
}

func castCELMap(items map[string]agentgateway.CELExpression, invalid func(string, agentgateway.CELExpression)) map[string]string {
	if items == nil {
		return nil
	}
	res := make(map[string]string, len(items))
	for k, v := range maps.SeqStable(items) {
		res[k] = string(v)
		if !isCEL(v) {
			invalid(k, v)
		}
	}
	return res
}

func castCELPtr(item *agentgateway.CELExpression, invalid func(agentgateway.CELExpression)) *string {
	if item == nil {
		return nil
	}
	res := new(string(*item))
	if !isCEL(*item) {
		invalid(*item)
	}
	return res
}

func castCEL(item agentgateway.CELExpression, invalid func(agentgateway.CELExpression)) string {
	if !isCEL(item) {
		invalid(item)
	}
	return string(item)
}

func durationToProto(value *agentgateway.Duration) *durationpb.Duration {
	if value == nil {
		return nil
	}
	return durationpb.New(value.Duration)
}

// processAuthorizationPolicy processes Authorization configuration and creates corresponding Agw policies
func processAuthorizationPolicy(
	auth *agentgateway.Authorization,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	rbac, err := TranslateAuthorization(auth)
	pol := &api.Policy{
		Key:  basePolicyName + rbacPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Phase: phase(policyPhase),
				Kind:  &api.TrafficPolicySpec_Authorization{Authorization: rbac},
			},
		},
	}

	logger.Debug("generated Authorization policy",
		"policy", basePolicyName,
		"agentgateway_policy", pol.Name)

	return pol, err
}

// TranslateAuthorization converts an Agentgateway authorization policy into
// the data-plane RBAC representation.
func TranslateAuthorization(auth *agentgateway.Authorization) (*api.TrafficPolicySpec_RBAC, error) {
	var errs []error
	var allowPolicies, denyPolicies, requirePolicies []string
	policies := castCELSlice(auth.Policy.MatchExpressions, func(expr agentgateway.CELExpression) {
		errs = append(errs, fmt.Errorf("authorization matchExpression is not a valid CEL expression: %s", expr))
	})
	if auth.Action == agentgateway.AuthorizationPolicyActionDeny {
		denyPolicies = append(denyPolicies, policies...)
	} else if auth.Action == agentgateway.AuthorizationPolicyActionRequire {
		requirePolicies = append(requirePolicies, policies...)
	} else {
		allowPolicies = append(allowPolicies, policies...)
	}

	return &api.TrafficPolicySpec_RBAC{
		Allow:   allowPolicies,
		Deny:    denyPolicies,
		Require: requirePolicies,
	}, errors.Join(errs...)
}

func getFrontendPolicyName(trafficPolicyNs, trafficPolicyName string) string {
	return fmt.Sprintf("frontend/%s/%s", trafficPolicyNs, trafficPolicyName)
}

func getBackendPolicyName(trafficPolicyNs, trafficPolicyName string) string {
	return fmt.Sprintf("backend/%s/%s", trafficPolicyNs, trafficPolicyName)
}

func getTrafficPolicyName(trafficPolicyNs, trafficPolicyName string) string {
	return fmt.Sprintf("traffic/%s/%s", trafficPolicyNs, trafficPolicyName)
}

// processRateLimitPolicy processes RateLimit configuration and creates corresponding agentgateway policies
func processRateLimitPolicy(
	ctx PolicyCtx,
	rl *agentgateway.RateLimitsOrConditional,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) ([]*api.Policy, error) {
	concrete, conditional := rl.ConditionalPolicy()
	if concrete != nil {
		return processConcreteRateLimitPolicy(ctx, concrete, policyPhase, basePolicyName, policy)
	}

	var localEntries []agentgateway.ConditionalPolicyEntry[[]agentgateway.LocalRateLimit]
	var globalEntries []agentgateway.ConditionalPolicyEntry[agentgateway.GlobalRateLimit]
	var concurrencyEntries []agentgateway.ConditionalPolicyEntry[[]agentgateway.ConcurrencyLimit]
	for cond := range conditional {
		if cond.Policy.Local != nil {
			localEntries = append(localEntries, agentgateway.ConditionalPolicyEntry[[]agentgateway.LocalRateLimit]{
				Condition: cond.Condition,
				Policy:    cond.Policy.Local,
			})
		}
		if cond.Policy.Concurrency != nil {
			concurrencyEntries = append(concurrencyEntries, agentgateway.ConditionalPolicyEntry[[]agentgateway.ConcurrencyLimit]{
				Condition: cond.Condition,
				Policy:    cond.Policy.Concurrency,
			})
		}
		if cond.Policy.Global != nil {
			globalEntries = append(globalEntries, agentgateway.ConditionalPolicyEntry[agentgateway.GlobalRateLimit]{
				Condition: cond.Condition,
				Policy:    *cond.Policy.Global,
			})
		}
	}

	var agwPolicies []*api.Policy
	var errs []error
	if len(localEntries) > 0 {
		pol, err := processConditionalEntries(localEntries, processLocalRateLimitTraffic, localRateLimitPolicySuffix, ctx, policyPhase, basePolicyName, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if pol != nil {
			agwPolicies = append(agwPolicies, pol)
		}
	}
	if len(globalEntries) > 0 {
		pol, err := processConditionalEntries(globalEntries, processGlobalRateLimitTraffic, globalRateLimitPolicySuffix, ctx, policyPhase, basePolicyName, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if pol != nil {
			agwPolicies = append(agwPolicies, pol)
		}
	}
	if len(concurrencyEntries) > 0 {
		pol, err := processConditionalEntries(concurrencyEntries, processConcurrencyLimitTraffic, concurrencyLimitPolicySuffix, ctx, policyPhase, basePolicyName, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if pol != nil {
			agwPolicies = append(agwPolicies, pol)
		}
	}

	return agwPolicies, errors.Join(errs...)
}

func processConcreteRateLimitPolicy(ctx PolicyCtx, rl *agentgateway.RateLimits, policyPhase *agentgateway.PolicyPhase, basePolicyName string, policy types.NamespacedName) ([]*api.Policy, error) {
	var agwPolicies []*api.Policy
	var errs []error

	// Process local rate limiting if present
	if rl.Local != nil {
		localPolicy, err := processLocalRateLimitPolicy(rl.Local, policyPhase, basePolicyName, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if localPolicy != nil {
			agwPolicies = append(agwPolicies, localPolicy)
		}
	}

	// Process global rate limiting if present
	if rl.Global != nil {
		globalPolicy, err := processGlobalRateLimitPolicy(ctx, *rl.Global, policyPhase, basePolicyName, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if globalPolicy != nil {
			agwPolicies = append(agwPolicies, globalPolicy)
		}
	}

	if rl.Concurrency != nil {
		tp, err := processConcurrencyLimitTraffic(ctx, &rl.Concurrency, policy)
		if err != nil {
			errs = append(errs, err)
		}
		if tp != nil {
			tp.Traffic.Phase = phase(policyPhase)
			agwPolicies = append(agwPolicies, &api.Policy{
				Key:  basePolicyName + concurrencyLimitPolicySuffix,
				Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
				Kind: tp,
			})
		}
	}

	return agwPolicies, errors.Join(errs...)
}

// processConcurrencyLimitTraffic translates in-flight request limits.
func processConcurrencyLimitTraffic(_ PolicyCtx, limits *[]agentgateway.ConcurrencyLimit, _ types.NamespacedName) (*api.Policy_Traffic, error) {
	var errs []error
	rules := make([]*api.TrafficPolicySpec_ConcurrencyLimit_Rule, 0, len(*limits))
	for _, limit := range *limits {
		rule := &api.TrafficPolicySpec_ConcurrencyLimit_Rule{
			Limit: uint32(limit.Limit), //nolint:gosec // G115: Limit is validated by kubebuilder to be >= 1
		}
		rule.Key = castCELPtr(limit.Key, func(expr agentgateway.CELExpression) {
			errs = append(errs, fmt.Errorf("concurrency limit key is not a valid CEL expression: %s", expr))
		})
		rules = append(rules, rule)
	}
	return &api.Policy_Traffic{Traffic: &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_ConcurrencyLimit_{
			ConcurrencyLimit: &api.TrafficPolicySpec_ConcurrencyLimit{Rules: rules},
		},
	}}, errors.Join(errs...)
}

// processLocalRateLimitPolicy processes local rate limiting configuration
func processLocalRateLimitTraffic(_ PolicyCtx, limits *[]agentgateway.LocalRateLimit, _ types.NamespacedName) (*api.Policy_Traffic, error) {
	var errs []error
	rules := make([]*api.TrafficPolicySpec_LocalRateLimit_Rule, 0, len(*limits))
	for _, limit := range *limits {
		rule := &api.TrafficPolicySpec_LocalRateLimit_Rule{
			Type: api.TrafficPolicySpec_LocalRateLimit_REQUEST,
			Key: castCELPtr(limit.Key, func(expr agentgateway.CELExpression) {
				errs = append(errs, fmt.Errorf("local rate limit key is not a valid CEL expression: %s", expr))
			}),
		}
		var capacity uint64
		if limit.Requests != nil {
			capacity = uint64(*limit.Requests) //nolint:gosec // G115: kubebuilder validation ensures non-negative, safe for uint64
			rule.Type = api.TrafficPolicySpec_LocalRateLimit_REQUEST
		} else {
			capacity = uint64(*limit.Tokens) //nolint:gosec // G115: kubebuilder validation ensures non-negative, safe for uint64
			rule.Type = api.TrafficPolicySpec_LocalRateLimit_TOKEN
		}
		rule.MaxTokens = capacity + uint64(ptr.OrEmpty(limit.Burst)) //nolint:gosec // G115: Burst is non-negative, safe for uint64
		rule.TokensPerFill = capacity
		switch limit.Unit {
		case agentgateway.LocalRateLimitUnitSeconds:
			rule.FillInterval = durationpb.New(time.Second)
		case agentgateway.LocalRateLimitUnitMinutes:
			rule.FillInterval = durationpb.New(time.Minute)
		case agentgateway.LocalRateLimitUnitHours:
			rule.FillInterval = durationpb.New(time.Hour)
		}
		rules = append(rules, rule)
	}
	localRateLimit := &api.TrafficPolicySpec_LocalRateLimit{Rules: rules}
	if len(rules) > 0 {
		localRateLimit.MaxTokens = rules[0].MaxTokens
		localRateLimit.TokensPerFill = rules[0].TokensPerFill
		localRateLimit.FillInterval = rules[0].FillInterval
		localRateLimit.Type = rules[0].Type
	}

	return &api.Policy_Traffic{Traffic: &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_LocalRateLimit_{
			LocalRateLimit: localRateLimit,
		},
	}}, errors.Join(errs...)
}

func processLocalRateLimitPolicy(limits []agentgateway.LocalRateLimit, policyPhase *agentgateway.PolicyPhase, basePolicyName string, policy types.NamespacedName) (*api.Policy, error) {
	tp, err := processLocalRateLimitTraffic(PolicyCtx{}, &limits, policy)
	tp.Traffic.Phase = phase(policyPhase)
	return &api.Policy{
		Key:  basePolicyName + localRateLimitPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: tp,
	}, err
}

func processGlobalRateLimitTraffic(ctx PolicyCtx, grl *agentgateway.GlobalRateLimit, policy types.NamespacedName) (*api.Policy_Traffic, error) {
	var errs []error
	be, inlinePolicies, _, err := buildPolicyBackendEndpoint(ctx, grl.PolicyBackendEndpoint, policy.Namespace)
	if err != nil {
		errs = append(errs, fmt.Errorf("failed to build global rate limit: %w", err))
	}
	descriptors := make([]*api.TrafficPolicySpec_RemoteRateLimit_Descriptor, 0, len(grl.Descriptors))
	for _, d := range grl.Descriptors {
		agw, err := processRateLimitDescriptor(d)
		if err != nil {
			errs = append(errs, err)
		}
		if agw != nil {
			descriptors = append(descriptors, agw)
		}
	}

	return &api.Policy_Traffic{Traffic: &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_RemoteRateLimit_{
			RemoteRateLimit: &api.TrafficPolicySpec_RemoteRateLimit{
				Domain:         grl.Domain,
				Target:         be,
				InlinePolicies: inlinePolicies,
				Descriptors:    descriptors,
				FailureMode:    remoteRateLimitFailureMode(grl.FailureMode),
			},
		},
	}}, errors.Join(errs...)
}

func processGlobalRateLimitPolicy(
	ctx PolicyCtx,
	grl agentgateway.GlobalRateLimit,
	policyPhase *agentgateway.PolicyPhase,
	basePolicyName string,
	policy types.NamespacedName,
) (*api.Policy, error) {
	tp, err := processGlobalRateLimitTraffic(ctx, &grl, policy)
	tp.Traffic.Phase = phase(policyPhase)

	// Build the RemoteRateLimit policy that agentgateway expects
	p := &api.Policy{
		Key:  basePolicyName + globalRateLimitPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: tp,
	}

	return p, err
}

func processRateLimitDescriptor(descriptor agentgateway.RateLimitDescriptor) (*api.TrafficPolicySpec_RemoteRateLimit_Descriptor, error) {
	entries := make([]*api.TrafficPolicySpec_RemoteRateLimit_Entry, 0, len(descriptor.Entries))
	var errs []error

	for _, entry := range descriptor.Entries {
		if !isCEL(entry.Expression) {
			errs = append(errs, fmt.Errorf("rate limit descriptor entry %q is not a valid CEL expression: %s", entry.Name, entry.Expression))
		}
		entries = append(entries, &api.TrafficPolicySpec_RemoteRateLimit_Entry{
			Key:   entry.Name,
			Value: string(entry.Expression),
		})
	}

	rlType := api.TrafficPolicySpec_RemoteRateLimit_REQUESTS
	if descriptor.Unit != nil && *descriptor.Unit == agentgateway.RateLimitUnitTokens {
		rlType = api.TrafficPolicySpec_RemoteRateLimit_TOKENS
	}
	var cost *string
	if descriptor.Cost != nil {
		if !isCEL(*descriptor.Cost) {
			errs = append(errs, fmt.Errorf("rate limit descriptor cost is not a valid CEL expression: %s", *descriptor.Cost))
		}
		cost = new(string(*descriptor.Cost))
	}
	var limitOverride *string
	if descriptor.LimitOverride != nil {
		if !isCEL(*descriptor.LimitOverride) {
			errs = append(errs, fmt.Errorf("rate limit descriptor limit override is not a valid CEL expression: %s", *descriptor.LimitOverride))
		}
		limitOverride = new(string(*descriptor.LimitOverride))
	}

	return &api.TrafficPolicySpec_RemoteRateLimit_Descriptor{
		Entries:       entries,
		Type:          rlType,
		Cost:          cost,
		LimitOverride: limitOverride,
	}, errors.Join(errs...)
}

func extAuthFailureMode(mode agentgateway.FailureMode) api.TrafficPolicySpec_ExternalAuth_FailureMode {
	if mode == agentgateway.FailOpen {
		return api.TrafficPolicySpec_ExternalAuth_ALLOW
	}
	return api.TrafficPolicySpec_ExternalAuth_DENY
}

func remoteRateLimitFailureMode(mode agentgateway.FailureMode) api.TrafficPolicySpec_RemoteRateLimit_FailureMode {
	if mode == agentgateway.FailOpen {
		return api.TrafficPolicySpec_RemoteRateLimit_FAIL_OPEN
	}
	return api.TrafficPolicySpec_RemoteRateLimit_FAIL_CLOSED
}

func extProcFailureMode(mode agentgateway.FailureMode) api.TrafficPolicySpec_ExtProc_FailureMode {
	if mode == agentgateway.FailOpen {
		return api.TrafficPolicySpec_ExtProc_FAIL_OPEN
	}
	return api.TrafficPolicySpec_ExtProc_FAIL_CLOSED
}

// BuildBackendRef constructs an agentgateway backend reference from a Gateway
// API backendRef and enforces any configured cross-namespace ReferenceGrant
// requirements for the policy source in ctx.
func BuildBackendRef(ctx PolicyCtx, ref gwv1.BackendObjectReference, defaultNS string) (*api.BackendReference, error) {
	kind := ptr.OrDefault(ref.Kind, wellknown.ServiceKind)
	group := ptr.OrDefault(ref.Group, "")
	gk := schema.GroupKind{
		Group: string(group),
		Kind:  string(kind),
	}
	if err := CheckBackendRefGrant(ctx, ref, defaultNS, gk); err != nil {
		return nil, err
	}
	if ctx.RouteBackend != nil {
		return ctx.RouteBackend(ctx.Krt, defaultNS, gk, ref.Name, ref.Namespace, ref.Port)
	}
	return ctx.References.PolicyBackend(ctx.Krt, defaultNS, gk, ref.Name, ref.Namespace, ref.Port)
}

// CheckBackendRefGrant returns an error if a cross-namespace backendRef from the
// policy source in ctx is not permitted by ReferenceGrants under the configured mode.
func CheckBackendRefGrant(ctx PolicyCtx, ref gwv1.BackendObjectReference, defaultNS string, gk schema.GroupKind) error {
	// Route-like sources follow the route grant mode, which BackendAllowed applies.
	if ref.Namespace != nil &&
		string(*ref.Namespace) != defaultNS &&
		(ctx.RouteBackend != nil || ctx.Collections.Settings.BackendRefGrantMode.RequirePolicyBackendGrant()) {
		sourceGVK := ctx.PolicySourceGVK()
		if !ctx.Grants.BackendAllowed(
			ctx.Krt,
			sourceGVK,
			ref.Name,
			*ref.Namespace,
			defaultNS,
			gk,
			ctx.Collections.Settings.BackendRefGrantMode,
		) {
			article := "a"
			if sourceGVK.Kind != "" && strings.ContainsAny(strings.ToLower(sourceGVK.Kind[:1]), "aeiou") {
				article = "an"
			}
			return fmt.Errorf("backendRef %v/%v not accessible to %s %s in namespace %q (missing a ReferenceGrant?)", *ref.Namespace, ref.Name, article, sourceGVK.Kind, defaultNS)
		}
	}
	return nil
}

func buildPolicyBackendEndpoint(ctx PolicyCtx, endpoint agentgateway.PolicyBackendEndpoint, defaultNS string) (*api.BackendReference, []*api.BackendPolicySpec, *url.URL, error) {
	if endpoint.BackendRef != nil {
		ref, err := BuildBackendRef(ctx, *endpoint.BackendRef, defaultNS)
		return ref, nil, nil, err
	}
	if endpoint.URL == nil {
		return nil, nil, nil, fmt.Errorf("backendRef or url is required")
	}
	parsed, p, err := remotehttp.ParseHTTPURL(*endpoint.URL)
	if err != nil {
		return nil, nil, nil, err
	}
	ref := &api.BackendReference{
		Kind: &api.BackendReference_Inline_{
			Inline: &api.BackendReference_Inline{
				Hostname: parsed.Hostname(),
				Port:     p,
			},
		},
	}
	var policies []*api.BackendPolicySpec
	if parsed.Scheme == "https" {
		hostname := parsed.Hostname()
		var tlsHostname *string
		if net.ParseIP(hostname) == nil {
			tlsHostname = &hostname
		}
		policies = append(policies, &api.BackendPolicySpec{
			Kind: &api.BackendPolicySpec_BackendTls{
				BackendTls: &api.BackendPolicySpec_BackendTLS{
					Hostname: tlsHostname,
				},
			},
		})
	}
	return ref, policies, parsed, nil
}

func toJSONValue(j apiextensionsv1.JSON) (string, error) {
	value := j.Raw
	if json.Valid(value) {
		return string(value), nil
	}

	if bytes.HasPrefix(value, []byte("{")) || bytes.HasPrefix(value, []byte("[")) {
		return "", fmt.Errorf("invalid JSON value: %s", string(value))
	}

	// Treat this as an unquoted string and marshal it to JSON
	marshaled, err := json.Marshal(value)
	if err != nil {
		return "", err
	}
	return string(marshaled), nil
}

func processCSRFPolicy(csrf *agentgateway.CSRF, basePolicyName string, policy types.NamespacedName) *api.Policy {
	csrfPolicy := &api.Policy{
		Key:  basePolicyName + csrfPolicySuffix,
		Name: TypedResourceFromName(wellknown.AgentgatewayPolicyGVK.Kind, policy),
		Kind: &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Csrf{
					Csrf: &api.TrafficPolicySpec_CSRF{
						AdditionalOrigins: csrf.AdditionalOrigins,
					},
				},
			},
		},
	}

	return csrfPolicy
}

// processTransformationPolicy processes transformation configuration and creates corresponding Agw policies
func processTransformationTraffic(
	_ PolicyCtx,
	transformation *agentgateway.Transformation,
	_ types.NamespacedName,
) (*api.Policy_Traffic, error) {
	var errs []error
	convertedReq, err := convertTransformSpec(transformation.Request)
	if err != nil {
		errs = append(errs, err)
	}
	convertedResp, err := convertTransformSpec(transformation.Response)
	if err != nil {
		errs = append(errs, err)
	}

	if convertedResp != nil || convertedReq != nil {
		return &api.Policy_Traffic{
			Traffic: &api.TrafficPolicySpec{
				Kind: &api.TrafficPolicySpec_Transformation{
					Transformation: &api.TrafficPolicySpec_TransformationPolicy{
						Request:  convertedReq,
						Response: convertedResp,
					},
				},
			},
		}, errors.Join(errs...)
	}
	return nil, errors.Join(errs...)
}

// convertTransformSpec converts transformation specs to agentgateway format
func convertTransformSpec(spec *agentgateway.Transform) (*api.TrafficPolicySpec_TransformationPolicy_Transform, error) {
	if spec == nil {
		return nil, nil
	}
	var errs []error
	var transform *api.TrafficPolicySpec_TransformationPolicy_Transform

	for _, header := range spec.Set {
		headerValue := header.Value
		if !isCEL(headerValue) {
			errs = append(errs, fmt.Errorf("header value is not a valid CEL expression: %s", headerValue))
		}
		if transform == nil {
			transform = &api.TrafficPolicySpec_TransformationPolicy_Transform{}
		}
		transform.Set = append(transform.Set, &api.TrafficPolicySpec_HeaderTransformation{
			Name:       string(header.Name),
			Expression: string(header.Value),
		})
	}

	for _, header := range spec.Add {
		headerValue := header.Value
		if !isCEL(headerValue) {
			errs = append(errs, fmt.Errorf("invalid header value: %s", headerValue))
		}
		if transform == nil {
			transform = &api.TrafficPolicySpec_TransformationPolicy_Transform{}
		}
		transform.Add = append(transform.Add, &api.TrafficPolicySpec_HeaderTransformation{
			Name:       string(header.Name),
			Expression: string(header.Value),
		})
	}

	if spec.Remove != nil {
		if transform == nil {
			transform = &api.TrafficPolicySpec_TransformationPolicy_Transform{}
		}
		transform.Remove = cast(spec.Remove)
	}

	if spec.Body != nil {
		// Handle body transformation if present
		bodyValue := *spec.Body
		if !isCEL(bodyValue) {
			errs = append(errs, fmt.Errorf("body value is not a valid CEL expression: %s", bodyValue))
		}
		if transform == nil {
			transform = &api.TrafficPolicySpec_TransformationPolicy_Transform{}
		}
		transform.Body = &api.TrafficPolicySpec_BodyTransformation{
			Expression: string(bodyValue),
		}
	}

	if len(spec.Metadata) > 0 {
		if transform == nil {
			transform = &api.TrafficPolicySpec_TransformationPolicy_Transform{}
		}
		transform.Metadata = make(map[string]string, len(spec.Metadata))
		for key, value := range spec.Metadata {
			if !isCEL(value) {
				errs = append(errs, fmt.Errorf("metadata value is not a valid CEL expression: %s", value))
			}
			transform.Metadata[key] = string(value)
		}
	}

	return transform, errors.Join(errs...)
}

// Checks if the expression is a valid CEL expression
func isCEL(expr agentgateway.CELExpression) bool {
	key := xxhash.Sum64String(string(expr))
	if valid, found := celValidationCache.Get(key); found {
		return valid
	}
	_, iss := celEnv.Parse(string(expr))
	valid := iss.Err() == nil
	celValidationCache.Add(key, valid)
	return valid
}

func IsValidCELExpression(expr agentgateway.CELExpression) bool {
	return isCEL(expr)
}

func attachmentName(target *api.PolicyTarget) string {
	if target == nil {
		return ""
	}
	switch v := target.Kind.(type) {
	case *api.PolicyTarget_Gateway:
		b := ":" + v.Gateway.Namespace + "/" + v.Gateway.Name
		if v.Gateway.Listener != nil {
			b += "/" + *v.Gateway.Listener
		}
		if v.Gateway.Port != nil {
			// Use a "port=" marker (the "=" is invalid in a SectionName) so a numeric
			// listener name (e.g. "443") can't produce the same key suffix as a port.
			b += "/port=" + strconv.Itoa(int(*v.Gateway.Port))
		}
		return b
	case *api.PolicyTarget_Route:
		b := ":" + v.Route.Namespace + "/" + v.Route.Name
		if v.Route.RouteRule != nil {
			b += "/" + *v.Route.RouteRule
		}
		return b
	case *api.PolicyTarget_Backend:
		b := ":" + v.Backend.Namespace + "/" + v.Backend.Name
		if v.Backend.Section != nil {
			b += "/" + *v.Backend.Section
		}
		return b
	case *api.PolicyTarget_Service:
		b := ":" + v.Service.Namespace + "/" + v.Service.Hostname
		if v.Service.Port != nil {
			b += "/" + strconv.Itoa(int(*v.Service.Port))
		}
		return b
	case *api.PolicyTarget_ListenerSet:
		b := ":" + v.ListenerSet.Namespace + "/" + v.ListenerSet.Name
		if v.ListenerSet.Section != nil {
			b += "/" + *v.ListenerSet.Section
		}
		return b
	default:
		panic(fmt.Sprintf("unknown target kind %T", target))
	}
}

func headerListToAgw(hl []gwv1.HTTPHeader) []*api.Header {
	return slices.Map(hl, func(hl gwv1.HTTPHeader) *api.Header {
		return &api.Header{
			Name:  string(hl.Name),
			Value: hl.Value,
		}
	})
}

func toStruct(rm json.RawMessage) (*structpb.Struct, error) {
	j, err := json.Marshal(rm)
	if err != nil {
		return nil, err
	}

	pbs := &structpb.Struct{}
	if err := protomarshal.Unmarshal(j, pbs); err != nil {
		return nil, err
	}

	return pbs, nil
}

func DefaultString[T ~string](s *T, def string) string {
	if s == nil {
		return def
	}
	return string(*s)
}

// BackendReferencesFromPolicy only emits attachments for existing, unsectioned targets
// to prevent phantom chains and section-scoped over-attachment.
func BackendReferencesFromPolicy(
	ctx krt.HandlerContext,
	policy *agentgateway.AgentgatewayPolicy,
	references ReferenceIndex,
	agw *AgwCollections,
	grants ReferenceGrantChecker,
) []*PolicyAttachment {
	return BackendReferencesFromPolicyForSource(ctx, policy, references, agw, grants, wellknown.AgentgatewayPolicyGVK)
}

// BackendReferencesFromPolicyForSource emits policy backend attachments using
// sourceGVK as the policy kind for ReferenceGrant checks and attachment source
// metadata.
func BackendReferencesFromPolicyForSource(
	ctx krt.HandlerContext,
	policy *agentgateway.AgentgatewayPolicy,
	references ReferenceIndex,
	agw *AgwCollections,
	grants ReferenceGrantChecker,
	sourceGVK schema.GroupVersionKind,
) []*PolicyAttachment {
	if sourceGVK == (schema.GroupVersionKind{}) {
		sourceGVK = wellknown.AgentgatewayPolicyGVK
	}
	s := policy.Spec
	self := utils.TypedNamespacedName{
		Namespace: policy.Namespace, Name: policy.Name,
		Kind: sourceGVK.Kind,
	}

	seenTargets := make(map[utils.TypedNamespacedName]struct{})
	var existingTargets []utils.TypedNamespacedName
	addTarget := func(tnn utils.TypedNamespacedName) {
		if _, ok := seenTargets[tnn]; ok {
			return
		}
		seenTargets[tnn] = struct{}{}
		existingTargets = append(existingTargets, tnn)
	}
	for _, tgt := range s.TargetRefs {
		gk := schema.GroupKind{Group: string(tgt.Group), Kind: string(tgt.Kind)}
		policyTarget, targetErr := references.PolicyTarget(ctx, policy.Namespace, tgt.Name, gk, tgt.SectionName, tgt.Port)
		if policyTarget == nil || targetErr != nil {
			continue
		}
		addTarget(utils.TypedNamespacedName{
			Namespace: policy.Namespace, Name: string(tgt.Name),
			Kind: string(tgt.Kind),
		})
	}
	for _, selector := range s.TargetSelectors {
		for _, target := range references.PolicyTargetsBySelector(ctx, policy.Namespace, selector) {
			if len(target.PolicyTargets) == 0 || target.TargetErr != nil {
				continue
			}
			addTarget(utils.TypedNamespacedName{
				Namespace: target.Namespace, Name: string(target.Name),
				Kind: string(selector.Kind),
			})
		}
	}
	if len(existingTargets) == 0 {
		return nil
	}

	backends := referencedBackendsFromPolicy(ctx, policy, agw, grants, sourceGVK)
	if len(backends) == 0 {
		return nil
	}

	attachments := make([]*PolicyAttachment, 0, len(existingTargets)*len(backends))
	for _, backend := range backends {
		for _, tgt := range existingTargets {
			attachments = append(attachments, &PolicyAttachment{
				Target:  tgt,
				Backend: backend,
				Source:  self,
			})
		}
	}
	return attachments
}

// PolicyOrConditionalSeq iterates over all concrete policy objects whether conditional or explicit.
func PolicyOrConditionalSeq[T any, P interface {
	agentgateway.ConditionalPolicy[T]
	comparable
}](p P) iter.Seq[T] {
	var zero P
	if p == zero {
		return func(yield func(T) bool) {}
	}
	explicit, cond := p.ConditionalPolicy()
	if explicit != nil {
		return func(yield func(T) bool) {
			yield(*explicit)
		}
	}

	return func(yield func(T) bool) {
		for e := range cond {
			yield(e.Policy)
		}
	}
}

func referencedBackendsFromPolicy(ctx krt.HandlerContext, policy *agentgateway.AgentgatewayPolicy, agw *AgwCollections, grants ReferenceGrantChecker, sourceGVK schema.GroupVersionKind) []utils.TypedNamespacedName {
	var backends []utils.TypedNamespacedName
	for _, ref := range referencedBackendRefsFromPolicy(policy) {
		kind := ptr.OrDefault(ref.Kind, wellknown.ServiceKind)
		group := ptr.OrDefault(ref.Group, "")
		gk := schema.GroupKind{Group: string(group), Kind: string(kind)}
		if err := CheckBackendRefGrant(PolicyCtx{Krt: ctx, Collections: agw, Grants: grants, SourceGVK: sourceGVK}, ref, policy.Namespace, gk); err != nil {
			continue
		}
		backends = append(backends, utils.TypedNamespacedName{
			Namespace: DefaultString(ref.Namespace, policy.Namespace), Name: string(ref.Name),
			Kind: DefaultString(ref.Kind, wellknown.ServiceKind),
		})
	}
	return backends
}

func referencedBackendRefsFromPolicy(policy *agentgateway.AgentgatewayPolicy) []gwv1.BackendObjectReference {
	var backends []gwv1.BackendObjectReference
	app := func(ref gwv1.BackendObjectReference) {
		backends = append(backends, ref)
	}
	appP := func(ref *gwv1.BackendObjectReference) {
		if ref != nil {
			app(*ref)
		}
	}

	s := policy.Spec
	if s.Traffic != nil {
		for p := range PolicyOrConditionalSeq(s.Traffic.ExtAuth) {
			appP(p.BackendRef)
		}
		for p := range PolicyOrConditionalSeq(s.Traffic.ExtProc) {
			appP(p.BackendRef)
		}
		for p := range PolicyOrConditionalSeq(s.Traffic.RateLimit) {
			if p.Global != nil {
				appP(p.Global.BackendRef)
			}
		}
		if s.Traffic.JWTAuthentication != nil {
			for _, p := range s.Traffic.JWTAuthentication.Providers {
				if remote := p.JWKS.Remote; remote != nil {
					appP(remote.BackendRef)
				}
			}
		}
		if s.Traffic.OIDC != nil {
			if jwks := s.Traffic.OIDC.Provider.JWKS; jwks != nil && jwks.Remote != nil {
				appP(jwks.Remote.BackendRef)
			}
		}
	}
	if s.Frontend != nil {
		if s.Frontend.Tracing != nil {
			appP(s.Frontend.Tracing.BackendRef)
		}
		if s.Frontend.AccessLog != nil && s.Frontend.AccessLog.Otlp != nil {
			appP(s.Frontend.AccessLog.Otlp.BackendRef)
		}
	}
	if s.Backend != nil {
		BackendReferencesFromBackendPolicy(s.Backend, app)
	}
	return backends
}

func BackendReferencesFromBackendPolicy(s *agentgateway.BackendFull, app func(ref gwv1.BackendObjectReference)) {
	appP := func(ref *gwv1.BackendObjectReference) {
		if ref != nil {
			app(*ref)
		}
	}
	appTunnel := func(backend *agentgateway.BackendSimple) {
		if backend != nil && backend.Tunnel != nil {
			appP(backend.Tunnel.BackendRef)
		}
	}
	appAuxiliaryTunnel := func(backend interface {
		BackendSimple() *agentgateway.BackendSimple
	}) {
		appTunnel(backend.BackendSimple())
	}
	appTunnel(&s.BackendSimple)
	if s.ExtAuth != nil {
		appP(s.ExtAuth.BackendRef)
	}
	if auth := s.Auth; auth != nil {
		if oauth := auth.OAuthTokenExchange; oauth != nil {
			appP(oauth.BackendRef)
		}
		if oauth := auth.OAuthClientCredentials; oauth != nil {
			appP(oauth.BackendRef)
		}
		if cross := auth.CrossAppAccess; cross != nil {
			appP(cross.IdentityProvider.BackendRef)
			appP(cross.ResourceAuthorizationServer.BackendRef)
		}
	}
	if mcp := s.MCP; mcp != nil {
		if mcp.Authentication != nil {
			appP(mcp.Authentication.JWKS.BackendRef)
		}
		if mcp.Guardrails != nil {
			for _, p := range mcp.Guardrails.Processors {
				if p.Remote != nil {
					appP(p.Remote.BackendRef)
				}
			}
		}
	}
	if s.AI != nil && s.AI.PromptGuard != nil {
		for _, p := range s.AI.PromptGuard.Request {
			if p.Webhook != nil {
				app(p.Webhook.BackendRef)
			}
			if p.OpenAIModeration != nil {
				appAuxiliaryTunnel(p.OpenAIModeration.Policies)
			}
			if p.GoogleModelArmor != nil {
				appAuxiliaryTunnel(p.GoogleModelArmor.Policies)
			}
			if p.BedrockGuardrails != nil {
				appAuxiliaryTunnel(p.BedrockGuardrails.Policies)
			}
			if p.Policies != nil {
				appAuxiliaryTunnel(p.Policies)
			}
		}
		for _, p := range s.AI.PromptGuard.Response {
			if p.Webhook != nil {
				app(p.Webhook.BackendRef)
			}
			if p.GoogleModelArmor != nil {
				appAuxiliaryTunnel(p.GoogleModelArmor.Policies)
			}
			if p.BedrockGuardrails != nil {
				appAuxiliaryTunnel(p.BedrockGuardrails.Policies)
			}
			if p.Policies != nil {
				appAuxiliaryTunnel(p.Policies)
			}
		}
	}
}
