package utils

import (
	"fmt"
	"strconv"
	"strings"

	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
)

// SingularLLMProviderSubBackendName is the name of the sub-backend for singular LLM providers.
// If the Backend is ns/foo, the sub-backend will be ns/foo/backend
const SingularLLMProviderSubBackendName = "backend"

// InternalGatewayName returns the name of the internal Gateway corresponding to the
// specified gwv1-api gwv1 and listener. If the listener is not specified, returns internal name without listener.
// Format: gwNs/gwName.listener, or gwNs/gwName/listener if the listener name contains a "."
func InternalGatewayName(gwNamespace, gwName, lName string) string {
	if lName == "" {
		return fmt.Sprintf("%s/%s", gwNamespace, gwName)
	}
	if strings.Contains(lName, ".") {
		// A "." join would be ambiguous, as gateway names may also contain ".".
		return fmt.Sprintf("%s/%s/%s", gwNamespace, gwName, lName)
	}
	return fmt.Sprintf("%s/%s.%s", gwNamespace, gwName, lName)
}

// InternalListenerSetName returns the name of the internal Gateway corresponding to the
// specified listener of a ListenerSet attached to parentGateway.
// Format: gwNs/gwName/lsNs/lsName/listener
// This is a separate key space from InternalGatewayName, as a Gateway and a ListenerSet may share a namespace and name.
// The parent Gateway is part of the name because the listener is emitted under it.
func InternalListenerSetName(parentGateway types.NamespacedName, lsNamespace, lsName, lName string) string {
	return fmt.Sprintf("%s/%s/%s/%s", parentGateway.String(), lsNamespace, lsName, lName)
}

// InternalRouteRuleKey returns the name of the internal Route Rule corresponding to the
// specified route. If ruleName is not specified, returns the internal name without the route rule.
// Format: routeNs/routeName.ruleName
func InternalRouteRuleKey(routeNamespace, routeName string, ruleName int) string {
	// Pad the number format, as this is used for sorting order on conflicts within the same rule
	// Routes can only have 16 rules, so we only need 2 digits.
	return fmt.Sprintf("%s/%s.%02d", routeNamespace, routeName, ruleName)
}

// InternalRouteGroupKey returns the internal key for a delegated HTTP route group selector.
// Format: sourceNamespace/sourceName/routeNamespace/routeSelector
func InternalRouteGroupKey(sourceNamespace, sourceName, routeNamespace, routeSelector string) string {
	return fmt.Sprintf("%s/%s/%s/%s", sourceNamespace, sourceName, routeNamespace, routeSelector)
}

// InternalMCPStaticBackendName returns the name of the internal MCP Static Backend corresponding to the
// specified backend and target.
// Format: backendNamespace/backendName/targetName
func InternalMCPStaticBackendName(backendNamespace, backendName, targetName string) string {
	return backendNamespace + "/" + backendName + "/" + targetName
}

// InternalBackendKey returns the name of the internal Backend corresponding to the
// specified backend and target.
// Format: backendNamespace/backendName when targetName is empty, otherwise backendNamespace/backendName/targetName
func InternalBackendKey(backendNamespace, backendName, targetName string) string {
	name := backendNamespace + "/" + backendName
	if targetName != "" {
		name += "/" + targetName
	}
	return name
}

// InternalTypedBackendKey returns the internal key for a backend Kubernetes resource whose
// group and kind must be retained to distinguish it from other backend resource types.
func InternalTypedBackendKey(group, kind, namespace, name string) string {
	return group + "/" + kind + "/" + namespace + "/" + name
}

func ListenerName(namespace, name, listener string, listenerSet *api.ResourceName) *api.ListenerName {
	return &api.ListenerName{
		GatewayName:      name,
		GatewayNamespace: namespace,
		ListenerName:     listener,
		ListenerSet:      listenerSet,
	}
}

func RouteName[T ~string](kind string, namespace, name string, routeRule *T) *api.RouteName {
	var ls *string
	if routeRule != nil {
		ls = new((string)(*routeRule))
	}
	return &api.RouteName{
		Name:      name,
		Namespace: namespace,
		RuleName:  ls,
		Kind:      kind,
	}
}

func ServiceTarget[T ~string](namespace, name string, port *T) *api.PolicyTarget_Service {
	hostname := fmt.Sprintf("%s.%s.svc.%s", name, namespace, kubeutils.GetClusterDomainName())
	var ls *string
	if port != nil {
		ls = new((string)(*port))
	}
	return ServiceTargetWithHostname(namespace, hostname, ls)
}

