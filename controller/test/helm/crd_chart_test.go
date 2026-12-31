package helm

import (
	"bytes"
	"compress/gzip"
	"encoding/base64"
	"encoding/json"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"github.com/stretchr/testify/require"
	corev1 "k8s.io/api/core/v1"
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

	raw, err := helmCommand(t, "install", "agentgateway-crds", packages[0], "--dry-run=client", "--namespace=default", "-o", "json").Output()
	require.NoError(t, err)
	var release map[string]json.RawMessage
	require.NoError(t, json.Unmarshal(raw, &release))
	require.Contains(t, release, "chart")
	var rendered string
	require.NoError(t, json.Unmarshal(release["manifest"], &rendered))
	require.NotEmpty(t, rendered)
	var manifest strings.Builder
	for _, doc := range regexp.MustCompile(`(?m)^---$`).Split(rendered, -1) {
		if strings.TrimSpace(doc) == "" {
			continue
		}
		y, err := yaml.JSONToYAML([]byte(doc))
		require.NoError(t, err)
		manifest.WriteString("---\n")
		manifest.Write(y)
	}

	// Helm stores the complete release as gzipped, base64-encoded JSON.
	release["manifest"], err = json.Marshal(manifest.String())
	require.NoError(t, err)
	data, err := json.Marshal(release)
	require.NoError(t, err)
	var compressed bytes.Buffer
	w, err := gzip.NewWriterLevel(&compressed, gzip.BestCompression)
	require.NoError(t, err)
	_, err = w.Write(data)
	require.NoError(t, err)
	require.NoError(t, w.Close())
	size := base64.StdEncoding.EncodedLen(compressed.Len())

	// Headroom for what a real install adds to the release, such as user values and post-renderer labels.
	const headroom = 64 * 1024
	t.Logf("estimated release secret size is %d bytes (limit %d, headroom %d)", size, corev1.MaxSecretSize, headroom)
	require.Less(t, size, corev1.MaxSecretSize-headroom)
}
