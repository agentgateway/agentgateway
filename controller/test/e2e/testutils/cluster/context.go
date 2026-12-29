//go:build e2e

package cluster

import (
	"github.com/agentgateway/krt/kube"
	"github.com/agentgateway/krt/kube/kubetypes"
	appsv1 "k8s.io/api/apps/v1"
	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	"k8s.io/client-go/restmapper"
	"sigs.k8s.io/controller-runtime/pkg/client"
)

// Context contains the clients and metadata for a Kubernetes cluster.
type Context struct {
	Name             string
	KubeContext      string
	ControllerClient client.Client
	Client           kube.Client
	mapper           *restmapper.DeferredDiscoveryRESTMapper
}

func (c *Context) Pods(namespace string) kubetypes.ReadWriteAPI[*corev1.Pod, *corev1.PodList] {
	return kube.GetClient[*corev1.Pod, *corev1.PodList](c.Client, namespace)
}

func (c *Context) Services(namespace string) kubetypes.ReadWriteAPI[*corev1.Service, *corev1.ServiceList] {
	return kube.GetClient[*corev1.Service, *corev1.ServiceList](c.Client, namespace)
}

func (c *Context) Deployments(namespace string) kubetypes.ReadWriteAPI[*appsv1.Deployment, *appsv1.DeploymentList] {
	return kube.GetClient[*appsv1.Deployment, *appsv1.DeploymentList](c.Client, namespace)
}

func (c *Context) DaemonSets(namespace string) kubetypes.ReadWriteAPI[*appsv1.DaemonSet, *appsv1.DaemonSetList] {
	return kube.GetClient[*appsv1.DaemonSet, *appsv1.DaemonSetList](c.Client, namespace)
}

func (c *Context) EndpointSlices(namespace string) kubetypes.ReadWriteAPI[*discoveryv1.EndpointSlice, *discoveryv1.EndpointSliceList] {
	return kube.GetClient[*discoveryv1.EndpointSlice, *discoveryv1.EndpointSliceList](c.Client, namespace)
}

func (c *Context) Namespaces() kubetypes.ReadWriteAPI[*corev1.Namespace, *corev1.NamespaceList] {
	return kube.GetClient[*corev1.Namespace, *corev1.NamespaceList](c.Client, "")
}
