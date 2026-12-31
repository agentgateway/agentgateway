package translator

import (
	"strings"
	"testing"

	"github.com/stretchr/testify/require"
	"istio.io/istio/pkg/kube/krt"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestModelServingRuleGuards(t *testing.T) {
	valid := func() gwv1.HTTPRouteRule {
		name := gwv1.SectionName("models")
		pathType := gwv1.PathMatchPathPrefix
		path := "/tenant1"
		group := gwv1.Group(wellknown.AgentgatewayModelGVK.Group)
		kind := gwv1.Kind(wellknown.AgentgatewayModelGVK.Kind)
		return gwv1.HTTPRouteRule{
			Name:    &name,
			Matches: []gwv1.HTTPRouteMatch{{Path: &gwv1.HTTPPathMatch{Type: &pathType, Value: &path}}},
			BackendRefs: []gwv1.HTTPBackendRef{{
				Group: &group, Kind: &kind, Name: "*"}},
		}
	}
	tests := []struct {
		name    string
		mutate  func(*gwv1.HTTPRouteRule)
		wantErr string
		absent  bool
		wantKey string
	}{
		{name: "valid"},
		{name: "unnamed rule", mutate: func(r *gwv1.HTTPRouteRule) { r.Name = nil }, wantKey: "/llm:router:httproute:default:tenant1:index:0"},
		{name: "ordinary route", mutate: func(r *gwv1.HTTPRouteRule) { r.BackendRefs = nil }, absent: true},
		{name: "multiple matches", mutate: func(r *gwv1.HTTPRouteRule) { r.Matches = append(r.Matches, r.Matches[0]) }},
		{name: "exact path", mutate: func(r *gwv1.HTTPRouteRule) { pathType := gwv1.PathMatchExact; r.Matches[0].Path.Type = &pathType }, wantErr: "must use PathPrefix"},
		{name: "mixed backend", mutate: func(r *gwv1.HTTPRouteRule) { r.BackendRefs = append(r.BackendRefs, gwv1.HTTPBackendRef{}) }, wantErr: "exactly one model backendRef"},
		{name: "named model", mutate: func(r *gwv1.HTTPRouteRule) { r.BackendRefs[0].Name = "gpt-5-mini" }, wantErr: `name must be "*"`},
		{name: "cross namespace", mutate: func(r *gwv1.HTTPRouteRule) {
			namespace := gwv1.Namespace("other")
			r.BackendRefs[0].Namespace = &namespace
		}, wantErr: "must use the route namespace"},
		{name: "port", mutate: func(r *gwv1.HTTPRouteRule) { port := gwv1.PortNumber(8080); r.BackendRefs[0].Port = &port }, wantErr: "must not specify port"},
		{name: "weight", mutate: func(r *gwv1.HTTPRouteRule) { weight := int32(2); r.BackendRefs[0].Weight = &weight }, wantErr: "weight must be 1"},
		{name: "backend filter", mutate: func(r *gwv1.HTTPRouteRule) {
			r.BackendRefs[0].Filters = []gwv1.HTTPRouteFilter{{Type: gwv1.HTTPRouteFilterRequestHeaderModifier}}
		}, wantErr: "must not have filters"},
		{name: "filter", mutate: func(r *gwv1.HTTPRouteRule) {
			r.Filters = []gwv1.HTTPRouteFilter{{Type: gwv1.HTTPRouteFilterRequestHeaderModifier}}
		}},
		{name: "URL rewrite", mutate: func(r *gwv1.HTTPRouteRule) {
			r.Filters = []gwv1.HTTPRouteFilter{{Type: gwv1.HTTPRouteFilterURLRewrite}}
		}, wantErr: "does not support URLRewrite or RequestRedirect"},
		{name: "request redirect", mutate: func(r *gwv1.HTTPRouteRule) {
			r.Filters = []gwv1.HTTPRouteFilter{{Type: gwv1.HTTPRouteFilterRequestRedirect}}
		}, wantErr: "does not support URLRewrite or RequestRedirect"},
		{name: "timeouts", mutate: func(r *gwv1.HTTPRouteRule) { r.Timeouts = &gwv1.HTTPRouteTimeouts{} }},
		{name: "retry", mutate: func(r *gwv1.HTTPRouteRule) { r.Retry = &gwv1.HTTPRouteRetry{} }},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			rule := valid()
			if tt.mutate != nil {
				tt.mutate(&rule)
			}
			key, optedIn, err := modelServingRuleRouterKey("default", "tenant1", 0, rule, RouteContext{}.isModelKind)
			if tt.wantErr == "" && err != nil {
				t.Fatal(err)
			}
			if tt.wantErr != "" && (err == nil || !strings.Contains(err.Error(), tt.wantErr)) {
				t.Fatalf("error = %v, want %q", err, tt.wantErr)
			}
			if optedIn == tt.absent {
				t.Fatalf("optedIn = %t, want %t", optedIn, !tt.absent)
			}
			wantKey := tt.wantKey
			if wantKey == "" {
				wantKey = "/llm:router:httproute:default:tenant1:models"
			}
			if err == nil && !tt.absent && key != wantKey {
				t.Fatalf("key = %q, want %q", key, wantKey)
			}
		})
	}
}

