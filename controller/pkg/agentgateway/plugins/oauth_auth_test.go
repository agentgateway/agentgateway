package plugins

import (
	"slices"
	"strings"
	"testing"

	"google.golang.org/protobuf/proto"
	"istio.io/istio/pkg/kube/krt"
	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
)

func oauthTestPolicyCtx(t *testing.T, secrets ...*corev1.Secret) PolicyCtx {
	t.Helper()
	return oauthTestPolicyCtxWithBackend(t, func(krt.HandlerContext, string, schema.GroupKind, gwv1.ObjectName, *gwv1.Namespace, *gwv1.PortNumber) (*api.BackendReference, error) {
		return &api.BackendReference{
			Kind: &api.BackendReference_Backend{
				Backend: "default/token-endpoint",
			},
		}, nil
	}, secrets...)
}

func oauthTestPolicyCtxWithBackend(
	t *testing.T,
	policyBackend func(krt.HandlerContext, string, schema.GroupKind, gwv1.ObjectName, *gwv1.Namespace, *gwv1.PortNumber) (*api.BackendReference, error),
	secrets ...*corev1.Secret,
) PolicyCtx {
	t.Helper()
	secretCollection := krt.NewStaticCollection[*corev1.Secret](nil, secrets, krt.WithName("plugins/oauthTestPolicyCtx"))
	return PolicyCtx{
		Krt:         krt.TestingDummyContext{},
		Collections: &AgwCollections{},
		References: BuildReferenceIndex(nil, nil, ReferenceTypes{
			PolicyBackend: policyBackend,
		}),
		CredentialResolver: kubeutils.NewSecretCredentialResolver(secretCollection),
	}
}

func oauthTokenEndpointRef() gwv1.BackendObjectReference {
	return gwv1.BackendObjectReference{
		Group: new(gwv1.Group("agentgateway.dev")),
		Kind:  new(gwv1.Kind("AgentgatewayBackend")),
		Name:  "token-endpoint",
	}
}

func oauthTokenEndpoint() agentgateway.PolicyBackendEndpoint {
	ref := oauthTokenEndpointRef()
	return agentgateway.PolicyBackendEndpoint{BackendRef: &ref}
}

func crossAppAccessEndpoint(name string) agentgateway.CrossAppAccessEndpoint {
	ref := gwv1.BackendObjectReference{
		Group: new(gwv1.Group("agentgateway.dev")),
		Kind:  new(gwv1.Kind("AgentgatewayBackend")),
		Name:  gwv1.ObjectName(name),
	}
	return agentgateway.CrossAppAccessEndpoint{
		BackendRef: &ref,
		ClientAuth: agentgateway.OAuthClientAuth{
			ClientID: "gateway",
			Method:   new(agentgateway.OAuthClientAuthMethodClientSecretPost),
		},
	}
}

func workloadAuthorizationGrantEndpoint(name string) agentgateway.WorkloadAuthorizationGrantEndpoint {
	ref := gwv1.BackendObjectReference{
		Group: new(gwv1.Group("agentgateway.dev")),
		Kind:  new(gwv1.Kind("AgentgatewayBackend")),
		Name:  gwv1.ObjectName(name),
	}
	return agentgateway.WorkloadAuthorizationGrantEndpoint{
		BackendRef: &ref,
	}
}

func TestOAuthTokenExchangeTokenEndpointIsReferencedBackend(t *testing.T) {
	policy := &agentgateway.AgentgatewayPolicy{
		Spec: agentgateway.AgentgatewayPolicySpec{
			Backend: &agentgateway.BackendFull{
				Auth: &agentgateway.BackendAuth{
					OAuthTokenExchange: &agentgateway.OAuthTokenExchange{
						PolicyBackendEndpoint: oauthTokenEndpoint(),
					},
				},
			},
		},
	}

	refs := referencedBackendRefsFromPolicy(policy)
	if len(refs) != 1 {
		t.Fatalf("referenced backend refs length = %d, want 1", len(refs))
	}
	ref := refs[0]
	if ref.Name != "token-endpoint" ||
		ref.Group == nil || *ref.Group != "agentgateway.dev" ||
		ref.Kind == nil || *ref.Kind != "AgentgatewayBackend" {
		t.Fatalf("referenced backend ref = %+v, want token endpoint AgentgatewayBackend", ref)
	}
}

func TestCrossAppAccessTokenEndpointsAreReferencedBackends(t *testing.T) {
	policy := &agentgateway.AgentgatewayPolicy{
		Spec: agentgateway.AgentgatewayPolicySpec{
			Backend: &agentgateway.BackendFull{
				Auth: &agentgateway.BackendAuth{
					CrossAppAccess: &agentgateway.CrossAppAccessAuth{
						IdentityProvider:            crossAppAccessEndpoint("idp"),
						ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
						Audience:                    "https://resource.example.com",
					},
				},
			},
		},
	}

	refs := referencedBackendRefsFromPolicy(policy)
	if len(refs) != 2 {
		t.Fatalf("referenced backend refs length = %d, want 2", len(refs))
	}
	if refs[0].Name != "idp" || refs[1].Name != "resource-as" {
		t.Fatalf("referenced backend refs = %+v, want idp and resource-as", refs)
	}
}

func TestWorkloadAuthorizationGrantTokenEndpointsAreReferencedBackends(t *testing.T) {
	policy := &agentgateway.AgentgatewayPolicy{
		Spec: agentgateway.AgentgatewayPolicySpec{
			Backend: &agentgateway.BackendFull{
				Auth: &agentgateway.BackendAuth{
					WorkloadAuthorizationGrant: &agentgateway.WorkloadAuthorizationGrantAuth{
						WorkloadIdentityProvider: workloadAuthorizationGrantEndpoint("wip"),
						AuthorizationServer:      workloadAuthorizationGrantEndpoint("as"),
						Audience:                 "https://as.example.com",
					},
				},
			},
		},
	}

	refs := referencedBackendRefsFromPolicy(policy)
	if len(refs) != 2 {
		t.Fatalf("referenced backend refs length = %d, want 2", len(refs))
	}
	if refs[0].Name != "wip" || refs[1].Name != "as" {
		t.Fatalf("referenced backend refs = %+v, want wip and as", refs)
	}
}

