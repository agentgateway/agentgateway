//go:build e2e

package e2e_test

import (
	"fmt"
	"net/http"
	"testing"

	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/retry"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/utils/ptr"
	"sigs.k8s.io/controller-runtime/pkg/client"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/test/e2e/base"
)

func TestBackendTLSPolicyAndStatus(tt *testing.T) {
	t := New(tt, base.WithMinGwApiVersion(base.GwApiRequireBackendTLSPolicy))
	t.Apply(
		manifest("backendtls", "configmap.yaml"),
		manifest("backendtls", "base.yaml"),
	)

	backendTLSPolicy := &gwv1.BackendTLSPolicy{
		Name:      "tls-policy",
		Namespace: base.Namespace,
	}
	err := t.TestInstallation.ClusterContext.ControllerClient.Get(t.Ctx, client.ObjectKeyFromObject(backendTLSPolicy), backendTLSPolicy)
	assert.NoError(t, err)

	t.Send("example.com", base.ExpectOK())
	t.Send("example2.com", base.ExpectOK())
	t.Send("foo.com", base.Expect(http.StatusMovedPermanently))

	assertBackendTLSPolicyStatus(t, backendTLSPolicy, metav1.Condition{
		Type:               agentgateway.PolicyConditionAccepted,
		Status:             metav1.ConditionTrue,
		Reason:             string(gwv1.PolicyReasonAccepted),
		ObservedGeneration: backendTLSPolicy.Generation,
	})

	t.Delete(manifest("backendtls", "configmap.yaml"))

	assertBackendTLSPolicyStatus(t, backendTLSPolicy, metav1.Condition{
		Type:               string(gwv1.PolicyConditionAccepted),
		Status:             metav1.ConditionFalse,
		Reason:             string(gwv1.BackendTLSPolicyReasonNoValidCACertificate),
		ObservedGeneration: backendTLSPolicy.Generation,
	})
}

// A BackendTLSPolicy whose target no route references must still get a status ancestor
// against the target itself, and switch to the Gateway ancestor once routed (issue #4553).
func TestBackendTLSPolicyUnroutedStatus(tt *testing.T) {
	t := New(tt, base.WithMinGwApiVersion(base.GwApiRequireBackendTLSPolicy))
	t.Apply(manifest("backendtls", "unrouted.yaml"))

	policy := &gwv1.BackendTLSPolicy{
		Name:      "unrouted-tls-policy",
		Namespace: base.Namespace,
	}
	err := t.TestInstallation.ClusterContext.ControllerClient.Get(t.Ctx, client.ObjectKeyFromObject(policy), policy)
	assert.NoError(t, err)
	accepted := metav1.Condition{
		Type:               string(gwv1.PolicyConditionAccepted),
		Status:             metav1.ConditionTrue,
		Reason:             string(gwv1.PolicyReasonAccepted),
		ObservedGeneration: policy.Generation,
	}
	targetRef := gwv1.ParentReference{
		Group:     ptr.To(gwv1.Group("agentgateway.dev")),
		Kind:      ptr.To(gwv1.Kind("AgentgatewayBackend")),
		Namespace: ptr.To(gwv1.Namespace(base.Namespace)),
		Name:      "unrouted-backend",
	}
	assertBackendTLSPolicyAncestor(t, policy, targetRef, accepted)

	t.Apply(manifest("backendtls", "unrouted-route.yaml"))
	gatewayRef := gwv1.ParentReference{
		Group:     ptr.To(gwv1.Group("gateway.networking.k8s.io")),
		Kind:      ptr.To(gwv1.Kind("Gateway")),
		Namespace: ptr.To(gwv1.Namespace(base.Namespace)),
		Name:      "gateway",
	}
	assertBackendTLSPolicyAncestor(t, policy, gatewayRef, accepted)

	t.Delete(manifest("backendtls", "unrouted-route.yaml"))
	assertBackendTLSPolicyAncestor(t, policy, targetRef, accepted)
}

