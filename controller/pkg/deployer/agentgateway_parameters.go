package deployer

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"maps"
	"slices"
	"strings"

	"istio.io/istio/pkg/kube/kclient"
	"istio.io/istio/pkg/kube/krt"
	"istio.io/istio/pkg/util/smallset"
	corev1 "k8s.io/api/core/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	"k8s.io/apimachinery/pkg/api/resource"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/util/sets"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/tools/cache"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	agwplugins "github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer/strategicpatch"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/collections"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

const (
	sessionKeyEnvVar    = "SESSION_KEY"
	oidcCookieKeyEnvVar = "OIDC_COOKIE_SECRET"
)

var defaultResourceRequests = corev1.ResourceList{
	corev1.ResourceCPU:    resource.MustParse("100m"),
	corev1.ResourceMemory: resource.MustParse("128Mi"),
}

// AgentgatewayParametersApplier applies AgentgatewayParameters configurations and overlays.
type AgentgatewayParametersApplier struct {
	params *agentgateway.AgentgatewayParameters
}

// NewAgentgatewayParametersApplier creates a new applier from the resolved parameters.
func NewAgentgatewayParametersApplier(params *agentgateway.AgentgatewayParameters) *AgentgatewayParametersApplier {
	return &AgentgatewayParametersApplier{params: params}
}

func setIfNonNil[T any](dst **T, src *T) {
	if src != nil {
		*dst = src
	}
}

func setIfNonZero[T comparable](dst *T, src T) {
	var zero T
	if src != zero {
		*dst = src
	}
}

// istioEnabledForGateway decides whether Istio integration is on for this gateway after AGWP params
// have been applied. Explicit spec.istio.enabled wins; otherwise the presence of spec.istio (even an
// empty `istio: {}`) is treated as opt-in; otherwise it follows the control-plane default.
func istioEnabledForGateway(gtw *AgentgatewayHelmGateway, cols *agwplugins.AgwCollections) bool {
	if gtw.Istio != nil {
		if gtw.Istio.Enabled != nil {
			return *gtw.Istio.Enabled
		}
		return true
	}
	return cols.IstioAutoEnabled
}

// ResolveIstioIntegration finalizes the gateway's Istio block. It runs after AGWP params are applied
// so per-gateway spec.istio values take precedence. When integration is enabled it seeds any unset
// control-plane mesh values (cluster ID, network, CA address) and infers the trust domain from mesh
// config; when disabled it clears the block so the deployment renders without Istio.
func ResolveIstioIntegration(gtw *AgentgatewayHelmGateway, cols *agwplugins.AgwCollections) {
	if gtw == nil || cols == nil {
		return
	}
	if !istioEnabledForGateway(gtw, cols) {
		gtw.Istio = nil
		return
	}
	if gtw.Istio == nil {
		gtw.Istio = &agentgateway.IstioSpec{}
	}
	setIfNonZero(&gtw.Istio.ClusterId, cols.IstioClusterId)
	setIfNonZero(&gtw.Istio.Network, cols.IstioNetwork)
	if gtw.Istio.CaAddress == "" {
		gtw.Istio.CaAddress = cols.IstioCaAddress
		if gtw.Istio.CaAddress == "" {
			service := "istiod"
			if cols.IstioRevision != "" && cols.IstioRevision != "default" {
				service += "-" + cols.IstioRevision
			}
			namespace := cols.IstioNamespace
			if namespace == "" {
				namespace = "istio-system"
			}
			gtw.Istio.CaAddress = fmt.Sprintf("https://%s.%s.svc:15012", service, namespace)
		}
	}

	// Inherit the mesh trust domain only when the params didn't set one.
	if gtw.Istio.TrustDomain == "" && cols.MeshConfig != nil {
		if mc := cols.MeshConfig.Get(); mc != nil && mc.MeshConfig != nil {
			gtw.Istio.TrustDomain = mc.MeshConfig.GetTrustDomain()
		}
	}
}

// ResolveSpiffeIntegration finalizes the gateway's SPIFFE block. It runs after AGWP params are
// applied so per-gateway spec.spiffe values take precedence. When spec.spiffe.enabled is explicitly
// false it clears the block, so the helm template (`hasKey $gateway "spiffe"`) renders no socket
// mount or SPIFFE environment variables.
func ResolveSpiffeIntegration(gtw *AgentgatewayHelmGateway) {
	if gtw == nil || gtw.Spiffe == nil {
		return
	}
	if gtw.Spiffe.Enabled != nil && !*gtw.Spiffe.Enabled {
		gtw.Spiffe = nil
	}
}

