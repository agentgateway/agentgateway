//go:build e2e

package e2e_test

import (
	"fmt"
	"net"
	"testing"
	"time"

	"istio.io/istio/pkg/test/util/retry"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/test/e2e/base"
	"github.com/agentgateway/agentgateway/controller/test/e2e/testutils/assertions"
	"github.com/agentgateway/agentgateway/controller/test/testutils"
)

func TestUDPRouteNetworkAuthorization(tt *testing.T) {
	t := New(tt)
	if testutils.ShouldUsePortForward() {
		t.Skip("port-forwarding does not carry UDP")
	}
	t.Apply(manifest("udp", "udp-route.yaml"))

	t.GatewayReady("udp-gateway", base.Namespace)
	assertions.EventuallyGatewayListenerAttachedRoutes(t, "udp-gateway", base.Namespace, gwv1.SectionName("udp"), 1)
	name := types.NamespacedName{Name: "udp-gateway", Namespace: base.Namespace}
	host := base.ResolveGatewayAddress(t, t.Ctx, t.TestInstallation, name)
	if h, _, err := net.SplitHostPort(host); err == nil {
		host = h
	}
	address := net.JoinHostPort(host, "5353")

	// Each attempt uses a new client socket, so it starts a new session that is authorized anew.
	retry.UntilSuccessOrFail(t, func() error {
		return udpEcho(address, "hello")
	}, retry.Timeout(30*time.Second))

	// Test traffic never comes from 192.0.2.0/24, so every new session is denied.
	t.Apply(manifest("udp", "network-authz.yaml"))
	retry.UntilSuccessOrFail(t, func() error {
		if err := udpEcho(address, "denied"); err == nil {
			return fmt.Errorf("session was allowed")
		}
		return nil
	}, retry.Converge(3), retry.Timeout(30*time.Second))
}

func udpEcho(address, payload string) error {
	conn, err := net.Dial("udp", address)
	if err != nil {
		return err
	}
	defer conn.Close()
	if err := conn.SetDeadline(time.Now().Add(2 * time.Second)); err != nil {
		return err
	}
	if _, err := conn.Write([]byte(payload)); err != nil {
		return err
	}
	buf := make([]byte, 1024)
	n, err := conn.Read(buf)
	if err != nil {
		return err
	}
	if got, want := string(buf[:n]), "echo:"+payload; got != want {
		return fmt.Errorf("got %q, want %q", got, want)
	}
	return nil
}
