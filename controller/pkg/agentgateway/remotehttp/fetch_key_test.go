package remotehttp_test

import (
	"testing"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
)

func TestRequestKeyIncludesTransportSemantics(t *testing.T) {
	t.Parallel()

	strict := remotehttp.FetchTarget{
		URL: "https://issuer.example/jwks",
		Transport: remotehttp.TransportFingerprint{
			CABundleHash: "ca-a",
		},
	}
	hostname := remotehttp.FetchTarget{
		URL: "https://issuer.example/jwks",
		Transport: remotehttp.TransportFingerprint{
			Verification: agentgateway.InsecureTLSModeHostname,
			CABundleHash: "ca-a",
		},
	}
	differentCA := remotehttp.FetchTarget{
		URL: "https://issuer.example/jwks",
		Transport: remotehttp.TransportFingerprint{
			CABundleHash: "ca-b",
		},
	}

	if strict.Key() == hostname.Key() {
		t.Fatalf("expected hostname verification to produce a distinct request key")
	}
	if strict.Key() == differentCA.Key() {
		t.Fatalf("expected different CA bundles to produce a distinct request key")
	}
}

func TestRequestKeyPreservesVerificationFingerprintCompatibility(t *testing.T) {
	t.Parallel()

	url := "https://issuer.example/jwks"

	strict := remotehttp.FetchTarget{
		URL: url,
		Transport: remotehttp.TransportFingerprint{
			CABundleHash: "ca-a",
		},
	}
	hostname := remotehttp.FetchTarget{
		URL: url,
		Transport: remotehttp.TransportFingerprint{
			Verification: agentgateway.InsecureTLSModeHostname,
			CABundleHash: "ca-a",
		},
	}
	insecure := remotehttp.FetchTarget{
		URL: url,
		Transport: remotehttp.TransportFingerprint{
			Verification: agentgateway.InsecureTLSModeAll,
			CABundleHash: "ca-a",
		},
	}

	if strict.Key() != remotehttp.FetchKey("e3d906b06f588b422b6b382d625e070f9642c2afdb5797d1ce0f12c2b8fe8ad1") {
		t.Fatalf("strict verification fingerprint changed: %s", strict.Key())
	}
	if hostname.Key() != remotehttp.FetchKey("e87ac6c445ca5765c464dace139a702f32324ff57f3a4dd1e212c087a10c5639") {
		t.Fatalf("hostname verification fingerprint changed: %s", hostname.Key())
	}
	if insecure.Key() != remotehttp.FetchKey("3698988ca86642973e494bc25a7517e57294088173ba7b1e1bd2af0f91de216a") {
		t.Fatalf("insecure verification fingerprint changed: %s", insecure.Key())
	}
}

func TestRequestKeyPreservesPlainHTTPCompatibility(t *testing.T) {
	t.Parallel()

	request := remotehttp.FetchTarget{
		URL: "http://keycloak.default.svc.cluster.local:7080/realms/mcp/protocol/openid-connect/certs",
	}

	if request.Key() != remotehttp.FetchKey("8934a9b40d194d588c6a049a782dd1c45bd4821a7e8288210f373f4b89ce765a") {
		t.Fatalf("plain HTTP fingerprint changed: %s", request.Key())
	}
}

func TestRequestKeyDistinguishesByProxyURL(t *testing.T) {
	t.Parallel()

	noProxy := remotehttp.FetchTarget{URL: "https://issuer.example/jwks"}
	withProxy := remotehttp.FetchTarget{URL: "https://issuer.example/jwks", ProxyURL: "http://proxy:8080"}
	differentProxy := remotehttp.FetchTarget{URL: "https://issuer.example/jwks", ProxyURL: "http://other-proxy:3128"}

	if noProxy.Key() == withProxy.Key() {
		t.Fatalf("expected proxy URL to produce a distinct request key")
	}
	if withProxy.Key() == differentProxy.Key() {
		t.Fatalf("expected different proxy URLs to produce distinct request keys")
	}
}

func TestRequestKeyPreservesALPNOrder(t *testing.T) {
	t.Parallel()

	first := remotehttp.FetchTarget{
		URL: "https://issuer.example/jwks",
		Transport: remotehttp.TransportFingerprint{
			NextProtos: []string{"h2", "http/1.1"},
		},
	}
	second := remotehttp.FetchTarget{
		URL: "https://issuer.example/jwks",
		Transport: remotehttp.TransportFingerprint{
			NextProtos: []string{"http/1.1", "h2"},
		},
	}

	if first.Key() == second.Key() {
		t.Fatalf("expected ALPN order to produce a distinct request key")
	}
}
