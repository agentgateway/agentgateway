package metrics

import (
	"testing"

	"github.com/prometheus/client_golang/prometheus"
	"go.uber.org/goleak"
)

func TestMain(m *testing.M) {
	goleak.VerifyTestMain(m)
}

// SetupTestRegistry isolates collectors for a single, non-parallel test.
func SetupTestRegistry(t *testing.T) {
	original := registry
	registry = prometheus.NewRegistry()
	t.Cleanup(func() { registry = original })
}
