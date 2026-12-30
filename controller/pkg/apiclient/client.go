package apiclient

import (
	"os"

	"github.com/agentgateway/krt/kclient"
	"github.com/agentgateway/krt/kube"
	"k8s.io/client-go/rest"
)

type Client = kube.Client

func New(restConfig *rest.Config, clusterID string) (Client, error) {
	c, err := kube.NewClientWithOptions(restConfig, Registry, kube.Options{ClusterID: clusterID, WatchNamespace: os.Getenv("ISTIO_WATCH_NAMESPACE")})
	if err != nil {
		return nil, err
	}
	c.SetCrdWatcher(kclient.NewCrdWatcher(c, CRDFilter()))
	return c, nil
}
