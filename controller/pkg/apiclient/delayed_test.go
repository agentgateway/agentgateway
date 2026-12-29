package apiclient_test

import (
	"context"
	"sync/atomic"
	"testing"
	"time"

	"github.com/agentgateway/krt/kclient"
	"github.com/agentgateway/krt/kclient/clienttest"
	"github.com/agentgateway/krt/kube"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/tools/cache"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	"sigs.k8s.io/gateway-api/pkg/consts"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestCRDFilter(t *testing.T) {
	t.Setenv("PILOT_IGNORE_RESOURCES", "*.gateway.networking.k8s.io, disabled.example.org")
	t.Setenv("PILOT_INCLUDE_RESOURCES", wellknown.UDPRouteCRDName)
	accept := apiclient.CRDFilter()
	for _, tt := range []struct {
		name, version string
		want          bool
	}{
		{"disabled.example.org", "", false},
		{"enabled.example.org", "", true},
		{wellknown.TCPRouteCRDName, "v1.6.0", false},
		{wellknown.UDPRouteCRDName, "", false},
		{wellknown.UDPRouteCRDName, "invalid", false},
		{wellknown.UDPRouteCRDName, "v1.5.0", false},
		{wellknown.UDPRouteCRDName, "v1.6.0-rc.1", true},
		{wellknown.UDPRouteCRDName, "v0.0.0-dev", true},
	} {
		crd := &metav1.PartialObjectMetadata{Name: tt.name, Annotations: map[string]string{consts.BundleVersionAnnotation: tt.version}}
		if got := accept(crd); got != tt.want {
			t.Errorf("CRD %s version %q accepted = %v, want %v", tt.name, tt.version, got, tt.want)
		}
	}
}

func TestDelayedInformerCRDUpgrade(t *testing.T) {
	t.Setenv("PILOT_IGNORE_RESOURCES", "")
	t.Setenv("PILOT_INCLUDE_RESOURCES", "")
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	cli := kube.NewFakeClient(apiclient.Registry, &gwv1.UDPRoute{Name: "route", Namespace: "test"})
	defer cli.Shutdown()
	defer cancel()
	cli.SetCrdWatcher(kclient.NewCrdWatcher(cli, apiclient.CRDFilter()))
	install := func(version string) {
		clienttest.MakeCRDWithAnnotations(t, cli, wellknown.UDPRouteGVR, map[string]string{consts.BundleVersionAnnotation: version})
	}
	install("v1.5.0")
	routes := kclient.NewFilteredDelayed[*gwv1.UDPRoute](cli, wellknown.UDPRouteGVR, kclient.Filter{})
	index := kclient.CreateStringIndex(routes, "ns", func(r *gwv1.UDPRoute) []string {
		return []string{r.Namespace}
	})
	var count atomic.Int64
	reg := routes.AddEventHandler(cache.ResourceEventHandlerFuncs{AddFunc: func(any) { count.Add(1) }})
	if !cli.RunAndWait(ctx.Done()) || !reg.HasSynced() || !routes.HasSynced() || routes.Get("route", "test") != nil {
		t.Fatal("old CRD should leave a synced, empty informer")
	}

	install("v1.6.0")
	if !kube.WaitForCacheSync("UDPRoute", ctx.Done(), func() bool {
		return count.Load() == 1 && routes.HasSynced() && reg.HasSynced() &&
			len(index.Lookup("test")) == 1 && routes.Get("route", "test") != nil
	}) {
		t.Fatal("expected initial objects, handlers and indexes to catch up after CRD upgrade")
	}
	routes.ShutdownHandler(reg)
}
