package krtxds_test

import (
	"context"
	"net"
	"testing"

	"github.com/agentgateway/krt"
	"github.com/agentgateway/krt/kube"
	core "github.com/envoyproxy/go-control-plane/envoy/config/core/v3"
	discovery "github.com/envoyproxy/go-control-plane/envoy/service/discovery/v3"
	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/test/bufconn"
	"google.golang.org/protobuf/types/known/structpb"
	"istio.io/istio/pilot/pkg/model"
	istioxds "istio.io/istio/pilot/pkg/xds"
	"istio.io/istio/pkg/test"
	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/workloadapi"
	"k8s.io/apimachinery/pkg/types"

	"github.com/agentgateway/agentgateway/api"
	agwir "github.com/agentgateway/agentgateway/controller/pkg/agentgateway/ir"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
	"github.com/agentgateway/agentgateway/controller/pkg/syncer"
	"github.com/agentgateway/agentgateway/controller/pkg/syncer/krtxds"
)

type Fake struct {
	Server      *krtxds.DiscoveryServer
	Addresses   krt.StaticCollection[syncer.Address]
	Resources   krt.StaticCollection[agwir.AgwResource]
	BufListener *bufconn.Listener
	t           *testing.T
}

func NewFakeDiscoveryServer(t *testing.T, initialAddress ...syncer.Address) Fake {
	return NewFakeDiscoveryServerWith(t, initialAddress, nil)
}
func NewFakeDiscoveryServerWith(t *testing.T, initialAddress []syncer.Address, initialResource []agwir.AgwResource) Fake {
	stop := test.NewStop(t)
	opts := krtutil.NewKrtOptions(stop, new(krt.DebugHandler))
	xdsAddress := krt.NewMutableCollection[syncer.Address](nil, initialAddress, opts.ToOptions("address")...)
	xdsResource := krt.NewMutableCollection[agwir.AgwResource](nil, initialResource, opts.ToOptions("resource")...)
	agwResourcesByGateway := func(resource agwir.AgwResource) types.NamespacedName {
		return resource.Gateway
	}
	reg := []krtxds.Registration{
		krtxds.Collection[syncer.Address, *workloadapi.Address](xdsAddress.AsCollection(), opts),
		krtxds.PerGatewayCollection[agwir.AgwResource, *api.Resource](xdsResource.AsCollection(), agwResourcesByGateway, opts),
	}
	// we won't need a mock nack event publisher for this testing, so we pass nil
	s := krtxds.NewDiscoveryServer(opts.Debugger, nil, reg...)
	s.Start(stop)
	xdsAddress.WaitUntilSynced(stop)
	xdsResource.WaitUntilSynced(stop)
	kube.WaitForCacheSync("test", stop, s.IsServerReady)
	// Wait for the initial data's debounce to complete before connecting.
	// If we connect before it fires, the client will receive both the request
	// response AND the debounce push, causing spurious test failures.
	s.EnsureSynced()

	buffer := 1024 * 1024
	listener := bufconn.Listen(buffer)

	grpcServer := grpc.NewServer()
	discovery.RegisterAggregatedDiscoveryServiceServer(grpcServer, s)
	go func() {
		if err := grpcServer.Serve(listener); err != nil && !(err == grpc.ErrServerStopped || err.Error() == "closed") {
			t.Error(err)
		}
	}()
	t.Cleanup(func() {
		s.Shutdown()
		grpcServer.Stop()
		_ = listener.Close()
	})

	return Fake{
		Server:      s,
		t:           t,
		BufListener: listener,
		Addresses:   xdsAddress,
		Resources:   xdsResource,
	}
}

// EnsureSynced waits until all pending debounce events have been processed.
// This should be called before connecting clients to avoid spurious pushes from
// initial data that was added when creating the fake server.
func (f Fake) EnsureSynced() {
	f.Server.EnsureSynced()
}

