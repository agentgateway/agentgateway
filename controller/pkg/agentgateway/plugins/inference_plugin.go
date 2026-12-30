package plugins

import (
	"cmp"
	"fmt"
	"slices"
	"strconv"
	"strings"

	"github.com/agentgateway/krt"
	"github.com/agentgateway/krt/controllers"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

const (
	defaultInferencePoolStatusKind = "Status"
	defaultInferencePoolStatusName = "default"
)

// NewInferencePlugin creates a new InferencePool policy plugin
func NewInferencePlugin(agw *AgwCollections) AgwPlugin {
	return AgwPlugin{
		ContributesPolicies: map[schema.GroupKind]PolicyPlugin{
			wellknown.InferencePoolGVK.GroupKind(): {
				Build: func(input PolicyPluginInput) (krt.StatusCollection[controllers.Object, any], krt.Collection[AgwPolicy]) {
					status, policyCol := krt.NewStatusManyCollection(agw.InferencePools, func(krtctx krt.HandlerContext, infPool *inf.InferencePool) (*inf.InferencePoolStatus, []AgwPolicy) {
						return translatePoliciesForInferencePool(krtctx, agw.ControllerName, input.References, agw.Services, infPool)
					}, agw.KrtOpts.ToOptions("policies/InferencePool")...)
					return ConvertStatusCollection(status, agw.KrtOpts.ToOptions, "policies/InferencePool"), policyCol
				},
				// The endpoint picker Service is only reachable through the InferencePool, so record it as a
				// reference to let policies targeting the Service attach to the pool's Gateways.
				BuildReferences: func(input PolicyPluginInput) krt.Collection[*PolicyAttachment] {
					return krt.NewCollection(agw.InferencePools, func(krtctx krt.HandlerContext, pool *inf.InferencePool) **PolicyAttachment {
						epr := pool.Spec.EndpointPickerRef
						if epr == nil {
							return nil
						}
						self := utils.TypedNamespacedName{
							Namespace: pool.Namespace, Name: pool.Name,
							Kind: wellknown.InferencePoolGVK.Kind,
						}
						return new(&PolicyAttachment{
							Target: self,
							Backend: utils.TypedNamespacedName{
								NamespacedName: types.NamespacedName{Namespace: pool.Namespace, Name: string(epr.Name)},
								Kind:           wellknown.ServiceKind,
							},
							Source: self,
						})
					}, agw.KrtOpts.ToOptions("references/InferencePoolAttachments")...)
				},
			},
		},
	}
}

// translatePoliciesForInferencePool generates policies for a single inference pool.
func translatePoliciesForInferencePool(
	krtctx krt.HandlerContext,
	controllerName string,
	references ReferenceIndex,
	services krt.Collection[*corev1.Service],
	pool *inf.InferencePool,
) (*inf.InferencePoolStatus, []AgwPolicy) {
	var infPolicies []AgwPolicy

	epr := pool.Spec.EndpointPickerRef
	validationErr := validateInferencePoolEndpointPickerRef(krtctx, pool, services)
	attachedGateways := inferencePoolAttachedGateways(krtctx, references, pool)
	status := buildInferencePoolStatus(pool, controllerName, attachedGateways, validationErr)

	// 'service/{namespace}/{hostname}:{port}'
	hostname := kubeutils.GetInferenceServiceHostname(pool.Name, pool.Namespace)
	eppPort := int32(0)
	eppSvc := ""
	endpointPicker := &api.BackendReference{}
	if validationErr == nil {
		eppPort = int32(epr.Port.Number)
		eppSvc = kubeutils.GetServiceHostname(string(epr.Name), pool.Namespace)
		endpointPicker = &api.BackendReference{
			Kind: &api.BackendReference_Service_{
				Service: &api.BackendReference_Service{
					Hostname:  eppSvc,
					Namespace: pool.Namespace,
				},
			},
			Port: uint32(eppPort), //nolint:gosec // G115: eppPort is derived from validated port numbers
		}
	}

	failureMode := api.BackendPolicySpec_InferenceRouting_FAIL_CLOSED
	if epr != nil && epr.FailureMode == inf.EndpointPickerFailOpen {
		failureMode = api.BackendPolicySpec_InferenceRouting_FAIL_OPEN
	}

	// Create the inference routing policy
	inferencePolicy := &api.Policy{
		Key:               pool.Namespace + "/" + pool.Name + ":inference",
		Name:              TypedResourceName(wellknown.InferencePoolGVK.Kind, pool),
		Target:            &api.PolicyTarget{Kind: utils.ServiceTargetWithHostname(pool.Namespace, hostname, nil)},
		CreationTimestamp: max(pool.CreationTimestamp.Unix(), 0),
		Kind: &api.Policy_Backend{
			Backend: &api.BackendPolicySpec{
				Kind: &api.BackendPolicySpec_InferenceRouting_{
					InferenceRouting: &api.BackendPolicySpec_InferenceRouting{
						EndpointPicker: endpointPicker,
						FailureMode:    failureMode,
					},
				},
			},
		},
	}
	gatewayTargets := make([]types.NamespacedName, 0, len(attachedGateways))
	for gatewayTarget := range attachedGateways {
		gatewayTargets = append(gatewayTargets, gatewayTarget)
	}
	infPolicies = appendPolicyForGateways(infPolicies, gatewayTargets, inferencePolicy)

	if validationErr != nil {
		logger.Debug("generated invalid inference pool policy",
			"pool", pool.Name,
			"namespace", pool.Namespace,
			"inference_policy", inferencePolicy.Name)
		return status, infPolicies
	}

	// Create the TLS policy for the endpoint picker
	// TODO: we would want some way if they explicitly set a BackendTLSPolicy for the EPP to respect that
	inferencePolicyTLS := &api.Policy{
		Key:               pool.Namespace + "/" + pool.Name + ":inferencetls",
		Name:              TypedResourceName(wellknown.InferencePoolGVK.Kind, pool),
		Target:            &api.PolicyTarget{Kind: utils.ServiceTargetWithHostname(pool.Namespace, eppSvc, new(strconv.Itoa(int(eppPort))))},
		CreationTimestamp: max(pool.CreationTimestamp.Unix(), 0),
		Kind: &api.Policy_Backend{
			Backend: &api.BackendPolicySpec{
				Kind: &api.BackendPolicySpec_BackendTls{
					BackendTls: &api.BackendPolicySpec_BackendTLS{
						// The spec mandates this :vomit:
						Verification: api.BackendPolicySpec_BackendTLS_INSECURE_ALL,
					},
				},
			},
		},
	}
	infPolicies = appendPolicyForGateways(infPolicies, gatewayTargets, inferencePolicyTLS)

	logger.Debug("generated inference pool policies",
		"pool", pool.Name,
		"namespace", pool.Namespace,
		"inference_policy", inferencePolicy.Name,
		"tls_policy", inferencePolicyTLS.Name)

	return status, infPolicies
}

func validateInferencePoolEndpointPickerRef(krtctx krt.HandlerContext, pool *inf.InferencePool, services krt.Collection[*corev1.Service]) error {
	epr := pool.Spec.EndpointPickerRef
	if epr == nil {
		return fmt.Errorf("endpointPickerRef must be specified")
	}
	var errs []string

	if epr.Group != nil && *epr.Group != "" {
		errs = append(errs, fmt.Sprintf("endpointPickerRef.group must be empty, got %q", *epr.Group))
	}

	kind := epr.Kind
	if kind == "" {
		// InferencePool defaults this field to Service.
		kind = wellknown.ServiceKind
	}
	if kind != wellknown.ServiceKind {
		errs = append(errs, fmt.Sprintf("endpointPickerRef.kind must be %q, got %q", wellknown.ServiceKind, kind))
	}

	if epr.Port == nil {
		errs = append(errs, "endpointPickerRef.port must be specified")
		return inferencePoolValidationError(errs)
	}

	svc := ptr.Flatten(krt.FetchOne(krtctx, services, krt.FilterKey(types.NamespacedName{Namespace: pool.Namespace, Name: string(epr.Name)}.String())))
	if svc == nil {
		errs = append(errs, fmt.Sprintf("endpointPickerRef Service %s/%s not found", pool.Namespace, epr.Name))
		return inferencePoolValidationError(errs)
	}

	if svc.Spec.Type == corev1.ServiceTypeExternalName {
		errs = append(errs, "endpointPickerRef Service must not be ExternalName")
	}

	// Service must expose the requested TCP port.
	foundTCPPort := false
	eppPort := int32(epr.Port.Number)
	for _, sp := range svc.Spec.Ports {
		proto := sp.Protocol
		if proto == "" {
			proto = corev1.ProtocolTCP
		}
		if sp.Port == eppPort && proto == corev1.ProtocolTCP {
			foundTCPPort = true
			break
		}
	}
	if !foundTCPPort {
		errs = append(errs, fmt.Sprintf("endpointPickerRef.port %d must reference a TCP Service port on %s/%s", eppPort, pool.Namespace, epr.Name))
	}

	return inferencePoolValidationError(errs)
}

func inferencePoolValidationError(errs []string) error {
	if len(errs) == 0 {
		return nil
	}
	return fmt.Errorf("%s", strings.Join(errs, "; "))
}

func inferencePoolAttachedGateways(
	krtctx krt.HandlerContext,
	references ReferenceIndex,
	pool *inf.InferencePool,
) map[types.NamespacedName]struct{} {
	gateways := make(map[types.NamespacedName]struct{})

	targetRef := utils.TypedNamespacedName{
		Name:      pool.Name,
		Namespace: pool.Namespace,
		Kind:      wellknown.InferencePoolKind,
	}

	for gateway := range references.LookupGatewaysForBackend(krtctx, targetRef) {
		gateways[gateway] = struct{}{}
	}
	return gateways
}

func buildInferencePoolStatus(
	pool *inf.InferencePool,
	controllerName string,
	attachedGateways map[types.NamespacedName]struct{},
	validationErr error,
) *inf.InferencePoolStatus {
	status := pool.Status.DeepCopy()
	if status == nil {
		status = &inf.InferencePoolStatus{}
	}

	conditions := inferencePoolConditionMap(controllerName, validationErr)
	if pool.Spec.EndpointPickerRef == nil {
		conditions[string(inf.InferencePoolConditionAccepted)].Error = &ConfigError{
			Reason:  string(inf.InferencePoolReasonEndpointPickerRefMissing),
			Message: "endpointPickerRef must be specified",
		}
	}
	owned := func(p inf.ParentStatus) bool { return string(p.ControllerName) == controllerName }
	sameRef := func(a, b inf.ParentStatus) bool {
		return reports.CompareInferencePoolParentReference(a.ParentRef, b.ParentRef) == 0
	}
	ours := make([]inf.ParentStatus, 0, len(attachedGateways)+1)
	for _, ref := range desiredInferencePoolParentRefs(attachedGateways, validationErr) {
		existingConds := []metav1.Condition(nil)
		// Keep the stored ref on a match: the API server defaults its group and kind, so the computed one would differ.
		if i := slices.IndexFunc(status.Parents, func(p inf.ParentStatus) bool {
			return owned(p) && sameRef(p, inf.ParentStatus{ParentRef: ref})
		}); i != -1 {
			existingConds = status.Parents[i].Conditions
			ref = status.Parents[i].ParentRef
		}
		ours = append(ours, inf.ParentStatus{
			ParentRef:      ref,
			ControllerName: inf.ControllerName(controllerName),
			Conditions:     setConditions(pool.Generation, existingConds, conditions),
		})
	}

	// Keep existing entries in place so the desired order matches what the status syncer writes.
	status.Parents = reports.MergeOwnedStatuses(status.Parents, ours, owned, sameRef,
		func(a, b inf.ParentStatus) int {
			return reports.CompareInferencePoolParentReference(a.ParentRef, b.ParentRef)
		},
	)
	return status
}

func desiredInferencePoolParentRefs(attachedGateways map[types.NamespacedName]struct{}, err error) []inf.ParentReference {
	if len(attachedGateways) == 0 {
		if err == nil {
			return []inf.ParentReference{}
		}
		return []inf.ParentReference{{
			Kind: defaultInferencePoolStatusKind,
			Name: defaultInferencePoolStatusName,
		}}
	}

	gateways := make([]types.NamespacedName, 0, len(attachedGateways))
	for g := range attachedGateways {
		gateways = append(gateways, g)
	}
	slices.SortStableFunc(gateways, func(a, b types.NamespacedName) int {
		if a.Namespace == b.Namespace {
			return cmp.Compare(a.Name, b.Name)
		}
		return cmp.Compare(a.Namespace, b.Namespace)
	})

	refs := make([]inf.ParentReference, 0, len(gateways))
	for _, g := range gateways {
		refs = append(refs, inf.ParentReference{
			Group:     new(inf.Group(wellknown.GatewayGroup)),
			Kind:      wellknown.GatewayKind,
			Namespace: inf.Namespace(g.Namespace),
			Name:      inf.ObjectName(g.Name),
		})
	}
	return refs
}

func inferencePoolConditionMap(controllerName string, validationErr error) map[string]*Condition {
	msg := "InferencePool has been accepted"
	if controllerName != "" {
		msg = fmt.Sprintf("InferencePool has been accepted by controller %s", controllerName)
	}

	conds := map[string]*Condition{
		string(inf.InferencePoolConditionAccepted): {
			Reason:  string(inf.InferencePoolReasonAccepted),
			Message: msg,
		},
		string(inf.InferencePoolConditionResolvedRefs): {
			Reason:  string(inf.InferencePoolReasonResolvedRefs),
			Message: "All InferencePool references have been resolved",
		},
	}
	if validationErr != nil {
		conds[string(inf.InferencePoolConditionResolvedRefs)].Error = &ConfigError{
			Reason:  string(inf.InferencePoolReasonInvalidExtensionRef),
			Message: "error: " + validationErr.Error(),
		}
	}
	return conds
}
