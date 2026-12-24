package agentgateway

import (
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
)

// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaybackends,verbs=get;list;watch
// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaybackends/status,verbs=get;update;patch

// +kubebuilder:printcolumn:name="Accepted",type=string,JSONPath=".status.conditions[?(@.type=='Accepted')].status",description="Backend configuration acceptance status"
// +kubebuilder:printcolumn:name="Age",type=date,JSONPath=".metadata.creationTimestamp",description="The age of the backend."

// +genclient
// +kubebuilder:object:root=true
// +kubebuilder:metadata:labels={app=agentgateway,app.kubernetes.io/name=agentgateway}
// +kubebuilder:resource:categories=agentgateway,shortName=agbe
// +kubebuilder:subresource:status
type AgentgatewayBackend struct {
	metav1.TypeMeta `json:",inline"`
	// metadata for the object
	// More info: https://git.k8s.io/community/contributors/devel/sig-architecture/api-conventions.md#metadata
	// +optional
	metav1.ObjectMeta `json:"metadata,omitempty"`

	// Desired backend configuration.
	// +required
	Spec AgentgatewayBackendSpec `json:"spec"`

	// Current backend status.
	// +optional
	Status AgentgatewayBackendStatus `json:"status,omitempty"`
	// TODO: embed this into a typed Status field when
	// https://github.com/kubernetes/kubernetes/issues/131533 is resolved
}

// Current backend status.
type AgentgatewayBackendStatus struct {
	// Current condition state for the backend.
	// +listType=map
	// +listMapKey=type
	// +kubebuilder:validation:MaxItems=8
	// +optional
	Conditions []metav1.Condition `json:"conditions,omitempty"`
}

// +kubebuilder:object:root=true
type AgentgatewayBackendList struct {
	metav1.TypeMeta `json:",inline"`
	metav1.ListMeta `json:"metadata,omitempty"`
	Items           []AgentgatewayBackend `json:"items"`
}

// +kubebuilder:validation:ExactlyOneOf=ai;static;dynamicForwardProxy;mcp;aws;a2a
// +kubebuilder:validation:XValidation:rule="has(self.policies) && has(self.policies.ai) ? has(self.ai) : true",message="AI policies require AI backend"
// +kubebuilder:validation:XValidation:rule="has(self.policies) && has(self.policies.mcp) ? has(self.mcp) : true",message="MCP policies require MCP backend"
type AgentgatewayBackendSpec struct {
	// Static hostname, IP address, or Unix Domain Socket backend.
	// +optional
	Static *StaticBackend `json:"static,omitempty"`

	// A2A backend.
	// +optional
	A2A *A2ABackend `json:"a2a,omitempty"`

	// LLM backend.
	// This field is discouraged. Use AgentgatewayModel for new configurations.
	// Clients can then select a model by name on shared LLM endpoints.
	// +optional
	AI *AIBackend `json:"ai,omitempty"`

	// MCP backend.
	// +optional
	MCP *MCPBackend `json:"mcp,omitempty"`

	// Dynamically sends requests to the destination based on the incoming
	// request HTTP host header, or TLS SNI for TLS traffic.
	//
	// Warning: this backend type can send requests to arbitrary destinations. Proper
	// access controls must be put in place when using this backend type.
	// +optional
	DynamicForwardProxy *DynamicForwardProxyBackend `json:"dynamicForwardProxy,omitempty"`

	// AWS service backend, such as AgentCore.
	// +optional
	Aws *AwsBackend `json:"aws,omitempty"`

	// Policies for communicating with this backend. Policies may also be set
	// with AgentgatewayPolicy. Backend policies take precedence over policy
	// resources when they set the same field.
	// +optional
	Policies *BackendFull `json:"policies,omitempty"`
}

type DynamicForwardProxyBackend struct {
}

// Configures an AWS service backend.
// +kubebuilder:validation:ExactlyOneOf=agentCore
type AwsBackend struct {
	// Amazon Bedrock AgentCore backend settings.
	// +optional
	AgentCore *AwsAgentCoreBackend `json:"agentCore,omitempty"`
}