func TestModelParentRuleIndex(t *testing.T) {
	models := gwv1.SectionName("models")
	other := gwv1.SectionName("other")
	rules := []gwv1.HTTPRouteRule{{Name: &models}, {Name: &other}}

	if got, err := modelParentRuleIndex(rules[:1], nil); err != nil || got != 0 {
		t.Fatalf("single rule index = %d, err = %v", got, err)
	}
	if _, err := modelParentRuleIndex(rules, nil); err == nil || !strings.Contains(err.Error(), "exactly one rule") {
		t.Fatalf("multiple rules error = %v", err)
	}
	if got, err := modelParentRuleIndex(rules, &other); err != nil || got != 1 {
		t.Fatalf("named rule index = %d, err = %v", got, err)
	}
}

func TestModelServingRuleMatchesRoot(t *testing.T) {
	prefix := gwv1.PathMatchPathPrefix
	exact := gwv1.PathMatchExact
	root := "/"
	tenant := "/tenant1"
	for _, tt := range []struct {
		name string
		rule gwv1.HTTPRouteRule
		want bool
	}{
		{name: "default match", rule: gwv1.HTTPRouteRule{}, want: true},
		{name: "missing path", rule: gwv1.HTTPRouteRule{Matches: []gwv1.HTTPRouteMatch{{}}}, want: true},
		{name: "root prefix", rule: gwv1.HTTPRouteRule{Matches: []gwv1.HTTPRouteMatch{{Path: &gwv1.HTTPPathMatch{Type: &prefix, Value: &root}}}}, want: true},
		{name: "root exact", rule: gwv1.HTTPRouteRule{Matches: []gwv1.HTTPRouteMatch{{Path: &gwv1.HTTPPathMatch{Type: &exact, Value: &root}}}}},
		{name: "tenant prefix", rule: gwv1.HTTPRouteRule{Matches: []gwv1.HTTPRouteMatch{{Path: &gwv1.HTTPPathMatch{Type: &prefix, Value: &tenant}}}}},
	} {
		t.Run(tt.name, func(t *testing.T) {
			if got := modelServingRuleMatchesRoot(tt.rule); got != tt.want {
				t.Fatalf("got %t, want %t", got, tt.want)
			}
		})
	}
}

func TestModelReferenceIgnoresListenerHostname(t *testing.T) {
	parent := &ParentInfo{
		AllowedKinds: []gwv1.RouteGroupKind{toRouteKind(wellknown.AgentgatewayModelGVK)},
		Hostnames:    []string{"default/models.example.com"},
	}

	if err := ReferenceAllowed(
		RouteContext{},
		parent,
		wellknown.AgentgatewayModelGVK,
		ParentReference{},
		nil,
		"default",
	); err != nil {
		t.Fatalf("model attachment should not depend on listener hostname: %v", err)
	}
}

