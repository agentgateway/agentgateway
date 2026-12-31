package deployer_test

import (
	"context"
	"errors"
	"strings"
	"testing"

	"istio.io/istio/pkg/config/schema/gvk"
	"istio.io/istio/pkg/test"
	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/util/smallset"
	appsv1 "k8s.io/api/apps/v1"
	autoscalingv2 "k8s.io/api/autoscaling/v2"
	corev1 "k8s.io/api/core/v1"
	policyv1 "k8s.io/api/policy/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime/schema"
	dynamicclient "k8s.io/client-go/dynamic"
	dynamicfake "k8s.io/client-go/dynamic/fake"
	"k8s.io/client-go/tools/cache"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient/fake"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/collections"
	"github.com/agentgateway/agentgateway/controller/pkg/schemes"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

var scheme = schemes.DefaultScheme()

type dynamicOverrideClient struct {
	apiclient.Client
	dynamicClient dynamicclient.Interface
}

func (c dynamicOverrideClient) Dynamic() dynamicclient.Interface {
	return c.dynamicClient
}

type failingHelmValuesGenerator struct {
	err error
}

func (g failingHelmValuesGenerator) GetValues(context.Context, common.KubeObject) (map[string]any, error) {
	return nil, g.err
}

func (g failingHelmValuesGenerator) GetCacheSyncHandlers() []cache.InformerSynced {
	return nil
}

func TestGetObjsToDeploy_FormatsGatewayGVKFromKnownType(t *testing.T) {
	expectedErr := errors.New("bad params")
	fc := fake.NewClient(t)
	fc.RunAndWait(test.NewStop(t))
	d := deployer.NewDeployerWithMultipleCharts(
		wellknown.DefaultAgwControllerName,
		wellknown.DefaultAgwClassName,
		nil,
		fc,
		nil,
		failingHelmValuesGenerator{err: expectedErr},
		deployer.GatewayReleaseNameAndNamespace,
	)
	gw := &gwv1.Gateway{
		Name: "gw", Namespace: "default",
	}

	_, err := d.GetObjsToDeploy(context.Background(), gw)
	if err == nil {
		t.Fatal("expected GetObjsToDeploy to fail")
	}
	if !strings.Contains(err.Error(), "failed to get helm values for object gateway.networking.k8s.io/v1, Kind=Gateway default/gw") {
		t.Fatalf("expected error to contain formatted Gateway GVK, got %q", err.Error())
	}
	if !strings.Contains(err.Error(), expectedErr.Error()) {
		t.Fatalf("expected error to contain %q, got %q", expectedErr.Error(), err.Error())
	}
}

func TestDeployObjs(t *testing.T) {
	t.Helper()

	var (
		ns   = "test-ns"
		name = "test-obj"
		ctx  = context.Background()
	)

	getDeployer := func(t *testing.T, fc apiclient.Client, patcher deployer.Patcher) *deployer.Deployer {
		t.Helper()

		d, err := deployer.NewGatewayDeployer(
			wellknown.DefaultAgwControllerName,
			wellknown.DefaultAgwClassName,
			scheme,
			fc,
			nil,
			deployer.WithPatcher(patcher),
		)
		assert.NoError(t, err)
		return d
	}

	t.Run("skips patch if object is unchanged", func(t *testing.T) {
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
			Data: map[string]string{"foo": "bar"},
		}
		fc := fake.NewClient(t, cm.DeepCopy())
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			t.Fatal("patch should not be called")
			return errors.New("unexpected Patch call")
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjs(ctx, []common.KubeObject{cm})
		assert.NoError(t, err)
	})

	t.Run("skips patch when only change is object status", func(t *testing.T) {
		pod1 := &corev1.Pod{
			Kind: gvk.Pod.Kind, APIVersion: gvk.Pod.GroupVersion(),
			Name: name, Namespace: ns,
			Spec:   corev1.PodSpec{Containers: []corev1.Container{{Name: "test", Image: "test:latest"}}},
			Status: corev1.PodStatus{Phase: corev1.PodPending},
		}
		pod2 := pod1.DeepCopy()

		// obj to deploy won't have a status set.
		pod2.Status = corev1.PodStatus{}
		fc := fake.NewClient(t, pod1.DeepCopy())
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			t.Fatal("patch should not be called")
			return errors.New("unexpected Patch call")
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjs(ctx, []common.KubeObject{pod2})
		assert.NoError(t, err)
	})

	t.Run("patches if object is different", func(t *testing.T) {
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),

			Name: name, Namespace: ns,
			Data: map[string]string{"foo": "bar"},
		}
		fc := fake.NewClient(t, cm.DeepCopy())
		cm.Data = map[string]string{"foo": "bar", "bar": "baz"}
		patched := false
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			patched = true
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjs(ctx, []common.KubeObject{cm})
		assert.NoError(t, err)
		assert.Equal(t, true, patched)
	})

	t.Run("rejects an existing object not owned by the Gateway", func(t *testing.T) {
		gw := &gwv1.Gateway{Name: "test-gw", Namespace: ns, UID: "gateway-uid"}
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
		}
		fc := fake.NewClient(t, cm.DeepCopy())
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			t.Fatal("patch should not be called")
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjsWithSource(ctx, []common.KubeObject{cm}, gw)
		if err == nil || !strings.Contains(err.Error(), "resource already exists and is not controlled by Gateway test-ns/test-gw") {
			t.Fatalf("expected ownership collision, got %v", err)
		}
	})

	t.Run("allows resources from a recreated Gateway", func(t *testing.T) {
		gw := &gwv1.Gateway{Name: "test-gw", Namespace: ns, UID: "new-gateway-uid"}
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
			OwnerReferences: []metav1.OwnerReference{{
				APIVersion: "gateway.networking.k8s.io/v1beta1",
				Kind:       "Gateway",
				Name:       gw.Name,
				UID:        "old-gateway-uid",
				Controller: new(true),
			}},
		}
		fc := fake.NewClient(t, cm.DeepCopy())
		cm.OwnerReferences[0].APIVersion = wellknown.GatewayGVK.GroupVersion().String()
		cm.OwnerReferences[0].UID = gw.UID
		patched := false
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			patched = true
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjsWithSource(ctx, []common.KubeObject{cm}, gw)
		assert.NoError(t, err)
		assert.Equal(t, true, patched)
	})

	t.Run("patches if object does not exist (IsNotFound error)", func(t *testing.T) {
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
		}
		fc := fake.NewClient(t)
		patched := false
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			patched = true
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjs(ctx, []common.KubeObject{cm})
		assert.NoError(t, err)
		assert.Equal(t, true, patched)
	})

	t.Run("uses GatewayClass controllerName (not class name) as SSA field manager", func(t *testing.T) {
		customClassName := "custom-agw-class"
		gwc := &gwv1.GatewayClass{
			Name: customClassName,
			Spec: gwv1.GatewayClassSpec{ControllerName: wellknown.DefaultAgwControllerName},
		}
		gw := &gwv1.Gateway{
			Name: "test-gw", Namespace: ns, UID: "12345",
			Spec: gwv1.GatewaySpec{GatewayClassName: gwv1.ObjectName(customClassName)},
		}
		gw.SetGroupVersionKind(wellknown.GatewayGVK)
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
			Data: map[string]string{"foo": "bar"},
		}

		fc := fake.NewClient(t, gwc)
		var usedFieldManager string
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			usedFieldManager = fieldManager
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjsWithSource(ctx, []common.KubeObject{cm}, gw)
		assert.NoError(t, err)
		assert.Equal(t, wellknown.DefaultAgwControllerName, usedFieldManager)
	})

	t.Run("falls back to class name comparison when GatewayClass lookup fails", func(t *testing.T) {
		gw := &gwv1.Gateway{
			Name: "test-gw", Namespace: ns, UID: "12345",
			Spec: gwv1.GatewaySpec{GatewayClassName: wellknown.DefaultAgwClassName},
		}
		gw.SetGroupVersionKind(wellknown.GatewayGVK)
		cm := &corev1.ConfigMap{
			Kind: gvk.ConfigMap.Kind, APIVersion: gvk.ConfigMap.GroupVersion(),
			Name: name, Namespace: ns,
			Data: map[string]string{"foo": "bar"},
		}

		fc := fake.NewClient(t) // no GatewayClass created
		var usedFieldManager string
		d := getDeployer(t, fc, func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
			usedFieldManager = fieldManager
			return nil
		})
		fc.RunAndWait(test.NewStop(t))

		err := d.DeployObjsWithSource(ctx, []common.KubeObject{cm}, gw)
		assert.NoError(t, err)
		assert.Equal(t, wellknown.DefaultAgwControllerName, usedFieldManager)
	})
}

