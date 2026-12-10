package plugins

import (
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/test/util/assert"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

func backendTLSPolicy(tls *agentgateway.BackendTLS) *agentgateway.AgentgatewayPolicy {
	return &agentgateway.AgentgatewayPolicy{
		Namespace: "default", Name: "backend-tls",
		Spec: agentgateway.AgentgatewayPolicySpec{
			Backend: &agentgateway.BackendPolicy{
				TLS: tls,
			},
		},
	}
}

func TestTranslateBackendTLSMtlsCertificateFile(t *testing.T) {
	ctx := PolicyCtx{}
	policy := backendTLSPolicy(&agentgateway.BackendTLS{
		MtlsCertificateRef: []agentgateway.BackendTLSCertificateRef{{
			Kind: "File",
			File: &agentgateway.BackendTLSFile{
				Cert: "/etc/agentgateway/certs/tls.crt",
				Key:  "/etc/agentgateway/certs/tls.key",
				Root: "/etc/agentgateway/certs/ca.crt",
			},
		}},
	})

	got, err := translateBackendTLS(ctx, policy)
	assert.NoError(t, err)

	btls := got.GetBackend().GetBackendTls()
	assert.Equal(t, btls.GetCertPath(), "/etc/agentgateway/certs/tls.crt")
	assert.Equal(t, btls.GetKeyPath(), "/etc/agentgateway/certs/tls.key")
	assert.Equal(t, btls.GetRootPath(), "/etc/agentgateway/certs/ca.crt")
	// The controller only forwards paths; it must not read the files.
	assert.Equal(t, len(btls.GetCert()), 0)
	assert.Equal(t, len(btls.GetKey()), 0)
}

func TestTranslateBackendTLSMtlsCertificateFileWithoutRoot(t *testing.T) {
	ctx := PolicyCtx{}
	policy := backendTLSPolicy(&agentgateway.BackendTLS{
		MtlsCertificateRef: []agentgateway.BackendTLSCertificateRef{{
			Kind: "File",
			File: &agentgateway.BackendTLSFile{
				Cert: "/etc/agentgateway/certs/tls.crt",
				Key:  "/etc/agentgateway/certs/tls.key",
			},
		}},
	})

	got, err := translateBackendTLS(ctx, policy)
	assert.NoError(t, err)

	btls := got.GetBackend().GetBackendTls()
	assert.Equal(t, btls.GetCertPath(), "/etc/agentgateway/certs/tls.crt")
	assert.Equal(t, btls.GetKeyPath(), "/etc/agentgateway/certs/tls.key")
	assert.Equal(t, btls.GetRootPath(), "")
}

func activationPolicy(maxWait time.Duration, maxPending int32) *agentgateway.AgentgatewayPolicy {
	return &agentgateway.AgentgatewayPolicy{
		Namespace: "default", Name: "activation",
		Spec: agentgateway.AgentgatewayPolicySpec{
			Backend: &agentgateway.BackendPolicy{Activation: &agentgateway.BackendActivation{
				MaxWait:            agentgateway.Duration{Duration: maxWait},
				MaxPendingRequests: maxPending,
			}},
		},
	}
}

func TestTranslateBackendActivation(t *testing.T) {
	cases := []struct {
		maxWait    time.Duration
		maxPending int32
	}{
		{time.Millisecond, 1},
		{1500 * time.Millisecond, 7},
		{2 * time.Minute, 1024},
	}
	for _, tt := range cases {
		got, err := translateBackendPolicyToAgw(PolicyCtx{}, activationPolicy(tt.maxWait, tt.maxPending))
		assert.NoError(t, err)
		assert.Equal(t, len(got), 1)
		assert.Equal(t, got[0].GetKey(), "backend/default/activation:activation")
		activation := got[0].GetBackend().GetActivation()
		assert.Equal(t, activation.GetMaxWait().AsDuration(), tt.maxWait)
		assert.Equal(t, activation.GetMaxPendingRequests(), uint32(tt.maxPending)) //nolint:gosec // G115: test values are between 1 and 1024
	}
}

func TestTranslateBackendActivationRejectsInvalidFields(t *testing.T) {
	const (
		errMaxWait    = "maxWait must be set and between 1ms and 2m"
		errMaxPending = "maxPendingRequests must be set and between 1 and 1024"
	)
	cases := []struct {
		name       string
		maxWait    time.Duration
		maxPending int32
		wantErr    string
	}{
		{"zero maxWait", 0, 1, errMaxWait},
		{"negative maxWait", -time.Second, 1, errMaxWait},
		{"maxWait below 1ms", 500 * time.Microsecond, 1, errMaxWait},
		{"maxWait above 2m", 121 * time.Second, 1, errMaxWait},
		{"zero maxPendingRequests", time.Second, 0, errMaxPending},
		{"negative maxPendingRequests", time.Second, -1, errMaxPending},
		{"maxPendingRequests above 1024", time.Second, 1025, errMaxPending},
	}
	for _, tt := range cases {
		t.Run(tt.name, func(t *testing.T) {
			got, err := translateBackendPolicyToAgw(PolicyCtx{}, activationPolicy(tt.maxWait, tt.maxPending))
			require.ErrorContains(t, err, tt.wantErr)
			assert.Equal(t, len(got), 0)
		})
	}
}

func TestTranslateBackendActivationRejectsDisallowedTargetKinds(t *testing.T) {
	const wantErr = "backend.activation may only target a Service, HTTPRoute, or GRPCRoute"
	for _, kind := range []string{"Gateway", "ListenerSet", "AgentgatewayBackend", "InferencePool"} {
		t.Run("targetRef/"+kind, func(t *testing.T) {
			policy := activationPolicy(30*time.Second, 10)
			policy.Spec.TargetRefs = []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
				Kind: gwv1.Kind(kind),
				Name: "dummy",
			}}
			got, err := translateBackendPolicyToAgw(PolicyCtx{}, policy)
			require.ErrorContains(t, err, wantErr)
			assert.Equal(t, len(got), 0)
		})
		t.Run("targetSelector/"+kind, func(t *testing.T) {
			policy := activationPolicy(30*time.Second, 10)
			policy.Spec.TargetSelectors = []agentgateway.LocalPolicyTargetSelectorWithSectionName{{
				Kind:        gwv1.Kind(kind),
				MatchLabels: map[string]string{"app": "dummy"},
			}}
			got, err := translateBackendPolicyToAgw(PolicyCtx{}, policy)
			require.ErrorContains(t, err, wantErr)
			assert.Equal(t, len(got), 0)
		})
	}
}
