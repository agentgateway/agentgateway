package agentgateway

import (
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
)

// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaymodels,verbs=get;list;watch
// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaymodels/status,verbs=get;update;patch

// +kubebuilder:printcolumn:name="Model Match",type=string,JSONPath=".spec.match.model",description="Model name matched from client requests"
// +kubebuilder:printcolumn:name="Age",type=date,JSONPath=".metadata.creationTimestamp",description="The age of the model."

// +genclient
// +kubebuilder:object:root=true
// +kubebuilder:metadata:labels={app=agentgateway,app.kubernetes.io/name=agentgateway}
// +kubebuilder:resource:categories=agentgateway,shortName=agmodel
// +kubebuilder:subresource:status
type AgentgatewayModel struct {
	metav1.TypeMeta `json:",inline"`
	// metadata for the object
	// More info: https://git.k8s.io/community/contributors/devel/sig-architecture/api-conventions.md#metadata
	// +optional
	metav1.ObjectMeta `json:"metadata,omitempty"`

	// Desired model configuration.
	// +required
	Spec AgentgatewayModelSpec `json:"spec"`

	// Current model attachment status.
	// +optional
	Status AgentgatewayModelStatus `json:"status,omitempty"`
}

// +kubebuilder:object:root=true
type AgentgatewayModelList struct {
	metav1.TypeMeta `json:",inline"`
	metav1.ListMeta `json:"metadata,omitempty"`
	Items           []AgentgatewayModel `json:"items"`
}