// ApplyToHelmValues applies the AgentgatewayParameters configs to the helm
// values.  This is called before rendering the helm chart. (We render a helm
// chart, but we do not use helm beyond that point.)
func (a *AgentgatewayParametersApplier) ApplyToHelmValues(vals *HelmConfig) {
	if a.params == nil || vals == nil || vals.Agentgateway == nil {
		return
	}

	// Deep copy to avoid mutating the cached AgentgatewayParameters object.
	// Without this, the first Apply (GatewayClass) can alias configs.Resources
	// into res, and the second Apply (Gateway) would mutate the cached
	// GatewayClass object when merging maps in-place.
	configs := *a.params.Spec.AgentgatewayParametersConfigs.DeepCopy()
	res := vals.Agentgateway.AgentgatewayParametersConfigs

	// Do a manual merge of the fields.
	if configs.Workload != nil {
		if res.Workload == nil {
			res.Workload = &agentgateway.AgentgatewayParametersWorkload{}
		}
		setIfNonZero(&res.Workload.Kind, configs.Workload.Kind)
	}
	if configs.Image != nil {
		if res.Image == nil {
			res.Image = &agentgateway.Image{}
		}
		setIfNonNil(&res.Image.Tag, configs.Image.Tag)
		setIfNonNil(&res.Image.Registry, configs.Image.Registry)
		setIfNonNil(&res.Image.Repository, configs.Image.Repository)
		setIfNonNil(&res.Image.PullPolicy, configs.Image.PullPolicy)
		setIfNonNil(&res.Image.Digest, configs.Image.Digest)
	}
	// Merge resources field-by-field to preserve values from GatewayClass AGWP
	// when Gateway AGWP only sets some fields (e.g., GWC sets limits, GW sets requests).
	res.Resources = DeepMergeResourceRequirements(res.Resources, configs.Resources)
	setIfNonNil(&res.Shutdown, configs.Shutdown)
	// Merge Istio field-by-field to preserve values from GatewayClass AGWP
	// when Gateway AGWP only sets some fields (e.g., GWC sets caAddress, GW sets trustDomain).
	if configs.Istio != nil {
		if res.Istio == nil {
			res.Istio = &agentgateway.IstioSpec{}
		}
		setIfNonNil(&res.Istio.Enabled, configs.Istio.Enabled)
		setIfNonZero(&res.Istio.CaAddress, configs.Istio.CaAddress)
		setIfNonZero(&res.Istio.TrustDomain, configs.Istio.TrustDomain)
		setIfNonZero(&res.Istio.ClusterId, configs.Istio.ClusterId)
		setIfNonZero(&res.Istio.Network, configs.Istio.Network)
		if len(configs.Istio.AdditionalTrustDomains) > 0 {
			res.Istio.AdditionalTrustDomains = configs.Istio.AdditionalTrustDomains
		}
	}
	setIfNonNil(&res.Spiffe, configs.Spiffe)
	setIfNonNil(&res.RawConfig, configs.RawConfig)

	// Apply logging.level as RUST_LOG first, then merge explicit env vars on top.
	// This ensures explicit env vars override logging.level if both specify RUST_LOG.
	if configs.Logging != nil {
		if res.Logging == nil {
			res.Logging = &agentgateway.AgentgatewayParametersLogging{}
		}
		setIfNonZero(&res.Logging.Level, configs.Logging.Level)
		setIfNonZero(&res.Logging.Format, configs.Logging.Format)
	}

	// Apply explicit environment variables last so they can override logging.level.
	res.Env = mergeEnvVars(res.Env, configs.Env)

	vals.Agentgateway.AgentgatewayParametersConfigs = res
}

// mergeEnvVars merges two slices of environment variables.
// Variables in 'override' take precedence over variables in 'base' with the same name.
// The order is preserved: base vars first (minus overridden ones), then override vars.
func mergeEnvVars(base, override []corev1.EnvVar) []corev1.EnvVar {
	if len(override) == 0 {
		return base
	}
	if len(base) == 0 {
		return override
	}

	// Build a set of names in override
	overrideNames := make(map[string]struct{}, len(override))
	for _, env := range override {
		overrideNames[env.Name] = struct{}{}
	}

	// Keep base vars that are not overridden
	result := make([]corev1.EnvVar, 0, len(base)+len(override))
	for _, env := range base {
		if _, exists := overrideNames[env.Name]; !exists {
			result = append(result, env)
		}
	}

	// Append all override vars
	result = append(result, override...)
	return result
}

