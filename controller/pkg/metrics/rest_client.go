package metrics

import (
	"context"
	"net/url"
	"time"

	"github.com/prometheus/client_golang/prometheus"
	clientmetrics "k8s.io/client-go/tools/metrics"
)

type restClientMetrics struct {
	latency *prometheus.HistogramVec
	retries *prometheus.CounterVec
}

func init() {
	// Match the Kubernetes REST client metric names, labels and duration buckets.
	m := restClientMetrics{
		latency: prometheus.NewHistogramVec(prometheus.HistogramOpts{
			Name:                            "rest_client_request_duration_seconds",
			Help:                            "Request latency in seconds. Broken down by verb and host.",
			Buckets:                         []float64{0.005, 0.025, 0.1, 0.25, 0.5, 1, 2, 4, 8, 15, 30, 60},
			NativeHistogramBucketFactor:     1.1,
			NativeHistogramMaxBucketNumber:  100,
			NativeHistogramMinResetDuration: time.Hour,
		}, []string{"verb", "host"}),
		retries: prometheus.NewCounterVec(prometheus.CounterOpts{
			Name: "rest_client_request_retries_total",
			Help: "Number of request retries, partitioned by status code, verb, and host.",
		}, []string{"code", "verb", "host"}),
	}
	registry.MustRegister(m.latency, m.retries)
	clientmetrics.Register(clientmetrics.RegisterOpts{RequestLatency: m, RequestRetry: m})
}

func (m restClientMetrics) Observe(_ context.Context, verb string, u url.URL, latency time.Duration) {
	m.latency.WithLabelValues(verb, u.Host).Observe(latency.Seconds())
}

func (m restClientMetrics) IncrementRetry(_ context.Context, code, verb, host string) {
	m.retries.WithLabelValues(code, verb, host).Inc()
}