// ConnectDeltaADS starts a Delta ADS connection to the server. It will automatically be cleaned up when the test ends
func (f Fake) ConnectDeltaADS() *istioxds.DeltaAdsTest {
	//nolint:staticcheck // for testing
	conn, err := grpc.Dial("buffcon",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		//nolint:staticcheck // for testing
		grpc.WithBlock(),
		grpc.WithContextDialer(func(context.Context, string) (net.Conn, error) {
			return f.BufListener.Dial()
		}))
	if err != nil {
		f.t.Fatalf("failed to connect: %v", err)
	}
	return istioxds.NewDeltaAdsTest(f.t, conn)
}

var (
	testWorkload1 = syncer.Address{
		Workload: new(syncer.PrecomputeWorkload(model.WorkloadInfo{Workload: &workloadapi.Workload{Uid: "wl1"}})),
	}
)

func TestEmptyXDS(t *testing.T) {
	s := NewFakeDiscoveryServer(t)
	ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeAddressUrl)
	ads.Request(nil)
	ads.ExpectEmptyResponse()
}

func TestXDS(t *testing.T) {
	s := NewFakeDiscoveryServer(t, testWorkload1)
	ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeAddressUrl)
	ads.RequestResponseAck(nil)
}

func TestXDSUpdate(t *testing.T) {
	s := NewFakeDiscoveryServer(t, testWorkload1)
	ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeAddressUrl)
	ads.RequestResponseAck(nil)

	wl1Updated := syncer.Address{
		Workload: new(syncer.PrecomputeWorkload(model.WorkloadInfo{Workload: &workloadapi.Workload{Uid: "wl1", ClusterId: "cluster1"}})),
	}
	s.Addresses.UpdateObject(wl1Updated)
	resp := ads.ExpectResponse()
	assert.Equal(t, len(resp.Resources), 1)
	assert.Equal(t, len(resp.RemovedResources), 0)
	ads.ExpectNoResponse()

	s.Addresses.DeleteObject("wl1")
	resp = ads.ExpectResponse()
	assert.Equal(t, len(resp.Resources), 0)
	assert.Equal(t, len(resp.RemovedResources), 1)
}

func TestXDSPerGateway(t *testing.T) {
	gwA := types.NamespacedName{Namespace: "default", Name: "gw-a"}
	gwB := types.NamespacedName{Namespace: "default", Name: "gw-b"}
	bind := func(gw types.NamespacedName, port uint32) agwir.AgwResource {
		return agwir.AgwResource{
			Gateway:  gw,
			Resource: &api.Resource{Kind: &api.Resource_Bind{Bind: &api.Bind{Key: "shared", Port: port}}},
		}
	}
	connect := func(s Fake, gw types.NamespacedName) *istioxds.DeltaAdsTest {
		role := gw.Namespace + krtxds.KeyDelimiter + gw.Name
		metadata, err := structpb.NewStruct(map[string]any{krtxds.RoleKey: role})
		assert.NoError(t, err)
		ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeResourceUrl)
		resp := ads.RequestResponseAck(&discovery.DeltaDiscoveryRequest{
			Node: &core.Node{Id: role, Metadata: metadata},
		})
		assert.Equal(t, len(resp.Resources), 1)
		assert.Equal(t, resp.Resources[0].Name, "bind/shared")
		return ads
	}

	// Both gateways have a resource of the same name.
	s := NewFakeDiscoveryServerWith(t, nil, []agwir.AgwResource{bind(gwA, 80), bind(gwB, 80)})
	a := connect(s, gwA)
	b := connect(s, gwB)

	s.Resources.UpdateObject(bind(gwA, 81))
	resp := a.ExpectResponse()
	assert.Equal(t, len(resp.Resources), 1)
	assert.Equal(t, len(resp.RemovedResources), 0)

	s.Resources.DeleteObject("default/gw-a/bind/shared")
	resp = a.ExpectResponse()
	assert.Equal(t, len(resp.Resources), 0)
	assert.Equal(t, resp.RemovedResources, []string{"bind/shared"})

	// Changes for another gateway are not pushed.
	b.ExpectNoResponse()
}

