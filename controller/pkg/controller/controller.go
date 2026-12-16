package controller

import (
	"time"

	"golang.org/x/time/rate"
	"k8s.io/client-go/util/workqueue"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	agwplugins "github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/deployer"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk"
)

// rateLimiter uses token bucket for overall rate limiting and exponential backoff for per-item rate limiting
var rateLimiter = workqueue.NewTypedMaxOfRateLimiter(
	workqueue.NewTypedItemExponentialFailureRateLimiter[any](500*time.Millisecond, 10*time.Second),
	// 10 qps, 100 bucket size.  This is only for retry speed and its only the overall factor (not per item)
	&workqueue.TypedBucketRateLimiter[any]{Limiter: rate.NewLimiter(rate.Limit(10), 100)},
)

type GatewayConfig struct {
	Client apiclient.Client
	Mgr    common.Manager
	// AgwControllerName is the name of the agentgateway controller. Any GatewayClass objects
	// managed by this controller must have this name as their ControllerName.
	AgwControllerName string
	// ImageDefaults sets the defaults for the image
	ImageDefaults *agentgateway.Image
	// ControlPlane sets the default control plane information the deployer will use.
	ControlPlane deployer.ControlPlaneInfo
	// AgwCollections used to fetch ir.Gateways for the deployer to generate the ports for the proxy service
	AgwCollections *agwplugins.AgwCollections
	// AgentgatewayClassName is the configured agent gateway class name.
	AgentgatewayClassName string
	// Additional GatewayClass definitions to support extending to other well-known gateway classes
	AdditionalGatewayClasses map[string]*deployer.GatewayClassInfo
	// CertWatcher is the shared certificate watcher for xDS TLS
	CertWatcher CertificateWatcher
}

type HelmValuesGeneratorOverrideFunc func(inputs *deployer.Inputs) deployer.HelmValuesGenerator

func NewBaseGatewayController(
	cfg GatewayConfig,
	classInfos map[string]*deployer.GatewayClassInfo,
	helmValuesGeneratorOverride HelmValuesGeneratorOverrideFunc,
	gatewayControllerExtension pluginsdk.GatewayControllerExtension,
) error {
	logger.Info("starting controllers")

	// Initialize Gateway reconciler
	if err := watchGw(cfg, helmValuesGeneratorOverride, gatewayControllerExtension); err != nil {
		return nil
	}

	// Initialize GatewayClass reconciler
	if err := cfg.Mgr.Add(newGatewayClassReconciler(cfg, classInfos)); err != nil {
		return err
	}

	return nil
}

func watchGw(
	cfg GatewayConfig,
	helmValuesGeneratorOverride HelmValuesGeneratorOverrideFunc,
	gatewayControllerExtension pluginsdk.GatewayControllerExtension,
) error {
	logger.Info("creating gateway deployer",
		"agwctrlname", cfg.AgwControllerName,
		"server", cfg.ControlPlane.XdsHost,
		"port", cfg.ControlPlane.AgwXdsPort,
		"tls", cfg.ControlPlane.XdsTLS,
	)

	inputs := &deployer.Inputs{
		ImageDefaults:              cfg.ImageDefaults,
		ControlPlane:               cfg.ControlPlane,
		NoListenersDummyPort:       cfg.AgwCollections.Settings.NoListenersDummyPort,
		MountManagedKeys:           cfg.AgwCollections.Settings.MountManagedKeys,
		AgwCollections:             cfg.AgwCollections,
		AgentgatewayClassName:      cfg.AgentgatewayClassName,
		AgentgatewayControllerName: cfg.AgwControllerName,
	}

	gwParams := deployer.NewGatewayParameters(cfg.Client, inputs)
	if helmValuesGeneratorOverride != nil {
		gwParams.WithHelmValuesGeneratorOverride(helmValuesGeneratorOverride(inputs))
	}

	d, err := deployer.NewGatewayDeployer(
		cfg.AgwControllerName,
		cfg.AgentgatewayClassName,
		cfg.Mgr.GetScheme(),
		cfg.Client,
		gwParams,
	)
	if err != nil {
		return err
	}

	return cfg.Mgr.Add(NewGatewayReconciler(cfg, d, gwParams, gatewayControllerExtension))
}
