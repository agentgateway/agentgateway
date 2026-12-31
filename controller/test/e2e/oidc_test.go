//go:build e2e

package e2e_test

import (
	"net/http"
	"net/url"
	"strings"
	"testing"

	"github.com/agentgateway/agentgateway/controller/pkg/utils/requestutils/curl"
	"github.com/agentgateway/agentgateway/controller/test/e2e/base"
)

func TestOIDC(tt *testing.T) {
	t := New(tt)

	t.Run("BrowserLogin", func(t base.Test) {
		t.Apply(manifest("oidc", "oidc.yaml"))
		t.HTTPRouteAccepted("route-oidc", base.Namespace)
		testOIDCBrowserLogin(t, "oidc.example.com", "https://dummy-idp.default/oidc/authorize")
	})

	t.Run("Discovery", func(t base.Test) {
		t.Apply(manifest("oidc", "discovery.yaml"))
		t.HTTPRouteAccepted("route-oidc-discovery", base.Namespace)
		testOIDCBrowserLogin(t, "oidc-discovery.example.com", "http://dummy-idp.default:8088/oidc/authorize")
	})

	t.Run("PrivateKeyJWT", func(t base.Test) {
		t.Apply(manifest("oidc", "private-key-jwt.yaml"))
		t.HTTPRouteAccepted("route-oidc-private-key-jwt", base.Namespace)
		testOIDCBrowserLogin(t, "oidc-private-key-jwt.example.com", "http://dummy-idp.default:8088/oidc/authorize")
	})

	t.Run("MissingClientSecret", func(t base.Test) {
		t.Apply(manifest("oidc", "missing-secret.yaml"))
		t.HTTPRouteAccepted("route-oidc-missing-secret", base.Namespace)
		// A policy that cannot be built rejects requests instead of letting them through.
		t.Send("oidc-missing-secret.example.com/private", base.Expect(http.StatusInternalServerError),
			curl.WithHeader("Accept", "text/html"))
	})
}

// testOIDCBrowserLogin runs the browser login flow against the dummy provider for a route on host.
func testOIDCBrowserLogin(t base.Test, host, authorizationEndpoint string) {
	t.Helper()
	// An unauthenticated browser navigation is sent to the provider.
	login := sendOIDC(t, host+"/private", http.StatusFound,
		curl.WithHeader("Accept", "text/html"))
	authorize, err := url.Parse(login.Header.Get("Location"))
	if err != nil {
		t.Fatalf("invalid authorization redirect: %v", err)
	}
	if got := authorize.Scheme + "://" + authorize.Host + authorize.Path; got != authorizationEndpoint {
		t.Fatalf("unexpected authorization endpoint %q", got)
	}
	query := authorize.Query()
	if got := query.Get("prompt"); got != "consent" {
		t.Fatalf("authorizationParams not sent: prompt=%q", got)
	}

	// The dummy provider accepts the nonce as the authorization code, standing in for the
	// provider's login page.
	callback := sendOIDC(t,
		host+"/oauth/callback?"+url.Values{
			"code":  {query.Get("nonce")},
			"state": {query.Get("state")},
		}.Encode(),
		http.StatusFound,
		curl.WithHeader("Cookie", cookieHeader(login)),
	)
	if got := callback.Header.Get("Location"); got != "/private" {
		t.Fatalf("callback redirected to %q, want the original request", got)
	}

	sendOIDC(t, host+"/private", http.StatusOK,
		curl.WithHeader("Cookie", cookieHeader(callback)))
	// Non-navigation requests without a session are rejected rather than redirected.
	sendOIDC(t, host+"/private", http.StatusUnauthorized,
		curl.WithHeader("Sec-Fetch-Mode", "cors"))
}

func sendOIDC(t base.Test, target string, status int, opts ...curl.Option) http.Response {
	t.Helper()
	host, path, _ := strings.Cut(target, "/")
	resp := base.BaseGateway.SendWithResponse(t, base.Expect(status),
		append([]curl.Option{curl.WithHostHeader(host), curl.WithPath(path)}, opts...)...)
	_ = resp.Body.Close()
	return resp
}

// cookieHeader returns the Cookie header a browser would send after receiving resp.
func cookieHeader(resp http.Response) string {
	var cookies []string
	for _, c := range resp.Cookies() {
		if c.Value != "" && c.MaxAge >= 0 {
			cookies = append(cookies, c.Name+"="+c.Value)
		}
	}
	return strings.Join(cookies, "; ")
}
