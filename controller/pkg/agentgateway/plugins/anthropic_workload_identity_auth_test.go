package plugins

import (
	"testing"

	"google.golang.org/protobuf/proto"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

func TestTranslateAnthropicWorkloadIdentity(t *testing.T) {
	tests := []struct {
		name        string
		workspaceID *string
	}{
		{name: "with workspace", workspaceID: new("wrkspc_test")},
		{name: "without workspace"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			auth := &agentgateway.AnthropicWorkloadIdentityAuth{
				IdentityTokenFile: "/var/run/secrets/anthropic.com/token",
				FederationRuleID:  "fdrl_test",
				OrganizationID:    "00000000-0000-0000-0000-000000000000",
				ServiceAccountID:  "svac_test",
				WorkspaceID:       tt.workspaceID,
			}
			policy := &agentgateway.AgentgatewayPolicy{
				Namespace: "default",
				Spec: agentgateway.AgentgatewayPolicySpec{
					Backend: &agentgateway.BackendFull{
						Auth: &agentgateway.BackendAuth{AnthropicWorkloadIdentity: auth},
					},
				},
			}

			p, err := translateBackendAuth(oauthTestPolicyCtx(t), policy, "default/anthropic")
			if err != nil {
				t.Fatalf("translateBackendAuth() error = %v, want nil", err)
			}
			got := p.GetBackend().GetAuth().GetAnthropicWorkloadIdentity()
			want := &api.AnthropicWorkloadIdentity{
				IdentityTokenFile: "/var/run/secrets/anthropic.com/token",
				FederationRuleId:  "fdrl_test",
				OrganizationId:    "00000000-0000-0000-0000-000000000000",
				ServiceAccountId:  "svac_test",
				WorkspaceId:       tt.workspaceID,
			}
			if !proto.Equal(got, want) {
				t.Fatalf("translated anthropicWorkloadIdentity = %v, want %v", got, want)
			}
		})
	}
}

func TestModelBackendAuthCarriesAnthropicWorkloadIdentity(t *testing.T) {
	auth := &agentgateway.AnthropicWorkloadIdentityAuth{
		IdentityTokenFile: "/var/run/secrets/anthropic.com/token",
		FederationRuleID:  "fdrl_test",
		OrganizationID:    "org",
		ServiceAccountID:  "svac_test",
	}
	model := &agentgateway.ModelBackendAuth{AnthropicWorkloadIdentity: auth}
	if got := model.BackendAuth().AnthropicWorkloadIdentity; got != auth {
		t.Fatalf("BackendAuth().AnthropicWorkloadIdentity = %v, want %v", got, auth)
	}
}
