package agentgateway

import (
	"encoding/json"
	"iter"
	"log/slog"
	"math"
	"time"

	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	"k8s.io/apimachinery/pkg/api/resource"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
)

// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaypolicies,verbs=get;list;watch
// +kubebuilder:rbac:groups=agentgateway.dev,resources=agentgatewaypolicies/status,verbs=get;update;patch

// +kubebuilder:printcolumn:name="Accepted",type=string,JSONPath=".status.ancestors[*].conditions[?(@.type=='Accepted')].status",description="Agentgateway policy acceptance status"
// +kubebuilder:printcolumn:name="Attached",type=string,JSONPath=".status.ancestors[*].conditions[?(@.type=='Attached')].status",description="Agentgateway policy attachment status"
// +kubebuilder:printcolumn:name="Age",type=date,JSONPath=`.metadata.creationTimestamp`

// +genclient
// +kubebuilder:object:root=true
// +kubebuilder:metadata:labels={app=agentgateway,app.kubernetes.io/name=agentgateway}
// +kubebuilder:resource:categories=agentgateway,shortName=agpol
// +kubebuilder:subresource:status
// +kubebuilder:metadata:labels="gateway.networking.k8s.io/policy=Direct"
type AgentgatewayPolicy struct {
	metav1.TypeMeta `json:",inline"`
	// metadata for the object
	// More info: https://git.k8s.io/community/contributors/devel/sig-architecture/api-conventions.md#metadata
	// +optional
	metav1.ObjectMeta `json:"metadata,omitempty"`

	// Desired policy configuration.
	// +required
	Spec AgentgatewayPolicySpec `json:"spec"`

	// Current policy status.
	// +optional
	Status gwv1.PolicyStatus `json:"status,omitzero"`
	// TODO: embed this into a typed Status field when
	// https://github.com/kubernetes/kubernetes/issues/131533 is resolved
}

// +kubebuilder:object:root=true
type AgentgatewayPolicyList struct {
	metav1.TypeMeta `json:",inline"`
	metav1.ListMeta `json:"metadata,omitempty"`
	Items           []AgentgatewayPolicy `json:"items"`
}

// +kubebuilder:validation:ExactlyOneOf=targetRefs;targetSelectors
// +kubebuilder:validation:XValidation:rule="has(self.traffic) || has(self.frontend) || has(self.backend)",message="At least one of traffic, frontend, or backend must be provided."
// +kubebuilder:validation:XValidation:rule="!has(self.strategy) || !has(self.strategy.inheritance) || (has(self.traffic) && !has(self.frontend) && !has(self.backend))",message="strategy.inheritance may only be set on traffic policies"
// +kubebuilder:validation:XValidation:rule="!has(self.backend) || !has(self.backend.mcp) || ((!has(self.targetRefs) || !self.targetRefs.exists(t, t.kind == 'Service')) && (!has(self.targetSelectors) || !self.targetSelectors.exists(t, t.kind == 'Service')))",message="backend.mcp may not be used with a Service target"
// +kubebuilder:validation:XValidation:rule="!has(self.backend) || !has(self.backend.mcp) || ((!has(self.targetRefs) || !self.targetRefs.exists(t, t.kind == 'AgentgatewayBackend' && has(t.sectionName))) && (!has(self.targetSelectors) || !self.targetSelectors.exists(t, t.kind == 'AgentgatewayBackend' && has(t.sectionName))))",message="backend.mcp may not target an AgentgatewayBackend sectionName"
// +kubebuilder:validation:XValidation:rule="!has(self.backend) || !has(self.backend.ai) || ((!has(self.targetRefs) || !self.targetRefs.exists(t, t.kind == 'Service')) && (!has(self.targetSelectors) || !self.targetSelectors.exists(t, t.kind == 'Service')))",message="backend.ai may not be used with a Service target"
// +kubebuilder:validation:XValidation:rule="!has(self.backend) || !has(self.backend.sessionAffinity) || ((!has(self.targetRefs) || !self.targetRefs.exists(t, t.kind == 'AgentgatewayBackend' && has(t.sectionName))) && (!has(self.targetSelectors) || !self.targetSelectors.exists(t, t.kind == 'AgentgatewayBackend' && has(t.sectionName))))",message="backend.sessionAffinity must target the whole AgentgatewayBackend, not an individual AI provider"
// +kubebuilder:validation:XValidation:rule="!(has(self.traffic) && has(self.traffic.jwtAuthentication) && has(self.backend) && has(self.backend.mcp) && has(self.backend.mcp.authentication))",message="traffic.jwtAuthentication may not be used with backend.mcp.authentication in the same policy"
// +kubebuilder:validation:XValidation:rule="has(self.frontend) && has(self.targetRefs) ? self.targetRefs.all(t, t.kind == 'Gateway') : true",message="the 'frontend' field can only target a Gateway"
// +kubebuilder:validation:XValidation:rule="has(self.frontend) && has(self.targetSelectors) ? self.targetSelectors.all(t, t.kind == 'Gateway') : true",message="the 'frontend' field can only target a Gateway"
// +kubebuilder:validation:XValidation:rule="has(self.frontend) && (has(self.frontend.tcp) || has(self.frontend.networkAuthorization) || has(self.frontend.tls) || has(self.frontend.http) || has(self.frontend.proxyProtocol) || has(self.frontend.connect)) && has(self.targetRefs) ? self.targetRefs.all(t, !has(t.sectionName)) : true",message="frontend tcp, networkAuthorization, tls, http, proxyProtocol, and connect policies may only target a Gateway or port, not a listener (sectionName)"
// +kubebuilder:validation:XValidation:rule="has(self.frontend) && (has(self.frontend.tcp) || has(self.frontend.networkAuthorization) || has(self.frontend.tls) || has(self.frontend.http) || has(self.frontend.proxyProtocol) || has(self.frontend.connect)) && has(self.targetSelectors) ? self.targetSelectors.all(t, !has(t.sectionName)) : true",message="frontend tcp, networkAuthorization, tls, http, proxyProtocol, and connect policies may only target a Gateway or port, not a listener (sectionName)"
// +kubebuilder:validation:XValidation:rule="has(self.targetRefs) && self.targetRefs.exists(t, has(t.port)) ? (has(self.frontend) && !has(self.traffic) && !has(self.backend)) : true",message="port may only be set on frontend-only policies (not traffic or backend)"
// +kubebuilder:validation:XValidation:rule="has(self.targetSelectors) && self.targetSelectors.exists(t, has(t.port)) ? (has(self.frontend) && !has(self.traffic) && !has(self.backend)) : true",message="port may only be set on frontend-only policies (not traffic or backend)"
// +kubebuilder:validation:XValidation:rule="has(self.traffic) && has(self.targetRefs) ? self.targetRefs.all(t, t.kind in ['Gateway', 'HTTPRoute', 'GRPCRoute', 'ListenerSet', 'InferencePool']) : true",message="the 'traffic' field can only target a Gateway, ListenerSet, GRPCRoute, HTTPRoute, or InferencePool"
// +kubebuilder:validation:XValidation:rule="has(self.traffic) && has(self.targetSelectors) ? self.targetSelectors.all(t, t.kind in ['Gateway', 'HTTPRoute', 'GRPCRoute', 'ListenerSet', 'InferencePool']) : true",message="the 'traffic' field can only target a Gateway, ListenerSet, GRPCRoute, HTTPRoute, or InferencePool"
// +kubebuilder:validation:XValidation:rule="has(self.targetRefs) && has(self.traffic) && has(self.traffic.phase) && self.traffic.phase == 'PreRouting' ? self.targetRefs.all(t, t.kind in ['Gateway', 'ListenerSet']) : true",message="the 'traffic.phase=PreRouting' field can only target a Gateway or ListenerSet"
// +kubebuilder:validation:XValidation:rule="has(self.targetSelectors) && has(self.traffic) && has(self.traffic.phase) && self.traffic.phase == 'PreRouting' ? self.targetSelectors.all(t, t.kind in ['Gateway', 'ListenerSet']) : true",message="the 'traffic.phase=PreRouting' field can only target a Gateway or ListenerSet"
// +kubebuilder:validation:XValidation:rule="!has(self.targetRefs) || self.targetRefs.all(t, t.kind != 'Service' || !has(t.sectionName) || (int(t.sectionName) >= 1 && int(t.sectionName) <= 65535))",message="Service sectionName must be a numeric port from 1 to 65535"
// +kubebuilder:validation:XValidation:rule="!has(self.targetSelectors) || self.targetSelectors.all(t, t.kind != 'Service' || !has(t.sectionName) || (int(t.sectionName) >= 1 && int(t.sectionName) <= 65535))",message="Service sectionName must be a numeric port from 1 to 65535"
type AgentgatewayPolicySpec struct {
	// Target resources to attach the
	// policy to.
	//
	// +listType=atomic
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:rule="self.all(r, (r.kind == 'Service' && r.group == '') || (r.kind == 'AgentgatewayBackend' && r.group == 'agentgateway.dev') || (r.kind in ['Gateway', 'HTTPRoute', 'GRPCRoute'] && r.group == 'gateway.networking.k8s.io') || (r.kind == 'ListenerSet' && r.group == 'gateway.networking.k8s.io') || (r.kind == 'InferencePool' && r.group == 'inference.networking.k8s.io'))",message="targetRefs may only reference Gateway, HTTPRoute, GRPCRoute, ListenerSet, Service, AgentgatewayBackend, or InferencePool resources"
	// +kubebuilder:validation:XValidation:message="Only one Kind of targetRef can be set on one policy",rule="self.all(l1, !self.exists(l2, l1.kind != l2.kind))"
	// +optional
	TargetRefs []LocalPolicyTargetReferenceWithSectionName `json:"targetRefs,omitempty"`

	// Target selectors used to select resources to attach the policy to.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:rule="self.all(r, (r.kind == 'Service' && r.group == '') || (r.kind == 'AgentgatewayBackend' && r.group == 'agentgateway.dev') || (r.kind in ['Gateway', 'HTTPRoute', 'GRPCRoute'] && r.group == 'gateway.networking.k8s.io') || (r.kind == 'ListenerSet' && r.group == 'gateway.networking.k8s.io') || (r.kind == 'InferencePool' && r.group == 'inference.networking.k8s.io'))",message="targetRefs may only reference Gateway, HTTPRoute, GRPCRoute, ListenerSet, Service, AgentgatewayBackend, or InferencePool resources"
	// +kubebuilder:validation:XValidation:message="Only one Kind of targetRef can be set on one policy",rule="self.all(l1, !self.exists(l2, l1.kind != l2.kind))"
	// +optional
	TargetSelectors []LocalPolicyTargetSelectorWithSectionName `json:"targetSelectors,omitempty"`

	// Policy merge and conflict resolution strategy.
	//
	// Strategy settings apply to the policy object as a whole. Individual strategy fields may
	// only be valid for specific policy kinds; for example, inheritance is only valid when this
	// policy contains traffic settings.
	// +optional
	Strategy *PolicyStrategy `json:"strategy,omitempty"`

	// Settings for how to handle incoming traffic.
	//
	// A frontend policy can only target a `Gateway`. `Listener` and
	// `ListenerSet` are not valid targets.
	//
	// When multiple policies are selected for a given request, they are merged on a field-level basis, but not a deep
	// merge. For example, policy A sets `tcp` and `tls`, and policy B sets
	// `tls`; the effective policy would be `tcp` from policy A, and `tls` from
	// policy B.
	// +optional
	Frontend *Frontend `json:"frontend,omitempty"`

	// Traffic processing settings. Can target a Gateway, ListenerSet, HTTPRoute, GRPCRoute, or
	// InferencePool. Use `sectionName` to select a listener or route rule. By default, route rules
	// take precedence over routes, routes over listeners, and listeners over gateways.
	// +optional
	Traffic *Traffic `json:"traffic,omitempty"`

	// Connection policies for destination backends. For fields such as TLS, precedence from
	// highest to lowest is route rule, route, Service port or backend section (AI provider or MCP
	// target), Service or backend, listener, then gateway. Authorization rules accumulate and AI
	// settings have their own merge rules. Use `sectionName` for a listener, route rule, numeric
	// Service port, or AI provider or MCP target name.
	// +optional
	Backend *BackendFull `json:"backend,omitempty"`
}

type PolicyStrategy struct {
	// Traffic policies only. With `Default` (or unset), more-specific attachments can override
	// these settings. With `Override`, they cannot override the policy types set here, but can
	// still add other types.
	//
	// +optional
	Inheritance *PolicyInheritance `json:"inheritance,omitempty"`
}

// How a traffic policy affects policy inheritance across attachment
// specificity levels.
// +k8s:enum
type PolicyInheritance string

const (
	// PolicyInheritanceDefault allows the normal traffic policy merge order, where more-specific
	// policies may override fields from less-specific policies.
	PolicyInheritanceDefault PolicyInheritance = "Default"
	// PolicyInheritanceOverride locks the traffic policy types configured at this attachment.
	PolicyInheritanceOverride PolicyInheritance = "Override"
)

type BackendSimple struct {
	// Settings for managing TCP connections to the backend
	// +optional
	TCP *BackendTCP `json:"tcp,omitempty"`
	// Originates TLS to the backend. An empty object uses system trust roots and the destination
	// as SNI.
	// +optional
	TLS *BackendTLS `json:"tls,omitempty"`
	// Settings for managing HTTP requests to the backend
	// +optional
	HTTP *BackendHTTP `json:"http,omitempty"`

	// Settings for managing tunnel connections to the backend, like `HTTPS_PROXY`
	// +optional
	Tunnel *BackendTunnel `json:"tunnel,omitempty"`

	// Settings for managing authentication to the backend
	// +optional
	Auth *BackendAuth `json:"auth,omitempty"`
}

// Configures best-effort session affinity using an existing request attribute.
type SessionAffinity struct {
	// CEL expression evaluated against request state. It must return a string or bytes value.
	// For example, `request.headers["x-session-id"]` or `string(source.address)`.
	// +required
	Source CELExpression `json:"source"`
}

// PolicyBackendEndpoint identifies a backend used by policy features.
type PolicyBackendEndpoint struct {
	// Backend for this policy; mutually exclusive with `url`.
	// +optional
	BackendRef *gwv1.BackendObjectReference `json:"backendRef,omitempty"`

	// HTTP(S) endpoint for this policy; mutually exclusive with `backendRef`. `https` enables
	// backend TLS. The host is used as-is, so a Service hostname gets no Service policies or load
	// balancing.
	// +kubebuilder:validation:Pattern=`^https?://[^/?#@]+(/[^?#]*)?$`
	// +optional
	URL *LongString `json:"url,omitempty"`
}

// BackendConnectionPolicy configures common connection behavior for auxiliary backend calls.
type BackendConnectionPolicy struct {
	// Settings for managing TCP connections to the backend
	// +optional
	TCP *BackendTCP `json:"tcp,omitempty"`

	// Originates TLS to the backend. An empty object uses system trust roots and the destination
	// as SNI.
	// +optional
	TLS *BackendTLS `json:"tls,omitempty"`

	// Settings for managing HTTP requests to the backend
	// +optional
	HTTP *BackendHTTP `json:"http,omitempty"`

	// Settings for managing tunnel connections to the backend, like `HTTPS_PROXY`
	// +optional
	Tunnel *BackendTunnel `json:"tunnel,omitempty"`
}

func (p BackendConnectionPolicy) backendSimple(auth *BackendAuth) *BackendSimple {
	return &BackendSimple{
		TCP:    p.TCP,
		TLS:    p.TLS,
		HTTP:   p.HTTP,
		Tunnel: p.Tunnel,
		Auth:   auth,
	}
}

// OpenAIModerationPolicy configures calls to the OpenAI Moderation API.
// +kubebuilder:validation:AtLeastOneFieldSet
type OpenAIModerationPolicy struct {
	BackendConnectionPolicy `json:",inline"`

	// Settings for authenticating to OpenAI.
	// +optional
	Auth *OpenAIModerationAuth `json:"auth,omitempty"`
}

func (p *OpenAIModerationPolicy) BackendSimple() *BackendSimple {
	if p == nil {
		return nil
	}
	return p.BackendConnectionPolicy.backendSimple(p.Auth.BackendAuth())
}

// BedrockGuardrailsPolicy configures calls to AWS Bedrock Guardrails.
// +kubebuilder:validation:AtLeastOneFieldSet
type BedrockGuardrailsPolicy struct {
	BackendConnectionPolicy `json:",inline"`

	// Settings for authenticating to AWS Bedrock Guardrails.
	// +optional
	Auth *BedrockGuardrailsAuth `json:"auth,omitempty"`
}

func (p *BedrockGuardrailsPolicy) BackendSimple() *BackendSimple {
	if p == nil {
		return nil
	}
	return p.BackendConnectionPolicy.backendSimple(p.Auth.BackendAuth())
}

// GoogleModelArmorPolicy configures calls to Google Model Armor.
// +kubebuilder:validation:AtLeastOneFieldSet
type GoogleModelArmorPolicy struct {
	BackendConnectionPolicy `json:",inline"`

	// Settings for authenticating to Google Model Armor.
	// +optional
	Auth *GoogleModelArmorAuth `json:"auth,omitempty"`
}

func (p *GoogleModelArmorPolicy) BackendSimple() *BackendSimple {
	if p == nil {
		return nil
	}
	return p.BackendConnectionPolicy.backendSimple(p.Auth.BackendAuth())
}

// PromptGuardPolicy configures calls to a prompt guard provider.
// +kubebuilder:validation:AtLeastOneFieldSet
type PromptGuardPolicy struct {
	BackendConnectionPolicy `json:",inline"`

	// Settings for authenticating to the prompt guard provider.
	// +optional
	Auth *PromptGuardAuth `json:"auth,omitempty"`

	// Retry calls to the prompt guard provider. Each attempt has its own request
	// timeout (`http.requestTimeout`), so a provider that keeps timing out can take
	// `(attempts + 1) × timeout` plus backoffs. Retries multiply with route retries.
	// +optional
	Retry *Retry `json:"retry,omitempty"`
}

func (p *PromptGuardPolicy) BackendSimple() *BackendSimple {
	if p == nil {
		return nil
	}
	return p.BackendConnectionPolicy.backendSimple(p.Auth.BackendAuth())
}

type Health struct {
	// CEL expression that determines whether a response indicates an unhealthy backend.
	// When the expression evaluates to true, the backend is considered unhealthy and may be evicted.
	//
	// For example, to evict on 5xx responses: `response.code >= 500`.
	//
	// When unset, any 5xx response, or a connection failure, is treated as unhealthy.
	// This default lowers the backend's health score but does not trigger eviction on its own.
	//
	// +optional
	UnhealthyCondition *CELExpression `json:"unhealthyCondition,omitempty"`

	// Settings for evicting unhealthy backends.
	// +optional
	Eviction *BackendEviction `json:"eviction,omitempty"`
}

// Settings for evicting unhealthy backends.
type BackendEviction struct {
	// Base time a backend should be evicted after being marked unhealthy.
	// Subsequent evictions use multiplicative backoff (duration * times_evicted).
	// If all endpoints are evicted, the load balancer falls back to returning evicted endpoints
	// rather than failing entirely.
	// If unset, defaults to `3s`.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="duration must be at least 1 second"
	// +optional
	Duration *Duration `json:"duration,omitempty"`

	// Health score from 0 to 100 assigned to a backend when it returns from eviction.
	// For gradual recovery, set below 100; for full recovery immediately, set 100.
	// If unset, the backend resumes with the health it had when evicted.
	//
	// +kubebuilder:validation:Minimum=0
	// +kubebuilder:validation:Maximum=100
	// +optional
	RestoreHealth *int32 `json:"restoreHealth,omitempty"`

	// Number of consecutive unhealthy responses required before the backend is evicted.
	// For example, a value of 5 means the backend must receive 5 unhealthy responses in a row before being evicted.
	// When both consecutiveFailures and healthThreshold are set, the backend is evicted when either condition is met.
	// When neither is set, a single unhealthy response can trigger eviction.
	//
	// +kubebuilder:validation:Minimum=0
	// +optional
	ConsecutiveFailures *int32 `json:"consecutiveFailures,omitempty"`

	// EWMA health score threshold, from 0 to 100. When set, a backend is evicted
	// only if its computed health drops below this value after an unhealthy
	// response (e.g. 50 evicts when EWMA health falls below 50%). Unlike
	// consecutiveFailures, this sliding-window average lets a single success delay
	// eviction. If both are set, either condition evicts; if neither, a single
	// unhealthy response evicts.
	//
	// +kubebuilder:validation:Minimum=0
	// +kubebuilder:validation:Maximum=100
	// +optional
	HealthThreshold *int32 `json:"healthThreshold,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type BackendWithAI struct {
	BackendSimple `json:",inline"`

	// Authorization rules that clients must satisfy after this AI provider is selected.
	// +optional
	Authorization *Authorization `json:"authorization,omitempty"`

	// Settings for AI workloads. This is only applicable when
	// connecting to a `Backend` of type `ai`.
	// +optional
	AI *BackendAI `json:"ai,omitempty"`

	// Mutates and transforms requests and responses sent to and from the backend.
	// +optional
	Transformation *Transformation `json:"transformation,omitempty"`

	// Settings for passive and active health checking.
	// +optional
	Health *Health `json:"health,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type BackendFull struct {
	BackendSimple `json:",inline"`

	// Authorization rules that clients must satisfy after this backend is selected.
	// Unlike traffic authorization, this policy is evaluated against the request
	// associated with the selected destination backend. It runs before backend
	// authentication and before request modifications from `backendRef` filters and
	// backend policies, such as URL rewrites, header modifiers, and transformations.
	// +optional
	Authorization *Authorization `json:"authorization,omitempty"`

	// Configures best-effort session affinity using an existing request attribute.
	// For AI backends, this applies across the backend's provider groups and must not
	// be configured on an individual provider.
	// +optional
	SessionAffinity *SessionAffinity `json:"sessionAffinity,omitempty"`

	// Settings for AI workloads. This is only applicable when
	// connecting to a `Backend` of type `ai`.
	// +optional
	AI *BackendAI `json:"ai,omitempty"`

	// Settings for MCP workloads. This is only applicable when
	// connecting to a `Backend` of type `mcp`.
	// +optional
	MCP *BackendMCP `json:"mcp,omitempty"`

	// Mutates and transforms requests and responses sent to and from the backend.
	// +optional
	Transformation *Transformation `json:"transformation,omitempty"`

	// Settings for passive and active health checking.
	// +optional
	Health *Health `json:"health,omitempty"`

	// External authentication configuration for requests
	// sent to this backend.
	// +optional
	// +kubebuilder:validation:XValidation:rule="[has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url must be set"
	ExtAuth *ExtAuth `json:"extAuth,omitempty"`
}

// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=64
type TinyString = string

// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=256
type ShortString = string

// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=1024
type LongString = string

// Duration is a string value representing a duration in time. The format is a
// strict subset of the syntax parsed by time.ParseDuration, as specified by GEP-2257.
// +kubebuilder:validation:Type=string
// +kubebuilder:validation:MaxLength=32
// +kubebuilder:validation:Pattern=`^([0-9]{1,5}(h|m|s|ms)){1,4}$`
type Duration struct {
	time.Duration `json:"-"`
}

func (d *Duration) UnmarshalJSON(b []byte) error {
	var str string
	if err := json.Unmarshal(b, &str); err != nil {
		return err
	}
	pd, err := time.ParseDuration(str)
	if err != nil {
		return err
	}
	d.Duration = pd
	return nil
}

func (d Duration) MarshalJSON() ([]byte, error) {
	return json.Marshal(d.Duration.String())
}

// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=253
// +kubebuilder:validation:Pattern=`^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$`
type SNI = string

// QuantityPattern matches the quantities the API accepts: those resource.ParseQuantity
// decodes in bounded time, with a decimal exponent of at most 18. crdgen applies it to
// resource.Quantity fields, and the deployer to quantities in free-form overlays.
const QuantityPattern = `^[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)(([KMGTPE]i)|[numkMGTPE]|[eE](\+?0*([0-9]|1[0-8])|-0*[0-9]))?$`

// Byte quantity that must fit in the data plane size limit.
// +kubebuilder:validation:XIntOrString
// +kubebuilder:validation:MaxLength=32
// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:Pattern=`^[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)(([KMGTPE]i)|[numkMGTPE]|[eE](\+?0*([0-9]|1[0-8])|-0*[0-9]))?$`
// +kubebuilder:validation:XValidation:rule="(self >= 1 && self <= 4294967295) || self.size() > 0",message="value must be at least 1 byte and fit within uint32"
type ByteSize struct {
	Value *resource.Quantity `json:"-"`
}

// ClampedValue returns the quantity as a uint32, clamping values to 0..MaxUint32.
func (b *ByteSize) ClampedValue() *uint32 {
	if b == nil || b.Value == nil {
		return nil
	}
	v := b.Value.Value()
	if v < 0 {
		return new(uint32(0))
	}
	if v > math.MaxUint32 {
		return new(uint32(math.MaxUint32))
	}
	return new(uint32(v))
}

func (b ByteSize) MarshalJSON() ([]byte, error) {
	if b.Value == nil {
		return []byte("null"), nil
	}
	return b.Value.MarshalJSON()
}

func (b *ByteSize) UnmarshalJSON(data []byte) error {
	var q resource.Quantity
	if err := q.UnmarshalJSON(data); err != nil {
		// Invalid byte sizes must not block informer decoding. CEL cannot validate
		// this safely until the quantity cost bug is fixed, so treat it as unset.
		slog.Warn("failed to unmarshal quantity, ignoring", "value", string(data), "error", err)
		b.Value = nil
		return nil
	}
	b.Value = &q
	return nil
}

func (b ByteSize) DeepCopy() ByteSize {
	if b.Value == nil {
		return ByteSize{}
	}
	q := b.Value.DeepCopy()
	return ByteSize{Value: &q}
}

// +k8s:enum
type InsecureTLSMode string

const (
	// InsecureTLSModeInsecure disables all TLS verification
	InsecureTLSModeAll InsecureTLSMode = "All"
	// InsecureTLSModeHostname enables verifying the CA certificate, but disables verification of the hostname/SAN.
	// Note this is still, generally, very "insecure" as the name suggests.
	InsecureTLSModeHostname InsecureTLSMode = "Hostname"
)

// Same-namespace ConfigMap or Secret holding a PEM CA bundle.
//
// +structType=atomic
type LocalCACertificateRef struct {
	// Name of the referenced CA certificate source.
	// +required
	Name gwv1.ObjectName `json:"name"`

	// Kind of the referenced CA certificate source. Omitted defaults to ConfigMap.
	// +kubebuilder:validation:Enum=ConfigMap;Secret
	// +optional
	Kind string `json:"kind,omitempty"`

	// Key within the referenced source holding the PEM-encoded CA bundle.
	// Omitted defaults to `ca.crt`.
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=253
	// +kubebuilder:validation:Pattern=`^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$`
	// +optional
	Key string `json:"key,omitempty"`
}

// BackendTLSCertificateSource selects where the gateway's client identity and trust roots come
// from when originating TLS to a backend.
// +k8s:enum
type BackendTLSCertificateSource string

const (
	// BackendTLSCertificateSourceInline uses the inline `mtlsCertificateRef`/`caCertificateRefs`
	// (or the system trust roots when unset). This is the default.
	BackendTLSCertificateSourceInline BackendTLSCertificateSource = "Inline"
	// BackendTLSCertificateSourceSPIFFE sources the gateway's X.509-SVID and trust bundle from
	// the SPIFFE Workload API (mutual TLS).
	BackendTLSCertificateSourceSPIFFE BackendTLSCertificateSource = "SPIFFE"
)

// +kubebuilder:validation:AtMostOneOf=verifySubjectAltNames;insecureSkipVerify
// +kubebuilder:validation:XValidation:rule="has(self.insecureSkipVerify) && self.insecureSkipVerify == 'All' ? !has(self.caCertificateRefs) : true",message="insecureSkipVerify All and caCertificateRefs may not be set together"
// +kubebuilder:validation:XValidation:rule="has(self.insecureSkipVerify) ? !has(self.verifySubjectAltNames) : true",message="insecureSkipVerify and verifySubjectAltNames may not be set together"
// +kubebuilder:validation:XValidation:rule="!has(self.caCertificateRefs) || !has(self.mtlsCertificateRef) || !self.mtlsCertificateRef.exists(r, has(r.kind) && r.kind == 'File')",message="caCertificateRefs may not be combined with a File mtlsCertificateRef; use file.root instead"
// +kubebuilder:validation:XValidation:rule="!has(self.certificateSource) || self.certificateSource != 'SPIFFE' || (!has(self.mtlsCertificateRef) && !has(self.caCertificateRefs) && !has(self.insecureSkipVerify))",message="certificateSource SPIFFE may not be combined with mtlsCertificateRef, caCertificateRefs, or insecureSkipVerify"
type BackendTLS struct {
	// Source for the gateway's client identity and trust roots (`Inline` default, or `SPIFFE`).
	//
	// +optional
	CertificateSource *BackendTLSCertificateSource `json:"certificateSource,omitempty"`

	// Client identity for `Inline` mutual TLS. Supply `tls.crt` and `tls.key` in the credential
	// (a Secret by default), or use pod files with kind `File`. Omitting this reference in
	// `Inline` mode sends no client certificate. `SPIFFE` supplies its own identity.
	//
	// +listType=atomic
	// +kubebuilder:validation:MaxItems=1
	// +optional
	MtlsCertificateRef []BackendTLSCertificateRef `json:"mtlsCertificateRef,omitempty"`
	// Trust roots for `Inline` TLS; they take precedence over the mTLS credential's `ca.crt`. Not
	// allowed with a `File` credential (use `file.root`). Defaults to system roots. `SPIFFE` uses
	// its workload trust bundle.
	//
	// +listType=atomic
	// +kubebuilder:validation:MaxItems=1
	// +optional
	CACertificateRefs []LocalCACertificateRef `json:"caCertificateRefs,omitempty"`

	// Skips backend certificate verification (insecure). `All` disables all verification;
	// `Hostname` checks the CA chain but ignores hostname/SAN mismatches, so prefer
	// `verifySubjectAltNames`.
	//
	// +optional
	InsecureSkipVerify *InsecureTLSMode `json:"insecureSkipVerify,omitempty"`

	// SNI for the TLS handshake. Defaults to the destination hostname.
	// +optional
	Sni *SNI `json:"sni,omitempty"`

	// SANs accepted for the server certificate; defaults to the destination hostname.
	// With SPIFFE, accepts DNS names or SPIFFE IDs; only SPIFFE IDs select federated bundles.
	// If omitted with SPIFFE, accepts any SVID in the local trust domain.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	VerifySubjectAltNames []ShortString `json:"verifySubjectAltNames,omitempty"`

	// ALPN protocols for the TLS handshake. Defaults to `["h2", "http/1.1"]`.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	AlpnProtocols *[]TinyString `json:"alpnProtocols,omitempty"`

	// Ordered list of key exchange groups for a TLS connection.
	// For example: `X25519_MLKEM768,X25519`.
	// +optional
	KeyExchangeGroups []KeyExchangeGroup `json:"keyExchangeGroups,omitempty"`
}

// Client credential: a same-namespace `Secret`, a custom credential (`group`/`kind`), or files
// (kind `File`).
//
// +structType=atomic
// +kubebuilder:validation:XValidation:rule="has(self.kind) && self.kind == 'File' ? (has(self.file) && !has(self.name) && !has(self.group)) : (has(self.name) && !has(self.file))",message="kind File requires file and no name/group; any other kind requires name and no file"
// +kubebuilder:validation:XValidation:rule="(!has(self.group) || size(self.group) == 0) ? (!has(self.kind) || size(self.kind) == 0 || self.kind == 'Secret' || self.kind == 'File') : (has(self.kind) && size(self.kind) > 0)",message="custom credential refs must set both group and kind"
type BackendTLSCertificateRef struct {
	// Name of the referenced credential. Required unless `kind` is `File`.
	// +optional
	Name gwv1.ObjectName `json:"name,omitempty"`

	// API group of the referenced credential; empty selects the core API group.
	// +optional
	Group string `json:"group,omitempty"`

	// Kind of the referenced credential; empty defaults to `Secret`. `File` reads from `file`.
	// +optional
	Kind string `json:"kind,omitempty"`

	// Paths on the agentgateway pod, which must be allowed by `fileAccess`. Required when `kind` is
	// `File`.
	// +optional
	File *BackendTLSFile `json:"file,omitempty"`
}

// BackendTLSFile references client certificate, key and CA bundle files on the agentgateway
// pod's local filesystem. The controller does not read them; it forwards the paths to the gateway.
type BackendTLSFile struct {
	// Path to the client certificate file.
	// +required
	Cert LongString `json:"cert"`
	// Path to the client certificate's private key file.
	// +required
	Key LongString `json:"key"`
	// CA bundle file used to verify the backend. Defaults to the system's trusted certificates.
	// +optional
	Root LongString `json:"root,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Frontend struct {
	// Settings for managing incoming TCP connections.
	// +optional
	TCP *FrontendTCP `json:"tcp,omitempty"`
	// CEL authorization on downstream network connections.
	//
	// This runs before protocol handling and is intended for L4 access control,
	// for example using `source.address` with `cidr(...).containsIP(...)`.
	// +optional
	NetworkAuthorization *Authorization `json:"networkAuthorization,omitempty"`
	// Settings for managing incoming TLS connections.
	// +optional
	TLS *FrontendTLS `json:"tls,omitempty"`
	// Settings for managing incoming HTTP requests.
	// +optional
	HTTP *FrontendHTTP `json:"http,omitempty"`

	// Settings for downstream PROXY protocol handling.
	//
	// If configured, incoming connections may require a PROXY header before
	// normal protocol handling. This can also be configured to allow both
	// PROXY and non-PROXY traffic on the same listener.
	// +optional
	ProxyProtocol *FrontendProxyProtocol `json:"proxyProtocol,omitempty"`

	// Settings for downstream HTTP CONNECT handling.
	//
	// If unset, CONNECT requests are rejected with Method Not Allowed.
	// +optional
	Connect *FrontendConnect `json:"connect,omitempty"`

	// Access logging configuration.
	// +optional
	AccessLog *AccessLog `json:"accessLog,omitempty"`

	// OpenTelemetry tracing settings.
	// +optional
	Tracing *Tracing `json:"tracing,omitempty"`

	// Custom Prometheus metric label configuration.
	// CEL expressions are evaluated per-request and added as labels to all
	// Prometheus metrics exposed by agentgateway.
	// +optional
	Metrics *MetricLabels `json:"metrics,omitempty"`
}

// +k8s:enum
type ProxyProtocolVersion string

const (
	ProxyProtocolVersionV1  ProxyProtocolVersion = "V1"
	ProxyProtocolVersionV2  ProxyProtocolVersion = "V2"
	ProxyProtocolVersionAll ProxyProtocolVersion = "All"
)

// +k8s:enum
type ProxyProtocolMode string

const (
	// A valid PROXY header must be present. This is the default option.
	ProxyProtocolModeStrict ProxyProtocolMode = "Strict"
	// Accept either a PROXY header or plain downstream traffic.
	ProxyProtocolModeOptional ProxyProtocolMode = "Optional"
)

// +k8s:enum
type HTTPHeaderCase string

const (
	HTTPHeaderCaseLowercase HTTPHeaderCase = "Lowercase"
	HTTPHeaderCasePreserve  HTTPHeaderCase = "Preserve"
)

type FrontendProxyProtocol struct {
	// PROXY protocol version to accept.
	//
	// If unset, this defaults to `V2`.
	// +optional
	Version ProxyProtocolVersion `json:"version,omitempty"`

	// Whether PROXY headers are required or optional.
	//
	// If unset, this defaults to `Strict`.
	// +optional
	Mode ProxyProtocolMode `json:"mode,omitempty"`
}

// +k8s:enum
type FrontendConnectMode string

const (
	// Deny rejects downstream CONNECT requests.
	FrontendConnectModeDeny FrontendConnectMode = "Deny"
	// Route treats CONNECT as an HTTP request and routes it through the HTTP
	// matching chain before establishing a raw tunnel to the selected backend.
	FrontendConnectModeRoute FrontendConnectMode = "Route"
	// Tunnel terminates CONNECT and sends the upgraded stream through the
	// addressed gateway bind as a new downstream connection.
	FrontendConnectModeTunnel FrontendConnectMode = "Tunnel"
)

type FrontendConnect struct {
	// Whether downstream CONNECT requests are accepted.
	// +required
	Mode FrontendConnectMode `json:"mode"`
}

// +k8s:enum
type FrontendHTTPNormalize string

const (
	FrontendHTTPNormalizeMergeSlash         FrontendHTTPNormalize = "MergeSlash"
	FrontendHTTPNormalizeDotSegment         FrontendHTTPNormalize = "DotSegment"
	FrontendHTTPNormalizeDecodeUnreserved   FrontendHTTPNormalize = "DecodeUnreserved"
	FrontendHTTPNormalizeRejectEscapedSlash FrontendHTTPNormalize = "RejectEscapedSlash"
	FrontendHTTPNormalizeUnescapeSlash      FrontendHTTPNormalize = "UnescapeSlash"
)

// +kubebuilder:validation:AtLeastOneFieldSet
type FrontendHTTP struct {
	// Maximum HTTP body size that will be buffered
	// into memory.
	// Bodies will only be buffered for policies which require buffering.
	// If unset, this defaults to `2mb`.
	// +optional
	MaxBufferSize *ByteSize `json:"maxBufferSize,omitempty"`

	// Maximum number of headers allowed
	// in `HTTP/1.1` requests.
	// If unset, this defaults to 100.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=4096
	// +optional
	HTTP1MaxHeaders *int32 `json:"http1MaxHeaders,omitempty"`
	// Timeout before an unused connection is
	// closed.
	// If unset, this defaults to 10 minutes.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="http1IdleTimeout must be at least 1 second"
	// +optional
	HTTP1IdleTimeout *Duration `json:"http1IdleTimeout,omitempty"`
	// Controls HTTP/1 request header name casing when encoding responses on the same connection.
	// This only applies to `HTTP/1`. If a request is HTTP/2 in either the incoming or outgoing request, this will be ignored.
	// HTTP/2 requests are always lower case.
	//
	// Modifying the headers from other policies may result in the original case being lost.
	//
	// +optional
	HTTP1HeaderCase *HTTPHeaderCase `json:"http1HeaderCase,omitempty"`

	// Initial window size for stream-level flow
	// control for received data.
	// +optional
	HTTP2WindowSize *ByteSize `json:"http2WindowSize,omitempty"`
	// Initial window size for
	// connection-level flow control for received data.
	// +optional
	HTTP2ConnectionWindowSize *ByteSize `json:"http2ConnectionWindowSize,omitempty"`
	// Maximum frame size to use.
	// If unset, this defaults to `16kb`.
	// +kubebuilder:validation:XValidation:rule="!quantity(string(self)).isLessThan(quantity('16384'))",message="http2FrameSize must be at least 16384 bytes"
	// +kubebuilder:validation:XValidation:rule="!quantity(string(self)).isGreaterThan(quantity('1677215'))",message="http2FrameSize must be at most 1677215 bytes"
	// +optional
	HTTP2FrameSize *ByteSize `json:"http2FrameSize,omitempty"`
	// Maximum aggregate size of decoded HTTP/2
	// request headers.
	// If unset, this defaults to `16Ki`.
	// +optional
	HTTP2MaxHeaderSize *ByteSize `json:"http2MaxHeaderSize,omitempty"`
	// Interval between `HTTP/2` keepalive pings.
	// If unset, keepalive pings are not sent.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="http2KeepaliveInterval must be at least 1 second"
	// +optional
	HTTP2KeepaliveInterval *Duration `json:"http2KeepaliveInterval,omitempty"`
	// Time to wait for a response to an `HTTP/2` keepalive ping before the connection is closed.
	// Only applies when `http2KeepaliveInterval` is set.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="http2KeepaliveTimeout must be at least 1 second"
	// +optional
	HTTP2KeepaliveTimeout *Duration `json:"http2KeepaliveTimeout,omitempty"`
	// Maximum time a connection is allowed to remain open.
	// After this duration, the connection is gracefully closed after the current in-flight request completes.
	// Useful for ensuring even traffic distribution behind load balancers during scaling events.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="maxConnectionDuration must be at least 1 second"
	// +optional
	MaxConnectionDuration *Duration `json:"maxConnectionDuration,omitempty"`
	// Maximum number of in-flight HTTP requests across this gateway/port.
	// This includes HTTP/1 requests and HTTP/2 streams. Requests over the limit
	// are rejected immediately with a 503 response. Unset means unlimited.
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxConcurrentRequests *int32 `json:"maxConcurrentRequests,omitempty"`

	// `normalize` defines path normalization rules applied before route matching.
	// The normalized path is used for routing, policies and the upstream request;
	// access logs keep the original path. Rules are applied in a fixed order
	// regardless of how they are listed: percent-decoding, then `MergeSlash`,
	// then `DotSegment`.
	//
	// Malformed percent-encoding and `%00` are rejected with 400 whenever any rule
	// other than `MergeSlash` is set.
	//
	// `MergeSlash` collapses repeated slashes into one, treating `\` as `/`.
	// `DotSegment` resolves `.` and `..` segments, treating `%2E` as `.`, `\` as `/`,
	// and ignoring parameters on dot segments (`..;x`).
	// `DecodeUnreserved` decodes percent-encoded unreserved characters (`A-Z a-z 0-9 - . _ ~`).
	// `RejectEscapedSlash` rejects requests whose path contains `%2F` or `%5C` with 400.
	// `UnescapeSlash` decodes `%2F` and `%5C` into `/`.
	//
	// +listType=set
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=5
	// +kubebuilder:validation:XValidation:rule="!(self.exists(x, x == 'RejectEscapedSlash') && self.exists(x, x == 'UnescapeSlash'))",message="RejectEscapedSlash and UnescapeSlash are mutually exclusive"
	// +optional
	Normalize []FrontendHTTPNormalize `json:"normalize,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type FrontendTLS struct {
	// Deadline for a TLS handshake to
	// complete. If unset, this defaults to `15s`.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('100ms')",message="handshakeTimeout must be at least 100ms"
	// +optional
	HandshakeTimeout *Duration `json:"handshakeTimeout,omitempty"`

	// ALPN protocols for the TLS handshake. Defaults to `["h2", "http/1.1"]`.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	AlpnProtocols *[]TinyString `json:"alpnProtocols,omitempty"`

	// Minimum TLS version to support.
	// +optional
	MinTLSVersion *TLSVersion `json:"minProtocolVersion,omitempty"`

	// Maximum TLS version to support.
	// +optional
	MaxTLSVersion *TLSVersion `json:"maxProtocolVersion,omitempty"`

	// Cipher suites for a TLS listener.
	// The value is a comma-separated list of cipher suites, for example
	// `TLS13_AES_256_GCM_SHA384,TLS13_AES_128_GCM_SHA256`.
	// Use this in the TLS options field of a TLS listener.
	// +optional
	CipherSuites []CipherSuite `json:"cipherSuites,omitempty"`

	// Ordered list of key exchange groups for a TLS listener.
	// For example: `X25519_MLKEM768,X25519`.
	// +optional
	KeyExchangeGroups []KeyExchangeGroup `json:"keyExchangeGroups,omitempty"`

	// TODO: mirror the tuneables on BackendTLS
}