func TestBuildOAuthTokenExchangeResolvesTokenEndpointWhenNil(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	oauth, err := BuildOAuthTokenExchange(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
	}, "default", nil)
	if err != nil {
		t.Fatalf("BuildOAuthTokenExchange() error = %v, want nil", err)
	}
	if got := oauth.GetTokenEndpoint().GetBackend(); got != "default/token-endpoint" {
		t.Fatalf("token endpoint backend = %q, want default/token-endpoint", got)
	}
}

func TestBuildOAuthTokenExchangeURL(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	oauth, err := BuildOAuthTokenExchange(ctx, &agentgateway.OAuthTokenExchange{
		URL: new(agentgateway.LongString("https://auth.example.com:9443/oauth/token")),
	}, "default", nil)
	if err != nil {
		t.Fatalf("BuildOAuthTokenExchange() error = %v, want nil", err)
	}
	inline := oauth.GetTokenEndpoint().GetInline()
	if inline.GetHostname() != "auth.example.com" || inline.GetPort() != 9443 {
		t.Fatalf("token endpoint inline backend = %+v, want auth.example.com:9443", inline)
	}
	if got := oauth.GetTokenEndpointPath(); got != "/oauth/token" {
		t.Fatalf("token endpoint path = %q, want /oauth/token", got)
	}
	if got := oauth.GetInlinePolicies(); len(got) != 1 || got[0].GetBackendTls().GetHostname() != "auth.example.com" {
		t.Fatalf("token endpoint inline policies = %+v, want TLS for auth.example.com", got)
	}
}

func TestBuildCrossAppAccess(t *testing.T) {
	ctx := oauthTestPolicyCtxWithBackend(t, func(_ krt.HandlerContext, _ string, _ schema.GroupKind, name gwv1.ObjectName, _ *gwv1.Namespace, _ *gwv1.PortNumber) (*api.BackendReference, error) {
		return &api.BackendReference{
			Kind: &api.BackendReference_Backend{
				Backend: "default/" + string(name),
			},
		}, nil
	})
	resourcePath := "/resource/token"

	crossAppAccess, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
		IdentityProvider: agentgateway.CrossAppAccessEndpoint{
			PolicyBackendEndpoint: agentgateway.PolicyBackendEndpoint{
				URL: new(agentgateway.LongString("https://idp.example.com/idp/token")),
			},
			ClientAuth: crossAppAccessEndpoint("idp").ClientAuth,
		},
		ResourceAuthorizationServer: agentgateway.CrossAppAccessEndpoint{
			PolicyBackendEndpoint: crossAppAccessEndpoint("resource-as").PolicyBackendEndpoint,
			Path:                  &resourcePath,
			ClientAuth:            crossAppAccessEndpoint("resource-as").ClientAuth,
		},
		Audience:  "https://resource.example.com",
		Resources: []string{"https://api.example.com"},
		Scopes:    []string{"read", "write"},
		SubjectToken: &agentgateway.CrossAppAccessSubjectToken{
			Source: &agentgateway.AuthorizationExtractionLocation{
				Expression: new(agentgateway.CELExpression("jwt.the_id_token")),
			},
			TokenType: new(agentgateway.OAuthTokenTypeAccessToken),
		},
	}, "default")
	if err != nil {
		t.Fatalf("BuildCrossAppAccess() error = %v, want nil", err)
	}

	if got := crossAppAccess.GetIdentityProvider().GetTokenEndpoint().GetInline().GetHostname(); got != "idp.example.com" {
		t.Fatalf("identity provider inline backend = %q, want idp.example.com", got)
	}
	if got := crossAppAccess.GetResourceAuthorizationServer().GetTokenEndpoint().GetBackend(); got != "default/resource-as" {
		t.Fatalf("resource authorization server backend = %q, want default/resource-as", got)
	}
	if got := crossAppAccess.GetIdentityProvider().GetTokenEndpointPath(); got != "/idp/token" {
		t.Fatalf("identity provider path = %q, want /idp/token", got)
	}
	if got := crossAppAccess.GetIdentityProvider().GetInlinePolicies(); len(got) != 1 || got[0].GetBackendTls().GetHostname() != "idp.example.com" {
		t.Fatalf("identity provider inline policies = %+v, want TLS for idp.example.com", got)
	}
	if got := crossAppAccess.GetResourceAuthorizationServer().GetTokenEndpointPath(); got != resourcePath {
		t.Fatalf("resource authorization server path = %q, want %q", got, resourcePath)
	}
	if crossAppAccess.GetAudience() != "https://resource.example.com" {
		t.Fatalf("audience = %q, want resource audience", crossAppAccess.GetAudience())
	}
	if got := crossAppAccess.GetIdentityProvider().GetClientAuth().GetMethod(); got != api.OAuthClientAuth_CLIENT_SECRET_POST {
		t.Fatalf("identity provider client auth method = %v, want CLIENT_SECRET_POST", got)
	}
	if got := crossAppAccess.GetScopes(); len(got) != 2 || got[0] != "read" || got[1] != "write" {
		t.Fatalf("scopes = %v, want read/write", got)
	}
	if got := crossAppAccess.GetSubjectToken().GetSource().GetExpression(); got != "jwt.the_id_token" {
		t.Fatalf("subject token expression = %q, want jwt.the_id_token", got)
	}
	if got := crossAppAccess.GetSubjectToken().GetTokenType(); got != "urn:ietf:params:oauth:token-type:access_token" {
		t.Fatalf("subject token type = %q, want access_token URN", got)
	}
}

func TestBuildCrossAppAccessSubjectTokenTypes(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	tests := []struct {
		tokenType agentgateway.OAuthTokenType
		want      string
	}{
		{
			tokenType: agentgateway.OAuthTokenTypeAccessToken,
			want:      "urn:ietf:params:oauth:token-type:access_token",
		},
		{
			tokenType: "urn:company:domain:human",
			want:      "urn:company:domain:human",
		},
	}

	for _, tt := range tests {
		t.Run(string(tt.tokenType), func(t *testing.T) {
			got, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
				IdentityProvider:            crossAppAccessEndpoint("idp"),
				ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
				Audience:                    "https://resource.example.com",
				SubjectToken: &agentgateway.CrossAppAccessSubjectToken{
					TokenType: new(tt.tokenType),
				},
			}, "default")
			if err != nil {
				t.Fatalf("BuildCrossAppAccess() error = %v, want nil", err)
			}
			if got.GetSubjectToken().GetTokenType() != tt.want {
				t.Fatalf("subject token type = %q, want %q", got.GetSubjectToken().GetTokenType(), tt.want)
			}
		})
	}
}

