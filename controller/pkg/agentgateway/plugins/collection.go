package plugins

import (
	networkingclient "istio.io/client-go/pkg/apis/networking/v1"
	"istio.io/istio/pilot/pkg/serviceregistry/ambient"
	"istio.io/istio/pkg/config/schema/gvr"
	istiokube "istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/kube/controllers"
	"istio.io/istio/pkg/kube/kclient"
	"istio.io/istio/pkg/kube/krt"
	"istio.io/istio/pkg/kube/kubetypes"
	"istio.io/istio/pkg/ptr"
	"istio.io/istio/pkg/slices"
	certificatesv1 "k8s.io/api/certificates/v1"
	corev1 "k8s.io/api/core/v1"
	discovery "k8s.io/api/discovery/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"
	gwxv1a1 "sigs.k8s.io/gateway-api/apisx/v1alpha1"

	apisettings "github.com/agentgateway/agentgateway/controller/api/settings"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	kgwversioned "github.com/agentgateway/agentgateway/controller/pkg/client/clientset/versioned"
	"github.com/agentgateway/agentgateway/controller/pkg/meshconfig"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/collections"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
	krtpkg "github.com/agentgateway/agentgateway/controller/pkg/utils/krtutil"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

type AgwCollections struct {
	OurClient kgwversioned.Interface
	Client    apiclient.Client
	KrtOpts   krtutil.KrtOptions
	Settings  apisettings.Settings

	GatewaysForDeployer krt.Collection[collections.GatewayForDeployer]

	// Core Kubernetes resources
	Namespaces            krt.Collection[*corev1.Namespace]
	Nodes                 krt.Collection[*corev1.Node]
	Pods                  krt.Collection[*corev1.Pod]
	Services              krt.Collection[*corev1.Service]
	ServicesByNamespace   krt.Index[string, *corev1.Service]
	Secrets               krt.Collection[*corev1.Secret]
	SecretsByNamespace    krt.Index[string, *corev1.Secret]
	ConfigMaps            krt.Collection[*corev1.ConfigMap]
	ConfigMapsByNamespace krt.Index[string, *corev1.ConfigMap]
	// ClusterTrustBundles is nil if the cluster does not serve the ClusterTrustBundle API.
	ClusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle]
	EndpointSlices      krt.Collection[*discovery.EndpointSlice]

	// Istio resources for ambient mesh
	WorkloadEntries krt.Collection[*networkingclient.WorkloadEntry]
	ServiceEntries  krt.Collection[*networkingclient.ServiceEntry]
	MeshConfig      krt.Singleton[ambient.MeshConfig]

	// Gateway API resources
	GatewayClasses          krt.Collection[*gwv1.GatewayClass]
	Gateways                krt.Collection[*gwv1.Gateway]
	GatewaysByNamespace     krt.Index[string, *gwv1.Gateway]
	HTTPRoutes              krt.Collection[*gwv1.HTTPRoute]
	HTTPRoutesByNamespace   krt.Index[string, *gwv1.HTTPRoute]
	GRPCRoutes              krt.Collection[*gwv1.GRPCRoute]
	GRPCRoutesByNamespace   krt.Index[string, *gwv1.GRPCRoute]
	TCPRoutes               krt.Collection[*gwv1.TCPRoute]
	TLSRoutes               krt.Collection[*gwv1.TLSRoute]
	UDPRoutes               krt.Collection[*gwv1.UDPRoute]
	ReferenceGrants         krt.Collection[*gwv1b1.ReferenceGrant]
	BackendTLSPolicies      krt.Collection[*gwv1.BackendTLSPolicy]
	ListenerSets            krt.Collection[*gwv1.ListenerSet]
	ListenerSetsByNamespace krt.Index[string, *gwv1.ListenerSet]
	XBackends               krt.Collection[*gwxv1a1.XBackend]
	XBackendsByNamespace    krt.Index[string, *gwxv1a1.XBackend]

	// Extended resources
	InferencePools            krt.Collection[*inf.InferencePool]
	InferencePoolsByNamespace krt.Index[string, *inf.InferencePool]

	// agentgateway resources
	Backends             krt.Collection[*agentgateway.AgentgatewayBackend]
	BackendsByNamespace  krt.Index[string, *agentgateway.AgentgatewayBackend]
	Models               krt.Collection[*agentgateway.AgentgatewayModel]
	ModelsByNamespace    krt.Index[string, *agentgateway.AgentgatewayModel]
	AgentgatewayPolicies krt.Collection[*agentgateway.AgentgatewayPolicy]

	// ModelSources are additional model APIs, keyed by kind.
	ModelSources map[schema.GroupKind]ModelSource

	// ControllerName is the name of the Gateway controller.
	ControllerName string
	// SystemNamespace is control plane system namespace (default is agentgateway-system)
	SystemNamespace string
	// IstioNamespace is the Istio control plane namespace (default is istio-system)
	IstioNamespace string
	// IstioRevision is the Istio revision of the Istio control plane (default is "default").
	IstioRevision string
	// IstioAutoEnabled turns on Istio integration by default for built-in-class gateways
	IstioAutoEnabled bool
	// IstioClusterId / IstioNetwork / IstioCaAddress are control-plane-wide mesh values.
	// Gateway that have istio enabled will have them propagated on envs when deployed.
	IstioClusterId string
	IstioNetwork   string
	IstioCaAddress string
}

