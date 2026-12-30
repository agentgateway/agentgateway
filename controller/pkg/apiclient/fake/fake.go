package fake

import (
	"slices"

	"github.com/agentgateway/krt/kclient"
	"github.com/agentgateway/krt/kclient/clienttest"
	"github.com/agentgateway/krt/kube"
	"istio.io/istio/pkg/test"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"sigs.k8s.io/gateway-api/pkg/consts"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/test/testutils"
)

func NewClient(t test.Failer, objects ...common.KubeObject) kube.Client {
	return NewClientWithExtraGVRs(t, nil, objects...)
}

func NewClientWithExtraGVRs(t test.Failer, extraGVRs []schema.GroupVersionResource, objects ...common.KubeObject) kube.Client {
	t.Helper()
	c := kube.NewFakeClient(apiclient.Registry, testutils.ToRuntimeObjects(objects...)...)
	c.SetCrdWatcher(kclient.NewCrdWatcher(c, apiclient.CRDFilter()))
	for _, crd := range slices.Concat(testutils.AllCRDs, extraGVRs) {
		clienttest.MakeCRDWithAnnotations(t, c, crd, map[string]string{
			consts.BundleVersionAnnotation: consts.BundleVersion,
		})
	}
	return c
}
