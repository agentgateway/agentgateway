package jwks

import (
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
)

func TestOwnersFromPolicyOIDC(t *testing.T) {
	endpoint := agentgateway.LongString("https://idp.example.com/authorize")
	jwksURL := agentgateway.LongString("https://idp.example.com/jwks")
	cases := []struct {
		name     string
		provider agentgateway.OIDCProvider
		want     []RemoteJwksOwner
	}{
		{
			name:     "issuer only uses discovery",
			provider: agentgateway.OIDCProvider{Issuer: "https://idp.example.com/"},
			want:     []RemoteJwksOwner{PolicyOIDCDiscoveryLookupOwner("default", "example", "https://idp.example.com/")},
		},
		{
			name: "explicit remote jwks",
			provider: agentgateway.OIDCProvider{
				Issuer:                "https://idp.example.com",
				AuthorizationEndpoint: &endpoint,
				TokenEndpoint:         &endpoint,
				JWKS:                  &agentgateway.JWKS{Remote: &agentgateway.RemoteJWKS{URL: &jwksURL}},
			},
			want: []RemoteJwksOwner{PolicyOIDCLookupOwner("default", "example", agentgateway.RemoteJWKS{URL: &jwksURL})},
		},
		{
			name: "partially explicit provider fetches nothing",
			provider: agentgateway.OIDCProvider{
				Issuer:                "https://idp.example.com",
				AuthorizationEndpoint: &endpoint,
			},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			policy := &agentgateway.AgentgatewayPolicy{}
			policy.Namespace = "default"
			policy.Name = "example"
			policy.Spec.TargetRefs = make([]agentgateway.LocalPolicyTargetReferenceWithSectionName, 1)
			policy.Spec.Traffic = &agentgateway.Traffic{OIDC: &agentgateway.OIDC{Provider: tc.provider}}

			assert.Equal(t, tc.want, OwnersFromPolicy(policy))
		})
	}

	discovery := PolicyOIDCDiscoveryLookupOwner("default", "example", "https://idp.example.com/")
	assert.Equal(t, DocumentKindOIDCDiscovery, discovery.DocumentKind)
	assert.Equal(t, "https://idp.example.com/.well-known/openid-configuration", *discovery.Remote.URL)
}

func TestRequestKeySeparatesDocumentKinds(t *testing.T) {
	target := remotehttp.FetchTarget{URL: "https://idp.example.com/doc"}.Key()

	assert.Equal(t, target, requestKey(DocumentKindJWKS, target))
	assert.NotEqual(t, target, requestKey(DocumentKindOIDCDiscovery, target))
}

func TestParseOIDCDiscoveryDocument(t *testing.T) {
	document, err := parseDocument(DocumentKindOIDCDiscovery, []byte(`{
		"issuer": "https://idp.example.com",
		"authorization_endpoint": "https://idp.example.com/authorize",
		"token_endpoint": "https://idp.example.com/token",
		"jwks_uri": "https://idp.example.com/jwks",
		"token_endpoint_auth_methods_supported": ["client_secret_post"],
		"scopes_supported": ["openid"]
	}`))
	require.NoError(t, err)
	assert.JSONEq(t, `{
		"issuer": "https://idp.example.com",
		"authorization_endpoint": "https://idp.example.com/authorize",
		"token_endpoint": "https://idp.example.com/token",
		"jwks_uri": "https://idp.example.com/jwks",
		"token_endpoint_auth_methods_supported": ["client_secret_post"]
	}`, document)

	_, err = parseDocument(DocumentKindOIDCDiscovery, []byte(`{
		"issuer": "https://idp.example.com",
		"authorization_endpoint": "https://idp.example.com/authorize",
		"token_endpoint": "https://idp.example.com/token"
	}`))
	assert.ErrorContains(t, err, "missing jwks_uri")

	_, err = parseDocument(DocumentKindOIDCDiscovery, []byte(`{
		"issuer": "https://idp.example.com",
		"authorization_endpoint": "https://idp.example.com/authorize",
		"token_endpoint": "/token",
		"jwks_uri": "https://idp.example.com/jwks"
	}`))
	assert.ErrorContains(t, err, "token_endpoint \"/token\" is not an absolute http(s) URL")
}

func TestLoadPersistedOIDCDiscoveryDocument(t *testing.T) {
	keyset := Keyset{
		RequestKey: "discovery",
		Kind:       DocumentKindOIDCDiscovery,
		URL:        "https://idp.example.com/.well-known/openid-configuration",
		JwksJSON:   `{"issuer":"https://idp.example.com","authorization_endpoint":"https://idp.example.com/authorize","token_endpoint":"https://idp.example.com/token","jwks_uri":"https://idp.example.com/jwks"}`,
	}
	cache := NewCache()

	require.NoError(t, cache.LoadJwksFromStores([]Keyset{keyset}))
	got, ok := cache.GetJwks(keyset.RequestKey)
	assert.True(t, ok)
	assert.Equal(t, keyset, got)
}
