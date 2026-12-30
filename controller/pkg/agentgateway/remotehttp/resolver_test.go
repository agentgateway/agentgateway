package remotehttp_test

import (
	"crypto/tls"
	"testing"

	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/kube/krt"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/testutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestResolve(t *testing.T) {
	systemCAs := gwv1.WellKnownCACertificatesSystem

	tests := []struct {
		name                string
		inputs              []any
		backendRef          gwv1.BackendObjectReference
		defaultPort         string
		wantURL             string
		wantProxyURL        string
		wantTLSConfig       bool
		wantProxyTLSConfig  *tls.Config
		wantVerification    agentgateway.InsecureTLSMode
		wantServerName      string
		wantCABundleHash    bool
		wantVerifyConnCheck bool
	}{
		{
			name: "service uses default port and backend tls policy",
			inputs: []any{
				&gwv1.BackendTLSPolicy{
					Name: "oauth2-discovery-tls", Namespace: "default",
					Spec: gwv1.BackendTLSPolicySpec{
						TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Validation: gwv1.BackendTLSPolicyValidation{
							Hostname:                gwv1.PreciseHostname("oauth2-discovery.default.svc.cluster.local"),
							WellKnownCACertificates: new(systemCAs),
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
			},
			defaultPort:      "8443",
			wantURL:          "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantServerName:   "oauth2-discovery.default.svc.cluster.local",
		},
		{
			name: "backend prefers backend tls over policy and backend tls policy",
			inputs: []any{
				&agentgateway.AgentgatewayBackend{
					Name: "discovery-backend", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "dummy-idp.default", Port: 8443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{Sni: new(agentgateway.SNI("backend.example.com"))},
						},
					},
				},
				&agentgateway.AgentgatewayPolicy{
					Name: "backend-policy", Namespace: "default",
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(wellknown.AgentgatewayBackendGVK.Group),
							Kind:  gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind),
							Name:  gwv1.ObjectName("discovery-backend"),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{Sni: new(agentgateway.SNI("policy.example.com"))},
						},
					},
				},
				&gwv1.BackendTLSPolicy{
					Name: "backend-tls-policy", Namespace: "default",
					Spec: gwv1.BackendTLSPolicySpec{
						TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(wellknown.AgentgatewayBackendGVK.Group),
							Kind:  gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind),
							Name:  gwv1.ObjectName("discovery-backend"),
						}},
						Validation: gwv1.BackendTLSPolicyValidation{
							Hostname:                gwv1.PreciseHostname("backendtls.example.com"),
							WellKnownCACertificates: new(systemCAs),
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name:  gwv1.ObjectName("discovery-backend"),
				Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
				Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
			},
			wantURL:          "https://dummy-idp.default:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantServerName:   "backend.example.com",
		},
		{
			name: "service prefers exact section name policy match",
			inputs: []any{
				testService([]corev1.ServicePort{
					{Name: "http", Port: 8080},
					{Name: "https", Port: 8443},
				}),
				&agentgateway.AgentgatewayPolicy{
					Name:              "whole-service",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(20, 0),
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{Sni: new(agentgateway.SNI("whole.example.com"))},
						},
					},
				},
				&agentgateway.AgentgatewayPolicy{
					Name:              "port-specific",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(10, 0),
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group:       gwv1.Group(""),
							Kind:        gwv1.Kind("Service"),
							Name:        gwv1.ObjectName("oauth2-discovery"),
							SectionName: new(gwv1.SectionName("8443")),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{Sni: new(agentgateway.SNI("port.example.com"))},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
				Port: new(gwv1.PortNumber(8443)),
			},
			wantURL:          "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantServerName:   "port.example.com",
		},
		{
			name: "service port policy without tls does not hide service policy with tls",
			inputs: []any{
				testService([]corev1.ServicePort{
					{Name: "https", Port: 8443},
				}),
				&agentgateway.AgentgatewayPolicy{
					Name:              "whole-service-tls",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(20, 0),
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{Sni: new(agentgateway.SNI("whole.example.com"))},
						},
					},
				},
				&agentgateway.AgentgatewayPolicy{
					Name:              "port-specific-http",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(10, 0),
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group:       gwv1.Group(""),
							Kind:        gwv1.Kind("Service"),
							Name:        gwv1.ObjectName("oauth2-discovery"),
							SectionName: new(gwv1.SectionName("8443")),
						}},
						Backend: &agentgateway.BackendPolicy{
							HTTP: &agentgateway.BackendHTTP{},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
				Port: new(gwv1.PortNumber(8443)),
			},
			wantURL:          "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantServerName:   "whole.example.com",
		},
		{
			name: "service backend tls policy supports named port section match",
			inputs: []any{
				testService([]corev1.ServicePort{
					{Name: "http", Port: 8080},
					{Name: "https", Port: 8443},
				}),
				&gwv1.BackendTLSPolicy{
					Name:              "whole-service",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(20, 0),
					Spec: gwv1.BackendTLSPolicySpec{
						TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Validation: gwv1.BackendTLSPolicyValidation{
							Hostname:                gwv1.PreciseHostname("whole.example.com"),
							WellKnownCACertificates: new(systemCAs),
						},
					},
				},
				&gwv1.BackendTLSPolicy{
					Name:              "port-specific",
					Namespace:         "default",
					CreationTimestamp: metav1.Unix(10, 0),
					Spec: gwv1.BackendTLSPolicySpec{
						TargetRefs: []gwv1.LocalPolicyTargetReferenceWithSectionName{{
							Group:       gwv1.Group(""),
							Kind:        gwv1.Kind("Service"),
							Name:        gwv1.ObjectName("oauth2-discovery"),
							SectionName: new(gwv1.SectionName("https")),
						}},
						Validation: gwv1.BackendTLSPolicyValidation{
							Hostname:                gwv1.PreciseHostname("port.example.com"),
							WellKnownCACertificates: new(systemCAs),
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
				Port: new(gwv1.PortNumber(8443)),
			},
			wantURL:          "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantServerName:   "port.example.com",
		},
		{
			name: "backend tls hostname mode preserves custom verification",
			inputs: []any{
				&agentgateway.AgentgatewayPolicy{
					Name: "backend-policy", Namespace: "default",
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{
								InsecureSkipVerify: new(agentgateway.InsecureTLSModeHostname),
								Sni:                new(agentgateway.SNI("oauth2-discovery.default.svc.cluster.local")),
							},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
				Port: new(gwv1.PortNumber(8443)),
			},
			wantURL:             "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:       true,
			wantVerification:    agentgateway.InsecureTLSModeHostname,
			wantServerName:      "oauth2-discovery.default.svc.cluster.local",
			wantVerifyConnCheck: true,
		},
		{
			name: "backend with tunnel proxy resolves proxy URL",
			inputs: []any{
				&agentgateway.AgentgatewayBackend{
					Name: "idp-jwks", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "idp.example.com", Port: 443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{},
							Tunnel: &agentgateway.BackendTunnel{
								BackendRef: &gwv1.BackendObjectReference{
									Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
									Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
									Name:  gwv1.ObjectName("corporate-proxy"),
								},
							},
						},
					},
				},
				&agentgateway.AgentgatewayBackend{
					Name: "corporate-proxy", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "proxy.internal.example.com", Port: 8080},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name:  gwv1.ObjectName("idp-jwks"),
				Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
				Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
			},
			wantURL:       "https://idp.example.com:443/",
			wantProxyURL:  "http://proxy.internal.example.com:8080",
			wantTLSConfig: true,
		},
		{
			name: "backend with inline tunnel proxy URL",
			inputs: []any{
				&agentgateway.AgentgatewayBackend{
					Name: "idp-jwks", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "idp.example.com", Port: 443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{
								InsecureSkipVerify: new(agentgateway.InsecureTLSModeAll),
								Sni:                new(agentgateway.SNI("idp.internal")),
							},
							Tunnel: &agentgateway.BackendTunnel{
								URL: new("https://proxy.internal.example.com:8443"),
							},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name:  gwv1.ObjectName("idp-jwks"),
				Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
				Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
			},
			wantURL:       "https://idp.example.com:443/",
			wantProxyURL:  "https://proxy.internal.example.com:8443",
			wantTLSConfig: true,
			wantProxyTLSConfig: &tls.Config{
				MinVersion: tls.VersionTLS12,
				ServerName: "proxy.internal.example.com",
			},
			wantVerification: agentgateway.InsecureTLSModeAll,
			wantServerName:   "idp.internal",
		},
		{
			name: "backend with inline tunnel proxy URL using an IPv6 literal and default port",
			inputs: []any{
				&agentgateway.AgentgatewayBackend{
					Name: "idp-jwks", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "idp.example.com", Port: 443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{
								InsecureSkipVerify: new(agentgateway.InsecureTLSModeAll),
								Sni:                new(agentgateway.SNI("idp.internal")),
							},
							Tunnel: &agentgateway.BackendTunnel{
								URL: new("https://[2001:db8::1]"),
							},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name:  gwv1.ObjectName("idp-jwks"),
				Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
				Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
			},
			wantURL:       "https://idp.example.com:443/",
			wantProxyURL:  "https://[2001:db8::1]:443",
			wantTLSConfig: true,
			wantProxyTLSConfig: &tls.Config{
				MinVersion: tls.VersionTLS12,
				ServerName: "2001:db8::1",
			},
			wantVerification: agentgateway.InsecureTLSModeAll,
			wantServerName:   "idp.internal",
		},
		{
			name: "backend with tunnel proxy resolves proxy TLS when proxy backend has TLS policy",
			inputs: []any{
				&agentgateway.AgentgatewayBackend{
					Name: "idp-jwks", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "idp.example.com", Port: 443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{},
							Tunnel: &agentgateway.BackendTunnel{
								BackendRef: &gwv1.BackendObjectReference{
									Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
									Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
									Name:  gwv1.ObjectName("tls-proxy"),
								},
							},
						},
					},
				},
				&agentgateway.AgentgatewayBackend{
					Name: "tls-proxy", Namespace: "default",
					Spec: agentgateway.AgentgatewayBackendSpec{
						Static: &agentgateway.StaticBackend{Host: "proxy.internal.example.com", Port: 8443},
						Policies: &agentgateway.BackendFull{
							TLS: &agentgateway.BackendTLS{
								InsecureSkipVerify: new(agentgateway.InsecureTLSModeAll),
							},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name:  gwv1.ObjectName("idp-jwks"),
				Group: new(gwv1.Group(wellknown.AgentgatewayBackendGVK.Group)),
				Kind:  new(gwv1.Kind(wellknown.AgentgatewayBackendGVK.Kind)),
			},
			wantURL:       "https://idp.example.com:443/",
			wantProxyURL:  "https://proxy.internal.example.com:8443",
			wantTLSConfig: true,
			wantProxyTLSConfig: &tls.Config{
				InsecureSkipVerify: true, //nolint:gosec // test only
				MinVersion:         tls.VersionTLS12,
			},
		},
		{
			name: "service hashes ca bundle into resolved transport",
			inputs: []any{
				testService([]corev1.ServicePort{{Name: "https", Port: 8443}}),
				&corev1.ConfigMap{
					Name: "ca", Namespace: "default",
					Data: map[string]string{
						"ca.crt": "-----BEGIN CERTIFICATE-----\nMIIFfDCCA2SgAwIBAgIUOBEwNkgGCBk5gTlks4MgZjBwcB0wDQYJKoZIhvcNAQEL\nBQAwKzEpMCcGA1UEAwwgZHVtbXktaWRwLmRlZmF1bHQsTz1rZ2F0ZXdheS5kZXYw\nHhcNMjUxMjEyMjIyNTAyWhcNMzUxMjEwMjIyNTAyWjArMSkwJwYDVQQDDCBkdW1t\neS1pZHAuZGVmYXVsdCxPPWtnYXRld2F5LmRldjCCAiIwDQYJKoZIhvcNAQEBBQAD\nggIPADCCAgoCggIBAKPDXO2JEDlruWLQACZqQyFoJTw9dUpay+QcVrgnDv8ULM9F\nwSVpIgiT7/reqfWQsyWH8bhyZ60SD2v6BqRdvU8d5G7Lzjjiv7D1kRmdoM05rHeW\nrFWrMsd3tTVYIdkDwsOqb/4/3YXhzZstI8N9I9mqQFfR0Oahjwub1fQqGkU4AldO\nWGTgsllI0ZDV8IDuARlOQ8ZysxL2axxXJ4Io4eDMZ6uwbeW5JXv/ajLz3Gx9vpWf\nLlfPHCB4/Z+EErw/g55PEM8ftvK5ijT2+QPULSdrkO/YjByV9IPNjYou9JEcI1KP\nQ2q4VcjQV83dcRFDw11o6MhOicVNwdTFBia6aStpxU/fsYaoaPiK0OWOZ3SjtoNV\nPT17geh5kX+4eTmzdC/9hFh+qncyzfHdomBFQlamQ5Pzg3ngLoNm5Iyk/OuUgLg8\nsgYf7coYDygzzagxxpTRS7VyfwqLlMaRbqBUrX9IHVpn17CqtsrI1ihadv9q4wc3\nMxt2rdT1GfpE7yCB/NrAzCe2ZVWkNkX8Zb0taD79r/daOBgakHf9L/EqYTsgGO3s\nXiF7G3lbRpLwOKHiHP9YbQCdoh8Y3qzGi9DLlmDIaQShtJPUmCb7u7kL9bW2SPRL\n+zH2ZY5258CZWndAGe06wQVgLv0aI7kre+Sf1YfZxRbzE595TBWQO/RRT3I7AgMB\nAAGjgZcwgZQwHQYDVR0OBBYEFAIkfyn6riDFT/LhatXG1uS5u8HKMB8GA1UdIwQY\nMBaAFAIkfyn6riDFT/LhatXG1uS5u8HKMA8GA1UdEwEB/wQFMAMBAf8wQQYDVR0R\nBDowOIIRZHVtbXktaWRwLmRlZmF1bHSCI2R1bW15LWlkcC5kZWZhdWx0LnN2Yy5j\nbHVzdGVyLmxvY2FsMA0GCSqGSIb3DQEBCwUAA4ICAQAxzxHhT9uvTBHKeu+7zOdU\nA+rju5gPjeItds3r2YdHqqjidkK53qWnvrqteoguT8lxGXaSL0QzL3l9eFp80BIP\n8MmlI+zs8Q/cO9gCeEf+3ul+nx2YzF33W/PNahHfLDbLIFDoQMkhTyemEh1GEqmm\n6frHgO2OgdIO6jyIF0GN0SFvCW6J32k3teRsN2OLRQCuCftJ/Q2dwuXZfmx0sf0R\nHz7JNBdH9U8iCYhSefd3VWCro2sPB3XT7evH9+orFikvbb5fggo4WGjvc7CPKlMj\n59PGlloJCUP9FIhR5/oot6yH9NsdOzDWY51makMhE4nq/ET8omaawSCclTE8mDWk\n+s/8MBQkk6T72zaVX6Eqnb0RatIHkr9C6zfy/ZE4E5A6Lw+EwdGPaXg5pCBO0miM\njImoFyNvXEGWY3w6AX8ho1L27ZiTApMTc2fYUYCy4QP+MDjEp1+yFrjFSFpUhF0Z\n+Tl37cUWZcm4nUxEcu/pfedKyliR2yKBfi3jg7cDzVB86tSHzIvPgxpl2ivEEb0E\nohncCC1Z//SKb7QFs1Obry3hIIBpEyVVvGB580AdxgLY9nhrvv/6gw01JtEPXczV\n1BTCWIUc6WafBlAiWrm3tR36kaRn2RrIlCAFrMznQMafCfMLCTWsYudkrabl7W9n\nyamda6yFfH9bkPO+XBK3lQ==\n-----END CERTIFICATE-----\n",
					},
				},
				&agentgateway.AgentgatewayPolicy{
					Name: "backend-policy", Namespace: "default",
					Spec: agentgateway.AgentgatewayPolicySpec{
						TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
							Group: gwv1.Group(""),
							Kind:  gwv1.Kind("Service"),
							Name:  gwv1.ObjectName("oauth2-discovery"),
						}},
						Backend: &agentgateway.BackendPolicy{
							TLS: &agentgateway.BackendTLS{
								CACertificateRefs: []agentgateway.LocalCACertificateRef{{Name: "ca"}},
							},
						},
					},
				},
			},
			backendRef: gwv1.BackendObjectReference{
				Name: gwv1.ObjectName("oauth2-discovery"),
				Kind: new(gwv1.Kind("Service")),
				Port: new(gwv1.PortNumber(8443)),
			},
			wantURL:          "https://oauth2-discovery.default.svc.cluster.local:8443/",
			wantTLSConfig:    true,
			wantVerification: "",
			wantCABundleHash: true,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := testutils.BuildMockPolicyContext(t, tt.inputs)
			resolver := testutils.BuildRemoteHTTPResolver(ctx.Collections)

			resolved, err := resolver.Resolve(ctx.Krt, remotehttp.ResolveInput{
				ParentName:       "gw-policy",
				DefaultNamespace: "default",
				BackendRef:       &tt.backendRef,
				Path:             "/",
				DefaultPort:      tt.defaultPort,
			})
			require.NoError(t, err)
			require.NotNil(t, resolved)
			require.Equal(t, tt.wantURL, resolved.Target.URL)
			require.Equal(t, tt.wantProxyURL, resolved.Target.ProxyURL)
			if !tt.wantTLSConfig {
				require.Nil(t, resolved.TLSConfig)
				return
			}

			require.Equal(t, tt.wantVerification, resolved.Target.Transport.Verification)
			require.Equal(t, tt.wantServerName, resolved.Target.Transport.ServerName)
			require.Equal(t, tt.wantCABundleHash, resolved.Target.Transport.CABundleHash != "")
			require.NotNil(t, resolved.TLSConfig)
			require.Equal(t, tt.wantServerName, resolved.TLSConfig.ServerName)
			require.Equal(t, tt.wantVerifyConnCheck, resolved.TLSConfig.VerifyConnection != nil)
			require.Equal(t, tt.wantProxyTLSConfig, resolved.ProxyTLSConfig)
			if tt.wantProxyTLSConfig != nil {
				require.Equal(t, tt.wantProxyTLSConfig.ServerName, resolved.Target.ProxyTransport.ServerName)
			}
		})
	}
}