// +k8s:enum
type TLSVersion string

const (
	// agentgateway currently only supports `TLS 1.2` and `TLS 1.3`.
	TLSVersion1_2 TLSVersion = "1.2"
	TLSVersion1_3 TLSVersion = "1.3"
)

// +k8s:enum
type CipherSuite string

const (
	// TLS 1.3 cipher suites
	CipherSuiteTLS13_AES_256_GCM_SHA384       CipherSuite = "TLS13_AES_256_GCM_SHA384"
	CipherSuiteTLS13_AES_128_GCM_SHA256       CipherSuite = "TLS13_AES_128_GCM_SHA256"
	CipherSuiteTLS13_CHACHA20_POLY1305_SHA256 CipherSuite = "TLS13_CHACHA20_POLY1305_SHA256"

	// TLS 1.2 cipher suites
	CipherSuiteTLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384       CipherSuite = "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384"
	CipherSuiteTLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256       CipherSuite = "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256"
	CipherSuiteTLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 CipherSuite = "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256"

	CipherSuiteTLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384       CipherSuite = "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384"
	CipherSuiteTLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256       CipherSuite = "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"
	CipherSuiteTLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 CipherSuite = "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256"
)

// +k8s:enum
type KeyExchangeGroup string

const (
	KeyExchangeGroupX25519         KeyExchangeGroup = "X25519"
	KeyExchangeGroupP256           KeyExchangeGroup = "P-256"
	KeyExchangeGroupP384           KeyExchangeGroup = "P-384"
	KeyExchangeGroupX25519MLKEM768 KeyExchangeGroup = "X25519_MLKEM768"
	KeyExchangeGroupMLKEM1024      KeyExchangeGroup = "MLKEM1024"
)

// +kubebuilder:validation:AtLeastOneFieldSet
type FrontendTCP struct {
	// Settings for enabling TCP keepalives on the connection.
	// +optional
	KeepAlive *Keepalive `json:"keepalive,omitempty"`
	// Maximum number of active downstream connections on this gateway/port.
	// Connections over the limit are closed immediately. Unset means unlimited.
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxConnections *int32 `json:"maxConnections,omitempty"`
}

// TCP keepalive settings.
type Keepalive struct {
	// Unanswered probes before the connection is dropped. Defaults to 9.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=64
	// +optional
	Retries *int32 `json:"retries,omitempty"`

	// Idle time before keepalive probes start. Defaults to 180s.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="time must be at least 1 second"
	// +optional
	Time *Duration `json:"time,omitempty"`

	// Time between keepalive probes. Defaults to 180s.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="interval must be at least 1 second"
	// +optional
	Interval *Duration `json:"interval,omitempty"`
}

// +k8s:enum
type PolicyPhase string

const (
	PolicyPhasePreRouting  PolicyPhase = "PreRouting"
	PolicyPhasePostRouting PolicyPhase = "PostRouting"
)

// +kubebuilder:validation:IfThenOnlyFields:if="has(self.phase) && self.phase == 'PreRouting'",fields=phase;authorization;transformation;extProc;extAuth;jwtAuthentication;oidc;basicAuthentication;apiKeyAuthentication;cors,message="phase PreRouting only supports extAuth, authorization, transformation, extProc, jwtAuthentication, oidc, basicAuthentication, apiKeyAuthentication and cors"
type Traffic struct {
	// When to apply traffic policies. `PostRouting` is the default. `PreRouting` runs before route
	// selection and requires a Gateway or ListenerSet target. Use `sectionName` for one listener.
	// Rules merge independently within each phase.
	// +optional
	Phase *PolicyPhase `json:"phase,omitempty"` //nolint:kubeapilinter // false positive for the nophase sub-linter

	// Mutates and transforms requests and responses
	// before forwarding them to the destination.
	// +optional
	Transformation *TransformationOrConditional `json:"transformation,omitempty"`

	// External processing configuration for the policy.
	// +optional
	ExtProc *ExtProcOrConditional `json:"extProc,omitempty"`

	// External authentication configuration for the policy.
	// This selects the external server to send requests to for authentication.
	//
	// An extAuth policy can be conditionally set by nesting configuration under the `conditional` field.
	// +optional
	ExtAuth *ExtAuthOrConditional `json:"extAuth,omitempty"`

	// Rate limiting configuration for the policy.
	// This limits the rate at which requests are processed.
	// +optional
	RateLimit *RateLimitsOrConditional `json:"rateLimit,omitempty"`

	// CORS configuration for the policy.
	// +optional
	Cors *CORS `json:"cors,omitempty"`

	// Cross-Site Request Forgery (CSRF) policy for this traffic policy.
	//
	// The CSRF policy has the following behavior:
	// * Safe methods (`GET`, `HEAD`, `OPTIONS`) are automatically allowed.
	// * Requests without `Sec-Fetch-Site` or `Origin` headers are assumed to
	//   be same-origin or non-browser requests and are allowed.
	// * Otherwise, the `Sec-Fetch-Site` header is checked, with a fallback to
	//   comparing the `Origin` header to the `Host` header.
	// +optional
	Csrf *CSRF `json:"csrf,omitempty"`

	// Request and response header modification policy.
	// +optional
	HeaderModifiers *HeaderModifiers `json:"headerModifiers,omitempty"`

	// How to rewrite the `Host` header for requests.
	//
	// If the `HTTPRoute` `urlRewrite` filter already specifies a host rewrite,
	// this setting is ignored.
	// +optional
	HostnameRewrite *HostnameRewrite `json:"hostRewrite,omitempty"`

	// Request timeouts.
	// It is applicable to `HTTPRoute` resources and ignored for other targeted
	// kinds.
	// +optional
	Timeouts *Timeouts `json:"timeouts,omitempty"`

	// Retry policy.
	// +optional
	Retry *Retry `json:"retry,omitempty"`

	// Access rules based on roles and
	// permissions.
	// If multiple authorization rules are applied across different policies, at the same or different attachment points,
	// all rules are merged.
	// +optional
	Authorization *Authorization `json:"authorization,omitempty"`

	// Authenticates users based on JWT tokens.
	// +optional
	JWTAuthentication *JWTAuthentication `json:"jwtAuthentication,omitempty"`

	// Authenticates browser users with the OpenID Connect authorization code flow.
	// +optional
	OIDC *OIDC `json:"oidc,omitempty"`

	// Authenticates users based on the `Basic`
	// authentication scheme (RFC 7617), where a username and password are
	// encoded in the request.
	// +optional
	BasicAuthentication *BasicAuthentication `json:"basicAuthentication,omitempty"`

	// Authenticates users based on a configured API
	// key.
	// +optional
	APIKeyAuthentication *APIKeyAuthentication `json:"apiKeyAuthentication,omitempty"`

	// Sends a direct response to the
	// client.
	// +optional
	DirectResponse *DirectResponseOrConditional `json:"directResponse,omitempty"`

	// Buffers request and response bodies. Buffered bodies are accumulated in memory
	// by the proxy until completion before being forwarded. This changes the proxies default behavior, which streams bodies.
	//
	// Warning: large bodies can lead to excessive memory usage in the proxy. Utilize with care, or with strict limits.
	//
	// +optional
	Buffer *Buffer `json:"buffer,omitempty"`

	// Compresses responses sent to the client and decompresses request bodies before forwarding.
	// +optional
	Compression *Compression `json:"compression,omitempty"`

	// Injects artificial latency before forwarding requests, for
	// fault-injection testing.
	// +optional
	Delay *Delay `json:"delay,omitempty"`
}

// Direct response policy.
//
// +kubebuilder:validation:XValidation:rule="!(has(self.body) && has(self.bodyExpression))",message="body and bodyExpression may not both be set"
type DirectResponse struct {
	// HTTP status code to return.
	//
	// +optional
	// +kubebuilder:validation:Minimum=200
	// +kubebuilder:validation:Maximum=599
	StatusCode *int32 `json:"status,omitempty"`
	// Content to return in the HTTP response body.
	// The maximum length of the body is restricted to prevent excessively large responses.
	// If this field is omitted, no body is included in the response.
	//
	// +optional
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=4096
	Body *string `json:"body,omitempty"`

	// CEL expression that produces the HTTP response body.
	// Strings and bytes are written directly; other values are serialized as JSON.
	// If this field is omitted, no expression body is included in the response.
	//
	// +optional
	BodyExpression *CELExpression `json:"bodyExpression,omitempty"`

	// Response headers to set on the direct response.
	//
	// +listType=map
	// +listMapKey=name
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Headers []DirectResponseHeader `json:"headers,omitempty"`
}

type DirectResponseConditional struct {
	// CEL expression that must evaluate to true for this policy to execute.
	// +optional
	Condition CELExpression `json:"condition,omitempty"`
	// Policy to apply when the condition matches.
	// +required
	// +kubebuilder:validation:XValidation:rule="has(self.status)",message="status is required"
	Policy DirectResponse `json:"policy"`
}

// +kubebuilder:validation:ConditionalPolicy:fields=status
type DirectResponseOrConditional struct {
	// +optional
	DirectResponse `json:",inline"`
	// Conditional policy execution. Set this or the top-level directResponse fields.
	// The first matching policy will be executed.
	// A single policy may be provided without a condition set; if so, it must be the last policy and will be the fallback
	// in case no conditions are met.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="conditional entries without condition must be last",rule="self.filter(e, !has(e.condition)).size() <= 1 && (!self.exists(e, !has(e.condition)) || !has(self[size(self) - 1].condition))"
	Conditional []DirectResponseConditional `json:"conditional,omitempty"`
}

func (d *DirectResponseOrConditional) ConditionalPolicy() (*DirectResponse, iter.Seq[ConditionalPolicyEntry[DirectResponse]]) {
	seq := mapseq(d.Conditional, func(d DirectResponseConditional) ConditionalPolicyEntry[DirectResponse] {
		return ConditionalPolicyEntry[DirectResponse]{
			Condition: d.Condition,
			Policy:    d.Policy,
		}
	})
	if len(d.Conditional) > 0 {
		return nil, seq
	}
	return &d.DirectResponse, seq
}

// +k8s:enum
type JWTAuthenticationMode string

const (
	// A valid token, issued by a configured issuer, must be present.
	// This is the default option.
	JWTAuthenticationModeStrict JWTAuthenticationMode = "Strict"
	// If a token exists, validate it.
	// Warning: this allows requests without a JWT token!
	JWTAuthenticationModeOptional JWTAuthenticationMode = "Optional"
	// Requests are never rejected. This is useful for usage of claims in later steps (authorization, logging, etc).
	// Warning: this allows requests without a JWT token!
	JWTAuthenticationModePermissive JWTAuthenticationMode = "Permissive"
)

type AuthorizationLocationFields struct {
	// +optional
	Header *AuthorizationHeaderLocation `json:"header,omitempty"`
	// +optional
	QueryParameter *AuthorizationQueryParameterLocation `json:"queryParameter,omitempty"`
	// +optional
	Cookie *AuthorizationCookieLocation `json:"cookie,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=header;queryParameter;cookie
type AuthorizationLocation struct {
	AuthorizationLocationFields `json:",inline"`
}

// +kubebuilder:validation:ExactlyOneOf=header;queryParameter;cookie;expression
type AuthorizationExtractionLocation struct {
	AuthorizationLocationFields `json:",inline"`

	// CEL expression that extracts the credential from the request.
	// +optional
	Expression *CELExpression `json:"expression,omitempty"`
}

type AuthorizationHeaderLocation struct {
	// +required
	Name gwv1.HTTPHeaderName `json:"name"`
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=256
	// +optional
	Prefix *string `json:"prefix,omitempty"`
}

type AuthorizationQueryParameterLocation struct {
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=256
	// +required
	Name string `json:"name"`
}

type AuthorizationCookieLocation struct {
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=256
	// +required
	Name string `json:"name"`
}

// +kubebuilder:validation:XValidation:rule="!has(self.mcp) || size(self.providers) == 1",message="jwtAuthentication.mcp requires exactly one provider"
// +kubebuilder:validation:XValidation:rule="!has(self.mcp) || !has(self.mode) || self.mode == 'Strict'",message="jwtAuthentication.mcp requires mode Strict"
type JWTAuthentication struct {
	// Validation mode for JWT authentication. Defaults to `Strict`.
	// +optional
	Mode JWTAuthenticationMode `json:"mode,omitempty"`

	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +required
	Providers []JWTProvider `json:"providers"`

	// Where JWT credentials are read from.
	// If omitted, credentials are read from the `Authorization` header with the `Bearer ` prefix.
	// +optional
	Location *AuthorizationExtractionLocation `json:"location,omitempty"`

	// Keeps a successfully validated JWT in its original location. By default, the gateway removes
	// the JWT after validation. When the token only needs to be forwarded to the selected backend,
	// prefer `backendAuth.passthrough` so it is not exposed to other policies in the request path.
	// +optional
	PreserveToken bool `json:"preserveToken,omitempty"`

	// Enables MCP OAuth metadata endpoint handling
	// and MCP-specific authentication behavior on top of standard JWT validation.
	// When set, the gateway will serve the MCP OAuth metadata discovery endpoints.
	// +optional
	MCP *JWTMCPConfig `json:"mcp,omitempty"`
}

type JWTProvider struct {
	// IdP that issued the JWT. This corresponds to the
	// `iss` claim ([RFC 7519 §4.1.1](https://tools.ietf.org/html/rfc7519#section-4.1.1)).
	// +required
	Issuer ShortString `json:"issuer"`
	// Allowed audiences that are allowed
	// access. This corresponds to the `aud` claim
	// ([RFC 7519 §4.1.3](https://datatracker.ietf.org/doc/html/rfc7519#section-4.1.3)).
	// If unset, any audience is allowed.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Audiences []string `json:"audiences,omitempty"`
	// JSON Web Key Set used to validate the signature of the
	// JWT.
	// +required
	JWKS JWKS `json:"jwks"`
	// Additional JWT claim presence requirements. Defaults to requiring `exp`.
	// Issuer validation always requires `iss`; a non-empty audiences list also
	// requires `aud`, regardless of these options. An empty `requiredClaims`
	// list removes only the additional presence requirements. Expiration is
	// still checked whenever `exp` is present.
	// +optional
	Validation *JWTValidationOptions `json:"validation,omitempty"`
}

// JWTValidationOptions controls claim presence requirements in addition to
// those imposed by issuer and audience validation.
type JWTValidationOptions struct {
	// Additional claims that must be present in the token payload.
	// Recognized values: `exp`, `nbf`, `aud`, `sub`.
	// Defaults to `["exp"]` when omitted. An empty list adds no requirements
	// beyond `iss`, which is always required, and `aud`, which is required
	// when a non-empty audiences list is configured. Expiration is still
	// checked whenever `exp` is present.
	// +optional
	// +listType=atomic
	// +kubebuilder:validation:MaxItems=4
	RequiredClaims *[]JWTClaim `json:"requiredClaims,omitempty"`
}

// JWTClaim is a JWT claim whose presence can be required during validation.
// +k8s:enum
type JWTClaim string

const (
	JWTClaimExpiration JWTClaim = "exp"
	JWTClaimNotBefore  JWTClaim = "nbf"
	JWTClaimAudience   JWTClaim = "aud"
	JWTClaimSubject    JWTClaim = "sub"
)

// MCP-specific extensions for JWT authentication.
type JWTMCPConfig struct {
	// Metadata to use for MCP resources,
	// served at the MCP OAuth metadata endpoints.
	// +optional
	ResourceMetadata map[string]apiextensionsv1.JSON `json:"resourceMetadata,omitempty"`

	// Identity provider to use for MCP authentication flows.
	// +optional
	Provider *McpIDP `json:"provider,omitempty"`

	// Client ID to use for short-circuiting Dynamic Client Registration.
	// If set, the gateway will not proxy registration requests to the IDP and instead return this client ID.
	// +optional
	ClientID *string `json:"clientId,omitempty"`

	// Reference to a Kubernetes Secret holding the OAuth client secret of the app
	// registration identified by `clientId` (for example Entra ID confidential clients,
	// which require the secret at the token endpoint). The gateway injects it into the
	// token requests it proxies to the provider. Defaults to the `clientSecret` key;
	// override via `clientSecretRef.key`.
	// +optional
	ClientSecretRef *LocalSecretKeyRef `json:"clientSecretRef,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=remote;inline
type JWKS struct {
	// How to reach the JSON Web Key Set from a remote
	// address.
	// +optional
	Remote *RemoteJWKS `json:"remote,omitempty"`
	// Inline JSON Web Key Set used to validate the
	// signature of the JWT.
	// +kubebuilder:validation:MinLength=2
	// +kubebuilder:validation:MaxLength=65536
	// +optional
	Inline *string `json:"inline,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="has(self.backendRef) ? has(self.jwksPath) : true",message="jwksPath is required when backendRef is set"
// +kubebuilder:validation:XValidation:rule="has(self.url) ? !has(self.jwksPath) : true",message="jwksPath may not be set when url is set"
type RemoteJWKS struct {
	// Path to the IdP `jwks` endpoint, relative to the root, commonly
	// `".well-known/jwks.json"`.
	// +optional
	JwksPath *LongString `json:"jwksPath,omitempty"`
	// How long a fetched `jwks` document is used before it is re-fetched from the IdP.
	// Defaults to `5m`.
	// +optional
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('5m')",message="cacheDuration must be at least 5m."
	CacheDuration *Duration `json:"cacheDuration,omitempty"`
	// Remote JWKS server to reach.
	PolicyBackendEndpoint `json:",inline"`
}

// OIDC authenticates browser requests with the OpenID Connect authorization code flow.
//
// Unauthenticated document navigations are redirected to the provider's login page. Browser
// requests identified as non-navigation requests receive a 401 so the caller can start a
// navigation. Sessions are stored in encrypted cookies, so they are shared by all replicas of a
// Gateway.
//
// Session refresh requires the provider to return a new `id_token` in each refresh response.
// Concurrent refreshes are coalesced per replica; with multiple replicas, configure the provider's
// refresh token reuse grace period to tolerate concurrent refreshes.
// +kubebuilder:validation:XValidation:rule="!has(self.login) || !has(self.logout) || self.login.path != self.logout.path",message="login.path and logout.path must differ"
// +kubebuilder:validation:XValidation:rule="!has(self.login) || url(self.redirectURI).getEscapedPath() != self.login.path",message="login.path must differ from the redirectURI path"
// +kubebuilder:validation:XValidation:rule="!has(self.logout) || url(self.redirectURI).getEscapedPath() != self.logout.path",message="logout.path must differ from the redirectURI path"
type OIDC struct {
	// Identity provider that issues ID tokens.
	// +required
	Provider OIDCProvider `json:"provider"`

	// OAuth2 client registered with the provider.
	// +required
	Client OIDCClient `json:"client"`

	// Absolute callback URI handled by the gateway, for example
	// `https://app.example.com/oauth/callback`. It must be registered with the provider, and
	// requests for it must be routed to a target this policy applies to. The path must not be `/`.
	// +kubebuilder:validation:Pattern=`^https?://[^/?#@]+/[^?#]+$`
	// +required
	RedirectURI LongString `json:"redirectURI"`

	// Additional OAuth2 scopes to request. `openid` is always included. Add `offline_access` when
	// the provider requires it to issue a refresh token; returned refresh tokens are used
	// automatically.
	// +kubebuilder:validation:MaxItems=64
	// +listType=set
	// +optional
	Scopes []ShortString `json:"scopes,omitempty"`

	// Additional query parameters for the authorization request, for example
	// `{access_type: offline, prompt: consent}` to get a refresh token from Google. Parameters the
	// gateway sets itself, such as `scope`, `state`, or `redirect_uri`, cannot be overridden.
	// +kubebuilder:validation:MaxProperties=16
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k.lowerAscii() in ['response_type', 'client_id', 'redirect_uri', 'scope', 'state', 'nonce', 'code_challenge', 'code_challenge_method']))",message="authorizationParams may not set a parameter the gateway sets itself"
	// +optional
	AuthorizationParams map[string]string `json:"authorizationParams,omitempty"`

	// Lifetime of the browser session cookie. Defaults to 7 days.
	// The effective expiry is capped at the ID token's `exp`.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1m')",message="sessionTTL must be at least 1 minute"
	// +optional
	SessionTTL *Duration `json:"sessionTTL,omitempty"`

	// Explicit login endpoint and pre-login redirect. If omitted, unauthenticated navigations
	// start the login flow directly.
	// +optional
	Login *OIDCLogin `json:"login,omitempty"`

	// Local logout endpoint. If omitted, no logout endpoint is served.
	// +optional
	Logout *OIDCLogout `json:"logout,omitempty"`

	// Credentials accepted for authentication. Defaults to `Session`.
	// +optional
	Credentials *OIDCCredentials `json:"credentials,omitempty"`
}