func hasEnvVar(envs []corev1.EnvVar, name string) bool {
	for _, env := range envs {
		if env.Name == name {
			return true
		}
	}
	return false
}

func usesManagedSessionKeyEnv(envs []corev1.EnvVar) bool {
	return !hasEnvVar(envs, sessionKeyEnvVar)
}

// UsesManagedSessionKey reports whether the controller manages the session key.
func UsesManagedSessionKey(envs []corev1.EnvVar) bool {
	return usesManagedSessionKeyEnv(envs)
}

// ApplyOverlaysToObjects applies the strategic-merge-patch overlays to rendered k8s objects.
// This is called after rendering the helm chart.
// It returns the (potentially modified) slice of objects, as new objects may be added
// (e.g., PodDisruptionBudget, HorizontalPodAutoscaler).
func (a *AgentgatewayParametersApplier) ApplyOverlaysToObjects(objs []common.KubeObject) ([]common.KubeObject, error) {
	if a.params == nil {
		return objs, nil
	}
	applier := strategicpatch.NewOverlayApplier(a.params)
	return applier.ApplyOverlays(objs)
}

type agentgatewayParametersHelmValuesGenerator struct {
	agwParamClient kclient.Client[*agentgateway.AgentgatewayParameters]
	gwClassClient  kclient.Client[*gwv1.GatewayClass]
	secretClient   secretReader
	inputs         *Inputs
	sessionKeys    *SessionKeys
	oidcCookieKeys *SessionKeys
}

func newAgentgatewayParametersHelmValuesGenerator(cli apiclient.Client, inputs *Inputs) *agentgatewayParametersHelmValuesGenerator {
	filter := kclient.Filter{ObjectFilter: cli.ObjectFilter()}
	var secretClient secretReader
	if inputs.AgwCollections != nil && inputs.AgwCollections.Secrets != nil {
		cols := inputs.AgwCollections
		secretClient = collectionSecrets{cols.Secrets, cols.Settings.DiscoveryResourceNamespaces, cols.SystemNamespace}
	} else {
		secretClient = kclient.NewFiltered[*corev1.Secret](cli, kclient.Filter{
			FieldSelector: apiclient.SecretsFieldSelector,
			ObjectFilter:  cli.ObjectFilter(),
		})
	}
	return &agentgatewayParametersHelmValuesGenerator{
		agwParamClient: kclient.NewFilteredDelayed[*agentgateway.AgentgatewayParameters](cli, wellknown.AgentgatewayParametersGVR, filter),
		gwClassClient:  kclient.NewFilteredDelayed[*gwv1.GatewayClass](cli, wellknown.GatewayClassGVR, filter),
		secretClient:   secretClient,
		inputs:         inputs,
		sessionKeys:    NewSessionKeys(secretClient, cli.Kube()),
		oidcCookieKeys: NewOIDCCookieKeys(secretClient, cli.Kube()),
	}
}