func assertBackendTLSPolicyAncestor(t base.Test, policy *gwv1.BackendTLSPolicy, ref gwv1.ParentReference, inCondition metav1.Condition) {
	t.Helper()
	retry.UntilSuccessOrFail(t, func() error {
		tlsPol := &gwv1.BackendTLSPolicy{}
		if err := t.TestInstallation.ClusterContext.ControllerClient.Get(t.Ctx, client.ObjectKeyFromObject(policy), tlsPol); err != nil {
			return err
		}
		if len(tlsPol.Status.Ancestors) != 1 {
			return fmt.Errorf("ancestors length = %d, want 1", len(tlsPol.Status.Ancestors))
		}
		got := tlsPol.Status.Ancestors[0].AncestorRef
		if ptr.Deref(got.Group, "") != ptr.Deref(ref.Group, "") ||
			ptr.Deref(got.Kind, "") != ptr.Deref(ref.Kind, "") ||
			ptr.Deref(got.Namespace, "") != ptr.Deref(ref.Namespace, "") ||
			got.Name != ref.Name {
			return fmt.Errorf("ancestor ref = %+v, want %+v", got, ref)
		}
		cond := meta.FindStatusCondition(tlsPol.Status.Ancestors[0].Conditions, inCondition.Type)
		if cond == nil {
			return fmt.Errorf("policy should have condition %s", inCondition.Type)
		}
		if cond.Status != inCondition.Status || cond.Reason != inCondition.Reason || cond.ObservedGeneration != inCondition.ObservedGeneration {
			return fmt.Errorf("condition = %+v, want status=%s reason=%s observedGeneration=%d", cond, inCondition.Status, inCondition.Reason, inCondition.ObservedGeneration)
		}
		return nil
	})
}

func assertBackendTLSPolicyStatus(t base.Test, policy *gwv1.BackendTLSPolicy, inCondition metav1.Condition) {
	t.Helper()
	retry.UntilSuccessOrFail(t, func() error {
		tlsPol := &gwv1.BackendTLSPolicy{}
		objKey := client.ObjectKeyFromObject(policy)
		if err := t.TestInstallation.ClusterContext.ControllerClient.Get(t.Ctx, objKey, tlsPol); err != nil {
			return err
		}

		if len(tlsPol.Status.Ancestors) != 1 {
			return fmt.Errorf("ancestors length = %d, want 1", len(tlsPol.Status.Ancestors))
		}
		expectedAncestorRefs := []gwv1.ParentReference{
			{
				Group: ptr.To(gwv1.Group("gateway.networking.k8s.io")),
				Kind:  ptr.To(gwv1.Kind("Gateway")),
				Name:  gwv1.ObjectName("gateway"),
			},
		}

		for i, ancestor := range tlsPol.Status.Ancestors {
			expectedRef := expectedAncestorRefs[i] //nolint:gosec // Safe: len(Ancestors) == 1 checked above, expectedAncestorRefs has 1 element
			if ancestor.AncestorRef.Group == nil || expectedRef.Group == nil || *ancestor.AncestorRef.Group != *expectedRef.Group ||
				ancestor.AncestorRef.Kind == nil || expectedRef.Kind == nil || *ancestor.AncestorRef.Kind != *expectedRef.Kind ||
				ancestor.AncestorRef.Name != expectedRef.Name {
				return fmt.Errorf("ancestor ref = %+v, want %+v", ancestor.AncestorRef, expectedRef)
			}

			if len(ancestor.Conditions) != 2 {
				return fmt.Errorf("ancestor conditions length = %d, want 2", len(ancestor.Conditions))
			}
			cond := meta.FindStatusCondition(ancestor.Conditions, inCondition.Type)
			if cond == nil {
				return fmt.Errorf("policy should have condition %s", inCondition.Type)
			}
			if cond.Status != inCondition.Status || cond.Reason != inCondition.Reason || cond.ObservedGeneration != inCondition.ObservedGeneration {
				return fmt.Errorf("condition = %+v, want status=%s reason=%s observedGeneration=%d", cond, inCondition.Status, inCondition.Reason, inCondition.ObservedGeneration)
			}
		}
		return nil
	})
}