func TestGatewayAndListenerSetPortModifications(t *testing.T) {
	var (
		ns = "test-ns"
	)

	// Helper to create GatewayForDeployer with specific ports
	createGatewayForDeployer := func(ports ...int32) *collections.GatewayForDeployer {
		portSet := smallset.New(ports...)
		return &collections.GatewayForDeployer{
			Name:           "test-gateway",
			Namespace:      ns,
			Group:          gwv1.GroupVersion.Group,
			Kind:           wellknown.GatewayKind,
			ControllerName: wellknown.DefaultAgwControllerName,
			Ports:          portSet,
		}
	}

	t.Run("GetPortsValues generates correct HelmPorts from single port", func(t *testing.T) {
		gw := createGatewayForDeployer(8080)
		ports := deployer.GetPortsValues(gw, 0)
		assert.Equal(t, 1, len(ports))
		assert.Equal(t, int32(8080), *ports[0].Port)
		assert.Equal(t, "listener-8080", *ports[0].Name)
	})

	t.Run("GetPortsValues generates correct HelmPorts from multiple ports", func(t *testing.T) {
		gw := createGatewayForDeployer(8080, 9090, 3000)
		ports := deployer.GetPortsValues(gw, 0)
		assert.Equal(t, 3, len(ports))

		// Verify all ports are present (order may vary due to set)
		portMap := make(map[int32]string)
		for _, p := range ports {
			portMap[*p.Port] = *p.Name
		}
		assert.Equal(t, 3, len(portMap))
		_, has8080 := portMap[8080]
		_, has9090 := portMap[9090]
		_, has3000 := portMap[3000]
		assert.Equal(t, true, has8080)
		assert.Equal(t, true, has9090)
		assert.Equal(t, true, has3000)
	})

	t.Run("GetPortsValues skips internal ports", func(t *testing.T) {
		// 8080 is internal (routing-only): it must not appear as a Service/container port.
		gw := createGatewayForDeployer(80, 8080)
		gw.InternalPorts = smallset.New[int32](8080)
		ports := deployer.GetPortsValues(gw, 0)

		assert.Equal(t, 1, len(ports))
		assert.Equal(t, int32(80), *ports[0].Port)
	})

	t.Run("GetPortsValues skips reserved ports", func(t *testing.T) {
		// Include a reserved port (15020) alongside normal ports
		gw := createGatewayForDeployer(8080, 15020, 9090)
		ports := deployer.GetPortsValues(gw, 0)

		// Should only have 2 ports (8080 and 9090), 15020 skipped
		assert.Equal(t, 2, len(ports))
		for _, p := range ports {
			if *p.Port == 15020 {
				t.Errorf("reserved port 15020 should have been skipped")
			}
		}
	})

	t.Run("GetPortsValues uses valid dummy port when no listeners", func(t *testing.T) {
		gw := createGatewayForDeployer() // Empty ports
		ports := deployer.GetPortsValues(gw, 8080)
		// Should add dummy port
		assert.Equal(t, 1, len(ports))
		assert.Equal(t, int32(8080), *ports[0].Port)
		assert.Equal(t, "listener-8080", *ports[0].Name)
	})

	t.Run("GetPortsValues reflects port count changes", func(t *testing.T) {
		// Verify that GetPortsValues output changes when gateway ports change.
		// Full integration tests (Deployment/Service patching) are covered by existing
		// TestDeployObjs scenarios in this file.
		gw1 := createGatewayForDeployer(8080)
		gw2 := createGatewayForDeployer(8080, 9090)

		ports1 := deployer.GetPortsValues(gw1, 0)
		ports2 := deployer.GetPortsValues(gw2, 0)

		assert.Equal(t, 1, len(ports1))
		assert.Equal(t, 2, len(ports2))
	})

	t.Run("GetPortsValues handles multiple ports correctly", func(t *testing.T) {
		// Test GetPortsValues behavior with multiple ports. ListenerSet merge logic
		// happens in the IR builder before GatewayForDeployer is constructed, so it's
		// covered by existing deployer integration tests.
		gw := createGatewayForDeployer(8080, 9090, 3000)
		ports := deployer.GetPortsValues(gw, 0)

		assert.Equal(t, 3, len(ports))
	})

	t.Run("port names generated consistently", func(t *testing.T) {
		gw := createGatewayForDeployer(443, 80)
		ports := deployer.GetPortsValues(gw, 0)

		for _, p := range ports {
			// Port name should follow pattern "listener-{port_number}" (tilde gets sanitized to hyphen)
			if *p.Port == 443 {
				assert.Equal(t, "listener-443", *p.Name)
			}
			if *p.Port == 80 {
				assert.Equal(t, "listener-80", *p.Name)
			}
		}
	})
}

