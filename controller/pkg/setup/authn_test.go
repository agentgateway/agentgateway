package setup

import (
	"testing"

	"github.com/agentgateway/krt/kube"
	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/security"
	authenticationv1 "k8s.io/api/authentication/v1"
	"k8s.io/apimachinery/pkg/runtime"
	clienttesting "k8s.io/client-go/testing"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
)

func TestKubeJWTAuthenticatorTokenReview(t *testing.T) {
	client := kube.NewFakeClient(apiclient.Registry)
	defer client.Shutdown()
	status := authenticationv1.TokenReviewStatus{
		Authenticated: true,
		User: authenticationv1.UserInfo{
			Username: "system:serviceaccount:default:gateway",
			Groups:   []string{"system:serviceaccounts"},
			Extra: map[string]authenticationv1.ExtraValue{
				"authentication.kubernetes.io/pod-name": {"gateway-1"},
				"authentication.kubernetes.io/pod-uid":  {"uid-1"},
			},
		},
	}
	client.Fake().PrependReactor("create", "tokenreviews", func(action clienttesting.Action) (bool, runtime.Object, error) {
		review := action.(clienttesting.CreateAction).GetObject().(*authenticationv1.TokenReview)
		require.Equal(t, authenticationv1.TokenReviewSpec{Token: "token", Audiences: []string{"agentgateway"}}, review.Spec)
		return true, &authenticationv1.TokenReview{Status: status}, nil
	})
	auth := NewKubeJWTAuthenticator(client)
	caller, err := auth.authenticate(t.Context(), "token")
	require.NoError(t, err)
	require.Equal(t, security.KubernetesInfo{
		PodNamespace: "default", PodServiceAccount: "gateway", PodName: "gateway-1", PodUID: "uid-1",
	}, caller.KubernetesInfo)

	status.Authenticated = false
	_, err = auth.authenticate(t.Context(), "token")
	require.ErrorContains(t, err, "not authenticated")

	status.Authenticated = true
	status.User.Username = "other:user:default:gateway"
	_, err = auth.authenticate(t.Context(), "token")
	require.ErrorContains(t, err, "invalid username")

	status.User.Groups = nil
	_, err = auth.authenticate(t.Context(), "token")
	require.ErrorContains(t, err, "not a service account")
}
