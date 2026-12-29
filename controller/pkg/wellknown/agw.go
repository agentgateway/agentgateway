package wellknown

import (
	"fmt"

	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"

	agwv1alpha1 "github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

var (
	AgentgatewayBackendGVK    = buildAgwGvk("AgentgatewayBackend")
	AgentgatewayModelGVK      = buildAgwGvk("AgentgatewayModel")
	AgentgatewayParametersGVK = buildAgwGvk("AgentgatewayParameters")
	AgentgatewayPolicyGVK     = buildAgwGvk("AgentgatewayPolicy")
	AgentgatewayBackendGVR    = AgentgatewayBackendGVK.GroupVersion().WithResource("agentgatewaybackends")
	AgentgatewayModelGVR      = AgentgatewayModelGVK.GroupVersion().WithResource("agentgatewaymodels")
	AgentgatewayParametersGVR = AgentgatewayParametersGVK.GroupVersion().WithResource("agentgatewayparameters")
	AgentgatewayPolicyGVR     = AgentgatewayPolicyGVK.GroupVersion().WithResource("agentgatewaypolicies")
)

func buildAgwGvk(kind string) schema.GroupVersionKind {
	return schema.GroupVersionKind{
		Group:   agwv1alpha1.GroupName,
		Version: agwv1alpha1.GroupVersion.Version,
		Kind:    kind,
	}
}

var knownResources = map[schema.GroupVersionKind]schema.GroupVersionResource{
	AgentgatewayParametersGVK: AgentgatewayParametersGVR,
	AgentgatewayPolicyGVK:     AgentgatewayPolicyGVR,
	AgentgatewayBackendGVK:    AgentgatewayBackendGVR,
	AgentgatewayModelGVK:      AgentgatewayModelGVR,
	GatewayGVK:                GatewayGVR,
	GatewayClassGVK:           GatewayClassGVR,
	GRPCRouteGVK:              GRPCRouteGVR,
	HTTPRouteGVK:              HTTPRouteGVR,
	TCPRouteGVK:               TCPRouteGVR,
	TLSRouteGVK:               TLSRouteGVR,
	UDPRouteGVK:               UDPRouteGVR,
	ListenerSetGVK:            ListenerSetGVR,
	BackendTLSPolicyGVK:       BackendTLSPolicyGVR,
	ReferenceGrantGVK:         ReferenceGrantGVR,
	InferencePoolGVK:          InferencePoolGVR,
	XBackendGVK:               XBackendGVR,
	ClusterTrustBundleGVK:     ClusterTrustBundleGVR,
	DeploymentGVK:             DeploymentGVK.GroupVersion().WithResource("deployments"),
	DaemonSetGVK:              DaemonSetGVK.GroupVersion().WithResource("daemonsets"),
	corev1.SchemeGroupVersion.WithKind("Pod"): corev1.SchemeGroupVersion.WithResource("pods"),
	ServiceGVK:                 ServiceGVK.GroupVersion().WithResource("services"),
	ServiceAccountGVK:          ServiceAccountGVK.GroupVersion().WithResource("serviceaccounts"),
	ConfigMapGVK:               ConfigMapGVK.GroupVersion().WithResource("configmaps"),
	SecretGVK:                  SecretGVK.GroupVersion().WithResource("secrets"),
	PodDisruptionBudgetGVK:     PodDisruptionBudgetGVK.GroupVersion().WithResource("poddisruptionbudgets"),
	HorizontalPodAutoscalerGVK: HorizontalPodAutoscalerGVK.GroupVersion().WithResource("horizontalpodautoscalers"),
	ClusterRoleGVK:             ClusterRoleGVK.GroupVersion().WithResource("clusterroles"),
	ClusterRoleBindingGVK:      ClusterRoleBindingGVK.GroupVersion().WithResource("clusterrolebindings"),
	ServiceEntryGVK:            ServiceEntryGVK.GroupVersion().WithResource("serviceentries"),
}

// GVKToGVR resolves the resource name for known controller and deployment types.
func GVKToGVR(gvk schema.GroupVersionKind) (schema.GroupVersionResource, error) {
	r, found := knownResources[gvk]
	if !found {
		return schema.GroupVersionResource{}, fmt.Errorf("unknown GVK: %v", gvk)
	}
	return r, nil
}