func TestBuildCrossAppAccessProfile(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	tests := []struct {
		name    string
		profile *agentgateway.CrossAppAccessProfile
		want    api.CrossAppAccessAuth_Profile
	}{
		{name: "unset", want: api.CrossAppAccessAuth_PROFILE_UNSPECIFIED},
		{name: "IdJag", profile: new(agentgateway.CrossAppAccessProfileIdJag), want: api.CrossAppAccessAuth_ID_JAG},
		{
			name:    "IdentityChaining",
			profile: new(agentgateway.CrossAppAccessProfileIdentityChaining),
			want:    api.CrossAppAccessAuth_IDENTITY_CHAINING,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
				IdentityProvider:            crossAppAccessEndpoint("idp"),
				ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
				Audience:                    "https://resource.example.com",
				Profile:                     tt.profile,
			}, "default")
			if err != nil {
				t.Fatalf("BuildCrossAppAccess() error = %v, want nil", err)
			}
			if got.GetProfile() != tt.want {
				t.Fatalf("profile = %v, want %v", got.GetProfile(), tt.want)
			}
		})
	}
}

func TestBuildCrossAppAccessAdditionalParams(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	idp := crossAppAccessEndpoint("idp")
	idp.AdditionalParams = map[string]agentgateway.CELExpression{"tenant": "jwt.tenant_id"}
	resourceAS := crossAppAccessEndpoint("resource-as")
	resourceAS.AdditionalParams = map[string]agentgateway.CELExpression{"workload": "jwt.sub"}

	got, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
		IdentityProvider:            idp,
		ResourceAuthorizationServer: resourceAS,
		Audience:                    "https://resource.example.com",
	}, "default")
	if err != nil {
		t.Fatalf("BuildCrossAppAccess() error = %v, want nil", err)
	}
	if params := got.GetIdentityProvider().GetAdditionalParams(); len(params) != 1 || params["tenant"] != "jwt.tenant_id" {
		t.Fatalf("identity provider additionalParams = %v, want tenant only", params)
	}
	if params := got.GetResourceAuthorizationServer().GetAdditionalParams(); len(params) != 1 || params["workload"] != "jwt.sub" {
		t.Fatalf("resource authorization server additionalParams = %v, want workload only", params)
	}
}

func TestBuildCrossAppAccessRejectsInvalidAdditionalParams(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	idp := crossAppAccessEndpoint("idp")
	idp.AdditionalParams = map[string]agentgateway.CELExpression{"tenant": "(("}
	resourceAS := crossAppAccessEndpoint("resource-as")
	resourceAS.AdditionalParams = map[string]agentgateway.CELExpression{"Assertion": "'x'"}

	got, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
		IdentityProvider:            idp,
		ResourceAuthorizationServer: resourceAS,
		Audience:                    "https://resource.example.com",
	}, "default")
	if err == nil {
		t.Fatal("BuildCrossAppAccess() error = nil, want validation errors")
	}
	for _, want := range []string{
		`crossAppAccess.identityProvider.additionalParams "tenant" is not a valid CEL expression`,
		`crossAppAccess.resourceAuthorizationServer.additionalParams "Assertion" overrides a reserved OAuth parameter`,
	} {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("BuildCrossAppAccess() error = %v, want containing %q", err, want)
		}
	}
	if got.GetIdentityProvider().GetAdditionalParams()["tenant"] != "((" {
		t.Fatal("identity provider additionalParams not preserved in partial config")
	}
}

func TestBuildCrossAppAccessPreservesAccessTokenScopePresence(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	empty := []string{}
	override := []string{"backend.read"}

	tests := []struct {
		name   string
		scopes *[]string
		want   []string
		set    bool
	}{
		{name: "absent"},
		{name: "empty", scopes: &empty, want: []string{}, set: true},
		{name: "override", scopes: &override, want: override, set: true},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
				IdentityProvider:            crossAppAccessEndpoint("idp"),
				ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
				Audience:                    "https://resource.example.com",
				Scopes:                      []string{"read"},
				AccessTokenScopes:           tt.scopes,
			}, "default")
			if err != nil {
				t.Fatalf("BuildCrossAppAccess() error = %v, want nil", err)
			}
			if (got.AccessTokenScopes != nil) != tt.set {
				t.Fatalf("access token scopes presence = %t, want %t", got.AccessTokenScopes != nil, tt.set)
			}
			if tt.set && !slices.Equal(got.AccessTokenScopes.Values, tt.want) {
				t.Fatalf("access token scopes = %v, want %v", got.AccessTokenScopes.Values, tt.want)
			}
		})
	}
}

func TestBuildCrossAppAccessRejectsInvalidConfig(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	path := "token"

	crossAppAccess, err := BuildCrossAppAccess(ctx, &agentgateway.CrossAppAccessAuth{
		IdentityProvider: agentgateway.CrossAppAccessEndpoint{
			PolicyBackendEndpoint: oauthTokenEndpoint(),
			Path:                  &path,
			ClientAuth: agentgateway.OAuthClientAuth{
				ClientID: "gateway",
				Method:   new(agentgateway.OAuthClientAuthMethodClientSecretPost),
			},
		},
		ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
		SubjectToken: &agentgateway.CrossAppAccessSubjectToken{
			Source: &agentgateway.AuthorizationExtractionLocation{
				Expression: new(agentgateway.CELExpression("((")),
			},
		},
	}, "default")
	if err == nil {
		t.Fatal("BuildCrossAppAccess() error = nil, want validation errors")
	}
	for _, want := range []string{
		"crossAppAccess audience must not be empty",
		"crossAppAccess.identityProvider.path",
		"crossAppAccess subjectToken source expression is not a valid CEL expression",
	} {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("BuildCrossAppAccess() error = %v, want containing %q", err, want)
		}
	}
	if crossAppAccess.GetIdentityProvider().GetTokenEndpoint() == nil {
		t.Fatal("identity provider token endpoint is nil, want partial config preserved")
	}
}

