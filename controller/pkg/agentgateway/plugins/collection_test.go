package plugins

import (
	"errors"
	"testing"

	"github.com/stretchr/testify/require"
	networkingclient "istio.io/client-go/pkg/apis/networking/v1"
	"istio.io/istio/pkg/config/schema/gvr"
	istiokube "istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/test"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	fakediscovery "k8s.io/client-go/discovery/fake"
	k8stesting "k8s.io/client-go/testing"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient/fake"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
)

func TestServesOnlyOtherVersion(t *testing.T) {
	tests := []struct {
		name      string
		resources []*metav1.APIResourceList
		want      bool
	}{
		{
			name:      "no istio group served keeps delayed informer",
			resources: nil,
			want:      false,
		},
		{
			name: "v1 served enables informer",
			resources: []*metav1.APIResourceList{
				{
					GroupVersion: "networking.istio.io/v1",
					APIResources: []metav1.APIResource{{Name: "serviceentries"}},
				},
			},
			want: false,
		},
		{
			name: "v1 and v1beta1 served enables informer",
			resources: []*metav1.APIResourceList{
				{
					GroupVersion: "networking.istio.io/v1beta1",
					APIResources: []metav1.APIResource{{Name: "serviceentries"}},
				},
				{
					GroupVersion: "networking.istio.io/v1",
					APIResources: []metav1.APIResource{{Name: "serviceentries"}},
				},
			},
			want: false,
		},
		{
			name: "only v1beta1 and v1alpha3 served disables v1 informer",
			resources: []*metav1.APIResourceList{
				{
					GroupVersion: "networking.istio.io/v1alpha3",
					APIResources: []metav1.APIResource{{Name: "serviceentries"}},
				},
				{
					GroupVersion: "networking.istio.io/v1beta1",
					APIResources: []metav1.APIResource{{Name: "serviceentries"}},
				},
			},
			want: true,
		},
		{
			name: "older version serves different resource only keeps delayed informer",
			resources: []*metav1.APIResourceList{
				{
					GroupVersion: "networking.istio.io/v1beta1",
					APIResources: []metav1.APIResource{{Name: "virtualservices"}},
				},
			},
			want: false,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			client := istiokube.NewFakeClient()
			client.RunAndWait(test.NewStop(t))
			disc := client.Kube().Discovery().(*fakediscovery.FakeDiscovery)
			disc.Resources = tc.resources

			require.Equal(t, tc.want, servesOnlyOtherVersion(client, gvr.ServiceEntry))
		})
	}
}

func TestNewDelayedCollectionIfVersionServed_DisablesWhenOnlyOlderVersionServed(t *testing.T) {
	client := fake.NewClient(t)
	stop := test.NewStop(t)
	client.RunAndWait(stop)
	disc := client.Kube().Discovery().(*fakediscovery.FakeDiscovery)
	disc.Resources = []*metav1.APIResourceList{
		{
			GroupVersion: "networking.istio.io/v1beta1",
			APIResources: []metav1.APIResource{{Name: "serviceentries"}},
		},
	}

	col := newDelayedCollectionIfVersionServed[*networkingclient.ServiceEntry](
		client,
		gvr.ServiceEntry,
		krtutil.NewKrtOptions(stop, nil),
		"ServiceEntries",
	)
	require.True(t, col.HasSynced())
	require.Empty(t, col.List())
}

func TestServesOnlyOtherVersion_DiscoveryErrorKeepsDelayedInformer(t *testing.T) {
	client := istiokube.NewFakeClient()
	client.RunAndWait(test.NewStop(t))
	disc := client.Kube().Discovery().(*fakediscovery.FakeDiscovery)
	disc.PrependReactor("get", "group", func(action k8stesting.Action) (bool, runtime.Object, error) {
		return true, nil, errors.New("temporary apiserver timeout")
	})

	require.False(t, servesOnlyOtherVersion(client, gvr.ServiceEntry))
}
