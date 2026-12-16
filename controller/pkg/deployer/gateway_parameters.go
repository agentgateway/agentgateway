package deployer

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"log/slog"
	"strings"

	"istio.io/istio/pkg/kube/kclient"
	appsv1 "k8s.io/api/apps/v1"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/tools/cache"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	agwplugins "github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer/strategicpatch"
)

// Inputs is the set of options used to configure gateway/inference pool deployment.
type Inputs struct {
	ImageDefaults              *agentgateway.Image
	ControlPlane               ControlPlaneInfo
	NoListenersDummyPort       uint16
	MountManagedKeys           bool
	AgwCollections             *agwplugins.AgwCollections
	AgentgatewayClassName      string
	AgentgatewayControllerName string
}

// InMemoryGatewayParametersConfig holds the configuration for creating in-memory GatewayParameters.
type InMemoryGatewayParametersConfig struct {
	ClassName                  string
	ImageInfo                  *ImageInfo
	AgwControllerName          string
	OmitDefaultSecurityContext bool
}

var (
	// ErrNoValidPorts is returned when no valid ports are found for the Gateway
	ErrNoValidPorts        = errors.New("no valid ports")
	ErrResourceUnavailable = errors.New("required resource unavailable")
	// ErrManagedKey is returned when one of the Gateway's managed key Secrets cannot be read or created
	ErrManagedKey = fmt.Errorf("%w: managed key unavailable", ErrResourceUnavailable)
)

const (
	sessionKeyChecksumAnnotation    = "checksum/session-key"
	oidcCookieKeyChecksumAnnotation = "checksum/oidc-cookie-key"
)

func NewGatewayParameters(cli apiclient.Client, inputs *Inputs) *GatewayParameters {
	gp := &GatewayParameters{
		inputs:                 inputs,
		agwHelmValuesGenerator: newAgentgatewayParametersHelmValuesGenerator(cli, inputs),
	}

	return gp
}

type GatewayParameters struct {
	inputs                      *Inputs
	helmValuesGeneratorOverride HelmValuesGenerator
	agwHelmValuesGenerator      *agentgatewayParametersHelmValuesGenerator
}

func (gp *GatewayParameters) WithHelmValuesGeneratorOverride(generator HelmValuesGenerator) *GatewayParameters {
	gp.helmValuesGeneratorOverride = generator
	return gp
}

func (gp *GatewayParameters) WithSessionKeyGenerator(generator func() (string, error)) *GatewayParameters {
	if gp.agwHelmValuesGenerator != nil && generator != nil {
		gp.agwHelmValuesGenerator.sessionKeys.SetGenerator(generator)
		gp.agwHelmValuesGenerator.oidcCookieKeys.SetGenerator(generator)
	}
	return gp
}

// GetAgentgatewayParametersClient returns the AgentgatewayParameters client if Agentgateway is enabled, nil otherwise.
// This allows the reconciler to reuse the same client for watching changes.
func (gp *GatewayParameters) GetAgentgatewayParametersClient() kclient.Client[*agentgateway.AgentgatewayParameters] {
	if gp.agwHelmValuesGenerator != nil {
		return gp.agwHelmValuesGenerator.agwParamClient
	}
	return nil
}

func (gp *GatewayParameters) GetValues(ctx context.Context, obj common.KubeObject) (map[string]any, error) {
	generator, err := gp.getHelmValuesGenerator(obj)
	if err != nil {
		return nil, err
	}

	return generator.GetValues(ctx, obj)
}

func (gp *GatewayParameters) GetCacheSyncHandlers() []cache.InformerSynced {
	if gp.helmValuesGeneratorOverride != nil {
		return gp.helmValuesGeneratorOverride.GetCacheSyncHandlers()
	}

	var handlers []cache.InformerSynced
	if gp.agwHelmValuesGenerator != nil {
		handlers = append(handlers, gp.agwHelmValuesGenerator.GetCacheSyncHandlers()...)
	}
	return handlers
}

// PostProcessObjects implements deployer.ObjectPostProcessor.
// It applies GatewayParameters or AgentgatewayParameters overlays to the rendered objects.
// When both GatewayClass and Gateway have parameters, the overlays
// are applied in order: GatewayClass first, then Gateway on top.
func (gp *GatewayParameters) PostProcessObjects(ctx context.Context, obj common.KubeObject, rendered []common.KubeObject) ([]common.KubeObject, error) {
	// Check if override implements ObjectPostProcessor and delegate to it
	if gp.helmValuesGeneratorOverride != nil {
		if postProcessor, ok := gp.helmValuesGeneratorOverride.(ObjectPostProcessor); ok {
			return postProcessor.PostProcessObjects(ctx, obj, rendered)
		}
	}

	gw, ok := obj.(*gwv1.Gateway)
	if !ok {
		return rendered, nil
	}

	// Determine which controller this Gateway uses
	var gwClassClient kclient.Client[*gwv1.GatewayClass]
	if gp.agwHelmValuesGenerator != nil {
		gwClassClient = gp.agwHelmValuesGenerator.gwClassClient
	} else {
		return nil, fmt.Errorf("no controller enabled for Gateway %s/%s", gw.GetNamespace(), gw.GetName())
	}

	gwc, err := getGatewayClassFromGateway(gwClassClient, gw)
	if err != nil {
		return nil, fmt.Errorf("failed to get GatewayClass for Gateway %s/%s: %w", gw.GetNamespace(), gw.GetName(), err)
	}

	// Check if this is an agentgateway or envoy gateway
	if string(gwc.Spec.ControllerName) == gp.inputs.AgentgatewayControllerName {
		// Agentgateway overlays
		if gp.agwHelmValuesGenerator == nil {
			// Agentgateway not enabled; skip overlays (not an error since overlays are optional).
			return rendered, nil
		}
		resolved, err := gp.agwHelmValuesGenerator.GetResolvedParametersForGateway(gw)
		if err != nil {
			return nil, fmt.Errorf("failed to resolve AgentgatewayParameters for Gateway %s/%s: %w", gw.GetNamespace(), gw.GetName(), err)
		}
		if err := resolved.validateWorkloadOverlays(); err != nil {
			return nil, err
		}

		rendered, err = strategicpatch.NewLayeredOverlayApplier(
			resolved.gatewayClassAGWP,
			resolved.gatewayAGWP,
		).ApplyOverlays(rendered)
		if err != nil {
			return nil, err
		}
		if err := gp.agwHelmValuesGenerator.sessionKeys.Apply(ctx, gw, rendered); err != nil {
			return nil, err
		}
		if err := gp.agwHelmValuesGenerator.oidcCookieKeys.Apply(ctx, gw, rendered); err != nil {
			return nil, err
		}
	}

	return rendered, nil
}