// +kubebuilder:validation:ExactlyOneOf=provider;virtualModel
// +kubebuilder:validation:XValidation:rule="has(self.provider) || !has(self.baseURL)",message="baseURL requires provider"
// +kubebuilder:validation:XValidation:rule="!has(self.virtualModel) || !has(self.policies)",message="policies cannot be used with virtualModel"
// +kubebuilder:validation:XValidation:rule="!has(self.virtualModel) || !has(self.visibility) || self.visibility != 'Internal'",message="virtual models must be public"
// +kubebuilder:validation:XValidation:rule="!has(self.virtualModel) || !has(self.match) || !has(self.match.model) || !self.match.model.contains('*')",message="virtual model match.model must be an exact name"
// +kubebuilder:validation:XValidation:rule="!has(self.provider) || self.provider != 'Ollama' || has(self.baseURL)",message="ollama requires baseURL"
// +kubebuilder:validation:XValidation:rule="!has(self.baseURL) || (isURL(self.baseURL) && (url(self.baseURL).getScheme() == 'http' || url(self.baseURL).getScheme() == 'https') && url(self.baseURL).getHostname() != \"\")",message="baseURL must be an absolute http or https URL with a host"
// +kubebuilder:validation:XValidation:rule="!has(self.baseURL) || !self.baseURL.matches(\"(?i)^https?://(localhost|[^/]+\\\\.localhost)(:[0-9]+)?(/|$)\")",message="baseURL cannot target localhost, loopback, or link-local addresses"
// +kubebuilder:validation:XValidation:rule="!has(self.baseURL) || !self.baseURL.matches(\"^https?://127(\\\\.[0-9]{1,3}){0,3}(:[0-9]+)?(/|$)\")",message="baseURL cannot target localhost, loopback, or link-local addresses"
// +kubebuilder:validation:XValidation:rule="!has(self.baseURL) || !self.baseURL.matches(\"^https?://169\\\\.254\\\\.[0-9]{1,3}\\\\.[0-9]{1,3}(:[0-9]+)?(/|$)\")",message="baseURL cannot target localhost, loopback, or link-local addresses"
// +kubebuilder:validation:XValidation:rule="!has(self.baseURL) || !self.baseURL.matches(\"(?i)^https?://\\\\[(::1|fe[89ab][0-9a-f:]*)\\\\](:[0-9]+)?(/|$)\")",message="baseURL cannot target localhost, loopback, or link-local addresses"
// +kubebuilder:validation:XValidation:rule="has(self.azure) == (has(self.provider) && self.provider == 'Azure')",message="azure must be set if and only if provider is Azure"
// +kubebuilder:validation:XValidation:rule="has(self.vertexai) == (has(self.provider) && self.provider == 'VertexAI')",message="vertexai must be set if and only if provider is VertexAI"
// +kubebuilder:validation:XValidation:rule="has(self.bedrock) == (has(self.provider) && self.provider == 'Bedrock')",message="bedrock must be set if and only if provider is Bedrock"
// +kubebuilder:validation:XValidation:rule="has(self.custom) == (has(self.provider) && self.provider == 'Custom')",message="custom must be set if and only if provider is Custom"
// +kubebuilder:validation:XValidation:rule="has(self.databricks) == (has(self.provider) && self.provider == 'Databricks')",message="databricks must be set if and only if provider is Databricks"
type AgentgatewayModelSpec struct {
	// Parent resources to which this model attaches. Supported parent kinds are
	// Gateway, ListenerSet, and HTTPRoute.
	//
	// A Gateway or ListenerSet parent attaches the model directly to its
	// listeners. An HTTPRoute parent attaches the model to the referenced rule;
	// sectionName selects a named rule, or the HTTPRoute must contain exactly
	// one rule when sectionName is omitted. The selected rule must use exactly
	// one AgentgatewayModel backend with name "*". If the rule has path matches,
	// they must use PathPrefix matching.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +required
	ParentRefs []gwv1.ParentReference `json:"parentRefs"`

	// Conditions for selecting this model from client requests.
	// +optional
	Match *ModelMatch `json:"match,omitempty"`

	// Controls whether clients can request this model directly. Internal models
	// can only be selected by virtual models. Defaults to Public.
	// +optional
	Visibility ModelVisibility `json:"visibility,omitempty"`

	// Provider serving this concrete model. Provider-specific configuration is
	// set by the corresponding field below when needed.
	// +optional
	Provider *ModelProvider `json:"provider,omitempty"`

	// Provider-specific settings for Azure AI.
	// +optional
	Azure *AzureSettings `json:"azure,omitempty"`

	// Provider-specific settings for Vertex AI.
	// +optional
	VertexAI *VertexAISettings `json:"vertexai,omitempty"`

	// Provider-specific settings for Amazon Bedrock.
	// +optional
	Bedrock *BedrockSettings `json:"bedrock,omitempty"`

	// Provider-specific settings for a custom provider. This mirrors the custom
	// provider on AgentgatewayBackend, including the optional `model` override
	// which is the name sent to the upstream provider.
	//
	// `model` matters for virtual models: each concrete target is addressed by a
	// synthetic match.model (for example `qwen--a`), and without an explicit
	// override that synthetic name would be forwarded upstream.
	// +optional
	Custom *CustomProvider `json:"custom,omitempty"`

	// Provider-specific settings for Databricks.
	// +optional
	Databricks *DatabricksSettings `json:"databricks,omitempty"`

	// BaseURL overrides the provider address and base path prefix. It must use the
	// http or https scheme. Backend policies may override the default TLS
	// configuration. Query parameters, fragments, and user info are not supported.
	// The URL path is the upstream base path and defaults to / when omitted.
	// Provider-specific endpoint paths are appended to this base path.
	// For example, `https://api.openai.com/v1` sends completions to `/v1/chat/completions`,
	// while `https://api.openai.com` sends them to `/chat/completions`.
	// +kubebuilder:validation:Format=uri
	// +optional
	BaseURL *LongString `json:"baseURL,omitempty"`

	// Policies applied to this concrete model.
	// +optional
	Policies *ModelPolicies `json:"policies,omitempty"`

	// Request-time routing among concrete AgentgatewayModel resources.
	// +optional
	VirtualModel *VirtualModel `json:"virtualModel,omitempty"`
}

// ModelPolicies configures a concrete model.
// +kubebuilder:validation:AtLeastOneFieldSet
type ModelPolicies struct {
	// CEL transformations applied to fields in the provider request body.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +listType=map
	// +listMapKey=field
	// +optional
	Transformations []FieldTransformation `json:"transformations,omitempty"`

	// CEL transformations applied to fields in the provider request body.
	// After conversion from one provider format to another, these transformations are applied to the converted request body.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +listType=map
	// +listMapKey=field
	// +optional
	FinalTransformations []FieldTransformation `json:"finalTransformations,omitempty"`

	// Authorization rules that clients must satisfy to use this model.
	// +optional
	Authorization *Authorization `json:"authorization,omitempty"`

	// Credentials used to authenticate requests to this model provider.
	// +optional
	Auth *ModelBackendAuth `json:"auth,omitempty"`

	// External authentication configuration for requests sent to this model provider.
	// Takes precedence over backend-level `extAuth` policies attached at broader
	// scopes (for example, on the parent Gateway or HTTPRoute); at most one
	// backend-level `extAuth` executes per upstream call.
	// +kubebuilder:validation:XValidation:rule="[has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url must be set"
	// +kubebuilder:validation:XValidation:rule="[has(self.grpc),has(self.http)].filter(x,x==true).size() == 1",message="exactly one of the fields in [grpc http] must be set"
	// +optional
	ExtAuth *ExtAuth `json:"extAuth,omitempty"`

	// Health checking and eviction behavior for this model provider.
	// +optional
	Health *Health `json:"health,omitempty"`
	// TLS settings for connections to this model provider.
	// +optional
	TLS *BackendTLS `json:"tls,omitempty"`
	// Proxy tunnel used to reach this model provider.
	// +optional
	Tunnel *BackendTunnel `json:"tunnel,omitempty"`
	// Request and response header changes applied to provider traffic.
	// +optional
	Headers *HeaderModifiers `json:"headers,omitempty"`
	// Guardrails for requests and responses sent to this model provider.
	// +optional
	PromptGuard *AIPromptGuard `json:"promptGuard,omitempty"`
}