func TestGetAgentgatewayModelStatus(t *testing.T) {
	model := &agentgateway.AgentgatewayModel{
		Status: agentgateway.AgentgatewayModelStatus{
			Parents: []gwv1.RouteParentStatus{{
				ParentRef: gwv1.ParentReference{Name: "gateway"},
			}},
		},
	}

	got := GetStatus[*agentgateway.AgentgatewayModel, agentgateway.AgentgatewayModelStatus](model)
	if len(got.Parents) != 1 || got.Parents[0].ParentRef.Name != "gateway" {
		t.Fatalf("status = %#v, want live AgentgatewayModel status", got)
	}
}

func TestModelLLMProvider(t *testing.T) {
	t.Run("default provider", func(t *testing.T) {
		providerType := agentgateway.ModelProviderOpenAI
		provider, err := modelLLMProvider(&agentgateway.AgentgatewayModelSpec{Provider: &providerType})
		if err != nil {
			t.Fatal(err)
		}
		if provider.OpenAI == nil {
			t.Fatal("expected OpenAI provider")
		}
	})

	t.Run("provider configuration", func(t *testing.T) {
		providerType := agentgateway.ModelProviderBedrock
		provider, err := modelLLMProvider(&agentgateway.AgentgatewayModelSpec{
			Provider: &providerType,
			Bedrock:  &agentgateway.BedrockSettings{Region: "us-west-2"},
		})
		if err != nil {
			t.Fatal(err)
		}
		if provider.Bedrock == nil || provider.Bedrock.Region != "us-west-2" {
			t.Fatalf("unexpected Bedrock provider: %#v", provider.Bedrock)
		}
	})

	t.Run("provider configuration is required", func(t *testing.T) {
		providerType := agentgateway.ModelProviderBedrock
		_, err := modelLLMProvider(&agentgateway.AgentgatewayModelSpec{Provider: &providerType})
		if err == nil || err.Error() != "bedrock provider requires bedrock configuration" {
			t.Fatalf("error = %v, want missing Bedrock configuration error", err)
		}
	})
}

