package plugins

import (
	"fmt"

	"istio.io/istio/pilot/pkg/model/kstatus"
	"istio.io/istio/pkg/maps"
	"istio.io/istio/pkg/slices"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
)

type Condition struct {
	// Reason defines the Reason to report on success. Ignored if error is set
	Reason string
	// Message defines the Message to report on success. Ignored if error is set
	Message string
	// Status defines the Status to report on success. The inverse will be set if error is set
	// If not set, will default to StatusTrue
	Status metav1.ConditionStatus
	// Error defines an Error state; the Reason and Message will be replaced with that of the Error and
	// the Status inverted
	Error *ConfigError
	// SetOnce, if enabled, will only set the Condition if it is not yet present or set to this Reason
	SetOnce string
}

// ConfigError represents an invalid configuration that will be reported back to the user.
type ConfigError struct {
	Reason  string
	Message string
}

// UpdateBackendPolicyDeprecation reports deprecated fields on standalone and inline backend policies.
func UpdateBackendPolicyDeprecation(conditions []metav1.Condition, generation int64, policy *agentgateway.BackendFull, path string) []metav1.Condition {
	if policy == nil || policy.MCP == nil || policy.MCP.Authentication == nil {
		if kstatus.GetCondition(conditions, agentgateway.PolicyConditionDeprecated).Reason == agentgateway.PolicyReasonDeprecatedMCPAuthentication {
			return kstatus.RemoveCondition(slices.Clone(conditions), agentgateway.PolicyConditionDeprecated)
		}
		return conditions
	}
	return kstatus.UpdateConditionIfChanged(conditions, metav1.Condition{
		Type:               agentgateway.PolicyConditionDeprecated,
		Status:             metav1.ConditionTrue,
		Reason:             agentgateway.PolicyReasonDeprecatedMCPAuthentication,
		Message:            path + ".mcp.authentication is deprecated. Use spec.traffic.jwtAuthentication.mcp on an AgentgatewayPolicy instead.",
		ObservedGeneration: generation,
		LastTransitionTime: metav1.Now(),
	})
}

// MergeAncestors merges an existing ancestor with in incoming one. We preserve order, prune stale references set by our controller,
// and add any new references from our controller.
func MergeAncestors(controllerName string, existing []gwv1.PolicyAncestorStatus, incoming []gwv1.PolicyAncestorStatus) []gwv1.PolicyAncestorStatus {
	n := 0
	for _, x := range existing {
		if controllerName != string(x.ControllerName) {
			// Keep it as-is
			existing[n] = x
			n++
			continue
		}
		replacement := slices.IndexFunc(incoming, func(status gwv1.PolicyAncestorStatus) bool {
			return ParentRefEquals(status.AncestorRef, x.AncestorRef)
		})
		if replacement != -1 {
			// We found a replacement!
			existing[n] = incoming[replacement]
			incoming = slices.Delete(incoming, replacement)
			n++
		}
		// Else, do nothing and it will be filtered
	}
	existing = existing[:n]
	// Add all remaining ones.
	existing = append(existing, incoming...)
	// There is a max of 16. If we exceed this, insert an entry describing the truncation
	if len(existing) > 16 {
		lastOwned := -1
		for i := range min(len(existing), 16) {
			if string(existing[i].ControllerName) == controllerName {
				lastOwned = i
			}
		}
		if lastOwned == -1 {
			// We didn't own any of them... just truncate. :-(
			return existing[:16]
		}

		ignored := len(existing) - 15
		trimmed := make([]gwv1.PolicyAncestorStatus, 0, 16)
		trimmed = append(trimmed, existing[:lastOwned]...)
		trimmed = append(trimmed, existing[lastOwned+1:16]...)
		trimmed = append(trimmed, gwv1.PolicyAncestorStatus{
			AncestorRef: gwv1.ParentReference{
				Group: new(gwv1.Group("agentgateway.dev")),
				Name:  "StatusSummary",
			},
			ControllerName: gwv1.GatewayController(controllerName),
			Conditions: []metav1.Condition{
				{
					Type:    "StatusSummarized",
					Status:  metav1.ConditionTrue,
					Reason:  "StatusSummary",
					Message: fmt.Sprintf("%d AncestorRefs ignored due to max status size", ignored),
				},
			},
		})
		return trimmed
	}
	return existing
}

// ParentRefEquals treats omitted and defaulted group and kind as equal, since the API server defaults them on
// write and a stored ref must still match the one the translator builds.
func ParentRefEquals(a, b gwv1.ParentReference) bool {
	return reports.CompareParentReference(a, b) == 0
}

func SetAncestorStatus(
	pr gwv1.ParentReference,
	status *gwv1.PolicyStatus,
	generation int64,
	conds map[string]*Condition,
	controller gwv1.GatewayController,
) gwv1.PolicyAncestorStatus {
	currentAncestor := slices.FindFunc(status.Ancestors, func(ex gwv1.PolicyAncestorStatus) bool {
		return ex.ControllerName == controller && ParentRefEquals(ex.AncestorRef, pr)
	})
	var currentConds []metav1.Condition
	if currentAncestor != nil {
		currentConds = currentAncestor.Conditions
		pr = currentAncestor.AncestorRef
	}
	return gwv1.PolicyAncestorStatus{
		AncestorRef:    pr,
		ControllerName: controller,
		Conditions:     setConditions(generation, currentConds, conds),
	}
}

// setConditions sets the existingConditions with the new conditions
func setConditions(generation int64, existingConditions []metav1.Condition, conditions map[string]*Condition) []metav1.Condition {
	// Sort keys for deterministic ordering
	for _, k := range slices.Sort(maps.Keys(conditions)) {
		cond := conditions[k]
		setter := kstatus.UpdateConditionIfChanged
		if cond.SetOnce != "" {
			setter = func(conditions []metav1.Condition, condition metav1.Condition) []metav1.Condition {
				return kstatus.CreateCondition(conditions, condition, cond.SetOnce)
			}
		}
		// A Condition can be "negative polarity" (ex: ListenerInvalid) or "positive polarity" (ex:
		// ListenerValid), so in order to determine the status we should set each `Condition` defines its
		// default positive status. When there is an error, we will invert that. Example: If we have
		// Condition ListenerInvalid, the status will be set to StatusFalse. If an error is reported, it
		// will be inverted to StatusTrue to indicate listeners are invalid. See
		// https://github.com/kubernetes/community/blob/master/contributors/devel/sig-architecture/api-conventions.md#typical-status-properties
		// for more information
		if cond.Error != nil {
			existingConditions = setter(existingConditions, metav1.Condition{
				Type:               k,
				Status:             kstatus.InvertStatus(cond.Status),
				ObservedGeneration: generation,
				LastTransitionTime: metav1.Now(),
				Reason:             cond.Error.Reason,
				Message:            reports.BoundConditionMessage(cond.Error.Message),
			})
		} else {
			status := cond.Status
			if status == "" {
				status = kstatus.StatusTrue
			}
			existingConditions = setter(existingConditions, metav1.Condition{
				Type:               k,
				Status:             status,
				ObservedGeneration: generation,
				LastTransitionTime: metav1.Now(),
				Reason:             cond.Reason,
				Message:            reports.BoundConditionMessage(cond.Message),
			})
		}
	}
	return existingConditions
}
