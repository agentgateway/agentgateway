package plugins

import (
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/kube/krt"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/kubernetes/fake"

	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
)

func TestResourceCollection(t *testing.T) {
	for _, tc := range []struct {
		name       string
		namespaces []string
		want       []string
	}{
		{"scoped", []string{"a", "b", "a"}, []string{"a", "b"}},
		{"default", nil, []string{""}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			cm := func(ns string) *corev1.ConfigMap {
				return &corev1.ConfigMap{ObjectMeta: metav1.ObjectMeta{Name: "config", Namespace: ns}}
			}
			c := kube.NewFakeClient(cm("a"), cm("b"), cm("other"))
			stop := t.Context().Done()
			col := resourceCollection[*corev1.ConfigMap](c, tc.namespaces, "", "configmaps", krtutil.NewKrtOptions(stop, nil))
			idx := krt.NewNamespaceIndex(col)
			require.True(t, c.RunAndWait(stop))
			require.Eventually(t, col.HasSynced, time.Second, time.Millisecond)
			for _, verb := range []string{"list", "watch"} {
				var actual []string
				for _, a := range c.Kube().(*fake.Clientset).Actions() {
					if a.Matches(verb, "configmaps") {
						actual = append(actual, a.GetNamespace())
					}
				}
				require.ElementsMatch(t, tc.want, actual)
			}
			require.Len(t, idx.Lookup("b"), 1)
			require.Equal(t, len(tc.namespaces) == 0, col.GetKey("other/config") != nil)
			require.NoError(t, c.Kube().CoreV1().ConfigMaps("a").Delete(t.Context(), "config", metav1.DeleteOptions{}))
			require.Eventually(t, func() bool { return len(idx.Lookup("a")) == 0 }, time.Second, time.Millisecond)
			require.NotNil(t, col.GetKey("b/config"))
		})
	}
}