// GetValues returns helm values derived from AgentgatewayParameters.
func (g *agentgatewayParametersHelmValuesGenerator) GetValues(ctx context.Context, obj common.KubeObject) (map[string]any, error) {
	gw, ok := obj.(*gwv1.Gateway)
	if !ok {
		return nil, fmt.Errorf("expected a Gateway resource, got %s", obj.GetObjectKind().GroupVersionKind().String())
	}

	resolved, err := g.resolveParameters(gw)
	if err != nil {
		return nil, err
	}
	if err := resolved.validateWorkloadOverlays(); err != nil {
		return nil, err
	}

	vals, err := g.getDefaultAgentgatewayHelmValues(gw)
	if err != nil {
		return nil, err
	}

	// Apply AGWP Configs in order: GatewayClass first, then Gateway on top.
	// This allows Gateway-level configs to override GatewayClass-level configs.
	if resolved.gatewayClassAGWP != nil {
		applier := NewAgentgatewayParametersApplier(resolved.gatewayClassAGWP)
		applier.ApplyToHelmValues(vals)
	}
	if resolved.gatewayAGWP != nil {
		applier := NewAgentgatewayParametersApplier(resolved.gatewayAGWP)
		applier.ApplyToHelmValues(vals)
	}
	// ModelCatalog ConfigMap sources are deployment-relative: they resolve from the
	// Gateway's namespace, not the AgentgatewayParameters' namespace. Apply only from
	// the Gateway-level AGWP so the reference is always unambiguous.
	if resolved.gatewayAGWP != nil && resolved.gatewayAGWP.Spec.ModelCatalog != nil {
		vals.Agentgateway.ModelCatalog = resolved.gatewayAGWP.Spec.ModelCatalog.DeepCopy()
	}

	// Resolve Istio enablement and defaults after gw params so spec.istio takes precedence.
	ResolveIstioIntegration(vals.Agentgateway, g.inputs.AgwCollections)

	// Resolve SPIFFE enablement after gw params so spec.spiffe.enabled takes precedence.
	ResolveSpiffeIntegration(vals.Agentgateway)

	applyManagedSessionKeyDefaults(vals.Agentgateway, gw.Name)
	applyManagedOIDCCookieKeyDefaults(vals.Agentgateway, gw.Name)

	if g.inputs.ControlPlane.XdsTLS {
		caCert := g.inputs.ControlPlane.XdsTlsCaCert
		if caCert == "" {
			secret := g.secretClient.Get(g.inputs.ControlPlane.XdsTLSSecretName, g.inputs.ControlPlane.ControlPlaneNs)
			if secret == nil {
				return nil, fmt.Errorf("xDS TLS secret %s/%s not found", g.inputs.ControlPlane.ControlPlaneNs, g.inputs.ControlPlane.XdsTLSSecretName)
			}
			var err error
			caCert, err = extractXdsCACertificate(secret)
			if err != nil {
				return nil, err
			}
		}
		if err := injectXdsCACertificate(caCert, vals); err != nil {
			return nil, fmt.Errorf("failed to inject xDS CA certificate: %w", err)
		}
	}

	var jsonVals map[string]any
	err = JsonConvert(vals, &jsonVals)
	return jsonVals, err
}

// resolvedParameters holds the resolved parameters for a Gateway, supporting
// both GatewayClass-level and Gateway-level AgentgatewayParameters.
type resolvedParameters struct {
	// gatewayClassAGWP is the AgentgatewayParameters from the GatewayClass (if any).
	gatewayClassAGWP *agentgateway.AgentgatewayParameters
	// gatewayAGWP is the AgentgatewayParameters from the Gateway (if any).
	gatewayAGWP *agentgateway.AgentgatewayParameters
}

// parametersLayer identifies an AgentgatewayParameters object in precedence order.
type parametersLayer struct {
	source string
	params *agentgateway.AgentgatewayParameters
}

func (r *resolvedParameters) layers() []parametersLayer {
	if r == nil {
		return nil
	}

	return []parametersLayer{
		{source: "GatewayClass", params: r.gatewayClassAGWP},
		{source: "Gateway", params: r.gatewayAGWP},
	}
}

func (r *resolvedParameters) resolveWorkloadKind() (agentgateway.AgentgatewayParametersWorkloadKind, error) {
	resolved := agentgateway.AgentgatewayParametersWorkloadDeployment

	for _, layer := range r.layers() {
		params := layer.params
		if params == nil || params.Spec.Workload == nil || params.Spec.Workload.Kind == "" {
			continue
		}
		resolved = params.Spec.Workload.Kind
	}

	if resolved != agentgateway.AgentgatewayParametersWorkloadDeployment &&
		resolved != agentgateway.AgentgatewayParametersWorkloadDaemonSet {
		return "", fmt.Errorf("unsupported workload kind %q", resolved)
	}

	return resolved, nil
}

func (r *resolvedParameters) validateWorkloadOverlays() error {
	finalKind, err := r.resolveWorkloadKind()
	if err != nil {
		return err
	}

	for _, layer := range r.layers() {
		if layer.params == nil {
			continue
		}

		overlays := layer.params.Spec.AgentgatewayParametersOverlays
		switch finalKind {
		case agentgateway.AgentgatewayParametersWorkloadDeployment:
			if overlays.DaemonSet != nil {
				return incompatibleWorkloadOverlayError(layer, "daemonSet", finalKind)
			}
		case agentgateway.AgentgatewayParametersWorkloadDaemonSet:
			if overlays.Deployment != nil {
				return incompatibleWorkloadOverlayError(layer, "deployment", finalKind)
			}
			if overlays.HorizontalPodAutoscaler != nil {
				return incompatibleWorkloadOverlayError(layer, "horizontalPodAutoscaler", finalKind)
			}
		}
	}

	return nil
}

