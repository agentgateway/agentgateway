package setup

import (
	"context"
	"fmt"
	"log/slog"
	"net/http"
	"slices"
	"strings"

	"github.com/agentgateway/krt/kube"
	"github.com/agentgateway/krt/kube/kubetypes"
	"istio.io/istio/pkg/security"
	authenticationv1 "k8s.io/api/authentication/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
)

const (
	KubeJWTAuthenticatorType = "KubeJWTAuthenticator"

	authorizationHeader = "authorization"

	bearerTokenPrefix = "Bearer "
)

var xdsTokenAudiences = []string{"agentgateway"}

// KubeJWTAuthenticator authenticates K8s JWTs.
type KubeJWTAuthenticator struct {
	reviews kubetypes.WriteAPI[*authenticationv1.TokenReview]
}

var _ security.Authenticator = &KubeJWTAuthenticator{}

// NewKubeJWTAuthenticator creates a new kubeJWTAuthenticator.
func NewKubeJWTAuthenticator(client kube.ClientGetter) *KubeJWTAuthenticator {
	return &KubeJWTAuthenticator{reviews: kube.GetWriteClient[*authenticationv1.TokenReview](client, "")}
}

func (a *KubeJWTAuthenticator) AuthenticatorType() string {
	return KubeJWTAuthenticatorType
}

// Authenticate authenticates the call using the K8s JWT from the request's context
func (a *KubeJWTAuthenticator) Authenticate(authRequest security.AuthContext) (*security.Caller, error) {
	if authRequest.GrpcContext != nil {
		return a.authenticateGrpc(authRequest.GrpcContext)
	}
	if authRequest.Request != nil {
		return a.authenticateHTTP(authRequest.Request)
	}
	return nil, nil
}

func (a *KubeJWTAuthenticator) authenticateHTTP(req *http.Request) (*security.Caller, error) {
	targetJWT, err := extractRequestToken(req)
	if err != nil {
		return nil, fmt.Errorf("target JWT extraction error: %v", err)
	}
	return a.authenticate(req.Context(), targetJWT)
}

func (a *KubeJWTAuthenticator) authenticateGrpc(ctx context.Context) (*security.Caller, error) {
	targetJWT, err := security.ExtractBearerToken(ctx)
	if err != nil {
		return nil, fmt.Errorf("target JWT extraction error: %v", err)
	}

	return a.authenticate(ctx, targetJWT)
}

func (a *KubeJWTAuthenticator) authenticate(ctx context.Context, targetJWT string) (*security.Caller, error) {
	review, err := a.reviews.Create(ctx, &authenticationv1.TokenReview{
		Spec: authenticationv1.TokenReviewSpec{Token: targetJWT, Audiences: xdsTokenAudiences},
	}, metav1.CreateOptions{})
	if err != nil {
		return nil, fmt.Errorf("failed to validate the JWT token: %w", err)
	}
	id, err := serviceAccountIdentity(review.Status)
	if err != nil {
		return nil, fmt.Errorf("failed to validate the JWT token: %w", err)
	}
	if id.PodServiceAccount == "" {
		return nil, fmt.Errorf("failed to parse the JWT; service account required")
	}
	if id.PodNamespace == "" {
		return nil, fmt.Errorf("failed to parse the JWT; namespace required")
	}
	return &security.Caller{
		AuthSource:     security.AuthSourceIDToken,
		KubernetesInfo: id,
		// We do not set any SPIFFE identities
		Identities: nil,
	}, nil
}

func serviceAccountIdentity(status authenticationv1.TokenReviewStatus) (security.KubernetesInfo, error) {
	if status.Error != "" {
		return security.KubernetesInfo{}, fmt.Errorf("the service account authentication returns an error: %s", status.Error)
	}
	if !status.Authenticated {
		return security.KubernetesInfo{}, fmt.Errorf("the token is not authenticated")
	}
	if !slices.Contains(status.User.Groups, "system:serviceaccounts") {
		return security.KubernetesInfo{}, fmt.Errorf("the token is not a service account")
	}
	// The service account username is system:serviceaccount:<namespace>:<name>.
	parts := strings.Split(status.User.Username, ":")
	if len(parts) != 4 || parts[0] != "system" || parts[1] != "serviceaccount" {
		return security.KubernetesInfo{}, fmt.Errorf("invalid username field in the token review result")
	}
	id := security.KubernetesInfo{PodNamespace: parts[2], PodServiceAccount: parts[3]}
	if names := status.User.Extra["authentication.kubernetes.io/pod-name"]; len(names) > 0 {
		id.PodName = names[0]
	}
	if uids := status.User.Extra["authentication.kubernetes.io/pod-uid"]; len(uids) > 0 {
		id.PodUID = uids[0]
	}
	return id, nil
}

func extractRequestToken(req *http.Request) (string, error) {
	value := req.Header.Get(authorizationHeader)
	if value == "" {
		return "", fmt.Errorf("no HTTP authorization header exists")
	}

	if after, ok := strings.CutPrefix(value, bearerTokenPrefix); ok {
		return after, nil
	}

	return "", fmt.Errorf("no bearer token exists in HTTP authorization header")
}

// authenticationManager orchestrates all authenticators to perform authentication.
type authenticationManager struct {
	Authenticators []security.Authenticator
	// authFailMsgs contains list of messages that authenticator wants to record - mainly used for logging.
	authFailMsgs []string
}

// Authenticate loops through all the configured Authenticators and returns if one of the authenticator succeeds.
func (am *authenticationManager) authenticate(ctx context.Context) *security.Caller {
	req := security.AuthContext{GrpcContext: ctx}
	for _, authn := range am.Authenticators {
		u, err := authn.Authenticate(req)
		if u != nil && err == nil { // we don't validate len(u.Identities) here like Istio does since this isn't relevant
			slog.Debug("authentication succeeded", "auth_source", u.AuthSource)
			return u
		}
		am.authFailMsgs = append(am.authFailMsgs, fmt.Sprintf("Authenticator %s: %v", authn.AuthenticatorType(), err))
	}
	return nil
}