func TestModelProviderInlinePolicies(t *testing.T) {
	providerType := agentgateway.ModelProviderOpenAI
	apiKey := "test-api-key"
	model := &agentgateway.AgentgatewayModelSpec{
		Provider: &providerType,
		Policies: &agentgateway.ModelPolicies{
			Transformations: []agentgateway.FieldTransformation{{Field: "temperature", Expression: "0.5"}},
			Auth:            &agentgateway.ModelBackendAuth{InlineKey: &apiKey},
			ExtAuth: &agentgateway.ExtAuth{
				URL:  new(agentgateway.LongString("https://auth.example.com/check")),
				HTTP: &agentgateway.AgentExtAuthHTTP{},
			},
			Health: &agentgateway.Health{UnhealthyCondition: new(agentgateway.CELExpression("response.code >= 500"))},
			TLS:    &agentgateway.BackendTLS{InsecureSkipVerify: new(agentgateway.InsecureTLSModeAll)},
			Headers: &agentgateway.HeaderModifiers{
				Request:  &gwv1.HTTPHeaderFilter{Add: []gwv1.HTTPHeader{{Name: "x-model-request-policy", Value: "enabled"}}},
				Response: &gwv1.HTTPHeaderFilter{Add: []gwv1.HTTPHeader{{Name: "x-model-response-policy", Value: "enabled"}}},
			},
			PromptGuard: &agentgateway.AIPromptGuard{Request: []agentgateway.PromptguardRequest{{
				Regex: &agentgateway.Regex{Action: new(agentgateway.REJECT), Matches: []agentgateway.LongString{"blocked"}},
			}}},
		},
	}
	owner := &agentgateway.AgentgatewayModel{Namespace: "default", Spec: *model}

	provider, err := translateModelLLMProvider(RouteContext{}, owner, "openai", nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(provider.InlinePolicies) != 7 {
		t.Fatalf("inline policies = %d, want 7", len(provider.InlinePolicies))
	}
	if provider.InlinePolicies[0].GetBackendTls() == nil {
		t.Errorf("TLS policy = %#v, want backend TLS", provider.InlinePolicies[0])
	}
	if provider.InlinePolicies[1].GetHealth() == nil {
		t.Errorf("health policy = %#v, want health", provider.InlinePolicies[1])
	}
	if ai := provider.InlinePolicies[2].GetAi(); ai == nil || ai.GetPromptGuard() == nil {
		t.Errorf("AI policy = %#v, want prompt guard", provider.InlinePolicies[2])
	}
	if provider.InlinePolicies[3].GetAuth() == nil {
		t.Errorf("auth policy = %#v, want backend auth", provider.InlinePolicies[3])
	}
	if provider.InlinePolicies[4].GetExtAuthz() == nil {
		t.Errorf("extAuth policy = %#v, want backend extAuthz", provider.InlinePolicies[4])
	}
	routePolicy, err := translateModelRouteAIPolicy(RouteContext{}, owner)
	if err != nil {
		t.Fatal(err)
	}
	if got := routePolicy.GetTransformations()["temperature"]; got != "0.5" {
		t.Errorf("temperature transformation = %q, want %q", got, "0.5")
	}
	if provider.InlinePolicies[5].GetRequestHeaderModifier() == nil {
		t.Errorf("request header policy = %#v, want request header modifier", provider.InlinePolicies[5])
	}
	if provider.InlinePolicies[6].GetResponseHeaderModifier() == nil {
		t.Errorf("response header policy = %#v, want response header modifier", provider.InlinePolicies[6])
	}
}

func TestModelSourcePolicies(t *testing.T) {
	gvk := schema.GroupVersionKind{Group: "test.example", Version: "v1", Kind: "TestModel"}
	concrete := &agentgateway.AgentgatewayModel{Name: "primary", Namespace: "default"}
	concrete.SetGroupVersionKind(gvk)
	concrete.Spec.Provider = new(agentgateway.ModelProviderOpenAI)
	concrete.Spec.Policies = &agentgateway.ModelPolicies{
		TLS: &agentgateway.BackendTLS{InsecureSkipVerify: new(agentgateway.InsecureTLSModeAll)},
	}
	virtual := &agentgateway.AgentgatewayModel{Name: "virtual", Namespace: "default"}
	virtual.SetGroupVersionKind(gvk)
	target := agentgateway.FailoverModelTarget{}
	target.ModelRef.Name = "primary"
	virtual.Spec.VirtualModel = &agentgateway.VirtualModel{
		Failover: &agentgateway.FailoverModelRouting{Targets: []agentgateway.FailoverModelTarget{target}},
	}

	extra := &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_RequestHeaderModifier{RequestHeaderModifier: &api.HeaderModifier{}}}
	source := plugins.ModelSource{
		GVK:    gvk,
		Models: krt.NewStaticCollection(nil, []*agentgateway.AgentgatewayModel{concrete, virtual}),
		Policies: func(ctx plugins.PolicyCtx, model *agentgateway.AgentgatewayModel) ([]*api.BackendPolicySpec, error) {
			require.Equal(t, gvk, ctx.SourceGVK)
			require.Equal(t, concrete.Name, model.Name)
			return []*api.BackendPolicySpec{extra}, nil
		},
		BackendReferences: func(_ krt.HandlerContext, model *agentgateway.AgentgatewayModel, add func(gwv1.BackendObjectReference)) {
			require.Equal(t, concrete.Name, model.Name)
			add(gwv1.BackendObjectReference{Name: "guard"})
		},
	}
	parent := RouteParentReference{ParentGateway: types.NamespacedName{Namespace: "default", Name: "gw"}}
	ctx := RouteContextInputs{
		Collections: &plugins.AgwCollections{ModelSources: map[schema.GroupKind]plugins.ModelSource{gvk.GroupKind(): source}},
	}.WithCtx(krt.TestingDummyContext{})

	direct, err := modelConcreteBackend(ctx, concrete, parent, nil)
	require.NoError(t, err)
	failover, err := modelFailoverBackend(ctx, virtual, parent)
	require.NoError(t, err)
	for model, backend := range map[*agentgateway.AgentgatewayModel]*api.Backend{concrete: direct, virtual: failover} {
		policies := backend.GetAi().GetProviderGroups()[0].GetProviders()[0].GetInlinePolicies()
		require.Len(t, policies, 2)
		require.NotNil(t, policies[0].GetBackendTls())
		require.Same(t, extra, policies[1])

		route := utils.TypedNamespacedName{Kind: gvk.Kind, Namespace: model.Namespace, Name: model.Name}
		ctx.ParentRefs = krt.NewStaticCollection(nil, []RouteParentRefs{{Route: route, Refs: []RouteParentReference{parent}}})
		refs := extractModelAncestorBackends(ctx, model)
		require.Len(t, refs, 1)
		require.Equal(t, route, refs[0].Source)
		require.Equal(t, utils.TypedNamespacedName{Kind: "Service", Namespace: "default", Name: "guard"}, refs[0].Backend)
	}
}