func TestBuildWorkloadAuthorizationGrant(t *testing.T) {
	ctx := oauthTestPolicyCtxWithBackend(t, func(_ krt.HandlerContext, _ string, _ schema.GroupKind, name gwv1.ObjectName, _ *gwv1.Namespace, _ *gwv1.PortNumber) (*api.BackendReference, error) {
		return &api.BackendReference{
			Kind: &api.BackendReference_Backend{
				Backend: "default/" + string(name),
			},
		}, nil
	})
	asPath := "/as/token"

	wag, err := BuildWorkloadAuthorizationGrant(ctx, &agentgateway.WorkloadAuthorizationGrantAuth{
		WorkloadIdentityProvider: agentgateway.WorkloadAuthorizationGrantEndpoint{
			PolicyBackendEndpoint: agentgateway.PolicyBackendEndpoint{
				URL: new(agentgateway.LongString("https://wip.example.com/wip/token")),
			},
			ClientAuth: &agentgateway.OAuthClientAuth{
				ClientID: "gateway",
				Method:   new(agentgateway.OAuthClientAuthMethodClientSecretPost),
			},
		},
		AuthorizationServer: agentgateway.WorkloadAuthorizationGrantEndpoint{
			PolicyBackendEndpoint: workloadAuthorizationGrantEndpoint("as").PolicyBackendEndpoint,
			Path:                  &asPath,
		},
		Audience:  "https://as.example.com",
		Resources: []string{"https://api.example.com"},
		Scopes:    []string{"read", "write"},
		SubjectToken: &agentgateway.WorkloadAuthorizationGrantSubjectToken{
			Source: &agentgateway.AuthorizationExtractionLocation{
				Expression: new(agentgateway.CELExpression("request.headers['x-workload-token']")),
			},
			TokenType: new(agentgateway.OAuthTokenTypeJWT),
		},
	}, "default")
	if err != nil {
		t.Fatalf("BuildWorkloadAuthorizationGrant() error = %v, want nil", err)
	}

	if got := wag.GetWorkloadIdentityProvider().GetTokenEndpoint().GetInline().GetHostname(); got != "wip.example.com" {
		t.Fatalf("workload identity provider inline backend = %q, want wip.example.com", got)
	}
	if got := wag.GetWorkloadIdentityProvider().GetTokenEndpointPath(); got != "/wip/token" {
		t.Fatalf("workload identity provider path = %q, want /wip/token", got)
	}
	if got := wag.GetWorkloadIdentityProvider().GetInlinePolicies(); len(got) != 1 || got[0].GetBackendTls().GetHostname() != "wip.example.com" {
		t.Fatalf("workload identity provider inline policies = %+v, want TLS for wip.example.com", got)
	}
	if got := wag.GetWorkloadIdentityProvider().GetClientAuth().GetMethod(); got != api.OAuthClientAuth_CLIENT_SECRET_POST {
		t.Fatalf("workload identity provider client auth method = %v, want CLIENT_SECRET_POST", got)
	}
	if got := wag.GetAuthorizationServer().GetTokenEndpoint().GetBackend(); got != "default/as" {
		t.Fatalf("authorization server backend = %q, want default/as", got)
	}
	if got := wag.GetAuthorizationServer().GetTokenEndpointPath(); got != asPath {
		t.Fatalf("authorization server path = %q, want %q", got, asPath)
	}
	if got := wag.GetAuthorizationServer().GetClientAuth(); got != nil {
		t.Fatalf("authorization server client auth = %v, want nil", got)
	}
	if wag.GetAudience() != "https://as.example.com" {
		t.Fatalf("audience = %q, want authorization server issuer", wag.GetAudience())
	}
	if got := wag.GetResources(); !slices.Equal(got, []string{"https://api.example.com"}) {
		t.Fatalf("resources = %v, want https://api.example.com", got)
	}
	if got := wag.GetScopes(); !slices.Equal(got, []string{"read", "write"}) {
		t.Fatalf("scopes = %v, want read/write", got)
	}
	if got := wag.GetSubjectToken().GetSource().GetExpression(); got != "request.headers['x-workload-token']" {
		t.Fatalf("subject token expression = %q, want request.headers['x-workload-token']", got)
	}
	if got := wag.GetSubjectToken().GetTokenType(); got != "urn:ietf:params:oauth:token-type:jwt" {
		t.Fatalf("subject token type = %q, want jwt URN", got)
	}
}

func TestBuildWorkloadAuthorizationGrantAdditionalParams(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	wip := workloadAuthorizationGrantEndpoint("wip")
	wip.AdditionalParams = map[string]agentgateway.CELExpression{"tenant": "jwt.tenant_id"}
	as := workloadAuthorizationGrantEndpoint("as")
	as.AdditionalParams = map[string]agentgateway.CELExpression{"client_id": "'x'"}

	got, err := BuildWorkloadAuthorizationGrant(ctx, &agentgateway.WorkloadAuthorizationGrantAuth{
		WorkloadIdentityProvider: wip,
		AuthorizationServer:      as,
		Audience:                 "https://as.example.com",
	}, "default")
	want := `workloadAuthorizationGrant.authorizationServer.additionalParams "client_id" overrides a reserved OAuth parameter`
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("BuildWorkloadAuthorizationGrant() error = %v, want containing %q", err, want)
	}
	if params := got.GetWorkloadIdentityProvider().GetAdditionalParams(); len(params) != 1 || params["tenant"] != "jwt.tenant_id" {
		t.Fatalf("workload identity provider additionalParams = %v, want tenant only", params)
	}
}

func TestBuildWorkloadAuthorizationGrantPreservesAccessTokenScopePresence(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	empty := []string{}
	override := []string{"backend.read"}

	tests := []struct {
		name   string
		scopes *[]string
		want   []string
		set    bool
	}{
		{name: "absent"},
		{name: "empty", scopes: &empty, want: []string{}, set: true},
		{name: "override", scopes: &override, want: override, set: true},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, err := BuildWorkloadAuthorizationGrant(ctx, &agentgateway.WorkloadAuthorizationGrantAuth{
				WorkloadIdentityProvider: workloadAuthorizationGrantEndpoint("wip"),
				AuthorizationServer:      workloadAuthorizationGrantEndpoint("as"),
				Audience:                 "https://as.example.com",
				Scopes:                   []string{"read"},
				AccessTokenScopes:        tt.scopes,
			}, "default")
			if err != nil {
				t.Fatalf("BuildWorkloadAuthorizationGrant() error = %v, want nil", err)
			}
			if (got.AccessTokenScopes != nil) != tt.set {
				t.Fatalf("access token scopes presence = %t, want %t", got.AccessTokenScopes != nil, tt.set)
			}
			if tt.set && !slices.Equal(got.AccessTokenScopes.Values, tt.want) {
				t.Fatalf("access token scopes = %v, want %v", got.AccessTokenScopes.Values, tt.want)
			}
		})
	}
}

