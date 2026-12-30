package agentgatewaybackend_test

import (
	"fmt"
	"strings"
	"testing"

	"google.golang.org/protobuf/proto"
	"istio.io/istio/pkg/slices"
	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/util/protomarshal"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"
	"sigs.k8s.io/yaml"

	"github.com/agentgateway/agentgateway/api"
	apiannotations "github.com/agentgateway/agentgateway/controller/api/annotations"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/testutils"
	agentgatewaybackend "github.com/agentgateway/agentgateway/controller/pkg/syncer/backend"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestBuildMCP(t *testing.T) {
	tests := []struct {
		name          string
		backend       *agentgateway.AgentgatewayBackend
		expectError   bool
		errorContains string
		// partial compares golden output even when an error is expected.
		partial bool
		inputs  []any
		// references are the expected BuildAgwBackendReferences keys, checked when set.
		references []string
	}{
		{
			name: "Static MCPBackend target backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "static-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Name: "static-target",
								Static: &agentgateway.McpTarget{
									Host:     shortStringPtr("mcp-server.example.com"),
									Port:     8080,
									Path:     new("override-sse"),
									Protocol: new(agentgateway.MCPProtocolSSE),
								},
							},
						},
					},
				},
			},
		},
		{
			name: "Static MCPBackend target with invalid condition",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "static-mcp-backend-invalid-condition",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Name:      "static-target",
								Condition: new(agentgateway.CELExpression(`request.headers["x-team"] ==`)),
								Static: &agentgateway.McpTarget{
									Host: shortStringPtr("mcp-server.example.com"),
									Port: 8080,
								},
							},
						},
					},
				},
			},
			expectError:   true,
			errorContains: `MCP target condition is not a valid CEL expression: request.headers["x-team"] ==`,
		},
		{
			name: "Static MCPBackend backend with prefixMode Never",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "never-prefix-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						PrefixMode: agentgateway.PrefixNever,
						Targets: []agentgateway.McpTargetSelector{
							{
								Name: "static-target",
								Static: &agentgateway.McpTarget{
									Host: shortStringPtr("mcp-server.example.com"),
									Port: 8080,
								},
							},
						},
					},
				},
			},
		},
		{
			name: "Service selector MCPBackend backend - same namespace",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server",
										},
									},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPService("test-ns", "mcp-service", "app=mcp-server")},
		},
		{
			name: "Namespace selector MCPBackend backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "namespace-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Namespace: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"environment": "production",
										},
									},
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"type": "mcp",
										},
									},
								},
							},
						},
					},
				},
			},
			references: []string{
				"AgentgatewayBackend/test-ns/namespace-mcp-backend/AgentgatewayBackend/test-ns/namespace-mcp-backend/Service/prod-ns/prod",
			},
			inputs: append(
				append(createMockMultipleNamespaceServices(), createMockNamespaceCollectionWithLabels()...),
				mcpServiceGrant("prod-ns"),
			),
		},
		{
			name: "Namespace selector MCPBackend backend - no ReferenceGrant",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "namespace-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Namespace: &metav1.LabelSelector{},
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"type": "mcp",
										},
									},
								},
							},
						},
					},
				},
			},
			// Ungranted prod-ns and dev-ns matches get no edge.
			references: []string{
				"AgentgatewayBackend/test-ns/namespace-mcp-backend/AgentgatewayBackend/test-ns/namespace-mcp-backend/Service/test-ns/test",
			},
			inputs: append(createMockMultipleNamespaceServices(), createMockNamespaceCollectionWithLabels()...),
		},
		{
			name: "Service selector MCPBackend backend - agentgateway.dev appProtocol",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server",
										},
									},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPServiceWithProtocol("test-ns", "mcp-service", "app=mcp-server", "agentgateway.dev/mcp")},
		},
		{
			name: "Service selector MCPBackend backend - legacy annotation path",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend-legacy",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server-legacy",
										},
									},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPServiceWithLegacyAnnotation("test-ns", "mcp-service-legacy", "app=mcp-server-legacy", "/legacy/mcp/path")},
		},
		{
			name: "Service selector MCPBackend backend - new annotation takes precedence",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend-precedence",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server-both",
										},
									},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPServiceWithBothAnnotations("test-ns", "mcp-service-both", "app=mcp-server-both", "/new/path", "/legacy/path")},
		},
		{
			name: "Service selector MCPBackend backend - target name annotation",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend-target-name",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server-target-name",
										},
									},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPServiceWithTargetNameAnnotation("test-ns", "mcp-service-target-name", "custom-mcp-target")},
		},
		{
			name: "Service selector MCPBackend backend - invalid target name annotation",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-mcp-backend-invalid-target-name",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								// Matches before the failing selector; its Service must not get a reference edge.
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{"app": "mcp-server"},
									},
								},
							},
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchLabels: map[string]string{
											"app": "mcp-server-target-name",
										},
									},
								},
							},
						},
					},
				},
			},
			expectError:   true,
			errorContains: `invalid Service test-ns/mcp-service-invalid-target-name annotation agentgateway.dev/mcp-target-name value "invalid_target"`,
			// Non-nil so the references check runs: a selector error emits no Service edges.
			references: []string{},
			inputs: []any{
				createMockMCPServiceWithProtocol("test-ns", "mcp-service", "app=mcp-server", "agentgateway.dev/mcp"),
				createMockMCPServiceWithTargetNameAnnotation("test-ns", "mcp-service-invalid-target-name", "invalid_target"),
			},
		},
		{
			name: "Service selector MCPBackend backend - target name conflicts",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "conflict-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Name:   "trusted",
								Static: &agentgateway.McpTarget{Host: shortStringPtr("trusted.example.com"), Port: 8080},
							},
							{
								Selector: &agentgateway.McpSelector{
									Namespace: &metav1.LabelSelector{MatchLabels: map[string]string{"mcp": "shared"}},
									Service:   &metav1.LabelSelector{MatchLabels: map[string]string{"app": "mcp-server"}},
								},
							},
						},
					},
				},
			},
			expectError:   true,
			errorContains: `MCP target "trusted" from Service other-ns/renamed conflicts with static target; ignored`,
			partial:       true,
			// Collision losers get no edge.
			references: []string{
				"AgentgatewayBackend/test-ns/conflict-mcp-backend/AgentgatewayBackend/test-ns/conflict-mcp-backend/Service/test-ns/dup",
			},
			inputs: func() []any {
				renamed := createMockMCPService("other-ns", "renamed", "app=mcp-server")
				renamed.Annotations = map[string]string{apiannotations.MCPServiceTargetName: "trusted"}
				older := createMockMCPService("other-ns", "dup", "app=mcp-server")
				older.CreationTimestamp = metav1.Unix(1, 0)
				local := createMockMCPService("test-ns", "dup", "app=mcp-server")
				local.CreationTimestamp = metav1.Unix(2, 0)
				return []any{
					&corev1.Namespace{Name: "test-ns", Labels: map[string]string{"mcp": "shared"}},
					&corev1.Namespace{Name: "other-ns", Labels: map[string]string{"mcp": "shared"}},
					renamed, older, local, mcpServiceGrant("other-ns"),
				}
			}(),
		},
		{
			name: "Service backendRef MCPBackend backend - same namespace",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "service-ref-mcp-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Name: "service-ref-target",
								Static: &agentgateway.McpTarget{
									BackendRef: &corev1.LocalObjectReference{
										Name: "mcp-service",
									},
									Port: 8080,
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockMCPService("test-ns", "mcp-service", "app=mcp-server")},
		},
		{
			name: "Error case - invalid service selector",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "invalid-selector-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					MCP: &agentgateway.MCPBackend{
						Targets: []agentgateway.McpTargetSelector{
							{
								Selector: &agentgateway.McpSelector{
									Service: &metav1.LabelSelector{
										MatchExpressions: []metav1.LabelSelectorRequirement{
											{
												Key:      "invalid",
												Operator: "InvalidOperator",
												Values:   []string{"value"},
											},
										},
									},
								},
							},
						},
					},
				},
			},
			expectError: true,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := testutils.BuildMockPolicyContext(t, tt.inputs)
			if tt.references != nil {
				got := slices.Map(agentgatewaybackend.BuildAgwBackendReferences(ctx, tt.backend), (*plugins.PolicyAttachment).ResourceName)
				assert.Equal(t, tt.references, got)
			}
			result, err := agentgatewaybackend.BuildAgwBackend(ctx, tt.backend)
			if tt.expectError {
				assert.Error(t, err)
				if tt.errorContains != "" && !strings.Contains(err.Error(), tt.errorContains) {
					t.Fatalf("expected error to contain %q, got %v", tt.errorContains, err)
				}
				if !tt.partial {
					return
				}
			} else {
				assert.NoError(t, err)
			}

			b, err := yaml.Marshal(slices.Map(result, func(e *api.Backend) jsonMarshalProto {
				return jsonMarshalProto{e}
			}))
			assert.NoError(t, err)
			testutils.CompareGolden(t, b, fmt.Sprintf("testdata/%v.yaml", tt.name))
		})
	}
}

