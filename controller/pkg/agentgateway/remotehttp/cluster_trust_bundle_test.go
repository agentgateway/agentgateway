package remotehttp_test

import (
	"context"
	"crypto/x509"
	"testing"

	"github.com/agentgateway/krt"
	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/test"
	certificatesv1 "k8s.io/api/certificates/v1"
	corev1 "k8s.io/api/core/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/policyselection"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/testutils"
)

const testTrustBundleName = "example.com:ca:primary-bundle"

func TestResolveBackendTLSPolicyCAReferences(t *testing.T) {
	const namespace = "default"
	validCA := testCAPEM(t)
	configMapRef := gwv1.LocalObjectReference{Group: "", Kind: "ConfigMap", Name: "ca"}
	trustBundleRef := gwv1.LocalObjectReference{Group: "certificates.k8s.io", Kind: "ClusterTrustBundle", Name: testTrustBundleName}
	tests := []struct {
		name    string
		ref     gwv1.LocalObjectReference
		source  any
		wantErr string
	}{
		{
			name:   "ConfigMap",
			ref:    configMapRef,
			source: &corev1.ConfigMap{Name: "ca", Namespace: namespace, Data: map[string]string{"ca.crt": string(validCA)}},
		},
		{
			name:    "missing ConfigMap",
			ref:     configMapRef,
			wantErr: "ConfigMap default/ca not found",
		},
		{
			name:   "ClusterTrustBundle",
			ref:    trustBundleRef,
			source: &certificatesv1.ClusterTrustBundle{Name: testTrustBundleName, Spec: certificatesv1.ClusterTrustBundleSpec{TrustBundle: string(validCA)}},
		},
		{
			name:    "missing ClusterTrustBundle",
			ref:     trustBundleRef,
			wantErr: "ClusterTrustBundle " + testTrustBundleName + " not found",
		},
		{
			name:    "ClusterTrustBundle without certificates",
			ref:     trustBundleRef,
			source:  &certificatesv1.ClusterTrustBundle{Name: testTrustBundleName, Spec: certificatesv1.ClusterTrustBundleSpec{TrustBundle: "invalid"}},
			wantErr: "error appending CA cert from ClusterTrustBundle " + testTrustBundleName,
		},
		{
			name:    "unsupported kind",
			ref:     gwv1.LocalObjectReference{Group: "", Kind: "Secret", Name: "ca"},
			wantErr: `unsupported CA certificate reference kind "Secret"`,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			inputs := []any{
				testService([]corev1.ServicePort{{Name: "https", Port: 8443}}),
				testBackendTLSPolicy(namespace, tt.ref),
			}
			if tt.source != nil {
				inputs = append(inputs, tt.source)
			}
			ctx := testutils.BuildMockPolicyContext(t, inputs)
			resolved, err := testutils.BuildRemoteHTTPResolver(ctx.Collections).Resolve(ctx.Krt, remotehttp.ResolveInput{
				ParentName:       "test",
				DefaultNamespace: namespace,
				BackendRef:       &gwv1.BackendObjectReference{Name: "oauth2-discovery", Kind: kindPtr("Service"), Port: port(8443)},
				Path:             "/",
			})
			if tt.wantErr != "" {
				require.ErrorContains(t, err, tt.wantErr)
				return
			}
			require.NoError(t, err)
			require.NotEmpty(t, resolved.Target.Transport.CABundleHash)
			wantRoots := x509.NewCertPool()
			require.True(t, wantRoots.AppendCertsFromPEM(validCA))
			require.True(t, wantRoots.Equal(resolved.TLSConfig.RootCAs))
		})
	}
}

func TestResolveClusterTrustBundleWithoutAPI(t *testing.T) {
	const namespace = "default"
	ctx := testutils.BuildMockPolicyContext(t, []any{
		testService([]corev1.ServicePort{{Name: "https", Port: 8443}}),
		testBackendTLSPolicy(namespace, gwv1.LocalObjectReference{Group: "certificates.k8s.io", Kind: "ClusterTrustBundle", Name: testTrustBundleName}),
	})
	resolver := remotehttp.NewResolver(remotehttp.Inputs{
		ConfigMaps:     ctx.Collections.ConfigMaps,
		Secrets:        ctx.Collections.Secrets,
		Services:       ctx.Collections.Services,
		PolicySelector: policyselection.NewSelector(ctx.Collections.AgentgatewayPolicies, ctx.Collections.BackendTLSPolicies),
	})

	_, err := resolver.Resolve(ctx.Krt, remotehttp.ResolveInput{
		ParentName:       "test",
		DefaultNamespace: namespace,
		BackendRef:       &gwv1.BackendObjectReference{Name: "oauth2-discovery", Kind: kindPtr("Service"), Port: port(8443)},
		Path:             "/",
	})
	require.ErrorContains(t, err, "the cluster does not serve the ClusterTrustBundle API")
}