func TestModelAuthorization(t *testing.T) {
	providerType := agentgateway.ModelProviderOpenAI
	model := &agentgateway.AgentgatewayModel{
		Spec: agentgateway.AgentgatewayModelSpec{
			Provider: &providerType,
			Policies: &agentgateway.ModelPolicies{
				Authorization: &agentgateway.Authorization{
					Policy: agentgateway.AuthorizationPolicy{MatchExpressions: []agentgateway.CELExpression{"request.headers['x-model-access'] == 'allowed'"}},
				},
			},
		},
	}
	parent := RouteParentReference{ListenerKey: "default/gateway.llm"}
	resources, err := convertAgentgatewayModel(RouteContext{}, model, parent)
	if err != nil {
		t.Fatal(err)
	}
	if len(resources) != 2 {
		t.Fatalf("resources = %d, want 2", len(resources))
	}
	route := resources[1].GetModelRoute()
	if route == nil || route.GetAuthorization() == nil {
		t.Fatalf("model route authorization = %#v, want RBAC policy", route)
	}
	if got := route.GetAuthorization().GetAllow(); len(got) != 1 || got[0] != "request.headers['x-model-access'] == 'allowed'" {
		t.Errorf("authorization allow = %#v, want model access rule", got)
	}
}

func TestValidateModelBaseURL(t *testing.T) {
	tests := []struct {
		name     string
		provider agentgateway.ModelProvider
		baseURL  *agentgateway.LongString
		wantErr  string
	}{
		{name: "public address", provider: agentgateway.ModelProviderOpenAI, baseURL: new(agentgateway.LongString("https://api.example.com/v1"))},
		{name: "ollama requires base URL", provider: agentgateway.ModelProviderOllama, wantErr: "ollama requires baseURL"},
		{name: "workersai requires base URL", provider: agentgateway.ModelProviderWorkersAI, wantErr: "workersai requires baseURL"},
		{name: "workersai account URL", provider: agentgateway.ModelProviderWorkersAI, baseURL: new(agentgateway.LongString("https://api.cloudflare.com/client/v4/accounts/acct/ai/v1"))},
		{name: "localhost", provider: agentgateway.ModelProviderOllama, baseURL: new(agentgateway.LongString("http://localhost:11434/v1")), wantErr: "cannot target localhost, loopback, link-local, or unspecified"},
		{name: "loopback IPv4", provider: agentgateway.ModelProviderOpenAI, baseURL: new(agentgateway.LongString("https://127.0.0.1/v1")), wantErr: "cannot target localhost, loopback, link-local, or unspecified"},
		{name: "loopback IPv6", provider: agentgateway.ModelProviderOpenAI, baseURL: new(agentgateway.LongString("https://[::1]/v1")), wantErr: "cannot target localhost, loopback, link-local, or unspecified"},
		{name: "link local", provider: agentgateway.ModelProviderOpenAI, baseURL: new(agentgateway.LongString("http://169.254.169.254/latest/meta-data")), wantErr: "cannot target localhost, loopback, link-local, or unspecified"},
		{name: "unspecified", provider: agentgateway.ModelProviderOpenAI, baseURL: new(agentgateway.LongString("http://0.0.0.0")), wantErr: "cannot target localhost, loopback, link-local, or unspecified"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			model := &agentgateway.AgentgatewayModelSpec{Provider: &tt.provider}
			model.BaseURL = tt.baseURL
			err := validateModelBaseURL(model)
			if tt.wantErr == "" {
				if err != nil {
					t.Fatal(err)
				}
				return
			}
			if err == nil || !strings.Contains(err.Error(), tt.wantErr) {
				t.Errorf("error = %v, want %q", err, tt.wantErr)
			}
		})
	}
}

