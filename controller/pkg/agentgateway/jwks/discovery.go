package jwks

import (
	"encoding/json"
	"fmt"
	"net/url"
	"strings"
)

// OIDCDiscoveryDocument is the part of an OpenID Connect discovery document the gateway uses.
type OIDCDiscoveryDocument struct {
	Issuer                            string   `json:"issuer"`
	AuthorizationEndpoint             string   `json:"authorization_endpoint"`
	TokenEndpoint                     string   `json:"token_endpoint"`
	JwksURI                           string   `json:"jwks_uri"`
	TokenEndpointAuthMethodsSupported []string `json:"token_endpoint_auth_methods_supported,omitempty"`
}

// OIDCDiscoveryURL returns the discovery document URL of issuer.
func OIDCDiscoveryURL(issuer string) string {
	return strings.TrimRight(issuer, "/") + "/.well-known/openid-configuration"
}

// ParseOIDCDiscovery decodes a discovery document and checks that the fields the gateway needs are
// present.
func ParseOIDCDiscovery(body []byte) (OIDCDiscoveryDocument, error) {
	var document OIDCDiscoveryDocument
	if err := json.Unmarshal(body, &document); err != nil {
		return OIDCDiscoveryDocument{}, fmt.Errorf("could not decode oidc discovery document: %w", err)
	}
	for _, field := range []struct{ name, value string }{
		{"issuer", document.Issuer},
		{"authorization_endpoint", document.AuthorizationEndpoint},
		{"token_endpoint", document.TokenEndpoint},
		{"jwks_uri", document.JwksURI},
	} {
		if field.value == "" {
			return OIDCDiscoveryDocument{}, fmt.Errorf("oidc discovery document is missing %s", field.name)
		}
	}
	for _, field := range []struct{ name, value string }{
		{"authorization_endpoint", document.AuthorizationEndpoint},
		{"token_endpoint", document.TokenEndpoint},
		{"jwks_uri", document.JwksURI},
	} {
		if u, err := url.Parse(field.value); err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
			return OIDCDiscoveryDocument{}, fmt.Errorf("oidc discovery document %s %q is not an absolute http(s) URL", field.name, field.value)
		}
	}
	return document, nil
}
