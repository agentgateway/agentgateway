package policyselection

import (
	"testing"

	"github.com/stretchr/testify/require"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

func TestSectionMatcher(t *testing.T) {
	matcher := newSectionMatcher([]string{"8443", "https"})

	require.Equal(t, sectionWholeResourceMatch, matcher.Match(nil))
	require.Equal(t, sectionExactMatch, matcher.Match(new(gwv1.SectionName("https"))))
	require.Equal(t, sectionNoMatch, matcher.Match(new(gwv1.SectionName("http"))))
}

func TestBestMatchingBackendTLSAgentgatewayPolicy(t *testing.T) {
	older := &agentgateway.AgentgatewayPolicy{
		Name:              "older-whole",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(10, 0),
		Spec: agentgateway.AgentgatewayPolicySpec{
			TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
				Group: gwv1.Group(""),
				Kind:  gwv1.Kind("Service"),
				Name:  gwv1.ObjectName("oauth2"),
			}},
			Backend: &agentgateway.BackendPolicy{
				TLS: &agentgateway.BackendTLS{},
			},
		},
	}
	newerExact := &agentgateway.AgentgatewayPolicy{
		Name:              "newer-exact",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(20, 0),
		Spec: agentgateway.AgentgatewayPolicySpec{
			TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
				Group:       gwv1.Group(""),
				Kind:        gwv1.Kind("Service"),
				Name:        gwv1.ObjectName("oauth2"),
				SectionName: new(gwv1.SectionName("https")),
			}},
			Backend: &agentgateway.BackendPolicy{
				TLS: &agentgateway.BackendTLS{},
			},
		},
	}
	matcher := newSectionMatcher([]string{"https"})

	selected := bestMatchingBackendTLSAgentgatewayPolicy(
		[]*agentgateway.AgentgatewayPolicy{older, newerExact},
		"",
		"Service",
		"oauth2",
		matcher,
	)
	require.Same(t, newerExact, selected)

	olderExact := older.DeepCopy()
	olderExact.Name = "older-exact"
	olderExact.Spec.TargetRefs[0].SectionName = new(gwv1.SectionName("https"))
	selected = bestMatchingBackendTLSAgentgatewayPolicy(
		[]*agentgateway.AgentgatewayPolicy{olderExact, newerExact},
		"",
		"Service",
		"oauth2",
		matcher,
	)
	require.Same(t, olderExact, selected)
}

func TestBestMatchingBackendTLSPolicy(t *testing.T) {
	whole := &gwv1.BackendTLSPolicy{
		Name:              "whole",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(10, 0),
		Spec: gwv1.BackendTLSPolicySpec{
			TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
				Group: gwv1.Group(""),
				Kind:  gwv1.Kind("Service"),
				Name:  gwv1.ObjectName("oauth2"),
			}},
		},
	}
	exact := &gwv1.BackendTLSPolicy{
		Name:              "exact",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(20, 0),
		Spec: gwv1.BackendTLSPolicySpec{
			TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
				Group:       gwv1.Group(""),
				Kind:        gwv1.Kind("Service"),
				Name:        gwv1.ObjectName("oauth2"),
				SectionName: new(gwv1.SectionName("https")),
			}},
		},
	}
	matcher := newSectionMatcher([]string{"https"})

	selected := bestMatchingBackendTLSPolicy(
		[]*gwv1.BackendTLSPolicy{whole, exact},
		"",
		"Service",
		"oauth2",
		matcher,
	)
	require.Same(t, exact, selected)
}

func TestHasHigherPriority(t *testing.T) {
	older := &gwv1.BackendTLSPolicy{
		Name:              "older",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(10, 0),
	}
	newer := &gwv1.BackendTLSPolicy{
		Name:              "newer",
		Namespace:         "default",
		CreationTimestamp: metav1.Unix(20, 0),
	}

	require.True(t, HasHigherPriority(older, newer))
	require.False(t, HasHigherPriority(newer, older))
}