func TestResolveWithAdditionalBackendResolver(t *testing.T) {
	ctx := testutils.BuildMockPolicyContext(t, nil)
	backendGK := schema.GroupKind{Group: "example.io", Kind: "ExampleBackend"}
	group := new(gwv1.Group(backendGK.Group))
	kind := new(gwv1.Kind(backendGK.Kind))
	resolver := remotehttp.NewResolver(remotehttp.Inputs{
		ConfigMaps: ctx.Collections.ConfigMaps,
		Services:   ctx.Collections.Services,
		BackendResolvers: map[schema.GroupKind]remotehttp.BackendResolver{
			backendGK: func(_ krt.HandlerContext, nn types.NamespacedName) (*remotehttp.ResolvedBackend, bool, error) {
				require.Equal(t, types.NamespacedName{Namespace: "default", Name: "custom"}, nn)
				return &remotehttp.ResolvedBackend{
					Static: &agentgateway.StaticBackend{
						Host: "custom.example.com",
						Port: 8443,
					},
				}, true, nil
			},
		},
	})

	resolved, err := resolver.Resolve(ctx.Krt, remotehttp.ResolveInput{
		ParentName:       "policy",
		DefaultNamespace: "default",
		BackendRef: &gwv1.BackendObjectReference{
			Group: group,
			Kind:  kind,
			Name:  "custom",
		},
		Path: "/oauth2/v3/certs",
	})

	require.NoError(t, err)
	require.Equal(t, "http://custom.example.com:8443/oauth2/v3/certs", resolved.Target.URL)
}

