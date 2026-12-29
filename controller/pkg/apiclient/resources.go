package apiclient

import (
	"github.com/agentgateway/krt/kube"
	networking "istio.io/client-go/pkg/apis/networking/v1"
	security "istio.io/client-go/pkg/apis/security/v1"
	appsv1 "k8s.io/api/apps/v1"
	authenticationv1 "k8s.io/api/authentication/v1"
	autoscalingv2 "k8s.io/api/autoscaling/v2"
	certificatesv1 "k8s.io/api/certificates/v1"
	coordinationv1 "k8s.io/api/coordination/v1"
	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	policyv1 "k8s.io/api/policy/v1"
	rbacv1 "k8s.io/api/rbac/v1"
	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	utilruntime "k8s.io/apimachinery/pkg/util/runtime"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"
	gwxv1a1 "sigs.k8s.io/gateway-api/apisx/v1alpha1"

	agw "github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// Registry contains the resource types used by the controller and its test clients.
var Registry = kube.NewRegistry()

func init() {
	// These types only need serialization for deployment overlays.
	utilruntime.Must(autoscalingv2.AddToScheme(Registry.Scheme))
	utilruntime.Must(policyv1.AddToScheme(Registry.Scheme))
	utilruntime.Must(rbacv1.AddToScheme(Registry.Scheme))

	kube.Register[corev1.ConfigMap, corev1.ConfigMapList](Registry, corev1.SchemeGroupVersion.WithResource("configmaps"))
	kube.Register[corev1.Event, corev1.EventList](Registry, corev1.SchemeGroupVersion.WithResource("events"))
	kube.Register[corev1.Namespace, corev1.NamespaceList](Registry, corev1.SchemeGroupVersion.WithResource("namespaces"), kube.ClusterScoped)
	kube.Register[corev1.Node, corev1.NodeList](Registry, corev1.SchemeGroupVersion.WithResource("nodes"), kube.ClusterScoped)
	kube.Register[corev1.Pod, corev1.PodList](Registry, corev1.SchemeGroupVersion.WithResource("pods"))
	kube.Register[corev1.Secret, corev1.SecretList](Registry, corev1.SchemeGroupVersion.WithResource("secrets"))
	kube.Register[corev1.Service, corev1.ServiceList](Registry, corev1.SchemeGroupVersion.WithResource("services"))
	kube.Register[corev1.ServiceAccount, corev1.ServiceAccountList](Registry, corev1.SchemeGroupVersion.WithResource("serviceaccounts"))
	kube.Register[appsv1.DaemonSet, appsv1.DaemonSetList](Registry, appsv1.SchemeGroupVersion.WithResource("daemonsets"))
	kube.Register[appsv1.Deployment, appsv1.DeploymentList](Registry, appsv1.SchemeGroupVersion.WithResource("deployments"))
	kube.Register[discoveryv1.EndpointSlice, discoveryv1.EndpointSliceList](Registry, discoveryv1.SchemeGroupVersion.WithResource("endpointslices"))
	kube.Register[certificatesv1.ClusterTrustBundle, certificatesv1.ClusterTrustBundleList](Registry, wellknown.ClusterTrustBundleGVR, kube.ClusterScoped)
	kube.RegisterWriteOnly[authenticationv1.TokenReview](Registry, authenticationv1.SchemeGroupVersion.WithResource("tokenreviews"), kube.ClusterScoped)
	kube.Register[coordinationv1.Lease, coordinationv1.LeaseList](Registry, coordinationv1.SchemeGroupVersion.WithResource("leases"))
	kube.Register[apiextensionsv1.CustomResourceDefinition, apiextensionsv1.CustomResourceDefinitionList](Registry, apiextensionsv1.SchemeGroupVersion.WithResource("customresourcedefinitions"), kube.ClusterScoped)

	kube.Register[gwv1.Gateway, gwv1.GatewayList](Registry, wellknown.GatewayGVR)
	kube.Register[gwv1.GatewayClass, gwv1.GatewayClassList](Registry, wellknown.GatewayClassGVR, kube.ClusterScoped)
	kube.Register[gwv1.HTTPRoute, gwv1.HTTPRouteList](Registry, wellknown.HTTPRouteGVR)
	kube.Register[gwv1.GRPCRoute, gwv1.GRPCRouteList](Registry, wellknown.GRPCRouteGVR)
	kube.Register[gwv1.TLSRoute, gwv1.TLSRouteList](Registry, wellknown.TLSRouteGVR)
	kube.Register[gwv1.TCPRoute, gwv1.TCPRouteList](Registry, wellknown.TCPRouteGVR)
	kube.Register[gwv1.UDPRoute, gwv1.UDPRouteList](Registry, wellknown.UDPRouteGVR)
	kube.Register[gwv1.ListenerSet, gwv1.ListenerSetList](Registry, wellknown.ListenerSetGVR)
	kube.Register[gwv1.BackendTLSPolicy, gwv1.BackendTLSPolicyList](Registry, wellknown.BackendTLSPolicyGVR)
	kube.Register[gwv1b1.ReferenceGrant, gwv1b1.ReferenceGrantList](Registry, wellknown.ReferenceGrantGVR)
	kube.Register[gwxv1a1.XBackend, gwxv1a1.XBackendList](Registry, wellknown.XBackendGVR)
	kube.Register[inf.InferencePool, inf.InferencePoolList](Registry, wellknown.InferencePoolGVR)

	kube.Register[networking.ServiceEntry, networking.ServiceEntryList](Registry, networking.SchemeGroupVersion.WithResource("serviceentries"))
	kube.Register[networking.WorkloadEntry, networking.WorkloadEntryList](Registry, networking.SchemeGroupVersion.WithResource("workloadentries"))
	kube.Register[security.AuthorizationPolicy, security.AuthorizationPolicyList](Registry, security.SchemeGroupVersion.WithResource("authorizationpolicies"))
	kube.Register[security.PeerAuthentication, security.PeerAuthenticationList](Registry, security.SchemeGroupVersion.WithResource("peerauthentications"))

	kube.Register[agw.AgentgatewayBackend, agw.AgentgatewayBackendList](Registry, wellknown.AgentgatewayBackendGVR)
	kube.Register[agw.AgentgatewayModel, agw.AgentgatewayModelList](Registry, wellknown.AgentgatewayModelGVR)
	kube.Register[agw.AgentgatewayParameters, agw.AgentgatewayParametersList](Registry, wellknown.AgentgatewayParametersGVR)
	kube.Register[agw.AgentgatewayPolicy, agw.AgentgatewayPolicyList](Registry, wellknown.AgentgatewayPolicyGVR)
}