func incompatibleWorkloadOverlayError(
	layer parametersLayer,
	overlayName string,
	finalKind agentgateway.AgentgatewayParametersWorkloadKind,
) error {
	return fmt.Errorf(
		"referenced %s AgentgatewayParameters %s/%s has incompatible %s overlay for final workload kind %s",
		layer.source,
		layer.params.GetNamespace(),
		layer.params.GetName(),
		overlayName,
		finalKind,
	)
}

// resolveParameters resolves the AgentgatewayParameters for the Gateway.
// It returns both GatewayClass-level and Gateway-level
// separately to support ordered overlay merging (GatewayClass first, then Gateway).
func (g *agentgatewayParametersHelmValuesGenerator) resolveParameters(gw *gwv1.Gateway) (*resolvedParameters, error) {
	result := &resolvedParameters{}

	// Get GatewayClass parameters first
	gwc := g.gwClassClient.Get(string(gw.Spec.GatewayClassName), metav1.NamespaceNone)
	if gwc != nil && gwc.Spec.ParametersRef != nil {
		ref := gwc.Spec.ParametersRef

		// Check for AgentgatewayParameters on GatewayClass
		if ref.Group == agentgateway.GroupName && string(ref.Kind) == wellknown.AgentgatewayParametersGVK.Kind {
			agwpNamespace := ""
			if ref.Namespace != nil {
				agwpNamespace = string(*ref.Namespace)
			}
			agwp := g.agwParamClient.Get(ref.Name, agwpNamespace)
			if agwp == nil {
				return nil, fmt.Errorf("for GatewayClass %s, AgentgatewayParameters %s/%s not found",
					gwc.GetName(), agwpNamespace, ref.Name)
			}
			result.gatewayClassAGWP = agwp
		} else {
			return nil, fmt.Errorf("the GatewayClass %s references parameters of a type other than AgentgatewayParameters: %s",
				gwc.GetName(), ref.Name)
		}
	}

	// Check if Gateway has its own parametersRef
	if gw.Spec.Infrastructure != nil && gw.Spec.Infrastructure.ParametersRef != nil {
		ref := gw.Spec.Infrastructure.ParametersRef

		if ref.Group == agentgateway.GroupName && ref.Kind == gwv1.Kind(wellknown.AgentgatewayParametersGVK.Kind) {
			agwp := g.agwParamClient.Get(ref.Name, gw.GetNamespace())
			if agwp == nil {
				return nil, fmt.Errorf("AgentgatewayParameters %s/%s not found for Gateway %s/%s",
					gw.GetNamespace(), ref.Name, gw.GetNamespace(), gw.GetName())
			}
			result.gatewayAGWP = agwp
			return result, nil
		}

		return nil, fmt.Errorf("infrastructure.parametersRef on Gateway %s/%s references unsupported type: group=%s kind=%s; use AgentgatewayParameters instead",
			gw.GetNamespace(), gw.GetName(), ref.Group, ref.Kind)
	}

	return result, nil
}

func applyManagedSessionKeyDefaults(gtw *AgentgatewayHelmGateway, gatewayName string) {
	if gtw == nil {
		return
	}
	if !usesManagedSessionKeyEnv(gtw.Env) {
		gtw.SessionKeySecretName = nil
		return
	}

	sessionKeySecretName := SessionKeySecretName(gatewayName)
	gtw.SessionKeySecretName = &sessionKeySecretName
}

func applyManagedOIDCCookieKeyDefaults(gtw *AgentgatewayHelmGateway, gatewayName string) {
	if gtw == nil {
		return
	}
	if hasEnvVar(gtw.Env, oidcCookieKeyEnvVar) {
		gtw.OIDCCookieKeySecretName = nil
		return
	}

	name := OIDCCookieKeySecretName(gatewayName)
	gtw.OIDCCookieKeySecretName = &name
}

func (g *agentgatewayParametersHelmValuesGenerator) GetCacheSyncHandlers() []cache.InformerSynced {
	handlers := []cache.InformerSynced{g.agwParamClient.HasSynced, g.gwClassClient.HasSynced, g.secretClient.HasSynced}
	if g.inputs != nil && g.inputs.AgwCollections != nil && g.inputs.AgwCollections.MeshConfig != nil {
		handlers = append(handlers, g.inputs.AgwCollections.MeshConfig.AsCollection().HasSynced)
	}
	return handlers
}

