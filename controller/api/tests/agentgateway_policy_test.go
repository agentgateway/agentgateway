package tests

import (
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"testing"
	"time"

	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/tmpl"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

func TestAttachments(t *testing.T) {
	type Attachments struct {
		Gateway    bool
		Port       bool
		Listener   bool
		Route      bool
		RouteRule  bool
		Backend    bool
		SubBackend bool
	}
	cases := []struct {
		name        string
		policy      string
		attachments Attachments
	}{
		{
			name: "frontend",
			policy: `frontend:
  tcp:
    keepalive: {}`,
			attachments: Attachments{
				Gateway:    true,
				Port:       false,
				Listener:   false,
				Route:      false,
				RouteRule:  false,
				Backend:    false,
				SubBackend: false,
			},
		},
		{
			name: "traffic",
			policy: `traffic:
  extProc:
    backendRef:
      name: ext-processor
      port: 80`,
			attachments: Attachments{
				Gateway:    true,
				Port:       false,
				Listener:   true,
				Route:      true,
				RouteRule:  true,
				Backend:    false,
				SubBackend: false,
			},
		},
		{
			name: "backend",
			policy: `backend:
  tls: {}`,
			attachments: Attachments{
				Gateway:    true,
				Port:       false,
				Listener:   true,
				Route:      true,
				RouteRule:  true,
				Backend:    true,
				SubBackend: true,
			},
		},
		{
			name: "backend-mcp",
			policy: `backend:
  mcp:
    authorization:
      action: Allow
      policy:
        matchExpressions:
        - "true"`,
			attachments: Attachments{
				Gateway:    true,
				Port:       false,
				Listener:   true,
				Route:      true,
				RouteRule:  true,
				Backend:    true,
				SubBackend: false,
			},
		},
		{
			name: "backend-activation",
			policy: `backend:
  activation:
    maxWait: 30s
    maxPendingRequests: 10`,
			attachments: Attachments{
				Gateway:    false,
				Port:       false,
				Listener:   false,
				Route:      true,
				RouteRule:  true,
				Backend:    false,
				SubBackend: false,
			},
		},
	}
	tm := `apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
spec:
  {{if .ref}}targetRefs{{else}}targetSelectors{{end}}:
  - group: {{.group}}
    kind: {{.kind}}
    {{with .sectionName}}sectionName: {{.}}{{end}}
  {{if .ref}}
    name: t1
  {{else}}
    matchLabels:
      app: foo
  {{end}}
  {{.policy|nindent 2}}
`
	v := NewAgentgatewayValidator(t)
	for _, tt := range cases {
		for _, ref := range []bool{true, false} {
			sn := "ref"
			if !ref {
				sn = "selector"
			}
			t.Run(tt.name+"/"+sn, func(t *testing.T) {
				eval := func(ty string, want bool) {
					t.Run(strings.ReplaceAll(ty, "/", "-"), func(t *testing.T) {
						p := strings.Split(ty, "/")
						inp := map[string]any{
							"group":  p[0],
							"kind":   p[1],
							"policy": tt.policy,
							"ref":    ref,
						}
						if len(p) > 2 {
							inp["sectionName"] = p[2]
						}
						res := tmpl.EvaluateOrFail(t, tm, inp)
						vv := v.ValidateCustomResourceYAML(res, nil)
						assert.Equal(t, want, vv == nil, fmt.Sprintf("result: %v", vv))
					})
				}
				eval("gateway.networking.k8s.io/Gateway", tt.attachments.Gateway)
				//eval("gateway.networking.k8s.io/Gateway", tt.attachments.Port)
				eval("gateway.networking.k8s.io/Gateway/sec1", tt.attachments.Listener)
				eval("gateway.networking.k8s.io/HTTPRoute", tt.attachments.Route)
				eval("gateway.networking.k8s.io/HTTPRoute/sec1", tt.attachments.RouteRule)
				eval("agentgateway.dev/AgentgatewayBackend", tt.attachments.Backend)
				eval("agentgateway.dev/AgentgatewayBackend/sec1", tt.attachments.SubBackend)
			})
		}
	}
}

func TestAzureManagedIdentityScopeValidation(t *testing.T) {
	const policy = `apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: azure-auth
spec:
  targetRefs:
  - group: gateway.networking.k8s.io
    kind: Gateway
    name: gateway
  backend:
    auth:
      azure:
        %s
        scopes:
        - scope-one
        %s
`

	tests := []struct {
		name       string
		credential string
		second     string
		wantError  bool
	}{
		{name: "managed identity with one scope", credential: "managedIdentity: {}"},
		{name: "managed identity with two scopes", credential: "managedIdentity: {}", second: "- scope-two", wantError: true},
		{name: "workload identity with two scopes", credential: "workloadIdentity: {}", second: "- scope-two"},
		{name: "implicit auth with two scopes", second: "- scope-two"},
	}

	validator := NewAgentgatewayValidator(t)
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			err := validator.ValidateCustomResourceYAML(
				fmt.Sprintf(policy, test.credential, test.second),
				nil,
			)
			if test.wantError {
				if err == nil || !strings.Contains(err.Error(), "managedIdentity supports exactly one scope") {
					t.Fatalf("expected managed identity scope validation error, got %v", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("expected policy to be valid, got %v", err)
			}
		})
	}
}

func TestDurationJSONRoundTrip(t *testing.T) {
	for _, tt := range []struct {
		in   time.Duration
		want string
	}{
		{0, "0s"},
		{time.Millisecond, "1ms"},
		{500 * time.Millisecond, "500ms"},
		{1500 * time.Millisecond, "1s500ms"},
		{90 * time.Second, "1m30s"},
		{2 * time.Minute, "2m0s"},
		{61500 * time.Millisecond, "1m1s500ms"},
		{100*time.Hour + time.Millisecond, "100h0m0s1ms"},
		{1500 * time.Microsecond, "1.5ms"},
		{-time.Second, "-1s"},
		{-1500 * time.Millisecond, "-1.5s"},
	} {
		b, err := json.Marshal(agentgateway.Duration{Duration: tt.in})
		assert.NoError(t, err)
		assert.Equal(t, string(b), strconv.Quote(tt.want))
		var got agentgateway.Duration
		assert.NoError(t, json.Unmarshal(b, &got))
		assert.Equal(t, got.Duration, tt.in)
	}

	policy := agentgateway.AgentgatewayPolicy{
		APIVersion: "agentgateway.dev/v1alpha1", Kind: "AgentgatewayPolicy",
		Name: "activation", Namespace: "default",
		Spec: agentgateway.AgentgatewayPolicySpec{
			TargetRefs: []agentgateway.LocalPolicyTargetReferenceWithSectionName{{
				Kind: "Service", Name: "scaled",
			}},
			Backend: &agentgateway.BackendPolicy{Activation: &agentgateway.BackendActivation{
				MaxWait:            agentgateway.Duration{Duration: 1500 * time.Millisecond},
				MaxPendingRequests: 7,
			}},
		},
	}
	b, err := json.Marshal(policy)
	assert.NoError(t, err)
	assert.Equal(t, strings.Contains(string(b), `"maxWait":"1s500ms"`), true)
	assert.NoError(t, NewAgentgatewayValidator(t).ValidateCustomResourceYAML(string(b), nil))
}
