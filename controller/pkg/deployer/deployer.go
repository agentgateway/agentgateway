package deployer

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"text/template"

	"k8s.io/apimachinery/pkg/api/equality"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	"k8s.io/apimachinery/pkg/util/yaml"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/logging"
	"github.com/agentgateway/agentgateway/controller/pkg/util/sets"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

var logger = logging.New("deployer")

// allowedRenderedGVKs are the kinds the proxy templates and the AgentgatewayParameters overlays produce.
var allowedRenderedGVKs = sets.New(
	wellknown.DeploymentGVK,
	wellknown.DaemonSetGVK,
	wellknown.ServiceGVK,
	wellknown.ServiceAccountGVK,
	wellknown.ConfigMapGVK,
	wellknown.PodDisruptionBudgetGVK,
	wellknown.HorizontalPodAutoscalerGVK,
	wellknown.VerticalPodAutoscalerGVK,
)

type ControlPlaneInfo struct {
	XdsHost          string
	AgwXdsPort       uint32
	XdsTLS           bool
	XdsTLSSecretName string
	ControlPlaneNs   string
	XdsTlsCaCert     string
}

// InferenceExtInfo defines the runtime state of Gateway API inference extensions.
type InferenceExtInfo struct{}

type ImageInfo struct {
	Registry   string
	Tag        string
	PullPolicy string
}