func TestPruneRemovedResources(t *testing.T) {
	var (
		ns         = "test-ns"
		gwName     = "test-gateway"
		ctx        = context.Background()
		deployName = "test-deploy"
		pdbName    = "test-pdb"
		hpaName    = "test-hpa"
	)

	getDeployer := func(t *testing.T, fc apiclient.Client, opts ...deployer.Option) *deployer.Deployer {
		t.Helper()
		d, err := deployer.NewGatewayDeployer(
			wellknown.DefaultAgwControllerName,
			wellknown.DefaultAgwClassName,
			scheme,
			fc,
			nil,
			opts...,
		)
		assert.NoError(t, err)
		return d
	}

	createGateway := func() *gwv1.Gateway {
		gw := &gwv1.Gateway{
			Name:      gwName,
			Namespace: ns,
			UID:       "gateway-uid",
			Spec: gwv1.GatewaySpec{
				GatewayClassName: wellknown.DefaultAgwClassName,
			},
		}
		gw.SetGroupVersionKind(wellknown.GatewayGVK)
		return gw
	}

	createPDB := func(
		name string,
		gatewayName string,
		ownerRefs []metav1.OwnerReference,
	) *policyv1.PodDisruptionBudget {
		pdb := &policyv1.PodDisruptionBudget{
			Kind:            wellknown.PodDisruptionBudgetGVK.Kind,
			APIVersion:      wellknown.PodDisruptionBudgetGVK.GroupVersion().String(),
			Name:            name,
			Namespace:       ns,
			OwnerReferences: ownerRefs,
			Labels: map[string]string{
				wellknown.GatewayNameLabel: gatewayName,
			},
			Spec: policyv1.PodDisruptionBudgetSpec{
				Selector: &metav1.LabelSelector{
					MatchLabels: map[string]string{"app": "test"},
				},
			},
		}
		return pdb
	}

	createHPA := func(
		name string,
		gatewayName string,
		ownerRefs []metav1.OwnerReference,
	) *autoscalingv2.HorizontalPodAutoscaler {
		hpa := &autoscalingv2.HorizontalPodAutoscaler{
			Kind:            wellknown.HorizontalPodAutoscalerGVK.Kind,
			APIVersion:      wellknown.HorizontalPodAutoscalerGVK.GroupVersion().String(),
			Name:            name,
			Namespace:       ns,
			OwnerReferences: ownerRefs,
			Labels: map[string]string{
				wellknown.GatewayNameLabel: gatewayName,
			},
			Spec: autoscalingv2.HorizontalPodAutoscalerSpec{
				ScaleTargetRef: autoscalingv2.CrossVersionObjectReference{
					Kind: "Deployment",
					Name: deployName,
				},
				MinReplicas: new(int32(1)),
				MaxReplicas: 10,
			},
		}
		return hpa
	}

	ownerRefForGateway := func(gw *gwv1.Gateway, controller bool) []metav1.OwnerReference {
		return []metav1.OwnerReference{{
			APIVersion: wellknown.GatewayGVK.GroupVersion().String(),
			Kind:       wellknown.GatewayGVK.Kind,
			Name:       gw.GetName(),
			UID:        gw.GetUID(),
			Controller: &controller,
		}}
	}

	createDeployment := func(name string, gatewayName string, ownerRefs []metav1.OwnerReference) *appsv1.Deployment {
		return &appsv1.Deployment{
			Kind:            wellknown.DeploymentGVK.Kind,
			APIVersion:      wellknown.DeploymentGVK.GroupVersion().String(),
			Name:            name,
			Namespace:       ns,
			OwnerReferences: ownerRefs,
			Labels: map[string]string{
				wellknown.GatewayNameLabel: gatewayName,
			},
		}
	}

	createDaemonSet := func(name string, gatewayName string, ownerRefs []metav1.OwnerReference) *appsv1.DaemonSet {
		return &appsv1.DaemonSet{
			Kind:            wellknown.DaemonSetGVK.Kind,
			APIVersion:      wellknown.DaemonSetGVK.GroupVersion().String(),
			Name:            name,
			Namespace:       ns,
			OwnerReferences: ownerRefs,
			Labels: map[string]string{
				wellknown.GatewayNameLabel: gatewayName,
			},
		}
	}

	createVPA := func(
		name string,
		gatewayName string,
		ownerRefs []metav1.OwnerReference,
	) *unstructured.Unstructured {
		vpa := &unstructured.Unstructured{Object: map[string]any{
			"apiVersion": wellknown.VerticalPodAutoscalerGVK.GroupVersion().String(),
			"kind":       wellknown.VerticalPodAutoscalerGVK.Kind,
			"metadata": map[string]any{
				"name":      name,
				"namespace": ns,
				"labels": map[string]any{
					wellknown.GatewayNameLabel: gatewayName,
				},
			},
			"spec": map[string]any{
				"targetRef": map[string]any{
					"apiVersion": wellknown.DeploymentGVK.GroupVersion().String(),
					"kind":       wellknown.DeploymentGVK.Kind,
					"name":       deployName,
				},
			},
		}}
		vpa.SetGroupVersionKind(wellknown.VerticalPodAutoscalerGVK)
		vpa.SetOwnerReferences(ownerRefs)

		return vpa
	}

	t.Run("prunes PDB when not in desired set", func(t *testing.T) {
		gw := createGateway()
		pdb := createPDB(pdbName, gwName, ownerRefForGateway(gw, true))

		fc := fake.NewClient(t, gw, pdb)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// Desired set is empty - PDB should be pruned
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		// Verify PDB was deleted using dynamic client
		gvr, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		list, err := fc.Dynamic().Resource(gvr).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(list.Items))
	})

	t.Run("keeps PDB when in desired set", func(t *testing.T) {
		gw := createGateway()
		pdb := createPDB(pdbName, gwName, ownerRefForGateway(gw, true))

		fc := fake.NewClient(t, gw, pdb)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// PDB is in desired set - should be kept
		desiredPDB := createPDB(pdbName, gwName, nil)
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredPDB})
		assert.NoError(t, err)

		// Verify PDB still exists using dynamic client
		gvr, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		list, err := fc.Dynamic().Resource(gvr).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(list.Items))
		assert.Equal(t, pdbName, list.Items[0].GetName())
	})

	t.Run("skips resources belonging to a different Gateway", func(t *testing.T) {
		gw := createGateway()
		// PDB labeled for a different Gateway
		pdb := createPDB(pdbName, "other-gateway", nil)

		fc := fake.NewClient(t, gw, pdb)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// Empty desired set, but PDB belongs to a different Gateway
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		// Verify PDB was NOT deleted (different gateway label)
		gvr, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		list, err := fc.Dynamic().Resource(gvr).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(list.Items))
	})

	t.Run("prunes multiple resources in one call", func(t *testing.T) {
		gw := createGateway()
		ownerRefs := ownerRefForGateway(gw, true)
		pdb := createPDB(pdbName, gwName, ownerRefs)
		hpa := createHPA(hpaName, gwName, ownerRefs)

		fc := fake.NewClient(t, gw, pdb, hpa)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// Empty desired set - generated support resources should be pruned
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		// Verify support resources were deleted
		pdbGVR, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		pdbList, err := fc.Dynamic().Resource(pdbGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(pdbList.Items))

		hpaGVR, err := wellknown.GVKToGVR(wellknown.HorizontalPodAutoscalerGVK)
		assert.NoError(t, err)
		hpaList, err := fc.Dynamic().Resource(hpaGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(hpaList.Items))
	})

	t.Run("prunes some resources while keeping others", func(t *testing.T) {
		gw := createGateway()
		ownerRefs := ownerRefForGateway(gw, true)
		pdb := createPDB(pdbName, gwName, ownerRefs)
		hpa := createHPA(hpaName, gwName, ownerRefs)

		fc := fake.NewClient(t, gw, pdb, hpa)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// Only PDB in desired set - HPA should be pruned
		desiredPDB := createPDB(pdbName, gwName, nil)
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredPDB})
		assert.NoError(t, err)

		// Verify PDB still exists
		pdbGVR, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		pdbList, err := fc.Dynamic().Resource(pdbGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(pdbList.Items))

		// Verify HPA was deleted
		hpaGVR, err := wellknown.GVKToGVR(wellknown.HorizontalPodAutoscalerGVK)
		assert.NoError(t, err)
		hpaList, err := fc.Dynamic().Resource(hpaGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(hpaList.Items))
	})

	t.Run("handles no existing resources gracefully", func(t *testing.T) {
		gw := createGateway()

		fc := fake.NewClient(t, gw)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// No resources exist, empty desired set
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)
	})

	t.Run("handles empty desired set", func(t *testing.T) {
		gw := createGateway()
		ownerRefs := ownerRefForGateway(gw, true)
		pdb := createPDB(pdbName, gwName, ownerRefs)
		hpa := createHPA(hpaName, gwName, ownerRefs)

		fc := fake.NewClient(t, gw, pdb, hpa)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		// All resources should be pruned with empty desired set
		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		// Verify all were deleted
		pdbGVR, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		pdbList, err := fc.Dynamic().Resource(pdbGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(pdbList.Items))

		hpaGVR, err := wellknown.GVKToGVR(wellknown.HorizontalPodAutoscalerGVK)
		assert.NoError(t, err)
		hpaList, err := fc.Dynamic().Resource(hpaGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(hpaList.Items))
	})

	t.Run("keeps VPA when default pruner has no VPA GVR mapping", func(t *testing.T) {
		gw := createGateway()
		vpaGVR := wellknown.VerticalPodAutoscalerGVK.GroupVersion().WithResource("verticalpodautoscalers")
		vpa := createVPA("test-vpa", gwName, ownerRefForGateway(gw, true))

		fc := fake.NewClientWithExtraGVRs(t, []schema.GroupVersionResource{vpaGVR}, gw)
		_, err := fc.Dynamic().Resource(vpaGVR).Namespace(ns).Create(ctx, vpa, metav1.CreateOptions{})
		assert.NoError(t, err)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err = d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		_, err = fc.Dynamic().Resource(vpaGVR).Namespace(ns).Get(ctx, "test-vpa", metav1.GetOptions{})
		assert.NoError(t, err)
	})

	t.Run("prunes VPA when explicit VPA GVR mapping is supplied", func(t *testing.T) {
		gw := createGateway()
		deploymentGVR := wellknown.DeploymentGVK.GroupVersion().WithResource("deployments")
		daemonSetGVR := wellknown.DaemonSetGVK.GroupVersion().WithResource("daemonsets")
		pdbGVR := wellknown.PodDisruptionBudgetGVK.GroupVersion().WithResource("poddisruptionbudgets")
		hpaGVR := wellknown.HorizontalPodAutoscalerGVK.GroupVersion().WithResource("horizontalpodautoscalers")
		vpaGVR := wellknown.VerticalPodAutoscalerGVK.GroupVersion().WithResource("verticalpodautoscalers")
		vpa := createVPA("test-vpa", gwName, ownerRefForGateway(gw, true))
		baseClient := fake.NewClient(t, gw)
		fc := dynamicOverrideClient{
			Client: baseClient,
			dynamicClient: dynamicfake.NewSimpleDynamicClientWithCustomListKinds(
				scheme,
				map[schema.GroupVersionResource]string{
					deploymentGVR: "DeploymentList",
					daemonSetGVR:  "DaemonSetList",
					pdbGVR:        "PodDisruptionBudgetList",
					hpaGVR:        "HorizontalPodAutoscalerList",
					vpaGVR:        "VerticalPodAutoscalerList",
				},
				vpa,
			),
		}
		d := getDeployer(
			t,
			fc,
			deployer.WithGVKToGVRMapper(map[schema.GroupVersionKind]schema.GroupVersionResource{
				wellknown.VerticalPodAutoscalerGVK: vpaGVR,
			}),
		)
		baseClient.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		_, err = fc.Dynamic().Resource(vpaGVR).Namespace(ns).Get(ctx, "test-vpa", metav1.GetOptions{})
		assert.Equal(t, true, apierrors.IsNotFound(err))
	})

	t.Run("prunes stale Deployment when desired workload is DaemonSet", func(t *testing.T) {
		gw := createGateway()
		deployment := createDeployment(gwName, gwName, ownerRefForGateway(gw, true))
		desiredDaemonSet := createDaemonSet(gwName, gwName, nil)

		fc := fake.NewClient(t, gw, deployment)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDaemonSet})
		assert.NoError(t, err)

		deploymentGVR, err := wellknown.GVKToGVR(wellknown.DeploymentGVK)
		assert.NoError(t, err)
		deploymentList, err := fc.Dynamic().Resource(deploymentGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(deploymentList.Items))
	})

	t.Run("prunes stale Deployment for long Gateway name labeled with safe value", func(t *testing.T) {
		longGwName := strings.Join([]string{
			"extremely-long-gateway-name-that-exceeds-the-sixty-three-character-limit",
			"imposed-by-kubernetes-dns-naming-requirements",
		}, "-")
		safeGwName := "extremely-long-gateway-name-that-exceeds-the-sixty-ff41b39ff097"
		gw := createGateway()
		gw.Name = longGwName
		deployment := createDeployment(safeGwName, safeGwName, ownerRefForGateway(gw, true))
		desiredDaemonSet := createDaemonSet(safeGwName, safeGwName, nil)

		fc := fake.NewClient(t, gw, deployment)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDaemonSet})
		assert.NoError(t, err)

		deploymentGVR, err := wellknown.GVKToGVR(wellknown.DeploymentGVK)
		assert.NoError(t, err)
		deploymentList, err := fc.Dynamic().Resource(deploymentGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(deploymentList.Items))
	})

	t.Run("prunes stale HPA when desired workload is DaemonSet", func(t *testing.T) {
		gw := createGateway()
		ownerRefs := ownerRefForGateway(gw, true)
		deployment := createDeployment(gwName, gwName, ownerRefs)
		hpa := createHPA(hpaName, gwName, ownerRefs)
		desiredDaemonSet := createDaemonSet(gwName, gwName, nil)

		fc := fake.NewClient(t, gw, deployment, hpa)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDaemonSet})
		assert.NoError(t, err)

		hpaGVR, err := wellknown.GVKToGVR(wellknown.HorizontalPodAutoscalerGVK)
		assert.NoError(t, err)
		hpaList, err := fc.Dynamic().Resource(hpaGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(hpaList.Items))
	})

	t.Run("prunes stale DaemonSet when desired workload is Deployment", func(t *testing.T) {
		gw := createGateway()
		daemonSet := createDaemonSet(gwName, gwName, ownerRefForGateway(gw, true))
		desiredDeployment := createDeployment(gwName, gwName, nil)

		fc := fake.NewClient(t, gw, daemonSet)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDeployment})
		assert.NoError(t, err)

		daemonSetGVR, err := wellknown.GVKToGVR(wellknown.DaemonSetGVK)
		assert.NoError(t, err)
		daemonSetList, err := fc.Dynamic().Resource(daemonSetGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 0, len(daemonSetList.Items))
	})

	t.Run("keeps stale workload without Gateway owner reference", func(t *testing.T) {
		gw := createGateway()
		deployment := createDeployment(gwName, gwName, nil)
		desiredDaemonSet := createDaemonSet(gwName, gwName, nil)

		fc := fake.NewClient(t, gw, deployment)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDaemonSet})
		assert.NoError(t, err)

		deploymentGVR, err := wellknown.GVKToGVR(wellknown.DeploymentGVK)
		assert.NoError(t, err)
		deploymentList, err := fc.Dynamic().Resource(deploymentGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(deploymentList.Items))
	})

	t.Run("keeps labeled resources without Gateway controller owner reference", func(t *testing.T) {
		gw := createGateway()
		deployment := createDeployment("user-deploy", gwName, nil)
		daemonSet := createDaemonSet("user-daemonset", gwName, nil)
		pdb := createPDB("user-pdb", gwName, nil)
		hpa := createHPA("user-hpa", gwName, nil)

		fc := fake.NewClient(t, gw, deployment, daemonSet, pdb, hpa)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{})
		assert.NoError(t, err)

		deploymentGVR, err := wellknown.GVKToGVR(wellknown.DeploymentGVK)
		assert.NoError(t, err)
		deploymentList, err := fc.Dynamic().Resource(deploymentGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(deploymentList.Items))

		daemonSetGVR, err := wellknown.GVKToGVR(wellknown.DaemonSetGVK)
		assert.NoError(t, err)
		daemonSetList, err := fc.Dynamic().Resource(daemonSetGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(daemonSetList.Items))

		pdbGVR, err := wellknown.GVKToGVR(wellknown.PodDisruptionBudgetGVK)
		assert.NoError(t, err)
		pdbList, err := fc.Dynamic().Resource(pdbGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(pdbList.Items))

		hpaGVR, err := wellknown.GVKToGVR(wellknown.HorizontalPodAutoscalerGVK)
		assert.NoError(t, err)
		hpaList, err := fc.Dynamic().Resource(hpaGVR).Namespace(ns).List(ctx, metav1.ListOptions{})
		assert.NoError(t, err)
		assert.Equal(t, 1, len(hpaList.Items))
	})

	t.Run("keeps stale workload with non-controller Gateway owner reference", func(t *testing.T) {
		gw := createGateway()
		deployment := createDeployment(gwName, gwName, ownerRefForGateway(gw, false))
		desiredDaemonSet := createDaemonSet(gwName, gwName, nil)

		fc := fake.NewClient(t, gw, deployment)
		d := getDeployer(t, fc)
		fc.RunAndWait(test.NewStop(t))

		err := d.PruneRemovedResources(ctx, gw, []common.KubeObject{desiredDaemonSet})
		assert.NoError(t, err)

		deploymentGVR, err := wellknown.GVKToGVR(wellknown.DeploymentGVK)
		assert.NoError(t, err)
		_, err = fc.Dynamic().Resource(deploymentGVR).Namespace(ns).Get(ctx, gwName, metav1.GetOptions{})
		assert.NoError(t, err)
	})
}