// GetResolvedParametersForGateway returns both the GatewayClass-level and Gateway-level
// AgentgatewayParameters for the given Gateway. This allows callers to apply overlays
// in order (GatewayClass first, then Gateway).
func (g *agentgatewayParametersHelmValuesGenerator) GetResolvedParametersForGateway(gw *gwv1.Gateway) (*resolvedParameters, error) {
	return g.resolveParameters(gw)
}
func DefaultGatewayIRGetter(gw *gwv1.Gateway, agwCollections *agwplugins.AgwCollections) *collections.GatewayForDeployer {
	gwKey := collections.ObjectSource{
		Group:     wellknown.GatewayGVK.GroupKind().Group,
		Kind:      wellknown.GatewayGVK.GroupKind().Kind,
		Name:      gw.GetName(),
		Namespace: gw.GetNamespace(),
	}

	irGW := agwCollections.GatewaysForDeployer.GetKey(gwKey.ResourceName())
	if irGW == nil {
		// If its not in the IR we cannot tell, so need to make a guess.
		controllerNameGuess := agwCollections.ControllerName
		irGW = GatewayIRFrom(gw, controllerNameGuess)
	}

	return irGW
}
func (g *agentgatewayParametersHelmValuesGenerator) getDefaultAgentgatewayHelmValues(gw *gwv1.Gateway) (*HelmConfig, error) {
	irGW := DefaultGatewayIRGetter(gw, g.inputs.AgwCollections)
	ports := GetPortsValues(irGW, int32(g.inputs.NoListenersDummyPort))
	if len(ports) == 0 {
		return nil, ErrNoValidPorts
	}

	gtw := &AgentgatewayHelmGateway{
		Name: &gw.Name,
		GatewayClassName: func() *string {
			s := string(gw.Spec.GatewayClassName)
			return &s
		}(),
		Ports: ports,
		Xds: &HelmXds{
			Host: &g.inputs.ControlPlane.XdsHost,
			Port: &g.inputs.ControlPlane.AgwXdsPort,
			Tls: &HelmXdsTls{
				Enabled: func() *bool { b := g.inputs.ControlPlane.XdsTLS; return &b }(),
				CaCert:  &g.inputs.ControlPlane.XdsTlsCaCert,
			},
		},
		Resources: &corev1.ResourceRequirements{
			Requests: defaultResourceRequests.DeepCopy(),
		},
	}

	if i := gw.Spec.Infrastructure; i != nil {
		gtw.GatewayAnnotations = translateInfraMeta(i.Annotations)
		gtw.GatewayLabels = translateInfraMeta(i.Labels)
	}

	gtw.Image = &agentgateway.Image{
		Registry:   g.inputs.ImageDefaults.Registry,
		Repository: g.inputs.ImageDefaults.Repository,
		Tag:        g.inputs.ImageDefaults.Tag,
		PullPolicy: nil,
	}

	gtw.Service = &AgentgatewayHelmService{}
	if err := SetServiceFromGatewayAddresses(gw, gtw.Service); err != nil {
		return nil, err
	}

	return &HelmConfig{Agentgateway: gtw}, nil
}

func SessionKeySecretName(gatewayName string) string {
	return safeLabelValue(fmt.Sprintf("%s-session-key", safeLabelValue(gatewayName)))
}

func OIDCCookieKeySecretName(gatewayName string) string {
	return safeLabelValue(fmt.Sprintf("%s-oidc-cookie-key", safeLabelValue(gatewayName)))
}

func safeLabelValue(name string) string {
	if len(name) <= 63 {
		return name
	}
	sum := sha256.Sum256([]byte(name))
	hash := hex.EncodeToString(sum[:])[:12]
	prefix := strings.TrimSuffix(name[:50], "-")
	return fmt.Sprintf("%s-%s", prefix, hash)
}

func generateSessionKey() (string, error) {
	var key [32]byte
	if _, err := rand.Read(key[:]); err != nil {
		return "", fmt.Errorf("failed to generate session key: %w", err)
	}
	return hex.EncodeToString(key[:]), nil
}

func validateSessionKey(key string) error {
	key = strings.TrimSpace(key)
	decoded, err := hex.DecodeString(key)
	if err != nil {
		return fmt.Errorf("invalid hex-encoded session key: %w", err)
	}
	if len(decoded) != 32 {
		return fmt.Errorf("invalid session key length: expected 32 bytes, got %d", len(decoded))
	}
	return nil
}