// ModelBackendAuth configures credentials for a model provider.
// +kubebuilder:validation:AtMostOneOf=key;secretRef;passthrough;aws;azure;gcp;oauthTokenExchange;oauthClientCredentials
// +kubebuilder:validation:XValidation:rule="has(self.credentials) || has(self.key) || has(self.secretRef) || has(self.passthrough) || has(self.aws) || has(self.azure) || has(self.gcp) || has(self.oauthTokenExchange) || has(self.oauthClientCredentials)",message="must specify credentials, or at most one of key/secretRef/passthrough/aws/azure/gcp/oauthTokenExchange/oauthClientCredentials (credentials may be combined with a primary auth kind)"
// +kubebuilder:validation:XValidation:rule="has(self.location) ? has(self.key) || has(self.secretRef) || has(self.passthrough) : true",message="location may only be set for key, secretRef, or passthrough auth"
type ModelBackendAuth struct {
	// Inline key to use as the value of the `Authorization` header. This option
	// is the least secure; usage of a `Secret` is preferred.
	// +kubebuilder:validation:MaxLength=2048
	// +optional
	InlineKey *string `json:"key,omitempty"`

	// Credential source for the authorization value, defaulting to a Kubernetes
	// `Secret`. By default, the value is read from the `Authorization` key; set
	// `secretRef.key` to override it. A `Bearer ` prefix is stripped only from
	// the default `Authorization` key.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Reuses a client token already validated by another policy. Those policies
	// may strip client credentials; passthrough adds the original token back to
	// the backend request. Without client auth policies, this has no effect.
	// +optional
	Passthrough *BackendAuthPassthrough `json:"passthrough,omitempty"`

	// Explicit AWS authentication method for the model provider. When omitted,
	// default AWS SDK credential discovery is used.
	// +optional
	AWS *AwsAuth `json:"aws,omitempty"`

	// Azure authentication method for the model provider.
	// +optional
	Azure *AzureAuth `json:"azure,omitempty"`

	// Google authentication method for the model provider. When omitted,
	// default Google credential discovery is used.
	// +optional
	GCP *GcpAuth `json:"gcp,omitempty"`

	// OAuth 2.0 token exchange (RFC 8693) / jwt-bearer (RFC 7523)
	// authentication.
	// +optional
	OAuthTokenExchange *OAuthTokenExchange `json:"oauthTokenExchange,omitempty"`

	// OAuth 2.0 client credentials grant (RFC 6749 §4.4) authentication.
	// +optional
	OAuthClientCredentials *OAuthClientCredentials `json:"oauthClientCredentials,omitempty"`

	// Where backend credentials are inserted. If omitted, credentials are
	// written to the `Authorization` header with the `Bearer ` prefix. This
	// applies to `key`, `secretRef`, and `passthrough`. Entries in
	// `credentials` carry their own location.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`

	// Credentials is a list of additional credentials to inject on the backend
	// request. Each entry writes its value to the entry's location.
	// `credentials` is independent of the primary `key`/`secretRef`/`passthrough`
	// mechanism and may be set on its own or alongside it.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=8
	// +listType=atomic
	Credentials []BackendAuthCredential `json:"credentials,omitempty"`
}

func (a *ModelBackendAuth) BackendAuth() *BackendAuth {
	if a == nil {
		return nil
	}
	return &BackendAuth{
		InlineKey:              a.InlineKey,
		SecretRef:              a.SecretRef,
		Passthrough:            a.Passthrough,
		AWS:                    a.AWS,
		Azure:                  a.Azure,
		GCP:                    a.GCP,
		OAuthTokenExchange:     a.OAuthTokenExchange,
		OAuthClientCredentials: a.OAuthClientCredentials,
		Location:               a.Location,
		Credentials:            a.Credentials,
	}
}

