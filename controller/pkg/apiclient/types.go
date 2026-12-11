package apiclient

import (
	"context"
	"slices"
	"sync"

	"github.com/Masterminds/semver/v3"
	"istio.io/istio/pkg/config/schema/gatewayapi"
	"istio.io/istio/pkg/config/schema/kubeclient"
	"istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/kube/kubetypes"
	certificatesv1 "k8s.io/api/certificates/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/watch"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	agwv1alpha1 "github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// RegisterTypes registers all the types used by our API Client.
// The registry is an unsynchronized global map, so this only runs once.
var RegisterTypes = sync.OnceFunc(func() {
	kubeclient.Register(
		wellknown.ClusterTrustBundleGVR,
		wellknown.ClusterTrustBundleGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, _ string, o metav1.ListOptions) (runtime.Object, error) {
			return c.Kube().CertificatesV1().ClusterTrustBundles().List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, _ string, o metav1.ListOptions) (watch.Interface, error) {
			return c.Kube().CertificatesV1().ClusterTrustBundles().Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, _ string) kubetypes.WriteAPI[*certificatesv1.ClusterTrustBundle] {
			return c.Kube().CertificatesV1().ClusterTrustBundles()
		},
	)
	kubeclient.Register(
		wellknown.AgentgatewayModelGVR,
		wellknown.AgentgatewayModelGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayModels(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayModels(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*agwv1alpha1.AgentgatewayModel] {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayModels(namespace)
		},
	)
	kubeclient.Register(
		wellknown.AgentgatewayPolicyGVR,
		wellknown.AgentgatewayPolicyGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayPolicies(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayPolicies(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*agwv1alpha1.AgentgatewayPolicy] {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayPolicies(namespace)
		},
	)
	kubeclient.Register(
		wellknown.AgentgatewayBackendGVR,
		wellknown.AgentgatewayBackendGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayBackends(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayBackends(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*agwv1alpha1.AgentgatewayBackend] {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayBackends(namespace)
		},
	)
	kubeclient.Register(
		wellknown.AgentgatewayParametersGVR,
		wellknown.AgentgatewayParametersGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayParameters(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayParameters(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*agwv1alpha1.AgentgatewayParameters] {
			return c.(Client).Kgateway().AgentgatewayAgentgateway().AgentgatewayParameters(namespace)
		},
	)
	kubeclient.Register(
		wellknown.TCPRouteGVR,
		wellknown.TCPRouteGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).GatewayAPI().GatewayV1().TCPRoutes(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).GatewayAPI().GatewayV1().TCPRoutes(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*gwv1.TCPRoute] {
			return c.(Client).GatewayAPI().GatewayV1().TCPRoutes(namespace)
		},
	)
	// UDPRoute v1 is served from Gateway API v1.6. Older CRDs only serve v1alpha2, so the CRD
	// watcher must treat them as absent rather than let the v1 informer fail to sync.
	gatewayapi.MinimumCRDVersions[wellknown.UDPRouteCRDName] = semver.New(1, 6, 0, "", "")
	kubeclient.Register(
		wellknown.UDPRouteGVR,
		wellknown.UDPRouteGVK,
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (runtime.Object, error) {
			return c.(Client).GatewayAPI().GatewayV1().UDPRoutes(namespace).List(ctx, o)
		},
		func(ctx context.Context, c kubeclient.ClientGetter, namespace string, o metav1.ListOptions) (watch.Interface, error) {
			return c.(Client).GatewayAPI().GatewayV1().UDPRoutes(namespace).Watch(ctx, o)
		},
		func(c kubeclient.ClientGetter, namespace string) kubetypes.WriteAPI[*gwv1.UDPRoute] {
			return c.(Client).GatewayAPI().GatewayV1().UDPRoutes(namespace)
		},
	)
})

// ServesResource reports whether the cluster serves the given API resource.
func ServesResource(client kube.Client, gvr schema.GroupVersionResource) (bool, error) {
	resources, err := client.Kube().Discovery().ServerResourcesForGroupVersion(gvr.GroupVersion().String())
	if apierrors.IsNotFound(err) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	return slices.ContainsFunc(resources.APIResources, func(r metav1.APIResource) bool {
		return r.Name == gvr.Resource
	}), nil
}