// Custom patcher; used for testing since SSA does not work with Dynamic fake client
type Patcher func(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error

// A Deployer is responsible for deploying proxies and inference extensions.
type Deployer struct {
	agwControllerName                    string
	agwGatewayClassName                  string
	proxyTemplates                       *template.Template
	scheme                               *runtime.Scheme
	client                               apiclient.Client
	helmValues                           HelmValuesGenerator
	helmReleaseNameAndNamespaceGenerator func(obj common.KubeObject) (string, string)
	gvkToGVRMapper                       map[schema.GroupVersionKind]schema.GroupVersionResource
	patcher                              Patcher
}

type Option func(*Deployer)

func WithPatcher(p Patcher) Option {
	return func(d *Deployer) {
		d.patcher = p
	}
}

func WithGVKToGVRMapper(m map[schema.GroupVersionKind]schema.GroupVersionResource) Option {
	return func(d *Deployer) {
		d.gvkToGVRMapper = m
	}
}

// NewDeployerWithMultipleCharts creates a new gateway deployer.
func NewDeployerWithMultipleCharts(
	agwControllerName, agwGatewayClassName string,
	scheme *runtime.Scheme,
	client apiclient.Client,
	proxyTemplates *template.Template,
	hvg HelmValuesGenerator,
	helmReleaseNameAndNamespaceGenerator func(obj common.KubeObject) (string, string),
	opts ...Option,
) *Deployer {
	d := &Deployer{
		agwControllerName:                    agwControllerName,
		agwGatewayClassName:                  agwGatewayClassName,
		scheme:                               scheme,
		client:                               client,
		proxyTemplates:                       proxyTemplates,
		helmValues:                           hvg,
		helmReleaseNameAndNamespaceGenerator: helmReleaseNameAndNamespaceGenerator,
		patcher:                              applyPatch,
	}
	for _, o := range opts {
		o(d)
	}
	return d
}

func applyPatch(client apiclient.Client, fieldManager string, gvr schema.GroupVersionResource, name string, namespace string, data []byte, subresources ...string) error {
	c := client.Dynamic().Resource(gvr).Namespace(namespace)
	_, err := c.Patch(context.Background(), name, types.ApplyPatchType, data, metav1.PatchOptions{
		Force:        new(true),
		FieldManager: fieldManager,
	}, subresources...)
	return err
}

func JsonConvert(in *HelmConfig, out any) error {
	b, err := json.Marshal(in)
	if err != nil {
		return err
	}
	return json.Unmarshal(b, out)
}

func (d *Deployer) RenderChartToObjects(ns, name string, vals map[string]any) ([]common.KubeObject, error) {
	objs, err := d.RenderToObjects(ns, name, vals)
	if err != nil {
		return nil, err
	}

	for _, obj := range objs {
		obj.SetNamespace(ns)
	}

	return objs, nil
}

// RenderToObjects renders the proxy templates and decodes the resulting Kubernetes objects.
func (d *Deployer) RenderToObjects(ns, name string, vals map[string]any) ([]common.KubeObject, error) {
	manifest, err := d.RenderManifest(ns, name, vals)
	if err != nil {
		return nil, err
	}

	objs, err := ConvertYAMLToObjects(d.scheme, manifest)
	if err != nil {
		return nil, fmt.Errorf("failed to decode proxy manifest for %s.%s: %w", ns, name, err)
	}
	return objs, nil
}

// GetObjsToDeploy does the following:
//
// * uses HelmValuesGenerator to perform lookup/merging etc to get a final set of helm values
//
// * render the proxy templates into Kubernetes objects using those values
//
// * sets ownerRefs on all generated objects
//
// * returns the objects to be deployed by the caller
//
// obj can currently be a pointer to a Gateway (https://github.com/kubernetes-sigs/gateway-api/blob/main/apis/v1/gateway_types.go#L35) or
//
//	a pointer to an InferencePool (https://github.com/kubernetes-sigs/gateway-api-inference-extension/blob/main/api/v1alpha2/inferencepool_types.go#L30)
func (d *Deployer) GetObjsToDeploy(ctx context.Context, obj common.KubeObject) ([]common.KubeObject, error) {
	objectGVK := d.objectGVK(obj)
	vals, err := d.helmValues.GetValues(ctx, obj)
	if err != nil {
		return nil, fmt.Errorf("failed to get helm values for object %s %s/%s: %w", objectGVK.String(), obj.GetNamespace(), obj.GetName(), err)
	}
	if vals == nil {
		return nil, nil
	}
	logger.Debug("got deployer helm values",
		"name", obj.GetName(),
		"namespace", obj.GetNamespace(),
		"gvk", objectGVK.String(),
		"values", vals,
	)

	rname, rns := d.helmReleaseNameAndNamespaceGenerator(obj)
	objs, err := d.RenderToObjects(rns, rname, vals)
	if err != nil {
		return nil, fmt.Errorf("failed to get objects to deploy %s.%s: %w", obj.GetNamespace(), obj.GetName(), err)
	}

	// Apply post-processing if the HelmValuesGenerator implements ObjectPostProcessor
	if postProcessor, ok := d.helmValues.(ObjectPostProcessor); ok {
		var err error
		objs, err = postProcessor.PostProcessObjects(ctx, obj, objs)
		if err != nil {
			return nil, fmt.Errorf("failed to post-process objects for %s.%s: %w", obj.GetNamespace(), obj.GetName(), err)
		}
	}

	// The rendered output is built from user-controlled values, so it must stay within the
	// kinds and names the templates produce and the owner's namespace. Every object is named after
	// the owner, except the xDS CA ConfigMap.
	name := safeLabelValue(obj.GetName())
	for _, o := range objs {
		gvk := o.GetObjectKind().GroupVersionKind()
		if !allowedRenderedGVKs.Contains(gvk) {
			return nil, fmt.Errorf("rendered object %s %q for %s.%s has unexpected kind", gvk, o.GetName(), obj.GetNamespace(), obj.GetName())
		}
		if ns := o.GetNamespace(); ns != "" && ns != obj.GetNamespace() {
			return nil, fmt.Errorf("rendered object %s %q for %s.%s has namespace %q, must be %q",
				gvk, o.GetName(), obj.GetNamespace(), obj.GetName(), ns, obj.GetNamespace())
		}
		if o.GetName() != name && (gvk != wellknown.ConfigMapGVK || o.GetName() != name+"-xds-ca") {
			return nil, fmt.Errorf("rendered object %s %q for %s.%s has unexpected name, must be %q",
				gvk, o.GetName(), obj.GetNamespace(), obj.GetName(), name)
		}
	}

	return objs, nil
}

// objectGVK returns the object's runtime GVK, falling back to known deployer
// input types or an unambiguous scheme lookup when TypeMeta is not populated.
func (d *Deployer) objectGVK(obj common.KubeObject) schema.GroupVersionKind {
	gvk := obj.GetObjectKind().GroupVersionKind()
	if !gvk.Empty() {
		return gvk
	}

	switch obj.(type) {
	case *gwv1.Gateway:
		return wellknown.GatewayGVK
	case *inf.InferencePool:
		return wellknown.InferencePoolGVK
	}

	if d.scheme == nil {
		return gvk
	}

	gvks, _, err := d.scheme.ObjectKinds(obj)
	if err != nil || len(gvks) != 1 {
		return gvk
	}

	return gvks[0]
}

// Deprecated: use SetNamespaceAndOwnerWithGVK
// Using this without specifying the GVK breaks with client-go clients which do not set the
// GVK in the TypeMeta after the initial List()
func (d *Deployer) SetNamespaceAndOwner(owner common.KubeObject, objs []common.KubeObject) []common.KubeObject {
	return d.SetNamespaceAndOwnerWithGVK(owner, owner.GetObjectKind().GroupVersionKind(), objs)
}

// SetNamespaceAndOwnerWithGVK sets namespace and ownerRef for rendered objects using the owner GVK
func (d *Deployer) SetNamespaceAndOwnerWithGVK(owner common.KubeObject, ownerGVK schema.GroupVersionKind, objs []common.KubeObject) []common.KubeObject {
	// Ensure that each namespaced rendered object has its namespace and ownerRef set.
	for _, renderedObj := range objs {
		gvk := renderedObj.GetObjectKind().GroupVersionKind()
		if kubeutils.IsNamespacedGVK(gvk) {
			if renderedObj.GetNamespace() == "" {
				renderedObj.SetNamespace(owner.GetNamespace())
			}
			// here we rely on common.KubeObject interface to retrieve type metadata instead of using hard-coded values
			// this works for resources retrieved using kube api,
			// but these fields won't be set on newly instantiated objects
			renderedObj.SetOwnerReferences([]metav1.OwnerReference{{
				APIVersion: ownerGVK.GroupVersion().String(),
				Kind:       ownerGVK.Kind,
				Name:       owner.GetName(),
				UID:        owner.GetUID(),
				Controller: new(true),
			}})
		} else {
			// TODO [danehans]: Not sure why a ns must be set for cluster-scoped objects:
			// "failed to apply object rbac.authorization.k8s.io/v1, Kind=ClusterRoleBinding
			// vllm-llama2-7b-pool-endpoint-picker: Namespace parameter required".
			renderedObj.SetNamespace("")
		}
	}

	return objs
}

func (d *Deployer) DeployObjs(ctx context.Context, objs []common.KubeObject) error {
	return d.DeployObjsWithSource(ctx, objs, nil)
}

func (d *Deployer) DeployObjsWithSource(ctx context.Context, objs []common.KubeObject, sourceObj common.KubeObject) error {
	controllerName := d.agwControllerName
	var sourceGVK schema.GroupVersionKind
	if sourceObj != nil {
		sourceGVK = d.objectGVK(sourceObj)
	}

	for _, obj := range objs {
		u, err := kubeutils.ToUnstructured(obj)
		if err != nil {
			return fmt.Errorf("error converting object %s to unstructured: %w", kubeutils.NamespacedNameFrom(obj), err)
		}
		gvr, err := d.gvkToGVR(obj.GetObjectKind().GroupVersionKind())
		if err != nil {
			return fmt.Errorf("error getting GVR for object %s: %w", kubeutils.NamespacedNameFrom(obj), err)
		}

		// Get the existing object from the cache to check if it needs to be updated
		c := d.client.Dynamic().Resource(gvr).Namespace(obj.GetNamespace())
		existing, err := c.Get(ctx, obj.GetName(), metav1.GetOptions{})
		// Avoid modifying the existing object from the cache
		existing = existing.DeepCopy()

		// If the object doesn't exist or there's an error other than "not found", proceed with patching
		switch {
		case err == nil:
			if sourceObj != nil {
				owner := metav1.GetControllerOf(existing)
				ownedBySource := false
				if owner != nil {
					ownerGV, ownerErr := schema.ParseGroupVersion(owner.APIVersion)
					ownedBySource = ownerErr == nil && ownerGV.Group == sourceGVK.Group &&
						owner.Kind == sourceGVK.Kind && owner.Name == sourceObj.GetName()
				}
				if !ownedBySource {
					return fmt.Errorf("cannot deploy object %s %s/%s: resource already exists and is not controlled by %s %s/%s",
						obj.GetObjectKind().GroupVersionKind().String(), obj.GetNamespace(), obj.GetName(),
						sourceGVK.Kind, sourceObj.GetNamespace(), sourceObj.GetName())
				}
			}
			// zero out fields that api server changes
			existing.SetResourceVersion("")
			existing.SetGeneration(0)
			existing.SetUID("")
			existing.SetCreationTimestamp(metav1.Time{})
			existing.SetDeletionTimestamp(nil)
			existing.SetDeletionGracePeriodSeconds(nil)
			existing.SetManagedFields(nil)
			// clear the status from existing object. Uses SetNestedField if u.Object["status"] exists
			// to ensure they are equal
			if v, ok := u.Object["status"]; ok {
				unstructured.SetNestedField(existing.Object, v, "status")
			} else {
				unstructured.RemoveNestedField(existing.Object, "status")
			}
			// Check if the objects are equal - if they are, skip the patch
			if equality.Semantic.DeepEqual(u, existing) {
				logger.Debug("object unchanged, skipping apply",
					"kind", obj.GetObjectKind().GroupVersionKind().String(),
					"namespace", obj.GetNamespace(),
					"name", obj.GetName())
				continue
			}
		case !apierrors.IsNotFound(err):
			logger.Debug("error getting existing object, will apply anyway",
				"kind", obj.GetObjectKind().GroupVersionKind().String(),
				"namespace", obj.GetNamespace(),
				"name", obj.GetName(),
				"error", err)
		default:
			// do nothing - this is a non-existent object

			// TODO: inc a metric when we add metrics.
		}

		logger.Debug("deploying object", "kind", obj.GetObjectKind(), "namespace", obj.GetNamespace(), "name", obj.GetName())
		js, err := json.Marshal(u.Object)
		if err != nil {
			return err
		}
		if err := d.patcher(d.client, controllerName, gvr, u.GetName(), u.GetNamespace(), js); err != nil {
			return fmt.Errorf("failed to apply object %s %s/%s: %w", u.GetObjectKind().GroupVersionKind().String(), u.GetNamespace(), u.GetName(), err)
		}
	}
	return nil
}

// PruneRemovedResources deletes generated resources associated with the owner when they are
// no longer in the desired set. This removes stale workloads after workload-kind switches
// and stale autoscaling or disruption resources after configuration changes.
func (d *Deployer) PruneRemovedResources(ctx context.Context, owner common.KubeObject, desiredObjs []common.KubeObject) error {
	ownerNamespace := owner.GetNamespace()
	labelSelector := fmt.Sprintf("%s=%s", wellknown.GatewayNameLabel, safeLabelValue(owner.GetName()))

	// Build map of desired resources by GVK
	desiredByGVK := make(map[schema.GroupVersionKind]map[string]bool)
	for _, obj := range desiredObjs {
		gvk := obj.GetObjectKind().GroupVersionKind()
		if _, exists := desiredByGVK[gvk]; !exists {
			desiredByGVK[gvk] = make(map[string]bool)
		}
		desiredByGVK[gvk][obj.GetName()] = true
	}

	// Check each target GVK for resources to prune
	targetGVKs := []schema.GroupVersionKind{
		wellknown.DeploymentGVK,
		wellknown.DaemonSetGVK,
		wellknown.PodDisruptionBudgetGVK,
		wellknown.HorizontalPodAutoscalerGVK,
		wellknown.VerticalPodAutoscalerGVK,
	}

	var pruningErrors []error

	for _, gvk := range targetGVKs {
		// Convert GVK to GVR
		gvr, err := d.gvkToGVR(gvk)
		if err != nil {
			logger.Debug("skipping pruning for unknown GVK", "gvk", gvk.String(), "error", err)
			continue
		}

		// List resources of this type in the namespace owned by this gateway
		client := d.client.Dynamic().Resource(gvr).Namespace(ownerNamespace)
		list, err := client.List(ctx, metav1.ListOptions{LabelSelector: labelSelector})
		if err != nil {
			if apierrors.IsNotFound(err) {
				// Resource type doesn't exist (e.g., VPA CRD not installed)
				logger.Debug("resource type not found, skipping pruning", "gvk", gvk.String())
				continue
			}
			return fmt.Errorf("failed to list resources for pruning %s: %w", gvk.String(), err)
		}

		// Check each resource for pruning
		for _, item := range list.Items {
			// User-managed resources can share the Gateway label with generated objects.
			// Require a controller owner reference before pruning any target kind.
			if !hasControllerOwnerRef(owner, &item) {
				continue
			}

			// Check if resource is in desired set
			resourceName := item.GetName()
			if desiredSet, exists := desiredByGVK[gvk]; exists && desiredSet[resourceName] {
				// Resource is desired, keep it
				continue
			}

			// Resource is not desired, delete it
			logger.Info("pruning removed resource",
				"gvk", gvk.String(),
				"namespace", ownerNamespace,
				"name", resourceName,
				"owner", owner.GetName())

			err := client.Delete(ctx, resourceName, metav1.DeleteOptions{})
			if err != nil && !apierrors.IsNotFound(err) {
				pruningErrors = append(pruningErrors, fmt.Errorf("failed to delete resource %s/%s: %w", gvk.String(), resourceName, err))
				logger.Debug("error pruning removed resource",
					"gvk", gvk.String(),
					"namespace", ownerNamespace,
					"name", resourceName,
					"owner", owner.GetName(),
					"error", err.Error(),
				)
			}
		}
	}

	if len(pruningErrors) > 0 {
		return errors.Join(pruningErrors...)
	}

	return nil
}

func hasControllerOwnerRef(owner common.KubeObject, obj common.KubeObject) bool {
	for _, ref := range obj.GetOwnerReferences() {
		if ref.APIVersion != wellknown.GatewayGVK.GroupVersion().String() ||
			ref.Kind != wellknown.GatewayGVK.Kind ||
			ref.Name != owner.GetName() ||
			ref.Controller == nil ||
			!*ref.Controller {
			continue
		}
		if owner.GetUID() != "" && ref.UID != owner.GetUID() {
			continue
		}
		return true
	}
	return false
}

func (d *Deployer) gvkToGVR(gvk schema.GroupVersionKind) (schema.GroupVersionResource, error) {
	// 1. Try our lib
	gvr, err := wellknown.GVKToGVR(gvk)
	if err == nil {
		return gvr, nil
	}

	// 2. Try custom mapper
	if gvr, ok := d.gvkToGVRMapper[gvk]; ok {
		return gvr, nil
	}

	return schema.GroupVersionResource{}, fmt.Errorf("unknown GVK: %v", gvk)
}

func (d *Deployer) GetGvksToWatch(ctx context.Context, vals map[string]any) ([]schema.GroupVersionKind, error) {
	// Render a representative Gateway to discover which resource kinds to watch.
	objs, err := d.RenderChartToObjects("default", "default", vals)
	if err != nil {
		return nil, err
	}
	var ret []schema.GroupVersionKind
	for _, obj := range objs {
		gvk := obj.GetObjectKind().GroupVersionKind()
		if !slices.Contains(ret, gvk) {
			ret = append(ret, gvk)
		}
	}

	logger.Debug("watching GVKs", "gvks", ret)
	return ret, nil
}

func ConvertYAMLToObjects(scheme *runtime.Scheme, yamlData []byte) ([]common.KubeObject, error) {
	var objs []common.KubeObject

	// Split the YAML manifest into separate documents
	decoder := yaml.NewYAMLOrJSONDecoder(bytes.NewReader(yamlData), 4096)
	for {
		var obj unstructured.Unstructured
		if err := decoder.Decode(&obj); err != nil {
			if err == io.EOF {
				break
			}
			return nil, err
		}
		// try to translate to real objects, so they are easier to query later
		gvk := obj.GetObjectKind().GroupVersionKind()
		if realObj, err := scheme.New(gvk); err == nil {
			if realObj, ok := realObj.(common.KubeObject); ok {
				if err := runtime.DefaultUnstructuredConverter.FromUnstructured(obj.Object, realObj); err == nil {
					objs = append(objs, realObj)
					continue
				}
			}
		} else if len(obj.Object) == 0 {
			// This can happen with an "empty" document
			continue
		}

		objs = append(objs, &obj)
	}

	return objs, nil
}
