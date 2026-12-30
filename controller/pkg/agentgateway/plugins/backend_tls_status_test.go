package plugins

import (
	"testing"
	"time"

	"istio.io/istio/pkg/kube/krt"
	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// backendTLSStatusFixture wires the minimal collections translatePoliciesForBackendTLS needs.
type backendTLSStatusFixture struct {
	collections *AgwCollections
	references  ReferenceIndex
	targetIndex krt.Index[utils.TypedNamespacedName, *gwv1.BackendTLSPolicy]
}

func newBackendTLSStatusFixture(t *testing.T, svcs []*corev1.Service, ancestors []*utils.AncestorBackend, policies []*gwv1.BackendTLSPolicy) backendTLSStatusFixture {
	t.Helper()
	collections := &AgwCollections{
		ConfigMaps:     krt.NewStaticCollection[*corev1.ConfigMap](nil, nil, krt.WithName("plugins/backendTLSStatusConfigMaps")),
		Secrets:        krt.NewStaticCollection[*corev1.Secret](nil, nil, krt.WithName("plugins/backendTLSStatusSecrets")),
		Services:       krt.NewStaticCollection[*corev1.Service](nil, svcs, krt.WithName("plugins/backendTLSStatusServices")),
		Gateways:       krt.NewStaticCollection[*gwv1.Gateway](nil, nil, krt.WithName("plugins/backendTLSStatusGateways")),
		Backends:       krt.NewStaticCollection[*agentgateway.AgentgatewayBackend](nil, nil, krt.WithName("plugins/backendTLSStatusBackends")),
		InferencePools: krt.NewStaticCollection[*inf.InferencePool](nil, nil, krt.WithName("plugins/backendTLSStatusPools")),
		ControllerName: "agentgateway.dev/controller",
	}
	ancestorCol := krt.NewStaticCollection[*utils.AncestorBackend](nil, ancestors, krt.WithName("plugins/backendTLSStatusAncestors"))
	ancestorsIdx := krt.NewIndex(ancestorCol, "ancestors", func(o *utils.AncestorBackend) []utils.TypedNamespacedName {
		return []utils.TypedNamespacedName{o.Backend}
	})
	attachmentCol := krt.NewStaticCollection[*RouteAttachment](nil, nil, krt.WithName("plugins/backendTLSStatusAttachments"))
	attachmentsIdx := krt.NewIndex(attachmentCol, "from", func(o *RouteAttachment) []utils.TypedNamespacedName {
		return []utils.TypedNamespacedName{o.From}
	})
	policyCol := krt.NewStaticCollection[*gwv1.BackendTLSPolicy](nil, policies, krt.WithName("plugins/backendTLSStatusPolicies"))
	targetIndex := krt.NewIndex(policyCol, "ancestors", func(o *gwv1.BackendTLSPolicy) []utils.TypedNamespacedName {
		var out []utils.TypedNamespacedName
		for _, e := range o.Spec.TargetRefs {
			out = append(out, utils.TypedNamespacedName{
				Name:      string(e.Name),
				Namespace: o.Namespace,
				Kind:      string(e.Kind),
			})
		}
		return out
	})
	return backendTLSStatusFixture{
		collections: collections,
		references:  BuildReferenceIndex(ancestorsIdx, attachmentsIdx, ReferenceTypes{}),
		targetIndex: targetIndex,
	}
}

func (f backendTLSStatusFixture) translate(btls *gwv1.BackendTLSPolicy) *gwv1.PolicyStatus {
	status, _ := translatePoliciesForBackendTLS(
		krt.TestingDummyContext{}, f.collections.ControllerName, f.references,
		f.collections.ConfigMaps, f.collections.ClusterTrustBundles, f.collections.Secrets,
		f.collections.Services, f.collections.Backends, f.collections.InferencePools, nil, f.targetIndex, f.collections.Gateways, btls)
	return status
}

func newBackendTLSPolicy(name string, created time.Time, targets ...gwv1.LocalPolicyTargetReferenceWithSectionName) *gwv1.BackendTLSPolicy {
	system := gwv1.WellKnownCACertificatesSystem
	return &gwv1.BackendTLSPolicy{
		Name:              name,
		Namespace:         "default",
		Generation:        1,
		UID:               types.UID(name),
		CreationTimestamp: metav1.NewTime(created),
		Spec: gwv1.BackendTLSPolicySpec{
			TargetRefs: targets,
			Validation: gwv1.BackendTLSPolicyValidation{
				Hostname:                "example.com",
				WellKnownCACertificates: &system,
			},
		},
	}
}

func serviceTarget(name string) gwv1.LocalPolicyTargetReferenceWithSectionName {
	return gwv1.LocalPolicyTargetReferenceWithSectionName{
		Kind: wellknown.ServiceKind,
		Name: gwv1.ObjectName(name),
	}
}

func findAncestor(t *testing.T, status *gwv1.PolicyStatus, kind, name string) gwv1.PolicyAncestorStatus {
	t.Helper()
	for _, a := range status.Ancestors {
		if a.AncestorRef.Kind != nil && string(*a.AncestorRef.Kind) == kind && string(a.AncestorRef.Name) == name {
			return a
		}
	}
	t.Fatalf("no ancestor %s/%s in %#v", kind, name, status.Ancestors)
	return gwv1.PolicyAncestorStatus{}
}

func assertCondition(t *testing.T, a gwv1.PolicyAncestorStatus, condType string, status metav1.ConditionStatus, reason string) {
	t.Helper()
	cond := meta.FindStatusCondition(a.Conditions, condType)
	if cond == nil {
		t.Fatalf("missing condition %s on %#v", condType, a.Conditions)
	}
	if cond.Status != status || cond.Reason != reason {
		t.Fatalf("condition %s = %s/%s, want %s/%s", condType, cond.Status, cond.Reason, status, reason)
	}
	if cond.ObservedGeneration != 1 {
		t.Fatalf("condition %s observedGeneration = %d, want 1", condType, cond.ObservedGeneration)
	}
}

// An unrouted target must still get a status entry against the target itself,
// otherwise the status subresource is never written (issue #4553).
func TestBackendTLSUnroutedTargetReportsFallbackAncestor(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), serviceTarget("svc"))
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{{Name: "svc", Namespace: "default"}},
		nil, []*gwv1.BackendTLSPolicy{btls})

	status := f.translate(btls)
	if len(status.Ancestors) != 1 {
		t.Fatalf("ancestors = %d, want 1: %#v", len(status.Ancestors), status.Ancestors)
	}
	a := findAncestor(t, status, wellknown.ServiceKind, "svc")
	if a.AncestorRef.Namespace == nil || string(*a.AncestorRef.Namespace) != "default" {
		t.Fatalf("ancestor namespace = %v, want default", a.AncestorRef.Namespace)
	}
	assertCondition(t, a, string(gwv1.PolicyConditionAccepted), metav1.ConditionTrue, string(gwv1.PolicyReasonAccepted))
	assertCondition(t, a, string(gwv1.BackendTLSPolicyConditionResolvedRefs), metav1.ConditionTrue, string(gwv1.BackendTLSPolicyReasonResolvedRefs))
}