func TestBuildAIBackend(t *testing.T) {
	tests := []struct {
		name    string
		backend *agentgateway.AgentgatewayBackend
		inputs  []any
	}{
		{
			name: "Valid OpenAI backend with inline auth",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "openai-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Policies: &agentgateway.BackendFull{
						Auth: &agentgateway.BackendAuth{InlineKey: new("sk-test-token")},
					},
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							OpenAI: &agentgateway.OpenAIConfig{
								Model: new("gpt-4"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid OpenAI backend with inline moderation",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "openai-moderation-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							OpenAI: &agentgateway.OpenAIConfig{
								Model: new("gpt-5"),
								Moderation: &agentgateway.OpenAIInlineModeration{
									Policy: &agentgateway.OpenAIInlineModerationPolicy{
										Input: &agentgateway.OpenAIInlineModerationConfig{
											Mode: agentgateway.OpenAIInlineModerationModeBlock,
										},
										Output: &agentgateway.OpenAIInlineModerationConfig{
											Mode: agentgateway.OpenAIInlineModerationModeScore,
										},
									},
								},
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Azure OpenAI backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "azure-openai-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							AzureOpenAI: &agentgateway.AzureOpenAIConfig{
								Endpoint:       "endpoint-123.openai.azure.com",
								DeploymentName: new("my-deployment"),
								ApiVersion:     new("2024-02-15-preview"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Azure Foundry backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "azure-foundry-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Azure: &agentgateway.AzureConfig{
								ResourceName: "my-foundry-resource",
								ResourceType: agentgateway.AzureResourceTypeFoundry,
								ApiVersion:   new("2024-12-01-preview"),
								ProjectName:  new("my-project"),
								Model:        new("gpt-4o-mini"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Anthropic backend with model",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "anthropic-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Anthropic: &agentgateway.AnthropicConfig{
								Model: new("claude-3-sonnet"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Gemini backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "gemini-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Gemini: &agentgateway.GeminiConfig{
								Model: new("gemini-pro"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid VertexAI backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "vertex-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							VertexAI: &agentgateway.VertexAIConfig{
								Model: new("gemini-pro"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid custom backend with host target",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "custom-host-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Custom: &agentgateway.CustomProvider{
								ProviderOverride: new("team-a"),
								Formats: []agentgateway.ProviderFormatConfig{
									{Type: agentgateway.ProviderFormatCompletions},
									{Type: agentgateway.ProviderFormatResponses, Path: "/v1/responses"},
								},
							},
							Host: "llm.example.com",
							Port: 443,
						},
					},
				},
			},
		},
		{
			name: "Valid custom backend with Service backendRef",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "custom-service-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Custom: &agentgateway.CustomProvider{
								BackendRef: &agentgateway.LocalBackendObjectReference{
									Name: "llm-service",
									Port: new(int32(8080)),
								},
								Formats: []agentgateway.ProviderFormatConfig{
									{Type: agentgateway.ProviderFormatCompletions},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockService("test-ns", "llm-service", 8080)},
		},
		{
			name: "Valid custom backend with InferencePool backendRef",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "custom-inferencepool-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Custom: &agentgateway.CustomProvider{
								BackendRef: &agentgateway.LocalBackendObjectReference{
									Group: new(wellknown.InferencePoolGVK.Group),
									Kind:  new(wellknown.InferencePoolGVK.Kind),
									Name:  "llm-pool",
								},
								Formats: []agentgateway.ProviderFormatConfig{
									{Type: agentgateway.ProviderFormatMessages, Path: "/api/messages"},
								},
							},
						},
					},
				},
			},
			inputs: []any{createMockInferencePool("test-ns", "llm-pool", 8000)},
		},
		{
			name: "Valid Bedrock backend with custom region and guardrail",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-backend-custom",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					// TODO: Add AWS auth
					//Policies: &v1alpha1.BackendFull{
					//	BackendSimple: v1alpha1.BackendSimple{
					//		Auth: &v1alpha1.BackendAuth{},
					//	},
					//},
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Region: "eu-west-1",
								Guardrail: &agentgateway.AWSGuardrailConfig{
									GuardrailIdentifier: "test-guardrail",
									GuardrailVersion:    "1.0",
								},
								Model: new("anthropic.claude-3-haiku-20240307-v1:0"),
							},
						},
					},
				},
			},
			inputs: []any{
				createMockSecret("test-ns", "aws-secret-custom", map[string]string{
					"accessKey":    "AKIACUSTOM",
					"secretKey":    "secretcustom",
					"sessionToken": "token123",
				}),
			},
		},
		{
			name: "Valid Bedrock backend with MantleOnly endpoint preference",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-mantle-only",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Model:              new("anthropic.claude-3-5-sonnet-20241022-v2:0"),
								Region:             "us-east-1",
								EndpointPreference: agentgateway.BedrockEndpointPreferenceMantleOnly,
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Bedrock backend with MantlePreferred endpoint preference",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-mantle-preferred",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Model:              new("anthropic.claude-3-5-sonnet-20241022-v2:0"),
								Region:             "us-east-1",
								EndpointPreference: agentgateway.BedrockEndpointPreferenceMantlePreferred,
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Bedrock backend with RuntimeOnly endpoint preference",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-runtime-only",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Model:              new("anthropic.claude-3-5-sonnet-20241022-v2:0"),
								Region:             "us-east-1",
								EndpointPreference: agentgateway.BedrockEndpointPreferenceRuntimeOnly,
							},
						},
					},
				},
			},
		},
		{
			name: "Valid Bedrock backend with default endpoint preference",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-default",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Model: new("anthropic.claude-3-5-sonnet-20241022-v2:0"),
							},
						},
					},
				},
			},
		},
		{
			name: "OpenAI backend with secret reference auth",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "openai-secret-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Policies: &agentgateway.BackendFull{
						Auth: &agentgateway.BackendAuth{SecretRef: &agentgateway.LocalSecretKeyRef{
							Name: "openai-secret",
						}},
					},
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							OpenAI: &agentgateway.OpenAIConfig{
								Model: new("gpt-3.5-turbo"),
							},
						},
					},
				},
			},
			inputs: []any{
				createMockSecret("test-ns", "openai-secret", map[string]string{
					"Authorization": "Bearer sk-secret-token",
				}),
			},
		},
		{
			name: "MultiPool backend - translates all providers for failover",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "multipool-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						PriorityGroups: []agentgateway.PriorityGroup{
							{
								Providers: []agentgateway.NamedLLMProvider{
									{
										Name: "openai",
										Policies: &agentgateway.BackendWithAI{
											Auth: &agentgateway.BackendAuth{InlineKey: new("first-token")},
											Authorization: &agentgateway.Authorization{
												Policy: agentgateway.AuthorizationPolicy{
													MatchExpressions: []agentgateway.CELExpression{`request.headers["x-tenant"] == "acme"`},
												},
											},
										},
										OpenAI: &agentgateway.OpenAIConfig{
											Model: new("gpt-4"),
										},
									},
									{
										Name: "anthropic",
										Policies: &agentgateway.BackendWithAI{
											Auth: &agentgateway.BackendAuth{InlineKey: new("second-token")},
										},
										Anthropic: &agentgateway.AnthropicConfig{
											Model: new("claude-3"),
										},
									},
								},
							},
						},
					},
				},
			},
		},
		{
			name: "MultiPool backend with multiple priority levels - creates separate provider groups",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "multipool-priority-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					AI: &agentgateway.AIBackend{
						PriorityGroups: []agentgateway.PriorityGroup{
							{
								Providers: []agentgateway.NamedLLMProvider{
									{
										Name: "openai",
										Policies: &agentgateway.BackendWithAI{
											Auth: &agentgateway.BackendAuth{InlineKey: new("openai-primary")},
										},
										OpenAI: &agentgateway.OpenAIConfig{
											Model: new("gpt-4"),
										},
									},
									{
										Name: "anthropic",
										Policies: &agentgateway.BackendWithAI{
											Auth: &agentgateway.BackendAuth{InlineKey: new("anthropic-primary")},
										},
										Anthropic: &agentgateway.AnthropicConfig{
											Model: new("claude-3-opus"),
										},
									},
								},
							},
							{
								Providers: []agentgateway.NamedLLMProvider{
									{
										Name: "gemini",
										Policies: &agentgateway.BackendWithAI{
											Auth: &agentgateway.BackendAuth{InlineKey: new("gemini-fallback")},
										},
										Gemini: &agentgateway.GeminiConfig{
											Model: new("gemini-pro"),
										},
									},
								},
							},
						},
					},
				},
			},
		},
		{
			name: "OpenAI backend with routes configuration",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "openai-with-routes",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Policies: &agentgateway.BackendFull{
						AI: &agentgateway.BackendAI{
							Routes: map[string]agentgateway.RouteType{
								"/v1/chat/completions": agentgateway.RouteTypeCompletions,
								"/v1/messages":         agentgateway.RouteTypeMessages,
								"/v1/models":           agentgateway.RouteTypeModels,
								"*":                    agentgateway.RouteTypePassthrough,
							},
						},
					},
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							OpenAI: &agentgateway.OpenAIConfig{
								Model: new("gpt-4o-mini"),
							},
						},
					},
				},
			},
		},
		{
			name: "Valid AWS AgentCore backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "aws-agentcore-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Aws: &agentgateway.AwsBackend{
						AgentCore: &agentgateway.AwsAgentCoreBackend{
							AgentRuntimeArn: "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/abc123",
							Qualifier:       new("v1"),
						},
					},
				},
			},
		},
		{
			name: "Bedrock backend with new route types (responses and anthropic_token_count)",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "bedrock-with-new-routes",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Policies: &agentgateway.BackendFull{
						AI: &agentgateway.BackendAI{
							Routes: map[string]agentgateway.RouteType{
								"/v1/chat/completions":      agentgateway.RouteTypeCompletions,
								"/v1/messages":              agentgateway.RouteTypeMessages,
								"/v1/responses":             agentgateway.RouteTypeResponses,
								"/v1/messages/count_tokens": agentgateway.RouteTypeAnthropicTokenCount,
								"/v1/embeddings":            agentgateway.RouteTypeEmbeddings,
								"/v1/realtime":              agentgateway.RouteTypeRealtime,
								"/v1/models":                agentgateway.RouteTypeModels,
								"/v1/rerank":                agentgateway.RouteTypeRerank,
							},
						},
					},
					AI: &agentgateway.AIBackend{
						LLM: &agentgateway.LLMProvider{
							Bedrock: &agentgateway.BedrockConfig{
								Region: "us-east-1",
							},
						},
					},
				},
			},
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := testutils.BuildMockPolicyContext(t, tt.inputs)
			result, err := agentgatewaybackend.BuildAgwBackend(ctx, tt.backend)
			assert.NoError(t, err)

			b, err := protomarshal.ToYAML(result[0])
			assert.NoError(t, err)
			testutils.CompareGolden(t, []byte(b), fmt.Sprintf("testdata/%v.yaml", tt.name))
		})
	}
}