// ModelMatch contains conditions for selecting a model.
type ModelMatch struct {
	// Model name matched against client requests. It may be exact, a suffix
	// wildcard such as `gpt-*`, a prefix wildcard such as `*-latest`, or `*`.
	// When omitted, the model matches metadata.name exactly.
	// +kubebuilder:validation:XValidation:rule="!self.contains('*') || (self.indexOf('*') == self.lastIndexOf('*') && (self.indexOf('*') == 0 || self.indexOf('*') == size(self) - 1))",message="model wildcards must be '*', a suffix like 'gpt-*', or a prefix like '*-latest'"
	// +optional
	Model *LongString `json:"model,omitempty"`
}

// ModelProvider identifies the LLM provider serving a concrete model.
// +k8s:enum
type ModelProvider string

const (
	ModelProviderOpenAI      ModelProvider = "OpenAI"
	ModelProviderCopilot     ModelProvider = "Copilot"
	ModelProviderAzure       ModelProvider = "Azure"
	ModelProviderDatabricks  ModelProvider = "Databricks"
	ModelProviderAnthropic   ModelProvider = "Anthropic"
	ModelProviderGemini      ModelProvider = "Gemini"
	ModelProviderVertexAI    ModelProvider = "VertexAI"
	ModelProviderBedrock     ModelProvider = "Bedrock"
	ModelProviderCohere      ModelProvider = "Cohere"
	ModelProviderOllama      ModelProvider = "Ollama"
	ModelProviderBaseten     ModelProvider = "Baseten"
	ModelProviderCerebras    ModelProvider = "Cerebras"
	ModelProviderDeepinfra   ModelProvider = "Deepinfra"
	ModelProviderDeepseek    ModelProvider = "Deepseek"
	ModelProviderGroq        ModelProvider = "Groq"
	ModelProviderHuggingface ModelProvider = "Huggingface"
	ModelProviderMistral     ModelProvider = "Mistral"
	ModelProviderOpenrouter  ModelProvider = "Openrouter"
	ModelProviderTogetherAI  ModelProvider = "TogetherAI"
	ModelProviderXAI         ModelProvider = "XAI"
	ModelProviderFireworks   ModelProvider = "Fireworks"
	ModelProviderMeta        ModelProvider = "Meta"
	ModelProviderPerplexity  ModelProvider = "Perplexity"
	ModelProviderTypesafe    ModelProvider = "Typesafe"
	ModelProviderNebius      ModelProvider = "Nebius"
	ModelProviderCoreWeave   ModelProvider = "CoreWeave"
	ModelProviderWorkersAI   ModelProvider = "WorkersAI"
	ModelProviderCustom      ModelProvider = "Custom"
)

// Visibility of a model to direct client requests.
// +k8s:enum
type ModelVisibility string

const (
	// ModelVisibilityPublic allows direct client requests and includes the model
	// in model discovery responses.
	ModelVisibilityPublic ModelVisibility = "Public"

	// ModelVisibilityInternal allows selection only by virtual models.
	ModelVisibilityInternal ModelVisibility = "Internal"
)

// +kubebuilder:validation:ExactlyOneOf=weighted;failover;conditional;callout
type VirtualModel struct {
	// Weight-based model selection.
	// +optional
	Weighted *WeightedModelRouting `json:"weighted,omitempty"`

	// Priority-based model selection with failover between priority groups.
	// +optional
	Failover *FailoverModelRouting `json:"failover,omitempty"`

	// Ordered condition-based model selection.
	// +optional
	Conditional *ConditionalModelRouting `json:"conditional,omitempty"`

	// Model selection by calling an external HTTP service.
	// +optional
	Callout *CalloutModelRouting `json:"callout,omitempty"`
}

type WeightedModelRouting struct {
	// Model targets and their relative weights. Targets may be concrete or
	// virtual models.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +required
	Targets []WeightedModelTarget `json:"targets"`
}

type WeightedModelTarget struct {
	ModelTargetReference `json:",inline"`

	// Relative traffic weight. Defaults to 1.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=1000000
	// +optional
	Weight int32 `json:"weight,omitempty"`
}

type FailoverModelRouting struct {
	// Concrete model targets grouped by priority. Lower values are preferred.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +required
	Targets []FailoverModelTarget `json:"targets"`
}

type FailoverModelTarget struct {
	ModelTargetReference `json:",inline"`

	// Priority of this target. Lower values are preferred. Targets at the same
	// priority are selected using a score that considers health and latency. The
	// next priority is used only when every target at this priority is degraded.
	// Configure policies.health on concrete target models to customize
	// degradation and eviction behavior.
	// +kubebuilder:validation:Minimum=0
	// +kubebuilder:validation:Maximum=1000000
	// +required
	Priority int32 `json:"priority"`
}

