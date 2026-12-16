//go:build e2e

package e2e_test

import (
	"fmt"
	"testing"

	istioassert "istio.io/istio/pkg/test/util/assert"

	e2e "github.com/agentgateway/agentgateway/controller/test/e2e"
	"github.com/agentgateway/agentgateway/controller/test/e2e/base"
	"github.com/agentgateway/agentgateway/controller/test/testutils"
)

const (
	podSecurityNamespace   = "agentgateway-podsecurity"
	podSecurityGatewayName = "restricted-gateway"

	restrictedControllerNamespace = "agentgateway-restricted"
	restrictedControllerName      = "test.agentgateway.dev/restricted"
	restrictedGatewayClass        = "agentgateway-restricted"
)

func TestControllerPassesRestrictedPodSecurity(tt *testing.T) {
	t := New(tt)
	t.Parallel()

	restricted := e2e.CreateSharedTestInstallation(
		restrictedControllerNamespace,
		e2e.ManifestPath("agent-gateway-restricted.yaml"),
		e2e.WithManagedLifecycle(),
	)
	restricted.ExtraHelmArgs = primaryImageHelmArgs(t)
	enforcePodSecurityRestricted(tt, restricted)
	testutils.Cleanup(t, func() {
		restricted.UninstallAgentgatewayCore(t.Ctx, tt)
		restricted.Finalize()
	})
	restricted.InstallAgentgatewayCoreFromLocalChart(t.Ctx, tt)

	assertGatewayClassController(t, restrictedGatewayClass, restrictedControllerName)
	assertDeploymentReady(t, restrictedControllerNamespace, base.AgentgatewayControllerDeploymentName)
}

func TestGatewayPodsPassRestrictedPodSecurity(tt *testing.T) {
	t := New(tt)
	t.Parallel() // Uses its own Gateway.

	t.ApplyYAML(`
apiVersion: v1
kind: Namespace
metadata:
  name: ` + podSecurityNamespace + `
  labels:
    pod-security.kubernetes.io/enforce: restricted
    pod-security.kubernetes.io/warn: restricted
    pod-security.kubernetes.io/audit: restricted
`)
	t.ApplyYAML(`
kind: Gateway
apiVersion: gateway.networking.k8s.io/v1
metadata:
  name: ` + podSecurityGatewayName + `
  namespace: ` + podSecurityNamespace + `
spec:
  gatewayClassName: agentgateway
  listeners:
  - protocol: HTTP
    port: 8080
    name: http
    allowedRoutes:
      namespaces:
        from: Same
`)

	assertDeploymentReady(t, podSecurityNamespace, podSecurityGatewayName)
	t.GatewayReady(podSecurityGatewayName, podSecurityNamespace)
}

// Must be called before installing the chart.
func enforcePodSecurityRestricted(t *testing.T, installation *e2e.TestInstallation) {
	nsYaml := fmt.Sprintf(`apiVersion: v1
kind: Namespace
metadata:
  name: %s
  labels:
    pod-security.kubernetes.io/enforce: restricted
`, installation.InstallNamespace)
	istioassert.NoError(t, installation.ClusterContext.Client.ApplyYAMLContents("", nsYaml))
}