// Configures Amazon Bedrock AgentCore.
type AwsAgentCoreBackend struct {
	// ARN of the AgentCore runtime.
	// +required
	AgentRuntimeArn string `json:"agentRuntimeArn"`
	// Alias or version qualifier.
	// +optional
	Qualifier *string `json:"qualifier,omitempty"`
}

// Static backend endpoint, either TCP (`host` and `port`) or Unix Domain Socket.
// +kubebuilder:validation:XValidation:rule="has(self.unixPath) || (has(self.host) && has(self.port))",message="must specify either unixPath or both host and port"
// +kubebuilder:validation:XValidation:rule="!has(self.unixPath) || (!has(self.host) && !has(self.port))",message="unixPath and host/port are mutually exclusive"
type StaticBackend struct {
	// Host to connect to for TCP backends.
	// +optional
	Host ShortString `json:"host,omitempty"`
	// Port to connect to for TCP backends.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=65535
	// +optional
	Port int32 `json:"port,omitempty"`
	// Filesystem path to a Unix Domain Socket. The gateway pod
	// must share a volume with the target (e.g., via emptyDir sidecar pattern).
	// Mutually exclusive with host/port.
	// +kubebuilder:validation:MinLength=1
	// +optional
	UnixPath *string `json:"unixPath,omitempty"`
}

// A2A backend endpoint.
type A2ABackend struct {
	// Hostname or IP address of the A2A backend.
	// +required
	Host ShortString `json:"host"`

	// Port number of the A2A backend.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=65535
	// +required
	Port int32 `json:"port"`
}

// AI backend configuration.
// +kubebuilder:validation:ExactlyOneOf=provider;groups
type AIBackend struct {
	// Configuration for how to reach the configured LLM
	// provider.
	// +optional
	LLM *LLMProvider `json:"provider,omitempty"`

	// LLM provider groups in priority order. Provider names must be unique across all groups;
	// backend policies can target a provider by name with `targetRefs[].sectionName`.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=8
	// +optional
	// TODO: enable this rule when we don't need to support older k8s versions where this rule breaks // +kubebuilder:validation:XValidation:message="provider names must be unique across groups",rule="self.map(pg, pg.providers.map(pp, pp.name)).map(p, self.map(pg, pg.providers.map(pp, pp.name)).filter(cp, cp != p).exists(cp, p.exists(pn, pn in cp))).exists(p, !p)"
	// +listType=atomic
	PriorityGroups []PriorityGroup `json:"groups,omitempty"`
}

type PriorityGroup struct {
	// LLM providers within this group. Each provider is treated equally in terms of priority,
	// with automatic weighting based on health.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="provider names must be unique within a group",rule="self.all(p1, self.exists_one(p2, p1.name == p2.name))"
	// +required
	// +listType=map
	// +listMapKey=name
	Providers []NamedLLMProvider `json:"providers"`
}

type NamedLLMProvider struct {
	// Name of the provider. Policies can target this provider by name.
	// +required
	Name gwv1.SectionName `json:"name"`

	// Policies for communicating with this backend.
	// Policies may also be set in `AgentgatewayPolicy`, or in the top-level
	// `AgentgatewayBackend`. Policies are merged on a field-level basis, with
	// order: `AgentgatewayPolicy` < `AgentgatewayBackend` < `AgentgatewayBackend`
	// LLM provider (this field).
	// +optional
	Policies *BackendWithAI `json:"policies,omitempty"`

	LLMProvider `json:",inline"`
}