type ConditionalModelRouting struct {
	// Model targets evaluated in order. The first matching condition is
	// selected. One final target may omit when to act as the fallback. Targets
	// may be concrete or virtual models.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +kubebuilder:validation:XValidation:message="conditional targets without when must be last",rule="self.filter(e, !has(e.when)).size() <= 1 && (!self.exists(e, !has(e.when)) || !has(self[size(self) - 1].when))"
	// +required
	Targets []ConditionalModelTarget `json:"targets"`
}

type ConditionalModelTarget struct {
	ModelTargetReference `json:",inline"`

	// CEL expression that must evaluate to true for this target to be selected.
	// Omit only on the final fallback target.
	// +optional
	When *CELExpression `json:"when,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
type CalloutModelRouting struct {
	// Service that selects the model. Supported types: `Service` and `Backend`.
	// A `url` may include the request path, such as `https://router.example.com/v1/route`.
	// The callout request is sent with the `POST` method.
	PolicyBackendEndpoint `json:",inline"`

	// Headers to set on the callout request, computed from CEL expressions.
	// Keys may be header names or the `:path`, `:method`, and `:authority`
	// pseudo-headers.
	// +kubebuilder:validation:MaxProperties=64
	// +optional
	Headers map[string]CELExpression `json:"headers,omitempty"`

	// CEL expression that computes the callout request body. Strings and bytes
	// are used directly; other values are JSON-encoded. If unset, the original
	// request body is forwarded.
	// +optional
	Body *CELExpression `json:"body,omitempty"`

	// CEL expressions that compute request payload fields from the callout
	// response, overriding existing values. `callout.headers` holds the response
	// headers and `callout.body` the decoded JSON response body. `model` is
	// required and selects the concrete model name, which is matched against the
	// effective match.model of models attached to the same listener.
	// +kubebuilder:validation:MinProperties=1
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="has(self.model)",message="transformation must set model"
	// +required
	Transformation map[string]CELExpression `json:"transformation"`

	// Model used when the callout fails, returns a non-2xx or non-JSON
	// response, or selects an unknown model. `transformation` is not applied to
	// the fallback. If unset, the request is rejected.
	// +optional
	Fallback *ModelTargetReference `json:"fallback,omitempty"`

	// Reuse callout responses using CEL expressions as the cache key. On a cache
	// hit, `transformation` is evaluated against the cached response. Keying on
	// a session identifier makes routing sticky for that session.
	// +optional
	Cache *CalloutCache `json:"cache,omitempty"`
}

type CalloutCache struct {
	// Ordered list of CEL expressions evaluated against the request to
	// construct the cache key.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +required
	Key []CELExpression `json:"key"`

	// Duration string, such as `5m`, or a CEL expression that returns the
	// duration that a cached callout response may be reused, or a timestamp
	// when it expires. The expression is evaluated with `callout` available,
	// before `transformation` is applied.
	// +required
	TTL CELExpression `json:"ttl"`

	// Maximum number of callout responses to keep in the cache. If unset, this
	// defaults to 10000.
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxEntries *uint32 `json:"maxEntries,omitempty"`
}

type ModelTargetReference struct {
	// Same-namespace model resource selected by this target.
	// +required
	ModelRef ModelObjectReference `json:"modelRef"`

	// Concrete model name selected through the referenced model. It is required
	// when modelRef points to a wildcard match.model. When omitted, the referenced
	// model's exact effective match.model is used.
	// +optional
	Model *LongString `json:"model,omitempty"`
}

// Current attachment status for an AgentgatewayModel.
type AgentgatewayModelStatus struct {
	// Status for each Gateway parent to which this model is attached.
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Parents []gwv1.RouteParentStatus `json:"parents,omitempty"`
}

// References a same-namespace model resource. When group and kind are omitted,
// the reference selects a model of the referring model's own kind.
// +kubebuilder:validation:XValidation:rule="has(self.group) == has(self.kind)",message="group and kind must be set together"
type ModelObjectReference struct {
	// API group of the referenced model, such as `agentgateway.dev`.
	// +optional
	Group *gwv1.Group `json:"group,omitempty"`

	// Kind of the referenced model, such as `AgentgatewayModel`.
	// +optional
	Kind *gwv1.Kind `json:"kind,omitempty"`

	// Name of the referenced model.
	// +required
	Name gwv1.ObjectName `json:"name"`
}