func TestBuildAgwBackendReferencesIncludesCustomProviderBackendRefs(t *testing.T) {
	backend := &agentgateway.AgentgatewayBackend{
		Name:      "custom-backend",
		Namespace: "test-ns",
		Spec: agentgateway.AgentgatewayBackendSpec{
			AI: &agentgateway.AIBackend{
				LLM: &agentgateway.LLMProvider{
					Custom: &agentgateway.CustomProvider{
						BackendRef: &agentgateway.LocalBackendObjectReference{
							Name: "llm-service",
							Port: new(int32(8080)),
						},
						Formats: []agentgateway.ProviderFormatConfig{
							{Type: agentgateway.ProviderFormatCompletions},
						},
					},
				},
				PriorityGroups: []agentgateway.PriorityGroup{
					{
						Providers: []agentgateway.NamedLLMProvider{
							{
								Name: "pool-provider",
								Custom: &agentgateway.CustomProvider{
									BackendRef: &agentgateway.LocalBackendObjectReference{
										Group: new(wellknown.InferencePoolGVK.Group),
										Kind:  new(wellknown.InferencePoolGVK.Kind),
										Name:  "llm-pool",
									},
									Formats: []agentgateway.ProviderFormatConfig{
										{Type: agentgateway.ProviderFormatMessages},
									},
								},
							},
						},
					},
				},
			},
		},
	}

	var got []string
	for _, ref := range agentgatewaybackend.BuildAgwBackendReferences(plugins.PolicyCtx{}, backend) {
		got = append(got, ref.ResourceName())
	}
	slices.Sort(got)

	assert.Equal(t, got, []string{
		"AgentgatewayBackend/test-ns/custom-backend/AgentgatewayBackend/test-ns/custom-backend/InferencePool/test-ns/llm-pool",
		"AgentgatewayBackend/test-ns/custom-backend/AgentgatewayBackend/test-ns/custom-backend/Service/test-ns/llm-service",
	})
}