// Large language model provider that the backend routes requests to.
// +kubebuilder:validation:ExactlyOneOf=openai;azureopenai;azure;anthropic;gemini;vertexai;bedrock;custom;copilot;databricks
// +kubebuilder:validation:XValidation:rule="has(self.host) || has(self.port) ? has(self.host) && has(self.port) : true",message="both host and port must be set together"
// +kubebuilder:validation:XValidation:rule="has(self.custom) ? has(self.custom.backendRef) != has(self.host) : true",message="custom providers must specify exactly one of backendRef or host and port"
// +kubebuilder:validation:XValidation:rule="!(has(self.path) && has(self.pathPrefix))",message="path and pathPrefix are mutually exclusive"
// +kubebuilder:validation:XValidation:rule="!(has(self.custom) && self.custom.formats.exists(f, has(f.path)) && (has(self.path) || has(self.pathPrefix)))",message="path, pathPrefix, and custom format paths are mutually exclusive"
// +kubebuilder:validation:XValidation:rule="has(self.pathPrefix) ? has(self.host) : true",message="pathPrefix requires host to be set"
type LLMProvider struct {
	// OpenAI provider settings.
	// +optional
	OpenAI *OpenAIConfig `json:"openai,omitempty"`

	// GitHub Copilot provider settings.
	// +optional
	Copilot *CopilotConfig `json:"copilot,omitempty"`

	// Azure OpenAI provider settings.
	// +optional
	AzureOpenAI *AzureOpenAIConfig `json:"azureopenai,omitempty"`

	// Azure provider with resource-based configuration.
	// Supports both Azure OpenAI and Azure AI Foundry resource types.
	// +optional
	Azure *AzureConfig `json:"azure,omitempty"`

	// Databricks provider settings.
	// +optional
	Databricks *DatabricksConfig `json:"databricks,omitempty"`

	// Anthropic provider settings.
	// +optional
	Anthropic *AnthropicConfig `json:"anthropic,omitempty"`

	// Gemini provider settings.
	// +optional
	Gemini *GeminiConfig `json:"gemini,omitempty"`

	// Vertex AI provider settings.
	// +optional
	VertexAI *VertexAIConfig `json:"vertexai,omitempty"`

	// Bedrock provider settings.
	// +optional
	Bedrock *BedrockConfig `json:"bedrock,omitempty"`

	// Custom provider configures a non-managed or self-hosted LLM provider.
	// Use this when the provider target and API formats should be declared
	// explicitly instead of inferred from a managed provider such as OpenAI or
	// Anthropic.
	// +optional
	Custom *CustomProvider `json:"custom,omitempty"`

	// Hostname to send requests to.
	// For custom providers without backendRef, host and port specify the target.
	// For managed providers, host and port override the provider default.
	// +optional
	Host ShortString `json:"host,omitempty"`

	// Port to send requests to.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=65535
	// +optional
	Port int32 `json:"port,omitempty"`

	// URL path to use for LLM provider API requests.
	// This is useful when you need to route requests to a different API endpoint while maintaining
	// compatibility with the original provider's API structure.
	// If not specified, the default path for the provider is used.
	// +optional
	Path LongString `json:"path,omitempty"`

	// Overrides the default base path prefix, such as `/v1`, for upstream requests.
	// Path translation for cross-format requests still applies using this prefix.
	// Only supported for OpenAI and Anthropic providers.
	// +optional
	PathPrefix LongString `json:"pathPrefix,omitempty"`
}

// References a namespace-local backend resource.
// +kubebuilder:validation:XValidation:rule="((!has(self.group) || size(self.group) == 0) && (!has(self.kind) || self.kind == 'Service')) ? has(self.port) : true",message="Must have port for Service reference"
type LocalBackendObjectReference struct {
	// API group of the referenced resource. For example, `gateway.networking.k8s.io`.
	// Defaults to the empty string, which identifies the core API group.
	// +kubebuilder:validation:MaxLength=253
	// +kubebuilder:validation:Pattern=`^$|^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$`
	// +optional
	Group *string `json:"group,omitempty"`

	// Kind of the referenced resource. For example, `Service`.
	// Defaults to "Service" when not specified.
	// +kubebuilder:validation:MaxLength=63
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:Pattern=`^[a-zA-Z]([-a-zA-Z0-9]*[a-zA-Z0-9])?$`
	// +optional
	Kind *string `json:"kind,omitempty"`

	// Name of the referenced resource.
	// +kubebuilder:validation:MaxLength=253
	// +kubebuilder:validation:MinLength=1
	// +required
	Name string `json:"name"`

	// Destination port number to use for this resource.
	// Required when the referenced resource is a Kubernetes Service.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=65535
	// +optional
	Port *int32 `json:"port,omitempty"`
}

