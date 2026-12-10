package collections

import (
	"cmp"
	"fmt"
	"maps"

	"istio.io/istio/pilot/pkg/serviceregistry/ambient"
	"istio.io/istio/pkg/kube/krt"
	"istio.io/istio/pkg/ptr"
	"istio.io/istio/pkg/slices"
	"istio.io/istio/pkg/util/sets"
	"istio.io/istio/pkg/util/smallset"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/annotations"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

type TargetRefIndexKey struct {
	Group       string
	Kind        string
	Name        string
	Namespace   string
	SectionName string
}

func (k TargetRefIndexKey) String() string {
	return fmt.Sprintf("%s/%s/%s/%s/%s", k.Group, k.Kind, k.Name, k.Namespace, k.SectionName)
}

func GatewaysForDeployerTransformationFunc(
	gatewayClasses krt.Collection[*gwv1.GatewayClass],
	listenerSets krt.Collection[*gwv1.ListenerSet],
	byParentRefIndex krt.Index[TargetRefIndexKey, *gwv1.ListenerSet],
	meshConfig krt.Singleton[ambient.MeshConfig],
	controllerName string,
) func(kctx krt.HandlerContext, gw *gwv1.Gateway) *GatewayForDeployer {
	return func(kctx krt.HandlerContext, gw *gwv1.Gateway) *GatewayForDeployer {
		// only care about gateways use a class controlled by us (envoy or agentgateway)
		gwClass := ptr.Flatten(krt.FetchOne(kctx, gatewayClasses, krt.FilterKey(string(gw.Spec.GatewayClassName))))
		if gwClass == nil || controllerName != string(gwClass.Spec.ControllerName) {
			return nil
		}
		ports := sets.New[int32]()
		udpPorts := sets.New[int32]()
		for _, l := range gw.Spec.Listeners {
			if l.Protocol == gwv1.UDPProtocolType {
				udpPorts.Insert(l.Port)
			} else {
				ports.Insert(l.Port)
			}
		}

		// Track spec and internal-port changes through generation and the annotation.
		lsets := krt.PartialFetch(kctx, listenerSets, func(ls *gwv1.ListenerSet) *gwv1.ListenerSet {
			return ls
		}, func(a, b *gwv1.ListenerSet) bool {
			return a.Name == b.Name && a.Namespace == b.Namespace && a.UID == b.UID &&
				a.Generation == b.Generation && a.CreationTimestamp.Equal(&b.CreationTimestamp) &&
				a.Annotations[annotations.InternalPorts] == b.Annotations[annotations.InternalPorts]
		}, krt.FilterIndex(byParentRefIndex, TargetRefIndexKey{
			Group:     wellknown.GatewayGroup,
			Kind:      wellknown.GatewayKind,
			Name:      gw.GetName(),
			Namespace: gw.GetNamespace(),
		}))

		for _, ls := range lsets {
			for _, l := range ls.Spec.Listeners {
				port, portErr := kubeutils.DetectListenerPortNumber(l.Protocol, l.Port)
				// Don't need to log an error for the deployer as it will be reflected in the listener status during reconciliation
				if portErr != nil {
					continue
				}
				if l.Protocol == gwv1.UDPProtocolType {
					udpPorts.Insert(port)
				} else {
					ports.Insert(port)
				}
			}
		}

		td := ptr.OrEmpty(slices.First(krt.PartialFetchComparable(kctx, meshConfig.AsCollection(), func(mc ambient.MeshConfig) string {
			return mc.TrustDomain
		})))
		pm := ptr.OrEmpty(slices.First(krt.PartialFetch(kctx, meshConfig.AsCollection(), func(mc ambient.MeshConfig) map[string]string {
			return mc.GetDefaultConfig().GetProxyMetadata()
		}, maps.Equal)))

		ir := &GatewayForDeployer{
			Group:             gwv1.GroupVersion.Group,
			Kind:              wellknown.GatewayKind,
			Namespace:         gw.Namespace,
			Name:              gw.Name,
			ControllerName:    string(gwClass.Spec.ControllerName),
			Ports:             smallset.New(ports.UnsortedList()...),
			UDPPorts:          smallset.New(udpPorts.UnsortedList()...),
			InternalPorts:     ComputeInternalPorts(gw, lsets),
			MeshTrustDomain:   td,
			MeshProxyMetadata: pm,
		}
		return ir
	}
}

// ComputeInternalPorts returns the ports whose winning listener selects an internal
// bind. Gateway listeners have precedence over ListenerSets. ListenerSets are ordered
// oldest first, then by namespace/name, matching listener conflict validation.
// A lower-precedence listener with a different mode is rejected by translation and
// cannot change Service/container exposure here.
func ComputeInternalPorts(gw *gwv1.Gateway, lsets []*gwv1.ListenerSet) smallset.Set[int32] {
	if gw.GetAnnotations()[annotations.InternalPorts] == "" {
		// Fastpath: no internal ports. Avoids expensive sort of the LS collection
		hasInternalPorts := false
		for _, ls := range lsets {
			if ls.GetAnnotations()[annotations.InternalPorts] != "" {
				hasInternalPorts = true
				break
			}
		}
		if !hasInternalPorts {
			return smallset.New[int32]()
		}
	}
	portModes := map[int32]bool{}

	gwInternal, _ := annotations.ParseInternalPorts(
		gw.GetAnnotations()[annotations.InternalPorts],
		func(p int32) bool {
			for _, l := range gw.Spec.Listeners {
				if l.Port == p {
					return true
				}
			}
			return false
		},
	)
	// Internal binds only serve in-process stream re-entry, so UDP listeners are never internal.
	for _, l := range gw.Spec.Listeners {
		if l.Protocol != gwv1.UDPProtocolType {
			portModes[l.Port] = gwInternal.Has(l.Port)
		}
	}

	slices.SortFunc(lsets, func(a, b *gwv1.ListenerSet) int {
		if r := a.CreationTimestamp.Compare(b.CreationTimestamp.Time); r != 0 {
			return r
		}
		if r := cmp.Compare(a.Namespace, b.Namespace); r != 0 {
			return r
		}
		return cmp.Compare(a.Name, b.Name)
	})
	for _, ls := range lsets {
		lsInternal, _ := annotations.ParseInternalPorts(
			ls.GetAnnotations()[annotations.InternalPorts],
			func(p int32) bool {
				for _, l := range ls.Spec.Listeners {
					if port, err := kubeutils.DetectListenerPortNumber(l.Protocol, l.Port); err == nil && port == p {
						return true
					}
				}
				return false
			},
		)
		for _, l := range ls.Spec.Listeners {
			port, err := kubeutils.DetectListenerPortNumber(l.Protocol, l.Port)
			if err != nil || l.Protocol == gwv1.UDPProtocolType {
				continue
			}
			if _, winnerSelected := portModes[port]; !winnerSelected {
				portModes[port] = lsInternal.Has(port)
			}
		}
	}

	internal := sets.New[int32]()
	for port, mode := range portModes {
		if mode {
			internal.Insert(port)
		}
	}
	return smallset.New(internal.UnsortedList()...)
}

type GatewayForDeployer struct {
	ObjectSource
	// Controller name for the gateway
	ControllerName string
	// Ports with a TCP-based listener
	Ports smallset.Set[int32]
	// Ports with a UDP listener
	UDPPorts smallset.Set[int32]
	// InternalPorts are ports whose bind is internal (routing-only). They are excluded
	// from the generated Service and container ports. Derived from the winning listener's
	// agentgateway.dev/internal-ports annotation.
	InternalPorts smallset.Set[int32]
	// MeshTrustDomain changes should trigger reconciliation
	// this field isn't read outside of Equals for a trigger
	MeshTrustDomain string
	// MeshProxyMetadata changes should trigger reconciliation
	// this field isn't read outside of Equals for a trigger
	MeshProxyMetadata map[string]string
}

type ObjectSource struct {
	Group     string `json:"group,omitempty"`
	Kind      string `json:"kind,omitempty"`
	Namespace string `json:"namespace,omitempty"`
	Name      string `json:"name"`
}

// GetKind returns the kind of the route.
func (c ObjectSource) GetGroupKind() schema.GroupKind {
	return schema.GroupKind{
		Group: c.Group,
		Kind:  c.Kind,
	}
}

// GetName returns the name of the route.
func (c ObjectSource) GetName() string {
	return c.Name
}

// GetNamespace returns the namespace of the route.
func (c ObjectSource) GetNamespace() string {
	return c.Namespace
}

func (c ObjectSource) ResourceName() string {
	return fmt.Sprintf("%s/%s/%s/%s", c.Group, c.Kind, c.Namespace, c.Name)
}

func (c ObjectSource) String() string {
	return fmt.Sprintf("%s/%s/%s/%s", c.Group, c.Kind, c.Namespace, c.Name)
}

func (c ObjectSource) Equals(in ObjectSource) bool {
	return c.Namespace == in.Namespace && c.Name == in.Name && c.Group == in.Group && c.Kind == in.Kind
}

func (c ObjectSource) NamespacedName() types.NamespacedName {
	return types.NamespacedName{
		Namespace: c.Namespace,
		Name:      c.Name,
	}
}
func (c GatewayForDeployer) ResourceName() string {
	return c.ObjectSource.ResourceName()
}

func (c GatewayForDeployer) Equals(in GatewayForDeployer) bool {
	return c.ObjectSource.Equals(in.ObjectSource) &&
		c.ControllerName == in.ControllerName &&
		c.MeshTrustDomain == in.MeshTrustDomain &&
		maps.Equal(c.MeshProxyMetadata, in.MeshProxyMetadata) &&
		slices.Equal(c.Ports.List(), in.Ports.List()) &&
		slices.Equal(c.UDPPorts.List(), in.UDPPorts.List()) &&
		slices.Equal(c.InternalPorts.List(), in.InternalPorts.List())
}
