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

func TestRegisterRESTClientMetrics(t *testing.T) {
	// Mirror the setup path: the registry is swapped before opting in, so the
	// REST client collectors must land in the registry that is actually served.
	SetRegistry(false, NewRegistry())
	RegisterRESTClientMetrics()

	ctx := context.Background()
	clientmetrics.RequestLatency.Observe(ctx, "GET", url.URL{Host: "example.com"}, time.Second)
	clientmetrics.ResolverLatency.Observe(ctx, "example.com", time.Second)
	clientmetrics.RequestSize.Observe(ctx, "GET", "example.com", 1024)
	clientmetrics.ResponseSize.Observe(ctx, "GET", "example.com", 1024)
	clientmetrics.RateLimiterLatency.Observe(ctx, "GET", url.URL{Host: "example.com"}, time.Second)
	clientmetrics.RequestRetry.IncrementRetry(ctx, "200", "GET", "example.com")

	families, err := Registry().Gather()
	require.NoError(t, err)
	names := make(map[string]struct{}, len(families))
	for _, f := range families {
		names[f.GetName()] = struct{}{}
	}

	for _, name := range []string{
		"rest_client_request_duration_seconds",
		"rest_client_dns_resolution_duration_seconds",
		"rest_client_request_size_bytes",
		"rest_client_response_size_bytes",
		"rest_client_rate_limiter_duration_seconds",
		"rest_client_request_retries_total",
	} {
		_, ok := names[name]
		assert.True(t, ok, "metric %s should be exposed after RegisterRESTClientMetrics", name)
	}
}
