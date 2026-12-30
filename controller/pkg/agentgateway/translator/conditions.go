package translator

import (
	"github.com/agentgateway/krt/controllers"
	"istio.io/istio/pilot/pkg/model/kstatus"
	"istio.io/istio/pkg/config/protocol"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/maps"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
	"github.com/agentgateway/agentgateway/controller/pkg/slices"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// ParentErrorReason is the error string for a ParentError (reason parent could not be referenced)
type ParentErrorReason string

const (
	ParentErrorNotAccepted = ParentErrorReason(gwv1.RouteReasonNoMatchingParent)
	ParentErrorNotAllowed  = ParentErrorReason(gwv1.RouteReasonNotAllowedByListeners)
	ParentErrorNoHostname  = ParentErrorReason(gwv1.RouteReasonNoMatchingListenerHostname)
)

// ConfigErrorReason is the error string for a ConfigError (reason configuration is invalid)
type ConfigErrorReason = string

const (
	// InvalidTLS indicates an issue with TLS settings
	InvalidTLS       = ConfigErrorReason(gwv1.ListenerReasonInvalidCertificateRef)
	InvalidTLSCA     = ConfigErrorReason(gwv1.ListenerReasonInvalidCACertificateRef)
	InvalidTLSCAKind = ConfigErrorReason(gwv1.ListenerReasonInvalidCACertificateKind)
	// InvalidListenerRefNotPermitted indicates a listener reference was not permitted
	InvalidListenerRefNotPermitted = ConfigErrorReason(gwv1.ListenerReasonRefNotPermitted)
)

// ParentError represents that a parent could not be referenced
type ParentError struct {
	Reason  ParentErrorReason
	Message string
}

// ConfigError represents an invalid configuration that will be reported back to the user.
type ConfigError struct {
	Reason  ConfigErrorReason
	Message string
}

type Condition struct {
	// Reason defines the Reason to report on success. Ignored if error is set
	Reason string
	// Message defines the Message to report on success. Ignored if error is set
	Message string
	// Status defines the Status to report on success. The inverse will be set if error is set
	// If not set, will default to StatusTrue
	Status metav1.ConditionStatus
	// Error defines an Error state; the reason and message will be replaced with that of the Error and
	// the status inverted
	Error *ConfigError
	// SetOnce, if enabled, will only set the condition if it is not yet present or set to this reason
	SetOnce string
}

// SetConditions sets the existingConditions with the new conditions
func SetConditions(generation int64, existingConditions []metav1.Condition, conditions map[string]*Condition) []metav1.Condition {
	// Copy once up front and update in place; the caller's slice is never mutated.
	out := make([]metav1.Condition, len(existingConditions), len(existingConditions)+len(conditions))
	copy(out, existingConditions)
	// Sort keys for deterministic ordering
	for _, k := range slices.Sort(maps.Keys(conditions)) {
		cond := conditions[k]
		// A condition can be "negative polarity" (ex: ListenerInvalid) or "positive polarity" (ex:
		// ListenerValid), so in order to determine the status we should set each `condition` defines its
		// default positive status. When there is an error, we will invert that. Example: If we have
		// condition ListenerInvalid, the status will be set to StatusFalse. If an error is reported, it
		// will be inverted to StatusTrue to indicate listeners are invalid. See
		// https://github.com/kubernetes/community/blob/master/contributors/devel/sig-architecture/api-conventions.md#typical-status-properties
		// for more information
		c := metav1.Condition{
			Type:               k,
			ObservedGeneration: generation,
			LastTransitionTime: metav1.Now(),
		}
		if cond.Error != nil {
			c.Status = kstatus.InvertStatus(cond.Status)
			c.Reason = cond.Error.Reason
			c.Message = cond.Error.Message
		} else {
			c.Status = cond.Status
			if c.Status == "" {
				c.Status = kstatus.StatusTrue
			}
			c.Reason = cond.Reason
			c.Message = cond.Message
		}

		c.Message = reports.BoundConditionMessage(c.Message)

		idx := slices.IndexFunc(out, func(e metav1.Condition) bool {
			return e.Type == k
		})
		switch {
		case idx == -1:
			out = append(out, c)
		case cond.SetOnce != "":
			// Only overwrite a condition still holding its default (SetOnce) reason.
			if out[idx].Reason == cond.SetOnce {
				out[idx] = c
			}
		default:
			existing := out[idx]
			if existing.Status == c.Status {
				if existing.Message == c.Message && existing.ObservedGeneration == c.ObservedGeneration {
					continue
				}
				// retain LastTransitionTime if status is not changed
				c.LastTransitionTime = existing.LastTransitionTime
			}
			out[idx] = c
		}
	}
	return out
}

func reportListenerCondition(index int, l gwv1.Listener, obj controllers.Object,
	statusListeners []gwv1.ListenerStatus, conditions map[string]*Condition,
	modelKinds []schema.GroupVersionKind,
) []gwv1.ListenerStatus {
	for index >= len(statusListeners) {
		statusListeners = append(statusListeners, gwv1.ListenerStatus{})
	}
	cond := statusListeners[index].Conditions
	supported, valid := GenerateSupportedKinds(l, modelKinds)
	if !valid {
		conditions[string(gwv1.ListenerConditionResolvedRefs)] = &Condition{
			Reason:  string(gwv1.ListenerReasonInvalidRouteKinds),
			Status:  metav1.ConditionFalse,
			Message: "Invalid route kinds",
		}
	}
	statusListeners[index] = gwv1.ListenerStatus{
		Name:           l.Name,
		SupportedKinds: supported,
		Conditions:     SetConditions(obj.GetGeneration(), cond, conditions),
	}
	return statusListeners
}

// GenerateSupportedKinds returns the supported kinds for the listener. modelKinds
// lists the model route kinds a listener may opt into.
func GenerateSupportedKinds(l gwv1.Listener, modelKinds []schema.GroupVersionKind) ([]gwv1.RouteGroupKind, bool) {
	supported := []gwv1.RouteGroupKind{}
	switch l.Protocol {
	case gwv1.HTTPProtocolType, gwv1.HTTPSProtocolType:
		// Only terminate allowed, so its always HTTP
		supported = []gwv1.RouteGroupKind{
			toRouteKind(wellknown.HTTPRouteGVK),
			toRouteKind(wellknown.GRPCRouteGVK),
		}
		// Models are opt-in: they are not part of the default route kinds. Listing any
		// model kind in allowedRoutes admits every model kind.
		if listsModelKind(l, modelKinds) {
			for _, gvk := range modelKinds {
				supported = append(supported, toRouteKind(gvk))
			}
		}
	case gwv1.TCPProtocolType:
		supported = []gwv1.RouteGroupKind{toRouteKind(wellknown.TCPRouteGVK)}
	case gwv1.TLSProtocolType:
		supported = []gwv1.RouteGroupKind{toRouteKind(wellknown.TLSRouteGVK)}
		if l.TLS != nil && l.TLS.Mode != nil && *l.TLS.Mode == gwv1.TLSModeTerminate {
			supported = append(supported, toRouteKind(wellknown.TCPRouteGVK))
		}
	case gwv1.UDPProtocolType:
		supported = []gwv1.RouteGroupKind{toRouteKind(wellknown.UDPRouteGVK)}
	case gwv1.ProtocolType(protocol.HBONE):
		// HBONE is a tunnel terminator — routes attach to inner listeners, not here.
		supported = []gwv1.RouteGroupKind{}
	}
	if l.AllowedRoutes != nil && len(l.AllowedRoutes.Kinds) > 0 {
		// We need to filter down to only ones we actually support
		// Model kinds are only in supported when one is listed, and then all are kept.
		intersection := []gwv1.RouteGroupKind{}
		for _, s := range supported {
			if isRouteKind(modelKinds, s) || slices.ContainsFunc(l.AllowedRoutes.Kinds, func(kind gwv1.RouteGroupKind) bool {
				return routeGroupKindEqual(s, kind)
			}) {
				intersection = append(intersection, s)
			}
		}
		valid := !slices.ContainsFunc(l.AllowedRoutes.Kinds, func(kind gwv1.RouteGroupKind) bool {
			return !slices.ContainsFunc(intersection, func(s gwv1.RouteGroupKind) bool { return routeGroupKindEqual(s, kind) })
		})
		return intersection, valid
	}
	return supported, true
}

// listsModelKind reports whether the listener's allowedRoutes lists any model kind.
func listsModelKind(l gwv1.Listener, modelKinds []schema.GroupVersionKind) bool {
	return l.AllowedRoutes != nil && slices.ContainsFunc(l.AllowedRoutes.Kinds, func(kind gwv1.RouteGroupKind) bool {
		return isRouteKind(modelKinds, kind)
	})
}

func isRouteKind(kinds []schema.GroupVersionKind, kind gwv1.RouteGroupKind) bool {
	return slices.ContainsFunc(kinds, func(gvk schema.GroupVersionKind) bool {
		return routeGroupKindEqual(toRouteKind(gvk), kind)
	})
}