func TestResolveClusterTrustBundleCAReactsToRotation(t *testing.T) {
	const namespace = "default"
	stop := test.NewStop(t)
	bundle := &certificatesv1.ClusterTrustBundle{Name: testTrustBundleName, Spec: certificatesv1.ClusterTrustBundleSpec{TrustBundle: string(testCAPEM(t))}}
	services := krt.NewStaticCollection(nil, []*corev1.Service{
		testService([]corev1.ServicePort{{Name: "https", Port: 8443}}),
	}, krt.WithStop(stop))
	bundles := krt.NewMutableCollection(nil, []*certificatesv1.ClusterTrustBundle{bundle}, krt.WithStop(stop))
	configMaps := krt.NewStaticCollection[*corev1.ConfigMap](nil, nil, krt.WithStop(stop))
	secrets := krt.NewStaticCollection[*corev1.Secret](nil, nil, krt.WithStop(stop))
	agwPolicies := krt.NewStaticCollection[*agentgateway.AgentgatewayPolicy](nil, nil, krt.WithStop(stop))
	backendTLSPolicies := krt.NewStaticCollection(nil, []*gwv1.BackendTLSPolicy{
		testBackendTLSPolicy(namespace, gwv1.LocalObjectReference{Group: "certificates.k8s.io", Kind: "ClusterTrustBundle", Name: testTrustBundleName}),
	}, krt.WithStop(stop))
	resolver := remotehttp.NewResolver(remotehttp.Inputs{
		ConfigMaps:          configMaps,
		ClusterTrustBundles: bundles.AsCollection(),
		Secrets:             secrets,
		Services:            services,
		PolicySelector:      policyselection.NewSelector(agwPolicies, backendTLSPolicies),
	})
	resolved := krt.NewCollection(backendTLSPolicies, func(ctx krt.HandlerContext, policy *gwv1.BackendTLSPolicy) *resolvedCABundleHash {
		target, err := resolver.Resolve(ctx, remotehttp.ResolveInput{
			ParentName:       policy.Name,
			DefaultNamespace: namespace,
			BackendRef:       &gwv1.BackendObjectReference{Name: "oauth2-discovery", Kind: kindPtr("Service"), Port: port(8443)},
			Path:             "/",
		})
		if err != nil {
			return &resolvedCABundleHash{Key: policy.Name, Err: err.Error()}
		}
		return &resolvedCABundleHash{Key: policy.Name, Hash: target.Target.Transport.CABundleHash}
	}, krt.WithStop(stop))

	hashes := make(chan resolvedCABundleHash, 2)
	registration := resolved.Register(func(_ context.Context, event krt.Event[resolvedCABundleHash]) {
		hashes <- event.Latest()
	})
	t.Cleanup(registration.UnregisterHandler)

	initial := <-hashes
	require.Empty(t, initial.Err)
	require.NotEmpty(t, initial.Hash)

	rotated := bundle.DeepCopy()
	rotated.Spec.TrustBundle = string(testCAPEM(t))
	bundles.UpdateObject(rotated)

	updated := <-hashes
	require.Empty(t, updated.Err)
	require.NotEqual(t, initial.Hash, updated.Hash)
}

func testBackendTLSPolicy(namespace string, ref gwv1.LocalObjectReference) *gwv1.BackendTLSPolicy {
	return &gwv1.BackendTLSPolicy{
		Name: "oauth2-discovery-tls", Namespace: namespace,
		Spec: gwv1.BackendTLSPolicySpec{
			TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
				Group: "", Kind: "Service", Name: "oauth2-discovery",
			}},
			Validation: gwv1.BackendTLSPolicyValidation{
				Hostname:          "oauth2-discovery.default.svc.cluster.local",
				CACertificateRefs: []gwv1.LocalObjectReference{ref},
			},
		},
	}
}