// SessionKeys manages a per-Gateway Secret holding a generated key that the proxy reads from an
// environment variable.
type SessionKeys struct {
	secrets            secretReader
	kube               kubernetes.Interface
	generate           func() (string, error)
	envVar             string
	secretName         func(gatewayName string) string
	checksumAnnotation string
}

// NewSessionKeys manages the key the proxy uses to encrypt session IDs.
func NewSessionKeys(secrets secretReader, kube kubernetes.Interface) *SessionKeys {
	return &SessionKeys{
		secrets:            secrets,
		kube:               kube,
		generate:           generateSessionKey,
		envVar:             sessionKeyEnvVar,
		secretName:         SessionKeySecretName,
		checksumAnnotation: sessionKeyChecksumAnnotation,
	}
}

// NewOIDCCookieKeys manages the key the proxy uses to encrypt OIDC session cookies.
func NewOIDCCookieKeys(secrets secretReader, kube kubernetes.Interface) *SessionKeys {
	return &SessionKeys{
		secrets:            secrets,
		kube:               kube,
		generate:           generateSessionKey,
		envVar:             oidcCookieKeyEnvVar,
		secretName:         OIDCCookieKeySecretName,
		checksumAnnotation: oidcCookieKeyChecksumAnnotation,
	}
}

// SetGenerator replaces the random key generator.
func (s *SessionKeys) SetGenerator(generate func() (string, error)) {
	s.generate = generate
}

// Get returns the Gateway's session key, creating its Secret if needed.
//
// The Secret's key is created but never updated. The cache can miss a Secret created
// by an earlier reconcile, so on a miss the API server decides which key wins rather
// than this reconcile overwriting it.
func (s *SessionKeys) Get(ctx context.Context, gw *gwv1.Gateway) (string, error) {
	if c, ok := s.secrets.(collectionSecrets); ok && len(c.namespaces) > 0 && gw.Namespace != c.systemNamespace && !slices.Contains(c.namespaces, gw.Namespace) {
		return "", fmt.Errorf("namespace %q is outside discovery.resourceNamespaces", gw.Namespace)
	}
	name := s.secretName(gw.Name)
	if secret := s.secrets.Get(name, gw.Namespace); secret != nil {
		return s.sessionKeyFromOwnedSecret(ctx, gw, secret)
	}

	key, err := s.generate()
	if err != nil {
		return "", err
	}
	if err := validateSessionKey(key); err != nil {
		return "", fmt.Errorf("generated invalid key for %s/%s: %w", gw.Namespace, name, err)
	}

	secrets := s.kube.CoreV1().Secrets(gw.Namespace)
	created, err := secrets.Create(ctx, newSessionKeySecret(gw, name, key), metav1.CreateOptions{})
	if err == nil {
		return sessionKeyFromSecret(created)
	}
	if !apierrors.IsAlreadyExists(err) {
		return "", fmt.Errorf("failed to create key secret %s/%s: %w", gw.Namespace, name, err)
	}
	existing, err := secrets.Get(ctx, name, metav1.GetOptions{})
	if err != nil {
		return "", fmt.Errorf("failed to get key secret %s/%s: %w", gw.Namespace, name, err)
	}
	return s.sessionKeyFromOwnedSecret(ctx, gw, existing)
}

func newSessionKeySecret(gw *gwv1.Gateway, name, key string) *corev1.Secret {
	return &corev1.Secret{
		APIVersion: corev1.SchemeGroupVersion.String(),
		Kind:       "Secret",
		Name:       name,
		Namespace:  gw.Namespace,
		Labels: map[string]string{
			wellknown.GatewayNameLabel:      safeLabelValue(gw.Name),
			wellknown.GatewayClassNameLabel: string(gw.Spec.GatewayClassName),
		},
		OwnerReferences: []metav1.OwnerReference{sessionKeyOwnerReference(gw)},
		Type:            corev1.SecretTypeOpaque,
		Data: map[string][]byte{
			"key": []byte(key),
		},
	}
}

