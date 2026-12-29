package deployer

import (
	"errors"
	"fmt"
	"net/netip"
	"regexp"

	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/util/sets"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/collections"
	"github.com/agentgateway/agentgateway/controller/pkg/slices"
)

var (
	// ErrMultipleAddresses is returned when multiple addresses are specified in Gateway.spec.addresses
	ErrMultipleAddresses = errors.New("multiple addresses given, only one address is supported")

	// ErrNoValidIPAddress is returned when no valid IP address is found in Gateway.spec.addresses
	ErrNoValidIPAddress = errors.New("IP address in Gateway.spec.addresses not valid")

	// ErrUnsupportedRoutability is returned when Gateway.spec.addresses requests an unsupported routability,
	// or mixes Cluster and default routability.
	ErrUnsupportedRoutability = errors.New("unsupported routability in Gateway.spec.addresses")
)

// This file contains helper functions that generate helm values in the format needed
// by the deployer.

// Extract the listener ports from a Gateway and corresponding listener sets. These will be used to populate:
// 1. the ports exposed on the envoy container
// 2. the ports exposed on the proxy service
func GetPortsValues(gw *collections.GatewayForDeployer, noListenersDummyPort int32) []HelmPort {
	gwPorts := []HelmPort{}
	type listenerPort struct {
		port     int32
		name     string
		protocol string
	}
	var listenerPorts []listenerPort
	for _, port := range gw.Ports.List() {
		listenerPorts = append(listenerPorts, listenerPort{port, GenerateListenerNameFromPort(port), "TCP"})
	}
	for _, port := range gw.UDPPorts.List() {
		listenerPorts = append(listenerPorts, listenerPort{port, fmt.Sprintf("udp~%d", port), "UDP"})
	}

	// Add ports from Gateway listeners
	for _, lp := range listenerPorts {
		// Internal binds are routing-only; they open no socket and must not be exposed
		// via a Service port or container port.
		if lp.protocol == "TCP" && gw.InternalPorts.Contains(lp.port) {
			continue
		}
		if err := validateListenerPortForParent(lp.port); err != nil {
			// skip invalid ports; statuses are handled in the translator
			logger.Error("skipping port", "gateway", gw.ResourceName(), "error", err)
			continue
		}
		gwPorts = AppendPortValue(gwPorts, lp.port, lp.name, lp.protocol)
	}

	if len(listenerPorts) == 0 && noListenersDummyPort != 0 {
		port := noListenersDummyPort
		portName := GenerateListenerNameFromPort(port)
		gwPorts = AppendPortValue(gwPorts, port, portName, "TCP")
	}

	return gwPorts
}

var agentGatewayReservedPorts = sets.New[int32](
	15020, // Metrics port
	15021, // Readiness port
	15000, // Envoy admin port
)

var ErrListenerPortReserved = fmt.Errorf("port is reserved")
var ErrListenerPortOutOfRange = fmt.Errorf("port is out of range")

func validateListenerPortForParent(port int32) error {
	if port < 1 || port > 65535 {
		return fmt.Errorf("invalid port %d in listener: %w",
			port, ErrListenerPortOutOfRange)
	}
	if agentGatewayReservedPorts.Has(port) {
		return fmt.Errorf("invalid port %d in listener: %w",
			port, ErrListenerPortReserved)
	}
	return nil
}

func SanitizePortName(name string) string {
	nonAlphanumericRegex := regexp.MustCompile(`[^a-zA-Z0-9-]+`)
	str := nonAlphanumericRegex.ReplaceAllString(name, "-")
	doubleHyphen := regexp.MustCompile(`-{2,}`)
	str = doubleHyphen.ReplaceAllString(str, "-")

	// This is a kubernetes spec requirement.
	maxPortNameLength := 15
	if len(str) > maxPortNameLength {
		str = str[:maxPortNameLength]
	}
	return str
}