// NewAgwCollections initializes the core krt collections.
// Collections that rely on plugins aren't initialized here,
// and InitPlugins must be called.
func NewAgwCollections(
	krtOptions krtutil.KrtOptions,
	client apiclient.Client,
	agwControllerName string,
	settings apisettings.Settings,
	systemNamespace string,
) (*AgwCollections, error) {
	filter := kclient.Filter{ObjectFilter: client.ObjectFilter()}
	gateways := krt.WrapClient(kclient.NewFilteredDelayed[*gwv1.Gateway](
		client, wellknown.GatewayGVR, filter), krtOptions.ToOptions("informer/Gateways")...)
	gatewayClasses := krt.WrapClient(kclient.NewFilteredDelayed[*gwv1.GatewayClass](
		client, wellknown.GatewayClassGVR, filter), krtOptions.ToOptions("informer/GatewayClasses")...)
	listenerSets := krt.WrapClient(kclient.NewDelayedInformer[*gwv1.ListenerSet](
		client, wellknown.ListenerSetGVR, kubetypes.StandardInformer, filter), krtOptions.ToOptions("informer/ListenerSets")...)
	var xBackends krt.Collection[*gwxv1a1.XBackend]
	if settings.EnableXBackend {
		xBackends = krt.WrapClient(kclient.NewDelayedInformer[*gwxv1a1.XBackend](
			client, wellknown.XBackendGVR, kubetypes.StandardInformer, filter), krtOptions.ToOptions("informer/XBackends")...)
	}

	byParentRefIndex := krtpkg.UnnamedIndex(listenerSets, func(in *gwv1.ListenerSet) []collections.TargetRefIndexKey {
		pRef := in.Spec.ParentRef
		ns := ptr.OrDefault(pRef.Namespace, gwv1.Namespace(in.GetNamespace()))
		// lookup by the root object
		return []collections.TargetRefIndexKey{{
			Group:     wellknown.GatewayGroup,
			Kind:      wellknown.GatewayKind,
			Name:      string(pRef.Name),
			Namespace: string(ns),
			// this index intentionally doesn't include sectionName
		}}
	})

	configMaps := krt.WrapClient(
		kclient.NewFiltered[*corev1.ConfigMap](client, kubetypes.Filter{
			ObjectFilter: client.ObjectFilter(),
		}),
		krtOptions.ToOptions("informer/ConfigMaps")...,
	)
	var clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle]
	servesCTB, err := apiclient.ServesResource(client, wellknown.ClusterTrustBundleGVR)
	if err != nil {
		logger.Warn("failed to discover ClusterTrustBundle API, disabling ClusterTrustBundle support", "err", err)
	}
	if servesCTB {
		clusterTrustBundles = krt.NewInformer[*certificatesv1.ClusterTrustBundle](client, krtOptions.ToOptions("informer/ClusterTrustBundles")...)
	}
	meshConfig := meshconfig.NewSingleton(
		configMaps,
		settings.IstioNamespace,
		settings.IstioRevision,
		krtOptions.ToOptions("IstioMeshConfig")...,
	)

	agwCollections := &AgwCollections{
		Client:   client,
		KrtOpts:  krtOptions,
		Settings: settings,
		GatewaysForDeployer: krt.NewCollection(gateways, collections.GatewaysForDeployerTransformationFunc(
			gatewayClasses,
			listenerSets,
			byParentRefIndex,
			meshConfig,
			agwControllerName,
		), krtOptions.ToOptions("deployer/Gateways")...),
		ControllerName:   agwControllerName,
		SystemNamespace:  systemNamespace,
		IstioNamespace:   settings.IstioNamespace,
		IstioRevision:    settings.IstioRevision,
		IstioAutoEnabled: settings.IstioAutoEnabled,
		IstioClusterId:   settings.IstioClusterId,
		IstioNetwork:     settings.IstioNetwork,
		IstioCaAddress:   settings.IstioCaAddress,

		// Core Kubernetes resources
		Namespaces: krt.NewInformer[*corev1.Namespace](client, krtOptions.ToOptions("informer/Namespaces")...),
		Nodes: krt.NewFilteredInformer[*corev1.Node](client, kclient.Filter{
			ObjectFilter: client.ObjectFilter(),
		}, krtOptions.ToOptions("informer/Nodes")...),
		Pods: krt.NewFilteredInformer[*corev1.Pod](client, kclient.Filter{
			ObjectTransform: istiokube.StripPodUnusedFields,
			ObjectFilter:    client.ObjectFilter(),
		}, krtOptions.ToOptions("informer/Pods")...),

		Secrets: krt.WrapClient(
			kclient.NewFiltered[*corev1.Secret](client, kubetypes.Filter{
				FieldSelector: apiclient.SecretsFieldSelector,
				ObjectFilter:  client.ObjectFilter(),
			}),
			krtOptions.ToOptions("informer/Secrets")...,
		),
		ConfigMaps:          configMaps,
		ClusterTrustBundles: clusterTrustBundles,
		Services: krt.WrapClient(
			kclient.NewFiltered[*corev1.Service](client, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}),
			krtOptions.ToOptions("informer/Services")...),
		EndpointSlices: krt.WrapClient(
			kclient.NewFiltered[*discovery.EndpointSlice](client, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}),
			krtOptions.ToOptions("informer/EndpointSlices")...),

		// Istio resources
		WorkloadEntries: newDelayedCollectionIfVersionServed[*networkingclient.WorkloadEntry](client, gvr.WorkloadEntry, krtOptions, "WorkloadEntries"),
		ServiceEntries:  newDelayedCollectionIfVersionServed[*networkingclient.ServiceEntry](client, gvr.ServiceEntry, krtOptions, "ServiceEntries"),
		MeshConfig:      meshConfig,

		// Gateway API resources
		GatewayClasses:     gatewayClasses,
		Gateways:           gateways,
		HTTPRoutes:         krt.WrapClient(kclient.NewFilteredDelayed[*gwv1.HTTPRoute](client, wellknown.HTTPRouteGVR, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/HTTPRoutes")...),
		GRPCRoutes:         krt.WrapClient(kclient.NewFilteredDelayed[*gwv1.GRPCRoute](client, wellknown.GRPCRouteGVR, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/GRPCRoutes")...),
		TLSRoutes:          krt.WrapClient(kclient.NewDelayedInformer[*gwv1.TLSRoute](client, gvr.TLSRoute, kubetypes.StandardInformer, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/TLSRoutes")...),
		BackendTLSPolicies: krt.WrapClient(kclient.NewDelayedInformer[*gwv1.BackendTLSPolicy](client, gvr.BackendTLSPolicy, kubetypes.StandardInformer, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/BackendTLSPolicies")...),
		ListenerSets:       listenerSets,
		XBackends:          xBackends,

		TCPRoutes:       krt.WrapClient(kclient.NewDelayedInformer[*gwv1.TCPRoute](client, wellknown.TCPRouteGVR, kubetypes.StandardInformer, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/TCPRoutes")...),
		UDPRoutes:       krt.WrapClient(kclient.NewDelayedInformer[*gwv1.UDPRoute](client, wellknown.UDPRouteGVR, kubetypes.StandardInformer, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/UDPRoutes")...),
		ReferenceGrants: krt.WrapClient(kclient.NewFilteredDelayed[*gwv1b1.ReferenceGrant](client, wellknown.ReferenceGrantGVR, kubetypes.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/ReferenceGrants")...),
		// BackendTrafficPolicy?

		// inference extensions need to be enabled so control plane has permissions to watch resource. Disable by default
		InferencePools: krt.NewDisabledCollection[*inf.InferencePool](krtOptions.ToOptions("disable/inferencepools")...),

		// agentgateway-specific CRDs
		AgentgatewayPolicies: krt.NewFilteredInformer[*agentgateway.AgentgatewayPolicy](client, filter, krtOptions.ToOptions("informer/AgentgatewayPolicies")...),
		Backends:             krt.NewFilteredInformer[*agentgateway.AgentgatewayBackend](client, filter, krtOptions.ToOptions("informer/AgentgatewayBackends")...),
		Models:               krt.NewFilteredInformer[*agentgateway.AgentgatewayModel](client, filter, krtOptions.ToOptions("informer/AgentgatewayModels")...),
	}

	if settings.EnableInferExt {
		// inference extensions cluster watch permissions are controlled by enabling EnableInferExt
		inferencePoolGVR := wellknown.InferencePoolGVK.GroupVersion().WithResource("inferencepools")
		agwCollections.InferencePools = krt.WrapClient(kclient.NewDelayedInformer[*inf.InferencePool](client, inferencePoolGVR, kubetypes.StandardInformer, kclient.Filter{ObjectFilter: client.ObjectFilter()}), krtOptions.ToOptions("informer/InferencePools")...)
	}
	agwCollections.SetupIndexes()

	return agwCollections, nil
}

func newDelayedCollectionIfVersionServed[T controllers.ComparableObject](
	client apiclient.Client,
	target schema.GroupVersionResource,
	krtOptions krtutil.KrtOptions,
	name string,
) krt.Collection[T] {
	if servesOnlyOtherVersion(client, target) {
		return krt.NewDisabledCollection[T](krtOptions.ToOptions("disable/" + name)...)
	}
	return krt.WrapClient(
		kclient.NewDelayedInformer[T](client, target, kubetypes.StandardInformer, kclient.Filter{ObjectFilter: client.ObjectFilter()}),
		krtOptions.ToOptions("informer/"+name)...,
	)
}

// servesOnlyOtherVersion reports whether discovery exposes target.Resource under a
// different version of target.Group without serving target.Version (for example,
// clusters running older Istio CRDs that serve v1alpha3/v1beta1 without v1).
// Istio's delayed-informer CRD watcher keys only on CRD name, so starting a v1
// informer on such a cluster enters a 404 watch loop. When the group/resource is
// absent entirely, we still register the delayed informer so installing the v1 CRD
// later activates the watch dynamically.
func servesOnlyOtherVersion(client istiokube.Client, target schema.GroupVersionResource) bool {
	servesTarget, err := apiclient.ServesResource(client, target)
	if err != nil {
		logger.Warn("failed to discover API resource, keeping delayed watch",
			"group_version", target.GroupVersion().String(), "resource", target.Resource, "err", err)
		return false
	}
	if servesTarget {
		return false
	}
	groups, err := client.Kube().Discovery().ServerGroups()
	if err != nil {
		logger.Warn("failed to discover API groups, keeping delayed watch",
			"group", target.Group, "resource", target.Resource, "err", err)
		return false
	}
	for _, g := range groups.Groups {
		if g.Name != target.Group {
			continue
		}
		for _, v := range g.Versions {
			if v.Version == target.Version {
				continue
			}
			alt := schema.GroupVersionResource{Group: target.Group, Version: v.Version, Resource: target.Resource}
			servesAlt, err := apiclient.ServesResource(client, alt)
			if err != nil {
				logger.Warn("failed to discover API resource, keeping delayed watch",
					"group_version", alt.GroupVersion().String(), "resource", alt.Resource, "err", err)
				return false
			}
			if servesAlt {
				logger.Warn("cluster serves resource without required API version, disabling watch",
					"group_version", target.GroupVersion().String(), "found_version", v.Version, "resource", target.Resource)
				return true
			}
		}
	}
	return false
}

func (c *AgwCollections) SetupIndexes() {
	c.SecretsByNamespace = krt.NewNamespaceIndex(c.Secrets)
	c.ConfigMapsByNamespace = krt.NewNamespaceIndex(c.ConfigMaps)
	c.ServicesByNamespace = krt.NewNamespaceIndex(c.Services)
	c.GatewaysByNamespace = krt.NewNamespaceIndex(c.Gateways)
	c.HTTPRoutesByNamespace = krt.NewNamespaceIndex(c.HTTPRoutes)
	c.GRPCRoutesByNamespace = krt.NewNamespaceIndex(c.GRPCRoutes)
	c.ListenerSetsByNamespace = krt.NewNamespaceIndex(c.ListenerSets)
	if c.XBackends != nil {
		c.XBackendsByNamespace = krt.NewNamespaceIndex(c.XBackends)
	}
	c.BackendsByNamespace = krt.NewNamespaceIndex(c.Backends)
	c.ModelsByNamespace = krt.NewNamespaceIndex(c.Models)
	c.InferencePoolsByNamespace = krt.NewNamespaceIndex(c.InferencePools)
}

func (c *AgwCollections) HasSynced() bool {
	return c.GatewaysForDeployer.HasSynced()
}

// ModelKinds returns the route kinds a listener may opt into for models.
// AgentgatewayModel is always first.
func (c *AgwCollections) ModelKinds() []schema.GroupVersionKind {
	kinds := []schema.GroupVersionKind{wellknown.AgentgatewayModelGVK}
	for _, source := range c.ModelSources {
		kinds = append(kinds, source.GVK)
	}
	slices.SortBy(kinds[1:], schema.GroupVersionKind.String)
	return kinds
}