func TestResolveURLValidation(t *testing.T) {
	ctx := testutils.BuildMockPolicyContext(t, nil)
	resolver := remotehttp.NewResolver(remotehttp.Inputs{})

	for _, tt := range []struct {
		name    string
		url     string
		wantErr string
	}{
		{name: "valid", url: "https://issuer.example/jwks"},
		{name: "missing host", url: "https:///jwks", wantErr: "url must include a host"},
		{name: "unsupported scheme", url: "ftp://issuer.example/jwks", wantErr: "unsupported URL scheme"},
		{name: "invalid port", url: "https://issuer.example:70000/jwks", wantErr: "invalid URL port"},
		{name: "userinfo", url: "https://user@issuer.example/jwks", wantErr: "url must not include userinfo"},
		{name: "query", url: "https://issuer.example/jwks?tenant=one", wantErr: "url must not include a query"},
		{name: "empty query", url: "https://issuer.example/jwks?", wantErr: "url must not include a query"},
		{name: "fragment", url: "https://issuer.example/jwks#keys", wantErr: "url must not include a fragment"},
	} {
		t.Run(tt.name, func(t *testing.T) {
			resolved, err := resolver.Resolve(ctx.Krt, remotehttp.ResolveInput{URL: &tt.url})
			if tt.wantErr != "" {
				require.ErrorContains(t, err, tt.wantErr)
				require.Nil(t, resolved)
				return
			}
			require.NoError(t, err)
			require.Equal(t, tt.url, resolved.Target.URL)
		})
	}
}

func testService(ports []corev1.ServicePort) *corev1.Service {
	return &corev1.Service{
		Name:      "oauth2-discovery",
		Namespace: "default",
		Spec: corev1.ServiceSpec{
			Ports: ports,
		},
	}
}