func TestBuildAgwBackendReferencesMCPStaticServiceBackendRef(t *testing.T) {
	static := &agentgateway.McpTarget{
		BackendRef: &corev1.LocalObjectReference{Name: "mcp-service"},
		Port:       8080,
	}
	backend := &agentgateway.AgentgatewayBackend{
		Name:      "mcp-backend",
		Namespace: "test-ns",
		Spec: agentgateway.AgentgatewayBackendSpec{
			MCP: &agentgateway.MCPBackend{
				Targets: []agentgateway.McpTargetSelector{{Name: "tools", Static: static}},
			},
		},
	}
	want := []string{
		"AgentgatewayBackend/test-ns/mcp-backend/AgentgatewayBackend/test-ns/mcp-backend/Service/test-ns/mcp-service",
	}

	// The Service does not exist yet.
	ctx := testutils.BuildMockPolicyContext(t, nil)
	got := slices.Map(agentgatewaybackend.BuildAgwBackendReferences(ctx, backend), (*plugins.PolicyAttachment).ResourceName)
	assert.Equal(t, want, got)

	// A second target on the same Service must not duplicate the krt key.
	backend.Spec.MCP.Targets = append(backend.Spec.MCP.Targets, agentgateway.McpTargetSelector{Name: "more-tools", Static: static})
	got = slices.Map(agentgatewaybackend.BuildAgwBackendReferences(ctx, backend), (*plugins.PolicyAttachment).ResourceName)
	assert.Equal(t, want, got)
}