func TestBuildWorkloadAuthorizationGrantRejectsInvalidConfig(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	path := "token"

	wag, err := BuildWorkloadAuthorizationGrant(ctx, &agentgateway.WorkloadAuthorizationGrantAuth{
		WorkloadIdentityProvider: agentgateway.WorkloadAuthorizationGrantEndpoint{
			PolicyBackendEndpoint: oauthTokenEndpoint(),
			Path:                  &path,
		},
		AuthorizationServer: workloadAuthorizationGrantEndpoint("as"),
		SubjectToken: &agentgateway.WorkloadAuthorizationGrantSubjectToken{
			Source: &agentgateway.AuthorizationExtractionLocation{
				Expression: new(agentgateway.CELExpression("((")),
			},
		},
	}, "default")
	if err == nil {
		t.Fatal("BuildWorkloadAuthorizationGrant() error = nil, want validation errors")
	}
	for _, want := range []string{
		"workloadAuthorizationGrant audience must not be empty",
		"workloadAuthorizationGrant.workloadIdentityProvider.path",
		"workloadAuthorizationGrant subjectToken source expression is not a valid CEL expression",
	} {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("BuildWorkloadAuthorizationGrant() error = %v, want containing %q", err, want)
		}
	}
	if wag.GetWorkloadIdentityProvider().GetTokenEndpoint() == nil {
		t.Fatal("workload identity provider token endpoint is nil, want partial config preserved")
	}
}

func TestBuildOAuthTokenExchangeRejectsNilAuth(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	oauth, err := BuildOAuthTokenExchange(ctx, nil, "default", nil)
	want := "oauthTokenExchange must not be nil"
	if err == nil || err.Error() != want {
		t.Fatalf("BuildOAuthTokenExchange() error = %v, want %q", err, want)
	}
	if oauth != nil {
		t.Fatalf("BuildOAuthTokenExchange() oauth = %v, want nil", oauth)
	}
}

func TestBuildOAuthTokenExchangeSuppliedTokenEndpointPreservesValidationErrors(t *testing.T) {
	var calls int
	ctx := oauthTestPolicyCtxWithBackend(t, func(krt.HandlerContext, string, schema.GroupKind, gwv1.ObjectName, *gwv1.Namespace, *gwv1.PortNumber) (*api.BackendReference, error) {
		calls++
		return nil, nil
	})
	tokenEndpoint := &api.BackendReference{
		Kind: &api.BackendReference_Backend{
			Backend: "default/prebuilt-token-endpoint",
		},
	}

	oauth, err := BuildOAuthTokenExchange(ctx, &agentgateway.OAuthTokenExchange{
		SubjectToken: &agentgateway.OAuthTokenSpec{
			Source: &agentgateway.AuthorizationExtractionLocation{
				Expression: new(agentgateway.CELExpression("((")),
			},
		},
	}, "default", tokenEndpoint)
	want := "oauth subjectToken source expression is not a valid CEL expression"
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("BuildOAuthTokenExchange() error = %v, want containing %q", err, want)
	}
	if calls != 0 {
		t.Fatalf("backend ref resolution calls = %d, want 0", calls)
	}
	if oauth == nil {
		t.Fatal("BuildOAuthTokenExchange() oauth = nil, want partial object")
	}
	if oauth.TokenEndpoint != tokenEndpoint {
		t.Fatalf("token endpoint = %p, want supplied endpoint %p", oauth.TokenEndpoint, tokenEndpoint)
	}
	if got := oauth.GetSubjectToken().GetSource().GetExpression(); got != "((" {
		t.Fatalf("subject token expression = %q, want invalid expression preserved", got)
	}
}

func TestOAuthTokenExchangeClientAuthPublicClientRequiresPost(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		ClientAuth: &agentgateway.OAuthClientAuth{
			ClientID: "public-client",
			Method:   new(agentgateway.OAuthClientAuthMethodClientSecretPost),
		},
	}, "default")
	if err != nil {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want nil", err)
	}
	clientAuth := policy.GetOauthTokenExchange().GetClientAuth()
	if clientAuth.GetMethod() != api.OAuthClientAuth_CLIENT_SECRET_POST {
		t.Fatalf("client auth method = %v, want CLIENT_SECRET_POST", clientAuth.GetMethod())
	}
	if clientAuth.ClientSecret != nil {
		t.Fatalf("client secret = %q, want nil", clientAuth.GetClientSecret())
	}

	_, err = buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		ClientAuth: &agentgateway.OAuthClientAuth{
			ClientID: "public-client",
		},
	}, "default")
	if err == nil || !strings.Contains(err.Error(), "without secretRef requires method ClientSecretPost or PrivateKeyJwt") {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want public client method error", err)
	}
}

func TestOAuthTokenExchangeClientAuthMissingSecretKeySetsTranslationError(t *testing.T) {
	ctx := oauthTestPolicyCtx(t, &corev1.Secret{
		Namespace: "default",
		Name:      "oauth-client",
		Data: map[string][]byte{
			"other": []byte("value"),
		},
	})

	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		ClientAuth: &agentgateway.OAuthClientAuth{
			ClientID: "gateway",
			SecretRef: &agentgateway.LocalSecretKeyRef{
				Name: "oauth-client",
			},
		},
	}, "default")
	if err == nil || !strings.Contains(err.Error(), "missing clientSecret value") {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want missing clientSecret error", err)
	}

	want := &api.OAuthTokenExchange{TranslationError: new(err.Error())}
	if got := policy.GetOauthTokenExchange(); !proto.Equal(got, want) {
		t.Fatalf("OAuth config = %v, want %v", got, want)
	}
}

