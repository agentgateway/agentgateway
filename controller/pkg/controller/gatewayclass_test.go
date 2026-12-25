package controller

import (
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/config/schema/gvr"
	"istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/kube/kclient"
	"istio.io/istio/pkg/test"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/types"
	"k8s.io/apimachinery/pkg/util/sets"
	dynamicfake "k8s.io/client-go/dynamic/fake"
	k8stesting "k8s.io/client-go/testing"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient/fake"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestGatewayClassReconcilerUsesConfiguredControllerName(t *testing.T) {
	const (
		gatewayClassName = "agentgateway-secondary"
		controllerName   = "test.agentgateway.dev/secondary"
	)

	reconciler := &gatewayClassReconciler{
		defaultControllerName: controllerName,
		classInfo: map[string]*deployer.GatewayClassInfo{
			gatewayClassName: {},
		},
	}

	gatewayClass := reconciler.buildDesiredGatewayClass(gatewayClassName, reconciler.classInfo[gatewayClassName])

	assert.Equal(t, gatewayClassName, gatewayClass.Name)
	assert.Equal(t, gwv1.GatewayController(controllerName), gatewayClass.Spec.ControllerName)
	assert.True(t, isOurGatewayClass(gatewayClass, sets.New(controllerName)))
	assert.False(t, isOurGatewayClass(gatewayClass, sets.New("test.agentgateway.dev/primary")))
}

// When classInfo carries no features (opt-out), reconcile must clear any previously
// stored status.supportedFeatures so clusters with Istio <1.24 recover.
func TestGatewayClassReconcilerClearsStoredSupportedFeatures(t *testing.T) {
	gwc := &gwv1.GatewayClass{
		Name: wellknown.DefaultAgwClassName,
		Spec: gwv1.GatewayClassSpec{
			ControllerName: gwv1.GatewayController(wellknown.DefaultAgwControllerName),
		},
		Status: gwv1.GatewayClassStatus{
			SupportedFeatures: []gwv1.SupportedFeature{{Name: "HTTPRoute"}},
		},
	}
	fakeClient := fake.NewClient(t, gwc)
	// The fake dynamic client cannot process SSA apply patches; stub the spec apply
	// so the real status-update path can be exercised.
	dyn := fakeClient.Dynamic().(*dynamicfake.FakeDynamicClient)
	dyn.PrependReactor("patch", "gatewayclasses",
		func(action k8stesting.Action) (bool, runtime.Object, error) {
			pa := action.(k8stesting.PatchAction)
			if pa.GetPatchType() != types.ApplyPatchType {
				return false, nil, nil
			}
			obj, err := dyn.Tracker().Get(gvr.GatewayClass, "", pa.GetName())
			return true, obj, err
		})
	filter := kclient.Filter{ObjectFilter: fakeClient.ObjectFilter()}
	r := &gatewayClassReconciler{
		defaultControllerName: wellknown.DefaultAgwControllerName,
		classInfo: map[string]*deployer.GatewayClassInfo{
			wellknown.DefaultAgwClassName: {ControllerName: wellknown.DefaultAgwControllerName},
		},
		gwClassClient: kclient.NewFilteredDelayed[*gwv1.GatewayClass](fakeClient, gvr.GatewayClass, filter),
		client:        fakeClient,
	}
	stop := test.NewStop(t)
	fakeClient.RunAndWait(stop)
	kube.WaitForCacheSync("test-gatewayclass-reconciler", stop, r.gwClassClient.HasSynced)

	require.NoError(t, r.reconcile(types.NamespacedName{Name: gwc.Name}))

	assert.EventuallyWithT(t, func(c *assert.CollectT) {
		updated := r.gwClassClient.Get(gwc.Name, "")
		require.NotNil(c, updated)
		assert.Empty(c, updated.Status.SupportedFeatures)
		accepted := meta.FindStatusCondition(updated.Status.Conditions, string(gwv1.GatewayClassConditionStatusAccepted))
		require.NotNil(c, accepted)
		assert.Equal(c, metav1.ConditionTrue, accepted.Status)
	}, time.Second, 10*time.Millisecond)
}