func TestBuildAgwBackendReferencesMCPSelectorWithStaticBackendRef(t *testing.T) {
	backend := &agentgateway.AgentgatewayBackend{
		Name:      "mcp-backend",
		Namespace: "test-ns",
		Spec: agentgateway.AgentgatewayBackendSpec{
			MCP: &agentgateway.MCPBackend{
				Targets: []agentgateway.McpTargetSelector{
					{Name: "selected", Selector: &agentgateway.McpSelector{
						Service: &metav1.LabelSelector{MatchLabels: map[string]string{"app": "mcp-server"}},
					}},
					{Name: "static", Static: &agentgateway.McpTarget{
						BackendRef: &corev1.LocalObjectReference{Name: "static"},
						Port:       8080,
					}},
				},
			},
		},
	}
	selected := createMockMCPService("test-ns", "selected", "app=mcp-server")
	prefix := "AgentgatewayBackend/test-ns/mcp-backend/AgentgatewayBackend/test-ns/mcp-backend/Service/test-ns/"

	tests := []struct {
		name   string
		inputs []any
		want   []string
	}{
		{
			// The missing Service rejects the whole backend, so the selected Service has no path to a gateway.
			name:   "missing static Service",
			inputs: []any{selected},
			want:   []string{prefix + "static"},
		},
		{
			name:   "restored static Service",
			inputs: []any{selected, &corev1.Service{Name: "static", Namespace: "test-ns"}},
			want:   []string{prefix + "static", prefix + "selected"},
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := testutils.BuildMockPolicyContext(t, tt.inputs)
			got := slices.Map(agentgatewaybackend.BuildAgwBackendReferences(ctx, backend), (*plugins.PolicyAttachment).ResourceName)
			assert.Equal(t, tt.want, got)
		})
	}
}