func TestOAuthTokenExchangeClientAuthPrivateKeyJWT(t *testing.T) {
	ctx := oauthTestPolicyCtx(t, &corev1.Secret{
		Namespace: "default",
		Name:      "oauth-signing-key",
		Data: map[string][]byte{
			"signingKey":  []byte("-----BEGIN PRIVATE KEY-----\nkey\n-----END PRIVATE KEY-----"),
			"certificate": []byte("-----BEGIN CERTIFICATE-----\ncert\n-----END CERTIFICATE-----"),
		},
	})

	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		ClientAuth: &agentgateway.OAuthClientAuth{
			ClientID: "gateway",
			Method:   new(agentgateway.OAuthClientAuthMethodPrivateKeyJWT),
			PrivateKeyJWT: &agentgateway.OAuthPrivateKeyJWT{
				SigningKeyRef: agentgateway.LocalSecretKeyRef{
					Name: "oauth-signing-key",
				},
				CertificateRef: &agentgateway.LocalSecretKeyRef{
					Name: "oauth-signing-key",
				},
				CertificateHeader: new(agentgateway.OAuthPrivateKeyJWTCertificateHeaderX5TS256),
				Alg:               new(agentgateway.JwtSigningAlgPS256),
				KeyID:             new("kid-1"),
				AssertionAudience: new("https://issuer.example.com/oauth/token"),
			},
		},
	}, "default")
	if err != nil {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want nil", err)
	}

	clientAuth := policy.GetOauthTokenExchange().GetClientAuth()
	if clientAuth.GetMethod() != api.OAuthClientAuth_PRIVATE_KEY_JWT {
		t.Fatalf("client auth method = %v, want PRIVATE_KEY_JWT", clientAuth.GetMethod())
	}
	if clientAuth.ClientSecret != nil {
		t.Fatalf("client secret = %q, want nil", clientAuth.GetClientSecret())
	}
	privateKeyJWT := clientAuth.GetPrivateKeyJwt()
	if privateKeyJWT == nil {
		t.Fatal("privateKeyJwt is nil, want configured settings")
	}
	if privateKeyJWT.GetSigningKey() == "" {
		t.Fatal("signing key is empty, want secret value")
	}
	if privateKeyJWT.GetCertificate() == "" {
		t.Fatal("certificate is empty, want secret value")
	}
	if privateKeyJWT.GetCertificateHeader() != api.OAuthClientAuth_PrivateKeyJwt_X5T_S256 {
		t.Fatalf("certificate header = %v, want X5T_S256", privateKeyJWT.GetCertificateHeader())
	}
	if privateKeyJWT.GetAlg() != api.JwtSigningAlg_PS256 {
		t.Fatalf("privateKeyJwt alg = %v, want PS256", privateKeyJWT.GetAlg())
	}
	if privateKeyJWT.GetKid() != "kid-1" {
		t.Fatalf("privateKeyJwt kid = %q, want kid-1", privateKeyJWT.GetKid())
	}
	if privateKeyJWT.GetAssertionAudience() != "https://issuer.example.com/oauth/token" {
		t.Fatalf("privateKeyJwt assertion audience = %q, want token endpoint URL", privateKeyJWT.GetAssertionAudience())
	}
}

func TestOAuthPrivateKeyJWTUnknownSigningAlgDefaultsToUnspecified(t *testing.T) {
	unknown := agentgateway.JwtSigningAlg("HS256")
	got := translateJWTSigningAlg(&unknown)
	if got != api.JwtSigningAlg_JWT_SIGNING_ALG_UNSPECIFIED {
		t.Fatalf("translateJWTSigningAlg(%q) = %v, want JWT_SIGNING_ALG_UNSPECIFIED", unknown, got)
	}
}

func TestOAuthTokenExchangeRejectsUnsupportedConfigurations(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)
	tests := []struct {
		name string
		auth agentgateway.OAuthTokenExchange
		want string
	}{
		{
			name: "id-jag",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				RequestedTokenType:    new(agentgateway.OAuthTokenTypeIDJAG),
			},
			want: "IdJag is only supported by crossAppAccess",
		},
		{
			name: "jwt-bearer-actor-token",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				GrantType:             new(agentgateway.OAuthGrantTypeJwtBearer),
				ActorToken: &agentgateway.OAuthActorToken{
					Source: agentgateway.AuthorizationExtractionLocation{
						AuthorizationLocationFields: agentgateway.AuthorizationLocationFields{
							Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Actor-Token"},
						},
					},
				},
			},
			want: "actorToken is only valid with TokenExchange",
		},
		{
			name: "jwt-bearer-requested-token-type",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				GrantType:             new(agentgateway.OAuthGrantTypeJwtBearer),
				RequestedTokenType:    new(agentgateway.OAuthTokenTypeAccessToken),
			},
			want: "requestedTokenType is only valid with TokenExchange",
		},
		{
			name: "may-act-without-jwt-actor",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ActorToken: &agentgateway.OAuthActorToken{
					Source: agentgateway.AuthorizationExtractionLocation{
						AuthorizationLocationFields: agentgateway.AuthorizationLocationFields{
							Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Actor-Token"},
						},
					},
					TokenType: new(agentgateway.OAuthTokenTypeAccessToken),
					MayAct:    new(agentgateway.OAuthMayActValidationModeRequired),
				},
			},
			want: "mayAct Required requires tokenType Jwt",
		},
		{
			name: "invalid-subject-source-cel",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				SubjectToken: &agentgateway.OAuthTokenSpec{
					Source: &agentgateway.AuthorizationExtractionLocation{
						Expression: new(agentgateway.CELExpression("((")),
					},
				},
			},
			want: "oauth subjectToken source expression is not a valid CEL expression",
		},
		{
			name: "invalid-actor-source-cel",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ActorToken: &agentgateway.OAuthActorToken{
					Source: agentgateway.AuthorizationExtractionLocation{
						Expression: new(agentgateway.CELExpression("((")),
					},
				},
			},
			want: "oauth actorToken source expression is not a valid CEL expression",
		},
		{
			name: "reserved-additional-param",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				AdditionalParams: map[string]agentgateway.CELExpression{
					"scope": "request.path",
				},
			},
			want: "overrides a reserved OAuth parameter",
		},
		{
			name: "private-key-jwt-without-method",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ClientAuth: &agentgateway.OAuthClientAuth{
					ClientID: "gateway",
					PrivateKeyJWT: &agentgateway.OAuthPrivateKeyJWT{
						SigningKeyRef: agentgateway.LocalSecretKeyRef{
							Name: "missing",
						},
						AssertionAudience: new("https://issuer.example.com/oauth/token"),
					},
				},
			},
			want: "privateKeyJwt requires method PrivateKeyJwt",
		},
		{
			name: "private-key-jwt-method-without-settings",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ClientAuth: &agentgateway.OAuthClientAuth{
					ClientID: "gateway",
					Method:   new(agentgateway.OAuthClientAuthMethodPrivateKeyJWT),
				},
			},
			want: "method PrivateKeyJwt requires privateKeyJwt settings",
		},
		{
			name: "private-key-jwt-certificate-without-header",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ClientAuth: &agentgateway.OAuthClientAuth{
					ClientID: "gateway",
					Method:   new(agentgateway.OAuthClientAuthMethodPrivateKeyJWT),
					PrivateKeyJWT: &agentgateway.OAuthPrivateKeyJWT{
						SigningKeyRef:     agentgateway.LocalSecretKeyRef{Name: "missing"},
						CertificateRef:    &agentgateway.LocalSecretKeyRef{Name: "missing"},
						AssertionAudience: new("https://issuer.example.com/oauth/token"),
					},
				},
			},
			want: "certificateRef and certificateHeader must be set together",
		},
		{
			name: "private-key-jwt-header-without-certificate",
			auth: agentgateway.OAuthTokenExchange{
				PolicyBackendEndpoint: oauthTokenEndpoint(),
				ClientAuth: &agentgateway.OAuthClientAuth{
					ClientID: "gateway",
					Method:   new(agentgateway.OAuthClientAuthMethodPrivateKeyJWT),
					PrivateKeyJWT: &agentgateway.OAuthPrivateKeyJWT{
						SigningKeyRef:     agentgateway.LocalSecretKeyRef{Name: "missing"},
						CertificateHeader: new(agentgateway.OAuthPrivateKeyJWTCertificateHeaderX5C),
						AssertionAudience: new("https://issuer.example.com/oauth/token"),
					},
				},
			},
			want: "certificateRef and certificateHeader must be set together",
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			_, err := buildOAuthTokenExchangePolicy(ctx, &tt.auth, "default")
			if err == nil || !strings.Contains(err.Error(), tt.want) {
				t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want containing %q", err, tt.want)
			}
		})
	}
}