// OIDCProvider identifies the OpenID provider. Set `authorizationEndpoint`, `tokenEndpoint`, and
// `jwks` together, or omit all three to discover them from the provider's discovery document at
// `<issuer>/.well-known/openid-configuration`, which is fetched and refreshed by the controller.
// +kubebuilder:validation:XValidation:rule="has(self.authorizationEndpoint) == has(self.tokenEndpoint) && has(self.tokenEndpoint) == has(self.jwks)",message="authorizationEndpoint, tokenEndpoint, and jwks must either all be set or all be omitted"
type OIDCProvider struct {
	// Issuer identifier. ID tokens must carry it in the `iss` claim, and a discovery document must
	// name exactly this issuer.
	// +kubebuilder:validation:Pattern=`^https?://[^?#]+$`
	// +required
	Issuer ShortString `json:"issuer"`

	// Authorization endpoint used to start the browser login flow.
	// +kubebuilder:validation:Pattern=`^https?://[^/?#@]+(/[^#]*)?$`
	// +optional
	AuthorizationEndpoint *LongString `json:"authorizationEndpoint,omitempty"`

	// Token endpoint used to exchange the authorization code and refresh sessions.
	// +kubebuilder:validation:Pattern=`^https?://[^/?#@]+(/[^#]*)?$`
	// +optional
	TokenEndpoint *LongString `json:"tokenEndpoint,omitempty"`

	// JSON Web Key Set used to validate ID tokens.
	// +optional
	JWKS *JWKS `json:"jwks,omitempty"`
}

// OIDCClient is the OAuth2 client the gateway authenticates as. Set exactly one of `secretRef`
// or `privateKeyJwt`.
// +kubebuilder:validation:XValidation:rule="has(self.secretRef) != has(self.privateKeyJwt)",message="exactly one of secretRef or privateKeyJwt must be set"
// +kubebuilder:validation:XValidation:rule="!has(self.privateKeyJwt) || !has(self.method)",message="method must be omitted when privateKeyJwt is set"
type OIDCClient struct {
	// Client identifier.
	// +kubebuilder:validation:MinLength=1
	// +required
	ID string `json:"id"`

	// Credential (a `Secret` by default) holding the client secret under the `clientSecret` key,
	// or `secretRef.key`.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Authenticates to the token endpoint with an RFC 7523 `private_key_jwt` client assertion
	// instead of a client secret. With discovery, the provider must list `private_key_jwt` in
	// `token_endpoint_auth_methods_supported` when it advertises supported methods.
	// +optional
	PrivateKeyJWT *OAuthPrivateKeyJWT `json:"privateKeyJwt,omitempty"`

	// Token endpoint client authentication method when using `secretRef`. Defaults to
	// `ClientSecretBasic`.
	// +optional
	Method *OIDCClientAuthMethod `json:"method,omitempty"`
}

// +k8s:enum
type OIDCClientAuthMethod string

const (
	OIDCClientAuthMethodClientSecretBasic OIDCClientAuthMethod = "ClientSecretBasic"
	OIDCClientAuthMethodClientSecretPost  OIDCClientAuthMethod = "ClientSecretPost"
)

// +k8s:enum
type OIDCCredentials string

const (
	// Only browser sessions established through the login flow.
	// This is the default option.
	OIDCCredentialsSession OIDCCredentials = "Session"
	// Browser sessions, or a JWT sent as `Authorization: Bearer <token>`, letting non-browser
	// clients authenticate with a token obtained from the provider directly. Any token signed by
	// the issuer whose `aud` includes `clientId` is accepted, including access tokens. To accept
	// fewer tokens, check claims in `authorization` rules, for example
	// `!has(jwt.azp) || jwt.azp == "<client-id>"`.
	OIDCCredentialsSessionOrBearer OIDCCredentials = "SessionOrBearer"
	// Like `SessionOrBearer`, but unauthenticated non-navigation requests continue to later
	// policies with their credentials intact. Browser navigations keep the normal login behavior.
	// Warning: pair this mode with `authorization` or another enforcement point.
	OIDCCredentialsPermissive OIDCCredentials = "Permissive"
)

// OIDCLogin configures a browser login entry point and unauthenticated redirect destination.
type OIDCLogin struct {
	// Local endpoint that starts the login flow, for example `/auth/login`. Point your sign-in link
	// here, optionally with `?returnTo=/app` to choose the destination after login. `returnTo` must
	// be a local path and defaults to `/`. This endpoint is handled by the policy and is not
	// forwarded to the backend.
	// +kubebuilder:validation:Pattern=`^/[^?#]*$`
	// +required
	Path LongString `json:"path"`

	// Local page to redirect unauthenticated browser navigations to, for example `/login`. The
	// gateway appends `returnTo` so the page can preserve it in its sign-in link to `path`.
	// Serve this page and its assets on routes this policy does not apply to.
	// Fetch requests receive a 401 with this destination in the `Location` header.
	// If omitted, unauthenticated navigations start the login flow directly.
	// +kubebuilder:validation:Pattern=`^/[^#]*$`
	// +optional
	Redirect *LongString `json:"redirect,omitempty"`
}

// OIDCLogout configures a local session logout endpoint.
type OIDCLogout struct {
	// Local endpoint that clears this policy's session cookies, for example `/auth/logout`.
	// Submit a POST from the redirect URI's origin; requests without a matching `Origin` header
	// are rejected. This does not log out of the provider or revoke tokens.
	// +kubebuilder:validation:Pattern=`^/[^?#]*$`
	// +required
	Path LongString `json:"path"`

	// Local destination for the 303 redirect after logout, for example `/signed-out`.
	// Defaults to `login.redirect` if set, otherwise `/`. Serve the destination on a route this
	// policy does not apply to; a protected destination can immediately start another login using
	// the provider's existing session.
	// +kubebuilder:validation:Pattern=`^/[^#]*$`
	// +optional
	Redirect *LongString `json:"redirect,omitempty"`
}

// +k8s:enum
type BasicAuthenticationMode string

const (
	// A valid username and password must be present.
	// This is the default option.
	BasicAuthenticationModeStrict BasicAuthenticationMode = "Strict"
	// If a username and password exists, validate it.
	// Warning: this allows requests without a username!
	BasicAuthenticationModeOptional BasicAuthenticationMode = "Optional"
)

// +kubebuilder:validation:ExactlyOneOf=users;secretRef
type BasicAuthentication struct {
	// Validation mode for basic authentication. Defaults to `Strict`.
	// +optional
	Mode BasicAuthenticationMode `json:"mode,omitempty"`

	// `realm` value to return in the `WWW-Authenticate`
	// header for failed authentication requests. If unset, `Restricted` will
	// be used.
	// +optional
	Realm *string `json:"realm,omitempty"`

	// Inline `htpasswd` lines (`user:hash`) to accept. Passwords must be hashed (MD5, bcrypt,
	// crypt, or SHA-1), for example with `htpasswd`.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=256
	// +optional
	Users []string `json:"users,omitempty"`

	// Credential (a `Secret` by default) holding a complete `.htaccess` file under `.htaccess`, or
	// `secretRef.key`. Passwords must be hashed (MD5, bcrypt, crypt, or SHA-1), for example with
	// `htpasswd`.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Where Basic credentials are read from.
	// If omitted, credentials are read from the `Authorization` header with the `Basic ` prefix.
	// +optional
	Location *AuthorizationExtractionLocation `json:"location,omitempty"`
}

// +k8s:enum
type APIKeyAuthenticationMode string

const (
	// A valid API Key must be present.
	// This is the default option.
	APIKeyAuthenticationModeStrict APIKeyAuthenticationMode = "Strict"
	// If an API Key exists, validate it.
	// Warning: this allows requests without an API Key!
	APIKeyAuthenticationModeOptional APIKeyAuthenticationMode = "Optional"
	// Requests are never rejected for missing or invalid API keys.
	// Warning: this allows requests without a valid API key!
	APIKeyAuthenticationModePermissive APIKeyAuthenticationMode = "Permissive"
)

// +kubebuilder:validation:ExactlyOneOf=secretRef;secretSelector;configMapSelector
type APIKeyAuthentication struct {
	// Validation mode for API key authentication. Defaults to `Strict`.
	// +optional
	Mode APIKeyAuthenticationMode `json:"mode,omitempty"`

	// Credential (a `Secret` by default) holding API keys, one per entry with an arbitrary name.
	// Each value is the key itself, or a JSON object with `key` or `keyHash` (`sha256:<hex>`) and
	// optional `metadata` usable by other policies, for example `apiKey.group`. For many keys, use
	// `secretSelector` or `configMapSelector`.
	// +optional
	SecretRef *LocalSecretObjectRef `json:"secretRef,omitempty"`

	// Selects Secrets holding API keys in the same format as `secretRef`. Avoid duplicate
	// credentials with conflicting metadata across the selected Secrets.
	// +optional
	SecretSelector *SecretSelector `json:"secretSelector,omitempty"`

	// Selects ConfigMaps holding API keys. Each entry requires a JSON object with `keyHash`
	// (`sha256:<hex>`) and optional `metadata`. Raw keys are rejected. Avoid duplicate digests
	// with conflicting metadata across the selected ConfigMaps.
	// +optional
	ConfigMapSelector *ConfigMapSelector `json:"configMapSelector,omitempty"`

	// Where API keys are read from.
	// If omitted, credentials are read from the `Authorization` header with the `Bearer ` prefix.
	// +optional
	Location *AuthorizationExtractionLocation `json:"location,omitempty"`
}

type BufferBody struct {
	// Maximum number of bytes to buffer from the request or response body.
	// +optional
	// If unset, defaults to the global proxy setting, which defaults to 2Mi.
	MaxBytes *ByteSize `json:"maxBytes,omitempty"`
	// Behavior when the request or response body exceeds the buffer limit.
	// +optional
	// If unset, defaults to FailClosed, returning 413 for oversized requests and 502 for oversized responses.
	FailureMode FailureMode `json:"failureMode,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Buffer struct {
	// Request body buffering settings.
	// +optional
	Request *BufferBody `json:"request,omitempty"`
	// Response body buffering settings.
	// +optional
	Response *BufferBody `json:"response,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Compression struct {
	// Compression applied to responses sent to the client.
	// +optional
	Response *CompressionResponse `json:"response,omitempty"`
	// Compression applied to requests received from the client.
	// +optional
	Request *CompressionRequest `json:"request,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type CompressionResponse struct {
	// Compresses response bodies when the client advertises support in Accept-Encoding.
	// Only textual content types (JSON, HTML, CSS, JavaScript, XML, plain text, SVG) with a known
	// length of at least 32 bytes are compressed, so streamed responses are sent as-is.
	// Responses that are already encoded, partial (`Content-Range`), or marked `no-transform`
	// are never compressed.
	// +optional
	Compress *ResponseCompression `json:"compress,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type CompressionRequest struct {
	// Decompresses request bodies before route-level body-aware policies (rate limiting,
	// ext_proc, transformations) run and before forwarding to the backend. Authentication,
	// authorization and gateway-phase policies run first and observe the encoded body.
	// +optional
	Decompress *RequestDecompression `json:"decompress,omitempty"`
}

// +k8s:enum
type CompressionAlgorithm string

const (
	CompressionAlgorithmGzip    CompressionAlgorithm = "Gzip"
	CompressionAlgorithmBrotli  CompressionAlgorithm = "Brotli"
	CompressionAlgorithmDeflate CompressionAlgorithm = "Deflate"
	CompressionAlgorithmZstd    CompressionAlgorithm = "Zstd"
)

type ResponseCompression struct {
	// Algorithms that may be negotiated with the client's Accept-Encoding header.
	// When the client accepts several equally, the first listed wins.
	// If unset, defaults to Gzip.
	// +optional
	// +listType=set
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=4
	Algorithms []CompressionAlgorithm `json:"algorithms,omitempty"`
}

type RequestDecompression struct {
	// Algorithms decoded from request bodies. Bodies using any other (or more than one) encoding
	// are forwarded untouched.
	// If unset, defaults to Gzip.
	// +optional
	// +listType=set
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=4
	Algorithms []CompressionAlgorithm `json:"algorithms,omitempty"`
}

type SecretSelector struct {
	// Labels that must be present on each selected Secret.
	// +required
	MatchLabels map[string]string `json:"matchLabels"`
}

type ConfigMapSelector struct {
	// Labels that must be present on each selected ConfigMap.
	// +required
	MatchLabels map[string]string `json:"matchLabels"`
}

// +k8s:enum
type HostnameRewriteMode string

const (
	HostnameRewriteModeAuto HostnameRewriteMode = "Auto"
	HostnameRewriteModeNone HostnameRewriteMode = "None"
)

// +kubebuilder:validation:AtMostOneOf=key;secretRef;passthrough;aws;azure;gcp;oauthTokenExchange;oauthClientCredentials;crossAppAccess;workloadAuthorizationGrant;jwtSign
// +kubebuilder:validation:XValidation:rule="has(self.credentials) || has(self.key) || has(self.secretRef) || has(self.passthrough) || has(self.aws) || has(self.azure) || has(self.gcp) || has(self.oauthTokenExchange) || has(self.oauthClientCredentials) || has(self.crossAppAccess) || has(self.workloadAuthorizationGrant) || has(self.jwtSign)",message="must specify credentials, or at most one of key/secretRef/passthrough/aws/azure/gcp/oauthTokenExchange/oauthClientCredentials/crossAppAccess/workloadAuthorizationGrant/jwtSign (credentials may be combined with a primary auth kind)"
// +kubebuilder:validation:XValidation:rule="has(self.location) ? has(self.key) || has(self.secretRef) || has(self.passthrough) : true",message="location may only be set for key, secretRef, or passthrough auth"
type BackendAuth struct {
	// Inline key to use as the value of the
	// `Authorization` header. This option is the least secure; usage of a
	// `Secret` is preferred.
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

	// Explicit AWS authentication method for the backend.
	// When omitted, default AWS SDK credential discovery is used.
	//
	// +optional
	AWS *AwsAuth `json:"aws,omitempty"`

	// Azure authentication method for the backend.
	//
	// +optional
	Azure *AzureAuth `json:"azure,omitempty"`

	// Google authentication method for the backend.
	// When omitted, default Google credential discovery is used.
	//
	// +optional
	GCP *GcpAuth `json:"gcp,omitempty"`

	// OAuth 2.0 token exchange (RFC 8693) / jwt-bearer (RFC 7523) authentication.
	// If this configuration is invalid, requests using it are rejected.
	// +optional
	OAuthTokenExchange *OAuthTokenExchange `json:"oauthTokenExchange,omitempty"`

	// OAuth 2.0 client credentials grant (RFC 6749 §4.4) authentication.
	// If this configuration is invalid, requests using it are rejected.
	// +optional
	OAuthClientCredentials *OAuthClientCredentials `json:"oauthClientCredentials,omitempty"`

	// Cross App Access (Identity Assertion / ID-JAG) authentication.
	// If this configuration is invalid, requests using it are rejected.
	// +optional
	CrossAppAccess *CrossAppAccessAuth `json:"crossAppAccess,omitempty"`

	// Workload Authorization Grant (WAG) authentication: exchanges the workload's
	// own credential for a WAG at the platform's Workload Identity Provider, then
	// exchanges the WAG for an access token at the authorization server.
	// If this configuration is invalid, requests using it are rejected.
	// +optional
	WorkloadAuthorizationGrant *WorkloadAuthorizationGrantAuth `json:"workloadAuthorizationGrant,omitempty"`

	// Signs a short-lived JWT with a private key on each request and sends it
	// to the backend, for upstreams that require per-request keypair JWTs
	// (e.g. the Snowflake SQL API) rather than a static credential.
	// +optional
	JwtSign *JwtSignAuth `json:"jwtSign,omitempty"`

	// Where backend credentials are inserted.
	// If omitted, credentials are written to the `Authorization` header with the `Bearer ` prefix.
	// This applies to `key`, `secretRef`, and `passthrough`. Entries in `credentials` carry their own location.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`

	// Credentials is a list of additional credentials to inject on the backend
	// request. Each entry writes its value to the entry's location.
	// `credentials` is independent of the primary `key`/`secretRef`/`passthrough`
	// mechanism and may be set on its own or alongside it.
	//
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=8
	// +listType=atomic
	Credentials []BackendAuthCredential `json:"credentials,omitempty"`
}

// BackendAuthCredential specifies one additional credential to inject on the
// backend request.
// +kubebuilder:validation:ExactlyOneOf=secretRef;gcp
type BackendAuthCredential struct {
	// Where the credential is inserted on the backend request.
	// +required
	Location AuthorizationLocation `json:"location"`

	// SecretRef references a Kubernetes Secret holding the credential value, and
	// optionally overrides the key read from it. Defaults to `Authorization`,
	// matching the key convention used by the top-level `secretRef`.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Fetches a Google Cloud access or ID token and writes it to `location`.
	// +optional
	GCP *GcpAuth `json:"gcp,omitempty"`
}

// OpenAIModerationAuth configures credentials for OpenAI Moderation requests.
// +kubebuilder:validation:ExactlyOneOf=key;secretRef
type OpenAIModerationAuth struct {
	// Inline key to use as the value of the
	// `Authorization` header. This option is the least secure; usage of a
	// `Secret` is preferred.
	// +kubebuilder:validation:MaxLength=2048
	// +optional
	InlineKey *string `json:"key,omitempty"`

	// Credential source for the authorization value, defaulting to a Kubernetes
	// `Secret`. By default, the value is read from the `Authorization` key; set
	// `secretRef.key` to override it. A `Bearer ` prefix is stripped only from
	// the default `Authorization` key.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Where backend credentials are inserted. Defaults to the `Authorization`
	// header with the `Bearer ` prefix. Applies to `key` and `secretRef`.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`
}

func (a *OpenAIModerationAuth) BackendAuth() *BackendAuth {
	if a == nil {
		return nil
	}
	return &BackendAuth{
		InlineKey: a.InlineKey,
		SecretRef: a.SecretRef,
		Location:  a.Location,
	}
}

// BedrockGuardrailsAuth configures credentials for AWS Bedrock Guardrails requests.
// +kubebuilder:validation:ExactlyOneOf=key;secretRef;aws
// +kubebuilder:validation:XValidation:rule="has(self.location) ? has(self.key) || has(self.secretRef) : true",message="location may only be set for key or secretRef auth"
type BedrockGuardrailsAuth struct {
	// AWS authentication method for Bedrock Guardrails. Use `aws: {}` for
	// default AWS SDK credential discovery.
	// +optional
	AWS *AwsAuth `json:"aws,omitempty"`

	// Inline API key to use as the value of the `Authorization` header.
	// This option is the least secure; usage of a `Secret` is preferred.
	// +kubebuilder:validation:MaxLength=2048
	// +optional
	InlineKey *string `json:"key,omitempty"`

	// Credential source for the API key, defaulting to a Kubernetes `Secret`.
	// By default, the value is read from the `Authorization` key; set
	// `secretRef.key` to override it. A `Bearer ` prefix is stripped only from
	// the default `Authorization` key.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Where API keys are inserted. Defaults to the `Authorization` header with
	// the `Bearer ` prefix. Applies to `key` and `secretRef`.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`
}

func (a *BedrockGuardrailsAuth) BackendAuth() *BackendAuth {
	if a == nil {
		return nil
	}
	return &BackendAuth{
		InlineKey: a.InlineKey,
		SecretRef: a.SecretRef,
		AWS:       a.AWS,
		Location:  a.Location,
	}
}

// GoogleModelArmorAuth configures credentials for Google Model Armor requests.
// +kubebuilder:validation:ExactlyOneOf=gcp
type GoogleModelArmorAuth struct {
	// Google authentication method for Model Armor. Use `gcp: {}` for default
	// Google credential discovery.
	//
	// +optional
	GCP *GcpAuth `json:"gcp,omitempty"`
}

