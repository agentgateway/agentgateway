package agentgateway

import (
	"encoding/json"
	"math"
	"reflect"
	"strings"
	"testing"

	"istio.io/istio/pkg/ptr"
	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/tmpl"
	"sigs.k8s.io/yaml"

	apitests "github.com/agentgateway/agentgateway/controller/api/tests"
)

// frontendConnectionFields are the Frontend policy fields resolved at the bind
// (gateway-or-port) level by the data plane's frontend_policies path. They may
// only target a Gateway or a port, never a listener (sectionName).
//
// frontendObservabilityFields are resolved per-listener by the data plane's
// listener_frontend_policies path, so they may additionally target a listener.
//
// Both sets are mirrored in the AgentgatewayPolicySpec CEL validation. When a
// new Frontend field is added, classify it here AND update the connection/L4
// XValidation rule in agentgateway_policy_types.go if the new field must not be
// listener-scoped. TestFrontendFieldsAreClassified fails until that is done.
var (
	frontendConnectionFields = map[string]struct{}{
		"tcp":                  {},
		"networkAuthorization": {},
		"tls":                  {},
		"http":                 {},
		"proxyProtocol":        {},
		"connect":              {},
	}
	frontendObservabilityFields = map[string]struct{}{
		"accessLog": {},
		"tracing":   {},
		"metrics":   {},
	}
)

// TestFrontendFieldsAreClassified guards the CEL rules that decide which
// frontend policies may target a listener (sectionName). Every field on the
// Frontend struct must be classified as either a connection/L4 field (no
// sectionName) or an observability field (sectionName allowed). A newly added,
// unclassified field fails this test so the author cannot silently grant it
// listener targeting that the data plane does not honor.
func TestFrontendFieldsAreClassified(t *testing.T) {
	for field := range reflect.TypeFor[Frontend]().Fields() {
		name, _, _ := strings.Cut(field.Tag.Get("json"), ",")
		if name == "" || name == "-" {
			continue
		}
		_, isConn := frontendConnectionFields[name]
		_, isObs := frontendObservabilityFields[name]
		switch {
		case isConn && isObs:
			t.Errorf("Frontend field %q is classified as both connection and observability", name)
		case !isConn && !isObs:
			t.Errorf("Frontend field %q is not classified; add it to frontendConnectionFields or "+
				"frontendObservabilityFields and update the AgentgatewayPolicySpec CEL rules accordingly", name)
		}
	}
}

// TestFrontendConnectionFieldTargeting exercises the CEL rules that decide which
// frontend policies may target a listener (sectionName). Every field in
// frontendConnectionFields is resolved at the bind (gateway-or-port) level, so it
// must accept a `port` target but reject a listener (sectionName). It drives off
// frontendConnectionFields directly, and requires a minimal valid body for every
// entry, so a newly added connection field cannot be left unexercised.
func TestFrontendConnectionFieldTargeting(t *testing.T) {
	// Minimal valid body for each connection/L4 frontend field.
	bodies := map[string]string{
		"tcp":                  "tcp:\n  keepalive:\n    retries: 5",
		"networkAuthorization": "networkAuthorization:\n  policy:\n    matchExpressions:\n    - \"true\"",
		"tls":                  "tls:\n  handshakeTimeout: 15s",
		"http":                 "http:\n  http1MaxHeaders: 100",
		"proxyProtocol":        "proxyProtocol: {}",
		"connect":              "connect:\n  mode: Tunnel",
	}
	tm := `apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: t
spec:
  targetRefs:
  - group: gateway.networking.k8s.io
    kind: Gateway
    name: t1
    {{if .port}}port: 8080{{else}}sectionName: https{{end}}
  frontend:
    {{.body|nindent 4}}
`
	v := apitests.NewAgentgatewayValidator(t)
	for name := range frontendConnectionFields {
		body, ok := bodies[name]
		if !ok {
			t.Fatalf("connection field %q has no test body; add a minimal valid body to exercise its port/listener targeting", name)
		}
		t.Run(name, func(t *testing.T) {
			// port targeting is allowed.
			res := tmpl.EvaluateOrFail(t, tm, map[string]any{"body": body, "port": true})
			assert.NoError(t, v.ValidateCustomResourceYAML(res, nil))
			// listener (sectionName) targeting is rejected.
			res = tmpl.EvaluateOrFail(t, tm, map[string]any{"body": body, "port": false})
			if err := v.ValidateCustomResourceYAML(res, nil); err == nil {
				t.Fatalf("expected listener targeting of frontend.%s to be rejected", name)
			}
		})
	}
}

func TestByteSizeInvalidJSONDecodesAsUnset(t *testing.T) {
	var b ByteSize
	if err := json.Unmarshal([]byte(`"not-a-quantity"`), &b); err != nil {
		t.Fatalf("UnmarshalJSON() error = %v", err)
	}
	if b.Value != nil {
		t.Fatalf("Value = %v, want nil", b.Value)
	}
	if got := b.ClampedValue(); got != nil {
		t.Fatalf("ByteSize = %v, want nil", got)
	}
}