func TestXDSDisconnect(t *testing.T) {
	t.Run("addresses", func(t *testing.T) {
		stable := syncer.Address{
			Workload: new(syncer.PrecomputeWorkload(model.WorkloadInfo{Workload: &workloadapi.Workload{Uid: "stable"}})),
		}
		s := NewFakeDiscoveryServer(t, testWorkload1, stable)
		ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeAddressUrl)
		initial := ads.RequestResponseAck(nil)
		initialVersions := make(map[string]string, len(initial.Resources))
		for _, resource := range initial.Resources {
			assert.Equal(t, resource.Version != "", true)
			initialVersions[resource.Name] = resource.Version
		}
		ads.Cleanup()

		wl2 := syncer.Address{
			Workload: new(syncer.PrecomputeWorkload(model.WorkloadInfo{Workload: &workloadapi.Workload{Uid: "wl2", ClusterId: "cluster1"}})),
		}
		s.Addresses.DeleteObject("wl1")
		s.Addresses.UpdateObject(wl2)

		assert.EventuallyEqual(t, func() bool {
			col := s.Server.Collections[krtxds.TargetTypeAddressUrl].(krtxds.CollectionGenerator).Col
			return col.GetKey("wl2") != nil && col.GetKey("wl1") == nil
		}, true)
		ads = s.ConnectDeltaADS().WithType(krtxds.TargetTypeAddressUrl)
		ads.Request(&discovery.DeltaDiscoveryRequest{
			ResourceNamesSubscribe:   []string{"*"},
			ResourceNamesUnsubscribe: []string{"*"},
			InitialResourceVersions:  initialVersions,
		})
		resp := ads.ExpectResponse()
		// We should see wl1 deleted and wl2 added, while stable is not resent.
		assert.Equal(t, len(resp.Resources), 1)
		assert.Equal(t, resp.Resources[0].Name, "wl2")
		assert.Equal(t, len(resp.RemovedResources), 1)
		assert.Equal(t, resp.RemovedResources[0], "wl1")
	})
	t.Run("resource", func(t *testing.T) {
		bind1 := agwir.AgwResource{
			Resource: &api.Resource{
				Kind: &api.Resource_Bind{Bind: &api.Bind{Key: "bind1"}},
			},
		}
		s := NewFakeDiscoveryServerWith(t, nil, []agwir.AgwResource{bind1})
		ads := s.ConnectDeltaADS().WithType(krtxds.TargetTypeResourceUrl)
		ads.RequestResponseAck(nil)
		ads.Cleanup()

		bind2 := agwir.AgwResource{
			Resource: &api.Resource{
				Kind: &api.Resource_Bind{Bind: &api.Bind{Key: "bind2"}},
			},
		}
		s.Resources.DeleteObject("bind/bind1")
		s.Resources.UpdateObject(bind2)

		assert.EventuallyEqual(t, func() bool {
			col := s.Server.Collections[krtxds.TargetTypeResourceUrl].(krtxds.CollectionGenerator).Col
			return col.GetKey("//bind/bind2") != nil && col.GetKey("//bind/bind1") == nil
		}, true)
		ads = s.ConnectDeltaADS().WithType(krtxds.TargetTypeResourceUrl)
		ads.Request(&discovery.DeltaDiscoveryRequest{
			ResourceNamesSubscribe:   []string{"*"},
			ResourceNamesUnsubscribe: []string{"*"},
			InitialResourceVersions: map[string]string{
				"bind1": "",
			},
		})
		resp := ads.ExpectResponse()
		// We should see wl1 deleted, wl2 added
		assert.Equal(t, len(resp.Resources), 1)
		assert.Equal(t, len(resp.RemovedResources), 1)
	})
}