func (a *GoogleModelArmorAuth) BackendAuth() *BackendAuth {
	if a == nil {
		return nil
	}
	return &BackendAuth{
		GCP: a.GCP,
	}
}

// PromptGuardAuth configures credentials for prompt guard provider requests.
// Which methods are supported depends on the guard:
//   - `openAIModeration`: `key` or `secretRef`.
//   - `bedrockGuardrails`: `key`, `secretRef`, or `aws`.
//   - `googleModelArmor`: `gcp`.
//   - `azureContentSafety`: `key`, `secretRef`, or `azure`. When unset, implicit
//     Azure authentication is used.
//
// +kubebuilder:validation:ExactlyOneOf=key;secretRef;aws;gcp;azure
// +kubebuilder:validation:XValidation:rule="has(self.location) ? has(self.key) || has(self.secretRef) : true",message="location may only be set for key or secretRef auth"
type PromptGuardAuth struct {
	// Inline key. This option is the least secure; usage of a `Secret` is
	// preferred.
	// +kubebuilder:validation:MaxLength=2048
	// +optional
	InlineKey *string `json:"key,omitempty"`

	// Credential source for the key, defaulting to a Kubernetes `Secret`. By
	// default, the value is read from the `Authorization` key; set
	// `secretRef.key` to override it. A `Bearer ` prefix is stripped only from
	// the default `Authorization` key.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Where keys are inserted. Defaults to the `Authorization` header with the
	// `Bearer ` prefix, or the `Ocp-Apim-Subscription-Key` header for
	// `azureContentSafety`. Applies to `key` and `secretRef`.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`

	// AWS authentication method. Use `aws: {}` for default AWS SDK credential
	// discovery.
	// +optional
	AWS *AwsAuth `json:"aws,omitempty"`

	// Google authentication method. Use `gcp: {}` for default Google
	// credential discovery.
	// +optional
	GCP *GcpAuth `json:"gcp,omitempty"`

	// Azure authentication method. Use `azure: {}` for implicit Azure
	// credential discovery.
	// +optional
	Azure *AzureAuth `json:"azure,omitempty"`
}

func (a *PromptGuardAuth) BackendAuth() *BackendAuth {
	if a == nil {
		return nil
	}
	return &BackendAuth{
		InlineKey: a.InlineKey,
		SecretRef: a.SecretRef,
		Location:  a.Location,
		AWS:       a.AWS,
		GCP:       a.GCP,
		Azure:     a.Azure,
	}
}

// Cross App Access settings for backend authentication.
type CrossAppAccessAuth struct {
	// User identity provider authorization server, used for the RFC 8693 ID-JAG exchange.
	// +required
	IdentityProvider CrossAppAccessEndpoint `json:"identityProvider"`

	// Resource authorization server, used for the RFC 7523 jwt-bearer exchange.
	// +required
	ResourceAuthorizationServer CrossAppAccessEndpoint `json:"resourceAuthorizationServer"`

	// Identifier of the resource authorization server. The issued ID-JAG is bound to this audience.
	// +required
	Audience ShortString `json:"audience"`

	// Grant requested from the identity provider. Defaults to IdJag.
	// With IdentityChaining, Resources are sent when redeeming the grant at the
	// resource authorization server instead of to the identity provider.
	// +optional
	Profile *CrossAppAccessProfile `json:"profile,omitempty"`

	// Resources sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Resources []string `json:"resources,omitempty"`

	// Scopes requested when obtaining the ID-JAG from the identity provider.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Scopes []string `json:"scopes,omitempty"`

	// Scopes requested when exchanging the ID-JAG for an access token.
	// When omitted, defaults to Scopes. Set to an empty list to omit scope.
	// +kubebuilder:validation:MaxItems=64
	// +optional
	AccessTokenScopes *[]string `json:"accessTokenScopes,omitempty"`

	// Subject token sent to the identity provider. Defaults to an OpenID Connect
	// ID token read from the Authorization Bearer header.
	// +optional
	SubjectToken *CrossAppAccessSubjectToken `json:"subjectToken,omitempty"`

	// Response cache configuration.
	// +optional
	Cache *OAuthTokenCache `json:"cache,omitempty"`
}

// +k8s:enum
type CrossAppAccessProfile string

const (
	// Identity Assertion JWT Authorization Grant (ID-JAG).
	CrossAppAccessProfileIdJag CrossAppAccessProfile = "IdJag"
	// OAuth Identity and Authorization Chaining Across Domains, with a JWT authorization grant.
	CrossAppAccessProfileIdentityChaining CrossAppAccessProfile = "IdentityChaining"
)

// +kubebuilder:validation:XValidation:rule="!has(self.tokenType) || (self.tokenType != 'IdJag' && self.tokenType != 'urn:ietf:params:oauth:token-type:id-jag')",message="tokenType IdJag is not supported by crossAppAccess"
type CrossAppAccessSubjectToken struct {
	// Where to read the subject token. Defaults to the Authorization Bearer header.
	// +optional
	Source *AuthorizationExtractionLocation `json:"source,omitempty"`

	// OAuth RFC 8693 subject token type. Defaults to IdToken
	// +optional
	TokenType *OAuthTokenType `json:"tokenType,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="has(self.url) ? !has(self.path) : true",message="path may not be set when url is set"
type CrossAppAccessEndpoint struct {
	// Token endpoint backend.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Token endpoint path; defaults to "/". Must start with "/".
	// +kubebuilder:validation:Pattern=`^/`
	// +optional
	Path *string `json:"path,omitempty"`

	// Client authentication for the token endpoint.
	// +required
	ClientAuth OAuthClientAuth `json:"clientAuth"`

	// Extra form params for this endpoint's token request; values are CEL expressions over the incoming request.
	// Parameters set by the gateway itself (for example `scope`, `audience`, or `client_id`) may not be overridden.
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k.lowerAscii() in ['grant_type', 'subject_token', 'subject_token_type', 'actor_token', 'actor_token_type', 'assertion', 'audience', 'resource', 'scope', 'requested_token_type', 'client_id', 'client_secret', 'client_assertion', 'client_assertion_type']))",message="additionalParams may not override a reserved OAuth parameter"
	// +optional
	AdditionalParams map[string]CELExpression `json:"additionalParams,omitempty"`
}

// Workload Authorization Grant (WAG) settings for backend authentication.
type WorkloadAuthorizationGrantAuth struct {
	// The platform's Workload Identity Provider, used for the RFC 8693 exchange
	// that turns the workload's credential into a WAG.
	// +required
	WorkloadIdentityProvider WorkloadAuthorizationGrantEndpoint `json:"workloadIdentityProvider"`

	// The authorization server, used for the RFC 7523 jwt-bearer exchange of the WAG.
	// +required
	AuthorizationServer WorkloadAuthorizationGrantEndpoint `json:"authorizationServer"`

	// Issuer identifier of the authorization server. The issued WAG is bound to this audience.
	// +required
	Audience ShortString `json:"audience"`

	// Resources sent to the authorization server.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Resources []string `json:"resources,omitempty"`

	// Scopes requested when obtaining the WAG from the Workload Identity Provider.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Scopes []string `json:"scopes,omitempty"`

	// Scopes requested when exchanging the WAG for an access token.
	// When omitted or empty, scope is omitted and the authorization server grants from the WAG's scope claim.
	// +kubebuilder:validation:MaxItems=64
	// +optional
	AccessTokenScopes *[]string `json:"accessTokenScopes,omitempty"`

	// Subject token sent to the Workload Identity Provider: the workload's own
	// credential, such as a Kubernetes service account token or a SPIFFE JWT-SVID.
	// Defaults to a JWT read from the Authorization Bearer header.
	// +optional
	SubjectToken *WorkloadAuthorizationGrantSubjectToken `json:"subjectToken,omitempty"`

	// Response cache configuration.
	// +optional
	Cache *OAuthTokenCache `json:"cache,omitempty"`
}

// +kubebuilder:validation:XValidation:rule="!has(self.tokenType) || self.tokenType != 'urn:ietf:params:oauth:token-type:wag'",message="tokenType wag is not supported by workloadAuthorizationGrant"
type WorkloadAuthorizationGrantSubjectToken struct {
	// Where to read the subject token. Defaults to the Authorization Bearer header.
	// +optional
	Source *AuthorizationExtractionLocation `json:"source,omitempty"`

	// OAuth RFC 8693 subject token type. Defaults to Jwt
	// +optional
	TokenType *OAuthTokenType `json:"tokenType,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="has(self.url) ? !has(self.path) : true",message="path may not be set when url is set"
type WorkloadAuthorizationGrantEndpoint struct {
	// Token endpoint backend.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Token endpoint path; defaults to "/". Must start with "/".
	// +kubebuilder:validation:Pattern=`^/`
	// +optional
	Path *string `json:"path,omitempty"`

	// Client authentication for the token endpoint. When unset, none is sent.
	// A WAG authorization server identifies the workload from the WAG and must
	// not require a client registration per workload.
	// +optional
	ClientAuth *OAuthClientAuth `json:"clientAuth,omitempty"`

	// Extra form params for this endpoint's token request; values are CEL expressions over the incoming request.
	// Parameters set by the gateway itself (for example `scope`, `audience`, or `client_id`) may not be overridden.
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k.lowerAscii() in ['grant_type', 'subject_token', 'subject_token_type', 'actor_token', 'actor_token_type', 'assertion', 'audience', 'resource', 'scope', 'requested_token_type', 'client_id', 'client_secret', 'client_assertion', 'client_assertion_type']))",message="additionalParams may not override a reserved OAuth parameter"
	// +optional
	AdditionalParams map[string]CELExpression `json:"additionalParams,omitempty"`
}

// OAuth token exchange settings for backend authentication.
// +kubebuilder:validation:XValidation:rule="!(has(self.actorToken) && has(self.grantType) && self.grantType == 'JwtBearer')",message="actorToken is only valid with TokenExchange grantType"
// +kubebuilder:validation:XValidation:rule="!(has(self.requestedTokenType) && has(self.grantType) && self.grantType == 'JwtBearer')",message="requestedTokenType is only valid with TokenExchange grantType"
// +kubebuilder:validation:XValidation:rule="!has(self.requestedTokenType) || self.requestedTokenType != 'IdJag'",message="requestedTokenType IdJag is only supported by crossAppAccess"
// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="has(self.url) ? !has(self.path) : true",message="path may not be set when url is set"
type OAuthTokenExchange struct {
	// RFC 8693 token endpoint backend.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Token endpoint path; defaults to "/". Must start with "/".
	// +kubebuilder:validation:Pattern=`^/`
	// +optional
	Path *string `json:"path,omitempty"`

	// RFC followed by the request. Defaults to TokenExchange (RFC 8693).
	// +optional
	GrantType *OAuthGrantType `json:"grantType,omitempty"`

	// Subject token / assertion source and type. Defaults to Authorization Bearer, AccessToken.
	// The token type may be a built-in value or a custom absolute URI for providers
	// that support custom token exchange profiles.
	// +optional
	SubjectToken *OAuthTokenSpec `json:"subjectToken,omitempty"`

	// RFC 8693 delegation actor token. TokenExchange grant only.
	// +optional
	ActorToken *OAuthActorToken `json:"actorToken,omitempty"`

	// Audiences sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Audiences []ShortString `json:"audiences,omitempty"`

	// Scopes sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Scopes []string `json:"scopes,omitempty"`

	// Resources sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Resources []string `json:"resources,omitempty"`

	// RFC 8693 requested_token_type. Unlike subject/actor token types, only the
	// built-in values may be requested; custom URIs are not supported here.
	// +kubebuilder:validation:Enum=AccessToken;Jwt;IdToken;IdJag
	// +optional
	RequestedTokenType *OAuthTokenType `json:"requestedTokenType,omitempty"`

	// Extra form params; values are CEL expressions over the incoming request.
	// Parameters set by the gateway itself (for example `scope`, `audience`, or `client_id`) may not be overridden.
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k.lowerAscii() in ['grant_type', 'subject_token', 'subject_token_type', 'actor_token', 'actor_token_type', 'assertion', 'audience', 'resource', 'scope', 'requested_token_type', 'client_id', 'client_secret', 'client_assertion', 'client_assertion_type']))",message="additionalParams may not override a reserved OAuth parameter"
	// +optional
	AdditionalParams map[string]CELExpression `json:"additionalParams,omitempty"`

	// Client authentication for the token endpoint. When unset, none is sent.
	// +optional
	ClientAuth *OAuthClientAuth `json:"clientAuth,omitempty"`

	// Where the exchanged token is written to the backend request.
	// Defaults to Authorization: Bearer.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`

	// Response cache configuration.
	// +optional
	Cache *OAuthTokenCache `json:"cache,omitempty"`
}

// OAuth 2.0 client credentials grant (RFC 6749 §4.4) settings for backend authentication.
// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="has(self.url) ? !has(self.path) : true",message="path may not be set when url is set"
// +kubebuilder:validation:XValidation:rule="has(self.clientAuth.secretRef) || has(self.clientAuth.privateKeyJwt)",message="clientAuth requires secretRef or privateKeyJwt for client credentials"
type OAuthClientCredentials struct {
	// OAuth 2.0 token endpoint backend.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Token endpoint path; defaults to "/". Must start with "/".
	// +kubebuilder:validation:Pattern=`^/`
	// +optional
	Path *string `json:"path,omitempty"`

	// Client authentication for the token endpoint.
	// +required
	ClientAuth OAuthClientAuth `json:"clientAuth"`

	// Audiences sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Audiences []ShortString `json:"audiences,omitempty"`

	// Scopes sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Scopes []string `json:"scopes,omitempty"`

	// Resources sent to the token endpoint.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Resources []string `json:"resources,omitempty"`

	// Extra form params; values are CEL expressions over the incoming request.
	// Parameters set by the gateway itself (for example `scope`, `audience`, or `client_id`) may not be overridden.
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k.lowerAscii() in ['grant_type', 'subject_token', 'subject_token_type', 'actor_token', 'actor_token_type', 'assertion', 'audience', 'resource', 'scope', 'requested_token_type', 'client_id', 'client_secret', 'client_assertion', 'client_assertion_type']))",message="additionalParams may not override a reserved OAuth parameter"
	// +optional
	AdditionalParams map[string]CELExpression `json:"additionalParams,omitempty"`

	// Where the issued token is written to the backend request.
	// Defaults to Authorization: Bearer.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`

	// Response cache configuration.
	// +optional
	Cache *OAuthTokenCache `json:"cache,omitempty"`
}

// +k8s:enum
type OAuthGrantType string

const (
	OAuthGrantTypeTokenExchange OAuthGrantType = "TokenExchange"
	OAuthGrantTypeJwtBearer     OAuthGrantType = "JwtBearer"
)

type OAuthTokenSpec struct {
	// Where to read the token. CEL `expression` variant is permitted.
	// +optional
	Source *AuthorizationExtractionLocation `json:"source,omitempty"`

	// OAuth token type. Empty defaults to AccessToken. Custom absolute URI values
	// are supported for subject tokens.
	// +optional
	TokenType *OAuthTokenType `json:"tokenType,omitempty"`
}

// +kubebuilder:validation:XValidation:rule="!has(self.mayAct) || self.mayAct != 'Required' || (has(self.tokenType) && self.tokenType == 'Jwt')",message="mayAct Required requires tokenType Jwt"
type OAuthActorToken struct {
	// Where to read the actor token. Actor tokens have no default source.
	// +required
	Source AuthorizationExtractionLocation `json:"source"`

	// OAuth token type. Empty defaults to AccessToken. Custom absolute URI values
	// are supported for actor tokens.
	// +optional
	TokenType *OAuthTokenType `json:"tokenType,omitempty"`

	// may_act claim validation mode. When omitted, may_act is not enforced.
	// +optional
	MayAct *OAuthMayActValidationMode `json:"mayAct,omitempty"`
}

// OAuthTokenType is an RFC 8693 token type. The built-in values below are
// translated to their URN form; any other value must be a custom absolute URI
// and is passed through unchanged. It is intentionally not a closed enum so
// subject/actor tokens can use provider-specific token type URIs.
type OAuthTokenType string

const (
	OAuthTokenTypeAccessToken OAuthTokenType = "AccessToken"
	OAuthTokenTypeJWT         OAuthTokenType = "Jwt"
	OAuthTokenTypeIDToken     OAuthTokenType = "IdToken"
	OAuthTokenTypeIDJAG       OAuthTokenType = "IdJag"
)

// +k8s:enum
type OAuthMayActValidationMode string

const (
	// Require the subject's may_act claim to authorize the actor.
	OAuthMayActValidationModeRequired OAuthMayActValidationMode = "Required"
)

// +k8s:enum
type OAuthClientAuthMethod string

const (
	OAuthClientAuthMethodClientSecretBasic OAuthClientAuthMethod = "ClientSecretBasic"
	OAuthClientAuthMethodClientSecretPost  OAuthClientAuthMethod = "ClientSecretPost"
	OAuthClientAuthMethodPrivateKeyJWT     OAuthClientAuthMethod = "PrivateKeyJwt"
)

