package testutils

import (
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"

	"github.com/agentgateway/krt"
	"github.com/agentgateway/krt/krttest"
	"github.com/agentgateway/krt/kube"
	networkingclient "istio.io/client-go/pkg/apis/networking/v1"
	"istio.io/istio/pilot/test/util"
	"istio.io/istio/pkg/test"
	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/file"
	certificatesv1 "k8s.io/api/certificates/v1"
	corev1 "k8s.io/api/core/v1"
	discovery "k8s.io/api/discovery/v1"
	inf "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"
	gwxv1a1 "sigs.k8s.io/gateway-api/apisx/v1alpha1"
	"sigs.k8s.io/yaml"

	apitests "github.com/agentgateway/agentgateway/controller/api/tests"
	agwv1alpha1 "github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/jwks"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/policyselection"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/translator"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient/fake"
	"github.com/agentgateway/agentgateway/controller/pkg/controller"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/krtutil"
	"github.com/agentgateway/agentgateway/controller/pkg/syncer"
	"github.com/agentgateway/agentgateway/controller/pkg/syncer/status"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func CompareGolden(t test.Failer, content []byte, goldenFile string) {
	util.CompareContent(t, content, rewrite(goldenFile))
}

// rewrite rewrites a subname to having only printable characters and no white
// space.
func rewrite(s string) string {
	b := []byte{}
	for _, r := range s {
		switch {
		case isSpace(r):
			b = append(b, '_')
		case !strconv.IsPrint(r):
			s := strconv.QuoteRune(r)
			b = append(b, s[1:len(s)-1]...)
		default:
			b = append(b, string(r)...)
		}
	}
	return string(b)
}

func isSpace(r rune) bool {
	if r < 0x2000 {
		switch r {
		// Note: not the same as Unicode Z class.
		case '\t', '\n', '\v', '\f', '\r', ' ', 0x85, 0xA0, 0x1680:
			return true
		}
	} else {
		if r <= 0x200a {
			return true
		}
		switch r {
		case 0x2028, 0x2029, 0x202f, 0x205f, 0x3000:
			return true
		}
	}
	return false
}

func GetTestResource[T any](t *testing.T, collection krt.Collection[T]) T {
	t.Helper()
	l := collection.List()
	if len(l) != 1 {
		t.Fatalf("expected 1 resource, got %d", len(l))
	}
	return l[0]
}

var timestampRegex = regexp.MustCompile(`lastTransitionTime:.*`)

// RunForDirectory runs a set of tests against each file in a directory.
// The file should pass in the input YAMLs at the top of the file, and the expected outputs at the bottom of the file split by:
//
// ---
// # Output
// ... the output
//
// The output is generally created by running the test with `REFRESH_GOLDEN=true`.
func RunForDirectory[Status any, Output any](t *testing.T, base string, run func(t *testing.T, ctx plugins.PolicyCtx) (Status, []Output)) {
	val := apitests.NewAgentgatewayValidatorSkipMissing(t)
	defaults, defaultsErr := file.AsString(filepath.Join(base, "_defaults.yaml"))
	for _, f := range file.ReadDirOrFail(t, base) {
		name := filepath.Base(f)
		if name == "_defaults.yaml" {
			continue
		}
		runOnly := os.Getenv("GOLDEN_TEST")
		t.Run(name, func(t *testing.T) {
			if runOnly != "" && name != runOnly+".yaml" {
				t.Skipf("only running %v, skipped", runOnly)
				return
			}
			data := file.AsStringOrFail(t, f)
			inputData := data
			idx := strings.Index(data, "---\n# Output")
			if idx != -1 {
				inputData = data[:idx-1]
			}
			assert.NoError(t, val.ValidateCustomResourceYAML(inputData, nil))
			mockObjs := []any{}
			if defaultsErr == nil {
				mockObjs = append(mockObjs, defaults)
			}
			mockObjs = append(mockObjs, inputData)
			ctx := BuildMockPolicyContext(t, mockObjs)
			st, objs := run(t, ctx)
			o, err := yaml.Marshal(testOutput[Status, Output]{Status: st, Output: objs})
			if err != nil {
				t.Fatalf("failed to marshal output: %v", err)
			}
			o = timestampRegex.ReplaceAll(o, []byte("lastTransitionTime: fake"))
			output := inputData + "\n---\n# Output\n" + string(o)
			if util.Refresh() {
				util.RefreshGoldenFile(t, []byte(output), f)
			} else {
				util.CompareBytes(t, []byte(output), []byte(data), name)
			}
		})
	}
}

type testOutput[Status any, Output any] struct {
	Status Status   `json:"status,omitempty"`
	Output []Output `json:"output"`
}

func Syncer(t testing.TB, ctx plugins.PolicyCtx, includeStatusKinds ...string) (*TestStatusQueue, *syncer.Syncer) {
	return SyncerWithOptions(t, ctx, includeStatusKinds)
}

// SyncerWithOptions is Syncer, with syncer options applied.
func SyncerWithOptions(
	t testing.TB,
	ctx plugins.PolicyCtx,
	includeStatusKinds []string,
	opts ...syncer.AgentgatewaySyncerOption,
) (*TestStatusQueue, *syncer.Syncer) {
	return SyncerWithExtensions(t, ctx, includeStatusKinds, plugins.AgwPlugin{}, nil, opts...)
}

func SyncerWithExtensions(
	t testing.TB,
	ctx plugins.PolicyCtx,
	includeStatusKinds []string,
	extensions plugins.AgwPlugin,
	additionalGatewayClasses map[string]*deployer.GatewayClassInfo,
	opts ...syncer.AgentgatewaySyncerOption,
) (*TestStatusQueue, *syncer.Syncer) {
	fc := fake.NewClient(t)
	stop := test.NewStop(t)
	debugger := new(krt.DebugHandler)
	krtOpts := krtutil.NewKrtOptions(stop, debugger)
	resolver := BuildRemoteHTTPResolver(ctx.Collections)
	jwksLookup := BuildJWKSLookup(ctx.Collections)
	t.Cleanup(func() {
		if t.Failed() {
			b, _ := yaml.Marshal(debugger)
			t.Log(string(b))
		}
	})
	syncer := syncer.NewAgwSyncer(
		wellknown.DefaultAgwControllerName,
		// Only used for NACK, so no need to do anything special here.
		fc,
		ctx.Collections,
		plugins.MergePlugins(agwPluginFactory(ctx.Collections, resolver, jwksLookup), extensions),
		additionalGatewayClasses,
		krtOpts,
		nil,
		opts...,
	)
	fc.RunAndWait(stop)
	sq := &TestStatusQueue{
		state:        map[status.Resource]any{},
		includeKinds: includeStatusKinds,
	}
	// Normally we don't care to block on status being written, but here we need to since we want to test output
	statusSynced := syncer.StatusCollections().SetQueue(sq)
	go syncer.Start(test.NewContext(t))
	kube.WaitForCacheSync("test", stop, syncer.HasSynced)
	for _, st := range statusSynced {
		st.WaitUntilSynced(stop)
	}
	sq.Dump()
	return sq, syncer
}

// agwPluginFactory is a factory function that returns the agent gateway plugins
// It is based on agwPluginFactory(cfg)(ctx, cfg.AgwCollections) in start.go
func agwPluginFactory(agwCollections *plugins.AgwCollections, resolver remotehttp.Resolver, jwksLookup jwks.Lookup) plugins.AgwPlugin {
	agwPlugins := controller.Plugins(agwCollections, resolver, jwksLookup, plugins.DefaultCredentialResolverFactory(agwCollections))
	mergedPlugins := plugins.MergePlugins(agwPlugins...)
	return mergedPlugins
}

func BuildMockPolicyContext(t test.Failer, inputs []any) plugins.PolicyCtx {
	collections := BuildMockCollection(t, inputs)
	resolver := BuildRemoteHTTPResolver(collections)
	grants := BuildReferenceGrants(collections)
	persistedJWKS := jwks.NewPersistedEntriesFromCollection(collections.ConfigMaps, jwks.DefaultJwksStorePrefix, collections.SystemNamespace, collections.KrtOpts.ToOptions("jwks/PersistedEntries")...)
	jwksCollections := jwks.NewCollections(jwks.CollectionInputs{
		AgentgatewayPolicies: collections.AgentgatewayPolicies,
		Backends:             collections.Backends,
		Persisted:            persistedJWKS,
		Resolver:             jwks.NewResolver(resolver, grants, collections.Settings.BackendRefGrantMode),
		KrtOpts:              collections.KrtOpts,
	})
	jwksCollections.ResolvedOwners.WaitUntilSynced(collections.KrtOpts.Stop)
	return plugins.PolicyCtx{
		Krt:         krt.TestingDummyContext{},
		Collections: collections,
		Grants:      grants,
		References:  plugins.BuildReferenceIndex(nil, nil, plugins.DefaultReferenceTypes(collections)),
		Resolver:    resolver,
		JWKSLookup:  jwks.NewLookup(persistedJWKS, jwksCollections.ResolvedOwners),

		CredentialResolver: plugins.DefaultCredentialResolverFactory(collections),
	}
}

func BuildMockCollection(t test.Failer, inputs []any) *plugins.AgwCollections {
	mock := krttest.NewMock(t, apiclient.Registry, inputs)
	// Create a stop channel for collections that need it
	krtOpts := krtutil.NewKrtOptions(test.NewStop(t), nil)
	col := &plugins.AgwCollections{
		Namespaces:           krttest.GetMockCollection[*corev1.Namespace](mock),
		Nodes:                krttest.GetMockCollection[*corev1.Node](mock),
		Pods:                 krttest.GetMockCollection[*corev1.Pod](mock),
		Services:             krttest.GetMockCollection[*corev1.Service](mock),
		Secrets:              krttest.GetMockCollection[*corev1.Secret](mock),
		ConfigMaps:           krttest.GetMockCollection[*corev1.ConfigMap](mock),
		ClusterTrustBundles:  krttest.GetMockCollection[*certificatesv1.ClusterTrustBundle](mock),
		EndpointSlices:       krttest.GetMockCollection[*discovery.EndpointSlice](mock),
		WorkloadEntries:      krttest.GetMockCollection[*networkingclient.WorkloadEntry](mock),
		ServiceEntries:       krttest.GetMockCollection[*networkingclient.ServiceEntry](mock),
		GatewayClasses:       krttest.GetMockCollection[*gwv1.GatewayClass](mock),
		Gateways:             krttest.GetMockCollection[*gwv1.Gateway](mock),
		HTTPRoutes:           krttest.GetMockCollection[*gwv1.HTTPRoute](mock),
		GRPCRoutes:           krttest.GetMockCollection[*gwv1.GRPCRoute](mock),
		TCPRoutes:            krttest.GetMockCollection[*gwv1.TCPRoute](mock),
		TLSRoutes:            krttest.GetMockCollection[*gwv1.TLSRoute](mock),
		UDPRoutes:            krttest.GetMockCollection[*gwv1.UDPRoute](mock),
		ReferenceGrants:      krttest.GetMockCollection[*gwv1b1.ReferenceGrant](mock),
		BackendTLSPolicies:   krttest.GetMockCollection[*gwv1.BackendTLSPolicy](mock),
		ListenerSets:         krttest.GetMockCollection[*gwv1.ListenerSet](mock),
		XBackends:            krttest.GetMockCollection[*gwxv1a1.XBackend](mock),
		InferencePools:       krttest.GetMockCollection[*inf.InferencePool](mock),
		Backends:             krttest.GetMockCollection[*agwv1alpha1.AgentgatewayBackend](mock),
		Models:               krttest.GetMockCollection[*agwv1alpha1.AgentgatewayModel](mock),
		AgentgatewayPolicies: krttest.GetMockCollection[*agwv1alpha1.AgentgatewayPolicy](mock),
		ControllerName:       wellknown.DefaultAgwControllerName,
		SystemNamespace:      "agentgateway-system",
		IstioNamespace:       "istio-system",
		IstioClusterId:       "Kubernetes",
		KrtOpts:              krtOpts,
	}
	col.SetupIndexes()
	return col
}

func BuildReferenceGrants(collections *plugins.AgwCollections) translator.ReferenceGrants {
	referenceTypes := plugins.DefaultReferenceTypes(collections)
	grants := translator.ReferenceGrantsCollection(
		collections.ReferenceGrants,
		referenceTypes.KnownFromReferences,
		referenceTypes.KnownToReferences,
		collections.KrtOpts,
	)
	// Tests fetch through krt.TestingDummyContext, which does not block on sync,
	// so wait here or the first lookup sees an empty collection.
	grants.WaitUntilSynced(collections.KrtOpts.Stop)
	return translator.BuildReferenceGrants(grants)
}

func BuildRemoteHTTPResolver(collections *plugins.AgwCollections) remotehttp.Resolver {
	return remotehttp.NewResolver(remotehttp.Inputs{
		ConfigMaps:          collections.ConfigMaps,
		ClusterTrustBundles: collections.ClusterTrustBundles,
		Secrets:             collections.Secrets,
		Services:            collections.Services,
		Backends:            collections.Backends,
		PolicySelector:      policyselection.NewSelector(collections.AgentgatewayPolicies, collections.BackendTLSPolicies),
	})
}

func BuildJWKSLookup(collections *plugins.AgwCollections) jwks.Lookup {
	persistedJWKS := jwks.NewPersistedEntriesFromCollection(collections.ConfigMaps, jwks.DefaultJwksStorePrefix, collections.SystemNamespace, collections.KrtOpts.ToOptions("jwks/PersistedEntries")...)
	jwksCollections := jwks.NewCollections(jwks.CollectionInputs{
		AgentgatewayPolicies: collections.AgentgatewayPolicies,
		Backends:             collections.Backends,
		Persisted:            persistedJWKS,
		Resolver: jwks.NewResolver(
			BuildRemoteHTTPResolver(collections),
			BuildReferenceGrants(collections),
			collections.Settings.BackendRefGrantMode,
		),
		KrtOpts: collections.KrtOpts,
	})
	return jwks.NewLookup(persistedJWKS, jwksCollections.ResolvedOwners)
}