func TestTranslateBackendAuthSetsTranslationError(t *testing.T) {
	missingSigningKey := crossAppAccessEndpoint("idp")
	missingSigningKey.ClientAuth = agentgateway.OAuthClientAuth{
		ClientID: "gateway",
		Method:   new(agentgateway.OAuthClientAuthMethodPrivateKeyJWT),
		PrivateKeyJWT: &agentgateway.OAuthPrivateKeyJWT{
			SigningKeyRef:     agentgateway.LocalSecretKeyRef{Name: "idp-signing-key"},
			AssertionAudience: new("https://idp.example.com/oauth/token"),
		},
	}

	tests := []struct {
		name    string
		auth    agentgateway.BackendAuth
		wantErr string
		got     func(*api.BackendAuthPolicy) proto.Message
		want    func(error) proto.Message
	}{
		{
			name: "oauthTokenExchange",
			auth: agentgateway.BackendAuth{
				OAuthTokenExchange: &agentgateway.OAuthTokenExchange{
					PolicyBackendEndpoint: oauthTokenEndpoint(),
					SubjectToken: &agentgateway.OAuthTokenSpec{
						Source: &agentgateway.AuthorizationExtractionLocation{
							Expression: new(agentgateway.CELExpression("((")),
						},
					},
				},
			},
			wantErr: "oauth subjectToken source expression is not a valid CEL expression",
			got:     func(p *api.BackendAuthPolicy) proto.Message { return p.GetOauthTokenExchange() },
			want: func(err error) proto.Message {
				return &api.OAuthTokenExchange{TranslationError: new(err.Error())}
			},
		},
		{
			name: "crossAppAccess",
			auth: agentgateway.BackendAuth{
				CrossAppAccess: &agentgateway.CrossAppAccessAuth{
					IdentityProvider:            missingSigningKey,
					ResourceAuthorizationServer: crossAppAccessEndpoint("resource-as"),
					Audience:                    "https://resource.example.com",
				},
			},
			wantErr: "idp-signing-key",
			got:     func(p *api.BackendAuthPolicy) proto.Message { return p.GetCrossAppAccess() },
			want: func(err error) proto.Message {
				return &api.CrossAppAccessAuth{TranslationError: new(err.Error())}
			},
		},
		{
			name: "workloadAuthorizationGrant",
			auth: agentgateway.BackendAuth{
				WorkloadAuthorizationGrant: &agentgateway.WorkloadAuthorizationGrantAuth{
					WorkloadIdentityProvider: agentgateway.WorkloadAuthorizationGrantEndpoint{
						PolicyBackendEndpoint: missingSigningKey.PolicyBackendEndpoint,
						ClientAuth:            &missingSigningKey.ClientAuth,
					},
					AuthorizationServer: workloadAuthorizationGrantEndpoint("as"),
					Audience:            "https://as.example.com",
				},
			},
			wantErr: "idp-signing-key",
			got:     func(p *api.BackendAuthPolicy) proto.Message { return p.GetWorkloadAuthorizationGrant() },
			want: func(err error) proto.Message {
				return &api.WorkloadAuthorizationGrantAuth{TranslationError: new(err.Error())}
			},
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			policy := &agentgateway.AgentgatewayPolicy{
				Namespace: "default",
				Name:      tt.name,
				Spec: agentgateway.AgentgatewayPolicySpec{
					Backend: &agentgateway.BackendFull{Auth: &tt.auth},
				},
			}

			p, err := translateBackendAuth(oauthTestPolicyCtx(t), policy, "default/"+tt.name)
			if err == nil || !strings.Contains(err.Error(), tt.wantErr) {
				t.Fatalf("translateBackendAuth() error = %v, want containing %q", err, tt.wantErr)
			}
			if got, want := tt.got(p.GetBackend().GetAuth()), tt.want(err); !proto.Equal(got, want) {
				t.Fatalf("translated auth = %v, want %v", got, want)
			}
		})
	}
}

func TestOAuthTokenExchangeEnumDefaulting(t *testing.T) {
	ctx := oauthTestPolicyCtx(t, &corev1.Secret{
		Namespace: "default",
		Name:      "oauth-client",
		Data: map[string][]byte{
			"clientSecret": []byte("s3cr3t"),
		},
	})

	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		ClientAuth: &agentgateway.OAuthClientAuth{
			ClientID: "gateway",
			SecretRef: &agentgateway.LocalSecretKeyRef{
				Name: "oauth-client",
			},
		},
	}, "default")
	if err != nil {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want nil", err)
	}

	oauth := policy.GetOauthTokenExchange()
	if oauth.GetGrantType() != api.OAuthTokenExchange_UNSPECIFIED {
		t.Fatalf("grant type = %v, want UNSPECIFIED", oauth.GetGrantType())
	}
	if oauth.GetClientAuth().GetMethod() != api.OAuthClientAuth_UNSPECIFIED {
		t.Fatalf("client auth method = %v, want UNSPECIFIED", oauth.GetClientAuth().GetMethod())
	}
}

