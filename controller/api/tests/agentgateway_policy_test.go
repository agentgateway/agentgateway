package tests

import (
	"fmt"
	"strings"
	"testing"

	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/tmpl"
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

func TestWebhookGuardScopeValidation(t *testing.T) {
	const policy = `apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: webhook-scope
spec:
  targetRefs:
  - group: gateway.networking.k8s.io
    kind: Gateway
    name: gateway
  backend:
    ai:
      promptGuard:
        %s:
        - scope: [%s]
          webhook:
            backendRef:
              name: webhook
              port: 8000
`

	tests := []struct {
		phase string
		scope string
		valid bool
	}{
		{phase: "request", scope: "SystemPrompt, Messages", valid: true},
		{phase: "request", scope: "SystemPrompt, Messages, ToolInput", valid: true},
		{phase: "request", scope: "Messages, ToolInput"},
		{phase: "request", scope: "SystemPrompt, Messages, ToolOutput"},
		{phase: "response", scope: "Messages", valid: true},
		{phase: "response", scope: "Messages, ToolInput", valid: true},
		{phase: "response", scope: "ToolInput"},
		{phase: "response", scope: "Messages, ToolOutput"},
	}

	validator := NewAgentgatewayValidator(t)
	for _, test := range tests {
		t.Run(test.phase+" "+test.scope, func(t *testing.T) {
			err := validator.ValidateCustomResourceYAML(fmt.Sprintf(policy, test.phase, test.scope), nil)
			if test.valid && err != nil {
				t.Fatalf("expected policy to be valid, got %v", err)
			}
			if !test.valid && (err == nil || !strings.Contains(err.Error(), "can only add ToolInput")) {
				t.Fatalf("expected webhook scope validation error, got %v", err)
			}
		})
	}
}