func TestTranslatePresetProviderBaseURL(t *testing.T) {
	providerType := agentgateway.ModelProviderOllama
	baseURL := agentgateway.LongString("https://ollama.example/v2")
	provider, err := translateModelLLMProvider(
		RouteContext{},
		&agentgateway.AgentgatewayModel{Namespace: "default", Spec: agentgateway.AgentgatewayModelSpec{
			Provider: &providerType,
			BaseURL:  &baseURL,
		}},
		"ollama",
		nil,
	)
	if err != nil {
		t.Fatal(err)
	}
	if provider.GetProviderPreset() != api.AIBackend_PROVIDER_PRESET_OLLAMA {
		t.Fatalf("provider preset = %v, want Ollama", provider.GetProviderPreset())
	}
	if provider.GetBaseUrl() != baseURL {
		t.Errorf("base URL = %q, want %q", provider.GetBaseUrl(), baseURL)
	}
}

func TestModelCustomProviderModelOverride(t *testing.T) {
	providerType := agentgateway.ModelProviderCustom
	override := "qwen3-8b"
	providerOverride := agentgateway.ShortString("vllm")
	modelOverride := agentgateway.ShortString(override)
	baseURL := agentgateway.LongString("http://router.default.svc.cluster.local:8000/v1")
	owner := &agentgateway.AgentgatewayModel{Namespace: "default", Spec: agentgateway.AgentgatewayModelSpec{
		Provider: &providerType,
		BaseURL:  &baseURL,
		Custom: &agentgateway.CustomProvider{
			CustomProviderSettings: agentgateway.CustomProviderSettings{
				Formats:          []agentgateway.ProviderFormatConfig{{Type: agentgateway.ProviderFormatCompletions}},
				ProviderOverride: &providerOverride,
			},
			Model: &modelOverride,
		},
	}}

	// selectedModel is the concrete model's match.model (for example `qwen--a`).
	// Without an explicit override it is forwarded upstream as the model name,
	// so this asserts the override wins.
	selectedModel := "qwen--a"
	provider, err := translateModelLLMProvider(RouteContext{}, owner, "vllm", &selectedModel)
	if err != nil {
		t.Fatal(err)
	}
	custom := provider.GetCustom()
	if custom == nil {
		t.Fatal("expected custom provider")
	}
	if got := custom.GetModel(); got != override {
		t.Fatalf("custom model = %q, want %q (selected model must not leak upstream)", got, override)
	}

	// Without the override the existing behaviour is unchanged: the upstream
	// model name comes from selectedModel.
	owner.Spec.Custom.Model = nil
	provider, err = translateModelLLMProvider(RouteContext{}, owner, "vllm", &selectedModel)
	if err != nil {
		t.Fatal(err)
	}
	if got := provider.GetCustom().GetModel(); got != selectedModel {
		t.Fatalf("custom model = %q, want selected model %q", got, selectedModel)
	}
}