// CA errors must not be discarded when no Gateway is attached.
func TestBackendTLSUnroutedInvalidCAReportsError(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), serviceTarget("svc"))
	btls.Spec.Validation.WellKnownCACertificates = nil
	btls.Spec.Validation.CACertificateRefs = []gwv1.LocalObjectReference{{Kind: "ConfigMap", Name: "missing"}}
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{{Name: "svc", Namespace: "default"}},
		nil, []*gwv1.BackendTLSPolicy{btls})

	status := f.translate(btls)
	a := findAncestor(t, status, wellknown.ServiceKind, "svc")
	assertCondition(t, a, string(gwv1.PolicyConditionAccepted), metav1.ConditionFalse, string(gwv1.BackendTLSPolicyReasonNoValidCACertificate))
	assertCondition(t, a, string(gwv1.BackendTLSPolicyConditionResolvedRefs), metav1.ConditionFalse, string(gwv1.BackendTLSPolicyReasonInvalidCACertificateRef))
}

// Gateway ancestors must carry the Gateway namespace, not default to the policy's.
func TestBackendTLSGatewayAncestorIncludesNamespace(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), serviceTarget("svc"))
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{{Name: "svc", Namespace: "default"}},
		[]*utils.AncestorBackend{{
			Gateway: types.NamespacedName{Namespace: "other-ns", Name: "gw"},
			Backend: utils.TypedNamespacedName{Namespace: "default", Name: "svc", Kind: wellknown.ServiceKind},
		}}, []*gwv1.BackendTLSPolicy{btls})

	status := f.translate(btls)
	a := findAncestor(t, status, wellknown.GatewayKind, "gw")
	if a.AncestorRef.Namespace == nil || string(*a.AncestorRef.Namespace) != "other-ns" {
		t.Fatalf("ancestor namespace = %v, want other-ns", a.AncestorRef.Namespace)
	}
}

// Pin: suppression is per policy. A policy mixing routed and unrouted targets
// reports only its Gateway ancestors (same known gap as kgateway#14659).
func TestBackendTLSMixedTargetsSuppressFallback(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), serviceTarget("routed"), serviceTarget("unrouted"))
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{
			{Name: "routed", Namespace: "default"},
			{Name: "unrouted", Namespace: "default"},
		},
		[]*utils.AncestorBackend{{
			Gateway: types.NamespacedName{Namespace: "default", Name: "gw"},
			Backend: utils.TypedNamespacedName{Namespace: "default", Name: "routed", Kind: wellknown.ServiceKind},
		}}, []*gwv1.BackendTLSPolicy{btls})

	status := f.translate(btls)
	if len(status.Ancestors) != 1 {
		t.Fatalf("ancestors = %d, want only the Gateway ancestor: %#v", len(status.Ancestors), status.Ancestors)
	}
	findAncestor(t, status, wellknown.GatewayKind, "gw")
}