func TestOAuthTokenExchangeTokenTypeTranslation(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	path := "/oauth/token"
	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		Path:                  &path,
		SubjectToken: &agentgateway.OAuthTokenSpec{
			TokenType: new(agentgateway.OAuthTokenTypeAccessToken),
		},
		ActorToken: &agentgateway.OAuthActorToken{
			Source: agentgateway.AuthorizationExtractionLocation{
				AuthorizationLocationFields: agentgateway.AuthorizationLocationFields{
					Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Actor-Token"},
				},
			},
			TokenType: new(agentgateway.OAuthTokenTypeJWT),
			MayAct:    new(agentgateway.OAuthMayActValidationModeRequired),
		},
		RequestedTokenType: new(agentgateway.OAuthTokenTypeIDToken),
		Location: &agentgateway.AuthorizationLocation{
			Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Exchanged-Token"},
		},
	}, "default")
	if err != nil {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want nil", err)
	}

	oauth := policy.GetOauthTokenExchange()
	if oauth.GetTokenEndpointPath() != path {
		t.Fatalf("token endpoint path = %q, want %q", oauth.GetTokenEndpointPath(), path)
	}
	if oauth.GetSubjectToken().GetTokenType() != "urn:ietf:params:oauth:token-type:access_token" {
		t.Fatalf("subject token type = %q, want access_token URN", oauth.GetSubjectToken().GetTokenType())
	}
	if oauth.GetActorToken().GetTokenType() != "urn:ietf:params:oauth:token-type:jwt" {
		t.Fatalf("actor token type = %q, want jwt URN", oauth.GetActorToken().GetTokenType())
	}
	if !oauth.GetActorToken().GetEnforceMayAct() {
		t.Fatal("actor enforceMayAct = false, want true")
	}
	if oauth.GetRequestedTokenType() != "urn:ietf:params:oauth:token-type:id_token" {
		t.Fatalf("requested token type = %q, want id_token URN", oauth.GetRequestedTokenType())
	}
	if oauth.GetAuthorizationLocation().GetHeader().GetName() != "X-Exchanged-Token" {
		t.Fatalf("authorization location header = %q, want X-Exchanged-Token", oauth.GetAuthorizationLocation().GetHeader().GetName())
	}
}

func TestOAuthTokenExchangeCustomSubjectTokenTypeTranslation(t *testing.T) {
	ctx := oauthTestPolicyCtx(t)

	path := "/oauth/token"
	customTokenType := agentgateway.OAuthTokenType("urn:company:domain:human")
	policy, err := buildOAuthTokenExchangePolicy(ctx, &agentgateway.OAuthTokenExchange{
		PolicyBackendEndpoint: oauthTokenEndpoint(),
		Path:                  &path,
		SubjectToken: &agentgateway.OAuthTokenSpec{
			TokenType: new(customTokenType),
		},
	}, "default")
	if err != nil {
		t.Fatalf("buildOAuthTokenExchangePolicy() error = %v, want nil", err)
	}

	oauth := policy.GetOauthTokenExchange()
	if oauth.GetSubjectToken().GetTokenType() != string(customTokenType) {
		t.Fatalf("subject token type = %q, want %q", oauth.GetSubjectToken().GetTokenType(), customTokenType)
	}
}

func TestOAuthTokenExchangeRejectsInvalidCustomTokenTypes(t *testing.T) {
	tests := []struct {
		name      string
		buildAuth func(agentgateway.OAuthTokenType) *agentgateway.OAuthTokenExchange
		tokenType agentgateway.OAuthTokenType
		wantErr   string
	}{
		{
			name: "subject typo",
			buildAuth: func(tokenType agentgateway.OAuthTokenType) *agentgateway.OAuthTokenExchange {
				return &agentgateway.OAuthTokenExchange{
					PolicyBackendEndpoint: oauthTokenEndpoint(),
					SubjectToken: &agentgateway.OAuthTokenSpec{
						TokenType: new(tokenType),
					},
				}
			},
			tokenType: agentgateway.OAuthTokenType("JWt"),
			wantErr:   "oauth subjectToken tokenType",
		},
		{
			name: "subject fragment",
			buildAuth: func(tokenType agentgateway.OAuthTokenType) *agentgateway.OAuthTokenExchange {
				return &agentgateway.OAuthTokenExchange{
					PolicyBackendEndpoint: oauthTokenEndpoint(),
					SubjectToken: &agentgateway.OAuthTokenSpec{
						TokenType: new(tokenType),
					},
				}
			},
			tokenType: agentgateway.OAuthTokenType("https://tokens.example/custom#fragment"),
			wantErr:   "without a fragment",
		},
		{
			name: "actor typo",
			buildAuth: func(tokenType agentgateway.OAuthTokenType) *agentgateway.OAuthTokenExchange {
				return &agentgateway.OAuthTokenExchange{
					PolicyBackendEndpoint: oauthTokenEndpoint(),
					ActorToken: &agentgateway.OAuthActorToken{
						Source: agentgateway.AuthorizationExtractionLocation{
							AuthorizationLocationFields: agentgateway.AuthorizationLocationFields{
								Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Actor-Token"},
							},
						},
						TokenType: new(tokenType),
					},
				}
			},
			tokenType: agentgateway.OAuthTokenType("JWt"),
			wantErr:   "oauth actorToken tokenType",
		},
		{
			name: "actor fragment",
			buildAuth: func(tokenType agentgateway.OAuthTokenType) *agentgateway.OAuthTokenExchange {
				return &agentgateway.OAuthTokenExchange{
					PolicyBackendEndpoint: oauthTokenEndpoint(),
					ActorToken: &agentgateway.OAuthActorToken{
						Source: agentgateway.AuthorizationExtractionLocation{
							AuthorizationLocationFields: agentgateway.AuthorizationLocationFields{
								Header: &agentgateway.AuthorizationHeaderLocation{Name: "X-Actor-Token"},
							},
						},
						TokenType: new(tokenType),
					},
				}
			},
			tokenType: agentgateway.OAuthTokenType("https://tokens.example/custom#fragment"),
			wantErr:   "without a fragment",
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := oauthTestPolicyCtx(t)

			_, err := buildOAuthTokenExchangePolicy(ctx, tt.buildAuth(tt.tokenType), "default")
			if err == nil {
				t.Fatal("buildOAuthTokenExchangePolicy() error = nil, want invalid token type error")
			}
			if !strings.Contains(err.Error(), tt.wantErr) {
				t.Fatalf("buildOAuthTokenExchangePolicy() error = %q, want containing %q", err, tt.wantErr)
			}
		})
	}
}