// Apply creates the managed key when the rendered workload references it
// and adds its checksum to the workload pod template.
func (s *SessionKeys) Apply(ctx context.Context, gw *gwv1.Gateway, rendered []common.KubeObject) error {
	if !referencesManagedKey(rendered, s.envVar, s.secretName(gw.Name)) {
		return nil
	}

	key, err := s.Get(ctx, gw)
	if err != nil {
		return fmt.Errorf("%w (%s) for Gateway %s/%s: %w", ErrManagedKey, s.envVar, gw.Namespace, gw.Name, err)
	}
	AddKeyChecksum(rendered, s.checksumAnnotation, key)
	return nil
}

// AddKeyChecksum annotates workload pod templates so proxies restart when the key changes.
func AddKeyChecksum(rendered []common.KubeObject, annotation, key string) {
	sum := sha256.Sum256([]byte(key))
	checksum := hex.EncodeToString(sum[:])

	for _, obj := range rendered {
		var template *corev1.PodTemplateSpec
		switch workload := obj.(type) {
		case *appsv1.Deployment:
			template = &workload.Spec.Template
		case *appsv1.DaemonSet:
			template = &workload.Spec.Template
		default:
			continue
		}
		if template.Annotations == nil {
			template.Annotations = map[string]string{}
		}
		template.Annotations[annotation] = checksum
	}
}

func referencesManagedKey(rendered []common.KubeObject, envVar, secretName string) bool {
	for _, obj := range rendered {
		var template *corev1.PodTemplateSpec
		switch workload := obj.(type) {
		case *appsv1.Deployment:
			template = &workload.Spec.Template
		case *appsv1.DaemonSet:
			template = &workload.Spec.Template
		default:
			continue
		}
		for _, volume := range template.Spec.Volumes {
			if volume.Secret != nil && volume.Secret.SecretName == secretName {
				return true
			}
		}
		for _, container := range template.Spec.Containers {
			for _, env := range container.Env {
				if env.Name == envVar && env.ValueFrom != nil && env.ValueFrom.SecretKeyRef != nil &&
					env.ValueFrom.SecretKeyRef.Name == secretName && env.ValueFrom.SecretKeyRef.Key == "key" {
					return true
				}
			}
		}
	}
	return false
}

func GatewayReleaseNameAndNamespace(obj common.KubeObject) (string, string) {
	// A helm release is never installed, only a template is generated, so the name doesn't matter
	// Use a hard-coded name to avoid going over the 53 character name limit
	return "release-name-placeholder", obj.GetNamespace()
}

func (gp *GatewayParameters) getHelmValuesGenerator(obj common.KubeObject) (HelmValuesGenerator, error) {
	gw, ok := obj.(*gwv1.Gateway)
	if !ok {
		return nil, fmt.Errorf("expected a Gateway resource, got %s", obj.GetObjectKind().GroupVersionKind().String())
	}

	if gp.helmValuesGeneratorOverride != nil {
		slog.Debug("using override HelmValuesGenerator for Gateway",
			"gateway_name", gw.GetName(),
			"gateway_namespace", gw.GetNamespace(),
		)
		return gp.helmValuesGeneratorOverride, nil
	}

	return gp.agwHelmValuesGenerator, nil
}

func getGatewayClassFromGateway(cli kclient.Client[*gwv1.GatewayClass], gw *gwv1.Gateway) (*gwv1.GatewayClass, error) {
	if gw == nil {
		return nil, errors.New("nil Gateway")
	}
	if gw.Spec.GatewayClassName == "" {
		return nil, errors.New("GatewayClassName must not be empty")
	}

	gwc := cli.Get(string(gw.Spec.GatewayClassName), metav1.NamespaceNone)
	if gwc == nil {
		return nil, fmt.Errorf("failed to get GatewayClass for Gateway %s/%s", gw.GetName(), gw.GetNamespace())
	}

	return gwc, nil
}

func translateInfraMeta[K ~string, V ~string](meta map[K]V) map[string]string {
	infra := make(map[string]string, len(meta))
	for k, v := range meta {
		if strings.HasPrefix(string(k), "gateway.networking.k8s.io/") {
			continue // ignore this prefix to avoid conflicts
		}
		infra[string(k)] = string(v)
	}
	return infra
}