func AppendPortValue(gwPorts []HelmPort, port int32, name string, protocol string) []HelmPort {
	if slices.IndexFunc(gwPorts, func(p HelmPort) bool { return *p.Port == port && *p.Protocol == protocol }) != -1 {
		return gwPorts
	}

	portName := SanitizePortName(name)

	return append(gwPorts, HelmPort{
		Port:       &port,
		TargetPort: &port,
		Name:       &portName,
		Protocol:   &protocol,
	})
}

// GetLoadBalancerIPFromGatewayAddresses extracts the IP address from Gateway.spec.addresses.
// Returns the IP address if exactly one valid IP address is found, nil if no addresses are specified,
// or an error if more than one address is specified or no valid IP address is found.
func GetLoadBalancerIPFromGatewayAddresses(gw *gwv1.Gateway) (*string, error) {
	ipAddresses := slices.MapFilter(gw.Spec.Addresses, func(addr gwv1.GatewaySpecAddress) *string {
		if addr.Type == nil || *addr.Type == gwv1.IPAddressType {
			return &addr.Value
		}
		return nil
	})

	if len(ipAddresses) == 0 && len(gw.Spec.Addresses) != 0 {
		return nil, ErrNoValidIPAddress
	}

	if len(ipAddresses) == 0 {
		return nil, nil
	}
	if len(ipAddresses) > 1 {
		return nil, fmt.Errorf("%w: gateway %s/%s has %d addresses", ErrMultipleAddresses, gw.Namespace, gw.Name, len(gw.Spec.Addresses))
	}

	addr := ipAddresses[0]
	if addr == "" {
		// No value requested; let the load balancer assign one.
		return nil, nil
	}

	// Validate IP format
	parsedIP, err := netip.ParseAddr(addr)
	if err == nil && parsedIP.IsValid() {
		return &addr, nil
	}
	return nil, ErrNoValidIPAddress
}

// SetServiceFromGatewayAddresses configures the AgentgatewayHelmService from Gateway.spec.addresses.
// Addresses with Cluster routability produce a ClusterIP Service, using the address value (if any) as the cluster IP.
// Otherwise, the Service is a LoadBalancer, using the address value (if any) as the load balancer IP.
// Returns an error if more than one address is specified, no valid IP address is found, or the routability is unsupported.
func SetServiceFromGatewayAddresses(gw *gwv1.Gateway, svc *AgentgatewayHelmService) error {
	var clusterAddresses []gwv1.GatewaySpecAddress
	for _, addr := range gw.Spec.Addresses {
		switch addr.Routability {
		case gwv1.GatewayAddressRoutabilityDefault:
		case gwv1.GatewayAddressRoutabilityCluster:
			clusterAddresses = append(clusterAddresses, addr)
		default:
			return fmt.Errorf("%w: %q", ErrUnsupportedRoutability, addr.Routability)
		}
	}
	if len(clusterAddresses) > 0 {
		if len(clusterAddresses) != len(gw.Spec.Addresses) {
			return fmt.Errorf("%w: Cluster cannot be mixed with other routabilities", ErrUnsupportedRoutability)
		}
		if len(clusterAddresses) > 1 {
			return fmt.Errorf("%w: gateway %s/%s has %d addresses", ErrMultipleAddresses, gw.Namespace, gw.Name, len(gw.Spec.Addresses))
		}
		svc.Type = new(string(corev1.ServiceTypeClusterIP))
		addr := clusterAddresses[0]
		if addr.Value == "" {
			return nil
		}
		if addr.Type != nil && *addr.Type != gwv1.IPAddressType {
			return ErrNoValidIPAddress
		}
		if _, err := netip.ParseAddr(addr.Value); err != nil {
			return ErrNoValidIPAddress
		}
		svc.ClusterIP = new(addr.Value)
		return nil
	}
	ip, err := GetLoadBalancerIPFromGatewayAddresses(gw)
	if err != nil {
		return err
	}
	if ip != nil {
		svc.LoadBalancerIP = ip
	}
	return nil
}

func GenerateListenerNameFromPort(port gwv1.PortNumber) string {
	// Add a ~ to make sure the name won't collide with user provided names in other listeners
	return fmt.Sprintf("listener~%d", port)
}
