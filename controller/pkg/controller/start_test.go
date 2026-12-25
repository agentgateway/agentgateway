package controller_test

import (
	"context"
	"testing"

	"k8s.io/apimachinery/pkg/runtime/schema"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	apisettings "github.com/agentgateway/agentgateway/controller/api/settings"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/testutils"
	"github.com/agentgateway/agentgateway/controller/pkg/controller"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func TestNewControllerBuilderErrorsWhenJWKSLookupIsNil(t *testing.T) {
	builder, err := controller.NewControllerBuilder(context.Background(), controller.StartConfig{})
	if err == nil {
		t.Fatal("expected jwks lookup error")
	}
	if builder != nil {
		t.Fatal("expected nil builder")
	}
	if err.Error() != "jwks lookup is not configured" {
		t.Fatalf("unexpected error: %v", err)
	}
}

func TestGetDefaultClassInfoSupportedFeatures(t *testing.T) {
	const (
		className      = "agentgateway"
		controllerName = "agentgateway.dev/agentgateway"
	)

	t.Run("populated by default", func(t *testing.T) {
		infos := controller.GetDefaultClassInfo(&apisettings.Settings{}, className, controllerName, nil, false)
		if len(infos[className].SupportedFeatures) == 0 {
			t.Fatal("expected supportedFeatures to be populated by default")
		}
	})

	t.Run("omitted when disabled", func(t *testing.T) {
		settings := &apisettings.Settings{DisableGatewayClassSupportedFeatures: true}
		infos := controller.GetDefaultClassInfo(settings, className, controllerName, nil, false)
		if infos[className].SupportedFeatures != nil {
			t.Fatalf("expected nil supportedFeatures when disabled, got %v", infos[className].SupportedFeatures)
		}
	})

	t.Run("disabled does not strip additional class features", func(t *testing.T) {
		settings := &apisettings.Settings{DisableGatewayClassSupportedFeatures: true}
		extra := map[string]*deployer.GatewayClassInfo{
			"extra": {SupportedFeatures: []gwv1.SupportedFeature{{Name: "HTTPRoute"}}},
		}
		infos := controller.GetDefaultClassInfo(settings, className, controllerName, extra, false)
		if len(infos["extra"].SupportedFeatures) != 1 {
			t.Fatalf("expected additional class features to be preserved, got %v", infos["extra"].SupportedFeatures)
		}
	})
}

func TestPluginsRegistersJWKSAwareBuiltins(t *testing.T) {
	collections := testutils.BuildMockCollection(t, nil)
	resolver := testutils.BuildRemoteHTTPResolver(collections)
	jwksLookup := testutils.BuildJWKSLookup(collections)

	credentialResolver := plugins.DefaultCredentialResolverFactory(collections)
	plug := plugins.MergePlugins(controller.Plugins(collections, resolver, jwksLookup, credentialResolver)...)

	if got := len(controller.Plugins(collections, resolver, jwksLookup, credentialResolver)); got != 5 {
		t.Fatalf("expected 5 built-in plugins, got %d", got)
	}
	if _, ok := plug.ContributesPolicies[wellknown.AgentgatewayPolicyGVK.GroupKind()]; !ok {
		t.Fatalf("expected %v policy contribution", wellknown.AgentgatewayPolicyGVK.GroupKind())
	}
	if _, ok := plug.ContributesBackends[wellknown.AgentgatewayBackendGVK.GroupKind()]; !ok {
		t.Fatalf("expected %v backend contribution", wellknown.AgentgatewayBackendGVK.GroupKind())
	}
}

func TestPluginsPreserveExtraContributionWhenMerged(t *testing.T) {
	collections := testutils.BuildMockCollection(t, nil)
	resolver := testutils.BuildRemoteHTTPResolver(collections)
	jwksLookup := testutils.BuildJWKSLookup(collections)
	extraGK := schema.GroupKind{Group: "test.agentgateway.dev", Kind: "ExtraPolicy"}

	plug := plugins.MergePlugins(append(controller.Plugins(collections, resolver, jwksLookup, plugins.DefaultCredentialResolverFactory(collections)), plugins.AgwPlugin{
		ContributesPolicies: map[schema.GroupKind]plugins.PolicyPlugin{
			extraGK: {},
		},
	})...)

	if _, ok := plug.ContributesPolicies[wellknown.AgentgatewayPolicyGVK.GroupKind()]; !ok {
		t.Fatalf("expected built-in policy contribution to be preserved")
	}
	if _, ok := plug.ContributesBackends[wellknown.AgentgatewayBackendGVK.GroupKind()]; !ok {
		t.Fatalf("expected built-in backend contribution to be preserved")
	}
	if _, ok := plug.ContributesPolicies[extraGK]; !ok {
		t.Fatalf("expected extra policy contribution %v to be preserved", extraGK)
	}
}
