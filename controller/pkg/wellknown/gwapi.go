package wellknown

import (
	"k8s.io/apimachinery/pkg/runtime/schema"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"
	gwxv1a1 "sigs.k8s.io/gateway-api/apisx/v1alpha1"
)

const (
	// Group string for Gateway API resources
	GatewayGroup = gwv1.GroupName

	// Kind strings
	ServiceKind          = "Service"
	ConfigMapKind        = "ConfigMap"
	SecretKind           = "Secret"
	HTTPRouteKind        = "HTTPRoute"
	TCPRouteKind         = "TCPRoute"
	TLSRouteKind         = "TLSRoute"
	UDPRouteKind         = "UDPRoute"
	GRPCRouteKind        = "GRPCRoute"
	GatewayKind          = "Gateway"
	GatewayClassKind     = "GatewayClass"
	ReferenceGrantKind   = "ReferenceGrant"
	BackendTLSPolicyKind = "BackendTLSPolicy"
	XBackendKind         = "XBackend"

	// Kind string for ListenerSet resource
	ListenerSetKind = "ListenerSet"

	// Kind string for InferencePool resource
	InferencePoolKind = "InferencePool"

	// Gateway API CRD names
	TCPRouteCRDName = "tcproutes.gateway.networking.k8s.io"
	UDPRouteCRDName = "udproutes.gateway.networking.k8s.io"
)

var (
	GatewayGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    GatewayKind,
	}
	GatewayGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "gateways",
	}
	GatewayClassGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    GatewayClassKind,
	}
	GatewayClassGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "gatewayclasses",
	}
	HTTPRouteGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    HTTPRouteKind,
	}
	HTTPRouteGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "httproutes",
	}
	TLSRouteGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    TLSRouteKind,
	}
	TLSRouteGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "tlsroutes",
	}
	TCPRouteGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    TCPRouteKind,
	}
	TCPRouteGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "tcproutes",
	}
	UDPRouteGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    UDPRouteKind,
	}
	UDPRouteGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "udproutes",
	}
	GRPCRouteGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    GRPCRouteKind,
	}
	GRPCRouteGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "grpcroutes",
	}
	ReferenceGrantGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1b1.GroupVersion.Version,
		Kind:    ReferenceGrantKind,
	}
	ReferenceGrantGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1b1.GroupVersion.Version,
		Resource: "referencegrants",
	}
	BackendTLSPolicyGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    BackendTLSPolicyKind,
	}
	InferencePoolGVK = schema.GroupVersionKind{
		Group:   inf.GroupVersion.Group,
		Version: inf.GroupVersion.Version,
		Kind:    InferencePoolKind,
	}
	InferencePoolGVR = schema.GroupVersionResource{
		Group:    inf.GroupVersion.Group,
		Version:  inf.GroupVersion.Version,
		Resource: "inferencepools",
	}
	BackendTLSPolicyGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "backendtlspolicies",
	}
	XBackendGVK = schema.GroupVersionKind{
		Group:   gwxv1a1.GroupVersion.Group,
		Version: gwxv1a1.GroupVersion.Version,
		Kind:    XBackendKind,
	}
	XBackendGVR = schema.GroupVersionResource{
		Group:    gwxv1a1.GroupVersion.Group,
		Version:  gwxv1a1.GroupVersion.Version,
		Resource: "xbackends",
	}

	ListenerSetGVK = schema.GroupVersionKind{
		Group:   GatewayGroup,
		Version: gwv1.GroupVersion.Version,
		Kind:    ListenerSetKind,
	}
	ListenerSetGVR = schema.GroupVersionResource{
		Group:    GatewayGroup,
		Version:  gwv1.GroupVersion.Version,
		Resource: "listenersets",
	}
)

var KnownGvkByKind = map[string]schema.GroupVersionKind{
	GatewayGVK.Kind:          GatewayGVK,
	GatewayClassGVK.Kind:     GatewayClassGVK,
	HTTPRouteGVK.Kind:        HTTPRouteGVK,
	TLSRouteGVK.Kind:         TLSRouteGVK,
	TCPRouteGVK.Kind:         TCPRouteGVK,
	UDPRouteGVK.Kind:         UDPRouteGVK,
	GRPCRouteGVK.Kind:        GRPCRouteGVK,
	ReferenceGrantGVK.Kind:   ReferenceGrantGVK,
	BackendTLSPolicyGVK.Kind: BackendTLSPolicyGVK,
	XBackendGVK.Kind:         XBackendGVK,
	InferencePoolGVK.Kind:    InferencePoolGVK,
	ListenerSetGVK.Kind:      ListenerSetGVK,
	ServiceEntryGVK.Kind:     ServiceEntryGVK,
	HostnameGVK.Kind:         HostnameGVK,
}
