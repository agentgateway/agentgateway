//go:build e2e

package cluster

import (
	"os"

	"github.com/agentgateway/krt/kube"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/client-go/discovery"
	"k8s.io/client-go/discovery/cached/memory"
	"k8s.io/client-go/restmapper"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/log"
	"sigs.k8s.io/controller-runtime/pkg/log/zap"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/schemes"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/test/testutils"
)

// MustKindContext returns the Context for a KinD cluster with the given name
func MustKindContext(clusterName string) *Context {
	return MustKindContextWithScheme(clusterName, schemes.GatewayScheme())
}

// MustKindContextWithScheme returns the Context for a KinD cluster with the given name and scheme
func MustKindContextWithScheme(clusterName string, scheme *runtime.Scheme) *Context {
	if len(clusterName) == 0 {
		// We fall back to the cluster named `kind` if no cluster name was provided
		clusterName = "kind"
	}

	kubeCtx := testutils.KubeContextValue()
	restCfg, err := kubeutils.GetRestConfigWithKubeContext(kubeCtx)
	if err != nil {
		panic(err)
	}

	// This line prevents controller-runtime from complaining about log.SetLogger never being called
	log.SetLogger(zap.New(zap.WriteTo(os.Stdout), zap.UseDevMode(true)))
	clt, err := client.New(restCfg, client.Options{
		Scheme: scheme,
	})
	if err != nil {
		panic(err)
	}

	cli, err := kube.NewClientWithOptions(restCfg, apiclient.Registry, kube.Options{ClusterID: clusterName})
	if err != nil {
		panic(err)
	}
	disco := memory.NewMemCacheClientWithContext(discovery.NewDiscoveryClient(cli.RawRESTClient()))

	return &Context{
		Name:             clusterName,
		KubeContext:      kubeCtx,
		ControllerClient: clt,
		Client:           cli,
		mapper:           restmapper.NewDeferredDiscoveryRESTMapperWithContext(disco),
	}
}
