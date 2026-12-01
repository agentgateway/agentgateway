package helm

import (
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"github.com/stretchr/testify/require"
	"helm.sh/helm/v4/pkg/chart/v2/loader"
	"helm.sh/helm/v4/pkg/release/common"
	release "helm.sh/helm/v4/pkg/release/v1"
	"helm.sh/helm/v4/pkg/storage/driver"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/kubernetes/fake"
	"sigs.k8s.io/yaml"
)

// TestCRDChartReleaseFitsInSecret verifies the packaged CRD chart can be stored as a Helm release Secret.
// The manifest is stored as YAML, which is what post-renderers such as the one in Flux's helm-controller emit.
func TestCRDChartReleaseFitsInSecret(t *testing.T) {
	t.Parallel()
	helm, err := helmPath()
	require.NoError(t, err)

	dir := t.TempDir()
	out, err := exec.Command("make", "-C", filepath.Join("..", ".."), "package-agentgateway-crd-chart", "HELM="+helm, "TEST_ASSET_DIR="+dir).CombinedOutput() //nolint:gosec // G204: arguments are controlled by the test
	require.NoError(t, err, string(out))
	packages, err := filepath.Glob(filepath.Join(dir, "*.tgz"))
	require.NoError(t, err)
	require.Len(t, packages, 1)

	rendered, err := helmCommand(t, "template", "agentgateway-crds", packages[0]).Output()
	require.NoError(t, err)
	var manifest strings.Builder
	for _, doc := range regexp.MustCompile(`(?m)^---$`).Split(string(rendered), -1) {
		if strings.TrimSpace(doc) == "" {
			continue
		}
		y, err := yaml.JSONToYAML([]byte(doc))
		require.NoError(t, err)
		manifest.WriteString("---\n")
		manifest.Write(y)
	}

	chart, err := loader.LoadFile(packages[0])
	require.NoError(t, err)
	const name = "sh.helm.release.v1.agentgateway-crds.v1"
	secrets := fake.NewClientset().CoreV1().Secrets("default")
	require.NoError(t, driver.NewSecrets(secrets).Create(name, &release.Release{
		Name:      "agentgateway-crds",
		Namespace: "default",
		Version:   1,
		Info:      &release.Info{Status: common.StatusDeployed},
		Chart:     chart,
		Manifest:  manifest.String(),
	}))
	secret, err := secrets.Get(t.Context(), name, metav1.GetOptions{})
	require.NoError(t, err)

	// Headroom for what a real install adds to the release, such as user values and post-renderer labels.
	const headroom = 64 * 1024
	size := len(secret.Data["release"])
	t.Logf("release secret is %d bytes (limit %d, headroom %d)", size, corev1.MaxSecretSize, headroom)
	require.Less(t, size, corev1.MaxSecretSize-headroom)
}