func shortStringPtr(s string) *agentgateway.ShortString {
	v := s
	return &v
}

// Helper function to create a mock SecretIndex for testing
func createMockSecret(namespace, name string, data map[string]string) *corev1.Secret {
	// Create mock secret data
	secretData := make(map[string][]byte)
	for k, v := range data {
		secretData[k] = []byte(v)
	}

	// Create a mock Secret object for KRT
	mockSecret := &corev1.Secret{
		Name:      name,
		Namespace: namespace,
		Data:      secretData,
	}

	return mockSecret
}

func createMockService(namespace, serviceName string, port int32) *corev1.Service {
	return &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name: "llm",
					Port: port,
				},
			},
		},
	}
}

func createMockInferencePool(namespace, poolName string, port int32) *inf.InferencePool {
	return &inf.InferencePool{
		Name:      poolName,
		Namespace: namespace,
		Spec: inf.InferencePoolSpec{
			Selector: inf.LabelSelector{
				MatchLabels: map[inf.LabelKey]inf.LabelValue{"app": "llm"},
			},
			TargetPorts: []inf.Port{
				{Number: inf.PortNumber(port)},
			},
			EndpointPickerRef: &inf.EndpointPickerRef{
				Name: "epp",
				Port: &inf.Port{Number: 9002},
			},
		},
	}
}

func TestBuildStaticIr(t *testing.T) {
	tests := []struct {
		name        string
		backend     *agentgateway.AgentgatewayBackend
		expectError bool
		inputs      []any
		validate    func(backend *api.Backend) bool
	}{
		{
			name: "Valid single host backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "test-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Static: &agentgateway.StaticBackend{
						Host: "api.example.com", Port: 443,
					},
				},
			},
			validate: func(backend *api.Backend) bool {
				return backend != nil &&
					backend.Key == "test-ns/test-backend" &&
					backend.GetStatic().Host == "api.example.com" &&
					backend.GetStatic().Port == 443
			},
		},
		{
			name: "Valid unix socket backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "uds-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					Static: &agentgateway.StaticBackend{
						UnixPath: new("/shared/agent/agent.sock"),
					},
				},
			},
			validate: func(backend *api.Backend) bool {
				return backend != nil &&
					backend.Key == "test-ns/uds-backend" &&
					backend.GetStatic().UnixPath == "/shared/agent/agent.sock"
			},
		},
		{
			name: "Valid A2A host backend",
			backend: &agentgateway.AgentgatewayBackend{
				Name:      "a2a-backend",
				Namespace: "test-ns",
				Spec: agentgateway.AgentgatewayBackendSpec{
					A2A: &agentgateway.A2ABackend{
						Host: "a2a.example.com", Port: 9090,
					},
				},
			},
			validate: func(backend *api.Backend) bool {
				return backend != nil &&
					backend.Key == "test-ns/a2a-backend" &&
					backend.GetStatic().Host == "a2a.example.com" &&
					backend.GetStatic().Port == 9090 &&
					len(backend.InlinePolicies) == 1 &&
					backend.InlinePolicies[0].GetA2A() != nil
			},
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			ctx := testutils.BuildMockPolicyContext(t, tt.inputs)
			result, err := agentgatewaybackend.BuildAgwBackend(ctx, tt.backend)

			if tt.expectError {
				if err == nil {
					t.Errorf("expected error but got none")
				}
				return
			}

			if err != nil {
				t.Errorf("unexpected error = %v", err)
				return
			}

			if tt.validate != nil && !tt.validate(result[0]) {
				t.Errorf("validation failed")
			}
		})
	}
}

