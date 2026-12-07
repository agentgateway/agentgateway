package nack

import (
	"time"

	"istio.io/istio/pkg/config/schema/gvr"
	"istio.io/istio/pkg/kube"
	"istio.io/istio/pkg/kube/kclient"
	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/types"
	typedcorev1 "k8s.io/client-go/kubernetes/typed/core/v1"
	"k8s.io/client-go/tools/record"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/logging"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

var log = logging.New("nack/publisher")

// Event reasons for proxy configuration diagnostics.
const (
	ReasonNack    = "AgentGatewayNackError"
	ReasonWarning = "AgentGatewayConfigWarning"
)

// NackEvent represents a NACK received from an agentgateway gateway
type NackEvent struct {
	Gateway   types.NamespacedName
	TypeUrl   string
	ErrorMsg  string
	Timestamp time.Time
}

// Publisher converts proxy configuration diagnostics into Kubernetes Events.
type Publisher struct {
	eventRecorder    record.EventRecorder
	eventBroadcaster record.EventBroadcaster
	gatewayClient    kclient.Client[*gwv1.Gateway]
	HasSynced        func() bool
}

// NewPublisher creates a new NACK event publisher that will publish k8s events
func NewPublisher(client kube.Client) *Publisher {
	eventBroadcaster := record.NewBroadcaster()
	eventRecorder := eventBroadcaster.NewRecorder(
		kube.IstioScheme,
		corev1.EventSource{Component: wellknown.DefaultAgwControllerName},
	)
	eventBroadcaster.StartRecordingToSink(&typedcorev1.EventSinkImpl{
		Interface: client.Kube().CoreV1().Events(""),
	})

	filter := kclient.Filter{ObjectFilter: client.ObjectFilter()}
	gatewayClient := kclient.NewFilteredDelayed[*gwv1.Gateway](client, gvr.KubernetesGateway, filter)
	return &Publisher{
		eventRecorder:    eventRecorder,
		eventBroadcaster: eventBroadcaster,
		gatewayClient:    gatewayClient,
		HasSynced:        gatewayClient.HasSynced,
	}
}

// Shutdown stops the event broadcaster. No events should be published afterwards.
func (p *Publisher) Shutdown() {
	p.eventBroadcaster.Shutdown()
}

// PublishNack publishes a NACK event as a k8s event.
func (p *Publisher) PublishNack(event *NackEvent) {
	p.publish(event.Gateway, event.ErrorMsg, ReasonNack)
}

// PublishWarning publishes a configuration warning as a Kubernetes Event.
func (p *Publisher) PublishWarning(gateway types.NamespacedName, message string) {
	p.publish(gateway, message, ReasonWarning)
}

func (p *Publisher) publish(gateway types.NamespacedName, message, reason string) {
	gw := p.gatewayClient.Get(gateway.Name, gateway.Namespace)
	if gw == nil {
		log.Error("failed to get gateway from cache")
		return
	}

	gatewayRef := &corev1.ObjectReference{
		Kind:       wellknown.GatewayKind,
		APIVersion: wellknown.GatewayGVK.GroupVersion().String(),
		Name:       gateway.Name,
		Namespace:  gateway.Namespace,
		UID:        gw.GetUID(),
	}
	p.eventRecorder.Event(gatewayRef, corev1.EventTypeWarning, reason, message)
	log.Debug("published configuration event for Gateway", "gateway", gateway, "reason", reason)
}
