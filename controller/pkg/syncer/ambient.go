package syncer

import (
	"context"

	"github.com/agentgateway/krt"
	istiokrt "istio.io/istio/pkg/kube/krt"
)

// Istio's ambient builder requires its own concrete collection types.
// Forward changes in both directions and wait for the initial events to be applied.
func toIstio[T any](source krt.Collection[T], opts istiokrt.OptionsBuilder) istiokrt.Collection[T] {
	synced := make(mirrorSync)
	dst := istiokrt.NewMutableCollection[T](synced, nil, opts.With()...)
	reg := source.Register(func(_ context.Context, e krt.Event[T]) {
		if e.New == nil {
			dst.DeleteObject(krt.GetKey(*e.Old))
		} else {
			dst.UpdateObject(*e.New)
		}
	})
	go synced.track(reg, opts.Stop())
	return dst.AsCollection()
}

func fromIstio[T any](source istiokrt.Collection[T], stop <-chan struct{}) krt.Collection[T] {
	synced := make(mirrorSync)
	dst := krt.NewMutableCollection[T](synced, nil, krt.WithStop(stop))
	reg := source.Register(func(e istiokrt.Event[T]) {
		if e.New == nil {
			dst.DeleteObject(istiokrt.GetKey(*e.Old))
		} else {
			dst.UpdateObject(*e.New)
		}
	})
	go synced.track(reg, stop)
	return dst.AsCollection()
}

type mirrorSync chan struct{}

func (s mirrorSync) track(reg krt.HandlerRegistration, stop <-chan struct{}) {
	if reg.WaitUntilSynced(stop) {
		close(s)
	}
}

func (s mirrorSync) HasSynced() bool {
	select {
	case <-s:
		return true
	default:
		return false
	}
}

func (s mirrorSync) WaitUntilSynced(stop <-chan struct{}) bool {
	select {
	case <-s:
		return true
	case <-stop:
		return false
	}
}
