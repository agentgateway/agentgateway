package krtutil

import (
	"github.com/agentgateway/krt"
	krtclient "github.com/agentgateway/krt/kclient"
	"istio.io/istio/pkg/kube/controllers"
	"istio.io/istio/pkg/kube/kclient"
)

// Istio and KRT use distinct return types for Informer.Index.
type informer[T controllers.ComparableObject] struct {
	kclient.Informer[T]
}

func (i informer[T]) Index(name string, extract func(T) []string) krtclient.RawIndexer {
	return i.Informer.Index(name, extract)
}

func WrapClient[T controllers.ComparableObject](c kclient.Informer[T], opts ...krt.CollectionOption) krt.Collection[T] {
	return krt.WrapClient(informer[T]{c}, opts...)
}