func TestGetSecretValue(t *testing.T) {
	tests := []struct {
		name         string
		secret       *corev1.Secret
		key          string
		expectedVal  string
		expectedBool bool
	}{
		{
			name: "Valid secret value",
			secret: &corev1.Secret{
				Namespace: "test-ns",
				Name:      "test-secret",
				Data: map[string][]byte{
					"key1": []byte("value1"),
				},
			},
			key:          "key1",
			expectedVal:  "value1",
			expectedBool: true,
		},
		{
			name: "Secret value with spaces",
			secret: &corev1.Secret{
				Namespace: "test-ns",
				Name:      "test-secret",
				Data: map[string][]byte{
					"key1": []byte("  value with spaces  "),
				},
			},
			key:          "key1",
			expectedVal:  "value with spaces",
			expectedBool: true,
		},
		{
			name: "Key not found",
			secret: &corev1.Secret{
				Namespace: "test-ns",
				Name:      "test-secret",
				Data: map[string][]byte{
					"other-key": []byte("value"),
				},
			},
			key:          "missing-key",
			expectedVal:  "",
			expectedBool: false,
		},
		{
			name: "Invalid UTF-8",
			secret: &corev1.Secret{
				Namespace: "test-ns",
				Name:      "test-secret",
				Data: map[string][]byte{
					"key1": {0xff, 0xfe, 0xfd},
				},
			},
			key:          "key1",
			expectedVal:  "",
			expectedBool: false,
		},
		{
			name: "Empty secret data",
			secret: &corev1.Secret{
				Namespace: "test-ns",
				Name:      "test-secret",
				Data:      map[string][]byte{},
			},
			key:          "key1",
			expectedVal:  "",
			expectedBool: false,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			val, found := kubeutils.GetSecretValue(tt.secret, tt.key)

			if found != tt.expectedBool {
				t.Errorf("found = %v, expected %v", found, tt.expectedBool)
			}

			if val != tt.expectedVal {
				t.Errorf("value = %v, expected %v", val, tt.expectedVal)
			}
		})
	}
}

func createMockMCPServiceWithTargetNameAnnotation(namespace, serviceName, targetName string) *corev1.Service {
	return &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Labels:    map[string]string{"app": "mcp-server-target-name"},
		Annotations: map[string]string{
			apiannotations.MCPServiceTargetName: targetName,
		},
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name:        "mcp",
					Port:        8080,
					AppProtocol: new("agentgateway.dev/mcp"),
				},
			},
		},
	}
}

// createMockMCPServiceWithProtocol creates a mock service with a configurable appProtocol
func createMockMCPServiceWithProtocol(namespace, serviceName, _ /* labels */, appProtocol string) *corev1.Service {
	return &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Labels:    map[string]string{"app": "mcp-server"},
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name:        "mcp",
					Port:        8080,
					AppProtocol: new(appProtocol),
				},
			},
		},
	}
}

// createMockMCPServiceWithLegacyAnnotation creates a mock service with the legacy kgateway.dev/mcp-path annotation
func createMockMCPServiceWithLegacyAnnotation(namespace, serviceName, labels, legacyPath string) *corev1.Service {
	// Parse labels
	labelsMap := make(map[string]string)
	if labels != "" {
		// Simple parsing for "key=value" format
		for _, label := range []string{labels} {
			if len(label) > 0 {
				parts := []string{"app", "mcp-server-legacy"} // hardcoded for test
				if len(parts) == 2 {
					labelsMap[parts[0]] = parts[1]
				}
			}
		}
	}

	return &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Labels:    labelsMap,
		Annotations: map[string]string{
			"kgateway.dev/mcp-path": legacyPath,
		},
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name:        "mcp",
					Port:        8080,
					AppProtocol: new("agentgateway.dev/mcp"),
				},
			},
		},
	}
}