// OAuthClientAuth configures token endpoint client authentication.
// +kubebuilder:validation:XValidation:rule="has(self.privateKeyJwt) == (has(self.method) && self.method == 'PrivateKeyJwt')",message="privateKeyJwt settings require method PrivateKeyJwt"
// +kubebuilder:validation:XValidation:rule="!has(self.secretRef) || !has(self.method) || self.method != 'PrivateKeyJwt'",message="secretRef is not valid with method PrivateKeyJwt"
// +kubebuilder:validation:XValidation:rule="has(self.secretRef) || has(self.privateKeyJwt) || (has(self.method) && self.method == 'ClientSecretPost')",message="clientAuth without secretRef requires method ClientSecretPost or PrivateKeyJwt"
// +kubebuilder:validation:XValidation:rule="!has(self.privateKeyJwt) || has(self.privateKeyJwt.assertionAudience)",message="assertionAudience is required when using privateKeyJwt"
type OAuthClientAuth struct {
	// Client ID sent to the token endpoint.
	// +kubebuilder:validation:MinLength=1
	// +required
	ClientID string `json:"clientId"`

	// Secret providing the `clientSecret` key by default; override via
	// `secretRef.key`. When omitted, client_id is sent without a secret, which
	// is only valid with ClientSecretPost.
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`

	// Client assertion settings. Required when method is PrivateKeyJwt.
	// +optional
	PrivateKeyJWT *OAuthPrivateKeyJWT `json:"privateKeyJwt,omitempty"`

	// Client authentication method. Defaults to ClientSecretBasic.
	// +optional
	Method *OAuthClientAuthMethod `json:"method,omitempty"`
}

// OAuthPrivateKeyJWT configures RFC 7523 private_key_jwt client authentication.
// +kubebuilder:validation:XValidation:rule="has(self.certificateRef) == has(self.certificateHeader)",message="certificateRef and certificateHeader must be set together"
type OAuthPrivateKeyJWT struct {
	// PEM-encoded RSA or EC private key; key defaults to `signingKey`.
	// +required
	SigningKeyRef LocalSecretKeyRef `json:"signingKeyRef"`

	// PEM-encoded X.509 certificate chain, leaf first, for certificateHeader. The
	// leaf public key should match signingKeyRef; a mismatch only logs a warning
	// but the token endpoint will reject the assertions. Required when
	// certificateHeader is set. The key defaults to `certificate`.
	// +optional
	CertificateRef *LocalSecretKeyRef `json:"certificateRef,omitempty"`

	// JWS certificate header. Required when certificateRef is set.
	// +optional
	CertificateHeader *OAuthPrivateKeyJWTCertificateHeader `json:"certificateHeader,omitempty"`

	// JWS signing algorithm. Defaults to RS256.
	// +optional
	Alg *JwtSigningAlg `json:"alg,omitempty"`

	// Optional JWS key ID header.
	// +optional
	KeyID *string `json:"kid,omitempty"`

	// Audience for the client assertion, typically the token endpoint URL.
	// For OIDC, defaults to the provider's token endpoint URL when omitted.
	// +kubebuilder:validation:MinLength=1
	// +optional
	AssertionAudience *string `json:"assertionAudience,omitempty"`
}

// +k8s:enum
type OAuthPrivateKeyJWTCertificateHeader string

const (
	OAuthPrivateKeyJWTCertificateHeaderX5C     OAuthPrivateKeyJWTCertificateHeader = "x5c"
	OAuthPrivateKeyJWTCertificateHeaderX5TS256 OAuthPrivateKeyJWTCertificateHeader = "x5t#S256"
)

// +k8s:enum
type JwtSigningAlg string

const (
	JwtSigningAlgRS256 JwtSigningAlg = "RS256"
	JwtSigningAlgRS384 JwtSigningAlg = "RS384"
	JwtSigningAlgRS512 JwtSigningAlg = "RS512"
	JwtSigningAlgPS256 JwtSigningAlg = "PS256"
	JwtSigningAlgES256 JwtSigningAlg = "ES256"
	JwtSigningAlgES384 JwtSigningAlg = "ES384"
)

// JwtSignAuth signs a short-lived JWT with a private key on each request and
// sends it to the backend, for upstreams that require per-request keypair
// JWTs (e.g. the Snowflake SQL API) rather than a static credential.
// The claims map is invisible to CEL; the controller enforces cross-map
// overlap and requiredClaims membership at translation time.
type JwtSignAuth struct {
	// Secret providing the `signingKey` key with a PEM-encoded RSA or EC private key.
	// +required
	SigningKeyRef LocalSecretObjectRef `json:"signingKeyRef"`

	// JWS signing algorithm. Defaults to RS256.
	// +optional
	Alg *JwtSigningAlg `json:"alg,omitempty"`

	// Optional JWS key ID header.
	// +optional
	KeyID *string `json:"kid,omitempty"`

	// Static claims added to every token (e.g. iss, sub, aud). Values may be
	// any JSON value (e.g. a string, number, bool, or array). iat, exp, and
	// nbf are reserved for the signer and cannot be configured here; the
	// controller rejects them at translation time.
	// +optional
	Claims map[string]apiextensionsv1.JSON `json:"claims,omitempty"`

	// Per-request claims from CEL over the request, keyed by claim name.
	// Names must not appear in claims; iat, exp, and nbf are reserved.
	// +kubebuilder:validation:MinProperties=1
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k in ['iat', 'exp', 'nbf']))",message="claimExpressions may not set reserved claims iat, exp, or nbf"
	// +kubebuilder:validation:XValidation:rule="self.all(k, k != '')",message="claimExpressions names must not be empty"
	// +optional
	ClaimExpressions map[string]CELExpression `json:"claimExpressions,omitempty"`

	// Claims that must be present in the token; a required claim whose
	// expression fails or yields null rejects the request. Each entry must
	// name a claim configured in claims or claimExpressions.
	// +kubebuilder:validation:MaxItems=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !(k in ['iat', 'exp', 'nbf']))",message="requiredClaims may not list reserved claims iat, exp, or nbf"
	// +optional
	RequiredClaims []string `json:"requiredClaims,omitempty"`

	// Token lifetime used for exp. Defaults to 300s.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="ttl must be at least 1 second"
	// +optional
	TTL *Duration `json:"ttl,omitempty"`

	// Where the signed token is written on the backend request.
	// Defaults to the Authorization header with a "Bearer " prefix.
	// +optional
	Location *AuthorizationLocation `json:"location,omitempty"`
}

type OAuthTokenCache struct {
	// +optional
	InMemory *OAuthInMemoryTokenCache `json:"inMemory,omitempty"`
}

type OAuthInMemoryTokenCache struct {
	// Default 8192; 0 disables the cache.
	// +optional
	MaxEntries *uint32 `json:"maxEntries,omitempty"`

	// TTL used when the token endpoint omits expires_in. Default 300s.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1s')",message="defaultTtl must be at least 1 second"
	// +optional
	DefaultTTL *Duration `json:"defaultTtl,omitempty"`
}

// +k8s:enum
type GcpAuthType string

const (
	GcpAuthTypeAccessToken GcpAuthType = "AccessToken"
	GcpAuthTypeIdToken     GcpAuthType = "IdToken"
)

// Google Cloud authentication settings.
// +kubebuilder:validation:XValidation:rule="has(self.audience) ? self.type == 'IdToken' : true",message="audience is only valid with IdToken"
type GcpAuth struct {
	// Token type: `AccessToken` (default) for most GCP services, or `IdToken`, for example for
	// Cloud Run.
	//
	// +optional
	Type *GcpAuthType `json:"type,omitempty"`
	// Credential (a `Secret` by default) holding ADC-compatible Google credential JSON under
	// `credentials.json`, or `secretRef.key`. If unset, ambient credentials are used.
	//
	// +optional
	SecretRef *LocalSecretKeyRef `json:"secretRef,omitempty"`
	// Audience for an `IdToken`. Defaults to `https://<backend-hostname>` for hostname targets.
	// Required for other targets.
	//
	// +optional
	Audience *ShortString `json:"audience,omitempty"`
}

// AWS authentication settings for the backend.
//
// +kubebuilder:validation:XValidation:rule="!(has(self.secretRef) && has(self.assumeRole))",message="secretRef and assumeRole are mutually exclusive"
type AwsAuth struct {
	// AWS credentials (a `Secret` by default) with `accessKey`, `secretKey`, and optional
	// `sessionToken` keys.
	// +optional
	SecretRef *LocalSecretObjectRef `json:"secretRef,omitempty"`

	// STS AssumeRole before signing requests, using ambient AWS credentials as the source.
	//
	// +optional
	AssumeRole *AwsAssumeRole `json:"assumeRole,omitempty"`

	// SigV4 signing service, for example `bedrock` or `execute-api`. If unset, typed AWS backends
	// may set it.
	//
	// +optional
	ServiceName *ShortString `json:"serviceName,omitempty"`

	// SigV4 signing region, for example `us-east-1`. If unset, typed AWS backends may set it;
	// otherwise the ambient region is used.
	//
	// +optional
	Region *ShortString `json:"region,omitempty"`
}

// AWS STS AssumeRole settings for backend authentication.
//
// +kubebuilder:validation:AtMostOneOf=sessionName;sessionNameExpression
type AwsAssumeRole struct {
	// AWS IAM role ARN to assume.
	//
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:Pattern="^arn:aws[a-z-]*:iam::[0-9]{12}:role/.+$"
	// +required
	RoleArn string `json:"roleArn"`

	// Role session name for CloudTrail and cost attribution. If both session-name fields are
	// omitted, the AWS SDK generates the name.
	//
	// +optional
	// +kubebuilder:validation:Pattern="^[\\w+=,.@-]{2,64}$"
	SessionName *string `json:"sessionName,omitempty"`

	// CEL expression producing the session name per request, for example `jwt.sub`. Requests that
	// yield an invalid name are rejected.
	//
	// +optional
	SessionNameExpression *CELExpression `json:"sessionNameExpression,omitempty"`

	// STS session tags for AWS cost attribution; at most 50.
	//
	// +optional
	// +listType=map
	// +listMapKey=key
	// +kubebuilder:validation:MaxItems=50
	Tags []AwsSessionTag `json:"tags,omitempty"`

	// ExternalID is set when the role's trust policy requires sts:ExternalId.
	//
	// +optional
	// +kubebuilder:validation:MinLength=2
	// +kubebuilder:validation:MaxLength=1224
	// +kubebuilder:validation:Pattern="^[\\w+=,.@:/-]+$"
	ExternalID *string `json:"externalId,omitempty"`
}

// STS session tag. Set exactly one of `value` or `expression`.
//
// +kubebuilder:validation:XValidation:rule="has(self.value) != has(self.expression)",message="exactly one of value or expression must be set"
type AwsSessionTag struct {
	// Key is the tag key.
	//
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=128
	// +required
	Key string `json:"key"`

	// Value is a static tag value.
	//
	// +optional
	// +kubebuilder:validation:MaxLength=256
	Value *string `json:"value,omitempty"`

	// CEL expression producing the tag value per request, for example `jwt.sub`. Invalid values
	// reject the request.
	//
	// +optional
	Expression *CELExpression `json:"expression,omitempty"`
}

// AzureAuth configures authentication to Azure services. At most one explicit
// credential source may be set. When none is set, authentication is implicit:
// the method is automatically detected from the environment, which resolves to
// Workload Identity when running on Kubernetes.
//
// +kubebuilder:validation:AtMostOneOf=secretRef;managedIdentity;workloadIdentity
// +kubebuilder:validation:XValidation:rule="!has(self.managedIdentity) || !has(self.scopes) || self.scopes.size() == 1",message="managedIdentity supports exactly one scope"
type AzureAuth struct {
	// Scopes requested for the Azure access token. When omitted, the scope is
	// inferred from the backend hostname. Managed Identity supports exactly one
	// scope.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Scopes []string `json:"scopes,omitempty"`

	// Credential source for Azure credentials, defaulting to a Kubernetes
	// `Secret`. The default Secret resolver expects `clientID`, `tenantID`, and
	// `clientSecret` keys.
	//
	// +optional
	SecretRef *LocalSecretObjectRef `json:"secretRef,omitempty"`

	// Managed identity authentication settings. Leave this object empty to use
	// the system-assigned identity. To use a user-assigned identity, set one of
	// `clientId`, `objectId`, or `resourceId`.
	//
	// +optional
	ManagedIdentity *AzureManagedIdentity `json:"managedIdentity,omitempty"`

	// Workload identity authentication settings. Uses the federated token and
	// Azure env vars projected into the data plane pod. Recommended on AKS with
	// Workload Identity enabled.
	//
	// +optional
	WorkloadIdentity *AzureWorkloadIdentity `json:"workloadIdentity,omitempty"`
}

// AzureManagedIdentity configures authentication with an Azure managed
// identity. Leave all identifiers unset to use the system-assigned identity.
// To use a user-assigned identity, set one identifier.
//
// +kubebuilder:validation:AtMostOneOf=clientId;objectId;resourceId
type AzureManagedIdentity struct {
	// Client ID of the user-assigned managed identity.
	//
	// +optional
	ClientID string `json:"clientId,omitempty"`

	// Object ID of the user-assigned managed identity.
	//
	// +optional
	ObjectID string `json:"objectId,omitempty"`

	// Resource ID of the user-assigned managed identity.
	//
	// +optional
	ResourceID string `json:"resourceId,omitempty"`
}

// AzureWorkloadIdentity configures Azure Workload Identity authentication.
type AzureWorkloadIdentity struct {
}

type BackendAuthPassthrough struct {
}

// +kubebuilder:validation:AtLeastOneFieldSet
type BackendAI struct {
	// Enriches requests sent to the LLM provider by appending and prepending system prompts. This can be configured only for
	// LLM providers that use the `CHAT` or `CHAT_STREAMING` API route type.
	// +optional
	PromptEnrichment *AIPromptEnrichment `json:"prompt,omitempty"`

	// Guardrails for LLM requests and responses.
	// +optional
	PromptGuard *AIPromptGuard `json:"promptGuard,omitempty"`

	// Defaults to merge with user input fields. If the field is already set, the field in the request is used.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Defaults []FieldDefault `json:"defaults,omitempty"`
	// Overrides to merge with user input fields. If the field is already set, the field is overwritten.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Overrides []FieldDefault `json:"overrides,omitempty"`
	// CEL transformations to compute and set fields in the request body.
	// The expression result overwrites any existing value for that field.
	// This has a higher priority than `overrides` if both are set for the same
	// key.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +listType=map
	// +listMapKey=field
	// +optional
	Transformations []FieldTransformation `json:"transformations,omitempty"`

	// CEL transformations to compute and set fields in the request body.
	// The expression result overwrites any existing value for that field.
	// This has a higher priority than `overrides` if both are set for the same
	// key.
	// Those transformations are applied after the request is converted to the provider's format, so they can be used to set provider-specific fields.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +listType=map
	// +listMapKey=field
	// +optional
	FinalTransformations []FieldTransformation `json:"finalTransformations,omitempty"`

	// Maps friendly model names to actual provider model names.
	// Example: `{"fast": "gpt-3.5-turbo", "smart": "gpt-4-turbo"}`.
	// Note: This field is only applicable when using the agentgateway data plane.
	// +kubebuilder:validation:MaxProperties=64
	// +optional
	ModelAliases map[string]string `json:"modelAliases,omitempty"`

	// Automatic prompt caching for supported providers: Anthropic, Anthropic
	// models on Vertex AI, and AWS Bedrock (Claude 3+ and Nova models).
	// Reduces API costs by caching static content like system prompts and tool definitions.
	// Cache marks sent by the client take precedence: if a request already has any,
	// the policy adds none.
	// +optional
	PromptCaching *PromptCachingConfig `json:"promptCaching,omitempty"`

	// Rules for identifying the type of traffic to handle.
	// The keys are URL path suffixes matched using ends-with comparison, for
	// example `"/v1/chat/completions"`.
	// The special `*` wildcard matches any path.
	// If not specified, all traffic defaults to `completions` type.
	// +optional
	Routes map[string]RouteType `json:"routes,omitempty"`
}

// How the AI gateway should process incoming requests
// based on the URL path and the API format expected.
// +k8s:enum
type RouteType string

const (
	// RouteTypeCompletions processes OpenAI `/v1/chat/completions` format requests.
	RouteTypeCompletions RouteType = "Completions"

	// RouteTypeMessages processes Anthropic `/v1/messages` format requests.
	RouteTypeMessages RouteType = "Messages"

	// RouteTypeModels handles the `/v1/models` endpoint.
	RouteTypeModels RouteType = "Models"

	// RouteTypePassthrough sends requests upstream as-is without LLM processing.
	RouteTypePassthrough RouteType = "Passthrough"

	// RouteTypeDetect sends requests as-is but attempts to extract
	// request/response metadata for telemetry and rate limiting.
	RouteTypeDetect RouteType = "Detect"

	// RouteTypeResponses processes OpenAI `/v1/responses` format requests.
	RouteTypeResponses RouteType = "Responses"

	// RouteTypeAnthropicTokenCount processes Anthropic
	// `/v1/messages/count_tokens` format requests.
	RouteTypeAnthropicTokenCount RouteType = "AnthropicTokenCount" //nolint:gosec // G101: False positive - this is a route type name, not credentials

	// RouteTypeEmbeddings processes OpenAI `/v1/embeddings` format requests.
	RouteTypeEmbeddings RouteType = "Embeddings"

	// RouteTypeRealtime processes OpenAI `/v1/realtime` requests.
	RouteTypeRealtime RouteType = "Realtime"

	// RouteTypeRerank processes Cohere `/v2/rerank` format requests.
	RouteTypeRerank RouteType = "Rerank"

	// RouteTypeGenerateContent processes Gemini `models/{model}:generateContent`
	// and `models/{model}:streamGenerateContent` format requests.
	RouteTypeGenerateContent RouteType = "GenerateContent"

	// RouteTypeGeminiCountTokens processes Gemini `models/{model}:countTokens`
	// format requests.
	RouteTypeGeminiCountTokens RouteType = "GeminiCountTokens"

	// RouteTypeDecisions processes OpenAI `/v1/decisions` format requests.
	RouteTypeDecisions RouteType = "Decisions"

	// RouteTypeSystemOne processes TypeSafe `/v1/systemone` format requests.
	RouteTypeSystemOne RouteType = "SystemOne"
)

// +kubebuilder:validation:AtLeastOneFieldSet
type BackendMCP struct {
	// MCP backend authorization. Unlike authorization at the HTTP level, which rejects
	// unauthorized requests with a `403` error, this policy works at the
	// `MCPBackend` level.
	//
	// List operations, such as `list_tools`, will have each item evaluated.
	// Items that do not meet the rule will be filtered.
	//
	// Get or call operations, such as `call_tool`, will evaluate the specific
	// item and reject requests that do not meet the rule.
	// +optional
	Authorization *Authorization `json:"authorization,omitempty"`
	// Backend MCP authentication is deprecated.
	//
	// Use `spec.traffic.jwtAuthentication.mcp` on an `AgentgatewayPolicy`
	// to authenticate requests before transformation and rate limiting.
	//
	// +optional
	Authentication *MCPAuthentication `json:"authentication,omitempty"`

	// Remote and in-process CEL policy processors for MCP requests and responses.
	// +optional
	Guardrails *MCPGuardrails `json:"guardrails,omitempty"`
}

// MCPMethodPhase controls when an MCP method is run through the guardrails pipeline.
// +k8s:enum
type MCPMethodPhase string

const (
	MCPMethodPhaseOff      MCPMethodPhase = "Off"
	MCPMethodPhaseRequest  MCPMethodPhase = "Request"
	MCPMethodPhaseResponse MCPMethodPhase = "Response"
	MCPMethodPhaseFull     MCPMethodPhase = "Full"
)

// MCPGuardrails is the MCP-layer analog of Envoy ext_authz: an ordered chain of
// policy processors invoked per JSON-RPC method.
type MCPGuardrails struct {
	// `processors` is the ordered list of policy processors applied to matched
	// methods. Processors run in the order listed; the first to reject a request
	// short-circuits the chain.
	// +required
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	Processors []MCPGuardrailsProcessor `json:"processors"`
}

// MCPGuardrailsProcessor selects a single policy processor. Exactly one variant must be set.
// +kubebuilder:validation:ExactlyOneOf=remote;expression
type MCPGuardrailsProcessor struct {
	// `remote` configures a gRPC policy server.
	// +optional
	Remote *MCPGuardrailsRemote `json:"remote,omitempty"`

	// In-process guardrail driven by CEL expressions.
	// +optional
	Expression *MCPGuardrailsExpression `json:"expression,omitempty"`

	// `methods` is the allowlist of JSON-RPC methods (e.g. `tools/call`,
	// `tools/list`) routed through this processor, keyed by method name with the
	// phase it runs in. Keys may be exact, a prefix wildcard (`tools/*`), a suffix
	// wildcard (`*/list`), or `*` for all methods; the most specific match wins.
	// Methods matching no key, including unknown ones, bypass this processor.
	// +required
	// +kubebuilder:validation:MinProperties=1
	// +kubebuilder:validation:MaxProperties=64
	// +kubebuilder:validation:XValidation:rule="self.all(k, !k.contains('*') || (k.indexOf('*') == k.lastIndexOf('*') && (k.indexOf('*') == 0 || k.indexOf('*') == size(k) - 1)))",message="method wildcards must be '*', a prefix like 'tools/*', or a suffix like '*/list'"
	Methods map[string]MCPMethodPhase `json:"methods"`
}