func (s *SessionKeys) sessionKeyFromOwnedSecret(
	ctx context.Context,
	gw *gwv1.Gateway,
	secret *corev1.Secret,
) (string, error) {
	key, err := sessionKeyFromSecret(secret)
	if err != nil {
		return "", err
	}

	controller := metav1.GetControllerOf(secret)
	if controller == nil {
		return "", fmt.Errorf("key secret %s/%s has no controller owner", secret.Namespace, secret.Name)
	}
	if controller.UID == gw.UID {
		return key, nil
	}

	desired := sessionKeyOwnerReference(gw)
	if controller.APIVersion != desired.APIVersion || controller.Kind != desired.Kind || controller.Name != desired.Name {
		return "", fmt.Errorf(
			"key secret %s/%s is controlled by %s %s/%s",
			secret.Namespace, secret.Name, controller.Kind, secret.Namespace, controller.Name,
		)
	}

	updated := secret.DeepCopy()
	for i := range updated.OwnerReferences {
		if ref := &updated.OwnerReferences[i]; ref.Controller != nil && *ref.Controller {
			*ref = desired
			break
		}
	}
	updated, err = s.kube.CoreV1().Secrets(secret.Namespace).Update(ctx, updated, metav1.UpdateOptions{})
	if err != nil {
		return "", fmt.Errorf("failed to update key secret %s/%s owner: %w", secret.Namespace, secret.Name, err)
	}
	return sessionKeyFromSecret(updated)
}

func sessionKeyOwnerReference(gw *gwv1.Gateway) metav1.OwnerReference {
	return metav1.OwnerReference{
		APIVersion: wellknown.GatewayGVK.GroupVersion().String(),
		Kind:       wellknown.GatewayGVK.Kind,
		Name:       gw.Name,
		UID:        gw.UID,
		Controller: new(true),
	}
}

func sessionKeyFromSecret(secret *corev1.Secret) (string, error) {
	key, found := secret.Data["key"]
	if !found || len(key) == 0 {
		return "", fmt.Errorf("key secret %s/%s missing key entry", secret.Namespace, secret.Name)
	}
	resolvedKey := strings.TrimSpace(string(key))
	if err := validateSessionKey(resolvedKey); err != nil {
		return "", fmt.Errorf("key secret %s/%s contains an invalid key: %w", secret.Namespace, secret.Name, err)
	}
	return resolvedKey, nil
}

func GatewayIRFrom(gw *gwv1.Gateway, controllerNameGuess string) *collections.GatewayForDeployer {
	ports := sets.New[int32]()
	udpPorts := sets.New[int32]()
	for _, l := range gw.Spec.Listeners {
		if l.Protocol == gwv1.UDPProtocolType {
			udpPorts.Insert(l.Port)
		} else {
			ports.Insert(l.Port)
		}
	}
	return &collections.GatewayForDeployer{
		Group:          gwv1.GroupVersion.Group,
		Kind:           wellknown.GatewayKind,
		Namespace:      gw.Namespace,
		Name:           gw.Name,
		ControllerName: controllerNameGuess,
		Ports:          smallset.New(ports.UnsortedList()...),
		UDPPorts:       smallset.New(udpPorts.UnsortedList()...),
		// This guess path has no ListenerSets, so internal ports are derived from the
		// Gateway annotation only. Without this, internal (routing-only) ports would be
		// incorrectly exposed via Service/container ports in GetPortsValues.
		InternalPorts: collections.ComputeInternalPorts(gw, nil),
	}
}
func DeepMergeResourceRequirements(dst, src *corev1.ResourceRequirements) *corev1.ResourceRequirements {
	// nil src override means just use dst
	if src == nil {
		return dst
	}

	if dst == nil {
		return src
	}

	dst.Limits = DeepMergeMaps(dst.Limits, src.Limits)
	dst.Requests = DeepMergeMaps(dst.Requests, src.Requests)

	return dst
}

// DeepMergeMaps will use dst if src is nil, src if dest is nil, or add all entries from src into dst
// if neither are nil
func DeepMergeMaps[keyT comparable, valT any](dst, src map[keyT]valT) map[keyT]valT {
	// nil src override means just use dst
	if src == nil {
		return dst
	}

	if dst == nil || len(src) == 0 {
		return src
	}

	maps.Copy(dst, src)
	return dst
}

type secretReader interface {
	Get(name, namespace string) *corev1.Secret
	HasSynced() bool
}
type collectionSecrets struct {
	krt.Collection[*corev1.Secret]
	namespaces      []string
	systemNamespace string
}

func (c collectionSecrets) Get(name, namespace string) *corev1.Secret {
	if obj := c.GetKey(namespace + "/" + name); obj != nil {
		return *obj
	}
	return nil
}