// Provider settings with explicit API format support and an explicit target.
// Use this for local, self-hosted, or OpenAI-compatible providers whose
// supported request/response formats are not fully described by the managed
// provider types.
// +kubebuilder:validation:XValidation:rule="!has(self.backendRef) || (((!has(self.backendRef.group) || self.backendRef.group == \"\") && (!has(self.backendRef.kind) || self.backendRef.kind == 'Service')) || (has(self.backendRef.group) && self.backendRef.group == 'inference.networking.k8s.io' && has(self.backendRef.kind) && self.backendRef.kind == 'InferencePool'))",message="custom provider backendRef may target only Service or InferencePool"
type CustomProviderSettings struct {
	// Kubernetes backend that serves this provider.
	// `backendRef` may target only a namespace-local Service or InferencePool.
	// If unset, host and port must be set on the parent provider.
	// +optional
	BackendRef *LocalBackendObjectReference `json:"backendRef,omitempty"`

	// Provider identity used for cost-catalog lookup and telemetry.
	// Defaults to "custom" when unset.
	// +optional
	ProviderOverride *ShortString `json:"providerOverride,omitempty"`

	// Provider-native API formats this provider supports.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=6
	// +listType=map
	// +listMapKey=type
	// +required
	Formats []ProviderFormatConfig `json:"formats"`
}