// In-process guardrail driven by CEL expressions.
// +kubebuilder:validation:ExactlyOneOf=reject;transform
type MCPGuardrailsExpression struct {
	// Condition gating the action; absent means always.
	// +optional
	Condition *CELExpression `json:"condition,omitempty"`

	// Reject with this message.
	// +optional
	// +kubebuilder:validation:MinLength=1
	// +kubebuilder:validation:MaxLength=4096
	Reject *string `json:"reject,omitempty"`

	// Returns a replacement body (`mcp.params` on requests or `mcp.result` on responses).
	// Use `merge` to preserve fields you do not wish to mutate; `null` leaves the body unchanged.
	// +optional
	Transform *CELExpression `json:"transform,omitempty"`
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="!has(self.url) || self.url.matches('^https?://[^/?#]+$')",message="url must not include a path"
type MCPGuardrailsRemote struct {
	// References the remote guardrails policy server.
	// Supported types: `Service` and `Backend`.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// `failureMode` controls behavior when the policy server is unreachable
	// or returns an error. `FailOpen` allows the request; `FailClosed`
	// (default) denies it.
	// +optional
	FailureMode FailureMode `json:"failureMode,omitempty"`

	// `metadata` is static or CEL-evaluated context surfaced to the policy
	// server as fields of the `metadata_context` google.protobuf.Struct,
	// keyed by config key. Values are CEL expressions.
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	Metadata map[string]CELExpression `json:"metadata,omitempty"`

	// `allowedRequestHeaders` lists the incoming request headers forwarded to
	// the policy server in `McpRequest.headers`. If empty, all headers and
	// pseudo-headers (`:authority`, `:method`, ...) are forwarded. Matching is
	// case-insensitive.
	// +optional
	// +listType=set
	// +kubebuilder:validation:MaxItems=64
	AllowedRequestHeaders []HeaderName `json:"allowedRequestHeaders,omitempty"`

	// `disallowedRequestHeaders` lists header names never forwarded to the
	// policy server, even if listed in `allowedRequestHeaders`. Matching is
	// case-insensitive.
	// +optional
	// +listType=set
	// +kubebuilder:validation:MaxItems=64
	DisallowedRequestHeaders []HeaderName `json:"disallowedRequestHeaders,omitempty"`
}

type MCPAuthentication struct {
	// Metadata to use for MCP resources.
	// +optional
	ResourceMetadata map[string]apiextensionsv1.JSON `json:"resourceMetadata"`

	// Identity provider to use for authentication.
	// +optional
	McpIDP *McpIDP `json:"provider,omitempty"`

	// IdP that issued the JWT. This corresponds to the
	// `iss` claim ([RFC 7519 §4.1.1](https://tools.ietf.org/html/rfc7519#section-4.1.1)).
	// +optional
	Issuer ShortString `json:"issuer,omitempty"`

	// Allowed audiences that are allowed
	// access. This corresponds to the `aud` claim
	// ([RFC 7519 §4.1.3](https://datatracker.ietf.org/doc/html/rfc7519#section-4.1.3)).
	// If unset, any audience is allowed.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=64
	// +optional
	Audiences []string `json:"audiences,omitempty"`

	// Remote JSON Web Key used to validate the signature of
	// the JWT.
	// +required
	JWKS RemoteJWKS `json:"jwks"`

	// Validation mode for JWT authentication. Defaults to `Strict`.
	// +optional
	Mode JWTAuthenticationMode `json:"mode,omitempty"`

	// Additional JWT claim presence requirements. Defaults to requiring `exp`.
	// Issuer validation always requires `iss`; a non-empty audiences list also
	// requires `aud`, regardless of these options. An empty `requiredClaims`
	// list removes only the additional presence requirements. Expiration is
	// still checked whenever `exp` is present.
	// +optional
	Validation *JWTValidationOptions `json:"validation,omitempty"`

	// Client ID to use for short-circuiting Dynamic Client Registration.
	// If set, the gateway will not proxy registration requests to the IDP and instead return this client ID.
	// +optional
	ClientID *string `json:"clientId,omitempty"`

	// Reference to a Kubernetes Secret holding the OAuth client secret of the app
	// registration identified by `clientId` (for example Entra ID confidential clients,
	// which require the secret at the token endpoint). The gateway injects it into the
	// token requests it proxies to the provider. Defaults to the `clientSecret` key;
	// override via `clientSecretRef.key`.
	// +optional
	ClientSecretRef *LocalSecretKeyRef `json:"clientSecretRef,omitempty"`
}

// +k8s:enum
type McpIDP string

const (
	Auth0     McpIDP = "Auth0"
	Keycloak  McpIDP = "Keycloak"
	Okta      McpIDP = "Okta"
	Descope   McpIDP = "Descope"
	Authentik McpIDP = "Authentik"
	Entra     McpIDP = "Entra"
)

// +k8s:enum
type BackendTunnelMode string

const (
	// Auto uses CONNECT for TLS and non-HTTP transports, and absolute-form requests for plaintext HTTP.
	BackendTunnelModeAuto BackendTunnelMode = "Auto"
	// Connect uses CONNECT for all transports, including plaintext HTTP.
	BackendTunnelModeConnect BackendTunnelMode = "Connect"
)

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
type BackendTunnel struct {
	// Proxy server to reach.
	// Supported types: `Service` and `Backend`.
	// +kubebuilder:validation:XValidation:rule="!has(self.url) || self.url.matches('^https?://[^/?#]+$')",message="url must not include a path for backend tunnel"
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// How requests are sent through the proxy.
	// Defaults to `Auto`.
	// +optional
	Mode BackendTunnelMode `json:"mode,omitempty"`
}

type BackendHTTP struct {
	// HTTP version for backend connections. If unset: the Service `appProtocol`, `HTTP2` for gRPC,
	// the client's protocol for plaintext, or `HTTP1` for HTTPS.
	// +optional
	Version *HTTPVersion `json:"version,omitempty"`

	// Deadline for receiving a response from the backend.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1ms')",message="requestTimeout must be at least 1ms"
	// +optional
	RequestTimeout *Duration `json:"requestTimeout,omitempty"`
}

// +k8s:enum
type HTTPVersion string

const (
	HTTPVersion1 HTTPVersion = "HTTP1"
	HTTPVersion2 HTTPVersion = "HTTP2"
)

type BackendTCP struct {
	// Settings for enabling TCP keepalives on the
	// connection.
	// +optional
	Keepalive *Keepalive `json:"keepalive,omitempty"`
	// Deadline for establishing a connection to
	// the destination.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('100ms')",message="connectTimeout must be at least 100ms"
	// +optional
	ConnectTimeout *Duration `json:"connectTimeout,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Transformation struct {
	// Request transformation settings.
	// +optional
	Request *Transform `json:"request,omitempty"`

	// Response transformation settings.
	// +optional
	Response *Transform `json:"response,omitempty"`
}

type TransformationConditional struct {
	// CEL expression that must evaluate to true for this policy to execute.
	// +optional
	Condition CELExpression `json:"condition,omitempty"`
	// Policy to apply when the condition matches.
	// +required
	Policy Transformation `json:"policy"`
}

// +kubebuilder:validation:ConditionalPolicy
// +kubebuilder:validation:AtLeastOneFieldSet
type TransformationOrConditional struct {
	// Request transformation settings.
	// +optional
	Request *Transform `json:"request,omitempty"`

	// Response transformation settings.
	// +optional
	Response *Transform `json:"response,omitempty"`

	// Conditional policy execution. Set this or the top-level transformation fields.
	// The first matching policy will be executed.
	// A single policy may be provided without a condition set; if so, it must be the last policy and will be the fallback
	// in case no conditions are met.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="conditional entries without condition must be last",rule="self.filter(e, !has(e.condition)).size() <= 1 && (!self.exists(e, !has(e.condition)) || !has(self[size(self) - 1].condition))"
	Conditional []TransformationConditional `json:"conditional,omitempty"`
}

func (t *TransformationOrConditional) ConditionalPolicy() (*Transformation, iter.Seq[ConditionalPolicyEntry[Transformation]]) {
	seq := mapseq(t.Conditional, func(t TransformationConditional) ConditionalPolicyEntry[Transformation] {
		return ConditionalPolicyEntry[Transformation]{
			Condition: t.Condition,
			Policy:    t.Policy,
		}
	})
	if len(t.Conditional) > 0 {
		return nil, seq
	}
	return &Transformation{Request: t.Request, Response: t.Response}, seq
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Transform struct {
	// Headers to set and the values to use.
	//
	// +listType=map
	// +listMapKey=name
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Set []HeaderTransformation `json:"set,omitempty"`

	// Headers to add to the request and what each value
	// should be set to. If there is already a header with these values then
	// append the value as an extra entry.
	//
	// +listType=map
	// +listMapKey=name
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Add []HeaderTransformation `json:"add,omitempty"`

	// Header names to remove from the request or
	// response.
	//
	// +listType=set
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Remove []HeaderName `json:"remove,omitempty"`

	// HTTP body transformation.
	// +optional
	Body *CELExpression `json:"body,omitempty"`

	// Stores CEL-evaluated values under the `metadata` CEL variable
	// for subsequent policy evaluations. `metadata` is evaluated before header
	// or body transformations.
	//
	// +kubebuilder:validation:MinProperties=1
	// +kubebuilder:validation:MaxProperties=16
	// +optional
	Metadata map[string]CELExpression `json:"metadata,omitempty"`
}

// HTTP header name.
//
// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=256
// +kubebuilder:validation:Pattern=`^:?[A-Za-z0-9!#$%&'*+\-.^_\x60|~]+$`
// +kubebuilder:validation:XValidation:rule="!self.startsWith(':') || self in [':authority', ':method', ':path', ':scheme', ':status']",message="pseudo-headers must be one of :authority, :method, :path, :scheme, or :status"
// +k8s:deepcopy-gen=false
type HeaderName string

// HTTP header name that does not allow pseudo-headers.
//
// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=256
// +kubebuilder:validation:Pattern=`^[A-Za-z0-9!#$%&'*+\-.^_\x60|~]+$`
// +k8s:deepcopy-gen=false
type HTTPHeaderName string

type DirectResponseHeader struct {
	// The name of the header to set.
	// +required
	Name HTTPHeaderName `json:"name"`
	// CEL expression that generates the output value for
	// the header.
	// +required
	Value CELExpression `json:"value"`
}

type HeaderTransformation struct {
	// The name of the header to add.
	// +required
	Name HeaderName `json:"name"`
	// CEL expression that generates the output value for
	// the header.
	// +required
	Value CELExpression `json:"value"`
}

// How HTTP bodies are delivered to the external processor.
// +k8s:enum
type BodySendMode string

const (
	// BodySendModeNone does not send the body to the external processor.
	BodySendModeNone BodySendMode = "None"
	// BodySendModeBuffered buffers the full body before sending it to the
	// external processor. Returns an error if the body exceeds the
	// configured body buffer limit.
	BodySendModeBuffered BodySendMode = "Buffered"
	// BodySendModeBufferedPartial buffers up to the configured body buffer limit.
	// If the body exceeds that limit, it sends the buffered prefix instead of
	// returning an error.
	BodySendModeBufferedPartial BodySendMode = "BufferedPartial"
	// BodySendModeFullDuplexStreamed streams the body to the external processor.
	BodySendModeFullDuplexStreamed BodySendMode = "FullDuplexStreamed"
)

// Whether HTTP headers are delivered to the external processor.
// +k8s:enum
type HeaderSendMode string

const (
	// HeaderSendModeSend sends headers to the external processor.
	HeaderSendModeSend HeaderSendMode = "Send"
	// HeaderSendModeSkip does not send headers to the external processor.
	HeaderSendModeSkip HeaderSendMode = "Skip"
)

// Whether HTTP trailers are delivered to the external processor.
// +k8s:enum
type TrailerSendMode string

const (
	// TrailerSendModeSkip does not send trailers to the external processor.
	TrailerSendModeSkip TrailerSendMode = "Skip"
	// TrailerSendModeSend sends trailers to the external processor.
	TrailerSendModeSend TrailerSendMode = "Send"
)

// External processor request and response phase settings.
type ProcessingOptions struct {
	// How request bodies are sent to the external processor.
	// Defaults to `FullDuplexStreamed`.
	// +optional
	RequestBodyMode *BodySendMode `json:"requestBodyMode,omitempty"`

	// How response bodies are sent to the external processor.
	// Defaults to `FullDuplexStreamed`.
	// +optional
	ResponseBodyMode *BodySendMode `json:"responseBodyMode,omitempty"`

	// Whether request headers are sent to the external processor.
	// Defaults to `Send`.
	// +optional
	RequestHeaderMode *HeaderSendMode `json:"requestHeaderMode,omitempty"`

	// Whether response headers are sent to the external processor.
	// Defaults to `Send`.
	// +optional
	ResponseHeaderMode *HeaderSendMode `json:"responseHeaderMode,omitempty"`

	// Whether request trailers are sent to the external processor.
	// Defaults to `Send`.
	// +optional
	RequestTrailerMode *TrailerSendMode `json:"requestTrailerMode,omitempty"`

	// Whether response trailers are sent to the external processor.
	// Defaults to `Send`.
	// +optional
	ResponseTrailerMode *TrailerSendMode `json:"responseTrailerMode,omitempty"`

	// Allows ext_proc `mode_override` values from matching header responses to update
	// subsequent request/response processing phases for this exchange. Defaults to `false`.
	// +optional
	AllowModeOverride bool `json:"allowModeOverride,omitempty"`
}

// NamespacedMetadataContext holds the CEL expressions for a single metadata
// namespace, keyed by the metadata key within that namespace.
type NamespacedMetadataContext map[string]CELExpression

// +kubebuilder:validation:XValidation:rule="!has(self.url) || self.url.matches('^https?://[^/?#]+$')",message="url must not include a path"
type ExtProc struct {
	// External Processor server to reach.
	// Supported types: `Service` and `Backend`.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Behavior when the external processor is unavailable or returns an error.
	// "FailOpen" allows the request to continue, as long as the request body has not
	// been sent (or started streaming) to the ext_proc. Once the request body has
	// started streaming to the ext_proc, the request will fail closed on error.
	// "FailClosed" (default) rejects the request on any failure.
	// +optional
	FailureMode FailureMode `json:"failureMode,omitempty"`

	// How request and response phases are sent to ext_proc.
	// +optional
	ProcessingOptions *ProcessingOptions `json:"processingOptions,omitempty"`

	// Metadata to send to the external processor in the
	// `metadata_context.filter_metadata` field of the ProcessingRequest.
	// Keyed by metadata namespace, then by key within that namespace; values are
	// CEL expressions evaluated per request.
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	MetadataContext map[string]NamespacedMetadataContext `json:"metadataContext,omitempty"`

	// Request attributes to send to the external processor in the request
	// `attributes` field of the ProcessingRequest. Values are CEL expressions
	// evaluated per request.
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	RequestAttributes map[string]CELExpression `json:"requestAttributes,omitempty"`

	// Response attributes to send to the external processor in the response
	// `attributes` field of the ProcessingRequest. Values are CEL expressions
	// evaluated per response.
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	ResponseAttributes map[string]CELExpression `json:"responseAttributes,omitempty"`
}

type ExtProcConditional struct {
	// CEL expression that must evaluate to true for this policy to execute.
	// +optional
	Condition CELExpression `json:"condition,omitempty"`
	// Policy to apply when the condition matches.
	// +required
	// +kubebuilder:validation:XValidation:rule="[has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url is required"
	Policy ExtProc `json:"policy"`
}

// +kubebuilder:validation:ConditionalPolicy
// +kubebuilder:validation:XValidation:rule="has(self.conditional) ? (!has(self.backendRef) && !has(self.url)) : [has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url must be set unless conditional is set"
type ExtProcOrConditional struct {
	// +optional
	ExtProc `json:",inline"`
	// Conditional policy execution. Set this or the top-level extProc fields.
	// The first matching policy will be executed.
	// A single policy may be provided without a condition set; if so, it must be the last policy and will be the fallback
	// in case no conditions are met.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="conditional entries without condition must be last",rule="self.filter(e, !has(e.condition)).size() <= 1 && (!self.exists(e, !has(e.condition)) || !has(self[size(self) - 1].condition))"
	Conditional []ExtProcConditional `json:"conditional,omitempty"`
}

func (e *ExtProcOrConditional) ConditionalPolicy() (*ExtProc, iter.Seq[ConditionalPolicyEntry[ExtProc]]) {
	seq := mapseq(e.Conditional, func(e ExtProcConditional) ConditionalPolicyEntry[ExtProc] {
		return ConditionalPolicyEntry[ExtProc]{
			Condition: e.Condition,
			Policy:    e.Policy,
		}
	})
	if len(e.Conditional) > 0 {
		return nil, seq
	}
	return &e.ExtProc, seq
}

// +k8s:deepcopy-gen=false
// nolint: kubeapilinter
type ConditionalPolicyEntry[T any] struct {
	Condition CELExpression
	Policy    T
}

// +k8s:deepcopy-gen=false
// nolint: kubeapilinter
type ConditionalPolicy[T any] interface {
	ConditionalPolicy() (*T, iter.Seq[ConditionalPolicyEntry[T]])
}

type ExtAuthConditional struct {
	// CEL expression that must evaluate to true for this policy to execute.
	// +optional
	Condition CELExpression `json:"condition,omitempty"`
	// Policy to apply when the condition matches.
	// +required
	// +kubebuilder:validation:XValidation:rule="[has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url is required"
	// +kubebuilder:validation:XValidation:rule="[has(self.grpc),has(self.http)].filter(x,x==true).size() == 1",message="exactly one of the fields in [grpc http] must be set"
	Policy ExtAuth `json:"policy"`
}

// +kubebuilder:validation:ConditionalPolicy
// +kubebuilder:validation:XValidation:rule="has(self.conditional) ? (!has(self.backendRef) && !has(self.url)) : [has(self.backendRef),has(self.url)].filter(x,x==true).size() == 1",message="exactly one of backendRef or url must be set unless conditional is set"
// +kubebuilder:validation:XValidation:rule="has(self.conditional) || [has(self.grpc),has(self.http)].filter(x,x==true).size() == 1",message="exactly one of the fields in [grpc http] must be set"
type ExtAuthOrConditional struct {
	// +optional
	ExtAuth `json:",inline"`
	// Conditional policy execution. Set this or the top-level extAuth fields.
	// The first matching policy will be executed.
	// A single policy may be provided without a condition set; if so, it must be the last policy and will be the fallback
	// in case no conditions are met.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="conditional entries without condition must be last",rule="self.filter(e, !has(e.condition)).size() <= 1 && (!self.exists(e, !has(e.condition)) || !has(self[size(self) - 1].condition))"
	Conditional []ExtAuthConditional `json:"conditional,omitempty"`
}

func (e *ExtAuthOrConditional) ConditionalPolicy() (*ExtAuth, iter.Seq[ConditionalPolicyEntry[ExtAuth]]) {
	seq := mapseq(e.Conditional, func(e ExtAuthConditional) ConditionalPolicyEntry[ExtAuth] {
		return ConditionalPolicyEntry[ExtAuth]{
			Condition: e.Condition,
			Policy:    e.Policy,
		}
	})
	if len(e.Conditional) > 0 {
		return nil, seq
	}
	return &e.ExtAuth, seq
}

// mapseq runs f() over all elements in s and returns the result
func mapseq[E any, O any](s []E, f func(E) O) iter.Seq[O] {
	return func(yield func(O) bool) {
		for _, e := range s {
			yield(f(e))
		}
	}
}

// +kubebuilder:validation:XValidation:rule="!(has(self.forwardBody) && has(self.http) && has(self.http.body))",message="forwardBody cannot be used with http.body"
// +kubebuilder:validation:XValidation:rule="!has(self.url) || !self.url.matches('^https?://[^/?#]+/') || has(self.http)",message="url path is only valid with http"
// +kubebuilder:validation:XValidation:rule="!has(self.url) || !self.url.matches('^https?://[^/?#]+/') || !has(self.http) || !has(self.http.path)",message="http.path may not be set when url includes a path"
type ExtAuth struct {
	// External Authorization server to reach.
	//
	// Supported types: `Service` and `Backend`.
	// An HTTP `url` may include the authorization path. A gRPC `url` must be
	// origin-only.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Behavior when the external authorization service is
	// unavailable or returns an error. "FailOpen" allows the request to continue.
	// "FailClosed" (default) denies the request.
	// +optional
	FailureMode FailureMode `json:"failureMode,omitempty"`

	// Uses the gRPC External Authorization
	// [protocol](https://www.envoyproxy.io/docs/envoy/latest/api-v3/service/auth/v3/external_auth.proto) should be used.
	// +optional
	GRPC *AgentExtAuthGRPC `json:"grpc,omitempty"`

	// Uses HTTP to connect to
	// the authorization server. The authorization server must return a `200`
	// status code, otherwise the request is considered an authorization
	// failure.
	// +optional
	HTTP *AgentExtAuthHTTP `json:"http,omitempty"`

	// Whether to include the HTTP body in the authorization request.
	// If enabled, the request body will be buffered.
	// +optional
	ForwardBody *ExtAuthBody `json:"forwardBody,omitempty"`

	// Caches authorization results. Include every request property used in the authorization
	// decision in `key` to prevent one request from reusing another's result. On key evaluation
	// errors or unsupported values, the gateway calls the authorization service and bypasses the cache.
	//
	// +optional
	Cache *ExtAuthCache `json:"cache,omitempty"`
}

type ExtAuthCache struct {
	// Ordered list of CEL expressions evaluated against the request
	// to construct the cache key.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +required
	Key []CELExpression `json:"key"`

	// Duration string, such as `5m`, or a CEL expression that
	// returns the duration that cached authorization results may be reused, or a
	// timestamp when the cached authorization result expires. The expression is
	// evaluated after the authorization response has been applied to the request.
	//
	// +required
	TTL CELExpression `json:"ttl"`

	// Maximum number of authorization results to keep in
	// the cache. If unset, this defaults to 10000.
	//
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxEntries *uint32 `json:"maxEntries,omitempty"`
}

type AgentExtAuthHTTP struct {
	// Path to send to the authorization server. If
	// unset, this defaults to the original request path.
	// This is a CEL expression, which allows customizing the path based on the
	// incoming request. For example, to add a prefix, use
	// `"/prefix/" + request.path`.
	// +optional
	Path *CELExpression `json:"path,omitempty"`

	// Optional expression that determines a path to
	// redirect to on authorization failure. This is useful to redirect to a
	// sign-in page.
	// +optional
	Redirect *CELExpression `json:"redirect,omitempty"`

	// Body is a CEL expression that produces the HTTP authorization request body.
	// Strings and bytes are used directly; other values are JSON-encoded.
	// +optional
	Body *CELExpression `json:"body,omitempty"`

	// Additional headers from the client request that
	// will be sent to the authorization server.
	//
	// If unset, the following headers are sent by default: `Authorization`.
	//
	// +optional
	// +kubebuilder:validation:MaxItems=64
	AllowedRequestHeaders []ShortString `json:"allowedRequestHeaders,omitempty"`

	// Additional headers to add to the
	// request to the authorization server. While `allowedRequestHeaders` just
	// passes the original headers through, `addRequestHeaders` allows defining
	// custom headers based on CEL expressions.
	//
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	AddRequestHeaders map[string]CELExpression `json:"addRequestHeaders,omitempty"`

	// Headers from the authorization response that
	// will be copied into the request to the backend.
	//
	// +optional
	// +kubebuilder:validation:MaxItems=64
	AllowedResponseHeaders []ShortString `json:"allowedResponseHeaders,omitempty"`

	// Metadata fields to construct
	// from the authorization response. These will be included under the
	// `extauthz` variable in future CEL expressions. Setting this is useful
	// for things like logging usernames, without needing to include them as
	// headers to the backend, as `allowedResponseHeaders` would.
	//
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	ResponseMetadata map[string]CELExpression `json:"responseMetadata,omitempty"`
}

type AgentExtAuthGRPC struct {
	// Additional arbitrary key-value pairs to
	// send to the authorization server in the `context_extensions` field.
	//
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	ContextExtensions map[string]string `json:"contextExtensions,omitempty"`
	// Metadata to send to the authorization
	// server. This maps to the `metadata_context.filter_metadata` field of the
	// request, and allows dynamic CEL expressions. If unset, by default the
	// `envoy.filters.http.jwt_authn` key is set if the JWT policy is used as
	// well, for compatibility.
	//
	// +optional
	// +kubebuilder:validation:MaxProperties=64
	RequestMetadata map[string]CELExpression `json:"requestMetadata,omitempty"`
}

type ExtAuthBody struct {
	// Largest body, in bytes, that will be buffered
	// and sent to the authorization server. If the body size is larger than
	// `maxSize`, then the request will be rejected with a response.
	//
	// +required
	MaxSize ByteSize `json:"maxSize"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type RateLimits struct {
	// Local rate limiting policy.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Local []LocalRateLimit `json:"local,omitempty"`

	// Global rate limiting policy using an external service.
	// +optional
	Global *GlobalRateLimit `json:"global,omitempty"`

	// Limits on in-flight requests, counted per key on each proxy instance.
	// Every rule must admit the request.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Concurrency []ConcurrencyLimit `json:"concurrency,omitempty"`
}

type RateLimitsConditional struct {
	// CEL expression that must evaluate to true for this policy to execute.
	// +optional
	Condition CELExpression `json:"condition,omitempty"`
	// Policy to apply when the condition matches.
	// +required
	Policy RateLimits `json:"policy"`
}

// +kubebuilder:validation:ConditionalPolicy
// +kubebuilder:validation:AtLeastOneFieldSet
type RateLimitsOrConditional struct {
	// Local rate limiting policy.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Local []LocalRateLimit `json:"local,omitempty"`

	// Global rate limiting policy using an external service.
	// +optional
	Global *GlobalRateLimit `json:"global,omitempty"`

	// Limits on in-flight requests, counted per key on each proxy instance.
	// Every rule must admit the request.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Concurrency []ConcurrencyLimit `json:"concurrency,omitempty"`

	// Conditional policy execution. Set this or the top-level rateLimit fields.
	// The first matching policy will be executed.
	// A single policy may be provided without a condition set; if so, it must be the last policy and will be the fallback
	// in case no conditions are met.
	// +optional
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +kubebuilder:validation:XValidation:message="conditional entries without condition must be last",rule="self.filter(e, !has(e.condition)).size() <= 1 && (!self.exists(e, !has(e.condition)) || !has(self[size(self) - 1].condition))"
	Conditional []RateLimitsConditional `json:"conditional,omitempty"`
}

func (r *RateLimitsOrConditional) ConditionalPolicy() (*RateLimits, iter.Seq[ConditionalPolicyEntry[RateLimits]]) {
	seq := mapseq(r.Conditional, func(r RateLimitsConditional) ConditionalPolicyEntry[RateLimits] {
		return ConditionalPolicyEntry[RateLimits]{
			Condition: r.Condition,
			Policy:    r.Policy,
		}
	})
	if len(r.Conditional) > 0 {
		return nil, seq
	}
	return &RateLimits{Local: r.Local, Global: r.Global, Concurrency: r.Concurrency}, seq
}

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="!has(self.url) || self.url.matches('^https?://[^/?#]+$')",message="url must not include a path"
type GlobalRateLimit struct {
	// Rate limit server to reach.
	// Supported types: `Service` and `Backend`.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// Behavior when the remote rate limit service is
	// unavailable or returns an error. `FailOpen` allows the request to continue.
	// `FailClosed` (default) denies the request.
	// +optional
	FailureMode FailureMode `json:"failureMode,omitempty"`

	// Domain under which this limit should apply.
	// This is an arbitrary string that enables a rate limit server to distinguish between different applications.
	// +required
	Domain ShortString `json:"domain"`

	// Dimensions for rate limiting. These values are
	// passed to the rate limit service which applies configured limits based
	// on them. Each descriptor represents a single rate limit rule with one or
	// more entries.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +required
	Descriptors []RateLimitDescriptor `json:"descriptors"`
}

// +k8s:enum
type RateLimitUnit string

const (
	RateLimitUnitTokens   RateLimitUnit = "Tokens"
	RateLimitUnitRequests RateLimitUnit = "Requests"
)

type RateLimitDescriptor struct {
	// Individual components that make up this descriptor.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +required
	Entries []RateLimitDescriptorEntry `json:"entries"`
	// Cost unit. If unspecified,
	// `Requests` is used.
	// +optional
	Unit *RateLimitUnit `json:"unit,omitempty"`
	// CEL expression for the request's cost. Defaults to 1 for `Requests` and the total token count
	// for `Tokens`. `Tokens` costs are evaluated after the request completes; `response` is
	// unavailable for streaming requests.
	// +optional
	Cost *CELExpression `json:"cost,omitempty"`
	// Common Expression Language (`CEL`) expression that returns a dynamic
	// limit override for this descriptor. The expression must evaluate to an
	// object containing `unit` and `requestsPerUnit`, for example
	// `{"unit":"minute","requestsPerUnit":5}`.
	//
	// See https://agentgateway.dev/docs/standalone/latest/reference/cel/ for more info.
	// +optional
	LimitOverride *CELExpression `json:"limitOverride,omitempty"`
}

// Entry in a rate limit descriptor.
type RateLimitDescriptorEntry struct {
	// Name of the descriptor.
	// +required
	Name TinyString `json:"name"`
	// Common Expression Language (`CEL`) expression that
	// defines the value for the descriptor.
	//
	// For example, to rate limit based on the Client IP: `source.address`.
	//
	// See https://agentgateway.dev/docs/standalone/latest/reference/cel/ for more info.
	// +required
	Expression CELExpression `json:"expression"`
}

// +k8s:enum
type LocalRateLimitUnit string

const (
	LocalRateLimitUnitSeconds LocalRateLimitUnit = "Seconds"
	LocalRateLimitUnitMinutes LocalRateLimitUnit = "Minutes"
	LocalRateLimitUnitHours   LocalRateLimitUnit = "Hours"
)

// Limits how many requests may be in flight at once for a key. A slot is taken when a request is
// admitted and released when its response has been fully sent. Counts are kept on each proxy
// instance, without coordination between instances.
type ConcurrencyLimit struct {
	// Maximum number of in-flight requests allowed per key. Requests over the limit fail with a
	// `429` error.
	// +kubebuilder:validation:Minimum=1
	// +required
	Limit int32 `json:"limit"`

	// CEL expression selecting the counter, for example `jwt.sub` or
	// `jwt.sub + "/" + llm.requestModel`. Each distinct value gets its own counter. Requests
	// without a key, or whose key is empty or cannot be evaluated, share one counter.
	// +optional
	Key *CELExpression `json:"key,omitempty"`
}

// Local rate limiting policy. Local rate limits are handled on a per-proxy basis, without coordination
// between instances of the proxy.
// +kubebuilder:validation:ExactlyOneOf=requests;tokens
type LocalRateLimit struct {
	// Number of HTTP requests per unit of time that
	// are allowed. Requests exceeding this limit will fail with a `429`
	// error.
	// +kubebuilder:validation:Minimum=1
	// +optional
	Requests *int32 `json:"requests,omitempty"`

	// Number of LLM tokens per unit of time that are
	// allowed. Requests exceeding this limit will fail with a `429` error.
	//
	// Both input and output tokens are counted. However, token counts are not known until the request completes. As a
	// result, token-based rate limits will apply to future requests only.
	//
	// +kubebuilder:validation:Minimum=1
	// +optional
	Tokens *int32 `json:"tokens,omitempty"`

	// Unit of time for the limit.
	//
	// +required
	Unit LocalRateLimitUnit `json:"unit"`

	// Allowance of requests above the request-per-unit
	// that should be allowed within a short period of time.
	// +kubebuilder:validation:Minimum=0
	// +optional
	Burst *int32 `json:"burst,omitempty"`

	// CEL expression selecting the bucket the request counts against, for example `jwt.sub` for a
	// per-user limit or `jwt.team` for a per-team limit. Each distinct value gets its own bucket with
	// the limit above. Requests without a value, or whose expression cannot be evaluated, share one
	// bucket. When unset, all requests share one bucket. Each proxy instance keeps a bounded number
	// of buckets per rule and drops the least used ones.
	// +optional
	Key *CELExpression `json:"key,omitempty"`
}

type CORS struct {
	// +kubebuilder:pruning:PreserveUnknownFields
	*gwv1.HTTPCORSFilter `json:",inline"`
}

type CSRF struct {
	// Additional source origins that will be
	// allowed in addition to the destination origin. The `Origin` consists of
	// a scheme and a host, with an optional port, and takes the form
	// `<scheme>://<host>(:<port>)`.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	AdditionalOrigins []ShortString `json:"additionalOrigins,omitempty"`
}

type HostnameRewrite struct {
	// Hostname rewrite mode.
	//
	// The following may be specified:
	// * `Auto`: automatically set the `Host` header based on the destination.
	// * `None`: do not rewrite the `Host` header. The original `Host` header
	//   will be passed through.
	//
	// This setting defaults to `Auto` when connecting to hostname-based
	// `Backend` types, and `None` otherwise, for `Service` or IP-based
	// backends.
	// +required
	Mode HostnameRewriteMode `json:"mode"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type Timeouts struct {
	// Maximum time allowed from the start of downstream request processing until response headers
	// are received. The response body is not included; use `responseIdle` to bound gaps between body frames.
	//
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1ms')",message="request must be at least 1ms"
	// +optional
	Request *Duration `json:"request,omitempty"`

	// Maximum wait for the next frame of the upstream response body. Complements `request`, which
	// stops at response headers. Does not apply to protocol upgrades such as WebSocket or CONNECT.
	//
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1ms')",message="responseIdle must be at least 1ms"
	// +optional
	ResponseIdle *Duration `json:"responseIdle,omitempty"`
}

// Artificial latency injection for fault-injection testing.
type Delay struct {
	// Latency to inject before forwarding the request to the backend. Either a duration string such
	// as `2s`, or a CEL expression evaluated against the request that returns a duration (e.g.
	// `duration("500ms")`) or a number interpreted as milliseconds (e.g. `random() < 0.1 ? 500 : 0`
	// for probabilistic delay, or `int(random() * 500)` for jitter). A non-positive result injects
	// no delay.
	//
	// The injected delay counts against the request timeout.
	// +required
	Duration CELExpression `json:"duration"`
}

// Retry policy.
type Retry struct {
	*gwv1.HTTPRouteRetry `json:",inline"`

	// CEL expression evaluated before the first attempt; `false` disables retries, for example
	// `request.method == "GET"`. Use it to skip buffering the request body for non-retriable
	// requests.
	// +optional
	Precondition *CELExpression `json:"precondition,omitempty"`

	// `condition` is a CEL expression evaluated against each response to decide
	// whether to retry. A response is retried when its status code is in `codes` or
	// this expression evaluates to `true`.
	// +optional
	Condition *CELExpression `json:"condition,omitempty"`
}

// +k8s:enum
type AccessLogPreset string

const (
	// AccessLogPresetOtel uses the OTel-aligned built-in HTTP field set for
	// stdout access logs.
	AccessLogPresetOtel AccessLogPreset = "Otel"
)

// Per-request access log settings.
type AccessLog struct {
	// Preset selects the built-in field set for standard output access logs.
	// When unset, legacy human-oriented fields are used.
	// `Otel` selects the OTel-aligned built-in HTTP field set.
	// +optional
	Preset *AccessLogPreset `json:"preset,omitempty"`

	// CEL expression used to filter logs. A log
	// will only be emitted if the expression evaluates to `true`.
	// +optional
	Filter *CELExpression `json:"filter,omitempty"`
	// Customizations to the key-value pairs that are
	// logged.
	// +optional
	Attributes *LogTracingAttributes `json:"attributes,omitempty"`

	// OTLP access log export to an
	// OpenTelemetry-compatible backend.
	// +optional
	Otlp *OtlpAccessLog `json:"otlp,omitempty"`
}

// Ships access logs to an
// OpenTelemetry-compatible backend via OTLP.
// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="!has(self.path) || (has(self.protocol) && self.protocol == 'HTTP')",message="path is only valid with protocol HTTP"
// +kubebuilder:validation:XValidation:rule="!has(self.path) || self.path.startsWith('/')",message="path must start with /"
// +kubebuilder:validation:XValidation:rule="!has(self.url) || !self.url.matches('^https?://[^/?#]+/') || (has(self.protocol) && self.protocol == 'HTTP')",message="url path is only valid with protocol HTTP"
// +kubebuilder:validation:XValidation:rule="!has(self.retry) || (!has(self.retry.precondition) && !has(self.retry.condition))",message="retry.precondition and retry.condition are not supported for OTLP export"
type OtlpAccessLog struct {
	// OTLP server to send access logs to.
	// Supported types: `Service` and `AgentgatewayBackend`.
	// +optional
	PolicyBackendEndpoint `json:",inline"`

	// CEL expression used to filter OTLP logs. A log
	// will only be exported if the expression evaluates to `true`.
	// If unset, the parent access log filter is used.
	// +optional
	Filter *CELExpression `json:"filter,omitempty"`

	// Customizations to the key-value pairs exported over OTLP.
	// If unset, the parent access log attributes are used.
	// +optional
	Attributes *LogTracingAttributes `json:"attributes,omitempty"`

	// OTLP protocol variant to use. Defaults to `GRPC`.
	// +optional
	Protocol OTLPProtocol `json:"protocol,omitempty"`

	// OTLP/HTTP path to use. This is only applicable
	// when `protocol` is `HTTP`. If unset, this defaults to `/v1/logs`.
	// +optional
	Path *LongString `json:"path,omitempty"`

	// Retries failed exports. Connection errors, timeouts and retryable OTLP responses are
	// retried. `codes` replaces the default retryable HTTP status codes (408, 429, 502, 503,
	// 504). Each attempt gets the full request timeout. When unset, exports are retried 3 times.
	// +optional
	Retry *Retry `json:"retry,omitempty"`

	// Batching and queueing of exports.
	// +optional
	Export *OtlpExport `json:"export,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type LogTracingAttributes struct {
	// Default fields to remove. For example,
	// `http.method`.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=32
	// +optional
	Remove []TinyString `json:"remove,omitempty"`
	// Additional key-value pairs to add to each entry.
	// The value is a CEL expression. If the CEL expression fails to evaluate,
	// the pair will be excluded.
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:maxItems=64
	// +optional
	Add []AttributeAdd `json:"add,omitempty"`
}

type AttributeAdd struct {
	// +required
	Name ShortString `json:"name"`
	// +required
	Expression CELExpression `json:"expression"`
}

// Custom labels to add to Prometheus metrics.
type MetricLabels struct {
	// Customizations to the labels that are
	// added to Prometheus metrics.
	// +required
	Attributes MetricAttributes `json:"attributes"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type MetricAttributes struct {
	// Additional key-value pairs to add as custom labels
	// to all Prometheus metrics. The value is a CEL expression evaluated
	// per-request. If the CEL expression fails to evaluate, the label value
	// is set to "unknown".
	//
	// WARNING: High-cardinality labels (e.g., per-user IDs) can significantly
	// increase Prometheus storage and memory usage. Prefer low-cardinality
	// dimensions like team or environment.
	//
	// +listType=map
	// +listMapKey=name
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=16
	// +optional
	Add []AttributeAdd `json:"add,omitempty"`
}

// +k8s:enum
type OTLPProtocol string

const (
	OTLPProtocolHttp OTLPProtocol = "HTTP"
	OTLPProtocolGrpc OTLPProtocol = "GRPC"
)

// +kubebuilder:validation:ExactlyOneOf=backendRef;url
// +kubebuilder:validation:XValidation:rule="!has(self.path) || (has(self.protocol) && self.protocol == 'HTTP')",message="path is only valid with protocol HTTP"
// +kubebuilder:validation:XValidation:rule="!has(self.path) || self.path.startsWith('/')",message="path must start with /"
// +kubebuilder:validation:XValidation:rule="!has(self.url) || !self.url.matches('^https?://[^/?#]+/') || (has(self.protocol) && self.protocol == 'HTTP')",message="url path is only valid with protocol HTTP"
// +kubebuilder:validation:XValidation:rule="!has(self.retry) || (!has(self.retry.precondition) && !has(self.retry.condition))",message="retry.precondition and retry.condition are not supported for OTLP export"
type Tracing struct {
	// OTLP server to reach.
	// Supported types: `Service` and `AgentgatewayBackend`.
	// +optional
	PolicyBackendEndpoint `json:",inline"`
	// OTLP protocol variant to use. Defaults to `GRPC`.
	// +optional
	Protocol OTLPProtocol `json:"protocol,omitempty"`

	// OTLP path to use. This is only applicable when
	// `protocol` is `HTTP`. If unset, this defaults to `/v1/traces`.
	// +optional
	Path *LongString `json:"path,omitempty"`

	// Customizations to the key-value pairs that are
	// included in the trace.
	// +optional
	Attributes *LogTracingAttributes `json:"attributes,omitempty"`

	// Entity producing telemetry and resources
	// resources to be included in the trace.
	// +optional
	Resources []ResourceAdd `json:"resources,omitempty"`

	// Expression that determines the amount of random
	// sampling. Random sampling will initiate a new trace span if the incoming
	// request does not have a trace initiated already. This should evaluate to
	// a float between `0.0` and `1.0`, or a boolean (`true` or `false`). If
	// unspecified, random sampling is disabled.
	// +optional
	RandomSampling *CELExpression `json:"randomSampling,omitempty"`
	// Expression that determines the amount of client
	// sampling. Client sampling determines whether to initiate a new trace
	// span if the incoming request does have a trace already. This only
	// applies when that trace is sampled (`-01`); use `parentNotSampled` for
	// requests whose trace is not. This should
	// evaluate to a float between `0.0` and `1.0`, or a boolean (`true` or
	// `false`). If unspecified, client sampling is `100%` enabled.
	// +optional
	ClientSampling *CELExpression `json:"clientSampling,omitempty"`
	// Expression that determines whether to trace a request that arrives with
	// a `traceparent` whose sampled flag is unset (`-00`), meaning the client
	// asked for it not to be traced. When this is `true` the request is traced
	// anyway, and `-01` is sent upstream so downstream services trace it too.
	// This should evaluate to a float between `0.0` and `1.0`, or a boolean
	// (`true` or `false`). If unspecified, the client's choice is honored and
	// the request is not traced.
	//
	// Only one of `randomSampling`, `clientSampling` and `parentNotSampled`
	// applies to any given request; the incoming `traceparent` decides which.
	// +optional
	ParentNotSampled *CELExpression `json:"parentNotSampled,omitempty"`

	// Expression that determines whether a sampled span is exported.
	// This uses keep semantics: spans are exported only when the expression
	// evaluates to `true`. If unspecified, all sampled spans are exported.
	// +optional
	Filter *CELExpression `json:"filter,omitempty"`

	// Retries failed exports. Connection errors, timeouts and retryable OTLP responses are
	// retried. `codes` replaces the default retryable HTTP status codes (408, 429, 502, 503,
	// 504). Each attempt gets the full request timeout. When unset, exports are retried 3 times.
	// +optional
	Retry *Retry `json:"retry,omitempty"`

	// Batching and queueing of exports.
	// +optional
	Export *OtlpExport `json:"export,omitempty"`
}

// Batching and queueing of OTLP exports.
// +kubebuilder:validation:AtLeastOneFieldSet
type OtlpExport struct {
	// Limits that close a batch. A batch is sent when any limit is reached.
	// +optional
	Batch *OtlpExportBatch `json:"batch,omitempty"`

	// Limits on records buffered while waiting to be exported. Records over
	// these limits are dropped and counted in metrics.
	// +optional
	Queue *OtlpExportQueue `json:"queue,omitempty"`

	// Maximum number of export requests in flight. Defaults to 1.
	// +kubebuilder:validation:Minimum=1
	// +kubebuilder:validation:Maximum=64
	// +optional
	Concurrency *int32 `json:"concurrency,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type OtlpExportBatch struct {
	// Maximum records in a batch. Defaults to 512.
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxRecords *int32 `json:"maxRecords,omitempty"`

	// Maximum encoded size of a batch. Defaults to 4Mi. A single record larger
	// than this is sent alone.
	// +optional
	MaxBytes *ByteSize `json:"maxBytes,omitempty"`

	// Maximum time a record waits before its batch is sent. Defaults to 1s for
	// access logs and 5s for traces.
	// +kubebuilder:validation:XValidation:rule="duration(self) >= duration('1ms')",message="interval must be at least 1ms"
	// +optional
	Interval *Duration `json:"interval,omitempty"`
}

// +kubebuilder:validation:AtLeastOneFieldSet
type OtlpExportQueue struct {
	// Maximum records in the queue. Defaults to 65536.
	// +kubebuilder:validation:Minimum=1
	// +optional
	MaxRecords *int32 `json:"maxRecords,omitempty"`

	// Maximum encoded size of the queue. Defaults to 64Mi.
	// +optional
	MaxBytes *ByteSize `json:"maxBytes,omitempty"`
}

type ResourceAdd struct {
	// +required
	Name ShortString `json:"name"`
	// +required
	Expression CELExpression `json:"expression"`
}