func TestFrontendHTTPInvalidByteSizeDecodesAsUnsetValue(t *testing.T) {
	var http FrontendHTTP
	if err := json.Unmarshal([]byte(`{
		"maxBufferSize": "not-a-quantity",
		"http2WindowSize": "64Ki"
	}`), &http); err != nil {
		t.Fatalf("UnmarshalJSON() error = %v", err)
	}

	if http.MaxBufferSize == nil {
		t.Fatal("MaxBufferSize pointer = nil, want allocated ByteSize")
	}
	if http.MaxBufferSize.Value != nil {
		t.Fatalf("MaxBufferSize.Value = %v, want nil", http.MaxBufferSize.Value)
	}
	if http.MaxBufferSize.ClampedValue() != nil {
		t.Fatalf("MaxBufferSize.ClampedValue() = %v, want nil", http.MaxBufferSize.Value)
	}
	if http.HTTP2WindowSize == nil || http.HTTP2WindowSize.Value == nil {
		t.Fatal("HTTP2WindowSize = unset, want parsed quantity")
	}
	got := http.HTTP2WindowSize.ClampedValue()
	if got == nil || *got != 65536 {
		t.Fatalf("HTTP2WindowSize = %v, want 65536", got)
	}
}

func TestAzureManagedIdentityJSONPreservesFlatFields(t *testing.T) {
	want := `{"managedIdentity":{"clientId":"client-id","objectId":"object-id","resourceId":"resource-id"}}`
	var auth AzureAuth
	if err := json.Unmarshal([]byte(want), &auth); err != nil {
		t.Fatalf("Unmarshal() error = %v", err)
	}

	got, err := json.Marshal(auth)
	if err != nil {
		t.Fatalf("Marshal() error = %v", err)
	}
	if string(got) != want {
		t.Fatalf("Marshal() = %s, want %s", got, want)
	}
}

func TestAzureManagedIdentityEmptyJSON(t *testing.T) {
	var auth AzureAuth
	if err := json.Unmarshal([]byte(`{"managedIdentity":{}}`), &auth); err != nil {
		t.Fatalf("Unmarshal() error = %v", err)
	}

	got, err := json.Marshal(auth)
	if err != nil {
		t.Fatalf("Marshal() error = %v", err)
	}
	want := `{"managedIdentity":{}}`
	if string(got) != want {
		t.Fatalf("Marshal() = %s, want %s", got, want)
	}
}

func TestByteSizeYAMLDecodeClampedValue(t *testing.T) {
	type holder struct {
		Size *ByteSize `json:"size,omitempty"`
	}

	tests := []struct {
		name string
		in   string
		want *uint32
	}{
		{
			name: "missing",
			in:   `{}`,
			want: nil,
		},
		{
			name: "null",
			in:   `size: null`,
			want: nil,
		},
		{
			name: "invalid",
			in:   `size: not-a-quantity`,
			want: nil,
		},
		{
			name: "quantity string",
			in:   `size: 64Ki`,
			want: new(uint32(65536)),
		},
		{
			name: "integer",
			in:   `size: 1024`,
			want: new(uint32(1024)),
		},
		{
			name: "negative",
			in:   `size: -1`,
			want: new(uint32(0)),
		},
		{
			name: "too large",
			in:   `size: 5Gi`,
			want: new(uint32(math.MaxUint32)),
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			var h holder
			if err := yaml.Unmarshal([]byte(tt.in), &h); err != nil {
				t.Fatalf("Unmarshal() error = %v", err)
			}

			got := h.Size.ClampedValue()
			if !ptr.Equal(got, tt.want) {
				t.Fatalf("ClampedValue() = %v, want %v", got, tt.want)
			}
		})
	}
}

func TestExtAuthStatusOnErrorValidation(t *testing.T) {
	v := apitests.NewAgentgatewayValidator(t)
	cases := []struct {
		name      string
		extAuth   string
		wantError string
	}{
		{
			name: "valid fail closed with 503",
			extAuth: `failureMode: FailClosed
statusOnError: 503`,
		},
		{
			name:    "valid default failure mode with 503",
			extAuth: `statusOnError: 503`,
		},
		{
			name:    "valid lower bound 400",
			extAuth: `statusOnError: 400`,
		},
		{
			name:    "valid upper bound 599",
			extAuth: `statusOnError: 599`,
		},
		{
			name: "reject fail open with statusOnError",
			extAuth: `failureMode: FailOpen
statusOnError: 503`,
			wantError: "statusOnError cannot be set when failureMode is FailOpen",
		},
		{
			name:      "reject status below 400",
			extAuth:   `statusOnError: 200`,
			wantError: "should be greater than or equal to 400",
		},
		{
			name:      "reject status above 599",
			extAuth:   `statusOnError: 600`,
			wantError: "should be less than or equal to 599",
		},
	}

	tm := `apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: extauth-test
spec:
  targetRefs:
  - group: gateway.networking.k8s.io
    kind: Gateway
    name: gw
  traffic:
    extAuth:
      backendRef:
        name: auth
        port: 8080
      http: {}
      {{.extAuth|nindent 6}}
`
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			y := tmpl.MustEvaluate(tm, map[string]any{"extAuth": tc.extAuth})
			err := v.ValidateCustomResourceYAML(y, nil)
			if tc.wantError == "" {
				assert.NoError(t, err)
			} else {
				assert.Error(t, err)
				assert.Equal(t, strings.Contains(err.Error(), tc.wantError), true)
			}
		})
	}
}
