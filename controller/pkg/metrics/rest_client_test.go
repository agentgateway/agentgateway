package metrics_test

import (
	"context"
	"net/url"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	clientmetrics "k8s.io/client-go/tools/metrics"

	. "github.com/agentgateway/agentgateway/controller/pkg/metrics"
)

func TestRESTClientMetrics(t *testing.T) {
	ctx := context.Background()
	clientmetrics.RequestLatency.Observe(ctx, "GET", url.URL{Host: "example.com"}, time.Second)
	clientmetrics.RequestRetry.IncrementRetry(ctx, "200", "GET", "example.com")

	families, err := Registry().Gather()
	require.NoError(t, err)
	names := make(map[string]struct{}, len(families))
	for _, f := range families {
		names[f.GetName()] = struct{}{}
	}

	for _, name := range []string{
		"rest_client_request_duration_seconds",
		"rest_client_request_retries_total",
	} {
		_, ok := names[name]
		assert.True(t, ok, "metric %s should be exposed", name)
	}
}