// Provider with explicit API format support and an explicit target.
type CustomProvider struct {
	CustomProviderSettings `json:",inline"`

	// Model name override, such as `gpt-oss`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Provider-native LLM API format settings.
// +kubebuilder:validation:XValidation:rule="!has(self.path) || self.path.startsWith('/')",message="path must start with /"
type ProviderFormatConfig struct {
	// Provider-native API format.
	// +required
	Type ProviderFormat `json:"type"`

	// Default upstream path override for this format.
	// If unset, agentgateway uses the default path for the format.
	// +optional
	Path LongString `json:"path,omitempty"`
}

// Provider-native LLM API format.
// +k8s:enum
type ProviderFormat string

const (
	// ProviderFormatCompletions is the OpenAI-compatible chat completions API.
	ProviderFormatCompletions ProviderFormat = "Completions"

	// ProviderFormatMessages is the Anthropic-compatible messages API.
	ProviderFormatMessages ProviderFormat = "Messages"

	// ProviderFormatResponses is the OpenAI responses API.
	ProviderFormatResponses ProviderFormat = "Responses"

	// ProviderFormatEmbeddings is the OpenAI-compatible embeddings API.
	ProviderFormatEmbeddings ProviderFormat = "Embeddings"

	// ProviderFormatAnthropicTokenCount is the Anthropic token-count API.
	ProviderFormatAnthropicTokenCount ProviderFormat = "AnthropicTokenCount" //nolint:gosec // G101: False positive - this is an API format name, not credentials

	// ProviderFormatRealtime is the OpenAI-compatible realtime API.
	ProviderFormatRealtime ProviderFormat = "Realtime"

	// ProviderFormatRerank is the Cohere-compatible rerank API.
	ProviderFormatRerank ProviderFormat = "Rerank"

	// ProviderFormatDecisions is the OpenAI decisions API.
	ProviderFormatDecisions ProviderFormat = "Decisions"

	// ProviderFormatSystemOne is the TypeSafe SystemOne API.
	ProviderFormatSystemOne ProviderFormat = "SystemOne"

	// ProviderFormatTranscription is the OpenAI-compatible audio transcriptions API.
	ProviderFormatTranscription ProviderFormat = "Transcription"

	// ProviderFormatSpeech is the Speech API.
	ProviderFormatSpeech ProviderFormat = "Speech"

	// ProviderFormatAudioTranslation is the Audio translation API.
	ProviderFormatAudioTranslation ProviderFormat = "AudioTranslation"

	// ProviderFormatImageGeneration is the Image generation API.
	ProviderFormatImageGeneration ProviderFormat = "ImageGeneration"

	// ProviderFormatImageEdit is the Image edit API.
	ProviderFormatImageEdit ProviderFormat = "ImageEdit"

	// ProviderFormatImageVariation is the Image variation API.
	ProviderFormatImageVariation ProviderFormat = "ImageVariation"

	// ProviderFormatOCR is the OCR API.
	ProviderFormatOCR ProviderFormat = "OCR"
)

// Settings for the [OpenAI](https://developers.openai.com/api/docs/guides/streaming-responses) LLM provider.
type OpenAIConfig struct {
	// Model name override, such as `gpt-4o-mini`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`

	// Inline moderation configuration to inject into OpenAI chat completions
	// and responses requests.
	// If unset, the OpenAI inline moderation parameter is not injected.
	// +optional
	Moderation *OpenAIInlineModeration `json:"moderation,omitempty"`
}

type OpenAIInlineModeration struct {
	// The moderation model to use, such as `omni-moderation-latest`.
	// Defaults to `omni-moderation-latest` if not specified.
	// +optional
	Model ShortString `json:"model,omitempty"`

	// Policies to apply to request input and generated output.
	// +optional
	Policy *OpenAIInlineModerationPolicy `json:"policy,omitempty"`
}

type OpenAIInlineModerationPolicy struct {
	// Policy for request input moderation.
	// +optional
	Input *OpenAIInlineModerationConfig `json:"input,omitempty"`

	// Policy for generated output moderation.
	// +optional
	Output *OpenAIInlineModerationConfig `json:"output,omitempty"`
}

type OpenAIInlineModerationConfig struct {
	// Mode controls whether moderation only returns scores or blocks flagged content.
	// +required
	Mode OpenAIInlineModerationMode `json:"mode"`
}

// +k8s:enum
type OpenAIInlineModerationMode string

const (
	// OpenAIInlineModerationModeScore returns moderation scores without blocking.
	OpenAIInlineModerationModeScore OpenAIInlineModerationMode = "Score"
	// OpenAIInlineModerationModeBlock blocks flagged content.
	OpenAIInlineModerationModeBlock OpenAIInlineModerationMode = "Block"
)

// Settings for the [Azure OpenAI](https://learn.microsoft.com/en-us/azure/foundry/?view=foundry-classic) LLM provider.
// +kubebuilder:validation:XValidation:message="deploymentName is required for this apiVersion",rule="!has(self.apiVersion) || self.apiVersion == 'v1' ? true : has(self.deploymentName)"
type AzureOpenAIConfig struct {
	// The endpoint for the Azure OpenAI API to use, such as `my-endpoint.openai.azure.com`.
	// If the scheme is included, it is stripped.
	// +required
	Endpoint ShortString `json:"endpoint"`

	// The name of the Azure OpenAI model deployment to use.
	// For more information, see the [Azure OpenAI model docs](https://learn.microsoft.com/en-us/azure/foundry/foundry-models/concepts/models-sold-directly-by-azure?view=foundry-classic).
	// This is required if `apiVersion` is not `v1`. For `v1`, the model can be
	// set in the request.
	// +optional
	DeploymentName *ShortString `json:"deploymentName,omitempty"`

	// The version of the Azure OpenAI API to use.
	// For more information, see the [Azure OpenAI API version reference](https://learn.microsoft.com/en-us/azure/foundry/openai/reference).
	// If unset, defaults to `v1`.
	// +optional
	ApiVersion *TinyString `json:"apiVersion,omitempty"`
}

// Type of Azure endpoint.
// +k8s:enum
type AzureResourceType string

const (
	// AzureResourceTypeOpenAI uses the Azure OpenAI endpoint: {resourceName}.openai.azure.com
	AzureResourceTypeOpenAI AzureResourceType = "OpenAI"
	// AzureResourceTypeFoundry uses the Azure AI Foundry endpoint: {resourceName}.services.ai.azure.com
	AzureResourceTypeFoundry AzureResourceType = "Foundry"
)

// Settings for Azure AI backends, supporting both Azure OpenAI and Azure AI Foundry.
// +kubebuilder:validation:XValidation:message="projectName is required when resourceType is Foundry",rule="self.resourceType != 'Foundry' || has(self.projectName)"
type AzureSettings struct {
	// Azure resource name used in the endpoint host: `{resourceName}.openai.azure.com` for OpenAI,
	// `{resourceName}.services.ai.azure.com` for Foundry. Include any `-resource` suffix from the
	// Foundry legacy template.
	// +required
	ResourceName ShortString `json:"resourceName"`

	// The type of Azure endpoint. Determines the host suffix.
	// +required
	ResourceType AzureResourceType `json:"resourceType"`

	// The version of the Azure OpenAI API to use.
	// If unset, defaults to `v1`.
	// +optional
	ApiVersion *TinyString `json:"apiVersion,omitempty"`

	// The Foundry project name, required when `resourceType` is `Foundry`.
	// Used to construct paths: /api/projects/{projectName}/openai/v1/...
	// +optional
	ProjectName *ShortString `json:"projectName,omitempty"`
}

type AzureConfig struct {
	AzureSettings `json:",inline"`

	// Model name override, such as `gpt-4o-mini`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Settings for the [Databricks](https://docs.databricks.com/aws/en/ai-gateway/) LLM provider.
// Requests use the workspace's Unity AI Gateway, where models are addressed by their Unity
// Catalog name, such as `system.ai.claude-sonnet-4-5`.
type DatabricksSettings struct {
	// The Databricks workspace host, such as `my-workspace.cloud.databricks.com`.
	// +required
	Workspace ShortString `json:"workspace"`
}

type DatabricksConfig struct {
	DatabricksSettings `json:",inline"`

	// Model name override, such as `system.ai.claude-sonnet-4-5`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Settings for the GitHub Copilot LLM provider.
type CopilotConfig struct {
	// Model name override.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Settings for the [Gemini](https://ai.google.dev/gemini-api/docs) LLM provider.
type GeminiConfig struct {
	// Model name override, such as `gemini-2.5-pro`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Settings for the [Vertex AI](https://docs.cloud.google.com/gemini-enterprise-agent-platform) LLM provider.
type VertexAISettings struct {
	// The ID of the Google Cloud Project that you use for the Vertex AI.
	// +required
	ProjectId TinyString `json:"projectId"`

	// The location of the Google Cloud Project that you use for the Vertex AI.
	// Special values: `global` uses the global endpoint, while `us` and `eu` use restricted
	// multi-region endpoints. Other values are treated as regional locations.
	// Defaults to `global` if not specified.
	// +optional
	Region TinyString `json:"region,omitempty"`
}

type VertexAIConfig struct {
	VertexAISettings `json:",inline"`

	// Model name override, such as `gpt-4o-mini`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// Settings for the [Anthropic](https://platform.claude.com/docs/en/release-notes/overview) LLM provider.
type AnthropicConfig struct {
	// Model name override, such as `gpt-4o-mini`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

// +kubebuilder:validation:XValidation:rule="!has(self.guardrail) || !has(self.endpointPreference) || !(self.endpointPreference in ['MantlePreferred', 'MantleOnly'])",message="Bedrock guardrails cannot be used with MantlePreferred or MantleOnly"
type BedrockSettings struct {
	// AWS region to use for the backend.
	// Defaults to `us-east-1` if not specified.
	// +optional
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=63
	// +kubebuilder:validation:Pattern="^[a-z0-9-]+$"
	Region string `json:"region,omitempty"`

	// Guardrail policy to use for the backend. See
	// <https://docs.aws.amazon.com/bedrock/latest/userguide/guardrails.html>.
	// If not specified, the AWS Guardrail policy will not be used.
	// +optional
	Guardrail *AWSGuardrailConfig `json:"guardrail,omitempty"`

	// EndpointPreference selects which Bedrock API surface to prefer.
	// Defaults to `RuntimePreferred`, preferring runtime over mantle.
	// Decides which endpoint to pick mainly based on the catalog tags
	// `mantle` and `runtime`.
	// +optional
	EndpointPreference BedrockEndpointPreference `json:"endpointPreference,omitempty"`
}

// BedrockEndpointPreference selects the Bedrock API endpoint preference.
// +k8s:enum
type BedrockEndpointPreference string

const (
	// BedrockEndpointPreferenceRuntimePreferred uses Runtime by default and routes to
	// Mantle only for models the catalog tags `mantle` but not `runtime`. This is the default.
	BedrockEndpointPreferenceRuntimePreferred BedrockEndpointPreference = "RuntimePreferred"
	// BedrockEndpointPreferenceMantlePreferred uses Mantle by default and routes to
	// Runtime only for models the catalog tags `runtime` but not `mantle`.
	BedrockEndpointPreferenceMantlePreferred BedrockEndpointPreference = "MantlePreferred"
	// BedrockEndpointPreferenceMantleOnly always uses the Mantle endpoint, regardless of catalog tags.
	BedrockEndpointPreferenceMantleOnly BedrockEndpointPreference = "MantleOnly"
	// BedrockEndpointPreferenceRuntimeOnly always uses the Runtime endpoint, regardless of catalog tags.
	BedrockEndpointPreferenceRuntimeOnly BedrockEndpointPreference = "RuntimeOnly"
)

type BedrockConfig struct {
	BedrockSettings `json:",inline"`

	// Model name override, such as `gpt-4o-mini`.
	// If unset, the model name is taken from the request.
	// +optional
	Model *ShortString `json:"model,omitempty"`
}

type AWSGuardrailConfig struct {
	// Identifier of the Guardrail policy to use for the backend.
	// +required
	GuardrailIdentifier ShortString `json:"identifier"`

	// Version of the Guardrail policy to use for the backend.
	// +required
	GuardrailVersion ShortString `json:"version"`
}

// MCP backend settings.
type MCPBackend struct {
	// MCP targets to use for this backend. Policies
	// targeting MCP targets must use `targetRefs[].sectionName` to select
	// the target by name.
	//
	// +listType=map
	// +listMapKey=name
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=128
	// +kubebuilder:validation:XValidation:rule="self.size() > 1 || self.all(t, !has(t.condition) || has(t.selector))",message="mcp target condition requires at least two targets unless the target uses selector"
	// +required
	Targets []McpTargetSelector `json:"targets"`

	// MCP session routing behavior.
	// Defaults to `Stateful` if not set.
	// +optional
	SessionRouting SessionRouting `json:"sessionRouting,omitempty"`

	// Behavior when MCP targets fail to initialize or
	// become unavailable at runtime. `FailOpen` skips failed targets and
	// continues serving from healthy ones. `FailClosed` (default) fails the
	// entire session if any target fails.
	// +optional
	FailureMode FailureMode `json:"failureMode,omitempty"`

	// How tool and prompt names are prefixed with the target name. Resource URIs
	// always retain target routing information when multiplexing and are unaffected.
	// `Conditional` (default) prefixes only when there are multiple targets.
	// `Always` prefixes even with a single target. `Never` exposes unprefixed
	// names and routes calls by looking up which target serves the name;
	// names must be unique across targets.
	// +optional
	PrefixMode PrefixMode `json:"prefixMode,omitempty"`
}

const (
	// Conditional prefixes tool and prompt names only when there are multiple targets.
	PrefixConditional PrefixMode = "Conditional"
	// Always prefixes tool and prompt names, even with a single target.
	PrefixAlways PrefixMode = "Always"
	// Never prefixes tool and prompt names; calls are routed by target lookup.
	// Names must be unique across targets.
	PrefixNever PrefixMode = "Never"
)

// +k8s:enum
type PrefixMode string

const (
	// FailClosed fails the entire MCP session if any target fails.
	FailClosed FailureMode = "FailClosed"
	// FailOpen skips failed targets and continues serving from healthy ones.
	FailOpen FailureMode = "FailOpen"
)

// +k8s:enum
type FailureMode string

// MCP target selection for this backend.
// +kubebuilder:validation:ExactlyOneOf=selector;static
type McpTargetSelector struct {
	// Name of the MCP target.
	// +required
	Name gwv1.SectionName `json:"name"`

	// Label selector used to select `Service` resources.
	// Selected `Service` ports must set `appProtocol: agentgateway.dev/mcp` for
	// streamable HTTP or `appProtocol: agentgateway.dev/mcp-sse` for SSE. Ports
	// without a recognized MCP `appProtocol` value are ignored.
	// If policies are needed on a per-service basis, `AgentgatewayPolicy` can
	// target the desired `Service`.
	// +optional
	Selector *McpSelector `json:"selector,omitempty"`

	// Static MCP destination. When connecting to
	// in-cluster `Service` resources, it is recommended to use `selector`
	// instead.
	// +optional
	Static *McpTarget `json:"static,omitempty"`

	// CEL expression evaluated per request; when it evaluates to false, the
	// target is excluded from the virtual MCP. `mcp.target.name` is available.
	// With `selector`, the condition applies to each selected target.
	// +optional
	Condition *CELExpression `json:"condition,omitempty"`

	// Caching for list responses (`tools/list`, `prompts/list`, ...) that the
	// server does not mark as cacheable for everyone: responses with `private`
	// cache scope, `ttlMs: 0`, or no `ttlMs`. `ttlMs: 0` is what most SDKs send
	// by default, so it is treated like a missing hint. Responses the server
	// marks `public` with a positive `ttlMs` are always cached for that TTL.
	// With `selector`, the cache applies to each selected target.
	// +optional
	ListCache *McpListCache `json:"listCache,omitempty"`
}

type McpListCache struct {
	// How long to cache a response. Capped by the server's `ttlMs` when it
	// is positive.
	// +kubebuilder:validation:XValidation:rule="duration(self) > duration('0s')",message="ttl must be positive"
	// +required
	TTL Duration `json:"ttl"`

	// CEL expression identifying who may share a cached response. Requests
	// that evaluate to the same string share entries; responses are not
	// cached for requests where it does not evaluate to a string. Use verified
	// identity such as `jwt.sub`: a client-controlled value such as a request
	// header lets any client read another user's cached list. To share entries
	// across all requests, use a constant string such as `"'all'"`.
	// +required
	Key CELExpression `json:"key"`
}

const (
	// `Stateful` mode creates an MCP session (via `mcp-session-id`) and
	// internally
	// ensures requests for that session are routed to a consistent backend replica.
	Stateful  SessionRouting = "Stateful"
	Stateless SessionRouting = "Stateless"
)

// +k8s:enum
type SessionRouting string

// +kubebuilder:validation:AtLeastOneFieldSet
type McpSelector struct {
	// `namespace` is the label selector for namespaces that `Service`
	// resources should be selected from. If unset, only the namespace of the
	// `AgentgatewayBackend` is searched.
	// +optional
	Namespace *metav1.LabelSelector `json:"namespaces,omitempty"`

	// `services` is the label selector for which `Service` resources should be
	// selected.
	// +optional
	Service *metav1.LabelSelector `json:"services,omitempty"`
}

// MCP target configuration.
// +kubebuilder:validation:ExactlyOneOf=host;backendRef
// +kubebuilder:validation:XValidation:rule="!has(self.backendRef) || !has(self.policies)",message="mcp target policies may not be used with backendRef"
type McpTarget struct {
	// Hostname or IP address of the MCP target.
	// +optional
	Host *ShortString `json:"host,omitempty"`

	// Namespace-local `Service` resource by name.
	// When set, this replaces `host` only; `port`, `path`, and `protocol`
	// remain configured on this target.
	// +optional
	BackendRef *corev1.LocalObjectReference `json:"backendRef,omitempty"`

	// Port number of the MCP target.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=65535
	// +required
	Port int32 `json:"port"`

	// URL path of the MCP target endpoint.
	// Defaults to `"/sse"` for the `SSE` protocol or `"/mcp"` for the
	// `StreamableHTTP` protocol if not specified.
	// +optional
	Path *LongString `json:"path,omitempty"`

	// Protocol to use for the connection to the MCP
	// target.
	// +optional
	Protocol *MCPProtocol `json:"protocol,omitempty"`

	// Policies for communicating with this backend.
	// Policies may also be set in `AgentgatewayPolicy`, or in the top-level
	// `AgentgatewayBackend`. Policies are merged on a field-level basis, with
	// order: `AgentgatewayPolicy` < `AgentgatewayBackend` < `AgentgatewayBackend` MCP (this field).
	// This field may only be used with host-based static targets, not
	// `backendRef`.
	// +optional
	Policies *BackendSimple `json:"policies,omitempty"`
}

// Protocol to use for an MCP target.
// +k8s:enum
type MCPProtocol string

const (
	// MCPProtocolStreamableHTTP specifies that `StreamableHTTP` must be used as
	// the protocol.
	MCPProtocolStreamableHTTP MCPProtocol = "StreamableHTTP"

	// MCPProtocolSSE specifies that Server-Sent Events (`SSE`) must be used as
	// the protocol.
	MCPProtocolSSE MCPProtocol = "SSE"
)
