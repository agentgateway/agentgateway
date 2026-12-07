package apiclient

import (
	"slices"

	"istio.io/istio/pkg/kube"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// ServesClusterTrustBundles reports whether the cluster serves the ClusterTrustBundle API.
func ServesClusterTrustBundles(client kube.Client) (bool, error) {
	gvr := wellknown.ClusterTrustBundleGVR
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