// The conflicted loser must surface Conflicted on the fallback ancestor.
func TestBackendTLSConflictedUnroutedReportsConflicted(t *testing.T) {
	winner := newBackendTLSPolicy("older", time.Unix(1, 0), serviceTarget("svc"))
	loser := newBackendTLSPolicy("newer", time.Unix(10, 0), serviceTarget("svc"))
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{{Name: "svc", Namespace: "default"}},
		nil, []*gwv1.BackendTLSPolicy{winner, loser})

	status := f.translate(loser)
	a := findAncestor(t, status, wellknown.ServiceKind, "svc")
	assertCondition(t, a, string(gwv1.PolicyConditionAccepted), metav1.ConditionFalse, string(gwv1.PolicyReasonConflicted))
}

// A fallback ancestor for a target object that does not exist must say so.
func TestBackendTLSUnroutedMissingTargetReportsTargetNotFound(t *testing.T) {
	for _, kind := range []string{wellknown.ServiceKind, wellknown.AgentgatewayBackendGVK.Kind, wellknown.InferencePoolGVK.Kind} {
		t.Run(kind, func(t *testing.T) {
			group := gwv1.Group("")
			if kind == wellknown.AgentgatewayBackendGVK.Kind {
				group = gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)
			} else if kind == wellknown.InferencePoolGVK.Kind {
				group = gwv1.Group(wellknown.InferencePoolGVK.Group)
			}
			btls := newBackendTLSPolicy("tls", time.Unix(10, 0), gwv1.LocalPolicyTargetReferenceWithSectionName{
				Group: group, Kind: gwv1.Kind(kind), Name: "missing",
			})
			f := newBackendTLSStatusFixture(t, nil, nil, []*gwv1.BackendTLSPolicy{btls})

			status := f.translate(btls)
			a := findAncestor(t, status, kind, "missing")
			assertCondition(t, a, string(gwv1.PolicyConditionAccepted), metav1.ConditionFalse, string(gwv1.PolicyReasonTargetNotFound))
		})
	}
}

// An existing unrouted AgentgatewayBackend target is accepted.
func TestBackendTLSUnroutedExistingBackendAccepted(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), gwv1.LocalPolicyTargetReferenceWithSectionName{
		Group: gwv1.Group(wellknown.AgentgatewayBackendGVK.Group),
		Kind:  gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind),
		Name:  "entra-jwks",
	})
	f := newBackendTLSStatusFixture(t, nil, nil, []*gwv1.BackendTLSPolicy{btls})
	f.collections.Backends = krt.NewStaticCollection[*agentgateway.AgentgatewayBackend](nil, []*agentgateway.AgentgatewayBackend{
		{Name: "entra-jwks", Namespace: "default"},
	}, krt.WithName("plugins/backendTLSStatusBackendsExisting"))

	status := f.translate(btls)
	a := findAncestor(t, status, wellknown.AgentgatewayBackendGVK.Kind, "entra-jwks")
	assertCondition(t, a, string(gwv1.PolicyConditionAccepted), metav1.ConditionTrue, string(gwv1.PolicyReasonAccepted))
}

// When the last referencing route goes away, the stale Gateway ancestor must be
// replaced by the fallback, not left behind or emptied.
func TestBackendTLSFallbackReplacesStaleGatewayAncestor(t *testing.T) {
	btls := newBackendTLSPolicy("tls", time.Unix(10, 0), serviceTarget("svc"))
	btls.Status = gwv1.PolicyStatus{Ancestors: []gwv1.PolicyAncestorStatus{{
		AncestorRef: gwv1.ParentReference{
			Group:     new(gwv1.Group(wellknown.GatewayGroup)),
			Kind:      new(gwv1.Kind(wellknown.GatewayKind)),
			Namespace: new(gwv1.Namespace("default")),
			Name:      "gw",
		},
		ControllerName: gwv1.GatewayController("agentgateway.dev/controller"),
		Conditions: []metav1.Condition{{
			Type:               string(gwv1.PolicyConditionAccepted),
			Status:             metav1.ConditionTrue,
			Reason:             string(gwv1.PolicyReasonAccepted),
			LastTransitionTime: metav1.NewTime(time.Unix(1, 0)),
			ObservedGeneration: 1,
		}},
	}}}
	f := newBackendTLSStatusFixture(t,
		[]*corev1.Service{{Name: "svc", Namespace: "default"}},
		nil, []*gwv1.BackendTLSPolicy{btls})

	status := f.translate(btls)
	if len(status.Ancestors) != 1 {
		t.Fatalf("ancestors = %d, want only the fallback: %#v", len(status.Ancestors), status.Ancestors)
	}
	findAncestor(t, status, wellknown.ServiceKind, "svc")
}
