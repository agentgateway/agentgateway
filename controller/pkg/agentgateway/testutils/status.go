package testutils

import (
	gocmp "cmp"
	"context"
	"encoding/json"
	"sync"

	"istio.io/istio/pilot/pkg/config/kube/crd"
	"istio.io/istio/pkg/config/schema/gvk"

	"github.com/agentgateway/agentgateway/controller/pkg/slices"
	"github.com/agentgateway/agentgateway/controller/pkg/syncer/status"
)

var _ status.WorkerQueue = &TestStatusQueue{}

type TestStatusQueue struct {
	mu           sync.Mutex
	state        map[status.Resource]any
	includeKinds []string
}

func (t *TestStatusQueue) Push(target status.Resource, data any) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.state[target] = data
}

func (t *TestStatusQueue) Run(ctx context.Context) {
}

func (t *TestStatusQueue) dump() []crd.IstioKind {
	t.mu.Lock()
	defer t.mu.Unlock()
	objs := []crd.IstioKind{}
	for k, v := range t.state {
		statusj, _ := json.Marshal(v)
		if len(t.includeKinds) > 0 && !slices.Contains(t.includeKinds, k.Kind) {
			continue
		}
		obj := crd.IstioKind{
			Kind:       k.Kind,
			APIVersion: k.GroupVersion().String(),
			Name:       k.Name,
			Namespace:  k.Namespace,
			Spec:       nil,
			Status:     new(json.RawMessage(statusj)),
		}
		objs = append(objs, obj)
	}
	slices.SortFunc(objs, func(a, b crd.IstioKind) int {
		ord := []string{gvk.GatewayClass.Kind, gvk.Gateway.Kind, gvk.HTTPRoute.Kind, gvk.GRPCRoute.Kind, gvk.TLSRoute.Kind, gvk.TCPRoute.Kind, gvk.UDPRoute.Kind}
		if r := gocmp.Compare(slices.Index(ord, a.Kind), slices.Index(ord, b.Kind)); r != 0 {
			return r
		}
		if r := a.CreationTimestamp.Time.Compare(b.CreationTimestamp.Time); r != 0 {
			return r
		}
		if r := gocmp.Compare(a.Namespace, b.Namespace); r != 0 {
			return r
		}
		if r := gocmp.Compare(a.Name, b.Name); r != 0 {
			return r
		}
		return gocmp.Compare(a.Kind, b.Kind)
	})
	return objs
}

// Dump returns all objects that had status written
func (t *TestStatusQueue) Dump() []any {
	return slices.Map(t.dump(), func(e crd.IstioKind) any {
		return e
	})
}