func ServicePortTarget(namespace, name string, port uint32) *api.PolicyTarget_Service {
	hostname := fmt.Sprintf("%s.%s.svc.%s", name, namespace, kubeutils.GetClusterDomainName())
	return &api.PolicyTarget_Service{
		Service: &api.PolicyTarget_ServiceTarget{
			Hostname:  hostname,
			Namespace: namespace,
			Port:      &port,
		},
	}
}

func InferencePoolTarget[T ~string](namespace, name string, port *T) *api.PolicyTarget_Service {
	hostname := fmt.Sprintf("%s.%s.inference.%s", name, namespace, kubeutils.GetClusterDomainName())
	var ls *string
	if port != nil {
		ls = new((string)(*port))
	}
	return ServiceTargetWithHostname(namespace, hostname, ls)
}

func ServiceTargetWithHostname(namespace, hostname string, port *string) *api.PolicyTarget_Service {
	var portNum *uint32
	if port != nil {
		parsed, _ := strconv.Atoi(*port)
		portNum = new(uint32(parsed)) // nolint:gosec // G115: kubebuilder validation ensures safe for uint32
	}
	return &api.PolicyTarget_Service{
		Service: &api.PolicyTarget_ServiceTarget{
			Hostname:  hostname,
			Namespace: namespace,
			Port:      portNum,
		},
	}
}

func GatewayTarget[T ~string](namespace, name string, listener *T, port *gwv1.PortNumber) *api.PolicyTarget_Gateway {
	var ls *string
	if listener != nil {
		ls = new((string)(*listener))
	}
	var p *uint32
	if port != nil {
		p = new(uint32(*port)) //nolint:gosec // G115: kubebuilder validation ensures 1-65535
	}
	return &api.PolicyTarget_Gateway{
		Gateway: &api.PolicyTarget_GatewayTarget{
			Name:      name,
			Namespace: namespace,
			Listener:  ls,
			Port:      p,
		},
	}
}

func ListenerSetTarget[T ~string](namespace, name string, section *T) *api.PolicyTarget_ListenerSet {
	var s *string
	if section != nil {
		s = new(string)
		*s = string(*section)
	}
	return &api.PolicyTarget_ListenerSet{
		ListenerSet: &api.PolicyTarget_ListenerSetTarget{
			Name:      name,
			Namespace: namespace,
			Section:   s,
		},
	}
}

func RouteTarget[T ~string](namespace, name, kind string, ruleName *T) *api.PolicyTarget_Route {
	var ls *string
	if ruleName != nil {
		ls = new((string)(*ruleName))
	}
	return &api.PolicyTarget_Route{
		Route: &api.PolicyTarget_RouteTarget{
			Name:      name,
			Namespace: namespace,
			RouteRule: ls,
			Kind:      kind,
		},
	}
}

func BackendTarget[T ~string](backendNamespace, backendName string, section *T) *api.PolicyTarget_Backend {
	return TypedBackendTarget("", backendNamespace, backendName, section)
}

// TypedBackendTarget is BackendTarget for backend resources that must be distinguished from other
// backend resource types sharing the same namespace and name. An empty kind is untyped.
func TypedBackendTarget[T ~string](kind, backendNamespace, backendName string, section *T) *api.PolicyTarget_Backend {
	var ls, k *string
	if section != nil {
		ls = new((string)(*section))
	}
	if kind != "" {
		k = &kind
	}
	return &api.PolicyTarget_Backend{
		Backend: &api.PolicyTarget_BackendTarget{
			Name:      backendName,
			Namespace: backendNamespace,
			Section:   ls,
			Kind:      k,
		},
	}
}

type TypedNamespacedName struct {
	types.NamespacedName
	Kind string
}

func (n TypedNamespacedName) String() string {
	return n.Kind + "/" + n.NamespacedName.String()
}

type SectionedNamespacedName struct {
	types.NamespacedName
	SectionName gwv1.SectionName
}

func (n SectionedNamespacedName) String() string {
	return n.NamespacedName.String() + "/" + string(n.SectionName)
}

type AncestorBackend struct {
	Gateway types.NamespacedName
	Backend TypedNamespacedName
	Source  TypedNamespacedName
}

func (a *AncestorBackend) Equals(other *AncestorBackend) bool {
	return a.Gateway == other.Gateway && a.Backend == other.Backend && a.Source == other.Source
}

func (a AncestorBackend) ResourceName() string {
	return a.Source.String() + "/" + a.Gateway.String() + "/" + a.Backend.String()
}