// createMockMCPServiceWithBothAnnotations creates a mock service with both new and legacy annotations to test precedence
func createMockMCPServiceWithBothAnnotations(namespace, serviceName, labels, newPath, legacyPath string) *corev1.Service {
	// Parse labels
	labelsMap := make(map[string]string)
	if labels != "" {
		// Simple parsing for "key=value" format
		for _, label := range []string{labels} {
			if len(label) > 0 {
				parts := []string{"app", "mcp-server-both"} // hardcoded for test
				if len(parts) == 2 {
					labelsMap[parts[0]] = parts[1]
				}
			}
		}
	}

	return &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Labels:    labelsMap,
		Annotations: map[string]string{
			"agentgateway.dev/mcp-path": newPath,
			"kgateway.dev/mcp-path":     legacyPath,
		},
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name:        "mcp",
					Port:        8080,
					AppProtocol: new("agentgateway.dev/mcp"),
				},
			},
		},
	}
}

// createMockMCPService creates a mock service collection with a specific MCPBackend service
func createMockMCPService(namespace, serviceName, labels string) *corev1.Service { //nolint:unparam
	// Parse labels
	labelsMap := make(map[string]string)
	if labels != "" {
		// Simple parsing for "key=value" format
		for _, label := range []string{labels} {
			if len(label) > 0 {
				parts := []string{"app", "mcp-server"} // hardcoded for test
				if len(parts) == 2 {
					labelsMap[parts[0]] = parts[1]
				}
			}
		}
	}

	mockService := &corev1.Service{
		Name:      serviceName,
		Namespace: namespace,
		Labels:    labelsMap,
		Spec: corev1.ServiceSpec{
			Ports: []corev1.ServicePort{
				{
					Name:        "mcp",
					Port:        8080,
					AppProtocol: new("agentgateway.dev/mcp"),
				},
			},
		},
	}
	return mockService
}

// createMockMultipleNamespaceServices creates a mock service collection with services in multiple namespaces
func createMockMultipleNamespaceServices() []any {
	services := []any{
		&corev1.Service{
			Name:      "test",
			Namespace: "test-ns",
			Labels: map[string]string{
				"type": "mcp",
			},
			Spec: corev1.ServiceSpec{
				Ports: []corev1.ServicePort{
					{
						Name:        "mcp",
						Port:        8080,
						AppProtocol: new("agentgateway.dev/mcp"),
					},
				},
			},
		},
		&corev1.Service{
			Name:      "prod",
			Namespace: "prod-ns",
			Labels: map[string]string{
				"type": "mcp",
			},
			Spec: corev1.ServiceSpec{
				Ports: []corev1.ServicePort{
					{
						Name:        "mcp",
						Port:        8080,
						AppProtocol: new("agentgateway.dev/mcp"),
					},
				},
			},
		},
		&corev1.Service{
			Name:      "dev",
			Namespace: "dev-ns",
			Labels: map[string]string{
				"type": "mcp",
			},
			Spec: corev1.ServiceSpec{
				Ports: []corev1.ServicePort{
					{
						Name:        "mcp",
						Port:        8080,
						AppProtocol: new("agentgateway.dev/mcp"),
					},
				},
			},
		},
	}
	return services
}

// createMockNamespaceCollectionWithLabels creates a mock namespace collection with labeled namespaces
func createMockNamespaceCollectionWithLabels() []any {
	namespaces := []any{
		&corev1.Namespace{
			Name: "test-ns",
			Labels: map[string]string{
				"environment": "test",
			},
		},
		&corev1.Namespace{
			Name: "prod-ns",
			Labels: map[string]string{
				"environment": "production",
			},
		},
		&corev1.Namespace{
			Name: "dev-ns",
			Labels: map[string]string{
				"environment": "development",
			},
		},
	}
	return namespaces
}

// jsonMarshalProto wraps a proto.Message so it can be marshaled with the standard encoding/json library
type jsonMarshalProto struct {
	proto.Message
}

func (p jsonMarshalProto) MarshalJSON() ([]byte, error) {
	return protomarshal.Marshal(p.Message)
}

func mcpServiceGrant(namespace string) *gwv1b1.ReferenceGrant {
	return &gwv1b1.ReferenceGrant{
		Name: "allow-mcp", Namespace: namespace,
		Spec: gwv1b1.ReferenceGrantSpec{
			From: []gwv1b1.ReferenceGrantFrom{{
				Group:     gwv1b1.Group(wellknown.AgentgatewayBackendGVK.Group),
				Kind:      gwv1b1.Kind(wellknown.AgentgatewayBackendGVK.Kind),
				Namespace: "test-ns",
			}},
			To: []gwv1b1.ReferenceGrantTo{{Kind: "Service"}},
		},
	}
}
